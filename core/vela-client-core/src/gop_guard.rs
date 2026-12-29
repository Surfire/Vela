//! Zero-allocation Annex-B bitstream scanner and strict IPPP `(gop_id, frame_id)` GOP continuity
//! guard shared across macOS, Windows, and Android hardware decoders.

use vela_protocol::{VideoCodec, VideoFrameHeader};

/// Single NAL unit slice located inside an Annex-B bitstream (`0x000001` or `0x00000001`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnexBNalu<'a> {
    /// Length of the preceding start code (`3` or `4`).
    pub start_code_len: usize,
    /// Byte offset of the first NAL header byte inside the source buffer.
    pub header_offset: usize,
    /// Borrowed NAL unit bytes (excluding the start code).
    pub payload: &'a [u8],
    /// Codec-specific NAL unit type (`b0 & 0x1F` for H.264, `(b0 >> 1) & 0x3F` for HEVC).
    pub nal_unit_type: u8,
}

/// Zero-allocation iterator over Annex-B NAL units in an H.264 or HEVC bitstream.
#[derive(Clone, Debug)]
pub struct AnnexBScanner<'a> {
    data: &'a [u8],
    codec: VideoCodec,
    cursor: usize,
}

impl<'a> AnnexBScanner<'a> {
    pub fn new(codec: VideoCodec, data: &'a [u8]) -> Self {
        Self {
            data,
            codec,
            cursor: 0,
        }
    }

    fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
        let len = data.len();
        let mut i = from;
        while i + 2 < len {
            if data[i] == 0 && data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    return Some((i, 3));
                }
                if i + 3 < len && data[i + 2] == 0 && data[i + 3] == 1 {
                    return Some((i, 4));
                }
            }
            i += 1;
        }
        None
    }

    fn parse_nal_type(codec: VideoCodec, first_byte: u8) -> u8 {
        match codec {
            VideoCodec::H264 => first_byte & 0x1F,
            VideoCodec::Hevc => (first_byte >> 1) & 0x3F,
        }
    }
}

impl<'a> Iterator for AnnexBScanner<'a> {
    type Item = AnnexBNalu<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let (sc_pos, sc_len) = Self::find_start_code(self.data, self.cursor)?;
            let nalu_start = sc_pos + sc_len;
            let nalu_end = match Self::find_start_code(self.data, nalu_start) {
                Some((next_pos, _)) => next_pos,
                None => self.data.len(),
            };
            self.cursor = nalu_end;

            if nalu_start < nalu_end {
                let payload = &self.data[nalu_start..nalu_end];
                let nal_unit_type = Self::parse_nal_type(self.codec, payload[0]);
                return Some(AnnexBNalu {
                    start_code_len: sc_len,
                    header_offset: nalu_start,
                    payload,
                    nal_unit_type,
                });
            }
        }
    }
}

/// Summary of NAL unit categories observed in a single Annex-B access unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessUnitSummary {
    pub nalu_count: usize,
    pub has_vps: bool,
    pub has_sps: bool,
    pub has_pps: bool,
    pub has_idr: bool,
    pub has_vcl: bool,
}

impl AccessUnitSummary {
    /// Returns `true` when the access unit contains all parameter sets + an IDR/IRAP picture
    /// required to initialize or cleanly reset a hardware decoder.
    pub fn is_self_contained_keyframe(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::H264 => self.has_sps && self.has_pps && self.has_idr,
            VideoCodec::Hevc => self.has_vps && self.has_sps && self.has_pps && self.has_idr,
        }
    }
}

/// Scans an Annex-B access unit and classifies VPS/SPS/PPS/IDR/VCL presence.
pub fn inspect_access_unit(codec: VideoCodec, data: &[u8]) -> AccessUnitSummary {
    let mut summary = AccessUnitSummary::default();
    for nalu in AnnexBScanner::new(codec, data) {
        summary.nalu_count += 1;
        match codec {
            VideoCodec::H264 => match nalu.nal_unit_type {
                7 => summary.has_sps = true,
                8 => summary.has_pps = true,
                5 => {
                    summary.has_idr = true;
                    summary.has_vcl = true;
                }
                1..=4 => summary.has_vcl = true,
                _ => {}
            },
            VideoCodec::Hevc => match nalu.nal_unit_type {
                32 => summary.has_vps = true,
                33 => summary.has_sps = true,
                34 => summary.has_pps = true,
                16..=21 => {
                    summary.has_idr = true;
                    summary.has_vcl = true;
                }
                0..=15 | 22..=31 => summary.has_vcl = true,
                _ => {}
            },
        }
    }
    summary
}

/// Extracts parameter-set NAL payloads (`SPS/PPS` for H.264, `VPS/SPS/PPS` for HEVC) in order.
pub fn extract_parameter_sets(codec: VideoCodec, data: &[u8]) -> Vec<&[u8]> {
    AnnexBScanner::new(codec, data)
        .filter(|nalu| match codec {
            VideoCodec::H264 => matches!(nalu.nal_unit_type, 7 | 8),
            VideoCodec::Hevc => matches!(nalu.nal_unit_type, 32..=34),
        })
        .map(|nalu| nalu.payload)
        .collect()
}

/// Decision made by [`GopContinuityGuard`] before feeding a video frame to a hardware decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuityDecision {
    Decode,
    IgnoreStale,
    NeedsKeyframe,
}

/// Strict `(gop_id, frame_id)` IPPP continuity guard preventing orphaned P-frames or broken
/// reference chains from corrupting hardware decoders across macOS, Windows, and Android.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GopContinuityGuard {
    active_gop: u32,
    last_frame_id: u32,
    synced: bool,
}

impl GopContinuityGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_synced(&self) -> bool {
        self.synced
    }

    pub fn active_gop(&self) -> u32 {
        self.active_gop
    }

    pub fn last_frame_id(&self) -> u32 {
        self.last_frame_id
    }

    pub fn reset(&mut self) {
        self.active_gop = 0;
        self.last_frame_id = 0;
        self.synced = false;
    }

    pub fn evaluate(&mut self, header: &VideoFrameHeader) -> ContinuityDecision {
        self.evaluate_raw(header.gop_id, header.frame_id, header.is_keyframe())
    }

    pub fn evaluate_raw(
        &mut self,
        gop_id: u32,
        frame_id: u32,
        is_keyframe: bool,
    ) -> ContinuityDecision {
        if !self.synced {
            if is_keyframe {
                self.active_gop = gop_id;
                self.last_frame_id = frame_id;
                self.synced = true;
                return ContinuityDecision::Decode;
            }
            return ContinuityDecision::NeedsKeyframe;
        }

        if gop_id < self.active_gop {
            return ContinuityDecision::IgnoreStale;
        }

        if gop_id > self.active_gop {
            if is_keyframe {
                self.active_gop = gop_id;
                self.last_frame_id = frame_id;
                return ContinuityDecision::Decode;
            }
            self.synced = false;
            return ContinuityDecision::NeedsKeyframe;
        }

        // Same GOP
        if is_keyframe {
            if frame_id < self.last_frame_id {
                return ContinuityDecision::IgnoreStale;
            }
            self.last_frame_id = frame_id;
            return ContinuityDecision::Decode;
        }

        if frame_id <= self.last_frame_id {
            return ContinuityDecision::IgnoreStale;
        }
        if frame_id != self.last_frame_id.wrapping_add(1) {
            self.synced = false;
            return ContinuityDecision::NeedsKeyframe;
        }

        self.last_frame_id = frame_id;
        ContinuityDecision::Decode
    }

    /// Evaluates continuity AND verifies that keyframes carry a valid Annex-B IDR/IRAP NAL unit
    /// before locking onto a new GOP. Late/obsolete GOP or frame packets are short-circuited to
    /// [`ContinuityDecision::IgnoreStale`] before payload inspection so stale truncated keyframes
    /// can never poison an active healthy GOP.
    pub fn evaluate_with_payload(
        &mut self,
        header: &VideoFrameHeader,
        annex_b_payload: &[u8],
    ) -> ContinuityDecision {
        if self.synced {
            if header.gop_id < self.active_gop {
                return ContinuityDecision::IgnoreStale;
            }
            if header.gop_id == self.active_gop
                && ((header.is_keyframe() && header.frame_id < self.last_frame_id)
                    || (!header.is_keyframe() && header.frame_id <= self.last_frame_id))
            {
                return ContinuityDecision::IgnoreStale;
            }
        }
        if header.is_keyframe() {
            let summary = inspect_access_unit(header.codec, annex_b_payload);
            if !summary.has_idr {
                self.synced = false;
                return ContinuityDecision::NeedsKeyframe;
            }
        }
        self.evaluate(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::VIDEO_FLAG_KEYFRAME;

    fn make_header(
        gop_id: u32,
        frame_id: u32,
        codec: VideoCodec,
        keyframe: bool,
    ) -> VideoFrameHeader {
        VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_666,
            width: 1920,
            height: 1080,
            codec,
            flags: if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
        }
    }

    #[test]
    fn annex_b_scanner_parses_h264_and_hevc_nalus_without_allocations() {
        // H.264: 4-byte SPS (type 7), 3-byte PPS (type 8), 4-byte IDR (type 5)
        let h264_au: &[u8] = &[
            0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28, // SPS
            0x00, 0x00, 0x01, 0x68, 0xEE, 0x3C, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
        ];
        let nalus: Vec<_> = AnnexBScanner::new(VideoCodec::H264, h264_au).collect();
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0].start_code_len, 4);
        assert_eq!(nalus[0].nal_unit_type, 7);
        assert_eq!(nalus[1].start_code_len, 3);
        assert_eq!(nalus[1].nal_unit_type, 8);
        assert_eq!(nalus[2].nal_unit_type, 5);

        let h264_sum = inspect_access_unit(VideoCodec::H264, h264_au);
        assert!(h264_sum.is_self_contained_keyframe(VideoCodec::H264));
        assert_eq!(extract_parameter_sets(VideoCodec::H264, h264_au).len(), 2);

        // HEVC: VPS (32 << 1 = 0x40), SPS (33 << 1 = 0x42), PPS (34 << 1 = 0x44), IDR_W_RADL (19 << 1 = 0x26)
        let hevc_au: &[u8] = &[
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0xAA, // VPS
            0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0xBB, // SPS
            0x00, 0x00, 0x01, 0x44, 0x01, 0xCC, // PPS
            0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xDD, // IDR
        ];
        let hevc_sum = inspect_access_unit(VideoCodec::Hevc, hevc_au);
        assert!(hevc_sum.is_self_contained_keyframe(VideoCodec::Hevc));
        assert_eq!(extract_parameter_sets(VideoCodec::Hevc, hevc_au).len(), 3);

        // P-frame only
        let hevc_p: &[u8] = &[0x00, 0x00, 0x01, 0x02, 0x01, 0x99]; // TRAIL_R (type 1)
        let p_sum = inspect_access_unit(VideoCodec::Hevc, hevc_p);
        assert!(!p_sum.has_idr);
        assert!(p_sum.has_vcl);
    }

    #[test]
    fn gop_continuity_guard_enforces_strict_ippp_chain() {
        let mut guard = GopContinuityGuard::new();

        // Unsynced P-frame triggers keyframe request
        assert_eq!(
            guard.evaluate(&make_header(1, 1, VideoCodec::Hevc, false)),
            ContinuityDecision::NeedsKeyframe
        );

        // Keyframe locks GOP 1
        assert_eq!(
            guard.evaluate(&make_header(1, 0, VideoCodec::Hevc, true)),
            ContinuityDecision::Decode
        );
        assert!(guard.is_synced());

        // Contiguous P-frames decode
        assert_eq!(
            guard.evaluate(&make_header(1, 1, VideoCodec::Hevc, false)),
            ContinuityDecision::Decode
        );
        // Duplicate or older frame ignored
        assert_eq!(
            guard.evaluate(&make_header(1, 1, VideoCodec::Hevc, false)),
            ContinuityDecision::IgnoreStale
        );
        assert_eq!(
            guard.evaluate(&make_header(0, 99, VideoCodec::Hevc, true)),
            ContinuityDecision::IgnoreStale
        );

        // Gap in frame_id desyncs and demands keyframe
        assert_eq!(
            guard.evaluate(&make_header(1, 3, VideoCodec::Hevc, false)),
            ContinuityDecision::NeedsKeyframe
        );
        assert!(!guard.is_synced());

        // Keyframe header with missing IDR Annex-B payload fails closed
        let fake_kf_payload = &[0x00, 0x00, 0x01, 0x02, 0x01, 0x99];
        assert_eq!(
            guard
                .evaluate_with_payload(&make_header(2, 0, VideoCodec::Hevc, true), fake_kf_payload),
            ContinuityDecision::NeedsKeyframe
        );
        assert!(!guard.is_synced());

        // Real IDR payload recovers cleanly
        let real_idr = &[0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xDD];
        assert_eq!(
            guard.evaluate_with_payload(&make_header(2, 0, VideoCodec::Hevc, true), real_idr),
            ContinuityDecision::Decode
        );
        assert_eq!(guard.active_gop(), 2);
        assert_eq!(guard.last_frame_id(), 0);

        // Advance active GOP 2 to frame 1
        assert_eq!(
            guard.evaluate_with_payload(
                &make_header(2, 1, VideoCodec::Hevc, false),
                fake_kf_payload
            ),
            ContinuityDecision::Decode
        );
        assert!(guard.is_synced());

        // Stale truncated keyframe from obsolete GOP 1 MUST be ignored without poisoning GOP 2
        assert_eq!(
            guard.evaluate_with_payload(&make_header(1, 0, VideoCodec::Hevc, true), &[]),
            ContinuityDecision::IgnoreStale
        );
        assert!(guard.is_synced());
        assert_eq!(guard.active_gop(), 2);

        // Stale truncated keyframe from earlier frame in current GOP 2 MUST also be ignored
        assert_eq!(
            guard.evaluate_with_payload(&make_header(2, 0, VideoCodec::Hevc, true), &[]),
            ContinuityDecision::IgnoreStale
        );
        assert!(guard.is_synced());

        // Healthy next P-frame (gop=2, frame=2) still decodes seamlessly
        assert_eq!(
            guard.evaluate_with_payload(
                &make_header(2, 2, VideoCodec::Hevc, false),
                fake_kf_payload
            ),
            ContinuityDecision::Decode
        );
    }
}
