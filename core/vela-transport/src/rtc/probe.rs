//! Bounded Toe-Dip + Symmetric Drain Micro-Probe controller and `η_marg` load-response
//! classifier (`rtc/probe.rs`).
//!
//! Decouples capacity-expansion probing and policer-vs-wireless loss classification cleanly from
//! the minimal 3-state (`Startup` / `Cruise` / `Drain`) rate controller in [`super::gcc`]:
//! - **Zero video bitrate cut during probing**: `GccController` stays in `Cruise` (`0.94 * C_hat`),
//!   while `MicroProbeController` elevates only `FramePacer`'s wire rate for a bounded impulse
//!   `Δt_p = clamp(RTT, 24ms, 36ms)` with excess bytes strictly capped at `<= 3.5 * MTU` on Toe-Dip,
//!   followed immediately by a **Symmetric Drain Shadow** (`(1 - ε) * C_hat` for `Δt_p`, net queue
//!   integral `= 0`).
//! - **Single-packet-quantum `0x1D RtcProbePad` fill**: active video shards always take priority;
//!   remaining probe bytes are emitted one `0x1D` pad at a time (zero burst credit accumulation).
//!   Legacy `v1` peers without `PROBE_PAD` fall back cleanly to `ProbeOutcome::Inconclusive` when
//!   video alone cannot achieve the planned probe load.
//! - **Marginal Delivery Efficiency (`η_marg = ΔR_deliv / ΔR_send`)**: separates flat-queue
//!   shallow policers (`η_marg < 0.40`) from random/bursty wireless loss (`η_marg >= 0.75` with
//!   flat queue -> healed by RS FEC, zero rate cut).
//! - **`SendStarved` & `DelayBoundedBbr` safety**: local QUIC backpressure (`< 92%` planned bytes
//!   admitted) aborts neutrally as `ProbeOutcome::SendStarved` (NEVER `WallHit`), and probe pacing
//!   excess is isolated from `base_pacer_rate_bps()` so it never inflates `rtc_cwnd_floor`.

use std::time::{Duration, Instant};

use vela_protocol::{RTC_MAX_DATAGRAM_BYTES, RtcFeedbackRxCountersV2, RtcProbePadDatagram};

/// First Toe-Dip impulse relative headroom (`+14%` above `C_hat`).
pub const PROBE_INITIAL_EPSILON: f64 = 0.14;
/// Cascading probe multipliers after a clean Toe-Dip breakthrough (`1.28x -> 1.60x -> 2.00x`).
pub const PROBE_CASCADE_MULTS: [f64; 3] = [1.28, 1.60, 2.00];
/// Minimum Toe-Dip / micro-probe impulse duration (`24ms`).
pub const PROBE_MIN_DURATION: Duration = Duration::from_millis(24);
/// Maximum Toe-Dip / micro-probe impulse duration (`36ms`).
pub const PROBE_MAX_DURATION: Duration = Duration::from_millis(36);
/// Hard Toe-Dip excess-byte ceiling (`3.5 * 1080 B = 3,780 B < 4`-pkt E20 zero-buffer bucket).
pub const PROBE_MAX_EXCESS_BYTES: usize = 3_780;
/// Single-packet-quantum `0x1D RtcProbePad` wire size (`1,000 B <= 1,080 B`).
pub const PROBE_PAD_WIRE_BYTES: usize = 1_000;
/// Pad payload length inside a `1,000 B` `0x1D RtcProbePadDatagram`.
pub const PROBE_PAD_LEN: u16 = (PROBE_PAD_WIRE_BYTES - RtcProbePadDatagram::HEADER_LEN) as u16;
/// Initial probe cooldown interval (`4s`), exponentially backing off `4s -> 8s -> 16s -> 32s`
/// on confirmed wall hits and resetting on roam, handover, or breakthrough.
pub const PROBE_INTERVAL_INITIAL: Duration = Duration::from_secs(4);
pub const PROBE_INTERVAL_MAX: Duration = Duration::from_secs(32);
/// Active-session send-rate floor (`500 kbps`): never probe static/idle streams (`E03`/`E21c`).
pub const PROBE_MIN_ACTIVE_SEND_KBPS: u32 = 500;
/// Minimum admitted-to-planned wire ratio (`92%`) required to evaluate a probe; lower admission
/// due to local QUIC backpressure resolves neutrally as `ProbeOutcome::SendStarved`.
pub const PROBE_SEND_STARVED_RATIO: f64 = 0.92;
/// Marginal delivery efficiency threshold (`>= 0.75`) confirming genuine headroom / wireless loss.
pub const PROBE_WIRELESS_ETA_MIN: f64 = 0.75;
/// Marginal delivery efficiency ceiling (`< 0.40`) confirming a finite policer / capacity wall.
pub const PROBE_POLICER_ETA_MAX: f64 = 0.40;

#[inline]
fn wrapping_ts_diff_us(later: u32, earlier: u32) -> i64 {
    i64::from(later.wrapping_sub(earlier) as i32)
}

/// Physical path-loss classification derived from controlled load-response (`η_marg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathLossClass {
    /// Insufficient load delta or send-starved probe; keep observing, never blindly cut.
    #[default]
    Inconclusive,
    /// Flat-queue random or bursty wireless loss (`η_marg >= 0.75`, flat queue): healed by RS FEC
    /// with zero rate cut.
    WirelessLoss,
    /// Finite policer / capacity wall (`η_marg < 0.40` or excess-triggered queue/loss surge).
    PolicerWall,
}

/// Pure DP2 marginal delivery efficiency classifier (`η_marg = ΔR_deliv / ΔR_send`).
///
/// Distinguishes a flat-queue shallow policer wall (`η_marg ≈ 0`, excess dropped) from random or
/// bursty wireless loss (`η_marg ≈ 1 - p >= 0.75`, flat queue) without blind cuts.
pub fn classify_marginal_efficiency(
    delta_send_kbps: f64,
    delta_deliv_kbps: f64,
    delta_queue_ms: f64,
    probe_excess_loss: f64,
    queue_thresh_ms: f64,
) -> (PathLossClass, f64) {
    if !delta_send_kbps.is_finite() || delta_send_kbps < 150.0 {
        return (PathLossClass::Inconclusive, 0.0);
    }
    let eta = (delta_deliv_kbps / delta_send_kbps).clamp(-1.0, 2.0);
    if delta_queue_ms >= queue_thresh_ms || probe_excess_loss > 0.025 || eta < PROBE_POLICER_ETA_MAX
    {
        (PathLossClass::PolicerWall, eta)
    } else if eta >= PROBE_WIRELESS_ETA_MIN
        && delta_queue_ms < queue_thresh_ms
        && probe_excess_loss <= 0.02
    {
        (PathLossClass::WirelessLoss, eta)
    } else {
        (PathLossClass::Inconclusive, eta)
    }
}

/// Current lifecycle stage of the bounded micro-probe cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProbeStage {
    #[default]
    Idle,
    /// Active `+ε` micro-probe impulse (`24–36ms`, Toe-Dip excess `<= 3.5 * MTU`).
    Impulse,
    /// Symmetric Drain Shadow (`(1 - ε) * C_hat` for `Δt_p`, net queue integral `= 0`).
    DrainShadow,
    /// Waiting `~1.2 * RTT` for probe-tagged packets and `0x18` feedback to settle.
    Observe,
}

/// Resolution of a completed or aborted micro-probe cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// Local QUIC admission backpressure prevented sending `>= 92%` of planned bytes.
    /// Neutral abort — NEVER treated as a wall hit and NEVER backs off `T_probe`.
    SendStarved,
    /// Insufficient load delta (e.g. legacy `v1` peer without `0x1D` pad) or ambiguous `η_marg`.
    Inconclusive,
    /// Confirmed finite capacity wall with zero video disruption.
    WallHit {
        confirmed_deliv_kbps: Option<u32>,
        cascade_step: u8,
    },
    /// Confirmed genuine capacity headroom (`η_marg >= 0.75`, flat queue, clean loss).
    Breakthrough {
        achieved_kbps: u32,
        cascade_step: u8,
        should_enter_startup: bool,
    },
}

/// Inputs supplied to [`MicroProbeController::maybe_start`] when cruising.
#[derive(Debug, Clone, Copy)]
pub struct ProbeStartContext {
    pub now: Instant,
    pub epoch: Instant,
    pub rtt: Duration,
    pub c_hat_kbps: u32,
    pub max_kbps: u32,
    pub send_kbps: u32,
    pub deliv_kbps: u32,
    pub loss_rate: f64,
    pub standing_queue_ms: f64,
    pub standing_queue_hold_ms: f64,
    pub is_static_idle: bool,
    pub peer_supports_probe_pad: bool,
}

/// Snapshot of telemetry counters exposed for tests and observability.
#[derive(Debug, Clone, Copy, Default)]
pub struct MicroProbeStats {
    pub stage: ProbeStage,
    pub probes_started: u64,
    pub breakthroughs: u64,
    pub wall_hits: u64,
    pub send_starved: u64,
    pub inconclusive: u64,
    pub probe_interval: Duration,
    pub last_loss_class: PathLossClass,
    pub last_eta_marg: f64,
}

/// Zero-allocation bounded Toe-Dip + Symmetric Drain micro-probe controller.
#[derive(Debug)]
pub struct MicroProbeController {
    stage: ProbeStage,
    next_probe_id: u16,
    probe_interval: Duration,
    next_probe_at: Option<Instant>,
    cascade_step: u8,
    probes_started: u64,
    breakthroughs: u64,
    wall_hits: u64,
    send_starved: u64,
    inconclusive: u64,
    last_loss_class: PathLossClass,
    last_eta_marg: f64,

    // Active cluster state (all stack scalars — zero heap allocations on hot path).
    active_probe_id: u16,
    base_c_hat_kbps: u32,
    base_send_kbps: u32,
    base_deliv_kbps: u32,
    base_loss_rate: f64,
    base_queue_ms: f64,
    epsilon: f64,
    probe_target_kbps: u32,
    impulse_dur: Duration,
    impulse_start_at: Instant,
    impulse_end_at: Instant,
    drain_end_at: Instant,
    observe_end_at: Instant,
    impulse_start_send_ts_us: u32,
    impulse_end_send_ts_us: u32,
    planned_total_bytes: u64,
    admitted_total_bytes: u64,
    admitted_pad_bytes: u64,
    admitted_pkts: u32,
    pad_interval: Duration,
    next_pad_at: Instant,
    hit_backpressure: bool,
    peer_supports_probe_pad: bool,
    max_kbps: u32,
    rtt: Duration,

    // Per-probe delivery & OWD observations (TWCC `probe_id` match + v2 cumulative fallback).
    twcc_matched_pkts: u32,
    twcc_bytes: u64,
    twcc_first_bytes: u64,
    twcc_first_send_us: Option<u32>,
    twcc_last_send_us: Option<u32>,
    twcc_first_recv_us: Option<u32>,
    twcc_last_recv_us: Option<u32>,
    twcc_first_owd_us: Option<i64>,
    twcc_last_owd_us: Option<i64>,
    v2_start_counters: Option<RtcFeedbackRxCountersV2>,
    v2_end_counters: Option<RtcFeedbackRxCountersV2>,
    saw_twcc_truncation: bool,
    saw_reverse_fb_loss: bool,
    peak_queue_ms: f64,
    peak_loss_rate: f64,
}

impl MicroProbeController {
    pub fn new(now: Instant) -> Self {
        Self {
            stage: ProbeStage::Idle,
            next_probe_id: 1,
            probe_interval: PROBE_INTERVAL_INITIAL,
            next_probe_at: Some(now + PROBE_INTERVAL_INITIAL),
            cascade_step: 0,
            probes_started: 0,
            breakthroughs: 0,
            wall_hits: 0,
            send_starved: 0,
            inconclusive: 0,
            last_loss_class: PathLossClass::Inconclusive,
            last_eta_marg: 0.0,
            active_probe_id: 0,
            base_c_hat_kbps: 0,
            base_send_kbps: 0,
            base_deliv_kbps: 0,
            base_loss_rate: 0.0,
            base_queue_ms: 0.0,
            epsilon: PROBE_INITIAL_EPSILON,
            probe_target_kbps: 0,
            impulse_dur: PROBE_MIN_DURATION,
            impulse_start_at: now,
            impulse_end_at: now,
            drain_end_at: now,
            observe_end_at: now,
            impulse_start_send_ts_us: 0,
            impulse_end_send_ts_us: 0,
            planned_total_bytes: 0,
            admitted_total_bytes: 0,
            admitted_pad_bytes: 0,
            admitted_pkts: 0,
            pad_interval: Duration::from_millis(1),
            next_pad_at: now,
            hit_backpressure: false,
            peer_supports_probe_pad: false,
            max_kbps: 50_000,
            rtt: Duration::from_millis(30),
            twcc_matched_pkts: 0,
            twcc_bytes: 0,
            twcc_first_bytes: 0,
            twcc_first_send_us: None,
            twcc_last_send_us: None,
            twcc_first_recv_us: None,
            twcc_last_recv_us: None,
            twcc_first_owd_us: None,
            twcc_last_owd_us: None,
            v2_start_counters: None,
            v2_end_counters: None,
            saw_twcc_truncation: false,
            saw_reverse_fb_loss: false,
            peak_queue_ms: 0.0,
            peak_loss_rate: 0.0,
        }
    }

    pub fn stage(&self) -> ProbeStage {
        self.stage
    }

    pub fn is_active(&self) -> bool {
        self.stage != ProbeStage::Idle
    }

    pub fn is_in_impulse(&self) -> bool {
        self.stage == ProbeStage::Impulse
    }

    pub fn active_probe_id(&self) -> u16 {
        if self.stage == ProbeStage::Impulse {
            self.active_probe_id
        } else {
            0
        }
    }

    pub fn observed_probe_id(&self) -> u16 {
        if self.stage != ProbeStage::Idle {
            self.active_probe_id
        } else {
            0
        }
    }

    pub fn probe_interval(&self) -> Duration {
        self.probe_interval
    }

    pub fn probes_started(&self) -> u64 {
        self.probes_started
    }

    pub fn last_loss_class(&self) -> PathLossClass {
        self.last_loss_class
    }

    pub fn last_eta_marg(&self) -> f64 {
        self.last_eta_marg
    }

    pub fn stats(&self) -> MicroProbeStats {
        MicroProbeStats {
            stage: self.stage,
            probes_started: self.probes_started,
            breakthroughs: self.breakthroughs,
            wall_hits: self.wall_hits,
            send_starved: self.send_starved,
            inconclusive: self.inconclusive,
            probe_interval: self.probe_interval,
            last_loss_class: self.last_loss_class,
            last_eta_marg: self.last_eta_marg,
        }
    }

    /// Resets probe cadence & aborts any active cluster on path roam or handover re-anchor (`E10`).
    pub fn reset_on_path_change(&mut self, now: Instant) {
        self.stage = ProbeStage::Idle;
        self.probe_interval = PROBE_INTERVAL_INITIAL;
        self.next_probe_at = Some(now + PROBE_INTERVAL_INITIAL);
        self.cascade_step = 0;
        self.active_probe_id = 0;
        self.last_loss_class = PathLossClass::Inconclusive;
        self.last_eta_marg = 0.0;
    }

    /// Schedules the initial post-congestion probe delay after entering `Cruise` from `Drain`
    /// without shortening an existing exponential backoff (`4s -> 8s -> 16s -> 32s`).
    pub fn schedule_after_drain(&mut self, now: Instant) {
        self.stage = ProbeStage::Idle;
        self.cascade_step = 0;
        let candidate = now + self.probe_interval;
        self.next_probe_at = Some(match self.next_probe_at {
            Some(prev) if prev > candidate => prev,
            _ => candidate,
        });
    }

    /// Aborts any active probe cluster neutrally on external congestion backoff or blackout.
    pub fn abort_on_congestion(&mut self, now: Instant) {
        if self.stage != ProbeStage::Idle {
            self.stage = ProbeStage::Idle;
            self.active_probe_id = 0;
        }
        self.cascade_step = 0;
        self.next_probe_at = Some(now + self.probe_interval);
    }

    /// Returns the wire pacing override (in kbps, BEFORE subtracting audio) while an `Impulse`
    /// (`(1 + ε) * C_hat`) or `DrainShadow` (`(1 - ε) * C_hat`) is active, or `None` when idle/observing.
    ///
    /// **CRITICAL**: This override applies ONLY to `FramePacer`, NEVER to `base_pacer_rate_bps()`
    /// fed into `DelayBoundedBbr`'s cooperative `rtc_cwnd_floor`.
    pub fn pacing_wire_override_kbps(&self) -> Option<u32> {
        match self.stage {
            ProbeStage::Impulse => Some(self.probe_target_kbps),
            ProbeStage::DrainShadow => {
                // Symmetric Drain Shadow `(1 - ε) * C_hat` clamped >= 0.72 * C_hat so active
                // 60fps video stays smooth while canceling the impulse's net queue integral.
                let drain_mult = (1.0 - self.epsilon).clamp(0.72, 0.90);
                let drain_kbps = ((f64::from(self.base_c_hat_kbps)) * drain_mult)
                    .round()
                    .clamp(800.0, f64::from(self.max_kbps)) as u32;
                Some(drain_kbps)
            }
            ProbeStage::Idle | ProbeStage::Observe => None,
        }
    }

    /// Advances stage timers (`Impulse -> DrainShadow -> Observe`). Returns `true` when the stage
    /// transitioned so the caller immediately re-syncs `FramePacer` rate.
    pub fn advance_clock(&mut self, now: Instant, epoch: Instant) -> bool {
        match self.stage {
            ProbeStage::Impulse if now >= self.impulse_end_at => {
                self.impulse_end_send_ts_us =
                    now.saturating_duration_since(epoch).as_micros() as u32;
                self.stage = ProbeStage::DrainShadow;
                true
            }
            ProbeStage::DrainShadow if now >= self.drain_end_at => {
                self.stage = ProbeStage::Observe;
                true
            }
            _ => false,
        }
    }

    /// Returns the next micro-probe pad or stage-transition wakeup deadline for `next_send_deadline()`.
    pub fn next_deadline(&self) -> Option<Instant> {
        match self.stage {
            ProbeStage::Impulse => {
                if self.peer_supports_probe_pad
                    && self.admitted_total_bytes < self.planned_total_bytes
                {
                    Some(self.next_pad_at.min(self.impulse_end_at))
                } else {
                    Some(self.impulse_end_at)
                }
            }
            ProbeStage::DrainShadow => Some(self.drain_end_at),
            ProbeStage::Idle | ProbeStage::Observe => None,
        }
    }

    /// Attempts to start a Toe-Dip or cascading micro-probe cluster while cruising cleanly.
    /// Returns `true` iff a new `Impulse` started.
    pub fn maybe_start(&mut self, ctx: ProbeStartContext) -> bool {
        if self.stage != ProbeStage::Idle {
            return false;
        }
        if ctx.c_hat_kbps == 0 || ctx.c_hat_kbps >= ctx.max_kbps.saturating_sub(200) {
            return false;
        }
        // Active-session gate: NEVER probe static/idle streams (`E03` / `E21c` safety).
        if ctx.is_static_idle || ctx.send_kbps < PROBE_MIN_ACTIVE_SEND_KBPS {
            self.cascade_step = 0;
            return false;
        }
        if ctx.standing_queue_ms >= ctx.standing_queue_hold_ms || ctx.loss_rate > 0.08 {
            self.cascade_step = 0;
            return false;
        }
        if self.next_probe_at.is_some_and(|t| ctx.now < t) {
            return false;
        }

        let rtt = ctx.rtt.max(Duration::from_millis(12));
        let (impulse_dur, probe_target_kbps, epsilon) = if self.cascade_step == 0 {
            // Bounded Toe-Dip: `ε_1 = 0.14`, `Δt_p = clamp(RTT, 24ms, 36ms)`, hard excess cap
            // `ΔB_excess = ε * C_hat * Δt_p <= 3.5 * MTU` (3,780 B < 4-pkt E20 bucket!).
            let dur = rtt.clamp(PROBE_MIN_DURATION, PROBE_MAX_DURATION);
            let max_excess_kbps =
                (PROBE_MAX_EXCESS_BYTES as f64 * 8.0) / (dur.as_secs_f64() * 1000.0);
            let desired_excess_kbps = f64::from(ctx.c_hat_kbps) * PROBE_INITIAL_EPSILON;
            let capped_excess_kbps = desired_excess_kbps.min(max_excess_kbps).max(250.0);
            let target = (f64::from(ctx.c_hat_kbps) + capped_excess_kbps)
                .round()
                .clamp(f64::from(ctx.c_hat_kbps) + 200.0, f64::from(ctx.max_kbps))
                as u32;
            let eff_eps = (f64::from(target.saturating_sub(ctx.c_hat_kbps))
                / f64::from(ctx.c_hat_kbps.max(1)))
            .clamp(0.05, PROBE_INITIAL_EPSILON);
            (dur, target, eff_eps)
        } else {
            // Cascading breakthrough (`1.28x -> 1.60x -> 2.00x`) every `1.5 * RTT`!
            let mult = PROBE_CASCADE_MULTS[usize::from(self.cascade_step - 1).min(2)];
            let dur = rtt.clamp(PROBE_MIN_DURATION, PROBE_MAX_DURATION);
            let target = ((f64::from(ctx.c_hat_kbps)) * mult)
                .round()
                .clamp(f64::from(ctx.c_hat_kbps) + 300.0, f64::from(ctx.max_kbps))
                as u32;
            let eff_eps = (f64::from(target.saturating_sub(ctx.c_hat_kbps))
                / f64::from(ctx.c_hat_kbps.max(1)))
            .clamp(0.14, 1.0);
            (dur, target, eff_eps)
        };

        if probe_target_kbps <= ctx.c_hat_kbps.saturating_add(150) {
            return false;
        }

        let probe_id = self.next_probe_id;
        self.next_probe_id = self.next_probe_id.wrapping_add(1).max(1);

        let planned_total_bytes = ((f64::from(probe_target_kbps) * 1000.0 / 8.0)
            * impulse_dur.as_secs_f64())
        .round() as u64;
        // Single-packet-quantum interval for `0x1D RtcProbePad` (zero burst credit accumulation).
        let pad_interval_secs =
            (PROBE_PAD_WIRE_BYTES as f64 * 8.0) / (f64::from(probe_target_kbps.max(800)) * 1000.0);
        let pad_interval = Duration::from_secs_f64(pad_interval_secs.clamp(0.00025, 0.015));

        self.stage = ProbeStage::Impulse;
        self.probes_started = self.probes_started.saturating_add(1);
        self.active_probe_id = probe_id;
        self.base_c_hat_kbps = ctx.c_hat_kbps;
        self.base_send_kbps = ctx.send_kbps;
        self.base_deliv_kbps = ctx.deliv_kbps;
        self.base_loss_rate = ctx.loss_rate;
        self.base_queue_ms = ctx.standing_queue_ms;
        self.epsilon = epsilon;
        self.probe_target_kbps = probe_target_kbps;
        self.impulse_dur = impulse_dur;
        self.impulse_start_at = ctx.now;
        self.impulse_end_at = ctx.now + impulse_dur;
        self.drain_end_at = self.impulse_end_at + impulse_dur;
        // Wait `~1.3 * RTT` (min 45ms) after impulse ends so probe packets and `0x18` feedback settle.
        let observe_wait = rtt
            .mul_f64(1.35)
            .clamp(Duration::from_millis(45), Duration::from_millis(400));
        self.observe_end_at = self.impulse_end_at + observe_wait;
        self.impulse_start_send_ts_us =
            ctx.now.saturating_duration_since(ctx.epoch).as_micros() as u32;
        self.impulse_end_send_ts_us = self
            .impulse_end_at
            .saturating_duration_since(ctx.epoch)
            .as_micros() as u32;
        self.planned_total_bytes = planned_total_bytes.max(PROBE_PAD_WIRE_BYTES as u64 * 4);
        self.admitted_total_bytes = 0;
        self.admitted_pad_bytes = 0;
        self.admitted_pkts = 0;
        self.pad_interval = pad_interval;
        self.next_pad_at = ctx.now + pad_interval / 2;
        self.hit_backpressure = false;
        self.peer_supports_probe_pad = ctx.peer_supports_probe_pad;
        self.max_kbps = ctx.max_kbps;
        self.rtt = rtt;

        self.twcc_matched_pkts = 0;
        self.twcc_bytes = 0;
        self.twcc_first_bytes = 0;
        self.twcc_first_send_us = None;
        self.twcc_last_send_us = None;
        self.twcc_first_recv_us = None;
        self.twcc_last_recv_us = None;
        self.twcc_first_owd_us = None;
        self.twcc_last_owd_us = None;
        self.v2_start_counters = None;
        self.v2_end_counters = None;
        self.saw_twcc_truncation = false;
        self.saw_reverse_fb_loss = false;
        self.peak_queue_ms = ctx.standing_queue_ms;
        self.peak_loss_rate = ctx.loss_rate;
        true
    }

    /// Returns `Some((probe_id, pad_len))` when a single-packet-quantum `0x1D RtcProbePad` should
    /// be staged now (never accumulates burst credit; video shards always take priority).
    pub fn poll_next_probe_pad(&mut self, now: Instant, epoch: Instant) -> Option<(u16, u16)> {
        if self.advance_clock(now, epoch) || self.stage != ProbeStage::Impulse {
            return None;
        }
        if !self.peer_supports_probe_pad || now < self.next_pad_at {
            return None;
        }
        if self.admitted_total_bytes >= self.planned_total_bytes {
            self.next_pad_at = self.impulse_end_at;
            return None;
        }
        let elapsed = now.saturating_duration_since(self.impulse_start_at);
        let expected_by_now = ((f64::from(self.probe_target_kbps) * 1000.0 / 8.0)
            * elapsed.as_secs_f64())
        .round() as u64;
        // Emit 1 pad only if cumulative admitted bytes lag behind the probe wire schedule.
        let trigger_bytes = self
            .admitted_total_bytes
            .saturating_add(PROBE_PAD_WIRE_BYTES as u64 / 2);
        if trigger_bytes <= expected_by_now {
            // Advance strictly from `now` (ZERO burst credit accumulation!).
            self.next_pad_at = now + self.pad_interval;
            let remaining = self
                .planned_total_bytes
                .saturating_sub(self.admitted_total_bytes) as usize;
            let wire_len = remaining.clamp(
                RtcProbePadDatagram::HEADER_LEN + 64,
                PROBE_PAD_WIRE_BYTES.min(RTC_MAX_DATAGRAM_BYTES),
            );
            let pad_len = (wire_len - RtcProbePadDatagram::HEADER_LEN) as u16;
            Some((self.active_probe_id, pad_len))
        } else {
            // Video shards already satisfied the wire schedule ahead of `now`; sleep precisely
            // until the schedule catches up (still zero burst credit accumulation).
            let deficit_bytes = trigger_bytes.saturating_sub(expected_by_now);
            let wait_secs =
                (deficit_bytes as f64) / (f64::from(self.probe_target_kbps.max(800)) * 125.0);
            self.next_pad_at = (now + Duration::from_secs_f64(wait_secs.clamp(0.0005, 0.015)))
                .min(self.impulse_end_at);
            None
        }
    }

    /// Records a QUIC-admitted datagram (`0x17` shard or `0x1D` pad) belonging to the active probe.
    pub fn on_datagram_admitted(&mut self, probe_id: u16, wire_len: usize, is_pad: bool) {
        if self.stage != ProbeStage::Idle && probe_id != 0 && probe_id == self.active_probe_id {
            self.admitted_total_bytes = self.admitted_total_bytes.saturating_add(wire_len as u64);
            if is_pad {
                self.admitted_pad_bytes = self.admitted_pad_bytes.saturating_add(wire_len as u64);
            }
            self.admitted_pkts = self.admitted_pkts.saturating_add(1);
        }
    }

    /// Records local QUIC send backpressure during an active impulse so `SendStarved` is never
    /// misclassified as a network `WallHit`.
    pub fn on_backpressure(&mut self) {
        if self.stage == ProbeStage::Impulse {
            self.hit_backpressure = true;
        }
    }

    /// Records one `probe_id`-matched TWCC arrival sample during `Impulse` / `DrainShadow` / `Observe`.
    pub fn observe_twcc_sample(
        &mut self,
        probe_id: u16,
        wire_len: u64,
        send_ts_us: u32,
        recv_ts_us: u32,
    ) {
        if self.stage == ProbeStage::Idle || probe_id == 0 || probe_id != self.active_probe_id {
            return;
        }
        let owd_us = wrapping_ts_diff_us(recv_ts_us, send_ts_us);
        if self.twcc_matched_pkts == 0 {
            self.twcc_first_bytes = wire_len;
            self.twcc_first_send_us = Some(send_ts_us);
            self.twcc_first_recv_us = Some(recv_ts_us);
            self.twcc_first_owd_us = Some(owd_us);
        } else {
            if self
                .twcc_first_send_us
                .is_some_and(|first| wrapping_ts_diff_us(send_ts_us, first) < 0)
            {
                self.twcc_first_send_us = Some(send_ts_us);
                self.twcc_first_bytes = wire_len;
                self.twcc_first_owd_us = Some(owd_us);
            }
            if self
                .twcc_first_recv_us
                .is_some_and(|first| wrapping_ts_diff_us(recv_ts_us, first) < 0)
            {
                self.twcc_first_recv_us = Some(recv_ts_us);
            }
        }
        if self
            .twcc_last_send_us
            .is_none_or(|last| wrapping_ts_diff_us(send_ts_us, last) >= 0)
        {
            self.twcc_last_send_us = Some(send_ts_us);
            self.twcc_last_owd_us = Some(owd_us);
        }
        if self
            .twcc_last_recv_us
            .is_none_or(|last| wrapping_ts_diff_us(recv_ts_us, last) >= 0)
        {
            self.twcc_last_recv_us = Some(recv_ts_us);
        }
        self.twcc_matched_pkts = self.twcc_matched_pkts.saturating_add(1);
        self.twcc_bytes = self.twcc_bytes.saturating_add(wire_len);
    }

    /// Processes a `0x18` feedback tick and resolves the active probe cluster once its observation
    /// window completes (or early-aborts on unambiguous hard congestion).
    #[allow(clippy::too_many_arguments)]
    pub fn on_feedback(
        &mut self,
        now: Instant,
        epoch: Instant,
        echo_send_ts_us: u32,
        standing_queue_ms: f64,
        standing_queue_hold_ms: f64,
        sample_loss: f64,
        live_deliv_kbps: Option<u32>,
        rx_counters_v2: Option<RtcFeedbackRxCountersV2>,
        twcc_truncated: bool,
        reverse_fb_lost: bool,
    ) -> Option<ProbeOutcome> {
        let _ = self.advance_clock(now, epoch);
        if self.stage == ProbeStage::Idle {
            return None;
        }
        self.peak_queue_ms = self.peak_queue_ms.max(standing_queue_ms);
        self.peak_loss_rate = self.peak_loss_rate.max(sample_loss);
        if twcc_truncated {
            self.saw_twcc_truncation = true;
        }
        if reverse_fb_lost {
            self.saw_reverse_fb_loss = true;
        }

        // Bracket v2 cumulative counters around the probe impulse's arrival window (for >15 Mbps
        // paths where 48-sample TWCC truncates or reverse feedback drops).
        if let Some(c) = rx_counters_v2 {
            let since_start = wrapping_ts_diff_us(echo_send_ts_us, self.impulse_start_send_ts_us);
            let since_end = wrapping_ts_diff_us(echo_send_ts_us, self.impulse_end_send_ts_us);
            if since_start <= 5_000 || (self.v2_start_counters.is_none() && since_end < 0) {
                self.v2_start_counters = Some(c);
            }
            if since_end >= 0 && self.v2_end_counters.is_none() {
                self.v2_end_counters = Some(c);
            }
        }

        // Wait until the impulse + observation window finish (or early-resolve once all probe
        // packets echoed after `impulse_end_at + rtt/2`).
        let all_probe_echoed = self.stage == ProbeStage::Observe
            && wrapping_ts_diff_us(echo_send_ts_us, self.impulse_end_send_ts_us) >= 0
            && self.twcc_matched_pkts >= self.admitted_pkts.saturating_sub(1)
            && self.admitted_pkts >= 6
            && now >= self.impulse_end_at + self.rtt / 2;
        if now < self.observe_end_at && !all_probe_echoed {
            return None;
        }

        let outcome = self.evaluate(now, standing_queue_hold_ms, live_deliv_kbps);
        self.stage = ProbeStage::Idle;
        self.active_probe_id = 0;
        Some(outcome)
    }

    fn evaluate(
        &mut self,
        now: Instant,
        standing_queue_hold_ms: f64,
        live_deliv_kbps: Option<u32>,
    ) -> ProbeOutcome {
        let min_admitted = ((self.planned_total_bytes as f64) * PROBE_SEND_STARVED_RATIO) as u64;
        // 1. SendStarved / legacy-v1 insufficient load gate (NEVER misclassified as WallHit!).
        if self.hit_backpressure
            || (self.peer_supports_probe_pad && self.admitted_total_bytes < min_admitted)
        {
            self.send_starved = self.send_starved.saturating_add(1);
            self.cascade_step = 0;
            self.last_loss_class = PathLossClass::Inconclusive;
            self.last_eta_marg = 0.0;
            // Neutral retry after current `probe_interval` (do NOT escalate backoff!).
            self.next_probe_at = Some(now + self.probe_interval);
            return ProbeOutcome::SendStarved;
        }
        if !self.peer_supports_probe_pad && self.admitted_total_bytes < min_admitted {
            self.inconclusive = self.inconclusive.saturating_add(1);
            self.cascade_step = 0;
            self.last_loss_class = PathLossClass::Inconclusive;
            self.last_eta_marg = 0.0;
            self.next_probe_at = Some(now + self.probe_interval);
            return ProbeOutcome::Inconclusive;
        }

        let impulse_secs = self.impulse_dur.as_secs_f64().max(0.010);
        let r_send_probe = (self.admitted_total_bytes as f64 * 8.0) / (impulse_secs * 1000.0);

        // 2. Measure true probe-window delivery rate & queue growth (exact untruncated TWCC
        //    `probe_id` match first — accurate even under heavy policer drops — falling back to
        //    v2 cumulative receiver-clock counters when 48-sample TWCC truncates or reverse
        //    feedback drops).
        let twcc_untruncated = !self.saw_twcc_truncation && !self.saw_reverse_fb_loss;

        let mut r_deliv_probe: Option<f64> = None;
        let mut delta_owd_ms = (self.peak_queue_ms - self.base_queue_ms).max(0.0);
        let mut probe_loss = (self.peak_loss_rate - self.base_loss_rate).max(0.0);

        if twcc_untruncated
            && self.twcc_matched_pkts >= 4
            && let (Some(r0), Some(r1), Some(s0), Some(s1)) = (
                self.twcc_first_recv_us,
                self.twcc_last_recv_us,
                self.twcc_first_send_us,
                self.twcc_last_send_us,
            )
        {
            let recv_span_us = wrapping_ts_diff_us(r1, r0);
            let send_span_us = wrapping_ts_diff_us(s1, s0);
            if recv_span_us >= 8_000 && send_span_us >= 8_000 {
                let rx_span_bytes = self.twcc_bytes.saturating_sub(self.twcc_first_bytes);
                let deliv = (rx_span_bytes as f64 * 8.0) / (recv_span_us as f64 / 1_000.0);
                if deliv.is_finite() && deliv > 0.0 {
                    r_deliv_probe = Some(deliv);
                }
                if let (Some(owd0), Some(owd1)) = (self.twcc_first_owd_us, self.twcc_last_owd_us) {
                    let owd_growth = ((owd1 - owd0) as f64 / 1000.0).max(0.0);
                    delta_owd_ms = delta_owd_ms.max(owd_growth);
                }
            }
            if self.admitted_pkts >= 6 {
                let pkt_loss = f64::from(self.admitted_pkts.saturating_sub(self.twcc_matched_pkts))
                    / f64::from(self.admitted_pkts);
                probe_loss = probe_loss.max((pkt_loss - self.base_loss_rate).max(0.0));
            }
        }

        if r_deliv_probe.is_none()
            && let (Some(c0), Some(c1)) = (self.v2_start_counters, self.v2_end_counters)
        {
            let d_bytes = u64::from(c1.rx_total_wire_bytes.wrapping_sub(c0.rx_total_wire_bytes));
            let d_us = u64::from(c1.rx_now_us.wrapping_sub(c0.rx_now_us));
            let d_rcvd = u64::from(c1.rx_settled_received.wrapping_sub(c0.rx_settled_received));
            let d_lost = u64::from(c1.rx_settled_lost.wrapping_sub(c0.rx_settled_lost));
            if d_us >= 15_000 && d_bytes > 0 {
                r_deliv_probe = Some((d_bytes as f64 * 8.0) / (d_us as f64 / 1_000.0));
            }
            let settled = d_rcvd.saturating_add(d_lost);
            if settled >= 8 {
                let iv_loss = d_lost as f64 / settled as f64;
                probe_loss = probe_loss.max((iv_loss - self.base_loss_rate).max(0.0));
            }
        }

        let Some(deliv_kbps) = r_deliv_probe.or_else(|| live_deliv_kbps.map(f64::from)) else {
            self.inconclusive = self.inconclusive.saturating_add(1);
            self.cascade_step = 0;
            self.last_loss_class = PathLossClass::Inconclusive;
            self.last_eta_marg = 0.0;
            self.next_probe_at = Some(now + self.probe_interval);
            return ProbeOutcome::Inconclusive;
        };

        // 3. Marginal delivery efficiency `η_marg = ΔR_deliv / ΔR_send` (both total load-response
        //    and marginal efficiency specifically ABOVE `C_hat * (1 - base_loss_rate)` so:
        //    - light scenes under a finite policer (`E21c`) get `η_above_c ≈ 0.0 -> PolicerWall`;
        //    - wireless loss paths (`p = 3..5%`) get `η_above_c ≈ 1 - p >= 0.75 -> WirelessLoss`).
        let q_thresh = (standing_queue_hold_ms * 0.60).clamp(5.0, 14.0);
        let delta_send_total = r_send_probe - f64::from(self.base_send_kbps);
        let delta_deliv_total = deliv_kbps - f64::from(self.base_deliv_kbps);
        let (class_total, eta_total) = classify_marginal_efficiency(
            delta_send_total,
            delta_deliv_total,
            delta_owd_ms,
            probe_loss,
            q_thresh,
        );

        let c_hat_expected_deliv =
            f64::from(self.base_c_hat_kbps) * (1.0 - self.base_loss_rate).clamp(0.5, 1.0);
        let delta_send_above_c = r_send_probe - f64::from(self.base_c_hat_kbps);
        let delta_deliv_above_c = deliv_kbps - c_hat_expected_deliv;
        let (class_above_c, eta_above_c) = classify_marginal_efficiency(
            delta_send_above_c,
            delta_deliv_above_c,
            delta_owd_ms,
            probe_loss,
            q_thresh,
        );

        let eff_eta = if delta_send_above_c >= 150.0 {
            eta_total.min(eta_above_c)
        } else {
            eta_total
        };
        self.last_eta_marg = eff_eta;

        let is_wall_hit = class_above_c == PathLossClass::PolicerWall
            || class_total == PathLossClass::PolicerWall
            || probe_loss > 0.025
            || delta_owd_ms >= q_thresh;
        let is_breakthrough = !is_wall_hit
            && class_above_c == PathLossClass::WirelessLoss
            && (class_total == PathLossClass::WirelessLoss || delta_send_total < 150.0);

        if is_wall_hit {
            let hit_step = self.cascade_step;
            self.wall_hits = self.wall_hits.saturating_add(1);
            self.last_loss_class = PathLossClass::PolicerWall;
            self.cascade_step = 0;
            self.probe_interval = self
                .probe_interval
                .saturating_mul(2)
                .min(PROBE_INTERVAL_MAX);
            self.next_probe_at = Some(now + self.probe_interval);
            let confirmed = (deliv_kbps.round() as u32).clamp(600, self.max_kbps);
            ProbeOutcome::WallHit {
                confirmed_deliv_kbps: Some(confirmed),
                cascade_step: hit_step,
            }
        } else if is_breakthrough {
            self.breakthroughs = self.breakthroughs.saturating_add(1);
            self.last_loss_class = if self.base_loss_rate > 0.005 {
                PathLossClass::WirelessLoss
            } else {
                PathLossClass::Inconclusive
            };
            self.probe_interval = PROBE_INTERVAL_INITIAL;
            let next_step = self.cascade_step.saturating_add(1);
            let achieved = (deliv_kbps.round() as u32)
                .min(self.probe_target_kbps)
                .clamp(self.base_c_hat_kbps, self.max_kbps);
            // Require at least 3 consecutive verified probe steps (`Toe-Dip -> 1.28x -> 1.60x`)
            // before clearing `ceiling_kbps` and re-entering unbounded `Startup`, so a single
            // 3,780 B Toe-Dip absorbed by a 64-pkt FIFO on a 25 Mbps link (`E05`) can never
            // falsely smash into `Startup`.
            let should_enter_startup = next_step >= 4 || (next_step >= 3 && achieved >= 25_000);
            if should_enter_startup {
                self.cascade_step = 0;
                self.next_probe_at = Some(now + PROBE_INTERVAL_INITIAL);
            } else {
                self.cascade_step = next_step;
                // Cascade `1.28x -> 1.60x -> 2.00x` every `1.5 * RTT`!
                let cascade_gap = self
                    .rtt
                    .mul_f64(1.5)
                    .clamp(Duration::from_millis(40), Duration::from_millis(250));
                self.next_probe_at = Some(now + cascade_gap);
            }
            ProbeOutcome::Breakthrough {
                achieved_kbps: achieved,
                cascade_step: next_step,
                should_enter_startup,
            }
        } else {
            self.inconclusive = self.inconclusive.saturating_add(1);
            self.last_loss_class = PathLossClass::Inconclusive;
            self.cascade_step = 0;
            self.next_probe_at = Some(now + self.probe_interval);
            ProbeOutcome::Inconclusive
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marginal_efficiency_separates_flat_queue_policer_from_wireless_loss_and_inconclusive() {
        // 1. Flat-queue shallow policer: +1200 kbps send yields only +100 kbps deliv (`eta = 0.08`).
        let (cls_wall, eta_wall) = classify_marginal_efficiency(1_200.0, 100.0, 1.5, 0.0, 8.0);
        assert_eq!(cls_wall, PathLossClass::PolicerWall);
        assert!(eta_wall < 0.40);

        // 2. Flat-queue 3% random/GE wireless loss: +2000 kbps send yields +1940 kbps deliv (`eta = 0.97`).
        let (cls_wl, eta_wl) = classify_marginal_efficiency(2_000.0, 1_940.0, 0.5, 0.005, 8.0);
        assert_eq!(cls_wl, PathLossClass::WirelessLoss);
        assert!(eta_wl >= 0.75);

        // 3. Insufficient load delta -> Inconclusive (never blindly cut).
        let (cls_inc, _) = classify_marginal_efficiency(80.0, 20.0, 0.0, 0.0, 8.0);
        assert_eq!(cls_inc, PathLossClass::Inconclusive);
    }

    #[test]
    fn toe_dip_enforces_3_5_mtu_excess_cap_and_symmetric_drain_shadow() {
        let t0 = Instant::now();
        let mut ctrl = MicroProbeController::new(t0);
        let t_probe = t0 + Duration::from_secs(5);
        let started = ctrl.maybe_start(ProbeStartContext {
            now: t_probe,
            epoch: t0,
            rtt: Duration::from_millis(32),
            c_hat_kbps: 10_500,
            max_kbps: 50_000,
            send_kbps: 9_600,
            deliv_kbps: 9_600,
            loss_rate: 0.0,
            standing_queue_ms: 1.0,
            standing_queue_hold_ms: 12.0,
            is_static_idle: false,
            peer_supports_probe_pad: true,
        });
        assert!(started);
        assert_eq!(ctrl.stage(), ProbeStage::Impulse);
        let probe_kbps = ctrl.pacing_wire_override_kbps().unwrap();
        let excess_bytes =
            ((f64::from(probe_kbps - 10_500) * 1000.0 / 8.0) * 0.032).round() as usize;
        assert!(
            excess_bytes <= PROBE_MAX_EXCESS_BYTES + 120,
            "Toe-Dip excess bytes ({excess_bytes}) must respect <= 3.5*MTU cap ({PROBE_MAX_EXCESS_BYTES})"
        );

        // Advance into Symmetric Drain Shadow immediately after impulse ends.
        assert!(ctrl.advance_clock(t_probe + Duration::from_millis(33), t0));
        assert_eq!(ctrl.stage(), ProbeStage::DrainShadow);
        let drain_kbps = ctrl.pacing_wire_override_kbps().unwrap();
        assert!(
            drain_kbps < 10_500,
            "Symmetric Drain Shadow must pace below C_hat, got {drain_kbps}"
        );
    }

    #[test]
    fn send_starved_aborts_neutrally_without_wall_hit_or_backoff_escalation() {
        let t0 = Instant::now();
        let mut ctrl = MicroProbeController::new(t0);
        let t_start = t0 + Duration::from_secs(5);
        assert!(ctrl.maybe_start(ProbeStartContext {
            now: t_start,
            epoch: t0,
            rtt: Duration::from_millis(30),
            c_hat_kbps: 8_000,
            max_kbps: 50_000,
            send_kbps: 7_400,
            deliv_kbps: 7_400,
            loss_rate: 0.0,
            standing_queue_ms: 1.0,
            standing_queue_hold_ms: 12.0,
            is_static_idle: false,
            peer_supports_probe_pad: true,
        }));
        let pid = ctrl.active_probe_id();
        // Only admit 50% of planned bytes and hit QUIC backpressure.
        ctrl.on_datagram_admitted(pid, 1_000, false);
        ctrl.on_backpressure();

        let outcome = ctrl.on_feedback(
            t_start + Duration::from_millis(120),
            t0,
            120_000,
            1.0,
            12.0,
            0.0,
            Some(7_400),
            None,
            false,
            false,
        );
        assert_eq!(outcome, Some(ProbeOutcome::SendStarved));
        assert_eq!(
            ctrl.probe_interval(),
            PROBE_INTERVAL_INITIAL,
            "SendStarved must NEVER escalate T_probe backoff"
        );
        assert_eq!(ctrl.stats().wall_hits, 0);
        assert_eq!(ctrl.stats().send_starved, 1);
    }

    #[test]
    fn static_idle_is_gated_off_and_v1_light_scene_resolves_inconclusive() {
        let t0 = Instant::now();
        let mut ctrl = MicroProbeController::new(t0);
        let t_start = t0 + Duration::from_secs(5);
        // Static idle (< 500 kbps) MUST NOT probe.
        assert!(!ctrl.maybe_start(ProbeStartContext {
            now: t_start,
            epoch: t0,
            rtt: Duration::from_millis(28),
            c_hat_kbps: 4_500,
            max_kbps: 50_000,
            send_kbps: 180,
            deliv_kbps: 180,
            loss_rate: 0.0,
            standing_queue_ms: 0.0,
            standing_queue_hold_ms: 12.0,
            is_static_idle: true,
            peer_supports_probe_pad: true,
        }));

        // Legacy v1 peer without 0x1D probe pad on a light 2.4 Mbps scene resolves Inconclusive.
        assert!(ctrl.maybe_start(ProbeStartContext {
            now: t_start,
            epoch: t0,
            rtt: Duration::from_millis(28),
            c_hat_kbps: 4_500,
            max_kbps: 50_000,
            send_kbps: 2_400,
            deliv_kbps: 2_400,
            loss_rate: 0.0,
            standing_queue_ms: 0.0,
            standing_queue_hold_ms: 12.0,
            is_static_idle: false,
            peer_supports_probe_pad: false,
        }));
        let pid = ctrl.active_probe_id();
        // Only video bytes (~8 KB < 92% of 18 KB planned) admitted, zero pads.
        for _ in 0..8 {
            ctrl.on_datagram_admitted(pid, 1_000, false);
        }
        let outcome = ctrl.on_feedback(
            t_start + Duration::from_millis(100),
            t0,
            100_000,
            0.0,
            12.0,
            0.0,
            Some(2_400),
            None,
            false,
            false,
        );
        assert_eq!(outcome, Some(ProbeOutcome::Inconclusive));
    }

    #[test]
    fn wall_hit_exponentially_backs_off_4s_to_32s_and_wireless_loss_breaks_through() {
        let t0 = Instant::now();
        let mut ctrl = MicroProbeController::new(t0);
        let mut now = t0 + Duration::from_secs(5);

        // 1. Light 2.4 Mbps scene under a 4.5 Mbps finite policer: probe sends ~5.13 Mbps but
        //    only 4.5 Mbps delivers -> `eta_above_c = 0.0 -> PolicerWall` and `T_probe` backs off
        //    4s -> 8s -> 16s -> 32s!
        for expected_iv in [8u64, 16, 32, 32] {
            assert!(ctrl.maybe_start(ProbeStartContext {
                now,
                epoch: t0,
                rtt: Duration::from_millis(28),
                c_hat_kbps: 4_500,
                max_kbps: 50_000,
                send_kbps: 2_400,
                deliv_kbps: 2_400,
                loss_rate: 0.0,
                standing_queue_ms: 0.0,
                standing_queue_hold_ms: 12.0,
                is_static_idle: false,
                peer_supports_probe_pad: true,
            }));
            let pid = ctrl.active_probe_id();
            for _ in 0..18 {
                ctrl.on_datagram_admitted(pid, 1_000, false);
            }
            let out = ctrl.on_feedback(
                now + Duration::from_millis(100),
                t0,
                (now + Duration::from_millis(100))
                    .saturating_duration_since(t0)
                    .as_micros() as u32,
                0.0,
                12.0,
                0.0,
                Some(4_500),
                None,
                false,
                false,
            );
            assert!(matches!(out, Some(ProbeOutcome::WallHit { .. })));
            assert_eq!(ctrl.last_loss_class(), PathLossClass::PolicerWall);
            assert_eq!(ctrl.probe_interval(), Duration::from_secs(expected_iv));
            now += Duration::from_secs(expected_iv + 1);
        }

        // 2. Handover / roam immediately resets T_probe back to 4s.
        ctrl.reset_on_path_change(now);
        assert_eq!(ctrl.probe_interval(), PROBE_INTERVAL_INITIAL);

        // 3. 5% wireless loss path with real headroom above C_hat=6000: probe sends 6840 and
        //    delivers 6840 * 0.95 = 6498 -> `eta_above_c = 0.95 >= 0.75 -> Breakthrough`!
        let t_wl = now + Duration::from_secs(5);
        assert!(ctrl.maybe_start(ProbeStartContext {
            now: t_wl,
            epoch: t0,
            rtt: Duration::from_millis(30),
            c_hat_kbps: 6_000,
            max_kbps: 50_000,
            send_kbps: 5_640,
            deliv_kbps: 5_358,
            loss_rate: 0.05,
            standing_queue_ms: 0.5,
            standing_queue_hold_ms: 12.0,
            is_static_idle: false,
            peer_supports_probe_pad: true,
        }));
        let pid = ctrl.active_probe_id();
        for _ in 0..26 {
            ctrl.on_datagram_admitted(pid, 1_000, false);
        }
        let out_wl = ctrl.on_feedback(
            t_wl + Duration::from_millis(100),
            t0,
            (t_wl + Duration::from_millis(100))
                .saturating_duration_since(t0)
                .as_micros() as u32,
            0.5,
            12.0,
            0.05,
            Some(6_498),
            None,
            false,
            false,
        );
        assert!(
            matches!(out_wl, Some(ProbeOutcome::Breakthrough { .. })),
            "5% wireless loss with headroom must resolve Breakthrough, got {out_wl:?}"
        );
        assert_eq!(ctrl.last_loss_class(), PathLossClass::WirelessLoss);
    }
}
