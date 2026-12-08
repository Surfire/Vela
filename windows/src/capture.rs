//! Windows.Graphics.Capture (WGC) + D3D11 GPU VideoProcessor NV12/P010 + Media Foundation
//! hardware H.264/HEVC capture pipeline (supporting both Async HW MFTs such as NVENC/AMF/QSV
//! and synchronous MFT fallback) outputting low-latency BT.709 Full-Range Annex-B frames,
//! 250ms idle lossless 4:4:4 PNG still overlays, and GDI fallback for `WinSta0\Winlogon`.

#[path = "still_frame.rs"]
pub mod still_frame;

pub use still_frame::{EncodedStillFrame, StillFrameDebouncer, encode_bgra_to_png};

use anyhow::Result;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use vela_protocol::{
    VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT, VideoCodec, VideoFrameHeader,
};

/// Requested video color depth & chroma subsampling mode (wire-compatible with macOS Vela).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoColorMode {
    #[default]
    Auto,
    Sdr8Bit420,
    Hdr10Bit420,
    Chroma444,
}

impl VideoColorMode {
    /// Parses the wire `VideoQualityControl.color_mode` string into a [`VideoColorMode`].
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Self::Auto,
            "10bit_420" | "10bit" | "hdr10" | "p010" => Self::Hdr10Bit420,
            "444" | "chroma444" | "4:4:4" => Self::Chroma444,
            _ => Self::Sdr8Bit420,
        }
    }

    /// Returns the canonical wire representation matching macOS `VelaVideoColorMode`.
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sdr8Bit420 => "8bit_420",
            Self::Hdr10Bit420 => "10bit_420",
            Self::Chroma444 => "444",
        }
    }
}

/// Number of D3D11 NV12/P010 output textures cycled in `GpuYuvConverter` so pipelined Async HW
/// MFT encoders (NVENC/AMF/QSV) never read a surface while the next frame is blitting into it.
pub const YUV_RING_SLOTS: usize = 3;

/// Returns `true` when an acquired DXGI Desktop Duplication frame represents a desktop image
/// update that should be converted and encoded.
///
/// When `hide_cursor == true` (client renders its own 120Hz cursor overlay), pointer-only updates
/// (`accumulated_frames == 0 && last_present_time == 0`) carry zero desktop pixel changes and are
/// skipped cleanly so we never double-draw a software cursor or waste encoder bandwidth.
pub fn dxgi_should_process_frame(
    accumulated_frames: u32,
    last_present_time: i64,
    has_previous_frame: bool,
    hide_cursor: bool,
) -> bool {
    if !has_previous_frame {
        return true;
    }
    if hide_cursor && accumulated_frames == 0 && last_present_time == 0 {
        return false;
    }
    accumulated_frames > 0 || last_present_time > 0
}

/// Computes the deterministic next wait slice toward `next_deadline`, advancing `next_deadline`
/// cleanly without cumulative drift at 120Hz (`8.33ms` budget) while capping each wait to `8ms`
/// so stop/keyframe signals remain responsive.
pub fn compute_next_frame_wait(
    now: std::time::Instant,
    next_deadline: &mut std::time::Instant,
    frame_budget: std::time::Duration,
) -> Option<std::time::Duration> {
    if now >= *next_deadline {
        *next_deadline = now + frame_budget;
        return None;
    }
    let remain = *next_deadline - now;
    Some(remain.min(std::time::Duration::from_millis(8)))
}

/// Reusable high-resolution frame pacer backed by Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
/// on Windows (achieving sub-ms deterministic 8.33ms 120Hz pacing without OS 15.6ms tick jitter)
/// and `std::thread::sleep` on non-Windows.
pub struct HighResPacer {
    #[cfg(windows)]
    timer: Option<windows::Win32::Foundation::HANDLE>,
}

impl Default for HighResPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl HighResPacer {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
            };
            use windows::core::PCWSTR;
            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            }
            .ok();
            Self { timer }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    pub fn wait(&self, duration: std::time::Duration) {
        if duration.is_zero() {
            return;
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                INFINITE, SetWaitableTimer, WaitForSingleObject,
            };
            if let Some(handle) = self.timer {
                // Relative negative due time in 100ns intervals.
                let ticks_100ns = -((duration.as_nanos() / 100).max(1) as i64);
                if unsafe { SetWaitableTimer(handle, &ticks_100ns, 0, None, None, false) }.is_ok() {
                    unsafe {
                        let _ = WaitForSingleObject(handle, INFINITE);
                    }
                    return;
                }
            }
        }
        std::thread::sleep(duration);
    }
}

#[cfg(windows)]
impl Drop for HighResPacer {
    fn drop(&mut self) {
        if let Some(handle) = self.timer.take()
            && !handle.is_invalid()
        {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
        }
    }
}

/// Optional extended capture parameters (color profile & exact Windows display device targeting)
/// kept separate from [`CaptureConfig`] for backwards-compatible struct initialization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureExtras {
    pub color_mode: VideoColorMode,
    /// Exact Windows display device name (e.g. `r"\\.\DISPLAY2"`) to bind WGC directly instead of
    /// guessing by primary/virtual preference. Falls back cleanly if the device is absent.
    pub target_device_name: Option<String>,
}

/// Returns `true` when 10-bit `P010` HEVC Main10 encoding should be attempted.
pub fn wants_p010_hevc(codec: VideoCodec, color_mode: VideoColorMode) -> bool {
    codec == VideoCodec::Hevc && color_mode == VideoColorMode::Hdr10Bit420
}

/// Tags v0.3 color-depth / chroma flags (`VIDEO_FLAG_TEN_BIT`, `VIDEO_FLAG_CHROMA_444`) on a
/// [`VideoFrameHeader`] without disturbing keyframe/disposable bits.
pub fn apply_video_color_flags(
    header: &mut VideoFrameHeader,
    is_ten_bit: bool,
    is_chroma_444: bool,
) {
    if is_ten_bit {
        header.flags |= VIDEO_FLAG_TEN_BIT;
    }
    if is_chroma_444 {
        header.flags |= VIDEO_FLAG_CHROMA_444;
    }
}

/// Video capture & encoder configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureConfig {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub prefer_virtual_display: bool,
    pub hide_cursor: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            width: 2560,
            height: 1600,
            fps: 60,
            bitrate_kbps: 20_000,
            codec: VideoCodec::Hevc,
            prefer_virtual_display: true,
            hide_cursor: false,
        }
    }
}

/// Shared lock-free runtime control handle passed between `SessionController` and the capture loop.
#[derive(Debug)]
pub struct CaptureControl {
    stop: AtomicBool,
    target_fps: AtomicU32,
    target_bitrate_kbps: AtomicU32,
    force_keyframe_gen: AtomicU64,
    hide_cursor: AtomicBool,
}

impl CaptureControl {
    pub fn new(initial_fps: u8, initial_bitrate_kbps: u32, hide_cursor: bool) -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            target_fps: AtomicU32::new(u32::from(initial_fps.clamp(15, 120))),
            target_bitrate_kbps: AtomicU32::new(initial_bitrate_kbps.clamp(2_000, 50_000)),
            force_keyframe_gen: AtomicU64::new(1), // Force immediate IDR on first frame
            hide_cursor: AtomicBool::new(hide_cursor),
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn set_target_fps(&self, fps: u8) {
        self.target_fps
            .store(u32::from(fps.clamp(15, 120)), Ordering::Relaxed);
    }

    pub fn target_fps(&self) -> u32 {
        self.target_fps.load(Ordering::Relaxed).clamp(15, 120)
    }

    pub fn set_target_bitrate_kbps(&self, kbps: u32) {
        self.target_bitrate_kbps
            .store(kbps.clamp(2_000, 50_000), Ordering::Relaxed);
    }

    pub fn target_bitrate_kbps(&self) -> u32 {
        self.target_bitrate_kbps
            .load(Ordering::Relaxed)
            .clamp(2_000, 50_000)
    }

    pub fn request_keyframe(&self) {
        self.force_keyframe_gen.fetch_add(1, Ordering::AcqRel);
    }

    pub fn keyframe_generation(&self) -> u64 {
        self.force_keyframe_gen.load(Ordering::Acquire)
    }

    pub fn set_hide_cursor(&self, hide: bool) {
        self.hide_cursor.store(hide, Ordering::Relaxed);
    }

    pub fn hide_cursor(&self) -> bool {
        self.hide_cursor.load(Ordering::Relaxed)
    }
}

/// Runtime capability & fallback summary for diagnostics / headless CI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureBackendStatus {
    pub wgc_available: bool,
    pub mf_hardware_encoder: bool,
    pub active_codec: VideoCodec,
    pub fallback_reason: Option<String>,
}

/// Encoded video access unit ready for `VelaSession::send_video_frame`.
#[derive(Clone, Debug)]
pub struct EncodedVideoFrame {
    pub header: VideoFrameHeader,
    pub payload: Bytes,
}

/// Computes aspect-preserving even encode dimensions from the physical/virtual monitor size and
/// the client's requested viewport dimensions. Never upscales beyond the monitor; caps 4K physical
/// monitors cleanly to the client's long edge (default 2560 when unspecified) so mobile decoders
/// stay comfortably inside 60–120fps budgets while keeping `[0.0, 1.0]` pointer mapping exact.
pub fn compute_encode_dimensions(
    monitor_w: u16,
    monitor_h: u16,
    client_req_w: u16,
    client_req_h: u16,
) -> (u16, u16) {
    let mw = u32::from(monitor_w.max(2)) & !1;
    let mh = u32::from(monitor_h.max(2)) & !1;
    let cap_long = if client_req_w == 0 && client_req_h == 0 {
        2560u32
    } else {
        u32::from(client_req_w.max(client_req_h)).clamp(1280, 3840)
    };
    let mon_long = mw.max(mh);
    if mon_long <= cap_long {
        return (mw as u16, mh as u16);
    }
    let scale = f64::from(cap_long) / f64::from(mon_long);
    let ew = (((f64::from(mw) * scale).round() as u32) & !1).max(2);
    let eh = (((f64::from(mh) * scale).round() as u32) & !1).max(2);
    (
        ew.min(u32::from(u16::MAX)) as u16,
        eh.min(u32::from(u16::MAX)) as u16,
    )
}

/// Converts a top-down BGRA8 frame into NV12 using BT.709 Full-Range (`[0, 255]`) coefficients.
/// Used only as a CPU fallback on headless VMs/WARP where D3D11 GPU VideoProcessor is unavailable.
pub fn bgra_to_nv12_bt709_full(
    bgra: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    out: &mut Vec<u8>,
) {
    let w = width & !1;
    let h = height & !1;
    if w == 0 || h == 0 || stride < w * 4 || bgra.len() < stride * h {
        out.clear();
        return;
    }

    let y_size = w * h;
    let uv_size = w * (h / 2);
    out.resize(y_size + uv_size, 0);
    let (y_plane, uv_plane) = out.split_at_mut(y_size);

    for row in 0..h {
        let src_row = &bgra[row * stride..row * stride + w * 4];
        let y_row = &mut y_plane[row * w..(row + 1) * w];
        for (col, y_cell) in y_row.iter_mut().enumerate().take(w) {
            let px = col * 4;
            let b = i32::from(src_row[px]);
            let g = i32::from(src_row[px + 1]);
            let r = i32::from(src_row[px + 2]);
            let y = ((54 * r + 183 * g + 18 * b + 128) >> 8).clamp(0, 255);
            *y_cell = y as u8;
        }
    }

    for row in (0..h).step_by(2) {
        let row0 = &bgra[row * stride..row * stride + w * 4];
        let row1 = &bgra[(row + 1) * stride..(row + 1) * stride + w * 4];
        let uv_row = &mut uv_plane[(row / 2) * w..(row / 2 + 1) * w];
        for col in (0..w).step_by(2) {
            let p0 = col * 4;
            let p1 = (col + 1) * 4;
            let b = (i32::from(row0[p0])
                + i32::from(row0[p1])
                + i32::from(row1[p0])
                + i32::from(row1[p1])
                + 2)
                >> 2;
            let g = (i32::from(row0[p0 + 1])
                + i32::from(row0[p1 + 1])
                + i32::from(row1[p0 + 1])
                + i32::from(row1[p1 + 1])
                + 2)
                >> 2;
            let r = (i32::from(row0[p0 + 2])
                + i32::from(row0[p1 + 2])
                + i32::from(row1[p0 + 2])
                + i32::from(row1[p1 + 2])
                + 2)
                >> 2;
            let cb = (((-29 * r - 99 * g + 128 * b + 128) >> 8) + 128).clamp(0, 255);
            let cr = (((128 * r - 116 * g - 12 * b + 128) >> 8) + 128).clamp(0, 255);
            uv_row[col] = cb as u8;
            uv_row[col + 1] = cr as u8;
        }
    }
}

/// Scans an Annex-B elementary stream buffer for an IDR / IRAP keyframe NAL unit.
pub fn is_annexb_keyframe(codec: VideoCodec, data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 <= data.len() {
        let nal_start = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            i + 3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            i + 4
        } else {
            i += 1;
            continue;
        };

        if nal_start < data.len() {
            let b = data[nal_start];
            match codec {
                VideoCodec::H264 => {
                    if (b & 0x1F) == 5 {
                        return true;
                    }
                }
                VideoCodec::Hevc => {
                    let nal_type = (b >> 1) & 0x3F;
                    if (19..=21).contains(&nal_type) {
                        return true;
                    }
                }
            }
        }
        i = nal_start + 1;
    }
    false
}

/// Builds a `VideoFrameHeader` while tracking GOP epoch transitions cleanly.
pub fn make_video_header(
    gop_id: &mut u32,
    frame_id: &mut u32,
    pts_us: u64,
    width: u16,
    height: u16,
    codec: VideoCodec,
    annexb: &[u8],
) -> VideoFrameHeader {
    let keyframe = is_annexb_keyframe(codec, annexb);
    if keyframe {
        *gop_id = gop_id.wrapping_add(1).max(1);
    }
    *frame_id = frame_id.wrapping_add(1);
    VideoFrameHeader {
        gop_id: (*gop_id).max(1),
        frame_id: *frame_id,
        pts_us,
        width,
        height,
        codec,
        flags: if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
    }
}

/// Probes whether WGC + Media Foundation hardware encoding is available on this host.
pub fn probe_capture_backend(prefer_codec: VideoCodec) -> CaptureBackendStatus {
    #[cfg(windows)]
    {
        windows_impl::probe_capture_backend_win32(prefer_codec)
    }
    #[cfg(not(windows))]
    {
        CaptureBackendStatus {
            wgc_available: false,
            mf_hardware_encoder: false,
            active_codec: prefer_codec,
            fallback_reason: Some("WGC/Media Foundation is only available on Windows".to_string()),
        }
    }
}

/// Exercises the full D3D11 GPU VideoProcessor (BGRA8 -> BT.709 Full-Range NV12) + DXGI Device
/// Manager zero-copy + Media Foundation Async/Sync hardware encoder pipeline using a synthetic
/// GPU test texture, independent of monitor/RDP session attachment.
pub fn probe_gpu_encoder_pipeline(
    prefer_codec: VideoCodec,
    width: u16,
    height: u16,
    fps: u8,
    frame_count: u32,
) -> Result<String> {
    #[cfg(windows)]
    {
        windows_impl::probe_gpu_encoder_win32(prefer_codec, width, height, fps, frame_count)
    }
    #[cfg(not(windows))]
    {
        let _ = (prefer_codec, width, height, fps, frame_count);
        anyhow::bail!("GPU encoder probe is only supported on Windows")
    }
}

/// Captures the thread's active desktop via GDI (`GetDC(None)` + `BitBlt(SRCCOPY | CAPTUREBLT)` +
/// top-down 32bpp `GetDIBits`) as `(width, height, bgra_bytes)` with opaque alpha (`255`).
///
/// Intended as a Winlogon / Secure Desktop fallback when WGC is unavailable (e.g. Windows lock
/// screen under the `SYSTEM` service after switching the thread desktop to `WinSta0\Winlogon`).
pub fn capture_gdi_desktop_bgra() -> Result<(u16, u16, Vec<u8>)> {
    #[cfg(windows)]
    {
        windows_impl::capture_gdi_desktop_bgra_win32()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("GDI desktop capture is only available on Windows")
    }
}

/// Captures the thread's active desktop via GDI and encodes a lossless crisp PNG [`EncodedStillFrame`]
/// (`<= 2560` long edge, `<= 6 MiB` payload guard) for smooth 5–10 FPS Winlogon lock-screen streaming.
pub fn capture_gdi_still_frame(gop_id: u32, frame_id: u32) -> Result<EncodedStillFrame> {
    let (w, h, bgra) = capture_gdi_desktop_bgra()?;
    still_frame::build_still_frame_png(
        gop_id,
        frame_id,
        &bgra,
        u32::from(w),
        u32::from(h),
        usize::from(w) * 4,
        still_frame::STILL_MAX_LONG_EDGE,
    )
}

/// Native WGC + D3D11 VideoProcessor + Media Foundation capture session wrapper.
pub struct CapturePipeline {
    #[cfg(windows)]
    inner: windows_impl::WgcMfPipeline,
    #[cfg(not(windows))]
    _config: CaptureConfig,
    #[cfg(not(windows))]
    _extras: CaptureExtras,
}

impl CapturePipeline {
    /// Initializes WGC for the selected display and opens a Media Foundation H.264/HEVC encoder.
    pub fn start(config: CaptureConfig) -> Result<Self> {
        Self::start_with_extras(config, CaptureExtras::default())
    }

    /// Initializes WGC with explicit [`CaptureExtras`] (10-bit P010 color mode and/or exact
    /// Windows display device targeting such as `r"\\.\DISPLAY2"`).
    pub fn start_with_extras(config: CaptureConfig, extras: CaptureExtras) -> Result<Self> {
        #[cfg(windows)]
        {
            let inner = windows_impl::WgcMfPipeline::start(config, extras)?;
            Ok(Self { inner })
        }
        #[cfg(not(windows))]
        {
            let _ = (&config, &extras);
            anyhow::bail!("WGC + Media Foundation capture is only supported on Windows 10/11")
        }
    }

    pub fn active_dimensions(&self) -> (u16, u16) {
        #[cfg(windows)]
        {
            (self.inner.enc_width, self.inner.enc_height)
        }
        #[cfg(not(windows))]
        {
            (self._config.width, self._config.height)
        }
    }

    pub fn active_codec(&self) -> VideoCodec {
        #[cfg(windows)]
        {
            self.inner.codec
        }
        #[cfg(not(windows))]
        {
            self._config.codec
        }
    }

    pub fn is_hardware_encoder(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_hw_encoder
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn is_gpu_zero_copy(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.dxgi_zero_copy
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn is_ten_bit(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_ten_bit
        }
        #[cfg(not(windows))]
        {
            let _ = &self._extras;
            false
        }
    }

    pub fn set_hide_cursor(&mut self, hide: bool) {
        #[cfg(windows)]
        {
            self.inner.set_hide_cursor(hide);
        }
        #[cfg(not(windows))]
        {
            let _ = hide;
        }
    }

    pub fn set_bitrate_kbps(&mut self, kbps: u32) {
        #[cfg(windows)]
        {
            self.inner.set_bitrate_kbps(kbps);
        }
        #[cfg(not(windows))]
        {
            let _ = kbps;
        }
    }

    /// Captures and encodes the latest available frame (or re-encodes the last captured frame as
    /// an instant IDR when `force_keyframe` is true even on a completely static desktop).
    pub fn poll_encoded_frame(
        &mut self,
        force_keyframe: bool,
    ) -> Result<Option<EncodedVideoFrame>> {
        #[cfg(windows)]
        {
            self.inner.poll_encoded_frame(force_keyframe)
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, force_keyframe);
            Ok(None)
        }
    }

    /// Performs a single on-demand GPU-downscaled BGRA readback of the last captured frame into
    /// a caller-owned reusable buffer (immediately unmapping D3D11 staging memory), returning
    /// `(width, height, stride, max_long_edge)` for off-thread PNG encoding.
    pub fn capture_still_raw_into(
        &mut self,
        out_buf: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32, usize, u32)>> {
        #[cfg(windows)]
        {
            self.inner.capture_still_raw_into(out_buf)
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, &self._extras, out_buf);
            Ok(None)
        }
    }

    /// Performs a single on-demand GPU-to-CPU BGRA staging copy of the last captured WGC frame
    /// and encodes it as a crisp lossless PNG [`EncodedStillFrame`] (`<= 2560` long edge,
    /// `<= 6 MiB` guard). Must only be invoked after `>= 250ms` of visual stillness.
    pub fn capture_still_frame(
        &mut self,
        gop_id: u32,
        frame_id: u32,
    ) -> Result<Option<EncodedStillFrame>> {
        let mut raw = Vec::new();
        let Some((w, h, stride, max_long_edge)) = self.capture_still_raw_into(&mut raw)? else {
            return Ok(None);
        };
        let encoded = still_frame::build_still_frame_png(
            gop_id,
            frame_id,
            &raw,
            w,
            h,
            stride,
            max_long_edge,
        )?;
        Ok(Some(encoded))
    }

    /// Legacy convenience wrapper kept for direct tests.
    pub fn try_capture_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        self.poll_encoded_frame(false)
    }
}

/// Fast initial delay before retrying capture startup during mode-set / rotation settle.
pub const CAPTURE_START_FAST_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_millis(80);
/// Number of initial capture-start retries that use [`CAPTURE_START_FAST_RETRY_DELAY`].
pub const CAPTURE_START_FAST_RETRY_ATTEMPTS: u32 = 6;
/// Delay before retrying WGC/Media Foundation pipeline startup after initial fast retries (e.g. locked desktop).
pub const CAPTURE_START_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
/// Delay before recreating the capture pipeline after consecutive frame errors (e.g. desktop switch / monitor lost).
pub const CAPTURE_RECOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
/// Interruptible sleep slice used while waiting to retry/recover capture startup.
pub const CAPTURE_RETRY_SLICE: std::time::Duration = std::time::Duration::from_millis(50);
/// Number of consecutive `poll_encoded_frame` errors that triggers dropping and restarting the pipeline.
pub const CAPTURE_CONSECUTIVE_ERROR_THRESHOLD: u32 = 3;

/// Returns the backoff delay before the next capture-start attempt: fast `80ms` for the first 6
/// attempts (`attempt <= 6`) so virtual display mode-sets recover rapidly, then `500ms` thereafter.
pub fn capture_start_retry_delay(attempt: u32) -> std::time::Duration {
    if attempt > 0 && attempt <= CAPTURE_START_FAST_RETRY_ATTEMPTS {
        CAPTURE_START_FAST_RETRY_DELAY
    } else {
        CAPTURE_START_RETRY_DELAY
    }
}

/// Returns `true` on the first failed start attempt and every 10th retry so lock-screen retry loops do not spam logs.
pub fn should_log_capture_retry(attempt: u32) -> bool {
    attempt == 1 || (attempt > 0 && attempt.is_multiple_of(10))
}

/// Returns `true` when `consecutive_errors` has reached [`CAPTURE_CONSECUTIVE_ERROR_THRESHOLD`].
pub fn should_restart_pipeline_after_error(consecutive_errors: u32) -> bool {
    consecutive_errors >= CAPTURE_CONSECUTIVE_ERROR_THRESHOLD
}

/// Sleeps up to `total` in short `slice` increments, waking immediately if `is_cancelled()` becomes true.
fn sleep_interruptible(
    total: std::time::Duration,
    slice: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) {
    let step = slice.max(std::time::Duration::from_millis(1));
    let deadline = std::time::Instant::now() + total;
    while !is_cancelled() {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep((deadline - now).min(step));
    }
}

/// Spawns a dedicated background capture+encode OS thread feeding encoded frames into `tx`
/// until `control.stop()` is called or `tx` closes.
pub fn spawn_capture_loop(
    config: CaptureConfig,
    control: Arc<CaptureControl>,
    tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
) -> std::thread::JoinHandle<()> {
    spawn_capture_loop_with_still(config, CaptureExtras::default(), control, tx, None)
}

/// Spawns a dedicated background capture+encode OS thread supporting [`CaptureExtras`] (10-bit
/// P010 HEVC & device-targeted monitor capture) and optional 250ms idle lossless PNG still-frame
/// emission on `still_tx` with zero GPU readback during active motion.
///
/// Automatically retries startup while the desktop is locked/unavailable and recycles the
/// pipeline after consecutive frame errors (such as lock/unlock desktop switches or monitor loss).
pub fn spawn_capture_loop_with_still(
    config: CaptureConfig,
    extras: CaptureExtras,
    control: Arc<CaptureControl>,
    video_tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    still_tx: Option<tokio::sync::mpsc::Sender<EncodedStillFrame>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("vela-win-capture".to_string())
        .spawn(move || {
            let pacer = HighResPacer::new();
            let mut still_worker = still_tx
                .as_ref()
                .map(|stx| still_frame::StillFrameWorker::spawn(stx.clone()));
            let mut sent_frames: u64 = 0;
            let mut sent_stills: u64 = 0;
            let mut start_failures: u32 = 0;
            let mut last_kf_gen: u64 = 0;

            while !control.is_stopped() && !video_tx.is_closed() {
                let mut pipeline =
                    match CapturePipeline::start_with_extras(config.clone(), extras.clone()) {
                        Ok(p) => {
                            if start_failures > 0 {
                                tracing::info!(
                                    "[vela-win-capture] capture pipeline recovered after {start_failures} failed start attempt(s)"
                                );
                                start_failures = 0;
                            }
                            p
                        }
                        Err(err) => {
                            start_failures = start_failures.saturating_add(1);
                            let retry_delay = capture_start_retry_delay(start_failures);
                            if should_log_capture_retry(start_failures) {
                                tracing::warn!(
                                    "[vela-win-capture] failed to start capture pipeline (attempt {start_failures}); retrying in {}ms: {err:#}",
                                    retry_delay.as_millis()
                                );
                            }
                            sleep_interruptible(retry_delay, CAPTURE_RETRY_SLICE, || {
                                control.is_stopped() || video_tx.is_closed()
                            });
                            continue;
                        }
                    };

                let (ew, eh) = pipeline.active_dimensions();
                tracing::info!(
                    "[vela-win-capture] started {}x{} codec={:?} ten_bit={} hw={} gpu_zero_copy={} still_overlay={} target_fps={}",
                    ew,
                    eh,
                    pipeline.active_codec(),
                    pipeline.is_ten_bit(),
                    pipeline.is_hardware_encoder(),
                    pipeline.is_gpu_zero_copy(),
                    still_tx.is_some(),
                    control.target_fps()
                );

                let mut last_hide_cursor = config.hide_cursor;
                let mut last_bitrate_kbps = config.bitrate_kbps;
                let mut stats_window_start = std::time::Instant::now();
                let mut stats_frames: u64 = 0;
                let mut still_debouncer = StillFrameDebouncer::new();
                let mut consecutive_errors: u32 = 0;
                let mut needs_recovery = false;
                let mut next_frame_deadline = std::time::Instant::now();

                while !control.is_stopped() && !video_tx.is_closed() {
                    let target_fps = control.target_fps();
                    let frame_budget =
                        std::time::Duration::from_micros(1_000_000 / u64::from(target_fps));
                    let tick_now = std::time::Instant::now();
                    if tick_now >= next_frame_deadline {
                        next_frame_deadline = tick_now + frame_budget;
                    }

                    let hide_cursor = control.hide_cursor();
                    if hide_cursor != last_hide_cursor {
                        pipeline.set_hide_cursor(hide_cursor);
                        last_hide_cursor = hide_cursor;
                    }

                    let desired_kbps = control.target_bitrate_kbps();
                    let delta_pct = (desired_kbps.abs_diff(last_bitrate_kbps) * 100)
                        / last_bitrate_kbps.max(1);
                    if delta_pct >= 15 {
                        pipeline.set_bitrate_kbps(desired_kbps);
                        last_bitrate_kbps = desired_kbps;
                    }

                    let cur_kf_gen = control.keyframe_generation();
                    let force_kf = cur_kf_gen != last_kf_gen;

                    match pipeline.poll_encoded_frame(force_kf) {
                        Ok(Some(frame)) => {
                            consecutive_errors = 0;
                            if force_kf && frame.header.is_keyframe() {
                                last_kf_gen = cur_kf_gen;
                            }
                            still_debouncer.on_motion_frame(
                                frame.header.gop_id,
                                frame.header.frame_id,
                                std::time::Instant::now(),
                            );
                            sent_frames += 1;
                            stats_frames += 1;
                            if sent_frames == 1 {
                                tracing::info!(
                                    "[vela-win-capture] first frame emitted: gop={} id={} keyframe={} ten_bit={} bytes={}",
                                    frame.header.gop_id,
                                    frame.header.frame_id,
                                    frame.header.is_keyframe(),
                                    frame.header.is_ten_bit(),
                                    frame.payload.len()
                                );
                            }
                            if video_tx.blocking_send(frame).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            consecutive_errors = 0;
                            if let Some(worker) = still_worker.as_ref()
                                && let Some(stx) = still_tx.as_ref()
                                && !stx.is_closed()
                                && !worker.is_busy()
                                && let Some((gop_id, frame_id)) =
                                    still_debouncer.peek_due_still(std::time::Instant::now())
                            {
                                let mut buf = worker.acquire_buffer();
                                match pipeline.capture_still_raw_into(&mut buf) {
                                    Ok(Some((w, h, stride, max_long_edge))) => {
                                        let job = still_frame::StillEncodeJob {
                                            gop_id,
                                            frame_id,
                                            width: w,
                                            height: h,
                                            stride,
                                            max_long_edge,
                                            bgra: buf,
                                        };
                                        match worker.try_submit(job) {
                                            Ok(()) => {
                                                still_debouncer.mark_emitted(gop_id, frame_id);
                                                sent_stills += 1;
                                            }
                                            Err(rejected) => {
                                                worker.recycle_buffer(rejected.bgra);
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        worker.recycle_buffer(buf);
                                    }
                                    Err(err) => {
                                        worker.recycle_buffer(buf);
                                        tracing::debug!(
                                            "[vela-win-capture] still BGRA copy skipped: {err:#}"
                                        );
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            if should_restart_pipeline_after_error(consecutive_errors) {
                                tracing::warn!(
                                    "[vela-win-capture] {consecutive_errors} consecutive frame errors; recycling pipeline in {}ms: {err:#}",
                                    CAPTURE_RECOVER_DELAY.as_millis()
                                );
                                last_kf_gen = 0;
                                needs_recovery = true;
                                break;
                            }
                            tracing::warn!(
                                "[vela-win-capture] frame error ({consecutive_errors}/{CAPTURE_CONSECUTIVE_ERROR_THRESHOLD}): {err:#}"
                            );
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                    }

                    if stats_window_start.elapsed() >= std::time::Duration::from_secs(5) {
                        if stats_frames > 0 {
                            let secs = stats_window_start.elapsed().as_secs_f64();
                            tracing::debug!(
                                "[vela-win-capture] {:.1} fps (target={} bitrate={}kbps total={} stills={})",
                                stats_frames as f64 / secs,
                                target_fps,
                                last_bitrate_kbps,
                                sent_frames,
                                sent_stills
                            );
                        }
                        stats_window_start = std::time::Instant::now();
                        stats_frames = 0;
                    }

                    if let Some(wait_slice) = compute_next_frame_wait(
                        std::time::Instant::now(),
                        &mut next_frame_deadline,
                        frame_budget,
                    ) {
                        pacer.wait(wait_slice);
                    }
                }

                drop(pipeline);
                if needs_recovery && !control.is_stopped() && !video_tx.is_closed() {
                    sleep_interruptible(CAPTURE_RECOVER_DELAY, CAPTURE_RETRY_SLICE, || {
                        control.is_stopped() || video_tx.is_closed()
                    });
                }
            }

            if let Some(mut worker) = still_worker.take() {
                worker.stop();
            }
            tracing::info!(
                "[vela-win-capture] stopped cleanly after {sent_frames} frames ({sent_stills} stills)"
            );
        })
        .expect("spawn vela-win-capture thread")
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        CaptureBackendStatus, CaptureConfig, CaptureExtras, EncodedVideoFrame, YUV_RING_SLOTS,
        apply_video_color_flags, bgra_to_nv12_bt709_full, compute_encode_dimensions,
        dxgi_should_process_frame, make_video_header, still_frame, wants_p010_hevc,
    };
    use crate::display::{target_hmonitor, target_hmonitor_for_device};
    use anyhow::{Context, Result, anyhow};
    use bytes::Bytes;
    use std::mem::ManuallyDrop;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use vela_protocol::VideoCodec;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, RECT, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
        D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
        D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
        D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
        ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1,
        ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
        ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutputDuplication, IDXGIResource,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DESKTOPHORZRES, DESKTOPVERTRES, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR,
        MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMFActivate,
        IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFDXGIDeviceManager,
        IMFMediaEvent, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
        METransformHaveOutput, METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
        MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
        MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
        MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
        MFASYNC_CALLBACK_QUEUE_STANDARD, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
        MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
        MFNominalRange_0_255, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
        MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoInterlace_Progressive,
        MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
        eAVEncCommonRateControlMode_CBR, eAVEncH265VProfile_Main_420_10,
    };
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    use windows::core::{GUID, Interface, PCWSTR};
    use windows_core::{Ref, implement};

    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    /// Resolves an exact Windows display device name (e.g. `r"\\.\DISPLAY2"`) STRICTLY to its
    /// `HMONITOR`. During VDD mode switches, if `target_device_name` is explicitly requested and
    /// temporarily absent, returns `None` so capture retries in `80ms` instead of silently leaking
    /// the physical monitor.
    fn resolve_target_hmonitor(
        prefer_virtual: bool,
        target_device_name: Option<&str>,
    ) -> Option<HMONITOR> {
        if let Some(target) = target_device_name.map(str::trim).filter(|s| !s.is_empty()) {
            let found = target_hmonitor_for_device(target);
            if found.is_none() {
                tracing::debug!(
                    "[vela-win-capture] target device '{}' not ready yet; awaiting fast retry without leaking physical monitor",
                    target
                );
            }
            return found;
        }
        target_hmonitor(prefer_virtual)
    }

    struct SendAsyncResult(IMFAsyncResult);
    unsafe impl Send for SendAsyncResult {}

    struct AsyncEventSignal {
        event_raw: isize,
        pending: Mutex<Option<SendAsyncResult>>,
    }

    impl AsyncEventSignal {
        fn new() -> Result<Arc<Self>> {
            let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .context("CreateEventW failed for Async MFT event waiter")?;
            Ok(Arc::new(Self {
                event_raw: handle.0 as isize,
                pending: Mutex::new(None),
            }))
        }

        fn handle(&self) -> HANDLE {
            HANDLE(self.event_raw as *mut core::ffi::c_void)
        }

        fn deliver(&self, result: IMFAsyncResult) {
            if let Ok(mut guard) = self.pending.lock() {
                *guard = Some(SendAsyncResult(result));
            }
            unsafe {
                let _ = SetEvent(self.handle());
            }
        }

        fn take_pending(&self) -> Option<IMFAsyncResult> {
            self.pending
                .lock()
                .ok()
                .and_then(|mut guard| guard.take().map(|wrapped| wrapped.0))
        }
    }

    impl Drop for AsyncEventSignal {
        fn drop(&mut self) {
            let h = self.handle();
            if !h.is_invalid() {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    #[implement(IMFAsyncCallback)]
    struct MftAsyncCallback {
        signal: Arc<AsyncEventSignal>,
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    impl IMFAsyncCallback_Impl for MftAsyncCallback_Impl {
        fn GetParameters(
            &self,
            pdwflags: *mut u32,
            pdwqueue: *mut u32,
        ) -> windows_core::Result<()> {
            unsafe {
                if !pdwflags.is_null() {
                    *pdwflags = 0;
                }
                if !pdwqueue.is_null() {
                    *pdwqueue = MFASYNC_CALLBACK_QUEUE_STANDARD;
                }
            }
            Ok(())
        }

        fn Invoke(&self, pasyncresult: Ref<'_, IMFAsyncResult>) -> windows_core::Result<()> {
            if let Some(res) = pasyncresult.as_ref().cloned() {
                self.signal.deliver(res);
            }
            Ok(())
        }
    }

    /// Kernel-event-driven Async MFT event waiter (`BeginGetEvent`/`EndGetEvent` + auto-reset Win32
    /// Event), eliminating `500us` busy-polling sleep loops and 1-15ms Windows timer jitter.
    struct AsyncMftEventWaiter {
        ev_gen: IMFMediaEventGenerator,
        signal: Arc<AsyncEventSignal>,
        callback: IMFAsyncCallback,
        in_flight: bool,
    }

    impl AsyncMftEventWaiter {
        fn new(ev_gen: IMFMediaEventGenerator) -> Result<Self> {
            let signal = AsyncEventSignal::new()?;
            let callback: IMFAsyncCallback = MftAsyncCallback {
                signal: Arc::clone(&signal),
            }
            .into();
            Ok(Self {
                ev_gen,
                signal,
                callback,
                in_flight: false,
            })
        }

        fn arm_if_needed(&mut self) -> Result<()> {
            if !self.in_flight {
                unsafe { self.ev_gen.BeginGetEvent(&self.callback, None) }
                    .context("IMFMediaEventGenerator::BeginGetEvent failed")?;
                self.in_flight = true;
            }
            Ok(())
        }

        fn next_event(&mut self, timeout_ms: u32) -> Result<Option<IMFMediaEvent>> {
            self.arm_if_needed()?;
            if let Some(res) = self.signal.take_pending() {
                self.in_flight = false;
                let ev = unsafe { self.ev_gen.EndGetEvent(&res) }
                    .context("IMFMediaEventGenerator::EndGetEvent failed")?;
                return Ok(Some(ev));
            }
            let wait = unsafe { WaitForSingleObject(self.signal.handle(), timeout_ms) };
            if wait == WAIT_OBJECT_0
                && let Some(res) = self.signal.take_pending()
            {
                self.in_flight = false;
                let ev = unsafe { self.ev_gen.EndGetEvent(&res) }
                    .context("IMFMediaEventGenerator::EndGetEvent failed")?;
                return Ok(Some(ev));
            }
            Ok(None)
        }
    }

    /// Captures the thread's active desktop (including `WinSta0\Winlogon` when switched by the
    /// SYSTEM service) via GDI `BitBlt(SRCCOPY | CAPTUREBLT)` + top-down 32bpp `GetDIBits`.
    pub fn capture_gdi_desktop_bgra_win32() -> Result<(u16, u16, Vec<u8>)> {
        struct ScreenDcGuard(HDC);
        impl Drop for ScreenDcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
        struct MemDcGuard(HDC);
        impl Drop for MemDcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
        struct BitmapGuard(HBITMAP);
        impl Drop for BitmapGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0.0));
                }
            }
        }
        struct SelectGuard {
            dc: HDC,
            old: HGDIOBJ,
        }
        impl Drop for SelectGuard {
            fn drop(&mut self) {
                if !self.old.is_invalid() {
                    unsafe {
                        let _ = SelectObject(self.dc, self.old);
                    }
                }
            }
        }

        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            anyhow::bail!("GetDC(None) failed on active desktop");
        }
        let _screen_guard = ScreenDcGuard(screen_dc);

        let raw_w = unsafe { GetDeviceCaps(Some(screen_dc), DESKTOPHORZRES) };
        let raw_h = unsafe { GetDeviceCaps(Some(screen_dc), DESKTOPVERTRES) };
        let w = if raw_w > 0 {
            raw_w
        } else {
            unsafe { GetSystemMetrics(SM_CXSCREEN) }
        };
        let h = if raw_h > 0 {
            raw_h
        } else {
            unsafe { GetSystemMetrics(SM_CYSCREEN) }
        };
        if w <= 0 || h <= 0 {
            anyhow::bail!("invalid GDI desktop dimensions: {w}x{h}");
        }
        let width_u16 = u16::try_from(w).context("GDI desktop width exceeds u16::MAX")?;
        let height_u16 = u16::try_from(h).context("GDI desktop height exceeds u16::MAX")?;

        let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if mem_dc.is_invalid() {
            anyhow::bail!("CreateCompatibleDC failed");
        }
        let _mem_guard = MemDcGuard(mem_dc);

        let hbm = unsafe { CreateCompatibleBitmap(screen_dc, w, h) };
        if hbm.is_invalid() {
            anyhow::bail!("CreateCompatibleBitmap({w}x{h}) failed");
        }
        let _bm_guard = BitmapGuard(hbm);

        let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(hbm.0)) };
        let _sel_guard = SelectGuard {
            dc: mem_dc,
            old: old_obj,
        };

        unsafe {
            BitBlt(
                mem_dc,
                0,
                0,
                w,
                h,
                Some(screen_dc),
                0,
                0,
                SRCCOPY | CAPTUREBLT,
            )
        }
        .context("GDI BitBlt(SRCCOPY | CAPTUREBLT) failed")?;

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // Negative height requests top-down BGRA scanlines.
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let total_bytes = usize::from(width_u16)
            .checked_mul(usize::from(height_u16))
            .and_then(|px| px.checked_mul(4))
            .context("GDI BGRA buffer size overflow")?;
        let mut bgra = vec![0u8; total_bytes];
        let lines = unsafe {
            GetDIBits(
                mem_dc,
                hbm,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines <= 0 {
            anyhow::bail!("GetDIBits returned {lines} scanlines for {w}x{h} desktop");
        }

        // GDI 32bpp BI_RGB leaves the alpha channel undefined (often 0); force opaque alpha so
        // downstream RGBA PNG decoding on Android never produces a transparent overlay.
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok((width_u16, height_u16, bgra))
    }

    fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, bool)> {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        for flags in [
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        ] {
            let hw = unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            if hw.is_ok()
                && let (Some(d), Some(c)) = (device.take(), context.take())
            {
                if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                    unsafe {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                return Ok((d, c, true));
            }
        }

        // Graceful WARP fallback on headless VMs/CI runners without a hardware GPU.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("D3D11CreateDevice failed on both hardware and WARP")?;

        let d = device.ok_or_else(|| anyhow!("D3D11 device missing"))?;
        let c = context.ok_or_else(|| anyhow!("D3D11 context missing"))?;
        if let Ok(mt) = d.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok((d, c, false))
    }

    const MAX_CACHED_INPUT_VIEWS: usize = 8;

    /// 3-slot D3D11 GPU VideoProcessor converter (BGRA8 -> BT.709 Full-Range NV12/P010) with
    /// cached `ID3D11VideoProcessorInputView` handles per source texture pointer so 120Hz zero-copy
    /// encoding never overwrites an in-flight NVENC/AMF/QSV surface or churns COM views per frame.
    struct GpuYuvConverter {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        slots: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
        current_slot: usize,
        input_views: Vec<(usize, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
        is_p010: bool,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    }

    impl GpuYuvConverter {
        fn create(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            dst_w: u32,
            dst_h: u32,
            is_p010: bool,
        ) -> Result<Self> {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: src_w,
                InputHeight: src_h,
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }?;
            let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }?;

            let out_fmt = if is_p010 {
                DXGI_FORMAT_P010
            } else {
                DXGI_FORMAT_NV12
            };
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: out_fmt,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };

            let mut slots = Vec::with_capacity(YUV_RING_SLOTS);
            for _ in 0..YUV_RING_SLOTS {
                let mut out_tex_opt: Option<ID3D11Texture2D> = None;
                unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut out_tex_opt)) }?;
                let output_tex = out_tex_opt
                    .ok_or_else(|| anyhow!("YUV ring output texture creation failed"))?;
                let mut out_view_opt: Option<ID3D11VideoProcessorOutputView> = None;
                unsafe {
                    video_device.CreateVideoProcessorOutputView(
                        &output_tex,
                        &enumerator,
                        &out_view_desc,
                        Some(&mut out_view_opt),
                    )
                }?;
                let output_view = out_view_opt
                    .ok_or_else(|| anyhow!("YUV ring VideoProcessorOutputView creation failed"))?;
                slots.push((output_tex, output_view));
            }

            // Configure BT.709 Full-Range RGB -> BT.709 Full-Range NV12/P010 on the GPU.
            if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
                unsafe {
                    vc1.VideoProcessorSetStreamColorSpace1(
                        &processor,
                        0,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &processor,
                        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                    );
                }
            } else {
                let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: (1 << 2) | (2 << 4),
                };
                unsafe {
                    video_context.VideoProcessorSetOutputColorSpace(&processor, &out_cs);
                }
            }

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };
            unsafe {
                video_context.VideoProcessorSetStreamSourceRect(
                    &processor,
                    0,
                    true,
                    Some(&src_rect),
                );
                video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
            }

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                slots,
                current_slot: 0,
                input_views: Vec::with_capacity(MAX_CACHED_INPUT_VIEWS),
                is_p010,
                src_w,
                src_h,
                dst_w,
                dst_h,
            })
        }

        fn get_or_create_input_view(
            &mut self,
            src_bgra: &ID3D11Texture2D,
        ) -> Result<ID3D11VideoProcessorInputView> {
            let key = src_bgra.as_raw() as usize;
            if let Some((_, _, view)) = self.input_views.iter().find(|(k, _, _)| *k == key) {
                return Ok(view.clone());
            }
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut in_view_opt: Option<ID3D11VideoProcessorInputView> = None;
            unsafe {
                self.video_device.CreateVideoProcessorInputView(
                    src_bgra,
                    &self.enumerator,
                    &in_desc,
                    Some(&mut in_view_opt),
                )
            }?;
            let in_view = in_view_opt.ok_or_else(|| anyhow!("VideoProcessorInputView missing"))?;
            if self.input_views.len() >= MAX_CACHED_INPUT_VIEWS {
                self.input_views.remove(0);
            }
            // Retaining a clone of `src_bgra` guarantees the raw COM pointer cannot be ABA-reused.
            self.input_views
                .push((key, src_bgra.clone(), in_view.clone()));
            Ok(in_view)
        }

        fn convert(&mut self, src_bgra: &ID3D11Texture2D) -> Result<&ID3D11Texture2D> {
            let in_view = self.get_or_create_input_view(src_bgra)?;
            self.current_slot = (self.current_slot + 1) % self.slots.len();
            let out_view = &self.slots[self.current_slot].1;

            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(in_view)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            }];
            let blt_res = unsafe {
                self.video_context
                    .VideoProcessorBlt(&self.processor, out_view, 0, &streams)
            };
            // Drop input view held inside ManuallyDrop cleanly.
            let mut streams = streams;
            unsafe {
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurface);
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurfaceRight);
            }
            blt_res?;
            Ok(&self.slots[self.current_slot].0)
        }

        fn current_output_tex(&self) -> &ID3D11Texture2D {
            &self.slots[self.current_slot].0
        }
    }

    /// Lazily-created GPU BGRA8 -> BGRA8 downscaler via `VideoProcessorBlt` so 4K idle still
    /// frames are downscaled on the GPU before PCIe staging readback (2.25x less copy bandwidth).
    struct GpuBgraScaler {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        output_tex: ID3D11Texture2D,
        output_view: ID3D11VideoProcessorOutputView,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    }

    impl GpuBgraScaler {
        fn create(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            dst_w: u32,
            dst_h: u32,
        ) -> Result<Self> {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;
            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: src_w,
                InputHeight: src_h,
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }?;
            let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }?;

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut out_tex_opt: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut out_tex_opt)) }?;
            let output_tex =
                out_tex_opt.ok_or_else(|| anyhow!("BGRA still scaler output texture missing"))?;

            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_view_opt: Option<ID3D11VideoProcessorOutputView> = None;
            unsafe {
                video_device.CreateVideoProcessorOutputView(
                    &output_tex,
                    &enumerator,
                    &out_view_desc,
                    Some(&mut out_view_opt),
                )
            }?;
            let output_view =
                out_view_opt.ok_or_else(|| anyhow!("BGRA still scaler output view missing"))?;

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };
            unsafe {
                video_context.VideoProcessorSetStreamSourceRect(
                    &processor,
                    0,
                    true,
                    Some(&src_rect),
                );
                video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
            }

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                output_tex,
                output_view,
                src_w,
                src_h,
                dst_w,
                dst_h,
            })
        }

        fn scale(&self, src_bgra: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut in_view_opt: Option<ID3D11VideoProcessorInputView> = None;
            unsafe {
                self.video_device.CreateVideoProcessorInputView(
                    src_bgra,
                    &self.enumerator,
                    &in_desc,
                    Some(&mut in_view_opt),
                )
            }?;
            let in_view = in_view_opt.ok_or_else(|| anyhow!("BGRA still input view missing"))?;
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(in_view)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            }];
            let blt_res = unsafe {
                self.video_context.VideoProcessorBlt(
                    &self.processor,
                    &self.output_view,
                    0,
                    &streams,
                )
            };
            let mut streams = streams;
            unsafe {
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurface);
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurfaceRight);
            }
            blt_res?;
            Ok(self.output_tex.clone())
        }
    }

    fn find_video_encoder_mft(codec: VideoCodec) -> Result<(IMFTransform, bool)> {
        let subtype: GUID = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };

        for (flags, is_hw) in [
            (
                MFT_ENUM_FLAG(
                    MFT_ENUM_FLAG_HARDWARE.0
                        | MFT_ENUM_FLAG_ASYNCMFT.0
                        | MFT_ENUM_FLAG_SORTANDFILTER.0,
                ),
                true,
            ),
            (
                MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
                true,
            ),
            (
                MFT_ENUM_FLAG(
                    MFT_ENUM_FLAG_SYNCMFT.0
                        | MFT_ENUM_FLAG_ASYNCMFT.0
                        | MFT_ENUM_FLAG_SORTANDFILTER.0,
                ),
                false,
            ),
        ] {
            let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            let enum_res = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
            };
            if enum_res.is_ok() && count > 0 && !activates_ptr.is_null() {
                let slice =
                    unsafe { std::slice::from_raw_parts_mut(activates_ptr, count as usize) };
                let mut activated: Option<IMFTransform> = None;
                for slot in slice.iter_mut() {
                    if let Some(act) = slot.take()
                        && activated.is_none()
                        && let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() }
                    {
                        activated = Some(mft);
                    }
                }
                unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
                if let Some(mft) = activated {
                    return Ok((mft, is_hw));
                }
            } else if !activates_ptr.is_null() {
                unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
            }
        }
        anyhow::bail!("no Media Foundation encoder MFT found for {codec:?}")
    }

    fn apply_codec_api_defaults(mft: &IMFTransform, fps: u32, bitrate_bps: u32) {
        let Ok(codec_api) = mft.cast::<ICodecAPI>() else {
            return;
        };
        unsafe {
            let v_low_lat = VARIANT::from(true);
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonLowLatency, &v_low_lat);

            let v_rc = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &v_rc);

            let v_br = VARIANT::from(bitrate_bps);
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v_br);

            let v_bframes = VARIANT::from(0u32);
            let _ = codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &v_bframes);

            let gop_frames = fps.saturating_mul(10).clamp(60, 1200);
            let v_gop = VARIANT::from(gop_frames);
            let _ = codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &v_gop);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn configure_mft(
        mft: &IMFTransform,
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        codec: VideoCodec,
        use_p010: bool,
    ) -> Result<(bool, bool)> {
        let mut is_async = false;
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            if unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0 {
                unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }?;
                is_async = true;
            }
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }

        // Attach DXGI Device Manager BEFORE setting media types so NVENC/AMF/QSV enable GPU zero-copy.
        let mut dxgi_zero_copy = false;
        if let Some(mgr) = dxgi_manager {
            let mgr_ptr = mgr.as_raw() as usize;
            if unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_ptr) }.is_ok() {
                dxgi_zero_copy = true;
            }
        }

        let out_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        let out_subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let in_subtype = if use_p010 {
            MFVideoFormat_P010
        } else {
            MFVideoFormat_NV12
        };
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
            if use_p010 && codec == VideoCodec::Hevc {
                out_type.SetUINT32(
                    &MF_MT_MPEG2_PROFILE,
                    eAVEncH265VProfile_Main_420_10.0 as u32,
                )?;
            }
            mft.SetOutputType(0, &out_type, 0)?;
        }

        let in_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &in_subtype)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
            mft.SetInputType(0, &in_type, 0)?;
        }

        apply_codec_api_defaults(mft, fps, bitrate_bps);

        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok((is_async, dxgi_zero_copy))
    }

    pub fn probe_capture_backend_win32(prefer_codec: VideoCodec) -> CaptureBackendStatus {
        let wgc_ok = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let mf_started = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok();
        let (mf_hw, active_codec, reason) = if mf_started {
            let res = find_video_encoder_mft(prefer_codec)
                .map(|(_, hw)| (hw, prefer_codec, None))
                .or_else(|_| {
                    find_video_encoder_mft(VideoCodec::H264).map(|(_, hw)| {
                        (
                            hw,
                            VideoCodec::H264,
                            Some("HEVC encoder unavailable; using H.264".to_string()),
                        )
                    })
                });
            let _ = unsafe { MFShutdown() };
            match res {
                Ok(v) => v,
                Err(e) => (false, VideoCodec::H264, Some(e.to_string())),
            }
        } else {
            (
                false,
                prefer_codec,
                Some("MFStartup failed on this runner".to_string()),
            )
        };

        CaptureBackendStatus {
            wgc_available: wgc_ok,
            mf_hardware_encoder: mf_hw,
            active_codec,
            fallback_reason: reason,
        }
    }

    pub fn probe_gpu_encoder_win32(
        prefer_codec: VideoCodec,
        width: u16,
        height: u16,
        fps: u8,
        frame_count: u32,
    ) -> Result<String> {
        let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let res = (|| -> Result<String> {
            let (device, context, hw_d3d) = create_d3d11_device()?;
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.context("MFStartup failed")?;
            struct MfGuard;
            impl Drop for MfGuard {
                fn drop(&mut self) {
                    unsafe {
                        let _ = MFShutdown();
                    }
                }
            }
            let _mf = MfGuard;

            let w = u32::from(width.max(64)) & !1;
            let h = u32::from(height.max(64)) & !1;
            let fps_u32 = u32::from(fps.clamp(15, 120));
            let bitrate_bps = 25_000_000u32;

            let dxgi_manager = {
                let mut reset_token = 0u32;
                let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
                if unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt) }.is_ok()
                    && let Some(mgr) = mgr_opt
                    && unsafe { mgr.ResetDevice(&device, reset_token) }.is_ok()
                {
                    Some(mgr)
                } else {
                    None
                }
            };

            let mut gpu_conv = GpuYuvConverter::create(&device, &context, w, h, w, h, false)
                .context("GpuYuvConverter::create failed")?;

            // Create synthetic BGRA8 GPU texture filled with a gradient pattern.
            let mut bgra_init = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let idx = ((y * w + x) * 4) as usize;
                    bgra_init[idx] = (x & 0xFF) as u8; // B
                    bgra_init[idx + 1] = (y & 0xFF) as u8; // G
                    bgra_init[idx + 2] = ((x + y) & 0xFF) as u8; // R
                    bgra_init[idx + 3] = 255; // A
                }
            }
            let src_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init_data = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra_init.as_ptr().cast(),
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            let mut src_tex_opt: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&src_desc, Some(&init_data), Some(&mut src_tex_opt)) }?;
            let src_tex = src_tex_opt.ok_or_else(|| anyhow!("synthetic BGRA texture missing"))?;

            let (mft, is_hw_mft) = find_video_encoder_mft(prefer_codec)?;
            let (is_async, dxgi_zc) = configure_mft(
                &mft,
                dxgi_manager.as_ref(),
                w,
                h,
                fps_u32,
                bitrate_bps,
                prefer_codec,
                false,
            )?;
            let mut event_waiter = if is_async {
                Some(AsyncMftEventWaiter::new(
                    mft.cast::<IMFMediaEventGenerator>()?,
                )?)
            } else {
                None
            };

            let started = Instant::now();
            let mut gop_id = 0u32;
            let mut frame_id = 0u32;
            let mut produced = 0u32;
            let mut keyframes = 0u32;
            let mut total_bytes = 0usize;
            let mut pending_need_input = 0u32;
            let duration_100ns = (10_000_000i64 / i64::from(fps_u32)).max(83_333);

            for i in 0..frame_count.max(1) {
                let nv12_tex = gpu_conv.convert(&src_tex)?;
                let pts_us = started.elapsed().as_micros() as u64;
                let sample = unsafe { MFCreateSample() }?;
                if dxgi_zc {
                    let buf = unsafe {
                        MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                    }?;
                    unsafe {
                        let _ = buf.SetCurrentLength(w * h * 3 / 2);
                        sample.AddBuffer(&buf)?;
                        sample.SetSampleTime((pts_us * 10) as i64)?;
                        sample.SetSampleDuration(duration_100ns)?;
                    }
                } else {
                    anyhow::bail!("DXGI zero-copy rejected by MFT");
                }

                if (i == 0 || i == frame_count / 2)
                    && let Ok(codec_api) = mft.cast::<ICodecAPI>()
                {
                    let v = VARIANT::from(1u32);
                    unsafe {
                        let _ = codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
                    }
                }

                let mut frame_out: Option<Bytes> = None;
                if let Some(waiter) = event_waiter.as_mut() {
                    let deadline = Instant::now() + Duration::from_millis(200);
                    let mut submitted = false;
                    if pending_need_input > 0 {
                        pending_need_input -= 1;
                        unsafe { mft.ProcessInput(0, &sample, 0) }?;
                        submitted = true;
                    }
                    loop {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let remain_ms = deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, 200) as u32;
                        let Some(ev) = waiter.next_event(remain_ms)? else {
                            if submitted && frame_out.is_some() {
                                break;
                            }
                            continue;
                        };
                        let t = unsafe { ev.GetType() }.unwrap_or(0);
                        if t == METransformNeedInput.0 as u32 {
                            if !submitted {
                                unsafe { mft.ProcessInput(0, &sample, 0) }?;
                                submitted = true;
                            } else {
                                pending_need_input += 1;
                            }
                        } else if t == METransformHaveOutput.0 as u32 {
                            let out_info = unsafe { mft.GetOutputStreamInfo(0) }?;
                            let mft_provides = (out_info.dwFlags
                                & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)
                                != 0;
                            let out_sample = if mft_provides {
                                None
                            } else {
                                let s = unsafe { MFCreateSample() }?;
                                let b = unsafe {
                                    MFCreateMemoryBuffer(out_info.cbSize.max(512 * 1024))
                                }?;
                                unsafe { s.AddBuffer(&b)? };
                                Some(s)
                            };
                            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                                dwStreamID: 0,
                                pSample: ManuallyDrop::new(out_sample),
                                dwStatus: 0,
                                pEvents: ManuallyDrop::new(None),
                            }];
                            let mut status = 0u32;
                            let res = unsafe { mft.ProcessOutput(0, &mut out_buf, &mut status) };
                            let prod = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
                            let _ev = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };
                            if res.is_ok()
                                && let Some(es) = prod
                            {
                                let contig = unsafe { es.ConvertToContiguousBuffer() }?;
                                let mut ptr: *mut u8 = std::ptr::null_mut();
                                let mut len = 0u32;
                                let bytes = unsafe {
                                    contig.Lock(&mut ptr, None, Some(&mut len))?;
                                    let b = Bytes::copy_from_slice(std::slice::from_raw_parts(
                                        ptr,
                                        len as usize,
                                    ));
                                    let _ = contig.Unlock();
                                    b
                                };
                                frame_out = Some(bytes);
                                if submitted {
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    unsafe { mft.ProcessInput(0, &sample, 0) }?;
                }

                if let Some(payload) = frame_out {
                    let hdr = make_video_header(
                        &mut gop_id,
                        &mut frame_id,
                        pts_us,
                        w as u16,
                        h as u16,
                        prefer_codec,
                        &payload,
                    );
                    produced += 1;
                    if hdr.is_keyframe() {
                        keyframes += 1;
                    }
                    total_bytes += payload.len();
                }
            }

            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            let avg_ms = elapsed_ms / f64::from(produced.max(1));
            let fps_est = if elapsed_ms > 0.0 {
                f64::from(produced) / (elapsed_ms / 1000.0)
            } else {
                0.0
            };
            // Release all MF/D3D11 COM interfaces BEFORE `_mf` runs `MFShutdown()` and `CoUninitialize()`.
            let _ = unsafe { mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
            drop(event_waiter);
            drop(mft);
            drop(src_tex);
            drop(gpu_conv);
            drop(dxgi_manager);
            drop(context);
            drop(device);
            Ok(format!(
                "gpu_encoder_probe OK: {}x{} codec={:?} hw_d3d={} hw_mft={} async_mft={} dxgi_zero_copy={} produced={}/{} keyframes={} total_bytes={} elapsed_ms={:.1} avg_ms_per_frame={:.2} throughput_fps={:.1}",
                w,
                h,
                prefer_codec,
                hw_d3d,
                is_hw_mft,
                is_async,
                dxgi_zc,
                produced,
                frame_count,
                keyframes,
                total_bytes,
                elapsed_ms,
                avg_ms,
                fps_est
            ))
        })();
        if com_init {
            unsafe { CoUninitialize() };
        }
        res
    }

    fn create_d3d11_device_for_adapter(
        adapter: Option<&IDXGIAdapter>,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext, bool)> {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let driver_type = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };

        for flags in [
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        ] {
            let hw = unsafe {
                D3D11CreateDevice(
                    adapter,
                    driver_type,
                    HMODULE::default(),
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            if hw.is_ok()
                && let (Some(d), Some(c)) = (device.take(), context.take())
            {
                if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                    unsafe {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                return Ok((d, c, true));
            }
        }
        anyhow::bail!("D3D11CreateDevice failed on target DXGI adapter")
    }

    /// Opens a zero-copy DXGI Desktop Duplication session (`IDXGIOutput1::DuplicateOutput`)
    /// bound to the exact GPU adapter & output owning `hmonitor`. Works natively under both
    /// standard user sessions and `LocalSystem` interactive session agents (including IddCx
    /// Virtual Display Driver monitors and `WinSta0\Winlogon`).
    fn open_dxgi_duplication_for_monitor(
        hmonitor: HMONITOR,
    ) -> Result<(
        ID3D11Device,
        ID3D11DeviceContext,
        IDXGIOutputDuplication,
        u16,
        u16,
    )> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .context("CreateDXGIFactory1 failed for Desktop Duplication")?;
        let mut adapter_idx = 0u32;
        while let Ok(adapter1) = unsafe { factory.EnumAdapters1(adapter_idx) } {
            adapter_idx += 1;
            let mut out_idx = 0u32;
            while let Ok(output) = unsafe { adapter1.EnumOutputs(out_idx) } {
                out_idx += 1;
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if desc.Monitor != hmonitor {
                    continue;
                }
                let adapter: IDXGIAdapter = adapter1.cast()?;
                let (device, context, _) = create_d3d11_device_for_adapter(Some(&adapter))?;
                let output1: IDXGIOutput1 = output.cast()?;
                let duplication = unsafe { output1.DuplicateOutput(&device) }
                    .context("IDXGIOutput1::DuplicateOutput failed")?;
                let rect = desc.DesktopCoordinates;
                let mon_w =
                    (((rect.right - rect.left).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                let mon_h =
                    (((rect.bottom - rect.top).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                return Ok((device, context, duplication, mon_w, mon_h));
            }
        }
        anyhow::bail!("no DXGI output matched target HMONITOR for Desktop Duplication")
    }

    fn capture_monitor_gdi_bgra(
        left: i32,
        top: i32,
        width: u32,
        height: u32,
        out_bgra: &mut Vec<u8>,
    ) -> Result<()> {
        let w = width as i32;
        let h = height as i32;
        if w < 2 || h < 2 {
            anyhow::bail!("invalid GDI capture dimensions {w}x{h}");
        }
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            anyhow::bail!("GetDC(None) failed for GDI capture");
        }
        struct ScreenDcGuard(HDC);
        impl Drop for ScreenDcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
        let _screen_guard = ScreenDcGuard(screen_dc);

        let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if mem_dc.is_invalid() {
            anyhow::bail!("CreateCompatibleDC failed");
        }
        struct MemDcGuard(HDC);
        impl Drop for MemDcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
        let _mem_guard = MemDcGuard(mem_dc);

        let bmp = unsafe { CreateCompatibleBitmap(screen_dc, w, h) };
        if bmp.is_invalid() {
            anyhow::bail!("CreateCompatibleBitmap failed");
        }
        struct BmpGuard(HBITMAP);
        impl Drop for BmpGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0.0));
                }
            }
        }
        let _bmp_guard = BmpGuard(bmp);

        let prev_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bmp.0)) };
        let blt_res = unsafe {
            BitBlt(
                mem_dc,
                0,
                0,
                w,
                h,
                Some(screen_dc),
                left,
                top,
                SRCCOPY | CAPTUREBLT,
            )
        };
        if blt_res.is_err() {
            unsafe {
                let _ = SelectObject(mem_dc, prev_obj);
            }
            anyhow::bail!("GDI BitBlt monitor capture failed");
        }

        let total = (width as usize) * (height as usize) * 4;
        out_bgra.resize(total, 0);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = unsafe {
            GetDIBits(
                mem_dc,
                bmp,
                0,
                height,
                Some(out_bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        unsafe {
            let _ = SelectObject(mem_dc, prev_obj);
        }
        if rows <= 0 {
            anyhow::bail!("GDI GetDIBits returned {rows}");
        }
        Ok(())
    }

    fn fnv1a_sample_hash(buf: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let step = (buf.len() / 4096).max(1);
        let mut i = 0usize;
        while i < buf.len() {
            h ^= u64::from(buf[i]);
            h = h.wrapping_mul(0x100000001b3);
            i += step;
        }
        h
    }

    enum CaptureSource {
        Wgc {
            frame_pool: Direct3D11CaptureFramePool,
            session: GraphicsCaptureSession,
            last_capture_frame: Option<Direct3D11CaptureFrame>,
        },
        DxgiDupl {
            duplication: IDXGIOutputDuplication,
            last_bgra_tex: Option<ID3D11Texture2D>,
            hide_cursor: bool,
        },
        Gdi {
            left: i32,
            top: i32,
            width: u32,
            height: u32,
            bgra_buf: Vec<u8>,
            upload_tex: ID3D11Texture2D,
            last_hash: u64,
            has_frame: bool,
        },
    }

    /// Holds every COM, WinRT/WGC, D3D11, DXGI, and Media Foundation object inside an explicit
    /// inner struct so `WgcMfPipeline::drop` releases ALL interfaces cleanly BEFORE invoking
    /// `MFShutdown()` and `CoUninitialize()` (eliminating COM/MF teardown UB).
    struct WgcMfResources {
        event_waiter: Option<AsyncMftEventWaiter>,
        mft: IMFTransform,
        gpu_conv: Option<GpuYuvConverter>,
        still_scaler: Option<GpuBgraScaler>,
        staging_yuv: Option<ID3D11Texture2D>,
        staging_bgra: Option<ID3D11Texture2D>,
        still_staging_bgra: Option<ID3D11Texture2D>,
        source: CaptureSource,
        _dxgi_manager: Option<IMFDXGIDeviceManager>,
        context: ID3D11DeviceContext,
        device: ID3D11Device,
    }

    pub struct WgcMfPipeline {
        resources: Option<WgcMfResources>,
        is_async_mft: bool,
        pub is_hw_encoder: bool,
        pub dxgi_zero_copy: bool,
        pub is_ten_bit: bool,
        yuv_buf: Vec<u8>,
        has_valid_frame: bool,
        pub enc_width: u16,
        pub enc_height: u16,
        pub codec: VideoCodec,
        fps: u32,
        started_at: Instant,
        gop_id: u32,
        frame_id: u32,
        pending_need_input: u32,
        mf_started: bool,
        com_initialized: bool,
    }

    impl WgcMfPipeline {
        fn open_wgc_source(
            hmonitor: HMONITOR,
            hide_cursor: bool,
        ) -> Result<(ID3D11Device, ID3D11DeviceContext, CaptureSource, u16, u16)> {
            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                anyhow::bail!("Windows.Graphics.Capture is not supported on this host");
            }
            let (device, context, _hw_d3d) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = device.cast()?;
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }?;
            let winrt_device: IDirect3DDevice = inspectable.cast()?;

            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmonitor) }
                .context("WGC CreateForMonitor failed")?;
            let item_size: SizeInt32 = item.Size()?;
            let mon_w = ((item_size.Width.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
            let mon_h = ((item_size.Height.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;

            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                4,
                item_size,
            )?;
            let session = frame_pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(!hide_cursor);
            session.StartCapture()?;
            Ok((
                device,
                context,
                CaptureSource::Wgc {
                    frame_pool,
                    session,
                    last_capture_frame: None,
                },
                mon_w,
                mon_h,
            ))
        }

        fn open_gdi_source(
            hmonitor: HMONITOR,
        ) -> Result<(ID3D11Device, ID3D11DeviceContext, CaptureSource, u16, u16)> {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            let (left, top, mon_w, mon_h) = if unsafe {
                GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _ as *mut _).as_bool()
            } {
                let r = info.monitorInfo.rcMonitor;
                let w = (((r.right - r.left).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                let h = (((r.bottom - r.top).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                (r.left, r.top, w, h)
            } else {
                let w = ((unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(2) as u32) & !1)
                    .min(u32::from(u16::MAX)) as u16;
                let h = ((unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(2) as u32) & !1)
                    .min(u32::from(u16::MAX)) as u16;
                (0, 0, w, h)
            };

            let mut bgra_buf = Vec::new();
            capture_monitor_gdi_bgra(left, top, u32::from(mon_w), u32::from(mon_h), &mut bgra_buf)?;

            let (device, context, _) = create_d3d11_device()?;
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: u32::from(mon_w),
                Height: u32::from(mon_h),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut upload_tex: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut upload_tex)) }?;
            let upload_tex =
                upload_tex.ok_or_else(|| anyhow!("failed to create GDI BGRA texture"))?;
            Ok((
                device,
                context,
                CaptureSource::Gdi {
                    left,
                    top,
                    width: u32::from(mon_w),
                    height: u32::from(mon_h),
                    bgra_buf,
                    upload_tex,
                    last_hash: 0,
                    has_frame: false,
                },
                mon_w,
                mon_h,
            ))
        }

        pub fn start(config: CaptureConfig, extras: CaptureExtras) -> Result<Self> {
            let is_system = crate::service::is_running_as_system();
            if is_system {
                let _ = crate::lock_screen::switch_current_thread_to_input_desktop();
            }
            let com_initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            // Declared FIRST so if any error returns early, all local COM/WGC/D3D11/MF objects
            // created afterwards drop BEFORE `ShutdownGuard` invokes `MFShutdown` & `CoUninitialize`.
            struct ShutdownGuard {
                com_initialized: bool,
                mf_started: bool,
            }
            impl Drop for ShutdownGuard {
                fn drop(&mut self) {
                    unsafe {
                        if self.mf_started {
                            let _ = MFShutdown();
                        }
                        if self.com_initialized {
                            CoUninitialize();
                        }
                    }
                }
            }
            let mut shutdown_guard = ShutdownGuard {
                com_initialized,
                mf_started: false,
            };

            let hmonitor = resolve_target_hmonitor(
                config.prefer_virtual_display,
                extras.target_device_name.as_deref(),
            )
            .ok_or_else(|| anyhow!("no active target monitor found for capture"))?;

            // Under `LocalSystem` (VelaHostService --session-agent), WinRT WGC is blocked by
            // Windows CaptureService isolation, so prefer zero-copy DXGI Desktop Duplication first,
            // then WGC, then GDI->GPU->NVENC fallback (e.g. SYSTEM inside an RDP session).
            // Under normal user sessions, prefer WGC first, falling back to DXGI Desktop Duplication.
            let opened = if is_system {
                match open_dxgi_duplication_for_monitor(hmonitor) {
                    Ok((d, c, dupl, w, h)) => {
                        tracing::info!(
                            "[vela-win-capture] using zero-copy DXGI Desktop Duplication ({w}x{h}, system=true, hide_cursor={})",
                            config.hide_cursor
                        );
                        Ok((
                            d,
                            c,
                            CaptureSource::DxgiDupl {
                                duplication: dupl,
                                last_bgra_tex: None,
                                hide_cursor: config.hide_cursor,
                            },
                            w,
                            h,
                        ))
                    }
                    Err(dupl_err) => {
                        tracing::warn!(
                            "[vela-win-capture] DXGI Desktop Duplication unavailable under SYSTEM ({dupl_err:#}); trying WGC / GDI->NVENC fallback"
                        );
                        Self::open_wgc_source(hmonitor, config.hide_cursor).or_else(|wgc_err| {
                            tracing::warn!(
                                "[vela-win-capture] WGC also unavailable under SYSTEM ({wgc_err:#}); engaging GDI->NVENC fallback"
                            );
                            Self::open_gdi_source(hmonitor)
                        })
                    }
                }
            } else {
                match Self::open_wgc_source(hmonitor, config.hide_cursor) {
                    Ok(ok) => Ok(ok),
                    Err(wgc_err) => {
                        tracing::warn!(
                            "[vela-win-capture] WGC start failed ({wgc_err:#}); trying DXGI Desktop Duplication"
                        );
                        open_dxgi_duplication_for_monitor(hmonitor)
                            .map(|(d, c, dupl, w, h)| {
                                (
                                    d,
                                    c,
                                    CaptureSource::DxgiDupl {
                                        duplication: dupl,
                                        last_bgra_tex: None,
                                        hide_cursor: config.hide_cursor,
                                    },
                                    w,
                                    h,
                                )
                            })
                            .map_err(|_| wgc_err)
                    }
                }
            };

            let (device, context, source, mon_w, mon_h) = opened.context(
                "WGC/DXGI capture start failed (if this Windows host is in a disconnected RDP session 'WinDisc', re-attach the desktop/console or install an IddCx Virtual Display Driver)",
            )?;

            let (enc_width, enc_height) =
                compute_encode_dimensions(mon_w, mon_h, config.width, config.height);

            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.context("MFStartup failed")?;
            shutdown_guard.mf_started = true;

            let dxgi_manager = {
                let mut reset_token = 0u32;
                let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
                if unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt) }.is_ok()
                    && let Some(mgr) = mgr_opt
                    && unsafe { mgr.ResetDevice(&device, reset_token) }.is_ok()
                {
                    Some(mgr)
                } else {
                    None
                }
            };

            let fps = u32::from(config.fps.clamp(15, 120));
            let bitrate_bps = config.bitrate_kbps.saturating_mul(1000).max(500_000);

            // Attempt 10-bit P010 HEVC Main10 when explicitly requested; fall back seamlessly to
            // BT.709 8-bit NV12 if either D3D11 VideoProcessor P010 or the HW MFT rejects it.
            let mut ten_bit_setup = None;
            if wants_p010_hevc(config.codec, extras.color_mode) {
                match GpuYuvConverter::create(
                    &device,
                    &context,
                    u32::from(mon_w),
                    u32::from(mon_h),
                    u32::from(enc_width),
                    u32::from(enc_height),
                    true,
                ) {
                    Ok(p010_conv) => match find_video_encoder_mft(VideoCodec::Hevc) {
                        Ok((mft_try, hw_try)) => match configure_mft(
                            &mft_try,
                            dxgi_manager.as_ref(),
                            u32::from(enc_width),
                            u32::from(enc_height),
                            fps,
                            bitrate_bps,
                            VideoCodec::Hevc,
                            true,
                        ) {
                            Ok((is_async, zc)) => {
                                ten_bit_setup = Some((
                                    Some(p010_conv),
                                    mft_try,
                                    VideoCodec::Hevc,
                                    hw_try,
                                    is_async,
                                    zc,
                                    true,
                                ));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    "[vela-win-capture] 10-bit P010 HEVC MFT rejected ({err:#}); falling back to 8-bit BT.709 NV12"
                                );
                            }
                        },
                        Err(err) => {
                            tracing::warn!(
                                "[vela-win-capture] HEVC MFT unavailable for 10-bit P010 ({err:#}); falling back to 8-bit BT.709 NV12"
                            );
                        }
                    },
                    Err(err) => {
                        tracing::warn!(
                            "[vela-win-capture] D3D11 VideoProcessor P010 unavailable ({err:#}); falling back to 8-bit BT.709 NV12"
                        );
                    }
                }
            }

            let (
                gpu_conv,
                mft,
                active_codec,
                is_hw_encoder,
                is_async_mft,
                dxgi_zero_copy,
                is_ten_bit,
            ) = if let Some(s) = ten_bit_setup {
                s
            } else {
                let gpu_conv = GpuYuvConverter::create(
                    &device,
                    &context,
                    u32::from(mon_w),
                    u32::from(mon_h),
                    u32::from(enc_width),
                    u32::from(enc_height),
                    false,
                )
                .ok();

                // Try preferred codec first; if configure fails (e.g. missing HEVC HW MFT), fall back to H.264.
                let mut attempt_codecs = vec![config.codec];
                if config.codec != VideoCodec::H264 {
                    attempt_codecs.push(VideoCodec::H264);
                }
                let mut selected = None;
                let mut last_err = None;
                for codec_try in attempt_codecs {
                    match find_video_encoder_mft(codec_try) {
                        Ok((mft_try, hw_try)) => {
                            let mgr_arg = if gpu_conv.is_some() {
                                dxgi_manager.as_ref()
                            } else {
                                None
                            };
                            match configure_mft(
                                &mft_try,
                                mgr_arg,
                                u32::from(enc_width),
                                u32::from(enc_height),
                                fps,
                                bitrate_bps,
                                codec_try,
                                false,
                            ) {
                                Ok((is_async, zc)) => {
                                    selected = Some((mft_try, codec_try, hw_try, is_async, zc));
                                    break;
                                }
                                Err(e) => {
                                    last_err = Some(e);
                                }
                            }
                        }
                        Err(e) => {
                            last_err = Some(e);
                        }
                    }
                }
                match selected {
                    Some((mft_s, codec_s, hw_s, async_s, zc_s)) => {
                        (gpu_conv, mft_s, codec_s, hw_s, async_s, zc_s, false)
                    }
                    None => {
                        return Err(last_err
                            .unwrap_or_else(|| anyhow!("no usable Media Foundation encoder MFT")));
                    }
                }
            };

            let event_waiter = if is_async_mft {
                let ev_gen = mft
                    .cast::<IMFMediaEventGenerator>()
                    .context("Async MFT missing IMFMediaEventGenerator")?;
                Some(AsyncMftEventWaiter::new(ev_gen)?)
            } else {
                None
            };

            let resources = WgcMfResources {
                event_waiter,
                mft,
                gpu_conv,
                still_scaler: None,
                staging_yuv: None,
                staging_bgra: None,
                still_staging_bgra: None,
                source,
                _dxgi_manager: dxgi_manager,
                context,
                device,
            };

            // Ownership of MFStartup & CoInitializeEx now transfers to `WgcMfPipeline`.
            let mf_started = shutdown_guard.mf_started;
            let com_initialized = shutdown_guard.com_initialized;
            shutdown_guard.mf_started = false;
            shutdown_guard.com_initialized = false;

            let has_gpu_conv = resources_has_gpu_conv(&resources);
            Ok(Self {
                resources: Some(resources),
                is_async_mft,
                is_hw_encoder,
                dxgi_zero_copy: dxgi_zero_copy && has_gpu_conv,
                is_ten_bit,
                yuv_buf: Vec::new(),
                has_valid_frame: false,
                enc_width,
                enc_height,
                codec: active_codec,
                fps,
                started_at: Instant::now(),
                gop_id: 0,
                frame_id: 0,
                pending_need_input: 0,
                mf_started,
                com_initialized,
            })
        }

        fn res(&self) -> Result<&WgcMfResources> {
            self.resources
                .as_ref()
                .ok_or_else(|| anyhow!("WgcMfPipeline resources already released"))
        }

        fn res_mut(&mut self) -> Result<&mut WgcMfResources> {
            self.resources
                .as_mut()
                .ok_or_else(|| anyhow!("WgcMfPipeline resources already released"))
        }

        pub fn set_hide_cursor(&mut self, hide: bool) {
            if let Some(res) = self.resources.as_mut() {
                match &mut res.source {
                    CaptureSource::Wgc { session, .. } => {
                        let _ = session.SetIsCursorCaptureEnabled(!hide);
                    }
                    CaptureSource::DxgiDupl { hide_cursor, .. } => {
                        *hide_cursor = hide;
                    }
                    CaptureSource::Gdi { .. } => {}
                }
            }
        }

        pub fn set_bitrate_kbps(&mut self, kbps: u32) {
            if let Some(res) = self.resources.as_ref()
                && let Ok(codec_api) = res.mft.cast::<ICodecAPI>()
            {
                let bps = kbps.saturating_mul(1000).clamp(500_000, 60_000_000);
                let v = VARIANT::from(bps);
                unsafe {
                    let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v);
                }
            }
        }

        fn trigger_force_keyframe(&self) {
            if let Some(res) = self.resources.as_ref()
                && let Ok(codec_api) = res.mft.cast::<ICodecAPI>()
            {
                let v = VARIANT::from(1u32);
                unsafe {
                    let _ = codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
                }
            }
        }

        fn convert_src_texture(&mut self, src_tex: &ID3D11Texture2D) -> Result<()> {
            let dxgi_zero_copy = self.dxgi_zero_copy;
            let (readback_info, need_cpu_fallback) = {
                let res = self.res_mut()?;
                if let Some(conv) = &mut res.gpu_conv {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { src_tex.GetDesc(&mut desc) };
                    if (desc.Width != conv.src_w || desc.Height != conv.src_h)
                        && let Ok(rebuilt) = GpuYuvConverter::create(
                            &res.device,
                            &res.context,
                            desc.Width,
                            desc.Height,
                            conv.dst_w,
                            conv.dst_h,
                            conv.is_p010,
                        )
                    {
                        *conv = rebuilt;
                    }
                    let yuv_tex = conv.convert(src_tex)?.clone();
                    let is_p010 = conv.is_p010;
                    ((!dxgi_zero_copy).then_some((yuv_tex, is_p010)), false)
                } else {
                    (None, true)
                }
            };
            if let Some((yuv_tex, is_p010)) = readback_info {
                self.readback_yuv_texture(&yuv_tex, is_p010)?;
            } else if need_cpu_fallback {
                self.readback_bgra_cpu_nv12(src_tex)?;
            }
            self.has_valid_frame = true;
            Ok(())
        }

        pub fn poll_encoded_frame(
            &mut self,
            force_keyframe: bool,
        ) -> Result<Option<EncodedVideoFrame>> {
            let acquired_tex: Option<ID3D11Texture2D> = {
                let res = self.res_mut()?;
                match &mut res.source {
                    CaptureSource::Wgc {
                        frame_pool,
                        last_capture_frame,
                        ..
                    } => {
                        let mut latest_frame = None;
                        while let Ok(frame) = frame_pool.TryGetNextFrame() {
                            latest_frame = Some(frame);
                        }
                        if let Some(frame) = latest_frame {
                            let surface = frame.Surface()?;
                            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                            let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }?;
                            *last_capture_frame = Some(frame);
                            Some(src_tex)
                        } else {
                            None
                        }
                    }
                    CaptureSource::DxgiDupl {
                        duplication,
                        last_bgra_tex,
                        hide_cursor,
                    } => {
                        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                        let mut res_opt: Option<IDXGIResource> = None;
                        let acquire =
                            unsafe { duplication.AcquireNextFrame(0, &mut info, &mut res_opt) };
                        match acquire {
                            Ok(()) => {
                                let should_copy = dxgi_should_process_frame(
                                    info.AccumulatedFrames,
                                    info.LastPresentTime,
                                    last_bgra_tex.is_some(),
                                    *hide_cursor,
                                );
                                let res_tex: Result<Option<ID3D11Texture2D>> = if !should_copy {
                                    Ok(None)
                                } else {
                                    (|| {
                                        if let Some(res_obj) = res_opt {
                                            let src_tex: ID3D11Texture2D = res_obj.cast()?;
                                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                                            unsafe { src_tex.GetDesc(&mut desc) };
                                            let need_alloc = match last_bgra_tex.as_ref() {
                                                None => true,
                                                Some(t) => {
                                                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                                                    unsafe { t.GetDesc(&mut cur) };
                                                    cur.Width != desc.Width
                                                        || cur.Height != desc.Height
                                                        || cur.Format != desc.Format
                                                }
                                            };
                                            if need_alloc {
                                                let mut cdesc = desc;
                                                cdesc.Usage = D3D11_USAGE_DEFAULT;
                                                cdesc.BindFlags = (D3D11_BIND_SHADER_RESOURCE.0
                                                    | D3D11_BIND_RENDER_TARGET.0)
                                                    as u32;
                                                cdesc.CPUAccessFlags = 0;
                                                cdesc.MiscFlags = 0;
                                                let mut copy_tex: Option<ID3D11Texture2D> = None;
                                                unsafe {
                                                    res.device.CreateTexture2D(
                                                        &cdesc,
                                                        None,
                                                        Some(&mut copy_tex),
                                                    )
                                                }?;
                                                *last_bgra_tex = copy_tex;
                                            }
                                            if let Some(dst_tex) = last_bgra_tex.as_ref() {
                                                unsafe {
                                                    res.context.CopyResource(dst_tex, &src_tex);
                                                }
                                                return Ok(Some(dst_tex.clone()));
                                            }
                                        }
                                        Ok(None)
                                    })()
                                };
                                let _ = unsafe { duplication.ReleaseFrame() };
                                res_tex?
                            }
                            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => None,
                            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                                return Err(anyhow!(
                                    "DXGI Desktop Duplication access lost (desktop switched or mode changed)"
                                ));
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                    CaptureSource::Gdi {
                        left,
                        top,
                        width,
                        height,
                        bgra_buf,
                        upload_tex,
                        last_hash,
                        has_frame,
                    } => {
                        capture_monitor_gdi_bgra(*left, *top, *width, *height, bgra_buf)?;
                        let h = fnv1a_sample_hash(bgra_buf);
                        if !*has_frame || h != *last_hash {
                            *last_hash = h;
                            *has_frame = true;
                            let row_pitch = (*width) * 4;
                            let upload_clone = upload_tex.clone();
                            unsafe {
                                res.context.UpdateSubresource(
                                    &upload_clone,
                                    0,
                                    None,
                                    bgra_buf.as_ptr().cast(),
                                    row_pitch,
                                    0,
                                );
                            }
                            Some(upload_clone)
                        } else {
                            None
                        }
                    }
                }
            };

            let got_new_frame = if let Some(tex) = acquired_tex {
                self.convert_src_texture(&tex)?;
                true
            } else {
                false
            };

            if !got_new_frame && !(force_keyframe && self.has_valid_frame) {
                return Ok(None);
            }

            let pts_us = self.started_at.elapsed().as_micros() as u64;
            let sample = self.build_input_sample(pts_us)?;

            if force_keyframe {
                self.trigger_force_keyframe();
            }

            let encoded_payload = if self.is_async_mft {
                self.encode_async(&sample)?
            } else {
                self.encode_sync(&sample)?
            };

            let Some(payload) = encoded_payload else {
                return Ok(None);
            };
            if payload.is_empty() {
                return Ok(None);
            }

            let mut header = make_video_header(
                &mut self.gop_id,
                &mut self.frame_id,
                pts_us,
                self.enc_width,
                self.enc_height,
                self.codec,
                &payload,
            );
            apply_video_color_flags(&mut header, self.is_ten_bit, false);
            Ok(Some(EncodedVideoFrame { header, payload }))
        }

        /// GPU-downscales (when needed) and copies the last captured BGRA frame into `out_buf`,
        /// immediately unmapping D3D11 staging memory so PNG encoding runs 100% off the capture thread.
        pub fn capture_still_raw_into(
            &mut self,
            out_buf: &mut Vec<u8>,
        ) -> Result<Option<(u32, u32, usize, u32)>> {
            let target_cap = u32::from(self.enc_width.max(self.enc_height))
                .min(still_frame::STILL_MAX_LONG_EDGE);
            let res = self.res_mut()?;
            let src_tex: ID3D11Texture2D = match &res.source {
                CaptureSource::Wgc {
                    last_capture_frame, ..
                } => {
                    let Some(frame) = last_capture_frame.as_ref() else {
                        return Ok(None);
                    };
                    let surface = frame.Surface()?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                    unsafe { access.GetInterface() }?
                }
                CaptureSource::DxgiDupl { last_bgra_tex, .. } => {
                    let Some(tex) = last_bgra_tex.as_ref() else {
                        return Ok(None);
                    };
                    tex.clone()
                }
                CaptureSource::Gdi {
                    width,
                    height,
                    bgra_buf,
                    has_frame,
                    ..
                } => {
                    if !*has_frame || bgra_buf.is_empty() {
                        return Ok(None);
                    }
                    out_buf.clear();
                    out_buf.extend_from_slice(bgra_buf);
                    return Ok(Some((*width, *height, (*width as usize) * 4, target_cap)));
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let (cap_w, cap_h) =
                still_frame::cap_still_dimensions(desc.Width, desc.Height, target_cap);

            // GPU-downscale oversized (e.g. 4K) captures via VideoProcessorBlt BEFORE staging readback.
            let copy_source =
                if cap_w > 0 && cap_h > 0 && (cap_w < desc.Width || cap_h < desc.Height) {
                    let need_new_scaler = match res.still_scaler.as_ref() {
                        None => true,
                        Some(s) => {
                            s.src_w != desc.Width
                                || s.src_h != desc.Height
                                || s.dst_w != cap_w
                                || s.dst_h != cap_h
                        }
                    };
                    if need_new_scaler {
                        res.still_scaler = GpuBgraScaler::create(
                            &res.device,
                            &res.context,
                            desc.Width,
                            desc.Height,
                            cap_w,
                            cap_h,
                        )
                        .ok();
                    }
                    match res
                        .still_scaler
                        .as_ref()
                        .and_then(|s| s.scale(&src_tex).ok())
                    {
                        Some(scaled_tex) => scaled_tex,
                        None => src_tex,
                    }
                } else {
                    src_tex
                };

            let mut copy_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { copy_source.GetDesc(&mut copy_desc) };

            let needs_recreate = match &res.still_staging_bgra {
                None => true,
                Some(tex) => {
                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut cur) };
                    cur.Width != copy_desc.Width
                        || cur.Height != copy_desc.Height
                        || cur.Format != copy_desc.Format
                }
            };
            if needs_recreate {
                let mut sdesc = copy_desc;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                res.still_staging_bgra = tex;
            }
            let staging = res
                .still_staging_bgra
                .as_ref()
                .ok_or_else(|| anyhow!("still BGRA staging texture missing"))?
                .clone();

            unsafe { res.context.CopyResource(&staging, &copy_source) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                res.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            }?;
            let row_pitch = mapped.RowPitch as usize;
            let dst_stride = (copy_desc.Width as usize) * 4;
            let height = copy_desc.Height as usize;
            let total_src = row_pitch.saturating_mul(height);
            out_buf.resize(dst_stride.saturating_mul(height), 0);
            let src_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_src) };
            for y in 0..height {
                let s0 = y * row_pitch;
                let d0 = y * dst_stride;
                out_buf[d0..d0 + dst_stride].copy_from_slice(&src_slice[s0..s0 + dst_stride]);
            }
            // Immediately Unmap staging texture BEFORE any PNG encoding begins!
            unsafe { res.context.Unmap(&staging, 0) };

            Ok(Some((
                copy_desc.Width,
                copy_desc.Height,
                dst_stride,
                target_cap,
            )))
        }

        fn build_input_sample(&self, pts_us: u64) -> Result<IMFSample> {
            let res = self.res()?;
            let sample = unsafe { MFCreateSample() }?;
            let duration_100ns = (10_000_000i64 / i64::from(self.fps.max(15))).max(83_333);
            if self.dxgi_zero_copy
                && let Some(conv) = &res.gpu_conv
            {
                let buf = unsafe {
                    MFCreateDXGISurfaceBuffer(
                        &ID3D11Texture2D::IID,
                        conv.current_output_tex(),
                        0,
                        false,
                    )
                }?;
                // NV12 uses 1.5 bytes/px (`w*h*3/2`); P010 uses 3.0 bytes/px (`w*h*3`).
                let yuv_len = if conv.is_p010 {
                    u32::from(self.enc_width) * u32::from(self.enc_height) * 3
                } else {
                    u32::from(self.enc_width) * u32::from(self.enc_height) * 3 / 2
                };
                unsafe {
                    let _ = buf.SetCurrentLength(yuv_len);
                    sample.AddBuffer(&buf)?;
                    sample.SetSampleTime((pts_us * 10) as i64)?;
                    sample.SetSampleDuration(duration_100ns)?;
                }
                return Ok(sample);
            }

            if self.yuv_buf.is_empty() {
                anyhow::bail!("YUV staging buffer is empty");
            }
            let buf = unsafe { MFCreateMemoryBuffer(self.yuv_buf.len() as u32) }?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut dst_ptr, None, None)?;
                std::ptr::copy_nonoverlapping(self.yuv_buf.as_ptr(), dst_ptr, self.yuv_buf.len());
                buf.Unlock()?;
                buf.SetCurrentLength(self.yuv_buf.len() as u32)?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime((pts_us * 10) as i64)?;
                sample.SetSampleDuration(duration_100ns)?;
            }
            Ok(sample)
        }

        fn encode_sync(&mut self, sample: &IMFSample) -> Result<Option<Bytes>> {
            let mft = self.res()?.mft.clone();
            unsafe { mft.ProcessInput(0, sample, 0) }?;
            Self::drain_mft_output(&mft)
        }

        fn encode_async(&mut self, sample: &IMFSample) -> Result<Option<Bytes>> {
            let has_waiter = self
                .resources
                .as_ref()
                .is_some_and(|r| r.event_waiter.is_some());
            if !has_waiter {
                return self.encode_sync(sample);
            }
            let deadline = Instant::now() + Duration::from_millis(80);
            let mut submitted = false;
            let mut latest_output: Option<Bytes> = None;

            // If a prior METransformNeedInput token is already available, submit immediately.
            if self.pending_need_input > 0 {
                self.pending_need_input -= 1;
                let mft = self.res()?.mft.clone();
                unsafe { mft.ProcessInput(0, sample, 0) }?;
                submitted = true;
            }

            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remain_ms = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 80) as u32;
                let (mft, next_ev) = {
                    let res = self.res_mut()?;
                    let mft = res.mft.clone();
                    let ev = res
                        .event_waiter
                        .as_mut()
                        .ok_or_else(|| anyhow!("AsyncMftEventWaiter missing"))?
                        .next_event(remain_ms)?;
                    (mft, ev)
                };
                let Some(ev) = next_ev else {
                    if submitted && latest_output.is_some() {
                        break;
                    }
                    continue;
                };
                let ev_type = unsafe { ev.GetType() }.unwrap_or(0);
                if ev_type == METransformNeedInput.0 as u32 {
                    if !submitted {
                        unsafe { mft.ProcessInput(0, sample, 0) }?;
                        submitted = true;
                    } else {
                        self.pending_need_input = self.pending_need_input.saturating_add(1);
                    }
                } else if ev_type == METransformHaveOutput.0 as u32
                    && let Some(bytes) = Self::drain_mft_output(&mft)?
                {
                    latest_output = Some(bytes);
                    if submitted {
                        break;
                    }
                }
            }
            Ok(latest_output)
        }

        fn drain_mft_output(mft: &IMFTransform) -> Result<Option<Bytes>> {
            let out_info = unsafe { mft.GetOutputStreamInfo(0) }?;
            let mft_provides =
                (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let out_sample = if mft_provides {
                None
            } else {
                let s = unsafe { MFCreateSample() }?;
                let b = unsafe { MFCreateMemoryBuffer(out_info.cbSize.max(512 * 1024)) }?;
                unsafe { s.AddBuffer(&b)? };
                Some(s)
            };

            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status: u32 = 0;
            let out_res = unsafe { mft.ProcessOutput(0, &mut out_buf, &mut status) };
            let produced = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };
            if let Err(err) = out_res {
                if err.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    // Refresh output media type after format negotiation update.
                    if let Ok(new_type) = unsafe { mft.GetOutputAvailableType(0, 0) } {
                        let _ = unsafe { mft.SetOutputType(0, &new_type, 0) };
                    }
                    return Ok(None);
                }
                if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(None);
                }
                // Propagate non-transient MFT / DXGI errors so capture recovery triggers cleanly.
                return Err(err).context("IMFTransform::ProcessOutput failed");
            }
            let Some(encoded_sample) = produced else {
                return Ok(None);
            };
            let contiguous = unsafe { encoded_sample.ConvertToContiguousBuffer() }?;
            let mut raw_ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len: u32 = 0;
            let payload = unsafe {
                contiguous.Lock(&mut raw_ptr, None, Some(&mut cur_len))?;
                let bytes =
                    Bytes::copy_from_slice(std::slice::from_raw_parts(raw_ptr, cur_len as usize));
                let _ = contiguous.Unlock();
                bytes
            };
            Ok(Some(payload))
        }

        fn readback_yuv_texture(&mut self, yuv_tex: &ID3D11Texture2D, is_p010: bool) -> Result<()> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { yuv_tex.GetDesc(&mut desc) };
            let (staging, context) = {
                let res = self.res_mut()?;
                let needs_recreate = match &res.staging_yuv {
                    None => true,
                    Some(tex) => {
                        let mut cur = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut cur) };
                        cur.Width != desc.Width
                            || cur.Height != desc.Height
                            || cur.Format != desc.Format
                    }
                };
                if needs_recreate {
                    let mut sdesc = desc;
                    sdesc.Usage = D3D11_USAGE_STAGING;
                    sdesc.BindFlags = 0;
                    sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    sdesc.MiscFlags = 0;
                    let mut tex: Option<ID3D11Texture2D> = None;
                    unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                    res.staging_yuv = tex;
                }
                let staging = res
                    .staging_yuv
                    .as_ref()
                    .ok_or_else(|| anyhow!("YUV staging texture missing"))?
                    .clone();
                (staging, res.context.clone())
            };
            unsafe { context.CopyResource(&staging, yuv_tex) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
            let w = self.enc_width as usize;
            let h = self.enc_height as usize;
            let row_bytes = if is_p010 { w * 2 } else { w };
            let pitch = mapped.RowPitch as usize;
            let uv_rows = h / 2;
            self.yuv_buf.resize(row_bytes * (h + uv_rows), 0);
            let src_total = pitch.saturating_mul(h + uv_rows);
            let src = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), src_total) };
            for row in 0..(h + uv_rows) {
                let s0 = row * pitch;
                let d0 = row * row_bytes;
                self.yuv_buf[d0..d0 + row_bytes].copy_from_slice(&src[s0..s0 + row_bytes]);
            }
            unsafe { context.Unmap(&staging, 0) };
            Ok(())
        }

        fn readback_bgra_cpu_nv12(&mut self, src_tex: &ID3D11Texture2D) -> Result<()> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let (staging, context) = {
                let res = self.res_mut()?;
                let needs_recreate = match &res.staging_bgra {
                    None => true,
                    Some(tex) => {
                        let mut cur = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut cur) };
                        cur.Width != desc.Width || cur.Height != desc.Height
                    }
                };
                if needs_recreate {
                    let mut sdesc = desc;
                    sdesc.Usage = D3D11_USAGE_STAGING;
                    sdesc.BindFlags = 0;
                    sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    sdesc.MiscFlags = 0;
                    let mut tex: Option<ID3D11Texture2D> = None;
                    unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                    res.staging_bgra = tex;
                }
                let staging = res
                    .staging_bgra
                    .as_ref()
                    .ok_or_else(|| anyhow!("BGRA staging texture missing"))?
                    .clone();
                (staging, res.context.clone())
            };
            unsafe { context.CopyResource(&staging, src_tex) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
            let row_pitch = mapped.RowPitch as usize;
            let total = row_pitch.saturating_mul(desc.Height as usize);
            let bgra_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            bgra_to_nv12_bt709_full(
                bgra_slice,
                (desc.Width as usize).min(self.enc_width as usize),
                (desc.Height as usize).min(self.enc_height as usize),
                row_pitch,
                &mut self.yuv_buf,
            );
            unsafe { context.Unmap(&staging, 0) };
            Ok(())
        }
    }

    fn resources_has_gpu_conv(res: &WgcMfResources) -> bool {
        res.gpu_conv.is_some()
    }

    impl Drop for WgcMfPipeline {
        fn drop(&mut self) {
            if let Some(mut res) = self.resources.take() {
                let _ = unsafe { res.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
                if let CaptureSource::Wgc {
                    frame_pool,
                    session,
                    last_capture_frame,
                } = &mut res.source
                {
                    *last_capture_frame = None;
                    let _ = session.Close();
                    let _ = frame_pool.Close();
                }
                // Drop EVERY COM, WinRT/WGC, D3D11, DXGI, and Media Foundation interface
                // strictly BEFORE `MFShutdown()` and `CoUninitialize()`.
                drop(res);
            }
            unsafe {
                if self.mf_started {
                    let _ = MFShutdown();
                }
                if self.com_initialized {
                    CoUninitialize();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_encode_dimensions_preserves_aspect_and_caps_4k_cleanly() {
        // 4K physical monitor -> MatePad 11 (2560x1600): caps long edge at 2560, exact 16:9 -> 2560x1440
        assert_eq!(
            compute_encode_dimensions(3840, 2160, 2560, 1600),
            (2560, 1440)
        );
        // 1080p monitor -> never upscaled
        assert_eq!(
            compute_encode_dimensions(1920, 1080, 2560, 1600),
            (1920, 1080)
        );
        // 4K monitor + 4K client -> native 4K
        assert_eq!(
            compute_encode_dimensions(3840, 2160, 3840, 2160),
            (3840, 2160)
        );
        // Unspecified client (0x0) -> defaults to 2560 cap
        assert_eq!(compute_encode_dimensions(3840, 2160, 0, 0), (2560, 1440));
    }

    #[test]
    fn bgra_to_nv12_bt709_full_produces_expected_luma_and_chroma() {
        let white = [255u8; 2 * 2 * 4];
        let mut nv12 = Vec::new();
        bgra_to_nv12_bt709_full(&white, 2, 2, 8, &mut nv12);
        assert_eq!(nv12.len(), 6);
        assert!(nv12[..4].iter().all(|&y| y >= 253));
        assert!((126..=130).contains(&nv12[4]));
        assert!((126..=130).contains(&nv12[5]));

        let black = [0u8; 2 * 2 * 4];
        bgra_to_nv12_bt709_full(&black, 2, 2, 8, &mut nv12);
        assert_eq!(&nv12[..4], &[0, 0, 0, 0]);
        assert_eq!(&nv12[4..6], &[128, 128]);
    }

    #[test]
    fn detects_annexb_keyframes_for_h264_and_hevc() {
        let h264_idr = b"\x00\x00\x00\x01\x67sps\x00\x00\x00\x01\x65idr";
        let h264_p = b"\x00\x00\x00\x01\x41pslice";
        assert!(is_annexb_keyframe(VideoCodec::H264, h264_idr));
        assert!(!is_annexb_keyframe(VideoCodec::H264, h264_p));

        let hevc_idr = b"\x00\x00\x00\x01\x26\x01idr";
        let hevc_p = b"\x00\x00\x00\x01\x02\x01trail";
        assert!(is_annexb_keyframe(VideoCodec::Hevc, hevc_idr));
        assert!(!is_annexb_keyframe(VideoCodec::Hevc, hevc_p));
    }

    #[test]
    fn make_video_header_bumps_gop_only_on_keyframes() {
        let mut gop = 0;
        let mut frame = 0;
        let h1 = make_video_header(
            &mut gop,
            &mut frame,
            1000,
            1920,
            1080,
            VideoCodec::H264,
            b"\x00\x00\x00\x01\x65idr",
        );
        assert_eq!(h1.gop_id, 1);
        assert_eq!(h1.frame_id, 1);
        assert!(h1.is_keyframe());

        let h2 = make_video_header(
            &mut gop,
            &mut frame,
            2000,
            1920,
            1080,
            VideoCodec::H264,
            b"\x00\x00\x00\x01\x41p",
        );
        assert_eq!(h2.gop_id, 1);
        assert_eq!(h2.frame_id, 2);
        assert!(!h2.is_keyframe());
    }

    #[test]
    fn capture_control_clamps_and_tracks_keyframe_generation() {
        let ctrl = CaptureControl::new(120, 45_000, true);
        assert_eq!(ctrl.target_fps(), 120);
        assert_eq!(ctrl.target_bitrate_kbps(), 45_000);
        assert!(ctrl.hide_cursor());
        let g0 = ctrl.keyframe_generation();
        ctrl.request_keyframe();
        assert_eq!(ctrl.keyframe_generation(), g0 + 1);
        ctrl.set_target_fps(240);
        assert_eq!(ctrl.target_fps(), 120);
    }

    #[test]
    fn video_color_mode_parses_wire_strings_and_gates_p010_hevc() {
        assert_eq!(VideoColorMode::from_wire("auto"), VideoColorMode::Auto);
        assert_eq!(VideoColorMode::from_wire(""), VideoColorMode::Auto);
        assert_eq!(
            VideoColorMode::from_wire("10bit_420"),
            VideoColorMode::Hdr10Bit420
        );
        assert_eq!(
            VideoColorMode::from_wire(" 10BIT "),
            VideoColorMode::Hdr10Bit420
        );
        assert_eq!(VideoColorMode::from_wire("444"), VideoColorMode::Chroma444);
        assert_eq!(
            VideoColorMode::from_wire("8bit_420"),
            VideoColorMode::Sdr8Bit420
        );
        assert_eq!(VideoColorMode::Hdr10Bit420.as_wire(), "10bit_420");
        assert_eq!(VideoColorMode::Auto.as_wire(), "auto");

        assert!(wants_p010_hevc(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420
        ));
        assert!(!wants_p010_hevc(
            VideoCodec::H264,
            VideoColorMode::Hdr10Bit420
        ));
        assert!(!wants_p010_hevc(VideoCodec::Hevc, VideoColorMode::Auto));
        assert!(!wants_p010_hevc(
            VideoCodec::Hevc,
            VideoColorMode::Sdr8Bit420
        ));
    }

    #[test]
    fn apply_video_color_flags_preserves_keyframe_bit_and_sets_ten_bit() {
        let mut gop = 0;
        let mut frame = 0;
        let mut hdr = make_video_header(
            &mut gop,
            &mut frame,
            1000,
            2560,
            1440,
            VideoCodec::Hevc,
            b"\x00\x00\x00\x01\x26\x01idr",
        );
        assert!(hdr.is_keyframe());
        assert!(!hdr.is_ten_bit());

        apply_video_color_flags(&mut hdr, true, false);
        assert!(hdr.is_keyframe());
        assert!(hdr.is_ten_bit());
        assert!(!hdr.is_chroma_444());

        apply_video_color_flags(&mut hdr, false, true);
        assert!(hdr.is_keyframe());
        assert!(hdr.is_ten_bit());
        assert!(hdr.is_chroma_444());
    }

    #[test]
    fn capture_extras_defaults_and_non_windows_gdi_returns_clean_error() {
        let extras = CaptureExtras::default();
        assert_eq!(extras.color_mode, VideoColorMode::Auto);
        assert_eq!(extras.target_device_name, None);

        #[cfg(not(windows))]
        {
            assert!(capture_gdi_desktop_bgra().is_err());
            assert!(capture_gdi_still_frame(1, 1).is_err());
        }
    }

    #[test]
    fn capture_retry_logging_and_consecutive_error_thresholds_work_as_designed() {
        assert!(!should_log_capture_retry(0));
        assert!(should_log_capture_retry(1));
        for attempt in 2..=9 {
            assert!(!should_log_capture_retry(attempt));
        }
        assert!(should_log_capture_retry(10));
        for attempt in 11..=19 {
            assert!(!should_log_capture_retry(attempt));
        }
        assert!(should_log_capture_retry(20));
        assert!(should_log_capture_retry(100));

        assert_eq!(CAPTURE_CONSECUTIVE_ERROR_THRESHOLD, 3);
        assert!(!should_restart_pipeline_after_error(0));
        assert!(!should_restart_pipeline_after_error(1));
        assert!(!should_restart_pipeline_after_error(2));
        assert!(should_restart_pipeline_after_error(3));
        assert!(should_restart_pipeline_after_error(4));

        // Fast 80ms retry for first 6 start attempts, then 500ms thereafter.
        for attempt in 1..=6 {
            assert_eq!(
                capture_start_retry_delay(attempt),
                std::time::Duration::from_millis(80)
            );
        }
        assert_eq!(
            capture_start_retry_delay(7),
            std::time::Duration::from_millis(500)
        );
        assert_eq!(
            capture_start_retry_delay(20),
            std::time::Duration::from_millis(500)
        );

        // Interruptible sleep must return immediately when already cancelled.
        let started = std::time::Instant::now();
        sleep_interruptible(CAPTURE_START_RETRY_DELAY, CAPTURE_RETRY_SLICE, || true);
        assert!(started.elapsed() < std::time::Duration::from_millis(50));
    }

    #[cfg(not(windows))]
    #[test]
    fn spawn_capture_loop_keeps_retrying_until_stopped_cleanly() {
        let control = CaptureControl::new(60, 20_000, false);
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let handle = spawn_capture_loop_with_still(
            CaptureConfig::default(),
            CaptureExtras::default(),
            Arc::clone(&control),
            tx,
            None,
        );
        // Thread stays alive in the retry backoff rather than exiting permanently on first start failure.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!handle.is_finished());

        let stop_at = std::time::Instant::now();
        control.stop();
        handle.join().expect("capture thread should exit cleanly");
        assert!(stop_at.elapsed() < std::time::Duration::from_millis(250));
    }

    #[test]
    fn dxgi_pointer_only_frames_skipped_when_hide_cursor_enabled_and_pacer_bounds_120hz() {
        assert_eq!(YUV_RING_SLOTS, 3);
        // Initial frame must always be processed even if LastPresentTime == 0.
        assert!(dxgi_should_process_frame(0, 0, false, true));
        // Subsequent pointer-only updates must be skipped when hide_cursor is enabled.
        assert!(!dxgi_should_process_frame(0, 0, true, true));
        // Real desktop updates must always be processed.
        assert!(dxgi_should_process_frame(1, 0, true, true));
        assert!(dxgi_should_process_frame(0, 12345, true, true));

        let now = std::time::Instant::now();
        let budget = std::time::Duration::from_micros(8_333);
        let mut deadline = now + budget;
        let wait = compute_next_frame_wait(now, &mut deadline, budget).unwrap();
        assert_eq!(wait, std::time::Duration::from_millis(8));
        assert_eq!(
            compute_next_frame_wait(now + budget, &mut deadline, budget),
            None
        );

        let pacer = HighResPacer::new();
        pacer.wait(std::time::Duration::from_millis(1));
    }
}
