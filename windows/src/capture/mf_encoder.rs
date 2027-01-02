//! Shared Media Foundation hardware/software H.264 & HEVC encoder setup (`MfEncoderSession`),
//! kernel-event-driven Async MFT callback (`IMFAsyncCallback`), BT.2020 PQ / BT.709 VUI attribute
//! builder, Annex-B keyframe scanner, and standalone GPU encoder probe.
//!
//! Both `WgcMfPipeline` and `probe_gpu_encoder_win32` share [`win32::MfEncoderSession`] so there
//! is a single canonical implementation of DXGI Device Manager wiring, MFT configuration, Async
//! event waiting, and `ProcessOutput` draining.

use super::gpu_yuv::{CaptureColorProfile, YUV_RING_SLOTS};
use anyhow::Result;
use bytes::Bytes;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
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

/// ITU-T H.265 / SMPTE ST 2086 + CTA-861.3 static HDR10 mastering display and content light level
/// metadata injected into HEVC Prefix SEI (`NAL unit type 39`) before keyframe IDR slices.
///
/// Field units match ITU-T H.265 Annex D.2.28 & D.2.35 verbatim:
/// - Chromaticity coordinates (`*_x`, `*_y`): units of `0.00002` (`[0, 50_000]`).
/// - Mastering display luminances: units of `0.0001 cd/m²` (e.g. `1000 nits = 10_000_000`).
/// - Content light levels (`max_cll`, `max_fall`): whole `cd/m²` (nits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hdr10MasteringMetadata {
    pub green_x: u16,
    pub green_y: u16,
    pub blue_x: u16,
    pub blue_y: u16,
    pub red_x: u16,
    pub red_y: u16,
    pub white_x: u16,
    pub white_y: u16,
    pub max_luminance: u32,
    pub min_luminance: u32,
    pub max_cll: u16,
    pub max_fall: u16,
}

impl Hdr10MasteringMetadata {
    /// Standard Display P3 (D65 white point) mastering display at `1000 / 0.005 nits` with
    /// `MaxCLL = 1000`, `MaxFALL = 400` — used when a virtual display driver omits EDID primaries.
    pub const DISPLAY_P3_1000_NITS: Self = Self {
        green_x: 13_250,           // 0.265
        green_y: 34_500,           // 0.690
        blue_x: 7_500,             // 0.150
        blue_y: 3_000,             // 0.060
        red_x: 34_000,             // 0.680
        red_y: 16_000,             // 0.320
        white_x: 15_635,           // 0.3127 (D65)
        white_y: 16_450,           // 0.3290 (D65)
        max_luminance: 10_000_000, // 1000.0 nits
        min_luminance: 50,         // 0.005 nits
        max_cll: 1000,
        max_fall: 400,
    };

    /// Converts live `DXGI_OUTPUT_DESC1` primaries and luminance fields into validated SMPTE ST
    /// 2086 and CTA-861.3 metadata, falling back cleanly to [`Self::DISPLAY_P3_1000_NITS`] for any
    /// omitted or degenerate fields (common on IddCx virtual display drivers).
    pub fn from_dxgi_desc1_fields(
        red_primary: [f32; 2],
        green_primary: [f32; 2],
        blue_primary: [f32; 2],
        white_point: [f32; 2],
        min_luminance: f32,
        max_luminance: f32,
        max_full_frame_luminance: f32,
    ) -> Self {
        let valid_xy = |p: [f32; 2]| -> bool {
            p[0].is_finite()
                && p[1].is_finite()
                && (0.01..=0.95).contains(&p[0])
                && (0.01..=0.95).contains(&p[1])
                && (p[0] + p[1]) <= 1.0
        };
        let to_50k = |v: f32| -> u16 { (v * 50_000.0).round().clamp(0.0, 50_000.0) as u16 };

        // Reject degenerate or collapsed chromaticity triangles (e.g. all-zero VDD EDID blocks).
        let tri_area2 = ((red_primary[0] - blue_primary[0]) * (green_primary[1] - blue_primary[1])
            - (green_primary[0] - blue_primary[0]) * (red_primary[1] - blue_primary[1]))
            .abs();
        let primaries_ok = valid_xy(red_primary)
            && valid_xy(green_primary)
            && valid_xy(blue_primary)
            && valid_xy(white_point)
            && tri_area2.is_finite()
            && tri_area2 > 0.02;

        let mut out = Self::DISPLAY_P3_1000_NITS;
        if primaries_ok {
            out.green_x = to_50k(green_primary[0]);
            out.green_y = to_50k(green_primary[1]);
            out.blue_x = to_50k(blue_primary[0]);
            out.blue_y = to_50k(blue_primary[1]);
            out.red_x = to_50k(red_primary[0]);
            out.red_y = to_50k(red_primary[1]);
            out.white_x = to_50k(white_point[0]);
            out.white_y = to_50k(white_point[1]);
        }

        let max_nits = if max_luminance.is_finite() && (100.0..=10_000.0).contains(&max_luminance) {
            max_luminance
        } else {
            1000.0
        };
        out.max_luminance = (max_nits * 10_000.0).round().clamp(1.0, 100_000_000.0) as u32;
        out.max_cll = max_nits.round().clamp(100.0, 10_000.0) as u16;

        if min_luminance.is_finite() && min_luminance > 0.0 && min_luminance < max_nits {
            out.min_luminance = (min_luminance * 10_000.0)
                .round()
                .clamp(1.0, out.max_luminance.saturating_sub(1) as f32)
                as u32;
        }
        if max_full_frame_luminance.is_finite()
            && (50.0..=10_000.0).contains(&max_full_frame_luminance)
        {
            out.max_fall =
                (max_full_frame_luminance.round().clamp(50.0, 10_000.0) as u16).min(out.max_cll);
        } else {
            out.max_fall = 400u16.min(out.max_cll);
        }
        out
    }
}

impl Default for Hdr10MasteringMetadata {
    fn default() -> Self {
        Self::DISPLAY_P3_1000_NITS
    }
}

/// Applies ITU-T H.265 §7.4.1 RBSP -> EBSP emulation-prevention escaping (`0x00 0x00 {00..=03}` ->
/// `0x00 0x00 0x03 {00..=03}`).
pub fn rbsp_to_ebsp(rbsp: &[u8]) -> Vec<u8> {
    let mut ebsp = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0u8;
    for &b in rbsp {
        if zeros >= 2 && b <= 0x03 {
            ebsp.push(0x03);
            zeros = 0;
        }
        ebsp.push(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    ebsp
}

/// Reverses ITU-T H.265 §7.4.1 emulation-prevention bytes (`0x00 0x00 0x03 {00..=03}` ->
/// `0x00 0x00 {00..=03}`) to recover raw RBSP bytes.
pub fn ebsp_to_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut zeros = 0u8;
    for &b in ebsp {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        rbsp.push(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    rbsp
}

/// Builds a complete Annex-B ITU-T H.265 Prefix SEI NAL unit (`NAL unit type 39`, header
/// `0x4E 0x01`, RBSP emulation-prevention escaped, `0x80` trailing stop bit) carrying:
/// - `payloadType = 137` (Mastering Display Colour Volume, 24 bytes, G/B/R primary order)
/// - `payloadType = 144` (Content Light Level Info, 4 bytes)
pub fn build_hevc_hdr10_prefix_sei_nal(metadata: &Hdr10MasteringMetadata) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(33);
    // SEI #1: Mastering Display Colour Volume (payloadType = 137, payloadSize = 24)
    rbsp.push(137);
    rbsp.push(24);
    rbsp.extend_from_slice(&metadata.green_x.to_be_bytes());
    rbsp.extend_from_slice(&metadata.green_y.to_be_bytes());
    rbsp.extend_from_slice(&metadata.blue_x.to_be_bytes());
    rbsp.extend_from_slice(&metadata.blue_y.to_be_bytes());
    rbsp.extend_from_slice(&metadata.red_x.to_be_bytes());
    rbsp.extend_from_slice(&metadata.red_y.to_be_bytes());
    rbsp.extend_from_slice(&metadata.white_x.to_be_bytes());
    rbsp.extend_from_slice(&metadata.white_y.to_be_bytes());
    rbsp.extend_from_slice(&metadata.max_luminance.to_be_bytes());
    rbsp.extend_from_slice(&metadata.min_luminance.to_be_bytes());

    // SEI #2: Content Light Level Info (payloadType = 144, payloadSize = 4)
    rbsp.push(144);
    rbsp.push(4);
    rbsp.extend_from_slice(&metadata.max_cll.to_be_bytes());
    rbsp.extend_from_slice(&metadata.max_fall.to_be_bytes());

    // rbsp_trailing_bits(): stop bit 1 followed by 7 zero alignment bits.
    rbsp.push(0x80);

    let ebsp = rbsp_to_ebsp(&rbsp);
    let mut nal = Vec::with_capacity(6 + ebsp.len());
    nal.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x4E, 0x01]);
    nal.extend_from_slice(&ebsp);
    nal
}

/// Iterates Annex-B NAL units yielding `(start_code_offset, nal_header_offset, nal_end_offset)`.
fn scan_annexb_nals(data: &[u8]) -> Vec<(usize, usize, usize)> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            starts.push((i, i + 4));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (sc_off, hdr_off) = starts[idx];
        let end_off = starts
            .get(idx + 1)
            .map_or(data.len(), |&(next_sc, _)| next_sc);
        if hdr_off < end_off {
            nals.push((sc_off, hdr_off, end_off));
        }
    }
    nals
}

/// Returns `true` if `annexb` already contains an HEVC Prefix SEI (`nal_unit_type == 39`) with
/// the given SEI `target_payload_type` (e.g. `137` for Mastering Display Colour Volume).
pub fn hevc_annexb_has_sei_payload_type(annexb: &[u8], target_payload_type: u32) -> bool {
    for &(_sc_off, hdr_off, end_off) in &scan_annexb_nals(annexb) {
        if end_off.saturating_sub(hdr_off) < 3 {
            continue;
        }
        let nal_type = (annexb[hdr_off] >> 1) & 0x3F;
        if nal_type != 39 {
            continue;
        }
        let rbsp = ebsp_to_rbsp(&annexb[hdr_off + 2..end_off]);
        let mut pos = 0usize;
        while pos < rbsp.len() {
            // Stop at rbsp_trailing_bits (0x80) or trailing zero padding.
            if rbsp[pos] == 0x80 && rbsp[pos + 1..].iter().all(|&b| b == 0) {
                break;
            }
            let mut payload_type = 0u32;
            while pos < rbsp.len() && rbsp[pos] == 0xFF {
                payload_type = payload_type.saturating_add(255);
                pos += 1;
            }
            if pos >= rbsp.len() {
                break;
            }
            payload_type = payload_type.saturating_add(u32::from(rbsp[pos]));
            pos += 1;

            let mut payload_size = 0usize;
            while pos < rbsp.len() && rbsp[pos] == 0xFF {
                payload_size = payload_size.saturating_add(255);
                pos += 1;
            }
            if pos >= rbsp.len() {
                break;
            }
            payload_size = payload_size.saturating_add(usize::from(rbsp[pos]));
            pos += 1;

            if payload_type == target_payload_type && pos.saturating_add(payload_size) <= rbsp.len()
            {
                return true;
            }
            pos = pos.saturating_add(payload_size);
        }
    }
    false
}

/// Injects an HEVC HDR10 static metadata Prefix SEI NAL unit (`137` MDCV + `144` CLL) strictly
/// when `codec == VideoCodec::Hevc && profile.is_hdr_pq() && is_keyframe`, immediately after
/// parameter sets (`VPS`/`SPS`/`PPS`) and before the first VCL slice (IDR).
///
/// Zero-cost no-op on SDR profiles, H.264, P-frames, or bitstreams that already carry SEI `137`.
pub fn inject_hevc_hdr10_sei_if_needed(
    codec: VideoCodec,
    profile: CaptureColorProfile,
    is_keyframe: bool,
    annexb: Bytes,
    metadata: &Hdr10MasteringMetadata,
) -> Bytes {
    if codec != VideoCodec::Hevc || !profile.is_hdr_pq() || !is_keyframe {
        return annexb;
    }
    if hevc_annexb_has_sei_payload_type(&annexb, 137) {
        return annexb;
    }
    let nals = scan_annexb_nals(&annexb);
    let Some((insert_pos, _, _)) = nals.into_iter().find(|&(_, hdr_off, _)| {
        let nal_type = (annexb[hdr_off] >> 1) & 0x3F;
        nal_type <= 31
    }) else {
        return annexb;
    };

    let sei_nal = build_hevc_hdr10_prefix_sei_nal(metadata);
    let mut out = Vec::with_capacity(annexb.len() + sei_nal.len());
    out.extend_from_slice(&annexb[..insert_pos]);
    out.extend_from_slice(&sei_nal);
    out.extend_from_slice(&annexb[insert_pos..]);
    Bytes::from(out)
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

/// Short bounded post-submit wait (ms) for an Async MFT that just accepted input and has not
/// yet signalled either `METransformHaveOutput` or another `METransformNeedInput`. Kept strictly
/// below 10ms (and below an 8.33ms 120Hz budget) so pipelined hardware MFTs never stall 80ms/frame.
pub const ASYNC_MFT_POST_SUBMIT_WAIT_MS: u32 = 4;

/// Bounded kernel-event wait (ms) when `AcquireTextureOutcome::NoFrame` occurs while an Async MFT
/// still has in-flight frames and an empty `output_queue`. Wakes in `<0.1ms` as soon as NVENC
/// signals `METransformHaveOutput` instead of falling into a blind 4ms capture pacer sleep.
pub const ASYNC_MFT_IDLE_DRAIN_WAIT_MS: u32 = 2;

/// Maximum bounded number of persistent CPU-side input `(IMFSample, IMFMediaBuffer)` slots
/// retained in the pool. Exclusively-owned idle slots are reused `O(1)` while in-flight slots
/// still referenced by a pipelined Async MFT are never overwritten.
pub const MAX_INPUT_SAMPLE_POOL_SLOTS: usize = 16;

/// Maximum number of persistent DXGI zero-copy input samples cached (matches `YUV_RING_SLOTS`).
pub const DXGI_INPUT_SAMPLE_CACHE_SLOTS: usize = YUV_RING_SLOTS;

/// Maximum bounded number of persistent output `(IMFSample, IMFMediaBuffer)` slots retained for
/// `!mft_provides_output_samples` encoders (steady-state uses 1 slot).
pub const MAX_OUTPUT_SAMPLE_POOL_SLOTS: usize = 4;

/// Maximum immediate (`timeout = 0`) Async MFT events drained per pass to guarantee bounded work.
const MAX_IMMEDIATE_ASYNC_EVENTS_PER_DRAIN: usize = 32;

/// Maximum outputs drained from a Sync MFT per submission to guard against buggy drivers.
const MAX_SYNC_OUTPUTS_PER_SUBMIT: usize = 16;

/// Event class surfaced by an Async Media Foundation Transform (`IMFMediaEventGenerator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncMftEventKind {
    NeedInput,
    HaveOutput,
    Other(u32),
}

/// Ready encoded access unit produced by [`AsyncMftPipelineState`], carrying its resolved
/// presentation timestamp (`pts_us`) and the exact original capture/submission instant
/// (`submitted_at`) so delayed pipelined drains report true capture-to-output encode latency
/// and anchor frame pacing to the original submission instant instead of the late drain tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsyncMftOutput {
    pub payload: Bytes,
    pub pts_us: u64,
    pub submitted_at: Instant,
}

/// Abstract Media Foundation encoder backend shared between the real Win32 COM implementation and
/// cross-platform unit tests verifying Async MFT pipelining, PTS correlation, and buffer reuse.
pub trait MftPipelineBackend {
    type Sample;

    fn is_async(&self) -> bool;
    /// Optional hook invoked right before `process_input` strictly AFTER an input slot
    /// (`METransformNeedInput` for Async MFTs, or immediately for Sync MFTs) has been acquired,
    /// ensuring an unaccepted/timed-out submission never leaves stale forced-IDR state.
    fn prepare_keyframe(&mut self) {}
    fn process_input(&mut self, sample: &Self::Sample) -> Result<()>;
    /// Drains at most ONE encoded access unit and its optional sample timestamp in microseconds.
    fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>>;
    /// Polls the next Async MFT event, waiting up to `timeout_ms` (`0` = non-blocking check).
    fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>>;
}

/// FIFO Async/Sync MFT pipelining coordinator.
///
/// Maintains a strict 1:1 input->output `(pts_us, submitted_at)` queue and a FIFO
/// `VecDeque<AsyncMftOutput>` output buffer so multiple `METransformHaveOutput` events never
/// overwrite earlier encoded frames, pipelined MFTs requesting multiple inputs before emitting
/// output return immediately without 80ms deadline stalls, and every drained access unit carries
/// both its exact original capture PTS and its original submission timestamp.
#[derive(Debug, Default)]
pub struct AsyncMftPipelineState {
    pending_need_input: u32,
    in_flight: VecDeque<(u64, Instant)>,
    output_queue: VecDeque<AsyncMftOutput>,
}

impl AsyncMftPipelineState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.pending_need_input = 0;
        self.in_flight.clear();
        self.output_queue.clear();
    }

    pub fn has_queued_output(&self) -> bool {
        !self.output_queue.is_empty()
    }

    pub fn pop_queued_output(&mut self) -> Option<AsyncMftOutput> {
        self.output_queue.pop_front()
    }

    pub fn pending_need_input(&self) -> u32 {
        self.pending_need_input
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    fn resolve_output_meta(
        &mut self,
        sample_time_us: Option<u64>,
        fallback_pts_us: u64,
        fallback_submitted_at: Instant,
    ) -> (u64, Instant) {
        if let Some(ts) = sample_time_us
            && let Some(pos) = self
                .in_flight
                .iter()
                .position(|&(queued_pts, _)| queued_pts.abs_diff(ts) <= 1)
        {
            return self
                .in_flight
                .remove(pos)
                .unwrap_or((ts, fallback_submitted_at));
        }
        if let Some(queued) = self.in_flight.pop_front() {
            return queued;
        }
        (
            sample_time_us.unwrap_or(fallback_pts_us),
            fallback_submitted_at,
        )
    }

    fn record_drained_output(
        &mut self,
        drained: Option<(Bytes, Option<u64>)>,
        fallback_pts_us: u64,
        fallback_submitted_at: Instant,
    ) -> bool {
        let Some((payload, sample_time_us)) = drained else {
            return false;
        };
        let (resolved_pts, submitted_at) =
            self.resolve_output_meta(sample_time_us, fallback_pts_us, fallback_submitted_at);
        if payload.is_empty() {
            return false;
        }
        self.output_queue.push_back(AsyncMftOutput {
            payload,
            pts_us: resolved_pts,
            submitted_at,
        });
        true
    }

    /// Drains all immediately available events (`timeout_ms = 0`) on Async MFTs or all ready
    /// outputs on Sync MFTs without blocking the capture thread.
    pub fn drain_ready_events<B: MftPipelineBackend>(
        &mut self,
        backend: &mut B,
        fallback_pts_us: u64,
        fallback_submitted_at: Instant,
    ) -> Result<()> {
        if !backend.is_async() {
            for _ in 0..MAX_SYNC_OUTPUTS_PER_SUBMIT {
                let Some(item) = backend.drain_output()? else {
                    break;
                };
                self.record_drained_output(Some(item), fallback_pts_us, fallback_submitted_at);
            }
            return Ok(());
        }

        for _ in 0..MAX_IMMEDIATE_ASYNC_EVENTS_PER_DRAIN {
            let Some(ev) = backend.next_event(0)? else {
                break;
            };
            match ev {
                AsyncMftEventKind::NeedInput => {
                    self.pending_need_input = self.pending_need_input.saturating_add(1);
                }
                AsyncMftEventKind::HaveOutput => {
                    // Media Foundation spec: invoke ProcessOutput strictly once per METransformHaveOutput.
                    let drained = backend.drain_output()?;
                    self.record_drained_output(drained, fallback_pts_us, fallback_submitted_at);
                }
                AsyncMftEventKind::Other(_) => {}
            }
        }
        Ok(())
    }

    /// Non-blockingly drains any ready MFT outputs and pops the oldest [`AsyncMftOutput`] frame.
    pub fn poll_ready_output<B: MftPipelineBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<Option<AsyncMftOutput>> {
        self.poll_ready_output_wait(backend, 0)
    }

    /// Drains any immediately ready MFT outputs, and if `output_queue` is still empty while an
    /// Async MFT has in-flight frames pending and `max_wait_ms > 0`, waits up to `max_wait_ms`
    /// on the backend's kernel event waiter for `METransformHaveOutput` (preserving any
    /// intervening `METransformNeedInput` tokens).
    pub fn poll_ready_output_wait<B: MftPipelineBackend>(
        &mut self,
        backend: &mut B,
        max_wait_ms: u32,
    ) -> Result<Option<AsyncMftOutput>> {
        let now = Instant::now();
        self.drain_ready_events(backend, 0, now)?;
        if let Some(ready) = self.output_queue.pop_front() {
            return Ok(Some(ready));
        }
        if !backend.is_async() || self.in_flight.is_empty() || max_wait_ms == 0 {
            return Ok(None);
        }

        let deadline = Instant::now() + Duration::from_millis(u64::from(max_wait_ms));
        for _ in 0..MAX_IMMEDIATE_ASYNC_EVENTS_PER_DRAIN {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remain_ms = deadline
                .saturating_duration_since(now)
                .as_micros()
                .div_ceil(1_000)
                .clamp(1, u128::from(max_wait_ms)) as u32;
            let Some(ev) = backend.next_event(remain_ms)? else {
                break;
            };
            match ev {
                AsyncMftEventKind::NeedInput => {
                    self.pending_need_input = self.pending_need_input.saturating_add(1);
                }
                AsyncMftEventKind::HaveOutput => {
                    let drained = backend.drain_output()?;
                    self.record_drained_output(drained, 0, Instant::now());
                    if !self.output_queue.is_empty() {
                        self.drain_ready_events(backend, 0, Instant::now())?;
                        break;
                    }
                }
                AsyncMftEventKind::Other(_) => {}
            }
        }
        if self.output_queue.is_empty() {
            self.drain_ready_events(backend, 0, Instant::now())?;
        }
        Ok(self.output_queue.pop_front())
    }

    /// Submits `sample` (tagged with `input_pts_us`), drains ALL ready outputs into the FIFO queue
    /// without overwriting earlier outputs or stalling 80ms on pipelined Async MFTs, and returns
    /// the oldest ready [`AsyncMftOutput`] if available.
    pub fn submit_and_poll<B: MftPipelineBackend>(
        &mut self,
        backend: &mut B,
        sample: &B::Sample,
        input_pts_us: u64,
        async_timeout_ms: u32,
    ) -> Result<Option<AsyncMftOutput>> {
        self.submit_and_poll_at(
            backend,
            sample,
            input_pts_us,
            Instant::now(),
            false,
            async_timeout_ms,
        )
    }

    /// Like [`Self::submit_and_poll`], anchoring the in-flight entry to the exact capture instant
    /// `submitted_at` and applying `backend.prepare_keyframe()` strictly AFTER an input slot
    /// (`METransformNeedInput` on Async MFTs) is acquired and right before `process_input`.
    pub fn submit_and_poll_at<B: MftPipelineBackend>(
        &mut self,
        backend: &mut B,
        sample: &B::Sample,
        input_pts_us: u64,
        submitted_at: Instant,
        force_keyframe: bool,
        async_timeout_ms: u32,
    ) -> Result<Option<AsyncMftOutput>> {
        if !backend.is_async() {
            if force_keyframe {
                backend.prepare_keyframe();
            }
            backend.process_input(sample)?;
            self.in_flight.push_back((input_pts_us, submitted_at));
            self.drain_ready_events(backend, input_pts_us, submitted_at)?;
            return Ok(self.output_queue.pop_front());
        }

        // 1. Consume all already-pending events non-blockingly so queued outputs & NeedInput tokens
        //    are harvested before deciding whether we need to wait at all.
        self.drain_ready_events(backend, input_pts_us, submitted_at)?;

        let mut submitted = false;
        if self.pending_need_input > 0 {
            self.pending_need_input -= 1;
            if force_keyframe {
                backend.prepare_keyframe();
            }
            backend.process_input(sample)?;
            self.in_flight.push_back((input_pts_us, submitted_at));
            submitted = true;
        }

        // 2. If the MFT has not yet requested input, wait up to `async_timeout_ms` for
        //    `METransformNeedInput`, draining EVERY `METransformHaveOutput` into `output_queue`.
        if !submitted {
            let timeout_ms = async_timeout_ms.max(20);
            let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remain_ms = deadline
                    .saturating_duration_since(now)
                    .as_micros()
                    .div_ceil(1_000)
                    .clamp(1, u128::from(timeout_ms)) as u32;
                let Some(ev) = backend.next_event(remain_ms)? else {
                    continue;
                };
                match ev {
                    AsyncMftEventKind::NeedInput => {
                        if force_keyframe {
                            backend.prepare_keyframe();
                        }
                        backend.process_input(sample)?;
                        self.in_flight.push_back((input_pts_us, submitted_at));
                        submitted = true;
                        break;
                    }
                    AsyncMftEventKind::HaveOutput => {
                        let drained = backend.drain_output()?;
                        self.record_drained_output(drained, input_pts_us, submitted_at);
                    }
                    AsyncMftEventKind::Other(_) => {}
                }
            }
        }

        // 3. Once input is submitted, harvest any immediately available events first. If no output
        //    has been queued yet, wait in a bounded deadline loop (<= ASYNC_MFT_POST_SUBMIT_WAIT_MS)
        //    draining intervening `NeedInput` / `Other` events as they arrive so NVENC Async MFTs
        //    that keep `pending_need_input >= 1` or emit `NeedInput` right before `HaveOutput`
        //    deliver their freshly encoded frame on the SAME call (eliminating 1-frame output stall).
        if submitted {
            self.drain_ready_events(backend, input_pts_us, submitted_at)?;
            if self.output_queue.is_empty() {
                let post_wait_ms = async_timeout_ms.min(ASYNC_MFT_POST_SUBMIT_WAIT_MS);
                if post_wait_ms > 0 {
                    let deadline = Instant::now() + Duration::from_millis(u64::from(post_wait_ms));
                    for _ in 0..MAX_IMMEDIATE_ASYNC_EVENTS_PER_DRAIN {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let remain_ms = deadline
                            .saturating_duration_since(now)
                            .as_micros()
                            .div_ceil(1_000)
                            .clamp(1, u128::from(post_wait_ms))
                            as u32;
                        let Some(ev) = backend.next_event(remain_ms)? else {
                            break;
                        };
                        match ev {
                            AsyncMftEventKind::NeedInput => {
                                self.pending_need_input = self.pending_need_input.saturating_add(1);
                            }
                            AsyncMftEventKind::HaveOutput => {
                                let drained = backend.drain_output()?;
                                self.record_drained_output(drained, input_pts_us, submitted_at);
                                if !self.output_queue.is_empty() {
                                    self.drain_ready_events(backend, input_pts_us, submitted_at)?;
                                    break;
                                }
                            }
                            AsyncMftEventKind::Other(_) => {}
                        }
                    }
                    // Final non-blocking drain in case `HaveOutput` arrived right as the bounded
                    // deadline expired or while handling an intervening `NeedInput`/`Other` event.
                    if self.output_queue.is_empty() {
                        self.drain_ready_events(backend, input_pts_us, submitted_at)?;
                    }
                }
            }
        }

        Ok(self.output_queue.pop_front())
    }
}

/// Bounded pool of persistent CPU input `(Sample, Buffer)` pairs guaranteeing `O(1)` steady-state
/// allocations while NEVER overwriting an in-flight buffer still retained by a pipelined MFT.
#[derive(Debug)]
pub struct PersistentInputRing<S, B> {
    slots: Vec<(S, B, usize)>,
    max_slots: usize,
    alloc_count: usize,
}

impl<S, B> Default for PersistentInputRing<S, B> {
    fn default() -> Self {
        Self::new(MAX_INPUT_SAMPLE_POOL_SLOTS)
    }
}

impl<S, B> PersistentInputRing<S, B> {
    pub fn new(max_slots: usize) -> Self {
        let cap = max_slots.max(1);
        Self {
            slots: Vec::with_capacity(cap.min(4)),
            max_slots: cap,
            alloc_count: 0,
        }
    }

    pub fn alloc_count(&self) -> usize {
        self.alloc_count
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }

    pub fn acquire_or_create<E, F>(
        &mut self,
        required_len: usize,
        is_exclusive: E,
        create: F,
    ) -> Result<(S, B)>
    where
        S: Clone,
        B: Clone,
        E: Fn(&S, &B) -> bool,
        F: FnOnce(usize) -> Result<(S, B)>,
    {
        // 1. Reuse the first exclusively-owned idle slot whose capacity already fits.
        if let Some((sample, buf, _)) = self
            .slots
            .iter()
            .find(|(s, b, cap)| *cap >= required_len && is_exclusive(s, b))
        {
            return Ok((sample.clone(), buf.clone()));
        }
        // 2. Grow an exclusively-owned undersized slot in place rather than leaking extra slots.
        if let Some(pos) = self.slots.iter().position(|(s, b, _)| is_exclusive(s, b)) {
            let (sample, buf) = create(required_len)?;
            self.alloc_count += 1;
            self.slots[pos] = (sample.clone(), buf.clone(), required_len);
            return Ok((sample, buf));
        }
        // 3. All pooled slots are currently retained in-flight by the MFT: allocate a fresh slot
        //    so we NEVER overwrite an in-flight frame's YUV bytes.
        let (sample, buf) = create(required_len)?;
        self.alloc_count += 1;
        if self.slots.len() < self.max_slots {
            self.slots.push((sample.clone(), buf.clone(), required_len));
        }
        Ok((sample, buf))
    }
}

/// Small bounded cache mapping each D3D11 YUV ring texture pointer to a persistent DXGI-backed
/// `(IMFSample, IMFMediaBuffer)` pair so GPU zero-copy encoding performs `O(1)` COM allocations
/// while never mutating timestamps on a sample still retained by the MFT.
#[derive(Debug)]
pub struct PersistentDxgiSampleCache<S, B> {
    entries: Vec<(usize, S, B)>,
    max_entries: usize,
    alloc_count: usize,
}

impl<S, B> Default for PersistentDxgiSampleCache<S, B> {
    fn default() -> Self {
        Self::new(DXGI_INPUT_SAMPLE_CACHE_SLOTS)
    }
}

impl<S, B> PersistentDxgiSampleCache<S, B> {
    pub fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: Vec::with_capacity(cap),
            max_entries: cap,
            alloc_count: 0,
        }
    }

    pub fn alloc_count(&self) -> usize {
        self.alloc_count
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get_or_create<E, F>(
        &mut self,
        tex_key: usize,
        is_exclusive: E,
        create: F,
    ) -> Result<(S, B)>
    where
        S: Clone,
        B: Clone,
        E: Fn(&S, &B) -> bool,
        F: FnOnce() -> Result<(S, B)>,
    {
        if let Some((_, sample, buf)) = self
            .entries
            .iter()
            .find(|(k, s, b)| *k == tex_key && is_exclusive(s, b))
        {
            return Ok((sample.clone(), buf.clone()));
        }
        let (sample, buf) = create()?;
        self.alloc_count += 1;
        if !self.entries.iter().any(|(k, _, _)| *k == tex_key) {
            if self.entries.len() >= self.max_entries {
                self.entries.clear();
            }
            self.entries.push((tex_key, sample.clone(), buf.clone()));
        }
        Ok((sample, buf))
    }
}

/// Bounded persistent output `(IMFSample, IMFMediaBuffer)` pool reused across all `!mft_provides`
/// `ProcessOutput` calls (1 allocation in steady state; grows only on stream-change size increase
/// or if a driver unexpectedly retains a prior output sample).
#[derive(Debug)]
pub struct PersistentOutputSampleCache<S, B> {
    slots: Vec<(S, B, u32)>,
    max_slots: usize,
    alloc_count: usize,
}

impl<S, B> Default for PersistentOutputSampleCache<S, B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S, B> PersistentOutputSampleCache<S, B> {
    pub fn new() -> Self {
        Self {
            slots: Vec::with_capacity(MAX_OUTPUT_SAMPLE_POOL_SLOTS),
            max_slots: MAX_OUTPUT_SAMPLE_POOL_SLOTS,
            alloc_count: 0,
        }
    }

    pub fn alloc_count(&self) -> usize {
        self.alloc_count
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }

    pub fn acquire_or_create<E, F>(
        &mut self,
        required_bytes: u32,
        is_exclusive: E,
        create: F,
    ) -> Result<(S, B)>
    where
        S: Clone,
        B: Clone,
        E: Fn(&S, &B) -> bool,
        F: FnOnce(u32) -> Result<(S, B)>,
    {
        if let Some((sample, buf, _)) = self
            .slots
            .iter()
            .find(|(s, b, cap)| *cap >= required_bytes && is_exclusive(s, b))
        {
            return Ok((sample.clone(), buf.clone()));
        }
        if let Some(pos) = self.slots.iter().position(|(s, b, _)| is_exclusive(s, b)) {
            let (sample, buf) = create(required_bytes)?;
            self.alloc_count += 1;
            self.slots[pos] = (sample.clone(), buf.clone(), required_bytes);
            return Ok((sample, buf));
        }
        let (sample, buf) = create(required_bytes)?;
        self.alloc_count += 1;
        if self.slots.len() < self.max_slots {
            self.slots
                .push((sample.clone(), buf.clone(), required_bytes));
        }
        Ok((sample, buf))
    }
}

/// Ordered Media Foundation encoder enumeration tiers used for lazy activation.
///
/// `Software` (`MFTEnumEx(sw_all)`) invokes Windows 11 AppX/UWP/DCOM codec activation and can
/// stall 20–35 seconds under `LocalSystem` service contexts. Lazy tiering ensures `Software`
/// is NEVER enumerated unless every hardware tier fails.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MftEnumTier {
    SameAdapterHardware,
    AnyAdapterHardware,
    Software,
}

impl MftEnumTier {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn is_hardware(self) -> bool {
        !matches!(self, Self::Software)
    }
}

/// Returns the ordered MFT enumeration tiers to try lazily.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mft_enum_tiers(has_preferred_adapter: bool) -> &'static [MftEnumTier] {
    if has_preferred_adapter {
        &[
            MftEnumTier::SameAdapterHardware,
            MftEnumTier::AnyAdapterHardware,
            MftEnumTier::Software,
        ]
    } else {
        &[MftEnumTier::AnyAdapterHardware, MftEnumTier::Software]
    }
}

/// Outcome of lazy tiered MFT selection.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum MftLazyOpenError<E> {
    Cancelled,
    NoCandidates,
    Failed(E),
}

/// Lazily enumerates and attempts MFT encoder candidates one tier at a time, deduplicating
/// candidate IDs across tiers, checking `is_cancelled()` before each tier and candidate, and
/// returning immediately upon the first successful activation/configuration so later tiers
/// (especially `MftEnumTier::Software`) are never enumerated once hardware succeeds.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn try_open_mft_tiers_lazy<Id, Cand, Out, E, EnumFn, OpenFn, CancelFn>(
    tiers: &[MftEnumTier],
    mut enumerate_tier: EnumFn,
    mut open_candidate: OpenFn,
    mut is_cancelled: CancelFn,
) -> std::result::Result<(Out, MftEnumTier), MftLazyOpenError<E>>
where
    Id: PartialEq,
    EnumFn: FnMut(MftEnumTier) -> Vec<(Option<Id>, Cand)>,
    OpenFn: FnMut(MftEnumTier, Cand) -> std::result::Result<Out, E>,
    CancelFn: FnMut() -> bool,
{
    let mut seen_ids: Vec<(Id, bool)> = Vec::new();
    let mut last_err: Option<E> = None;

    for &tier in tiers {
        if is_cancelled() {
            return Err(MftLazyOpenError::Cancelled);
        }
        let is_hw = tier.is_hardware();
        let candidates = enumerate_tier(tier);
        for (id_opt, cand) in candidates {
            if is_cancelled() {
                return Err(MftLazyOpenError::Cancelled);
            }
            if let Some(id) = id_opt {
                if seen_ids.iter().any(|(g, hw)| g == &id && *hw == is_hw) {
                    continue;
                }
                seen_ids.push((id, is_hw));
            }
            match open_candidate(tier, cand) {
                Ok(out) => return Ok((out, tier)),
                Err(err) => last_err = Some(err),
            }
        }
    }

    if let Some(err) = last_err {
        Err(MftLazyOpenError::Failed(err))
    } else {
        Err(MftLazyOpenError::NoCandidates)
    }
}

/// Cache key identifying a discovered hardware Media Foundation encoder MFT.
///
/// Keyed by `(adapter_luid, codec, is_ten_bit)` so multi-GPU hosts, HEVC vs H.264, and 10-bit
/// P010 HDR vs 8-bit NV12 SDR keep independent entries (preventing a 10-bit rejection on an
/// 8-bit-only GPU encoder from invalidating the warm 8-bit cache entry).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HwMftCacheKey {
    pub(crate) adapter_luid: Option<u64>,
    pub(crate) codec: VideoCodec,
    pub(crate) is_ten_bit: bool,
}

/// Cached hardware MFT CLSID metadata (plain value type — never holds COM pointers across threads).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CachedHwMftEntry<Id> {
    pub(crate) clsid: Id,
    pub(crate) tier: MftEnumTier,
    pub(crate) expect_dxgi_zero_copy: bool,
}

/// Records whether an MFT open used the cached CLSID fast-path or fell back to tiered enumeration.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MftCacheOutcome {
    Hit,
    Miss,
    InvalidatedFallback,
}

/// Classifies a cached hardware MFT fast-path open failure so drivers that require `IMFActivate`
/// metadata are not re-cached for bare `CoCreateInstance`, while transient/configure failures
/// simply invalidate the entry and fall back cleanly.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CachedOpenFailure {
    DirectCreateUnsupported,
    ConfigureOrTransient,
}

/// Process-local cache of discovered hardware MFT CLSIDs keyed by `(adapter_luid, codec, is_ten_bit)`.
///
/// Eliminates the ~400ms `MFTEnum2` driver enumeration stall on every DRS resolution switch and
/// portrait/landscape rotation while remaining 100% `Send + Sync` (stores only `Copy` CLSIDs,
/// never COM `IMFActivate`/`IMFTransform` pointers).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug)]
pub(crate) struct HwMftClsidCache<Id: Copy + Eq> {
    entries: Vec<(HwMftCacheKey, CachedHwMftEntry<Id>)>,
    direct_activate_blocked: Vec<Id>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<Id: Copy + Eq> HwMftClsidCache<Id> {
    const MAX_ENTRIES: usize = 32;

    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
            direct_activate_blocked: Vec::new(),
        }
    }

    pub(crate) fn get(&self, key: HwMftCacheKey) -> Option<CachedHwMftEntry<Id>> {
        self.entries
            .iter()
            .find_map(|(k, v)| (*k == key).then_some(*v))
    }

    pub(crate) fn insert(&mut self, key: HwMftCacheKey, entry: CachedHwMftEntry<Id>) {
        if !entry.tier.is_hardware() || self.direct_activate_blocked.contains(&entry.clsid) {
            return;
        }
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            *existing = entry;
            return;
        }
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push((key, entry));
    }

    pub(crate) fn invalidate(&mut self, key: HwMftCacheKey) -> Option<CachedHwMftEntry<Id>> {
        self.entries
            .iter()
            .position(|(k, _)| *k == key)
            .map(|idx| self.entries.remove(idx).1)
    }

    pub(crate) fn mark_direct_activate_unsupported(&mut self, clsid: Id) {
        self.entries.retain(|(_, entry)| entry.clsid != clsid);
        if !self.direct_activate_blocked.contains(&clsid) {
            if self.direct_activate_blocked.len() >= Self::MAX_ENTRIES {
                self.direct_activate_blocked.remove(0);
            }
            self.direct_activate_blocked.push(clsid);
        }
    }
}

/// Cached MTA-safe hardware `IMFActivate` entry used when a GPU driver's hardware MFT does not
/// support bare `CoCreateInstance(&clsid)` (e.g. NVIDIA NVENC proxy/MF-registered hardware MFTs
/// returning `REGDB_E_CLASSNOTREG`), preventing repeated 400ms+ `MFTEnum2` stalls on every
/// rotation/DRS encoder recreation.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedHwActivateEntry<Act> {
    pub(crate) activate: Act,
    pub(crate) tier: MftEnumTier,
    pub(crate) expect_dxgi_zero_copy: bool,
}

/// Process-local cache of MTA-pinned hardware `IMFActivate` factories keyed by
/// `(adapter_luid, codec, is_ten_bit)`.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug)]
pub(crate) struct HwMftActivateCache<Act: Clone> {
    entries: Vec<(HwMftCacheKey, CachedHwActivateEntry<Act>)>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<Act: Clone> HwMftActivateCache<Act> {
    const MAX_ENTRIES: usize = 32;

    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn get(&self, key: HwMftCacheKey) -> Option<CachedHwActivateEntry<Act>> {
        self.entries
            .iter()
            .find_map(|(k, v)| (*k == key).then(|| v.clone()))
    }

    pub(crate) fn insert(&mut self, key: HwMftCacheKey, entry: CachedHwActivateEntry<Act>) {
        if !entry.tier.is_hardware() {
            return;
        }
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            *existing = entry;
            return;
        }
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push((key, entry));
    }

    pub(crate) fn invalidate(&mut self, key: HwMftCacheKey) -> Option<CachedHwActivateEntry<Act>> {
        self.entries
            .iter()
            .position(|(k, _)| *k == key)
            .map(|idx| self.entries.remove(idx).1)
    }
}

/// Attempts cached hardware MFT open via CLSID (`CoCreateInstance`) first, then cached MTA
/// `IMFActivate` factory (eliminating repeated `MFTEnum2` stalls on drivers where bare
/// `CoCreateInstance` returns `REGDB_E_CLASSNOTREG`), falling back seamlessly to lazy tiered
/// enumeration when both caches miss or invalidate.
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_open_mft_with_clsid_or_activate_cache<
    Id,
    Act,
    Out,
    E,
    OpenCachedClsidFn,
    OpenCachedActFn,
    EnumFn,
    OpenCandFn,
    CancelFn,
>(
    clsid_cache: &Mutex<HwMftClsidCache<Id>>,
    activate_cache: &Mutex<HwMftActivateCache<Act>>,
    key: HwMftCacheKey,
    tiers: &[MftEnumTier],
    mut open_cached_clsid: OpenCachedClsidFn,
    mut open_cached_activate: OpenCachedActFn,
    mut enumerate_tier: EnumFn,
    mut open_candidate: OpenCandFn,
    mut is_cancelled: CancelFn,
) -> std::result::Result<(Out, MftEnumTier, MftCacheOutcome), MftLazyOpenError<E>>
where
    Id: Copy + Eq,
    Act: Clone,
    OpenCachedClsidFn: FnMut(CachedHwMftEntry<Id>) -> std::result::Result<Out, CachedOpenFailure>,
    OpenCachedActFn: FnMut(&CachedHwActivateEntry<Act>) -> std::result::Result<Out, E>,
    EnumFn: FnMut(MftEnumTier) -> Vec<(Option<Id>, Act)>,
    OpenCandFn: FnMut(MftEnumTier, &Act) -> std::result::Result<(Out, bool), E>,
    CancelFn: FnMut() -> bool,
{
    if is_cancelled() {
        return Err(MftLazyOpenError::Cancelled);
    }

    let mut cache_outcome = MftCacheOutcome::Miss;
    let cached_clsid = clsid_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key);
    let mut skip_activate_cache = false;
    if let Some(entry) = cached_clsid {
        match open_cached_clsid(entry) {
            Ok(out) => return Ok((out, entry.tier, MftCacheOutcome::Hit)),
            Err(CachedOpenFailure::DirectCreateUnsupported) => {
                clsid_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_direct_activate_unsupported(entry.clsid);
                cache_outcome = MftCacheOutcome::InvalidatedFallback;
            }
            Err(CachedOpenFailure::ConfigureOrTransient) => {
                clsid_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .invalidate(key);
                activate_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .invalidate(key);
                cache_outcome = MftCacheOutcome::InvalidatedFallback;
                skip_activate_cache = true;
            }
        }
    }

    if !skip_activate_cache {
        let cached_act = activate_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key);
        if let Some(entry) = cached_act {
            match open_cached_activate(&entry) {
                Ok(out) => return Ok((out, entry.tier, MftCacheOutcome::Hit)),
                Err(_) => {
                    activate_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .invalidate(key);
                    cache_outcome = MftCacheOutcome::InvalidatedFallback;
                }
            }
        }
    }

    let ((out, winning_clsid, winning_act, expect_dxgi_zero_copy), tier) = try_open_mft_tiers_lazy(
        tiers,
        |tier| {
            enumerate_tier(tier)
                .into_iter()
                .map(|(id_opt, act)| (id_opt, (id_opt, act)))
                .collect()
        },
        |tier, (id_opt, act)| open_candidate(tier, &act).map(|(out, zc)| (out, id_opt, act, zc)),
        is_cancelled,
    )?;

    if tier.is_hardware() {
        if let Some(clsid) = winning_clsid {
            clsid_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    key,
                    CachedHwMftEntry {
                        clsid,
                        tier,
                        expect_dxgi_zero_copy,
                    },
                );
        }
        activate_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key,
                CachedHwActivateEntry {
                    activate: winning_act,
                    tier,
                    expect_dxgi_zero_copy,
                },
            );
    }

    Ok((out, tier, cache_outcome))
}

/// Attempts to open a hardware MFT directly from `cache` before paying the ~400ms tiered
/// `MFTEnum2`/`MFTEnumEx` enumeration cost.
///
/// On cached open failure, invalidates the stale entry (and blocks direct-create re-caching when
/// the driver does not support bare `CoCreateInstance`) and falls back seamlessly to the full
/// `SameAdapterHardware -> AnyAdapterHardware -> Software` lazy tiered enumeration.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_open_mft_with_cache<
    Id,
    Cand,
    Out,
    E,
    OpenCachedFn,
    EnumFn,
    OpenCandFn,
    CancelFn,
>(
    cache: &Mutex<HwMftClsidCache<Id>>,
    key: HwMftCacheKey,
    tiers: &[MftEnumTier],
    mut open_cached: OpenCachedFn,
    mut enumerate_tier: EnumFn,
    mut open_candidate: OpenCandFn,
    mut is_cancelled: CancelFn,
) -> std::result::Result<(Out, MftEnumTier, MftCacheOutcome), MftLazyOpenError<E>>
where
    Id: Copy + Eq,
    OpenCachedFn: FnMut(CachedHwMftEntry<Id>) -> std::result::Result<Out, CachedOpenFailure>,
    EnumFn: FnMut(MftEnumTier) -> Vec<(Option<Id>, Cand)>,
    OpenCandFn: FnMut(MftEnumTier, Cand) -> std::result::Result<(Out, bool), E>,
    CancelFn: FnMut() -> bool,
{
    if is_cancelled() {
        return Err(MftLazyOpenError::Cancelled);
    }

    let cached_entry = cache.lock().unwrap_or_else(|e| e.into_inner()).get(key);
    let mut cache_outcome = MftCacheOutcome::Miss;
    if let Some(entry) = cached_entry {
        match open_cached(entry) {
            Ok(out) => return Ok((out, entry.tier, MftCacheOutcome::Hit)),
            Err(CachedOpenFailure::DirectCreateUnsupported) => {
                cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_direct_activate_unsupported(entry.clsid);
                cache_outcome = MftCacheOutcome::InvalidatedFallback;
            }
            Err(CachedOpenFailure::ConfigureOrTransient) => {
                cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .invalidate(key);
                cache_outcome = MftCacheOutcome::InvalidatedFallback;
            }
        }
    }

    let ((out, winning_clsid, expect_dxgi_zero_copy), tier) = try_open_mft_tiers_lazy(
        tiers,
        |tier| {
            enumerate_tier(tier)
                .into_iter()
                .map(|(id_opt, cand)| (id_opt, (id_opt, cand)))
                .collect()
        },
        |tier, (id_opt, cand)| open_candidate(tier, cand).map(|(out, zc)| (out, id_opt, zc)),
        is_cancelled,
    )?;

    if tier.is_hardware()
        && let Some(clsid) = winning_clsid
    {
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            key,
            CachedHwMftEntry {
                clsid,
                tier,
                expect_dxgi_zero_copy,
            },
        );
    }

    Ok((out, tier, cache_outcome))
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{
        AsyncMftEventKind, AsyncMftOutput, AsyncMftPipelineState, CachedOpenFailure,
        HwMftActivateCache, HwMftCacheKey, HwMftClsidCache, MftCacheOutcome, MftEnumTier,
        MftLazyOpenError, MftPipelineBackend, PersistentDxgiSampleCache, PersistentInputRing,
        PersistentOutputSampleCache, make_video_header, mft_enum_tiers, try_open_mft_tiers_lazy,
        try_open_mft_with_clsid_or_activate_cache, vui_descriptor_for_profile,
    };
    use crate::capture::gpu_yuv::win32::{GpuYuvConverter, create_d3d11_device};
    use crate::capture::gpu_yuv::{CaptureColorProfile, resolve_capture_color_profile};
    use crate::capture::{CaptureBackendStatus, VideoColorMode};
    use anyhow::{Context, Result, anyhow};
    use bytes::Bytes;
    use std::mem::ManuallyDrop;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use vela_protocol::VideoCodec;
    use windows::Graphics::Capture::GraphicsCaptureSession;
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CloseHandle, E_NOINTERFACE, HANDLE, REGDB_E_CLASSNOTREG,
        WAIT_OBJECT_0,
    };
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
        CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonLowLatency,
        CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
        CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
        CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoGradualIntraRefresh,
        CODECAPI_AVEncVideoLTRBufferControl, CODECAPI_AVEncVideoMaxNumRefFrame,
        CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP, CODECAPI_AVLowLatencyMode, ICodecAPI,
        IMFActivate, IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFAttributes,
        IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEvent, IMFMediaEventGenerator, IMFMediaType,
        IMFSample, IMFShutdown, IMFTransform, METransformHaveOutput, METransformNeedInput,
        MF_E_BUFFERTOOSMALL, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
        MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
        MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
        MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
        MFASYNC_CALLBACK_QUEUE_STANDARD, MFCreateAttributes, MFCreateDXGIDeviceManager,
        MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
        MFMediaType_Video, MFNominalRange_0_255, MFNominalRange_16_235, MFSTARTUP_NOSOCKET,
        MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute,
        MFTEnum2, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
        MFVideoFormat_P010, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
        MFVideoPrimaries_BT2020, MFVideoTransFunc_709, MFVideoTransFunc_2084,
        MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10,
        eAVEncCommonRateControlMode_CBR, eAVEncH265VProfile_Main_420_10,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoIncrementMTAUsage,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{GUID, Interface, PCWSTR};
    use windows_core::{IUnknown, Ref, implement};

    #[inline]
    fn com_refcount<T: Interface>(obj: &T) -> u32 {
        unsafe {
            let vtbl = obj.assume_vtable::<IUnknown>();
            let raw = obj.as_raw();
            let _ = (vtbl.AddRef)(raw);
            (vtbl.Release)(raw)
        }
    }

    /// Returns `true` when our sample pool is the sole external owner of `(sample, buf)`
    /// (`sample` refcount == 1 held by pool, `buf` refcount == 2 held by pool + `sample.AddBuffer`).
    #[inline]
    fn is_mf_sample_pair_exclusive(sample: &IMFSample, buf: &IMFMediaBuffer) -> bool {
        com_refcount(sample) == 1 && com_refcount(buf) == 2
    }

    #[inline]
    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    /// Initializes the process-global Media Foundation platform exactly once and pins the
    /// process-wide COM Multi-Threaded Apartment (MTA) via `CoIncrementMTAUsage()`.
    ///
    /// Repeated per-pipeline `MFStartup`/`MFShutdown` cycles — or dropping the process COM MTA
    /// refcount to 0 when transient capture/audio/AX threads call `CoUninitialize()` — race with
    /// NVIDIA/AMD/Intel Async MFT background work-queue threads and cause `0xC0000005`
    /// (`ntdll.dll!RtlEnterCriticalSection`) access violations on rapid capture restarts. Pinning
    /// both the COM MTA and Media Foundation for the process lifetime while explicitly shutting
    /// down each MFT via `IMFShutdown::Shutdown()` eliminates that race.
    pub(crate) fn ensure_mf_platform_started() -> Result<()> {
        static MF_PLATFORM_INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        match MF_PLATFORM_INIT.get_or_init(|| {
            // Intentionally keep the MTA usage cookie alive until process exit so `CoUninitialize`
            // on worker threads never tears down the process MTA beneath active MF work queues.
            let _ = unsafe { CoIncrementMTAUsage() };
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| format!("{e:#}"))
        }) {
            Ok(()) => Ok(()),
            Err(msg) => Err(anyhow!("MFStartup failed: {msg}")),
        }
    }

    struct SendAsyncResult(IMFAsyncResult);
    unsafe impl Send for SendAsyncResult {}

    struct AsyncEventSignal {
        event_raw: isize,
        closed: AtomicBool,
        pending: Mutex<Option<SendAsyncResult>>,
    }

    impl AsyncEventSignal {
        fn new() -> Result<Arc<Self>> {
            let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .context("CreateEventW failed for Async MFT event waiter")?;
            Ok(Arc::new(Self {
                event_raw: handle.0 as isize,
                closed: AtomicBool::new(false),
                pending: Mutex::new(None),
            }))
        }

        fn handle(&self) -> HANDLE {
            HANDLE(self.event_raw as *mut core::ffi::c_void)
        }

        fn deliver(&self, result: IMFAsyncResult) {
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            if let Ok(mut guard) = self.pending.lock()
                && !self.closed.load(Ordering::Acquire)
            {
                *guard = Some(SendAsyncResult(result));
            }
            if !self.closed.load(Ordering::Acquire) {
                unsafe {
                    let _ = SetEvent(self.handle());
                }
            }
        }

        fn close(&self) {
            self.closed.store(true, Ordering::Release);
            if let Ok(mut guard) = self.pending.lock() {
                *guard = None;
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

        pub(crate) fn close(&mut self) {
            self.signal.close();
            self.in_flight = false;
        }

        pub(crate) fn next_event(&mut self, timeout_ms: u32) -> Result<Option<IMFMediaEvent>> {
            self.arm_if_needed()?;
            if let Some(res) = self.signal.take_pending() {
                self.in_flight = false;
                let ev = unsafe { self.ev_gen.EndGetEvent(&res) }
                    .context("IMFMediaEventGenerator::EndGetEvent failed")?;
                return Ok(Some(ev));
            }
            if timeout_ms == 0 {
                let wait = unsafe { WaitForSingleObject(self.signal.handle(), 0) };
                if wait == WAIT_OBJECT_0
                    && let Some(res) = self.signal.take_pending()
                {
                    self.in_flight = false;
                    let ev = unsafe { self.ev_gen.EndGetEvent(&res) }
                        .context("IMFMediaEventGenerator::EndGetEvent failed")?;
                    return Ok(Some(ev));
                }
                return Ok(None);
            }

            let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
            loop {
                let remain_us = deadline
                    .saturating_duration_since(Instant::now())
                    .as_micros();
                let remain_ms = if remain_us == 0 {
                    0
                } else {
                    remain_us.div_ceil(1_000).min(u128::from(timeout_ms)) as u32
                };
                let wait = unsafe { WaitForSingleObject(self.signal.handle(), remain_ms) };
                if let Some(res) = self.signal.take_pending() {
                    self.in_flight = false;
                    let ev = unsafe { self.ev_gen.EndGetEvent(&res) }
                        .context("IMFMediaEventGenerator::EndGetEvent failed")?;
                    return Ok(Some(ev));
                }
                if wait != WAIT_OBJECT_0 || Instant::now() >= deadline {
                    return Ok(None);
                }
            }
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

    /// Enumerates Media Foundation encoder MFT candidates strictly for ONE tier so hardware
    /// sessions never pay the Windows 11 AppX/DCOM `MFTEnumEx(sw_all)` stall unless all hardware
    /// tiers actually fail.
    pub(crate) fn enumerate_video_encoder_tier(
        codec: VideoCodec,
        preferred_adapter_luid: Option<u64>,
        tier: MftEnumTier,
    ) -> Vec<(Option<GUID>, IMFActivate)> {
        let subtype: GUID = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        // Single combined hardware MFT query (async + sync) avoids running `MFTEnum2` twice
        // per tier (halving cold-start enumeration time from ~445ms to ~220ms on NVENC/AMF/QSV).
        let hw_all = MFT_ENUM_FLAG(
            MFT_ENUM_FLAG_HARDWARE.0
                | MFT_ENUM_FLAG_ASYNCMFT.0
                | MFT_ENUM_FLAG_SYNCMFT.0
                | MFT_ENUM_FLAG_SORTANDFILTER.0,
        );
        let sw_all = MFT_ENUM_FLAG(
            MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        );

        let mut raw_activates: Vec<IMFActivate> = Vec::new();
        match tier {
            MftEnumTier::SameAdapterHardware => {
                if let Some(luid) = preferred_adapter_luid {
                    let mut attrs_opt: Option<IMFAttributes> = None;
                    if unsafe { MFCreateAttributes(&mut attrs_opt, 1) }.is_ok()
                        && let Some(attrs) = attrs_opt
                        && unsafe { attrs.SetUINT64(&MFT_ENUM_ADAPTER_LUID, luid) }.is_ok()
                    {
                        raw_activates.extend(collect_mft_activates(
                            &out_info,
                            hw_all,
                            Some(&attrs),
                        ));
                    }
                }
            }
            MftEnumTier::AnyAdapterHardware => {
                raw_activates.extend(collect_mft_activates(&out_info, hw_all, None));
            }
            MftEnumTier::Software => {
                raw_activates.extend(collect_mft_activates(&out_info, sw_all, None));
            }
        }

        let mut out: Vec<(Option<GUID>, IMFActivate)> = Vec::with_capacity(raw_activates.len());
        let mut seen: Vec<GUID> = Vec::new();
        for act in raw_activates {
            let clsid = unsafe { act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }.ok();
            if let Some(id) = clsid {
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
            }
            out.push((clsid, act));
        }
        out
    }

    struct OpenedMftCandidate {
        mft: IMFTransform,
        is_hw: bool,
        is_async: bool,
        dxgi_zero_copy: bool,
    }

    /// Process-lifetime MTA-safe `IMFActivate` handle.
    ///
    /// SAFETY: `ensure_mf_platform_started()` pins the process-wide COM Multi-Threaded Apartment
    /// via `CoIncrementMTAUsage()` for the entire lifetime of the process, and all capture threads
    /// initialize `COINIT_MULTITHREADED`. Every `ActivateObject` call is immediately followed by
    /// `DetachObject()` so each open creates an independent `IMFTransform` instance.
    #[derive(Clone)]
    struct SendMftActivate(IMFActivate);
    unsafe impl Send for SendMftActivate {}
    unsafe impl Sync for SendMftActivate {}

    fn hw_mft_clsid_cache() -> &'static Mutex<HwMftClsidCache<GUID>> {
        static CACHE: OnceLock<Mutex<HwMftClsidCache<GUID>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HwMftClsidCache::new()))
    }

    fn hw_mft_activate_cache() -> &'static Mutex<HwMftActivateCache<SendMftActivate>> {
        static CACHE: OnceLock<Mutex<HwMftActivateCache<SendMftActivate>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HwMftActivateCache::new()))
    }

    #[allow(clippy::too_many_arguments)]
    fn open_configured_encoder_mft_cached(
        tiers: &[MftEnumTier],
        adapter_luid: Option<u64>,
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        codec: VideoCodec,
        color_profile: CaptureColorProfile,
        is_wan: bool,
        is_cancelled: impl FnMut() -> bool,
        enum_ms: &std::cell::Cell<u64>,
        activate_ms: &std::cell::Cell<u64>,
        cfg_ms: &std::cell::Cell<u64>,
    ) -> std::result::Result<
        (OpenedMftCandidate, MftEnumTier, MftCacheOutcome),
        MftLazyOpenError<anyhow::Error>,
    > {
        let cache_key = HwMftCacheKey {
            adapter_luid,
            codec,
            is_ten_bit: color_profile.is_ten_bit(),
        };
        try_open_mft_with_clsid_or_activate_cache(
            hw_mft_clsid_cache(),
            hw_mft_activate_cache(),
            cache_key,
            tiers,
            |entry| {
                let act_t0 = Instant::now();
                let mft_res: windows_core::Result<IMFTransform> =
                    unsafe { CoCreateInstance(&entry.clsid, None, CLSCTX_INPROC_SERVER) };
                activate_ms.set(
                    activate_ms
                        .get()
                        .saturating_add(act_t0.elapsed().as_millis() as u64),
                );
                let mft_try = match mft_res {
                    Ok(mft) => mft,
                    Err(err) => {
                        let code = err.code();
                        tracing::debug!(
                            "[vela-win-capture] cached HW MFT CoCreateInstance failed (codec={codec:?} profile={} hr=0x{:08x}); trying cached IMFActivate / tiered enum",
                            color_profile.label(),
                            code.0 as u32,
                        );
                        if code == REGDB_E_CLASSNOTREG
                            || code == CLASS_E_CLASSNOTAVAILABLE
                            || code == E_NOINTERFACE
                        {
                            return Err(CachedOpenFailure::DirectCreateUnsupported);
                        }
                        return Err(CachedOpenFailure::ConfigureOrTransient);
                    }
                };
                let cfg_t0 = Instant::now();
                let cfg_res = configure_mft(
                    &mft_try,
                    dxgi_manager,
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    codec,
                    color_profile,
                    is_wan,
                );
                cfg_ms.set(
                    cfg_ms
                        .get()
                        .saturating_add(cfg_t0.elapsed().as_millis() as u64),
                );
                match cfg_res {
                    Ok((is_async, zc)) => {
                        if entry.expect_dxgi_zero_copy && dxgi_manager.is_some() && !zc {
                            shutdown_mft_cleanly(&mft_try);
                            tracing::debug!(
                                "[vela-win-capture] cached HW MFT lost DXGI zero-copy without IMFActivate (codec={codec:?} profile={}); trying cached IMFActivate",
                                color_profile.label(),
                            );
                            return Err(CachedOpenFailure::DirectCreateUnsupported);
                        }
                        Ok(OpenedMftCandidate {
                            mft: mft_try,
                            is_hw: entry.tier.is_hardware(),
                            is_async,
                            dxgi_zero_copy: zc,
                        })
                    }
                    Err(err) => {
                        shutdown_mft_cleanly(&mft_try);
                        tracing::debug!(
                            "[vela-win-capture] cached HW MFT configure_mft failed (codec={codec:?} profile={} err={err:#}); invalidating cache and falling back to tiered enum",
                            color_profile.label(),
                        );
                        Err(CachedOpenFailure::ConfigureOrTransient)
                    }
                }
            },
            |entry| {
                let act_t0 = Instant::now();
                let act_res = unsafe { entry.activate.0.ActivateObject::<IMFTransform>() };
                let _ = unsafe { entry.activate.0.DetachObject() };
                activate_ms.set(
                    activate_ms
                        .get()
                        .saturating_add(act_t0.elapsed().as_millis() as u64),
                );
                let mft_try = act_res.map_err(anyhow::Error::from)?;
                let cfg_t0 = Instant::now();
                let cfg_res = configure_mft(
                    &mft_try,
                    dxgi_manager,
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    codec,
                    color_profile,
                    is_wan,
                );
                cfg_ms.set(
                    cfg_ms
                        .get()
                        .saturating_add(cfg_t0.elapsed().as_millis() as u64),
                );
                match cfg_res {
                    Ok((is_async, zc)) => {
                        if entry.expect_dxgi_zero_copy && dxgi_manager.is_some() && !zc {
                            shutdown_mft_cleanly(&mft_try);
                            anyhow::bail!("cached IMFActivate lost DXGI zero-copy");
                        }
                        Ok(OpenedMftCandidate {
                            mft: mft_try,
                            is_hw: entry.tier.is_hardware(),
                            is_async,
                            dxgi_zero_copy: zc,
                        })
                    }
                    Err(err) => {
                        shutdown_mft_cleanly(&mft_try);
                        Err(err)
                    }
                }
            },
            |tier| {
                let t0 = Instant::now();
                let cands = enumerate_video_encoder_tier(codec, adapter_luid, tier)
                    .into_iter()
                    .map(|(id, act)| (id, SendMftActivate(act)))
                    .collect();
                enum_ms.set(
                    enum_ms
                        .get()
                        .saturating_add(t0.elapsed().as_millis() as u64),
                );
                cands
            },
            |tier, act| {
                let act_t0 = Instant::now();
                let act_res = unsafe { act.0.ActivateObject::<IMFTransform>() };
                let _ = unsafe { act.0.DetachObject() };
                activate_ms.set(
                    activate_ms
                        .get()
                        .saturating_add(act_t0.elapsed().as_millis() as u64),
                );
                let mft_try = act_res.map_err(anyhow::Error::from)?;
                let cfg_t0 = Instant::now();
                let cfg_res = configure_mft(
                    &mft_try,
                    dxgi_manager,
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    codec,
                    color_profile,
                    is_wan,
                );
                cfg_ms.set(
                    cfg_ms
                        .get()
                        .saturating_add(cfg_t0.elapsed().as_millis() as u64),
                );
                match cfg_res {
                    Ok((is_async, zc)) => Ok((
                        OpenedMftCandidate {
                            mft: mft_try,
                            is_hw: tier.is_hardware(),
                            is_async,
                            dxgi_zero_copy: zc,
                        },
                        zc,
                    )),
                    Err(e) => {
                        shutdown_mft_cleanly(&mft_try);
                        tracing::debug!(
                            "[vela-win-capture] candidate {codec:?} (profile={} tier={tier:?}) configure_mft failed ({e:#}); trying next candidate",
                            color_profile.label()
                        );
                        Err(e)
                    }
                }
            },
            is_cancelled,
        )
    }

    pub(crate) fn find_video_encoder_mft(codec: VideoCodec) -> Result<(IMFTransform, bool)> {
        match try_open_mft_tiers_lazy(
            mft_enum_tiers(false),
            |tier| enumerate_video_encoder_tier(codec, None, tier),
            |tier, act| {
                unsafe { act.ActivateObject::<IMFTransform>() }
                    .map(|mft| (mft, tier.is_hardware()))
                    .map_err(anyhow::Error::from)
            },
            || false,
        ) {
            Ok((res, _)) => Ok(res),
            Err(MftLazyOpenError::Cancelled) => {
                anyhow::bail!(
                    "cancelled while searching Media Foundation encoder MFT for {codec:?}"
                )
            }
            Err(MftLazyOpenError::NoCandidates | MftLazyOpenError::Failed(_)) => {
                anyhow::bail!("no Media Foundation encoder MFT found for {codec:?}")
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct CodecApiApplyMask {
        low_latency: super::LowLatencyApiKind,
        quality_vs_speed: bool,
        rate_control: bool,
        mean_bitrate: bool,
        max_bitrate: bool,
        buffer_size: bool,
        bframes: bool,
        max_ref_count: u32,
        ltr_buffer_control: bool,
        gradual_intra_refresh: bool,
        min_qp: bool,
        max_qp: bool,
        gop_frames_applied: Option<u32>,
    }

    impl CodecApiApplyMask {
        fn accepted_count(self) -> u8 {
            u8::from(self.low_latency.is_enabled())
                + u8::from(self.quality_vs_speed)
                + u8::from(self.rate_control)
                + u8::from(self.mean_bitrate)
                + u8::from(self.max_bitrate)
                + u8::from(self.buffer_size)
                + u8::from(self.bframes)
                + u8::from(self.max_ref_count > 0)
                + u8::from(self.gop_frames_applied.is_some())
        }
    }

    fn apply_codec_api_defaults(
        mft: &IMFTransform,
        fps: u32,
        bitrate_bps: u32,
        is_wan: bool,
    ) -> CodecApiApplyMask {
        let Ok(codec_api) = mft.cast::<ICodecAPI>() else {
            return CodecApiApplyMask::default();
        };
        let quality_plan = super::plan_mf_quality_tuning(fps, is_wan);
        unsafe {
            let v_low_lat = VARIANT::from(true);
            let low_latency = super::apply_low_latency_with_fallback(
                || {
                    codec_api
                        .SetValue(&CODECAPI_AVEncCommonLowLatency, &v_low_lat)
                        .is_ok()
                },
                || {
                    codec_api
                        .SetValue(&CODECAPI_AVLowLatencyMode, &v_low_lat)
                        .is_ok()
                        || codec_api
                            .SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))
                            .is_ok()
                },
            );

            // Quality-weighted low-latency preset (58/100 -> NVENC P4 class) for crisp 3D game
            // texture retention while staying low-latency without multi-pass/lookahead stalls.
            let v_qvs = VARIANT::from(super::MF_ENCODER_QUALITY_VS_SPEED);
            let quality_vs_speed = codec_api
                .SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &v_qvs)
                .is_ok();

            let v_rc = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
            let rate_control = codec_api
                .SetValue(&CODECAPI_AVEncCommonRateControlMode, &v_rc)
                .is_ok();

            let (mean_bps, max_bps, vbv_bytes) =
                super::compute_mf_vbv_caps_for_path(bitrate_bps, is_wan);
            let v_br = VARIANT::from(mean_bps);
            let mean_bitrate = codec_api
                .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v_br)
                .is_ok();
            let v_max_br = VARIANT::from(max_bps);
            let max_bitrate = codec_api
                .SetValue(&CODECAPI_AVEncCommonMaxBitRate, &v_max_br)
                .is_ok();
            let v_vbv = VARIANT::from(vbv_bytes);
            let buffer_size = codec_api
                .SetValue(&CODECAPI_AVEncCommonBufferSize, &v_vbv)
                .is_ok();

            let v_bframes = VARIANT::from(0u32);
            let bframes = codec_api
                .SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &v_bframes)
                .is_ok();

            // Lift MaxNumRefFrame from 1 -> 4 (enabling multi-ref / LTR efficiency on static
            // scrolling UI & desktop text), cleanly falling back to 1 when a driver rejects 4.
            let max_ref_count = super::apply_max_ref_with_fallback(
                quality_plan.preferred_max_ref,
                quality_plan.fallback_max_ref,
                |n| {
                    let v = VARIANT::from(n);
                    codec_api
                        .SetValue(&CODECAPI_AVEncVideoMaxNumRefFrame, &v)
                        .is_ok()
                },
            )
            .unwrap_or(0);

            // Set GOP BEFORE optional LTR/GIR properties and cascade gracefully down supported
            // driver caps when an MFT rejects a large 30s WAN GOP (e.g. 1800/3600 -> 600/300/255)
            // instead of silently falling back to the MFT's built-in 1-second IDR default.
            let gop_frames = super::compute_mf_gop_frames(fps, is_wan);
            let gop_frames_applied = super::apply_gop_with_fallback(gop_frames, |candidate| {
                let v_gop = VARIANT::from(candidate);
                codec_api
                    .SetValue(&CODECAPI_AVEncMPVGOPSize, &v_gop)
                    .is_ok()
            });

            // Optional LTR buffer control (fail-soft: many consumer MFTs/drivers decline LTR).
            let v_ltr = VARIANT::from(quality_plan.ltr_buffer_control);
            let ltr_buffer_control = codec_api
                .SetValue(&CODECAPI_AVEncVideoLTRBufferControl, &v_ltr)
                .is_ok();

            // Optional Gradual Intra-Refresh on WAN (smooths keyframe recovery without 100KB IDR spikes).
            let gradual_intra_refresh =
                if let Some(gir_frames) = quality_plan.gradual_intra_refresh_frames {
                    let v_gir = VARIANT::from(gir_frames);
                    codec_api
                        .SetValue(&CODECAPI_AVEncVideoGradualIntraRefresh, &v_gir)
                        .is_ok()
                } else {
                    false
                };

            // Optional QP floor/ceiling guards (MinQP=18 prevents wasted bits on noise;
            // MaxQP=48 on WAN honors CBR while avoiding extreme macroblock collapse).
            let v_min_qp = VARIANT::from(quality_plan.min_qp);
            let min_qp = codec_api
                .SetValue(&CODECAPI_AVEncVideoMinQP, &v_min_qp)
                .is_ok();
            let max_qp = if let Some(cap_qp) = quality_plan.max_qp {
                let v_max_qp = VARIANT::from(cap_qp);
                codec_api
                    .SetValue(&CODECAPI_AVEncVideoMaxQP, &v_max_qp)
                    .is_ok()
            } else {
                false
            };

            CodecApiApplyMask {
                low_latency,
                quality_vs_speed,
                rate_control,
                mean_bitrate,
                max_bitrate,
                buffer_size,
                bframes,
                max_ref_count,
                ltr_buffer_control,
                gradual_intra_refresh,
                min_qp,
                max_qp,
                gop_frames_applied,
            }
        }
    }

    /// Cleanly flushes, unbinds D3D manager, and invokes `IMFShutdown::Shutdown()` on an MFT so
    /// unlocked Async hardware MFT candidates (including rejected ones during `open()`) never drop
    /// while background MF work-queue threads still hold internal critical sections.
    fn shutdown_mft_cleanly(mft: &IMFTransform) {
        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
        if let Ok(mf_shutdown) = mft.cast::<IMFShutdown>() {
            unsafe {
                let _ = mf_shutdown.Shutdown();
            }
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
        is_wan: bool,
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

        // Apply ICodecAPI rate-control and low-latency defaults BEFORE SetOutputType/SetInputType
        // because NVIDIA NVENC (`nvEncMFTH265.dll`) initializes its hardware encoder session during
        // type negotiation and ignores CBR / MaxBitRate / VBV BufferSize / LowLatency if only set
        // afterward. Re-apply again after SetInputType for MFTs that reset defaults on type change.
        let pre_api = apply_codec_api_defaults(mft, fps, bitrate_bps, is_wan);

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

        let post_api = apply_codec_api_defaults(mft, fps, bitrate_bps, is_wan);
        let (mean_bps, max_bps, vbv_bytes) =
            super::compute_mf_vbv_caps_for_path(bitrate_bps, is_wan);
        let gop_frames = super::compute_mf_gop_frames(fps, is_wan);
        let eff_ref = post_api.max_ref_count.max(pre_api.max_ref_count);
        let eff_gop = post_api
            .gop_frames_applied
            .or(pre_api.gop_frames_applied)
            .unwrap_or(0);
        let eff_ltr = post_api.ltr_buffer_control || pre_api.ltr_buffer_control;
        let eff_gir = post_api.gradual_intra_refresh || pre_api.gradual_intra_refresh;
        let eff_min_qp = post_api.min_qp || pre_api.min_qp;
        let eff_max_qp = post_api.max_qp || pre_api.max_qp;
        tracing::info!(
            "[vela-win-capture] MFT ICodecAPI configured (codec={codec:?} wan={is_wan} gop={gop_frames} gop_eff={eff_gop} mean={}kbps max={}kbps vbv={}KiB ref={eff_ref} ltr={eff_ltr} gir={eff_gir} min_qp={eff_min_qp} max_qp={eff_max_qp} pre={}/9[rc={} mean={} max={} vbv={} ll={} qvs={} bf={} ref={} gop={}] post={}/9[rc={} mean={} max={} vbv={} ll={} qvs={} bf={} ref={} gop={}])",
            mean_bps / 1000,
            max_bps / 1000,
            vbv_bytes / 1024,
            pre_api.accepted_count(),
            pre_api.rate_control,
            pre_api.mean_bitrate,
            pre_api.max_bitrate,
            pre_api.buffer_size,
            pre_api.low_latency.label(),
            pre_api.quality_vs_speed,
            pre_api.bframes,
            pre_api.max_ref_count,
            pre_api.gop_frames_applied.unwrap_or(0),
            post_api.accepted_count(),
            post_api.rate_control,
            post_api.mean_bitrate,
            post_api.max_bitrate,
            post_api.buffer_size,
            post_api.low_latency.label(),
            post_api.quality_vs_speed,
            post_api.bframes,
            post_api.max_ref_count,
            post_api.gop_frames_applied.unwrap_or(0),
        );
        if eff_ref < super::MF_PREFERRED_MAX_NUM_REF_FRAMES
            || !eff_ltr
            || (is_wan && (!eff_gir || !eff_max_qp))
            || !eff_min_qp
        {
            tracing::debug!(
                "[vela-win-capture] MFT optional quality properties declined fail-soft by driver (codec={codec:?} wan={is_wan} ref={eff_ref}/{} ltr={eff_ltr} gir={eff_gir} min_qp={eff_min_qp} max_qp={eff_max_qp})",
                super::MF_PREFERRED_MAX_NUM_REF_FRAMES,
            );
        }

        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok((is_async, dxgi_zero_copy))
    }

    const MIN_OUTPUT_BUFFER_BYTES: u32 = 2 * 1024 * 1024;
    const MAX_OUTPUT_BUFFER_BYTES: u32 = 8 * 1024 * 1024;

    pub(crate) struct Win32MftBackend {
        event_waiter: Option<AsyncMftEventWaiter>,
        mft: IMFTransform,
        is_async_mft: bool,
        mft_provides_output_samples: bool,
        output_buffer_min_bytes: u32,
        output_sample_cache: PersistentOutputSampleCache<IMFSample, IMFMediaBuffer>,
    }

    impl Win32MftBackend {
        fn new(
            mft: IMFTransform,
            event_waiter: Option<AsyncMftEventWaiter>,
            is_async_mft: bool,
        ) -> Result<Self> {
            let mut backend = Self {
                event_waiter,
                mft,
                is_async_mft,
                mft_provides_output_samples: false,
                output_buffer_min_bytes: MIN_OUTPUT_BUFFER_BYTES,
                output_sample_cache: PersistentOutputSampleCache::new(),
            };
            backend.refresh_output_stream_info();
            Ok(backend)
        }

        fn refresh_output_stream_info(&mut self) {
            if let Ok(out_info) = unsafe { self.mft.GetOutputStreamInfo(0) } {
                self.mft_provides_output_samples =
                    (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                self.output_buffer_min_bytes = out_info.cbSize.max(MIN_OUTPUT_BUFFER_BYTES);
            }
        }
    }

    impl MftPipelineBackend for Win32MftBackend {
        type Sample = IMFSample;

        fn is_async(&self) -> bool {
            self.is_async_mft && self.event_waiter.is_some()
        }

        fn prepare_keyframe(&mut self) {
            if let Ok(codec_api) = self.mft.cast::<ICodecAPI>() {
                let v = VARIANT::from(1u32);
                unsafe {
                    let _ = codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
                }
            }
        }

        fn process_input(&mut self, sample: &Self::Sample) -> Result<()> {
            unsafe { self.mft.ProcessInput(0, sample, 0) }
                .context("IMFTransform::ProcessInput failed")
        }

        fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>> {
            for _attempt in 0..4 {
                let out_sample = if self.mft_provides_output_samples {
                    None
                } else {
                    let (sample, buf) = self.output_sample_cache.acquire_or_create(
                        self.output_buffer_min_bytes,
                        is_mf_sample_pair_exclusive,
                        |cap| {
                            let s = unsafe { MFCreateSample() }?;
                            let b = unsafe { MFCreateMemoryBuffer(cap) }?;
                            unsafe { s.AddBuffer(&b)? };
                            Ok((s, b))
                        },
                    )?;
                    unsafe { buf.SetCurrentLength(0)? };
                    Some(sample)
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
                if let Err(err) = out_res {
                    if err.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                        if let Ok(new_type) = unsafe { self.mft.GetOutputAvailableType(0, 0) } {
                            let _ = unsafe { self.mft.SetOutputType(0, &new_type, 0) };
                        }
                        self.refresh_output_stream_info();
                        self.output_sample_cache.clear();
                        continue;
                    }
                    if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                        return Ok(None);
                    }
                    if err.code() == MF_E_BUFFERTOOSMALL
                        && !self.mft_provides_output_samples
                        && self.output_buffer_min_bytes < MAX_OUTPUT_BUFFER_BYTES
                    {
                        self.output_buffer_min_bytes = self
                            .output_buffer_min_bytes
                            .saturating_mul(2)
                            .min(MAX_OUTPUT_BUFFER_BYTES);
                        self.output_sample_cache.clear();
                        continue;
                    }
                    return Err(err).context("IMFTransform::ProcessOutput failed");
                }
                let Some(encoded_sample) = produced else {
                    return Ok(None);
                };
                let sample_time_us = unsafe { encoded_sample.GetSampleTime() }
                    .ok()
                    .and_then(|t| (t >= 0).then_some((t as u64) / 10));
                let contiguous = unsafe { encoded_sample.ConvertToContiguousBuffer() }?;
                let mut raw_ptr: *mut u8 = std::ptr::null_mut();
                let mut cur_len: u32 = 0;
                let payload = unsafe {
                    contiguous.Lock(&mut raw_ptr, None, Some(&mut cur_len))?;
                    let bytes = Bytes::copy_from_slice(std::slice::from_raw_parts(
                        raw_ptr,
                        cur_len as usize,
                    ));
                    let _ = contiguous.Unlock();
                    bytes
                };
                return Ok(Some((payload, sample_time_us)));
            }
            Ok(None)
        }

        fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>> {
            let waiter = self
                .event_waiter
                .as_mut()
                .ok_or_else(|| anyhow!("AsyncMftEventWaiter missing"))?;
            let Some(ev) = waiter.next_event(timeout_ms)? else {
                return Ok(None);
            };
            let ev_type = unsafe { ev.GetType() }.unwrap_or(0);
            if ev_type == METransformNeedInput.0 as u32 {
                Ok(Some(AsyncMftEventKind::NeedInput))
            } else if ev_type == METransformHaveOutput.0 as u32 {
                Ok(Some(AsyncMftEventKind::HaveOutput))
            } else {
                Ok(Some(AsyncMftEventKind::Other(ev_type)))
            }
        }
    }

    /// Unified Media Foundation encoder + GPU 3-slot converter session shared by BOTH
    /// `WgcMfPipeline` and `probe_gpu_encoder_win32`.
    pub(crate) struct MfEncoderSession {
        backend: Win32MftBackend,
        pipeline: AsyncMftPipelineState,
        dxgi_input_cache: PersistentDxgiSampleCache<IMFSample, IMFMediaBuffer>,
        cpu_input_ring: PersistentInputRing<IMFSample, IMFMediaBuffer>,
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
        applied_is_wan: std::sync::atomic::AtomicBool,
        last_mean_bps: std::sync::atomic::AtomicU32,
        last_vbv_mean_bps: std::sync::atomic::AtomicU32,
        last_max_qp_override: std::sync::atomic::AtomicU8,
        is_shutdown: bool,
    }

    impl MfEncoderSession {
        /// Opens and configures an encoder session with graceful 10-bit HDR PQ -> 8-bit SDR BT.709
        /// and HEVC -> H.264 fallback using lazy tiered MFT enumeration (`SameAdapterHardware` ->
        /// `AnyAdapterHardware` -> `Software`) and cooperative `stop_flag` cancellation.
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
            is_wan: bool,
            stop_flag: Option<&AtomicBool>,
        ) -> Result<Self> {
            let is_cancelled = || stop_flag.is_some_and(|f| f.load(Ordering::Relaxed));
            if is_cancelled() {
                anyhow::bail!("capture stopped before MfEncoderSession::open");
            }
            let open_started = Instant::now();
            let mut yuv_ms: u64 = 0;
            let enum_ms = std::cell::Cell::new(0u64);
            let activate_ms = std::cell::Cell::new(0u64);
            let cfg_ms = std::cell::Cell::new(0u64);

            let dxgi_manager = create_dxgi_device_manager(device);
            let adapter_luid = query_device_adapter_luid(device);
            let tiers = mft_enum_tiers(adapter_luid.is_some());
            let desired_profile =
                resolve_capture_color_profile(prefer_codec, requested_color_mode, desktop_is_hdr);

            let mut ten_bit_setup = None;
            if desired_profile.is_ten_bit() {
                let yuv_t0 = Instant::now();
                let p010_res = GpuYuvConverter::create(
                    device,
                    context,
                    src_w,
                    src_h,
                    u32::from(enc_width),
                    u32::from(enc_height),
                    desired_profile,
                    src_is_fp16,
                );
                yuv_ms = yuv_ms.saturating_add(yuv_t0.elapsed().as_millis() as u64);
                match p010_res {
                    Ok(p010_conv) => {
                        let open_res = open_configured_encoder_mft_cached(
                            tiers,
                            adapter_luid,
                            dxgi_manager.as_ref(),
                            u32::from(enc_width),
                            u32::from(enc_height),
                            fps,
                            bitrate_bps,
                            VideoCodec::Hevc,
                            desired_profile,
                            is_wan,
                            is_cancelled,
                            &enum_ms,
                            &activate_ms,
                            &cfg_ms,
                        );
                        match open_res {
                            Ok((opened, tier, cache_outcome)) => {
                                ten_bit_setup = Some((
                                    Some(p010_conv),
                                    opened.mft,
                                    VideoCodec::Hevc,
                                    desired_profile,
                                    opened.is_hw,
                                    opened.is_async,
                                    opened.dxgi_zero_copy,
                                    tier,
                                    cache_outcome,
                                ));
                            }
                            Err(MftLazyOpenError::Cancelled) => {
                                anyhow::bail!(
                                    "capture stopped during 10-bit MfEncoderSession::open"
                                );
                            }
                            Err(MftLazyOpenError::Failed(err)) => {
                                tracing::warn!(
                                    "[vela-win-capture] 10-bit P010 HEVC ({}) MFT candidates rejected ({err:#}); falling back to 8-bit BT.709 NV12",
                                    desired_profile.label()
                                );
                            }
                            Err(MftLazyOpenError::NoCandidates) => {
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

            let (
                gpu_conv,
                mft,
                active_codec,
                color_profile,
                is_hw_encoder,
                is_async_mft,
                zc_raw,
                selected_tier,
                cache_outcome,
            ) = if let Some(s) = ten_bit_setup {
                s
            } else {
                if is_cancelled() {
                    anyhow::bail!("capture stopped before 8-bit MfEncoderSession::open");
                }
                let sdr_profile = CaptureColorProfile::Sdr8Bit420Bt709;
                let yuv_t0 = Instant::now();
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
                yuv_ms = yuv_ms.saturating_add(yuv_t0.elapsed().as_millis() as u64);

                let mut attempt_codecs = vec![prefer_codec];
                if prefer_codec != VideoCodec::H264 {
                    attempt_codecs.push(VideoCodec::H264);
                }
                let mut selected = None;
                let mut last_err = None;
                let mgr_arg = if gpu_conv.is_some() {
                    dxgi_manager.as_ref()
                } else {
                    None
                };
                for codec_try in attempt_codecs {
                    let open_res = open_configured_encoder_mft_cached(
                        tiers,
                        adapter_luid,
                        mgr_arg,
                        u32::from(enc_width),
                        u32::from(enc_height),
                        fps,
                        bitrate_bps,
                        codec_try,
                        sdr_profile,
                        is_wan,
                        is_cancelled,
                        &enum_ms,
                        &activate_ms,
                        &cfg_ms,
                    );
                    match open_res {
                        Ok((opened, tier, cache_outcome)) => {
                            selected = Some((
                                opened.mft,
                                codec_try,
                                opened.is_hw,
                                opened.is_async,
                                opened.dxgi_zero_copy,
                                tier,
                                cache_outcome,
                            ));
                            break;
                        }
                        Err(MftLazyOpenError::Cancelled) => {
                            anyhow::bail!("capture stopped during MfEncoderSession::open");
                        }
                        Err(MftLazyOpenError::NoCandidates) => {
                            last_err = Some(anyhow!(
                                "no Media Foundation encoder MFT found for {codec_try:?}"
                            ));
                        }
                        Err(MftLazyOpenError::Failed(e)) => {
                            last_err = Some(e);
                        }
                    }
                }
                match selected {
                    Some((mft_s, codec_s, hw_s, async_s, zc_s, tier_s, cache_s)) => (
                        gpu_conv,
                        mft_s,
                        codec_s,
                        sdr_profile,
                        hw_s,
                        async_s,
                        zc_s,
                        tier_s,
                        cache_s,
                    ),
                    None => {
                        return Err(last_err
                            .unwrap_or_else(|| anyhow!("no usable Media Foundation encoder MFT")));
                    }
                }
            };

            let total_open_ms = open_started.elapsed().as_millis() as u64;
            let enum_ms = enum_ms.get();
            let activate_ms = activate_ms.get();
            let cfg_ms = cfg_ms.get();
            if total_open_ms >= 500 {
                tracing::warn!(
                    "[vela-win-capture] slow MfEncoderSession::open: total={}ms (yuv={}ms enum={}ms activate={}ms cfg={}ms tier={:?} cache={:?} codec={:?} hw={})",
                    total_open_ms,
                    yuv_ms,
                    enum_ms,
                    activate_ms,
                    cfg_ms,
                    selected_tier,
                    cache_outcome,
                    active_codec,
                    is_hw_encoder
                );
            } else if cache_outcome == MftCacheOutcome::Hit {
                tracing::debug!(
                    "[vela-win-capture] fast MfEncoderSession::open via cached HW MFT CLSID: total={}ms (yuv={}ms enum={}ms activate={}ms cfg={}ms tier={:?} codec={:?})",
                    total_open_ms,
                    yuv_ms,
                    enum_ms,
                    activate_ms,
                    cfg_ms,
                    selected_tier,
                    active_codec
                );
            }

            let event_waiter = if is_async_mft {
                let ev_gen = mft
                    .cast::<IMFMediaEventGenerator>()
                    .context("Async MFT missing IMFMediaEventGenerator")?;
                Some(AsyncMftEventWaiter::new(ev_gen)?)
            } else {
                None
            };

            let dxgi_zero_copy = zc_raw && gpu_conv.is_some();
            let backend = Win32MftBackend::new(mft, event_waiter, is_async_mft)?;
            Ok(Self {
                backend,
                pipeline: AsyncMftPipelineState::new(),
                dxgi_input_cache: PersistentDxgiSampleCache::default(),
                cpu_input_ring: PersistentInputRing::default(),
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
                applied_is_wan: std::sync::atomic::AtomicBool::new(is_wan),
                last_mean_bps: std::sync::atomic::AtomicU32::new(
                    super::compute_mf_vbv_caps_for_path(bitrate_bps, is_wan).0,
                ),
                last_vbv_mean_bps: std::sync::atomic::AtomicU32::new(
                    super::compute_mf_vbv_caps_for_path(bitrate_bps, is_wan).0,
                ),
                last_max_qp_override: std::sync::atomic::AtomicU8::new(0),
                is_shutdown: false,
            })
        }

        /// Live-updates `CODECAPI_AVEncMPVGOPSize` (when GOP changes) and fail-soft WAN QP /
        /// Gradual Intra-Refresh whenever the session roams between LAN/USB and WAN/cellular
        /// without tearing down the active MFT encoder.
        pub(crate) fn set_is_wan(&self, is_wan: bool) {
            let prev = self
                .applied_is_wan
                .load(std::sync::atomic::Ordering::Acquire);
            if prev == is_wan {
                return;
            }
            self.applied_is_wan
                .store(is_wan, std::sync::atomic::Ordering::Release);
            if let Ok(codec_api) = self.backend.mft.cast::<ICodecAPI>() {
                let plan = super::plan_mf_quality_tuning(self.fps, is_wan);
                let gop_update = super::compute_live_gop_update(prev, is_wan, self.fps);
                let applied_gop = gop_update.and_then(|gop_frames| {
                    super::apply_gop_with_fallback(gop_frames, |candidate| {
                        let v_gop = VARIANT::from(candidate);
                        unsafe { codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &v_gop) }.is_ok()
                    })
                });
                let max_qp_val = plan.max_qp.unwrap_or(51);
                let max_qp_ok = unsafe {
                    codec_api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(max_qp_val))
                }
                .is_ok();
                self.last_max_qp_override
                    .store(0, std::sync::atomic::Ordering::Release);
                let gir_val = plan.gradual_intra_refresh_frames.unwrap_or(0);
                let gir_ok = unsafe {
                    codec_api.SetValue(
                        &CODECAPI_AVEncVideoGradualIntraRefresh,
                        &VARIANT::from(gir_val),
                    )
                }
                .is_ok();
                // Refresh VBV BufferSize & MaxBitRate immediately on LAN <-> WAN roam so WAN
                // inherits the tight 120ms VBV ceiling and LAN restores 256 KiB headroom.
                let cur_mean = self
                    .last_mean_bps
                    .load(std::sync::atomic::Ordering::Acquire);
                let (_, max_bps, vbv_bytes) = super::compute_mf_vbv_caps_for_path(cur_mean, is_wan);
                let _ = unsafe {
                    codec_api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bps))
                };
                if unsafe {
                    codec_api.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(vbv_bytes))
                }
                .is_ok()
                {
                    self.last_vbv_mean_bps
                        .store(cur_mean, std::sync::atomic::Ordering::Release);
                } else {
                    // Force `should_update_mf_vbv_buffer_size(0, next)` to retry `BufferSize` on
                    // the next `set_bitrate_kbps` call even when bitrate moves by < 25%.
                    self.last_vbv_mean_bps
                        .store(0, std::sync::atomic::Ordering::Release);
                }
                tracing::info!(
                    "[vela-win-capture] Live MFT roam update: wan={}->{} gop={:?} gop_eff={:?} fps={} max_qp={}({}) gir={}({}) vbv={}KiB",
                    prev,
                    is_wan,
                    gop_update,
                    applied_gop,
                    self.fps,
                    max_qp_val,
                    max_qp_ok,
                    gir_val,
                    gir_ok,
                    vbv_bytes / 1024,
                );
            }
        }

        /// Fail-soft live `CODECAPI_AVEncVideoMaxQP` override for single-stream progressive
        /// refinement (`max_qp_hint > 0`) and restoration (`max_qp_hint == 0`), skipping redundant
        /// `ICodecAPI::SetValue` calls via `last_max_qp_override` and NEVER recreating the MFT.
        pub(crate) fn set_max_qp_override(&self, max_qp_hint: u8) {
            let prev = self
                .last_max_qp_override
                .load(std::sync::atomic::Ordering::Acquire);
            if prev == max_qp_hint {
                return;
            }
            self.last_max_qp_override
                .store(max_qp_hint, std::sync::atomic::Ordering::Release);
            if let Ok(codec_api) = self.backend.mft.cast::<ICodecAPI>() {
                let is_wan = self
                    .applied_is_wan
                    .load(std::sync::atomic::Ordering::Acquire);
                let target_qp = super::resolve_mf_max_qp_target(self.fps, is_wan, max_qp_hint);
                let v_max_qp = VARIANT::from(target_qp);
                if let Err(err) =
                    unsafe { codec_api.SetValue(&CODECAPI_AVEncVideoMaxQP, &v_max_qp) }
                {
                    tracing::debug!(
                        "[vela-win-capture] MFT ICodecAPI::SetValue(CODECAPI_AVEncVideoMaxQP={target_qp}, hint={max_qp_hint}) skipped (hr=0x{:08x}): {err}",
                        err.code().0 as u32
                    );
                }
            }
        }

        pub(crate) fn set_bitrate_kbps(&self, kbps: u32) -> bool {
            let is_wan = crate::capture::session_wan_hint();
            self.set_is_wan(is_wan);
            let Ok(codec_api) = self.backend.mft.cast::<ICodecAPI>() else {
                return false;
            };
            super::apply_mf_bitrate_update_for_path_with(
                &self.last_mean_bps,
                &self.last_vbv_mean_bps,
                kbps,
                is_wan,
                |key, val| {
                    let guid = match key {
                        super::BitrateParamKey::MeanBitRate => &CODECAPI_AVEncCommonMeanBitRate,
                        super::BitrateParamKey::MaxBitRate => &CODECAPI_AVEncCommonMaxBitRate,
                        super::BitrateParamKey::BufferSize => &CODECAPI_AVEncCommonBufferSize,
                    };
                    let v = VARIANT::from(val);
                    match unsafe { codec_api.SetValue(guid, &v) } {
                        Ok(()) => true,
                        Err(err) => {
                            tracing::warn!(
                                "[vela-win-capture] MFT ICodecAPI::SetValue({key:?}={val}) failed (hr=0x{:08x}): {err}",
                                err.code().0 as u32
                            );
                            false
                        }
                    }
                },
            )
        }

        /// Cleanly drains and shuts down the underlying Media Foundation Transform (including
        /// `IMFShutdown::Shutdown()` for Async hardware MFTs) so background MF work-queue threads
        /// cancel pending `BeginGetEvent` callbacks before any COM interface is released.
        pub(crate) fn shutdown(&mut self) {
            if self.is_shutdown {
                return;
            }
            self.is_shutdown = true;
            unsafe {
                let _ = self
                    .backend
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self
                    .backend
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = self
                    .backend
                    .mft
                    .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = self
                    .backend
                    .mft
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
            if let Some(waiter) = self.backend.event_waiter.as_mut() {
                waiter.close();
            }
            self.pipeline.reset();
            self.dxgi_input_cache.clear();
            self.cpu_input_ring.clear();
            if let Ok(mf_shutdown) = self.backend.mft.cast::<IMFShutdown>() {
                unsafe {
                    let _ = mf_shutdown.Shutdown();
                }
            }
            self.backend.event_waiter = None;
            self.backend.output_sample_cache.clear();
        }

        pub(crate) fn invalidate_dxgi_input_cache(&mut self) {
            self.dxgi_input_cache.clear();
        }

        pub(crate) fn has_pending_output(&self) -> bool {
            self.pipeline.has_queued_output() || self.pipeline.in_flight_count() > 0
        }

        pub(crate) fn has_queued_output(&self) -> bool {
            self.pipeline.has_queued_output()
        }

        pub(crate) fn in_flight_count(&self) -> usize {
            self.pipeline.in_flight_count()
        }

        pub(crate) fn pop_queued_output(&mut self) -> Option<AsyncMftOutput> {
            self.pipeline.pop_queued_output()
        }

        pub(crate) fn poll_ready_output(&mut self) -> Result<Option<AsyncMftOutput>> {
            self.pipeline.poll_ready_output(&mut self.backend)
        }

        pub(crate) fn poll_ready_output_wait(
            &mut self,
            max_wait_ms: u32,
        ) -> Result<Option<AsyncMftOutput>> {
            self.pipeline
                .poll_ready_output_wait(&mut self.backend, max_wait_ms)
        }

        pub(crate) fn build_input_sample(
            &mut self,
            pts_us: u64,
            cpu_yuv_buf: &[u8],
        ) -> Result<IMFSample> {
            let duration_100ns = (10_000_000i64 / i64::from(self.fps.max(15))).max(83_333);
            if self.dxgi_zero_copy
                && let Some(conv) = &self.gpu_conv
            {
                let tex = conv.current_output_tex();
                let tex_key = tex.as_raw() as usize;
                let yuv_len = if conv.is_p010() {
                    u32::from(self.enc_width) * u32::from(self.enc_height) * 3
                } else {
                    u32::from(self.enc_width) * u32::from(self.enc_height) * 3 / 2
                };
                let (sample, buf) = self.dxgi_input_cache.get_or_create(
                    tex_key,
                    is_mf_sample_pair_exclusive,
                    || {
                        let sample = unsafe { MFCreateSample() }?;
                        let buf = unsafe {
                            MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)
                        }?;
                        unsafe { sample.AddBuffer(&buf)? };
                        Ok((sample, buf))
                    },
                )?;
                unsafe {
                    let _ = buf.SetCurrentLength(yuv_len);
                    sample.SetSampleTime((pts_us * 10) as i64)?;
                    sample.SetSampleDuration(duration_100ns)?;
                }
                return Ok(sample);
            }

            if cpu_yuv_buf.is_empty() {
                anyhow::bail!("YUV staging buffer is empty");
            }
            let (sample, buf) = self.cpu_input_ring.acquire_or_create(
                cpu_yuv_buf.len(),
                is_mf_sample_pair_exclusive,
                |cap| {
                    let sample = unsafe { MFCreateSample() }?;
                    let buf = unsafe { MFCreateMemoryBuffer(cap as u32) }?;
                    unsafe { sample.AddBuffer(&buf)? };
                    Ok((sample, buf))
                },
            )?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut dst_ptr, None, None)?;
                std::ptr::copy_nonoverlapping(cpu_yuv_buf.as_ptr(), dst_ptr, cpu_yuv_buf.len());
                buf.Unlock()?;
                buf.SetCurrentLength(cpu_yuv_buf.len() as u32)?;
                sample.SetSampleTime((pts_us * 10) as i64)?;
                sample.SetSampleDuration(duration_100ns)?;
            }
            Ok(sample)
        }

        pub(crate) fn encode_sample_with_pts(
            &mut self,
            sample: &IMFSample,
            input_pts_us: u64,
            submitted_at: Instant,
            force_keyframe: bool,
            async_timeout_ms: u32,
        ) -> Result<Option<AsyncMftOutput>> {
            self.set_is_wan(crate::capture::session_wan_hint());
            self.pipeline.submit_and_poll_at(
                &mut self.backend,
                sample,
                input_pts_us,
                submitted_at,
                force_keyframe,
                async_timeout_ms,
            )
        }
    }

    impl Drop for MfEncoderSession {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    pub(crate) fn probe_capture_backend_win32(prefer_codec: VideoCodec) -> CaptureBackendStatus {
        let wgc_ok = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let mf_started = ensure_mf_platform_started().is_ok();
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
            ensure_mf_platform_started()?;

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
                false,
                None,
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
                let submitted_at = Instant::now();
                let pts_us = started.elapsed().as_micros() as u64;
                let sample = encoder.build_input_sample(pts_us, &[])?;
                let force_kf = i == 0 || i == frame_count / 2;
                let mut ready =
                    encoder.encode_sample_with_pts(&sample, pts_us, submitted_at, force_kf, 200)?;
                while let Some(out) = ready {
                    let hdr = make_video_header(
                        &mut gop_id,
                        &mut frame_id,
                        out.pts_us,
                        w,
                        h,
                        encoder.codec,
                        &out.payload,
                    );
                    produced += 1;
                    if hdr.is_keyframe() {
                        keyframes += 1;
                    }
                    total_bytes += out.payload.len();
                    ready = encoder.pop_queued_output();
                }
            }
            // Drain any remaining pipelined outputs after the final submission.
            let drain_deadline = Instant::now() + Duration::from_millis(80);
            while produced < frame_count.max(1) && Instant::now() < drain_deadline {
                if let Some(out) = encoder.poll_ready_output()? {
                    let hdr = make_video_header(
                        &mut gop_id,
                        &mut frame_id,
                        out.pts_us,
                        w,
                        h,
                        encoder.codec,
                        &out.payload,
                    );
                    produced += 1;
                    if hdr.is_keyframe() {
                        keyframes += 1;
                    }
                    total_bytes += out.payload.len();
                } else {
                    std::thread::sleep(Duration::from_millis(2));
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
            encoder.shutdown();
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

/// Which `ICodecAPI` low-latency property an MFT hardware encoder accepted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LowLatencyApiKind {
    #[default]
    None,
    /// `CODECAPI_AVEncCommonLowLatency`
    CommonLowLatency,
    /// `CODECAPI_AVLowLatencyMode` fallback (accepted by NVIDIA `nvEncMFTH265.dll`)
    AvLowLatencyMode,
}

impl LowLatencyApiKind {
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "false",
            Self::CommonLowLatency => "common",
            Self::AvLowLatencyMode => "av_low_lat",
        }
    }
}

/// Applies `CODECAPI_AVEncCommonLowLatency` first, falling back to `CODECAPI_AVLowLatencyMode`
/// when the MFT rejects the common encoder property (e.g. NVIDIA HEVC MFT `nvEncMFTH265.dll`).
pub fn apply_low_latency_with_fallback<F1, F2>(
    mut try_common: F1,
    mut try_av_low_latency: F2,
) -> LowLatencyApiKind
where
    F1: FnMut() -> bool,
    F2: FnMut() -> bool,
{
    if try_common() {
        LowLatencyApiKind::CommonLowLatency
    } else if try_av_low_latency() {
        LowLatencyApiKind::AvLowLatencyMode
    } else {
        LowLatencyApiKind::None
    }
}

/// Preferred multi-reference frame count (`4`, lifted from `1`) enabling LTR/multi-ref savings
/// on scrolling UI & desktop text when supported by the hardware MFT.
pub const MF_PREFERRED_MAX_NUM_REF_FRAMES: u32 = 4;
/// Fallback single-reference count if an older MFT rejects `4`.
pub const MF_FALLBACK_MAX_NUM_REF_FRAMES: u32 = 1;
/// Automatic LTR buffer control value (upper 16 bits = 1 automatic mode, lower 16 bits = 2 LTR slots).
pub const MF_LTR_BUFFER_CONTROL_AUTO_2: u32 = (1 << 16) | 2;
/// Minimum QP floor (`18`) avoiding wasteful over-allocation on flat/noisy surfaces.
pub const MF_MIN_QP: u32 = 18;
/// Maximum QP ceiling (`48`) on WAN: relaxed from `38` so hardware NVENC strictly honors
/// CBR `MeanBitRate` on complex 3D motion (instead of overriding CBR and blasting 10+ Mbps
/// into a 6.8 Mbps policer) while still preventing extreme QP 51 macroblock collapse.
pub const MF_MAX_QP_WAN: u32 = 48;
/// Minimum relative `MeanBitRate` change (`25%`) before reconfiguring `CODECAPI_AVEncCommonBufferSize`
/// in-place, preventing unnecessary NVENC RC resets during routine ABR tracking.
pub const MF_VBV_RECONFIG_MIN_DELTA_PCT: u32 = 25;

/// Returns `true` when `next_mean_bps` differs from `last_vbv_mean_bps` by at least `25%`
/// (or on initial configuration), gating `CODECAPI_AVEncCommonBufferSize` updates.
pub const fn should_update_mf_vbv_buffer_size(last_vbv_mean_bps: u32, next_mean_bps: u32) -> bool {
    if last_vbv_mean_bps == 0 {
        return true;
    }
    let delta = next_mean_bps.abs_diff(last_vbv_mean_bps);
    (delta as u64).saturating_mul(100)
        >= (last_vbv_mean_bps as u64).saturating_mul(MF_VBV_RECONFIG_MIN_DELTA_PCT as u64)
}

/// Pure-Rust Media Foundation encoder quality & resilience property plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MfQualityTuningPlan {
    pub preferred_max_ref: u32,
    pub fallback_max_ref: u32,
    pub ltr_buffer_control: u32,
    pub gradual_intra_refresh_frames: Option<u32>,
    pub min_qp: u32,
    pub max_qp: Option<u32>,
}

/// Builds the Media Foundation multi-ref, LTR, Gradual Intra-Refresh, and Min/Max QP plan.
pub const fn plan_mf_quality_tuning(fps: u32, is_wan: bool) -> MfQualityTuningPlan {
    let clamped_fps = if fps < 15 {
        15
    } else if fps > 60 {
        60
    } else {
        fps
    };
    MfQualityTuningPlan {
        preferred_max_ref: MF_PREFERRED_MAX_NUM_REF_FRAMES,
        fallback_max_ref: MF_FALLBACK_MAX_NUM_REF_FRAMES,
        ltr_buffer_control: MF_LTR_BUFFER_CONTROL_AUTO_2,
        gradual_intra_refresh_frames: if is_wan { Some(clamped_fps) } else { None },
        min_qp: MF_MIN_QP,
        max_qp: if is_wan { Some(MF_MAX_QP_WAN) } else { None },
    }
}

/// Resolves the live `CODECAPI_AVEncVideoMaxQP` value for progressive refinement overrides:
/// - `max_qp_hint > 0`: uses `u32::from(max_qp_hint)` clamped to `[MF_MIN_QP, 51]`.
/// - `max_qp_hint == 0`: restores `plan_mf_quality_tuning(fps, is_wan).max_qp.unwrap_or(51)`.
pub const fn resolve_mf_max_qp_target(fps: u32, is_wan: bool, max_qp_hint: u8) -> u32 {
    if max_qp_hint > 0 {
        let qp = max_qp_hint as u32;
        if qp < MF_MIN_QP {
            MF_MIN_QP
        } else if qp > 51 {
            51
        } else {
            qp
        }
    } else {
        match plan_mf_quality_tuning(fps, is_wan).max_qp {
            Some(qp) => qp,
            None => 51,
        }
    }
}

/// Attempts to apply `preferred` `CODECAPI_AVEncVideoMaxNumRefFrame`, falling back cleanly to
/// `fallback` (`1`) when a driver/MFT rejects multi-ref.
pub fn apply_max_ref_with_fallback<F: FnMut(u32) -> bool>(
    preferred: u32,
    fallback: u32,
    mut try_set: F,
) -> Option<u32> {
    if try_set(preferred) {
        Some(preferred)
    } else if fallback != preferred && try_set(fallback) {
        Some(fallback)
    } else {
        None
    }
}

/// Computes Media Foundation `CODECAPI_AVEncMPVGOPSize` (in frames) for `fps` and path class.
///
/// Both **LAN/USB** (`StreamPerFrame` reliable QUIC) and **WAN / non-LAN** use a **30s GOP**
/// (`fps * 30`, clamped `450..=3_600`), relying on explicit `RequestKeyframe`/PLI for instant
/// recovery while eliminating unrequested 3-second periodic 500–744 KB IDR micro-bursts that
/// overflow 10GbE->2.5GbE LAN switch buffers and drop QUIC packets.
pub fn compute_mf_gop_frames(fps: u32, _is_wan: bool) -> u32 {
    fps.saturating_mul(30).clamp(450, 3_600)
}

/// Strictly descending driver-compatibility GOP fallback ladder (frames) tried when a hardware
/// MFT (e.g. NVENC / AMD AMF / Intel QSV) rejects a large 30s WAN `CODECAPI_AVEncMPVGOPSize`
/// with out-of-range, preventing silent fallback to the MFT's default 1-second (30/60 frame) GOP.
/// Never passes `0` (which signals "encoder default = 1s" in Media Foundation).
const MF_GOP_FALLBACK_LADDER: [u32; 8] = [1_200, 600, 300, 255, 250, 240, 180, 120];

/// Applies `desired_gop` to `CODECAPI_AVEncMPVGOPSize`, gracefully cascading down
/// [`MF_GOP_FALLBACK_LADDER`] whenever a hardware driver caps GOP size below `desired_gop`.
/// Returns `Some(applied_gop)` for the largest candidate accepted by `try_set`, or `None` if the
/// MFT rejects `CODECAPI_AVEncMPVGOPSize` completely.
pub fn apply_gop_with_fallback<F: FnMut(u32) -> bool>(
    desired_gop: u32,
    mut try_set: F,
) -> Option<u32> {
    let target = desired_gop.max(60);
    if try_set(target) {
        return Some(target);
    }
    MF_GOP_FALLBACK_LADDER
        .iter()
        .copied()
        .find(|&fallback| fallback < target && try_set(fallback))
}

/// Target maximum size for a single low-bitrate desktop IDR frame (~120 KiB) so VBV sizing
/// preserves `1.5x` headroom (`180 KiB` floor) instead of crushing single IDRs at 64 KiB.
pub const MF_TARGET_MAX_IDR_BYTES: u32 = 120 * 1024;
/// Minimum Media Foundation VBV buffer size (`1.5 * MF_TARGET_MAX_IDR_BYTES = 180 KiB`).
pub const MF_MIN_VBV_BUFFER_BYTES: u32 = MF_TARGET_MAX_IDR_BYTES * 3 / 2;
/// Maximum Media Foundation VBV buffer size (`256 KiB`): tightly bounds high-bitrate
/// 35–60 Mbps LAN cold-start IDR spikes well below Wi-Fi AP / switch egress ring overflow
/// (eliminating the 448–503 KB first-frame bursts observed at 768 KiB VBV) while preserving
/// >3x–6x headroom over average LAN frame sizes and leaving <= 8 Mbps WAN VBV untouched.
pub const MF_MAX_VBV_BUFFER_BYTES: u32 = 256 * 1024;

/// Returns `Some(new_gop_frames)` when the desired `CODECAPI_AVEncMPVGOPSize` actually changes
/// across a live path transition (`LAN/USB <-> WAN`), or `None` when GOP is unchanged.
pub fn compute_live_gop_update(applied_is_wan: bool, live_is_wan: bool, fps: u32) -> Option<u32> {
    let prev_gop = compute_mf_gop_frames(fps, applied_is_wan);
    let next_gop = compute_mf_gop_frames(fps, live_is_wan);
    if prev_gop == next_gop {
        None
    } else {
        Some(next_gop)
    }
}

/// Hardware Media Foundation `CODECAPI_AVEncCommonQualityVsSpeed` value (`58/100`, NVENC P4
/// class). Measured on RTX 4070 Ti SUPER (`nvEncMFTH265.dll`, 10-bit P010 HDR10 CBR):
/// - `65` and `72` quantize to the bit-exact same NVENC P5 preset, adding `+10%..+25%` `enc_p99`
///   latency at `1080p60`/`1440p60` and `+96%` (`6.2ms -> 12.1ms`) at `4K60` with zero PSNR win;
/// - `58` (NVENC P4) preserves low-latency `2.6ms` (`1080p60`) / `4.3ms` (`1440p60`) / `4.9ms`
///   (`4K60`) `enc_p50` with equal/higher low-latency CBR PSNR.
pub const MF_ENCODER_QUALITY_VS_SPEED: u32 = 58;

/// WAN/cellular VBV buffer horizon (`120ms`). Measured on RTX 4070 Ti SUPER HEVC 10-bit HDR10:
/// cuts cold-start IDR bursts by 23%–34% (`174–193 KiB -> 114–148 KiB`), cuts P-frame `p99` spikes
/// by 17%–32%, and tightens 8–10 Mbps CBR wire accuracy from `103.1%` (`10.64 Mbps` overflowing a
/// `10.5 Mbps` policer) to `99.7%–100.9%` (`10.30–10.37 Mbps`) with zero `enc_p99` penalty.
pub const MF_WAN_VBV_HORIZON_MS: u32 = 120;
/// Minimum WAN VBV buffer floor (`96 KiB`), preserving clean <= 4 Mbps 1080p keyframes (`~82–91 KiB`).
pub const MF_WAN_MIN_VBV_BUFFER_BYTES: u32 = 96 * 1024;
/// Maximum WAN VBV buffer ceiling (`180 KiB`), bounding high-rate WAN cold-start/PLI IDR bursts.
pub const MF_WAN_MAX_VBV_BUFFER_BYTES: u32 = 180 * 1024;

/// Bitrate/VBV `ICodecAPI` parameters updated during in-place [`MfEncoderSession::set_bitrate_kbps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitrateParamKey {
    MeanBitRate,
    MaxBitRate,
    BufferSize,
}

/// Computes the required `ICodecAPI::SetValue` update order so hardware MFTs never reject
/// `MeanBitRate > MaxBitRate`:
/// - Increasing (or unchanged): raise `MaxBitRate` & `BufferSize` BEFORE `MeanBitRate`.
/// - Decreasing: lower `MeanBitRate` BEFORE `MaxBitRate` & `BufferSize`.
pub const fn mf_bitrate_update_order(
    prev_mean_bps: u32,
    next_mean_bps: u32,
) -> [BitrateParamKey; 3] {
    if next_mean_bps >= prev_mean_bps {
        [
            BitrateParamKey::MaxBitRate,
            BitrateParamKey::BufferSize,
            BitrateParamKey::MeanBitRate,
        ]
    } else {
        [
            BitrateParamKey::MeanBitRate,
            BitrateParamKey::MaxBitRate,
            BitrateParamKey::BufferSize,
        ]
    }
}

/// Computes bounded Media Foundation bitrate + VBV caps `(mean_bps, max_bps, vbv_buffer_bytes)`
/// to prevent unguarded IDR/scene-change bursts from flooding LAN Wi-Fi AP rings or WAN links
/// while preserving `>= 1.5 * target_max_idr_bytes` (`180 KiB`) VBV headroom on 2 Mbps WAN links.
pub fn compute_mf_vbv_caps(bitrate_bps: u32) -> (u32, u32, u32) {
    let mean_bps = bitrate_bps.clamp(500_000, 60_000_000);
    // For >= 10 Mbps targets, relax peak cap to 1.35x (capped at 75 Mbps) so rapid 3D camera pans
    // and complex textures do not macroblock; below 10 Mbps keep a tight 1.15x peak cap to avoid
    // bursting narrow WAN/cellular queues.
    let (num, max_cap) = if mean_bps >= 10_000_000 {
        (27u32, mean_bps.max(75_000_000))
    } else {
        (23u32, mean_bps.max(55_000_000))
    };
    let max_bps = mean_bps
        .saturating_mul(num)
        .saturating_div(20)
        .clamp(mean_bps, max_cap);
    // max(0.25s VBV = mean_bps / 32, 1.5 * target_max_idr_bytes = 180 KiB), capped at 256 KiB.
    let vbv_bytes = (mean_bps / 32).clamp(MF_MIN_VBV_BUFFER_BYTES, MF_MAX_VBV_BUFFER_BYTES);
    (mean_bps, max_bps, vbv_bytes)
}

/// Path-aware Media Foundation bitrate + VBV caps `(mean_bps, max_bps, vbv_buffer_bytes)`:
/// - **LAN/USB (`is_wan == false`)**: delegates to [`compute_mf_vbv_caps`] (`180..=256 KiB` VBV,
///   `1.35x` peak cap `>= 10 Mbps`).
/// - **WAN/Cellular (`is_wan == true`)**: uses a `120ms` VBV horizon clamped to `96..=180 KiB`
///   (`117.2 KiB` @ 8 Mbps, `146.5 KiB` @ 10 Mbps) and keeps a tight `1.15x` peak cap through
///   `15 Mbps` so 10 Mbps cellular targets never burst at `13.5 Mbps` or emit `190+ KiB` IDRs.
pub fn compute_mf_vbv_caps_for_path(bitrate_bps: u32, is_wan: bool) -> (u32, u32, u32) {
    if !is_wan {
        return compute_mf_vbv_caps(bitrate_bps);
    }
    let mean_bps = bitrate_bps.clamp(500_000, 60_000_000);
    let (num, max_cap) = if mean_bps > 15_000_000 {
        (25u32, mean_bps.max(70_000_000))
    } else {
        (23u32, mean_bps.max(55_000_000))
    };
    let max_bps = mean_bps
        .saturating_mul(num)
        .saturating_div(20)
        .clamp(mean_bps, max_cap);
    let vbv_bytes = ((u64::from(mean_bps).saturating_mul(u64::from(MF_WAN_VBV_HORIZON_MS)) / 8_000)
        as u32)
        .clamp(MF_WAN_MIN_VBV_BUFFER_BYTES, MF_WAN_MAX_VBV_BUFFER_BYTES);
    (mean_bps, max_bps, vbv_bytes)
}

/// Applies `(MeanBitRate, MaxBitRate, BufferSize)` updates in [`mf_bitrate_update_order`] via
/// `set_param` using LAN/default VBV caps.
pub fn apply_mf_bitrate_update_with<F>(
    last_mean_bps: &std::sync::atomic::AtomicU32,
    last_vbv_mean_bps: &std::sync::atomic::AtomicU32,
    kbps: u32,
    set_param: F,
) -> bool
where
    F: FnMut(BitrateParamKey, u32) -> bool,
{
    apply_mf_bitrate_update_for_path_with(last_mean_bps, last_vbv_mean_bps, kbps, false, set_param)
}

/// Path-aware [`apply_mf_bitrate_update_with`], committing `last_mean_bps` **only** when
/// `MeanBitRate` `SetValue` succeeds and `last_vbv_mean_bps` **only** when `BufferSize` succeeds.
///
/// Returns `true` iff `MeanBitRate` was confirmed applied.
pub fn apply_mf_bitrate_update_for_path_with<F>(
    last_mean_bps: &std::sync::atomic::AtomicU32,
    last_vbv_mean_bps: &std::sync::atomic::AtomicU32,
    kbps: u32,
    is_wan: bool,
    mut set_param: F,
) -> bool
where
    F: FnMut(BitrateParamKey, u32) -> bool,
{
    let bps = kbps.saturating_mul(1000).clamp(500_000, 60_000_000);
    let (mean_bps, max_bps, vbv_bytes) = compute_mf_vbv_caps_for_path(bps, is_wan);
    let prev_mean = last_mean_bps.load(std::sync::atomic::Ordering::Acquire);
    let prev_vbv_mean = last_vbv_mean_bps.load(std::sync::atomic::Ordering::Acquire);
    let update_vbv = should_update_mf_vbv_buffer_size(prev_vbv_mean, mean_bps);
    let order = mf_bitrate_update_order(prev_mean, mean_bps);
    let mut mean_applied = false;

    for key in order {
        if key == BitrateParamKey::BufferSize && !update_vbv {
            continue;
        }
        let val = match key {
            BitrateParamKey::MeanBitRate => mean_bps,
            BitrateParamKey::MaxBitRate => max_bps,
            BitrateParamKey::BufferSize => vbv_bytes,
        };
        if set_param(key, val) {
            match key {
                BitrateParamKey::MeanBitRate => {
                    last_mean_bps.store(mean_bps, std::sync::atomic::Ordering::Release);
                    mean_applied = true;
                }
                BitrateParamKey::BufferSize => {
                    last_vbv_mean_bps.store(mean_bps, std::sync::atomic::Ordering::Release);
                }
                BitrateParamKey::MaxBitRate => {}
            }
        }
    }
    mean_applied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_mf_gop_frames_uses_30s_gop_on_lan_and_wan() {
        // WAN: 30s GOP clamped to [450, 3600] frames.
        assert_eq!(compute_mf_gop_frames(15, true), 450);
        assert_eq!(compute_mf_gop_frames(30, true), 900);
        assert_eq!(compute_mf_gop_frames(60, true), 1_800);
        assert_eq!(compute_mf_gop_frames(120, true), 3_600);
        assert_eq!(compute_mf_gop_frames(240, true), 3_600);

        // LAN/USB: unified 30s GOP clamped to [450, 3600] frames (eliminates 3s IDR micro-bursts).
        assert_eq!(compute_mf_gop_frames(15, false), 450);
        assert_eq!(compute_mf_gop_frames(30, false), 900);
        assert_eq!(compute_mf_gop_frames(60, false), 1_800);
        assert_eq!(compute_mf_gop_frames(120, false), 3_600);
        assert_eq!(compute_mf_gop_frames(240, false), 3_600);
    }

    #[test]
    fn compute_mf_vbv_caps_bounds_mean_max_and_vbv_buffer() {
        assert_eq!(MF_ENCODER_QUALITY_VS_SPEED, 58);

        // < 10 Mbps: tight 1.15x headroom
        let (mean_low, max_low, vbv_low) = compute_mf_vbv_caps(100_000);
        assert_eq!(mean_low, 500_000);
        assert_eq!(max_low, 575_000);
        assert_eq!(vbv_low, MF_MIN_VBV_BUFFER_BYTES);
        assert_eq!(vbv_low, 180 * 1024);

        // 2 Mbps WAN must preserve >= 1.5 * 120 KiB (180 KiB) instead of crushing single IDRs at 64 KiB.
        let (mean_2m, max_2m, vbv_2m) = compute_mf_vbv_caps(2_000_000);
        assert_eq!(mean_2m, 2_000_000);
        assert_eq!(max_2m, 2_300_000);
        assert_eq!(vbv_2m, 180 * 1024);

        // 6 Mbps smoothly exceeds the 180 KiB floor using 0.25s = 187,500 B.
        let (_, _, vbv_6m) = compute_mf_vbv_caps(6_000_000);
        assert_eq!(vbv_6m, 187_500);

        let (mean_8m, max_8m, vbv_8m) = compute_mf_vbv_caps(8_000_000);
        assert_eq!(mean_8m, 8_000_000);
        assert_eq!(max_8m, 9_200_000);
        assert_eq!(vbv_8m, 250_000);

        // >= 10 Mbps: relaxed 1.35x peak rate headroom for rapid camera pans, with VBV capped at
        // 256 KiB so 35–60 Mbps LAN never emits 450–503 KB cold-start IDR bursts onto Wi-Fi APs.
        let (mean_10m, max_10m, vbv_10m) = compute_mf_vbv_caps(10_000_000);
        assert_eq!(mean_10m, 10_000_000);
        assert_eq!(max_10m, 13_500_000);
        assert_eq!(vbv_10m, MF_MAX_VBV_BUFFER_BYTES);
        assert_eq!(vbv_10m, 256 * 1024);

        let (mean_mid, max_mid, vbv_mid) = compute_mf_vbv_caps(16_000_000);
        assert_eq!(mean_mid, 16_000_000);
        assert_eq!(max_mid, 21_600_000);
        assert_eq!(vbv_mid, MF_MAX_VBV_BUFFER_BYTES);

        // 50 Mbps & 60 Mbps LAN: capped at 256 KiB to prevent cold-start IDR micro-bursts.
        let (mean_50m, max_50m, vbv_50m) = compute_mf_vbv_caps(50_000_000);
        assert_eq!(mean_50m, 50_000_000);
        assert_eq!(max_50m, 67_500_000);
        assert_eq!(vbv_50m, MF_MAX_VBV_BUFFER_BYTES);
        assert_eq!(vbv_50m, 256 * 1024);

        let (mean_high, max_high, vbv_high) = compute_mf_vbv_caps(120_000_000);
        assert_eq!(mean_high, 60_000_000);
        assert_eq!(max_high, 75_000_000);
        assert_eq!(vbv_high, MF_MAX_VBV_BUFFER_BYTES);
    }

    #[test]
    fn compute_live_gop_update_skips_when_gop_unchanged() {
        assert_eq!(compute_live_gop_update(false, false, 60), None);
        assert_eq!(compute_live_gop_update(true, true, 60), None);
        // Both LAN and WAN share the 30s GOP model -> no redundant GOP CodecAPI rewrite on roam.
        assert_eq!(compute_live_gop_update(false, true, 60), None);
        assert_eq!(compute_live_gop_update(true, false, 60), None);
        assert_eq!(compute_live_gop_update(false, true, 120), None);
        assert_eq!(compute_live_gop_update(true, false, 30), None);
    }

    #[test]
    fn mf_bitrate_update_order_prevents_mean_exceeding_max() {
        // Raising bitrate must raise MaxBitRate & BufferSize before MeanBitRate.
        assert_eq!(
            mf_bitrate_update_order(10_000_000, 25_000_000),
            [
                BitrateParamKey::MaxBitRate,
                BitrateParamKey::BufferSize,
                BitrateParamKey::MeanBitRate,
            ]
        );
        // Unchanged bitrate also uses the safe raise-first order.
        assert_eq!(
            mf_bitrate_update_order(16_000_000, 16_000_000),
            [
                BitrateParamKey::MaxBitRate,
                BitrateParamKey::BufferSize,
                BitrateParamKey::MeanBitRate,
            ]
        );
        // Lowering bitrate must lower MeanBitRate before MaxBitRate & BufferSize.
        assert_eq!(
            mf_bitrate_update_order(25_000_000, 10_000_000),
            [
                BitrateParamKey::MeanBitRate,
                BitrateParamKey::MaxBitRate,
                BitrateParamKey::BufferSize,
            ]
        );
    }

    #[test]
    fn low_latency_codec_api_falls_back_to_av_low_latency_mode_for_nvenc_hevc() {
        let mut fallback_called = false;
        let kind_common = apply_low_latency_with_fallback(
            || true,
            || {
                fallback_called = true;
                true
            },
        );
        assert_eq!(kind_common, LowLatencyApiKind::CommonLowLatency);
        assert!(kind_common.is_enabled());
        assert_eq!(kind_common.label(), "common");
        assert!(!fallback_called);

        // NVIDIA nvEncMFTH265.dll rejects CODECAPI_AVEncCommonLowLatency -> falls back cleanly.
        let kind_fallback = apply_low_latency_with_fallback(|| false, || true);
        assert_eq!(kind_fallback, LowLatencyApiKind::AvLowLatencyMode);
        assert!(kind_fallback.is_enabled());
        assert_eq!(kind_fallback.label(), "av_low_lat");

        let kind_none = apply_low_latency_with_fallback(|| false, || false);
        assert_eq!(kind_none, LowLatencyApiKind::None);
        assert!(!kind_none.is_enabled());
        assert_eq!(kind_none.label(), "false");
    }

    #[test]
    fn quality_tuning_lifts_max_ref_to_4_with_fail_soft_fallback_and_wan_qp_gir() {
        let lan = plan_mf_quality_tuning(60, false);
        assert_eq!(lan.preferred_max_ref, 4);
        assert_eq!(lan.fallback_max_ref, 1);
        assert_eq!(lan.ltr_buffer_control, MF_LTR_BUFFER_CONTROL_AUTO_2);
        assert_eq!(lan.min_qp, 18);
        assert_eq!(lan.max_qp, None);
        assert_eq!(lan.gradual_intra_refresh_frames, None);

        let wan = plan_mf_quality_tuning(60, true);
        assert_eq!(wan.preferred_max_ref, 4);
        assert_eq!(wan.min_qp, 18);
        assert_eq!(wan.max_qp, Some(MF_MAX_QP_WAN));
        assert_eq!(MF_MAX_QP_WAN, 48);
        assert_eq!(wan.gradual_intra_refresh_frames, Some(60));
        // Routine <25% bitrate adjustments must not rewrite CODECAPI_AVEncCommonBufferSize.
        assert!(!should_update_mf_vbv_buffer_size(6_000_000, 6_600_000));
        assert!(!should_update_mf_vbv_buffer_size(6_000_000, 5_000_000));
        assert!(should_update_mf_vbv_buffer_size(6_000_000, 7_500_000));
        assert!(should_update_mf_vbv_buffer_size(6_000_000, 4_500_000));
        assert!(should_update_mf_vbv_buffer_size(0, 4_000_000));
        assert_eq!(
            plan_mf_quality_tuning(120, true).gradual_intra_refresh_frames,
            Some(60)
        );
        assert_eq!(
            plan_mf_quality_tuning(10, true).gradual_intra_refresh_frames,
            Some(15)
        );

        // Accepts 4 immediately when supported.
        let mut seen = Vec::new();
        assert_eq!(
            apply_max_ref_with_fallback(4, 1, |n| {
                seen.push(n);
                n == 4
            }),
            Some(4)
        );
        assert_eq!(seen, vec![4]);

        // Live progressive refinement MaxQP override & restoration.
        assert_eq!(resolve_mf_max_qp_target(60, false, 24), 24);
        assert_eq!(resolve_mf_max_qp_target(60, false, 18), 18);
        assert_eq!(resolve_mf_max_qp_target(60, false, 10), MF_MIN_QP);
        assert_eq!(resolve_mf_max_qp_target(60, false, 0), 51);
        assert_eq!(resolve_mf_max_qp_target(60, true, 0), MF_MAX_QP_WAN);

        // Falls back cleanly to 1 when driver rejects 4.
        seen.clear();
        assert_eq!(
            apply_max_ref_with_fallback(4, 1, |n| {
                seen.push(n);
                n == 1
            }),
            Some(1)
        );
        assert_eq!(seen, vec![4, 1]);

        // Returns None cleanly when both are rejected.
        assert_eq!(apply_max_ref_with_fallback(4, 1, |_| false), None);
    }

    #[test]
    fn vui_descriptor_maps_hdr10_pq_bt2020_and_sdr_bt709_cleanly() {
        let hdr =
            vui_descriptor_for_profile(VideoCodec::Hevc, CaptureColorProfile::Hdr10Bit420PqBt2020);
        assert!(hdr.is_p010);
        assert!(hdr.bt2020_pq);
        assert!(hdr.studio_range);
        assert!(hdr.hevc_main10_profile);

        let sdr10 =
            vui_descriptor_for_profile(VideoCodec::Hevc, CaptureColorProfile::Sdr10Bit420Bt709);
        assert!(sdr10.is_p010);
        assert!(!sdr10.bt2020_pq);
        assert!(sdr10.studio_range);
        assert!(sdr10.hevc_main10_profile);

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

    #[test]
    fn async_mft_pipeline_queues_fifo_outputs_maps_pts_1to1_without_80ms_stall_and_reuses_buffers()
    {
        struct MockAsyncMft {
            events: VecDeque<AsyncMftEventKind>,
            encoded_outputs: VecDeque<(Bytes, Option<u64>)>,
            submitted_samples: Vec<u64>,
            output_cache: PersistentOutputSampleCache<u32, u32>,
            next_handle_id: u32,
            event_wait_calls: Vec<u32>,
        }

        impl MockAsyncMft {
            fn new() -> Self {
                // Deliver METransformNeedInput twice up-front (2-frame pipelined async MFT),
                // then release two METransformHaveOutput events once 2 inputs have been submitted.
                let mut events = VecDeque::new();
                events.push_back(AsyncMftEventKind::NeedInput);
                events.push_back(AsyncMftEventKind::NeedInput);
                Self {
                    events,
                    encoded_outputs: VecDeque::new(),
                    submitted_samples: Vec::new(),
                    output_cache: PersistentOutputSampleCache::new(),
                    next_handle_id: 1,
                    event_wait_calls: Vec::new(),
                }
            }
        }

        impl MftPipelineBackend for MockAsyncMft {
            type Sample = u64;

            fn is_async(&self) -> bool {
                true
            }

            fn process_input(&mut self, sample: &Self::Sample) -> Result<()> {
                self.submitted_samples.push(*sample);
                if self.submitted_samples.len() == 2 {
                    // Simulate a pipelined hardware encoder that buffers frame 1 and emits BOTH
                    // frame 1 and frame 2 outputs when frame 2 arrives, omitting GetSampleTime on
                    // one output to prove FIFO input->output PTS correlation works even when driver
                    // timestamps are missing.
                    self.encoded_outputs
                        .push_back((Bytes::from_static(b"\x00\x00\x00\x01\x65idr-1"), None));
                    self.encoded_outputs
                        .push_back((Bytes::from_static(b"\x00\x00\x00\x01\x41p-2"), Some(26_666)));
                    self.events.push_back(AsyncMftEventKind::HaveOutput);
                    self.events.push_back(AsyncMftEventKind::HaveOutput);
                    self.events.push_back(AsyncMftEventKind::NeedInput);
                } else if self.submitted_samples.len() >= 3 {
                    let idx = self.submitted_samples.len();
                    self.encoded_outputs.push_back((
                        Bytes::from(format!("\x00\x00\x00\x01\x41p-{idx}")),
                        Some(*sample),
                    ));
                    self.events.push_back(AsyncMftEventKind::HaveOutput);
                    self.events.push_back(AsyncMftEventKind::NeedInput);
                }
                Ok(())
            }

            fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>> {
                // Exercise persistent output sample reuse on every ProcessOutput call.
                let next_id = &mut self.next_handle_id;
                let _ = self.output_cache.acquire_or_create(
                    512 * 1024,
                    |_, _| true,
                    |_cap| {
                        let id = *next_id;
                        *next_id += 1;
                        Ok((id, id))
                    },
                )?;
                Ok(self.encoded_outputs.pop_front())
            }

            fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>> {
                self.event_wait_calls.push(timeout_ms);
                if let Some(ev) = self.events.pop_front() {
                    return Ok(Some(ev));
                }
                // Even if the caller asks to wait, sleep only the requested timeout so an accidental
                // 80ms stall fails the <10ms tick assertion immediately.
                if timeout_ms > 0 {
                    std::thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
                }
                Ok(None)
            }
        }

        let mut mft = MockAsyncMft::new();
        let mut pipeline = AsyncMftPipelineState::new();
        let mut cpu_ring: PersistentInputRing<u32, u32> = PersistentInputRing::default();
        let mut dxgi_cache: PersistentDxgiSampleCache<u32, u32> =
            PersistentDxgiSampleCache::default();
        let mut next_in_id = 100u32;

        // Tick 1: submits frame 1 (pts=10_000). MFT already queued a 2nd NeedInput and buffers
        // output -> MUST return None within the bounded <= ASYNC_MFT_POST_SUBMIT_WAIT_MS window
        // (NOT an 80ms stall!).
        let t1 = Instant::now();
        let out1 = pipeline
            .submit_and_poll(&mut mft, &10_000, 10_000, 80)
            .unwrap();
        let elapsed1 = t1.elapsed();
        assert!(out1.is_none());
        let tick1_wait_ms: u32 = mft.event_wait_calls.iter().copied().sum();
        assert!(
            tick1_wait_ms <= ASYNC_MFT_POST_SUBMIT_WAIT_MS,
            "pipelined Tick 1 total wait budget must be <= {ASYNC_MFT_POST_SUBMIT_WAIT_MS}ms, got {tick1_wait_ms}ms ({:?})",
            mft.event_wait_calls
        );
        assert!(
            elapsed1 < Duration::from_millis(40),
            "pipelined Tick 1 must never stall 80ms, took {elapsed1:?}"
        );
        assert_eq!(pipeline.pending_need_input(), 1);
        assert_eq!(pipeline.in_flight_count(), 1);

        // Tick 2: submits frame 2 (pts=26_666). MFT emits TWO METransformHaveOutput events!
        // Both MUST be preserved in FIFO order with exact 1:1 PTS mapping (zero overwrites).
        let t2 = Instant::now();
        let first = pipeline
            .submit_and_poll(&mut mft, &26_666, 26_666, 80)
            .unwrap()
            .expect("first pipelined output must arrive on Tick 2");
        let elapsed2 = t2.elapsed();
        assert!(
            elapsed2 < Duration::from_millis(10),
            "Tick 2 must return in <10ms, took {elapsed2:?}"
        );
        assert_eq!(first.payload.as_ref(), b"\x00\x00\x00\x01\x65idr-1");
        assert_eq!(first.pts_us, 10_000, "first output must carry frame 1 PTS");

        assert!(pipeline.has_queued_output());
        let second = pipeline
            .pop_queued_output()
            .expect("second output must remain queued without being overwritten");
        assert_eq!(second.payload.as_ref(), b"\x00\x00\x00\x01\x41p-2");
        assert_eq!(
            second.pts_us, 26_666,
            "second output must carry frame 2 PTS"
        );
        assert!(!pipeline.has_queued_output());
        assert_eq!(pipeline.in_flight_count(), 0);

        // Verify steady-state O(1) persistent buffer reuse across 300 frames for CPU input pool,
        // DXGI 3-slot input cache, and output sample cache — AND verify in-flight samples
        // (is_exclusive == false) are NEVER overwritten!
        let mut in_flight_cpu_id: Option<u32> = None;
        let tex_ptrs = [0x1000usize, 0x2000usize, 0x3000usize];
        for i in 0..300u64 {
            let pts = 40_000 + i * 8_333;
            let (cpu_s, _) = cpu_ring
                .acquire_or_create(
                    1920 * 1080 * 3 / 2,
                    |s, _| Some(*s) != in_flight_cpu_id,
                    |_cap| {
                        let id = next_in_id;
                        next_in_id += 1;
                        Ok((id, id))
                    },
                )
                .unwrap();
            assert_ne!(
                Some(cpu_s),
                in_flight_cpu_id,
                "pool must NEVER hand out an in-flight buffer still held by the MFT"
            );
            in_flight_cpu_id = Some(cpu_s);

            let _ = dxgi_cache
                .get_or_create(
                    tex_ptrs[(i as usize) % YUV_RING_SLOTS],
                    |_, _| true,
                    || {
                        let id = next_in_id;
                        next_in_id += 1;
                        Ok((id, id))
                    },
                )
                .unwrap();
            let got = pipeline.submit_and_poll(&mut mft, &pts, pts, 80).unwrap();
            assert_eq!(got.map(|out| out.pts_us), Some(pts));
        }
        assert_eq!(
            cpu_ring.alloc_count(),
            2,
            "1-frame-in-flight CPU input pool must stabilize at O(1) = 2 allocations across 300 frames"
        );
        assert_eq!(
            dxgi_cache.alloc_count(),
            DXGI_INPUT_SAMPLE_CACHE_SLOTS,
            "DXGI input cache must allocate O(1) slots"
        );
        assert_eq!(
            mft.output_cache.alloc_count(),
            1,
            "output sample cache must allocate exactly 1 persistent buffer"
        );
        let (dxgi_busy, _) = dxgi_cache
            .get_or_create(
                tex_ptrs[0],
                |_, _| false,
                || {
                    let id = next_in_id;
                    next_in_id += 1;
                    Ok((id, id))
                },
            )
            .unwrap();
        let (dxgi_idle, _) = dxgi_cache
            .get_or_create(
                tex_ptrs[0],
                |_, _| true,
                || panic!("released DXGI slot must be reused without allocating"),
            )
            .unwrap();
        assert_ne!(dxgi_busy, dxgi_idle);
        // Ensure zero 80ms wait calls were ever made during steady-state pipelining.
        assert!(
            mft.event_wait_calls
                .iter()
                .all(|&w| w <= ASYNC_MFT_POST_SUBMIT_WAIT_MS),
            "pipelined async ticks must never wait 80ms: {:?}",
            mft.event_wait_calls
        );
    }

    #[test]
    fn async_mft_nvenc_harvests_same_tick_output_despite_pending_need_input_and_early_events() {
        struct NvencLikeAsyncMft {
            /// Simulated clock in microseconds so async arrival timing (0.2ms Other, 0.4ms
            /// NeedInput, 2.0ms HaveOutput) is deterministic even on 15.6ms-tick Windows runners.
            now_us: u64,
            scheduled_events: VecDeque<(u64, AsyncMftEventKind)>,
            encoded_outputs: VecDeque<(Bytes, Option<u64>)>,
            event_wait_calls: Vec<u32>,
        }

        impl NvencLikeAsyncMft {
            fn new() -> Self {
                // NVENC advertises >=2 input tokens up front for pipelining so after ProcessInput
                // `pending_need_input` is STILL >= 1!
                let mut scheduled_events = VecDeque::new();
                scheduled_events.push_back((0, AsyncMftEventKind::NeedInput));
                scheduled_events.push_back((0, AsyncMftEventKind::NeedInput));
                Self {
                    now_us: 0,
                    scheduled_events,
                    encoded_outputs: VecDeque::new(),
                    event_wait_calls: Vec::new(),
                }
            }
        }

        impl MftPipelineBackend for NvencLikeAsyncMft {
            type Sample = u64;

            fn is_async(&self) -> bool {
                true
            }

            fn process_input(&mut self, sample: &Self::Sample) -> Result<()> {
                let submitted_at = self.now_us;
                // Simulate NVENC emitting an intervening Other (0.2ms) and NeedInput (0.4ms),
                // followed by HaveOutput at 2.0ms — previously skipped when `pending_need_input >= 1`
                // or when only a single `next_event` call ran!
                self.scheduled_events
                    .push_back((submitted_at + 200, AsyncMftEventKind::Other(0x9999)));
                self.scheduled_events
                    .push_back((submitted_at + 400, AsyncMftEventKind::NeedInput));
                self.scheduled_events
                    .push_back((submitted_at + 2_000, AsyncMftEventKind::HaveOutput));
                self.encoded_outputs.push_back((
                    Bytes::from(format!("\x00\x00\x00\x01\x41nvenc-frame-{sample}")),
                    Some(*sample),
                ));
                Ok(())
            }

            fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>> {
                Ok(self.encoded_outputs.pop_front())
            }

            fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>> {
                self.event_wait_calls.push(timeout_ms);
                let deadline_us = self.now_us + u64::from(timeout_ms) * 1_000;
                if let Some(&(ready_at, _)) = self.scheduled_events.front()
                    && ready_at <= deadline_us
                {
                    if ready_at > self.now_us {
                        self.now_us = ready_at;
                    }
                    return Ok(self.scheduled_events.pop_front().map(|(_, ev)| ev));
                }
                self.now_us = deadline_us;
                Ok(None)
            }
        }

        let mut mft = NvencLikeAsyncMft::new();
        let mut pipeline = AsyncMftPipelineState::new();

        for i in 1..=5u64 {
            let pts = i * 16_667;
            let out = pipeline
                .submit_and_poll(&mut mft, &pts, pts, 80)
                .unwrap()
                .expect("NVENC output arriving within 2ms MUST be harvested on the SAME call");
            assert_eq!(out.pts_us, pts);
            assert_eq!(
                out.payload.as_ref(),
                format!("\x00\x00\x00\x01\x41nvenc-frame-{pts}").as_bytes()
            );
            assert_eq!(pipeline.in_flight_count(), 0);
            assert!(
                pipeline.pending_need_input() >= 1,
                "intervening NeedInput token must be preserved"
            );
        }

        // Verify post-submit wait actually engaged (>0ms wait calls) and stayed strictly bounded.
        assert!(
            mft.event_wait_calls.iter().any(|&w| w > 0),
            "post-submit wait loop must engage for async 2ms HaveOutput: {:?}",
            mft.event_wait_calls
        );
        assert!(
            mft.event_wait_calls
                .iter()
                .all(|&w| w <= ASYNC_MFT_POST_SUBMIT_WAIT_MS),
            "post-submit waits must never exceed ASYNC_MFT_POST_SUBMIT_WAIT_MS: {:?}",
            mft.event_wait_calls
        );
    }

    #[test]
    fn apply_gop_with_fallback_cascades_cleanly_when_driver_caps_wan_gop() {
        // 1. Driver accepts full 30s WAN GOP (1800 @ 60fps).
        let mut tried = Vec::new();
        assert_eq!(
            apply_gop_with_fallback(1_800, |v| {
                tried.push(v);
                v <= 1_800
            }),
            Some(1_800)
        );
        assert_eq!(tried, vec![1_800]);

        // 2. Driver caps GOP <= 300 (5s @ 60fps) -> cascades cleanly instead of silent 1s default!
        let mut tried_300 = Vec::new();
        assert_eq!(
            apply_gop_with_fallback(1_800, |v| {
                tried_300.push(v);
                v <= 300
            }),
            Some(300)
        );
        assert_eq!(tried_300, vec![1_800, 1_200, 600, 300]);

        // 3. Driver caps GOP <= 255 (8-bit driver register cap).
        assert_eq!(apply_gop_with_fallback(3_600, |v| v <= 255), Some(255));

        // 4. Driver rejects CODECAPI_AVEncMPVGOPSize altogether -> returns None, NEVER passes 0.
        let mut tried_all = Vec::new();
        assert_eq!(
            apply_gop_with_fallback(1_800, |v| {
                tried_all.push(v);
                false
            }),
            None
        );
        assert!(
            tried_all.iter().all(|&v| v >= 120),
            "must never pass 0 (MF 1-second default) to CODECAPI_AVEncMPVGOPSize: {tried_all:?}"
        );
    }

    #[test]
    fn exam_rc5_mft_lazy_tiered_enum_skips_software_pass_when_hw_succeeds() {
        // Reproduces v0.9.0-rc.5 field log (2026-12-30T09:17:19Z..09:17:51Z = 31.8s and
        // 09:21:11Z..09:21:33Z = 21.3s inside MfEncoderSession::open): eager Pass 3
        // MFTEnumEx(sw_all) triggered Windows 11 AppX/DCOM stalls even though Pass 1 NVENC
        // succeeded immediately!

        // 1. When SameAdapterHardware succeeds, AnyAdapterHardware & Software MUST NEVER be enumerated!
        let mut enumerated = Vec::new();
        let res = try_open_mft_tiers_lazy(
            mft_enum_tiers(true),
            |tier| {
                enumerated.push(tier);
                match tier {
                    MftEnumTier::SameAdapterHardware => vec![(Some(1u32), "nvenc-primary")],
                    MftEnumTier::AnyAdapterHardware => vec![(Some(2u32), "igpu-secondary")],
                    MftEnumTier::Software => {
                        panic!("Software tier MUST NOT be enumerated when HW succeeds")
                    }
                }
            },
            |_tier, cand| Ok::<&str, &str>(cand),
            || false,
        );
        let (picked, tier) = res.expect("Pass 1 HW should succeed");
        assert_eq!(picked, "nvenc-primary");
        assert_eq!(tier, MftEnumTier::SameAdapterHardware);
        assert_eq!(enumerated, vec![MftEnumTier::SameAdapterHardware]);

        // 2. When SameAdapterHardware fails (e.g. NVENC session limit), deduplicates CLSID and
        //    falls through cleanly to AnyAdapterHardware without touching Software if Tier 2 works.
        let mut enumerated_t2 = Vec::new();
        let mut tried_cands = Vec::new();
        let res2 = try_open_mft_tiers_lazy(
            mft_enum_tiers(true),
            |tier| {
                enumerated_t2.push(tier);
                match tier {
                    MftEnumTier::SameAdapterHardware => vec![(Some(1u32), "nvenc-busy")],
                    MftEnumTier::AnyAdapterHardware => {
                        vec![(Some(1u32), "nvenc-dup"), (Some(2u32), "qsv-hw")]
                    }
                    MftEnumTier::Software => {
                        panic!("Software tier MUST NOT be enumerated when AnyAdapter HW succeeds")
                    }
                }
            },
            |_tier, cand| {
                tried_cands.push(cand);
                if cand == "qsv-hw" {
                    Ok(cand)
                } else {
                    Err("busy")
                }
            },
            || false,
        );
        let (picked2, tier2) = res2.expect("Tier 2 HW should succeed");
        assert_eq!(picked2, "qsv-hw");
        assert_eq!(tier2, MftEnumTier::AnyAdapterHardware);
        assert_eq!(
            enumerated_t2,
            vec![
                MftEnumTier::SameAdapterHardware,
                MftEnumTier::AnyAdapterHardware
            ]
        );
        assert_eq!(
            tried_cands,
            vec!["nvenc-busy", "qsv-hw"],
            "duplicate CLSID from Tier 1 must be skipped in Tier 2"
        );

        // 3. Cooperative cancellation aborts BEFORE touching later tiers or remaining candidates.
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let mut enumerated_cancel = Vec::new();
        let res3 = try_open_mft_tiers_lazy(
            mft_enum_tiers(true),
            |tier| {
                enumerated_cancel.push(tier);
                vec![(Some(1u32), "c1"), (Some(2u32), "c2")]
            },
            |_tier, cand| {
                if cand == "c1" {
                    cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Err::<(), _>("failed")
            },
            || cancelled.load(std::sync::atomic::Ordering::Relaxed),
        );
        assert!(matches!(res3, Err(MftLazyOpenError::Cancelled)));
        assert_eq!(enumerated_cancel, vec![MftEnumTier::SameAdapterHardware]);
    }

    #[test]
    fn exam_rc7_lan_30s_gop_and_bounded_high_bitrate_vbv() {
        // Reproduces v0.9.0-rc.6 90-min RTX 4070 Ti SUPER 2560x1440@60Hz LAN field log:
        // 3s LAN GOP emitted 1,559 unrequested periodic IDRs with 500-744 KB spikes (1.56 MiB VBV)
        // overflowing 10GbE->2.5GbE switch egress buffers (2,264 drops).

        // 1. Both LAN and WAN use 30s GOP (clamped 450..=3600) so reliable QUIC LAN relies on
        //    explicit RequestKeyframe/PLI instead of periodic 3s IDR bursts.
        for fps in [15u32, 30, 60, 120, 240] {
            let lan_gop = compute_mf_gop_frames(fps, false);
            let wan_gop = compute_mf_gop_frames(fps, true);
            assert_eq!(lan_gop, wan_gop, "LAN and WAN GOP must align at {fps}fps");
            assert!((450..=3_600).contains(&lan_gop));
            assert_eq!(compute_live_gop_update(false, true, fps), None);
            assert_eq!(compute_live_gop_update(true, false, fps), None);
        }
        assert_eq!(compute_mf_gop_frames(60, false), 1_800);

        // 2. High-bitrate 35–60 Mbps VBV stays strictly <= 256 KiB while preserving the
        //    180 KiB floor on 2 Mbps WAN and remaining monotonically non-decreasing across rates.
        let (_, _, vbv_2m) = compute_mf_vbv_caps(2_000_000);
        let (_, _, vbv_35m) = compute_mf_vbv_caps(35_000_000);
        let (_, _, vbv_40m) = compute_mf_vbv_caps(40_000_000);
        let (_, _, vbv_50m) = compute_mf_vbv_caps(50_000_000);
        let (_, _, vbv_60m) = compute_mf_vbv_caps(60_000_000);
        assert_eq!(vbv_2m, 180 * 1024);
        assert!(
            vbv_50m <= 256 * 1024,
            "50 Mbps VBV must be <= 256 KiB, got {vbv_50m}"
        );
        assert_eq!(vbv_35m, 256 * 1024);
        assert_eq!(vbv_40m, 256 * 1024);
        assert_eq!(vbv_50m, 256 * 1024);
        assert_eq!(vbv_60m, 256 * 1024);

        let mut prev_vbv = 0u32;
        for kbps in [
            500u32, 2_000, 6_000, 8_000, 10_000, 16_000, 25_000, 35_000, 40_000, 50_000, 60_000,
        ] {
            let (_, _, vbv) = compute_mf_vbv_caps(kbps * 1_000);
            assert!(
                vbv >= prev_vbv,
                "VBV must be monotonically non-decreasing at {kbps}kbps: {vbv} < {prev_vbv}"
            );
            assert!(vbv >= MF_MIN_VBV_BUFFER_BYTES);
            assert!(vbv <= MF_MAX_VBV_BUFFER_BYTES);
            prev_vbv = vbv;
        }
    }

    #[test]
    fn exam_rc8_lan_vbv_cap_bounds_cold_start_bursts_while_preserving_wan() {
        // Reproduces v0.9.0-rc.7 field logs: at 35–40 Mbps LAN with 768 KiB VBV, NVENC emitted
        // 503,028 B and 448,792 B first-frame IDRs (~12x avg 120fps frame), triggering immediate
        // Wi-Fi packet loss (`lost=84/546`, `lost=92/578`).
        assert_eq!(MF_MIN_VBV_BUFFER_BYTES, 180 * 1024);
        assert_eq!(MF_MAX_VBV_BUFFER_BYTES, 256 * 1024);

        // WAN rates (<= 8 Mbps) preserve exact prior VBV behavior.
        assert_eq!(compute_mf_vbv_caps(500_000).2, 180 * 1024);
        assert_eq!(compute_mf_vbv_caps(2_000_000).2, 180 * 1024);
        assert_eq!(compute_mf_vbv_caps(6_000_000).2, 187_500);
        assert_eq!(compute_mf_vbv_caps(8_000_000).2, 250_000);

        // High-bitrate LAN (35–60 Mbps) stays strictly <= 256 KiB (3x tighter than rc.7's 768 KiB)
        // while keeping full mean_bps and 1.35x peak rate headroom for sustained quality.
        for lan_bps in [35_000_000u32, 40_000_000, 50_000_000, 60_000_000] {
            let (mean, max, vbv) = compute_mf_vbv_caps(lan_bps);
            assert_eq!(mean, lan_bps);
            assert!(max >= mean);
            assert_eq!(vbv, 256 * 1024);
        }
    }

    #[test]
    fn exam_rc8_hw_mft_clsid_cache_skips_enum_on_drs_switch_and_invalidates_on_failure() {
        // Reproduces v0.9.0-rc.7 field logs where every DRS resolution switch and portrait/landscape
        // flip paid 390–435ms inside `MFTEnum2` (`SameAdapterHardware` enum).
        let cache: Mutex<HwMftClsidCache<u32>> = Mutex::new(HwMftClsidCache::new());
        let key_hevc_sdr = HwMftCacheKey {
            adapter_luid: Some(0x0000_0000_0001_2345),
            codec: VideoCodec::Hevc,
            is_ten_bit: false,
        };
        let key_hevc_hdr = HwMftCacheKey {
            adapter_luid: Some(0x0000_0000_0001_2345),
            codec: VideoCodec::Hevc,
            is_ten_bit: true,
        };
        let key_h264_sdr = HwMftCacheKey {
            adapter_luid: Some(0x0000_0000_0001_2345),
            codec: VideoCodec::H264,
            is_ten_bit: false,
        };
        let key_other_gpu = HwMftCacheKey {
            adapter_luid: Some(0x0000_0000_0009_9999),
            codec: VideoCodec::Hevc,
            is_ten_bit: false,
        };

        // 1. Cold open: cache miss runs SameAdapterHardware enumeration and caches winning CLSID.
        let mut enum_calls = 0usize;
        let (out1, tier1, outcome1) = try_open_mft_with_cache(
            &cache,
            key_hevc_sdr,
            mft_enum_tiers(true),
            |_entry| panic!("cold open must not invoke open_cached"),
            |tier| {
                enum_calls += 1;
                assert_eq!(tier, MftEnumTier::SameAdapterHardware);
                vec![(Some(0xAA01u32), "nvenc-hevc")]
            },
            |_tier, cand| Ok::<(&str, bool), &str>((cand, true)),
            || false,
        )
        .expect("cold open should succeed");
        assert_eq!(out1, "nvenc-hevc");
        assert_eq!(tier1, MftEnumTier::SameAdapterHardware);
        assert_eq!(outcome1, MftCacheOutcome::Miss);
        assert_eq!(enum_calls, 1);

        // 2. Subsequent DRS switches & rotations hit the cached CLSID with ZERO enumeration calls.
        let mut direct_opens = 0usize;
        for _ in 0..3 {
            let (out, tier, outcome) = try_open_mft_with_cache(
                &cache,
                key_hevc_sdr,
                mft_enum_tiers(true),
                |entry| {
                    direct_opens += 1;
                    assert_eq!(entry.clsid, 0xAA01);
                    assert_eq!(entry.tier, MftEnumTier::SameAdapterHardware);
                    assert!(entry.expect_dxgi_zero_copy);
                    Ok::<&str, CachedOpenFailure>("nvenc-hevc-cached")
                },
                |_tier| panic!("cache hit MUST skip MFTEnum2 completely"),
                |_tier, _cand: &str| -> std::result::Result<(&str, bool), &str> {
                    panic!("cache hit MUST skip IMFActivate path")
                },
                || false,
            )
            .expect("cached open should succeed");
            assert_eq!(out, "nvenc-hevc-cached");
            assert_eq!(tier, MftEnumTier::SameAdapterHardware);
            assert_eq!(outcome, MftCacheOutcome::Hit);
        }
        assert_eq!(direct_opens, 3);

        // 3. Different codec, bit-depth (10-bit vs 8-bit), and adapter LUID keys are isolated.
        {
            let guard = cache.lock().unwrap();
            assert!(guard.get(key_hevc_sdr).is_some());
            assert!(guard.get(key_hevc_hdr).is_none());
            assert!(guard.get(key_h264_sdr).is_none());
            assert!(guard.get(key_other_gpu).is_none());
        }

        // 4. Configure/transient failure on cached CLSID invalidates the entry and falls back to
        //    tiered enumeration, caching the newly working hardware CLSID.
        let mut fallback_enums = Vec::new();
        let (out_fb, tier_fb, outcome_fb) = try_open_mft_with_cache(
            &cache,
            key_hevc_sdr,
            mft_enum_tiers(true),
            |entry| {
                assert_eq!(entry.clsid, 0xAA01);
                Err::<&str, CachedOpenFailure>(CachedOpenFailure::ConfigureOrTransient)
            },
            |tier| {
                fallback_enums.push(tier);
                match tier {
                    MftEnumTier::SameAdapterHardware => vec![(Some(0xAA01u32), "nvenc-busy")],
                    MftEnumTier::AnyAdapterHardware => vec![(Some(0xBB02u32), "qsv-hevc")],
                    MftEnumTier::Software => panic!("software tier should not be reached"),
                }
            },
            |_tier, cand| {
                if cand == "qsv-hevc" {
                    Ok((cand, true))
                } else {
                    Err("still busy")
                }
            },
            || false,
        )
        .expect("fallback should succeed on Tier 2 HW");
        assert_eq!(out_fb, "qsv-hevc");
        assert_eq!(tier_fb, MftEnumTier::AnyAdapterHardware);
        assert_eq!(outcome_fb, MftCacheOutcome::InvalidatedFallback);
        assert_eq!(
            fallback_enums,
            vec![
                MftEnumTier::SameAdapterHardware,
                MftEnumTier::AnyAdapterHardware
            ]
        );
        assert_eq!(
            cache.lock().unwrap().get(key_hevc_sdr).map(|e| e.clsid),
            Some(0xBB02)
        );

        // 5. DirectCreateUnsupported (e.g. REGDB_E_CLASSNOTREG for IMFActivate-only proxy MFT)
        //    invalidates the entry AND prevents re-caching that CLSID on fallback.
        let (out_proxy, tier_proxy, outcome_proxy) = try_open_mft_with_cache(
            &cache,
            key_hevc_sdr,
            mft_enum_tiers(true),
            |entry| {
                assert_eq!(entry.clsid, 0xBB02);
                Err::<&str, CachedOpenFailure>(CachedOpenFailure::DirectCreateUnsupported)
            },
            |_tier| vec![(Some(0xBB02u32), "proxy-hw-mft")],
            |_tier, cand| Ok::<(&str, bool), &str>((cand, true)),
            || false,
        )
        .expect("IMFActivate fallback should succeed");
        assert_eq!(out_proxy, "proxy-hw-mft");
        assert_eq!(tier_proxy, MftEnumTier::SameAdapterHardware);
        assert_eq!(outcome_proxy, MftCacheOutcome::InvalidatedFallback);
        assert!(
            cache.lock().unwrap().get(key_hevc_sdr).is_none(),
            "CLSID that failed CoCreateInstance with DirectCreateUnsupported must not re-poison cache"
        );

        // 6. Software fallback MUST NEVER be cached.
        let (out_sw, tier_sw, outcome_sw) = try_open_mft_with_cache(
            &cache,
            key_h264_sdr,
            mft_enum_tiers(true),
            |_entry| panic!("no cached entry for H264"),
            |tier| match tier {
                MftEnumTier::Software => vec![(Some(0xCC03u32), "ms-sw-h264")],
                _ => Vec::new(),
            },
            |_tier, cand| Ok::<(&str, bool), &str>((cand, false)),
            || false,
        )
        .expect("software fallback should succeed");
        assert_eq!(out_sw, "ms-sw-h264");
        assert_eq!(tier_sw, MftEnumTier::Software);
        assert_eq!(outcome_sw, MftCacheOutcome::Miss);
        assert!(
            cache.lock().unwrap().get(key_h264_sdr).is_none(),
            "Software tier must never be inserted into the hardware MFT CLSID cache"
        );

        // 7. Cooperative cancellation aborts before touching cache or enumeration.
        let cancel_res = try_open_mft_with_cache(
            &cache,
            key_hevc_sdr,
            mft_enum_tiers(true),
            |_entry| panic!("cancelled call must not invoke open_cached"),
            |_tier| panic!("cancelled call must not enumerate"),
            |_tier, _cand: &str| Ok::<(&str, bool), &str>(("never", false)),
            || true,
        );
        assert!(matches!(cancel_res, Err(MftLazyOpenError::Cancelled)));
    }

    #[test]
    fn exam_rc7_async_mft_preserves_submitted_at_waits_bounded_and_defers_force_keyframe() {
        // Part 1: Delayed output drained via bounded `poll_ready_output_wait(2ms)` MUST preserve
        // the exact original `submitted_at` Instant, preserve intervening NeedInput tokens, and
        // wake immediately when HaveOutput arrives without exceeding the 2ms wait cap.
        struct DelayedAsyncMft {
            now_us: u64,
            scheduled_events: VecDeque<(u64, AsyncMftEventKind)>,
            encoded_outputs: VecDeque<(Bytes, Option<u64>)>,
            wait_calls: Vec<u32>,
            trace: Vec<&'static str>,
        }

        impl MftPipelineBackend for DelayedAsyncMft {
            type Sample = u64;

            fn is_async(&self) -> bool {
                true
            }

            fn prepare_keyframe(&mut self) {
                self.trace.push("prepare_keyframe");
            }

            fn process_input(&mut self, sample: &Self::Sample) -> Result<()> {
                self.trace.push("process_input");
                // Output arrives at +5.2ms (past the 4ms post-submit wait -> requires subsequent
                // `poll_ready_output_wait(2)` drain!). Intervening NeedInput arrives at +4.4ms.
                let base = self.now_us;
                self.scheduled_events
                    .push_back((base + 4_400, AsyncMftEventKind::NeedInput));
                self.scheduled_events
                    .push_back((base + 5_200, AsyncMftEventKind::HaveOutput));
                self.encoded_outputs.push_back((
                    Bytes::from_static(b"\x00\x00\x00\x01\x65delayed-idr"),
                    Some(*sample),
                ));
                Ok(())
            }

            fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>> {
                Ok(self.encoded_outputs.pop_front())
            }

            fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>> {
                self.wait_calls.push(timeout_ms);
                let deadline_us = self.now_us + u64::from(timeout_ms) * 1_000;
                if let Some(&(ready_at, _)) = self.scheduled_events.front()
                    && ready_at <= deadline_us
                {
                    if ready_at > self.now_us {
                        self.now_us = ready_at;
                    }
                    return Ok(self.scheduled_events.pop_front().map(|(_, ev)| ev));
                }
                self.now_us = deadline_us;
                Ok(None)
            }
        }

        let mut backend = DelayedAsyncMft {
            now_us: 0,
            scheduled_events: VecDeque::from([AsyncMftEventKind::NeedInput].map(|e| (0, e))),
            encoded_outputs: VecDeque::new(),
            wait_calls: Vec::new(),
            trace: Vec::new(),
        };
        let mut pipeline = AsyncMftPipelineState::new();
        let submitted_t0 = Instant::now()
            .checked_sub(Duration::from_millis(50))
            .unwrap_or_else(Instant::now);

        // Tick 1: submits with force_keyframe=true; post-submit wait (4ms) expires before +5.2ms.
        let first = pipeline
            .submit_and_poll_at(&mut backend, &16_667, 16_667, submitted_t0, true, 80)
            .unwrap();
        assert!(first.is_none());
        assert_eq!(pipeline.in_flight_count(), 1);
        assert_eq!(
            backend.trace,
            vec!["prepare_keyframe", "process_input"],
            "prepare_keyframe must execute immediately before process_input once NeedInput is held"
        );

        // Tick 2 (`NoFrame` with in_flight > 0): bounded `poll_ready_output_wait(2ms)` wakes at
        // +5.2ms (1.2ms into the 2ms wait), preserves the intervening NeedInput token, and returns
        // the EXACT `submitted_t0` timestamp rather than the late drain time!
        backend.wait_calls.clear();
        let drained = pipeline
            .poll_ready_output_wait(&mut backend, ASYNC_MFT_IDLE_DRAIN_WAIT_MS)
            .unwrap()
            .expect("delayed NVENC output at +5.2ms must drain during bounded 2ms kernel wait");
        assert_eq!(drained.pts_us, 16_667);
        assert_eq!(
            drained.submitted_at, submitted_t0,
            "drained output must preserve exact original submission Instant"
        );
        assert_eq!(pipeline.in_flight_count(), 0);
        assert_eq!(
            pipeline.pending_need_input(),
            1,
            "intervening NeedInput token must be preserved during poll_ready_output_wait"
        );
        assert!(
            backend
                .wait_calls
                .iter()
                .all(|&w| w <= ASYNC_MFT_IDLE_DRAIN_WAIT_MS),
            "poll_ready_output_wait must never exceed ASYNC_MFT_IDLE_DRAIN_WAIT_MS: {:?}",
            backend.wait_calls
        );

        // Part 2: When NO `NeedInput` arrives before timeout, `prepare_keyframe` MUST NOT be called
        // (never leaves stale CODECAPI_AVEncVideoForceKeyFrame on an unaccepted sample!).
        struct StarvedAsyncMft {
            prepare_keyframe_calls: u32,
            process_input_calls: u32,
        }
        impl MftPipelineBackend for StarvedAsyncMft {
            type Sample = u64;
            fn is_async(&self) -> bool {
                true
            }
            fn prepare_keyframe(&mut self) {
                self.prepare_keyframe_calls += 1;
            }
            fn process_input(&mut self, _sample: &Self::Sample) -> Result<()> {
                self.process_input_calls += 1;
                Ok(())
            }
            fn drain_output(&mut self) -> Result<Option<(Bytes, Option<u64>)>> {
                Ok(None)
            }
            fn next_event(&mut self, timeout_ms: u32) -> Result<Option<AsyncMftEventKind>> {
                if timeout_ms > 0 {
                    std::thread::sleep(Duration::from_millis(u64::from(timeout_ms.min(5))));
                }
                Ok(None)
            }
        }

        let mut starved = StarvedAsyncMft {
            prepare_keyframe_calls: 0,
            process_input_calls: 0,
        };
        let mut starved_pipeline = AsyncMftPipelineState::new();
        let res = starved_pipeline
            .submit_and_poll_at(&mut starved, &33_333, 33_333, Instant::now(), true, 20)
            .unwrap();
        assert!(res.is_none());
        assert_eq!(starved.process_input_calls, 0);
        assert_eq!(
            starved.prepare_keyframe_calls, 0,
            "force_keyframe MUST NOT be applied when no NeedInput slot was acquired"
        );
    }

    #[test]
    fn hw_mft_activate_cache_eliminates_repeated_mft_enum_when_cocreateinstance_is_unsupported() {
        // Reproduces NVIDIA NVENC / MF-registered HW MFTs on Windows 11 where bare
        // `CoCreateInstance(&clsid)` returns `REGDB_E_CLASSNOTREG`, previously leaving every
        // rotation/DRS encoder open as `cache=Miss (enum=445ms)`.
        let clsid_cache: Mutex<HwMftClsidCache<u32>> = Mutex::new(HwMftClsidCache::new());
        let activate_cache: Mutex<HwMftActivateCache<&'static str>> =
            Mutex::new(HwMftActivateCache::new());
        let key = HwMftCacheKey {
            adapter_luid: Some(0xDEAD_BEEF),
            codec: VideoCodec::Hevc,
            is_ten_bit: false,
        };

        // 1. Cold open: enumerates once and populates BOTH clsid_cache and activate_cache.
        let mut enum_calls = 0usize;
        let (out1, tier1, outcome1) = try_open_mft_with_clsid_or_activate_cache(
            &clsid_cache,
            &activate_cache,
            key,
            mft_enum_tiers(true),
            |_| unreachable!("cold open has empty clsid cache"),
            |_| unreachable!("cold open has empty activate cache"),
            |tier| {
                enum_calls += 1;
                if tier == MftEnumTier::SameAdapterHardware {
                    vec![(Some(0x1111u32), "nvenc-hevc-activate")]
                } else {
                    vec![]
                }
            },
            |_tier, act| Ok::<_, &'static str>((format!("enum:{act}"), true)),
            || false,
        )
        .unwrap();
        assert_eq!(out1, "enum:nvenc-hevc-activate");
        assert_eq!(tier1, MftEnumTier::SameAdapterHardware);
        assert_eq!(outcome1, MftCacheOutcome::Miss);
        assert_eq!(enum_calls, 1);

        // 2. Open #2: bare CoCreateInstance fails with DirectCreateUnsupported -> blocks CLSID
        //    AND immediately hits the cached IMFActivate with ZERO re-enumeration!
        let mut clsid_attempts = 0usize;
        let mut activate_hits = 0usize;
        let (out2, tier2, outcome2) = try_open_mft_with_clsid_or_activate_cache(
            &clsid_cache,
            &activate_cache,
            key,
            mft_enum_tiers(true),
            |_entry| {
                clsid_attempts += 1;
                Err(CachedOpenFailure::DirectCreateUnsupported)
            },
            |entry| {
                activate_hits += 1;
                Ok::<_, &'static str>(format!("cached-act:{}", entry.activate))
            },
            |_tier| {
                panic!("cached IMFActivate must skip MFTEnum2 when CoCreateInstance is unsupported")
            },
            |_tier, _act| unreachable!(),
            || false,
        )
        .unwrap();
        assert_eq!(out2, "cached-act:nvenc-hevc-activate");
        assert_eq!(tier2, MftEnumTier::SameAdapterHardware);
        assert_eq!(outcome2, MftCacheOutcome::Hit);
        assert_eq!(clsid_attempts, 1);
        assert_eq!(activate_hits, 1);

        // 3. Opens #3..#5 (rotations/DRS switches): jump straight to cached IMFActivate (zero
        //    CoCreateInstance retries, zero MFTEnum2 calls!).
        for _ in 0..3 {
            let (out, tier, outcome) = try_open_mft_with_clsid_or_activate_cache(
                &clsid_cache,
                &activate_cache,
                key,
                mft_enum_tiers(true),
                |_entry| panic!("blocked CLSID must not retry CoCreateInstance"),
                |entry| {
                    activate_hits += 1;
                    Ok::<_, &'static str>(format!("cached-act:{}", entry.activate))
                },
                |_tier| panic!("subsequent rotations must never re-enumerate MFTEnum2"),
                |_tier, _act| unreachable!(),
                || false,
            )
            .unwrap();
            assert_eq!(out, "cached-act:nvenc-hevc-activate");
            assert_eq!(tier, MftEnumTier::SameAdapterHardware);
            assert_eq!(outcome, MftCacheOutcome::Hit);
        }
        assert_eq!(activate_hits, 4);

        // 4. If cached IMFActivate ever fails (e.g. GPU TDR/reset), invalidates cleanly and falls
        //    back to tiered enumeration, refreshing the activate cache.
        let mut fallback_enums = 0usize;
        let (out_tdr, _, outcome_tdr) = try_open_mft_with_clsid_or_activate_cache(
            &clsid_cache,
            &activate_cache,
            key,
            mft_enum_tiers(true),
            |_entry| panic!("blocked CLSID stays blocked"),
            |_entry| Err("gpu_tdr"),
            |tier| {
                fallback_enums += 1;
                if tier == MftEnumTier::SameAdapterHardware {
                    vec![(Some(0x1111u32), "nvenc-hevc-activate-v2")]
                } else {
                    vec![]
                }
            },
            |_tier, act| Ok::<_, &'static str>((format!("enum:{act}"), true)),
            || false,
        )
        .unwrap();
        assert_eq!(out_tdr, "enum:nvenc-hevc-activate-v2");
        assert_eq!(outcome_tdr, MftCacheOutcome::InvalidatedFallback);
        assert_eq!(fallback_enums, 1);
    }

    #[test]
    fn hdr10_prefix_sei_builder_encodes_valid_mdcv_cll_header_and_emulation_prevention() {
        // Verify RBSP -> EBSP emulation prevention on tricky 0x00 0x00 {00..=03} runs.
        let tricky = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x02, 0x00, 0x00, 0x03, 0x80,
        ];
        let ebsp = rbsp_to_ebsp(&tricky);
        // Must never contain raw Annex-B start codes (00 00 00 or 00 00 01).
        for win in ebsp.windows(3) {
            assert_ne!(win, [0x00, 0x00, 0x00], "EBSP leaked 00 00 00: {ebsp:02x?}");
            assert_ne!(win, [0x00, 0x00, 0x01], "EBSP leaked 00 00 01: {ebsp:02x?}");
            assert_ne!(win, [0x00, 0x00, 0x02], "EBSP leaked 00 00 02: {ebsp:02x?}");
        }
        assert_eq!(ebsp_to_rbsp(&ebsp), tricky);

        // Default Display P3 1000/0.005 nits metadata (min_luminance = 50 = 0x00000032 exercises
        // 0x00 0x00 0x00 -> 0x00 0x00 0x03 0x00 emulation prevention inside MDCV!).
        let meta = Hdr10MasteringMetadata::default();
        let nal = build_hevc_hdr10_prefix_sei_nal(&meta);
        assert_eq!(&nal[0..4], &[0x00, 0x00, 0x00, 0x01]);
        assert_eq!(&nal[4..6], &[0x4E, 0x01]); // NAL unit type 39 (PREFIX_SEI_NUT), temporal_id_plus1=1
        assert_eq!((nal[4] >> 1) & 0x3F, 39);
        // EBSP payload after header must contain no start-code emulation.
        for win in nal[6..].windows(3) {
            assert_ne!(win, [0x00, 0x00, 0x00]);
            assert_ne!(win, [0x00, 0x00, 0x01]);
        }

        // Unescape EBSP and verify exact SEI message payloads (137 = 24B, 144 = 4B, 0x80 stop bit).
        let rbsp = ebsp_to_rbsp(&nal[6..]);
        assert_eq!(rbsp.len(), 2 + 24 + 2 + 4 + 1);
        assert_eq!(rbsp[0], 137);
        assert_eq!(rbsp[1], 24);
        assert_eq!(u16::from_be_bytes([rbsp[2], rbsp[3]]), 13_250); // Green X (0.265)
        assert_eq!(u16::from_be_bytes([rbsp[4], rbsp[5]]), 34_500); // Green Y (0.690)
        assert_eq!(u16::from_be_bytes([rbsp[6], rbsp[7]]), 7_500); // Blue X (0.150)
        assert_eq!(u16::from_be_bytes([rbsp[8], rbsp[9]]), 3_000); // Blue Y (0.060)
        assert_eq!(u16::from_be_bytes([rbsp[10], rbsp[11]]), 34_000); // Red X (0.680)
        assert_eq!(u16::from_be_bytes([rbsp[12], rbsp[13]]), 16_000); // Red Y (0.320)
        assert_eq!(u16::from_be_bytes([rbsp[14], rbsp[15]]), 15_635); // White X (D65)
        assert_eq!(u16::from_be_bytes([rbsp[16], rbsp[17]]), 16_450); // White Y (D65)
        assert_eq!(
            u32::from_be_bytes([rbsp[18], rbsp[19], rbsp[20], rbsp[21]]),
            10_000_000
        ); // 1000 nits
        assert_eq!(
            u32::from_be_bytes([rbsp[22], rbsp[23], rbsp[24], rbsp[25]]),
            50
        ); // 0.005 nits
        assert_eq!(rbsp[26], 144);
        assert_eq!(rbsp[27], 4);
        assert_eq!(u16::from_be_bytes([rbsp[28], rbsp[29]]), 1000); // MaxCLL
        assert_eq!(u16::from_be_bytes([rbsp[30], rbsp[31]]), 400); // MaxFALL
        assert_eq!(rbsp[32], 0x80); // rbsp_trailing_bits

        // DXGI_OUTPUT_DESC1 fallback when VDD omits primaries vs live BT.2020 monitor primaries.
        let vdd_omitted = Hdr10MasteringMetadata::from_dxgi_desc1_fields(
            [0.0, 0.0],
            [0.0, 0.0],
            [0.0, 0.0],
            [0.0, 0.0],
            0.0,
            0.0,
            0.0,
        );
        assert_eq!(vdd_omitted, Hdr10MasteringMetadata::DISPLAY_P3_1000_NITS);

        let oled = Hdr10MasteringMetadata::from_dxgi_desc1_fields(
            [0.708, 0.292],
            [0.170, 0.797],
            [0.131, 0.046],
            [0.3127, 0.3290],
            0.0005,
            1400.0,
            600.0,
        );
        assert_eq!(oled.red_x, 35_400);
        assert_eq!(oled.green_y, 39_850);
        assert_eq!(oled.max_luminance, 14_000_000);
        assert_eq!(oled.min_luminance, 5);
        assert_eq!(oled.max_cll, 1400);
        assert_eq!(oled.max_fall, 600);
    }

    #[test]
    fn hdr10_sei_injection_places_prefix_sei_before_idr_is_idempotent_and_zero_cost_on_sdr_or_p() {
        let meta = Hdr10MasteringMetadata::default();
        let vps = [0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0xAA]; // nal_type = 32
        let sps = [0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0xBB]; // nal_type = 33
        let pps = [0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xCC]; // nal_type = 34
        let idr = [0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xDD, 0xEE]; // nal_type = 19 (IDR_W_RADL)

        let mut keyframe = Vec::new();
        keyframe.extend_from_slice(&vps);
        keyframe.extend_from_slice(&sps);
        keyframe.extend_from_slice(&pps);
        keyframe.extend_from_slice(&idr);
        let kf_bytes = Bytes::from(keyframe.clone());

        // 1. SDR or P-frame or H.264 -> untouched (exact same Bytes pointer / len, zero injection).
        let sdr_out = inject_hevc_hdr10_sei_if_needed(
            VideoCodec::Hevc,
            CaptureColorProfile::Sdr8Bit420Bt709,
            true,
            kf_bytes.clone(),
            &meta,
        );
        assert_eq!(sdr_out, kf_bytes);

        let p_out = inject_hevc_hdr10_sei_if_needed(
            VideoCodec::Hevc,
            CaptureColorProfile::Hdr10Bit420PqBt2020,
            false,
            kf_bytes.clone(),
            &meta,
        );
        assert_eq!(p_out, kf_bytes);

        let h264_out = inject_hevc_hdr10_sei_if_needed(
            VideoCodec::H264,
            CaptureColorProfile::Hdr10Bit420PqBt2020,
            true,
            kf_bytes.clone(),
            &meta,
        );
        assert_eq!(h264_out, kf_bytes);

        // 2. HDR10 PQ HEVC keyframe -> injects Prefix SEI right after VPS/SPS/PPS and BEFORE IDR.
        let injected = inject_hevc_hdr10_sei_if_needed(
            VideoCodec::Hevc,
            CaptureColorProfile::Hdr10Bit420PqBt2020,
            true,
            kf_bytes.clone(),
            &meta,
        );
        assert!(injected.len() > kf_bytes.len());
        assert!(hevc_annexb_has_sei_payload_type(&injected, 137));
        assert!(hevc_annexb_has_sei_payload_type(&injected, 144));

        let nal_types: Vec<u8> = scan_annexb_nals(&injected)
            .into_iter()
            .map(|(_, hdr, _)| (injected[hdr] >> 1) & 0x3F)
            .collect();
        assert_eq!(nal_types, vec![32, 33, 34, 39, 19]);

        // 3. Idempotency: calling again on a stream that already carries SEI 137 is a strict no-op.
        let second = inject_hevc_hdr10_sei_if_needed(
            VideoCodec::Hevc,
            CaptureColorProfile::Hdr10Bit420PqBt2020,
            true,
            injected.clone(),
            &meta,
        );
        assert_eq!(second, injected);
    }

    #[test]
    fn apply_mf_bitrate_update_with_only_commits_last_mean_bps_when_mean_set_value_succeeds() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let last_mean = AtomicU32::new(6_000_000);
        let last_vbv = AtomicU32::new(6_000_000);

        // 1. Rejected MeanBitRate when raising 6 Mbps -> 10 Mbps MUST NOT overwrite last_mean_bps.
        let mut attempt1_order = Vec::new();
        let applied1 = apply_mf_bitrate_update_with(&last_mean, &last_vbv, 10_000, |key, _val| {
            attempt1_order.push(key);
            key != BitrateParamKey::MeanBitRate
        });
        assert!(!applied1);
        assert_eq!(
            attempt1_order,
            vec![
                BitrateParamKey::MaxBitRate,
                BitrateParamKey::BufferSize,
                BitrateParamKey::MeanBitRate,
            ]
        );
        assert_eq!(last_mean.load(Ordering::Acquire), 6_000_000);

        // 2. Subsequent downward cut to 4 Mbps still sees true prev_mean = 6 Mbps (decreasing order)
        //    and commits last_mean_bps once MeanBitRate succeeds.
        let mut attempt2_order = Vec::new();
        let applied2 = apply_mf_bitrate_update_with(&last_mean, &last_vbv, 4_000, |key, _val| {
            attempt2_order.push(key);
            true
        });
        assert!(applied2);
        assert_eq!(
            attempt2_order[0],
            BitrateParamKey::MeanBitRate,
            "prev_mean remained 6 Mbps so 4 Mbps cut must lower MeanBitRate before MaxBitRate"
        );
        assert_eq!(last_mean.load(Ordering::Acquire), 4_000_000);
    }

    #[test]
    fn compute_mf_vbv_caps_for_path_uses_120ms_wan_horizon_without_changing_lan() {
        // LAN stays 100% identical to compute_mf_vbv_caps.
        for kbps in [500u32, 2_000, 8_000, 10_000, 35_000] {
            assert_eq!(
                compute_mf_vbv_caps_for_path(kbps * 1_000, false),
                compute_mf_vbv_caps(kbps * 1_000)
            );
        }

        // WAN uses 120ms VBV clamped to [96 KiB, 180 KiB] and tight 1.15x peak up to 15 Mbps.
        let (m_2m, max_2m, vbv_2m) = compute_mf_vbv_caps_for_path(2_000_000, true);
        assert_eq!((m_2m, max_2m, vbv_2m), (2_000_000, 2_300_000, 96 * 1024));

        let (m_8m, max_8m, vbv_8m) = compute_mf_vbv_caps_for_path(8_000_000, true);
        assert_eq!((m_8m, max_8m, vbv_8m), (8_000_000, 9_200_000, 120_000));

        let (m_10m, max_10m, vbv_10m) = compute_mf_vbv_caps_for_path(10_000_000, true);
        assert_eq!((m_10m, max_10m, vbv_10m), (10_000_000, 11_500_000, 150_000));

        let (_, max_20m, vbv_20m) = compute_mf_vbv_caps_for_path(20_000_000, true);
        assert_eq!((max_20m, vbv_20m), (25_000_000, 180 * 1024));
    }
}
