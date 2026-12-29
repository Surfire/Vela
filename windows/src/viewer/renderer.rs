//! Zero-copy D3D11 SwapChain (`DXGI_SWAP_EFFECT_FLIP_DISCARD`) + `ID3D11VideoProcessor`
//! NV12/P010 -> BGRA GPU presenter, WIC PNG/WebP StillFrame decoder (for Winlogon lock-screen),
//! and native Win32 hardware `HCURSOR` LRU cache for Windows Desktop Viewer.

use std::collections::HashMap;

/// Returns `true` when negotiated `DisplayChanged` color metadata describes an HDR10 PQ stream
/// (`bt2020` + `pq` / `smpte2084`).
pub fn is_hdr_pq_color_space(color_primaries: Option<&str>, color_transfer: Option<&str>) -> bool {
    let transfer_is_pq = color_transfer.is_some_and(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            "pq" | "smpte2084" | "st2084" | "hdr10"
        )
    });
    if !transfer_is_pq {
        return false;
    }
    match color_primaries.map(|p| p.trim().to_ascii_lowercase()) {
        None => true,
        Some(p) if p.is_empty() => true,
        Some(p) => matches!(p.as_str(), "bt2020" | "rec2020" | "2020"),
    }
}

/// Negotiated YCbCr color range for SDR BT.709 video decoding in the Windows Viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoColorRange {
    /// Studio / Limited range (`Y: 16..=235`, `Cb/Cr: 16..=240`) — Windows Media Foundation default.
    #[default]
    Limited,
    /// Full / PC range (`Y/Cb/Cr: 0..=255`) — macOS VideoToolbox full-range output.
    Full,
}

/// Pure-Rust classification of the D3D11 `ID3D11VideoProcessor` input color space selected for
/// `(is_p010, negotiated_hdr_pq, color_range)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoInputColorSpace {
    YCbCrStudioBt709,
    YCbCrFullBt709,
    YCbCrStudioPqBt2020,
}

/// Color-space discriminator covering both video (YCbCr) and still-frame (RGB) inputs for
/// dirty-checked `ID3D11VideoProcessor` state caching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoStreamColorKey {
    YCbCr(VideoInputColorSpace),
    RgbFullSrgb,
}

/// Dirty-checked cache of `ID3D11VideoProcessor` rectangles, background color, and color spaces
/// so steady-state 60–120fps presentation skips 6+ redundant COM setter calls every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoProcAppliedState {
    src_rect: Option<(i32, i32, i32, i32)>,
    dst_rect: Option<(i32, i32, i32, i32)>,
    target_rect: Option<(i32, i32, i32, i32)>,
    bg_color_set: bool,
    stream_color_space: Option<VideoStreamColorKey>,
    output_color_space_set: bool,
}

/// Bitmask of `ID3D11VideoProcessor` setters that actually changed on the current frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoProcDirtyMask {
    pub src_rect: bool,
    pub dst_rect: bool,
    pub target_rect: bool,
    pub bg_color: bool,
    pub stream_color_space: bool,
    pub output_color_space: bool,
}

impl VideoProcDirtyMask {
    pub fn any(self) -> bool {
        self.src_rect
            || self.dst_rect
            || self.target_rect
            || self.bg_color
            || self.stream_color_space
            || self.output_color_space
    }
}

impl VideoProcAppliedState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn diff_and_commit(
        &mut self,
        src_rect: (i32, i32, i32, i32),
        dst_rect: (i32, i32, i32, i32),
        target_rect: (i32, i32, i32, i32),
        stream_color_space: VideoStreamColorKey,
        need_bg_color: bool,
    ) -> VideoProcDirtyMask {
        let mask = VideoProcDirtyMask {
            src_rect: self.src_rect != Some(src_rect),
            dst_rect: self.dst_rect != Some(dst_rect),
            target_rect: self.target_rect != Some(target_rect),
            bg_color: need_bg_color && !self.bg_color_set,
            stream_color_space: self.stream_color_space != Some(stream_color_space),
            output_color_space: !self.output_color_space_set,
        };
        if mask.src_rect {
            self.src_rect = Some(src_rect);
        }
        if mask.dst_rect {
            self.dst_rect = Some(dst_rect);
        }
        if mask.target_rect {
            self.target_rect = Some(target_rect);
        }
        if mask.bg_color {
            self.bg_color_set = true;
        }
        if mask.stream_color_space {
            self.stream_color_space = Some(stream_color_space);
        }
        if mask.output_color_space {
            self.output_color_space_set = true;
        }
        mask
    }
}

/// Bounded FIFO/LRU cache for D3D11 VideoProcessor input/output views retaining strong texture
/// ownership alongside the raw pointer key so COM pointer ABA reuse is structurally impossible.
#[derive(Clone, Debug)]
pub struct BoundedViewCache<K: Copy + PartialEq, T, V: Clone> {
    entries: Vec<(K, T, V)>,
    max_entries: usize,
}

impl<K: Copy + PartialEq, T, V: Clone> BoundedViewCache<K, T, V> {
    pub fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: Vec::with_capacity(cap.min(24)),
            max_entries: cap,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get_or_insert<E, F>(&mut self, key: K, create: F) -> Result<V, E>
    where
        F: FnOnce() -> Result<(T, V), E>,
    {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| *k == key) {
            let entry = self.entries.remove(pos);
            let view = entry.2.clone();
            self.entries.push(entry);
            return Ok(view);
        }
        let (owner, view) = create()?;
        if self.entries.len() >= self.max_entries {
            self.entries.remove(0);
        }
        self.entries.push((key, owner, view.clone()));
        Ok(view)
    }
}

/// Resolves [`VideoColorRange`] from explicit negotiated `color_range` wire metadata (`"full"` vs
/// `"limited"`), falling back to host OS (`"macos"` -> `Full`, Windows/unknown -> `Limited`) when
/// connected to legacy peers that do not send `MediaCapabilitiesV2`.
pub fn resolve_video_color_range(
    negotiated_color_range: Option<&str>,
    host_os: Option<&str>,
) -> VideoColorRange {
    if let Some(norm) = vela_protocol::normalize_color_range(negotiated_color_range) {
        return match norm {
            "full" => VideoColorRange::Full,
            _ => VideoColorRange::Limited,
        };
    }
    if host_os.is_some_and(|os| {
        let lower = os.trim().to_ascii_lowercase();
        lower == "macos" || lower == "darwin" || lower.starts_with("mac")
    }) {
        return VideoColorRange::Full;
    }
    VideoColorRange::Limited
}

/// Returns `true` when the D3D11 `ID3D11VideoProcessor` input color space must be configured as
/// `DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020`.
#[inline]
pub fn select_video_input_is_hdr_pq(is_p010: bool, negotiated_hdr_pq: bool) -> bool {
    is_p010 && negotiated_hdr_pq
}

/// Selects the exact D3D11 VideoProcessor input color space (HDR10 PQ BT.2020 Studio vs SDR BT.709
/// Full-Range vs SDR BT.709 Studio-Range) so macOS Full-Range hosts never suffer 14% black/white
/// crushing on Windows viewers.
#[inline]
pub fn select_video_input_color_space(
    is_p010: bool,
    negotiated_hdr_pq: bool,
    color_range: VideoColorRange,
) -> VideoInputColorSpace {
    if select_video_input_is_hdr_pq(is_p010, negotiated_hdr_pq) {
        VideoInputColorSpace::YCbCrStudioPqBt2020
    } else if color_range == VideoColorRange::Full {
        VideoInputColorSpace::YCbCrFullBt709
    } else {
        VideoInputColorSpace::YCbCrStudioBt709
    }
}

/// Rescaled BGRA8 cursor bitmap + hotspot ready for native `HCURSOR` creation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScaledCursorBitmap {
    pub width: u32,
    pub height: u32,
    pub hot_x: u16,
    pub hot_y: u16,
    pub bgra: Vec<u8>,
}

/// Computes target cursor pixel dimensions and hotspot scaled from remote backing scale to the
/// local viewer monitor DPI (`scale = (viewer_dpi / 96.0) / remote_resolved_scale`).
pub fn compute_scaled_cursor_geometry(
    src_w: u32,
    src_h: u32,
    hot_x: u16,
    hot_y: u16,
    viewer_dpi: u32,
    remote_resolved_scale: u8,
) -> (u32, u32, u16, u16) {
    let ratio = (f64::from(viewer_dpi.max(96)) / 96.0) / f64::from(remote_resolved_scale.max(1));
    let target_w = ((f64::from(src_w.max(1)) * ratio).round() as u32).clamp(1, 128);
    let target_h = ((f64::from(src_h.max(1)) * ratio).round() as u32).clamp(1, 128);
    let target_hot_x =
        ((f64::from(hot_x) * ratio).round() as u32).min(target_w.saturating_sub(1)) as u16;
    let target_hot_y =
        ((f64::from(hot_y) * ratio).round() as u32).min(target_h.saturating_sub(1)) as u16;
    (target_w, target_h, target_hot_x, target_hot_y)
}

/// Rescales a BGRA8 cursor bitmap and its hotspot proportionally for `(viewer_dpi,
/// remote_resolved_scale)` using premultiplied-alpha bilinear filtering.
pub fn scale_cursor_bgra(
    src_w: u32,
    src_h: u32,
    hot_x: u16,
    hot_y: u16,
    bgra: &[u8],
    viewer_dpi: u32,
    remote_resolved_scale: u8,
) -> ScaledCursorBitmap {
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let (tw, th, thx, thy) =
        compute_scaled_cursor_geometry(sw, sh, hot_x, hot_y, viewer_dpi, remote_resolved_scale);
    let expected_src = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
    let expected_dst = (tw as usize).saturating_mul(th as usize).saturating_mul(4);

    if bgra.len() < expected_src {
        return ScaledCursorBitmap {
            width: tw,
            height: th,
            hot_x: thx,
            hot_y: thy,
            bgra: vec![0u8; expected_dst],
        };
    }

    if tw == sw && th == sh {
        return ScaledCursorBitmap {
            width: tw,
            height: th,
            hot_x: thx,
            hot_y: thy,
            bgra: bgra[..expected_src].to_vec(),
        };
    }

    let mut out = vec![0u8; expected_dst];
    let scale_x = f64::from(sw) / f64::from(tw);
    let scale_y = f64::from(sh) / f64::from(th);

    for dy in 0..th {
        let sy = ((f64::from(dy) + 0.5) * scale_y - 0.5).clamp(0.0, f64::from(sh - 1));
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let wy1 = sy - f64::from(y0);
        let wy0 = 1.0 - wy1;

        for dx in 0..tw {
            let sx = ((f64::from(dx) + 0.5) * scale_x - 0.5).clamp(0.0, f64::from(sw - 1));
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let wx1 = sx - f64::from(x0);
            let wx0 = 1.0 - wx1;

            let weights = [
                (x0, y0, wx0 * wy0),
                (x1, y0, wx1 * wy0),
                (x0, y1, wx0 * wy1),
                (x1, y1, wx1 * wy1),
            ];
            let mut acc_b = 0.0f64;
            let mut acc_g = 0.0f64;
            let mut acc_r = 0.0f64;
            let mut acc_a = 0.0f64;
            for (px, py, w) in weights {
                let off = ((py * sw + px) * 4) as usize;
                let a = f64::from(bgra[off + 3]) / 255.0;
                let wa = w * a;
                acc_b += f64::from(bgra[off]) * wa;
                acc_g += f64::from(bgra[off + 1]) * wa;
                acc_r += f64::from(bgra[off + 2]) * wa;
                acc_a += wa;
            }
            let dst_off = ((dy * tw + dx) * 4) as usize;
            if acc_a > 1e-6 {
                out[dst_off] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 2] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 3] = (acc_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    ScaledCursorBitmap {
        width: tw,
        height: th,
        hot_x: thx,
        hot_y: thy,
        bgra: out,
    }
}

#[derive(Clone, Debug)]
struct RetainedCursorShape {
    src_w: u32,
    src_h: u32,
    hot_x: u16,
    hot_y: u16,
    bgra: Vec<u8>,
}

type CursorCacheKey = (u64, u32, u32);

/// Platform-independent HiDPI-aware cursor LRU cache keyed by `(shape_hash, target_w, target_h)`.
///
/// Retains decoded raw BGRA cursor shapes so `WM_DPICHANGED` (dragging between 100% and 200%
/// monitors) or remote scale changes immediately reapply the properly scaled cursor without
/// waiting for the remote host to re-send PNG bytes.
pub struct RemoteCursorCacheCore<H: Copy + PartialEq> {
    entries: HashMap<CursorCacheKey, H>,
    order: Vec<CursorCacheKey>,
    raw_shapes: HashMap<u64, RetainedCursorShape>,
    raw_order: Vec<u64>,
    current_hash: u64,
    current_cursor: H,
    visible: bool,
    fallback_arrow: H,
}

impl<H: Copy + PartialEq> RemoteCursorCacheCore<H> {
    const MAX_ENTRIES: usize = 64;

    pub fn new(fallback_arrow: H) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            raw_shapes: HashMap::new(),
            raw_order: Vec::new(),
            current_hash: 0,
            current_cursor: fallback_arrow,
            visible: true,
            fallback_arrow,
        }
    }

    pub fn reset(&mut self, mut destroy: impl FnMut(H)) {
        for (_, handle) in self.entries.drain() {
            if handle != self.fallback_arrow {
                destroy(handle);
            }
        }
        self.order.clear();
        self.raw_shapes.clear();
        self.raw_order.clear();
        self.current_hash = 0;
        self.current_cursor = self.fallback_arrow;
        self.visible = true;
    }

    pub fn current_cursor(&self) -> Option<H> {
        self.visible.then_some(self.current_cursor)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_with_ops<E>(
        &mut self,
        shape_hash: u64,
        visible: bool,
        hot_x: u16,
        hot_y: u16,
        png: &[u8],
        viewer_dpi: u32,
        remote_resolved_scale: u8,
        decode_png: impl FnOnce(&[u8]) -> Result<(u32, u32, Vec<u8>), E>,
        mut create_cursor: impl FnMut(&ScaledCursorBitmap) -> Result<H, E>,
        mut destroy: impl FnMut(H),
    ) -> Option<H> {
        self.visible = visible;
        if !visible {
            return None;
        }
        if shape_hash == 0 {
            self.current_hash = 0;
            self.current_cursor = self.fallback_arrow;
            return Some(self.current_cursor);
        }

        if !png.is_empty()
            && !self.raw_shapes.contains_key(&shape_hash)
            && let Ok((src_w, src_h, bgra)) = decode_png(png)
        {
            self.insert_raw_shape(
                shape_hash,
                RetainedCursorShape {
                    src_w,
                    src_h,
                    hot_x,
                    hot_y,
                    bgra,
                },
            );
        }

        if let Some(raw) = self.raw_shapes.get(&shape_hash).cloned() {
            self.touch_raw_shape(shape_hash);
            let (target_w, target_h, _, _) = compute_scaled_cursor_geometry(
                raw.src_w,
                raw.src_h,
                raw.hot_x,
                raw.hot_y,
                viewer_dpi,
                remote_resolved_scale,
            );
            let key = (shape_hash, target_w, target_h);
            if let Some(&cached) = self.entries.get(&key) {
                self.touch_key(key);
                self.current_hash = shape_hash;
                self.current_cursor = cached;
                return Some(cached);
            }
            let scaled = scale_cursor_bgra(
                raw.src_w,
                raw.src_h,
                raw.hot_x,
                raw.hot_y,
                &raw.bgra,
                viewer_dpi,
                remote_resolved_scale,
            );
            if let Ok(handle) = create_cursor(&scaled) {
                self.insert_entry(key, handle, &mut destroy);
                self.current_hash = shape_hash;
                self.current_cursor = handle;
                return Some(handle);
            }
        }

        Some(self.current_cursor)
    }

    /// Reapplies the currently active remote cursor at a new `(viewer_dpi, remote_resolved_scale)`
    /// (e.g. immediately on `WM_DPICHANGED` or `DisplayChanged`).
    pub fn reapply_for_scale<E>(
        &mut self,
        viewer_dpi: u32,
        remote_resolved_scale: u8,
        mut create_cursor: impl FnMut(&ScaledCursorBitmap) -> Result<H, E>,
        mut destroy: impl FnMut(H),
    ) -> Option<H> {
        if !self.visible {
            return None;
        }
        if self.current_hash == 0 {
            self.current_cursor = self.fallback_arrow;
            return Some(self.current_cursor);
        }
        let Some(raw) = self.raw_shapes.get(&self.current_hash).cloned() else {
            return Some(self.current_cursor);
        };
        self.touch_raw_shape(self.current_hash);
        let (target_w, target_h, _, _) = compute_scaled_cursor_geometry(
            raw.src_w,
            raw.src_h,
            raw.hot_x,
            raw.hot_y,
            viewer_dpi,
            remote_resolved_scale,
        );
        let key = (self.current_hash, target_w, target_h);
        if let Some(&cached) = self.entries.get(&key) {
            self.touch_key(key);
            self.current_cursor = cached;
            return Some(cached);
        }
        let scaled = scale_cursor_bgra(
            raw.src_w,
            raw.src_h,
            raw.hot_x,
            raw.hot_y,
            &raw.bgra,
            viewer_dpi,
            remote_resolved_scale,
        );
        if let Ok(handle) = create_cursor(&scaled) {
            self.insert_entry(key, handle, &mut destroy);
            self.current_cursor = handle;
            return Some(handle);
        }
        Some(self.current_cursor)
    }

    fn touch_key(&mut self, key: CursorCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
            self.order.push(key);
        }
    }

    fn touch_raw_shape(&mut self, hash: u64) {
        if let Some(pos) = self.raw_order.iter().position(|h| *h == hash) {
            self.raw_order.remove(pos);
            self.raw_order.push(hash);
        }
    }

    fn insert_raw_shape(&mut self, hash: u64, shape: RetainedCursorShape) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.raw_shapes.entry(hash) {
            e.insert(shape);
            self.touch_raw_shape(hash);
            return;
        }
        if self.raw_shapes.len() >= Self::MAX_ENTRIES
            && let Some(evict) = self.raw_order.first().copied()
        {
            self.raw_order.remove(0);
            self.raw_shapes.remove(&evict);
        }
        self.raw_shapes.insert(hash, shape);
        self.raw_order.push(hash);
    }

    fn insert_entry(&mut self, key: CursorCacheKey, handle: H, destroy: &mut impl FnMut(H)) {
        if self.entries.len() >= Self::MAX_ENTRIES
            && let Some(evict) = self.order.first().copied()
        {
            self.order.remove(0);
            if let Some(old) = self.entries.remove(&evict)
                && old != self.fallback_arrow
            {
                destroy(old);
            }
        }
        self.entries.insert(key, handle);
        self.order.push(key);
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        BoundedViewCache, RemoteCursorCacheCore, ScaledCursorBitmap, VideoColorRange,
        VideoInputColorSpace, VideoProcAppliedState, VideoStreamColorKey,
        select_video_input_color_space,
    };
    use crate::viewer::input_map::VideoDestRect;
    use anyhow::{Context, Result, anyhow};
    use std::mem::ManuallyDrop;
    use windows::Win32::Foundation::{COLORREF, CloseHandle, HANDLE, HWND, RECT};
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
        D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA,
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
        DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
        DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
        DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
        DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGIFactory5,
        IDXGISwapChain1, IDXGISwapChain2,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HGDIOBJ,
    };
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_SET};
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyIcon, HCURSOR, HICON, ICONINFO, IDC_ARROW, LoadCursorW,
    };
    use windows::core::Interface;

    /// Decodes PNG / WebP / JPEG image bytes into top-down premultiplied/straight `BGRA8` pixels
    /// using native Windows Imaging Component (`IWICImagingFactory`, zero external image crates).
    pub fn decode_image_to_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
        if bytes.is_empty() {
            anyhow::bail!("empty image payload");
        }
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .context("CoCreateInstance(CLSID_WICImagingFactory) failed")?;
        let stream = unsafe { SHCreateMemStream(Some(bytes)) }
            .ok_or_else(|| anyhow!("SHCreateMemStream returned null"))?;
        unsafe {
            let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        }
        let decoder = unsafe {
            factory.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )
        }
        .context("WIC CreateDecoderFromStream failed")?;
        let frame = unsafe { decoder.GetFrame(0) }.context("WIC GetFrame(0) failed")?;
        let mut w = 0u32;
        let mut h = 0u32;
        unsafe { frame.GetSize(&mut w, &mut h) }?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            anyhow::bail!("invalid decoded image dimensions {w}x{h}");
        }

        let converter = unsafe { factory.CreateFormatConverter() }?;
        unsafe {
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        }
        let stride = w.checked_mul(4).ok_or_else(|| anyhow!("stride overflow"))?;
        let total = (stride as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| anyhow!("buffer overflow"))?;
        let mut bgra = vec![0u8; total];
        unsafe {
            converter.CopyPixels(std::ptr::null(), stride, &mut bgra)?;
        }
        Ok((w, h, bgra))
    }

    /// Creates a D3D11 device with BGRA + Video support and multithread protection enabled.
    pub fn create_viewer_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut dev_opt: Option<ID3D11Device> = None;
        let mut ctx_opt: Option<ID3D11DeviceContext> = None;

        let res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev_opt),
                None,
                Some(&mut ctx_opt),
            )
        };
        if res.is_err() {
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    windows::Win32::Foundation::HMODULE::default(),
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev_opt),
                    None,
                    Some(&mut ctx_opt),
                )
            }
            .context("D3D11CreateDevice failed on both hardware and WARP")?;
        }

        let dev = dev_opt.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
        let ctx = ctx_opt.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok((dev, ctx))
    }

    const MAX_CACHED_INPUT_VIEWS: usize = 24;
    const MAX_CACHED_OUTPUT_VIEWS: usize = 4;

    struct FrameLatencyWaitable(HANDLE);
    impl FrameLatencyWaitable {
        fn wait_bounded(&self, timeout_ms: u32) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = WaitForSingleObject(self.0, timeout_ms);
                }
            }
        }
    }
    impl Drop for FrameLatencyWaitable {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct VideoProcState {
        video_dev: ID3D11VideoDevice,
        video_ctx: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        input_views: BoundedViewCache<(usize, u32), ID3D11Texture2D, ID3D11VideoProcessorInputView>,
        output_views: BoundedViewCache<usize, ID3D11Texture2D, ID3D11VideoProcessorOutputView>,
        applied_state: VideoProcAppliedState,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    }

    impl VideoProcState {
        fn get_or_create_input_view(
            &mut self,
            src_tex: &ID3D11Texture2D,
            subresource: u32,
        ) -> Result<ID3D11VideoProcessorInputView> {
            let key = (src_tex.as_raw() as usize, subresource);
            let video_dev = &self.video_dev;
            let enumerator = &self.enumerator;
            self.input_views.get_or_insert(key, || {
                let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: subresource,
                        },
                    },
                };
                let mut in_view_opt: Option<ID3D11VideoProcessorInputView> = None;
                unsafe {
                    video_dev.CreateVideoProcessorInputView(
                        src_tex,
                        enumerator,
                        &in_desc,
                        Some(&mut in_view_opt),
                    )?;
                }
                let in_view = in_view_opt.ok_or_else(|| anyhow!("null VPIV"))?;
                // Retain a COM clone of `src_tex` alongside the pointer key to eliminate ABA reuse.
                Ok((src_tex.clone(), in_view))
            })
        }

        fn get_or_create_output_view(
            &mut self,
            backbuf: &ID3D11Texture2D,
        ) -> Result<ID3D11VideoProcessorOutputView> {
            let key = backbuf.as_raw() as usize;
            let video_dev = &self.video_dev;
            let enumerator = &self.enumerator;
            self.output_views.get_or_insert(key, || {
                let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut out_view_opt: Option<ID3D11VideoProcessorOutputView> = None;
                unsafe {
                    video_dev.CreateVideoProcessorOutputView(
                        backbuf,
                        enumerator,
                        &out_desc,
                        Some(&mut out_view_opt),
                    )?;
                }
                let out_view = out_view_opt.ok_or_else(|| anyhow!("null VPOV"))?;
                Ok((backbuf.clone(), out_view))
            })
        }

        fn apply_dirty_state(
            &mut self,
            src_rect: (i32, i32, i32, i32),
            dst_rect: (i32, i32, i32, i32),
            target_rect: (i32, i32, i32, i32),
            color_key: VideoStreamColorKey,
            need_bg_color: bool,
        ) {
            let dirty = self.applied_state.diff_and_commit(
                src_rect,
                dst_rect,
                target_rect,
                color_key,
                need_bg_color,
            );
            if !dirty.any() {
                return;
            }
            unsafe {
                if dirty.src_rect {
                    let r = RECT {
                        left: src_rect.0,
                        top: src_rect.1,
                        right: src_rect.2,
                        bottom: src_rect.3,
                    };
                    self.video_ctx.VideoProcessorSetStreamSourceRect(
                        &self.processor,
                        0,
                        true,
                        Some(&r),
                    );
                }
                if dirty.dst_rect {
                    let r = RECT {
                        left: dst_rect.0,
                        top: dst_rect.1,
                        right: dst_rect.2,
                        bottom: dst_rect.3,
                    };
                    self.video_ctx.VideoProcessorSetStreamDestRect(
                        &self.processor,
                        0,
                        true,
                        Some(&r),
                    );
                }
                if dirty.target_rect {
                    let r = RECT {
                        left: target_rect.0,
                        top: target_rect.1,
                        right: target_rect.2,
                        bottom: target_rect.3,
                    };
                    self.video_ctx.VideoProcessorSetOutputTargetRect(
                        &self.processor,
                        true,
                        Some(&r),
                    );
                }
                if dirty.bg_color {
                    let black = D3D11_VIDEO_COLOR {
                        Anonymous: D3D11_VIDEO_COLOR_0 {
                            RGBA: D3D11_VIDEO_COLOR_RGBA {
                                R: 0.0,
                                G: 0.0,
                                B: 0.0,
                                A: 1.0,
                            },
                        },
                    };
                    self.video_ctx.VideoProcessorSetOutputBackgroundColor(
                        &self.processor,
                        false,
                        &black,
                    );
                }
                if dirty.stream_color_space || dirty.output_color_space {
                    if let Ok(vc1) = self.video_ctx.cast::<ID3D11VideoContext1>() {
                        if dirty.stream_color_space {
                            let in_cs = match color_key {
                                VideoStreamColorKey::YCbCr(
                                    VideoInputColorSpace::YCbCrStudioPqBt2020,
                                ) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
                                VideoStreamColorKey::YCbCr(
                                    VideoInputColorSpace::YCbCrFullBt709,
                                ) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                                VideoStreamColorKey::YCbCr(
                                    VideoInputColorSpace::YCbCrStudioBt709,
                                ) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                                VideoStreamColorKey::RgbFullSrgb => {
                                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
                                }
                            };
                            vc1.VideoProcessorSetStreamColorSpace1(&self.processor, 0, in_cs);
                        }
                        if dirty.output_color_space {
                            vc1.VideoProcessorSetOutputColorSpace1(
                                &self.processor,
                                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                            );
                        }
                    } else if dirty.stream_color_space
                        && let VideoStreamColorKey::YCbCr(input_cs) = color_key
                    {
                        // D3D11_VIDEO_PROCESSOR_COLOR_SPACE bitfield:
                        // bit 2 = YCbCr_Matrix (1 = BT.709), bits 4..5 = Nominal_Range (1 = 16..235 studio, 2 = 0..255 full).
                        let nominal_bits = match input_cs {
                            VideoInputColorSpace::YCbCrFullBt709 => 2 << 4,
                            VideoInputColorSpace::YCbCrStudioBt709
                            | VideoInputColorSpace::YCbCrStudioPqBt2020 => 1 << 4,
                        };
                        let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                            _bitfield: (1 << 2) | nominal_bits,
                        };
                        self.video_ctx.VideoProcessorSetStreamColorSpace(
                            &self.processor,
                            0,
                            &in_cs,
                        );
                    }
                }
            }
        }
    }

    /// Zero-copy D3D11 SwapChain + `ID3D11VideoProcessor` renderer for the Windows Desktop Viewer.
    pub struct D3d11ViewerRenderer {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        swap_chain: Option<IDXGISwapChain1>,
        frame_latency_waitable: Option<FrameLatencyWaitable>,
        swap_chain_flags: u32,
        allow_tearing: bool,
        offscreen_rt: Option<ID3D11Texture2D>,
        canvas_w: u32,
        canvas_h: u32,
        color_range: VideoColorRange,
        vp: Option<VideoProcState>,
    }

    impl D3d11ViewerRenderer {
        /// Creates a windowed D3D11 SwapChain renderer targeting `hwnd` with
        /// `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT` + `SetMaximumFrameLatency(1)`.
        pub fn new_for_hwnd(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
            let (device, context) = create_viewer_d3d11_device()?;
            let cw = width.max(2);
            let ch = height.max(2);

            let dxgi_dev: IDXGIDevice = device.cast()?;
            let adapter = unsafe { dxgi_dev.GetAdapter() }?;
            let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }?;

            let allow_tearing = factory
                .cast::<IDXGIFactory5>()
                .ok()
                .map(|f5| {
                    let mut tearing: i32 = 0;
                    unsafe {
                        f5.CheckFeatureSupport(
                            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                            (&raw mut tearing).cast(),
                            std::mem::size_of::<i32>() as u32,
                        )
                        .is_ok()
                            && tearing != 0
                    }
                })
                .unwrap_or(false);

            let base_flags = if allow_tearing {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
            } else {
                0
            };
            let waitable_flags =
                base_flags | (DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32);

            let make_desc = |flags: u32| DXGI_SWAP_CHAIN_DESC1 {
                Width: cw,
                Height: ch,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: flags,
            };

            let (swap_chain, swap_chain_flags, frame_latency_waitable) = match unsafe {
                factory.CreateSwapChainForHwnd(
                    &device,
                    hwnd,
                    &make_desc(waitable_flags),
                    None,
                    None,
                )
            } {
                Ok(sc) => {
                    let waitable = sc.cast::<IDXGISwapChain2>().ok().and_then(|sc2| {
                        let _ = unsafe { sc2.SetMaximumFrameLatency(1) };
                        let h = unsafe { sc2.GetFrameLatencyWaitableObject() };
                        (!h.is_invalid()).then_some(FrameLatencyWaitable(h))
                    });
                    (sc, waitable_flags, waitable)
                }
                Err(waitable_err) => {
                    tracing::debug!(
                        "CreateSwapChainForHwnd(FRAME_LATENCY_WAITABLE_OBJECT) rejected ({waitable_err}); falling back to standard FlipDiscard"
                    );
                    let sc = unsafe {
                        factory.CreateSwapChainForHwnd(
                            &device,
                            hwnd,
                            &make_desc(base_flags),
                            None,
                            None,
                        )
                    }
                    .context("CreateSwapChainForHwnd failed")?;
                    (sc, base_flags, None)
                }
            };
            unsafe {
                let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            }

            Ok(Self {
                device,
                context,
                swap_chain: Some(swap_chain),
                frame_latency_waitable,
                swap_chain_flags,
                allow_tearing,
                offscreen_rt: None,
                canvas_w: cw,
                canvas_h: ch,
                color_range: VideoColorRange::Limited,
                vp: None,
            })
        }

        /// Creates an offscreen D3D11 renderer (used by `--probe-viewer` real E2E GPU benchmark).
        pub fn new_offscreen(width: u32, height: u32) -> Result<Self> {
            let (device, context) = create_viewer_d3d11_device()?;
            let cw = width.max(2);
            let ch = height.max(2);
            let rt = Self::create_bgra_rt(&device, cw, ch)?;
            Ok(Self {
                device,
                context,
                swap_chain: None,
                frame_latency_waitable: None,
                swap_chain_flags: 0,
                allow_tearing: false,
                offscreen_rt: Some(rt),
                canvas_w: cw,
                canvas_h: ch,
                color_range: VideoColorRange::Limited,
                vp: None,
            })
        }

        pub fn set_color_range(&mut self, range: VideoColorRange) {
            self.color_range = range;
        }

        pub fn color_range(&self) -> VideoColorRange {
            self.color_range
        }

        pub fn device(&self) -> ID3D11Device {
            self.device.clone()
        }

        pub fn context(&self) -> ID3D11DeviceContext {
            self.context.clone()
        }

        pub fn resize(&mut self, width: u32, height: u32) {
            let cw = width.max(2);
            let ch = height.max(2);
            if cw == self.canvas_w && ch == self.canvas_h {
                return;
            }
            self.canvas_w = cw;
            self.canvas_h = ch;
            // Strictly release ALL cached swapchain backbuffer VPOVs and texture refs BEFORE
            // calling `ResizeBuffers`, and clear deferred immediate-context references.
            if let Some(ref mut vp) = self.vp {
                vp.output_views.clear();
                vp.input_views.clear();
            }
            self.vp = None;
            if let Some(ref sc) = self.swap_chain {
                unsafe {
                    self.context.ClearState();
                    self.context.Flush();
                }
                let flags = DXGI_SWAP_CHAIN_FLAG(self.swap_chain_flags as i32);
                if let Err(err) =
                    unsafe { sc.ResizeBuffers(2, cw, ch, DXGI_FORMAT_B8G8R8A8_UNORM, flags) }
                {
                    tracing::warn!("DXGI ResizeBuffers({cw}x{ch}) failed: {err}");
                }
            } else if let Ok(rt) = Self::create_bgra_rt(&self.device, cw, ch) {
                self.offscreen_rt = Some(rt);
            }
        }

        /// Clears the swapchain to pure black (used on disconnect / host switch).
        pub fn clear_black(&mut self) {
            if let Some(ref waitable) = self.frame_latency_waitable {
                waitable.wait_bounded(16);
            }
            let Ok(backbuf) = self.target_texture() else {
                return;
            };
            let mut rtv_opt = None;
            if unsafe {
                self.device
                    .CreateRenderTargetView(&backbuf, None, Some(&mut rtv_opt))
            }
            .is_ok()
                && let Some(rtv) = rtv_opt
            {
                let black = [0.0f32, 0.0, 0.0, 1.0];
                unsafe {
                    self.context.ClearRenderTargetView(&rtv, &black);
                }
                self.present_swapchain();
            }
        }

        /// Converts GPU NV12 / P010 `src_tex` directly into the SwapChain backbuffer via
        /// `ID3D11VideoProcessor` with aspect-fitted letterboxing and presents immediately,
        /// using the renderer's configured [`VideoColorRange`].
        pub fn present_video_texture(
            &mut self,
            src_tex: &ID3D11Texture2D,
            subresource: u32,
            src_w: u32,
            src_h: u32,
            is_p010: bool,
            is_hdr_pq: bool,
        ) -> Result<()> {
            self.present_video_texture_with_range(
                src_tex,
                subresource,
                src_w,
                src_h,
                is_p010,
                is_hdr_pq,
                self.color_range,
            )
        }

        /// Converts GPU NV12 / P010 `src_tex` directly into the SwapChain backbuffer via
        /// `ID3D11VideoProcessor` with explicit [`VideoColorRange`] (`Full` vs `Limited`) so
        /// macOS Full-Range and Windows Studio-Range streams both map accurately to sRGB output.
        #[allow(clippy::too_many_arguments)]
        pub fn present_video_texture_with_range(
            &mut self,
            src_tex: &ID3D11Texture2D,
            subresource: u32,
            src_w: u32,
            src_h: u32,
            is_p010: bool,
            is_hdr_pq: bool,
            color_range: VideoColorRange,
        ) -> Result<()> {
            if let Some(ref waitable) = self.frame_latency_waitable {
                waitable.wait_bounded(16);
            }
            let backbuf = self.target_texture()?;
            self.ensure_video_processor(src_w, src_h)?;
            let canvas_w = self.canvas_w as i32;
            let canvas_h = self.canvas_h as i32;
            let vp = self
                .vp
                .as_mut()
                .ok_or_else(|| anyhow!("video processor missing"))?;

            let in_view = vp.get_or_create_input_view(src_tex, subresource)?;
            let out_view = vp.get_or_create_output_view(&backbuf)?;

            let fit = VideoDestRect::aspect_fit(canvas_w, canvas_h, src_w, src_h);
            let input_cs = select_video_input_color_space(is_p010, is_hdr_pq, color_range);
            vp.apply_dirty_state(
                (0, 0, src_w as i32, src_h as i32),
                (
                    fit.left,
                    fit.top,
                    fit.left + fit.width,
                    fit.top + fit.height,
                ),
                (0, 0, canvas_w, canvas_h),
                VideoStreamColorKey::YCbCr(input_cs),
                true,
            );

            unsafe {
                let mut stream = [D3D11_VIDEO_PROCESSOR_STREAM {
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
                let blt_res = vp
                    .video_ctx
                    .VideoProcessorBlt(&vp.processor, &out_view, 0, &stream);
                // Explicitly drop pInputSurface wrapper inside stream array.
                ManuallyDrop::drop(&mut stream[0].pInputSurface);
                blt_res.context("VideoProcessorBlt failed")?;
            }

            self.present_swapchain();
            Ok(())
        }

        /// Presents a decoded BGRA8 still image (e.g. Winlogon lock-screen PNG) aspect-fitted.
        pub fn present_still_bgra(&mut self, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
            if w == 0 || h == 0 || bgra.len() < (w as usize * h as usize * 4) {
                anyhow::bail!("invalid still BGRA buffer");
            }
            if let Some(ref waitable) = self.frame_latency_waitable {
                waitable.wait_bounded(16);
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr().cast(),
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex_opt: Option<ID3D11Texture2D> = None;
            unsafe {
                self.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut tex_opt))?;
            }
            let src_tex = tex_opt.ok_or_else(|| anyhow!("CreateTexture2D returned null"))?;

            let backbuf = self.target_texture()?;
            self.ensure_video_processor(w, h)?;
            let canvas_w = self.canvas_w as i32;
            let canvas_h = self.canvas_h as i32;
            let vp = self
                .vp
                .as_mut()
                .ok_or_else(|| anyhow!("video processor missing"))?;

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
            let mut in_view_opt = None;
            unsafe {
                vp.video_dev.CreateVideoProcessorInputView(
                    &src_tex,
                    &vp.enumerator,
                    &in_desc,
                    Some(&mut in_view_opt),
                )?;
            }
            let in_view = in_view_opt.ok_or_else(|| anyhow!("null VPIV"))?;
            let out_view = vp.get_or_create_output_view(&backbuf)?;

            let fit = VideoDestRect::aspect_fit(canvas_w, canvas_h, w, h);
            vp.apply_dirty_state(
                (0, 0, w as i32, h as i32),
                (
                    fit.left,
                    fit.top,
                    fit.left + fit.width,
                    fit.top + fit.height,
                ),
                (0, 0, canvas_w, canvas_h),
                VideoStreamColorKey::RgbFullSrgb,
                true,
            );

            unsafe {
                let mut stream = [D3D11_VIDEO_PROCESSOR_STREAM {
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
                let res = vp
                    .video_ctx
                    .VideoProcessorBlt(&vp.processor, &out_view, 0, &stream);
                ManuallyDrop::drop(&mut stream[0].pInputSurface);
                res?;
            }

            self.present_swapchain();
            Ok(())
        }

        fn target_texture(&self) -> Result<ID3D11Texture2D> {
            if let Some(ref sc) = self.swap_chain {
                unsafe { sc.GetBuffer::<ID3D11Texture2D>(0) }
                    .context("SwapChain GetBuffer(0) failed")
            } else {
                self.offscreen_rt
                    .clone()
                    .ok_or_else(|| anyhow!("missing offscreen render target"))
            }
        }

        fn present_swapchain(&self) {
            if let Some(ref sc) = self.swap_chain {
                let flags = if self.allow_tearing {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT(0)
                };
                let _ = unsafe { sc.Present(0, flags) };
            }
        }

        fn ensure_video_processor(&mut self, src_w: u32, src_h: u32) -> Result<()> {
            if let Some(ref vp) = self.vp
                && vp.src_w == src_w
                && vp.src_h == src_h
                && vp.dst_w == self.canvas_w
                && vp.dst_h == self.canvas_h
            {
                return Ok(());
            }
            let video_dev: ID3D11VideoDevice = self.device.cast()?;
            let video_ctx: ID3D11VideoContext = self.context.cast()?;
            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: src_w.max(2),
                InputHeight: src_h.max(2),
                OutputWidth: self.canvas_w.max(2),
                OutputHeight: self.canvas_h.max(2),
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let enumerator = unsafe { video_dev.CreateVideoProcessorEnumerator(&content_desc) }
                .context("CreateVideoProcessorEnumerator failed")?;
            let processor = unsafe { video_dev.CreateVideoProcessor(&enumerator, 0) }
                .context("CreateVideoProcessor failed")?;
            self.vp = Some(VideoProcState {
                video_dev,
                video_ctx,
                enumerator,
                processor,
                input_views: BoundedViewCache::new(MAX_CACHED_INPUT_VIEWS),
                output_views: BoundedViewCache::new(MAX_CACHED_OUTPUT_VIEWS),
                applied_state: VideoProcAppliedState::new(),
                src_w,
                src_h,
                dst_w: self.canvas_w,
                dst_h: self.canvas_h,
            });
            Ok(())
        }

        fn create_bgra_rt(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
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
            let mut tex_opt = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex_opt)) }?;
            tex_opt.ok_or_else(|| anyhow!("CreateTexture2D returned null"))
        }
    }

    /// 64-entry HiDPI-aware LRU cache of native Win32 hardware `HCURSOR` handles built from remote
    /// `CursorUpdate` PNG bitmaps + hotspot coordinates, keyed by `(shape_hash, target_w, target_h)`.
    pub struct RemoteCursorCache {
        core: RemoteCursorCacheCore<HCURSOR>,
    }

    impl RemoteCursorCache {
        pub fn new() -> Self {
            let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
            Self {
                core: RemoteCursorCacheCore::new(arrow),
            }
        }

        pub fn reset(&mut self) {
            self.core.reset(destroy_hcursor);
        }

        pub fn current_cursor(&self) -> Option<HCURSOR> {
            self.core.current_cursor()
        }

        /// Applies a decoded remote cursor shape (PNG bytes + hotspot) scaled for
        /// `(viewer_dpi, remote_resolved_scale)` and returns the active `HCURSOR`.
        #[allow(clippy::too_many_arguments)]
        pub fn apply(
            &mut self,
            shape_hash: u64,
            visible: bool,
            hot_x: u16,
            hot_y: u16,
            png: &[u8],
            viewer_dpi: u32,
            remote_resolved_scale: u8,
        ) -> Option<HCURSOR> {
            self.core.apply_with_ops(
                shape_hash,
                visible,
                hot_x,
                hot_y,
                png,
                viewer_dpi,
                remote_resolved_scale,
                decode_image_to_bgra,
                create_hcursor_from_scaled,
                destroy_hcursor,
            )
        }

        /// Immediately rescales and reapplies the current cursor when `WM_DPICHANGED` or remote
        /// display scale changes.
        pub fn reapply_for_scale(
            &mut self,
            viewer_dpi: u32,
            remote_resolved_scale: u8,
        ) -> Option<HCURSOR> {
            self.core.reapply_for_scale(
                viewer_dpi,
                remote_resolved_scale,
                create_hcursor_from_scaled,
                destroy_hcursor,
            )
        }
    }

    impl Drop for RemoteCursorCache {
        fn drop(&mut self) {
            self.reset();
        }
    }

    fn destroy_hcursor(hcur: HCURSOR) {
        if !hcur.is_invalid() {
            unsafe {
                let _ = DestroyIcon(HICON(hcur.0));
            }
        }
    }

    fn create_hcursor_from_scaled(scaled: &ScaledCursorBitmap) -> Result<HCURSOR> {
        create_hcursor_from_bgra(
            scaled.width,
            scaled.height,
            scaled.hot_x,
            scaled.hot_y,
            &scaled.bgra,
        )
    }

    fn create_hcursor_from_bgra(
        w: u32,
        h: u32,
        hot_x: u16,
        hot_y: u16,
        bgra: &[u8],
    ) -> Result<HCURSOR> {
        let w_clamped = w.clamp(1, 128);
        let h_clamped = h.clamp(1, 128);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w_clamped as i32,
                biHeight: -(h_clamped as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm_color =
            unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
                .context("CreateDIBSection failed for remote cursor")?;
        if bits_ptr.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            }
            anyhow::bail!("CreateDIBSection returned null bits");
        }
        let copy_row = (w_clamped * 4) as usize;
        let src_row = (w * 4) as usize;
        for row in 0..(h_clamped as usize) {
            let src_off = row * src_row;
            if src_off + copy_row > bgra.len() {
                break;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bgra.as_ptr().add(src_off),
                    bits_ptr.cast::<u8>().add(row * copy_row),
                    copy_row,
                );
            }
        }
        // Pass an explicit zeroed 1bpp monochrome AND mask (16-bit row-aligned per Win32 GDI)
        // instead of `None` (uninitialized memory) so 32-bit ARGB remote cursors always render cleanly.
        let mask_row_bytes = (w_clamped as usize).div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_row_bytes * (h_clamped as usize)];
        let hbm_mask = unsafe {
            CreateBitmap(
                w_clamped as i32,
                h_clamped as i32,
                1,
                1,
                Some(mask_bits.as_ptr().cast()),
            )
        };
        let ii = ICONINFO {
            fIcon: false.into(),
            xHotspot: u32::from(hot_x).min(w_clamped.saturating_sub(1)),
            yHotspot: u32::from(hot_y).min(h_clamped.saturating_sub(1)),
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon_res = unsafe { CreateIconIndirect(&ii) };
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        }
        let _ = COLORREF(0);
        let hicon = icon_res.context("CreateIconIndirect failed")?;
        Ok(HCURSOR(hicon.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_pq_color_space_classifier_handles_bt2020_pq_and_sdr() {
        assert!(is_hdr_pq_color_space(Some("bt2020"), Some("pq")));
        assert!(is_hdr_pq_color_space(Some("BT2020"), Some("SMPTE2084")));
        assert!(is_hdr_pq_color_space(None, Some("pq")));
        assert!(!is_hdr_pq_color_space(Some("bt709"), Some("srgb")));
        assert!(!is_hdr_pq_color_space(Some("display_p3"), Some("srgb")));
        assert!(!is_hdr_pq_color_space(Some("bt2020"), Some("hlg")));
        assert!(!is_hdr_pq_color_space(None, None));

        assert!(select_video_input_is_hdr_pq(true, true));
        assert!(!select_video_input_is_hdr_pq(false, true));
        assert!(!select_video_input_is_hdr_pq(true, false));

        // Explicit color_range negotiation switches between Full (macOS) and Studio (Windows) BT.709.
        assert_eq!(
            resolve_video_color_range(Some("full"), Some("windows")),
            VideoColorRange::Full
        );
        assert_eq!(
            resolve_video_color_range(Some("limited"), Some("macos")),
            VideoColorRange::Limited
        );
        assert_eq!(
            resolve_video_color_range(None, Some("macOS")),
            VideoColorRange::Full
        );
        assert_eq!(
            resolve_video_color_range(None, Some("windows")),
            VideoColorRange::Limited
        );
        assert_eq!(
            resolve_video_color_range(None, None),
            VideoColorRange::Limited
        );

        assert_eq!(
            select_video_input_color_space(false, false, VideoColorRange::Full),
            VideoInputColorSpace::YCbCrFullBt709
        );
        assert_eq!(
            select_video_input_color_space(true, false, VideoColorRange::Full),
            VideoInputColorSpace::YCbCrFullBt709
        );
        assert_eq!(
            select_video_input_color_space(false, false, VideoColorRange::Limited),
            VideoInputColorSpace::YCbCrStudioBt709
        );
        // HDR10 PQ always uses BT.2020 PQ Studio regardless of SDR color_range hint.
        assert_eq!(
            select_video_input_color_space(true, true, VideoColorRange::Full),
            VideoInputColorSpace::YCbCrStudioPqBt2020
        );
    }

    #[test]
    fn remote_cursor_cache_rescales_64x64_2x_to_32x32_at_96_dpi_and_reapplies_on_dpi_change() {
        // 64x64 @2x cursor with opaque white interior and hotspot (10, 12).
        let mut src_bgra = vec![0u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 0..64 {
                let off = (y * 64 + x) * 4;
                src_bgra[off] = 255;
                src_bgra[off + 1] = 255;
                src_bgra[off + 2] = 255;
                src_bgra[off + 3] = 255;
            }
        }

        let mut cache = RemoteCursorCacheCore::<u32>::new(0);
        let mut created: Vec<(u32, u32, u16, u16)> = Vec::new();
        let mut destroyed: Vec<u32> = Vec::new();
        let mut next_handle = 1u32;

        let handle_96 = cache.apply_with_ops::<()>(
            0xABCD,
            true,
            10,
            12,
            b"fake-png",
            96,
            2,
            |_| Ok((64, 64, src_bgra.clone())),
            |scaled| {
                assert_eq!(scaled.width, 32);
                assert_eq!(scaled.height, 32);
                assert_eq!(scaled.hot_x, 5);
                assert_eq!(scaled.hot_y, 6);
                assert_eq!(scaled.bgra.len(), 32 * 32 * 4);
                assert_eq!(scaled.bgra[0..4], [255, 255, 255, 255]);
                created.push((scaled.width, scaled.height, scaled.hot_x, scaled.hot_y));
                let h = next_handle;
                next_handle += 1;
                Ok(h)
            },
            |h| destroyed.push(h),
        );
        assert_eq!(handle_96, Some(1));
        assert_eq!(created, vec![(32, 32, 5, 6)]);

        // Drag window to a 200% (192 DPI) monitor -> WM_DPICHANGED immediately reapplies 64x64!
        let handle_192 = cache.reapply_for_scale::<()>(
            192,
            2,
            |scaled| {
                created.push((scaled.width, scaled.height, scaled.hot_x, scaled.hot_y));
                let h = next_handle;
                next_handle += 1;
                Ok(h)
            },
            |h| destroyed.push(h),
        );
        assert_eq!(handle_192, Some(2));
        assert_eq!(created, vec![(32, 32, 5, 6), (64, 64, 10, 12)]);

        // Drag back to 100% (96 DPI) monitor -> cache hit on (0xABCD, 32, 32), zero recreations!
        let handle_96_cached = cache.reapply_for_scale::<()>(
            96,
            2,
            |_| panic!("expected (shape_hash, 32, 32) cache hit"),
            |h| destroyed.push(h),
        );
        assert_eq!(handle_96_cached, Some(1));
        assert_eq!(cache.current_cursor(), Some(1));

        // Reset destroys both created handles (never the fallback 0).
        cache.reset(|h| destroyed.push(h));
        destroyed.sort_unstable();
        assert_eq!(destroyed, vec![1, 2]);
        assert_eq!(cache.current_cursor(), Some(0));
    }

    #[test]
    fn remote_cursor_cache_raw_shapes_use_true_lru_across_65_transient_shapes() {
        let mut cache = RemoteCursorCacheCore::<u32>::new(0);
        let mut next_handle = 1u32;
        let bgra_32 = vec![255u8; 32 * 32 * 4];

        // Seed hot cursor shape 0x1111 at 96 DPI (@1x).
        let hot_h = cache
            .apply_with_ops::<()>(
                0x1111,
                true,
                2,
                3,
                b"hot",
                96,
                1,
                |_| Ok((32, 32, bgra_32.clone())),
                |_| {
                    let h = next_handle;
                    next_handle += 1;
                    Ok(h)
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(hot_h, 1);

        // Churn 70 transient shapes while touching hot shape 0x1111 via hash-only updates every
        // 30 shapes so true LRU keeps 0x1111 resident while evicting cold transient shapes.
        for i in 1u64..=70 {
            let transient_hash = 0x2000 + i;
            let _ = cache.apply_with_ops::<()>(
                transient_hash,
                true,
                1,
                1,
                b"transient",
                96,
                1,
                |_| Ok((32, 32, bgra_32.clone())),
                |_| {
                    let h = next_handle;
                    next_handle += 1;
                    Ok(h)
                },
                |_| {},
            );
            if i % 30 == 0 {
                // Hash-only reuse of hot shape (empty PNG) must hit raw_shapes and refresh LRU!
                let reused = cache.apply_with_ops::<()>(
                    0x1111,
                    true,
                    2,
                    3,
                    &[],
                    96,
                    1,
                    |_| panic!("should not decode empty PNG"),
                    |_| {
                        let h = next_handle;
                        next_handle += 1;
                        Ok(h)
                    },
                    |_| {},
                );
                assert_eq!(reused, Some(hot_h));
            }
        }

        // After 70 transient shapes (> MAX_ENTRIES = 64), hot shape 0x1111 must STILL be in
        // raw_shapes so hash-only apply + WM_DPICHANGED rescale to 192 DPI succeeds!
        let _ = cache.apply_with_ops::<()>(
            0x1111,
            true,
            2,
            3,
            &[],
            96,
            1,
            |_| panic!("should not decode empty PNG"),
            |_| {
                let h = next_handle;
                next_handle += 1;
                Ok(h)
            },
            |_| {},
        );
        let mut rescaled_dim = None;
        let scaled_192 = cache.reapply_for_scale::<()>(
            192,
            1,
            |scaled| {
                rescaled_dim = Some((scaled.width, scaled.height, scaled.hot_x, scaled.hot_y));
                let h = next_handle;
                next_handle += 1;
                Ok(h)
            },
            |_| {},
        );
        assert!(scaled_192.is_some());
        assert_eq!(
            rescaled_dim,
            Some((64, 64, 4, 6)),
            "hot shape must survive >64 transient shapes under true LRU and rescale on WM_DPICHANGED"
        );
    }

    #[test]
    fn video_proc_applied_state_skips_redundant_setters_and_redirties_on_change() {
        let mut st = VideoProcAppliedState::new();
        let d1 = st.diff_and_commit(
            (0, 0, 1920, 1080),
            (0, 50, 1600, 950),
            (0, 0, 1600, 1000),
            VideoStreamColorKey::YCbCr(VideoInputColorSpace::YCbCrStudioBt709),
            true,
        );
        assert!(d1.src_rect && d1.dst_rect && d1.target_rect && d1.bg_color);
        assert!(d1.stream_color_space && d1.output_color_space);

        // Identical second frame triggers ZERO setters.
        let d2 = st.diff_and_commit(
            (0, 0, 1920, 1080),
            (0, 50, 1600, 950),
            (0, 0, 1600, 1000),
            VideoStreamColorKey::YCbCr(VideoInputColorSpace::YCbCrStudioBt709),
            true,
        );
        assert!(!d2.any());

        // Switching to still-frame RGB triggers ONLY stream_color_space.
        let d3 = st.diff_and_commit(
            (0, 0, 1920, 1080),
            (0, 50, 1600, 950),
            (0, 0, 1600, 1000),
            VideoStreamColorKey::RgbFullSrgb,
            true,
        );
        assert!(d3.stream_color_space);
        assert!(
            !d3.src_rect
                && !d3.dst_rect
                && !d3.target_rect
                && !d3.bg_color
                && !d3.output_color_space
        );

        // Reset (e.g. swapchain resize) re-arms all setters cleanly.
        st.reset();
        let d4 = st.diff_and_commit(
            (0, 0, 1920, 1080),
            (0, 50, 1600, 950),
            (0, 0, 1600, 1000),
            VideoStreamColorKey::YCbCr(VideoInputColorSpace::YCbCrFullBt709),
            true,
        );
        assert!(
            d4.src_rect
                && d4.dst_rect
                && d4.target_rect
                && d4.bg_color
                && d4.stream_color_space
                && d4.output_color_space
        );
    }

    #[test]
    fn bounded_view_cache_reuses_keys_retains_owners_and_clears_before_resize() {
        use std::sync::Arc;
        let mut cache = BoundedViewCache::<(usize, u32), Arc<u32>, u64>::new(2);
        let mut created = 0u64;
        let owner_a = Arc::new(10u32);
        let owner_b = Arc::new(20u32);
        let owner_c = Arc::new(30u32);

        let v1 = cache
            .get_or_insert::<(), _>((0x1000, 0), || {
                created += 1;
                Ok((Arc::clone(&owner_a), 100))
            })
            .unwrap();
        assert_eq!(v1, 100);
        assert_eq!(
            Arc::strong_count(&owner_a),
            2,
            "cache must retain texture owner against ABA"
        );

        // Cache hit does not recreate.
        let v1_hit = cache
            .get_or_insert::<(), _>((0x1000, 0), || panic!("expected VPIV cache hit"))
            .unwrap();
        assert_eq!(v1_hit, 100);

        // Distinct subresource on same texture pointer creates a distinct entry.
        let v2 = cache
            .get_or_insert::<(), _>((0x1000, 1), || {
                created += 1;
                Ok((Arc::clone(&owner_b), 101))
            })
            .unwrap();
        assert_eq!(v2, 101);
        assert_eq!(cache.len(), 2);

        // Eviction drops oldest owner cleanly.
        let _ = cache
            .get_or_insert::<(), _>((0x2000, 0), || {
                created += 1;
                Ok((Arc::clone(&owner_c), 102))
            })
            .unwrap();
        assert_eq!(created, 3);
        assert_eq!(
            Arc::strong_count(&owner_a),
            1,
            "evicted texture owner must be released"
        );

        // Clear before ResizeBuffers drops every retained backbuffer owner.
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(Arc::strong_count(&owner_b), 1);
        assert_eq!(Arc::strong_count(&owner_c), 1);
    }
}
