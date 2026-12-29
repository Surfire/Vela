//! Unified QUIC connection/stream enum dispatch (direct `quinn` QUIC + `iroh` P2P) and
//! transport path identity helpers. Zero `dyn` indirection on media hot paths.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use crate::TransportError;
use crate::congestion::create_client_udp_socket;
use crate::p2p;
use crate::rate_control::{DIRECT_MEASURED_LAN_MAX_RTT, PathIdentity, TransportPathKind};
use crate::tls::{self, format_fingerprint_hex};

pub(crate) fn close_p2p_endpoint(
    p2p_ep: &iroh::Endpoint,
    runtime: Option<&tokio::runtime::Handle>,
) {
    if p2p_ep.is_closed() {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let ep = p2p_ep.clone();
        handle.spawn(async move {
            ep.close().await;
        });
    } else if let Some(handle) = runtime {
        // Synchronous caller outside a Tokio worker thread (e.g. Windows `shutdown_host_cleanly`
        // or macOS `vela_server_stop`): close cleanly within a short bound before runtime teardown
        // so `iroh::Endpoint` never logs an ungraceful abort on Drop.
        let ep = p2p_ep.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(800), ep.close()).await;
            });
        }));
    }
}

pub(crate) struct OwnedP2pEndpoint {
    endpoint: iroh::Endpoint,
    runtime: Option<tokio::runtime::Handle>,
}

impl OwnedP2pEndpoint {
    pub(crate) fn new(endpoint: iroh::Endpoint) -> Self {
        Self {
            endpoint,
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    fn close_async(&self) {
        close_p2p_endpoint(&self.endpoint, self.runtime.as_ref());
    }
}

impl Drop for OwnedP2pEndpoint {
    fn drop(&mut self) {
        self.close_async();
    }
}

#[derive(Clone)]
pub(crate) enum QuicConn {
    Direct {
        conn: quinn::Connection,
        client_endpoint: Option<quinn::Endpoint>,
    },
    P2p {
        conn: iroh::endpoint::Connection,
        owned_endpoint: Option<Arc<OwnedP2pEndpoint>>,
    },
}

pub(crate) enum QuicSendStream {
    Direct(quinn::SendStream),
    P2p(iroh::endpoint::SendStream),
}

pub(crate) enum QuicRecvStream {
    Direct(quinn::RecvStream),
    P2p(iroh::endpoint::RecvStream),
}

impl QuicConn {
    pub(crate) async fn open_bi(&self) -> Result<(QuicSendStream, QuicRecvStream), TransportError> {
        match self {
            Self::Direct { conn, .. } => {
                let (s, r) = conn.open_bi().await?;
                Ok((QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
            }
            Self::P2p { conn, .. } => {
                let (s, r) = conn
                    .open_bi()
                    .await
                    .map_err(|e| TransportError::P2p(format!("open_bi failed: {e}")))?;
                Ok((QuicSendStream::P2p(s), QuicRecvStream::P2p(r)))
            }
        }
    }

    pub(crate) async fn accept_bi(
        &self,
    ) -> Result<(QuicSendStream, QuicRecvStream), TransportError> {
        match self {
            Self::Direct { conn, .. } => {
                let (s, r) = conn.accept_bi().await?;
                Ok((QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
            }
            Self::P2p { conn, .. } => {
                let (s, r) = conn
                    .accept_bi()
                    .await
                    .map_err(|e| TransportError::P2p(format!("accept_bi failed: {e}")))?;
                Ok((QuicSendStream::P2p(s), QuicRecvStream::P2p(r)))
            }
        }
    }

    pub(crate) async fn open_uni(&self) -> Result<QuicSendStream, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(QuicSendStream::Direct(conn.open_uni().await?)),
            Self::P2p { conn, .. } => {
                let s = conn
                    .open_uni()
                    .await
                    .map_err(|e| TransportError::P2p(format!("open_uni failed: {e}")))?;
                Ok(QuicSendStream::P2p(s))
            }
        }
    }

    pub(crate) async fn accept_uni(&self) -> Result<QuicRecvStream, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(QuicRecvStream::Direct(conn.accept_uni().await?)),
            Self::P2p { conn, .. } => {
                let r = conn
                    .accept_uni()
                    .await
                    .map_err(|e| TransportError::P2p(format!("accept_uni failed: {e}")))?;
                Ok(QuicRecvStream::P2p(r))
            }
        }
    }

    pub(crate) fn max_datagram_size(&self) -> Option<usize> {
        match self {
            Self::Direct { conn, .. } => conn.max_datagram_size(),
            Self::P2p { conn, .. } => conn.max_datagram_size(),
        }
    }

    pub(crate) fn datagram_send_buffer_space(&self) -> usize {
        match self {
            Self::Direct { conn, .. } => conn.datagram_send_buffer_space(),
            Self::P2p { conn, .. } => conn.datagram_send_buffer_space(),
        }
    }

    pub(crate) fn cwnd_bytes(&self) -> u64 {
        match self {
            Self::Direct { conn, .. } => conn.stats().path.cwnd,
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| p.stats().cwnd)
                    .unwrap_or(0)
            }
        }
    }

    pub(crate) fn send_datagram(&self, data: Bytes) -> Result<(), TransportError> {
        match self {
            Self::Direct { conn, .. } => conn
                .send_datagram(data)
                .map_err(|e| TransportError::Tls(format!("send_datagram failed: {e}"))),
            Self::P2p { conn, .. } => conn
                .send_datagram(data)
                .map_err(|e| TransportError::P2p(format!("send_datagram failed: {e}"))),
        }
    }

    pub(crate) async fn read_datagram(&self) -> Result<Bytes, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(conn.read_datagram().await?),
            Self::P2p { conn, .. } => conn
                .read_datagram()
                .await
                .map_err(|e| TransportError::P2p(format!("read_datagram failed: {e}"))),
        }
    }

    pub(crate) fn rtt(&self) -> Duration {
        match self {
            Self::Direct { conn, .. } => conn.rtt(),
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| p.rtt())
                    .unwrap_or(Duration::from_millis(50))
            }
        }
    }

    /// Returns cumulative `(lost_packets, sent_packets, selected_path_addr, raw_congestion_events)`
    /// so `VelaSession` can maintain strictly monotonic congestion counts across path switches.
    pub(crate) fn stats_snapshot_with_path(&self) -> (u64, u64, Option<iroh::TransportAddr>, u64) {
        let (lost, sent, addr, cong, _, _) = self.abr_stats_snapshot_with_path();
        (lost, sent, addr, cong)
    }

    /// Returns `(lost_packets, sent_packets, selected_path_addr, raw_congestion_events, cwnd_bytes, sent_bytes)`
    /// across both direct `quinn` QUIC and `iroh` P2P sessions.
    pub(crate) fn abr_stats_snapshot_with_path(
        &self,
    ) -> (u64, u64, Option<iroh::TransportAddr>, u64, u64, u64) {
        match self {
            Self::Direct { conn, .. } => {
                let stats = conn.stats();
                let p = stats.path;
                (
                    p.lost_packets,
                    p.sent_packets,
                    None,
                    p.congestion_events,
                    p.cwnd,
                    stats.udp_tx.bytes,
                )
            }
            Self::P2p { conn, .. } => {
                let (lost, sent, addr, cong) = p2p::p2p_selected_path_stats(conn);
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                let cwnd = chosen.map(|p| p.stats().cwnd).unwrap_or(0);
                let sent_bytes = conn.stats().sent_bytes;
                (lost, sent, addr, cong, cwnd, sent_bytes)
            }
        }
    }

    pub(crate) fn remote_address(&self) -> SocketAddr {
        match self {
            Self::Direct { conn, .. } => normalize_mapped_v4(conn.remote_address()),
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                if let Some(path) = chosen
                    && let iroh::TransportAddr::Ip(addr) = path.remote_addr()
                {
                    return normalize_mapped_v4(*addr);
                }
                SocketAddr::from(([0, 0, 0, 0], 0))
            }
        }
    }

    pub(crate) fn remote_label(&self) -> String {
        match self {
            Self::Direct { conn, .. } => normalize_mapped_v4(conn.remote_address()).to_string(),
            Self::P2p { conn, .. } => p2p::classify_p2p_path(conn),
        }
    }

    pub(crate) fn is_p2p_direct(&self) -> bool {
        match self {
            Self::Direct { .. } => false,
            Self::P2p { conn, .. } => p2p::is_p2p_direct(conn),
        }
    }

    pub(crate) fn path_identity(
        &self,
        is_usb_bridge: bool,
        observed_rtt: Option<Duration>,
    ) -> PathIdentity {
        if is_usb_bridge {
            let addr = normalize_mapped_v4(self.remote_address());
            return PathIdentity {
                kind: TransportPathKind::UsbBridge,
                is_usb_bridge: true,
                is_p2p: false,
                is_direct_ip: true,
                opaque_key: hash_path_key(1, &addr.ip().to_string()),
            };
        }
        let lan_rtt_confirmed =
            observed_rtt.is_some_and(|d| !d.is_zero() && d < Duration::from_millis(15));
        match self {
            Self::Direct { conn, .. } => {
                path_identity_for_direct_socket(conn.remote_address(), observed_rtt)
            }
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                match chosen.map(|p| p.remote_addr().clone()) {
                    Some(iroh::TransportAddr::Ip(raw_addr)) => {
                        path_identity_for_p2p_ip(raw_addr, lan_rtt_confirmed)
                    }
                    Some(iroh::TransportAddr::Relay(url)) => PathIdentity {
                        kind: TransportPathKind::Relay,
                        is_usb_bridge: false,
                        is_p2p: true,
                        is_direct_ip: false,
                        opaque_key: hash_path_key(4, url.as_str()),
                    },
                    _ => PathIdentity {
                        kind: TransportPathKind::Unknown,
                        is_usb_bridge: false,
                        is_p2p: true,
                        is_direct_ip: false,
                        opaque_key: hash_path_key(5, "unknown-p2p"),
                    },
                }
            }
        }
    }

    pub(crate) fn peer_auth_id(&self) -> Option<String> {
        match self {
            Self::Direct { conn, .. } => tls::extract_peer_client_fingerprint(conn)
                .map(|fp| format!("tls:{}", format_fingerprint_hex(&fp))),
            Self::P2p { conn, .. } => Some(format!("p2p:{}", conn.remote_id())),
        }
    }

    pub(crate) fn peer_ed25519_pubkey_hex(&self) -> Option<String> {
        match self {
            Self::Direct { conn, .. } => {
                tls::extract_peer_client_ed25519_pubkey(conn).map(|pk| format_fingerprint_hex(&pk))
            }
            Self::P2p { conn, .. } => Some(conn.remote_id().to_string()),
        }
    }

    pub(crate) async fn rebind_network(&self) -> Result<(), TransportError> {
        match self {
            Self::Direct {
                client_endpoint: Some(ep),
                ..
            } => {
                let prefer_v6 = ep.local_addr().map(|a| a.is_ipv6()).unwrap_or(true);
                let (sock, _) = create_client_udp_socket(prefer_v6)?;
                ep.rebind(sock)?;
                Ok(())
            }
            Self::Direct {
                client_endpoint: None,
                ..
            } => Ok(()),
            Self::P2p {
                owned_endpoint: Some(ep),
                ..
            } => {
                ep.endpoint.network_change().await;
                Ok(())
            }
            Self::P2p {
                owned_endpoint: None,
                ..
            } => Ok(()),
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        match self {
            Self::Direct { conn, .. } => conn.close_reason().is_some(),
            Self::P2p { conn, .. } => conn.close_reason().is_some(),
        }
    }

    pub(crate) fn application_close_detail(&self) -> Option<(u64, String)> {
        match self {
            Self::Direct { conn, .. } => match conn.close_reason() {
                Some(quinn::ConnectionError::ApplicationClosed(close)) => Some((
                    close.error_code.into_inner(),
                    String::from_utf8_lossy(&close.reason).into_owned(),
                )),
                _ => None,
            },
            Self::P2p { conn, .. } => match conn.close_reason() {
                Some(iroh::endpoint::ConnectionError::ApplicationClosed(close)) => Some((
                    close.error_code.into_inner(),
                    String::from_utf8_lossy(&close.reason).into_owned(),
                )),
                _ => None,
            },
        }
    }

    pub(crate) fn close_with_code(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Direct { conn, .. } => conn.close(code.into(), reason),
            Self::P2p {
                conn,
                owned_endpoint,
            } => {
                conn.close(code.into(), reason);
                if let Some(ep) = owned_endpoint {
                    ep.close_async();
                }
            }
        }
    }

    pub(crate) fn close(&self) {
        self.close_with_code(0, b"bye");
    }
}

impl QuicSendStream {
    pub(crate) async fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        match self {
            Self::Direct(s) => Ok(s.write_all(buf).await?),
            Self::P2p(s) => s
                .write_all(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream write failed: {e}"))),
        }
    }

    pub(crate) fn set_priority(&self, priority: i32) {
        match self {
            Self::Direct(s) => {
                let _ = s.set_priority(priority);
            }
            Self::P2p(s) => {
                let _ = s.set_priority(priority);
            }
        }
    }

    pub(crate) fn finish(&mut self) {
        match self {
            Self::Direct(s) => {
                let _ = s.finish();
            }
            Self::P2p(s) => {
                let _ = s.finish();
            }
        }
    }

    pub(crate) fn reset(&mut self, code: u32) {
        match self {
            Self::Direct(s) => {
                let _ = s.reset(code.into());
            }
            Self::P2p(s) => {
                let _ = s.reset(code.into());
            }
        }
    }

    pub(crate) async fn stopped(&mut self) {
        match self {
            Self::Direct(s) => {
                let _ = s.stopped().await;
            }
            Self::P2p(s) => {
                let _ = s.stopped().await;
            }
        }
    }
}

impl QuicRecvStream {
    pub(crate) async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), TransportError> {
        match self {
            Self::Direct(r) => Ok(r.read_exact(buf).await?),
            Self::P2p(r) => r
                .read_exact(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_exact failed: {e}"))),
        }
    }

    /// Cancel-safe single-chunk read suitable for incremental Stream-0 control framing.
    /// Dropping the returned future before completion never consumes stream bytes.
    pub(crate) async fn read_control_chunk(
        &mut self,
        buf: &mut [u8],
    ) -> Result<Option<usize>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::Read(quinn::ReadExactError::ReadError(e))),
            Self::P2p(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("control stream read error: {e}"))),
        }
    }

    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::FileTransfer(format!("stream read error: {e}"))),
            Self::P2p(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read error: {e}"))),
        }
    }

    pub(crate) async fn read_to_end(
        &mut self,
        size_limit: usize,
    ) -> Result<Vec<u8>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read_to_end(size_limit)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_to_end error: {e}"))),
            Self::P2p(r) => r
                .read_to_end(size_limit)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_to_end error: {e}"))),
        }
    }

    pub(crate) fn stop(&mut self, code: u32) {
        match self {
            Self::Direct(r) => {
                let _ = r.stop(code.into());
            }
            Self::P2p(r) => {
                let _ = r.stop(code.into());
            }
        }
    }
}

pub(crate) fn normalize_mapped_v4(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::from((v4, v6.port()))
            } else {
                SocketAddr::V6(v6)
            }
        }
        other => other,
    }
}

/// Builds a [`PathIdentity`] for a Direct QUIC UDP peer, hashing ONLY the normalized IP address
/// (ignoring ephemeral UDP port-only rebinds from cellular CGNAT churn so GCC/pacer/IDR do not reset).
///
/// Direct sockets (including Tailscale CGNAT `100.64.0.0/10` or local IPv6 direct) whose live
/// measured RTT is `< 10ms` (`DIRECT_MEASURED_LAN_MAX_RTT`) are classified as `LanDirect` so local
/// Tailscale LAN sessions receive full LAN-grade startup and ABR policy without false WAN
/// throttling, while RFC 1918 sockets with `rtt >= 15ms` remain `WanDirect`.
pub(crate) fn path_identity_for_direct_socket(
    raw_addr: SocketAddr,
    observed_rtt: Option<Duration>,
) -> PathIdentity {
    let lan_rtt_confirmed =
        observed_rtt.is_some_and(|d| !d.is_zero() && d < Duration::from_millis(15));
    let measured_lan_rtt =
        observed_rtt.is_some_and(|d| !d.is_zero() && d < DIRECT_MEASURED_LAN_MAX_RTT);
    let addr = normalize_mapped_v4(raw_addr);
    let ip = addr.ip();
    let kind = if ip.is_loopback() {
        if lan_rtt_confirmed {
            TransportPathKind::LanDirect
        } else {
            TransportPathKind::Unknown
        }
    } else if is_private_lan_ip(ip) {
        if lan_rtt_confirmed {
            TransportPathKind::LanDirect
        } else if observed_rtt.is_some() {
            TransportPathKind::WanDirect
        } else {
            TransportPathKind::Unknown
        }
    } else if measured_lan_rtt {
        TransportPathKind::LanDirect
    } else {
        TransportPathKind::WanDirect
    };
    PathIdentity {
        kind,
        is_usb_bridge: false,
        is_p2p: false,
        is_direct_ip: true,
        opaque_key: hash_path_key(2, &ip.to_string()),
    }
}

/// Builds a [`PathIdentity`] for an `iroh` P2P direct IP path, hashing ONLY the normalized IP
/// address so high-speed rail CGNAT UDP port rebinds never trigger false full BWE/pacer resets.
pub(crate) fn path_identity_for_p2p_ip(
    raw_addr: SocketAddr,
    lan_rtt_confirmed: bool,
) -> PathIdentity {
    let addr = normalize_mapped_v4(raw_addr);
    let ip = addr.ip();
    let kind = if is_private_lan_ip(ip) && lan_rtt_confirmed {
        TransportPathKind::LanDirect
    } else {
        TransportPathKind::WanDirect
    };
    PathIdentity {
        kind,
        is_usb_bridge: false,
        is_p2p: true,
        is_direct_ip: true,
        opaque_key: hash_path_key(3, &ip.to_string()),
    }
}

/// FNV-1a 64-bit hash used to build opaque `PathIdentity::opaque_key` values without exposing
/// raw IP addresses, relay URLs, or peer IDs in telemetry or logs.
fn hash_path_key(tag: u8, s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h ^= u64::from(tag);
    h = h.wrapping_mul(0x0100_0000_01b3);
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Returns `true` strictly for RFC 1918 / link-local / IPv6 ULA & link-local private LAN
/// addresses, excluding loopback (`127/8`, `::1`) and Tailscale CGNAT (`100.64.0.0/10`).
pub(crate) fn is_private_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_cgnat = oct[0] == 100 && (64..=127).contains(&oct[1]);
            !v4.is_loopback() && !is_cgnat && (v4.is_private() || v4.is_link_local())
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_private_lan_ip(std::net::IpAddr::V4(mapped_v4));
            }
            if v6.is_loopback() {
                return false;
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            is_ula || is_link_local
        }
    }
}

/// Creates a server UDP socket for `bind_addr`.
///
#[cfg(test)]
mod tests {
    use super::*;
    use crate::VelaServer;

    #[test]
    fn path_identity_ignores_same_ip_udp_port_rebind_and_detects_ip_switch() {
        let rtt = Some(Duration::from_millis(36));

        // Direct UDP CGNAT port churn (`:58577` -> `:58578` on same IPv4 or IPv4-mapped IPv6)
        let d1 = path_identity_for_direct_socket("203.0.113.42:58577".parse().unwrap(), rtt);
        let d2 = path_identity_for_direct_socket("203.0.113.42:58578".parse().unwrap(), rtt);
        let d3 =
            path_identity_for_direct_socket("[::ffff:203.0.113.42]:61234".parse().unwrap(), rtt);
        assert!(!d2.is_path_switch_from(d1));
        assert!(!d3.is_path_switch_from(d1));

        // Genuine IP change (e.g. Wi-Fi <-> 5G cell handoff) MUST still be detected as path switch.
        let d_other_ip =
            path_identity_for_direct_socket("198.51.100.7:58577".parse().unwrap(), rtt);
        assert!(d_other_ip.is_path_switch_from(d1));

        // P2P direct IP CGNAT port churn (`:40111` -> `:40999`) MUST NOT reset GCC/pacer/IDR.
        let p1 = path_identity_for_p2p_ip("203.0.113.42:40111".parse().unwrap(), false);
        let p2 = path_identity_for_p2p_ip("203.0.113.42:40999".parse().unwrap(), false);
        let p_other = path_identity_for_p2p_ip("198.51.100.7:40111".parse().unwrap(), false);
        assert!(!p2.is_path_switch_from(p1));
        assert!(p_other.is_path_switch_from(p1));
    }

    #[test]
    fn measured_rtt_direct_path_classification_promotes_local_tailscale_and_demotes_wan_rfc1918() {
        use crate::rate_control::{
            InitialVideoCapabilities, STARTUP_LAN_KBPS, initial_video_policy,
        };
        let ts_lan = path_identity_for_direct_socket(
            "100.97.36.39:47890".parse().unwrap(),
            Some(Duration::from_millis(3)),
        );
        assert_eq!(ts_lan.kind, TransportPathKind::LanDirect);
        let ts_policy = initial_video_policy(
            ts_lan.kind,
            Some(Duration::from_millis(3)),
            InitialVideoCapabilities::default(),
        );
        assert_eq!(ts_policy.path_kind, TransportPathKind::LanDirect);
        assert_eq!(ts_policy.initial_bitrate_kbps, STARTUP_LAN_KBPS);

        let ts_wan = path_identity_for_direct_socket(
            "100.97.36.39:47890".parse().unwrap(),
            Some(Duration::from_millis(30)),
        );
        assert_eq!(ts_wan.kind, TransportPathKind::WanDirect);
        let ts_none = path_identity_for_direct_socket("100.97.36.39:47890".parse().unwrap(), None);
        assert_eq!(ts_none.kind, TransportPathKind::WanDirect);

        let rfc1918_lan = path_identity_for_direct_socket(
            "192.168.1.42:47890".parse().unwrap(),
            Some(Duration::from_millis(4)),
        );
        assert_eq!(rfc1918_lan.kind, TransportPathKind::LanDirect);
        let rfc1918_wan = path_identity_for_direct_socket(
            "192.168.1.42:47890".parse().unwrap(),
            Some(Duration::from_millis(15)),
        );
        assert_eq!(rfc1918_wan.kind, TransportPathKind::WanDirect);
    }

    #[test]
    fn path_switch_hysteresis_absorbs_same_ip_wifi_jitter_and_triggers_sustained_roam_or_ip_change()
    {
        use crate::rate_control::{PathSwitchHysteresis, SAME_ENDPOINT_WAN_DEMOTE_POLLS};

        let mut hyst = PathSwitchHysteresis::default();
        let lan_addr: SocketAddr = "192.168.1.42:47890".parse().unwrap();
        let ts_addr: SocketAddr = "100.97.36.39:47890".parse().unwrap();
        let other_addr: SocketAddr = "198.51.100.7:47890".parse().unwrap();

        let prev_lan = path_identity_for_direct_socket(lan_addr, Some(Duration::from_millis(1)));
        assert_eq!(prev_lan.kind, TransportPathKind::LanDirect);
        for ms in [14u64, 15, 16, 18, 22, 25, 29, 16, 15, 20] {
            let rtt = Some(Duration::from_millis(ms));
            let cur = path_identity_for_direct_socket(lan_addr, rtt);
            assert!(cur.is_same_endpoint_as(prev_lan));
            assert!(!hyst.evaluate(prev_lan, cur, rtt));
        }

        let prev_ts_lan = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(3)));
        assert_eq!(prev_ts_lan.kind, TransportPathKind::LanDirect);
        for ms in [10u64, 14, 16, 20, 28, 12] {
            let rtt = Some(Duration::from_millis(ms));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            assert!(!hyst.evaluate(prev_ts_lan, cur, rtt));
        }

        for _ in 0..(SAME_ENDPOINT_WAN_DEMOTE_POLLS - 1) {
            let rtt = Some(Duration::from_millis(55));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            assert!(!hyst.evaluate(prev_ts_lan, cur, rtt));
        }
        let brief_drop_rtt = Some(Duration::from_millis(24));
        let brief_drop_cur = path_identity_for_direct_socket(ts_addr, brief_drop_rtt);
        assert!(!hyst.evaluate(prev_ts_lan, brief_drop_cur, brief_drop_rtt));

        let mut fired_on_poll = None;
        for poll in 1..=SAME_ENDPOINT_WAN_DEMOTE_POLLS {
            let rtt = Some(Duration::from_millis(55));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            if hyst.evaluate(prev_ts_lan, cur, rtt) {
                fired_on_poll = Some(poll);
            }
        }
        assert_eq!(fired_on_poll, Some(SAME_ENDPOINT_WAN_DEMOTE_POLLS));

        let prev_ts_wan = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(55)));
        let cur_low = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(4)));
        assert!(!hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));
        assert!(!hyst.evaluate(prev_ts_wan, prev_ts_wan, Some(Duration::from_millis(40))));
        assert!(!hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));
        assert!(hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));

        let other_ip_wan =
            path_identity_for_direct_socket(other_addr, Some(Duration::from_millis(20)));
        assert!(!other_ip_wan.is_same_endpoint_as(prev_lan));
        assert!(hyst.evaluate(prev_lan, other_ip_wan, Some(Duration::from_millis(20))));
        let unknown_same_ip = PathIdentity {
            kind: TransportPathKind::Unknown,
            ..prev_lan
        };
        assert!(hyst.evaluate(unknown_same_ip, prev_lan, Some(Duration::from_millis(2))));
    }

    #[test]
    fn p2p_server_close_from_non_tokio_thread_closes_iroh_endpoint_cleanly() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build test runtime");
        let server = rt
            .block_on(async {
                VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None).await
            })
            .expect("bind p2p server");
        let ep = server
            .p2p_endpoint
            .as_ref()
            .expect("p2p endpoint should be present")
            .clone();
        assert!(!ep.is_closed(), "endpoint should be open before close()");

        // Simulate Windows `shutdown_host_cleanly` / macOS `vela_server_stop` calling `close()`
        // from an external non-Tokio OS thread right before tearing down the runtime.
        let handle = std::thread::spawn(move || {
            server.close();
            server
        });
        let server = handle.join().expect("close thread panicked");
        assert!(
            ep.is_closed(),
            "VelaServer::close() from non-Tokio thread must close iroh::Endpoint cleanly"
        );
        drop(server);
        rt.shutdown_timeout(Duration::from_secs(2));
    }
}
