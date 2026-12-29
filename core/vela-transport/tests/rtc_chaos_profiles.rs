//! Deterministic 4-profile Vela-RTC chaos simulation & real loopback QUIC (`quinn`) E2E tests.
//!
//! Profiles verified:
//! - Profile A: LAN 120fps (`2ms` RTT, `0%` loss) — router stays `StreamPerFrame` (0% FEC tax) and
//!   `VelaRtc` produces strictly `R == 0` parity, `>= 118/120` FPS, `0` freezes `>200ms`.
//! - Profile B: Domestic 5G (`60ms ± 20ms` jitter + periodic 5G radio spikes, `0.5%` loss) —
//!   `>= 58/60` FPS, `0` freezes `>200ms`, zero IDR storms, zero GCC bitrate collapse.
//! - Profile C: Cross-region WAN (`150ms` RTT, `1%` loss) — `>= 55/60` FPS, `>= 95%` 0-RTT FEC
//!   recovery rate, freezes `>200ms <= 1`, all datagrams `<= 1080 B`.
//! - Profile D: Extreme WAN (`240ms` RTT, `3%` loss) — `>= 52/60` FPS, `>= 95%` combined FEC+NACK
//!   recovery, low freeze count, no IDR storm, healthy GCC bitrate, all datagrams `<= 1080 B`.
//!
//! Loopback QUIC E2E tests (on ephemeral `127.0.0.1:0`, never touching `:47890`):
//! - Legacy peer (no `RtcMediaCapabilities`) remains pinned to `StreamPerFrame`.
//! - Negotiated peer over a real WAN UDP proxy auto-switches to `VelaRtc`, exchanges encrypted
//!   `0x17`/`0x18` QUIC datagrams (`<= 1080 B` inside `1200 B` RFC 9000 floor), delivers frames
//!   through `VelaSession::recv_media()`, and survives `rebind_network()` roaming.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use vela_protocol::{
    ControlMessage, QUIC_RFC9000_MIN_UDP_PAYLOAD, RTC_FEC_RS_GF256, RTC_FEC_XOR,
    RTC_MAX_DATAGRAM_BYTES, RTC_PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME, VideoCodec,
    VideoFeedbackDatagram, VideoFrameHeader, VideoShardHeader,
};
use vela_transport::abr::{AbrController, TransportStatsSample};
use vela_transport::rtc::{
    AdaptiveVideoRouter, RtcReceiverEngine, RtcRoutingPolicy, RtcSenderEngine, VideoTransportMode,
};
use vela_transport::{ReceivedMedia, VelaServer, connect_race};

/// Deterministic SplitMix64 PRNG for 100% reproducible loss, jitter, and payload patterns.
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

#[derive(Clone, Copy)]
struct ChaosProfileConfig {
    name: &'static str,
    fps: u32,
    warmup_secs: f64,
    measure_secs: f64,
    base_rtt_ms: u64,
    jitter_one_way_ms: f64,
    radio_spike_interval_ms: Option<u64>,
    radio_spike_ms: u64,
    forward_loss_rate: f64,
    reverse_loss_rate: f64,
    idr_bytes: usize,
    p_frame_bytes: usize,
    gop_frames: u32,
    seed: u64,
}

#[derive(Debug, Clone)]
struct ChaosProfileReport {
    frames_sent_measured: u64,
    frames_delivered_measured: u64,
    delivered_fps: f64,
    frame_drop_pct: f64,
    frames_with_data_loss: u64,
    fec_0rtt_recovered: u64,
    nack_recovered: u64,
    fec_0rtt_recovery_rate: f64,
    combined_recovery_rate: f64,
    freezes_gt_200ms: u64,
    idr_triggers: u64,
    fec_overhead_pct: f64,
    parity_shards_measured: u64,
    gcc_min_kbps: u32,
    gcc_final_kbps: u32,
    max_wire_bytes: usize,
}

#[derive(Eq, PartialEq)]
struct InFlightPacket {
    deliver_at: Instant,
    order_seq: u64,
    bytes: Bytes,
}

impl Ord for InFlightPacket {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deliver_at
            .cmp(&other.deliver_at)
            .then_with(|| self.order_seq.cmp(&other.order_seq))
    }
}

impl PartialOrd for InFlightPacket {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn build_frame_payload(gop_id: u32, frame_id: u32, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut rng =
        SplitMix64::new((u64::from(gop_id) << 32) ^ u64::from(frame_id) ^ 0xA5A5_5A5A_1234_5678);
    let (chunks, rem) = out.as_chunks_mut::<8>();
    for chunk in chunks {
        *chunk = rng.next_u64().to_le_bytes();
    }
    let tail = rng.next_u64().to_le_bytes();
    rem.copy_from_slice(&tail[..rem.len()]);
    out
}

fn run_chaos_profile(cfg: ChaosProfileConfig) -> ChaosProfileReport {
    let t0 = Instant::now();
    let warmup_end = t0 + Duration::from_secs_f64(cfg.warmup_secs);
    let sim_end = warmup_end + Duration::from_secs_f64(cfg.measure_secs);
    let drain_end = sim_end + Duration::from_millis(cfg.base_rtt_ms.saturating_mul(2).max(200));
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(cfg.fps));
    let rtt = Duration::from_millis(cfg.base_rtt_ms);
    let base_owd_us = (cfg.base_rtt_ms * 1000) / 2;

    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        cfg.fps.min(120) as u8,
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
        sender.evaluate_mode(t0, rtt, cfg.forward_loss_rate, Some(1150)),
        VideoTransportMode::VelaRtc
    );

    let mut receiver = RtcReceiverEngine::new(t0);
    let mut rng = SplitMix64::new(cfg.seed);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut wire_order = 0u64;
    let mut last_fwd_deliver = t0;
    let mut next_spike_at = cfg
        .radio_spike_interval_ms
        .map(|iv| t0 + Duration::from_millis(iv));
    let mut active_stall_until = t0;

    let mut now = t0;
    let mut next_frame_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);

    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut force_next_idr = true;

    let mut sent_payloads: HashMap<(u32, u32), (VideoFrameHeader, Vec<u8>)> = HashMap::new();
    let mut measured_sent_keys: HashSet<(u32, u32)> = HashSet::new();
    let mut measured_data_loss_keys: HashSet<(u32, u32)> = HashSet::new();
    let mut delivered_keys: HashSet<(u32, u32)> = HashSet::new();

    let mut fec_0rtt_recovered = 0u64;
    let mut nack_recovered = 0u64;
    let mut idr_triggers = 0u64;
    let mut freezes_gt_200ms = 0u64;
    let mut last_measured_delivery: Option<Instant> = None;
    let mut gcc_min_kbps = 20_000u32;
    let mut gcc_final_kbps = 20_000u32;
    let mut max_wire_bytes = 0usize;

    let mut warmup_snapshot_taken = false;
    let mut warmup_shards = 0u64;
    let mut warmup_parity = 0u64;

    loop {
        let mut made_progress = false;
        if !warmup_snapshot_taken && now >= warmup_end {
            let tel = sender.telemetry();
            warmup_shards = tel.shards_enqueued;
            warmup_parity = tel.parity_shards_enqueued;
            warmup_snapshot_taken = true;
        }

        // 1. Produce scheduled video frames up to `sim_end`.
        while next_frame_at <= now && next_frame_at < sim_end {
            made_progress = true;
            let is_idr = force_next_idr || frames_in_gop >= cfg.gop_frames;
            if is_idr && frame_id > 0 {
                gop_id = gop_id.wrapping_add(1);
                frames_in_gop = 0;
            }
            force_next_idr = false;

            let payload_len = if is_idr {
                cfg.idr_bytes
            } else {
                cfg.p_frame_bytes
            };
            let header = VideoFrameHeader {
                gop_id,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = build_frame_payload(gop_id, frame_id, payload_len);
            let needs_idr = sender
                .enqueue_video_frame(&header, &payload, now)
                .expect("enqueue_video_frame");
            if needs_idr {
                if now >= warmup_end {
                    idr_triggers += 1;
                }
                force_next_idr = true;
            }

            let key = (gop_id, frame_id);
            sent_payloads.insert(key, (header, payload));
            if now >= warmup_end {
                measured_sent_keys.insert(key);
            }

            frame_id = frame_id.wrapping_add(1);
            frames_in_gop += 1;
            next_frame_at += frame_interval;
        }

        // 2. Drain paced sender datagrams (`0x17`) ready at `now`.
        while let Some(dgram) = sender.poll_next_datagram(now).expect("poll_next_datagram") {
            made_progress = true;
            max_wire_bytes = max_wire_bytes.max(dgram.len());
            assert!(
                dgram.len() <= RTC_MAX_DATAGRAM_BYTES,
                "wire shard {} exceeded {} B cap",
                dgram.len(),
                RTC_MAX_DATAGRAM_BYTES
            );

            let (hdr, _) = VideoShardHeader::decode_datagram(&dgram).expect("valid wire shard");
            let drop_pkt = rng.next_f64() < cfg.forward_loss_rate;
            if drop_pkt {
                let key = (hdr.gop_id, hdr.frame_id);
                if measured_sent_keys.contains(&key) && !hdr.is_parity() && !hdr.is_retransmit() {
                    measured_data_loss_keys.insert(key);
                }
                continue;
            }

            // Realistic wireless / WAN one-way delay + bounded jitter + periodic 5G radio stall.
            let elapsed_s = now.saturating_duration_since(t0).as_secs_f64();
            let slow_wave_ms = if cfg.jitter_one_way_ms > 0.0 {
                (elapsed_s * 5.0).sin() * (cfg.jitter_one_way_ms * 0.75)
            } else {
                0.0
            };
            let micro_jitter_ms = if cfg.jitter_one_way_ms > 0.0 {
                (rng.next_f64() * 2.0 - 1.0) * (cfg.jitter_one_way_ms * 0.25).min(2.0)
            } else {
                0.0
            };
            let owd_us =
                (base_owd_us as f64 + (slow_wave_ms + micro_jitter_ms) * 1000.0).max(200.0) as u64;
            let mut deliver_at = now + Duration::from_micros(owd_us);

            if let Some(spike_t) = next_spike_at
                && now >= spike_t
            {
                active_stall_until = deliver_at + Duration::from_millis(cfg.radio_spike_ms);
                next_spike_at = cfg
                    .radio_spike_interval_ms
                    .map(|iv| spike_t + Duration::from_millis(iv));
            }
            if deliver_at < active_stall_until {
                // FIFO burst release after isolated 5G scheduling stall.
                deliver_at = active_stall_until.max(last_fwd_deliver + Duration::from_micros(150));
            }
            last_fwd_deliver = deliver_at;

            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at,
                order_seq: wire_order,
                bytes: dgram,
            }));
        }

        // 3. Deliver arriving forward `0x17` datagrams to receiver.
        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().expect("present").0;
            if let Some(frame) = receiver
                .on_shard_bytes(pkt.bytes, now)
                .expect("receiver on_shard_bytes")
            {
                let key = (frame.header.gop_id, frame.header.frame_id);
                let (expected_hdr, expected_payload) = sent_payloads
                    .get(&key)
                    .expect("reassembled frame must match a sent frame");
                assert_eq!(
                    &frame.header, expected_hdr,
                    "frame header integrity mismatch"
                );
                assert_eq!(
                    frame.payload.as_ref(),
                    expected_payload.as_slice(),
                    "frame payload byte-for-byte integrity mismatch for {key:?}"
                );

                if measured_sent_keys.contains(&key) && delivered_keys.insert(key) {
                    if let Some(prev_t) = last_measured_delivery
                        && now.saturating_duration_since(prev_t) > Duration::from_millis(200)
                    {
                        freezes_gt_200ms += 1;
                    }
                    last_measured_delivery = Some(now);

                    if measured_data_loss_keys.contains(&key) {
                        if frame.recovered_by_nack {
                            nack_recovered += 1;
                        } else if frame.recovered_by_fec {
                            fec_0rtt_recovered += 1;
                        }
                    }
                }
            }

            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("poll_feedback_datagram")
            {
                max_wire_bytes = max_wire_bytes.max(fb.len());
                assert!(fb.len() <= RTC_MAX_DATAGRAM_BYTES);
                if rng.next_f64() >= cfg.reverse_loss_rate {
                    wire_order += 1;
                    rev_q.push(Reverse(InFlightPacket {
                        deliver_at: now + Duration::from_micros(base_owd_us.max(200)),
                        order_seq: wire_order,
                        bytes: fb,
                    }));
                }
            }
        }

        // 4. Periodic receiver feedback timer (`10ms`) for tail-loss NACK / PLI deadlines.
        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("periodic poll_feedback_datagram")
            {
                max_wire_bytes = max_wire_bytes.max(fb.len());
                assert!(fb.len() <= RTC_MAX_DATAGRAM_BYTES);
                if rng.next_f64() >= cfg.reverse_loss_rate {
                    wire_order += 1;
                    rev_q.push(Reverse(InFlightPacket {
                        deliver_at: now + Duration::from_micros(base_owd_us.max(200)),
                        order_seq: wire_order,
                        bytes: fb,
                    }));
                }
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        // 5. Deliver arriving reverse `0x18` feedback datagrams to sender.
        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().expect("present").0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode feedback");
            let act = sender.on_feedback(&fb, now, rtt);
            if now >= warmup_end {
                gcc_min_kbps = gcc_min_kbps.min(act.target_bitrate_kbps);
                gcc_final_kbps = act.target_bitrate_kbps;
            }
        }

        // 6. Advance simulated clock to the exact next event.
        let mut next_event: Option<Instant> = None;
        let mut consider = |t: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(t),
                None => t,
            });
        };
        if next_frame_at < sim_end {
            consider(next_frame_at);
        }
        if let Some(due) = sender.next_send_deadline() {
            consider(due);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if now < drain_end {
            consider(next_fb_poll);
        }

        match next_event {
            Some(t) if t <= drain_end => {
                if t > now {
                    now = t;
                } else if !made_progress {
                    now += Duration::from_micros(100);
                }
            }
            _ => break,
        }
    }

    let tel = sender.telemetry();
    let total_shards_measured = tel.shards_enqueued.saturating_sub(warmup_shards);
    let parity_shards_measured = tel.parity_shards_enqueued.saturating_sub(warmup_parity);
    let data_shards_measured = total_shards_measured.saturating_sub(parity_shards_measured);
    let fec_overhead_pct = if data_shards_measured > 0 {
        (parity_shards_measured as f64 / data_shards_measured as f64) * 100.0
    } else {
        0.0
    };

    let frames_sent_measured = measured_sent_keys.len() as u64;
    let frames_delivered_measured = delivered_keys.len() as u64;
    let delivered_fps = frames_delivered_measured as f64 / cfg.measure_secs;
    let frame_drop_pct = if frames_sent_measured > 0 {
        (frames_sent_measured.saturating_sub(frames_delivered_measured) as f64
            / frames_sent_measured as f64)
            * 100.0
    } else {
        0.0
    };

    let frames_with_data_loss = measured_data_loss_keys.len() as u64;
    let fec_0rtt_recovery_rate = if frames_with_data_loss > 0 {
        fec_0rtt_recovered as f64 / frames_with_data_loss as f64
    } else {
        1.0
    };
    let combined_recovery_rate = if frames_with_data_loss > 0 {
        (fec_0rtt_recovered + nack_recovered) as f64 / frames_with_data_loss as f64
    } else {
        1.0
    };

    let report = ChaosProfileReport {
        frames_sent_measured,
        frames_delivered_measured,
        delivered_fps,
        frame_drop_pct,
        frames_with_data_loss,
        fec_0rtt_recovered,
        nack_recovered,
        fec_0rtt_recovery_rate,
        combined_recovery_rate,
        freezes_gt_200ms,
        idr_triggers,
        fec_overhead_pct,
        parity_shards_measured,
        gcc_min_kbps,
        gcc_final_kbps,
        max_wire_bytes,
    };

    println!(
        "[{}] sent={} delivered={} delivered_fps={:.2}/{} drop_pct={:.2}% loss_frames={} fec_0rtt={}({:.1}%) nack_rec={} combined_rec={:.1}% freezes_gt_200ms={} idr_triggers={} fec_overhead={:.1}% gcc_min={}kbps gcc_final={}kbps max_wire={}B",
        cfg.name,
        report.frames_sent_measured,
        report.frames_delivered_measured,
        report.delivered_fps,
        cfg.fps,
        report.frame_drop_pct,
        report.frames_with_data_loss,
        report.fec_0rtt_recovered,
        report.fec_0rtt_recovery_rate * 100.0,
        report.nack_recovered,
        report.combined_recovery_rate * 100.0,
        report.freezes_gt_200ms,
        report.idr_triggers,
        report.fec_overhead_pct,
        report.gcc_min_kbps,
        report.gcc_final_kbps,
        report.max_wire_bytes,
    );

    report
}

#[test]
fn profile_a_lan_120fps_zero_loss_zero_fec_tax() {
    // 1. Router verification: clean LAN (2ms RTT, 0% loss) stays 100% on StreamPerFrame.
    let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
    router.on_peer_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    let t0 = Instant::now();
    for i in 0..40u64 {
        let mode = router.evaluate(
            t0 + Duration::from_millis(i * 100),
            Duration::from_millis(2),
            0.0,
            Some(1150),
        );
        assert_eq!(mode, VideoTransportMode::StreamPerFrame);
    }
    assert_eq!(router.mode_switches(), 0);

    // 2. Engine verification: VelaRtc on 0% loss produces strictly R == 0 (0% FEC tax).
    let report = run_chaos_profile(ChaosProfileConfig {
        name: "Profile A (LAN 120fps, 2ms, 0%)",
        fps: 120,
        warmup_secs: 0.5,
        measure_secs: 3.0,
        base_rtt_ms: 2,
        jitter_one_way_ms: 0.0,
        radio_spike_interval_ms: None,
        radio_spike_ms: 0,
        forward_loss_rate: 0.0,
        reverse_loss_rate: 0.0,
        idr_bytes: 55_000,
        p_frame_bytes: 10_000,
        gop_frames: 120,
        seed: 0x0A0A_0001,
    });

    assert_eq!(
        report.parity_shards_measured, 0,
        "0% loss must produce R == 0"
    );
    assert_eq!(report.fec_overhead_pct, 0.0);
    assert!(
        report.delivered_fps >= 118.0,
        "Profile A delivered_fps {:.2} < 118.0",
        report.delivered_fps
    );
    assert_eq!(report.freezes_gt_200ms, 0);
    assert!(report.max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES);
}

#[test]
fn profile_b_domestic_5g_60ms_jitter_spikes_0_5pct_loss() {
    let report = run_chaos_profile(ChaosProfileConfig {
        name: "Profile B (5G 60ms±20ms+spikes, 0.5%)",
        fps: 60,
        warmup_secs: 1.0,
        measure_secs: 4.0,
        base_rtt_ms: 60,
        jitter_one_way_ms: 10.0,
        radio_spike_interval_ms: Some(500),
        radio_spike_ms: 50,
        forward_loss_rate: 0.005,
        reverse_loss_rate: 0.005,
        idr_bytes: 55_000,
        p_frame_bytes: 12_000,
        gop_frames: 120,
        seed: 0x0B0B_0002,
    });

    assert!(
        report.delivered_fps >= 58.0,
        "Profile B delivered_fps {:.2} < 58.0",
        report.delivered_fps
    );
    assert_eq!(
        report.freezes_gt_200ms, 0,
        "Profile B must have 0 freezes >200ms"
    );
    assert_eq!(report.idr_triggers, 0, "Profile B must have 0 IDR storms");
    assert!(
        report.gcc_min_kbps >= 15_000,
        "Profile B GCC must not collapse bitrate on 5G spikes: min={}kbps",
        report.gcc_min_kbps
    );
    assert!(report.max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES);
}

#[test]
fn profile_c_cross_region_wan_150ms_1pct_loss() {
    let report = run_chaos_profile(ChaosProfileConfig {
        name: "Profile C (WAN 150ms, 1%)",
        fps: 60,
        warmup_secs: 1.0,
        measure_secs: 4.0,
        base_rtt_ms: 150,
        jitter_one_way_ms: 4.0,
        radio_spike_interval_ms: None,
        radio_spike_ms: 0,
        forward_loss_rate: 0.01,
        reverse_loss_rate: 0.01,
        idr_bytes: 55_000,
        p_frame_bytes: 12_000,
        gop_frames: 120,
        seed: 0x0C0C_0003,
    });

    assert!(
        report.delivered_fps >= 55.0,
        "Profile C delivered_fps {:.2} < 55.0",
        report.delivered_fps
    );
    assert!(
        report.frames_with_data_loss > 0,
        "Profile C must exercise real packet losses"
    );
    assert!(
        report.fec_0rtt_recovery_rate >= 0.95,
        "Profile C 0-RTT FEC recovery {:.1}% < 95%",
        report.fec_0rtt_recovery_rate * 100.0
    );
    assert!(
        report.freezes_gt_200ms <= 1,
        "Profile C freezes >200ms = {} (> 1)",
        report.freezes_gt_200ms
    );
    assert!(report.max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES);
}

#[test]
fn profile_d_extreme_wan_240ms_3pct_loss() {
    let report = run_chaos_profile(ChaosProfileConfig {
        name: "Profile D (Extreme WAN 240ms, 3%)",
        fps: 60,
        warmup_secs: 1.0,
        measure_secs: 4.0,
        base_rtt_ms: 240,
        jitter_one_way_ms: 6.0,
        radio_spike_interval_ms: None,
        radio_spike_ms: 0,
        forward_loss_rate: 0.03,
        reverse_loss_rate: 0.02,
        idr_bytes: 55_000,
        p_frame_bytes: 12_000,
        gop_frames: 120,
        seed: 0x0D0D_0004,
    });

    assert!(
        report.delivered_fps >= 52.0,
        "Profile D delivered_fps {:.2} < 52.0",
        report.delivered_fps
    );
    assert!(
        report.frames_with_data_loss >= 10,
        "Profile D must exercise substantial 3% packet loss"
    );
    assert!(
        report.combined_recovery_rate >= 0.95,
        "Profile D combined FEC+NACK recovery {:.1}% < 95%",
        report.combined_recovery_rate * 100.0
    );
    assert!(
        report.freezes_gt_200ms <= 2,
        "Profile D freezes >200ms = {} (> 2)",
        report.freezes_gt_200ms
    );
    assert!(
        report.idr_triggers <= 1,
        "Profile D must avoid IDR storms: idr_triggers={}",
        report.idr_triggers
    );
    assert!(
        report.gcc_min_kbps >= 12_000,
        "Profile D GCC must stay healthy on 3% flat-delay wireless loss: min={}kbps",
        report.gcc_min_kbps
    );
    assert!(report.max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES);
}

#[test]
fn profile_e_finite_12mbps_tun_burst_25ms_no_collapse() {
    // Part 1: Domestic 5G/TUN (25ms RTT) default Auto routing + AbrController CWND/app-limited guard.
    // Must stay 100% on zero-tax StreamPerFrame, never inflate past 20 Mbps on static desktop,
    // and cap cleanly to <= 0.85 * cwnd_pacing_kbps during a 120Hz scroll burst with zero collapse.
    let t0 = Instant::now();
    let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
    router.on_peer_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    let mut abr = AbrController::with_caps(20_000, 50_000, 120);

    // 1a. 3.0s static desktop over 25ms 5G/TUN (`actual_send_kbps = 250 kbps`, ample initial CWND).
    let mut t = t0;
    for _ in 0..12 {
        t += Duration::from_millis(250);
        assert_eq!(
            router.evaluate(t, Duration::from_millis(25), 0.0, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        let act = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(25),
                sent_packets_delta: 8,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 256 * 1024,
                actual_send_kbps: Some(250),
            },
            false,
        );
        assert_eq!(
            act.target_bitrate_kbps, 20_000,
            "Profile E static desktop must never blindly inflate above 20 Mbps"
        );
    }

    // 1b. Sudden 120Hz scroll burst into a finite 12 Mbps bottleneck (`cwnd ~= 37.5 KB` at 25ms RTT
    //     -> `cwnd_pacing = 12_000 kbps`, `0.85 * 12_000 = 10_200 kbps` leaving 15% mouse headroom).
    let mut stream_min_kbps = u32::MAX;
    let mut stream_max_kbps = 0u32;
    let mut stream_min_fps = u8::MAX;
    for tick in 0..16u32 {
        t += Duration::from_millis(250);
        // Brief (<0.5s) 2% burst loss followed by paced low-loss 25ms 5G stays 100% on zero-tax
        // StreamPerFrame (0 switches).
        let router_loss = if tick < 2 { 0.02 } else { 0.005 };
        assert_eq!(
            router.evaluate(t, Duration::from_millis(25), router_loss, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        let act = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(25),
                sent_packets_delta: 260,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 37_500,
                actual_send_kbps: Some(10_200),
            },
            false,
        );
        stream_min_kbps = stream_min_kbps.min(act.target_bitrate_kbps);
        stream_max_kbps = stream_max_kbps.max(act.target_bitrate_kbps);
        stream_min_fps = stream_min_fps.min(act.target_fps);
    }
    assert_eq!(router.mode_switches(), 0);
    assert!(
        stream_max_kbps <= 10_200,
        "StreamPerFrame ABR must respect 0.85 * cwnd_pacing_kbps (10_200): max={stream_max_kbps}"
    );
    assert!(
        stream_min_kbps >= 8_000 && stream_min_fps >= 60,
        "StreamPerFrame ABR must not collapse on finite 12 Mbps 5G/TUN burst: min={stream_min_kbps}kbps {stream_min_fps}fps"
    );

    // Part 2: Closed-loop VelaRtc (`RtcSenderEngine` + GCC `acked_receive_kbps` + `FramePacer`)
    // over a simulated finite 12 Mbps bottleneck + 64 KiB TUN FIFO tail-drop queue + 25ms RTT,
    // transitioning abruptly from static desktop (2.0s) to a 120Hz scroll burst (4.0s).
    const BOTTLENECK_BPS: f64 = 12_000_000.0;
    const BOTTLENECK_BYTES_PER_SEC: f64 = BOTTLENECK_BPS / 8.0;
    const TUN_QUEUE_CAP_BYTES: usize = 65_536; // 64 KiB TUN tail-drop queue
    const ONE_WAY_PROP: Duration = Duration::from_micros(12_500); // 25ms RTT

    let sim_t0 = Instant::now();
    let static_end = sim_t0 + Duration::from_secs(2);
    let burst_end = static_end + Duration::from_secs(4);
    let drain_end = burst_end + Duration::from_millis(300);
    let rtt = Duration::from_millis(25);

    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        120,
        RtcRoutingPolicy::ForceRtcIfNegotiated,
        sim_t0,
    );
    sender.set_peer_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    assert_eq!(
        sender.evaluate_mode(sim_t0, rtt, 0.0, Some(1150)),
        VideoTransportMode::VelaRtc
    );
    let mut receiver = RtcReceiverEngine::new(sim_t0);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut queue_drain_at = sim_t0;
    let mut wire_order = 0u64;

    let mut now = sim_t0;
    let mut next_frame_at = sim_t0;
    let mut next_fb_poll = sim_t0 + Duration::from_millis(10);
    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut force_next_idr = true;

    let mut sent_payloads: HashMap<(u32, u32), (VideoFrameHeader, Vec<u8>)> = HashMap::new();
    let mut burst_sent = 0u64;
    let mut burst_delivered = 0u64;
    let mut delivered_keys: HashSet<(u32, u32)> = HashSet::new();
    let mut static_peak_kbps = 20_000u32;
    let mut burst_peak_kbps = 0u32;
    let mut burst_min_kbps = u32::MAX;
    let mut burst_final_kbps = 20_000u32;
    let mut burst_min_fps = u8::MAX;
    let mut tun_dropped_dgrams = 0u64;
    let mut total_sent_dgrams = 0u64;
    let mut max_wire_bytes = 0usize;
    let mut switched_to_burst = false;

    loop {
        let mut made_progress = false;

        // 1. Produce frames: 2 fps tiny static desktop -> sudden 120Hz scroll burst at `static_end`.
        if !switched_to_burst && now >= static_end {
            switched_to_burst = true;
            next_frame_at = now;
        }
        while next_frame_at <= now && next_frame_at < burst_end {
            made_progress = true;
            let in_burst = now >= static_end;
            let tel = sender.telemetry();
            let active_fps = if in_burst {
                u32::from(tel.target_fps.max(60))
            } else {
                2
            };
            let is_idr = force_next_idr || frames_in_gop >= 240;
            if is_idr && frame_id > 0 {
                gop_id = gop_id.wrapping_add(1);
                frames_in_gop = 0;
            }
            force_next_idr = false;

            let payload_len = if !in_burst {
                if is_idr { 4_000 } else { 800 }
            } else {
                // Closed-loop hardware encoder following GCC's `target_bitrate_kbps` & `target_fps`.
                let per_frame_bytes = ((u64::from(tel.target_bitrate_kbps) * 1000 / 8)
                    / u64::from(active_fps.max(1))) as usize;
                if is_idr {
                    (per_frame_bytes * 2).clamp(18_000, 48_000)
                } else {
                    per_frame_bytes.clamp(4_000, 24_000)
                }
            };

            let header = VideoFrameHeader {
                gop_id,
                frame_id,
                pts_us: now.saturating_duration_since(sim_t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = build_frame_payload(gop_id, frame_id, payload_len);
            if sender
                .enqueue_video_frame(&header, &payload, now)
                .expect("profile E enqueue")
            {
                force_next_idr = true;
            }
            sent_payloads.insert((gop_id, frame_id), (header, payload));
            if in_burst {
                burst_sent += 1;
            }
            frame_id = frame_id.wrapping_add(1);
            frames_in_gop += 1;
            next_frame_at += Duration::from_secs_f64(1.0 / f64::from(active_fps));
        }

        // 2. Drain paced sender datagrams through the finite 12 Mbps + 64 KiB TUN FIFO queue.
        while let Some(dgram) = sender.poll_next_datagram(now).expect("profile E poll") {
            made_progress = true;
            total_sent_dgrams += 1;
            max_wire_bytes = max_wire_bytes.max(dgram.len());
            assert!(dgram.len() <= RTC_MAX_DATAGRAM_BYTES);

            let queued_secs = queue_drain_at.saturating_duration_since(now).as_secs_f64();
            let queued_bytes = (queued_secs * BOTTLENECK_BYTES_PER_SEC).ceil() as usize;
            if queued_bytes + dgram.len() > TUN_QUEUE_CAP_BYTES {
                tun_dropped_dgrams += 1;
                continue;
            }

            let tx_start = queue_drain_at.max(now);
            let serialize_dur =
                Duration::from_secs_f64((dgram.len() as f64 * 8.0) / BOTTLENECK_BPS);
            queue_drain_at = tx_start + serialize_dur;
            let deliver_at = queue_drain_at + ONE_WAY_PROP;

            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at,
                order_seq: wire_order,
                bytes: dgram,
            }));
        }

        // 3. Deliver arriving datagrams to receiver.
        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().expect("present").0;
            if let Some(frame) = receiver
                .on_shard_bytes(pkt.bytes, now)
                .expect("profile E recv")
            {
                let key = (frame.header.gop_id, frame.header.frame_id);
                let (expected_hdr, expected_payload) =
                    sent_payloads.get(&key).expect("sent frame present");
                assert_eq!(&frame.header, expected_hdr);
                assert_eq!(frame.payload.as_ref(), expected_payload.as_slice());
                if now >= static_end && delivered_keys.insert(key) {
                    burst_delivered += 1;
                }
            }
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("profile E fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
        }

        // 4. Periodic 10ms receiver feedback poll.
        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("profile E periodic fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        // 5. Deliver reverse 0x18 feedback to sender GCC.
        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().expect("present").0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode fb");
            let act = sender.on_feedback(&fb, now, rtt);
            if now < static_end {
                static_peak_kbps = static_peak_kbps.max(act.target_bitrate_kbps);
            } else {
                burst_peak_kbps = burst_peak_kbps.max(act.target_bitrate_kbps);
                burst_min_kbps = burst_min_kbps.min(act.target_bitrate_kbps);
                burst_final_kbps = act.target_bitrate_kbps;
                burst_min_fps = burst_min_fps.min(act.target_fps);
            }
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if !switched_to_burst {
            consider(static_end);
        }
        if next_frame_at < burst_end {
            consider(next_frame_at);
        }
        if let Some(due) = sender.next_send_deadline() {
            consider(due);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if now < drain_end {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= drain_end => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(100);
                }
            }
            _ => break,
        }
    }

    let burst_fps = burst_delivered as f64 / 4.0;
    let tun_drop_pct = if total_sent_dgrams > 0 {
        (tun_dropped_dgrams as f64 / total_sent_dgrams as f64) * 100.0
    } else {
        0.0
    };
    let acked_kbps = sender.gcc().acked_receive_kbps().unwrap_or(0);
    println!(
        "[Profile E (12Mbps + 64KB TUN, 25ms, static->120Hz burst)] burst_sent={burst_sent} burst_delivered={burst_delivered} burst_fps={burst_fps:.1} static_peak={static_peak_kbps}kbps burst_peak={burst_peak_kbps}kbps burst_min={burst_min_kbps}kbps burst_final={burst_final_kbps}kbps min_fps={burst_min_fps} acked={acked_kbps}kbps tun_drop={tun_drop_pct:.2}% max_wire={max_wire_bytes}B"
    );

    assert_eq!(
        static_peak_kbps, 20_000,
        "static desktop must NOT blindly inflate above 20 Mbps before scroll burst"
    );
    assert!(
        burst_peak_kbps <= 20_000,
        "12 Mbps finite bottleneck must NEVER overshoot above 20 Mbps (got peak {burst_peak_kbps} kbps)"
    );
    assert!(
        burst_final_kbps <= 18_500,
        "GCC acked_receive_kbps upper bound must settle target near 12 Mbps bottleneck (<= 1.5x): got {burst_final_kbps} kbps"
    );
    assert!(
        burst_min_kbps >= 5_000,
        "12 Mbps + 64 KB TUN burst must NOT collapse to 2-3 Mbps floor: min={burst_min_kbps} kbps"
    );
    assert!(
        burst_min_fps >= 60,
        "12 Mbps + 64 KB TUN burst must NOT hit 30fps cliff: min_fps={burst_min_fps}"
    );
    assert!(
        burst_fps >= 50.0,
        "Profile E must sustain smooth frame delivery during 120Hz scroll burst: got {burst_fps:.1} fps"
    );
    assert!(
        acked_kbps > 0 && acked_kbps <= 13_000,
        "measured acked_receive_kbps must reflect the real 12 Mbps bottleneck: got {acked_kbps} kbps"
    );
    assert!(max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES);
}

#[tokio::test]
async fn quic_e2e_missing_whole_idr_requests_recovery_before_delivering_any_deltas() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let (accepted, client) = tokio::join!(server.accept(), async {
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
    });
    let host = accepted.unwrap();
    host.recv_control().await.unwrap();
    host.set_peer_rtc_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_RS_GF256,
        true,
    );
    host.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);

    let frame = |gop_id, frame_id, flags| VideoFrameHeader {
        gop_id,
        frame_id,
        pts_us: u64::from(frame_id) * 16_666,
        width: 640,
        height: 360,
        codec: VideoCodec::Hevc,
        flags,
    };
    let data = Bytes::from(build_frame_payload(1, 1, 4000));
    let first = frame(1, 1, VIDEO_FLAG_KEYFRAME);
    host.send_video_frame(first, data.clone()).await.unwrap();
    let next = || tokio::time::timeout(Duration::from_secs(2), client.recv_media());
    assert!(
        matches!(next().await.unwrap().unwrap(), ReceivedMedia::Video {header,..} if header == first)
    );

    // Omit the entire GOP 2 IDR, including all parity. From the viewer's perspective
    // the following P is intact but can never reach its decoder without the IDR.
    host.send_video_frame(frame(2, 3, 0), data.clone())
        .await
        .unwrap();
    tokio::select! {
        early = next() => panic!("viewer stalled or displayed a delta without IDR: {early:?}"),
        _ = async {
            while host.rtc_sender_telemetry().pli_received == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    assert!(
        host.send_video_frame(frame(2, 4, 0), data.clone())
            .await
            .unwrap()
    );
    let recovery = frame(3, 5, VIDEO_FLAG_KEYFRAME);
    host.send_video_frame(recovery, data.clone()).await.unwrap();
    assert!(
        matches!(next().await.unwrap().unwrap(), ReceivedMedia::Video {header,payload} if header == recovery && payload == data)
    );
    assert_eq!(host.rtc_sender_telemetry().pli_received, 1);
}

#[tokio::test]
async fn quic_e2e_legacy_peer_stays_on_stream_per_frame() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let srv_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let total_frames = 20u32;
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept legacy client");
        let _ = sess.recv_control().await.expect("recv ping");
        assert_eq!(
            sess.video_transport_mode(),
            VideoTransportMode::StreamPerFrame
        );

        for fid in 0..total_frames {
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: fid,
                pts_us: u64::from(fid) * 16_666,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = Bytes::from(build_frame_payload(
                1,
                fid,
                if fid == 0 { 16_000 } else { 4_000 },
            ));
            sess.send_video_frame(hdr, payload)
                .await
                .expect("send legacy stream frame");
        }

        assert_eq!(
            sess.video_transport_mode(),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            sess.rtc_sender_telemetry().datagrams_sent,
            0,
            "legacy peer must send 0 vela-rtc datagrams"
        );
        let _ = done_rx.await;
        server.close();
    });

    let (client, _, _) = connect_race(&[srv_addr], Some(&fp), Duration::from_secs(5))
        .await
        .expect("connect legacy client");
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();

    for expected_fid in 0..total_frames {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { header, payload })) => {
                assert_eq!(header.gop_id, 1);
                assert_eq!(header.frame_id, expected_fid);
                let expected = build_frame_payload(
                    1,
                    expected_fid,
                    if expected_fid == 0 { 16_000 } else { 4_000 },
                );
                assert_eq!(payload.as_ref(), expected.as_slice());
            }
            other => panic!("unexpected recv_media for frame {expected_fid}: {other:?}"),
        }
    }
    assert_eq!(
        client.rtc_receiver_stats().total_shards_received,
        0,
        "legacy peer must receive 0 vela-rtc shards"
    );

    let _ = done_tx.send(());
    client.close();
    srv_task.await.unwrap();
}

#[tokio::test]
async fn quic_e2e_negotiated_peer_switches_to_vela_rtc_over_wan_proxy_and_survives_roam() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let srv_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    // Ephemeral loopback UDP WAN proxy (45ms each way = 90ms RTT >= 80ms Rule 1 trigger,
    // supports live client port migration on `rebind_network()`, and audits <= 1200 B UDP floor).
    let front_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = front_sock.local_addr().unwrap();
    let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
        Arc::new(std::sync::Mutex::new(None));
    let max_udp_seen = Arc::new(AtomicUsize::new(0));

    let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

    let one_way = Duration::from_millis(45);
    let front_rx = front_sock.clone();
    let client_slot_w = client_addr_slot.clone();
    let max_udp_c2s = max_udp_seen.clone();
    let c2s_read = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = front_rx.recv_from(&mut buf).await {
            max_udp_c2s.fetch_max(n, Ordering::Relaxed);
            *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
            let _ = c2s_tx.send((Instant::now() + one_way, buf[..n].to_vec()));
        }
    });
    let back_tx = back_sock.clone();
    let c2s_write = tokio::spawn(async move {
        let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        loop {
            if let Some((due, _)) = q.front() {
                let due = *due;
                tokio::select! {
                    biased;
                    msg = c2s_rx.recv() => match msg {
                        Some(item) => q.push_back(item),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        if let Some((_, pkt)) = q.pop_front() {
                            let _ = back_tx.send_to(&pkt, srv_addr).await;
                        }
                    }
                }
            } else {
                match c2s_rx.recv().await {
                    Some(item) => q.push_back(item),
                    None => break,
                }
            }
        }
    });

    let back_rx = back_sock.clone();
    let max_udp_s2c = max_udp_seen.clone();
    let s2c_read = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, _)) = back_rx.recv_from(&mut buf).await {
            max_udp_s2c.fetch_max(n, Ordering::Relaxed);
            let _ = s2c_tx.send((Instant::now() + one_way, buf[..n].to_vec()));
        }
    });
    let front_tx = front_sock.clone();
    let client_slot_r = client_addr_slot.clone();
    let s2c_write = tokio::spawn(async move {
        let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        loop {
            if let Some((due, _)) = q.front() {
                let due = *due;
                tokio::select! {
                    biased;
                    msg = s2c_rx.recv() => match msg {
                        Some(item) => q.push_back(item),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        if let Some((_, pkt)) = q.pop_front() {
                            let dst = *client_slot_r.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(dst) = dst {
                                let _ = front_tx.send_to(&pkt, dst).await;
                            }
                        }
                    }
                }
            } else {
                match s2c_rx.recv().await {
                    Some(item) => q.push_back(item),
                    None => break,
                }
            }
        }
    });

    let warmup_frames = 12u32;
    let gop1_frames = 24u32;
    let gop2_frames = 12u32;
    let (roam_done_tx, roam_done_rx) = tokio::sync::oneshot::channel::<()>();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept negotiated client");
        sess.send_control(&vela_transport::VelaSession::local_rtc_capabilities())
            .await
            .expect("send server rtc capabilities");
        match sess.recv_control().await.expect("recv client rtc caps") {
            ControlMessage::RtcMediaCapabilities {
                version,
                max_datagram_bytes,
                fec_schemes,
                adaptive_enabled,
            } => {
                sess.set_peer_rtc_capabilities(
                    version,
                    max_datagram_bytes,
                    fec_schemes,
                    adaptive_enabled,
                );
            }
            other => panic!("expected RtcMediaCapabilities, got {other:?}"),
        }

        // Sustain >= 80ms WAN RTT for >= 2s (Rule 1) across GOP 1 so Auto switches cleanly
        // from StreamPerFrame into VelaRtc without premature domestic-5G triggering.
        for fid in 0..warmup_frames {
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: fid,
                pts_us: u64::from(fid) * 200_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = Bytes::from(build_frame_payload(
                1,
                fid,
                if fid == 0 { 12_000 } else { 4_000 },
            ));
            sess.send_video_frame(hdr, payload)
                .await
                .expect("send warmup wan frame");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(
            sess.video_transport_mode(),
            VideoTransportMode::VelaRtc,
            "negotiated peer over sustained >= 2s 90ms WAN proxy must auto-switch to VelaRtc"
        );

        // Send GOP 2 actively over VelaRtc datagrams!
        for fid in 0..gop1_frames {
            let hdr = VideoFrameHeader {
                gop_id: 2,
                frame_id: fid,
                pts_us: 2_400_000 + u64::from(fid) * 20_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = Bytes::from(build_frame_payload(
                2,
                fid,
                if fid == 0 { 16_000 } else { 4_000 },
            ));
            sess.send_video_frame(hdr, payload)
                .await
                .expect("send gop2 rtc frame");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Wait for client roam (`rebind_network`) + post-roam Ping over new UDP port.
        let _ = roam_done_rx.await;
        let _ = sess.recv_control().await.expect("recv post-roam ping");

        // Send GOP 3 after roam!
        for fid in 0..gop2_frames {
            let hdr = VideoFrameHeader {
                gop_id: 3,
                frame_id: fid,
                pts_us: 3_000_000 + u64::from(gop1_frames + fid) * 20_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = Bytes::from(build_frame_payload(
                3,
                fid,
                if fid == 0 { 12_000 } else { 4_000 },
            ));
            sess.send_video_frame(hdr, payload)
                .await
                .expect("send gop3 post-roam frame");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let _ = finish_rx.await;
        let tel = sess.rtc_sender_telemetry();
        assert!(tel.datagrams_sent > 0, "expected real 0x17 datagrams sent");
        assert!(
            tel.feedback_received > 0,
            "expected real 0x18 feedback datagrams received"
        );
        assert!(
            sess.latest_rtc_abr_action().is_some(),
            "expected GCC ABR action from real 0x18 feedback"
        );
        server.close();
    });

    let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(5))
        .await
        .expect("connect negotiated client via WAN proxy");
    client
        .send_control(&vela_transport::VelaSession::local_rtc_capabilities())
        .await
        .expect("send client rtc caps");
    match client.recv_control().await.expect("recv server rtc caps") {
        ControlMessage::RtcMediaCapabilities {
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        } => {
            client.set_peer_rtc_capabilities(
                version,
                max_datagram_bytes,
                fec_schemes,
                adaptive_enabled,
            );
        }
        other => panic!("expected RtcMediaCapabilities from server, got {other:?}"),
    }

    // Receive warmup GOP 1 frames (StreamPerFrame -> VelaRtc transition) cleanly.
    for expected_fid in 0..warmup_frames {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { header, payload })) => {
                assert_eq!(header.gop_id, 1);
                assert_eq!(header.frame_id, expected_fid);
                let expected = build_frame_payload(
                    1,
                    expected_fid,
                    if expected_fid == 0 { 12_000 } else { 4_000 },
                );
                assert_eq!(payload.as_ref(), expected.as_slice());
            }
            other => panic!("unexpected recv_media for warmup frame {expected_fid}: {other:?}"),
        }
    }

    // Receive GOP 2 frames cleanly over VelaRtc through unified `VelaSession::recv_media()`.
    for expected_fid in 0..gop1_frames {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { header, payload })) => {
                assert_eq!(header.gop_id, 2);
                assert_eq!(header.frame_id, expected_fid);
                let expected = build_frame_payload(
                    2,
                    expected_fid,
                    if expected_fid == 0 { 16_000 } else { 4_000 },
                );
                assert_eq!(payload.as_ref(), expected.as_slice());
            }
            other => panic!("unexpected recv_media for GOP 2 frame {expected_fid}: {other:?}"),
        }
    }

    let pre_roam_stats = client.rtc_receiver_stats();
    assert!(pre_roam_stats.total_shards_received > 0);
    assert!(pre_roam_stats.total_frames_assembled >= u64::from(gop1_frames));

    // Trigger real UDP socket rebind (Wi-Fi <-> 5G roam simulation) and verify seamless recovery!
    client.rebind_network().await.expect("rebind_network roam");
    let _ = roam_done_tx.send(());
    client
        .send_control(&ControlMessage::Ping { ts_us: 42 })
        .await
        .expect("post-roam ping");

    for expected_fid in 0..gop2_frames {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { header, payload })) => {
                assert_eq!(header.gop_id, 3);
                assert_eq!(header.frame_id, expected_fid);
                let expected = build_frame_payload(
                    3,
                    expected_fid,
                    if expected_fid == 0 { 12_000 } else { 4_000 },
                );
                assert_eq!(payload.as_ref(), expected.as_slice());
            }
            other => {
                panic!("unexpected recv_media for post-roam GOP 3 frame {expected_fid}: {other:?}")
            }
        }
    }

    // Verify RFC 9000 1200 B UDP payload floor was NEVER exceeded on the wire.
    let observed_max_udp = max_udp_seen.load(Ordering::Relaxed);
    assert!(
        observed_max_udp > 0 && observed_max_udp <= usize::from(QUIC_RFC9000_MIN_UDP_PAYLOAD),
        "wire UDP datagram {observed_max_udp} B exceeded RFC 9000 1200 B floor"
    );

    let _ = finish_tx.send(());
    client.close();
    srv_task.await.unwrap();
    c2s_read.abort();
    c2s_write.abort();
    s2c_read.abort();
    s2c_write.abort();
}

#[test]
fn phase2_gate_a_3mbps_shallow_policer_16pkts_30ms_low_loss_and_zero_flap() {
    // Phase 2 Gate A: 3.0 Mbps shallow-buffer Clash TUN / 5G UDP policer (`queue = 16 pkts`,
    // `30ms` RTT, portrait `1056x2240` large IDR + scroll bursts + ingress pacer-backpressure).
    // Verifies: steady-state tail loss < 3%, media goodput >= 2.0 Mbps, 0 mode flaps, <= 1 PLI.
    const BOTTLENECK_BPS: f64 = 3_000_000.0;
    const BOTTLENECK_BYTES_PER_SEC: f64 = BOTTLENECK_BPS / 8.0;
    const SHALLOW_QUEUE_CAP_BYTES: usize = 16 * RTC_MAX_DATAGRAM_BYTES;
    const ONE_WAY_PROP: Duration = Duration::from_millis(15); // 30ms RTT

    let t0 = Instant::now();
    let converge_at = t0 + Duration::from_secs(2);
    let sim_end = t0 + Duration::from_secs(7);
    let drain_end = sim_end + Duration::from_millis(400);
    let rtt = Duration::from_millis(30);

    let mut sender = RtcSenderEngine::new(3_000, 50_000, 120, RtcRoutingPolicy::Auto, t0);
    sender.set_peer_capabilities(
        RTC_PROTOCOL_VERSION,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    // Enter VelaRtc cleanly via sustained 2% HOL loss on 30ms 5G, then stay stably inside VelaRtc.
    assert_eq!(
        sender.evaluate_mode(t0, rtt, 0.025, Some(1150)),
        VideoTransportMode::StreamPerFrame
    );
    let rtc_start = t0 + Duration::from_millis(1_500);
    assert_eq!(
        sender.evaluate_mode(rtc_start, rtt, 0.025, Some(1150)),
        VideoTransportMode::VelaRtc
    );
    let mut receiver = RtcReceiverEngine::new(rtc_start);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut queue_drain_at = rtc_start;
    let mut wire_order = 0u64;

    let mut now = rtc_start;
    let sim_converge = rtc_start + Duration::from_secs(2);
    let sim_stop = rtc_start + Duration::from_secs(7);
    let sim_drain = sim_stop + Duration::from_millis(400);
    let mut next_frame_at = rtc_start;
    let mut next_fb_poll = rtc_start + Duration::from_millis(10);
    let mut next_mode_eval = rtc_start + Duration::from_millis(250);
    let mut last_encoded_at = rtc_start;
    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut force_next_idr = true;

    let mut steady_sent_dgrams = 0u64;
    let mut steady_dropped_dgrams = 0u64;
    let mut steady_media_bytes = 0u64;
    let _ = (converge_at, sim_end, drain_end);

    loop {
        let mut made_progress = false;

        if next_mode_eval <= now && now < sim_stop {
            made_progress = true;
            assert_eq!(
                sender.evaluate_mode(now, rtt, 0.02, Some(1150)),
                VideoTransportMode::VelaRtc,
                "30ms shallow policer must stay stably in VelaRtc with zero mode flaps"
            );
            next_mode_eval += Duration::from_millis(250);
        }

        while next_frame_at <= now && next_frame_at < sim_stop {
            made_progress = true;
            let tel = sender.telemetry();
            let active_fps = u32::from(tel.target_fps.max(30));
            let is_idr = force_next_idr || frames_in_gop >= 300;
            let q_delay = sender.pacer_queue_delay_ms();
            let skip_ingress = !is_idr
                && q_delay > 38
                && now.saturating_duration_since(last_encoded_at) < Duration::from_millis(120);
            if !skip_ingress {
                if is_idr && frame_id > 0 {
                    gop_id = gop_id.wrapping_add(1);
                    frames_in_gop = 0;
                }
                force_next_idr = false;
                let per_frame_bytes = ((u64::from(tel.target_bitrate_kbps) * 1000 / 8)
                    / u64::from(active_fps.max(1))) as usize;
                let payload_len = if is_idr {
                    (per_frame_bytes * 3).clamp(24_000, 48_000)
                } else {
                    per_frame_bytes.clamp(3_000, 14_000)
                };
                let header = VideoFrameHeader {
                    gop_id,
                    frame_id,
                    pts_us: now.saturating_duration_since(rtc_start).as_micros() as u64,
                    width: 1056,
                    height: 2240,
                    codec: VideoCodec::Hevc,
                    flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
                };
                let payload = build_frame_payload(gop_id, frame_id, payload_len);
                if sender
                    .enqueue_video_frame(&header, &payload, now)
                    .expect("gate A enqueue")
                {
                    force_next_idr = true;
                }
                last_encoded_at = now;
                frame_id = frame_id.wrapping_add(1);
                frames_in_gop += 1;
            }
            next_frame_at += Duration::from_secs_f64(1.0 / f64::from(active_fps));
        }

        while let Some(dgram) = sender.poll_next_datagram(now).expect("gate A poll") {
            made_progress = true;
            assert!(dgram.len() <= RTC_MAX_DATAGRAM_BYTES);
            if now >= sim_converge && now < sim_stop {
                steady_sent_dgrams += 1;
            }
            let queued_secs = queue_drain_at.saturating_duration_since(now).as_secs_f64();
            let queued_bytes = (queued_secs * BOTTLENECK_BYTES_PER_SEC).ceil() as usize;
            if queued_bytes + dgram.len() > SHALLOW_QUEUE_CAP_BYTES {
                if now >= sim_converge && now < sim_stop {
                    steady_dropped_dgrams += 1;
                }
                continue;
            }
            let tx_start = queue_drain_at.max(now);
            let serialize_dur =
                Duration::from_secs_f64((dgram.len() as f64 * 8.0) / BOTTLENECK_BPS);
            queue_drain_at = tx_start + serialize_dur;
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: queue_drain_at + ONE_WAY_PROP,
                order_seq: wire_order,
                bytes: dgram,
            }));
        }

        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().expect("present").0;
            if let Some(frame) = receiver
                .on_shard_bytes(pkt.bytes, now)
                .expect("gate A recv")
                && now >= sim_converge
                && now < sim_stop
            {
                steady_media_bytes += frame.payload.len() as u64;
            }
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("gate A fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
        }

        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("gate A periodic fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().expect("present").0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode fb");
            let _ = sender.on_feedback(&fb, now, rtt);
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if next_frame_at < sim_stop {
            consider(next_frame_at);
        }
        if next_mode_eval < sim_stop {
            consider(next_mode_eval);
        }
        if let Some(d) = sender.next_send_deadline()
            && d <= sim_drain
        {
            consider(d);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if next_fb_poll <= sim_drain {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= sim_drain => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(250);
                }
            }
            _ => break,
        }
    }

    let tel = sender.telemetry();
    let steady_loss_pct = if steady_sent_dgrams > 0 {
        (steady_dropped_dgrams as f64 / steady_sent_dgrams as f64) * 100.0
    } else {
        100.0
    };
    let steady_goodput_kbps = (steady_media_bytes as f64 * 8.0) / (5.0 * 1000.0);
    eprintln!(
        "[Gate A diag] target={}kbps {}fps acked={:?} fec={}% rtx={} pli={} loss={:.2}% ({}/{}) goodput={:.0}kbps",
        tel.target_bitrate_kbps,
        tel.target_fps,
        tel.acked_receive_kbps,
        tel.fec_overhead_pct,
        tel.retransmits_sent,
        tel.pli_received,
        steady_loss_pct,
        steady_dropped_dgrams,
        steady_sent_dgrams,
        steady_goodput_kbps
    );
    assert_eq!(tel.mode, VideoTransportMode::VelaRtc);
    assert_eq!(
        tel.mode_switches, 1,
        "Gate A must have 0 mode flaps after entering VelaRtc"
    );
    assert!(
        steady_loss_pct < 3.0,
        "Gate A steady-state tail loss over 3 Mbps / 16-pkt shallow policer must be < 3%, got {steady_loss_pct:.2}% ({steady_dropped_dgrams}/{steady_sent_dgrams})"
    );
    assert!(
        steady_goodput_kbps >= 2_000.0,
        "Gate A steady media goodput must stay >= 2,000 kbps, got {steady_goodput_kbps:.0} kbps"
    );
    assert!(
        tel.pli_received <= 1,
        "Gate A must not trigger PLI storms, got pli={}",
        tel.pli_received
    );
}

#[test]
fn phase2_gate_b_3mbps_deep_buffer_derp_512kb_zero_loss_bounds_p95_rtt_inflation() {
    // Phase 2 Gate B: 3.0 Mbps deep-buffer TCP DERP relay (`queue = 512 KiB`, `0%` packet loss,
    // `40ms` base RTT). Verifies GCC Delay-Gradient Trendline detects queue growth early with
    // ZERO packet loss and bounds steady-state p95 queuing inflation < 35ms!
    const BOTTLENECK_BPS: f64 = 3_000_000.0;
    const BOTTLENECK_BYTES_PER_SEC: f64 = BOTTLENECK_BPS / 8.0;
    const DEEP_BUFFER_BYTES: usize = 512 * 1024;
    const ONE_WAY_PROP: Duration = Duration::from_millis(20); // 40ms base RTT

    let t0 = Instant::now();
    let converge_at = t0 + Duration::from_secs(3);
    let sim_stop = t0 + Duration::from_secs(8);
    let sim_drain = sim_stop + Duration::from_millis(400);
    let base_rtt = Duration::from_millis(40);

    let mut sender = RtcSenderEngine::new(
        6_000,
        50_000,
        60,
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
        sender.evaluate_mode(t0, base_rtt, 0.0, Some(1150)),
        VideoTransportMode::VelaRtc
    );
    let mut receiver = RtcReceiverEngine::new(t0);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut queue_drain_at = t0;
    let mut wire_order = 0u64;

    let mut now = t0;
    let mut next_frame_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);
    let mut last_encoded_at = t0;
    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut dropped = 0u64;
    let mut steady_queue_delays_ms: Vec<f64> = Vec::new();

    loop {
        let mut made_progress = false;

        while next_frame_at <= now && next_frame_at < sim_stop {
            made_progress = true;
            let tel = sender.telemetry();
            let active_fps = u32::from(tel.target_fps.max(30));
            let is_idr = frame_id == 0 || frames_in_gop >= 300;
            let q_delay = sender.pacer_queue_delay_ms();
            let skip_ingress = !is_idr
                && q_delay > 38
                && now.saturating_duration_since(last_encoded_at) < Duration::from_millis(120);
            if !skip_ingress {
                if is_idr && frame_id > 0 {
                    gop_id = gop_id.wrapping_add(1);
                    frames_in_gop = 0;
                }
                let per_frame_bytes = ((u64::from(tel.target_bitrate_kbps) * 1000 / 8)
                    / u64::from(active_fps.max(1))) as usize;
                let payload_len = if is_idr {
                    (per_frame_bytes * 2).clamp(18_000, 32_000)
                } else {
                    per_frame_bytes.clamp(3_000, 14_000)
                };
                let header = VideoFrameHeader {
                    gop_id,
                    frame_id,
                    pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                    width: 1056,
                    height: 2240,
                    codec: VideoCodec::Hevc,
                    flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
                };
                let payload = build_frame_payload(gop_id, frame_id, payload_len);
                let _ = sender
                    .enqueue_video_frame(&header, &payload, now)
                    .expect("gate B enqueue");
                last_encoded_at = now;
                frame_id = frame_id.wrapping_add(1);
                frames_in_gop += 1;
            }
            next_frame_at += Duration::from_secs_f64(1.0 / f64::from(active_fps));
        }

        while let Some(dgram) = sender.poll_next_datagram(now).expect("gate B poll") {
            made_progress = true;
            let queued_dur = queue_drain_at.saturating_duration_since(now);
            let queued_bytes =
                (queued_dur.as_secs_f64() * BOTTLENECK_BYTES_PER_SEC).ceil() as usize;
            if queued_bytes + dgram.len() > DEEP_BUFFER_BYTES {
                dropped += 1;
                continue;
            }
            let tx_start = queue_drain_at.max(now);
            let serialize_dur =
                Duration::from_secs_f64((dgram.len() as f64 * 8.0) / BOTTLENECK_BPS);
            queue_drain_at = tx_start + serialize_dur;
            let q_wait_ms = queue_drain_at.saturating_duration_since(now).as_secs_f64() * 1000.0;
            if now >= converge_at && now < sim_stop {
                steady_queue_delays_ms.push(q_wait_ms);
            }
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: queue_drain_at + ONE_WAY_PROP,
                order_seq: wire_order,
                bytes: dgram,
            }));
        }

        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().expect("present").0;
            let _ = receiver
                .on_shard_bytes(pkt.bytes, now)
                .expect("gate B recv");
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, base_rtt)
                .expect("gate B fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
        }

        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, base_rtt)
                .expect("gate B periodic fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + ONE_WAY_PROP,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().expect("present").0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode fb");
            let live_q = queue_drain_at.saturating_duration_since(now);
            let _ = sender.on_feedback(&fb, now, base_rtt + live_q);
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if next_frame_at < sim_stop {
            consider(next_frame_at);
        }
        if let Some(d) = sender.next_send_deadline()
            && d <= sim_drain
        {
            consider(d);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if next_fb_poll <= sim_drain {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= sim_drain => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(250);
                }
            }
            _ => break,
        }
    }

    assert_eq!(
        dropped, 0,
        "512 KiB deep DERP buffer must experience 0% packet loss"
    );
    assert!(!steady_queue_delays_ms.is_empty());
    steady_queue_delays_ms.sort_by(|a, b| a.total_cmp(b));
    let p95_idx = ((steady_queue_delays_ms.len() as f64) * 0.95).floor() as usize;
    let p95_inflation_ms = steady_queue_delays_ms[p95_idx.min(steady_queue_delays_ms.len() - 1)];
    let p50_inflation_ms = steady_queue_delays_ms[steady_queue_delays_ms.len() / 2];
    let b_tel = sender.telemetry();
    eprintln!(
        "[Gate B diag] target={}kbps {}fps acked={:?} usage={:?} slope={:.4} trend={:.2} gamma={:.2} p50={:.1}ms p95={:.1}ms max={:.1}ms",
        b_tel.target_bitrate_kbps,
        b_tel.target_fps,
        b_tel.acked_receive_kbps,
        b_tel.bandwidth_usage,
        sender.gcc().trendline_slope(),
        sender.gcc().modified_trend(),
        sender.gcc().adaptive_threshold(),
        p50_inflation_ms,
        p95_inflation_ms,
        steady_queue_delays_ms.last().copied().unwrap_or(0.0)
    );
    assert!(
        p95_inflation_ms < 35.0,
        "Gate B deep-buffer DERP p95 RTT inflation must stay < 35ms via GCC delay-gradient backoff, got {p95_inflation_ms:.1}ms"
    );
}

#[tokio::test]
async fn phase2_gate_c_wifi_120fps_idle_scroll_and_lossy_5g_cursor_monotonicity() {
    // Part 1: UnifiedRateController on 4ms Wi-Fi 120fps post-loss idle->scroll (no blind 50M
    // idle inflation) AND 40ms Tailscale 5G idle after 8 Mbps scroll (no +25% blind idle jump).
    let mut wifi = vela_transport::UnifiedRateController::new(50_000, 50_000, 120);
    let mut t = Instant::now();
    let _ = wifi.on_stream_sample(
        VideoTransportMode::StreamPerFrame,
        t,
        TransportStatsSample {
            rtt: Duration::from_millis(4),
            sent_packets_delta: 300,
            lost_packets_delta: 0,
            congestion_events_delta: 0,
            cwnd_bytes: 256 * 1024,
            actual_send_kbps: Some(28_000),
        },
        false,
    );
    t += Duration::from_millis(250);
    let after_wifi_loss = wifi.on_stream_sample(
        VideoTransportMode::StreamPerFrame,
        t,
        TransportStatsSample {
            rtt: Duration::from_millis(6),
            sent_packets_delta: 240,
            lost_packets_delta: 30,
            congestion_events_delta: 2,
            cwnd_bytes: 180 * 1024,
            actual_send_kbps: Some(8_500),
        },
        false,
    );
    assert_eq!(after_wifi_loss.target_bitrate_kbps, 35_000);
    for _ in 0..40 {
        t += Duration::from_millis(250);
        let idle = wifi.on_stream_sample(
            VideoTransportMode::StreamPerFrame,
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(4),
                sent_packets_delta: 16,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 220 * 1024,
                actual_send_kbps: Some(180),
            },
            false,
        );
        assert!(
            idle.target_bitrate_kbps <= 43_750,
            "Wi-Fi post-loss static desktop must not blindly inflate to 50 Mbps: got {}",
            idle.target_bitrate_kbps
        );
    }

    // Tailscale 40ms WAN: after active ~8 Mbps scroll, 10s of static idle must stay <= 1.05x
    // instead of creeping +25% up into a 12 Mbps cliff before VelaRtc entry!
    let mut wan = vela_transport::UnifiedRateController::new(8_000, 50_000, 120);
    let mut tw = Instant::now();
    let _ = wan.on_stream_sample(
        VideoTransportMode::StreamPerFrame,
        tw,
        TransportStatsSample {
            rtt: Duration::from_millis(40),
            sent_packets_delta: 200,
            lost_packets_delta: 0,
            congestion_events_delta: 0,
            cwnd_bytes: 64 * 1024,
            actual_send_kbps: Some(7_500),
        },
        false,
    );
    tw += Duration::from_millis(250);
    let _ = wan.on_stream_sample(
        VideoTransportMode::StreamPerFrame,
        tw,
        TransportStatsSample {
            rtt: Duration::from_millis(42),
            sent_packets_delta: 200,
            lost_packets_delta: 15,
            congestion_events_delta: 3,
            cwnd_bytes: 40 * 1024,
            actual_send_kbps: Some(7_500),
        },
        false,
    );
    let post_wan_loss = wan
        .current_action(VideoTransportMode::StreamPerFrame)
        .target_bitrate_kbps;
    for _ in 0..40 {
        tw += Duration::from_millis(250);
        let idle = wan.on_stream_sample(
            VideoTransportMode::StreamPerFrame,
            tw,
            TransportStatsSample {
                rtt: Duration::from_millis(40),
                sent_packets_delta: 12,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 200 * 1024,
                actual_send_kbps: Some(25),
            },
            false,
        );
        assert!(
            idle.target_bitrate_kbps <= post_wan_loss.max(6_000) * 106 / 100,
            "WAN static idle must not blindly inflate +25% above proven rate ({post_wan_loss}k), got {}",
            idle.target_bitrate_kbps
        );
    }

    // Part 2: Real QUIC dual-channel cursor monotonicity (0x16 motion datagrams vs delayed 0x06
    // PNG shape update and in-motion 0x06 settle anchor -> 0 backward jumps, then post-idle
    // settle anchor lands authoritatively after >= 50ms rest).
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let srv_accept = tokio::spawn(async move { server.accept().await.unwrap() });
    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .expect("cursor gate connect");
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();
    let srv = srv_accept.await.unwrap();
    let _ = srv.recv_control().await.unwrap();

    // 1) Initial visible cursor PNG on 0x06 establishes baseline shape_hash = 10 at x = 0.20.
    let base_hdr = vela_protocol::CursorUpdateHeader {
        visible: true,
        hot_x: 0,
        hot_y: 0,
        width: 16,
        height: 16,
        x_norm: 0.20,
        y_norm: 0.50,
        shape_hash: 10,
        img_len: 0,
        in_bounds: true,
        input_echo_seq: 0,
    };
    srv.send_cursor_update(base_hdr, Bytes::from_static(&[1, 2, 3, 4]))
        .await
        .unwrap();
    let (h0, png0) = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h0.x_norm, 0.20);
    assert_eq!(png0.len(), 4);

    // 2) Active 0x16 motion swipe from 0.40 -> 0.80.
    for step in [0.40f32, 0.60, 0.80] {
        let mut h = base_hdr;
        h.x_norm = step;
        srv.send_cursor_update(h, Bytes::new()).await.unwrap();
    }
    let mut live_x = 0.20f32;
    for _ in 0..3 {
        let (h, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
        assert!(h.x_norm >= live_x, "0x16 motion must be monotonic");
        live_x = h.x_norm;
    }
    assert!((live_x - 0.80).abs() < 1e-4);

    // 3) Immediately (<45ms after fresh 0x16 at 0.80) a delayed 0x06 PNG shape packet carrying
    //    stale x=0.25 arrives: MUST preserve x=0.80 while delivering the new PNG sprite!
    let mut stale_png_hdr = base_hdr;
    stale_png_hdr.x_norm = 0.25;
    stale_png_hdr.shape_hash = 20;
    srv.send_cursor_update(stale_png_hdr, Bytes::from_static(&[9, 8, 7, 6]))
        .await
        .unwrap();
    let (h_png, png_bytes) =
        tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(png_bytes.as_ref(), &[9, 8, 7, 6]);
    assert!(
        (h_png.x_norm - 0.80).abs() < 1e-4,
        "Delayed 0x06 PNG must preserve live 0x16 x=0.80 instead of jumping backward to {}",
        h_png.x_norm
    );

    // 4) Immediately (<45ms after fresh 0x16 at 0.80) a delayed 0x06 settle/shape-only packet
    //    carrying stale x=0.30 arrives: MUST NOT jump backward over active 0x16!
    let mut stale_settle = base_hdr;
    stale_settle.x_norm = 0.30;
    stale_settle.shape_hash = 30;
    srv.send_cursor_update(stale_settle, Bytes::new())
        .await
        .unwrap();
    let (h_stale, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
        .await
        .unwrap()
        .unwrap();
    assert!(
        (h_stale.x_norm - 0.80).abs() < 1e-4,
        "Delayed in-motion 0x06 empty packet must preserve live 0x16 x=0.80, got {}",
        h_stale.x_norm
    );

    // 5) After true host rest (>=55ms with zero 0x16 motion), authoritative 0x06 settle anchor
    //    (e.g. clamped edge x=0.85) applies cleanly.
    tokio::time::sleep(Duration::from_millis(55)).await;
    let mut real_settle = base_hdr;
    real_settle.x_norm = 0.85;
    real_settle.shape_hash = 40;
    srv.send_cursor_update(real_settle, Bytes::new())
        .await
        .unwrap();
    let (h_settle, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
        .await
        .unwrap()
        .unwrap();
    assert!(
        (h_settle.x_norm - 0.85).abs() < 1e-4,
        "Post-idle authoritative 0x06 settle anchor must apply cleanly: got {}",
        h_settle.x_norm
    );

    client.close();
    srv.close();
}

#[test]
fn dropped_uplink_pli_retries_with_backoff_and_recovers_stream() {
    // Regression for P0 60-second single-shot PLI freeze bomb:
    // Drop the first two uplink `0x18` feedback datagrams carrying `RTC_FEEDBACK_FLAG_PLI`.
    // Verify receiver retries PLI with exponential backoff (`max(1.25 * rtt, 120ms)` -> `2x`),
    // sender receives Attempt #3 PLI, emits GOP 2 IDR, and receiver recovers cleanly within < 1.0s
    // without emitting Attempt #4 after GOP 2 IDR arrives.
    let t0 = Instant::now();
    let rtt = Duration::from_millis(80); // base PLI retry backoff = max(100ms, 120ms) = 120ms
    let one_way = rtt / 2;

    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        60,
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
    let mut receiver = RtcReceiverEngine::new(t0);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut wire_order = 0u64;

    let mut now = t0;
    let sim_end = t0 + Duration::from_secs(3);
    let frame_interval = Duration::from_millis(16);
    let mut next_frame_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);

    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut force_next_idr = true;
    let mut sent_payloads: HashMap<(u32, u32), (VideoFrameHeader, Vec<u8>)> = HashMap::new();

    let mut pli_emit_times: Vec<Instant> = Vec::new();
    let mut dropped_uplink_plis = 0u32;
    let mut gop2_idr_assembled_at: Option<Instant> = None;

    loop {
        let mut made_progress = false;

        while next_frame_at <= now && next_frame_at < sim_end {
            made_progress = true;
            let is_idr = force_next_idr;
            if is_idr && frame_id > 0 {
                gop_id = gop_id.wrapping_add(1);
            }
            force_next_idr = false;
            let payload_len = if is_idr { 12_000 } else { 6_000 };
            let hdr = VideoFrameHeader {
                gop_id,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = build_frame_payload(gop_id, frame_id, payload_len);
            if sender
                .enqueue_video_frame(&hdr, &payload, now)
                .expect("enqueue")
            {
                force_next_idr = true;
            }
            sent_payloads.insert((gop_id, frame_id), (hdr, payload));
            frame_id += 1;
            next_frame_at += frame_interval;
        }

        while let Some(dg) = sender.poll_next_datagram(now).expect("poll") {
            made_progress = true;
            let (sh, _) = VideoShardHeader::decode_datagram(&dg).expect("decode shard");
            // Corrupt GOP 1 frame 1 permanently (deliver only shard 0, drop all remaining shards
            // and retransmits) so frame 1 expires past the delivery deadline and triggers PLI.
            if sh.gop_id == 1 && sh.frame_id == 1 && (sh.shard_idx > 0 || sh.is_retransmit()) {
                continue;
            }
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: now + one_way,
                order_seq: wire_order,
                bytes: dg,
            }));
        }

        let mut handle_feedback = |fb_bytes: Bytes, now: Instant| {
            let fb = VideoFeedbackDatagram::decode(&fb_bytes).expect("decode fb");
            if fb.is_pli() {
                pli_emit_times.push(now);
                if dropped_uplink_plis < 2 {
                    dropped_uplink_plis += 1;
                    return; // Simulate uplink drop of PLI attempts #1 and #2!
                }
            }
            wire_order += 1;
            rev_q.push(Reverse(InFlightPacket {
                deliver_at: now + one_way,
                order_seq: wire_order,
                bytes: fb_bytes,
            }));
        };

        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().unwrap().0;
            if let Some(frame) = receiver.on_shard_bytes(pkt.bytes, now).expect("recv") {
                let key = (frame.header.gop_id, frame.header.frame_id);
                let (exp_hdr, exp_pay) = sent_payloads.get(&key).expect("sent frame");
                assert_eq!(&frame.header, exp_hdr);
                assert_eq!(frame.payload.as_ref(), exp_pay.as_slice());
                if frame.header.gop_id == 2 && frame.header.is_keyframe() {
                    gop2_idr_assembled_at.get_or_insert(now);
                }
            }
            if let Some(fb) = receiver.poll_feedback_datagram(now, rtt).expect("fb") {
                handle_feedback(fb, now);
            }
        }

        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver.poll_feedback_datagram(now, rtt).expect("periodic") {
                handle_feedback(fb, now);
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().unwrap().0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode rev fb");
            let _ = sender.on_feedback(&fb, now, rtt);
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if next_frame_at < sim_end {
            consider(next_frame_at);
        }
        if let Some(d) = sender.next_send_deadline() {
            consider(d);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if next_fb_poll <= sim_end {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= sim_end => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(250);
                }
            }
            _ => break,
        }
    }

    assert_eq!(dropped_uplink_plis, 2, "must drop first 2 uplink PLIs");
    assert_eq!(
        pli_emit_times.len(),
        3,
        "must emit exactly 3 PLIs (2 dropped + 1 delivered) and stop once GOP 2 IDR arrives, got {:?}",
        pli_emit_times
    );
    let gap_1_to_2 = pli_emit_times[1].saturating_duration_since(pli_emit_times[0]);
    let gap_2_to_3 = pli_emit_times[2].saturating_duration_since(pli_emit_times[1]);
    assert!(
        gap_1_to_2 >= Duration::from_millis(120),
        "PLI retry #1->#2 backoff must be >= 120ms, got {gap_1_to_2:?}"
    );
    assert!(
        gap_2_to_3 >= Duration::from_millis(240),
        "PLI retry #2->#3 exponential backoff must be >= 240ms, got {gap_2_to_3:?}"
    );
    assert_eq!(sender.telemetry().pli_received, 1);
    let recovered_at = gop2_idr_assembled_at
        .expect("stream must recover via GOP 2 IDR instead of freezing for 60s");
    let recovery_dur = recovered_at.saturating_duration_since(pli_emit_times[0]);
    assert!(
        recovery_dur < Duration::from_secs(1),
        "GOP 2 IDR recovery after 2 dropped uplink PLIs took too long: {recovery_dur:?}"
    );
    assert!(
        !receiver.has_pending_pli_retry(),
        "PLI retry state must clear immediately upon GOP 2 IDR arrival"
    );
}

/// Deterministic 2-state Gilbert-Elliott correlated burst-loss Markov channel:
/// - Good state: 0% packet loss, transitions to Bad with probability `p = r * mean_loss / (1 - mean_loss)`
/// - Bad state: 100% packet loss, transitions to Good with probability `r = 1 / mean_burst`
///
/// Stationary average packet loss equals `mean_loss` and expected consecutive burst length equals `mean_burst`.
struct GilbertElliottChannel {
    rng: SplitMix64,
    p_good_to_bad: f64,
    p_bad_to_good: f64,
    in_bad_state: bool,
    total_packets: u64,
    dropped_packets: u64,
    burst_count: u64,
    current_burst_len: u64,
    max_burst_len: u64,
}

impl GilbertElliottChannel {
    fn new(mean_loss: f64, mean_burst: f64, seed: u64) -> Self {
        assert!((0.0..1.0).contains(&mean_loss));
        assert!(mean_burst >= 1.0);
        let r = 1.0 / mean_burst;
        let p = (r * mean_loss) / (1.0 - mean_loss);
        Self {
            rng: SplitMix64::new(seed),
            p_good_to_bad: p.clamp(0.0, 1.0),
            p_bad_to_good: r.clamp(0.0, 1.0),
            in_bad_state: false,
            total_packets: 0,
            dropped_packets: 0,
            burst_count: 0,
            current_burst_len: 0,
            max_burst_len: 0,
        }
    }

    fn should_drop(&mut self) -> bool {
        self.total_packets += 1;
        let u = self.rng.next_f64();
        if self.in_bad_state {
            if u < self.p_bad_to_good {
                self.in_bad_state = false;
                self.current_burst_len = 0;
            }
        } else if u < self.p_good_to_bad {
            self.in_bad_state = true;
            self.burst_count += 1;
            self.current_burst_len = 0;
        }

        if self.in_bad_state {
            self.dropped_packets += 1;
            self.current_burst_len += 1;
            self.max_burst_len = self.max_burst_len.max(self.current_burst_len);
            true
        } else {
            false
        }
    }

    fn observed_loss_rate(&self) -> f64 {
        if self.total_packets == 0 {
            0.0
        } else {
            self.dropped_packets as f64 / self.total_packets as f64
        }
    }

    fn observed_mean_burst(&self) -> f64 {
        if self.burst_count == 0 {
            0.0
        } else {
            self.dropped_packets as f64 / self.burst_count as f64
        }
    }
}

#[derive(Debug, Clone)]
struct GilbertElliottReport {
    mean_burst_target: f64,
    observed_loss_pct: f64,
    observed_mean_burst: f64,
    max_burst: u64,
    burst_count: u64,
    report: ChaosProfileReport,
}

fn run_gilbert_elliott_profile(
    mean_burst: f64,
    mean_loss: f64,
    base_rtt_ms: u64,
    seed: u64,
) -> GilbertElliottReport {
    let t0 = Instant::now();
    let fps = 60u32;
    let warmup_secs = 1.5;
    let measure_secs = 6.0;
    let warmup_end = t0 + Duration::from_secs_f64(warmup_secs);
    let sim_end = warmup_end + Duration::from_secs_f64(measure_secs);
    let drain_end = sim_end + Duration::from_millis(base_rtt_ms.saturating_mul(2).max(250));
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let rtt = Duration::from_millis(base_rtt_ms);
    let base_owd_us = (base_rtt_ms * 1000) / 2;

    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        fps as u8,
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
        sender.evaluate_mode(t0, rtt, mean_loss, Some(1150)),
        VideoTransportMode::VelaRtc
    );
    let mut receiver = RtcReceiverEngine::new(t0);

    let mut fwd_ge = GilbertElliottChannel::new(mean_loss, mean_burst, seed);
    let mut rev_rng = SplitMix64::new(seed ^ 0x55AA_55AA_9999_1111);
    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut wire_order = 0u64;

    let mut now = t0;
    let mut next_frame_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);

    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut force_next_idr = true;

    let mut sent_payloads: HashMap<(u32, u32), (VideoFrameHeader, Vec<u8>)> = HashMap::new();
    let mut measured_sent_keys: HashSet<(u32, u32)> = HashSet::new();
    let mut measured_data_loss_keys: HashSet<(u32, u32)> = HashSet::new();
    let mut delivered_keys: HashSet<(u32, u32)> = HashSet::new();

    let mut fec_0rtt_recovered = 0u64;
    let mut nack_recovered = 0u64;
    let mut idr_triggers = 0u64;
    let mut freezes_gt_200ms = 0u64;
    let mut last_measured_delivery: Option<Instant> = None;
    let mut gcc_min_kbps = 20_000u32;
    let mut gcc_final_kbps = 20_000u32;
    let mut max_wire_bytes = 0usize;

    let mut warmup_snapshot_taken = false;
    let mut warmup_shards = 0u64;
    let mut warmup_parity = 0u64;

    loop {
        let mut made_progress = false;
        if !warmup_snapshot_taken && now >= warmup_end {
            let tel = sender.telemetry();
            warmup_shards = tel.shards_enqueued;
            warmup_parity = tel.parity_shards_enqueued;
            warmup_snapshot_taken = true;
        }

        while next_frame_at <= now && next_frame_at < sim_end {
            made_progress = true;
            let is_idr = force_next_idr || frames_in_gop >= 120;
            if is_idr && frame_id > 0 {
                gop_id = gop_id.wrapping_add(1);
                frames_in_gop = 0;
            }
            force_next_idr = false;

            let payload_len = if is_idr { 55_000 } else { 12_000 };
            let header = VideoFrameHeader {
                gop_id,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = build_frame_payload(gop_id, frame_id, payload_len);
            if sender
                .enqueue_video_frame(&header, &payload, now)
                .expect("ge enqueue")
            {
                if now >= warmup_end {
                    idr_triggers += 1;
                }
                force_next_idr = true;
            }
            let key = (gop_id, frame_id);
            sent_payloads.insert(key, (header, payload));
            if now >= warmup_end {
                measured_sent_keys.insert(key);
            }
            frame_id = frame_id.wrapping_add(1);
            frames_in_gop += 1;
            next_frame_at += frame_interval;
        }

        while let Some(dgram) = sender.poll_next_datagram(now).expect("ge poll") {
            made_progress = true;
            max_wire_bytes = max_wire_bytes.max(dgram.len());
            assert!(dgram.len() <= RTC_MAX_DATAGRAM_BYTES);

            let (hdr, _) = VideoShardHeader::decode_datagram(&dgram).expect("ge shard");
            if fwd_ge.should_drop() {
                let key = (hdr.gop_id, hdr.frame_id);
                if measured_sent_keys.contains(&key) && !hdr.is_parity() && !hdr.is_retransmit() {
                    measured_data_loss_keys.insert(key);
                }
                continue;
            }
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: now + Duration::from_micros(base_owd_us.max(200)),
                order_seq: wire_order,
                bytes: dgram,
            }));
        }

        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().unwrap().0;
            if let Some(frame) = receiver.on_shard_bytes(pkt.bytes, now).expect("ge recv") {
                let key = (frame.header.gop_id, frame.header.frame_id);
                let (exp_hdr, exp_pay) = sent_payloads.get(&key).expect("ge sent frame");
                assert_eq!(&frame.header, exp_hdr);
                assert_eq!(frame.payload.as_ref(), exp_pay.as_slice());

                if measured_sent_keys.contains(&key) && delivered_keys.insert(key) {
                    if let Some(prev_t) = last_measured_delivery
                        && now.saturating_duration_since(prev_t) > Duration::from_millis(200)
                    {
                        freezes_gt_200ms += 1;
                    }
                    last_measured_delivery = Some(now);
                    if measured_data_loss_keys.contains(&key) {
                        if frame.recovered_by_nack {
                            nack_recovered += 1;
                        } else if frame.recovered_by_fec {
                            fec_0rtt_recovered += 1;
                        }
                    }
                }
            }
            if let Some(fb) = receiver.poll_feedback_datagram(now, rtt).expect("ge fb") {
                max_wire_bytes = max_wire_bytes.max(fb.len());
                assert!(fb.len() <= RTC_MAX_DATAGRAM_BYTES);
                if rev_rng.next_f64() >= 0.02 {
                    wire_order += 1;
                    rev_q.push(Reverse(InFlightPacket {
                        deliver_at: now + Duration::from_micros(base_owd_us.max(200)),
                        order_seq: wire_order,
                        bytes: fb,
                    }));
                }
            }
        }

        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("ge periodic fb")
            {
                max_wire_bytes = max_wire_bytes.max(fb.len());
                assert!(fb.len() <= RTC_MAX_DATAGRAM_BYTES);
                if rev_rng.next_f64() >= 0.02 {
                    wire_order += 1;
                    rev_q.push(Reverse(InFlightPacket {
                        deliver_at: now + Duration::from_micros(base_owd_us.max(200)),
                        order_seq: wire_order,
                        bytes: fb,
                    }));
                }
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().unwrap().0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("ge decode fb");
            let act = sender.on_feedback(&fb, now, rtt);
            if now >= warmup_end {
                gcc_min_kbps = gcc_min_kbps.min(act.target_bitrate_kbps);
                gcc_final_kbps = act.target_bitrate_kbps;
            }
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if next_frame_at < sim_end {
            consider(next_frame_at);
        }
        if let Some(due) = sender.next_send_deadline() {
            consider(due);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if now < drain_end {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= drain_end => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(100);
                }
            }
            _ => break,
        }
    }

    let tel = sender.telemetry();
    let total_shards_measured = tel.shards_enqueued.saturating_sub(warmup_shards);
    let parity_shards_measured = tel.parity_shards_enqueued.saturating_sub(warmup_parity);
    let data_shards_measured = total_shards_measured.saturating_sub(parity_shards_measured);
    let fec_overhead_pct = if data_shards_measured > 0 {
        (parity_shards_measured as f64 / data_shards_measured as f64) * 100.0
    } else {
        0.0
    };
    let frames_sent_measured = measured_sent_keys.len() as u64;
    let frames_delivered_measured = delivered_keys.len() as u64;
    let delivered_fps = frames_delivered_measured as f64 / measure_secs;
    let frame_drop_pct = if frames_sent_measured > 0 {
        (frames_sent_measured.saturating_sub(frames_delivered_measured) as f64
            / frames_sent_measured as f64)
            * 100.0
    } else {
        0.0
    };
    let frames_with_data_loss = measured_data_loss_keys.len() as u64;
    let fec_0rtt_recovery_rate = if frames_with_data_loss > 0 {
        fec_0rtt_recovered as f64 / frames_with_data_loss as f64
    } else {
        1.0
    };
    let combined_recovery_rate = if frames_with_data_loss > 0 {
        (fec_0rtt_recovered + nack_recovered) as f64 / frames_with_data_loss as f64
    } else {
        1.0
    };

    let report = ChaosProfileReport {
        frames_sent_measured,
        frames_delivered_measured,
        delivered_fps,
        frame_drop_pct,
        frames_with_data_loss,
        fec_0rtt_recovered,
        nack_recovered,
        fec_0rtt_recovery_rate,
        combined_recovery_rate,
        freezes_gt_200ms,
        idr_triggers,
        fec_overhead_pct,
        parity_shards_measured,
        gcc_min_kbps,
        gcc_final_kbps,
        max_wire_bytes,
    };

    let ge_report = GilbertElliottReport {
        mean_burst_target: mean_burst,
        observed_loss_pct: fwd_ge.observed_loss_rate() * 100.0,
        observed_mean_burst: fwd_ge.observed_mean_burst(),
        max_burst: fwd_ge.max_burst_len,
        burst_count: fwd_ge.burst_count,
        report,
    };

    println!(
        "[GE Burst B={:.0} (100ms WAN, 3% avg)] obs_loss={:.2}% bursts={} mean_burst={:.2} max_burst={} delivered_fps={:.2}/60 drop_pct={:.2}% loss_frames={} fec_0rtt={}({:.1}%) nack_rec={} combined_rec={:.1}% freezes_gt_200ms={} idr_triggers={} fec_overhead={:.1}% gcc_min={}kbps gcc_final={}kbps pending_pacer={} rx_pli={} rx_unrec={} max_wire={}B",
        ge_report.mean_burst_target,
        ge_report.observed_loss_pct,
        ge_report.burst_count,
        ge_report.observed_mean_burst,
        ge_report.max_burst,
        ge_report.report.delivered_fps,
        ge_report.report.frame_drop_pct,
        ge_report.report.frames_with_data_loss,
        ge_report.report.fec_0rtt_recovered,
        ge_report.report.fec_0rtt_recovery_rate * 100.0,
        ge_report.report.nack_recovered,
        ge_report.report.combined_recovery_rate * 100.0,
        ge_report.report.freezes_gt_200ms,
        ge_report.report.idr_triggers,
        ge_report.report.fec_overhead_pct,
        ge_report.report.gcc_min_kbps,
        ge_report.report.gcc_final_kbps,
        tel.pending_pacer_shards,
        receiver.stats().pli_requests_emitted,
        receiver.stats().unrecoverable_frames,
        ge_report.report.max_wire_bytes,
    );

    ge_report
}

#[test]
fn gilbert_elliott_correlated_burst_loss_baseline_b3_b6_b12() {
    // Deterministic correlated burst-loss benchmark profiles (mean burst B = 3, 6, 12 at 3% avg
    // loss, 100ms WAN RTT, 2% reverse loss) establishing the Wave 0 baseline so Wave 1 burst-aware
    // FEC can prove measurable gains in 0-RTT FEC recovery and freeze reduction.
    let r_b3 = run_gilbert_elliott_profile(3.0, 0.03, 100, 0x6E00_0003);
    let r_b6 = run_gilbert_elliott_profile(6.0, 0.03, 100, 0x6E00_0006);
    let r_b12 = run_gilbert_elliott_profile(12.0, 0.03, 100, 0x6E00_0012);

    for r in [&r_b3, &r_b6, &r_b12] {
        assert!(
            r.report.max_wire_bytes <= RTC_MAX_DATAGRAM_BYTES,
            "B={:.0} exceeded 1080B wire cap: {}",
            r.mean_burst_target,
            r.report.max_wire_bytes
        );
        assert!(
            r.burst_count >= 3 && r.max_burst >= 3,
            "B={:.0} must exercise real multi-packet correlated bursts: bursts={} max_burst={}",
            r.mean_burst_target,
            r.burst_count,
            r.max_burst
        );
        assert!(
            r.report.frames_with_data_loss >= 5,
            "B={:.0} must impact multiple measured frames: loss_frames={}",
            r.mean_burst_target,
            r.report.frames_with_data_loss
        );
        let min_fps = if r.mean_burst_target >= 12.0 {
            30.0
        } else {
            55.0
        };
        assert!(
            r.report.delivered_fps >= min_fps,
            "B={:.0} must survive burst loss without freezing: delivered_fps={:.2} < {min_fps:.1}",
            r.mean_burst_target,
            r.report.delivered_fps
        );
    }

    assert!(
        r_b12.observed_mean_burst > r_b3.observed_mean_burst,
        "B=12 profile must exhibit longer correlated bursts than B=3 ({:.2} vs {:.2})",
        r_b12.observed_mean_burst,
        r_b3.observed_mean_burst
    );
}

#[test]
fn handover_30ms_to_250ms_reanchors_baseline_without_20s_collapse() {
    // End-to-end closed-loop 5G / relay step-function handover test:
    // Start smoothly at 30ms RTT for 1.5s, then abruptly step RTT to 250ms (8.3x jump) and run
    // for 4.0s (well below the 20s BASELINE_RTT_WINDOW). Verifies GCC re-anchors baseline_rtt_ms
    // within ~500ms-1.5s instead of collapsing bitrate for 20 seconds!
    let t0 = Instant::now();
    let handover_at = t0 + Duration::from_millis(1_500);
    let sim_end = handover_at + Duration::from_secs(4);
    let drain_end = sim_end + Duration::from_millis(400);
    let frame_interval = Duration::from_secs_f64(1.0 / 60.0);

    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        60,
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
        sender.evaluate_mode(t0, Duration::from_millis(30), 0.0, Some(1150)),
        VideoTransportMode::VelaRtc
    );
    let mut receiver = RtcReceiverEngine::new(t0);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut wire_order = 0u64;

    let mut now = t0;
    let mut next_frame_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);
    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut sent_payloads: HashMap<(u32, u32), (VideoFrameHeader, Vec<u8>)> = HashMap::new();
    let mut post_handover_delivered = 0u64;
    let mut post_handover_min_kbps = u32::MAX;
    let mut post_handover_final_kbps = 0u32;
    let mut reanchored_at: Option<Duration> = None;

    let current_rtt = |ts: Instant| -> Duration {
        if ts < handover_at {
            Duration::from_millis(30)
        } else {
            Duration::from_millis(250)
        }
    };

    loop {
        let mut made_progress = false;
        let rtt = current_rtt(now);
        let one_way = rtt / 2;

        while next_frame_at <= now && next_frame_at < sim_end {
            made_progress = true;
            let is_idr = frame_id == 0 || frames_in_gop >= 120;
            if is_idr && frame_id > 0 {
                gop_id += 1;
                frames_in_gop = 0;
            }
            let payload_len = if is_idr { 40_000 } else { 12_000 };
            let hdr = VideoFrameHeader {
                gop_id,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = build_frame_payload(gop_id, frame_id, payload_len);
            let _ = sender
                .enqueue_video_frame(&hdr, &payload, now)
                .expect("ho enqueue");
            sent_payloads.insert((gop_id, frame_id), (hdr, payload));
            frame_id += 1;
            frames_in_gop += 1;
            next_frame_at += frame_interval;
        }

        while let Some(dg) = sender.poll_next_datagram(now).expect("ho poll") {
            made_progress = true;
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: now + one_way,
                order_seq: wire_order,
                bytes: dg,
            }));
        }

        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().unwrap().0;
            if let Some(frame) = receiver.on_shard_bytes(pkt.bytes, now).expect("ho recv") {
                let key = (frame.header.gop_id, frame.header.frame_id);
                let (exp_hdr, exp_pay) = sent_payloads.get(&key).expect("sent frame");
                assert_eq!(&frame.header, exp_hdr);
                assert_eq!(frame.payload.as_ref(), exp_pay.as_slice());
                if now >= handover_at && now < sim_end {
                    post_handover_delivered += 1;
                }
            }
            if let Some(fb) = receiver.poll_feedback_datagram(now, rtt).expect("ho fb") {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + one_way,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
        }

        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, rtt)
                .expect("ho periodic fb")
            {
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + one_way,
                    order_seq: wire_order,
                    bytes: fb,
                }));
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().unwrap().0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("ho decode fb");
            let act = sender.on_feedback(&fb, now, rtt);
            if now >= handover_at {
                post_handover_min_kbps = post_handover_min_kbps.min(act.target_bitrate_kbps);
                post_handover_final_kbps = act.target_bitrate_kbps;
                if reanchored_at.is_none() && sender.gcc().baseline_rtt_ms() >= 200.0 {
                    reanchored_at = Some(now.saturating_duration_since(handover_at));
                }
            }
        }

        let mut next_event: Option<Instant> = None;
        let mut consider = |ts: Instant| {
            next_event = Some(match next_event {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };
        if next_frame_at < sim_end {
            consider(next_frame_at);
        }
        if let Some(d) = sender.next_send_deadline() {
            consider(d);
        }
        if let Some(p) = fwd_q.peek() {
            consider(p.0.deliver_at);
        }
        if let Some(p) = rev_q.peek() {
            consider(p.0.deliver_at);
        }
        if now < drain_end {
            consider(next_fb_poll);
        }
        match next_event {
            Some(ts) if ts <= drain_end => {
                if ts > now {
                    now = ts;
                } else if !made_progress {
                    now += Duration::from_micros(250);
                }
            }
            _ => break,
        }
    }

    let post_fps = post_handover_delivered as f64 / 4.0;
    println!(
        "[Handover 30ms->250ms] baseline_rtt={:.1}ms reanchored_in={:?} post_fps={:.1}/60 min_kbps={} final_kbps={}",
        sender.gcc().baseline_rtt_ms(),
        reanchored_at,
        post_fps,
        post_handover_min_kbps,
        post_handover_final_kbps
    );
    let reanchor_dur =
        reanchored_at.expect("GCC must re-anchor baseline_rtt_ms after 30ms->250ms handover");
    assert!(
        reanchor_dur <= Duration::from_millis(1_500),
        "handover baseline re-anchor must finish within 1.5s (not 20s!), got {reanchor_dur:?}"
    );
    assert!(
        sender.gcc().baseline_rtt_ms() >= 240.0,
        "post-handover baseline_rtt_ms should track 250ms, got {:.1}ms",
        sender.gcc().baseline_rtt_ms()
    );
    assert!(
        post_handover_min_kbps >= 12_000,
        "30ms->250ms handover must not collapse bitrate: min_kbps={post_handover_min_kbps}"
    );
    assert!(
        post_fps >= 54.0,
        "post-handover stream must stay smooth: post_fps={post_fps:.1}"
    );
}
