//! Windows desktop capture sources: WGC (`DirectXPixelFormat::R16G16B16A16Float` / `B8G8R8A8UIntNormalized`),
//! DXGI Desktop Duplication (`IDXGIOutput5::DuplicateOutput1` with FP16/BGRA8 format negotiation +
//! `IDXGIOutput6::GetDesc1` HDR detection), and GDI fallback (for `WinSta0\Winlogon` / disconnected RDP).

use crate::display::{MonitorDescriptor, find_primary_monitor, select_active_display};

/// Bounded kernel wait timeout (ms) for `IDXGIOutputDuplication::AcquireNextFrame` during
/// steady-state capture so WDDM wakes the capture thread in `<0.2ms` upon desktop present while
/// blocking at 0% CPU when idle and staying responsive (`<= 8ms`) to stop/pause/keyframe/still.
pub const DXGI_ACQUIRE_STEADY_WAIT_MS: u32 = 8;

/// Initial frame wait timeout (ms) on a freshly opened or switched DXGI Desktop Duplication output.
pub const DXGI_ACQUIRE_INITIAL_WAIT_MS: u32 = 16;

/// Consecutive initial `DXGI_ERROR_WAIT_TIMEOUT` polls (~192ms) before DXGI Desktop Duplication
/// seeds a single initial desktop frame via GDI so a freshly switched 100%-static virtual display
/// emits its first IDR keyframe promptly without waiting for desktop animation.
pub const DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD: u32 = 12;

/// Returns `true` when DXGI Desktop Duplication has not yet received any frame since opening and
/// has timed out repeatedly on a static display, warranting a one-shot initial GDI frame seed.
pub const fn dxgi_should_bootstrap_initial_frame(
    has_previous_frame: bool,
    initial_timeout_count: u32,
) -> bool {
    !has_previous_frame && initial_timeout_count >= DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD
}

/// Pure-Rust target monitor resolution state machine for capture start & mid-session recovery.
///
/// - Preserves strict target binding (`target_device_name`) during normal mode switches so capture
///   never leaks the physical display while a virtual display is rotating or re-attaching.
/// - When `allow_virtual_rebind` is enabled after bounded retries and `prefer_virtual` is true,
///   rebinds cleanly to another live virtual display (e.g. if Windows renumbered `DISPLAY2 -> DISPLAY3`).
/// - When `allow_physical_fallback` is enabled after sustained virtual display unavailability,
///   falls back honestly to the primary physical display instead of hanging capture forever.
pub fn resolve_target_monitor_from_list(
    monitors: &[MonitorDescriptor],
    prefer_virtual: bool,
    target_device_name: Option<&str>,
    allow_virtual_rebind: bool,
    allow_physical_fallback: bool,
) -> Option<(String, bool)> {
    if let Some(target) = target_device_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(exact) = monitors
            .iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(target))
        {
            return Some((exact.device_name.clone(), exact.is_virtual));
        }
        if allow_virtual_rebind
            && prefer_virtual
            && let Some(rebound) = monitors
                .iter()
                .find(|m| m.is_virtual && m.width >= 360 && m.height >= 360)
        {
            return Some((rebound.device_name.clone(), true));
        }
        if allow_physical_fallback && let Some(primary) = find_primary_monitor(monitors) {
            return Some((primary.device_name, primary.is_virtual));
        }
        return None;
    }

    if let Some(chosen) = select_active_display(monitors, prefer_virtual).1 {
        return Some((chosen.device_name, chosen.is_virtual));
    }
    None
}

/// Computes the `IDXGIOutputDuplication::AcquireNextFrame` timeout in milliseconds:
/// - `0` when the encoder already has queued/in-flight output (or an immediate keyframe can be
///   re-encoded from the cached frame) so we drain without blocking.
/// - `16` on the very first frame (`!has_previous_frame`) so an idle display delivers promptly.
/// - `8` during steady-state capture so WDDM wakes immediately on present (`<0.2ms`) with 0% idle
///   CPU and `<= 8ms` control responsiveness.
pub const fn dxgi_acquire_wait_ms(
    has_previous_frame: bool,
    has_pending_encoder_output: bool,
) -> u32 {
    if has_pending_encoder_output {
        0
    } else if !has_previous_frame {
        DXGI_ACQUIRE_INITIAL_WAIT_MS
    } else {
        DXGI_ACQUIRE_STEADY_WAIT_MS
    }
}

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

/// Dirty-area percentage threshold (`< 60%`) below which DXGI Desktop Duplication copies only
/// changed sub-rectangles (`CopySubresourceRegion`) and restricts downstream GPU YUV conversion
/// to the dirty union instead of touching the entire 4K frame.
pub const DXGI_DIRTY_AREA_FULL_COPY_THRESHOLD_PCT: u64 = 60;

/// Maximum accumulated partial dirty/move rectangles before collapsing cleanly to a full-frame
/// copy (prevents excessive per-rect `CopySubresourceRegion` command overhead).
pub const DXGI_MAX_ACCUMULATED_DIRTY_RECTS: usize = 64;

/// Maximum per-frame DXGI metadata rect count queried into reusable scratch buffers (`2048` rects).
#[cfg_attr(not(windows), allow(dead_code))]
const DXGI_MAX_QUERY_META_RECTS: usize = 2048;

/// Platform-independent half-open `[left, right) x [top, bottom)` dirty pixel rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl DirtyRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn full_frame(width: u32, height: u32) -> Self {
        Self {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        }
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }

    #[inline]
    pub const fn width(self) -> u32 {
        if self.right > self.left {
            (self.right - self.left) as u32
        } else {
            0
        }
    }

    #[inline]
    pub const fn height(self) -> u32 {
        if self.bottom > self.top {
            (self.bottom - self.top) as u32
        } else {
            0
        }
    }

    #[inline]
    pub const fn area(self) -> u64 {
        (self.width() as u64) * (self.height() as u64)
    }

    /// Clamps `self` to `[0, frame_w] x [0, frame_h]`, returning `None` if empty after clamping.
    #[inline]
    pub fn clamp(self, frame_w: u32, frame_h: u32) -> Option<Self> {
        let max_w = i32::try_from(frame_w).unwrap_or(i32::MAX);
        let max_h = i32::try_from(frame_h).unwrap_or(i32::MAX);
        let r = Self {
            left: self.left.clamp(0, max_w),
            top: self.top.clamp(0, max_h),
            right: self.right.clamp(0, max_w),
            bottom: self.bottom.clamp(0, max_h),
        };
        r.is_valid().then_some(r)
    }

    /// Returns the minimal axis-aligned bounding box containing both `self` and `other`.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// Expands `self` outward to even `[left, right) x [top, bottom)` boundaries clamped to
    /// `(frame_w & !1, frame_h & !1)` so 4:2:0 NV12/P010 chroma 2x2 blocks align cleanly.
    #[inline]
    pub fn align_even_for_yuv420(self, frame_w: u32, frame_h: u32) -> Option<Self> {
        let even_w = (frame_w & !1) as i32;
        let even_h = (frame_h & !1) as i32;
        if even_w < 2 || even_h < 2 {
            return None;
        }
        let clamped = self.clamp(even_w as u32, even_h as u32)?;
        let left = clamped.left & !1;
        let top = clamped.top & !1;
        let right = ((clamped.right + 1) & !1).min(even_w);
        let bottom = ((clamped.bottom + 1) & !1).min(even_h);
        let aligned = Self {
            left,
            top,
            right,
            bottom,
        };
        aligned.is_valid().then_some(aligned)
    }
}

/// Returns `true` when `dirty_area` is strictly below `DXGI_DIRTY_AREA_FULL_COPY_THRESHOLD_PCT`
/// (`60%`) of `frame_w * frame_h`.
#[inline]
pub const fn is_dirty_area_below_full_copy_threshold(
    dirty_area: u64,
    frame_w: u32,
    frame_h: u32,
) -> bool {
    let frame_area = (frame_w as u64).saturating_mul(frame_h as u64);
    if frame_area == 0 || dirty_area == 0 {
        return false;
    }
    dirty_area.saturating_mul(100)
        < frame_area.saturating_mul(DXGI_DIRTY_AREA_FULL_COPY_THRESHOLD_PCT)
}

/// Concrete GPU texture update plan computed from accumulated DXGI dirty & move rects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DxgiCopyPlan {
    /// Copy the entire frame via `CopyResource` (first frame, rotation, topology reset,
    /// `DXGI_ERROR_MORE_DATA`, empty metadata, or dirty area `>= 60%`).
    FullCopy,
    /// Copy only `copy_rects` via `CopySubresourceRegion` and notify downstream converters of
    /// their bounding `dirty_union`.
    PartialCopy {
        copy_rects: Vec<DirtyRect>,
        dirty_union: DirtyRect,
    },
}

/// Accumulates DXGI Desktop Duplication dirty & move destination rectangles across frames
/// (including skipped/pointer-only frames) until synchronized into `last_frame_tex`.
#[derive(Clone, Debug)]
pub struct DxgiDirtyRectAccumulator {
    pending_rects: Vec<DirtyRect>,
    force_full_frame: bool,
}

impl Default for DxgiDirtyRectAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl DxgiDirtyRectAccumulator {
    pub fn new() -> Self {
        Self {
            pending_rects: Vec::with_capacity(16),
            force_full_frame: true,
        }
    }

    /// Forces the next copy plan to emit [`DxgiCopyPlan::FullCopy`] (e.g. on initial frame,
    /// allocation/resize, rotation, `DXGI_ERROR_MORE_DATA`, or topology reset).
    pub fn mark_full_frame(&mut self) {
        self.force_full_frame = true;
        self.pending_rects.clear();
    }

    pub fn is_full_frame_forced(&self) -> bool {
        self.force_full_frame
    }

    pub fn pending_count(&self) -> usize {
        self.pending_rects.len()
    }

    /// Accumulates one frame's DXGI `GetFrameDirtyRects` and `GetFrameMoveRects` destination
    /// rectangles into the pending set. Because DXGI already composites move rects into the
    /// acquired desktop surface, copying every `move.DestinationRect` alongside dirty rects keeps
    /// `last_frame_tex` bit-exact without needing intermediate scratch copies.
    pub fn accumulate(
        &mut self,
        dirty_rects: &[DirtyRect],
        move_dest_rects: &[DirtyRect],
        frame_w: u32,
        frame_h: u32,
    ) {
        if self.force_full_frame || frame_w == 0 || frame_h == 0 {
            self.force_full_frame = true;
            self.pending_rects.clear();
            return;
        }
        if dirty_rects.is_empty() && move_dest_rects.is_empty() {
            // Defensive fallback: some IddCx virtual drivers report 0 metadata bytes even after
            // updating pixels on a fresh present.
            self.mark_full_frame();
            return;
        }

        let mut added_any = false;
        for &raw in dirty_rects.iter().chain(move_dest_rects.iter()) {
            if let Some(clamped) = raw.clamp(frame_w, frame_h) {
                added_any = true;
                if self.pending_rects.len() < DXGI_MAX_ACCUMULATED_DIRTY_RECTS {
                    self.pending_rects.push(clamped);
                } else {
                    // Collapse overflow into a single bounding union so command count stays bounded.
                    let mut u = clamped;
                    for &existing in &self.pending_rects {
                        u = u.union(existing);
                    }
                    self.pending_rects.clear();
                    self.pending_rects.push(u);
                }
            }
        }
        if !added_any {
            self.mark_full_frame();
        }
    }

    /// Consumes accumulated rects and returns the optimal [`DxgiCopyPlan`] for a `frame_w x frame_h`
    /// surface, resetting pending state for subsequent frames.
    pub fn take_copy_plan(&mut self, frame_w: u32, frame_h: u32) -> DxgiCopyPlan {
        if self.force_full_frame || self.pending_rects.is_empty() || frame_w == 0 || frame_h == 0 {
            self.force_full_frame = false;
            self.pending_rects.clear();
            return DxgiCopyPlan::FullCopy;
        }

        let mut union = self.pending_rects[0];
        let mut sum_area: u64 = 0;
        for &r in &self.pending_rects {
            union = union.union(r);
            sum_area = sum_area.saturating_add(r.area());
        }

        // Use min(sum_area, union.area()) as conservative dirty coverage estimate for partial copy,
        // and require the bounding union itself to stay <60% when deciding whether partial copy
        // wins cleanly over a single DMA `CopyResource`.
        let effective_area = sum_area.min(union.area());
        if !is_dirty_area_below_full_copy_threshold(effective_area, frame_w, frame_h) {
            self.force_full_frame = false;
            self.pending_rects.clear();
            return DxgiCopyPlan::FullCopy;
        }

        let copy_rects = std::mem::take(&mut self.pending_rects);
        self.force_full_frame = false;
        DxgiCopyPlan::PartialCopy {
            copy_rects,
            dirty_union: union,
        }
    }
}

/// Zero-readback per-frame desktop motion coverage summary in permille (`0..=1000`),
/// derived directly from DXGI `GetFrameDirtyRects` + `GetFrameMoveRects` metadata for
/// `vela_transport::VisionEngine`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureFrameMotionStats {
    /// Total changed surface area (`dirty + move_dest`, clamped to `frame_w * frame_h`) in permille.
    pub changed_permille: u16,
    /// Uniformly translated surface area (`move_dest`, clamped to `frame_w * frame_h`) in permille.
    pub moved_permille: u16,
}

impl CaptureFrameMotionStats {
    /// Full-frame redraw / unknown motion fallback (`changed = 1000`, `moved = 0`).
    pub const FULL_REDRAW: Self = Self {
        changed_permille: 1000,
        moved_permille: 0,
    };

    /// Completely unchanged frame (`changed = 0`, `moved = 0`).
    pub const STATIC: Self = Self {
        changed_permille: 0,
        moved_permille: 0,
    };

    #[inline]
    const fn area_to_permille(area: u64, frame_area: u64) -> u16 {
        if area == 0 || frame_area == 0 {
            0
        } else {
            let clamped = if area > frame_area { frame_area } else { area };
            let p = clamped.saturating_mul(1000) / frame_area;
            if p == 0 {
                1
            } else if p > 1000 {
                1000
            } else {
                p as u16
            }
        }
    }

    /// Computes zero-readback `(changed_permille, moved_permille)` directly from already-queried
    /// DXGI `dirty_rects` and `move_dest_rects` against `frame_w * frame_h`.
    ///
    /// Falls back defensively to [`Self::FULL_REDRAW`] when dimensions are zero or metadata is
    /// empty/out-of-bounds (matching [`DxgiDirtyRectAccumulator::accumulate`]).
    pub fn from_dxgi_rects(
        dirty_rects: &[DirtyRect],
        move_dest_rects: &[DirtyRect],
        frame_w: u32,
        frame_h: u32,
    ) -> Self {
        let frame_area = (frame_w as u64).saturating_mul(frame_h as u64);
        if frame_area == 0 || (dirty_rects.is_empty() && move_dest_rects.is_empty()) {
            return Self::FULL_REDRAW;
        }
        let mut dirty_area: u64 = 0;
        for &r in dirty_rects {
            if let Some(clamped) = r.clamp(frame_w, frame_h) {
                dirty_area = dirty_area.saturating_add(clamped.area());
            }
        }
        let mut move_area: u64 = 0;
        for &r in move_dest_rects {
            if let Some(clamped) = r.clamp(frame_w, frame_h) {
                move_area = move_area.saturating_add(clamped.area());
            }
        }
        if dirty_area == 0 && move_area == 0 {
            return Self::FULL_REDRAW;
        }
        let total_changed_area = dirty_area.saturating_add(move_area).min(frame_area);
        Self {
            changed_permille: Self::area_to_permille(total_changed_area, frame_area),
            moved_permille: Self::area_to_permille(move_area.min(frame_area), frame_area),
        }
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        CaptureFrameMotionStats, DXGI_MAX_QUERY_META_RECTS, DirtyRect, DxgiCopyPlan,
        DxgiDirtyRectAccumulator, dxgi_acquire_wait_ms, dxgi_should_bootstrap_initial_frame,
        dxgi_should_process_frame, resolve_target_monitor_from_list,
    };
    use crate::capture::gpu_yuv::win32::{
        GpuRotationBlitter, create_d3d11_device, create_d3d11_device_for_adapter,
    };
    use crate::capture::gpu_yuv::{DEFAULT_SDR_WHITE_NITS, resolve_dxgi_capture_rotation};
    use crate::capture::mf_encoder::Hdr10MasteringMetadata;
    use crate::display::{enumerate_monitors, target_hmonitor, target_hmonitor_for_device};
    use anyhow::{Context, Result, anyhow};
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView,
        ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_MORE_DATA,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED,
        DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        DXGI_OUTDUPL_MOVE_RECT, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DESKTOPHORZRES, DESKTOPVERTRES, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR,
        MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo,
        GetSystemMetrics, ICONINFO, SM_CXSCREEN, SM_CYSCREEN,
    };
    use windows::core::Interface;

    /// Resolves an exact Windows display device name (e.g. `r"\\.\DISPLAY2"`) to its live
    /// `HMONITOR`, optionally permitting virtual-display rebind (when Windows renumbers a VDD
    /// across driver resets) or clean physical-primary fallback after bounded start retries.
    pub(crate) fn resolve_target_hmonitor_with_rebind(
        prefer_virtual: bool,
        target_device_name: Option<&str>,
        allow_virtual_rebind: bool,
        allow_physical_fallback: bool,
    ) -> Option<(HMONITOR, Option<String>, bool)> {
        let monitors = enumerate_monitors();
        if let Some((resolved_dev, is_virtual)) = resolve_target_monitor_from_list(
            &monitors,
            prefer_virtual,
            target_device_name,
            allow_virtual_rebind,
            allow_physical_fallback,
        ) {
            if let Some(hmon) = target_hmonitor_for_device(&resolved_dev) {
                return Some((hmon, Some(resolved_dev), is_virtual));
            }
            tracing::debug!(
                "[vela-win-capture] resolved device '{}' has no live HMONITOR yet; awaiting fast retry",
                resolved_dev
            );
            if !allow_physical_fallback {
                return None;
            }
        }

        if let Some(target) = target_device_name.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(exact) = target_hmonitor_for_device(target) {
                return Some((exact, Some(target.to_string()), prefer_virtual));
            }
            if allow_physical_fallback {
                return target_hmonitor(false).map(|hm| (hm, None, false));
            }
            tracing::debug!(
                "[vela-win-capture] target device '{}' not ready yet; awaiting fast retry without leaking physical monitor",
                target
            );
            return None;
        }
        target_hmonitor(prefer_virtual).map(|hm| (hm, None, prefer_virtual))
    }

    /// Resolves an exact Windows display device name (e.g. `r"\\.\DISPLAY2"`) STRICTLY to its
    /// `HMONITOR`. During VDD mode switches, if `target_device_name` is explicitly requested and
    /// temporarily absent, returns `None` so capture retries in `80ms` instead of silently leaking
    /// the physical monitor.
    pub(crate) fn resolve_target_hmonitor(
        prefer_virtual: bool,
        target_device_name: Option<&str>,
    ) -> Option<HMONITOR> {
        resolve_target_hmonitor_with_rebind(prefer_virtual, target_device_name, false, false)
            .map(|(hm, _, _)| hm)
    }

    /// Probes via `IDXGIOutput6::GetDesc1` whether `hmonitor` is actively outputting Windows HDR
    /// (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`) along with its SMPTE ST 2086 mastering
    /// metadata and live CCD SDR white level in nits.
    pub(crate) fn detect_monitor_hdr_info(
        hmonitor: HMONITOR,
    ) -> (bool, Hdr10MasteringMetadata, f32) {
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return (
                false,
                Hdr10MasteringMetadata::default(),
                DEFAULT_SDR_WHITE_NITS,
            );
        };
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
                let dev_len = desc
                    .DeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.DeviceName.len());
                let dev_name = String::from_utf16_lossy(&desc.DeviceName[..dev_len]);
                let sdr_white_nits = crate::display::vdd::query_monitor_sdr_white_nits(&dev_name);
                if let Ok(output6) = output.cast::<IDXGIOutput6>()
                    && let Ok(desc1) = unsafe { output6.GetDesc1() }
                {
                    let is_hdr = desc1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    let meta = Hdr10MasteringMetadata::from_dxgi_desc1_fields(
                        desc1.RedPrimary,
                        desc1.GreenPrimary,
                        desc1.BluePrimary,
                        desc1.WhitePoint,
                        desc1.MinLuminance,
                        desc1.MaxLuminance,
                        desc1.MaxFullFrameLuminance,
                    );
                    return (is_hdr, meta, sdr_white_nits);
                }
                return (false, Hdr10MasteringMetadata::default(), sdr_white_nits);
            }
        }
        (
            false,
            Hdr10MasteringMetadata::default(),
            DEFAULT_SDR_WHITE_NITS,
        )
    }

    /// Probes via `IDXGIOutput6::GetDesc1` whether `hmonitor` is actively outputting Windows HDR
    /// (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
    pub(crate) fn detect_monitor_hdr_mode(hmonitor: HMONITOR) -> bool {
        detect_monitor_hdr_info(hmonitor).0
    }

    /// Queries DXGI Desktop Duplication dirty & move rectangles into reusable scratch vectors.
    /// Retries once on `DXGI_ERROR_MORE_DATA` up to [`DXGI_MAX_QUERY_META_RECTS`]; returns `None`
    /// on overflow or any driver error so callers fall back cleanly to a full `CopyResource`.
    fn query_dxgi_frame_rects(
        duplication: &IDXGIOutputDuplication,
        total_meta_bytes: u32,
        move_buf: &mut Vec<DXGI_OUTDUPL_MOVE_RECT>,
        dirty_buf: &mut Vec<RECT>,
        out_dirty: &mut Vec<DirtyRect>,
        out_move_dest: &mut Vec<DirtyRect>,
    ) -> Option<()> {
        out_dirty.clear();
        out_move_dest.clear();
        if total_meta_bytes == 0 {
            return None;
        }
        let move_elem = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        let dirty_elem = std::mem::size_of::<RECT>();

        let initial_moves =
            ((total_meta_bytes as usize) / move_elem).clamp(8, DXGI_MAX_QUERY_META_RECTS);
        if move_buf.len() < initial_moves {
            move_buf.resize(initial_moves, DXGI_OUTDUPL_MOVE_RECT::default());
        }
        let mut move_bytes_req: u32 = 0;
        let mut move_res = unsafe {
            duplication.GetFrameMoveRects(
                (move_buf.len() * move_elem) as u32,
                move_buf.as_mut_ptr(),
                &mut move_bytes_req,
            )
        };
        if let Err(ref e) = move_res
            && e.code() == DXGI_ERROR_MORE_DATA
        {
            let needed = (move_bytes_req as usize).div_ceil(move_elem);
            if needed == 0 || needed > DXGI_MAX_QUERY_META_RECTS {
                return None;
            }
            move_buf.resize(needed, DXGI_OUTDUPL_MOVE_RECT::default());
            move_res = unsafe {
                duplication.GetFrameMoveRects(
                    (move_buf.len() * move_elem) as u32,
                    move_buf.as_mut_ptr(),
                    &mut move_bytes_req,
                )
            };
        }
        if move_res.is_err() {
            return None;
        }
        let move_count = ((move_bytes_req as usize) / move_elem).min(move_buf.len());
        for mv in &move_buf[..move_count] {
            let r = mv.DestinationRect;
            out_move_dest.push(DirtyRect::new(r.left, r.top, r.right, r.bottom));
        }

        let initial_dirty =
            ((total_meta_bytes as usize) / dirty_elem).clamp(16, DXGI_MAX_QUERY_META_RECTS);
        if dirty_buf.len() < initial_dirty {
            dirty_buf.resize(initial_dirty, RECT::default());
        }
        let mut dirty_bytes_req: u32 = 0;
        let mut dirty_res = unsafe {
            duplication.GetFrameDirtyRects(
                (dirty_buf.len() * dirty_elem) as u32,
                dirty_buf.as_mut_ptr(),
                &mut dirty_bytes_req,
            )
        };
        if let Err(ref e) = dirty_res
            && e.code() == DXGI_ERROR_MORE_DATA
        {
            let needed = (dirty_bytes_req as usize).div_ceil(dirty_elem);
            if needed == 0 || needed > DXGI_MAX_QUERY_META_RECTS {
                return None;
            }
            dirty_buf.resize(needed, RECT::default());
            dirty_res = unsafe {
                duplication.GetFrameDirtyRects(
                    (dirty_buf.len() * dirty_elem) as u32,
                    dirty_buf.as_mut_ptr(),
                    &mut dirty_bytes_req,
                )
            };
        }
        if dirty_res.is_err() {
            return None;
        }
        let dirty_count = ((dirty_bytes_req as usize) / dirty_elem).min(dirty_buf.len());
        for r in &dirty_buf[..dirty_count] {
            out_dirty.push(DirtyRect::new(r.left, r.top, r.right, r.bottom));
        }
        Some(())
    }

    /// Result of polling a [`CaptureSource`] for a new desktop texture.
    pub(crate) enum AcquireTextureOutcome {
        /// A new desktop texture was acquired and is ready for GPU conversion & encoding.
        /// `dirty_union == None` indicates a full-frame update; `Some(rect)` indicates only
        /// pixels inside `rect` changed since the previous frame.
        Frame {
            texture: ID3D11Texture2D,
            dirty_union: Option<DirtyRect>,
            motion: CaptureFrameMotionStats,
        },
        /// Non-blocking poll found no new desktop frame (WGC, GDI, or DXGI `wait_ms == 0`).
        NoFrame,
        /// DXGI Desktop Duplication blocked on the kernel present event (`wait_ms > 0`) and timed
        /// out without a new desktop image; callers MUST NOT add a redundant blind sleep.
        TimedOutAfterWait,
    }

    #[allow(clippy::large_enum_variant)]
    pub(crate) enum CaptureSource {
        Wgc {
            frame_pool: Direct3D11CaptureFramePool,
            session: GraphicsCaptureSession,
            last_capture_frame: Option<Direct3D11CaptureFrame>,
            expected_size: SizeInt32,
            needs_reopen: bool,
        },
        DxgiDupl {
            duplication: IDXGIOutputDuplication,
            last_frame_tex: Option<ID3D11Texture2D>,
            last_frame_rtv: Option<ID3D11RenderTargetView>,
            rotator: Option<GpuRotationBlitter>,
            dupl_rotation_raw: i32,
            output_rotation_raw: i32,
            mon_left: i32,
            mon_top: i32,
            mon_w: u32,
            mon_h: u32,
            hide_cursor: bool,
            initial_timeout_count: u32,
            bootstrap_bgra_buf: Vec<u8>,
            move_rects_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
            dirty_rects_buf: Vec<RECT>,
            dirty_scratch: Vec<DirtyRect>,
            move_scratch: Vec<DirtyRect>,
            dirty_accum: DxgiDirtyRectAccumulator,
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

    impl CaptureSource {
        pub(crate) fn set_hide_cursor(&mut self, hide: bool) {
            match self {
                Self::Wgc { session, .. } => {
                    let _ = session.SetIsCursorCaptureEnabled(!hide);
                }
                Self::DxgiDupl { hide_cursor, .. } => {
                    *hide_cursor = hide;
                }
                Self::Gdi { .. } => {}
            }
        }

        pub(crate) fn close_wgc(&mut self) {
            if let Self::Wgc {
                frame_pool,
                session,
                last_capture_frame,
                ..
            } = self
            {
                *last_capture_frame = None;
                let _ = session.Close();
                let _ = frame_pool.Close();
            }
        }

        pub(crate) fn acquire_latest_texture(
            &mut self,
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            has_pending_encoder_output: bool,
        ) -> Result<AcquireTextureOutcome> {
            match self {
                Self::Wgc {
                    frame_pool,
                    last_capture_frame,
                    expected_size,
                    needs_reopen,
                    ..
                } => {
                    if *needs_reopen {
                        anyhow::bail!(
                            "WGC capture ContentSize changed from {}x{}; reopening capture pipeline",
                            expected_size.Width,
                            expected_size.Height
                        );
                    }
                    let mut latest_frame = None;
                    while let Ok(frame) = frame_pool.TryGetNextFrame() {
                        latest_frame = Some(frame);
                    }
                    if let Some(frame) = latest_frame {
                        let content_size = frame.ContentSize()?;
                        if content_size.Width != expected_size.Width
                            || content_size.Height != expected_size.Height
                        {
                            *needs_reopen = true;
                            anyhow::bail!(
                                "WGC capture ContentSize changed from {}x{} to {}x{}; reopening capture pipeline",
                                expected_size.Width,
                                expected_size.Height,
                                content_size.Width,
                                content_size.Height
                            );
                        }
                        let surface = frame.Surface()?;
                        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }?;
                        *last_capture_frame = Some(frame);
                        Ok(AcquireTextureOutcome::Frame {
                            texture: src_tex,
                            dirty_union: None,
                            motion: CaptureFrameMotionStats::FULL_REDRAW,
                        })
                    } else {
                        Ok(AcquireTextureOutcome::NoFrame)
                    }
                }
                Self::DxgiDupl {
                    duplication,
                    last_frame_tex,
                    last_frame_rtv,
                    rotator,
                    dupl_rotation_raw,
                    output_rotation_raw,
                    mon_left,
                    mon_top,
                    mon_w,
                    mon_h,
                    hide_cursor,
                    initial_timeout_count,
                    bootstrap_bgra_buf,
                    move_rects_buf,
                    dirty_rects_buf,
                    dirty_scratch,
                    move_scratch,
                    dirty_accum,
                } => {
                    let total_wait_ms =
                        dxgi_acquire_wait_ms(last_frame_tex.is_some(), has_pending_encoder_output);
                    let wait_deadline = (total_wait_ms > 0).then(|| {
                        std::time::Instant::now()
                            + std::time::Duration::from_millis(u64::from(total_wait_ms))
                    });
                    // Bound pointer-only retries within one kernel wait budget so 1000Hz mouse
                    // motion on an idle desktop never spins unboundedly or induces a blind 8ms sleep.
                    const MAX_POINTER_ONLY_SKIPS: usize = 8;
                    for attempt in 0..=MAX_POINTER_ONLY_SKIPS {
                        let wait_ms = if let Some(deadline) = wait_deadline {
                            if attempt == 0 {
                                total_wait_ms
                            } else {
                                let now = std::time::Instant::now();
                                if now >= deadline {
                                    return Ok(AcquireTextureOutcome::TimedOutAfterWait);
                                }
                                deadline
                                    .saturating_duration_since(now)
                                    .as_millis()
                                    .clamp(1, u128::from(total_wait_ms))
                                    as u32
                            }
                        } else {
                            0
                        };
                        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                        let mut res_opt: Option<IDXGIResource> = None;
                        let acquire = unsafe {
                            duplication.AcquireNextFrame(wait_ms, &mut info, &mut res_opt)
                        };
                        match acquire {
                            Ok(()) => {
                                let should_copy = dxgi_should_process_frame(
                                    info.AccumulatedFrames,
                                    info.LastPresentTime,
                                    last_frame_tex.is_some(),
                                    *hide_cursor,
                                );
                                let res_tex: Result<
                                    Option<(
                                        ID3D11Texture2D,
                                        Option<DirtyRect>,
                                        CaptureFrameMotionStats,
                                    )>,
                                > = if !should_copy {
                                    // Accumulate any dirty/move metadata from skipped frames
                                    // so the next copied frame never loses intermediate updates.
                                    if info.TotalMetadataBufferSize > 0 && last_frame_tex.is_some()
                                    {
                                        if query_dxgi_frame_rects(
                                            duplication,
                                            info.TotalMetadataBufferSize,
                                            move_rects_buf,
                                            dirty_rects_buf,
                                            dirty_scratch,
                                            move_scratch,
                                        )
                                        .is_some()
                                        {
                                            dirty_accum.accumulate(
                                                dirty_scratch,
                                                move_scratch,
                                                *mon_w,
                                                *mon_h,
                                            );
                                        } else {
                                            dirty_accum.mark_full_frame();
                                        }
                                    }
                                    Ok(None)
                                } else {
                                    (|| {
                                        if let Some(res_obj) = res_opt {
                                            let src_tex: ID3D11Texture2D = res_obj.cast()?;
                                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                                            unsafe { src_tex.GetDesc(&mut desc) };
                                            let rot = resolve_dxgi_capture_rotation(
                                                *dupl_rotation_raw,
                                                *output_rotation_raw,
                                                desc.Width,
                                                desc.Height,
                                                *mon_w,
                                                *mon_h,
                                            );
                                            let (dst_w, dst_h) =
                                                rot.output_dimensions(desc.Width, desc.Height);
                                            let need_alloc = match last_frame_tex.as_ref() {
                                                None => true,
                                                Some(t) => {
                                                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                                                    unsafe { t.GetDesc(&mut cur) };
                                                    cur.Width != dst_w
                                                        || cur.Height != dst_h
                                                        || cur.Format != desc.Format
                                                }
                                            };
                                            if need_alloc {
                                                let mut cdesc = desc;
                                                cdesc.Width = dst_w;
                                                cdesc.Height = dst_h;
                                                cdesc.Usage = D3D11_USAGE_DEFAULT;
                                                cdesc.BindFlags = (D3D11_BIND_SHADER_RESOURCE.0
                                                    | D3D11_BIND_RENDER_TARGET.0)
                                                    as u32;
                                                cdesc.CPUAccessFlags = 0;
                                                cdesc.MiscFlags = 0;
                                                let mut copy_tex: Option<ID3D11Texture2D> = None;
                                                unsafe {
                                                    device.CreateTexture2D(
                                                        &cdesc,
                                                        None,
                                                        Some(&mut copy_tex),
                                                    )
                                                }?;
                                                *last_frame_tex = copy_tex;
                                                *last_frame_rtv = None;
                                                dirty_accum.mark_full_frame();
                                            }
                                            if let Some(dst_tex) = last_frame_tex.as_ref() {
                                                if rot.is_identity() {
                                                    let motion = if !need_alloc
                                                        && info.TotalMetadataBufferSize > 0
                                                        && query_dxgi_frame_rects(
                                                            duplication,
                                                            info.TotalMetadataBufferSize,
                                                            move_rects_buf,
                                                            dirty_rects_buf,
                                                            dirty_scratch,
                                                            move_scratch,
                                                        )
                                                        .is_some()
                                                    {
                                                        let was_forced =
                                                            dirty_accum.is_full_frame_forced();
                                                        dirty_accum.accumulate(
                                                            dirty_scratch,
                                                            move_scratch,
                                                            dst_w,
                                                            dst_h,
                                                        );
                                                        if was_forced {
                                                            CaptureFrameMotionStats::FULL_REDRAW
                                                        } else {
                                                            CaptureFrameMotionStats::from_dxgi_rects(
                                                                dirty_scratch,
                                                                move_scratch,
                                                                dst_w,
                                                                dst_h,
                                                            )
                                                        }
                                                    } else {
                                                        dirty_accum.mark_full_frame();
                                                        CaptureFrameMotionStats::FULL_REDRAW
                                                    };
                                                    match dirty_accum.take_copy_plan(dst_w, dst_h) {
                                                        DxgiCopyPlan::FullCopy => {
                                                            unsafe {
                                                                context.CopyResource(
                                                                    dst_tex, &src_tex,
                                                                );
                                                            }
                                                            return Ok(Some((
                                                                dst_tex.clone(),
                                                                None,
                                                                motion,
                                                            )));
                                                        }
                                                        DxgiCopyPlan::PartialCopy {
                                                            copy_rects,
                                                            dirty_union,
                                                        } => {
                                                            for r in copy_rects {
                                                                let src_box = D3D11_BOX {
                                                                    left: r.left as u32,
                                                                    top: r.top as u32,
                                                                    front: 0,
                                                                    right: r.right as u32,
                                                                    bottom: r.bottom as u32,
                                                                    back: 1,
                                                                };
                                                                unsafe {
                                                                    context.CopySubresourceRegion(
                                                                        dst_tex,
                                                                        0,
                                                                        r.left as u32,
                                                                        r.top as u32,
                                                                        0,
                                                                        &src_tex,
                                                                        0,
                                                                        Some(&src_box),
                                                                    );
                                                                }
                                                            }
                                                            return Ok(Some((
                                                                dst_tex.clone(),
                                                                Some(dirty_union),
                                                                motion,
                                                            )));
                                                        }
                                                    }
                                                } else {
                                                    dirty_accum.mark_full_frame();
                                                    let _ =
                                                        dirty_accum.take_copy_plan(dst_w, dst_h);
                                                    if last_frame_rtv.is_none() {
                                                        let mut rtv_opt = None;
                                                        unsafe {
                                                            device.CreateRenderTargetView(
                                                                dst_tex,
                                                                None,
                                                                Some(&mut rtv_opt),
                                                            )
                                                        }?;
                                                        *last_frame_rtv = rtv_opt;
                                                    }
                                                    if rotator.is_none() {
                                                        *rotator =
                                                            Some(GpuRotationBlitter::create(
                                                                device, context,
                                                            )?);
                                                    }
                                                    let rtv = last_frame_rtv.as_ref().ok_or_else(
                                                        || anyhow!("DXGI rotation RTV missing"),
                                                    )?;
                                                    let blitter =
                                                        rotator.as_mut().ok_or_else(|| {
                                                            anyhow!("DXGI rotation blitter missing")
                                                        })?;
                                                    blitter.rotate_into(
                                                        &src_tex, rtv, dst_w, dst_h, rot,
                                                    )?;
                                                    return Ok(Some((
                                                        dst_tex.clone(),
                                                        None,
                                                        CaptureFrameMotionStats::FULL_REDRAW,
                                                    )));
                                                }
                                            }
                                        }
                                        Ok(None)
                                    })()
                                };
                                let _ = unsafe { duplication.ReleaseFrame() };
                                match res_tex? {
                                    Some((tex, dirty_union, motion)) => {
                                        *initial_timeout_count = 0;
                                        return Ok(AcquireTextureOutcome::Frame {
                                            texture: tex,
                                            dirty_union,
                                            motion,
                                        });
                                    }
                                    None if wait_deadline.is_some()
                                        && attempt < MAX_POINTER_ONLY_SKIPS =>
                                    {
                                        continue;
                                    }
                                    None => {
                                        let timed_out = wait_deadline
                                            .is_some_and(|d| std::time::Instant::now() >= d);
                                        return Ok(if timed_out {
                                            AcquireTextureOutcome::TimedOutAfterWait
                                        } else {
                                            AcquireTextureOutcome::NoFrame
                                        });
                                    }
                                }
                            }
                            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                                if last_frame_tex.is_none() {
                                    *initial_timeout_count =
                                        initial_timeout_count.saturating_add(1);
                                    if dxgi_should_bootstrap_initial_frame(
                                        false,
                                        *initial_timeout_count,
                                    ) && capture_monitor_gdi_bgra(
                                        *mon_left,
                                        *mon_top,
                                        *mon_w,
                                        *mon_h,
                                        bootstrap_bgra_buf,
                                    )
                                    .is_ok()
                                    {
                                        let tex_desc = D3D11_TEXTURE2D_DESC {
                                            Width: *mon_w,
                                            Height: *mon_h,
                                            MipLevels: 1,
                                            ArraySize: 1,
                                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                            SampleDesc: DXGI_SAMPLE_DESC {
                                                Count: 1,
                                                Quality: 0,
                                            },
                                            Usage: D3D11_USAGE_DEFAULT,
                                            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0
                                                | D3D11_BIND_RENDER_TARGET.0)
                                                as u32,
                                            CPUAccessFlags: 0,
                                            MiscFlags: 0,
                                        };
                                        let mut seed_tex: Option<ID3D11Texture2D> = None;
                                        if unsafe {
                                            device.CreateTexture2D(
                                                &tex_desc,
                                                None,
                                                Some(&mut seed_tex),
                                            )
                                        }
                                        .is_ok()
                                            && let Some(dst_tex) = seed_tex
                                        {
                                            let row_pitch = (*mon_w) * 4;
                                            unsafe {
                                                context.UpdateSubresource(
                                                    &dst_tex,
                                                    0,
                                                    None,
                                                    bootstrap_bgra_buf.as_ptr().cast(),
                                                    row_pitch,
                                                    0,
                                                );
                                            }
                                            *last_frame_tex = Some(dst_tex.clone());
                                            *last_frame_rtv = None;
                                            dirty_accum.mark_full_frame();
                                            let _ = dirty_accum.take_copy_plan(*mon_w, *mon_h);
                                            *initial_timeout_count = 0;
                                            bootstrap_bgra_buf.clear();
                                            bootstrap_bgra_buf.shrink_to_fit();
                                            tracing::info!(
                                                "[vela-win-capture] seeded initial static DXGI frame ({}x{}) via one-shot GDI snapshot",
                                                *mon_w,
                                                *mon_h
                                            );
                                            return Ok(AcquireTextureOutcome::Frame {
                                                texture: dst_tex,
                                                dirty_union: None,
                                                motion: CaptureFrameMotionStats::FULL_REDRAW,
                                            });
                                        }
                                    }
                                }
                                return Ok(if total_wait_ms > 0 {
                                    AcquireTextureOutcome::TimedOutAfterWait
                                } else {
                                    AcquireTextureOutcome::NoFrame
                                });
                            }
                            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_ACCESS_LOST: DXGI Desktop Duplication access lost (desktop switched or mode changed)"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_DEVICE_REMOVED => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_DEVICE_REMOVED: GPU/IddCx adapter removed during display transition"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_DEVICE_RESET => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_DEVICE_RESET: GPU/IddCx adapter reset during display transition"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_NOT_FOUND: DXGI output disappeared during display switch"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_NOT_CURRENTLY_AVAILABLE: DXGI output transiently unavailable during display switch"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_INVALID_CALL => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_INVALID_CALL: DXGI duplication invalidated by display topology change"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_SESSION_DISCONNECTED => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_SESSION_DISCONNECTED: Windows desktop session switched"
                                ));
                            }
                            Err(e) if e.code() == DXGI_ERROR_UNSUPPORTED => {
                                return Err(anyhow!(
                                    "DXGI_ERROR_UNSUPPORTED: DXGI output unsupported during mode/topology transition"
                                ));
                            }
                            Err(e) if e.code() == E_ACCESSDENIED => {
                                return Err(anyhow!(
                                    "E_ACCESSDENIED: DXGI desktop access transiently denied during display/desktop switch"
                                ));
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Ok(AcquireTextureOutcome::NoFrame)
                }
                Self::Gdi {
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
                            context.UpdateSubresource(
                                &upload_clone,
                                0,
                                None,
                                bgra_buf.as_ptr().cast(),
                                row_pitch,
                                0,
                            );
                        }
                        Ok(AcquireTextureOutcome::Frame {
                            texture: upload_clone,
                            dirty_union: None,
                            motion: CaptureFrameMotionStats::FULL_REDRAW,
                        })
                    } else {
                        Ok(AcquireTextureOutcome::NoFrame)
                    }
                }
            }
        }
    }

    pub(crate) struct OpenedCaptureSource {
        pub(crate) device: ID3D11Device,
        pub(crate) context: ID3D11DeviceContext,
        pub(crate) source: CaptureSource,
        pub(crate) mon_w: u16,
        pub(crate) mon_h: u16,
        pub(crate) is_fp16: bool,
        pub(crate) desktop_is_hdr: bool,
        pub(crate) hdr_metadata: Hdr10MasteringMetadata,
        pub(crate) sdr_white_nits: f32,
    }

    fn open_wgc_source(
        hmonitor: HMONITOR,
        hide_cursor: bool,
        want_fp16: bool,
        desktop_is_hdr: bool,
        hdr_metadata: Hdr10MasteringMetadata,
        sdr_white_nits: f32,
    ) -> Result<OpenedCaptureSource> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            anyhow::bail!("Windows.Graphics.Capture is not supported on this host");
        }
        let (device, context, _hw_d3d) = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice = device.cast()?;
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(hmonitor) }.context("WGC CreateForMonitor failed")?;
        let item_size: SizeInt32 = item.Size()?;
        let mon_w = ((item_size.Width.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
        let mon_h = ((item_size.Height.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;

        let (frame_pool, is_fp16) = if want_fp16 || desktop_is_hdr {
            match Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::R16G16B16A16Float,
                4,
                item_size,
            ) {
                Ok(pool) => (pool, true),
                Err(err) => {
                    tracing::warn!(
                        "[vela-win-capture] WGC R16G16B16A16Float pool unavailable ({err:#}); falling back to B8G8R8A8UIntNormalized"
                    );
                    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                        &winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        4,
                        item_size,
                    )?;
                    (pool, false)
                }
            }
        } else {
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                4,
                item_size,
            )?;
            (pool, false)
        };

        let session = frame_pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(!hide_cursor);
        session.StartCapture()?;
        Ok(OpenedCaptureSource {
            device,
            context,
            source: CaptureSource::Wgc {
                frame_pool,
                session,
                last_capture_frame: None,
                expected_size: item_size,
                needs_reopen: false,
            },
            mon_w,
            mon_h,
            is_fp16,
            desktop_is_hdr,
            hdr_metadata,
            sdr_white_nits,
        })
    }

    /// Opens a zero-copy DXGI Desktop Duplication session bound to the exact GPU adapter & output
    /// owning `hmonitor`. Uses `IDXGIOutput5::DuplicateOutput1` with `[R16G16B16A16_FLOAT, BGRA8]`
    /// when HDR/10-bit capture is requested or the desktop is in HDR, falling back cleanly to
    /// `IDXGIOutput1::DuplicateOutput` (`BGRA8`).
    fn open_dxgi_duplication_for_monitor(
        hmonitor: HMONITOR,
        hide_cursor: bool,
        want_fp16: bool,
    ) -> Result<OpenedCaptureSource> {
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
                let dev_len = desc
                    .DeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.DeviceName.len());
                let dev_name = String::from_utf16_lossy(&desc.DeviceName[..dev_len]);
                let sdr_white_nits = crate::display::vdd::query_monitor_sdr_white_nits(&dev_name);
                let (desktop_is_hdr, hdr_metadata) = output
                    .cast::<IDXGIOutput6>()
                    .ok()
                    .and_then(|o6| unsafe { o6.GetDesc1() }.ok())
                    .map(|d1| {
                        (
                            d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                            Hdr10MasteringMetadata::from_dxgi_desc1_fields(
                                d1.RedPrimary,
                                d1.GreenPrimary,
                                d1.BluePrimary,
                                d1.WhitePoint,
                                d1.MinLuminance,
                                d1.MaxLuminance,
                                d1.MaxFullFrameLuminance,
                            ),
                        )
                    })
                    .unwrap_or((false, Hdr10MasteringMetadata::default()));
                let adapter: IDXGIAdapter = adapter1.cast()?;
                let (device, context, _) = create_d3d11_device_for_adapter(Some(&adapter))?;

                let (duplication, is_fp16) = if want_fp16 || desktop_is_hdr {
                    let hdr_formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
                    match output.cast::<IDXGIOutput5>().ok().and_then(|o5| {
                        unsafe { o5.DuplicateOutput1(&device, 0, &hdr_formats) }.ok()
                    }) {
                        Some(dupl) => {
                            let actual_fp16 = unsafe { dupl.GetDesc().ModeDesc.Format }
                                == DXGI_FORMAT_R16G16B16A16_FLOAT;
                            (dupl, actual_fp16)
                        }
                        None => {
                            let output1: IDXGIOutput1 = output.cast()?;
                            let dupl = unsafe { output1.DuplicateOutput(&device) }
                                .context("IDXGIOutput1::DuplicateOutput failed")?;
                            (dupl, false)
                        }
                    }
                } else {
                    let output1: IDXGIOutput1 = output.cast()?;
                    let dupl = unsafe { output1.DuplicateOutput(&device) }
                        .context("IDXGIOutput1::DuplicateOutput failed")?;
                    (dupl, false)
                };

                let dupl_desc = unsafe { duplication.GetDesc() };
                let dupl_rotation_raw = dupl_desc.Rotation.0;
                let output_rotation_raw = desc.Rotation.0;
                let rect = desc.DesktopCoordinates;
                let mon_w =
                    (((rect.right - rect.left).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                let mon_h =
                    (((rect.bottom - rect.top).max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
                let effective_rot = resolve_dxgi_capture_rotation(
                    dupl_rotation_raw,
                    output_rotation_raw,
                    dupl_desc.ModeDesc.Width,
                    dupl_desc.ModeDesc.Height,
                    u32::from(mon_w),
                    u32::from(mon_h),
                );
                if !effective_rot.is_identity() {
                    tracing::info!(
                        "[vela-win-capture] DXGI output rotated {}deg CW (scanout={}x{}, desktop={}x{}, dupl_rot={}, out_rot={}); enabling lossless GPU rotation pass",
                        effective_rot.degrees_cw(),
                        dupl_desc.ModeDesc.Width,
                        dupl_desc.ModeDesc.Height,
                        mon_w,
                        mon_h,
                        dupl_rotation_raw,
                        output_rotation_raw
                    );
                }
                return Ok(OpenedCaptureSource {
                    device,
                    context,
                    source: CaptureSource::DxgiDupl {
                        duplication,
                        last_frame_tex: None,
                        last_frame_rtv: None,
                        rotator: None,
                        dupl_rotation_raw,
                        output_rotation_raw,
                        mon_left: rect.left,
                        mon_top: rect.top,
                        mon_w: u32::from(mon_w),
                        mon_h: u32::from(mon_h),
                        hide_cursor,
                        initial_timeout_count: 0,
                        bootstrap_bgra_buf: Vec::new(),
                        move_rects_buf: Vec::with_capacity(16),
                        dirty_rects_buf: Vec::with_capacity(32),
                        dirty_scratch: Vec::with_capacity(32),
                        move_scratch: Vec::with_capacity(16),
                        dirty_accum: DxgiDirtyRectAccumulator::new(),
                    },
                    mon_w,
                    mon_h,
                    is_fp16,
                    desktop_is_hdr,
                    hdr_metadata,
                    sdr_white_nits,
                });
            }
        }
        anyhow::bail!("no DXGI output matched target HMONITOR for Desktop Duplication")
    }

    fn open_gdi_source(hmonitor: HMONITOR) -> Result<OpenedCaptureSource> {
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
        let upload_tex = upload_tex.ok_or_else(|| anyhow!("failed to create GDI BGRA texture"))?;
        Ok(OpenedCaptureSource {
            device,
            context,
            source: CaptureSource::Gdi {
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
            is_fp16: false,
            desktop_is_hdr: false,
            hdr_metadata: Hdr10MasteringMetadata::default(),
            sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
        })
    }

    /// Selects and opens the optimal desktop capture source (`DxgiDupl` -> `Wgc` -> `Gdi` under
    /// `LocalSystem`; `Wgc` -> `DxgiDupl` under interactive user sessions).
    pub(crate) fn open_capture_source(
        hmonitor: HMONITOR,
        is_system: bool,
        hide_cursor: bool,
        want_fp16: bool,
    ) -> Result<OpenedCaptureSource> {
        let (desktop_is_hdr, hdr_metadata, sdr_white_nits) = detect_monitor_hdr_info(hmonitor);
        if is_system {
            match open_dxgi_duplication_for_monitor(hmonitor, hide_cursor, want_fp16) {
                Ok(opened) => {
                    tracing::info!(
                        "[vela-win-capture] using zero-copy DXGI Desktop Duplication ({}x{}, system=true, hdr={}, fp16={}, hide_cursor={})",
                        opened.mon_w,
                        opened.mon_h,
                        opened.desktop_is_hdr,
                        opened.is_fp16,
                        hide_cursor
                    );
                    Ok(opened)
                }
                Err(dupl_err) => {
                    tracing::warn!(
                        "[vela-win-capture] DXGI Desktop Duplication unavailable under SYSTEM ({dupl_err:#}); trying WGC / GDI->NVENC fallback"
                    );
                    open_wgc_source(
                        hmonitor,
                        hide_cursor,
                        want_fp16,
                        desktop_is_hdr,
                        hdr_metadata,
                        sdr_white_nits,
                    )
                    .or_else(|wgc_err| {
                        tracing::warn!(
                            "[vela-win-capture] WGC also unavailable under SYSTEM ({wgc_err:#}); engaging GDI->NVENC fallback"
                        );
                        open_gdi_source(hmonitor)
                    })
                }
            }
        } else {
            match open_dxgi_duplication_for_monitor(hmonitor, hide_cursor, want_fp16) {
                Ok(opened) => {
                    tracing::info!(
                        "[vela-win-capture] using zero-copy DXGI Desktop Duplication ({}x{}, system=false, hdr={}, fp16={}, hide_cursor={})",
                        opened.mon_w,
                        opened.mon_h,
                        opened.desktop_is_hdr,
                        opened.is_fp16,
                        hide_cursor
                    );
                    Ok(opened)
                }
                Err(dxgi_err) => {
                    tracing::warn!(
                        "[vela-win-capture] DXGI Desktop Duplication unavailable ({dxgi_err:#}); trying Windows.Graphics.Capture"
                    );
                    open_wgc_source(
                        hmonitor,
                        hide_cursor,
                        want_fp16,
                        desktop_is_hdr,
                        hdr_metadata,
                        sdr_white_nits,
                    )
                    .map_err(|wgc_err| {
                        anyhow!(
                            "DXGI Desktop Duplication failed ({dxgi_err:#}); WGC start failed ({wgc_err:#})"
                        )
                    })
                }
            }
        }
    }

    /// Captures the thread's active desktop (including `WinSta0\Winlogon` when switched by the
    /// SYSTEM service) via GDI `BitBlt(SRCCOPY | CAPTUREBLT)` + top-down 32bpp `GetDIBits`.
    /// When `draw_cursor` is `true`, composites the active visible cursor onto `mem_dc` via
    /// `GetCursorInfo` + `DrawIconEx` before deselecting `hbm`.
    pub(crate) fn capture_gdi_desktop_bgra_win32(draw_cursor: bool) -> Result<(u16, u16, Vec<u8>)> {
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
        let mut sel_guard = Some(SelectGuard {
            dc: mem_dc,
            old: old_obj,
        });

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

        if draw_cursor {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetCursorInfo(&mut ci) }.is_ok()
                && (ci.flags.0 & CURSOR_SHOWING.0) != 0
                && !ci.hCursor.is_invalid()
            {
                let mut draw_x = ci.ptScreenPos.x;
                let mut draw_y = ci.ptScreenPos.y;
                let mut icon_info = ICONINFO::default();
                if unsafe { GetIconInfo(ci.hCursor.into(), &mut icon_info) }.is_ok() {
                    draw_x = draw_x.saturating_sub(icon_info.xHotspot as i32);
                    draw_y = draw_y.saturating_sub(icon_info.yHotspot as i32);
                    if !icon_info.hbmColor.is_invalid() {
                        unsafe {
                            let _ = DeleteObject(HGDIOBJ(icon_info.hbmColor.0));
                        }
                    }
                    if !icon_info.hbmMask.is_invalid() {
                        unsafe {
                            let _ = DeleteObject(HGDIOBJ(icon_info.hbmMask.0));
                        }
                    }
                }
                unsafe {
                    let _ = DrawIconEx(
                        mem_dc,
                        draw_x,
                        draw_y,
                        ci.hCursor.into(),
                        0,
                        0,
                        0,
                        None,
                        DI_NORMAL,
                    );
                }
            }
        }

        // Per MSDN contract, `hbm` MUST NOT be selected into a DC when `GetDIBits` is called.
        drop(sel_guard.take());

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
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

        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok((width_u16, height_u16, bgra))
    }

    pub(crate) fn capture_monitor_gdi_bgra(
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
        // Per MSDN contract, deselect `bmp` from `mem_dc` BEFORE calling `GetDIBits`.
        unsafe {
            let _ = SelectObject(mem_dc, prev_obj);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dxgi_dirty_rect_accumulator_handles_partial_move_threshold_and_skipped_frames() {
        let mut accum = DxgiDirtyRectAccumulator::new();
        assert!(accum.is_full_frame_forced());

        // First frame always forces a full copy to seed `last_frame_tex`.
        accum.accumulate(&[DirtyRect::new(0, 0, 100, 100)], &[], 1920, 1080);
        assert_eq!(accum.take_copy_plan(1920, 1080), DxgiCopyPlan::FullCopy);
        assert!(!accum.is_full_frame_forced());

        // Frame 2: small dirty rect + move destination rect (< 60% of 1920x1080) -> PartialCopy.
        accum.accumulate(
            &[DirtyRect::new(10, 20, 210, 120)],
            &[DirtyRect::new(300, 400, 600, 650)],
            1920,
            1080,
        );
        match accum.take_copy_plan(1920, 1080) {
            DxgiCopyPlan::PartialCopy {
                copy_rects,
                dirty_union,
            } => {
                assert_eq!(copy_rects.len(), 2);
                assert_eq!(dirty_union, DirtyRect::new(10, 20, 600, 650));
            }
            other => panic!("expected PartialCopy, got {other:?}"),
        }

        // Frame 3 (skipped) + Frame 4 (copied): dirty rects accumulate cleanly across skipped frames.
        accum.accumulate(&[DirtyRect::new(50, 50, 150, 150)], &[], 1920, 1080);
        accum.accumulate(&[DirtyRect::new(200, 100, 300, 220)], &[], 1920, 1080);
        assert_eq!(accum.pending_count(), 2);
        match accum.take_copy_plan(1920, 1080) {
            DxgiCopyPlan::PartialCopy {
                copy_rects,
                dirty_union,
            } => {
                assert_eq!(copy_rects.len(), 2);
                assert_eq!(dirty_union, DirtyRect::new(50, 50, 300, 220));
            }
            other => panic!("expected accumulated PartialCopy, got {other:?}"),
        }

        // Frame 5: dirty area >= 60% (e.g. 1600x900 = 1,440,000 >= 60% of 2,073,600 = 1,244,160) -> FullCopy!
        accum.accumulate(&[DirtyRect::new(0, 0, 1600, 900)], &[], 1920, 1080);
        assert_eq!(accum.take_copy_plan(1920, 1080), DxgiCopyPlan::FullCopy);

        // Frame 6: empty metadata falls back safely to FullCopy.
        accum.accumulate(&[], &[], 1920, 1080);
        assert_eq!(accum.take_copy_plan(1920, 1080), DxgiCopyPlan::FullCopy);

        // Frame 7: >64 small rects collapse cleanly without unbounded Vec growth.
        let many: Vec<DirtyRect> = (0..80)
            .map(|i| DirtyRect::new(i * 4, 10, i * 4 + 4, 20))
            .collect();
        accum.accumulate(&many, &[], 1920, 1080);
        assert!(accum.pending_count() <= DXGI_MAX_ACCUMULATED_DIRTY_RECTS);
        match accum.take_copy_plan(1920, 1080) {
            DxgiCopyPlan::PartialCopy { dirty_union, .. } => {
                assert_eq!(dirty_union, DirtyRect::new(0, 10, 320, 20));
            }
            other => panic!("expected bounded collapsed PartialCopy, got {other:?}"),
        }

        // Frame 8: mark_full_frame (e.g. DXGI_ERROR_MORE_DATA / rotation / topology reset) forces FullCopy.
        accum.accumulate(&[DirtyRect::new(0, 0, 50, 50)], &[], 1920, 1080);
        accum.mark_full_frame();
        assert_eq!(accum.take_copy_plan(1920, 1080), DxgiCopyPlan::FullCopy);
    }

    #[test]
    fn dirty_rect_even_alignment_and_clamping_keep_yuv420_chroma_intact() {
        let odd = DirtyRect::new(3, 5, 101, 203);
        assert_eq!(
            odd.align_even_for_yuv420(1920, 1080),
            Some(DirtyRect::new(2, 4, 102, 204))
        );
        // Out-of-bounds rect clamps cleanly to even frame bounds.
        let oob = DirtyRect::new(-10, -5, 1925, 1085);
        assert_eq!(
            oob.align_even_for_yuv420(1920, 1080),
            Some(DirtyRect::new(0, 0, 1920, 1080))
        );
        assert!(is_dirty_area_below_full_copy_threshold(
            1_244_159, 1920, 1080
        ));
        assert!(!is_dirty_area_below_full_copy_threshold(
            1_244_160, 1920, 1080
        ));
    }

    #[test]
    fn capture_frame_motion_stats_distinguishes_scroll_full_dirty_and_cursor_blink() {
        // 1. Uniform scroll: 85% viewport translated via move_rects + 5% newly exposed dirty strip.
        let scroll = CaptureFrameMotionStats::from_dxgi_rects(
            &[DirtyRect::new(0, 1026, 1920, 1080)],
            &[DirtyRect::new(0, 0, 1920, 918)],
            1920,
            1080,
        );
        assert_eq!(scroll.moved_permille, 850);
        assert_eq!(scroll.changed_permille, 900);
        let mut vision = vela_transport::VisionEngine::new(1920, 1080, 60);
        let scroll_dir = vision.on_frame_rects(
            1_000_000,
            scroll.changed_permille,
            scroll.moved_permille,
            20_000,
            true,
        );
        assert_eq!(
            scroll_dir.scene_class,
            vela_transport::VisionSceneClass::ScrollPan as u8
        );

        // 2. Full-screen redraw (no move rects) -> changed=1000, moved=0 -> SceneCut.
        let full = CaptureFrameMotionStats::from_dxgi_rects(
            &[DirtyRect::full_frame(1920, 1080)],
            &[],
            1920,
            1080,
        );
        assert_eq!(full, CaptureFrameMotionStats::FULL_REDRAW);
        let cut_dir = vision.on_frame_rects(
            2_000_000,
            full.changed_permille,
            full.moved_permille,
            20_000,
            true,
        );
        assert_eq!(
            cut_dir.scene_class,
            vela_transport::VisionSceneClass::SceneCut as u8
        );

        // 3. Small cursor blink (12x24 px on 1920x1080) -> changed < 15 permille, moved = 0 -> UiLocalEdit.
        let blink = CaptureFrameMotionStats::from_dxgi_rects(
            &[DirtyRect::new(500, 400, 512, 424)],
            &[],
            1920,
            1080,
        );
        assert!(blink.changed_permille > 0 && blink.changed_permille < 15);
        assert_eq!(blink.moved_permille, 0);
        let blink_dir = vision.on_frame_rects(
            3_000_000,
            blink.changed_permille,
            blink.moved_permille,
            20_000,
            true,
        );
        assert_eq!(
            blink_dir.scene_class,
            vela_transport::VisionSceneClass::UiLocalEdit as u8
        );

        // 4. Empty or out-of-bounds rects / zero frame -> defensive FULL_REDRAW fallback.
        assert_eq!(
            CaptureFrameMotionStats::from_dxgi_rects(&[], &[], 1920, 1080),
            CaptureFrameMotionStats::FULL_REDRAW
        );
        assert_eq!(
            CaptureFrameMotionStats::from_dxgi_rects(
                &[DirtyRect::new(2000, 2000, 2100, 2100)],
                &[],
                1920,
                1080
            ),
            CaptureFrameMotionStats::FULL_REDRAW
        );
        assert_eq!(
            CaptureFrameMotionStats::from_dxgi_rects(&[DirtyRect::new(0, 0, 10, 10)], &[], 0, 1080),
            CaptureFrameMotionStats::FULL_REDRAW
        );
    }
}
