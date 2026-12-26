//! WASAPI Loopback audio capture (`AUDCLNT_STREAMFLAGS_LOOPBACK`) streaming 48kHz stereo
//! pure-Rust RFC 6716 Opus (`RestrictedLowDelay`, `128 kbps`) across ALL transport paths
//! (LAN, USB, and WAN) with zero external C build dependencies:
//! - **`ext_v3` + datagram-capable peers (`peer_ext_version >= 3 && can_send_audio_datagram()`)**:
//!   `10ms` (`480` frames @ 48 kHz) straight out of the 10ms WASAPI engine quantum over redundant
//!   `0x19` audio datagrams (zero extra accumulation delay).
//! - **Legacy `v0.8.6` (`ext < 3`) or non-datagram peers**: `20ms` (`960` frames @ 48 kHz) Opus
//!   over reliable `0x03` unidirectional QUIC streams.

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use rusty_opus::{Application, Bandwidth, OpusEncoder};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tokio::sync::Notify;
use vela_protocol::{AudioCodec, AudioFrameHeader, PROTOCOL_EXTENSION_VERSION_V3};
use vela_transport::TransportPathKind;

/// Standard Vela audio streaming parameters (48 kHz, stereo).
pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u8 = 2;
/// Legacy 20ms frame size (`960` samples/channel @ 48 kHz).
pub const PACKET_FRAMES: usize = 960;
pub const PACKET_BYTES: usize = PACKET_FRAMES * (TARGET_CHANNELS as usize) * 2;
/// Ultra-low-latency 10ms frame size (`480` samples/channel @ 48 kHz), matching the native 10ms
/// Windows WASAPI audio engine quantum with zero extra accumulation buffering.
pub const PACKET_FRAMES_10MS: usize = 480;
pub const PACKET_BYTES_10MS: usize = PACKET_FRAMES_10MS * (TARGET_CHANNELS as usize) * 2;
/// Unified Opus target bitrate across ALL paths (`128 kbps` fullband stereo).
pub const OPUS_TARGET_BITRATE_BPS: u32 = 128_000;
/// Opus application profile: `RestrictedLowDelay` forces pure-CELT coding (minimum algorithmic
/// lookahead ~2.5ms at 48 kHz, zero SILK/Hybrid mode-switch delay).
pub const OPUS_APPLICATION_MODE: Application = Application::RestrictedLowDelay;
/// Active wire audio bitrate estimate in kbps when streaming Opus (`128 kbps`).
pub const OPUS_ACTIVE_BITRATE_KBPS: u32 = 128;
/// Active wire audio bitrate estimate in kbps when streaming uncompressed 48kHz stereo PCM16
/// (`1,536 kbps` raw payload + QUIC uni-stream framing overhead ≈ `1,650 kbps`; fallback only).
pub const PCM16_ACTIVE_BITRATE_KBPS: u32 = 1_650;
/// Bounded outgoing audio queue depth (`3` packets = `30ms` @ 10ms or `60ms` @ 20ms) using
/// drop-oldest semantics so stale audio never builds up behind transient network stalls.
pub const AUDIO_RING_CAPACITY: usize = 3;
/// Requested WASAPI loopback ring buffer duration in 100ns REFTIME units (`200_000` = 20ms,
/// matching Vela's 20ms audio packet cadence instead of a 100ms ring).
pub const WASAPI_LOOPBACK_BUFFER_DURATION_100NS: i64 = 200_000;
/// Bounded `WaitForSingleObject` timeout (ms) in event-driven WASAPI loopback mode so silent
/// streams (where WASAPI does not signal the event) still check stop flags & endpoint switches
/// promptly.
pub const WASAPI_EVENT_WAIT_TIMEOUT_MS: u32 = 20;
/// Fallback polling sleep interval (ms) when a virtual/legacy WASAPI driver rejects
/// `AUDCLNT_STREAMFLAGS_EVENTCALLBACK` on loopback streams.
pub const WASAPI_POLL_FALLBACK_SLEEP_MS: u64 = 2;

/// Active WASAPI loopback wakeup strategy selected during `IAudioClient` initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasapiLoopbackWaitStrategy {
    /// Low-latency event-driven path (`AUDCLNT_STREAMFLAGS_LOOPBACK |
    /// AUDCLNT_STREAMFLAGS_EVENTCALLBACK`), waking immediately on every audio engine quantum
    /// (~10ms) with a bounded `timeout_ms` wait for silent-stream shutdown and endpoint switches.
    EventDriven { timeout_ms: u32 },
    /// Automatic compatibility fallback (`AUDCLNT_STREAMFLAGS_LOOPBACK` with 20ms buffer and short
    /// bounded sleep) for virtual/legacy audio drivers that reject `EVENTCALLBACK` on loopback.
    PolledFallback { sleep_ms: u64 },
}

/// Selects the WASAPI loopback wakeup strategy from whether event-driven `Initialize` +
/// `SetEventHandle` succeeded.
pub fn select_wasapi_loopback_wait_strategy(
    event_driven_ready: bool,
) -> WasapiLoopbackWaitStrategy {
    if event_driven_ready {
        WasapiLoopbackWaitStrategy::EventDriven {
            timeout_ms: WASAPI_EVENT_WAIT_TIMEOUT_MS,
        }
    } else {
        WasapiLoopbackWaitStrategy::PolledFallback {
            sleep_ms: WASAPI_POLL_FALLBACK_SLEEP_MS,
        }
    }
}

/// Audio framing cadence negotiated from peer extension version and QUIC datagram readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFrameCadence {
    /// `10ms` (`480` frames @ 48 kHz) over redundant `0x19` audio datagrams (`ext_v3` peers).
    Ms10,
    /// `20ms` (`960` frames @ 48 kHz) over reliable `0x03` uni-streams (legacy `ext < 3` peers).
    Ms20,
}

impl AudioFrameCadence {
    pub const fn is_10ms(self) -> bool {
        matches!(self, Self::Ms10)
    }

    pub const fn frames_48khz(self) -> usize {
        match self {
            Self::Ms10 => PACKET_FRAMES_10MS,
            Self::Ms20 => PACKET_FRAMES,
        }
    }
}

/// Selects `10ms` Opus framing (`480` frames @ 48 kHz) when the peer negotiated `ext_v3`
/// (`peer_ext_version >= 3`) AND the QUIC connection supports `0x19` redundant audio datagrams;
/// falls back cleanly to `20ms` (`960` frames) over `0x03` for legacy `v0.8.6` (`ext < 3`) peers.
pub const fn select_audio_opus_cadence(
    peer_ext_version: u16,
    can_send_audio_datagram: bool,
) -> AudioFrameCadence {
    if peer_ext_version >= PROTOCOL_EXTENSION_VERSION_V3 && can_send_audio_datagram {
        AudioFrameCadence::Ms10
    } else {
        AudioFrameCadence::Ms20
    }
}

/// One queued outgoing audio packet in the bounded drop-oldest audio ring.
#[derive(Clone, Debug)]
pub struct AudioQueuedPacket {
    pub header: AudioFrameHeader,
    pub payload: Bytes,
    pub frame_10ms: bool,
}

struct AudioRingState {
    queue: VecDeque<AudioQueuedPacket>,
    closed: bool,
    dropped_oldest: u64,
}

struct AudioRingInner {
    capacity: usize,
    state: Mutex<AudioRingState>,
    notify: Notify,
}

/// Non-blocking producer half of the depth-3 drop-oldest audio ring (safe for the WASAPI OS thread).
#[derive(Clone)]
pub struct AudioRingSender {
    inner: Arc<AudioRingInner>,
}

/// Async consumer half of the depth-3 drop-oldest audio ring.
pub struct AudioRingReceiver {
    inner: Arc<AudioRingInner>,
}

/// Creates a bounded drop-oldest audio ring channel with capacity `capacity.max(1)` (default `3`).
pub fn audio_ring_channel(capacity: usize) -> (AudioRingSender, AudioRingReceiver) {
    let inner = Arc::new(AudioRingInner {
        capacity: capacity.max(1),
        state: Mutex::new(AudioRingState {
            queue: VecDeque::with_capacity(capacity.max(1)),
            closed: false,
            dropped_oldest: 0,
        }),
        notify: Notify::new(),
    });
    (
        AudioRingSender {
            inner: Arc::clone(&inner),
        },
        AudioRingReceiver { inner },
    )
}

impl AudioRingSender {
    /// Pushes one audio packet into the ring without blocking; if full, drops the oldest stale
    /// packet first so live audio stays fresh. Returns `false` if the receiver has closed.
    pub fn push(&self, header: AudioFrameHeader, payload: Bytes, frame_10ms: bool) -> bool {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed {
            return false;
        }
        while st.queue.len() >= self.inner.capacity {
            st.queue.pop_front();
            st.dropped_oldest = st.dropped_oldest.saturating_add(1);
        }
        st.queue.push_back(AudioQueuedPacket {
            header,
            payload,
            frame_10ms,
        });
        drop(st);
        self.inner.notify.notify_one();
        true
    }

    /// Marks the ring closed and wakes any waiting receiver.
    pub fn close(&self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        drop(st);
        self.inner.notify.notify_waiters();
    }

    /// Returns the total number of stale packets evicted due to ring overflow.
    pub fn dropped_oldest(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_oldest
    }
}

impl AudioRingReceiver {
    /// Receives the next queued audio packet, or `None` once closed and drained.
    pub async fn recv(&mut self) -> Option<AudioQueuedPacket> {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pkt) = st.queue.pop_front() {
                    return Some(pkt);
                }
                if st.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    /// Returns the total number of stale packets evicted due to ring overflow.
    pub fn dropped_oldest(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_oldest
    }
}

impl Drop for AudioRingReceiver {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        drop(st);
        self.inner.notify.notify_waiters();
    }
}

/// Returns `true` for all transport paths (LAN, USB, and WAN are unified on `RestrictedLowDelay`
/// `128 kbps` Opus to eliminate 3840 B LAN PCM16 serialization spikes).
pub fn should_prefer_opus(_is_lan: bool, _is_usb: bool) -> bool {
    true
}

/// Returns `true` when `path_kind` is a confirmed local high-bandwidth link (LAN or USB bridge).
pub fn is_lan_or_usb_path(path_kind: TransportPathKind) -> bool {
    matches!(
        path_kind,
        TransportPathKind::LanDirect | TransportPathKind::UsbBridge
    )
}

/// Returns `true` for all transport paths (unified `128 kbps` `RestrictedLowDelay` Opus).
pub fn prefer_opus_for_path(_path_kind: TransportPathKind) -> bool {
    true
}

/// Pure-Rust RFC 6716 Opus encoder for 48 kHz stereo 20ms (`960` samples/channel) frames.
///
/// Pre-allocates reusable float/output scratch buffers so steady-state encoding performs zero
/// per-frame heap allocations, and enables RFC 6716 DTX so sustained silence collapses into
/// 1-byte TOC-only packets.
pub struct OpusFrameEncoder {
    encoder: OpusEncoder,
    bitrate_bps: u32,
    f32_scratch: Vec<f32>,
    out_scratch: Vec<u8>,
}

impl OpusFrameEncoder {
    /// Creates a new 48 kHz stereo RFC 6716 Opus encoder configured for low-latency WAN streaming.
    pub fn new(bitrate_bps: u32) -> Result<Self> {
        let clamped_bps = bitrate_bps.clamp(24_000, 128_000);
        let mut encoder = OpusEncoder::new(
            TARGET_SAMPLE_RATE as i32,
            usize::from(TARGET_CHANNELS),
            OPUS_APPLICATION_MODE,
        )
        .map_err(|e| anyhow!("rusty-opus encoder init failed: {e}"))?;
        encoder.bitrate_bps = clamped_bps as i32;
        encoder.complexity = 5;
        encoder.use_cbr = false;
        encoder.use_dtx = true;
        encoder.lsb_depth = 16;
        encoder.max_bandwidth = Bandwidth::Fullband;
        // Constrained-VBR per-packet byte ceiling (~1.25x target bitrate; 400 B at 128 kbps 20ms)
        // so transient onsets never burst above a single QUIC packet while preserving full VBR
        // quality and 1-byte RFC 6716 DTX silence frames.
        let max_packet_bytes = ((clamped_bps as usize / 400) * 5 / 4).clamp(160, 480);
        Ok(Self {
            encoder,
            bitrate_bps: clamped_bps,
            f32_scratch: vec![0.0f32; PACKET_FRAMES * usize::from(TARGET_CHANNELS)],
            out_scratch: vec![0u8; max_packet_bytes],
        })
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Encodes exactly one 10ms interleaved 48 kHz stereo `i16` frame (`960` samples = `480`
    /// stereo frames) into an RFC 6716 pure-CELT Opus packet.
    pub fn encode_i16_10ms(&mut self, samples: &[i16]) -> Result<Bytes> {
        let expected = PACKET_FRAMES_10MS * usize::from(TARGET_CHANNELS);
        if samples.len() != expected {
            anyhow::bail!(
                "OpusFrameEncoder::encode_i16_10ms requires {expected} interleaved stereo samples, got {}",
                samples.len()
            );
        }
        const INV_I16: f32 = 1.0 / 32_768.0;
        for (dst, &src) in self.f32_scratch[..expected].iter_mut().zip(samples.iter()) {
            *dst = f32::from(src) * INV_I16;
        }
        let written = self
            .encoder
            .encode(
                &self.f32_scratch[..expected],
                PACKET_FRAMES_10MS,
                &mut self.out_scratch,
            )
            .map_err(|e| anyhow!("rusty-opus 10ms encode failed: {e}"))?;
        if written == 0 {
            anyhow::bail!("rusty-opus produced empty 10ms Opus packet");
        }
        Ok(Bytes::copy_from_slice(&self.out_scratch[..written]))
    }

    /// Encodes exactly one 20ms interleaved 48 kHz stereo `i16` frame (`1920` samples) into an
    /// RFC 6716 Opus packet.
    pub fn encode_i16_20ms(&mut self, samples: &[i16]) -> Result<Bytes> {
        let expected = PACKET_FRAMES * usize::from(TARGET_CHANNELS);
        if samples.len() != expected {
            anyhow::bail!(
                "OpusFrameEncoder::encode_i16_20ms requires {expected} interleaved stereo samples, got {}",
                samples.len()
            );
        }
        const INV_I16: f32 = 1.0 / 32_768.0;
        for (dst, &src) in self.f32_scratch.iter_mut().zip(samples.iter()) {
            *dst = f32::from(src) * INV_I16;
        }
        let written = self
            .encoder
            .encode(&self.f32_scratch, PACKET_FRAMES, &mut self.out_scratch)
            .map_err(|e| anyhow!("rusty-opus encode failed: {e}"))?;
        if written == 0 {
            anyhow::bail!("rusty-opus produced empty Opus packet");
        }
        Ok(Bytes::copy_from_slice(&self.out_scratch[..written]))
    }

    /// Encodes a 10ms (`480` frames) or 20ms (`960` frames) little-endian stereo PCM16 packet
    /// (`sample_rate` Hz, 2 channels) into an RFC 6716 48 kHz stereo Opus packet.
    pub fn encode_pcm16_le_frame(
        &mut self,
        pcm16_le: &[u8],
        sample_rate: u32,
        frame_10ms: bool,
    ) -> Result<Bytes> {
        let dst_frames = if frame_10ms {
            PACKET_FRAMES_10MS
        } else {
            PACKET_FRAMES
        };
        let expected_bytes = dst_frames * usize::from(TARGET_CHANNELS) * 2;
        let scratch_len = dst_frames * usize::from(TARGET_CHANNELS);
        const INV_I16: f32 = 1.0 / 32_768.0;
        if sample_rate == TARGET_SAMPLE_RATE && pcm16_le.len() == expected_bytes {
            for (dst, &chunk) in self.f32_scratch[..scratch_len]
                .iter_mut()
                .zip(pcm16_le.as_chunks::<2>().0)
            {
                let s = i16::from_le_bytes(chunk);
                *dst = f32::from(s) * INV_I16;
            }
        } else {
            let src_frames = pcm16_le.len() / 4;
            if src_frames < 2 || !pcm16_le.len().is_multiple_of(4) {
                anyhow::bail!(
                    "OpusFrameEncoder::encode_pcm16_le_frame received invalid stereo PCM16 byte len {} at {}Hz (10ms={frame_10ms})",
                    pcm16_le.len(),
                    sample_rate
                );
            }
            let read_sample = |frame_idx: usize, ch: usize| -> f32 {
                let byte_off = frame_idx * 4 + ch * 2;
                let s = i16::from_le_bytes([pcm16_le[byte_off], pcm16_le[byte_off + 1]]);
                f32::from(s) * INV_I16
            };
            let max_src = src_frames - 1;
            let scale = (src_frames as f64) / (dst_frames as f64);
            for dst_frame in 0..dst_frames {
                let pos = (dst_frame as f64) * scale;
                let idx0 = (pos.floor() as usize).min(max_src);
                let idx1 = (idx0 + 1).min(max_src);
                let frac = (pos - (idx0 as f64)) as f32;
                let l = read_sample(idx0, 0) * (1.0 - frac) + read_sample(idx1, 0) * frac;
                let r = read_sample(idx0, 1) * (1.0 - frac) + read_sample(idx1, 1) * frac;
                self.f32_scratch[dst_frame * 2] = l;
                self.f32_scratch[dst_frame * 2 + 1] = r;
            }
        }

        let written = self
            .encoder
            .encode(
                &self.f32_scratch[..scratch_len],
                dst_frames,
                &mut self.out_scratch,
            )
            .map_err(|e| anyhow!("rusty-opus encode failed: {e}"))?;
        if written == 0 {
            anyhow::bail!("rusty-opus produced empty Opus packet");
        }
        Ok(Bytes::copy_from_slice(&self.out_scratch[..written]))
    }

    /// Encodes a 20ms little-endian stereo PCM16 packet (`sample_rate` Hz, 2 channels) into an
    /// RFC 6716 48 kHz stereo Opus packet.
    pub fn encode_pcm16_le_20ms(&mut self, pcm16_le: &[u8], sample_rate: u32) -> Result<Bytes> {
        self.encode_pcm16_le_frame(pcm16_le, sample_rate, false)
    }
}

/// Stateful per-session audio transcoder that converts incoming 10ms or 20ms `AudioCodec::Pcm16`
/// frames into RFC 6716 `AudioCodec::Opus` (`RestrictedLowDelay`, `128 kbps`) across all paths,
/// falling back cleanly to `AudioCodec::Pcm16` only if Opus encoder init/encode fails.
pub struct WanAudioTranscoder {
    encoder: Option<OpusFrameEncoder>,
    init_failed: bool,
    bitrate_bps: u32,
}

impl Default for WanAudioTranscoder {
    fn default() -> Self {
        Self::new(OPUS_TARGET_BITRATE_BPS)
    }
}

impl WanAudioTranscoder {
    pub fn new(bitrate_bps: u32) -> Self {
        Self {
            encoder: None,
            init_failed: false,
            bitrate_bps,
        }
    }

    /// Processes one outgoing 20ms `(AudioFrameHeader, Bytes)` packet according to `prefer_opus`.
    pub fn process_packet(
        &mut self,
        header: AudioFrameHeader,
        payload: Bytes,
        prefer_opus: bool,
    ) -> (AudioFrameHeader, Bytes) {
        self.process_packet_with_cadence(header, payload, prefer_opus, false)
    }

    /// Processes one outgoing 10ms or 20ms `(AudioFrameHeader, Bytes)` packet according to
    /// `prefer_opus` and `frame_10ms`.
    pub fn process_packet_with_cadence(
        &mut self,
        mut header: AudioFrameHeader,
        payload: Bytes,
        prefer_opus: bool,
        frame_10ms: bool,
    ) -> (AudioFrameHeader, Bytes) {
        if !prefer_opus || header.codec != AudioCodec::Pcm16 || header.channels != TARGET_CHANNELS {
            return (header, payload);
        }
        if self.init_failed {
            return (header, payload);
        }
        if self.encoder.is_none() {
            match OpusFrameEncoder::new(self.bitrate_bps).context("initialize Windows Opus encoder")
            {
                Ok(enc) => {
                    tracing::info!(
                        "[vela-win-audio] Initialized pure-Rust RFC 6716 Opus encoder (48kHz stereo, {}kbps, RestrictedLowDelay, DTX=on)",
                        enc.bitrate_bps() / 1000
                    );
                    self.encoder = Some(enc);
                }
                Err(err) => {
                    tracing::warn!(
                        "[vela-win-audio] Opus encoder init failed ({err:#}); falling back to PCM16"
                    );
                    self.init_failed = true;
                    return (header, payload);
                }
            }
        }
        if let Some(enc) = self.encoder.as_mut() {
            match enc.encode_pcm16_le_frame(&payload, header.sample_rate, frame_10ms) {
                Ok(opus_bytes) => {
                    header.codec = AudioCodec::Opus;
                    header.sample_rate = TARGET_SAMPLE_RATE;
                    return (header, opus_bytes);
                }
                Err(err) => {
                    tracing::warn!(
                        "[vela-win-audio] Opus frame encode failed ({err:#}); falling back to PCM16 for frame seq={}",
                        header.seq
                    );
                }
            }
        }
        (header, payload)
    }
}

/// Converts interleaved IEEE f32 stereo/mono samples to clamped 48kHz stereo little-endian PCM16.
pub fn f32_to_stereo_pcm16_le(samples: &[f32], src_channels: usize, out: &mut Vec<u8>) {
    if src_channels == 0 || samples.is_empty() {
        return;
    }
    let frames = samples.len() / src_channels;
    out.reserve(frames * 4);
    for frame in 0..frames {
        let base = frame * src_channels;
        let left = samples[base];
        let right = if src_channels >= 2 {
            samples[base + 1]
        } else {
            left
        };
        let l16 = (left.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let r16 = (right.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&l16.to_le_bytes());
        out.extend_from_slice(&r16.to_le_bytes());
    }
}

/// Converts interleaved PCM16 stereo/mono frames into little-endian stereo PCM16 bytes.
pub fn i16_to_stereo_pcm16_le(samples: &[i16], src_channels: usize, out: &mut Vec<u8>) {
    if src_channels == 0 || samples.is_empty() {
        return;
    }
    let frames = samples.len() / src_channels;
    out.reserve(frames * 4);
    for frame in 0..frames {
        let base = frame * src_channels;
        let left = samples[base];
        let right = if src_channels >= 2 {
            samples[base + 1]
        } else {
            left
        };
        out.extend_from_slice(&left.to_le_bytes());
        out.extend_from_slice(&right.to_le_bytes());
    }
}

/// Converts interleaved 32-bit signed integer PCM (including 24-in-32 left-justified DAC streams)
/// stereo/mono frames into little-endian stereo PCM16 bytes (`sample >> 16`).
pub fn i32_to_stereo_pcm16_le(samples: &[i32], src_channels: usize, out: &mut Vec<u8>) {
    if src_channels == 0 || samples.is_empty() {
        return;
    }
    let frames = samples.len() / src_channels;
    out.reserve(frames * 4);
    for frame in 0..frames {
        let base = frame * src_channels;
        let left = (samples[base] >> 16) as i16;
        let right = if src_channels >= 2 {
            (samples[base + 1] >> 16) as i16
        } else {
            left
        };
        out.extend_from_slice(&left.to_le_bytes());
        out.extend_from_slice(&right.to_le_bytes());
    }
}

/// Resolved WASAPI mix-format sample layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasapiSampleFormat {
    Float32,
    Pcm16,
    Pcm32,
    Unsupported,
}

/// Classifies a WASAPI mix format using `wFormatTag`, `wBitsPerSample`, and (for
/// `WAVE_FORMAT_EXTENSIBLE = 0xFFFE`) the first 4 bytes (`Data1`) of `SubFormat` GUID
/// (`1 = KSDATAFORMAT_SUBTYPE_PCM`, `3 = KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`).
pub fn classify_wasapi_sample_format(
    format_tag: u16,
    bits_per_sample: u16,
    extensible_subformat_tag: Option<u32>,
) -> WasapiSampleFormat {
    const WAVE_FORMAT_PCM_TAG: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

    match format_tag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits_per_sample == 32 => WasapiSampleFormat::Float32,
        WAVE_FORMAT_PCM_TAG if bits_per_sample == 16 => WasapiSampleFormat::Pcm16,
        WAVE_FORMAT_PCM_TAG if bits_per_sample == 32 => WasapiSampleFormat::Pcm32,
        WAVE_FORMAT_EXTENSIBLE_TAG => match (extensible_subformat_tag, bits_per_sample) {
            (Some(3), 32) => WasapiSampleFormat::Float32,
            (Some(1), 16) => WasapiSampleFormat::Pcm16,
            (Some(1), 32) => WasapiSampleFormat::Pcm32,
            _ => WasapiSampleFormat::Unsupported,
        },
        _ => WasapiSampleFormat::Unsupported,
    }
}

/// Accumulates PCM16 bytes and slices exact 10ms or 20ms `AudioFrameHeader` + `Bytes` packets
/// with monotonic sample-clock PTS so bursts never emit duplicate timestamps.
/// Optionally encodes emitted packets into RFC 6716 Opus when `prefer_opus` is enabled.
pub struct AudioPacketizer {
    buf: Vec<u8>,
    seq: u32,
    sample_rate: u32,
    frame_10ms: bool,
    packet_bytes: usize,
    packet_duration_us: u64,
    next_pts_us: Option<u64>,
    prefer_opus: bool,
    transcoder: WanAudioTranscoder,
}

impl Default for AudioPacketizer {
    fn default() -> Self {
        Self::with_sample_rate(TARGET_SAMPLE_RATE)
    }
}

impl AudioPacketizer {
    pub fn with_sample_rate(sample_rate: u32) -> Self {
        Self::with_codec(sample_rate, false)
    }

    pub fn with_codec(sample_rate: u32, prefer_opus: bool) -> Self {
        Self::with_codec_and_cadence(sample_rate, prefer_opus, false)
    }

    pub fn with_codec_and_cadence(sample_rate: u32, prefer_opus: bool, frame_10ms: bool) -> Self {
        let mut p = Self {
            buf: Vec::new(),
            seq: 0,
            sample_rate: TARGET_SAMPLE_RATE,
            frame_10ms,
            packet_bytes: if frame_10ms {
                PACKET_BYTES_10MS
            } else {
                PACKET_BYTES
            },
            packet_duration_us: if frame_10ms { 10_000 } else { 20_000 },
            next_pts_us: None,
            prefer_opus,
            transcoder: WanAudioTranscoder::default(),
        };
        p.reconfigure_sample_rate(sample_rate);
        p
    }

    pub fn set_prefer_opus(&mut self, prefer_opus: bool) {
        self.prefer_opus = prefer_opus;
    }

    pub fn is_frame_10ms(&self) -> bool {
        self.frame_10ms
    }

    /// Switches packet cadence between `10ms` and `20ms` cleanly without resetting `seq`.
    pub fn set_frame_10ms(&mut self, frame_10ms: bool) {
        if self.frame_10ms == frame_10ms {
            return;
        }
        self.frame_10ms = frame_10ms;
        let sr = self.sample_rate;
        let frames = if frame_10ms {
            (sr as usize / 100).max(80)
        } else {
            (sr as usize / 50).max(160)
        };
        let packet_duration_us = ((frames as u64) * 1_000_000) / (sr as u64);
        self.packet_bytes = frames * (TARGET_CHANNELS as usize) * 2;
        self.packet_duration_us = packet_duration_us.max(1_000);
    }

    /// Reconfigures the packetizer for a newly opened/reopened WASAPI endpoint while preserving
    /// strictly monotonic `seq` across default-output switches (preventing receiver jitter-buffer
    /// stale-packet drops), discarding leftover partial PCM from the old endpoint, and resyncing
    /// sample-clock PTS cleanly to the new stream.
    pub fn reconfigure_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        // 10ms = (sr / 100) frames, 20ms = (sr / 50) frames * 2 channels * 2 bytes.
        let frames = if self.frame_10ms {
            (sr as usize / 100).max(80)
        } else {
            (sr as usize / 50).max(160)
        };
        let packet_duration_us = ((frames as u64) * 1_000_000) / (sr as u64);
        self.buf.clear();
        self.sample_rate = sr;
        self.packet_bytes = frames * (TARGET_CHANNELS as usize) * 2;
        self.packet_duration_us = packet_duration_us.max(1_000);
        self.next_pts_us = None;
    }

    /// Returns the most recently emitted packet sequence number (`0` before the first packet).
    pub fn current_seq(&self) -> u32 {
        self.seq
    }

    pub fn push_and_drain(&mut self, pcm_le: &[u8], pts_us: u64) -> Vec<(AudioFrameHeader, Bytes)> {
        self.buf.extend_from_slice(pcm_le);
        let mut packets = Vec::new();
        while self.buf.len() >= self.packet_bytes {
            let chunk: Vec<u8> = self.buf.drain(..self.packet_bytes).collect();
            self.seq = self.seq.wrapping_add(1);
            let pkt_pts = match self.next_pts_us {
                Some(expected) if pts_us.abs_diff(expected) <= 40_000 => expected,
                _ => pts_us,
            };
            self.next_pts_us = Some(pkt_pts.saturating_add(self.packet_duration_us));
            let header = AudioFrameHeader {
                seq: self.seq,
                pts_us: pkt_pts,
                sample_rate: self.sample_rate,
                channels: TARGET_CHANNELS,
                codec: AudioCodec::Pcm16,
            };
            let (out_hdr, out_bytes) = self.transcoder.process_packet_with_cadence(
                header,
                Bytes::from(chunk),
                self.prefer_opus,
                self.frame_10ms,
            );
            packets.push((out_hdr, out_bytes));
        }
        packets
    }
}

/// Handle controlling a background WASAPI loopback capture worker.
/// Joins its background OS thread cleanly on [`Self::stop`] and [`Drop`].
pub struct WasapiLoopbackController {
    running: Arc<AtomicBool>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Default for WasapiLoopbackController {
    fn default() -> Self {
        Self::new()
    }
}

impl WasapiLoopbackController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            join_handle: Mutex::new(None),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Starts WASAPI loopback capture on a background OS thread, invoking `on_packet` for each 20ms PCM16 packet.
    pub fn start<F>(&self, on_packet: F)
    where
        F: Fn(AudioFrameHeader, Bytes) + Send + 'static,
    {
        self.start_with_opus_preference(false, on_packet);
    }

    /// Starts WASAPI loopback capture on a background OS thread, encoding packets as RFC 6716
    /// Opus when `prefer_opus` is `true` and dynamically switching between `10ms` (`480` frames)
    /// and `20ms` (`960` frames) framing according to `frame_10ms`.
    pub fn start_with_cadence<F>(
        &self,
        prefer_opus: bool,
        frame_10ms: Arc<AtomicBool>,
        on_packet: F,
    ) where
        F: Fn(AudioFrameHeader, Bytes, bool) + Send + 'static,
    {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        // Reap any previously exited worker handle before spawning a new thread.
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(prev) = slot.take()
        {
            let _ = prev.join();
        }
        let flag = Arc::clone(&self.running);
        #[cfg(windows)]
        {
            let handle = std::thread::Builder::new()
                .name("vela-win-wasapi".to_string())
                .spawn(move || {
                    if let Err(err) =
                        windows_impl::run_wasapi_loopback(&flag, prefer_opus, frame_10ms, on_packet)
                    {
                        tracing::warn!("WASAPI loopback capture stopped: {err}");
                    }
                    flag.store(false, Ordering::SeqCst);
                })
                .ok();
            if let Ok(mut slot) = self.join_handle.lock() {
                *slot = handle;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (flag, prefer_opus, frame_10ms, on_packet);
        }
    }

    /// Starts WASAPI loopback capture on a background OS thread, encoding 20ms packets as RFC 6716
    /// Opus when `prefer_opus` is `true` (falling back cleanly to PCM16 if encoder init fails).
    pub fn start_with_opus_preference<F>(&self, prefer_opus: bool, on_packet: F)
    where
        F: Fn(AudioFrameHeader, Bytes) + Send + 'static,
    {
        self.start_with_cadence(
            prefer_opus,
            Arc::new(AtomicBool::new(false)),
            move |hdr, payload, _is_10ms| on_packet(hdr, payload),
        );
    }

    /// Signals the background WASAPI loopback worker to stop and joins its OS thread cleanly.
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for WasapiLoopbackController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        AudioPacketizer, WASAPI_LOOPBACK_BUFFER_DURATION_100NS, WasapiLoopbackWaitStrategy,
        WasapiSampleFormat, classify_wasapi_sample_format, f32_to_stereo_pcm16_le,
        i16_to_stereo_pcm16_le, i32_to_stereo_pcm16_le, select_wasapi_loopback_wait_strategy,
    };
    use anyhow::{Context, Result};
    use bytes::Bytes;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use vela_protocol::AudioFrameHeader;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole,
        eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::{GUID, PCWSTR};

    const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
    const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    struct CoGuard(bool);
    impl Drop for CoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct EventHandleGuard(HANDLE);
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct MixFormatGuard(*mut WAVEFORMATEX);
    impl Drop for MixFormatGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0.cast())) };
            }
        }
    }

    /// Two-tier low-latency WASAPI loopback initializer (20ms buffer):
    /// 1. Try `AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK` + `CreateEventW` +
    ///    `SetEventHandle` so capture wakes immediately on every ~10ms audio engine quantum.
    /// 2. If a virtual/legacy audio driver rejects `EVENTCALLBACK` on loopback, drop the tainted
    ///    `IAudioClient`, activate a fresh `IAudioClient` from `device`, and fall back to 20ms
    ///    polled `AUDCLNT_STREAMFLAGS_LOOPBACK`.
    fn initialize_wasapi_loopback_client(
        device: &IMMDevice,
        mix_ptr: *const WAVEFORMATEX,
        initial_client: IAudioClient,
    ) -> Result<(IAudioClient, Option<EventHandleGuard>)> {
        let event_attempt: Result<EventHandleGuard> = (|| {
            let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .context("CreateEventW for WASAPI loopback")?;
            let guard = EventHandleGuard(handle);
            unsafe {
                initial_client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    WASAPI_LOOPBACK_BUFFER_DURATION_100NS,
                    0,
                    mix_ptr,
                    None,
                )
            }
            .context("IAudioClient::Initialize(LOOPBACK | EVENTCALLBACK, 20ms)")?;
            unsafe { initial_client.SetEventHandle(guard.0) }
                .context("IAudioClient::SetEventHandle")?;
            Ok(guard)
        })();

        match event_attempt {
            Ok(event_guard) => Ok((initial_client, Some(event_guard))),
            Err(err) => {
                tracing::info!(
                    "[vela-win-audio] Event-driven WASAPI loopback unavailable ({err:#}); falling back to 20ms polled loopback"
                );
                // Re-activate a fresh IAudioClient because some WASAPI drivers reject a second
                // Initialize() call on an instance whose first Initialize() returned an error.
                drop(initial_client);
                let fallback_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                    .context("IMMDevice::Activate fallback IAudioClient")?;
                unsafe {
                    fallback_client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        WASAPI_LOOPBACK_BUFFER_DURATION_100NS,
                        0,
                        mix_ptr,
                        None,
                    )
                }
                .context("IAudioClient::Initialize(LOOPBACK, 20ms fallback)")?;
                Ok((fallback_client, None))
            }
        }
    }

    fn read_device_id(device: &IMMDevice) -> Option<String> {
        let pwstr = unsafe { device.GetId() }.ok()?;
        let id = unsafe { pwstr.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
        id
    }

    fn detect_mix_sample_format(mix_ptr: *const WAVEFORMATEX) -> WasapiSampleFormat {
        let mix = unsafe { *mix_ptr };
        let subformat_tag = if mix.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG && mix.cbSize >= 22 {
            let ext = unsafe { &*(mix_ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
            let sub = unsafe { std::ptr::addr_of!(ext.SubFormat).read_unaligned() };
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                Some(3u32)
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                Some(1u32)
            } else {
                None
            }
        } else {
            None
        };
        classify_wasapi_sample_format(mix.wFormatTag, mix.wBitsPerSample, subformat_tag)
    }

    fn sleep_interruptible(running: &AtomicBool, total: Duration) {
        let deadline = Instant::now() + total;
        while running.load(Ordering::SeqCst) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(25)));
        }
    }

    pub fn run_wasapi_loopback<F>(
        running: &AtomicBool,
        prefer_opus: bool,
        frame_10ms: std::sync::Arc<AtomicBool>,
        on_packet: F,
    ) -> Result<()>
    where
        F: Fn(AudioFrameHeader, Bytes, bool) + Send + 'static,
    {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _co = if hr == S_OK || hr == S_FALSE {
            CoGuard(true)
        } else if hr == RPC_E_CHANGED_MODE {
            CoGuard(false)
        } else {
            anyhow::bail!("CoInitializeEx failed: 0x{:08x}", hr.0);
        };

        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .context("CoCreateInstance(MMDeviceEnumerator)")?;

        let started = Instant::now();
        let mut scratch = Vec::with_capacity(8192);
        // Persist a single AudioPacketizer across WASAPI endpoint switches/reopens so `seq` stays
        // strictly monotonic (never resetting to 0 and tripping receiver jitter-buffer stale drops).
        let mut packetizer = AudioPacketizer::with_codec_and_cadence(
            super::TARGET_SAMPLE_RATE,
            prefer_opus,
            frame_10ms.load(Ordering::Acquire),
        );

        while running.load(Ordering::SeqCst) {
            let device = match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
                Ok(dev) => dev,
                Err(_) => {
                    sleep_interruptible(running, Duration::from_millis(250));
                    continue;
                }
            };
            let active_device_id = read_device_id(&device);
            let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
                Ok(c) => c,
                Err(_) => {
                    sleep_interruptible(running, Duration::from_millis(250));
                    continue;
                }
            };

            let mix_ptr: *mut WAVEFORMATEX = match unsafe { client.GetMixFormat() } {
                Ok(p) => p,
                Err(_) => {
                    sleep_interruptible(running, Duration::from_millis(250));
                    continue;
                }
            };
            let mix_guard = MixFormatGuard(mix_ptr);
            let mix = unsafe { *mix_guard.0 };
            let sample_rate = mix.nSamplesPerSec;
            let channels = (mix.nChannels as usize).max(1);
            let sample_format = detect_mix_sample_format(mix_guard.0);

            // 20ms ring buffer in 100ns REFTIME units with event-driven primary + polled fallback.
            let (client, event_guard) =
                match initialize_wasapi_loopback_client(&device, mix_guard.0, client) {
                    Ok(pair) => pair,
                    Err(_) => {
                        drop(mix_guard);
                        sleep_interruptible(running, Duration::from_millis(250));
                        continue;
                    }
                };
            drop(mix_guard);
            let wait_strategy = select_wasapi_loopback_wait_strategy(event_guard.is_some());

            let capture: IAudioCaptureClient = match unsafe { client.GetService() } {
                Ok(cap) => cap,
                Err(_) => {
                    drop(client);
                    drop(event_guard);
                    sleep_interruptible(running, Duration::from_millis(250));
                    continue;
                }
            };
            if unsafe { client.Start() }.is_err() {
                drop(capture);
                drop(client);
                drop(event_guard);
                sleep_interruptible(running, Duration::from_millis(250));
                continue;
            }

            packetizer.reconfigure_sample_rate(sample_rate);
            let mut last_endpoint_check = Instant::now();
            let mut needs_reopen = false;

            while running.load(Ordering::SeqCst) && !needs_reopen {
                let mut next_frames = match unsafe { capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(err) => {
                        tracing::info!(
                            "WASAPI endpoint invalidated on GetNextPacketSize ({err}); reopening default output"
                        );
                        needs_reopen = true;
                        break;
                    }
                };
                if next_frames == 0 {
                    if last_endpoint_check.elapsed() >= Duration::from_millis(500) {
                        last_endpoint_check = Instant::now();
                        if let Ok(cur_dev) =
                            unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
                        {
                            let cur_id = read_device_id(&cur_dev);
                            if cur_id != active_device_id {
                                tracing::info!(
                                    "WASAPI default output endpoint changed; switching loopback capture seamlessly"
                                );
                                needs_reopen = true;
                                break;
                            }
                        }
                    }
                    match (wait_strategy, event_guard.as_ref()) {
                        (WasapiLoopbackWaitStrategy::EventDriven { timeout_ms }, Some(ev)) => {
                            let _ = unsafe { WaitForSingleObject(ev.0, timeout_ms) };
                        }
                        (WasapiLoopbackWaitStrategy::PolledFallback { sleep_ms }, _) => {
                            std::thread::sleep(Duration::from_millis(sleep_ms));
                        }
                        (WasapiLoopbackWaitStrategy::EventDriven { .. }, None) => {
                            std::thread::sleep(Duration::from_millis(
                                super::WASAPI_POLL_FALLBACK_SLEEP_MS,
                            ));
                        }
                    }
                    continue;
                }
                while next_frames > 0 && running.load(Ordering::SeqCst) {
                    let mut data_ptr: *mut u8 = std::ptr::null_mut();
                    let mut frames_avail: u32 = 0;
                    let mut flags: u32 = 0;
                    if let Err(err) = unsafe {
                        capture.GetBuffer(&mut data_ptr, &mut frames_avail, &mut flags, None, None)
                    } {
                        tracing::info!("WASAPI GetBuffer failed ({err}); reopening default output");
                        needs_reopen = true;
                        break;
                    }

                    scratch.clear();
                    let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    if silent || data_ptr.is_null() {
                        scratch.resize((frames_avail as usize) * 4, 0);
                    } else {
                        let count = (frames_avail as usize) * channels;
                        match sample_format {
                            WasapiSampleFormat::Float32 => {
                                let slice = unsafe {
                                    std::slice::from_raw_parts(data_ptr.cast::<f32>(), count)
                                };
                                f32_to_stereo_pcm16_le(slice, channels, &mut scratch);
                            }
                            WasapiSampleFormat::Pcm16 => {
                                let slice = unsafe {
                                    std::slice::from_raw_parts(data_ptr.cast::<i16>(), count)
                                };
                                i16_to_stereo_pcm16_le(slice, channels, &mut scratch);
                            }
                            WasapiSampleFormat::Pcm32 => {
                                let slice = unsafe {
                                    std::slice::from_raw_parts(data_ptr.cast::<i32>(), count)
                                };
                                i32_to_stereo_pcm16_le(slice, channels, &mut scratch);
                            }
                            WasapiSampleFormat::Unsupported => {
                                scratch.resize((frames_avail as usize) * 4, 0);
                            }
                        }
                    }

                    unsafe {
                        let _ = capture.ReleaseBuffer(frames_avail);
                    }

                    let use_10ms = frame_10ms.load(Ordering::Acquire);
                    packetizer.set_frame_10ms(use_10ms);
                    let pts_us = started.elapsed().as_micros() as u64;
                    for (hdr, payload) in packetizer.push_and_drain(&scratch, pts_us) {
                        on_packet(hdr, payload, use_10ms);
                    }
                    next_frames = match unsafe { capture.GetNextPacketSize() } {
                        Ok(n) => n,
                        Err(_) => {
                            needs_reopen = true;
                            break;
                        }
                    };
                }
            }

            unsafe {
                let _ = client.Stop();
            }
            // Drop capture & client before closing the Win32 event handle so WASAPI never signals
            // a closed handle during teardown or device hot-switch.
            drop(capture);
            drop(client);
            drop(event_guard);
            if needs_reopen && running.load(Ordering::SeqCst) {
                sleep_interruptible(running, Duration::from_millis(120));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_conversion_and_20ms_packetizer() {
        let mut pcm = Vec::new();
        let samples = vec![0.5f32; PACKET_FRAMES * 2];
        f32_to_stereo_pcm16_le(&samples, 2, &mut pcm);
        assert_eq!(pcm.len(), PACKET_BYTES);

        let mut pkt = AudioPacketizer::default();
        let out = pkt.push_and_drain(&pcm, 20_000);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0.seq, 1);
        assert_eq!(out[0].0.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(out[0].0.channels, TARGET_CHANNELS);
        assert_eq!(out[0].0.codec, AudioCodec::Pcm16);
        assert_eq!(out[0].1.len(), PACKET_BYTES);
    }

    #[test]
    fn wasapi_controller_stops_and_joins_cleanly_on_drop() {
        let ctrl = WasapiLoopbackController::new();
        assert!(!ctrl.is_running());
        ctrl.start(|_, _| {});
        ctrl.stop();
        assert!(!ctrl.is_running());
        drop(ctrl);
    }

    #[test]
    fn classifies_extensible_pcm32_vs_float32_and_resyncs_pts_past_40ms() {
        assert_eq!(
            classify_wasapi_sample_format(0xFFFE, 32, Some(3)),
            WasapiSampleFormat::Float32
        );
        assert_eq!(
            classify_wasapi_sample_format(0xFFFE, 32, Some(1)),
            WasapiSampleFormat::Pcm32
        );
        assert_eq!(
            classify_wasapi_sample_format(0xFFFE, 16, Some(1)),
            WasapiSampleFormat::Pcm16
        );
        assert_eq!(
            classify_wasapi_sample_format(0xFFFE, 32, None),
            WasapiSampleFormat::Unsupported
        );

        let mut out = Vec::new();
        i32_to_stereo_pcm16_le(&[16_384 << 16, -16_384 << 16], 2, &mut out);
        assert_eq!(
            out,
            [16_384i16.to_le_bytes(), (-16_384i16).to_le_bytes()].concat()
        );

        let mut pkt = AudioPacketizer::default();
        let pcm = vec![0u8; PACKET_BYTES];
        let p1 = pkt.push_and_drain(&pcm, 20_000);
        assert_eq!(p1[0].0.pts_us, 20_000);
        // After a 120ms silent pause (> 40ms), PTS must resync to wall-clock instead of lagging behind
        let p2 = pkt.push_and_drain(&pcm, 160_000);
        assert_eq!(p2[0].0.pts_us, 160_000);
    }

    #[test]
    fn audio_packetizer_preserves_monotonic_seq_across_wasapi_endpoint_reopens() {
        let mut pkt = AudioPacketizer::with_sample_rate(48_000);
        let frame_48k = vec![0x11u8; PACKET_BYTES];

        // Endpoint #1 (48kHz): emit 3 full packets + leave an incomplete half-packet buffered.
        let mut seqs = Vec::new();
        for i in 0..3u64 {
            let emitted = pkt.push_and_drain(&frame_48k, 20_000 + i * 20_000);
            assert_eq!(emitted.len(), 1);
            seqs.push(emitted[0].0.seq);
        }
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(pkt.current_seq(), 3);
        assert!(
            pkt.push_and_drain(&frame_48k[..PACKET_BYTES / 2], 80_000)
                .is_empty()
        );

        // Simulate WASAPI default-output endpoint switch -> reopen at 44.1kHz.
        // Leftover partial 48kHz bytes MUST be flushed and `seq` MUST continue strictly at 4, 5!
        pkt.reconfigure_sample_rate(44_100);
        let bytes_44k_20ms = (44_100usize / 50) * 4;
        let frame_44k = vec![0x22u8; bytes_44k_20ms];
        let after_reopen_1 = pkt.push_and_drain(&frame_44k, 200_000);
        assert_eq!(after_reopen_1.len(), 1);
        assert_eq!(after_reopen_1[0].0.seq, 4);
        assert_eq!(after_reopen_1[0].0.sample_rate, 44_100);
        assert_eq!(after_reopen_1[0].0.pts_us, 200_000);
        assert_eq!(after_reopen_1[0].1.len(), bytes_44k_20ms);

        let after_reopen_2 = pkt.push_and_drain(&frame_44k, 220_000);
        assert_eq!(after_reopen_2.len(), 1);
        assert_eq!(after_reopen_2[0].0.seq, 5);

        // Second reopen back to 48kHz continues strictly at seq=6.
        pkt.reconfigure_sample_rate(48_000);
        let after_reopen_3 = pkt.push_and_drain(&frame_48k, 350_000);
        assert_eq!(after_reopen_3.len(), 1);
        assert_eq!(after_reopen_3[0].0.seq, 6);
        assert_eq!(after_reopen_3[0].0.sample_rate, 48_000);
        assert_eq!(after_reopen_3[0].0.pts_us, 350_000);
    }

    #[test]
    fn rusty_opus_48khz_stereo_20ms_roundtrip_toc_size_and_dtx_silence() {
        use rusty_opus::OpusDecoder;

        let mut enc = OpusFrameEncoder::new(OPUS_TARGET_BITRATE_BPS).expect("init Opus encoder");
        let mut dec = OpusDecoder::new(TARGET_SAMPLE_RATE as i32, usize::from(TARGET_CHANNELS))
            .expect("init Opus decoder");

        // Synthesize 25 consecutive 20ms stereo frames (500ms) of 440Hz L / 880Hz R sine wave.
        let mut active_sizes = Vec::new();
        let mut last_decoded = vec![0.0f32; PACKET_FRAMES * 2];
        for frame_idx in 0..25usize {
            let mut pcm_i16 = Vec::with_capacity(PACKET_FRAMES * 2);
            for s in 0..PACKET_FRAMES {
                let t = ((frame_idx * PACKET_FRAMES + s) as f64) / (TARGET_SAMPLE_RATE as f64);
                let l = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 16_000.0) as i16;
                let r = ((2.0 * std::f64::consts::PI * 880.0 * t).sin() * 16_000.0) as i16;
                pcm_i16.push(l);
                pcm_i16.push(r);
            }
            let packet = enc.encode_i16_20ms(&pcm_i16).expect("encode active frame");
            assert!(
                !packet.is_empty() && packet.len() <= 480,
                "active 128kbps 20ms Opus packet must be <= 480 B (vs 3840 B PCM16), got {} B",
                packet.len()
            );

            // Validate RFC 6716 TOC byte:
            // - bits 0..2 (c): frame count code == 0 (single 20ms frame per packet)
            // - bit 2 (s): stereo flag == 1 (0x04)
            // - bits 3..8 (config): valid RFC 6716 config (0..=31)
            let toc = packet[0];
            assert_eq!(toc & 0x03, 0, "expected RFC 6716 single-frame TOC (c=0)");
            assert_ne!(toc & 0x04, 0, "expected RFC 6716 stereo TOC bit (s=1)");

            let decoded_frames = dec
                .decode(&packet, PACKET_FRAMES, &mut last_decoded)
                .expect("decode Opus packet");
            assert_eq!(decoded_frames, PACKET_FRAMES);
            active_sizes.push(packet.len());
        }

        // Steady-state packets (skip warmup) should be ~260-360 B (<= 480 B, >87% savings vs 3840 B).
        let steady_avg = active_sizes[5..].iter().sum::<usize>() / (active_sizes.len() - 5);
        assert!(
            (80..=480).contains(&steady_avg),
            "expected steady 128kbps Opus packet avg ~260-360 B, got {steady_avg} B"
        );

        // Verify decoded signal energy is strong (not silence/corrupt).
        let rms =
            (last_decoded.iter().map(|v| v * v).sum::<f32>() / last_decoded.len() as f32).sqrt();
        assert!(
            rms > 0.25,
            "decoded stereo sine RMS should be strong (>0.25), got {rms:.4}"
        );

        // Feed 35 consecutive 20ms all-zero silence frames (700ms) -> verify RFC 6716 DTX
        // collapses packet size down to <= 3 B (1-byte TOC-only DTX packet after 400ms).
        let silent_pcm = vec![0i16; PACKET_FRAMES * 2];
        let mut min_silent_bytes = usize::MAX;
        let mut last_silent_bytes = usize::MAX;
        for _ in 0..35 {
            let pkt = enc.encode_i16_20ms(&silent_pcm).expect("encode silence");
            assert!(!pkt.is_empty());
            min_silent_bytes = min_silent_bytes.min(pkt.len());
            last_silent_bytes = pkt.len();
            let mut sil_out = vec![0.0f32; PACKET_FRAMES * 2];
            let n = dec
                .decode(&pkt, PACKET_FRAMES, &mut sil_out)
                .expect("decode silent/DTX packet");
            assert_eq!(n, PACKET_FRAMES);
        }
        assert!(
            min_silent_bytes <= 3 && last_silent_bytes <= 10,
            "sustained silence must trigger Opus DTX/silence suppression (min={min_silent_bytes}B, last={last_silent_bytes}B)"
        );
    }

    #[test]
    fn all_paths_select_restricted_low_delay_opus_128kbps_including_44k_resample() {
        assert_eq!(OPUS_APPLICATION_MODE, Application::RestrictedLowDelay);
        assert_eq!(OPUS_TARGET_BITRATE_BPS, 128_000);
        assert_eq!(OPUS_ACTIVE_BITRATE_KBPS, 128);

        // Unified RestrictedLowDelay Opus across ALL transport paths (WAN, LAN, USB).
        assert!(should_prefer_opus(false, false));
        assert!(should_prefer_opus(true, false));
        assert!(should_prefer_opus(false, true));
        assert!(should_prefer_opus(true, true));

        assert!(prefer_opus_for_path(TransportPathKind::WanDirect));
        assert!(prefer_opus_for_path(TransportPathKind::Relay));
        assert!(prefer_opus_for_path(TransportPathKind::Unknown));
        assert!(prefer_opus_for_path(TransportPathKind::LanDirect));
        assert!(prefer_opus_for_path(TransportPathKind::UsbBridge));

        let mut pcm48 = Vec::with_capacity(PACKET_BYTES);
        for s in 0..PACKET_FRAMES {
            let v = (((s as f64 / 48.0).sin()) * 12_000.0) as i16;
            pcm48.extend_from_slice(&v.to_le_bytes());
            pcm48.extend_from_slice(&v.to_le_bytes());
        }

        // Unified transcoder converts PCM16 -> 128kbps RestrictedLowDelay Opus on LAN/USB & WAN.
        let mut transcoder = WanAudioTranscoder::default();
        let hdr_in = AudioFrameHeader {
            seq: 1,
            pts_us: 20_000,
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
            codec: AudioCodec::Pcm16,
        };
        let (lan_hdr, lan_bytes) = transcoder.process_packet(
            hdr_in,
            Bytes::from(pcm48.clone()),
            prefer_opus_for_path(TransportPathKind::LanDirect),
        );
        assert_eq!(lan_hdr.codec, AudioCodec::Opus);
        assert_eq!(lan_hdr.sample_rate, TARGET_SAMPLE_RATE);
        assert!(!lan_bytes.is_empty() && lan_bytes.len() <= 480);
        assert_eq!(
            lan_bytes[0] >> 3,
            31,
            "RestrictedLowDelay 20ms must emit CELT-only FB config=31"
        );

        // Non-48kHz WASAPI endpoint (44.1kHz -> 882 stereo frames = 3528 B) resamples cleanly to 48kHz Opus.
        let frames_44k = 44_100usize / 50;
        let mut pcm44 = Vec::with_capacity(frames_44k * 4);
        for s in 0..frames_44k {
            let v = (((s as f64 / 44.1).sin()) * 12_000.0) as i16;
            pcm44.extend_from_slice(&v.to_le_bytes());
            pcm44.extend_from_slice(&v.to_le_bytes());
        }
        let hdr_44 = AudioFrameHeader {
            seq: 2,
            pts_us: 40_000,
            sample_rate: 44_100,
            channels: TARGET_CHANNELS,
            codec: AudioCodec::Pcm16,
        };
        let (resamp_hdr, resamp_bytes) =
            transcoder.process_packet(hdr_44, Bytes::from(pcm44), true);
        assert_eq!(resamp_hdr.codec, AudioCodec::Opus);
        assert_eq!(resamp_hdr.sample_rate, TARGET_SAMPLE_RATE);
        assert!(!resamp_bytes.is_empty() && resamp_bytes.len() <= 480);
    }

    #[test]
    fn opus_10ms_vs_20ms_mode_selection_and_zero_accumulation_packetizer() {
        use rusty_opus::OpusDecoder;

        // Legacy ext < 3 or non-datagram peers stay on 20ms (960 frames) over 0x03.
        assert_eq!(select_audio_opus_cadence(0, true), AudioFrameCadence::Ms20);
        assert_eq!(select_audio_opus_cadence(2, true), AudioFrameCadence::Ms20);
        assert_eq!(select_audio_opus_cadence(3, false), AudioFrameCadence::Ms20);
        // ext_v3 + datagram-capable peers upgrade to 10ms (480 frames) over 0x19.
        assert_eq!(select_audio_opus_cadence(3, true), AudioFrameCadence::Ms10);
        assert_eq!(select_audio_opus_cadence(4, true), AudioFrameCadence::Ms10);
        assert_eq!(AudioFrameCadence::Ms10.frames_48khz(), 480);
        assert_eq!(AudioFrameCadence::Ms20.frames_48khz(), 960);

        // Verify 10ms AudioPacketizer emits immediately on a single 10ms WASAPI quantum (480 frames)
        // with CELT-only FB 10ms TOC config=30 and decodes cleanly.
        let mut pkt_10ms = AudioPacketizer::with_codec_and_cadence(TARGET_SAMPLE_RATE, true, true);
        let mut pcm_10ms = Vec::with_capacity(PACKET_BYTES_10MS);
        for s in 0..PACKET_FRAMES_10MS {
            let t = (s as f64) / (TARGET_SAMPLE_RATE as f64);
            let v = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 14_000.0) as i16;
            pcm_10ms.extend_from_slice(&v.to_le_bytes());
            pcm_10ms.extend_from_slice(&v.to_le_bytes());
        }
        let emitted = pkt_10ms.push_and_drain(&pcm_10ms, 10_000);
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].0.codec, AudioCodec::Opus);
        assert_eq!(emitted[0].0.seq, 1);
        assert_eq!(emitted[0].0.pts_us, 10_000);
        let toc = emitted[0].1[0];
        assert_eq!(
            toc >> 3,
            30,
            "RestrictedLowDelay 48kHz 10ms must use RFC 6716 CELT-only FB 10ms config=30"
        );
        let mut dec = OpusDecoder::new(TARGET_SAMPLE_RATE as i32, usize::from(TARGET_CHANNELS))
            .expect("init decoder");
        let mut out = vec![0.0f32; PACKET_FRAMES_10MS * 2];
        let decoded = dec
            .decode(&emitted[0].1, PACKET_FRAMES_10MS, &mut out)
            .expect("decode 10ms Opus");
        assert_eq!(decoded, PACKET_FRAMES_10MS);
    }

    #[tokio::test]
    async fn audio_ring_depth_3_drops_oldest_stale_packets() {
        let (tx, mut rx) = audio_ring_channel(AUDIO_RING_CAPACITY);
        assert_eq!(AUDIO_RING_CAPACITY, 3);

        for seq in 1..=5u32 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: TARGET_SAMPLE_RATE,
                channels: TARGET_CHANNELS,
                codec: AudioCodec::Opus,
            };
            assert!(tx.push(hdr, Bytes::from(vec![seq as u8; 16]), true));
        }
        assert_eq!(tx.dropped_oldest(), 2);
        assert_eq!(rx.dropped_oldest(), 2);

        // Must receive only the newest 3 packets (seq 3, 4, 5), never stale seq 1 or 2.
        let p3 = rx.recv().await.expect("seq 3");
        let p4 = rx.recv().await.expect("seq 4");
        let p5 = rx.recv().await.expect("seq 5");
        assert_eq!((p3.header.seq, p4.header.seq, p5.header.seq), (3, 4, 5));
        assert!(p3.frame_10ms && p4.frame_10ms && p5.frame_10ms);

        tx.close();
        assert!(rx.recv().await.is_none());
        assert!(!tx.push(p5.header, Bytes::new(), true));
    }

    #[test]
    fn wasapi_loopback_uses_20ms_buffer_and_selects_event_driven_or_fallback_strategy() {
        // 20ms in 100ns REFTIME units matches Vela's 20ms (960-frame @ 48 kHz) packet cadence.
        assert_eq!(WASAPI_LOOPBACK_BUFFER_DURATION_100NS, 200_000);
        assert_eq!(WASAPI_EVENT_WAIT_TIMEOUT_MS, 20);
        assert_eq!(WASAPI_POLL_FALLBACK_SLEEP_MS, 2);

        assert_eq!(
            select_wasapi_loopback_wait_strategy(true),
            WasapiLoopbackWaitStrategy::EventDriven { timeout_ms: 20 }
        );
        assert_eq!(
            select_wasapi_loopback_wait_strategy(false),
            WasapiLoopbackWaitStrategy::PolledFallback { sleep_ms: 2 }
        );
    }

    #[test]
    fn audio_packetizer_emits_immediately_on_960_frames_with_zero_extra_buffering() {
        let mut pkt = AudioPacketizer::with_codec(TARGET_SAMPLE_RATE, false);
        // Simulate WASAPI 10ms engine quanta (480 stereo frames = 1920 bytes each).
        let quantum_10ms_bytes = PACKET_BYTES / 2;
        assert_eq!(quantum_10ms_bytes, 1_920);
        let quantum = vec![0x33u8; quantum_10ms_bytes];

        // First 10ms quantum (480 frames): not yet 20ms -> 0 packets emitted.
        assert!(pkt.push_and_drain(&quantum, 10_000).is_empty());

        // Second 10ms quantum reaches 960 frames -> emits immediately with zero extra queue delay.
        let p1 = pkt.push_and_drain(&quantum, 20_000);
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].0.seq, 1);
        assert_eq!(p1[0].0.pts_us, 20_000);
        assert_eq!(p1[0].1.len(), PACKET_BYTES);

        // Next pair of 10ms quanta immediately emits seq=2 with zero leftover drift.
        assert!(pkt.push_and_drain(&quantum, 30_000).is_empty());
        let p2 = pkt.push_and_drain(&quantum, 40_000);
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].0.seq, 2);
        assert_eq!(p2[0].0.pts_us, 40_000);
        assert_eq!(p2[0].1.len(), PACKET_BYTES);
    }

    #[test]
    fn rusty_opus_uses_restricted_low_delay_celt_only_mode() {
        use rusty_opus::OpusDecoder;

        assert_eq!(OPUS_APPLICATION_MODE, Application::RestrictedLowDelay);

        let mut enc = OpusFrameEncoder::new(OPUS_TARGET_BITRATE_BPS).expect("init Opus encoder");
        let mut dec = OpusDecoder::new(TARGET_SAMPLE_RATE as i32, usize::from(TARGET_CHANNELS))
            .expect("init Opus decoder");

        // Encode an active 440Hz stereo 20ms frame and verify the RFC 6716 TOC selects pure-CELT
        // fullband 20ms (config == 31, bits 7..3 == 31, stereo == 1, single-frame c == 0).
        let mut pcm_i16 = Vec::with_capacity(PACKET_FRAMES * 2);
        for s in 0..PACKET_FRAMES {
            let t = (s as f64) / (TARGET_SAMPLE_RATE as f64);
            let v = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 16_000.0) as i16;
            pcm_i16.push(v);
            pcm_i16.push(v);
        }
        let packet = enc
            .encode_i16_20ms(&pcm_i16)
            .expect("encode RestrictedLowDelay frame");
        let toc = packet[0];
        let config = toc >> 3;
        assert_eq!(
            config, 31,
            "RestrictedLowDelay 48kHz 20ms must use RFC 6716 CELT-only FB 20ms config=31, got {config}"
        );
        assert_ne!(toc & 0x04, 0, "expected stereo TOC bit");
        assert_eq!(toc & 0x03, 0, "expected single-frame TOC");

        // Verify low algorithmic delay by feeding a unit impulse at sample 240 and checking the
        // decoded peak occurs within CELT's ~2.5ms (120-sample) overlap window (well under 5ms).
        let mut impulse = vec![0i16; PACKET_FRAMES * 2];
        let impulse_frame = 240usize;
        impulse[impulse_frame * 2] = 24_000;
        impulse[impulse_frame * 2 + 1] = 24_000;
        let imp_pkt = enc.encode_i16_20ms(&impulse).expect("encode impulse");
        let mut decoded = vec![0.0f32; PACKET_FRAMES * 2];
        let n = dec
            .decode(&imp_pkt, PACKET_FRAMES, &mut decoded)
            .expect("decode impulse");
        assert_eq!(n, PACKET_FRAMES);
        let (peak_frame, peak_amp) = (0..PACKET_FRAMES)
            .map(|f| (f, decoded[f * 2].abs()))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("non-empty decoded frame");
        assert!(
            peak_amp > 0.1,
            "decoded impulse peak should be clearly audible (>0.1), got {peak_amp:.4}"
        );
        let delay_samples = peak_frame.saturating_sub(impulse_frame);
        assert!(
            delay_samples <= 240,
            "RestrictedLowDelay CELT algorithmic delay must be <= 5ms (240 samples @ 48kHz), measured {delay_samples} samples"
        );
    }
}
