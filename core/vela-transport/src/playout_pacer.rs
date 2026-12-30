//! Cross-platform zero-allocation adaptive playout jitter pacer (`playout_pacer.rs`).
//!
//! Shared across Android NDK (`AMediaCodec_releaseOutputBufferAtTime`), Windows viewer,
//! and macOS viewer so all clients enforce the exact same timing invariants:
//! - **Zero-tax LAN / USB invariant**: when peak arrival jitter is `< 4ms`,
//!   `compute_render_timestamp_ns` returns `None` so frames present immediately with `0.0ms`
//!   added delay.
//! - **Wall-clock exponential half-life (`250ms`)**: replaces frame-count `0.96^n` decay
//!   (which held 40-65ms phantom delay for 0.9-2.3s on 30-60fps streams) with true
//!   wall-clock decay (`0.5^(dt_wall / 250ms)`), decaying cleanly and identically across
//!   30/60/120fps.
//! - **Dynamic stream cadence estimation**: derives real stream cadence from recent
//!   `delta_pts_us` via a 5-sample median + EWMA clamped to `[15, 120]` fps so 30fps
//!   streams never inherit frozen 120Hz `7.08ms` burst spacing.
//! - **Display-only stale-frame catch-up**: `should_drop_stale_decoded_frame` drops only
//!   late *already-decoded* frames when display backlog `> 2` and `frame_age_ms` exceeds
//!   the active playout budget — never dropping encoded reference P-frames before decode.

/// Minimum peak arrival jitter (4ms) required to activate playout smoothing.
/// Below this threshold, clean LAN / USB links bypass pacing with 0.0ms added latency.
pub const PLAYOUT_JITTER_ACTIVATION_NS: i64 = 4_000_000;
/// Upper bound on adaptive playout delay (65ms) to keep interactive remote control snappy.
pub const PLAYOUT_MAX_DELAY_NS: i64 = 65_000_000;
/// Tighter upper bound on adaptive playout delay (20ms, ~1.2 frames @ 60Hz) when gamepad
/// ultra-low-latency mode is active on a jittery WAN/5G link: keeps clean LAN strictly 0.0ms
/// (`peak_jitter < 4ms`) while absorbing WAN arrival jitter instead of exposing raw stutter.
pub const PLAYOUT_ULL_MAX_DELAY_NS: i64 = 20_000_000;
/// Tight schedule-ahead horizon (24ms) in gamepad ULL mode so early-jittered frames never stack
/// past 24ms ahead of arrival.
pub const PLAYOUT_ULL_MAX_SCHEDULE_AHEAD_NS: i64 = 24_000_000;
/// Adaptive audio ring target bounds (ms): keeps LAN/USB ultra-tight (`8..=12ms`) while giving
/// jittery WAN links receiving `20ms` WASAPI bursts enough cushion (`up to 70ms`) for 0 underruns.
pub const AUDIO_ADAPTIVE_MIN_TARGET_MS: usize = 8;
pub const AUDIO_ADAPTIVE_MAX_TARGET_MS: usize = 70;

/// Single-source-of-truth adaptive audio ring target watermark (ms) shared across Android AAudio
/// and closed-loop simulation tests:
/// - Clean LAN/USB (`jitter <= 2ms`, `10ms` cadence): `8..=12ms` (zero added latency tax).
/// - WAN/5G with `20ms` host WASAPI bursts + arrival jitter: scales smoothly with
///   `burst_cadence_ms + 2.4 * ewma_jitter_ms` up to `70ms`, preventing underrun storms.
pub fn compute_adaptive_audio_target_ms(ewma_jitter_ms: f32, burst_cadence_ms: f32) -> usize {
    let jitter = if ewma_jitter_ms.is_finite() {
        ewma_jitter_ms.max(0.0)
    } else {
        0.0
    };
    let cadence = if burst_cadence_ms.is_finite() {
        burst_cadence_ms.clamp(0.0, 40.0)
    } else {
        0.0
    };
    let burst_floor = if cadence >= 15.0 && jitter >= 3.0 {
        cadence * 1.15
    } else {
        0.0
    };
    let raw = (AUDIO_ADAPTIVE_MIN_TARGET_MS as f32 + burst_floor + jitter * 2.4).round();
    raw.clamp(
        AUDIO_ADAPTIVE_MIN_TARGET_MS as f32,
        AUDIO_ADAPTIVE_MAX_TARGET_MS as f32,
    ) as usize
}

/// Adaptive headroom above `target_ms` before soft catch-up trimming engages:
/// - Clean LAN/USB (`jitter < 3ms`): stays tight (`25ms`, zero added latency).
/// - Jittery WAN + `20ms` WASAPI bursts: widens to absorb peak-to-peak early/late swings so
///   an early burst is NEVER trimmed right before a late burst arrives (preventing underruns!).
pub fn compute_adaptive_audio_soft_catchup_extra_ms(
    ewma_jitter_ms: f32,
    burst_cadence_ms: f32,
) -> usize {
    let jitter = if ewma_jitter_ms.is_finite() {
        ewma_jitter_ms.max(0.0)
    } else {
        0.0
    };
    let cadence = if burst_cadence_ms.is_finite() {
        burst_cadence_ms.clamp(0.0, 40.0)
    } else {
        0.0
    };
    if jitter < 3.0 {
        return 25;
    }
    (cadence + jitter * 2.0).round().clamp(25.0, 65.0) as usize
}
/// Maximum lookahead horizon (80ms) ahead of `now_ns` when scheduling burst presentations.
pub const PLAYOUT_MAX_SCHEDULE_AHEAD_NS: i64 = 80_000_000;
/// Idle / discontinuity threshold (250ms) that cleanly re-anchors PTS-to-wall-clock mapping.
pub const PLAYOUT_IDLE_RESET_GAP_NS: i64 = 250_000_000;
/// Active user input window (5s) during which moderate jitter (`< 20ms`) bypasses playout delay.
pub const PLAYOUT_INTERACTIVE_INPUT_WINDOW_NS: i64 = 5_000_000_000;
/// Peak jitter ceiling (20ms) under which active interactive input bypasses playout smoothing.
pub const PLAYOUT_INTERACTIVE_MAX_JITTER_NS: f64 = 20_000_000.0;
/// Wall-clock exponential half-life (250ms) for peak arrival jitter decay across all frame rates.
pub const PLAYOUT_JITTER_HALF_LIFE_NS: f64 = 250_000_000.0;
/// Minimum clamped stream cadence estimate (fps).
pub const PLAYOUT_MIN_CADENCE_FPS: u32 = 15;
/// Maximum clamped stream cadence estimate (fps).
pub const PLAYOUT_MAX_CADENCE_FPS: u32 = 120;
/// Minimum valid single-frame PTS delta accepted into the cadence estimator (~166 fps).
const CADENCE_MIN_SAMPLE_NS: i64 = 6_000_000;
/// Maximum valid single-frame PTS delta accepted into the cadence estimator (~10 fps).
const CADENCE_MAX_SAMPLE_NS: i64 = 100_000_000;
/// Minimum clamped cadence frame interval (120 fps = 8.333ms).
const CADENCE_MIN_INTERVAL_NS: f64 = 1_000_000_000.0 / PLAYOUT_MAX_CADENCE_FPS as f64;
/// Maximum clamped cadence frame interval (15 fps = 66.667ms).
const CADENCE_MAX_INTERVAL_NS: f64 = 1_000_000_000.0 / PLAYOUT_MIN_CADENCE_FPS as f64;
/// Minimum decoded backlog depth before stale-frame display drop can trigger.
pub const PLAYOUT_STALE_DROP_MIN_BACKLOG: usize = 2;
/// Floor/ceiling for stale decoded frame age budget (ms).
const PLAYOUT_STALE_BUDGET_MIN_MS: u32 = 40;
const PLAYOUT_STALE_BUDGET_MAX_MS: u32 = 140;

const CADENCE_WINDOW_LEN: usize = 5;

#[derive(Debug, Clone)]
pub struct AdaptivePlayoutPacer {
    initial_fps: u32,
    has_last: bool,
    last_arrival_ns: i64,
    last_pts_us: u64,
    peak_jitter_ns: f64,
    anchor_arrival_ns: i64,
    anchor_pts_us: u64,
    last_scheduled_render_ns: i64,
    cadence_window: [i64; CADENCE_WINDOW_LEN],
    cadence_window_len: usize,
    cadence_window_cursor: usize,
    cadence_samples: u64,
    cadence_interval_ns: f64,
}

impl Default for AdaptivePlayoutPacer {
    fn default() -> Self {
        Self::new(60)
    }
}

impl AdaptivePlayoutPacer {
    pub fn new(initial_fps: u32) -> Self {
        let clamped_fps = normalize_fps(initial_fps);
        Self {
            initial_fps: clamped_fps,
            has_last: false,
            last_arrival_ns: 0,
            last_pts_us: 0,
            peak_jitter_ns: 0.0,
            anchor_arrival_ns: 0,
            anchor_pts_us: 0,
            last_scheduled_render_ns: 0,
            cadence_window: [0; CADENCE_WINDOW_LEN],
            cadence_window_len: 0,
            cadence_window_cursor: 0,
            cadence_samples: 0,
            cadence_interval_ns: 1_000_000_000.0 / f64::from(clamped_fps),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.initial_fps);
    }

    pub fn peak_jitter_ms(&self) -> f64 {
        self.peak_jitter_ns / 1_000_000.0
    }

    pub fn target_playout_delay_ms(&self) -> u32 {
        if self.peak_jitter_ns < PLAYOUT_JITTER_ACTIVATION_NS as f64 {
            return 0;
        }
        let delay_ns = ((self.peak_jitter_ns * 1.15) as i64).clamp(0, PLAYOUT_MAX_DELAY_NS);
        (delay_ns / 1_000_000) as u32
    }

    /// Active age threshold (ms) above which an excess decoded display frame (`backlog > 2`)
    /// is considered stale and safe to skip so rendering catches up to live input.
    pub fn target_stale_budget_ms(&self) -> u32 {
        let playout_delay_ms = self.target_playout_delay_ms();
        let frame_interval_ms = (self.cadence_interval_ns / 1_000_000.0).round() as u32;
        playout_delay_ms
            .saturating_add(frame_interval_ms.saturating_mul(2))
            .clamp(PLAYOUT_STALE_BUDGET_MIN_MS, PLAYOUT_STALE_BUDGET_MAX_MS)
    }

    /// Returns the dynamically estimated stream cadence in FPS, clamped to `[15, 120]`.
    pub fn estimated_cadence_fps(&self) -> u32 {
        let fps = (1_000_000_000.0 / self.cadence_interval_ns.max(1.0)).round() as u32;
        fps.clamp(PLAYOUT_MIN_CADENCE_FPS, PLAYOUT_MAX_CADENCE_FPS)
    }

    /// Computes an optional presentation timestamp (ns) for the decoded frame.
    ///
    /// Returns `None` on clean low-jitter paths (`peak_jitter < 4ms`) and on initial /
    /// post-idle re-anchor frames so callers present immediately with `0.0ms` added tax.
    pub fn compute_render_timestamp_ns(
        &mut self,
        now_ns: i64,
        frame_pts_us: u64,
        fallback_fps: u32,
    ) -> Option<i64> {
        self.compute_render_timestamp_ns_with_mode(now_ns, frame_pts_us, fallback_fps, false, 0)
    }

    /// Mode-aware variant supporting ultra-low-latency bypass (`ultra_low_latency == true`) and
    /// active interactive input bypass (`now - last_user_input < 5s && peak_jitter < 20ms`),
    /// returning `None` for immediate 0.0ms presentation while still maintaining wall-clock
    /// jitter/cadence tracking.
    pub fn compute_render_timestamp_ns_with_mode(
        &mut self,
        now_ns: i64,
        frame_pts_us: u64,
        fallback_fps: u32,
        ultra_low_latency: bool,
        last_user_input_ns: i64,
    ) -> Option<i64> {
        let dt_pts_ns = if self.has_last {
            frame_pts_us
                .checked_sub(self.last_pts_us)
                .and_then(|us| us.checked_mul(1_000))
                .and_then(|ns| i64::try_from(ns).ok())
                .unwrap_or(0)
        } else {
            0
        };
        let dt_arrival_ns = if self.has_last {
            now_ns.saturating_sub(self.last_arrival_ns)
        } else {
            0
        };

        if !self.has_last
            || !(0..=PLAYOUT_IDLE_RESET_GAP_NS).contains(&dt_arrival_ns)
            || dt_pts_ns <= 0
            || dt_pts_ns > PLAYOUT_IDLE_RESET_GAP_NS
        {
            if self.has_last {
                self.decay_peak_jitter(dt_arrival_ns);
            }
            self.has_last = true;
            self.anchor_arrival_ns = now_ns;
            self.anchor_pts_us = frame_pts_us;
            self.last_scheduled_render_ns = 0;
            self.last_arrival_ns = now_ns;
            self.last_pts_us = frame_pts_us;
            return None;
        }

        // Update real stream cadence from valid per-frame PTS deltas (ignores idle gaps).
        self.observe_pts_interval(dt_pts_ns);

        // Apply wall-clock exponential half-life decay (~250ms) independent of 30/60/120fps.
        self.decay_peak_jitter(dt_arrival_ns);
        let excess_ns = (dt_arrival_ns - dt_pts_ns).max(0);
        self.peak_jitter_ns = (excess_ns as f64)
            .max(self.peak_jitter_ns)
            .min(PLAYOUT_MAX_DELAY_NS as f64);
        self.last_arrival_ns = now_ns;
        self.last_pts_us = frame_pts_us;

        // Zero-tax LAN/USB invariant: clean low-jitter paths ALWAYS present immediately with 0.0ms
        // delay (including gamepad `ultra_low_latency` mode!).
        if self.peak_jitter_ns < PLAYOUT_JITTER_ACTIVATION_NS as f64 {
            self.last_scheduled_render_ns = now_ns;
            return None;
        }

        // Active desktop interactive input bypass: on moderate jitter (< 20ms) without gamepad
        // ULL smoothing needed, keep cursor dragging ultra-direct.
        let interactive_recent = last_user_input_ns > 0
            && now_ns.saturating_sub(last_user_input_ns) < PLAYOUT_INTERACTIVE_INPUT_WINDOW_NS;
        if !ultra_low_latency
            && interactive_recent
            && self.peak_jitter_ns < PLAYOUT_INTERACTIVE_MAX_JITTER_NS
        {
            self.last_scheduled_render_ns = now_ns;
            return None;
        }

        // In gamepad `ultra_low_latency` mode on a genuinely jittery WAN/5G link (`peak >= 4ms`),
        // apply a tightly bounded 20ms smoothing cushion instead of 0.0ms raw jitter pass-through.
        let playout_delay_ns = if ultra_low_latency {
            (self.peak_jitter_ns as i64).clamp(0, PLAYOUT_ULL_MAX_DELAY_NS)
        } else {
            ((self.peak_jitter_ns * 1.15) as i64).clamp(0, PLAYOUT_MAX_DELAY_NS)
        };
        let pts_offset_ns = frame_pts_us
            .checked_sub(self.anchor_pts_us)
            .and_then(|us| us.checked_mul(1_000))
            .and_then(|ns| i64::try_from(ns).ok())
            .unwrap_or(0);
        // True min-transit anchor tracking: pull `anchor_arrival_ns` down immediately whenever an
        // on-time/early frame proves a lower transit baseline, preventing a single late spike from
        // permanently ratcheting playout delay to the 24ms/80ms ceiling!
        let min_transit_anchor_ns = now_ns.saturating_sub(pts_offset_ns);
        if min_transit_anchor_ns < self.anchor_arrival_ns {
            self.anchor_arrival_ns = min_transit_anchor_ns;
        }
        let mut pts_target_ns = self
            .anchor_arrival_ns
            .saturating_add(pts_offset_ns)
            .saturating_add(playout_delay_ns);
        if pts_target_ns < now_ns {
            // Render late frame immediately while nudging `anchor_arrival_ns` up by at most 1.5ms
            // (absorbing gradual clock skew without snapping the baseline up by +40ms on one stall).
            let late_by_ns = now_ns.saturating_sub(pts_target_ns);
            self.anchor_arrival_ns = self
                .anchor_arrival_ns
                .saturating_add(late_by_ns.min(1_500_000));
            pts_target_ns = now_ns;
        }

        let effective_interval_ns = self.effective_frame_interval_ns(fallback_fps);
        let min_interval_ns = (effective_interval_ns.max(0).saturating_mul(85)) / 100;
        let min_spaced_ns = if self.last_scheduled_render_ns > 0 {
            self.last_scheduled_render_ns
                .saturating_add(min_interval_ns)
        } else {
            now_ns
        };
        let max_ahead_ns = if ultra_low_latency {
            PLAYOUT_ULL_MAX_SCHEDULE_AHEAD_NS
        } else {
            PLAYOUT_MAX_SCHEDULE_AHEAD_NS
        };
        let scheduled_ns = now_ns
            .max(pts_target_ns.max(min_spaced_ns))
            .min(now_ns.saturating_add(max_ahead_ns));
        self.last_scheduled_render_ns = scheduled_ns;
        Some(scheduled_ns)
    }

    /// Returns `true` when an already-decoded display queue has accumulated more than 2 frames
    /// and the candidate frame's age exceeds the active playout budget, allowing smooth catch-up
    /// without ever dropping encoded reference frames ahead of the decoder.
    pub fn should_drop_stale_decoded_frame(
        &self,
        backlog_frames: usize,
        frame_age_ms: u32,
    ) -> bool {
        backlog_frames > PLAYOUT_STALE_DROP_MIN_BACKLOG
            && frame_age_ms > self.target_stale_budget_ms()
    }

    fn decay_peak_jitter(&mut self, dt_arrival_ns: i64) {
        if self.peak_jitter_ns <= 0.0 {
            self.peak_jitter_ns = 0.0;
            return;
        }
        if dt_arrival_ns > 0 {
            let exponent =
                -std::f64::consts::LN_2 * (dt_arrival_ns as f64) / PLAYOUT_JITTER_HALF_LIFE_NS;
            self.peak_jitter_ns *= exponent.exp();
            if self.peak_jitter_ns < 1_000.0 {
                self.peak_jitter_ns = 0.0;
            }
        } else if dt_arrival_ns < 0 {
            self.peak_jitter_ns *= 0.5;
        }
    }

    fn observe_pts_interval(&mut self, dt_pts_ns: i64) {
        if !(CADENCE_MIN_SAMPLE_NS..=CADENCE_MAX_SAMPLE_NS).contains(&dt_pts_ns) {
            return;
        }
        self.cadence_window[self.cadence_window_cursor] = dt_pts_ns;
        self.cadence_window_cursor = (self.cadence_window_cursor + 1) % CADENCE_WINDOW_LEN;
        if self.cadence_window_len < CADENCE_WINDOW_LEN {
            self.cadence_window_len += 1;
        }
        self.cadence_samples = self.cadence_samples.saturating_add(1);

        let mut sorted = [0i64; CADENCE_WINDOW_LEN];
        sorted[..self.cadence_window_len]
            .copy_from_slice(&self.cadence_window[..self.cadence_window_len]);
        sorted[..self.cadence_window_len].sort_unstable();
        let median_ns = (sorted[self.cadence_window_len / 2] as f64)
            .clamp(CADENCE_MIN_INTERVAL_NS, CADENCE_MAX_INTERVAL_NS);

        if self.cadence_samples <= 3 {
            // Fast initial lock onto real stream cadence (e.g. 120Hz device viewing 30fps host).
            self.cadence_interval_ns = median_ns;
        } else {
            self.cadence_interval_ns = (0.65 * self.cadence_interval_ns + 0.35 * median_ns)
                .clamp(CADENCE_MIN_INTERVAL_NS, CADENCE_MAX_INTERVAL_NS);
        }
    }

    fn effective_frame_interval_ns(&self, fallback_fps: u32) -> i64 {
        if self.cadence_samples > 0 {
            self.cadence_interval_ns.round() as i64
        } else {
            let fps = normalize_fps(fallback_fps);
            (1_000_000_000i64) / i64::from(fps)
        }
    }
}

fn normalize_fps(fps: u32) -> u32 {
    if fps == 0 {
        60
    } else {
        fps.clamp(PLAYOUT_MIN_CADENCE_FPS, PLAYOUT_MAX_CADENCE_FPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playout_pacer_zero_tax_on_clean_lan_and_usb() {
        let mut pacer = AdaptivePlayoutPacer::new(120);
        let base_ns = 10_000_000_000i64;
        for i in 0..60i64 {
            let pts_us = (i as u64) * 8_333;
            let jitter_ns = if i % 2 == 0 { 1_000_000 } else { -1_000_000 }; // <= 2ms
            let now_ns = base_ns + i * 8_333_000 + jitter_ns;
            assert_eq!(
                pacer.compute_render_timestamp_ns(now_ns, pts_us, 120),
                None,
                "clean LAN/USB frame #{i} (peak_jitter={:.2}ms) must return None (0.0ms tax)",
                pacer.peak_jitter_ms()
            );
        }
        assert_eq!(pacer.estimated_cadence_fps(), 120);
        assert_eq!(pacer.target_playout_delay_ms(), 0);
    }

    #[test]
    fn playout_pacer_wall_clock_half_life_matches_across_30_60_120fps() {
        let mut final_peaks = Vec::new();
        for fps in [30u32, 60, 120] {
            let mut pacer = AdaptivePlayoutPacer::new(fps);
            let interval_us = (1_000_000u64) / u64::from(fps);
            let interval_ns = (interval_us as i64) * 1_000;
            let mut now_ns = 1_000_000_000i64;
            let mut pts_us = 0u64;

            // Anchor + one clean frame.
            assert_eq!(pacer.compute_render_timestamp_ns(now_ns, pts_us, fps), None);
            now_ns += interval_ns;
            pts_us += interval_us;
            assert_eq!(pacer.compute_render_timestamp_ns(now_ns, pts_us, fps), None);

            // Inject a 50ms cellular stall.
            now_ns += interval_ns + 50_000_000;
            pts_us += interval_us;
            assert!(
                pacer
                    .compute_render_timestamp_ns(now_ns, pts_us, fps)
                    .is_some()
            );
            assert!((pacer.peak_jitter_ms() - 50.0).abs() < 0.2);

            // Advance exactly ~250ms of clean steady frames at this FPS.
            let frames_250ms = ((250_000_000.0 / interval_ns as f64).round() as i64).max(1);
            let start_ns = now_ns;
            for _ in 0..frames_250ms {
                now_ns += interval_ns;
                pts_us += interval_us;
                let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, fps);
            }
            let elapsed_ms = (now_ns - start_ns) as f64 / 1_000_000.0;
            let expected_ms = 50.0 * 0.5_f64.powf(elapsed_ms / 250.0);
            assert!(
                (pacer.peak_jitter_ms() - expected_ms).abs() < 0.5,
                "fps={fps}: expected peak ~{expected_ms:.2}ms after {elapsed_ms:.1}ms, got {:.2}ms",
                pacer.peak_jitter_ms()
            );
            final_peaks.push(pacer.peak_jitter_ms());
        }
        // 30fps, 60fps, and 120fps must decay nearly identically over the same ~250ms wall clock!
        let max_p = final_peaks
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let min_p = final_peaks.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(
            max_p - min_p < 2.5,
            "wall-clock decay must match across 30/60/120fps, got {final_peaks:?}"
        );
    }

    #[test]
    fn playout_pacer_30fps_stream_on_120hz_device_uses_dynamic_30fps_spacing() {
        let mut pacer = AdaptivePlayoutPacer::new(120);
        let mut now_ns = 5_000_000_000i64;
        let mut pts_us = 0u64;
        let step_us = 33_333u64;
        let step_ns = 33_333_000i64;

        // Warm cadence on clean 30fps frames while passing fallback_fps=120.
        for _ in 0..5 {
            let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, 120);
            now_ns += step_ns;
            pts_us += step_us;
        }
        assert_eq!(pacer.estimated_cadence_fps(), 30);

        // Stall 50ms, then deliver 3 bunched frames 1ms apart.
        now_ns += 50_000_000;
        let t0 = pacer
            .compute_render_timestamp_ns(now_ns, pts_us, 120)
            .expect("stall activates pacer");
        pts_us += step_us;
        now_ns += 1_000_000;
        let t1 = pacer
            .compute_render_timestamp_ns(now_ns, pts_us, 120)
            .expect("burst frame 1 paced");
        pts_us += step_us;
        now_ns += 1_000_000;
        let t2 = pacer
            .compute_render_timestamp_ns(now_ns, pts_us, 120)
            .expect("burst frame 2 paced");

        // Must space at ~0.85 * 33.33ms (~28.3ms), NEVER frozen 120Hz 7.08ms!
        assert!(
            t1 - t0 >= 27_000_000,
            "30fps burst gap t1-t0 must be >=27ms (not 7.08ms 120Hz), got {}ms",
            (t1 - t0) / 1_000_000
        );
        assert!(
            t2 - t1 >= 27_000_000,
            "30fps burst gap t2-t1 must be >=27ms (not 7.08ms 120Hz), got {}ms",
            (t2 - t1) / 1_000_000
        );
        assert!(t2 <= now_ns + PLAYOUT_MAX_SCHEDULE_AHEAD_NS);
    }

    #[test]
    fn playout_pacer_stale_decoded_frame_drop_respects_backlog_and_budget() {
        let mut pacer = AdaptivePlayoutPacer::new(60);
        // Clean 60fps: target budget = max(40, 0 + 34) = 40ms.
        assert!(!pacer.should_drop_stale_decoded_frame(0, 500));
        assert!(!pacer.should_drop_stale_decoded_frame(1, 500));
        assert!(!pacer.should_drop_stale_decoded_frame(2, 500));
        assert!(!pacer.should_drop_stale_decoded_frame(3, 35));
        assert!(pacer.should_drop_stale_decoded_frame(3, 60));

        // During 50ms jitter burst (playout delay ~57ms, budget ~91ms), 60ms frame is kept,
        // while a 120ms stale backlog frame is dropped cleanly.
        let _ = pacer.compute_render_timestamp_ns(1_000_000_000, 0, 60);
        let _ = pacer.compute_render_timestamp_ns(1_066_667_000, 16_667, 60);
        assert!(!pacer.should_drop_stale_decoded_frame(3, 60));
        assert!(pacer.should_drop_stale_decoded_frame(3, 120));

        pacer.reset();
        assert_eq!(pacer.peak_jitter_ms(), 0.0);
        assert_eq!(pacer.estimated_cadence_fps(), 60);
    }

    #[test]
    fn playout_pacer_ull_recovers_from_single_40ms_late_spike_without_24ms_ratchet_peg() {
        let mut pacer = AdaptivePlayoutPacer::new(60);
        let base_ns = 10_000_000_000i64;
        let step_us = 16_667u64;
        let step_ns = 16_667_000i64;

        // Warm 10 clean 60fps frames.
        for i in 0..10i64 {
            let now_ns = base_ns + i * step_ns;
            let _ = pacer.compute_render_timestamp_ns_with_mode(
                now_ns,
                (i as u64) * step_us,
                60,
                true,
                now_ns,
            );
        }

        // Inject ONE +40ms late frame followed by monotonic burst catch-up (e.g. +26ms, +12ms, then
        // on-time with ±3.5ms WAN jitter) so wall clock `now_ns` stays strictly monotonic.
        let spike_i = 10i64;
        let mut last_now = base_ns + 9 * step_ns;
        let mut tail_delays_ms = Vec::new();
        for k in 0..=60i64 {
            let idx = spike_i + k;
            let lateness_ns = match k {
                0 => 40_000_000,
                1 => 26_000_000,
                2 => 12_000_000,
                _ if k % 2 == 0 => 3_500_000,
                _ => -3_500_000,
            };
            let now_ns = (base_ns + idx * step_ns + lateness_ns).max(last_now + 1_000_000);
            last_now = now_ns;
            let scheduled = pacer
                .compute_render_timestamp_ns_with_mode(
                    now_ns,
                    (idx as u64) * step_us,
                    60,
                    true,
                    now_ns,
                )
                .unwrap_or(now_ns);
            if k >= 45 {
                tail_delays_ms.push((scheduled - now_ns).max(0) as f64 / 1_000_000.0);
            }
        }
        let max_tail = tail_delays_ms.iter().copied().fold(0.0f64, f64::max);
        assert!(
            max_tail <= 9.0,
            "ULL playout remained ratcheted after single +40ms late spike: max tail delay = {max_tail:.1}ms (> 9.0ms)"
        );
    }
}
