//! TWCC-lite Delay-Gradient Trendline + Minimal 3-State Physical Rate Controller (`gcc.rs`).
//!
//! Implements a decoupled 3-state BBR-Media congestion controller (`Startup` / `Cruise` / `Drain`):
//! - **TWCC delay-gradient estimator**: `5ms` send-time burst grouping, 20-point sliding OLS
//!   trendline, adaptive `gamma` (`[6.0, 60.0]`), sustained `>= 95ms` overuse gating, and cellular
//!   DRX single-group spike filtering.
//! - **`Startup`**: smooth exponential ramp capped by `1.5x` confirmed delivery until the first
//!   real saturated congestion event (queue growth or current-epoch policer loss; never wireless
//!   loss) anchors physical capacity `C_hat = R_deliv` and enters `Drain`.
//! - **`Drain`**: exits strictly on **measured queue clearance** (`standing_queue_ms < q_clear`),
//!   NOT a fixed `1.5 * RTT` timer (`E04` 512 KiB @ 3 Mbps = `1.398s` queue), while never ignoring
//!   live full-FIFO exit service rate `R_deliv` if the queue keeps growing (`E21f` Attack 3).
//! - **`Cruise`**: holds steady `B_wire = 0.94 * C_hat` (zero sawtooth, zero encoder jitter).
//!   Capacity probing and `η_marg` policer-vs-wireless classification live strictly in
//!   [`super::probe::MicroProbeController`].
//! - **Hard regimes**: `E08` blackout watchdog (`Δrx_pkts == 0` freezes `C_hat`), zero artificial
//!   historical floor (`E09`/`E16`), `E10` 500ms step-function handover re-anchor, and `E21e` WAN
//!   `>= 3s` steady 120fps gate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use vela_protocol::{TwccArrivalSample, VideoFeedbackDatagram};

use crate::abr::{
    ABR_DEFAULT_MAX_FPS, ABR_HARD_MAX_FPS, ABR_HARD_MAX_KBPS, ABR_MIN_FPS, ABR_MIN_KBPS, AbrAction,
};

/// Send-time grouping window (`5ms`) for inter-arrival delay variation calculation.
pub const GCC_GROUP_WINDOW_US: i64 = 5_000;
/// Sliding window length for Ordinary Least Squares trendline regression.
pub const GCC_TRENDLINE_WINDOW_SIZE: usize = 20;
/// EWMA smoothing factor for accumulated delay variation (`smoothed = 0.9 * prev + 0.1 * acc`).
pub const GCC_TRENDLINE_SMOOTHING: f64 = 0.9;
/// Scaling gain applied to `min(n, 20) * trendline_slope`.
pub const GCC_TRENDLINE_GAIN: f64 = 4.0;
/// Initial adaptive overuse threshold `gamma`.
pub const GCC_INITIAL_GAMMA: f64 = 12.5;
/// Lower clamp on adaptive threshold `gamma`.
pub const GCC_GAMMA_MIN: f64 = 6.0;
/// Upper clamp on adaptive threshold `gamma`.
pub const GCC_GAMMA_MAX: f64 = 60.0;
/// Adaptive threshold upward adaptation coefficient (`|trend| >= gamma`).
pub const GCC_K_UP: f64 = 0.0087;
/// Adaptive threshold downward adaptation coefficient (`|trend| < gamma`).
pub const GCC_K_DOWN: f64 = 0.039;
/// Minimum sustained overuse duration (`>= 90ms`) before declaring `BandwidthUsage::Overusing`.
pub const GCC_OVERUSE_TIME_THRESHOLD_MS: f64 = 95.0;
/// Outlier guard: ignore wrapped/out-of-order group delay variations exceeding `500ms`.
pub const GCC_MAX_ANOMALY_DELAY_VAR_MS: f64 = 500.0;
/// Severe congestion loss rate threshold (`8%`) that triggers loss-based backoff even on flat RTT.
pub const GCC_SEVERE_LOSS_THRESHOLD: f64 = 0.08;
/// Soft multiplicative backoff factor on sustained overuse or severe loss (`0.85x`).
pub const GCC_BACKOFF_FACTOR: f64 = 0.85;
/// Minimum cooldown between consecutive multiplicative backoff steps (`max(150ms, rtt)`).
pub const GCC_MIN_BACKOFF_COOLDOWN: Duration = Duration::from_millis(150);
/// Minimum interval between rate-increase steps (`max(200ms, rtt)`).
pub const GCC_MIN_RAMP_INTERVAL: Duration = Duration::from_millis(200);
/// WebRTC standard acknowledged-bitrate upper bound multiplier (`1.5x`).
pub const GCC_ACKED_BITRATE_UPPER_MULTIPLIER: f64 = 1.5;
/// WAN Startup acknowledged-bitrate upper bound multiplier (`1.50x`, WebRTC standard) so
/// clean 5G/WAN links ramp freely past 12 Mbps while causal post-cut loss + monotonic ProbeUp
/// lock constrained policers cleanly on first contact.
pub const GCC_WAN_STARTUP_ACKED_UPPER_MULTIPLIER: f64 = 1.50;

/// Sustained standing-queue RTT inflation (`>= 20ms` for `>= 100ms`) on LAN links triggering
/// backoff to drain deep-buffer queues where pure slope (`d(delay)/dt`) flattens at high queue.
pub const GCC_STANDING_QUEUE_BACKOFF_MS: f64 = 20.0;
/// Standing-queue RTT inflation ceiling (`>= 10ms`) on LAN links above which upward probing holds.
pub const GCC_STANDING_QUEUE_HOLD_MS: f64 = 10.0;
/// Sustained duration (`>= 100ms`) on LAN links before standing-queue inflation triggers backoff.
pub const GCC_STANDING_QUEUE_HOLD_DURATION: Duration = Duration::from_millis(100);
/// Relaxed WAN/cellular (`baseline_rtt_ms >= 15ms`) standing-queue backoff floor (`>= 45ms`,
/// scaling with `baseline * 0.75`) so routine high-speed rail / 5G radio jitter never triggers
/// zero-loss cliff drops while sustained deep-buffer bloat still drains cleanly.
pub const GCC_WAN_STANDING_QUEUE_BACKOFF_MS: f64 = 45.0;
/// Sustained WAN/cellular standing-queue duration (`>= 350ms`) required before backing off at 0% loss
/// unless positive OLS delay trendline slope (`trendline_slope > 0`) confirms active queue growth.
pub const GCC_WAN_STANDING_QUEUE_HOLD_DURATION: Duration = Duration::from_millis(350);
/// Clean anti-thrash dwell before promoting `30 -> 60fps` at `>= 3_000 kbps`.
pub const GCC_FPS_PROMOTE_DWELL: Duration = Duration::from_millis(1_500);
/// Brisk zero-loss anti-thrash dwell (`1.0s`, ~5 clean feedback cycles) when recovering `30 -> 60fps`
/// after a transient zero-loss RTT spike with no loss or wire bottleneck deficit.
pub const GCC_FPS_ZERO_LOSS_PROMOTE_DWELL: Duration = Duration::from_millis(1_000);
/// Longer anti-thrash dwell after a recent `60 -> 30fps` drop to prevent `30 <-> 60fps` oscillation.
pub const GCC_FPS_POST_DROP_DWELL: Duration = Duration::from_secs(4);

/// RTT jump ratio (`> 2.5x` baseline) that qualifies as a step-function path handover candidate.
pub const GCC_HANDOVER_RTT_RATIO: f64 = 2.5;
/// Minimum absolute RTT jump (`>= 80ms`) required for step-function path handover re-anchoring
/// so moderate cellular bufferbloat (`24ms -> 90ms`, `+66ms`) is not mistaken for a handover.
pub const GCC_HANDOVER_MIN_DELTA_MS: f64 = 80.0;
/// Maximum `|trendline_slope|` confirming a flat post-handover path (not an actively filling queue).
pub const GCC_HANDOVER_MAX_ABS_SLOPE: f64 = 0.05;
/// Stability dwell (`>= 500ms`) required to immediately re-anchor `baseline_rtt_ms` on handover.
pub const GCC_HANDOVER_STABLE_DWELL: Duration = Duration::from_millis(500);
/// Cellular DRX spike filter: single-group `recv_delta > 150ms && send_delta < 20ms`.
pub const GCC_DRX_SPIKE_RECV_DELTA_MS: f64 = 150.0;
pub const GCC_DRX_SPIKE_SEND_DELTA_MS: f64 = 20.0;

const MAX_OVERUSE_DELTA_MS: f64 = 60.0;
const MAX_THRESHOLD_UPDATE_DELTA_MS: f64 = 100.0;
const THRESHOLD_OUTLIER_MARGIN: f64 = 15.0;
const TREND_EPSILON: f64 = 1e-3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandwidthUsage {
    Normal,
    Overusing,
    Underusing,
}

/// Minimal 3-state physical rate-control phase (`Startup` / `Cruise` / `Drain`).
///
/// Capacity probing and `η_marg` load-response classification are cleanly decoupled into
/// [`super::probe::MicroProbeController`] (zero encoder bitrate cut during probing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BbrPhase {
    /// Discovering bottleneck capacity when no proven physical capacity `C_hat` exists.
    Startup,
    /// Steady-state cruising safely at `0.94 * C_hat` (`pacing_gain = 1.0`, zero sawtooth).
    Cruise,
    /// Post-congestion queue drain exiting strictly on measured queue clearance (`q < q_clear`).
    Drain,
}

/// Maximum duration (`1.8s`) a sudden `> 700ms` RTT stall in `Cruise` is treated as a transient
/// radio glitch (covering 1.5s cellular handover/paging spikes like `E01`), provided RTT stays
/// below [`GCC_CRUISE_RTT_COLLAPSE_MS`] (`1,250ms`). Sustaining `> 700ms` past `1.8s` OR
/// climbing past `1,250ms` with delivery collapse proves a real deep-buffer bottleneck collapse.
const GCC_CRUISE_RTT_GLITCH_MAX_DURATION: Duration = Duration::from_millis(1_800);
const GCC_CRUISE_RTT_COLLAPSE_MS: u64 = 1_250;
/// Safety ceiling (`4.0s`) on `Drain` duration (well above `E04`'s `1.398s` 512 KiB @ 3 Mbps
/// queue) so a permanent un-reanchored RTT jump can never trap the controller in `Drain` forever.
const GCC_MAX_DRAIN_SAFETY_DURATION: Duration = Duration::from_secs(4);
const GCC_WAN_HIGH_FPS_DWELL: Duration = Duration::from_secs(3);
const GCC_LAN_MAX_BASELINE_RTT_MS: f64 = 8.0;
const GCC_LAN_MAX_JITTER_MS: f64 = 3.0;
const GCC_LAN_MAX_CURRENT_RTT_MS: f64 = 12.0;
const GCC_WAN_HIGH_FPS_MIN_SEND_KBPS: u32 = 8_000;
const BBR_BTL_BW_WINDOW: Duration = Duration::from_secs(10);
const BBR_CRUISE_HEADROOM: f64 = 0.94;
const BBR_DRAIN_FACTOR: f64 = GCC_BACKOFF_FACTOR;

#[derive(Debug, Clone, Copy)]
struct PacketGroup {
    first_send_us: u32,
    last_send_us: u32,
    last_recv_us: u32,
}

#[inline]
fn wrapping_diff_us(later: u32, earlier: u32) -> i64 {
    i64::from(later.wrapping_sub(earlier) as i32)
}

/// Strictly tagged receiver delivery-rate observation fed from the truth sensor into GCC/BBR.
///
/// Replaces silent 45-second stale cache re-feeding:
/// - [`Self::MeasuredSaturated`]: live rate measured while actively loading the path (may both
///   raise and anchor/lower capacity estimates).
/// - [`Self::AppLimited`]: live rate measured while application/encoder-limited (may raise
///   capacity lower bound when exceeding current estimate, NEVER lowers capacity estimate or
///   triggers delivery-deficit cuts).
/// - [`Self::Stale`]: no fresh measurement in the active window (treated strictly as `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryRateSample {
    MeasuredSaturated(u32),
    AppLimited(u32),
    Stale,
}

impl DeliveryRateSample {
    #[inline]
    pub fn raw_kbps(self) -> Option<u32> {
        match self {
            Self::MeasuredSaturated(k) | Self::AppLimited(k) if k > 0 => Some(k),
            _ => None,
        }
    }
}

pub struct GccController {
    min_kbps: u32,
    max_kbps: u32,
    max_fps: u8,
    current_kbps: u32,
    current_fps: u8,
    usage: BandwidthUsage,
    // Packet burst group tracker (`5ms` send-time groups)
    prev_group: Option<PacketGroup>,
    current_group: Option<PacketGroup>,
    // Trendline delay-gradient state
    accumulated_delay_ms: f64,
    smoothed_delay_ms: f64,
    elapsed_ms: f64,
    num_of_deltas: usize,
    delay_hist: VecDeque<(f64, f64)>,
    trendline_slope: f64,
    modified_trend: f64,
    prev_trend: f64,
    threshold_gamma: f64,
    overuse_time_ms: f64,
    overuse_counter: u32,
    consecutive_drx_spikes: u32,
    // Standing-queue min-RTT baseline (20s sliding window + 500ms step-function handover re-anchor)
    rtt_window: VecDeque<(Instant, f64)>,
    baseline_rtt_ms: f64,
    prev_rtt_ms: Option<f64>,
    rtt_jitter_ewma_ms: f64,
    standing_queue_since: Option<Instant>,
    last_standing_queue_ms: f64,
    last_standing_queue_hold_ms: f64,
    handover_candidate_since: Option<Instant>,
    handover_min_rtt_ms: f64,
    handover_max_rtt_ms: f64,
    handover_reanchored: bool,
    // Minimal 3-state physical rate controller (`Startup` / `Cruise` / `Drain`)
    phase: BbrPhase,
    in_startup: bool,
    observed_loss_rate: f64,
    last_acked_receive_kbps: Option<u32>,
    btl_bw_window: VecDeque<(Instant, u32)>,
    /// Physical bottleneck capacity estimate `C_hat` anchored by real saturated congestion or
    /// confirmed micro-probe breakthroughs.
    ceiling_kbps: Option<u32>,
    drain_entered_at: Option<Instant>,
    drain_min_until: Option<Instant>,
    pacing_gain: f64,
    last_backoff_at: Option<Instant>,
    last_real_congestion_backoff_at: Option<Instant>,
    last_increase_at: Option<Instant>,
    last_acked_anchor_cut_at: Option<Instant>,
    severe_loss_since: Option<Instant>,
    mild_deficit_ticks: u8,
    was_app_limited: bool,
    pacer_queue_delay_ms: u32,
    burst_mean_len: f64,
    /// Tracks how long `rtt > 700ms` has persisted so transient `< 1.8s` radio stalls in `Cruise`
    /// don't corrupt `C_hat`, while real deep-buffer collapses anchor immediately.
    high_rtt_glitch_since: Option<Instant>,
    high_fps_eligible_since: Option<Instant>,
}

impl GccController {
    pub fn new(initial_kbps: u32, max_kbps: u32, max_fps: u8) -> Self {
        let clamped_max_kbps = max_kbps.clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS);
        let clamped_max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        let clamped_init = initial_kbps.clamp(ABR_MIN_KBPS, clamped_max_kbps);
        Self {
            min_kbps: ABR_MIN_KBPS,
            max_kbps: clamped_max_kbps,
            max_fps: clamped_max_fps,
            current_kbps: clamped_init,
            current_fps: clamped_max_fps.min(ABR_DEFAULT_MAX_FPS),
            usage: BandwidthUsage::Normal,
            prev_group: None,
            current_group: None,
            accumulated_delay_ms: 0.0,
            smoothed_delay_ms: 0.0,
            elapsed_ms: 0.0,
            num_of_deltas: 0,
            delay_hist: VecDeque::with_capacity(GCC_TRENDLINE_WINDOW_SIZE),
            trendline_slope: 0.0,
            modified_trend: 0.0,
            prev_trend: 0.0,
            threshold_gamma: GCC_INITIAL_GAMMA,
            overuse_time_ms: 0.0,
            overuse_counter: 0,
            consecutive_drx_spikes: 0,
            rtt_window: VecDeque::with_capacity(128),
            baseline_rtt_ms: 0.0,
            prev_rtt_ms: None,
            rtt_jitter_ewma_ms: 0.0,
            standing_queue_since: None,
            last_standing_queue_ms: 0.0,
            last_standing_queue_hold_ms: GCC_STANDING_QUEUE_HOLD_MS,
            handover_candidate_since: None,
            handover_min_rtt_ms: 0.0,
            handover_max_rtt_ms: 0.0,
            handover_reanchored: false,
            phase: BbrPhase::Startup,
            in_startup: true,
            observed_loss_rate: 0.0,
            last_acked_receive_kbps: None,
            btl_bw_window: VecDeque::with_capacity(128),
            ceiling_kbps: None,
            drain_entered_at: None,
            drain_min_until: None,
            pacing_gain: 1.00,
            last_backoff_at: None,
            last_real_congestion_backoff_at: None,
            last_increase_at: None,
            last_acked_anchor_cut_at: None,
            severe_loss_since: None,
            mild_deficit_ticks: 0,
            was_app_limited: false,
            pacer_queue_delay_ms: 0,
            burst_mean_len: 1.0,
            high_rtt_glitch_since: None,
            high_fps_eligible_since: None,
        }
    }

    pub fn phase(&self) -> BbrPhase {
        self.phase
    }

    pub fn proven_ceiling_kbps(&self) -> Option<u32> {
        self.ceiling_kbps
    }

    pub fn last_backoff_at(&self) -> Option<Instant> {
        self.last_backoff_at
    }

    pub fn pacing_gain(&self) -> f64 {
        self.pacing_gain
    }

    pub fn standing_queue_ms(&self) -> f64 {
        self.last_standing_queue_ms
    }

    pub fn standing_queue_hold_ms(&self) -> f64 {
        self.last_standing_queue_hold_ms
    }

    pub fn is_app_limited(&self) -> bool {
        self.was_app_limited
    }

    /// Consumes and returns `true` when a 500ms step-function path handover (`E10`) re-anchored
    /// `baseline_rtt_ms`, signaling [`super::probe::MicroProbeController`] to reset `T_probe`.
    pub fn take_handover_reanchored(&mut self) -> bool {
        std::mem::take(&mut self.handover_reanchored)
    }

    /// Updates live pacer queued wire delay so active bursts draining through `FramePacer`
    /// (`pacer_queue_delay_ms > 0`) are never misclassified as `app_limited`.
    pub fn set_pacer_queue_delay_ms(&mut self, delay_ms: u32) {
        self.pacer_queue_delay_ms = delay_ms;
    }

    pub fn pacer_queue_delay_ms(&self) -> u32 {
        self.pacer_queue_delay_ms
    }

    /// Updates the sender-estimated Gilbert-Elliott mean burst length so flat-queue, zero-deficit
    /// correlated wireless burst variance (`8%..15%` over short windows on `B = 5` paths like `E07`)
    /// is never mistaken for a policer collapse that ratchets `C_hat` downward.
    pub fn set_burst_mean_len(&mut self, mean_burst_len: f64) {
        if mean_burst_len.is_finite() {
            self.burst_mean_len = mean_burst_len.max(1.0);
        }
    }

    pub fn had_recent_real_congestion(&self, now: Instant) -> bool {
        self.last_real_congestion_backoff_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(10))
    }

    /// Applies a confirmed [`super::probe::ProbeOutcome::Breakthrough`] cleanly onto `C_hat`:
    /// either lifts `ceiling_kbps` monotonically while remaining in smooth `Cruise`, or returns to
    /// `Startup` once capacity climbs past `25 Mbps` or completes the cascade (`1.28 -> 1.60 -> 2.00x`).
    pub fn apply_probe_breakthrough(
        &mut self,
        achieved_kbps: u32,
        should_enter_startup: bool,
        now: Instant,
    ) -> AbrAction {
        let clamped = achieved_kbps.clamp(self.min_kbps, self.max_kbps);
        if should_enter_startup {
            self.ceiling_kbps = None;
            self.phase = BbrPhase::Startup;
            self.in_startup = true;
            self.pacing_gain = 1.00;
            self.drain_entered_at = None;
            self.drain_min_until = None;
            self.current_kbps = self
                .current_kbps
                .max(clamped)
                .clamp(self.min_kbps, self.max_kbps);
        } else {
            let lifted = self
                .ceiling_kbps
                .map_or(clamped, |old| old.max(clamped))
                .clamp(self.min_kbps, self.max_kbps);
            self.ceiling_kbps = Some(lifted);
            if self.phase == BbrPhase::Cruise {
                let cruise = ((f64::from(lifted)) * BBR_CRUISE_HEADROOM)
                    .round()
                    .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                    as u32;
                self.current_kbps = cruise;
            }
        }
        self.last_increase_at = Some(now);
        self.current_action()
    }

    /// Applies a confirmed [`super::probe::ProbeOutcome::WallHit`] with ZERO video disruption:
    /// stays in `Cruise` (no Drain crash) and NEVER lowers `C_hat` from a `24–36ms` micro-probe
    /// (preventing a random Gilbert-Elliott wireless burst colliding with a short impulse from
    /// ratcheting `C_hat` downward on `E07`; genuine sustained drops are anchored by GCC's full
    /// feedback loop). If a mid-cascade probe (`cascade_step > 0`) discovered a higher wall above
    /// `1.05 * old_ceil`, lifts `C_hat` cleanly to lock the discovered capacity.
    pub fn apply_probe_wall_hit(
        &mut self,
        confirmed_deliv_kbps: Option<u32>,
        cascade_step: u8,
        _now: Instant,
    ) -> AbrAction {
        if cascade_step > 0
            && let (Some(old_ceil), Some(confirmed)) = (
                self.ceiling_kbps,
                confirmed_deliv_kbps.filter(|&k| k >= 600),
            )
        {
            let confirmed_clamped = confirmed.clamp(self.min_kbps, self.max_kbps);
            if u64::from(confirmed_clamped) * 100 > u64::from(old_ceil) * 105 {
                let discovered = ((f64::from(confirmed_clamped)) * 0.97)
                    .round()
                    .clamp(f64::from(old_ceil), f64::from(self.max_kbps))
                    as u32;
                self.ceiling_kbps = Some(discovered);
                if self.phase == BbrPhase::Cruise {
                    self.current_kbps = ((f64::from(discovered)) * BBR_CRUISE_HEADROOM)
                        .round()
                        .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                        as u32;
                }
            }
        }
        self.current_action()
    }

    pub fn set_caps(&mut self, max_kbps: u32, max_fps: u8) {
        self.max_kbps = max_kbps.clamp(self.min_kbps, ABR_HARD_MAX_KBPS);
        self.max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        self.current_kbps = self.current_kbps.min(self.max_kbps);
        self.current_fps = self.current_fps.min(self.max_fps);
        if self.usage == BandwidthUsage::Normal
            && self.observed_loss_rate <= 0.005
            && self.current_kbps >= 12_000
        {
            self.current_fps = self.max_fps;
        }
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn max_fps(&self) -> u8 {
        self.max_fps
    }

    /// Seeds the controller's active bitrate and FPS when transitioning from another transport
    /// mode (e.g. `StreamPerFrame -> VelaRtc`) so handoffs inherit the converged rate smoothly
    /// instead of snapping to an uncalibrated initial rate or 120fps ceiling on a constrained link.
    pub fn seed_rate(&mut self, kbps: u32, fps: u8, now: Instant) {
        self.current_kbps = kbps.clamp(self.min_kbps, self.max_kbps);
        self.current_fps = fps.clamp(ABR_MIN_FPS, self.max_fps);
        self.phase = BbrPhase::Startup;
        self.in_startup = false;
        self.pacing_gain = 1.00;
        self.usage = BandwidthUsage::Normal;
        self.prev_group = None;
        self.current_group = None;
        self.accumulated_delay_ms = 0.0;
        self.smoothed_delay_ms = 0.0;
        self.elapsed_ms = 0.0;
        self.num_of_deltas = 0;
        self.delay_hist.clear();
        self.trendline_slope = 0.0;
        self.modified_trend = 0.0;
        self.prev_trend = 0.0;
        self.threshold_gamma = GCC_INITIAL_GAMMA;
        self.overuse_time_ms = 0.0;
        self.overuse_counter = 0;
        self.consecutive_drx_spikes = 0;
        self.rtt_window.clear();
        self.baseline_rtt_ms = 0.0;
        self.prev_rtt_ms = None;
        self.rtt_jitter_ewma_ms = 0.0;
        self.standing_queue_since = None;
        self.last_standing_queue_ms = 0.0;
        self.last_standing_queue_hold_ms = GCC_STANDING_QUEUE_HOLD_MS;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.handover_reanchored = false;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.drain_entered_at = None;
        self.drain_min_until = None;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.mild_deficit_ticks = 0;
        self.was_app_limited = false;
        self.pacer_queue_delay_ms = 0;
        self.burst_mean_len = 1.0;
        self.high_rtt_glitch_since = None;
        self.high_fps_eligible_since = None;
    }

    /// Clears trendline, RTT, and queue history on `VelaRtc -> StreamPerFrame` exit
    /// without altering the target bitrate envelope.
    pub fn clear_history_on_exit(&mut self, now: Instant) {
        self.usage = BandwidthUsage::Normal;
        self.prev_group = None;
        self.current_group = None;
        self.accumulated_delay_ms = 0.0;
        self.smoothed_delay_ms = 0.0;
        self.elapsed_ms = 0.0;
        self.num_of_deltas = 0;
        self.delay_hist.clear();
        self.trendline_slope = 0.0;
        self.modified_trend = 0.0;
        self.prev_trend = 0.0;
        self.threshold_gamma = GCC_INITIAL_GAMMA;
        self.overuse_time_ms = 0.0;
        self.overuse_counter = 0;
        self.consecutive_drx_spikes = 0;
        self.rtt_window.clear();
        self.baseline_rtt_ms = 0.0;
        self.prev_rtt_ms = None;
        self.rtt_jitter_ewma_ms = 0.0;
        self.standing_queue_since = None;
        self.last_standing_queue_ms = 0.0;
        self.last_standing_queue_hold_ms = GCC_STANDING_QUEUE_HOLD_MS;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.handover_reanchored = false;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.phase = BbrPhase::Startup;
        self.drain_entered_at = None;
        self.drain_min_until = None;
        self.pacing_gain = 1.00;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.mild_deficit_ticks = 0;
        self.was_app_limited = false;
        self.pacer_queue_delay_ms = 0;
        self.burst_mean_len = 1.0;
        self.high_rtt_glitch_since = None;
        self.high_fps_eligible_since = None;
    }

    pub fn on_feedback(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> AbrAction {
        self.on_feedback_with_rates(feedback, now, rtt, None, None)
    }

    pub fn on_feedback_with_send_rate(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
    ) -> AbrAction {
        self.on_feedback_with_rates(feedback, now, rtt, actual_send_kbps, None)
    }

    /// Processes a receiver `0x18` feedback datagram with both sender-side actual send rate and
    /// WebRTC-standard acknowledged receive rate (`acked_receive_kbps`).
    ///
    /// When `acked_receive_kbps` is reported and active (`> 0`), enforces the WebRTC upper bound
    /// `target_bitrate_kbps <= max(ABR_MIN_KBPS, 1.5 * acked_receive_kbps)` on active / congested
    /// streams so `VelaRtc` can never blindly overshoot a finite-bandwidth 5G/TUN bottleneck.
    pub fn on_feedback_with_rates(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
        acked_receive_kbps: Option<u32>,
    ) -> AbrAction {
        self.on_feedback_with_rates_and_send_epoch(
            feedback,
            now,
            rtt,
            actual_send_kbps,
            acked_receive_kbps,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_feedback_with_rates_and_send_epoch(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
        acked_receive_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
    ) -> AbrAction {
        self.on_feedback_with_causal_loss(
            feedback,
            now,
            rtt,
            actual_send_kbps,
            acked_receive_kbps,
            last_acked_packet_sent_at,
            None,
        )
    }

    /// Feedback entrypoint supporting causal sender-side post-cut interval loss (`causal_loss_override`),
    /// decoupling congestion-control decisions from receiver `LossTracker`'s 1.0s/512-packet FEC window.
    #[allow(clippy::too_many_arguments)]
    pub fn on_feedback_with_causal_loss(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
        acked_receive_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
    ) -> AbrAction {
        let sample = match acked_receive_kbps.filter(|&k| k > 0) {
            Some(k) => DeliveryRateSample::MeasuredSaturated(k),
            None => DeliveryRateSample::Stale,
        };
        self.on_feedback_with_delivery_sample(
            feedback,
            now,
            rtt,
            actual_send_kbps,
            sample,
            last_acked_packet_sent_at,
            causal_loss_override,
        )
    }

    /// Feedback entrypoint accepting a strictly tagged [`DeliveryRateSample`] (`MeasuredSaturated`
    /// vs `AppLimited` vs `Stale`) so app-limited observations can raise the capacity lower bound
    /// without ever lowering capacity estimates or triggering false delivery-deficit cuts.
    #[allow(clippy::too_many_arguments)]
    pub fn on_feedback_with_delivery_sample(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
        delivery_sample: DeliveryRateSample,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
    ) -> AbrAction {
        self.on_feedback_with_delivery_sample_and_blackout(
            feedback,
            now,
            rtt,
            actual_send_kbps,
            delivery_sample,
            last_acked_packet_sent_at,
            causal_loss_override,
            false,
        )
    }

    /// Full feedback entrypoint with explicit `blackout_watchdog_active` signal (`E08`:
    /// `Δrx_pkts == 0` for `>= max(3 * RTT, 250ms)` freezes `C_hat` and rejects stale flight).
    #[allow(clippy::too_many_arguments)]
    pub fn on_feedback_with_delivery_sample_and_blackout(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        actual_send_kbps: Option<u32>,
        delivery_sample: DeliveryRateSample,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
        blackout_watchdog_active: bool,
    ) -> AbrAction {
        let loss_rate = causal_loss_override
            .unwrap_or_else(|| feedback.loss_rate())
            .clamp(0.0, 1.0);
        self.observed_loss_rate = loss_rate;
        let (active_acked_kbps, sample_is_app_limited) = match delivery_sample {
            DeliveryRateSample::MeasuredSaturated(k) if k > 0 => (Some(k), false),
            DeliveryRateSample::AppLimited(k) if k > 0 => (Some(k), true),
            _ => (None, false),
        };
        self.last_acked_receive_kbps = active_acked_kbps;

        for sample in &feedback.twcc_samples {
            self.ingest_twcc_sample(*sample);
        }

        let standing_queue_ms = self.update_standing_queue_ms(now, rtt, loss_rate);
        let is_wan_path = self.baseline_rtt_ms >= crate::abr::ABR_APP_LIMITED_MIN_RTT_MS;
        // Tolerance `0.0055` absorbs u16 quantization of `0.5%` loss (`328 / 65535 = 0.005005`).
        let zero_loss_wan = is_wan_path && loss_rate <= 0.0055;
        let standing_queue_backoff_ms = if zero_loss_wan {
            (self.baseline_rtt_ms * 0.75).max(GCC_WAN_STANDING_QUEUE_BACKOFF_MS)
        } else if is_wan_path {
            // Under active packet loss (> 0.5%), elevated standing queue is a real overflowing
            // shallow policer rather than zero-loss cellular radio jitter.
            (self.baseline_rtt_ms * 0.55).max(25.0)
        } else {
            GCC_STANDING_QUEUE_BACKOFF_MS
        };
        let base_hold_ms = if self.baseline_rtt_ms <= 45.0 {
            GCC_STANDING_QUEUE_HOLD_MS
        } else {
            (self.baseline_rtt_ms * 0.35).max(GCC_STANDING_QUEUE_HOLD_MS)
        };
        // Account for natural wireless/5G RTT jitter (`min_rtt` tracks the bottom jitter tail,
        // so peak-to-min spans ~2.8x EWMA jitter) so 0-queue 5G jitter never freezes Startup
        // while 0-jitter DERP (`rtt_jitter_ewma_ms ~ 0`) stays tight at `base_hold_ms`!
        let standing_queue_hold_ms = base_hold_ms.max(self.rtt_jitter_ewma_ms * 2.8);
        self.last_standing_queue_ms = standing_queue_ms;
        self.last_standing_queue_hold_ms = standing_queue_hold_ms;
        let standing_queue_hold_dur = if zero_loss_wan {
            Duration::from_millis(
                ((self.baseline_rtt_ms - 50.0).max(0.0) * 6.0
                    + GCC_WAN_STANDING_QUEUE_HOLD_DURATION.as_millis() as f64)
                    .clamp(
                        GCC_WAN_STANDING_QUEUE_HOLD_DURATION.as_millis() as f64,
                        500.0,
                    ) as u64,
            )
        } else if is_wan_path {
            Duration::from_millis(
                ((self.baseline_rtt_ms - 50.0).max(0.0) * 6.0 + 180.0).clamp(180.0, 400.0) as u64,
            )
        } else {
            GCC_STANDING_QUEUE_HOLD_DURATION
        };
        let actively_growing_queue = self.trendline_slope > 0.0 && self.modified_trend > 4.0;
        let wan_growing_backoff_ms = (self.baseline_rtt_ms * 0.55).max(25.0);
        let sustained_standing_queue = if standing_queue_ms >= standing_queue_backoff_ms {
            let since = *self.standing_queue_since.get_or_insert(now);
            let held_long_enough = now.saturating_duration_since(since) >= standing_queue_hold_dur;
            if zero_loss_wan {
                held_long_enough
                    || (actively_growing_queue
                        && now.saturating_duration_since(since) >= Duration::from_millis(180))
            } else {
                held_long_enough
            }
        } else if zero_loss_wan
            && actively_growing_queue
            && standing_queue_ms >= wan_growing_backoff_ms
        {
            let since = *self.standing_queue_since.get_or_insert(now);
            now.saturating_duration_since(since) >= Duration::from_millis(180)
        } else {
            self.standing_queue_since = None;
            false
        };

        self.update_3state(
            now,
            rtt,
            loss_rate,
            actual_send_kbps,
            active_acked_kbps,
            sample_is_app_limited,
            last_acked_packet_sent_at,
            standing_queue_ms,
            standing_queue_hold_ms,
            standing_queue_backoff_ms,
            sustained_standing_queue,
            blackout_watchdog_active,
        );
        self.current_action()
    }

    fn update_standing_queue_ms(&mut self, now: Instant, rtt: Duration, loss_rate: f64) -> f64 {
        let rtt_ms = (rtt.as_secs_f64() * 1000.0).max(0.5);
        if let Some(prev) = self.prev_rtt_ms {
            let delta = (rtt_ms - prev).abs().min(80.0);
            self.rtt_jitter_ewma_ms += (delta - self.rtt_jitter_ewma_ms) / 16.0;
        }
        self.prev_rtt_ms = Some(rtt_ms);
        // 200ms-bucketed monotonic min-deque over `BASELINE_RTT_WINDOW` (20s):
        // guarantees `len <= 102 < 128` (zero heap reallocations in steady state) and O(1) min lookup.
        const RTT_BUCKET_INTERVAL: Duration = Duration::from_millis(200);
        while let Some(&(ts, _)) = self.rtt_window.front() {
            if now.saturating_duration_since(ts) > crate::abr::BASELINE_RTT_WINDOW
                && self.rtt_window.len() > 1
            {
                self.rtt_window.pop_front();
            } else {
                break;
            }
        }
        let (bucket_ts, bucket_val) = if let Some(&(back_ts, back_val)) = self.rtt_window.back()
            && now.saturating_duration_since(back_ts) < RTT_BUCKET_INTERVAL
        {
            self.rtt_window.pop_back();
            (back_ts, back_val.min(rtt_ms))
        } else {
            (now, rtt_ms)
        };
        while let Some(&(_, back_val)) = self.rtt_window.back() {
            if back_val >= bucket_val {
                self.rtt_window.pop_back();
            } else {
                break;
            }
        }
        if self.rtt_window.len() < self.rtt_window.capacity() {
            self.rtt_window.push_back((bucket_ts, bucket_val));
        }
        let window_min = self
            .rtt_window
            .front()
            .map(|&(_, v)| v)
            .unwrap_or(bucket_val);
        self.baseline_rtt_ms = window_min.max(0.5);

        // Step-function handover re-anchor: if RTT jumps > 2.5x baseline (+>= 80ms) and stays
        // stable with flat delay-gradient slope (|trendline_slope| < 0.05) and low loss (<= 3%)
        // for >= 500ms, re-anchor `baseline_rtt_ms` immediately instead of starving for 20 seconds.
        // Never mistake a just-built standing queue during Drain / right after congestion backoff
        // for a step-function path handover!
        let recently_congested = self.phase == BbrPhase::Drain
            || self
                .last_real_congestion_backoff_at
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(3));
        if !recently_congested
            && self.baseline_rtt_ms > 0.0
            && rtt_ms > self.baseline_rtt_ms * GCC_HANDOVER_RTT_RATIO
            && (rtt_ms - self.baseline_rtt_ms) >= GCC_HANDOVER_MIN_DELTA_MS
            && self.trendline_slope.abs() < GCC_HANDOVER_MAX_ABS_SLOPE
            && loss_rate <= 0.03
        {
            match self.handover_candidate_since {
                None => {
                    self.handover_candidate_since = Some(now);
                    self.handover_min_rtt_ms = rtt_ms;
                    self.handover_max_rtt_ms = rtt_ms;
                }
                Some(since) => {
                    self.handover_min_rtt_ms = self.handover_min_rtt_ms.min(rtt_ms);
                    self.handover_max_rtt_ms = self.handover_max_rtt_ms.max(rtt_ms);
                    let spread = self.handover_max_rtt_ms - self.handover_min_rtt_ms;
                    let max_stable_spread = (self.handover_min_rtt_ms * 0.35).max(30.0);
                    if spread > max_stable_spread {
                        // Actively ramping RTT (queue buildup), NOT a step-function handover.
                        self.handover_candidate_since = None;
                    } else if now.saturating_duration_since(since) >= GCC_HANDOVER_STABLE_DWELL {
                        let new_baseline = self.handover_min_rtt_ms.max(0.5);
                        self.rtt_window.clear();
                        self.rtt_window.push_back((now, new_baseline));
                        self.baseline_rtt_ms = new_baseline;
                        self.standing_queue_since = None;
                        self.handover_candidate_since = None;
                        self.handover_reanchored = true;
                    }
                }
            }
        } else {
            self.handover_candidate_since = None;
        }

        (rtt_ms - self.baseline_rtt_ms).max(0.0)
    }

    pub fn reset_on_roam(&mut self, now: Instant) {
        self.usage = BandwidthUsage::Normal;
        self.prev_group = None;
        self.current_group = None;
        self.accumulated_delay_ms = 0.0;
        self.smoothed_delay_ms = 0.0;
        self.elapsed_ms = 0.0;
        self.num_of_deltas = 0;
        self.delay_hist.clear();
        self.trendline_slope = 0.0;
        self.modified_trend = 0.0;
        self.prev_trend = 0.0;
        self.threshold_gamma = GCC_INITIAL_GAMMA;
        self.overuse_time_ms = 0.0;
        self.overuse_counter = 0;
        self.consecutive_drx_spikes = 0;
        self.rtt_window.clear();
        self.baseline_rtt_ms = 0.0;
        self.prev_rtt_ms = None;
        self.rtt_jitter_ewma_ms = 0.0;
        self.standing_queue_since = None;
        self.last_standing_queue_ms = 0.0;
        self.last_standing_queue_hold_ms = GCC_STANDING_QUEUE_HOLD_MS;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.handover_reanchored = false;
        self.phase = BbrPhase::Startup;
        self.in_startup = true;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.drain_entered_at = None;
        self.drain_min_until = None;
        self.pacing_gain = 1.00;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.mild_deficit_ticks = 0;
        self.was_app_limited = false;
        self.pacer_queue_delay_ms = 0;
        self.burst_mean_len = 1.0;
        self.high_rtt_glitch_since = None;
        self.high_fps_eligible_since = None;
    }

    /// Fully resets GCC for a new cold-start or roamed path with explicit seed `(initial_kbps, fps)`
    /// while re-enabling startup probing so healthy feedback ramps promptly.
    pub fn reset_for_path(&mut self, initial_kbps: u32, fps: u8, now: Instant) {
        self.current_kbps = initial_kbps.clamp(self.min_kbps, self.max_kbps);
        self.current_fps = fps.clamp(ABR_MIN_FPS, self.max_fps);
        self.reset_on_roam(now);
    }

    pub fn in_startup(&self) -> bool {
        self.in_startup
    }

    pub fn baseline_rtt_ms(&self) -> f64 {
        self.baseline_rtt_ms
    }

    pub fn rtt_jitter_ewma_ms(&self) -> f64 {
        self.rtt_jitter_ewma_ms
    }

    pub fn rtt_window_len(&self) -> usize {
        self.rtt_window.len()
    }

    pub fn bandwidth_usage(&self) -> BandwidthUsage {
        self.usage
    }

    pub fn trendline_slope(&self) -> f64 {
        self.trendline_slope
    }

    pub fn modified_trend(&self) -> f64 {
        self.modified_trend
    }

    pub fn adaptive_threshold(&self) -> f64 {
        self.threshold_gamma
    }

    pub fn smoothed_delay_ms(&self) -> f64 {
        self.smoothed_delay_ms
    }

    pub fn observed_loss_rate(&self) -> f64 {
        self.observed_loss_rate
    }

    pub fn acked_receive_kbps(&self) -> Option<u32> {
        self.last_acked_receive_kbps
    }

    pub fn is_recently_backed_off(&self, now: Instant) -> bool {
        self.last_backoff_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(3))
    }

    pub fn current_action(&self) -> AbrAction {
        AbrAction {
            target_bitrate_kbps: self.current_kbps,
            target_fps: self.current_fps,
        }
    }

    fn ingest_twcc_sample(&mut self, sample: TwccArrivalSample) {
        let Some(mut cur) = self.current_group else {
            self.current_group = Some(PacketGroup {
                first_send_us: sample.send_ts_us,
                last_send_us: sample.send_ts_us,
                last_recv_us: sample.recv_ts_us,
            });
            return;
        };

        let send_since_group_start = wrapping_diff_us(sample.send_ts_us, cur.first_send_us);
        if send_since_group_start < 0 {
            // Do not blindly drop mildly out-of-order cellular/5G TWCC samples: merge samples
            // belonging to the current 5ms burst window into `cur` (or into `prev_group` if
            // within one group window behind `cur`). Drop only severely stale arrivals (>10ms old).
            let span_if_merged = wrapping_diff_us(cur.last_send_us, sample.send_ts_us);
            if -send_since_group_start < GCC_GROUP_WINDOW_US && span_if_merged < GCC_GROUP_WINDOW_US
            {
                cur.first_send_us = sample.send_ts_us;
                if wrapping_diff_us(sample.recv_ts_us, cur.last_recv_us) >= 0 {
                    cur.last_recv_us = sample.recv_ts_us;
                }
                self.current_group = Some(cur);
            } else if -send_since_group_start < GCC_GROUP_WINDOW_US * 2
                && let Some(mut prev) = self.prev_group
            {
                let from_prev = wrapping_diff_us(sample.send_ts_us, prev.first_send_us);
                if (0..GCC_GROUP_WINDOW_US).contains(&from_prev) {
                    if wrapping_diff_us(sample.send_ts_us, prev.last_send_us) >= 0 {
                        prev.last_send_us = sample.send_ts_us;
                    }
                    if wrapping_diff_us(sample.recv_ts_us, prev.last_recv_us) >= 0 {
                        prev.last_recv_us = sample.recv_ts_us;
                    }
                    self.prev_group = Some(prev);
                }
            }
            return;
        }

        if send_since_group_start < GCC_GROUP_WINDOW_US {
            if wrapping_diff_us(sample.send_ts_us, cur.last_send_us) >= 0 {
                cur.last_send_us = sample.send_ts_us;
            }
            if wrapping_diff_us(sample.recv_ts_us, cur.last_recv_us) >= 0 {
                cur.last_recv_us = sample.recv_ts_us;
            }
            self.current_group = Some(cur);
            return;
        }

        // Complete the current 5ms send-time burst group and compute inter-group delay gradient.
        if let Some(prev) = self.prev_group {
            let send_delta_ms =
                wrapping_diff_us(cur.last_send_us, prev.last_send_us) as f64 / 1000.0;
            let recv_delta_ms =
                wrapping_diff_us(cur.last_recv_us, prev.last_recv_us) as f64 / 1000.0;
            let delay_var_ms = recv_delta_ms - send_delta_ms;
            if send_delta_ms > 0.0
                && send_delta_ms <= GCC_MAX_ANOMALY_DELAY_VAR_MS
                && delay_var_ms.abs() <= GCC_MAX_ANOMALY_DELAY_VAR_MS
            {
                // Filter isolated single-group cellular DRX wake spikes
                // (`recv_delta > 150ms && send_delta < 20ms`) and single-group step-function
                // handover jumps (`delay_var > 80ms && send_delta < 20ms`) from poisoning
                // trendline & `overuse_time_ms`, while letting >= 2 consecutive stalls through.
                let is_drx_or_step_spike = (recv_delta_ms > GCC_DRX_SPIKE_RECV_DELTA_MS
                    || delay_var_ms > 80.0)
                    && send_delta_ms < GCC_DRX_SPIKE_SEND_DELTA_MS;
                if is_drx_or_step_spike {
                    self.consecutive_drx_spikes = self.consecutive_drx_spikes.saturating_add(1);
                    if self.consecutive_drx_spikes == 1 {
                        self.prev_group = Some(cur);
                        self.current_group = Some(PacketGroup {
                            first_send_us: sample.send_ts_us,
                            last_send_us: sample.send_ts_us,
                            last_recv_us: sample.recv_ts_us,
                        });
                        return;
                    }
                } else {
                    self.consecutive_drx_spikes = 0;
                }
                self.update_trendline(recv_delta_ms, delay_var_ms);
            }
        }

        self.prev_group = Some(cur);
        self.current_group = Some(PacketGroup {
            first_send_us: sample.send_ts_us,
            last_send_us: sample.send_ts_us,
            last_recv_us: sample.recv_ts_us,
        });
    }

    fn update_trendline(&mut self, recv_delta_ms: f64, delay_var_ms: f64) {
        self.num_of_deltas = self.num_of_deltas.saturating_add(1);
        let step_ms = recv_delta_ms.max(0.0);
        self.elapsed_ms += step_ms;
        self.accumulated_delay_ms += delay_var_ms;
        self.smoothed_delay_ms = GCC_TRENDLINE_SMOOTHING * self.smoothed_delay_ms
            + (1.0 - GCC_TRENDLINE_SMOOTHING) * self.accumulated_delay_ms;

        if self.delay_hist.len() >= GCC_TRENDLINE_WINDOW_SIZE {
            self.delay_hist.pop_front();
        }
        self.delay_hist
            .push_back((self.elapsed_ms, self.smoothed_delay_ms));

        if self.delay_hist.len() >= 2 {
            self.trendline_slope = self.compute_ols_slope();
        }

        let scale_n = self.num_of_deltas.min(GCC_TRENDLINE_WINDOW_SIZE) as f64;
        let modified_trend = scale_n * self.trendline_slope * GCC_TRENDLINE_GAIN;
        self.modified_trend = modified_trend;

        self.detect_overuse(modified_trend, step_ms);
        self.update_threshold(modified_trend, step_ms);
        self.prev_trend = modified_trend;
    }

    fn compute_ols_slope(&self) -> f64 {
        let n = self.delay_hist.len() as f64;
        if n < 2.0 {
            return 0.0;
        }
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for &(x, y) in &self.delay_hist {
            sum_x += x;
            sum_y += y;
        }
        let mean_x = sum_x / n;
        let mean_y = sum_y / n;

        let mut num = 0.0;
        let mut den = 0.0;
        for &(x, y) in &self.delay_hist {
            let dx = x - mean_x;
            num += dx * (y - mean_y);
            den += dx * dx;
        }
        if den <= 1e-9 { 0.0 } else { num / den }
    }

    fn detect_overuse(&mut self, modified_trend: f64, step_ms: f64) {
        if self.num_of_deltas < 2 {
            self.usage = BandwidthUsage::Normal;
            return;
        }
        if modified_trend > self.threshold_gamma {
            if self.overuse_counter == 0 {
                // Start timer at 0 on first crossing so a single delayed 5G burst spike
                // cannot immediately satisfy the >= 90ms sustained overuse threshold.
                self.overuse_time_ms = 0.0;
            } else {
                self.overuse_time_ms += step_ms.min(MAX_OVERUSE_DELTA_MS);
            }
            self.overuse_counter = self.overuse_counter.saturating_add(1);

            if self.overuse_time_ms >= GCC_OVERUSE_TIME_THRESHOLD_MS
                && self.overuse_counter > 1
                && modified_trend >= self.prev_trend - TREND_EPSILON
            {
                self.usage = BandwidthUsage::Overusing;
            } else if self.usage == BandwidthUsage::Overusing
                && modified_trend < self.prev_trend - TREND_EPSILON
            {
                // Queue growth has already reversed; exit Overusing immediately so AIMD
                // does not double-backoff into a draining queue.
                self.usage = BandwidthUsage::Normal;
                self.overuse_time_ms = 0.0;
                self.overuse_counter = 0;
            }
        } else if modified_trend < -self.threshold_gamma {
            self.overuse_time_ms = 0.0;
            self.overuse_counter = 0;
            self.usage = BandwidthUsage::Underusing;
        } else {
            self.overuse_time_ms = 0.0;
            self.overuse_counter = 0;
            self.usage = BandwidthUsage::Normal;
        }
    }

    fn update_threshold(&mut self, modified_trend: f64, step_ms: f64) {
        let abs_trend = modified_trend.abs();
        if abs_trend > self.threshold_gamma + THRESHOLD_OUTLIER_MARGIN {
            return;
        }
        let k = if abs_trend < self.threshold_gamma {
            GCC_K_DOWN
        } else {
            GCC_K_UP
        };
        let dt = step_ms.min(MAX_THRESHOLD_UPDATE_DELTA_MS);
        self.threshold_gamma += k * (abs_trend - self.threshold_gamma) * dt;
        self.threshold_gamma = self.threshold_gamma.clamp(GCC_GAMMA_MIN, GCC_GAMMA_MAX);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_btl_bw(&mut self, now: Instant, acked_kbps: u32) -> u32 {
        // 200ms-bucketed monotonic max-deque over `BBR_BTL_BW_WINDOW` (10s):
        // guarantees `len <= 52 < 128` (zero heap reallocations in steady state) and O(1) max lookup.
        const BW_BUCKET_INTERVAL: Duration = Duration::from_millis(200);
        while let Some(&(ts, _)) = self.btl_bw_window.front() {
            if now.saturating_duration_since(ts) > BBR_BTL_BW_WINDOW && self.btl_bw_window.len() > 1
            {
                self.btl_bw_window.pop_front();
            } else {
                break;
            }
        }
        let (bucket_ts, bucket_bw) = if let Some(&(back_ts, back_bw)) = self.btl_bw_window.back()
            && now.saturating_duration_since(back_ts) < BW_BUCKET_INTERVAL
        {
            self.btl_bw_window.pop_back();
            (back_ts, back_bw.max(acked_kbps))
        } else {
            (now, acked_kbps)
        };
        while let Some(&(_, back_bw)) = self.btl_bw_window.back() {
            if back_bw <= bucket_bw {
                self.btl_bw_window.pop_back();
            } else {
                break;
            }
        }
        if self.btl_bw_window.len() < self.btl_bw_window.capacity() {
            self.btl_bw_window.push_back((bucket_ts, bucket_bw));
        }
        self.btl_bw_window
            .front()
            .map(|&(_, bw)| bw)
            .unwrap_or(bucket_bw)
    }

    fn current_btl_bw(&self) -> Option<u32> {
        self.btl_bw_window.front().map(|&(_, bw)| bw)
    }

    /// Minimal 3-state physical rate controller (`Startup` / `Cruise` / `Drain`):
    /// - Separates physical congestion (queue buildup OR current-epoch policer saturation
    ///   `acked < 0.85 * send`) from unconstrained wireless random/burst loss (`acked >= 0.85 * send`,
    ///   flat queue -> healed by RS FEC with zero rate cut).
    /// - `Drain` exits strictly on **measured queue clearance** (`standing_queue_ms < q_clear`),
    ///   while never ignoring live full-FIFO `R_deliv` when `q > q_thresh && q_dot > 0` (`E21f` Attack 3).
    /// - `Cruise` holds steady `0.94 * C_hat` (`pacing_gain = 1.0`, zero sawtooth); capacity
    ///   expansion & `η_marg` classification are handled by [`super::probe::MicroProbeController`].
    /// - `E08` blackout watchdog freezes `C_hat` and rejects stale flight across radio blackouts.
    #[allow(clippy::too_many_arguments)]
    fn update_3state(
        &mut self,
        now: Instant,
        rtt: Duration,
        loss_rate: f64,
        actual_send_kbps: Option<u32>,
        acked_receive_kbps: Option<u32>,
        sample_is_app_limited: bool,
        last_acked_packet_sent_at: Option<Instant>,
        standing_queue_ms: f64,
        standing_queue_hold_ms: f64,
        standing_queue_backoff_ms: f64,
        sustained_standing_queue: bool,
        blackout_watchdog_active: bool,
    ) {
        if let Some(acked) = acked_receive_kbps {
            // AppLimited samples may raise `btl_bw` / capacity lower bound when exceeding prior
            // observations, and NEVER lower an existing capacity estimate.
            if !sample_is_app_limited || self.current_btl_bw().is_none_or(|cur| acked > cur) {
                self.record_btl_bw(now, acked);
            }
            if sample_is_app_limited
                && loss_rate <= 0.005
                && let Some(ceil) = self.ceiling_kbps
                && acked > ceil
            {
                self.ceiling_kbps = Some(acked.clamp(self.min_kbps, self.max_kbps));
            }
        }
        // Only non-AppLimited (`MeasuredSaturated`) samples may anchor downward cuts or trigger
        // delivery-deficit congestion checks.
        let saturated_acked_kbps = if sample_is_app_limited || blackout_watchdog_active {
            None
        } else {
            acked_receive_kbps
        };
        if rtt > Duration::from_millis(700) {
            let _ = self.high_rtt_glitch_since.get_or_insert(now);
        } else if rtt <= Duration::from_millis(500) {
            self.high_rtt_glitch_since = None;
        }
        let btl_bw = self.current_btl_bw();
        let in_handover_dwell = self.handover_candidate_since.is_some();

        let send_is_app_limited = sample_is_app_limited
            || (self.pacer_queue_delay_ms <= 10
                && !(self.usage == BandwidthUsage::Overusing && standing_queue_ms >= 50.0)
                && actual_send_kbps
                    .is_some_and(|send| u64::from(send) * 100 < u64::from(self.current_kbps) * 52));

        // 1. Physical congestion vs unconstrained wireless loss classification:
        //    - `deep_deficit`: `acked < 80% * send` triggers immediately.
        //    - `mild_deficit`: `80%..85% * send` requires 2 consecutive ticks (rejecting 1-tick
        //      high-RTT EU240 measurement jitter without any 600ms startup blindfold!).
        let deep_deficit = actual_send_kbps.is_some_and(|send| {
            send >= 400
                && saturated_acked_kbps
                    .is_some_and(|acked| u64::from(acked) * 100 < u64::from(send) * 80)
        });
        let raw_deficit = actual_send_kbps.is_some_and(|send| {
            send >= 400
                && saturated_acked_kbps
                    .is_some_and(|acked| u64::from(acked) * 100 < u64::from(send) * 85)
        });
        if raw_deficit {
            self.mild_deficit_ticks = self.mild_deficit_ticks.saturating_add(1);
        } else {
            self.mild_deficit_ticks = 0;
        }
        let delivery_deficit = deep_deficit
            || self.mild_deficit_ticks >= 2
            || (raw_deficit && loss_rate > GCC_SEVERE_LOSS_THRESHOLD);

        // Ignore phantom zero-loss, low-queue, zero-deficit TWCC `Overusing` ripples in `Cruise`
        // (e.g. a single 25 KB VBV frame serializing at 15 Mbps with 0% loss and 100% delivery).
        let cruise_queue_guard_ms = standing_queue_hold_ms.max(25.0);
        let phantom_zero_queue_overuse = self.phase == BbrPhase::Cruise
            && self.usage == BandwidthUsage::Overusing
            && !sustained_standing_queue
            && loss_rate <= 0.0055
            && !delivery_deficit
            && standing_queue_ms < cruise_queue_guard_ms;
        let delay_congested = (!phantom_zero_queue_overuse
            && self.usage == BandwidthUsage::Overusing)
            || (!in_handover_dwell
                && sustained_standing_queue
                && self.usage != BandwidthUsage::Underusing);

        let sustained_severe_loss = if loss_rate > GCC_SEVERE_LOSS_THRESHOLD {
            let since = *self.severe_loss_since.get_or_insert(now);
            now.saturating_duration_since(since) >= rtt.max(Duration::from_millis(250))
        } else {
            self.severe_loss_since = None;
            false
        };
        let flat_queue_wireless_burst = self.burst_mean_len > 1.5
            && standing_queue_ms < standing_queue_hold_ms
            && !raw_deficit
            && self.usage != BandwidthUsage::Overusing;
        let policer_loss = !in_handover_dwell
            && ((loss_rate > 0.025 && delivery_deficit)
                || (loss_rate > GCC_SEVERE_LOSS_THRESHOLD
                    && (actual_send_kbps.is_none()
                        || acked_receive_kbps.is_none()
                        || delivery_deficit
                        || standing_queue_ms >= standing_queue_hold_ms
                        || (sustained_severe_loss && !flat_queue_wireless_burst)))
                || loss_rate >= 0.15);
        let is_blackout_anomaly = blackout_watchdog_active
            || rtt > Duration::from_millis(700)
            || loss_rate > 0.45
            || acked_receive_kbps.is_some_and(|a| a < 350);
        let congested = delay_congested || policer_loss;

        // 2. Application-limited (static desktop / menu): preserve proven `C_hat`, never slash to
        //    idle `acked` and never blindly inflate in silence.
        let is_app_limited = send_is_app_limited && !congested;
        self.was_app_limited = is_app_limited;

        // 3. Universal Congestion Handler (active from any phase).
        if congested {
            // `rate_epoch` / pre-cut loss fence: while pre-cut *loss* flushes out of the receiver
            // window after an acked-anchored cut, NEVER double-cut on flat-delay stale loss.
            let stale_loss_window_flush = !delay_congested
                && policer_loss
                && !delivery_deficit
                && self.last_acked_anchor_cut_at.is_some_and(|cut_at| {
                    now.saturating_duration_since(cut_at)
                        < rtt.saturating_mul(2).max(GCC_MIN_BACKOFF_COOLDOWN)
                });
            let draining_stale_loss = !delay_congested
                && policer_loss
                && !is_app_limited
                && acked_receive_kbps.is_some_and(|acked| {
                    u64::from(self.current_kbps) * 100 <= u64::from(acked) * 85
                });
            if draining_stale_loss || stale_loss_window_flush {
                self.last_increase_at = Some(now);
                return;
            }

            let backoff_cooldown = rtt.max(GCC_MIN_BACKOFF_COOLDOWN);
            let stale_pre_cut = self.last_backoff_at.is_some_and(|cut_at| {
                last_acked_packet_sent_at.is_some_and(|sent_at| sent_at < cut_at)
                    && now.saturating_duration_since(cut_at)
                        < rtt.saturating_mul(2).max(GCC_MIN_BACKOFF_COOLDOWN)
            });

            // `E21f` Attack 3: `rate_epoch` fences pre-cut *loss*, NEVER ignoring live full-FIFO
            // exit service rate `R_deliv` when `q > q_thresh && q_dot > 0`!
            let live_fifo_drain_reanchor = self.phase == BbrPhase::Drain
                && standing_queue_ms > standing_queue_backoff_ms
                && self.trendline_slope > 0.0
                && delivery_deficit
                && !send_is_app_limited
                && saturated_acked_kbps.is_some_and(|bw| {
                    let ref_ceil = self.ceiling_kbps.unwrap_or(self.current_kbps);
                    bw >= 600 && u64::from(bw) * 100 < u64::from(ref_ceil) * 85
                })
                && self
                    .last_backoff_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= GCC_MIN_BACKOFF_COOLDOWN);

            let first_ceiling_anchor = self.ceiling_kbps.is_none()
                && self.usage == BandwidthUsage::Overusing
                && delivery_deficit
                && !send_is_app_limited
                && saturated_acked_kbps.is_some_and(|bw| {
                    bw >= 600 && u64::from(bw) * 100 < u64::from(self.current_kbps) * 80
                });

            let sustained_high_rtt_collapse = self.high_rtt_glitch_since.is_some_and(|since| {
                now.saturating_duration_since(since) >= GCC_CRUISE_RTT_GLITCH_MAX_DURATION
                    || (rtt >= Duration::from_millis(GCC_CRUISE_RTT_COLLAPSE_MS)
                        && now.saturating_duration_since(since) >= Duration::from_millis(400))
            });
            let sustained_collapse_anchor = sustained_high_rtt_collapse
                && delivery_deficit
                && !send_is_app_limited
                && saturated_acked_kbps.is_some_and(|bw| {
                    bw >= 600 && u64::from(bw) * 100 < u64::from(self.current_kbps) * 60
                });

            let cooldown_ok = first_ceiling_anchor
                || live_fifo_drain_reanchor
                || sustained_collapse_anchor
                || (!stale_pre_cut
                    && self
                        .last_backoff_at
                        .is_none_or(|t| now.saturating_duration_since(t) >= backoff_cooldown));

            if cooldown_ok {
                self.in_startup = false;
                self.last_backoff_at = Some(now);
                self.last_increase_at = Some(now);

                let encoder_under_target_clean = !delivery_deficit
                    && self.usage != BandwidthUsage::Overusing
                    && loss_rate <= 0.0055
                    && actual_send_kbps.is_some_and(|send| {
                        u64::from(send) * 100 < u64::from(self.current_kbps) * 70
                    });
                let protect_diluted_acked = send_is_app_limited || encoder_under_target_clean;

                let high_rtt_brief = !sustained_high_rtt_collapse
                    && rtt < Duration::from_millis(GCC_CRUISE_RTT_COLLAPSE_MS)
                    && self.high_rtt_glitch_since.is_some_and(|since| {
                        now.saturating_duration_since(since) < GCC_CRUISE_RTT_GLITCH_MAX_DURATION
                    });
                let proven_cruise_rtt_glitch = rtt > Duration::from_millis(700)
                    && high_rtt_brief
                    && loss_rate <= 0.05
                    && self.ceiling_kbps.is_some()
                    && self.phase == BbrPhase::Cruise
                    && self.baseline_rtt_ms > 0.0
                    && self.baseline_rtt_ms < 200.0;

                if blackout_watchdog_active
                    || (is_blackout_anomaly && !delay_congested)
                    || proven_cruise_rtt_glitch
                    || protect_diluted_acked
                {
                    // `E08` blackout watchdog / transient Cruise RTT glitch / app-limited overuse:
                    // FREEZE `C_hat` (`ceiling_kbps` untouched) and step gently without latching a
                    // fake tiny ceiling from blackout silence or diluted flight!
                    let factor = if protect_diluted_acked {
                        GCC_BACKOFF_FACTOR
                    } else {
                        0.78
                    };
                    let reduced = ((f64::from(self.current_kbps)) * factor).round() as u32;
                    self.current_kbps = reduced.clamp(self.min_kbps, self.max_kbps);
                    if !protect_diluted_acked {
                        self.last_acked_anchor_cut_at = Some(now);
                        self.severe_loss_since = None;
                        self.phase = BbrPhase::Drain;
                        self.pacing_gain = 1.00;
                        self.drain_entered_at = Some(now);
                        let drain_min =
                            rtt.clamp(Duration::from_millis(160), Duration::from_millis(350));
                        self.drain_min_until = Some(now + drain_min);
                    }
                } else {
                    self.last_real_congestion_backoff_at = Some(now);
                    if let Some(bw) = saturated_acked_kbps.filter(|&a| a >= 600) {
                        // Zero artificial 70% historical floor (`E09` 20M->3.5M, `E16` 8M->4M):
                        // snap `C_hat = bw` immediately on real step-downs (`ratio < 0.80` or
                        // sustained severe loss), and smooth gently within `[0.80, 1.15]`.
                        let new_ceiling = if let Some(old) = self.ceiling_kbps {
                            let ratio = f64::from(bw) / f64::from(old.max(1));
                            if sustained_severe_loss {
                                old.min(bw)
                            } else if (0.80..=1.15).contains(&ratio) {
                                ((f64::from(old) * 0.65) + (f64::from(bw) * 0.35)).round() as u32
                            } else {
                                bw
                            }
                        } else {
                            bw.min(self.current_kbps)
                        }
                        .clamp(self.min_kbps, self.max_kbps);

                        self.ceiling_kbps = Some(new_ceiling);
                        self.last_acked_anchor_cut_at = Some(now);
                        // On zero-loss deep-buffer standing queues (> 60ms, e.g. `E04` 512 KiB
                        // DERP), drain aggressively (`0.70x`) until `q < q_clear`; on shallow
                        // policers keep smooth `0.85x`.
                        let deep_queue =
                            delay_congested && loss_rate <= 0.0055 && standing_queue_ms > 60.0;
                        let drain_factor = if deep_queue { 0.70 } else { BBR_DRAIN_FACTOR };
                        let drain_target = ((f64::from(new_ceiling)) * drain_factor).round() as u32;
                        self.current_kbps = drain_target.clamp(self.min_kbps, self.max_kbps);
                    } else {
                        let reduced =
                            ((f64::from(self.current_kbps)) * GCC_BACKOFF_FACTOR).round() as u32;
                        self.current_kbps = reduced.clamp(self.min_kbps, self.max_kbps);
                        if let Some(old) = self.ceiling_kbps {
                            self.ceiling_kbps = Some(old.min(self.current_kbps));
                        }
                    }
                    self.phase = BbrPhase::Drain;
                    self.pacing_gain = 1.00;
                    self.drain_entered_at = Some(now);
                    let drain_min =
                        rtt.clamp(Duration::from_millis(80), Duration::from_millis(200));
                    self.drain_min_until = Some(now + drain_min);
                }
                self.update_fps_for_bitrate(now, loss_rate, standing_queue_ms, actual_send_kbps);
            }
            return;
        }

        // 4. App-limited (static idle) protection:
        //    Preserve proven `C_hat` (`<= 0.94 * C_hat`) and hold steady without blind spikes.
        if is_app_limited {
            if let Some(ceil) = self.ceiling_kbps {
                let cruise_cap = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM).round() as u32;
                if self.current_kbps > cruise_cap {
                    self.current_kbps = cruise_cap.clamp(self.min_kbps, self.max_kbps);
                }
                self.phase = BbrPhase::Cruise;
                self.pacing_gain = 1.00;
                self.drain_entered_at = None;
                self.drain_min_until = None;
            }
            self.last_increase_at = Some(now);
            self.update_fps_for_bitrate(now, loss_rate, standing_queue_ms, actual_send_kbps);
            return;
        }

        // 5. Minimal 3-state machine (`Drain` / `Cruise` / `Startup`).
        match self.phase {
            BbrPhase::Drain => {
                // Exit `Drain` strictly on **measured queue clearance** (`standing_queue_ms < q_clear`)
                // after a short minimum in-flight settle dwell, NOT a fixed `1.5 * RTT` timer
                // (`E04` 512 KiB @ 3 Mbps = `1.398s` queue)!
                let q_clear = (self.baseline_rtt_ms * 0.25)
                    .clamp(10.0, 22.0)
                    .max(self.rtt_jitter_ewma_ms * 1.8);
                let min_dwell_elapsed = self.drain_min_until.is_none_or(|until| now >= until);
                let safety_cap_hit = self.drain_entered_at.is_some_and(|t| {
                    now.saturating_duration_since(t) >= GCC_MAX_DRAIN_SAFETY_DURATION
                });
                let queue_cleared = standing_queue_ms < q_clear;
                if (min_dwell_elapsed && queue_cleared) || safety_cap_hit {
                    self.drain_entered_at = None;
                    self.drain_min_until = None;
                    self.pacing_gain = 1.00;
                    if let Some(ceil) = self.ceiling_kbps {
                        self.phase = BbrPhase::Cruise;
                        let cruise = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM).round() as u32;
                        self.current_kbps = cruise.clamp(self.min_kbps, self.max_kbps);
                    } else {
                        // Post-blackout drain with no permanent ceiling: return to Startup promptly.
                        self.phase = BbrPhase::Startup;
                        self.in_startup = true;
                    }
                    self.last_increase_at = Some(now);
                }
            }
            BbrPhase::Cruise => {
                self.pacing_gain = 1.00;
                if let Some(ceil) = self.ceiling_kbps {
                    // Steady `B_wire = 0.94 * C_hat` (zero sawtooth, zero encoder jitter).
                    // Bounded Toe-Dip + Symmetric Drain probing is driven externally by
                    // `MicroProbeController` without touching `B_video`!
                    self.current_kbps = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM)
                        .round()
                        .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                        as u32;
                } else {
                    self.phase = BbrPhase::Startup;
                    self.in_startup = true;
                }
            }
            BbrPhase::Startup => {
                self.pacing_gain = 1.00;
                // Enforce WebRTC `<= 1.5 * acked` upper envelope when actively saturating a finite
                // bottleneck (`delivery_deficit` or `actual_send_kbps.is_none()`).
                if !in_handover_dwell
                    && !send_is_app_limited
                    && let Some(acked) = saturated_acked_kbps
                    && acked >= 500
                    && (actual_send_kbps.is_none() || delivery_deficit)
                {
                    let upper = (((f64::from(acked)) * GCC_ACKED_BITRATE_UPPER_MULTIPLIER).round()
                        as u32)
                        .clamp(self.min_kbps, self.max_kbps);
                    if self.current_kbps > upper {
                        self.current_kbps = upper;
                        self.last_increase_at = Some(now);
                        self.update_fps_for_bitrate(
                            now,
                            loss_rate,
                            standing_queue_ms,
                            actual_send_kbps,
                        );
                        return;
                    }
                }

                // `Underusing` with zero queue & no recent backoff is the falling edge of a 5G
                // scheduling spike, not a draining congestion queue.
                let real_queue_draining = self.usage == BandwidthUsage::Underusing
                    && (standing_queue_ms >= 5.0 || self.is_recently_backed_off(now));
                let startup_queue_hold = standing_queue_ms >= standing_queue_hold_ms
                    && (self.trendline_slope > 0.0
                        || self.rtt_jitter_ewma_ms < 4.0
                        || standing_queue_ms >= standing_queue_hold_ms * 1.6);
                if real_queue_draining || loss_rate > 0.045 {
                    self.last_increase_at = Some(now);
                    self.update_fps_for_bitrate(
                        now,
                        loss_rate,
                        standing_queue_ms,
                        actual_send_kbps,
                    );
                    return;
                }
                if startup_queue_hold {
                    self.update_fps_for_bitrate(
                        now,
                        loss_rate,
                        standing_queue_ms,
                        actual_send_kbps,
                    );
                    return;
                }
                let ramp_interval = rtt.max(Duration::from_millis(160));
                let Some(last_inc) = self.last_increase_at else {
                    self.last_increase_at = Some(now);
                    self.update_fps_for_bitrate(
                        now,
                        loss_rate,
                        standing_queue_ms,
                        actual_send_kbps,
                    );
                    return;
                };
                if now.saturating_duration_since(last_inc) < ramp_interval {
                    self.update_fps_for_bitrate(
                        now,
                        loss_rate,
                        standing_queue_ms,
                        actual_send_kbps,
                    );
                    return;
                }
                self.last_increase_at = Some(now);

                let is_wan_startup = self.baseline_rtt_ms >= crate::abr::ABR_APP_LIMITED_MIN_RTT_MS
                    && self.current_kbps >= 4_500;
                let upper_mult = if is_wan_startup {
                    GCC_WAN_STARTUP_ACKED_UPPER_MULTIPLIER
                } else {
                    GCC_ACKED_BITRATE_UPPER_MULTIPLIER
                };
                let acked_cap = acked_receive_kbps
                    .map(|a| a.max(btl_bw.unwrap_or(a)))
                    .filter(|&bw| bw >= 500)
                    .map(|bw| {
                        (((f64::from(bw)) * upper_mult).round() as u32)
                            .clamp(self.min_kbps, self.max_kbps)
                    });
                let ramp_cap = match acked_cap {
                    Some(c) => self.max_kbps.min(c),
                    None if actual_send_kbps.is_some() => self.max_kbps.min(
                        self.current_kbps
                            .max(crate::abr::ABR_MEASURED_CEILING_MIN_KBPS),
                    ),
                    None => self.max_kbps,
                };

                if self.current_kbps < ramp_cap {
                    let mult = if is_wan_startup {
                        1.15
                    } else if self.current_kbps >= 10_000 {
                        1.14
                    } else {
                        1.18
                    };
                    let mult_next = ((f64::from(self.current_kbps)) * mult).round() as u32;
                    let step_next = self.current_kbps.saturating_add(800);
                    self.current_kbps = mult_next.max(step_next).min(ramp_cap);
                }
                if self.current_kbps >= self.max_kbps {
                    self.in_startup = false;
                }
            }
        }

        self.update_fps_for_bitrate(now, loss_rate, standing_queue_ms, actual_send_kbps);
    }

    /// Decoupled Layer-1 transport FPS envelope:
    /// Holds smooth `min(60, max_fps)` across normal WAN bitrates (including 2-4.5 Mbps scaled
    /// streams) so Layer-3 `BppDrsController` owns resolution/FPS trade-offs without a hidden
    /// `3.2/4.8 Mbps` 30fps deadlock. Drops to `30fps` only under extreme starvation (`<= 1.5 Mbps`).
    ///
    /// On clean LAN/USB (`baseline_rtt_ms < 8ms`, low jitter), promotes to `max_fps` (`120fps`)
    /// immediately at `>= 10 Mbps`. On WAN/mobile links, requires sustained `>= 3.0s` of low-jitter,
    /// zero-loss `>= 11 Mbps` wire budget + `>= 10 Mbps` acked delivery so single-tick `13ms` RTT
    /// dips or post-congestion burst flushes never trigger false `120fps` flips.
    fn update_fps_for_bitrate(
        &mut self,
        now: Instant,
        loss_rate: f64,
        standing_queue_ms: f64,
        actual_send_kbps: Option<u32>,
    ) {
        let cap_60 = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
        if self.current_kbps <= 1_500 {
            self.high_fps_eligible_since = None;
            self.current_fps = ABR_MIN_FPS;
            return;
        }
        if self.max_fps <= cap_60 {
            self.high_fps_eligible_since = None;
            self.current_fps = cap_60;
            return;
        }

        let is_clean_lan = (self.baseline_rtt_ms > 0.0
            && self.baseline_rtt_ms < GCC_LAN_MAX_BASELINE_RTT_MS
            && self
                .prev_rtt_ms
                .is_none_or(|r| r < GCC_LAN_MAX_CURRENT_RTT_MS)
            && self.rtt_jitter_ewma_ms < GCC_LAN_MAX_JITTER_MS
            && standing_queue_ms < 10.0)
            || (self.baseline_rtt_ms == 0.0
                && self.last_acked_receive_kbps.is_none()
                && self.ceiling_kbps.is_none());

        if is_clean_lan {
            let lan_promote = self.current_kbps >= 10_000 && loss_rate <= 0.005;
            let lan_hold = self.current_fps > cap_60
                && self.current_kbps >= 9_500
                && loss_rate <= 0.005
                && self.usage != BandwidthUsage::Overusing;
            if lan_promote || lan_hold {
                self.current_fps = self.max_fps;
            } else {
                self.high_fps_eligible_since = None;
                self.current_fps = cap_60;
            }
            return;
        }

        // WAN/cellular path: hold already-promoted high FPS through minor variance, or require
        // sustained 3.0s clean, low-jitter, active (non-app-limited, send >= 8 Mbps) verified
        // >= 10 Mbps delivery before promoting (immune to cached burst-flush acked spikes!).
        let wan_hold = self.current_fps > cap_60
            && self.current_kbps >= 9_500
            && loss_rate <= 0.005
            && self.usage != BandwidthUsage::Overusing
            && standing_queue_ms < 25.0
            && self.rtt_jitter_ewma_ms < 20.0
            && !self.is_recently_backed_off(now)
            && self.phase != BbrPhase::Drain;
        if wan_hold {
            self.current_fps = self.max_fps;
            return;
        }

        let wan_promote_tick = self.current_kbps >= 11_000
            && loss_rate <= 0.002
            && self.usage == BandwidthUsage::Normal
            && standing_queue_ms < 15.0
            && self.rtt_jitter_ewma_ms < 12.0
            && !self.is_recently_backed_off(now)
            && !self.was_app_limited
            && self.phase != BbrPhase::Drain
            && actual_send_kbps.is_none_or(|s| s >= GCC_WAN_HIGH_FPS_MIN_SEND_KBPS)
            && self.last_acked_receive_kbps.is_some_and(|a| a >= 10_000);
        if wan_promote_tick {
            let since = *self.high_fps_eligible_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= GCC_WAN_HIGH_FPS_DWELL {
                self.current_fps = self.max_fps;
            } else {
                self.current_fps = cap_60;
            }
        } else {
            self.high_fps_eligible_since = None;
            self.current_fps = cap_60;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_feedback(
        seq: u32,
        loss_rate: f64,
        twcc_samples: Vec<TwccArrivalSample>,
    ) -> VideoFeedbackDatagram {
        VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq,
            echo_send_ts_us: twcc_samples.last().map_or(0, |s| s.send_ts_us),
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: seq,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(loss_rate),
            twcc_samples,
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        }
    }

    #[test]
    fn gcc_5g_periodic_scheduling_spikes_stay_normal_without_collapsing_bitrate() {
        let mut gcc = GccController::new(20_000, 50_000, 120);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);

        let mut seq = 1u32;
        let mut send_us = 10_000u32;
        let mut base_owd_us = 30_000u32;
        let mut min_kbps = u32::MAX;
        let mut min_fps = u8::MAX;

        // 1. Model A: flat 5G with periodic single-tick 60ms radio scheduling spikes every 200ms
        //    (spike returns immediately to baseline on next group).
        for fb_idx in 0..80u32 {
            let mut samples = Vec::new();
            for g in 0..4u32 {
                let global_g = fb_idx * 4 + g;
                // Periodic 60ms single-tick spike every 40 groups (200ms)
                let spike_us = if global_g > 20 && global_g % 40 == 0 {
                    60_000
                } else {
                    0
                };
                let recv_us = send_us.wrapping_add(base_owd_us).wrapping_add(spike_us);
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
            }
            let fb = make_feedback(fb_idx + 1, 0.005, samples);
            let now = t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20);
            let action = gcc.on_feedback(&fb, now, rtt);
            assert_ne!(
                gcc.bandwidth_usage(),
                BandwidthUsage::Overusing,
                "single-tick 60ms 5G spike at fb={fb_idx} must not trigger Overusing (trend={:.2}, gamma={:.2})",
                gcc.modified_trend(),
                gcc.adaptive_threshold()
            );
            min_kbps = min_kbps.min(action.target_bitrate_kbps);
            min_fps = min_fps.min(action.target_fps);
        }

        assert!(
            min_kbps >= 20_000,
            "periodic 60ms 5G spikes must not collapse bitrate: min_kbps={min_kbps}"
        );
        assert!(
            min_fps >= 60,
            "periodic 60ms 5G spikes must not collapse FPS: min_fps={min_fps}"
        );

        // 2. Model B: realistic FIFO 5G radio stall (60ms pause then back-to-back burst drain).
        let mut gcc_b = GccController::new(20_000, 50_000, 60);
        let mut seq_b = 1u32;
        let mut send_b = 0u32;
        let mut last_recv_b = 30_000u32;
        base_owd_us = 30_000;
        for fb_idx in 0..80u32 {
            let mut samples = Vec::new();
            for g in 0..4u32 {
                let global_g = fb_idx * 4 + g;
                let nominal_recv = send_b.wrapping_add(base_owd_us);
                let recv_us = if global_g > 25 && global_g % 50 == 0 {
                    // 60ms scheduling stall
                    nominal_recv.wrapping_add(60_000)
                } else {
                    // FIFO drain: packets queued behind stall flush at 0.5ms intervals until caught up
                    nominal_recv.max(last_recv_b.wrapping_add(500))
                };
                last_recv_b = recv_us;
                samples.push(TwccArrivalSample {
                    transport_seq: seq_b,
                    send_ts_us: send_b,
                    recv_ts_us: recv_us,
                });
                seq_b += 1;
                send_b = send_b.wrapping_add(5_000);
            }
            let fb = make_feedback(fb_idx + 1, 0.005, samples);
            let now = t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20);
            let action = gcc_b.on_feedback(&fb, now, rtt);
            assert_ne!(
                gcc_b.bandwidth_usage(),
                BandwidthUsage::Overusing,
                "FIFO 60ms 5G stall + burst drain must not trigger Overusing at fb={fb_idx}"
            );
            assert!(
                action.target_bitrate_kbps >= 20_000,
                "FIFO 60ms 5G stall must hold bitrate steady: got {}",
                action.target_bitrate_kbps
            );
        }
    }

    #[test]
    fn gcc_steady_queue_buildup_triggers_early_overusing_and_gentle_backoff_before_loss() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(80);

        let mut seq = 1u32;
        let mut send_us = 0u32;
        let mut recv_us = 40_000u32;
        let mut saw_overusing = false;
        let mut last_action = gcc.current_action();

        // Warm up 20 clean groups (0 queue growth)
        for fb_idx in 0..5u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
                recv_us = recv_us.wrapping_add(5_000);
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            last_action = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
        }
        let pre_congestion_kbps = last_action.target_bitrate_kbps;
        assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Normal);

        // Steady queue buildup: +2ms per 5ms burst group with ZERO packet loss (0.0%)!
        for fb_idx in 5..35u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
                recv_us = recv_us.wrapping_add(7_000); // +2ms queue growth per 5ms group
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            last_action = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
            if gcc.bandwidth_usage() == BandwidthUsage::Overusing {
                saw_overusing = true;
            }
        }

        assert!(
            saw_overusing,
            "steady +2ms/5ms queue buildup must trigger Overusing before packets drop"
        );
        assert!(
            last_action.target_bitrate_kbps < pre_congestion_kbps,
            "Overusing must reduce bitrate smoothly: before={pre_congestion_kbps}, after={}",
            last_action.target_bitrate_kbps
        );
        // Verify gentle 0.85x backoff (not catastrophic instant floor drop)
        assert!(
            last_action.target_bitrate_kbps >= 10_000,
            "early backoff must be smooth 0.85x per cooldown, got {}",
            last_action.target_bitrate_kbps
        );

        // Queue drains (-2ms per 5ms group) -> exits Overusing immediately, transitions to
        // Underusing, and holds bitrate steady while queue drains.
        let mut underusing_kbps: Option<u32> = None;
        for fb_idx in 35..65u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
                recv_us = recv_us.wrapping_add(3_000); // -2ms draining
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            last_action = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
            if gcc.bandwidth_usage() == BandwidthUsage::Underusing {
                let held = *underusing_kbps.get_or_insert(last_action.target_bitrate_kbps);
                assert_eq!(
                    last_action.target_bitrate_kbps, held,
                    "Underusing must hold bitrate steady while queue drains"
                );
            }
        }
        assert!(
            underusing_kbps.is_some(),
            "queue drain must enter Underusing state"
        );
    }

    #[test]
    fn gcc_3pct_random_wireless_loss_with_flat_delay_does_not_collapse_bitrate() {
        let mut gcc = GccController::new(18_000, 40_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(120);

        let mut seq = 1u32;
        let mut send_us = 0u32;
        let mut min_kbps = u32::MAX;
        let mut last_kbps = 18_000;

        for fb_idx in 0..100u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: send_us.wrapping_add(60_000),
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
            }
            let fb = make_feedback(fb_idx + 1, 0.03, samples);
            let action = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
            assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Normal);
            min_kbps = min_kbps.min(action.target_bitrate_kbps);
            last_kbps = action.target_bitrate_kbps;
        }
        assert!(
            min_kbps >= 18_000,
            "3% random loss with flat delay gradient must NOT collapse bitrate: min_kbps={min_kbps}"
        );
        assert!(
            last_kbps > 18_000,
            "3% random loss with flat delay gradient should even allow gentle ramp: last_kbps={last_kbps}"
        );

        // Severe 10% loss (> 8% guard) MUST back off smoothly
        let mut severe_kbps = last_kbps;
        for fb_idx in 100..115u32 {
            let fb = make_feedback(fb_idx + 1, 0.10, Vec::new());
            let action = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
            severe_kbps = action.target_bitrate_kbps;
        }
        assert!(
            severe_kbps < last_kbps,
            "10% severe loss (>8%) must trigger loss-based backoff: before={last_kbps}, after={severe_kbps}"
        );
    }

    #[test]
    fn gcc_reset_on_roam_clears_trendline_and_handles_u32_wraparound() {
        let mut gcc = GccController::new(20_000, 50_000, 120);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(50);

        // Start near u32::MAX to verify wraparound arithmetic too.
        let mut seq = 1u32;
        let mut send_us = u32::MAX - 25_000;
        let mut recv_us = u32::MAX - 10_000;

        for fb_idx in 0..30u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                });
                seq += 1;
                send_us = send_us.wrapping_add(5_000);
                recv_us = recv_us.wrapping_add(7_500); // +2.5ms queue buildup across wraparound
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 20),
                rtt,
            );
        }
        assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Overusing);
        let dipped_kbps = gcc.current_action().target_bitrate_kbps;
        assert!(dipped_kbps < 20_000);

        // Roam to clean new network: state resets cleanly and recovers bitrate.
        let roam_t = t0 + Duration::from_millis(700);
        gcc.reset_on_roam(roam_t);
        assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Normal);
        assert!((gcc.trendline_slope()).abs() < 1e-9);
        assert!((gcc.adaptive_threshold() - GCC_INITIAL_GAMMA).abs() < 1e-9);

        let mut recovered_kbps = dipped_kbps;
        let mut s_us = 100_000u32;
        for fb_idx in 0..40u32 {
            let mut samples = Vec::new();
            for _ in 0..4 {
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: s_us,
                    recv_ts_us: s_us.wrapping_add(15_000),
                });
                seq += 1;
                s_us = s_us.wrapping_add(5_000);
            }
            let fb = make_feedback(fb_idx + 100, 0.0, samples);
            let act = gcc.on_feedback(
                &fb,
                roam_t + Duration::from_millis(u64::from(fb_idx + 1) * 25),
                Duration::from_millis(20),
            );
            recovered_kbps = act.target_bitrate_kbps;
        }
        assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Normal);
        assert!(
            recovered_kbps > dipped_kbps + 1_000,
            "post-roam clean link must recover bitrate: dipped={dipped_kbps}, recovered={recovered_kbps}"
        );
    }

    #[test]
    fn app_limited_idle_desktop_does_not_inflate_bitrate_above_20mbps() {
        let mut gcc = GccController::new(20_000, 50_000, 120);
        let t0 = Instant::now();
        let mut seq = 1u32;
        for fb_idx in 0..30u32 {
            let mut samples = Vec::new();
            for j in 0..4u32 {
                let s = (fb_idx * 4 + j) * 5_000;
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: s,
                    recv_ts_us: s + 40_000,
                });
                seq += 1;
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            let act = gcc.on_feedback_with_send_rate(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 250),
                Duration::from_millis(40),
                Some(500), // 0.5 Mbps static desktop
            );
            assert_eq!(
                act.target_bitrate_kbps, 20_000,
                "app-limited static screen must not blindly inflate bitrate to 50 Mbps"
            );
        }
    }

    #[test]
    fn gcc_acked_receive_kbps_upper_bound_caps_finite_bottleneck_and_respects_floor() {
        let mut gcc = GccController::new(20_000, 50_000, 120);
        let t0 = Instant::now();
        let mut seq = 1u32;

        // Active stream pushing 14 Mbps into a finite 10 Mbps bottleneck (`acked_receive_kbps = 10_000`):
        // target MUST stay strictly <= 1.5 * 10_000 = 15_000 kbps even on clean flat delay!
        for fb_idx in 0..25u32 {
            let mut samples = Vec::new();
            for j in 0..4u32 {
                let s = (fb_idx * 4 + j) * 5_000;
                samples.push(TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: s,
                    recv_ts_us: s + 25_000,
                });
                seq += 1;
            }
            let fb = make_feedback(fb_idx + 1, 0.0, samples);
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(fb_idx + 1) * 250),
                Duration::from_millis(25),
                Some(14_000),
                Some(10_000),
            );
            assert!(
                act.target_bitrate_kbps <= 15_000,
                "GCC must never exceed 1.5 * acked_receive_kbps (15_000), got {}",
                act.target_bitrate_kbps
            );
        }
        assert_eq!(gcc.acked_receive_kbps(), Some(10_000));

        // Severely constrained 800 kbps link floors cleanly at ABR_MIN_KBPS (2_000 kbps).
        let fb_low = make_feedback(100, 0.0, Vec::new());
        let floored = gcc.on_feedback_with_rates(
            &fb_low,
            t0 + Duration::from_secs(10),
            Duration::from_millis(25),
            None,
            Some(800),
        );
        assert_eq!(floored.target_bitrate_kbps, ABR_MIN_KBPS);
    }

    #[test]
    fn gcc_seed_rate_inherits_stream_rate_without_20mbps_120fps_spike() {
        // Reproduce live 325ms relay handoff bug: GCC starts at 20 Mbps / 120 fps ceiling while
        // StreamPerFrame has converged to 2_000 kbps / 30 fps. Seeding on handoff must inherit
        // (2_000, 30) smoothly and ramp gently instead of slamming 20_000 kbps / 120 fps.
        let mut gcc = GccController::new(20_000, 50_000, 120);
        gcc.set_caps(50_000, 120);
        assert_eq!(gcc.current_action().target_bitrate_kbps, 20_000);
        assert_eq!(gcc.current_action().target_fps, 120);

        let t0 = Instant::now();
        gcc.seed_rate(2_000, 30, t0);
        assert_eq!(
            gcc.current_action(),
            AbrAction {
                target_bitrate_kbps: 2_000,
                target_fps: 30,
            }
        );

        let rtt = Duration::from_millis(325);
        // Feedback arriving within the first RTT (< 325ms) must hold bitrate at 2_000 kbps
        // without snapping to 20 Mbps / 120 fps.
        let fb1 = make_feedback(1, 0.0, Vec::new());
        let act1 = gcc.on_feedback(&fb1, t0 + Duration::from_millis(100), rtt);
        assert_eq!(act1.target_bitrate_kbps, 2_000);
        assert!(act1.target_fps <= 60);

        // After >= 1 RTT of clean feedback, GCC ramps gently, never snapping to 20 Mbps / 120 fps.
        let fb2 = make_feedback(2, 0.0, Vec::new());
        let act2 = gcc.on_feedback(&fb2, t0 + Duration::from_millis(350), rtt);
        assert!(
            act2.target_bitrate_kbps <= 3_500,
            "seeded GCC must ramp gently from 2_000 kbps, got {act2:?}"
        );
        assert!(act2.target_fps <= 60);
    }

    #[test]
    fn gcc_zero_acked_starved_stream_caps_blind_ramp_at_6mbps_until_acked_arrives() {
        // Reproduce live 09:09:51 -> 09:09:53Z regression: when `acked_receive_kbps == None`
        // (link starved / no confirmed burst receive rate yet), GCC blindly ramped
        // 2M -> 4M -> 6M -> 8M -> 10M in 1.2s and triggered a PLI crash back to 2M.
        let mut gcc = GccController::new(2_000, 50_000, 120);
        let t0 = Instant::now();
        gcc.seed_rate(2_000, 30, t0);

        let mut peak_without_ack = 2_000u32;
        for step in 1..=20u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(38),
                Some(2_300), // encoder producing ~2.3 Mbps while wire delivery is acked=0k
                None,
            );
            peak_without_ack = peak_without_ack.max(act.target_bitrate_kbps);
        }
        assert!(
            peak_without_ack <= crate::abr::ABR_MEASURED_CEILING_MIN_KBPS,
            "without confirmed acked_receive_kbps, GCC must not blindly overshoot 6 Mbps: got {peak_without_ack}"
        );

        // Once real receiver ACKs confirm 12 Mbps throughput, GCC smoothly probes upward past 6 Mbps.
        let mut peak_with_ack = peak_without_ack;
        for step in 21..=35u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(38),
                Some(6_000),
                Some(12_000),
            );
            peak_with_ack = peak_with_ack.max(act.target_bitrate_kbps);
        }
        assert!(
            peak_with_ack > 10_000,
            "confirmed 12 Mbps acked throughput must unlock upward probing: got {peak_with_ack}"
        );
    }

    #[test]
    fn gcc_app_limited_below_6mbps_holds_ceiling_and_fps_hysteresis_stops_30_60_thrash() {
        // After a real policer congestion backoff on a 2.67 Mbps pipe, an idle 200 kbps desktop
        // must preserve the proven ceiling across silence (no blind 16 Mbps explosion!) while
        // holding smooth 60fps without 30<->60fps thrashing (Layer-3 DRS scales resolution).
        let mut gcc = GccController::new(3_500, 50_000, 60);
        let t0 = Instant::now();
        let fb0 = make_feedback(1, 0.12, Vec::new());
        let after_cut = gcc.on_feedback_with_rates(
            &fb0,
            t0 + Duration::from_millis(250),
            Duration::from_millis(42),
            Some(3_500),
            Some(2_671),
        );
        assert_eq!(gcc.proven_ceiling_kbps(), Some(2_671));
        assert_eq!(after_cut.target_fps, 60);

        let mut peak_idle = after_cut.target_bitrate_kbps;
        for step in 2..=80u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(42),
                Some(200),
                Some(200),
            );
            peak_idle = peak_idle.max(act.target_bitrate_kbps);
            assert_eq!(
                act.target_fps, 60,
                "decoupled Layer-1 must hold 60fps stably without 30<->60fps thrash (kbps={})",
                act.target_bitrate_kbps
            );
        }
        assert!(
            peak_idle <= 2_671,
            "idle desktop must remember proven 2.67 Mbps ceiling across 20s silence, got {peak_idle}"
        );

        // Active motion: MicroProbeController breakthrough unlocks Startup and climbs >= 4.8M.
        let t_break = t0 + Duration::from_secs(21);
        let _ = gcc.apply_probe_breakthrough(6_000, true, t_break);
        let mut broke_out = false;
        for step in 1..=20u32 {
            let fb = make_feedback(80 + step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t_break + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(42),
                Some(4_500),
                Some(6_000),
            );
            if act.target_bitrate_kbps >= 4_800 && act.target_fps == 60 {
                broke_out = true;
            }
        }
        assert!(
            broke_out,
            "active >= 6 Mbps clean breakthrough must climb out of Cruise cleanly"
        );
    }

    #[test]
    fn gcc_idle_recovery_escapes_2mbps_30fps_deadlock_on_clean_wan_and_lan() {
        // BBR-Media anti-deadlock + anti-blind-inflation invariant:
        // 1) A constrained WAN link with a proven 4.5 Mbps ceiling holds <= 4.5 Mbps across 20s
        //    of idle desktop silence instead of blindly inflating to 16 Mbps into a policer wall.
        // 2) An unconstrained link seeded at 2 Mbps / 30fps immediately unlocks 60fps (no 30fps
        //    deadlock) and climbs cleanly >= 16 Mbps as soon as active motion resumes.
        let t0 = Instant::now();
        let mut constrained = GccController::new(6_000, 50_000, 60);
        let _ = constrained.on_feedback_with_rates(
            &make_feedback(1, 0.09, Vec::new()),
            t0,
            Duration::from_millis(35),
            Some(6_000),
            Some(4_500),
        );
        assert_eq!(constrained.proven_ceiling_kbps(), Some(4_500));
        let mut max_idle = 0u32;
        for step in 2..=80u32 {
            let act = constrained.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(35),
                Some(250),
                Some(250),
            );
            max_idle = max_idle.max(act.target_bitrate_kbps);
            assert_eq!(act.target_fps, 60);
        }
        assert!(
            max_idle <= 4_500,
            "proven 4.5 Mbps ceiling must NEVER blindly inflate during 20s idle silence, got {max_idle}"
        );

        let mut unconstrained = GccController::new(2_000, 50_000, 60);
        unconstrained.seed_rate(2_000, 30, t0);
        let mut last = unconstrained.current_action();
        for step in 1..=60u32 {
            let send = last.target_bitrate_kbps;
            last = unconstrained.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(30),
                Some(send),
                Some(send),
            );
        }
        assert!(
            last.target_bitrate_kbps >= 16_000 && last.target_fps == 60,
            "unconstrained 30ms WAN active motion must escape 2 Mbps / 30fps cleanly to >= 16 Mbps / 60fps, got {last:?}"
        );
    }

    #[test]
    fn gcc_5g_60ms_srtt_ripples_and_spikes_stay_above_18mbps_while_real_bloat_backs_off() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        let mut now = t0;

        // Baseline 52.5ms RTT (60ms ± 7.5ms slow jitter wave).
        let _ = gcc.on_feedback(
            &make_feedback(1, 0.005, Vec::new()),
            now,
            Duration::from_micros(52_500),
        );

        // 5 seconds of 5G ripples + periodic 50ms spike decaying via 7/8 EWMA (~75ms for 120ms).
        let mut min_kbps = u32::MAX;
        for step in 1..=250u64 {
            now = t0 + Duration::from_millis(step * 20);
            let cycle_ms = (step * 20) % 500;
            let wave_ms = ((step as f64 * 0.1).sin()) * 7.5;
            let spike_ms = if cycle_ms < 120 {
                15.0 * (1.0 - cycle_ms as f64 / 160.0)
            } else {
                0.0
            };
            let srtt_ms = (60.0 + wave_ms + spike_ms).max(52.5);
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.005, Vec::new()),
                now,
                Duration::from_micros((srtt_ms * 1000.0).round() as u64),
                Some(14_000),
                Some(16_000),
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
        }
        assert!(
            min_kbps >= 18_000,
            "5G 60ms periodic radio spikes/ripples must not trigger standing-queue collapse: min_kbps={min_kbps}"
        );

        // Genuine +45ms standing bloat (52.5ms -> 97.5ms) sustained for >= 350ms MUST back off smoothly,
        // while brief < 350ms zero-loss cellular bumps must NOT back off.
        let pre_bloat = gcc.current_action().target_bitrate_kbps;
        for step in 251..=265u64 {
            now = t0 + Duration::from_millis(step * 20);
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_micros(97_500),
                Some(14_000),
                Some(16_000),
            );
        }
        assert_eq!(
            gcc.current_action().target_bitrate_kbps,
            pre_bloat,
            "zero-loss cellular RTT spike < 350ms without positive OLS slope must not falsely back off"
        );
        for step in 266..=272u64 {
            now = t0 + Duration::from_millis(step * 20);
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_micros(97_500),
                Some(14_000),
                Some(16_000),
            );
        }
        let after_bloat = gcc.current_action().target_bitrate_kbps;
        assert!(
            after_bloat < pre_bloat,
            "genuine +45ms standing bloat sustained >= 350ms must back off smoothly: before={pre_bloat}, after={after_bloat}"
        );
    }

    #[test]
    fn gcc_wan_delivery_deficit_holds_a_transient_sample_but_cuts_a_policer() {
        // EU240 warmup trace: one early ACK estimate of 8,702 kbps against 10,601
        // sent, 2.6% loss and 2.4ms queue. A later window delivered 10,173 kbps.
        let t0 = Instant::now();
        let mut gcc = GccController::new(20_000, 25_000, 60);
        gcc.seed_rate(20_000, 60, t0);
        let mut sample = |ms, acked, loss| {
            gcc.on_feedback_with_rates(
                &make_feedback(ms as u32, loss, Vec::new()),
                t0 + Duration::from_millis(ms),
                Duration::from_micros(if ms == 0 { 243_055 } else { 245_455 }),
                Some(10_601),
                acked,
            )
            .target_bitrate_kbps
        };
        sample(0, None, 0.02);
        assert_eq!(sample(250, Some(8_702), 0.026), 20_000);
        assert_eq!(sample(283, Some(10_173), 0.024), 20_000);
        // A later independent dip starts a fresh observation. Sustained deficits
        // must still back off even on a flat delay gradient.
        assert_eq!(sample(500, Some(8_702), 0.026), 20_000);
        assert!(sample(600, Some(8_702), 0.026) <= 8_267);

        for (acked, loss) in [(6_000, 0.026), (8_702, 0.10)] {
            let mut congested = GccController::new(20_000, 25_000, 60);
            let action = congested.on_feedback_with_rates(
                &make_feedback(1, loss, Vec::new()),
                t0,
                Duration::from_millis(245),
                Some(10_601),
                Some(acked),
            );
            assert!(action.target_bitrate_kbps < 20_000);
        }
    }

    #[test]
    fn gcc_uncongested_2pct_random_loss_can_recover_from_low_seeded_rate() {
        let mut gcc = GccController::new(4_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(4_000, 30, t0);
        let rtt = Duration::from_millis(240);

        let mut last_kbps = 4_000u32;
        for step in 1..=35u64 {
            let now = t0 + Duration::from_millis(step * 250);
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step as u32, 0.02, Vec::new()),
                now,
                rtt,
                Some(last_kbps),
                Some(((f64::from(last_kbps)) * 0.98).round() as u32),
            );
            last_kbps = act.target_bitrate_kbps;
        }
        assert!(
            last_kbps > 6_000,
            "uncongested 2% random WAN loss must recover smoothly above 6 Mbps instead of locking at 4 Mbps: last_kbps={last_kbps}"
        );
    }

    #[test]
    fn gcc_app_limited_5g_spike_overuse_never_guillotines_to_static_acked_rate() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        // Seed 52ms baseline RTT on 5G.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.005, Vec::new()),
            t0,
            Duration::from_millis(52),
            Some(720),
            Some(720),
        );

        let mut send_us = 10_000u32;
        let mut recv_us = 36_000u32;
        let mut saw_overusing = false;
        let mut min_kbps = u32::MAX;
        for step in 1..=20u32 {
            // 15ms send spacing vs 25ms recv spacing (+10ms delay variation per 5ms group)
            // drives trendline slope cleanly into BandwidthUsage::Overusing.
            let samples = vec![
                TwccArrivalSample {
                    transport_seq: step * 2,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                },
                TwccArrivalSample {
                    transport_seq: step * 2 + 1,
                    send_ts_us: send_us.wrapping_add(15_000),
                    recv_ts_us: recv_us.wrapping_add(25_000),
                },
            ];
            send_us = send_us.wrapping_add(30_000);
            recv_us = recv_us.wrapping_add(50_000);
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step + 1, 0.005, samples),
                t0 + Duration::from_millis(u64::from(step) * 20),
                Duration::from_millis(77), // +25ms 5G spike over 52ms baseline
                Some(720),
                Some(720),
            );
            if gcc.bandwidth_usage() == BandwidthUsage::Overusing {
                saw_overusing = true;
            }
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
        }
        assert!(saw_overusing, "test must trigger BandwidthUsage::Overusing");
        assert!(
            min_kbps >= 14_000,
            "app-limited static 720 kbps window with 5G spike + Overusing must only step 0.85x from current_kbps (14,450), never guillotine to acked rate (2,000): min_kbps={min_kbps}"
        );
    }

    #[test]
    fn gcc_uncongested_3pct_wan_loss_with_4pct_window_jitter_recovers_briskly() {
        let mut gcc = GccController::new(8_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(8_000, 60, t0);
        let rtt = Duration::from_millis(240);

        let mut last_kbps = 8_000u32;
        for step in 1..=20u64 {
            let now = t0 + Duration::from_millis(step * 250); // 5.0s total
            let loss = if step % 2 == 0 { 0.042 } else { 0.030 };
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step as u32, loss, Vec::new()),
                now,
                rtt,
                Some(last_kbps),
                Some(((f64::from(last_kbps)) * 0.96).round() as u32),
            );
            last_kbps = act.target_bitrate_kbps;
        }
        assert!(
            last_kbps >= 18_000,
            "uncongested 240ms WAN with 3.0%..4.2% random loss jitter must recover >= 18 Mbps within 5s: last_kbps={last_kbps}"
        );
    }

    #[test]
    fn gcc_uncongested_5g_60ms_1pct_loss_recovers_briskly() {
        let mut gcc = GccController::new(8_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(8_000, 60, t0);
        let rtt = Duration::from_millis(60);

        let mut last_kbps = 8_000u32;
        for step in 1..=15u64 {
            let now = t0 + Duration::from_millis(step * 200); // 3.0s total
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step as u32, 0.012, Vec::new()),
                now,
                rtt,
                Some(last_kbps),
                Some(((f64::from(last_kbps)) * 0.98).round() as u32),
            );
            last_kbps = act.target_bitrate_kbps;
        }
        assert!(
            last_kbps >= 18_000,
            "uncongested 5G 60ms with 1.2% random loss must recover >= 18 Mbps within 3s: last_kbps={last_kbps}"
        );
    }

    #[test]
    fn gcc_high_rtt_pre_cut_in_flight_feedback_never_double_cuts() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(240);

        // First severe-loss feedback cuts 20_000 -> 17_000 (0.85x) at t_cut = t0 + 250ms.
        // Pass `acked_receive_kbps = None` to isolate `stale_pre_cut_feedback` from the
        // acked-anchored `loss_window_cooldown` (covered independently below).
        let t_cut = t0 + Duration::from_millis(250);
        let first = gcc.on_feedback_with_rates_and_send_epoch(
            &make_feedback(1, 0.12, Vec::new()),
            t_cut,
            rtt,
            Some(20_000),
            None,
            Some(t0),
        );
        assert_eq!(first.target_bitrate_kbps, 17_000);

        // Feedback arriving 260ms later (> backoff_cooldown = 240ms) for a packet sent BEFORE t_cut
        // MUST NOT trigger a second multiplicative cut!
        let pre_cut_fb = gcc.on_feedback_with_rates_and_send_epoch(
            &make_feedback(2, 0.12, Vec::new()),
            t_cut + Duration::from_millis(260),
            rtt,
            Some(17_000),
            None,
            Some(t_cut - Duration::from_millis(20)),
        );
        assert_eq!(
            pre_cut_fb.target_bitrate_kbps, 17_000,
            "stale pre-cut in-flight feedback on 240ms WAN must not double-cut"
        );

        // Once feedback reflects packets sent AFTER t_cut, genuine severe loss can back off again.
        let post_cut_fb = gcc.on_feedback_with_rates_and_send_epoch(
            &make_feedback(3, 0.12, Vec::new()),
            t_cut + Duration::from_millis(300),
            rtt,
            Some(17_000),
            None,
            Some(t_cut + Duration::from_millis(20)),
        );
        assert_eq!(post_cut_fb.target_bitrate_kbps, 14_450);
    }

    #[test]
    fn gcc_stale_loss_window_after_acked_anchor_avoids_death_spiral() {
        let mut gcc = GccController::new(20_000, 30_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(300);

        // First severe-loss feedback anchors 20_000 -> 0.85 * 13_500 = 11_475 kbps.
        let first = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.14, Vec::new()),
            t0,
            rtt,
            Some(18_000),
            Some(13_500),
        );
        assert_eq!(first.target_bitrate_kbps, 11_475);

        // LossTracker's 1s/512-pkt window stays elevated for ~450ms after the cut;
        // must hold steady instead of cascading downward every 300ms.
        let mid = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.12, Vec::new()),
            t0 + Duration::from_millis(450),
            rtt,
            Some(11_475),
            Some(11_475),
        );
        assert_eq!(mid.target_bitrate_kbps, 11_475);

        // Once the 600ms (2 * RTT) loss-window flush cooldown elapses, genuine sustained loss
        // can still back off cleanly.
        let late = gcc.on_feedback_with_rates(
            &make_feedback(3, 0.12, Vec::new()),
            t0 + Duration::from_millis(620),
            rtt,
            Some(11_475),
            Some(11_475),
        );
        assert_eq!(late.target_bitrate_kbps, 9_754);
    }

    #[test]
    fn gcc_clean_recovery_below_6mbps_faster_on_high_rtt_wan_than_30ms_5g() {
        // Under BBR-Media Startup, clean active recovery ramps uniformly without RTT-branch magic
        // hacks while respecting the `1.55 * acked` envelope on both 300ms WAN and 30ms 5G.
        let t0 = Instant::now();

        let mut wan = GccController::new(3_000, 30_000, 60);
        wan.seed_rate(3_000, 60, t0);
        let wan_next = wan.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(320),
            Duration::from_millis(300),
            Some(3_000),
            Some(3_000),
        );
        assert!(
            (3_400..=4_650).contains(&wan_next.target_bitrate_kbps),
            "clean 300ms WAN Startup step must ramp briskly within 1.55*acked: got {wan_next:?}"
        );

        let mut g5 = GccController::new(3_000, 30_000, 60);
        g5.seed_rate(3_000, 60, t0);
        let g5_next = g5.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(220),
            Duration::from_millis(30),
            Some(3_000),
            Some(3_000),
        );
        assert_eq!(wan_next.target_bitrate_kbps, g5_next.target_bitrate_kbps);
    }

    #[test]
    fn gcc_healthy_wan_cellular_jitter_19_to_39ms_never_collapses_and_promotes_60fps() {
        // Healthy 19..39ms cellular WAN jitter with 0% loss:
        // 1) Never collapses bitrate or gets slashed by `1.5 * acked` when encoder-limited.
        // 2) Keeps smooth 60fps across normal WAN bitrates (`> 1_500 kbps`) and climbs past 4.5M.
        // 3) Drops to 30fps only under extreme starvation (`<= 1_500 kbps`).
        let mut gcc = GccController::new(2_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(2_000, 30, t0);

        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(19),
            Some(2_000),
            Some(1_900),
        );

        let mut last = gcc.current_action();
        for step in 1..=25u64 {
            let now = t0 + Duration::from_millis(step * 220);
            let rtt_ms = if step % 4 == 0 { 39 } else { 22 };
            let encoder_send = last.target_bitrate_kbps.min(last.target_bitrate_kbps - 100);
            let acked = ((f64::from(encoder_send)) * 0.88).round() as u32;
            last = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_millis(rtt_ms),
                Some(encoder_send),
                Some(acked),
            );
            assert_eq!(last.target_fps, 60);
        }
        assert!(
            last.target_bitrate_kbps >= 4_500 && last.target_fps == 60,
            "healthy 19..39ms cellular WAN must climb cleanly past 4.5 Mbps / 60fps: got {last:?}"
        );

        let pre_target = last.target_bitrate_kbps;
        let held = gcc.on_feedback_with_rates(
            &make_feedback(100, 0.0, Vec::new()),
            t0 + Duration::from_secs(7),
            Duration::from_millis(24),
            Some(2_500),
            Some(2_000),
        );
        assert!(
            held.target_bitrate_kbps >= pre_target,
            "healthy 0%-loss encoder-limited stream must not be downward-clamped: before={pre_target}, after={}",
            held.target_bitrate_kbps
        );

        let mut hold_gcc = GccController::new(2_600, 50_000, 60);
        hold_gcc.seed_rate(2_600, 60, t0);
        let kept_60 = hold_gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(220),
            Duration::from_millis(24),
            Some(2_400),
            Some(2_300),
        );
        assert_eq!(kept_60.target_fps, 60);

        let mut starved = GccController::new(2_000, 50_000, 60);
        starved.min_kbps = 1_200;
        starved.current_kbps = 1_400;
        starved.update_fps_for_bitrate(t0, 0.0, 0.0, None);
        assert_eq!(
            starved.current_action().target_fps,
            30,
            "extreme starvation <= 1.5 Mbps must step down cleanly to 30fps"
        );
    }

    #[test]
    fn gcc_high_speed_rail_zero_loss_jitter_never_cliff_drops_or_thrashes_fps() {
        // Reproduce live #26 GTA high-speed rail cellular profile:
        // baseline RTT 24ms, frequent 0%-loss jitter bumps 52..95ms lasting 200..300ms,
        // video-only acked ~2_100 kbps while target is 4_000 kbps (e.g. concurrent audio).
        let mut gcc = GccController::new(4_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(4_000, 60, t0);

        // Anchor baseline RTT at 24ms.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(24),
            Some(2_200),
            Some(2_100),
        );

        let mut min_kbps = u32::MAX;
        let mut fps_flips = 0u32;
        let mut prev_fps = 60u8;
        for step in 1..=200u64 {
            let now = t0 + Duration::from_millis(step * 50); // 10s total
            let phase = (step * 50) % 1_000;
            // 250ms cellular bump up to 88ms (+64ms above 24ms baseline, < 350ms hold, flat slope).
            let rtt_ms = if phase < 250 { 88 } else { 32 };
            let act = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_millis(rtt_ms),
                Some(2_200),
                Some(2_100),
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
            if act.target_fps != prev_fps {
                fps_flips += 1;
                prev_fps = act.target_fps;
            }
        }
        assert!(
            min_kbps >= 3_800,
            "zero-loss rail jitter (< 350ms, flat slope) must never cliff-drop to 2000 kbps: min_kbps={min_kbps}"
        );
        assert_eq!(
            fps_flips, 0,
            "zero-loss rail jitter must never thrash 30 <-> 60fps: fps_flips={fps_flips}"
        );

        // Even when a genuine >= 350ms zero-loss standing queue occurs while video delivery is
        // healthy (acked >= 75% * send, e.g. audio-induced queue), backoff must step smoothly
        // 0.85x from current_kbps (NOT cliff-drop to 0.85 * video_acked = 2000 kbps) and keep 60fps.
        let pre = gcc.current_action().target_bitrate_kbps;
        let mut post = gcc.current_action();
        for step in 201..=212u64 {
            let now = t0 + Duration::from_millis(step * 50); // 600ms sustained +66ms bloat
            post = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_millis(90),
                Some(2_200),
                Some(2_100),
            );
        }
        assert!(
            post.target_bitrate_kbps < pre && post.target_bitrate_kbps >= 2_800,
            "zero-loss non-video standing queue must step smoothly from current_kbps without cliff-dropping to 2000: pre={pre}, post={post:?}"
        );
        assert_eq!(
            post.target_fps, 60,
            "zero-loss stream above 1800 kbps must hold 60fps cleanly"
        );
    }

    #[test]
    fn gcc_handover_30ms_to_250ms_reanchors_baseline_within_500ms() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        // Establish 30ms baseline RTT cleanly.
        for step in 0..5u64 {
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                t0 + Duration::from_millis(step * 50),
                Duration::from_millis(30),
                Some(12_000),
                Some(12_000),
            );
        }
        assert!((gcc.baseline_rtt_ms() - 30.0).abs() < 1.0);

        // Step-function handover to stable 250ms RTT (flat slope, low loss):
        // must re-anchor baseline_rtt_ms to ~250ms within ~500ms instead of waiting 20s!
        let t_ho = t0 + Duration::from_millis(300);
        let mut min_kbps = u32::MAX;
        for step in 0..16u64 {
            let now = t_ho + Duration::from_millis(step * 50); // 0..750ms
            let act = gcc.on_feedback_with_rates(
                &make_feedback(10 + step as u32, 0.005, Vec::new()),
                now,
                Duration::from_millis(250),
                Some(12_000),
                Some(12_000),
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
        }
        assert!(
            gcc.baseline_rtt_ms() >= 240.0,
            "step-function 30ms->250ms handover must re-anchor baseline_rtt_ms within 500ms, got {:.1}ms",
            gcc.baseline_rtt_ms()
        );
        assert!(
            min_kbps >= 15_000,
            "handover re-anchor must avoid 20s standing-queue collapse: min_kbps={min_kbps}"
        );
    }

    #[test]
    fn gcc_single_group_cellular_drx_spike_filtered_from_overuse() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);
        let mut send_us = 0u32;
        let mut recv_us = 30_000u32;

        // Warm up 12 clean 10ms groups, then inject a single-group 200ms cellular DRX wake spike
        // (`send_delta = 10ms < 20ms`, `recv_delta = 200ms > 150ms`), followed by normal groups.
        let mut min_kbps = u32::MAX;
        for g in 0..40u32 {
            let step_send = 10_000u32;
            let step_recv = if g == 15 { 200_000u32 } else { 10_000u32 };
            send_us = send_us.wrapping_add(step_send);
            recv_us = recv_us.wrapping_add(step_recv);
            let fb = make_feedback(
                g + 1,
                0.0,
                vec![TwccArrivalSample {
                    transport_seq: g + 1,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                }],
            );
            let act = gcc.on_feedback(&fb, t0 + Duration::from_millis(u64::from(g + 1) * 15), rtt);
            assert_ne!(
                gcc.bandwidth_usage(),
                BandwidthUsage::Overusing,
                "single-group 200ms cellular DRX spike at group {g} must not trigger Overusing"
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
        }
        assert!(
            min_kbps >= 20_000,
            "DRX spike must hold bitrate: min={min_kbps}"
        );
    }

    #[test]
    fn gcc_mildly_out_of_order_twcc_samples_merged_without_blind_drop() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(40);
        let mut seq = 1u32;

        // Within each 10ms interval, deliver the later-sent shard (`+2ms`) slightly before the
        // earlier-sent shard (`+0ms`) while simulating a clean flat link: mild 2ms reordering must
        // merge into the burst group cleanly rather than dropping every earlier sample.
        for g in 0..25u32 {
            let base_send = g * 10_000;
            let base_recv = base_send + 20_000;
            let samples = vec![
                TwccArrivalSample {
                    transport_seq: seq + 1,
                    send_ts_us: base_send + 2_000,
                    recv_ts_us: base_recv + 2_000,
                },
                TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: base_send,
                    recv_ts_us: base_recv + 2_500,
                },
            ];
            seq += 2;
            let fb = make_feedback(g + 1, 0.0, samples);
            let _ = gcc.on_feedback(&fb, t0 + Duration::from_millis(u64::from(g + 1) * 10), rtt);
        }
        assert_eq!(gcc.bandwidth_usage(), BandwidthUsage::Normal);
        assert!(
            gcc.trendline_slope().abs() < 0.05,
            "mildly reordered flat-delay samples should keep trendline flat, got {}",
            gcc.trendline_slope()
        );
    }

    #[test]
    fn gcc_zero_loss_transient_rtt_spike_recovers_30_to_60fps_within_3s() {
        // Reproduce live GTA regression (09:42:10–09:44:18):
        // RTT spiked briefly to 311–340ms with lost=0/30 (loss=0.0%), knocking target_fps to 30fps
        // and target_bitrate to 2,000 kbps; once RTT returned to baseline 32–37ms (< 50ms) with
        // loss=0.0%, GCC must recover bitrate and promote 30 -> 60fps briskly within <= 3s.
        let mut gcc = GccController::new(6_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(6_000, 60, t0);

        // Anchor healthy baseline RTT at 32ms.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(32),
            Some(4_500),
            Some(4_500),
        );

        // Drive a brief zero-loss RTT spike to 315–340ms with Overusing delay gradient until
        // GCC knocks down to 30fps / 2,000 kbps (simulating the live GTA spike).
        let mut send_us = 10_000u32;
        let mut recv_us = 42_000u32;
        let mut spike_end = t0;
        let mut seq = 2u32;
        for step in 1..=25u32 {
            spike_end = t0 + Duration::from_millis(u64::from(step) * 80);
            let samples = vec![
                TwccArrivalSample {
                    transport_seq: seq * 2,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                },
                TwccArrivalSample {
                    transport_seq: seq * 2 + 1,
                    send_ts_us: send_us.wrapping_add(15_000),
                    recv_ts_us: recv_us.wrapping_add(30_000),
                },
            ];
            send_us = send_us.wrapping_add(30_000);
            recv_us = recv_us.wrapping_add(60_000);
            seq += 1;
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(seq, 0.0, samples),
                spike_end,
                Duration::from_millis(325),
                Some(2_000),
                Some(2_000),
            );
        }
        assert_eq!(
            gcc.current_action().target_fps,
            60,
            "decoupled Layer-1 must preserve smooth 60fps across a transient zero-loss 325ms RTT spike"
        );
        assert!(
            gcc.current_action().target_bitrate_kbps < 6_000,
            "transient zero-loss 325ms Overusing spike should back off bitrate safely: {:?}",
            gcc.current_action()
        );

        // RTT returns to clean 34ms with loss=0.0% and active motion: Drain clears queue cleanly
        // into Cruise, and MicroProbeController breakthrough lifts rate >= 3,000 kbps at 60fps.
        let mut last = gcc.current_action();
        let mut now = spike_end;
        for step in 1..=10u64 {
            now = spike_end + Duration::from_millis(step * 200);
            let samples = vec![
                TwccArrivalSample {
                    transport_seq: seq * 2,
                    send_ts_us: send_us,
                    recv_ts_us: recv_us,
                },
                TwccArrivalSample {
                    transport_seq: seq * 2 + 1,
                    send_ts_us: send_us.wrapping_add(15_000),
                    recv_ts_us: recv_us.wrapping_add(15_000),
                },
            ];
            send_us = send_us.wrapping_add(30_000);
            recv_us = recv_us.wrapping_add(30_000);
            seq += 1;
            let send_kbps = last.target_bitrate_kbps;
            last = gcc.on_feedback_with_rates(
                &make_feedback(seq, 0.0, samples),
                now,
                Duration::from_millis(34),
                Some(send_kbps),
                Some(send_kbps),
            );
        }
        if gcc.phase() == BbrPhase::Cruise {
            last = gcc.apply_probe_breakthrough(4_000, false, now);
        }
        assert!(
            last.target_fps == 60 && last.target_bitrate_kbps >= 3_000,
            "post-spike clean 34ms WAN must recover >= 3,000 kbps / 60fps: last={last:?}"
        );
    }

    #[test]
    fn gcc_drain_exits_strictly_on_measured_queue_clearance_and_reanchors_live_fifo_rate() {
        let t0 = Instant::now();
        let mut gcc = GccController::new(10_000, 50_000, 60);
        // Anchor baseline RTT at 35ms (like E04 DERP 512 KiB @ 3 Mbps).
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(35),
            Some(9_000),
            Some(9_000),
        );

        // First deep-queue Overusing cut anchors C_hat = 6_000 and enters Drain (0.70x = 4_200).
        gcc.usage = BandwidthUsage::Overusing;
        gcc.trendline_slope = 0.25;
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t0 + Duration::from_millis(300),
            Duration::from_millis(350),
            Some(9_000),
            Some(6_000),
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(6_000));

        // 1. E04 invariant: even 1.0s into Drain (far past legacy 1.5*RTT timer), while standing
        //    queue is still 400ms (> q_clear), Drain MUST NOT exit prematurely into Cruise!
        gcc.usage = BandwidthUsage::Normal;
        gcc.trendline_slope = -0.10;
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(3, 0.0, Vec::new()),
            t0 + Duration::from_millis(1_300),
            Duration::from_millis(435),
            Some(4_200),
            Some(4_200),
        );
        assert_eq!(
            gcc.phase(),
            BbrPhase::Drain,
            "Drain must stay active while standing queue (400ms) has not cleared < q_clear"
        );

        // 2. E21f Attack 3 invariant: while still in Drain with `q > q_thresh && q_dot > 0`,
        //    even if the packet was sent before the previous cut (`sent_at < last_backoff_at`),
        //    live full-FIFO exit service rate `R_deliv = 3_000` MUST immediately re-anchor C_hat!
        let prev_cut = gcc.last_backoff_at().unwrap();
        gcc.usage = BandwidthUsage::Overusing;
        gcc.trendline_slope = 0.30;
        let _ = gcc.on_feedback_with_rates_and_send_epoch(
            &make_feedback(4, 0.0, Vec::new()),
            t0 + Duration::from_millis(1_500),
            Duration::from_millis(900),
            Some(4_200),
            Some(3_000),
            Some(prev_cut - Duration::from_millis(20)),
        );
        assert_eq!(
            gcc.proven_ceiling_kbps(),
            Some(3_000),
            "live full-FIFO exit R_deliv when q > q_thresh && q_dot > 0 must re-anchor C_hat in Drain"
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);

        // 3. Once standing queue clears below q_clear (~10ms -> RTT 40ms, q=5ms), Drain exits cleanly!
        gcc.usage = BandwidthUsage::Normal;
        gcc.trendline_slope = 0.0;
        let after_clear = gcc.on_feedback_with_rates(
            &make_feedback(5, 0.0, Vec::new()),
            t0 + Duration::from_millis(1_900),
            Duration::from_millis(40),
            Some(2_100),
            Some(2_100),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(after_clear.target_bitrate_kbps, 2_820); // 0.94 * 3_000
    }

    #[test]
    fn gcc_blackout_watchdog_freezes_c_hat_and_rejects_stale_flight() {
        let t0 = Instant::now();
        let mut gcc = GccController::new(10_000, 50_000, 60);
        // Anchor C_hat = 9_000 and enter Cruise.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            Duration::from_millis(30),
            Some(11_000),
            Some(9_000),
        );
        let t_cruise = t0 + Duration::from_millis(300);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            Duration::from_millis(30),
            Some(8_400),
            Some(8_400),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(9_000));

        // E08 radio blackout: watchdog fires with severe loss + diluted stale flight (800 kbps).
        // C_hat MUST stay frozen at 9_000 kbps instead of collapsing to 800 kbps!
        let _ = gcc.on_feedback_with_delivery_sample_and_blackout(
            &make_feedback(3, 0.90, Vec::new()),
            t_cruise + Duration::from_millis(400),
            Duration::from_millis(30),
            Some(8_400),
            DeliveryRateSample::MeasuredSaturated(800),
            None,
            None,
            true,
        );
        assert_eq!(
            gcc.proven_ceiling_kbps(),
            Some(9_000),
            "E08 blackout watchdog must freeze C_hat and reject stale flight"
        );
    }

    #[test]
    fn gcc_pacer_queue_delay_prevents_false_app_limited_and_low_rtt_wan_idle_recovers_to_16mbps() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        // With active pacer backlog (`pacer_queue_delay_ms = 12`), low send_kbps (4_000 < 45% * 20k)
        // must NOT be classified app-limited, so a real congested deficit still caps cleanly.
        gcc.set_pacer_queue_delay_ms(12);
        let capped = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.02, Vec::new()),
            t0 + Duration::from_millis(250),
            Duration::from_millis(35),
            Some(4_000),
            Some(3_000),
        );
        assert!(
            capped.target_bitrate_kbps <= 4_500,
            "pacer_queue_delay_ms > 0 must block app_limited exemption, got {capped:?}"
        );

        // Clean < 50ms direct WAN (e.g. Tailscale 28ms, 0% loss) active motion climbs to >= 16 Mbps.
        let mut direct_wan = GccController::new(2_000, 50_000, 60);
        direct_wan.seed_rate(2_000, 30, t0);
        let mut last = direct_wan.current_action();
        for step in 1..=80u32 {
            let active = last.target_bitrate_kbps;
            last = direct_wan.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(28),
                Some(active),
                Some(active),
            );
        }
        assert!(
            last.target_bitrate_kbps >= 16_000 && last.target_fps == 60,
            "clean 28ms 0%-loss direct WAN active motion must climb to >= 16 Mbps / 60fps, got {last:?}"
        );
    }

    #[test]
    fn gcc_cellular_zero_loss_jitter_never_guillotines_app_limited_stream_and_escapes_2mbps_with_single_frame_pacer_drain()
     {
        // Reproduce live 2026-12-26 08:36:47Z moving-cellular GTA sawtooth:
        // Baseline 75ms RTT with a single-tick 117ms cellular jitter bump (+42ms, 0% loss, Normal
        // delay, empty pacer) while encoder is app-limited (send=823k < 45% * 4712k, acked=571k)
        // must NOT guillotine bitrate from 4_712 kbps down to 2_000 kbps.
        let mut gcc = GccController::new(4_712, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(4_712, 30, t0);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(250),
            Duration::from_millis(75),
            Some(924),
            Some(569),
        );
        let after_jitter = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t0 + Duration::from_millis(500),
            Duration::from_millis(117),
            Some(823),
            Some(571),
        );
        assert!(
            after_jitter.target_bitrate_kbps >= 4_500,
            "zero-loss app-limited cellular jitter must not guillotine 4712 -> 2000 kbps, got {after_jitter:?}"
        );

        // Reproduce live 2026-12-26 08:21:20Z 2 Mbps / 30fps recovery deadlock:
        // With 0% loss, flat 95ms RTT, low acked (77 kbps), and a single frame draining in pacer
        // (18ms <= 25ms), GCC must still climb out of 2_000 kbps / 30fps back to >= 6_000 kbps / 60fps.
        let mut stuck = GccController::new(2_000, 50_000, 60);
        stuck.seed_rate(2_000, 30, t0);
        stuck.set_pacer_queue_delay_ms(18);
        let mut recovered = stuck.current_action();
        for step in 1..=35u32 {
            recovered = stuck.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(95),
                Some(120),
                Some(77),
            );
        }
        assert!(
            recovered.target_bitrate_kbps >= 6_000 && recovered.target_fps == 60,
            "zero-loss 2Mbps stream with single-frame pacer drain (18ms) must recover to >= 6Mbps / 60fps, got {recovered:?}"
        );
    }

    #[test]
    fn gcc_cruise_holds_exact_0_94_c_hat_and_probe_hooks_lift_or_hold_cleanly() {
        let rtt = Duration::from_millis(28);
        let t0 = Instant::now();
        let mut gcc = GccController::new(4_500, 50_000, 60);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_000),
            Some(4_500),
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(4_500));

        // Exit Drain into Cruise once queue clears and minimum dwell completes.
        let t_cruise = t0 + Duration::from_millis(120);
        let act = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            rtt,
            Some(3_800),
            Some(3_800),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(act.target_bitrate_kbps, 4_230); // 0.94 * 4_500

        // Static idle preserves exact C_hat = 4_500 with zero creep across 50s.
        for step in 1..=200u32 {
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(step + 2, 0.0, Vec::new()),
                t_cruise + Duration::from_millis(u64::from(step) * 250),
                rtt,
                Some(200),
                Some(200),
            );
        }
        assert_eq!(gcc.proven_ceiling_kbps(), Some(4_500));
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        // WallHit at cascade_step=0 stays in Cruise without video disruption or Drain crash.
        let t_wall = t_cruise + Duration::from_secs(52);
        let wall_act = gcc.apply_probe_wall_hit(Some(4_500), 0, t_wall);
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(wall_act.target_bitrate_kbps, 4_230);

        // Cascading breakthrough lifts C_hat cleanly, and cascade_step>0 WallHit locks discovered wall.
        let bt_act = gcc.apply_probe_breakthrough(5_760, false, t_wall + Duration::from_secs(1));
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(5_760));
        assert_eq!(bt_act.target_bitrate_kbps, 5_414);

        let _ = gcc.apply_probe_wall_hit(Some(12_000), 2, t_wall + Duration::from_secs(2));
        assert!(
            gcc.proven_ceiling_kbps().is_some_and(|c| c >= 11_500),
            "mid-cascade WallHit at 12 Mbps must lock discovered ceiling cleanly, got {:?}",
            gcc.proven_ceiling_kbps()
        );
    }

    #[test]
    fn gcc_wan_false_120fps_immunity_against_13ms_dip_and_post_congestion_burst() {
        let t0 = Instant::now();
        let mut gcc = GccController::new(10_500, 50_000, 120);
        gcc.seed_rate(9_500, 60, t0);

        // 1. Live 05:08:02 replay: mobile 5G hits a single 13ms RTT dip with acked=6685k.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(250),
            Duration::from_millis(26),
            Some(6_600),
            Some(6_685),
        );
        let dip_act = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t0 + Duration::from_millis(500),
            Duration::from_millis(13),
            Some(6_672),
            Some(6_685),
        );
        assert_eq!(
            dip_act.target_fps, 60,
            "single 13ms mobile RTT dip at 6.7M acked must NEVER flip to 120fps, got {dip_act:?}"
        );

        // 2. Live 05:10:25 replay: 671ms congestion stall followed by single-tick 13857k burst flush.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(3, 0.006, Vec::new()),
            t0 + Duration::from_millis(1_000),
            Duration::from_millis(671),
            Some(2_275),
            Some(4_395),
        );
        let flush_act = gcc.on_feedback_with_rates(
            &make_feedback(4, 0.0, Vec::new()),
            t0 + Duration::from_millis(1_250),
            Duration::from_millis(39),
            Some(2_307),
            Some(13_857),
        );
        assert_eq!(
            flush_act.target_fps, 60,
            "single-tick post-671ms flush burst (acked=13857k) must NEVER flip to 120fps, got {flush_act:?}"
        );

        // 3. Stale cached post-stall acked (13857k) persisting across 5s of low-send traffic
        //    (send=2300k < 8000k) MUST NEVER falsely flip mobile WAN to 120fps!
        let mut cached_flush = GccController::new(12_000, 50_000, 120);
        cached_flush.seed_rate(12_000, 60, t0);
        for step in 1..=24u32 {
            let now = t0 + Duration::from_millis(u64::from(step) * 250);
            let act = cached_flush.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                now,
                Duration::from_millis(24),
                Some(2_300),
                Some(13_857),
            );
            assert_eq!(
                act.target_fps, 60,
                "low-send stream with stale cached 13.8M acked must NEVER flip to 120fps at step {step}"
            );
        }

        // 4. Sustained clean 5G (>= 11 Mbps wire, >= 10 Mbps acked, >= 8 Mbps send, 0% loss,
        //    steady 22ms RTT) promotes smoothly to 120fps ONLY after >= 3.0s dwell.
        let mut clean_wan = GccController::new(12_000, 50_000, 120);
        clean_wan.seed_rate(12_000, 60, t0);
        let mut promoted_at_ms = None;
        for step in 1..=25u32 {
            let now = t0 + Duration::from_millis(u64::from(step) * 250);
            let act = clean_wan.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                now,
                Duration::from_millis(22),
                Some(11_500),
                Some(11_200),
            );
            if act.target_fps == 120 && promoted_at_ms.is_none() {
                promoted_at_ms = Some(step * 250);
            }
        }
        assert!(
            promoted_at_ms.is_some_and(|ms| ms >= 3_000),
            "sustained clean 5G must require >= 3s dwell before 120fps promotion, got {promoted_at_ms:?}ms"
        );

        // 4. Clean LAN (1.5ms RTT, 0 jitter) promotes to 120fps immediately with zero dwell tax.
        let mut lan = GccController::new(20_000, 50_000, 120);
        lan.seed_rate(20_000, 60, t0);
        let lan_act = lan.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(250),
            Duration::from_millis(2),
            Some(15_000),
            Some(15_000),
        );
        assert_eq!(
            lan_act.target_fps, 120,
            "clean 2ms LAN must promote to 120fps immediately, got {lan_act:?}"
        );
    }

    #[test]
    fn proven_cruise_900ms_rtt_glitch_drains_without_corrupting_ceiling() {
        let t0 = Instant::now();
        let mut gcc = GccController::new(4_500, 50_000, 60);
        // Anchor proven ceiling at 4_400 kbps on a 35ms path and enter Cruise.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            Duration::from_millis(35),
            Some(6_000),
            Some(4_400),
        );
        let t_cruise = t0 + Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            Duration::from_millis(35),
            Some(3_800),
            Some(3_800),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(4_400));

        // Sudden 900ms RTT stall glitch dilutes acked down to 1_800k and trips standing_queue:
        // must drain cleanly at 0.78x WITHOUT overwriting proven 4_400k ceiling with 1_800k!
        for step in 1..=3u32 {
            let now = t_cruise + Duration::from_millis(u64::from(step) * 250);
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(2 + step, 0.0, Vec::new()),
                now,
                Duration::from_millis(900),
                Some(3_800),
                Some(1_800),
            );
        }
        assert_eq!(
            gcc.proven_ceiling_kbps(),
            Some(4_400),
            "900ms Cruise RTT glitch must preserve proven 4400k ceiling instead of latching diluted 1800k"
        );
    }

    #[test]
    fn sustained_cruise_deep_collapse_anchors_true_bottleneck() {
        let t0 = Instant::now();
        // Sustained >700ms RTT collapse in Cruise with severe delivery deficit MUST break out of
        // proven_cruise_rtt_glitch and anchor the true lower ceiling with zero 70% historical floor!
        let mut gcc = GccController::new(10_000, 50_000, 60);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            Duration::from_millis(30),
            Some(12_000),
            Some(10_000),
        );
        let t_cruise = t0 + Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            Duration::from_millis(30),
            Some(9_400),
            Some(9_400),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(10_000));

        // First 2 ticks (500ms < 1.8s) at 900ms RTT: brief glitch protected.
        for step in 1..=2u32 {
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(2 + step, 0.0, Vec::new()),
                t_cruise + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(900),
                Some(9_400),
                Some(2_200),
            );
        }
        assert_eq!(
            gcc.proven_ceiling_kbps(),
            Some(10_000),
            "brief <1.8s 900ms RTT glitch must still preserve proven ceiling"
        );

        // Once RTT swells past >= 1250ms (t = +1250ms, 1300ms RTT, acked=2200k), must bypass
        // RTT-swollen backoff_cooldown and anchor ceiling immediately at ~2200k!
        for step in 3..=6u32 {
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(2 + step, 0.0, Vec::new()),
                t_cruise + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(1_300),
                Some(7_400),
                Some(2_200),
            );
        }
        assert!(
            gcc.proven_ceiling_kbps().is_some_and(|c| c <= 2_600),
            "sustained deep-buffer collapse must anchor ceiling near 2200k, got {:?}",
            gcc.proven_ceiling_kbps()
        );
    }
}
