//! ABR 2.5 adaptive bitrate & frame-rate controller for QUIC Stream-per-Frame video.
//!
//! Improvements over v0.3 / ABR 2.0:
//! - 20-second sliding-window min-RTT baseline (cleanly re-anchors on Wi-Fi <-> 5G roaming).
//! - Packet loss & congestion-event signals from `quinn` / `iroh` `Connection::stats()`.
//! - Sustained-inflation trend window (`consecutive_high_inflation_ticks >= 2` with raw RTT excess)
//!   so isolated 5G radio scheduling spikes (45..110ms) hold bitrate/FPS steady without collapsing
//!   or killing startup ramp, while genuine queuing / extreme spikes (>110ms) back off cleanly.
//! - Fast multiplicative startup ramp on zero-loss paths.
//! - High-FPS (up to 120fps) gated on low queuing inflation + zero loss + bandwidth rather than
//!   a rigid `< 10ms` absolute RTT ceiling, enabling smooth 120fps on clean WAN/Tailscale/5G paths.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrAction {
    pub target_bitrate_kbps: u32,
    pub target_fps: u8,
}

/// Periodic network telemetry snapshot fed into ABR 2.5+.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransportStatsSample {
    pub rtt: Duration,
    pub lost_packets_delta: u64,
    pub sent_packets_delta: u64,
    pub congestion_events_delta: u64,
    /// Current QUIC congestion window in bytes (`0` when unavailable / unconstrained).
    pub cwnd_bytes: u64,
    /// Observed actual send bitrate in kbps over the sampling interval (`None` when not reported;
    /// `Some(0)` represents an active sample with an idle/static screen sending 0 kbps).
    pub actual_send_kbps: Option<u32>,
}

pub const ABR_MIN_KBPS: u32 = 2_000;
pub const ABR_DEFAULT_MAX_KBPS: u32 = 25_000;
pub const ABR_HARD_MAX_KBPS: u32 = 50_000;
pub const ABR_MIN_FPS: u8 = 30;
pub const ABR_DEFAULT_MAX_FPS: u8 = 60;
pub const ABR_HARD_MAX_FPS: u8 = 120;
/// Non-LAN RTT threshold (`>= 15ms`) above which the app-limited guard blocks blind upward
/// bitrate inflation past [`ABR_APP_LIMITED_CEILING_KBPS`]. Ultra-low-RTT LAN/USB (`< 12ms`)
/// remains free to ramp cleanly to 50 Mbps.
pub const ABR_APP_LIMITED_MIN_RTT_MS: f64 = 15.0;
/// Maximum bitrate (`20 Mbps`) an app-limited non-LAN stream may hold/recover to without real
/// video send utilization (`actual_send_kbps >= 45% * current_kbps`).
pub const ABR_APP_LIMITED_CEILING_KBPS: u32 = 20_000;
/// Maximum actual send rate (`250 kbps`) classified as keepalive/idle traffic on non-LAN paths,
/// immunizing static 5G desktops against RRC/DRX radio-sleep RTT spikes.
pub const ABR_KEEPALIVE_IDLE_MAX_KBPS: u32 = 250;
/// Lifetime (`120s`) for remembering a recently observed bottleneck ceiling so static-desktop
/// idle periods do not blindly re-inflate back to 20–50 Mbps and explode on scroll.
pub const ABR_MEASURED_CEILING_TTL: Duration = Duration::from_secs(120);
/// Floor (`6 Mbps`) for the remembered non-LAN idle ramp ceiling so 60fps recovery stays crisp.
pub const ABR_MEASURED_CEILING_MIN_KBPS: u32 = 6_000;
/// Video CWND headroom ratio (`0.85`): reserves 15% of QUIC congestion-window pacing capacity
/// for mouse cursor (`0x16`), `FastInput` (`0x15`), audio, and Stream-0 control so TUN/UDP
/// queues never overflow.
pub const ABR_CWND_VIDEO_HEADROOM_RATIO: f64 = 0.85;

/// Sliding window duration for min-RTT baseline estimation (handles Wi-Fi <-> 5G handoffs).
pub const BASELINE_RTT_WINDOW: Duration = Duration::from_secs(20);
/// Upper byte bound (`8 KiB`, covering BBR's `4 * 1200 B = 4_800 B` `min_cwnd`) below which a
/// single isolated 250ms tick drop (`< prev_cwnd / 2`) is treated as a transient 200ms BBR
/// `ProbeRTT` dip rather than a real link collapse.
pub const ABR_BBR_PROBE_RTT_CWND_MAX_BYTES: u64 = 8 * 1024;
/// Maximum elapsed time (`750ms`) after a healthy active CWND sample during which a single
/// `<= 8 KiB` dip is filtered as a 200ms BBR `ProbeRTT` phase.
pub const ABR_BBR_PROBE_RTT_FILTER_WINDOW: Duration = Duration::from_millis(750);
/// Upper byte bound (`24 KiB`) for zero-loss cold-start CWND grace so initial QUIC `16 KiB`
/// cwnd ticks on an `89–110ms` WAN handshake never immediately slam `12.5 Mbps -> 2 Mbps / 30fps`.
pub const ABR_COLD_START_CWND_GRACE_MAX_BYTES: u64 = 24 * 1024;
/// Maximum number of consecutive zero-loss cold-start `<= 24 KiB` cwnd ticks granted grace before
/// enforcing a genuine finite tiny-CWND cap.
pub const ABR_COLD_START_CWND_GRACE_TICKS: u8 = 2;
/// Refractory cooldown (`750ms`) between loss/congestion multiplicative step-downs so a single
/// 0.5s VideoToolbox VBV scroll burst never cascades `0.70^4` in one second while draining.
pub const ABR_LOSS_BACKOFF_COOLDOWN: Duration = Duration::from_millis(750);
/// Non-LAN (`baseline_rtt >= 15ms`) bitrate threshold (`24 Mbps`) required before promoting from
/// crisp `60fps` to `120fps`, avoiding 120fps uni-stream bursts over finite 5G/TUN pipes.
pub const ABR_NON_LAN_HIGH_FPS_MIN_KBPS: u32 = 24_000;
/// Non-LAN (`baseline_rtt >= 15ms`) bitrate floor (`2.5 Mbps`) below which FPS drops `60 -> 30`.
pub const ABR_NON_LAN_MIN_60FPS_KBPS: u32 = 2_500;
/// Queuing inflation threshold above which sustained congestion triggers multiplicative backoff.
pub const ABR_HIGH_INFLATION_MS: f64 = 45.0;
/// Extreme single-tick queuing inflation threshold triggering immediate multiplicative backoff.
pub const ABR_EXTREME_INFLATION_MS: f64 = 110.0;
/// Consecutive high-inflation ticks required before executing severe `0.70x` backoff.
pub const ABR_SUSTAINED_HIGH_INFLATION_TICKS: u32 = 2;
/// Sliding memory window (`45s`) for detecting repeated congestion hits at the same bitrate band
/// (anti-sawtooth ceiling memory so active gameplay stops slamming 50 Mbps every 5–10 seconds).
pub const ABR_CONGESTION_BAND_MEMORY_WINDOW: Duration = Duration::from_secs(45);
/// Initial soft-ceiling hold duration (`10s`) engaged on the 2nd congestion hit in the same band,
/// doubling exponentially (`10s -> 20s -> 40s -> 60s`) on subsequent repeat hits.
pub const ABR_SOFT_CEILING_INITIAL_HOLD: Duration = Duration::from_secs(10);
/// Upper bound (`60s`) on exponential soft-ceiling hold duration before conservative re-probe.
pub const ABR_SOFT_CEILING_MAX_HOLD: Duration = Duration::from_secs(60);
/// Clean zero-loss active dwell (`20s`) above the soft ceiling required to clear anti-sawtooth memory.
pub const ABR_SOFT_CEILING_CLEAR_CLEAN_DWELL: Duration = Duration::from_secs(20);
/// Floor (`8 Mbps`) below which the anti-sawtooth soft ceiling never latches so low-bitrate
/// recovery after a deep roaming dip is never trapped near `ABR_MIN_KBPS`.
pub const ABR_SOFT_CEILING_MIN_KBPS: u32 = 8_000;

pub struct AbrController {
    min_kbps: u32,
    max_kbps: u32,
    ultra_low_rtt_floor_kbps: u32,
    max_fps: u8,
    current_kbps: u32,
    current_fps: u8,
    baseline_rtt_ms: f64,
    ewma_rtt_ms: f64,
    rtt_window: VecDeque<(Instant, f64)>,
    last_active_cwnd: Option<(Instant, u64)>,
    last_loss_backoff_at: Option<Instant>,
    non_lan_measured_ceiling_kbps: Option<(Instant, u32)>,
    congestion_band_kbps: Option<u32>,
    congestion_hits_in_band: u8,
    last_congestion_hit_at: Option<Instant>,
    last_post_backoff_kbps: u32,
    recovered_since_last_hit: bool,
    soft_ceiling_kbps: Option<u32>,
    soft_ceiling_hold_until: Option<Instant>,
    soft_ceiling_reprobe_clean_since: Option<Instant>,
    stable_ticks: u32,
    consecutive_high_inflation_ticks: u32,
    prev_inflation_ms: f64,
    in_startup_ramp: bool,
    awaiting_media: bool,
    cold_start_cwnd_grace_remaining: u8,
    last_had_loss: bool,
}

impl AbrController {
    pub fn new(initial_kbps: u32) -> Self {
        Self::with_caps(initial_kbps, ABR_DEFAULT_MAX_KBPS, ABR_DEFAULT_MAX_FPS)
    }

    pub fn with_caps(initial_kbps: u32, max_kbps: u32, max_fps: u8) -> Self {
        let clamped_max_kbps = max_kbps.clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS);
        let clamped_max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        let clamped = initial_kbps.clamp(ABR_MIN_KBPS, clamped_max_kbps);
        Self {
            min_kbps: ABR_MIN_KBPS,
            max_kbps: clamped_max_kbps,
            ultra_low_rtt_floor_kbps: 0,
            max_fps: clamped_max_fps,
            current_kbps: clamped,
            current_fps: clamped_max_fps.min(ABR_DEFAULT_MAX_FPS),
            baseline_rtt_ms: 0.0,
            ewma_rtt_ms: 0.0,
            rtt_window: VecDeque::with_capacity(96),
            last_active_cwnd: None,
            last_loss_backoff_at: None,
            non_lan_measured_ceiling_kbps: None,
            congestion_band_kbps: None,
            congestion_hits_in_band: 0,
            last_congestion_hit_at: None,
            last_post_backoff_kbps: 0,
            recovered_since_last_hit: false,
            soft_ceiling_kbps: None,
            soft_ceiling_hold_until: None,
            soft_ceiling_reprobe_clean_since: None,
            stable_ticks: 0,
            consecutive_high_inflation_ticks: 0,
            prev_inflation_ms: 0.0,
            in_startup_ramp: true,
            awaiting_media: true,
            cold_start_cwnd_grace_remaining: ABR_COLD_START_CWND_GRACE_TICKS,
            last_had_loss: false,
        }
    }

    pub fn in_startup_ramp(&self) -> bool {
        self.in_startup_ramp
    }

    pub fn consecutive_high_inflation_ticks(&self) -> u32 {
        self.consecutive_high_inflation_ticks
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn ultra_low_rtt_floor_kbps(&self) -> u32 {
        self.ultra_low_rtt_floor_kbps
    }

    pub fn max_fps(&self) -> u8 {
        self.max_fps
    }

    pub fn baseline_rtt_ms(&self) -> f64 {
        self.baseline_rtt_ms
    }

    pub fn ewma_rtt_ms(&self) -> f64 {
        self.ewma_rtt_ms
    }

    pub fn measured_ceiling_kbps(&self) -> Option<u32> {
        self.non_lan_measured_ceiling_kbps.map(|(_, c)| c)
    }

    /// Returns the active anti-sawtooth soft bitrate ceiling (if engaged after repeated congestion
    /// hits in the same bitrate band).
    pub fn soft_ceiling_kbps(&self) -> Option<u32> {
        self.soft_ceiling_kbps
    }

    /// Returns the number of recent congestion hits recorded in the current bitrate band.
    pub fn congestion_hits_in_band(&self) -> u8 {
        self.congestion_hits_in_band
    }

    pub fn rtt_window_len(&self) -> usize {
        self.rtt_window.len()
    }

    pub fn current_action(&self) -> AbrAction {
        AbrAction {
            target_bitrate_kbps: self.current_kbps,
            target_fps: self.current_fps,
        }
    }

    /// Records an external bottleneck ceiling (e.g. proven `VelaRtc` `acked_receive_kbps`) into
    /// the shared bottleneck memory so returning `VelaRtc -> StreamPerFrame` never blindly inflates
    /// above the pipe's measured throughput during static idle periods.
    pub fn record_external_bottleneck_kbps(&mut self, now: Instant, kbps: u32) {
        if kbps == 0 {
            return;
        }
        let candidate = kbps.clamp(4_000, ABR_APP_LIMITED_CEILING_KBPS);
        let prev = self
            .non_lan_measured_ceiling_kbps
            .filter(|&(ts, _)| now.saturating_duration_since(ts) <= ABR_MEASURED_CEILING_TTL)
            .map(|(_, c)| c);
        self.non_lan_measured_ceiling_kbps =
            Some((now, prev.map_or(candidate, |p| p.min(candidate))));
    }

    /// Seeds the controller's active bitrate and FPS when transitioning from another transport
    /// mode (e.g. `VelaRtc -> StreamPerFrame`) so handoffs inherit the converged rate smoothly
    /// instead of snapping back to a stale pre-RTC bitrate or startup ramp.
    pub fn seed_rate(&mut self, kbps: u32, fps: u8) {
        self.current_kbps = kbps.clamp(self.min_kbps, self.max_kbps);
        self.current_fps = fps.clamp(ABR_MIN_FPS, self.max_fps);
        self.awaiting_media = false;
        self.in_startup_ramp = false;
        self.stable_ticks = 0;
        self.consecutive_high_inflation_ticks = 0;
    }

    /// Fully clears path-specific RTT, EWMA, cwnd, backoff, and ceiling memory while keeping
    /// current `(current_kbps, current_fps)` and re-entering startup ramp.
    pub fn reset_stats_on_roam(&mut self) {
        self.baseline_rtt_ms = 0.0;
        self.ewma_rtt_ms = 0.0;
        self.rtt_window.clear();
        self.last_active_cwnd = None;
        self.last_loss_backoff_at = None;
        self.non_lan_measured_ceiling_kbps = None;
        self.congestion_band_kbps = None;
        self.congestion_hits_in_band = 0;
        self.last_congestion_hit_at = None;
        self.last_post_backoff_kbps = 0;
        self.recovered_since_last_hit = false;
        self.soft_ceiling_kbps = None;
        self.soft_ceiling_hold_until = None;
        self.soft_ceiling_reprobe_clean_since = None;
        self.stable_ticks = 0;
        self.consecutive_high_inflation_ticks = 0;
        self.prev_inflation_ms = 0.0;
        self.in_startup_ramp = true;
        self.awaiting_media = true;
        self.cold_start_cwnd_grace_remaining = ABR_COLD_START_CWND_GRACE_TICKS;
        self.last_had_loss = false;
    }

    /// Fully resets the controller for a new cold-start or roamed path, installing the new
    /// conservative seed `(initial_kbps, fps)` and clearing every prior path measurement.
    pub fn reset_for_path(&mut self, initial_kbps: u32, fps: u8) {
        self.reset_stats_on_roam();
        self.current_kbps = initial_kbps.clamp(self.min_kbps, self.max_kbps);
        self.current_fps = fps.clamp(ABR_MIN_FPS, self.max_fps);
    }

    /// Records an active ultra-low-RTT / USB-C bitrate ceiling floor (e.g. `45_000` kbps) so
    /// subsequent lower `set_caps(25_000, 60)` calls from 60Hz `ClientCapabilities` or
    /// `RefreshRateControl` preserve the boosted ceiling instead of clobbering it.
    /// Congestion backoff (`current_kbps`) still steps down freely to `ABR_MIN_KBPS`.
    pub fn set_ultra_low_rtt_floor_kbps(&mut self, floor_kbps: u32) {
        let clamped_floor = if floor_kbps == 0 {
            0
        } else {
            floor_kbps.clamp(self.min_kbps, ABR_HARD_MAX_KBPS)
        };
        self.ultra_low_rtt_floor_kbps = clamped_floor;
        if clamped_floor > self.max_kbps {
            let max_fps = self.max_fps;
            self.set_caps(clamped_floor, max_fps);
        }
    }

    /// Updates the bitrate and frame-rate ceiling dynamically (up to 50_000 kbps / 120 fps),
    /// preserving any active `ultra_low_rtt_floor_kbps` ceiling boost.
    pub fn set_caps(&mut self, max_kbps: u32, max_fps: u8) {
        let effective_max_kbps = max_kbps
            .max(self.ultra_low_rtt_floor_kbps)
            .clamp(self.min_kbps, ABR_HARD_MAX_KBPS);
        let raised_kbps = effective_max_kbps > self.max_kbps;
        self.max_kbps = effective_max_kbps;
        self.max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        self.current_kbps = self.current_kbps.min(self.max_kbps);
        if raised_kbps && !self.last_had_loss {
            self.in_startup_ramp = true;
        }
        let inflation = (self.ewma_rtt_ms - self.baseline_rtt_ms).max(0.0);
        let non_lan_path = self.baseline_rtt_ms >= ABR_APP_LIMITED_MIN_RTT_MS;
        let high_fps_threshold = if non_lan_path {
            ABR_NON_LAN_HIGH_FPS_MIN_KBPS
        } else {
            12_000
        };
        if self.current_fps > self.max_fps
            || (self.current_kbps >= high_fps_threshold && !self.last_had_loss && inflation < 10.0)
        {
            self.current_fps = self.max_fps;
        }
    }

    /// RTT-only samples can trigger backoff, but cannot prove capacity for an increase.
    pub fn on_sample(&mut self, rtt: Duration, ref_stalled: bool) -> AbrAction {
        self.on_network_sample_at(
            Instant::now(),
            TransportStatsSample {
                rtt,
                ..TransportStatsSample::default()
            },
            ref_stalled,
        )
    }

    /// Feed a periodic (e.g. 250ms) network stats sample including packet loss and congestion events.
    pub fn on_network_sample(
        &mut self,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        self.on_network_sample_at(Instant::now(), sample, ref_stalled)
    }

    /// Deterministic clock-injected variant for sliding-window unit tests and simulations.
    pub fn on_network_sample_at(
        &mut self,
        now: Instant,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        let rtt_ms = (sample.rtt.as_secs_f64() * 1000.0).max(0.5);
        let zero_loss = sample.lost_packets_delta == 0 && sample.congestion_events_delta == 0;
        // Zero-send idle background state (`actual_send_kbps == Some(0)` with zero loss):
        // Wi-Fi power-save (PS-Poll / DTIM beacon sleep) or cellular DRX can inflate idle ping
        // RTT without any active video queue; never cascade bitrate down or pollute `ewma_rtt_ms`
        // upward while sending 0 kbps on an established session.
        let is_zero_send_idle = zero_loss && sample.actual_send_kbps == Some(0);

        // Maintain a 20-second sliding-window min-RTT baseline so roaming from 2ms Wi-Fi to 45ms
        // 5G re-anchors smoothly instead of sticking forever at the old lifetime minimum.
        self.rtt_window.push_back((now, rtt_ms));
        while let Some(&(ts, _)) = self.rtt_window.front() {
            if now.saturating_duration_since(ts) > BASELINE_RTT_WINDOW && self.rtt_window.len() > 1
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

        if self.baseline_rtt_ms == 0.0 {
            self.baseline_rtt_ms = window_min.max(1.0);
            self.ewma_rtt_ms = self.baseline_rtt_ms;
        } else {
            self.baseline_rtt_ms = window_min.max(1.0);
            if !is_zero_send_idle || self.awaiting_media || rtt_ms < self.ewma_rtt_ms {
                self.ewma_rtt_ms = 0.75 * self.ewma_rtt_ms + 0.25 * rtt_ms;
            }
        }

        let inflation = (self.ewma_rtt_ms - self.baseline_rtt_ms).max(0.0);
        let raw_inflation = (rtt_ms - self.baseline_rtt_ms).max(0.0);
        let non_lan_path = self.baseline_rtt_ms >= ABR_APP_LIMITED_MIN_RTT_MS;
        let is_keepalive_idle_non_lan = non_lan_path
            && zero_loss
            && sample
                .actual_send_kbps
                .is_some_and(|send_kbps| send_kbps < ABR_KEEPALIVE_IDLE_MAX_KBPS);
        let suppress_idle_rtt_inflation = is_keepalive_idle_non_lan || is_zero_send_idle;
        // Idle audio/keepalive streams (< 500 kbps actual send on non-LAN, e.g. 50Hz Opus audio =
        // 12–18 small packets/tick) do not saturate QUIC cwnd or link bandwidth.
        let is_idle_audio_or_keepalive_non_lan = non_lan_path
            && sample
                .actual_send_kbps
                .is_some_and(|send_kbps| send_kbps < ABR_KEEPALIVE_IDLE_MAX_KBPS * 2);

        if !suppress_idle_rtt_inflation
            && inflation > ABR_HIGH_INFLATION_MS
            && raw_inflation > ABR_HIGH_INFLATION_MS
            && (inflation >= self.prev_inflation_ms
                || self.consecutive_high_inflation_ticks >= ABR_SUSTAINED_HIGH_INFLATION_TICKS)
        {
            self.consecutive_high_inflation_ticks =
                self.consecutive_high_inflation_ticks.saturating_add(1);
        } else {
            self.consecutive_high_inflation_ticks = 0;
        }
        self.prev_inflation_ms = inflation;
        let sustained_high_inflation = !suppress_idle_rtt_inflation
            && self.consecutive_high_inflation_ticks >= ABR_SUSTAINED_HIGH_INFLATION_TICKS;
        let extreme_inflation =
            !suppress_idle_rtt_inflation && inflation > ABR_EXTREME_INFLATION_MS;

        let loss_rate = if sample.sent_packets_delta >= 10 {
            sample.lost_packets_delta as f64 / sample.sent_packets_delta as f64
        } else {
            0.0
        };
        let low_rtt_flat_active =
            non_lan_path && rtt_ms < 80.0 && inflation < 15.0 && sample.sent_packets_delta >= 20;
        let lan_flat_active =
            !non_lan_path && rtt_ms < 25.0 && inflation < 15.0 && sample.sent_packets_delta >= 200;
        let idle_audio_isolated_drop = is_idle_audio_or_keepalive_non_lan
            && inflation < 15.0
            && sample.lost_packets_delta <= 2;
        let severe_loss = if idle_audio_isolated_drop {
            false
        } else if low_rtt_flat_active {
            // On low-RTT 5G/TUN links (< 80ms) with flat queuing delay, 1–2 isolated TUN drops
            // across ~10 RTT rounds (< 1.5% loss) are recovered by QUIC in ~22ms without needing
            // a severe 0.70x collapse. Require real heavy loss (> 4%) or > 2% with congestion.
            loss_rate > 0.04
                || (loss_rate > 0.02 && sample.congestion_events_delta >= 2)
                || (sample.congestion_events_delta >= 3 && loss_rate > 0.015)
        } else if lan_flat_active {
            // On active flat-delay LAN/Wi-Fi (< 25ms RTT, >= 200 pkts per 250ms tick = ~100 RTT
            // rounds at 2ms), 2 scattered air drops (0.2% loss) produce `congestion_events_delta == 2`
            // and must NOT trigger a 0.70x collapse. Require genuine > 2% loss or > 1.5% with >= 3
            // congestion events.
            loss_rate > 0.02 || (sample.congestion_events_delta >= 3 && loss_rate > 0.015)
        } else {
            loss_rate > 0.02 || sample.congestion_events_delta >= 2
        };
        let lan_micro_drop_noise = lan_flat_active
            && ((loss_rate < 0.008 && sample.congestion_events_delta <= 2)
                || (sample.lost_packets_delta <= 4 && loss_rate < 0.005));
        let mild_loss = !severe_loss
            && !lan_micro_drop_noise
            && if low_rtt_flat_active || lan_flat_active {
                (loss_rate > 0.008 && sample.lost_packets_delta >= 2)
                    || (sample.congestion_events_delta >= 1 && loss_rate >= 0.005)
            } else {
                sample.congestion_events_delta == 1
                    || (loss_rate > 0.005 && sample.lost_packets_delta >= 2)
            };

        let in_loss_backoff_cooldown = self
            .last_loss_backoff_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < ABR_LOSS_BACKOFF_COOLDOWN);

        let min_60fps_kbps = if non_lan_path {
            ABR_NON_LAN_MIN_60FPS_KBPS
        } else {
            4_000
        };
        let high_fps_kbps = if non_lan_path {
            ABR_NON_LAN_HIGH_FPS_MIN_KBPS
        } else {
            12_000
        };
        let fps_for_bitrate = |kbps: u32, max_fps: u8, allow_high_fps: bool| -> u8 {
            if kbps <= min_60fps_kbps {
                ABR_MIN_FPS
            } else if !allow_high_fps || kbps < high_fps_kbps {
                ABR_DEFAULT_MAX_FPS.min(max_fps)
            } else {
                max_fps
            }
        };

        self.last_had_loss = severe_loss || mild_loss || ref_stalled;

        let is_app_limited = sample.actual_send_kbps.is_some_and(|send_kbps| {
            u64::from(send_kbps) * 100 < u64::from(self.current_kbps) * 45
        });
        let app_limited_non_lan = rtt_ms >= ABR_APP_LIMITED_MIN_RTT_MS && is_app_limited;

        // An empty send interval cannot prove headroom. WAN ACKs and idle audio also
        // count towards QUIC bytes while capture is waiting for the first display.
        let traffic = sample.sent_packets_delta > 0
            && sample.actual_send_kbps != Some(0)
            && !is_idle_audio_or_keepalive_non_lan;
        if self.awaiting_media {
            if traffic {
                self.awaiting_media = false;
            } else if sample.rtt >= crate::rate_control::STARTUP_HIGH_RTT_THRESHOLD
                || (sample.rtt >= Duration::from_millis(15)
                    && (1..=ABR_COLD_START_CWND_GRACE_MAX_BYTES).contains(&sample.cwnd_bytes))
            {
                // The handshake can overestimate a path. Use the existing weak-path
                // seed until capture starts, without lowering an established session.
                // Exempt sub-15ms LAN (`sample.rtt < 15ms`) where BBR's 16 KiB initial
                // cwnd already paces >60-120 Mbps and is not a weak path.
                self.current_kbps = self
                    .current_kbps
                    .min(crate::rate_control::STARTUP_RELAY_OR_UNKNOWN_KBPS);
                self.current_fps = ABR_MIN_FPS;
            }
        }

        let pre_backoff_kbps = self.current_kbps;
        let urgent_congestion = ref_stalled || sustained_high_inflation || extreme_inflation;
        let mut did_loss_or_congestion_backoff = false;
        if urgent_congestion || (severe_loss && !in_loss_backoff_cooldown) {
            // Multiplicative decrease on sustained queuing delay, extreme spike, reference stall,
            // or genuine severe loss (loss backoff paced by a 750ms refractory cooldown so one
            // 0.5s VideoToolbox scroll burst cannot cascade 0.70^4 in one second).
            self.in_startup_ramp = false;
            self.current_kbps = ((self.current_kbps as f64) * 0.70) as u32;
            self.current_kbps = self.current_kbps.max(self.min_kbps);
            self.current_fps = fps_for_bitrate(self.current_kbps, self.max_fps, !non_lan_path);
            self.stable_ticks = 0;
            if severe_loss && !urgent_congestion {
                self.last_loss_backoff_at = Some(now);
            }
            did_loss_or_congestion_backoff = true;
        } else if mild_loss && !in_loss_backoff_cooldown {
            // Gentle backoff on isolated congestion/loss signal without crashing bitrate.
            self.in_startup_ramp = false;
            let mult = if low_rtt_flat_active { 0.88 } else { 0.85 };
            self.current_kbps = (((self.current_kbps as f64) * mult) as u32).max(self.min_kbps);
            self.current_fps = self.current_fps.min(fps_for_bitrate(
                self.current_kbps,
                self.max_fps,
                !non_lan_path,
            ));
            self.stable_ticks = 0;
            self.last_loss_backoff_at = Some(now);
            did_loss_or_congestion_backoff = true;
        } else if (severe_loss || mild_loss) && in_loss_backoff_cooldown {
            // Still draining previous backoff inside VideoToolbox's 0.5s VBV window: hold steady.
            self.in_startup_ramp = false;
            self.stable_ticks = 0;
        } else if traffic && inflation < 12.0 && zero_loss {
            let active_soft_ceiling = self.soft_ceiling_kbps;
            let soft_ceiling_holding = active_soft_ceiling.is_some()
                && self
                    .soft_ceiling_hold_until
                    .is_some_and(|until| now < until);
            let in_soft_reprobe = active_soft_ceiling
                .is_some_and(|c| !soft_ceiling_holding && self.current_kbps >= c);
            if in_soft_reprobe && !is_app_limited {
                let since = *self.soft_ceiling_reprobe_clean_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= ABR_SOFT_CEILING_CLEAR_CLEAN_DWELL {
                    self.soft_ceiling_kbps = None;
                    self.soft_ceiling_hold_until = None;
                    self.soft_ceiling_reprobe_clean_since = None;
                    self.congestion_hits_in_band = 0;
                    self.congestion_band_kbps = None;
                }
            } else if !in_soft_reprobe {
                self.soft_ceiling_reprobe_clean_since = None;
            }

            self.stable_ticks += 1;
            let ramp_ticks = if self.soft_ceiling_kbps.is_some() && in_soft_reprobe {
                // Slow conservative re-probe (+1 Mbps every 2.0s) once exponential hold expires.
                8
            } else if self.in_startup_ramp && inflation < 8.0 {
                2
            } else {
                4
            };
            if self.stable_ticks >= ramp_ticks {
                // Pipe-Validated App-Limited Guard (RFC 7661):
                // - On non-LAN paths (`rtt >= 15ms`), never blindly inflate `current_kbps` above
                //   `idle_ramp_ceiling` (20 Mbps default, or 1.25x recently measured bottleneck)
                //   while static/app-limited.
                // - On LAN/Wi-Fi (`< 15ms`), clean zero-loss links ramp freely to `max_kbps` (50M),
                //   but once real Wi-Fi burst loss records a bottleneck ceiling, idle screens hold
                //   at `1.25x` that proven ceiling instead of blindly refilling VT's 50M VBV bucket.
                let active_ceiling = self
                    .non_lan_measured_ceiling_kbps
                    .filter(|&(ts, _)| {
                        now.saturating_duration_since(ts) <= ABR_MEASURED_CEILING_TTL
                    })
                    .map(|(_, c)| c);
                let idle_ramp_ceiling = if non_lan_path {
                    active_ceiling
                        .map(|c| {
                            (((c as f64) * 1.05).round() as u32)
                                .clamp(ABR_MEASURED_CEILING_MIN_KBPS, ABR_APP_LIMITED_CEILING_KBPS)
                        })
                        .unwrap_or(ABR_APP_LIMITED_CEILING_KBPS)
                } else if let Some(c) = active_ceiling {
                    (((c as f64) * 1.25).round() as u32).clamp(12_000, self.max_kbps)
                } else {
                    self.max_kbps
                };
                let app_limited_guarded = app_limited_non_lan
                    || (!non_lan_path && is_app_limited && active_ceiling.is_some());
                let soft_hold_cap = if soft_ceiling_holding {
                    self.soft_ceiling_kbps
                } else {
                    None
                };
                if app_limited_guarded && self.current_kbps >= idle_ramp_ceiling {
                    self.in_startup_ramp = false;
                } else if soft_hold_cap.is_some_and(|c| self.current_kbps >= c) {
                    // Holding rock-steady at the anti-sawtooth soft ceiling until hold expires.
                    self.in_startup_ramp = false;
                } else {
                    let mut ramp_cap = if app_limited_guarded {
                        self.max_kbps.min(idle_ramp_ceiling)
                    } else {
                        self.max_kbps
                    };
                    if let Some(c) = soft_hold_cap {
                        ramp_cap = ramp_cap.min(c);
                    }
                    if self.in_startup_ramp && inflation < 8.0 {
                        // Fast multiplicative startup ramp (+25%, at least +2 Mbps) on clean zero-loss paths.
                        let mult_target = ((self.current_kbps as f64) * 1.25).round() as u32;
                        let next = mult_target.max(self.current_kbps.saturating_add(2_000));
                        self.current_kbps = next.min(ramp_cap);
                        if self.current_kbps >= ramp_cap {
                            self.in_startup_ramp = false;
                        }
                    } else {
                        let step = if self.soft_ceiling_kbps.is_some() && in_soft_reprobe {
                            1_000
                        } else if !app_limited_guarded
                            && (active_ceiling.is_none() || !non_lan_path)
                            && self.max_kbps > ABR_DEFAULT_MAX_KBPS
                            && inflation < 5.0
                        {
                            3_000
                        } else if !app_limited_guarded && inflation < 5.0 {
                            1_250
                        } else {
                            1_000
                        };
                        self.current_kbps = (self.current_kbps + step).min(ramp_cap);
                    }
                    if self.congestion_hits_in_band > 0
                        && self.current_kbps >= self.last_post_backoff_kbps.saturating_add(2_000)
                    {
                        self.recovered_since_last_hit = true;
                    }
                }

                // Gate high refresh rates (90/120fps) on low queuing inflation + zero loss +
                // path-appropriate bandwidth (12 Mbps on LAN/USB; 24 Mbps on >=15ms 5G/WAN so
                // moderate 8–20 Mbps 5G links stay crisp at 60fps instead of thrashing 120↔30fps).
                // On zero-loss LAN/Wi-Fi (`!non_lan_path`), tolerate up to 15ms queuing jitter
                // and never downgrade an active 120fps stream to 60fps inside the clean ramp branch.
                let high_fps_inflation_max = if non_lan_path { 8.0 } else { 15.0 };
                if self.current_kbps >= high_fps_kbps && inflation < high_fps_inflation_max {
                    self.current_fps = self.max_fps;
                } else if self.current_kbps > min_60fps_kbps
                    && (non_lan_path || self.current_fps < ABR_DEFAULT_MAX_FPS.min(self.max_fps))
                {
                    self.current_fps = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
                }
                self.stable_ticks = 0;
            }
        } else {
            // Isolated wireless jitter spike (45..110ms) or minor <0.5% flat-RTT TUN loss:
            // hold bitrate/FPS steady without crashing or killing startup ramp on zero-loss spikes.
            if !zero_loss {
                self.in_startup_ramp = false;
            }
            self.stable_ticks = 0;
        }

        // CWND Headroom Ceiling & Mouse Protection:
        // - Exempt idle/app-limited zero-loss non-LAN states so small idle BBR cwnd never locks
        //   the encoder into a 3–4 Mbps feedback death spiral (and never pollutes active cwnd).
        // - Filter single-tick `<= 8 KiB` BBR `ProbeRTT` (`4*MTU` for 200ms) dips immediately
        //   following a healthy active CWND so 20 Mbps never snaps to 2 Mbps every 10s, while
        //   still enforcing genuine finite-link CWND bottlenecks (e.g. 37.5 KiB on 12 Mbps TUN)
        //   on the very first active tick!
        let mut did_cwnd_cap = false;
        if sample.cwnd_bytes > 0 {
            // Idle audio/keepalive ticks (< 500 kbps actual send, regardless of 50Hz Opus packet
            // count) on non-LAN paths do not exercise QUIC cwnd; exempt them from the hard cwnd
            // cliff so an isolated 1/13 or 2/14 audio drop never slams 60fps down to 2 Mbps / 30fps.
            let skip_idle_cwnd_cap = (app_limited_non_lan && zero_loss && inflation < 15.0)
                || (!non_lan_path && is_app_limited && zero_loss && inflation < 20.0)
                || is_keepalive_idle_non_lan
                || is_idle_audio_or_keepalive_non_lan
                || (is_zero_send_idle && !self.awaiting_media);
            let skip_cold_start_cwnd_cliff = self.in_startup_ramp
                && zero_loss
                && non_lan_path
                && sample.cwnd_bytes <= ABR_COLD_START_CWND_GRACE_MAX_BYTES
                && self.cold_start_cwnd_grace_remaining > 0;
            if skip_cold_start_cwnd_cliff && traffic {
                self.cold_start_cwnd_grace_remaining =
                    self.cold_start_cwnd_grace_remaining.saturating_sub(1);
            } else if !skip_idle_cwnd_cap {
                let is_transient_probe_rtt = sample.cwnd_bytes <= ABR_BBR_PROBE_RTT_CWND_MAX_BYTES
                    && zero_loss
                    && self.last_active_cwnd.is_some_and(|(prev_at, prev_cwnd)| {
                        prev_cwnd > sample.cwnd_bytes.saturating_mul(2)
                            && now.saturating_duration_since(prev_at)
                                <= ABR_BBR_PROBE_RTT_FILTER_WINDOW
                    });
                let effective_cwnd_bytes = if is_transient_probe_rtt {
                    // Consume the one-tick ProbeRTT grace; if `<= 8 KiB` persists on the next
                    // tick, honor it as a real tiny bottleneck.
                    let held = self
                        .last_active_cwnd
                        .map(|(_, prev_cwnd)| prev_cwnd)
                        .unwrap_or(sample.cwnd_bytes);
                    self.last_active_cwnd = None;
                    held
                } else {
                    self.last_active_cwnd = Some((now, sample.cwnd_bytes));
                    sample.cwnd_bytes
                };

                // On flat-delay LAN (`!non_lan_path`), a tiny 1ms-BDP cwnd (16–24 KB) divided by a
                // transient 14–16ms Wi-Fi jitter `ewma_rtt_ms` underestimates link capacity by 10x
                // (`50,000 -> 5,000 kbps`). Anchor LAN CWND pacing to `baseline_rtt_ms` while
                // inflation stays below 25ms and loss stays below 1.5%, keeping genuine lossy/WAN
                // paths untouched.
                let effective_rtt_ms = if !non_lan_path && inflation < 25.0 && loss_rate < 0.015 {
                    self.baseline_rtt_ms.max(1.0)
                } else {
                    self.ewma_rtt_ms.max(self.baseline_rtt_ms).max(0.5)
                };
                let rtt_sec = (effective_rtt_ms / 1000.0).max(0.0005);
                let cwnd_pacing_kbps = ((effective_cwnd_bytes as f64) * 8.0 / rtt_sec) / 1000.0;
                let cwnd_cap_kbps = (cwnd_pacing_kbps * ABR_CWND_VIDEO_HEADROOM_RATIO)
                    .floor()
                    .clamp(self.min_kbps as f64, self.max_kbps as f64)
                    as u32;
                if self.current_kbps > cwnd_cap_kbps {
                    self.current_kbps = cwnd_cap_kbps;
                    self.in_startup_ramp = false;
                    self.current_fps = self.current_fps.min(fps_for_bitrate(
                        self.current_kbps,
                        self.max_fps,
                        !non_lan_path,
                    ));
                    if !did_loss_or_congestion_backoff {
                        self.last_loss_backoff_at = Some(now);
                    }
                    did_cwnd_cap = true;
                }
            }
        }

        // Anti-sawtooth repeated congestion band memory:
        // - Tracks ONLY packet-loss/congestion-event drops (`severe_loss || mild_loss`) — never
        //   pure RTT-baseline shifts during Wi-Fi -> 5G roaming.
        // - 1st isolated hit (or continuous monotonic descent without intervening upward recovery)
        //   records `congestion_band_kbps` without latching a soft ceiling so a single transient
        //   glitch still recovers briskly (+3 Mbps/s on LAN) and roaming descents never lock low.
        // - 2nd+ sawtooth hit AFTER recovering upward within 45s near/above the same bitrate band
        //   latches a soft ceiling (`~0.82x` pre-backoff bitrate, >= 8 Mbps) with exponential hold
        //   (`10s -> 20s -> 40s -> 60s`) followed by conservative `+1 Mbps / 2s` re-probing.
        if did_loss_or_congestion_backoff && (severe_loss || mild_loss) {
            self.soft_ceiling_reprobe_clean_since = None;
            let recent_band = self
                .last_congestion_hit_at
                .filter(|&prev| {
                    now.saturating_duration_since(prev) <= ABR_CONGESTION_BAND_MEMORY_WINDOW
                })
                .and(self.congestion_band_kbps);
            let sawtooth_repeat_hit = self.recovered_since_last_hit
                && pre_backoff_kbps >= ABR_SOFT_CEILING_MIN_KBPS
                && recent_band.is_some_and(|band| {
                    u64::from(pre_backoff_kbps) * 100 >= u64::from(band) * 75
                        || self
                            .soft_ceiling_kbps
                            .is_some_and(|c| pre_backoff_kbps >= c)
                });
            if sawtooth_repeat_hit {
                self.congestion_hits_in_band =
                    self.congestion_hits_in_band.saturating_add(1).min(6);
                let min_band = recent_band.map_or(pre_backoff_kbps, |b| b.min(pre_backoff_kbps));
                self.congestion_band_kbps = Some(min_band);
                let floor = self
                    .current_kbps
                    .max(ABR_SOFT_CEILING_MIN_KBPS)
                    .min(self.max_kbps);
                let upper = pre_backoff_kbps
                    .saturating_sub(2_000)
                    .max(floor)
                    .min(self.max_kbps);
                let candidate_ceiling =
                    (((pre_backoff_kbps as f64) * 0.82).round() as u32).clamp(floor, upper);
                let next_ceiling = match self.soft_ceiling_kbps {
                    Some(prev_c) => prev_c.min(candidate_ceiling),
                    None => candidate_ceiling,
                };
                self.soft_ceiling_kbps = Some(next_ceiling.clamp(floor, self.max_kbps));
                let shift = u32::from(self.congestion_hits_in_band.saturating_sub(2)).min(3);
                let hold = ABR_SOFT_CEILING_INITIAL_HOLD
                    .saturating_mul(1u32 << shift)
                    .min(ABR_SOFT_CEILING_MAX_HOLD);
                self.soft_ceiling_hold_until = Some(now + hold);
            } else if recent_band.is_none() || self.congestion_hits_in_band == 0 {
                self.congestion_band_kbps = Some(pre_backoff_kbps);
                self.congestion_hits_in_band = 1;
            }
            self.last_post_backoff_kbps = self.current_kbps;
            self.recovered_since_last_hit = false;
            self.last_congestion_hit_at = Some(now);
        }

        // Remember recently proven bottleneck ceilings (on BOTH non-LAN and lossy Wi-Fi) so
        // static-desktop idle periods do not blindly re-inflate and drop bursts on next scroll,
        // while allowing genuinely stronger active traffic to raise/clear the ceiling immediately.
        if let Some(send_kbps) = sample.actual_send_kbps {
            let ceiling_floor = if non_lan_path { 4_000 } else { 12_000 };
            let ceiling_max = if non_lan_path {
                ABR_APP_LIMITED_CEILING_KBPS
            } else {
                self.max_kbps
            };
            let should_latch_ceiling =
                non_lan_path || ref_stalled || loss_rate >= 0.015 || inflation >= 20.0;
            if (did_loss_or_congestion_backoff || did_cwnd_cap)
                && should_latch_ceiling
                && send_kbps >= 1_000
            {
                let candidate = self.current_kbps.clamp(ceiling_floor, ceiling_max);
                let prev = self
                    .non_lan_measured_ceiling_kbps
                    .filter(|&(ts, _)| {
                        now.saturating_duration_since(ts) <= ABR_MEASURED_CEILING_TTL
                    })
                    .map(|(_, c)| c);
                self.non_lan_measured_ceiling_kbps =
                    Some((now, prev.map_or(candidate, |p| p.min(candidate))));
            } else if !is_app_limited && zero_loss && inflation < 12.0 && send_kbps >= 1_500 {
                let proven = send_kbps.max(self.current_kbps);
                if proven >= ceiling_max {
                    self.non_lan_measured_ceiling_kbps = None;
                } else if let Some((_, prev)) = self.non_lan_measured_ceiling_kbps
                    && proven > prev
                {
                    self.non_lan_measured_ceiling_kbps = Some((now, proven));
                }
            }
        }

        AbrAction {
            target_bitrate_kbps: self.current_kbps,
            target_fps: self.current_fps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_start_capture_wait_cannot_prime_either_ramp() {
        let start = Instant::now();
        let mut abr = AbrController::new(4_000);
        abr.reset_for_path(4_000, 30);
        let idle = TransportStatsSample {
            rtt: Duration::from_millis(170),
            cwnd_bytes: 33 * 1024,
            actual_send_kbps: Some(0),
            ..Default::default()
        };
        for tick in 1..=16 {
            let action =
                abr.on_network_sample_at(start + Duration::from_millis(tick * 250), idle, false);
            assert_eq!(
                action.target_bitrate_kbps, 4_000,
                "capture stalled at tick {tick}"
            );
            assert_eq!(action.target_fps, 30);
        }
        let active = TransportStatsSample {
            sent_packets_delta: 110,
            actual_send_kbps: Some(3_900),
            cwnd_bytes: 512 * 1024,
            ..idle
        };
        let first = abr.on_network_sample_at(start + Duration::from_millis(4250), active, false);
        assert_eq!(first.target_bitrate_kbps, 4_000);
        let next = abr.on_network_sample_at(start + Duration::from_millis(4500), active, false);
        assert!(next.target_bitrate_kbps > 4_000);

        abr.seed_rate(6_000, 60);
        for tick in 19..=35 {
            let sample = TransportStatsSample {
                sent_packets_delta: 12,
                actual_send_kbps: Some(if tick % 2 == 0 { 0 } else { 96 }),
                ..idle
            };
            let action =
                abr.on_network_sample_at(start + Duration::from_millis(tick * 250), sample, false);
            assert_eq!(
                action.target_bitrate_kbps, 6_000,
                "idle audio after handoff"
            );
        }
    }

    #[test]
    fn cold_start_restricts_weak_path_before_first_video_only() {
        let mut abr = AbrController::new(20_000);
        for (rtt, cwnd) in [(120, 256), (45, 16)] {
            abr.reset_for_path(20_000, 60);
            let action = abr.on_network_sample(
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt),
                    cwnd_bytes: cwnd * 1024,
                    actual_send_kbps: Some(0),
                    ..Default::default()
                },
                false,
            );
            assert_eq!(action.target_bitrate_kbps, 4_000);
            assert_eq!(action.target_fps, 30);
        }
    }

    #[test]
    fn no_packets_do_not_count_as_positive_bandwidth_samples() {
        let mut abr = AbrController::new(4_000);
        for rate in [None, Some(0), Some(4_000)] {
            for _ in 0..5 {
                let action = abr.on_network_sample(
                    TransportStatsSample {
                        rtt: Duration::from_millis(2),
                        actual_send_kbps: rate,
                        ..Default::default()
                    },
                    false,
                );
                assert_eq!(action.target_bitrate_kbps, 4_000);
            }
        }
    }

    fn active_sample(rtt_ms: u64) -> TransportStatsSample {
        TransportStatsSample {
            rtt: Duration::from_millis(rtt_ms),
            sent_packets_delta: 600,
            actual_send_kbps: Some(20_000),
            ..Default::default()
        }
    }

    #[test]
    fn abr_steps_down_on_rtt_spike_and_recovers() {
        let mut abr = AbrController::new(12_000);
        let a0 = abr.on_sample(Duration::from_millis(10), false);
        assert_eq!(a0.target_bitrate_kbps, 12_000);

        // Simulate DERP queuing delay spike (+80ms)
        for _ in 0..4 {
            abr.on_sample(Duration::from_millis(90), false);
        }
        let degraded = abr.on_sample(Duration::from_millis(95), true);
        assert!(degraded.target_bitrate_kbps < 8_000);

        // Recover smoothly on stable low RTT
        let mut latest = degraded;
        for _ in 0..16 {
            latest = abr.on_network_sample(active_sample(12), false);
        }
        assert!(latest.target_bitrate_kbps > degraded.target_bitrate_kbps);
    }

    #[test]
    fn abr_starts_at_20mbps_climbs_on_lan_and_drops_to_2mbps_floor_on_wan() {
        let mut abr = AbrController::new(20_000);
        let a0 = abr.on_sample(Duration::from_millis(2), false);
        assert_eq!(a0.target_bitrate_kbps, 20_000);
        assert_eq!(a0.target_fps, 60);

        // Stable LAN climbs up to 25_000 kbps cap
        let mut latest = a0;
        for _ in 0..24 {
            latest = abr.on_network_sample(active_sample(2), false);
        }
        assert_eq!(latest.target_bitrate_kbps, 25_000);
        assert_eq!(latest.target_fps, 60);

        // Sustained WAN congestion drops smoothly to 2_000 kbps / 30 fps floor
        for _ in 0..12 {
            latest = abr.on_sample(Duration::from_millis(120), true);
        }
        assert_eq!(latest.target_bitrate_kbps, 2_000);
        assert_eq!(latest.target_fps, 30);
    }

    #[test]
    fn abr_with_caps_and_set_caps_scales_to_120fps_50mbps_on_wired_lan() {
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut latest = abr.on_network_sample(active_sample(1), false);
        assert_eq!(latest.target_bitrate_kbps, 20_000);

        // Low-RTT LAN/USB-C climbs smoothly to 50_000 kbps & 120 fps
        for _ in 0..80 {
            latest = abr.on_network_sample(active_sample(1), false);
        }
        assert_eq!(latest.target_bitrate_kbps, 50_000);
        assert_eq!(latest.target_fps, 120);

        // Dynamic cap down to 90fps / 35Mbps clamps immediately
        abr.set_caps(35_000, 90);
        let clamped = abr.on_sample(Duration::from_millis(1), false);
        assert_eq!(clamped.target_bitrate_kbps, 35_000);
        assert_eq!(clamped.target_fps, 90);

        // Dynamic cap raised back to 120fps / 50Mbps works and clamps absurd inputs cleanly
        abr.set_caps(999_999, 240);
        assert_eq!(abr.max_kbps(), 50_000);
        assert_eq!(abr.max_fps(), 120);
    }

    #[test]
    fn abr2_sliding_window_baseline_reanchors_after_wifi_to_5g_roaming() {
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let t0 = Instant::now();

        // Start on 2ms LAN/Wi-Fi
        let _ = abr.on_network_sample_at(
            t0,
            TransportStatsSample {
                rtt: Duration::from_millis(2),
                ..Default::default()
            },
            false,
        );
        assert!((abr.baseline_rtt_ms() - 2.0).abs() < 0.01);

        // Roam onto a clean 55ms 5G path: initially looks like +53ms inflation relative to 2ms Wi-Fi
        let mut t = t0;
        let mut dipped = 20_000;
        for _ in 0..8 {
            t += Duration::from_millis(250);
            let a = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(55),
                    ..Default::default()
                },
                false,
            );
            dipped = dipped.min(a.target_bitrate_kbps);
        }
        assert!(dipped < 20_000, "initial jump should step down safely");

        // Advance past the 20s sliding window on steady 55ms 5G with zero loss:
        // baseline MUST re-anchor to 55ms and allow recovery (never stuck at 2ms forever!).
        let mut recovered = AbrAction {
            target_bitrate_kbps: dipped,
            target_fps: 30,
        };
        for _ in 0..100 {
            t += Duration::from_millis(250);
            recovered = abr.on_network_sample_at(t, active_sample(55), false);
        }
        assert!(
            (abr.baseline_rtt_ms() - 55.0).abs() < 1.0,
            "baseline must re-anchor to ~55ms after 20s window, got {}",
            abr.baseline_rtt_ms()
        );
        assert!(
            recovered.target_bitrate_kbps > dipped + 5_000,
            "bitrate must recover after baseline re-anchors: dipped={dipped}, recovered={}",
            recovered.target_bitrate_kbps
        );
    }

    #[test]
    fn abr2_fast_startup_ramp_120fps_on_clean_wan_and_loss_backoff() {
        // Clean 30ms Tailscale/5G link: no rigid <10ms RTT gate on 120fps, fast startup ramp to 50 Mbps!
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        let mut latest = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(30),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        for _ in 0..10 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(30),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert_eq!(
            latest.target_bitrate_kbps, 50_000,
            "multiplicative startup ramp must hit 50 Mbps within ~2.5s on zero-loss link"
        );
        assert_eq!(
            latest.target_fps, 120,
            "120fps must be allowed on clean 30ms RTT path with zero queuing inflation and zero loss"
        );

        // Even with flat RTT, packet loss (>2%) or congestion events MUST back off bitrate immediately
        t += Duration::from_millis(250);
        let after_loss = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(30),
                sent_packets_delta: 100,
                lost_packets_delta: 5,
                congestion_events_delta: 2,
                ..Default::default()
            },
            false,
        );
        assert_eq!(after_loss.target_bitrate_kbps, 35_000);
    }

    #[test]
    fn abr_ultra_low_rtt_floor_preserves_45mbps_across_late_60hz_cap_and_allows_backoff() {
        let mut abr = AbrController::new(20_000);
        abr.set_ultra_low_rtt_floor_kbps(45_000);
        assert_eq!(abr.ultra_low_rtt_floor_kbps(), 45_000);
        assert_eq!(abr.max_kbps(), 45_000);

        // Late 60Hz / 25 Mbps cap from ClientCapabilities or RefreshRateControl MUST preserve
        // the active 45 Mbps ultra-low-RTT ceiling while applying the 60 fps cap.
        abr.set_caps(25_000, 60);
        assert_eq!(abr.max_kbps(), 45_000);
        assert_eq!(abr.max_fps(), 60);

        let mut t = Instant::now();
        let mut latest = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(1),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        for _ in 0..20 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(1),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert_eq!(latest.target_bitrate_kbps, 45_000);
        assert_eq!(latest.target_fps, 60);

        // Raising cap to 120Hz / 50 Mbps still reaches 50 Mbps; dropping back to 60Hz / 25 Mbps
        // preserves the 45 Mbps floor.
        abr.set_caps(50_000, 120);
        assert_eq!(abr.max_kbps(), 50_000);
        assert_eq!(abr.max_fps(), 120);
        abr.set_caps(25_000, 60);
        assert_eq!(abr.max_kbps(), 45_000);
        assert_eq!(abr.max_fps(), 60);

        // Congestion backoff still drops current_kbps all the way to ABR_MIN_KBPS (2 Mbps).
        for _ in 0..16 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(120),
                    sent_packets_delta: 100,
                    lost_packets_delta: 10,
                    congestion_events_delta: 2,
                    ..Default::default()
                },
                true,
            );
        }
        assert_eq!(latest.target_bitrate_kbps, ABR_MIN_KBPS);
    }

    #[test]
    fn abr25_profile_a_lan_fast_ramps_to_120fps_max_bitrate() {
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        let mut latest = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(3),
                sent_packets_delta: 240,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        for _ in 0..12 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(4),
                    sent_packets_delta: 240,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert_eq!(latest.target_bitrate_kbps, 50_000);
        assert_eq!(latest.target_fps, 120);
    }

    #[test]
    fn abr25_profile_b_5g_isolated_jitter_spikes_hold_bitrate_and_startup_ramp() {
        // 1. Single isolated 5G scheduling spike producing 45..110ms EWMA inflation with zero loss
        //    must hold bitrate & FPS steady and MUST NOT kill `in_startup_ramp`.
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(60),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        assert!(abr.in_startup_ramp());

        // Single huge isolated 5G spike (60ms -> 290ms -> 60ms):
        // EWMA inflation jumps to +57.5ms (within 45..110ms), then decays to +43.1ms on next tick.
        t += Duration::from_millis(250);
        let mut action = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(290),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            action.target_bitrate_kbps, 20_000,
            "isolated 5G spike must hold bitrate steady instead of 0.70x collapse"
        );
        assert_eq!(
            action.target_fps, 60,
            "isolated 5G spike must not collapse FPS"
        );
        assert_eq!(abr.consecutive_high_inflation_ticks(), 1);
        assert!(
            abr.in_startup_ramp(),
            "isolated zero-loss 5G spike must not kill in_startup_ramp"
        );

        // Next tick returns to 60ms -> even an even larger 1-tick spike (e.g. 340ms, EWMA tail 52.5ms)
        // resets consecutive_high_inflation_ticks because raw RTT is back at baseline.
        for _ in 0..8 {
            t += Duration::from_millis(250);
            action = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(60),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert_eq!(abr.consecutive_high_inflation_ticks(), 0);
        assert!(
            action.target_bitrate_kbps > 20_000,
            "startup ramp must resume cleanly after isolated 5G spike: got {}",
            action.target_bitrate_kbps
        );

        // 2. Full Profile B simulation: 60ms +/- 25ms jitter (36..84ms) with periodic isolated 245ms
        //    radio spikes (followed by 84ms jitter tick) and 0%..0.5% loss -> NO bitrate collapse and NO 30fps cliff!
        let mut profile_b = AbrController::with_caps(20_000, 50_000, 120);
        let mut tb = Instant::now();
        let mut min_kbps = u32::MAX;
        let mut min_fps = u8::MAX;
        for tick in 0..80u64 {
            tb += Duration::from_millis(250);
            let rtt_ms = if tick % 8 == 5 {
                245 // isolated single-tick 5G scheduling spike
            } else {
                match tick % 5 {
                    0 => 60,
                    1 => 42,
                    2 => 78,
                    3 => 36,
                    _ => 84, // tick after spike hits +48ms over 36ms baseline while EWMA decays
                }
            };
            let lost = if tick % 10 == 3 { 1 } else { 0 }; // 0.5% isolated loss (1/200)
            let act = profile_b.on_network_sample_at(
                tb,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 200,
                    lost_packets_delta: lost,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
            min_kbps = min_kbps.min(act.target_bitrate_kbps);
            min_fps = min_fps.min(act.target_fps);
        }
        assert!(
            min_kbps >= 20_000,
            "Profile B 5G wireless jitter must not collapse bitrate: min_kbps={min_kbps}"
        );
        assert!(
            min_fps >= 60,
            "Profile B 5G wireless jitter must not hit 30fps cliff: min_fps={min_fps}"
        );
    }

    #[test]
    fn abr25_profile_cd_sustained_queuing_or_severe_loss_backs_off_cleanly() {
        // 1. Sustained queuing (>55ms EWMA inflation for 3 consecutive ticks) -> clean multiplicative backoff
        let mut abr = AbrController::with_caps(24_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(20),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );

        // Warm EWMA into >55ms sustained queuing (`rtt = 250ms` for 3 consecutive ticks:
        // inflation = 57.5ms, 100.6ms, 132.9ms).
        let mut acts = Vec::new();
        for _ in 0..3 {
            t += Duration::from_millis(250);
            acts.push(abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(250),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            ));
        }
        // Tick 1 holds (57.5ms <= 110ms, 1st tick); ticks 2 & 3 step down cleanly.
        assert_eq!(acts[0].target_bitrate_kbps, 24_000);
        assert_eq!(acts[1].target_bitrate_kbps, 16_800);
        assert_eq!(acts[2].target_bitrate_kbps, 11_760);
        assert!(!abr.in_startup_ramp());

        // Recovery after sustained queuing clears back to 20ms baseline
        let mut recovered = acts[2];
        for _ in 0..28 {
            t += Duration::from_millis(250);
            recovered = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(20),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert!(
            recovered.target_bitrate_kbps > acts[2].target_bitrate_kbps,
            "bitrate must recover smoothly once sustained queuing clears"
        );

        // 2. Severe loss (3% loss) triggers immediate 0.70x backoff even on flat RTT
        let mut abr_loss = AbrController::new(20_000);
        let tl = Instant::now();
        let _ = abr_loss.on_network_sample_at(
            tl,
            TransportStatsSample {
                rtt: Duration::from_millis(150),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        let dropped = abr_loss.on_network_sample_at(
            tl + Duration::from_millis(250),
            TransportStatsSample {
                rtt: Duration::from_millis(150),
                sent_packets_delta: 100,
                lost_packets_delta: 3,
                congestion_events_delta: 0,
                ..Default::default()
            },
            false,
        );
        assert_eq!(dropped.target_bitrate_kbps, 14_000);
    }

    #[test]
    fn abr_app_limited_guard_blocks_5g_static_inflation_but_allows_lan_50mbps_and_active_5g() {
        // 1. Live 5G (23ms RTT) static desktop (`actual_send_kbps = 0..500 kbps`) MUST NEVER
        //    blindly inflate above 20_000 kbps.
        let mut abr_5g = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        for i in 0..24u64 {
            t += Duration::from_millis(250);
            let send = if i % 2 == 0 { 0 } else { 400 };
            let act = abr_5g.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(23),
                    sent_packets_delta: 10,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 256 * 1024,
                    actual_send_kbps: Some(send),
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 20_000,
                "static 23ms 5G desktop must never inflate past 20 Mbps on empty frames"
            );
        }

        // Once real high-utilization scroll traffic starts (`actual_send_kbps >= 45%`), clean 5G
        // WITH generous CWND can ramp cleanly above 20 Mbps.
        let mut active_5g = AbrAction {
            target_bitrate_kbps: 20_000,
            target_fps: 60,
        };
        for _ in 0..12 {
            t += Duration::from_millis(250);
            active_5g = abr_5g.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(23),
                    sent_packets_delta: 400,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 256 * 1024,
                    actual_send_kbps: Some(active_5g.target_bitrate_kbps * 80 / 100),
                },
                false,
            );
        }
        assert!(
            active_5g.target_bitrate_kbps > 20_000,
            "active non-app-limited 5G with ample CWND must ramp above 20 Mbps: got {}",
            active_5g.target_bitrate_kbps
        );

        // 2. Ultra-low-RTT LAN/USB (< 12ms) ramps cleanly to 50 Mbps even on an idle screen.
        let mut abr_lan = AbrController::with_caps(20_000, 50_000, 120);
        let mut t_lan = Instant::now();
        let mut latest_lan = AbrAction {
            target_bitrate_kbps: 20_000,
            target_fps: 60,
        };
        for _ in 0..24 {
            t_lan += Duration::from_millis(250);
            latest_lan = abr_lan.on_network_sample_at(
                t_lan,
                TransportStatsSample {
                    rtt: Duration::from_millis(2),
                    sent_packets_delta: 20,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 256 * 1024,
                    actual_send_kbps: Some(200),
                },
                false,
            );
        }
        assert_eq!(latest_lan.target_bitrate_kbps, 50_000);
        assert_eq!(latest_lan.target_fps, 120);
    }

    #[test]
    fn abr_cwnd_headroom_ceiling_reserves_15pct_for_mouse_and_floors_at_min_kbps() {
        // Finite 12 Mbps 5G/TUN link (`rtt = 25ms`, `cwnd = 37_500 B` -> `cwnd_pacing = 12_000 kbps`,
        // `0.85 * 12_000 = 10_200 kbps`): video MUST stay <= 10_200 kbps leaving 15% for mouse/input!
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let t0 = Instant::now();
        let capped = abr.on_network_sample_at(
            t0,
            TransportStatsSample {
                rtt: Duration::from_millis(25),
                sent_packets_delta: 250,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 37_500,
                actual_send_kbps: Some(11_000),
            },
            false,
        );
        assert_eq!(
            capped.target_bitrate_kbps, 10_200,
            "video bitrate must be capped at 0.85 * cwnd_pacing_kbps (10_200)"
        );

        // Even across sustained zero-loss ticks, ABR must never exceed the 0.85 * CWND ceiling.
        for step in 1..=20u64 {
            let act = abr.on_network_sample_at(
                t0 + Duration::from_millis(step * 250),
                TransportStatsSample {
                    rtt: Duration::from_millis(25),
                    sent_packets_delta: 250,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 37_500,
                    actual_send_kbps: Some(10_000),
                },
                false,
            );
            assert!(
                act.target_bitrate_kbps <= 10_200,
                "tick {step} breached 0.85 * CWND ceiling: {}",
                act.target_bitrate_kbps
            );
        }

        // Tiny CWND (e.g. 5_000 B at 40ms -> 1_000 kbps pacing -> 850 kbps * 0.85) floors cleanly at ABR_MIN_KBPS.
        let floored = abr.on_network_sample_at(
            t0 + Duration::from_secs(10),
            TransportStatsSample {
                rtt: Duration::from_millis(40),
                sent_packets_delta: 40,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 5_000,
                actual_send_kbps: Some(5_000),
            },
            false,
        );
        assert_eq!(floored.target_bitrate_kbps, ABR_MIN_KBPS);
    }

    #[test]
    fn abr_bbr_probe_rtt_dip_and_app_limited_idle_cwnd_never_collapse_5g_bitrate() {
        // Reproduce live 02:51 & 02:55 UTC 5G regressions:
        // 1) Idle 22ms 5G with small idle BBR cwnd (16 KiB) must NOT trigger a 4 Mbps death spiral.
        // 2) Single-tick 200ms BBR ProbeRTT cwnd dip (4.8 KiB) must NEVER slam 20 Mbps -> 2 Mbps.
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        let active = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(22),
                sent_packets_delta: 300,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 96 * 1024,
                actual_send_kbps: Some(14_000),
            },
            false,
        );
        assert_eq!(active.target_bitrate_kbps, 20_000);
        assert_eq!(active.target_fps, 60);

        // Single-tick BBR ProbeRTT dip (4.8 KiB for 200ms) while active -> peak window filters it!
        t += Duration::from_millis(250);
        let probe_rtt = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(35),
                sent_packets_delta: 80,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 4_800,
                actual_send_kbps: Some(12_000),
            },
            false,
        );
        assert!(
            probe_rtt.target_bitrate_kbps >= 20_000,
            "transient 200ms BBR ProbeRTT dip must not crash 5G bitrate to 2 Mbps: got {}",
            probe_rtt.target_bitrate_kbps
        );
        assert!(probe_rtt.target_fps >= 60);

        // Idle desktop on 24ms 5G (`actual_send_kbps = 300 kbps`) with small idle BBR cwnd (16 KiB)
        // must preserve >= 20 Mbps / >= 60fps instead of collapsing to 4.4 Mbps and starving BBR!
        for _ in 0..12 {
            t += Duration::from_millis(250);
            let idle = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(24),
                    sent_packets_delta: 15,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 16 * 1024,
                    actual_send_kbps: Some(300),
                },
                false,
            );
            assert!(
                idle.target_bitrate_kbps >= 20_000,
                "app-limited idle 5G must not clamp to idle BBR cwnd: got {}",
                idle.target_bitrate_kbps
            );
            assert!(idle.target_fps >= 60);
        }
    }

    #[test]
    fn abr_5g_scroll_burst_cooldown_and_minor_tun_loss_hold_crisp_60fps() {
        // Reproduce live 02:52:02 UTC regression: 22–32ms flat-RTT 5G+TUN scroll burst with
        // minor TUN drops (2/300 = 0.67%, cong=2) over 4 consecutive 250ms ticks MUST NOT
        // cascade `0.70^4` into 3.3 Mbps / 30fps!
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(22),
                sent_packets_delta: 300,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 96 * 1024,
                actual_send_kbps: Some(14_000),
            },
            false,
        );

        let mut latest = AbrAction {
            target_bitrate_kbps: 20_000,
            target_fps: 60,
        };
        for _ in 0..4 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(24),
                    sent_packets_delta: 300,
                    lost_packets_delta: 2, // 0.67% TUN jitter loss across 2 RTTs
                    congestion_events_delta: 2,
                    cwnd_bytes: 64 * 1024,
                    actual_send_kbps: Some(15_000),
                },
                false,
            );
        }
        assert!(
            latest.target_bitrate_kbps >= 15_000,
            "1s of minor 0.67% flat-RTT 5G TUN loss must stay crisp (>=15 Mbps), got {} kbps",
            latest.target_bitrate_kbps
        );
        assert_eq!(
            latest.target_fps, 60,
            "5G scroll must remain silky 60fps instead of collapsing to 30fps"
        );

        // Even under sustained heavy 5% scroll loss over 1s, 750ms refractory cooldown allows
        // at most 2 bounded step-downs (still >= 8 Mbps / 60fps, never 3 Mbps / 30fps!).
        for _ in 0..4 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(25),
                    sent_packets_delta: 200,
                    lost_packets_delta: 10, // 5% heavy loss
                    congestion_events_delta: 3,
                    cwnd_bytes: 64 * 1024,
                    actual_send_kbps: Some(12_000),
                },
                false,
            );
        }
        assert!(
            latest.target_bitrate_kbps >= 8_000,
            "750ms cooldown must prevent 0.70^4 cascade during 1s scroll burst: got {} kbps",
            latest.target_bitrate_kbps
        );
        assert_eq!(latest.target_fps, 60);
    }

    #[test]
    fn abr_seed_rate_inherits_converged_rate_without_startup_spike() {
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        assert!(abr.in_startup_ramp());

        // Returning from a constrained VelaRtc link at 2_600 kbps / 30 fps must inherit that
        // rate smoothly and exit startup ramp instead of jumping back to 20 Mbps / 120 fps.
        abr.seed_rate(2_600, 30);
        assert_eq!(
            abr.current_action(),
            AbrAction {
                target_bitrate_kbps: 2_600,
                target_fps: 30,
            }
        );
        assert!(!abr.in_startup_ramp());
        assert_eq!(abr.consecutive_high_inflation_ticks(), 0);

        // Next clean sample holds/ramps gently from 2_600 kbps (never snapping to 20 Mbps).
        let t0 = Instant::now();
        let next = abr.on_network_sample_at(
            t0,
            TransportStatsSample {
                rtt: Duration::from_millis(85),
                sent_packets_delta: 60,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 64 * 1024,
                actual_send_kbps: Some(2_400),
            },
            false,
        );
        assert_eq!(next.target_bitrate_kbps, 2_600);
        assert_eq!(next.target_fps, 30);

        // Out-of-range seeds clamp cleanly into [min_kbps..max_kbps] and [ABR_MIN_FPS..max_fps].
        abr.seed_rate(100, 10);
        assert_eq!(abr.current_action().target_bitrate_kbps, ABR_MIN_KBPS);
        assert_eq!(abr.current_action().target_fps, ABR_MIN_FPS);
        abr.seed_rate(999_999, 240);
        assert_eq!(abr.current_action().target_bitrate_kbps, 50_000);
        assert_eq!(abr.current_action().target_fps, 120);
    }

    #[test]
    fn abr_keepalive_idle_5g_drx_rtt_spikes_never_collapse_bitrate_or_fps() {
        // Reproduce live 05:22:24Z regression: static 5G desktop (`send=22k, loss=0/12`) sees
        // RRC/DRX sleep RTT spikes up to 367ms -> MUST NOT collapse bitrate to 2 Mbps / 30fps!
        let mut abr = AbrController::with_caps(12_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(35),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 87 * 1024,
                actual_send_kbps: Some(8_000),
            },
            false,
        );
        for rtt_ms in [63u64, 98, 209, 367, 108, 94] {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 12,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 8 * 1024,
                    actual_send_kbps: Some(22),
                },
                false,
            );
            assert!(
                act.target_bitrate_kbps >= 12_000,
                "idle 5G keepalive DRX spike ({rtt_ms}ms) must not slash bitrate: got {}",
                act.target_bitrate_kbps
            );
            assert_eq!(
                act.target_fps, 60,
                "idle 5G keepalive DRX spike must not drop 60fps -> 30fps"
            );
        }
    }

    #[test]
    fn abr_non_lan_measured_ceiling_prevents_idle_blind_20mbps_scroll_explosion() {
        // Reproduce live 05:16:36 -> 05:26:34Z regression: after active 5G loss proves link ceiling
        // around ~7 Mbps, 15s of static idle must stay bounded (~8-9 Mbps) instead of inflating to
        // 20 Mbps and exploding on scroll; active clean traffic & LAN roam still lift the ceiling.
        let mut abr = AbrController::with_caps(12_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(35),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 64 * 1024,
                actual_send_kbps: Some(8_000),
            },
            false,
        );
        // Active burst loss drops target to ~7-8 Mbps and records measured non-LAN bottleneck.
        t += Duration::from_millis(250);
        let dropped = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(38),
                sent_packets_delta: 215,
                lost_packets_delta: 64,
                congestion_events_delta: 17,
                cwnd_bytes: 26 * 1024,
                actual_send_kbps: Some(7_835),
            },
            false,
        );
        assert!(dropped.target_bitrate_kbps <= 8_400);

        // 15 seconds of static idle (`send=22k`) stays safely near ~6-10 Mbps instead of 20 Mbps!
        let mut idle_peak = dropped.target_bitrate_kbps;
        for _ in 0..60 {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(34),
                    sent_packets_delta: 12,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 52 * 1024,
                    actual_send_kbps: Some(22),
                },
                false,
            );
            idle_peak = idle_peak.max(act.target_bitrate_kbps);
        }
        assert!(
            idle_peak <= 11_000,
            "idle 5G after proven bottleneck must stay bounded (<=11 Mbps), got {idle_peak}"
        );

        // Active clean traffic with high utilization (`>=45%`) freely probes above the old ceiling.
        let mut active_peak = idle_peak;
        for _ in 0..32 {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(32),
                    sent_packets_delta: 300,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 256 * 1024,
                    actual_send_kbps: Some(active_peak * 80 / 100),
                },
                false,
            );
            active_peak = active_peak.max(act.target_bitrate_kbps);
        }
        assert!(
            active_peak > 14_000,
            "active clean 5G must freely probe above remembered ceiling: got {active_peak}"
        );
    }

    #[test]
    fn abr_lan_zero_loss_wifi_jitter_holds_120fps() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 120);
        let mut t = Instant::now();
        // Establish 3ms LAN baseline and ramp to 120fps.
        for _ in 0..8 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(3),
                    sent_packets_delta: 400,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 512 * 1024,
                    actual_send_kbps: Some(45_000),
                },
                false,
            );
        }
        assert_eq!(abr.current_action().target_fps, 120);

        // Zero-loss Wi-Fi jitter spikes in 13..22ms (10..19ms above 3ms baseline) must NOT
        // silently bounce an active 120fps LAN gaming stream down to 60fps.
        for rtt_ms in [14, 15, 13, 18, 22, 16, 14, 15] {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 400,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 512 * 1024,
                    actual_send_kbps: Some(45_000),
                },
                false,
            );
            assert_eq!(
                act.target_fps, 120,
                "zero-loss LAN Wi-Fi jitter ({rtt_ms}ms) should hold 120fps"
            );
        }
    }

    #[test]
    fn abr_lan_isolated_single_packet_drop_holds_bitrate_while_real_loss_backs_off() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 60);
        let mut t = Instant::now();
        // Establish 2ms wired LAN baseline at 50 Mbps.
        for _ in 0..8 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(2),
                    sent_packets_delta: 1200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 2 * 1024 * 1024,
                    actual_send_kbps: Some(46_000),
                },
                false,
            );
        }
        assert_eq!(abr.current_action().target_bitrate_kbps, 50_000);

        // Single isolated UDP drop out of 1300 packets (0.077% loss, flat 4ms RTT) must NOT
        // sawtooth bitrate down 15% and trigger NVENC reconfiguration on 2.5Gbps LAN.
        t += Duration::from_millis(250);
        let act_single = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(4),
                sent_packets_delta: 1300,
                lost_packets_delta: 1,
                congestion_events_delta: 1,
                cwnd_bytes: 2 * 1024 * 1024,
                actual_send_kbps: Some(47_000),
            },
            false,
        );
        assert_eq!(
            act_single.target_bitrate_kbps, 50_000,
            "isolated 1/1300 LAN packet drop should hold 50 Mbps"
        );

        // Genuine LAN loss (>= 0.8% / multi-packet congestion) must still back off immediately.
        t += Duration::from_millis(250);
        let act_real_loss = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(8),
                sent_packets_delta: 1200,
                lost_packets_delta: 15,
                congestion_events_delta: 1,
                cwnd_bytes: 1024 * 1024,
                actual_send_kbps: Some(47_000),
            },
            false,
        );
        assert!(
            act_real_loss.target_bitrate_kbps < 50_000,
            "real LAN loss (15/1200) must still reduce bitrate, got {}",
            act_real_loss.target_bitrate_kbps
        );
    }

    #[test]
    fn abr_tiny_idle_5g_audio_drop_never_slams_cwnd_cliff_to_2mbps_30fps() {
        // Reproduce live 09:10:50 -> 09:11:07Z regression: static 5G desktop carrying only audio
        // + keepalive (`send=192k, loss=1/5, cong=1`) with small idle cwnd (`4.8 KiB`) previously
        // disabled `skip_idle_cwnd_cap` and slammed `7875 kbps / 60fps -> 2000 kbps / 30fps` 5x!
        let mut abr = AbrController::with_caps(8_000, 50_000, 120);
        let mut t = Instant::now();
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(30),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 90 * 1024,
                actual_send_kbps: Some(7_500),
            },
            false,
        );

        t += Duration::from_millis(250);
        let after_tiny_drop = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(32),
                sent_packets_delta: 5,
                lost_packets_delta: 1,
                congestion_events_delta: 1,
                cwnd_bytes: 4_800,
                actual_send_kbps: Some(192),
            },
            false,
        );
        assert!(
            after_tiny_drop.target_bitrate_kbps >= 6_000,
            "tiny 1/5 idle audio drop must apply gentle mild backoff (>=6 Mbps), not cwnd cliff to 2 Mbps: got {}",
            after_tiny_drop.target_bitrate_kbps
        );
        assert_eq!(
            after_tiny_drop.target_fps, 60,
            "tiny 1/5 idle audio drop must preserve 60fps instead of collapsing to 30fps"
        );

        // Live 12:41:16 / 12:42:06Z regression: 50Hz Opus audio emits 12–18 packets/tick at
        // ~23 kbps (`loss=1/13` and `2/14`, `cwnd=2K..5K`). Must NEVER collapse to 2 Mbps / 30fps!
        t += Duration::from_secs(1);
        let after_opus_13 = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(26),
                sent_packets_delta: 13,
                lost_packets_delta: 1,
                congestion_events_delta: 1,
                cwnd_bytes: 5 * 1024,
                actual_send_kbps: Some(23),
            },
            false,
        );
        assert!(
            after_opus_13.target_bitrate_kbps >= 5_000 && after_opus_13.target_fps == 60,
            "1/13 idle Opus audio drop must not slam 2 Mbps/30fps: got {after_opus_13:?}"
        );

        t += Duration::from_secs(1);
        let after_opus_14 = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(24),
                sent_packets_delta: 14,
                lost_packets_delta: 2,
                congestion_events_delta: 2,
                cwnd_bytes: 2 * 1024,
                actual_send_kbps: Some(24),
            },
            false,
        );
        assert!(
            after_opus_14.target_bitrate_kbps >= 4_000 && after_opus_14.target_fps == 60,
            "2/14 idle Opus audio drop must not slam 2 Mbps/30fps: got {after_opus_14:?}"
        );
    }

    #[test]
    fn abr_wifi_post_loss_idle_screen_does_not_blindly_reinflate_to_50mbps() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 120);
        let mut t = Instant::now();
        // Establish 4ms Wi-Fi baseline, then hit a real active burst drop (`loss=34/243` at 8 Mbps).
        let _ = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(4),
                sent_packets_delta: 200,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 256 * 1024,
                actual_send_kbps: Some(25_000),
            },
            false,
        );
        t += Duration::from_millis(250);
        let dropped = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(4),
                sent_packets_delta: 243,
                lost_packets_delta: 34,
                congestion_events_delta: 2,
                cwnd_bytes: 226 * 1024,
                actual_send_kbps: Some(7_906),
            },
            false,
        );
        assert_eq!(dropped.target_bitrate_kbps, 35_000);

        // 10 seconds of static idle Wi-Fi (`send=25k`) must hold below 50 Mbps (`<= 1.25 * 35M = 43.75M`)
        // instead of blindly inflating back to 50 Mbps and overflowing Wi-Fi on next scroll.
        let mut latest = dropped;
        for _ in 0..40 {
            t += Duration::from_millis(250);
            latest = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(4),
                    sent_packets_delta: 14,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 226 * 1024,
                    actual_send_kbps: Some(25),
                },
                false,
            );
        }
        assert!(
            latest.target_bitrate_kbps <= 43_750,
            "post-loss idle Wi-Fi must not blindly re-inflate to 50 Mbps: got {}",
            latest.target_bitrate_kbps
        );
    }

    #[test]
    fn abr_cold_start_zero_loss_16kib_cwnd_on_wan_never_slams_to_2mbps_30fps() {
        // Reproduce live 2026-12-20 04:12:39Z & 04:48:20Z WAN cold-start collapse:
        // Initial keyframe burst on a 37ms WAN link encounters a single zero-loss `cwnd=16KiB`
        // tick at `rtt=110ms` (`lost=0/24, cong=0`). Must NOT slam 12.5 Mbps / 60fps -> 2 Mbps / 30fps!
        let mut abr = AbrController::with_caps(8_000, 50_000, 120);
        let mut t = Instant::now();
        for (rtt_ms, cwnd_kib, send_kbps) in [(37, 33, 16), (37, 76, 2_510)] {
            let _ = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 48,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: cwnd_kib * 1024,
                    actual_send_kbps: Some(send_kbps),
                },
                false,
            );
            t += Duration::from_millis(250);
        }
        let pre = abr.current_action();
        assert!(pre.target_bitrate_kbps >= 8_000 && pre.target_fps >= 60);

        // Transient zero-loss cold-start `cwnd=16KiB` tick at `rtt=110ms` -> granted grace!
        let during_grace = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(110),
                sent_packets_delta: 69,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 16 * 1024,
                actual_send_kbps: Some(2_349),
            },
            false,
        );
        assert!(
            during_grace.target_bitrate_kbps >= 8_000 && during_grace.target_fps >= 60,
            "zero-loss cold-start 16 KiB cwnd tick must not slam WAN bitrate to 2 Mbps / 30fps: got {during_grace:?}"
        );

        // If tiny 16 KiB cwnd truly persists beyond cold-start grace ticks, enforce cwnd cap cleanly.
        let mut persisted = during_grace;
        for _ in 0..3 {
            t += Duration::from_millis(250);
            persisted = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(110),
                    sent_packets_delta: 69,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 16 * 1024,
                    actual_send_kbps: Some(2_349),
                },
                false,
            );
        }
        assert_eq!(
            persisted.target_bitrate_kbps, ABR_MIN_KBPS,
            "genuine persistent tiny cwnd past cold-start grace must still enforce cwnd ceiling"
        );
    }

    #[test]
    fn zero_send_idle_background_rtt_inflation_never_cascades_bitrate_down() {
        let mut abr = AbrController::with_caps(35_000, 50_000, 120);
        let t0 = Instant::now();
        // Establish active LAN baseline at 5ms / 35 Mbps / 120fps.
        let active = abr.on_network_sample_at(
            t0,
            TransportStatsSample {
                rtt: Duration::from_millis(5),
                sent_packets_delta: 400,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 512 * 1024,
                actual_send_kbps: Some(32_000),
            },
            false,
        );
        assert_eq!(active.target_bitrate_kbps, 35_000);

        // Desktop goes completely idle (`actual_send_kbps == Some(0)`, `0%` loss) while Wi-Fi
        // power-save / DTIM beacon sleep inflates ping RTT to 180ms across 10 consecutive ticks.
        let mut t = t0;
        for _ in 0..10 {
            t += Duration::from_millis(250);
            let idle = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(180),
                    sent_packets_delta: 2,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 16 * 1024,
                    actual_send_kbps: Some(0),
                },
                false,
            );
            assert_eq!(
                idle.target_bitrate_kbps, 35_000,
                "idle zero-send Wi-Fi power-save RTT inflation must never cascade bitrate down"
            );
        }

        // Immediate active resume on clean 6ms LAN must NOT suffer a false extreme-inflation
        // 0.70x slash from stale idle power-save RTT polluting `ewma_rtt_ms`.
        t += Duration::from_millis(250);
        let resumed = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(6),
                sent_packets_delta: 300,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 512 * 1024,
                actual_send_kbps: Some(15_000),
            },
            false,
        );
        assert_eq!(
            resumed.target_bitrate_kbps, 35_000,
            "resuming active video at 6ms after idle power-save pings must hold 35 Mbps"
        );
    }

    #[test]
    fn zero_loss_lan_50mbps_survives_wifi_jitter_with_small_1ms_bdp_cwnd() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 120);
        let t0 = Instant::now();

        // Establish 1ms LAN baseline at 50 Mbps / 120fps.
        let mut t = t0;
        let seeded = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(1),
                sent_packets_delta: 600,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
                cwnd_bytes: 24 * 1024,
                actual_send_kbps: Some(42_000),
            },
            false,
        );
        assert_eq!(seeded.target_bitrate_kbps, 50_000);

        // Transient 14–16ms zero-loss Wi-Fi jitter with 1ms-BDP cwnd (16–24 KB) on BOTH active
        // high-motion (42 Mbps) and app-limited (8 Mbps) LAN ticks MUST hold 50,000 kbps
        // (never crashing to ~5,000 kbps)!
        for &(ms, cwnd_kb, send_kbps) in &[
            (14u64, 16u64, 42_000u32),
            (16, 20, 40_000),
            (15, 16, 8_000),
            (16, 18, 45_000),
            (14, 24, 38_000),
        ] {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(ms),
                    sent_packets_delta: 400,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: cwnd_kb * 1024,
                    actual_send_kbps: Some(send_kbps),
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 50_000,
                "zero-loss LAN {ms}ms Wi-Fi jitter with {cwnd_kb} KB cwnd (send={send_kbps}) must not crash 50 Mbps"
            );
        }

        // Genuine packet loss on the same 16ms / 16 KB cwnd MUST still back off & enforce CWND cap!
        t += Duration::from_millis(250);
        let lossy = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(16),
                sent_packets_delta: 200,
                lost_packets_delta: 10,
                congestion_events_delta: 2,
                cwnd_bytes: 16 * 1024,
                actual_send_kbps: Some(40_000),
            },
            false,
        );
        assert!(
            lossy.target_bitrate_kbps < 35_000,
            "genuine loss on LAN must still back off bitrate, got {}",
            lossy.target_bitrate_kbps
        );
    }

    #[test]
    fn lan_flat_micro_drop_noise_holds_50mbps_and_active_recovery_uses_fast_step() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 60);
        let mut t = Instant::now();
        // Establish 2ms Wi-Fi LAN baseline at 50 Mbps.
        for _ in 0..4 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(2),
                    sent_packets_delta: 950,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 1024 * 1024,
                    actual_send_kbps: Some(46_000),
                },
                false,
            );
        }

        // 2 scattered air drops across 100 RTT rounds (0.21% loss, cong=2) and 4-packet A-MPDU
        // burst (0.42% loss, cong=2) at flat 2–4ms RTT MUST hold 50,000 kbps.
        for &(lost, cong, rtt_ms) in &[(2u64, 2u64, 2u64), (3, 2, 4), (4, 2, 3)] {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 950,
                    lost_packets_delta: lost,
                    congestion_events_delta: cong,
                    cwnd_bytes: 1024 * 1024,
                    actual_send_kbps: Some(46_000),
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 50_000,
                "LAN micro-drop ({lost}/950, cong={cong}, rtt={rtt_ms}ms) must hold 50 Mbps"
            );
        }

        // Genuine 2.5% burst loss DOES back off to 35 Mbps (0.70x) and records ceiling.
        t += Duration::from_millis(250);
        let dropped = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(4),
                sent_packets_delta: 800,
                lost_packets_delta: 20,
                congestion_events_delta: 2,
                cwnd_bytes: 1024 * 1024,
                actual_send_kbps: Some(44_000),
            },
            false,
        );
        assert_eq!(dropped.target_bitrate_kbps, 35_000);

        // Active zero-loss LAN gameplay (`actual_send_kbps = 34_000`, not app-limited) recovers at
        // the full +3_000 kbps/s step rather than crawling at +1_250 kbps/s for 120s.
        let mut recovered = dropped;
        for _ in 0..4 {
            t += Duration::from_millis(250);
            recovered = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(2),
                    sent_packets_delta: 800,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 1024 * 1024,
                    actual_send_kbps: Some(34_000),
                },
                false,
            );
        }
        assert_eq!(
            recovered.target_bitrate_kbps, 38_000,
            "active zero-loss LAN recovery should step +3_000 kbps/s instead of +1_250"
        );
    }

    #[test]
    fn exam_rc7_lan_5pkt_microburst_holds_bitrate_without_cwnd_collapse_or_120s_ceiling_latch() {
        let mut abr = AbrController::with_caps(50_000, 50_000, 60);
        let mut t = Instant::now();
        // Establish 1ms wired 10GbE -> 2.5GbE LAN baseline at 50 Mbps.
        for _ in 0..4 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(1),
                    sent_packets_delta: 1_000,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    cwnd_bytes: 256 * 1024,
                    actual_send_kbps: Some(46_000),
                },
                false,
            );
        }
        assert_eq!(abr.current_action().target_bitrate_kbps, 50_000);
        assert_eq!(abr.measured_ceiling_kbps(), None);

        // 5-packet and 7-packet switch micro-bursts (< 0.8% loss, cong <= 2) with brief RTT bump
        // (`12ms` -> `ewma_rtt_ms` inflated to ~4-6ms) and small 1ms-BDP cwnd (`24 KiB`):
        // previously `lost > 4` flipped `effective_rtt_ms` to `ewma_rtt_ms`, collapsing cwnd_cap
        // and latching the 120s `non_lan_measured_ceiling_kbps`!
        for &(lost, cong, rtt_ms) in &[(5u64, 1u64, 12u64), (7, 2, 14), (6, 2, 10)] {
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    sent_packets_delta: 1_000,
                    lost_packets_delta: lost,
                    congestion_events_delta: cong,
                    cwnd_bytes: 24 * 1024,
                    actual_send_kbps: Some(45_000),
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 50_000,
                "wired LAN {lost}/1000 micro-burst must hold 50 Mbps without CWND collapse"
            );
            assert_eq!(
                abr.measured_ceiling_kbps(),
                None,
                "wired LAN micro-burst must never latch 120s bottleneck ceiling"
            );
        }

        // Moderate flat-delay LAN loss (0.9% = 9/1000, < 1.5% and inflation < 20ms) gently steps
        // down via mild_loss without CWND collapse to ewma_rtt_ms or latching the 120s ceiling.
        t += Duration::from_millis(250);
        let moderate = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(12),
                sent_packets_delta: 1_000,
                lost_packets_delta: 9,
                congestion_events_delta: 1,
                cwnd_bytes: 24 * 1024,
                actual_send_kbps: Some(45_000),
            },
            false,
        );
        assert_eq!(
            moderate.target_bitrate_kbps, 42_500,
            "0.9% LAN loss should apply gentle 0.85x mild backoff without CWND collapse"
        );
        assert_eq!(
            abr.measured_ceiling_kbps(),
            None,
            "sub-1.5% flat-delay LAN tick must not latch 120s ceiling"
        );

        // Genuine sustained LAN congestion (>= 1.5% loss) MUST still back off and latch ceiling.
        t += Duration::from_secs(1);
        let severe = abr.on_network_sample_at(
            t,
            TransportStatsSample {
                rtt: Duration::from_millis(10),
                sent_packets_delta: 1_000,
                lost_packets_delta: 20, // 2.0% real loss
                congestion_events_delta: 2,
                cwnd_bytes: 256 * 1024,
                actual_send_kbps: Some(40_000),
            },
            false,
        );
        assert!(severe.target_bitrate_kbps < 40_000);
        assert!(
            abr.measured_ceiling_kbps().is_some(),
            "real >= 1.5% LAN congestion must still latch bottleneck ceiling"
        );
    }

    #[test]
    fn exam_rc7_lan_sub15ms_awaiting_media_16kib_cwnd_exempt_from_weak_path_clamp() {
        let mut abr = AbrController::with_caps(35_000, 50_000, 120);
        let t0 = Instant::now();

        // On sub-15ms LAN before frame #1 (`awaiting_media == true`), BBR's 16 KiB initial cwnd
        // MUST NOT clamp 35 Mbps / 60fps down to 4 Mbps / 30fps!
        for rtt_ms in [1u64, 2, 8, 14] {
            abr.reset_for_path(35_000, 60);
            let act = abr.on_network_sample_at(
                t0,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    cwnd_bytes: 16 * 1024,
                    actual_send_kbps: Some(0),
                    ..Default::default()
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 35_000,
                "sub-15ms LAN ({rtt_ms}ms) with 16 KiB initial cwnd must not clamp before frame #1"
            );
            assert_eq!(act.target_fps, 60);
        }

        // Non-LAN (>= 15ms) with <= 24 KiB initial cwnd MUST still clamp to weak-path 4 Mbps / 30fps.
        for rtt_ms in [15u64, 45, 120] {
            abr.reset_for_path(20_000, 60);
            let act = abr.on_network_sample_at(
                t0,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    cwnd_bytes: 16 * 1024,
                    actual_send_kbps: Some(0),
                    ..Default::default()
                },
                false,
            );
            assert_eq!(
                act.target_bitrate_kbps, 4_000,
                "non-LAN ({rtt_ms}ms) with 16 KiB initial cwnd must still clamp to 4 Mbps"
            );
            assert_eq!(act.target_fps, 30);
        }
    }

    #[test]
    fn anti_sawtooth_congestion_ceiling_memory_eliminates_repeated_50mbps_lan_wall_slams() {
        // Reproduces GTA VI 14-min Wi-Fi telemetry: repeated 50 Mbps -> 35 Mbps congestion wall
        // slams every 5-10 seconds during active gaming (`!is_app_limited`).
        let mut abr = AbrController::with_caps(50_000, 50_000, 120);
        let mut t = Instant::now();
        let clean = |send_kbps: u32| TransportStatsSample {
            rtt: Duration::from_millis(4),
            sent_packets_delta: 800,
            lost_packets_delta: 0,
            congestion_events_delta: 0,
            cwnd_bytes: 128 * 1024,
            actual_send_kbps: Some(send_kbps),
        };
        let wall_drop = |send_kbps: u32| TransportStatsSample {
            rtt: Duration::from_millis(5),
            sent_packets_delta: 500,
            lost_packets_delta: 50, // 10% tail drop burst
            congestion_events_delta: 3,
            cwnd_bytes: 128 * 1024,
            actual_send_kbps: Some(send_kbps),
        };

        // Warm 4ms LAN baseline at 50 Mbps.
        for _ in 0..4 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(t, clean(46_000), false);
        }

        // Hit #1 at 50 Mbps -> drops to 35 Mbps, records band without locking soft ceiling so a
        // single transient glitch still recovers briskly (+3 Mbps/s).
        t += Duration::from_millis(250);
        let hit1 = abr.on_network_sample_at(t, wall_drop(45_000), false);
        assert_eq!(hit1.target_bitrate_kbps, 35_000);
        assert_eq!(abr.congestion_hits_in_band(), 1);
        assert_eq!(abr.soft_ceiling_kbps(), None);

        // Active recovery climbs back to 50 Mbps over 5s.
        for _ in 0..20 {
            t += Duration::from_millis(250);
            abr.on_network_sample_at(t, clean(38_000), false);
        }
        assert_eq!(abr.current_action().target_bitrate_kbps, 50_000);

        // Hit #2 at 50 Mbps (within 45s) -> latches soft ceiling (~41 Mbps) with 10s hold!
        t += Duration::from_millis(250);
        let hit2 = abr.on_network_sample_at(t, wall_drop(45_000), false);
        assert_eq!(hit2.target_bitrate_kbps, 35_000);
        assert_eq!(abr.congestion_hits_in_band(), 2);
        let ceiling = abr
            .soft_ceiling_kbps()
            .expect("2nd congestion hit in same band must latch soft ceiling");
        assert!(
            (38_000..=42_000).contains(&ceiling),
            "soft ceiling must sit safely below 50 Mbps wall, got {ceiling}"
        );

        // During the 10s hold window, active gaming smoothly recovers up to `ceiling` and HOLDS
        // rock-steady instead of slamming 50 Mbps again 5 seconds later!
        for _ in 0..36 {
            // 9.0 seconds
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(t, clean(36_000), false);
            assert!(
                act.target_bitrate_kbps <= ceiling,
                "bitrate {} exceeded soft ceiling {} during exponential hold",
                act.target_bitrate_kbps,
                ceiling
            );
        }
        assert_eq!(abr.current_action().target_bitrate_kbps, ceiling);

        // After the 10s hold expires, conservative re-probe advances slowly (+1 Mbps / 2s).
        for _ in 0..16 {
            // +4.0 seconds (now 13s after hit2)
            t += Duration::from_millis(250);
            abr.on_network_sample_at(t, clean(ceiling), false);
        }
        let probed = abr.current_action().target_bitrate_kbps;
        assert!(
            probed > ceiling && probed <= ceiling + 2_000,
            "post-hold conservative re-probe should advance slowly (+1M/2s), got {probed} vs ceiling {ceiling}"
        );

        // Hit #3 near the band triggers a longer 20s hold (exponential backoff).
        t += Duration::from_millis(250);
        let _ = abr.on_network_sample_at(t, wall_drop(probed), false);
        assert_eq!(abr.congestion_hits_in_band(), 3);
        let tighter_ceiling = abr.soft_ceiling_kbps().unwrap();
        assert!(tighter_ceiling <= ceiling);
        for _ in 0..76 {
            // 19.0 seconds (< 20s hold)
            t += Duration::from_millis(250);
            let act = abr.on_network_sample_at(t, clean(tighter_ceiling), false);
            assert!(
                act.target_bitrate_kbps <= tighter_ceiling,
                "3rd hit must enforce >= 20s exponential hold (got {} > {})",
                act.target_bitrate_kbps,
                tighter_ceiling
            );
        }

        // Roaming clears all anti-sawtooth ceiling memory cleanly.
        abr.reset_stats_on_roam();
        assert_eq!(abr.soft_ceiling_kbps(), None);
        assert_eq!(abr.congestion_hits_in_band(), 0);
    }
}
