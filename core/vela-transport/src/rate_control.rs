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

use crate::abr::{
    ABR_APP_LIMITED_MIN_RTT_MS, ABR_HARD_MAX_FPS, ABR_HARD_MAX_KBPS, ABR_MIN_FPS, ABR_MIN_KBPS,
    AbrAction, AbrController, TransportStatsSample,
};
use crate::rtc::gcc::{BbrPhase, DeliveryRateSample, GccController};
use crate::rtc::router::VideoTransportMode;

/// Default conservative startup bitrates (kbps) by verified transport path class.
pub const STARTUP_USB_KBPS: u32 = 45_000;
pub const STARTUP_LAN_KBPS: u32 = 35_000;
pub const STARTUP_WAN_DEFAULT_KBPS: u32 = 4_500;
pub const STARTUP_WAN_GOOD_KBPS: u32 = 5_000;
pub const STARTUP_RELAY_OR_UNKNOWN_KBPS: u32 = 4_000;
/// Default active audio bitrate reserve (kbps, Opus stereo) deducted across the full target range.
pub const STARTUP_AUDIO_RESERVE_KBPS: u32 = 96;
/// Upper sanity clamp for externally reported audio bitrate (covers uncompressed 48kHz PCM16 + header overhead).
pub const MAX_AUDIO_BITRATE_KBPS: u32 = 4_000;
/// Observed RTT ceiling (`< 10ms`) for promoting any direct UDP socket (including Tailscale CGNAT
/// `100.64.0.0/10` or local direct IPv6) to `TransportPathKind::LanDirect` based on live physics
/// rather than hard-excluding CGNAT IP prefixes.
pub const DIRECT_MEASURED_LAN_MAX_RTT: Duration = Duration::from_millis(10);
/// Observed RTT ceiling for promoting WAN direct startup from 6 Mbps to 8 Mbps.
pub const STARTUP_GOOD_WAN_MAX_RTT: Duration = Duration::from_millis(60);
/// Observed RTT threshold above which even direct paths start conservatively at 4 Mbps / 30 fps.
pub const STARTUP_HIGH_RTT_THRESHOLD: Duration = Duration::from_millis(120);

/// Target minimum Bits-Per-Pixel (0.035 BPP = 35 millibits/px) on active motion before
/// stepping down FPS / spatial resolution via [`BppDrsController`].
pub const BPP_DRS_TARGET_MILLIBITS: u32 = 35;
/// Minimum Bits-Per-Pixel on the next higher rung (0.040 BPP = 40 millibits/px) required to
/// begin upscaling, providing deadband against boundary oscillation.
pub const BPP_DRS_UPSCALE_MIN_MILLIBITS: u32 = 40;
/// Fast downscale hysteresis hold duration (2.5s) on sustained sub-0.035 BPP active motion.
pub const BPP_DRS_DOWNSCALE_HOLD: Duration = Duration::from_millis(2_500);
/// Conservative upscale hysteresis hold duration (12s) before stepping back up in quality.
pub const BPP_DRS_UPSCALE_HOLD: Duration = Duration::from_secs(12);
/// Standard descending FPS ladder rungs evaluated BEFORE any spatial downscaling.
pub const BPP_DRS_FPS_RUNGS: [u32; 3] = [120, 60, 30];
/// Standard descending spatial long-edge rungs evaluated ONLY AFTER FPS reaches 30fps.
pub const BPP_DRS_SPATIAL_RUNGS: [u32; 3] = [1920, 1600, 1280];
/// Intermediate 1440p spatial rung inserted ahead of [`BPP_DRS_SPATIAL_RUNGS`] ONLY for 4K-class
/// sources (`base_long >= 3200`, e.g. `3840x2160 -> [3840, 2560, 1920, 1600, 1280]`), keeping
/// sub-4K tablets (`2600x1200 -> [2600, 1920, 1600, 1280]`) unchanged.
pub const BPP_DRS_4K_INTERMEDIATE_LONG_EDGE: u32 = 2560;
/// Minimum native long edge (`3200px`) required to insert [`BPP_DRS_4K_INTERMEDIATE_LONG_EDGE`].
pub const BPP_DRS_4K_INTERMEDIATE_MIN_BASE_LONG: u32 = 3_200;

/// Scaling priority policy for [`BppDrsController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BppDrsPriority {
    /// Desktop / productivity default: preserves native pixel sharpness by stepping FPS
    /// (`120 -> 60 -> 30`) before spatial resolution (`base -> 1920 -> 1600 -> 1280`).
    Sharpness,
    /// Interactive motion / gaming priority: steps `120 -> 60fps` first, then downscales spatial
    /// resolution (`base -> 1920 -> 1600 -> 1280`) while preserving silky `60fps` all the way
    /// down to `~1.6 Mbps`, dropping to `30fps` only under extreme starvation.
    SmoothMotion,
}

/// Output advice produced by [`BppDrsController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BppDrsAdvice {
    pub target_fps: u32,
    pub max_long_edge: u32,
    pub bpp_millibits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BppDrsRung {
    fps: u32,
    max_long_edge: u32,
    scaled_w: u32,
    scaled_h: u32,
}

/// Bits-Per-Pixel Dynamic Resolution & Frame-Rate Scaling (BPP DRS) controller.
///
/// Targets `>= 0.035 BPP` (`35` millibits/px) on active motion with fast `2.5s` downscale
/// hysteresis and conservative `12s` upscale hysteresis. Never downscales resolution while
/// `is_static_text == true` so app-limited static desktop text stays crisp at native resolution.
#[derive(Debug, Clone)]
pub struct BppDrsController {
    base_w: u32,
    base_h: u32,
    base_fps: u32,
    priority: BppDrsPriority,
    rungs: Vec<BppDrsRung>,
    max_native_res_rung: usize,
    rung_index: usize,
    downscale_since: Option<Instant>,
    upscale_since: Option<Instant>,
}

impl BppDrsController {
    pub fn new(base_w: u32, base_h: u32, base_fps: u32) -> Self {
        Self::with_priority(base_w, base_h, base_fps, BppDrsPriority::Sharpness)
    }

    /// Creates a motion-prioritized BPP DRS controller that preserves `60fps` across spatial
    /// rungs (`base -> 1920 -> 1600 -> 1280`) before falling back to `30fps`.
    pub fn new_smooth_motion(base_w: u32, base_h: u32, base_fps: u32) -> Self {
        Self::with_priority(base_w, base_h, base_fps, BppDrsPriority::SmoothMotion)
    }

    pub fn with_priority(
        base_w: u32,
        base_h: u32,
        base_fps: u32,
        priority: BppDrsPriority,
    ) -> Self {
        let (norm_w, norm_h, norm_fps) = Self::normalize_geometry(base_w, base_h, base_fps);
        let (rungs, max_native_res_rung) = Self::build_ladder(norm_w, norm_h, norm_fps, priority);
        Self {
            base_w: norm_w,
            base_h: norm_h,
            base_fps: norm_fps,
            priority,
            rungs,
            max_native_res_rung,
            rung_index: 0,
            downscale_since: None,
            upscale_since: None,
        }
    }

    /// Updates the native base display geometry `(base_w, base_h, base_fps)`.
    /// No-op when normalized geometry is unchanged so periodic caller refreshes preserve
    /// hysteresis state; rebuilds the ladder and resets to native quality on genuine geometry change.
    pub fn set_base_geometry(&mut self, base_w: u32, base_h: u32, base_fps: u32) {
        let (norm_w, norm_h, norm_fps) = Self::normalize_geometry(base_w, base_h, base_fps);
        if norm_w == self.base_w && norm_h == self.base_h && norm_fps == self.base_fps {
            return;
        }
        let (rungs, max_native_res_rung) =
            Self::build_ladder(norm_w, norm_h, norm_fps, self.priority);
        self.base_w = norm_w;
        self.base_h = norm_h;
        self.base_fps = norm_fps;
        self.rungs = rungs;
        self.max_native_res_rung = max_native_res_rung;
        self.rung_index = 0;
        self.downscale_since = None;
        self.upscale_since = None;
    }

    /// Synchronizes `BppDrsController` to an externally applied spatial long-edge step (e.g.
    /// Windows `FourKBitrateDownscaleGuard` stepping `3840 -> 2560 -> 1920 -> 2560 -> 3840`),
    /// updating the active rung to match `long_edge` and clearing any pending hysteresis timers
    /// so subsequent ticks never fire stale downscale/upscale timers.
    pub fn sync_external_long_edge(&mut self, long_edge: u32) {
        let cur_fps = self.rungs[self.rung_index].fps;
        if self.rungs[self.rung_index].max_long_edge != long_edge {
            let base_long = self.base_w.max(self.base_h);
            let target_idx = self
                .rungs
                .iter()
                .position(|r| r.max_long_edge == long_edge && r.fps == cur_fps)
                .or_else(|| self.rungs.iter().position(|r| r.max_long_edge == long_edge))
                .unwrap_or_else(|| {
                    if long_edge >= base_long {
                        self.rungs
                            .iter()
                            .position(|r| r.max_long_edge == base_long && r.fps == cur_fps)
                            .unwrap_or(0)
                    } else {
                        self.rungs
                            .iter()
                            .position(|r| r.max_long_edge <= long_edge)
                            .unwrap_or(self.rungs.len().saturating_sub(1))
                    }
                });
            self.rung_index = target_idx;
        }
        self.downscale_since = None;
        self.upscale_since = None;
    }

    /// Evaluates one bitrate/content tick and returns the current `(target_fps, max_long_edge, bpp_millibits)` advice.
    pub fn update(
        &mut self,
        bitrate_kbps: u32,
        is_static_text: bool,
        now: Instant,
    ) -> BppDrsAdvice {
        let current_bpp = self.bpp_for_rung(self.rung_index, bitrate_kbps);

        if is_static_text {
            // Static desktop text is frequently app-limited and requires native pixel sharpness:
            // never downscale resolution (and clear any pending downscale timer).
            self.downscale_since = None;
            self.maybe_upscale(bitrate_kbps, now);
        } else if current_bpp < BPP_DRS_TARGET_MILLIBITS && self.rung_index + 1 < self.rungs.len() {
            self.upscale_since = None;
            let since = *self.downscale_since.get_or_insert(now);
            let downscale_hold = match self.priority {
                BppDrsPriority::Sharpness => BPP_DRS_DOWNSCALE_HOLD,
                // SmoothMotion uses a 4.0s hold so brief 200ms BBR-Media Drain dips never
                // trigger an unnecessary MFT encoder restart.
                BppDrsPriority::SmoothMotion => Duration::from_secs(4),
            };
            if now.saturating_duration_since(since) >= downscale_hold {
                match self.priority {
                    BppDrsPriority::Sharpness => {
                        self.rung_index += 1;
                    }
                    BppDrsPriority::SmoothMotion => {
                        // In SmoothMotion mode, jump directly to the highest spatial rung that
                        // satisfies >= 35 mBPP in ONE single MFT restart (eliminating 3 consecutive
                        // 2600 -> 1920 -> 1600 -> 1280 encoder restarts!).
                        let mut target_idx = self.rung_index + 1;
                        while target_idx + 1 < self.rungs.len()
                            && self.bpp_for_rung(target_idx, bitrate_kbps)
                                < BPP_DRS_TARGET_MILLIBITS
                        {
                            target_idx += 1;
                        }
                        self.rung_index = target_idx;
                    }
                }
                let after_bpp = self.bpp_for_rung(self.rung_index, bitrate_kbps);
                self.downscale_since = if after_bpp < BPP_DRS_TARGET_MILLIBITS
                    && self.rung_index + 1 < self.rungs.len()
                {
                    Some(now)
                } else {
                    None
                };
            }
        } else {
            self.downscale_since = None;
            self.maybe_upscale(bitrate_kbps, now);
        }

        self.current_advice(bitrate_kbps)
    }

    pub fn current_advice(&self, bitrate_kbps: u32) -> BppDrsAdvice {
        let rung = self.rungs[self.rung_index];
        BppDrsAdvice {
            target_fps: rung.fps,
            max_long_edge: rung.max_long_edge,
            bpp_millibits: self.bpp_for_rung(self.rung_index, bitrate_kbps),
        }
    }

    pub fn base_geometry(&self) -> (u32, u32, u32) {
        (self.base_w, self.base_h, self.base_fps)
    }

    pub fn priority(&self) -> BppDrsPriority {
        self.priority
    }

    pub fn is_spatially_downscaled(&self) -> bool {
        self.rung_index > self.max_native_res_rung
    }

    pub fn scaled_dimensions_for_long_edge(
        base_w: u32,
        base_h: u32,
        max_long_edge: u32,
    ) -> (u32, u32) {
        let bw = base_w.max(2) & !1;
        let bh = base_h.max(2) & !1;
        let base_long = bw.max(bh);
        if max_long_edge >= base_long {
            return (bw, bh);
        }
        let target = max_long_edge.max(2);
        let scaled_w = ((u64::from(bw) * u64::from(target) + u64::from(base_long) / 2)
            / u64::from(base_long)) as u32;
        let scaled_h = ((u64::from(bh) * u64::from(target) + u64::from(base_long) / 2)
            / u64::from(base_long)) as u32;
        ((scaled_w & !1).clamp(2, bw), (scaled_h & !1).clamp(2, bh))
    }

    fn maybe_upscale(&mut self, bitrate_kbps: u32, now: Instant) {
        if self.rung_index == 0 {
            self.upscale_since = None;
            return;
        }
        let higher_idx = self.rung_index - 1;
        let higher_bpp = self.bpp_for_rung(higher_idx, bitrate_kbps);
        let (upscale_min_bpp, upscale_hold) = match self.priority {
            BppDrsPriority::Sharpness => (BPP_DRS_UPSCALE_MIN_MILLIBITS, BPP_DRS_UPSCALE_HOLD),
            // Wider deadband (52 mBPP vs 35 mBPP = +49%) + 15s hold prevents BBR Drain/Cruise/
            // ProbeUp swings or brief WAN glitches from bouncing MFT spatial resolution back and
            // forth across a single rung boundary.
            BppDrsPriority::SmoothMotion => (52, Duration::from_secs(15)),
        };
        if higher_bpp >= upscale_min_bpp {
            let since = *self.upscale_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= upscale_hold {
                self.rung_index = higher_idx;
                self.upscale_since = if self.rung_index > 0
                    && self.bpp_for_rung(self.rung_index - 1, bitrate_kbps) >= upscale_min_bpp
                {
                    Some(now)
                } else {
                    None
                };
            }
        } else {
            self.upscale_since = None;
        }
    }

    fn bpp_for_rung(&self, index: usize, bitrate_kbps: u32) -> u32 {
        let rung = self.rungs[index];
        let pixels_per_sec = u128::from(rung.scaled_w)
            .saturating_mul(u128::from(rung.scaled_h))
            .saturating_mul(u128::from(rung.fps.max(1)));
        let bits_per_sec_millibits = u128::from(bitrate_kbps).saturating_mul(1_000_000);
        (bits_per_sec_millibits / pixels_per_sec.max(1)).min(u128::from(u32::MAX)) as u32
    }

    fn normalize_geometry(base_w: u32, base_h: u32, base_fps: u32) -> (u32, u32, u32) {
        let bw = base_w.max(2) & !1;
        let bh = base_h.max(2) & !1;
        let bfps = base_fps.clamp(u32::from(ABR_MIN_FPS), u32::from(ABR_HARD_MAX_FPS));
        (bw, bh, bfps)
    }

    fn build_ladder(
        base_w: u32,
        base_h: u32,
        base_fps: u32,
        priority: BppDrsPriority,
    ) -> (Vec<BppDrsRung>, usize) {
        let base_long = base_w.max(base_h);
        match priority {
            BppDrsPriority::Sharpness => {
                let mut fps_tiers = vec![base_fps];
                for cand in BPP_DRS_FPS_RUNGS {
                    if cand < base_fps {
                        fps_tiers.push(cand);
                    }
                }
                let extra_4k_rung = base_long >= BPP_DRS_4K_INTERMEDIATE_MIN_BASE_LONG;
                let mut rungs = Vec::with_capacity(
                    fps_tiers.len() + usize::from(extra_4k_rung) + BPP_DRS_SPATIAL_RUNGS.len(),
                );
                for &fps in &fps_tiers {
                    rungs.push(BppDrsRung {
                        fps,
                        max_long_edge: base_long,
                        scaled_w: base_w,
                        scaled_h: base_h,
                    });
                }
                let max_native_res_rung = rungs.len() - 1;
                let min_fps = *fps_tiers.last().unwrap_or(&30);
                if extra_4k_rung && BPP_DRS_4K_INTERMEDIATE_LONG_EDGE < base_long {
                    let (scaled_w, scaled_h) = Self::scaled_dimensions_for_long_edge(
                        base_w,
                        base_h,
                        BPP_DRS_4K_INTERMEDIATE_LONG_EDGE,
                    );
                    rungs.push(BppDrsRung {
                        fps: min_fps,
                        max_long_edge: BPP_DRS_4K_INTERMEDIATE_LONG_EDGE,
                        scaled_w,
                        scaled_h,
                    });
                }
                for cand_edge in BPP_DRS_SPATIAL_RUNGS {
                    if cand_edge < base_long {
                        let (scaled_w, scaled_h) =
                            Self::scaled_dimensions_for_long_edge(base_w, base_h, cand_edge);
                        rungs.push(BppDrsRung {
                            fps: min_fps,
                            max_long_edge: cand_edge,
                            scaled_w,
                            scaled_h,
                        });
                    }
                }
                (rungs, max_native_res_rung)
            }
            BppDrsPriority::SmoothMotion => {
                let smooth_fps = base_fps.clamp(30, 60);
                let extra_4k_rung = base_long >= BPP_DRS_4K_INTERMEDIATE_MIN_BASE_LONG;
                let mut rungs = Vec::with_capacity(
                    2 + usize::from(extra_4k_rung) + BPP_DRS_SPATIAL_RUNGS.len() + 1,
                );
                rungs.push(BppDrsRung {
                    fps: base_fps,
                    max_long_edge: base_long,
                    scaled_w: base_w,
                    scaled_h: base_h,
                });
                if smooth_fps < base_fps {
                    rungs.push(BppDrsRung {
                        fps: smooth_fps,
                        max_long_edge: base_long,
                        scaled_w: base_w,
                        scaled_h: base_h,
                    });
                }
                let max_native_res_rung = rungs.len() - 1;
                if extra_4k_rung && BPP_DRS_4K_INTERMEDIATE_LONG_EDGE < base_long {
                    let (scaled_w, scaled_h) = Self::scaled_dimensions_for_long_edge(
                        base_w,
                        base_h,
                        BPP_DRS_4K_INTERMEDIATE_LONG_EDGE,
                    );
                    rungs.push(BppDrsRung {
                        fps: smooth_fps,
                        max_long_edge: BPP_DRS_4K_INTERMEDIATE_LONG_EDGE,
                        scaled_w,
                        scaled_h,
                    });
                }
                for cand_edge in BPP_DRS_SPATIAL_RUNGS {
                    if cand_edge < base_long {
                        let (scaled_w, scaled_h) =
                            Self::scaled_dimensions_for_long_edge(base_w, base_h, cand_edge);
                        rungs.push(BppDrsRung {
                            fps: smooth_fps,
                            max_long_edge: cand_edge,
                            scaled_w,
                            scaled_h,
                        });
                    }
                }
                if smooth_fps > 30 {
                    let lowest = *rungs.last().unwrap();
                    rungs.push(BppDrsRung {
                        fps: 30,
                        max_long_edge: lowest.max_long_edge,
                        scaled_w: lowest.scaled_w,
                        scaled_h: lowest.scaled_h,
                    });
                }
                (rungs, max_native_res_rung)
            }
        }
    }
}

/// Verified transport path classification derived strictly from live transport provenance
/// (`UsbBridgeServer`, `iroh` selected path type, direct socket address, and observed RTT) —
/// never from formatted display strings or blind private-IP guesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportPathKind {
    UsbBridge,
    LanDirect,
    WanDirect,
    Relay,
    Unknown,
}

impl TransportPathKind {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::UsbBridge => "usb_bridge",
            Self::LanDirect => "lan_direct",
            Self::WanDirect => "wan_direct",
            Self::Relay => "relay",
            Self::Unknown => "unknown",
        }
    }
}

/// Structured path identity carrying the verified path class and an opaque internal hash key
/// (never exposing raw IPs or peer IDs in telemetry/UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PathIdentity {
    pub kind: TransportPathKind,
    pub is_usb_bridge: bool,
    pub is_p2p: bool,
    pub is_direct_ip: bool,
    pub opaque_key: u64,
}

impl Default for PathIdentity {
    fn default() -> Self {
        Self {
            kind: TransportPathKind::Unknown,
            is_usb_bridge: false,
            is_p2p: false,
            is_direct_ip: false,
            opaque_key: 0,
        }
    }
}

/// Sustained high-RTT threshold (`>= 30ms`) required before demoting the SAME direct IP
/// endpoint from `LanDirect -> WanDirect` (prevents `14–25ms` Wi-Fi jitter spikes on `192.168.x.x`
/// or local Tailscale from triggering fake `50,000 -> 5,000 kbps` roam resets).
pub const SAME_ENDPOINT_WAN_DEMOTE_MIN_RTT: Duration = Duration::from_millis(30);
/// Consecutive high-RTT polls (`8 * ~250ms = ~2.0s`) required to demote the same direct endpoint
/// from `LanDirect -> WanDirect` (e.g. genuine Tailscale LAN -> 5G roam).
pub const SAME_ENDPOINT_WAN_DEMOTE_POLLS: u8 = 8;
/// Consecutive low-RTT polls (`2 * ~250ms = ~0.5s`) required to promote the same direct endpoint
/// from `WanDirect -> LanDirect` without ping-ponging.
pub const SAME_ENDPOINT_LAN_PROMOTE_POLLS: u8 = 2;

impl PathIdentity {
    /// Returns `true` when both identities refer to the exact same underlying transport endpoint
    /// (same bridge/P2P/direct-IP class and remote IP `opaque_key`), ignoring RTT-driven
    /// `LanDirect <-> WanDirect` jitter on that same IP.
    pub fn is_same_endpoint_as(self, other: Self) -> bool {
        self.is_usb_bridge == other.is_usb_bridge
            && self.is_p2p == other.is_p2p
            && self.is_direct_ip == other.is_direct_ip
            && self.opaque_key == other.opaque_key
    }

    /// Returns `true` only when the underlying transport path genuinely switched (USB <-> LAN <->
    /// WAN <-> Relay, or selected remote endpoint changed). Single-tick RTT jitter on the same
    /// path returns `false`.
    pub fn is_path_switch_from(self, prev: Self) -> bool {
        self.kind != prev.kind || !self.is_same_endpoint_as(prev)
    }
}

/// Hysteresis gate for [`crate::VelaSession::poll_path_change_and_reset`] preventing transient
/// Wi-Fi RTT jitter on the exact same remote IP from triggering fake `LanDirect <-> WanDirect`
/// roam resets while keeping true endpoint switches (`IP change`, `Relay <-> Direct`, `USB <-> LAN`,
/// `Unknown -> *`) instantaneous with zero delay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PathSwitchHysteresis {
    high_rtt_demote_streak: u8,
    low_rtt_promote_streak: u8,
}

impl PathSwitchHysteresis {
    pub fn reset(&mut self) {
        self.high_rtt_demote_streak = 0;
        self.low_rtt_promote_streak = 0;
    }

    /// Returns `true` when transitioning from `prev` to `current` (given `observed_rtt`) is a
    /// confirmed path switch that should execute a full roam reset.
    pub fn evaluate(
        &mut self,
        prev: PathIdentity,
        current: PathIdentity,
        observed_rtt: Option<Duration>,
    ) -> bool {
        if !current.is_path_switch_from(prev) {
            self.reset();
            return false;
        }
        if !current.is_same_endpoint_as(prev) {
            self.reset();
            return true;
        }
        match (prev.kind, current.kind) {
            (TransportPathKind::LanDirect, TransportPathKind::WanDirect) => {
                self.low_rtt_promote_streak = 0;
                if observed_rtt.is_some_and(|rtt| rtt >= SAME_ENDPOINT_WAN_DEMOTE_MIN_RTT) {
                    self.high_rtt_demote_streak = self.high_rtt_demote_streak.saturating_add(1);
                    if self.high_rtt_demote_streak >= SAME_ENDPOINT_WAN_DEMOTE_POLLS {
                        self.reset();
                        return true;
                    }
                } else {
                    self.high_rtt_demote_streak = 0;
                }
                false
            }
            (TransportPathKind::WanDirect, TransportPathKind::LanDirect) => {
                self.high_rtt_demote_streak = 0;
                self.low_rtt_promote_streak = self.low_rtt_promote_streak.saturating_add(1);
                if self.low_rtt_promote_streak >= SAME_ENDPOINT_LAN_PROMOTE_POLLS {
                    self.reset();
                    return true;
                }
                false
            }
            _ => {
                self.reset();
                true
            }
        }
    }
}

/// Negotiated or host-configured capability envelope for [`initial_video_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialVideoCapabilities {
    pub max_bitrate_kbps: u32,
    pub max_fps: u8,
}

impl Default for InitialVideoCapabilities {
    fn default() -> Self {
        Self {
            max_bitrate_kbps: ABR_HARD_MAX_KBPS,
            max_fps: 60,
        }
    }
}

/// Conservative startup video policy chosen for a newly connected or roamed transport path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialVideoPolicy {
    pub path_kind: TransportPathKind,
    pub initial_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub initial_fps: u8,
    pub max_fps: u8,
}

/// Pure startup policy selector using verified path provenance, observed RTT, and capabilities.
///
/// - Confirmed `UsbBridge`: `45_000` kbps
/// - Confirmed `LanDirect`: `35_000` kbps (downgraded to WAN/Relay if observed RTT contradicts LAN)
/// - `WanDirect`: `4_500` kbps default (up to `5_000` kbps when RTT `<= 60ms`, `4_000` when `>= 120ms`)
/// - `Relay` / high RTT / `Unknown`: `4_000` kbps
pub fn initial_video_policy(
    path: TransportPathKind,
    observed_rtt: Option<Duration>,
    capabilities: InitialVideoCapabilities,
) -> InitialVideoPolicy {
    let max_fps = capabilities.max_fps.clamp(ABR_MIN_FPS, ABR_HARD_MAX_FPS);
    let max_kbps = capabilities
        .max_bitrate_kbps
        .clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS);
    let rtt_ms = observed_rtt
        .filter(|d| !d.is_zero())
        .map(|d| d.as_secs_f64() * 1000.0);
    let good_wan_ms = STARTUP_GOOD_WAN_MAX_RTT.as_secs_f64() * 1000.0;
    let high_rtt_ms = STARTUP_HIGH_RTT_THRESHOLD.as_secs_f64() * 1000.0;

    let (effective_kind, raw_initial_kbps, desired_fps) = match path {
        TransportPathKind::UsbBridge => (TransportPathKind::UsbBridge, STARTUP_USB_KBPS, 60),
        TransportPathKind::LanDirect => match rtt_ms {
            Some(ms) if ms >= high_rtt_ms => (
                TransportPathKind::Relay,
                STARTUP_RELAY_OR_UNKNOWN_KBPS,
                ABR_MIN_FPS,
            ),
            Some(ms) if ms >= ABR_APP_LIMITED_MIN_RTT_MS => {
                let kbps = if ms <= good_wan_ms {
                    STARTUP_WAN_GOOD_KBPS
                } else {
                    STARTUP_WAN_DEFAULT_KBPS
                };
                (TransportPathKind::WanDirect, kbps, 60)
            }
            _ => (TransportPathKind::LanDirect, STARTUP_LAN_KBPS, 60),
        },
        TransportPathKind::WanDirect => match rtt_ms {
            Some(ms) if ms >= high_rtt_ms => (
                TransportPathKind::WanDirect,
                STARTUP_RELAY_OR_UNKNOWN_KBPS,
                ABR_MIN_FPS,
            ),
            Some(ms) if ms <= good_wan_ms => {
                (TransportPathKind::WanDirect, STARTUP_WAN_GOOD_KBPS, 60)
            }
            _ => (TransportPathKind::WanDirect, STARTUP_WAN_DEFAULT_KBPS, 60),
        },
        TransportPathKind::Relay => (
            TransportPathKind::Relay,
            STARTUP_RELAY_OR_UNKNOWN_KBPS,
            ABR_MIN_FPS,
        ),
        TransportPathKind::Unknown => (
            TransportPathKind::Unknown,
            STARTUP_RELAY_OR_UNKNOWN_KBPS,
            ABR_MIN_FPS,
        ),
    };

    InitialVideoPolicy {
        path_kind: effective_kind,
        initial_bitrate_kbps: raw_initial_kbps.clamp(ABR_MIN_KBPS, max_kbps),
        max_bitrate_kbps: max_kbps,
        initial_fps: desired_fps.min(max_fps),
        max_fps,
    }
}

pub struct UnifiedRateController {
    stream: AbrController,
    gcc: GccController,
    rtc_media_action: Option<AbrAction>,
    path_epoch: u64,
    audio_bitrate_kbps: u32,
}

impl UnifiedRateController {
    pub fn new(initial_kbps: u32, max_kbps: u32, max_fps: u8) -> Self {
        let stream = AbrController::with_caps(initial_kbps, max_kbps, max_fps);
        let gcc = GccController::new(initial_kbps, stream.max_kbps(), stream.max_fps());
        Self {
            stream,
            gcc,
            rtc_media_action: None,
            path_epoch: 0,
            audio_bitrate_kbps: STARTUP_AUDIO_RESERVE_KBPS,
        }
    }

    /// Updates the live audio wire bitrate (e.g. `96` kbps for Opus, `1650` kbps for PCM16, or
    /// `0` kbps when muted) deducted across the full target video bitrate range.
    pub fn set_audio_bitrate_kbps(&mut self, kbps: u32) {
        self.audio_bitrate_kbps = kbps.min(MAX_AUDIO_BITRATE_KBPS);
    }

    /// Returns the currently accounted audio wire bitrate in kbps.
    pub fn audio_bitrate_kbps(&self) -> u32 {
        self.audio_bitrate_kbps
    }

    pub fn path_epoch(&self) -> u64 {
        self.path_epoch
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

    /// Seeds the controller for a cold start or newly initialized path while keeping startup ramp
    /// enabled so healthy WAN/Relay links starting at 4/6 Mbps can ramp quickly.
    ///
    /// Unlike [`Self::seed_rate`] (used for converged mode switches), this clears all prior RTT,
    /// EWMA, cwnd, ceiling, and `rtc_media_action` state.
    pub fn seed_cold_start(&mut self, kbps: u32, fps: u8, now: Instant) -> AbrAction {
        self.stream.reset_for_path(kbps, fps);
        self.gcc.reset_for_path(kbps, fps, now);
        self.rtc_media_action = None;
        self.stream.current_action()
    }

    /// Resets the entire unified rate controller for a genuine path switch (`new_epoch > self.path_epoch`).
    /// Stale or duplicate epochs are ignored so late pre-roam feedback never overwrites fresh state.
    pub fn reset_on_path_change(
        &mut self,
        new_epoch: u64,
        initial_kbps: u32,
        fps: u8,
        now: Instant,
    ) -> bool {
        if new_epoch <= self.path_epoch {
            return false;
        }
        self.path_epoch = new_epoch;
        self.stream.reset_for_path(initial_kbps, fps);
        self.gcc.reset_for_path(initial_kbps, fps, now);
        self.rtc_media_action = None;
        true
    }

    /// Epoch-guarded [`Self::on_stream_sample`]: samples carrying an obsolete `path_epoch` are ignored.
    pub fn on_stream_sample_for_epoch(
        &mut self,
        epoch: u64,
        active_mode: VideoTransportMode,
        now: Instant,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        if epoch != self.path_epoch {
            return self.current_action(active_mode);
        }
        self.on_stream_sample(active_mode, now, sample, ref_stalled)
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

    /// Epoch-guarded [`Self::on_rtc_feedback_with_send_epoch`]: feedback carrying an obsolete
    /// `path_epoch` is strictly ignored so pre-roam feedback cannot overwrite fresh path state.
    #[allow(clippy::too_many_arguments)]
    pub fn on_rtc_feedback_for_epoch(
        &mut self,
        epoch: u64,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        fec_ratio: f64,
        observed_loss_rate: f64,
    ) -> AbrAction {
        if epoch != self.path_epoch {
            return self.current_action(VideoTransportMode::VelaRtc);
        }
        self.on_rtc_feedback_with_send_epoch(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            last_acked_packet_sent_at,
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
        self.on_rtc_feedback_with_conservation(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            last_acked_packet_sent_at,
            fec_ratio,
            observed_loss_rate,
            0,
            1.0,
        )
    }

    /// Strict Layer-2 byte-conservation partitioner:
    /// `B_wire_budget` (from Layer-1 BBR-Media) -> deduct `audio` & `rtx`, divide by
    /// `(1 + fec_ratio + frame_overhead)` and closed-loop encoder overshoot gain `enc_gain_ewma`,
    /// guaranteeing actual wire output stays strictly `<= B_wire_budget` without EVER zeroing FEC!
    #[allow(clippy::too_many_arguments)]
    pub fn on_rtc_feedback_with_conservation(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        fec_ratio: f64,
        observed_loss_rate: f64,
        rtx_kbps: u32,
        enc_gain_ewma: f64,
    ) -> AbrAction {
        self.on_rtc_feedback_with_conservation_and_causal_loss(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            last_acked_packet_sent_at,
            fec_ratio,
            observed_loss_rate,
            rtx_kbps,
            enc_gain_ewma,
            None,
        )
    }

    /// Steps ONLY Layer-1 BBR-Media / GCC (`wire_budget_kbps`, `BbrPhase`, `ceiling_kbps`, FPS)
    /// without computing Layer-2 media budget yet, allowing `RtcSenderEngine` to evaluate
    /// `fec_ratio` from the **post-transition** `BbrPhase` before calling
    /// [`Self::partition_rtc_media_budget`] (eliminating 1-tick stale FEC cliffs).
    #[allow(clippy::too_many_arguments)]
    pub fn step_rtc_gcc_with_causal_loss(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
    ) -> AbrAction {
        self.gcc.on_feedback_with_causal_loss(
            feedback,
            now,
            rtt,
            Some(send_kbps),
            effective_acked_kbps,
            last_acked_packet_sent_at,
            causal_loss_override,
        )
    }

    /// Steps ONLY Layer-1 3-state GCC using a strictly tagged [`DeliveryRateSample`]
    /// (`MeasuredSaturated` vs `AppLimited` vs `Stale`) with zero 45s stale cache re-feed.
    #[allow(clippy::too_many_arguments)]
    pub fn step_rtc_gcc_with_delivery_sample(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        delivery_sample: DeliveryRateSample,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
    ) -> AbrAction {
        self.gcc.on_feedback_with_delivery_sample(
            feedback,
            now,
            rtt,
            Some(send_kbps),
            delivery_sample,
            last_acked_packet_sent_at,
            causal_loss_override,
        )
    }

    /// Steps Layer-1 3-state GCC with explicit `E08` blackout-watchdog freeze signal.
    #[allow(clippy::too_many_arguments)]
    pub fn step_rtc_gcc_with_delivery_sample_and_blackout(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        delivery_sample: DeliveryRateSample,
        last_acked_packet_sent_at: Option<Instant>,
        causal_loss_override: Option<f64>,
        blackout_watchdog_active: bool,
    ) -> AbrAction {
        self.gcc.on_feedback_with_delivery_sample_and_blackout(
            feedback,
            now,
            rtt,
            Some(send_kbps),
            delivery_sample,
            last_acked_packet_sent_at,
            causal_loss_override,
            blackout_watchdog_active,
        )
    }

    /// Applies a confirmed [`crate::rtc::probe::ProbeOutcome::Breakthrough`] onto Layer-1 GCC.
    pub fn apply_probe_breakthrough(
        &mut self,
        achieved_kbps: u32,
        should_enter_startup: bool,
        now: Instant,
    ) -> AbrAction {
        self.gcc
            .apply_probe_breakthrough(achieved_kbps, should_enter_startup, now)
    }

    /// Applies a confirmed [`crate::rtc::probe::ProbeOutcome::WallHit`] onto Layer-1 GCC.
    pub fn apply_probe_wall_hit(
        &mut self,
        confirmed_deliv_kbps: Option<u32>,
        cascade_step: u8,
        now: Instant,
    ) -> AbrAction {
        self.gcc
            .apply_probe_wall_hit(confirmed_deliv_kbps, cascade_step, now)
    }

    pub fn take_gcc_handover_reanchored(&mut self) -> bool {
        self.gcc.take_handover_reanchored()
    }

    /// Strict Layer-2 byte-conservation partitioner operating on the already-updated Layer-1
    /// `gcc_action` and **phase-consistent** post-transition `fec_ratio`.
    pub fn partition_rtc_media_budget(
        &mut self,
        gcc_action: AbrAction,
        fec_ratio: f64,
        observed_loss_rate: f64,
        rtx_kbps: u32,
        enc_gain_ewma: f64,
    ) -> AbrAction {
        self.partition_rtc_media_budget_with_probe(
            gcc_action,
            fec_ratio,
            observed_loss_rate,
            rtx_kbps,
            0,
            enc_gain_ewma,
        )
    }

    /// Strict DP3 byte-conservation partitioner enforcing:
    /// `B_video + B_FEC + B_RTX + B_audio + B_hdr + B_probe <= B_pacer`.
    #[allow(clippy::too_many_arguments)]
    pub fn partition_rtc_media_budget_with_probe(
        &mut self,
        gcc_action: AbrAction,
        fec_ratio: f64,
        observed_loss_rate: f64,
        rtx_kbps: u32,
        probe_kbps: u32,
        enc_gain_ewma: f64,
    ) -> AbrAction {
        let wire_budget_kbps = f64::from(gcc_action.target_bitrate_kbps);
        let audio_reserve = f64::from(self.audio_bitrate_kbps);
        let rtx_reserve = f64::from(rtx_kbps).min(wire_budget_kbps * 0.20);
        let probe_reserve = f64::from(probe_kbps).min(wire_budget_kbps * 0.25);
        let safe_enc_gain = enc_gain_ewma.clamp(1.0, 2.25);
        let fec = fec_ratio.clamp(0.0, 0.50);
        // Header/framing overhead (~4.5% for 48B shard header + QUIC datagram over ~1032B payload)
        // plus small VBV ripple cushion ONLY when encoder/FEC/RTX/probe byte conservation is active.
        let conservation_active =
            safe_enc_gain > 1.03 || fec > 0.0 || rtx_kbps > 0 || probe_kbps > 0;
        let pacer_wire =
            (wire_budget_kbps - audio_reserve - rtx_reserve - probe_reserve).max(800.0);
        let proven_ceiling = self.gcc.proven_ceiling_kbps().is_some();
        let media_kbps = if conservation_active {
            // Keep actual wire output (`video * enc_gain * (1 + fec + framing) + rtx + audio`)
            // cleanly below FramePacer's drain rate WITHOUT a discontinuous -16%/+19% step cliff
            // whenever `enc_gain` crosses `1.03 -> 1.04`:
            // - Real/burst loss (`> 1.0%`), heavy FEC (`> 13%`), or sustained MFT overshoot
            //   (`enc_gain >= 1.15`) gets full VBV + 4.5% shard-framing guard (`0.91` in Cruise).
            // - On proven-ceiling `Cruise`/`Drain`, always deduct the exact `4.5%` shard framing
            //   header (`48 B / 1032 B`) so `B_video + B_hdr <= B_pacer` with zero ingress skips.
            let gain_ramp = ((safe_enc_gain - 1.03) / 0.12).clamp(0.0, 1.0);
            let fec_ramp = ((fec - 0.08) / 0.07).clamp(0.0, 1.0);
            let loss_ramp = ((observed_loss_rate - 0.005) / 0.015).clamp(0.0, 1.0);
            let guard_weight = gain_ramp.max(fec_ramp).max(loss_ramp);
            let framing_overhead = if proven_ceiling {
                0.045
            } else {
                0.045 * guard_weight
            };
            let light_margin = if fec > 0.0 || rtx_kbps > 0 {
                0.98
            } else {
                1.00
            };
            let vbv_margin = match self.gcc.phase() {
                BbrPhase::Drain => 0.88,
                BbrPhase::Cruise => light_margin - (light_margin - 0.91) * guard_weight,
                BbrPhase::Startup => {
                    if observed_loss_rate > 0.015 || safe_enc_gain > 1.15 {
                        0.93
                    } else {
                        light_margin - (light_margin - 0.93) * guard_weight
                    }
                }
            };
            let video_budget = (pacer_wire * vbv_margin) / (1.0 + fec + framing_overhead);
            let cmd = (video_budget / safe_enc_gain).round();
            cmd.clamp(800.0, f64::from(self.stream.max_kbps())) as u32
        } else if proven_ceiling {
            // Exact `VideoShardHeader` framing conservation (`4.5%`) in proven-ceiling Cruise/Drain
            // so active 60fps streams (`E22`) never overfill `FramePacer` or trigger ingress skips.
            (pacer_wire / 1.045)
                .round()
                .clamp(800.0, f64::from(self.stream.max_kbps())) as u32
        } else if audio_reserve > 0.0 {
            (wire_budget_kbps - audio_reserve)
                .round()
                .max(f64::from(ABR_MIN_KBPS)) as u32
        } else {
            gcc_action.target_bitrate_kbps
        };
        let min_floor = if conservation_active || proven_ceiling {
            800
        } else {
            ABR_MIN_KBPS
        };
        let action = AbrAction {
            target_bitrate_kbps: media_kbps.clamp(min_floor, self.stream.max_kbps()),
            target_fps: gcc_action.target_fps,
        };
        self.rtc_media_action = Some(action);
        action
    }

    /// Strict Layer-2 byte-conservation partitioner with causal sender-side post-cut loss override
    /// and unified `800 kbps` host encoder floor (matching Windows `CaptureControl`, macOS
    /// `CapturePipeline`, and `FramePacer`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_rtc_feedback_with_conservation_and_causal_loss(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
        send_kbps: u32,
        effective_acked_kbps: Option<u32>,
        last_acked_packet_sent_at: Option<Instant>,
        fec_ratio: f64,
        observed_loss_rate: f64,
        rtx_kbps: u32,
        enc_gain_ewma: f64,
        causal_loss_override: Option<f64>,
    ) -> AbrAction {
        let gcc_action = self.step_rtc_gcc_with_causal_loss(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            last_acked_packet_sent_at,
            causal_loss_override,
        );
        self.partition_rtc_media_budget(
            gcc_action,
            fec_ratio,
            observed_loss_rate,
            rtx_kbps,
            enc_gain_ewma,
        )
    }

    /// Returns the Layer-1 total wire budget (kbps) estimated by BBR-Media, useful for
    /// BPP DRS quality selection (actual pixel bitrate = `wire_budget - audio`, independent of
    /// hardware encoder overshoot compensation factor).
    pub fn wire_budget_kbps(&self, active_mode: VideoTransportMode) -> u32 {
        match active_mode {
            VideoTransportMode::VelaRtc => self.gcc.current_action().target_bitrate_kbps,
            VideoTransportMode::StreamPerFrame => self.stream.current_action().target_bitrate_kbps,
        }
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

    pub fn set_gcc_pacer_queue_delay_ms(&mut self, delay_ms: u32) {
        self.gcc.set_pacer_queue_delay_ms(delay_ms);
    }

    pub fn set_gcc_burst_mean_len(&mut self, mean_burst_len: f64) {
        self.gcc.set_burst_mean_len(mean_burst_len);
    }

    pub fn clear_gcc_history_on_exit(&mut self, now: Instant) {
        self.gcc.clear_history_on_exit(now);
    }

    pub fn stream(&self) -> &AbrController {
        &self.stream
    }

    pub fn reset_on_roam(&mut self, now: Instant) {
        self.stream.reset_stats_on_roam();
        self.gcc.reset_on_roam(now);
        self.rtc_media_action = None;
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
                rx_counters_v2: None,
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

    #[test]
    fn initial_video_policy_tiers_and_private_ip_rtt_guard() {
        let caps = InitialVideoCapabilities {
            max_bitrate_kbps: 50_000,
            max_fps: 120,
        };

        let usb = initial_video_policy(
            TransportPathKind::UsbBridge,
            Some(Duration::from_millis(1)),
            caps,
        );
        assert_eq!(usb.path_kind, TransportPathKind::UsbBridge);
        assert_eq!(usb.initial_bitrate_kbps, 45_000);
        assert_eq!(usb.initial_fps, 60);

        let lan = initial_video_policy(
            TransportPathKind::LanDirect,
            Some(Duration::from_millis(3)),
            caps,
        );
        assert_eq!(lan.path_kind, TransportPathKind::LanDirect);
        assert_eq!(lan.initial_bitrate_kbps, 35_000);

        // Private IP exhibiting WAN RTT MUST NOT be treated as 35 Mbps LAN.
        let tunneled_private = initial_video_policy(
            TransportPathKind::LanDirect,
            Some(Duration::from_millis(85)),
            caps,
        );
        assert_eq!(tunneled_private.path_kind, TransportPathKind::WanDirect);
        assert_eq!(tunneled_private.initial_bitrate_kbps, 4_500);

        let good_wan = initial_video_policy(
            TransportPathKind::WanDirect,
            Some(Duration::from_millis(45)),
            caps,
        );
        assert_eq!(good_wan.initial_bitrate_kbps, 5_000);

        let default_wan = initial_video_policy(TransportPathKind::WanDirect, None, caps);
        assert_eq!(default_wan.initial_bitrate_kbps, 4_500);

        let high_rtt_wan = initial_video_policy(
            TransportPathKind::WanDirect,
            Some(Duration::from_millis(150)),
            caps,
        );
        assert_eq!(high_rtt_wan.initial_bitrate_kbps, 4_000);
        assert_eq!(high_rtt_wan.initial_fps, 30);

        let relay = initial_video_policy(
            TransportPathKind::Relay,
            Some(Duration::from_millis(40)),
            caps,
        );
        assert_eq!(relay.path_kind, TransportPathKind::Relay);
        assert_eq!(relay.initial_bitrate_kbps, 4_000);

        let unknown = initial_video_policy(TransportPathKind::Unknown, None, caps);
        assert_eq!(unknown.initial_bitrate_kbps, 4_000);
    }

    #[test]
    fn roam_45m_to_4m_resets_all_bwe_state_and_ignores_stale_epoch_feedback() {
        let mut ctrl = UnifiedRateController::new(45_000, 50_000, 120);
        let t0 = Instant::now();

        // Warm Stream state at 45 Mbps and seed RTC action to 45 Mbps.
        let _ = ctrl.on_stream_sample(
            VideoTransportMode::StreamPerFrame,
            t0,
            TransportStatsSample {
                rtt: Duration::from_millis(2),
                sent_packets_delta: 400,
                cwnd_bytes: 200 * 1024,
                actual_send_kbps: Some(42_000),
                ..Default::default()
            },
            false,
        );
        let _ = ctrl.seed_rate(45_000, 60, t0);
        assert!(ctrl.latest_rtc_action().is_some());
        assert!(ctrl.stream().rtt_window_len() > 0);
        assert_eq!(ctrl.path_epoch(), 0);

        // Switch path USB 45 Mbps -> Relay 4 Mbps at epoch 1.
        let t_roam = t0 + Duration::from_millis(500);
        assert!(ctrl.reset_on_path_change(1, 4_000, 30, t_roam));
        assert_eq!(ctrl.path_epoch(), 1);
        assert_eq!(
            ctrl.current_action(VideoTransportMode::StreamPerFrame)
                .target_bitrate_kbps,
            4_000
        );
        assert_eq!(
            ctrl.current_action(VideoTransportMode::VelaRtc)
                .target_bitrate_kbps,
            4_000
        );
        assert!(ctrl.latest_rtc_action().is_none());
        assert_eq!(ctrl.stream().rtt_window_len(), 0);
        assert_eq!(ctrl.stream().ewma_rtt_ms(), 0.0);
        assert!(ctrl.stream().measured_ceiling_kbps().is_none());
        assert!(ctrl.stream().in_startup_ramp());
        assert_eq!(ctrl.gcc().rtt_window_len(), 0);
        assert!(ctrl.gcc().in_startup());

        // Duplicate/stale epoch reset is ignored.
        assert!(!ctrl.reset_on_path_change(1, 45_000, 60, t_roam));
        assert!(!ctrl.reset_on_path_change(0, 45_000, 60, t_roam));
        assert_eq!(
            ctrl.current_action(VideoTransportMode::StreamPerFrame)
                .target_bitrate_kbps,
            4_000
        );

        // Stale epoch 0 stream sample claiming 45 Mbps capacity MUST be ignored.
        let stale_stream = ctrl.on_stream_sample_for_epoch(
            0,
            VideoTransportMode::StreamPerFrame,
            t_roam + Duration::from_millis(250),
            TransportStatsSample {
                rtt: Duration::from_millis(1),
                sent_packets_delta: 500,
                cwnd_bytes: 512 * 1024,
                actual_send_kbps: Some(45_000),
                ..Default::default()
            },
            false,
        );
        assert_eq!(stale_stream.target_bitrate_kbps, 4_000);

        // Stale epoch 0 RTC feedback MUST be ignored.
        let stale_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 1000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let stale_rtc = ctrl.on_rtc_feedback_for_epoch(
            0,
            &stale_fb,
            t_roam + Duration::from_millis(250),
            Duration::from_millis(2),
            45_000,
            Some(45_000),
            None,
            0.0,
            0.0,
        );
        assert_eq!(stale_rtc.target_bitrate_kbps, 4_000);
        assert!(ctrl.latest_rtc_action().is_none());

        // Single RTT jitter spike on the same PathIdentity is NOT a roam event.
        let id = PathIdentity {
            kind: TransportPathKind::WanDirect,
            is_usb_bridge: false,
            is_p2p: true,
            is_direct_ip: true,
            opaque_key: 0xdead_beef,
        };
        assert!(!id.is_path_switch_from(id));
    }

    #[test]
    fn fec_and_audio_reserve_keep_5mbps_link_within_wire_budget() {
        let mut ctrl = UnifiedRateController::new(5_000, 50_000, 60);
        let t0 = Instant::now();
        let fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 10_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.03),
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let fec_ratio = 0.20;
        let act = ctrl.on_rtc_feedback(
            &fb,
            t0,
            Duration::from_millis(100),
            5_000,
            Some(5_000),
            fec_ratio,
            0.03,
        );
        let total_wire = (f64::from(act.target_bitrate_kbps) * (1.0 + fec_ratio)).round() as u32
            + STARTUP_AUDIO_RESERVE_KBPS;
        assert!(
            total_wire <= 5_005,
            "media={}k + fec(20%) + audio(96k) = {}k exceeded 5 Mbps wire budget",
            act.target_bitrate_kbps,
            total_wire
        );
    }

    #[test]
    fn audio_bitrate_deducts_cleanly_across_full_target_range_for_muted_opus_and_pcm16() {
        let t0 = Instant::now();
        let make_clean_fb = |seq: u32| VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq,
            echo_send_ts_us: seq * 10_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: seq,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };

        // Default is 96 kbps (Opus).
        let mut ctrl = UnifiedRateController::new(12_000, 50_000, 60);
        assert_eq!(ctrl.audio_bitrate_kbps(), STARTUP_AUDIO_RESERVE_KBPS);
        let act_opus_12m = ctrl.on_rtc_feedback(
            &make_clean_fb(1),
            t0,
            Duration::from_millis(35),
            12_000,
            Some(12_000),
            0.0,
            0.0,
        );
        // Previously audio reserve was ONLY applied in 4..=8 Mbps with FEC > 0; now it applies at 12 Mbps too!
        assert_eq!(act_opus_12m.target_bitrate_kbps, 12_000 - 96);

        // PCM16 (1650 kbps) deducts across both low (3.8 Mbps) and high (12 Mbps) targets.
        ctrl.set_audio_bitrate_kbps(1_650);
        assert_eq!(ctrl.audio_bitrate_kbps(), 1_650);
        let act_pcm_12m = ctrl.on_rtc_feedback(
            &make_clean_fb(2),
            t0 + Duration::from_millis(50),
            Duration::from_millis(35),
            12_000,
            Some(12_000),
            0.0,
            0.0,
        );
        assert_eq!(act_pcm_12m.target_bitrate_kbps, 12_000 - 1_650);

        let mut low_ctrl = UnifiedRateController::new(3_800, 50_000, 60);
        low_ctrl.set_audio_bitrate_kbps(1_650);
        let act_pcm_low = low_ctrl.on_rtc_feedback(
            &make_clean_fb(1),
            t0,
            Duration::from_millis(35),
            3_800,
            Some(3_800),
            0.0,
            0.0,
        );
        assert_eq!(act_pcm_low.target_bitrate_kbps, 3_800 - 1_650);

        // Muted (0 kbps) applies zero deduction.
        low_ctrl.set_audio_bitrate_kbps(0);
        let act_muted = low_ctrl.on_rtc_feedback(
            &make_clean_fb(2),
            t0 + Duration::from_millis(50),
            Duration::from_millis(35),
            3_800,
            Some(3_800),
            0.0,
            0.0,
        );
        assert_eq!(act_muted.target_bitrate_kbps, 3_800);
    }

    #[test]
    fn partition_rtc_media_budget_avoids_discontinuous_cliff_across_enc_gain_103() {
        let mut ctrl = UnifiedRateController::new(4_197, 50_000, 60);
        ctrl.set_audio_bitrate_kbps(128);
        let t0 = Instant::now();
        // Enter Cruise at ~4_197 kbps wire budget.
        let loss_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 0,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.15),
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let _ = ctrl.step_rtc_gcc_with_causal_loss(
            &loss_fb,
            t0,
            Duration::from_millis(28),
            6_000,
            Some(4_465),
            None,
            None,
        );
        let clean_fb = VideoFeedbackDatagram {
            loss_rate_q16: 0,
            feedback_seq: 2,
            ..loss_fb
        };
        let gcc_cruise = ctrl.step_rtc_gcc_with_causal_loss(
            &clean_fb,
            t0 + Duration::from_millis(500),
            Duration::from_millis(28),
            3_500,
            Some(3_500),
            None,
            None,
        );
        assert_eq!(ctrl.gcc().phase(), BbrPhase::Cruise);

        let at_103 = ctrl
            .partition_rtc_media_budget(gcc_cruise, 0.0, 0.0, 0, 1.03)
            .target_bitrate_kbps;
        let at_104 = ctrl
            .partition_rtc_media_budget(gcc_cruise, 0.0, 0.0, 0, 1.04)
            .target_bitrate_kbps;
        let jump_pct = (at_103.abs_diff(at_104) as f64 / f64::from(at_103)) * 100.0;
        assert!(
            jump_pct < 6.0,
            "crossing enc_gain 1.03 -> 1.04 must stay smooth (< 6%), got {at_103}k -> {at_104}k ({jump_pct:.1}%)"
        );

        // Sustained 1.35x hardware MFT overshoot still receives full 0.91/(1.045 * 1.35) guard.
        let at_135 = ctrl
            .partition_rtc_media_budget(gcc_cruise, 0.0, 0.0, 0, 1.35)
            .target_bitrate_kbps;
        let pacer_wire = f64::from(gcc_cruise.target_bitrate_kbps - 128);
        let expected_135 = ((pacer_wire * 0.91) / (1.045 * 1.35)).round() as u32;
        assert_eq!(
            at_135, expected_135,
            "sustained 1.35x overshoot must keep full strict wire byte conservation"
        );
    }

    #[test]
    fn bpp_drs_4k_inserts_2560_rung_steps_3840_2560_1920_and_recovers() {
        let mut t = Instant::now();
        let mut drs = BppDrsController::new_smooth_motion(3840, 2160, 60);
        let smooth_edges: Vec<(u32, u32)> =
            drs.rungs.iter().map(|r| (r.max_long_edge, r.fps)).collect();
        assert_eq!(
            smooth_edges,
            vec![
                (3840, 60),
                (2560, 60),
                (1920, 60),
                (1600, 60),
                (1280, 60),
                (1280, 30),
            ],
            "4K SmoothMotion must insert 2560p60 ahead of [1920, 1600, 1280]"
        );

        // 1) 8.5–15 Mbps (e.g. 10.5 Mbps cellular HDR10 @ ~9.1–10 Mbps media): 3840 -> 2560@60.
        let a0 = drs.update(10_000, false, t);
        assert_eq!((a0.max_long_edge, a0.target_fps), (3840, 60));
        t += Duration::from_secs(4);
        let a1 = drs.update(10_000, false, t);
        assert_eq!(
            (a1.max_long_edge, a1.target_fps),
            (2560, 60),
            "4K@60 at 10 Mbps must step to 2560x1440@60 (not skip straight to 1920)"
        );
        // Holding at 8.5 Mbps stays solidly at 2560@60 (>= 35 mBPP).
        t += Duration::from_secs(5);
        let a_hold = drs.update(8_500, false, t);
        assert_eq!((a_hold.max_long_edge, a_hold.target_fps), (2560, 60));

        // 2) Below 7.7 Mbps (e.g. 7.0 Mbps -> 31 mBPP at 2560@60): steps cleanly 2560 -> 1920@60.
        let _ = drs.update(7_000, false, t);
        t += Duration::from_secs(4);
        let a2 = drs.update(7_000, false, t);
        assert_eq!(
            (a2.max_long_edge, a2.target_fps),
            (1920, 60),
            "below 7.7 Mbps must step 2560 -> 1920@60"
        );

        // 3) Recovery at 15 Mbps (>= 52 mBPP for 2560@60, < 52 mBPP for 3840@60):
        //    steps 1920 -> 2560 after 15s hold and stays at 2560 without overshooting to 3840.
        let _ = drs.update(15_000, false, t);
        t += Duration::from_secs(15);
        let r1 = drs.update(15_000, false, t);
        assert_eq!((r1.max_long_edge, r1.target_fps), (2560, 60));
        t += Duration::from_secs(20);
        let r1_hold = drs.update(15_000, false, t);
        assert_eq!((r1_hold.max_long_edge, r1_hold.target_fps), (2560, 60));

        // 4) Recovery at 26.5 Mbps (>= 52 mBPP for 3840@60): steps 2560 -> 3840 after 15s hold.
        let _ = drs.update(26_500, false, t);
        t += Duration::from_secs(15);
        let r2 = drs.update(26_500, false, t);
        assert_eq!((r2.max_long_edge, r2.target_fps), (3840, 60));

        // 5) Sharpness priority on 4K also inserts 2560 right after native FPS tiers.
        let sharp = BppDrsController::new(3840, 2160, 60);
        let sharp_edges: Vec<(u32, u32)> = sharp
            .rungs
            .iter()
            .map(|r| (r.max_long_edge, r.fps))
            .collect();
        assert_eq!(
            sharp_edges,
            vec![
                (3840, 60),
                (3840, 30),
                (2560, 30),
                (1920, 30),
                (1600, 30),
                (1280, 30),
            ],
            "4K Sharpness must insert 2560p30 ahead of [1920, 1600, 1280]"
        );
    }

    #[test]
    fn bpp_drs_2600x1200_does_not_insert_2560_rung() {
        let smooth = BppDrsController::new_smooth_motion(2600, 1200, 60);
        let smooth_edges: Vec<(u32, u32)> = smooth
            .rungs
            .iter()
            .map(|r| (r.max_long_edge, r.fps))
            .collect();
        assert_eq!(
            smooth_edges,
            vec![(2600, 60), (1920, 60), (1600, 60), (1280, 60), (1280, 30)],
            "2600x1200 SmoothMotion must NOT insert 2560 rung (preserves E12/E21d/E21f)"
        );

        let sharp = BppDrsController::new(2600, 1200, 60);
        let sharp_edges: Vec<(u32, u32)> = sharp
            .rungs
            .iter()
            .map(|r| (r.max_long_edge, r.fps))
            .collect();
        assert_eq!(
            sharp_edges,
            vec![(2600, 60), (2600, 30), (1920, 30), (1600, 30), (1280, 30)],
            "2600x1200 Sharpness must NOT insert 2560 rung"
        );
    }

    #[test]
    fn bpp_drs_sync_external_long_edge_aligns_rung_and_resets_pending_timers() {
        let mut t = Instant::now();
        let mut drs = BppDrsController::new_smooth_motion(3840, 2160, 60);

        // Start a pending downscale timer at 3840@60 (3s < 4s hold), then externally sync to 2560.
        let _ = drs.update(10_000, false, t);
        t += Duration::from_secs(3);
        let _ = drs.update(10_000, false, t);
        assert!(drs.downscale_since.is_some());

        drs.sync_external_long_edge(2560);
        assert_eq!(drs.current_advice(10_000).max_long_edge, 2560);
        assert_eq!(drs.downscale_since, None);
        assert_eq!(drs.upscale_since, None);

        // Even if bitrate drops right after external sync, a 1s tick must NOT inherit the old 3s
        // timer to prematurely downscale to 1920.
        let _ = drs.update(6_500, false, t);
        t += Duration::from_secs(1);
        assert_eq!(drs.update(6_500, false, t).max_long_edge, 2560);

        // External sync to 1920 clears the new pending downscale timer, then verify upscale timer reset.
        drs.sync_external_long_edge(1920);
        assert_eq!(drs.current_advice(15_000).max_long_edge, 1920);
        assert_eq!(drs.downscale_since, None);

        let _ = drs.update(15_000, false, t);
        t += Duration::from_secs(14); // 1s short of 15s SmoothMotion upscale hold
        let _ = drs.update(15_000, false, t);
        assert!(drs.upscale_since.is_some());

        // External sync back to 2560 clears the pending upscale timer so a 2s tick at 28 Mbps
        // does not prematurely jump to 3840.
        drs.sync_external_long_edge(2560);
        assert_eq!(drs.current_advice(28_000).max_long_edge, 2560);
        assert_eq!(drs.upscale_since, None);
        let _ = drs.update(28_000, false, t);
        t += Duration::from_secs(2);
        assert_eq!(drs.update(28_000, false, t).max_long_edge, 2560);

        // External sync to native 3840 (and clamped >3840) returns to rung 0 cleanly.
        drs.sync_external_long_edge(3840);
        assert_eq!(drs.current_advice(28_000).max_long_edge, 3840);
        drs.sync_external_long_edge(4096);
        assert_eq!(drs.current_advice(28_000).max_long_edge, 3840);

        // 4K@120 external sync to 2560 -> 3840 preserves 60fps tier rather than overshooting to 120fps.
        let mut drs120 = BppDrsController::new_smooth_motion(3840, 2160, 120);
        drs120.sync_external_long_edge(2560);
        assert_eq!(
            (
                drs120.current_advice(26_000).max_long_edge,
                drs120.current_advice(26_000).target_fps
            ),
            (2560, 60)
        );
        drs120.sync_external_long_edge(3840);
        assert_eq!(
            (
                drs120.current_advice(26_000).max_long_edge,
                drs120.current_advice(26_000).target_fps
            ),
            (3840, 60)
        );
    }
}
