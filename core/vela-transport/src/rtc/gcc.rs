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
    standing_queue_since: Option<Instant>,
    handover_candidate_since: Option<Instant>,
    handover_min_rtt_ms: f64,
    handover_max_rtt_ms: f64,
    wan_deficit_since: Option<Instant>,
    // AIMD rate control state
    in_startup: bool,
    observed_loss_rate: f64,
    last_acked_receive_kbps: Option<u32>,
    last_backoff_at: Option<Instant>,
    last_real_congestion_backoff_at: Option<Instant>,
    last_backoff_anchored_to_acked: bool,
    last_increase_at: Option<Instant>,
    promote_60_since: Option<Instant>,
    last_fps_drop_at: Option<Instant>,
    // Burst warmup & active pacer state (protects idle -> burst transitions from diluted-acked slash)
    burst_warmup_until: Option<Instant>,
    was_app_limited: bool,
    uncongested_deficit_ticks: u8,
    pacer_queue_delay_ms: u32,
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
            rtt_window: VecDeque::with_capacity(64),
            baseline_rtt_ms: 0.0,
            standing_queue_since: None,
            handover_candidate_since: None,
            handover_min_rtt_ms: 0.0,
            handover_max_rtt_ms: 0.0,
            wan_deficit_since: None,
            in_startup: true,
            observed_loss_rate: 0.0,
            last_acked_receive_kbps: None,
            last_backoff_at: None,
            last_real_congestion_backoff_at: None,
            last_backoff_anchored_to_acked: false,
            last_increase_at: None,
            promote_60_since: None,
            last_fps_drop_at: None,
            burst_warmup_until: None,
            was_app_limited: false,
            uncongested_deficit_ticks: 0,
            pacer_queue_delay_ms: 0,
        }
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
            self.uncongested_deficit_ticks = 0;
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
        self.in_startup = false;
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
        self.standing_queue_since = None;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.wan_deficit_since = None;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_backoff_anchored_to_acked = false;
        self.last_increase_at = Some(now);
        self.promote_60_since = None;
        self.last_fps_drop_at = None;
        self.burst_warmup_until = if self.current_kbps > 3_200 {
            Some(now + Duration::from_millis(600))
        } else {
            None
        };
        self.was_app_limited = false;
        self.uncongested_deficit_ticks = 0;
        self.pacer_queue_delay_ms = 0;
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
        self.standing_queue_since = None;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.wan_deficit_since = None;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_backoff_anchored_to_acked = false;
        self.last_increase_at = Some(now);
        self.promote_60_since = None;
        self.last_fps_drop_at = None;
        self.burst_warmup_until = None;
        self.was_app_limited = false;
        self.uncongested_deficit_ticks = 0;
        self.pacer_queue_delay_ms = 0;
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
        let loss_rate = feedback.loss_rate().clamp(0.0, 1.0);
        self.observed_loss_rate = loss_rate;
        let active_acked_kbps = acked_receive_kbps.filter(|&k| k > 0);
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
        let standing_queue_hold_ms = if self.baseline_rtt_ms <= 45.0 {
            GCC_STANDING_QUEUE_HOLD_MS
        } else {
            (self.baseline_rtt_ms * 0.35).max(GCC_STANDING_QUEUE_HOLD_MS)
        };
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
        // - Flat-slope cellular jitter bumps require >= max(baseline * 0.75, 45ms) sustained for
        //   >= 350ms before backing off (immune to transient cellular scheduling spikes).
        // - Genuine actively growing FIFO queues confirmed by positive OLS delay trendline slope
        //   (`trendline_slope > 0 && modified_trend > 2.0`) back off early above max(baseline * 0.55, 25ms)
        //   to keep deep-buffer DERP p95 < 35ms and shallow 16-pkt policers below tail-drop.
        let actively_growing_queue = self.trendline_slope > 0.0 && self.modified_trend > 2.0;
        let wan_growing_backoff_ms = (self.baseline_rtt_ms * 0.55).max(25.0);
        let sustained_standing_queue = if standing_queue_ms >= standing_queue_backoff_ms {
            let since = *self.standing_queue_since.get_or_insert(now);
            let held_long_enough = now.saturating_duration_since(since) >= standing_queue_hold_dur;
            if zero_loss_wan {
                held_long_enough || self.trendline_slope > 0.0
            } else {
                held_long_enough
            }
        } else if zero_loss_wan
            && actively_growing_queue
            && standing_queue_ms >= wan_growing_backoff_ms
        {
            let since = *self.standing_queue_since.get_or_insert(now);
            now.saturating_duration_since(since) >= Duration::from_millis(120)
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
            last_acked_packet_sent_at,
            standing_queue_ms,
            standing_queue_hold_ms,
            sustained_standing_queue,
        );
        self.current_action()
    }

    fn update_standing_queue_ms(&mut self, now: Instant, rtt: Duration, loss_rate: f64) -> f64 {
        let rtt_ms = (rtt.as_secs_f64() * 1000.0).max(0.5);
        self.rtt_window.push_back((now, rtt_ms));
        while let Some(&(ts, _)) = self.rtt_window.front() {
            if now.saturating_duration_since(ts) > crate::abr::BASELINE_RTT_WINDOW
                && self.rtt_window.len() > 1
            {
                self.rtt_window.pop_front();
            } else {
                break;
            }
        }
        let window_min = self
            .rtt_window
            .iter()
            .map(|&(_, v)| v)
            .fold(f64::INFINITY, f64::min);
        self.baseline_rtt_ms = window_min.max(0.5);

        // Step-function handover re-anchor: if RTT jumps > 2.5x baseline and stays stable with
        // flat delay-gradient slope (|trendline_slope| < 0.05) and low loss (<= 3%) for >= 500ms,
        // re-anchor `baseline_rtt_ms` immediately instead of starving for 20 seconds.
        if self.baseline_rtt_ms > 0.0
            && rtt_ms > self.baseline_rtt_ms * GCC_HANDOVER_RTT_RATIO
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
                        // Actively ramping RTT (queue buildup), not a step-function handover.
                        self.handover_candidate_since = Some(now);
                        self.handover_min_rtt_ms = rtt_ms;
                        self.handover_max_rtt_ms = rtt_ms;
                    } else if now.saturating_duration_since(since) >= GCC_HANDOVER_STABLE_DWELL {
                        let new_baseline = self.handover_min_rtt_ms.max(0.5);
                        self.rtt_window.clear();
                        self.rtt_window.push_back((now, new_baseline));
                        self.baseline_rtt_ms = new_baseline;
                        self.standing_queue_since = None;
                        self.handover_candidate_since = None;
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
        self.standing_queue_since = None;
        self.handover_candidate_since = None;
        self.handover_min_rtt_ms = 0.0;
        self.handover_max_rtt_ms = 0.0;
        self.wan_deficit_since = None;
        self.in_startup = true;
        self.observed_loss_rate = 0.0;
        self.last_acked_receive_kbps = None;
        self.last_backoff_at = None;
        self.last_real_congestion_backoff_at = None;
        self.last_backoff_anchored_to_acked = false;
        self.last_increase_at = Some(now);
        self.promote_60_since = None;
        self.last_fps_drop_at = None;
        self.burst_warmup_until = None;
        self.was_app_limited = false;
        self.uncongested_deficit_ticks = 0;
        self.pacer_queue_delay_ms = 0;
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
    fn update_aimd(
        &mut self,
        now: Instant,
        rtt: Duration,
        loss_rate: f64,
        actual_send_kbps: Option<u32>,
        acked_receive_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        standing_queue_ms: f64,
        standing_queue_hold_ms: f64,
        sustained_standing_queue: bool,
    ) {
        let backoff_cooldown = rtt.max(GCC_MIN_BACKOFF_COOLDOWN);
        let severe_loss = loss_rate > GCC_SEVERE_LOSS_THRESHOLD;
        let acked_upper_kbps = acked_receive_kbps.map(|acked| {
            (((f64::from(acked)) * GCC_ACKED_BITRATE_UPPER_MULTIPLIER).round() as u32)
                .clamp(self.min_kbps, self.max_kbps)
        });
        let pacer_busy = self.pacer_queue_delay_ms > 0;
        // A stream is application-limited when actual send rate is well below the current target
        // (< 45%) with normal delay gradient and low loss (<= 5%), and the pacer queue is empty,
        // so high-RTT in-flight lag (e.g. 240ms WAN startup) never falsely triggers an
        // `acked_receive_kbps` slash.
        let is_app_limited = !pacer_busy
            && self.usage == BandwidthUsage::Normal
            && loss_rate <= 0.05
            && standing_queue_ms < standing_queue_hold_ms
            && actual_send_kbps.is_some_and(|send_kbps| {
                u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 45
            });
        // Independent of transient `Overusing` or single-tick 5G RTT spikes so a static/low-rate
        // sender window (`send < 45% * current` with healthy `acked >= 80% * send`) never gets
        // guillotined down to `0.85 * acked` (e.g. 20 Mbps -> 2 Mbps on a 720 kbps STOP window).
        let send_app_limited = !pacer_busy
            && actual_send_kbps.is_some_and(|send_kbps| {
                u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 45
                    && acked_receive_kbps.is_none_or(|acked| {
                        send_kbps == 0 || u64::from(acked) * 100 >= u64::from(send_kbps) * 80
                    })
            });
        // On zero-loss WAN/cellular links (`loss <= 0.5%`, `Normal` delay, no sustained standing
        // queue, empty pacer — or <= 25ms single-frame drain at <= 3.2 Mbps), an encoder emitting
        // `< 45%` of target bitrate is still app-limited even during a transient 25–45ms cellular
        // RTT jitter bump (`standing_queue_ms >= hold_ms`) or 1-RTT `acked/send` window skew
        // (`60–75%`), preventing single-tick guillotines (`4.7–7.8 Mbps -> 2.0 Mbps`) and
        // `2.0 Mbps / 30fps` recovery deadlocks without masking high-bitrate pacer bursts.
        let pacer_uncongested_for_app_limit =
            !pacer_busy || (self.current_kbps <= 8_000 && self.pacer_queue_delay_ms <= 25);
        let zero_loss_app_limited = pacer_uncongested_for_app_limit
            && self.usage == BandwidthUsage::Normal
            && !sustained_standing_queue
            && loss_rate <= 0.005
            && actual_send_kbps.is_some_and(|send_kbps| {
                u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 45
            });
        let currently_app_limited = is_app_limited || send_app_limited || zero_loss_app_limited;
        if self.was_app_limited
            && !currently_app_limited
            && actual_send_kbps.is_some_and(|send_kbps| send_kbps > 0)
            && loss_rate <= 0.005
            && standing_queue_ms < standing_queue_hold_ms
            && self.current_kbps > 3_200
        {
            let warmup = rtt.saturating_mul(2).max(Duration::from_millis(600));
            self.burst_warmup_until = Some(now + warmup);
            self.uncongested_deficit_ticks = 0;
        }
        self.was_app_limited = currently_app_limited;

        let in_burst_warmup = self.burst_warmup_until.is_some_and(|until| now < until);
        let in_zero_loss_burst_warmup =
            in_burst_warmup && loss_rate <= 0.005 && !sustained_standing_queue;

        // When the network delivered >= 85% of our causally aligned wire send rate with flat delay
        // gradient (no sustained standing queue) and non-severe loss (<= 5%), the path is NOT
        // bottlenecked below our send rate (e.g. transient 5G spikes or 3% random-loss window jitter).
        let delivery_uncongested = self.usage == BandwidthUsage::Normal
            && !sustained_standing_queue
            && loss_rate <= 0.05
            && actual_send_kbps.is_some_and(|send_kbps| {
                send_kbps > 0
                    && acked_receive_kbps
                        .is_some_and(|acked| u64::from(acked) * 100 >= u64::from(send_kbps) * 85)
            });

        let raw_wire_bottlenecked = acked_receive_kbps.is_none()
            || actual_send_kbps.is_some_and(|send_kbps| {
                send_kbps > 0
                    && acked_receive_kbps
                        .is_some_and(|acked| u64::from(acked) * 100 < u64::from(send_kbps) * 75)
            });
        let wire_bottlenecked = if in_zero_loss_burst_warmup {
            false
        } else {
            raw_wire_bottlenecked
        };

        // With normal delay and WAN random loss, one short ACK window between
        // the bottleneck (<75%) and healthy (>=85%) bands can be timing jitter.
        // Hold both cuts and probes for the existing overuse observation period.
        // A persistent deficit still reaches the ACK and shallow-policer caps.
        let no_recent_backoff = !self.is_recently_backed_off(now);
        let wan_random_loss =
            rtt >= crate::rtc::router::ROUTER_WAN_RTT_TRIGGER && loss_rate <= 0.045;
        if wan_random_loss
            && no_recent_backoff
            && self.usage == BandwidthUsage::Normal
            && standing_queue_ms < standing_queue_hold_ms
            && !sustained_standing_queue
            && actual_send_kbps.is_some_and(|send| send > 0)
            && !wire_bottlenecked
            && !delivery_uncongested
        {
            let since = *self.wan_deficit_since.get_or_insert(now);
            if now.saturating_duration_since(since).as_secs_f64() * 1000.0
                < GCC_OVERUSE_TIME_THRESHOLD_MS
            {
                self.last_increase_at = Some(now);
                return;
            }
        } else {
            self.wan_deficit_since = None;
        }

        let app_limited_idle = !pacer_busy
            && actual_send_kbps.is_some_and(|send_kbps| {
                u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 55
            });

        // During a confirmed flat-slope low-loss step-function handover dwell (500ms before
        // baseline_rtt_ms re-anchors), suppress transient handover-gap `1.5 * acked` slashing
        // and `anchor_to_acked` cliff-drops (standing-queue may still take at most one gentle
        // 0.85x step from `current_kbps` without collapsing to 2 Mbps).
        let in_handover_dwell = self.handover_candidate_since.is_some();

        let standing_queue_congested =
            sustained_standing_queue && self.usage != BandwidthUsage::Underusing;

        if self.usage == BandwidthUsage::Overusing || severe_loss || standing_queue_congested {
            // Once `current_kbps` has already backed off below 80% of the proven `acked_receive_kbps`
            // and the delay gradient is NO LONGER `Overusing` and standing queue is drained, hold
            // steady while old drops age out of the receiver's 512-packet loss window instead of
            // cascading down to 2-3 Mbps.
            let draining_stale_loss = self.usage != BandwidthUsage::Overusing
                && !standing_queue_congested
                && severe_loss
                && !is_app_limited
                && !send_app_limited
                && acked_receive_kbps.is_some_and(|acked| {
                    u64::from(self.current_kbps) * 100 <= u64::from(acked) * 80
                });
            if draining_stale_loss {
                self.last_increase_at = Some(now);
                return;
            }
            let loss_only =
                self.usage != BandwidthUsage::Overusing && !standing_queue_congested && severe_loss;
            let effective_cooldown = if loss_only && self.last_backoff_anchored_to_acked {
                rtt.saturating_mul(2)
                    .clamp(Duration::from_millis(550), Duration::from_millis(900))
            } else {
                backoff_cooldown
            };
            let stale_pre_cut_feedback = self.last_backoff_at.is_some_and(|cut_at| {
                last_acked_packet_sent_at.is_some_and(|sent_at| sent_at < cut_at)
                    && now.saturating_duration_since(cut_at)
                        < rtt.saturating_mul(2).max(GCC_MIN_BACKOFF_COOLDOWN)
            });
            let loss_or_deficit_congestion = severe_loss || loss_rate > 0.0055 || wire_bottlenecked;
            let real_video_congestion =
                self.usage == BandwidthUsage::Overusing || loss_or_deficit_congestion;
            let anchor_to_acked = !in_handover_dwell
                && !send_app_limited
                && !in_zero_loss_burst_warmup
                && real_video_congestion
                && acked_receive_kbps.is_some();
            let can_backoff = !stale_pre_cut_feedback
                && self
                    .last_backoff_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= effective_cooldown);
            if can_backoff {
                self.in_startup = false;
                // Anchor backoff to `min(current_kbps, acked_receive_kbps)` ONLY when video itself
                // is actively congested (`Overusing`, real loss, or wire bottleneck deficit). On a
                // pure zero-loss standing-queue event where video delivery is healthy (e.g. cellular
                // jitter or concurrent non-video audio traffic), step smoothly `0.85x` from
                // `current_kbps` without cliff-dropping video down to 2000 kbps.
                let backoff_base = if anchor_to_acked && let Some(acked) = acked_receive_kbps {
                    self.current_kbps.min(acked)
                } else {
                    self.current_kbps
                };
                let mut reduced = ((f64::from(backoff_base)) * GCC_BACKOFF_FACTOR).round() as u32;
                if anchor_to_acked && let Some(upper) = acked_upper_kbps {
                    reduced = reduced.min(upper);
                }
                self.current_kbps = reduced.clamp(self.min_kbps, self.max_kbps);
                self.last_backoff_at = Some(now);
                // Only latch the 10s constrained-bottleneck guard when actual packet loss or a
                // wire delivery deficit occurred — a transient zero-loss RTT spike must recover
                // briskly once RTT returns to baseline with 0% loss.
                if loss_or_deficit_congestion {
                    self.last_real_congestion_backoff_at = Some(now);
                }
                self.last_backoff_anchored_to_acked = anchor_to_acked;
                self.last_increase_at = Some(now);
                self.update_fps_for_bitrate(
                    loss_rate,
                    now,
                    real_video_congestion && wire_bottlenecked,
                    app_limited_idle,
                );
            } else if anchor_to_acked
                && let Some(upper) = acked_upper_kbps
                && self.current_kbps > upper
            {
                self.current_kbps = upper.clamp(self.min_kbps, self.max_kbps);
                self.update_fps_for_bitrate(loss_rate, now, wire_bottlenecked, app_limited_idle);
            }
            return;
        }

        if self.usage == BandwidthUsage::Normal {
            self.last_backoff_anchored_to_acked = false;
        }

        // Healthy zero-loss encoder-limited stream: when loss is 0%, delay gradient is normal,
        // there is no sustained standing queue, and the network delivered >= 75% of what the
        // encoder actually sent (`send <= target`), do NOT let `1.5 * acked` downward-clamp the
        // target into a 2 Mbps death spiral (still cap upward blind ramp below).
        let healthy_encoder_limited = self.usage == BandwidthUsage::Normal
            && !sustained_standing_queue
            && loss_rate == 0.0
            && actual_send_kbps.is_some_and(|send_kbps| {
                send_kbps <= self.current_kbps
                    && acked_receive_kbps.is_some_and(|acked| {
                        send_kbps == 0 || u64::from(acked) * 100 >= u64::from(send_kbps) * 75
                    })
            });

        // Enforce WebRTC `<= 1.5 * acked_receive_kbps` upper bound whenever the sender is pushing
        // above delivered wire capacity (bottleneck deficit) or under congestion/loss, never
        // slashing a healthy zero-loss encoder-limited stream or a single-tick burst warmup window.
        if let Some(upper) = acked_upper_kbps
            && !in_handover_dwell
            && !is_app_limited
            && !send_app_limited
            && !zero_loss_app_limited
            && !delivery_uncongested
            && !healthy_encoder_limited
            && self.current_kbps > upper
        {
            let post_warmup_pending = self.burst_warmup_until.is_some();
            if post_warmup_pending
                && loss_rate <= 0.005
                && self.usage == BandwidthUsage::Normal
                && !sustained_standing_queue
            {
                if in_zero_loss_burst_warmup {
                    self.uncongested_deficit_ticks = 0;
                } else {
                    self.uncongested_deficit_ticks =
                        self.uncongested_deficit_ticks.saturating_add(1);
                    if self.uncongested_deficit_ticks >= 2 {
                        self.burst_warmup_until = None;
                        self.uncongested_deficit_ticks = 0;
                        self.current_kbps = upper.clamp(self.min_kbps, self.max_kbps);
                        self.update_fps_for_bitrate(
                            loss_rate,
                            now,
                            wire_bottlenecked,
                            app_limited_idle,
                        );
                    }
                }
            } else {
                self.uncongested_deficit_ticks = 0;
                if !in_burst_warmup {
                    self.burst_warmup_until = None;
                }
                self.current_kbps = upper.clamp(self.min_kbps, self.max_kbps);
                self.update_fps_for_bitrate(loss_rate, now, wire_bottlenecked, app_limited_idle);
            }
        } else {
            self.uncongested_deficit_ticks = 0;
            if delivery_uncongested && !in_burst_warmup {
                self.burst_warmup_until = None;
            }
        }

        if self.usage == BandwidthUsage::Underusing || standing_queue_ms >= standing_queue_hold_ms {
            // Hold bitrate steady while queue drains back toward baseline RTT.
            self.last_increase_at = Some(now);
            return;
        }

        // `BandwidthUsage::Normal` with `loss_rate <= 8%`:
        // - `0.5%..3%` wireless random loss with flat delay gradient is healed by 0-RTT FEC;
        //   do NOT collapse bitrate.
        // - `3%..4.5%` binomial window jitter on uncongested high-RTT WAN links continues brisk
        //   recovery bounded by `1.25 * acked`.
        // - Otherwise `3%..8%` moderate loss holds bitrate steady until loss subsides.
        let uncongested_wan_random_loss = delivery_uncongested
            && no_recent_backoff
            && (wan_random_loss || (rtt >= Duration::from_millis(50) && loss_rate <= 0.015));
        let flat_wan_wireless_burst = rtt >= crate::rtc::router::ROUTER_WAN_RTT_TRIGGER
            && self.usage == BandwidthUsage::Normal
            && !sustained_standing_queue
            && standing_queue_ms < 5.0
            && loss_rate <= 0.075
            && actual_send_kbps.is_some_and(|send_kbps| {
                send_kbps > 0
                    && acked_receive_kbps
                        .is_some_and(|acked| u64::from(acked) * 100 >= u64::from(send_kbps) * 85)
            });

        // On a shallow policer experiencing sustained > 2.5% tail-drop without delay-gradient
        // overuse (`!uncongested_wan_random_loss && !flat_wan_wireless_burst`), converge smoothly
        // down to `0.95 * acked` so `media * (1 + fec)` stops hammering the policer cap forever.
        if loss_rate > 0.025
            && !uncongested_wan_random_loss
            && !flat_wan_wireless_burst
            && !is_app_limited
            && !send_app_limited
            && let Some(acked) = acked_receive_kbps
        {
            let policer_ceiling = ((f64::from(acked)) * 0.95)
                .round()
                .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                as u32;
            if self.current_kbps > policer_ceiling
                && self
                    .last_backoff_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= backoff_cooldown)
            {
                self.current_kbps = policer_ceiling;
                self.last_backoff_at = Some(now);
                self.last_real_congestion_backoff_at = Some(now);
                self.last_increase_at = Some(now);
                self.update_fps_for_bitrate(loss_rate, now, wire_bottlenecked, app_limited_idle);
                return;
            }
        }

        if loss_rate > 0.03 && !uncongested_wan_random_loss {
            return;
        }

        let ramp_interval = rtt.max(GCC_MIN_RAMP_INTERVAL);
        let Some(last_inc) = self.last_increase_at else {
            self.last_increase_at = Some(now);
            return;
        };
        if now.saturating_duration_since(last_inc) < ramp_interval {
            return;
        }
        self.last_increase_at = Some(now);

        // Application-limited & zero-ACK blind-ramp guard (RFC 8888 / WebRTC GCC):
        // - Whenever actual send rate is well below current target (< 55%), cap blind probing,
        //   EXCEPT when the link is clean (`loss <= 0.5%`, `Normal` delay, not wire-bottlenecked,
        //   and no recent real congestion backoff within 10s): floor the idle recovery ceiling at
        //   `8 Mbps` (WAN) / `20 Mbps` (LAN) so a static desktop that previously backed off to
        //   `2 Mbps / 30fps` recovers cleanly instead of deadlocking at `1.15 * 253 kbps`.
        // - Whenever active loss exceeds 1% on a bandwidth-limited path (`acked_receive_kbps`
        //   proven), never probe upward past `0.95 * acked` into shallow-policer tail-drop.
        const GCC_HEALTHY_IDLE_WAN_FLOOR_KBPS: u32 = 8_000;
        const GCC_HEALTHY_IDLE_LOW_RTT_WAN_FLOOR_KBPS: u32 = 16_000;
        let low_rate_zero_loss = loss_rate == 0.0
            && !sustained_standing_queue
            && acked_receive_kbps.is_some()
            && actual_send_kbps.is_some_and(|send_kbps| {
                u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 45
            });
        let healthy_idle_recovery = loss_rate <= 0.005
            && self.usage == BandwidthUsage::Normal
            && (!wire_bottlenecked || low_rate_zero_loss)
            && self
                .last_real_congestion_backoff_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(10));
        let healthy_idle_floor = if rtt < crate::rtc::router::ROUTER_LAN_CLEAN_RTT_MAX {
            crate::abr::ABR_APP_LIMITED_CEILING_KBPS
        } else if rtt < Duration::from_millis(50) && loss_rate == 0.0 {
            GCC_HEALTHY_IDLE_LOW_RTT_WAN_FLOOR_KBPS.max(crate::abr::ABR_MEASURED_CEILING_MIN_KBPS)
        } else {
            GCC_HEALTHY_IDLE_WAN_FLOOR_KBPS.max(crate::abr::ABR_MEASURED_CEILING_MIN_KBPS)
        }
        .clamp(self.min_kbps, self.max_kbps);
        let effective_acked_upper = if healthy_idle_recovery
            && (app_limited_idle
                || (self.current_fps <= ABR_MIN_FPS
                    && (healthy_encoder_limited
                        || (loss_rate == 0.0 && self.pacer_queue_delay_ms <= 25))))
        {
            acked_upper_kbps.map(|upper| upper.max(healthy_idle_floor))
        } else {
            acked_upper_kbps
        };
        let mut ramp_cap =
            effective_acked_upper.map_or(self.max_kbps, |upper| self.max_kbps.min(upper));
        if loss_rate > 0.01
            && let Some(acked) = acked_receive_kbps
        {
            // Under genuine bottleneck/policer overload (`!uncongested_wan_random_loss`),
            // strictly cap probing at `0.95 * acked` to keep shallow policers below tail-drop.
            // On uncongested random 1%..4.5% WAN loss where >= 85% of wire traffic arrives with
            // no sustained queue, allow recovery up to `1.25 * acked`.
            let mult = if uncongested_wan_random_loss {
                1.25
            } else {
                0.95
            };
            let policer_cap = ((f64::from(acked)) * mult)
                .round()
                .clamp(f64::from(self.min_kbps), f64::from(self.max_kbps))
                as u32;
            ramp_cap = ramp_cap.min(policer_cap);
        }
        if let Some(send_kbps) = actual_send_kbps {
            let app_limited_rate =
                !pacer_busy && u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 55;
            if app_limited_rate {
                let mut idle_cap = acked_receive_kbps
                    .map(|acked| {
                        (((f64::from(acked)) * 1.15).round() as u32).clamp(self.min_kbps, 20_000)
                    })
                    .unwrap_or(crate::abr::ABR_MEASURED_CEILING_MIN_KBPS);
                if healthy_idle_recovery {
                    idle_cap = idle_cap.max(healthy_idle_floor);
                }
                ramp_cap = ramp_cap.min(idle_cap);
            } else if acked_receive_kbps.is_none() && send_kbps >= 500 {
                ramp_cap = ramp_cap.min(crate::abr::ABR_MEASURED_CEILING_MIN_KBPS);
            }
        }

        // During zero-loss burst warmup, hold bitrate steady instead of probing upward while
        // `raw_wire_bottlenecked` is true (prevents overshooting a finite 12 Mbps bottleneck
        // during static -> burst warmup while still protecting against diluted-acked slashes).
        if in_zero_loss_burst_warmup && raw_wire_bottlenecked {
            ramp_cap = ramp_cap.min(self.current_kbps);
        }

        if self.current_kbps >= ramp_cap {
            // Never ramp upward past `ramp_cap` (`1.5 * acked`, idle ceiling, or `max_kbps`).
            self.update_fps_for_bitrate(loss_rate, now, wire_bottlenecked, app_limited_idle);
            return;
        }

        if self.in_startup && loss_rate <= 0.005 {
            let mult_target = ((f64::from(self.current_kbps)) * 1.12).round() as u32;
            let next = mult_target.max(self.current_kbps.saturating_add(750));
            self.current_kbps = next.min(ramp_cap);
            if self.current_kbps >= self.max_kbps {
                self.in_startup = false;
            }
        } else if loss_rate <= 0.005 || uncongested_wan_random_loss {
            // Gentle probing on constrained < 6 Mbps pipes (+6% / +200 kbps) so a 3.5 Mbps 5G
            // bottleneck never leaps +1,000 kbps/200ms into policer tail-drop; brisk recovery on
            // >= 6 Mbps links.
            let (mult, min_step) = if self.current_kbps < 6_000 {
                if loss_rate <= 0.005 && rtt >= crate::rtc::router::ROUTER_WAN_RTT_TRIGGER {
                    (1.10, 400)
                } else if loss_rate <= 0.005
                    && self.current_fps <= ABR_MIN_FPS
                    && healthy_idle_recovery
                {
                    (1.08, 300)
                } else {
                    (1.06, 200)
                }
            } else {
                (1.08, 1_000)
            };
            let mult_target = ((f64::from(self.current_kbps)) * mult).round() as u32;
            let next = mult_target.max(self.current_kbps.saturating_add(min_step));
            self.current_kbps = next.min(ramp_cap);
        } else {
            self.current_kbps = self.current_kbps.saturating_add(250).min(ramp_cap);
        }
        self.update_fps_for_bitrate(loss_rate, now, wire_bottlenecked, app_limited_idle);
    }

    fn update_fps_for_bitrate(
        &mut self,
        loss_rate: f64,
        now: Instant,
        wire_bottlenecked: bool,
        app_limited_idle: bool,
    ) {
        let cap_60 = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
        // If this link recently hit real congestion backoff (loss/overuse/wire-deficit within 10s),
        // active loss (> 0.5%), or wire bottleneck deficit (`acked < 75% * send`), keep protective
        // 3.2/4.8 Mbps hysteresis so a 3 Mbps shallow policer with active FEC stays smoothly at
        // 30fps without oscillating 30 <-> 60fps into tail-drop.
        // On a clean 0%-loss link (no active loss/overuse/wire-deficit), hold 60fps down to 1.8 Mbps
        // (below ABR_MIN_KBPS = 2.0 Mbps) and promote 30 -> 60fps at >= 3.0 Mbps after clean dwell.
        let constrained_bottleneck = wire_bottlenecked
            || loss_rate > 0.005
            || self.usage == BandwidthUsage::Overusing
            || self
                .last_real_congestion_backoff_at
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(10));
        let drop_to_30_kbps = if constrained_bottleneck { 3_200 } else { 1_800 };
        let promote_to_60_kbps = if constrained_bottleneck { 4_800 } else { 3_000 };
        let prev_fps = self.current_fps;

        if self.current_kbps <= drop_to_30_kbps {
            self.promote_60_since = None;
            self.current_fps = ABR_MIN_FPS;
            if prev_fps > ABR_MIN_FPS {
                self.last_fps_drop_at = Some(now);
            }
        } else if self.current_kbps >= 12_000 && loss_rate <= 0.005 {
            self.promote_60_since = None;
            self.current_fps = self.max_fps;
        } else if self.current_fps <= ABR_MIN_FPS {
            if self.current_kbps >= promote_to_60_kbps
                && loss_rate <= 0.005
                && (!app_limited_idle || !constrained_bottleneck)
            {
                let since = *self.promote_60_since.get_or_insert(now);
                let required_dwell = if constrained_bottleneck
                    && self
                        .last_fps_drop_at
                        .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(10))
                {
                    GCC_FPS_POST_DROP_DWELL
                } else if !constrained_bottleneck && loss_rate == 0.0 {
                    GCC_FPS_ZERO_LOSS_PROMOTE_DWELL
                } else {
                    GCC_FPS_PROMOTE_DWELL
                };
                if now.saturating_duration_since(since) >= required_dwell {
                    self.current_fps = cap_60;
                    self.promote_60_since = None;
                } else {
                    self.current_fps = ABR_MIN_FPS;
                }
            } else {
                self.promote_60_since = None;
                self.current_fps = ABR_MIN_FPS;
            }
        } else {
            self.promote_60_since = None;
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
        // Feedback arriving within the first RTT (< 325ms) must hold steady at 2_000 kbps / 30 fps.
        let fb1 = make_feedback(1, 0.0, Vec::new());
        let act1 = gcc.on_feedback(&fb1, t0 + Duration::from_millis(100), rtt);
        assert_eq!(act1.target_bitrate_kbps, 2_000);
        assert_eq!(act1.target_fps, 30);

        // After >= 1 RTT of clean feedback, GCC ramps gently (+1_000 kbps), never snapping to 20 Mbps.
        let fb2 = make_feedback(2, 0.0, Vec::new());
        let act2 = gcc.on_feedback(&fb2, t0 + Duration::from_millis(350), rtt);
        assert!(
            act2.target_bitrate_kbps <= 3_500,
            "seeded GCC must ramp gently from 2_000 kbps, got {act2:?}"
        );
        assert_eq!(act2.target_fps, 30);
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
        // Reproduce live 13:52:15 & 13:52:32 sawtooth: after a real policer congestion backoff on
        // a 2.67 Mbps pipe, an idle 200 kbps desktop with proven 2,671 kbps acked delivery must
        // NOT blindly leap +1,000 kbps/200ms to 4,000k / 60fps during the 10s post-congestion window.
        let mut gcc = GccController::new(3_500, 50_000, 60);
        let t0 = Instant::now();
        // Trigger real congestion backoff on the 2.67 Mbps policer (severe loss + wire deficit).
        let fb0 = make_feedback(1, 0.12, Vec::new());
        let after_cut = gcc.on_feedback_with_rates(
            &fb0,
            t0 + Duration::from_millis(250),
            Duration::from_millis(42),
            Some(3_500),
            Some(2_671),
        );
        assert_eq!(after_cut.target_fps, 30);

        let mut peak_idle = after_cut.target_bitrate_kbps;
        for step in 2..=20u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(42),
                Some(200),
                Some(2_671),
            );
            peak_idle = peak_idle.max(act.target_bitrate_kbps);
            assert_eq!(
                act.target_fps, 30,
                "recently congested 2.67 Mbps bottleneck must stay stably at 30fps without 30<->60fps thrash (kbps={})",
                act.target_bitrate_kbps
            );
        }
        assert!(
            peak_idle <= 3_300,
            "recently congested idle desktop must stay bounded near 1.15 * acked (3,072k), got {peak_idle}"
        );

        // Active motion proving 6 Mbps delivery unlocks 60fps cleanly once >= 4,800 kbps
        // (after `GCC_FPS_POST_DROP_DWELL` = 4s following the earlier 60 -> 30fps drop).
        let mut promoted_60 = false;
        for step in 21..=60u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            let act = gcc.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(42),
                Some(4_500),
                Some(6_000),
            );
            if act.target_bitrate_kbps >= 4_800 && act.target_fps == 60 {
                promoted_60 = true;
            }
        }
        assert!(
            promoted_60,
            "active >= 4.8 Mbps clean stream must promote to 60fps"
        );
    }

    #[test]
    fn gcc_idle_recovery_escapes_2mbps_30fps_deadlock_on_clean_wan_and_lan() {
        // Regression for GCC idle recovery deadlock: when desktop goes idle (`send = 253 kbps`,
        // `acked = 253 kbps`, `0%` loss, `Normal` delay), GCC previously clamped `idle_cap` and
        // `acked_upper_kbps` to `2_000 kbps` and blocked `30 -> 60fps` promotion forever.
        let mut gcc_wan = GccController::new(2_000, 50_000, 60);
        let t0 = Instant::now();
        gcc_wan.seed_rate(2_000, 30, t0);

        let mut last_wan = gcc_wan.current_action();
        for step in 1..=60u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            last_wan = gcc_wan.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(30),
                Some(253),
                Some(253),
            );
        }
        assert!(
            last_wan.target_bitrate_kbps >= 8_000,
            "clean 30ms WAN idle desktop must recover from 2 Mbps deadlock to >= 8,000 kbps, got {last_wan:?}"
        );
        assert_eq!(
            last_wan.target_fps, 60,
            "clean 30ms WAN idle desktop must promote 30 -> 60fps once bitrate recovers, got {last_wan:?}"
        );

        // On clean < 15ms LAN, idle recovery reaches 20,000 kbps / 60fps.
        let mut gcc_lan = GccController::new(2_000, 50_000, 60);
        gcc_lan.seed_rate(2_000, 30, t0);
        let mut last_lan = gcc_lan.current_action();
        for step in 1..=80u32 {
            let fb = make_feedback(step, 0.0, Vec::new());
            last_lan = gcc_lan.on_feedback_with_rates(
                &fb,
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(3),
                Some(253),
                Some(253),
            );
        }
        assert!(
            last_lan.target_bitrate_kbps >= 20_000,
            "clean 3ms LAN idle desktop must recover from 2 Mbps deadlock to >= 20,000 kbps, got {last_lan:?}"
        );
        assert_eq!(last_lan.target_fps, 60);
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
        assert_eq!(wan_next.target_bitrate_kbps, 3_400);

        let mut g5 = GccController::new(3_000, 30_000, 60);
        g5.seed_rate(3_000, 60, t0);
        let g5_next = g5.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(220),
            Duration::from_millis(30),
            Some(3_000),
            Some(3_000),
        );
        assert_eq!(g5_next.target_bitrate_kbps, 3_200);
    }

    #[test]
    fn gcc_healthy_wan_cellular_jitter_19_to_39ms_never_collapses_and_promotes_60fps() {
        // Reproduce live 2026-12-20 04:49:11..04:50:48Z WAN gaming death spiral:
        // 1) Baseline 19ms RTT with routine cellular jitter up to 39ms (+20ms for 150ms) and 0%
        //    loss must NOT trip standing-queue 0.85x triple-slashes back to 2 Mbps.
        // 2) Healthy encoder-limited 0%-loss stream (`send <= target`, `acked >= 75% * send`)
        //    must NOT be downward-slashed by `1.5 * acked`, and must promote `30fps -> 60fps`
        //    once bitrate reaches `>= 3_200 kbps`.
        let mut gcc = GccController::new(2_000, 50_000, 60);
        let t0 = Instant::now();
        gcc.seed_rate(2_000, 30, t0);

        // Anchor baseline RTT at 19ms.
        let _ = gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0,
            Duration::from_millis(19),
            Some(2_000),
            Some(1_900),
        );

        // Ramp cleanly across cellular jitter ripples (19..39ms, 0% loss, encoder tracking target).
        let mut promoted_60_at_kbps: Option<u32> = None;
        let mut last = gcc.current_action();
        for step in 1..=25u64 {
            let now = t0 + Duration::from_millis(step * 220);
            // Periodic 39ms cellular ripple (+20ms < 25ms WAN standing-queue backoff floor).
            let rtt_ms = if step % 4 == 0 { 39 } else { 22 };
            let encoder_send = last.target_bitrate_kbps.min(last.target_bitrate_kbps - 100);
            let acked = ((f64::from(encoder_send)) * 0.82).round() as u32;
            last = gcc.on_feedback_with_rates(
                &make_feedback(step as u32 + 1, 0.0, Vec::new()),
                now,
                Duration::from_millis(rtt_ms),
                Some(encoder_send),
                Some(acked),
            );
            if last.target_fps == 60 && promoted_60_at_kbps.is_none() {
                promoted_60_at_kbps = Some(last.target_bitrate_kbps);
            }
        }
        assert!(
            promoted_60_at_kbps.is_some_and(|kbps| (3_200..4_800).contains(&kbps)),
            "healthy WAN stream must promote 30fps -> 60fps at >= 3_200 kbps (before 4_800): got {promoted_60_at_kbps:?}"
        );
        assert!(
            last.target_bitrate_kbps >= 4_500 && last.target_fps == 60,
            "healthy 19..39ms cellular WAN must climb cleanly past 4.5 Mbps / 60fps instead of trapping at 2 Mbps / 30fps: got {last:?}"
        );

        // Now verify encoder-limited healthy stream (target=5_000, send=2_500, acked=2_000 ->
        // 1.5*acked = 3_000 < 5_000, loss=0%) is NOT downward-slashed by `1.5 * acked`.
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
            "healthy 0%-loss encoder-limited stream must not be downward-clamped by 1.5*acked: before={pre_target}, after={}",
            held.target_bitrate_kbps
        );

        // Verify clean 60fps hold floor (`2_200 kbps`): a clean 2.6 Mbps stream holds 60fps,
        // while dropping <= 2.2 Mbps steps down to 30fps cleanly.
        let mut hold_gcc = GccController::new(2_600, 50_000, 60);
        hold_gcc.seed_rate(2_600, 60, t0);
        let kept_60 = hold_gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(220),
            Duration::from_millis(24),
            Some(2_400),
            Some(2_300),
        );
        assert_eq!(
            kept_60.target_fps, 60,
            "clean 0%-loss WAN at 2.6 Mbps must hold 60fps above the 2.2 Mbps drop floor"
        );
        let mut drop_gcc = GccController::new(2_100, 50_000, 60);
        drop_gcc.seed_rate(2_100, 60, t0);
        let dropped_30 = drop_gcc.on_feedback_with_rates(
            &make_feedback(1, 0.0, Vec::new()),
            t0 + Duration::from_millis(220),
            Duration::from_millis(24),
            Some(2_100),
            Some(1_400),
        );
        assert_eq!(
            dropped_30.target_fps, 30,
            "wire-bottlenecked bitrate <= 3.2 Mbps must still step down cleanly to 30fps"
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
            let act = gcc.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(g + 1) * 15),
                rtt,
            );
            assert_ne!(
                gcc.bandwidth_usage(),
                BandwidthUsage::Overusing,
                "single-group 200ms cellular DRX spike at group {g} must not trigger Overusing"
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
        }
        assert!(min_kbps >= 20_000, "DRX spike must hold bitrate: min={min_kbps}");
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
            30,
            "transient zero-loss 325ms Overusing spike should have stepped down to 30fps"
        );
        assert_eq!(gcc.current_action().target_bitrate_kbps, 2_000);

        // RTT returns to clean 34ms (< 50ms) with loss=0.0% and healthy 30fps encoder delivery
        // (1,850 kbps sent, 1,850 kbps acked -> 1.5*acked = 2,775 < 3,000, testing the exact
        // 30fps encoder-limited trap!).
        let mut recovered_at_ms: Option<u64> = None;
        let mut last = gcc.current_action();
        for step in 1..=15u64 {
            let elapsed_ms = step * 200; // up to 3.0s
            let now = spike_end + Duration::from_millis(elapsed_ms);
            // Flat clean TWCC arrival samples (0ms delay variation) -> usage returns to Normal.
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
            let send_kbps = if last.target_fps <= 30 {
                1_850
            } else {
                last.target_bitrate_kbps
            };
            last = gcc.on_feedback_with_rates(
                &make_feedback(seq, 0.0, samples),
                now,
                Duration::from_millis(34),
                Some(send_kbps),
                Some(send_kbps),
            );
            if last.target_fps == 60 && recovered_at_ms.is_none() {
                recovered_at_ms = Some(elapsed_ms);
            }
        }
        assert!(
            recovered_at_ms.is_some_and(|ms| ms <= 3_000),
            "zero-loss transient RTT spike must recover 30 -> 60fps within <= 3s once RTT returns to 34ms: recovered_at_ms={recovered_at_ms:?}, last={last:?}"
        );
        assert!(
            last.target_bitrate_kbps >= 3_000,
            "target bitrate must climb cleanly past 3,000 kbps during recovery: last={last:?}"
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

        // Clean < 50ms direct WAN (e.g. Tailscale 28ms, 0% loss) idle recovery climbs to >= 16 Mbps.
        let mut direct_wan = GccController::new(2_000, 50_000, 60);
        direct_wan.seed_rate(2_000, 30, t0);
        let mut last = direct_wan.current_action();
        for step in 1..=80u32 {
            last = direct_wan.on_feedback_with_rates(
                &make_feedback(step, 0.0, Vec::new()),
                t0 + Duration::from_millis(u64::from(step) * 250),
                Duration::from_millis(28),
                Some(250),
                Some(250),
            );
        }
        assert!(
            last.target_bitrate_kbps >= 16_000 && last.target_fps == 60,
            "clean 28ms 0%-loss direct WAN idle recovery must reach >= 16 Mbps / 60fps, got {last:?}"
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
}
