//! Low-latency Windows WASAPI stereo audio player supporting BOTH `AudioCodec::Pcm16`
//! (Windows hosts) AND `AudioCodec::Opus` (macOS/WAN hosts via pure-Rust `rusty_opus::OpusDecoder`
//! with in-band FEC + PLC and zero external C libraries or inbox `MSOpusDecoder.dll` dependency).
//!
//! Uses a compact sequence-aware adaptive jitter/reorder ring + `IAudioClient3` minimal-period
//! event-driven WASAPI playback (with clean fallback to polling) targeting ~15–30ms glass-to-glass
//! audio latency so sound stays tightly locked to 60/120Hz video.

use bytes::Bytes;
use rusty_opus::OpusDecoder as RustyOpusCodec;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vela_protocol::{AudioCodec, AudioFrameHeader};

/// Converts interleaved signed 16-bit little-endian PCM bytes into normalized stereo `f32` samples.
pub fn pcm16_le_to_stereo_f32(payload: &[u8], channels: u8, out: &mut Vec<f32>) {
    out.clear();
    let sample_count = payload.len() / 2;
    if sample_count == 0 {
        return;
    }
    const SCALE: f32 = 1.0 / 32768.0;
    if channels <= 1 {
        out.reserve(sample_count * 2);
        for chunk in payload.as_chunks::<2>().0 {
            let s = f32::from(i16::from_le_bytes(*chunk)) * SCALE;
            out.push(s);
            out.push(s);
        }
    } else {
        let ch = usize::from(channels);
        let frames = sample_count / ch;
        out.reserve(frames * 2);
        for f in 0..frames {
            let base = f * ch * 2;
            let l = f32::from(i16::from_le_bytes([payload[base], payload[base + 1]])) * SCALE;
            let r = f32::from(i16::from_le_bytes([payload[base + 2], payload[base + 3]])) * SCALE;
            out.push(l);
            out.push(r);
        }
    }
}

/// Converts interleaved `f32` stereo samples (`in_rate`) to `out_rate` using clean linear
/// interpolation (zero-copy passthrough when rates match, e.g. standard 48 kHz).
pub fn resample_stereo_f32(src: &[f32], in_rate: u32, out_rate: u32, out: &mut Vec<f32>) {
    out.clear();
    let in_frames = src.len() / 2;
    if in_frames == 0 || in_rate == 0 || out_rate == 0 {
        return;
    }
    if in_rate == out_rate {
        out.extend_from_slice(&src[..in_frames * 2]);
        return;
    }
    let ratio = f64::from(in_rate) / f64::from(out_rate);
    let out_frames = ((in_frames as f64) / ratio).round().max(1.0) as usize;
    out.reserve(out_frames * 2);
    for i in 0..out_frames {
        let pos = (i as f64) * ratio;
        let idx0 = (pos.floor() as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (pos - idx0 as f64) as f32;
        let l = src[idx0 * 2] * (1.0 - frac) + src[idx1 * 2] * frac;
        let r = src[idx0 * 2 + 1] * (1.0 - frac) + src[idx1 * 2 + 1] * frac;
        out.push(l);
        out.push(r);
    }
}

/// Computes a reachable low-latency WASAPI lead-frame ceiling strictly below `buffer_frames`
/// (targeting `<= 30ms` total hardware ring lead while leaving room for the active period).
pub fn compute_max_lead_frames(out_rate: u32, buffer_frames: u32) -> u32 {
    if buffer_frames <= 1 {
        return 0;
    }
    let rate = u64::from(out_rate.max(8_000));
    let cap_30ms = ((rate * 30) / 1000) as u32;
    let one_10ms = ((rate * 10) / 1000) as u32;
    let headroom_cap = if buffer_frames > one_10ms {
        buffer_frames - one_10ms
    } else {
        buffer_frames - 1
    };
    cap_30ms.min(headroom_cap).min(buffer_frames - 1)
}

/// Selects the optimal minimal shared-mode engine period for `IAudioClient3::InitializeSharedAudioStream`.
///
/// Aligns to `fundamental_frames`, clamps to `[min_frames, default_frames]`, and targets the
/// smallest stable period `>= ~2.5ms` (capped at `10ms` when `min_frames` permits) so WASAPI
/// shared-mode latency drops from 10–20ms default down to ~2.67–5.33ms.
pub fn choose_wasapi_low_latency_period(
    out_rate: u32,
    default_frames: u32,
    fundamental_frames: u32,
    min_frames: u32,
    max_frames: u32,
) -> Option<u32> {
    if default_frames == 0 || min_frames == 0 || max_frames < min_frames {
        return None;
    }
    let rate = u64::from(out_rate.max(8_000));
    let target_floor = ((rate * 25) / 10_000).max(1) as u32; // 2.5ms floor
    let upper = default_frames.min(max_frames).max(min_frames);
    let mut chosen = min_frames.max(target_floor).min(upper);
    if fundamental_frames > 0 {
        let rem = chosen % fundamental_frames;
        if rem != 0 {
            chosen = chosen.saturating_add(fundamental_frames - rem);
        }
        if chosen < min_frames {
            let steps = min_frames.div_ceil(fundamental_frames);
            chosen = steps.saturating_mul(fundamental_frames);
        }
        if chosen > upper {
            chosen = (upper / fundamental_frames).saturating_mul(fundamental_frames);
        }
    }
    let final_period = chosen.clamp(min_frames, upper);
    (final_period > 0).then_some(final_period)
}

/// Write policy for a single resampled stereo audio packet against the WASAPI ring buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasapiWriteDecision {
    SkipEmpty,
    WriteWholeFrame(usize),
    DropExcessWholeFrame,
}

/// Decides whether a whole packet fits under the latency ceiling without mid-waveform truncation.
pub fn decide_wasapi_write(
    padding: u32,
    buffer_frames: u32,
    max_lead_frames: u32,
    frames: usize,
) -> WasapiWriteDecision {
    if frames == 0 {
        return WasapiWriteDecision::SkipEmpty;
    }
    if padding >= max_lead_frames {
        return WasapiWriteDecision::DropExcessWholeFrame;
    }
    let avail = buffer_frames.saturating_sub(padding) as usize;
    if avail < frames {
        return WasapiWriteDecision::DropExcessWholeFrame;
    }
    WasapiWriteDecision::WriteWholeFrame(frames)
}

/// Short linear fade-out/fade-in splice state eliminating audible clicks across whole-frame drops
/// and host-switch stream resets.
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct AudioFadeState {
    last_sample: [f32; 2],
    fade_in_pending: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl AudioFadeState {
    const FADE_FRAMES: usize = 48; // ~1ms @ 48kHz

    fn new() -> Self {
        Self {
            last_sample: [0.0, 0.0],
            fade_in_pending: false,
        }
    }

    fn reset(&mut self) {
        self.last_sample = [0.0, 0.0];
        self.fade_in_pending = true;
    }

    fn on_drop_or_discontinuity(&mut self, avail_frames: usize, out_fade: &mut Vec<f32>) -> usize {
        out_fade.clear();
        self.fade_in_pending = true;
        let [last_l, last_r] = self.last_sample;
        self.last_sample = [0.0, 0.0];
        if (last_l.abs() <= 1e-5 && last_r.abs() <= 1e-5) || avail_frames == 0 {
            return 0;
        }
        let fade_frames = avail_frames.min(Self::FADE_FRAMES);
        out_fade.reserve(fade_frames * 2);
        for i in 0..fade_frames {
            let gain = 1.0 - ((i + 1) as f32 / (fade_frames + 1) as f32);
            out_fade.push(last_l * gain);
            out_fade.push(last_r * gain);
        }
        fade_frames
    }

    fn prepare_write_frame(&mut self, stereo_f32: &mut [f32]) {
        let frames = stereo_f32.len() / 2;
        if frames == 0 {
            return;
        }
        if self.fade_in_pending {
            let ramp = frames.min(Self::FADE_FRAMES);
            for i in 0..ramp {
                let gain = (i + 1) as f32 / ramp as f32;
                stereo_f32[i * 2] *= gain;
                stereo_f32[i * 2 + 1] *= gain;
            }
            self.fade_in_pending = false;
        }
        let tail = (frames - 1) * 2;
        self.last_sample = [stereo_f32[tail], stereo_f32[tail + 1]];
    }
}

/// Format-aware Opus decoder cache that cleanly recreates the underlying decoder whenever
/// `(sample_rate, channels)` changes or `reset()` is invoked on host switch.
#[cfg_attr(not(windows), allow(dead_code))]
struct OpusDecoderCache<D> {
    decoder: Option<D>,
    active_config: Option<(u32, u8)>,
    failed_config: Option<(u32, u8)>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<D> OpusDecoderCache<D> {
    fn new() -> Self {
        Self {
            decoder: None,
            active_config: None,
            failed_config: None,
        }
    }

    fn reset(&mut self) {
        self.decoder = None;
        self.active_config = None;
        self.failed_config = None;
    }

    fn decode_with<E, FCreate, FDecode>(
        &mut self,
        sample_rate: u32,
        channels: u8,
        payload: &[u8],
        out: &mut Vec<f32>,
        create: FCreate,
        decode: FDecode,
    ) -> Result<bool, E>
    where
        FCreate: FnOnce(u32, u8) -> Result<D, E>,
        FDecode: FnOnce(&mut D, &[u8], &mut Vec<f32>) -> bool,
    {
        let rate = if sample_rate > 0 { sample_rate } else { 48_000 };
        let ch = channels.clamp(1, 2);
        let cfg = (rate, ch);
        if self.active_config != Some(cfg) {
            self.decoder = None;
            self.active_config = None;
            if self.failed_config != Some(cfg) {
                match create(rate, ch) {
                    Ok(dec) => {
                        self.decoder = Some(dec);
                        self.active_config = Some(cfg);
                        self.failed_config = None;
                    }
                    Err(err) => {
                        self.failed_config = Some(cfg);
                        return Err(err);
                    }
                }
            }
        }
        if let Some(ref mut dec) = self.decoder {
            Ok(decode(dec, payload, out))
        } else {
            Ok(false)
        }
    }
}

/// Pure-Rust `rusty_opus::OpusDecoder` wrapper supporting zero-allocation steady-state decode,
/// in-band SILK LBRR FEC (`decode_fec`), and packet-loss concealment (`decode(&[], ...)`).
pub struct RustyOpusDecoder {
    decoder: RustyOpusCodec,
    sample_rate: u32,
    channels: usize,
    scratch: Vec<f32>,
    last_frame_samples: usize,
}

impl RustyOpusDecoder {
    /// Maximum RFC 6716 Opus packet duration: 120ms @ 48kHz = 5760 samples/channel.
    const MAX_FRAME_SAMPLES: usize = 5760;

    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, String> {
        let valid_rate = match sample_rate {
            8_000 | 12_000 | 16_000 | 24_000 | 48_000 => sample_rate,
            _ => 48_000,
        };
        let ch = usize::from(channels.clamp(1, 2));
        let decoder = RustyOpusCodec::new(valid_rate as i32, ch)
            .map_err(|e| format!("rusty_opus::OpusDecoder::new({valid_rate}, {ch}) failed: {e}"))?;
        let default_20ms = (valid_rate as usize / 50).clamp(120, Self::MAX_FRAME_SAMPLES);
        Ok(Self {
            decoder,
            sample_rate: valid_rate,
            channels: ch,
            scratch: vec![0.0f32; Self::MAX_FRAME_SAMPLES * ch],
            last_frame_samples: default_20ms,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn last_frame_samples(&self) -> usize {
        self.last_frame_samples
    }

    fn write_scratch_to_stereo(&self, decoded_frames: usize, out_stereo: &mut Vec<f32>) {
        out_stereo.clear();
        if decoded_frames == 0 {
            return;
        }
        if self.channels == 1 {
            out_stereo.reserve(decoded_frames * 2);
            for &s in &self.scratch[..decoded_frames] {
                out_stereo.push(s);
                out_stereo.push(s);
            }
        } else {
            out_stereo.extend_from_slice(&self.scratch[..decoded_frames * 2]);
        }
    }

    pub fn decode_packet(&mut self, opus_bytes: &[u8], out_stereo: &mut Vec<f32>) -> bool {
        out_stereo.clear();
        if opus_bytes.is_empty() {
            return self.decode_plc(out_stereo);
        }
        let cap = (Self::MAX_FRAME_SAMPLES).min(self.scratch.len() / self.channels);
        match self.decoder.decode(opus_bytes, cap, &mut self.scratch) {
            Ok(frames) if frames > 0 => {
                self.last_frame_samples = frames.clamp(120, Self::MAX_FRAME_SAMPLES);
                self.write_scratch_to_stereo(frames, out_stereo);
                true
            }
            Ok(_) => false,
            Err(err) => {
                tracing::debug!("rusty_opus decode error: {err}");
                false
            }
        }
    }

    /// Reconstructs one lost frame using in-band FEC from `next_opus_bytes` (falling back
    /// automatically inside `rusty_opus` to PLC on CELT-only or non-LBRR packets).
    pub fn decode_fec_or_plc(
        &mut self,
        next_opus_bytes: Option<&[u8]>,
        out_stereo: &mut Vec<f32>,
    ) -> bool {
        out_stereo.clear();
        let req = self
            .last_frame_samples
            .clamp(120, (self.sample_rate as usize / 25).max(120))
            .min(self.scratch.len() / self.channels);
        let res = match next_opus_bytes {
            Some(next) if !next.is_empty() => self.decoder.decode_fec(next, req, &mut self.scratch),
            _ => self.decoder.decode(&[], req, &mut self.scratch),
        };
        match res {
            Ok(frames) if frames > 0 => {
                self.write_scratch_to_stereo(frames, out_stereo);
                true
            }
            _ => false,
        }
    }

    pub fn decode_plc(&mut self, out_stereo: &mut Vec<f32>) -> bool {
        self.decode_fec_or_plc(None, out_stereo)
    }
}

/// Decodes incoming remote audio packets (`Pcm16` or `Opus`) into interleaved stereo `f32`
/// using pure-Rust `rusty_opus::OpusDecoder` (supports FEC/PLC on all platforms).
pub struct WindowsAudioDecoder {
    opus: OpusDecoderCache<RustyOpusDecoder>,
}

impl WindowsAudioDecoder {
    pub fn new() -> Self {
        Self {
            opus: OpusDecoderCache::new(),
        }
    }

    /// Resets any cached Opus decoder state (called on host switches and endpoint reopens).
    pub fn reset(&mut self) {
        self.opus.reset();
    }

    pub fn decode_to_stereo_f32(
        &mut self,
        header: &AudioFrameHeader,
        payload: &[u8],
        out: &mut Vec<f32>,
    ) -> bool {
        out.clear();
        if payload.is_empty() {
            return false;
        }
        match header.codec {
            AudioCodec::Pcm16 => {
                pcm16_le_to_stereo_f32(payload, header.channels, out);
                !out.is_empty()
            }
            AudioCodec::Opus => match self.opus.decode_with(
                header.sample_rate,
                header.channels,
                payload,
                out,
                RustyOpusDecoder::new,
                |dec, bytes, dst| dec.decode_packet(bytes, dst),
            ) {
                Ok(decoded) => decoded,
                Err(err) => {
                    tracing::warn!("rusty_opus decoder init failed: {err}");
                    false
                }
            },
        }
    }

    /// Conceals one missing Opus frame via in-band FEC (from `next_payload`) or PLC.
    /// For PCM16 streams, emits a short silence concealment frame matching 20ms @ `sample_rate`.
    pub fn conceal_missing_to_stereo_f32(
        &mut self,
        codec: AudioCodec,
        sample_rate: u32,
        channels: u8,
        next_payload: Option<&[u8]>,
        out: &mut Vec<f32>,
    ) -> bool {
        out.clear();
        match codec {
            AudioCodec::Opus => {
                if let Some(ref mut dec) = self.opus.decoder {
                    return dec.decode_fec_or_plc(next_payload, out);
                }
                let rate = if sample_rate > 0 { sample_rate } else { 48_000 };
                let ch = channels.clamp(1, 2);
                if let Ok(mut dec) = RustyOpusDecoder::new(rate, ch) {
                    let ok = dec.decode_fec_or_plc(next_payload, out);
                    self.opus.decoder = Some(dec);
                    self.opus.active_config = Some((rate, ch));
                    return ok;
                }
                false
            }
            AudioCodec::Pcm16 => {
                let rate = if sample_rate > 0 { sample_rate } else { 48_000 };
                let frames = (rate as usize / 50).clamp(120, 2880);
                out.resize(frames * 2, 0.0);
                true
            }
        }
    }
}

impl Default for WindowsAudioDecoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Compact sequence-aware adaptive jitter / reorder / PLC ring targeting ~15–30ms playback delay.
#[derive(Debug)]
pub struct AudioJitterRing {
    /// Buffered out-of-order/pending packets indexed by monotonic unwrapped sequence number.
    slots: BTreeMap<u64, (QueuedAudioFrame, Instant)>,
    next_seq: Option<u64>,
    seq_epoch: u64,
    last_raw_seq: Option<u32>,
    /// Target reorder grace window (adapts smoothly between 12ms on LAN and 30ms under jitter).
    reorder_grace: Duration,
    last_arrival: Option<Instant>,
    jitter_ewma_ms: f64,
    missing_since: Option<Instant>,
    last_codec: AudioCodec,
    last_sample_rate: u32,
    last_channels: u8,
}

/// Action yielded by [`AudioJitterRing::pop_ready`].
pub enum AudioJitterAction {
    /// Decode and play the exact next in-sequence packet.
    PlayPacket(AudioFrameHeader, Bytes),
    /// Missing packet past reorder grace: invoke Opus in-band FEC (using optional `next_payload`)
    /// or PLC to fill the 20ms gap smoothly without stalling playback.
    ConcealMissing {
        codec: AudioCodec,
        sample_rate: u32,
        channels: u8,
        next_payload: Option<Bytes>,
    },
    /// Waiting for expected packet (caller should wait up to `Duration` or WASAPI event).
    Wait(Duration),
    /// Ring is empty.
    Empty,
}

impl Default for AudioJitterRing {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioJitterRing {
    /// Maximum packets retained in the reorder ring (`4 * 20ms = 80ms` hard ceiling; steady-state
    /// holds 0–1 packets = 0–20ms).
    pub const MAX_RING_PACKETS: usize = 4;
    const MIN_REORDER_GRACE: Duration = Duration::from_millis(12);
    const MAX_REORDER_GRACE: Duration = Duration::from_millis(30);
    /// Maximum sequential PLC gap before fast-forwarding to the oldest buffered packet.
    const MAX_GAP_CONCEAL: u64 = 3;

    pub fn new() -> Self {
        Self {
            slots: BTreeMap::new(),
            next_seq: None,
            seq_epoch: 0,
            last_raw_seq: None,
            reorder_grace: Self::MIN_REORDER_GRACE,
            last_arrival: None,
            jitter_ewma_ms: 0.0,
            missing_since: None,
            last_codec: AudioCodec::Opus,
            last_sample_rate: 48_000,
            last_channels: 2,
        }
    }

    pub fn reset(&mut self) {
        self.slots.clear();
        self.next_seq = None;
        self.seq_epoch = 0;
        self.last_raw_seq = None;
        self.reorder_grace = Self::MIN_REORDER_GRACE;
        self.last_arrival = None;
        self.jitter_ewma_ms = 0.0;
        self.missing_since = None;
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn reorder_grace(&self) -> Duration {
        self.reorder_grace
    }

    fn unwrap_seq(&mut self, raw: u32) -> u64 {
        if let Some(prev) = self.last_raw_seq {
            let diff = raw.wrapping_sub(prev) as i32;
            if diff > 0 && raw < prev {
                self.seq_epoch = self.seq_epoch.saturating_add(1);
            } else if diff < 0 && raw > prev && self.seq_epoch > 0 {
                return ((self.seq_epoch - 1) << 32) | u64::from(raw);
            }
        }
        self.last_raw_seq = Some(raw);
        (self.seq_epoch << 32) | u64::from(raw)
    }

    pub fn push(&mut self, header: AudioFrameHeader, payload: Bytes, now: Instant) {
        if let Some(prev_at) = self.last_arrival {
            let delta_ms = now.saturating_duration_since(prev_at).as_secs_f64() * 1000.0;
            // Nominal 20ms packet cadence; deviations estimate arrival jitter.
            let dev_ms = (delta_ms - 20.0).abs().min(80.0);
            self.jitter_ewma_ms = self.jitter_ewma_ms * 0.85 + dev_ms * 0.15;
            let grace_ms = (self.jitter_ewma_ms * 1.5).round().clamp(
                Self::MIN_REORDER_GRACE.as_millis() as f64,
                Self::MAX_REORDER_GRACE.as_millis() as f64,
            ) as u64;
            self.reorder_grace = Duration::from_millis(grace_ms);
        }
        self.last_arrival = Some(now);
        self.last_codec = header.codec;
        if header.sample_rate > 0 {
            self.last_sample_rate = header.sample_rate;
        }
        if header.channels > 0 {
            self.last_channels = header.channels;
        }

        let seq = self.unwrap_seq(header.seq);
        if let Some(expected) = self.next_seq {
            // Drop late duplicate / already-played packet (unless sender restarted seq near 0).
            if seq < expected {
                if expected.saturating_sub(seq) > 64 {
                    // Sender stream restarted sequence numbering: resync cleanly.
                    self.slots.clear();
                    self.next_seq = Some(seq);
                    self.missing_since = None;
                } else {
                    return;
                }
            }
        } else {
            self.next_seq = Some(seq);
        }

        self.slots
            .insert(seq, (QueuedAudioFrame { header, payload }, now));

        // Hard cap ring size: drop oldest buffered packets so latency never balloons to 100-240ms.
        while self.slots.len() > Self::MAX_RING_PACKETS {
            if let Some((oldest_seq, _)) = self.slots.pop_first() {
                self.next_seq = Some(oldest_seq.saturating_add(1));
                self.missing_since = None;
            }
        }
    }

    pub fn pop_ready(&mut self, now: Instant) -> AudioJitterAction {
        let Some(expected) = self.next_seq else {
            return AudioJitterAction::Empty;
        };

        // 1. Exact next expected packet is already buffered -> zero-delay immediate pop!
        if let Some((frame, _)) = self.slots.remove(&expected) {
            self.next_seq = Some(expected.saturating_add(1));
            self.missing_since = None;
            return AudioJitterAction::PlayPacket(frame.header, frame.payload);
        }

        // 2. Check whether a newer packet has already arrived (gap detected!).
        let Some(&first_avail_seq) = self.slots.keys().next() else {
            return AudioJitterAction::Empty;
        };
        let gap = first_avail_seq.saturating_sub(expected);
        if gap > Self::MAX_GAP_CONCEAL {
            // Large discontinuity (e.g. pause/roam): fast-forward cleanly to the earliest buffered packet.
            self.next_seq = Some(first_avail_seq);
            self.missing_since = None;
            if let Some((frame, _)) = self.slots.remove(&first_avail_seq) {
                self.next_seq = Some(first_avail_seq.saturating_add(1));
                return AudioJitterAction::PlayPacket(frame.header, frame.payload);
            }
            return AudioJitterAction::Empty;
        }

        // 3. Small gap (1..=3): wait up to `reorder_grace` (12–30ms) for out-of-order arrival,
        //    OR conceal immediately if backlog already holds >= 2 future packets.
        let since = *self.missing_since.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        if waited >= self.reorder_grace || self.slots.len() >= 2 {
            let next_payload = (gap == 1)
                .then(|| {
                    self.slots
                        .get(&first_avail_seq)
                        .map(|(f, _)| f.payload.clone())
                })
                .flatten();
            self.next_seq = Some(expected.saturating_add(1));
            self.missing_since = None;
            return AudioJitterAction::ConcealMissing {
                codec: self.last_codec,
                sample_rate: self.last_sample_rate,
                channels: self.last_channels,
                next_payload,
            };
        }

        AudioJitterAction::Wait(self.reorder_grace.saturating_sub(waited))
    }
}

#[derive(Debug)]
struct QueuedAudioFrame {
    header: AudioFrameHeader,
    payload: Bytes,
}

#[derive(Default)]
struct AudioQueueState {
    packets: VecDeque<QueuedAudioFrame>,
    pending_reset: bool,
    closed: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
enum AudioQueueItem {
    Frame(QueuedAudioFrame),
    Reset,
    Timeout,
    Closed,
}

#[derive(Clone)]
struct AudioPacketQueue {
    inner: Arc<(Mutex<AudioQueueState>, Condvar)>,
}

impl AudioPacketQueue {
    const MAX_QUEUED_PACKETS: usize = 5; // 5 * 20ms = 100ms hard ingress cap (jitter ring holds ~15-30ms)

    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(AudioQueueState::default()), Condvar::new())),
        }
    }

    fn push(&self, frame: QueuedAudioFrame) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return false;
        }
        // Drop oldest packet when full so fresh real-time audio replaces stale packets instead
        // of freezing out newer frames.
        if g.packets.len() >= Self::MAX_QUEUED_PACKETS {
            let _ = g.packets.pop_front();
        }
        g.packets.push_back(frame);
        cvar.notify_one();
        true
    }

    fn try_pop(&self) -> Option<AudioQueueItem> {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return Some(AudioQueueItem::Closed);
        }
        if g.pending_reset {
            g.pending_reset = false;
            return Some(AudioQueueItem::Reset);
        }
        g.packets.pop_front().map(AudioQueueItem::Frame)
    }

    fn request_reset(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.closed {
            g.packets.clear();
            g.pending_reset = true;
            cvar.notify_one();
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn drain_packets(&self) {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.packets.clear();
    }

    fn close(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        g.packets.clear();
        cvar.notify_all();
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_closed(&self) -> bool {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    fn recv_timeout(&self, timeout: Duration) -> AudioQueueItem {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + timeout;
        loop {
            if g.closed {
                return AudioQueueItem::Closed;
            }
            if g.pending_reset {
                g.pending_reset = false;
                return AudioQueueItem::Reset;
            }
            if let Some(pkt) = g.packets.pop_front() {
                return AudioQueueItem::Frame(pkt);
            }
            let now = Instant::now();
            if now >= deadline {
                return AudioQueueItem::Timeout;
            }
            let wait_dur = deadline - now;
            let (next_g, wait_res) = cvar
                .wait_timeout(g, wait_dur)
                .unwrap_or_else(|e| e.into_inner());
            g = next_g;
            if wait_res.timed_out() && !g.closed && !g.pending_reset && g.packets.is_empty() {
                return AudioQueueItem::Timeout;
            }
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
trait RenderEndpoint {
    fn device_id(&self) -> Option<&str>;
    fn sample_rate(&self) -> u32;
    fn buffer_frames(&self) -> u32;
    fn current_padding(&mut self) -> Result<u32, String>;
    fn write_stereo_f32(&mut self, stereo_f32: &[f32]) -> Result<(), String>;
    fn flush_hardware(&mut self) -> Result<(), String>;
    fn stop_hardware(&mut self);
    /// Event-driven wait for the next WASAPI render buffer period (no-op on polling endpoints).
    fn wait_for_render_ready(&mut self, _timeout: Duration) {}
    /// Returns `true` when `wait_for_render_ready` is backed by a real WASAPI event handle.
    fn is_event_driven(&self) -> bool {
        false
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
trait RenderBackend {
    type Endpoint: RenderEndpoint;

    fn open_default_endpoint(&mut self) -> Result<Self::Endpoint, String>;
    fn current_default_device_id(&mut self) -> Option<String>;
    fn decode_packet(
        &mut self,
        header: &AudioFrameHeader,
        payload: &[u8],
        out: &mut Vec<f32>,
    ) -> bool;
    fn conceal_missing(
        &mut self,
        _codec: AudioCodec,
        _sample_rate: u32,
        _channels: u8,
        _next_payload: Option<&[u8]>,
        _out: &mut Vec<f32>,
    ) -> bool {
        false
    }
    fn reset_decoder(&mut self);
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy)]
struct RenderLoopTimings {
    endpoint_poll_interval: Duration,
    reopen_delay: Duration,
    recv_poll_timeout: Duration,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn wait_interruptible_reopen(queue: &AudioPacketQueue, stop: &AtomicBool, total: Duration) {
    let deadline = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) && !queue.is_closed() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let step = (deadline - now).min(Duration::from_millis(25));
        std::thread::sleep(step);
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn run_render_loop_with_backend<B: RenderBackend>(
    queue: &AudioPacketQueue,
    stop: &AtomicBool,
    enabled: &AtomicBool,
    muted: &AtomicBool,
    backend: &mut B,
    timings: RenderLoopTimings,
) {
    let mut decoded = Vec::<f32>::with_capacity(4096);
    let mut resampled = Vec::<f32>::with_capacity(4096);
    let mut pcm_staging = VecDeque::<f32>::with_capacity(8192);
    let mut write_chunk = Vec::<f32>::with_capacity(4096);
    let mut fade_scratch = Vec::<f32>::with_capacity(AudioFadeState::FADE_FRAMES * 2);
    let mut jitter_ring = AudioJitterRing::new();
    let mut reopen_count = 0u32;

    while !stop.load(Ordering::Relaxed) && !queue.is_closed() {
        let mut endpoint = match backend.open_default_endpoint() {
            Ok(ep) => ep,
            Err(err) => {
                tracing::debug!("WASAPI render endpoint open failed (will retry): {err}");
                queue.drain_packets();
                jitter_ring.reset();
                pcm_staging.clear();
                wait_interruptible_reopen(queue, stop, timings.reopen_delay);
                continue;
            }
        };

        if reopen_count > 0 {
            queue.drain_packets();
            jitter_ring.reset();
            pcm_staging.clear();
        }
        let out_rate = endpoint.sample_rate().max(8_000);
        let buffer_frames = endpoint.buffer_frames();
        let max_lead_frames = compute_max_lead_frames(out_rate, buffer_frames);
        // Total staged + hardware ceiling (~35ms) ensures low latency even with small IAudioClient3
        // periods (2.67–10ms where buffer_frames < 960 frames of one 20ms Opus packet).
        let max_total_lead_frames =
            ((u64::from(out_rate) * 35) / 1000).max(u64::from(buffer_frames)) as usize;
        let mut fade = AudioFadeState::new();
        let mut last_endpoint_check = Instant::now();
        let mut needs_reopen = false;

        while !stop.load(Ordering::Relaxed) {
            if last_endpoint_check.elapsed() >= timings.endpoint_poll_interval {
                last_endpoint_check = Instant::now();
                if let Some(cur_id) = backend.current_default_device_id()
                    && endpoint.device_id() != Some(cur_id.as_str())
                {
                    tracing::info!("WASAPI default render endpoint changed; reopening seamlessly");
                    needs_reopen = true;
                    break;
                }
            }

            // 1. Drain any freshly arrived packets from the ingress queue into the reorder ring.
            let mut saw_reset = false;
            while let Some(item) = queue.try_pop() {
                match item {
                    AudioQueueItem::Frame(p) => {
                        jitter_ring.push(p.header, p.payload, Instant::now());
                    }
                    AudioQueueItem::Reset => {
                        saw_reset = true;
                        break;
                    }
                    AudioQueueItem::Closed => {
                        endpoint.stop_hardware();
                        return;
                    }
                    AudioQueueItem::Timeout => break,
                }
            }

            if saw_reset {
                backend.reset_decoder();
                jitter_ring.reset();
                pcm_staging.clear();
                fade.reset();
                if let Err(err) = endpoint.flush_hardware() {
                    tracing::info!(
                        "WASAPI flush failed during stream reset ({err}); reopening endpoint"
                    );
                    needs_reopen = true;
                    break;
                }
                continue;
            }

            // 2. If staging has audio waiting to flush to a small IAudioClient3 ring, write it now.
            if !pcm_staging.is_empty() {
                let padding = match endpoint.current_padding() {
                    Ok(p) => p,
                    Err(err) => {
                        tracing::info!(
                            "WASAPI endpoint invalidated on GetCurrentPadding ({err}); reopening"
                        );
                        needs_reopen = true;
                        break;
                    }
                };
                let avail_frames = buffer_frames.saturating_sub(padding) as usize;
                let staged_frames = pcm_staging.len() / 2;
                let to_write = avail_frames.min(staged_frames);
                if to_write > 0 {
                    write_chunk.clear();
                    write_chunk.reserve(to_write * 2);
                    for _ in 0..(to_write * 2) {
                        if let Some(s) = pcm_staging.pop_front() {
                            write_chunk.push(s);
                        }
                    }
                    fade.prepare_write_frame(&mut write_chunk);
                    if let Err(err) = endpoint.write_stereo_f32(&write_chunk) {
                        tracing::info!("WASAPI render write failed ({err}); reopening");
                        needs_reopen = true;
                        break;
                    }
                } else if endpoint.is_event_driven() {
                    endpoint.wait_for_render_ready(Duration::from_millis(8));
                    continue;
                }
            }

            // 3. Pop next ordered packet (or conceal missing packet via Opus FEC/PLC).
            let now = Instant::now();
            match jitter_ring.pop_ready(now) {
                AudioJitterAction::PlayPacket(header, payload) => {
                    if !enabled.load(Ordering::Relaxed) || muted.load(Ordering::Relaxed) {
                        fade.reset();
                        pcm_staging.clear();
                        continue;
                    }
                    if !backend.decode_packet(&header, &payload, &mut decoded) {
                        continue;
                    }
                    let in_rate = if header.sample_rate > 0 {
                        header.sample_rate
                    } else {
                        48_000
                    };
                    resample_stereo_f32(&decoded, in_rate, out_rate, &mut resampled);
                }
                AudioJitterAction::ConcealMissing {
                    codec,
                    sample_rate,
                    channels,
                    next_payload,
                } => {
                    if !enabled.load(Ordering::Relaxed) || muted.load(Ordering::Relaxed) {
                        fade.reset();
                        pcm_staging.clear();
                        continue;
                    }
                    if !backend.conceal_missing(
                        codec,
                        sample_rate,
                        channels,
                        next_payload.as_deref(),
                        &mut decoded,
                    ) {
                        continue;
                    }
                    let in_rate = if sample_rate > 0 { sample_rate } else { 48_000 };
                    resample_stereo_f32(&decoded, in_rate, out_rate, &mut resampled);
                }
                AudioJitterAction::Wait(wait_dur) => {
                    let step = wait_dur.min(timings.recv_poll_timeout);
                    if !pcm_staging.is_empty() && endpoint.is_event_driven() {
                        endpoint.wait_for_render_ready(step.min(Duration::from_millis(5)));
                        continue;
                    }
                    match queue.recv_timeout(step) {
                        AudioQueueItem::Frame(p) => {
                            jitter_ring.push(p.header, p.payload, Instant::now());
                        }
                        AudioQueueItem::Reset => {
                            backend.reset_decoder();
                            jitter_ring.reset();
                            pcm_staging.clear();
                            fade.reset();
                            if endpoint.flush_hardware().is_err() {
                                needs_reopen = true;
                                break;
                            }
                        }
                        AudioQueueItem::Closed => {
                            endpoint.stop_hardware();
                            return;
                        }
                        AudioQueueItem::Timeout => {}
                    }
                    continue;
                }
                AudioJitterAction::Empty => {
                    if !pcm_staging.is_empty() {
                        if endpoint.is_event_driven() {
                            endpoint.wait_for_render_ready(Duration::from_millis(8));
                        } else {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        continue;
                    }
                    match queue.recv_timeout(timings.recv_poll_timeout) {
                        AudioQueueItem::Frame(p) => {
                            jitter_ring.push(p.header, p.payload, Instant::now());
                        }
                        AudioQueueItem::Reset => {
                            backend.reset_decoder();
                            jitter_ring.reset();
                            pcm_staging.clear();
                            fade.reset();
                            if endpoint.flush_hardware().is_err() {
                                needs_reopen = true;
                                break;
                            }
                        }
                        AudioQueueItem::Closed => {
                            endpoint.stop_hardware();
                            return;
                        }
                        AudioQueueItem::Timeout => {}
                    }
                    continue;
                }
            }

            let frames = resampled.len() / 2;
            if frames == 0 {
                continue;
            }

            let padding = match endpoint.current_padding() {
                Ok(p) => p,
                Err(err) => {
                    tracing::info!(
                        "WASAPI endpoint invalidated on GetCurrentPadding ({err}); reopening"
                    );
                    needs_reopen = true;
                    break;
                }
            };

            // For small low-latency IAudioClient3 rings (`buffer_frames <= frames`), stage into
            // `pcm_staging` (strictly capped at `max_total_lead_frames`) and drain immediately!
            let total_lead_frames = (padding as usize) + (pcm_staging.len() / 2);
            if (buffer_frames as usize) <= frames {
                if total_lead_frames >= max_total_lead_frames {
                    let avail = buffer_frames.saturating_sub(padding) as usize;
                    let fade_frames = fade.on_drop_or_discontinuity(avail, &mut fade_scratch);
                    if fade_frames > 0
                        && let Err(err) =
                            endpoint.write_stereo_f32(&fade_scratch[..fade_frames * 2])
                    {
                        tracing::info!("WASAPI fade-out write failed ({err}); reopening");
                        needs_reopen = true;
                        break;
                    }
                    continue;
                }
                pcm_staging.extend(resampled.iter().copied());
                let avail_frames = buffer_frames.saturating_sub(padding) as usize;
                let to_write = avail_frames.min(pcm_staging.len() / 2);
                if to_write > 0 {
                    write_chunk.clear();
                    write_chunk.reserve(to_write * 2);
                    for _ in 0..(to_write * 2) {
                        if let Some(s) = pcm_staging.pop_front() {
                            write_chunk.push(s);
                        }
                    }
                    fade.prepare_write_frame(&mut write_chunk);
                    if let Err(err) = endpoint.write_stereo_f32(&write_chunk) {
                        tracing::info!("WASAPI render write failed ({err}); reopening");
                        needs_reopen = true;
                        break;
                    }
                }
                continue;
            }

            match decide_wasapi_write(padding, buffer_frames, max_lead_frames, frames) {
                WasapiWriteDecision::SkipEmpty => continue,
                WasapiWriteDecision::DropExcessWholeFrame => {
                    let avail = buffer_frames.saturating_sub(padding) as usize;
                    let fade_frames = fade.on_drop_or_discontinuity(avail, &mut fade_scratch);
                    if fade_frames > 0
                        && let Err(err) =
                            endpoint.write_stereo_f32(&fade_scratch[..fade_frames * 2])
                    {
                        tracing::info!("WASAPI fade-out write failed ({err}); reopening");
                        needs_reopen = true;
                        break;
                    }
                }
                WasapiWriteDecision::WriteWholeFrame(write_frames) => {
                    fade.prepare_write_frame(&mut resampled[..write_frames * 2]);
                    if let Err(err) = endpoint.write_stereo_f32(&resampled[..write_frames * 2]) {
                        tracing::info!("WASAPI render write failed ({err}); reopening");
                        needs_reopen = true;
                        break;
                    }
                }
            }
        }

        endpoint.stop_hardware();
        if needs_reopen && !stop.load(Ordering::Relaxed) && !queue.is_closed() {
            reopen_count = reopen_count.saturating_add(1);
            backend.reset_decoder();
            jitter_ring.reset();
            pcm_staging.clear();
            wait_interruptible_reopen(queue, stop, timings.reopen_delay);
        } else {
            break;
        }
    }
}

/// Bounded-latency Windows WASAPI audio playback controller for Desktop Viewer.
pub struct ViewerAudioPlayer {
    enabled: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    queue: Mutex<Option<AudioPacketQueue>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for ViewerAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewerAudioPlayer {
    pub fn new() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            queue: Mutex::new(None),
            thread: Mutex::new(None),
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn start(&self) {
        self.enabled.store(true, Ordering::SeqCst);
        let mut guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref handle) = *guard {
            if !handle.is_finished() {
                return;
            }
            if let Some(dead) = guard.take() {
                let _ = dead.join();
            }
        }
        self.stop.store(false, Ordering::SeqCst);
        let queue = AudioPacketQueue::new();
        *self.queue.lock().unwrap_or_else(|e| e.into_inner()) = Some(queue.clone());

        let stop = Arc::clone(&self.stop);
        let enabled = Arc::clone(&self.enabled);
        let muted = Arc::clone(&self.muted);
        let handle = std::thread::Builder::new()
            .name("vela-viewer-wasapi".to_string())
            .spawn(move || {
                #[cfg(windows)]
                win32::run_wasapi_render_loop(queue, stop, enabled, muted);
                #[cfg(not(windows))]
                {
                    // Stay parked cleanly until stopped so non-Windows tests observe a live thread.
                    while !stop.load(Ordering::Relaxed) {
                        match queue.recv_timeout(Duration::from_millis(40)) {
                            AudioQueueItem::Closed => break,
                            AudioQueueItem::Frame(_)
                            | AudioQueueItem::Reset
                            | AudioQueueItem::Timeout => {}
                        }
                    }
                    let _ = (enabled, muted);
                }
            })
            .ok();
        *guard = handle;
    }

    /// Flushes all queued frames, hardware ring audio, and Opus decoder state cleanly so audio
    /// from an outgoing host never bleeds into an incoming host on slot switch or new dial.
    pub fn reset_stream(&self) {
        if let Ok(guard) = self.queue.lock()
            && let Some(ref queue) = *guard
        {
            queue.request_reset();
        }
    }

    pub fn stop(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        if let Some(queue) = self.queue.lock().unwrap_or_else(|e| e.into_inner()).take() {
            queue.close();
        }
        if let Some(handle) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }

    pub fn enqueue(&self, header: AudioFrameHeader, payload: Bytes) {
        if !self.enabled.load(Ordering::Relaxed)
            || self.muted.load(Ordering::Relaxed)
            || payload.is_empty()
        {
            return;
        }
        if let Ok(guard) = self.queue.lock()
            && let Some(ref queue) = *guard
        {
            // Bounded non-blocking enqueue: drop excess packet if audio hardware backs up past 140ms.
            let _ = queue.push(QueuedAudioFrame { header, payload });
        }
    }
}

impl Drop for ViewerAudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Enforces strict teardown ordering: inner Media Foundation / COM resources (`R`) are ALWAYS
/// dropped BEFORE invoking the `MFShutdown` teardown closure (`F`).
#[cfg(test)]
struct MfResourceScope<R, F: FnOnce()> {
    resources: Option<R>,
    shutdown: Option<F>,
}

#[cfg(test)]
impl<R, F: FnOnce()> MfResourceScope<R, F> {
    fn new(resources: R, shutdown: F) -> Self {
        Self {
            resources: Some(resources),
            shutdown: Some(shutdown),
        }
    }

    fn get(&self) -> Option<&R> {
        self.resources.as_ref()
    }
}

#[cfg(test)]
impl<R, F: FnOnce()> Drop for MfResourceScope<R, F> {
    fn drop(&mut self) {
        // Strictly release all MF/COM interfaces BEFORE MFShutdown() executes.
        drop(self.resources.take());
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

#[cfg(windows)]
mod win32 {
    use super::{
        AudioPacketQueue, RenderBackend, RenderEndpoint, RenderLoopTimings, WindowsAudioDecoder,
        choose_wasapi_low_latency_period, run_render_loop_with_backend,
    };
    use crate::audio::{WasapiSampleFormat, classify_wasapi_sample_format};
    use std::sync::{Arc, atomic::AtomicBool};
    use std::time::Duration;
    use vela_protocol::{AudioCodec, AudioFrameHeader};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient, IAudioClient3,
        IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::{Interface, PCWSTR};

    struct EventHandleGuard(HANDLE);
    impl EventHandleGuard {
        fn create_auto_reset() -> Option<Self> {
            unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .ok()
                .filter(|h| !h.is_invalid())
                .map(Self)
        }

        fn handle(&self) -> HANDLE {
            self.0
        }
    }
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn read_device_id(device: &IMMDevice) -> Option<String> {
        let pwstr = unsafe { device.GetId() }.ok()?;
        let id = unsafe { pwstr.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
        id
    }

    struct WasapiRenderEndpoint {
        device_id: Option<String>,
        client: IAudioClient,
        render: IAudioRenderClient,
        render_event: Option<EventHandleGuard>,
        out_rate: u32,
        out_channels: usize,
        buffer_frames: u32,
        sample_fmt: WasapiSampleFormat,
    }

    impl RenderEndpoint for WasapiRenderEndpoint {
        fn device_id(&self) -> Option<&str> {
            self.device_id.as_deref()
        }

        fn sample_rate(&self) -> u32 {
            self.out_rate
        }

        fn buffer_frames(&self) -> u32 {
            self.buffer_frames
        }

        fn current_padding(&mut self) -> std::result::Result<u32, String> {
            unsafe { self.client.GetCurrentPadding() }
                .map_err(|e| format!("GetCurrentPadding failed: {e}"))
        }

        fn write_stereo_f32(&mut self, stereo_f32: &[f32]) -> std::result::Result<(), String> {
            let frames = (stereo_f32.len() / 2) as u32;
            if frames == 0 {
                return Ok(());
            }
            let dst = unsafe { self.render.GetBuffer(frames) }
                .map_err(|e| format!("GetBuffer({frames}) failed: {e}"))?;
            write_stereo_to_wasapi(dst, stereo_f32, self.out_channels, self.sample_fmt);
            unsafe { self.render.ReleaseBuffer(frames, 0) }
                .map_err(|e| format!("ReleaseBuffer({frames}) failed: {e}"))
        }

        fn flush_hardware(&mut self) -> std::result::Result<(), String> {
            unsafe { self.client.Stop() }.map_err(|e| format!("Stop failed: {e}"))?;
            unsafe { self.client.Reset() }.map_err(|e| format!("Reset failed: {e}"))?;
            unsafe { self.client.Start() }.map_err(|e| format!("Start failed: {e}"))
        }

        fn stop_hardware(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }

        fn wait_for_render_ready(&mut self, timeout: Duration) {
            if let Some(ref ev) = self.render_event {
                let ms = timeout.as_millis().clamp(1, 50) as u32;
                unsafe {
                    let _ = WaitForSingleObject(ev.handle(), ms);
                }
            }
        }

        fn is_event_driven(&self) -> bool {
            self.render_event.is_some()
        }
    }

    struct WasapiRenderBackend {
        enumerator: IMMDeviceEnumerator,
        decoder: WindowsAudioDecoder,
    }

    impl RenderBackend for WasapiRenderBackend {
        type Endpoint = WasapiRenderEndpoint;

        fn open_default_endpoint(&mut self) -> std::result::Result<Self::Endpoint, String> {
            let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
            let device_id = read_device_id(&device);

            struct OpenedRenderClient {
                client: IAudioClient,
                render_event: Option<EventHandleGuard>,
                out_rate: u32,
                out_channels: usize,
                sample_fmt: WasapiSampleFormat,
                mode_label: &'static str,
            }

            // 1. Prefer `IAudioClient3::InitializeSharedAudioStream` with minimal engine period
            //    and `AUDCLNT_STREAMFLAGS_EVENTCALLBACK` (~2.67–10ms WASAPI ring latency!).
            let mut initialized_client: Option<OpenedRenderClient> = None;

            if let Ok(client3) = unsafe { device.Activate::<IAudioClient3>(CLSCTX_ALL, None) }
                && let Ok(mix_ptr) = unsafe { client3.GetMixFormat() }
            {
                let mix = unsafe { *mix_ptr };
                let out_rate = mix.nSamplesPerSec.max(8_000);
                let out_channels = usize::from(mix.nChannels.max(1));
                let sample_fmt = detect_mix_format(mix_ptr);
                if sample_fmt != WasapiSampleFormat::Unsupported {
                    let mut default_p = 0u32;
                    let mut fundamental_p = 0u32;
                    let mut min_p = 0u32;
                    let mut max_p = 0u32;
                    if unsafe {
                        client3.GetSharedModeEnginePeriod(
                            mix_ptr,
                            &mut default_p,
                            &mut fundamental_p,
                            &mut min_p,
                            &mut max_p,
                        )
                    }
                    .is_ok()
                        && let Some(period) = choose_wasapi_low_latency_period(
                            out_rate,
                            default_p,
                            fundamental_p,
                            min_p,
                            max_p,
                        )
                        && let Some(ev) = EventHandleGuard::create_auto_reset()
                        && unsafe {
                            client3.InitializeSharedAudioStream(
                                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                period,
                                mix_ptr,
                                None,
                            )
                        }
                        .is_ok()
                        && unsafe { client3.SetEventHandle(ev.handle()) }.is_ok()
                        && let Ok(client) = client3.cast::<IAudioClient>()
                    {
                        initialized_client = Some(OpenedRenderClient {
                            client,
                            render_event: Some(ev),
                            out_rate,
                            out_channels,
                            sample_fmt,
                            mode_label: "IAudioClient3_event_min_period",
                        });
                    }
                }
                unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
            }

            // 2. Fallback to standard `IAudioClient` (event-driven 30ms first, then polling 40ms).
            let OpenedRenderClient {
                client,
                render_event,
                out_rate,
                out_channels,
                sample_fmt,
                mode_label,
            } = if let Some(init) = initialized_client {
                init
            } else {
                let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                    .map_err(|e| format!("IMMDevice::Activate(IAudioClient) failed: {e}"))?;
                let mix_ptr = unsafe { client.GetMixFormat() }
                    .map_err(|e| format!("IAudioClient::GetMixFormat failed: {e}"))?;
                let mix = unsafe { *mix_ptr };
                let out_rate = mix.nSamplesPerSec.max(8_000);
                let out_channels = usize::from(mix.nChannels.max(1));
                let sample_fmt = detect_mix_format(mix_ptr);
                if sample_fmt == WasapiSampleFormat::Unsupported {
                    unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
                    return Err("unsupported WASAPI mix format".to_string());
                }

                let mut ev_opt = EventHandleGuard::create_auto_reset();
                let event_ok = if let Some(ref ev) = ev_opt {
                    let buf_30ms_100ns = 300_000i64;
                    unsafe {
                        client.Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            buf_30ms_100ns,
                            0,
                            mix_ptr,
                            None,
                        )
                    }
                    .is_ok()
                        && unsafe { client.SetEventHandle(ev.handle()) }.is_ok()
                } else {
                    false
                };

                if event_ok {
                    unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
                    OpenedRenderClient {
                        client,
                        render_event: ev_opt,
                        out_rate,
                        out_channels,
                        sample_fmt,
                        mode_label: "IAudioClient_event_30ms",
                    }
                } else {
                    ev_opt = None;
                    // Re-activate fresh client for clean polling fallback if event Initialize failed.
                    drop(client);
                    let client_poll: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                        .map_err(|e| {
                            unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
                            format!("IMMDevice::Activate(IAudioClient poll) failed: {e}")
                        })?;
                    let buf_40ms_100ns = 400_000i64;
                    let init_res = unsafe {
                        client_poll.Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            0,
                            buf_40ms_100ns,
                            0,
                            mix_ptr,
                            None,
                        )
                    };
                    unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
                    init_res.map_err(|e| format!("WASAPI IAudioClient::Initialize failed: {e}"))?;
                    OpenedRenderClient {
                        client: client_poll,
                        render_event: ev_opt,
                        out_rate,
                        out_channels,
                        sample_fmt,
                        mode_label: "IAudioClient_poll_40ms",
                    }
                }
            };

            let buffer_frames = unsafe { client.GetBufferSize() }
                .map_err(|e| format!("GetBufferSize failed: {e}"))?;
            let render: IAudioRenderClient = unsafe { client.GetService() }
                .map_err(|e| format!("GetService(IAudioRenderClient) failed: {e}"))?;
            unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start failed: {e}"))?;

            tracing::info!(
                "WASAPI viewer render opened ({mode_label}): {}Hz {}ch buffer_frames={} ({:.1}ms)",
                out_rate,
                out_channels,
                buffer_frames,
                (f64::from(buffer_frames) * 1000.0) / f64::from(out_rate),
            );

            Ok(WasapiRenderEndpoint {
                device_id,
                client,
                render,
                render_event,
                out_rate,
                out_channels,
                buffer_frames,
                sample_fmt,
            })
        }

        fn current_default_device_id(&mut self) -> Option<String> {
            let dev = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
            read_device_id(&dev)
        }

        fn decode_packet(
            &mut self,
            header: &AudioFrameHeader,
            payload: &[u8],
            out: &mut Vec<f32>,
        ) -> bool {
            self.decoder.decode_to_stereo_f32(header, payload, out)
        }

        fn conceal_missing(
            &mut self,
            codec: AudioCodec,
            sample_rate: u32,
            channels: u8,
            next_payload: Option<&[u8]>,
            out: &mut Vec<f32>,
        ) -> bool {
            self.decoder.conceal_missing_to_stereo_f32(
                codec,
                sample_rate,
                channels,
                next_payload,
                out,
            )
        }

        fn reset_decoder(&mut self) {
            self.decoder.reset();
        }
    }

    pub fn run_wasapi_render_loop(
        queue: AudioPacketQueue,
        stop: Arc<AtomicBool>,
        enabled: Arc<AtomicBool>,
        muted: Arc<AtomicBool>,
    ) {
        let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let enumerator_res: windows::core::Result<IMMDeviceEnumerator> =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
        if let Ok(enumerator) = enumerator_res {
            let mut backend = WasapiRenderBackend {
                enumerator,
                decoder: WindowsAudioDecoder::new(),
            };
            run_render_loop_with_backend(
                &queue,
                &stop,
                &enabled,
                &muted,
                &mut backend,
                RenderLoopTimings {
                    endpoint_poll_interval: Duration::from_millis(300),
                    reopen_delay: Duration::from_millis(180),
                    recv_poll_timeout: Duration::from_millis(12),
                },
            );
        } else {
            tracing::warn!("WASAPI MMDeviceEnumerator CoCreateInstance failed");
        }
        if co_ok {
            unsafe { CoUninitialize() };
        }
    }

    fn detect_mix_format(mix_ptr: *const WAVEFORMATEX) -> WasapiSampleFormat {
        let mix = unsafe { *mix_ptr };
        let sub_guid = if mix.wFormatTag == 0xFFFE && usize::from(mix.cbSize) >= 22 {
            let ext = unsafe { *(mix_ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
            let g = ext.SubFormat;
            Some(g.to_u128())
        } else {
            None
        };
        let sub_data1 = sub_guid.map(|u| (u >> 96) as u32);
        classify_wasapi_sample_format(mix.wFormatTag, mix.wBitsPerSample, sub_data1)
    }

    fn write_stereo_to_wasapi(
        dst: *mut u8,
        stereo_f32: &[f32],
        out_channels: usize,
        fmt: WasapiSampleFormat,
    ) {
        let frames = stereo_f32.len() / 2;
        match fmt {
            WasapiSampleFormat::Float32 => {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(dst.cast::<f32>(), frames * out_channels)
                };
                for f in 0..frames {
                    let l = stereo_f32[f * 2];
                    let r = stereo_f32[f * 2 + 1];
                    let base = f * out_channels;
                    if out_channels == 1 {
                        out[base] = (l + r) * 0.5;
                    } else {
                        out[base] = l;
                        out[base + 1] = r;
                        for extra in 2..out_channels {
                            out[base + extra] = 0.0;
                        }
                    }
                }
            }
            WasapiSampleFormat::Pcm16 => {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(dst.cast::<i16>(), frames * out_channels)
                };
                for f in 0..frames {
                    let l = (stereo_f32[f * 2].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    let r = (stereo_f32[f * 2 + 1].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    let base = f * out_channels;
                    if out_channels == 1 {
                        out[base] = ((i32::from(l) + i32::from(r)) / 2) as i16;
                    } else {
                        out[base] = l;
                        out[base + 1] = r;
                        for extra in 2..out_channels {
                            out[base + extra] = 0;
                        }
                    }
                }
            }
            WasapiSampleFormat::Pcm32 => {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(dst.cast::<i32>(), frames * out_channels)
                };
                for f in 0..frames {
                    let l =
                        (f64::from(stereo_f32[f * 2].clamp(-1.0, 1.0)) * 2_147_483_647.0) as i32;
                    let r = (f64::from(stereo_f32[f * 2 + 1].clamp(-1.0, 1.0)) * 2_147_483_647.0)
                        as i32;
                    let base = f * out_channels;
                    if out_channels == 1 {
                        out[base] = ((i64::from(l) + i64::from(r)) / 2) as i32;
                    } else {
                        out[base] = l;
                        out[base + 1] = r;
                        for extra in 2..out_channels {
                            out[base + extra] = 0;
                        }
                    }
                }
            }
            WasapiSampleFormat::Unsupported => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pcm16_and_resamples_stereo_cleanly() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&16384i16.to_le_bytes());
        raw.extend_from_slice(&(-16384i16).to_le_bytes());
        let mut out = Vec::new();
        pcm16_le_to_stereo_f32(&raw, 2, &mut out);
        assert_eq!(out.len(), 2);
        assert!((out[0] - 0.5).abs() < 1e-3);
        assert!((out[1] + 0.5).abs() < 1e-3);

        let mut resampled = Vec::new();
        resample_stereo_f32(&[0.0, 0.0, 1.0, -1.0], 48_000, 96_000, &mut resampled);
        assert_eq!(resampled.len(), 8);
        assert!((resampled[0] - 0.0).abs() < 1e-4);
    }

    #[test]
    fn mf_opus_resource_scope_drops_com_interfaces_before_mf_shutdown() {
        use std::sync::{Arc, Mutex};

        struct FakeMft(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for FakeMft {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("release_imf_transform");
            }
        }

        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        {
            let ev_mft = Arc::clone(&events);
            let ev_sd = Arc::clone(&events);
            let scope = MfResourceScope::new(FakeMft(ev_mft), move || {
                ev_sd.lock().unwrap().push("mf_shutdown");
            });
            assert!(scope.get().is_some());
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_imf_transform", "mf_shutdown"]
        );
    }

    fn pcm16_hdr(seq: u32, sample_rate: u32, channels: u8) -> AudioFrameHeader {
        AudioFrameHeader {
            seq,
            pts_us: u64::from(seq) * 20_000,
            sample_rate,
            channels,
            codec: vela_protocol::AudioCodec::Pcm16,
        }
    }

    fn constant_pcm16_frame(frames: usize, value: i16) -> Bytes {
        let mut buf = Vec::with_capacity(frames * 4);
        for _ in 0..frames {
            buf.extend_from_slice(&value.to_le_bytes());
            buf.extend_from_slice(&value.to_le_bytes());
        }
        Bytes::from(buf)
    }

    #[test]
    fn reachable_max_lead_frames_drops_whole_excess_packets_with_fade_without_truncation() {
        let buffer_frames = 2400u32; // 50ms @ 48kHz
        let max_lead = compute_max_lead_frames(48_000, buffer_frames);
        assert!(
            max_lead < buffer_frames,
            "max_lead_frames ({max_lead}) must be strictly below buffer_frames ({buffer_frames})"
        );
        assert_eq!(max_lead, 1440); // 30ms low-latency ceiling

        // Whole 960-frame (20ms) packet fits while padding < max_lead and avail >= 960.
        assert_eq!(
            decide_wasapi_write(480, buffer_frames, max_lead, 960),
            WasapiWriteDecision::WriteWholeFrame(960)
        );
        // Reaching max_lead drops the whole packet (reachable low-latency cap!).
        assert_eq!(
            decide_wasapi_write(max_lead, buffer_frames, max_lead, 960),
            WasapiWriteDecision::DropExcessWholeFrame
        );
        // If padding < max_lead yet remaining avail < 960 (e.g. smaller driver ring), drop whole
        // packet instead of truncating mid-waveform.
        assert_eq!(
            decide_wasapi_write(1600, buffer_frames, 1800, 960),
            WasapiWriteDecision::DropExcessWholeFrame
        );

        // Fade state smoothly ramps out on drop and fades in on the resumed packet.
        let mut fade = AudioFadeState::new();
        let mut frame1 = vec![0.8f32; 960 * 2];
        fade.prepare_write_frame(&mut frame1);
        assert!((frame1[0] - 0.8).abs() < 1e-6);

        let mut ramp_out = Vec::new();
        let fade_frames = fade.on_drop_or_discontinuity(200, &mut ramp_out);
        assert_eq!(fade_frames, AudioFadeState::FADE_FRAMES);
        assert!(ramp_out[0] < 0.8 && ramp_out[0] > 0.0);
        assert!(*ramp_out.last().unwrap() < ramp_out[0]);

        let mut frame2 = vec![0.8f32; 960 * 2];
        fade.prepare_write_frame(&mut frame2);
        assert!(
            frame2[0] < 0.1,
            "first sample after drop must fade in smoothly"
        );
        assert!((frame2[959 * 2] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn rusty_opus_decoder_decodes_rfc6716_stereo_and_plc_without_mf_mft() {
        let mut dec = WindowsAudioDecoder::new();
        // Standard RFC 6716 48kHz stereo 20ms CELT silence frame (3 bytes).
        let opus_silence = Bytes::from_static(&[0xFC, 0xFF, 0xFE]);
        let hdr = AudioFrameHeader {
            seq: 1,
            pts_us: 20_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        let mut out = Vec::new();
        assert!(dec.decode_to_stereo_f32(&hdr, &opus_silence, &mut out));
        assert_eq!(out.len(), 960 * 2);

        // Real Opus encoded 440Hz tone roundtrips cleanly through pure-Rust decoder + PLC.
        let mut enc =
            rusty_opus::OpusEncoder::new(48_000, 2, rusty_opus::Application::Audio).unwrap();
        let mut pcm_in = vec![0.0f32; 960 * 2];
        for i in 0..960 {
            let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.5;
            pcm_in[i * 2] = v;
            pcm_in[i * 2 + 1] = v;
        }
        let mut pkt = [0u8; 1500];
        let n = enc.encode(&pcm_in, 960, &mut pkt).unwrap();
        assert!(dec.decode_to_stereo_f32(&hdr, &pkt[..n], &mut out));
        assert_eq!(out.len(), 960 * 2);
        assert!(out.iter().any(|&s| s.abs() > 0.05));

        // PLC conceals a missing packet into a full 960-frame stereo buffer.
        assert!(dec.conceal_missing_to_stereo_f32(AudioCodec::Opus, 48_000, 2, None, &mut out));
        assert_eq!(out.len(), 960 * 2);
    }

    #[test]
    fn audio_jitter_ring_reorders_out_of_order_packets_and_triggers_plc_within_30ms() {
        let mut ring = AudioJitterRing::new();
        let t0 = Instant::now();
        let mk_hdr = |seq: u32| AudioFrameHeader {
            seq,
            pts_us: u64::from(seq) * 20_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };

        // In-order packet 1 plays immediately with 0ms added delay.
        ring.push(mk_hdr(1), Bytes::from_static(&[1]), t0);
        match ring.pop_ready(t0) {
            AudioJitterAction::PlayPacket(h, _) => assert_eq!(h.seq, 1),
            _ => panic!("expected immediate PlayPacket(1)"),
        }

        // Packet 3 arrives before packet 2 (out of order): ring waits up to reorder grace (12–30ms).
        let t1 = t0 + Duration::from_millis(20);
        ring.push(mk_hdr(3), Bytes::from_static(&[3]), t1);
        match ring.pop_ready(t1) {
            AudioJitterAction::Wait(d) => assert!(d <= Duration::from_millis(30)),
            _ => panic!("expected short Wait for out-of-order packet 2"),
        }

        // Packet 2 arrives 4ms later -> plays 2 then 3 in exact order!
        let t2 = t1 + Duration::from_millis(4);
        ring.push(mk_hdr(2), Bytes::from_static(&[2]), t2);
        match ring.pop_ready(t2) {
            AudioJitterAction::PlayPacket(h, _) => assert_eq!(h.seq, 2),
            _ => panic!("expected reordered PlayPacket(2)"),
        }
        match ring.pop_ready(t2) {
            AudioJitterAction::PlayPacket(h, _) => assert_eq!(h.seq, 3),
            _ => panic!("expected PlayPacket(3)"),
        }

        // Packet 4 truly lost, packet 5 arrives -> after reorder grace, emits ConcealMissing with
        // packet 5 payload for in-band FEC, then plays packet 5 cleanly!
        let t3 = t2 + Duration::from_millis(40);
        ring.push(mk_hdr(5), Bytes::from_static(&[5]), t3);
        assert!(matches!(ring.pop_ready(t3), AudioJitterAction::Wait(_)));
        let t4 = t3 + Duration::from_millis(32);
        match ring.pop_ready(t4) {
            AudioJitterAction::ConcealMissing { next_payload, .. } => {
                assert_eq!(next_payload, Some(Bytes::from_static(&[5])));
            }
            _ => panic!("expected ConcealMissing for lost packet 4"),
        }
        match ring.pop_ready(t4) {
            AudioJitterAction::PlayPacket(h, _) => assert_eq!(h.seq, 5),
            _ => panic!("expected PlayPacket(5) after concealing 4"),
        }
    }

    #[test]
    fn choose_wasapi_low_latency_period_picks_aligned_minimal_period() {
        // Realtek HDA / USB DAC @ 48kHz: default=480 (10ms), fundamental=128 (~2.67ms), min=128, max=480.
        assert_eq!(
            choose_wasapi_low_latency_period(48_000, 480, 128, 128, 480),
            Some(128)
        );
        // Driver with fundamental=64, min=64 (~1.33ms), default=480 -> snaps to 128 (~2.67ms >= 2.5ms floor).
        assert_eq!(
            choose_wasapi_low_latency_period(48_000, 480, 64, 64, 480),
            Some(128)
        );
        // Driver that only allows 480 (10ms) min == default -> returns 480 cleanly.
        assert_eq!(
            choose_wasapi_low_latency_period(48_000, 480, 480, 480, 480),
            Some(480)
        );
        assert_eq!(
            choose_wasapi_low_latency_period(48_000, 0, 128, 128, 480),
            None
        );
    }

    #[test]
    fn opus_decoder_cache_reconfigures_cleanly_on_rate_or_channel_change_and_reset() {
        let mut cache = OpusDecoderCache::<(u32, u8, usize)>::new();
        let mut created_configs = Vec::new();
        let mut out = Vec::new();

        // 48kHz mono initializes once and reuses.
        for _ in 0..2 {
            let ok = cache
                .decode_with::<&str, _, _>(
                    48_000,
                    1,
                    &[1, 2, 3],
                    &mut out,
                    |r, ch| {
                        created_configs.push((r, ch));
                        Ok((r, ch, created_configs.len()))
                    },
                    |dec, _, dst| {
                        dst.push(dec.1 as f32);
                        true
                    },
                )
                .unwrap();
            assert!(ok);
        }
        assert_eq!(created_configs, vec![(48_000, 1)]);

        // Switching to 48kHz stereo tears down mono decoder and creates stereo decoder.
        out.clear();
        let ok = cache
            .decode_with::<&str, _, _>(
                48_000,
                2,
                &[1, 2, 3],
                &mut out,
                |r, ch| {
                    created_configs.push((r, ch));
                    Ok((r, ch, created_configs.len()))
                },
                |dec, _, dst| {
                    dst.push(dec.1 as f32);
                    true
                },
            )
            .unwrap();
        assert!(ok);
        assert_eq!(out, vec![2.0]);
        assert_eq!(created_configs, vec![(48_000, 1), (48_000, 2)]);

        // Switching sample rate (48kHz -> 24kHz) also reconfigures cleanly.
        let _ = cache
            .decode_with::<&str, _, _>(
                24_000,
                2,
                &[1, 2, 3],
                &mut out,
                |r, ch| {
                    created_configs.push((r, ch));
                    Ok((r, ch, created_configs.len()))
                },
                |_, _, _| true,
            )
            .unwrap();
        assert_eq!(created_configs, vec![(48_000, 1), (48_000, 2), (24_000, 2)]);

        // Host switch reset drops decoder so next identical format rebuilds fresh state.
        cache.reset();
        let _ = cache
            .decode_with::<&str, _, _>(
                24_000,
                2,
                &[1, 2, 3],
                &mut out,
                |r, ch| {
                    created_configs.push((r, ch));
                    Ok((r, ch, created_configs.len()))
                },
                |_, _, _| true,
            )
            .unwrap();
        assert_eq!(created_configs.len(), 4);
    }

    #[test]
    fn wasapi_reopen_recovery_host_switch_flush_and_dead_thread_respawn() {
        use std::sync::atomic::AtomicUsize;

        struct SharedMockState {
            default_dev: Mutex<String>,
            invalidate_once: AtomicBool,
            opens: AtomicUsize,
            flushes: AtomicUsize,
            decoder_resets: AtomicUsize,
            written_chunks: Mutex<Vec<(String, usize, f32)>>,
        }

        struct MockEndpoint {
            dev_id: String,
            shared: Arc<SharedMockState>,
            padding: u32,
        }

        impl RenderEndpoint for MockEndpoint {
            fn device_id(&self) -> Option<&str> {
                Some(&self.dev_id)
            }
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn buffer_frames(&self) -> u32 {
                4800
            }
            fn current_padding(&mut self) -> Result<u32, String> {
                if self.shared.invalidate_once.swap(false, Ordering::SeqCst) {
                    return Err("AUDCLNT_E_DEVICE_INVALIDATED".into());
                }
                Ok(self.padding)
            }
            fn write_stereo_f32(&mut self, stereo_f32: &[f32]) -> Result<(), String> {
                let frames = stereo_f32.len() / 2;
                let tail = stereo_f32[(frames - 1) * 2];
                self.shared.written_chunks.lock().unwrap().push((
                    self.dev_id.clone(),
                    frames,
                    tail,
                ));
                Ok(())
            }
            fn flush_hardware(&mut self) -> Result<(), String> {
                self.shared.flushes.fetch_add(1, Ordering::SeqCst);
                self.padding = 0;
                Ok(())
            }
            fn stop_hardware(&mut self) {}
        }

        struct MockBackend {
            shared: Arc<SharedMockState>,
        }

        impl RenderBackend for MockBackend {
            type Endpoint = MockEndpoint;

            fn open_default_endpoint(&mut self) -> std::result::Result<Self::Endpoint, String> {
                self.shared.opens.fetch_add(1, Ordering::SeqCst);
                let dev_id = self.shared.default_dev.lock().unwrap().clone();
                Ok(MockEndpoint {
                    dev_id,
                    shared: Arc::clone(&self.shared),
                    padding: 0,
                })
            }

            fn current_default_device_id(&mut self) -> Option<String> {
                Some(self.shared.default_dev.lock().unwrap().clone())
            }

            fn decode_packet(
                &mut self,
                header: &AudioFrameHeader,
                payload: &[u8],
                out: &mut Vec<f32>,
            ) -> bool {
                pcm16_le_to_stereo_f32(payload, header.channels, out);
                !out.is_empty()
            }

            fn reset_decoder(&mut self) {
                self.shared.decoder_resets.fetch_add(1, Ordering::SeqCst);
            }
        }

        let shared = Arc::new(SharedMockState {
            default_dev: Mutex::new("dac-1".into()),
            invalidate_once: AtomicBool::new(false),
            opens: AtomicUsize::new(0),
            flushes: AtomicUsize::new(0),
            decoder_resets: AtomicUsize::new(0),
            written_chunks: Mutex::new(Vec::new()),
        });

        let queue = AudioPacketQueue::new();
        let stop = Arc::new(AtomicBool::new(false));
        let enabled = Arc::new(AtomicBool::new(true));
        let muted = Arc::new(AtomicBool::new(false));

        // 1. Verify reset_stream() purges Host A packets before Host B plays.
        assert!(queue.push(QueuedAudioFrame {
            header: pcm16_hdr(80, 48_000, 2),
            payload: constant_pcm16_frame(960, 16_384), // Host A ~ +0.5
        }));
        assert!(queue.push(QueuedAudioFrame {
            header: pcm16_hdr(81, 48_000, 2),
            payload: constant_pcm16_frame(960, 16_384),
        }));
        queue.request_reset();
        assert!(queue.push(QueuedAudioFrame {
            header: pcm16_hdr(1, 48_000, 2),
            payload: constant_pcm16_frame(960, -16_384), // Host B ~ -0.5
        }));

        let q_worker = queue.clone();
        let stop_w = Arc::clone(&stop);
        let en_w = Arc::clone(&enabled);
        let mu_w = Arc::clone(&muted);
        let sh_w = Arc::clone(&shared);
        let worker = std::thread::spawn(move || {
            let mut backend = MockBackend { shared: sh_w };
            run_render_loop_with_backend(
                &q_worker,
                &stop_w,
                &en_w,
                &mu_w,
                &mut backend,
                RenderLoopTimings {
                    endpoint_poll_interval: Duration::from_millis(20),
                    reopen_delay: Duration::from_millis(10),
                    recv_poll_timeout: Duration::from_millis(10),
                },
            );
        });

        let wait_chunks = |min_len: usize| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if shared.written_chunks.lock().unwrap().len() >= min_len {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        };

        assert!(wait_chunks(1), "Host B frame 0 should render immediately");
        {
            let chunks = shared.written_chunks.lock().unwrap();
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].0, "dac-1");
            assert_eq!(chunks[0].1, 960);
            assert!(
                chunks[0].2 < -0.4,
                "Host A (+0.5) must be purged; expected Host B (-0.5), got {}",
                chunks[0].2
            );
        }
        assert!(shared.flushes.load(Ordering::SeqCst) >= 1);
        assert!(shared.decoder_resets.load(Ordering::SeqCst) >= 1);

        // 2. Simulate AUDCLNT_E_DEVICE_INVALIDATED -> automatic reopen on same device.
        shared.invalidate_once.store(true, Ordering::SeqCst);
        let opens_before_inv = shared.opens.load(Ordering::SeqCst);
        let _ = queue.push(QueuedAudioFrame {
            header: pcm16_hdr(2, 48_000, 2),
            payload: constant_pcm16_frame(960, 8_192),
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && shared.opens.load(Ordering::SeqCst) <= opens_before_inv {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            shared.opens.load(Ordering::SeqCst) > opens_before_inv,
            "invalidation must reopen WASAPI endpoint"
        );

        // 3. Simulate Windows default output switch to Bluetooth headphones -> polls & switches!
        let opens_before_bt = shared.opens.load(Ordering::SeqCst);
        *shared.default_dev.lock().unwrap() = "bt-headphones".into();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && shared.opens.load(Ordering::SeqCst) <= opens_before_bt {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(shared.opens.load(Ordering::SeqCst) > opens_before_bt);
        let _ = queue.push(QueuedAudioFrame {
            header: pcm16_hdr(3, 48_000, 2),
            payload: constant_pcm16_frame(960, 12_000),
        });
        assert!(
            wait_chunks(2),
            "audio must recover on new Bluetooth endpoint"
        );
        assert_eq!(
            shared.written_chunks.lock().unwrap().last().unwrap().0,
            "bt-headphones"
        );

        stop.store(true, Ordering::SeqCst);
        queue.close();
        let _ = worker.join();

        // 4. Verify ViewerAudioPlayer::start() respawns cleanly when its JoinHandle has finished.
        let player = ViewerAudioPlayer::new();
        let dead_handle = std::thread::spawn(|| {});
        let deadline = Instant::now() + Duration::from_secs(2);
        while !dead_handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        *player.thread.lock().unwrap() = Some(dead_handle);
        player.start();
        {
            let guard = player.thread.lock().unwrap();
            let h = guard.as_ref().expect("start() must respawn dead handle");
            assert!(!h.is_finished(), "respawned audio thread must be alive");
        }
        player.reset_stream();
        player.stop();
    }
}
