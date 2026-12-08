//! Zero-GC Android NDK `AMediaCodec` hardware video decoder (`libmediandk.so` + `libandroid.so`).
//!
//! Dynamically loaded via `dlopen` / `dlsym` (zero extra Rust crate dependencies) so incoming
//! QUIC video payloads copy straight into native `AMediaCodec_getInputBuffer` memory and render
//! directly to `ANativeWindow` without ever allocating a JVM `byte[]` or triggering ART GC.

use std::ffi::{c_char, c_int, c_long, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vela_protocol::{VideoCodec, VideoFrameHeader};

const RTLD_NOW: c_int = 2;
const AMEDIA_OK: i32 = 0;
const AMEDIACODEC_BUFFER_FLAG_KEY_FRAME: u32 = 1;
const AMEDIACODEC_INFO_TRY_AGAIN_LATER: isize = -1;
const AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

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
                    codec_get_input_buffer: load_sym(libmediandk, b"AMediaCodec_getInputBuffer\0")?,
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
    /// NDK codec configuration failed on this device; caller should detach and fall back to Kotlin.
    FallbackToJava,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DecoderConfigKey {
    codec: VideoCodec,
    width: u16,
    height: u16,
}

struct ActiveCodec {
    codec: *mut AMediaCodec,
    config: DecoderConfigKey,
    drain_stop: Arc<AtomicBool>,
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
            let probe_avc = unsafe { (syms.codec_create_decoder_by_type)(c"video/avc".as_ptr()) };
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
        let stop_flag = drain_stop.clone();
        let syms = self.syms;
        let codec_addr = codec as usize;

        let drain_thread = std::thread::Builder::new()
            .name("vela-ndk-drain".into())
            .spawn(move || {
                let codec_ptr = codec_addr as *mut AMediaCodec;
                let mut info = AMediaCodecBufferInfo::default();
                while !stop_flag.load(Ordering::Acquire) {
                    let idx =
                        unsafe { (syms.codec_dequeue_output_buffer)(codec_ptr, &mut info, 4_000) };
                    if idx >= 0 {
                        let _ = unsafe {
                            (syms.codec_release_output_buffer)(codec_ptr, idx as usize, true)
                        };
                    } else if idx == AMEDIACODEC_INFO_TRY_AGAIN_LATER
                        || idx == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED
                        || idx == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED
                    {
                        continue;
                    } else {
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
        unsafe {
            (self.syms.format_set_string)(fmt, c"mime".as_ptr(), mime);
            (self.syms.format_set_int32)(fmt, c"width".as_ptr(), cfg.width as i32);
            (self.syms.format_set_int32)(fmt, c"height".as_ptr(), cfg.height as i32);
            (self.syms.format_set_int32)(fmt, c"low-latency".as_ptr(), 1);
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

        let target_cfg = DecoderConfigKey {
            codec: header.codec,
            width: header.width,
            height: header.height,
        };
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
        let dst =
            unsafe { (self.syms.codec_get_input_buffer)(active.codec, in_idx as usize, &mut cap) };
        if dst.is_null() || payload.len() > cap {
            unsafe {
                let _ =
                    (self.syms.codec_queue_input_buffer)(active.codec, in_idx as usize, 0, 0, 0, 0);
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
                header.pts_us,
                flags,
            )
        };
        if status != AMEDIA_OK {
            self.awaiting_keyframe = true;
            return self.request_keyframe_throttled();
        }

        self.last_submitted = Some((header.gop_id, header.frame_id));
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
