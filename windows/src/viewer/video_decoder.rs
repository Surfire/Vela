//! Hardware-accelerated Media Foundation HEVC & H.264 Video Decoder + GOP continuity gate
//! for Windows Desktop Viewer.
//!
//! - Probes HEVC decoder availability (`probe_hevc_decoder_available()`) BEFORE sending `Hello`,
//!   automatically negotiating `VideoCodec::H264` on Windows PCs lacking the Microsoft HEVC Video
//!   Extension so users never experience a black screen.
//! - Uses `IMFDXGIDeviceManager` bound to the viewer's D3D11 device so hardware DXVA2/D3D11
//!   decoders output GPU-resident `ID3D11Texture2D` (NV12 / P010) directly into `ID3D11VideoProcessor`
//!   with zero CPU pixel copies (and clean CPU-upload fallback if only a software MFT exists).

use vela_protocol::{VideoCodec, VideoFrameHeader};

/// Decision made by [`VideoContinuityGate`] before feeding an Annex-B frame to the decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuityDecision {
    Decode,
    IgnoreStale,
    NeedsKeyframe,
}

/// Pure-Rust strict `(gop_id, frame_id)` IPPP continuity gate (mirrors macOS `VelaHardwareVideoDecoder`).
/// Never feeds an orphaned P-frame or broken reference chain into the hardware decoder.
#[derive(Clone, Debug, Default)]
pub struct VideoContinuityGate {
    active_gop: u32,
    last_frame_id: u32,
    synced: bool,
}

impl VideoContinuityGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active_gop = 0;
        self.last_frame_id = 0;
        self.synced = false;
    }

    pub fn evaluate(&mut self, header: &VideoFrameHeader) -> ContinuityDecision {
        let is_kf = header.is_keyframe();
        if !self.synced {
            if is_kf {
                self.active_gop = header.gop_id;
                self.last_frame_id = header.frame_id;
                self.synced = true;
                return ContinuityDecision::Decode;
            }
            return ContinuityDecision::NeedsKeyframe;
        }

        if header.gop_id < self.active_gop {
            return ContinuityDecision::IgnoreStale;
        }

        if header.gop_id > self.active_gop {
            if is_kf {
                self.active_gop = header.gop_id;
                self.last_frame_id = header.frame_id;
                return ContinuityDecision::Decode;
            }
            self.synced = false;
            return ContinuityDecision::NeedsKeyframe;
        }

        // Same GOP
        if is_kf {
            if header.frame_id < self.last_frame_id {
                return ContinuityDecision::IgnoreStale;
            }
            self.last_frame_id = header.frame_id;
            return ContinuityDecision::Decode;
        }

        if header.frame_id <= self.last_frame_id {
            return ContinuityDecision::IgnoreStale;
        }
        if header.frame_id != self.last_frame_id.wrapping_add(1) {
            self.synced = false;
            return ContinuityDecision::NeedsKeyframe;
        }

        self.last_frame_id = header.frame_id;
        ContinuityDecision::Decode
    }
}

/// Returns `true` when this Windows machine has an activatable Media Foundation HEVC decoder MFT
/// (e.g. Microsoft HEVC Video Extension or GPU vendor MFT). Cached per process.
pub fn probe_hevc_decoder_available() -> bool {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        static HAS_HEVC: OnceLock<bool> = OnceLock::new();
        *HAS_HEVC.get_or_init(win32::probe_hevc_decoder_win32)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Selects the optimal codec to advertise in `Hello.prefer_codec` on this Windows machine.
pub fn preferred_client_video_codec() -> VideoCodec {
    if probe_hevc_decoder_available() {
        VideoCodec::Hevc
    } else {
        VideoCodec::H264
    }
}

/// Strict 2-pass video decoder MFT selector preventing silent CPU-decode traps:
/// - **Pass 1 (`require_hw = true`)**: ONLY accepts candidates that successfully bind to D3D11
///   (`d3d11_bound == true`), skipping any software/CPU MFTs even if enumerated first.
/// - **Pass 2 (`require_hw = false`)**: ONLY runs when Pass 1 finds zero usable hardware D3D11
///   MFTs, cleanly falling back to software/CPU MFTs.
pub fn select_decoder_candidate_two_pass<C, R, E, F>(
    candidates: &[C],
    mut try_init: F,
) -> Result<(R, bool), E>
where
    F: FnMut(&C, bool) -> Result<(R, bool), E>,
{
    let mut last_err: Option<E> = None;
    for require_hw in [true, false] {
        for cand in candidates {
            match try_init(cand, require_hw) {
                Ok((res, is_hw)) => {
                    if !require_hw || is_hw {
                        return Ok((res, is_hw));
                    }
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }
    }
    Err(last_err.expect("candidates must be non-empty or caller provides empty error"))
}

/// Enforces strict Media Foundation teardown ordering: releases all COM/D3D11/DXGI-manager
/// interfaces strictly BEFORE `MFShutdown()` runs.
#[cfg_attr(not(windows), allow(dead_code))]
struct MfVideoScope<R, F: FnOnce()> {
    resources: Option<R>,
    shutdown: Option<F>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<R, F: FnOnce()> MfVideoScope<R, F> {
    fn new(resources: R, shutdown: F) -> Self {
        Self {
            resources: Some(resources),
            shutdown: Some(shutdown),
        }
    }

    fn get(&self) -> Option<&R> {
        self.resources.as_ref()
    }

    fn get_mut(&mut self) -> Option<&mut R> {
        self.resources.as_mut()
    }
}

impl<R, F: FnOnce()> Drop for MfVideoScope<R, F> {
    fn drop(&mut self) {
        drop(self.resources.take());
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
struct CachedSample<S, B> {
    sample: S,
    buffer: B,
    capacity: u32,
}

/// O(1) persistent sample + memory-buffer cache for Media Foundation video decoding.
///
/// Reuses a small pool of grow-only input `(sample, buffer)` slots (checking exclusivity so an
/// in-flight `IMFSample` retained by a pipelined/lookahead DXVA MFT on
/// `MF_E_TRANSFORM_NEED_MORE_INPUT` is never overwritten in place) and a 2-slot ping-pong output
/// pair for `!mft_provides_samples` decoders so `drain_outputs` never performs 3-25 MB
/// per-iteration `VirtualAlloc` churn or clobbers the previously produced `latest` output sample.
#[cfg_attr(not(windows), allow(dead_code))]
struct PersistentDecodeBuffers<S, B> {
    inputs: Vec<CachedSample<S, B>>,
    outputs: [Option<CachedSample<S, B>>; 2],
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<S, B> PersistentDecodeBuffers<S, B> {
    const MIN_INPUT_CAPACITY: u32 = 64 * 1024;
    const MAX_INPUT_SLOTS: usize = 16;

    fn new() -> Self {
        Self {
            inputs: Vec::new(),
            outputs: [None, None],
        }
    }

    fn clear(&mut self) {
        self.inputs.clear();
        self.outputs = [None, None];
    }

    #[inline]
    fn next_output_slot(latest_slot: Option<usize>) -> usize {
        match latest_slot {
            Some(0) => 1,
            _ => 0,
        }
    }

    fn acquire_input<E, FAvail, FAlloc>(
        &mut self,
        required_bytes: u32,
        mut is_exclusive: FAvail,
        alloc: FAlloc,
    ) -> Result<(&S, &B), E>
    where
        FAvail: FnMut(&S, &B) -> bool,
        FAlloc: FnOnce(u32) -> Result<(S, B), E>,
    {
        let need = required_bytes.max(1);

        // 1. Prefer an exclusive cached slot whose capacity already fits (zero allocation).
        if let Some(idx) = self
            .inputs
            .iter()
            .position(|c| c.capacity >= need && is_exclusive(&c.sample, &c.buffer))
        {
            let cached = &self.inputs[idx];
            return Ok((&cached.sample, &cached.buffer));
        }

        let cap = need
            .max(Self::MIN_INPUT_CAPACITY)
            .checked_next_power_of_two()
            .unwrap_or(need);

        // 2. Otherwise grow an exclusive undersized slot in place so steady-state pool size stays O(1).
        if let Some(idx) = self
            .inputs
            .iter()
            .position(|c| is_exclusive(&c.sample, &c.buffer))
        {
            let (sample, buffer) = alloc(cap)?;
            self.inputs[idx] = CachedSample {
                sample,
                buffer,
                capacity: cap,
            };
            let cached = &self.inputs[idx];
            return Ok((&cached.sample, &cached.buffer));
        }

        // 3. All cached slots are currently retained in-flight by the MFT: allocate a new slot
        //    (evicting only our cache reference if bounded cap is reached, never mutating in-flight data).
        let (sample, buffer) = alloc(cap)?;
        if self.inputs.len() >= Self::MAX_INPUT_SLOTS {
            self.inputs.remove(0);
        }
        self.inputs.push(CachedSample {
            sample,
            buffer,
            capacity: cap,
        });
        let cached = self.inputs.last().expect("pushed cached input sample");
        Ok((&cached.sample, &cached.buffer))
    }

    fn acquire_output<E, F>(
        &mut self,
        slot: usize,
        required_bytes: u32,
        alloc: F,
    ) -> Result<(&S, &B), E>
    where
        F: FnOnce(u32) -> Result<(S, B), E>,
    {
        let idx = slot & 1;
        let need = required_bytes.max(1);
        let reuse = self.outputs[idx]
            .as_ref()
            .is_some_and(|c| c.capacity >= need);
        if !reuse {
            let (sample, buffer) = alloc(need)?;
            self.outputs[idx] = Some(CachedSample {
                sample,
                buffer,
                capacity: need,
            });
        }
        let cached = self.outputs[idx].as_ref().expect("cached output sample");
        Ok((&cached.sample, &cached.buffer))
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        ContinuityDecision, MfVideoScope, PersistentDecodeBuffers, VideoContinuityGate,
        select_decoder_candidate_two_pass,
    };
    use anyhow::{Context, Result, anyhow};
    use std::mem::ManuallyDrop;
    use std::time::Instant;
    use vela_protocol::{VideoCodec, VideoFrameHeader};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE,
        D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DYNAMIC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFCollection, IMFDXGIBuffer,
        IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
        MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
        MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager, MFCreateMediaType,
        MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdown,
        MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT,
        MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
        MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoInterlace_Progressive,
    };
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{GUID, Interface};

    #[inline]
    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    #[inline]
    fn unpack_u32_pair(val: u64) -> (u32, u32) {
        ((val >> 32) as u32, (val & 0xFFFF_FFFF) as u32)
    }

    /// Result of decoding one remote Annex-B frame into a GPU D3D11 NV12/P010 texture.
    pub struct DecodedGpuFrame {
        pub texture: ID3D11Texture2D,
        pub subresource: u32,
        pub width: u32,
        pub height: u32,
        pub is_p010: bool,
        pub is_hw_gpu: bool,
        pub decode_us: u64,
    }

    pub enum DecodeOutcome {
        Decoded(DecodedGpuFrame),
        NoOutputYet,
        IgnoredStale,
        NeedsKeyframe,
        Error(String),
    }

    fn collect_decoder_activates(codec: VideoCodec) -> Vec<(IMFActivate, bool)> {
        let subtype: GUID = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };

        let mut out = Vec::new();
        let mut seen_clsids: Vec<GUID> = Vec::new();
        // Order strictly hardware-first (HW Sync/Async MFTs, then DXVA-capable Sync MFTs such as
        // inbox MSH264DecoderMFT/HEVCVideoExtension, then generic Sync/Async SW fallback),
        // deduplicated by CLSID so Pass 1 probes hardware D3D11-bound decoders before Pass 2 CPU.
        for (flags, is_hw) in [
            (
                MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
                true,
            ),
            (
                MFT_ENUM_FLAG(
                    MFT_ENUM_FLAG_HARDWARE.0
                        | MFT_ENUM_FLAG_ASYNCMFT.0
                        | MFT_ENUM_FLAG_SORTANDFILTER.0,
                ),
                true,
            ),
            (
                MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
                false,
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
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            let res = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    flags,
                    Some(&in_info),
                    None,
                    &mut ptr,
                    &mut count,
                )
            };
            if res.is_ok() && count > 0 && !ptr.is_null() {
                let slice = unsafe { std::slice::from_raw_parts_mut(ptr, count as usize) };
                for slot in slice.iter_mut() {
                    if let Some(act) = slot.take() {
                        if let Ok(clsid) = unsafe { act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) } {
                            if seen_clsids.contains(&clsid) {
                                continue;
                            }
                            seen_clsids.push(clsid);
                        }
                        out.push((act, is_hw));
                    }
                }
            }
            if !ptr.is_null() {
                unsafe { CoTaskMemFree(Some(ptr.cast())) };
            }
        }
        out
    }

    fn release_rejected_mft(mft: &IMFTransform) {
        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
        if let Ok(sd) = mft.cast::<IMFShutdown>() {
            unsafe {
                let _ = sd.Shutdown();
            }
        }
    }

    pub fn probe_hevc_decoder_win32() -> bool {
        let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let mf_ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok();
        let mut found = false;
        if mf_ok {
            for (act, _) in collect_decoder_activates(VideoCodec::Hevc) {
                if unsafe { act.ActivateObject::<IMFTransform>() }.is_ok() {
                    found = true;
                    break;
                }
            }
            unsafe {
                let _ = MFShutdown();
            }
        }
        if co_ok {
            unsafe { CoUninitialize() };
        }
        found
    }

    struct MfVideoResources {
        // Declared in exact drop order: cached MF samples/buffers, MFT & staging texture first,
        // then IMFDXGIDeviceManager, then D3D11 context & device — ALL strictly dropped BEFORE
        // `MFShutdown()`.
        decode_buffers: PersistentDecodeBuffers<IMFSample, IMFMediaBuffer>,
        mft: Option<IMFTransform>,
        upload_tex: Option<ID3D11Texture2D>,
        dxgi_manager: IMFDXGIDeviceManager,
        context: ID3D11DeviceContext,
        device: ID3D11Device,
    }

    struct MfStartupRollback(bool);
    impl MfStartupRollback {
        fn startup() -> Result<Self> {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .context("MFStartup failed for video decoder")?;
            Ok(Self(true))
        }

        fn disarm(&mut self) {
            self.0 = false;
        }
    }
    impl Drop for MfStartupRollback {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    let _ = MFShutdown();
                }
            }
        }
    }

    fn mf_shutdown_once() {
        unsafe {
            let _ = MFShutdown();
        }
    }

    /// Stateful Media Foundation DXVA/D3D11 hardware video decoder for HEVC & H.264 Annex-B streams.
    pub struct MfVideoDecoder {
        scope: MfVideoScope<MfVideoResources, fn()>,
        gate: VideoContinuityGate,

        active_codec: Option<VideoCodec>,
        active_width: u32,
        active_height: u32,
        surface_width: u32,
        surface_height: u32,
        output_is_p010: bool,
        output_stride: u32,
        output_min_buf_size: u32,
        mft_provides_samples: bool,
        d3d11_bound: bool,
        is_hw_gpu: bool,

        upload_desc: (u32, u32, bool),
    }

    impl MfVideoDecoder {
        pub fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
            // Declared FIRST so any early `?` drops `mgr_opt`/`dxgi_manager` strictly BEFORE MFShutdown.
            let mut mf_guard = MfStartupRollback::startup()?;

            let mut reset_token: u32 = 0;
            let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
            unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt) }
                .context("MFCreateDXGIDeviceManager failed for video decoder")?;
            let dxgi_manager =
                mgr_opt.ok_or_else(|| anyhow!("MFCreateDXGIDeviceManager returned null"))?;
            unsafe { dxgi_manager.ResetDevice(&device, reset_token) }
                .context("IMFDXGIDeviceManager::ResetDevice failed for video decoder")?;

            let resources = MfVideoResources {
                decode_buffers: PersistentDecodeBuffers::new(),
                mft: None,
                upload_tex: None,
                dxgi_manager,
                context,
                device,
            };
            mf_guard.disarm();
            Ok(Self {
                scope: MfVideoScope::new(resources, mf_shutdown_once),
                gate: VideoContinuityGate::new(),
                active_codec: None,
                active_width: 0,
                active_height: 0,
                surface_width: 0,
                surface_height: 0,
                output_is_p010: false,
                output_stride: 0,
                output_min_buf_size: 0,
                mft_provides_samples: false,
                d3d11_bound: false,
                is_hw_gpu: false,
                upload_desc: (0, 0, false),
            })
        }

        pub fn hard_reset(&mut self) {
            self.gate.reset();
            if let Some(res) = self.scope.get_mut() {
                if let Some(ref mft) = res.mft {
                    unsafe {
                        let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                    }
                }
                res.decode_buffers.clear();
                res.mft = None;
                res.upload_tex = None;
            }
            self.active_codec = None;
            self.active_width = 0;
            self.active_height = 0;
            self.surface_width = 0;
            self.surface_height = 0;
            self.output_min_buf_size = 0;
            self.upload_desc = (0, 0, false);
        }

        pub fn decode(&mut self, header: &VideoFrameHeader, payload: &[u8]) -> DecodeOutcome {
            if payload.is_empty() {
                return DecodeOutcome::NoOutputYet;
            }
            match self.gate.evaluate(header) {
                ContinuityDecision::IgnoreStale => return DecodeOutcome::IgnoredStale,
                ContinuityDecision::NeedsKeyframe => return DecodeOutcome::NeedsKeyframe,
                ContinuityDecision::Decode => {}
            }

            let want_w = u32::from(header.width).max(64);
            let want_h = u32::from(header.height).max(64);
            let has_mft = self.scope.get().is_some_and(|r| r.mft.is_some());
            let need_recreate = !has_mft
                || self.active_codec != Some(header.codec)
                || (header.is_keyframe()
                    && (want_w != self.active_width || want_h != self.active_height));

            if need_recreate {
                if !header.is_keyframe() {
                    self.gate.reset();
                    return DecodeOutcome::NeedsKeyframe;
                }
                if let Err(err) =
                    self.initialize_mft(header.codec, want_w, want_h, header.is_ten_bit())
                {
                    self.gate.reset();
                    return DecodeOutcome::Error(format!("{err:#}"));
                }
            }

            let t0 = Instant::now();
            match self.process_annexb_frame(header, payload, t0) {
                Ok(Some(frame)) => DecodeOutcome::Decoded(frame),
                Ok(None) => DecodeOutcome::NoOutputYet,
                Err(err) => {
                    tracing::warn!("MF video decode error (requesting IDR): {err:#}");
                    self.hard_reset();
                    DecodeOutcome::Error(format!("{err:#}"))
                }
            }
        }

        fn initialize_mft(
            &mut self,
            codec: VideoCodec,
            width: u32,
            height: u32,
            prefer_ten_bit: bool,
        ) -> Result<()> {
            let mgr_raw = {
                let res = self
                    .scope
                    .get_mut()
                    .ok_or_else(|| anyhow!("MF video decoder resources already released"))?;
                res.mft = None;
                res.dxgi_manager.as_raw() as usize
            };
            self.d3d11_bound = false;
            self.is_hw_gpu = false;

            let candidates = collect_decoder_activates(codec);
            if candidates.is_empty() {
                anyhow::bail!("no Media Foundation video decoder MFT found for {codec:?}");
            }

            struct ReadyMft {
                mft: IMFTransform,
                out_w: u32,
                out_h: u32,
                is_p010: bool,
                stride: u32,
                min_buf_size: u32,
                provides_samples: bool,
            }

            // Strict 2-pass hardware-first selection:
            // Pass 1 (`require_hw = true`) requires `d3d11_bound == true` (skipping CPU MFTs
            // even when enumerated ahead of DXVA MFTs). Pass 2 falls back to CPU MFTs strictly
            // when no D3D11 hardware decoder succeeded.
            let (ready, d3d11_bound) =
                select_decoder_candidate_two_pass(&candidates, |(act, _hint_hw), require_hw| {
                    let mft = unsafe { act.ActivateObject::<IMFTransform>() }
                        .map_err(|e| anyhow!("ActivateObject failed: {e}"))?;

                    let mut is_d3d_aware = false;
                    if let Ok(attrs) = unsafe { mft.GetAttributes() } {
                        if unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0
                            && unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }.is_err()
                        {
                            release_rejected_mft(&mft);
                            anyhow::bail!("async decoder MFT unlock failed");
                        }
                        let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
                        is_d3d_aware =
                            unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0) != 0;
                    }

                    if require_hw && !is_d3d_aware {
                        release_rejected_mft(&mft);
                        anyhow::bail!("skipping non-D3D11 decoder MFT during hardware Pass 1");
                    }

                    if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
                        let v = VARIANT::from(true);
                        unsafe {
                            let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &v);
                        }
                    }

                    let mut bound = false;
                    if is_d3d_aware
                        && unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_raw) }
                            .is_ok()
                    {
                        bound = true;
                    }
                    if require_hw && !bound {
                        release_rejected_mft(&mft);
                        anyhow::bail!("MFT_MESSAGE_SET_D3D_MANAGER failed during hardware Pass 1");
                    }

                    let in_type = unsafe { MFCreateMediaType() }?;
                    let subtype = match codec {
                        VideoCodec::H264 => MFVideoFormat_H264,
                        VideoCodec::Hevc => MFVideoFormat_HEVC,
                    };
                    unsafe {
                        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                        in_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
                        in_type.SetUINT32(
                            &MF_MT_INTERLACE_MODE,
                            MFVideoInterlace_Progressive.0 as u32,
                        )?;
                    }
                    if let Err(e) = unsafe { mft.SetInputType(0, &in_type, 0) } {
                        release_rejected_mft(&mft);
                        return Err(anyhow!("SetInputType({codec:?}) failed: {e}"));
                    }

                    if let Err(e) = Self::select_output_type(&mft, prefer_ten_bit) {
                        release_rejected_mft(&mft);
                        return Err(e);
                    }

                    let out_info = unsafe { mft.GetOutputStreamInfo(0) }.unwrap_or_default();
                    let provides_samples = (out_info.dwFlags
                        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
                        != 0;

                    unsafe {
                        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                    }

                    let (out_w, out_h, is_p010, stride) = Self::inspect_current_output_type(&mft)
                        .unwrap_or((width, height, prefer_ten_bit, width));

                    Ok((
                        ReadyMft {
                            mft,
                            out_w,
                            out_h,
                            is_p010,
                            stride,
                            min_buf_size: out_info.cbSize,
                            provides_samples,
                        },
                        bound,
                    ))
                })?;

            if let Some(res) = self.scope.get_mut() {
                res.mft = Some(ready.mft);
            }
            self.active_codec = Some(codec);
            self.active_width = width;
            self.active_height = height;
            self.surface_width = ready.out_w.max(width);
            self.surface_height = ready.out_h.max(height);
            self.output_is_p010 = ready.is_p010;
            self.output_stride = ready.stride;
            self.output_min_buf_size = ready.min_buf_size;
            self.mft_provides_samples = ready.provides_samples;
            self.d3d11_bound = d3d11_bound;
            self.is_hw_gpu = d3d11_bound;

            if !self.d3d11_bound {
                tracing::warn!(
                    "Vela Windows Viewer MF decoder fell back to CPU MFT on Pass 2: codec={codec:?} {}x{} p010={}",
                    self.active_width,
                    self.active_height,
                    self.output_is_p010,
                );
            } else {
                tracing::info!(
                    "Vela Windows Viewer MF decoder ready (Pass 1 D3D11 HW): codec={codec:?} {}x{} p010={} provides_samples={}",
                    self.active_width,
                    self.active_height,
                    self.output_is_p010,
                    self.mft_provides_samples
                );
            }
            Ok(())
        }

        fn select_output_type(mft: &IMFTransform, prefer_ten_bit: bool) -> Result<()> {
            let preferred_order: [GUID; 2] = if prefer_ten_bit {
                [MFVideoFormat_P010, MFVideoFormat_NV12]
            } else {
                [MFVideoFormat_NV12, MFVideoFormat_P010]
            };

            let mut available: Vec<(GUID, IMFMediaType)> = Vec::new();
            let mut idx = 0u32;
            while let Ok(mt) = unsafe { mft.GetOutputAvailableType(0, idx) } {
                if let Ok(sub) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) } {
                    available.push((sub, mt));
                }
                idx += 1;
                if idx > 32 {
                    break;
                }
            }

            for target_guid in preferred_order {
                if let Some((_, mt)) = available.iter().find(|(g, _)| *g == target_guid)
                    && unsafe { mft.SetOutputType(0, mt, 0) }.is_ok()
                {
                    return Ok(());
                }
            }
            anyhow::bail!("MF decoder exposes neither NV12 nor P010 output format")
        }

        fn inspect_current_output_type(mft: &IMFTransform) -> Result<(u32, u32, bool, u32)> {
            let mt = unsafe { mft.GetOutputCurrentType(0) }?;
            let sub = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }?;
            let is_p010 = sub == MFVideoFormat_P010;
            let (w, h) = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }
                .map(unpack_u32_pair)
                .unwrap_or((1920, 1080));
            let default_stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
                .map(|v| (v as i32).unsigned_abs())
                .unwrap_or_else(|_| if is_p010 { w * 2 } else { w });
            Ok((w.max(2), h.max(2), is_p010, default_stride.max(w)))
        }

        fn alloc_mf_sample_buffer(capacity: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
            let sample = unsafe { MFCreateSample() }?;
            let buffer = unsafe { MFCreateMemoryBuffer(capacity) }?;
            unsafe { sample.AddBuffer(&buffer)? };
            Ok((sample, buffer))
        }

        fn com_refcount<T: Interface>(obj: &T) -> u32 {
            unsafe {
                let vt = obj.assume_vtable::<windows::core::IUnknown>();
                let raw = obj.as_raw();
                let _ = (vt.AddRef)(raw);
                (vt.Release)(raw)
            }
        }

        /// Returns `true` only when no external consumer (such as a pipelined DXVA MFT holding
        /// lookahead frames across `MF_E_TRANSFORM_NEED_MORE_INPUT`) retains a COM reference to
        /// `sample` (owned solely by our cache -> refcount 1) or `buf` (owned solely by our cache
        /// plus `sample.AddBuffer` -> refcount 2).
        fn is_mf_input_exclusive(sample: &IMFSample, buf: &IMFMediaBuffer) -> bool {
            Self::com_refcount(sample) == 1 && Self::com_refcount(buf) == 2
        }

        fn process_annexb_frame(
            &mut self,
            header: &VideoFrameHeader,
            payload: &[u8],
            t0: Instant,
        ) -> Result<Option<DecodedGpuFrame>> {
            let payload_len = u32::try_from(payload.len())
                .map_err(|_| anyhow!("Annex-B payload exceeds u32 length"))?;
            let (mft, sample, buf) = {
                let res = self
                    .scope
                    .get_mut()
                    .ok_or_else(|| anyhow!("MF video decoder resources released"))?;
                let mft = res
                    .mft
                    .as_ref()
                    .ok_or_else(|| anyhow!("MF video decoder not initialized"))?
                    .clone();
                let (sample, buf) = res.decode_buffers.acquire_input(
                    payload_len,
                    Self::is_mf_input_exclusive,
                    Self::alloc_mf_sample_buffer,
                )?;
                (mft, sample.clone(), buf.clone())
            };

            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut dst_ptr, None, None)?;
                std::ptr::copy_nonoverlapping(payload.as_ptr(), dst_ptr, payload.len());
                buf.Unlock()?;
                buf.SetCurrentLength(payload_len)?;
                let pts_100ns = (header.pts_us as i64).saturating_mul(10);
                let _ = sample.SetSampleTime(pts_100ns);
            }

            // Feed input sample (draining first if MFT reports MF_E_NOTACCEPTING).
            let mut latest_output: Option<IMFSample> = None;
            let in_res = unsafe { mft.ProcessInput(0, &sample, 0) };
            if let Err(err) = in_res {
                if err.code() == MF_E_NOTACCEPTING {
                    if let Some(s) = self.drain_outputs(&mft, header.is_ten_bit())? {
                        latest_output = Some(s);
                    }
                    unsafe { mft.ProcessInput(0, &sample, 0) }
                        .context("MF ProcessInput failed after drain")?;
                } else {
                    return Err(err).context("MF ProcessInput failed");
                }
            }

            if let Some(s) = self.drain_outputs(&mft, header.is_ten_bit())? {
                latest_output = Some(s);
            }

            let Some(out_sample) = latest_output else {
                return Ok(None);
            };

            let (texture, subresource, is_hw_gpu) = self.extract_gpu_texture(&out_sample)?;
            let disp_w = u32::from(header.width).clamp(2, self.surface_width.max(2));
            let disp_h = u32::from(header.height).clamp(2, self.surface_height.max(2));

            Ok(Some(DecodedGpuFrame {
                texture,
                subresource,
                width: disp_w,
                height: disp_h,
                is_p010: self.output_is_p010,
                is_hw_gpu,
                decode_us: t0.elapsed().as_micros() as u64,
            }))
        }

        fn drain_outputs(
            &mut self,
            mft: &IMFTransform,
            prefer_ten_bit: bool,
        ) -> Result<Option<IMFSample>> {
            let mut latest: Option<IMFSample> = None;
            let mut latest_slot: Option<usize> = None;
            for _ in 0..8 {
                let probe_slot =
                    PersistentDecodeBuffers::<IMFSample, IMFMediaBuffer>::next_output_slot(
                        latest_slot,
                    );
                let mut out_sample_opt: Option<IMFSample> = if self.mft_provides_samples {
                    None
                } else {
                    let min_size = self.output_min_buf_size.max(
                        self.surface_width
                            .saturating_mul(self.surface_height)
                            .saturating_mul(if self.output_is_p010 { 3 } else { 2 }),
                    );
                    let res = self
                        .scope
                        .get_mut()
                        .ok_or_else(|| anyhow!("MF video decoder resources released"))?;
                    let (sample, buf) = res.decode_buffers.acquire_output(
                        probe_slot,
                        min_size,
                        Self::alloc_mf_sample_buffer,
                    )?;
                    unsafe { buf.SetCurrentLength(0)? };
                    Some(sample.clone())
                };

                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(out_sample_opt.take()),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None::<IMFCollection>),
                }];
                let mut status: u32 = 0;
                let res = unsafe { mft.ProcessOutput(0, &mut out_buf, &mut status) };

                // Always release pEvents and extract pSample cleanly to avoid COM leaks.
                let produced_sample = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
                let _events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };

                match res {
                    Ok(()) => {
                        if let Some(s) = produced_sample {
                            latest = Some(s);
                            if !self.mft_provides_samples {
                                latest_slot = Some(probe_slot);
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        Self::select_output_type(mft, prefer_ten_bit)?;
                        let (w, h, is_p010, stride) = Self::inspect_current_output_type(mft)?;
                        self.surface_width = w;
                        self.surface_height = h;
                        self.output_is_p010 = is_p010;
                        self.output_stride = stride;
                        let out_info = unsafe { mft.GetOutputStreamInfo(0) }.unwrap_or_default();
                        self.output_min_buf_size = out_info.cbSize;
                        self.mft_provides_samples = (out_info.dwFlags
                            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
                            != 0;
                        continue;
                    }
                    Err(e) => return Err(e).context("MF ProcessOutput failed"),
                }
            }
            Ok(latest)
        }

        fn extract_gpu_texture(
            &mut self,
            sample: &IMFSample,
        ) -> Result<(ID3D11Texture2D, u32, bool)> {
            let buffer: IMFMediaBuffer = unsafe { sample.GetBufferByIndex(0) }?;

            // Fast zero-copy path: hardware DXVA/D3D11 MFT returned an IMFDXGIBuffer directly!
            if let Ok(dxgi_buf) = buffer.cast::<IMFDXGIBuffer>() {
                let mut tex_opt: Option<ID3D11Texture2D> = None;
                let res = unsafe {
                    dxgi_buf.GetResource(&ID3D11Texture2D::IID, (&raw mut tex_opt).cast())
                };
                if res.is_ok()
                    && let Some(tex) = tex_opt
                {
                    let sub = unsafe { dxgi_buf.GetSubresourceIndex() }.unwrap_or(0);
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut desc) };
                    self.output_is_p010 = desc.Format == DXGI_FORMAT_P010;
                    self.surface_width = desc.Width;
                    self.surface_height = desc.Height;
                    return Ok((tex, sub, true));
                }
            }

            // Software MFT fallback: copy NV12/P010 plane bytes into a reusable dynamic D3D11 texture.
            let w = self.surface_width.max(2) & !1;
            let h = self.surface_height.max(2) & !1;
            let is_p010 = self.output_is_p010;
            let need_upload_tex = self.scope.get().is_none_or(|r| r.upload_tex.is_none())
                || self.upload_desc != (w, h, is_p010);
            if need_upload_tex {
                let res = self
                    .scope
                    .get_mut()
                    .ok_or_else(|| anyhow!("MF video decoder resources released"))?;
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: if is_p010 {
                        DXGI_FORMAT_P010
                    } else {
                        DXGI_FORMAT_NV12
                    },
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_DECODER.0) as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: 0,
                };
                // Some GPUs disallow DYNAMIC + BIND_DECODER; retry with SHADER_RESOURCE-only if needed.
                let mut tex_opt: Option<ID3D11Texture2D> = None;
                if unsafe { res.device.CreateTexture2D(&desc, None, Some(&mut tex_opt)) }.is_err() {
                    let mut desc2 = desc;
                    desc2.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                    unsafe { res.device.CreateTexture2D(&desc2, None, Some(&mut tex_opt)) }
                        .context("CreateTexture2D failed for SW NV12 upload")?;
                }
                res.upload_tex = tex_opt;
                self.upload_desc = (w, h, is_p010);
            }

            let (tex, context) = {
                let res = self
                    .scope
                    .get()
                    .ok_or_else(|| anyhow!("MF video decoder resources released"))?;
                let tex = res
                    .upload_tex
                    .as_ref()
                    .ok_or_else(|| anyhow!("missing SW upload texture"))?
                    .clone();
                (tex, res.context.clone())
            };

            let mut src_ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len: u32 = 0;
            unsafe { buffer.Lock(&mut src_ptr, None, Some(&mut cur_len)) }?;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let map_res =
                unsafe { context.Map(&tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)) };
            if map_res.is_ok() && !mapped.pData.is_null() {
                let row_bytes = if is_p010 { w * 2 } else { w } as usize;
                let src_stride = (self.output_stride as usize).max(row_bytes);
                let dst_stride = mapped.RowPitch as usize;
                let total_rows = (h + h / 2) as usize;
                let avail = cur_len as usize;
                for r in 0..total_rows {
                    let src_off = r * src_stride;
                    if src_off + row_bytes > avail {
                        break;
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src_ptr.add(src_off),
                            mapped.pData.cast::<u8>().add(r * dst_stride),
                            row_bytes,
                        );
                    }
                }
                unsafe { context.Unmap(&tex, 0) };
            }
            unsafe {
                let _ = buffer.Unlock();
            }

            Ok((tex, 0, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::VIDEO_FLAG_KEYFRAME;

    fn hdr(gop: u32, frame: u32, keyframe: bool) -> VideoFrameHeader {
        VideoFrameHeader {
            gop_id: gop,
            frame_id: frame,
            pts_us: u64::from(frame) * 16_666,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
        }
    }

    #[test]
    fn continuity_gate_enforces_ippp_order_and_gop_fencing() {
        let mut gate = VideoContinuityGate::new();
        // Before first IDR, P-frames request keyframe
        assert_eq!(
            gate.evaluate(&hdr(1, 2, false)),
            ContinuityDecision::NeedsKeyframe
        );
        // IDR syncs GOP 1
        assert_eq!(gate.evaluate(&hdr(1, 10, true)), ContinuityDecision::Decode);
        // Sequential P-frames decode cleanly
        assert_eq!(
            gate.evaluate(&hdr(1, 11, false)),
            ContinuityDecision::Decode
        );
        assert_eq!(
            gate.evaluate(&hdr(1, 12, false)),
            ContinuityDecision::Decode
        );
        // Duplicate/older frame ignored
        assert_eq!(
            gate.evaluate(&hdr(1, 11, false)),
            ContinuityDecision::IgnoreStale
        );
        // Gap (missing frame 13) triggers NeedsKeyframe instead of corrupted decode
        assert_eq!(
            gate.evaluate(&hdr(1, 14, false)),
            ContinuityDecision::NeedsKeyframe
        );
        // Next GOP IDR recovers immediately
        assert_eq!(gate.evaluate(&hdr(2, 15, true)), ContinuityDecision::Decode);
        // Stale GOP 1 frame ignored
        assert_eq!(
            gate.evaluate(&hdr(1, 13, false)),
            ContinuityDecision::IgnoreStale
        );
    }

    #[test]
    fn mf_video_scope_drops_mft_and_dxgi_manager_strictly_before_mf_shutdown() {
        use std::sync::{Arc, Mutex};

        struct TaggedDrop(&'static str, Arc<Mutex<Vec<&'static str>>>);
        impl Drop for TaggedDrop {
            fn drop(&mut self) {
                self.1.lock().unwrap().push(self.0);
            }
        }

        struct FakeVideoResources {
            _mft: TaggedDrop,
            _upload_tex: TaggedDrop,
            _dxgi_manager: TaggedDrop,
            _context: TaggedDrop,
            _device: TaggedDrop,
        }

        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        {
            let res = FakeVideoResources {
                _mft: TaggedDrop("mft", Arc::clone(&events)),
                _upload_tex: TaggedDrop("upload_tex", Arc::clone(&events)),
                _dxgi_manager: TaggedDrop("dxgi_manager", Arc::clone(&events)),
                _context: TaggedDrop("context", Arc::clone(&events)),
                _device: TaggedDrop("device", Arc::clone(&events)),
            };
            let ev_sd = Arc::clone(&events);
            let mut scope = MfVideoScope::new(res, move || {
                ev_sd.lock().unwrap().push("mf_shutdown");
            });
            assert!(scope.get().is_some());
            assert!(scope.get_mut().is_some());
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "mft",
                "upload_tex",
                "dxgi_manager",
                "context",
                "device",
                "mf_shutdown",
            ]
        );
    }

    #[test]
    fn persistent_decode_buffers_stay_o1_across_repeated_cycles_and_need_more_input() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        #[derive(Clone)]
        struct FakeSample(usize);
        #[derive(Clone)]
        struct FakeBuffer(Arc<Mutex<Vec<u8>>>);

        let mut pool = PersistentDecodeBuffers::<FakeSample, FakeBuffer>::new();
        let input_allocs = AtomicUsize::new(0);
        let output_allocs = AtomicUsize::new(0);
        let next_id = AtomicUsize::new(1);

        let alloc_input = |cap: u32| -> Result<(FakeSample, FakeBuffer), ()> {
            input_allocs.fetch_add(1, Ordering::Relaxed);
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            Ok((
                FakeSample(id),
                FakeBuffer(Arc::new(Mutex::new(vec![0; cap as usize]))),
            ))
        };
        let alloc_output = |cap: u32| -> Result<(FakeSample, FakeBuffer), ()> {
            output_allocs.fetch_add(1, Ordering::Relaxed);
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            Ok((
                FakeSample(id),
                FakeBuffer(Arc::new(Mutex::new(vec![0; cap as usize]))),
            ))
        };

        // 4K P010 output buffer size (~24.9 MB) across 300 decode cycles, each doing:
        //   iter 0: ProcessOutput -> Ok(()) (writes frame bytes into slot 0)
        //   iter 1: ProcessOutput -> MF_E_TRANSFORM_NEED_MORE_INPUT (probes slot 1, zeroes it)
        let p010_4k_bytes: u32 = 3840 * 2160 * 3;
        for frame_idx in 0u32..300 {
            let payload_len = if frame_idx % 60 == 0 { 48_000 } else { 12_000 };
            let (in_s, in_b) = pool
                .acquire_input(payload_len, |_, _| true, alloc_input)
                .unwrap();
            assert_eq!(in_s.0, 1);
            assert!(in_b.0.lock().unwrap().len() >= payload_len as usize);

            let latest_slot: Option<usize> = None;

            // Iteration 0: produced decoded frame into slot 0.
            let slot0 =
                PersistentDecodeBuffers::<FakeSample, FakeBuffer>::next_output_slot(latest_slot);
            assert_eq!(slot0, 0);
            let (_, out_b0) = pool
                .acquire_output(slot0, p010_4k_bytes, alloc_output)
                .unwrap();
            out_b0.0.lock().unwrap()[0] = (frame_idx & 0xFF) as u8;
            let latest_buf = out_b0.clone();
            let latest_slot = Some(slot0);

            // Iteration 1: probes alternate slot 1 and gets MF_E_TRANSFORM_NEED_MORE_INPUT.
            let slot1 =
                PersistentDecodeBuffers::<FakeSample, FakeBuffer>::next_output_slot(latest_slot);
            assert_eq!(slot1, 1);
            let (_, out_b1) = pool
                .acquire_output(slot1, p010_4k_bytes, alloc_output)
                .unwrap();
            out_b1.0.lock().unwrap()[0] = 0; // Resetting probe buffer must NOT clobber slot 0!

            assert_eq!(
                latest_buf.0.lock().unwrap()[0],
                (frame_idx & 0xFF) as u8,
                "NEED_MORE_INPUT probe must not clobber produced output sample"
            );
        }

        // Steady-state allocations stayed strictly O(1): 1 input + 2 ping-pong outputs across 300 frames!
        assert_eq!(input_allocs.load(Ordering::Relaxed), 1);
        assert_eq!(output_allocs.load(Ordering::Relaxed), 2);

        // Larger IDR grows input buffer once and reuses it thereafter.
        let _ = pool
            .acquire_input(200_000, |_, _| true, alloc_input)
            .unwrap();
        let _ = pool
            .acquire_input(180_000, |_, _| true, alloc_input)
            .unwrap();
        assert_eq!(input_allocs.load(Ordering::Relaxed), 2);

        // Hard reset releases all cached handles.
        pool.clear();
        let _ = pool.acquire_input(8_000, |_, _| true, alloc_input).unwrap();
        assert_eq!(input_allocs.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn persistent_input_pool_never_overwrites_in_flight_mft_sample_and_reuses_released_slots_o1() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        #[derive(Clone)]
        struct RefSample(Arc<Mutex<Vec<u8>>>);
        #[derive(Clone)]
        struct RefBuf(Arc<Mutex<Vec<u8>>>);

        let mut pool = PersistentDecodeBuffers::<RefSample, RefBuf>::new();
        let allocs = AtomicUsize::new(0);
        let alloc_fn = |cap: u32| -> Result<(RefSample, RefBuf), ()> {
            allocs.fetch_add(1, Ordering::Relaxed);
            let storage = Arc::new(Mutex::new(vec![0u8; cap as usize]));
            Ok((RefSample(Arc::clone(&storage)), RefBuf(storage)))
        };
        // Exclusive iff only cache's sample + buf hold references (strong_count == 2).
        let is_exclusive = |s: &RefSample, _b: &RefBuf| Arc::strong_count(&s.0) == 2;

        // Frame 0: acquired and retained in-flight by MFT (simulating MF_E_TRANSFORM_NEED_MORE_INPUT).
        let mft_held_frame0 = {
            let (s0, b0) = pool.acquire_input(16_000, is_exclusive, alloc_fn).unwrap();
            b0.0.lock().unwrap()[0..4].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
            s0.clone()
        };
        assert_eq!(allocs.load(Ordering::Relaxed), 1);

        // Frame 1 while Frame 0 is STILL in-flight: must allocate slot 1, leaving Frame 0 untouched!
        let mft_held_frame1 = {
            let (s1, b1) = pool.acquire_input(16_000, is_exclusive, alloc_fn).unwrap();
            b1.0.lock().unwrap()[0..4].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            s1.clone()
        };
        assert_eq!(allocs.load(Ordering::Relaxed), 2);
        assert_eq!(
            &mft_held_frame0.0.lock().unwrap()[0..4],
            &[0xAA, 0xBB, 0xCC, 0xDD],
            "in-flight Frame 0 bitstream must never be overwritten by Frame 1"
        );

        // MFT finishes consuming Frame 0 & releases its COM ref; Frame 1 remains in-flight.
        drop(mft_held_frame0);

        // Frames 2..=100 while Frame 1 stays held: slot 0 is exclusive and reused O(1)!
        for i in 2u8..=100 {
            let (_s, b) = pool.acquire_input(16_000, is_exclusive, alloc_fn).unwrap();
            b.0.lock().unwrap()[0] = i;
        }
        assert_eq!(
            allocs.load(Ordering::Relaxed),
            2,
            "released input slot must be reused O(1) without further allocations"
        );
        assert_eq!(
            &mft_held_frame1.0.lock().unwrap()[0..4],
            &[0x11, 0x22, 0x33, 0x44],
            "still-in-flight Frame 1 bitstream must remain intact"
        );
        drop(mft_held_frame1);
    }

    #[test]
    fn two_pass_decoder_selector_prefers_d3d11_hw_over_earlier_cpu_mft_and_falls_back_on_pass2() {
        #[derive(Clone, Copy, Debug)]
        struct FakeCand {
            name: &'static str,
            d3d11_hw: bool,
            supports_format: bool,
        }

        // Case 1: CPU MFT is listed FIRST, HW MFT is listed SECOND -> Pass 1 MUST pick HW MFT!
        let cands_cpu_first = [
            FakeCand {
                name: "cpu-sync-mft",
                d3d11_hw: false,
                supports_format: true,
            },
            FakeCand {
                name: "broken-hw-mft",
                d3d11_hw: true,
                supports_format: false,
            },
            FakeCand {
                name: "dxva-hw-mft",
                d3d11_hw: true,
                supports_format: true,
            },
        ];
        let mut attempts = Vec::new();
        let (picked, is_hw) =
            select_decoder_candidate_two_pass(&cands_cpu_first, |cand, require_hw| {
                attempts.push((cand.name, require_hw));
                if require_hw && !cand.d3d11_hw {
                    return Err("cpu skipped in pass 1");
                }
                if !cand.supports_format {
                    return Err("format rejected");
                }
                Ok((cand.name, cand.d3d11_hw))
            })
            .expect("must select HW MFT on Pass 1");
        assert_eq!(picked, "dxva-hw-mft");
        assert!(is_hw);
        assert_eq!(
            attempts,
            vec![
                ("cpu-sync-mft", true),
                ("broken-hw-mft", true),
                ("dxva-hw-mft", true),
            ]
        );

        // Case 2: No HW MFT supports the format -> Pass 2 cleanly falls back to CPU MFT.
        let cands_hw_fail = [
            FakeCand {
                name: "broken-hw-mft",
                d3d11_hw: true,
                supports_format: false,
            },
            FakeCand {
                name: "cpu-fallback-mft",
                d3d11_hw: false,
                supports_format: true,
            },
        ];
        attempts.clear();
        let (picked_sw, is_hw_sw) =
            select_decoder_candidate_two_pass(&cands_hw_fail, |cand, require_hw| {
                attempts.push((cand.name, require_hw));
                if require_hw && !cand.d3d11_hw {
                    return Err("cpu skipped in pass 1");
                }
                if !cand.supports_format {
                    return Err("format rejected");
                }
                Ok((cand.name, cand.d3d11_hw))
            })
            .expect("must fall back to CPU MFT on Pass 2");
        assert_eq!(picked_sw, "cpu-fallback-mft");
        assert!(!is_hw_sw);
        assert_eq!(
            attempts,
            vec![
                ("broken-hw-mft", true),
                ("cpu-fallback-mft", true),
                ("broken-hw-mft", false),
                ("cpu-fallback-mft", false),
            ]
        );

        // Case 3: All candidates fail -> propagates error cleanly.
        let cands_all_fail = [FakeCand {
            name: "bad",
            d3d11_hw: false,
            supports_format: false,
        }];
        let err: std::result::Result<(&str, bool), &str> =
            select_decoder_candidate_two_pass(&cands_all_fail, |_, _| Err("boom"));
        assert_eq!(err, Err("boom"));
    }
}
