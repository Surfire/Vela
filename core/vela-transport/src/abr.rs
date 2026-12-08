//! ABR 2.0 adaptive bitrate & frame-rate controller for QUIC Stream-per-Frame video.
//!
//! Improvements over v0.3:
//! - 20-second sliding-window min-RTT baseline (cleanly re-anchors on Wi-Fi <-> 5G roaming).
//! - Packet loss & congestion-event signals from `quinn` / `iroh` `Connection::stats()`.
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

/// Periodic network telemetry snapshot fed into ABR 2.0.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransportStatsSample {
    pub rtt: Duration,
    pub lost_packets_delta: u64,
    pub sent_packets_delta: u64,
    pub congestion_events_delta: u64,
}

pub const ABR_MIN_KBPS: u32 = 2_000;
pub const ABR_DEFAULT_MAX_KBPS: u32 = 25_000;
pub const ABR_HARD_MAX_KBPS: u32 = 50_000;
pub const ABR_MIN_FPS: u8 = 30;
pub const ABR_DEFAULT_MAX_FPS: u8 = 60;
pub const ABR_HARD_MAX_FPS: u8 = 120;

/// Sliding window duration for min-RTT baseline estimation (handles Wi-Fi <-> 5G handoffs).
pub const BASELINE_RTT_WINDOW: Duration = Duration::from_secs(20);

pub struct AbrController {
    min_kbps: u32,
    max_kbps: u32,
    max_fps: u8,
    current_kbps: u32,
    current_fps: u8,
    baseline_rtt_ms: f64,
    ewma_rtt_ms: f64,
    rtt_window: VecDeque<(Instant, f64)>,
    stable_ticks: u32,
    in_startup_ramp: bool,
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
            max_fps: clamped_max_fps,
            current_kbps: clamped,
            current_fps: clamped_max_fps.min(ABR_DEFAULT_MAX_FPS),
            baseline_rtt_ms: 0.0,
            ewma_rtt_ms: 0.0,
            rtt_window: VecDeque::with_capacity(96),
            stable_ticks: 0,
            in_startup_ramp: true,
            last_had_loss: false,
        }
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn max_fps(&self) -> u8 {
        self.max_fps
    }

    pub fn baseline_rtt_ms(&self) -> f64 {
        self.baseline_rtt_ms
    }

    /// Updates the bitrate and frame-rate ceiling dynamically (up to 50_000 kbps / 120 fps).
    pub fn set_caps(&mut self, max_kbps: u32, max_fps: u8) {
        let raised_kbps = max_kbps > self.max_kbps;
        self.max_kbps = max_kbps.clamp(self.min_kbps, ABR_HARD_MAX_KBPS);
        self.max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        self.current_kbps = self.current_kbps.min(self.max_kbps);
        if raised_kbps && !self.last_had_loss {
            self.in_startup_ramp = true;
        }
        let inflation = (self.ewma_rtt_ms - self.baseline_rtt_ms).max(0.0);
        if self.current_fps > self.max_fps
            || (self.current_kbps >= 12_000 && !self.last_had_loss && inflation < 10.0)
        {
            self.current_fps = self.max_fps;
        }
    }

    /// Feed a periodic (e.g. 250ms) RTT sample and whether a reference frame stalled.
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
            self.ewma_rtt_ms = 0.75 * self.ewma_rtt_ms + 0.25 * rtt_ms;
        }

        let inflation = (self.ewma_rtt_ms - self.baseline_rtt_ms).max(0.0);
        let loss_rate = if sample.sent_packets_delta >= 10 {
            sample.lost_packets_delta as f64 / sample.sent_packets_delta as f64
        } else {
            0.0
        };
        let zero_loss = sample.lost_packets_delta == 0 && sample.congestion_events_delta == 0;
        let severe_loss = loss_rate > 0.02 || sample.congestion_events_delta >= 2;
        let mild_loss = !severe_loss
            && (sample.congestion_events_delta == 1
                || (loss_rate > 0.005 && sample.lost_packets_delta >= 2));

        self.last_had_loss = !zero_loss || ref_stalled;

        if ref_stalled || inflation > 45.0 || severe_loss {
            // Multiplicative decrease on real queuing delay, packet loss, or reference stall.
            self.in_startup_ramp = false;
            self.current_kbps = ((self.current_kbps as f64) * 0.70) as u32;
            self.current_kbps = self.current_kbps.max(self.min_kbps);
            self.current_fps = if self.current_kbps <= 4_000 {
                ABR_MIN_FPS
            } else if self.current_kbps <= 12_000 {
                ABR_DEFAULT_MAX_FPS.min(self.max_fps)
            } else {
                self.max_fps
            };
            self.stable_ticks = 0;
        } else if mild_loss {
            // Gentle 0.85x backoff on isolated congestion/loss signal without crashing bitrate.
            self.in_startup_ramp = false;
            self.current_kbps = (((self.current_kbps as f64) * 0.85) as u32).max(self.min_kbps);
            if self.current_kbps <= 4_000 {
                self.current_fps = ABR_MIN_FPS;
            } else if self.current_kbps <= 12_000 {
                self.current_fps = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
            }
            self.stable_ticks = 0;
        } else if inflation < 12.0 && zero_loss {
            self.stable_ticks += 1;
            let ramp_ticks = if self.in_startup_ramp && inflation < 8.0 {
                2
            } else {
                4
            };
            if self.stable_ticks >= ramp_ticks {
                if self.in_startup_ramp && inflation < 8.0 {
                    // Fast multiplicative startup ramp (+25%, at least +2 Mbps) on clean zero-loss paths.
                    let mult_target = ((self.current_kbps as f64) * 1.25).round() as u32;
                    let next = mult_target.max(self.current_kbps.saturating_add(2_000));
                    self.current_kbps = next.min(self.max_kbps);
                    if self.current_kbps >= self.max_kbps {
                        self.in_startup_ramp = false;
                    }
                } else {
                    let step = if self.max_kbps > ABR_DEFAULT_MAX_KBPS && inflation < 5.0 {
                        2_000
                    } else {
                        1_000
                    };
                    self.current_kbps = (self.current_kbps + step).min(self.max_kbps);
                }

                // Gate high refresh rates (90/120fps) on low queuing inflation + zero loss + bandwidth
                // rather than an arbitrary `<10ms` absolute RTT gate.
                if self.current_kbps >= 12_000 && inflation < 10.0 {
                    self.current_fps = self.max_fps;
                } else if self.current_kbps >= 6_000 {
                    self.current_fps = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
                }
                self.stable_ticks = 0;
            }
        } else {
            self.in_startup_ramp = false;
            self.stable_ticks = 0;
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
            latest = abr.on_sample(Duration::from_millis(12), false);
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
            latest = abr.on_sample(Duration::from_millis(2), false);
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
        let mut latest = abr.on_sample(Duration::from_millis(1), false);
        assert_eq!(latest.target_bitrate_kbps, 20_000);

        // Low-RTT LAN/USB-C climbs smoothly to 50_000 kbps & 120 fps
        for _ in 0..80 {
            latest = abr.on_sample(Duration::from_millis(1), false);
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
            recovered = abr.on_network_sample_at(
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(55),
                    ..Default::default()
                },
                false,
            );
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
            },
            false,
        );
        assert_eq!(after_loss.target_bitrate_kbps, 35_000);
    }
}
