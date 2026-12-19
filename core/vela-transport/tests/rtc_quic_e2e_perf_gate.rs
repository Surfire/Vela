//! Pre-release encrypted-QUIC end-to-end performance non-regression gate for `vela-rtc`.
//!
//! Spins up a real `VelaServer` + `VelaSession` (`connect_race`) over a deterministic SplitMix64
//! bidirectional UDP Chaos Proxy enforcing the RFC 9000 `<= 1200 B` UDP payload floor, streams
//! realistic `~12 Mbps` 60fps IPPP GOP traffic (`120 KB` IDR every 60 frames + `21 KB` P-frames)
//! for `5.0s` after a `2.2s` warmup, and asserts minimum delivered FPS, minimum GCC bitrate,
//! and bounded p99 transport latency across critical 5G and cross-continental WAN profiles.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use vela_protocol::{
    ControlMessage, Orientation, PROTOCOL_VERSION, QUIC_RFC9000_MIN_UDP_PAYLOAD,
    VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader,
};
use vela_transport::rtc::{RtcRoutingPolicy, VideoTransportMode};
use vela_transport::{ReceivedMedia, VelaServer, VelaSession, connect_race};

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

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

#[derive(Eq, PartialEq)]
struct ScheduledPacket {
    deliver_at: Instant,
    order_seq: u64,
    payload: Vec<u8>,
}

impl Ord for ScheduledPacket {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deliver_at
            .cmp(&other.deliver_at)
            .then_with(|| self.order_seq.cmp(&other.order_seq))
    }
}

impl PartialOrd for ScheduledPacket {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct ProxyCounters {
    max_udp_bytes: AtomicUsize,
    fwd_packets: AtomicU64,
    fwd_dropped: AtomicU64,
    rev_packets: AtomicU64,
    rev_dropped: AtomicU64,
}

#[derive(Clone, Copy)]
struct ChaosConfig {
    one_way_us: u64,
    jitter_one_way_ms: f64,
    spike_interval_ms: u64,
    spike_ms: u64,
    loss_fwd: f64,
    loss_rev: f64,
    seed: u64,
}

struct ChaosProxyHandle {
    proxy_addr: SocketAddr,
    counters: Arc<ProxyCounters>,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Drop for ChaosProxyHandle {
    fn drop(&mut self) {
        for h in &self.tasks {
            h.abort();
        }
    }
}

fn bind_buffered_loopback_udp() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    sock.set_nonblocking(true)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    sock.bind(&addr.into())?;
    UdpSocket::from_std(sock.into())
}

fn spawn_udp_chaos_proxy(
    srv_addr: SocketAddr,
    cfg: ChaosConfig,
    epoch: Instant,
) -> std::io::Result<ChaosProxyHandle> {
    let front_sock = Arc::new(bind_buffered_loopback_udp()?);
    let back_sock = Arc::new(bind_buffered_loopback_udp()?);
    let proxy_addr = front_sock.local_addr()?;

    let client_addr_slot: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let counters = Arc::new(ProxyCounters::default());

    let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<ScheduledPacket>();
    let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<ScheduledPacket>();

    let front_rx = front_sock.clone();
    let client_slot_w = client_addr_slot.clone();
    let rev_counters = counters.clone();
    let c2s_read = tokio::spawn(async move {
        let mut rng = SplitMix64::new(cfg.seed ^ 0x9E37_79B9_7F4A_7C15);
        let mut seq = 0u64;
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = front_rx.recv_from(&mut buf).await {
            rev_counters.max_udp_bytes.fetch_max(n, Ordering::Relaxed);
            rev_counters.rev_packets.fetch_add(1, Ordering::Relaxed);
            *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
            if cfg.loss_rev > 0.0 && rng.next_f64() < cfg.loss_rev {
                rev_counters.rev_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let now = Instant::now();
            let micro_jitter_us = if cfg.jitter_one_way_ms > 0.0 {
                (rng.next_f64() * 2.0 - 1.0) * (cfg.jitter_one_way_ms * 0.25).min(2.0) * 1000.0
            } else {
                0.0
            };
            let owd_us = (cfg.one_way_us as f64 + micro_jitter_us).max(200.0) as u64;
            seq = seq.wrapping_add(1);
            let _ = c2s_tx.send(ScheduledPacket {
                deliver_at: now + Duration::from_micros(owd_us),
                order_seq: seq,
                payload: buf[..n].to_vec(),
            });
        }
    });

    let back_tx = back_sock.clone();
    let c2s_write = tokio::spawn(async move {
        let mut heap: BinaryHeap<Reverse<ScheduledPacket>> = BinaryHeap::new();
        loop {
            if let Some(Reverse(head)) = heap.peek() {
                let due = head.deliver_at;
                tokio::select! {
                    biased;
                    msg = c2s_rx.recv() => match msg {
                        Some(pkt) => heap.push(Reverse(pkt)),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        let now = Instant::now();
                        while heap.peek().is_some_and(|Reverse(p)| p.deliver_at <= now) {
                            if let Some(Reverse(pkt)) = heap.pop() {
                                let _ = back_tx.send_to(&pkt.payload, srv_addr).await;
                            }
                        }
                    }
                }
            } else {
                match c2s_rx.recv().await {
                    Some(pkt) => heap.push(Reverse(pkt)),
                    None => break,
                }
            }
        }
    });

    let back_rx = back_sock.clone();
    let fwd_counters = counters.clone();
    let s2c_read = tokio::spawn(async move {
        let mut rng = SplitMix64::new(cfg.seed);
        let mut seq = 0u64;
        let mut last_deliver = epoch;
        let mut next_spike_at = if cfg.spike_interval_ms > 0 && cfg.spike_ms > 0 {
            Some(epoch + Duration::from_millis(cfg.spike_interval_ms))
        } else {
            None
        };
        let mut active_stall_until = epoch;
        let mut buf = [0u8; 4096];

        while let Ok((n, _)) = back_rx.recv_from(&mut buf).await {
            fwd_counters.max_udp_bytes.fetch_max(n, Ordering::Relaxed);
            fwd_counters.fwd_packets.fetch_add(1, Ordering::Relaxed);
            if cfg.loss_fwd > 0.0 && rng.next_f64() < cfg.loss_fwd {
                fwd_counters.fwd_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let now = Instant::now();
            let elapsed_s = now.saturating_duration_since(epoch).as_secs_f64();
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
            let owd_us = (cfg.one_way_us as f64 + (slow_wave_ms + micro_jitter_ms) * 1000.0)
                .max(200.0) as u64;
            let mut deliver_at = now + Duration::from_micros(owd_us);

            if let Some(spike_t) = next_spike_at
                && now >= spike_t
            {
                active_stall_until = deliver_at + Duration::from_millis(cfg.spike_ms);
                let step = Duration::from_millis(cfg.spike_interval_ms);
                let mut next = spike_t + step;
                while next <= now {
                    next += step;
                }
                next_spike_at = Some(next);
            }
            if deliver_at < active_stall_until {
                deliver_at = active_stall_until.max(last_deliver + Duration::from_micros(150));
            }
            last_deliver = deliver_at;

            seq = seq.wrapping_add(1);
            let _ = s2c_tx.send(ScheduledPacket {
                deliver_at,
                order_seq: seq,
                payload: buf[..n].to_vec(),
            });
        }
    });

    let front_tx = front_sock.clone();
    let client_slot_r = client_addr_slot;
    let s2c_write = tokio::spawn(async move {
        let mut heap: BinaryHeap<Reverse<ScheduledPacket>> = BinaryHeap::new();
        loop {
            if let Some(Reverse(head)) = heap.peek() {
                let due = head.deliver_at;
                tokio::select! {
                    biased;
                    msg = s2c_rx.recv() => match msg {
                        Some(pkt) => heap.push(Reverse(pkt)),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        let now = Instant::now();
                        while heap.peek().is_some_and(|Reverse(p)| p.deliver_at <= now) {
                            if let Some(Reverse(pkt)) = heap.pop() {
                                let dst = *client_slot_r.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(dst) = dst {
                                    let _ = front_tx.send_to(&pkt.payload, dst).await;
                                }
                            }
                        }
                    }
                }
            } else {
                match s2c_rx.recv().await {
                    Some(pkt) => heap.push(Reverse(pkt)),
                    None => break,
                }
            }
        }
    });

    Ok(ChaosProxyHandle {
        proxy_addr,
        counters,
        tasks: vec![
            c2s_read.abort_handle(),
            c2s_write.abort_handle(),
            s2c_read.abort_handle(),
            s2c_write.abort_handle(),
        ],
    })
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let k = (sorted.len() - 1) as f64 * (pct / 100.0);
    let f = k.floor() as usize;
    let c = k.ceil() as usize;
    if f == c {
        sorted[f]
    } else {
        sorted[f] * (c as f64 - k) + sorted[c] * (k - f as f64)
    }
}

struct PerfGateProfile {
    name: &'static str,
    routing_policy: RtcRoutingPolicy,
    rtt_ms: u64,
    jitter_ms: f64,
    spike_interval_ms: u64,
    spike_ms: u64,
    loss_fwd: f64,
    loss_rev: f64,
    seed: u64,
    min_delivered_fps: f64,
    min_gcc_final_kbps: u32,
    max_p99_e2e_ms: f64,
}

async fn run_perf_gate(profile: PerfGateProfile) {
    const FPS: u64 = 60;
    const WARMUP_FRAMES: u32 = 132; // 2.2s warmup at 60fps
    const MEASURE_FRAMES: u32 = 300; // 5.0s measured at 60fps
    const GOP_SIZE: u32 = 60;
    const IDR_BYTES: usize = 120_000;
    const P_BYTES: usize = 21_000;

    let epoch = Instant::now();
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
    let srv_addr = server.local_addr().expect("local addr");
    let fp = server.fingerprint_hex();

    let proxy = spawn_udp_chaos_proxy(
        srv_addr,
        ChaosConfig {
            one_way_us: profile.rtt_ms * 1_000 / 2,
            jitter_one_way_ms: profile.jitter_ms,
            spike_interval_ms: profile.spike_interval_ms,
            spike_ms: profile.spike_ms,
            loss_fwd: profile.loss_fwd,
            loss_rev: profile.loss_rev,
            seed: profile.seed,
        },
        epoch,
    )
    .expect("spawn chaos proxy");
    let proxy_addr = proxy.proxy_addr;

    let send_times_us: Arc<Mutex<HashMap<u32, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    let send_times_srv = send_times_us.clone();
    let (stream_done_tx, mut stream_done_rx) = oneshot::channel::<()>();
    let (client_finished_tx, client_finished_rx) = oneshot::channel::<()>();

    let idr_payload = Bytes::from(vec![0x5Au8; IDR_BYTES]);
    let p_payload = Bytes::from(vec![0xA5u8; P_BYTES]);
    let measured_gop_offset = (WARMUP_FRAMES.div_ceil(GOP_SIZE)) + 1;
    let routing_policy = profile.routing_policy;
    let rtt_ms = profile.rtt_ms;

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept client");
        match sess.recv_control().await.expect("recv Hello") {
            ControlMessage::Hello { .. } => {}
            other => panic!("expected Hello, got {other:?}"),
        }
        sess.send_control(&ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            host_name: "vela-perf-gate-host".into(),
            display_width: 1280,
            display_height: 720,
            scale: 1,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::H264,
        })
        .await
        .expect("send HelloAck");

        sess.set_rtc_target_caps(25_000, FPS as u8);
        sess.send_control(&VelaSession::local_rtc_capabilities())
            .await
            .expect("send server rtc caps");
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
        sess.set_rtc_routing_policy(routing_policy);

        // Warmup phase (2.2s) over the real chaos link.
        let warmup_start = Instant::now();
        for idx in 0..WARMUP_FRAMES {
            let target = warmup_start + Duration::from_secs_f64(f64::from(idx) / FPS as f64);
            let now = Instant::now();
            if target > now {
                tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
            }
            let is_idr = idx % GOP_SIZE == 0;
            let hdr = VideoFrameHeader {
                gop_id: (idx / GOP_SIZE) + 1,
                frame_id: idx,
                pts_us: u64::from(idx) * 1_000_000 / FPS,
                width: 1280,
                height: 720,
                codec: VideoCodec::H264,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = if is_idr {
                idr_payload.clone()
            } else {
                p_payload.clone()
            };
            sess.send_video_frame(hdr, payload)
                .await
                .expect("warmup send_video_frame");
        }
        tokio::time::sleep(Duration::from_secs_f64(1.0 / FPS as f64)).await;

        // Measured phase (5.0s, ~12 Mbps 60fps IPPP GOPs).
        let measure_start = Instant::now();
        for idx in 0..MEASURE_FRAMES {
            let target = measure_start + Duration::from_secs_f64(f64::from(idx) / FPS as f64);
            let now = Instant::now();
            if target > now {
                tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
            }
            let frame_id = idx;
            let is_idr = idx % GOP_SIZE == 0;
            let send_wall_us = Instant::now().saturating_duration_since(epoch).as_micros() as u64;
            send_times_srv
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(frame_id, send_wall_us);
            let hdr = VideoFrameHeader {
                gop_id: (idx / GOP_SIZE) + 1 + measured_gop_offset,
                frame_id,
                pts_us: u64::from(idx) * 1_000_000 / FPS,
                width: 1280,
                height: 720,
                codec: VideoCodec::H264,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload = if is_idr {
                idr_payload.clone()
            } else {
                p_payload.clone()
            };
            sess.send_video_frame(hdr, payload)
                .await
                .expect("measured send_video_frame");
        }

        let measure_duration_sec = Instant::now()
            .saturating_duration_since(measure_start)
            .as_secs_f64()
            .max(f64::from(MEASURE_FRAMES) / FPS as f64);

        let drain_ms = rtt_ms.saturating_mul(3).max(600);
        tokio::time::sleep(Duration::from_millis(drain_ms)).await;

        let post_tel = sess.rtc_sender_telemetry();
        let _ = stream_done_tx.send(());
        let _ = client_finished_rx.await;
        server.close();
        (post_tel, measure_duration_sec)
    });

    let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(15))
        .await
        .expect("client connect_race");

    client
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "vela-perf-gate-client".into(),
            width: 1280,
            height: 720,
            scale: 1,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::H264,
            pairing_token: None,
            client_id: Some("vela-perf-gate-client".into()),
        })
        .await
        .expect("send Hello");
    match client.recv_control().await.expect("recv HelloAck") {
        ControlMessage::HelloAck { .. } => {}
        other => panic!("expected HelloAck, got {other:?}"),
    }

    client
        .send_control(&VelaSession::local_rtc_capabilities())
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
        other => panic!("expected server RtcMediaCapabilities, got {other:?}"),
    }

    let mut frames_received = 0u64;
    let mut latencies_ms = Vec::with_capacity(MEASURE_FRAMES as usize);
    loop {
        tokio::select! {
            biased;
            _ = &mut stream_done_rx => break,
            res = client.recv_media() => match res {
                Ok(ReceivedMedia::Video { header, .. }) => {
                    if header.gop_id <= measured_gop_offset {
                        continue;
                    }
                    let recv_wall_us =
                        Instant::now().saturating_duration_since(epoch).as_micros() as u64;
                    if let Some(send_wall_us) = send_times_us
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&header.frame_id)
                        .copied()
                    {
                        latencies_ms.push(recv_wall_us.saturating_sub(send_wall_us) as f64 / 1000.0);
                    }
                    frames_received += 1;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    let _ = client_finished_tx.send(());
    client.close();
    let (post_tel, measure_duration_sec) = srv_task.await.expect("server join");

    let max_udp_bytes = proxy.counters.max_udp_bytes.load(Ordering::Relaxed);
    let fwd_pkts = proxy.counters.fwd_packets.load(Ordering::Relaxed);
    let fwd_drop = proxy.counters.fwd_dropped.load(Ordering::Relaxed);
    let rev_pkts = proxy.counters.rev_packets.load(Ordering::Relaxed);
    let rev_drop = proxy.counters.rev_dropped.load(Ordering::Relaxed);
    drop(proxy);

    latencies_ms.sort_by(f64::total_cmp);
    let delivered_fps = frames_received as f64 / measure_duration_sec;
    let p50_ms = percentile(&latencies_ms, 50.0);
    let p95_ms = percentile(&latencies_ms, 95.0);
    let p99_ms = percentile(&latencies_ms, 99.0);

    eprintln!(
        "[perf-gate:{}] mode={:?} fps={delivered_fps:.2} ({frames_received}/{MEASURE_FRAMES}) \
gcc={}kbps p50/p95/p99={p50_ms:.1}/{p95_ms:.1}/{p99_ms:.1}ms max_udp={max_udp_bytes}B \
fwd_drop={fwd_drop}/{fwd_pkts} rev_drop={rev_drop}/{rev_pkts}",
        profile.name, post_tel.mode, post_tel.target_bitrate_kbps
    );

    assert_eq!(
        post_tel.mode,
        VideoTransportMode::VelaRtc,
        "{}: must activate VelaRtc",
        profile.name
    );
    assert!(
        max_udp_bytes > 0 && max_udp_bytes <= usize::from(QUIC_RFC9000_MIN_UDP_PAYLOAD),
        "{}: RFC 9000 1200 B UDP floor violated (max_udp_bytes={max_udp_bytes})",
        profile.name
    );
    assert!(
        delivered_fps >= profile.min_delivered_fps,
        "{}: delivered_fps {delivered_fps:.2} < floor {:.2}",
        profile.name,
        profile.min_delivered_fps
    );
    assert!(
        post_tel.target_bitrate_kbps >= profile.min_gcc_final_kbps,
        "{}: gcc_final_kbps {} < floor {}",
        profile.name,
        post_tel.target_bitrate_kbps,
        profile.min_gcc_final_kbps
    );
    assert!(
        p99_ms <= profile.max_p99_e2e_ms,
        "{}: p99_e2e_ms {p99_ms:.1} > ceiling {:.1}",
        profile.name,
        profile.max_p99_e2e_ms
    );
}

#[tokio::test]
async fn wan_150ms_1pct_perf_gate() {
    run_perf_gate(PerfGateProfile {
        name: "wan_150ms_1pct",
        routing_policy: RtcRoutingPolicy::Auto,
        rtt_ms: 150,
        jitter_ms: 4.0,
        spike_interval_ms: 0,
        spike_ms: 0,
        loss_fwd: 0.01,
        loss_rev: 0.01,
        seed: 0x5645_1501,
        min_delivered_fps: 54.0,
        min_gcc_final_kbps: 12_000,
        max_p99_e2e_ms: 650.0,
    })
    .await;
}

#[tokio::test]
async fn eu240_2pct_perf_gate() {
    run_perf_gate(PerfGateProfile {
        name: "eu240_2pct",
        routing_policy: RtcRoutingPolicy::Auto,
        rtt_ms: 240,
        jitter_ms: 6.0,
        spike_interval_ms: 0,
        spike_ms: 0,
        loss_fwd: 0.02,
        loss_rev: 0.02,
        seed: 0x5645_2402,
        min_delivered_fps: 52.0,
        min_gcc_final_kbps: 12_000,
        max_p99_e2e_ms: 850.0,
    })
    .await;
}

#[tokio::test]
async fn mobile_5g_60ms_spikes_perf_gate() {
    run_perf_gate(PerfGateProfile {
        name: "mobile_5g_60ms_spikes",
        routing_policy: RtcRoutingPolicy::ForceRtcIfNegotiated,
        rtt_ms: 60,
        jitter_ms: 10.0,
        spike_interval_ms: 500,
        spike_ms: 50,
        loss_fwd: 0.005,
        loss_rev: 0.005,
        seed: 0x5645_0060,
        min_delivered_fps: 55.0,
        min_gcc_final_kbps: 12_000,
        max_p99_e2e_ms: 450.0,
    })
    .await;
}
