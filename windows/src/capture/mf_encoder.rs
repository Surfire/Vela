//! Shared Media Foundation hardware/software H.264 & HEVC encoder setup (`MfEncoderSession`),
//! kernel-event-driven Async MFT callback (`IMFAsyncCallback`), BT.2020 PQ / BT.709 VUI attribute
//! builder, Annex-B keyframe scanner, and standalone GPU encoder probe.
//!
//! Both `WgcMfPipeline` and `probe_gpu_encoder_win32` share [`win32::MfEncoderSession`] so there
//! is a single canonical implementation of DXGI Device Manager wiring, MFT configuration, Async
//! event waiting, and `ProcessOutput` draining.

use super::gpu_yuv::CaptureColorProfile;
use vela_protocol::{
    VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT, VideoCodec, VideoFrameHeader,
};

/// Pure-Rust Media Foundation VUI & profile metadata derived from [`CaptureColorProfile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MfVuiDescriptor {
    pub is_p010: bool,
    pub bt2020_pq: bool,
    pub studio_range: bool,
    pub hevc_main10_profile: bool,
}

/// Maps a [`CaptureColorProfile`] + [`VideoCodec`] to Media Foundation VUI metadata.
pub const fn vui_descriptor_for_profile(
    codec: VideoCodec,
    profile: CaptureColorProfile,
) -> MfVuiDescriptor {
    match profile {
        CaptureColorProfile::Hdr10Bit420PqBt2020 => MfVuiDescriptor {
            is_p010: true,
            bt2020_pq: true,
            studio_range: true,
            hevc_main10_profile: matches!(codec, VideoCodec::Hevc),
        },
        CaptureColorProfile::Sdr10Bit420Bt709 => MfVuiDescriptor {
            is_p010: true,
            bt2020_pq: false,
            studio_range: true,
            hevc_main10_profile: matches!(codec, VideoCodec::Hevc),
        },
        CaptureColorProfile::Sdr8Bit420Bt709 => MfVuiDescriptor {
            is_p010: false,
            bt2020_pq: false,
            studio_range: true,
            hevc_main10_profile: false,
        },
    }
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

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{make_video_header, vui_descriptor_for_profile};
    use crate::capture::gpu_yuv::win32::{GpuYuvConverter, create_d3d11_device};
    use crate::capture::gpu_yuv::{CaptureColorProfile, resolve_capture_color_profile};
    use crate::capture::{CaptureBackendStatus, VideoColorMode};
    use anyhow::{Context, Result, anyhow};
    use bytes::Bytes;
    use std::mem::ManuallyDrop;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use vela_protocol::VideoCodec;
    use windows::Graphics::Capture::GraphicsCaptureSession;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext,
        ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMFActivate,
        IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFAttributes,
        IMFDXGIDeviceManager, IMFMediaEvent, IMFMediaEventGenerator, IMFMediaType, IMFSample,
        IMFTransform, METransformHaveOutput, METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
        MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
        MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
        MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
        MFASYNC_CALLBACK_QUEUE_STANDARD, MFCreateAttributes, MFCreateDXGIDeviceManager,
        MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
        MFMediaType_Video, MFNominalRange_0_255, MFNominalRange_16_235, MFSTARTUP_NOSOCKET,
        MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute,
        MFTEnum2, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
        MFVideoFormat_P010, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
        MFVideoPrimaries_BT2020, MFVideoTransFunc_709, MFVideoTransFunc_2084,
        MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10,
        eAVEncCommonRateControlMode_CBR, eAVEncH265VProfile_Main_420_10,
    };
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{GUID, Interface, PCWSTR};
    use windows_core::{Ref, implement};

    #[inline]
    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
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
    /// Event), eliminating `500us` busy-polling sleep loops and 1–15ms Windows timer jitter.
    pub(crate) struct AsyncMftEventWaiter {
        ev_gen: IMFMediaEventGenerator,
        signal: Arc<AsyncEventSignal>,
        callback: IMFAsyncCallback,
        in_flight: bool,
    }

    impl AsyncMftEventWaiter {
        pub(crate) fn new(ev_gen: IMFMediaEventGenerator) -> Result<Self> {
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

        pub(crate) fn next_event(&mut self, timeout_ms: u32) -> Result<Option<IMFMediaEvent>> {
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

    pub(crate) fn create_dxgi_device_manager(
        device: &ID3D11Device,
    ) -> Option<IMFDXGIDeviceManager> {
        let mut reset_token = 0u32;
        let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
        if unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt) }.is_ok()
            && let Some(mgr) = mgr_opt
            && unsafe { mgr.ResetDevice(device, reset_token) }.is_ok()
        {
            Some(mgr)
        } else {
            None
        }
    }

    fn query_device_adapter_luid(device: &ID3D11Device) -> Option<u64> {
        let dxgi_dev: IDXGIDevice = device.cast().ok()?;
        let adapter = unsafe { dxgi_dev.GetAdapter() }.ok()?;
        let desc = unsafe { adapter.GetDesc() }.ok()?;
        Some(pack_u32_pair(
            desc.AdapterLuid.HighPart as u32,
            desc.AdapterLuid.LowPart,
        ))
    }

    fn collect_mft_activates(
        out_info: &MFT_REGISTER_TYPE_INFO,
        flags: MFT_ENUM_FLAG,
        attrs: Option<&IMFAttributes>,
    ) -> Vec<IMFActivate> {
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let enum_res = unsafe {
            if let Some(a) = attrs {
                MFTEnum2(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(out_info),
                    Some(a),
                    &mut activates_ptr,
                    &mut count,
                )
            } else {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(out_info),
                    &mut activates_ptr,
                    &mut count,
                )
            }
        };
        let mut out = Vec::new();
        if enum_res.is_ok() && count > 0 && !activates_ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts_mut(activates_ptr, count as usize) };
            for slot in slice.iter_mut() {
                if let Some(act) = slot.take() {
                    out.push(act);
                }
            }
        }
        if !activates_ptr.is_null() {
            unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
        }
        out
    }

    /// Enumerates all Media Foundation encoder MFT candidates ordered strictly as:
    /// `[SameAdapterLUID_HW, AnyAdapter_HW, Software_Sync/Async]` so hybrid Optimus/iGPU+dGPU
    /// laptops prefer zero-copy same-GPU encoding and NVENC session-limit failures fall through
    /// cleanly to remaining hardware or software encoders.
    pub(crate) fn enumerate_video_encoder_candidates(
        codec: VideoCodec,
        preferred_adapter_luid: Option<u64>,
    ) -> Vec<(IMFActivate, bool)> {
        let subtype: GUID = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let hw_async = MFT_ENUM_FLAG(
            MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        );
        let hw_sync = MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
        let sw_all = MFT_ENUM_FLAG(
            MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        );

        let mut candidates: Vec<(IMFActivate, bool)> = Vec::new();
        let mut seen_clsids: Vec<(GUID, bool)> = Vec::new();

        let mut push_dedup = |activates: Vec<IMFActivate>, is_hw: bool| {
            for act in activates {
                let clsid = unsafe { act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }.ok();
                if let Some(id) = clsid {
                    if seen_clsids.iter().any(|&(g, hw)| g == id && hw == is_hw) {
                        continue;
                    }
                    seen_clsids.push((id, is_hw));
                }
                candidates.push((act, is_hw));
            }
        };

        // Pass 1: Hardware MFTs matching the exact capture D3D11 adapter LUID (zero-copy optimal).
        if let Some(luid) = preferred_adapter_luid {
            let mut attrs_opt: Option<IMFAttributes> = None;
            if unsafe { MFCreateAttributes(&mut attrs_opt, 1) }.is_ok()
                && let Some(attrs) = attrs_opt
                && unsafe { attrs.SetUINT64(&MFT_ENUM_ADAPTER_LUID, luid) }.is_ok()
            {
                push_dedup(
                    collect_mft_activates(&out_info, hw_async, Some(&attrs)),
                    true,
                );
                push_dedup(
                    collect_mft_activates(&out_info, hw_sync, Some(&attrs)),
                    true,
                );
            }
        }

        // Pass 2: Any remaining hardware MFTs (secondary GPU fallback).
        push_dedup(collect_mft_activates(&out_info, hw_async, None), true);
        push_dedup(collect_mft_activates(&out_info, hw_sync, None), true);

        // Pass 3: Software fallback (when HW sessions are exhausted or driver refuses D3D11).
        push_dedup(collect_mft_activates(&out_info, sw_all, None), false);

        candidates
    }

    pub(crate) fn find_video_encoder_mft(codec: VideoCodec) -> Result<(IMFTransform, bool)> {
        for (act, is_hw) in enumerate_video_encoder_candidates(codec, None) {
            if let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() } {
                return Ok((mft, is_hw));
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
    pub(crate) fn configure_mft(
        mft: &IMFTransform,
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        codec: VideoCodec,
        color_profile: CaptureColorProfile,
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

        let vui = vui_descriptor_for_profile(codec, color_profile);
        let out_subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let in_subtype = if vui.is_p010 {
            MFVideoFormat_P010
        } else {
            MFVideoFormat_NV12
        };
        let (yuv_matrix, primaries, trans_func, nominal_range) = if vui.bt2020_pq {
            (
                MFVideoTransferMatrix_BT2020_10.0 as u32,
                MFVideoPrimaries_BT2020.0 as u32,
                MFVideoTransFunc_2084.0 as u32,
                MFNominalRange_16_235.0 as u32,
            )
        } else {
            let range = if vui.studio_range {
                MFNominalRange_16_235.0 as u32
            } else {
                MFNominalRange_0_255.0 as u32
            };
            (
                MFVideoTransferMatrix_BT709.0 as u32,
                MFVideoPrimaries_BT709.0 as u32,
                MFVideoTransFunc_709.0 as u32,
                range,
            )
        };

        let out_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            out_type.SetUINT32(&MF_MT_YUV_MATRIX, yuv_matrix)?;
            out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries)?;
            out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, trans_func)?;
            out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range)?;
            if vui.hevc_main10_profile {
                out_type.SetUINT32(
                    &MF_MT_MPEG2_PROFILE,
                    eAVEncH265VProfile_Main_420_10.0 as u32,
                )?;
            }
            mft.SetOutputType(0, &out_type, 0).with_context(|| {
                format!(
                    "SetOutputType failed (codec={codec:?}, profile={})",
                    color_profile.label()
                )
            })?;
        }

        let in_type: IMFMediaType = unsafe { MFCreateMediaType() }?;
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &in_subtype)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            in_type.SetUINT32(&MF_MT_YUV_MATRIX, yuv_matrix)?;
            in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries)?;
            in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, trans_func)?;
            in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range)?;
            mft.SetInputType(0, &in_type, 0).with_context(|| {
                format!(
                    "SetInputType failed (codec={codec:?}, profile={})",
                    color_profile.label()
                )
            })?;
        }

        apply_codec_api_defaults(mft, fps, bitrate_bps);

        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok((is_async, dxgi_zero_copy))
    }

    pub(crate) fn drain_mft_output(mft: &IMFTransform) -> Result<Option<Bytes>> {
        let out_info = unsafe { mft.GetOutputStreamInfo(0) }?;
        let mft_provides = (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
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
                if let Ok(new_type) = unsafe { mft.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { mft.SetOutputType(0, &new_type, 0) };
                }
                return Ok(None);
            }
            if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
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

    /// Unified Media Foundation encoder + GPU 3-slot converter session shared by BOTH
    /// `WgcMfPipeline` and `probe_gpu_encoder_win32`.
    pub(crate) struct MfEncoderSession {
        pub(crate) event_waiter: Option<AsyncMftEventWaiter>,
        pub(crate) mft: IMFTransform,
        pub(crate) gpu_conv: Option<GpuYuvConverter>,
        pub(crate) _dxgi_manager: Option<IMFDXGIDeviceManager>,
        pub(crate) codec: VideoCodec,
        pub(crate) color_profile: CaptureColorProfile,
        pub(crate) is_hw_encoder: bool,
        pub(crate) is_async_mft: bool,
        pub(crate) dxgi_zero_copy: bool,
        pub(crate) enc_width: u16,
        pub(crate) enc_height: u16,
        pub(crate) fps: u32,
        pending_need_input: u32,
    }

    impl MfEncoderSession {
        /// Opens and configures an encoder session with graceful 10-bit HDR PQ -> 8-bit SDR BT.709
        /// and HEVC -> H.264 fallback.
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn open(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            enc_width: u16,
            enc_height: u16,
            fps: u32,
            bitrate_bps: u32,
            prefer_codec: VideoCodec,
            requested_color_mode: VideoColorMode,
            desktop_is_hdr: bool,
            src_is_fp16: bool,
        ) -> Result<Self> {
            let dxgi_manager = create_dxgi_device_manager(device);
            let adapter_luid = query_device_adapter_luid(device);
            let desired_profile =
                resolve_capture_color_profile(prefer_codec, requested_color_mode, desktop_is_hdr);

            let mut ten_bit_setup = None;
            if desired_profile.is_ten_bit() {
                match GpuYuvConverter::create(
                    device,
                    context,
                    src_w,
                    src_h,
                    u32::from(enc_width),
                    u32::from(enc_height),
                    desired_profile,
                    src_is_fp16,
                ) {
                    Ok(p010_conv) => {
                        let candidates =
                            enumerate_video_encoder_candidates(VideoCodec::Hevc, adapter_luid);
                        let mut last_10bit_err = None;
                        for (act, hw_try) in candidates {
                            let Ok(mft_try) = (unsafe { act.ActivateObject::<IMFTransform>() })
                            else {
                                continue;
                            };
                            match configure_mft(
                                &mft_try,
                                dxgi_manager.as_ref(),
                                u32::from(enc_width),
                                u32::from(enc_height),
                                fps,
                                bitrate_bps,
                                VideoCodec::Hevc,
                                desired_profile,
                            ) {
                                Ok((is_async, zc)) => {
                                    ten_bit_setup = Some((
                                        Some(p010_conv),
                                        mft_try,
                                        VideoCodec::Hevc,
                                        desired_profile,
                                        hw_try,
                                        is_async,
                                        zc,
                                    ));
                                    break;
                                }
                                Err(err) => {
                                    last_10bit_err = Some(err);
                                }
                            }
                        }
                        if ten_bit_setup.is_none() {
                            if let Some(err) = last_10bit_err {
                                tracing::warn!(
                                    "[vela-win-capture] 10-bit P010 HEVC ({}) MFT candidates rejected ({err:#}); falling back to 8-bit BT.709 NV12",
                                    desired_profile.label()
                                );
                            } else {
                                tracing::warn!(
                                    "[vela-win-capture] HEVC MFT unavailable for 10-bit P010; falling back to 8-bit BT.709 NV12"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            "[vela-win-capture] D3D11 VideoProcessor P010 unavailable ({err:#}); falling back to 8-bit BT.709 NV12"
                        );
                    }
                }
            }

            let (gpu_conv, mft, active_codec, color_profile, is_hw_encoder, is_async_mft, zc_raw) =
                if let Some(s) = ten_bit_setup {
                    s
                } else {
                    let sdr_profile = CaptureColorProfile::Sdr8Bit420Bt709;
                    let gpu_conv = GpuYuvConverter::create(
                        device,
                        context,
                        src_w,
                        src_h,
                        u32::from(enc_width),
                        u32::from(enc_height),
                        sdr_profile,
                        src_is_fp16,
                    )
                    .ok();

                    let mut attempt_codecs = vec![prefer_codec];
                    if prefer_codec != VideoCodec::H264 {
                        attempt_codecs.push(VideoCodec::H264);
                    }
                    let mut selected = None;
                    let mut last_err = None;
                    'codec_loop: for codec_try in attempt_codecs {
                        let candidates =
                            enumerate_video_encoder_candidates(codec_try, adapter_luid);
                        if candidates.is_empty() {
                            last_err = Some(anyhow!(
                                "no Media Foundation encoder MFT found for {codec_try:?}"
                            ));
                            continue;
                        }
                        let mgr_arg = if gpu_conv.is_some() {
                            dxgi_manager.as_ref()
                        } else {
                            None
                        };
                        for (act, hw_try) in candidates {
                            let mft_try = match unsafe { act.ActivateObject::<IMFTransform>() } {
                                Ok(m) => m,
                                Err(e) => {
                                    last_err = Some(e.into());
                                    continue;
                                }
                            };
                            match configure_mft(
                                &mft_try,
                                mgr_arg,
                                u32::from(enc_width),
                                u32::from(enc_height),
                                fps,
                                bitrate_bps,
                                codec_try,
                                sdr_profile,
                            ) {
                                Ok((is_async, zc)) => {
                                    selected = Some((mft_try, codec_try, hw_try, is_async, zc));
                                    break 'codec_loop;
                                }
                                Err(e) => {
                                    tracing::debug!(
                                        "[vela-win-capture] candidate {codec_try:?} (hw={hw_try}) configure_mft failed ({e:#}); trying next candidate"
                                    );
                                    last_err = Some(e);
                                }
                            }
                        }
                    }
                    match selected {
                        Some((mft_s, codec_s, hw_s, async_s, zc_s)) => {
                            (gpu_conv, mft_s, codec_s, sdr_profile, hw_s, async_s, zc_s)
                        }
                        None => {
                            return Err(last_err.unwrap_or_else(|| {
                                anyhow!("no usable Media Foundation encoder MFT")
                            }));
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

            let dxgi_zero_copy = zc_raw && gpu_conv.is_some();
            Ok(Self {
                event_waiter,
                mft,
                gpu_conv,
                _dxgi_manager: dxgi_manager,
                codec: active_codec,
                color_profile,
                is_hw_encoder,
                is_async_mft,
                dxgi_zero_copy,
                enc_width,
                enc_height,
                fps,
                pending_need_input: 0,
            })
        }

        pub(crate) fn set_bitrate_kbps(&self, kbps: u32) {
            if let Ok(codec_api) = self.mft.cast::<ICodecAPI>() {
                let bps = kbps.saturating_mul(1000).clamp(500_000, 60_000_000);
                let v = VARIANT::from(bps);
                unsafe {
                    let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v);
                }
            }
        }

        pub(crate) fn force_keyframe(&self) {
            if let Ok(codec_api) = self.mft.cast::<ICodecAPI>() {
                let v = VARIANT::from(1u32);
                unsafe {
                    let _ = codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
                }
            }
        }

        pub(crate) fn flush(&self) {
            let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        }

        pub(crate) fn build_input_sample(
            &self,
            pts_us: u64,
            cpu_yuv_buf: &[u8],
        ) -> Result<IMFSample> {
            let sample = unsafe { MFCreateSample() }?;
            let duration_100ns = (10_000_000i64 / i64::from(self.fps.max(15))).max(83_333);
            if self.dxgi_zero_copy
                && let Some(conv) = &self.gpu_conv
            {
                let buf = unsafe {
                    MFCreateDXGISurfaceBuffer(
                        &ID3D11Texture2D::IID,
                        conv.current_output_tex(),
                        0,
                        false,
                    )
                }?;
                let yuv_len = if conv.is_p010() {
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

            if cpu_yuv_buf.is_empty() {
                anyhow::bail!("YUV staging buffer is empty");
            }
            let buf = unsafe { MFCreateMemoryBuffer(cpu_yuv_buf.len() as u32) }?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut dst_ptr, None, None)?;
                std::ptr::copy_nonoverlapping(cpu_yuv_buf.as_ptr(), dst_ptr, cpu_yuv_buf.len());
                buf.Unlock()?;
                buf.SetCurrentLength(cpu_yuv_buf.len() as u32)?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime((pts_us * 10) as i64)?;
                sample.SetSampleDuration(duration_100ns)?;
            }
            Ok(sample)
        }

        pub(crate) fn encode_sample(
            &mut self,
            sample: &IMFSample,
            async_timeout_ms: u32,
        ) -> Result<Option<Bytes>> {
            if !self.is_async_mft || self.event_waiter.is_none() {
                unsafe { self.mft.ProcessInput(0, sample, 0) }?;
                return drain_mft_output(&self.mft);
            }

            let timeout_ms = async_timeout_ms.max(20);
            let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
            let mut submitted = false;
            let mut latest_output: Option<Bytes> = None;

            if self.pending_need_input > 0 {
                self.pending_need_input -= 1;
                unsafe { self.mft.ProcessInput(0, sample, 0) }?;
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
                    .clamp(1, u128::from(timeout_ms)) as u32;
                let next_ev = self
                    .event_waiter
                    .as_mut()
                    .ok_or_else(|| anyhow!("AsyncMftEventWaiter missing"))?
                    .next_event(remain_ms)?;
                let Some(ev) = next_ev else {
                    if submitted && latest_output.is_some() {
                        break;
                    }
                    continue;
                };
                let ev_type = unsafe { ev.GetType() }.unwrap_or(0);
                if ev_type == METransformNeedInput.0 as u32 {
                    if !submitted {
                        unsafe { self.mft.ProcessInput(0, sample, 0) }?;
                        submitted = true;
                    } else {
                        self.pending_need_input = self.pending_need_input.saturating_add(1);
                    }
                } else if ev_type == METransformHaveOutput.0 as u32
                    && let Some(bytes) = drain_mft_output(&self.mft)?
                {
                    latest_output = Some(bytes);
                    if submitted {
                        break;
                    }
                }
            }
            Ok(latest_output)
        }
    }

    pub(crate) fn probe_capture_backend_win32(prefer_codec: VideoCodec) -> CaptureBackendStatus {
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

    pub(crate) fn probe_gpu_encoder_win32(
        prefer_codec: VideoCodec,
        width: u16,
        height: u16,
        fps: u8,
        frame_count: u32,
    ) -> Result<String> {
        probe_gpu_encoder_win32_with_color(
            prefer_codec,
            VideoColorMode::Sdr8Bit420,
            false,
            width,
            height,
            fps,
            frame_count,
        )
    }

    pub(crate) fn probe_gpu_encoder_win32_with_color(
        prefer_codec: VideoCodec,
        color_mode: VideoColorMode,
        hdr_desktop: bool,
        width: u16,
        height: u16,
        fps: u8,
        frame_count: u32,
    ) -> Result<String> {
        let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let res = (|| -> Result<String> {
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

            let (device, context, hw_d3d) = create_d3d11_device()?;
            let w = (u32::from(width.max(64)) & !1).min(u32::from(u16::MAX)) as u16;
            let h = (u32::from(height.max(64)) & !1).min(u32::from(u16::MAX)) as u16;
            let w_u32 = u32::from(w);
            let h_u32 = u32::from(h);
            let fps_u32 = u32::from(fps.clamp(15, 120));
            let use_fp16 = hdr_desktop && color_mode == VideoColorMode::Hdr10Bit420;

            let (src_tex, src_fmt_label) = if use_fp16 {
                // Create synthetic IEEE-754 half-float (scRGB linear) HDR gradient texture:
                // 0x3800 = 0.5, 0x3C00 = 1.0 (SDR white), 0x4000 = 2.0 (HDR highlight).
                let mut fp16_init = vec![0u16; (w_u32 * h_u32 * 4) as usize];
                for y in 0..h_u32 {
                    for x in 0..w_u32 {
                        let idx = ((y * w_u32 + x) * 4) as usize;
                        fp16_init[idx] = if (x & 64) == 0 { 0x3C00 } else { 0x4000 };
                        fp16_init[idx + 1] = if (y & 64) == 0 { 0x3800 } else { 0x3C00 };
                        fp16_init[idx + 2] = 0x3400; // 0.25
                        fp16_init[idx + 3] = 0x3C00; // 1.0 alpha
                    }
                }
                let src_desc = D3D11_TEXTURE2D_DESC {
                    Width: w_u32,
                    Height: h_u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init_data = D3D11_SUBRESOURCE_DATA {
                    pSysMem: fp16_init.as_ptr().cast(),
                    SysMemPitch: w_u32 * 8,
                    SysMemSlicePitch: 0,
                };
                let mut src_tex_opt: Option<ID3D11Texture2D> = None;
                unsafe {
                    device.CreateTexture2D(&src_desc, Some(&init_data), Some(&mut src_tex_opt))
                }
                .context("CreateTexture2D failed for synthetic FP16 texture")?;
                (
                    src_tex_opt.ok_or_else(|| anyhow!("synthetic FP16 texture missing"))?,
                    "fp16_scrgb",
                )
            } else {
                // Create synthetic BGRA8 GPU texture filled with a gradient pattern.
                let mut bgra_init = vec![0u8; (w_u32 * h_u32 * 4) as usize];
                for y in 0..h_u32 {
                    for x in 0..w_u32 {
                        let idx = ((y * w_u32 + x) * 4) as usize;
                        bgra_init[idx] = (x & 0xFF) as u8;
                        bgra_init[idx + 1] = (y & 0xFF) as u8;
                        bgra_init[idx + 2] = ((x + y) & 0xFF) as u8;
                        bgra_init[idx + 3] = 255;
                    }
                }
                let src_desc = D3D11_TEXTURE2D_DESC {
                    Width: w_u32,
                    Height: h_u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init_data = D3D11_SUBRESOURCE_DATA {
                    pSysMem: bgra_init.as_ptr().cast(),
                    SysMemPitch: w_u32 * 4,
                    SysMemSlicePitch: 0,
                };
                let mut src_tex_opt: Option<ID3D11Texture2D> = None;
                unsafe {
                    device.CreateTexture2D(&src_desc, Some(&init_data), Some(&mut src_tex_opt))
                }
                .context("CreateTexture2D failed for synthetic FP16 texture")?;
                (
                    src_tex_opt.ok_or_else(|| anyhow!("synthetic BGRA texture missing"))?,
                    "bgra8",
                )
            };

            let mut encoder = MfEncoderSession::open(
                &device,
                &context,
                w_u32,
                h_u32,
                w,
                h,
                fps_u32,
                25_000_000,
                prefer_codec,
                color_mode,
                hdr_desktop,
                use_fp16,
            )?;
            if !encoder.dxgi_zero_copy {
                anyhow::bail!("DXGI zero-copy rejected by MFT");
            }

            let started = Instant::now();
            let mut gop_id = 0u32;
            let mut frame_id = 0u32;
            let mut produced = 0u32;
            let mut keyframes = 0u32;
            let mut total_bytes = 0usize;

            for i in 0..frame_count.max(1) {
                if let Some(conv) = encoder.gpu_conv.as_mut() {
                    let _ = conv.convert(&src_tex)?;
                }
                let pts_us = started.elapsed().as_micros() as u64;
                let sample = encoder.build_input_sample(pts_us, &[])?;
                if i == 0 || i == frame_count / 2 {
                    encoder.force_keyframe();
                }
                if let Some(payload) = encoder.encode_sample(&sample, 200)? {
                    let hdr = make_video_header(
                        &mut gop_id,
                        &mut frame_id,
                        pts_us,
                        w,
                        h,
                        encoder.codec,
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

            let summary = format!(
                "gpu_encoder_probe OK: {}x{} codec={:?} src={} profile={} hw_d3d={} hw_mft={} async_mft={} dxgi_zero_copy={} produced={}/{} keyframes={} total_bytes={} elapsed_ms={:.1} avg_ms_per_frame={:.2} throughput_fps={:.1}",
                w,
                h,
                encoder.codec,
                src_fmt_label,
                encoder.color_profile.label(),
                hw_d3d,
                encoder.is_hw_encoder,
                encoder.is_async_mft,
                encoder.dxgi_zero_copy,
                produced,
                frame_count,
                keyframes,
                total_bytes,
                elapsed_ms,
                avg_ms,
                fps_est
            );

            // Release EVERY MF/D3D11 COM interface strictly BEFORE `_mf` runs `MFShutdown()`.
            encoder.flush();
            drop(encoder);
            drop(src_tex);
            drop(context);
            drop(device);
            Ok(summary)
        })();
        if com_init {
            unsafe { CoUninitialize() };
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vui_descriptor_maps_hdr10_pq_bt2020_and_sdr_bt709_cleanly() {
        let hdr =
            vui_descriptor_for_profile(VideoCodec::Hevc, CaptureColorProfile::Hdr10Bit420PqBt2020);
        assert!(hdr.is_p010);
        assert!(hdr.bt2020_pq);
        assert!(hdr.studio_range);
        assert!(hdr.hevc_main10_profile);

        let sdr =
            vui_descriptor_for_profile(VideoCodec::Hevc, CaptureColorProfile::Sdr8Bit420Bt709);
        assert!(!sdr.is_p010);
        assert!(!sdr.bt2020_pq);
        assert!(sdr.studio_range);
        assert!(!sdr.hevc_main10_profile);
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
}
