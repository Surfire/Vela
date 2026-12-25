#![cfg_attr(not(target_os = "android"), allow(dead_code))]
//! Zero-bloat native Android AAudio low-latency PCM16 output sink (`libaaudio.so`).
//!
//! Dynamically loaded via `dlopen` / `dlsym` (Android 8.1+ / API 27+; zero C++/Oboe/CMake deps):
//! - Requests `AAUDIO_PERFORMANCE_MODE_LOW_LATENCY (12)` and `AAUDIO_SHARING_MODE_EXCLUSIVE (0)`
//!   with automatic fallback to `AAUDIO_SHARING_MODE_SHARED (1)`.
//! - Uses a 100% lock-free SPSC `AtomicI16` ring buffer on the real-time AAudio data callback
//!   thread (zero mutexes, zero heap allocations, smooth click-free fade-out on underrun/mute).
//! - Tracks stream disconnects via `AAudioStreamBuilder_setErrorCallback` so Kotlin cleanly
//!   reopens or falls back to `AudioTrackPcmSink`.
//! - Guarantees UAF-free callback teardown: the raw `Arc<AaudioSharedState>` handed to AAudio's
//!   callbacks is reclaimed ONLY AFTER `AAudioStream_close` returns (joining the callback thread).

use std::sync::atomic::{AtomicBool, AtomicI16, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use vela_protocol::{AudioCodec, AudioFrameHeader};

/// Power-of-two PCM16 ring capacity (32,768 samples = 16,384 stereo frames ≈ 341ms @ 48kHz, 64 KiB).
pub(crate) const PCM16_RING_CAPACITY: usize = 32_768;
const PCM16_RING_MASK: usize = PCM16_RING_CAPACITY - 1;
const MAX_CHANNELS: usize = 2;
/// Short linear ramp (~0.67ms @ 48kHz) applied on underrun/mute to avoid audible step clicks.
const UNDERRUN_FADE_FRAMES: usize = 32;
/// Short linear crossfade ramp (~0.67ms @ 48kHz) applied across `>45ms` burst-trim skips.
const TRIM_CROSSFADE_FRAMES: usize = 32;
/// Bounded stack chunk size used by lock-free hardware callbacks (zero heap allocations).
const CALLBACK_CHUNK_SAMPLES: usize = 512;
/// Target AAudio pre-roll watermark (8ms) — tightened for game streaming & direct Rust Opus path.
pub(crate) const AAUDIO_PREROLL_MS: usize = 8;
/// Consumer-side latency ceiling (26ms): if a Wi-Fi stall dumps a burst of audio packets
/// into the ring, trim excess oldest frames smoothly back to 14ms so A/V lip-sync stays tight.
pub(crate) const AAUDIO_MAX_LATENCY_MS: usize = 26;
pub(crate) const AAUDIO_TRIM_TARGET_MS: usize = 14;
/// Target AAudio HAL buffer size in hardware bursts (2 bursts = lowest stable double-buffered HAL).
pub(crate) const AAUDIO_HAL_BUFFER_BURSTS: i32 = 2;

/// Computes the target AAudio HAL buffer size in frames (`>= burst * 2`), returning `None` if the
/// HAL reported a non-positive burst size.
pub(crate) fn target_hal_buffer_frames(frames_per_burst: i32) -> Option<i32> {
    if frames_per_burst <= 0 {
        return None;
    }
    Some(frames_per_burst.saturating_mul(AAUDIO_HAL_BUFFER_BURSTS))
}

/// Producer-only persistent pure-Rust Opus decoder + reusable scratch buffers.
/// Strictly confined behind `AaudioSharedState::producer_state` and NEVER touched by the real-time
/// AAudio hardware callback thread.
struct OpusProducerDecoder {
    sample_rate: i32,
    channels: usize,
    last_decoded_frames: usize,
    decoder: rusty_opus::OpusDecoder,
    f32_scratch: Vec<f32>,
    i16_scratch: Vec<i16>,
}

impl OpusProducerDecoder {
    fn new(sample_rate: i32, channels: usize) -> Result<Self, rusty_opus::Error> {
        let decoder = rusty_opus::OpusDecoder::new(sample_rate, channels)?;
        // RFC 6716 max packet duration is 120ms (5,760 frames @ 48kHz -> 11,520 stereo samples).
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
            // Null or empty slice requests native Opus PLC matching the stream's active cadence
            // (e.g. 10ms = 480 frames or 20ms = 960 frames @ 48kHz).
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
            *dst = if src.is_finite() {
                (src * 32_768.0)
                    .round()
                    .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
            } else {
                0
            };
        }
        Ok(&self.i16_scratch[..sample_count])
    }
}

#[derive(Default)]
struct ProducerState {
    opus: Option<OpusProducerDecoder>,
}

/// Lock-free single-producer / single-consumer PCM16 ring buffer built purely on atomics
/// (zero `unsafe` code; compiles to plain `ldrh`/`strh` on ARM64 with batch `Acquire`/`Release`).
pub(crate) struct Pcm16SpscRing {
    buf: Box<[AtomicI16]>,
    read_pos: AtomicUsize,
    write_pos: AtomicUsize,
}

impl Pcm16SpscRing {
    pub(crate) fn new() -> Self {
        let mut v = Vec::with_capacity(PCM16_RING_CAPACITY);
        for _ in 0..PCM16_RING_CAPACITY {
            v.push(AtomicI16::new(0));
        }
        Self {
            buf: v.into_boxed_slice(),
            read_pos: AtomicUsize::new(0),
            write_pos: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        PCM16_RING_CAPACITY
    }

    pub(crate) fn available_read(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r).min(PCM16_RING_CAPACITY)
    }

    pub(crate) fn write_pos_raw(&self) -> usize {
        self.write_pos.load(Ordering::Acquire)
    }

    /// Consumer-only lock-free advance up to `target_pos` (used to apply producer-requested flush
    /// strictly on the real-time consumer thread without violating SPSC single-writer ownership).
    pub(crate) fn advance_read_to(&self, target_pos: usize) {
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let dist = target_pos.wrapping_sub(r);
        if dist > 0 && dist <= avail {
            self.read_pos.store(target_pos, Ordering::Release);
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
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = PCM16_RING_CAPACITY.saturating_sub(used);
        if free < aligned_len {
            return 0;
        }
        for (i, &sample) in src.iter().take(aligned_len).enumerate() {
            self.buf[w.wrapping_add(i) & PCM16_RING_MASK].store(sample, Ordering::Relaxed);
        }
        self.write_pos
            .store(w.wrapping_add(aligned_len), Ordering::Release);
        aligned_len
    }

    #[cfg(test)]
    pub(crate) fn push_slice(&self, src: &[i16]) -> usize {
        self.push_aligned(src, 1)
    }

    /// Real-time consumer-only batch pop (lock-free, zero allocations). Returns samples read.
    pub(crate) fn pop_slice(&self, dst: &mut [i16]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let to_read = dst.len().min(avail);
        for (i, slot) in dst.iter_mut().take(to_read).enumerate() {
            *slot = self.buf[r.wrapping_add(i) & PCM16_RING_MASK].load(Ordering::Relaxed);
        }
        if to_read > 0 {
            self.read_pos
                .store(r.wrapping_add(to_read), Ordering::Release);
        }
        to_read
    }

    /// Real-time consumer-only skip (drains stale audio while muted without building latency).
    pub(crate) fn skip(&self, max_samples: usize) -> usize {
        if max_samples == 0 {
            return 0;
        }
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(PCM16_RING_CAPACITY);
        let to_skip = max_samples.min(avail);
        if to_skip > 0 {
            self.read_pos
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

/// Shared state accessed concurrently by JNI producer calls and the real-time AAudio callback.
pub(crate) struct AaudioSharedState {
    pub(crate) ring: Pcm16SpscRing,
    /// Serializes JNI producer calls & owns optional pure-Rust Opus decoder; NEVER touched by the
    /// real-time AAudio callback thread.
    producer_state: Mutex<ProducerState>,
    pub(crate) sample_rate: usize,
    pub(crate) channels: usize,
    /// Pre-roll threshold in samples (`0` disables pre-roll for deterministic unit tests).
    pub(crate) preroll_samples: usize,
    /// Consumer-side latency ceiling in samples (`0` disables burst trimming for deterministic unit tests).
    pub(crate) max_latency_samples: usize,
    pub(crate) trim_target_samples: usize,
    /// True once the ring has accumulated `preroll_samples`; resets on mute, flush, or sustained underrun.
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
    last_samples: [AtomicI16; MAX_CHANNELS],
}

impl AaudioSharedState {
    #[cfg(test)]
    pub(crate) fn new(channels: usize) -> Self {
        Self::with_watermarks(0, channels, 0, 0, 0)
    }

    pub(crate) fn with_preroll(channels: usize, sample_rate: usize) -> Self {
        let ch = channels.clamp(1, MAX_CHANNELS);
        let sr = sample_rate.clamp(8_000, 192_000);
        let preroll = ((sr * AAUDIO_PREROLL_MS) / 1000 * ch).min(PCM16_RING_CAPACITY / 4);
        let max_lat = ((sr * AAUDIO_MAX_LATENCY_MS) / 1000 * ch).min(PCM16_RING_CAPACITY * 3 / 4);
        let trim_target = ((sr * AAUDIO_TRIM_TARGET_MS) / 1000 * ch)
            .max(preroll)
            .min(max_lat);
        Self::with_watermarks(sr, ch, preroll, max_lat, trim_target)
    }

    fn with_watermarks(
        sample_rate: usize,
        channels: usize,
        preroll_samples: usize,
        max_latency_samples: usize,
        trim_target_samples: usize,
    ) -> Self {
        let ch = channels.clamp(1, MAX_CHANNELS);
        let aligned_preroll = (preroll_samples / ch) * ch;
        let aligned_max = (max_latency_samples / ch) * ch;
        let aligned_trim = (trim_target_samples / ch) * ch;
        Self {
            ring: Pcm16SpscRing::new(),
            producer_state: Mutex::new(ProducerState::default()),
            sample_rate,
            channels: ch,
            preroll_samples: aligned_preroll,
            max_latency_samples: aligned_max,
            trim_target_samples: aligned_trim,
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
            last_samples: [AtomicI16::new(0), AtomicI16::new(0)],
        }
    }

    /// Non-blocking producer write from JNI, aligned to whole `self.channels` frames so an odd
    /// stereo sample count can never desync L/R phase. Returns samples written, or `-1` if closed.
    pub(crate) fn write_pcm16(&self, pcm: &[i16]) -> i32 {
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return -1;
        }
        let _guard = self
            .producer_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return -1;
        }
        let written = self.ring.push_aligned(pcm, self.channels);
        if written == 0 && pcm.len() >= self.channels {
            self.full_ring_drops.fetch_add(1, Ordering::Relaxed);
        }
        written.min(i32::MAX as usize) as i32
    }

    /// Producer-side zero-IPC pure-Rust Opus decode (or native 20ms PLC when `opus_bytes` is
    /// `None` / empty) directly into the lock-free AAudio SPSC ring.
    ///
    /// Return codes:
    /// - `> 0`: PCM16 samples (`frames * channels`) written into the ring.
    /// - `0`: ring temporarily full (whole-frame drop; stream healthy).
    /// - `-1`: AAudio stream disconnected or stopped.
    /// - `-2`: unsupported/mismatched `sample_rate`/`channels` or Opus decode error (stream still
    ///   alive so caller can fall back cleanly to `MediaCodec`).
    pub(crate) fn write_opus(
        &self,
        opus_bytes: Option<&[u8]>,
        sample_rate: i32,
        channels: i32,
    ) -> i32 {
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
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

        let mut producer = self
            .producer_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return -1;
        }

        let needs_init = producer
            .opus
            .as_ref()
            .is_none_or(|dec| dec.sample_rate != sample_rate || dec.channels != ch);
        if needs_init {
            let Ok(dec) = OpusProducerDecoder::new(sample_rate, ch) else {
                return -2;
            };
            producer.opus = Some(dec);
        }

        let Some(dec) = producer.opus.as_mut() else {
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
        let mut producer = self
            .producer_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        producer.opus = None;
        let w = self.ring.write_pos_raw();
        self.flush_to_write_pos.store(w, Ordering::Release);
        self.flush_pending.store(true, Ordering::Release);
        if self.preroll_samples > 0 {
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
            is_exclusive: sharing == 0,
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
        if self.flush_pending.swap(false, Ordering::AcqRel) {
            let target = self.flush_to_write_pos.load(Ordering::Acquire);
            self.ring.advance_read_to(target);
            if self.preroll_samples > 0 {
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
            // Drain incoming audio in real time so unmuting never replays stale queued audio.
            let _ = self.ring.skip(usable_samples);
            if self.preroll_samples > 0 {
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

        if self.preroll_samples > 0 && !self.primed.load(Ordering::Relaxed) {
            if self.ring.available_read() < self.preroll_samples {
                emit_silence(&mut emit_chunk, 0, total_samples);
                return true;
            }
            self.primed.store(true, Ordering::Relaxed);
        }

        // Lock-free consumer-side latency ceiling: if a Wi-Fi stall flushed a large burst into
        // the ring (>120ms), drop oldest whole stereo frames down to ~60ms on the consumer thread
        // (preserving strict SPSC single-writer ownership of `read_pos`) and apply a short linear
        // crossfade ramp from `prev_last` across the splice to avoid hard-cut clicks.
        let mut did_trim = false;
        if self.max_latency_samples > 0 {
            let avail = self.ring.available_read();
            if avail > self.max_latency_samples {
                let excess = avail.saturating_sub(self.trim_target_samples);
                let aligned_excess = (excess / ch) * ch;
                if aligned_excess > 0 && self.ring.skip(aligned_excess) > 0 {
                    did_trim = true;
                }
            }
        }

        // Freeze the pop budget & underrun decision ONCE for this entire hardware callback so a
        // concurrent JNI `write_pcm16` between chunks cannot resume loud PCM after a fade-out tail
        // or double-count `underrun_callbacks`.
        let avail_frames = self.ring.available_read() / ch;
        let frames_to_pop = total_frames.min(avail_frames);
        let trim_fade_frames = if did_trim {
            frames_to_pop.min(TRIM_CROSSFADE_FRAMES)
        } else {
            0
        };
        let underran = frames_to_pop < total_frames;
        let underrun_frames = total_frames - frames_to_pop;
        let underrun_fade_frames = if underran {
            underrun_frames.min(UNDERRUN_FADE_FRAMES)
        } else {
            0
        };

        let mut last_emitted = prev_last;
        let mut frame_off = 0usize;
        while frame_off < total_frames {
            let chunk_frames = (total_frames - frame_off).min(aligned_chunk_frames);
            let chunk_samples = chunk_frames * ch;

            let pop_frames = frames_to_pop.saturating_sub(frame_off).min(chunk_frames);
            let pop_samples = pop_frames * ch;
            if pop_samples > 0 {
                let got = self.ring.pop_slice(&mut tmp[..pop_samples]);
                if got < pop_samples {
                    tmp[got..pop_samples].fill(0);
                }
                if frame_off < trim_fade_frames {
                    let ramp_end = (trim_fade_frames - frame_off).min(pop_frames);
                    let denom = (trim_fade_frames + 1) as i32;
                    for lf in 0..ramp_end {
                        let f = frame_off + lf;
                        let num = (f + 1) as i32;
                        let base = lf * ch;
                        for c in 0..ch {
                            let old_v = prev_last[c] as i32;
                            let new_v = tmp[base + c] as i32;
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
            if self.preroll_samples > 0 && frames_to_pop == 0 {
                // Re-arm pre-roll after complete ring exhaustion so recovery builds a smooth
                // cushion instead of chattering 1-burst-on / 1-burst-off.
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

/// Routes an incoming desktop audio packet directly into a bound Rust `AaudioSharedState`
/// (`libopus` -> SPSC ring -> AAudio) without crossing JNI, atomically updating `inbound_bytes`.
///
/// On `-1` (route disconnect / stream closed) or `-2` (sample rate / channel format change or
/// decode failure), automatically unbinds the direct sink and returns `false` so the caller
/// forwards the exact packet to Kotlin `onAudioFrame` without dropping a frame.
pub(crate) fn route_audio_frame_to_direct_state(
    bound: &Mutex<Option<Arc<AaudioSharedState>>>,
    inbound_bytes: &AtomicU64,
    header: AudioFrameHeader,
    payload: &[u8],
) -> bool {
    let sink = {
        bound
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
    };
    let Some(state) = sink else {
        return false;
    };

    let rc = match header.codec {
        AudioCodec::Opus => state.write_opus(
            Some(payload),
            header.sample_rate as i32,
            header.channels as i32,
        ),
        AudioCodec::Pcm16 => {
            if (state.sample_rate != 0 && header.sample_rate as usize != state.sample_rate)
                || header.channels as usize != state.channels
                || payload.len() % 2 != 0
            {
                -2
            } else {
                let sample_count = payload.len() / 2;
                if sample_count <= 2_048 {
                    let mut stack_buf = [0i16; 2_048];
                    for (i, chunk) in payload.chunks_exact(2).enumerate() {
                        stack_buf[i] = i16::from_le_bytes([chunk[0], chunk[1]]);
                    }
                    state.write_pcm16(&stack_buf[..sample_count])
                } else {
                    let pcm: Vec<i16> = payload
                        .chunks_exact(2)
                        .map(|c| i16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    state.write_pcm16(&pcm)
                }
            }
        }
    };

    if rc >= 0 {
        inbound_bytes.fetch_add(
            (AudioFrameHeader::WIRE_LEN + payload.len()) as u64,
            Ordering::Relaxed,
        );
        true
    } else {
        // Auto-unbind on -1 (route disconnect) or -2 (format change / decode fault) so caller
        // forwards this exact packet to Kotlin for clean reopen / AudioTrack fallback.
        let mut guard = bound.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &state)) {
            *guard = None;
        }
        false
    }
}

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, OnceLock};

    use super::AaudioSharedState;

    const RTLD_NOW: c_int = 2;
    const AAUDIO_OK: i32 = 0;
    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_FORMAT_PCM_I16: i32 = 1;
    const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
    const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_USAGE_GAME: i32 = 14;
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

    // SAFETY: AAudioStream pointers are thread-safe to stop/close from any non-callback thread,
    // serialized by `AaudioPcmSink::resource_lock`.
    unsafe impl Send for StreamResource {}

    pub(crate) struct AaudioPcmSink {
        syms: &'static AaudioSymbols,
        shared: Arc<AaudioSharedState>,
        resource: Mutex<Option<StreamResource>>,
    }

    impl AaudioPcmSink {
        pub(crate) fn open(sample_rate: i32, channels: i32) -> Option<Self> {
            if !(8_000..=192_000).contains(&sample_rate) || !(1..=2).contains(&channels) {
                return None;
            }
            let syms = symbols()?;

            // Try low-latency PCM_I16 and PCM_FLOAT across EXCLUSIVE -> SHARED modes (modern
            // Android 14-17 / Qualcomm / vivo MMAP fast-paths commonly prefer PCM_FLOAT).
            // Allocate a fresh `AaudioSharedState` with 40ms pre-roll per attempt so a failed open
            // can never poison the fallback stream's state.
            let attempts = [
                (AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_FORMAT_PCM_I16),
                (AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_FORMAT_PCM_FLOAT),
                (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_I16),
                (AAUDIO_SHARING_MODE_SHARED, AAUDIO_FORMAT_PCM_FLOAT),
            ];
            for (sharing_mode, requested_format) in attempts {
                let shared = Arc::new(AaudioSharedState::with_preroll(
                    channels as usize,
                    sample_rate as usize,
                ));
                if let Some(res) = Self::try_open_mode(
                    syms,
                    &shared,
                    sample_rate,
                    channels,
                    sharing_mode,
                    requested_format,
                ) {
                    return Some(Self {
                        syms,
                        shared,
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
        ) -> Option<StreamResource> {
            let mut builder: *mut AAudioStreamBuilder = ptr::null_mut();
            if unsafe { (syms.create_builder)(&mut builder) } != AAUDIO_OK || builder.is_null() {
                return None;
            }

            let data_cb: FnDataCallback = if requested_format == AAUDIO_FORMAT_PCM_FLOAT {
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
                    set_usage(builder, AAUDIO_USAGE_GAME);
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
                // Reclaim callback Arc because no stream was opened.
                unsafe {
                    drop(Arc::from_raw(raw_user_data));
                }
                return None;
            }

            // Confirm the opened hardware stream matches our callback format, channels, and rate.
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

            // Tune HAL buffer size to 2 hardware bursts (~4-8ms) for minimum stable double-buffered
            // HAL latency while keeping our SPSC ring pre-roll as the jitter shock absorber.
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
        }

        pub(crate) fn shared_state(&self) -> Arc<AaudioSharedState> {
            self.shared.clone()
        }

        pub(crate) fn telemetry_snapshot(&self) -> super::AaudioTelemetrySnapshot {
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
                    // `AAudioStream_close` blocks until AAudio's callback thread has joined,
                    // guaranteeing `aaudio_data_cb`/`aaudio_error_cb` can never fire afterward.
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

    use super::{AaudioSharedState, PCM16_RING_CAPACITY, Pcm16SpscRing, UNDERRUN_FADE_FRAMES};

    #[test]
    fn spsc_ring_fifo_wraparound_and_capacity_bounds() {
        let ring = Pcm16SpscRing::new();
        assert_eq!(ring.capacity(), PCM16_RING_CAPACITY);
        assert_eq!(ring.available_read(), 0);

        // Fill near capacity, drain half, and push past wraparound multiple times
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

        // Whole-frame overflow rejection: oversized writes larger than free space return 0
        // without partial truncation or overwriting unread data.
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

        // Push 10 stereo frames (20 samples) at loud amplitude, then ask callback for 64 stereo frames
        let loud: Vec<i16> = (0..10).flat_map(|_| [16_000i16, -16_000i16]).collect();
        assert_eq!(state.write_pcm16(&loud), 20);

        let mut out = vec![0i16; 64 * 2];
        assert!(state.render_callback_buffer(&mut out));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 1);

        // First 10 frames must be exact PCM samples
        for f in 0..10 {
            assert_eq!(out[f * 2], 16_000);
            assert_eq!(out[f * 2 + 1], -16_000);
        }
        // Next UNDERRUN_FADE_FRAMES (32) must decay monotonically toward 0 (no harsh step click)
        let mut prev_abs = 16_000i32;
        for f in 10..(10 + UNDERRUN_FADE_FRAMES) {
            let l = out[f * 2] as i32;
            let r = out[f * 2 + 1] as i32;
            assert!(l >= 0 && l <= prev_abs);
            assert!(r <= 0 && -r <= prev_abs);
            prev_abs = l;
        }
        // Tail after fade must be exact silence
        for &s in &out[(10 + UNDERRUN_FADE_FRAMES) * 2..] {
            assert_eq!(s, 0);
        }

        // Subsequent empty underrun callback produces pure silence
        out.fill(999);
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));

        // Mute semantics: queued PCM is drained while outputting silence so unmute never bursts old audio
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

        // Disconnected stream rejects writes with -1 immediately
        state.mark_disconnected();
        assert_eq!(state.write_pcm16(&[1, 2, 3, 4]), -1);

        // Stopped stream fills silence and returns false (AAUDIO_CALLBACK_RESULT_STOP)
        state.stopped.store(true, Ordering::Release);
        muted_out.fill(555);
        assert!(!state.render_callback_buffer(&mut muted_out));
        assert!(muted_out.iter().all(|&s| s == 0));
    }

    #[test]
    fn odd_stereo_write_preserves_lr_channel_alignment() {
        let state = AaudioSharedState::new(2);

        // Malformed odd sample count (5 samples on stereo): only 4 aligned samples (2 frames) accepted
        assert_eq!(state.write_pcm16(&[100, -100, 200, -200, 999]), 4);
        // Single-sample stereo write is ignored cleanly (0 written)
        assert_eq!(state.write_pcm16(&[777]), 0);
        // Subsequent valid stereo frame lands in exact L/R phase (no channel swap!)
        assert_eq!(state.write_pcm16(&[300, -300]), 2);

        let mut out = [0i16; 6];
        assert!(state.render_callback_buffer(&mut out));
        assert_eq!(out, [100, -100, 200, -200, 300, -300]);
        assert_eq!(state.ring.available_read(), 0);
    }

    #[test]
    fn preroll_holds_silence_until_8ms_buffered_then_plays_smoothly() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        // Tightened 8/14/26ms watermarks @ 48kHz stereo:
        // 8ms pre-roll = 384 frames = 768 samples
        // 26ms max latency = 1248 frames = 2496 samples
        // 14ms trim target = 672 frames = 1344 samples
        assert_eq!(state.preroll_samples, 768);
        assert_eq!(state.max_latency_samples, 2_496);
        assert_eq!(state.trim_target_samples, 1_344);
        assert_eq!(super::target_hal_buffer_frames(192), Some(384));
        assert_eq!(super::target_hal_buffer_frames(0), None);
        assert_eq!(super::target_hal_buffer_frames(-1), None);

        // Push only 5ms (480 samples < 8ms) -> callback must hold silence without counting an underrun
        let chunk_5ms = vec![4_000i16; 480];
        assert_eq!(state.write_pcm16(&chunk_5ms), 480);
        let mut out = vec![99i16; 384];
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 0);
        assert_eq!(state.ring.available_read(), 480);

        // Push second 5ms (10ms >= 8ms watermark) -> callback now primes and emits real PCM!
        assert_eq!(state.write_pcm16(&chunk_5ms), 480);
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 4_000));
        assert_eq!(state.underrun_callbacks.load(Ordering::Relaxed), 0);

        // Push a 120ms burst (6 x 20ms packets) -> consumer trims excess >26ms back to ~14ms
        // while keeping exact stereo L/R phase alignment!
        for _ in 0..6 {
            let burst: Vec<i16> = (0..960).flat_map(|_| [1234i16, -5678i16]).collect();
            let _ = state.write_pcm16(&burst);
        }
        assert!(state.ring.available_read() > state.max_latency_samples);
        assert!(state.render_callback_buffer(&mut out));
        assert!(state.ring.available_read() <= state.trim_target_samples);
        // First TRIM_CROSSFADE_FRAMES ramp smoothly from prev_last (4_000) toward [1234, -5678]
        assert!(out[0] < 4_000 && out[0] > 1234);
        assert!(out[1] < 4_000 && out[1] > -5678);
        // Immediately after the short crossfade ramp, exact stereo L/R phase alignment holds!
        let steady_base = super::TRIM_CROSSFADE_FRAMES * 2;
        assert_eq!(out[steady_base], 1234);
        assert_eq!(out[steady_base + 1], -5678);
    }

    #[test]
    fn burst_trim_applies_smooth_linear_crossfade_ramp_without_hard_step_click() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        // Prime and play positive/negative stereo signal so last_samples = [+20_000, -20_000].
        let warm: Vec<i16> = (0..1_920).flat_map(|_| [20_000i16, -20_000i16]).collect();
        assert_eq!(state.write_pcm16(&warm), 3_840);
        let mut init_out = vec![0i16; 384];
        assert!(state.render_callback_buffer(&mut init_out));
        assert_eq!((init_out[382], init_out[383]), (20_000, -20_000));

        // Push 240ms burst of inverted polarity [-20_000, +20_000] to force >120ms burst trim.
        let inverted_20ms: Vec<i16> = (0..960).flat_map(|_| [-20_000i16, 20_000i16]).collect();
        for _ in 0..12 {
            let _ = state.write_pcm16(&inverted_20ms);
        }
        assert!(state.ring.available_read() > state.max_latency_samples);

        let mut trimmed_out = vec![0i16; 384];
        assert!(state.render_callback_buffer(&mut trimmed_out));
        assert!(state.ring.available_read() <= state.trim_target_samples);

        // Verify linear ramp with bounded single-sample step across the entire crossfade window.
        let max_allowed_step = (40_000 / (super::TRIM_CROSSFADE_FRAMES as i32 + 1)) + 2;
        let mut prev_l = 20_000i32;
        let mut prev_r = -20_000i32;
        for f in 0..super::TRIM_CROSSFADE_FRAMES {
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
        let steady = super::TRIM_CROSSFADE_FRAMES * 2;
        assert!((prev_l - trimmed_out[steady] as i32).abs() <= max_allowed_step);
        assert!((trimmed_out[steady + 1] as i32 - prev_r).abs() <= max_allowed_step);
        assert_eq!(trimmed_out[steady], -20_000);
        assert_eq!(trimmed_out[steady + 1], 20_000);
    }

    #[test]
    fn f32_callback_hoists_state_once_across_chunks_under_concurrent_write_pcm16() {
        // Part 1: Deterministic mid-callback concurrent write_pcm16 injection between chunk 0
        // (0..512) and chunk 1 (512..1024) must NOT leak loud audio into chunk 1 or double-count underruns!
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
                // Simulate JNI producer pushing a fresh 20ms frame right between chunk 0 & chunk 1!
                assert_eq!(state.write_pcm16(&loud_20ms), 1_920);
            }
        });
        assert!(cont);
        assert!(injected);
        assert_eq!(
            state.underrun_callbacks.load(Ordering::Relaxed),
            1,
            "single multi-chunk callback must count at most ONE underrun"
        );
        // Chunk 1 (512..1024) must stay exact silence rather than jumping to newly written 24_000 PCM.
        assert!(
            collected[512..1_024].iter().all(|&s| s == 0),
            "concurrent write_pcm16 between chunks must not leak PCM into same callback's tail"
        );
        // Newly written 20ms frame must remain completely intact for the NEXT callback!
        assert_eq!(state.ring.available_read(), 1_920);

        // Part 2: Real PCM_FLOAT callback (`render_callback_buffer_f32`) spanning >512 samples
        // with fade-to-silence straddling the 512-sample chunk boundary (frame 250..282).
        let state_f32 = AaudioSharedState::new(2);
        let pre_250_frames: Vec<i16> = (0..250).flat_map(|_| [16_384i16, -16_384i16]).collect();
        assert_eq!(state_f32.write_pcm16(&pre_250_frames), 500);
        let mut out_f32 = vec![99.0f32; 1_920];
        assert!(state_f32.render_callback_buffer_f32(&mut out_f32));
        assert_eq!(state_f32.underrun_callbacks.load(Ordering::Relaxed), 1);

        // Verify exact 0.5 / -0.5 for frames 0..250, monotonic cross-chunk fade for 250..282, then 0.0.
        assert!((out_f32[0] - 0.5).abs() < 1e-6);
        assert!((out_f32[1] + 0.5).abs() < 1e-6);
        let mut prev_l = 0.5f32;
        for f in 250..(250 + UNDERRUN_FADE_FRAMES) {
            let l = out_f32[f * 2];
            let r = out_f32[f * 2 + 1];
            assert!(
                l >= 0.0 && l <= prev_l,
                "fade across 512-sample boundary must decay monotonically at frame {f}: {l} vs {prev_l}"
            );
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

        // 17 full 20ms stereo frames = 32_640 samples, leaving only 128 samples free (< 1_920).
        for _ in 0..17 {
            assert_eq!(state.write_pcm16(&frame_20ms), 1_920);
        }
        assert_eq!(state.ring.available_read(), 32_640);
        assert_eq!(PCM16_RING_CAPACITY - state.ring.available_read(), 128);

        // CRITICAL CONTRACT: when free < frame size, reject the WHOLE frame cleanly (no partial
        // 128-sample truncation) and return 0 (NEVER negative / -1, which Kotlin treats as fatal disconnect!).
        let dropped = state.write_pcm16(&frame_20ms);
        assert_eq!(
            dropped, 0,
            "ring full below frame size must return 0 (never -1 or partial write)"
        );
        assert_eq!(
            state.full_ring_drops.load(Ordering::Relaxed),
            1,
            "full-ring drop must increment full_ring_drops telemetry counter"
        );
        assert_eq!(
            state.ring.available_read(),
            32_640,
            "partial frame must never be written into the ring"
        );

        // Once 1 full 20ms frame drains, the next 20ms frame fits whole with intact L/R phase.
        let mut drain = vec![0i16; 1_920];
        assert!(state.render_callback_buffer(&mut drain));
        assert_eq!(drain, frame_20ms);
        assert_eq!(state.write_pcm16(&frame_20ms), 1_920);

        // Contrast: genuine stream disconnect still returns -1.
        state.mark_disconnected();
        assert_eq!(state.write_pcm16(&frame_20ms), -1);
    }

    #[test]
    fn rusty_opus_encode_decode_aaudio_ring_roundtrip_and_plc() {
        let state = AaudioSharedState::with_preroll(2, 48_000);
        let mut encoder =
            rusty_opus::OpusEncoder::new(48_000, 2, rusty_opus::Application::Audio).unwrap();
        let mut opus_out = vec![0u8; 4_000];

        // Generate 3 consecutive 20ms stereo 440Hz sine frames so Opus encoder/decoder warm up.
        let mut decoded_peak = 0i32;
        for frame_idx in 0..3usize {
            let mut pcm_in = vec![0.0f32; 960 * 2];
            for i in 0..960usize {
                let t = ((frame_idx * 960 + i) as f32) / 48_000.0;
                let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
                pcm_in[i * 2] = s;
                pcm_in[i * 2 + 1] = -s;
            }
            let encoded_len = encoder.encode(&pcm_in, 960, &mut opus_out).unwrap();
            assert!(encoded_len > 0);
            let written = state.write_opus(Some(&opus_out[..encoded_len]), 48_000, 2);
            assert_eq!(
                written, 1_920,
                "20ms @ 48kHz stereo Opus decode must push 1920 PCM16 samples"
            );

            let mut rendered = vec![0i16; 1_920];
            assert!(state.render_callback_buffer(&mut rendered));
            for &s in &rendered {
                decoded_peak = decoded_peak.max(i32::from(s).abs());
            }
        }
        assert!(
            decoded_peak > 4_000,
            "decoded 440Hz sine must produce audible non-zero PCM in AAudio ring, peak={decoded_peak}"
        );

        // Null/empty Opus packet triggers 20ms native PLC concealment (1,920 samples) cleanly.
        assert_eq!(state.write_opus(None, 48_000, 2), 1_920);
        let mut plc_out = vec![0i16; 1_920];
        assert!(state.render_callback_buffer(&mut plc_out));
        assert!(
            plc_out.iter().any(|&s| s != 0),
            "Opus PLC after active sine must extrapolate non-zero concealment waveform"
        );
        assert_eq!(state.write_opus(Some(&[]), 48_000, 2), 1_920);
        assert!(state.render_callback_buffer(&mut plc_out));

        // Unsupported sample rate or mismatched stream channels return -2 (non-fatal MediaCodec fallback).
        assert_eq!(state.write_opus(None, 44_100, 2), -2);
        assert_eq!(state.write_opus(None, 48_000, 1), -2);
        assert_eq!(state.write_opus(None, 24_000, 2), -2);

        // Disconnected stream returns -1 (fatal stream error).
        state.mark_disconnected();
        assert_eq!(state.write_opus(None, 48_000, 2), -1);
    }

    #[test]
    fn aaudio_10ms_plc_flush_telemetry_and_direct_sink_auto_unbind() {
        use std::sync::Mutex;
        use std::sync::atomic::AtomicU64;
        use vela_protocol::{AudioCodec, AudioFrameHeader};

        let state = Arc::new(AaudioSharedState::with_preroll(2, 48_000));
        state.set_stream_attributes(12, 0, 192);

        // Encode 10ms (480 frames/ch) Opus packets using RestrictedLowDelay @ 128 kbps.
        let mut enc =
            rusty_opus::OpusEncoder::new(48_000, 2, rusty_opus::Application::RestrictedLowDelay)
                .expect("opus encoder");
        enc.bitrate_bps = 128_000;
        let mut pcm_10ms = vec![0.0f32; 480 * 2];
        for i in 0..480 {
            let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.4;
            pcm_10ms[i * 2] = v;
            pcm_10ms[i * 2 + 1] = v;
        }
        let mut pkt = vec![0u8; 400];
        let n = enc.encode(&pcm_10ms, 480, &mut pkt).expect("encode 10ms");
        let opus_10ms = &pkt[..n];

        // 10ms Opus decode writes 960 stereo samples (480 frames * 2 ch), and subsequent PLC
        // MUST follow `last_decoded_frames` and also generate 960 stereo samples (10ms)!
        assert_eq!(state.write_opus(Some(opus_10ms), 48_000, 2), 960);
        assert_eq!(state.write_opus(None, 48_000, 2), 960);
        let snap_pre_flush = state.telemetry_snapshot();
        assert_eq!(snap_pre_flush.performance_mode, 12);
        assert_eq!(snap_pre_flush.sharing_mode, 0);
        assert!(snap_pre_flush.is_exclusive);
        assert_eq!(snap_pre_flush.frames_per_burst, 192);
        assert_eq!(snap_pre_flush.ring_ms_x10, 200); // 20.0ms buffered

        // flush() clears effective buffered count immediately, discards pre-flush audio on callback,
        // and re-arms pre-roll on the consumer thread even if `primed` was raced back to `true`
        // (zero spurious underruns!).
        state.flush();
        state.primed.store(true, Ordering::Release);
        assert_eq!(state.effective_available_read(), 0);
        assert_eq!(state.telemetry_snapshot().ring_ms_x10, 0);
        let mut out = vec![77i16; 384];
        assert!(state.render_callback_buffer(&mut out));
        assert!(out.iter().all(|&s| s == 0));
        assert_eq!(state.ring.available_read(), 0);
        assert_eq!(
            state.underrun_callbacks.load(Ordering::Relaxed),
            0,
            "consumer-side flush re-arm must prevent false underrun after flush"
        );

        // Direct sink routing: valid Opus packet handled in Rust and updates inbound byte counter.
        let bound = Mutex::new(Some(state.clone()));
        let inbound_bytes = AtomicU64::new(0);
        let hdr_ok = AudioFrameHeader {
            seq: 1,
            pts_us: 10_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        assert!(super::route_audio_frame_to_direct_state(
            &bound,
            &inbound_bytes,
            hdr_ok,
            opus_10ms
        ));
        assert_eq!(
            inbound_bytes.load(Ordering::Relaxed),
            (AudioFrameHeader::WIRE_LEN + opus_10ms.len()) as u64
        );
        assert!(bound.lock().unwrap().is_some());

        // Format change (-2: 24kHz mismatch) MUST auto-unbind and return false so caller forwards to Kotlin!
        let hdr_mismatch = AudioFrameHeader {
            sample_rate: 24_000,
            ..hdr_ok
        };
        assert!(!super::route_audio_frame_to_direct_state(
            &bound,
            &inbound_bytes,
            hdr_mismatch,
            opus_10ms
        ));
        assert!(bound.lock().unwrap().is_none());

        // Re-bind and test route disconnect (-1) auto-unbind + fallback return false!
        *bound.lock().unwrap() = Some(state.clone());
        state.mark_disconnected();
        assert!(!super::route_audio_frame_to_direct_state(
            &bound,
            &inbound_bytes,
            hdr_ok,
            opus_10ms
        ));
        assert!(bound.lock().unwrap().is_none());
    }
}
