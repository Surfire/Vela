use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use vela_protocol::{VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader, VideoShardHeader};
use vela_transport::rtc::{
    FrameReassembler, RtcRoutingPolicy, RtcSenderEngine, shard_frame_with_fec,
};

struct CountingAllocator;

thread_local! {
    static COUNTING_ENABLED: Cell<bool> = const { Cell::new(false) };
    // A successful realloc moves or resizes one block without changing this count.
    static LIVE_BLOCKS: Cell<isize> = const { Cell::new(0) };
    static ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
    static ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        COUNTING_ENABLED.with(|enabled| {
            if enabled.get() {
                LIVE_BLOCKS.set(LIVE_BLOCKS.get() + 1);
                ALLOC_COUNT.with(|c| c.set(c.get() + 1));
                ALLOC_BYTES.with(|b| b.set(b.get() + layout.size()));
            }
        });
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING_ENABLED.get() {
            LIVE_BLOCKS.set(LIVE_BLOCKS.get() - 1);
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        COUNTING_ENABLED.with(|enabled| {
            if enabled.get() {
                LIVE_BLOCKS.set(LIVE_BLOCKS.get() + 1);
                ALLOC_COUNT.with(|c| c.set(c.get() + 1));
                ALLOC_BYTES.with(|b| b.set(b.get() + layout.size()));
            }
        });
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        COUNTING_ENABLED.with(|enabled| {
            if enabled.get() {
                ALLOC_COUNT.with(|c| c.set(c.get() + 1));
                ALLOC_BYTES.with(|b| b.set(b.get() + new_size));
            }
        });
        out
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[derive(Debug, Clone, Copy)]
struct AllocStats {
    allocs: usize,
    bytes: usize,
}

fn measure_allocs<T>(f: impl FnOnce() -> T) -> (T, AllocStats) {
    ALLOC_COUNT.with(|c| c.set(0));
    ALLOC_BYTES.with(|b| b.set(0));
    COUNTING_ENABLED.with(|e| e.set(true));
    let out = f();
    COUNTING_ENABLED.with(|e| e.set(false));
    let stats = AllocStats {
        allocs: ALLOC_COUNT.with(Cell::get),
        bytes: ALLOC_BYTES.with(Cell::get),
    };
    (out, stats)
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

#[test]
fn rtc_allocation_budget_clean_and_lossy_paths() {
    struct BudgetCase {
        name: &'static str,
        size: usize,
        is_keyframe: bool,
        loss: f64,
        max_shard_allocs: usize,
        max_poll_allocs: usize,
        max_rx_allocs: usize,
    }

    // Upper bounds enforce >= 70% reduction on clean (r == 0) paths and >= 50% reduction on
    // 5% loss FEC paths relative to baseline (223 / 276 / 817 / 1031 total allocs per frame).
    let cases = [
        BudgetCase {
            name: "pframe_64kb_0pct",
            size: 64 * 1024,
            is_keyframe: false,
            loss: 0.0,
            max_shard_allocs: 12,
            max_poll_allocs: 16,
            max_rx_allocs: 12,
        },
        BudgetCase {
            name: "pframe_64kb_5pct",
            size: 64 * 1024,
            is_keyframe: false,
            loss: 0.05,
            max_shard_allocs: 42,
            max_poll_allocs: 20,
            max_rx_allocs: 28,
        },
        BudgetCase {
            name: "keyframe_250kb_0pct",
            size: 250 * 1024,
            is_keyframe: true,
            loss: 0.0,
            max_shard_allocs: 24,
            max_poll_allocs: 48,
            max_rx_allocs: 22,
        },
        BudgetCase {
            name: "keyframe_250kb_5pct",
            size: 250 * 1024,
            is_keyframe: true,
            loss: 0.05,
            max_shard_allocs: 140,
            max_poll_allocs: 60,
            max_rx_allocs: 70,
        },
    ];

    for case in &cases {
        let hdr = make_header(1, case.is_keyframe);
        let payload = deterministic_payload(case.size, case.size as u64 ^ 0xBEEF);

        // 1. Sharding
        let (shards, shard_stats) =
            measure_allocs(|| shard_frame_with_fec(&hdr, &payload, case.loss).unwrap());

        // 2. Sender enqueue + poll_next_datagram (warm engine after 1 warmup frame)
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            200_000,
            200_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_observed_loss_rate(case.loss);
        let mut now = t0;
        let warmup_hdr = make_header(1, case.is_keyframe);
        sender
            .enqueue_video_frame(&warmup_hdr, &payload, now)
            .unwrap();
        while let Some(d) = sender.poll_next_datagram(now).unwrap() {
            drop(d);
            now += Duration::from_millis(1);
        }
        let next_hdr = make_header(2, case.is_keyframe);
        sender
            .enqueue_video_frame(&next_hdr, &payload, now)
            .unwrap();
        let (tx_count, poll_stats) = measure_allocs(|| {
            let mut count = 0usize;
            while let Some(d) = sender.poll_next_datagram(now).unwrap() {
                count += 1;
                drop(d);
                now += Duration::from_millis(1);
            }
            count
        });

        // 3. Receiver on_shard (warm reassembler after 1 warmup frame)
        let wire_datagrams: Vec<Bytes> = shards
            .iter()
            .enumerate()
            .map(|(i, s)| s.encode_for_tx(i as u32 + 1, i as u32 * 50, false).unwrap())
            .collect();
        let rx_inputs: Vec<(VideoShardHeader, Bytes)> = wire_datagrams
            .iter()
            .enumerate()
            .filter(|(i, _)| case.loss == 0.0 || i % 20 != 0)
            .map(|(_, d)| {
                let (sh, body) = VideoShardHeader::decode_datagram(d).unwrap();
                let off = d.len() - body.len();
                (sh, d.slice(off..))
            })
            .collect();

        let mut rx = FrameReassembler::new();
        let mut rx_now = Instant::now();
        let mut seq = 1u32;
        for (sh, body) in &rx_inputs {
            let mut sh = *sh;
            sh.frame_id = 1;
            sh.transport_seq = seq;
            seq += 1;
            let _ = rx.on_shard(sh, body.clone(), rx_now, seq * 50).unwrap();
            rx_now += Duration::from_micros(50);
        }
        let (assembled, rx_stats) = measure_allocs(|| {
            let mut out = None;
            for (sh, body) in &rx_inputs {
                let mut sh = *sh;
                sh.frame_id = 2;
                sh.transport_seq = seq;
                seq += 1;
                if let Some(frame) = rx.on_shard(sh, body.clone(), rx_now, seq * 50).unwrap() {
                    out = Some(frame);
                }
                rx_now += Duration::from_micros(50);
            }
            out
        });
        assert!(assembled.is_some());
        assert_eq!(assembled.unwrap().payload.as_ref(), payload.as_slice());

        eprintln!(
            "[{}] shards={} tx_dgrams={tx_count} | shard_frame: {} allocs ({} B) | poll_next_datagram: {} allocs ({} B) | rx_on_shard: {} allocs ({} B) | total: {} allocs ({} B)",
            case.name,
            shards.len(),
            shard_stats.allocs,
            shard_stats.bytes,
            poll_stats.allocs,
            poll_stats.bytes,
            rx_stats.allocs,
            rx_stats.bytes,
            shard_stats.allocs + poll_stats.allocs + rx_stats.allocs,
            shard_stats.bytes + poll_stats.bytes + rx_stats.bytes,
        );

        assert!(
            shard_stats.allocs <= case.max_shard_allocs,
            "[{}] shard_frame_with_fec allocs {} exceeded budget {}",
            case.name,
            shard_stats.allocs,
            case.max_shard_allocs
        );
        assert!(
            poll_stats.allocs <= case.max_poll_allocs,
            "[{}] poll_next_datagram allocs {} exceeded budget {}",
            case.name,
            poll_stats.allocs,
            case.max_poll_allocs
        );
        assert!(
            rx_stats.allocs <= case.max_rx_allocs,
            "[{}] FrameReassembler::on_shard allocs {} exceeded budget {}",
            case.name,
            rx_stats.allocs,
            case.max_rx_allocs
        );
    }
}

#[test]
fn stream_sessions_avoid_wire_slab_and_inflight_datagrams_survive_reuse() {
    let mut now = Instant::now();
    let (mut sender, startup) = measure_allocs(|| {
        RtcSenderEngine::new(
            100_000,
            100_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            now,
        )
    });
    assert!(
        startup.bytes < 64 * 1024,
        "stream-only sessions must not preallocate a 64 KiB datagram slab: {startup:?}"
    );
    sender.set_peer_capabilities(1, 1080, 0x03, true);
    sender.evaluate_mode(now, Duration::from_millis(60), 0.0, Some(1200));
    let payload = deterministic_payload(192 * 1024, 0xBEEF);
    let hdr = make_header(1, true);
    sender.enqueue_video_frame(&hdr, &payload, now).unwrap();
    // Keep every datagram live past several slab refills and sender teardown, as a
    // backpressured QUIC socket can do. Reassemble from those bytes only afterwards.
    let mut held = Vec::new();
    while let Some(d) = sender.poll_next_datagram(now).unwrap() {
        held.push(d);
        now += Duration::from_millis(1);
    }
    drop(sender);
    let mut rx = FrameReassembler::new();
    let mut frame = None;
    for d in held {
        let (header, _) = VideoShardHeader::decode_datagram(&d).unwrap();
        let body = d.slice(VideoShardHeader::WIRE_LEN..);
        frame = rx.on_shard(header, body, now, header.send_ts_us).unwrap();
    }
    assert_eq!(frame.expect("complete frame").payload.as_ref(), payload);
}

#[test]
fn encode_for_tx_into_reuses_slab_with_zero_allocations() {
    let hdr = make_header(1, false);
    let payload = deterministic_payload(64 * 1024, 0xCAFE);
    let shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
    let mut slab = BytesMut::with_capacity(64 * 1024);

    // One-time warmup promotes BytesMut from inline Vec mode to refcounted Shared mode.
    let warmup = shards[0]
        .encode_for_tx_into(0, 0, false, &mut slab)
        .unwrap();
    drop(warmup);

    // Encode 2 full 64 KB frames (128 datagrams > 64 KB slab capacity), forcing multiple
    // in-place slab reclaims via `slab.reserve(64 * 1024)` with strictly 0 heap allocations.
    let (encoded_count, stats) = measure_allocs(|| {
        let mut count = 0usize;
        for round in 0..2u32 {
            for (i, shard) in shards.iter().enumerate() {
                if slab.capacity() < vela_protocol::RTC_MAX_DATAGRAM_BYTES {
                    slab.reserve(64 * 1024);
                }
                let wire = shard
                    .encode_for_tx_into(
                        round * 1000 + i as u32 + 1,
                        i as u32 * 100,
                        false,
                        &mut slab,
                    )
                    .unwrap();
                count += 1;
                drop(wire);
            }
        }
        count
    });

    assert_eq!(encoded_count, shards.len() * 2);
    assert_eq!(
        stats.allocs, 0,
        "encode_for_tx_into must perform 0 heap allocations across slab reclaims when previous wire Bytes are dropped"
    );
}

#[test]
fn poll_feedback_retains_twcc_buf_without_reallocation() {
    let hdr = make_header(1, false);
    let payload = deterministic_payload(8 * 1024, 0xFACE);
    let shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
    let mut rx = FrameReassembler::new();
    let t0 = Instant::now();
    let rtt = Duration::from_millis(20);
    let mut seq = 1u32;

    // Warm up one feedback cycle.
    for (i, s) in shards.iter().enumerate() {
        let mut sh = s.header;
        sh.frame_id = 1;
        sh.transport_seq = seq;
        seq += 1;
        let _ = rx
            .on_shard(
                sh,
                s.payload.clone(),
                t0 + Duration::from_micros(i as u64 * 50),
                seq * 50,
            )
            .unwrap();
    }
    let fb1 = rx
        .poll_feedback(t0 + Duration::from_millis(20), rtt)
        .expect("first feedback due");
    assert!(!fb1.twcc_samples.is_empty());

    // Subsequent cycle: feeding shards should NOT reallocate twcc_buf, and poll_feedback only
    // allocates the returned Vec<TwccArrivalSample> (1 allocation).
    let t2 = t0 + Duration::from_millis(50);
    for (i, s) in shards.iter().enumerate() {
        let mut sh = s.header;
        sh.frame_id = 2;
        sh.transport_seq = seq;
        seq += 1;
        let _ = rx
            .on_shard(
                sh,
                s.payload.clone(),
                t2 + Duration::from_micros(i as u64 * 50),
                seq * 50,
            )
            .unwrap();
    }
    let (fb2, fb_stats) = measure_allocs(|| rx.poll_feedback(t2 + Duration::from_millis(20), rtt));
    let fb2 = fb2.expect("second feedback due");
    assert_eq!(fb2.twcc_samples.len(), shards.len());
    assert!(
        fb_stats.allocs <= 2,
        "poll_feedback should not reallocate twcc_buf across cycles (got {} allocs)",
        fb_stats.allocs
    );
}

// Exercise real Stream-per-Frame cancellation on one runtime thread. Count live allocation
// growth, not RSS: the OS and allocator may retain freed pages between bursts.
#[tokio::test(flavor = "current_thread")]
async fn obsolete_gop_delivery_waiters_do_not_accumulate_until_disconnect() {
    use std::net::Ipv4Addr;
    use vela_protocol::ControlMessage;
    use vela_transport::{ReceivedMedia, VelaServer, connect_race};

    tokio::time::timeout(Duration::from_secs(20), async {
        let server = VelaServer::bind((Ipv4Addr::LOCALHOST, 0).into(), None).unwrap();
        let connect = async {
            let (client, _, _) = connect_race(
                &[server.local_addr().unwrap()],
                Some(&server.fingerprint_hex()),
                Duration::from_secs(3),
            )
            .await
            .unwrap();
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();
            client
        };
        let (sender, client) = tokio::join!(server.accept(), connect);
        let sender = sender.unwrap();
        let (tx, mut rx) = tokio::sync::watch::channel(0);
        let reader = tokio::spawn(async move {
            while let Ok(ReceivedMedia::Video { header, .. }) = client.recv_media().await {
                if header.is_keyframe() && tx.send(header.gop_id).is_err() {
                    break;
                }
            }
        });
        let send = async |gop_id, frame_id| {
            let header = VideoFrameHeader {
                gop_id,
                ..make_header(frame_id, frame_id == 0)
            };
            sender
                .send_video_frame(header, Bytes::from_static(b"video"))
                .await
                .unwrap();
        };
        let mut gop = 1;
        // Warm the same connection, then supersede 4096 P frames in short bursts.
        for (groups, measure) in [(128, false), (512, true)] {
            if measure {
                LIVE_BLOCKS.set(0);
                COUNTING_ENABLED.set(true);
            }
            for _ in 0..groups {
                send(gop, 0).await;
                for id in 1..=8 {
                    send(gop, id).await;
                }
                // Poll the writers so FIN is queued and the peer ACK is still pending.
                tokio::task::yield_now().await;
                gop += 1;
            }
            send(gop, 0).await;
            rx.wait_for(|id| *id == gop).await.unwrap();
            gop += 1;
        }
        COUNTING_ENABLED.set(false);
        let retained = LIVE_BLOCKS.get();
        eprintln!("retained blocks after 4096 obsolete frames: {retained}");
        // Allow bounded outstanding streams and channel blocks, never one per cancellation.
        assert!(
            retained < 512,
            "obsolete delivery waiters retained {retained} blocks"
        );
        reader.abort();
    })
    .await
    .expect("new IDRs must still be delivered after repeated GOP changes");
}
