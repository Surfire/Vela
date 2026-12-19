//! Unified single-source-of-truth rate controller (`rate_control.rs`).
//!
//! Eliminates dual-ABR Split-Brain between `StreamPerFrame` (`AbrController`) and `VelaRtc`
//! (`GccController`):
//! - Owns ONE authoritative cap envelope (`max_kbps`, `max_fps`, `ultra_low_rtt_floor_kbps`)
//!   applied atomically across both transport modes.
//! - Owns ONE active rate state: `StreamPerFrame` ticks only advance the controller while in
//!   `StreamPerFrame` mode (in `VelaRtc` mode, legacy stream ticks are structurally no-ops
//!   returning the authoritative GCC media action).
//! - Transitions `StreamPerFrame <-> VelaRtc` atomically inside one struct lock without
//!   external `AtomicU64` packing or manual `seed_rate` synchronization across FFI/Windows hosts,
//!   and propagates proven `VelaRtc` `acked_receive_kbps` bottlenecks back into `StreamPerFrame`
//!   so returning from `VelaRtc` never blindly inflates into a finite pipe.

use std::time::{Duration, Instant};

use vela_protocol::VideoFeedbackDatagram;

use crate::abr::{ABR_MIN_KBPS, AbrAction, AbrController, TransportStatsSample};
use crate::rtc::gcc::{BandwidthUsage, GccController};
use crate::rtc::router::VideoTransportMode;

pub struct UnifiedRateController {
    stream: AbrController,
    gcc: GccController,
    rtc_media_action: Option<AbrAction>,
}

impl UnifiedRateController {
    pub fn new(initial_kbps: u32, max_kbps: u32, max_fps: u8) -> Self {
        let stream = AbrController::with_caps(initial_kbps, max_kbps, max_fps);
        let gcc = GccController::new(initial_kbps, stream.max_kbps(), stream.max_fps());
        Self {
            stream,
            gcc,
            rtc_media_action: None,
        }
    }

    pub fn max_kbps(&self) -> u32 {
        self.stream.max_kbps()
    }

    pub fn max_fps(&self) -> u8 {
        self.stream.max_fps()
    }

    pub fn ultra_low_rtt_floor_kbps(&self) -> u32 {
        self.stream.ultra_low_rtt_floor_kbps()
    }

    pub fn set_ultra_low_rtt_floor_kbps(&mut self, floor_kbps: u32) -> (u32, u8) {
        self.stream.set_ultra_low_rtt_floor_kbps(floor_kbps);
        let caps = (self.stream.max_kbps(), self.stream.max_fps());
        self.gcc.set_caps(caps.0, caps.1);
        self.clamp_rtc_media_action(caps.0, caps.1);
        caps
    }

    pub fn set_caps(&mut self, max_kbps: u32, max_fps: u8) -> (u32, u8) {
        self.stream.set_caps(max_kbps, max_fps);
        let caps = (self.stream.max_kbps(), self.stream.max_fps());
        self.gcc.set_caps(caps.0, caps.1);
        self.clamp_rtc_media_action(caps.0, caps.1);
        caps
    }

    pub fn seed_rate(&mut self, kbps: u32, fps: u8, now: Instant) -> AbrAction {
        self.stream.seed_rate(kbps, fps);
        let synced = self.stream.current_action();
        self.gcc
            .seed_rate(synced.target_bitrate_kbps, synced.target_fps, now);
        let action = self.gcc.current_action();
        self.rtc_media_action = Some(action);
        action
    }

    /// Synchronizes state cleanly across a `StreamPerFrame <-> VelaRtc` mode transition.
    pub fn on_mode_transition(
        &mut self,
        prev: VideoTransportMode,
        next: VideoTransportMode,
        now: Instant,
        proven_acked_kbps: Option<u32>,
    ) {
        if prev == next {
            return;
        }
        match (prev, next) {
            (VideoTransportMode::StreamPerFrame, VideoTransportMode::VelaRtc) => {
                let current = self.stream.current_action();
                self.gcc
                    .seed_rate(current.target_bitrate_kbps, current.target_fps, now);
                self.rtc_media_action = Some(self.gcc.current_action());
            }
            (VideoTransportMode::VelaRtc, VideoTransportMode::StreamPerFrame) => {
                let current = self.current_action(VideoTransportMode::VelaRtc);
                self.stream
                    .seed_rate(current.target_bitrate_kbps, current.target_fps);
                if let Some(acked) = proven_acked_kbps.filter(|&k| k > 0) {
                    self.stream.record_external_bottleneck_kbps(now, acked);
                }
                self.rtc_media_action = None;
            }
            _ => {}
        }
    }

    /// Feeds a periodic QUIC transport sample (`StreamPerFrame` path).
    ///
    /// **Single-source-of-truth invariant**: while `active_mode == VideoTransportMode::VelaRtc`,
    /// stream samples NEVER mutate GCC or override `VelaRtc`'s target rate; returns the
    /// authoritative `VelaRtc` media action unchanged.
    pub fn on_stream_sample(
        &mut self,
        active_mode: VideoTransportMode,
        now: Instant,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        if active_mode == VideoTransportMode::VelaRtc {
            return self.current_action(VideoTransportMode::VelaRtc);
        }
        self.stream.on_network_sample_at(now, sample, ref_stalled)
    }

    /// Feeds a `0x18 VideoFeedbackDatagram` into Delay-Gradient GCC ABR 3.0 and computes the
    /// budget-coupled media bitrate target (`media * (1 + fec) <= wire_budget`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_rtc_feedback(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        fec_ratio: f64,
        observed_loss_rate: f64,
    ) -> AbrAction {
        self.on_rtc_feedback_with_send_epoch(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            None,
            fec_ratio,
            observed_loss_rate,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_rtc_feedback_with_send_epoch(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        fec_ratio: f64,
        observed_loss_rate: f64,
    ) -> AbrAction {
        let gcc_action = self.gcc.on_feedback_with_rates_and_send_epoch(
            feedback,
            now,
            rtt,
            Some(send_kbps),
            effective_acked_kbps,
            last_acked_packet_sent_at,
        );
        let action = if fec_ratio > 0.0
            && (observed_loss_rate > 0.02
                || self.gcc.bandwidth_usage() == BandwidthUsage::Overusing
                || effective_acked_kbps.is_some_and(|acked| {
                    ((f64::from(gcc_action.target_bitrate_kbps)) * (1.0 + fec_ratio)).round() as u32
                        > acked
                })) {
            let media_kbps = ((f64::from(gcc_action.target_bitrate_kbps)) / (1.0 + fec_ratio))
                .round()
                .max(f64::from(ABR_MIN_KBPS)) as u32;
            AbrAction {
                target_bitrate_kbps: media_kbps,
                target_fps: gcc_action.target_fps,
            }
        } else {
            gcc_action
        };
        self.rtc_media_action = Some(action);
        action
    }

    pub fn current_action(&self, active_mode: VideoTransportMode) -> AbrAction {
        match active_mode {
            VideoTransportMode::VelaRtc => self
                .rtc_media_action
                .unwrap_or_else(|| self.gcc.current_action()),
            VideoTransportMode::StreamPerFrame => self.stream.current_action(),
        }
    }

    pub fn latest_rtc_action(&self) -> Option<AbrAction> {
        self.rtc_media_action
    }

    pub fn gcc(&self) -> &GccController {
        &self.gcc
    }

    pub fn stream(&self) -> &AbrController {
        &self.stream
    }

    pub fn reset_on_roam(&mut self, now: Instant) {
        self.gcc.reset_on_roam(now);
    }

    fn clamp_rtc_media_action(&mut self, max_kbps: u32, max_fps: u8) {
        if let Some(ref mut act) = self.rtc_media_action {
            act.target_bitrate_kbps = act.target_bitrate_kbps.clamp(ABR_MIN_KBPS, max_kbps);
            act.target_fps = act.target_fps.min(max_fps);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::TwccArrivalSample;

    #[test]
    fn unified_caps_and_ultra_low_rtt_floor_sync_atomically_across_modes() {
        let mut ctrl = UnifiedRateController::new(20_000, 25_000, 60);
        assert_eq!(ctrl.set_ultra_low_rtt_floor_kbps(45_000), (45_000, 60));
        assert_eq!(ctrl.max_kbps(), 45_000);
        assert_eq!(ctrl.gcc().max_kbps(), 45_000);

        // Late 60Hz / 25 Mbps cap preserves the 45 Mbps USB floor in BOTH Stream and GCC.
        assert_eq!(ctrl.set_caps(25_000, 60), (45_000, 60));
        assert_eq!(ctrl.max_kbps(), 45_000);
        assert_eq!(ctrl.gcc().max_kbps(), 45_000);

        // Clearing floor lets a 12 Mbps cap clamp both Stream and GCC simultaneously.
        assert_eq!(ctrl.set_ultra_low_rtt_floor_kbps(0), (45_000, 60));
        assert_eq!(ctrl.set_caps(12_000, 60), (12_000, 60));
        assert_eq!(
            ctrl.current_action(VideoTransportMode::StreamPerFrame)
                .target_bitrate_kbps,
            12_000
        );
        assert_eq!(
            ctrl.current_action(VideoTransportMode::VelaRtc)
                .target_bitrate_kbps,
            12_000
        );
    }

    #[test]
    fn unified_controller_ignores_stream_samples_in_rtc_and_preserves_handoff_rate() {
        let mut ctrl = UnifiedRateController::new(20_000, 50_000, 120);
        let t0 = Instant::now();

        // Converge in StreamPerFrame down to ~3 Mbps on constrained 5G.
        let mut t = t0;
        for _ in 0..8 {
            t += Duration::from_millis(800);
            let _ = ctrl.on_stream_sample(
                VideoTransportMode::StreamPerFrame,
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(45),
                    sent_packets_delta: 200,
                    lost_packets_delta: 20,
                    congestion_events_delta: 5,
                    cwnd_bytes: 24 * 1024,
                    actual_send_kbps: Some(3_400),
                },
                false,
            );
        }
        let pre_rtc = ctrl.current_action(VideoTransportMode::StreamPerFrame);
        assert!(pre_rtc.target_bitrate_kbps <= 4_000);

        // Transition StreamPerFrame -> VelaRtc: inherits exact converged rate without 20 Mbps spike.
        ctrl.on_mode_transition(
            VideoTransportMode::StreamPerFrame,
            VideoTransportMode::VelaRtc,
            t,
            None,
        );
        let on_rtc = ctrl.current_action(VideoTransportMode::VelaRtc);
        assert_eq!(on_rtc, pre_rtc);

        // Feed healthy GCC feedback to grow to ~12 Mbps in VelaRtc.
        let mut send_us = 10_000u32;
        for step in 1..=25u32 {
            t += Duration::from_millis(250);
            let mut samples = Vec::new();
            for j in 0..4u32 {
                samples.push(TwccArrivalSample {
                    transport_seq: step * 4 + j,
                    send_ts_us: send_us,
                    recv_ts_us: send_us.wrapping_add(30_000),
                });
                send_us = send_us.wrapping_add(5_000);
            }
            let fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: step,
                echo_send_ts_us: send_us,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: step,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: samples,
                nack_entries: Vec::new(),
            };
            let _ = ctrl.on_rtc_feedback(
                &fb,
                t,
                Duration::from_millis(40),
                12_000,
                Some(12_000),
                0.0,
                0.0,
            );
        }
        let converged_rtc = ctrl.current_action(VideoTransportMode::VelaRtc);
        assert!(converged_rtc.target_bitrate_kbps >= 8_000);

        // Poisonous StreamPerFrame samples while in VelaRtc MUST be 100% ignored.
        for _ in 0..10 {
            t += Duration::from_millis(250);
            let act = ctrl.on_stream_sample(
                VideoTransportMode::VelaRtc,
                t,
                TransportStatsSample {
                    rtt: Duration::from_millis(250),
                    sent_packets_delta: 100,
                    lost_packets_delta: 50,
                    congestion_events_delta: 10,
                    cwnd_bytes: 4 * 1024,
                    actual_send_kbps: Some(500),
                },
                true,
            );
            assert_eq!(act, converged_rtc);
        }

        // Transition VelaRtc -> StreamPerFrame propagates proven acked bottleneck cleanly.
        ctrl.on_mode_transition(
            VideoTransportMode::VelaRtc,
            VideoTransportMode::StreamPerFrame,
            t,
            Some(4_200),
        );
        assert_eq!(
            ctrl.current_action(VideoTransportMode::StreamPerFrame),
            converged_rtc
        );
    }
}
