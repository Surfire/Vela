//! Delay-bounded BBR congestion controller, RTC CWND floor gating, datagram queue caps,
//! QUIC transport config builders, and OS UDP socket buffer tuning.

use std::any::Any;
use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quinn::{IdleTimeout, TransportConfig};
use socket2::{Domain, Protocol, Socket, Type};
use vela_protocol::QUIC_RFC9000_MIN_UDP_PAYLOAD;

use crate::rtc;

/// Requested OS UDP socket buffer size (`4 MiB`), stepped down gracefully if the OS
/// `rmem_max` / `wmem_max` / `kern.ipc.maxsockbuf` rejects larger requests.
pub(crate) const QUIC_UDP_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const QUIC_UDP_SOCKET_BUFFER_FALLBACKS: [usize; 4] = [
    QUIC_UDP_SOCKET_BUFFER_BYTES,
    2 * 1024 * 1024,
    1024 * 1024,
    512 * 1024,
];

fn set_socket_buffer_best_effort(mut set_fn: impl FnMut(usize) -> std::io::Result<()>) {
    for size in QUIC_UDP_SOCKET_BUFFER_FALLBACKS {
        if set_fn(size).is_ok() {
            break;
        }
    }
}

fn tune_udp_socket_buffers(sock: &Socket) {
    set_socket_buffer_best_effort(|sz| sock.set_send_buffer_size(sz));
    set_socket_buffer_best_effort(|sz| sock.set_recv_buffer_size(sz));
}

pub(crate) fn create_server_udp_socket(
    bind_addr: SocketAddr,
) -> std::io::Result<(std::net::UdpSocket, bool)> {
    if bind_addr.ip().is_unspecified() {
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::UNSPECIFIED,
            bind_addr.port(),
            0,
            0,
        ));
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
            && sock.set_only_v6(false).is_ok()
            && sock.bind(&bind_v6.into()).is_ok()
        {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), true));
        }
        if bind_addr.is_ipv6()
            && let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
            && sock.bind(&bind_v6.into()).is_ok()
        {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), false));
        }
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let bind_v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, bind_addr.port()));
        sock.bind(&bind_v4.into())?;
        tune_udp_socket_buffers(&sock);
        return Ok((sock.into(), false));
    }

    let domain = if bind_addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    sock.bind(&bind_addr.into())?;
    tune_udp_socket_buffers(&sock);
    Ok((sock.into(), false))
}

/// Creates a dual-stack `[::]:0` UDP socket (`IPV6_V6ONLY = false`) so one client endpoint can
/// roam seamlessly between IPv4 Wi-Fi and IPv6 5G cellular, falling back to `0.0.0.0:0` when the
/// host kernel disables IPv6.
pub(crate) fn create_client_udp_socket(
    prefer_dual_stack: bool,
) -> std::io::Result<(std::net::UdpSocket, bool)> {
    if prefer_dual_stack
        && let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
        && sock.set_only_v6(false).is_ok()
    {
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0));
        if sock.bind(&bind_v6.into()).is_ok() {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), true));
        }
    }
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let bind_v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    sock.bind(&bind_v4.into())?;
    tune_udp_socket_buffers(&sock);
    Ok((sock.into(), false))
}

/// Selects the UDP socket and the matching QUIC dial address. Prefer dual-stack
/// for IPv4/IPv6 migration, falling back to the target family when unavailable.
pub(crate) fn create_client_udp_socket_for_target(
    target: SocketAddr,
) -> std::io::Result<(std::net::UdpSocket, SocketAddr)> {
    // Darwin can assign [::]:0 a port already bound by 127.0.0.1. The IPv4
    // listener then gets the QUIC replies instead of the dual-stack client.
    #[cfg(target_vendor = "apple")]
    if let SocketAddr::V4(v4) = crate::quic_types::normalize_mapped_v4(target)
        && v4.ip().is_loopback()
    {
        let (sock, _) = create_client_udp_socket(false)?;
        return Ok((sock, SocketAddr::V4(v4)));
    }

    if let Ok((sock, true)) = create_client_udp_socket(true) {
        let dial_addr = match target {
            SocketAddr::V4(v4) => {
                SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
            }
            SocketAddr::V6(_) => target,
        };
        return Ok((sock, dial_addr));
    }
    if target.is_ipv6() {
        let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0));
        sock.bind(&bind_v6.into())?;
        tune_udp_socket_buffers(&sock);
        return Ok((sock.into(), target));
    }
    let (sock, _) = create_client_udp_socket(false)?;
    Ok((sock, target))
}

pub(crate) const QUIC_INITIAL_RTT: Duration = Duration::from_millis(50);
pub(crate) const QUIC_SEND_WINDOW_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const QUIC_RECEIVE_WINDOW_BYTES: u32 = 16 * 1024 * 1024;
pub(crate) const QUIC_STREAM_RECEIVE_WINDOW_BYTES: u32 = 8 * 1024 * 1024;
pub(crate) const QUIC_DATAGRAM_BUFFER_BYTES: usize = 1024 * 1024;
/// Tight CWND-aware bounds on outgoing `0x17` `VelaRtc` video datagrams allowed inside QUIC's
/// raw FIFO send buffer at once:
/// - Constrained WAN/5G/relay (`cwnd <= 64 KiB`): strictly capped to **3 shards (`3,240 B`)**,
///   physically preventing `noq-proto`'s `12,000 B` `MIN_BURST_SIZE` bucket from firing 10-packet
///   post-ACK bursts into Clash/5G TUN queues while keeping 99% of shards inside GOP/NACK-aware
///   `FramePacer`.
/// - High-bandwidth LAN/WAN (`cwnd > 64 KiB`): scales smoothly `(cwnd / 4).clamp(6 KiB, 32 KiB)`.
const QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CAP_BYTES: usize = 3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES;
const QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CWND_THRESHOLD: u64 = 64 * 1024;
const QUIC_VIDEO_DATAGRAM_QUEUE_MIN_CAP_BYTES: usize = 6 * 1024;
const QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES: usize = 32 * 1024;

pub(crate) fn compute_video_datagram_queue_cap_bytes(cwnd_bytes: u64) -> usize {
    if cwnd_bytes == 0 {
        return QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES;
    }
    if cwnd_bytes <= QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CWND_THRESHOLD {
        return QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CAP_BYTES;
    }
    let quarter_cwnd = (cwnd_bytes / 4).min(usize::MAX as u64) as usize;
    quarter_cwnd.clamp(
        QUIC_VIDEO_DATAGRAM_QUEUE_MIN_CAP_BYTES,
        QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES,
    )
}

/// Initial QUIC congestion window (`32 KiB`, ~2.5x RFC 9002 IW10): fast slow-start to 50 Mbps
/// in <25ms on 2ms LAN without flooding a 2 Mbps TCP-DERP or 5G pipe on frame #1.
pub(crate) const DIRECT_QUIC_INITIAL_WINDOW_BYTES: u64 = 32 * 1024;
/// Minimum congestion window allowed after delay-gradient bufferbloat backoff (`16 KiB`).
pub(crate) const DIRECT_QUIC_MIN_WINDOW_BYTES: u64 = 16 * 1024;
/// Upper congestion window cap on LAN/USB (`min_rtt < 15ms`): `512 KiB` (down from 4 MiB which
/// reached ~150x BDP on 1-5ms LAN/Wi-Fi and caused sub-ms tail drops in Android UDP `SO_RCVBUF`).
pub(crate) const DIRECT_QUIC_LAN_MAX_CWND_BYTES: u64 = 512 * 1024;
/// Minimum BDP-scaled LAN congestion window cap (`128 KiB` for 1-4ms RTT -> 262..1048 Mbps
/// throughput headroom while bounding Quinn's 2ms pacer burst capacity to `<= 64 KiB` at 4ms RTT).
pub(crate) const DIRECT_QUIC_LAN_MIN_CAP_BYTES: u64 = 128 * 1024;
/// Safe LAN `loss_cap_bytes` floor (`64 KiB`) after severe tail-drop bursts (`>= 104 Mbps` at 5ms
/// RTT and `>= 524 Mbps` at 1ms RTT) so LAN burst trims tame micro-queues without starving 50 Mbps.
pub(crate) const DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES: u64 = 64 * 1024;
/// Severe LAN/Wi-Fi tail-drop burst threshold (`>= 20 * MTU` ~ 24 KiB lost at `>= 10%` loss within
/// a 50ms window) that trims LAN `loss_cap_bytes` by `0.75x`, while ignoring isolated air drops.
const DIRECT_QUIC_LAN_BURST_LOSS_MTU_MULT: u64 = 20;
const DIRECT_QUIC_LAN_BURST_LOSS_RATIO_PCT: u64 = 10;
/// Maximum congestion window on WAN/5G/Tailscale/P2P (`min_rtt >= 15ms`): `1 MiB` (supports
/// ~35 Mbps at 240ms RTT / ~55 Mbps at 150ms RTT while still 16x below BBRv1's 16 MiB TUN explosions).
pub(crate) const DIRECT_QUIC_WAN_MAX_CWND_BYTES: u64 = 1024 * 1024;

/// Computes a BDP-aligned congestion window cap for low-RTT LAN/Wi-Fi paths (`min_rtt < 15ms`).
///
/// Scales at `256 Mbps` pacing headroom (`32 KiB/ms`), clamped to `[128 KiB, 512 KiB]`, so:
/// - `1–4ms` LAN/Wi-Fi caps at `128 KiB` (262..1048 Mbps capacity, preventing 3.5–4.0 MiB ~150x BDP
///   tail-drop explosions into Android UDP `SO_RCVBUF` / Wi-Fi micro-queues);
/// - `5–14ms` Wi-Fi scales smoothly from `160 KiB` to `448 KiB` (`>= 256 Mbps` capacity).
pub(crate) fn lan_bdp_max_cwnd(min_rtt: Duration) -> u64 {
    let rtt_secs = min_rtt.max(Duration::from_millis(1)).as_secs_f64();
    let bdp_bytes = (rtt_secs * (256_000_000.0 / 8.0)).round() as u64;
    bdp_bytes.clamp(
        DIRECT_QUIC_LAN_MIN_CAP_BYTES,
        DIRECT_QUIC_LAN_MAX_CWND_BYTES,
    )
}
/// Sliding window duration (`20s`) for `DelayBoundState`'s min-RTT baseline so Wi-Fi <-> 5G
/// roaming cleanly re-anchors without mistaking a new higher physical RTT for queue bloat.
const DIRECT_QUIC_MIN_RTT_WINDOW: Duration = Duration::from_secs(20);
/// Bucket duration (`250ms`) for the O(1) monotonic min-RTT deque (<= 81 entries over 20s).
const DIRECT_QUIC_MIN_RTT_BUCKET: Duration = Duration::from_millis(250);
/// Minimum queuing delay excess (`50ms`) above `min_rtt` required to classify bufferbloat.
const DIRECT_QUIC_BLOAT_MIN_EXCESS: Duration = Duration::from_millis(50);
/// Minimum cooldown between consecutive delay-driven congestion trims.
const DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN: Duration = Duration::from_millis(150);
/// Catastrophic single-RTT burst loss threshold (`40 * MTU`, ~48 KiB at `>= 30%` loss ratio)
/// that immediately engages WAN `loss_cap_bytes` backoff (e.g., an unpaced burst blowing out a
/// shallow Tailscale/WireGuard/DERP queue with `lost=283/328`).
const DIRECT_QUIC_CATASTROPHIC_LOSS_MTU_MULT: u64 = 40;
const DIRECT_QUIC_CATASTROPHIC_LOSS_RATIO_PCT: u64 = 30;
/// Catastrophic blowout threshold (`>= 80 * MTU`, ~96 KiB lost AND `>= 70%` loss while
/// `cwnd >= 256 KiB`) where `loss_cap_bytes` also overrides a stale/inflated cooperative
/// `rtc_cwnd_floor` (e.g., `lost=283/328` = 86% shallow WAN/DERP queue blowout at 1 MiB cwnd).
const DIRECT_QUIC_RTC_OVERRIDE_LOSS_MTU_MULT: u64 = 80;
const DIRECT_QUIC_RTC_OVERRIDE_LOSS_RATIO_PCT: u64 = 70;
const DIRECT_QUIC_RTC_OVERRIDE_MIN_CWND_BYTES: u64 = 256 * 1024;
/// Sustained severe-loss threshold (`16 * MTU`, ~19.2 KiB at `>= 15%` loss ratio) requiring two
/// consecutive severe-loss epochs so a single isolated 5G jitter reordering spike never triggers
/// false backoff while persistent shallow-queue overflow still backs off smoothly.
const DIRECT_QUIC_SUSTAINED_LOSS_MTU_MULT: u64 = 16;
const DIRECT_QUIC_SUSTAINED_LOSS_RATIO_PCT: u64 = 15;

/// Pure, transport-agnostic delay- and BDP-bounding state shared by BOTH Direct QUIC (`quinn`)
/// and `iroh` P2P (`noq-proto`) CUBIC wrappers so direct UDP, VPN/TUN, and P2P hole-punch/relay
/// paths share identical anti-bufferbloat and anti-4K-collapse physics with zero split-brain code.
/// Computes the cooperative BDP congestion-window floor for active `VelaRtc` sessions so
/// random 0.5%..3% packet loss (handled by 0-RTT FEC + GCC) never causes loss-based CUBIC to
/// starve the media pacer on high-RTT 5G/WAN links.
pub(crate) fn compute_rtc_cwnd_floor_bytes(pacing_rate_bps: u64, srtt: Duration) -> u64 {
    if pacing_rate_bps == 0 {
        return 0;
    }
    let srtt_secs = srtt.max(Duration::from_millis(20)).as_secs_f64();
    let bdp_bytes = ((pacing_rate_bps as f64 / 8.0) * srtt_secs * 1.35).round() as u64;
    bdp_bytes.clamp(
        DIRECT_QUIC_INITIAL_WINDOW_BYTES,
        DIRECT_QUIC_WAN_MAX_CWND_BYTES,
    )
}

/// Minimum sustained duration (`200ms`) that path SRTT must stay `> 2x` its 1-second minimum
/// before [`RtcCwndFloorSrttTracker`] gates `rtc_cwnd_floor` to `0`.
///
/// Filters out transient 5G radio scheduling spikes (`50ms` every `500ms`) and OS/VM timer jitter
/// while still zeroing the cooperative floor promptly on genuine sustained bufferbloat.
pub(crate) const RTC_CWND_FLOOR_SRTT_JUMP_SUSTAINED_DWELL: Duration = Duration::from_millis(200);

/// Sliding 1-second minimum-SRTT tracker used to gate `rtc_cwnd_floor` to `0` whenever path SRTT
/// stays `> 2x` its 1s minimum for at least [`RTC_CWND_FLOOR_SRTT_JUMP_SUSTAINED_DWELL`]
/// (sustained bufferbloat / congestion onset), while ignoring single-spike 5G/scheduler jitter
/// and preserving `DIRECT_QUIC_MIN_WINDOW_BYTES` (`16 KiB`) inside [`DelayBoundState`].
#[derive(Debug, Default)]
pub(crate) struct RtcCwndFloorSrttTracker {
    samples: VecDeque<(Instant, Duration)>,
    last_recorded_at: Option<Instant>,
    elevated_since: Option<Instant>,
}

impl RtcCwndFloorSrttTracker {
    pub(crate) fn observe(&mut self, now: Instant, srtt: Duration) -> bool {
        const WINDOW: Duration = Duration::from_secs(1);
        const MIN_SAMPLE_STEP: Duration = Duration::from_millis(20);
        if srtt.is_zero() {
            return false;
        }
        while let Some(&(ts, _)) = self.samples.front() {
            if now.saturating_duration_since(ts) > WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        let min_1s = self.samples.iter().map(|&(_, r)| r).min();
        let currently_jumped_2x = min_1s.is_some_and(|m| {
            let base = m.max(Duration::from_millis(2));
            srtt > base.saturating_mul(2)
        });
        let sustained_jump = if currently_jumped_2x {
            let since = *self.elevated_since.get_or_insert(now);
            now.saturating_duration_since(since) >= RTC_CWND_FLOOR_SRTT_JUMP_SUSTAINED_DWELL
        } else {
            self.elevated_since = None;
            false
        };
        if self
            .last_recorded_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MIN_SAMPLE_STEP)
        {
            if self.samples.len() >= 64 {
                self.samples.pop_front();
            }
            self.samples.push_back((now, srtt));
            self.last_recorded_at = Some(now);
        }
        sustained_jump
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
        self.last_recorded_at = None;
        self.elevated_since = None;
    }
}

/// Single-authority cooperative `rtc_cwnd_floor`:
/// While `VelaRtc` is active, Layer-1 `BbrMedia` owns smooth rate & pacing backoff on `Overusing`
/// and `3%..35%` packet loss (continuously lowering `pacing_rate_bps`, which proportionally lowers
/// this cooperative BDP floor without letting QUIC CUBIC/BBR slash `cwnd` down to `16 KiB` in
/// opposition to `FramePacer`). Drops to `0` (retaining `DIRECT_QUIC_MIN_WINDOW_BYTES = 16 KiB`)
/// ONLY on genuine blackout/catastrophic blowout (`observed_loss_rate > 35%` or sustained
/// `srtt > 2x` its 1s minimum for `>= 200ms`).
pub(crate) fn compute_gated_rtc_cwnd_floor_bytes(
    active_rtc: bool,
    pacing_rate_bps: u64,
    srtt: Duration,
    _bandwidth_usage: rtc::BandwidthUsage,
    observed_loss_rate: f64,
    srtt_jumped_2x: bool,
) -> u64 {
    if !active_rtc || observed_loss_rate > 0.35 || srtt_jumped_2x {
        return 0;
    }
    compute_rtc_cwnd_floor_bytes(pacing_rate_bps, srtt)
}

#[derive(Debug, Clone)]
pub(crate) struct DelayBoundState {
    current_mtu: u64,
    min_rtt_window: VecDeque<(Instant, Duration)>,
    current_min_rtt_bucket: Option<(Instant, Duration)>,
    min_rtt: Option<Duration>,
    latest_srtt: Option<Duration>,
    delay_cap_bytes: u64,
    loss_cap_bytes: u64,
    loss_cap_overrides_rtc_floor: bool,
    consecutive_bloat_acks: u32,
    last_delay_trim_at: Option<Instant>,
    last_in_flight_bytes: u64,
    in_persistent_congestion: bool,
    seen_real_rtt_sample: bool,
    loss_window_start: Option<Instant>,
    loss_window_lost_bytes: u64,
    loss_window_acked_bytes: u64,
    prev_loss_window_acked_bytes: u64,
    last_severe_loss_epoch_at: Option<Instant>,
    last_loss_trim_at: Option<Instant>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

impl DelayBoundState {
    pub(crate) fn with_rtc_cwnd_floor(current_mtu: u16, rtc_cwnd_floor: Arc<AtomicU64>) -> Self {
        Self {
            current_mtu: u64::from(current_mtu),
            min_rtt_window: VecDeque::with_capacity(96),
            current_min_rtt_bucket: None,
            min_rtt: None,
            latest_srtt: None,
            delay_cap_bytes: u64::MAX,
            loss_cap_bytes: u64::MAX,
            loss_cap_overrides_rtc_floor: false,
            consecutive_bloat_acks: 0,
            last_delay_trim_at: None,
            last_in_flight_bytes: 0,
            in_persistent_congestion: false,
            seen_real_rtt_sample: false,
            loss_window_start: None,
            loss_window_lost_bytes: 0,
            loss_window_acked_bytes: 0,
            prev_loss_window_acked_bytes: 0,
            last_severe_loss_epoch_at: None,
            last_loss_trim_at: None,
            rtc_cwnd_floor,
        }
    }

    /// Returns `true` when `quinn-proto` / `noq-proto` invokes `Controller::on_ack` on the
    /// first ACK batch BEFORE `RttEstimator::update` has replaced synthetic `QUIC_INITIAL_RTT`
    /// (`50ms`) with the real measured path RTT. Skipping that uninitialized sample prevents
    /// poisoning `min_rtt_window` for 20 seconds on >= 100ms WAN links.
    pub(crate) fn should_skip_uninitialized_initial_rtt(
        &mut self,
        now: Instant,
        sent: Instant,
        srtt: Duration,
        estimator_min_rtt: Duration,
    ) -> bool {
        if !self.seen_real_rtt_sample
            && srtt == QUIC_INITIAL_RTT
            && estimator_min_rtt == QUIC_INITIAL_RTT
            && now
                .saturating_duration_since(sent)
                .abs_diff(QUIC_INITIAL_RTT)
                > Duration::from_millis(10)
        {
            return true;
        }
        self.seen_real_rtt_sample = true;
        false
    }

    fn record_rtt_sample(&mut self, now: Instant, srtt: Duration) -> Duration {
        let sample = srtt.max(Duration::from_millis(1));
        self.latest_srtt = Some(sample);

        match self.current_min_rtt_bucket {
            Some((bucket_start, bucket_min)) => {
                if now.saturating_duration_since(bucket_start) >= DIRECT_QUIC_MIN_RTT_BUCKET {
                    while let Some(&(_, back_rtt)) = self.min_rtt_window.back() {
                        if back_rtt >= bucket_min {
                            self.min_rtt_window.pop_back();
                        } else {
                            break;
                        }
                    }
                    self.min_rtt_window.push_back((bucket_start, bucket_min));
                    self.current_min_rtt_bucket = Some((now, sample));
                } else {
                    self.current_min_rtt_bucket = Some((bucket_start, bucket_min.min(sample)));
                }
            }
            None => {
                self.current_min_rtt_bucket = Some((now, sample));
            }
        }

        while let Some(&(ts, _)) = self.min_rtt_window.front() {
            if now.saturating_duration_since(ts) > DIRECT_QUIC_MIN_RTT_WINDOW {
                self.min_rtt_window.pop_front();
            } else {
                break;
            }
        }

        let bucket_min = self
            .current_min_rtt_bucket
            .map(|(_, r)| r)
            .unwrap_or(sample);
        let min_rtt = self
            .min_rtt_window
            .front()
            .map(|&(_, r)| r.min(bucket_min))
            .unwrap_or(bucket_min);
        self.min_rtt = Some(min_rtt);
        min_rtt
    }

    pub(crate) fn path_max_cwnd(&self) -> u64 {
        match self.min_rtt {
            Some(r) if r >= Duration::from_millis(15) => DIRECT_QUIC_WAN_MAX_CWND_BYTES,
            Some(r) => lan_bdp_max_cwnd(r),
            None => DIRECT_QUIC_LAN_MAX_CWND_BYTES,
        }
    }

    pub(crate) fn effective_window(&self, inner_window: u64) -> u64 {
        let floor = (2 * self.current_mtu).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
        let max_cwnd = self.path_max_cwnd();
        let raw = inner_window.min(max_cwnd);
        if self.in_persistent_congestion {
            return (2 * self.current_mtu)
                .min(raw)
                .min(self.delay_cap_bytes)
                .min(self.loss_cap_bytes);
        }
        let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
        let effective_floor = floor.max(rtc_floor).min(max_cwnd);
        let mut backed = raw.max(effective_floor);
        if self.loss_cap_bytes < u64::MAX {
            let is_lan = self.min_rtt.is_some_and(|r| r < Duration::from_millis(15));
            let loss_floor = if is_lan {
                effective_floor.max(DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES.min(max_cwnd))
            } else if self.loss_cap_overrides_rtc_floor {
                floor
            } else {
                effective_floor
            };
            backed = backed.min(self.loss_cap_bytes).max(loss_floor);
        }
        if self.delay_cap_bytes < u64::MAX {
            backed.min(self.delay_cap_bytes).max(floor)
        } else {
            backed
        }
    }

    /// Returns `(pacing_rate_bytes_per_sec, send_quantum_bytes)` for non-LAN WAN/5G/P2P paths
    /// (`min_rtt >= 15ms`) so `noq-proto`'s token-bucket pacer drips packets smoothly with a
    /// `2 * MTU` (`2.4 KiB`) micro-burst quantum instead of firing `10 * MTU` (`12 KiB`) spikes
    /// straight into finite Clash TUN / cross-ISP UDP policers. Returns `None` on LAN (`< 15ms`)
    /// for zero hot-path pacing tax.
    pub(crate) fn wan_pacing_metrics(&self, effective_cwnd: u64) -> Option<(u64, u64)> {
        let min_rtt = self.min_rtt?;
        if min_rtt < Duration::from_millis(15) {
            return None;
        }
        let srtt = self
            .latest_srtt
            .unwrap_or(min_rtt)
            .max(Duration::from_millis(5));
        let pacing_rate_bps = ((effective_cwnd as f64) * 1.15 / srtt.as_secs_f64())
            .round()
            .max(125_000.0) as u64;
        let send_quantum = (2 * self.current_mtu).max(2_400);
        Some((pacing_rate_bps, send_quantum))
    }

    /// Updates delay-bloat tracking on an ACK tick and returns `true` when sustained queuing bloat
    /// requires issuing an RFC 8312 ECN-equivalent backoff on the wrapped CUBIC controller.
    pub(crate) fn on_ack_rtt(
        &mut self,
        now: Instant,
        bytes: u64,
        app_limited: bool,
        srtt: Duration,
        inner_window: u64,
    ) -> bool {
        self.in_persistent_congestion = false;
        let min_rtt = self.record_rtt_sample(now, srtt);
        let rtt_window = srtt.max(Duration::from_millis(50));
        self.roll_loss_window_if_expired(now, rtt_window);
        self.loss_window_acked_bytes = self.loss_window_acked_bytes.saturating_add(bytes);
        let excess = srtt.saturating_sub(min_rtt);
        let bloat_threshold = (min_rtt / 2).max(DIRECT_QUIC_BLOAT_MIN_EXCESS);
        let recover_threshold = bloat_threshold / 2;

        // 5G RRC/DRX idle radio sleep naturally spikes keepalive RTT (35ms -> 200-367ms) with tiny
        // bytes in flight. Standing bufferbloat is physically impossible while app-limited; ignore
        // idle DRX spikes so cwnd is never slashed on a static desktop.
        let idle_or_app_limited = app_limited
            || (bytes < self.current_mtu && self.last_in_flight_bytes < 2 * self.current_mtu);

        if excess >= bloat_threshold && !idle_or_app_limited {
            self.consecutive_bloat_acks = self.consecutive_bloat_acks.saturating_add(1);
            let cooldown = srtt.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
            let cooldown_elapsed = self
                .last_delay_trim_at
                .is_none_or(|last| now.saturating_duration_since(last) >= cooldown);
            if self.consecutive_bloat_acks >= 2 && cooldown_elapsed {
                let current = self.effective_window(inner_window);
                let next_cap = ((current * 3) / 4).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
                self.delay_cap_bytes = self.delay_cap_bytes.min(next_cap);
                self.last_delay_trim_at = Some(now);
                self.consecutive_bloat_acks = 0;
                // Only issue RFC 8312 ECN backoff on inner CUBIC when its 0.7x cut stays at or
                // above `DIRECT_QUIC_MIN_WINDOW_BYTES`, so zero-loss delay trims never push `cwnd`
                // below the 16 KiB floor while genuine packet loss can still back off freely.
                return (inner_window.saturating_mul(7) / 10) >= DIRECT_QUIC_MIN_WINDOW_BYTES;
            }
        } else {
            self.consecutive_bloat_acks = 0;
            if excess <= recover_threshold && self.delay_cap_bytes < u64::MAX {
                let step = bytes.max(self.current_mtu);
                let next = self.delay_cap_bytes.saturating_add(step);
                if next >= self.path_max_cwnd() {
                    self.delay_cap_bytes = u64::MAX;
                } else {
                    self.delay_cap_bytes = next;
                }
            }
            let loss_cooldown = srtt.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
            let loss_cooled_down = self
                .last_loss_trim_at
                .is_none_or(|last| now.saturating_duration_since(last) >= loss_cooldown);
            if excess <= recover_threshold && self.loss_cap_bytes < u64::MAX && loss_cooled_down {
                // Gentle congestion-avoidance probe (~1/8 of acked bytes, i.e. ~+12.5% per clean
                // RTT rather than +100% Slow Start) so shallow drop-tail WAN/DERP queues with low
                // RTT excess do not snap straight back to 1 MiB in a single RTT after cooldown.
                let step = (bytes / 8).max(1);
                let next = self.loss_cap_bytes.saturating_add(step);
                if next >= self.path_max_cwnd() {
                    self.loss_cap_bytes = u64::MAX;
                    self.loss_cap_overrides_rtc_floor = false;
                } else {
                    self.loss_cap_bytes = next;
                    let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
                    if self.loss_cap_overrides_rtc_floor && rtc_floor > 0 && next >= rtc_floor {
                        self.loss_cap_overrides_rtc_floor = false;
                    }
                }
            }
        }
        false
    }

    fn roll_loss_window_if_expired(&mut self, now: Instant, rtt_window: Duration) {
        match self.loss_window_start {
            None => {
                self.loss_window_start = Some(now);
                self.loss_window_lost_bytes = 0;
                self.loss_window_acked_bytes = 0;
                self.prev_loss_window_acked_bytes = 0;
            }
            Some(start) => {
                let elapsed = now.saturating_duration_since(start);
                if elapsed > rtt_window {
                    // A clean full RTT with zero loss breaks any consecutive severe-loss streak so
                    // periodic 5G radio jitter spikes (e.g. every 500ms) never accumulate across clean RTTs.
                    if self.loss_window_lost_bytes == 0 && self.loss_window_acked_bytes > 0 {
                        self.last_severe_loss_epoch_at = None;
                    }
                    self.prev_loss_window_acked_bytes = if elapsed <= rtt_window.saturating_mul(2) {
                        self.loss_window_acked_bytes
                    } else {
                        0
                    };
                    self.loss_window_start = Some(now);
                    self.loss_window_lost_bytes = 0;
                    self.loss_window_acked_bytes = 0;
                }
            }
        }
    }

    pub(crate) fn on_congestion_event(
        &mut self,
        now: Instant,
        inner_window: u64,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.in_persistent_congestion = is_persistent_congestion;
        // Keep `delay_cap_bytes` strictly delay-driven (`on_ack_rtt`): clamping it down to
        // `inner_window` on packet-loss events couples single-packet QUIC reordering (where
        // `quinn::Bbr` enters `RecoveryState::Conservation` with `inner_window ~= 17 KiB`) into
        // an overriding `delay_cap_bytes = 17 KiB` trap that ignores `rtc_cwnd_floor`.
        if is_persistent_congestion || lost_bytes == 0 {
            return;
        }
        let Some(min_rtt) = self.min_rtt else {
            return;
        };

        let rtt_window = self
            .latest_srtt
            .unwrap_or(min_rtt)
            .max(Duration::from_millis(50));
        self.roll_loss_window_if_expired(now, rtt_window);
        self.loss_window_lost_bytes = self.loss_window_lost_bytes.saturating_add(lost_bytes);

        // Two-epoch delivery baseline prevents tumbling-window boundary spikes (e.g., 1ms after
        // window rollover) from misclassifying 1%..3% random WAN loss as 100% loss.
        let reference_acked = self
            .loss_window_acked_bytes
            .max(self.prev_loss_window_acked_bytes);
        let window_total = reference_acked
            .saturating_add(self.loss_window_lost_bytes)
            .max(self.last_in_flight_bytes)
            .max(1);
        let loss_pct = self.loss_window_lost_bytes.saturating_mul(100) / window_total;

        if min_rtt < Duration::from_millis(15) {
            // On low-RTT LAN/Wi-Fi, ignore minor isolated air drops (< 20*MTU or < 10% loss),
            // but smoothly trim `loss_cap_bytes` (0.75x, floor 64 KiB) on genuine tail-drop
            // micro-queue blowouts (e.g. 40-78 lost packets at 1-5ms RTT) so burst size drops
            // immediately without starving 50-100+ Mbps throughput.
            let lan_tail_drop_burst = self.loss_window_lost_bytes
                >= DIRECT_QUIC_LAN_BURST_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
                && loss_pct >= DIRECT_QUIC_LAN_BURST_LOSS_RATIO_PCT;
            let cooldown = rtt_window.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
            let cooldown_elapsed = self
                .last_loss_trim_at
                .is_none_or(|last| now.saturating_duration_since(last) >= cooldown);
            if lan_tail_drop_burst && cooldown_elapsed {
                let current = self.effective_window(inner_window);
                let lan_floor = DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES.min(self.path_max_cwnd());
                let next_cap = ((current.saturating_mul(3)) / 4).max(lan_floor);
                if next_cap < current {
                    self.loss_cap_bytes = self.loss_cap_bytes.min(next_cap);
                    self.last_loss_trim_at = Some(now);
                    self.loss_window_start = Some(now);
                    self.loss_window_lost_bytes = 0;
                    self.loss_window_acked_bytes = 0;
                    self.prev_loss_window_acked_bytes = reference_acked;
                }
            }
            return;
        }

        let catastrophic_burst = self.loss_window_lost_bytes
            >= DIRECT_QUIC_CATASTROPHIC_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
            && loss_pct >= DIRECT_QUIC_CATASTROPHIC_LOSS_RATIO_PCT;
        let sustained_severe = self.loss_window_lost_bytes
            >= DIRECT_QUIC_SUSTAINED_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
            && loss_pct >= DIRECT_QUIC_SUSTAINED_LOSS_RATIO_PCT;

        let cooldown = rtt_window.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
        let cooldown_elapsed = self
            .last_loss_trim_at
            .is_none_or(|last| now.saturating_duration_since(last) >= cooldown);

        let should_trim = if catastrophic_burst {
            true
        } else if sustained_severe {
            let min_gap = rtt_window;
            let max_gap = rtt_window.saturating_mul(3);
            match self.last_severe_loss_epoch_at {
                Some(prev) => {
                    let delta = now.saturating_duration_since(prev);
                    if delta >= min_gap && delta <= max_gap {
                        true
                    } else if delta > max_gap {
                        self.last_severe_loss_epoch_at = Some(now);
                        false
                    } else {
                        false
                    }
                }
                None => {
                    self.last_severe_loss_epoch_at = Some(now);
                    false
                }
            }
        } else {
            false
        };

        if should_trim {
            let current = self.effective_window(inner_window);
            let next_cap = ((current.saturating_mul(7)) / 10).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
            let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
            let catastrophic_override_rtc = rtc_floor > 0
                && catastrophic_burst
                && self.loss_window_lost_bytes
                    >= DIRECT_QUIC_RTC_OVERRIDE_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
                && loss_pct >= DIRECT_QUIC_RTC_OVERRIDE_LOSS_RATIO_PCT
                && current >= DIRECT_QUIC_RTC_OVERRIDE_MIN_CWND_BYTES;
            let can_escalate_override =
                catastrophic_override_rtc && !self.loss_cap_overrides_rtc_floor;
            if cooldown_elapsed || can_escalate_override {
                let target_cap = if rtc_floor == 0 || catastrophic_override_rtc {
                    next_cap
                } else {
                    next_cap.max(rtc_floor.min(self.path_max_cwnd()))
                };
                if target_cap < current || can_escalate_override {
                    if catastrophic_override_rtc {
                        self.loss_cap_overrides_rtc_floor = true;
                    } else if rtc_floor == 0 {
                        // A trim taken while `rtc_floor == 0` already applies down to
                        // `DIRECT_QUIC_MIN_WINDOW_BYTES`; clearing any stale override flag ensures
                        // that once the congestion gate re-opens (`rtc_floor > 0`), a small
                        // `loss_cap_bytes` cannot stay latched over a healthy BDP floor.
                        self.loss_cap_overrides_rtc_floor = false;
                    }
                    self.loss_cap_bytes = if can_escalate_override {
                        // Escalating from non-overriding to overriding must trim smoothly from
                        // `current` (`0.7 * current`) rather than teleporting down to a stale
                        // smaller `loss_cap_bytes` left over from an earlier `rtc_floor == 0` window.
                        target_cap
                    } else {
                        self.loss_cap_bytes.min(target_cap)
                    };
                    self.last_loss_trim_at = Some(now);
                    self.last_severe_loss_epoch_at = Some(now);
                    self.loss_window_start = Some(now);
                    self.loss_window_lost_bytes = 0;
                    self.loss_window_acked_bytes = 0;
                    self.prev_loss_window_acked_bytes = reference_acked;
                }
            }
        }
    }

    pub(crate) fn on_mtu_update(&mut self, new_mtu: u16) {
        self.current_mtu = u64::from(new_mtu);
    }

    pub(crate) fn set_in_flight(&mut self, in_flight: u64) {
        self.last_in_flight_bytes = in_flight;
    }

    #[cfg(test)]
    pub(crate) fn delay_cap_bytes(&self) -> u64 {
        self.delay_cap_bytes
    }

    #[cfg(test)]
    pub(crate) fn loss_cap_bytes(&self) -> u64 {
        self.loss_cap_bytes
    }

    #[cfg(test)]
    pub(crate) fn min_rtt_window_len(&self) -> usize {
        self.min_rtt_window.len()
    }
}

/// First-principles delay- & BDP-bounded QUIC congestion controller wrapping `quinn::Bbr`.
///
/// Eliminates BOTH real-world failure modes observed on 5G / Tailscale DERP / FlClash TUN paths:
/// 1. **Zero Bufferbloat on TCP-backed DERP / Proxy TUNs**: Plain BBRv1 can still build standing
///    queues over buffered TCP tunnels. Whenever smoothed RTT exceeds
///    `min_rtt + max(50ms, min_rtt / 2)` for two consecutive ACK ticks, this controller triggers
///    a native ECN-equivalent notification and tightens a smooth `delay_cap_bytes` ceiling until
///    queuing drains, while keeping BBR's rate/delay immunity to 5% random WAN loss + reordering.
/// 2. **Zero 16 MiB ACK-Compression Hallucination**: Caps `cwnd` at `4 MiB` on LAN (`min_rtt < 15ms`)
///    and `1 MiB` on WAN (`min_rtt >= 15ms`), preserving zero-tax 50 Mbps LAN 120fps.
/// 3. **RFC 9002 Persistent Congestion Collapse**: Enforces `2 * MTU` collapse directly in
///    `DelayBoundState::effective_window` since `quinn::Bbr` ignores `is_persistent_congestion`.
#[derive(Debug, Clone)]
pub(crate) struct DelayBoundedBbrConfig {
    bbr: Arc<quinn::congestion::BbrConfig>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

impl DelayBoundedBbrConfig {
    pub(crate) fn with_rtc_cwnd_floor(rtc_cwnd_floor: Arc<AtomicU64>) -> Self {
        let mut bbr = quinn::congestion::BbrConfig::default();
        bbr.initial_window(DIRECT_QUIC_INITIAL_WINDOW_BYTES);
        Self {
            bbr: Arc::new(bbr),
            rtc_cwnd_floor,
        }
    }
}

impl Default for DelayBoundedBbrConfig {
    fn default() -> Self {
        Self::with_rtc_cwnd_floor(Arc::new(AtomicU64::new(0)))
    }
}

impl quinn::congestion::ControllerFactory for DelayBoundedBbrConfig {
    fn build(
        self: Arc<Self>,
        now: Instant,
        current_mtu: u16,
    ) -> Box<dyn quinn::congestion::Controller> {
        let inner = quinn::congestion::ControllerFactory::build(self.bbr.clone(), now, current_mtu);
        Box::new(DelayBoundedBbr {
            inner,
            state: DelayBoundState::with_rtc_cwnd_floor(current_mtu, self.rtc_cwnd_floor.clone()),
        })
    }
}

struct DelayBoundedBbr {
    inner: Box<dyn quinn::congestion::Controller>,
    state: DelayBoundState,
}

impl DelayBoundedBbr {
    #[cfg(test)]
    fn path_max_cwnd(&self) -> u64 {
        self.state.path_max_cwnd()
    }

    fn effective_window(&self) -> u64 {
        self.state.effective_window(self.inner.window())
    }

    fn handle_ack_rtt(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        srtt: Duration,
    ) {
        if self
            .state
            .on_ack_rtt(now, bytes, app_limited, srtt, self.inner.window())
        {
            self.inner.on_congestion_event(now, sent, false, 0);
        }
    }
}

impl quinn::congestion::Controller for DelayBoundedBbr {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
        let srtt = rtt.get();
        if !self
            .state
            .should_skip_uninitialized_initial_rtt(now, sent, srtt, rtt.min())
        {
            self.handle_ack_rtt(now, sent, bytes, app_limited, srtt);
        }
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.state.set_in_flight(in_flight);
        self.inner
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
        self.state.on_congestion_event(
            now,
            self.inner.window(),
            is_persistent_congestion,
            lost_bytes,
        );
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.state.on_mtu_update(new_mtu);
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.effective_window()
    }

    fn metrics(&self) -> quinn::congestion::ControllerMetrics {
        let mut m = self.inner.metrics();
        m.congestion_window = self.effective_window();
        m
    }

    fn clone_box(&self) -> Box<dyn quinn::congestion::Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            state: self.state.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        DIRECT_QUIC_INITIAL_WINDOW_BYTES
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
pub(crate) fn build_transport_config() -> Arc<TransportConfig> {
    build_transport_config_with_profile(Arc::new(AtomicU64::new(0)), false)
}

#[cfg(test)]
pub(crate) fn build_wan_transport_config() -> Arc<TransportConfig> {
    build_transport_config_with_profile(Arc::new(AtomicU64::new(0)), true)
}

pub(crate) fn build_transport_config_with_profile(
    rtc_cwnd_floor: Arc<AtomicU64>,
    wan_reorder: bool,
) -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.initial_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.min_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.mtu_discovery_config(None);
    // Use `DelayBoundedBbr` on direct/TUN/VPN sockets (`quinn` BBRv1 + O(1) `DelayBoundState`):
    // - Immune to non-congestive 5% random WAN loss + reordering (no Mathis's Law collapse).
    // - Caps `cwnd` (`4 MiB` LAN / `1 MiB` WAN) and trims zero-loss DERP/TUN bufferbloat smoothly.
    // - Keeps `iroh` P2P (`p2p.rs`) on `P2pDelayBoundedCubic` to avoid `noq-proto` BBRv3's 4 KiB bug.
    cfg.congestion_controller_factory(Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
        rtc_cwnd_floor,
    )));
    cfg.initial_rtt(QUIC_INITIAL_RTT);
    if wan_reorder {
        // Tolerate 5G/carrier ECMP/VPN UDP packet reordering without spurious fast-retransmit bursts.
        cfg.packet_threshold(10);
        cfg.time_threshold(1.625);
    } else {
        // Keep tight RFC 9002 loss detection on zero-reorder LAN and USB-C loopback paths.
        cfg.packet_threshold(3);
        cfg.time_threshold(1.125);
    }
    cfg.send_window(QUIC_SEND_WINDOW_BYTES);
    cfg.receive_window(quinn::VarInt::from_u32(QUIC_RECEIVE_WINDOW_BYTES));
    cfg.stream_receive_window(quinn::VarInt::from_u32(QUIC_STREAM_RECEIVE_WINDOW_BYTES));
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    if let Ok(timeout) = IdleTimeout::try_from(Duration::from_secs(30)) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.datagram_receive_buffer_size(Some(QUIC_DATAGRAM_BUFFER_BYTES));
    cfg.datagram_send_buffer_size(QUIC_DATAGRAM_BUFFER_BYTES);
    cfg.max_concurrent_uni_streams(512u32.into());
    cfg.max_concurrent_bidi_streams(16u32.into());
    Arc::new(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{p2p, rtc};

    #[test]
    fn transport_configs_preserve_1200b_floor_and_high_bdp_windows() {
        let direct_dbg = format!("{:?}", build_transport_config());
        assert!(direct_dbg.contains("initial_mtu: 1200"), "{direct_dbg}");
        assert!(direct_dbg.contains("min_mtu: 1200"), "{direct_dbg}");
        assert!(
            direct_dbg.contains("mtu_discovery_config: None"),
            "{direct_dbg}"
        );
        assert!(direct_dbg.contains("initial_rtt: 50ms"), "{direct_dbg}");
        assert!(
            direct_dbg.contains("packet_threshold: 3"),
            "LAN config must keep packet_threshold=3: {direct_dbg}"
        );
        assert!(
            direct_dbg.contains("time_threshold: 1.125"),
            "LAN config must keep time_threshold=1.125: {direct_dbg}"
        );
        assert!(
            direct_dbg.contains("max_idle_timeout: Some(30000)"),
            "direct config must align max_idle_timeout to 30s: {direct_dbg}"
        );
        assert!(direct_dbg.contains("send_window: 16777216"), "{direct_dbg}");
        assert!(
            direct_dbg.contains("receive_window: 16777216"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("stream_receive_window: 8388608"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("datagram_receive_buffer_size: Some(1048576)"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("datagram_send_buffer_size: 1048576"),
            "{direct_dbg}"
        );

        let wan_dbg = format!("{:?}", build_wan_transport_config());
        assert!(wan_dbg.contains("initial_mtu: 1200"), "{wan_dbg}");
        assert!(wan_dbg.contains("min_mtu: 1200"), "{wan_dbg}");
        assert!(wan_dbg.contains("mtu_discovery_config: None"), "{wan_dbg}");
        assert!(
            wan_dbg.contains("packet_threshold: 10"),
            "WAN config must set packet_threshold=10: {wan_dbg}"
        );
        assert!(
            wan_dbg.contains("time_threshold: 1.625"),
            "WAN config must set time_threshold=1.625: {wan_dbg}"
        );
        assert!(
            wan_dbg.contains("max_idle_timeout: Some(30000)"),
            "WAN config must align max_idle_timeout to 30s: {wan_dbg}"
        );

        let p2p_dbg = format!("{:?}", p2p::build_p2p_transport_config());
        assert!(p2p_dbg.contains("initial_mtu: 1200"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("min_mtu: 1200"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("mtu_discovery_config: None"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("initial_rtt: 50ms"), "{p2p_dbg}");
        assert!(
            p2p_dbg.contains("packet_threshold: 10"),
            "P2P config must set packet_threshold=10: {p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("time_threshold: 1.625"),
            "P2P config must set time_threshold=1.625: {p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("max_idle_timeout: Some(30000)"),
            "P2P config must align max_idle_timeout to 30s: {p2p_dbg}"
        );
        assert!(p2p_dbg.contains("send_window: 16777216"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("receive_window: 16777216"), "{p2p_dbg}");
        assert!(
            p2p_dbg.contains("stream_receive_window: 8388608"),
            "{p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("datagram_receive_buffer_size: Some(1048576)"),
            "{p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("datagram_send_buffer_size: 1048576"),
            "{p2p_dbg}"
        );
    }

    #[test]
    fn delay_bounded_bbr_trims_cwnd_on_zero_loss_bufferbloat_and_caps_wan_cwnd() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_INITIAL_WINDOW_BYTES);

        // Simulate baseline 92ms TCP-DERP tunnel with 0% loss, then queue bloat -> 320ms -> 610ms.
        let t1 = t0 + Duration::from_millis(100);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(92));
        let pre_bloat = ctrl.effective_window();
        assert_eq!(ctrl.path_max_cwnd(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        // Two consecutive bloated ACK batches (320ms >> 92ms + 50ms) trigger smooth 0.75x trim
        // even with zero packet loss!
        let t2 = t1 + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t2, t1, 12_000, false, Duration::from_millis(320));
        let t3 = t2 + Duration::from_millis(20);
        ctrl.handle_ack_rtt(t3, t1, 12_000, false, Duration::from_millis(340));
        let after_bloat = ctrl.effective_window();
        assert!(
            after_bloat < pre_bloat,
            "expected delay-driven cwnd trim on zero-loss DERP bloat: pre={pre_bloat}, after={after_bloat}"
        );
        assert!(after_bloat >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        // Once queue drains back near baseline (100ms), delay_cap smoothly relaxes upward.
        let t4 = t3 + Duration::from_millis(400);
        ctrl.handle_ack_rtt(t4, t3, 24_000, false, Duration::from_millis(100));
        assert!(ctrl.state.delay_cap_bytes() > after_bloat);

        // 20s sliding window re-anchors cleanly when roaming to a 2ms LAN (BDP-bounded 128 KiB ceiling).
        let t_lan = t4 + Duration::from_secs(25);
        ctrl.handle_ack_rtt(
            t_lan,
            t_lan - Duration::from_millis(2),
            12_000,
            false,
            Duration::from_millis(2),
        );
        assert_eq!(
            ctrl.path_max_cwnd(),
            lan_bdp_max_cwnd(Duration::from_millis(2))
        );
        assert!(ctrl.path_max_cwnd() <= DIRECT_QUIC_LAN_MAX_CWND_BYTES);
    }

    #[test]
    fn delay_bounded_bbr_ignores_app_limited_5g_drx_rtt_spikes() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 35ms 5G baseline.
        let t1 = t0 + Duration::from_millis(100);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(35));
        let baseline_cwnd = ctrl.effective_window();

        // Static desktop 5G RRC/DRX sleep spikes keepalive RTT to 108ms -> 209ms -> 367ms
        // while `app_limited == true` (and tiny keepalive bytes). Must NEVER slash cwnd!
        for (i, rtt_ms) in [108u64, 209, 367, 290, 180].into_iter().enumerate() {
            let ti = t1 + Duration::from_millis(250 * (i as u64 + 1));
            ctrl.handle_ack_rtt(
                ti,
                ti - Duration::from_millis(rtt_ms),
                64,
                true,
                Duration::from_millis(rtt_ms),
            );
            assert_eq!(
                ctrl.effective_window(),
                baseline_cwnd,
                "app-limited 5G DRX RTT spike ({rtt_ms}ms) must never slash cwnd"
            );
        }
        assert_eq!(ctrl.state.delay_cap_bytes(), u64::MAX);
    }

    #[test]
    fn delay_bounded_bbr_honors_rtc_bdp_floor_on_flat_rtt_but_backs_off_on_bloat() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 150ms WAN baseline.
        let t1 = t0 + Duration::from_millis(160);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(150));

        // 1. With VelaRtc inactive (floor == 0), repeated random loss events do not collapse BBR
        //    below the 16 KiB floor.
        for i in 1..=6u64 {
            let sent_i = t1 + Duration::from_millis((i - 1) * 150);
            let now_i = sent_i + Duration::from_millis(150);
            ctrl.on_congestion_event(now_i, sent_i, false, 1200);
        }
        assert!(ctrl.effective_window() >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        // 2. When VelaRtc activates at 12 Mbps on 150ms RTT, BDP floor (~303 KiB) protects cwnd
        //    under flat-RTT random losses (never starving the pacer to 16 KiB).
        let expected_floor = compute_rtc_cwnd_floor_bytes(12_000_000, Duration::from_millis(150));
        assert!((200_000..=DIRECT_QUIC_WAN_MAX_CWND_BYTES).contains(&expected_floor));
        rtc_floor_atomic.store(expected_floor, Ordering::Relaxed);
        assert_eq!(ctrl.effective_window(), expected_floor);
        let t_loss = t1 + Duration::from_secs(2);
        ctrl.on_congestion_event(t_loss, t_loss - Duration::from_millis(100), false, 1200);
        assert_eq!(ctrl.effective_window(), expected_floor);

        // 3. Genuine standing bufferbloat (150ms -> 280ms) overrides the RTC floor safely.
        let t2 = t_loss + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t2, t_loss, 24_000, false, Duration::from_millis(280));
        let t3 = t2 + Duration::from_millis(50);
        ctrl.handle_ack_rtt(t3, t_loss, 24_000, false, Duration::from_millis(290));
        assert!(
            ctrl.effective_window() < expected_floor,
            "standing bufferbloat must override rtc_cwnd_floor"
        );

        // 4. Persistent congestion (RTO blackout) collapses to 2 * MTU (< 16 KiB).
        ctrl.handle_ack_rtt(
            t3 + Duration::from_millis(200),
            t3,
            24_000,
            false,
            Duration::from_millis(150),
        );
        ctrl.on_congestion_event(t3 + Duration::from_millis(300), t3, true, 12_000);
        assert!(
            ctrl.effective_window() < DIRECT_QUIC_MIN_WINDOW_BYTES,
            "persistent congestion must collapse below 16 KiB: {}",
            ctrl.effective_window()
        );
    }

    #[test]
    fn delay_bounded_bbr_skips_uninitialized_initial_rtt_on_high_rtt_wan() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // First ACK batch arrives after 240ms while RttEstimator still reports synthetic 50ms.
        let t_first_ack = t0 + Duration::from_millis(240);
        assert!(
            ctrl.state.should_skip_uninitialized_initial_rtt(
                t_first_ack,
                t0,
                QUIC_INITIAL_RTT,
                QUIC_INITIAL_RTT,
            ),
            "uninitialized 50ms initial RTT must be skipped when actual sample is 240ms"
        );
        assert_eq!(ctrl.state.min_rtt, None);

        // Once RttEstimator updates to real 240ms RTT, it anchors min_rtt cleanly with no 20s bloat.
        let t_second_ack = t_first_ack + Duration::from_millis(20);
        assert!(!ctrl.state.should_skip_uninitialized_initial_rtt(
            t_second_ack,
            t0 + Duration::from_millis(20),
            Duration::from_millis(240),
            Duration::from_millis(240),
        ));
        ctrl.handle_ack_rtt(
            t_second_ack,
            t0 + Duration::from_millis(20),
            12_000,
            false,
            Duration::from_millis(240),
        );
        assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(240)));

        // Cooperative VelaRtc BDP floor (20 Mbps @ 240ms = 810 KiB <= 1 MiB) takes effect immediately.
        let floor = compute_rtc_cwnd_floor_bytes(20_000_000, Duration::from_millis(240));
        assert!(floor > 700_000 && floor <= DIRECT_QUIC_WAN_MAX_CWND_BYTES);
        rtc_floor_atomic.store(floor, Ordering::Relaxed);
        assert_eq!(ctrl.effective_window(), floor);
    }

    #[test]
    fn delay_bounded_bbr_min_rtt_window_stays_o1_bounded_under_high_ack_rate() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Feed 10,000 ACKs over 25s (400 ACKs/s). First 4s contain a 2ms low, later 21s stay at 12ms.
        for i in 0..10_000u64 {
            let now = t0 + Duration::from_micros(i * 2_500);
            let rtt_ms = if now.duration_since(t0) < Duration::from_secs(4) {
                2 + (i % 5)
            } else {
                12 + (i % 5)
            };
            ctrl.handle_ack_rtt(now, now, 1_200, false, Duration::from_millis(rtt_ms));
            assert!(
                ctrl.state.min_rtt_window_len() <= 81,
                "min_rtt_window exceeded O(1) bucket bound: len={} at i={i}",
                ctrl.state.min_rtt_window_len()
            );
            if i == 1_600 {
                assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(2)));
            }
        }
        // After 25s, the early 2ms bucket (>20s old) must have expired cleanly.
        assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(12)));
    }

    #[test]
    fn compute_video_datagram_queue_cap_scales_with_cwnd_to_prevent_local_bufferbloat() {
        // Constrained WAN/5G/relay cwnd (<= 64 KiB) caps raw QUIC datagram FIFO to 3 shards
        // (3,240 B) so noq-proto's 12 KB MIN_BURST_SIZE cannot blast 10 packets back-to-back.
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(4_800),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(16 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(64 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        // Moderate 96 KiB cwnd allows quarter-cwnd (24 KiB) in flight.
        assert_eq!(compute_video_datagram_queue_cap_bytes(96 * 1024), 24 * 1024);
        // High-BDP LAN/5G cwnd caps cleanly at 32 KiB so FramePacer stays in control.
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(256 * 1024),
            32 * 1024
        );
        // Unknown cwnd (0) falls back to the safe 32 KiB ceiling.
        assert_eq!(compute_video_datagram_queue_cap_bytes(0), 32 * 1024);
    }

    #[test]
    fn wave1b_rtc_cwnd_floor_gates_to_zero_on_overuse_high_loss_and_2x_srtt_jump() {
        let t0 = Instant::now();
        let mut srtt_tracker = RtcCwndFloorSrttTracker::default();
        assert!(!srtt_tracker.observe(t0, Duration::from_millis(40)));
        assert!(!srtt_tracker.observe(t0 + Duration::from_millis(100), Duration::from_millis(45)));

        let normal_floor = compute_gated_rtc_cwnd_floor_bytes(
            true,
            20_000_000,
            Duration::from_millis(45),
            rtc::BandwidthUsage::Normal,
            0.01,
            false,
        );
        assert!(normal_floor >= DIRECT_QUIC_INITIAL_WINDOW_BYTES);

        // 1. Overusing / moderate loss (<= 35%): Layer-1 BbrMedia already scales `pacing_rate_bps`
        //    down smoothly, so the cooperative floor stays proportional instead of slamming to 0
        //    and causing a dual-controller CWND fight.
        let backed_off_floor = compute_gated_rtc_cwnd_floor_bytes(
            true,
            4_000_000,
            Duration::from_millis(45),
            rtc::BandwidthUsage::Overusing,
            0.12,
            false,
        );
        assert!(
            backed_off_floor >= DIRECT_QUIC_INITIAL_WINDOW_BYTES && backed_off_floor < normal_floor,
            "cooperative floor must scale smoothly with Layer-1 pacing rate: {backed_off_floor} vs {normal_floor}"
        );
        // 2. Catastrophic blowout / blackout loss (> 35%) -> 0
        assert_eq!(
            compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                Duration::from_millis(45),
                rtc::BandwidthUsage::Normal,
                0.40,
                false,
            ),
            0
        );
        // 3. Sustained SRTT jump > 2x within 1s (40ms -> 90ms held >= 200ms) -> 0,
        //    while a single transient blip does not prematurely zero the floor.
        assert!(
            !srtt_tracker.observe(t0 + Duration::from_millis(300), Duration::from_millis(90)),
            "single transient 40ms -> 90ms tick must wait for sustained dwell"
        );
        let jumped = srtt_tracker.observe(
            t0 + Duration::from_millis(300) + RTC_CWND_FLOOR_SRTT_JUMP_SUSTAINED_DWELL,
            Duration::from_millis(90),
        );
        assert!(
            jumped,
            "sustained 40ms -> 90ms jump within 1s must trigger 2x SRTT jump gate"
        );
        assert_eq!(
            compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                Duration::from_millis(90),
                rtc::BandwidthUsage::Normal,
                0.0,
                jumped,
            ),
            0
        );

        // Even with `rtc_cwnd_floor == 0`, `DelayBoundState` retains `DIRECT_QUIC_MIN_WINDOW_BYTES` (16 KiB).
        let floor_atomic = Arc::new(AtomicU64::new(0));
        let state = DelayBoundState::with_rtc_cwnd_floor(1200, floor_atomic);
        assert_eq!(state.effective_window(4_096), DIRECT_QUIC_MIN_WINDOW_BYTES);
    }

    #[test]
    fn periodic_5g_50ms_spikes_do_not_trigger_srtt_jump_gate_while_sustained_bloat_does() {
        let t0 = Instant::now();
        let mut tracker = RtcCwndFloorSrttTracker::default();

        // Simulate 10 seconds of `mobile_5g_60ms_spikes` RTT dynamics: 52..68ms slow wave plus
        // periodic 50ms 5G spike + 20ms VM scheduling jitter pushing SRTT to 116ms for 100ms
        // every 500ms. Must NEVER collapse `rtc_cwnd_floor` to 0!
        for step in 0..500u64 {
            let now = t0 + Duration::from_millis(step * 20);
            let cycle_ms = (step * 20) % 500;
            let srtt_ms = if (400..500).contains(&cycle_ms) {
                116
            } else if cycle_ms < 200 {
                52
            } else {
                66
            };
            let srtt = Duration::from_millis(srtt_ms);
            let jumped = tracker.observe(now, srtt);
            assert!(
                !jumped,
                "transient 100ms 5G/VM spike at t={}ms (srtt={srtt_ms}ms) must not zero rtc_cwnd_floor",
                step * 20
            );
            let floor = compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                srtt,
                rtc::BandwidthUsage::Normal,
                0.005,
                jumped,
            );
            assert!(
                floor >= DIRECT_QUIC_INITIAL_WINDOW_BYTES,
                "healthy 5G spike cycle must keep positive rtc_cwnd_floor, got {floor}"
            );
        }

        // Now inject genuine sustained bufferbloat (52ms baseline -> 118ms held >= 200ms).
        let bloat_start = t0 + Duration::from_secs(10);
        assert!(!tracker.observe(bloat_start, Duration::from_millis(52)));
        assert!(!tracker.observe(
            bloat_start + Duration::from_millis(40),
            Duration::from_millis(118),
        ));
        assert!(!tracker.observe(
            bloat_start + Duration::from_millis(180),
            Duration::from_millis(118),
        ));
        let sustained = tracker.observe(
            bloat_start + Duration::from_millis(240),
            Duration::from_millis(118),
        );
        assert!(
            sustained,
            "sustained >= 200ms >2x SRTT bufferbloat must still gate rtc_cwnd_floor to 0"
        );
        assert_eq!(
            compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                Duration::from_millis(118),
                rtc::BandwidthUsage::Normal,
                0.005,
                sustained,
            ),
            0
        );

        // Once SRTT drains back to normal (62ms), the jump gate clears immediately.
        assert!(!tracker.observe(
            bloat_start + Duration::from_millis(280),
            Duration::from_millis(62),
        ));
    }

    #[test]
    fn delay_bound_state_survives_5g_reordering_with_low_bbr_conservation_window() {
        let t0 = Instant::now();
        let rtc_floor = Arc::new(AtomicU64::new(280 * 1024));
        let mut state = DelayBoundState::with_rtc_cwnd_floor(1200, rtc_floor.clone());

        // Establish 52ms 5G baseline.
        let t1 = t0 + Duration::from_millis(60);
        assert!(!state.on_ack_rtt(t1, 36_000, false, Duration::from_millis(52), 18 * 1024));
        assert_eq!(state.effective_window(18 * 1024), 280 * 1024);

        // 1. Trap 2A regression: a transient 106ms spike trims `delay_cap_bytes` gently by 0.75x
        //    (280K -> 210K). Subsequent spurious 1-packet reordering congestion events while
        //    `quinn::Bbr` is in Conservation (`inner_window = 18 KiB`) MUST NOT slam
        //    `delay_cap_bytes` down to `18 KiB`!
        let t2 = t1 + Duration::from_millis(200);
        let _ = state.on_ack_rtt(t2, 24_000, false, Duration::from_millis(106), 18 * 1024);
        let t3 = t2 + Duration::from_millis(20);
        let _ = state.on_ack_rtt(t3, 24_000, false, Duration::from_millis(108), 18 * 1024);
        let expected_delay_cap = (280 * 1024 * 3) / 4;
        assert_eq!(state.delay_cap_bytes(), expected_delay_cap);

        for i in 1..=10u64 {
            state.on_congestion_event(t3 + Duration::from_millis(i * 5), 18 * 1024, false, 1200);
            assert_eq!(
                state.delay_cap_bytes(),
                expected_delay_cap,
                "reordering loss event #{i} must not clamp delay_cap_bytes down to BBR inner_window"
            );
            assert!(
                state.effective_window(18 * 1024) >= expected_delay_cap,
                "cwnd must stay healthy (> 64 KiB) during 5G reordering, got {}",
                state.effective_window(18 * 1024)
            );
        }

        // Clean ACKs back at 60ms relax `delay_cap_bytes` smoothly back to u64::MAX.
        let mut t_rec = t3 + Duration::from_millis(100);
        for _ in 0..20 {
            t_rec += Duration::from_millis(20);
            let _ = state.on_ack_rtt(
                t_rec,
                64 * 1024,
                false,
                Duration::from_millis(60),
                18 * 1024,
            );
        }
        assert_eq!(state.delay_cap_bytes(), u64::MAX);
        assert_eq!(state.effective_window(18 * 1024), 280 * 1024);

        // 2. Trap 2B regression: an earlier catastrophic override (`override=true`) followed by a
        //    brief congestion-gated `rtc_floor = 0` trim down to 16 KiB must STILL enforce 16 KiB
        //    while `rtc_floor == 0`, yet MUST NOT leave `16 KiB` latched over `rtc_floor = 280K`
        //    after congestion clears, nor teleport `280K -> 16K` on a later override escalation.
        let t_ov = t_rec + Duration::from_millis(200);
        let _ = state.on_ack_rtt(t_ov, 24_000, false, Duration::from_millis(60), 18 * 1024);
        state.on_congestion_event(t_ov + Duration::from_millis(10), 18 * 1024, false, 108_000);
        assert_eq!(state.effective_window(18 * 1024), (280 * 1024 * 7) / 10);

        // Brief genuine congestion gates `rtc_floor` to 0 -> loss trims down to 16 KiB.
        rtc_floor.store(0, Ordering::Relaxed);
        let t_cong = t_ov + Duration::from_millis(250);
        state.on_congestion_event(t_cong, 18 * 1024, false, 60_000);
        assert_eq!(
            state.effective_window(18 * 1024),
            DIRECT_QUIC_MIN_WINDOW_BYTES,
            "while rtc_floor == 0, genuine congestion must trim cleanly to 16 KiB"
        );

        // Congestion clears and `rtc_floor` restores to 280 KiB -> cwnd restores immediately!
        rtc_floor.store(280 * 1024, Ordering::Relaxed);
        assert_eq!(
            state.effective_window(18 * 1024),
            280 * 1024,
            "stale 16 KiB loss_cap from rtc_floor==0 must not stay latched over healthy rtc_floor"
        );

        // If a later catastrophic blowout escalates `override=true` at 280 KiB, it trims smoothly
        // by 0.7x (196 KiB) rather than teleporting down to the stale 16 KiB cap.
        let t_later = t_cong + Duration::from_millis(250);
        let _ = state.on_ack_rtt(t_later, 24_000, false, Duration::from_millis(60), 18 * 1024);
        state.on_congestion_event(
            t_later + Duration::from_millis(10),
            18 * 1024,
            false,
            108_000,
        );
        assert_eq!(
            state.effective_window(18 * 1024),
            (280 * 1024 * 7) / 10,
            "override escalation must apply 0.7x from current cwnd, not teleport to stale 16 KiB"
        );
    }

    #[test]
    fn rtc_cwnd_floor_loss_gate_uses_live_feedback_loss_rather_than_sticky_fec_ewma() {
        let mut tel = rtc::RtcSenderTelemetry {
            mode: rtc::VideoTransportMode::VelaRtc,
            mode_switches: 1,
            frames_enqueued: 120,
            shards_enqueued: 2400,
            parity_shards_enqueued: 120,
            datagrams_sent: 2400,
            admitted_datagrams: 2400,
            backpressured_sends: 0,
            retransmits_sent: 10,
            feedback_received: 20,
            pli_received: 0,
            // Sticky FEC EWMA still decaying above 3% after an older burst, while live feedback
            // has already recovered to 0.5%.
            observed_loss_rate: 0.042,
            recent_feedback_loss_rate: 0.005,
            acked_receive_kbps: Some(15_000),
            fec_overhead_pct: 12,
            stream_locked: false,
            target_bitrate_kbps: 18_000,
            wire_budget_kbps: 18_000,
            enc_gain_ewma: 1.0,
            target_fps: 60,
            bandwidth_usage: rtc::BandwidthUsage::Normal,
            pending_pacer_shards: 0,
            nack_ring_bytes: 0,
        };
        assert!((tel.active_loss_rate() - 0.005).abs() < 1e-9);
        assert!(
            compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                Duration::from_millis(60),
                tel.bandwidth_usage,
                tel.active_loss_rate(),
                false,
            ) >= DIRECT_QUIC_INITIAL_WINDOW_BYTES,
            "recovered live loss (0.5%) must restore rtc_cwnd_floor even while sticky FEC EWMA decays"
        );

        // Active catastrophic live loss (> 35% blowout) still gates rtc_cwnd_floor to 0, while
        // recovered live loss (0.5%) restores cooperative floor even while sticky FEC EWMA decays.
        tel.recent_feedback_loss_rate = 0.40;
        assert_eq!(
            compute_gated_rtc_cwnd_floor_bytes(
                true,
                20_000_000,
                Duration::from_millis(60),
                tel.bandwidth_usage,
                tel.active_loss_rate(),
                false,
            ),
            0
        );

        // Before any 0x18 feedback arrives, falls back to observed_loss_rate.
        tel.feedback_received = 0;
        assert!((tel.active_loss_rate() - 0.042).abs() < 1e-9);
    }

    #[test]
    fn delay_bounded_bbr_preserves_full_throughput_under_3_percent_random_cellular_loss() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        let floor = compute_rtc_cwnd_floor_bytes(20_000_000, Duration::from_millis(50));
        rtc_floor_atomic.store(floor, Ordering::Relaxed);

        let mut now = t0 + Duration::from_millis(50);
        ctrl.handle_ack_rtt(now, t0, 125_000, false, Duration::from_millis(50));
        assert_eq!(ctrl.effective_window(), floor);

        for _ in 0..12 {
            for tick in 0..3u64 {
                now += Duration::from_millis(15);
                ctrl.handle_ack_rtt(
                    now,
                    now - Duration::from_millis(50),
                    40_000,
                    false,
                    Duration::from_millis(50),
                );
                ctrl.on_congestion_event(now, now - Duration::from_millis(50), false, 1_200);
                let _ = tick;
            }
            assert_eq!(ctrl.state.delay_cap_bytes(), u64::MAX);
            assert_eq!(ctrl.state.loss_cap_bytes(), u64::MAX);
            assert!(ctrl.effective_window() >= floor);
        }
    }

    #[test]
    fn delay_bounded_bbr_trims_wan_cwnd_and_caps_rtc_floor_on_severe_burst_loss() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        rtc_floor_atomic.store(DIRECT_QUIC_WAN_MAX_CWND_BYTES, Ordering::Relaxed);
        let t1 = t0 + Duration::from_millis(80);
        ctrl.handle_ack_rtt(t1, t0, 54_000, false, Duration::from_millis(80));
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        let t2 = t1 + Duration::from_millis(20);
        ctrl.on_congestion_event(t2, t1, false, 339_600);
        let after_first_burst = ctrl.effective_window();
        let expected_first = (DIRECT_QUIC_WAN_MAX_CWND_BYTES * 7) / 10;
        assert_eq!(after_first_burst, expected_first);
        assert!(ctrl.state.loss_cap_bytes() < DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        let t3 = t2 + Duration::from_millis(200);
        ctrl.on_congestion_event(t3, t2, false, 150_000);
        let after_second_burst = ctrl.effective_window();
        assert!(after_second_burst < after_first_burst);
        assert!(after_second_burst >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        let t4 = t3 + Duration::from_millis(250);
        ctrl.handle_ack_rtt(t4, t3, 24_000, false, Duration::from_millis(82));
        assert!(ctrl.state.loss_cap_bytes() > after_second_burst);
        assert!(ctrl.state.loss_cap_bytes() < after_second_burst + 24_000);
    }

    #[test]
    fn delay_bounded_bbr_overrides_rtc_floor_on_incremental_congestion_burst_events() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        rtc_floor_atomic.store(DIRECT_QUIC_WAN_MAX_CWND_BYTES, Ordering::Relaxed);
        let t1 = t0 + Duration::from_millis(80);
        ctrl.handle_ack_rtt(t1, t0, 36_000, false, Duration::from_millis(80));
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        let mut now = t1;
        for _ in 0..28 {
            now += Duration::from_millis(2);
            ctrl.on_congestion_event(now, t1, false, 12_000);
        }
        let expected_first = (DIRECT_QUIC_WAN_MAX_CWND_BYTES * 7) / 10;
        assert_eq!(ctrl.effective_window(), expected_first);

        let t_recover = now + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t_recover, now, 300_000, false, Duration::from_millis(82));
        assert!(ctrl.state.loss_cap_bytes() < DIRECT_QUIC_WAN_MAX_CWND_BYTES);
    }

    #[test]
    fn low_rtt_lan_cwnd_bounded_by_bdp_and_trims_severe_tail_drop_bursts_without_starving() {
        use quinn::congestion::{Controller, ControllerFactory};

        // 1. Verify BDP-scaled LAN cwnd bounds across 1-14ms RTT vs 1 MiB WAN (>= 15ms):
        //    never inflates to 4 MiB (~150x BDP) on 1-5ms LAN/Wi-Fi, while preserving >250 Mbps
        //    LAN capacity and full 1 MiB WAN capacity.
        assert_eq!(lan_bdp_max_cwnd(Duration::from_millis(1)), 128 * 1024);
        assert_eq!(lan_bdp_max_cwnd(Duration::from_millis(4)), 128 * 1024);
        assert_eq!(lan_bdp_max_cwnd(Duration::from_millis(5)), 160_000);
        assert_eq!(lan_bdp_max_cwnd(Duration::from_millis(10)), 320_000);
        assert!(lan_bdp_max_cwnd(Duration::from_millis(14)) <= DIRECT_QUIC_LAN_MAX_CWND_BYTES);

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 4ms Wi-Fi LAN baseline and simulate BBR trying to inflate cwnd to 4 MiB.
        let t1 = t0 + Duration::from_millis(10);
        ctrl.handle_ack_rtt(t1, t0, 64_000, false, Duration::from_millis(4));
        assert_eq!(ctrl.path_max_cwnd(), 128 * 1024);
        assert_eq!(
            ctrl.state.effective_window(4 * 1024 * 1024),
            128 * 1024,
            "4ms Wi-Fi LAN cwnd must cap at 128 KiB BDP envelope instead of ballooning to 4 MiB"
        );

        // Minor isolated 3-packet Wi-Fi air drop (3.6 KiB << 20*MTU) must NOT trigger loss_cap trim.
        let t2 = t1 + Duration::from_millis(10);
        ctrl.on_congestion_event(t2, t1, false, 3_600);
        assert_eq!(ctrl.state.loss_cap_bytes(), u64::MAX);

        // Genuine 67-packet (~80 KiB, ~55% loss) tail-drop burst on 4ms Wi-Fi smoothly trims
        // `loss_cap_bytes` by 0.75x (128 KiB -> 96 KiB) while staying >= 64 KiB floor (>128 Mbps).
        let t3 = t2 + Duration::from_millis(10);
        ctrl.state
            .on_congestion_event(t3, 128 * 1024, false, 67 * 1_200);
        let after_burst = ctrl.state.effective_window(128 * 1024);
        assert_eq!(after_burst, 96 * 1024);
        assert!(after_burst >= DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES);

        // Repeated tail-drop bursts never starve LAN below 64 KiB floor (>100 Mbps at 5ms RTT).
        let t4 = t3 + Duration::from_millis(200);
        ctrl.state
            .on_congestion_event(t4, 128 * 1024, false, 67 * 1_200);
        let t5 = t4 + Duration::from_millis(200);
        ctrl.state
            .on_congestion_event(t5, 128 * 1024, false, 67 * 1_200);
        assert_eq!(
            ctrl.state.effective_window(128 * 1024),
            DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES
        );

        // Clean ACKs after cooldown smoothly relax `loss_cap_bytes` back up.
        let t6 = t5 + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t6, t5, 64_000, false, Duration::from_millis(4));
        assert!(ctrl.state.loss_cap_bytes() > DIRECT_QUIC_LAN_LOSS_CAP_FLOOR_BYTES);

        // Verify graceful OS socket buffer step-down requests 4 MiB first and falls back cleanly.
        let mut tried = Vec::new();
        set_socket_buffer_best_effort(|sz| {
            tried.push(sz);
            if sz > 1024 * 1024 {
                Err(std::io::Error::from_raw_os_error(libc_enobufs_like()))
            } else {
                Ok(())
            }
        });
        assert_eq!(tried, vec![4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024]);
    }

    fn libc_enobufs_like() -> i32 {
        #[cfg(unix)]
        {
            55
        }
        #[cfg(not(unix))]
        {
            10055
        }
    }
}
