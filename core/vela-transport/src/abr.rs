//! RTT-gradient adaptive bitrate controller (ABR) for QUIC Stream-per-Frame video.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrAction {
    pub target_bitrate_kbps: u32,
    pub target_fps: u8,
}

pub const ABR_MIN_KBPS: u32 = 2_000;
pub const ABR_DEFAULT_MAX_KBPS: u32 = 25_000;
pub const ABR_HARD_MAX_KBPS: u32 = 50_000;
pub const ABR_MIN_FPS: u8 = 30;
pub const ABR_DEFAULT_MAX_FPS: u8 = 60;
pub const ABR_HARD_MAX_FPS: u8 = 120;

pub struct AbrController {
    min_kbps: u32,
    max_kbps: u32,
    max_fps: u8,
    current_kbps: u32,
    current_fps: u8,
    baseline_rtt_ms: f64,
    ewma_rtt_ms: f64,
    stable_ticks: u32,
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
            stable_ticks: 0,
        }
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn max_fps(&self) -> u8 {
        self.max_fps
    }

    /// Updates the bitrate and frame-rate ceiling dynamically (up to 50_000 kbps / 120 fps).
    pub fn set_caps(&mut self, max_kbps: u32, max_fps: u8) {
        self.max_kbps = max_kbps.clamp(self.min_kbps, ABR_HARD_MAX_KBPS);
        self.max_fps = max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
        self.current_kbps = self.current_kbps.min(self.max_kbps);
        if self.current_fps > self.max_fps
            || (self.current_kbps >= 12_000 && (self.ewma_rtt_ms == 0.0 || self.ewma_rtt_ms < 10.0))
        {
            self.current_fps = self.max_fps;
        }
    }

    /// Feed a periodic (e.g. 250ms) RTT sample and whether a reference frame stalled.
    pub fn on_sample(&mut self, rtt: Duration, ref_stalled: bool) -> AbrAction {
        let rtt_ms = rtt.as_secs_f64() * 1000.0;
        if self.baseline_rtt_ms == 0.0 {
            self.baseline_rtt_ms = rtt_ms.max(1.0);
            self.ewma_rtt_ms = self.baseline_rtt_ms;
        } else {
            self.baseline_rtt_ms = self.baseline_rtt_ms.min(rtt_ms.max(1.0));
            self.ewma_rtt_ms = 0.75 * self.ewma_rtt_ms + 0.25 * rtt_ms;
        }

        let inflation = self.ewma_rtt_ms - self.baseline_rtt_ms;

        if ref_stalled || inflation > 45.0 {
            // Multiplicative decrease on real queuing delay or stall (handles Tailscale DERP gracefully)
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
        } else if inflation < 12.0 {
            self.stable_ticks += 1;
            if self.stable_ticks >= 4 {
                let step = if self.max_kbps > ABR_DEFAULT_MAX_KBPS && self.ewma_rtt_ms < 5.0 {
                    2_000
                } else {
                    1_000
                };
                self.current_kbps = (self.current_kbps + step).min(self.max_kbps);
                if self.current_kbps >= 12_000 && self.ewma_rtt_ms < 10.0 {
                    self.current_fps = self.max_fps;
                } else if self.current_kbps >= 6_000 {
                    self.current_fps = ABR_DEFAULT_MAX_FPS.min(self.max_fps);
                }
                self.stable_ticks = 0;
            }
        } else {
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
}
