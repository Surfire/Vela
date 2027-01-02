//! Path-adaptive video transport router (`StreamPerFrame` <-> `VelaRtc`).
//!
//! Governed by clean physical principles under [`RtcRoutingPolicy::Auto`] (while preserving
//! explicit [`RtcRoutingPolicy::ForceStream`] and [`RtcRoutingPolicy::ForceRtcIfNegotiated`]):
//!
//! 1. **Rule 1 (Zero-tax `StreamPerFrame` on clean/LAN links; steady `VelaRtc` on WAN/lossy links)**:
//!    Zero-loss LAN, USB-C, Wi-Fi, and clean 5G stay 100% on QUIC cwnd-paced `StreamPerFrame`
//!    with zero FEC/datagram tax. `Auto` enters `VelaRtc` (when peer capabilities + QUIC datagram
//!    MTU are met) when EITHER:
//!    - **1A (High-RTT WAN)**: `rtt >= 80ms` is sustained for `>= 2s`, OR
//!    - **1B (Non-LAN HOL-Stall Cost)**: `rtt >= 20ms && loss >= 1.0%` is sustained for `>= 0.5s`,
//!      where QUIC stream retransmission head-of-line stall cost (`RTT * loss`) hurts interactive
//!      smoothness and paced `VelaRtc` + 0-RTT FEC eliminates retransmission stalls.
//! 2. **No Loss-Driven Fallback Lockout**:
//!    Once in `VelaRtc`, non-LAN/5G/WAN paths remain stably in `VelaRtc` (handling policer or
//!    wireless drops via true token-bucket pacing and GCC rate convergence instead of kicking the
//!    session back into HOL-blocking `StreamPerFrame`). `Auto` returns to `StreamPerFrame` ONLY
//!    after roaming onto a genuinely clean LAN/USB path (`rtt < 15ms && loss <= 0.05%` for `>= 5s`).

use std::time::{Duration, Instant};

use vela_protocol::{
    RTC_CAPS_FLAG_PROBE_PAD, RTC_CAPS_FLAG_RX_COUNTERS, RTC_FEC_CAP_PROBE_PAD,
    RTC_FEC_CAP_RX_COUNTERS, RTC_FEC_RS_GF256, RTC_MAX_DATAGRAM_BYTES, RTC_PROTOCOL_VERSION_V1,
    RTC_PROTOCOL_VERSION_V2, RtcCapabilitiesHeader,
};

/// Rule 1A: High-RTT WAN threshold (`>= 80ms`) triggering entry into `VelaRtc`.
pub const ROUTER_WAN_RTT_TRIGGER: Duration = Duration::from_millis(80);
/// Rule 1A: Sustained duration (`>= 2s`) at `rtt >= 80ms` before entering `VelaRtc`.
pub const ROUTER_WAN_RTT_HOLD: Duration = Duration::from_secs(2);

/// Rule 1B: Non-LAN RTT floor (`>= 20ms`) for sustained real-loss HOL-stall entry into `VelaRtc`.
/// LAN/USB (`< 20ms`) stays 100% on zero-tax `StreamPerFrame`.
pub const ROUTER_HOL_LOSS_MIN_RTT: Duration = Duration::from_millis(20);
/// Rule 1B: Sustained real packet loss floor (`>= 1.0%`) on non-LAN (`>= 20ms`) paths where
/// QUIC stream retransmission HOL stall cost (`RTT * loss`) hurts interactive smoothness.
pub const ROUTER_HOL_LOSS_TRIGGER: f64 = 0.01;
/// Rule 1B: Sustained duration (`>= 0.5s`) at `rtt >= 20ms && loss >= 1.0%` before entering `VelaRtc`.
pub const ROUTER_HOL_LOSS_HOLD: Duration = Duration::from_millis(500);

/// RTT ceiling (`< 15ms`) required for clean LAN return from `VelaRtc` to `StreamPerFrame`.
/// Strictly disjoint from `ROUTER_HOL_LOSS_MIN_RTT` (`20ms`) and aligned with
/// `ABR_APP_LIMITED_MIN_RTT_MS` (`15ms`) so `25–38ms` domestic 5G paths never falsely exit
/// `VelaRtc` during static-screen silence and flap back on the next scroll burst.
pub const ROUTER_LAN_CLEAN_RTT_MAX: Duration = Duration::from_millis(15);
/// Loss rate ceiling (`<= 0.05%`) required for clean LAN return to `StreamPerFrame`.
pub const ROUTER_LAN_CLEAN_LOSS_MAX: f64 = 0.0005;
/// Sustained clean hold duration (`>= 5s`) required before returning `VelaRtc -> StreamPerFrame`.
pub const ROUTER_LAN_RETURN_HOLD: Duration = Duration::from_secs(5);
/// RTT ceiling (`< 12ms`) with `0%` loss required to latch `lan_proven = true` on `StreamPerFrame`.
pub const ROUTER_LAN_PROVEN_RTT_MAX: Duration = Duration::from_millis(12);
/// Sustained clean LAN duration (`>= 1.0s`) required to latch `lan_proven = true`.
pub const ROUTER_LAN_PROVEN_HOLD: Duration = Duration::from_secs(1);
/// RTT threshold (`>= 40ms`) required to leave a proven LAN into `VelaRtc` under
/// `AutoPreferRtcOnWan`, absorbing 15–35ms home Wi-Fi interference spikes without flapping.
pub const ROUTER_PROVEN_LAN_WAN_RTT_TRIGGER: Duration = Duration::from_millis(40);
/// Sustained duration (`>= 2.0s`) at `rtt >= 40ms` required to leave a proven LAN into `VelaRtc`.
pub const ROUTER_PROVEN_LAN_WAN_HOLD: Duration = Duration::from_secs(2);
/// Rule 1B elevated RTT floor (`>= 30ms`) for leaving a proven LAN on packet loss.
pub const ROUTER_PROVEN_LAN_HOL_LOSS_MIN_RTT: Duration = Duration::from_millis(30);
/// Rule 1B elevated sustained loss floor (`>= 2.5%`) for leaving a proven LAN on packet loss.
pub const ROUTER_PROVEN_LAN_HOL_LOSS_TRIGGER: f64 = 0.025;
/// Rule 1B elevated sustained duration (`>= 1.0s`) before leaving a proven LAN on packet loss.
pub const ROUTER_PROVEN_LAN_HOL_LOSS_HOLD: Duration = Duration::from_secs(1);
/// Rule 1C (Chronic Lossy Wi-Fi / Low-RTT Escalation): minimum RTT (`>= 2ms`, excluding 0–1ms
/// USB-C/wired loopback) above which chronic sustained packet loss escalates to `VelaRtc` so
/// 0-RTT RS FEC + 2ms token-bucket pacing heals persistent wireless drops.
pub const ROUTER_CHRONIC_LAN_LOSS_MIN_RTT: Duration = Duration::from_millis(2);
/// Rule 1C sustained packet loss threshold (`>= 2.0%`) on low-RTT wireless links.
pub const ROUTER_CHRONIC_LAN_LOSS_TRIGGER: f64 = 0.02;
/// Rule 1C sustained hold duration (`>= 5.0s`) so transient 1–3s Wi-Fi glitches remain 100% on
/// zero-tax `StreamPerFrame` while chronic multi-second loss escalates cleanly to `VelaRtc`.
pub const ROUTER_CHRONIC_LAN_LOSS_HOLD: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTransportMode {
    StreamPerFrame,
    VelaRtc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcRoutingPolicy {
    Auto,
    /// Like [`Self::Auto`], keeps clean LAN/USB (`rtt < 15ms`) 100% on zero-tax `StreamPerFrame`,
    /// but enters paced `VelaRtc` immediately on frame #1 whenever the path is non-LAN
    /// (`rtt >= 15ms`) and `VelaRtc` is negotiated (`max_datagram >= 1080`). Prevents unpaced
    /// 4K cold-start bursts over 20–60ms WAN paths while still returning cleanly to
    /// `StreamPerFrame` after roaming onto clean LAN (`rtt < 15ms && loss <= 0.05%` for `>= 5s`).
    AutoPreferRtcOnWan,
    ForceStream,
    ForceRtcIfNegotiated,
}

pub struct AdaptiveVideoRouter {
    policy: RtcRoutingPolicy,
    peer_rtc_capable: bool,
    negotiated_protocol_version: u16,
    peer_rx_counters_v2: bool,
    peer_probe_pad: bool,
    negotiated_max_datagram_bytes: usize,
    mode: VideoTransportMode,
    wan_rtt_since: Option<Instant>,
    loss_hol_since: Option<Instant>,
    chronic_lan_loss_since: Option<Instant>,
    clean_since: Option<Instant>,
    lan_proven: bool,
    lan_prove_since: Option<Instant>,
    proven_lan_wan_since: Option<Instant>,
    mode_switches: u64,
}

impl AdaptiveVideoRouter {
    pub fn new(policy: RtcRoutingPolicy) -> Self {
        Self {
            policy,
            peer_rtc_capable: false,
            negotiated_protocol_version: RTC_PROTOCOL_VERSION_V1,
            peer_rx_counters_v2: false,
            peer_probe_pad: false,
            negotiated_max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES,
            mode: VideoTransportMode::StreamPerFrame,
            wan_rtt_since: None,
            loss_hol_since: None,
            chronic_lan_loss_since: None,
            clean_since: None,
            lan_proven: false,
            lan_prove_since: None,
            proven_lan_wan_since: None,
            mode_switches: 0,
        }
    }

    pub fn is_lan_proven(&self) -> bool {
        self.lan_proven
    }

    pub fn set_policy(&mut self, policy: RtcRoutingPolicy) {
        self.policy = policy;
        if policy == RtcRoutingPolicy::ForceStream {
            self.transition_to(VideoTransportMode::StreamPerFrame);
            self.wan_rtt_since = None;
            self.loss_hol_since = None;
            self.chronic_lan_loss_since = None;
            self.clean_since = None;
            self.proven_lan_wan_since = None;
        }
    }

    pub fn policy(&self) -> RtcRoutingPolicy {
        self.policy
    }

    pub fn on_peer_capabilities(
        &mut self,
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        adaptive_enabled: bool,
    ) {
        self.on_peer_capabilities_with_features(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
            0,
        );
    }

    pub fn on_peer_capabilities_header(&mut self, caps: RtcCapabilitiesHeader) {
        self.on_peer_capabilities_with_features(
            caps.version,
            caps.max_datagram_bytes,
            caps.fec_schemes,
            caps.adaptive_enabled,
            caps.feature_flags,
        );
    }

    pub fn on_peer_capabilities_with_features(
        &mut self,
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        adaptive_enabled: bool,
        feature_flags: u8,
    ) {
        let supported = version >= RTC_PROTOCOL_VERSION_V1
            && usize::from(max_datagram_bytes) >= 512
            && (fec_schemes & RTC_FEC_RS_GF256) != 0
            && adaptive_enabled;
        self.peer_rtc_capable = supported;
        let rx_counters_v2 = supported
            && version >= RTC_PROTOCOL_VERSION_V2
            && ((feature_flags & RTC_CAPS_FLAG_RX_COUNTERS) != 0
                || (fec_schemes & RTC_FEC_CAP_RX_COUNTERS) != 0);
        let probe_pad = supported
            && version >= RTC_PROTOCOL_VERSION_V2
            && ((feature_flags & RTC_CAPS_FLAG_PROBE_PAD) != 0
                || (fec_schemes & RTC_FEC_CAP_PROBE_PAD) != 0);
        self.peer_rx_counters_v2 = rx_counters_v2;
        self.peer_probe_pad = probe_pad;
        self.negotiated_protocol_version = if rx_counters_v2 || probe_pad {
            RTC_PROTOCOL_VERSION_V2
        } else {
            RTC_PROTOCOL_VERSION_V1
        };
        self.negotiated_max_datagram_bytes =
            usize::from(max_datagram_bytes).min(RTC_MAX_DATAGRAM_BYTES);
        if !supported {
            self.transition_to(VideoTransportMode::StreamPerFrame);
            self.wan_rtt_since = None;
            self.loss_hol_since = None;
            self.chronic_lan_loss_since = None;
            self.clean_since = None;
        }
    }

    pub fn is_peer_rtc_capable(&self) -> bool {
        self.peer_rtc_capable
    }

    pub fn negotiated_protocol_version(&self) -> u16 {
        self.negotiated_protocol_version
    }

    pub fn peer_supports_rx_counters_v2(&self) -> bool {
        self.peer_rx_counters_v2
    }

    pub fn peer_supports_probe_pad(&self) -> bool {
        self.peer_probe_pad
    }

    pub fn negotiated_max_datagram_bytes(&self) -> usize {
        self.negotiated_max_datagram_bytes
    }

    /// Always `false`: legacy loss-driven `StreamPerFrame` lockouts have been removed so non-LAN
    /// lossy links never bounce back into HOL-blocking streams. Kept for telemetry schema parity.
    pub fn is_stream_locked(&self) -> bool {
        false
    }

    /// Always `false`: see [`Self::is_stream_locked`].
    pub fn is_stream_locked_at(&self, _now: Instant) -> bool {
        false
    }

    pub fn evaluate(
        &mut self,
        now: Instant,
        rtt: Duration,
        loss_rate: f64,
        conn_max_datagram: Option<usize>,
    ) -> VideoTransportMode {
        self.evaluate_with_quic_loss(now, rtt, loss_rate, loss_rate, conn_max_datagram)
    }

    pub fn evaluate_with_quic_loss(
        &mut self,
        now: Instant,
        rtt: Duration,
        effective_loss_rate: f64,
        quic_loss_rate: f64,
        conn_max_datagram: Option<usize>,
    ) -> VideoTransportMode {
        self.evaluate_with_diagnostics(
            now,
            rtt,
            effective_loss_rate,
            quic_loss_rate,
            None,
            conn_max_datagram,
        )
    }

    pub fn evaluate_with_diagnostics(
        &mut self,
        now: Instant,
        rtt: Duration,
        effective_loss_rate: f64,
        _quic_loss_rate: f64,
        gcc_bitrate_kbps: Option<u32>,
        conn_max_datagram: Option<usize>,
    ) -> VideoTransportMode {
        let loss = if effective_loss_rate.is_finite() {
            effective_loss_rate.max(0.0)
        } else {
            0.0
        };
        let can_use_rtc = self.peer_rtc_capable
            && conn_max_datagram.is_some_and(|m| m >= self.negotiated_max_datagram_bytes);
        if !can_use_rtc || self.policy == RtcRoutingPolicy::ForceStream {
            self.transition_to(VideoTransportMode::StreamPerFrame);
            self.wan_rtt_since = None;
            self.loss_hol_since = None;
            self.chronic_lan_loss_since = None;
            self.clean_since = None;
            self.lan_prove_since = None;
            self.proven_lan_wan_since = None;
            return self.mode;
        }
        if self.policy == RtcRoutingPolicy::ForceRtcIfNegotiated {
            self.transition_to(VideoTransportMode::VelaRtc);
            self.wan_rtt_since = None;
            self.loss_hol_since = None;
            self.chronic_lan_loss_since = None;
            self.clean_since = None;
            self.lan_prove_since = None;
            self.proven_lan_wan_since = None;
            return self.mode;
        }

        let _ = gcc_bitrate_kbps;
        match self.mode {
            VideoTransportMode::StreamPerFrame => {
                self.clean_since = None;

                // Latch `lan_proven` once clean LAN/USB (`rtt < 12ms && loss == 0.0`) holds for
                // `>= 1.0s`. While `!lan_proven`, preserve immediate `AutoPreferRtcOnWan` WAN
                // cold-start (`rtt >= 15ms`) so initial 4K IDRs never blast unpaced into finite
                // WAN/5G pipes; once `lan_proven == true`, suppress transient Wi-Fi jitter
                // spikes and require sustained `rtt >= 40ms` for `>= 2.0s` (or Rule 1A/1B).
                if rtt < ROUTER_LAN_PROVEN_RTT_MAX && loss == 0.0 {
                    let start = *self.lan_prove_since.get_or_insert(now);
                    if now.saturating_duration_since(start) >= ROUTER_LAN_PROVEN_HOLD {
                        self.lan_proven = true;
                    }
                } else {
                    self.lan_prove_since = None;
                }

                let enter_for_wan_cold_start =
                    if self.policy == RtcRoutingPolicy::AutoPreferRtcOnWan {
                        if !self.lan_proven {
                            self.proven_lan_wan_since = None;
                            rtt >= ROUTER_LAN_CLEAN_RTT_MAX
                        } else if rtt >= ROUTER_PROVEN_LAN_WAN_RTT_TRIGGER {
                            let start = *self.proven_lan_wan_since.get_or_insert(now);
                            now.saturating_duration_since(start) >= ROUTER_PROVEN_LAN_WAN_HOLD
                        } else {
                            self.proven_lan_wan_since = None;
                            false
                        }
                    } else {
                        self.proven_lan_wan_since = None;
                        false
                    };

                // Rule 1A (High-RTT WAN): enter `VelaRtc` when `rtt >= 80ms` persists for `>= 2s`.
                let enter_for_wan_rtt = if rtt >= ROUTER_WAN_RTT_TRIGGER {
                    let start = *self.wan_rtt_since.get_or_insert(now);
                    now.saturating_duration_since(start) >= ROUTER_WAN_RTT_HOLD
                } else {
                    self.wan_rtt_since = None;
                    false
                };

                // Rule 1B (Non-LAN HOL-Stall Cost): keep zero-loss LAN/USB/5G 100% on zero-tax
                // `StreamPerFrame`, and enter `VelaRtc` when sustained real loss (`>= 1.0%`) on a
                // non-LAN path (`rtt >= 20ms`) persists for `>= 0.5s`. Once `lan_proven == true`,
                // require stronger sustained loss/RTT (`>= 30ms && >= 2.5%` for `>= 1.0s`) so
                // brief Wi-Fi interference bursts never flap a local LAN into `VelaRtc`.
                let (hol_min_rtt, hol_loss_trigger, hol_hold) = if self.lan_proven {
                    (
                        ROUTER_PROVEN_LAN_HOL_LOSS_MIN_RTT,
                        ROUTER_PROVEN_LAN_HOL_LOSS_TRIGGER,
                        ROUTER_PROVEN_LAN_HOL_LOSS_HOLD,
                    )
                } else {
                    (
                        ROUTER_HOL_LOSS_MIN_RTT,
                        ROUTER_HOL_LOSS_TRIGGER,
                        ROUTER_HOL_LOSS_HOLD,
                    )
                };
                let enter_for_hol_loss = if rtt >= hol_min_rtt && loss >= hol_loss_trigger {
                    let start = *self.loss_hol_since.get_or_insert(now);
                    now.saturating_duration_since(start) >= hol_hold
                } else {
                    self.loss_hol_since = None;
                    false
                };

                // Rule 1C (Chronic Lossy Wi-Fi / Low-RTT Escalation): clean LAN/USB and brief
                // 1-3s wireless interference stay 100% on zero-tax `StreamPerFrame`, while
                // chronic sustained >= 2.0% loss for >= 5.0s on >= 2ms paths escalates to
                // `VelaRtc` so 0-RTT RS FEC + 2ms token-bucket pacing protects video and audio.
                let enter_for_chronic_lan_loss = if rtt >= ROUTER_CHRONIC_LAN_LOSS_MIN_RTT
                    && loss >= ROUTER_CHRONIC_LAN_LOSS_TRIGGER
                {
                    let start = *self.chronic_lan_loss_since.get_or_insert(now);
                    now.saturating_duration_since(start) >= ROUTER_CHRONIC_LAN_LOSS_HOLD
                } else {
                    self.chronic_lan_loss_since = None;
                    false
                };

                if enter_for_wan_cold_start
                    || enter_for_wan_rtt
                    || enter_for_hol_loss
                    || enter_for_chronic_lan_loss
                {
                    self.wan_rtt_since = None;
                    self.loss_hol_since = None;
                    self.chronic_lan_loss_since = None;
                    self.lan_prove_since = None;
                    self.proven_lan_wan_since = None;
                    self.lan_proven = false;
                    self.transition_to(VideoTransportMode::VelaRtc);
                }
            }
            VideoTransportMode::VelaRtc => {
                self.wan_rtt_since = None;
                self.loss_hol_since = None;
                self.chronic_lan_loss_since = None;
                self.lan_prove_since = None;
                self.proven_lan_wan_since = None;

                let lan_clean = rtt < ROUTER_LAN_CLEAN_RTT_MAX && loss <= ROUTER_LAN_CLEAN_LOSS_MAX;
                if lan_clean {
                    let start = *self.clean_since.get_or_insert(now);
                    if now.saturating_duration_since(start) >= ROUTER_LAN_RETURN_HOLD {
                        self.transition_to(VideoTransportMode::StreamPerFrame);
                        self.clean_since = None;
                        self.lan_proven = true;
                    }
                } else {
                    self.clean_since = None;
                }
            }
        }
        self.mode
    }

    pub fn reset_on_roam(&mut self, _now: Instant) {
        self.wan_rtt_since = None;
        self.loss_hol_since = None;
        self.chronic_lan_loss_since = None;
        self.clean_since = None;
        self.lan_proven = false;
        self.lan_prove_since = None;
        self.proven_lan_wan_since = None;
    }

    pub fn current_mode(&self) -> VideoTransportMode {
        self.mode
    }

    pub fn mode_switches(&self) -> u64 {
        self.mode_switches
    }

    fn transition_to(&mut self, next: VideoTransportMode) {
        if self.mode != next {
            self.mode = next;
            self.mode_switches = self.mode_switches.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::{RTC_FEC_XOR, RTC_PROTOCOL_VERSION};

    fn negotiate(router: &mut AdaptiveVideoRouter) {
        router.on_peer_capabilities(
            RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            RTC_FEC_XOR | RTC_FEC_RS_GF256,
            true,
        );
    }

    #[test]
    fn legacy_peer_remains_pinned_to_stream_per_frame() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        let t0 = Instant::now();
        assert!(!router.is_peer_rtc_capable());

        // Even under sustained 240ms RTT + 5% loss with large datagram MTU, unnegotiated legacy peer stays on StreamPerFrame.
        let _ = router.evaluate(t0, Duration::from_millis(240), 0.05, Some(1150));
        let mode = router.evaluate(
            t0 + Duration::from_secs(3),
            Duration::from_millis(240),
            0.05,
            Some(1150),
        );
        assert_eq!(mode, VideoTransportMode::StreamPerFrame);
        assert_eq!(router.mode_switches(), 0);

        // Even ForceRtcIfNegotiated must respect missing peer capabilities.
        router.set_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        let mode = router.evaluate(
            t0 + Duration::from_secs(3),
            Duration::from_millis(240),
            0.05,
            Some(1150),
        );
        assert_eq!(mode, VideoTransportMode::StreamPerFrame);
        assert_eq!(router.mode_switches(), 0);

        // Peer advertising adaptive_enabled=false or missing RS GF(2^8) also stays on StreamPerFrame.
        router.on_peer_capabilities(RTC_PROTOCOL_VERSION, 1080, RTC_FEC_XOR, true);
        assert!(!router.is_peer_rtc_capable());
        router.on_peer_capabilities(RTC_PROTOCOL_VERSION, 1080, RTC_FEC_RS_GF256, false);
        assert!(!router.is_peer_rtc_capable());
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(6),
                Duration::from_millis(100),
                0.03,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
    }

    #[test]
    fn insufficient_conn_max_datagram_pins_to_stream_per_frame() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        assert!(router.is_peer_rtc_capable());
        let t0 = Instant::now();

        // Missing or too-small QUIC max_datagram_size (< 1080 B) stays strictly on StreamPerFrame.
        assert_eq!(
            router.evaluate(t0, Duration::from_millis(120), 0.02, None),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(3),
                Duration::from_millis(120),
                0.02,
                Some(1079),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 0);

        // Exactly 1080 B permits VelaRtc after >= 2s sustained >= 80ms WAN RTT.
        let t_ok = t0 + Duration::from_secs(4);
        assert_eq!(
            router.evaluate(t_ok, Duration::from_millis(120), 0.02, Some(1080)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_ok + Duration::from_secs(2),
                Duration::from_millis(120),
                0.02,
                Some(1080),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);

        // If connection datagram budget later shrinks below negotiated cap, fall back cleanly.
        assert_eq!(
            router.evaluate(
                t_ok + Duration::from_millis(2_050),
                Duration::from_millis(120),
                0.02,
                Some(900),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 2);
    }

    #[test]
    fn rule1_auto_stays_stream_below_80ms_and_enters_rtc_after_2s_sustained_wan_rtt() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        let t0 = Instant::now();

        // Clean LAN/USB (2ms RTT, 0% loss) stays 100% on StreamPerFrame (0% FEC tax).
        for step in 0..20u64 {
            assert_eq!(
                router.evaluate(
                    t0 + Duration::from_millis(step * 100),
                    Duration::from_millis(2),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }

        // Clean / zero-loss (and sub-1.5% minor loss) domestic 5G / Tailscale Direct (< 80ms RTT)
        // MUST stay 100% on zero-tax QUIC cwnd-paced StreamPerFrame!
        for step in 0..40u64 {
            let rtt_ms = if step % 2 == 0 { 25 } else { 79 };
            let loss = if step % 4 == 0 { 0.01 } else { 0.0 };
            assert_eq!(
                router.evaluate(
                    t0 + Duration::from_secs(2) + Duration::from_millis(step * 250),
                    Duration::from_millis(rtt_ms),
                    loss,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        // LAN/USB (< 20ms) stays 100% on StreamPerFrame even with transient packet loss.
        for step in 0..16u64 {
            assert_eq!(
                router.evaluate(
                    t0 + Duration::from_secs(12) + Duration::from_millis(step * 200),
                    Duration::from_millis(8),
                    0.04,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(router.mode_switches(), 0);

        // Transient >= 80ms RTT spike (< 2s) resets cleanly when RTT drops back < 80ms.
        let t_spike = t0 + Duration::from_secs(16);
        assert_eq!(
            router.evaluate(t_spike, Duration::from_millis(100), 0.0, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_spike + Duration::from_millis(1_900),
                Duration::from_millis(100),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_spike + Duration::from_millis(1_950),
                Duration::from_millis(55),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 0);

        // Sustained >= 80ms WAN RTT for >= 2s switches cleanly to VelaRtc.
        let t_wan = t_spike + Duration::from_secs(3);
        assert_eq!(
            router.evaluate(t_wan, Duration::from_millis(80), 0.0, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_wan + Duration::from_millis(1_999),
                Duration::from_millis(85),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_wan + Duration::from_secs(2),
                Duration::from_millis(80),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);

        // Deadband (40..79ms RTT) does NOT start clean countdown or flap.
        for step in 1..=20u64 {
            assert_eq!(
                router.evaluate(
                    t_wan + Duration::from_secs(2 + step),
                    Duration::from_millis(55),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::VelaRtc
            );
        }
        assert_eq!(router.mode_switches(), 1);

        // Returning to clean LAN (< 40ms && <= 0.05% loss) holds for >= 5s before switching back.
        let t_clean = t_wan + Duration::from_secs(25);
        assert_eq!(
            router.evaluate(t_clean, Duration::from_millis(5), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            router.evaluate(
                t_clean + Duration::from_millis(4_900),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        // Brief blip at 4.95s resets the 5s clean countdown.
        assert_eq!(
            router.evaluate(
                t_clean + Duration::from_millis(4_950),
                Duration::from_millis(45),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        let t_clean2 = t_clean + Duration::from_secs(5);
        assert_eq!(
            router.evaluate(t_clean2, Duration::from_millis(4), 0.0005, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            router.evaluate(
                t_clean2 + Duration::from_millis(4_999),
                Duration::from_millis(4),
                0.0005,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            router.evaluate(
                t_clean2 + Duration::from_secs(5),
                Duration::from_millis(4),
                0.0005,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 2);
    }

    #[test]
    fn non_lan_loss_never_kicks_vela_rtc_back_into_hol_blocking_stream_mode() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        let t0 = Instant::now();

        // Enter VelaRtc after 2s sustained 90ms WAN RTT.
        assert_eq!(
            router.evaluate_with_diagnostics(
                t0,
                Duration::from_millis(90),
                0.01,
                0.01,
                Some(20_000),
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        let t_rtc = t0 + Duration::from_secs(2);
        assert_eq!(
            router.evaluate_with_diagnostics(
                t_rtc,
                Duration::from_millis(90),
                0.01,
                0.01,
                Some(20_000),
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert!(!router.is_stream_locked());

        // Even under sustained 6..30% loss on 30ms..95ms 5G/TUN policed paths, VelaRtc MUST stay
        // stably engaged (no Rule 2 lockout bouncing back to HOL-blocking StreamPerFrame).
        for step in 1..=12u64 {
            assert_eq!(
                router.evaluate_with_diagnostics(
                    t_rtc + Duration::from_secs(step),
                    Duration::from_millis(30),
                    0.15,
                    0.15,
                    Some(2_400),
                    Some(1150),
                ),
                VideoTransportMode::VelaRtc
            );
            assert!(!router.is_stream_locked());
            assert!(!router.is_stream_locked_at(t_rtc + Duration::from_secs(step)));
        }
        assert_eq!(router.mode_switches(), 1);
    }

    #[test]
    fn reset_on_roam_clears_clean_and_wan_hysteresis_timers() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        let t0 = Instant::now();

        // Enter VelaRtc after 2s sustained 90ms WAN.
        let _ = router.evaluate(t0, Duration::from_millis(90), 0.01, Some(1150));
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(2),
                Duration::from_millis(90),
                0.01,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );

        // 4 seconds of clean LAN
        let _ = router.evaluate(
            t0 + Duration::from_secs(3),
            Duration::from_millis(5),
            0.0,
            Some(1150),
        );
        let _ = router.evaluate(
            t0 + Duration::from_secs(7),
            Duration::from_millis(5),
            0.0,
            Some(1150),
        );
        // Roam clears the in-progress clean countdown
        router.reset_on_roam(t0 + Duration::from_secs(7));
        // 1 second after roam (total 5s since t0+3s) must NOT switch back yet!
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(8),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        // Full 5s AFTER the first post-roam clean sample switches back cleanly.
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(13),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
    }

    #[test]
    fn explicit_force_stream_and_force_rtc_policies_remain_intact() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::ForceRtcIfNegotiated);
        negotiate(&mut router);
        let t0 = Instant::now();

        // ForceRtcIfNegotiated enters VelaRtc immediately even on 2ms LAN.
        assert_eq!(
            router.evaluate(t0, Duration::from_millis(2), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        // ForceStream switches immediately back to StreamPerFrame even on 200ms WAN.
        router.set_policy(RtcRoutingPolicy::ForceStream);
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_secs(10),
                Duration::from_millis(200),
                0.05,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
    }

    #[test]
    fn rule1b_non_lan_sustained_real_loss_enters_rtc_and_respects_roam_and_lock() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        let t0 = Instant::now();

        // Brief 400ms burst of 2.5% loss on 30ms 5G (< 500ms hold) resets cleanly when loss subsides.
        assert_eq!(
            router.evaluate(t0, Duration::from_millis(30), 0.025, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_millis(400),
                Duration::from_millis(30),
                0.025,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t0 + Duration::from_millis(450),
                Duration::from_millis(30),
                0.005,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 0);

        // Sustained >= 1.0% real loss on >= 20ms 5G holds until 500ms, then smoothly enters VelaRtc.
        let t_loss = t0 + Duration::from_secs(2);
        assert_eq!(
            router.evaluate(t_loss, Duration::from_millis(20), 0.01, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_loss + Duration::from_millis(499),
                Duration::from_millis(25),
                0.012,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        // Roam mid-countdown resets the 500ms HOL-loss timer cleanly.
        router.reset_on_roam(t_loss + Duration::from_millis(499));
        assert_eq!(
            router.evaluate(
                t_loss + Duration::from_millis(600),
                Duration::from_millis(25),
                0.012,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t_loss + Duration::from_millis(1_100),
                Duration::from_millis(25),
                0.012,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);

        // Sustained heavy loss on 30ms 5G keeps VelaRtc stably engaged (never falls back to
        // HOL-blocking StreamPerFrame or locks out VelaRtc).
        let t_deg = t_loss + Duration::from_secs(4);
        assert_eq!(
            router.evaluate_with_diagnostics(
                t_deg,
                Duration::from_millis(30),
                0.07,
                0.07,
                Some(10_000),
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            router.evaluate_with_diagnostics(
                t_deg + Duration::from_secs(2),
                Duration::from_millis(30),
                0.07,
                0.07,
                Some(10_000),
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert!(!router.is_stream_locked());
        assert_eq!(router.mode_switches(), 1);
    }

    #[test]
    fn domestic_5g_25_to_38ms_never_flaps_back_to_lan_on_static_screen() {
        // Reproduce live 09:09:47 -> 09:11:17Z regression: on 25–38ms direct 5G, previous
        // ROUTER_LAN_CLEAN_RTT_MAX = 40ms overlapped ROUTER_HOL_LOSS_MIN_RTT = 20ms, causing
        // 8x VelaRtc <-> StreamPerFrame flips every 5s of static screen reading!
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::Auto);
        negotiate(&mut router);
        let t0 = Instant::now();

        // Enter VelaRtc via Rule 1B (34ms 5G with 2.5% sustained loss for 1.5s).
        let _ = router.evaluate(t0, Duration::from_millis(34), 0.025, Some(1150));
        let t_rtc = t0 + Duration::from_millis(1_500);
        assert_eq!(
            router.evaluate(t_rtc, Duration::from_millis(34), 0.025, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);

        // 15 seconds of static screen (0.00% loss) across 25..38ms direct 5G MUST stay in VelaRtc!
        for step in 1..=60u64 {
            let rtt_ms = 25 + (step % 14);
            assert_eq!(
                router.evaluate(
                    t_rtc + Duration::from_millis(step * 250),
                    Duration::from_millis(rtt_ms),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::VelaRtc,
                "clean {rtt_ms}ms 5G must NOT trigger LAN return (step={step})"
            );
        }
        assert_eq!(router.mode_switches(), 1);

        // True LAN roam (< 15ms, 0% loss for 5s) still returns cleanly to zero-tax StreamPerFrame.
        let t_lan = t_rtc + Duration::from_secs(16);
        assert_eq!(
            router.evaluate(t_lan, Duration::from_millis(5), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            router.evaluate(
                t_lan + Duration::from_secs(5),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 2);
    }

    #[test]
    fn wan_cold_start_enters_paced_rtc_immediately_while_lan_stays_zero_tax_stream() {
        let mut wan_router = AdaptiveVideoRouter::new(RtcRoutingPolicy::AutoPreferRtcOnWan);
        negotiate(&mut wan_router);
        let t0 = Instant::now();

        // On 30ms WAN with negotiated VelaRtc and max_datagram >= 1080, enter paced VelaRtc
        // immediately on frame #1 (0ms wait) so 4K MFT IDR never blasts unpaced StreamPerFrame.
        assert_eq!(
            wan_router.evaluate(t0, Duration::from_millis(30), 0.0, Some(1080)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(wan_router.mode_switches(), 1);

        // Insufficient datagram MTU (< 1080) still falls back safely to StreamPerFrame.
        assert_eq!(
            wan_router.evaluate(
                t0 + Duration::from_millis(50),
                Duration::from_millis(30),
                0.0,
                Some(1079),
            ),
            VideoTransportMode::StreamPerFrame
        );

        // Re-acquiring >= 1080 datagram on 30ms WAN immediately re-engages paced VelaRtc.
        assert_eq!(
            wan_router.evaluate(
                t0 + Duration::from_millis(100),
                Duration::from_millis(30),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );

        // Roaming onto clean LAN (< 15ms, 0% loss for >= 5s) returns to zero-tax StreamPerFrame.
        let t_lan = t0 + Duration::from_secs(1);
        assert_eq!(
            wan_router.evaluate(t_lan, Duration::from_millis(3), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(
            wan_router.evaluate(
                t_lan + Duration::from_secs(5),
                Duration::from_millis(3),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );

        // Fresh cold start on clean < 10ms LAN/USB stays 100% on zero-tax StreamPerFrame.
        let mut lan_router = AdaptiveVideoRouter::new(RtcRoutingPolicy::AutoPreferRtcOnWan);
        negotiate(&mut lan_router);
        for step in 0..20u64 {
            assert_eq!(
                lan_router.evaluate(
                    t0 + Duration::from_millis(step * 100),
                    Duration::from_millis(3),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(lan_router.mode_switches(), 0);
    }

    #[test]
    fn lan_proven_suppresses_wifi_jitter_spikes_and_resets_on_roam() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::AutoPreferRtcOnWan);
        negotiate(&mut router);
        let t0 = Instant::now();

        // 1.0s of clean 7ms LAN Wi-Fi latches `lan_proven = true`.
        assert!(!router.is_lan_proven());
        for step in 0..=4u64 {
            assert_eq!(
                router.evaluate(
                    t0 + Duration::from_millis(step * 250),
                    Duration::from_millis(7),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert!(router.is_lan_proven());

        // Single-tick and repeated 18ms Wi-Fi jitter spikes (< 25ms) NEVER flap into VelaRtc!
        let t1 = t0 + Duration::from_secs(2);
        for step in 0..10u64 {
            let rtt = if step % 2 == 0 { 18 } else { 7 };
            assert_eq!(
                router.evaluate(
                    t1 + Duration::from_millis(step * 250),
                    Duration::from_millis(rtt),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(router.mode_switches(), 0);

        // Home Wi-Fi interference bursts (26–35ms for 2s, or 24ms with 1.5% loss for 1s) MUST
        // stay on zero-tax StreamPerFrame once `lan_proven == true`.
        let t2 = t1 + Duration::from_secs(4);
        for step in 0..=8u64 {
            assert_eq!(
                router.evaluate(
                    t2 + Duration::from_millis(step * 250),
                    Duration::from_millis(28),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(
            router.evaluate(
                t2 + Duration::from_secs(3),
                Duration::from_millis(24),
                0.015,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t2 + Duration::from_secs(4),
                Duration::from_millis(24),
                0.015,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 0);

        // Sustained >= 40ms for >= 2.0s DOES transition cleanly into VelaRtc (e.g. Tailscale LAN -> 5G).
        let t3 = t2 + Duration::from_secs(5);
        assert_eq!(
            router.evaluate(t3, Duration::from_millis(45), 0.0, Some(1150)),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t3 + Duration::from_millis(1500),
                Duration::from_millis(45),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            router.evaluate(
                t3 + Duration::from_secs(2),
                Duration::from_millis(45),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);
        assert!(!router.is_lan_proven());

        // Returning via ROUTER_LAN_RETURN_HOLD latches `lan_proven = true` immediately.
        let t4 = t3 + Duration::from_secs(2);
        let _ = router.evaluate(t4, Duration::from_millis(5), 0.0, Some(1150));
        assert_eq!(
            router.evaluate(
                t4 + ROUTER_LAN_RETURN_HOLD,
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert!(router.is_lan_proven());

        // Roam clears `lan_proven` so immediate WAN cold-start behavior is restored.
        router.reset_on_roam(t4 + Duration::from_secs(6));
        assert!(!router.is_lan_proven());
        assert_eq!(
            router.evaluate(
                t4 + Duration::from_secs(7),
                Duration::from_millis(20),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
    }

    #[test]
    fn rule1c_chronic_lossy_wifi_escalates_to_vela_rtc_after_5s_and_returns_on_clean_lan() {
        let mut router = AdaptiveVideoRouter::new(RtcRoutingPolicy::AutoPreferRtcOnWan);
        negotiate(&mut router);
        let t0 = Instant::now();

        // 1. Clean 5ms Wi-Fi latches `lan_proven = true` and stays 100% on zero-tax StreamPerFrame.
        for step in 0..=4u64 {
            assert_eq!(
                router.evaluate(
                    t0 + Duration::from_millis(step * 250),
                    Duration::from_millis(5),
                    0.0,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert!(router.is_lan_proven());

        // 2. Transient 3.0s burst of 3% Wi-Fi loss stays on StreamPerFrame (zero flapping).
        let t_burst = t0 + Duration::from_secs(2);
        for step in 0..=12u64 {
            assert_eq!(
                router.evaluate(
                    t_burst + Duration::from_millis(step * 250),
                    Duration::from_millis(5),
                    0.03,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        // Clean tick resets the 5s chronic countdown.
        assert_eq!(
            router.evaluate(
                t_burst + Duration::from_millis(3_250),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 0);

        // 3. 1ms wired/USB loopback with loss stays on StreamPerFrame (`rtt < 2ms`).
        let t_usb = t_burst + Duration::from_secs(4);
        for step in 0..=24u64 {
            assert_eq!(
                router.evaluate(
                    t_usb + Duration::from_millis(step * 250),
                    Duration::from_millis(1),
                    0.03,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(router.mode_switches(), 0);

        // 4. Chronic >= 2.0% loss on 5ms Wi-Fi sustained for >= 5.0s escalates cleanly to VelaRtc.
        let t_chronic = t_usb + Duration::from_secs(7);
        for step in 0..20u64 {
            // 0..4.75s: still StreamPerFrame
            assert_eq!(
                router.evaluate(
                    t_chronic + Duration::from_millis(step * 250),
                    Duration::from_millis(5),
                    0.025,
                    Some(1150),
                ),
                VideoTransportMode::StreamPerFrame
            );
        }
        assert_eq!(
            router.evaluate(
                t_chronic + Duration::from_secs(5),
                Duration::from_millis(5),
                0.025,
                Some(1150),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(router.mode_switches(), 1);

        // 5. Once Wi-Fi clears back to 5ms / 0% loss for >= 5s, returns smoothly to StreamPerFrame.
        let t_clean = t_chronic + Duration::from_secs(6);
        let _ = router.evaluate(t_clean, Duration::from_millis(5), 0.0, Some(1150));
        assert_eq!(
            router.evaluate(
                t_clean + ROUTER_LAN_RETURN_HOLD,
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(router.mode_switches(), 2);
    }
}
