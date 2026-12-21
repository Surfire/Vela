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

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        dxgi_acquire_wait_ms, dxgi_should_bootstrap_initial_frame, dxgi_should_process_frame,
        resolve_target_monitor_from_list,
    };
    use crate::capture::gpu_yuv::resolve_dxgi_capture_rotation;
    use crate::capture::gpu_yuv::win32::{
        GpuRotationBlitter, create_d3d11_device, create_d3d11_device_for_adapter,
    };
    use crate::display::{enumerate_monitors, target_hmonitor, target_hmonitor_for_device};
    use anyhow::{Context, Result, anyhow};
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::E_ACCESSDENIED;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView,
        ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED,
        DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIDevice, IDXGIFactory1,
        IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource,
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
    /// (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
    pub(crate) fn detect_monitor_hdr_mode(hmonitor: HMONITOR) -> bool {
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return false;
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
                if let Ok(output6) = output.cast::<IDXGIOutput6>()
                    && let Ok(desc1) = unsafe { output6.GetDesc1() }
                {
                    return desc1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                }
                return false;
            }
        }
        false
    }

    /// Result of polling a [`CaptureSource`] for a new desktop texture.
    pub(crate) enum AcquireTextureOutcome {
        /// A new desktop texture was acquired and is ready for GPU conversion & encoding.
        Frame(ID3D11Texture2D),
        /// Non-blocking poll found no new desktop frame (WGC, GDI, or DXGI `wait_ms == 0`).
        NoFrame,
        /// DXGI Desktop Duplication blocked on the kernel present event (`wait_ms > 0`) and timed
        /// out without a new desktop image; callers MUST NOT add a redundant blind sleep.
        TimedOutAfterWait,
    }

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
                        Ok(AcquireTextureOutcome::Frame(src_tex))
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
                                let res_tex: Result<Option<ID3D11Texture2D>> = if !should_copy {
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
                                            }
                                            if let Some(dst_tex) = last_frame_tex.as_ref() {
                                                if rot.is_identity() {
                                                    unsafe {
                                                        context.CopyResource(dst_tex, &src_tex);
                                                    }
                                                } else {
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
                                                }
                                                return Ok(Some(dst_tex.clone()));
                                            }
                                        }
                                        Ok(None)
                                    })()
                                };
                                let _ = unsafe { duplication.ReleaseFrame() };
                                match res_tex? {
                                    Some(tex) => {
                                        *initial_timeout_count = 0;
                                        return Ok(AcquireTextureOutcome::Frame(tex));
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
                                            *initial_timeout_count = 0;
                                            bootstrap_bgra_buf.clear();
                                            bootstrap_bgra_buf.shrink_to_fit();
                                            tracing::info!(
                                                "[vela-win-capture] seeded initial static DXGI frame ({}x{}) via one-shot GDI snapshot",
                                                *mon_w,
                                                *mon_h
                                            );
                                            return Ok(AcquireTextureOutcome::Frame(dst_tex));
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
                        Ok(AcquireTextureOutcome::Frame(upload_clone))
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
    }

    fn open_wgc_source(
        hmonitor: HMONITOR,
        hide_cursor: bool,
        want_fp16: bool,
        desktop_is_hdr: bool,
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
                let desktop_is_hdr = output
                    .cast::<IDXGIOutput6>()
                    .ok()
                    .and_then(|o6| unsafe { o6.GetDesc1() }.ok())
                    .is_some_and(|d1| d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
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
                    },
                    mon_w,
                    mon_h,
                    is_fp16,
                    desktop_is_hdr,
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
        let desktop_is_hdr = detect_monitor_hdr_mode(hmonitor);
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
                    open_wgc_source(hmonitor, hide_cursor, want_fp16, desktop_is_hdr).or_else(
                        |wgc_err| {
                            tracing::warn!(
                                "[vela-win-capture] WGC also unavailable under SYSTEM ({wgc_err:#}); engaging GDI->NVENC fallback"
                            );
                            open_gdi_source(hmonitor)
                        },
                    )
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
                    open_wgc_source(hmonitor, hide_cursor, want_fp16, desktop_is_hdr).map_err(
                        |wgc_err| {
                            anyhow!(
                                "DXGI Desktop Duplication failed ({dxgi_err:#}); WGC start failed ({wgc_err:#})"
                            )
                        },
                    )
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
