//! Low-latency Windows WASAPI stereo audio player supporting BOTH `AudioCodec::Pcm16`
//! (Windows hosts) AND `AudioCodec::Opus` (macOS hosts via inbox Windows 10/11 Media Foundation
//! `MSOpusDecoder.dll` / `MFAudioFormat_Opus` MFT — zero external C library required!).
//!
//! Enforces a strict `<= 140ms` latency ceiling so audio never drifts behind live 60/120Hz video.

use bytes::Bytes;
use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
#[cfg(windows)]
use vela_protocol::AudioCodec;
use vela_protocol::AudioFrameHeader;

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

/// Computes a reachable WASAPI lead-frame ceiling strictly below `buffer_frames` (targeting
/// <=80ms while keeping at least one 20ms frame of headroom whenever the hardware ring allows).
pub fn compute_max_lead_frames(out_rate: u32, buffer_frames: u32) -> u32 {
    if buffer_frames <= 1 {
        return 0;
    }
    let rate = u64::from(out_rate.max(8_000));
    let cap_80ms = ((rate * 80) / 1000) as u32;
    let one_20ms = ((rate * 20) / 1000) as u32;
    let headroom_cap = if buffer_frames > one_20ms {
        buffer_frames - one_20ms
    } else {
        buffer_frames - 1
    };
    cap_80ms.min(headroom_cap).min(buffer_frames - 1)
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

/// Decodes one incoming remote audio packet (`Pcm16` or `Opus`) into interleaved stereo `f32`.
/// Useful both for live playback and `--probe-viewer` real macOS/Windows audio verification.
#[cfg(windows)]
pub struct WindowsAudioDecoder {
    opus: OpusDecoderCache<win32::MfOpusDecoder>,
}

#[cfg(windows)]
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
                win32::MfOpusDecoder::new,
                |dec, bytes, dst| dec.decode_packet(bytes, dst),
            ) {
                Ok(decoded) => decoded,
                Err(err) => {
                    tracing::warn!("Inbox MF Opus decoder unavailable (Opus audio muted): {err:#}");
                    false
                }
            },
        }
    }
}

#[cfg(windows)]
impl Default for WindowsAudioDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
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
    const MAX_QUEUED_PACKETS: usize = 7; // 7 * 20ms = 140ms hard queue cap

    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(AudioQueueState::default()), Condvar::new())),
        }
    }

    fn push(&self, frame: QueuedAudioFrame) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed || g.packets.len() >= Self::MAX_QUEUED_PACKETS {
            return false;
        }
        g.packets.push_back(frame);
        cvar.notify_one();
        true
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
    let mut fade_scratch = Vec::<f32>::with_capacity(AudioFadeState::FADE_FRAMES * 2);
    let mut reopen_count = 0u32;

    while !stop.load(Ordering::Relaxed) && !queue.is_closed() {
        let mut endpoint = match backend.open_default_endpoint() {
            Ok(ep) => ep,
            Err(err) => {
                tracing::debug!("WASAPI render endpoint open failed (will retry): {err}");
                queue.drain_packets();
                wait_interruptible_reopen(queue, stop, timings.reopen_delay);
                continue;
            }
        };

        if reopen_count > 0 {
            queue.drain_packets();
        }
        let out_rate = endpoint.sample_rate().max(8_000);
        let buffer_frames = endpoint.buffer_frames();
        let max_lead_frames = compute_max_lead_frames(out_rate, buffer_frames);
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

            let pkt = match queue.recv_timeout(timings.recv_poll_timeout) {
                AudioQueueItem::Frame(p) => p,
                AudioQueueItem::Reset => {
                    backend.reset_decoder();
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
                AudioQueueItem::Timeout => continue,
                AudioQueueItem::Closed => {
                    endpoint.stop_hardware();
                    return;
                }
            };

            if !enabled.load(Ordering::Relaxed) || muted.load(Ordering::Relaxed) {
                fade.reset();
                continue;
            }
            if !backend.decode_packet(&pkt.header, &pkt.payload, &mut decoded) {
                continue;
            }
            let in_rate = if pkt.header.sample_rate > 0 {
                pkt.header.sample_rate
            } else {
                48_000
            };
            resample_stereo_f32(&decoded, in_rate, out_rate, &mut resampled);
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
#[cfg_attr(not(windows), allow(dead_code))]
struct MfResourceScope<R, F: FnOnce()> {
    resources: Option<R>,
    shutdown: Option<F>,
}

#[cfg_attr(not(windows), allow(dead_code))]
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
        AudioPacketQueue, MfResourceScope, RenderBackend, RenderEndpoint, RenderLoopTimings,
        WindowsAudioDecoder, run_render_loop_with_backend,
    };
    use crate::audio::{WasapiSampleFormat, classify_wasapi_sample_format};
    use anyhow::{Context, Result, anyhow};
    use std::mem::ManuallyDrop;
    use std::sync::{Arc, atomic::AtomicBool};
    use std::time::Duration;
    use vela_protocol::AudioFrameHeader;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFCollection, IMFSample, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
        MF_MT_AUDIO_CHANNEL_MASK, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA, MF_VERSION, MFAudioFormat_Float,
        MFAudioFormat_Opus, MFAudioFormat_PCM, MFCreateMediaType, MFCreateMemoryBuffer,
        MFCreateSample, MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
        MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };

    struct MfOpusResources {
        mft: IMFTransform,
    }

    struct MfStartupRollback(bool);
    impl MfStartupRollback {
        fn startup() -> Result<Self> {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .context("MFStartup failed for Opus decoder")?;
            Ok(Self(true))
        }

        fn disarm(&mut self) {
            self.0 = false;
        }
    }
    impl Drop for MfStartupRollback {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    let _ = MFShutdown();
                }
            }
        }
    }

    fn mf_shutdown_once() {
        unsafe {
            let _ = MFShutdown();
        }
    }

    /// Inbox Windows 10/11 Media Foundation Opus Decoder MFT (`MSOpusDecoder.dll`).
    ///
    /// Wraps `IMFTransform` inside [`MfResourceScope`] so the MFT COM object is guaranteed to be
    /// released strictly BEFORE `MFShutdown()` runs during `Drop`.
    pub struct MfOpusDecoder {
        scope: MfResourceScope<MfOpusResources, fn()>,
        channels: u8,
        out_is_pcm16: bool,
        provides_samples: bool,
        output_buf_size: u32,
        sample_pts_100ns: i64,
        logged_err: bool,
    }

    fn build_opus_head(sample_rate: u32, channels: u8) -> [u8; 19] {
        let mut h = [0u8; 19];
        h[0..8].copy_from_slice(b"OpusHead");
        h[8] = 1; // version
        h[9] = channels.clamp(1, 2);
        // pre_skip = 0 (bytes 10..12)
        h[12..16].copy_from_slice(&sample_rate.to_le_bytes());
        // output_gain = 0 (bytes 16..18), channel_mapping_family = 0 (byte 18)
        h
    }

    impl MfOpusDecoder {
        pub fn new(sample_rate: u32, channels: u8) -> Result<Self> {
            // Declared FIRST so any early `?` return drops all local COM objects (`activates`,
            // `mft`, `in_type`, `out_type`) strictly BEFORE `MFShutdown()` executes!
            let mut mf_guard = MfStartupRollback::startup()?;

            let in_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Audio,
                guidSubtype: MFAudioFormat_Opus,
            };
            let flags = MFT_ENUM_FLAG(MFT_ENUM_FLAG_ALL.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            let enum_res = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_AUDIO_DECODER,
                    flags,
                    Some(&in_info),
                    None,
                    &mut ptr,
                    &mut count,
                )
            };
            let mut activates = Vec::new();
            if enum_res.is_ok() && count > 0 && !ptr.is_null() {
                let slice = unsafe { std::slice::from_raw_parts_mut(ptr, count as usize) };
                for slot in slice.iter_mut() {
                    if let Some(a) = slot.take() {
                        activates.push(a);
                    }
                }
            }
            if !ptr.is_null() {
                unsafe { CoTaskMemFree(Some(ptr.cast())) };
            }

            let mut last_err = anyhow!("no MF Opus audio decoder MFT installed");
            for act in activates {
                let mft = match unsafe { act.ActivateObject::<IMFTransform>() } {
                    Ok(m) => m,
                    Err(e) => {
                        last_err = anyhow!("Opus ActivateObject failed: {e}");
                        continue;
                    }
                };
                let ch = u32::from(channels.clamp(1, 2));
                let ch_mask: u32 = if ch == 1 { 0x4 } else { 0x3 };
                let opus_head = build_opus_head(sample_rate, channels);

                // Try input type with RFC 7845 OpusHead user data first, then without.
                let mut input_ok = false;
                for with_head in [true, false] {
                    let in_type = unsafe { MFCreateMediaType() }?;
                    unsafe {
                        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                        in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Opus)?;
                        in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)?;
                        in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
                        in_type.SetUINT32(&MF_MT_AUDIO_CHANNEL_MASK, ch_mask)?;
                        if with_head {
                            let _ = in_type.SetBlob(&MF_MT_USER_DATA, &opus_head);
                        }
                    }
                    if let Err(e) = unsafe { mft.SetInputType(0, &in_type, 0) } {
                        last_err = anyhow!("Opus SetInputType(head={with_head}) failed: {e}");
                    } else {
                        input_ok = true;
                        break;
                    }
                }
                if !input_ok {
                    continue;
                }

                // Prefer MFT's own enumerated Float32 output type, then PCM16, then explicit Float32.
                let mut out_is_pcm16 = false;
                let mut picked = false;
                for want_sub in [MFAudioFormat_Float, MFAudioFormat_PCM] {
                    let mut idx = 0u32;
                    while let Ok(mt) = unsafe { mft.GetOutputAvailableType(0, idx) } {
                        if unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(want_sub)
                            && unsafe { mft.SetOutputType(0, &mt, 0) }.is_ok()
                        {
                            out_is_pcm16 = want_sub == MFAudioFormat_PCM;
                            picked = true;
                            break;
                        }
                        idx += 1;
                        if idx > 16 {
                            break;
                        }
                    }
                    if picked {
                        break;
                    }
                }
                if !picked {
                    let out_type = unsafe { MFCreateMediaType() }?;
                    unsafe {
                        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                        out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
                        out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)?;
                        out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
                        out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
                        out_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, ch * 4)?;
                    }
                    if let Err(e) = unsafe { mft.SetOutputType(0, &out_type, 0) } {
                        last_err = anyhow!("Opus SetOutputType failed: {e}");
                        continue;
                    }
                }

                let out_info = unsafe { mft.GetOutputStreamInfo(0) }.unwrap_or_default();
                let provides = (out_info.dwFlags
                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
                    != 0;
                let output_buf_size = out_info.cbSize.max(262_144);
                unsafe {
                    let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                    let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                }

                tracing::info!(
                    "Vela Windows Viewer MF Opus decoder ready: {}Hz {}ch pcm16={} provides_samples={} min_out_bytes={}",
                    sample_rate,
                    ch,
                    out_is_pcm16,
                    provides,
                    output_buf_size
                );

                mf_guard.disarm();
                return Ok(Self {
                    scope: MfResourceScope::new(MfOpusResources { mft }, mf_shutdown_once),
                    channels: channels.clamp(1, 2),
                    out_is_pcm16,
                    provides_samples: provides,
                    output_buf_size,
                    sample_pts_100ns: 0,
                    logged_err: false,
                });
            }

            Err(last_err)
        }

        pub fn decode_packet(&mut self, opus_bytes: &[u8], out_stereo: &mut Vec<f32>) -> bool {
            out_stereo.clear();
            let Some(mft) = self.scope.get().map(|r| r.mft.clone()) else {
                return false;
            };
            let Ok(sample) = (unsafe { MFCreateSample() }) else {
                return false;
            };
            let Ok(buf) = (unsafe { MFCreateMemoryBuffer(opus_bytes.len() as u32) }) else {
                return false;
            };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            if unsafe { buf.Lock(&mut ptr, None, None) }.is_err() {
                return false;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(opus_bytes.as_ptr(), ptr, opus_bytes.len());
                let _ = buf.Unlock();
                let _ = buf.SetCurrentLength(opus_bytes.len() as u32);
                let _ = sample.AddBuffer(&buf);
                let _ = sample.SetSampleTime(self.sample_pts_100ns);
                let _ = sample.SetSampleDuration(200_000); // 20ms frame
            }
            self.sample_pts_100ns = self.sample_pts_100ns.saturating_add(200_000);
            if let Err(e) = unsafe { mft.ProcessInput(0, &sample, 0) } {
                if !self.logged_err {
                    self.logged_err = true;
                    tracing::warn!("MF Opus ProcessInput failed: {e}");
                }
                return false;
            }

            for _ in 0..4 {
                let mut out_sample_opt: Option<IMFSample> = if self.provides_samples {
                    None
                } else {
                    let Ok(s) = (unsafe { MFCreateSample() }) else {
                        break;
                    };
                    let Ok(b) = (unsafe { MFCreateMemoryBuffer(self.output_buf_size) }) else {
                        break;
                    };
                    if unsafe { s.AddBuffer(&b) }.is_err() {
                        break;
                    }
                    Some(s)
                };
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(out_sample_opt.take()),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None::<IMFCollection>),
                }];
                let mut status: u32 = 0;
                let res = unsafe { mft.ProcessOutput(0, &mut out_buf, &mut status) };
                let produced = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
                let _events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };

                match res {
                    Ok(()) => {
                        if let Some(s) = produced
                            && let Ok(mb) = unsafe { s.ConvertToContiguousBuffer() }
                        {
                            let mut p: *mut u8 = std::ptr::null_mut();
                            let mut len: u32 = 0;
                            if unsafe { mb.Lock(&mut p, None, Some(&mut len)) }.is_ok() {
                                if self.out_is_pcm16 {
                                    let bytes =
                                        unsafe { std::slice::from_raw_parts(p, len as usize) };
                                    let mut tmp = Vec::new();
                                    super::pcm16_le_to_stereo_f32(bytes, self.channels, &mut tmp);
                                    out_stereo.extend_from_slice(&tmp);
                                } else {
                                    let floats = (len as usize) / 4;
                                    let raw = unsafe {
                                        std::slice::from_raw_parts(p.cast::<f32>(), floats)
                                    };
                                    if self.channels == 1 {
                                        out_stereo.reserve(floats * 2);
                                        for &v in raw {
                                            out_stereo.push(v);
                                            out_stereo.push(v);
                                        }
                                    } else {
                                        out_stereo.extend_from_slice(raw);
                                    }
                                }
                                unsafe {
                                    let _ = mb.Unlock();
                                }
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        if !self.logged_err {
                            tracing::debug!("MF Opus ProcessOutput: NEED_MORE_INPUT");
                        }
                        break;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        for want_sub in [MFAudioFormat_Float, MFAudioFormat_PCM] {
                            let mut idx = 0u32;
                            let mut ok = false;
                            while let Ok(mt) = unsafe { mft.GetOutputAvailableType(0, idx) } {
                                if unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(want_sub)
                                    && unsafe { mft.SetOutputType(0, &mt, 0) }.is_ok()
                                {
                                    self.out_is_pcm16 = want_sub == MFAudioFormat_PCM;
                                    let out_info =
                                        unsafe { mft.GetOutputStreamInfo(0) }.unwrap_or_default();
                                    self.output_buf_size = out_info.cbSize.max(262_144);
                                    ok = true;
                                    break;
                                }
                                idx += 1;
                                if idx > 16 {
                                    break;
                                }
                            }
                            if ok {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        if !self.logged_err {
                            self.logged_err = true;
                            tracing::warn!("MF Opus ProcessOutput failed: {e}");
                        }
                        break;
                    }
                }
            }
            !out_stereo.is_empty()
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

            // 100ms shared-mode WASAPI render buffer (low latency, glitch-free across jitter).
            let buf_duration_100ns = 1_000_000i64;
            let init_res = unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    0,
                    buf_duration_100ns,
                    0,
                    mix_ptr,
                    None,
                )
            };
            unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
            init_res.map_err(|e| format!("WASAPI IAudioClient::Initialize failed: {e}"))?;

            let buffer_frames = unsafe { client.GetBufferSize() }
                .map_err(|e| format!("GetBufferSize failed: {e}"))?;
            let render: IAudioRenderClient = unsafe { client.GetService() }
                .map_err(|e| format!("GetService(IAudioRenderClient) failed: {e}"))?;
            unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start failed: {e}"))?;

            Ok(WasapiRenderEndpoint {
                device_id,
                client,
                render,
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
                    recv_poll_timeout: Duration::from_millis(40),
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
        let buffer_frames = 4800u32; // 100ms @ 48kHz
        let max_lead = compute_max_lead_frames(48_000, buffer_frames);
        assert!(
            max_lead < buffer_frames,
            "max_lead_frames ({max_lead}) must be strictly below buffer_frames ({buffer_frames})"
        );
        assert_eq!(max_lead, 3840); // 80ms ceiling leaving full 20ms frame room

        // Whole 960-frame (20ms) packet fits while padding < max_lead and avail >= 960.
        assert_eq!(
            decide_wasapi_write(2880, buffer_frames, max_lead, 960),
            WasapiWriteDecision::WriteWholeFrame(960)
        );
        // Reaching max_lead drops the whole packet (reachable cap!).
        assert_eq!(
            decide_wasapi_write(max_lead, buffer_frames, max_lead, 960),
            WasapiWriteDecision::DropExcessWholeFrame
        );
        // If padding < max_lead yet remaining avail < 960 (e.g. smaller driver ring), drop whole
        // packet instead of truncating mid-waveform.
        assert_eq!(
            decide_wasapi_write(4000, buffer_frames, 4200, 960),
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

    #[cfg(windows)]
    #[test]
    fn inbox_mf_opus_decoder_decodes_rfc6716_stereo_frame() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .try_init();
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
        let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let mut dec = match win32::MfOpusDecoder::new(48_000, 2) {
            Ok(d) => d,
            Err(err)
                if err
                    .to_string()
                    .contains("no MF Opus audio decoder MFT installed") =>
            {
                // Headless Windows Server CI runners may omit inbox Web Media Extensions.
                eprintln!("skipping inbox MF Opus decode assertion: {err}");
                if co_ok {
                    unsafe { CoUninitialize() };
                }
                return;
            }
            Err(err) => {
                panic!("Windows MF Opus decoder initialization failed unexpectedly: {err:#}")
            }
        };
        // Standard RFC 6716 48kHz stereo 20ms CELT silence frame (3 bytes).
        let opus_silence: [u8; 3] = [0xFC, 0xFF, 0xFE];
        let mut out = Vec::new();
        let mut decoded_any = false;
        for _ in 0..4 {
            if dec.decode_packet(&opus_silence, &mut out) && !out.is_empty() {
                decoded_any = true;
                break;
            }
        }
        drop(dec);
        if co_ok {
            unsafe { CoUninitialize() };
        }
        assert!(
            decoded_any,
            "Expected inbox MF Opus decoder to decode 20ms stereo frames"
        );
        assert_eq!(
            out.len(),
            960 * 2,
            "Expected 960 stereo f32 frames (1920 samples) per 20ms Opus packet"
        );
    }
}
