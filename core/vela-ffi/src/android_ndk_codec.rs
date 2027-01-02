#![cfg_attr(not(target_os = "android"), allow(dead_code))]
//! Zero-GC Android NDK `AMediaCodec` hardware video decoder (`libmediandk.so` + `libandroid.so`).
//!
//! Dynamically loaded via `dlopen` / `dlsym` (zero extra Rust crate dependencies) so incoming
//! QUIC video payloads copy straight into native `AMediaCodec_getInputBuffer` memory and render
//! directly to `ANativeWindow` without ever allocating a JVM `byte[]` or triggering ART GC.
//!
//! v0.5 upgrades:
//! - Dedicated native feeder thread (`vela-ndk-feeder`) with bounded latest-IDR queue so Tokio
//!   media workers and Android UI surface callbacks NEVER block on `dequeueInputBuffer` or HAL `configure`.
//! - Disposable-frame gap skipping (zero IDR storm when a disposable frame is dropped on wire or queue).
//! - Coherent `NdkTelemetry` snapshots tied to decoded output, never the latest submitted input.
//! - Honors negotiated `target_fps`, `is_ten_bit` (HEVC Main10), `color_range` (full/limited/auto),
//!   `color_standard`, and `color_transfer` in `AMediaFormat`.
//! - Resets `consecutive_faults = 0` ONLY after the drain thread produces a real decoded output buffer.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{VideoCodec, VideoFrameHeader};
#[cfg(any(target_os = "android", test))]
pub(crate) use vela_transport::playout_pacer::AdaptivePlayoutPacer;
pub(crate) use vela_transport::playout_pacer::PLAYOUT_INTERACTIVE_INPUT_WINDOW_NS;
#[cfg(test)]
pub(crate) use vela_transport::playout_pacer::{
    PLAYOUT_MAX_DELAY_NS, PLAYOUT_MAX_SCHEDULE_AHEAD_NS,
};

use crate::CallbackBarrier;

/// Minimum input buffer size requested from `AMediaCodec` (2 MiB) so large complex desktop IDRs
/// never exceed the codec's default input buffer capacity and trigger keyframe loops.
pub(crate) const MIN_NDK_MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum pending encoded frames buffered in the native feeder queue in passive viewing mode.
pub(crate) const MAX_FEEDER_QUEUE_FRAMES: usize = 3;
/// Vendor-specific `AMediaFormat_setInt32` low-latency keys for SoCs whose OMX/Codec2 HALs ignore
/// Android 11's standard `"low-latency"` key (especially Android 9/10 TV boxes & phones).
pub const VENDOR_LOW_LATENCY_INT32_KEYS: &[(&std::ffi::CStr, i32)] = &[
    // Amlogic (S905X3 / S905X4 / S922X OMX.amlogic.*.decoder.awesome)
    (c"vendor.low-latency.enable", 1),
    // Qualcomm OMX / Codec2
    (c"vendor.qti-ext-dec-low-latency.enable", 1),
    // MediaTek / Dimensity / Rockchip
    (c"vendor.rtc-ext-dec-low-latency.enable", 1),
    (c"vendor.mtk-ext-dec-low-latency.enable", 1),
    (c"vdec-lowlatency", 1),
    // Samsung Exynos
    (c"vendor.sec-dec-output.delay", 0),
    // Huawei HiSilicon
    (
        c"vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req",
        1,
    ),
];

/// Tighter feeder queue cap in ultra-low-latency / active interactive input mode.
pub(crate) const MAX_FEEDER_QUEUE_FRAMES_INTERACTIVE: usize = 2;

/// Returns the active feeder queue frame cap: `2` in ultra-low-latency or recent interactive
/// input mode (`< 5s`), and `3` in passive viewing mode.
pub(crate) fn effective_feeder_queue_limit(
    ultra_low_latency: bool,
    now_ns: i64,
    last_user_input_ns: i64,
) -> usize {
    let interactive_recent = last_user_input_ns > 0
        && now_ns.saturating_sub(last_user_input_ns) < PLAYOUT_INTERACTIVE_INPUT_WINDOW_NS;
    if ultra_low_latency || interactive_recent {
        MAX_FEEDER_QUEUE_FRAMES_INTERACTIVE
    } else {
        MAX_FEEDER_QUEUE_FRAMES
    }
}

/// Android `MediaFormat` / `AMediaFormat` color-range constants.
pub(crate) const COLOR_RANGE_AUTO: i32 = 0;
pub(crate) const COLOR_RANGE_FULL: i32 = 1;
pub(crate) const COLOR_RANGE_LIMITED: i32 = 2;

/// Android `MediaFormat` / `AMediaFormat` color-standard constants.
pub(crate) const COLOR_STANDARD_BT709: i32 = 1;
pub(crate) const COLOR_STANDARD_BT601_PAL: i32 = 2;
pub(crate) const COLOR_STANDARD_BT601_NTSC: i32 = 4;
pub(crate) const COLOR_STANDARD_BT2020: i32 = 6;

/// Android `MediaFormat` / `AMediaFormat` color-transfer constants.
pub(crate) const COLOR_TRANSFER_LINEAR: i32 = 1;
pub(crate) const COLOR_TRANSFER_SDR_VIDEO: i32 = 3;
pub(crate) const COLOR_TRANSFER_ST2084: i32 = 6;
pub(crate) const COLOR_TRANSFER_HLG: i32 = 7;

/// Android `MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10`.
pub(crate) const HEVC_PROFILE_MAIN10: i32 = 2;
/// Android `MediaCodecInfo.CodecProfileLevel` HEVC 4:4:4 8-bit & 10-bit profile hints.
pub(crate) const HEVC_PROFILE_MAIN_444_8: i32 = 0x10000;
pub(crate) const HEVC_PROFILE_MAIN_444_10: i32 = 0x20000;

/// Length in bytes of CTA-861.3 Static Metadata Descriptor Type 1 (`AMediaFormat` `"hdr-static-info"`).
pub(crate) const CTA861_HDR_STATIC_INFO_LEN: usize = 25;
/// ITU-T H.265 `PREFIX_SEI_NUT` NAL unit type.
pub(crate) const HEVC_NAL_PREFIX_SEI: u8 = 39;
/// ITU-T H.265 SEI `mastering_display_colour_volume` payloadType (SMPTE ST 2086, 24 bytes).
pub(crate) const SEI_TYPE_MASTERING_DISPLAY_COLOUR_VOLUME: u32 = 137;
/// ITU-T H.265 SEI `content_light_level_info` payloadType (CTA-861.3 MaxCLL/MaxFALL, 4 bytes).
pub(crate) const SEI_TYPE_CONTENT_LIGHT_LEVEL_INFO: u32 = 144;

/// SMPTE ST 2086 mastering display primaries, white point (in `0.00002` / `1/50000` CIE xy units),
/// and max/min mastering luminance (in `0.0001 cd/m^2` units, matching H.265 SEI `payloadType = 137`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct St2086MasteringDisplay {
    pub red_x: u16,
    pub red_y: u16,
    pub green_x: u16,
    pub green_y: u16,
    pub blue_x: u16,
    pub blue_y: u16,
    pub white_point_x: u16,
    pub white_point_y: u16,
    /// Peak mastering luminance in `0.0001 cd/m^2` units (`1000 nits` = `10_000_000`).
    pub max_luminance_0_0001_nits: u32,
    /// Minimum mastering luminance in `0.0001 cd/m^2` units (`0.005 nits` = `50`).
    pub min_luminance_0_0001_nits: u32,
}

impl St2086MasteringDisplay {
    /// Standard Display P3 primaries + D65 white point (`1000 cd/m^2` max, `0.005 cd/m^2` min).
    pub(crate) const DEFAULT_DISPLAY_P3_1000: Self = Self {
        red_x: 34_000,         // 0.680 * 50000
        red_y: 16_000,         // 0.320 * 50000
        green_x: 13_250,       // 0.265 * 50000
        green_y: 34_500,       // 0.690 * 50000
        blue_x: 7_500,         // 0.150 * 50000
        blue_y: 3_000,         // 0.060 * 50000
        white_point_x: 15_635, // 0.3127 * 50000
        white_point_y: 16_450, // 0.3290 * 50000
        max_luminance_0_0001_nits: 10_000_000,
        min_luminance_0_0001_nits: 50,
    };
}

/// Content Light Level Information (`MaxCLL` and `MaxFALL` in integer `1 cd/m^2` units,
/// matching H.265 SEI `payloadType = 144`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentLightLevelInfo {
    pub max_cll_nits: u16,
    pub max_fall_nits: u16,
}

impl ContentLightLevelInfo {
    pub(crate) const DEFAULT_1000_400: Self = Self {
        max_cll_nits: 1_000,
        max_fall_nits: 400,
    };
}

/// Raw HDR10 static SEI payloads parsed from an HEVC Annex-B access unit.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParsedHevcHdrSei {
    pub mastering_display: Option<St2086MasteringDisplay>,
    pub content_light_level: Option<ContentLightLevelInfo>,
}

/// Combined HDR10 static metadata capable of encoding a CTA-861.3 Static Metadata Descriptor Type 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hdr10StaticMetadata {
    pub mastering: St2086MasteringDisplay,
    pub cll: ContentLightLevelInfo,
}

impl Hdr10StaticMetadata {
    pub(crate) const DEFAULT_DISPLAY_P3_1000: Self = Self {
        mastering: St2086MasteringDisplay::DEFAULT_DISPLAY_P3_1000,
        cll: ContentLightLevelInfo::DEFAULT_1000_400,
    };

    /// Resolves HDR10 static metadata from an incoming HEVC Annex-B IDR payload, falling back
    /// per-component to standard Display P3 1000/0.005 nits + 1000/400 nits when SEI is absent
    /// or zero/unspecified.
    pub(crate) fn from_hevc_payload_or_default(annex_b: &[u8]) -> Self {
        let parsed = parse_hevc_prefix_sei_hdr_metadata(annex_b);
        let mastering = parsed
            .mastering_display
            .filter(|m| {
                m.max_luminance_0_0001_nits > 0 || m.red_x > 0 || m.green_x > 0 || m.blue_x > 0
            })
            .unwrap_or(St2086MasteringDisplay::DEFAULT_DISPLAY_P3_1000);
        let cll = parsed
            .content_light_level
            .filter(|c| c.max_cll_nits > 0 || c.max_fall_nits > 0)
            .unwrap_or(ContentLightLevelInfo::DEFAULT_1000_400);
        Self { mastering, cll }
    }

    /// Encodes CTA-861.3 Static Metadata Descriptor Type 1 (25 bytes, little-endian) as expected
    /// by Android `AMediaFormat_setBuffer(..., "hdr-static-info", ...)` / `MediaFormat.KEY_HDR_STATIC_INFO`:
    /// - Byte 0: `0x00` (Static Metadata Descriptor Type 1 ID)
    /// - Bytes 1..17: R, G, B primaries + white point (`u16` LE in `0.00002` CIE xy units;
    ///   reordered from SMPTE ST 2086 G/B/R wire order to CTA-861.3 R/G/B order!)
    /// - Bytes 17..19: `max_display_mastering_luminance` (`u16` LE in `1 cd/m^2` integer units,
    ///   scaled down by `10_000` from ST 2086 `0.0001 cd/m^2` units)
    /// - Bytes 19..21: `min_display_mastering_luminance` (`u16` LE in `0.0001 cd/m^2` units,
    ///   matching ST 2086 `0.0001 cd/m^2` units)
    /// - Bytes 21..23: `max_content_light_level` (`u16` LE in `1 cd/m^2` units)
    /// - Bytes 23..25: `max_frame_average_light_level` (`u16` LE in `1 cd/m^2` units)
    pub(crate) fn encode_cta861_3(&self) -> [u8; CTA861_HDR_STATIC_INFO_LEN] {
        let m = &self.mastering;
        let max_lum_cd_m2 = if m.max_luminance_0_0001_nits == 0 {
            0u16
        } else {
            m.max_luminance_0_0001_nits
                .saturating_add(5_000)
                .div_euclid(10_000)
                .clamp(1, u32::from(u16::MAX)) as u16
        };
        let min_lum_0_0001 = m.min_luminance_0_0001_nits.min(u32::from(u16::MAX)) as u16;

        let mut out = [0u8; CTA861_HDR_STATIC_INFO_LEN];
        out[0] = 0x00; // Static Metadata Descriptor Type 1
        out[1..3].copy_from_slice(&m.red_x.to_le_bytes());
        out[3..5].copy_from_slice(&m.red_y.to_le_bytes());
        out[5..7].copy_from_slice(&m.green_x.to_le_bytes());
        out[7..9].copy_from_slice(&m.green_y.to_le_bytes());
        out[9..11].copy_from_slice(&m.blue_x.to_le_bytes());
        out[11..13].copy_from_slice(&m.blue_y.to_le_bytes());
        out[13..15].copy_from_slice(&m.white_point_x.to_le_bytes());
        out[15..17].copy_from_slice(&m.white_point_y.to_le_bytes());
        out[17..19].copy_from_slice(&max_lum_cd_m2.to_le_bytes());
        out[19..21].copy_from_slice(&min_lum_0_0001.to_le_bytes());
        out[21..23].copy_from_slice(&self.cll.max_cll_nits.to_le_bytes());
        out[23..25].copy_from_slice(&self.cll.max_fall_nits.to_le_bytes());
        out
    }
}

/// Removes ITU-T H.265 emulation-prevention bytes (`0x00 0x00 0x03` -> `0x00 0x00`) from a NAL
/// payload slice (excluding the 2-byte HEVC NAL unit header).
pub(crate) fn unescape_hevc_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut zero_count = 0usize;
    for &b in ebsp {
        if zero_count == 2 && b == 0x03 {
            zero_count = 0;
            continue;
        }
        rbsp.push(b);
        if b == 0x00 {
            zero_count += 1;
        } else {
            zero_count = 0;
        }
    }
    rbsp
}

fn find_annex_b_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 {
            let sc_begin = if i > from && data[i - 1] == 0x00 {
                i - 1
            } else {
                i
            };
            return Some((sc_begin, i + 3));
        }
        i += 1;
    }
    None
}

fn parse_hevc_sei_rbsp(rbsp: &[u8], out: &mut ParsedHevcHdrSei) {
    let mut offset = 0usize;
    while offset < rbsp.len() {
        // Stop at trailing RBSP stop bit (0x80 followed only by optional zero padding).
        if rbsp[offset] == 0x80 && rbsp[offset + 1..].iter().all(|&b| b == 0x00) {
            break;
        }

        let mut payload_type: u32 = 0;
        while offset < rbsp.len() && rbsp[offset] == 0xFF {
            payload_type = payload_type.saturating_add(255);
            offset += 1;
        }
        if offset >= rbsp.len() {
            break;
        }
        payload_type = payload_type.saturating_add(u32::from(rbsp[offset]));
        offset += 1;

        let mut payload_size: usize = 0;
        while offset < rbsp.len() && rbsp[offset] == 0xFF {
            payload_size = payload_size.saturating_add(255);
            offset += 1;
        }
        if offset >= rbsp.len() {
            break;
        }
        payload_size = payload_size.saturating_add(usize::from(rbsp[offset]));
        offset += 1;

        if offset.saturating_add(payload_size) > rbsp.len() {
            break;
        }
        let payload = &rbsp[offset..offset + payload_size];
        offset += payload_size;

        match payload_type {
            SEI_TYPE_MASTERING_DISPLAY_COLOUR_VOLUME if payload.len() >= 24 => {
                // H.265 Annex D.2.28 / SMPTE ST 2086 wire order: c=0 Green, c=1 Blue, c=2 Red!
                let green_x = u16::from_be_bytes([payload[0], payload[1]]);
                let green_y = u16::from_be_bytes([payload[2], payload[3]]);
                let blue_x = u16::from_be_bytes([payload[4], payload[5]]);
                let blue_y = u16::from_be_bytes([payload[6], payload[7]]);
                let red_x = u16::from_be_bytes([payload[8], payload[9]]);
                let red_y = u16::from_be_bytes([payload[10], payload[11]]);
                let white_point_x = u16::from_be_bytes([payload[12], payload[13]]);
                let white_point_y = u16::from_be_bytes([payload[14], payload[15]]);
                let max_luminance_0_0001_nits =
                    u32::from_be_bytes([payload[16], payload[17], payload[18], payload[19]]);
                let min_luminance_0_0001_nits =
                    u32::from_be_bytes([payload[20], payload[21], payload[22], payload[23]]);
                out.mastering_display = Some(St2086MasteringDisplay {
                    red_x,
                    red_y,
                    green_x,
                    green_y,
                    blue_x,
                    blue_y,
                    white_point_x,
                    white_point_y,
                    max_luminance_0_0001_nits,
                    min_luminance_0_0001_nits,
                });
            }
            SEI_TYPE_CONTENT_LIGHT_LEVEL_INFO if payload.len() >= 4 => {
                let max_cll_nits = u16::from_be_bytes([payload[0], payload[1]]);
                let max_fall_nits = u16::from_be_bytes([payload[2], payload[3]]);
                out.content_light_level = Some(ContentLightLevelInfo {
                    max_cll_nits,
                    max_fall_nits,
                });
            }
            _ => {}
        }
    }
}

/// Scans an HEVC Annex-B access unit up to the first VCL slice NAL (`nal_unit_type < 32`) and
/// extracts Prefix SEI (`NAL type 39`) Mastering Display Colour Volume (`137`) and Content Light
/// Level Info (`144`) payloads with full RBSP `0x00 0x00 0x03` unescaping.
pub(crate) fn parse_hevc_prefix_sei_hdr_metadata(annex_b: &[u8]) -> ParsedHevcHdrSei {
    let mut out = ParsedHevcHdrSei::default();
    let Some((_, mut nal_start)) = find_annex_b_start_code(annex_b, 0) else {
        return out;
    };
    loop {
        let next = find_annex_b_start_code(annex_b, nal_start);
        let nal_end = next.map_or(annex_b.len(), |(sc_begin, _)| sc_begin);
        let nal = &annex_b[nal_start..nal_end];
        if nal.len() >= 3 && (nal[0] & 0x80) == 0 && (nal[1] & 0x07) != 0 {
            let nal_type = (nal[0] >> 1) & 0x3F;
            if nal_type == HEVC_NAL_PREFIX_SEI {
                let rbsp = unescape_hevc_rbsp(&nal[2..]);
                parse_hevc_sei_rbsp(&rbsp, &mut out);
            } else if nal_type < 32 {
                // Prefix SEI NALs strictly precede the first VCL slice NAL of an access unit;
                // stop early so we never scan megabytes of compressed IDR slice payload.
                break;
            }
        }
        match next {
            Some((_, next_nal_start)) => nal_start = next_nal_start,
            None => break,
        }
    }
    out
}

/// Resolves the 25-byte CTA-861.3 `"hdr-static-info"` descriptor for PQ HDR10 (`COLOR_TRANSFER_ST2084`)
/// streams, or `None` for any non-PQ transfer (`SDR`, `LINEAR`, `HLG`) to preserve SDR brightness 100%.
pub(crate) fn resolve_hdr10_cta861_static_info(
    codec: VideoCodec,
    color_transfer: i32,
    idr_payload: &[u8],
) -> Option<[u8; CTA861_HDR_STATIC_INFO_LEN]> {
    if color_transfer != COLOR_TRANSFER_ST2084 {
        return None;
    }
    let meta = if codec == VideoCodec::Hevc && !idr_payload.is_empty() {
        Hdr10StaticMetadata::from_hevc_payload_or_default(idr_payload)
    } else {
        Hdr10StaticMetadata::DEFAULT_DISPLAY_P3_1000
    };
    Some(meta.encode_cta861_3())
}

/// Negotiated decoder tuning parameters applied to `AMediaFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkVideoConfig {
    pub target_fps: u8,
    pub color_range: i32,
    pub color_standard: i32,
    pub color_transfer: i32,
}

impl Default for NdkVideoConfig {
    fn default() -> Self {
        Self {
            target_fps: 60,
            color_range: COLOR_RANGE_AUTO,
            color_standard: COLOR_STANDARD_BT709,
            color_transfer: COLOR_TRANSFER_SDR_VIDEO,
        }
    }
}

impl NdkVideoConfig {
    pub(crate) fn sanitized(
        target_fps: u8,
        color_range: i32,
        color_standard: i32,
        color_transfer: i32,
    ) -> Self {
        let fps = target_fps.clamp(30, 120);
        let range = match color_range {
            COLOR_RANGE_AUTO | COLOR_RANGE_FULL | COLOR_RANGE_LIMITED => color_range,
            _ => COLOR_RANGE_AUTO,
        };
        let standard = match color_standard {
            COLOR_STANDARD_BT709
            | COLOR_STANDARD_BT601_PAL
            | COLOR_STANDARD_BT601_NTSC
            | COLOR_STANDARD_BT2020 => color_standard,
            _ => COLOR_STANDARD_BT709,
        };
        let transfer = match color_transfer {
            COLOR_TRANSFER_LINEAR
            | COLOR_TRANSFER_SDR_VIDEO
            | COLOR_TRANSFER_ST2084
            | COLOR_TRANSFER_HLG => color_transfer,
            _ => COLOR_TRANSFER_SDR_VIDEO,
        };
        Self {
            target_fps: fps,
            color_range: range,
            color_standard: standard,
            color_transfer: transfer,
        }
    }
}

/// Configuration fingerprint for an active `AMediaCodec` instance; any change (resolution, codec,
/// 10-bit/4:4:4 profile, negotiated FPS, or color metadata) triggers a clean codec reconfigure.
/// When Android Adaptive Playback (`max-width`/`max-height`) is active, in-place DRS resolution
/// changes with `(width, height) <= (adaptive_max_width, adaptive_max_height)` reuse the active
/// codec with zero teardown blackout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecoderConfigKey {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub is_ten_bit: bool,
    pub is_chroma_444: bool,
    pub target_fps: u8,
    pub color_range: i32,
    pub color_standard: i32,
    pub color_transfer: i32,
    pub adaptive_max_width: u16,
    pub adaptive_max_height: u16,
}

impl DecoderConfigKey {
    #[cfg(test)]
    pub(crate) fn from_header(header: VideoFrameHeader) -> Self {
        Self::from_header_and_config(header, NdkVideoConfig::default())
    }

    pub(crate) fn from_header_and_config(header: VideoFrameHeader, cfg: NdkVideoConfig) -> Self {
        Self {
            codec: header.codec,
            width: header.width,
            height: header.height,
            is_ten_bit: header.is_ten_bit(),
            is_chroma_444: header.is_chroma_444(),
            target_fps: cfg.target_fps.clamp(30, 120),
            color_range: cfg.color_range,
            color_standard: cfg.color_standard,
            color_transfer: cfg.color_transfer,
            adaptive_max_width: 0,
            adaptive_max_height: 0,
        }
    }

    pub(crate) fn with_adaptive_bounds(mut self, max_width: u16, max_height: u16) -> Self {
        self.adaptive_max_width = max_width;
        self.adaptive_max_height = max_height;
        self
    }

    /// True when the active `AMediaCodec` can keep decoding without teardown/reconfigure.
    /// Deliberately excludes `target_fps` so dynamic refresh/thermal hint updates (`60 <-> 120`)
    /// never cause a 100-300ms hardware codec rebuild freeze when bitstream geometry is unchanged,
    /// and reuses active Adaptive Playback codecs across in-place DRS resolution changes while
    /// `new (w, h) <= (adaptive_max_width, adaptive_max_height)`.
    pub(crate) fn matches_active_codec(&self, other: &Self) -> bool {
        if self.codec != other.codec
            || self.is_ten_bit != other.is_ten_bit
            || self.is_chroma_444 != other.is_chroma_444
            || self.color_range != other.color_range
            || self.color_standard != other.color_standard
            || self.color_transfer != other.color_transfer
        {
            return false;
        }
        if self.adaptive_max_width > 0 && self.adaptive_max_height > 0 {
            other.width > 0
                && other.height > 0
                && other.width <= self.adaptive_max_width
                && other.height <= self.adaptive_max_height
        } else {
            self.width == other.width && self.height == other.height
        }
    }
}

/// Computes safe Android Adaptive Playback `max-width` / `max-height` bounds so in-place DRS
/// downscale/upscale cycles reuse the active `AMediaCodec` without teardown blackouts.
pub(crate) fn compute_adaptive_max_dimensions(width: u16, height: u16) -> (u16, u16) {
    let max_w = width.max(1920);
    let max_h = height.max(1080);
    (max_w, max_h)
}

/// Pure resolved `AMediaFormat` parameters derived from `DecoderConfigKey` (cross-platform testable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkFormatSpec {
    pub width: i32,
    pub height: i32,
    pub adaptive_max_width: i32,
    pub adaptive_max_height: i32,
    pub max_input_size: i32,
    pub frame_rate: i32,
    pub operating_rate: i32,
    pub hevc_profile: Option<i32>,
    pub color_range: Option<i32>,
    pub color_standard: i32,
    pub color_transfer: i32,
    pub hdr_static_info: Option<[u8; CTA861_HDR_STATIC_INFO_LEN]>,
}

impl NdkFormatSpec {
    #[cfg(test)]
    pub(crate) fn from_key(cfg: DecoderConfigKey) -> Self {
        Self::from_key_and_payload(cfg, &[])
    }

    #[cfg(test)]
    pub(crate) fn from_key_and_payload(cfg: DecoderConfigKey, idr_payload: &[u8]) -> Self {
        Self::from_key_with_hdr_static_info(
            cfg,
            resolve_hdr10_cta861_static_info(cfg.codec, cfg.color_transfer, idr_payload),
        )
    }

    pub(crate) fn from_key_with_hdr_static_info(
        cfg: DecoderConfigKey,
        hdr_static_info: Option<[u8; CTA861_HDR_STATIC_INFO_LEN]>,
    ) -> Self {
        let fps = cfg.target_fps.clamp(30, 120) as i32;
        let hevc_profile = if cfg.codec == VideoCodec::Hevc {
            if cfg.is_chroma_444 && cfg.is_ten_bit {
                Some(HEVC_PROFILE_MAIN_444_10)
            } else if cfg.is_chroma_444 {
                Some(HEVC_PROFILE_MAIN_444_8)
            } else if cfg.is_ten_bit {
                Some(HEVC_PROFILE_MAIN10)
            } else {
                None
            }
        } else {
            None
        };
        let color_range = match cfg.color_range {
            COLOR_RANGE_FULL | COLOR_RANGE_LIMITED => Some(cfg.color_range),
            _ => None, // AUTO -> let HAL follow Annex-B SPS VUI video_full_range_flag
        };
        // CRITICAL RED LINE: Never attach hdr-static-info when color_transfer != COLOR_TRANSFER_ST2084.
        let sanitized_hdr_static_info = if cfg.color_transfer == COLOR_TRANSFER_ST2084 {
            hdr_static_info
                .or_else(|| Some(Hdr10StaticMetadata::DEFAULT_DISPLAY_P3_1000.encode_cta861_3()))
        } else {
            None
        };
        let (adaptive_max_w, adaptive_max_h) =
            compute_adaptive_max_dimensions(cfg.width, cfg.height);
        Self {
            width: cfg.width as i32,
            height: cfg.height as i32,
            adaptive_max_width: adaptive_max_w as i32,
            adaptive_max_height: adaptive_max_h as i32,
            max_input_size: compute_max_input_size(adaptive_max_w, adaptive_max_h),
            frame_rate: fps,
            operating_rate: (cfg.target_fps as i32).max(120),
            hevc_profile,
            color_range,
            color_standard: cfg.color_standard,
            color_transfer: cfg.color_transfer,
            hdr_static_info: sanitized_hdr_static_info,
        }
    }
}

/// Computes `KEY_MAX_INPUT_SIZE` (`"max-input-size"`) for `AMediaFormat`: at least
/// `max(width * height, 2 MiB)`, clamped to `i32::MAX`.
pub(crate) fn compute_max_input_size(width: u16, height: u16) -> i32 {
    let pixels = (width as usize).saturating_mul(height as usize);
    pixels.max(MIN_NDK_MAX_INPUT_BYTES).min(i32::MAX as usize) as i32
}

/// Feeder and drain share only this bounded metadata window. Never hold the
/// lock across HAL, Java callbacks, or JNI array allocation.
#[derive(Default)]
pub(crate) struct NdkTelemetry {
    output: Mutex<OutputState>,
    pub fallback_triggered: AtomicBool,
    pub ndk_decoder_active: AtomicBool,
    pub ultra_low_latency: AtomicBool,
    pub last_user_input_ns: AtomicI64,
    pub feeder_queue_depth: AtomicU8,
    pub playout_delay_ms_x10: AtomicU16,
}

const MAX_IN_FLIGHT: usize = 32;
const MAX_DECODE_US_SAMPLES: usize = 32;
const FPS_WINDOW_NS: i64 = 1_000_000_000;

struct OutputState {
    in_flight: VecDeque<(VideoFrameHeader, i64, i64)>,
    gop_start_ns: i64,
    decode_us_samples: VecDeque<u16>,
    render_timestamps_ns: VecDeque<i64>,
    rendered: NdkTelemetrySnapshot,
}

impl Default for OutputState {
    fn default() -> Self {
        Self {
            in_flight: VecDeque::with_capacity(MAX_IN_FLIGHT),
            gop_start_ns: 0,
            decode_us_samples: VecDeque::with_capacity(MAX_DECODE_US_SAMPLES),
            render_timestamps_ns: VecDeque::with_capacity(144),
            rendered: NdkTelemetrySnapshot::default(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkTelemetrySnapshot {
    pub decoded_frames: u64,
    pub latest_gop_id: u32,
    pub latest_frame_id: u32,
    pub first_frame_rendered: bool,
    pub active_width: u32,
    pub active_height: u32,
    pub fallback_triggered: bool,
    /// CLOCK_MONOTONIC when the keyframe this output depends on entered the feeder queue.
    pub gop_start_ns: i64,
    pub ndk_decoder_active: bool,
    pub ultra_low_latency_active: bool,
    pub feeder_queue_depth: u8,
    pub playout_delay_ms_x10: u16,
    pub decode_time_us_p95: u16,
    pub rendered_fps: u8,
}

impl NdkTelemetry {
    fn output(&self) -> std::sync::MutexGuard<'_, OutputState> {
        self.output.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_ultra_low_latency(&self, enabled: bool) {
        self.ultra_low_latency.store(enabled, Ordering::Release);
    }

    pub(crate) fn is_ultra_low_latency(&self) -> bool {
        self.ultra_low_latency.load(Ordering::Acquire)
    }

    pub(crate) fn record_user_input_ns(&self, now_ns: i64) {
        if now_ns > 0 {
            self.last_user_input_ns.store(now_ns, Ordering::Release);
        }
    }

    pub(crate) fn last_user_input_ns(&self) -> i64 {
        self.last_user_input_ns.load(Ordering::Acquire)
    }

    pub(crate) fn set_decoder_active(&self, active: bool) {
        self.ndk_decoder_active.store(active, Ordering::Release);
        if !active {
            self.feeder_queue_depth.store(0, Ordering::Relaxed);
            self.playout_delay_ms_x10.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_feeder_queue_depth(&self, depth: usize) {
        self.feeder_queue_depth
            .store(depth.min(usize::from(u8::MAX)) as u8, Ordering::Relaxed);
    }

    pub(crate) fn set_playout_delay_ms_x10(&self, ms_x10: u16) {
        self.playout_delay_ms_x10.store(ms_x10, Ordering::Relaxed);
    }

    pub(crate) fn reset_for_attach(&self) {
        let mut state = self.output();
        state.in_flight.clear();
        state.gop_start_ns = 0;
        state.decode_us_samples.clear();
        state.render_timestamps_ns.clear();
        state.rendered = NdkTelemetrySnapshot::default();
        self.fallback_triggered.store(false, Ordering::Release);
        self.feeder_queue_depth.store(0, Ordering::Relaxed);
        self.playout_delay_ms_x10.store(0, Ordering::Relaxed);
    }

    /// Register BEFORE queueInputBuffer: the drain thread may beat its return.
    fn register_input(&self, mut header: VideoFrameHeader, received_ns: i64) -> u64 {
        let mut state = self.output();
        // Encoders can restart timestamps across a display switch. Never give
        // two outstanding buffers the same PTS, even if both GOP ids reset.
        while state
            .in_flight
            .iter()
            .any(|(h, _, _)| h.pts_us == header.pts_us)
        {
            header.pts_us = header.pts_us.wrapping_add(1);
        }
        if state.in_flight.len() == MAX_IN_FLIGHT {
            state.in_flight.pop_front();
        }
        if header.is_keyframe() {
            state.gop_start_ns = received_ns;
        }
        let gop_start_ns = state.gop_start_ns;
        state
            .in_flight
            .push_back((header, gop_start_ns, received_ns));
        header.pts_us
    }

    /// Only a successful release for this exact PTS can publish frame identity.
    #[allow(dead_code)]
    fn record_output_rendered(&self, pts_us: i64) -> bool {
        self.record_output_rendered_at(pts_us, 0)
    }

    fn record_output_rendered_at(&self, pts_us: i64, render_ns: i64) -> bool {
        let mut state = self.output();
        let Some(index) = state
            .in_flight
            .iter()
            .position(|(h, _, _)| h.pts_us == pts_us as u64)
        else {
            return false;
        };
        let (header, gop_start_ns, enqueue_ns) = state.in_flight.remove(index).unwrap();
        if render_ns > 0 && enqueue_ns > 0 && render_ns >= enqueue_ns {
            let decode_us = ((render_ns - enqueue_ns) / 1_000).min(i64::from(u16::MAX)) as u16;
            if state.decode_us_samples.len() >= MAX_DECODE_US_SAMPLES {
                state.decode_us_samples.pop_front();
            }
            state.decode_us_samples.push_back(decode_us);
        }
        if render_ns > 0 {
            state.render_timestamps_ns.push_back(render_ns);
            while let Some(&oldest) = state.render_timestamps_ns.front() {
                if render_ns.saturating_sub(oldest) > FPS_WINDOW_NS {
                    state.render_timestamps_ns.pop_front();
                } else {
                    break;
                }
            }
        }
        let decode_time_us_p95 = if state.decode_us_samples.is_empty() {
            0
        } else {
            let mut sorted: Vec<u16> = state.decode_us_samples.iter().copied().collect();
            sorted.sort_unstable();
            let p95_idx = ((sorted.len() * 95).div_ceil(100))
                .saturating_sub(1)
                .min(sorted.len() - 1);
            sorted[p95_idx]
        };
        let rendered_fps = state.render_timestamps_ns.len().min(usize::from(u8::MAX)) as u8;

        let first = !state.rendered.first_frame_rendered;
        state.rendered = NdkTelemetrySnapshot {
            decoded_frames: state.rendered.decoded_frames + 1,
            latest_gop_id: header.gop_id,
            latest_frame_id: header.frame_id,
            first_frame_rendered: true,
            active_width: u32::from(header.width),
            active_height: u32::from(header.height),
            gop_start_ns,
            fallback_triggered: false,
            ndk_decoder_active: self.ndk_decoder_active.load(Ordering::Acquire),
            ultra_low_latency_active: self.ultra_low_latency.load(Ordering::Acquire),
            feeder_queue_depth: self.feeder_queue_depth.load(Ordering::Relaxed),
            playout_delay_ms_x10: self.playout_delay_ms_x10.load(Ordering::Relaxed),
            decode_time_us_p95,
            rendered_fps,
        };
        first
    }

    pub(crate) fn snapshot(&self) -> NdkTelemetrySnapshot {
        let base = self.output().rendered;
        NdkTelemetrySnapshot {
            fallback_triggered: self.fallback_triggered.load(Ordering::Acquire),
            ndk_decoder_active: self.ndk_decoder_active.load(Ordering::Acquire),
            ultra_low_latency_active: self.ultra_low_latency.load(Ordering::Acquire),
            feeder_queue_depth: self.feeder_queue_depth.load(Ordering::Relaxed),
            playout_delay_ms_x10: self.playout_delay_ms_x10.load(Ordering::Relaxed),
            ..base
        }
    }

    /// Snapshot variant using live monotonic `now_ns` so `rendered_fps` decays cleanly to `0`
    /// when the desktop is static and no new output buffers have rendered in the last second.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn snapshot_at(&self, now_ns: i64) -> NdkTelemetrySnapshot {
        let mut state = self.output();
        if now_ns > 0 {
            while let Some(&oldest) = state.render_timestamps_ns.front() {
                if now_ns.saturating_sub(oldest) > FPS_WINDOW_NS {
                    state.render_timestamps_ns.pop_front();
                } else {
                    break;
                }
            }
            state.rendered.rendered_fps =
                state.render_timestamps_ns.len().min(usize::from(u8::MAX)) as u8;
        }
        let base = state.rendered;
        drop(state);
        NdkTelemetrySnapshot {
            fallback_triggered: self.fallback_triggered.load(Ordering::Acquire),
            ndk_decoder_active: self.ndk_decoder_active.load(Ordering::Acquire),
            ultra_low_latency_active: self.ultra_low_latency.load(Ordering::Acquire),
            feeder_queue_depth: self.feeder_queue_depth.load(Ordering::Relaxed),
            playout_delay_ms_x10: self.playout_delay_ms_x10.load(Ordering::Relaxed),
            ..base
        }
    }
}

/// Tracks hardware drain faults and ONLY resets `consecutive_faults = 0` AFTER a real decoded
/// output buffer has been produced by the drain loop (never merely upon `queueInputBuffer`).
#[derive(Debug, Default)]
pub(crate) struct FaultTracker {
    consecutive_faults: u8,
}

impl FaultTracker {
    pub(crate) fn on_output_produced(&mut self) {
        self.consecutive_faults = 0;
    }

    /// Records a fatal codec/drain fault. Returns `true` when threshold (`>= 2`) is reached
    /// and the decoder must fall back to Java `MediaCodec`.
    pub(crate) fn on_fault(&mut self) -> bool {
        self.consecutive_faults = self.consecutive_faults.saturating_add(1);
        self.consecutive_faults >= 2
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> u8 {
        self.consecutive_faults
    }
}

/// Checks whether a frame sequence transition `(prev_gop, prev_fid) -> header` is continuous,
/// allowing any confirmed disposable frame IDs in `(prev_fid + 1 .. header.frame_id)` to be
/// skipped cleanly without triggering an IDR storm.
pub(crate) fn is_frame_continuous_with_disposable_skips(
    last_submitted: Option<(u32, u32)>,
    header: VideoFrameHeader,
    skipped_disposable: &mut BTreeSet<(u32, u32)>,
) -> bool {
    let Some((prev_gop, prev_fid)) = last_submitted else {
        return false;
    };
    if header.gop_id != prev_gop {
        return false;
    }
    let delta = header.frame_id.wrapping_sub(prev_fid);
    if delta == 0 || delta > 64 {
        return false;
    }
    if delta == 1 {
        return true;
    }
    // Every skipped frame strictly between prev_fid and header.frame_id must be a confirmed disposable drop.
    for step in 1..delta {
        let missing = prev_fid.wrapping_add(step);
        if !skipped_disposable.contains(&(prev_gop, missing)) {
            return false;
        }
    }
    for step in 1..delta {
        let missing = prev_fid.wrapping_add(step);
        skipped_disposable.remove(&(prev_gop, missing));
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueuePushOutcome {
    Enqueued,
    DroppedDisposable,
    DroppedNeedsKeyframe,
    Closed,
}

/// Bounded latest-IDR queue decoupling Tokio QUIC media workers from blocking `AMediaCodec` HAL calls.
pub(crate) struct FeederQueue {
    frames: VecDeque<(VideoFrameHeader, Bytes, i64)>,
    skipped_disposable: BTreeSet<(u32, u32)>,
    config: NdkVideoConfig,
    closed: bool,
    last_keyframe_req: Option<Instant>,
}

impl FeederQueue {
    pub(crate) fn new(config: NdkVideoConfig) -> Self {
        Self {
            frames: VecDeque::with_capacity(MAX_FEEDER_QUEUE_FRAMES),
            skipped_disposable: BTreeSet::new(),
            config,
            closed: false,
            last_keyframe_req: None,
        }
    }

    pub(crate) fn set_config(&mut self, config: NdkVideoConfig) {
        self.config = config;
    }

    pub(crate) fn config(&self) -> NdkVideoConfig {
        self.config
    }

    pub(crate) fn record_skipped_disposable(&mut self, gop_id: u32, frame_id: u32) {
        if self.skipped_disposable.len() > 128 {
            self.skipped_disposable.pop_first();
        }
        self.skipped_disposable.insert((gop_id, frame_id));
    }

    pub(crate) fn drain_skipped_disposable_into(&mut self, dst: &mut BTreeSet<(u32, u32)>) {
        while let Some(id) = self.skipped_disposable.pop_first() {
            dst.insert(id);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn push_frame(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
        received_ns: i64,
    ) -> QueuePushOutcome {
        self.push_frame_with_limit(header, payload, received_ns, MAX_FEEDER_QUEUE_FRAMES)
    }

    pub(crate) fn push_frame_with_limit(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
        received_ns: i64,
        max_frames: usize,
    ) -> QueuePushOutcome {
        let limit = max_frames.clamp(1, MAX_FEEDER_QUEUE_FRAMES);
        if self.closed {
            return QueuePushOutcome::Closed;
        }
        if header.is_keyframe() {
            // Latest-IDR semantics: flush obsolete older-GOP / stale backlog so fresh IDR renders immediately.
            self.frames
                .retain(|(h, _, _)| h.gop_id == header.gop_id && h.frame_id > header.frame_id);
            while self.frames.len() >= limit {
                self.frames.pop_back();
            }
            self.frames.push_front((header, payload, received_ns));
            return QueuePushOutcome::Enqueued;
        }

        if self.frames.len() >= limit {
            if header.is_disposable() {
                self.record_skipped_disposable(header.gop_id, header.frame_id);
                return QueuePushOutcome::DroppedDisposable;
            }
            // Prefer evicting an already-queued disposable frame over dropping a reference P-frame.
            if let Some(pos) = self.frames.iter().position(|(h, _, _)| h.is_disposable())
                && let Some((evicted, _, _)) = self.frames.remove(pos)
            {
                self.record_skipped_disposable(evicted.gop_id, evicted.frame_id);
                self.frames.push_back((header, payload, received_ns));
                return QueuePushOutcome::Enqueued;
            }
            return QueuePushOutcome::DroppedNeedsKeyframe;
        }

        self.frames.push_back((header, payload, received_ns));
        QueuePushOutcome::Enqueued
    }

    pub(crate) fn pop_next(&mut self) -> Option<(VideoFrameHeader, Bytes, i64)> {
        self.frames.pop_front()
    }

    pub(crate) fn should_request_keyframe_now(&mut self, now: Instant) -> bool {
        let should = match self.last_keyframe_req {
            None => true,
            Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
        };
        if should {
            self.last_keyframe_req = Some(now);
        }
        should
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.frames.clear();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    /// Returns `true` when the queue has been shut down OR a newer IDR keyframe supersedes
    /// `current`, allowing bounded input-buffer retry loops on `vela-ndk-feeder` to abort early.
    pub(crate) fn should_abort_retry(&self, current: VideoFrameHeader) -> bool {
        if self.closed {
            return true;
        }
        self.frames.iter().any(|(h, _, _)| {
            h.is_keyframe()
                && (h.gop_id > current.gop_id
                    || (h.gop_id == current.gop_id && h.frame_id > current.frame_id))
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitOutcome {
    /// Frame was enqueued to the dedicated native feeder thread (non-blocking).
    Submitted,
    /// Queue dropped a reference frame or decoder awaits an IDR; caller should request a keyframe.
    NeedsKeyframe,
    /// Disposable frame or throttled frame dropped while awaiting IDR.
    DroppedAwaitingKeyframe,
    /// NDK codec permanently faulted; caller should detach and fall back to Kotlin MediaCodec.
    FallbackToJava,
}

/// Joins the thread handle stored in `slot` while holding the mutex (so concurrent callers wait
/// until teardown completes), skipping the join without losing the handle if invoked from the
/// target thread itself.
pub(crate) fn join_thread_if_not_self(slot: &Mutex<Option<std::thread::JoinHandle<()>>>) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let can_join = guard
        .as_ref()
        .is_some_and(|jh| jh.thread().id() != std::thread::current().id());
    if can_join && let Some(jh) = guard.take() {
        let _ = jh.join();
    }
}

/// Abstract surface-bound hardware decoder interface implemented by `NdkVideoDecoder` on Android
/// and exercised directly in host concurrency tests via `NdkDecoderSlot`.
pub(crate) trait ManagedVideoDecoder: Send + Sync + 'static {
    fn set_config(&self, cfg: NdkVideoConfig);
    fn record_skipped_disposable(&self, ids: &[(u32, u32)]);
    fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome;
    fn request_shutdown(&self);
    fn shutdown_and_join(&self);
}

/// Serializes `nativeAttachVideoSurface`, `nativeDetachVideoSurface`, and `nativeDisconnect`
/// NDK teardown via `surface_op_lock` (NEVER acquired on the Tokio media reader hot path) while
/// allowing `FallbackToJava` to run `shutdown_and_join()` on Tokio's blocking pool before Java
/// frame fallback without racing concurrent surface attach/detach/disconnect transitions.
pub(crate) struct NdkDecoderSlot<D: ManagedVideoDecoder> {
    surface_op_lock: Mutex<()>,
    attach_in_progress: AtomicBool,
    decoder: Mutex<Option<Arc<D>>>,
}

impl<D: ManagedVideoDecoder> Default for NdkDecoderSlot<D> {
    fn default() -> Self {
        Self::new()
    }
}

struct ResetBoolOnDrop<'a>(&'a AtomicBool);

impl Drop for ResetBoolOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl<D: ManagedVideoDecoder> NdkDecoderSlot<D> {
    pub(crate) fn new() -> Self {
        Self {
            surface_op_lock: Mutex::new(()),
            attach_in_progress: AtomicBool::new(false),
            decoder: Mutex::new(None),
        }
    }

    pub(crate) fn set_config(&self, cfg: NdkVideoConfig) {
        let dec = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(dec) = dec {
            dec.set_config(cfg);
        }
    }

    /// Serializes surface attach against concurrent detach/attach/disconnect transitions.
    /// Re-checks `barrier.is_stopped()` both before creating and before storing the new decoder
    /// so a late attach racing disconnect can never install a stale decoder / `ANativeWindow`.
    pub(crate) fn attach_with<F>(&self, barrier: &CallbackBarrier, build: F) -> bool
    where
        F: FnOnce() -> Option<D>,
    {
        let _surface_op = self
            .surface_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if barrier.is_stopped() {
            return false;
        }
        self.attach_in_progress.store(true, Ordering::Release);
        let _reset_attaching = ResetBoolOnDrop(&self.attach_in_progress);
        let prev = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(old) = prev {
            old.shutdown_and_join();
        }
        let Some(dec) = build() else {
            return false;
        };
        if barrier.is_stopped() {
            dec.shutdown_and_join();
            return false;
        }
        let replaced = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Arc::new(dec));
        if let Some(old) = replaced {
            old.shutdown_and_join();
        }
        true
    }

    /// Serializes surface detach / disconnect NDK teardown and synchronously joins the feeder
    /// thread so `AMediaCodec_stop`/`delete` and `ANativeWindow_release` complete before return.
    pub(crate) fn detach_and_join(&self) {
        let _surface_op = self
            .surface_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(old) = prev {
            old.shutdown_and_join();
        }
    }

    /// Hot-path video submission for the Tokio media reader (NEVER locks `surface_op_lock`).
    /// On `SubmitOutcome::FallbackToJava`, releases `self.decoder`, awaits
    /// `tokio::task::spawn_blocking(move || dec.shutdown_and_join())`, and clears the failed
    /// decoder BEFORE returning `FallbackToJava` so Java `MediaCodec.configure(surface)` never
    /// races the old `ANativeWindow` producer (`-EBUSY`).
    pub(crate) async fn submit_frame_or_fallback(
        &self,
        skipped: &[(u32, u32)],
        header: VideoFrameHeader,
        payload: &Bytes,
    ) -> Option<SubmitOutcome> {
        for attempt in 0..2 {
            let dec = self
                .decoder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()?;
            if attempt == 0 && !skipped.is_empty() {
                dec.record_skipped_disposable(skipped);
            }
            let res = dec.submit_frame(header, payload.clone());
            if res != SubmitOutcome::FallbackToJava {
                return Some(res);
            }

            dec.request_shutdown();
            let dec_for_join = dec.clone();
            let _ = tokio::task::spawn_blocking(move || {
                dec_for_join.shutdown_and_join();
            })
            .await;

            let (replaced_with_fresh, attaching_now) = {
                let mut guard = self.decoder.lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &dec)) {
                    *guard = None;
                    (false, false)
                } else {
                    (
                        guard.is_some(),
                        self.attach_in_progress.load(Ordering::Acquire),
                    )
                }
            };
            if replaced_with_fresh {
                continue;
            }
            if attaching_now {
                // A concurrent `attach_with` already took ownership of the old decoder and is
                // mid-transition installing a fresh Surface decoder; request a keyframe instead
                // of emitting a spurious Java fallback frame that would tear down the new Surface.
                return Some(SubmitOutcome::NeedsKeyframe);
            }
            return Some(SubmitOutcome::FallbackToJava);
        }
        Some(SubmitOutcome::FallbackToJava)
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }
}

#[cfg(any(target_os = "android", test))]
mod imp {
    use std::collections::BTreeSet;
    #[cfg(target_os = "android")]
    use std::ffi::c_int;
    use std::ffi::{c_char, c_long, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use vela_protocol::{VideoCodec, VideoFrameHeader};

    use super::{
        COLOR_TRANSFER_ST2084, CTA861_HDR_STATIC_INFO_LEN, DecoderConfigKey, FaultTracker,
        FeederQueue, ManagedVideoDecoder, NdkFormatSpec, NdkTelemetry, NdkVideoConfig,
        QueuePushOutcome, SubmitOutcome, is_frame_continuous_with_disposable_skips,
        join_thread_if_not_self, resolve_hdr10_cta861_static_info,
    };

    #[cfg(target_os = "android")]
    const RTLD_NOW: c_int = 2;
    #[cfg(target_os = "android")]
    const CLOCK_MONOTONIC: c_int = 1;
    pub(super) const AMEDIA_OK: i32 = 0;
    pub(super) const AMEDIACODEC_BUFFER_FLAG_KEY_FRAME: u32 = 1;
    const AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG: u32 = 2;
    pub(super) const AMEDIACODEC_INFO_TRY_AGAIN_LATER: isize = -1;
    pub(super) const AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
    pub(super) const AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

    /// Bounded dequeueInputBuffer retry counts on `AMEDIACODEC_INFO_TRY_AGAIN_LATER (-1)`:
    /// - IDR keyframes retry up to 12 x 8ms (~96ms max) so transient HAL/SurfaceFlinger
    ///   contention never drops IDRs or causes keyframe storms.
    /// - Non-disposable reference P-frames retry up to 4 x 8ms (~32ms max).
    /// - Disposable frames try once and drop cleanly without breaking references.
    pub(super) const IDR_DEQUEUE_MAX_ATTEMPTS: usize = 12;
    pub(super) const REF_DEQUEUE_MAX_ATTEMPTS: usize = 4;
    const DEQUEUE_INPUT_TIMEOUT_US: i64 = 8_000;

    #[cfg(target_os = "android")]
    #[repr(C)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }

    #[repr(C)]
    pub(super) struct ANativeWindow {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub(super) struct AMediaCodec {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub(super) struct AMediaFormat {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct AMediaCodecBufferInfo {
        pub(super) offset: i32,
        pub(super) size: i32,
        pub(super) presentation_time_us: i64,
        pub(super) flags: u32,
    }

    #[cfg(target_os = "android")]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    }

    #[cfg(target_os = "android")]
    pub(crate) fn now_monotonic_ns() -> i64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        #[allow(clippy::unnecessary_cast)]
        if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } == 0 {
            (ts.tv_sec as i64)
                .saturating_mul(1_000_000_000)
                .saturating_add(ts.tv_nsec as i64)
        } else {
            0
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn now_monotonic_ns() -> i64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH
            .get_or_init(Instant::now)
            .elapsed()
            .as_nanos()
            .min(i64::MAX as u128) as i64
    }

    fn now_monotonic_us() -> u64 {
        let ns = now_monotonic_ns();
        if ns > 0 { (ns / 1_000) as u64 } else { 0 }
    }

    pub(super) type FnNativeWindowFromSurface =
        unsafe extern "C" fn(env: *mut c_void, surface: *mut c_void) -> *mut ANativeWindow;
    pub(super) type FnNativeWindowRelease = unsafe extern "C" fn(window: *mut ANativeWindow);

    pub(super) type FnCodecCreateDecoderByType =
        unsafe extern "C" fn(mime: *const c_char) -> *mut AMediaCodec;
    pub(super) type FnCodecConfigure = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        format: *const AMediaFormat,
        surface: *mut ANativeWindow,
        crypto: *mut c_void,
        flags: u32,
    ) -> i32;
    pub(super) type FnCodecStart = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    pub(super) type FnCodecStop = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    pub(super) type FnCodecDelete = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    pub(super) type FnCodecDequeueInputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
    pub(super) type FnCodecGetInputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, out_size: *mut usize) -> *mut u8;
    pub(super) type FnCodecQueueInputBuffer = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        idx: usize,
        offset: c_long,
        size: usize,
        time_us: u64,
        flags: u32,
    ) -> i32;
    pub(super) type FnCodecDequeueOutputBuffer = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        info: *mut AMediaCodecBufferInfo,
        timeout_us: i64,
    ) -> isize;
    pub(super) type FnCodecReleaseOutputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, render: bool) -> i32;
    pub(super) type FnCodecReleaseOutputBufferAtTime =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, timestamp_ns: i64) -> i32;

    pub(super) type FnFormatNew = unsafe extern "C" fn() -> *mut AMediaFormat;
    pub(super) type FnFormatDelete = unsafe extern "C" fn(format: *mut AMediaFormat) -> i32;
    pub(super) type FnFormatSetString =
        unsafe extern "C" fn(format: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    pub(super) type FnFormatSetInt32 =
        unsafe extern "C" fn(format: *mut AMediaFormat, name: *const c_char, value: i32);
    pub(super) type FnFormatSetBuffer = unsafe extern "C" fn(
        format: *mut AMediaFormat,
        name: *const c_char,
        data: *const c_void,
        size: usize,
    );

    #[derive(Clone, Copy)]
    pub(super) struct NdkSymbols {
        pub(super) window_from_surface: FnNativeWindowFromSurface,
        pub(super) window_release: FnNativeWindowRelease,
        pub(super) codec_create_decoder_by_type: FnCodecCreateDecoderByType,
        pub(super) codec_configure: FnCodecConfigure,
        pub(super) codec_start: FnCodecStart,
        pub(super) codec_stop: FnCodecStop,
        pub(super) codec_delete: FnCodecDelete,
        pub(super) codec_dequeue_input_buffer: FnCodecDequeueInputBuffer,
        pub(super) codec_get_input_buffer: FnCodecGetInputBuffer,
        pub(super) codec_queue_input_buffer: FnCodecQueueInputBuffer,
        pub(super) codec_dequeue_output_buffer: FnCodecDequeueOutputBuffer,
        pub(super) codec_release_output_buffer: FnCodecReleaseOutputBuffer,
        pub(super) codec_release_output_buffer_at_time: Option<FnCodecReleaseOutputBufferAtTime>,
        pub(super) format_new: FnFormatNew,
        pub(super) format_delete: FnFormatDelete,
        pub(super) format_set_string: FnFormatSetString,
        pub(super) format_set_int32: FnFormatSetInt32,
        pub(super) format_set_buffer: Option<FnFormatSetBuffer>,
    }

    #[cfg(target_os = "android")]
    static NDK_SYMBOLS: OnceLock<Option<NdkSymbols>> = OnceLock::new();
    #[cfg(target_os = "android")]
    static NDK_DECODER_PROBED: OnceLock<bool> = OnceLock::new();

    #[cfg(target_os = "android")]
    unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = unsafe { dlsym(handle, name.as_ptr().cast::<c_char>()) };
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    #[cfg(target_os = "android")]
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
                        codec_get_input_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_getInputBuffer\0",
                        )?,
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
                        codec_release_output_buffer_at_time: load_sym(
                            libmediandk,
                            b"AMediaCodec_releaseOutputBufferAtTime\0",
                        ),
                        format_new: load_sym(libmediandk, b"AMediaFormat_new\0")?,
                        format_delete: load_sym(libmediandk, b"AMediaFormat_delete\0")?,
                        format_set_string: load_sym(libmediandk, b"AMediaFormat_setString\0")?,
                        format_set_int32: load_sym(libmediandk, b"AMediaFormat_setInt32\0")?,
                        format_set_buffer: load_sym(libmediandk, b"AMediaFormat_setBuffer\0"),
                    })
                })
                .as_ref()
        }

        fn has_hardware_decoder(&self) -> bool {
            *NDK_DECODER_PROBED.get_or_init(|| unsafe {
                let probe = (self.codec_create_decoder_by_type)(c"video/hevc".as_ptr());
                if !probe.is_null() {
                    let _ = (self.codec_delete)(probe);
                    return true;
                }
                let probe_avc = (self.codec_create_decoder_by_type)(c"video/avc".as_ptr());
                if !probe_avc.is_null() {
                    let _ = (self.codec_delete)(probe_avc);
                    return true;
                }
                false
            })
        }
    }

    pub struct NdkCallbacks {
        pub on_needs_keyframe: Arc<dyn Fn() + Send + Sync>,
        pub on_first_frame: Arc<dyn Fn(u32, u32) + Send + Sync>,
    }

    pub(super) struct ActiveCodec {
        syms: &'static NdkSymbols,
        codec: *mut AMediaCodec,
        config: DecoderConfigKey,
        hdr_static_info: Option<[u8; CTA861_HDR_STATIC_INFO_LEN]>,
        drain_stop: Arc<AtomicBool>,
        drain_faulted: Arc<AtomicBool>,
        output_produced: Arc<AtomicBool>,
        drain_thread: Option<JoinHandle<()>>,
    }

    impl Drop for ActiveCodec {
        fn drop(&mut self) {
            self.drain_stop.store(true, Ordering::Release);
            if let Some(handle) = self.drain_thread.take()
                && handle.thread().id() != std::thread::current().id()
            {
                let _ = handle.join();
            }
            if !self.codec.is_null() {
                unsafe {
                    let _ = (self.syms.codec_stop)(self.codec);
                    let _ = (self.syms.codec_delete)(self.codec);
                }
                self.codec = ptr::null_mut();
            }
        }
    }

    pub(super) struct FeederWorker {
        pub(super) syms: &'static NdkSymbols,
        pub(super) window: *mut ANativeWindow,
        pub(super) queue: Arc<(Mutex<FeederQueue>, Condvar)>,
        pub(super) telemetry: Arc<NdkTelemetry>,
        pub(super) callbacks: NdkCallbacks,
        pub(super) active: Option<ActiveCodec>,
        pub(super) last_submitted: Option<(u32, u32)>,
        pub(super) skipped_disposable: BTreeSet<(u32, u32)>,
        pub(super) awaiting_keyframe: bool,
        pub(super) last_keyframe_req: Option<Instant>,
        pub(super) faults: FaultTracker,
    }

    impl FeederWorker {
        fn should_abort_retry(&self, current: VideoFrameHeader) -> bool {
            self.queue
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .should_abort_retry(current)
        }

        /// Handles a fatal input-side HAL error (`dequeue < -1`, null/undersized input buffer,
        /// `queue != AMEDIA_OK`, or mid-retry drain fault). Tears down the faulted codec,
        /// advances `FaultTracker`, and returns `false` (`FallbackToJava`) once threshold is hit.
        fn handle_input_fault(&mut self) -> bool {
            self.active = None;
            self.last_submitted = None;
            self.skipped_disposable.clear();
            self.awaiting_keyframe = true;
            if self.faults.on_fault() {
                self.telemetry
                    .fallback_triggered
                    .store(true, Ordering::Release);
                return false;
            }
            self.request_keyframe_throttled();
            true
        }

        fn request_keyframe_throttled(&mut self) {
            let now = Instant::now();
            let should = match self.last_keyframe_req {
                None => true,
                Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
            };
            if should {
                self.last_keyframe_req = Some(now);
                (self.callbacks.on_needs_keyframe)();
            }
        }

        fn configure_codec(
            &mut self,
            cfg: DecoderConfigKey,
            hdr_static_info: Option<[u8; CTA861_HDR_STATIC_INFO_LEN]>,
        ) -> bool {
            self.active = None;

            let mime = match cfg.codec {
                VideoCodec::Hevc => c"video/hevc",
                VideoCodec::H264 => c"video/avc",
            };

            let codec = unsafe { (self.syms.codec_create_decoder_by_type)(mime.as_ptr()) };
            if codec.is_null() {
                return false;
            }

            let spec = NdkFormatSpec::from_key_with_hdr_static_info(cfg, hdr_static_info);
            let mut adaptive_enabled = true;
            let configured = self.try_configure(codec, mime.as_ptr(), spec, true, true, true, true)
                || self.try_configure(codec, mime.as_ptr(), spec, true, false, true, true)
                || self.try_configure(codec, mime.as_ptr(), spec, false, false, true, true)
                || {
                    // 4th bare-format fallback WITHOUT Qualcomm/MediaTek vendor keys or adaptive
                    // max-width/max-height for strict MediaTek/Exynos/OEM HALs.
                    adaptive_enabled = false;
                    self.try_configure(codec, mime.as_ptr(), spec, false, false, false, false)
                };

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

            let active_cfg = if adaptive_enabled {
                cfg.with_adaptive_bounds(
                    spec.adaptive_max_width as u16,
                    spec.adaptive_max_height as u16,
                )
            } else {
                cfg.with_adaptive_bounds(0, 0)
            };

            let drain_stop = Arc::new(AtomicBool::new(false));
            let drain_faulted = Arc::new(AtomicBool::new(false));
            let output_produced = Arc::new(AtomicBool::new(false));
            let stop_flag = drain_stop.clone();
            let fault_flag = drain_faulted.clone();
            let produced_flag = output_produced.clone();
            self.telemetry.output().in_flight.clear();
            let drain_telemetry = self.telemetry.clone();
            let on_first_frame = self.callbacks.on_first_frame.clone();
            let syms = self.syms;
            let codec_addr = codec as usize;
            let fallback_fps = u32::from(cfg.target_fps.clamp(30, 120));

            let drain_thread = std::thread::Builder::new()
                .name("vela-ndk-drain".into())
                .spawn(move || {
                    let codec_ptr = codec_addr as *mut AMediaCodec;
                    let mut info = AMediaCodecBufferInfo::default();
                    let mut playout_pacer = super::AdaptivePlayoutPacer::new(fallback_fps);
                    while !stop_flag.load(Ordering::Acquire) {
                        let idx = unsafe {
                            (syms.codec_dequeue_output_buffer)(codec_ptr, &mut info, 4_000)
                        };
                        if idx >= 0 {
                            if info.size <= 0
                                || info.flags & AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG != 0
                            {
                                unsafe {
                                    (syms.codec_release_output_buffer)(
                                        codec_ptr,
                                        idx as usize,
                                        false,
                                    );
                                }
                                continue;
                            }
                            let now_ns = now_monotonic_ns();
                            let ultra_low = drain_telemetry.is_ultra_low_latency();
                            let last_input_ns = drain_telemetry.last_user_input_ns();
                            let pts_us = info.presentation_time_us.max(0) as u64;
                            let scheduled_ns = playout_pacer.compute_render_timestamp_ns_with_mode(
                                now_ns,
                                pts_us,
                                fallback_fps,
                                ultra_low,
                                last_input_ns,
                            );
                            let release_status = unsafe {
                                match (scheduled_ns, syms.codec_release_output_buffer_at_time) {
                                    (Some(ts_ns), Some(release_at)) => {
                                        let delay_x10 = ((ts_ns.saturating_sub(now_ns)) / 100_000)
                                            .clamp(0, i64::from(u16::MAX))
                                            as u16;
                                        drain_telemetry.set_playout_delay_ms_x10(delay_x10);
                                        release_at(codec_ptr, idx as usize, ts_ns)
                                    }
                                    _ => {
                                        drain_telemetry.set_playout_delay_ms_x10(0);
                                        (syms.codec_release_output_buffer)(
                                            codec_ptr,
                                            idx as usize,
                                            true,
                                        )
                                    }
                                }
                            };
                            if release_status == AMEDIA_OK {
                                produced_flag.store(true, Ordering::Release);
                                let was_first = drain_telemetry
                                    .record_output_rendered_at(info.presentation_time_us, now_ns);
                                if was_first {
                                    let snap = drain_telemetry.snapshot();
                                    on_first_frame(snap.active_width, snap.active_height);
                                }
                            }
                        } else if idx == AMEDIACODEC_INFO_TRY_AGAIN_LATER
                            || idx == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED
                            || idx == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED
                        {
                            continue;
                        } else {
                            fault_flag.store(true, Ordering::Release);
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
                syms: self.syms,
                codec,
                config: active_cfg,
                hdr_static_info: spec.hdr_static_info,
                drain_stop,
                drain_faulted,
                output_produced,
                drain_thread,
            });
            self.last_submitted = None;
            self.skipped_disposable.clear();
            true
        }

        #[allow(clippy::too_many_arguments)]
        fn try_configure(
            &self,
            codec: *mut AMediaCodec,
            mime: *const c_char,
            spec: NdkFormatSpec,
            include_operating_rate: bool,
            include_profile: bool,
            include_vendor_keys: bool,
            include_adaptive_max: bool,
        ) -> bool {
            let fmt = unsafe { (self.syms.format_new)() };
            if fmt.is_null() {
                return false;
            }
            unsafe {
                (self.syms.format_set_string)(fmt, c"mime".as_ptr(), mime);
                (self.syms.format_set_int32)(fmt, c"width".as_ptr(), spec.width);
                (self.syms.format_set_int32)(fmt, c"height".as_ptr(), spec.height);
                (self.syms.format_set_int32)(fmt, c"max-input-size".as_ptr(), spec.max_input_size);
                (self.syms.format_set_int32)(fmt, c"low-latency".as_ptr(), 1);
                if include_vendor_keys {
                    // Vendor low-latency keys required where Android 9/10 OMX or OEM Codec2 HALs
                    // ignore standard API 30+ "low-latency" and otherwise buffer 3-8 frames
                    // (Amlogic S905X3/S905X4, Qualcomm, MediaTek/Rockchip, Exynos, HiSilicon).
                    for &(key, val) in super::VENDOR_LOW_LATENCY_INT32_KEYS {
                        (self.syms.format_set_int32)(fmt, key.as_ptr(), val);
                    }
                }
                if include_adaptive_max {
                    (self.syms.format_set_int32)(
                        fmt,
                        c"max-width".as_ptr(),
                        spec.adaptive_max_width,
                    );
                    (self.syms.format_set_int32)(
                        fmt,
                        c"max-height".as_ptr(),
                        spec.adaptive_max_height,
                    );
                }
                (self.syms.format_set_int32)(fmt, c"frame-rate".as_ptr(), spec.frame_rate);
                if include_operating_rate {
                    (self.syms.format_set_int32)(
                        fmt,
                        c"operating-rate".as_ptr(),
                        spec.operating_rate,
                    );
                }
                if include_profile && let Some(profile) = spec.hevc_profile {
                    (self.syms.format_set_int32)(fmt, c"profile".as_ptr(), profile);
                }
                (self.syms.format_set_int32)(fmt, c"priority".as_ptr(), 0);
                if let Some(range) = spec.color_range {
                    (self.syms.format_set_int32)(fmt, c"color-range".as_ptr(), range);
                }
                (self.syms.format_set_int32)(fmt, c"color-standard".as_ptr(), spec.color_standard);
                (self.syms.format_set_int32)(fmt, c"color-transfer".as_ptr(), spec.color_transfer);
                if spec.color_transfer == COLOR_TRANSFER_ST2084
                    && let (Some(buf), Some(set_buffer)) =
                        (&spec.hdr_static_info, self.syms.format_set_buffer)
                {
                    set_buffer(
                        fmt,
                        c"hdr-static-info".as_ptr(),
                        buf.as_ptr().cast::<c_void>(),
                        buf.len(),
                    );
                }
            }

            let status =
                unsafe { (self.syms.codec_configure)(codec, fmt, self.window, ptr::null_mut(), 0) };
            unsafe {
                let _ = (self.syms.format_delete)(fmt);
            }
            status == AMEDIA_OK
        }

        /// Returns `false` if the decoder permanently faulted and must fall back to Java MediaCodec.
        pub(super) fn feed_one(
            &mut self,
            header: VideoFrameHeader,
            payload: &[u8],
            video_cfg: NdkVideoConfig,
            received_ns: i64,
        ) -> bool {
            if payload.is_empty() || header.width == 0 || header.height == 0 {
                return true;
            }

            // Only reset consecutive fault counter AFTER the drain thread produced a real output buffer!
            if let Some(act) = self.active.as_ref() {
                if act.output_produced.load(Ordering::Acquire) {
                    self.faults.on_output_produced();
                }
                if act.drain_faulted.load(Ordering::Acquire) {
                    self.active = None;
                    self.last_submitted = None;
                    self.skipped_disposable.clear();
                    self.awaiting_keyframe = true;
                    if self.faults.on_fault() {
                        self.telemetry
                            .fallback_triggered
                            .store(true, Ordering::Release);
                        return false;
                    }
                }
            }

            let target_cfg = DecoderConfigKey::from_header_and_config(header, video_cfg);
            let keyframe_hdr_static_info = if header.is_keyframe() {
                resolve_hdr10_cta861_static_info(header.codec, target_cfg.color_transfer, payload)
            } else {
                None
            };
            let needs_reconfig = self.active.as_ref().is_none_or(|act| {
                !act.config.matches_active_codec(&target_cfg)
                    || (header.is_keyframe() && act.hdr_static_info != keyframe_hdr_static_info)
            });

            if needs_reconfig {
                if !header.is_keyframe() {
                    self.awaiting_keyframe = true;
                    self.request_keyframe_throttled();
                    return true;
                }
                if !self.configure_codec(target_cfg, keyframe_hdr_static_info) {
                    self.telemetry
                        .fallback_triggered
                        .store(true, Ordering::Release);
                    return false;
                }
            } else if !header.is_keyframe() {
                if self.awaiting_keyframe {
                    self.request_keyframe_throttled();
                    return true;
                }
                let continuous = is_frame_continuous_with_disposable_skips(
                    self.last_submitted,
                    header,
                    &mut self.skipped_disposable,
                );
                if !continuous {
                    self.awaiting_keyframe = true;
                    self.request_keyframe_throttled();
                    return true;
                }
            }

            let (codec_ptr, drain_faulted) = match self.active.as_ref() {
                Some(active) => (active.codec, active.drain_faulted.clone()),
                None => {
                    self.telemetry
                        .fallback_triggered
                        .store(true, Ordering::Release);
                    return false;
                }
            };

            let max_attempts = if header.is_keyframe() {
                IDR_DEQUEUE_MAX_ATTEMPTS
            } else if header.is_disposable() {
                1
            } else {
                REF_DEQUEUE_MAX_ATTEMPTS
            };

            let mut in_idx: isize = AMEDIACODEC_INFO_TRY_AGAIN_LATER;
            let mut aborted_by_queue = false;
            for attempt in 0..max_attempts {
                if attempt > 0 {
                    if drain_faulted.load(Ordering::Acquire) {
                        return self.handle_input_fault();
                    }
                    if self.should_abort_retry(header) {
                        aborted_by_queue = true;
                        break;
                    }
                }
                in_idx = unsafe {
                    (self.syms.codec_dequeue_input_buffer)(codec_ptr, DEQUEUE_INPUT_TIMEOUT_US)
                };
                if in_idx != AMEDIACODEC_INFO_TRY_AGAIN_LATER {
                    break;
                }
                if drain_faulted.load(Ordering::Acquire) {
                    return self.handle_input_fault();
                }
                if self.should_abort_retry(header) {
                    aborted_by_queue = true;
                    break;
                }
            }

            if aborted_by_queue {
                return true;
            }
            if in_idx < AMEDIACODEC_INFO_TRY_AGAIN_LATER {
                return self.handle_input_fault();
            }
            if in_idx == AMEDIACODEC_INFO_TRY_AGAIN_LATER {
                if header.is_disposable() {
                    // Dropping a disposable frame on input backpressure NEVER breaks reference chain!
                    self.skipped_disposable
                        .insert((header.gop_id, header.frame_id));
                    return true;
                }
                // Exhausted bounded retry budget on transient backpressure; request keyframe
                // recovery without falsely counting transient -1 as a fatal HAL fault.
                self.awaiting_keyframe = true;
                self.request_keyframe_throttled();
                return true;
            }

            let mut cap: usize = 0;
            let dst =
                unsafe { (self.syms.codec_get_input_buffer)(codec_ptr, in_idx as usize, &mut cap) };
            if dst.is_null() || payload.len() > cap {
                unsafe {
                    let _ = (self.syms.codec_queue_input_buffer)(
                        codec_ptr,
                        in_idx as usize,
                        0,
                        0,
                        0,
                        0,
                    );
                }
                return self.handle_input_fault();
            }

            unsafe {
                ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
            }
            let flags = if header.is_keyframe() {
                AMEDIACODEC_BUFFER_FLAG_KEY_FRAME
            } else {
                0
            };
            let input_pts_us = if header.pts_us > 0 {
                header.pts_us
            } else {
                now_monotonic_us()
            };
            let input_pts_us = self.telemetry.register_input(
                VideoFrameHeader {
                    pts_us: input_pts_us,
                    ..header
                },
                received_ns,
            );
            let status = unsafe {
                (self.syms.codec_queue_input_buffer)(
                    codec_ptr,
                    in_idx as usize,
                    0,
                    payload.len(),
                    input_pts_us,
                    flags,
                )
            };
            if status != AMEDIA_OK {
                return self.handle_input_fault();
            }

            if header.is_keyframe() {
                self.awaiting_keyframe = false;
                self.skipped_disposable.clear();
            }
            self.last_submitted = Some((header.gop_id, header.frame_id));
            true
        }
    }

    impl Drop for FeederWorker {
        fn drop(&mut self) {
            // Stop/join `vela-ndk-drain` and stop/delete `AMediaCodec` strictly BEFORE releasing
            // `ANativeWindow` so BufferQueue producer ownership tears down cleanly even on unwind.
            self.active = None;
            if !self.window.is_null() {
                unsafe {
                    (self.syms.window_release)(self.window);
                }
                self.window = ptr::null_mut();
            }
        }
    }

    /// Non-blocking handle to the dedicated native `AMediaCodec` feeder/drain pipeline.
    pub struct NdkVideoDecoder {
        queue: Arc<(Mutex<FeederQueue>, Condvar)>,
        telemetry: Arc<NdkTelemetry>,
        feeder_join: Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    impl NdkVideoDecoder {
        /// Acquires an `ANativeWindow` from a Java `android.view.Surface` and spawns the dedicated
        /// native `vela-ndk-feeder` thread without blocking the calling UI thread on HAL configure.
        ///
        /// # Safety
        /// `jni_env` and `surface` must be valid JNI pointers for the current JNI call.
        #[cfg(target_os = "android")]
        pub unsafe fn attach(
            jni_env: *mut c_void,
            surface: *mut c_void,
            initial_config: NdkVideoConfig,
            telemetry: Arc<NdkTelemetry>,
            callbacks: NdkCallbacks,
        ) -> Option<Self> {
            if jni_env.is_null() || surface.is_null() {
                return None;
            }
            let syms = NdkSymbols::get()?;
            if !syms.has_hardware_decoder() {
                return None;
            }

            let window = unsafe { (syms.window_from_surface)(jni_env, surface) };
            if window.is_null() {
                return None;
            }

            telemetry.reset_for_attach();
            let queue = Arc::new((Mutex::new(FeederQueue::new(initial_config)), Condvar::new()));
            let worker_queue = queue.clone();
            let worker_telemetry = telemetry.clone();
            let window_addr = window as usize;

            let spawned = std::thread::Builder::new()
                .name("vela-ndk-feeder".into())
                .spawn(move || {
                    let mut worker = FeederWorker {
                        syms,
                        window: window_addr as *mut ANativeWindow,
                        queue: worker_queue.clone(),
                        telemetry: worker_telemetry,
                        callbacks,
                        active: None,
                        last_submitted: None,
                        skipped_disposable: BTreeSet::new(),
                        awaiting_keyframe: true,
                        last_keyframe_req: None,
                        faults: FaultTracker::default(),
                    };

                    let (lock, cvar) = &*worker_queue;
                    loop {
                        let (item, cfg) = {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                guard.drain_skipped_disposable_into(&mut worker.skipped_disposable);
                                if guard.is_closed() {
                                    break (None, guard.config());
                                }
                                if let Some(next) = guard.pop_next() {
                                    worker.telemetry.set_feeder_queue_depth(guard.len());
                                    break (Some(next), guard.config());
                                }
                                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                        };

                        let Some((header, payload, received_ns)) = item else {
                            break;
                        };
                        if !worker.feed_one(header, &payload, cfg, received_ns) {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            guard.close();
                            break;
                        }
                    }

                    drop(worker);
                });

            let Ok(join_handle) = spawned else {
                unsafe {
                    (syms.window_release)(window);
                }
                return None;
            };

            telemetry.set_decoder_active(true);
            Some(Self {
                queue,
                telemetry,
                feeder_join: Mutex::new(Some(join_handle)),
            })
        }

        pub fn set_config(&self, cfg: NdkVideoConfig) {
            let (lock, _) = &*self.queue;
            lock.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_config(cfg);
        }

        pub fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            if ids.is_empty() {
                return;
            }
            let (lock, _) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            for &(gop_id, frame_id) in ids {
                q.record_skipped_disposable(gop_id, frame_id);
            }
        }

        /// Enqueues one Annex-B video frame to the dedicated feeder thread without blocking Tokio.
        pub fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            if self.telemetry.fallback_triggered.load(Ordering::Acquire) {
                return SubmitOutcome::FallbackToJava;
            }
            if payload.is_empty() || header.width == 0 || header.height == 0 {
                return SubmitOutcome::DroppedAwaitingKeyframe;
            }

            let received_ns = now_monotonic_ns();
            let queue_limit = super::effective_feeder_queue_limit(
                self.telemetry.is_ultra_low_latency(),
                received_ns,
                self.telemetry.last_user_input_ns(),
            );
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            let res = q.push_frame_with_limit(header, payload, received_ns, queue_limit);
            self.telemetry.set_feeder_queue_depth(q.len());
            match res {
                QueuePushOutcome::Enqueued => {
                    cvar.notify_one();
                    SubmitOutcome::Submitted
                }
                QueuePushOutcome::DroppedDisposable => SubmitOutcome::DroppedAwaitingKeyframe,
                QueuePushOutcome::DroppedNeedsKeyframe => {
                    if q.should_request_keyframe_now(Instant::now()) {
                        SubmitOutcome::NeedsKeyframe
                    } else {
                        SubmitOutcome::DroppedAwaitingKeyframe
                    }
                }
                QueuePushOutcome::Closed => SubmitOutcome::FallbackToJava,
            }
        }

        /// Signals asynchronous shutdown of the feeder & drain threads and `ANativeWindow` release
        /// without ever blocking Android's UI thread.
        pub fn request_shutdown(&self) {
            let (lock, cvar) = &*self.queue;
            lock.lock().unwrap_or_else(|e| e.into_inner()).close();
            cvar.notify_all();
        }

        /// Signals shutdown and synchronously joins the feeder thread so `AMediaCodec_stop`/`delete`
        /// and `ANativeWindow_release` complete before another decoder attaches to the same `Surface`.
        /// Holds `feeder_join` across `join()` so concurrent callers also wait until teardown finishes,
        /// and safely skips joining if invoked on the feeder thread itself.
        pub fn shutdown_and_join(&self) {
            self.request_shutdown();
            join_thread_if_not_self(&self.feeder_join);
        }
    }

    impl ManagedVideoDecoder for NdkVideoDecoder {
        fn set_config(&self, cfg: NdkVideoConfig) {
            NdkVideoDecoder::set_config(self, cfg);
        }

        fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            NdkVideoDecoder::record_skipped_disposable(self, ids);
        }

        fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            NdkVideoDecoder::submit_frame(self, header, payload)
        }

        fn request_shutdown(&self) {
            NdkVideoDecoder::request_shutdown(self);
        }

        fn shutdown_and_join(&self) {
            NdkVideoDecoder::shutdown_and_join(self);
        }
    }

    impl Drop for NdkVideoDecoder {
        fn drop(&mut self) {
            self.telemetry.set_decoder_active(false);
            self.shutdown_and_join();
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use imp::now_monotonic_ns;
#[cfg(target_os = "android")]
pub use imp::{NdkCallbacks, NdkVideoDecoder};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use vela_protocol::{
        VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT,
    };

    #[test]
    fn decoder_config_key_tracks_ten_bit_chroma_444_fps_and_color_metadata() {
        let base = VideoFrameHeader {
            gop_id: 1,
            frame_id: 1,
            pts_us: 0,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let ten_bit = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT,
            ..base
        };
        let chroma_444 = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_CHROMA_444,
            ..base
        };
        let both = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT | VIDEO_FLAG_CHROMA_444,
            ..base
        };

        let k_base = DecoderConfigKey::from_header(base);
        let k_10 = DecoderConfigKey::from_header(ten_bit);
        let k_444 = DecoderConfigKey::from_header(chroma_444);
        let k_both = DecoderConfigKey::from_header(both);

        assert!(!k_base.is_ten_bit && !k_base.is_chroma_444);
        assert!(k_10.is_ten_bit && !k_10.is_chroma_444);
        assert!(!k_444.is_ten_bit && k_444.is_chroma_444);
        assert!(k_both.is_ten_bit && k_both.is_chroma_444);
        assert_ne!(k_base, k_10);
        assert_ne!(k_base, k_444);
        assert_ne!(k_10, k_444);
        assert_ne!(k_10, k_both);

        // Format spec honors negotiated 60Hz (not hardcoded 120), 10-bit HEVC Main10 profile,
        // and explicit limited vs full color range + BT.2020/PQ metadata.
        let cfg_60_limited = NdkVideoConfig::sanitized(
            60,
            COLOR_RANGE_LIMITED,
            COLOR_STANDARD_BT2020,
            COLOR_TRANSFER_ST2084,
        );
        let spec_10 = NdkFormatSpec::from_key(DecoderConfigKey::from_header_and_config(
            ten_bit,
            cfg_60_limited,
        ));
        assert_eq!(spec_10.frame_rate, 60);
        assert_eq!(spec_10.operating_rate, 120);
        assert_eq!(spec_10.hevc_profile, Some(HEVC_PROFILE_MAIN10));
        assert_eq!(spec_10.color_range, Some(COLOR_RANGE_LIMITED));
        assert_eq!(spec_10.color_standard, COLOR_STANDARD_BT2020);
        assert_eq!(spec_10.color_transfer, COLOR_TRANSFER_ST2084);

        let cfg_default = NdkVideoConfig::default();
        assert_eq!(cfg_default.color_range, COLOR_RANGE_AUTO);
        assert_eq!(
            NdkFormatSpec::from_key(DecoderConfigKey::from_header(base)).color_range,
            None
        );

        let cfg_auto_120 = NdkVideoConfig::sanitized(
            120,
            COLOR_RANGE_AUTO,
            COLOR_STANDARD_BT709,
            COLOR_TRANSFER_SDR_VIDEO,
        );
        let spec_8 =
            NdkFormatSpec::from_key(DecoderConfigKey::from_header_and_config(base, cfg_auto_120));
        assert_eq!(spec_8.frame_rate, 120);
        assert_eq!(spec_8.operating_rate, 120);
        assert_eq!(spec_8.hevc_profile, None);
        assert_eq!(spec_8.color_range, None);
        assert_eq!(spec_8.adaptive_max_width, 2560);
        assert_eq!(spec_8.adaptive_max_height, 1600);

        // HEVC 4:4:4 8-bit (`0x10000`) & 10-bit (`0x20000`) profile hints.
        let spec_444_8 = NdkFormatSpec::from_key(k_444);
        let spec_444_10 = NdkFormatSpec::from_key(k_both);
        assert_eq!(spec_444_8.hevc_profile, Some(HEVC_PROFILE_MAIN_444_8));
        assert_eq!(spec_444_10.hevc_profile, Some(HEVC_PROFILE_MAIN_444_10));

        // Adaptive playback reuses active codec across in-place DRS resolution changes <= max.
        let active_adaptive = k_base.with_adaptive_bounds(2560, 1600);
        let drs_down = DecoderConfigKey::from_header(VideoFrameHeader {
            width: 1600,
            height: 1000,
            ..base
        });
        let drs_over = DecoderConfigKey::from_header(VideoFrameHeader {
            width: 3840,
            height: 2160,
            ..base
        });
        assert!(active_adaptive.matches_active_codec(&drs_down));
        assert!(!active_adaptive.matches_active_codec(&drs_over));
        // Without adaptive bounds (bare fallback), resolution change forces reconfigure.
        assert!(!k_base.matches_active_codec(&drs_down));
    }

    #[test]
    fn adaptive_playout_pacer_zero_tax_on_lan_and_smooths_cellular_bursts() {
        let mut pacer = AdaptivePlayoutPacer::new(60);
        let frame_interval_ns: i64 = 16_666_667; // 60Hz
        let mut now_ns: i64 = 1_000_000_000;
        let mut pts_us: u64 = 100_000;

        // 1. Clean LAN / USB (jitter < 2ms): EVERY frame returns None -> 0.0ms added latency!
        for i in 0..30i64 {
            let jitter_ns = if i % 2 == 0 { 1_000_000 } else { 0 };
            let ts = pacer.compute_render_timestamp_ns(now_ns + jitter_ns, pts_us, 60);
            assert_eq!(
                ts,
                None,
                "clean LAN/USB frame #{i} (peak_jitter={:.2}ms) must bypass playout delay with 0.0ms tax",
                pacer.peak_jitter_ms()
            );
            now_ns += frame_interval_ns;
            pts_us += 16_667;
        }

        // 2. Cellular 50ms air-interface stall followed by 4 bunched burst frames within 2ms:
        //    must smooth across VSync slots (>= 0.85 * frame_interval spacing) bounded <= 80ms lookahead.
        now_ns += 50_000_000; // 50ms radio stall
        let mut scheduled = Vec::new();
        for burst_idx in 0..4i64 {
            let arrival = now_ns + burst_idx * 500_000; // 0.5ms apart
            let ts = pacer
                .compute_render_timestamp_ns(arrival, pts_us, 60)
                .expect("cellular burst after 50ms stall must activate smoothing");
            assert!(ts >= arrival);
            assert!(
                ts <= arrival + PLAYOUT_MAX_SCHEDULE_AHEAD_NS,
                "scheduled render must stay bounded <= 80ms lookahead"
            );
            scheduled.push(ts);
            pts_us += 16_667;
        }
        let min_spacing = (frame_interval_ns * 85) / 100;
        for w in scheduled.windows(2) {
            assert!(
                w[1] - w[0] >= min_spacing,
                "bunched burst frames must space >= 0.85 * frameInterval ({min_spacing}ns), got {}ns",
                w[1] - w[0]
            );
        }

        // 3. Idle gap (> 250ms) resets anchor cleanly without stale drift and returns None.
        let after_idle_ns = now_ns + 400_000_000;
        let after_idle_pts = pts_us + 400_000;
        assert_eq!(
            pacer.compute_render_timestamp_ns(after_idle_ns, after_idle_pts, 60),
            None
        );
    }

    #[test]
    fn adaptive_playout_pacer_interactive_and_ultra_low_latency_bypass_and_tight_limits() {
        let mut pacer = AdaptivePlayoutPacer::new(60);
        let frame_interval_ns: i64 = 16_666_667;
        let mut now_ns: i64 = 10_000_000_000;
        let mut pts_us: u64 = 1_000_000;

        // Seed baseline frame.
        assert_eq!(
            pacer.compute_render_timestamp_ns_with_mode(now_ns, pts_us, 60, false, 0),
            None
        );

        // 1. Ultra-low-latency mode stays strictly 0.0ms on clean LAN (jitter < 4ms), and applies
        //    tightly bounded <= 24ms smoothing (not 0ms raw stutter or 65ms desktop delay) on a
        //    50ms WAN stall!
        now_ns += frame_interval_ns + 50_000_000;
        pts_us += 16_667;
        let ull_sched = pacer
            .compute_render_timestamp_ns_with_mode(now_ns, pts_us, 60, true, 0)
            .expect("ultra_low_latency must apply bounded smoothing on 50ms WAN stall");
        let ull_delay_ms = (ull_sched - now_ns) / 1_000_000;
        assert!(
            (0..=24).contains(&ull_delay_ms),
            "ultra_low_latency delay on 50ms stall must stay tightly bounded <= 24ms, got {ull_delay_ms}ms"
        );

        // 2. Active interactive input (< 5s ago) with < 20ms jitter forces 0ms bypass & queue cap = 2.
        let mut pacer2 = AdaptivePlayoutPacer::new(60);
        let t0: i64 = 20_000_000_000;
        assert_eq!(
            pacer2.compute_render_timestamp_ns_with_mode(t0, 100_000, 60, false, t0),
            None
        );
        // 15ms jitter (< 20ms) with input 1s ago -> 0ms bypass!
        assert_eq!(
            pacer2.compute_render_timestamp_ns_with_mode(
                t0 + frame_interval_ns + 15_000_000,
                116_667,
                60,
                false,
                t0,
            ),
            None
        );
        assert_eq!(effective_feeder_queue_limit(true, t0, 0), 2);
        assert_eq!(
            effective_feeder_queue_limit(false, t0 + 1_000_000_000, t0),
            2
        );
        assert_eq!(
            effective_feeder_queue_limit(false, t0 + 6_000_000_000, t0),
            3
        );

        // 3. Passive mode clamps playout delay <= PLAYOUT_MAX_DELAY_NS and decays over wall-clock.
        let mut pacer3 = AdaptivePlayoutPacer::new(60);
        let p0: i64 = 30_000_000_000;
        assert_eq!(pacer3.compute_render_timestamp_ns(p0, 200_000, 60), None);
        let arrival1 = p0 + frame_interval_ns + 25_000_000;
        let ts1 = pacer3
            .compute_render_timestamp_ns(arrival1, 216_667, 60)
            .expect("25ms passive stall activates smoothing");
        assert!(ts1 - arrival1 <= PLAYOUT_MAX_DELAY_NS);

        // 4. NdkTelemetry records decode_time_us_p95, rendered_fps, and latency flags accurately.
        let tel = NdkTelemetry::default();
        tel.set_decoder_active(true);
        tel.set_ultra_low_latency(true);
        tel.set_feeder_queue_depth(2);
        tel.set_playout_delay_ms_x10(0);
        for i in 1..=10u64 {
            let enq_ns = (i as i64) * 16_000_000;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: i as u32,
                pts_us: i * 16_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if i == 1 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let pts = tel.register_input(hdr, enq_ns);
            let _ = tel.record_output_rendered_at(pts as i64, enq_ns + 4_500_000);
        }
        let snap = tel.snapshot();
        assert!(snap.ndk_decoder_active);
        assert!(snap.ultra_low_latency_active);
        assert_eq!(snap.feeder_queue_depth, 2);
        assert_eq!(snap.playout_delay_ms_x10, 0);
        assert_eq!(snap.decode_time_us_p95, 4_500);
        assert_eq!(snap.rendered_fps, 10);
        // After > 1s with no new frames rendered, snapshot_at() decays rendered_fps cleanly to 0.
        let static_snap = tel.snapshot_at(2_000_000_000);
        assert_eq!(static_snap.rendered_fps, 0);
    }

    #[test]
    fn compute_max_input_size_respects_floor_and_resolution() {
        assert_eq!(compute_max_input_size(1280, 720), 2 * 1024 * 1024);
        assert_eq!(compute_max_input_size(2560, 1600), 2560 * 1600);
        assert_eq!(compute_max_input_size(3840, 2160), 3840 * 2160);
    }

    #[test]
    fn feeder_queue_evicts_stale_gop_on_idr_and_skips_disposable_without_idr_storm() {
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        let mut q = FeederQueue::new(NdkVideoConfig::default());
        for fid in 1..=MAX_FEEDER_QUEUE_FRAMES as u32 {
            let flags = if fid == 2 { VIDEO_FLAG_DISPOSABLE } else { 0 };
            assert_eq!(
                q.push_frame(make(1, fid, flags), Bytes::from_static(b"f"), 1),
                QueuePushOutcome::Enqueued
            );
        }
        assert_eq!(q.len(), MAX_FEEDER_QUEUE_FRAMES);

        // Pushing a disposable frame when full drops cleanly without IDR request
        assert_eq!(
            q.push_frame(
                make(1, 9, VIDEO_FLAG_DISPOSABLE),
                Bytes::from_static(b"d"),
                1
            ),
            QueuePushOutcome::DroppedDisposable
        );

        // Pushing a reference frame when full evicts queued disposable frame #2 instead of failing!
        assert_eq!(
            q.push_frame(make(1, 10, 0), Bytes::from_static(b"ref"), 1),
            QueuePushOutcome::Enqueued
        );
        let mut skipped = BTreeSet::new();
        q.drain_skipped_disposable_into(&mut skipped);
        assert!(skipped.contains(&(1, 2)));
        assert!(skipped.contains(&(1, 9)));

        // Continuity check accepts frame 3 right after frame 1 when frame 2 was confirmed disposable
        assert!(is_frame_continuous_with_disposable_skips(
            Some((1, 1)),
            make(1, 3, 0),
            &mut skipped
        ));
        // But missing unconfirmed reference frame 4 MUST fail continuity check
        assert!(!is_frame_continuous_with_disposable_skips(
            Some((1, 3)),
            make(1, 5, 0),
            &mut skipped
        ));

        // Fresh IDR from GOP 2 flushes obsolete GOP 1 frames immediately
        assert_eq!(
            q.push_frame(
                make(2, 11, VIDEO_FLAG_KEYFRAME),
                Bytes::from_static(b"idr"),
                1
            ),
            QueuePushOutcome::Enqueued
        );
        assert_eq!(q.len(), 1);
        let (first, _, _) = q.pop_next().unwrap();
        assert_eq!((first.gop_id, first.frame_id), (2, 11));
    }

    #[test]
    fn fault_tracker_resets_only_after_real_decoded_output_and_telemetry_tracks_first_frame() {
        let mut faults = FaultTracker::default();
        assert!(!faults.on_fault());
        assert_eq!(faults.count(), 1);
        // Without a real decoded output buffer, the second fault triggers Java fallback!
        assert!(faults.on_fault());
        assert_eq!(faults.count(), 2);

        // After drain produces a real decoded frame, consecutive faults reset cleanly to 0
        faults.on_output_produced();
        assert_eq!(faults.count(), 0);
        assert!(!faults.on_fault());

        let tel = NdkTelemetry::default();
        let header = VideoFrameHeader {
            gop_id: 4,
            frame_id: 99,
            pts_us: 0,
            width: 2800,
            height: 1752,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let a = tel.register_input(header, 100);
        let late_a = tel.register_input(
            VideoFrameHeader {
                flags: 0,
                frame_id: 100,
                pts_us: 10,
                ..header
            },
            0,
        );
        let b = tel.register_input(
            VideoFrameHeader {
                gop_id: 5,
                ..header
            },
            200,
        );
        assert_ne!(a, b);
        assert_eq!(tel.snapshot(), NdkTelemetrySnapshot::default());
        assert!(!tel.record_output_rendered(999));
        assert!(tel.record_output_rendered(a as i64));
        assert!(!tel.record_output_rendered(a as i64));
        let snap = tel.snapshot();
        assert!(snap.first_frame_rendered);
        assert_eq!(snap.decoded_frames, 1);
        assert_eq!(snap.gop_start_ns, 100);
        assert_eq!(
            (
                snap.latest_gop_id,
                snap.latest_frame_id,
                snap.active_width,
                snap.active_height
            ),
            (4, 99, 2800, 1752)
        );
        // A delayed P-frame still belongs to A even after a new keyframe is queued.
        assert!(!tel.record_output_rendered(late_a as i64));
        assert_eq!(tel.snapshot().gop_start_ns, 100);
        assert!(!tel.record_output_rendered(b as i64));
        assert_eq!(tel.snapshot().decoded_frames, 3);
        assert_eq!(tel.snapshot().latest_gop_id, 5);
        assert_eq!(tel.snapshot().gop_start_ns, 200);
        tel.reset_for_attach();
        assert_eq!(tel.snapshot(), NdkTelemetrySnapshot::default());
    }

    struct SurfaceTracker {
        active_owners: AtomicU32,
        max_concurrent_owners: AtomicU32,
        total_attached: AtomicU32,
        total_released: AtomicU32,
    }

    impl Default for SurfaceTracker {
        fn default() -> Self {
            Self {
                active_owners: AtomicU32::new(0),
                max_concurrent_owners: AtomicU32::new(0),
                total_attached: AtomicU32::new(0),
                total_released: AtomicU32::new(0),
            }
        }
    }

    impl SurfaceTracker {
        fn acquire(&self) {
            self.total_attached.fetch_add(1, Ordering::SeqCst);
            let now = self.active_owners.fetch_add(1, Ordering::SeqCst) + 1;
            let mut prev_max = self.max_concurrent_owners.load(Ordering::Acquire);
            while now > prev_max {
                match self.max_concurrent_owners.compare_exchange_weak(
                    prev_max,
                    now,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(cur) => prev_max = cur,
                }
            }
        }

        fn release(&self) {
            self.active_owners.fetch_sub(1, Ordering::SeqCst);
            self.total_released.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Host-runnable decoder fixture mirroring `NdkVideoDecoder`'s exact feeder-thread + Drop-join
    /// + `ANativeWindow_release` teardown semantics for deterministic concurrency testing.
    struct TestFeederDecoder {
        queue: Arc<(Mutex<FeederQueue>, std::sync::Condvar)>,
        feeder_join: Mutex<Option<std::thread::JoinHandle<()>>>,
        force_fallback: AtomicBool,
        codec_stopped_before_window_release: Arc<AtomicBool>,
        window_released: Arc<AtomicBool>,
    }

    impl TestFeederDecoder {
        fn spawn(
            surface: Arc<SurfaceTracker>,
            teardown_delay: Duration,
            force_fallback: bool,
        ) -> Self {
            surface.acquire();
            let queue = Arc::new((
                Mutex::new(FeederQueue::new(NdkVideoConfig::default())),
                std::sync::Condvar::new(),
            ));
            let codec_stopped_before_window_release = Arc::new(AtomicBool::new(false));
            let window_released = Arc::new(AtomicBool::new(false));

            let q_bg = queue.clone();
            let codec_stopped_bg = codec_stopped_before_window_release.clone();
            let win_rel_bg = window_released.clone();

            let jh = std::thread::Builder::new()
                .name("test-ndk-feeder".into())
                .spawn(move || {
                    let (lock, cvar) = &*q_bg;
                    loop {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.is_closed() {
                            break;
                        }
                        if guard.pop_next().is_some() {
                            continue;
                        }
                        drop(cvar.wait(guard).unwrap_or_else(|e| e.into_inner()));
                    }
                    // Simulate HAL AMediaCodec_stop/delete latency before ANativeWindow_release.
                    if !teardown_delay.is_zero() {
                        std::thread::sleep(teardown_delay);
                    }
                    // ActiveCodec drops strictly BEFORE ANativeWindow_release.
                    codec_stopped_bg.store(true, Ordering::Release);
                    surface.release();
                    win_rel_bg.store(true, Ordering::Release);
                })
                .unwrap();

            Self {
                queue,
                feeder_join: Mutex::new(Some(jh)),
                force_fallback: AtomicBool::new(force_fallback),
                codec_stopped_before_window_release,
                window_released,
            }
        }
    }

    impl ManagedVideoDecoder for TestFeederDecoder {
        fn set_config(&self, cfg: NdkVideoConfig) {
            self.queue
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_config(cfg);
        }

        fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            let mut q = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
            for &(gop, fid) in ids {
                q.record_skipped_disposable(gop, fid);
            }
        }

        fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            if self.force_fallback.load(Ordering::Acquire) {
                return SubmitOutcome::FallbackToJava;
            }
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            match q.push_frame(header, payload, 1) {
                QueuePushOutcome::Enqueued => {
                    cvar.notify_one();
                    SubmitOutcome::Submitted
                }
                QueuePushOutcome::DroppedDisposable => SubmitOutcome::DroppedAwaitingKeyframe,
                QueuePushOutcome::DroppedNeedsKeyframe => SubmitOutcome::NeedsKeyframe,
                QueuePushOutcome::Closed => SubmitOutcome::FallbackToJava,
            }
        }

        fn request_shutdown(&self) {
            let (lock, cvar) = &*self.queue;
            lock.lock().unwrap_or_else(|e| e.into_inner()).close();
            cvar.notify_all();
        }

        fn shutdown_and_join(&self) {
            self.request_shutdown();
            join_thread_if_not_self(&self.feeder_join);
        }
    }

    impl Drop for TestFeederDecoder {
        fn drop(&mut self) {
            self.shutdown_and_join();
        }
    }

    #[test]
    fn ndk_slot_fallback_to_java_joins_feeder_strictly_before_java_video_emit_and_drop_joins() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let barrier = CallbackBarrier::new();
        let surface = Arc::new(SurfaceTracker::default());
        let slot = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());

        let win_released_cell = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
        let codec_before_win_cell = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
        assert!(slot.attach_with(&barrier, || {
            let dec = TestFeederDecoder::spawn(surface.clone(), Duration::from_millis(35), true);
            *win_released_cell.lock().unwrap() = Some(dec.window_released.clone());
            *codec_before_win_cell.lock().unwrap() =
                Some(dec.codec_stopped_before_window_release.clone());
            Some(dec)
        }));
        let win_released = win_released_cell.lock().unwrap().clone().unwrap();
        let codec_before_win = codec_before_win_cell.lock().unwrap().clone().unwrap();

        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 1_000,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let payload = Bytes::from_static(b"\x00\x00\x00\x01\x40\x01");

        // Trigger FallbackToJava on Tokio worker; `submit_frame_or_fallback` must synchronously
        // join the feeder thread via `spawn_blocking` BEFORE returning `FallbackToJava` to emit_video.
        let outcome = rt.block_on(slot.submit_frame_or_fallback(&[], hdr, &payload));
        assert_eq!(outcome, Some(SubmitOutcome::FallbackToJava));
        assert!(
            win_released.load(Ordering::Acquire),
            "ANativeWindow_release must complete BEFORE FallbackToJava emits Java video frame"
        );
        assert!(codec_before_win.load(Ordering::Acquire));
        assert!(slot.is_empty());
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);
        assert_eq!(surface.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // Verify Drop alone joins feeder thread cleanly without leaking ANativeWindow.
        let dec_drop = TestFeederDecoder::spawn(surface.clone(), Duration::from_millis(25), false);
        let drop_released = dec_drop.window_released.clone();
        drop(dec_drop);
        assert!(
            drop_released.load(Ordering::Acquire),
            "Drop must join feeder thread and release ANativeWindow before returning"
        );
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);

        // Verify `join_thread_if_not_self` skips self-join without panic/deadlock and preserves
        // the JoinHandle for external joining.
        let slot_self = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
        let ready = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let self_checked = Arc::new(AtomicBool::new(false));
        {
            let slot_bg = slot_self.clone();
            let ready_bg = ready.clone();
            let checked_bg = self_checked.clone();
            let jh = std::thread::spawn(move || {
                let (lock, cvar) = &*ready_bg;
                let mut g = lock.lock().unwrap();
                while !*g {
                    g = cvar.wait(g).unwrap();
                }
                drop(g);
                join_thread_if_not_self(&slot_bg);
                checked_bg.store(true, Ordering::Release);
            });
            *slot_self.lock().unwrap() = Some(jh);
            let (lock, cvar) = &*ready;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        for _ in 0..200 {
            if self_checked.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(self_checked.load(Ordering::Acquire));
        assert!(
            slot_self.lock().unwrap().is_some(),
            "self-thread call must preserve JoinHandle for external join"
        );
        join_thread_if_not_self(&slot_self);
        assert!(slot_self.lock().unwrap().is_none());

        rt.shutdown_timeout(Duration::from_millis(250));
    }

    #[test]
    fn ndk_slot_serializes_concurrent_attach_detach_disconnect_and_blocks_late_attach() {
        // 1. Race attach (25ms build window) against detach_and_join:
        //    detach must wait on surface_op_lock and never return leaving a stale decoder attached.
        let surface = Arc::new(SurfaceTracker::default());
        let barrier = Arc::new(CallbackBarrier::new());
        let slot = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());

        let build_entered = Arc::new(AtomicBool::new(false));
        let slot_a = slot.clone();
        let barrier_a = barrier.clone();
        let surface_a = surface.clone();
        let entered_a = build_entered.clone();
        let attach_thread = std::thread::spawn(move || {
            slot_a.attach_with(&barrier_a, || {
                entered_a.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(25));
                Some(TestFeederDecoder::spawn(
                    surface_a,
                    Duration::from_millis(15),
                    false,
                ))
            })
        });

        for _ in 0..200 {
            if build_entered.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(build_entered.load(Ordering::Acquire));

        // Detach arrives mid-attach: MUST serialize after attach, take the new decoder, and join it!
        slot.detach_and_join();
        assert!(
            slot.is_empty(),
            "detach_and_join must never leave a racing attach's decoder installed"
        );
        assert_eq!(
            surface.active_owners.load(Ordering::SeqCst),
            0,
            "ANativeWindow_release must complete before detach_and_join returns"
        );
        assert!(attach_thread.join().unwrap());
        assert_eq!(surface.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // 2. Race attach against disconnect (`mark_stopped` mid-build):
        //    attach must re-check `stopped` before storing, tear down immediately, and return false.
        let build_entered2 = Arc::new(AtomicBool::new(false));
        let slot_b = slot.clone();
        let barrier_b = barrier.clone();
        let surface_b = surface.clone();
        let entered_b = build_entered2.clone();
        let attach_thread2 = std::thread::spawn(move || {
            slot_b.attach_with(&barrier_b, || {
                entered_b.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(25));
                Some(TestFeederDecoder::spawn(
                    surface_b,
                    Duration::from_millis(15),
                    false,
                ))
            })
        });

        for _ in 0..200 {
            if build_entered2.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(build_entered2.load(Ordering::Acquire));

        // Exact nativeDisconnect sequence: mark_stopped BEFORE detach_and_join.
        barrier.mark_stopped();
        slot.detach_and_join();
        assert!(!attach_thread2.join().unwrap());
        assert!(slot.is_empty());
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);

        // 3. Late attach after disconnect MUST be rejected without even invoking build().
        let late_build_called = Arc::new(AtomicBool::new(false));
        let called_ref = late_build_called.clone();
        assert!(!slot.attach_with(&barrier, || {
            called_ref.store(true, Ordering::SeqCst);
            None
        }));
        assert!(!late_build_called.load(Ordering::SeqCst));
        assert!(slot.is_empty());

        // 4. FallbackToJava racing concurrent detach_and_join: detach MUST wait until
        //    ANativeWindow_release finishes, and concurrent re-attach is never clobbered.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let barrier2 = Arc::new(CallbackBarrier::new());
        let surface2 = Arc::new(SurfaceTracker::default());
        let slot2 = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(40),
                true,
            ))
        }));

        let slot2_bg = slot2.clone();
        let hdr = VideoFrameHeader {
            gop_id: 2,
            frame_id: 0,
            pts_us: 2_000,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let payload = Bytes::from_static(b"\x00\x00\x00\x01\x40\x01");
        let payload1 = payload.clone();
        let fb_task =
            rt.spawn(async move { slot2_bg.submit_frame_or_fallback(&[], hdr, &payload1).await });
        std::thread::sleep(Duration::from_millis(5));
        // Concurrent detach during FallbackToJava join MUST NOT return before surface release!
        slot2.detach_and_join();
        assert_eq!(
            surface2.active_owners.load(Ordering::SeqCst),
            0,
            "detach racing FallbackToJava must wait for ANativeWindow_release"
        );
        let fb_outcome = rt.block_on(fb_task).unwrap();
        assert_eq!(fb_outcome, Some(SubmitOutcome::FallbackToJava));
        assert_eq!(surface2.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // Concurrent re-attach while old decoder is falling back must NOT be clobbered!
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(40),
                true,
            ))
        }));
        let slot2_bg2 = slot2.clone();
        let fb_task2 =
            rt.spawn(async move { slot2_bg2.submit_frame_or_fallback(&[], hdr, &payload).await });
        std::thread::sleep(Duration::from_millis(5));
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(10),
                false,
            ))
        }));
        let fb_outcome2 = rt.block_on(fb_task2).unwrap();
        assert!(
            matches!(
                fb_outcome2,
                Some(SubmitOutcome::Submitted | SubmitOutcome::NeedsKeyframe)
            ),
            "concurrent attach during FallbackToJava must never trigger spurious Java fallback (got {fb_outcome2:?})"
        );
        assert!(!slot2.is_empty());
        assert_eq!(
            surface2.max_concurrent_owners.load(Ordering::SeqCst),
            1,
            "Surface BufferQueue must never have >1 concurrent owner (-EBUSY)"
        );

        slot2.detach_and_join();
        assert_eq!(surface2.active_owners.load(Ordering::SeqCst), 0);
        assert_eq!(
            surface2.total_attached.load(Ordering::SeqCst),
            surface2.total_released.load(Ordering::SeqCst)
        );
        rt.shutdown_timeout(Duration::from_millis(250));
    }

    #[test]
    fn feeder_worker_retries_try_again_later_for_idrs_and_falls_back_on_fatal_input_faults() {
        use std::cell::RefCell;
        use std::ffi::{c_char, c_long, c_void};
        use std::sync::Condvar;
        use std::sync::atomic::AtomicUsize;

        type TryAgainHook = Box<dyn FnMut(usize) + Send>;

        struct MockHalController {
            dequeue_results: Mutex<VecDeque<isize>>,
            queue_results: Mutex<VecDeque<i32>>,
            dequeue_calls: AtomicUsize,
            queue_calls: AtomicUsize,
            empty_release_calls: AtomicUsize,
            return_null_buffer: AtomicBool,
            reported_cap: AtomicUsize,
            on_try_again: Mutex<Option<TryAgainHook>>,
        }

        impl Default for MockHalController {
            fn default() -> Self {
                Self {
                    dequeue_results: Mutex::new(VecDeque::new()),
                    queue_results: Mutex::new(VecDeque::new()),
                    dequeue_calls: AtomicUsize::new(0),
                    queue_calls: AtomicUsize::new(0),
                    empty_release_calls: AtomicUsize::new(0),
                    return_null_buffer: AtomicBool::new(false),
                    reported_cap: AtomicUsize::new(4096),
                    on_try_again: Mutex::new(None),
                }
            }
        }

        struct MockCodecInstance {
            ctrl: Arc<MockHalController>,
            input_buf: Box<[u8; 4096]>,
        }

        thread_local! {
            static CURRENT_MOCK_HAL: RefCell<Option<Arc<MockHalController>>> = const { RefCell::new(None) };
        }

        unsafe extern "C" fn mock_window_from_surface(
            _env: *mut c_void,
            _surface: *mut c_void,
        ) -> *mut imp::ANativeWindow {
            std::ptr::dangling_mut::<imp::ANativeWindow>()
        }
        unsafe extern "C" fn mock_window_release(_window: *mut imp::ANativeWindow) {}
        unsafe extern "C" fn mock_codec_create(_mime: *const c_char) -> *mut imp::AMediaCodec {
            let ctrl = CURRENT_MOCK_HAL.with(|cell| {
                cell.borrow()
                    .clone()
                    .expect("mock HAL controller installed")
            });
            let inst = Box::new(MockCodecInstance {
                ctrl,
                input_buf: Box::new([0u8; 4096]),
            });
            Box::into_raw(inst).cast::<imp::AMediaCodec>()
        }
        unsafe extern "C" fn mock_codec_configure(
            _codec: *mut imp::AMediaCodec,
            _fmt: *const imp::AMediaFormat,
            _surface: *mut imp::ANativeWindow,
            _crypto: *mut c_void,
            _flags: u32,
        ) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_codec_start(_codec: *mut imp::AMediaCodec) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_codec_stop(_codec: *mut imp::AMediaCodec) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_codec_delete(codec: *mut imp::AMediaCodec) -> i32 {
            if !codec.is_null() {
                unsafe {
                    drop(Box::from_raw(codec.cast::<MockCodecInstance>()));
                }
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_codec_dequeue_input(
            codec: *mut imp::AMediaCodec,
            _timeout_us: i64,
        ) -> isize {
            let inst = unsafe { &*(codec.cast::<MockCodecInstance>()) };
            let call_num = inst.ctrl.dequeue_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let res = inst
                .ctrl
                .dequeue_results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(0);
            if res == imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER
                && let Some(cb) = inst.ctrl.on_try_again.lock().unwrap().as_mut()
            {
                cb(call_num);
            }
            res
        }
        unsafe extern "C" fn mock_codec_get_input_buffer(
            codec: *mut imp::AMediaCodec,
            _idx: usize,
            out_size: *mut usize,
        ) -> *mut u8 {
            let inst = unsafe { &mut *(codec.cast::<MockCodecInstance>()) };
            if inst.ctrl.return_null_buffer.load(Ordering::Acquire) {
                unsafe {
                    *out_size = 0;
                }
                return std::ptr::null_mut();
            }
            let cap = inst.ctrl.reported_cap.load(Ordering::Acquire).min(4096);
            unsafe {
                *out_size = cap;
            }
            inst.input_buf.as_mut_ptr()
        }
        unsafe extern "C" fn mock_codec_queue_input(
            codec: *mut imp::AMediaCodec,
            _idx: usize,
            _offset: c_long,
            size: usize,
            _time_us: u64,
            _flags: u32,
        ) -> i32 {
            let inst = unsafe { &*(codec.cast::<MockCodecInstance>()) };
            if size == 0 {
                inst.ctrl.empty_release_calls.fetch_add(1, Ordering::SeqCst);
                return imp::AMEDIA_OK;
            }
            inst.ctrl.queue_calls.fetch_add(1, Ordering::SeqCst);
            inst.ctrl
                .queue_results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(imp::AMEDIA_OK)
        }
        unsafe extern "C" fn mock_codec_dequeue_output(
            _codec: *mut imp::AMediaCodec,
            _info: *mut imp::AMediaCodecBufferInfo,
            _timeout_us: i64,
        ) -> isize {
            std::thread::sleep(Duration::from_millis(1));
            imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER
        }
        unsafe extern "C" fn mock_codec_release_output(
            _codec: *mut imp::AMediaCodec,
            _idx: usize,
            _render: bool,
        ) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_format_new() -> *mut imp::AMediaFormat {
            std::ptr::dangling_mut::<imp::AMediaFormat>()
        }
        unsafe extern "C" fn mock_format_delete(_fmt: *mut imp::AMediaFormat) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn mock_format_set_string(
            _fmt: *mut imp::AMediaFormat,
            _name: *const c_char,
            _value: *const c_char,
        ) {
        }
        unsafe extern "C" fn mock_format_set_int32(
            _fmt: *mut imp::AMediaFormat,
            _name: *const c_char,
            _value: i32,
        ) {
        }

        static MOCK_SYMS: imp::NdkSymbols = imp::NdkSymbols {
            window_from_surface: mock_window_from_surface,
            window_release: mock_window_release,
            codec_create_decoder_by_type: mock_codec_create,
            codec_configure: mock_codec_configure,
            codec_start: mock_codec_start,
            codec_stop: mock_codec_stop,
            codec_delete: mock_codec_delete,
            codec_dequeue_input_buffer: mock_codec_dequeue_input,
            codec_get_input_buffer: mock_codec_get_input_buffer,
            codec_queue_input_buffer: mock_codec_queue_input,
            codec_dequeue_output_buffer: mock_codec_dequeue_output,
            codec_release_output_buffer: mock_codec_release_output,
            codec_release_output_buffer_at_time: None,
            format_new: mock_format_new,
            format_delete: mock_format_delete,
            format_set_string: mock_format_set_string,
            format_set_int32: mock_format_set_int32,
            format_set_buffer: None,
        };

        let make_hdr = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_666,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };
        let cfg = NdkVideoConfig::default();
        let make_worker = |ctrl: Arc<MockHalController>| {
            CURRENT_MOCK_HAL.with(|cell| *cell.borrow_mut() = Some(ctrl));
            let kf_reqs = Arc::new(AtomicUsize::new(0));
            let kf_reqs_cb = kf_reqs.clone();
            let telemetry = Arc::new(NdkTelemetry::default());
            let queue = Arc::new((Mutex::new(FeederQueue::new(cfg)), Condvar::new()));
            let worker = imp::FeederWorker {
                syms: &MOCK_SYMS,
                window: std::ptr::null_mut(),
                queue: queue.clone(),
                telemetry: telemetry.clone(),
                callbacks: imp::NdkCallbacks {
                    on_needs_keyframe: Arc::new(move || {
                        kf_reqs_cb.fetch_add(1, Ordering::SeqCst);
                    }),
                    on_first_frame: Arc::new(|_, _| {}),
                },
                active: None,
                last_submitted: None,
                skipped_disposable: BTreeSet::new(),
                awaiting_keyframe: true,
                last_keyframe_req: None,
                faults: FaultTracker::default(),
            };
            (worker, queue, telemetry, kf_reqs)
        };

        // 1. Transient -1 (AMEDIACODEC_INFO_TRY_AGAIN_LATER) retries boundedly for IDR & P-frame
        //    without dropping the IDR, requesting a keyframe, or advancing FaultTracker.
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.dequeue_results.lock().unwrap().extend([
                imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER,
                imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER,
                imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER,
                0, // IDR succeeds on 4th attempt
                imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER,
                imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER,
                1, // P-frame succeeds on 3rd attempt
            ]);
            let (mut worker, _q, tel, kf_reqs) = make_worker(ctrl.clone());
            assert!(worker.feed_one(make_hdr(1, 0, VIDEO_FLAG_KEYFRAME), b"idr-bytes", cfg, 1));
            assert_eq!(ctrl.dequeue_calls.load(Ordering::SeqCst), 4);
            assert_eq!(ctrl.queue_calls.load(Ordering::SeqCst), 1);
            assert_eq!(kf_reqs.load(Ordering::SeqCst), 0);
            assert_eq!(worker.faults.count(), 0);
            assert!(!tel.snapshot().fallback_triggered);
            assert_eq!(
                tel.snapshot().latest_gop_id,
                0,
                "queued IDR is not an output"
            );

            assert!(worker.feed_one(make_hdr(1, 1, 0), b"p1-bytes", cfg, 1));
            assert_eq!(ctrl.dequeue_calls.load(Ordering::SeqCst), 7);
            assert_eq!(ctrl.queue_calls.load(Ordering::SeqCst), 2);
            assert_eq!(kf_reqs.load(Ordering::SeqCst), 0);
            assert_eq!(worker.faults.count(), 0);
        }

        // 2. Bounded -1 retry aborts immediately when a newer IDR arrives in FeederQueue.
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.dequeue_results
                .lock()
                .unwrap()
                .extend([imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER; 16]);
            let (mut worker, queue, tel, kf_reqs) = make_worker(ctrl.clone());
            let q_hook = queue.clone();
            *ctrl.on_try_again.lock().unwrap() = Some(Box::new(move |attempt| {
                if attempt == 2 {
                    q_hook.0.lock().unwrap().push_frame(
                        make_hdr(2, 0, VIDEO_FLAG_KEYFRAME),
                        Bytes::from_static(b"newer-idr"),
                        2,
                    );
                }
            }));
            assert!(worker.feed_one(make_hdr(1, 0, VIDEO_FLAG_KEYFRAME), b"old-idr", cfg, 1));
            assert_eq!(
                ctrl.dequeue_calls.load(Ordering::SeqCst),
                2,
                "retry loop must abort early once newer GOP 2 IDR arrives"
            );
            assert_eq!(kf_reqs.load(Ordering::SeqCst), 0);
            assert_eq!(worker.faults.count(), 0);
            assert!(!tel.snapshot().fallback_triggered);
        }

        // 3. Fatal dequeueInputBuffer (< -1) advances FaultTracker and returns false (FallbackToJava).
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.dequeue_results
                .lock()
                .unwrap()
                .extend([-10_000, -10_000]);
            let (mut worker, _q, tel, kf_reqs) = make_worker(ctrl.clone());
            assert!(worker.feed_one(make_hdr(1, 0, VIDEO_FLAG_KEYFRAME), b"idr-1", cfg, 1));
            assert_eq!(worker.faults.count(), 1);
            assert!(!tel.snapshot().fallback_triggered);
            assert_eq!(kf_reqs.load(Ordering::SeqCst), 1);

            assert!(!worker.feed_one(make_hdr(2, 0, VIDEO_FLAG_KEYFRAME), b"idr-2", cfg, 1));
            assert_eq!(worker.faults.count(), 2);
            assert!(tel.snapshot().fallback_triggered);
        }

        // 4. Null input buffer advances FaultTracker and returns false (FallbackToJava).
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.return_null_buffer.store(true, Ordering::Release);
            let (mut worker, _q, tel, _kf) = make_worker(ctrl.clone());
            assert!(worker.feed_one(make_hdr(1, 0, VIDEO_FLAG_KEYFRAME), b"idr-1", cfg, 1));
            assert_eq!(worker.faults.count(), 1);
            assert_eq!(ctrl.empty_release_calls.load(Ordering::SeqCst), 1);
            assert!(!worker.feed_one(make_hdr(2, 0, VIDEO_FLAG_KEYFRAME), b"idr-2", cfg, 1));
            assert_eq!(worker.faults.count(), 2);
            assert_eq!(ctrl.empty_release_calls.load(Ordering::SeqCst), 2);
            assert!(tel.snapshot().fallback_triggered);
        }

        // 5. Undersized input buffer (payload > cap) advances FaultTracker and returns false.
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.reported_cap.store(4, Ordering::Release);
            let (mut worker, _q, tel, _kf) = make_worker(ctrl.clone());
            assert!(worker.feed_one(
                make_hdr(1, 0, VIDEO_FLAG_KEYFRAME),
                b"oversized-idr",
                cfg,
                1
            ));
            assert_eq!(worker.faults.count(), 1);
            assert!(!worker.feed_one(
                make_hdr(2, 0, VIDEO_FLAG_KEYFRAME),
                b"oversized-idr",
                cfg,
                1
            ));
            assert_eq!(worker.faults.count(), 2);
            assert!(tel.snapshot().fallback_triggered);
        }

        // 6. queueInputBuffer != AMEDIA_OK advances FaultTracker and returns false (FallbackToJava).
        {
            let ctrl = Arc::new(MockHalController::default());
            ctrl.queue_results
                .lock()
                .unwrap()
                .extend([-10_000, -10_000]);
            let (mut worker, _q, tel, _kf) = make_worker(ctrl.clone());
            assert!(worker.feed_one(make_hdr(1, 0, VIDEO_FLAG_KEYFRAME), b"idr-1", cfg, 1));
            assert_eq!(worker.faults.count(), 1);
            assert!(!worker.feed_one(make_hdr(2, 0, VIDEO_FLAG_KEYFRAME), b"idr-2", cfg, 1));
            assert_eq!(worker.faults.count(), 2);
            assert!(tel.snapshot().fallback_triggered);
        }

        CURRENT_MOCK_HAL.with(|cell| *cell.borrow_mut() = None);
    }

    #[test]
    fn feeder_worker_uses_fourth_bare_fallback_when_hal_rejects_vendor_keys_and_direct_lan_release()
    {
        use std::cell::RefCell;
        use std::collections::HashSet;
        use std::ffi::{CStr, c_char, c_long, c_void};
        use std::sync::Condvar;
        use std::sync::atomic::AtomicUsize;

        struct BareMockState {
            configure_attempts: AtomicUsize,
            reject_vendor_keys: AtomicBool,
            direct_release_calls: AtomicUsize,
            timed_release_calls: AtomicUsize,
            emit_one_output: AtomicBool,
        }

        struct MockFormat {
            keys: Mutex<HashSet<String>>,
        }

        struct BareMockCodec {
            state: Arc<BareMockState>,
            input_buf: Box<[u8; 4096]>,
        }

        thread_local! {
            static BARE_MOCK: RefCell<Option<Arc<BareMockState>>> = const { RefCell::new(None) };
        }

        unsafe extern "C" fn b_win_from(_: *mut c_void, _: *mut c_void) -> *mut imp::ANativeWindow {
            std::ptr::dangling_mut::<imp::ANativeWindow>()
        }
        unsafe extern "C" fn b_win_rel(_: *mut imp::ANativeWindow) {}
        unsafe extern "C" fn b_create(_: *const c_char) -> *mut imp::AMediaCodec {
            let state = BARE_MOCK.with(|c| c.borrow().clone().unwrap());
            Box::into_raw(Box::new(BareMockCodec {
                state,
                input_buf: Box::new([0u8; 4096]),
            }))
            .cast()
        }
        unsafe extern "C" fn b_format_new() -> *mut imp::AMediaFormat {
            Box::into_raw(Box::new(MockFormat {
                keys: Mutex::new(HashSet::new()),
            }))
            .cast()
        }
        unsafe extern "C" fn b_format_delete(fmt: *mut imp::AMediaFormat) -> i32 {
            if !fmt.is_null() {
                unsafe {
                    drop(Box::from_raw(fmt.cast::<MockFormat>()));
                }
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_format_set_str(
            fmt: *mut imp::AMediaFormat,
            name: *const c_char,
            _: *const c_char,
        ) {
            let f = unsafe { &*(fmt.cast::<MockFormat>()) };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            f.keys.lock().unwrap().insert(k);
        }
        unsafe extern "C" fn b_format_set_i32(
            fmt: *mut imp::AMediaFormat,
            name: *const c_char,
            _: i32,
        ) {
            let f = unsafe { &*(fmt.cast::<MockFormat>()) };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            f.keys.lock().unwrap().insert(k);
        }
        unsafe extern "C" fn b_configure(
            codec: *mut imp::AMediaCodec,
            fmt: *const imp::AMediaFormat,
            _: *mut imp::ANativeWindow,
            _: *mut c_void,
            _: u32,
        ) -> i32 {
            let inst = unsafe { &*(codec.cast::<BareMockCodec>()) };
            let f = unsafe { &*(fmt.cast::<MockFormat>()) };
            inst.state.configure_attempts.fetch_add(1, Ordering::SeqCst);
            let keys = f.keys.lock().unwrap();
            if inst.state.reject_vendor_keys.load(Ordering::Acquire)
                && (keys.contains("vendor.qti-ext-dec-low-latency.enable")
                    || keys.contains("vendor.rtc-ext-dec-low-latency.enable"))
            {
                return -10_000;
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_start(_: *mut imp::AMediaCodec) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_stop(_: *mut imp::AMediaCodec) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_delete(codec: *mut imp::AMediaCodec) -> i32 {
            if !codec.is_null() {
                unsafe {
                    drop(Box::from_raw(codec.cast::<BareMockCodec>()));
                }
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_deq_in(_: *mut imp::AMediaCodec, _: i64) -> isize {
            0
        }
        unsafe extern "C" fn b_get_in(
            codec: *mut imp::AMediaCodec,
            _: usize,
            out_size: *mut usize,
        ) -> *mut u8 {
            let inst = unsafe { &mut *(codec.cast::<BareMockCodec>()) };
            unsafe {
                *out_size = inst.input_buf.len();
            }
            inst.input_buf.as_mut_ptr()
        }
        unsafe extern "C" fn b_q_in(
            _: *mut imp::AMediaCodec,
            _: usize,
            _: c_long,
            _: usize,
            _: u64,
            _: u32,
        ) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_deq_out(
            codec: *mut imp::AMediaCodec,
            info: *mut imp::AMediaCodecBufferInfo,
            _: i64,
        ) -> isize {
            let inst = unsafe { &*(codec.cast::<BareMockCodec>()) };
            if inst.state.emit_one_output.swap(false, Ordering::AcqRel) {
                unsafe {
                    (*info).presentation_time_us = 16_667;
                    (*info).size = 1024;
                }
                return 0;
            }
            std::thread::sleep(Duration::from_millis(1));
            imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER
        }
        unsafe extern "C" fn b_rel_out(codec: *mut imp::AMediaCodec, _: usize, _: bool) -> i32 {
            let inst = unsafe { &*(codec.cast::<BareMockCodec>()) };
            inst.state
                .direct_release_calls
                .fetch_add(1, Ordering::SeqCst);
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn b_rel_out_at(codec: *mut imp::AMediaCodec, _: usize, _: i64) -> i32 {
            let inst = unsafe { &*(codec.cast::<BareMockCodec>()) };
            inst.state
                .timed_release_calls
                .fetch_add(1, Ordering::SeqCst);
            imp::AMEDIA_OK
        }

        static BARE_SYMS: imp::NdkSymbols = imp::NdkSymbols {
            window_from_surface: b_win_from,
            window_release: b_win_rel,
            codec_create_decoder_by_type: b_create,
            codec_configure: b_configure,
            codec_start: b_start,
            codec_stop: b_stop,
            codec_delete: b_delete,
            codec_dequeue_input_buffer: b_deq_in,
            codec_get_input_buffer: b_get_in,
            codec_queue_input_buffer: b_q_in,
            codec_dequeue_output_buffer: b_deq_out,
            codec_release_output_buffer: b_rel_out,
            codec_release_output_buffer_at_time: Some(b_rel_out_at),
            format_new: b_format_new,
            format_delete: b_format_delete,
            format_set_string: b_format_set_str,
            format_set_int32: b_format_set_i32,
            format_set_buffer: None,
        };

        let state = Arc::new(BareMockState {
            configure_attempts: AtomicUsize::new(0),
            reject_vendor_keys: AtomicBool::new(true),
            direct_release_calls: AtomicUsize::new(0),
            timed_release_calls: AtomicUsize::new(0),
            emit_one_output: AtomicBool::new(true),
        });
        BARE_MOCK.with(|c| *c.borrow_mut() = Some(state.clone()));

        let cfg = NdkVideoConfig::default();
        let telemetry = Arc::new(NdkTelemetry::default());
        let queue = Arc::new((Mutex::new(FeederQueue::new(cfg)), Condvar::new()));
        let mut worker = imp::FeederWorker {
            syms: &BARE_SYMS,
            window: std::ptr::null_mut(),
            queue,
            telemetry: telemetry.clone(),
            callbacks: imp::NdkCallbacks {
                on_needs_keyframe: Arc::new(|| {}),
                on_first_frame: Arc::new(|_, _| {}),
            },
            active: None,
            last_submitted: None,
            skipped_disposable: BTreeSet::new(),
            awaiting_keyframe: true,
            last_keyframe_req: None,
            faults: FaultTracker::default(),
        };

        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 16_667,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        assert!(worker.feed_one(hdr, b"idr-bytes", cfg, 1));
        // Attempts 1-3 all include Qualcomm/MTK vendor keys and fail -> 4th bare attempt succeeds!
        assert_eq!(state.configure_attempts.load(Ordering::SeqCst), 4);

        for _ in 0..100 {
            if state.direct_release_calls.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Clean LAN / initial frame (`None`) MUST use direct `releaseOutputBuffer(..., true)`, NOT `releaseOutputBufferAtTime`!
        assert_eq!(state.direct_release_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.timed_release_calls.load(Ordering::SeqCst), 0);

        drop(worker);
        BARE_MOCK.with(|c| *c.borrow_mut() = None);
    }

    #[test]
    fn vendor_low_latency_keys_include_amlogic_and_major_socs() {
        let keys: Vec<(&str, i32)> = VENDOR_LOW_LATENCY_INT32_KEYS
            .iter()
            .map(|(k, v)| (k.to_str().expect("utf8 cstr"), *v))
            .collect();
        assert!(
            keys.contains(&("vendor.low-latency.enable", 1)),
            "Amlogic S905X3/S905X4 OMX low-latency vendor key must be enabled"
        );
        assert!(keys.contains(&("vendor.qti-ext-dec-low-latency.enable", 1)));
        assert!(keys.contains(&("vendor.mtk-ext-dec-low-latency.enable", 1)));
        assert!(keys.contains(&("vendor.sec-dec-output.delay", 0)));
    }

    #[test]
    fn hdr10_cta861_encoding_reorders_st2086_gbr_to_rgb_and_scales_luminance_units() {
        let default_buf = Hdr10StaticMetadata::DEFAULT_DISPLAY_P3_1000.encode_cta861_3();
        assert_eq!(default_buf.len(), CTA861_HDR_STATIC_INFO_LEN);
        // Byte-exact CTA-861.3 Static Metadata Descriptor Type 1 for Display P3 + D65,
        // 1000 nits max (10_000_000 * 0.0001 -> 1000 cd/m^2 = 0x03E8),
        // 0.005 nits min (50 * 0.0001 -> 50 = 0x0032), MaxCLL 1000, MaxFALL 400.
        let expected_p3_1000: [u8; 25] = [
            0x00, // Descriptor ID = 0 (Type 1)
            0xD0, 0x84, // rx = 34000 (0.680)
            0x80, 0x3E, // ry = 16000 (0.320)
            0xC2, 0x33, // gx = 13250 (0.265)
            0xC4, 0x86, // gy = 34500 (0.690)
            0x4C, 0x1D, // bx = 7500  (0.150)
            0xB8, 0x0B, // by = 3000  (0.060)
            0x13, 0x3D, // wx = 15635 (0.3127)
            0x42, 0x40, // wy = 16450 (0.3290)
            0xE8, 0x03, // max_lum = 1000 cd/m^2
            0x32, 0x00, // min_lum = 50 (0.0050 cd/m^2)
            0xE8, 0x03, // max_cll = 1000 cd/m^2
            0x90, 0x01, // max_fall = 400 cd/m^2
        ];
        assert_eq!(default_buf, expected_p3_1000);

        // Verify BT.2020 custom values (4000 nits max, 0.001 nits = 10 min, 2500 MaxCLL, 600 MaxFALL)
        // to ensure G/B/R -> R/G/B mapping never accidentally swaps channels.
        let custom = Hdr10StaticMetadata {
            mastering: St2086MasteringDisplay {
                red_x: 35_400,                         // 0.708
                red_y: 14_600,                         // 0.292
                green_x: 8_500,                        // 0.170
                green_y: 39_850,                       // 0.797
                blue_x: 6_550,                         // 0.131
                blue_y: 2_300,                         // 0.046
                white_point_x: 15_635,                 // 0.3127
                white_point_y: 16_450,                 // 0.3290
                max_luminance_0_0001_nits: 40_000_000, // 4000 nits
                min_luminance_0_0001_nits: 10,         // 0.001 nits
            },
            cll: ContentLightLevelInfo {
                max_cll_nits: 2_500,
                max_fall_nits: 600,
            },
        }
        .encode_cta861_3();
        assert_eq!(custom[0], 0x00);
        assert_eq!(u16::from_le_bytes([custom[1], custom[2]]), 35_400);
        assert_eq!(u16::from_le_bytes([custom[3], custom[4]]), 14_600);
        assert_eq!(u16::from_le_bytes([custom[5], custom[6]]), 8_500);
        assert_eq!(u16::from_le_bytes([custom[7], custom[8]]), 39_850);
        assert_eq!(u16::from_le_bytes([custom[9], custom[10]]), 6_550);
        assert_eq!(u16::from_le_bytes([custom[11], custom[12]]), 2_300);
        assert_eq!(u16::from_le_bytes([custom[13], custom[14]]), 15_635);
        assert_eq!(u16::from_le_bytes([custom[15], custom[16]]), 16_450);
        assert_eq!(u16::from_le_bytes([custom[17], custom[18]]), 4_000);
        assert_eq!(u16::from_le_bytes([custom[19], custom[20]]), 10);
        assert_eq!(u16::from_le_bytes([custom[21], custom[22]]), 2_500);
        assert_eq!(u16::from_le_bytes([custom[23], custom[24]]), 600);
    }

    #[test]
    fn hevc_prefix_sei_parser_unescapes_rbsp_and_parses_137_and_144_payloads() {
        fn escape_rbsp(rbsp: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(rbsp.len() + 8);
            let mut zeros = 0usize;
            for &b in rbsp {
                if zeros == 2 && b <= 0x03 {
                    out.push(0x03);
                    zeros = 0;
                }
                out.push(b);
                if b == 0x00 {
                    zeros += 1;
                } else {
                    zeros = 0;
                }
            }
            out
        }

        // Build an RBSP containing:
        // 1) A dummy 260-byte user_data_unregistered SEI (type 5, 0xFF+5 size) to test multi-byte
        //    size continuation and multi-message Prefix SEI traversal.
        // 2) SEI 137 (Mastering Display Colour Volume, 24 bytes BE in ST 2086 G, B, R order)
        //    with min_luminance = 50 (0x00_00_00_32 -> forces 0x00 0x00 0x03 0x00 0x32 escaping!)
        //    and blue_y = 0x0001 (0x00 0x01 after blue_x ending in 0x00 -> forces another 0x03 escape!).
        // 3) SEI 144 (Content Light Level Info, 4 bytes BE: 1400 / 350).
        let mut sei_rbsp = Vec::new();
        sei_rbsp.push(5); // payloadType = 5
        sei_rbsp.push(0xFF);
        sei_rbsp.push(5); // payloadSize = 255 + 5 = 260
        sei_rbsp.extend(std::iter::repeat_n(0xAB, 260));

        // SEI 137 (24 bytes): G(13250, 34500), B(0x1D00=7424, 0x0001=1 -> triggers 00 00 03 01!),
        // R(34000, 16000), W(15635, 16450), max_lum = 15_000_000 (1500 nits), min_lum = 50 (0.005 nits -> triggers 00 00 03 00 32!).
        sei_rbsp.push(137);
        sei_rbsp.push(24);
        sei_rbsp.extend_from_slice(&13_250u16.to_be_bytes()); // Gx
        sei_rbsp.extend_from_slice(&34_500u16.to_be_bytes()); // Gy
        sei_rbsp.extend_from_slice(&0x1D00u16.to_be_bytes()); // Bx (ends in 0x00)
        sei_rbsp.extend_from_slice(&0x0001u16.to_be_bytes()); // By (0x00 0x01 -> 00 00 03 01 in EBSP!)
        sei_rbsp.extend_from_slice(&34_000u16.to_be_bytes()); // Rx
        sei_rbsp.extend_from_slice(&16_000u16.to_be_bytes()); // Ry
        sei_rbsp.extend_from_slice(&15_635u16.to_be_bytes()); // Wx
        sei_rbsp.extend_from_slice(&16_450u16.to_be_bytes()); // Wy
        sei_rbsp.extend_from_slice(&15_000_000u32.to_be_bytes()); // 1500 nits
        sei_rbsp.extend_from_slice(&50u32.to_be_bytes()); // 0.005 nits (00 00 00 32 -> 00 00 03 00 32 in EBSP!)

        // SEI 144 (4 bytes): MaxCLL = 1400, MaxFALL = 350
        sei_rbsp.push(144);
        sei_rbsp.push(4);
        sei_rbsp.extend_from_slice(&1_400u16.to_be_bytes());
        sei_rbsp.extend_from_slice(&350u16.to_be_bytes());
        sei_rbsp.push(0x80); // rbsp_trailing_bits

        let escaped = escape_rbsp(&sei_rbsp);
        assert!(
            escaped.len() > sei_rbsp.len(),
            "test vector must exercise 0x00 0x00 0x03 RBSP emulation-prevention bytes"
        );
        assert_eq!(unescape_hevc_rbsp(&escaped), sei_rbsp);

        // Assemble full Annex-B IDR access unit: VPS(32) + SPS(33) + PPS(34) + PREFIX_SEI(39) + IDR_W_RADL(19)
        let mut annex_b = Vec::new();
        annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 32 << 1, 0x01, 0xAA, 0xBB]);
        annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 33 << 1, 0x01, 0xCC, 0xDD]);
        annex_b.extend_from_slice(&[0x00, 0x00, 0x01, 34 << 1, 0x01, 0xEE]); // 3-byte start code
        annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x4E, 0x01]); // PREFIX_SEI_NUT (39)
        annex_b.extend_from_slice(&escaped);
        // Trailing IDR VCL slice containing fake 0x4E 0x01 bytes that must NOT be parsed after VCL break
        annex_b.extend_from_slice(&[
            0x00,
            0x00,
            0x00,
            0x01,
            19 << 1,
            0x01, // IDR_W_RADL (19 < 32)
            0x11,
            0x22,
            0x33,
            0x44,
        ]);

        let parsed = parse_hevc_prefix_sei_hdr_metadata(&annex_b);
        let md = parsed.mastering_display.expect("SEI 137 parsed");
        assert_eq!(md.red_x, 34_000);
        assert_eq!(md.red_y, 16_000);
        assert_eq!(md.green_x, 13_250);
        assert_eq!(md.green_y, 34_500);
        assert_eq!(md.blue_x, 0x1D00);
        assert_eq!(md.blue_y, 0x0001);
        assert_eq!(md.white_point_x, 15_635);
        assert_eq!(md.white_point_y, 16_450);
        assert_eq!(md.max_luminance_0_0001_nits, 15_000_000);
        assert_eq!(md.min_luminance_0_0001_nits, 50);

        let cll = parsed.content_light_level.expect("SEI 144 parsed");
        assert_eq!(cll.max_cll_nits, 1_400);
        assert_eq!(cll.max_fall_nits, 350);

        let cta = Hdr10StaticMetadata::from_hevc_payload_or_default(&annex_b).encode_cta861_3();
        assert_eq!(u16::from_le_bytes([cta[1], cta[2]]), 34_000); // R first in CTA-861.3!
        assert_eq!(u16::from_le_bytes([cta[5], cta[6]]), 13_250); // G second
        assert_eq!(u16::from_le_bytes([cta[9], cta[10]]), 0x1D00); // B third
        assert_eq!(u16::from_le_bytes([cta[11], cta[12]]), 0x0001);
        assert_eq!(u16::from_le_bytes([cta[17], cta[18]]), 1_500);
        assert_eq!(u16::from_le_bytes([cta[19], cta[20]]), 50);
        assert_eq!(u16::from_le_bytes([cta[21], cta[22]]), 1_400);
        assert_eq!(u16::from_le_bytes([cta[23], cta[24]]), 350);
    }

    #[test]
    fn hdr_static_info_attached_only_for_st2084_pq_and_never_for_sdr_or_hlg() {
        use std::cell::RefCell;
        use std::collections::HashMap;
        use std::ffi::{CStr, c_char, c_long, c_void};
        use std::sync::Condvar;
        use std::sync::atomic::AtomicUsize;

        // 1. Pure format spec red-line checks across all transfer functions.
        let hdr_frame = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 16_667,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT,
        };
        for sdr_or_non_pq in [
            COLOR_TRANSFER_SDR_VIDEO,
            COLOR_TRANSFER_LINEAR,
            COLOR_TRANSFER_HLG,
        ] {
            let cfg = NdkVideoConfig::sanitized(
                60,
                COLOR_RANGE_FULL,
                COLOR_STANDARD_BT709,
                sdr_or_non_pq,
            );
            let key = DecoderConfigKey::from_header_and_config(hdr_frame, cfg);
            let spec = NdkFormatSpec::from_key_and_payload(key, b"any-payload");
            assert_eq!(
                spec.hdr_static_info, None,
                "transfer={sdr_or_non_pq} MUST NEVER attach hdr-static-info"
            );
            assert_eq!(
                resolve_hdr10_cta861_static_info(VideoCodec::Hevc, sdr_or_non_pq, b"any-payload"),
                None
            );
        }

        // 2. End-to-end FeederWorker mock AMediaFormat_setBuffer capture test:
        //    - SDR 8-bit & SDR 10-bit: 0 `hdr-static-info` buffers attached!
        //    - PQ HDR10 without SEI: default 25-byte Display P3 1000/0.005 + 1000/400 attached!
        //    - PQ HDR10 P-frame without SEI: reuses active codec without tearing down!
        //    - PQ HDR10 IDR with custom SEI 144 (2200/500): reconfigures with updated 25-byte buffer!
        //    - Switching back PQ HDR10 -> SDR: reconfigures with 0 `hdr-static-info` buffers!
        #[derive(Default)]
        struct HdrMockCapture {
            configure_count: AtomicUsize,
            configured_buffers: Mutex<Vec<HashMap<String, Vec<u8>>>>,
        }

        struct HdrMockFormat {
            buffers: Mutex<HashMap<String, Vec<u8>>>,
        }

        struct HdrMockCodec {
            capture: Arc<HdrMockCapture>,
            input_buf: Box<[u8; 4096]>,
        }

        thread_local! {
            static HDR_CAPTURE: RefCell<Option<Arc<HdrMockCapture>>> = const { RefCell::new(None) };
        }

        unsafe extern "C" fn h_win_from(_: *mut c_void, _: *mut c_void) -> *mut imp::ANativeWindow {
            std::ptr::dangling_mut::<imp::ANativeWindow>()
        }
        unsafe extern "C" fn h_win_rel(_: *mut imp::ANativeWindow) {}
        unsafe extern "C" fn h_create(_: *const c_char) -> *mut imp::AMediaCodec {
            let capture = HDR_CAPTURE.with(|c| c.borrow().clone().unwrap());
            Box::into_raw(Box::new(HdrMockCodec {
                capture,
                input_buf: Box::new([0u8; 4096]),
            }))
            .cast()
        }
        unsafe extern "C" fn h_fmt_new() -> *mut imp::AMediaFormat {
            Box::into_raw(Box::new(HdrMockFormat {
                buffers: Mutex::new(HashMap::new()),
            }))
            .cast()
        }
        unsafe extern "C" fn h_fmt_del(fmt: *mut imp::AMediaFormat) -> i32 {
            if !fmt.is_null() {
                unsafe {
                    drop(Box::from_raw(fmt.cast::<HdrMockFormat>()));
                }
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn h_fmt_str(
            _: *mut imp::AMediaFormat,
            _: *const c_char,
            _: *const c_char,
        ) {
        }
        unsafe extern "C" fn h_fmt_i32(_: *mut imp::AMediaFormat, _: *const c_char, _: i32) {}
        unsafe extern "C" fn h_fmt_buf(
            fmt: *mut imp::AMediaFormat,
            name: *const c_char,
            data: *const c_void,
            size: usize,
        ) {
            let f = unsafe { &*(fmt.cast::<HdrMockFormat>()) };
            let key = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) }.to_vec();
            f.buffers.lock().unwrap().insert(key, bytes);
        }
        unsafe extern "C" fn h_configure(
            codec: *mut imp::AMediaCodec,
            fmt: *const imp::AMediaFormat,
            _: *mut imp::ANativeWindow,
            _: *mut c_void,
            _: u32,
        ) -> i32 {
            let inst = unsafe { &*(codec.cast::<HdrMockCodec>()) };
            let f = unsafe { &*(fmt.cast::<HdrMockFormat>()) };
            inst.capture.configure_count.fetch_add(1, Ordering::SeqCst);
            inst.capture
                .configured_buffers
                .lock()
                .unwrap()
                .push(f.buffers.lock().unwrap().clone());
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn h_ok(_: *mut imp::AMediaCodec) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn h_del(codec: *mut imp::AMediaCodec) -> i32 {
            if !codec.is_null() {
                unsafe {
                    drop(Box::from_raw(codec.cast::<HdrMockCodec>()));
                }
            }
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn h_deq_in(_: *mut imp::AMediaCodec, _: i64) -> isize {
            0
        }
        unsafe extern "C" fn h_get_in(
            codec: *mut imp::AMediaCodec,
            _: usize,
            out_size: *mut usize,
        ) -> *mut u8 {
            let inst = unsafe { &mut *(codec.cast::<HdrMockCodec>()) };
            unsafe {
                *out_size = inst.input_buf.len();
            }
            inst.input_buf.as_mut_ptr()
        }
        unsafe extern "C" fn h_q_in(
            _: *mut imp::AMediaCodec,
            _: usize,
            _: c_long,
            _: usize,
            _: u64,
            _: u32,
        ) -> i32 {
            imp::AMEDIA_OK
        }
        unsafe extern "C" fn h_deq_out(
            _: *mut imp::AMediaCodec,
            _: *mut imp::AMediaCodecBufferInfo,
            _: i64,
        ) -> isize {
            std::thread::sleep(Duration::from_millis(1));
            imp::AMEDIACODEC_INFO_TRY_AGAIN_LATER
        }
        unsafe extern "C" fn h_rel_out(_: *mut imp::AMediaCodec, _: usize, _: bool) -> i32 {
            imp::AMEDIA_OK
        }

        static HDR_SYMS: imp::NdkSymbols = imp::NdkSymbols {
            window_from_surface: h_win_from,
            window_release: h_win_rel,
            codec_create_decoder_by_type: h_create,
            codec_configure: h_configure,
            codec_start: h_ok,
            codec_stop: h_ok,
            codec_delete: h_del,
            codec_dequeue_input_buffer: h_deq_in,
            codec_get_input_buffer: h_get_in,
            codec_queue_input_buffer: h_q_in,
            codec_dequeue_output_buffer: h_deq_out,
            codec_release_output_buffer: h_rel_out,
            codec_release_output_buffer_at_time: None,
            format_new: h_fmt_new,
            format_delete: h_fmt_del,
            format_set_string: h_fmt_str,
            format_set_int32: h_fmt_i32,
            format_set_buffer: Some(h_fmt_buf),
        };

        let capture = Arc::new(HdrMockCapture::default());
        HDR_CAPTURE.with(|c| *c.borrow_mut() = Some(capture.clone()));

        let sdr_cfg = NdkVideoConfig::sanitized(
            60,
            COLOR_RANGE_AUTO,
            COLOR_STANDARD_BT709,
            COLOR_TRANSFER_SDR_VIDEO,
        );
        let pq_cfg = NdkVideoConfig::sanitized(
            60,
            COLOR_RANGE_LIMITED,
            COLOR_STANDARD_BT2020,
            COLOR_TRANSFER_ST2084,
        );

        let telemetry = Arc::new(NdkTelemetry::default());
        let queue = Arc::new((Mutex::new(FeederQueue::new(sdr_cfg)), Condvar::new()));
        let mut worker = imp::FeederWorker {
            syms: &HDR_SYMS,
            window: std::ptr::null_mut(),
            queue,
            telemetry,
            callbacks: imp::NdkCallbacks {
                on_needs_keyframe: Arc::new(|| {}),
                on_first_frame: Arc::new(|_, _| {}),
            },
            active: None,
            last_submitted: None,
            skipped_disposable: BTreeSet::new(),
            awaiting_keyframe: true,
            last_keyframe_req: None,
            faults: FaultTracker::default(),
        };

        // Step A: SDR 10-bit IDR -> MUST NOT set hdr-static-info!
        assert!(worker.feed_one(hdr_frame, b"\x00\x00\x00\x01\x26\x01slice", sdr_cfg, 1));
        assert_eq!(capture.configure_count.load(Ordering::SeqCst), 1);
        assert!(
            !capture.configured_buffers.lock().unwrap()[0].contains_key("hdr-static-info"),
            "SDR stream must NEVER receive hdr-static-info"
        );

        // Step B: PQ HDR10 IDR without SEI -> sets 25-byte default Display P3 1000/0.005 CTA-861.3!
        let pq_idr_1 = VideoFrameHeader {
            gop_id: 2,
            frame_id: 0,
            ..hdr_frame
        };
        assert!(worker.feed_one(pq_idr_1, b"\x00\x00\x00\x01\x26\x01slice", pq_cfg, 2));
        assert_eq!(capture.configure_count.load(Ordering::SeqCst), 2);
        assert_eq!(
            capture.configured_buffers.lock().unwrap()[1]
                .get("hdr-static-info")
                .map(Vec::as_slice),
            Some(
                Hdr10StaticMetadata::DEFAULT_DISPLAY_P3_1000
                    .encode_cta861_3()
                    .as_slice()
            )
        );

        // Step C: PQ HDR10 P-frame (no SEI) -> reuses active codec (configure_count stays 2)!
        let pq_p1 = VideoFrameHeader {
            gop_id: 2,
            frame_id: 1,
            flags: VIDEO_FLAG_TEN_BIT,
            ..hdr_frame
        };
        assert!(worker.feed_one(pq_p1, b"\x00\x00\x00\x01\x02\x01pslice", pq_cfg, 3));
        assert_eq!(capture.configure_count.load(Ordering::SeqCst), 2);

        // Step D: PQ HDR10 IDR with custom SEI 144 (MaxCLL=2200, MaxFALL=500) -> reconfigures!
        let mut custom_sei_idr = vec![0x00, 0x00, 0x00, 0x01, 0x4E, 0x01, 144, 4];
        custom_sei_idr.extend_from_slice(&2_200u16.to_be_bytes());
        custom_sei_idr.extend_from_slice(&500u16.to_be_bytes());
        custom_sei_idr.push(0x80);
        custom_sei_idr.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0x99]);
        let pq_idr_2 = VideoFrameHeader {
            gop_id: 3,
            frame_id: 0,
            ..hdr_frame
        };
        assert!(worker.feed_one(pq_idr_2, &custom_sei_idr, pq_cfg, 4));
        assert_eq!(capture.configure_count.load(Ordering::SeqCst), 3);
        let third_hdr_buf = capture.configured_buffers.lock().unwrap()[2]
            .get("hdr-static-info")
            .cloned()
            .expect("hdr-static-info present");
        assert_eq!(third_hdr_buf.len(), 25);
        assert_eq!(
            u16::from_le_bytes([third_hdr_buf[21], third_hdr_buf[22]]),
            2_200
        );
        assert_eq!(
            u16::from_le_bytes([third_hdr_buf[23], third_hdr_buf[24]]),
            500
        );

        // Step E: Transition back to SDR -> reconfigures with ZERO hdr-static-info!
        let sdr_idr_2 = VideoFrameHeader {
            gop_id: 4,
            frame_id: 0,
            ..hdr_frame
        };
        assert!(worker.feed_one(sdr_idr_2, &custom_sei_idr, sdr_cfg, 5));
        assert_eq!(capture.configure_count.load(Ordering::SeqCst), 4);
        assert!(
            !capture.configured_buffers.lock().unwrap()[3].contains_key("hdr-static-info"),
            "Transitioning PQ -> SDR must strip hdr-static-info even if bitstream still had SEI bytes"
        );

        drop(worker);
        HDR_CAPTURE.with(|c| *c.borrow_mut() = None);
    }
}
