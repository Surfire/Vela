//! Frame envelope framing, multi-block interleaved sharding, and `<= 1080 B` wire encoding.
//!
//! Wraps `[VideoFrameHeader (22 B) || encoded_video_payload]` inside FEC-protected blocks so
//! frame metadata survives even if shard 0 is lost and reconstructed via `GF(2^8)` Cauchy RS.

use bytes::{Bytes, BytesMut};
use vela_protocol::{
    ProtocolError, RTC_MAX_BLOCK_DATA_SHARDS, RTC_MAX_DATAGRAM_BYTES, RTC_MAX_FRAME_BYTES,
    RTC_MAX_SHARD_PAYLOAD_BYTES, RTC_SHARD_FLAG_DISPOSABLE, RTC_SHARD_FLAG_KEYFRAME,
    RTC_SHARD_FLAG_RETRANSMIT, VideoFrameHeader, VideoShardHeader,
};

use super::fec::{compute_parity_shards, encode_block};

/// Deterministic byte layout for a single FEC sub-block inside a sharded video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockGeometry {
    pub block_idx: u8,
    pub block_count: u8,
    pub byte_offset: usize,
    pub byte_len: usize,
    pub data_shards_k: u8,
    pub shard_size: usize,
}

/// Pre-sharded video data or parity shard ready for pacing and wire timestamping at transmit time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedShard {
    pub header: VideoShardHeader,
    pub payload: Bytes,
}

impl PreparedShard {
    /// Stamps live wire `transport_seq`, `send_ts_us`, and retransmit flag right before socket send,
    /// encoding into a caller-provided reusable `BytesMut` slab and yielding `buf.split().freeze()`.
    /// Enforces the strict `<= 1080 B` datagram wire ceiling.
    pub fn encode_for_tx_into(
        &self,
        transport_seq: u32,
        send_ts_us: u32,
        is_retransmit: bool,
        buf: &mut BytesMut,
    ) -> Result<Bytes, ProtocolError> {
        let mut hdr = self.header;
        hdr.transport_seq = transport_seq;
        hdr.send_ts_us = send_ts_us;
        if is_retransmit {
            hdr.flags |= RTC_SHARD_FLAG_RETRANSMIT;
        } else {
            hdr.flags &= !RTC_SHARD_FLAG_RETRANSMIT;
        }
        let total = VideoShardHeader::WIRE_LEN + self.payload.len();
        if total > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }
        buf.clear();
        hdr.encode_datagram(&self.payload, buf)?;
        debug_assert!(buf.len() <= RTC_MAX_DATAGRAM_BYTES);
        Ok(buf.split().freeze())
    }

    /// Stamps live wire `transport_seq`, `send_ts_us`, and retransmit flag right before socket send,
    /// enforcing the strict `<= 1080 B` datagram wire ceiling.
    pub fn encode_for_tx(
        &self,
        transport_seq: u32,
        send_ts_us: u32,
        is_retransmit: bool,
    ) -> Result<Bytes, ProtocolError> {
        let total = VideoShardHeader::WIRE_LEN + self.payload.len();
        if total > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }
        let mut buf = BytesMut::with_capacity(total);
        self.encode_for_tx_into(transport_seq, send_ts_us, is_retransmit, &mut buf)
    }
}

pub fn serialize_frame_envelope(
    header: &VideoFrameHeader,
    payload: &[u8],
) -> Result<Bytes, ProtocolError> {
    let total = VideoFrameHeader::WIRE_LEN
        .checked_add(payload.len())
        .ok_or(ProtocolError::MessageTooLarge(usize::MAX))?;
    if total > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(total));
    }
    let mut out = BytesMut::with_capacity(total);
    header.encode_body(&mut out);
    out.extend_from_slice(payload);
    Ok(out.freeze())
}

/// Zero-copy deserialization of `[VideoFrameHeader (22 B) || payload]` from an owned `Bytes`
/// buffer, returning `envelope.split_off(VideoFrameHeader::WIRE_LEN)` without copying the payload.
pub fn deserialize_frame_envelope_bytes(
    mut envelope: Bytes,
) -> Result<(VideoFrameHeader, Bytes), ProtocolError> {
    if envelope.len() > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(envelope.len()));
    }
    let header = VideoFrameHeader::decode_body(&envelope)?;
    let payload = envelope.split_off(VideoFrameHeader::WIRE_LEN);
    Ok((header, payload))
}

pub fn deserialize_frame_envelope(
    envelope: &[u8],
) -> Result<(VideoFrameHeader, Bytes), ProtocolError> {
    if envelope.len() > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(envelope.len()));
    }
    let header = VideoFrameHeader::decode_body(envelope)?;
    let payload = Bytes::copy_from_slice(&envelope[VideoFrameHeader::WIRE_LEN..]);
    Ok((header, payload))
}

pub fn compute_block_count(frame_len: usize) -> Result<u8, ProtocolError> {
    if !(VideoFrameHeader::WIRE_LEN..=RTC_MAX_FRAME_BYTES).contains(&frame_len) {
        return Err(ProtocolError::InvalidDatagram(
            "video frame envelope length out of bounds",
        ));
    }
    let total_shards = frame_len.div_ceil(RTC_MAX_SHARD_PAYLOAD_BYTES).max(1);
    let blocks = total_shards.div_ceil(usize::from(RTC_MAX_BLOCK_DATA_SHARDS));
    u8::try_from(blocks)
        .map_err(|_| ProtocolError::InvalidDatagram("video frame exceeds max FEC block count"))
}

pub fn compute_block_geometry(
    frame_len: usize,
    block_count: u8,
    block_idx: u8,
) -> Result<BlockGeometry, ProtocolError> {
    if block_count == 0 || block_idx >= block_count {
        return Err(ProtocolError::InvalidDatagram(
            "invalid FEC block index or count",
        ));
    }
    if !(VideoFrameHeader::WIRE_LEN..=RTC_MAX_FRAME_BYTES).contains(&frame_len) {
        return Err(ProtocolError::InvalidDatagram(
            "video frame envelope length out of bounds",
        ));
    }
    let bc = usize::from(block_count);
    if bc > frame_len {
        return Err(ProtocolError::InvalidDatagram(
            "FEC block count exceeds frame envelope length",
        ));
    }
    let bi = usize::from(block_idx);
    let base = frame_len / bc;
    let rem = frame_len % bc;
    let byte_offset = bi * base + bi.min(rem);
    let byte_len = base + usize::from(bi < rem);
    let k_usize = byte_len.div_ceil(RTC_MAX_SHARD_PAYLOAD_BYTES).max(1);
    if k_usize > usize::from(RTC_MAX_BLOCK_DATA_SHARDS) {
        return Err(ProtocolError::InvalidDatagram(
            "block exceeds max data shards",
        ));
    }
    let shard_size = byte_len.div_ceil(k_usize).max(1);
    if shard_size > RTC_MAX_SHARD_PAYLOAD_BYTES {
        return Err(ProtocolError::InvalidDatagram(
            "block shard size exceeds max datagram payload",
        ));
    }
    Ok(BlockGeometry {
        block_idx,
        block_count,
        byte_offset,
        byte_len,
        data_shards_k: k_usize as u8,
        shard_size,
    })
}

/// Shards `[VideoFrameHeader || payload]` into interleaved FEC-protected `PreparedShard`s
/// with every datagram guaranteed `<= 1080 B`.
pub fn shard_frame_with_fec(
    header: &VideoFrameHeader,
    payload: &[u8],
    loss_rate: f64,
) -> Result<Vec<PreparedShard>, ProtocolError> {
    let envelope = serialize_frame_envelope(header, payload)?;
    let frame_len = envelope.len();
    let block_count = compute_block_count(frame_len)?;
    let mut base_flags = 0u8;
    if header.is_keyframe() {
        base_flags |= RTC_SHARD_FLAG_KEYFRAME;
    }
    if header.is_disposable() {
        base_flags |= RTC_SHARD_FLAG_DISPOSABLE;
    }

    let mut per_block: Vec<Vec<PreparedShard>> = Vec::with_capacity(usize::from(block_count));
    for block_idx in 0..block_count {
        let geom = compute_block_geometry(frame_len, block_count, block_idx)?;
        let k = usize::from(geom.data_shards_k);
        let r = compute_parity_shards(
            geom.data_shards_k,
            loss_rate,
            header.is_keyframe(),
            header.is_disposable(),
        );
        if VideoShardHeader::WIRE_LEN + geom.shard_size > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }

        let mut block_shards = Vec::with_capacity(k + usize::from(r));
        for s in 0..k {
            let rel_start = s * geom.shard_size;
            let rel_end = (rel_start + geom.shard_size).min(geom.byte_len);
            let shard_payload =
                if rel_start < geom.byte_len && (rel_end - rel_start) == geom.shard_size {
                    let abs_start = geom.byte_offset + rel_start;
                    envelope.slice(abs_start..abs_start + geom.shard_size)
                } else {
                    let mut padded = BytesMut::with_capacity(geom.shard_size);
                    if rel_start < geom.byte_len {
                        let abs_start = geom.byte_offset + rel_start;
                        let abs_end = geom.byte_offset + rel_end;
                        padded.extend_from_slice(&envelope[abs_start..abs_end]);
                    }
                    padded.resize(geom.shard_size, 0);
                    padded.freeze()
                };
            let shard_hdr = VideoShardHeader {
                flags: base_flags,
                transport_seq: 0,
                gop_id: header.gop_id,
                frame_id: header.frame_id,
                send_ts_us: 0,
                frame_len: frame_len as u32,
                block_idx,
                block_count,
                data_shards_k: geom.data_shards_k,
                parity_shards_r: r,
                shard_idx: s as u8,
                payload_len: shard_payload.len() as u16,
            };
            shard_hdr.validate()?;
            block_shards.push(PreparedShard {
                header: shard_hdr,
                payload: shard_payload,
            });
        }

        if r > 0 {
            let data_refs: Vec<&[u8]> = block_shards.iter().map(|s| s.payload.as_ref()).collect();
            let parity_vecs = encode_block(&data_refs, r)
                .map_err(|_| ProtocolError::InvalidDatagram("FEC block encode failed"))?;
            for (p_idx, data) in parity_vecs.into_iter().enumerate() {
                if VideoShardHeader::WIRE_LEN + data.len() > RTC_MAX_DATAGRAM_BYTES {
                    return Err(ProtocolError::InvalidDatagram(
                        "video shard datagram exceeds 1080B wire cap",
                    ));
                }
                let shard_hdr = VideoShardHeader {
                    flags: base_flags,
                    transport_seq: 0,
                    gop_id: header.gop_id,
                    frame_id: header.frame_id,
                    send_ts_us: 0,
                    frame_len: frame_len as u32,
                    block_idx,
                    block_count,
                    data_shards_k: geom.data_shards_k,
                    parity_shards_r: r,
                    shard_idx: (k + p_idx) as u8,
                    payload_len: data.len() as u16,
                };
                shard_hdr.validate()?;
                block_shards.push(PreparedShard {
                    header: shard_hdr,
                    payload: Bytes::from(data),
                });
            }
        }
        per_block.push(block_shards);
    }

    // Single-block fast path: zero extra Vec allocation or interleaving overhead.
    if per_block.len() == 1 {
        return Ok(per_block.pop().expect("len == 1"));
    }

    // Interleave across blocks without cloning so consecutive packet loss spreads evenly
    // across independent FEC sub-blocks.
    let max_len = per_block.iter().map(Vec::len).max().unwrap_or(0);
    let total_shards: usize = per_block.iter().map(Vec::len).sum();
    let mut iters: Vec<std::vec::IntoIter<PreparedShard>> =
        per_block.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::with_capacity(total_shards);
    for _ in 0..max_len {
        for iter in &mut iters {
            if let Some(shard) = iter.next() {
                out.push(shard);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtc::fec::decode_block;
    use vela_protocol::{
        VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT,
        VideoCodec,
    };

    fn sample_frame_header(frame_id: u32, flags: u8) -> VideoFrameHeader {
        VideoFrameHeader {
            gop_id: 7,
            frame_id,
            pts_us: 1_234_567_890,
            width: 2960,
            height: 1848,
            codec: VideoCodec::Hevc,
            flags,
        }
    }

    fn deterministic_payload(len: usize, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            out.push((s >> 16) as u8);
        }
        out
    }

    /// Reassembles a frame from wire-encoded datagrams (after optional drops), running `fec::decode_block`
    /// on every block and verifying exact byte-for-byte recovery of `VideoFrameHeader` and payload.
    fn wire_roundtrip_with_drops(
        header: &VideoFrameHeader,
        payload: &[u8],
        loss_rate: f64,
        drop_predicate: impl Fn(usize, &VideoShardHeader) -> bool,
    ) -> (Vec<PreparedShard>, bool) {
        let shards = shard_frame_with_fec(header, payload, loss_rate).expect("shard succeeds");
        assert!(!shards.is_empty());

        struct BlockCollector {
            geom: BlockGeometry,
            parity_r: u8,
            slots: Vec<Option<Bytes>>,
        }

        let frame_len = VideoFrameHeader::WIRE_LEN + payload.len();
        let block_count = shards[0].header.block_count;
        let mut blocks: Vec<BlockCollector> = (0..block_count)
            .map(|bi| BlockCollector {
                geom: compute_block_geometry(frame_len, block_count, bi).unwrap(),
                parity_r: 0,
                slots: Vec::new(),
            })
            .collect();

        for (tx_idx, shard) in shards.iter().enumerate() {
            let wire = shard
                .encode_for_tx(1000 + tx_idx as u32, 50_000 + tx_idx as u32 * 100, false)
                .expect("encode_for_tx succeeds");
            assert!(
                wire.len() <= RTC_MAX_DATAGRAM_BYTES,
                "wire datagram {} bytes exceeds 1080B ceiling",
                wire.len()
            );
            let (decoded_hdr, decoded_payload) =
                VideoShardHeader::decode_datagram(&wire).expect("decode_datagram succeeds");
            assert_eq!(decoded_hdr.transport_seq, 1000 + tx_idx as u32);
            assert_eq!(decoded_hdr.send_ts_us, 50_000 + tx_idx as u32 * 100);
            assert!(!decoded_hdr.is_retransmit());
            assert_eq!(decoded_hdr.frame_len as usize, frame_len);

            if drop_predicate(tx_idx, &decoded_hdr) {
                continue;
            }

            let entry = &mut blocks[usize::from(decoded_hdr.block_idx)];
            if entry.slots.is_empty() {
                entry.parity_r = decoded_hdr.parity_shards_r;
                entry.slots = vec![
                    None;
                    usize::from(decoded_hdr.data_shards_k)
                        + usize::from(decoded_hdr.parity_shards_r)
                ];
            }
            let offset = wire.len() - decoded_payload.len();
            entry.slots[usize::from(decoded_hdr.shard_idx)] = Some(wire.slice(offset..));
        }

        let mut envelope = BytesMut::with_capacity(frame_len);
        let mut any_fec = false;
        for BlockCollector {
            geom,
            parity_r: r,
            mut slots,
        } in blocks
        {
            let k = usize::from(geom.data_shards_k);
            let used_fec = decode_block(&mut slots, k, usize::from(r), geom.shard_size)
                .expect("FEC decode succeeds");
            any_fec |= used_fec;
            let mut copied = 0usize;
            for data_slot in slots.iter().take(k) {
                let data = data_slot.as_ref().expect("data shard present after decode");
                let remaining = geom.byte_len.saturating_sub(copied);
                if remaining == 0 {
                    break;
                }
                let take = remaining.min(data.len());
                envelope.extend_from_slice(&data[..take]);
                copied += take;
            }
        }

        let (rec_hdr, rec_payload) =
            deserialize_frame_envelope_bytes(envelope.freeze()).expect("envelope deserializes");
        assert_eq!(rec_hdr, *header);
        assert_eq!(rec_payload.as_ref(), payload);
        (shards, any_fec)
    }

    #[test]
    fn tiny_1_byte_and_empty_payload_frames() {
        let hdr = sample_frame_header(1, VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT);
        // 1-byte payload at 0% loss -> single data shard, 0 parity shards.
        let (shards_0, used_fec_0) = wire_roundtrip_with_drops(&hdr, &[0xAB], 0.0, |_, _| false);
        assert_eq!(shards_0.len(), 1);
        assert_eq!(shards_0[0].header.block_count, 1);
        assert_eq!(shards_0[0].header.data_shards_k, 1);
        assert_eq!(shards_0[0].header.parity_shards_r, 0);
        assert_eq!(shards_0[0].payload.len(), VideoFrameHeader::WIRE_LEN + 1);
        assert!(!used_fec_0);

        // 1-byte payload at 3% loss: drop shard 0 (contains VideoFrameHeader + the 1 byte!) -> recovered via parity!
        let (shards_3, used_fec_3) =
            wire_roundtrip_with_drops(&hdr, &[0xAB], 0.03, |_, h| h.shard_idx == 0);
        assert!(shards_3[0].header.parity_shards_r >= 2);
        assert!(used_fec_3);

        // 0-byte payload (22 B envelope) is also valid.
        let (shards_empty, _) = wire_roundtrip_with_drops(&hdr, &[], 0.01, |_, h| h.shard_idx == 0);
        assert_eq!(
            shards_empty[0].header.frame_len as usize,
            VideoFrameHeader::WIRE_LEN
        );
    }

    #[test]
    fn typical_p_frames_2kb_to_15kb_and_disposable_zero_tax() {
        for &size in &[2_048usize, 6_300, 15_360] {
            let hdr = sample_frame_header(size as u32, 0);
            let payload = deterministic_payload(size, size as u64);

            // Clean path (0% loss): zero parity shards.
            let (clean, used) = wire_roundtrip_with_drops(&hdr, &payload, 0.0, |_, _| false);
            assert_eq!(clean[0].header.block_count, 1);
            assert_eq!(clean[0].header.parity_shards_r, 0);
            assert!(!used);

            // 1% loss: drop shard 0 (metadata) + last data shard -> recovered via Cauchy RS!
            let k = clean[0].header.data_shards_k;
            let (lossy, used_fec) = wire_roundtrip_with_drops(&hdr, &payload, 0.01, |_, h| {
                h.shard_idx == 0 || h.shard_idx == k - 1
            });
            assert!(lossy[0].header.parity_shards_r >= 2);
            assert!(used_fec);

            // Disposable P-frame at 5% loss: strictly zero FEC tax!
            let disp_hdr = sample_frame_header(size as u32 + 1, VIDEO_FLAG_DISPOSABLE);
            let (disp, _) = wire_roundtrip_with_drops(&disp_hdr, &payload, 0.05, |_, _| false);
            assert_eq!(disp[0].header.parity_shards_r, 0);
            assert!(disp[0].header.is_disposable());
        }
    }

    #[test]
    fn huge_300kb_and_1mib_idr_multiblock_interleaving_and_burst_recovery() {
        for &size in &[300 * 1024usize, 1024 * 1024] {
            let hdr = sample_frame_header(
                size as u32,
                VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT | VIDEO_FLAG_CHROMA_444,
            );
            let payload = deterministic_payload(size, size as u64 ^ 0xCAFE_BABE);

            // Drop shard 0 + shard 1 + shard 2 in EVERY block (including block 0 shard 0 carrying VideoFrameHeader).
            let (shards, used_fec) =
                wire_roundtrip_with_drops(&hdr, &payload, 0.03, |_, h| h.shard_idx < 3);
            assert!(used_fec);
            let block_count = shards[0].header.block_count;
            assert!(block_count > 1, "expected multi-block frame for {size} B");

            // Verify interleaved wire transmission order across blocks.
            let bc = usize::from(block_count);
            for round in 0..3 {
                for b in 0..bc {
                    let s = &shards[round * bc + b];
                    assert_eq!(s.header.block_idx as usize, b);
                    assert_eq!(s.header.shard_idx as usize, round);
                }
            }

            // Simulate a consecutive burst drop of `2 * block_count` wire packets right at the start
            // (which wipes shard 0 AND shard 1 across every block!). Interleaving spreads the burst
            // to only 2 losses per sub-block, well within 3% IDR parity budget.
            let (_, burst_fec) =
                wire_roundtrip_with_drops(&hdr, &payload, 0.03, |tx_idx, _| tx_idx < 2 * bc);
            assert!(burst_fec);
        }
    }

    #[test]
    fn encode_for_tx_retransmit_flag_and_oversized_guard() {
        let hdr = sample_frame_header(99, VIDEO_FLAG_KEYFRAME);
        let shards = shard_frame_with_fec(&hdr, &[0x55; 128], 0.0).unwrap();
        let shard = &shards[0];

        let wire_orig = shard.encode_for_tx(10, 100, false).unwrap();
        let (h_orig, _) = VideoShardHeader::decode_datagram(&wire_orig).unwrap();
        assert!(!h_orig.is_retransmit());
        assert!(h_orig.is_keyframe());

        let wire_rtx = shard.encode_for_tx(11, 200, true).unwrap();
        let (h_rtx, _) = VideoShardHeader::decode_datagram(&wire_rtx).unwrap();
        assert!(h_rtx.is_retransmit());
        assert!(h_rtx.is_keyframe());
        assert_eq!(h_rtx.transport_seq, 11);
        assert_eq!(h_rtx.send_ts_us, 200);

        // Manually construct an oversized PreparedShard (> 1080 B total) -> must fail closed.
        let mut bad = shard.clone();
        bad.payload = Bytes::from(vec![0u8; RTC_MAX_SHARD_PAYLOAD_BYTES + 1]);
        bad.header.payload_len = bad.payload.len() as u16;
        assert!(bad.encode_for_tx(12, 300, false).is_err());
    }

    #[test]
    fn fail_closed_bounds_checks() {
        let hdr = sample_frame_header(5, 0);

        // Envelope > RTC_MAX_FRAME_BYTES fails closed on serialize & deserialize.
        let too_big_payload = vec![0u8; RTC_MAX_FRAME_BYTES - VideoFrameHeader::WIRE_LEN + 1];
        assert!(matches!(
            serialize_frame_envelope(&hdr, &too_big_payload),
            Err(ProtocolError::MessageTooLarge(_))
        ));
        let too_big_env = vec![0u8; RTC_MAX_FRAME_BYTES + 1];
        assert!(matches!(
            deserialize_frame_envelope(&too_big_env),
            Err(ProtocolError::MessageTooLarge(_))
        ));
        // Truncated envelope (< 22 B) fails closed.
        assert!(matches!(
            deserialize_frame_envelope(&[0u8; VideoFrameHeader::WIRE_LEN - 1]),
            Err(ProtocolError::TruncatedHeader { .. })
        ));

        // compute_block_count bounds
        assert!(compute_block_count(0).is_err());
        assert!(compute_block_count(VideoFrameHeader::WIRE_LEN - 1).is_err());
        assert!(compute_block_count(RTC_MAX_FRAME_BYTES + 1).is_err());
        // Max bytes representable in u8 block_count is 255 * 48 * 1050 = 12_852_000.
        let max_supported = usize::from(u8::MAX)
            * usize::from(RTC_MAX_BLOCK_DATA_SHARDS)
            * RTC_MAX_SHARD_PAYLOAD_BYTES;
        assert_eq!(compute_block_count(max_supported).unwrap(), u8::MAX);
        assert!(compute_block_count(max_supported + 1).is_err());

        // compute_block_geometry bounds
        assert!(compute_block_geometry(100, 0, 0).is_err());
        assert!(compute_block_geometry(100, 2, 2).is_err());
        assert!(compute_block_geometry(21, 1, 0).is_err());
        assert!(compute_block_geometry(30, 31, 0).is_err()); // block_count > frame_len
        // Single block cannot hold more than 48 * 1050 = 50_400 B.
        let single_block_max = usize::from(RTC_MAX_BLOCK_DATA_SHARDS) * RTC_MAX_SHARD_PAYLOAD_BYTES;
        assert!(compute_block_geometry(single_block_max, 1, 0).is_ok());
        assert!(compute_block_geometry(single_block_max + 1, 1, 0).is_err());
    }

    #[test]
    fn aligned_and_unaligned_fec_parity_byte_identical_and_recoverable() {
        // Test both aligned (`byte_len % shard_size == 0`) and unaligned (`byte_len % shard_size != 0`)
        // frame envelope lengths across single-block and multi-block frames.
        // Header is 22 B, so payload 8*1000 - 22 = 7978 gives frame_len = 8000 (k=8, shard_size=1000, aligned),
        // and payload 7979 gives frame_len = 8001 (k=8, shard_size=1001, unaligned trailing shard).
        let cases: &[(&str, usize, bool)] = &[
            (
                "single_block_aligned",
                8 * 1000 - VideoFrameHeader::WIRE_LEN,
                true,
            ),
            (
                "single_block_unaligned",
                8 * 1000 - VideoFrameHeader::WIRE_LEN + 1,
                false,
            ),
            (
                "single_block_unaligned_tiny_tail",
                1051 - VideoFrameHeader::WIRE_LEN,
                false,
            ),
            ("multi_block_64kb", 64 * 1024, false),
            ("multi_block_250kb", 250 * 1024, false),
        ];

        for &(label, payload_len, expect_aligned) in cases {
            let hdr = sample_frame_header(payload_len as u32, VIDEO_FLAG_KEYFRAME);
            let payload = deterministic_payload(payload_len, payload_len as u64 ^ 0x5151);
            let envelope = serialize_frame_envelope(&hdr, &payload).unwrap();
            let frame_len = envelope.len();
            let block_count = compute_block_count(frame_len).unwrap();

            if expect_aligned {
                let geom = compute_block_geometry(frame_len, block_count, 0).unwrap();
                assert_eq!(
                    geom.byte_len % geom.shard_size,
                    0,
                    "{label} expected aligned geometry"
                );
            } else if block_count == 1 {
                let geom = compute_block_geometry(frame_len, block_count, 0).unwrap();
                assert_ne!(
                    geom.byte_len % geom.shard_size,
                    0,
                    "{label} expected unaligned geometry"
                );
            }

            let shards = shard_frame_with_fec(&hdr, &payload, 0.05).unwrap();

            // Verify every block's parity shards match reference zero-padded `encode_block` byte-for-byte.
            for block_idx in 0..block_count {
                let geom = compute_block_geometry(frame_len, block_count, block_idx).unwrap();
                let k = usize::from(geom.data_shards_k);
                let r = compute_parity_shards(
                    geom.data_shards_k,
                    0.05,
                    hdr.is_keyframe(),
                    hdr.is_disposable(),
                );
                assert!(r >= 2, "{label} expected parity shards at 5% loss");

                let block_slice = &envelope[geom.byte_offset..geom.byte_offset + geom.byte_len];
                let mut ref_data = Vec::with_capacity(k);
                for s in 0..k {
                    let start = s * geom.shard_size;
                    let end = (start + geom.shard_size).min(block_slice.len());
                    let mut v = vec![0u8; geom.shard_size];
                    if start < block_slice.len() {
                        v[..end - start].copy_from_slice(&block_slice[start..end]);
                    }
                    ref_data.push(v);
                }
                let ref_refs: Vec<&[u8]> = ref_data.iter().map(Vec::as_slice).collect();
                let ref_parities = encode_block(&ref_refs, r).unwrap();

                let mut actual_data: Vec<&PreparedShard> = shards
                    .iter()
                    .filter(|s| s.header.block_idx == block_idx && !s.header.is_parity())
                    .collect();
                actual_data.sort_by_key(|s| s.header.shard_idx);
                assert_eq!(actual_data.len(), k);
                for (idx, shard) in actual_data.iter().enumerate() {
                    assert_eq!(
                        shard.payload.as_ref(),
                        ref_data[idx].as_slice(),
                        "{label} block {block_idx} data shard {idx} mismatch"
                    );
                }

                let mut actual_parity: Vec<&PreparedShard> = shards
                    .iter()
                    .filter(|s| s.header.block_idx == block_idx && s.header.is_parity())
                    .collect();
                actual_parity.sort_by_key(|s| s.header.shard_idx);
                assert_eq!(actual_parity.len(), usize::from(r));
                for (p_idx, shard) in actual_parity.iter().enumerate() {
                    assert_eq!(
                        shard.payload.as_ref(),
                        ref_parities[p_idx].as_slice(),
                        "{label} block {block_idx} parity shard {p_idx} mismatch"
                    );
                }
            }

            // Round-trip drop of first + last data shard in every block must recover identically.
            let (_, used_fec) = wire_roundtrip_with_drops(&hdr, &payload, 0.05, |_, h| {
                h.shard_idx == 0 || h.shard_idx == h.data_shards_k - 1
            });
            assert!(used_fec, "{label} should recover via FEC");
        }
    }

    #[test]
    fn deserialize_frame_envelope_bytes_is_zero_copy_and_encode_for_tx_into_matches() {
        let hdr = sample_frame_header(77, VIDEO_FLAG_KEYFRAME);
        let payload = deterministic_payload(4096, 0x1234);
        let envelope = serialize_frame_envelope(&hdr, &payload).unwrap();
        let expected_payload_ptr = unsafe { envelope.as_ptr().add(VideoFrameHeader::WIRE_LEN) };

        let (dec_hdr, dec_payload) = deserialize_frame_envelope_bytes(envelope).unwrap();
        assert_eq!(dec_hdr, hdr);
        assert_eq!(dec_payload.as_ref(), payload.as_slice());
        assert_eq!(
            dec_payload.as_ptr(),
            expected_payload_ptr,
            "deserialize_frame_envelope_bytes must slice payload zero-copy"
        );

        let shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
        let mut slab = BytesMut::with_capacity(64 * 1024);
        for (i, shard) in shards.iter().enumerate() {
            let via_slab = shard
                .encode_for_tx_into(i as u32 + 1, 1000 + i as u32, i % 2 == 1, &mut slab)
                .unwrap();
            let via_alloc = shard
                .encode_for_tx(i as u32 + 1, 1000 + i as u32, i % 2 == 1)
                .unwrap();
            assert_eq!(via_slab, via_alloc);
        }
    }
}
