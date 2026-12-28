//! Happy Eyeballs multi-tier QUIC dialing across USB-C wired bridge, LAN, Tailscale/IPv6,
//! and pure-Rust `iroh` P2P endpoints.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use quinn::{Endpoint, EndpointConfig};
use tokio::sync::{mpsc, watch};

use crate::congestion::{build_transport_config_with_profile, create_client_udp_socket_for_target};
use crate::quic_types::{OwnedP2pEndpoint, QuicConn, normalize_mapped_v4};
use crate::tls::{ClientIdentity, format_fingerprint_hex, parse_fingerprint_hex};
use crate::usb_bridge::{DEFAULT_USB_BRIDGE_PORT, UsbBridgeClient};
use crate::{TransportError, VelaSession, p2p, tls};

pub async fn connect_race(
    candidates: &[SocketAddr],
    pinned_fingerprint_hex: Option<&str>,
    connect_timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    if candidates.is_empty() {
        return Err(TransportError::AllEndpointsFailed(
            "no candidate addresses".into(),
        ));
    }
    tls::install_crypto_provider();
    let pinned = match pinned_fingerprint_hex {
        Some(hex) if !hex.trim().is_empty() => Some(
            parse_fingerprint_hex(hex)
                .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?,
        ),
        _ => None,
    };

    let mut handles = Vec::with_capacity(candidates.len());
    let (tx, mut rx) = tokio::sync::mpsc::channel::<
        Result<(VelaSession, SocketAddr, String), String>,
    >(candidates.len());

    for (idx, &addr) in candidates.iter().enumerate() {
        let tx = tx.clone();
        handles.push(tokio::spawn(async move {
            // Slight stagger (120ms) gives LAN a head start while keeping Tailscale failover instant.
            if idx > 0 {
                tokio::time::sleep(Duration::from_millis(120 * idx as u64)).await;
            }
            let res = connect_single(addr, pinned, connect_timeout).await;
            let _ = tx.send(res.map_err(|e| format!("{addr}: {e}"))).await;
        }));
    }
    drop(tx);

    let mut errors = Vec::new();
    while let Some(res) = rx.recv().await {
        match res {
            Ok(winner) => {
                for h in handles {
                    h.abort();
                }
                return Ok(winner);
            }
            Err(err) => errors.push(err),
        }
    }
    Err(TransportError::AllEndpointsFailed(errors.join("; ")))
}

/// Priority policy for the USB-C wired ADB bridge (`127.0.0.1:47891`) during connection racing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsbTransportPriority {
    /// Default: dial USB ADB (`127.0.0.1:47891`) at `t = 0ms`; instant `<1ms` ECONNREFUSED
    /// wakes LAN (`+60ms` cap), Tailscale (`+140ms`), and P2P (`+350ms`).
    #[default]
    PreferUsb,
    /// Strictly dial ONLY the USB ADB bridge (`127.0.0.1:47891`); never touch LAN/Tailscale/P2P.
    UsbOnly,
    /// Prefer native UDP LAN at `t = 0ms`, starting USB ADB at `+100ms` (or immediately on LAN fail).
    PreferLan,
}

/// 4-tier Happy Eyeballs concurrent QUIC race across USB-C wired bridge, LAN, Tailscale/secondary
/// IPs, and pure-Rust `iroh` P2P NAT traversal (default [`UsbTransportPriority::PreferUsb`]):
/// - `t = 0ms`: `127.0.0.1:47891` USB-C wired bridge (`adb reverse`); instant `ECONNREFUSED` when
///   unplugged wakes Tier 1 immediately. Returns `connected_label = "usb:wired"` when it wins.
/// - `t = +60ms` (or immediate on USB fail): `candidates[0]` (LAN mDNS)
/// - `t = +140ms..260ms`: `candidates[1..]` (Tailscale / secondary IPs)
/// - `t = +350ms`: `iroh` P2P dial (only when `p2p_enabled && p2p_endpoint_id` is non-empty;
///   wakes early when both USB and all higher-priority direct candidates fail).
///
/// Returns `(VelaSession, connected_label, observed_fingerprint_hex)`.
pub async fn connect_race_with_p2p(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_options(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        Some(DEFAULT_USB_BRIDGE_PORT),
        UsbTransportPriority::PreferUsb,
        connect_timeout,
    )
    .await
}

/// Parses an optional pinned TLS SHA-256 fingerprint while self-healing legacy v0.6.2 saved-host
/// entries whose `fingerprint` field was accidentally overwritten with an `iroh` P2P peer ID
/// (`"p2p:<64-hex>"` or colon-stripped `"p2p<64-hex>"` = 67 chars).
///
/// Returns `(pinned_tls_sha256, recovered_p2p_endpoint_id)`.
fn parse_pinned_tls_or_legacy_p2p(
    raw: Option<&str>,
) -> Result<(Option<[u8; 32]>, Option<String>), TransportError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let lower = trimmed.to_ascii_lowercase();
    let legacy_p2p_suffix = lower
        .strip_prefix("p2p:")
        .or_else(|| lower.strip_prefix("p2p"));
    if let Some(suffix) = legacy_p2p_suffix {
        let clean: String = suffix
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect();
        if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok((None, Some(clean)));
        }
    }
    let fp = parse_fingerprint_hex(trimmed)
        .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?;
    Ok((Some(fp), None))
}

/// Same as `connect_race_with_p2p`, with configurable USB-C bridge port (useful for testing
/// and desktop clients that must disable local USB ADB bridge dialing via `None`).
pub async fn connect_race_with_p2p_and_usb(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_options(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        usb_bridge_port,
        UsbTransportPriority::PreferUsb,
        connect_timeout,
    )
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectCandidateTier {
    Lan,
    Tailscale,
    GlobalWan,
}

pub(crate) fn classify_direct_candidate_tier(addr: SocketAddr) -> DirectCandidateTier {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            if v4.is_private() || v4.is_link_local() || v4.is_loopback() {
                DirectCandidateTier::Lan
            } else if a == 100 && (64..=127).contains(&b) {
                DirectCandidateTier::Tailscale
            } else {
                DirectCandidateTier::GlobalWan
            }
        }
        std::net::IpAddr::V6(v6) => {
            let segs = v6.segments();
            if segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0 {
                DirectCandidateTier::Tailscale
            } else if v6.is_loopback()
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xfe00) == 0xfc00
            {
                DirectCandidateTier::Lan
            } else {
                DirectCandidateTier::GlobalWan
            }
        }
    }
}

pub(crate) fn direct_candidate_launch_delay(
    tier: DirectCandidateTier,
    has_lan: bool,
    has_tailscale: bool,
    tier_index: usize,
) -> Duration {
    match tier {
        DirectCandidateTier::Lan => Duration::from_millis((20 * tier_index as u64).min(60)),
        DirectCandidateTier::Tailscale => {
            let base = if has_lan { 80 } else { 0 };
            Duration::from_millis(base + (20 * tier_index as u64).min(40))
        }
        DirectCandidateTier::GlobalWan => {
            // When Tailscale is also configured, give Tailscale a tiny 40ms edge so a VPN/FlClash
            // proxied public IPv6 route never beats a direct Tailscale tunnel; when Tailscale is
            // absent (zero-VPN pure 5G), launch public IPv6 immediately alongside Tier 2.
            let base = match (has_lan, has_tailscale) {
                (true, true) => 120,
                (true, false) => 80,
                (false, true) => 40,
                (false, false) => 0,
            };
            Duration::from_millis(base + (20 * tier_index as u64).min(40))
        }
    }
}

/// Grace window allowing an in-flight Direct (LAN / Tailscale / Global IPv6) or USB handshake to
/// finish before yielding to an already-connected `p2p:relay:*` fallback (wakes in <1ms if all
/// direct/USB attempts fail early; `p2p:direct:*` hole-punched paths still win immediately when
/// no LAN candidate is still pending).
pub(crate) const RELAY_WINNER_DIRECT_GRACE: Duration = Duration::from_millis(600);

/// Bounded grace window allowing an in-flight `DirectCandidateTier::Lan` handshake (e.g. Wi-Fi
/// ARP + 2-RTT mTLS) to finish before yielding to an already-connected non-LAN candidate
/// (`Tailscale`, `GlobalWan`, or `p2p:direct:*`). Wakes in `<1ms` if all LAN candidates fail early.
pub(crate) const LAN_WINNER_GRACE: Duration = Duration::from_millis(150);

fn is_lan_or_usb_winner_label(label: &str) -> bool {
    if label.starts_with("usb:") {
        return true;
    }
    label
        .parse::<SocketAddr>()
        .is_ok_and(|addr| classify_direct_candidate_tier(addr) == DirectCandidateTier::Lan)
}

pub(crate) async fn collect_happy_eyeballs_winner<S>(
    rx: &mut mpsc::Receiver<Result<(S, String, String), String>>,
    usb_failed_rx: &watch::Receiver<bool>,
    direct_failed_rx: &watch::Receiver<bool>,
    lan_failed_rx: &watch::Receiver<bool>,
    relay_grace: Duration,
    lan_grace: Duration,
    mut close_superseded: impl FnMut(S),
) -> Result<(S, String, String), Vec<String>> {
    let mut errors = Vec::new();
    let mut pending_relay: Option<(S, String, String)> = None;
    let mut relay_deadline: Option<tokio::time::Instant> = None;
    let mut pending_non_lan: Option<(S, String, String)> = None;
    let mut lan_deadline: Option<tokio::time::Instant> = None;
    let mut lan_watch = lan_failed_rx.clone();

    loop {
        if let Some(deadline) = lan_deadline {
            if *lan_failed_rx.borrow() {
                return Ok(pending_non_lan.take().expect("pending non-LAN present"));
            }
            tokio::select! {
                biased;
                maybe_res = rx.recv() => {
                    match maybe_res {
                        Some(Ok(winner)) => {
                            if is_lan_or_usb_winner_label(&winner.1) {
                                if let Some((old_sess, _, _)) = pending_non_lan.take() {
                                    close_superseded(old_sess);
                                }
                                return Ok(winner);
                            }
                            close_superseded(winner.0);
                        }
                        Some(Err(err)) => {
                            errors.push(err);
                            if *lan_failed_rx.borrow() {
                                return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                            }
                        }
                        None => {
                            return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                        }
                    }
                }
                _ = lan_watch.wait_for(|&done| done) => {
                    return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                }
            }
        } else if let Some(deadline) = relay_deadline {
            tokio::select! {
                biased;
                maybe_res = rx.recv() => {
                    match maybe_res {
                        Some(Ok(winner)) => {
                            if let Some((old_sess, _, _)) = pending_relay.take() {
                                close_superseded(old_sess);
                            }
                            relay_deadline = None;
                            let is_lan_or_usb = is_lan_or_usb_winner_label(&winner.1);
                            let lan_pending = !*lan_failed_rx.borrow();
                            if !is_lan_or_usb && lan_pending && !lan_grace.is_zero() {
                                pending_non_lan = Some(winner);
                                lan_deadline = Some(tokio::time::Instant::now() + lan_grace);
                            } else {
                                return Ok(winner);
                            }
                        }
                        Some(Err(err)) => {
                            errors.push(err);
                            if *usb_failed_rx.borrow() && *direct_failed_rx.borrow() {
                                return Ok(pending_relay.take().expect("pending relay present"));
                            }
                        }
                        None => {
                            return Ok(pending_relay.take().expect("pending relay present"));
                        }
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Ok(pending_relay.take().expect("pending relay present"));
                }
            }
        } else {
            match rx.recv().await {
                Some(Ok(winner)) => {
                    let is_relay = winner.1.starts_with("p2p:relay:");
                    let higher_pending = !*usb_failed_rx.borrow() || !*direct_failed_rx.borrow();
                    if is_relay && higher_pending && !relay_grace.is_zero() {
                        pending_relay = Some(winner);
                        relay_deadline = Some(tokio::time::Instant::now() + relay_grace);
                    } else if !is_relay
                        && !is_lan_or_usb_winner_label(&winner.1)
                        && !*lan_failed_rx.borrow()
                        && !lan_grace.is_zero()
                    {
                        pending_non_lan = Some(winner);
                        lan_deadline = Some(tokio::time::Instant::now() + lan_grace);
                    } else {
                        return Ok(winner);
                    }
                }
                Some(Err(err)) => errors.push(err),
                None => return Err(errors),
            }
        }
    }
}

/// Zero-packet OS route probe returning `true` iff the kernel routes `target` via an active
/// local Tailscale interface (`100.64.0.0/10` or `fd7a:115c:a1e0::/48`).
pub(crate) fn has_local_active_tailscale_interface(target: SocketAddr) -> bool {
    let bind_addr: SocketAddr = match target {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    let Ok(sock) = std::net::UdpSocket::bind(bind_addr) else {
        return false;
    };
    if sock.connect(target).is_err() {
        return false;
    }
    sock.local_addr().is_ok_and(|local| {
        classify_direct_candidate_tier(normalize_mapped_v4(local)) == DirectCandidateTier::Tailscale
    })
}

pub(crate) fn p2p_launch_delay(
    has_direct: bool,
    has_tailscale: bool,
    local_tailscale_active: bool,
    use_usb: bool,
) -> Option<Duration> {
    if has_direct {
        // Give Tailscale / FlClash Concord `mesh.tailscale` a 1,200ms head start ONLY when a
        // Tailscale candidate is configured AND the local OS actually has an active Tailscale
        // (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`) interface/route; otherwise launch P2P at 350ms
        // so non-Tailscale clients never waste 850ms waiting on an unreachable 100.x address.
        if has_tailscale && local_tailscale_active {
            Some(Duration::from_millis(1_200))
        } else {
            Some(Duration::from_millis(350))
        }
    } else if use_usb {
        Some(Duration::from_millis(60))
    } else {
        None
    }
}

/// Configurable Happy Eyeballs concurrent QUIC race with explicit [`UsbTransportPriority`]:
/// - [`UsbTransportPriority::PreferUsb`]: dial USB ADB at `t = 0ms`; `<1ms` `ECONNREFUSED` wakes
///   LAN (`+60ms` cap), Tailscale (`+80ms`, waking early if LAN fails), Global IPv6/WAN
///   (`+120ms` when Tailscale is also present, `+80ms` otherwise), and P2P (`+350ms`, waking
///   early once both USB and all direct candidates fail).
/// - [`UsbTransportPriority::UsbOnly`]: strictly dial ONLY the USB ADB bridge (`usb_bridge_port`);
///   never spawn LAN, Tailscale, or P2P tasks.
/// - [`UsbTransportPriority::PreferLan`]: dial native UDP LAN at `t = 0ms`, starting USB ADB at
///   `+100ms` (or immediately on LAN fail) and P2P at `+350ms`.
#[allow(clippy::too_many_arguments)]
pub async fn connect_race_with_options(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    usb_priority: UsbTransportPriority,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_handoff(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        usb_bridge_port,
        usb_priority,
        connect_timeout,
        None,
    )
    .await
}

/// As [`connect_race_with_options`], with the previous authenticated direct address
/// for the first reconnect after a Windows session handoff. Never adds a candidate.
#[allow(clippy::too_many_arguments)]
pub async fn connect_race_with_handoff(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    usb_priority: UsbTransportPriority,
    connect_timeout: Duration,
    handoff_addr: Option<SocketAddr>,
) -> Result<(VelaSession, String, String), TransportError> {
    tls::install_crypto_provider();
    let (pinned, recovered_p2p_id) = parse_pinned_tls_or_legacy_p2p(pinned_fp)?;

    if usb_priority == UsbTransportPriority::UsbOnly {
        let Some(port) = usb_bridge_port else {
            return Err(TransportError::AllEndpointsFailed(
                "usb-only: USB bridge port not configured".into(),
            ));
        };
        return connect_single_usb(port, pinned, connect_timeout)
            .await
            .map_err(|e| TransportError::AllEndpointsFailed(format!("usb-only: usb:{port}: {e}")));
    }

    let p2p_id_owned = p2p_endpoint_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(recovered_p2p_id);
    let use_p2p = p2p_enabled && p2p_id_owned.is_some();
    let use_usb = usb_bridge_port.is_some();

    if candidates.is_empty() && !use_p2p && !use_usb {
        return Err(TransportError::AllEndpointsFailed(
            "no candidate addresses or P2P endpoint ID".into(),
        ));
    }

    let relay_owned = custom_relay_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if use_p2p {
        // Validate relay URL upfront so malformed URLs fail cleanly.
        let _ = p2p::parse_custom_relay_url(relay_owned.as_deref())?;
    }

    let total_attempts = usize::from(use_usb) + candidates.len() + usize::from(use_p2p);
    // Dropping the race (including caller cancellation) cancels every pending dial and backoff.
    let mut attempts = tokio::task::JoinSet::new();
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<Result<(VelaSession, String, String), String>>(total_attempts);

    let (usb_failed_tx, usb_failed_rx) = watch::channel(!use_usb);
    let remaining_direct = Arc::new(AtomicUsize::new(candidates.len()));
    let (direct_failed_tx, direct_failed_rx) = watch::channel(candidates.is_empty());

    if let Some(port) = usb_bridge_port {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let mut direct_failed_rx = direct_failed_rx.clone();
        let usb_failed_tx = usb_failed_tx.clone();
        attempts.spawn(async move {
            if usb_priority == UsbTransportPriority::PreferLan && has_direct {
                // Prefer native UDP LAN at t=0ms; start USB ADB bridge at +100ms
                // (or immediately once all direct candidates fail).
                tokio::select! {
                    biased;
                    _ = direct_failed_rx.wait_for(|&done| done) => {}
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            let res = connect_single_usb(port, pinned, connect_timeout).await;
            match res {
                Ok(winner) => {
                    let _ = tx.send(Ok(winner)).await;
                }
                Err(e) => {
                    let _ = usb_failed_tx.send(true);
                    let _ = tx.send(Err(format!("usb:{port}: {e}"))).await;
                }
            }
        });
    }

    let lan_count = candidates
        .iter()
        .filter(|&&a| classify_direct_candidate_tier(a) == DirectCandidateTier::Lan)
        .count();
    let has_lan = lan_count > 0;
    let has_tailscale = candidates
        .iter()
        .any(|&a| classify_direct_candidate_tier(a) == DirectCandidateTier::Tailscale);
    let remaining_lan = Arc::new(AtomicUsize::new(lan_count));
    let (lan_failed_tx, lan_failed_rx) = watch::channel(lan_count == 0);

    let mut lan_idx = 0usize;
    let mut ts_idx = 0usize;
    let mut wan_idx = 0usize;

    for &addr in candidates {
        let tier = classify_direct_candidate_tier(addr);
        let tier_index = match tier {
            DirectCandidateTier::Lan => {
                let i = lan_idx;
                lan_idx += 1;
                i
            }
            DirectCandidateTier::Tailscale => {
                let i = ts_idx;
                ts_idx += 1;
                i
            }
            DirectCandidateTier::GlobalWan => {
                let i = wan_idx;
                wan_idx += 1;
                i
            }
        };
        let tx = tx.clone();
        let remaining_direct = remaining_direct.clone();
        let direct_failed_tx = direct_failed_tx.clone();
        let remaining_lan = remaining_lan.clone();
        let lan_failed_tx = lan_failed_tx.clone();
        let mut usb_failed_rx = usb_failed_rx.clone();
        let mut lan_failed_rx = lan_failed_rx.clone();
        attempts.spawn(async move {
            if tier == DirectCandidateTier::Lan {
                if tier_index == 0 && usb_priority == UsbTransportPriority::PreferUsb && use_usb {
                    // Give USB ADB a 60ms head start; unplugged <1ms ECONNREFUSED wakes LAN immediately.
                    tokio::select! {
                        biased;
                        _ = usb_failed_rx.wait_for(|&done| done) => {}
                        _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                    }
                } else {
                    let delay =
                        direct_candidate_launch_delay(tier, has_lan, has_tailscale, tier_index);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
            } else {
                let delay = direct_candidate_launch_delay(tier, has_lan, has_tailscale, tier_index);
                if !delay.is_zero() {
                    if has_lan && tier == DirectCandidateTier::Tailscale && tier_index == 0 {
                        // Wake primary Tailscale immediately if all LAN candidates fail fast on 5G.
                        tokio::select! {
                            biased;
                            _ = lan_failed_rx.wait_for(|&done| done) => {}
                            _ = tokio::time::sleep(delay) => {}
                        }
                    } else {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
            let started = Instant::now();
            let mut res = connect_single(addr, pinned, connect_timeout).await;
            if res.is_err() {
                // Wake lower tiers on the initial failure even when the old Windows listener
                // is still refusing connections. They can win at any point during handoff.
                if tier == DirectCandidateTier::Lan
                    && remaining_lan.fetch_sub(1, Ordering::AcqRel) == 1
                {
                    let _ = lan_failed_tx.send(true);
                }
                if remaining_direct.fetch_sub(1, Ordering::AcqRel) == 1 {
                    let _ = direct_failed_tx.send(true);
                }
                if handoff_addr == Some(addr) && pinned.is_some() {
                    // The replacement listener typically takes ~1s to start. Retry only an
                    // explicit QUIC refusal, never TLS, application close or a silent path.
                    for delay_ms in [125, 250, 400, 600] {
                        if !matches!(&res, Err(TransportError::Connection(
                            quinn::ConnectionError::ConnectionClosed(close)
                        )) if close.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED)
                        {
                            break;
                        }
                        let delay = Duration::from_millis(delay_ms);
                        if connect_timeout.saturating_sub(started.elapsed()) <= delay {
                            break;
                        }
                        tokio::time::sleep(delay).await;
                        let remaining = connect_timeout.saturating_sub(started.elapsed());
                        if remaining.is_zero() {
                            break;
                        }
                        tracing::debug!(delay_ms, "redialing refused Windows handoff path");
                        res = connect_single(addr, pinned, remaining).await;
                    }
                }
            }
            let _ = tx
                .send(
                    res.map(|(sess, a, fp)| (sess, a.to_string(), fp))
                        .map_err(|e| format!("{addr}: {e}")),
                )
                .await;
        });
    }

    let local_tailscale_active = has_tailscale
        && candidates.iter().copied().any(|a| {
            classify_direct_candidate_tier(normalize_mapped_v4(a))
                == DirectCandidateTier::Tailscale
                && has_local_active_tailscale_interface(a)
        });
    if let Some(p2p_id) = p2p_id_owned
        && use_p2p
    {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let mut usb_failed_rx = usb_failed_rx.clone();
        let mut direct_failed_rx = direct_failed_rx.clone();
        attempts.spawn(async move {
            if let Some(delay) =
                p2p_launch_delay(has_direct, has_tailscale, local_tailscale_active, use_usb)
            {
                if has_direct {
                    // Tier 3: P2P starts after `delay` (+1,200ms with active Tailscale, +350ms otherwise),
                    // waking immediately (<1ms) once BOTH USB and all direct candidates fail.
                    let all_higher_failed = async {
                        let _ = usb_failed_rx.wait_for(|&done| done).await;
                        let _ = direct_failed_rx.wait_for(|&done| done).await;
                    };
                    tokio::select! {
                        biased;
                        _ = all_higher_failed => {}
                        _ = tokio::time::sleep(delay) => {}
                    }
                } else {
                    // Empty direct candidates: give USB-C wired bridge at most 60ms (wakes <1ms on ECONNREFUSED).
                    tokio::select! {
                        biased;
                        _ = usb_failed_rx.wait_for(|&done| done) => {}
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
            let res = connect_single_p2p(&p2p_id, relay_owned.as_deref(), connect_timeout).await;
            let _ = tx
                .send(res.map_err(|e| format!("p2p({p2p_id}): {e}")))
                .await;
        });
    }
    drop(tx);

    let outcome = collect_happy_eyeballs_winner(
        &mut rx,
        &usb_failed_rx,
        &direct_failed_rx,
        &lan_failed_rx,
        RELAY_WINNER_DIRECT_GRACE,
        LAN_WINNER_GRACE,
        |superseded: VelaSession| superseded.close(),
    )
    .await;
    drop(attempts);
    // Keep watch senders alive until the race completes so receivers only wake on explicit `true`.
    drop((usb_failed_tx, direct_failed_tx, lan_failed_tx));
    match outcome {
        Ok(winner) => Ok(winner),
        Err(errors) => Err(TransportError::AllEndpointsFailed(errors.join("; "))),
    }
}

fn usb_bridge_eof_error() -> TransportError {
    TransportError::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "USB ADB bridge closed by peer (EOF)",
    ))
}

async fn connect_single_usb(
    bridge_port: u16,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let (local_udp_addr, guard) = UsbBridgeClient::connect(bridge_port).await?;
    let eof_notify = guard.eof_notify();
    let eof_fut = eof_notify.notified();
    tokio::pin!(eof_fut);
    eof_fut.as_mut().enable();
    if guard.is_eof() {
        return Err(usb_bridge_eof_error());
    }
    let (mut session, _addr, fp_hex) = tokio::select! {
        biased;
        _ = &mut eof_fut => return Err(usb_bridge_eof_error()),
        res = connect_single(local_udp_addr, pinned, timeout) => res?,
    };
    if guard.is_eof() {
        session.close();
        return Err(usb_bridge_eof_error());
    }
    session.attach_usb_bridge(guard);
    Ok((session, "usb:wired".to_string(), fp_hex))
}

/// Connects directly to `addr` presenting an explicit Ed25519 `ClientIdentity` (useful for
/// multi-client auth tests and callers managing per-profile client identities).
pub async fn connect_direct_with_identity(
    addr: SocketAddr,
    pinned_fp_hex: Option<&str>,
    client_identity: &ClientIdentity,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    tls::install_crypto_provider();
    let pinned = match pinned_fp_hex {
        Some(hex) if !hex.trim().is_empty() => Some(
            parse_fingerprint_hex(hex)
                .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?,
        ),
        _ => None,
    };
    connect_single_with_identity(addr, pinned, Some(client_identity), timeout).await
}

async fn connect_single(
    addr: SocketAddr,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    connect_single_with_identity(addr, pinned, None, timeout).await
}

async fn connect_single_with_identity(
    addr: SocketAddr,
    pinned: Option<[u8; 32]>,
    explicit_identity: Option<&ClientIdentity>,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    let (udp_sock, dial_addr) = create_client_udp_socket_for_target(addr)?;
    let mut endpoint = Endpoint::new(
        EndpointConfig::default(),
        None,
        udp_sock,
        Arc::new(quinn::TokioRuntime),
    )?;
    let (mut client_config, observed_fp) = match explicit_identity {
        Some(id) => tls::build_client_config_with_identity(pinned, id)?,
        None => tls::build_client_config(pinned)?,
    };
    let rtc_cwnd_floor = Arc::new(AtomicU64::new(0));
    let is_wan =
        classify_direct_candidate_tier(normalize_mapped_v4(addr)) != DirectCandidateTier::Lan;
    client_config.transport_config(build_transport_config_with_profile(
        rtc_cwnd_floor.clone(),
        is_wan,
    ));
    endpoint.set_default_client_config(client_config);

    let connecting = endpoint.connect(dial_addr, "vela.local")?;
    // Strictly attempt TLS 1.3 0-RTT session resumption ONLY for pinned-fingerprint reconnects
    // (never TOFU/unpinned). Await `zero_rtt_accepted` before opening Stream-0 so callers never
    // send non-idempotent mutations in replayable 0-RTT and never hit `ZeroRttRejected` errors
    // on Stream-0 if the host restarted and discarded its in-memory ticket store.
    let (conn, zero_rtt_resumed) = if pinned.is_some() {
        match connecting.into_0rtt() {
            Ok((conn, accepted_fut)) => {
                let accepted = tokio::time::timeout(timeout, accepted_fut)
                    .await
                    .map_err(|_| {
                        conn.close(0u32.into(), b"handshake_timeout");
                        TransportError::Tls("QUIC 0-RTT handshake timed out".into())
                    })?;
                if let Some(close_err) = conn.close_reason() {
                    return Err(TransportError::Connection(close_err));
                }
                (conn, accepted)
            }
            Err(connecting) => {
                let c = tokio::time::timeout(timeout, connecting)
                    .await
                    .map_err(|_| TransportError::Tls("QUIC handshake timed out".into()))??;
                (c, false)
            }
        }
    } else {
        let c = tokio::time::timeout(timeout, connecting)
            .await
            .map_err(|_| TransportError::Tls("QUIC handshake timed out".into()))??;
        (c, false)
    };

    // On TLS 1.3 PSK resumption, `verify_server_cert` is not re-invoked because rustls binds
    // the previously verified server cert chain into the ticket and restores `peer_identity()`.
    // Always check the live connection's `peer_identity()` first and re-confirm against `pinned`.
    let verified_server_fp = tls::extract_peer_cert_fingerprint(&conn)
        .or_else(|| *observed_fp.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(expected) = pinned
        && verified_server_fp != Some(expected)
    {
        conn.close(401u32.into(), b"pinned_fingerprint_mismatch");
        return Err(TransportError::Tls(
            "resumed session server fingerprint mismatch".into(),
        ));
    }
    let fp_hex = verified_server_fp
        .map(|b| format_fingerprint_hex(&b))
        .unwrap_or_default();

    let qconn = QuicConn::Direct {
        conn,
        client_endpoint: Some(endpoint),
    };
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;

    let peer_auth_id = qconn.peer_auth_id();
    let mut session = VelaSession::new(
        qconn,
        ctrl_send,
        ctrl_recv,
        None,
        peer_auth_id,
        rtc_cwnd_floor,
    );
    session.zero_rtt_resumed = zero_rtt_resumed;
    Ok((session, addr, fp_hex))
}

async fn connect_single_p2p(
    endpoint_id_str: &str,
    custom_relay_url: Option<&str>,
    timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let (ep, conn, path_label) = p2p::dial_p2p(endpoint_id_str, custom_relay_url, timeout).await?;
    let verified_peer_id = format!("p2p:{}", conn.remote_id());
    let qconn = QuicConn::P2p {
        conn,
        owned_endpoint: Some(Arc::new(OwnedP2pEndpoint::new(ep))),
    };
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
    Ok((
        VelaSession::new(
            qconn,
            ctrl_send,
            ctrl_recv,
            None,
            Some(verified_peer_id.clone()),
            Arc::new(AtomicU64::new(0)),
        ),
        path_label,
        verified_peer_id,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use bytes::Bytes;
    use sha2::{Digest, Sha256};
    use crate::congestion::compute_video_datagram_queue_cap_bytes;
    use crate::framing::{TEMP_FILE_SEQ, compute_rtc_video_reorder_timeout};
    use crate::tls::AuthorizedClientsStore;
    use crate::{ReceivedMedia, VelaServer, rtc};
    use vela_protocol::{
        AudioFrameHeader, ControlMessage, Orientation, PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME,
        VideoCodec, VideoFrameHeader,
    };

    #[test]
    fn parse_pinned_tls_self_heals_legacy_67_char_p2p_fingerprint() {
        let hex64 = "a".repeat(64);
        // Valid 64-hex TLS fingerprint stays pinned.
        let (pin, rec) = parse_pinned_tls_or_legacy_p2p(Some(&hex64)).unwrap();
        assert_eq!(pin, Some([0xAA; 32]));
        assert_eq!(rec, None);

        // Legacy 68-char "p2p:<64-hex>" & colon-stripped 67-char "p2p<64-hex>" (Issue #19)
        // must NEVER fail TLS pinning and must recover the 64-hex P2P EndpointId.
        let legacy68 = format!("p2p:{hex64}");
        let legacy67 = format!("p2p{hex64}");
        assert_eq!(legacy67.len(), 67);
        assert_eq!(
            parse_pinned_tls_or_legacy_p2p(Some(&legacy68)).unwrap(),
            (None, Some(hex64.clone()))
        );
        assert_eq!(
            parse_pinned_tls_or_legacy_p2p(Some(&legacy67)).unwrap(),
            (None, Some(hex64))
        );

        // Truly malformed non-p2p fingerprints must still be rejected.
        assert!(parse_pinned_tls_or_legacy_p2p(Some("not-a-valid-fp")).is_err());
    }

    async fn connect_p2p_with_client_identity(
        endpoint_id: &str,
        identity: &ClientIdentity,
    ) -> Result<VelaSession, TransportError> {
        let seed = identity
            .ed25519_secret_seed()
            .expect("ClientIdentity must expose Ed25519 seed");
        let secret = iroh::SecretKey::from_bytes(&seed);
        let (ep, conn, _label) =
            p2p::dial_p2p_with_key(endpoint_id, None, secret, Duration::from_secs(5)).await?;
        let verified_peer_id = format!("p2p:{}", conn.remote_id());
        let qconn = QuicConn::P2p {
            conn,
            owned_endpoint: Some(Arc::new(OwnedP2pEndpoint::new(ep))),
        };
        let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
        Ok(VelaSession::new(
            qconn,
            ctrl_send,
            ctrl_recv,
            None,
            Some(verified_peer_id),
            Arc::new(AtomicU64::new(0)),
        ))
    }

    fn make_test_hello(
        client_id: &str,
        client_name: &str,
        pairing_token: Option<String>,
    ) -> ControlMessage {
        ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: client_name.to_string(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token,
            client_id: Some(client_id.to_string()),
        }
    }

    fn make_test_hello_ack() -> ControlMessage {
        ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            host_name: "TestWin".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        }
    }

    #[tokio::test]
    async fn lan_paired_client_roams_to_p2p_without_repairing_and_revocation_blocks_both() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_dual_transport_lan_to_p2p_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let server = Arc::new(
            VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), Some(&cert_dir), true, None)
                .await
                .expect("bind enforced server with p2p"),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let initial_token = server.pairing_token();
        let client_id = ClientIdentity::generate_ephemeral().unwrap();

        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            while let Some(sess) = srv_ref.accept().await {
                if let Ok(ControlMessage::Hello { .. }) = sess.recv_control().await {
                    let _ = sess.send_control(&make_test_hello_ack()).await;
                    let _ =
                        tokio::time::timeout(Duration::from_millis(200), sess.recv_control()).await;
                }
            }
        });

        // 1) Initial pairing over LAN Direct QUIC with single-use pairing_token
        let (lan_sess, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_id, Duration::from_secs(3))
                .await
                .expect("initial LAN connect");
        lan_sess
            .send_control(&make_test_hello(
                "mac-test-1",
                "MacBook Pro",
                Some(initial_token.clone()),
            ))
            .await
            .unwrap();
        let ack1 = tokio::time::timeout(Duration::from_secs(3), lan_sess.recv_control())
            .await
            .unwrap()
            .expect("LAN pairing HelloAck");
        assert!(matches!(ack1, ControlMessage::HelloAck { .. }));
        lan_sess.close();

        // Single-use pairing_token MUST have rotated immediately, and peer count MUST be 1
        assert_ne!(server.pairing_token(), initial_token);
        assert_eq!(server.authorized_peer_count(), 1);

        // 2) Same client roams to iroh P2P WITHOUT fresh pairing_token (sending stale expired
        //    token proves authorization came from the unified Ed25519 key): MUST succeed!
        let p2p_sess = connect_p2p_with_client_identity(&p2p_id, &client_id)
            .await
            .expect("P2P roam connect");
        p2p_sess
            .send_control(&make_test_hello(
                "mac-test-1",
                "MacBook Pro",
                Some(initial_token.clone()),
            ))
            .await
            .unwrap();
        let ack2 = tokio::time::timeout(Duration::from_secs(3), p2p_sess.recv_control())
            .await
            .unwrap()
            .expect("P2P roam after LAN pairing MUST succeed without re-pairing");
        assert!(matches!(ack2, ControlMessage::HelloAck { .. }));
        assert_eq!(server.authorized_peer_count(), 1);
        p2p_sess.close();

        // 3) Revoking the single device record MUST atomically block BOTH LAN and P2P!
        let enrolled_peer_id = server.authorized_peers()[0].peer_id.clone();
        assert!(server.revoke_authorized_peer(&enrolled_peer_id).unwrap());
        assert_eq!(server.authorized_peer_count(), 0);

        let (revoked_lan, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_id, Duration::from_secs(3))
                .await
                .unwrap();
        revoked_lan
            .send_control(&make_test_hello("mac-test-1", "MacBook Pro", None))
            .await
            .unwrap();
        let lan_err = tokio::time::timeout(Duration::from_secs(3), revoked_lan.recv_control())
            .await
            .unwrap()
            .expect_err("revoked peer MUST be rejected on LAN");
        assert!(matches!(lan_err, TransportError::Unauthorized(_)));
        revoked_lan.close();

        let revoked_p2p = connect_p2p_with_client_identity(&p2p_id, &client_id)
            .await
            .unwrap();
        revoked_p2p
            .send_control(&make_test_hello("mac-test-1", "MacBook Pro", None))
            .await
            .unwrap();
        let p2p_err = tokio::time::timeout(Duration::from_secs(3), revoked_p2p.recv_control())
            .await
            .unwrap()
            .expect_err("revoked peer MUST be rejected on P2P");
        assert!(matches!(p2p_err, TransportError::Unauthorized(_)));
        revoked_p2p.close();

        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn p2p_paired_client_roams_to_lan_and_legacy_tls_record_backfills_p2p() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_dual_transport_p2p_to_lan_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        // Pre-seed a legacy v0.6.2 `tls:<fp>`-only record (NO `ed25519_pubkey` field) on disk
        let legacy_client = ClientIdentity::generate_ephemeral().unwrap();
        let legacy_peer_id = format!("tls:{}", legacy_client.fingerprint_hex());
        {
            let mut store = AuthorizedClientsStore::load_or_create(&cert_dir).unwrap();
            store
                .enroll(
                    legacy_peer_id.clone(),
                    Some("legacy-phone".into()),
                    Some("Legacy Phone".into()),
                )
                .unwrap();
        }

        let server = Arc::new(
            VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), Some(&cert_dir), true, None)
                .await
                .expect("bind server"),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let pairing_token = server.pairing_token();

        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            while let Some(sess) = srv_ref.accept().await {
                if let Ok(ControlMessage::Hello { .. }) = sess.recv_control().await {
                    let _ = sess.send_control(&make_test_hello_ack()).await;
                    let _ =
                        tokio::time::timeout(Duration::from_millis(200), sess.recv_control()).await;
                }
            }
        });

        // A) P2P-first pairing -> LAN Direct roam without pairing_token
        let p2p_first_client = ClientIdentity::generate_ephemeral().unwrap();
        let s1 = connect_p2p_with_client_identity(&p2p_id, &p2p_first_client)
            .await
            .unwrap();
        s1.send_control(&make_test_hello("p2p-first", "Tablet", Some(pairing_token)))
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(3), s1.recv_control())
            .await
            .unwrap()
            .expect("P2P initial pairing ack");
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));
        s1.close();

        let (s2, _, _) = connect_direct_with_identity(
            addr,
            Some(&fp),
            &p2p_first_client,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        s2.send_control(&make_test_hello("p2p-first", "Tablet", None))
            .await
            .unwrap();
        let ack_lan = tokio::time::timeout(Duration::from_secs(3), s2.recv_control())
            .await
            .unwrap()
            .expect("LAN roam after P2P pairing MUST succeed without re-pairing");
        assert!(matches!(ack_lan, ControlMessage::HelloAck { .. }));
        s2.close();

        // B) Legacy v0.6.2 `tls:`-only client connects once over LAN -> auto-backfills ed25519_pubkey
        //    -> immediately succeeds over P2P without re-pairing!
        let (leg_lan, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &legacy_client, Duration::from_secs(3))
                .await
                .unwrap();
        leg_lan
            .send_control(&make_test_hello("legacy-phone", "Legacy Phone", None))
            .await
            .unwrap();
        let leg_ack1 = tokio::time::timeout(Duration::from_secs(3), leg_lan.recv_control())
            .await
            .unwrap()
            .expect("legacy LAN connect ack");
        assert!(matches!(leg_ack1, ControlMessage::HelloAck { .. }));
        leg_lan.close();

        // Verify disk store persisted the backfilled ed25519_pubkey
        let reloaded = AuthorizedClientsStore::load_or_create(&cert_dir).unwrap();
        let leg_rec = reloaded
            .list()
            .into_iter()
            .find(|r| r.peer_id == legacy_peer_id)
            .expect("legacy record present");
        assert_eq!(
            leg_rec.ed25519_pubkey.as_deref(),
            Some(format_fingerprint_hex(&legacy_client.ed25519_pubkey().unwrap()).as_str())
        );

        // Now legacy client roams to P2P without pairing_token -> succeeds!
        let leg_p2p = connect_p2p_with_client_identity(&p2p_id, &legacy_client)
            .await
            .unwrap();
        leg_p2p
            .send_control(&make_test_hello("legacy-phone", "Legacy Phone", None))
            .await
            .unwrap();
        let leg_ack2 = tokio::time::timeout(Duration::from_secs(3), leg_p2p.recv_control())
            .await
            .unwrap()
            .expect("legacy client P2P roam after LAN backfill MUST succeed");
        assert!(matches!(leg_ack2, ControlMessage::HelloAck { .. }));
        leg_p2p.close();

        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[test]
    fn classify_direct_candidate_tier_orders_lan_tailscale_and_global_wan_fairly() {
        let lan: SocketAddr = "192.168.1.86:47890".parse().unwrap();
        let ts_v4: SocketAddr = "100.97.36.39:47890".parse().unwrap();
        let ts_v6: SocketAddr = "[fd7a:115c:a1e0::df01:242c]:47890".parse().unwrap();
        let pub_v6: SocketAddr = "[240e:36d:303:f00::1ba]:47890".parse().unwrap();

        assert_eq!(
            classify_direct_candidate_tier(lan),
            DirectCandidateTier::Lan
        );
        assert_eq!(
            classify_direct_candidate_tier(ts_v4),
            DirectCandidateTier::Tailscale
        );
        assert_eq!(
            classify_direct_candidate_tier(ts_v6),
            DirectCandidateTier::Tailscale
        );
        assert_eq!(
            classify_direct_candidate_tier(pub_v6),
            DirectCandidateTier::GlobalWan
        );

        // With Tailscale present, Tailscale gets a slight 40ms edge over global IPv6 so VPN-proxied
        // public IPv6 cannot hijack a direct Tailscale tunnel.
        let ts_delay = direct_candidate_launch_delay(DirectCandidateTier::Tailscale, true, true, 0);
        let v6_with_ts =
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, true, true, 0);
        assert!(ts_delay < v6_with_ts);

        // Without Tailscale (zero-VPN pure 5G), global IPv6 launches at the exact same Tier 2 slot.
        let v6_no_ts =
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, true, false, 0);
        assert_eq!(v6_no_ts, Duration::from_millis(80));
        assert_eq!(
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, false, false, 0),
            Duration::ZERO
        );

        // DP0: Give Tailscale 1,200ms ONLY when both a Tailscale candidate is configured AND the
        // local OS actually has an active Tailscale (`100.x` / `fd7a:115c:a1e0::/48`) route.
        assert_eq!(
            p2p_launch_delay(true, true, true, false),
            Some(Duration::from_millis(1_200))
        );
        assert_eq!(
            p2p_launch_delay(true, true, false, false),
            Some(Duration::from_millis(350))
        );
        assert_eq!(
            p2p_launch_delay(true, false, false, false),
            Some(Duration::from_millis(350))
        );
        assert_eq!(
            p2p_launch_delay(false, false, false, true),
            Some(Duration::from_millis(60))
        );
        assert_eq!(p2p_launch_delay(false, false, false, false), None);

        // DP2: Constrained WAN cwnd (<= 64 KiB) caps QUIC 0x17 FIFO to 3 shards (3,240 B).
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(16 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(64 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(256 * 1024),
            32 * 1024
        );

        // DP1: RTC reorder timeout stays >= FrameReassembler delivery deadline.
        assert!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(40), Duration::from_millis(5))
                >= rtc::FrameReassembler::delivery_deadline_for_rtt_and_jitter(
                    Duration::from_millis(40),
                    Duration::from_millis(5),
                )
        );
    }

    #[tokio::test]
    async fn happy_eyeballs_relay_grace_yields_to_direct_and_fast_fails_when_direct_dies() {
        // 1. p2p:relay finishes first while Tailscale / Direct IPv6 is still handshaking:
        //    relay MUST hold up to grace window and yield cleanly when Direct arrives, closing relay.
        let (tx, mut rx) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx, usb_rx) = watch::channel(true);
        let (_dir_tx, dir_rx) = watch::channel(false);
        let closed = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

        let tx_bg = tx.clone();
        tokio::spawn(async move {
            let _ = tx_bg
                .send(Ok(("relay_sess", "p2p:relay:00c67c4e".into(), "fp".into())))
                .await;
            tokio::time::sleep(Duration::from_millis(60)).await;
            let _ = tx_bg
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
        });
        drop(tx);

        let closed_ref = closed.clone();
        let (_lan_tx, lan_rx) = watch::channel(true);
        let winner = collect_happy_eyeballs_winner(
            &mut rx,
            &usb_rx,
            &dir_rx,
            &lan_rx,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            move |s| closed_ref.lock().unwrap().push(s),
        )
        .await
        .expect("direct winner");
        assert_eq!(winner.0, "tailscale_sess");
        assert_eq!(winner.1, "100.97.36.39:47890");
        assert_eq!(*closed.lock().unwrap(), vec!["relay_sess"]);

        // 2. When all direct candidates fail shortly after relay finishes, return relay immediately
        //    without waiting out the full 400ms grace timer.
        let (tx2, mut rx2) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx2, usb_rx2) = watch::channel(true);
        let (dir_tx2, dir_rx2) = watch::channel(false);
        let (_lan_tx2, lan_rx2) = watch::channel(true);
        let started = Instant::now();
        tokio::spawn(async move {
            let _ = tx2
                .send(Ok(("relay_sess", "p2p:relay:00c67c4e".into(), "fp".into())))
                .await;
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = dir_tx2.send(true);
            let _ = tx2.send(Err("direct failed".into())).await;
        });
        let winner2 = collect_happy_eyeballs_winner(
            &mut rx2,
            &usb_rx2,
            &dir_rx2,
            &lan_rx2,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            |_| {},
        )
        .await
        .expect("relay fallback");
        assert_eq!(winner2.0, "relay_sess");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "relay fallback must wake immediately when all direct candidates fail, elapsed={:?}",
            started.elapsed()
        );

        // 3. p2p:direct (hole-punched direct UDP) wins immediately with zero grace wait when no
        //    LAN candidate is pending.
        let (tx3, mut rx3) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx3, usb_rx3) = watch::channel(true);
        let (_dir_tx3, dir_rx3) = watch::channel(false);
        let (_lan_tx3, lan_rx3) = watch::channel(true);
        let started3 = Instant::now();
        tx3.send(Ok((
            "p2p_direct",
            "p2p:direct:00c67c4e".into(),
            "fp".into(),
        )))
        .await
        .unwrap();
        let winner3 = collect_happy_eyeballs_winner(
            &mut rx3,
            &usb_rx3,
            &dir_rx3,
            &lan_rx3,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            |_| {},
        )
        .await
        .expect("p2p direct winner");
        assert_eq!(winner3.0, "p2p_direct");
        assert!(started3.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn happy_eyeballs_lan_winner_grace_yields_to_in_flight_lan_and_fast_wakes_on_lan_failure()
    {
        let (tx, mut rx) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx, usb_rx) = watch::channel(true);
        let (_dir_tx, dir_rx) = watch::channel(false);
        let (_lan_tx, lan_rx) = watch::channel(false);
        let closed = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

        let tx_bg = tx.clone();
        tokio::spawn(async move {
            let _ = tx_bg
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx_bg
                .send(Ok(("lan_sess", "192.168.1.42:47890".into(), "fp".into())))
                .await;
        });
        drop(tx);

        let closed_ref = closed.clone();
        let winner = collect_happy_eyeballs_winner(
            &mut rx,
            &usb_rx,
            &dir_rx,
            &lan_rx,
            RELAY_WINNER_DIRECT_GRACE,
            LAN_WINNER_GRACE,
            move |s| closed_ref.lock().unwrap().push(s),
        )
        .await
        .expect("LAN winner");
        assert_eq!(winner.0, "lan_sess");
        assert_eq!(winner.1, "192.168.1.42:47890");
        assert_eq!(*closed.lock().unwrap(), vec!["tailscale_sess"]);

        let (tx2, mut rx2) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx2, usb_rx2) = watch::channel(true);
        let (_dir_tx2, dir_rx2) = watch::channel(false);
        let (lan_tx2, lan_rx2) = watch::channel(false);
        let started2 = Instant::now();
        tokio::spawn(async move {
            let _ = tx2
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = lan_tx2.send(true);
        });
        let winner2 = collect_happy_eyeballs_winner(
            &mut rx2,
            &usb_rx2,
            &dir_rx2,
            &lan_rx2,
            RELAY_WINNER_DIRECT_GRACE,
            Duration::from_millis(300),
            |_| {},
        )
        .await
        .expect("Tailscale fallback");
        assert_eq!(winner2.0, "tailscale_sess");
        assert!(started2.elapsed() < Duration::from_millis(120));
    }

    #[tokio::test]
    async fn p2p_loopback_fallback_when_direct_candidates_unreachable() {
        use vela_protocol::AudioCodec;

        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server
            .p2p_endpoint_id()
            .expect("p2p endpoint id must be present");
        let server_fp = server.fingerprint_hex();
        assert!(!p2p_id.is_empty());

        // Allocate and immediately drop a UDP socket to get an unreachable loopback port.
        let dead_port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let unreachable_addr: SocketAddr = format!("127.0.0.1:{dead_port}").parse().unwrap();

        let temp_root = std::env::temp_dir().join(format!(
            "vela_p2p_xfer_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let src_dir = temp_root.join("src");
        let dst_dir = temp_root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let file_bytes: Vec<u8> = (0..(96 * 1024 + 13)).map(|i| (i % 251) as u8).collect();
        let src_file = src_dir.join("p2p_test.bin");
        std::fs::write(&src_file, &file_bytes).unwrap();
        let expected_sha256 = {
            let mut h = Sha256::new();
            h.update(&file_bytes);
            let digest: [u8; 32] = h.finalize().into();
            format_fingerprint_hex(&digest)
        };

        let src_for_srv = src_file.clone();
        let expected_for_srv = expected_sha256.clone();
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept p2p session");
            assert!(session.remote_label().starts_with("p2p:"));
            let ping = session.recv_control().await.expect("recv p2p ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 2026 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 2026,
                    rtt_us: 500,
                    fps: 60,
                    bitrate_kbps: 15_000,
                })
                .await
                .expect("send p2p pong");

            session
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 2000,
                        width: 1280,
                        height: 720,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    Bytes::from_static(b"\x00\x00\x00\x01P2P_IDR"),
                )
                .await
                .expect("send p2p video");

            session
                .send_audio_frame(
                    AudioFrameHeader {
                        seq: 9,
                        pts_us: 99_000,
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Opus,
                    },
                    Bytes::from_static(b"P2P_OPUS"),
                )
                .await
                .expect("send p2p audio");

            let (sent_bytes, sent_sha) = session
                .send_file_stream(55, &src_for_srv)
                .await
                .expect("send p2p file");
            assert_eq!(sent_bytes, (96 * 1024 + 13) as u64);
            assert_eq!(sent_sha, expected_for_srv);

            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, label, _fp) = connect_race_with_p2p(
            &[unreachable_addr],
            Some(&server_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("p2p fallback connect must succeed");
        assert!(
            label.starts_with("p2p:direct:"),
            "expected direct local p2p path label, got {label}"
        );

        client
            .send_control(&ControlMessage::Ping { ts_us: 2026 })
            .await
            .expect("send p2p ping");
        let pong = client.recv_control().await.expect("recv p2p pong");
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 2026, .. }));

        let mut got_video = false;
        let mut got_audio = false;
        for _ in 0..2 {
            match client.recv_media().await.expect("recv p2p media") {
                ReceivedMedia::Video { payload, .. } => {
                    assert_eq!(&payload[..], b"\x00\x00\x00\x01P2P_IDR");
                    got_video = true;
                }
                ReceivedMedia::Audio { payload, .. } => {
                    assert_eq!(&payload[..], b"P2P_OPUS");
                    got_audio = true;
                }
                other => panic!("unexpected media: {other:?}"),
            }
        }
        assert!(got_video && got_audio);

        let (xfer_id, recv_path, recv_bytes, recv_sha) = client
            .accept_file_stream(&dst_dir)
            .await
            .expect("accept p2p file stream");
        assert_eq!(xfer_id, 55);
        assert_eq!(recv_bytes, file_bytes.len() as u64);
        assert_eq!(recv_sha, expected_sha256);
        assert_eq!(std::fs::read(&recv_path).unwrap(), file_bytes);

        client.close();
        server_task.await.unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn p2p_empty_candidates_dials_immediately() {
        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let server_fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept");
            let ping = session.recv_control().await.unwrap();
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 1 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 1,
                    rtt_us: 50,
                    fps: 60,
                    bitrate_kbps: 10_000,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let (client, label, _) = connect_race_with_p2p(
            &[],
            Some(&server_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("empty candidates with p2p enabled must connect immediately");
        assert!(label.starts_with("p2p:direct:"));
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 1, .. }));
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn p2p_verifies_remote_identity_instead_of_echoing_unverified_passthrough() {
        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let decoy_fp = "11".repeat(32);

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept p2p");
            let ping = sess.recv_control().await.unwrap();
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 1 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 1,
                rtt_us: 50,
                fps: 60,
                bitrate_kbps: 10_000,
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let (client, _label, verified_id) = connect_race_with_p2p(
            &[],
            Some(&decoy_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("p2p connect");
        assert_ne!(
            verified_id, decoy_fp,
            "P2P MUST NEVER echo unverified pinned_passthrough"
        );
        assert_eq!(verified_id, format!("p2p:{p2p_id}"));
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 1, .. }));
        client.close();
        srv_task.await.unwrap();
    }
}
