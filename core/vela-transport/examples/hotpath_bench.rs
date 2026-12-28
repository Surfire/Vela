//! Zero-extra-dependency hot-path benchmark for `vela-transport` (`vela-rtc`).
//!
//! Run with:
//! `cargo run --manifest-path core/Cargo.toml --release --example hotpath_bench`
//!
//! Measures and emits both an ASCII table and structured JSON for:
//! 1. `fec::encode_block` / `fec::decode_block` (MB/s & us/block)
//! 2. `shard_frame_with_fec` (us/frame & MB/s)
//! 3. `RtcSenderEngine::on_feedback_for_epoch` with 4096 sent packets & 48 TWCC samples (us/fb)
//! 4. `RtcReceiverEngine::on_shard_bytes` / `FrameReassembler::on_shard` (us/frame & MB/s)

use std::hint::black_box;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::Serialize;
use vela_protocol::{
    RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_MAX_DATAGRAM_BYTES, RTC_MAX_FEEDBACK_TWCC_SAMPLES,
    RTC_PROTOCOL_VERSION, TwccArrivalSample, VIDEO_FLAG_KEYFRAME, VideoCodec,
    VideoFeedbackDatagram, VideoFrameHeader, VideoShardHeader,
};
use vela_transport::rtc::{
    RtcReceiverEngine, RtcRoutingPolicy, RtcSenderEngine, VideoTransportMode, decode_block,
    encode_block, shard_frame_with_fec,
};

#[derive(Debug, Serialize)]
struct BenchRow {
    name: &'static str,
    iterations: usize,
    us_per_op: f64,
    throughput_mb_s: Option<f64>,
    unit: &'static str,
    notes: String,
}

#[derive(Debug, Serialize)]
struct BenchSummary {
    benchmark: &'static str,
    profile: &'static str,
    results: Vec<BenchRow>,
}

fn deterministic_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut s = seed | 1;
    let mut out = vec![0u8; len];
    let (chunks, rem) = out.as_chunks_mut::<8>();
    for chunk in chunks {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        *chunk = s.to_le_bytes();
    }
    s ^= s << 13;
    s ^= s >> 7;
    s ^= s << 17;
    let tail = s.to_le_bytes();
    rem.copy_from_slice(&tail[..rem.len()]);
    out
}

fn make_frame_header(gop_id: u32, frame_id: u32, is_keyframe: bool) -> VideoFrameHeader {
    VideoFrameHeader {
        gop_id,
        frame_id,
        pts_us: u64::from(frame_id) * 16_667,
        width: 1920,
        height: 1080,
        codec: VideoCodec::Hevc,
        flags: if is_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
    }
}

fn bench_fec_encode(name: &'static str, k: usize, r: u8, shard_size: usize, iters: usize) -> BenchRow {
    let data: Vec<Vec<u8>> = (0..k)
        .map(|i| deterministic_bytes(shard_size, 0x1000 + i as u64))
        .collect();
    let refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();

    // Warmup (initializes OnceLock GF(2^8) tables + warms cache)
    for _ in 0..16 {
        black_box(encode_block(black_box(&refs), black_box(r)).expect("encode warmup"));
    }

    let t0 = Instant::now();
    for _ in 0..iters {
        let parities = encode_block(black_box(&refs), black_box(r)).expect("encode");
        black_box(parities);
    }
    let elapsed = t0.elapsed();
    let total_data_bytes = (k * shard_size) as f64 * (iters as f64);
    let mb_s = total_data_bytes / (1024.0 * 1024.0) / elapsed.as_secs_f64();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / (iters as f64);

    BenchRow {
        name,
        iterations: iters,
        us_per_op,
        throughput_mb_s: Some(mb_s),
        unit: "us/block",
        notes: format!("K={k}, R={r}, shard={shard_size}B (data MB/s)"),
    }
}

fn bench_fec_decode(
    name: &'static str,
    k: usize,
    r: u8,
    shard_size: usize,
    dropped: &[usize],
    iters: usize,
) -> BenchRow {
    let data: Vec<Vec<u8>> = (0..k)
        .map(|i| deterministic_bytes(shard_size, 0x2000 + i as u64))
        .collect();
    let refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
    let parities = encode_block(&refs, r).expect("encode");
    let template: Vec<Option<Vec<u8>>> = data
        .into_iter()
        .chain(parities)
        .enumerate()
        .map(|(idx, buf)| if dropped.contains(&idx) { None } else { Some(buf) })
        .collect();

    // Warmup
    for _ in 0..8 {
        let mut work = template.clone();
        let used = decode_block(&mut work, k, usize::from(r), shard_size).expect("decode warmup");
        debug_assert!(used);
        black_box(work);
    }

    // Batch pre-cloning outside the timed region so we measure pure `decode_block` without clone noise.
    let batch_size = 64usize.min(iters.max(1));
    let mut done = 0usize;
    let mut total_elapsed = Duration::ZERO;
    while done < iters {
        let n = (iters - done).min(batch_size);
        let mut batch: Vec<Vec<Option<Vec<u8>>>> = (0..n).map(|_| template.clone()).collect();
        let t0 = Instant::now();
        for work in &mut batch {
            let used =
                decode_block(black_box(work), k, usize::from(r), shard_size).expect("decode");
            black_box(used);
        }
        total_elapsed += t0.elapsed();
        black_box(batch);
        done += n;
    }

    let total_data_bytes = (k * shard_size) as f64 * (iters as f64);
    let mb_s = total_data_bytes / (1024.0 * 1024.0) / total_elapsed.as_secs_f64();
    let us_per_op = total_elapsed.as_secs_f64() * 1_000_000.0 / (iters as f64);

    BenchRow {
        name,
        iterations: iters,
        us_per_op,
        throughput_mb_s: Some(mb_s),
        unit: "us/block",
        notes: format!(
            "K={k}, R={r}, lost={}, shard={shard_size}B (data MB/s)",
            dropped.len()
        ),
    }
}

fn bench_shard_frame_with_fec(
    name: &'static str,
    payload_len: usize,
    is_keyframe: bool,
    loss_rate: f64,
    iters: usize,
) -> BenchRow {
    let hdr = make_frame_header(1, 1, is_keyframe);
    let payload = deterministic_bytes(payload_len, 0x3000 + payload_len as u64);

    for _ in 0..16 {
        black_box(
            shard_frame_with_fec(black_box(&hdr), black_box(&payload), black_box(loss_rate))
                .expect("shard warmup"),
        );
    }

    let mut last_shards = 0usize;
    let t0 = Instant::now();
    for i in 0..iters {
        let mut h = hdr;
        h.frame_id = i as u32;
        let shards = shard_frame_with_fec(black_box(&h), black_box(&payload), loss_rate)
            .expect("shard_frame_with_fec");
        last_shards = shards.len();
        black_box(shards);
    }
    let elapsed = t0.elapsed();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / (iters as f64);
    let mb_s = (payload_len as f64 * iters as f64) / (1024.0 * 1024.0) / elapsed.as_secs_f64();

    BenchRow {
        name,
        iterations: iters,
        us_per_op,
        throughput_mb_s: Some(mb_s),
        unit: "us/frame",
        notes: format!(
            "{}KB {}, loss={:.1}%, shards={last_shards}",
            payload_len / 1024,
            if is_keyframe { "IDR" } else { "P" },
            loss_rate * 100.0
        ),
    }
}

fn bench_twcc_on_feedback_for_epoch(
    name: &'static str,
    sample_offset_from_tail: usize,
    iters: usize,
) -> BenchRow {
    let t0 = Instant::now();
    let rtt = Duration::from_millis(80);
    let mut sender = RtcSenderEngine::new(
        50_000,
        50_000,
        120,
        RtcRoutingPolicy::ForceRtcIfNegotiated,
        t0,
    );
    sender.set_peer_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    assert_eq!(
        sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
        VideoTransportMode::VelaRtc
    );

    // Populate sender's sent_packet_sizes ring to its exact 4096-packet capacity within < 500ms
    // so all 4096 entries remain live (well inside SENT_PACKET_SIZE_HISTORY_TTL = 3s).
    let mut now = t0;
    let mut sent_meta: Vec<(u32, u32)> = Vec::with_capacity(4200);
    let mut frame_id = 0u32;
    let payload = deterministic_bytes(32 * 1024, 0x4000);
    while sent_meta.len() < 4096 {
        let hdr = make_frame_header(1, frame_id, frame_id == 0);
        let _ = sender
            .enqueue_video_frame(&hdr, &payload, now)
            .expect("enqueue");
        frame_id += 1;
        while let Some(due) = sender.next_send_deadline() {
            if due > now {
                now = due;
            }
            if let Some(dg) = sender.poll_next_datagram(now).expect("poll") {
                let (sh, _) = VideoShardHeader::decode_datagram(&dg).expect("decode shard");
                sent_meta.push((sh.transport_seq, sh.send_ts_us));
                if sent_meta.len() >= 4096 {
                    break;
                }
            }
        }
        now += Duration::from_micros(50);
    }
    let total_sent = sent_meta.len();
    assert!(total_sent >= 4096);
    assert!(
        now.saturating_duration_since(t0) < Duration::from_secs(2),
        "4096 sent packets must stay fresh inside 3s TTL (elapsed={:?})",
        now.saturating_duration_since(t0)
    );

    let end_idx = total_sent.saturating_sub(sample_offset_from_tail);
    let start_idx = end_idx.saturating_sub(RTC_MAX_FEEDBACK_TWCC_SAMPLES);
    let samples: Vec<TwccArrivalSample> = sent_meta[start_idx..end_idx]
        .iter()
        .map(|&(seq, send_ts)| TwccArrivalSample {
            transport_seq: seq,
            send_ts_us: send_ts,
            recv_ts_us: send_ts.wrapping_add(40_000),
        })
        .collect();
    assert_eq!(samples.len(), RTC_MAX_FEEDBACK_TWCC_SAMPLES);

    let epoch = sender.path_epoch();
    let base_fb = VideoFeedbackDatagram {
        flags: 0,
        feedback_seq: 1,
        echo_send_ts_us: samples.last().expect("non-empty").send_ts_us,
        hold_time_us: 200,
        highest_decoded_gop_id: 1,
        highest_decoded_frame_id: 0,
        pli_gop_id: 0,
        loss_rate_q16: 0,
        twcc_samples: samples,
        nack_entries: Vec::new(),
    };

    // Keep feedback timestamps tightly advancing (+10us/iter) so all 4096 entries remain in-TTL.
    let fb_base_time = now + Duration::from_millis(40);
    for i in 0..32u32 {
        let mut fb = base_fb.clone();
        fb.feedback_seq = i + 1;
        black_box(sender.on_feedback_for_epoch(
            epoch,
            black_box(&fb),
            fb_base_time + Duration::from_micros(u64::from(i) * 10),
            rtt,
        ));
    }

    let mut fb = base_fb;
    let t_start = Instant::now();
    for i in 0..iters {
        fb.feedback_seq = 100 + i as u32;
        let ts = fb_base_time + Duration::from_micros(500 + (i as u64) * 5);
        let action = sender.on_feedback_for_epoch(epoch, black_box(&fb), ts, rtt);
        black_box(action);
    }
    let elapsed = t_start.elapsed();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / (iters as f64);

    BenchRow {
        name,
        iterations: iters,
        us_per_op,
        throughput_mb_s: None,
        unit: "us/fb",
        notes: format!(
            "sent_ring=4096, samples=48, offset_from_tail={sample_offset_from_tail}"
        ),
    }
}

fn bench_reassembler_on_shard_bytes(
    name: &'static str,
    payload_len: usize,
    is_keyframe: bool,
    loss_rate: f64,
    drop_per_block: usize,
    iters: usize,
) -> BenchRow {
    let t0 = Instant::now();
    let payload = deterministic_bytes(payload_len, 0x5000 + payload_len as u64);

    // Pre-build unique wire datagrams (`Bytes`) for `iters + 16` frames so completed_frames never
    // deduplicates and we time pure `RtcReceiverEngine::on_shard_bytes` + `FrameReassembler::on_shard`.
    let total_frames = iters + 16;
    let mut frames_wire: Vec<Vec<Bytes>> = Vec::with_capacity(total_frames);
    let mut transport_seq = 1u32;
    for fid in 0..total_frames {
        let hdr = make_frame_header(1, fid as u32, is_keyframe);
        let shards = shard_frame_with_fec(&hdr, &payload, loss_rate).expect("shard");
        let send_ts_us = (fid as u32).wrapping_mul(16_667);
        let mut wire_frame = Vec::with_capacity(shards.len());
        for s in shards {
            let seq = transport_seq;
            transport_seq = transport_seq.wrapping_add(1);
            if drop_per_block > 0 && usize::from(s.header.shard_idx) < drop_per_block {
                continue;
            }
            wire_frame.push(s.encode_for_tx(seq, send_ts_us, false).expect("encode_for_tx"));
        }
        frames_wire.push(wire_frame);
    }

    let mut receiver = RtcReceiverEngine::new(t0);
    // Warmup 16 frames
    for (i, wire_frame) in frames_wire.iter().take(16).enumerate() {
        let now = t0 + Duration::from_millis(i as u64 * 16);
        let mut assembled = None;
        for dg in wire_frame {
            if let Some(f) = receiver.on_shard_bytes(dg.clone(), now).expect("warmup recv") {
                assembled = Some(f);
            }
        }
        assert!(assembled.is_some(), "warmup frame must assemble");
    }

    let shards_per_frame = frames_wire[16].len();
    let t_start = Instant::now();
    for (i, wire_frame) in frames_wire.into_iter().skip(16).enumerate() {
        let now = t0 + Duration::from_millis((i as u64 + 16) * 16);
        let mut assembled = None;
        for dg in wire_frame {
            if let Some(f) = receiver
                .on_shard_bytes(black_box(dg), now)
                .expect("bench recv")
            {
                assembled = Some(f);
            }
        }
        black_box(assembled.expect("bench frame must assemble"));
    }
    let elapsed = t_start.elapsed();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / (iters as f64);
    let mb_s = (payload_len as f64 * iters as f64) / (1024.0 * 1024.0) / elapsed.as_secs_f64();

    BenchRow {
        name,
        iterations: iters,
        us_per_op,
        throughput_mb_s: Some(mb_s),
        unit: "us/frame",
        notes: format!(
            "{}KB {}, shards_in={shards_per_frame}, dropped/blk={drop_per_block}",
            payload_len / 1024,
            if is_keyframe { "IDR" } else { "P" }
        ),
    }
}

fn main() {
    let results = vec![
        // 1. FEC encode / decode (MB/s)
        bench_fec_encode("fec::encode_block (K=16,R=4)", 16, 4, 1050, 4_000),
        bench_fec_encode("fec::encode_block (K=48,R=12)", 48, 12, 1050, 1_000),
        bench_fec_decode("fec::decode_block XOR-1 (K=16,R=4)", 16, 4, 1050, &[0], 4_000),
        bench_fec_decode(
            "fec::decode_block RS-4 (K=16,R=4)",
            16,
            4,
            1050,
            &[0, 1, 2, 3],
            2_000,
        ),
        bench_fec_decode(
            "fec::decode_block RS-4 (K=48,R=12)",
            48,
            12,
            1050,
            &[0, 1, 2, 3],
            1_000,
        ),
        bench_fec_decode(
            "fec::decode_block RS-12 (K=48,R=12)",
            48,
            12,
            1050,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            500,
        ),
        // 2. shard_frame_with_fec (us/frame)
        bench_shard_frame_with_fec("shard_frame_with_fec 16KB P (0% loss)", 16 * 1024, false, 0.0, 4_000),
        bench_shard_frame_with_fec("shard_frame_with_fec 16KB P (3% loss)", 16 * 1024, false, 0.03, 2_000),
        bench_shard_frame_with_fec("shard_frame_with_fec 120KB IDR (3% loss)", 120 * 1024, true, 0.03, 500),
        // 3. TWCC feedback on_feedback_for_epoch with 4096 sent packets & 48 samples (us/fb)
        bench_twcc_on_feedback_for_epoch("on_feedback_for_epoch (4096 sent, tail 48)", 0, 5_000),
        bench_twcc_on_feedback_for_epoch("on_feedback_for_epoch (4096 sent, mid 48)", 2048, 5_000),
        // 4. FrameReassembler / RtcReceiverEngine::on_shard_bytes (us/frame)
        bench_reassembler_on_shard_bytes("on_shard_bytes 16KB P (clean)", 16 * 1024, false, 0.0, 0, 2_000),
        bench_reassembler_on_shard_bytes("on_shard_bytes 16KB P (RS-2 rec)", 16 * 1024, false, 0.03, 2, 1_000),
        bench_reassembler_on_shard_bytes("on_shard_bytes 120KB IDR (RS-2/blk)", 120 * 1024, true, 0.03, 2, 300),
    ];

    println!("=== Vela-RTC Hot-Path Benchmark (Wave 0 Baseline) ===");
    println!(
        "{:<42} {:>10} {:>12} {:>12}  Details",
        "Benchmark", "Iters", "Latency", "Throughput"
    );
    println!("{}", "-".repeat(108));
    for row in &results {
        let lat = format!("{:.2} {}", row.us_per_op, row.unit);
        let tp = row
            .throughput_mb_s
            .map_or_else(|| "-".to_string(), |v| format!("{v:.1} MB/s"));
        println!(
            "{:<42} {:>10} {:>12} {:>12}  {}",
            row.name, row.iterations, lat, tp, row.notes
        );
    }

    let summary = BenchSummary {
        benchmark: "vela_transport_hotpath_bench",
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        results,
    };
    println!("\n--- JSON ---");
    println!(
        "{}",
        serde_json::to_string_pretty(&summary).expect("serialize benchmark json")
    );
}
