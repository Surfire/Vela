//! Historical-Incident Closed-Loop Congestion & Media Exam Suite (`E01..E19`).
//!
//! Every scenario in this suite encodes a real historical failure from Vela's git history or live
//! field telemetry (`v0.8.0-rc.1 .. v0.9.0-rc.2`, including the 2026-12-29 4.5 Mbps WAN policer +
//! Windows MFT +49% overshoot + FEC=0% + 41 PLI + 63s/6-restart + 173 AAudio underrun incident)
//! into a closed-loop physical simulation that asserts ONLY user-observable outcomes:
//! - Delivered FPS, freezes > 150ms, PLI count
//! - Self-inflicted congestion tail-drop %, p95 queuing delay, utilization %
//! - FEC availability during active loss (never 0% under active loss)
//! - Capture ingress backpressure skips & MFT resolution-restart thrash
//! - Playout jitter smoothing & WASAPI/AAudio ring underruns
//! - Real `quinn` + `DelayBoundedBbr` + `VelaSession` loopback E2E over a finite token-bucket policer
//! - Anti-cheating 24-regime randomized Holdout generalization sweep (`E18`)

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
    AudioCodec, AudioFrameHeader, ControlMessage, Orientation, PROTOCOL_VERSION,
    QUIC_RFC9000_MIN_UDP_PAYLOAD, RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_MAX_DATAGRAM_BYTES,
    RTC_PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFeedbackDatagram, VideoFrameHeader,
};
use vela_transport::playout_pacer::{
    AUDIO_ADAPTIVE_MAX_TARGET_MS, AUDIO_ADAPTIVE_MIN_TARGET_MS, AdaptiveAudioJitterTracker,
    AdaptivePlayoutPacer,
};
use vela_transport::rate_control::BppDrsController;
use vela_transport::rtc::{
    RtcReceiverEngine, RtcRoutingPolicy, RtcSenderEngine, VideoTransportMode,
};
use vela_transport::{ReceivedMedia, VelaServer, VelaSession, connect_race};

// ---------------------------------------------------------------------------
// Deterministic PRNG & Gilbert-Elliott Correlated Burst Loss Model
// ---------------------------------------------------------------------------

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
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn next_range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

struct GilbertElliottLoss {
    in_bad: bool,
    p_g2b: f64,
    p_b2g: f64,
    mean_loss: f64,
    mean_burst: f64,
    rng: SplitMix64,
}

impl GilbertElliottLoss {
    fn new(mean_loss: f64, mean_burst: f64, seed: u64) -> Self {
        if mean_loss <= 0.0 {
            return Self {
                in_bad: false,
                p_g2b: 0.0,
                p_b2g: 1.0,
                mean_loss: 0.0,
                mean_burst: 1.0,
                rng: SplitMix64::new(seed),
            };
        }
        let b = mean_burst.max(1.0);
        let p_b2g = (1.0 / b).clamp(0.01, 1.0);
        let p_g2b = ((mean_loss / (1.0 - mean_loss).max(1e-6)) * p_b2g).clamp(0.0, 0.99);
        Self {
            in_bad: false,
            p_g2b,
            p_b2g,
            mean_loss,
            mean_burst: b,
            rng: SplitMix64::new(seed),
        }
    }

    fn should_drop(&mut self) -> bool {
        if self.mean_loss <= 0.0 {
            return false;
        }
        if self.mean_burst <= 1.05 {
            return self.rng.next_f64() < self.mean_loss;
        }
        let u = self.rng.next_f64();
        if self.in_bad {
            if u < self.p_b2g {
                self.in_bad = false;
            }
        } else if u < self.p_g2b {
            self.in_bad = true;
        }
        self.in_bad
    }
}

fn percentile(vals: &[f64], pct: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(f64::total_cmp);
    let idx = ((pct / 100.0) * (sorted.len().saturating_sub(1) as f64)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
// Physical Channel, Encoder, Audio & Resolution Models
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneKind {
    /// Active motion / gaming consuming full encoder target bitrate.
    ActiveMotion,
    /// Static desktop / RPG menu emitting ~120-250 kbps (app-limited).
    StaticIdle,
    /// Sudden intense motion / camera pan (+30% instantaneous complexity).
    HighMotionBurst,
}

#[derive(Clone, Debug)]
struct ChannelPhase {
    start_sec: f64,
    /// Finite bottleneck wire capacity in bps (`0.0` = unlimited LAN/WAN).
    bottleneck_bps: f64,
    /// Bottleneck queue capacity in bytes (`0` = unlimited when `bottleneck_bps == 0`).
    queue_cap_bytes: usize,
    base_rtt_ms: f64,
    jitter_one_way_ms: f64,
    radio_spike_interval_ms: Option<u64>,
    radio_spike_ms: f64,
    wireless_loss_rate: f64,
    wireless_mean_burst: f64,
    reverse_loss_rate: f64,
    blackout: bool,
}

impl ChannelPhase {
    fn clean(
        start_sec: f64,
        bottleneck_bps: f64,
        queue_cap_bytes: usize,
        base_rtt_ms: f64,
    ) -> Self {
        Self {
            start_sec,
            bottleneck_bps,
            queue_cap_bytes,
            base_rtt_ms,
            jitter_one_way_ms: 0.0,
            radio_spike_interval_ms: None,
            radio_spike_ms: 0.0,
            wireless_loss_rate: 0.0,
            wireless_mean_burst: 1.0,
            reverse_loss_rate: 0.0,
            blackout: false,
        }
    }
}

#[derive(Clone, Debug)]
struct ScenePhase {
    start_sec: f64,
    kind: SceneKind,
}

#[derive(Clone, Debug)]
struct ExamConfig {
    name: &'static str,
    seed: u64,
    total_secs: f64,
    warmup_secs: f64,
    base_width: u32,
    base_height: u32,
    max_fps: u8,
    initial_kbps: u32,
    max_kbps: u32,
    routing_policy: RtcRoutingPolicy,
    /// Realistic hardware encoder CBR/VBV overshoot factor (e.g. `1.45` for Windows NVENC MFT).
    encoder_overshoot: f64,
    /// Multiplier for IDR size relative to average P-frame size.
    idr_multiplier: f64,
    idr_min_bytes: usize,
    idr_max_bytes: usize,
    gop_frames: u32,
    /// Opus audio co-traffic kbps sharing the same bottleneck (`0` = disabled).
    audio_kbps: u32,
    /// Host WASAPI burst interval in ms (`20` = Windows 20ms event-driven WASAPI bursts of 2x10ms).
    audio_burst_period_ms: u64,
    /// Whether gamepad `ultra_low_latency` is enabled on Android client.
    gamepad_ull: bool,
    /// Enable simulated Windows-style resolution restarts when bitrate drops/recovers.
    enable_resolution_ladder: bool,
    /// Use unified `BppDrsController` instead of legacy aggressive 3s-cooldown ladder.
    use_bpp_drs_ladder: bool,
    /// Optional real game/source FPS cap below `max_fps` (e.g. 60fps game on 120Hz VDD).
    source_fps_cap: Option<u8>,
    /// Realistic hardware MFT VBV actuator lag (ms) + 250ms `[abr]` polling delay (`0` = instant).
    encoder_vbv_lag_ms: u64,
    /// Simulated host encoder floor clamp in kbps (`0` = unclamped; e.g. `800` for unified floor).
    encoder_floor_kbps: u32,
    /// Optional natural source bitrate cap in millibits/pixel (e.g. `45` mBPP so downscaling to
    /// `1600x738@60fps` naturally caps source complexity around `~3.2 Mbps`, reproducing the
    /// rc.4 ceiling-DRS self-lock trap!).
    source_max_bpp_millibits: Option<u32>,
    /// Optional fixed source bitrate ceiling in kbps (e.g. `1_500` for 12% low-utilization stream
    /// with periodic 1s IDR spikes).
    source_max_kbps: Option<u32>,
    /// Optional `[start_sec, end_sec)` window during which `source_max_kbps` applies (`None` = whole run).
    source_max_kbps_window: Option<(f64, f64)>,
    /// When `true`, negotiate legacy `v1` capabilities (no `RX_COUNTERS` trailer, no `0x1D` probe pads).
    peer_v1_mode: bool,
    channel_phases: Vec<ChannelPhase>,
    scene_phases: Vec<ScenePhase>,
}

impl Default for ExamConfig {
    fn default() -> Self {
        Self {
            name: "unnamed",
            seed: 0x5645_0001,
            total_secs: 60.0,
            warmup_secs: 3.0,
            base_width: 2600,
            base_height: 1200,
            max_fps: 60,
            initial_kbps: 8_000,
            max_kbps: 50_000,
            routing_policy: RtcRoutingPolicy::ForceRtcIfNegotiated,
            encoder_overshoot: 1.35,
            idr_multiplier: 6.0,
            idr_min_bytes: 55_000,
            idr_max_bytes: 120_000,
            gop_frames: 600,
            audio_kbps: 128,
            audio_burst_period_ms: 20,
            gamepad_ull: true,
            enable_resolution_ladder: false,
            use_bpp_drs_ladder: false,
            source_fps_cap: None,
            encoder_vbv_lag_ms: 0,
            encoder_floor_kbps: 0,
            source_max_bpp_millibits: None,
            source_max_kbps: None,
            source_max_kbps_window: None,
            peer_v1_mode: false,
            channel_phases: vec![ChannelPhase::clean(0.0, 4_500_000.0, 20 * 1080, 35.0)],
            scene_phases: vec![ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            }],
        }
    }
}

#[derive(Clone, Debug)]
struct InFlightPacket {
    deliver_at: Instant,
    order_seq: u64,
    bytes: Bytes,
    is_audio: bool,
    audio_pts_us: u64,
}

impl PartialEq for InFlightPacket {
    fn eq(&self, other: &Self) -> bool {
        self.deliver_at == other.deliver_at && self.order_seq == other.order_seq
    }
}
impl Eq for InFlightPacket {}
impl PartialOrd for InFlightPacket {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for InFlightPacket {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deliver_at
            .cmp(&other.deliver_at)
            .then_with(|| self.order_seq.cmp(&other.order_seq))
    }
}

/// Mirror of Android's current `DirectAudioIngress` adaptive ring model (`android_aaudio.rs`)
/// so the exam suite measures real audio underruns caused by 20ms WASAPI bursts + WAN jitter.
struct AudioRingSim {
    target_ms: f64,
    soft_extra_ms: f64,
    burst_cadence_ms: f64,
    buffered_ms: f64,
    tracker: AdaptiveAudioJitterTracker,
    pending_underrun_delta: u64,
    last_drain_ms: f64,
    started: bool,
    underruns: u64,
    packets_received: u64,
}

impl AudioRingSim {
    fn new() -> Self {
        Self {
            target_ms: AUDIO_ADAPTIVE_MIN_TARGET_MS as f64,
            soft_extra_ms: 16.0,
            burst_cadence_ms: 10.0,
            buffered_ms: 0.0,
            tracker: AdaptiveAudioJitterTracker::new(),
            pending_underrun_delta: 0,
            last_drain_ms: 0.0,
            started: false,
            underruns: 0,
            packets_received: 0,
        }
    }

    fn drain_to(&mut self, now_ms: f64) {
        if !self.started {
            self.last_drain_ms = self.last_drain_ms.max(now_ms);
            return;
        }
        if now_ms <= self.last_drain_ms {
            return;
        }
        let dt = now_ms - self.last_drain_ms;
        self.last_drain_ms = now_ms;
        if dt <= 0.0 {
            return;
        }
        if self.buffered_ms >= dt {
            self.buffered_ms -= dt;
        } else {
            let deficit = dt - self.buffered_ms;
            self.buffered_ms = 0.0;
            let cb_misses = (deficit / 10.0).ceil().max(1.0) as u64;
            self.underruns += cb_misses;
            self.pending_underrun_delta = self.pending_underrun_delta.saturating_add(cb_misses);
            // Mirror AAudio WAN re-priming (`android_aaudio.rs`): on WAN jitter cushion (>= 20ms),
            // re-arm `started = false` after an underrun so the ring refills cleanly to `target_ms`
            // instead of riding empty and repeating micro-underruns.
            if self.target_ms >= 20.0 {
                self.started = false;
            }
        }
    }

    fn on_packet(&mut self, now_ms: f64, pts_ms: f64, frame_dur_ms: f64, count_stats: bool) {
        if count_stats {
            self.drain_to(now_ms);
        } else {
            self.last_drain_ms = now_ms;
        }
        let underrun_delta = std::mem::take(&mut self.pending_underrun_delta);
        let (target_ms, soft_extra_ms) = self.tracker.observe(
            (pts_ms * 1000.0).round() as u64,
            now_ms.round() as u64,
            false,
            underrun_delta,
        );
        self.target_ms = target_ms as f64;
        self.soft_extra_ms = soft_extra_ms as f64;
        self.burst_cadence_ms = self.tracker.burst_cadence_ms() as f64;

        self.buffered_ms += frame_dur_ms;
        if !self.started && self.buffered_ms >= self.target_ms {
            self.started = true;
            self.last_drain_ms = now_ms;
        }
        let trim_extra = (self.soft_extra_ms / 2.0).clamp(6.0, 18.0);
        let trim_ceil = self.target_ms + self.soft_extra_ms;
        if self.buffered_ms > trim_ceil {
            // Smooth ~3% soft-catchup decimation (mirroring android_aaudio.rs) instead of
            // cliff-dropping buffer right before a late burst arrives.
            self.buffered_ms = (self.buffered_ms - 1.5).max(self.target_ms + trim_extra);
        }
        let hard_ceil = (self.target_ms + 75.0).clamp(80.0, 175.0);
        if self.buffered_ms > hard_ceil {
            self.buffered_ms =
                (self.target_ms + trim_extra).min(AUDIO_ADAPTIVE_MAX_TARGET_MS as f64 + 18.0);
        }
        if count_stats {
            self.packets_received += 1;
        }
    }
}

/// Mirrors current production Windows `EncodeResolutionLadder` (3s cooldown, 6 Mbps upscale floor)
/// so E01/E12 measure real MFT restart thrashing.
struct LegacyResolutionLadderSim {
    rungs: Vec<u16>,
    rung_idx: usize,
    congested_since: Option<Instant>,
    healthy_since: Option<Instant>,
    last_step_at: Option<Instant>,
    restarts: u64,
}

impl LegacyResolutionLadderSim {
    fn new(base_long: u16) -> Self {
        let mut rungs = vec![base_long];
        for cand in [1920u16, 1600u16, 1280u16] {
            if cand < base_long {
                rungs.push(cand);
            }
        }
        Self {
            rungs,
            rung_idx: 0,
            congested_since: None,
            healthy_since: None,
            last_step_at: None,
            restarts: 0,
        }
    }

    fn on_tick(&mut self, now: Instant, target_kbps: u32, loss_rate: f64) -> bool {
        let congested = loss_rate >= 0.03 || target_kbps <= 3_500;
        let healthy = loss_rate <= 0.005 && target_kbps >= 6_000;
        let cooldown_ok = self
            .last_step_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(3));
        if congested {
            self.healthy_since = None;
            let since = *self.congested_since.get_or_insert(now);
            if cooldown_ok
                && self.rung_idx + 1 < self.rungs.len()
                && now.saturating_duration_since(since) >= Duration::from_secs(2)
            {
                self.rung_idx += 1;
                self.last_step_at = Some(now);
                self.congested_since = None;
                self.restarts += 1;
                return true;
            }
        } else if healthy {
            self.congested_since = None;
            let since = *self.healthy_since.get_or_insert(now);
            if cooldown_ok
                && self.rung_idx > 0
                && now.saturating_duration_since(since) >= Duration::from_secs(8)
            {
                self.rung_idx -= 1;
                self.last_step_at = Some(now);
                self.healthy_since = None;
                self.restarts += 1;
                return true;
            }
        } else {
            self.congested_since = None;
            self.healthy_since = None;
        }
        false
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct PhaseSnapshot {
    t_sec: f64,
    wire_budget_kbps: u32,
    target_kbps: u32,
    target_fps: u8,
    fec_pct: u8,
    loss_rate: f64,
    acked_kbps: Option<u32>,
    pacer_delay_ms: u32,
    pli_total: u64,
    enc_gain_ewma: f64,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct ExamReport {
    name: &'static str,
    measure_secs: f64,
    active_measure_secs: f64,
    delivered_frames: u64,
    active_delivered_frames: u64,
    delivered_fps: f64,
    active_delivered_fps: f64,
    pli_total: u64,
    pli_measured: u64,
    sent_dgrams: u64,
    tail_dropped_dgrams: u64,
    wireless_dropped_dgrams: u64,
    steady_tail_loss_pct: f64,
    steady_total_loss_pct: f64,
    goodput_kbps: f64,
    wire_utilization_pct: f64,
    p95_frame_e2e_ms: f64,
    p95_queue_delay_ms: f64,
    max_freeze_ms: f64,
    freezes_gt_150ms: u64,
    capture_opportunities: u64,
    capture_ingress_skips: u64,
    capture_ingress_skip_pct: f64,
    fec_loss_ticks: u64,
    fec_zero_during_loss_ticks: u64,
    fec_zero_during_loss_pct: f64,
    min_wire_budget_kbps: u32,
    max_wire_budget_kbps: u32,
    min_target_kbps: u32,
    max_target_kbps: u32,
    final_target_kbps: u32,
    final_target_fps: u8,
    max_target_fps: u8,
    final_drs_long_edge: u32,
    probe_up_entries: u64,
    max_steady_target_jump_pct: f64,
    resolution_restarts: u64,
    playout_stutter_events: u64,
    max_playout_delay_ms: u32,
    p95_playout_delay_ms: f64,
    audio_underruns: u64,
    parity_shards_measured: u64,
    final_enc_gain_ewma: f64,
    max_enc_gain_ewma: f64,
    micro_probe_stats: vela_transport::rtc::MicroProbeStats,
    probe_pads_received: u64,
    timeline: Vec<PhaseSnapshot>,
}

impl ExamReport {
    fn print_summary(&self) {
        eprintln!(
            "[EXAM:{}] fps={:.1} (active={:.1}) pli={} tail_loss={:.2}% tot_loss={:.2}% \
goodput={:.0}k util={:.0}% p95_e2e={:.1}ms p95_q={:.1}ms max_freeze={:.0}ms frz>150={} \
skip={:.1}% fec0@loss={:.0}% target=[{}..{}->{}]k/{}fps res_rst={} playout_stut={} aud_under={}",
            self.name,
            self.delivered_fps,
            self.active_delivered_fps,
            self.pli_measured,
            self.steady_tail_loss_pct,
            self.steady_total_loss_pct,
            self.goodput_kbps,
            self.wire_utilization_pct,
            self.p95_frame_e2e_ms,
            self.p95_queue_delay_ms,
            self.max_freeze_ms,
            self.freezes_gt_150ms,
            self.capture_ingress_skip_pct,
            self.fec_zero_during_loss_pct,
            self.min_target_kbps,
            self.max_target_kbps,
            self.final_target_kbps,
            self.final_target_fps,
            self.resolution_restarts,
            self.playout_stutter_events,
            self.audio_underruns,
        );
    }
}

fn active_channel_phase(phases: &[ChannelPhase], t_sec: f64) -> &ChannelPhase {
    let mut best = &phases[0];
    for p in phases {
        if p.start_sec <= t_sec {
            best = p;
        } else {
            break;
        }
    }
    best
}

fn active_scene_kind(phases: &[ScenePhase], t_sec: f64) -> SceneKind {
    let mut best = phases[0].kind;
    for p in phases {
        if p.start_sec <= t_sec {
            best = p.kind;
        } else {
            break;
        }
    }
    best
}

fn build_frame_payload(gop_id: u32, frame_id: u32, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    let seed = ((u64::from(gop_id) << 32) | u64::from(frame_id)).wrapping_mul(0x9E37_79B9);
    for (idx, chunk) in buf.chunks_mut(8).enumerate() {
        let v = seed.wrapping_add((idx as u64).wrapping_mul(0x517C_C1B7));
        let b = v.to_le_bytes();
        let n = chunk.len();
        chunk.copy_from_slice(&b[..n]);
    }
    buf
}

fn run_closed_loop_exam(cfg: &ExamConfig) -> ExamReport {
    let t0 = Instant::now();
    let measure_start = t0 + Duration::from_secs_f64(cfg.warmup_secs);
    let sim_stop = t0 + Duration::from_secs_f64(cfg.total_secs);
    let sim_drain = sim_stop + Duration::from_millis(600);

    let mut sender = RtcSenderEngine::new(
        cfg.initial_kbps,
        cfg.max_kbps,
        cfg.max_fps,
        cfg.routing_policy,
        t0,
    );
    if cfg.peer_v1_mode {
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION_V1,
            RTC_MAX_DATAGRAM_BYTES as u16,
            RTC_FEC_XOR | RTC_FEC_RS_GF256,
            true,
        );
    } else {
        sender.set_peer_capabilities_header(vela_protocol::RtcCapabilitiesHeader {
            version: RTC_PROTOCOL_VERSION,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
            adaptive_enabled: true,
            feature_flags: vela_protocol::RTC_CAPS_FLAG_RX_COUNTERS
                | vela_protocol::RTC_CAPS_FLAG_PROBE_PAD,
        });
    }
    if cfg.audio_kbps > 0 {
        sender.set_audio_bitrate_kbps(cfg.audio_kbps);
    }

    let init_ch = &cfg.channel_phases[0];
    let init_rtt = Duration::from_secs_f64(init_ch.base_rtt_ms / 1000.0);
    if matches!(cfg.routing_policy, RtcRoutingPolicy::ForceRtcIfNegotiated) {
        let _ = sender.evaluate_mode(t0, init_rtt, 0.0, Some(1150));
    } else if init_ch.base_rtt_ms >= 20.0 {
        // Trigger WAN Auto entry cleanly just like real WAN sessions.
        let _ = sender.evaluate_mode(t0, init_rtt, 0.025, Some(1150));
        let _ = sender.evaluate_mode(
            t0 + Duration::from_millis(1_500),
            init_rtt,
            0.025,
            Some(1150),
        );
    }

    let mut receiver = RtcReceiverEngine::new(t0);
    receiver.set_emit_rx_counters_v2(!cfg.peer_v1_mode);
    let mut playout = AdaptivePlayoutPacer::new(u32::from(cfg.max_fps));
    let mut audio_ring = AudioRingSim::new();
    let mut legacy_ladder =
        LegacyResolutionLadderSim::new(cfg.base_width.max(cfg.base_height) as u16);
    let mut bpp_drs = BppDrsController::new_smooth_motion(
        cfg.base_width,
        cfg.base_height,
        u32::from(cfg.max_fps),
    );
    let mut bpp_last_long = cfg.base_width.max(cfg.base_height);
    let mut bpp_restarts = 0u64;

    let mut rng = SplitMix64::new(cfg.seed);
    let mut ge_phase_idx: usize = usize::MAX;
    let mut ge_loss = GilbertElliottLoss::new(0.0, 1.0, cfg.seed ^ 0xA5A5_5A5A);

    let mut fwd_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut rev_q: BinaryHeap<Reverse<InFlightPacket>> = BinaryHeap::new();
    let mut queue_drain_at = t0;
    let mut wire_order = 0u64;

    let mut now = t0;
    let mut next_frame_at = t0;
    let mut next_audio_at = t0;
    let mut next_fb_poll = t0 + Duration::from_millis(10);
    let mut next_tick_at = t0 + Duration::from_millis(250);
    let mut capture_paused_until: Option<Instant> = None;

    let mut gop_id = 1u32;
    let mut frame_id = 0u32;
    let mut frames_in_gop = 0u32;
    let mut force_next_idr = true;
    let mut last_encoded_at = t0;
    let mut audio_pts_us = 0u64;
    let mut last_pli_seen = 0u64;

    let mut frame_send_times: HashMap<(u32, u32), Instant> = HashMap::new();
    let mut frame_e2e_ms: Vec<f64> = Vec::new();
    let mut queue_delays_ms: Vec<f64> = Vec::new();
    let mut delivered_frames = 0u64;
    let mut active_delivered_frames = 0u64;
    let mut last_active_render_ns: Option<i64> = None;
    let mut max_freeze_ms = 0.0f64;
    let mut freezes_gt_150ms = 0u64;
    let mut playout_stutter_events = 0u64;
    let mut max_playout_delay_ms = 0u32;
    let mut applied_playout_delays_ms: Vec<f64> = Vec::new();

    let mut sent_dgrams = 0u64;
    let mut tail_dropped_dgrams = 0u64;
    let mut wireless_dropped_dgrams = 0u64;
    let mut steady_media_bytes = 0u64;
    let mut steady_capacity_bytes = 0.0f64;
    let mut active_measure_secs = 0.0f64;
    let mut prev_tick_t = t0;

    let mut capture_opportunities = 0u64;
    let mut capture_ingress_skips = 0u64;
    let mut fec_loss_ticks = 0u64;
    let mut fec_zero_during_loss_ticks = 0u64;
    let mut pli_at_measure_start = 0u64;
    let mut parity_at_measure_start = 0u64;
    let mut probes_at_measure_start = 0u64;
    let mut recorded_measure_start = false;

    let mut min_wire_budget_kbps = u32::MAX;
    let mut max_wire_budget_kbps = 0u32;
    let mut min_target_kbps = u32::MAX;
    let mut max_target_kbps = 0u32;
    let mut max_target_fps = 0u8;
    let mut max_enc_gain_ewma = 1.0f64;
    let mut prev_steady_target_kbps: Option<(u32, u32)> = None;
    let mut max_steady_target_jump_pct = 0.0f64;
    let mut enc_effective_kbps = f64::from(cfg.initial_kbps.max(cfg.encoder_floor_kbps));
    let mut enc_last_update_at = t0;
    let mut timeline: Vec<PhaseSnapshot> = Vec::new();
    let mut next_snapshot_sec = 1.0f64;

    loop {
        let mut made_progress = false;
        let t_sec = now.saturating_duration_since(t0).as_secs_f64();
        let ch = active_channel_phase(&cfg.channel_phases, t_sec);
        let scene = active_scene_kind(&cfg.scene_phases, t_sec);

        // Re-seed Gilbert-Elliott whenever channel phase changes.
        let cur_phase_idx = cfg
            .channel_phases
            .iter()
            .rposition(|p| p.start_sec <= t_sec)
            .unwrap_or(0);
        if cur_phase_idx != ge_phase_idx {
            ge_phase_idx = cur_phase_idx;
            ge_loss = GilbertElliottLoss::new(
                ch.wireless_loss_rate,
                ch.wireless_mean_burst,
                cfg.seed ^ ((cur_phase_idx as u64 + 1) * 0x9E37_79B9),
            );
        }

        let in_measure = now >= measure_start && now < sim_stop;
        if in_measure && !recorded_measure_start {
            recorded_measure_start = true;
            let tel = sender.telemetry();
            pli_at_measure_start = tel.pli_received;
            parity_at_measure_start = tel.parity_shards_enqueued;
            probes_at_measure_start = sender.micro_probe_count();
        }

        // Instantaneous one-way propagation + jitter + periodic 5G scheduling spike.
        let compute_one_way = |rng: &mut SplitMix64, t_ms: u64, ch: &ChannelPhase| -> Duration {
            let half = ch.base_rtt_ms * 0.5;
            let jitter = if ch.jitter_one_way_ms > 0.0 {
                (rng.next_f64() * 2.0 - 1.0) * ch.jitter_one_way_ms
            } else {
                0.0
            };
            let spike = match ch.radio_spike_interval_ms {
                Some(intv) if intv > 0 && (t_ms % intv) < 25 => ch.radio_spike_ms,
                _ => 0.0,
            };
            Duration::from_secs_f64(((half + jitter + spike).max(0.5)) / 1000.0)
        };

        let est_rtt = Duration::from_secs_f64(ch.base_rtt_ms / 1000.0);

        // 1. Periodic 250ms control & telemetry accounting tick.
        if next_tick_at <= now && now < sim_stop {
            made_progress = true;
            let dt_s = now.saturating_duration_since(prev_tick_t).as_secs_f64();
            prev_tick_t = now;
            if in_measure && !ch.blackout && scene != SceneKind::StaticIdle {
                if ch.bottleneck_bps > 0.0 {
                    steady_capacity_bytes += (ch.bottleneck_bps / 8.0) * dt_s;
                }
                active_measure_secs += dt_s;
            }
            let tel = sender.telemetry();
            let wire_budget = sender
                .rate_ctrl()
                .wire_budget_kbps(sender.video_transport_mode());
            if in_measure {
                min_wire_budget_kbps = min_wire_budget_kbps.min(wire_budget);
                max_wire_budget_kbps = max_wire_budget_kbps.max(wire_budget);
                min_target_kbps = min_target_kbps.min(tel.target_bitrate_kbps);
                max_target_kbps = max_target_kbps.max(tel.target_bitrate_kbps);
                max_target_fps = max_target_fps.max(tel.target_fps);
                max_enc_gain_ewma = max_enc_gain_ewma.max(tel.enc_gain_ewma);
                if !ch.blackout
                    && scene != SceneKind::StaticIdle
                    && tel.active_loss_rate() <= 0.01
                    && t_sec >= cfg.warmup_secs + 4.0
                {
                    if let Some((prev_wire, prev_t)) = prev_steady_target_kbps
                        && prev_t > 0
                        && prev_wire == wire_budget
                    {
                        let jump = (tel.target_bitrate_kbps.abs_diff(prev_t) as f64
                            / f64::from(prev_t))
                            * 100.0;
                        if jump > max_steady_target_jump_pct {
                            max_steady_target_jump_pct = jump;
                        }
                    }
                    prev_steady_target_kbps = Some((wire_budget, tel.target_bitrate_kbps));
                } else {
                    prev_steady_target_kbps = None;
                }
                if tel.active_loss_rate() > 0.025 && !ch.blackout && scene != SceneKind::StaticIdle
                {
                    fec_loss_ticks += 1;
                    if tel.fec_overhead_pct == 0 {
                        fec_zero_during_loss_ticks += 1;
                    }
                }
            }
            if cfg.enable_resolution_ladder && !ch.blackout {
                let restarted = if cfg.use_bpp_drs_ladder {
                    let media_budget = wire_budget.saturating_sub(cfg.audio_kbps).max(600);
                    let adv = bpp_drs.update(media_budget, scene == SceneKind::StaticIdle, now);
                    if adv.max_long_edge != bpp_last_long {
                        bpp_last_long = adv.max_long_edge;
                        bpp_restarts += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    legacy_ladder.on_tick(now, tel.target_bitrate_kbps, tel.active_loss_rate())
                };
                if restarted {
                    // Real Windows MFT+DXGI resolution restart pauses capture ~120ms and forces IDR.
                    capture_paused_until = Some(now + Duration::from_millis(120));
                    force_next_idr = true;
                }
            }
            if t_sec >= next_snapshot_sec {
                timeline.push(PhaseSnapshot {
                    t_sec,
                    wire_budget_kbps: wire_budget,
                    target_kbps: tel.target_bitrate_kbps,
                    target_fps: tel.target_fps,
                    fec_pct: tel.fec_overhead_pct,
                    loss_rate: tel.active_loss_rate(),
                    acked_kbps: tel.acked_receive_kbps,
                    pacer_delay_ms: sender.pacer_queue_delay_ms(),
                    pli_total: tel.pli_received,
                    enc_gain_ewma: tel.enc_gain_ewma,
                });
                next_snapshot_sec += 1.0;
            }
            next_tick_at += Duration::from_millis(250);
        }

        // 2. Host audio co-traffic (WASAPI burst cadence sharing the exact same bottleneck queue!).
        while cfg.audio_kbps > 0 && next_audio_at <= now && next_audio_at < sim_stop {
            made_progress = true;
            let burst_ms = cfg.audio_burst_period_ms.max(10);
            let frames_in_burst = (burst_ms / 10).max(1);
            // Each 10ms Opus frame at audio_kbps + ~40B framing/RED header.
            let bytes_per_10ms = ((u64::from(cfg.audio_kbps) * 1000 / 8) / 100) as usize + 40;
            for _ in 0..frames_in_burst {
                audio_pts_us += 10_000;
                if !ch.blackout && !ge_loss.should_drop() {
                    let drop_tail = if ch.bottleneck_bps > 0.0 && ch.queue_cap_bytes > 0 {
                        let q_secs = queue_drain_at.saturating_duration_since(now).as_secs_f64();
                        let q_bytes = (q_secs * (ch.bottleneck_bps / 8.0)).ceil() as usize;
                        q_bytes + bytes_per_10ms > ch.queue_cap_bytes
                    } else {
                        false
                    };
                    if !drop_tail {
                        let tx_end = if ch.bottleneck_bps > 0.0 {
                            let tx_start = queue_drain_at.max(now);
                            let ser = Duration::from_secs_f64(
                                (bytes_per_10ms as f64 * 8.0) / ch.bottleneck_bps,
                            );
                            queue_drain_at = tx_start + ser;
                            queue_drain_at
                        } else {
                            now
                        };
                        let one_way = compute_one_way(&mut rng, (t_sec * 1000.0) as u64, ch);
                        wire_order += 1;
                        fwd_q.push(Reverse(InFlightPacket {
                            deliver_at: tx_end + one_way,
                            order_seq: wire_order,
                            bytes: Bytes::new(),
                            is_audio: true,
                            audio_pts_us,
                        }));
                    }
                }
            }
            next_audio_at += Duration::from_millis(burst_ms);
        }

        // 3. Video capture + realistic overshooting hardware encoder + pacer ingress backpressure.
        while next_frame_at <= now && next_frame_at < sim_stop {
            made_progress = true;
            let tel = sender.telemetry();
            if tel.pli_received > last_pli_seen {
                last_pli_seen = tel.pli_received;
                force_next_idr = true;
            }
            let abr_effective_fps = if cfg.enable_resolution_ladder && cfg.use_bpp_drs_ladder {
                bpp_drs
                    .current_advice(tel.target_bitrate_kbps)
                    .target_fps
                    .min(u32::from(tel.target_fps.max(15)))
            } else {
                u32::from(tel.target_fps.max(15))
            };
            let effective_fps = cfg.source_fps_cap.map_or(abr_effective_fps, |cap| {
                abr_effective_fps.min(u32::from(cap))
            });
            let cmd_clamped_kbps = f64::from(tel.target_bitrate_kbps.max(cfg.encoder_floor_kbps));
            if cfg.encoder_vbv_lag_ms > 0 {
                let dt_ms = now
                    .saturating_duration_since(enc_last_update_at)
                    .as_secs_f64()
                    * 1000.0;
                enc_last_update_at = now;
                let alpha = 1.0 - (-dt_ms / (cfg.encoder_vbv_lag_ms as f64)).exp();
                enc_effective_kbps += (cmd_clamped_kbps - enc_effective_kbps) * alpha;
            } else {
                enc_effective_kbps = cmd_clamped_kbps;
                enc_last_update_at = now;
            }
            let paused = capture_paused_until.is_some_and(|u| now < u);
            if !paused {
                let is_idr = force_next_idr || frames_in_gop >= cfg.gop_frames;
                let q_delay = sender.pacer_ingress_backlog_delay_ms();
                // Exact mirror of windows/src/capture/mod.rs `should_skip_capture_ingress_for_pacer_for_fps`:
                let skip_thresh_ms = if effective_fps <= 35 { 75 } else { 38 };
                let max_skip_ms = if effective_fps <= 35 { 120 } else { 67 };
                let since_last = now.saturating_duration_since(last_encoded_at);
                let skip_ingress = !is_idr
                    && q_delay > skip_thresh_ms
                    && since_last < Duration::from_millis(max_skip_ms);

                if in_measure && scene != SceneKind::StaticIdle {
                    capture_opportunities += 1;
                    if skip_ingress {
                        capture_ingress_skips += 1;
                    }
                }

                if !skip_ingress {
                    if is_idr && frame_id > 0 {
                        gop_id = gop_id.wrapping_add(1);
                        frames_in_gop = 0;
                    }
                    force_next_idr = false;

                    // Realistic hardware encoder byte model:
                    // - StaticIdle emits ~150 kbps (app-limited desktop / game menu).
                    // - ActiveMotion emits `target * encoder_overshoot` (Windows MFT +35..65% overshoot + VBV ripple!).
                    // - HighMotionBurst adds +25% transient complexity.
                    let payload_len = match scene {
                        SceneKind::StaticIdle => {
                            if is_idr {
                                (cfg.idr_min_bytes / 2).clamp(12_000, 32_000)
                            } else {
                                // ~120-200 kbps static screen (~400-800 B/frame)
                                (350.0 + rng.next_f64() * 350.0) as usize
                            }
                        }
                        SceneKind::ActiveMotion | SceneKind::HighMotionBurst => {
                            let burst_mult = if scene == SceneKind::HighMotionBurst {
                                1.25
                            } else {
                                1.0
                            };
                            let vbv_ripple = rng.next_range(0.88, 1.16);
                            let mut capped_enc_kbps = enc_effective_kbps;
                            if let Some(max_bpp) = cfg.source_max_bpp_millibits {
                                let (sw, sh) = BppDrsController::scaled_dimensions_for_long_edge(
                                    cfg.base_width,
                                    cfg.base_height,
                                    bpp_last_long,
                                );
                                let cap_kbps = (f64::from(sw)
                                    * f64::from(sh)
                                    * f64::from(effective_fps.max(1))
                                    * f64::from(max_bpp))
                                    / 1_000_000.0;
                                capped_enc_kbps = capped_enc_kbps.min(cap_kbps.max(400.0));
                            }
                            if let Some(src_cap) = cfg.source_max_kbps {
                                let now_secs = now.saturating_duration_since(t0).as_secs_f64();
                                let in_cap_window = cfg
                                    .source_max_kbps_window
                                    .is_none_or(|(s, e)| now_secs >= s && now_secs < e);
                                if in_cap_window {
                                    capped_enc_kbps = capped_enc_kbps.min(f64::from(src_cap));
                                }
                            }
                            let base_frame_bytes = ((capped_enc_kbps * 1000.0 / 8.0)
                                / f64::from(effective_fps.max(1)))
                                * cfg.encoder_overshoot
                                * burst_mult
                                * vbv_ripple;
                            if is_idr {
                                (base_frame_bytes * cfg.idr_multiplier)
                                    .round()
                                    .clamp(cfg.idr_min_bytes as f64, cfg.idr_max_bytes as f64)
                                    as usize
                            } else {
                                base_frame_bytes.round().clamp(1_200.0, 120_000.0) as usize
                            }
                        }
                    };

                    let header = VideoFrameHeader {
                        gop_id,
                        frame_id,
                        pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                        width: cfg.base_width as u16,
                        height: cfg.base_height as u16,
                        codec: VideoCodec::Hevc,
                        flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
                    };
                    let payload = build_frame_payload(gop_id, frame_id, payload_len);
                    frame_send_times.insert((gop_id, frame_id), now);
                    if sender
                        .enqueue_video_frame(&header, &payload, now)
                        .expect("exam enqueue")
                    {
                        force_next_idr = true;
                    }
                    last_encoded_at = now;
                    frame_id = frame_id.wrapping_add(1);
                    frames_in_gop += 1;
                }
            }
            next_frame_at += Duration::from_secs_f64(1.0 / f64::from(effective_fps.max(1)));
        }

        // 4. Poll paced datagrams from VelaRtc sender into the physical channel.
        while let Some(dgram) = sender.poll_next_datagram(now).expect("exam poll") {
            made_progress = true;
            assert!(
                dgram.len() <= RTC_MAX_DATAGRAM_BYTES,
                "{}: wire datagram {} > {}",
                cfg.name,
                dgram.len(),
                RTC_MAX_DATAGRAM_BYTES
            );
            if in_measure {
                sent_dgrams += 1;
            }
            if ch.blackout {
                if in_measure {
                    wireless_dropped_dgrams += 1;
                }
                continue;
            }
            if ch.bottleneck_bps > 0.0 && ch.queue_cap_bytes > 0 {
                let queued_secs = queue_drain_at.saturating_duration_since(now).as_secs_f64();
                let queued_bytes = (queued_secs * (ch.bottleneck_bps / 8.0)).ceil() as usize;
                if queued_bytes + dgram.len() > ch.queue_cap_bytes {
                    if in_measure {
                        tail_dropped_dgrams += 1;
                    }
                    continue;
                }
                if in_measure {
                    queue_delays_ms.push(queued_secs * 1000.0);
                }
            }
            let tx_end = if ch.bottleneck_bps > 0.0 {
                let tx_start = queue_drain_at.max(now);
                let serialize_dur =
                    Duration::from_secs_f64((dgram.len() as f64 * 8.0) / ch.bottleneck_bps);
                queue_drain_at = tx_start + serialize_dur;
                queue_drain_at
            } else {
                now
            };
            if ge_loss.should_drop() {
                if in_measure {
                    wireless_dropped_dgrams += 1;
                }
                continue;
            }
            let one_way = compute_one_way(&mut rng, (t_sec * 1000.0) as u64, ch);
            wire_order += 1;
            fwd_q.push(Reverse(InFlightPacket {
                deliver_at: tx_end + one_way,
                order_seq: wire_order,
                bytes: dgram,
                is_audio: false,
                audio_pts_us: 0,
            }));
        }

        // 5. Deliver forward packets (video shards + audio frames) at receiver.
        while fwd_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = fwd_q.pop().expect("present").0;
            if pkt.is_audio {
                let now_ms = now.saturating_duration_since(t0).as_secs_f64() * 1000.0;
                audio_ring.on_packet(now_ms, pkt.audio_pts_us as f64 / 1000.0, 10.0, in_measure);
                continue;
            }
            if pkt.bytes.first().copied() == Some(vela_protocol::DatagramKind::RtcProbePad as u8) {
                receiver
                    .on_probe_pad_bytes(pkt.bytes, now)
                    .expect("exam probe pad");
            } else if let Some(frame) = receiver.on_shard_bytes(pkt.bytes, now).expect("exam recv")
            {
                let now_ns = now.saturating_duration_since(t0).as_nanos() as i64;
                let render_ts = playout
                    .compute_render_timestamp_ns_with_mode(
                        now_ns,
                        frame.header.pts_us,
                        u32::from(cfg.max_fps),
                        cfg.gamepad_ull,
                        if cfg.gamepad_ull { now_ns } else { 0 },
                    )
                    .unwrap_or(now_ns);
                if in_measure {
                    let applied_delay_ms = ((render_ts - now_ns).max(0) / 1_000_000) as u32;
                    max_playout_delay_ms = max_playout_delay_ms.max(applied_delay_ms);
                    applied_playout_delays_ms.push(f64::from(applied_delay_ms));
                    delivered_frames += 1;
                    if !ch.blackout && scene != SceneKind::StaticIdle {
                        steady_media_bytes += frame.payload.len() as u64;
                    }
                    if let Some(sent_at) =
                        frame_send_times.remove(&(frame.header.gop_id, frame.header.frame_id))
                    {
                        frame_e2e_ms
                            .push(now.saturating_duration_since(sent_at).as_secs_f64() * 1000.0);
                    }
                    if !ch.blackout && scene != SceneKind::StaticIdle {
                        active_delivered_frames += 1;
                        if let Some(prev_ns) = last_active_render_ns {
                            let gap_ms = (render_ts - prev_ns) as f64 / 1_000_000.0;
                            if gap_ms > max_freeze_ms {
                                max_freeze_ms = gap_ms;
                            }
                            if gap_ms > 150.0 {
                                freezes_gt_150ms += 1;
                            }
                            // Visible cadence micro-stutter (> 70ms inter-frame jump during active motion).
                            if gap_ms > 70.0 {
                                playout_stutter_events += 1;
                            }
                        }
                        last_active_render_ns = Some(render_ts);
                    } else {
                        last_active_render_ns = None;
                    }
                }
            }
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, est_rtt)
                .expect("exam fb")
                && !ch.blackout
                && rng.next_f64() >= ch.reverse_loss_rate
            {
                let one_way = compute_one_way(&mut rng, (t_sec * 1000.0) as u64, ch);
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + one_way,
                    order_seq: wire_order,
                    bytes: fb,
                    is_audio: false,
                    audio_pts_us: 0,
                }));
            }
        }

        // 6. Periodic receiver 10ms feedback poll.
        if next_fb_poll <= now {
            made_progress = true;
            if let Some(fb) = receiver
                .poll_feedback_datagram(now, est_rtt)
                .expect("exam periodic fb")
                && !ch.blackout
                && rng.next_f64() >= ch.reverse_loss_rate
            {
                let one_way = compute_one_way(&mut rng, (t_sec * 1000.0) as u64, ch);
                wire_order += 1;
                rev_q.push(Reverse(InFlightPacket {
                    deliver_at: now + one_way,
                    order_seq: wire_order,
                    bytes: fb,
                    is_audio: false,
                    audio_pts_us: 0,
                }));
            }
            next_fb_poll = now + Duration::from_millis(10);
        }

        // 7. Deliver reverse feedback to sender.
        while rev_q.peek().is_some_and(|p| p.0.deliver_at <= now) {
            made_progress = true;
            let pkt = rev_q.pop().expect("present").0;
            let fb = VideoFeedbackDatagram::decode(&pkt.bytes).expect("decode fb");
            // Pass real measured RTT (propagation + instantaneous queue delay).
            let inst_q = queue_drain_at.saturating_duration_since(now);
            let measured_rtt = est_rtt + inst_q;
            let _ = sender.on_feedback(&fb, now, measured_rtt);
            if in_measure {
                max_target_fps = max_target_fps.max(sender.telemetry().target_fps);
            }
        }

        // 8. Advance discrete event clock.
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
        if cfg.audio_kbps > 0 && next_audio_at < sim_stop {
            consider(next_audio_at);
        }
        if next_tick_at < sim_stop {
            consider(next_tick_at);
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
    let measure_secs = (cfg.total_secs - cfg.warmup_secs).max(0.1);
    let steady_tail_loss_pct = if sent_dgrams > 0 {
        (tail_dropped_dgrams as f64 / sent_dgrams as f64) * 100.0
    } else {
        0.0
    };
    let steady_total_loss_pct = if sent_dgrams > 0 {
        ((tail_dropped_dgrams + wireless_dropped_dgrams) as f64 / sent_dgrams as f64) * 100.0
    } else {
        0.0
    };
    let goodput_kbps = (steady_media_bytes as f64 * 8.0) / (measure_secs * 1000.0);
    let wire_utilization_pct = if steady_capacity_bytes > 0.0 {
        (steady_media_bytes as f64 / steady_capacity_bytes) * 100.0
    } else {
        100.0
    };
    let capture_ingress_skip_pct = if capture_opportunities > 0 {
        (capture_ingress_skips as f64 / capture_opportunities as f64) * 100.0
    } else {
        0.0
    };
    let fec_zero_during_loss_pct = if fec_loss_ticks > 0 {
        (fec_zero_during_loss_ticks as f64 / fec_loss_ticks as f64) * 100.0
    } else {
        0.0
    };
    let active_secs = active_measure_secs.max(0.1);

    ExamReport {
        name: cfg.name,
        measure_secs,
        active_measure_secs: active_secs,
        delivered_frames,
        active_delivered_frames,
        delivered_fps: delivered_frames as f64 / measure_secs,
        active_delivered_fps: active_delivered_frames as f64 / active_secs,
        pli_total: tel.pli_received,
        pli_measured: tel.pli_received.saturating_sub(pli_at_measure_start),
        sent_dgrams,
        tail_dropped_dgrams,
        wireless_dropped_dgrams,
        steady_tail_loss_pct,
        steady_total_loss_pct,
        goodput_kbps,
        wire_utilization_pct,
        p95_frame_e2e_ms: percentile(&frame_e2e_ms, 95.0),
        p95_queue_delay_ms: percentile(&queue_delays_ms, 95.0),
        max_freeze_ms,
        freezes_gt_150ms,
        capture_opportunities,
        capture_ingress_skips,
        capture_ingress_skip_pct,
        fec_loss_ticks,
        fec_zero_during_loss_ticks,
        fec_zero_during_loss_pct,
        min_wire_budget_kbps: if min_wire_budget_kbps == u32::MAX {
            tel.target_bitrate_kbps
        } else {
            min_wire_budget_kbps
        },
        max_wire_budget_kbps,
        min_target_kbps: if min_target_kbps == u32::MAX {
            tel.target_bitrate_kbps
        } else {
            min_target_kbps
        },
        max_target_kbps,
        final_target_kbps: tel.target_bitrate_kbps,
        final_target_fps: tel.target_fps,
        max_target_fps: max_target_fps.max(tel.target_fps),
        final_drs_long_edge: bpp_last_long,
        probe_up_entries: sender
            .micro_probe_count()
            .saturating_sub(probes_at_measure_start),
        max_steady_target_jump_pct,
        resolution_restarts: if cfg.use_bpp_drs_ladder {
            bpp_restarts
        } else {
            legacy_ladder.restarts
        },
        playout_stutter_events,
        max_playout_delay_ms,
        p95_playout_delay_ms: percentile(&applied_playout_delays_ms, 95.0),
        audio_underruns: audio_ring.underruns,
        parity_shards_measured: tel
            .parity_shards_enqueued
            .saturating_sub(parity_at_measure_start),
        final_enc_gain_ewma: tel.enc_gain_ewma,
        max_enc_gain_ewma: max_enc_gain_ewma.max(tel.enc_gain_ewma),
        micro_probe_stats: sender.micro_probe_stats(),
        probe_pads_received: receiver.probe_pads_received(),
        timeline,
    }
}

// ===========================================================================
// E01..E13 & E15..E19: Historical-Incident Closed-Loop Discrete-Event Exams
// ===========================================================================

#[test]
fn exam_e01_live_4_5mbps_shallow_policer_mft_overshoot_300s() {
    // Exact replay of 2026-12-29 18:17-18:23 CST live incident:
    // 4.5 Mbps shallow policer (20 pkts), 35ms RTT ± 6ms jitter, Windows MFT +48% overshoot,
    // 128 kbps WASAPI 20ms audio bursts, two 15s static->motion transitions, two WAN glitches,
    // full 300 virtual seconds (5 minutes).
    let mut base = ChannelPhase::clean(0.0, 4_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    base.jitter_one_way_ms = 6.0;

    let mut glitch_spike = base.clone();
    glitch_spike.start_sec = 130.0;
    glitch_spike.base_rtt_ms = 900.0;

    let mut after_spike = base.clone();
    after_spike.start_sec = 131.5;

    let mut blackout = base.clone();
    blackout.start_sec = 240.0;
    blackout.blackout = true;

    let mut after_blackout = base.clone();
    after_blackout.start_sec = 241.5;

    let cfg = ExamConfig {
        name: "E01_live_4_5M_300s",
        seed: 0xE001_2026,
        total_secs: 300.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 8_000,
        encoder_overshoot: 1.48,
        idr_multiplier: 6.5,
        idr_min_bytes: 60_000,
        idr_max_bytes: 120_000,
        audio_kbps: 128,
        audio_burst_period_ms: 20,
        gamepad_ull: true,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        channel_phases: vec![base, glitch_spike, after_spike, blackout, after_blackout],
        scene_phases: vec![
            ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 70.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 85.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 95.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 180.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 195.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 205.0,
                kind: SceneKind::ActiveMotion,
            },
        ],
        ..Default::default()
    };

    let r = run_closed_loop_exam(&cfg);
    r.print_summary();

    assert!(
        r.pli_measured <= 5,
        "E01: 5-min 4.5M policer must not hit PLI storms (live had 41), got pli={}",
        r.pli_measured
    );
    assert!(
        r.steady_tail_loss_pct < 3.0,
        "E01: self-inflicted tail loss must stay < 3.0%, got {:.2}%",
        r.steady_tail_loss_pct
    );
    assert!(
        r.active_delivered_fps >= 45.0,
        "E01: active FPS must stay >= 45 fps (live dropped to 16-30), got {:.1}",
        r.active_delivered_fps
    );
    assert!(
        r.capture_ingress_skip_pct < 5.0,
        "E01: pacer ingress skips must stay < 5%, got {:.1}%",
        r.capture_ingress_skip_pct
    );
    assert!(
        r.fec_zero_during_loss_pct < 15.0,
        "E01: FEC must not zero out during active loss, got {:.1}% zero ticks",
        r.fec_zero_during_loss_pct
    );
    assert!(
        r.wire_utilization_pct >= 50.0,
        "E01: must utilize >= 50% of 4.5M link without starving, got {:.1}%",
        r.wire_utilization_pct
    );
    assert!(
        r.resolution_restarts <= 2,
        "E01: resolution restarts must stay <= 2 across 5 min (live had 6 in 63s), got {}",
        r.resolution_restarts
    );
}

#[test]
fn exam_e02_3mbps_shallow_policer_16pkts_60s_beyond_cooldown() {
    let ch = ChannelPhase::clean(0.0, 3_000_000.0, 16 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let cfg = ExamConfig {
        name: "E02_3M_16pkt_60s",
        seed: 0xE002_0001,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 4_000,
        encoder_overshoot: 1.35,
        idr_min_bytes: 45_000,
        idr_max_bytes: 85_000,
        audio_kbps: 128,
        channel_phases: vec![ch],
        ..Default::default()
    };
    let r = run_closed_loop_exam(&cfg);
    r.print_summary();

    assert!(
        r.steady_tail_loss_pct < 3.0,
        "E02 tail loss {:.2}% >= 3%",
        r.steady_tail_loss_pct
    );
    assert!(r.pli_measured <= 1, "E02 pli {} > 1", r.pli_measured);
    assert!(
        r.goodput_kbps >= 1_700.0,
        "E02 goodput {:.0}k < 1700k",
        r.goodput_kbps
    );
    assert!(
        r.active_delivered_fps >= 40.0,
        "E02 fps {:.1} < 40",
        r.active_delivered_fps
    );
    assert!(
        r.capture_ingress_skip_pct < 5.0,
        "E02 skips {:.1}% >= 5%",
        r.capture_ingress_skip_pct
    );
}

#[test]
fn exam_e03_static_20s_to_high_motion_dual_bottleneck_vs_fiber() {
    // Part A: 28ms RTT with 4.5 Mbps shallow policer + 20s static pause -> sudden burst.
    let cfg_limited = ExamConfig {
        name: "E03a_static20s_4_5M",
        seed: 0xE003_A001,
        total_secs: 50.0,
        warmup_secs: 2.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.40,
        channel_phases: vec![ChannelPhase::clean(
            0.0,
            4_500_000.0,
            20 * RTC_MAX_DATAGRAM_BYTES,
            28.0,
        )],
        scene_phases: vec![
            ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 12.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 32.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 40.0,
                kind: SceneKind::ActiveMotion,
            },
        ],
        ..Default::default()
    };
    let ra = run_closed_loop_exam(&cfg_limited);
    ra.print_summary();

    // Part B: 28ms RTT with 50 Mbps open fiber + 20s static pause -> sudden motion must climb fast!
    let cfg_fiber = ExamConfig {
        name: "E03b_static20s_50M",
        seed: 0xE003_B001,
        total_secs: 50.0,
        warmup_secs: 2.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.25,
        channel_phases: vec![ChannelPhase::clean(
            0.0,
            50_000_000.0,
            200 * RTC_MAX_DATAGRAM_BYTES,
            28.0,
        )],
        scene_phases: vec![
            ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 12.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 32.0,
                kind: SceneKind::ActiveMotion,
            },
        ],
        ..Default::default()
    };
    let rb = run_closed_loop_exam(&cfg_fiber);
    rb.print_summary();

    // Part A invariants: static pause on proven 4.5M link must NEVER inflate to 16M and blow up on motion!
    let max_during_static = ra
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 15.0 && s.t_sec <= 32.0)
        .map(|s| s.target_kbps)
        .max()
        .unwrap_or(0);
    assert!(
        max_during_static <= 6_500,
        "E03a: static idle on proven 4.5M link must not blindly inflate target (got {}kbps)",
        max_during_static
    );
    assert!(
        ra.pli_measured <= 1,
        "E03a: resume blew up with pli={}",
        ra.pli_measured
    );
    assert!(
        ra.steady_tail_loss_pct < 3.5,
        "E03a: tail loss {:.2}% >= 3.5%",
        ra.steady_tail_loss_pct
    );

    // Part B invariants: 50M fiber must recover high bitrate & 60fps cleanly once motion resumes.
    let post_resume_wire = rb
        .timeline
        .iter()
        .find(|s| s.t_sec >= 38.0)
        .map(|s| s.wire_budget_kbps)
        .unwrap_or(0);
    assert!(
        post_resume_wire >= 20_000,
        "E03b: 50M fiber must climb >= 20 Mbps wire budget after motion resumes, got {}kbps",
        post_resume_wire
    );
    assert!(
        rb.active_delivered_fps >= 56.0,
        "E03b: 50M fiber active fps {:.1} < 56",
        rb.active_delivered_fps
    );
}

#[test]
fn exam_e04_deep_buffer_derp_3mbps_512kb_zero_loss_60s() {
    let ch = ChannelPhase::clean(0.0, 3_000_000.0, 512 * 1024, 40.0);
    let cfg = ExamConfig {
        name: "E04_deep_DERP_3M_60s",
        seed: 0xE004_0001,
        total_secs: 60.0,
        warmup_secs: 4.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.35,
        audio_kbps: 128,
        channel_phases: vec![ch],
        ..Default::default()
    };
    let r = run_closed_loop_exam(&cfg);
    r.print_summary();

    assert!(
        r.p95_queue_delay_ms < 45.0,
        "E04: deep buffer p95 queuing delay {:.1}ms >= 45ms",
        r.p95_queue_delay_ms
    );
    assert!(
        r.goodput_kbps >= 1_750.0,
        "E04 goodput {:.0}k < 1750k",
        r.goodput_kbps
    );
    assert!(
        r.pli_measured == 0,
        "E04 zero-loss DERP had pli={}",
        r.pli_measured
    );
    assert!(
        r.active_delivered_fps >= 40.0,
        "E04 fps {:.1} < 40",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e05_5g_periodic_scheduling_spikes_and_jitter_60s() {
    let mut ch = ChannelPhase::clean(0.0, 25_000_000.0, 120 * RTC_MAX_DATAGRAM_BYTES, 60.0);
    ch.jitter_one_way_ms = 12.0;
    ch.radio_spike_interval_ms = Some(500);
    ch.radio_spike_ms = 50.0;
    ch.wireless_loss_rate = 0.005;
    ch.reverse_loss_rate = 0.005;

    let cfg = ExamConfig {
        name: "E05_5G_spikes_60s",
        seed: 0xE005_0001,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 12_000,
        encoder_overshoot: 1.30,
        audio_kbps: 128,
        audio_burst_period_ms: 20,
        gamepad_ull: true,
        channel_phases: vec![ch],
        ..Default::default()
    };
    let r = run_closed_loop_exam(&cfg);
    r.print_summary();

    assert!(
        r.active_delivered_fps >= 56.0,
        "E05 fps {:.1} < 56",
        r.active_delivered_fps
    );
    assert!(
        r.min_wire_budget_kbps >= 10_000,
        "E05 wire budget collapsed to {}k",
        r.min_wire_budget_kbps
    );
    assert!(
        r.goodput_kbps >= 10_000.0,
        "E05 goodput collapsed to {:.0}k",
        r.goodput_kbps
    );
    assert!(r.pli_measured == 0, "E05 pli {} > 0", r.pli_measured);
    assert!(
        r.freezes_gt_150ms == 0,
        "E05 freezes>150ms = {}",
        r.freezes_gt_150ms
    );
}

#[test]
fn exam_e06_high_rtt_random_wireless_loss_150ms_1pct_and_240ms_3pct() {
    let mut ch150 = ChannelPhase::clean(0.0, 30_000_000.0, 200 * RTC_MAX_DATAGRAM_BYTES, 150.0);
    ch150.jitter_one_way_ms = 4.0;
    ch150.wireless_loss_rate = 0.01;
    ch150.reverse_loss_rate = 0.01;
    let r150 = run_closed_loop_exam(&ExamConfig {
        name: "E06a_WAN_150ms_1pct",
        seed: 0xE006_1501,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 12_000,
        encoder_overshoot: 1.30,
        channel_phases: vec![ch150],
        ..Default::default()
    });
    r150.print_summary();

    let mut ch240 = ChannelPhase::clean(0.0, 30_000_000.0, 200 * RTC_MAX_DATAGRAM_BYTES, 240.0);
    ch240.jitter_one_way_ms = 6.0;
    ch240.wireless_loss_rate = 0.03;
    ch240.reverse_loss_rate = 0.02;
    let r240 = run_closed_loop_exam(&ExamConfig {
        name: "E06b_WAN_240ms_3pct",
        seed: 0xE006_2403,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 12_000,
        encoder_overshoot: 1.30,
        channel_phases: vec![ch240],
        ..Default::default()
    });
    r240.print_summary();

    assert!(
        r150.active_delivered_fps >= 55.0,
        "E06a fps {:.1} < 55",
        r150.active_delivered_fps
    );
    assert!(
        r150.min_wire_budget_kbps >= 10_000,
        "E06a wire budget collapsed to {}k",
        r150.min_wire_budget_kbps
    );
    assert!(
        r150.goodput_kbps >= 11_000.0,
        "E06a goodput {:.0}k < 11000k",
        r150.goodput_kbps
    );
    assert!(r150.pli_measured <= 1, "E06a pli={}", r150.pli_measured);

    assert!(
        r240.active_delivered_fps >= 52.0,
        "E06b fps {:.1} < 52",
        r240.active_delivered_fps
    );
    assert!(
        r240.min_wire_budget_kbps >= 9_000,
        "E06b wire budget collapsed to {}k",
        r240.min_wire_budget_kbps
    );
    assert!(
        r240.goodput_kbps >= 9_500.0,
        "E06b goodput {:.0}k < 9500k",
        r240.goodput_kbps
    );
    assert!(r240.pli_measured <= 2, "E06b pli={}", r240.pli_measured);
}

#[test]
fn exam_e07_gilbert_elliott_burst_loss_under_finite_6mbps_cap() {
    // Finite 6.0 Mbps policer + 3% correlated wireless burst loss (B=5) at 60ms RTT.
    // Directly catches `fec_congestion_ratio_cap -> 0%` killing FEC right when burst loss hits!
    let mut ch = ChannelPhase::clean(0.0, 6_000_000.0, 28 * RTC_MAX_DATAGRAM_BYTES, 60.0);
    ch.jitter_one_way_ms = 5.0;
    ch.wireless_loss_rate = 0.03;
    ch.wireless_mean_burst = 5.0;
    ch.reverse_loss_rate = 0.01;

    let r = run_closed_loop_exam(&ExamConfig {
        name: "E07_GE_B5_under_6M_cap",
        seed: 0xE007_0005,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.40,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.fec_zero_during_loss_pct < 15.0,
        "E07: FEC zeroed during {:.1}% of active-loss ticks (byte conservation broken!)",
        r.fec_zero_during_loss_pct
    );
    assert!(
        r.steady_tail_loss_pct < 2.5,
        "E07: self-inflicted tail loss {:.2}% >= 2.5% (FEC overflowed 6M cap!)",
        r.steady_tail_loss_pct
    );
    assert!(r.pli_measured <= 3, "E07 pli {} > 3", r.pli_measured);
    assert!(
        r.active_delivered_fps >= 46.0,
        "E07 fps {:.1} < 46",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e08_blackout_2s_and_2500ms_rtt_spike_recovery() {
    let base = ChannelPhase::clean(0.0, 8_000_000.0, 32 * RTC_MAX_DATAGRAM_BYTES, 40.0);
    let mut blackout = base.clone();
    blackout.start_sec = 15.0;
    blackout.blackout = true;
    let mut rec1 = base.clone();
    rec1.start_sec = 17.0;
    let mut spike = base.clone();
    spike.start_sec = 37.0;
    spike.base_rtt_ms = 2_500.0;
    let mut rec2 = base.clone();
    rec2.start_sec = 39.0;

    let r = run_closed_loop_exam(&ExamConfig {
        name: "E08_blackout_2500ms_rec",
        seed: 0xE008_0001,
        total_secs: 65.0,
        warmup_secs: 3.0,
        initial_kbps: 8_000,
        encoder_overshoot: 1.35,
        channel_phases: vec![base, blackout, rec1, spike, rec2],
        ..Default::default()
    });
    r.print_summary();

    let post_rec1_fps = r
        .timeline
        .iter()
        .find(|s| s.t_sec >= 23.0)
        .map(|s| s.target_fps)
        .unwrap_or(0);
    let post_rec2_wire_kbps = r
        .timeline
        .iter()
        .find(|s| s.t_sec >= 48.0)
        .map(|s| s.wire_budget_kbps)
        .unwrap_or(0);

    assert!(
        post_rec1_fps >= 55,
        "E08: did not recover >= 55fps after blackout (got {post_rec1_fps})"
    );
    assert!(
        post_rec2_wire_kbps >= 5_500,
        "E08: did not recover >= 5.5M wire budget after 2500ms spike (got {post_rec2_wire_kbps}k)"
    );
    assert!(
        r.steady_tail_loss_pct < 3.5,
        "E08 tail loss {:.2}% >= 3.5%",
        r.steady_tail_loss_pct
    );
    assert!(
        r.pli_measured <= 4,
        "E08 post-blackout PLI storm: pli={}",
        r.pli_measured
    );
}

#[test]
fn exam_e09_bandwidth_step_down_20m_to_3_5m_and_back_to_20m() {
    let p1 = ChannelPhase::clean(0.0, 20_000_000.0, 64 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let p2 = ChannelPhase::clean(20.0, 3_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let p3 = ChannelPhase::clean(50.0, 20_000_000.0, 64 * RTC_MAX_DATAGRAM_BYTES, 35.0);

    let r = run_closed_loop_exam(&ExamConfig {
        name: "E09_step_20M_3_5M_20M",
        seed: 0xE009_0001,
        total_secs: 90.0,
        warmup_secs: 3.0,
        initial_kbps: 16_000,
        encoder_overshoot: 1.35,
        channel_phases: vec![p1, p2, p3],
        ..Default::default()
    });
    r.print_summary();

    // Must converge down cleanly during [24..50s] without crashing every 5s.
    let low_phase_max_kbps = r
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 25.0 && s.t_sec <= 49.0)
        .map(|s| s.wire_budget_kbps)
        .max()
        .unwrap_or(0);
    // Must probe back up once bandwidth returns at t=50s.
    let high_phase_recovered = r
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 62.0)
        .map(|s| s.wire_budget_kbps)
        .max()
        .unwrap_or(0);

    assert!(
        low_phase_max_kbps <= 4_800,
        "E09: low 3.5M phase kept overshooting ceiling (max wire budget {}kbps)",
        low_phase_max_kbps
    );
    assert!(
        high_phase_recovered >= 12_000,
        "E09: failed to probe back up after 20M returned (max wire budget {}kbps)",
        high_phase_recovered
    );
    assert!(r.pli_measured <= 3, "E09 pli {} > 3", r.pli_measured);
    assert!(
        r.steady_tail_loss_pct < 3.5,
        "E09 tail loss {:.2}% >= 3.5%",
        r.steady_tail_loss_pct
    );
    assert!(
        r.active_delivered_fps >= 46.0,
        "E09 fps {:.1} < 46",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e10_bidirectional_handover_30ms_to_250ms_to_30ms() {
    let p1 = ChannelPhase::clean(0.0, 15_000_000.0, 120 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p2 = ChannelPhase::clean(15.0, 15_000_000.0, 120 * RTC_MAX_DATAGRAM_BYTES, 250.0);
    let p3 = ChannelPhase::clean(40.0, 15_000_000.0, 120 * RTC_MAX_DATAGRAM_BYTES, 30.0);

    let r = run_closed_loop_exam(&ExamConfig {
        name: "E10_handover_30_250_30",
        seed: 0xE010_0001,
        total_secs: 65.0,
        warmup_secs: 3.0,
        initial_kbps: 12_000,
        encoder_overshoot: 1.30,
        channel_phases: vec![p1, p2, p3],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.min_target_kbps >= 6_000,
        "E10 handover collapsed bitrate to {}k",
        r.min_target_kbps
    );
    assert!(
        r.active_delivered_fps >= 52.0,
        "E10 fps {:.1} < 52",
        r.active_delivered_fps
    );
    assert!(r.pli_measured <= 1, "E10 pli={}", r.pli_measured);
}

#[test]
fn exam_e11_lan_4k60_and_120fps_burst_with_isolated_wifi_microdrop() {
    // Part A: Clean 1.5ms LAN 120fps -> strictly 0.0ms applied playout delay and 0% FEC tax!
    let ch_clean = ChannelPhase::clean(0.0, 100_000_000.0, 512 * 1024, 1.5);
    let r_clean = run_closed_loop_exam(&ExamConfig {
        name: "E11a_LAN_120fps_clean",
        seed: 0xE011_0000,
        total_secs: 20.0,
        warmup_secs: 2.0,
        base_width: 3840,
        base_height: 2160,
        max_fps: 120,
        initial_kbps: 40_000,
        max_kbps: 60_000,
        encoder_overshoot: 1.20,
        audio_kbps: 128,
        gamepad_ull: true,
        channel_phases: vec![ch_clean],
        ..Default::default()
    });
    r_clean.print_summary();
    assert_eq!(
        r_clean.p95_playout_delay_ms, 0.0,
        "E11a clean LAN added p95 playout delay"
    );
    assert_eq!(
        r_clean.parity_shards_measured, 0,
        "E11a clean LAN had non-zero FEC tax"
    );
    assert!(
        r_clean.active_delivered_fps >= 115.0,
        "E11a fps {:.1} < 115",
        r_clean.active_delivered_fps
    );

    // Part B: 1.5ms LAN with isolated rare Wi-Fi micro-drops -> no bitrate collapse or PLI storm.
    let mut ch = ChannelPhase::clean(0.0, 100_000_000.0, 512 * 1024, 1.5);
    ch.wireless_loss_rate = 0.0005;
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E11b_LAN_120fps_microdrop",
        seed: 0xE011_0001,
        total_secs: 30.0,
        warmup_secs: 2.0,
        base_width: 3840,
        base_height: 2160,
        max_fps: 120,
        initial_kbps: 40_000,
        max_kbps: 60_000,
        encoder_overshoot: 1.20,
        audio_kbps: 128,
        gamepad_ull: true,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.active_delivered_fps >= 114.0,
        "E11b 120fps LAN dropped to {:.1}",
        r.active_delivered_fps
    );
    assert!(
        r.min_target_kbps >= 30_000,
        "E11b LAN bitrate collapsed to {}k",
        r.min_target_kbps
    );
    assert!(r.pli_measured <= 1, "E11b LAN had pli={}", r.pli_measured);
}

#[test]
fn exam_e12_bpp_drs_and_fps_coordination_no_mft_thrash() {
    // 2600x1200@60 over 4.5 Mbps shallow policer: must step down ONCE smoothly and sustain >= 50 fps
    // instead of locking at 30fps (due to promote_to_60_kbps=4800 > 4500!) or restarting 6x in 63s.
    let ch = ChannelPhase::clean(0.0, 4_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E12_4_5M_res_fps_coord",
        seed: 0xE012_0001,
        total_secs: 90.0,
        warmup_secs: 3.0,
        base_width: 2600,
        base_height: 1200,
        max_fps: 60,
        initial_kbps: 8_000,
        encoder_overshoot: 1.45,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.resolution_restarts <= 2,
        "E12: resolution thrash ({} restarts in 90s)",
        r.resolution_restarts
    );
    assert!(
        r.active_delivered_fps >= 50.0,
        "E12: 4.5M downscaled stream stuck at low FPS {:.1} < 50",
        r.active_delivered_fps
    );
    assert!(r.pli_measured <= 2, "E12 pli={}", r.pli_measured);
}

#[test]
fn exam_e13_extreme_encoder_overshoot_65pct_and_120kb_idr() {
    // Worst-case MFT overshoot (+65%) + giant 120 KiB IDRs over 5.0 Mbps shallow policer.
    let ch = ChannelPhase::clean(0.0, 5_000_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E13_MFT_65pct_120K_IDR",
        seed: 0xE013_0001,
        total_secs: 60.0,
        warmup_secs: 4.0,
        initial_kbps: 5_000,
        encoder_overshoot: 1.65,
        idr_multiplier: 8.0,
        idr_min_bytes: 100_000,
        idr_max_bytes: 130_000,
        gop_frames: 300,
        audio_kbps: 128,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.steady_tail_loss_pct < 3.0,
        "E13: +65% MFT overshoot blew policer (tail_loss={:.2}%)",
        r.steady_tail_loss_pct
    );
    assert!(
        r.capture_ingress_skip_pct < 5.0,
        "E13: pacer backlog forced {:.1}% capture skips",
        r.capture_ingress_skip_pct
    );
    assert!(r.pli_measured <= 2, "E13 pli={}", r.pli_measured);
    assert!(
        r.active_delivered_fps >= 45.0,
        "E13 fps {:.1} < 45",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e15_asymmetric_reverse_feedback_loss_10pct() {
    let mut ch = ChannelPhase::clean(0.0, 6_000_000.0, 28 * RTC_MAX_DATAGRAM_BYTES, 50.0);
    ch.wireless_loss_rate = 0.005;
    ch.reverse_loss_rate = 0.10; // 10% uplink feedback drop!
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E15_rev_fb_loss_10pct",
        seed: 0xE015_0001,
        total_secs: 60.0,
        warmup_secs: 3.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.35,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.active_delivered_fps >= 50.0,
        "E15 fps {:.1} < 50",
        r.active_delivered_fps
    );
    assert!(
        r.steady_tail_loss_pct < 3.0,
        "E15 tail loss {:.2}% >= 3%",
        r.steady_tail_loss_pct
    );
    assert!(r.pli_measured <= 2, "E15 pli={}", r.pli_measured);
}

#[test]
fn exam_e16_competing_cross_traffic_coexistence_and_reclaim() {
    let p1 = ChannelPhase::clean(0.0, 8_000_000.0, 32 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p2 = ChannelPhase::clean(20.0, 4_000_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 36.0);
    let p3 = ChannelPhase::clean(45.0, 8_000_000.0, 32 * RTC_MAX_DATAGRAM_BYTES, 30.0);

    let r = run_closed_loop_exam(&ExamConfig {
        name: "E16_cross_traffic_8_4_8",
        seed: 0xE016_0001,
        total_secs: 75.0,
        warmup_secs: 3.0,
        initial_kbps: 8_000,
        encoder_overshoot: 1.35,
        channel_phases: vec![p1, p2, p3],
        ..Default::default()
    });
    r.print_summary();

    let reclaimed_kbps = r
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 55.0)
        .map(|s| s.wire_budget_kbps)
        .max()
        .unwrap_or(0);
    assert!(
        r.steady_tail_loss_pct < 3.5,
        "E16 tail loss {:.2}% >= 3.5%",
        r.steady_tail_loss_pct
    );
    assert!(r.pli_measured <= 2, "E16 pli={}", r.pli_measured);
    assert!(
        reclaimed_kbps >= 6_000,
        "E16 failed to reclaim 8M pipe (got {}k)",
        reclaimed_kbps
    );
    assert!(
        r.active_delivered_fps >= 48.0,
        "E16 fps {:.1} < 48",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e17_multi_cycle_rpg_static_menu_and_teamfight_120s() {
    let ch = ChannelPhase::clean(0.0, 4_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E17_RPG_4x_static_fight",
        seed: 0xE017_0001,
        total_secs: 120.0,
        warmup_secs: 3.0,
        initial_kbps: 6_000,
        encoder_overshoot: 1.45,
        audio_kbps: 128,
        channel_phases: vec![ch],
        scene_phases: vec![
            ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 15.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 30.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 45.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 60.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 75.0,
                kind: SceneKind::StaticIdle,
            },
            ScenePhase {
                start_sec: 90.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 105.0,
                kind: SceneKind::ActiveMotion,
            },
        ],
        ..Default::default()
    });
    r.print_summary();

    assert!(
        r.pli_measured <= 2,
        "E17 multi-cycle static->fight pli={}",
        r.pli_measured
    );
    assert!(
        r.steady_tail_loss_pct < 3.0,
        "E17 tail loss {:.2}% >= 3%",
        r.steady_tail_loss_pct
    );
    assert!(
        r.active_delivered_fps >= 45.0,
        "E17 fight fps {:.1} < 45",
        r.active_delivered_fps
    );
}

#[test]
fn exam_e18_anti_cheat_randomized_holdout_sweep_24_regimes() {
    // Anti-cheating generalization gate: 24 unseen combinations spanning bandwidth, RTT, queue depth,
    // random/burst wireless loss, MFT overshoot, and static-to-motion transitions.
    let mut prng = SplitMix64::new(0xDEAD_BEEF_2026_1229);
    let mut passed = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for idx in 0..24usize {
        let bw_mbps = prng.next_range(2.6, 30.0);
        let rtt_ms = prng.next_range(12.0, 200.0);
        let q_pkts = (prng.next_range(16.0, 180.0).round() as usize).max(16);
        let wireless_loss = if idx % 3 == 0 {
            prng.next_range(0.005, 0.025)
        } else {
            0.0
        };
        let mean_burst = if wireless_loss > 0.0 && idx % 6 == 0 {
            prng.next_range(2.0, 5.0)
        } else {
            1.0
        };
        let overshoot = prng.next_range(1.05, 1.55);
        let has_static = idx % 2 == 1;

        let mut ch = ChannelPhase::clean(
            0.0,
            bw_mbps * 1_000_000.0,
            q_pkts * RTC_MAX_DATAGRAM_BYTES,
            rtt_ms,
        );
        ch.jitter_one_way_ms = prng.next_range(0.0, 8.0);
        ch.wireless_loss_rate = wireless_loss;
        ch.wireless_mean_burst = mean_burst;

        let scenes = if has_static {
            vec![
                ScenePhase {
                    start_sec: 0.0,
                    kind: SceneKind::ActiveMotion,
                },
                ScenePhase {
                    start_sec: 15.0,
                    kind: SceneKind::StaticIdle,
                },
                ScenePhase {
                    start_sec: 28.0,
                    kind: SceneKind::HighMotionBurst,
                },
                ScenePhase {
                    start_sec: 35.0,
                    kind: SceneKind::ActiveMotion,
                },
            ]
        } else {
            vec![ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            }]
        };

        let r = run_closed_loop_exam(&ExamConfig {
            name: "E18_holdout",
            seed: 0xE018_0000 + idx as u64,
            total_secs: 48.0,
            warmup_secs: 3.0,
            initial_kbps: 6_000,
            encoder_overshoot: overshoot,
            audio_kbps: 128,
            channel_phases: vec![ch],
            scene_phases: scenes,
            ..Default::default()
        });

        let ok_loss = r.steady_tail_loss_pct < 4.0;
        let ok_pli = r.pli_measured <= 3;
        let ok_fps = r.active_delivered_fps >= 38.0;
        let ok_util = bw_mbps > 18.0 || r.wire_utilization_pct >= 42.0;
        if ok_loss && ok_pli && ok_fps && ok_util {
            passed += 1;
        } else {
            failures.push(format!(
                "case#{idx:02}(bw={bw_mbps:.1}M rtt={rtt_ms:.0}ms q={q_pkts}p wl={:.1}% b={mean_burst:.1} ov={overshoot:.2}x static={has_static}): \
fps={:.1} pli={} tail_loss={:.2}% util={:.0}%",
                wireless_loss * 100.0,
                r.active_delivered_fps,
                r.pli_measured,
                r.steady_tail_loss_pct,
                r.wire_utilization_pct
            ));
        }
    }

    eprintln!("[EXAM:E18_holdout] passed={passed}/24");
    for f in &failures {
        eprintln!("  FAIL {f}");
    }
    assert!(
        passed >= 23,
        "E18 randomized holdout sweep failed: only {passed}/24 passed:\n{}",
        failures.join("\n")
    );
}

#[test]
fn exam_e19a_wan_playout_ull_smooths_jitter_with_zero_lan_tax() {
    // Part A: AdaptivePlayoutPacer with gamepad `ultra_low_latency = true`:
    // - On 1ms LAN (jitter < 4ms): MUST keep 0.0ms added delay (zero hot-path tax).
    // - On 35ms WAN with ±14ms arrival jitter: MUST absorb jitter smoothly instead of dumping
    //   0.0ms raw jitter to the screen as visible micro-stutters!
    let mut lan_pacer = AdaptivePlayoutPacer::new(60);
    let mut lan_scheduled_count = 0u32;
    let mut t_ns = 1_000_000_000i64;
    for i in 0..120u64 {
        t_ns += 16_666_667;
        let pts_us = i * 16_667;
        if lan_pacer
            .compute_render_timestamp_ns_with_mode(t_ns, pts_us, 60, true, t_ns)
            .is_some()
        {
            lan_scheduled_count += 1;
        }
    }
    assert_eq!(
        lan_scheduled_count, 0,
        "E19a: clean LAN with gamepad ULL must remain strictly 0.0ms playout delay"
    );

    let mut wan_pacer = AdaptivePlayoutPacer::new(60);
    let mut rng = SplitMix64::new(0xE019_0001);
    let mut wan_scheduled_count = 0u32;
    let mut max_applied_ms = 0i64;
    let base_ns = 1_000_000_000i64;
    for i in 0..240u64 {
        let pts_us = i * 16_667;
        let jitter_ns = ((rng.next_f64() * 2.0 - 1.0) * 14_000_000.0) as i64;
        let arrival_ns = base_ns + (pts_us as i64) * 1_000 + jitter_ns;
        if let Some(sched) = wan_pacer
            .compute_render_timestamp_ns_with_mode(arrival_ns, pts_us, 60, true, arrival_ns)
        {
            wan_scheduled_count += 1;
            max_applied_ms = max_applied_ms.max((sched - arrival_ns) / 1_000_000);
        }
    }
    eprintln!(
        "[EXAM:E19a_playout_ull] lan_scheduled={lan_scheduled_count} wan_scheduled={wan_scheduled_count}/240 wan_peak_jitter={:.1}ms max_applied={max_applied_ms}ms",
        wan_pacer.peak_jitter_ms()
    );
    assert!(
        wan_scheduled_count >= 120,
        "E19a: WAN ±14ms jitter with gamepad ULL must still apply bounded smoothing instead of 0ms raw pass-through (scheduled={wan_scheduled_count}/240)"
    );
    assert!(
        max_applied_ms <= 28,
        "E19a: ULL playout cushion must remain bounded (<= 28ms), got {max_applied_ms}ms"
    );
}

#[test]
fn exam_e19b_wasapi_20ms_audio_ring_stability() {
    // 20ms WASAPI bursts (2x10ms frames every 20ms) over 35ms + [-10, +22]ms WAN jitter
    // delivered in true chronological wall-clock arrival order through the shared production
    // adaptive audio watermark formulas (`compute_adaptive_audio_target_ms` + soft catchup).
    let mut ring = AudioRingSim::new();
    let mut arng = SplitMix64::new(0xE019_A001);
    let mut arrivals: Vec<(f64, f64, bool)> = Vec::with_capacity(3_000);
    let mut pts_ms = 0.0f64;
    for burst in 0..1500u64 {
        let send_ms = burst as f64 * 20.0;
        let jitter = arng.next_range(-10.0, 22.0);
        let arr_ms = (send_ms + 35.0 + jitter).max(0.0);
        for _ in 0..2 {
            pts_ms += 10.0;
            arrivals.push((arr_ms, pts_ms, burst >= 50));
        }
    }
    arrivals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    for (arr_ms, p_ms, count) in arrivals {
        ring.on_packet(arr_ms, p_ms, 10.0, count);
    }
    eprintln!(
        "[EXAM:E19b_wasapi20_aaudio] target_ms={:.1} burst_cad={:.1}ms underruns={} (live had 173)",
        ring.target_ms, ring.burst_cadence_ms, ring.underruns
    );
    assert!(
        ring.underruns <= 2,
        "E19b: 20ms WASAPI bursts + WAN jitter caused {} AAudio underruns",
        ring.underruns
    );
}

// ===========================================================================
// E14: Real-Socket `quinn` + `DelayBoundedBbr` + Policer Proxy Closed-Loop E2E
// ===========================================================================

struct PolicerProxyCounters {
    max_udp_bytes: AtomicUsize,
    fwd_packets: AtomicU64,
    fwd_tail_dropped: AtomicU64,
    rev_packets: AtomicU64,
}

struct PolicerProxyHandle {
    proxy_addr: SocketAddr,
    counters: Arc<PolicerProxyCounters>,
    stop_tx: Option<oneshot::Sender<()>>,
}

impl Drop for PolicerProxyHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct ScheduledUdp {
    deliver_at: Instant,
    seq: u64,
    payload: Vec<u8>,
}

impl PartialEq for ScheduledUdp {
    fn eq(&self, other: &Self) -> bool {
        self.deliver_at == other.deliver_at && self.seq == other.seq
    }
}
impl Eq for ScheduledUdp {}
impl PartialOrd for ScheduledUdp {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScheduledUdp {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deliver_at
            .cmp(&other.deliver_at)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

fn bind_buffered_udp() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    sock.set_nonblocking(true)?;
    let addr: SocketAddr = (Ipv4Addr::LOCALHOST, 0).into();
    sock.bind(&addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_sock)
}

fn spawn_policer_udp_proxy(
    server_addr: SocketAddr,
    bottleneck_bps: f64,
    queue_cap_bytes: usize,
    base_rtt_ms: u64,
    jitter_one_way_ms: f64,
    seed: u64,
) -> std::io::Result<PolicerProxyHandle> {
    let front_sock = Arc::new(bind_buffered_udp()?);
    let back_sock = Arc::new(bind_buffered_udp()?);
    let proxy_addr = front_sock.local_addr()?;

    let counters = Arc::new(PolicerProxyCounters {
        max_udp_bytes: AtomicUsize::new(0),
        fwd_packets: AtomicU64::new(0),
        fwd_tail_dropped: AtomicU64::new(0),
        rev_packets: AtomicU64::new(0),
    });
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let client_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));

    // Forward channel: Server -> Client (video + audio media subject to finite shallow policer!)
    let (fwd_tx, mut fwd_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

    let c_fwd = counters.clone();
    let back_r = back_sock.clone();
    let one_way = Duration::from_millis(base_rtt_ms / 2);

    // Server -> Client reader (applies real finite token-bucket queue + tail-drop!)
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        let mut queue_drain_at = Instant::now();
        let mut rng = SplitMix64::new(seed);
        while let Ok((n, _)) = back_r.recv_from(&mut buf).await {
            let now = Instant::now();
            c_fwd.fwd_packets.fetch_add(1, Ordering::Relaxed);
            c_fwd.max_udp_bytes.fetch_max(n, Ordering::Relaxed);
            let q_secs = queue_drain_at.saturating_duration_since(now).as_secs_f64();
            let q_bytes = (q_secs * (bottleneck_bps / 8.0)).ceil() as usize;
            if q_bytes + n > queue_cap_bytes {
                c_fwd.fwd_tail_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let tx_start = queue_drain_at.max(now);
            let ser = Duration::from_secs_f64((n as f64 * 8.0) / bottleneck_bps);
            queue_drain_at = tx_start + ser;
            let jitter = if jitter_one_way_ms > 0.0 {
                Duration::from_secs_f64((rng.next_f64() * jitter_one_way_ms) / 1000.0)
            } else {
                Duration::ZERO
            };
            let deliver_at = queue_drain_at + one_way + jitter;
            let _ = fwd_tx.send((deliver_at, buf[..n].to_vec()));
        }
    });

    // Client -> Server reader (control/ACK/feedback path)
    let c_rev = counters.clone();
    let front_r = front_sock.clone();
    let cli_ref_r = client_addr.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        while let Ok((n, src)) = front_r.recv_from(&mut buf).await {
            *cli_ref_r.lock().unwrap_or_else(|e| e.into_inner()) = Some(src);
            c_rev.rev_packets.fetch_add(1, Ordering::Relaxed);
            c_rev.max_udp_bytes.fetch_max(n, Ordering::Relaxed);
            let _ = rev_tx.send((Instant::now() + one_way, buf[..n].to_vec()));
        }
    });

    // Forward flusher (back -> front -> client)
    let front_w = front_sock.clone();
    let cli_ref_w = client_addr.clone();
    let back_w = back_sock.clone();
    tokio::spawn(async move {
        let mut fwd_heap: BinaryHeap<Reverse<ScheduledUdp>> = BinaryHeap::new();
        let mut rev_heap: BinaryHeap<Reverse<ScheduledUdp>> = BinaryHeap::new();
        let mut seq = 0u64;
        loop {
            let next_due = match (fwd_heap.peek(), rev_heap.peek()) {
                (Some(a), Some(b)) => Some(a.0.deliver_at.min(b.0.deliver_at)),
                (Some(a), None) => Some(a.0.deliver_at),
                (None, Some(b)) => Some(b.0.deliver_at),
                (None, None) => None,
            };
            tokio::select! {
                _ = &mut stop_rx => break,
                Some((due, payload)) = fwd_rx.recv() => {
                    seq += 1;
                    fwd_heap.push(Reverse(ScheduledUdp { deliver_at: due, seq, payload }));
                }
                Some((due, payload)) = rev_rx.recv() => {
                    seq += 1;
                    rev_heap.push(Reverse(ScheduledUdp { deliver_at: due, seq, payload }));
                }
                _ = async {
                    if let Some(due) = next_due {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            let now = Instant::now();
            while fwd_heap.peek().is_some_and(|p| p.0.deliver_at <= now) {
                let pkt = fwd_heap.pop().unwrap().0;
                let dst_opt = *cli_ref_w.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(dst) = dst_opt {
                    let _ = front_w.send_to(&pkt.payload, dst).await;
                }
            }
            while rev_heap.peek().is_some_and(|p| p.0.deliver_at <= now) {
                let pkt = rev_heap.pop().unwrap().0;
                let _ = back_w.send_to(&pkt.payload, server_addr).await;
            }
        }
    });

    Ok(PolicerProxyHandle {
        proxy_addr,
        counters,
        stop_tx: Some(stop_tx),
    })
}

#[tokio::test]
async fn exam_e14_real_quic_socket_4_5mbps_policer_overshoot_e2e() {
    // 100% REAL `VelaServer` + `VelaSession` + `quinn` + `DelayBoundedBbr` + `rtc_cwnd_floor`
    // + `RtcSenderEngine` + `RtcReceiverEngine` over a finite 4.5 Mbps / 20-pkt shallow policer
    // proxy (`35ms` RTT) with a closed-loop +45% overshooting encoder + 128 kbps audio for 15s
    // (crossing the 10s GCC cooldown + 3s static pause -> sudden motion resume!).
    const TOTAL_SECS: f64 = 15.0;
    const WARMUP_SECS: f64 = 2.5;
    const STATIC_START_SECS: f64 = 7.0;
    const STATIC_END_SECS: f64 = 10.5;
    const OVERSHOOT: f64 = 1.45;

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
    let srv_addr = server.local_addr().expect("local addr");
    let fp = server.fingerprint_hex();

    let proxy = spawn_policer_udp_proxy(
        srv_addr,
        4_500_000.0,
        20 * RTC_MAX_DATAGRAM_BYTES,
        35,
        4.0,
        0xE014_2026,
    )
    .expect("spawn policer proxy");
    let proxy_addr = proxy.proxy_addr;
    let proxy_counters = proxy.counters.clone();

    let (done_tx, mut done_rx) = oneshot::channel::<()>();
    let (cli_done_tx, cli_done_rx) = oneshot::channel::<()>();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept client");
        match sess.recv_control().await.expect("recv Hello") {
            ControlMessage::Hello { .. } => {}
            other => panic!("expected Hello, got {other:?}"),
        }
        sess.send_control(&ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            host_name: "vela-exam-e14-host".into(),
            display_width: 1280,
            display_height: 590,
            scale: 1,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        })
        .await
        .expect("send HelloAck");

        sess.set_rtc_target_caps(50_000, 60);
        sess.set_audio_bitrate_kbps(128);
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
        sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);

        let start = Instant::now();
        let mut next_frame_at = start;
        let mut next_audio_at = start;
        let mut gop_id = 1u32;
        let mut frame_id = 0u32;
        let mut frames_in_gop = 0u32;
        let mut force_idr = true;
        let mut last_encoded = start;
        let mut audio_seq = 0u32;

        let mut capture_opps = 0u64;
        let mut capture_skips = 0u64;
        let mut min_steady_cwnd = u64::MAX;
        let mut pli_at_warmup = 0u64;
        let mut fwd_pkts_at_warmup = 0u64;
        let mut fwd_drop_at_warmup = 0u64;
        let mut recorded_warmup = false;
        let mut rng = SplitMix64::new(0xE014_5555);

        loop {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(start).as_secs_f64();
            if elapsed >= TOTAL_SECS {
                break;
            }
            let in_measure = elapsed >= WARMUP_SECS;
            let is_static = (STATIC_START_SECS..STATIC_END_SECS).contains(&elapsed);

            if in_measure && !recorded_warmup {
                recorded_warmup = true;
                pli_at_warmup = sess.rtc_sender_telemetry().pli_received;
                fwd_pkts_at_warmup = proxy_counters.fwd_packets.load(Ordering::Relaxed);
                fwd_drop_at_warmup = proxy_counters.fwd_tail_dropped.load(Ordering::Relaxed);
            }

            if next_audio_at <= now {
                audio_seq = audio_seq.wrapping_add(1);
                let ahdr = AudioFrameHeader {
                    seq: audio_seq,
                    pts_us: now.saturating_duration_since(start).as_micros() as u64,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                };
                // 128 kbps 20ms audio payload = 320 bytes
                let _ = sess
                    .send_audio_frame(ahdr, Bytes::from_static(&[0x33u8; 320]))
                    .await;
                next_audio_at = now + Duration::from_millis(20);
            }

            if next_frame_at <= now {
                let tel = sess.rtc_sender_telemetry();
                let snap = sess.connection_abr_stats_snapshot();
                if in_measure && !is_static && snap.cwnd_bytes > 0 {
                    min_steady_cwnd = min_steady_cwnd.min(snap.cwnd_bytes);
                }
                let fps = u32::from(tel.target_fps.max(15));
                let is_idr = force_idr || frames_in_gop >= 600;
                let q_delay = sess.rtc_pacer_queue_delay_ms();
                let skip_thresh = if fps <= 35 { 75 } else { 38 };
                let max_skip = if fps <= 35 { 120 } else { 67 };
                let skip = !is_idr
                    && q_delay > skip_thresh
                    && now.saturating_duration_since(last_encoded)
                        < Duration::from_millis(max_skip);
                if in_measure && !is_static {
                    capture_opps += 1;
                    if skip {
                        capture_skips += 1;
                    }
                }
                if !skip {
                    if is_idr && frame_id > 0 {
                        gop_id = gop_id.wrapping_add(1);
                        frames_in_gop = 0;
                    }
                    force_idr = false;
                    let len = if is_static {
                        if is_idr { 16_000 } else { 500 }
                    } else {
                        let base = ((f64::from(tel.target_bitrate_kbps) * 1000.0 / 8.0)
                            / f64::from(fps.max(1)))
                            * OVERSHOOT
                            * rng.next_range(0.90, 1.15);
                        if is_idr {
                            (base * 6.0).round().clamp(55_000.0, 105_000.0) as usize
                        } else {
                            base.round().clamp(1_500.0, 80_000.0) as usize
                        }
                    };
                    let hdr = VideoFrameHeader {
                        gop_id,
                        frame_id,
                        pts_us: now.saturating_duration_since(start).as_micros() as u64,
                        width: 1280,
                        height: 590,
                        codec: VideoCodec::Hevc,
                        flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
                    };
                    let needs_idr = sess
                        .send_video_frame(hdr, Bytes::from(vec![0xA5u8; len]))
                        .await
                        .expect("e14 send_video_frame");
                    if needs_idr {
                        force_idr = true;
                    }
                    last_encoded = now;
                    frame_id = frame_id.wrapping_add(1);
                    frames_in_gop += 1;
                }
                next_frame_at = now + Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
            }

            let wake = next_frame_at.min(next_audio_at);
            if wake > Instant::now() {
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake)).await;
            }
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
        let post_tel = sess.rtc_sender_telemetry();
        let fwd_pkts_delta = proxy_counters
            .fwd_packets
            .load(Ordering::Relaxed)
            .saturating_sub(fwd_pkts_at_warmup);
        let fwd_drop_delta = proxy_counters
            .fwd_tail_dropped
            .load(Ordering::Relaxed)
            .saturating_sub(fwd_drop_at_warmup);
        let _ = done_tx.send(());
        let _ = cli_done_rx.await;
        server.close();
        (
            post_tel,
            pli_at_warmup,
            capture_opps,
            capture_skips,
            min_steady_cwnd,
            fwd_pkts_delta,
            fwd_drop_delta,
        )
    });

    let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(10))
        .await
        .expect("e14 connect");
    client
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "vela-exam-e14-client".into(),
            width: 1280,
            height: 590,
            scale: 1,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: Some("vela-exam-e14-client".into()),
        })
        .await
        .expect("send Hello");
    let _ = client.recv_control().await.expect("recv HelloAck");
    client
        .send_control(&VelaSession::local_rtc_capabilities())
        .await
        .expect("send client rtc caps");
    if let ControlMessage::RtcMediaCapabilities {
        version,
        max_datagram_bytes,
        fec_schemes,
        adaptive_enabled,
    } = client.recv_control().await.expect("recv server rtc caps")
    {
        client.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
    }

    let recv_start = Instant::now();
    let mut active_frames_recv = 0u64;
    loop {
        tokio::select! {
            biased;
            _ = &mut done_rx => break,
            res = client.recv_media() => match res {
                Ok(ReceivedMedia::Video { header, .. }) => {
                    let pts_sec = header.pts_us as f64 / 1_000_000.0;
                    if pts_sec >= WARMUP_SECS && !(STATIC_START_SECS..STATIC_END_SECS).contains(&pts_sec) {
                        active_frames_recv += 1;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    let _ = recv_start;
    let _ = cli_done_tx.send(());
    client.close();

    let (
        post_tel,
        pli_at_warmup,
        capture_opps,
        capture_skips,
        min_steady_cwnd,
        fwd_pkts_delta,
        fwd_drop_delta,
    ) = srv_task.await.expect("srv_task join");
    let max_udp = proxy.counters.max_udp_bytes.load(Ordering::Relaxed);
    drop(proxy);

    let active_secs = (TOTAL_SECS - WARMUP_SECS) - (STATIC_END_SECS - STATIC_START_SECS);
    let active_fps = active_frames_recv as f64 / active_secs;
    let pli_measured = post_tel.pli_received.saturating_sub(pli_at_warmup);
    let tail_loss_pct = if fwd_pkts_delta > 0 {
        (fwd_drop_delta as f64 / fwd_pkts_delta as f64) * 100.0
    } else {
        0.0
    };
    let skip_pct = if capture_opps > 0 {
        (capture_skips as f64 / capture_opps as f64) * 100.0
    } else {
        0.0
    };

    eprintln!(
        "[EXAM:E14_real_quic_4_5M] mode={:?} active_fps={active_fps:.1} pli={pli_measured} \
tail_loss={tail_loss_pct:.2}% ({fwd_drop_delta}/{fwd_pkts_delta}) skip={skip_pct:.1}% \
min_cwnd={}KiB target={}k/{}fps fec={}% max_udp={max_udp}B",
        post_tel.mode,
        if min_steady_cwnd == u64::MAX {
            0
        } else {
            min_steady_cwnd / 1024
        },
        post_tel.target_bitrate_kbps,
        post_tel.target_fps,
        post_tel.fec_overhead_pct,
    );

    assert_eq!(post_tel.mode, VideoTransportMode::VelaRtc);
    assert!(
        max_udp > 0 && max_udp <= usize::from(QUIC_RFC9000_MIN_UDP_PAYLOAD),
        "E14 violated RFC 9000 1200B UDP floor: {max_udp}B"
    );
    assert!(
        pli_measured <= 2,
        "E14 real QUIC policer PLI storm: pli={pli_measured}"
    );
    assert!(
        tail_loss_pct < 4.0,
        "E14 real QUIC policer tail loss {tail_loss_pct:.2}% >= 4.0%"
    );
    assert!(
        active_fps >= 42.0,
        "E14 real QUIC policer active FPS {active_fps:.1} < 42.0"
    );
    assert!(
        skip_pct < 8.0,
        "E14 real QUIC policer capture ingress skips {skip_pct:.1}% >= 8.0%"
    );
    assert!(
        min_steady_cwnd >= 24 * 1024,
        "E14 real QUIC cwnd collapsed into starvation: {} KiB < 24 KiB",
        min_steady_cwnd / 1024
    );
}

// ---------------------------------------------------------------------------
// E20: Exact live v0.9.0-rc.3 failure reproduction (2026-12-30 08:36 CST)
// 6.8 Mbps zero-buffer hard policer (~4.3 KB bucket, flat 24ms RTT),
// 60fps game on 120Hz VDD (`max_fps=120`, `source_fps_cap=60`),
// 250ms NVENC VBV lag + 1.35x overshoot + 800 kbps host floor + 20ms WASAPI audio.
// ---------------------------------------------------------------------------

#[test]
fn exam_e20_live_rc3_6_8mbps_zero_buffer_policer_60fps_game_on_120hz_vdd_85s() {
    let report = run_closed_loop_exam(&ExamConfig {
        name: "E20_live_rc3_6_8M_zero_buf_120vdd_60game",
        seed: 0x5645_2020,
        total_secs: 85.0,
        warmup_secs: 4.0,
        base_width: 2600,
        base_height: 1200,
        max_fps: 120,
        initial_kbps: 5_000,
        max_kbps: 50_000,
        encoder_overshoot: 1.35,
        gop_frames: 1800,
        audio_kbps: 128,
        audio_burst_period_ms: 20,
        gamepad_ull: true,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        source_fps_cap: Some(60),
        encoder_vbv_lag_ms: 250,
        encoder_floor_kbps: 800,
        channel_phases: vec![ChannelPhase {
            start_sec: 0.0,
            bottleneck_bps: 6_800_000.0,
            queue_cap_bytes: 4 * RTC_MAX_DATAGRAM_BYTES,
            base_rtt_ms: 24.0,
            jitter_one_way_ms: 1.5,
            radio_spike_interval_ms: None,
            radio_spike_ms: 0.0,
            wireless_loss_rate: 0.0,
            wireless_mean_burst: 1.0,
            reverse_loss_rate: 0.0,
            blackout: false,
        }],
        scene_phases: vec![
            ScenePhase {
                start_sec: 0.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 25.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 32.0,
                kind: SceneKind::ActiveMotion,
            },
            ScenePhase {
                start_sec: 55.0,
                kind: SceneKind::HighMotionBurst,
            },
            ScenePhase {
                start_sec: 62.0,
                kind: SceneKind::ActiveMotion,
            },
        ],
        ..ExamConfig::default()
    });
    report.print_summary();
    eprintln!(
        "[EXAM:E20_extra] min_wire={}k max_wire={}k max_steady_jump={:.1}% p95_playout={:.1}ms max_playout={}ms",
        report.min_wire_budget_kbps,
        report.max_wire_budget_kbps,
        report.max_steady_target_jump_pct,
        report.p95_playout_delay_ms,
        report.max_playout_delay_ms,
    );

    assert!(
        report.min_wire_budget_kbps >= 4_500,
        "E20 zero-buffer policer triple-cut collapsed wire_budget to {} kbps (< 4500)",
        report.min_wire_budget_kbps
    );
    assert!(
        report.pli_measured <= 1,
        "E20 zero-buffer policer suffered repeated PLI freezes: pli={}",
        report.pli_measured
    );
    assert!(
        report.active_delivered_fps >= 54.0,
        "E20 active FPS dropped to {:.1} (< 54.0)",
        report.active_delivered_fps
    );
    assert!(
        report.capture_ingress_skip_pct < 3.0,
        "E20 capture ingress skips {:.1}% >= 3.0%",
        report.capture_ingress_skip_pct
    );
    assert!(
        report.max_steady_target_jump_pct < 16.0,
        "E20 steady Cruise target oscillated {:.1}%/tick (>= 16.0%)",
        report.max_steady_target_jump_pct
    );
    assert!(
        report.resolution_restarts <= 1,
        "E20 suffered repeated DRS resolution restarts: {}",
        report.resolution_restarts
    );
    assert!(
        report.p95_playout_delay_ms <= 10.0,
        "E20 ULL playout p95 pegged at {:.1}ms (> 10.0ms ratchet bug)",
        report.p95_playout_delay_ms
    );
    assert_eq!(
        report.audio_underruns, 0,
        "E20 audio underruns {} > 0",
        report.audio_underruns
    );
}

// ===========================================================================
// E21a..E21e: v0.9.0-rc.4 47-Min Outdoor 5G Live Incident Exam Scenarios
// ===========================================================================

#[test]
fn exam_e21a_low_util_idr_and_gameplay_vbv_zero_false_ingress_skips() {
    // Part 1: Replay live 05:08:17..05:12:37 (11.8 Mbps / 9.5 Mbps link at ~12% utilization
    // with 1-second 80 KiB IDR spikes) -> MUST incur 0.0% false capture ingress skips (rc.4
    // dropped exactly 10 frames/10s at 11.8M and 17-19/10s at 9.5M!).
    let ch_low_util = ChannelPhase::clean(0.0, 11_800_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 22.0);
    let r_low = run_closed_loop_exam(&ExamConfig {
        name: "E21a_12pct_util_1s_idr",
        seed: 0xE21A_0001,
        total_secs: 30.0,
        warmup_secs: 3.0,
        max_fps: 60,
        initial_kbps: 10_000,
        encoder_overshoot: 1.0,
        gop_frames: 60, // 1.0s IDR worst-case
        idr_min_bytes: 78_000,
        idr_max_bytes: 88_000,
        source_max_kbps: Some(1_500),
        channel_phases: vec![ch_low_util],
        ..Default::default()
    });
    r_low.print_summary();
    assert_eq!(
        r_low.capture_ingress_skips, 0,
        "E21a Part 1: 12% utilization link with 85 KiB IDRs must have 0 capture ingress skips, got {} ({:.1}%)",
        r_low.capture_ingress_skips, r_low.capture_ingress_skip_pct
    );

    // Part 2: Replay live 04:26:33..04:29:33 (active 60fps gameplay at 4.0 Mbps with VBV
    // ripples) -> MUST sustain >= 55 fps with < 2% ingress skips (rc.4 dropped to 37.7-51.1 fps).
    let ch_game = ChannelPhase::clean(0.0, 4_200_000.0, 24 * RTC_MAX_DATAGRAM_BYTES, 28.0);
    let r_game = run_closed_loop_exam(&ExamConfig {
        name: "E21a_4M_gameplay_60fps",
        seed: 0xE21A_0002,
        total_secs: 45.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 4_000,
        encoder_overshoot: 1.15,
        gop_frames: 1_800,
        idr_min_bytes: 45_000,
        idr_max_bytes: 70_000,
        channel_phases: vec![ch_game],
        ..Default::default()
    });
    r_game.print_summary();
    assert!(
        r_game.active_delivered_fps >= 55.0,
        "E21a Part 2: 4 Mbps active 60fps gameplay throttled to {:.1} fps (< 55)",
        r_game.active_delivered_fps
    );
    assert!(
        r_game.capture_ingress_skip_pct < 2.0,
        "E21a Part 2: 4 Mbps gameplay had {:.1}% false ingress skips (>= 2%)",
        r_game.capture_ingress_skip_pct
    );
}

#[test]
fn exam_e21b_5g_wasapi_20ms_intermittent_45ms_spikes_210s_zero_underrun_storm() {
    // Exact 210s (3.5-min) replay of live 04:25:56..04:29:32 where AAudio underruns climbed
    // 0 -> 121 at 0% packet loss with 20ms WASAPI bursts (2x10ms) and periodic 40-55ms 5G
    // radio scheduling spikes every 2.5-4.0s!
    let mut ring = AudioRingSim::new();
    let mut arng = SplitMix64::new(0xE21B_2026);
    let mut arrivals: Vec<(f64, f64, bool)> = Vec::with_capacity(21_000);
    let mut pts_ms = 0.0f64;
    // 10,500 bursts * 20ms = 210 seconds (3.5 minutes)
    for burst in 0..10_500u64 {
        let send_ms = burst as f64 * 20.0;
        let base_jitter = arng.next_range(-4.0, 6.0);
        // Periodic 40..55ms 5G scheduling spike every ~150 bursts (3.0s)
        let spike = if burst >= 50 && burst % 150 == 0 {
            arng.next_range(40.0, 55.0)
        } else {
            0.0
        };
        let arr_ms = (send_ms + 30.0 + base_jitter + spike).max(0.0);
        for _ in 0..2 {
            pts_ms += 10.0;
            arrivals.push((arr_ms, pts_ms, burst >= 50));
        }
    }
    arrivals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    for (arr_ms, p_ms, count) in arrivals {
        ring.on_packet(arr_ms, p_ms, 10.0, count);
    }
    eprintln!(
        "[EXAM:E21b_5g_210s_aaudio] target_ms={:.1} burst_cad={:.1}ms underruns={} (live rc.4 had 121)",
        ring.target_ms, ring.burst_cadence_ms, ring.underruns
    );
    assert!(
        ring.underruns <= 4,
        "E21b: 3.5-min 5G intermittent 45ms spikes caused {} AAudio underruns (live had 121)",
        ring.underruns
    );

    // Clean LAN 10ms steady audio must preserve zero-tax 8..=12ms target and 0 underruns.
    let mut lan_ring = AudioRingSim::new();
    for i in 0..2_000u64 {
        let t = 1_000.0 + i as f64 * 10.0;
        lan_ring.on_packet(t, (i + 1) as f64 * 10.0, 10.0, i >= 20);
    }
    assert_eq!(lan_ring.underruns, 0, "E21b clean LAN had audio underruns");
    assert!(
        lan_ring.target_ms <= 12.0,
        "E21b clean LAN added audio latency tax: target_ms={:.1}",
        lan_ring.target_ms
    );
}

#[test]
fn exam_e21c_probe_up_no_2s_ping_pong_and_no_stale_fec_cliff() {
    // Replay live 04:29:40..05:07:53 + finite-policer safety:
    // - 0..6s: full-motion stream saturates 4.5 Mbps policer and anchors proven `ceiling_kbps ~ 4.5M`.
    // - 6..55s: active 2.4 Mbps scene cruises under the 4.5M ceiling -> MUST actually run `ProbeUp`
    //   (`>= 2` entries), MUST NOT ping-pong every 2s (`<= 12` entries), MUST NOT exhibit `-26%`
    //   stale-FEC target cliffs (`< 16%`), and MUST NOT blindly creep ceiling past the finite 4.5M wall!
    // - 55..68s: full-motion burst resumes on the SAME 4.5M policer -> zero blowout (`pli <= 1`).
    let ch = ChannelPhase::clean(0.0, 4_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 28.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E21c_probe_no_pingpong",
        seed: 0xE21C_0001,
        total_secs: 68.0,
        warmup_secs: 6.0,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.0,
        gop_frames: 1_800,
        source_max_kbps: Some(2_400),
        source_max_kbps_window: Some((6.0, 55.0)),
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();
    eprintln!(
        "[EXAM:E21c_extra] probe_up_entries={} max_steady_jump={:.1}% max_wire={}k",
        r.probe_up_entries, r.max_steady_target_jump_pct, r.max_wire_budget_kbps
    );
    assert!(
        r.probe_up_entries >= 2,
        "E21c: test must genuinely exercise Cruise -> ProbeUp transitions (got 0-1 entries!)"
    );
    assert!(
        r.probe_up_entries <= 12,
        "E21c: ProbeUp ping-ponged {} times in 62s (> 12)",
        r.probe_up_entries
    );
    assert!(
        r.max_steady_target_jump_pct < 16.0,
        "E21c: stale fec_ratio caused {:.1}%/tick target cliff (>= 16%)",
        r.max_steady_target_jump_pct
    );
    assert!(
        r.max_wire_budget_kbps <= 6_200,
        "E21c: light 2.4M scene crept finite 4.5M policer ceiling blindly to {}k (> 6200k)",
        r.max_wire_budget_kbps
    );
    assert!(
        r.pli_measured <= 1,
        "E21c: resuming full motion after 49s light scene blew out finite policer (pli={})",
        r.pli_measured
    );
}

#[test]
fn exam_e21d_ceiling_drs_self_lock_escape_from_1600_to_native() {
    // Exact replay of live 04:26:21..05:07:53 41-minute trap:
    // - 0..14s: transient 3.5 Mbps dip forces ceiling ~3.5 Mbps and DRS downscale 2600x1200 -> 1600x738.
    // - 14..130s: cellular link recovers to 12 Mbps, while the 1600x738 encoder naturally saturates
    //   at <= 45 mBPP (~3.2 Mbps at 1600x738, ~4.6 Mbps at 1920x886, ~8.4 Mbps at 2600x1200).
    // Without uncontested-probe ceiling unlock + bottleneck disproof, the session stayed locked at
    // 1600x738 (or 1920x886) forever instead of recovering all the way back to native 2600x1200!
    let p_dip = ChannelPhase::clean(0.0, 3_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p_open = ChannelPhase::clean(14.0, 12_000_000.0, 64 * RTC_MAX_DATAGRAM_BYTES, 26.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E21d_ceiling_drs_escape",
        seed: 0xE21D_0001,
        total_secs: 130.0,
        warmup_secs: 3.0,
        base_width: 2600,
        base_height: 1200,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.0,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        source_max_bpp_millibits: Some(45),
        channel_phases: vec![p_dip, p_open],
        ..Default::default()
    });
    r.print_summary();
    eprintln!(
        "[EXAM:E21d_extra] final_drs_long_edge={} final_target={}k max_wire={}k",
        r.final_drs_long_edge, r.final_target_kbps, r.max_wire_budget_kbps
    );
    assert_eq!(
        r.final_drs_long_edge, 2_600,
        "E21d: failed to recover all the way back to native 2600x1200 (final_drs_long_edge={})",
        r.final_drs_long_edge
    );
    assert!(
        r.final_target_kbps >= 8_000,
        "E21d: remained trapped at low bitrate ceiling (final_target={}k < 8000k)",
        r.final_target_kbps
    );
}

#[test]
fn exam_e21e_mobile_wan_no_false_120fps_on_rtt_dip_or_stall_flush() {
    // Replay live 05:08:02 (single 13ms RTT dip on 26ms 5G) + 05:10:25 (671ms stall burst flush)
    // over a 10 Mbps 120fps-capable mobile WAN link -> MUST stay rock-solid at 60fps (0 false
    // 120fps flips!).
    let p1 = ChannelPhase::clean(0.0, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 26.0);
    let p_dip = ChannelPhase::clean(10.0, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 13.0);
    let p_norm = ChannelPhase::clean(10.5, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 26.0);
    let p_stall = ChannelPhase::clean(20.0, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 670.0);
    let p_after = ChannelPhase::clean(20.7, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 35.0);
    let r = run_closed_loop_exam(&ExamConfig {
        name: "E21e_wan_no_false_120fps",
        seed: 0xE21E_0001,
        total_secs: 35.0,
        warmup_secs: 3.0,
        max_fps: 120,
        initial_kbps: 8_000,
        encoder_overshoot: 1.0,
        source_max_kbps: Some(6_700),
        channel_phases: vec![p1, p_dip, p_norm, p_stall, p_after],
        ..Default::default()
    });
    r.print_summary();
    eprintln!(
        "[EXAM:E21e_extra] max_target_fps={} max_wire={}k",
        r.max_target_fps, r.max_wire_budget_kbps
    );
    assert!(
        r.max_wire_budget_kbps >= 11_000,
        "E21e: must genuinely reach >= 11 Mbps wire regime (got {}k)",
        r.max_wire_budget_kbps
    );
    assert!(
        r.max_target_fps <= 60,
        "E21e: mobile WAN falsely flipped to {}fps on 13ms RTT dip or 670ms stall flush",
        r.max_target_fps
    );
}

#[test]
fn exam_e21f_adversarial_finite_policer_modest_recovery_and_hugging_and_collapse() {
    // Attack 1a: 3.5 Mbps dip -> modest 5.0 Mbps finite policer with 45 mBPP DRS.
    // 1920x886@60fps@45mBPP averages ~4.95 Mbps wire (VBV peaks ~5.6 Mbps > 5.0M), so once a
    // speculative nudge tests 1920 and hits the 5.0M wall, exponential cooldown backoff (NOT
    // reset by post-crash `delivered_more` below the failed ceiling!) must stop repeated
    // 1600 <-> 1920 oscillation (`res_rst <= 3`, `pli <= 1`).
    let p_dip = ChannelPhase::clean(0.0, 3_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p_modest = ChannelPhase::clean(14.0, 5_000_000.0, 24 * RTC_MAX_DATAGRAM_BYTES, 28.0);
    let r1 = run_closed_loop_exam(&ExamConfig {
        name: "E21f_3.5M_to_5.0M_drs",
        seed: 0xE21F_0001,
        total_secs: 180.0,
        warmup_secs: 3.0,
        base_width: 2600,
        base_height: 1200,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.0,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        source_max_bpp_millibits: Some(45),
        channel_phases: vec![p_dip, p_modest],
        ..Default::default()
    });
    r1.print_summary();

    // Attack 1b: 3.5 Mbps dip -> 6.5 Mbps finite policer with 45 mBPP DRS.
    // Must recover 1600 -> 1920 cleanly and hold 1920 without blowing wire budget to 14.8 Mbps
    // or oscillating 1920 <-> 2600 (`final_drs == 1920`, `res_rst <= 4`, `pli <= 1`, `max_wire <= 13_000k`).
    let p_dip_b = ChannelPhase::clean(0.0, 3_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p_modest_b = ChannelPhase::clean(14.0, 6_500_000.0, 28 * RTC_MAX_DATAGRAM_BYTES, 28.0);
    let r1b = run_closed_loop_exam(&ExamConfig {
        name: "E21f_3.5M_to_6.5M_drs",
        seed: 0xE21F_001B,
        total_secs: 180.0,
        warmup_secs: 3.0,
        base_width: 2600,
        base_height: 1200,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.0,
        enable_resolution_ladder: true,
        use_bpp_drs_ladder: true,
        source_max_bpp_millibits: Some(45),
        channel_phases: vec![p_dip_b, p_modest_b],
        ..Default::default()
    });
    r1b.print_summary();

    // Attack 2: Semi-active 3.4 Mbps scene hugging a finite 4.5 Mbps policer.
    // Must NOT creep ceiling to `2.25 * 3.4M = 7.7 Mbps` and blow out when full motion resumes!
    let ch_45 = ChannelPhase::clean(0.0, 4_500_000.0, 20 * RTC_MAX_DATAGRAM_BYTES, 28.0);
    let r2 = run_closed_loop_exam(&ExamConfig {
        name: "E21f_3.4M_hugging_4.5M_policer",
        seed: 0xE21F_0002,
        total_secs: 120.0,
        warmup_secs: 6.0,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.0,
        gop_frames: 1_800,
        source_max_kbps: Some(3_400),
        source_max_kbps_window: Some((6.0, 105.0)),
        channel_phases: vec![ch_45],
        ..Default::default()
    });
    r2.print_summary();

    // Attack 3: Real deep-buffer capacity collapse while cruising (`10 Mbps -> 2.4 Mbps`, 512 KiB
    // deep buffer, RTT crosses > 700ms). `proven_cruise_rtt_glitch` must expire past 850ms and
    // anchor the true 2.4 Mbps bottleneck BEFORE filling the buffer to multi-second overflow!
    let p_high = ChannelPhase::clean(0.0, 10_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let p_collapse = ChannelPhase::clean(15.0, 2_400_000.0, 512 * 1024, 30.0);
    let r3 = run_closed_loop_exam(&ExamConfig {
        name: "E21f_10M_to_2.4M_deep_collapse",
        seed: 0xE21F_0003,
        total_secs: 45.0,
        warmup_secs: 3.0,
        max_fps: 60,
        initial_kbps: 12_000,
        encoder_overshoot: 1.0,
        gop_frames: 1_800,
        channel_phases: vec![p_high, p_collapse],
        ..Default::default()
    });
    r3.print_summary();

    assert!(
        r1.resolution_restarts <= 3 && r1.pli_measured <= 1,
        "E21f Attack 1a failed: 3.5M->5.0M finite policer oscillated (drs={}, rst={}, pli={})",
        r1.final_drs_long_edge,
        r1.resolution_restarts,
        r1.pli_measured
    );
    assert!(
        r1b.final_drs_long_edge == 1_920
            && r1b.resolution_restarts <= 4
            && r1b.pli_measured <= 1
            && r1b.max_wire_budget_kbps <= 13_000,
        "E21f Attack 1b failed: 3.5M->6.5M finite policer regressed (drs={}, rst={}, pli={}, max_wire={}k)",
        r1b.final_drs_long_edge,
        r1b.resolution_restarts,
        r1b.pli_measured,
        r1b.max_wire_budget_kbps
    );
    assert!(
        r2.max_wire_budget_kbps <= 6_500 && r2.pli_measured <= 1,
        "E21f Attack 2 failed: 3.4M scene hugging 4.5M policer crept wire budget to {}k / pli={}",
        r2.max_wire_budget_kbps,
        r2.pli_measured
    );
    assert!(
        r3.final_target_kbps <= 2_600
            && r3.p95_queue_delay_ms < 1_000.0
            && r3.steady_tail_loss_pct < 1.0,
        "E21f Attack 3 failed: 10M->2.4M deep-buffer Cruise collapse stalled (final_target={}k p95_q={:.1}ms tail_loss={:.2}%)",
        r3.final_target_kbps,
        r3.p95_queue_delay_ms,
        r3.steady_tail_loss_pct
    );
}

#[test]
fn exam_rc7_clean_lan_audio_ring_stays_low_and_recovers_after_startup_spike() {
    // Part 1: Clean 4ms Mac LAN sending 20ms (960-frame) Opus chunks with +/-1.5ms Wi-Fi jitter
    // and an initial 40ms startup drift -> ring MUST settle <= 34ms (not 45-64ms!) with 0 underruns.
    let mut mac_ring = AudioRingSim::new();
    let mut rng = SplitMix64::new(0x0C70_AA01);
    let mut pts_ms = 0.0f64;
    // Initial 2 extra bunched packets simulating startup clock drift (~40ms extra in ring).
    for i in 0..2u64 {
        pts_ms += 20.0;
        mac_ring.on_packet(1_000.0 + i as f64, pts_ms, 20.0, false);
    }
    let mut mac_tail_max_ms = 0.0f64;
    for step in 0..1_000u64 {
        pts_ms += 20.0;
        let jitter = rng.next_range(-1.5, 1.5);
        let now_ms = 1_040.0 + step as f64 * 20.0 + jitter;
        mac_ring.on_packet(now_ms, pts_ms, 20.0, step >= 50);
        if step >= 500 {
            mac_tail_max_ms = mac_tail_max_ms.max(mac_ring.buffered_ms);
        }
    }
    eprintln!(
        "[EXAM:rc7_mac_lan_audio] target={:.1}ms soft_extra={:.1}ms tail_max_ring={:.1}ms underruns={}",
        mac_ring.target_ms, mac_ring.soft_extra_ms, mac_tail_max_ms, mac_ring.underruns
    );
    assert_eq!(
        mac_ring.underruns, 0,
        "rc7 Mac LAN 20ms audio must have 0 underruns"
    );
    assert!(
        mac_ring.target_ms <= 12.0 && mac_tail_max_ms <= 34.0,
        "rc7 Mac LAN 20ms audio ring drifted too high: target={:.1}ms tail_max={:.1}ms (> 34ms)",
        mac_ring.target_ms,
        mac_tail_max_ms
    );

    // Part 2: Clean 4ms Windows LAN sending 10ms frames suffers ONE cold-start IDR packet-loss
    // burst at t=1.5s (55ms late arrival -> underruns + 50ms bunched refill), then runs cleanly
    // for 18s -> ring MUST recover cleanly back to <= 24ms (not stuck at 62-71ms!).
    let mut win_ring = AudioRingSim::new();
    let mut w_pts = 0.0f64;
    let mut w_tail_max_ms = 0.0f64;
    for i in 0..2_000u64 {
        w_pts += 10.0;
        let base_ms = 1_000.0 + i as f64 * 10.0;
        let arr_ms = if (150..155).contains(&i) {
            // Cold-start 503 KB IDR stalls 5 packets by ~55ms, then delivers them bunched.
            1_000.0 + 150.0 * 10.0 + 55.0 + (i - 150) as f64 * 0.5
        } else {
            base_ms + rng.next_range(-1.0, 1.0)
        };
        win_ring.on_packet(arr_ms, w_pts, 10.0, i >= 20);
        if i >= 1_800 {
            w_tail_max_ms = w_tail_max_ms.max(win_ring.buffered_ms);
        }
    }
    eprintln!(
        "[EXAM:rc7_win_lan_audio] target={:.1}ms soft_extra={:.1}ms tail_max_ring={:.1}ms underruns={}",
        win_ring.target_ms, win_ring.soft_extra_ms, w_tail_max_ms, win_ring.underruns
    );
    assert!(
        win_ring.target_ms <= 12.0 && w_tail_max_ms <= 24.0,
        "rc7 Win LAN 10ms audio stayed inflated after cold-start burst: target={:.1}ms tail_max={:.1}ms (> 24ms)",
        win_ring.target_ms,
        w_tail_max_ms
    );
}

#[test]
fn exam_rc7_probe_up_does_not_recrash_same_cellular_wall_every_23s() {
    // Exact replay of real 2027-01-01T03:56 rc.7 cellular incident:
    // ~5.5 Mbps real cellular policer ceiling (24 pkts buffer, 34ms RTT +/- 5ms jitter, MFT
    // overshoot 1.35x, 128 kbps audio) over 180s. In rc.7, ProbeUp climbed 3756 -> 5228
    // (wire=6636k) -> 12.9% loss (pli=6), then 23s later climbed 3822 -> 5713 (wire=7240k) ->
    // 13.3% loss (pli=7)! With loss-wall memory + exponential probe backoff + overshoot bounding,
    // steady-state wire budget MUST NOT overshoot into repeated 6.6-7.2 Mbps crashes!
    let mut ch = ChannelPhase::clean(0.0, 5_500_000.0, 24 * RTC_MAX_DATAGRAM_BYTES, 34.0);
    ch.jitter_one_way_ms = 5.0;

    let r = run_closed_loop_exam(&ExamConfig {
        name: "RC7_0356_5_5M_cellular_wall_180s",
        seed: 0x0C70_0356,
        total_secs: 180.0,
        warmup_secs: 8.0,
        max_fps: 60,
        initial_kbps: 7_000,
        encoder_overshoot: 1.35,
        idr_multiplier: 6.0,
        idr_min_bytes: 55_000,
        idr_max_bytes: 110_000,
        audio_kbps: 128,
        audio_burst_period_ms: 20,
        gamepad_ull: true,
        channel_phases: vec![ch],
        ..Default::default()
    });
    r.print_summary();

    let post_warmup_max_wire = r
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 20.0)
        .map(|s| s.wire_budget_kbps)
        .max()
        .unwrap_or(0);
    let severe_loss_seconds = r
        .timeline
        .iter()
        .filter(|s| s.t_sec >= 20.0 && s.loss_rate >= 0.08)
        .count();
    eprintln!(
        "[EXAM:rc7_0356_extra] post_warmup_max_wire={}k severe_loss_secs={} probe_up_entries={} pli={}",
        post_warmup_max_wire, severe_loss_seconds, r.probe_up_entries, r.pli_measured
    );

    assert!(
        post_warmup_max_wire <= 6_500,
        "rc7 03:56: ProbeUp still overshot 5.5M cellular wall to {}k (> 6500k; live hit 7240k!)",
        post_warmup_max_wire
    );
    assert!(
        severe_loss_seconds <= 1,
        "rc7 03:56: ProbeUp kept re-crashing into >=8% loss ({severe_loss_seconds} seconds in 160s!)"
    );
    assert!(
        r.pli_measured <= 2,
        "rc7 03:56: repeated cellular wall crashes triggered pli={} (> 2)",
        r.pli_measured
    );
    assert!(
        r.steady_tail_loss_pct < 2.5,
        "rc7 03:56: steady tail loss {:.2}% >= 2.5%",
        r.steady_tail_loss_pct
    );
    assert!(
        r.wire_utilization_pct >= 55.0,
        "rc7 03:56: over-throttled 5.5M link to {:.1}% utilization (< 55%)",
        r.wire_utilization_pct
    );
    assert!(
        r.active_delivered_fps >= 50.0,
        "rc7 03:56: active FPS dropped to {:.1} (< 50)",
        r.active_delivered_fps
    );
}

// ===========================================================================
// E22: Real 13:37 Cellular 10.5 Mbps HDR10 + 144 KB IDR Burst Baseline Exam
// ===========================================================================

#[test]
fn exam_e22_cellular_10_5m_hdr10_144kb_idr() {
    // Faithfully reproduces the user's real 13:37 cellular HDR10 log:
    // - 10.5 Mbps shallow policer (~10-packet bucket, within the 8–12 packet window)
    // - 32ms base RTT (±2ms cellular jitter)
    // - 60fps 4K HDR10 active stream with 144 KB IDR burst on startup / PLI
    // - 40s closed-loop run recording PR-1 baseline metrics for PR-2 & PR-3 gains
    //   (target in PR-3: steady_target_kbps >= 8_500 kbps / utilization_pct >= 82%).
    let mut ch = ChannelPhase::clean(0.0, 10_500_000.0, 10 * RTC_MAX_DATAGRAM_BYTES, 32.0);
    ch.jitter_one_way_ms = 2.0;

    let cfg = ExamConfig {
        name: "E22_cellular_10_5m_hdr10_144kb_idr",
        seed: 0xE022_1337,
        total_secs: 40.0,
        warmup_secs: 4.0,
        base_width: 3840,
        base_height: 2160,
        max_fps: 60,
        initial_kbps: 5_000,
        max_kbps: 50_000,
        encoder_overshoot: 1.0,
        idr_multiplier: 8.0,
        idr_min_bytes: 144_000,
        idr_max_bytes: 148_000,
        gop_frames: 1_800,
        audio_kbps: 128,
        audio_burst_period_ms: 20,
        gamepad_ull: true,
        encoder_vbv_lag_ms: 150,
        encoder_floor_kbps: 800,
        channel_phases: vec![ch],
        scene_phases: vec![ScenePhase {
            start_sec: 0.0,
            kind: SceneKind::ActiveMotion,
        }],
        ..Default::default()
    };

    let r = run_closed_loop_exam(&cfg);
    r.print_summary();

    let steady_samples: Vec<&PhaseSnapshot> =
        r.timeline.iter().filter(|s| s.t_sec >= 10.0).collect();
    assert!(
        !steady_samples.is_empty(),
        "E22 must collect steady-state timeline samples (t >= 10s)"
    );
    let steady_target_kbps = (steady_samples
        .iter()
        .map(|s| u64::from(s.target_kbps))
        .sum::<u64>() as f64
        / steady_samples.len() as f64)
        .round() as u32;
    let steady_wire_kbps = (steady_samples
        .iter()
        .map(|s| u64::from(s.wire_budget_kbps))
        .sum::<u64>() as f64
        / steady_samples.len() as f64)
        .round() as u32;
    let steady_enc_gain_ewma =
        steady_samples.iter().map(|s| s.enc_gain_ewma).sum::<f64>() / steady_samples.len() as f64;

    let first_ge_8500_sec = r
        .timeline
        .iter()
        .find(|s| s.target_kbps >= 8_500)
        .map(|s| s.t_sec);

    eprintln!(
        "[EXAM:E22_gate] converge_sec={:?} steady_target_kbps={} steady_wire_kbps={} enc_gain_ewma={:.3} (final={:.3} max={:.3}) pli_count={} (measured={}) utilization_pct={:.1}% goodput_kbps={:.0} active_fps={:.1} max_freeze_ms={:.0} probes={:?}",
        first_ge_8500_sec,
        steady_target_kbps,
        steady_wire_kbps,
        steady_enc_gain_ewma,
        r.final_enc_gain_ewma,
        r.max_enc_gain_ewma,
        r.pli_total,
        r.pli_measured,
        r.wire_utilization_pct,
        r.goodput_kbps,
        r.active_delivered_fps,
        r.max_freeze_ms,
        r.micro_probe_stats,
    );

    // PR-3 Hard Acceptance Gate for E22 (`10.5 Mbps` cellular HDR10 + `144 KB` IDR):
    assert!(
        first_ge_8500_sec.is_some_and(|t| t <= 3.5),
        "E22 must converge to >= 8,500 kbps within <3s, got {first_ge_8500_sec:?}s"
    );
    assert!(
        steady_target_kbps >= 8_500,
        "E22 steady_target_kbps={steady_target_kbps} < 8_500 kbps"
    );
    assert!(
        r.wire_utilization_pct >= 82.0,
        "E22 utilization_pct={:.1}% < 82.0%",
        r.wire_utilization_pct
    );
    assert!(
        r.pli_measured <= 1,
        "E22 pli_measured={} > 1",
        r.pli_measured
    );
    assert!(
        steady_enc_gain_ewma <= 1.05 && r.max_enc_gain_ewma <= 1.10,
        "E22 enc_gain_ewma drifted from 1.0: steady={steady_enc_gain_ewma:.3} max={:.3}",
        r.max_enc_gain_ewma
    );
    assert!(
        r.active_delivered_fps >= 58.5,
        "E22 active_fps={:.1} < 58.5",
        r.active_delivered_fps
    );
    assert!(
        r.max_freeze_ms <= 150.0,
        "E22 max_freeze_ms={:.0}ms > 150ms",
        r.max_freeze_ms
    );
}

// ===========================================================================
// E23..E25: PR-3 BWE v4 Micro-Probe, η_marg, v1/v2 Interop & SendStarved Exams
// ===========================================================================

#[test]
fn exam_e23_policer_vs_wireless_marginal_efficiency() {
    use vela_transport::rtc::PathLossClass;

    // Part A: Shallow policer wall (`6.0 Mbps`, 8-pkt bucket, 30ms RTT, 0% wireless loss).
    // Bounded Toe-Dip + Symmetric Drain must classify `PolicerWall` with zero video rate cliffs
    // and `<= 1` PLI!
    let mut ch_wall = ChannelPhase::clean(0.0, 6_000_000.0, 8 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    ch_wall.jitter_one_way_ms = 1.5;
    let r_wall = run_closed_loop_exam(&ExamConfig {
        name: "E23a_shallow_policer_wall",
        seed: 0xE023_0001,
        total_secs: 35.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 7_500,
        encoder_overshoot: 1.0,
        audio_kbps: 128,
        channel_phases: vec![ch_wall],
        ..Default::default()
    });
    r_wall.print_summary();
    eprintln!(
        "[EXAM:E23a_extra] stats={:?} pads={} max_jump={:.1}%",
        r_wall.micro_probe_stats, r_wall.probe_pads_received, r_wall.max_steady_target_jump_pct
    );
    assert!(
        r_wall.micro_probe_stats.wall_hits >= 1,
        "E23a: shallow policer must trigger >= 1 WallHit, got {:?}",
        r_wall.micro_probe_stats
    );
    assert_eq!(
        r_wall.micro_probe_stats.last_loss_class,
        PathLossClass::PolicerWall,
        "E23a: shallow policer must classify PolicerWall"
    );
    assert!(
        r_wall.pli_measured <= 1,
        "E23a: bounded Toe-Dip must stay <= 1 PLI on shallow policer, got {}",
        r_wall.pli_measured
    );
    assert!(
        r_wall.wire_utilization_pct >= 75.0,
        "E23a: shallow policer utilization {:.1}% < 75%",
        r_wall.wire_utilization_pct
    );

    // Part B: 3% random wireless loss with genuine headroom after a 6 Mbps dip (`6M -> 20M`
    // while keeping 3.0% random wireless loss throughout). `η_marg >= 0.75` must classify
    // `WirelessLoss` and cascade cleanly above 12 Mbps with RS FEC healing (<= 1 PLI)!
    let mut ch_dip = ChannelPhase::clean(0.0, 6_000_000.0, 16 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    ch_dip.wireless_loss_rate = 0.03;
    let mut ch_open = ChannelPhase::clean(6.0, 20_000_000.0, 48 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    ch_open.wireless_loss_rate = 0.03;
    let r_wl = run_closed_loop_exam(&ExamConfig {
        name: "E23b_wireless_3pct_headroom",
        seed: 0xE023_0002,
        total_secs: 35.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 7_500,
        encoder_overshoot: 1.0,
        audio_kbps: 128,
        channel_phases: vec![ch_dip, ch_open],
        ..Default::default()
    });
    r_wl.print_summary();
    eprintln!(
        "[EXAM:E23b_extra] stats={:?} final_target={}k max_target={}k",
        r_wl.micro_probe_stats, r_wl.final_target_kbps, r_wl.max_target_kbps
    );
    assert!(
        r_wl.micro_probe_stats.breakthroughs >= 1,
        "E23b: wireless-loss path with headroom must break through via η_marg >= 0.75, got {:?}",
        r_wl.micro_probe_stats
    );
    assert!(
        r_wl.final_target_kbps >= 11_000 || r_wl.max_target_kbps >= 12_000,
        "E23b: wireless-loss path must recover cleanly past 12 Mbps, final={}k max={}k",
        r_wl.final_target_kbps,
        r_wl.max_target_kbps
    );
    assert!(
        r_wl.pli_measured <= 2,
        "E23b: RS FEC must heal 3% wireless loss without PLI storm, got {}",
        r_wl.pli_measured
    );
}

#[test]
fn exam_e24_v1_v2_interop_and_reverse_loss_immunity() {
    // Part A: `v2` peer under severe `30%` reverse `0x18` feedback loss on a 10 Mbps path.
    // Cumulative `RtcFeedbackRxCountersV2` stays 100% immune to reverse feedback loss!
    let mut ch_rev = ChannelPhase::clean(0.0, 10_000_000.0, 16 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    ch_rev.reverse_loss_rate = 0.30;
    let r_v2 = run_closed_loop_exam(&ExamConfig {
        name: "E24a_v2_30pct_reverse_loss",
        seed: 0xE024_0001,
        total_secs: 35.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 5_000,
        encoder_overshoot: 1.0,
        audio_kbps: 128,
        peer_v1_mode: false,
        channel_phases: vec![ch_rev],
        ..Default::default()
    });
    r_v2.print_summary();
    eprintln!(
        "[EXAM:E24a_extra] stats={:?} pads={}",
        r_v2.micro_probe_stats, r_v2.probe_pads_received
    );
    assert!(
        r_v2.wire_utilization_pct >= 75.0,
        "E24a: v2 under 30% reverse loss dropped utilization to {:.1}% (< 75%)",
        r_v2.wire_utilization_pct
    );
    assert!(
        r_v2.active_delivered_fps >= 55.0,
        "E24a: v2 under 30% reverse loss dropped active_fps to {:.1} (< 55)",
        r_v2.active_delivered_fps
    );
    assert!(
        r_v2.pli_measured <= 2,
        "E24a: v2 under 30% reverse loss had pli={} (> 2)",
        r_v2.pli_measured
    );

    // Part B: Legacy `v1` peer (no `RX_COUNTERS` trailer, no `0x1D` probe pads) on a 6 Mbps
    // link with a light 2.4 Mbps scene after anchoring. MUST emit ZERO `0x1D` pads, incur zero
    // decode errors, resolve probes neutrally (`Inconclusive`), and sustain clean playback!
    let ch_v1 = ChannelPhase::clean(0.0, 6_000_000.0, 14 * RTC_MAX_DATAGRAM_BYTES, 30.0);
    let r_v1 = run_closed_loop_exam(&ExamConfig {
        name: "E24b_v1_legacy_interop",
        seed: 0xE024_0002,
        total_secs: 30.0,
        warmup_secs: 4.0,
        max_fps: 60,
        initial_kbps: 7_500,
        encoder_overshoot: 1.0,
        audio_kbps: 128,
        source_max_kbps: Some(2_400),
        source_max_kbps_window: Some((6.0, 30.0)),
        peer_v1_mode: true,
        channel_phases: vec![ch_v1],
        ..Default::default()
    });
    r_v1.print_summary();
    eprintln!(
        "[EXAM:E24b_extra] stats={:?} pads={}",
        r_v1.micro_probe_stats, r_v1.probe_pads_received
    );
    assert_eq!(
        r_v1.probe_pads_received, 0,
        "E24b: legacy v1 peer must NEVER receive 0x1D RtcProbePad datagrams"
    );
    assert!(
        r_v1.active_delivered_fps >= 55.0,
        "E24b: legacy v1 peer playback degraded to {:.1} fps (< 55)",
        r_v1.active_delivered_fps
    );
    assert!(
        r_v1.pli_measured <= 2,
        "E24b: legacy v1 peer had pli={} (> 2)",
        r_v1.pli_measured
    );
}

#[test]
fn exam_e25_quic_send_starved_probe_non_wall_hit() {
    use vela_protocol::{
        RTC_CAPS_FLAG_PROBE_PAD, RTC_CAPS_FLAG_RX_COUNTERS, RtcCapabilitiesHeader,
    };
    use vela_transport::rtc::probe::{PROBE_INTERVAL_INITIAL, ProbeStage};

    let t0 = Instant::now();
    let rtt = Duration::from_millis(30);
    let mut sender = RtcSenderEngine::new(
        6_500,
        50_000,
        60,
        RtcRoutingPolicy::ForceRtcIfNegotiated,
        t0,
    );
    sender.set_peer_capabilities_header(RtcCapabilitiesHeader {
        version: RTC_PROTOCOL_VERSION,
        max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
        fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
        adaptive_enabled: true,
        feature_flags: RTC_CAPS_FLAG_RX_COUNTERS | RTC_CAPS_FLAG_PROBE_PAD,
    });
    sender.set_audio_bitrate_kbps(128);
    let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(RTC_MAX_DATAGRAM_BYTES));

    let mut receiver = RtcReceiverEngine::new(t0);
    receiver.set_emit_rx_counters_v2(true);

    let mut now = t0;
    let mut frame_id = 1u32;
    let mut batch = Vec::with_capacity(16);
    let mut saw_isolated_base_pacer = false;

    // Helper: run `dur_ms` of active 60fps traffic over a clean link, optionally starving QUIC
    // send admission during micro-probe `Impulse` (`starve_impulse = true`).
    let mut drive = |sender: &mut RtcSenderEngine,
                     receiver: &mut RtcReceiverEngine,
                     now: &mut Instant,
                     frame_id: &mut u32,
                     dur_ms: u64,
                     enc_kbps: u32,
                     drop_excess_above_kbps: Option<u32>,
                     starve_impulse: bool,
                     saw_iso: &mut bool| {
        let end = *now + Duration::from_millis(dur_ms);
        let mut next_frame = *now;
        let mut next_fb = *now + Duration::from_millis(20);
        let mut bucket = 8.0 * RTC_MAX_DATAGRAM_BYTES as f64;
        let mut last_bucket = *now;
        while *now < end {
            if next_frame <= *now {
                let bytes = ((f64::from(enc_kbps) * 125.0) / 60.0).round() as usize;
                let hdr = VideoFrameHeader {
                    gop_id: 1,
                    frame_id: *frame_id,
                    pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: if *frame_id == 1 {
                        VIDEO_FLAG_KEYFRAME
                    } else {
                        0
                    },
                };
                *frame_id += 1;
                let _ = sender.enqueue_video_frame(&hdr, &vec![0x42u8; bytes], *now);
                next_frame += Duration::from_micros(16_667);
            }
            if sender.micro_probe_stage() == ProbeStage::Impulse
                && sender.pacer_rate_bps() > sender.base_pacer_rate_bps()
            {
                *saw_iso = true;
            }
            sender
                .prepare_tx_batch_into(8, *now, &mut batch)
                .expect("prepare_tx_batch_into");
            if !batch.is_empty() {
                let admit_n = if starve_impulse && sender.micro_probe_stage() == ProbeStage::Impulse
                {
                    // Simulate local QUIC send backpressure during probe impulse: reject >= 50%!
                    batch.len() / 3
                } else {
                    batch.len()
                };
                for pkt in batch.drain(..admit_n) {
                    let wire = pkt.wire.clone();
                    sender.commit_admitted_datagram(pkt, *now);
                    let allow = if let Some(cap_kbps) = drop_excess_above_kbps {
                        let dt = now.saturating_duration_since(last_bucket).as_secs_f64();
                        last_bucket = *now;
                        bucket = (bucket + f64::from(cap_kbps) * 125.0 * dt)
                            .min(8.0 * RTC_MAX_DATAGRAM_BYTES as f64);
                        if bucket >= wire.len() as f64 {
                            bucket -= wire.len() as f64;
                            true
                        } else {
                            false
                        }
                    } else {
                        true
                    };
                    if allow {
                        let rx_t = *now + rtt / 2;
                        if wire.first().copied()
                            == Some(vela_protocol::DatagramKind::RtcProbePad as u8)
                        {
                            let _ = receiver.on_probe_pad_bytes(wire, rx_t);
                        } else {
                            let _ = receiver.on_shard_bytes(wire, rx_t);
                        }
                    }
                }
                if !batch.is_empty() {
                    sender.requeue_backpressured_drain(batch.drain(..), *now);
                }
            }
            if next_fb <= *now {
                if let Some(fb_bytes) = receiver.poll_feedback_datagram(*now, rtt).unwrap() {
                    let fb = VideoFeedbackDatagram::decode(&fb_bytes).unwrap();
                    let _ = sender.on_feedback(&fb, *now, rtt);
                }
                next_fb += Duration::from_millis(20);
            }
            *now += Duration::from_millis(2);
        }
    };

    // 1. Anchor C_hat near 6.0 Mbps via a brief policed warm phase, then settle into Cruise.
    drive(
        &mut sender,
        &mut receiver,
        &mut now,
        &mut frame_id,
        1_800,
        7_500,
        Some(6_000),
        false,
        &mut saw_isolated_base_pacer,
    );
    drive(
        &mut sender,
        &mut receiver,
        &mut now,
        &mut frame_id,
        1_000,
        5_200,
        None,
        false,
        &mut saw_isolated_base_pacer,
    );
    let anchored_ceil = sender
        .gcc()
        .proven_ceiling_kbps()
        .expect("E25 must anchor proven ceiling before probing");
    assert_eq!(
        sender.gcc().phase(),
        vela_transport::rtc::gcc::BbrPhase::Cruise
    );

    // 2. Run 5s with local QUIC backpressure starving probe Impulse -> MUST resolve `SendStarved`,
    //    NEVER `WallHit`, NEVER escalate `T_probe` past 4s, NEVER cut `C_hat`!
    drive(
        &mut sender,
        &mut receiver,
        &mut now,
        &mut frame_id,
        5_000,
        5_200,
        None,
        true,
        &mut saw_isolated_base_pacer,
    );
    let stats_starved = sender.micro_probe_stats();
    eprintln!(
        "[EXAM:E25_starved] stats={stats_starved:?} ceil={:?}",
        sender.gcc().proven_ceiling_kbps()
    );
    assert!(
        saw_isolated_base_pacer,
        "E25: base_pacer_rate_bps() must stay strictly below probe-elevated pacer_rate_bps()"
    );
    assert!(
        stats_starved.send_starved >= 1,
        "E25: QUIC backpressure during Impulse must resolve SendStarved, got {stats_starved:?}"
    );
    assert_eq!(
        stats_starved.wall_hits, 0,
        "E25: SendStarved must NEVER be misclassified as WallHit"
    );
    assert_eq!(
        stats_starved.probe_interval, PROBE_INTERVAL_INITIAL,
        "E25: SendStarved must NEVER escalate T_probe backoff"
    );
    assert_eq!(
        sender.gcc().proven_ceiling_kbps(),
        Some(anchored_ceil),
        "E25: SendStarved must preserve C_hat intact"
    );

    // 3. Remove QUIC backpressure on the open link -> very next 4s probe immediately achieves
    //    Breakthrough (proving T_probe was NOT backed off to 8s/16s)!
    drive(
        &mut sender,
        &mut receiver,
        &mut now,
        &mut frame_id,
        4_800,
        5_200,
        None,
        false,
        &mut saw_isolated_base_pacer,
    );
    let stats_after = sender.micro_probe_stats();
    eprintln!(
        "[EXAM:E25_recovered] stats={stats_after:?} ceil={:?}",
        sender.gcc().proven_ceiling_kbps()
    );
    assert!(
        stats_after.breakthroughs >= 1,
        "E25: unstarved probe 4s after SendStarved must immediately Breakthrough, got {stats_after:?}"
    );
}
