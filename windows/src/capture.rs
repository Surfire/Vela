//! Windows.Graphics.Capture (WGC) + D3D11 + Media Foundation hardware H.264/HEVC capture pipeline
//! outputting low-latency BT.709 Full-Range Annex-B frames with graceful fallback on headless hosts.

use anyhow::Result;
use bytes::Bytes;
use vela_protocol::{VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader};

/// Video capture & encoder configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureConfig {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub prefer_virtual_display: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8_000,
            codec: VideoCodec::H264,
            prefer_virtual_display: true,
        }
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

/// Converts a top-down BGRA8 frame into NV12 using BT.709 Full-Range (`[0, 255]`) coefficients
/// so crisp desktop text and UI edges match Vela's BT.709 Full-Range pipeline without color washout.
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

    // BT.709 Full-Range fixed-point (Q8):
    // Y  =  0.2126 R + 0.7152 G + 0.0722 B          -> (54 R + 183 G + 18 B + 128) >> 8
    // Cb = -0.1146 R - 0.3854 G + 0.5000 B + 128    -> (-29 R - 99 G + 128 B + 128) >> 8 + 128
    // Cr =  0.5000 R - 0.4542 G - 0.0458 B + 128    -> (128 R - 116 G - 12 B + 128) >> 8 + 128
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
                    // NAL unit type 5 = Coded slice of an IDR picture
                    if (b & 0x1F) == 5 {
                        return true;
                    }
                }
                VideoCodec::Hevc => {
                    // NAL unit types 19..=21 = IDR_W_RADL, IDR_N_LP, CRA_NUT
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

/// Native WGC + Media Foundation capture session wrapper (graceful no-op error on non-Windows).
pub struct CapturePipeline {
    #[cfg(windows)]
    inner: windows_impl::WgcMfPipeline,
    #[cfg(not(windows))]
    _config: CaptureConfig,
}

impl CapturePipeline {
    /// Initializes WGC for the selected display and opens a Media Foundation H.264/HEVC encoder.
    pub fn start(config: CaptureConfig) -> Result<Self> {
        #[cfg(windows)]
        {
            let inner = windows_impl::WgcMfPipeline::start(config)?;
            Ok(Self { inner })
        }
        #[cfg(not(windows))]
        {
            let _ = config;
            anyhow::bail!("WGC + Media Foundation capture is only supported on Windows 10/11")
        }
    }

    /// Captures and encodes one frame when a new WGC surface is ready.
    pub fn try_capture_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        #[cfg(windows)]
        {
            self.inner.try_capture_encoded_frame()
        }
        #[cfg(not(windows))]
        {
            let _ = &self._config;
            Ok(None)
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        CaptureBackendStatus, CaptureConfig, EncodedVideoFrame, bgra_to_nv12_bt709_full,
        make_video_header,
    };
    use crate::display::target_hmonitor;
    use anyhow::{Context, Result, anyhow};
    use bytes::Bytes;
    use std::mem::ManuallyDrop;
    use std::time::Instant;
    use vela_protocol::VideoCodec;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFMediaType, IMFTransform, MF_LOW_LATENCY, MF_MT_AVG_BITRATE,
        MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_VERSION,
        MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
        MFNominalRange_0_255, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
        MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
        MFVideoPrimaries_BT709, MFVideoTransferMatrix_BT709,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::core::{GUID, Interface};

    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, bool)> {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        let hw = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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
            return Ok((d, c, true));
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

        Ok((
            device.ok_or_else(|| anyhow!("D3D11 device missing"))?,
            context.ok_or_else(|| anyhow!("D3D11 context missing"))?,
            false,
        ))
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

    fn configure_mft(
        mft: &IMFTransform,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        codec: VideoCodec,
    ) -> Result<()> {
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }

        let out_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        let out_subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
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
            out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
            mft.SetOutputType(0, &out_type, 0)?;
        }

        let in_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
            mft.SetInputType(0, &in_type, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(())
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

    pub struct WgcMfPipeline {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        frame_pool: Direct3D11CaptureFramePool,
        _session: GraphicsCaptureSession,
        mft: IMFTransform,
        staging: Option<ID3D11Texture2D>,
        nv12_buf: Vec<u8>,
        width: u16,
        height: u16,
        codec: VideoCodec,
        started_at: Instant,
        gop_id: u32,
        frame_id: u32,
    }

    impl WgcMfPipeline {
        pub fn start(config: CaptureConfig) -> Result<Self> {
            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                anyhow::bail!("Windows.Graphics.Capture is not supported on this host");
            }
            let hmonitor = target_hmonitor(config.prefer_virtual_display)
                .ok_or_else(|| anyhow!("no active monitor found for WGC capture"))?;

            let (device, context, _hw_d3d) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = device.cast()?;
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }?;
            let winrt_device: IDirect3DDevice = inspectable.cast()?;

            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmonitor) }?;
            let item_size: SizeInt32 = item.Size()?;
            let width = ((item_size.Width.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;
            let height = ((item_size.Height.max(2) as u32) & !1).min(u32::from(u16::MAX)) as u16;

            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                item_size,
            )?;
            let session = frame_pool.CreateCaptureSession(&item)?;
            session.StartCapture()?;

            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.context("MFStartup failed")?;
            let (mft, active_codec) = match find_video_encoder_mft(config.codec) {
                Ok((mft, _)) => (mft, config.codec),
                Err(_) => {
                    let (mft, _) = find_video_encoder_mft(VideoCodec::H264)?;
                    (mft, VideoCodec::H264)
                }
            };
            configure_mft(
                &mft,
                u32::from(width),
                u32::from(height),
                u32::from(config.fps.clamp(15, 120)),
                config.bitrate_kbps.saturating_mul(1000).max(500_000),
                active_codec,
            )?;

            Ok(Self {
                device,
                context,
                frame_pool,
                _session: session,
                mft,
                staging: None,
                nv12_buf: Vec::new(),
                width,
                height,
                codec: active_codec,
                started_at: Instant::now(),
                gop_id: 0,
                frame_id: 0,
            })
        }

        pub fn try_capture_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
            let Ok(frame) = self.frame_pool.TryGetNextFrame() else {
                return Ok(None);
            };
            let surface = frame.Surface()?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
            let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }?;

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let staging = self.ensure_staging_texture(&desc)?.clone();
            unsafe { self.context.CopyResource(&staging, &src_tex) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            }?;
            let row_pitch = mapped.RowPitch as usize;
            let total = row_pitch.saturating_mul(desc.Height as usize);
            let bgra_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            bgra_to_nv12_bt709_full(
                bgra_slice,
                self.width as usize,
                self.height as usize,
                row_pitch,
                &mut self.nv12_buf,
            );
            unsafe { self.context.Unmap(&staging, 0) };

            if self.nv12_buf.is_empty() {
                return Ok(None);
            }

            let pts_us = self.started_at.elapsed().as_micros() as u64;
            let sample = unsafe { MFCreateSample() }?;
            let buf = unsafe { MFCreateMemoryBuffer(self.nv12_buf.len() as u32) }?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut dst_ptr, None, None)?;
                std::ptr::copy_nonoverlapping(self.nv12_buf.as_ptr(), dst_ptr, self.nv12_buf.len());
                buf.Unlock()?;
                buf.SetCurrentLength(self.nv12_buf.len() as u32)?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime((pts_us * 10) as i64)?;
                sample.SetSampleDuration(166_666)?;
                self.mft.ProcessInput(0, &sample, 0)?;
            }

            let out_info = unsafe { self.mft.GetOutputStreamInfo(0) }?;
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
            let out_res = unsafe { self.mft.ProcessOutput(0, &mut out_buf, &mut status) };
            let produced = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };
            if out_res.is_err() {
                return Ok(None);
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

            if payload.is_empty() {
                return Ok(None);
            }
            let header = make_video_header(
                &mut self.gop_id,
                &mut self.frame_id,
                pts_us,
                self.width,
                self.height,
                self.codec,
                &payload,
            );
            Ok(Some(EncodedVideoFrame { header, payload }))
        }

        fn ensure_staging_texture(
            &mut self,
            src_desc: &D3D11_TEXTURE2D_DESC,
        ) -> Result<&ID3D11Texture2D> {
            let needs_recreate = match &self.staging {
                None => true,
                Some(tex) => {
                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut cur) };
                    cur.Width != src_desc.Width || cur.Height != src_desc.Height
                }
            };
            if needs_recreate {
                let mut desc = *src_desc;
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }?;
                self.staging = tex;
            }
            self.staging
                .as_ref()
                .ok_or_else(|| anyhow!("staging texture unavailable"))
        }
    }

    impl Drop for WgcMfPipeline {
        fn drop(&mut self) {
            let _ = self.frame_pool.Close();
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_nv12_bt709_full_produces_expected_luma_and_chroma() {
        // 2x2 solid white BGRA image (B=255, G=255, R=255, A=255)
        let white = [255u8; 2 * 2 * 4];
        let mut nv12 = Vec::new();
        bgra_to_nv12_bt709_full(&white, 2, 2, 8, &mut nv12);
        assert_eq!(nv12.len(), 6); // 4 Y + 2 UV
        assert!(nv12[..4].iter().all(|&y| y >= 253));
        assert!((126..=130).contains(&nv12[4])); // Cb ~ 128
        assert!((126..=130).contains(&nv12[5])); // Cr ~ 128

        // 2x2 solid black BGRA image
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

        // HEVC IDR_W_RADL = NAL type 19 -> (19 << 1) = 0x26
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
}
