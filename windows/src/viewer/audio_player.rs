//! Low-latency Windows WASAPI stereo audio player supporting BOTH `AudioCodec::Pcm16`
//! (Windows hosts) AND `AudioCodec::Opus` (macOS hosts via inbox Windows 10/11 Media Foundation
//! `MSOpusDecoder.dll` / `MFAudioFormat_Opus` MFT — zero external C library required!).
//!
//! Enforces a strict `<= 140ms` latency ceiling so audio never drifts behind live 60/120Hz video.

use bytes::Bytes;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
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

/// Decodes one incoming remote audio packet (`Pcm16` or `Opus`) into interleaved stereo `f32`.
/// Useful both for live playback and `--probe-viewer` real macOS/Windows audio verification.
#[cfg(windows)]
pub struct WindowsAudioDecoder {
    opus_mft: Option<win32::MfOpusDecoder>,
    opus_init_attempted: bool,
}

#[cfg(windows)]
impl WindowsAudioDecoder {
    pub fn new() -> Self {
        Self {
            opus_mft: None,
            opus_init_attempted: false,
        }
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
            AudioCodec::Opus => {
                let rate = if header.sample_rate > 0 {
                    header.sample_rate
                } else {
                    48_000
                };
                let ch = header.channels.clamp(1, 2);
                if self.opus_mft.is_none() && !self.opus_init_attempted {
                    self.opus_init_attempted = true;
                    match win32::MfOpusDecoder::new(rate, ch) {
                        Ok(dec) => self.opus_mft = Some(dec),
                        Err(err) => {
                            tracing::warn!(
                                "Inbox MF Opus decoder unavailable (Opus audio muted): {err:#}"
                            );
                        }
                    }
                }
                if let Some(ref mut dec) = self.opus_mft {
                    dec.decode_packet(payload, out)
                } else {
                    false
                }
            }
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

/// Bounded-latency Windows WASAPI audio playback controller for Desktop Viewer.
pub struct ViewerAudioPlayer {
    enabled: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    tx: Mutex<Option<std::sync::mpsc::SyncSender<QueuedAudioFrame>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for ViewerAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewerAudioPlayer {
    const MAX_QUEUED_PACKETS: usize = 7; // 7 * 20ms = 140ms hard latency cap

    pub fn new() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            tx: Mutex::new(None),
            thread: Mutex::new(None),
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn start(&self) {
        self.enabled.store(true, Ordering::SeqCst);
        let mut guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return;
        }
        self.stop.store(false, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::sync_channel::<QueuedAudioFrame>(Self::MAX_QUEUED_PACKETS);
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

        let stop = Arc::clone(&self.stop);
        let enabled = Arc::clone(&self.enabled);
        let muted = Arc::clone(&self.muted);
        let handle = std::thread::Builder::new()
            .name("vela-viewer-wasapi".to_string())
            .spawn(move || {
                #[cfg(windows)]
                win32::run_wasapi_render_loop(rx, stop, enabled, muted);
                #[cfg(not(windows))]
                {
                    let _ = (rx, stop, enabled, muted);
                }
            })
            .ok();
        *guard = handle;
    }

    pub fn stop(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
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
        if let Ok(guard) = self.tx.lock()
            && let Some(ref tx) = *guard
        {
            // Bounded non-blocking enqueue: drop excess packet if audio hardware backs up past 140ms.
            let _ = tx.try_send(QueuedAudioFrame { header, payload });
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
    use super::{MfResourceScope, QueuedAudioFrame, WindowsAudioDecoder, resample_stereo_f32};
    use crate::audio::{WasapiSampleFormat, classify_wasapi_sample_format};
    use anyhow::{Context, Result, anyhow};
    use std::mem::ManuallyDrop;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    };
    use std::time::Duration;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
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

    pub fn run_wasapi_render_loop(
        rx: Receiver<QueuedAudioFrame>,
        stop: Arc<AtomicBool>,
        enabled: Arc<AtomicBool>,
        muted: Arc<AtomicBool>,
    ) {
        let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let _ = run_wasapi_render_inner(rx, stop, enabled, muted);
        if co_ok {
            unsafe { CoUninitialize() };
        }
    }

    fn run_wasapi_render_inner(
        rx: Receiver<QueuedAudioFrame>,
        stop: Arc<AtomicBool>,
        enabled: Arc<AtomicBool>,
        muted: Arc<AtomicBool>,
    ) -> Result<()> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }?;
        let mix_ptr = unsafe { client.GetMixFormat() }?;
        let mix = unsafe { *mix_ptr };
        let out_rate = mix.nSamplesPerSec.max(8_000);
        let out_channels = usize::from(mix.nChannels.max(1));
        let sample_fmt = detect_mix_format(mix_ptr);
        if sample_fmt == WasapiSampleFormat::Unsupported {
            unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
            anyhow::bail!("unsupported WASAPI mix format");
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
        init_res.context("WASAPI IAudioClient::Initialize failed")?;

        let buffer_frames = unsafe { client.GetBufferSize() }?;
        let render: IAudioRenderClient = unsafe { client.GetService() }?;
        unsafe { client.Start() }?;

        let mut decoder = WindowsAudioDecoder::new();
        let mut decoded = Vec::<f32>::with_capacity(4096);
        let mut resampled = Vec::<f32>::with_capacity(4096);
        let max_lead_frames = ((u64::from(out_rate) * 120) / 1000) as u32;

        while !stop.load(Ordering::Relaxed) {
            let pkt = match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(p) => p,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if !enabled.load(Ordering::Relaxed) || muted.load(Ordering::Relaxed) {
                continue;
            }
            if !decoder.decode_to_stereo_f32(&pkt.header, &pkt.payload, &mut decoded) {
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

            let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(0);
            if padding >= max_lead_frames {
                // Hard latency cap: drop excess packet rather than accumulating audio drift.
                continue;
            }
            let avail = buffer_frames.saturating_sub(padding) as usize;
            let write_frames = frames.min(avail);
            if write_frames == 0 {
                continue;
            }
            if let Ok(dst) = unsafe { render.GetBuffer(write_frames as u32) } {
                write_stereo_to_wasapi(
                    dst,
                    &resampled[..write_frames * 2],
                    out_channels,
                    sample_fmt,
                );
                unsafe {
                    let _ = render.ReleaseBuffer(write_frames as u32, 0);
                }
            }
        }

        unsafe {
            let _ = client.Stop();
        }
        Ok(())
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
