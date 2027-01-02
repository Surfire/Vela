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
/// Maximum upward anchor nudge (1.5ms) applied on a late frame to absorb gradual clock skew
/// without ratcheting playout delay on isolated network stalls.
pub const PLAYOUT_MAX_LATE_ANCHOR_NUDGE_NS: i64 = 1_500_000;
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
/// jittery WAN/5G links receiving `20ms` WASAPI bursts + 35–55ms radio spikes enough cushion
/// (`up to 85ms`) for 0 repeated underruns.
pub const AUDIO_ADAPTIVE_MIN_TARGET_MS: usize = 8;
pub const AUDIO_ADAPTIVE_MAX_TARGET_MS: usize = 85;
/// Wall-clock exponential half-life (20s) for WAN peak arrival jitter and underrun cushion decay:
/// prevents 100 pkt/s 1/16 EWMA (~160ms tau) from forgetting 5G scheduling spikes within <1s and
/// trimming ring cushion back down to ~25ms between spikes.
pub const AUDIO_PEAK_JITTER_HALF_LIFE_MS: f32 = 20_000.0;
/// Fast clean-LAN recovery half-life (1.5s) applied ONLY after sustained clean low-jitter arrivals
/// (`ewma_jitter < 2.5ms`, zero new late spikes / underruns for `>= 5.5s`) prove a cold-start IDR
/// burst or isolated Wi-Fi hiccup was a one-off event rather than recurring 5G spikes every 2–5s.
pub const AUDIO_CLEAN_LAN_RECOVERY_HALF_LIFE_MS: f32 = 1_500.0;
/// Consecutive clean low-jitter dwell (5.5s > 5G 2.5–5.0s spike interval) required before decaying
/// an isolated one-off startup spike/underrun cushion back to clean-LAN latency.
pub const AUDIO_CLEAN_LAN_RECOVERY_DWELL_MS: u64 = 5_500;
/// Sustained zero-underrun dwell (15s) required before decaying underrun-induced ring cushion on
/// recurring WAN/jittery paths (or before clearing recurring-episode memory on clean LAN roam).
pub const AUDIO_UNDERRUN_HOLD_MS: u64 = 15_000;
/// Sustained clean low-jitter dwell (8.0s > 5G 2.5–4.5s spike intervals) required before decaying
/// a multi-episode burst cushion back toward clean-LAN latency (e.g. after Wi-Fi video burst drops
/// settle) at [`AUDIO_MULTI_EPISODE_CLEAN_RECOVERY_HALF_LIFE_MS`].
pub const AUDIO_MULTI_EPISODE_CLEAN_RECOVERY_DWELL_MS: u64 = 8_000;
/// Smooth recovery half-life (3.5s) applied after sustained clean LAN arrivals (`>= 8.0s` zero
/// spikes, zero underruns, `ewma_jitter < 2.5ms`) following multiple burst episodes so ring depth
/// recovers in ~15s instead of remaining bloated near 80–100ms for 60–90s.
pub const AUDIO_MULTI_EPISODE_CLEAN_RECOVERY_HALF_LIFE_MS: f32 = 3_500.0;
/// Upper bound (`95ms`) on `target_ms + soft_catchup_extra_ms` so a high adaptive target
/// (`65–85ms`) never stacks another `+55ms` headroom on top (`140ms`) and leaves a `100ms` post-
/// burst ring spike stuck without engaging smooth soft catch-up.
pub const AUDIO_MAX_SOFT_CATCHUP_MS: usize = 95;
/// Minimum separation (1.5s) between late-spike/underrun events to count as distinct recurring
/// episodes rather than one single startup IDR burst cluster.
const AUDIO_SPIKE_CLUSTER_MS: u64 = 1_500;
/// Window (20s) within which a second distinct spike/underrun episode confirms recurring WAN
/// instability (locking in the full 20s slow-decay half-life + 15s underrun hold).
const AUDIO_RECURRING_SPIKE_WINDOW_MS: u64 = 20_000;
/// Clean-LAN EWMA jitter ceiling (ms) below which sustained zero-spike arrivals qualify as clean
/// LAN/USB for tight soft-catchup headroom and isolated-spike fast recovery.
const AUDIO_CLEAN_LAN_MAX_EWMA_JITTER_MS: f32 = 2.5;

/// Single-source-of-truth adaptive audio ring target watermark (ms) shared across Android AAudio
/// and closed-loop simulation tests:
/// - Clean LAN/USB (`jitter <= 2ms`, `10ms` cadence): `8..=12ms` (zero added latency tax).
/// - WAN/5G with `20ms` host WASAPI bursts + arrival jitter: scales smoothly with
///   `burst_cadence_ms + 2.4 * effective_jitter_ms` up to `85ms`, preventing underrun storms.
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
/// - Clean LAN/USB (`jitter < 2.5ms`): tightly matched to native host packet cadence (`12ms` for
///   10ms Windows frames -> soft catch-up at `20–24ms`; `20ms` for 20ms macOS chunks -> soft
///   catch-up at `28–32ms`), eliminating 45–64ms clean-LAN ring drift while never starving normal
///   cadence arrivals.
/// - Moderate transition (`2.5ms <= jitter < 3.0ms`): smoothly widens (`16..=25ms`).
/// - Jittery WAN + `20ms` WASAPI bursts (`jitter >= 3.0ms`): widens (`28..=55ms`) to absorb
///   peak-to-peak early/late swings so an early burst is NEVER trimmed right before a late burst
///   arrives (preventing underruns!).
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
    if jitter < AUDIO_CLEAN_LAN_MAX_EWMA_JITTER_MS {
        return cadence.round().clamp(12.0, 20.0) as usize;
    }
    if jitter < 3.0 {
        return (cadence + 4.0).round().clamp(16.0, 25.0) as usize;
    }
    // Cap at 55ms so `soft_ms = target + soft_extra` ALWAYS stays >= 20ms below
    // `HARD_TRIM_EXTRA_MS = 75ms`, preserving smooth 3% linear-decimation catchup before hard-trim.
    (cadence + jitter * 1.8).round().clamp(28.0, 55.0) as usize
}

/// Shared wall-clock adaptive audio jitter & burst tracker used by BOTH Android `NativeAudioPipeline`
/// (`core/vela-ffi/src/android_aaudio.rs`) and closed-loop exam simulations so production and tests
/// never drift.
///
/// Design invariants:
/// - Clean LAN/USB (`transit_var <= 2ms`, `0` underruns): zero added latency (`8..=12ms` target).
/// - 5G/WAN with `20ms` WASAPI bursts (`2x10ms`) + intermittent `35–55ms` scheduling spikes every
///   2–5s: fast-attack, slow wall-clock decay (`20s` half-life) `peak_late_ms` envelope + `15s`-held
///   `underrun_cushion_ms` hold `target_ms` steady across spike intervals instead of forgetting in
///   `160ms` and decimating the ring back down to `25ms`.
#[derive(Debug, Clone)]
pub struct AdaptiveAudioJitterTracker {
    has_timing: bool,
    last_arrival_ms: u64,
    last_pts_us: u64,
    ewma_jitter_ms: f32,
    peak_late_ms: f32,
    underrun_cushion_ms: f32,
    last_underrun_at_ms: Option<u64>,
    burst_cadence_ms: f32,
    had_cadence_sample: bool,
    had_intra_burst_zero_gap: bool,
    clean_lan_dwell_ms: u64,
    last_episode_at_ms: Option<u64>,
    recent_episodes: u8,
}

impl Default for AdaptiveAudioJitterTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveAudioJitterTracker {
    pub fn new() -> Self {
        Self {
            has_timing: false,
            last_arrival_ms: 0,
            last_pts_us: 0,
            ewma_jitter_ms: 0.0,
            peak_late_ms: 0.0,
            underrun_cushion_ms: 0.0,
            last_underrun_at_ms: None,
            burst_cadence_ms: 10.0,
            had_cadence_sample: false,
            had_intra_burst_zero_gap: false,
            clean_lan_dwell_ms: 0,
            last_episode_at_ms: None,
            recent_episodes: 0,
        }
    }

    /// Resets per-stream PTS/arrival anchors across mid-session host audio endpoint switches
    /// while preserving learned network jitter envelopes for the active transport path.
    pub fn reset_stream(&mut self) {
        self.has_timing = false;
        self.last_arrival_ms = 0;
        self.last_pts_us = 0;
        self.had_cadence_sample = false;
        self.had_intra_burst_zero_gap = false;
    }

    /// Fully resets both stream timing and network jitter/underrun envelopes on explicit
    /// transport disconnect, host switch, or path roam so a clean LAN/USB session never inherits
    /// stale 5G/WAN audio cushions.
    pub fn reset_all(&mut self) {
        *self = Self::new();
    }

    pub fn ewma_jitter_ms(&self) -> f32 {
        self.ewma_jitter_ms
    }

    pub fn peak_late_ms(&self) -> f32 {
        self.peak_late_ms
    }

    pub fn underrun_cushion_ms(&self) -> f32 {
        self.underrun_cushion_ms
    }

    pub fn burst_cadence_ms(&self) -> f32 {
        self.burst_cadence_ms
    }

    /// Computes `(target_ms, soft_catchup_extra_ms)` from the combined short-term EWMA,
    /// slow-decay wall-clock peak late envelope, and underrun cushion.
    pub fn watermarks_ms(&self) -> (usize, usize) {
        // Convert peak late spike + underrun cushion into effective jitter scale for the shared
        // formula (`target = 8 + burst_floor + 2.4 * eff_jitter`):
        // - Clean LAN (`ewma <= 2`, `peak == 0`, `underrun == 0`): `eff = ewma` -> `8..=12ms`.
        // - 5G 45ms late spike (`peak ~ 36ms`): `36 * 0.55 = 20ms` -> `8 + 23 + 48 = 79ms`!
        let peak_equiv_jitter = self.peak_late_ms * 0.55;
        let underrun_equiv_jitter = self.underrun_cushion_ms * 0.50;
        let effective_jitter = self
            .ewma_jitter_ms
            .max(peak_equiv_jitter)
            .max(underrun_equiv_jitter)
            + (self.underrun_cushion_ms * 0.25);
        let target_ms = compute_adaptive_audio_target_ms(effective_jitter, self.burst_cadence_ms);
        let raw_soft_extra_ms =
            compute_adaptive_audio_soft_catchup_extra_ms(effective_jitter, self.burst_cadence_ms);
        let min_cadence_extra = self.burst_cadence_ms.round().clamp(12.0, 20.0) as usize;
        let max_extra_for_cap = AUDIO_MAX_SOFT_CATCHUP_MS
            .saturating_sub(target_ms)
            .max(min_cadence_extra);
        let soft_extra_ms = raw_soft_extra_ms.min(max_extra_for_cap);
        (target_ms, soft_extra_ms)
    }

    /// Observes one arriving audio frame and any fresh real-time underrun callbacks, returning
    /// the updated `(target_ms, soft_catchup_extra_ms)` watermarks.
    pub fn observe(
        &mut self,
        pts_us: u64,
        now_ms: u64,
        is_silence_pause: bool,
        underrun_delta: u64,
    ) -> (usize, usize) {
        if is_silence_pause {
            if self.has_timing {
                let dt_wall = now_ms.saturating_sub(self.last_arrival_ms) as f32;
                self.decay_envelopes(now_ms, dt_wall.min(60_000.0));
            }
            self.last_arrival_ms = now_ms;
            self.last_pts_us = pts_us;
            self.has_timing = true;
            return self.watermarks_ms();
        }

        let mut saw_late_spike = false;
        let mut active_dt_ms = 0.0f32;
        if self.has_timing && pts_us > self.last_pts_us {
            let expected_delta_ms = ((pts_us - self.last_pts_us) as f32 / 1000.0).clamp(1.0, 100.0);
            let actual_delta_ms = now_ms.saturating_sub(self.last_arrival_ms) as f32;
            active_dt_ms = actual_delta_ms;
            self.decay_envelopes(now_ms, actual_delta_ms);

            // Seed cadence immediately from native host packet duration (e.g. 20ms macOS chunks)
            // on the first valid interval so clean 20ms LAN doesn't spend 300ms using 10ms headroom.
            if !self.had_cadence_sample {
                self.burst_cadence_ms = expected_delta_ms.clamp(10.0, 40.0);
                self.had_cadence_sample = true;
            }
            // Ignore intra-burst sub-4ms spacing (e.g. two 10ms WASAPI frames crossing a 1ms
            // integer clock tick) so 20ms host bursts never collapse `burst_cadence_ms` below 15ms.
            let min_burst_sample_ms = (expected_delta_ms * 0.5).max(4.0);
            if actual_delta_ms >= min_burst_sample_ms {
                self.burst_cadence_ms =
                    self.burst_cadence_ms * 0.85 + actual_delta_ms.min(40.0) * 0.15;
            } else {
                self.had_intra_burst_zero_gap = true;
            }
            let transit_var = (actual_delta_ms - expected_delta_ms).abs().min(80.0);
            self.ewma_jitter_ms += (transit_var - self.ewma_jitter_ms) / 16.0;

            // Measure late arrival excess strictly above normal inter-burst cadence so clean
            // 20ms WASAPI bursts on LAN (`actual == 20ms`, even on startup bursts 1..4 before
            // `burst_cadence_ms` crosses 15ms!) register `0ms` late excess while real 5G
            // scheduling spikes (`actual == 55..70ms`) immediately lift the slow-decay envelope.
            let nominal_gap_ms = if self.burst_cadence_ms >= 15.0 {
                expected_delta_ms.max(self.burst_cadence_ms)
            } else if self.had_intra_burst_zero_gap {
                (expected_delta_ms * 2.0).max(self.burst_cadence_ms)
            } else {
                expected_delta_ms
            };
            let late_excess_ms = (actual_delta_ms - nominal_gap_ms).clamp(0.0, 75.0);
            if late_excess_ms >= 6.0 {
                saw_late_spike = true;
                if late_excess_ms > self.peak_late_ms {
                    self.peak_late_ms = self.peak_late_ms * 0.20 + late_excess_ms * 0.80;
                }
            }
        }

        self.last_arrival_ms = now_ms;
        self.last_pts_us = pts_us;
        self.has_timing = true;

        if underrun_delta > 0 {
            let delta = underrun_delta.min(4) as f32;
            self.ewma_jitter_ms = (self.ewma_jitter_ms + delta * 3.0).min(30.0);
            self.underrun_cushion_ms = (self.underrun_cushion_ms + delta * 8.0).min(48.0);
            self.last_underrun_at_ms = Some(now_ms);
        }

        if saw_late_spike || underrun_delta > 0 {
            self.clean_lan_dwell_ms = 0;
            self.record_instability_episode(now_ms);
        } else if active_dt_ms > 0.0 {
            if self.ewma_jitter_ms < AUDIO_CLEAN_LAN_MAX_EWMA_JITTER_MS {
                self.clean_lan_dwell_ms = self
                    .clean_lan_dwell_ms
                    .saturating_add(active_dt_ms.min(250.0).round() as u64);
                if self.clean_lan_dwell_ms >= AUDIO_UNDERRUN_HOLD_MS {
                    self.recent_episodes = 0;
                }
            } else {
                self.clean_lan_dwell_ms = 0;
            }
        }

        self.watermarks_ms()
    }

    fn record_instability_episode(&mut self, now_ms: u64) {
        match self.last_episode_at_ms {
            None => {
                self.recent_episodes = 1;
            }
            Some(prev_ms) => {
                let gap = now_ms.saturating_sub(prev_ms);
                if gap > AUDIO_RECURRING_SPIKE_WINDOW_MS {
                    self.recent_episodes = 1;
                } else if gap >= AUDIO_SPIKE_CLUSTER_MS {
                    self.recent_episodes = self.recent_episodes.saturating_add(1).min(8);
                }
            }
        }
        self.last_episode_at_ms = Some(now_ms);
    }

    fn is_isolated_clean_lan_recovery(&self) -> bool {
        self.ewma_jitter_ms < AUDIO_CLEAN_LAN_MAX_EWMA_JITTER_MS
            && self.recent_episodes <= 1
            && self.clean_lan_dwell_ms >= AUDIO_CLEAN_LAN_RECOVERY_DWELL_MS
    }

    fn is_multi_episode_clean_lan_recovery(&self) -> bool {
        self.ewma_jitter_ms < AUDIO_CLEAN_LAN_MAX_EWMA_JITTER_MS
            && self.recent_episodes > 1
            && self.clean_lan_dwell_ms >= AUDIO_MULTI_EPISODE_CLEAN_RECOVERY_DWELL_MS
    }

    fn decay_envelopes(&mut self, now_ms: u64, dt_wall_ms: f32) {
        if dt_wall_ms <= 0.0 {
            return;
        }
        let fast_clean_lan = self.is_isolated_clean_lan_recovery();
        let multi_clean_lan = self.is_multi_episode_clean_lan_recovery();
        let half_life_ms = if fast_clean_lan {
            AUDIO_CLEAN_LAN_RECOVERY_HALF_LIFE_MS
        } else if multi_clean_lan {
            AUDIO_MULTI_EPISODE_CLEAN_RECOVERY_HALF_LIFE_MS
        } else {
            AUDIO_PEAK_JITTER_HALF_LIFE_MS
        };
        let decay = 0.5f32.powf(dt_wall_ms / half_life_ms);
        if self.peak_late_ms > 0.0 {
            self.peak_late_ms *= decay;
            if self.peak_late_ms < 0.5 {
                self.peak_late_ms = 0.0;
            }
        }
        let underrun_can_decay = fast_clean_lan
            || multi_clean_lan
            || self
                .last_underrun_at_ms
                .is_none_or(|t| now_ms.saturating_sub(t) >= AUDIO_UNDERRUN_HOLD_MS);
        if self.underrun_cushion_ms > 0.0 && underrun_can_decay {
            self.underrun_cushion_ms *= decay;
            if self.underrun_cushion_ms < 0.5 {
                self.underrun_cushion_ms = 0.0;
            }
        }
    }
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

/// Fixed-layout C-ABI compatible adaptive playout jitter pacer state (112 bytes, zero padding,
/// zero heap allocations). Shared directly across Rust (`android_ndk_codec.rs`), macOS Swift
/// (`vela_playout_pacer_*`), and cross-platform contract vectors.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AdaptivePlayoutPacer {
    initial_fps: u32,
    has_last: u8,
    cadence_window_len: u8,
    cadence_window_cursor: u8,
    _pad0: u8,
    last_arrival_ns: i64,
    last_pts_us: u64,
    peak_jitter_ns: f64,
    anchor_arrival_ns: i64,
    anchor_pts_us: u64,
    last_scheduled_render_ns: i64,
    cadence_window: [i64; CADENCE_WINDOW_LEN],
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
            has_last: 0,
            cadence_window_len: 0,
            cadence_window_cursor: 0,
            _pad0: 0,
            last_arrival_ns: 0,
            last_pts_us: 0,
            peak_jitter_ns: 0.0,
            anchor_arrival_ns: 0,
            anchor_pts_us: 0,
            last_scheduled_render_ns: 0,
            cadence_window: [0; CADENCE_WINDOW_LEN],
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

    /// Returns the active min-transit wall-clock anchor (ns) for diagnostics and contract tests.
    pub fn anchor_arrival_ns(&self) -> i64 {
        self.anchor_arrival_ns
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
        self.compute_render_timestamp_ns_full(
            now_ns,
            now_ns,
            frame_pts_us,
            fallback_fps,
            ultra_low_latency,
            last_user_input_ns,
        )
    }

    /// Full variant decoupling post-decode render clock `now_ns` from network `arrival_ns` so
    /// decoder latency jitter alone never pollutes network arrival jitter estimation.
    pub fn compute_render_timestamp_ns_full(
        &mut self,
        now_ns: i64,
        arrival_ns: i64,
        frame_pts_us: u64,
        fallback_fps: u32,
        ultra_low_latency: bool,
        last_user_input_ns: i64,
    ) -> Option<i64> {
        let has_last = self.has_last != 0;
        let dt_pts_ns = if has_last {
            frame_pts_us
                .checked_sub(self.last_pts_us)
                .and_then(|us| us.checked_mul(1_000))
                .and_then(|ns| i64::try_from(ns).ok())
                .unwrap_or(0)
        } else {
            0
        };
        let dt_arrival_ns = if has_last {
            arrival_ns.saturating_sub(self.last_arrival_ns)
        } else {
            0
        };

        if !has_last
            || !(0..=PLAYOUT_IDLE_RESET_GAP_NS).contains(&dt_arrival_ns)
            || dt_pts_ns <= 0
            || dt_pts_ns > PLAYOUT_IDLE_RESET_GAP_NS
        {
            if has_last {
                self.decay_peak_jitter(dt_arrival_ns);
            }
            self.has_last = 1;
            self.anchor_arrival_ns = now_ns;
            self.anchor_pts_us = frame_pts_us;
            self.last_scheduled_render_ns = 0;
            self.last_arrival_ns = arrival_ns;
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
        self.last_arrival_ns = arrival_ns;
        self.last_pts_us = frame_pts_us;

        // Zero-tax LAN/USB invariant: clean low-jitter paths ALWAYS present immediately with 0.0ms
        // delay (including gamepad `ultra_low_latency` mode!).
        if self.peak_jitter_ns < PLAYOUT_JITTER_ACTIVATION_NS as f64 {
            self.last_scheduled_render_ns = now_ns;
            return None;
        }

        // Active desktop interactive input bypass: on moderate jitter (< 20ms) without gamepad
        // ULL smoothing needed, keep cursor dragging ultra-direct.
        let input_age_ns = now_ns.saturating_sub(last_user_input_ns);
        let interactive_recent = last_user_input_ns > 0
            && (-1_000_000_000..PLAYOUT_INTERACTIVE_INPUT_WINDOW_NS).contains(&input_age_ns);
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
                .saturating_add(late_by_ns.min(PLAYOUT_MAX_LATE_ANCHOR_NUDGE_NS));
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
        let cursor = usize::from(self.cadence_window_cursor) % CADENCE_WINDOW_LEN;
        self.cadence_window[cursor] = dt_pts_ns;
        self.cadence_window_cursor = ((cursor + 1) % CADENCE_WINDOW_LEN) as u8;
        let win_len = if usize::from(self.cadence_window_len) < CADENCE_WINDOW_LEN {
            self.cadence_window_len = self.cadence_window_len.saturating_add(1);
            usize::from(self.cadence_window_len)
        } else {
            CADENCE_WINDOW_LEN
        };
        self.cadence_samples = self.cadence_samples.saturating_add(1);

        let mut sorted = [0i64; CADENCE_WINDOW_LEN];
        sorted[..win_len].copy_from_slice(&self.cadence_window[..win_len]);
        sorted[..win_len].sort_unstable();
        let median_ns =
            (sorted[win_len / 2] as f64).clamp(CADENCE_MIN_INTERVAL_NS, CADENCE_MAX_INTERVAL_NS);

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

    #[test]
    fn adaptive_audio_jitter_tracker_holds_5g_spike_cushion_without_lan_tax() {
        // 1. Clean LAN/USB (10ms regular frames, 0ms jitter): strictly 8..=12ms target, tight 12ms soft extra.
        let mut lan = AdaptiveAudioJitterTracker::new();
        let mut target_lan = 0usize;
        let mut soft_lan = 0usize;
        for i in 0..100u64 {
            let (t, s) = lan.observe(i * 10_000, 1_000 + i * 10, false, 0);
            target_lan = t;
            soft_lan = s;
        }
        assert!(
            (AUDIO_ADAPTIVE_MIN_TARGET_MS..=12).contains(&target_lan),
            "clean LAN audio target must stay in 8..=12ms, got {target_lan}ms"
        );
        assert_eq!(
            soft_lan, 12,
            "clean 10ms LAN soft extra must stay tight at 12ms (soft catchup ~20-22ms)"
        );

        // 1b. Clean 20ms macOS LAN (960-frame chunks every 20ms, +/-1ms jitter):
        //     target stays 8..=12ms and soft_extra stays 20ms (soft catchup ~28-32ms, not 49-64ms!).
        let mut mac_lan = AdaptiveAudioJitterTracker::new();
        let mut mac_target = 0usize;
        let mut mac_soft = 0usize;
        for i in 0..100u64 {
            let jitter = if i % 2 == 0 { 0 } else { 1 };
            let (t, s) = mac_lan.observe(i * 20_000, 1_000 + i * 20 + jitter, false, 0);
            mac_target = t;
            mac_soft = s;
        }
        assert!(
            (AUDIO_ADAPTIVE_MIN_TARGET_MS..=12).contains(&mac_target),
            "clean 20ms macOS LAN target must stay in 8..=12ms, got {mac_target}ms"
        );
        assert_eq!(
            mac_soft, 20,
            "clean 20ms macOS LAN soft extra must match 20ms chunk cadence (soft ~28-32ms)"
        );

        // 2. 5G WAN: 20ms WASAPI bursts (2x10ms) with a 45ms scheduling spike every 3.0s.
        //    Old 1/16 packet-count EWMA forgot spikes in <1s and collapsed target back down;
        //    wall-clock slow-decay peak envelope must hold target >= 50ms across the 3s quiet gap!
        let mut wan = AdaptiveAudioJitterTracker::new();
        let mut pts_us = 0u64;
        let mut min_target_after_first_spike = usize::MAX;
        for burst in 0..450u64 {
            // 450 * 20ms = 9.0s (3 spikes at burst 50, 200, 350)
            let base_ms = 1_000 + burst * 20;
            let spike_ms = if burst == 50 || burst == 200 || burst == 350 {
                45
            } else {
                0
            };
            let arr_ms = base_ms + spike_ms;
            for _ in 0..2 {
                let (t, _) = wan.observe(pts_us, arr_ms, false, 0);
                if burst > 50 {
                    min_target_after_first_spike = min_target_after_first_spike.min(t);
                }
                pts_us += 10_000;
            }
        }
        assert!(
            min_target_after_first_spike >= 50,
            "5G 45ms periodic spikes must hold >= 50ms cushion across 3s quiet gaps, dropped to {min_target_after_first_spike}ms"
        );

        // 3. After roaming back to clean 10ms LAN for 90s with zero underruns, cushion decays cleanly.
        let mut clean_now_ms = 20_000u64;
        for _ in 0..9_000u64 {
            pts_us += 10_000;
            clean_now_ms += 10;
            let _ = wan.observe(pts_us, clean_now_ms, false, 0);
        }
        let (recovered_target, _) = wan.watermarks_ms();
        assert!(
            recovered_target <= 15,
            "after 90s clean LAN recovery, target must decay back near LAN baseline (<= 15ms), got {recovered_target}ms"
        );

        // 4. Clean 20ms WASAPI dual-10ms LAN startup MUST keep peak_late_ms == 0.0 (no startup
        //    false pollution before burst_cadence_ms crosses 15ms).
        let mut wasapi_lan = AdaptiveAudioJitterTracker::new();
        let mut p_us = 0u64;
        for burst in 0..20u64 {
            let arr_ms = 1_000 + burst * 20;
            for _ in 0..2 {
                let (_, soft_ex) = wasapi_lan.observe(p_us, arr_ms, false, 0);
                assert!(
                    soft_ex <= 55,
                    "soft_catchup_extra_ms ({soft_ex}) must stay <= 55ms to keep >= 20ms band below HARD_TRIM_EXTRA_MS=75ms"
                );
                p_us += 10_000;
            }
        }
        assert_eq!(
            wasapi_lan.peak_late_ms(),
            0.0,
            "clean 0ms-jitter 20ms WASAPI startup must not pollute peak_late_ms"
        );

        // 5. Explicit reset_all() on roam/flush clears 5G cushions immediately back to LAN baseline.
        let mut roam = AdaptiveAudioJitterTracker::new();
        let _ = roam.observe(0, 1_000, false, 0);
        let _ = roam.observe(10_000, 1_060, false, 2);
        assert!(roam.watermarks_ms().0 >= 50);
        roam.reset_all();
        assert_eq!(roam.peak_late_ms(), 0.0);
        assert_eq!(roam.underrun_cushion_ms(), 0.0);
        assert_eq!(roam.watermarks_ms().0, AUDIO_ADAPTIVE_MIN_TARGET_MS);
    }

    #[test]
    fn adaptive_audio_jitter_tracker_fast_recovers_isolated_lan_startup_spike_without_breaking_5g()
    {
        // Part A: Clean 10ms Windows LAN suffers ONE isolated cold-start IDR burst (45ms late +
        // 3 underruns at t=1s), then runs cleanly for 15s -> must recover back to LAN baseline
        // (target <= 12ms, soft_extra == 12ms) within 15s instead of staying inflated 60-90s!
        let mut win_lan = AdaptiveAudioJitterTracker::new();
        let mut pts_us = 0u64;
        let mut now_ms = 1_000u64;
        for i in 0..100u64 {
            let _ = win_lan.observe(pts_us, now_ms, false, 0);
            pts_us += 10_000;
            now_ms += 10;
            let _ = i;
        }
        // Cold-start IDR burst: 45ms late + 3 underruns.
        now_ms += 45;
        let (burst_t, _) = win_lan.observe(pts_us, now_ms, false, 3);
        assert!(
            burst_t >= 45,
            "isolated startup burst must raise immediate protection cushion, got {burst_t}ms"
        );
        pts_us += 10_000;
        now_ms += 10;

        // First 4.5s stay protected in case a second 5G spike arrives.
        let mut t_at_4s = 0usize;
        for i in 0..1_500u64 {
            let (t, _) = win_lan.observe(pts_us, now_ms, false, 0);
            if i == 400 {
                t_at_4s = t;
            }
            pts_us += 10_000;
            now_ms += 10;
        }
        assert!(
            t_at_4s >= 40,
            "cushion must remain protective during first 4s window in case spikes recur, got {t_at_4s}ms"
        );
        let (recovered_t, recovered_s) = win_lan.watermarks_ms();
        assert!(
            recovered_t <= 12 && recovered_s == 12,
            "isolated clean-LAN startup burst must recover within 15s to target<=12ms/soft=12ms, got target={recovered_t}ms soft={recovered_s}ms"
        );

        // Part B: 20ms single-packet 5G stream with recurring 45ms spikes every 4.5s (0 base jitter
        // between spikes): spike #2 locks in recurring-WAN 20s slow decay so cushion stays >= 45ms!
        let mut recurring_5g = AdaptiveAudioJitterTracker::new();
        let mut p5 = 0u64;
        let mut t5 = 1_000u64;
        let mut min_after_second_spike = usize::MAX;
        for pkt in 0..900u64 {
            // 900 * 20ms = 18.0s; spikes every 225 packets = 4.5s (at 25, 250, 475, 700).
            let spike = if pkt >= 25 && (pkt - 25) % 225 == 0 {
                45
            } else {
                0
            };
            let (t, _) = recurring_5g.observe(p5, t5 + spike, false, 0);
            if pkt > 250 {
                min_after_second_spike = min_after_second_spike.min(t);
            }
            p5 += 20_000;
            t5 += 20;
        }
        assert!(
            min_after_second_spike >= 45,
            "recurring 4.5s 5G spikes must keep >= 45ms cushion across quiet gaps, dropped to {min_after_second_spike}ms"
        );
    }
}
