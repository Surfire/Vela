//! TWCC-lite Delay-Gradient Trendline ABR 3.0 controller (`gcc.rs`).
//!
//! Implements a WebRTC-style Google Congestion Control (GCC) delay-gradient estimator:
//! - `5ms` send-time burst grouping with 32-bit microsecond wraparound handling and outlier guard.
//! - Exponentially smoothed accumulated delay (`alpha = 0.9`) over a 20-point sliding OLS window.
//! - Adaptive overuse threshold `gamma` (`12.5` initial, `k_up = 0.0087`, `k_down = 0.039`, `[6.0, 60.0]`).
//! - Sustained overuse gating (`>= 95ms` + non-decreasing trend) for 5G radio spike immunity while
//!   detecting true queue buildup before packets drop.
//! - Soft AIMD rate control (`0.85x` once per RTT cooldown on overuse; wireless `0.5%..3%` random
//!   loss tolerance since FEC heals it when delay gradient is flat; loss backoff only above `8%`).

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

/// Four-state BBR-Media congestion phase replacing legacy 20-boolean AIMD sawtooth patches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BbrPhase {
    /// Discovering bottleneck capacity when no proven ceiling exists.
    Startup,
    /// Steady-state cruising safely below proven `ceiling_kbps` (gain = 1.0, zero sawtooth ramp).
    Cruise,
    /// Short, bounded `+15%` probe to detect bandwidth step-ups (e.g. cross-traffic exit / 5G recovery).
    ProbeUp,
    /// Post-congestion queue drain (`0.85x` pacing gain for `~1.5 RTT`) before entering `Cruise`.
    Drain,
}

const BBR_PROBE_INTERVAL_INITIAL: Duration = Duration::from_secs(4);
const BBR_PROBE_INTERVAL_MAX: Duration = Duration::from_secs(10);
/// Maximum probe interval (`60s`) when repeatedly hitting the exact same cellular/policer hard
/// loss wall within [`BBR_LOSS_WALL_TTL`], preventing `ProbeUp` from re-crashing every ~20s.
const BBR_LOSS_WALL_PROBE_INTERVAL_MAX: Duration = Duration::from_secs(60);
/// Wall-clock memory TTL (`150s` = 2.5 min) for a hard congestion/loss wall before automatically
/// expiring (also cleared immediately on path roam, step-function handover, or clean breakthrough).
const BBR_LOSS_WALL_TTL: Duration = Duration::from_secs(150);
/// Debounce window (`3s`) preventing multi-tick loss reports from the SAME crash event from
/// double-incrementing `loss_wall_hits`.
const BBR_LOSS_WALL_REHIT_DEBOUNCE: Duration = Duration::from_secs(3);
/// Probe multiplier (`1.16x`, matching `BBR_PROBE_UP_FACTOR` so `rate_control`'s ~4.5% framing +
/// audio reserve can still cross `BBR_BREAKTHROUGH_RATIO = 1.06x` on genuine step-ups like
/// `E09`/`E16`), while strictly forbidding chained `+18%/+28%` leaps past a remembered loss wall.
const BBR_LOSS_WALL_PROBE_FACTOR: f64 = BBR_PROBE_UP_FACTOR;
/// Minimum/maximum ratio bounds applied to the remembered crashing wire target (`loss_wall_cap`)
/// relative to confirmed `loss_wall_acked_kbps`.
const BBR_LOSS_WALL_MIN_CAP_RATIO: f64 = 1.16;
const BBR_LOSS_WALL_MAX_CAP_RATIO: f64 = 1.20;
const BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL: Duration = Duration::from_secs(15);
const BBR_UNCONTESTED_NUDGE_COOLDOWN_MAX: Duration = Duration::from_secs(120);
const BBR_UNCONTESTED_NUDGE_FACTOR: f64 = 1.15;
const BBR_UNCONTESTED_NUDGE_MIN_SEND_KBPS: u32 = 1_200;
/// Maximum ceiling-to-proven-acked ratio (`1.75x`) permitted for uncontested nudges when
/// traffic is well below the last congestion-proven bottleneck (e.g. a light `2.4 Mbps` scene
/// cruising under a finite `4.5 Mbps` policer).
const BBR_UNCONTESTED_NUDGE_MAX_ACKED_RATIO: f64 = 1.75;
/// Higher bounded ceiling-to-acked ratio (`2.25x`) permitted ONLY when traffic is cleanly hugging
/// or has empirically disproven the last congestion-proven bottleneck (e.g. DRS-downscaled
/// `1920x886` @ `4.8 Mbps` needing `> 10 Mbps` to bridge the `1.83x` pixel jump back to native
/// `2600x1200` at `52 mBPP`), still gated by `15s -> 30s -> 60s -> 120s` penalty backoff on any wall hit.
const BBR_UNCONTESTED_NUDGE_HUGGING_MAX_ACKED_RATIO: f64 = 2.25;
/// Sustained clean delivery ratio (`>= 1.18x`) above the last congestion-proven bottleneck that
/// empirically disproves an obsolete ceiling (e.g. after a `3.5 Mbps` dip recovers to `12 Mbps`
/// and DRS steps `1600 -> 1920`, delivering `4.8 Mbps` cleanly with 0% loss and flat queue).
const BBR_BOTTLENECK_DISPROVEN_RATIO: f64 = 1.18;
/// Consecutive clean feedback ticks (`>= 2`) required above `BBR_BOTTLENECK_DISPROVEN_RATIO`
/// before clearing an obsolete bottleneck ceiling (immune to single-tick TWCC burst spikes).
const BBR_BOTTLENECK_DISPROVEN_TICKS: u8 = 2;
/// Penalty window (`25s > SmoothMotion DRS upscale hold 15s + convergence lag`) so any DRS upscale
/// triggered by a speculative nudge that hits a finite policer wall properly doubles
/// `uncontested_nudge_cooldown`.
const BBR_UNCONTESTED_NUDGE_PENALTY_WINDOW: Duration = Duration::from_secs(25);
/// Maximum duration (`1.8s`) a sudden `> 700ms` RTT stall in `Cruise` is treated as a transient
/// radio glitch (covering 1.5s cellular handover/paging spikes like `E01`), provided RTT stays
/// below [`GCC_CRUISE_RTT_COLLAPSE_MS`] (`1,250ms`). Sustaining `> 700ms` past `1.8s` OR
/// climbing past `1,250ms` with delivery collapse proves a real deep-buffer bottleneck collapse.
const GCC_CRUISE_RTT_GLITCH_MAX_DURATION: Duration = Duration::from_millis(1_800);
const GCC_CRUISE_RTT_COLLAPSE_MS: u64 = 1_250;
const GCC_WAN_HIGH_FPS_DWELL: Duration = Duration::from_secs(3);
const GCC_LAN_MAX_BASELINE_RTT_MS: f64 = 8.0;
const GCC_LAN_MAX_JITTER_MS: f64 = 3.0;
const GCC_LAN_MAX_CURRENT_RTT_MS: f64 = 12.0;
const GCC_WAN_HIGH_FPS_MIN_SEND_KBPS: u32 = 8_000;
const BBR_BTL_BW_WINDOW: Duration = Duration::from_secs(10);
const BBR_CRUISE_HEADROOM: f64 = 0.94;
const BBR_DRAIN_FACTOR: f64 = GCC_BACKOFF_FACTOR;
const BBR_PROBE_UP_FACTOR: f64 = 1.16;
const BBR_BREAKTHROUGH_RATIO: f64 = 1.06;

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
    handover_candidate_since: Option<Instant>,
    handover_min_rtt_ms: f64,
    handover_max_rtt_ms: f64,
    // 4-state BBR-Media wire-budget estimator state
    phase: BbrPhase,
    in_startup: bool,
    observed_loss_rate: f64,
    last_acked_receive_kbps: Option<u32>,
    btl_bw_window: VecDeque<(Instant, u32)>,
    ceiling_kbps: Option<u32>,
    /// Last bottleneck delivery rate anchored by a real congestion event (policer loss / queue /
    /// ProbeUp wall hit), never overwritten by speculative uncontested nudges.
    proven_bottleneck_kbps: Option<u32>,
    /// Consecutive clean feedback ticks delivering `>= 1.18x * proven_bottleneck_kbps`.
    bottleneck_disproven_ticks: u8,
    /// `Some(entry_acked_kbps)` during post-disproven-bottleneck `Startup` so DRS-downscaled
    /// streams can bridge `1.83x` spatial rung jumps (`2.25x` clean-delivery cap) without
    /// changing cold-start Startup; automatically clears back to standard `1.50x` Startup as soon
    /// as `acked` grows `>= 1.35x` above `entry_acked_kbps` (confirming DRS already upscaled).
    bottleneck_disproven_entry_acked_kbps: Option<u32>,
    probe_interval: Duration,
    phase_until: Option<Instant>,
    next_probe_at: Option<Instant>,
    probe_baseline_ceiling_kbps: u32,
    probe_baseline_acked_kbps: u32,
    probe_peak_acked_kbps: u32,
    consecutive_probe_breakthroughs: u8,
    pacing_gain: f64,
    last_backoff_at: Option<Instant>,
    last_real_congestion_backoff_at: Option<Instant>,
    last_probe_wall_hit_at: Option<Instant>,
    last_increase_at: Option<Instant>,
    last_acked_anchor_cut_at: Option<Instant>,
    severe_loss_since: Option<Instant>,
    burst_warmup_until: Option<Instant>,
    was_app_limited: bool,
    post_warmup_hold_pending: bool,
    pacer_queue_delay_ms: u32,
    uncontested_nudge_cooldown: Duration,
    last_uncontested_nudge_at: Option<Instant>,
    /// Ceiling/target that triggered a finite policer wall hit after a speculative nudge or
    /// disproven-bottleneck probe; prevents post-crash recovery `delivered_more` below this rate
    /// from prematurely resetting `uncontested_nudge_cooldown` back to `15s`.
    last_failed_nudge_ceiling_kbps: Option<u32>,
    /// Recent hard loss-wall memory (expires after `BBR_LOSS_WALL_TTL` or on path roam/handover
    /// or clean breakthrough above the wall): tracks confirmed delivery ceiling, crashing wire
    /// target cap, timestamp, and repeated hit count so `ProbeUp` never repeatedly slams into the
    /// same cellular wall every ~20s.
    loss_wall_acked_kbps: Option<u32>,
    loss_wall_attempted_kbps: Option<u32>,
    loss_wall_at: Option<Instant>,
    loss_wall_hits: u8,
    /// Tracks how long `rtt > 700ms` has persisted so transient `< 850ms` radio stalls in `Cruise`
    /// don't corrupt `ceiling_kbps`, while real deep-buffer collapses anchor immediately.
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
            handover_candidate_since: None,
            handover_min_rtt_ms: 0.0,
            handover_max_rtt_ms: 0.0,
            phase: BbrPhase::Startup,
            in_startup: true,
            observed_loss_rate: 0.0,
            last_acked_receive_kbps: None,
            btl_bw_window: VecDeque::with_capacity(128),
            ceiling_kbps: None,
            proven_bottleneck_kbps: None,
            bottleneck_disproven_ticks: 0,
            bottleneck_disproven_entry_acked_kbps: None,
            probe_interval: BBR_PROBE_INTERVAL_INITIAL,
            phase_until: None,
            next_probe_at: None,
            probe_baseline_ceiling_kbps: 0,
            probe_baseline_acked_kbps: 0,
            probe_peak_acked_kbps: 0,
            consecutive_probe_breakthroughs: 0,
            pacing_gain: 1.00,
            last_backoff_at: None,
            last_real_congestion_backoff_at: None,
            last_probe_wall_hit_at: None,
            last_increase_at: None,
            last_acked_anchor_cut_at: None,
            severe_loss_since: None,
            burst_warmup_until: None,
            was_app_limited: false,
            post_warmup_hold_pending: false,
            pacer_queue_delay_ms: 0,
            uncontested_nudge_cooldown: BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL,
            last_uncontested_nudge_at: None,
            last_failed_nudge_ceiling_kbps: None,
            loss_wall_acked_kbps: None,
            loss_wall_attempted_kbps: None,
            loss_wall_at: None,
            loss_wall_hits: 0,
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

    /// Updates live pacer queued wire delay so active bursts draining through `FramePacer`
    /// (`pacer_queue_delay_ms > 0`) are never misclassified as `app_limited`.
    pub fn set_pacer_queue_delay_ms(&mut self, delay_ms: u32) {
        self.pacer_queue_delay_ms = delay_ms;
    }

    pub fn pacer_queue_delay_ms(&self) -> u32 {
        self.pacer_queue_delay_ms
    }

    pub fn had_recent_real_congestion(&self, now: Instant) -> bool {
        self.last_real_congestion_backoff_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(10))
    }

    /// Arms burst warmup (`max(600ms, 2 * rtt)`) on `StreamPerFrame -> VelaRtc` entry when
    /// `current_kbps > 3_200` so high-RTT paths also get full `2 * rtt` protection.
    pub fn arm_burst_warmup(&mut self, now: Instant, rtt: Duration) {
        if self.current_kbps > 3_200 {
            let warmup = rtt.saturating_mul(2).max(Duration::from_millis(600));
            self.burst_warmup_until = Some(now + warmup);
            self.post_warmup_hold_pending = true;
        }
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
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.proven_bottleneck_kbps = None;
        self.bottleneck_disproven_ticks = 0;
        self.bottleneck_disproven_entry_acked_kbps = None;
        self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
        self.phase_until = None;
        self.next_probe_at = None;
        self.probe_baseline_ceiling_kbps = 0;
        self.probe_baseline_acked_kbps = 0;
        self.probe_peak_acked_kbps = 0;
        self.consecutive_probe_breakthroughs = 0;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_probe_wall_hit_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.burst_warmup_until = if self.current_kbps > 3_200 {
            Some(now + Duration::from_millis(600))
        } else {
            None
        };
        self.was_app_limited = false;
        self.post_warmup_hold_pending = self.burst_warmup_until.is_some();
        self.pacer_queue_delay_ms = 0;
        self.uncontested_nudge_cooldown = BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL;
        self.last_uncontested_nudge_at = None;
        self.last_failed_nudge_ceiling_kbps = None;
        self.clear_loss_wall();
        self.high_rtt_glitch_since = None;
        self.high_fps_eligible_since = None;
    }

    /// Clears trendline, RTT, warmup, and deficit history on `VelaRtc -> StreamPerFrame` exit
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
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.proven_bottleneck_kbps = None;
        self.bottleneck_disproven_ticks = 0;
        self.bottleneck_disproven_entry_acked_kbps = None;
        self.phase = BbrPhase::Startup;
        self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
        self.phase_until = None;
        self.next_probe_at = None;
        self.probe_baseline_ceiling_kbps = 0;
        self.probe_baseline_acked_kbps = 0;
        self.probe_peak_acked_kbps = 0;
        self.consecutive_probe_breakthroughs = 0;
        self.pacing_gain = 1.00;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_probe_wall_hit_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.burst_warmup_until = None;
        self.was_app_limited = false;
        self.post_warmup_hold_pending = false;
        self.pacer_queue_delay_ms = 0;
        self.uncontested_nudge_cooldown = BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL;
        self.last_uncontested_nudge_at = None;
        self.last_failed_nudge_ceiling_kbps = None;
        self.clear_loss_wall();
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
        // On WAN/cellular paths at 0% loss:
        // - Flat-slope cellular jitter bumps & periodic 50ms 5G radio scheduling spikes require
        //   sustained dwell (`>= 350ms` flat or `>= 180ms` with strong positive trend > 4.0)
        //   so a single 50ms 5G spike NEVER latches a fake bottleneck ceiling, while genuine
        //   deep-buffer DERP queues drain cleanly below 35ms.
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

        self.update_aimd(
            now,
            rtt,
            loss_rate,
            actual_send_kbps,
            active_acked_kbps,
            sample_is_app_limited,
            last_acked_packet_sent_at,
            standing_queue_ms,
            standing_queue_hold_ms,
            sustained_standing_queue,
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
                        self.clear_loss_wall();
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
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.phase = BbrPhase::Startup;
        self.in_startup = true;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.btl_bw_window.clear();
        self.ceiling_kbps = None;
        self.proven_bottleneck_kbps = None;
        self.bottleneck_disproven_ticks = 0;
        self.bottleneck_disproven_entry_acked_kbps = None;
        self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
        self.phase_until = None;
        self.next_probe_at = None;
        self.probe_baseline_ceiling_kbps = 0;
        self.probe_baseline_acked_kbps = 0;
        self.probe_peak_acked_kbps = 0;
        self.consecutive_probe_breakthroughs = 0;
        self.pacing_gain = 1.00;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_probe_wall_hit_at = None;
        self.last_increase_at = Some(now);
        self.last_acked_anchor_cut_at = None;
        self.severe_loss_since = None;
        self.burst_warmup_until = None;
        self.was_app_limited = false;
        self.post_warmup_hold_pending = false;
        self.pacer_queue_delay_ms = 0;
        self.uncontested_nudge_cooldown = BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL;
        self.last_uncontested_nudge_at = None;
        self.last_failed_nudge_ceiling_kbps = None;
        self.clear_loss_wall();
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

    fn clear_loss_wall(&mut self) {
        self.loss_wall_acked_kbps = None;
        self.loss_wall_attempted_kbps = None;
        self.loss_wall_at = None;
        self.loss_wall_hits = 0;
    }

    fn expire_stale_loss_wall(&mut self, now: Instant) {
        if self
            .loss_wall_at
            .is_some_and(|t| now.saturating_duration_since(t) >= BBR_LOSS_WALL_TTL)
        {
            self.clear_loss_wall();
            self.probe_interval = self.probe_interval.min(BBR_PROBE_INTERVAL_MAX);
        }
    }

    fn active_loss_wall(&self, now: Instant) -> Option<(u32, u32, u8)> {
        let at = self.loss_wall_at?;
        if now.saturating_duration_since(at) >= BBR_LOSS_WALL_TTL {
            return None;
        }
        let acked = self.loss_wall_acked_kbps?;
        let cap = self
            .loss_wall_attempted_kbps
            .unwrap_or_else(|| ((f64::from(acked)) * BBR_LOSS_WALL_PROBE_FACTOR).round() as u32);
        Some((acked, cap, self.loss_wall_hits))
    }

    fn record_loss_wall(
        &mut self,
        now: Instant,
        wall_acked_kbps: u32,
        attempted_kbps: u32,
        from_probe_up: bool,
        hard_loss: bool,
    ) {
        let wall_acked = wall_acked_kbps.clamp(self.min_kbps, self.max_kbps);
        let min_cap = ((f64::from(wall_acked)) * BBR_LOSS_WALL_MIN_CAP_RATIO).round() as u32;
        let max_cap = ((f64::from(wall_acked)) * BBR_LOSS_WALL_MAX_CAP_RATIO).round() as u32;
        let candidate_cap = attempted_kbps
            .clamp(min_cap, max_cap)
            .clamp(self.min_kbps, self.max_kbps);

        let same_wall = self.loss_wall_acked_kbps.is_some_and(|prev_acked| {
            let lo = ((f64::from(prev_acked)) * 0.80).round() as u32;
            let hi = ((f64::from(prev_acked)) * 1.20).round() as u32;
            (lo..=hi).contains(&wall_acked)
        }) && self
            .loss_wall_at
            .is_some_and(|t| now.saturating_duration_since(t) < BBR_LOSS_WALL_TTL);

        if same_wall {
            let distinct_hit = self
                .loss_wall_at
                .is_none_or(|t| now.saturating_duration_since(t) >= BBR_LOSS_WALL_REHIT_DEBOUNCE);
            if distinct_hit {
                self.loss_wall_hits = self.loss_wall_hits.saturating_add(1).min(6);
            }
            if let Some(prev_acked) = self.loss_wall_acked_kbps {
                self.loss_wall_acked_kbps = Some(
                    ((f64::from(prev_acked) * 0.60) + (f64::from(wall_acked) * 0.40))
                        .round()
                        .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                        as u32,
                );
            }
            let updated_wall = self.loss_wall_acked_kbps.unwrap_or(wall_acked);
            let floor_cap =
                ((f64::from(updated_wall)) * BBR_LOSS_WALL_MIN_CAP_RATIO).round() as u32;
            self.loss_wall_attempted_kbps = Some(
                self.loss_wall_attempted_kbps
                    .map_or(candidate_cap, |prev| prev.min(candidate_cap))
                    .max(floor_cap)
                    .clamp(self.min_kbps, self.max_kbps),
            );
            self.loss_wall_at = Some(now);
        } else {
            self.loss_wall_acked_kbps = Some(wall_acked);
            self.loss_wall_attempted_kbps = Some(candidate_cap);
            self.loss_wall_at = Some(now);
            self.loss_wall_hits = 1;
            // New capacity regime (e.g. 20M -> 3.5M step-down): never inherit a 32-60s backoff
            // from an unrelated prior wall!
            self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
        }

        if from_probe_up {
            self.last_probe_wall_hit_at = Some(now);
            if self.loss_wall_hits >= 2 {
                let min_backoff = if hard_loss {
                    Duration::from_secs(16)
                } else {
                    Duration::from_secs(12)
                };
                self.probe_interval = self
                    .probe_interval
                    .saturating_mul(2)
                    .max(min_backoff)
                    .min(BBR_LOSS_WALL_PROBE_INTERVAL_MAX);
            } else if hard_loss {
                self.probe_interval = self
                    .probe_interval
                    .saturating_mul(2)
                    .max(Duration::from_secs(8))
                    .min(BBR_PROBE_INTERVAL_MAX);
            } else {
                self.probe_interval =
                    (self.probe_interval.saturating_mul(2)).min(BBR_PROBE_INTERVAL_MAX);
            }
        }
    }

    /// Clean 4-state BBR-Media wire-budget estimator (`Startup / Cruise / ProbeUp / Drain`):
    /// - Separates physical congestion (delay overuse OR policer delivery-rate saturation
    ///   `acked < 0.85 * send`) from unconstrained wireless random/burst loss (`acked >= 0.85 * send`).
    /// - Remembers proven `ceiling_kbps` across static idle (never inflating blindly to 16 Mbps
    ///   into a 4.5 Mbps wall, and never deadlocking 50 Mbps fiber when motion resumes).
    /// - Eliminates 200ms AIMD sawtooth crashes by cruising at `0.94 * ceiling` (`gain = 1.0`)
    ///   with exponential-backoff bounded `+15%` probes (`3s -> 6s -> 8s`) that break the ceiling
    ///   immediately when `acked` actually grows (`>= 1.07 * ceiling`).
    #[allow(clippy::too_many_arguments)]
    fn update_aimd(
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
        sustained_standing_queue: bool,
    ) {
        self.expire_stale_loss_wall(now);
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
                let lifted = acked.clamp(self.min_kbps, self.max_kbps);
                self.ceiling_kbps = Some(lifted);
                if self.proven_bottleneck_kbps.is_some_and(|p| lifted > p) {
                    self.proven_bottleneck_kbps = Some(lifted);
                }
            }
        }
        // Only non-AppLimited (MeasuredSaturated) samples may anchor downward cuts or trigger
        // delivery-deficit congestion checks.
        let saturated_acked_kbps = if sample_is_app_limited {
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

        // Detect idle/app-limited -> active burst wake transition and auto-arm burst warmup so
        // the 500ms sliding `acked_receive_kbps` window is not guillotined by diluted silence.
        // During `ProbeUp`, compare against `probe_baseline_ceiling_kbps` (at `< 35%`, i.e., true
        // static desktop idle) rather than `< 52%` of the newly bumped `1.16x` target so active
        // video isn't falsely aborted 250ms into a 600ms probe before the encoder ramps!
        let app_limited_ref_kbps = if self.phase == BbrPhase::ProbeUp {
            self.probe_baseline_ceiling_kbps.max(self.min_kbps)
        } else {
            self.current_kbps
        };
        let app_limited_pct: u64 = if self.phase == BbrPhase::ProbeUp
            || (self.phase == BbrPhase::Startup
                && self.bottleneck_disproven_entry_acked_kbps.is_some())
        {
            35
        } else {
            52
        };
        let send_is_app_limited = sample_is_app_limited
            || (self.pacer_queue_delay_ms <= 10
                && !(self.usage == BandwidthUsage::Overusing && standing_queue_ms >= 50.0)
                && actual_send_kbps.is_some_and(|send| {
                    u64::from(send) * 100 < u64::from(app_limited_ref_kbps) * app_limited_pct
                }));
        if self.was_app_limited
            && !send_is_app_limited
            && self.ceiling_kbps.is_none()
            && self.current_kbps > 3_200
        {
            let warmup = rtt.saturating_mul(2).max(Duration::from_millis(600));
            self.burst_warmup_until = Some(now + warmup);
            self.post_warmup_hold_pending = true;
        }
        let in_burst_warmup = self.burst_warmup_until.is_some_and(|u| now < u);

        // 1. Physical congestion vs unconstrained wireless loss classification:
        //    - `delay_congested`: Trendline overuse OR sustained standing queue buildup.
        //    - `delivery_deficit`: receiver delivered < 85% of what wire actually sent (`send > 400k`).
        //    - `policer_loss`: loss > 2.5% paired with delivery deficit (saturation), OR severe
        //      loss > 8% (`GCC_SEVERE_LOSS_THRESHOLD`). Uncongested 1-3% wireless loss
        //      (`acked >= 0.85 * send`, flat delay) is NOT classified as congestion — 0-RTT FEC
        //      heals it without collapsing rate!
        let delivery_deficit = !in_burst_warmup
            && actual_send_kbps.is_some_and(|send| {
                send >= 400
                    && saturated_acked_kbps
                        .is_some_and(|acked| u64::from(acked) * 100 < u64::from(send) * 85)
            });
        // Ignore phantom zero-loss, low-queue, zero-deficit TWCC `Overusing` ripples in `Cruise`
        // (e.g. a single 25 KB VBV frame serializing in ~13ms at 15 Mbps with 0% loss and 100%
        // delivery) so `Cruise` NEVER ratchets `ceiling_kbps` downward by -3%/s or masks a
        // subsequent step-function handover! Genuine deep-buffer queues still trip
        // `sustained_standing_queue` or exceed `max(hold, 25ms)` / show `delivery_deficit`.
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
        // Track whether severe loss (> 8%) is genuinely sustained (`>= max(250ms, rtt)`) vs a
        // single-tick wireless burst or post-blackout window tail.
        let sustained_severe_loss = if loss_rate > GCC_SEVERE_LOSS_THRESHOLD {
            let since = *self.severe_loss_since.get_or_insert(now);
            now.saturating_duration_since(since) >= rtt.max(Duration::from_millis(250))
        } else {
            self.severe_loss_since = None;
            false
        };
        let policer_loss = !in_handover_dwell
            && ((loss_rate > 0.025 && delivery_deficit)
                || (loss_rate > GCC_SEVERE_LOSS_THRESHOLD
                    && (actual_send_kbps.is_none()
                        || acked_receive_kbps.is_none()
                        || delivery_deficit
                        || standing_queue_ms >= standing_queue_hold_ms
                        || sustained_severe_loss))
                || loss_rate >= 0.15);
        let is_blackout_anomaly = rtt > Duration::from_millis(700)
            || loss_rate > 0.45
            || acked_receive_kbps.is_some_and(|a| a < 350);
        let congested = delay_congested || policer_loss;

        // 2. Application-limited (static desktop / menu):
        //    Never slash to idle `acked`, never clear a proven `ceiling_kbps`, and never blindly
        //    inflate into an unknown ceiling in silence.
        let is_app_limited = send_is_app_limited && !congested;
        self.was_app_limited = is_app_limited;

        // 3. Universal Congestion Handler (active from any phase).
        if congested {
            // If we already backed off via an acked-anchored cut and delay is clear, hold for
            // `2 * rtt` while pre-cut loss ages out of the receiver's 1s/512-packet feedback window.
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
            // When no ceiling has been anchored yet (prior cut was a blind `acked == None` guess)
            // and active Overusing + delivery_deficit now reports a real bottleneck delivery rate
            // far below `current_kbps`, anchor `ceiling_kbps` immediately instead of stalling 2*RTT
            // while a deep DERP buffer fills to 1,200ms!
            let first_ceiling_anchor = self.ceiling_kbps.is_none()
                && self.usage == BandwidthUsage::Overusing
                && delivery_deficit
                && !send_is_app_limited
                && acked_receive_kbps.is_some_and(|bw| {
                    bw >= 600 && u64::from(bw) * 100 < u64::from(self.current_kbps) * 80
                });
            // When a transient `> 700ms` Cruise glitch cut (`0.78x`) failed to clear the queue
            // and either `rtt > 700ms` persists past `1.8s` OR RTT swells past `1,250ms` with a
            // severe delivery collapse (`acked < 0.60 * current_kbps`), bypass the RTT-sized
            // `backoff_cooldown` (which itself swells to 2-3s as the buffer fills!) and anchor
            // the true bottleneck immediately.
            let sustained_high_rtt_collapse = self.high_rtt_glitch_since.is_some_and(|since| {
                now.saturating_duration_since(since) >= GCC_CRUISE_RTT_GLITCH_MAX_DURATION
                    || (rtt >= Duration::from_millis(GCC_CRUISE_RTT_COLLAPSE_MS)
                        && now.saturating_duration_since(since) >= Duration::from_millis(400))
            });
            let sustained_collapse_anchor = sustained_high_rtt_collapse
                && delivery_deficit
                && !send_is_app_limited
                && acked_receive_kbps.is_some_and(|bw| {
                    bw >= 600 && u64::from(bw) * 100 < u64::from(self.current_kbps) * 60
                });
            let cooldown_ok = first_ceiling_anchor
                || sustained_collapse_anchor
                || (!stale_pre_cut
                    && self
                        .last_backoff_at
                        .is_none_or(|t| now.saturating_duration_since(t) >= backoff_cooldown));

            if cooldown_ok {
                let disproven_probe_active = self.bottleneck_disproven_entry_acked_kbps.is_some();
                let attempted_ceiling_before_cut = self
                    .ceiling_kbps
                    .unwrap_or(self.current_kbps)
                    .max(self.current_kbps);
                self.in_startup = false;
                self.bottleneck_disproven_ticks = 0;
                self.bottleneck_disproven_entry_acked_kbps = None;
                self.last_backoff_at = Some(now);
                self.last_increase_at = Some(now);

                let encoder_under_target_clean = !delivery_deficit
                    && self.usage != BandwidthUsage::Overusing
                    && loss_rate <= 0.0055
                    && actual_send_kbps.is_some_and(|send| {
                        u64::from(send) * 100 < u64::from(self.current_kbps) * 70
                    });
                let protect_diluted_acked = send_is_app_limited
                    || encoder_under_target_clean
                    || (in_burst_warmup && loss_rate <= 0.005 && standing_queue_ms < 50.0);

                // A sudden `> 700ms` RTT stall while already cruising at a proven low-RTT ceiling
                // dilutes the 500ms TWCC ACK window (`acked` artificially halves while packets sit
                // in flight); drain cleanly at `0.78x` without overwriting `ceiling_kbps` ONLY
                // while the stall is genuinely brief (`< 1.8s`), below collapse RTT (`< 1,250ms`),
                // and low-loss (`<= 5%`). Sustained or growing deep-buffer queues anchor immediately!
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

                if (is_blackout_anomaly && !delay_congested)
                    || proven_cruise_rtt_glitch
                    || protect_diluted_acked
                {
                    // Transient WAN blackout OR Overusing while app-limited / under-target /
                    // in burst-warmup: step smoothly (`0.85x` or `0.78x` on blackout) without
                    // guillotining to static/diluted `acked` or latching a fake tiny ceiling!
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
                        self.probe_interval = Duration::from_secs(2);
                        self.phase = BbrPhase::Drain;
                        self.pacing_gain = 1.00;
                        let drain_dur = rtt
                            .min(Duration::from_millis(350))
                            .max(Duration::from_millis(160));
                        self.phase_until = Some(now + drain_dur);
                    }
                } else {
                    if policer_loss || delay_congested {
                        self.last_real_congestion_backoff_at = Some(now);
                        let recent_nudge = self.last_uncontested_nudge_at.is_some_and(|t| {
                            now.saturating_duration_since(t) <= BBR_UNCONTESTED_NUDGE_PENALTY_WINDOW
                        });
                        if recent_nudge || disproven_probe_active {
                            self.uncontested_nudge_cooldown = self
                                .uncontested_nudge_cooldown
                                .saturating_mul(2)
                                .min(BBR_UNCONTESTED_NUDGE_COOLDOWN_MAX);
                            self.last_failed_nudge_ceiling_kbps = Some(
                                self.last_failed_nudge_ceiling_kbps
                                    .map_or(attempted_ceiling_before_cut, |prev| {
                                        prev.min(attempted_ceiling_before_cut)
                                    }),
                            );
                        }
                    }
                    // Use ONLY true receiver-confirmed delivery rate (`acked >= 600`) to anchor
                    // a bottleneck ceiling; when `acked` is absent, step cleanly `0.85x` without
                    // double-cutting!
                    let pre_cut_phase = self.phase;
                    let pre_cut_target_kbps = self.current_kbps;
                    let pre_cut_probe_peak = self.probe_peak_acked_kbps;
                    if let Some(bw) = saturated_acked_kbps.filter(|&a| a >= 600) {
                        let new_ceiling = if let Some(old) = self.ceiling_kbps {
                            let ratio = f64::from(bw) / f64::from(old.max(1));
                            if sustained_severe_loss {
                                // Under sustained severe loss (>8%), never snap ceiling UP above
                                // `old` or stay ABOVE the delivery rate `bw` still suffering loss.
                                old.min(bw)
                            } else if (0.80..=1.15).contains(&ratio) {
                                ((f64::from(old) * 0.65) + (f64::from(bw) * 0.35)).round() as u32
                            } else {
                                // Genuine step-down or fresh measurement: snap immediately!
                                bw
                            }
                        } else {
                            bw.min(self.current_kbps)
                        }
                        .clamp(self.min_kbps, self.max_kbps);

                        // Only record a capacity loss wall on genuine saturation (`delivery_deficit`,
                        // queue buildup, or severe >= 8% loss directly triggered during `ProbeUp`),
                        // never on random uncorrelated ~3% wireless burst loss (e.g. E07).
                        let capacity_saturated = delivery_deficit
                            || standing_queue_ms >= standing_queue_hold_ms
                            || (pre_cut_phase == BbrPhase::ProbeUp
                                && loss_rate >= GCC_SEVERE_LOSS_THRESHOLD);
                        let is_hard_loss = policer_loss && loss_rate >= 0.05 && capacity_saturated;
                        if is_hard_loss
                            || (pre_cut_phase == BbrPhase::ProbeUp
                                && policer_loss
                                && capacity_saturated)
                        {
                            let wall_acked = bw
                                .max(if pre_cut_phase == BbrPhase::ProbeUp {
                                    pre_cut_probe_peak
                                } else {
                                    0
                                })
                                .min(pre_cut_target_kbps)
                                .max(self.min_kbps);
                            self.record_loss_wall(
                                now,
                                wall_acked,
                                pre_cut_target_kbps,
                                pre_cut_phase == BbrPhase::ProbeUp,
                                is_hard_loss,
                            );
                        } else if pre_cut_phase == BbrPhase::ProbeUp {
                            let max_iv = BBR_PROBE_INTERVAL_MAX.max(self.probe_interval);
                            self.probe_interval =
                                (self.probe_interval.saturating_mul(2)).min(max_iv);
                        }
                        self.consecutive_probe_breakthroughs = 0;
                        self.ceiling_kbps = Some(new_ceiling);
                        self.proven_bottleneck_kbps = Some(new_ceiling);
                        self.last_acked_anchor_cut_at = Some(now);
                        // On zero-loss deep-buffer standing queues (> 60ms, e.g. 512 KiB DERP),
                        // drain aggressively (`0.70x`) so queues empty < 1s; on shallow policers
                        // keep smooth `0.85x`.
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
                        if let Some(old_proven) = self.proven_bottleneck_kbps {
                            self.proven_bottleneck_kbps = Some(old_proven.min(self.current_kbps));
                        }
                    }
                    self.phase = BbrPhase::Drain;
                    let deep_queue =
                        delay_congested && loss_rate <= 0.0055 && standing_queue_ms > 60.0;
                    // Single wire-budget authority: `current_kbps` already encodes the Drain cut
                    // (`0.70x` / `0.85x`), so `pacing_gain` stays `1.00` (no double squaring).
                    self.pacing_gain = 1.00;
                    let drain_dur = if deep_queue {
                        rtt.saturating_mul(2)
                            .clamp(Duration::from_millis(400), Duration::from_millis(1_500))
                    } else {
                        rtt.saturating_mul(3)
                            .div_f64(2.0)
                            .clamp(Duration::from_millis(180), Duration::from_millis(450))
                    };
                    self.phase_until = Some(now + drain_dur);
                }
                self.update_fps_for_bitrate(now, loss_rate, standing_queue_ms, actual_send_kbps);
            }
            return;
        }

        // 4. App-limited (static idle) protection:
        //    Preserve proven ceiling (`<= 0.94 * ceiling`) and hold steady without blind 16M spikes.
        //    When aborting an active `ProbeUp` due to app-limited silence, ALWAYS back off
        //    `probe_interval` and push `next_probe_at` forward so `Cruise <-> ProbeUp` never
        //    ping-pongs every 2 seconds!
        if is_app_limited {
            if self.phase == BbrPhase::ProbeUp {
                self.consecutive_probe_breakthroughs = 0;
                self.phase_until = None;
                let max_idle_interval = BBR_PROBE_INTERVAL_MAX.max(self.probe_interval);
                self.probe_interval = Duration::from_secs_f64(
                    (self.probe_interval.as_secs_f64() * 1.5).min(max_idle_interval.as_secs_f64()),
                );
                self.next_probe_at = Some(now + self.probe_interval);
            }
            if let Some(ceil) = self.ceiling_kbps {
                let cruise_cap = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM).round() as u32;
                if self.current_kbps > cruise_cap {
                    self.current_kbps = cruise_cap.clamp(self.min_kbps, self.max_kbps);
                }
                self.phase = BbrPhase::Cruise;
                self.pacing_gain = 1.00;
            }
            self.last_increase_at = Some(now);
            self.update_fps_for_bitrate(now, loss_rate, standing_queue_ms, actual_send_kbps);
            return;
        }

        // 5. Phase state machine (`Drain -> Cruise -> ProbeUp -> Startup`).
        match self.phase {
            BbrPhase::Drain => {
                // Exit Drain once the timer completes AND any deep standing queue has drained
                // (< 20ms), or early once standing queue is empty (< 8ms after 120ms).
                let min_drain_elapsed = self.last_backoff_at.is_some_and(|t| {
                    now.saturating_duration_since(t) >= Duration::from_millis(120)
                });
                let queue_drained = standing_queue_ms < 20.0;
                let max_drain_cap_hit = self
                    .last_backoff_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2));
                let drain_done = (self.phase_until.is_none_or(|until| now >= until)
                    && (queue_drained || max_drain_cap_hit))
                    || (standing_queue_ms < 8.0 && min_drain_elapsed);
                if drain_done {
                    self.phase = BbrPhase::Cruise;
                    self.pacing_gain = 1.00;
                    self.phase_until = None;
                    if let Some(ceil) = self.ceiling_kbps {
                        let cruise = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM).round() as u32;
                        self.current_kbps = cruise.clamp(self.min_kbps, self.max_kbps);
                        self.next_probe_at = Some(now + self.probe_interval);
                    } else {
                        // Post-blackout drain with no permanent ceiling: return to Startup promptly.
                        self.phase = BbrPhase::Startup;
                        self.in_startup = true;
                        self.pacing_gain = 1.00;
                    }
                    self.last_increase_at = Some(now);
                }
            }
            BbrPhase::Cruise => {
                self.pacing_gain = 1.00;
                if let Some(ceil) = self.ceiling_kbps {
                    let cruise = ((f64::from(ceil)) * BBR_CRUISE_HEADROOM)
                        .round()
                        .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                        as u32;
                    self.current_kbps = cruise;

                    // If speculative uncontested nudges have lifted `ceiling_kbps` above the last
                    // congestion-proven bottleneck (`ceil > proven`) AND receiver-confirmed clean
                    // delivery now sustains `>= 1.18x * proven` (e.g. a `3.5M` dip recovered to
                    // `12M` and a DRS step `1600 -> 1920` delivers `4.8M` at 0% loss / flat queue),
                    // the historical bottleneck is empirically disproven: break cleanly into
                    // Startup so DRS can recover all the way to native resolution instead of
                    // self-locking (while normal post-congestion `ceil == proven` Cruise still
                    // runs FEC-shielded `Cruise -> ProbeUp` first!).
                    let clean_above_proven = self.proven_bottleneck_kbps.is_some_and(|proven| {
                        let thresh = ((f64::from(proven.max(600))) * BBR_BOTTLENECK_DISPROVEN_RATIO)
                            .round() as u32;
                        ceil > proven
                            && acked_receive_kbps.is_some_and(|acked| {
                                acked >= thresh
                                    && actual_send_kbps.is_some_and(|s| {
                                        s >= BBR_UNCONTESTED_NUDGE_MIN_SEND_KBPS
                                            && u64::from(acked) * 100 >= u64::from(s) * 85
                                    })
                            })
                    }) && loss_rate <= 0.005
                        && standing_queue_ms < standing_queue_hold_ms
                        && !delivery_deficit
                        && self.usage == BandwidthUsage::Normal
                        && !in_handover_dwell;
                    if clean_above_proven {
                        self.bottleneck_disproven_ticks =
                            self.bottleneck_disproven_ticks.saturating_add(1);
                    } else {
                        self.bottleneck_disproven_ticks = 0;
                    }
                    if self.bottleneck_disproven_ticks >= BBR_BOTTLENECK_DISPROVEN_TICKS {
                        self.ceiling_kbps = None;
                        self.proven_bottleneck_kbps = None;
                        self.clear_loss_wall();
                        self.bottleneck_disproven_ticks = 0;
                        self.bottleneck_disproven_entry_acked_kbps = acked_receive_kbps;
                        self.consecutive_probe_breakthroughs = 0;
                        self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
                        self.uncontested_nudge_cooldown = BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL;
                        self.phase = BbrPhase::Startup;
                        self.in_startup = true;
                        self.pacing_gain = 1.00;
                        self.phase_until = None;
                        self.next_probe_at = None;
                        self.last_increase_at = Some(now);
                        self.update_fps_for_bitrate(
                            now,
                            loss_rate,
                            standing_queue_ms,
                            actual_send_kbps,
                        );
                        return;
                    }

                    let ready_to_probe = self.next_probe_at.is_none_or(|t| now >= t)
                        && self.usage == BandwidthUsage::Normal
                        && loss_rate <= 0.025
                        && standing_queue_ms < standing_queue_hold_ms
                        && !in_handover_dwell;
                    if ready_to_probe {
                        self.phase = BbrPhase::ProbeUp;
                        self.probe_baseline_ceiling_kbps = ceil;
                        self.probe_baseline_acked_kbps = acked_receive_kbps
                            .unwrap_or_else(|| {
                                ((f64::from(ceil)) * BBR_CRUISE_HEADROOM).round() as u32
                            })
                            .max(600);
                        // Reset peak acked to 0 so we measure ONLY delivery achieved during this
                        // 600ms ProbeUp window (spanning the full 500ms acked_receive_kbps window!).
                        self.probe_peak_acked_kbps = 0;
                        // Single wire-budget authority: `probe_target` already applies the exact
                        // probe multiplier (`1.12x` / `1.16x`), so `pacing_gain` stays `1.00`
                        // (eliminating stacked `1.16 * 1.12 = 1.299C` policer blowouts).
                        let probe_target = if let Some((_wall_acked, wall_cap, _hits)) =
                            self.active_loss_wall(now)
                        {
                            let bounded =
                                ((f64::from(ceil)) * BBR_LOSS_WALL_PROBE_FACTOR).round() as u32;
                            // Never overshoot a remembered hard loss wall; allow at least
                            // `ceil` if an uncontested nudge lifted `ceil` above the old cap.
                            bounded.min(wall_cap.max(ceil))
                        } else {
                            ((f64::from(ceil)) * BBR_PROBE_UP_FACTOR).round() as u32
                        };
                        self.current_kbps = probe_target.clamp(self.min_kbps, self.max_kbps);
                        self.pacing_gain = 1.00;
                        let probe_dur = rtt
                            .saturating_mul(3)
                            .clamp(Duration::from_millis(600), Duration::from_millis(1_000));
                        self.phase_until = Some(now + probe_dur);
                    }
                } else {
                    self.phase = BbrPhase::Startup;
                    self.in_startup = true;
                    self.pacing_gain = 1.00;
                }
            }
            BbrPhase::ProbeUp => {
                if let Some(acked) = acked_receive_kbps {
                    self.probe_peak_acked_kbps = self.probe_peak_acked_kbps.max(acked);
                }
                // Early-abort on the VERY FIRST sign of policer loss (> 1.0%) or queue growth:
                // paired with the brief proactive mini-FEC shield during ProbeUp, this confirms a
                // real bottleneck wall in ~50ms with ZERO PLIs instead of hammering for 600ms!
                let probe_hit_wall = (loss_rate > 0.01 && delivery_deficit)
                    || loss_rate > 0.025
                    || standing_queue_ms >= standing_queue_hold_ms;
                if probe_hit_wall {
                    let pre_cut_target_kbps = self.current_kbps;
                    self.phase = BbrPhase::Drain;
                    self.pacing_gain = 1.00;
                    self.consecutive_probe_breakthroughs = 0;
                    self.bottleneck_disproven_ticks = 0;
                    self.bottleneck_disproven_entry_acked_kbps = None;
                    // Retain a genuinely higher receiver-proven delivery rate only when the
                    // initial ceiling was significantly under-estimated (`proven_peak > baseline`),
                    // discounted to `0.94 * peak` so an already-accurate ceiling NEVER creeps into
                    // a zero-buffer policer wall.
                    let proven_peak =
                        ((f64::from(self.probe_peak_acked_kbps)) * 0.94).round() as u32;
                    let refined_ceiling = self
                        .probe_baseline_ceiling_kbps
                        .max(proven_peak.min(self.current_kbps))
                        .clamp(self.min_kbps, self.max_kbps);
                    self.ceiling_kbps = Some(refined_ceiling);
                    self.proven_bottleneck_kbps = Some(refined_ceiling);
                    let drain_target =
                        ((f64::from(refined_ceiling)) * BBR_DRAIN_FACTOR).round() as u32;
                    self.current_kbps = drain_target.clamp(self.min_kbps, self.max_kbps);
                    let probe_capacity_saturated = delivery_deficit
                        || standing_queue_ms >= standing_queue_hold_ms
                        || loss_rate >= GCC_SEVERE_LOSS_THRESHOLD;
                    if probe_capacity_saturated
                        && (loss_rate >= 0.02 || self.active_loss_wall(now).is_some())
                    {
                        self.record_loss_wall(
                            now,
                            refined_ceiling,
                            pre_cut_target_kbps,
                            true,
                            loss_rate >= 0.05,
                        );
                    } else {
                        let max_iv = BBR_PROBE_INTERVAL_MAX.max(self.probe_interval);
                        self.probe_interval = (self.probe_interval.saturating_mul(2)).min(max_iv);
                        self.last_probe_wall_hit_at = Some(now);
                    }
                    let drain_dur = rtt
                        .saturating_mul(3)
                        .div_f64(2.0)
                        .clamp(Duration::from_millis(160), Duration::from_millis(400));
                    self.phase_until = Some(now + drain_dur);
                    self.last_backoff_at = Some(now);
                    if self.last_uncontested_nudge_at.is_some_and(|t| {
                        now.saturating_duration_since(t) <= BBR_UNCONTESTED_NUDGE_PENALTY_WINDOW
                    }) {
                        self.uncontested_nudge_cooldown = self
                            .uncontested_nudge_cooldown
                            .saturating_mul(2)
                            .min(BBR_UNCONTESTED_NUDGE_COOLDOWN_MAX);
                        let failed_ref = self.probe_baseline_ceiling_kbps.max(refined_ceiling);
                        self.last_failed_nudge_ceiling_kbps = Some(
                            self.last_failed_nudge_ceiling_kbps
                                .map_or(failed_ref, |prev| prev.min(failed_ref)),
                        );
                    }
                } else if self.phase_until.is_none_or(|until| now >= until) {
                    // Compare peak ProbeUp delivery against the proven ceiling (NOT Cruise's
                    // lower send rate!): a finite bottleneck delivering `1.00 * ceiling` must
                    // NEVER falsely break out into Startup just because Cruise sent `0.85 * ceiling`.
                    let baseline_ref = self.probe_baseline_ceiling_kbps.max(600);
                    let breakthrough_thresh =
                        ((f64::from(baseline_ref)) * BBR_BREAKTHROUGH_RATIO).round() as u32;
                    let delivered_more = self.probe_peak_acked_kbps >= breakthrough_thresh
                        && loss_rate <= 0.02
                        && standing_queue_ms < standing_queue_hold_ms;
                    if delivered_more {
                        // Advance proven ceiling monotonically instead of wiping `ceiling_kbps=None`
                        // back into unshielded `Startup`: chains bounded, FEC-shielded ProbeUp
                        // steps so finite policers lock gently without 11 Mbps/120fps blowouts,
                        // while genuine 3.5M -> 20M+ expansions still climb rapidly in ~3s.
                        let next_ceiling = self
                            .probe_peak_acked_kbps
                            .max(((f64::from(baseline_ref)) * 1.12).round() as u32)
                            .clamp(self.min_kbps, self.max_kbps);

                        // Check whether an active hard loss wall was genuinely broken through
                        // (`acked >= 1.06 * wall_acked` with low loss & flat queue). If we merely
                        // recovered from a post-crash dip BELOW the same loss wall, NEVER reset
                        // `probe_interval` to 4s or chain a +18%/+28% leap straight back into the
                        // remembered cellular wall!
                        let mut wall_blocks_chaining = false;
                        if let Some((wall_acked, _wall_cap, _hits)) = self.active_loss_wall(now) {
                            let cleared_acked_thresh =
                                ((f64::from(wall_acked)) * BBR_BREAKTHROUGH_RATIO).round() as u32;
                            if self.probe_peak_acked_kbps >= cleared_acked_thresh
                                && loss_rate <= 0.015
                            {
                                self.clear_loss_wall();
                            } else {
                                let next_step_factor = if self.consecutive_probe_breakthroughs >= 1
                                {
                                    1.28
                                } else {
                                    1.18
                                };
                                let candidate_chained =
                                    ((f64::from(next_ceiling)) * next_step_factor).round() as u32;
                                if candidate_chained > wall_acked {
                                    wall_blocks_chaining = true;
                                }
                            }
                        }

                        // Only reset uncontested-nudge penalty backoff when receiver-confirmed
                        // delivery genuinely breaks ABOVE the last wall-hitting ceiling — never
                        // while merely recovering from a post-nudge crash dip!
                        if self
                            .last_failed_nudge_ceiling_kbps
                            .is_none_or(|failed| next_ceiling > failed)
                        {
                            self.uncontested_nudge_cooldown =
                                BBR_UNCONTESTED_NUDGE_COOLDOWN_INITIAL;
                            self.last_failed_nudge_ceiling_kbps = None;
                        }

                        if wall_blocks_chaining {
                            // Recovered cleanly up to the remembered wall without breaking it:
                            // settle into Cruise safely below the wall and wait `probe_interval`
                            // instead of chaining a +18%/+28% crash into the same cellular ceiling!
                            self.consecutive_probe_breakthroughs = 0;
                            self.ceiling_kbps = Some(next_ceiling);
                            self.proven_bottleneck_kbps = Some(next_ceiling);
                            let cruise =
                                ((f64::from(next_ceiling)) * BBR_CRUISE_HEADROOM).round() as u32;
                            self.current_kbps = cruise.clamp(self.min_kbps, self.max_kbps);
                            self.phase = BbrPhase::Cruise;
                            self.pacing_gain = 1.00;
                            self.phase_until = None;
                            self.next_probe_at = Some(now + self.probe_interval);
                            self.last_increase_at = Some(now);
                        } else {
                            self.consecutive_probe_breakthroughs =
                                self.consecutive_probe_breakthroughs.saturating_add(1);
                            if self.active_loss_wall(now).is_none() {
                                self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
                            }
                            if next_ceiling >= 25_000 || self.consecutive_probe_breakthroughs >= 4 {
                                self.ceiling_kbps = None;
                                self.proven_bottleneck_kbps = None;
                                self.clear_loss_wall();
                                self.bottleneck_disproven_ticks = 0;
                                self.bottleneck_disproven_entry_acked_kbps = None;
                                self.consecutive_probe_breakthroughs = 0;
                                self.phase = BbrPhase::Startup;
                                self.in_startup = true;
                                self.pacing_gain = 1.14;
                                self.phase_until = None;
                                self.next_probe_at = None;
                                self.last_increase_at = Some(now);
                            } else {
                                self.ceiling_kbps = Some(next_ceiling);
                                self.proven_bottleneck_kbps = Some(next_ceiling);
                                self.probe_baseline_ceiling_kbps = next_ceiling;
                                self.probe_baseline_acked_kbps = next_ceiling;
                                self.probe_peak_acked_kbps = 0;
                                let step_factor = if self.consecutive_probe_breakthroughs >= 2 {
                                    1.28
                                } else {
                                    1.18
                                };
                                let next_probe =
                                    ((f64::from(next_ceiling)) * step_factor).round() as u32;
                                self.current_kbps = next_probe.clamp(self.min_kbps, self.max_kbps);
                                self.pacing_gain = 1.00;
                                let probe_dur = rtt.saturating_mul(3).clamp(
                                    Duration::from_millis(600),
                                    Duration::from_millis(1_000),
                                );
                                self.phase_until = Some(now + probe_dur);
                                self.last_increase_at = Some(now);
                            }
                        }
                    } else {
                        // Escape ceiling-DRS self-lock: when DRS downscaled (e.g. 1600x738) so
                        // active video naturally sends 1.5–3.5 Mbps (< breakthrough_thresh),
                        // a completely clean ProbeUp with zero loss, flat queue, 100% delivery
                        // efficiency, and sustained clean dwell nudges `ceiling_kbps` +15% so DRS
                        // can step back up and probe true capacity without blowing out finite
                        // policers or inflating during static desktop idle (< 1200 kbps).
                        let active_clean_delivery = actual_send_kbps.is_some_and(|send| {
                            send >= BBR_UNCONTESTED_NUDGE_MIN_SEND_KBPS
                                && self.probe_peak_acked_kbps >= 1_000
                                && u64::from(self.probe_peak_acked_kbps) * 100
                                    >= u64::from(send) * 85
                        });
                        let clean_dwell_elapsed =
                            self.last_real_congestion_backoff_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= self.uncontested_nudge_cooldown
                            }) && self.last_probe_wall_hit_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= self.uncontested_nudge_cooldown
                            }) && self.last_uncontested_nudge_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= self.uncontested_nudge_cooldown
                            });
                        let hugging_proven_bottleneck =
                            self.last_failed_nudge_ceiling_kbps.is_none()
                                && self.proven_bottleneck_kbps.is_some_and(|proven| {
                                    u64::from(self.probe_peak_acked_kbps) * 100
                                        >= u64::from(proven) * 85
                                });
                        let nudge_ratio_cap = if hugging_proven_bottleneck {
                            BBR_UNCONTESTED_NUDGE_HUGGING_MAX_ACKED_RATIO
                        } else {
                            BBR_UNCONTESTED_NUDGE_MAX_ACKED_RATIO
                        };
                        let max_nudged_from_acked = ((f64::from(self.probe_peak_acked_kbps))
                            * nudge_ratio_cap)
                            .round() as u32;
                        let candidate_nudged_ceiling = ((f64::from(baseline_ref))
                            * BBR_UNCONTESTED_NUDGE_FACTOR)
                            .round()
                            .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                            as u32;
                        let bounded_nudged_ceiling = candidate_nudged_ceiling
                            .min(max_nudged_from_acked)
                            .clamp(self.min_kbps, self.max_kbps);
                        let can_nudge_uncontested = active_clean_delivery
                            && clean_dwell_elapsed
                            && loss_rate <= 0.005
                            && standing_queue_ms < standing_queue_hold_ms
                            && !delivery_deficit
                            && self.usage == BandwidthUsage::Normal
                            && baseline_ref < self.max_kbps
                            && bounded_nudged_ceiling > baseline_ref.saturating_add(100);
                        self.consecutive_probe_breakthroughs = 0;
                        self.phase = BbrPhase::Cruise;
                        self.pacing_gain = 1.00;
                        self.phase_until = None;
                        if can_nudge_uncontested {
                            self.ceiling_kbps = Some(bounded_nudged_ceiling);
                            let cruise = ((f64::from(bounded_nudged_ceiling)) * BBR_CRUISE_HEADROOM)
                                .round() as u32;
                            self.current_kbps = cruise.clamp(self.min_kbps, self.max_kbps);
                            self.last_uncontested_nudge_at = Some(now);
                            self.probe_interval = BBR_PROBE_INTERVAL_INITIAL;
                            self.next_probe_at = Some(now + self.probe_interval);
                        } else {
                            // Ceiling still holds (or app didn't saturate probe): return to Cruise.
                            let cruise = ((f64::from(self.probe_baseline_ceiling_kbps))
                                * BBR_CRUISE_HEADROOM)
                                .round() as u32;
                            self.current_kbps = cruise.clamp(self.min_kbps, self.max_kbps);
                            let max_idle_interval = BBR_PROBE_INTERVAL_MAX.max(self.probe_interval);
                            self.probe_interval = Duration::from_secs_f64(
                                (self.probe_interval.as_secs_f64() * 1.5)
                                    .min(max_idle_interval.as_secs_f64()),
                            );
                            self.next_probe_at = Some(now + self.probe_interval);
                        }
                    }
                }
            }
            BbrPhase::Startup => {
                self.pacing_gain = 1.00;
                // Enforce WebRTC `<= 1.5 * acked` upper envelope immediately when actively
                // saturating a finite bottleneck (`acked < 0.85 * send` or `send == None`), while
                // giving 1 post-warmup window grace after waking from idle silence.
                if !in_handover_dwell
                    && !in_burst_warmup
                    && !send_is_app_limited
                    && let Some(acked) = saturated_acked_kbps
                    && acked >= 500
                    && actual_send_kbps.is_none_or(|s| u64::from(acked) * 100 < u64::from(s) * 85)
                {
                    if self.post_warmup_hold_pending && loss_rate <= 0.005 {
                        self.post_warmup_hold_pending = false;
                    } else {
                        let upper = (((f64::from(acked)) * GCC_ACKED_BITRATE_UPPER_MULTIPLIER)
                            .round() as u32)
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
                } else if !in_burst_warmup {
                    self.post_warmup_hold_pending = false;
                }

                // `Underusing` in WebRTC GCC means "a previously built queue is draining". On
                // zero-queue 5G links with periodic radio scheduling spikes (where no backoff or
                // standing queue ever occurred), negative trendline slope is purely the falling
                // edge of a 50ms radio jitter spike and must NOT permanently freeze Startup!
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

                if let Some(entry_acked) = self.bottleneck_disproven_entry_acked_kbps
                    && acked_receive_kbps
                        .is_some_and(|a| u64::from(a) * 100 >= u64::from(entry_acked) * 125)
                {
                    // Encoder delivery already expanded >= +25% (DRS upscaled cleanly); return
                    // to standard 1.50x WebRTC Startup envelope to avoid overshooting a finite link.
                    self.bottleneck_disproven_entry_acked_kbps = None;
                }
                let is_wan_startup = self.baseline_rtt_ms >= crate::abr::ABR_APP_LIMITED_MIN_RTT_MS
                    && self.current_kbps >= 4_500;
                let standard_upper_mult = if is_wan_startup {
                    GCC_WAN_STARTUP_ACKED_UPPER_MULTIPLIER
                } else {
                    GCC_ACKED_BITRATE_UPPER_MULTIPLIER
                };
                let disproven_bridge_cap = self
                    .bottleneck_disproven_entry_acked_kbps
                    .filter(|_| {
                        loss_rate <= 0.005
                            && standing_queue_ms < standing_queue_hold_ms
                            && !delivery_deficit
                            && self.usage == BandwidthUsage::Normal
                            && actual_send_kbps.is_some_and(|s| {
                                s >= BBR_UNCONTESTED_NUDGE_MIN_SEND_KBPS
                                    && acked_receive_kbps
                                        .is_some_and(|a| u64::from(a) * 100 >= u64::from(s) * 85)
                            })
                    })
                    .map(|entry_acked| {
                        (((f64::from(entry_acked)) * BBR_UNCONTESTED_NUDGE_HUGGING_MAX_ACKED_RATIO)
                            .round() as u32)
                            .clamp(self.min_kbps, self.max_kbps)
                    });
                let acked_cap = acked_receive_kbps
                    .map(|a| a.max(btl_bw.unwrap_or(a)))
                    .filter(|&bw| bw >= 500)
                    .map(|bw| {
                        let std_cap = (((f64::from(bw)) * standard_upper_mult).round() as u32)
                            .clamp(self.min_kbps, self.max_kbps);
                        disproven_bridge_cap.map_or(std_cap, |bridge| std_cap.max(bridge))
                    });
                let ramp_cap = acked_cap.map_or(self.max_kbps, |c| self.max_kbps.min(c));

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
            && !matches!(self.phase, BbrPhase::Drain | BbrPhase::ProbeUp)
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

        // Active motion proving 6 Mbps delivery breaks out via ProbeUp and climbs cleanly >= 4.8M.
        let mut broke_out = false;
        for step in 81..=140u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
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
            "active >= 6 Mbps clean delivery must break out of Cruise via ProbeUp"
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

        // RTT returns to clean 34ms with loss=0.0% and active motion: recovers cleanly >= 3,000 kbps
        // at 60fps without stalling.
        let mut last = gcc.current_action();
        for step in 1..=35u64 {
            let elapsed_ms = step * 200; // up to 7.0s (covers Cruise -> ProbeUp -> Startup)
            let now = spike_end + Duration::from_millis(elapsed_ms);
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
        assert!(
            last.target_fps == 60 && last.target_bitrate_kbps >= 3_000,
            "post-spike clean 34ms WAN must recover >= 3,000 kbps / 60fps: last={last:?}"
        );
    }

    #[test]
    fn gcc_burst_warmup_protects_idle_to_burst_from_diluted_acked_in_normal_and_overusing() {
        let mut gcc = GccController::new(20_000, 50_000, 60);
        let t0 = Instant::now();
        // Establish idle app-limited state (send=300 kbps << 45% * 20_000).
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(30),
            Some(300),
            Some(300),
        );

        // Sudden motion burst (send=16_000 kbps) arrives with diluted acked=2_500 kbps and 0% loss:
        // triggers 600ms burst warmup; Normal mode MUST NOT slash to 1.5*2_500 = 3_750 kbps!
        let during_warmup = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t0 + Duration::from_millis(250),
            Duration::from_millis(30),
            Some(16_000),
            Some(2_500),
        );
        assert!(
            during_warmup.target_bitrate_kbps >= 19_000,
            "Normal burst warmup must protect against single-tick diluted 1.5*acked slash, got {during_warmup:?}"
        );

        // Even if Overusing fires during zero-loss burst warmup, backoff must smoothly step
        // 0.85 * current_kbps (~17_000), NEVER guillotine to 0.85 * diluted_acked (2_125)!
        gcc.usage = BandwidthUsage::Overusing;
        let during_overuse = gcc.on_feedback_with_rates(
            &make_feedback(3, 0.0, Vec::new()),
            t0 + Duration::from_millis(500),
            Duration::from_millis(30),
            Some(16_000),
            Some(2_500),
        );
        assert!(
            during_overuse.target_bitrate_kbps >= 15_000,
            "Overusing during zero-loss burst warmup must smoothly back off 0.85*current, not guillotine to diluted acked: {during_overuse:?}"
        );

        // Post-warmup (> 600ms after burst start at t0+250ms -> t0+900ms):
        // 1st Normal deficit window holds; 2nd consecutive deficit window clamps cleanly to 1.5*acked!
        gcc.usage = BandwidthUsage::Normal;
        let pre_post_warmup = gcc.current_action().target_bitrate_kbps;
        let first_post = gcc.on_feedback_with_rates(
            &make_feedback(4, 0.0, Vec::new()),
            t0 + Duration::from_millis(900),
            Duration::from_millis(30),
            Some(16_000),
            Some(4_000),
        );
        assert_eq!(
            first_post.target_bitrate_kbps, pre_post_warmup,
            "1st post-warmup zero-loss deficit window must not slash immediately"
        );
        let second_post = gcc.on_feedback_with_rates(
            &make_feedback(5, 0.0, Vec::new()),
            t0 + Duration::from_millis(1_150),
            Duration::from_millis(30),
            Some(16_000),
            Some(4_000),
        );
        assert_eq!(
            second_post.target_bitrate_kbps, 6_000,
            "2nd consecutive post-warmup deficit window must clamp to 1.5 * 4_000 = 6_000 kbps"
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
    fn gcc_app_limited_probe_up_abort_backs_off_next_probe_instead_of_2s_ping_pong() {
        let mut gcc = GccController::new(4_500, 50_000, 60);
        let t0 = Instant::now();
        let rtt = Duration::from_millis(30);

        // Anchor a proven ceiling at ~4_400 kbps via policer loss + delivery deficit.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_000),
            Some(4_400),
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(4_400));

        // Exit Drain into Cruise.
        let t_cruise = t0 + Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            rtt,
            Some(3_000),
            Some(3_000),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        // Wait for initial 4s probe interval -> enters ProbeUp.
        let t_probe = t_cruise + Duration::from_secs(4) + Duration::from_millis(100);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(3, 0.0, Vec::new()),
            t_probe,
            rtt,
            Some(2_800),
            Some(2_800),
        );
        assert_eq!(gcc.phase(), BbrPhase::ProbeUp);

        // Mid-probe static desktop idle (< 35% of baseline ceiling) aborts ProbeUp -> Cruise.
        let t_abort = t_probe + Duration::from_millis(250);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(4, 0.0, Vec::new()),
            t_abort,
            rtt,
            Some(400),
            Some(400),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        // 2 seconds later with active motion: MUST stay in Cruise (no 2-second ProbeUp ping-pong!).
        for step in 1..=16u32 {
            let now = t_abort + Duration::from_millis(u64::from(step) * 250);
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(4 + step, 0.0, Vec::new()),
                now,
                rtt,
                Some(2_800),
                Some(2_800),
            );
            assert_eq!(
                gcc.phase(),
                BbrPhase::Cruise,
                "ProbeUp must not ping-pong back within {}ms after app-limited abort",
                step * 250
            );
        }
    }

    #[test]
    fn gcc_uncontested_clean_probe_escapes_ceiling_drs_self_lock_without_static_idle_inflation() {
        let rtt = Duration::from_millis(28);
        let t0 = Instant::now();

        // Part A: Active DRS-downscaled 1600x738 video naturally capped at ~3.2 Mbps over a
        // stale 4.4 Mbps ceiling -> clean uncontested probes must gently unlock ceiling > 5.0 Mbps
        // (enough to upscale DRS 1600 -> 1920 at 4.1M pixel budget) while staying bounded
        // <= 1.75 * 3.2M = 5.6 Mbps!
        let mut active = GccController::new(4_500, 50_000, 60);
        let _ = active.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_000),
            Some(4_400),
        );
        assert_eq!(active.proven_ceiling_kbps(), Some(4_400));

        for step in 1..=200u32 {
            let now = t0 + Duration::from_millis(u64::from(step) * 250);
            let _ = active.on_feedback_with_rates(
                &make_feedback(step + 1, 0.0, Vec::new()),
                now,
                rtt,
                Some(3_200),
                Some(3_200),
            );
        }
        let unlocked = active.proven_ceiling_kbps().unwrap_or(50_000);
        assert!(
            (5_000..=5_650).contains(&unlocked),
            "clean 3.2M active DRS-limited stream must escape 4.4M ceiling into 5.0..=5.65M without unbounded creep, got {unlocked} kbps"
        );

        // Part B: Light 2.4 Mbps scene on a finite 4.5 Mbps policer MUST NOT blindly creep past
        // the 4.5 Mbps wall (1.75 * 2.4M = 4.2M < 4.5M -> 0 creep!).
        let mut light_finite = GccController::new(4_500, 50_000, 60);
        let _ = light_finite.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_000),
            Some(4_500),
        );
        for step in 1..=360u32 {
            let now = t0 + Duration::from_millis(u64::from(step) * 250);
            let _ = light_finite.on_feedback_with_rates(
                &make_feedback(step + 1, 0.0, Vec::new()),
                now,
                rtt,
                Some(2_400),
                Some(2_400),
            );
        }
        assert_eq!(
            light_finite.proven_ceiling_kbps(),
            Some(4_500),
            "light 2.4M stream over finite 4.5M policer must not blindly creep ceiling upward"
        );

        // Part C: Static desktop idle (send=200 kbps) over the exact same 4.4 Mbps ceiling
        // MUST NEVER inflate the proven ceiling during 50s of silence!
        let mut idle = GccController::new(4_500, 50_000, 60);
        let _ = idle.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_000),
            Some(4_400),
        );
        for step in 1..=200u32 {
            let now = t0 + Duration::from_millis(u64::from(step) * 250);
            let _ = idle.on_feedback_with_rates(
                &make_feedback(step + 1, 0.0, Vec::new()),
                now,
                rtt,
                Some(200),
                Some(200),
            );
        }
        assert_eq!(
            idle.proven_ceiling_kbps(),
            Some(4_400),
            "static desktop idle must preserve exact proven ceiling without blind inflation"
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
    fn empirically_disproven_bottleneck_breaks_into_startup_while_light_scene_stays_capped() {
        let t0 = Instant::now();
        let mut gcc = GccController::new(4_500, 50_000, 60);
        // 1. Real congestion anchors proven_bottleneck_kbps = 3_500 kbps.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            Duration::from_millis(30),
            Some(4_800),
            Some(3_500),
        );
        let t_cruise = t0 + Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t_cruise,
            Duration::from_millis(30),
            Some(3_200),
            Some(3_200),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert_eq!(gcc.proven_ceiling_kbps(), Some(3_500));

        // 2. Before any uncontested nudge (`ceiling == proven`), Cruise MUST NOT bypass ProbeUp.
        for step in 1..=2u32 {
            let _ = gcc.on_feedback_with_rates(
                &make_feedback(2 + step, 0.0, Vec::new()),
                t_cruise + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(26),
                Some(4_800),
                Some(4_800),
            );
        }
        assert_eq!(
            gcc.phase(),
            BbrPhase::Cruise,
            "without prior uncontested nudge, Cruise must stay in Cruise until FEC-shielded ProbeUp"
        );

        // 3. After clean dwell (>= 15s) an uncontested nudge lifts `ceiling_kbps > proven` (3500 -> ~4025).
        let mut seq = 5u32;
        let mut now = t_cruise + Duration::from_secs(16);
        // Trigger ProbeUp entry -> complete ProbeUp with clean bottleneck-hugging 3_200k delivery.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(seq, 0.0, Vec::new()),
            now,
            Duration::from_millis(26),
            Some(3_200),
            Some(3_200),
        );
        seq += 1;
        assert_eq!(gcc.phase(), BbrPhase::ProbeUp);
        now += Duration::from_millis(700);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(seq, 0.0, Vec::new()),
            now,
            Duration::from_millis(26),
            Some(3_200),
            Some(3_200),
        );
        seq += 1;
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        assert!(
            gcc.proven_ceiling_kbps().unwrap_or(0) > 3_500,
            "uncontested nudge should lift working ceiling above 3500k, got {:?}",
            gcc.proven_ceiling_kbps()
        );

        // 4. Single-tick burst above 1.18x must NOT immediately clear ceiling (requires >= 2 ticks).
        now += Duration::from_millis(250);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(seq, 0.0, Vec::new()),
            now,
            Duration::from_millis(26),
            Some(4_800),
            Some(4_800),
        );
        seq += 1;
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        // 5. Second consecutive clean tick at 4_800k (>= 1.18 * 3_500 = 4_130k) disproves the
        //    obsolete 3.5M bottleneck and transitions cleanly to Startup with 2.25x clean headroom.
        now += Duration::from_millis(250);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(seq, 0.0, Vec::new()),
            now,
            Duration::from_millis(26),
            Some(4_800),
            Some(4_800),
        );
        seq += 1;
        assert_eq!(gcc.phase(), BbrPhase::Startup);
        assert_eq!(gcc.proven_ceiling_kbps(), None);

        let mut max_target = 0u32;
        for step in 1..=16u32 {
            now += Duration::from_millis(250);
            let act = gcc.on_feedback_with_rates(
                &make_feedback(seq + step, 0.0, Vec::new()),
                now,
                Duration::from_millis(26),
                Some(4_800),
                Some(4_800),
            );
            max_target = max_target.max(act.target_bitrate_kbps);
        }
        assert!(
            max_target >= 10_000,
            "post-disproven Startup at 4.8M clean delivery must reach >= 10M to unlock 2600x1200 DRS, got {max_target}k"
        );
    }

    #[test]
    fn sustained_cruise_deep_collapse_anchors_and_failed_nudge_keeps_backoff() {
        let t0 = Instant::now();
        // Part A: Sustained >700ms RTT collapse (>= 850ms) in Cruise with severe delivery deficit
        // MUST break out of proven_cruise_rtt_glitch and anchor the true lower ceiling!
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

        // First 2 ticks (500ms < 850ms) at 900ms RTT: brief glitch protected.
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
            "brief <850ms 900ms RTT glitch must still preserve proven ceiling"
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
            "sustained >850ms deep-buffer collapse must anchor ceiling near 2200k, got {:?}",
            gcc.proven_ceiling_kbps()
        );

        // Part B: Failed uncontested nudge doubles cooldown (15s -> 30s) and post-crash
        // delivered_more recovery BELOW the failed ceiling must NOT reset cooldown back to 15s!
        let mut g2 = GccController::new(4_500, 50_000, 60);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            Duration::from_millis(28),
            Some(6_000),
            Some(4_500),
        );
        let mut now = t0 + Duration::from_millis(500);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(3_400),
            Some(3_400),
        );
        // After 16s clean dwell, trigger ProbeUp -> uncontested nudge (4500 -> ~5175).
        now += Duration::from_secs(16);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(3, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(3_400),
            Some(3_400),
        );
        now += Duration::from_millis(700);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(4, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(3_400),
            Some(3_400),
        );
        assert!(g2.proven_ceiling_kbps().unwrap_or(0) >= 5_000);

        // 16s later (inside 25s penalty window), DRS upscales and hits wall -> crashes to 3500k.
        now += Duration::from_secs(16);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(5, 0.12, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(5_100),
            Some(3_500),
        );
        assert_eq!(
            g2.uncontested_nudge_cooldown,
            Duration::from_secs(30),
            "wall hit within 25s of uncontested nudge must double cooldown to 30s"
        );

        // Post-crash recovery ProbeUp delivers 4200k (> 1.07 * 3500k, STILL < 5175k failed ceiling):
        // must NOT reset uncontested_nudge_cooldown back to 15s!
        now += Duration::from_millis(500);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(6, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(3_200),
            Some(3_200),
        );
        now += Duration::from_secs(5);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(7, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(4_200),
            Some(4_200),
        );
        assert_eq!(g2.phase(), BbrPhase::ProbeUp);
        now += Duration::from_millis(700);
        let _ = g2.on_feedback_with_rates(
            &make_feedback(8, 0.0, Vec::new()),
            now,
            Duration::from_millis(28),
            Some(4_200),
            Some(4_200),
        );
        assert_eq!(
            g2.uncontested_nudge_cooldown,
            Duration::from_secs(30),
            "post-crash recovery below failed nudge ceiling must preserve 30s cooldown backoff"
        );
    }

    #[test]
    fn loss_wall_memory_bounds_probe_overshoot_backs_off_interval_and_clears_on_breakthrough_or_ttl()
     {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(32);
        let mut gcc = GccController::new(6_500, 50_000, 60);

        // 1. Live 03:56 replay: Startup/ramp crashes into 5.5 Mbps cellular wall at wire=6500k
        //    with 12.9% loss (acked=4800k diluted during crash).
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.129, Vec::new()),
            t0,
            rtt,
            Some(6_500),
            Some(4_800),
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);
        assert_eq!(gcc.loss_wall_hits, 1);

        // Exit Drain -> Cruise.
        let now_cruise = t0 + Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            now_cruise,
            rtt,
            Some(4_200),
            Some(4_200),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        // 2. First ProbeUp recovers cleanly from 4400 -> 4900 (still below 5200k wall):
        //    MUST settle into Cruise cleanly instead of chaining +18%/+28% into 6636k/7240k!
        let mut gcc2 = GccController::new(6_500, 50_000, 60);
        let _ = gcc2.on_feedback_with_rates(
            &make_feedback(1, 0.129, Vec::new()),
            t0,
            rtt,
            Some(6_500),
            Some(5_200),
        );
        assert_eq!(gcc2.phase(), BbrPhase::Drain);
        assert_eq!(gcc2.loss_wall_hits, 1);

        // Simulate a brief post-crash ceiling dip to 4400k (e.g. a momentary dip on the same wall).
        gcc2.ceiling_kbps = Some(4_400);
        let mut now = t0 + Duration::from_millis(500);
        let _ = gcc2.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_100),
            Some(4_100),
        );
        assert_eq!(gcc2.phase(), BbrPhase::Cruise);

        now += Duration::from_secs(5);
        let act_p1 = gcc2.on_feedback_with_rates(
            &make_feedback(3, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_200),
            Some(4_200),
        );
        assert_eq!(gcc2.phase(), BbrPhase::ProbeUp);
        assert!(
            act_p1.target_bitrate_kbps <= 5_900,
            "ProbeUp against remembered 5.5M loss wall must stay bounded <= 5900k (not 6636k/7240k), got {}k",
            act_p1.target_bitrate_kbps
        );
        now += Duration::from_millis(700);
        let _ = gcc2.on_feedback_with_rates(
            &make_feedback(4, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_900),
            Some(4_900),
        );
        assert_eq!(
            gcc2.phase(),
            BbrPhase::Cruise,
            "recovering below remembered 5200k loss wall must settle into Cruise instead of chaining into crash"
        );
        let mut gcc = gcc2;

        // 3. Next ProbeUp gently tests across the 5.5M wall and re-hits loss (13.3%):
        //    loss_wall_hits increments to 2 and probe_interval backs off >= 16s!
        now += Duration::from_secs(5);
        let act_p2 = gcc.on_feedback_with_rates(
            &make_feedback(5, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_800),
            Some(4_800),
        );
        assert_eq!(gcc.phase(), BbrPhase::ProbeUp);
        assert!(
            act_p2.target_bitrate_kbps <= 6_300,
            "2nd ProbeUp into remembered 5.5M wall must stay bounded <= 6300k (not 7240k), got {}k",
            act_p2.target_bitrate_kbps
        );
        now += Duration::from_millis(200);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(6, 0.133, Vec::new()),
            now,
            rtt,
            Some(5_850),
            Some(4_900),
        );
        assert_eq!(gcc.phase(), BbrPhase::Drain);
        assert!(gcc.loss_wall_hits >= 2);
        assert!(
            gcc.probe_interval >= Duration::from_secs(16),
            "re-hitting the same hard loss wall must back off probe_interval >= 16s, got {:?}",
            gcc.probe_interval
        );

        // 4. Third hit on the same wall doubles probe_interval further (>= 32s, <= 60s).
        now += Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(7, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_700),
            Some(4_700),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);
        // 10s later: MUST still be in Cruise (no 10s/23s re-crash!).
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(8, 0.0, Vec::new()),
            now + Duration::from_secs(10),
            rtt,
            Some(4_700),
            Some(4_700),
        );
        assert_eq!(gcc.phase(), BbrPhase::Cruise);

        now += gcc.probe_interval + Duration::from_secs(1);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(9, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_700),
            Some(4_700),
        );
        assert_eq!(gcc.phase(), BbrPhase::ProbeUp);
        now += Duration::from_millis(200);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(10, 0.10, Vec::new()),
            now,
            rtt,
            Some(5_700),
            Some(5_050),
        );
        assert!(
            gcc.probe_interval >= Duration::from_secs(32)
                && gcc.probe_interval <= BBR_LOSS_WALL_PROBE_INTERVAL_MAX,
            "3rd hit on same cellular wall must back off probe_interval to 32..=60s, got {:?}",
            gcc.probe_interval
        );

        // 5. Genuine capacity expansion (clean delivery well above wall cap) immediately clears
        //    loss wall memory and restores initial 4s probe cadence!
        now += Duration::from_millis(500);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(11, 0.0, Vec::new()),
            now,
            rtt,
            Some(4_800),
            Some(4_800),
        );
        now += gcc.probe_interval + Duration::from_secs(1);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(12, 0.0, Vec::new()),
            now,
            rtt,
            Some(5_600),
            Some(5_600),
        );
        assert_eq!(gcc.phase(), BbrPhase::ProbeUp);
        now += Duration::from_millis(700);
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(13, 0.0, Vec::new()),
            now,
            rtt,
            Some(6_200),
            Some(6_200),
        );
        assert_eq!(
            gcc.loss_wall_acked_kbps, None,
            "clean breakthrough above wall cap must clear loss_wall memory"
        );
        assert_eq!(gcc.probe_interval, BBR_PROBE_INTERVAL_INITIAL);

        // 6. Wall memory also expires automatically after BBR_LOSS_WALL_TTL (150s).
        let mut ttl_gcc = GccController::new(6_500, 50_000, 60);
        let _ = ttl_gcc.on_feedback_with_rates(
            &make_feedback(1, 0.12, Vec::new()),
            t0,
            rtt,
            Some(6_500),
            Some(5_000),
        );
        assert!(ttl_gcc.loss_wall_acked_kbps.is_some());
        let _ = ttl_gcc.on_feedback_with_rates(
            &make_feedback(2, 0.0, Vec::new()),
            t0 + BBR_LOSS_WALL_TTL + Duration::from_secs(1),
            rtt,
            Some(4_500),
            Some(4_500),
        );
        assert_eq!(
            ttl_gcc.loss_wall_acked_kbps, None,
            "loss_wall memory must expire cleanly after BBR_LOSS_WALL_TTL"
        );
    }
}
