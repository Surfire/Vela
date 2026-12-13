//! WASAPI Loopback audio capture (`AUDCLNT_STREAMFLAGS_LOOPBACK`) streaming 48kHz stereo
//! 16-bit PCM (`AudioCodec::Pcm16`, 20ms packets = 960 frames = 3840 bytes) over Vela QUIC
//! with zero external `libopus` C build dependencies on MSVC.

use bytes::Bytes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use vela_protocol::{AudioCodec, AudioFrameHeader};

/// Standard Vela audio streaming parameters (48 kHz, stereo, 20ms = 960 frames).
pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u8 = 2;
pub const PACKET_FRAMES: usize = 960;
pub const PACKET_BYTES: usize = PACKET_FRAMES * (TARGET_CHANNELS as usize) * 2;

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

/// Accumulates PCM16 bytes and slices exact 20ms `AudioFrameHeader` + `Bytes` packets
/// with monotonic sample-clock PTS so bursts never emit duplicate timestamps.
pub struct AudioPacketizer {
    buf: Vec<u8>,
    seq: u32,
    sample_rate: u32,
    packet_bytes: usize,
    packet_duration_us: u64,
    next_pts_us: Option<u64>,
}

impl Default for AudioPacketizer {
    fn default() -> Self {
        Self::with_sample_rate(TARGET_SAMPLE_RATE)
    }
}

impl AudioPacketizer {
    pub fn with_sample_rate(sample_rate: u32) -> Self {
        let mut p = Self {
            buf: Vec::new(),
            seq: 0,
            sample_rate: TARGET_SAMPLE_RATE,
            packet_bytes: PACKET_BYTES,
            packet_duration_us: 20_000,
            next_pts_us: None,
        };
        p.reconfigure_sample_rate(sample_rate);
        p
    }

    /// Reconfigures the packetizer for a newly opened/reopened WASAPI endpoint while preserving
    /// strictly monotonic `seq` across default-output switches (preventing receiver jitter-buffer
    /// stale-packet drops), discarding leftover partial PCM from the old endpoint, and resyncing
    /// sample-clock PTS cleanly to the new stream.
    pub fn reconfigure_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        // 20ms stereo 16-bit PCM frame = (sr / 50) frames * 2 channels * 2 bytes.
        let frames_20ms = (sr as usize / 50).max(160);
        let packet_duration_us = ((frames_20ms as u64) * 1_000_000) / (sr as u64);
        self.buf.clear();
        self.sample_rate = sr;
        self.packet_bytes = frames_20ms * (TARGET_CHANNELS as usize) * 2;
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
            packets.push((header, Bytes::from(chunk)));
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
                    if let Err(err) = windows_impl::run_wasapi_loopback(&flag, on_packet) {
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
            let _ = (flag, on_packet);
        }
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
        AudioPacketizer, WasapiSampleFormat, classify_wasapi_sample_format, f32_to_stereo_pcm16_le,
        i16_to_stereo_pcm16_le, i32_to_stereo_pcm16_le,
    };
    use anyhow::{Context, Result};
    use bytes::Bytes;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use vela_protocol::AudioFrameHeader;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
        IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::core::GUID;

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

    pub fn run_wasapi_loopback<F>(running: &AtomicBool, on_packet: F) -> Result<()>
    where
        F: Fn(AudioFrameHeader, Bytes) + Send + 'static,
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
        let mut packetizer = AudioPacketizer::default();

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
            let mix = unsafe { *mix_ptr };
            let sample_rate = mix.nSamplesPerSec;
            let channels = (mix.nChannels as usize).max(1);
            let sample_format = detect_mix_sample_format(mix_ptr);

            // 100ms ring buffer in 100ns REFTIME units.
            let init_res = unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    1_000_000,
                    0,
                    mix_ptr,
                    None,
                )
            };
            unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
            if init_res.is_err() {
                sleep_interruptible(running, Duration::from_millis(250));
                continue;
            }

            let capture: IAudioCaptureClient = match unsafe { client.GetService() } {
                Ok(cap) => cap,
                Err(_) => {
                    sleep_interruptible(running, Duration::from_millis(250));
                    continue;
                }
            };
            if unsafe { client.Start() }.is_err() {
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
                    std::thread::sleep(Duration::from_millis(5));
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

                    let pts_us = started.elapsed().as_micros() as u64;
                    for (hdr, payload) in packetizer.push_and_drain(&scratch, pts_us) {
                        on_packet(hdr, payload);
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
}
