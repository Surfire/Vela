//! D3D11 GPU VideoProcessor 3-slot NV12/P010 color-space converter (`GpuYuvConverter`),
//! HDR FP16/BGRA8 still-frame GPU scaler (`GpuBgraScaler`), D3D11 device creation helpers,
//! honest [`CaptureColorProfile`] negotiation, and CPU BT.709 NV12 fallback.

use super::VideoColorMode;
use super::sources::{DirtyRect, is_dirty_area_below_full_copy_threshold};
use vela_protocol::VideoCodec;

/// Number of D3D11 NV12/P010 output textures cycled in `GpuYuvConverter` so pipelined Async HW
/// MFT encoders (NVENC/AMF/QSV) never read a surface while the next frame is blitting into it.
pub const YUV_RING_SLOTS: usize = 3;

/// Per-slot damage tracker for the 3-slot `GpuYuvConverter` NV12/P010 ring buffer.
///
/// Because each ring slot is reused every `YUV_RING_SLOTS` frames, restricting a blit/shader pass
/// to a partial dirty rectangle is ONLY safe when EVERY slot accumulates the union of all dirty
/// rects since that slot was last written. On any full-frame update, scaled conversion
/// (`src != dst`), or accumulated slot dirty area `>= 60%`, that slot falls back cleanly to a
/// full-frame blit/draw so triple-buffered surfaces never suffer stale-region ghosting.
#[derive(Clone, Debug)]
pub struct GpuYuvSlotDamageTracker {
    slot_needs_full: Vec<bool>,
    slot_dirty_union: Vec<Option<DirtyRect>>,
}

impl GpuYuvSlotDamageTracker {
    pub fn new(slot_count: usize) -> Self {
        let count = slot_count.max(1);
        Self {
            slot_needs_full: vec![true; count],
            slot_dirty_union: vec![None; count],
        }
    }

    pub fn invalidate_all(&mut self) {
        self.slot_needs_full.fill(true);
        self.slot_dirty_union.fill(None);
    }

    /// Records incoming frame damage across every ring slot, then resolves the exact even-aligned
    /// dirty region (`Some(rect)`) or full-frame (`None`) required to bring `slot_idx` up to date
    /// and marks `slot_idx` clean.
    pub fn resolve_slot_region(
        &mut self,
        slot_idx: usize,
        incoming_dirty: Option<DirtyRect>,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Option<DirtyRect> {
        let count = self.slot_needs_full.len();
        if slot_idx >= count {
            return None;
        }
        match incoming_dirty {
            None => self.invalidate_all(),
            Some(rect) => {
                for s in 0..count {
                    if !self.slot_needs_full[s] {
                        self.slot_dirty_union[s] = Some(match self.slot_dirty_union[s] {
                            Some(prev) => prev.union(rect),
                            None => rect,
                        });
                    }
                }
            }
        }

        let needs_full = self.slot_needs_full[slot_idx];
        let accumulated = self.slot_dirty_union[slot_idx].take();
        self.slot_needs_full[slot_idx] = false;

        // Only restrict sub-rect conversion on 1:1 unscaled passes; scaled passes convert full
        // frame to guarantee zero bilinear/chroma boundary filter bleed.
        if needs_full || src_w != dst_w || src_h != dst_h {
            return None;
        }
        let aligned = accumulated?.align_even_for_yuv420(dst_w, dst_h)?;
        if is_dirty_area_below_full_copy_threshold(aligned.area(), dst_w, dst_h) {
            Some(aligned)
        } else {
            None
        }
    }
}

/// Clockwise rotation required to normalize an unrotated DXGI Desktop Duplication scanout surface
/// (`IDXGIOutputDuplication::AcquireNextFrame`) into upright desktop coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureRotation {
    #[default]
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl CaptureRotation {
    /// Parses a raw Win32 `DXGI_MODE_ROTATION` value (`1=Identity`, `2=90`, `3=180`, `4=270`).
    pub const fn from_dxgi_raw(raw: i32) -> Option<Self> {
        match raw {
            1 => Some(Self::Identity),
            2 => Some(Self::Rotate90),
            3 => Some(Self::Rotate180),
            4 => Some(Self::Rotate270),
            _ => None,
        }
    }

    pub const fn is_identity(self) -> bool {
        matches!(self, Self::Identity)
    }

    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Rotate90 | Self::Rotate270)
    }

    pub const fn degrees_cw(self) -> u16 {
        match self {
            Self::Identity => 0,
            Self::Rotate90 => 90,
            Self::Rotate180 => 180,
            Self::Rotate270 => 270,
        }
    }

    /// Returns upright output `(width, height)` for an input scanout surface of `(src_w, src_h)`.
    pub const fn output_dimensions(self, src_w: u32, src_h: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (src_h, src_w)
        } else {
            (src_w, src_h)
        }
    }
}

/// Resolves the exact [`CaptureRotation`] to apply to an acquired DXGI Desktop Duplication surface.
///
/// Prefers `dupl_rotation_raw` (`DXGI_OUTDUPL_DESC.Rotation`), falling back to `output_rotation_raw`
/// (`DXGI_OUTPUT_DESC.Rotation`). Guards against double-rotation on any indirect display driver that
/// already pre-rotates its scanout surface to match `DesktopCoordinates` (`tex_w == mon_w && tex_h == mon_h`).
pub const fn resolve_dxgi_capture_rotation(
    dupl_rotation_raw: i32,
    output_rotation_raw: i32,
    tex_w: u32,
    tex_h: u32,
    mon_w: u32,
    mon_h: u32,
) -> CaptureRotation {
    let raw_rot = match CaptureRotation::from_dxgi_raw(dupl_rotation_raw) {
        Some(r) => r,
        None => match CaptureRotation::from_dxgi_raw(output_rotation_raw) {
            Some(r) => r,
            None => CaptureRotation::Identity,
        },
    };
    if raw_rot.swaps_axes() && mon_w != mon_h && tex_w == mon_w && tex_h == mon_h {
        return CaptureRotation::Identity;
    }
    raw_rot
}

/// Exact integer pixel mapping from upright destination `(dst_x, dst_y)` back to unrotated scanout
/// `(src_x, src_y)` matching `ROTATION_SHADER_HLSL` bit-for-bit across all 4 orientations.
pub fn map_rotated_pixel_to_source(
    rotation: CaptureRotation,
    src_w: u32,
    src_h: u32,
    dst_x: u32,
    dst_y: u32,
) -> (u32, u32) {
    let max_x = src_w.saturating_sub(1);
    let max_y = src_h.saturating_sub(1);
    match rotation {
        CaptureRotation::Identity => (dst_x.min(max_x), dst_y.min(max_y)),
        // DMDO_90 / DXGI_MODE_ROTATION_ROTATE90: desktop bottom (taskbar) lies along scanout right
        // edge (x = W-1), Start at (W-1, H-1), clock at (W-1, 0) -> rotate 90 deg CW to upright.
        CaptureRotation::Rotate90 => (dst_y.min(max_x), max_y.saturating_sub(dst_x.min(max_y))),
        CaptureRotation::Rotate180 => (
            max_x.saturating_sub(dst_x.min(max_x)),
            max_y.saturating_sub(dst_y.min(max_y)),
        ),
        // DMDO_270 / DXGI_MODE_ROTATION_ROTATE270: rotate 270 deg CW (90 deg CCW) to upright.
        CaptureRotation::Rotate270 => (max_x.saturating_sub(dst_y.min(max_x)), dst_x.min(max_y)),
    }
}

/// Resolved, honest active color & subsampling profile for the Windows capture/encode pipeline.
///
/// Media Foundation's standard hardware NV12/P010 pipeline produces 4:2:0 output; therefore
/// `is_chroma_444()` honestly reports `false` (never claiming 4:4:4 when outputting NV12/P010).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureColorProfile {
    /// 8-bit NV12 4:2:0 SDR BT.709 Studio-Range (`DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709`)
    /// matching hardware NVENC/AMF/QSV Media Foundation VUI (`video_full_range_flag = 0`).
    Sdr8Bit420Bt709,
    /// 10-bit P010 4:2:0 SDR BT.709 Studio-Range (`DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709`, HEVC Main10).
    Sdr10Bit420Bt709,
    /// 10-bit P010 4:2:0 HDR10 PQ BT.2020 (`DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020`, HEVC Main10).
    Hdr10Bit420PqBt2020,
}

impl CaptureColorProfile {
    /// Returns `true` when this profile uses 10-bit `P010` + HEVC Main10.
    pub const fn is_ten_bit(self) -> bool {
        matches!(self, Self::Sdr10Bit420Bt709 | Self::Hdr10Bit420PqBt2020)
    }

    /// Returns `true` when this profile encodes ST.2084 PQ BT.2020 HDR VUI metadata.
    pub const fn is_hdr_pq(self) -> bool {
        matches!(self, Self::Hdr10Bit420PqBt2020)
    }

    /// Honestly reports whether the video bitstream uses 4:4:4 chroma subsampling.
    /// Windows MF NV12/P010 encodes 4:2:0 (crisp 4:4:4 text is provided via lossless StillFrame).
    pub const fn is_chroma_444(self) -> bool {
        false
    }

    /// Returns `true` when capture should prefer `R16G16B16A16_FLOAT` linear scRGB surfaces
    /// (falling back to `B8G8R8A8_UNORM` if unsupported by WGC/DXGI).
    pub const fn wants_fp16_capture(self) -> bool {
        self.is_hdr_pq()
    }

    /// Concise human/log identifier for telemetry & diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sdr8Bit420Bt709 => "8bit_420_bt709",
            Self::Sdr10Bit420Bt709 => "10bit_420_bt709",
            Self::Hdr10Bit420PqBt2020 => "10bit_420_hdr_pq_bt2020",
        }
    }
}

/// Resolves the target [`CaptureColorProfile`] from negotiated codec, requested [`VideoColorMode`],
/// and live desktop HDR state (`IDXGIOutput6::GetDesc1()`).
///
/// - When `VideoColorMode::Hdr10Bit420` is requested with HEVC on an active HDR desktop (or
///   `VideoColorMode::Auto` on an active HDR desktop with HEVC), selects
///   [`CaptureColorProfile::Hdr10Bit420PqBt2020`] (FP16 linear scRGB capture -> BT.2020 PQ P010).
/// - When `VideoColorMode::Hdr10Bit420` is requested with HEVC on an SDR desktop, selects
///   [`CaptureColorProfile::Sdr10Bit420Bt709`] (HEVC Main10 P010 BT.709 Studio-Range, eliminating
///   8-bit gradient banding without falsely tagging an SDR desktop as BT.2020 PQ HDR).
/// - When `VideoColorMode::Chroma444` is requested on Windows MF NV12/P010, honestly resolves to
///   [`CaptureColorProfile::Sdr8Bit420Bt709`] (4:2:0) rather than misreporting 4:4:4 flags.
/// - [`CaptureColorProfile::Sdr10Bit420Bt709`] is intentionally gated off for `VideoColorMode::Auto`
///   SDR desktops: several Android hardware HEVC decoders only validate 10-bit Main10 for HDR10 PQ
///   BT.2020 or apply erroneous HDR tone-mapping to SDR 10-bit streams, so SDR desktops stay on
///   universally safe 8-bit BT.709 NV12 until an explicit client-verified SDR-10bit mode is opted in.
/// - H.264 always resolves to [`CaptureColorProfile::Sdr8Bit420Bt709`].
pub fn resolve_capture_color_profile(
    codec: VideoCodec,
    requested: VideoColorMode,
    desktop_is_hdr: bool,
) -> CaptureColorProfile {
    if codec != VideoCodec::Hevc {
        return CaptureColorProfile::Sdr8Bit420Bt709;
    }
    match requested {
        VideoColorMode::Hdr10Bit420 if desktop_is_hdr => CaptureColorProfile::Hdr10Bit420PqBt2020,
        VideoColorMode::Hdr10Bit420 => CaptureColorProfile::Sdr10Bit420Bt709,
        VideoColorMode::Auto if desktop_is_hdr => CaptureColorProfile::Hdr10Bit420PqBt2020,
        VideoColorMode::Auto | VideoColorMode::Sdr8Bit420 | VideoColorMode::Chroma444 => {
            CaptureColorProfile::Sdr8Bit420Bt709
        }
    }
}

/// Returns `true` when 10-bit `P010` HEVC Main10 encoding should be attempted for an SDR desktop.
pub fn wants_p010_hevc(codec: VideoCodec, color_mode: VideoColorMode) -> bool {
    resolve_capture_color_profile(codec, color_mode, false).is_ten_bit()
}

/// Returns `true` when capture sources (WGC / DXGI) should request `R16G16B16A16_FLOAT` first.
pub fn wants_fp16_surface_capture(
    codec: VideoCodec,
    color_mode: VideoColorMode,
    desktop_is_hdr: bool,
) -> bool {
    desktop_is_hdr
        || resolve_capture_color_profile(codec, color_mode, desktop_is_hdr).wants_fp16_capture()
}

/// Pure-Rust description of the D3D11 VideoProcessor input/output color spaces chosen for a
/// `(CaptureColorProfile, src_is_fp16)` pair (unit-tested on all platforms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoProcessorColorPlan {
    pub input_is_fp16: bool,
    pub input_is_scrgb_g10: bool,
    pub output_is_p010: bool,
    pub output_is_pq_bt2020: bool,
}

/// Computes the exact D3D11 VideoProcessor color-space plan from the active profile and input
/// surface format.
pub const fn plan_video_processor_colors(
    profile: CaptureColorProfile,
    src_is_fp16: bool,
) -> VideoProcessorColorPlan {
    VideoProcessorColorPlan {
        input_is_fp16: src_is_fp16,
        input_is_scrgb_g10: src_is_fp16,
        output_is_p010: profile.is_ten_bit(),
        output_is_pq_bt2020: profile.is_hdr_pq(),
    }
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

/// Converts a top-down BGRA8 frame into NV12 using ITU-R BT.709 Studio-Range
/// (`Y: [16, 235]`, `Cb/Cr: [16, 240]`) matching hardware Media Foundation MFT VUI (`color_range=tv`).
pub fn bgra_to_nv12_bt709_studio(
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
            let y = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235);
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
            let cb = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240);
            let cr = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240);
            uv_row[col] = cb as u8;
            uv_row[col + 1] = cr as u8;
        }
    }
}

/// Reference pure-Rust scRGB linear (`1.0 = 80 nits`, Rec.709 primaries) to ITU-R BT.2020 NCL
/// studio-range 10-bit PQ (SMPTE ST.2084) P010 code values `(y16, cb16, cr16)` matching our D3D11
/// HLSL shader (`HDR_SHADER_HLSL`) bit-for-bit.
///
/// Returned values are top-10-bit aligned inside `u16` (`val10 << 6`, matching `DXGI_FORMAT_P010`).
pub fn scrgb_linear_to_bt2020_pq_p010(r709: f32, g709: f32, b709: f32) -> (u16, u16, u16) {
    let r = r709.max(0.0);
    let g = g709.max(0.0);
    let b = b709.max(0.0);

    // ITU-R BT.2087 Rec.709 -> Rec.2020 linear primary matrix.
    let r2020 = 0.627_404 * r + 0.329_282 * g + 0.043_313_6 * b;
    let g2020 = 0.069_097 * r + 0.919_54 * g + 0.011_361_2 * b;
    let b2020 = 0.016_391_6 * r + 0.088_013_2 * g + 0.895_595 * b;

    // Normalize scRGB (1.0 = 80 nits) into SMPTE ST.2084 [0..1] (= 0..10,000 nits).
    let pq = |lin: f32| -> f32 {
        let l = (lin.max(0.0) * (80.0 / 10_000.0)).clamp(0.0, 1.0);
        if l <= 0.0 {
            return 0.0;
        }
        const M1: f32 = 2610.0 / 16384.0;
        const M2: f32 = 2523.0 / 32.0;
        const C1: f32 = 3424.0 / 4096.0;
        const C2: f32 = 2413.0 / 128.0;
        const C3: f32 = 2392.0 / 128.0;
        let lm1 = l.powf(M1);
        ((C1 + C2 * lm1) / (1.0 + C3 * lm1))
            .powf(M2)
            .clamp(0.0, 1.0)
    };

    let pr = pq(r2020);
    let pg = pq(g2020);
    let pb = pq(b2020);

    // ITU-R BT.2020 NCL luminance & chroma (Kr = 0.2627, Kg = 0.6780, Kb = 0.0593).
    let y_full = 0.2627 * pr + 0.6780 * pg + 0.0593 * pb;
    let cb_full = (pb - y_full) / 1.8814;
    let cr_full = (pr - y_full) / 1.4746;

    // Studio-range 10-bit code values (Y: 64..=940, Cb/Cr: 64..=960) top-aligned in 16-bit P010.
    let y10 = (64.0 + y_full * 876.0).round().clamp(64.0, 940.0) as u16;
    let cb10 = (512.0 + cb_full * 896.0).round().clamp(64.0, 960.0) as u16;
    let cr10 = (512.0 + cr_full * 896.0).round().clamp(64.0, 960.0) as u16;
    (y10 << 6, cb10 << 6, cr10 << 6)
}

/// Default Windows SDR content white level in nits when CCD `GET_SDR_WHITE_LEVEL` is unavailable
/// (Windows 11 HDR default SDR brightness slider ≈ 200 nits).
pub const DEFAULT_SDR_WHITE_NITS: f32 = 200.0;

/// Pure-Rust reference tone mapper converting linear scRGB (`1.0 = 80 nits`, Rec.709 primaries)
/// into display-encoded sRGB `[0.0, 1.0]` using a luminance-preserving Reinhard-Jodie highlight
/// rolloff normalized by Windows' live `sdr_white_nits` (`80..=480` nits).
///
/// Matches `scrgb_tonemap_srgb()` in `HDR_SHADER_HLSL` bit-for-bit:
/// - Below the soft knee (`0.85` of SDR paper white, covering `~93%` of sRGB tonal steps), output
///   is strictly 1:1 linear with zero contrast or chromaticity distortion.
/// - Between `0.85` and `1.0` (SDR white), pure peak-ratio scaling preserves exact hue (`0%` hue
///   shift) while maintaining crisp SDR desktop white (`~0.966` sRGB) across every Windows SDR
///   brightness slider setting (`80..=480` nits).
/// - Above `1.0` (HDR specular peaks), smoothly blends peak-ratio scaling with luminance-preserving
///   Reinhard-Jodie rolloff so highlights compress asymptotically toward `1.0` without clipping or
///   channel-clip hue twists.
pub fn scrgb_tonemap_srgb(r709: f32, g709: f32, b709: f32, sdr_white_nits: f32) -> (f32, f32, f32) {
    let sdr_nits = if sdr_white_nits.is_finite() {
        sdr_white_nits.clamp(80.0, 480.0)
    } else {
        DEFAULT_SDR_WHITE_NITS
    };
    let sdr_scale = sdr_nits / 80.0;
    let r = r709.max(0.0) / sdr_scale;
    let g = g709.max(0.0) / sdr_scale;
    let b = b709.max(0.0) / sdr_scale;

    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 1.0 - KNEE;
    let rolloff = |x: f32| -> f32 {
        if x <= KNEE {
            x
        } else {
            let d = x - KNEE;
            KNEE + HEADROOM * (d / (d + HEADROOM))
        }
    };

    let max_c = r.max(g).max(b);
    let (mr, mg, mb) = if max_c <= KNEE {
        (r, g, b)
    } else {
        let peak_scale = rolloff(max_c) / max_c;
        let pr = r * peak_scale;
        let pg = g * peak_scale;
        let pb = b * peak_scale;

        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(1e-6);
        let luma_scale = rolloff(luma) / luma;
        let lr = (r * luma_scale).clamp(0.0, 1.0);
        let lg = (g * luma_scale).clamp(0.0, 1.0);
        let lb = (b * luma_scale).clamp(0.0, 1.0);

        let hdr_t = ((max_c - 1.0) / (max_c + 1.0)).clamp(0.0, 0.35);
        (
            pr + (lr - pr) * hdr_t,
            pg + (lg - pg) * hdr_t,
            pb + (lb - pb) * hdr_t,
        )
    };

    let to_srgb = |x: f32| -> f32 {
        let v = x.clamp(0.0, 1.0);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            (1.055 * v.max(1e-6).powf(1.0 / 2.4) - 0.055).clamp(0.0, 1.0)
        }
    };
    (to_srgb(mr), to_srgb(mg), to_srgb(mb))
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        CaptureColorProfile, CaptureRotation, DEFAULT_SDR_WHITE_NITS, GpuYuvSlotDamageTracker,
        YUV_RING_SLOTS, plan_video_processor_colors,
    };
    use crate::capture::sources::DirtyRect;
    use anyhow::{Context, Result, anyhow};
    use std::mem::ManuallyDrop;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HMODULE, RECT};
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
        D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D,
        ID3DBlob,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
        D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_VIEW_DESC,
        D3D11_RENDER_TARGET_VIEW_DESC_0, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SAMPLER_DESC,
        D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
        D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_RTV, D3D11_TEX2D_SRV, D3D11_TEX2D_VPIV,
        D3D11_TEX2D_VPOV, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
        D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D,
        D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Buffer, ID3D11Device,
        ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RasterizerState,
        ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
        ID3D11VertexShader, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
        ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
        ID3D11VideoProcessorOutputView,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{HRESULT, Interface, s, w};

    const MAX_CACHED_INPUT_VIEWS: usize = 8;
    const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;

    const HDR_SHADER_HLSL: &str = r#"
Texture2D<float4> g_src : register(t0);
SamplerState g_sampler : register(s0);

cbuffer TonemapParams : register(b0) {
    float g_sdr_white_nits;
    float3 g_tonemap_pad;
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_fullscreen(uint id : SV_VertexID) {
    VsOut o;
    o.uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(o.uv.x * 2.0 - 1.0, 1.0 - o.uv.y * 2.0, 0.0, 1.0);
    return o;
}

float3 scrgb_to_pq_bt2020(float3 rgb709) {
    float3 c = max(rgb709, 0.0);
    float3 rgb2020 = float3(
        0.6274040 * c.r + 0.3292820 * c.g + 0.0433136 * c.b,
        0.0690970 * c.r + 0.9195400 * c.g + 0.0113612 * c.b,
        0.0163916 * c.r + 0.0880132 * c.g + 0.8955950 * c.b
    );
    float3 L = saturate(rgb2020 * (80.0 / 10000.0));
    const float M1 = 2610.0 / 16384.0;
    const float M2 = 2523.0 / 32.0;
    const float C1 = 3424.0 / 4096.0;
    const float C2 = 2413.0 / 128.0;
    const float C3 = 2392.0 / 128.0;
    float3 Lm1 = pow(max(L, 1e-12), M1);
    float3 pq = pow((C1 + C2 * Lm1) / (1.0 + C3 * Lm1), M2);
    return (L > 0.0) ? saturate(pq) : float3(0.0, 0.0, 0.0);
}

float tonemap_rolloff(float x) {
    const float KNEE = 0.85;
    const float HEADROOM = 0.15;
    float d = max(x - KNEE, 0.0);
    return (x <= KNEE) ? x : (KNEE + HEADROOM * (d / (d + HEADROOM)));
}

float3 scrgb_tonemap_srgb(float3 rgb709) {
    float sdr_scale = clamp(g_sdr_white_nits, 80.0, 480.0) / 80.0;
    float3 c = max(rgb709, 0.0) / sdr_scale;
    float max_c = max(c.r, max(c.g, c.b));
    float3 mapped;
    if (max_c <= 0.85) {
        mapped = c;
    } else {
        float3 c_peak = c * (tonemap_rolloff(max_c) / max_c);
        float luma = max(dot(c, float3(0.2126, 0.7152, 0.0722)), 1e-6);
        float3 c_luma = saturate(c * (tonemap_rolloff(luma) / luma));
        float hdr_t = clamp((max_c - 1.0) / (max_c + 1.0), 0.0, 0.35);
        mapped = lerp(c_peak, c_luma, hdr_t);
    }
    mapped = saturate(mapped);
    float3 low = mapped * 12.92;
    float3 high = 1.055 * pow(max(mapped, 1e-6), 1.0 / 2.4) - 0.055;
    return (mapped <= 0.0031308) ? low : high;
}

float ps_p010_y(VsOut i) : SV_Target {
    float3 pq = scrgb_to_pq_bt2020(g_src.SampleLevel(g_sampler, i.uv, 0).rgb);
    float y_full = 0.2627 * pq.r + 0.6780 * pq.g + 0.0593 * pq.b;
    return ((64.0 + y_full * 876.0) * 64.0) / 65535.0;
}

float2 ps_p010_uv(VsOut i) : SV_Target {
    float3 pq = scrgb_to_pq_bt2020(g_src.SampleLevel(g_sampler, i.uv, 0).rgb);
    float y_full = 0.2627 * pq.r + 0.6780 * pq.g + 0.0593 * pq.b;
    float cb_full = (pq.b - y_full) / 1.8814;
    float cr_full = (pq.r - y_full) / 1.4746;
    float cb = ((512.0 + cb_full * 896.0) * 64.0) / 65535.0;
    float cr = ((512.0 + cr_full * 896.0) * 64.0) / 65535.0;
    return float2(cb, cr);
}

float ps_nv12_y(VsOut i) : SV_Target {
    float3 s = scrgb_tonemap_srgb(g_src.SampleLevel(g_sampler, i.uv, 0).rgb);
    float y_full = saturate(0.2126 * s.r + 0.7152 * s.g + 0.0722 * s.b);
    return (16.0 + y_full * 219.0) / 255.0;
}

float2 ps_nv12_uv(VsOut i) : SV_Target {
    float3 s = scrgb_tonemap_srgb(g_src.SampleLevel(g_sampler, i.uv, 0).rgb);
    float y = 0.2126 * s.r + 0.7152 * s.g + 0.0722 * s.b;
    float cb = (128.0 + ((s.b - y) / 1.8556) * 224.0) / 255.0;
    float cr = (128.0 + ((s.r - y) / 1.5748) * 224.0) / 255.0;
    return clamp(float2(cb, cr), 16.0 / 255.0, 240.0 / 255.0);
}

float4 ps_sdr_bgra(VsOut i) : SV_Target {
    float3 s = scrgb_tonemap_srgb(g_src.SampleLevel(g_sampler, i.uv, 0).rgb);
    return float4(s, 1.0);
}
"#;

    type D3DCompileFn = unsafe extern "system" fn(
        p_src_data: *const core::ffi::c_void,
        src_data_size: usize,
        p_source_name: *const u8,
        p_defines: *const core::ffi::c_void,
        p_include: *const core::ffi::c_void,
        p_entrypoint: *const u8,
        p_target: *const u8,
        flags1: u32,
        flags2: u32,
        pp_code: *mut Option<ID3DBlob>,
        pp_error_msgs: *mut Option<ID3DBlob>,
    ) -> HRESULT;

    fn resolve_d3d_compile() -> Result<D3DCompileFn> {
        static D3D_COMPILE_FN: OnceLock<std::result::Result<usize, String>> = OnceLock::new();
        let res = D3D_COMPILE_FN.get_or_init(|| unsafe {
            let hmod = LoadLibraryExW(w!("d3dcompiler_47.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| format!("LoadLibraryExW(d3dcompiler_47.dll) failed: {e}"))?;
            let proc = GetProcAddress(hmod, s!("D3DCompile"))
                .ok_or_else(|| "GetProcAddress(D3DCompile) returned null".to_string())?;
            Ok(proc as usize)
        });
        match res {
            Ok(addr) => Ok(unsafe { std::mem::transmute::<usize, D3DCompileFn>(*addr) }),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    fn compile_hlsl(source: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
        let compile = resolve_d3d_compile()?;
        let entry_c = std::ffi::CString::new(entry)?;
        let target_c = std::ffi::CString::new(target)?;
        let mut code_blob: Option<ID3DBlob> = None;
        let mut err_blob: Option<ID3DBlob> = None;
        let hr = unsafe {
            compile(
                source.as_ptr().cast(),
                source.len(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                entry_c.as_ptr().cast(),
                target_c.as_ptr().cast(),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code_blob,
                &mut err_blob,
            )
        };
        if hr.is_err() {
            let err_text = err_blob
                .as_ref()
                .map(|b| unsafe {
                    let ptr = b.GetBufferPointer() as *const u8;
                    let len = b.GetBufferSize();
                    String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
                })
                .unwrap_or_default();
            anyhow::bail!("D3DCompile({entry}, {target}) failed ({hr:?}): {err_text}");
        }
        let blob = code_blob.ok_or_else(|| anyhow!("D3DCompile returned null bytecode blob"))?;
        let bytes = unsafe {
            let ptr = blob.GetBufferPointer() as *const u8;
            let len = blob.GetBufferSize();
            std::slice::from_raw_parts(ptr, len).to_vec()
        };
        Ok(bytes)
    }

    const ROTATION_SHADER_HLSL: &str = r#"
Texture2D<float4> g_src : register(t0);

struct VsOut {
    float4 pos : SV_Position;
};

VsOut vs_fullscreen(uint id : SV_VertexID) {
    VsOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    return o;
}

float4 ps_rot90(VsOut i) : SV_Target {
    uint w, h;
    g_src.GetDimensions(w, h);
    int2 p = int2(i.pos.xy);
    int sx = clamp(p.y, 0, int(w) - 1);
    int sy = clamp(int(h) - 1 - p.x, 0, int(h) - 1);
    return g_src.Load(int3(sx, sy, 0));
}

float4 ps_rot180(VsOut i) : SV_Target {
    uint w, h;
    g_src.GetDimensions(w, h);
    int2 p = int2(i.pos.xy);
    int sx = clamp(int(w) - 1 - p.x, 0, int(w) - 1);
    int sy = clamp(int(h) - 1 - p.y, 0, int(h) - 1);
    return g_src.Load(int3(sx, sy, 0));
}

float4 ps_rot270(VsOut i) : SV_Target {
    uint w, h;
    g_src.GetDimensions(w, h);
    int2 p = int2(i.pos.xy);
    int sx = clamp(int(w) - 1 - p.y, 0, int(w) - 1);
    int sy = clamp(p.x, 0, int(h) - 1);
    return g_src.Load(int3(sx, sy, 0));
}
"#;

    /// Universal 1-pass D3D11 HLSL rotation blitter using exact integer `Texture2D::Load` texel
    /// fetches so rotated DXGI Desktop Duplication scanout buffers (`DMDO_90` / `180` / `270`,
    /// both `BGRA8` and `R16G16B16A16_FLOAT` HDR) normalize losslessly into upright textures at the
    /// capture boundary across NVIDIA, AMD, Intel, and WARP without relying on optional
    /// `ID3D11VideoProcessor` rotation caps.
    pub(crate) struct GpuRotationBlitter {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        vs: ID3D11VertexShader,
        ps_rot90: ID3D11PixelShader,
        ps_rot180: ID3D11PixelShader,
        ps_rot270: ID3D11PixelShader,
        rasterizer: ID3D11RasterizerState,
        srv_staging: Option<ID3D11Texture2D>,
    }

    impl GpuRotationBlitter {
        pub(crate) fn create(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self> {
            let vs_bc = compile_hlsl(ROTATION_SHADER_HLSL, "vs_fullscreen", "vs_5_0")?;
            let ps90_bc = compile_hlsl(ROTATION_SHADER_HLSL, "ps_rot90", "ps_5_0")?;
            let ps180_bc = compile_hlsl(ROTATION_SHADER_HLSL, "ps_rot180", "ps_5_0")?;
            let ps270_bc = compile_hlsl(ROTATION_SHADER_HLSL, "ps_rot270", "ps_5_0")?;

            let mut vs_opt = None;
            unsafe { device.CreateVertexShader(&vs_bc, None, Some(&mut vs_opt)) }?;
            let vs = vs_opt.ok_or_else(|| anyhow!("Rotation CreateVertexShader returned null"))?;

            let make_ps = |bc: &[u8]| -> Result<ID3D11PixelShader> {
                let mut ps_opt = None;
                unsafe { device.CreatePixelShader(bc, None, Some(&mut ps_opt)) }?;
                ps_opt.ok_or_else(|| anyhow!("Rotation CreatePixelShader returned null"))
            };
            let ps_rot90 = make_ps(&ps90_bc)?;
            let ps_rot180 = make_ps(&ps180_bc)?;
            let ps_rot270 = make_ps(&ps270_bc)?;

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: false.into(),
                ..Default::default()
            };
            let mut rast_opt = None;
            unsafe { device.CreateRasterizerState(&rast_desc, Some(&mut rast_opt)) }?;
            let rasterizer =
                rast_opt.ok_or_else(|| anyhow!("Rotation CreateRasterizerState returned null"))?;

            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                vs,
                ps_rot90,
                ps_rot180,
                ps_rot270,
                rasterizer,
                srv_staging: None,
            })
        }

        pub(crate) fn rotate_into(
            &mut self,
            src_tex: &ID3D11Texture2D,
            dst_rtv: &ID3D11RenderTargetView,
            dst_w: u32,
            dst_h: u32,
            rotation: CaptureRotation,
        ) -> Result<()> {
            let ps = match rotation {
                CaptureRotation::Identity => return Ok(()),
                CaptureRotation::Rotate90 => &self.ps_rot90,
                CaptureRotation::Rotate180 => &self.ps_rot180,
                CaptureRotation::Rotate270 => &self.ps_rot270,
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let srv_source = if (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0 {
                src_tex.clone()
            } else {
                let need_alloc = match self.srv_staging.as_ref() {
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
                    let mut copy_desc = desc;
                    copy_desc.Usage = D3D11_USAGE_DEFAULT;
                    copy_desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                    copy_desc.CPUAccessFlags = 0;
                    copy_desc.MiscFlags = 0;
                    let mut tmp_opt = None;
                    unsafe {
                        self.device
                            .CreateTexture2D(&copy_desc, None, Some(&mut tmp_opt))
                    }?;
                    self.srv_staging = tmp_opt;
                }
                let staging = self
                    .srv_staging
                    .as_ref()
                    .ok_or_else(|| anyhow!("Rotation SRV staging texture missing"))?
                    .clone();
                unsafe { self.context.CopyResource(&staging, src_tex) };
                staging
            };

            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: desc.Format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut srv_opt = None;
            unsafe {
                self.device.CreateShaderResourceView(
                    &srv_source,
                    Some(&srv_desc),
                    Some(&mut srv_opt),
                )
            }?;
            let src_srv = srv_opt
                .ok_or_else(|| anyhow!("Rotation CreateShaderResourceView returned null"))?;

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: dst_w as f32,
                Height: dst_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let srvs = [Some(src_srv)];
            let rtvs = [Some(dst_rtv.clone())];
            let empty_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];

            unsafe {
                self.context.IASetInputLayout(None);
                self.context
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.VSSetShader(&self.vs, None);
                self.context.RSSetState(&self.rasterizer);
                self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
                self.context.OMSetDepthStencilState(None, 0);
                self.context.PSSetShaderResources(0, Some(&srvs));
                self.context.RSSetViewports(Some(&[vp]));
                self.context.OMSetRenderTargets(Some(&rtvs), None);
                self.context.PSSetShader(ps, None);
                self.context.Draw(3, 0);
                // Strictly unbind SRV + RTV before caller invokes `IDXGIOutputDuplication::ReleaseFrame`.
                self.context.PSSetShaderResources(0, Some(&empty_srvs));
                self.context.OMSetRenderTargets(None, None);
            }
            Ok(())
        }
    }

    /// Universal D3D11 HLSL GPU converter for `DXGI_FORMAT_R16G16B16A16_FLOAT` (scRGB linear HDR)
    /// surfaces into:
    /// - `DXGI_FORMAT_P010` (`R16_UNORM` Y + `R16G16_UNORM` UV) in SMPTE ST.2084 PQ BT.2020 studio range
    /// - `DXGI_FORMAT_NV12` (`R8_UNORM` Y + `R8G8_UNORM` UV) tone-mapped SDR BT.709 full range
    /// - `DXGI_FORMAT_B8G8R8A8_UNORM` tone-mapped sRGB for HDR StillFrame PNG readback
    ///
    /// Required on NVIDIA RTX and other D3D11 GPUs whose `ID3D11VideoProcessor` reports `in=0`
    /// for `R16G16B16A16_FLOAT` (`E_INVALIDARG` on `CreateVideoProcessorInputView`).
    pub(crate) struct HdrShaderConverter {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        vs: ID3D11VertexShader,
        ps_p010_y: ID3D11PixelShader,
        ps_p010_uv: ID3D11PixelShader,
        ps_nv12_y: ID3D11PixelShader,
        ps_nv12_uv: ID3D11PixelShader,
        ps_sdr_bgra: ID3D11PixelShader,
        sampler: ID3D11SamplerState,
        rasterizer: ID3D11RasterizerState,
        rasterizer_scissor: ID3D11RasterizerState,
        tonemap_cb: ID3D11Buffer,
        sdr_white_nits: f32,
        srv_staging: Option<ID3D11Texture2D>,
        srv_view: Option<ID3D11ShaderResourceView>,
        srv_staging_key: Option<(u32, u32, i32)>,
    }

    impl HdrShaderConverter {
        pub(crate) fn create(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            sdr_white_nits: f32,
        ) -> Result<Self> {
            let vs_bc = compile_hlsl(HDR_SHADER_HLSL, "vs_fullscreen", "vs_5_0")?;
            let ps_p010_y_bc = compile_hlsl(HDR_SHADER_HLSL, "ps_p010_y", "ps_5_0")?;
            let ps_p010_uv_bc = compile_hlsl(HDR_SHADER_HLSL, "ps_p010_uv", "ps_5_0")?;
            let ps_nv12_y_bc = compile_hlsl(HDR_SHADER_HLSL, "ps_nv12_y", "ps_5_0")?;
            let ps_nv12_uv_bc = compile_hlsl(HDR_SHADER_HLSL, "ps_nv12_uv", "ps_5_0")?;
            let ps_sdr_bgra_bc = compile_hlsl(HDR_SHADER_HLSL, "ps_sdr_bgra", "ps_5_0")?;

            let mut vs_opt = None;
            unsafe { device.CreateVertexShader(&vs_bc, None, Some(&mut vs_opt)) }?;
            let vs = vs_opt.ok_or_else(|| anyhow!("CreateVertexShader returned null"))?;

            let make_ps = |bc: &[u8]| -> Result<ID3D11PixelShader> {
                let mut ps_opt = None;
                unsafe { device.CreatePixelShader(bc, None, Some(&mut ps_opt)) }?;
                ps_opt.ok_or_else(|| anyhow!("CreatePixelShader returned null"))
            };
            let ps_p010_y = make_ps(&ps_p010_y_bc)?;
            let ps_p010_uv = make_ps(&ps_p010_uv_bc)?;
            let ps_nv12_y = make_ps(&ps_nv12_y_bc)?;
            let ps_nv12_uv = make_ps(&ps_nv12_uv_bc)?;
            let ps_sdr_bgra = make_ps(&ps_sdr_bgra_bc)?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut samp_opt = None;
            unsafe { device.CreateSamplerState(&samp_desc, Some(&mut samp_opt)) }?;
            let sampler = samp_opt.ok_or_else(|| anyhow!("CreateSamplerState returned null"))?;

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: false.into(),
                ScissorEnable: false.into(),
                ..Default::default()
            };
            let mut rast_opt = None;
            unsafe { device.CreateRasterizerState(&rast_desc, Some(&mut rast_opt)) }?;
            let rasterizer =
                rast_opt.ok_or_else(|| anyhow!("CreateRasterizerState returned null"))?;

            let rast_scissor_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: false.into(),
                ScissorEnable: true.into(),
                ..Default::default()
            };
            let mut rast_sc_opt = None;
            unsafe { device.CreateRasterizerState(&rast_scissor_desc, Some(&mut rast_sc_opt)) }?;
            let rasterizer_scissor = rast_sc_opt
                .ok_or_else(|| anyhow!("CreateRasterizerState(scissor) returned null"))?;

            let clamped_nits = if sdr_white_nits.is_finite() {
                sdr_white_nits.clamp(80.0, 480.0)
            } else {
                DEFAULT_SDR_WHITE_NITS
            };
            let cb_init: [f32; 4] = [clamped_nits, 0.0, 0.0, 0.0];
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<[f32; 4]>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let cb_data = D3D11_SUBRESOURCE_DATA {
                pSysMem: cb_init.as_ptr().cast(),
                SysMemPitch: 0,
                SysMemSlicePitch: 0,
            };
            let mut cb_opt: Option<ID3D11Buffer> = None;
            unsafe { device.CreateBuffer(&cb_desc, Some(&cb_data), Some(&mut cb_opt)) }?;
            let tonemap_cb =
                cb_opt.ok_or_else(|| anyhow!("CreateBuffer(TonemapParams) returned null"))?;

            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                vs,
                ps_p010_y,
                ps_p010_uv,
                ps_nv12_y,
                ps_nv12_uv,
                ps_sdr_bgra,
                sampler,
                rasterizer,
                rasterizer_scissor,
                tonemap_cb,
                sdr_white_nits: clamped_nits,
                srv_staging: None,
                srv_view: None,
                srv_staging_key: None,
            })
        }

        pub(crate) fn set_sdr_white_nits(&mut self, sdr_white_nits: f32) {
            let clamped = if sdr_white_nits.is_finite() {
                sdr_white_nits.clamp(80.0, 480.0)
            } else {
                DEFAULT_SDR_WHITE_NITS
            };
            if (clamped - self.sdr_white_nits).abs() <= 0.5 {
                return;
            }
            self.sdr_white_nits = clamped;
            let params: [f32; 4] = [clamped, 0.0, 0.0, 0.0];
            unsafe {
                self.context.UpdateSubresource(
                    &self.tonemap_cb,
                    0,
                    None,
                    params.as_ptr().cast(),
                    0,
                    0,
                );
            }
        }

        pub(crate) fn create_srv(
            &mut self,
            src_tex: &ID3D11Texture2D,
        ) -> Result<ID3D11ShaderResourceView> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: desc.Format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            if (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0 {
                let mut srv_opt = None;
                unsafe {
                    self.device.CreateShaderResourceView(
                        src_tex,
                        Some(&srv_desc),
                        Some(&mut srv_opt),
                    )
                }?;
                return srv_opt.ok_or_else(|| anyhow!("CreateShaderResourceView returned null"));
            }

            // Cache the ~66MB 4K FP16 SRV staging texture + view keyed by `(Width, Height, Format)`
            // matching `GpuRotationBlitter`, avoiding per-frame VRAM allocation churn.
            let key = (desc.Width, desc.Height, desc.Format.0);
            if self.srv_staging_key != Some(key)
                || self.srv_staging.is_none()
                || self.srv_view.is_none()
            {
                let mut copy_desc = desc;
                copy_desc.Usage = D3D11_USAGE_DEFAULT;
                copy_desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                copy_desc.CPUAccessFlags = 0;
                copy_desc.MiscFlags = 0;
                let mut tmp_opt = None;
                unsafe {
                    self.device
                        .CreateTexture2D(&copy_desc, None, Some(&mut tmp_opt))
                }?;
                let tmp = tmp_opt.ok_or_else(|| anyhow!("FP16 SRV staging copy failed"))?;
                let mut view_opt = None;
                unsafe {
                    self.device
                        .CreateShaderResourceView(&tmp, Some(&srv_desc), Some(&mut view_opt))
                }?;
                let view = view_opt
                    .ok_or_else(|| anyhow!("Cached FP16 SRV view creation returned null"))?;
                self.srv_staging = Some(tmp);
                self.srv_view = Some(view);
                self.srv_staging_key = Some(key);
            }
            let staging = self
                .srv_staging
                .as_ref()
                .ok_or_else(|| anyhow!("FP16 SRV staging texture missing"))?;
            unsafe { self.context.CopyResource(staging, src_tex) };
            self.srv_view
                .clone()
                .ok_or_else(|| anyhow!("FP16 SRV cached view missing"))
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn convert_to_yuv_planes(
            &self,
            src_srv: &ID3D11ShaderResourceView,
            y_rtv: &ID3D11RenderTargetView,
            uv_rtv: &ID3D11RenderTargetView,
            dst_w: u32,
            dst_h: u32,
            is_p010: bool,
            dirty_rect: Option<DirtyRect>,
        ) {
            let (ps_y, ps_uv) = if is_p010 {
                (&self.ps_p010_y, &self.ps_p010_uv)
            } else {
                (&self.ps_nv12_y, &self.ps_nv12_uv)
            };
            let vp_y = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: dst_w as f32,
                Height: dst_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let vp_uv = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: (dst_w / 2).max(1) as f32,
                Height: (dst_h / 2).max(1) as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let srvs = [Some(src_srv.clone())];
            let samplers = [Some(self.sampler.clone())];
            let cbs = [Some(self.tonemap_cb.clone())];
            let y_rtvs = [Some(y_rtv.clone())];
            let uv_rtvs = [Some(uv_rtv.clone())];
            let empty_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];

            unsafe {
                self.context.IASetInputLayout(None);
                self.context
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.VSSetShader(&self.vs, None);
                if dirty_rect.is_some() {
                    self.context.RSSetState(&self.rasterizer_scissor);
                } else {
                    self.context.RSSetState(&self.rasterizer);
                }
                self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
                self.context.OMSetDepthStencilState(None, 0);
                self.context.PSSetConstantBuffers(0, Some(&cbs));
                self.context.PSSetSamplers(0, Some(&samplers));
                self.context.PSSetShaderResources(0, Some(&srvs));

                self.context.RSSetViewports(Some(&[vp_y]));
                if let Some(dr) = dirty_rect {
                    let y_scissor = RECT {
                        left: dr.left,
                        top: dr.top,
                        right: dr.right,
                        bottom: dr.bottom,
                    };
                    self.context.RSSetScissorRects(Some(&[y_scissor]));
                }
                self.context.OMSetRenderTargets(Some(&y_rtvs), None);
                self.context.PSSetShader(ps_y, None);
                self.context.Draw(3, 0);

                self.context.RSSetViewports(Some(&[vp_uv]));
                if let Some(dr) = dirty_rect {
                    let uv_scissor = RECT {
                        left: dr.left / 2,
                        top: dr.top / 2,
                        right: (dr.right / 2).max((dr.left / 2) + 1),
                        bottom: (dr.bottom / 2).max((dr.top / 2) + 1),
                    };
                    self.context.RSSetScissorRects(Some(&[uv_scissor]));
                }
                self.context.OMSetRenderTargets(Some(&uv_rtvs), None);
                self.context.PSSetShader(ps_uv, None);
                self.context.Draw(3, 0);

                if dirty_rect.is_some() {
                    self.context.RSSetScissorRects(None);
                }
                self.context.PSSetShaderResources(0, Some(&empty_srvs));
                self.context.OMSetRenderTargets(None, None);
            }
        }

        pub(crate) fn convert_to_sdr_bgra(
            &self,
            src_srv: &ID3D11ShaderResourceView,
            bgra_rtv: &ID3D11RenderTargetView,
            dst_w: u32,
            dst_h: u32,
        ) {
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: dst_w as f32,
                Height: dst_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let srvs = [Some(src_srv.clone())];
            let samplers = [Some(self.sampler.clone())];
            let cbs = [Some(self.tonemap_cb.clone())];
            let rtvs = [Some(bgra_rtv.clone())];
            let empty_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];

            unsafe {
                self.context.IASetInputLayout(None);
                self.context
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.VSSetShader(&self.vs, None);
                self.context.RSSetState(&self.rasterizer);
                self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
                self.context.OMSetDepthStencilState(None, 0);
                self.context.PSSetConstantBuffers(0, Some(&cbs));
                self.context.PSSetSamplers(0, Some(&samplers));
                self.context.PSSetShaderResources(0, Some(&srvs));
                self.context.RSSetViewports(Some(&[vp]));
                self.context.OMSetRenderTargets(Some(&rtvs), None);
                self.context.PSSetShader(&self.ps_sdr_bgra, None);
                self.context.Draw(3, 0);
                self.context.PSSetShaderResources(0, Some(&empty_srvs));
                self.context.OMSetRenderTargets(None, None);
            }
        }
    }

    fn create_yuv_plane_rtvs(
        device: &ID3D11Device,
        tex: &ID3D11Texture2D,
        is_p010: bool,
    ) -> Result<(ID3D11RenderTargetView, ID3D11RenderTargetView)> {
        let (y_fmt, uv_fmt) = if is_p010 {
            (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)
        } else {
            (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)
        };
        let y_desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: y_fmt,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
            },
        };
        let uv_desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: uv_fmt,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
            },
        };
        let mut y_opt = None;
        let mut uv_opt = None;
        unsafe {
            device.CreateRenderTargetView(tex, Some(&y_desc), Some(&mut y_opt))?;
            device.CreateRenderTargetView(tex, Some(&uv_desc), Some(&mut uv_opt))?;
        }
        Ok((
            y_opt.ok_or_else(|| anyhow!("YUV Y RenderTargetView missing"))?,
            uv_opt.ok_or_else(|| anyhow!("YUV UV RenderTargetView missing"))?,
        ))
    }

    /// Elevates the D3D11 device's WDDM GPU scheduling priority to maximum (`7`) on a best-effort
    /// basis so 99% GPU-bound 3D games never preempt Vela's capture/NVENC queue down to ~30fps.
    fn elevate_d3d11_gpu_priority(device: &ID3D11Device) {
        if let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() {
            unsafe {
                let _ = dxgi_dev.SetGPUThreadPriority(7);
            }
        }
    }

    pub(crate) fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, bool)> {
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
                elevate_d3d11_gpu_priority(&d);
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

    pub(crate) fn create_d3d11_device_for_adapter(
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
                elevate_d3d11_gpu_priority(&d);
                return Ok((d, c, true));
            }
        }
        anyhow::bail!("D3D11CreateDevice failed on target DXGI adapter")
    }

    /// 3-slot D3D11 GPU VideoProcessor converter supporting both:
    /// - SDR `BGRA8` (`G22_P709`) -> `NV12` / `P010` (`YCBCR_FULL_G22_LEFT_P709`)
    /// - HDR `R16G16B16A16_FLOAT` (`G10_P709` linear scRGB) -> `P010` (`YCBCR_STUDIO_G2084_LEFT_P2020`)
    ///
    /// Caches `ID3D11VideoProcessorInputView` handles per source texture pointer (holding a COM
    /// clone to prevent pointer ABA reuse) and cycles 3 output surfaces so pipelined Async HW MFTs
    /// never race against the next blit.
    pub(crate) struct GpuYuvConverter {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        slots: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
        slot_rtvs: Vec<Option<(ID3D11RenderTargetView, ID3D11RenderTargetView)>>,
        current_slot: usize,
        input_views: Vec<(usize, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
        input_srvs: Vec<(usize, ID3D11Texture2D, ID3D11ShaderResourceView)>,
        hdr_shader: Option<HdrShaderConverter>,
        slot_damage: GpuYuvSlotDamageTracker,
        applied_vp_rect: Option<DirtyRect>,
        pub(crate) sdr_white_nits: f32,
        pub(crate) color_profile: CaptureColorProfile,
        pub(crate) src_is_fp16: bool,
        pub(crate) src_w: u32,
        pub(crate) src_h: u32,
        pub(crate) dst_w: u32,
        pub(crate) dst_h: u32,
    }

    impl GpuYuvConverter {
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn create(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            dst_w: u32,
            dst_h: u32,
            color_profile: CaptureColorProfile,
            src_is_fp16: bool,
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

            let plan = plan_video_processor_colors(color_profile, src_is_fp16);
            let out_fmt = if plan.output_is_p010 {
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

            Self::apply_color_spaces(&video_context, &processor, color_profile, src_is_fp16);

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

            let slot_count = slots.len();
            let slot_rtvs = vec![None; slot_count];
            let initial_vp_rect = if src_w == dst_w && src_h == dst_h {
                Some(DirtyRect::full_frame(dst_w, dst_h))
            } else {
                None
            };
            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                video_device,
                video_context,
                enumerator,
                processor,
                slots,
                slot_rtvs,
                current_slot: 0,
                input_views: Vec::with_capacity(MAX_CACHED_INPUT_VIEWS),
                input_srvs: Vec::with_capacity(MAX_CACHED_INPUT_VIEWS),
                hdr_shader: None,
                slot_damage: GpuYuvSlotDamageTracker::new(slot_count),
                applied_vp_rect: initial_vp_rect,
                sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
                color_profile,
                src_is_fp16,
                src_w,
                src_h,
                dst_w,
                dst_h,
            })
        }

        fn apply_color_spaces(
            video_context: &ID3D11VideoContext,
            processor: &ID3D11VideoProcessor,
            color_profile: CaptureColorProfile,
            src_is_fp16: bool,
        ) {
            let plan = plan_video_processor_colors(color_profile, src_is_fp16);
            if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
                let in_cs = if plan.input_is_scrgb_g10 {
                    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
                } else {
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
                };
                let out_cs = if plan.output_is_pq_bt2020 {
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020
                } else {
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                };
                unsafe {
                    vc1.VideoProcessorSetStreamColorSpace1(processor, 0, in_cs);
                    vc1.VideoProcessorSetOutputColorSpace1(processor, out_cs);
                }
            } else {
                // YCbCr_Matrix = 1 (BT.709), Nominal_Range = 1 (16..235 Studio Range)
                let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: (1 << 2) | (1 << 4),
                };
                unsafe {
                    video_context.VideoProcessorSetOutputColorSpace(processor, &out_cs);
                }
            }
        }

        pub(crate) fn is_p010(&self) -> bool {
            self.color_profile.is_ten_bit()
        }

        pub(crate) fn set_sdr_white_nits(&mut self, sdr_white_nits: f32) {
            let clamped = if sdr_white_nits.is_finite() {
                sdr_white_nits.clamp(80.0, 480.0)
            } else {
                DEFAULT_SDR_WHITE_NITS
            };
            self.sdr_white_nits = clamped;
            if let Some(shader) = self.hdr_shader.as_mut() {
                shader.set_sdr_white_nits(clamped);
            }
        }

        fn get_or_create_input_view(
            &mut self,
            src_tex: &ID3D11Texture2D,
        ) -> Result<ID3D11VideoProcessorInputView> {
            let key = src_tex.as_raw() as usize;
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
                    src_tex,
                    &self.enumerator,
                    &in_desc,
                    Some(&mut in_view_opt),
                )
            }
            .with_context(|| {
                format!(
                    "CreateVideoProcessorInputView failed (fp16={}, profile={})",
                    self.src_is_fp16,
                    self.color_profile.label()
                )
            })?;
            let in_view = in_view_opt.ok_or_else(|| anyhow!("VideoProcessorInputView missing"))?;
            if self.input_views.len() >= MAX_CACHED_INPUT_VIEWS {
                self.input_views.remove(0);
            }
            // Retaining a clone of `src_tex` guarantees the raw COM pointer cannot be ABA-reused.
            self.input_views
                .push((key, src_tex.clone(), in_view.clone()));
            Ok(in_view)
        }

        fn get_or_create_input_srv(
            &mut self,
            src_tex: &ID3D11Texture2D,
        ) -> Result<ID3D11ShaderResourceView> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let can_cache = (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;
            let key = src_tex.as_raw() as usize;
            if can_cache
                && let Some((_, _, srv)) = self.input_srvs.iter().find(|(k, _, _)| *k == key)
            {
                return Ok(srv.clone());
            }
            if self.hdr_shader.is_none() {
                self.hdr_shader = Some(HdrShaderConverter::create(
                    &self.device,
                    &self.context,
                    self.sdr_white_nits,
                )?);
            }
            let srv = self
                .hdr_shader
                .as_mut()
                .ok_or_else(|| anyhow!("HDR shader missing"))?
                .create_srv(src_tex)?;
            if can_cache {
                if self.input_srvs.len() >= MAX_CACHED_INPUT_VIEWS {
                    self.input_srvs.remove(0);
                }
                self.input_srvs.push((key, src_tex.clone(), srv.clone()));
            }
            Ok(srv)
        }

        pub(crate) fn convert(&mut self, src_tex: &ID3D11Texture2D) -> Result<&ID3D11Texture2D> {
            self.convert_with_dirty(src_tex, None)
        }

        pub(crate) fn convert_with_dirty(
            &mut self,
            src_tex: &ID3D11Texture2D,
            dirty_union: Option<DirtyRect>,
        ) -> Result<&ID3D11Texture2D> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let actual_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            if actual_fp16 != self.src_is_fp16 {
                self.src_is_fp16 = actual_fp16;
                self.slot_damage.invalidate_all();
                Self::apply_color_spaces(
                    &self.video_context,
                    &self.processor,
                    self.color_profile,
                    actual_fp16,
                );
            }

            self.current_slot = (self.current_slot + 1) % self.slots.len();
            let slot_idx = self.current_slot;
            let slot_dirty = self.slot_damage.resolve_slot_region(
                slot_idx,
                dirty_union,
                self.src_w,
                self.src_h,
                self.dst_w,
                self.dst_h,
            );

            // Route FP16 scRGB textures through our universal D3D11 HLSL shader directly into
            // the 3-slot P010/NV12 ring (R16_UNORM/R16G16_UNORM or R8_UNORM/R8G8_UNORM RTVs).
            // NVIDIA D3D11 VideoProcessor reports `in=0` for `R16G16B16A16_FLOAT`, so the shader
            // guarantees bit-exact scRGB -> Rec.2020 -> ST.2084 PQ -> studio P010 across all GPUs.
            // No eager `context.Flush()`: MF/D3D11 share the same immediate device context.
            if actual_fp16 {
                let src_srv = self.get_or_create_input_srv(src_tex)?;
                let is_p010 = self.color_profile.is_ten_bit();
                if self.slot_rtvs[slot_idx].is_none() {
                    let rtvs =
                        create_yuv_plane_rtvs(&self.device, &self.slots[slot_idx].0, is_p010)?;
                    self.slot_rtvs[slot_idx] = Some(rtvs);
                }
                let (y_rtv, uv_rtv) = self.slot_rtvs[slot_idx]
                    .as_ref()
                    .ok_or_else(|| anyhow!("YUV slot RTVs missing"))?;
                let shader = self
                    .hdr_shader
                    .as_ref()
                    .ok_or_else(|| anyhow!("HDR shader missing"))?;
                shader.convert_to_yuv_planes(
                    &src_srv, y_rtv, uv_rtv, self.dst_w, self.dst_h, is_p010, slot_dirty,
                );
                return Ok(&self.slots[slot_idx].0);
            }

            let in_view = self.get_or_create_input_view(src_tex)?;
            if self.src_w == self.dst_w && self.src_h == self.dst_h {
                let desired =
                    slot_dirty.unwrap_or_else(|| DirtyRect::full_frame(self.dst_w, self.dst_h));
                if self.applied_vp_rect != Some(desired) {
                    let rect = RECT {
                        left: desired.left,
                        top: desired.top,
                        right: desired.right,
                        bottom: desired.bottom,
                    };
                    unsafe {
                        self.video_context.VideoProcessorSetStreamSourceRect(
                            &self.processor,
                            0,
                            true,
                            Some(&rect),
                        );
                        self.video_context.VideoProcessorSetStreamDestRect(
                            &self.processor,
                            0,
                            true,
                            Some(&rect),
                        );
                        self.video_context.VideoProcessorSetOutputTargetRect(
                            &self.processor,
                            true,
                            Some(&rect),
                        );
                    }
                    self.applied_vp_rect = Some(desired);
                }
            }
            let out_view = &self.slots[slot_idx].1;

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
            let mut streams = streams;
            unsafe {
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurface);
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurfaceRight);
            }
            blt_res.with_context(|| {
                format!(
                    "VideoProcessorBlt failed (fp16={}, profile={})",
                    self.src_is_fp16,
                    self.color_profile.label()
                )
            })?;
            Ok(&self.slots[slot_idx].0)
        }

        pub(crate) fn current_output_tex(&self) -> &ID3D11Texture2D {
            &self.slots[self.current_slot].0
        }
    }

    /// Lazily-created GPU BGRA8/FP16 -> BGRA8 downscaler & HDR-to-sRGB converter via
    /// `VideoProcessorBlt` so 4K or FP16 HDR idle still frames convert on the GPU before PCIe
    /// staging readback.
    pub(crate) struct GpuBgraScaler {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        output_tex: ID3D11Texture2D,
        output_view: ID3D11VideoProcessorOutputView,
        hdr_rtv: Option<ID3D11RenderTargetView>,
        hdr_shader: Option<HdrShaderConverter>,
        pub(crate) src_is_fp16: bool,
        pub(crate) dst_w: u32,
        pub(crate) dst_h: u32,
    }

    impl GpuBgraScaler {
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn create(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            dst_w: u32,
            dst_h: u32,
            src_is_fp16: bool,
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

            if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
                let in_cs = if src_is_fp16 {
                    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
                } else {
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
                };
                unsafe {
                    vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, in_cs);
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &processor,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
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

            let (hdr_rtv, hdr_shader) = if src_is_fp16 {
                let mut rtv_opt = None;
                unsafe { device.CreateRenderTargetView(&output_tex, None, Some(&mut rtv_opt)) }?;
                let rtv = rtv_opt.ok_or_else(|| anyhow!("BGRA still RenderTargetView missing"))?;
                let shader = HdrShaderConverter::create(device, context, DEFAULT_SDR_WHITE_NITS)?;
                (Some(rtv), Some(shader))
            } else {
                (None, None)
            };

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                output_tex,
                output_view,
                hdr_rtv,
                hdr_shader,
                src_is_fp16,
                dst_w,
                dst_h,
            })
        }

        pub(crate) fn set_sdr_white_nits(&mut self, sdr_white_nits: f32) {
            if let Some(shader) = self.hdr_shader.as_mut() {
                shader.set_sdr_white_nits(sdr_white_nits);
            }
        }

        pub(crate) fn scale(&mut self, src_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
            if let (Some(rtv), Some(shader)) = (self.hdr_rtv.as_ref(), self.hdr_shader.as_mut()) {
                let src_srv = shader.create_srv(src_tex)?;
                shader.convert_to_sdr_bgra(&src_srv, rtv, self.dst_w, self.dst_h);
                return Ok(self.output_tex.clone());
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
                    src_tex,
                    &self.enumerator,
                    &in_desc,
                    Some(&mut in_view_opt),
                )
            }
            .with_context(|| {
                format!(
                    "GpuBgraScaler CreateVideoProcessorInputView failed (fp16={})",
                    self.src_is_fp16
                )
            })?;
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
            blt_res.with_context(|| {
                format!(
                    "GpuBgraScaler VideoProcessorBlt failed (fp16={})",
                    self.src_is_fp16
                )
            })?;
            Ok(self.output_tex.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_profile_negotiation_handles_hdr_desktop_sdr_main10_and_honest_420_reporting() {
        // Explicit 10-bit request on SDR desktop with HEVC -> 10-bit Main10 SDR BT.709 (P010, not fake PQ).
        let sdr10 =
            resolve_capture_color_profile(VideoCodec::Hevc, VideoColorMode::Hdr10Bit420, false);
        assert_eq!(sdr10, CaptureColorProfile::Sdr10Bit420Bt709);
        assert!(sdr10.is_ten_bit());
        assert!(!sdr10.is_hdr_pq());
        assert!(!sdr10.is_chroma_444());
        assert!(!sdr10.wants_fp16_capture());
        assert!(wants_p010_hevc(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420
        ));
        assert!(!wants_fp16_surface_capture(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420,
            false
        ));

        // Explicit 10-bit request on HDR desktop with HEVC -> true 10-bit HDR PQ BT.2020.
        let hdr =
            resolve_capture_color_profile(VideoCodec::Hevc, VideoColorMode::Hdr10Bit420, true);
        assert_eq!(hdr, CaptureColorProfile::Hdr10Bit420PqBt2020);
        assert!(hdr.is_ten_bit());
        assert!(hdr.is_hdr_pq());
        assert!(!hdr.is_chroma_444());
        assert!(hdr.wants_fp16_capture());
        assert!(wants_fp16_surface_capture(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420,
            true
        ));

        // Auto on HDR desktop with HEVC -> automatically activates 10-bit HDR PQ BT.2020.
        assert_eq!(
            resolve_capture_color_profile(VideoCodec::Hevc, VideoColorMode::Auto, true),
            CaptureColorProfile::Hdr10Bit420PqBt2020
        );
        // Auto on SDR desktop -> 8-bit SDR BT.709.
        assert_eq!(
            resolve_capture_color_profile(VideoCodec::Hevc, VideoColorMode::Auto, false),
            CaptureColorProfile::Sdr8Bit420Bt709
        );
        // Chroma444 on Windows NV12/P010 pipeline honestly reports 4:2:0 (never fakes 4:4:4).
        let c444 =
            resolve_capture_color_profile(VideoCodec::Hevc, VideoColorMode::Chroma444, false);
        assert_eq!(c444, CaptureColorProfile::Sdr8Bit420Bt709);
        assert!(!c444.is_chroma_444());
        // H.264 always resolves to 8-bit SDR BT.709.
        assert_eq!(
            resolve_capture_color_profile(VideoCodec::H264, VideoColorMode::Hdr10Bit420, true),
            CaptureColorProfile::Sdr8Bit420Bt709
        );

        let hdr_plan = plan_video_processor_colors(CaptureColorProfile::Hdr10Bit420PqBt2020, true);
        assert!(hdr_plan.input_is_fp16);
        assert!(hdr_plan.input_is_scrgb_g10);
        assert!(hdr_plan.output_is_p010);
        assert!(hdr_plan.output_is_pq_bt2020);

        let sdr10_plan = plan_video_processor_colors(CaptureColorProfile::Sdr10Bit420Bt709, false);
        assert!(!sdr10_plan.input_is_fp16);
        assert!(!sdr10_plan.input_is_scrgb_g10);
        assert!(sdr10_plan.output_is_p010);
        assert!(!sdr10_plan.output_is_pq_bt2020);

        let sdr_plan = plan_video_processor_colors(CaptureColorProfile::Sdr8Bit420Bt709, false);
        assert!(!sdr_plan.input_is_fp16);
        assert!(!sdr_plan.output_is_p010);
        assert!(!sdr_plan.output_is_pq_bt2020);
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
    fn bgra_to_nv12_bt709_studio_maps_black_to_16_and_white_to_235() {
        let white = [255u8; 2 * 2 * 4];
        let mut nv12 = Vec::new();
        bgra_to_nv12_bt709_studio(&white, 2, 2, 8, &mut nv12);
        assert_eq!(nv12.len(), 6);
        assert_eq!(&nv12[..4], &[235, 235, 235, 235]);
        assert!((126..=130).contains(&nv12[4]));
        assert!((126..=130).contains(&nv12[5]));

        let black = [0u8; 2 * 2 * 4];
        bgra_to_nv12_bt709_studio(&black, 2, 2, 8, &mut nv12);
        assert_eq!(&nv12[..4], &[16, 16, 16, 16]);
        assert_eq!(&nv12[4..6], &[128, 128]);
    }

    #[test]
    fn scrgb_linear_to_bt2020_pq_p010_matches_smpte_st2084_reference_points() {
        // 0 nits black -> studio Y=64<<6, neutral chroma=512<<6.
        let (y0, cb0, cr0) = scrgb_linear_to_bt2020_pq_p010(0.0, 0.0, 0.0);
        assert_eq!((y0 >> 6, cb0 >> 6, cr0 >> 6), (64, 512, 512));

        // 100 nits reference white (scRGB = 1.25 -> 1.25 * 80 = 100 nits):
        // PQ(100/10000) = 0.5081 -> studio Y ≈ 64 + 0.5081 * 876 = 509, neutral Cb/Cr = 512.
        let (y100, cb100, cr100) = scrgb_linear_to_bt2020_pq_p010(1.25, 1.25, 1.25);
        assert!((507..=511).contains(&(y100 >> 6)), "y100={}", y100 >> 6);
        assert!((511..=513).contains(&(cb100 >> 6)));
        assert!((511..=513).contains(&(cr100 >> 6)));

        // 10,000 nits peak white (scRGB = 125.0) -> studio peak Y=940<<6, neutral chroma=512<<6.
        let (ymax, cbmax, crmax) = scrgb_linear_to_bt2020_pq_p010(125.0, 125.0, 125.0);
        assert_eq!(ymax >> 6, 940);
        assert!((511..=513).contains(&(cbmax >> 6)));
        assert!((511..=513).contains(&(crmax >> 6)));
    }

    #[test]
    fn dxgi_capture_rotation_maps_portrait_scanout_corners_and_guards_prerotated_drivers() {
        // Samsung Galaxy Tab S9 Ultra portrait (1848x2960) on Windows DMDO_90 (DXGI_MODE_ROTATION_ROTATE90 = 2):
        // IDXGIOutputDuplication returns unrotated 2960x1848 scanout texture.
        let rot = resolve_dxgi_capture_rotation(2, 2, 2960, 1848, 1848, 2960);
        assert_eq!(rot, CaptureRotation::Rotate90);
        assert_eq!(rot.output_dimensions(2960, 1848), (1848, 2960));

        // Verify all 4 corners of upright 1848x2960 portrait map to exact scanout pixels:
        // - Portrait top-left (0, 0) -> scanout bottom-left (0, 1847)
        // - Portrait top-right (1847, 0) -> scanout top-left (0, 0)
        // - Portrait bottom-left (0, 2959) [Windows Start] -> scanout bottom-right (2959, 1847)
        // - Portrait bottom-right (1847, 2959) [Taskbar Clock] -> scanout top-right (2959, 0)
        assert_eq!(
            map_rotated_pixel_to_source(rot, 2960, 1848, 0, 0),
            (0, 1847)
        );
        assert_eq!(
            map_rotated_pixel_to_source(rot, 2960, 1848, 1847, 0),
            (0, 0)
        );
        assert_eq!(
            map_rotated_pixel_to_source(rot, 2960, 1848, 0, 2959),
            (2959, 1847)
        );
        assert_eq!(
            map_rotated_pixel_to_source(rot, 2960, 1848, 1847, 2959),
            (2959, 0)
        );

        // 180 and 270 degree rotations map symmetrically without out-of-bounds indices.
        assert_eq!(
            map_rotated_pixel_to_source(CaptureRotation::Rotate180, 1920, 1080, 0, 0),
            (1919, 1079)
        );
        assert_eq!(
            map_rotated_pixel_to_source(CaptureRotation::Rotate270, 2960, 1848, 0, 0),
            (2959, 0)
        );
        assert_eq!(
            map_rotated_pixel_to_source(CaptureRotation::Rotate270, 2960, 1848, 1847, 2959),
            (0, 1847)
        );

        // Fallback to DXGI_OUTPUT_DESC.Rotation when DXGI_OUTDUPL_DESC.Rotation is UNSPECIFIED (0).
        assert_eq!(
            resolve_dxgi_capture_rotation(0, 4, 2960, 1848, 1848, 2960),
            CaptureRotation::Rotate270
        );

        // Guard against double-rotation if a driver already pre-rotates the acquired texture.
        assert_eq!(
            resolve_dxgi_capture_rotation(2, 2, 1848, 2960, 1848, 2960),
            CaptureRotation::Identity
        );
    }

    #[test]
    fn gpu_yuv_slot_damage_tracker_unions_across_triple_buffer_and_falls_back_when_scaled() {
        let mut tracker = GpuYuvSlotDamageTracker::new(YUV_RING_SLOTS);
        // Initial 3 frames fill every slot full-frame before partial regions are allowed.
        assert_eq!(
            tracker.resolve_slot_region(
                0,
                Some(DirtyRect::new(10, 10, 50, 50)),
                1920,
                1080,
                1920,
                1080
            ),
            None
        );
        assert_eq!(
            tracker.resolve_slot_region(
                1,
                Some(DirtyRect::new(100, 100, 150, 150)),
                1920,
                1080,
                1920,
                1080
            ),
            None
        );
        assert_eq!(
            tracker.resolve_slot_region(
                2,
                Some(DirtyRect::new(200, 200, 250, 250)),
                1920,
                1080,
                1920,
                1080
            ),
            None
        );

        // Frame 4 on slot 0 must cover damage from frames 2, 3, AND 4 (even-aligned for 4:2:0!).
        let r0 = tracker.resolve_slot_region(
            0,
            Some(DirtyRect::new(301, 301, 351, 351)),
            1920,
            1080,
            1920,
            1080,
        );
        assert_eq!(r0, Some(DirtyRect::new(100, 100, 352, 352)));

        // Scaled conversion (3840x2160 -> 1920x1080) always falls back cleanly to full-frame.
        assert_eq!(
            tracker.resolve_slot_region(
                1,
                Some(DirtyRect::new(10, 10, 40, 40)),
                3840,
                2160,
                1920,
                1080
            ),
            None
        );

        // Full-frame update invalidates every slot so next round on slot 2 is full-frame.
        assert_eq!(
            tracker.resolve_slot_region(2, None, 1920, 1080, 1920, 1080),
            None
        );
        assert_eq!(
            tracker.resolve_slot_region(
                0,
                Some(DirtyRect::new(0, 0, 20, 20)),
                1920,
                1080,
                1920,
                1080
            ),
            None
        );
    }

    #[test]
    fn scrgb_tonemap_srgb_preserves_sdr_white_rolls_off_hdr_peaks_and_avoids_hue_shift() {
        // 1. Black stays exact black.
        assert_eq!(scrgb_tonemap_srgb(0.0, 0.0, 0.0, 200.0), (0.0, 0.0, 0.0));
        assert_eq!(scrgb_tonemap_srgb(-0.5, -1.0, 0.0, 200.0), (0.0, 0.0, 0.0));

        // 2. Respects Windows `sdr_white_nits` slider (80, 200, 240, 480 nits):
        //    SDR paper white (`sdr_white_nits / 80.0` in scRGB) maps to identical crisp white
        //    (~0.966 sRGB) across every slider setting, AND mid-gray (50% linear SDR) stays
        //    strictly 1:1 exact sRGB (~0.735357)!
        for &nits in &[80.0f32, 200.0, 240.0, 480.0] {
            let scale = nits / 80.0;
            let (wr, wg, wb) = scrgb_tonemap_srgb(scale, scale, scale, nits);
            assert!((wr - wg).abs() < 1e-6 && (wg - wb).abs() < 1e-6);
            assert!(
                (wr - 0.966).abs() < 0.01,
                "SDR white at {nits} nits should be crisp white (~0.966 sRGB), got {wr}"
            );

            let mid = 0.5 * scale;
            let (mr, mg, mb) = scrgb_tonemap_srgb(mid, mid, mid, nits);
            let expected_srgb = 1.055 * 0.5f32.powf(1.0 / 2.4) - 0.055;
            assert!(
                (mr - expected_srgb).abs() < 1e-5
                    && (mg - expected_srgb).abs() < 1e-5
                    && (mb - expected_srgb).abs() < 1e-5,
                "50% SDR midtone at {nits} nits must stay 1:1 linear (expected {expected_srgb}, got {mr})"
            );
        }

        // 3. Monotonic HDR highlight rolloff without hard clipping at SDR white (200 nits = 2.5 scRGB):
        let w_sdr = scrgb_tonemap_srgb(2.5, 2.5, 2.5, 200.0).0; // 200 nits
        let w_400 = scrgb_tonemap_srgb(5.0, 5.0, 5.0, 200.0).0; // 400 nits
        let w_1000 = scrgb_tonemap_srgb(12.5, 12.5, 12.5, 200.0).0; // 1000 nits
        let w_4000 = scrgb_tonemap_srgb(50.0, 50.0, 50.0, 200.0).0; // 4000 nits
        assert!(
            w_sdr < w_400 && w_400 < w_1000 && w_1000 < w_4000 && w_4000 <= 1.0,
            "HDR peaks must roll off strictly monotonically: {w_sdr} < {w_400} < {w_1000} < {w_4000}"
        );

        // 4. Hue preservation:
        //    - Saturated SDR colors up to paper white preserve exact channel ordering & pure primaries.
        let (rr, rg, rb) = scrgb_tonemap_srgb(2.5, 0.0, 0.0, 200.0);
        assert!(rr > 0.95 && rg == 0.0 && rb == 0.0);
        //    - Bright HDR warm orange (4x/1.5x/0.2x SDR white) retains dominant R > G > B without
        //      collapsing R and G together (unlike naive per-channel clipping to yellow/white).
        let (or, og, ob) = scrgb_tonemap_srgb(4.0 * 2.5, 1.5 * 2.5, 0.2 * 2.5, 200.0);
        assert!(
            or > og + 0.15 && og > ob + 0.25 && or <= 1.0,
            "HDR orange must retain vivid warm separation without clipping to yellow: ({or}, {og}, {ob})"
        );
    }
}
