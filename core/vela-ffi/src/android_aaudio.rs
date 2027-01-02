#![cfg_attr(not(target_os = "android"), allow(dead_code))]
//! Zero-bloat native Android AAudio low-latency PCM16 output sink (`libaaudio.so`) +
//! zero-JNI pure-Rust `rusty-opus` intake pipeline.
//!
//! Architecture:
//! - Dynamically loaded via `dlopen` / `dlsym` (Android 8.1+ / API 27+; zero C++/Oboe/CMake deps):
//!   requests `AAUDIO_PERFORMANCE_MODE_LOW_LATENCY (12)` and `AAUDIO_SHARING_MODE_EXCLUSIVE (0)`
//!   with automatic fallback to `AAUDIO_SHARING_MODE_SHARED (1)` (or `SHARED`-only + `USAGE_MEDIA`
//!   when `allow_exclusive == false` for Huawei/HarmonyOS / Android <12 MMAP silent-output quirks),
//!   reusing ONE 64 KiB SPSC ring across all open attempts and tuning HAL buffer size to
//!   `2 * frames_per_burst`.
//! - Cache-line-isolated (`#[repr(align(64))]`) lock-free SPSC ring backed by `UnsafeCell<[i16; CAP]>`
//!   with 2-span `copy_from_slice` guarded by `Acquire`/`Release` index fences (zero mutexes, zero
//!   heap allocations, zero scalar atomic-loop overhead on the real-time AAudio callback thread).
//! - Single adaptive target watermark (`8..=12ms` LAN / `20..=35ms` WAN) driven by RFC 3550 EWMA
//!   inter-arrival jitter (immune to WASAPI silence pauses), paired with smooth ~3%
//!   linear-interpolated soft-catchup decimation and 5ms waveform-to-waveform overlap-add burst
//!   trimming (eliminating 0.67ms hard-splice clicks).
//! - Native Rust `NativeAudioPipeline` decodes incoming QUIC `AudioFrame`s (`Opus` via pure-Rust
//!   `rusty-opus::OpusDecoder` with real RFC 6716 PLC on continuous sequence gaps, or direct LE
//!   `PCM16`) straight into `Pcm16SpscRing -> AAudio` with ZERO JNI hops, ZERO `byte[]`
//!   allocations, and ZERO `MediaCodec("audio/opus")` Binder IPC.
//! - Guarantees UAF-free callback teardown: the raw `Arc<AaudioSharedState>` handed to AAudio's
//!   callbacks is reclaimed ONLY AFTER `AAudioStream_close` returns (joining the callback thread).

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusty_opus::OpusDecoder;
use vela_protocol::{AudioCodec, AudioFrameHeader};

/// Power-of-two PCM16 ring capacity (32,768 samples = 16,384 stereo frames ≈ 341ms @ 48kHz, 64 KiB).
pub(crate) const PCM16_RING_CAPACITY: usize = 32_768;
const PCM16_RING_MASK: usize = PCM16_RING_CAPACITY - 1;
const MAX_CHANNELS: usize = 2;
/// Maximum Opus packet duration per RFC 6716 (120ms @ 48kHz = 5,760 frames/ch).
const MAX_OPUS_FRAME_SAMPLES: usize = 5_760;
/// Short linear ramp (~0.67ms @ 48kHz) applied on underrun/mute to avoid audible step clicks.
const UNDERRUN_FADE_FRAMES: usize = 32;
/// Smooth 5.0ms (@ 48kHz) waveform-to-waveform overlap-add crossfade for severe burst trims.
const SOFT_TRIM_CROSSFADE_FRAMES: usize = 240;
/// Bounded stack chunk size used by lock-free hardware callbacks (zero heap allocations).
const CALLBACK_CHUNK_SAMPLES: usize = 512;
/// Extra stack headroom per chunk for ~3% linear-interpolated soft-catchup decimation.
const SOFT_CATCHUP_CHUNK_EXTRA_SAMPLES: usize = 64;
/// Single adaptive target watermark bounds: LAN/low-jitter `8..=12ms`, WAN/jittery `20..=85ms`
/// (shared with `vela_transport::playout_pacer` so 20ms WASAPI bursts + 5G spikes stay glitch-free).
pub(crate) const AAUDIO_MIN_TARGET_MS: usize =
    vela_transport::playout_pacer::AUDIO_ADAPTIVE_MIN_TARGET_MS;
pub(crate) const AAUDIO_INITIAL_TARGET_MS: usize = 10;
pub(crate) const AAUDIO_MAX_TARGET_MS: usize =
    vela_transport::playout_pacer::AUDIO_ADAPTIVE_MAX_TARGET_MS;
/// Minimum adaptive preroll watermark (`20ms`) indicating WAN/jittery mode where even a partial
/// callback underrun re-arms `primed = false` so the ring refills cleanly to the full target
/// cushion in one step instead of riding empty and repeating 100+ micro-underruns.
const AAUDIO_WAN_REPRIME_MIN_MS: usize = 20;
/// Target AAudio HAL buffer size in hardware bursts (2 bursts = lowest stable double-buffered HAL).
pub(crate) const AAUDIO_HAL_BUFFER_BURSTS: i32 = 2;
/// Minimum clean-LAN headroom (`12ms`, matching 10ms host frames) above `target_ms` before
/// smooth ~3% linear micro-decimation soft catch-up engages.
const SOFT_CATCHUP_MIN_EXTRA_MS: usize = 12;
/// Default headroom (`16ms`) above `target_ms` before smooth ~3% linear micro-decimation engages
/// when no adaptive cadence hint is supplied.
const SOFT_CATCHUP_START_EXTRA_MS: usize = 16;
/// Severe Wi-Fi stall burst above `(target_ms + 75ms).clamp(80, 175)` engages 5ms OLA trim.
const HARD_TRIM_EXTRA_MS: usize = 75;
/// Maximum post-trim cushion (`18ms`) above the live adaptive target watermark; on clean LAN
/// scales proportionally to `soft_extra_ms / 2` (down to `6ms`) so 10ms/20ms LAN streams never
/// stall soft catch-up at `target + 18ms`.
const TRIM_TARGET_EXTRA_MS: usize = 18;
/// Maximum consecutive missing sequence numbers concealed with Opus PLC before hard resync.
const MAX_PLC_FRAMES: u32 = 4;
/// Backward PTS jump threshold (80ms) indicating a remote audio stream restart.
const BACKWARD_PTS_RESET_THRESHOLD_US: u64 = 80_000;
/// Silence pause gap threshold (200ms) above which gaps are treated as host WASAPI silence pauses
/// rather than network jitter or continuous-stream underruns.
const SILENCE_PAUSE_GAP_US: u64 = 200_000;

pub(crate) const AAUDIO_FORMAT_PCM_I16: i32 = 1;
pub(crate) const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
pub(crate) const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
pub(crate) const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
pub(crate) const AAUDIO_USAGE_MEDIA: i32 = 1;
pub(crate) const AAUDIO_USAGE_GAME: i32 = 14;

const AAUDIO_ATTEMPTS_WITH_EXCLUSIVE: [(i32, i32); 4] = [
    (AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_FORMAT_PCM_I16),
    (AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_FORMAT_PCM_FLOAT),
    (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_I16),
    (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_FLOAT),
];

const AAUDIO_ATTEMPTS_SHARED_ONLY: [(i32, i32); 2] = [
    (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_I16),
    (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_FLOAT),
];

/// Returns the ordered `(sharing_mode, pcm_format)` probe list for opening AAudio.
///
/// Devices with known MMAP Exclusive silent-output firmware quirks (e.g. Huawei/Honor HarmonyOS
/// Histen DSP or Android < 12 / API < 31) pass `allow_exclusive = false` so AAudio opens directly
/// on the low-latency `SHARED` FAST mixer path instead of opening a silent `EXCLUSIVE` MMAP stream.
#[inline]
pub(crate) fn aaudio_open_attempts(allow_exclusive: bool) -> &'static [(i32, i32)] {
    if allow_exclusive {
        &AAUDIO_ATTEMPTS_WITH_EXCLUSIVE
    } else {
        &AAUDIO_ATTEMPTS_SHARED_ONLY
    }
}

/// Uses `AAUDIO_USAGE_MEDIA` on shared-only quirked devices (matching `AudioTrack` speaker/Histen
/// routing) and `AAUDIO_USAGE_GAME` when low-latency exclusive mode is enabled.
#[inline]
pub(crate) fn aaudio_usage_for_exclusive(allow_exclusive: bool) -> i32 {
    if allow_exclusive {
        AAUDIO_USAGE_GAME
    } else {
        AAUDIO_USAGE_MEDIA
    }
}

/// Computes the target AAudio HAL buffer size in frames (`>= burst * 2`), returning `None` if the
/// HAL reported a non-positive burst size.
pub(crate) fn target_hal_buffer_frames(frames_per_burst: i32) -> Option<i32> {
    if frames_per_burst <= 0 {
        return None;
    }
    Some(frames_per_burst.saturating_mul(AAUDIO_HAL_BUFFER_BURSTS))
}

/// Producer-only persistent pure-Rust Opus decoder + reusable scratch buffers for direct
/// `write_opus` JNI calls (strictly confined behind `AaudioSharedState::opus_producer` and NEVER
/// touched by the real-time AAudio hardware callback thread).
struct OpusProducerDecoder {
    sample_rate: i32,
    channels: usize,
    last_decoded_frames: usize,
    decoder: OpusDecoder,
    f32_scratch: Vec<f32>,
    i16_scratch: Vec<i16>,
}

impl OpusProducerDecoder {
    fn new(sample_rate: i32, channels: usize) -> Result<Self, rusty_opus::Error> {
        let decoder = OpusDecoder::new(sample_rate, channels)?;
        let max_samples = ((sample_rate as usize / 1000) * 120).saturating_mul(channels);
        Ok(Self {
            sample_rate,
            channels,
            last_decoded_frames: (sample_rate as usize) / 50,
            decoder,
            f32_scratch: vec![0.0f32; max_samples],
            i16_scratch: vec![0i16; max_samples],
        })
    }

    fn decode_into_i16(&mut self, opus_bytes: Option<&[u8]>) -> Result<&[i16], rusty_opus::Error> {
        let is_plc = !matches!(opus_bytes, Some(bytes) if !bytes.is_empty());
        let (input, frame_size) = match opus_bytes {
            Some(bytes) if !bytes.is_empty() => (bytes, (self.sample_rate as usize / 1000) * 120),
            _ => {
                let min_frames = (self.sample_rate as usize / 400).max(1);
                let max_plc_frames = (self.sample_rate as usize / 1000) * 60;
                (
                    &[][..],
                    self.last_decoded_frames.clamp(min_frames, max_plc_frames),
                )
            }
        };
        let max_samples = frame_size.saturating_mul(self.channels);
        let decoded_frames =
            self.decoder
                .decode(input, frame_size, &mut self.f32_scratch[..max_samples])?;
        if !is_plc && decoded_frames > 0 {
            self.last_decoded_frames = decoded_frames;
        }
        let sample_count = decoded_frames
            .saturating_mul(self.channels)
            .min(self.i16_scratch.len());
        for (dst, &src) in self.i16_scratch[..sample_count]
            .iter_mut()
            .zip(&self.f32_scratch[..sample_count])
        {
            *dst = f32_to_i16(src);
        }
        Ok(&self.i16_scratch[..sample_count])
    }
}

/// Cache-line-isolated `AtomicUsize` preventing false sharing between producer `write_pos` and
/// real-time AAudio consumer `read_pos`.
#[repr(align(64))]
struct CachePaddedAtomicUsize(AtomicUsize);

/// Lock-free single-producer / single-consumer PCM16 ring buffer with 64-byte cache-line isolation
/// and 2-span `copy_from_slice` bulk transfers guarded by `Acquire`/`Release` index fences.
pub(crate) struct Pcm16SpscRing {
    buf: Box<UnsafeCell<[i16; PCM16_RING_CAPACITY]>>,
    read_pos: CachePaddedAtomicUsize,
    write_pos: CachePaddedAtomicUsize,
}

// SAFETY: `Pcm16SpscRing` enforces strict SPSC memory ownership:
// - Producer (`push_aligned`) is serialized externally (`AaudioSharedState::producer_lock`) and
//   mutates ONLY the disjoint free span `[write_pos .. read_pos + CAP)` observed after an
//   `Acquire` load of `read_pos`, publishing completion via a `Release` store to `write_pos`.
// - Consumer (`pop_slice`, `skip`, `advance_read_to`) runs exclusively on the single AAudio RT
//   callback thread and reads ONLY the disjoint readable span `[read_pos .. write_pos)` observed
//   after an `Acquire` load of `write_pos`, publishing completion via a `Release` store to `read_pos`.
// - Raw pointer slicing never constructs a whole-array `&mut [i16; CAP]`, keeping producer and
//   consumer slices strictly non-overlapping at every instant.
unsafe impl Sync for Pcm16SpscRing {}

impl Pcm16SpscRing {
    pub(crate) fn new() -> Self {
        let boxed_slice: Box<[i16]> = vec![0i16; PCM16_RING_CAPACITY].into_boxed_slice();
        let boxed_arr: Box<[i16; PCM16_RING_CAPACITY]> = boxed_slice
            .try_into()
            .expect("ring allocation matches PCM16_RING_CAPACITY");
        let raw = Box::into_raw(boxed_arr).cast::<UnsafeCell<[i16; PCM16_RING_CAPACITY]>>();
        let buf = unsafe { Box::from_raw(raw) };
        Self {
            buf,
            read_pos: CachePaddedAtomicUsize(AtomicUsize::new(0)),
            write_pos: CachePaddedAtomicUsize(AtomicUsize::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        PCM16_RING_CAPACITY
    }

    /// Resets indices while NO consumer callback is running (e.g., between failed `open()` tries).
    pub(crate) fn reset_stopped(&self) {
        self.read_pos.0.store(0, Ordering::Release);
        self.write_pos.0.store(0, Ordering::Release);
    }

    pub(crate) fn available_read(&self) -> usize {
        let w = self.write_pos.0.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Acquire);
        w.wrapping_sub(r).min(PCM16_RING_CAPACITY)
    }

    pub(crate) fn write_pos_raw(&self) -> usize {
        self.write_pos.0.load(Ordering::Acquire)
    }

    /// Consumer-only lock-free advance up to `target_pos` (used to apply producer-requested flush
    /// strictly on the real-time consumer thread without violating SPSC single-writer ownership).
    pub(crate) fn advance_read_to(&self, target_pos: usize) {
        let r = self.read_pos.0.load(Ordering::Relaxed);
        let w = self.write_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let dist = target_pos.wrapping_sub(r);
        if dist > 0 && dist <= avail {
            self.read_pos.0.store(target_pos, Ordering::Release);
        }
    }

    /// Producer-only batch push (non-blocking), aligned down to whole frames of `frame_stride` samples
    /// so stereo L/R channel phase can never drift. Rejects the entire write cleanly (returning `0`)
    /// when free ring space is smaller than the aligned frame size so 20ms PCM frames are never
    /// truncated mid-waveform.
    pub(crate) fn push_aligned(&self, src: &[i16], frame_stride: usize) -> usize {
        let stride = frame_stride.max(1);
        let aligned_len = (src.len() / stride) * stride;
        if aligned_len == 0 {
            return 0;
        }
        let w = self.write_pos.0.load(Ordering::Relaxed);
        let r = self.read_pos.0.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = PCM16_RING_CAPACITY.saturating_sub(used);
        if free < aligned_len {
            return 0;
        }
        let start = w & PCM16_RING_MASK;
        let first = aligned_len.min(PCM16_RING_CAPACITY - start);
        let second = aligned_len - first;
        let base = self.buf.get().cast::<i16>();
        unsafe {
            std::slice::from_raw_parts_mut(base.add(start), first).copy_from_slice(&src[..first]);
            if second > 0 {
                std::slice::from_raw_parts_mut(base, second)
                    .copy_from_slice(&src[first..aligned_len]);
            }
        }
        self.write_pos
            .0
            .store(w.wrapping_add(aligned_len), Ordering::Release);
        aligned_len
    }

    #[cfg(test)]
    pub(crate) fn push_slice(&self, src: &[i16]) -> usize {
        self.push_aligned(src, 1)
    }

    /// Real-time consumer-only batch pop (lock-free, zero allocations, 2-span bulk copy).
    pub(crate) fn pop_slice(&self, dst: &mut [i16]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        let r = self.read_pos.0.load(Ordering::Relaxed);
        let w = self.write_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let to_read = dst.len().min(avail);
        if to_read == 0 {
            return 0;
        }
        let start = r & PCM16_RING_MASK;
        let first = to_read.min(PCM16_RING_CAPACITY - start);
        let second = to_read - first;
        let base = self.buf.get().cast::<i16>();
        unsafe {
            dst[..first].copy_from_slice(std::slice::from_raw_parts(base.add(start), first));
            if second > 0 {
                dst[first..to_read].copy_from_slice(std::slice::from_raw_parts(base, second));
            }
        }
        self.read_pos
            .0
            .store(r.wrapping_add(to_read), Ordering::Release);
        to_read
    }

    /// Real-time consumer-only skip (drains stale audio while muted or trimming bursts).
    pub(crate) fn skip(&self, max_samples: usize) -> usize {
        if max_samples == 0 {
            return 0;
        }
        let r = self.read_pos.0.load(Ordering::Relaxed);
        let w = self.write_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let to_skip = max_samples.min(avail);
        if to_skip > 0 {
            self.read_pos
                .0
                .store(r.wrapping_add(to_skip), Ordering::Release);
        }
        to_skip
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AaudioTelemetrySnapshot {
    pub performance_mode: i32,
    pub sharing_mode: i32,
    pub is_exclusive: bool,
    pub frames_per_burst: i32,
    pub ring_ms_x10: u16,
    pub underruns: u32,
}

/// Shared state accessed concurrently by producer writes (direct Rust `NativeAudioPipeline` or
/// JNI `write_pcm16` / `write_opus`) and the real-time AAudio callback thread.
pub(crate) struct AaudioSharedState {
    pub(crate) ring: Pcm16SpscRing,
    /// Serializes producer writes & optional JNI `write_opus` decoder; NEVER touched by the
    /// real-time AAudio callback thread.
    producer_opus: Mutex<Option<OpusProducerDecoder>>,
    pub(crate) sample_rate: usize,
    pub(crate) channels: usize,
    /// Single adaptive pre-roll / target watermark in frame-aligned samples (`0` disables pre-roll
    /// for deterministic unit tests; adaptive mode spans `8..=35ms`).
    pub(crate) preroll_samples: AtomicUsize,
    /// Moderate latency drift threshold engaging smooth ~3% linear-interpolated soft-catchup.
    pub(crate) soft_catchup_samples: AtomicUsize,
    /// Severe burst latency ceiling engaging 5ms waveform-to-waveform OLA crossfade trim.
    pub(crate) max_latency_samples: AtomicUsize,
    /// Target buffer depth retained after soft-catchup or burst trim.
    pub(crate) trim_target_samples: AtomicUsize,
    /// True once the ring has accumulated `preroll_samples`; resets on mute, flush, or underrun.
    pub(crate) primed: AtomicBool,
    pub(crate) muted: AtomicBool,
    pub(crate) disconnected: AtomicBool,
    pub(crate) stopped: AtomicBool,
    pub(crate) flush_pending: AtomicBool,
    pub(crate) flush_to_write_pos: AtomicUsize,
    pub(crate) actual_performance_mode: AtomicI32,
    pub(crate) actual_sharing_mode: AtomicI32,
    pub(crate) actual_frames_per_burst: AtomicI32,
    pub(crate) underrun_callbacks: AtomicU64,
    pub(crate) full_ring_drops: AtomicU64,
    pub(crate) soft_catchup_frames_trimmed: AtomicU64,
    last_samples: [AtomicI16; MAX_CHANNELS],
}

impl AaudioSharedState {
    #[cfg(test)]
    pub(crate) fn new(channels: usize) -> Self {
        Self::with_watermarks(channels, 48_000, 0, 0, 0, 0)
    }

    /// Initializes shared state with the single adaptive low-latency watermark (default 10ms LAN
    /// baseline, dynamically adapting `8..=12ms` on LAN and `20..=35ms` on jittery WAN links).
    pub(crate) fn with_preroll(channels: usize, sample_rate: usize) -> Self {
        let ch = channels.clamp(1, MAX_CHANNELS);
        let sr = sample_rate.clamp(8_000, 192_000);
        let (preroll, soft, max_lat, trim_target) =
            Self::compute_watermarks(ch, sr, AAUDIO_INITIAL_TARGET_MS);
        Self::with_watermarks(ch, sr, preroll, soft, max_lat, trim_target)
    }

    fn compute_watermarks(ch: usize, sr: usize, target_ms: usize) -> (usize, usize, usize, usize) {
        Self::compute_watermarks_with_soft_extra(ch, sr, target_ms, SOFT_CATCHUP_START_EXTRA_MS)
    }

    fn compute_watermarks_with_soft_extra(
        ch: usize,
        sr: usize,
        target_ms: usize,
        soft_extra_ms: usize,
    ) -> (usize, usize, usize, usize) {
        let clamped_ms = target_ms.clamp(AAUDIO_MIN_TARGET_MS, AAUDIO_MAX_TARGET_MS);
        let preroll = ((sr * clamped_ms) / 1000 * ch).min(PCM16_RING_CAPACITY / 4);
        let clamped_soft_extra = soft_extra_ms.max(SOFT_CATCHUP_MIN_EXTRA_MS);
        let trim_extra_ms = (clamped_soft_extra / 2).clamp(6, TRIM_TARGET_EXTRA_MS);
        let trim_ms = clamped_ms + trim_extra_ms;
        let soft_ms = clamped_ms + clamped_soft_extra;
        let max_ms = (clamped_ms + HARD_TRIM_EXTRA_MS).clamp(80, 175);
        let max_lat = ((sr * max_ms) / 1000 * ch).min(PCM16_RING_CAPACITY * 3 / 4);
        let trim_target = ((sr * trim_ms) / 1000 * ch).max(preroll).min(max_lat);
        let soft = ((sr * soft_ms) / 1000 * ch).max(trim_target).min(max_lat);
        (
            (preroll / ch) * ch,
            (soft / ch) * ch,
            (max_lat / ch) * ch,
            (trim_target / ch) * ch,
        )
    }

    fn with_watermarks(
        channels: usize,
        sample_rate: usize,
        preroll_samples: usize,
        soft_catchup_samples: usize,
        max_latency_samples: usize,
        trim_target_samples: usize,
    ) -> Self {
        let ch = channels.clamp(1, MAX_CHANNELS);
        let sr = sample_rate.clamp(8_000, 192_000);
        let aligned_preroll = (preroll_samples / ch) * ch;
        let aligned_soft = (soft_catchup_samples / ch) * ch;
        let aligned_max = (max_latency_samples / ch) * ch;
        let aligned_trim = (trim_target_samples / ch) * ch;
        Self {
            ring: Pcm16SpscRing::new(),
            producer_opus: Mutex::new(None),
            sample_rate: sr,
            channels: ch,
            preroll_samples: AtomicUsize::new(aligned_preroll),
            soft_catchup_samples: AtomicUsize::new(aligned_soft),
            max_latency_samples: AtomicUsize::new(aligned_max),
            trim_target_samples: AtomicUsize::new(aligned_trim),
            primed: AtomicBool::new(aligned_preroll == 0),
            muted: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            flush_pending: AtomicBool::new(false),
            flush_to_write_pos: AtomicUsize::new(0),
            actual_performance_mode: AtomicI32::new(-1),
            actual_sharing_mode: AtomicI32::new(-1),
            actual_frames_per_burst: AtomicI32::new(0),
            underrun_callbacks: AtomicU64::new(0),
            full_ring_drops: AtomicU64::new(0),
            soft_catchup_frames_trimmed: AtomicU64::new(0),
            last_samples: [AtomicI16::new(0), AtomicI16::new(0)],
        }
    }

    /// Updates the single adaptive target watermark (`8..=70ms`) lock-free from the producer side.
    #[allow(dead_code)]
    pub(crate) fn update_adaptive_target_ms(&self, target_ms: usize) {
        self.update_adaptive_watermarks(target_ms, SOFT_CATCHUP_START_EXTRA_MS);
    }

    pub(crate) fn update_adaptive_watermarks(&self, target_ms: usize, soft_extra_ms: usize) {
        let (preroll, soft, max_lat, trim_target) = Self::compute_watermarks_with_soft_extra(
            self.channels,
            self.sample_rate,
            target_ms,
            soft_extra_ms,
        );
        self.preroll_samples.store(preroll, Ordering::Relaxed);
        self.soft_catchup_samples.store(soft, Ordering::Relaxed);
        self.max_latency_samples.store(max_lat, Ordering::Relaxed);
        self.trim_target_samples
            .store(trim_target, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn target_watermark_ms(&self) -> usize {
        let samples = self.preroll_samples.load(Ordering::Relaxed);
        if samples == 0 || self.sample_rate == 0 || self.channels == 0 {
            return 0;
        }
        (samples * 1000) / (self.sample_rate * self.channels)
    }

    /// Resets transient flags & ring indices while NO AAudio stream callback is running so
    /// `AaudioPcmSink::open_with_options()` can reuse ONE 64 KiB SPSC ring across all fallback modes.
    pub(crate) fn reset_for_reopen(&self) {
        self.ring.reset_stopped();
        let preroll = self.preroll_samples.load(Ordering::Relaxed);
        self.primed.store(preroll == 0, Ordering::Release);
        self.muted.store(false, Ordering::Release);
        self.disconnected.store(false, Ordering::Release);
        self.stopped.store(false, Ordering::Release);
        self.flush_pending.store(false, Ordering::Release);
        self.flush_to_write_pos.store(0, Ordering::Release);
        self.actual_performance_mode.store(-1, Ordering::Release);
        self.actual_sharing_mode.store(-1, Ordering::Release);
        self.actual_frames_per_burst.store(0, Ordering::Release);
        self.underrun_callbacks.store(0, Ordering::Relaxed);
        self.full_ring_drops.store(0, Ordering::Relaxed);
        self.soft_catchup_frames_trimmed.store(0, Ordering::Relaxed);
        for slot in &self.last_samples {
            slot.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn is_disconnected_or_stopped(&self) -> bool {
        self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire)
    }

    /// Non-blocking producer write, aligned to whole `self.channels` frames so an odd stereo
    /// sample count can never desync L/R phase. Returns samples written, or `-1` if closed.
    pub(crate) fn write_pcm16(&self, pcm: &[i16]) -> i32 {
        if self.is_disconnected_or_stopped() {
            return -1;
        }
        let _guard = self.producer_opus.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_disconnected_or_stopped() {
            return -1;
        }
        let written = self.ring.push_aligned(pcm, self.channels);
        if written == 0 && pcm.len() >= self.channels {
            self.full_ring_drops.fetch_add(1, Ordering::Relaxed);
        }
        written.min(i32::MAX as usize) as i32
    }

    /// Producer-side zero-IPC pure-Rust Opus decode (or native 10ms/20ms PLC when `opus_bytes` is
    /// `None` / empty) directly into the lock-free AAudio SPSC ring.
    ///
    /// Return codes:
    /// - `> 0`: PCM16 samples (`frames * channels`) written into the ring.
    /// - `0`: ring temporarily full (whole-frame drop; stream healthy).
    /// - `-1`: AAudio stream disconnected or stopped.
    /// - `-2`: unsupported/mismatched `sample_rate`/`channels` or Opus decode error.
    pub(crate) fn write_opus(
        &self,
        opus_bytes: Option<&[u8]>,
        sample_rate: i32,
        channels: i32,
    ) -> i32 {
        if self.is_disconnected_or_stopped() {
            return -1;
        }
        if !matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
            || !(1..=MAX_CHANNELS as i32).contains(&channels)
        {
            return -2;
        }
        let ch = channels as usize;
        if ch != self.channels
            || (self.sample_rate != 0 && sample_rate as usize != self.sample_rate)
        {
            return -2;
        }

        let mut opus_slot = self.producer_opus.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_disconnected_or_stopped() {
            return -1;
        }
        let needs_init = opus_slot
            .as_ref()
            .is_none_or(|dec| dec.sample_rate != sample_rate || dec.channels != ch);
        if needs_init {
            let Ok(dec) = OpusProducerDecoder::new(sample_rate, ch) else {
                return -2;
            };
            *opus_slot = Some(dec);
        }
        let Some(dec) = opus_slot.as_mut() else {
            return -2;
        };
        let Ok(pcm) = dec.decode_into_i16(opus_bytes) else {
            return -2;
        };
        let written = self.ring.push_aligned(pcm, self.channels);
        if written == 0 && pcm.len() >= self.channels {
            self.full_ring_drops.fetch_add(1, Ordering::Relaxed);
        }
        written.min(i32::MAX as usize) as i32
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    /// Lock-free producer-side flush (for `pauseAndFlush`): resets Opus decoder filter state,
    /// re-arms pre-roll, and marks all currently queued SPSC samples for immediate consumer-thread
    /// discard on the next hardware callback without violating SPSC ownership.
    pub(crate) fn flush(&self) {
        let mut opus_slot = self.producer_opus.lock().unwrap_or_else(|e| e.into_inner());
        *opus_slot = None;
        let w = self.ring.write_pos_raw();
        self.flush_to_write_pos.store(w, Ordering::Release);
        self.flush_pending.store(true, Ordering::Release);
        if self.preroll_samples.load(Ordering::Relaxed) > 0 {
            self.primed.store(false, Ordering::Release);
        }
    }

    pub(crate) fn effective_available_read(&self) -> usize {
        if self.flush_pending.load(Ordering::Acquire) {
            let target = self.flush_to_write_pos.load(Ordering::Acquire);
            self.ring
                .write_pos_raw()
                .wrapping_sub(target)
                .min(PCM16_RING_CAPACITY)
        } else {
            self.ring.available_read()
        }
    }

    pub(crate) fn set_stream_attributes(
        &self,
        performance_mode: i32,
        sharing_mode: i32,
        frames_per_burst: i32,
    ) {
        self.actual_performance_mode
            .store(performance_mode, Ordering::Release);
        self.actual_sharing_mode
            .store(sharing_mode, Ordering::Release);
        self.actual_frames_per_burst
            .store(frames_per_burst, Ordering::Release);
    }

    pub(crate) fn telemetry_snapshot(&self) -> AaudioTelemetrySnapshot {
        let perf = self.actual_performance_mode.load(Ordering::Acquire);
        let sharing = self.actual_sharing_mode.load(Ordering::Acquire);
        let burst = self.actual_frames_per_burst.load(Ordering::Acquire);
        let avail_samples = self.effective_available_read();
        let ring_ms_x10 = if self.sample_rate > 0 && self.channels > 0 {
            let frames = avail_samples / self.channels;
            ((frames as u64 * 10_000) / self.sample_rate as u64).min(u64::from(u16::MAX)) as u16
        } else {
            0
        };
        let underruns = self
            .underrun_callbacks
            .load(Ordering::Relaxed)
            .min(u64::from(u32::MAX)) as u32;
        AaudioTelemetrySnapshot {
            performance_mode: perf,
            sharing_mode: sharing,
            is_exclusive: sharing == AAUDIO_SHARING_MODE_EXCLUSIVE,
            frames_per_burst: burst,
            ring_ms_x10,
            underruns,
        }
    }

    pub(crate) fn mark_disconnected(&self) {
        self.disconnected.store(true, Ordering::Release);
    }

    /// Pure real-time callback renderer for `AAUDIO_FORMAT_PCM_I16` (lock-free, allocation-free,
    /// panic-free). Returns `true` to continue streaming, `false` to stop.
    pub(crate) fn render_callback_buffer(&self, dst: &mut [i16]) -> bool {
        self.render_callback_chunked(dst.len(), |offset, chunk| {
            dst[offset..offset + chunk.len()].copy_from_slice(chunk);
        })
    }

    /// Pure real-time callback renderer for `AAUDIO_FORMAT_PCM_FLOAT` (lock-free, allocation-free,
    /// panic-free). Hoists stopped/muted/primed/trim/underrun decisions ONCE per hardware callback
    /// across bounded stack chunks so concurrent producer writes cannot split callback state.
    pub(crate) fn render_callback_buffer_f32(&self, dst_f32: &mut [f32]) -> bool {
        self.render_callback_chunked(dst_f32.len(), |offset, chunk| {
            for (i, &sample) in chunk.iter().enumerate() {
                dst_f32[offset + i] = f32::from(sample) * (1.0 / 32768.0);
            }
        })
    }

    /// Single-decision lock-free, stack-chunked callback state machine shared by both PCM_I16 and
    /// PCM_FLOAT AAudio callbacks.
    fn render_callback_chunked<F>(&self, total_samples: usize, mut emit_chunk: F) -> bool
    where
        F: FnMut(usize, &[i16]),
    {
        let emit_silence = |emit: &mut F, start: usize, len: usize| {
            let zeros = [0i16; CALLBACK_CHUNK_SAMPLES];
            let mut off = 0usize;
            while off < len {
                let take = (len - off).min(CALLBACK_CHUNK_SAMPLES);
                emit(start + off, &zeros[..take]);
                off += take;
            }
        };

        if self.stopped.load(Ordering::Acquire) {
            emit_silence(&mut emit_chunk, 0, total_samples);
            return false;
        }
        let ch = self.channels.clamp(1, MAX_CHANNELS);
        let preroll = self.preroll_samples.load(Ordering::Relaxed);
        let soft_catchup = self.soft_catchup_samples.load(Ordering::Relaxed);
        let max_latency = self.max_latency_samples.load(Ordering::Relaxed);
        let trim_target = self.trim_target_samples.load(Ordering::Relaxed);

        if self.flush_pending.swap(false, Ordering::AcqRel) {
            let target = self.flush_to_write_pos.load(Ordering::Acquire);
            self.ring.advance_read_to(target);
            if preroll > 0 {
                self.primed.store(false, Ordering::Relaxed);
            }
            for slot in self.last_samples.iter().take(ch) {
                slot.store(0, Ordering::Relaxed);
            }
        }

        let total_frames = total_samples / ch;
        let usable_samples = total_frames * ch;
        if usable_samples == 0 {
            emit_silence(&mut emit_chunk, 0, total_samples);
            return true;
        }

        let aligned_chunk_frames = (CALLBACK_CHUNK_SAMPLES / ch).max(1);
        let mut tmp = [0i16; CALLBACK_CHUNK_SAMPLES];
        let mut prev_last = [0i16; MAX_CHANNELS];
        for (c, slot) in prev_last.iter_mut().take(ch).enumerate() {
            *slot = self.last_samples[c].load(Ordering::Relaxed);
        }

        if self.muted.load(Ordering::Acquire) {
            let _ = self.ring.skip(usable_samples);
            if preroll > 0 {
                self.primed.store(false, Ordering::Relaxed);
            }
            let any_nonzero = prev_last.iter().take(ch).any(|&v| v != 0);
            let fade_frames = if any_nonzero {
                total_frames.min(UNDERRUN_FADE_FRAMES)
            } else {
                0
            };
            let mut frame_off = 0usize;
            while frame_off < total_frames {
                let chunk_frames = (total_frames - frame_off).min(aligned_chunk_frames);
                let chunk_samples = chunk_frames * ch;
                if frame_off >= fade_frames {
                    tmp[..chunk_samples].fill(0);
                } else {
                    for lf in 0..chunk_frames {
                        let f = frame_off + lf;
                        let base = lf * ch;
                        if f < fade_frames {
                            let rem = (fade_frames - 1 - f) as i32;
                            let denom = fade_frames as i32;
                            for c in 0..ch {
                                tmp[base + c] = ((prev_last[c] as i32 * rem) / denom) as i16;
                            }
                        } else {
                            tmp[base..base + ch].fill(0);
                        }
                    }
                }
                emit_chunk(frame_off * ch, &tmp[..chunk_samples]);
                frame_off += chunk_frames;
            }
            if usable_samples < total_samples {
                emit_silence(
                    &mut emit_chunk,
                    usable_samples,
                    total_samples - usable_samples,
                );
            }
            for slot in self.last_samples.iter().take(ch) {
                slot.store(0, Ordering::Relaxed);
            }
            return true;
        }

        if preroll > 0 && !self.primed.load(Ordering::Relaxed) {
            if self.ring.available_read() < preroll {
                emit_silence(&mut emit_chunk, 0, total_samples);
                return true;
            }
            self.primed.store(true, Ordering::Relaxed);
        }

        let mut trim_old_buf = [0i16; SOFT_TRIM_CROSSFADE_FRAMES * MAX_CHANNELS];
        let mut trim_fade_frames = 0usize;
        let mut soft_decimate_extra_frames = 0usize;

        let avail_before = self.ring.available_read();
        if max_latency > 0 && avail_before > max_latency {
            let excess_frames = avail_before.saturating_sub(trim_target) / ch;
            if excess_frames > 0 {
                let desired_fade = total_frames
                    .min(SOFT_TRIM_CROSSFADE_FRAMES)
                    .min(excess_frames);
                let popped_old = if desired_fade > 0 {
                    self.ring.pop_slice(&mut trim_old_buf[..desired_fade * ch]) / ch
                } else {
                    0
                };
                let skip_frames = excess_frames.saturating_sub(popped_old);
                if skip_frames > 0 {
                    let _ = self.ring.skip(skip_frames * ch);
                }
                trim_fade_frames = popped_old;
                self.soft_catchup_frames_trimmed
                    .fetch_add(excess_frames as u64, Ordering::Relaxed);
            }
        } else if soft_catchup > 0 && avail_before > soft_catchup {
            let avail_frames_now = avail_before / ch;
            let trim_target_frames = trim_target / ch;
            let soft_catchup_frames = soft_catchup / ch;
            let excess_frames = avail_frames_now.saturating_sub(trim_target_frames);
            let spare_frames = avail_frames_now.saturating_sub(total_frames);
            if total_frames >= 2 && excess_frames > 0 && spare_frames > 0 {
                let max_extra_per_cb = (SOFT_CATCHUP_CHUNK_EXTRA_SAMPLES / ch).max(1);
                // Normal drift trims smoothly at ~3.1% (`total_frames / 32`); when a post-burst
                // ring backlog sits >= 20ms above `soft_catchup`, step smoothly up to ~5.0%
                // (`total_frames / 20`, still pitch-imperceptible linear interpolation) so
                // 80–100ms spikes drain cleanly back to target without parking or hard-trimming.
                let burst_backlog_frames = (self.sample_rate * 20) / 1000;
                let divisor = if avail_frames_now.saturating_sub(soft_catchup_frames)
                    >= burst_backlog_frames
                {
                    20
                } else {
                    32
                };
                soft_decimate_extra_frames = (total_frames / divisor)
                    .max(1)
                    .min(excess_frames)
                    .min(spare_frames)
                    .min(max_extra_per_cb);
            }
        }

        let avail_frames = self.ring.available_read() / ch;
        let frames_to_pop = total_frames.min(avail_frames);
        trim_fade_frames = trim_fade_frames.min(frames_to_pop);
        let underran = frames_to_pop < total_frames;
        if underran {
            soft_decimate_extra_frames = 0;
        }
        let underrun_frames = total_frames - frames_to_pop;
        let underrun_fade_frames = if underran {
            underrun_frames.min(UNDERRUN_FADE_FRAMES)
        } else {
            0
        };

        let mut last_emitted = prev_last;
        let mut frame_off = 0usize;
        let mut remaining_soft_extra = soft_decimate_extra_frames;
        let mut src_decim_buf = [0i16; CALLBACK_CHUNK_SAMPLES + SOFT_CATCHUP_CHUNK_EXTRA_SAMPLES];

        while frame_off < total_frames {
            let chunk_frames = (total_frames - frame_off).min(aligned_chunk_frames);
            let chunk_samples = chunk_frames * ch;

            let pop_frames = frames_to_pop.saturating_sub(frame_off).min(chunk_frames);
            let pop_samples = pop_frames * ch;
            if pop_samples > 0 {
                if remaining_soft_extra > 0 && pop_frames >= 2 && trim_fade_frames == 0 {
                    let max_chunk_extra = (SOFT_CATCHUP_CHUNK_EXTRA_SAMPLES / ch).max(1);
                    let chunk_extra = remaining_soft_extra.min(max_chunk_extra);
                    let in_frames = pop_frames + chunk_extra;
                    let in_samples = in_frames * ch;
                    let got = self.ring.pop_slice(&mut src_decim_buf[..in_samples]);
                    let got_frames = got / ch;
                    if got_frames > pop_frames {
                        let den = (pop_frames - 1) as i64;
                        let span = (got_frames - 1) as i64;
                        for out_i in 0..pop_frames {
                            let num = (out_i as i64) * span;
                            let src_i = (num / den) as usize;
                            let rem = num % den;
                            let next_i = (src_i + 1).min(got_frames - 1);
                            let dst_base = out_i * ch;
                            let s0_base = src_i * ch;
                            let s1_base = next_i * ch;
                            for c in 0..ch {
                                let s0 = i64::from(src_decim_buf[s0_base + c]);
                                let s1 = i64::from(src_decim_buf[s1_base + c]);
                                tmp[dst_base + c] = ((s0 * (den - rem) + s1 * rem) / den) as i16;
                            }
                        }
                        let trimmed_here = got_frames - pop_frames;
                        remaining_soft_extra = remaining_soft_extra.saturating_sub(trimmed_here);
                        self.soft_catchup_frames_trimmed
                            .fetch_add(trimmed_here as u64, Ordering::Relaxed);
                    } else {
                        let copy_len = got.min(pop_samples);
                        tmp[..copy_len].copy_from_slice(&src_decim_buf[..copy_len]);
                        if copy_len < pop_samples {
                            tmp[copy_len..pop_samples].fill(0);
                        }
                        remaining_soft_extra = 0;
                    }
                } else {
                    let got = self.ring.pop_slice(&mut tmp[..pop_samples]);
                    if got < pop_samples {
                        tmp[got..pop_samples].fill(0);
                    }
                }

                if frame_off < trim_fade_frames {
                    let ramp_end = (trim_fade_frames - frame_off).min(pop_frames);
                    let denom = (trim_fade_frames + 1) as i32;
                    for lf in 0..ramp_end {
                        let f = frame_off + lf;
                        let num = (f + 1) as i32;
                        let base = lf * ch;
                        let old_base = f * ch;
                        for c in 0..ch {
                            let old_v = i32::from(trim_old_buf[old_base + c]);
                            let new_v = i32::from(tmp[base + c]);
                            tmp[base + c] = ((old_v * (denom - num) + new_v * num) / denom) as i16;
                        }
                    }
                }
                let last_base = pop_samples - ch;
                last_emitted[..ch].copy_from_slice(&tmp[last_base..last_base + ch]);
            }

            if pop_frames < chunk_frames {
                let any_nonzero = last_emitted.iter().take(ch).any(|&v| v != 0);
                for lf in pop_frames..chunk_frames {
                    let f = frame_off + lf;
                    let uf = f - frames_to_pop;
                    let base = lf * ch;
                    if any_nonzero && uf < underrun_fade_frames {
                        let rem = (underrun_fade_frames - 1 - uf) as i32;
                        let denom = underrun_fade_frames as i32;
                        for c in 0..ch {
                            tmp[base + c] = ((last_emitted[c] as i32 * rem) / denom) as i16;
                        }
                    } else {
                        tmp[base..base + ch].fill(0);
                    }
                }
            }

            emit_chunk(frame_off * ch, &tmp[..chunk_samples]);
            frame_off += chunk_frames;
        }

        if usable_samples < total_samples {
            emit_silence(
                &mut emit_chunk,
                usable_samples,
                total_samples - usable_samples,
            );
        }

        if underran {
            self.underrun_callbacks.fetch_add(1, Ordering::Relaxed);
            let wan_reprime_threshold =
                ((self.sample_rate * AAUDIO_WAN_REPRIME_MIN_MS) / 1000) * ch;
            if preroll > 0 && (frames_to_pop == 0 || preroll >= wan_reprime_threshold) {
                self.primed.store(false, Ordering::Relaxed);
            }
            for slot in self.last_samples.iter().take(ch) {
                slot.store(0, Ordering::Relaxed);
            }
        } else {
            for (slot, &val) in self.last_samples.iter().zip(last_emitted.iter()).take(ch) {
                slot.store(val, Ordering::Relaxed);
            }
        }
        true
    }
}

/// Outcome of feeding an incoming QUIC `AudioFrame` directly into Rust [`NativeAudioPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectAudioOutcome {
    /// Decoded and consumed inside Rust (ZERO JNI hop, ZERO `byte[]` allocation).
    Consumed,
    /// Native AAudio stream disconnected or closed; caller should clear attachment and fall back
    /// to JVM `emit_audio` (`VelaAudioPlayer` / `AudioTrack`).
    Disconnected,
    /// Incoming frame format differs from the attached AAudio stream (e.g. 24kHz mono Live TTS
    /// arriving while 48kHz stereo desktop AAudio is attached); keep direct handle attached and
    /// route this packet to JVM `emit_audio`.
    FormatMismatch,
}

#[inline]
fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    (sample * 32768.0).clamp(-32768.0, 32767.0).round() as i16
}

/// Pure-Rust zero-JNI audio intake decoder (`rusty-opus::OpusDecoder` + direct LE PCM16) feeding
/// directly into [`AaudioSharedState`]'s single adaptive SPSC ring with RFC 3550 EWMA jitter
/// tracking (immune to WASAPI silence pauses) and real Opus PLC on continuous sequence gaps.
pub(crate) struct NativeAudioPipeline {
    shared: Arc<AaudioSharedState>,
    sample_rate: usize,
    channels: usize,
    opus_decoder: Option<OpusDecoder>,
    f32_scratch: Vec<f32>,
    pcm16_scratch: Vec<i16>,
    seq_initialized: bool,
    expected_seq: u32,
    last_frame_samples: usize,
    has_timing: bool,
    last_pts_us: u64,
    jitter_tracker: vela_transport::playout_pacer::AdaptiveAudioJitterTracker,
    last_underrun_callbacks: u64,
    frames_decoded: u64,
    plc_frames_emitted: u64,
    decode_errors: u64,
}

impl NativeAudioPipeline {
    pub(crate) fn new(shared: Arc<AaudioSharedState>, sample_rate: usize, channels: usize) -> Self {
        let ch = channels.clamp(1, MAX_CHANNELS);
        let sr = sample_rate.clamp(8_000, 192_000);
        let default_20ms = (sr / 50).clamp(120, MAX_OPUS_FRAME_SAMPLES);
        let initial_underruns = shared.underrun_callbacks.load(Ordering::Relaxed);
        Self {
            shared,
            sample_rate: sr,
            channels: ch,
            opus_decoder: None,
            f32_scratch: vec![0.0f32; MAX_OPUS_FRAME_SAMPLES * ch],
            pcm16_scratch: vec![0i16; MAX_OPUS_FRAME_SAMPLES * ch],
            seq_initialized: false,
            expected_seq: 0,
            last_frame_samples: default_20ms,
            has_timing: false,
            last_pts_us: 0,
            jitter_tracker: vela_transport::playout_pacer::AdaptiveAudioJitterTracker::new(),
            last_underrun_callbacks: initial_underruns,
            frames_decoded: 0,
            plc_frames_emitted: 0,
            decode_errors: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    #[cfg(test)]
    pub(crate) fn plc_frames_emitted(&self) -> u64 {
        self.plc_frames_emitted
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn decode_errors(&self) -> u64 {
        self.decode_errors
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn ewma_jitter_ms(&self) -> f32 {
        self.jitter_tracker.ewma_jitter_ms()
    }

    pub(crate) fn reset_stream_tracking(&mut self) {
        self.seq_initialized = false;
        self.expected_seq = 0;
        self.has_timing = false;
        self.last_pts_us = 0;
        self.jitter_tracker.reset_stream();
        self.opus_decoder = None;
        self.last_underrun_callbacks = self.shared.underrun_callbacks.load(Ordering::Relaxed);
    }

    /// Fully resets stream tracking, network jitter envelopes, and shared ring watermarks on
    /// explicit transport flush / roam / host switch so a clean LAN/USB path starts at `10ms`
    /// without inheriting stale 5G cushions.
    pub(crate) fn reset_all_tracking(&mut self) {
        self.reset_stream_tracking();
        self.jitter_tracker.reset_all();
        self.shared
            .update_adaptive_watermarks(AAUDIO_INITIAL_TARGET_MS, SOFT_CATCHUP_START_EXTRA_MS);
    }

    fn observe_arrival_and_adapt(&mut self, pts_us: u64, now_ms: u64, is_silence_pause: bool) {
        let cur_underruns = self.shared.underrun_callbacks.load(Ordering::Relaxed);
        let underrun_delta = if is_silence_pause {
            self.last_underrun_callbacks = cur_underruns;
            0
        } else {
            let delta = cur_underruns.saturating_sub(self.last_underrun_callbacks);
            self.last_underrun_callbacks = cur_underruns;
            delta
        };
        self.last_pts_us = pts_us;
        self.has_timing = true;

        // Shared wall-clock slow-decay jitter & burst tracker (`vela_transport::playout_pacer`):
        // - Clean LAN/USB (`0..2ms` jitter) -> `8..=12ms` target (zero added LAN latency)
        // - WAN/5G + 20ms WASAPI bursts + 35–55ms radio spikes -> holds cushion steadily across
        //   multi-second intervals instead of forgetting in 160ms and repeating underruns.
        let (target_ms, soft_extra_ms) =
            self.jitter_tracker
                .observe(pts_us, now_ms, is_silence_pause, underrun_delta);
        if !is_silence_pause {
            self.shared
                .update_adaptive_watermarks(target_ms, soft_extra_ms);
        }
    }

    fn ensure_opus_decoder(&mut self) -> Option<&mut OpusDecoder> {
        if self.opus_decoder.is_none() {
            let dec = OpusDecoder::new(self.sample_rate as i32, self.channels).ok()?;
            self.opus_decoder = Some(dec);
        }
        self.opus_decoder.as_mut()
    }

    fn push_f32_decoded(&mut self, frame_samples: usize) -> i32 {
        let total_samples = (frame_samples * self.channels).min(self.pcm16_scratch.len());
        for i in 0..total_samples {
            self.pcm16_scratch[i] = f32_to_i16(self.f32_scratch[i]);
        }
        self.shared
            .write_pcm16(&self.pcm16_scratch[..total_samples])
    }

    /// Ingests one incoming QUIC `AudioFrame` directly into the pure-Rust decoder and lock-free
    /// AAudio SPSC ring.
    pub(crate) fn ingest_frame(
        &mut self,
        header: AudioFrameHeader,
        payload: &[u8],
        now_ms: u64,
    ) -> DirectAudioOutcome {
        if self.shared.is_disconnected_or_stopped() {
            return DirectAudioOutcome::Disconnected;
        }
        if header.sample_rate as usize != self.sample_rate
            || header.channels as usize != self.channels
        {
            return DirectAudioOutcome::FormatMismatch;
        }
        if payload.is_empty() {
            return DirectAudioOutcome::Consumed;
        }
        if header.codec == AudioCodec::Opus
            && !matches!(self.sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
        {
            return DirectAudioOutcome::FormatMismatch;
        }

        let is_silence_pause = self.has_timing
            && header.pts_us > self.last_pts_us
            && (header.pts_us - self.last_pts_us) > SILENCE_PAUSE_GAP_US;

        let mut missing_frames: u32 = 0;
        if !self.seq_initialized {
            self.seq_initialized = true;
            self.expected_seq = header.seq.wrapping_add(1);
        } else {
            let diff = header.seq.wrapping_sub(self.expected_seq) as i32;
            let backward_pts = self.has_timing
                && header.pts_us < self.last_pts_us
                && (self.last_pts_us - header.pts_us > BACKWARD_PTS_RESET_THRESHOLD_US
                    || (header.pts_us == 0 && self.last_pts_us > 0));
            if backward_pts || diff.unsigned_abs() > 96 {
                self.reset_stream_tracking();
                self.seq_initialized = true;
                self.expected_seq = header.seq.wrapping_add(1);
            } else if diff < 0 {
                return DirectAudioOutcome::Consumed;
            } else {
                missing_frames = if is_silence_pause { 0 } else { diff as u32 };
                self.expected_seq = header.seq.wrapping_add(1);
            }
        }

        self.observe_arrival_and_adapt(header.pts_us, now_ms, is_silence_pause);

        if self.shared.muted.load(Ordering::Acquire) {
            return DirectAudioOutcome::Consumed;
        }

        match header.codec {
            AudioCodec::Opus => {
                if self.ensure_opus_decoder().is_none() {
                    return DirectAudioOutcome::FormatMismatch;
                }
                if missing_frames > 0 && missing_frames <= MAX_PLC_FRAMES {
                    let plc_frames = self.last_frame_samples.clamp(
                        (self.sample_rate / 200).max(1),
                        (self.sample_rate / 25).min(MAX_OPUS_FRAME_SAMPLES),
                    );
                    for _ in 0..missing_frames {
                        let decoded = match self.opus_decoder.as_mut() {
                            Some(dec) => dec.decode(&[], plc_frames, &mut self.f32_scratch),
                            None => break,
                        };
                        if let Ok(n) = decoded
                            && n > 0
                        {
                            self.plc_frames_emitted = self.plc_frames_emitted.saturating_add(1);
                            if self.push_f32_decoded(n) < 0 {
                                return DirectAudioOutcome::Disconnected;
                            }
                        }
                    }
                }

                let decoded = match self.opus_decoder.as_mut() {
                    Some(dec) => dec.decode(payload, MAX_OPUS_FRAME_SAMPLES, &mut self.f32_scratch),
                    None => return DirectAudioOutcome::FormatMismatch,
                };
                match decoded {
                    Ok(n) if n > 0 => {
                        self.last_frame_samples = n.min(MAX_OPUS_FRAME_SAMPLES);
                        self.frames_decoded = self.frames_decoded.saturating_add(1);
                        if self.push_f32_decoded(n) < 0 {
                            return DirectAudioOutcome::Disconnected;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        self.decode_errors = self.decode_errors.saturating_add(1);
                        let plc_frames = self.last_frame_samples.clamp(
                            (self.sample_rate / 200).max(1),
                            (self.sample_rate / 25).min(MAX_OPUS_FRAME_SAMPLES),
                        );
                        if let Some(dec) = self.opus_decoder.as_mut()
                            && let Ok(n) = dec.decode(&[], plc_frames, &mut self.f32_scratch)
                            && n > 0
                        {
                            self.plc_frames_emitted = self.plc_frames_emitted.saturating_add(1);
                            if self.push_f32_decoded(n) < 0 {
                                return DirectAudioOutcome::Disconnected;
                            }
                        }
                    }
                }
                DirectAudioOutcome::Consumed
            }
            AudioCodec::Pcm16 => {
                let frame_bytes = self.channels * 2;
                let aligned_bytes = (payload.len() / frame_bytes) * frame_bytes;
                let total_samples = aligned_bytes / 2;
                if total_samples == 0 {
                    return DirectAudioOutcome::Consumed;
                }
                if self.pcm16_scratch.len() < total_samples {
                    self.pcm16_scratch.resize(total_samples, 0);
                }
                for (i, chunk) in payload[..aligned_bytes].chunks_exact(2).enumerate() {
                    self.pcm16_scratch[i] = i16::from_le_bytes([chunk[0], chunk[1]]);
                }
                self.last_frame_samples =
                    (total_samples / self.channels).clamp(1, MAX_OPUS_FRAME_SAMPLES);
                self.frames_decoded = self.frames_decoded.saturating_add(1);
                if self
                    .shared
                    .write_pcm16(&self.pcm16_scratch[..total_samples])
                    < 0
                {
                    return DirectAudioOutcome::Disconnected;
                }
                DirectAudioOutcome::Consumed
            }
        }
    }
}

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, OnceLock};

    use vela_protocol::AudioFrameHeader;

    use super::{
        AaudioSharedState, AaudioTelemetrySnapshot, DirectAudioOutcome, NativeAudioPipeline,
    };

    const RTLD_NOW: c_int = 2;
    const AAUDIO_OK: i32 = 0;
    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;
    const AAUDIO_CALLBACK_RESULT_STOP: i32 = 1;

    #[repr(C)]
    struct AAudioStreamBuilder {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AAudioStream {
        _private: [u8; 0],
    }

    type FnDataCallback = unsafe extern "C" fn(
        stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32;

    type FnErrorCallback =
        unsafe extern "C" fn(stream: *mut AAudioStream, user_data: *mut c_void, error: i32);

    type FnCreateStreamBuilder =
        unsafe extern "C" fn(builder: *mut *mut AAudioStreamBuilder) -> i32;
    type FnBuilderDelete = unsafe extern "C" fn(builder: *mut AAudioStreamBuilder) -> i32;
    type FnBuilderSetInt = unsafe extern "C" fn(builder: *mut AAudioStreamBuilder, value: i32);
    type FnBuilderSetDataCallback = unsafe extern "C" fn(
        builder: *mut AAudioStreamBuilder,
        cb: FnDataCallback,
        user_data: *mut c_void,
    );
    type FnBuilderSetErrorCallback = unsafe extern "C" fn(
        builder: *mut AAudioStreamBuilder,
        cb: FnErrorCallback,
        user_data: *mut c_void,
    );
    type FnBuilderOpenStream = unsafe extern "C" fn(
        builder: *mut AAudioStreamBuilder,
        stream: *mut *mut AAudioStream,
    ) -> i32;
    type FnStreamResult = unsafe extern "C" fn(stream: *mut AAudioStream) -> i32;
    type FnStreamGetInt = unsafe extern "C" fn(stream: *mut AAudioStream) -> i32;
    type FnStreamSetBufferSize =
        unsafe extern "C" fn(stream: *mut AAudioStream, num_frames: i32) -> i32;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    #[derive(Clone, Copy)]
    struct AaudioSymbols {
        create_builder: FnCreateStreamBuilder,
        builder_delete: FnBuilderDelete,
        builder_set_direction: FnBuilderSetInt,
        builder_set_sample_rate: FnBuilderSetInt,
        builder_set_channel_count: FnBuilderSetInt,
        builder_set_format: FnBuilderSetInt,
        builder_set_sharing_mode: FnBuilderSetInt,
        builder_set_performance_mode: FnBuilderSetInt,
        builder_set_usage: Option<FnBuilderSetInt>,
        builder_set_data_callback: FnBuilderSetDataCallback,
        builder_set_error_callback: FnBuilderSetErrorCallback,
        builder_open_stream: FnBuilderOpenStream,
        stream_request_start: FnStreamResult,
        stream_request_stop: FnStreamResult,
        stream_close: FnStreamResult,
        stream_get_format: FnStreamGetInt,
        stream_get_channel_count: FnStreamGetInt,
        stream_get_sample_rate: Option<FnStreamGetInt>,
        stream_get_frames_per_burst: Option<FnStreamGetInt>,
        stream_get_performance_mode: Option<FnStreamGetInt>,
        stream_get_sharing_mode: Option<FnStreamGetInt>,
        stream_set_buffer_size_in_frames: Option<FnStreamSetBufferSize>,
    }

    unsafe fn load_sym<T: Copy>(lib: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = unsafe { dlsym(lib, name.as_ptr().cast::<c_char>()) };
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
        }
    }

    fn symbols() -> Option<&'static AaudioSymbols> {
        static SYMS: OnceLock<Option<AaudioSymbols>> = OnceLock::new();
        SYMS.get_or_init(|| unsafe {
            let lib = dlopen(c"libaaudio.so".as_ptr(), RTLD_NOW);
            if lib.is_null() {
                return None;
            }
            Some(AaudioSymbols {
                create_builder: load_sym(lib, b"AAudio_createStreamBuilder\0")?,
                builder_delete: load_sym(lib, b"AAudioStreamBuilder_delete\0")?,
                builder_set_direction: load_sym(lib, b"AAudioStreamBuilder_setDirection\0")?,
                builder_set_sample_rate: load_sym(lib, b"AAudioStreamBuilder_setSampleRate\0")?,
                builder_set_channel_count: load_sym(lib, b"AAudioStreamBuilder_setChannelCount\0")?,
                builder_set_format: load_sym(lib, b"AAudioStreamBuilder_setFormat\0")?,
                builder_set_sharing_mode: load_sym(lib, b"AAudioStreamBuilder_setSharingMode\0")?,
                builder_set_performance_mode: load_sym(
                    lib,
                    b"AAudioStreamBuilder_setPerformanceMode\0",
                )?,
                builder_set_usage: load_sym(lib, b"AAudioStreamBuilder_setUsage\0"),
                builder_set_data_callback: load_sym(lib, b"AAudioStreamBuilder_setDataCallback\0")?,
                builder_set_error_callback: load_sym(
                    lib,
                    b"AAudioStreamBuilder_setErrorCallback\0",
                )?,
                builder_open_stream: load_sym(lib, b"AAudioStreamBuilder_openStream\0")?,
                stream_request_start: load_sym(lib, b"AAudioStream_requestStart\0")?,
                stream_request_stop: load_sym(lib, b"AAudioStream_requestStop\0")?,
                stream_close: load_sym(lib, b"AAudioStream_close\0")?,
                stream_get_format: load_sym(lib, b"AAudioStream_getFormat\0")?,
                stream_get_channel_count: load_sym(lib, b"AAudioStream_getChannelCount\0")?,
                stream_get_sample_rate: load_sym(lib, b"AAudioStream_getSampleRate\0"),
                stream_get_frames_per_burst: load_sym(lib, b"AAudioStream_getFramesPerBurst\0"),
                stream_get_performance_mode: load_sym(lib, b"AAudioStream_getPerformanceMode\0"),
                stream_get_sharing_mode: load_sym(lib, b"AAudioStream_getSharingMode\0"),
                stream_set_buffer_size_in_frames: load_sym(
                    lib,
                    b"AAudioStream_setBufferSizeInFrames\0",
                ),
            })
        })
        .as_ref()
    }

    unsafe extern "C" fn aaudio_data_cb_i16(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32 {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_STOP;
        }
        let shared = unsafe { &*(user_data as *const AaudioSharedState) };
        let Some(total_samples) = (num_frames as usize).checked_mul(shared.channels) else {
            return AAUDIO_CALLBACK_RESULT_STOP;
        };
        let dst =
            unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<i16>(), total_samples) };
        if shared.render_callback_buffer(dst) {
            AAUDIO_CALLBACK_RESULT_CONTINUE
        } else {
            AAUDIO_CALLBACK_RESULT_STOP
        }
    }

    unsafe extern "C" fn aaudio_data_cb_f32(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32 {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_STOP;
        }
        let shared = unsafe { &*(user_data as *const AaudioSharedState) };
        let Some(total_samples) = (num_frames as usize).checked_mul(shared.channels) else {
            return AAUDIO_CALLBACK_RESULT_STOP;
        };
        let dst_f32 =
            unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<f32>(), total_samples) };
        if shared.render_callback_buffer_f32(dst_f32) {
            AAUDIO_CALLBACK_RESULT_CONTINUE
        } else {
            AAUDIO_CALLBACK_RESULT_STOP
        }
    }

    unsafe extern "C" fn aaudio_error_cb(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        _error: i32,
    ) {
        if !user_data.is_null() {
            let shared = unsafe { &*(user_data as *const AaudioSharedState) };
            shared.mark_disconnected();
        }
    }

    struct StreamResource {
        stream: *mut AAudioStream,
        callback_arc_raw: *const AaudioSharedState,
    }

    unsafe impl Send for StreamResource {}

    pub(crate) struct AaudioPcmSink {
        syms: &'static AaudioSymbols,
        shared: Arc<AaudioSharedState>,
        pipeline: Mutex<NativeAudioPipeline>,
        resource: Mutex<Option<StreamResource>>,
    }

    impl AaudioPcmSink {
        pub(crate) fn open(sample_rate: i32, channels: i32) -> Option<Self> {
            Self::open_with_options(sample_rate, channels, true)
        }

        pub(crate) fn open_with_options(
            sample_rate: i32,
            channels: i32,
            allow_exclusive: bool,
        ) -> Option<Self> {
            if !(8_000..=192_000).contains(&sample_rate) || !(1..=2).contains(&channels) {
                return None;
            }
            let syms = symbols()?;

            // Allocate ONE 64 KiB SPSC ring up front and reset it cleanly between fallback modes.
            let shared = Arc::new(AaudioSharedState::with_preroll(
                channels as usize,
                sample_rate as usize,
            ));
            let usage = super::aaudio_usage_for_exclusive(allow_exclusive);
            for &(sharing_mode, requested_format) in super::aaudio_open_attempts(allow_exclusive) {
                shared.reset_for_reopen();
                if let Some(res) = Self::try_open_mode(
                    syms,
                    &shared,
                    sample_rate,
                    channels,
                    sharing_mode,
                    requested_format,
                    usage,
                ) {
                    let pipeline = NativeAudioPipeline::new(
                        shared.clone(),
                        sample_rate as usize,
                        channels as usize,
                    );
                    return Some(Self {
                        syms,
                        shared,
                        pipeline: Mutex::new(pipeline),
                        resource: Mutex::new(Some(res)),
                    });
                }
            }
            None
        }

        fn try_open_mode(
            syms: &'static AaudioSymbols,
            shared: &Arc<AaudioSharedState>,
            sample_rate: i32,
            channels: i32,
            sharing_mode: i32,
            requested_format: i32,
            usage: i32,
        ) -> Option<StreamResource> {
            let mut builder: *mut AAudioStreamBuilder = ptr::null_mut();
            if unsafe { (syms.create_builder)(&mut builder) } != AAUDIO_OK || builder.is_null() {
                return None;
            }

            let data_cb: FnDataCallback = if requested_format == super::AAUDIO_FORMAT_PCM_FLOAT {
                aaudio_data_cb_f32
            } else {
                aaudio_data_cb_i16
            };
            let raw_user_data = Arc::into_raw(shared.clone());
            unsafe {
                (syms.builder_set_direction)(builder, AAUDIO_DIRECTION_OUTPUT);
                (syms.builder_set_sample_rate)(builder, sample_rate);
                (syms.builder_set_channel_count)(builder, channels);
                (syms.builder_set_format)(builder, requested_format);
                (syms.builder_set_sharing_mode)(builder, sharing_mode);
                (syms.builder_set_performance_mode)(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
                if let Some(set_usage) = syms.builder_set_usage {
                    set_usage(builder, usage);
                }
                (syms.builder_set_data_callback)(builder, data_cb, raw_user_data as *mut c_void);
                (syms.builder_set_error_callback)(
                    builder,
                    aaudio_error_cb,
                    raw_user_data as *mut c_void,
                );
            }

            let mut stream: *mut AAudioStream = ptr::null_mut();
            let open_res = unsafe { (syms.builder_open_stream)(builder, &mut stream) };
            unsafe {
                (syms.builder_delete)(builder);
            }

            if open_res != AAUDIO_OK || stream.is_null() {
                unsafe {
                    drop(Arc::from_raw(raw_user_data));
                }
                return None;
            }

            let actual_fmt = unsafe { (syms.stream_get_format)(stream) };
            let actual_ch = unsafe { (syms.stream_get_channel_count)(stream) };
            let actual_rate = syms
                .stream_get_sample_rate
                .map(|f| unsafe { f(stream) })
                .unwrap_or(sample_rate);
            if actual_fmt != requested_format || actual_ch != channels || actual_rate != sample_rate
            {
                unsafe {
                    (syms.stream_close)(stream);
                    drop(Arc::from_raw(raw_user_data));
                }
                return None;
            }

            let actual_burst = syms
                .stream_get_frames_per_burst
                .map(|f| unsafe { f(stream) })
                .unwrap_or(0);
            if let Some(set_buf) = syms.stream_set_buffer_size_in_frames
                && let Some(target_frames) = super::target_hal_buffer_frames(actual_burst)
            {
                let _ = unsafe { set_buf(stream, target_frames) };
            }
            let actual_perf = syms
                .stream_get_performance_mode
                .map(|f| unsafe { f(stream) })
                .unwrap_or(-1);
            let actual_sharing = syms
                .stream_get_sharing_mode
                .map(|f| unsafe { f(stream) })
                .unwrap_or(sharing_mode);
            shared.set_stream_attributes(actual_perf, actual_sharing, actual_burst);

            let start_res = unsafe { (syms.stream_request_start)(stream) };
            if start_res != AAUDIO_OK {
                unsafe {
                    (syms.stream_close)(stream);
                    drop(Arc::from_raw(raw_user_data));
                }
                return None;
            }

            Some(StreamResource {
                stream,
                callback_arc_raw: raw_user_data,
            })
        }

        pub(crate) fn is_disconnected_or_stopped(&self) -> bool {
            self.shared.is_disconnected_or_stopped()
        }

        pub(crate) fn ingest_audio_frame(
            &self,
            header: AudioFrameHeader,
            payload: &[u8],
            now_ms: u64,
        ) -> DirectAudioOutcome {
            let mut pipeline = self.pipeline.lock().unwrap_or_else(|e| e.into_inner());
            pipeline.ingest_frame(header, payload, now_ms)
        }

        pub(crate) fn write_pcm16(&self, pcm: &[i16]) -> i32 {
            self.shared.write_pcm16(pcm)
        }

        pub(crate) fn write_opus(
            &self,
            opus_bytes: Option<&[u8]>,
            sample_rate: i32,
            channels: i32,
        ) -> i32 {
            self.shared.write_opus(opus_bytes, sample_rate, channels)
        }

        pub(crate) fn set_muted(&self, muted: bool) {
            self.shared.set_muted(muted);
        }

        pub(crate) fn flush(&self) {
            self.shared.flush();
            self.pipeline
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset_all_tracking();
        }

        pub(crate) fn shared_state(&self) -> Arc<AaudioSharedState> {
            self.shared.clone()
        }

        pub(crate) fn telemetry_snapshot(&self) -> AaudioTelemetrySnapshot {
            self.shared.telemetry_snapshot()
        }

        pub(crate) fn close(&self) {
            self.shared.stopped.store(true, Ordering::Release);
            let taken = self
                .resource
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(res) = taken {
                unsafe {
                    let _ = (self.syms.stream_request_stop)(res.stream);
                    let _ = (self.syms.stream_close)(res.stream);
                    drop(Arc::from_raw(res.callback_arc_raw));
                }
            }
        }
    }

    impl Drop for AaudioPcmSink {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use imp::AaudioPcmSink;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use rusty_opus::{Application, OpusEncoder};
    use vela_protocol::{AudioCodec, AudioFrameHeader};

    use super::{
        AAUDIO_INITIAL_TARGET_MS, AAUDIO_MAX_TARGET_MS, AAUDIO_MIN_TARGET_MS,
        AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_SHARING_MODE_SHARED, AAUDIO_USAGE_GAME,
        AAUDIO_USAGE_MEDIA, AaudioSharedState, CachePaddedAtomicUsize, DirectAudioOutcome,
        NativeAudioPipeline, PCM16_RING_CAPACITY, Pcm16SpscRing, SOFT_TRIM_CROSSFADE_FRAMES,
        UNDERRUN_FADE_FRAMES, aaudio_open_attempts, aaudio_usage_for_exclusive,
        target_hal_buffer_frames,
    };

    #[test]
    fn spsc_ring_cache_line_isolation_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Pcm16SpscRing>();
        assert_send_sync::<AaudioSharedState>();
        assert_send_sync::<NativeAudioPipeline>();

        assert!(std::mem::align_of::<CachePaddedAtomicUsize>() >= 64);
        let ring = Pcm16SpscRing::new();
        let r_addr = std::ptr::addr_of!(ring.read_pos) as usize;
        let w_addr = std::ptr::addr_of!(ring.write_pos) as usize;
        assert!(
            r_addr.abs_diff(w_addr) >= 64,
            "read_pos ({r_addr:#x}) and write_pos ({w_addr:#x}) must sit on separate 64B cache lines"
        );
    }

    #[test]
    fn spsc_ring_fifo_wraparound_and_capacity_bounds() {
        let ring = Pcm16SpscRing::new();
        assert_eq!(ring.capacity(), PCM16_RING_CAPACITY);
        assert_eq!(ring.available_read(), 0);

        let mut next_val: i32 = 1;
        let mut expected_val: i32 = 1;
        for _round in 0..8 {
            let chunk: Vec<i16> = (0..5_000)
                .map(|_| {
                    let v = (next_val % 30_000) as i16;
                    next_val += 1;
                    v
                })
                .collect();
            let written = ring.push_slice(&chunk);
            assert_eq!(written, 5_000);

            let mut out = vec![0i16; 5_000];
            let read = ring.pop_slice(&mut out);
            assert_eq!(read, 5_000);
            for s in out {
                assert_eq!(s, (expected_val % 30_000) as i16);
                expected_val += 1;
            }
        }
        assert_eq!(ring.available_read(), 0);

        let huge = vec![42i16; PCM16_RING_CAPACITY + 128];
        assert_eq!(ring.push_slice(&huge), 0);
        assert_eq!(ring.available_read(), 0);
        let full = vec![42i16; PCM16_RING_CAPACITY];
        assert_eq!(ring.push_slice(&full), PCM16_RING_CAPACITY);
        assert_eq!(ring.push_slice(&[99i16; 16]), 0);
        assert_eq!(ring.available_read(), PCM16_RING_CAPACITY);
    }

    #[test]
    fn spsc_ring_concurrent_producer_consumer_preserves_exact_order() {
        let ring = Arc::new(Pcm16SpscRing::new());
        let total_samples = 120_000usize;
        let prod_ring = ring.clone();
        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut buf = [0i16; 480];
            while sent < total_samples {
                let n = (total_samples - sent).min(buf.len());
                for (i, slot) in buf.iter_mut().take(n).enumerate() {
                    *slot = (((sent + i) as u32) & 0x7FFF) as i16;
                }
                let mut offset = 0;
                while offset < n {
                    let w = prod_ring.push_slice(&buf[offset..n]);
                    if w == 0 {
                        std::thread::yield_now();
                    } else {
                        offset += w;
                    }
                }
                sent += n;
            }
        });

        let mut received = 0usize;
        let mut out = [0i16; 384];
        while received < total_samples {
            let r = ring.pop_slice(&mut out);
            if r == 0 {
                std::thread::yield_now();
                continue;
            }
            for &sample in out.iter().take(r) {
                assert_eq!(sample, ((received as u32) & 0x7FFF) as i16);
                received += 1;
            }
        }
        producer.join().unwrap();
        assert_eq!(ring.available_read(), 0);
    }

    #[test]
    fn underrun_fades_smoothly_to_silence_and_mute_drains_without_stale_burst() {
        let state = AaudioSharedState::new(2);

        let loud: Vec<i16> = (0..10).flat_map(|_| [16_000i16, -16_000i16]).collect();
        assert_eq!(state.write_pcm16(&loud), 20);

        let mut out = vec![0i16; 64 * 2];
        assert!(state.render_callback_buffer(&mut out));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 1);

        for f in 0..10 {
            assert_eq!(out[f * 2], 16_000);
            assert_eq!(out[f * 2 + 1], -16_000);
        }
        let mut prev_abs = 16_000i32;
        for f in 10..(10 + UNDERRUN_FADE_FRAMES) {
            let l = out[f * 2] as i32;
            let r = out[f * 2 + 1] as i32;
            assert!(l >= 0 && l <= prev_abs);
            assert!(r <= 0 && -r <= prev_abs);
            prev_abs = l;
        }
        for &s in &out[(10 + UNDERRUN_FADE_FRAMES) * 2..] {
            assert_eq!(s, 0);
        }

        out.fill(999);
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));

        let queued = vec![12_000i16; 128];
        assert_eq!(state.write_pcm16(&queued), 128);
        state.set_muted(true);
        let mut muted_out = vec![777i16; 128];
        assert!(state.render_callback_buffer(&mut muted_out));
        assert!(muted_out.iter().all(|&s| s == 0));
        assert_eq!(
            state.ring.available_read(),
            0,
            "muted callback must drain queued samples in real time"
        );

        state.mark_disconnected();
        assert_eq!(state.write_pcm16(&[1, 2, 3, 4]), -1);

        state.stopped.store(true, Ordering::Release);
        muted_out.fill(555);
        assert!(!state.render_callback_buffer(&mut muted_out));
        assert!(muted_out.iter().all(|&s| s == 0));
    }

    #[test]
    fn odd_stereo_write_preserves_lr_channel_alignment() {
        let state = AaudioSharedState::new(2);

        assert_eq!(state.write_pcm16(&[100, -100, 200, -200, 999]), 4);
        assert_eq!(state.write_pcm16(&[777]), 0);
        assert_eq!(state.write_pcm16(&[300, -300]), 2);

        let mut out = [0i16; 6];
        assert!(state.render_callback_buffer(&mut out));
        assert_eq!(out, [100, -100, 200, -200, 300, -300]);
        assert_eq!(state.ring.available_read(), 0);
    }

    #[test]
    fn adaptive_lan_watermark_primes_at_10ms_and_soft_catches_up_without_clicks() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        assert_eq!(state.target_watermark_ms(), AAUDIO_INITIAL_TARGET_MS);
        assert_eq!(state.preroll_samples.load(Ordering::Relaxed), 960);
        assert_eq!(target_hal_buffer_frames(192), Some(384));
        assert_eq!(target_hal_buffer_frames(0), None);
        assert_eq!(target_hal_buffer_frames(-1), None);

        let chunk_5ms = vec![4_000i16; 480];
        assert_eq!(state.write_pcm16(&chunk_5ms), 480);
        let mut out = vec![99i16; 384];
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 0);
        assert_eq!(state.ring.available_read(), 480);

        assert_eq!(state.write_pcm16(&chunk_5ms), 480);
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 4_000));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 0);

        let ramp_50ms: Vec<i16> = (0..2_400)
            .flat_map(|i| [(i * 4) as i16, -(i * 4) as i16])
            .collect();
        assert_eq!(state.write_pcm16(&ramp_50ms), 4_800);
        let avail_before = state.ring.available_read();
        let mut soft_out = vec![0i16; 384];
        assert!(state.render_callback_buffer(&mut soft_out));
        let consumed = avail_before - state.ring.available_read();
        assert!(
            consumed > 384 && consumed <= 384 + 32,
            "moderate excess must consume slightly more than 192 frames (~3% soft catchup), got {consumed} samples"
        );
        assert!(state.soft_catchup_frames_trimmed.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn burst_trim_applies_smooth_5ms_ola_crossfade_without_hard_step_click() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        let warm_20ms: Vec<i16> = (0..960).flat_map(|_| [20_000i16, -20_000i16]).collect();
        assert_eq!(state.write_pcm16(&warm_20ms), 1_920);
        let mut init_out = vec![0i16; 384];
        assert!(state.render_callback_buffer(&mut init_out));
        assert_eq!((init_out[382], init_out[383]), (20_000, -20_000));

        let inverted_20ms: Vec<i16> = (0..960).flat_map(|_| [-20_000i16, 20_000i16]).collect();
        for _ in 0..12 {
            let _ = state.write_pcm16(&inverted_20ms);
        }
        assert!(state.ring.available_read() > state.max_latency_samples.load(Ordering::Relaxed));

        let mut trimmed_out = vec![0i16; 512 * 2];
        assert!(state.render_callback_buffer(&mut trimmed_out));
        assert!(state.ring.available_read() <= state.trim_target_samples.load(Ordering::Relaxed));

        let max_allowed_step = (40_000 / (SOFT_TRIM_CROSSFADE_FRAMES as i32 + 1)) + 2;
        let mut prev_l = 20_000i32;
        let mut prev_r = -20_000i32;
        for f in 0..SOFT_TRIM_CROSSFADE_FRAMES {
            let l = trimmed_out[f * 2] as i32;
            let r = trimmed_out[f * 2 + 1] as i32;
            assert!(
                l < prev_l && (prev_l - l) <= max_allowed_step,
                "frame {f} left channel step too sharp: prev={prev_l}, cur={l}"
            );
            assert!(
                r > prev_r && (r - prev_r) <= max_allowed_step,
                "frame {f} right channel step too sharp: prev={prev_r}, cur={r}"
            );
            prev_l = l;
            prev_r = r;
        }
        let steady = SOFT_TRIM_CROSSFADE_FRAMES * 2;
        assert!((prev_l - trimmed_out[steady] as i32).abs() <= max_allowed_step);
        assert!((trimmed_out[steady + 1] as i32 - prev_r).abs() <= max_allowed_step);
        assert_eq!(trimmed_out[steady], -20_000);
        assert_eq!(trimmed_out[steady + 1], 20_000);
    }

    #[test]
    fn native_audio_pipeline_decodes_rusty_opus_runs_plc_on_gap_and_adapts_lan_vs_wan_watermark() {
        let shared = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut pipeline = NativeAudioPipeline::new(shared.clone(), 48_000, 2);

        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).expect("opus encoder");
        encoder.bitrate_bps = 96_000;
        let frame_samples = 960usize;
        let mut sine = vec![0.0f32; frame_samples * 2];
        for i in 0..frame_samples {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
            let v = phase.sin() * 0.5;
            sine[i * 2] = v;
            sine[i * 2 + 1] = -v;
        }
        let mut opus_pkt = [0u8; 1_500];
        let mut encoded_packets: Vec<Vec<u8>> = Vec::new();
        for _ in 0..35 {
            let n = encoder
                .encode(&sine, frame_samples, &mut opus_pkt)
                .expect("encode opus frame");
            encoded_packets.push(opus_pkt[..n].to_vec());
        }

        let mut now_ms = 1_000u64;
        for seq in 1..=10u32 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            };
            assert_eq!(
                pipeline.ingest_frame(hdr, &encoded_packets[seq as usize], now_ms),
                DirectAudioOutcome::Consumed
            );
            now_ms += 20;
            let mut drain = vec![0i16; 1_920];
            assert!(shared.render_callback_buffer(&mut drain));
        }
        let lan_watermark = shared.target_watermark_ms();
        assert!(
            (AAUDIO_MIN_TARGET_MS..=12).contains(&lan_watermark),
            "clean LAN target watermark must sit in 8..=12ms, got {lan_watermark}ms"
        );
        assert_eq!(pipeline.frames_decoded(), 10);
        assert_eq!(pipeline.plc_frames_emitted(), 0);

        let mut probe = vec![0i16; 1_920];
        assert_eq!(
            pipeline.ingest_frame(
                AudioFrameHeader {
                    seq: 11,
                    pts_us: 11 * 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                &encoded_packets[11],
                now_ms
            ),
            DirectAudioOutcome::Consumed
        );
        assert!(shared.render_callback_buffer(&mut probe));
        let max_amp = probe.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(
            max_amp > 2_000,
            "rusty-opus decoded 440Hz tone must have audible amplitude, got {max_amp}"
        );

        now_ms += 40;
        let avail_before_gap = shared.ring.available_read();
        assert_eq!(
            pipeline.ingest_frame(
                AudioFrameHeader {
                    seq: 13,
                    pts_us: 13 * 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                &encoded_packets[13],
                now_ms
            ),
            DirectAudioOutcome::Consumed
        );
        assert_eq!(
            pipeline.plc_frames_emitted(),
            1,
            "single dropped sequence must synthesize 1 Opus PLC frame"
        );
        assert_eq!(
            shared.ring.available_read() - avail_before_gap,
            3_840,
            "1 PLC frame + 1 decoded frame = 2 x 1920 stereo samples"
        );

        for seq in 14..=34u32 {
            now_ms += if seq % 2 == 0 { 2 } else { 42 };
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            };
            assert_eq!(
                pipeline.ingest_frame(hdr, &encoded_packets[seq as usize], now_ms),
                DirectAudioOutcome::Consumed
            );
            let mut drain = vec![0i16; 1_920];
            assert!(shared.render_callback_buffer(&mut drain));
        }
        let wan_watermark = shared.target_watermark_ms();
        assert!(
            (20..=AAUDIO_MAX_TARGET_MS).contains(&wan_watermark),
            "jittery WAN target watermark must adapt into 20..=35ms, got {wan_watermark}ms"
        );

        assert_eq!(
            pipeline.ingest_frame(
                AudioFrameHeader {
                    seq: 1,
                    pts_us: 0,
                    sample_rate: 24_000,
                    channels: 1,
                    codec: AudioCodec::Pcm16,
                },
                &[0u8; 960],
                now_ms + 20
            ),
            DirectAudioOutcome::FormatMismatch
        );

        let mut pcm_bytes = Vec::with_capacity(16);
        for &sample in &[1_200i16, -1_200, 2_400, -2_400] {
            pcm_bytes.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            pipeline.ingest_frame(
                AudioFrameHeader {
                    seq: 35,
                    pts_us: 35 * 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Pcm16,
                },
                &pcm_bytes,
                now_ms + 40
            ),
            DirectAudioOutcome::Consumed
        );

        shared.mark_disconnected();
        assert_eq!(
            pipeline.ingest_frame(
                AudioFrameHeader {
                    seq: 36,
                    pts_us: 36 * 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                &encoded_packets[1],
                now_ms + 60
            ),
            DirectAudioOutcome::Disconnected
        );
    }

    #[test]
    fn f32_callback_hoists_state_once_across_chunks_under_concurrent_write_pcm16() {
        let state = AaudioSharedState::new(2);
        let initial_100_frames: Vec<i16> = (0..100).flat_map(|_| [16_000i16, -16_000i16]).collect();
        assert_eq!(state.write_pcm16(&initial_100_frames), 200);

        let loud_20ms: Vec<i16> = (0..960).flat_map(|_| [24_000i16, -24_000i16]).collect();
        let mut collected = vec![0i16; 1_024];
        let mut injected = false;
        let cont = state.render_callback_chunked(1_024, |offset, chunk| {
            collected[offset..offset + chunk.len()].copy_from_slice(chunk);
            if offset == 0 && !injected {
                injected = true;
                assert_eq!(state.write_pcm16(&loud_20ms), 1_920);
            }
        });
        assert!(cont);
        assert!(injected);
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 1);
        assert!(collected[512..1_024].iter().all(|&s| s == 0));
        assert_eq!(state.ring.available_read(), 1_920);

        let state_f32 = AaudioSharedState::new(2);
        let pre_250_frames: Vec<i16> = (0..250).flat_map(|_| [16_384i16, -16_384i16]).collect();
        assert_eq!(state_f32.write_pcm16(&pre_250_frames), 500);
        let mut out_f32 = vec![99.0f32; 1_920];
        assert!(state_f32.render_callback_buffer_f32(&mut out_f32));
        assert_eq!(state_f32.underrun_callbacks.load(Ordering::Relaxed), 1);

        assert!((out_f32[0] - 0.5).abs() < 1e-6);
        assert!((out_f32[1] + 0.5).abs() < 1e-6);
        let mut prev_l = 0.5f32;
        for f in 250..(250 + UNDERRUN_FADE_FRAMES) {
            let l = out_f32[f * 2];
            let r = out_f32[f * 2 + 1];
            assert!(l >= 0.0 && l <= prev_l);
            assert!(r <= 0.0 && (-r - l).abs() < 1e-5);
            prev_l = l;
        }
        assert!(
            out_f32[(250 + UNDERRUN_FADE_FRAMES) * 2..]
                .iter()
                .all(|&v| v == 0.0)
        );
    }

    #[test]
    fn whole_frame_drop_returns_zero_never_negative_when_ring_free_space_below_frame_size() {
        let state = AaudioSharedState::new(2);
        let frame_20ms: Vec<i16> = (0..960).flat_map(|i| [i as i16, -(i as i16)]).collect();
        assert_eq!(frame_20ms.len(), 1_920);

        for _ in 0..17 {
            assert_eq!(state.write_pcm16(&frame_20ms), 1_920);
        }
        assert_eq!(state.ring.available_read(), 32_640);
        assert_eq!(PCM16_RING_CAPACITY - state.ring.available_read(), 128);

        let dropped = state.write_pcm16(&frame_20ms);
        assert_eq!(dropped, 0);
        assert_eq!(state.full_ring_drops.load(Ordering::Relaxed), 1);
        assert_eq!(state.ring.available_read(), 32_640);

        let mut drain = vec![0i16; 1_920];
        assert!(state.render_callback_buffer(&mut drain));
        assert_eq!(drain, frame_20ms);
        assert_eq!(state.write_pcm16(&frame_20ms), 1_920);

        state.mark_disconnected();
        assert_eq!(state.write_pcm16(&frame_20ms), -1);
    }

    #[test]
    fn rusty_opus_write_opus_10ms_plc_flush_and_telemetry() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        state.set_stream_attributes(12, AAUDIO_SHARING_MODE_EXCLUSIVE, 192);

        let mut enc = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
        enc.bitrate_bps = 128_000;
        let mut pcm_10ms = vec![0.0f32; 480 * 2];
        for i in 0..480 {
            let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.4;
            pcm_10ms[i * 2] = v;
            pcm_10ms[i * 2 + 1] = v;
        }
        let mut pkt = vec![0u8; 400];
        let n = enc.encode(&pcm_10ms, 480, &mut pkt).unwrap();
        let opus_10ms = &pkt[..n];

        assert_eq!(state.write_opus(Some(opus_10ms), 48_000, 2), 960);
        assert_eq!(state.write_opus(None, 48_000, 2), 960);
        let snap = state.telemetry_snapshot();
        assert_eq!(snap.performance_mode, 12);
        assert_eq!(snap.sharing_mode, AAUDIO_SHARING_MODE_EXCLUSIVE);
        assert!(snap.is_exclusive);
        assert_eq!(snap.frames_per_burst, 192);
        assert_eq!(snap.ring_ms_x10, 200);

        // Consumer-side flush clears effective buffered audio and re-arms preroll without underrun.
        state.flush();
        state.primed.store(true, Ordering::Release);
        assert_eq!(state.effective_available_read(), 0);
        assert_eq!(state.telemetry_snapshot().ring_ms_x10, 0);
        let mut out = vec![77i16; 384];
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));
        assert_eq!(state.ring.available_read(), 0);
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 0);

        // Format mismatch returns -2; disconnected returns -1.
        assert_eq!(state.write_opus(None, 44_100, 2), -2);
        assert_eq!(state.write_opus(None, 48_000, 1), -2);
        state.mark_disconnected();
        assert_eq!(state.write_opus(None, 48_000, 2), -1);
    }

    #[test]
    fn aaudio_open_attempts_skips_exclusive_when_disallowed_and_direct_unmute_restores_audio() {
        let with_excl = aaudio_open_attempts(true);
        assert_eq!(with_excl.len(), 4);
        assert_eq!(with_excl[0].0, AAUDIO_SHARING_MODE_EXCLUSIVE);
        assert_eq!(aaudio_usage_for_exclusive(true), AAUDIO_USAGE_GAME);

        let shared_only = aaudio_open_attempts(false);
        assert_eq!(shared_only.len(), 2);
        assert!(
            shared_only
                .iter()
                .all(|&(mode, _)| mode == AAUDIO_SHARING_MODE_SHARED),
            "shared-only probe list must NEVER attempt AAUDIO_SHARING_MODE_EXCLUSIVE"
        );
        assert_eq!(aaudio_usage_for_exclusive(false), AAUDIO_USAGE_MEDIA);

        // Regression (`4577ea1`): pauseAndFlush() sets muted=true + flush(); direct-bind MUST
        // unmute (`set_muted(false)`) so subsequent audio callbacks emit real PCM.
        let state = AaudioSharedState::with_preroll(2, 48_000);
        state.set_muted(true);
        state.flush();

        let loud = vec![12_000i16; 960];
        assert_eq!(state.write_pcm16(&loud), 960);
        let mut muted_out = vec![77i16; 384];
        assert!(state.render_callback_buffer(&mut muted_out));
        assert!(muted_out.iter().all(|&s| s == 0));

        state.set_muted(false);
        assert_eq!(state.write_pcm16(&loud), 960);
        let mut live_out = vec![0i16; 384];
        assert!(state.render_callback_buffer(&mut live_out));
        assert!(live_out.iter().all(|&s| s == 12_000));
    }

    #[test]
    fn aaudio_20ms_wasapi_dual_10ms_packets_across_1ms_clock_tick_keep_burst_floor_and_zero_underruns()
     {
        let shared = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut pipe = NativeAudioPipeline::new(shared.clone(), 48_000, 2);

        // Simulate 60 Windows WASAPI 20ms bursts (2x10ms frames per burst) where the 2nd packet
        // crosses a 1ms integer clock boundary (`actual_delta_ms == 1`, then `19ms` to next burst).
        let mut now_ms = 1_000u64;
        let mut pts_us = 0u64;
        for _ in 0..60 {
            pipe.observe_arrival_and_adapt(pts_us, now_ms, false);
            pts_us += 10_000;
            now_ms += 1;
            pipe.observe_arrival_and_adapt(pts_us, now_ms, false);
            pts_us += 10_000;
            now_ms += 19;
        }

        let cadence = pipe.jitter_tracker.burst_cadence_ms();
        assert!(
            cadence >= 17.5,
            "1ms intra-burst clock tick collapsed burst_cadence_ms to {:.2}ms (< 17.5ms)",
            cadence
        );
        let target_ms = vela_transport::playout_pacer::compute_adaptive_audio_target_ms(
            pipe.ewma_jitter_ms(),
            cadence,
        );
        assert!(
            target_ms >= 28,
            "20ms WASAPI dual-10ms stream dropped adaptive target watermark to {target_ms}ms (< 28ms)"
        );
    }

    #[test]
    fn wan_partial_underrun_reprimes_to_full_target_cushion() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        // Raise adaptive watermark into WAN mode (55ms target).
        state.update_adaptive_watermarks(55, 50);
        assert_eq!(state.target_watermark_ms(), 55);

        // Prime cleanly with 60ms of audio.
        let tone_60ms: Vec<i16> = vec![10_000i16; 2_880 * 2];
        assert_eq!(state.write_pcm16(&tone_60ms), 5_760);
        let mut cb = vec![0i16; 192 * 2];
        assert!(state.render_callback_buffer(&mut cb));
        assert!(state.primed.load(Ordering::Relaxed));

        // Drain down to leave only 80 stereo frames (< 192-frame callback = partial underrun!).
        let remain = state.ring.available_read();
        let to_skip = remain.saturating_sub(80 * 2);
        let _ = state.ring.skip(to_skip);
        assert!(state.render_callback_buffer(&mut cb));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 1);
        assert!(
            !state.primed.load(Ordering::Relaxed),
            "partial callback underrun in WAN mode (>= 20ms preroll) must re-arm primed=false to refill full cushion"
        );

        // Next 20ms packet (< 55ms preroll) must stay silent while refilling instead of immediately
        // playing empty and triggering another micro-underrun.
        let tone_20ms: Vec<i16> = vec![10_000i16; 960 * 2];
        assert_eq!(state.write_pcm16(&tone_20ms), 1_920);
        let mut refill_cb = vec![1i16; 192 * 2];
        assert!(state.render_callback_buffer(&mut refill_cb));
        assert!(
            refill_cb.iter().all(|&s| s == 0),
            "must emit silence while re-priming to full WAN cushion"
        );
        assert_eq!(
            state.underrun_callbacks.load(Ordering::Relaxed),
            1,
            "re-priming refill must NOT increment underrun_callbacks"
        );
    }

    #[test]
    fn high_wan_watermark_preserves_soft_catchup_band_and_reset_all_clears_cushions() {
        let state = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut pipe = NativeAudioPipeline::new(Arc::clone(&state), 48_000, 2);

        // Drive heavy 5G spike + underrun to push watermark to WAN ceiling.
        pipe.observe_arrival_and_adapt(0, 1_000, false);
        state.underrun_callbacks.fetch_add(3, Ordering::Relaxed);
        pipe.observe_arrival_and_adapt(10_000, 1_070, false);
        assert!(state.target_watermark_ms() >= 65);

        let soft = state.soft_catchup_samples.load(Ordering::Relaxed);
        let max_lat = state.max_latency_samples.load(Ordering::Relaxed);
        let band_ms = (max_lat.saturating_sub(soft) * 1000) / (48_000 * 2);
        assert!(
            band_ms >= 20,
            "soft_catchup must remain >= 20ms below hard-trim max_latency even at WAN max, got {band_ms}ms"
        );

        // Explicit flush/roam reset_all_tracking() must immediately restore clean 10ms LAN baseline.
        pipe.reset_all_tracking();
        assert_eq!(state.target_watermark_ms(), AAUDIO_INITIAL_TARGET_MS);
        assert_eq!(pipe.jitter_tracker.peak_late_ms(), 0.0);
        assert_eq!(pipe.jitter_tracker.underrun_cushion_ms(), 0.0);
    }

    #[test]
    fn clean_lan_mac_20ms_and_win_10ms_keep_tight_ring_latency_and_recover_from_startup_burst() {
        // Part 1: Clean 4ms Mac LAN sending 20ms (960-frame) chunks with 0 underruns.
        // Even if AAudio HAL starts draining 40ms late (leaving 2 extra 20ms chunks queued),
        // tighter soft-catchup (`target=8..12ms + soft_extra=20ms = 28..32ms`) smoothly drains the
        // ring down to <= 34ms with 0 underruns (live rc.7 hovered at 45-64ms!), AND a single
        // isolated 35ms hiccup recovers cleanly back to <= 34ms within 15s (live spiked to 94.3ms!).
        let mac_state = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut mac_pipe = NativeAudioPipeline::new(Arc::clone(&mac_state), 48_000, 2);
        let pcm_20ms = vec![0x20u8; 960 * 2 * 2];
        let mut cb_4ms = vec![0i16; 192 * 2];

        // Inject initial 40ms HAL warm-up backlog (2 clean 20ms chunks before AAudio starts draining).
        for i in 0..2u32 {
            let hdr = AudioFrameHeader {
                seq: i + 1,
                pts_us: u64::from(i + 1) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                mac_pipe.ingest_frame(hdr, &pcm_20ms, 1_000 + u64::from(i) * 20),
                DirectAudioOutcome::Consumed
            );
        }
        // Stream 4 seconds of steady 20ms macOS LAN chunks drained by 4ms AAudio callbacks.
        let mut mac_tail_peak_ms = 0.0f32;
        for step in 0..200u32 {
            let seq = step + 3;
            let now_ms = 1_040 + u64::from(step) * 20;
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                mac_pipe.ingest_frame(hdr, &pcm_20ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            if step >= 150 {
                let ring_ms = f32::from(mac_state.telemetry_snapshot().ring_ms_x10) / 10.0;
                mac_tail_peak_ms = mac_tail_peak_ms.max(ring_ms);
            }
            for _ in 0..5 {
                assert!(mac_state.render_callback_buffer(&mut cb_4ms));
            }
        }
        assert_eq!(
            mac_state.underrun_callbacks.load(Ordering::Relaxed),
            0,
            "clean 20ms Mac LAN must have 0 underruns"
        );
        assert!(
            mac_tail_peak_ms <= 34.0,
            "clean 20ms Mac LAN ring peak must stay <= 34ms (not 49-64ms!), got {mac_tail_peak_ms:.1}ms"
        );

        // Single isolated 35ms Mac LAN hiccup + bunched catch-up must recover back <= 34ms in 15s.
        let mut mac_now_ms = 1_040 + 200 * 20;
        let mut mac_post_hiccup_peak_ms = 0.0f32;
        for step in 0..800u32 {
            let mac_seq = 203 + step;
            let arr_ms = if step == 0 {
                mac_now_ms + 35
            } else {
                mac_now_ms
            };
            let hdr = AudioFrameHeader {
                seq: mac_seq,
                pts_us: u64::from(mac_seq) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                mac_pipe.ingest_frame(hdr, &pcm_20ms, arr_ms),
                DirectAudioOutcome::Consumed
            );
            if step >= 750 {
                let ring_ms = f32::from(mac_state.telemetry_snapshot().ring_ms_x10) / 10.0;
                mac_post_hiccup_peak_ms = mac_post_hiccup_peak_ms.max(ring_ms);
            }
            for _ in 0..5 {
                assert!(mac_state.render_callback_buffer(&mut cb_4ms));
            }
            mac_now_ms += 20;
        }
        assert!(
            mac_post_hiccup_peak_ms <= 34.0,
            "clean 20ms Mac LAN must recover <= 34ms after an isolated hiccup, got {mac_post_hiccup_peak_ms:.1}ms"
        );

        // Part 2: Clean 10ms Windows LAN after an isolated cold-start IDR burst (3 underruns +
        // 45ms late spike) recovers within 15s back to <= 24ms peak ring depth!
        let win_state = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut win_pipe = NativeAudioPipeline::new(Arc::clone(&win_state), 48_000, 2);
        let pcm_10ms = vec![0x10u8; 480 * 2 * 2];
        let mut seq = 1u32;
        let mut now_ms = 1_000u64;
        for _ in 0..50 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                win_pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            for _ in 0..2 {
                assert!(win_state.render_callback_buffer(&mut cb_4ms));
            }
            let mut cb_2ms = vec![0i16; 96 * 2];
            assert!(win_state.render_callback_buffer(&mut cb_2ms));
            seq += 1;
            now_ms += 10;
        }
        // Cold-start IDR loss burst causes 3 underruns and 45ms late arrival + 50ms bunched refill.
        win_state.underrun_callbacks.fetch_add(3, Ordering::Relaxed);
        now_ms += 45;
        for _ in 0..5 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                win_pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            seq += 1;
            now_ms += 1;
        }
        assert!(
            win_state.target_watermark_ms() >= 40,
            "cold-start burst should temporarily raise protection watermark"
        );
        // 16 seconds of clean 10ms LAN arrivals: must decay back to <= 12ms target and <= 24ms ring!
        let mut cb_2ms = vec![0i16; 96 * 2];
        let mut win_tail_peak_ms = 0.0f32;
        for step in 0..1_600u32 {
            now_ms += 10;
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                win_pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            if step >= 1_500 {
                let ring_ms = f32::from(win_state.telemetry_snapshot().ring_ms_x10) / 10.0;
                win_tail_peak_ms = win_tail_peak_ms.max(ring_ms);
            }
            for _ in 0..2 {
                assert!(win_state.render_callback_buffer(&mut cb_4ms));
            }
            assert!(win_state.render_callback_buffer(&mut cb_2ms));
            seq += 1;
        }
        assert!(
            win_state.target_watermark_ms() <= 12,
            "clean 10ms Windows LAN target must recover to <= 12ms after isolated startup burst, got {}ms",
            win_state.target_watermark_ms()
        );
        assert!(
            win_tail_peak_ms <= 24.0,
            "clean 10ms Windows LAN ring must recover to <= 24ms (not 62-71ms!), got {win_tail_peak_ms:.1}ms"
        );
    }

    #[test]
    fn aaudio_ring_recovers_from_multi_episode_wifi_burst_and_102ms_backlog_without_sticking() {
        // Reproduces GTA VI Wi-Fi telemetry: repeated video-burst stalls drove `aaudio_ring` up to
        // 102ms and `recent_episodes >= 2` previously locked soft-catchup at 140ms (85+55ms) with
        // a 20s slow-decay half-life, leaving audio parked near 100ms for >60s.
        let state = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        let mut pipe = NativeAudioPipeline::new(Arc::clone(&state), 48_000, 2);
        let pcm_10ms = vec![0x12u8; 480 * 2 * 2];
        let mut cb_4ms = vec![0i16; 192 * 2];
        let mut cb_2ms = vec![0i16; 96 * 2];
        let mut seq = 1u32;
        let mut now_ms = 1_000u64;

        // Warm 1s clean 10ms LAN.
        for _ in 0..100 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            for _ in 0..2 {
                assert!(state.render_callback_buffer(&mut cb_4ms));
            }
            assert!(state.render_callback_buffer(&mut cb_2ms));
            seq += 1;
            now_ms += 10;
        }

        // Inject TWO distinct Wi-Fi burst episodes 3s apart (`recent_episodes == 2`), each causing
        // underruns + a bunched 100ms arrival backlog.
        for episode in 0..2 {
            state.underrun_callbacks.fetch_add(2, Ordering::Relaxed);
            now_ms += 55;
            for _ in 0..10 {
                let hdr = AudioFrameHeader {
                    seq,
                    pts_us: u64::from(seq) * 10_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Pcm16,
                };
                assert_eq!(
                    pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                    DirectAudioOutcome::Consumed
                );
                seq += 1;
                now_ms += 1;
            }
            if episode == 0 {
                for _ in 0..300 {
                    now_ms += 10;
                    let hdr = AudioFrameHeader {
                        seq,
                        pts_us: u64::from(seq) * 10_000,
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Pcm16,
                    };
                    assert_eq!(
                        pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                        DirectAudioOutcome::Consumed
                    );
                    for _ in 0..2 {
                        assert!(state.render_callback_buffer(&mut cb_4ms));
                    }
                    assert!(state.render_callback_buffer(&mut cb_2ms));
                    seq += 1;
                }
            }
        }

        // Even at high watermark, soft-catchup ceiling must remain <= 97ms so a 102ms backlog
        // IMMEDIATELY engages smooth soft catch-up (never parked at 102ms!).
        let soft_ms = (state.soft_catchup_samples.load(Ordering::Relaxed) * 1000) / (48_000 * 2);
        assert!(
            soft_ms <= 97,
            "soft_catchup_ms must stay <= 97ms so 102ms spikes drain immediately, got {soft_ms}ms"
        );
        let initial_trimmed = state.soft_catchup_frames_trimmed.load(Ordering::Relaxed);
        assert!(state.render_callback_buffer(&mut cb_4ms));
        assert!(
            state.soft_catchup_frames_trimmed.load(Ordering::Relaxed) > initial_trimmed,
            "102ms ring spike must immediately engage smooth soft catch-up"
        );

        // Stream 22 seconds of clean 10ms LAN after burst settles: multi-episode clean-LAN recovery
        // must bring ring depth back down <= 30ms with ZERO additional underruns!
        let underruns_after_burst = state.underrun_callbacks.load(Ordering::Relaxed);
        let mut tail_peak_ms = 0.0f32;
        for step in 0..2_200u32 {
            now_ms += 10;
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            };
            assert_eq!(
                pipe.ingest_frame(hdr, &pcm_10ms, now_ms),
                DirectAudioOutcome::Consumed
            );
            if step >= 2_100 {
                let ring_ms = f32::from(state.telemetry_snapshot().ring_ms_x10) / 10.0;
                tail_peak_ms = tail_peak_ms.max(ring_ms);
            }
            for _ in 0..2 {
                assert!(state.render_callback_buffer(&mut cb_4ms));
            }
            assert!(state.render_callback_buffer(&mut cb_2ms));
            seq += 1;
        }
        assert_eq!(
            state.underrun_callbacks.load(Ordering::Relaxed),
            underruns_after_burst,
            "smooth post-burst ring recovery must incur 0 additional underruns"
        );
        assert!(
            tail_peak_ms <= 30.0,
            "multi-episode Wi-Fi burst must recover <= 30ms within 22s of clean LAN, got {tail_peak_ms:.1}ms"
        );
    }
}
