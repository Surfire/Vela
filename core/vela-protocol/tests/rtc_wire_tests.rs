use bytes::{Bytes, BytesMut};
use vela_protocol::{
    AUDIO_DATAGRAM_MAX_RED_FRAMES, AudioCodec, AudioDatagram, AudioFrameHeader, AudioRedFrame,
    ControlMessage, DatagramKind, GamepadState, INPUT_ACK_FLAG_HAS_ECHO_SEQ,
    INPUT_ACK_FLAG_HAS_RUMBLE, INPUT_BUNDLE_FLAG_GAMEPAD_STATE,
    INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE, INPUT_BUNDLE_FLAG_POINTER_STATE,
    INPUT_BUNDLE_MAX_EDGES, InputAckDatagram, InputAckRumble, InputBundleDatagram, InputBundleEdge,
    InputBundleGamepadState, InputBundlePointerState, InputEdgePayload, MouseButton, ProtocolError,
    RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_FEEDBACK_FLAG_PLI, RTC_MAX_BLOCK_DATA_SHARDS,
    RTC_MAX_BLOCK_TOTAL_SHARDS, RTC_MAX_DATAGRAM_BYTES, RTC_MAX_FEEDBACK_NACK_ENTRIES,
    RTC_MAX_FEEDBACK_TWCC_SAMPLES, RTC_MAX_FRAME_BYTES, RTC_MAX_SHARD_PAYLOAD_BYTES,
    RTC_PROTOCOL_VERSION, RTC_SHARD_FLAG_DISPOSABLE, RTC_SHARD_FLAG_KEYFRAME,
    RTC_SHARD_FLAG_RETRANSMIT, ScrollPhase, ShardNackEntry, TwccArrivalSample,
    VideoFeedbackDatagram, VideoFrameHeader, VideoShardHeader, decode_control, encode_control,
};

fn valid_shard_header(payload_len: u16) -> VideoShardHeader {
    VideoShardHeader {
        flags: RTC_SHARD_FLAG_KEYFRAME,
        transport_seq: 0x0102_0304,
        gop_id: 42,
        frame_id: 99,
        send_ts_us: 0x1122_3344,
        frame_len: 12_345,
        block_idx: 1,
        block_count: 3,
        data_shards_k: 16,
        parity_shards_r: 4,
        shard_idx: 2,
        payload_len,
    }
}

#[test]
fn datagram_kind_discriminants_exact_and_fail_closed() {
    assert_eq!(
        DatagramKind::try_from(0x15).unwrap(),
        DatagramKind::FastInput
    );
    assert_eq!(
        DatagramKind::try_from(0x16).unwrap(),
        DatagramKind::CursorPosition
    );
    assert_eq!(
        DatagramKind::try_from(0x17).unwrap(),
        DatagramKind::VideoShard
    );
    assert_eq!(
        DatagramKind::try_from(0x18).unwrap(),
        DatagramKind::VideoFeedback
    );
    assert_eq!(
        DatagramKind::try_from(0x19).unwrap(),
        DatagramKind::AudioFrame
    );
    assert_eq!(
        DatagramKind::try_from(0x1A).unwrap(),
        DatagramKind::ClientAudioFrame
    );
    assert_eq!(
        DatagramKind::try_from(0x1B).unwrap(),
        DatagramKind::InputBundle
    );
    assert_eq!(
        DatagramKind::try_from(0x1C).unwrap(),
        DatagramKind::InputAck
    );
    assert_eq!(
        DatagramKind::try_from(0x1D).unwrap(),
        DatagramKind::RtcProbePad
    );
    for b in 0u8..=255 {
        if !matches!(b, 0x15..=0x1D) {
            assert!(matches!(
                DatagramKind::try_from(b),
                Err(ProtocolError::UnknownDatagramKind(v)) if v == b
            ));
        }
    }
}

#[test]
fn audio_frame_0x19_roundtrip_redundancy_and_1080b_boundary() {
    use bytes::Bytes;
    use vela_protocol::{
        AUDIO_DGRAM_FLAG_FRAME_10MS, AUDIO_DGRAM_FLAG_HAS_PREV, AudioCodec, AudioFrameDatagram,
    };

    assert_eq!(AudioFrameDatagram::FIXED_HEADER_LEN, 20);
    assert_eq!(AudioFrameDatagram::MAX_COMBINED_PAYLOAD_BYTES, 1060);

    let dg = AudioFrameDatagram {
        seq: 101,
        pts_us: 1_010_000,
        sample_rate_khz: 48,
        channels: 2,
        flags: AUDIO_DGRAM_FLAG_FRAME_10MS | AUDIO_DGRAM_FLAG_HAS_PREV,
        curr_opus: Bytes::from_static(&[0xF8, 0x11, 0x22, 0x33]),
        prev_opus: Bytes::from_static(&[0xF8, 0xAA, 0xBB]),
    };
    assert_eq!(dg.wire_len(), 20 + 4 + 3);
    assert_eq!(dg.sample_rate_hz(), 48_000);
    assert!(dg.is_10ms());
    assert!(dg.has_prev());
    let mut wire = BytesMut::new();
    dg.encode(&mut wire).unwrap();
    assert_eq!(wire[0], DatagramKind::AudioFrame as u8);
    assert_eq!(wire.len(), 27);
    let decoded = AudioFrameDatagram::decode(&wire).unwrap();
    assert_eq!(decoded, dg);
    let curr_hdr = decoded.to_audio_frame_header();
    assert_eq!(curr_hdr.seq, 101);
    assert_eq!(curr_hdr.pts_us, 1_010_000);
    assert_eq!(curr_hdr.sample_rate, 48_000);
    assert_eq!(curr_hdr.channels, 2);
    assert_eq!(curr_hdr.codec, AudioCodec::Opus);
    let prev_hdr = decoded.prev_audio_frame_header();
    assert_eq!(prev_hdr.seq, 100);
    assert_eq!(prev_hdr.pts_us, 1_000_000);

    // Exact 1080 B ceiling accepted; 1081 B rejected.
    let exact = AudioFrameDatagram {
        seq: 1,
        pts_us: 10_000,
        sample_rate_khz: 48,
        channels: 2,
        flags: AUDIO_DGRAM_FLAG_FRAME_10MS,
        curr_opus: Bytes::from(vec![0x55; 530]),
        prev_opus: Bytes::from(vec![0x66; 530]),
    };
    assert_eq!(exact.wire_len(), RTC_MAX_DATAGRAM_BYTES);
    let mut exact_wire = BytesMut::new();
    exact.encode(&mut exact_wire).unwrap();
    assert_eq!(exact_wire.len(), 1080);
    assert_eq!(
        AudioFrameDatagram::decode(&exact_wire)
            .unwrap()
            .curr_opus
            .len(),
        530
    );

    let oversized = AudioFrameDatagram {
        curr_opus: Bytes::from(vec![0x55; 531]),
        ..exact.clone()
    };
    let mut over_wire = BytesMut::new();
    assert!(oversized.encode(&mut over_wire).is_err());

    // Empty curr_opus, bad sample rate, bad channels, truncation, trailing garbage rejected.
    let mut empty_curr = dg.clone();
    empty_curr.curr_opus = Bytes::new();
    assert!(empty_curr.encode(&mut over_wire).is_err());

    let mut bad_sr = dg.clone();
    bad_sr.sample_rate_khz = 44;
    assert!(bad_sr.encode(&mut over_wire).is_err());

    let mut bad_ch = dg.clone();
    bad_ch.channels = 3;
    assert!(bad_ch.encode(&mut over_wire).is_err());

    assert!(AudioFrameDatagram::decode(&wire[..wire.len() - 1]).is_err());
    let mut with_extra = wire.to_vec();
    with_extra.push(0x00);
    assert!(AudioFrameDatagram::decode(&with_extra).is_err());
}

#[test]
fn video_shard_0x17_roundtrip_flags_and_max_1080b_boundary() {
    // 1080 B exact ceiling (30 B header + 1050 B payload).
    assert_eq!(VideoShardHeader::WIRE_LEN, 30);
    assert_eq!(RTC_MAX_DATAGRAM_BYTES, 1080);
    assert_eq!(RTC_MAX_SHARD_PAYLOAD_BYTES, 1050);

    let max_payload: Vec<u8> = (0..RTC_MAX_SHARD_PAYLOAD_BYTES)
        .map(|i| (i.wrapping_mul(37) ^ 0x5A) as u8)
        .collect();
    let mut hdr = valid_shard_header(RTC_MAX_SHARD_PAYLOAD_BYTES as u16);
    hdr.flags = RTC_SHARD_FLAG_KEYFRAME | RTC_SHARD_FLAG_RETRANSMIT;
    hdr.data_shards_k = RTC_MAX_BLOCK_DATA_SHARDS; // 48
    hdr.parity_shards_r = RTC_MAX_BLOCK_TOTAL_SHARDS - RTC_MAX_BLOCK_DATA_SHARDS; // 207 -> K+R=255
    hdr.shard_idx = 254; // parity shard

    assert!(hdr.is_keyframe());
    assert!(!hdr.is_disposable());
    assert!(hdr.is_retransmit());
    assert!(hdr.is_parity());

    let mut wire = BytesMut::new();
    hdr.encode_datagram(&max_payload, &mut wire).unwrap();
    assert_eq!(wire.len(), RTC_MAX_DATAGRAM_BYTES);
    assert_eq!(wire[0], DatagramKind::VideoShard as u8);
    assert_eq!(wire[27], 0); // reserved byte zeroed

    let (decoded, payload_out) = VideoShardHeader::decode_datagram(&wire).unwrap();
    assert_eq!(decoded, hdr);
    assert_eq!(payload_out, max_payload.as_slice());

    // Minimum valid payload (1 byte) + disposable flag + data shard check.
    let mut min_hdr = valid_shard_header(1);
    min_hdr.flags = RTC_SHARD_FLAG_DISPOSABLE;
    min_hdr.frame_len = VideoFrameHeader::WIRE_LEN as u32;
    min_hdr.block_idx = 0;
    min_hdr.block_count = 1;
    min_hdr.data_shards_k = 1;
    min_hdr.parity_shards_r = 0;
    min_hdr.shard_idx = 0;
    assert!(!min_hdr.is_keyframe());
    assert!(min_hdr.is_disposable());
    assert!(!min_hdr.is_retransmit());
    assert!(!min_hdr.is_parity());

    let mut min_wire = BytesMut::new();
    min_hdr.encode_datagram(&[0xEE], &mut min_wire).unwrap();
    assert_eq!(min_wire.len(), 31);
    let (dec_min, pay_min) = VideoShardHeader::decode_datagram(&min_wire).unwrap();
    assert_eq!(dec_min, min_hdr);
    assert_eq!(pay_min, &[0xEE]);

    // Max frame_len boundary (16 MiB) is accepted.
    let mut max_frame_hdr = min_hdr;
    max_frame_hdr.frame_len = RTC_MAX_FRAME_BYTES as u32;
    assert!(max_frame_hdr.validate().is_ok());
}

#[test]
fn video_shard_0x17_rejects_all_boundary_and_malformed_inputs() {
    // 1081 B datagram rejected on encode and decode.
    let mut over_hdr = valid_shard_header((RTC_MAX_SHARD_PAYLOAD_BYTES + 1) as u16);
    let over_payload = vec![0xAA; RTC_MAX_SHARD_PAYLOAD_BYTES + 1];
    let mut buf = BytesMut::new();
    assert!(over_hdr.encode_datagram(&over_payload, &mut buf).is_err());

    let mut valid_wire = BytesMut::new();
    let base_hdr = valid_shard_header(RTC_MAX_SHARD_PAYLOAD_BYTES as u16);
    base_hdr
        .encode_datagram(&vec![0x11; RTC_MAX_SHARD_PAYLOAD_BYTES], &mut valid_wire)
        .unwrap();
    let mut oversized_wire = valid_wire.to_vec();
    oversized_wire.push(0x99);
    assert_eq!(oversized_wire.len(), 1081);
    assert!(matches!(
        VideoShardHeader::decode_datagram(&oversized_wire),
        Err(ProtocolError::InvalidDatagram(_))
    ));

    // payload_len == 0 rejected.
    over_hdr.payload_len = 0;
    assert!(over_hdr.validate().is_err());
    assert!(over_hdr.encode_datagram(&[], &mut buf).is_err());

    // payload slice len mismatch on encode.
    let mismatch_hdr = valid_shard_header(10);
    assert!(mismatch_hdr.encode_datagram(&[0u8; 9], &mut buf).is_err());
    assert!(mismatch_hdr.encode_datagram(&[0u8; 11], &mut buf).is_err());

    // K == 0 and K == 49 rejected.
    let mut k0 = valid_shard_header(64);
    k0.data_shards_k = 0;
    assert!(k0.validate().is_err());

    let mut k49 = valid_shard_header(64);
    k49.data_shards_k = RTC_MAX_BLOCK_DATA_SHARDS + 1; // 49
    assert!(k49.validate().is_err());

    // K + R == 256 rejected (both K=48,R=208 and K=1,R=255).
    let mut kr256 = valid_shard_header(64);
    kr256.data_shards_k = 48;
    kr256.parity_shards_r = 208;
    assert!(kr256.validate().is_err());

    let mut kr256_b = valid_shard_header(64);
    kr256_b.data_shards_k = 1;
    kr256_b.parity_shards_r = 255;
    kr256_b.shard_idx = 0;
    assert!(kr256_b.validate().is_err());

    // shard_idx >= K + R rejected.
    let mut bad_idx = valid_shard_header(64);
    bad_idx.data_shards_k = 8;
    bad_idx.parity_shards_r = 2;
    bad_idx.shard_idx = 10;
    assert!(bad_idx.validate().is_err());

    // block_count == 0 and block_idx >= block_count rejected.
    let mut bad_bc = valid_shard_header(64);
    bad_bc.block_count = 0;
    bad_bc.block_idx = 0;
    assert!(bad_bc.validate().is_err());

    let mut bad_bi = valid_shard_header(64);
    bad_bi.block_count = 2;
    bad_bi.block_idx = 2;
    assert!(bad_bi.validate().is_err());

    // frame_len < 22 and frame_len > 16 MiB rejected.
    for bad_len in [0u32, 21, (RTC_MAX_FRAME_BYTES + 1) as u32, u32::MAX] {
        let mut h = valid_shard_header(64);
        h.frame_len = bad_len;
        assert!(h.validate().is_err(), "frame_len={bad_len} must fail");
    }

    // Crafted wire bytes with invalid K=0, K=49, K+R=256 rejected by decode_datagram.
    let mut good_small = BytesMut::new();
    valid_shard_header(16)
        .encode_datagram(&[0x42; 16], &mut good_small)
        .unwrap();
    for (byte_pos, bad_val) in [
        (24usize, 0u8), // K = 0
        (24, 49),       // K = 49
        (25, 240),      // K(16) + R(240) = 256
        (26, 20),       // shard_idx == K + R
        (23, 0),        // block_count = 0
        (22, 3),        // block_idx == block_count
    ] {
        let mut mutated = good_small.to_vec();
        mutated[byte_pos] = bad_val;
        assert!(
            VideoShardHeader::decode_datagram(&mutated).is_err(),
            "mutation pos={byte_pos} val={bad_val} must be rejected"
        );
    }

    // Truncated header (0..=29 bytes).
    for len in 0..VideoShardHeader::WIRE_LEN {
        assert!(matches!(
            VideoShardHeader::decode_datagram(&good_small[..len]),
            Err(ProtocolError::TruncatedHeader {
                expected: 30,
                actual
            }) if actual == len
        ));
    }

    // Truncated payload and trailing garbage.
    assert!(VideoShardHeader::decode_datagram(&good_small[..good_small.len() - 1]).is_err());
    let mut with_trailing = good_small.to_vec();
    with_trailing.push(0x00);
    assert!(VideoShardHeader::decode_datagram(&with_trailing).is_err());

    // Wrong DatagramKind byte.
    for wrong_kind in [0x00u8, 0x15, 0x16, 0x18, 0xFF] {
        let mut wrong = good_small.to_vec();
        wrong[0] = wrong_kind;
        assert!(matches!(
            VideoShardHeader::decode_datagram(&wrong),
            Err(ProtocolError::UnknownDatagramKind(k)) if k == wrong_kind
        ));
    }
}

#[test]
fn video_feedback_0x18_roundtrip_max_894b_and_loss_quantization() {
    // Empty feedback = 30 B fixed header.
    let empty = VideoFeedbackDatagram {
        flags: 0,
        feedback_seq: 1,
        echo_send_ts_us: 100,
        hold_time_us: 25,
        highest_decoded_gop_id: 2,
        highest_decoded_frame_id: 30,
        pli_gop_id: 0,
        loss_rate_q16: 0,
        twcc_samples: Vec::new(),
        nack_entries: Vec::new(),
        rx_counters_v2: None,
    };
    assert_eq!(empty.wire_len(), 30);
    assert!(!empty.is_pli());
    let mut empty_buf = BytesMut::new();
    empty.encode(&mut empty_buf).unwrap();
    assert_eq!(empty_buf.len(), 30);
    assert_eq!(empty_buf[0], DatagramKind::VideoFeedback as u8);
    assert_eq!(VideoFeedbackDatagram::decode(&empty_buf).unwrap(), empty);

    // Full capacity: 48 TWCC + 16 NACK = 30 + 576 + 288 = 894 B (<= 1080 B).
    let twcc_samples: Vec<TwccArrivalSample> = (0..RTC_MAX_FEEDBACK_TWCC_SAMPLES as u32)
        .map(|i| TwccArrivalSample {
            transport_seq: 10_000 + i,
            send_ts_us: 1_000_000 + i * 250,
            recv_ts_us: 1_008_500 + i * 260,
        })
        .collect();
    let nack_entries: Vec<ShardNackEntry> = (0..RTC_MAX_FEEDBACK_NACK_ENTRIES as u32)
        .map(|i| ShardNackEntry {
            gop_id: 9,
            frame_id: 200 + i,
            block_idx: (i % 4) as u8,
            base_shard_idx: (i * 2) as u8,
            missing_bitmap: (1u64 << (i % 63)) | 0x8000_0000_0000_0001,
        })
        .collect();
    let full = VideoFeedbackDatagram {
        flags: RTC_FEEDBACK_FLAG_PLI,
        feedback_seq: 0xABCD_1234,
        echo_send_ts_us: 0x0102_0304,
        hold_time_us: 450,
        highest_decoded_gop_id: 8,
        highest_decoded_frame_id: 199,
        pli_gop_id: 9,
        loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.03),
        twcc_samples,
        nack_entries,
        rx_counters_v2: None,
    };
    assert!(full.is_pli());
    assert_eq!(full.wire_len(), 894);
    assert!(full.wire_len() <= RTC_MAX_DATAGRAM_BYTES);

    let mut full_buf = BytesMut::new();
    full.encode(&mut full_buf).unwrap();
    assert_eq!(full_buf.len(), 894);
    let decoded = VideoFeedbackDatagram::decode(&full_buf).unwrap();
    assert_eq!(decoded, full);
    assert!((decoded.loss_rate() - 0.03).abs() < 1e-4);

    // Loss rate quantization boundaries & clamping.
    assert_eq!(VideoFeedbackDatagram::quantize_loss_rate(-0.5), 0);
    assert_eq!(VideoFeedbackDatagram::quantize_loss_rate(0.0), 0);
    assert_eq!(VideoFeedbackDatagram::quantize_loss_rate(1.0), u16::MAX);
    assert_eq!(VideoFeedbackDatagram::quantize_loss_rate(2.5), u16::MAX);
}

#[test]
fn video_feedback_0x18_rejects_overflow_truncation_garbage_and_wrong_kind() {
    let base = VideoFeedbackDatagram {
        flags: 0,
        feedback_seq: 5,
        echo_send_ts_us: 10,
        hold_time_us: 2,
        highest_decoded_gop_id: 1,
        highest_decoded_frame_id: 2,
        pli_gop_id: 0,
        loss_rate_q16: 655,
        twcc_samples: vec![TwccArrivalSample {
            transport_seq: 1,
            send_ts_us: 2,
            recv_ts_us: 3,
        }],
        nack_entries: vec![ShardNackEntry {
            gop_id: 1,
            frame_id: 2,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 0b101,
        }],
        rx_counters_v2: None,
    };

    // 49 TWCC rejected on encode.
    let mut too_many_twcc = base.clone();
    too_many_twcc.twcc_samples = vec![
        TwccArrivalSample {
            transport_seq: 1,
            send_ts_us: 2,
            recv_ts_us: 3,
        };
        RTC_MAX_FEEDBACK_TWCC_SAMPLES + 1
    ];
    let mut buf = BytesMut::new();
    assert!(too_many_twcc.encode(&mut buf).is_err());

    // 17 NACK rejected on encode.
    let mut too_many_nack = base.clone();
    too_many_nack.nack_entries = vec![
        ShardNackEntry {
            gop_id: 1,
            frame_id: 2,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 1,
        };
        RTC_MAX_FEEDBACK_NACK_ENTRIES + 1
    ];
    assert!(too_many_nack.encode(&mut buf).is_err());

    // Crafted wire with 49 TWCC count (30 + 49*12 = 618 B <= 1080 B) rejected on decode.
    let mut crafted_49_twcc = vec![0u8; 30 + 49 * TwccArrivalSample::WIRE_LEN];
    crafted_49_twcc[0] = DatagramKind::VideoFeedback as u8;
    crafted_49_twcc[28] = 49;
    crafted_49_twcc[29] = 0;
    assert!(VideoFeedbackDatagram::decode(&crafted_49_twcc).is_err());

    // Crafted wire with 17 NACK count (30 + 17*18 = 336 B <= 1080 B) rejected on decode.
    let mut crafted_17_nack = vec![0u8; 30 + 17 * ShardNackEntry::WIRE_LEN];
    crafted_17_nack[0] = DatagramKind::VideoFeedback as u8;
    crafted_17_nack[28] = 0;
    crafted_17_nack[29] = 17;
    assert!(VideoFeedbackDatagram::decode(&crafted_17_nack).is_err());

    // 1081 B rejected on decode.
    let mut oversized = vec![0u8; RTC_MAX_DATAGRAM_BYTES + 1];
    oversized[0] = DatagramKind::VideoFeedback as u8;
    assert!(VideoFeedbackDatagram::decode(&oversized).is_err());

    // Valid wire -> test truncation & trailing garbage & wrong kind.
    let mut valid = BytesMut::new();
    base.encode(&mut valid).unwrap();
    assert_eq!(valid.len(), 30 + 12 + 18);

    for len in 0..VideoFeedbackDatagram::FIXED_HEADER_LEN {
        assert!(matches!(
            VideoFeedbackDatagram::decode(&valid[..len]),
            Err(ProtocolError::TruncatedHeader {
                expected: 30,
                actual
            }) if actual == len
        ));
    }
    // Truncated body.
    assert!(VideoFeedbackDatagram::decode(&valid[..valid.len() - 1]).is_err());
    // Trailing garbage.
    let mut with_garbage = valid.to_vec();
    with_garbage.push(0xFF);
    assert!(VideoFeedbackDatagram::decode(&with_garbage).is_err());

    // Wrong DatagramKind.
    for wrong_kind in [0x00u8, 0x15, 0x16, 0x17, 0xFE] {
        let mut wrong = valid.to_vec();
        wrong[0] = wrong_kind;
        assert!(matches!(
            VideoFeedbackDatagram::decode(&wrong),
            Err(ProtocolError::UnknownDatagramKind(k)) if k == wrong_kind
        ));
    }
}

#[test]
fn control_message_discriminant_59_postcard_and_legacy_json() {
    let caps_default = ControlMessage::RtcMediaCapabilities {
        version: RTC_PROTOCOL_VERSION,
        max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
        fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
        adaptive_enabled: true,
    };

    // Postcard framing: 4-byte BE length prefix + discriminant 59 + payload.
    let wire = encode_control(&caps_default).unwrap();
    let declared_len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
    assert_eq!(declared_len, wire.len() - 4);
    assert_eq!(wire[4], 59);
    assert_eq!(decode_control(&wire[4..]).unwrap(), caps_default);

    // Truncated postcard & trailing garbage fail closed.
    assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
    let mut trailing = wire[4..].to_vec();
    trailing.push(0x00);
    assert!(decode_control(&trailing).is_err());

    // Explicit adaptive_enabled = false roundtrip.
    let caps_disabled = ControlMessage::RtcMediaCapabilities {
        version: RTC_PROTOCOL_VERSION,
        max_datagram_bytes: 1080,
        fec_schemes: RTC_FEC_XOR,
        adaptive_enabled: false,
    };
    let wire_dis = encode_control(&caps_disabled).unwrap();
    assert_eq!(wire_dis[4], 59);
    assert_eq!(decode_control(&wire_dis[4..]).unwrap(), caps_disabled);

    // Legacy JSON omitting `adaptive_enabled` must default to `true` (v1 wire payload).
    let legacy_json =
        r#"{"RtcMediaCapabilities":{"version":1,"max_datagram_bytes":1080,"fec_schemes":3}}"#;
    let from_legacy: ControlMessage = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(
        from_legacy,
        ControlMessage::RtcMediaCapabilities {
            version: vela_protocol::RTC_PROTOCOL_VERSION_V1,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
            adaptive_enabled: true,
        }
    );

    let canonical_json = serde_json::to_string(&caps_default).unwrap();
    let reparsed: ControlMessage = serde_json::from_str(&canonical_json).unwrap();
    assert_eq!(reparsed, caps_default);
}

#[test]
fn uni_stream_0x09_rtc_capabilities_header_roundtrip_and_truncation() {
    use vela_protocol::{
        RTC_CAPS_FLAG_PROBE_PAD, RTC_CAPS_FLAG_RX_COUNTERS, RTC_FEC_CAP_PROBE_PAD,
        RTC_FEC_CAP_RX_COUNTERS, RTC_PROTOCOL_VERSION_V1, RTC_PROTOCOL_VERSION_V2,
        RtcCapabilitiesHeader, UniStreamKind,
    };

    assert_eq!(
        UniStreamKind::try_from(0x09).unwrap(),
        UniStreamKind::RtcCapabilities
    );

    // Legacy v1 header (wire byte 5 = 0x01) decodes with zero v2 feature flags.
    let caps_v1 = RtcCapabilitiesHeader {
        version: RTC_PROTOCOL_VERSION_V1,
        max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
        fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
        adaptive_enabled: true,
        feature_flags: 0,
    };
    let mut wire = BytesMut::new();
    caps_v1.encode(&mut wire);
    assert_eq!(wire.len(), 1 + RtcCapabilitiesHeader::WIRE_LEN);
    assert_eq!(wire[0], UniStreamKind::RtcCapabilities as u8);
    assert_eq!(wire[6], 0x01);
    let dec_v1 = RtcCapabilitiesHeader::decode_body(&wire[1..]).unwrap();
    assert_eq!(dec_v1, caps_v1);
    assert!(!dec_v1.supports_rx_counters());
    assert!(!dec_v1.supports_probe_pad());
    assert_eq!(
        caps_v1.into_control_message(),
        ControlMessage::RtcMediaCapabilities {
            version: RTC_PROTOCOL_VERSION_V1,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
            adaptive_enabled: true,
        }
    );

    // v2 header preserves exact 6-byte layout while carrying explicit RX_COUNTERS + PROBE_PAD bits.
    let caps_v2 = RtcCapabilitiesHeader {
        version: RTC_PROTOCOL_VERSION_V2,
        max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
        fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
        adaptive_enabled: true,
        feature_flags: RTC_CAPS_FLAG_RX_COUNTERS | RTC_CAPS_FLAG_PROBE_PAD,
    };
    let mut wire_v2 = BytesMut::new();
    caps_v2.encode(&mut wire_v2);
    assert_eq!(wire_v2.len(), 1 + RtcCapabilitiesHeader::WIRE_LEN);
    assert_eq!(wire_v2[6], 0x07);
    let dec_v2 = RtcCapabilitiesHeader::decode_body(&wire_v2[1..]).unwrap();
    assert_eq!(dec_v2, caps_v2);
    assert!(dec_v2.supports_rx_counters());
    assert!(dec_v2.supports_probe_pad());
    assert_eq!(
        caps_v2.into_control_message(),
        ControlMessage::RtcMediaCapabilities {
            version: RTC_PROTOCOL_VERSION_V2,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR
                | RTC_FEC_RS_GF256
                | RTC_FEC_CAP_RX_COUNTERS
                | RTC_FEC_CAP_PROBE_PAD,
            adaptive_enabled: true,
        }
    );

    let caps_off = RtcCapabilitiesHeader {
        version: 2,
        max_datagram_bytes: 1024,
        fec_schemes: RTC_FEC_XOR,
        adaptive_enabled: false,
        feature_flags: 0,
    };
    let mut wire_off = BytesMut::new();
    caps_off.encode(&mut wire_off);
    assert_eq!(
        RtcCapabilitiesHeader::decode_body(&wire_off[1..]).unwrap(),
        caps_off
    );

    // Truncated bodies fail closed.
    for len in 0..RtcCapabilitiesHeader::WIRE_LEN {
        assert!(matches!(
            RtcCapabilitiesHeader::decode_body(&wire[1..1 + len]),
            Err(ProtocolError::TruncatedHeader {
                expected: 6,
                actual
            }) if actual == len
        ));
    }
}

#[test]
fn video_feedback_v2_trailer_910b_max_strict_expected_rem_and_u32_wraparound() {
    use vela_protocol::{RTC_FEEDBACK_FLAG_RX_COUNTERS_V2, RtcFeedbackRxCountersV2};

    let twcc_samples: Vec<TwccArrivalSample> = (0..RTC_MAX_FEEDBACK_TWCC_SAMPLES as u32)
        .map(|i| TwccArrivalSample {
            transport_seq: u32::MAX.wrapping_sub(10).wrapping_add(i),
            send_ts_us: u32::MAX.wrapping_sub(5_000).wrapping_add(i * 200),
            recv_ts_us: u32::MAX.wrapping_sub(2_000).wrapping_add(i * 210),
        })
        .collect();
    let nack_entries: Vec<ShardNackEntry> = (0..RTC_MAX_FEEDBACK_NACK_ENTRIES as u32)
        .map(|i| ShardNackEntry {
            gop_id: 3,
            frame_id: 100 + i,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 1u64 << (i % 63),
        })
        .collect();
    let counters = RtcFeedbackRxCountersV2 {
        rx_total_wire_bytes: u32::MAX - 512,
        rx_now_us: u32::MAX - 10_000,
        rx_settled_received: u32::MAX - 3,
        rx_settled_lost: 42,
    };

    // Max v2 payload: 30 + 48*12 + 16*18 + 16 = 910 B <= 1080 B.
    let fb_v2 = VideoFeedbackDatagram {
        flags: RTC_FEEDBACK_FLAG_PLI | RTC_FEEDBACK_FLAG_RX_COUNTERS_V2,
        feedback_seq: 99,
        echo_send_ts_us: 123_456,
        hold_time_us: 321,
        highest_decoded_gop_id: 3,
        highest_decoded_frame_id: 99,
        pli_gop_id: 3,
        loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.015),
        twcc_samples,
        nack_entries,
        rx_counters_v2: Some(counters),
    };
    assert_eq!(fb_v2.wire_len(), 910);
    assert!(fb_v2.wire_len() <= RTC_MAX_DATAGRAM_BYTES);
    let mut wire = BytesMut::new();
    fb_v2.encode(&mut wire).unwrap();
    assert_eq!(wire.len(), 910);
    assert_eq!(VideoFeedbackDatagram::decode(&wire).unwrap(), fb_v2);

    // Flag 0x02 set without trailer -> encode rejects fail-closed.
    let bad_flag = VideoFeedbackDatagram {
        flags: RTC_FEEDBACK_FLAG_RX_COUNTERS_V2,
        rx_counters_v2: None,
        ..Default::default()
    };
    let mut tmp = BytesMut::new();
    assert!(bad_flag.encode(&mut tmp).is_err());

    // Strict expected_rem checks on decode:
    // 1. Truncated trailer (15 B instead of 16 B) rejected.
    assert!(VideoFeedbackDatagram::decode(&wire[..wire.len() - 1]).is_err());
    // 2. Trailing extra byte (17 B instead of 16 B) rejected.
    let mut extra = wire.to_vec();
    extra.push(0xAA);
    assert!(VideoFeedbackDatagram::decode(&extra).is_err());
    // 3. Flag 0x02 cleared on wire while 16-byte trailer still present -> rejected!
    let mut cleared_flag = wire.to_vec();
    cleared_flag[1] &= !RTC_FEEDBACK_FLAG_RX_COUNTERS_V2;
    assert!(VideoFeedbackDatagram::decode(&cleared_flag).is_err());
    // 4. Flag 0x02 set on wire with no 16-byte trailer -> rejected!
    let mut stripped_trailer = wire[..wire.len() - RtcFeedbackRxCountersV2::WIRE_LEN].to_vec();
    assert!((stripped_trailer[1] & RTC_FEEDBACK_FLAG_RX_COUNTERS_V2) != 0);
    assert!(VideoFeedbackDatagram::decode(&stripped_trailer).is_err());
    // 5. Clearing flag 0x02 on the stripped payload yields a valid legacy v1 feedback!
    stripped_trailer[1] &= !RTC_FEEDBACK_FLAG_RX_COUNTERS_V2;
    let decoded_v1 = VideoFeedbackDatagram::decode(&stripped_trailer).unwrap();
    assert_eq!(decoded_v1.rx_counters_v2, None);
    assert!(!decoded_v1.has_rx_counters_v2());
}

#[test]
fn rtc_probe_pad_0x1d_roundtrip_bounds_and_zero_pad() {
    use vela_protocol::RtcProbePadDatagram;

    assert_eq!(
        DatagramKind::try_from(0x1D).unwrap(),
        DatagramKind::RtcProbePad
    );

    // Minimum size (13 B, 0 pad bytes).
    let min_pad = RtcProbePadDatagram {
        transport_seq: 1,
        send_ts_us: 42_000,
        probe_id: 7,
        flags: 0x0003,
        pad_len: 0,
    };
    let mut min_wire = BytesMut::new();
    min_pad.encode(&mut min_wire).unwrap();
    assert_eq!(min_wire.len(), RtcProbePadDatagram::HEADER_LEN);
    assert_eq!(min_wire[0], 0x1D);
    assert_eq!(RtcProbePadDatagram::decode(&min_wire).unwrap(), min_pad);

    // Maximum size (1080 B = 13 B header + 1067 B zero-filled pad).
    let max_pad = RtcProbePadDatagram {
        transport_seq: u32::MAX,
        send_ts_us: 999_999,
        probe_id: 0xBEEF,
        flags: 0x0001,
        pad_len: RtcProbePadDatagram::MAX_PAD_LEN as u16,
    };
    assert_eq!(max_pad.wire_len(), RTC_MAX_DATAGRAM_BYTES);
    let mut max_wire = BytesMut::new();
    max_pad.encode(&mut max_wire).unwrap();
    assert_eq!(max_wire.len(), RTC_MAX_DATAGRAM_BYTES);
    assert!(
        max_wire[RtcProbePadDatagram::HEADER_LEN..]
            .iter()
            .all(|&b| b == 0),
        "probe pad payload bytes must be zero-filled"
    );
    assert_eq!(RtcProbePadDatagram::decode(&max_wire).unwrap(), max_pad);

    // Exceeding 1080 B fails closed on both encode and decode.
    let too_big = RtcProbePadDatagram {
        pad_len: (RtcProbePadDatagram::MAX_PAD_LEN + 1) as u16,
        ..max_pad
    };
    let mut tmp = BytesMut::new();
    assert!(too_big.encode(&mut tmp).is_err());
    let mut raw_big = vec![0u8; RTC_MAX_DATAGRAM_BYTES + 1];
    raw_big[0] = DatagramKind::RtcProbePad as u8;
    assert!(RtcProbePadDatagram::decode(&raw_big).is_err());

    // Truncated < 13 B fails closed.
    for len in 0..RtcProbePadDatagram::HEADER_LEN {
        assert!(matches!(
            RtcProbePadDatagram::decode(&min_wire[..len]),
            Err(ProtocolError::TruncatedHeader { expected: 13, actual }) if actual == len
        ));
    }
    // Wrong kind fails closed.
    let mut wrong_kind = min_wire.to_vec();
    wrong_kind[0] = DatagramKind::VideoShard as u8;
    assert!(RtcProbePadDatagram::decode(&wrong_kind).is_err());
}

#[test]
fn fuzz_2500_random_malformed_inputs_zero_panics() {
    let mut state: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for iter in 0..2500usize {
        let len = match iter % 5 {
            0 => (next_u64() as usize) % 35,
            1 => 30 + ((next_u64() as usize) % 120),
            2 => 1050 + ((next_u64() as usize) % 60),
            3 => (next_u64() as usize) % 1200,
            _ => 30 + ((next_u64() as usize) % 900),
        };
        let mut buf = vec![0u8; len];
        for byte in &mut buf {
            *byte = (next_u64() >> 24) as u8;
        }
        // Bias inputs across all datagram kinds (0x17..=0x1C) and control discriminants (59, 64..=67)
        // so deep parser paths are hammered.
        if !buf.is_empty() {
            match iter % 11 {
                0 => buf[0] = DatagramKind::VideoShard as u8,
                1 => buf[0] = DatagramKind::VideoFeedback as u8,
                2 => buf[0] = DatagramKind::AudioFrame as u8,
                3 => buf[0] = DatagramKind::ClientAudioFrame as u8,
                4 => buf[0] = DatagramKind::InputBundle as u8,
                5 => buf[0] = DatagramKind::InputAck as u8,
                6 => buf[0] = 59, // RtcMediaCapabilities postcard discriminant
                7 => buf[0] = 64, // UnlockSessionRequest postcard discriminant
                8 => buf[0] = 65, // UnlockSessionResponse postcard discriminant
                9 => buf[0] = 66, // ClientMediaTelemetry postcard discriminant
                _ => buf[0] = 67, // MediaCapabilitiesV2 postcard discriminant
            }
        }

        if let Ok((hdr, payload)) = VideoShardHeader::decode_datagram(&buf) {
            let mut reencoded = BytesMut::new();
            hdr.encode_datagram(payload, &mut reencoded)
                .expect("any decoded shard must re-encode cleanly");
            assert_eq!(reencoded.len(), buf.len());
            let (hdr2, payload2) = VideoShardHeader::decode_datagram(&reencoded).unwrap();
            assert_eq!(hdr2, hdr);
            assert_eq!(payload2, payload);
        }

        if let Ok(fb) = VideoFeedbackDatagram::decode(&buf) {
            let mut reencoded = BytesMut::new();
            fb.encode(&mut reencoded)
                .expect("any decoded feedback must re-encode cleanly");
            assert_eq!(reencoded.as_ref(), buf.as_slice());
        }

        if let Ok(audio) = AudioDatagram::decode(&buf) {
            let mut reencoded = BytesMut::new();
            audio
                .encode(&mut reencoded)
                .expect("any decoded AudioDatagram must re-encode cleanly");
            assert_eq!(reencoded.as_ref(), buf.as_slice());
        }

        if let Ok(bundle) = InputBundleDatagram::decode(&buf) {
            let mut reencoded = BytesMut::new();
            bundle
                .encode(&mut reencoded)
                .expect("any decoded InputBundleDatagram must re-encode cleanly");
            assert_eq!(reencoded.as_ref(), buf.as_slice());
        }

        if let Ok(ack) = InputAckDatagram::decode(&buf) {
            let mut reencoded = [0u8; InputAckDatagram::WIRE_LEN];
            ack.encode(&mut reencoded)
                .expect("any decoded InputAckDatagram must re-encode cleanly");
            assert_eq!(reencoded.as_slice(), buf.as_slice());
        }

        let _ = decode_control(&buf);
    }
}

#[test]
fn audio_datagram_0x19_and_0x1a_roundtrip_golden_vectors_and_1080b_boundary() {
    assert_eq!(AudioDatagram::FIXED_HEADER_LEN, 22);
    assert_eq!(AudioRedFrame::HEADER_WIRE_LEN, 7);
    assert_eq!(AUDIO_DATAGRAM_MAX_RED_FRAMES, 2);

    // 1. Golden vector for 0x19 AudioFrame with 2 RED frames.
    let dg = AudioDatagram::host_audio(
        0x0000_0102,
        0x0000_0000_0010_0000,
        48_000,
        2,
        AudioCodec::Opus,
        Bytes::from_static(&[0xAA, 0xBB, 0xCC]),
        vec![
            AudioRedFrame {
                seq_offset: 1,
                pts_delta_us: 10_000,
                payload: Bytes::from_static(&[0x11, 0x22]),
            },
            AudioRedFrame {
                seq_offset: 2,
                pts_delta_us: 20_000,
                payload: Bytes::from_static(&[0x33]),
            },
        ],
    );
    assert_eq!(dg.wire_len(), 22 + 3 + (7 + 2) + (7 + 1));
    assert_eq!(dg.wire_len(), 42);

    let mut wire = BytesMut::new();
    dg.encode(&mut wire).unwrap();
    let expected_golden: &[u8] = &[
        0x19, // kind = AudioFrame
        0x00, 0x00, 0x01, 0x02, // primary_seq = 258
        0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, // pts_us = 0x100000
        0x00, 0x00, 0xBB, 0x80, // sample_rate = 48000
        2,    // channels = 2
        1,    // codec = Opus
        2,    // red_count = 2
        0x00, 0x03, // primary_len = 3
        0xAA, 0xBB, 0xCC, // primary payload
        1, 0x00, 0x00, 0x27, 0x10, 0x00, 0x02, 0x11,
        0x22, // red 0 (offset=1, delta=10000, len=2)
        2, 0x00, 0x00, 0x4E, 0x20, 0x00, 0x01, 0x33, // red 1 (offset=2, delta=20000, len=1)
    ];
    assert_eq!(wire.as_ref(), expected_golden);

    let frozen = wire.freeze();
    assert_eq!(AudioDatagram::decode(&frozen).unwrap(), dg);
    let dec_zero_copy = AudioDatagram::decode_bytes(&frozen).unwrap();
    assert_eq!(dec_zero_copy, dg);
    assert_eq!(
        dec_zero_copy.primary_header(),
        AudioFrameHeader {
            seq: 258,
            pts_us: 0x10_0000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        }
    );
    assert_eq!(
        dec_zero_copy.red_header(&dec_zero_copy.red_frames[0]).seq,
        257
    );
    assert_eq!(
        dec_zero_copy
            .red_header(&dec_zero_copy.red_frames[1])
            .pts_us,
        0x10_0000 - 20_000
    );

    // 2. ClientAudioFrame (0x1A) mic uplink with 0 RED frames at exact 1080B boundary.
    let max_payload = Bytes::from(vec![0x5Au8; AudioDatagram::MAX_PRIMARY_ONLY_PAYLOAD]);
    assert_eq!(max_payload.len(), 1058);
    let mic = AudioDatagram::client_audio(
        u32::MAX,
        999_999,
        48_000,
        1,
        AudioCodec::Opus,
        max_payload.clone(),
        Vec::new(),
    );
    let mut mic_wire = BytesMut::new();
    mic.encode(&mut mic_wire).unwrap();
    assert_eq!(mic_wire.len(), RTC_MAX_DATAGRAM_BYTES);
    assert_eq!(mic_wire[0], DatagramKind::ClientAudioFrame as u8);
    assert_eq!(AudioDatagram::decode(&mic_wire).unwrap(), mic);

    // 3. Exact 1080B boundary WITH 2 RED frames (22 + 14 + 1044 = 1080B).
    let exact_red = AudioDatagram::host_audio(
        10,
        50_000,
        48_000,
        2,
        AudioCodec::Opus,
        Bytes::from(vec![0x11; 348]),
        vec![
            AudioRedFrame {
                seq_offset: 1,
                pts_delta_us: 10_000,
                payload: Bytes::from(vec![0x22; 348]),
            },
            AudioRedFrame {
                seq_offset: 2,
                pts_delta_us: 20_000,
                payload: Bytes::from(vec![0x33; 348]),
            },
        ],
    );
    assert_eq!(exact_red.wire_len(), RTC_MAX_DATAGRAM_BYTES);
    let mut exact_red_wire = BytesMut::new();
    exact_red.encode(&mut exact_red_wire).unwrap();
    assert_eq!(exact_red_wire.len(), RTC_MAX_DATAGRAM_BYTES);
    assert_eq!(AudioDatagram::decode(&exact_red_wire).unwrap(), exact_red);

    // 4. Fail-closed checks: 1081B oversize (encode & decode), >2 RED, 0 offset, dup offset,
    //    empty payload, bad codec/channels/sample_rate, truncation, trailing bytes, wrong kind.
    let mut over = exact_red.clone();
    over.primary_payload = Bytes::from(vec![0x11; 349]);
    let mut scratch = BytesMut::new();
    assert!(over.encode(&mut scratch).is_err());

    let mut over_wire = exact_red_wire.to_vec();
    over_wire.push(0x00);
    assert_eq!(over_wire.len(), 1081);
    assert!(AudioDatagram::decode(&over_wire).is_err());

    let mut too_many_red = dg.clone();
    too_many_red.red_frames.push(AudioRedFrame {
        seq_offset: 3,
        pts_delta_us: 30_000,
        payload: Bytes::from_static(&[0x44]),
    });
    assert!(too_many_red.encode(&mut scratch).is_err());

    let mut zero_off = dg.clone();
    zero_off.red_frames[0].seq_offset = 0;
    assert!(zero_off.encode(&mut scratch).is_err());

    let mut dup_off = dg.clone();
    dup_off.red_frames[1].seq_offset = 1;
    assert!(dup_off.encode(&mut scratch).is_err());

    let mut empty_primary = dg.clone();
    empty_primary.primary_payload = Bytes::new();
    assert!(empty_primary.encode(&mut scratch).is_err());

    let mut bad_kind = dg.clone();
    bad_kind.kind = DatagramKind::FastInput;
    assert!(bad_kind.encode(&mut scratch).is_err());

    // Truncations 0..22 -> TruncatedHeader; 22..len -> InvalidDatagram; len+1 -> InvalidDatagram.
    for len in 0..AudioDatagram::FIXED_HEADER_LEN {
        assert!(matches!(
            AudioDatagram::decode(&frozen[..len]),
            Err(ProtocolError::TruncatedHeader { expected: 22, actual }) if actual == len
        ));
    }
    for len in AudioDatagram::FIXED_HEADER_LEN..frozen.len() {
        assert!(AudioDatagram::decode(&frozen[..len]).is_err());
    }
    let mut trailing = frozen.to_vec();
    trailing.push(0xFF);
    assert!(AudioDatagram::decode(&trailing).is_err());

    let mut wrong_kind = frozen.to_vec();
    wrong_kind[0] = DatagramKind::VideoShard as u8;
    assert!(matches!(
        AudioDatagram::decode(&wrong_kind),
        Err(ProtocolError::UnknownDatagramKind(0x17))
    ));
}

#[test]
fn input_bundle_0x1b_roundtrip_size_targets_and_fail_closed() {
    assert_eq!(InputBundleDatagram::FIXED_HEADER_LEN, 10);
    assert_eq!(INPUT_BUNDLE_MAX_EDGES, 6);

    // 1. Typical pointer + 1 Key edge = 40 B (right inside 36-64 B target!).
    let ptr_key = InputBundleDatagram {
        bundle_seq: 100,
        ack_feedback_seq: 42,
        button_mask: 0x01,
        pointer_raw_relative: false,
        pointer_state: Some(InputBundlePointerState {
            x_norm: 0.5,
            y_norm: 0.25,
            cum_dx: 120.5,
            cum_dy: -45.25,
            input_seq: 777,
        }),
        gamepad_state: None,
        edges: vec![InputBundleEdge {
            edge_seq: 55,
            payload: InputEdgePayload::Key {
                mac_keycode: 0x24,
                modifiers: 0x0010_0000,
                down: true,
            },
        }],
    };
    let mut wire = BytesMut::new();
    ptr_key.encode(&mut wire).unwrap();
    assert_eq!(wire.len(), 40);
    assert_eq!(wire[0], DatagramKind::InputBundle as u8);
    assert_eq!(wire[1], INPUT_BUNDLE_FLAG_POINTER_STATE);
    assert_eq!(InputBundleDatagram::decode(&wire).unwrap(), ptr_key);

    // 2. Full bundle exercising pointer (raw_relative) + gamepad + all 4 edge kinds (K = 6).
    let gp = GamepadState {
        slot: 1,
        buttons: 0x3005,
        lx: -0.5,
        ly: 1.0,
        rx: 0.25,
        ry: -1.0,
        lt: 64,
        rt: 255,
    };
    let compact_gp = InputBundleGamepadState::from_gamepad_state(&gp);
    let round_gp = compact_gp.to_gamepad_state();
    assert_eq!(round_gp.slot, gp.slot);
    assert_eq!(round_gp.buttons, gp.buttons);
    assert_eq!((round_gp.lt, round_gp.rt), (gp.lt, gp.rt));
    assert!((round_gp.lx - gp.lx).abs() < 1e-4);
    assert!((round_gp.ly - gp.ly).abs() < 1e-4);

    let full = InputBundleDatagram {
        bundle_seq: 0x0102_0304,
        ack_feedback_seq: 0xABCD,
        button_mask: 0x07,
        pointer_raw_relative: true,
        pointer_state: Some(InputBundlePointerState {
            x_norm: 3.5,
            y_norm: -1.25,
            cum_dx: 1000.0,
            cum_dy: -500.0,
            input_seq: 9001,
        }),
        gamepad_state: Some(compact_gp),
        edges: vec![
            InputBundleEdge {
                edge_seq: 1,
                payload: InputEdgePayload::PointerButton {
                    button: MouseButton::Left,
                    down: true,
                    use_current_pos: false,
                    x_norm: 0.4,
                    y_norm: 0.6,
                },
            },
            InputBundleEdge {
                edge_seq: 2,
                payload: InputEdgePayload::PointerButton {
                    button: MouseButton::Right,
                    down: false,
                    use_current_pos: true,
                    x_norm: 0.4,
                    y_norm: 0.6,
                },
            },
            InputBundleEdge {
                edge_seq: 3,
                payload: InputEdgePayload::Key {
                    mac_keycode: 0x00,
                    modifiers: 0,
                    down: false,
                },
            },
            InputBundleEdge {
                edge_seq: 4,
                payload: InputEdgePayload::Scroll {
                    x_norm: 0.5,
                    y_norm: 0.5,
                    dx: 0.0,
                    dy: -12.5,
                    phase: ScrollPhase::Changed,
                },
            },
            InputBundleEdge {
                edge_seq: 5,
                payload: InputEdgePayload::GamepadEdge {
                    slot: 1,
                    buttons: 0x1000,
                    lt: 128,
                    rt: 0,
                    neutral_reset: false,
                },
            },
            InputBundleEdge {
                edge_seq: 6,
                payload: InputEdgePayload::GamepadEdge {
                    slot: 1,
                    buttons: 0,
                    lt: 0,
                    rt: 0,
                    neutral_reset: true,
                },
            },
        ],
    };
    let mut full_wire = BytesMut::new();
    full.encode(&mut full_wire).unwrap();
    assert_eq!(full_wire.len(), full.wire_len());
    assert!(full_wire.len() <= RTC_MAX_DATAGRAM_BYTES);
    assert_eq!(
        full_wire[1],
        INPUT_BUNDLE_FLAG_POINTER_STATE
            | INPUT_BUNDLE_FLAG_GAMEPAD_STATE
            | INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE
    );
    assert_eq!(InputBundleDatagram::decode(&full_wire).unwrap(), full);

    // 3. Fail-closed checks: K=7 rejected, raw_relative without pointer rejected, slot>=4 rejected,
    //    reserved flag bits rejected, truncation, trailing garbage, wrong kind, >1080B rejected.
    let mut too_many = full.clone();
    too_many.edges.push(InputBundleEdge {
        edge_seq: 7,
        payload: InputEdgePayload::Key {
            mac_keycode: 1,
            modifiers: 0,
            down: true,
        },
    });
    let mut scratch = BytesMut::new();
    assert!(too_many.encode(&mut scratch).is_err());

    let mut bad_raw = ptr_key.clone();
    bad_raw.pointer_state = None;
    bad_raw.pointer_raw_relative = true;
    assert!(bad_raw.encode(&mut scratch).is_err());

    let mut bad_slot = full.clone();
    bad_slot.gamepad_state.as_mut().unwrap().slot = 4;
    assert!(bad_slot.encode(&mut scratch).is_err());

    for len in 0..InputBundleDatagram::FIXED_HEADER_LEN {
        assert!(matches!(
            InputBundleDatagram::decode(&full_wire[..len]),
            Err(ProtocolError::TruncatedHeader { expected: 10, actual }) if actual == len
        ));
    }
    for len in InputBundleDatagram::FIXED_HEADER_LEN..full_wire.len() {
        assert!(InputBundleDatagram::decode(&full_wire[..len]).is_err());
    }
    let mut with_extra = full_wire.to_vec();
    with_extra.push(0x00);
    assert!(InputBundleDatagram::decode(&with_extra).is_err());

    let mut reserved_flags = wire.to_vec();
    reserved_flags[1] |= 0x80;
    assert!(InputBundleDatagram::decode(&reserved_flags).is_err());

    let mut oversized = vec![0u8; RTC_MAX_DATAGRAM_BYTES + 1];
    oversized[0] = DatagramKind::InputBundle as u8;
    assert!(InputBundleDatagram::decode(&oversized).is_err());
}

#[test]
fn input_ack_0x1c_16b_golden_roundtrip_and_fail_closed() {
    assert_eq!(InputAckDatagram::WIRE_LEN, 16);

    // 1. Ack + Rumble golden vector (exact 16 bytes).
    let with_rumble = InputAckDatagram {
        ack_edge_seq: 0x0102_0304,
        selective_ack_bitmap: 0x00A5,
        echo_seq: 0x1234,
        rumble: Some(InputAckRumble {
            slot: 2,
            low_freq: 200,
            high_freq: 90,
            duration_ms: 180,
        }),
    };
    let mut wire = [0u8; InputAckDatagram::WIRE_LEN];
    with_rumble.encode(&mut wire).unwrap();
    let expected_golden: [u8; 16] = [
        0x1C, // kind = InputAck
        INPUT_ACK_FLAG_HAS_RUMBLE | INPUT_ACK_FLAG_HAS_ECHO_SEQ,
        0x01,
        0x02,
        0x03,
        0x04, // ack_edge_seq
        0x12,
        0x34, // echo_seq
        0x00,
        0xA5, // selective_ack_bitmap
        2,    // slot
        200,  // low_freq
        90,   // high_freq
        0x00,
        0xB4, // duration_ms = 180
        0,    // reserved
    ];
    assert_eq!(wire, expected_golden);
    assert_eq!(InputAckDatagram::decode(&wire).unwrap(), with_rumble);

    // 2. Ack without rumble & without echo_seq.
    let ack_only = InputAckDatagram {
        ack_edge_seq: 77,
        selective_ack_bitmap: 0,
        echo_seq: 0,
        rumble: None,
    };
    let mut wire2 = [0u8; InputAckDatagram::WIRE_LEN];
    ack_only.encode(&mut wire2).unwrap();
    assert_eq!(wire2[1], 0);
    assert_eq!(InputAckDatagram::decode(&wire2).unwrap(), ack_only);

    // 3. Fail-closed checks: bad slot on encode/decode, truncation, 17B oversize, reserved flags/byte, wrong kind.
    let bad_slot = InputAckDatagram {
        rumble: Some(InputAckRumble {
            slot: 4,
            low_freq: 1,
            high_freq: 1,
            duration_ms: 10,
        }),
        ..ack_only
    };
    assert!(bad_slot.encode(&mut wire2).is_err());

    for len in 0..InputAckDatagram::WIRE_LEN {
        assert!(matches!(
            InputAckDatagram::decode(&wire[..len]),
            Err(ProtocolError::TruncatedHeader { expected: 16, actual }) if actual == len
        ));
    }
    let mut extra = wire.to_vec();
    extra.push(0x00);
    assert!(InputAckDatagram::decode(&extra).is_err());

    let mut bad_flags = wire;
    bad_flags[1] |= 0x04;
    assert!(InputAckDatagram::decode(&bad_flags).is_err());

    let mut bad_reserved = wire;
    bad_reserved[15] = 0x01;
    assert!(InputAckDatagram::decode(&bad_reserved).is_err());

    let mut bad_wire_slot = wire;
    bad_wire_slot[10] = 5;
    assert!(InputAckDatagram::decode(&bad_wire_slot).is_err());

    // Canonical zero-byte checks when optional flags are cleared.
    let mut nonzero_echo_without_flag = wire2;
    nonzero_echo_without_flag[7] = 1;
    assert!(InputAckDatagram::decode(&nonzero_echo_without_flag).is_err());

    let mut zero_echo_with_flag = wire2;
    zero_echo_with_flag[1] = INPUT_ACK_FLAG_HAS_ECHO_SEQ;
    assert!(InputAckDatagram::decode(&zero_echo_with_flag).is_err());

    let mut nonzero_rumble_without_flag = wire2;
    nonzero_rumble_without_flag[11] = 42;
    assert!(InputAckDatagram::decode(&nonzero_rumble_without_flag).is_err());

    let mut wrong_kind = wire;
    wrong_kind[0] = DatagramKind::InputBundle as u8;
    assert!(matches!(
        InputAckDatagram::decode(&wrong_kind),
        Err(ProtocolError::UnknownDatagramKind(0x1B))
    ));
}
