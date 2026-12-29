//! Clock-injectable client reconnect backoff, stream health watchdog, and still-overlay
//! stability gate shared across Vela viewers.

use serde::{Deserialize, Serialize};

/// Returns `true` when a previously connected session terminated with a clean host session
/// handoff (`server shutdown (code 0)`, e.g. Windows WTS lock-screen <-> desktop handoff or
/// in-place restart), qualifying for silent automatic reconnection.
pub fn should_auto_reconnect_on_disconnect(reason: &str, was_connected: bool) -> bool {
    if !was_connected {
        return false;
    }
    reason
        .trim()
        .to_ascii_lowercase()
        .contains("server shutdown (code 0)")
}

/// Deterministic exponential backoff schedule with optional reproducible jitter (no OS RNG).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectBackoff {
    initial_ms: u64,
    max_ms: u64,
    max_attempts: Option<u32>,
    jitter_pct: u8,
    attempt: u32,
    prng_state: u64,
}

impl ReconnectBackoff {
    pub fn new(initial_ms: u64, max_ms: u64, max_attempts: Option<u32>) -> Self {
        let safe_initial = initial_ms.max(1);
        let safe_max = max_ms.max(safe_initial);
        Self {
            initial_ms: safe_initial,
            max_ms: safe_max,
            max_attempts,
            jitter_pct: 0,
            attempt: 0,
            prng_state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Configures bounded deterministic jitter in `0..=50` percent (`±jitter_pct%` around base delay).
    pub fn with_jitter(mut self, jitter_pct: u8, seed: u64) -> Self {
        self.jitter_pct = jitter_pct.min(50);
        self.prng_state = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        self
    }

    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    pub fn is_exhausted(&self) -> bool {
        self.max_attempts.is_some_and(|limit| self.attempt >= limit)
    }

    /// Resets attempt counter after a confirmed end-state reconnect succeeds.
    pub fn record_success(&mut self) {
        self.attempt = 0;
    }

    /// Computes the next backoff delay in milliseconds, or `None` once `max_attempts` is exhausted.
    pub fn next_delay_ms(&mut self) -> Option<u64> {
        if self.is_exhausted() {
            return None;
        }
        let shift = self.attempt.min(30);
        let base = self
            .initial_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_ms);
        self.attempt = self.attempt.saturating_add(1);

        if self.jitter_pct == 0 {
            return Some(base);
        }

        let span = base.saturating_mul(u64::from(self.jitter_pct)) / 100;
        if span == 0 {
            return Some(base);
        }
        let r = self.next_u64();
        let range = span.saturating_mul(2).saturating_add(1);
        let offset = r % range;
        let adjusted = base
            .saturating_sub(span)
            .saturating_add(offset)
            .clamp(1, self.max_ms);
        Some(adjusted)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.prng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.prng_state = x;
        x
    }
}

/// Action returned by [`StreamHealthWatchdog::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamHealthAction {
    Healthy,
    /// Video paused beyond the keyframe-probe window while control channel is still alive.
    RequestKeyframe,
    /// Neither video nor control heartbeats arrived within the hard stall threshold.
    StalledReconnect,
}

/// Clock-injectable stream liveness watchdog distinguishing quiet idle desktops from wedged
/// decoders or dead transport paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamHealthWatchdog {
    keyframe_request_after_ms: u64,
    keyframe_cooldown_ms: u64,
    hard_stall_after_ms: u64,
    started_at_ms: Option<u64>,
    last_video_ms: Option<u64>,
    last_control_ms: Option<u64>,
    last_keyframe_req_ms: Option<u64>,
    awaiting_video_recovery: bool,
}

impl StreamHealthWatchdog {
    pub fn new(
        keyframe_request_after_ms: u64,
        keyframe_cooldown_ms: u64,
        hard_stall_after_ms: u64,
    ) -> Self {
        Self {
            keyframe_request_after_ms: keyframe_request_after_ms.max(1),
            keyframe_cooldown_ms: keyframe_cooldown_ms.max(1),
            hard_stall_after_ms: hard_stall_after_ms.max(1),
            started_at_ms: None,
            last_video_ms: None,
            last_control_ms: None,
            last_keyframe_req_ms: None,
            awaiting_video_recovery: false,
        }
    }

    pub fn reset(&mut self, now_ms: u64) {
        self.started_at_ms = Some(now_ms);
        self.last_video_ms = None;
        self.last_control_ms = Some(now_ms);
        self.last_keyframe_req_ms = None;
        self.awaiting_video_recovery = false;
    }

    /// Marks that the viewer expects fresh video frames (e.g. after surface attach, GOP gap, or
    /// input burst) so silence past `keyframe_request_after_ms` triggers a bounded IDR probe.
    pub fn mark_expecting_video(&mut self, now_ms: u64) {
        self.started_at_ms.get_or_insert(now_ms);
        self.awaiting_video_recovery = true;
    }

    pub fn on_video_frame(&mut self, now_ms: u64) {
        self.started_at_ms.get_or_insert(now_ms);
        self.last_video_ms = Some(now_ms);
        self.last_control_ms = Some(self.last_control_ms.map_or(now_ms, |prev| prev.max(now_ms)));
        self.awaiting_video_recovery = false;
    }

    pub fn on_control_activity(&mut self, now_ms: u64) {
        self.started_at_ms.get_or_insert(now_ms);
        self.last_control_ms = Some(now_ms);
    }

    pub fn poll(&mut self, now_ms: u64) -> StreamHealthAction {
        let started = *self.started_at_ms.get_or_insert(now_ms);
        let latest_any = match (self.last_video_ms, self.last_control_ms) {
            (Some(v), Some(c)) => v.max(c),
            (Some(v), None) => v,
            (None, Some(c)) => c,
            (None, None) => started,
        };

        if now_ms.saturating_sub(latest_any) >= self.hard_stall_after_ms {
            return StreamHealthAction::StalledReconnect;
        }

        let need_video = self.awaiting_video_recovery || self.last_video_ms.is_none();
        if need_video {
            let video_ref = self.last_video_ms.unwrap_or(started);
            let video_silent_ms = now_ms.saturating_sub(video_ref);
            let cooldown_ok = self
                .last_keyframe_req_ms
                .is_none_or(|prev| now_ms.saturating_sub(prev) >= self.keyframe_cooldown_ms);
            if video_silent_ms >= self.keyframe_request_after_ms && cooldown_ok {
                self.last_keyframe_req_ms = Some(now_ms);
                return StreamHealthAction::RequestKeyframe;
            }
        }

        StreamHealthAction::Healthy
    }
}

/// Decision returned by [`StillOverlayStabilityGate::should_accept_still`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StillAcceptDecision {
    Accept,
    RejectStaleGeneration,
    RejectDimensionMismatch,
    RejectOlderFrame,
    RejectMotionActive,
}

/// Guards crisp 4:4:4 idle `StillFrame` overlays against stale decodes, dimension mismatches,
/// out-of-order GOP/frame IDs, and flickering during active video motion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StillOverlayStabilityGate {
    min_idle_ms: u64,
    has_video_frame: bool,
    latest_video_gop_id: u32,
    latest_video_frame_id: u32,
    active_width: u16,
    active_height: u16,
    last_video_ms: u64,
    video_generation: u64,
}

impl StillOverlayStabilityGate {
    pub fn new(min_idle_ms: u64) -> Self {
        Self {
            min_idle_ms,
            has_video_frame: false,
            latest_video_gop_id: 0,
            latest_video_frame_id: 0,
            active_width: 0,
            active_height: 0,
            last_video_ms: 0,
            video_generation: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.video_generation
    }

    pub fn on_video_frame(
        &mut self,
        gop_id: u32,
        frame_id: u32,
        width: u16,
        height: u16,
        now_ms: u64,
    ) -> u64 {
        if !self.has_video_frame
            || gop_id > self.latest_video_gop_id
            || (gop_id == self.latest_video_gop_id && frame_id >= self.latest_video_frame_id)
        {
            self.latest_video_gop_id = gop_id;
            self.latest_video_frame_id = frame_id;
            self.has_video_frame = true;
        }
        if width > 0 && height > 0 {
            self.active_width = width;
            self.active_height = height;
        }
        self.last_video_ms = now_ms;
        self.video_generation = self.video_generation.wrapping_add(1);
        self.video_generation
    }

    pub fn on_codec_released(&mut self) -> u64 {
        self.has_video_frame = false;
        self.active_width = 0;
        self.active_height = 0;
        self.video_generation = self.video_generation.wrapping_add(1);
        self.video_generation
    }

    pub fn on_still_cleared(&mut self) -> u64 {
        self.video_generation = self.video_generation.wrapping_add(1);
        self.video_generation
    }

    pub fn should_accept_still(
        &self,
        gop_id: u32,
        frame_id: u32,
        width: u16,
        height: u16,
        expected_generation: u64,
        now_ms: u64,
    ) -> StillAcceptDecision {
        if expected_generation != self.video_generation {
            return StillAcceptDecision::RejectStaleGeneration;
        }
        if width == 0 || height == 0 {
            return StillAcceptDecision::RejectDimensionMismatch;
        }
        if self.has_video_frame {
            if self.active_width > 0
                && self.active_height > 0
                && (width != self.active_width || height != self.active_height)
            {
                return StillAcceptDecision::RejectDimensionMismatch;
            }
            if gop_id < self.latest_video_gop_id
                || (gop_id == self.latest_video_gop_id && frame_id < self.latest_video_frame_id)
            {
                return StillAcceptDecision::RejectOlderFrame;
            }
            if self.min_idle_ms > 0 && now_ms.saturating_sub(self.last_video_ms) < self.min_idle_ms
            {
                return StillAcceptDecision::RejectMotionActive;
            }
        }
        StillAcceptDecision::Accept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_grows_caps_jitters_and_resets() {
        let mut bo = ReconnectBackoff::new(500, 4_000, Some(5));
        assert_eq!(bo.next_delay_ms(), Some(500));
        assert_eq!(bo.next_delay_ms(), Some(1_000));
        assert_eq!(bo.next_delay_ms(), Some(2_000));
        assert_eq!(bo.next_delay_ms(), Some(4_000));
        assert_eq!(bo.next_delay_ms(), Some(4_000));
        assert!(bo.is_exhausted());
        assert_eq!(bo.next_delay_ms(), None);

        bo.record_success();
        assert!(!bo.is_exhausted());
        assert_eq!(bo.next_delay_ms(), Some(500));

        // Deterministic jitter stays within ±20% and respects max_ms
        let mut j1 = ReconnectBackoff::new(1_000, 5_000, None).with_jitter(20, 42);
        let mut j2 = ReconnectBackoff::new(1_000, 5_000, None).with_jitter(20, 42);
        for _ in 0..6 {
            let d1 = j1.next_delay_ms().unwrap();
            let d2 = j2.next_delay_ms().unwrap();
            assert_eq!(d1, d2);
            assert!((1..=5_000).contains(&d1));
        }

        assert!(should_auto_reconnect_on_disconnect(
            "peer closed: Server Shutdown (code 0)",
            true
        ));
        assert!(!should_auto_reconnect_on_disconnect(
            "server shutdown (code 0)",
            false
        ));
        assert!(!should_auto_reconnect_on_disconnect("auth rejected", true));
    }

    #[test]
    fn stream_health_watchdog_separates_idle_from_keyframe_and_hard_stall() {
        let mut wd = StreamHealthWatchdog::new(1_500, 2_000, 8_000);
        wd.reset(1_000);

        // No first video frame yet: after 1.5s requests keyframe, then honors 2s cooldown
        assert_eq!(wd.poll(2_000), StreamHealthAction::Healthy);
        assert_eq!(wd.poll(2_600), StreamHealthAction::RequestKeyframe);
        assert_eq!(wd.poll(3_500), StreamHealthAction::Healthy);
        assert_eq!(wd.poll(4_700), StreamHealthAction::RequestKeyframe);

        // Video arrives -> healthy; idle desktop with control heartbeats stays healthy
        wd.on_video_frame(5_000);
        wd.on_control_activity(10_000);
        assert_eq!(wd.poll(12_000), StreamHealthAction::Healthy);

        // Explicitly awaiting recovery after GOP gap -> requests keyframe
        wd.mark_expecting_video(12_500);
        assert_eq!(wd.poll(12_600), StreamHealthAction::RequestKeyframe);

        // Complete silence beyond hard stall threshold -> reconnect
        assert_eq!(wd.poll(18_100), StreamHealthAction::StalledReconnect);
    }

    #[test]
    fn still_overlay_stability_gate_blocks_stale_mismatched_and_mid_motion_frames() {
        let mut gate = StillOverlayStabilityGate::new(250);
        // Lock-screen preview before any video frame is accepted
        let g0 = gate.generation();
        assert_eq!(
            gate.should_accept_still(0, 0, 1920, 1080, g0, 100),
            StillAcceptDecision::Accept
        );

        let g1 = gate.on_video_frame(5, 10, 2560, 1440, 1_000);
        // Stale generation from before latest video frame
        assert_eq!(
            gate.should_accept_still(5, 10, 2560, 1440, g0, 1_500),
            StillAcceptDecision::RejectStaleGeneration
        );
        // Dimension mismatch
        assert_eq!(
            gate.should_accept_still(5, 10, 1920, 1080, g1, 1_500),
            StillAcceptDecision::RejectDimensionMismatch
        );
        // Older GOP or older frame in same GOP
        assert_eq!(
            gate.should_accept_still(4, 99, 2560, 1440, g1, 1_500),
            StillAcceptDecision::RejectOlderFrame
        );
        assert_eq!(
            gate.should_accept_still(5, 9, 2560, 1440, g1, 1_500),
            StillAcceptDecision::RejectOlderFrame
        );
        // Active motion within 250ms idle stability window
        assert_eq!(
            gate.should_accept_still(5, 10, 2560, 1440, g1, 1_100),
            StillAcceptDecision::RejectMotionActive
        );
        // Settled idle desktop >= 250ms after matching frame -> accepted
        assert_eq!(
            gate.should_accept_still(5, 10, 2560, 1440, g1, 1_260),
            StillAcceptDecision::Accept
        );

        let g2 = gate.on_still_cleared();
        assert_ne!(g2, g1);
        assert_eq!(
            gate.should_accept_still(5, 10, 2560, 1440, g1, 1_400),
            StillAcceptDecision::RejectStaleGeneration
        );
    }
}
