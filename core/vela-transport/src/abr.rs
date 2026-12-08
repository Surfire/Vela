//! RTT-gradient adaptive bitrate controller (ABR) for QUIC Stream-per-Frame video.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrAction {
    pub target_bitrate_kbps: u32,
    pub target_fps: u8,
}

pub struct AbrController {
    min_kbps: u32,
    max_kbps: u32,
    current_kbps: u32,
    current_fps: u8,
    baseline_rtt_ms: f64,
    ewma_rtt_ms: f64,
    stable_ticks: u32,
}

impl AbrController {
    pub fn new(initial_kbps: u32) -> Self {
        let clamped = initial_kbps.clamp(2_000, 25_000);
        Self {
            min_kbps: 2_000,
            max_kbps: 25_000,
            current_kbps: clamped,
            current_fps: 60,
            baseline_rtt_ms: 0.0,
            ewma_rtt_ms: 0.0,
            stable_ticks: 0,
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
            self.current_fps = if self.current_kbps <= 4_000 { 30 } else { 60 };
            self.stable_ticks = 0;
        } else if inflation < 12.0 {
            self.stable_ticks += 1;
            if self.stable_ticks >= 4 {
                self.current_kbps = (self.current_kbps + 1_000).min(self.max_kbps);
                if self.current_kbps >= 6_000 {
                    self.current_fps = 60;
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
}
