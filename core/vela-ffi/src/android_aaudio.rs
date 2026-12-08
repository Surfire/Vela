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

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU64, AtomicUsize, Ordering};

/// Power-of-two PCM16 ring capacity (16,384 samples = 8,192 stereo frames ≈ 170ms @ 48kHz, 32 KiB).
pub(crate) const PCM16_RING_CAPACITY: usize = 16_384;
const PCM16_RING_MASK: usize = PCM16_RING_CAPACITY - 1;
const MAX_CHANNELS: usize = 2;
/// Short linear ramp (~0.67ms @ 48kHz) applied on underrun/mute to avoid audible step clicks.
const UNDERRUN_FADE_FRAMES: usize = 32;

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

    #[cfg(test)]
    pub(crate) fn available_read(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r).min(PCM16_RING_CAPACITY)
    }

    /// Producer-only batch push (non-blocking), aligned down to whole frames of `frame_stride` samples
    /// so stereo L/R channel phase can never drift even on malformed odd counts or partial ring space.
    pub(crate) fn push_aligned(&self, src: &[i16], frame_stride: usize) -> usize {
        let stride = frame_stride.max(1);
        if src.len() < stride {
            return 0;
        }
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = PCM16_RING_CAPACITY.saturating_sub(used);
        let to_write = (src.len().min(free) / stride) * stride;
        for (i, &sample) in src.iter().take(to_write).enumerate() {
            self.buf[w.wrapping_add(i) & PCM16_RING_MASK].store(sample, Ordering::Relaxed);
        }
        if to_write > 0 {
            self.write_pos
                .store(w.wrapping_add(to_write), Ordering::Release);
        }
        to_write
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

/// Shared state accessed concurrently by JNI producer calls and the real-time AAudio callback.
pub(crate) struct AaudioSharedState {
    pub(crate) ring: Pcm16SpscRing,
    /// Serializes JNI producer calls only; NEVER touched by the real-time AAudio callback thread.
    pub(crate) producer_lock: Mutex<()>,
    pub(crate) channels: usize,
    pub(crate) muted: AtomicBool,
    pub(crate) disconnected: AtomicBool,
    pub(crate) stopped: AtomicBool,
    pub(crate) underrun_callbacks: AtomicU64,
    last_samples: [AtomicI16; MAX_CHANNELS],
}

impl AaudioSharedState {
    pub(crate) fn new(channels: usize) -> Self {
        Self {
            ring: Pcm16SpscRing::new(),
            producer_lock: Mutex::new(()),
            channels: channels.clamp(1, MAX_CHANNELS),
            muted: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            underrun_callbacks: AtomicU64::new(0),
            last_samples: [AtomicI16::new(0), AtomicI16::new(0)],
        }
    }

    /// Non-blocking producer write from JNI, aligned to whole `self.channels` frames so an odd
    /// stereo sample count can never desync L/R phase. Returns samples written, or `-1` if closed.
    pub(crate) fn write_pcm16(&self, pcm: &[i16]) -> i32 {
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return -1;
        }
        let _guard = self.producer_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return -1;
        }
        let written = self.ring.push_aligned(pcm, self.channels);
        written.min(i32::MAX as usize) as i32
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    pub(crate) fn mark_disconnected(&self) {
        self.disconnected.store(true, Ordering::Release);
    }

    /// Pure real-time callback renderer (lock-free, allocation-free, panic-free).
    /// Returns `true` to continue streaming, `false` to stop.
    pub(crate) fn render_callback_buffer(&self, dst: &mut [i16]) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            dst.fill(0);
            return false;
        }
        let ch = self.channels.clamp(1, MAX_CHANNELS);
        let total_frames = dst.len() / ch;
        let usable_samples = total_frames * ch;
        if usable_samples == 0 {
            dst.fill(0);
            return true;
        }

        if self.muted.load(Ordering::Acquire) {
            // Drain incoming audio in real time so unmuting never replays stale queued audio.
            let _ = self.ring.skip(usable_samples);
            self.fade_to_silence(&mut dst[..usable_samples], ch);
            for slot in &mut dst[usable_samples..] {
                *slot = 0;
            }
            return true;
        }

        let got = self.ring.pop_slice(&mut dst[..usable_samples]);
        let full_frames = got / ch;
        let valid_samples = full_frames * ch;

        if valid_samples >= ch {
            let last_frame_base = valid_samples - ch;
            for c in 0..ch {
                self.last_samples[c].store(dst[last_frame_base + c], Ordering::Relaxed);
            }
        }

        if valid_samples < usable_samples {
            self.underrun_callbacks.fetch_add(1, Ordering::Relaxed);
            self.fade_to_silence(&mut dst[valid_samples..usable_samples], ch);
        }
        for slot in &mut dst[usable_samples..] {
            *slot = 0;
        }
        true
    }

    fn fade_to_silence(&self, tail: &mut [i16], ch: usize) {
        let frames = tail.len() / ch;
        if frames == 0 {
            tail.fill(0);
            return;
        }
        let mut starts = [0i32; MAX_CHANNELS];
        let mut any_nonzero = false;
        for (c, start) in starts.iter_mut().take(ch).enumerate() {
            let v = self.last_samples[c].load(Ordering::Relaxed) as i32;
            *start = v;
            if v != 0 {
                any_nonzero = true;
            }
        }
        if !any_nonzero {
            tail.fill(0);
            return;
        }
        let fade_frames = frames.min(UNDERRUN_FADE_FRAMES);
        for f in 0..fade_frames {
            // Strictly decays toward 0; last ramp frame approaches 0 smoothly.
            let rem = (fade_frames - 1 - f) as i32;
            let denom = fade_frames as i32;
            let base = f * ch;
            for (c, &start) in starts.iter().take(ch).enumerate() {
                tail[base + c] = ((start * rem) / denom) as i16;
            }
        }
        for slot in &mut tail[fade_frames * ch..] {
            *slot = 0;
        }
        for c in 0..ch {
            self.last_samples[c].store(0, Ordering::Relaxed);
        }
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
    const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_USAGE_MEDIA: i32 = 1;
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
        stream_get_frames_per_burst: Option<FnStreamGetInt>,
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
                stream_get_frames_per_burst: load_sym(lib, b"AAudioStream_getFramesPerBurst\0"),
                stream_set_buffer_size_in_frames: load_sym(
                    lib,
                    b"AAudioStream_setBufferSizeInFrames\0",
                ),
            })
        })
        .as_ref()
    }

    unsafe extern "C" fn aaudio_data_cb(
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

            // Try low-latency EXCLUSIVE mode first; fall back cleanly to SHARED mode if rejected.
            // Allocate a fresh `AaudioSharedState` per attempt so an error callback fired during a
            // failed EXCLUSIVE open/start can NEVER poison the fallback SHARED stream's state.
            for sharing_mode in [AAUDIO_SHARING_MODE_EXCLUSIVE, AAUDIO_SHARING_MODE_SHARED] {
                let shared = Arc::new(AaudioSharedState::new(channels as usize));
                if let Some(res) =
                    Self::try_open_mode(syms, &shared, sample_rate, channels, sharing_mode)
                {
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
        ) -> Option<StreamResource> {
            let mut builder: *mut AAudioStreamBuilder = ptr::null_mut();
            if unsafe { (syms.create_builder)(&mut builder) } != AAUDIO_OK || builder.is_null() {
                return None;
            }

            let raw_user_data = Arc::into_raw(shared.clone());
            unsafe {
                (syms.builder_set_direction)(builder, AAUDIO_DIRECTION_OUTPUT);
                (syms.builder_set_sample_rate)(builder, sample_rate);
                (syms.builder_set_channel_count)(builder, channels);
                (syms.builder_set_format)(builder, AAUDIO_FORMAT_PCM_I16);
                (syms.builder_set_sharing_mode)(builder, sharing_mode);
                (syms.builder_set_performance_mode)(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
                if let Some(set_usage) = syms.builder_set_usage {
                    set_usage(builder, AAUDIO_USAGE_MEDIA);
                }
                (syms.builder_set_data_callback)(
                    builder,
                    aaudio_data_cb,
                    raw_user_data as *mut c_void,
                );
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

            // Confirm the opened hardware stream actually uses PCM_I16 and our exact channel count.
            let actual_fmt = unsafe { (syms.stream_get_format)(stream) };
            let actual_ch = unsafe { (syms.stream_get_channel_count)(stream) };
            if actual_fmt != AAUDIO_FORMAT_PCM_I16 || actual_ch != channels {
                unsafe {
                    (syms.stream_close)(stream);
                    drop(Arc::from_raw(raw_user_data));
                }
                return None;
            }

            // Tune buffer size to 2 hardware bursts for low latency without starving the HAL.
            if let (Some(get_burst), Some(set_buf)) = (
                syms.stream_get_frames_per_burst,
                syms.stream_set_buffer_size_in_frames,
            ) {
                let burst = unsafe { get_burst(stream) };
                if burst > 0 {
                    let _ = unsafe { set_buf(stream, burst.saturating_mul(2)) };
                }
            }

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

        pub(crate) fn set_muted(&self, muted: bool) {
            self.shared.set_muted(muted);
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

        // Overflow write is cleanly clamped to capacity without overwriting unread data
        let huge = vec![42i16; PCM16_RING_CAPACITY + 128];
        assert_eq!(ring.push_slice(&huge), PCM16_RING_CAPACITY);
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
}
