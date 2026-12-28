use std::time::{Duration, Instant};

use bytes::Bytes;
use criterion::{BenchmarkId, Criterion, Throughput, black_box, criterion_group, criterion_main};
use vela_protocol::{VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader, VideoShardHeader};
use vela_transport::rtc::{
    FrameReassembler, RtcRoutingPolicy, RtcSenderEngine, shard_frame_with_fec,
};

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

fn make_header(frame_id: u32, is_keyframe: bool) -> VideoFrameHeader {
    VideoFrameHeader {
        gop_id: 1,
        frame_id,
        pts_us: u64::from(frame_id) * 16_667,
        width: 2560,
        height: 1600,
        codec: VideoCodec::Hevc,
        flags: if is_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
    }
}

fn bench_rtc_hot_paths(c: &mut Criterion) {
    let cases: &[(&str, usize, bool, f64)] = &[
        ("pframe_64kb_0pct", 64 * 1024, false, 0.0),
        ("pframe_64kb_5pct", 64 * 1024, false, 0.05),
        ("keyframe_250kb_0pct", 250 * 1024, true, 0.0),
        ("keyframe_250kb_5pct", 250 * 1024, true, 0.05),
    ];

    let mut shard_group = c.benchmark_group("rtc_shard_frame_with_fec");
    for &(name, size, is_keyframe, loss) in cases {
        let hdr = make_header(1, is_keyframe);
        let payload = deterministic_payload(size, size as u64 ^ 0xA5A5);
        shard_group.throughput(Throughput::Bytes(size as u64));
        shard_group.bench_with_input(BenchmarkId::from_parameter(name), &payload, |b, data| {
            b.iter(|| {
                let shards = shard_frame_with_fec(black_box(&hdr), black_box(data), loss)
                    .expect("sharding succeeds");
                black_box(shards);
            });
        });
    }
    shard_group.finish();

    let mut poll_group = c.benchmark_group("rtc_sender_poll_next_datagram");
    for &(name, size, is_keyframe, loss) in cases {
        let payload = deterministic_payload(size, size as u64 ^ 0x5A5A);
        poll_group.throughput(Throughput::Bytes(size as u64));
        poll_group.bench_with_input(BenchmarkId::from_parameter(name), &payload, |b, data| {
            let t0 = Instant::now();
            let mut sender = RtcSenderEngine::new(
                200_000,
                200_000,
                120,
                RtcRoutingPolicy::ForceRtcIfNegotiated,
                t0,
            );
            sender.set_observed_loss_rate(loss);
            let mut frame_id = 1u32;
            let mut now = t0;
            b.iter(|| {
                let hdr = make_header(frame_id, is_keyframe);
                frame_id = frame_id.wrapping_add(1);
                sender
                    .enqueue_video_frame(black_box(&hdr), black_box(data), now)
                    .expect("enqueue succeeds");
                let mut sent = 0usize;
                while let Some(dgram) = sender.poll_next_datagram(now).expect("poll succeeds") {
                    sent += dgram.len();
                    black_box(dgram);
                    now += Duration::from_millis(1);
                }
                black_box(sent);
            });
        });
    }
    poll_group.finish();

    let mut rx_group = c.benchmark_group("rtc_reassembler_on_shard");
    for &(name, size, is_keyframe, loss) in cases {
        let payload = deterministic_payload(size, size as u64 ^ 0x1234);
        let hdr = make_header(1, is_keyframe);
        let prepared = shard_frame_with_fec(&hdr, &payload, loss).expect("sharding succeeds");
        let wire_datagrams: Vec<Bytes> = prepared
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                s.encode_for_tx(idx as u32 + 1, idx as u32 * 50, false)
                    .expect("encode succeeds")
            })
            .collect();
        // For 5% loss cases, drop every 20th shard (5%) so FEC recovery exercises the lossy path.
        let filtered_datagrams: Vec<Bytes> = if loss > 0.0 {
            wire_datagrams
                .into_iter()
                .enumerate()
                .filter(|(idx, _)| idx % 20 != 0)
                .map(|(_, d)| d)
                .collect()
        } else {
            wire_datagrams
        };
        let decoded_shards: Vec<(VideoShardHeader, Bytes)> = filtered_datagrams
            .iter()
            .map(|d| {
                let (sh, body) =
                    VideoShardHeader::decode_datagram(d).expect("decode_datagram succeeds");
                let offset = d.len() - body.len();
                (sh, d.slice(offset..))
            })
            .collect();

        rx_group.throughput(Throughput::Bytes(size as u64));
        rx_group.bench_with_input(
            BenchmarkId::from_parameter(name),
            &decoded_shards,
            |b, shards| {
                let mut rx = FrameReassembler::new();
                let mut now = Instant::now();
                let mut frame_id = 1u32;
                let mut seq = 1u32;
                b.iter(|| {
                    let mut assembled = None;
                    for (sh, body) in shards {
                        let mut sh = *sh;
                        sh.frame_id = frame_id;
                        sh.transport_seq = seq;
                        seq = seq.wrapping_add(1);
                        if let Some(frame) = rx
                            .on_shard(sh, body.clone(), now, seq * 50)
                            .expect("on_shard succeeds")
                        {
                            assembled = Some(frame);
                        }
                        now += Duration::from_micros(50);
                    }
                    frame_id = frame_id.wrapping_add(1);
                    let frame = assembled.expect("frame must reassemble");
                    black_box(frame);
                });
            },
        );
    }
    rx_group.finish();
}

criterion_group!(benches, bench_rtc_hot_paths);
criterion_main!(benches);
