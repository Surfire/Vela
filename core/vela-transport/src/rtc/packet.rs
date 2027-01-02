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

use super::fec::{
    cap_total_parity_shards, compute_parity_shards_for_burst, encode_block_into_flat,
};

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
/// buffer, slicing past the 22-byte header without copying the video payload.
pub fn deserialize_frame_envelope_bytes(
    envelope: Bytes,
) -> Result<(VideoFrameHeader, Bytes), ProtocolError> {
    if envelope.len() > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(envelope.len()));
    }
    let header = VideoFrameHeader::decode_body(&envelope)?;
    let payload = envelope.slice(VideoFrameHeader::WIRE_LEN..);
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

/// Zero-copy variant taking ownership of an assembled envelope `Vec<u8>` and slicing past the
/// 22-byte `VideoFrameHeader` without copying the video payload.
pub fn deserialize_frame_envelope_owned(
    envelope: Vec<u8>,
) -> Result<(VideoFrameHeader, Bytes), ProtocolError> {
    if envelope.len() > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(envelope.len()));
    }
    let header = VideoFrameHeader::decode_body(&envelope)?;
    let payload = Bytes::from(envelope).slice(VideoFrameHeader::WIRE_LEN..);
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
/// with every datagram guaranteed `<= 1080 B` using zero-copy slicing over a single contiguous
/// envelope buffer plus one contiguous parity slab per FEC block.
pub fn shard_frame_with_fec(
    header: &VideoFrameHeader,
    payload: &[u8],
    loss_rate: f64,
) -> Result<Vec<PreparedShard>, ProtocolError> {
    shard_frame_with_fec_options(header, payload, loss_rate, 1.0, None, false)
}

/// Burst-aware and ULP-capable sharder (`mean_burst_len`, optional `max_fec_ratio` congestion cap,
/// and `ulp_duplicate_idr_shard0` which inserts a spaced duplicate of IDR block 0 shard 0 carrying
/// `VideoFrameHeader` + VPS/SPS/PPS when FEC is active).
pub fn shard_frame_with_fec_options(
    header: &VideoFrameHeader,
    payload: &[u8],
    loss_rate: f64,
    mean_burst_len: f64,
    max_fec_ratio: Option<f64>,
    ulp_duplicate_idr_shard0: bool,
) -> Result<Vec<PreparedShard>, ProtocolError> {
    shard_frame_with_fec_budgeted(
        header,
        payload,
        loss_rate,
        mean_burst_len,
        max_fec_ratio,
        None,
        ulp_duplicate_idr_shard0,
    )
}

/// Like [`shard_frame_with_fec_options`], also enforcing an optional rolling total baseline+burst
/// parity cap (`rolling_total_fec_cap`) while preserving small-block (`K <= 6` / IDR) 0-RTT floors.
#[allow(clippy::too_many_arguments)]
pub fn shard_frame_with_fec_budgeted(
    header: &VideoFrameHeader,
    payload: &[u8],
    loss_rate: f64,
    mean_burst_len: f64,
    max_fec_ratio: Option<f64>,
    rolling_total_fec_cap: Option<f64>,
    ulp_duplicate_idr_shard0: bool,
) -> Result<Vec<PreparedShard>, ProtocolError> {
    let frame_len = VideoFrameHeader::WIRE_LEN
        .checked_add(payload.len())
        .ok_or(ProtocolError::MessageTooLarge(usize::MAX))?;
    if frame_len > RTC_MAX_FRAME_BYTES {
        return Err(ProtocolError::MessageTooLarge(frame_len));
    }
    let block_count = compute_block_count(frame_len)?;
    let mut base_flags = 0u8;
    if header.is_keyframe() {
        base_flags |= RTC_SHARD_FLAG_KEYFRAME;
    }
    if header.is_disposable() {
        base_flags |= RTC_SHARD_FLAG_DISPOSABLE;
    }

    // Fast single-block path: allocate ONE contiguous `BytesMut` for `[header || payload || pad]`
    // so every data shard is a zero-copy `Bytes::slice`, plus at most ONE contiguous parity slab!
    if block_count == 1 {
        let geom = compute_block_geometry(frame_len, 1, 0)?;
        let k = usize::from(geom.data_shards_k);
        let padded_len = k * geom.shard_size;
        let mut env_buf = BytesMut::with_capacity(padded_len);
        header.encode_body(&mut env_buf);
        env_buf.extend_from_slice(payload);
        if env_buf.len() < padded_len {
            env_buf.resize(padded_len, 0);
        }
        let env_bytes = env_buf.freeze();

        let r_raw = compute_parity_shards_for_burst(
            geom.data_shards_k,
            1,
            loss_rate,
            mean_burst_len,
            max_fec_ratio,
            header.is_keyframe(),
            header.is_disposable(),
        );
        let r = cap_total_parity_shards(
            geom.data_shards_k,
            r_raw,
            rolling_total_fec_cap,
            header.is_keyframe(),
        );
        let r_usize = usize::from(r);
        let ulp_dup = ulp_duplicate_idr_shard0 && header.is_keyframe() && r > 0;
        let mut out = Vec::with_capacity(k + r_usize + usize::from(ulp_dup));

        if VideoShardHeader::WIRE_LEN + geom.shard_size > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }

        let mut data_refs: [&[u8]; 64] = [&[]; 64];
        for (idx, slot) in data_refs.iter_mut().enumerate().take(k) {
            let start = idx * geom.shard_size;
            let end = start + geom.shard_size;
            *slot = &env_bytes[start..end];
            let shard_hdr = VideoShardHeader {
                flags: base_flags,
                transport_seq: 0,
                gop_id: header.gop_id,
                frame_id: header.frame_id,
                send_ts_us: 0,
                frame_len: frame_len as u32,
                block_idx: 0,
                block_count: 1,
                data_shards_k: geom.data_shards_k,
                parity_shards_r: r,
                shard_idx: idx as u8,
                payload_len: geom.shard_size as u16,
            };
            shard_hdr.validate()?;
            out.push(PreparedShard {
                header: shard_hdr,
                payload: env_bytes.slice(start..end),
            });
        }

        if r_usize > 0 {
            let mut parity_slab = BytesMut::zeroed(r_usize * geom.shard_size);
            encode_block_into_flat(&data_refs[..k], r, &mut parity_slab)
                .map_err(|_| ProtocolError::InvalidDatagram("FEC block encode failed"))?;
            let parity_bytes = parity_slab.freeze();
            for p_idx in 0..r_usize {
                let start = p_idx * geom.shard_size;
                let end = start + geom.shard_size;
                let shard_hdr = VideoShardHeader {
                    flags: base_flags,
                    transport_seq: 0,
                    gop_id: header.gop_id,
                    frame_id: header.frame_id,
                    send_ts_us: 0,
                    frame_len: frame_len as u32,
                    block_idx: 0,
                    block_count: 1,
                    data_shards_k: geom.data_shards_k,
                    parity_shards_r: r,
                    shard_idx: (k + p_idx) as u8,
                    payload_len: geom.shard_size as u16,
                };
                shard_hdr.validate()?;
                out.push(PreparedShard {
                    header: shard_hdr,
                    payload: parity_bytes.slice(start..end),
                });
            }
        }

        if ulp_dup && let Some(shard0) = out.first().cloned() {
            out.push(shard0);
        }
        return Ok(out);
    }

    // Multi-block path: ONE contiguous envelope `Bytes` + at most ONE contiguous slab per block
    // (holding optional zero-padded tail shard + all `r` parity shards).
    let mut env_buf = BytesMut::with_capacity(frame_len);
    header.encode_body(&mut env_buf);
    env_buf.extend_from_slice(payload);
    let env_bytes = env_buf.freeze();

    let mut per_block: Vec<Vec<PreparedShard>> = Vec::with_capacity(usize::from(block_count));
    let mut any_parity = false;
    for block_idx in 0..block_count {
        let geom = compute_block_geometry(frame_len, block_count, block_idx)?;
        if VideoShardHeader::WIRE_LEN + geom.shard_size > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }
        let k = usize::from(geom.data_shards_k);
        let r_raw = compute_parity_shards_for_burst(
            geom.data_shards_k,
            block_count,
            loss_rate,
            mean_burst_len,
            max_fec_ratio,
            header.is_keyframe(),
            header.is_disposable(),
        );
        let r = cap_total_parity_shards(
            geom.data_shards_k,
            r_raw,
            rolling_total_fec_cap,
            header.is_keyframe(),
        );
        let r_usize = usize::from(r);
        any_parity |= r_usize > 0;

        let last_start = (k - 1) * geom.shard_size;
        let last_avail = geom.byte_len.saturating_sub(last_start);
        let need_tail_pad = last_avail < geom.shard_size;

        let slab_shards = r_usize + usize::from(need_tail_pad);
        let mut slab = if slab_shards > 0 {
            BytesMut::zeroed(slab_shards * geom.shard_size)
        } else {
            BytesMut::new()
        };
        let parity_offset = if need_tail_pad {
            let src_start = geom.byte_offset + last_start;
            slab[..last_avail].copy_from_slice(&env_bytes[src_start..src_start + last_avail]);
            geom.shard_size
        } else {
            0
        };

        if r_usize > 0 {
            let (tail_part, parity_part) = slab.split_at_mut(parity_offset);
            let mut data_refs: [&[u8]; 64] = [&[]; 64];
            for (s, slot) in data_refs.iter_mut().enumerate().take(k) {
                if s + 1 == k && need_tail_pad {
                    *slot = tail_part;
                } else {
                    let abs_start = geom.byte_offset + s * geom.shard_size;
                    *slot = &env_bytes[abs_start..abs_start + geom.shard_size];
                }
            }
            encode_block_into_flat(&data_refs[..k], r, parity_part)
                .map_err(|_| ProtocolError::InvalidDatagram("FEC block encode failed"))?;
        }
        let slab_bytes = slab.freeze();

        let mut block_shards = Vec::with_capacity(k + r_usize);
        for s in 0..k {
            let shard_payload = if s + 1 == k && need_tail_pad {
                slab_bytes.slice(..geom.shard_size)
            } else {
                let abs_start = geom.byte_offset + s * geom.shard_size;
                env_bytes.slice(abs_start..abs_start + geom.shard_size)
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
                payload_len: geom.shard_size as u16,
            };
            shard_hdr.validate()?;
            block_shards.push(PreparedShard {
                header: shard_hdr,
                payload: shard_payload,
            });
        }
        for p in 0..r_usize {
            let p_start = parity_offset + p * geom.shard_size;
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
                shard_idx: (k + p) as u8,
                payload_len: geom.shard_size as u16,
            };
            shard_hdr.validate()?;
            block_shards.push(PreparedShard {
                header: shard_hdr,
                payload: slab_bytes.slice(p_start..p_start + geom.shard_size),
            });
        }
        per_block.push(block_shards);
    }

    // Interleave across blocks without cloning so consecutive packet loss spreads evenly
    // across independent FEC sub-blocks.
    let max_len = per_block.iter().map(Vec::len).max().unwrap_or(0);
    let total_shards: usize = per_block.iter().map(Vec::len).sum();
    let ulp_dup = ulp_duplicate_idr_shard0 && header.is_keyframe() && any_parity;
    let mut iters: Vec<std::vec::IntoIter<PreparedShard>> =
        per_block.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::with_capacity(total_shards + usize::from(ulp_dup));
    for _ in 0..max_len {
        for iter in &mut iters {
            if let Some(shard) = iter.next() {
                out.push(shard);
            }
        }
    }

    // ULP: insert a spaced duplicate of IDR block 0 shard 0 (VideoFrameHeader + VPS/SPS/PPS)
    // across the IDR pacing window (strictly past the first 3 interleaved rounds).
    if ulp_dup && let Some(shard0) = out.first().cloned() {
        let min_pos = usize::from(block_count).saturating_mul(3).min(out.len());
        let insert_pos = (out.len() / 2).max(min_pos);
        out.insert(insert_pos, shard0);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtc::fec::{compute_parity_shards, decode_block_bytes, encode_block};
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
            let used_fec = decode_block_bytes(&mut slots, k, usize::from(r), geom.shard_size)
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
    fn ulp_duplicates_idr_shard0_spaced_across_window_and_zero_copy_owned_roundtrip() {
        let hdr = sample_frame_header(77, VIDEO_FLAG_KEYFRAME);
        let payload = deterministic_payload(80_000, 0xDEAD_BEEF);
        let shards = shard_frame_with_fec_options(&hdr, &payload, 0.02, 1.0, None, true).unwrap();
        let shard0_positions: Vec<usize> = shards
            .iter()
            .enumerate()
            .filter(|(_, s)| s.header.block_idx == 0 && s.header.shard_idx == 0)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            shard0_positions.len(),
            2,
            "ULP must emit a spaced duplicate of IDR block 0 shard 0"
        );
        assert_eq!(shard0_positions[0], 0);
        assert!(
            shard0_positions[1] >= shards.len() / 3,
            "duplicate IDR shard 0 must be spaced across the IDR window: {shard0_positions:?}"
        );
        assert_eq!(
            shards[shard0_positions[0]].payload,
            shards[shard0_positions[1]].payload
        );

        // Zero-copy owned envelope roundtrip matches byte-for-byte.
        let env = serialize_frame_envelope(&hdr, &payload).unwrap();
        let (rec_hdr, rec_pay) = deserialize_frame_envelope_owned(env.to_vec()).unwrap();
        assert_eq!(rec_hdr, hdr);
        assert_eq!(rec_pay.as_ref(), payload.as_slice());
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
