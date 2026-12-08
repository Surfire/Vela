#![cfg_attr(not(target_os = "android"), allow(dead_code))]
//! Zero-GC Android NDK `AMediaCodec` hardware video decoder (`libmediandk.so` + `libandroid.so`).
//!
//! Dynamically loaded via `dlopen` / `dlsym` (zero extra Rust crate dependencies) so incoming
//! QUIC video payloads copy straight into native `AMediaCodec_getInputBuffer` memory and render
//! directly to `ANativeWindow` without ever allocating a JVM `byte[]` or triggering ART GC.

use vela_protocol::{VideoCodec, VideoFrameHeader};

/// Minimum input buffer size requested from `AMediaCodec` (2 MiB) so large complex desktop IDRs
/// never exceed the codec's default input buffer capacity and trigger keyframe loops.
pub(crate) const MIN_NDK_MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Configuration fingerprint for an active `AMediaCodec` instance; any change (including switching
/// between 8-bit 4:2:0, 10-bit Main10, and 4:4:4 profiles) triggers a clean codec reconfigure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecoderConfigKey {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub is_ten_bit: bool,
    pub is_chroma_444: bool,
}

impl DecoderConfigKey {
    pub(crate) fn from_header(header: VideoFrameHeader) -> Self {
        Self {
            codec: header.codec,
            width: header.width,
            height: header.height,
            is_ten_bit: header.is_ten_bit(),
            is_chroma_444: header.is_chroma_444(),
        }
    }
}

/// Computes `KEY_MAX_INPUT_SIZE` (`"max-input-size"`) for `AMediaFormat`: at least
/// `max(width * height, 2 MiB)`, clamped to `i32::MAX`.
pub(crate) fn compute_max_input_size(width: u16, height: u16) -> i32 {
    let pixels = (width as usize).saturating_mul(height as usize);
    pixels.max(MIN_NDK_MAX_INPUT_BYTES).min(i32::MAX as usize) as i32
}

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::{c_char, c_int, c_long, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use vela_protocol::{VideoCodec, VideoFrameHeader};

    use super::{DecoderConfigKey, compute_max_input_size};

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
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SubmitOutcome {
        /// Frame was copied directly into `AMediaCodec` input buffer and queued.
        Submitted,
        /// Decoder dropped an out-of-continuity P-frame or awaits an IDR; caller should request a keyframe.
        NeedsKeyframe,
        /// Decoder dropped a frame while already waiting for a recently requested IDR (throttled).
        DroppedAwaitingKeyframe,
        /// NDK codec configuration/runtime failed on this device; caller should detach and fall back to Kotlin.
        FallbackToJava,
    }

    struct ActiveCodec {
        codec: *mut AMediaCodec,
        config: DecoderConfigKey,
        drain_stop: Arc<AtomicBool>,
        drain_faulted: Arc<AtomicBool>,
        drain_thread: Option<JoinHandle<()>>,
    }

    impl ActiveCodec {
        fn shutdown(mut self, syms: &NdkSymbols) {
            self.drain_stop.store(true, Ordering::Release);
            if let Some(handle) = self.drain_thread.take() {
                let _ = handle.join();
            }
            unsafe {
                let _ = (syms.codec_stop)(self.codec);
                let _ = (syms.codec_delete)(self.codec);
            }
        }
    }

    /// Hardware `AMediaCodec` video decoder rendering directly to an Android `ANativeWindow`.
    pub struct NdkVideoDecoder {
        syms: &'static NdkSymbols,
        window: *mut ANativeWindow,
        active: Option<ActiveCodec>,
        last_submitted: Option<(u32, u32)>,
        awaiting_keyframe: bool,
        last_keyframe_req: Option<Instant>,
        consecutive_faults: u8,
    }

    // Safety: `NdkVideoDecoder` is only accessed through a `Mutex` on the JNI handle; the drain
    // thread only calls dequeue/releaseOutputBuffer and is joined before stop/delete/release.
    unsafe impl Send for NdkVideoDecoder {}

    impl NdkVideoDecoder {
        /// Acquires an `ANativeWindow` from a Java `android.view.Surface` and verifies NDK availability.
        /// Returns `None` if `libmediandk.so` / `libandroid.so` cannot be loaded or the surface is invalid.
        ///
        /// # Safety
        /// `jni_env` and `surface` must be valid JNI pointers for the current JNI call.
        pub unsafe fn attach(jni_env: *mut c_void, surface: *mut c_void) -> Option<Self> {
            if jni_env.is_null() || surface.is_null() {
                return None;
            }
            let syms = NdkSymbols::get()?;

            // Verify at least one hardware decoder type can be instantiated before claiming ownership.
            let probe = unsafe { (syms.codec_create_decoder_by_type)(c"video/hevc".as_ptr()) };
            if !probe.is_null() {
                unsafe {
                    let _ = (syms.codec_delete)(probe);
                }
            } else {
                let probe_avc =
                    unsafe { (syms.codec_create_decoder_by_type)(c"video/avc".as_ptr()) };
                if probe_avc.is_null() {
                    return None;
                }
                unsafe {
                    let _ = (syms.codec_delete)(probe_avc);
                }
            }

            let window = unsafe { (syms.window_from_surface)(jni_env, surface) };
            if window.is_null() {
                return None;
            }

            Some(Self {
                syms,
                window,
                active: None,
                last_submitted: None,
                awaiting_keyframe: true,
                last_keyframe_req: None,
                consecutive_faults: 0,
            })
        }

        fn request_keyframe_throttled(&mut self) -> SubmitOutcome {
            let now = Instant::now();
            let should_send = match self.last_keyframe_req {
                None => true,
                Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
            };
            if should_send {
                self.last_keyframe_req = Some(now);
                SubmitOutcome::NeedsKeyframe
            } else {
                SubmitOutcome::DroppedAwaitingKeyframe
            }
        }

        fn configure_codec(&mut self, cfg: DecoderConfigKey) -> bool {
            if let Some(prev) = self.active.take() {
                prev.shutdown(self.syms);
            }

            let mime = match cfg.codec {
                VideoCodec::Hevc => c"video/hevc",
                VideoCodec::H264 => c"video/avc",
            };

            let codec = unsafe { (self.syms.codec_create_decoder_by_type)(mime.as_ptr()) };
            if codec.is_null() {
                return false;
            }

            let configured = self.try_configure(codec, mime.as_ptr(), cfg, true)
                || self.try_configure(codec, mime.as_ptr(), cfg, false);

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
            let stop_flag = drain_stop.clone();
            let fault_flag = drain_faulted.clone();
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
                            let _ = unsafe {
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
                codec,
                config: cfg,
                drain_stop,
                drain_faulted,
                drain_thread,
            });
            self.last_submitted = None;
            true
        }

        fn try_configure(
            &self,
            codec: *mut AMediaCodec,
            mime: *const c_char,
            cfg: DecoderConfigKey,
            include_operating_rate: bool,
        ) -> bool {
            let fmt = unsafe { (self.syms.format_new)() };
            if fmt.is_null() {
                return false;
            }
            let max_input_size = compute_max_input_size(cfg.width, cfg.height);
            unsafe {
                (self.syms.format_set_string)(fmt, c"mime".as_ptr(), mime);
                (self.syms.format_set_int32)(fmt, c"width".as_ptr(), cfg.width as i32);
                (self.syms.format_set_int32)(fmt, c"height".as_ptr(), cfg.height as i32);
                (self.syms.format_set_int32)(fmt, c"max-input-size".as_ptr(), max_input_size);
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
                (self.syms.format_set_int32)(fmt, c"frame-rate".as_ptr(), 120);
                if include_operating_rate {
                    (self.syms.format_set_int32)(fmt, c"operating-rate".as_ptr(), 120);
                }
                (self.syms.format_set_int32)(fmt, c"priority".as_ptr(), 0);
                (self.syms.format_set_int32)(fmt, c"color-range".as_ptr(), 1);
                (self.syms.format_set_int32)(fmt, c"color-standard".as_ptr(), 1);
                (self.syms.format_set_int32)(fmt, c"color-transfer".as_ptr(), 3);
            }

            let status =
                unsafe { (self.syms.codec_configure)(codec, fmt, self.window, ptr::null_mut(), 0) };
            unsafe {
                let _ = (self.syms.format_delete)(fmt);
            }
            status == AMEDIA_OK
        }

        /// Submits one Annex-B video frame directly from QUIC payload memory into `AMediaCodec`.
        /// Enforces strict IPPP `(gop_id, frame_id)` continuity so corrupted P-frames are never fed.
        pub fn submit_frame(&mut self, header: VideoFrameHeader, payload: &[u8]) -> SubmitOutcome {
            if payload.is_empty() || header.width == 0 || header.height == 0 {
                return SubmitOutcome::DroppedAwaitingKeyframe;
            }

            // Detect fatal drain-thread exit so we never keep feeding a dead hardware codec.
            if self
                .active
                .as_ref()
                .is_some_and(|act| act.drain_faulted.load(Ordering::Acquire))
            {
                if let Some(dead) = self.active.take() {
                    dead.shutdown(self.syms);
                }
                self.last_submitted = None;
                self.awaiting_keyframe = true;
                self.consecutive_faults = self.consecutive_faults.saturating_add(1);
                if self.consecutive_faults >= 2 {
                    return SubmitOutcome::FallbackToJava;
                }
            }

            let target_cfg = DecoderConfigKey::from_header(header);
            let needs_reconfig = self
                .active
                .as_ref()
                .is_none_or(|act| act.config != target_cfg);

            if needs_reconfig {
                if !header.is_keyframe() {
                    self.awaiting_keyframe = true;
                    return self.request_keyframe_throttled();
                }
                if !self.configure_codec(target_cfg) {
                    return SubmitOutcome::FallbackToJava;
                }
                self.awaiting_keyframe = false;
            } else if header.is_keyframe() {
                self.awaiting_keyframe = false;
            } else {
                if self.awaiting_keyframe {
                    return self.request_keyframe_throttled();
                }
                let continuous = matches!(
                    self.last_submitted,
                    Some((prev_gop, prev_fid))
                        if header.gop_id == prev_gop && header.frame_id == prev_fid.wrapping_add(1)
                );
                if !continuous {
                    self.awaiting_keyframe = true;
                    return self.request_keyframe_throttled();
                }
            }

            let Some(active) = self.active.as_ref() else {
                return SubmitOutcome::FallbackToJava;
            };

            let in_idx = unsafe { (self.syms.codec_dequeue_input_buffer)(active.codec, 8_000) };
            if in_idx < 0 {
                if !header.is_keyframe() {
                    self.awaiting_keyframe = true;
                    return self.request_keyframe_throttled();
                }
                return SubmitOutcome::DroppedAwaitingKeyframe;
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
                return self.request_keyframe_throttled();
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
                self.awaiting_keyframe = true;
                return self.request_keyframe_throttled();
            }

            self.last_submitted = Some((header.gop_id, header.frame_id));
            self.consecutive_faults = 0;
            SubmitOutcome::Submitted
        }
    }

    impl Drop for NdkVideoDecoder {
        fn drop(&mut self) {
            if let Some(prev) = self.active.take() {
                prev.shutdown(self.syms);
            }
            if !self.window.is_null() {
                unsafe {
                    (self.syms.window_release)(self.window);
                }
                self.window = ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use imp::{NdkVideoDecoder, SubmitOutcome};

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::{VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT};

    #[test]
    fn decoder_config_key_tracks_ten_bit_and_chroma_444_flags() {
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
    }

    #[test]
    fn compute_max_input_size_respects_floor_and_resolution() {
        assert_eq!(compute_max_input_size(1280, 720), 2 * 1024 * 1024);
        assert_eq!(compute_max_input_size(2560, 1600), 2560 * 1600);
        assert_eq!(compute_max_input_size(3840, 2160), 3840 * 2160);
    }
}
