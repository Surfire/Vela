//! Pure-Rust `iroh` P2P NAT traversal & relay transport for Vela.
//!
//! Provides Ed25519 identity persistence (`p2p_secret.key` / `p2p_client_secret.key`),
//! custom relay URL support, BBRv3 congestion control, QUIC datagrams, and
//! NAT hole-punching + encrypted relay fallback over QUIC without any Go runtime or
//! Android `VpnService` conflict.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use noq_proto::congestion::Bbr3Config;
use vela_protocol::QUIC_RFC9000_MIN_UDP_PAYLOAD;

use crate::TransportError;

/// ALPN protocol identifier for Vela over `iroh` P2P QUIC connections.
pub const VELA_P2P_ALPN: &[u8] = b"vela/2";

/// Installs the Android `JavaVM` + `ApplicationContext` into `iroh`'s DNS resolver (`ndk-context`)
/// so system DNS lookups on Android (Wi-Fi / 5G cellular / IPv6) never panic or fall back blindly.
///
/// # Safety
/// Both `java_vm` and `application_context` must be valid JNI pointers that outlive the process.
#[cfg(target_os = "android")]
pub unsafe fn install_android_jni_context(
    java_vm: *mut std::ffi::c_void,
    application_context: *mut std::ffi::c_void,
) {
    unsafe {
        iroh::dns::install_android_jni_context(java_vm, application_context);
    }
}

const P2P_SECRET_KEY_FILENAME: &str = "p2p_secret.key";
const P2P_CLIENT_SECRET_KEY_FILENAME: &str = "p2p_client_secret.key";

#[cfg(test)]
fn test_memory_lookup() -> &'static iroh::address_lookup::memory::MemoryLookup {
    static LOOKUP: std::sync::OnceLock<iroh::address_lookup::memory::MemoryLookup> =
        std::sync::OnceLock::new();
    LOOKUP.get_or_init(iroh::address_lookup::memory::MemoryLookup::new)
}

/// Guard that gracefully closes a client `iroh::Endpoint` if a dial future is dropped/aborted
/// (e.g. when a direct LAN candidate wins the Happy Eyeballs race).
struct CloseOnDropEndpoint(Option<Endpoint>);

impl CloseOnDropEndpoint {
    fn new(ep: Endpoint) -> Self {
        Self(Some(ep))
    }

    fn take(&mut self) -> Option<Endpoint> {
        self.0.take()
    }
}

impl Drop for CloseOnDropEndpoint {
    fn drop(&mut self) {
        if let Some(ep) = self.0.take()
            && !ep.is_closed()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                ep.close().await;
            });
        }
    }
}

fn load_or_generate_secret_key_named(
    cert_dir: Option<&Path>,
    filename: &str,
) -> Result<SecretKey, TransportError> {
    let Some(dir) = cert_dir else {
        return Ok(SecretKey::generate());
    };

    fs::create_dir_all(dir)?;
    let key_path = dir.join(filename);
    if key_path.exists() {
        let raw = fs::read(&key_path)?;
        let arr: [u8; 32] = raw.try_into().map_err(|v: Vec<u8>| {
            TransportError::P2p(format!(
                "invalid {filename} length: expected 32 bytes, got {}",
                v.len()
            ))
        })?;
        return Ok(SecretKey::from_bytes(&arr));
    }

    let key = SecretKey::generate();
    let bytes = key.to_bytes();
    crate::tls::write_private_file(&key_path, &bytes)?;
    Ok(key)
}

/// Loads a persistent 32-byte Ed25519 `SecretKey` from `<cert_dir>/p2p_secret.key`,
/// or generates and saves one (`0600` permissions on Unix).
/// When `cert_dir` is `None`, generates an ephemeral key in memory.
pub fn load_or_generate_secret_key(cert_dir: Option<&Path>) -> Result<SecretKey, TransportError> {
    load_or_generate_secret_key_named(cert_dir, P2P_SECRET_KEY_FILENAME)
}

/// Loads or derives the client's unified Ed25519 `SecretKey` for `iroh` P2P.
///
/// Reuses the exact 32-byte Ed25519 private seed from `default_client_identity()` (`client_key.der`)
/// so a single paired device presents the same cryptographic Ed25519 public key across LAN/Tailscale/USB
/// mTLS 1.3 and `iroh` P2P (preventing cross-transport 401 re-pairing failures). Falls back to
/// `<client_identity_dir>/p2p_client_secret.key` only if the TLS identity is non-Ed25519.
pub fn load_or_generate_client_secret_key() -> Result<SecretKey, TransportError> {
    if let Ok(identity) = crate::tls::default_client_identity()
        && let Some(seed) = identity.ed25519_secret_seed()
    {
        return Ok(SecretKey::from_bytes(&seed));
    }
    let dir = crate::tls::client_identity_dir();
    load_or_generate_secret_key_named(dir.as_deref(), P2P_CLIENT_SECRET_KEY_FILENAME)
}

/// Validates and parses an optional custom relay URL (`https://...` or `http://...`).
/// Empty or whitespace-only strings return `Ok(None)`.
pub fn parse_custom_relay_url(raw: Option<&str>) -> Result<Option<RelayUrl>, TransportError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(TransportError::P2p(format!(
            "custom relay URL must start with https:// or http://: {trimmed}"
        )));
    }
    let url = trimmed
        .parse::<RelayUrl>()
        .map_err(|e| TransportError::P2p(format!("invalid custom relay URL '{trimmed}': {e}")))?;
    Ok(Some(url))
}

fn build_p2p_transport_config() -> QuicTransportConfig {
    let mut builder = QuicTransportConfig::builder()
        .initial_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD)
        .min_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD)
        .mtu_discovery_config(None)
        .congestion_controller_factory(Arc::new(Bbr3Config::default()))
        .datagram_receive_buffer_size(Some(64 * 1024))
        .datagram_send_buffer_size(64 * 1024)
        .keep_alive_interval(Duration::from_secs(5))
        .max_concurrent_uni_streams(256u32.into())
        .max_concurrent_bidi_streams(16u32.into());
    if let Ok(timeout) = Duration::from_secs(30).try_into() {
        builder = builder.max_idle_timeout(Some(timeout));
    }
    builder.build()
}

/// Binds an `iroh` P2P server endpoint accepting `VELA_P2P_ALPN` connections.
/// Uses `presets::N0` by default, or `RelayMode::Custom` when `custom_relay_url` is non-empty.
pub async fn bind_p2p_server(
    cert_dir: Option<&Path>,
    custom_relay_url: Option<&str>,
) -> Result<Endpoint, TransportError> {
    crate::tls::install_crypto_provider();
    let secret_key = load_or_generate_secret_key(cert_dir)?;
    let relay_url = parse_custom_relay_url(custom_relay_url)?;

    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .alpns(vec![VELA_P2P_ALPN.to_vec()])
        .transport_config(build_p2p_transport_config());

    if let Some(url) = relay_url {
        builder = builder.relay_mode(RelayMode::custom([url]));
    }

    #[cfg(test)]
    let use_local_test_lookup = custom_relay_url.is_none_or(|s| s.trim().is_empty());
    #[cfg(test)]
    if use_local_test_lookup {
        builder = builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .address_lookup(test_memory_lookup().clone());
    }

    let endpoint = builder
        .bind()
        .await
        .map_err(|e| TransportError::P2p(format!("failed to bind P2P server endpoint: {e}")))?;

    #[cfg(test)]
    if use_local_test_lookup {
        let local_addrs = endpoint.bound_sockets().into_iter().map(|mut sock| {
            if sock.ip().is_unspecified() {
                sock.set_ip(match sock.ip() {
                    std::net::IpAddr::V4(_) => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    std::net::IpAddr::V6(_) => std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                });
            }
            TransportAddr::Ip(sock)
        });
        test_memory_lookup()
            .set_endpoint_info(EndpointAddr::from_parts(endpoint.id(), local_addrs));
    }

    Ok(endpoint)
}

/// Returns `true` when the currently selected `iroh` path is a direct IP/UDP hole-punched path
/// rather than a relayed path (evaluated live so Relay -> Direct upgrades are reflected immediately).
pub fn is_p2p_direct(conn: &Connection) -> bool {
    let paths = conn.paths();
    let chosen = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next());
    chosen.is_some_and(|p| p.is_ip())
}

/// Classifies an active `iroh` P2P connection path live into `"p2p:direct:<short_id>"`
/// or `"p2p:relay:<short_id>"`.
pub fn classify_p2p_path(conn: &Connection) -> String {
    let short_id = conn.remote_id().fmt_short();
    if is_p2p_direct(conn) {
        format!("p2p:direct:{short_id}")
    } else {
        format!("p2p:relay:{short_id}")
    }
}

/// Accumulates strictly monotonic `congestion_events` across `iroh` Relay <-> Direct
/// selected-path switches and path counter resets so downstream ABR `saturating_sub`
/// deltas never mask congestion after handoffs.
#[derive(Debug, Default)]
pub struct MonotonicCongestionAccumulator {
    total: u64,
    last_anon_raw: u64,
    per_path_last: std::collections::HashMap<TransportAddr, u64>,
}

impl MonotonicCongestionAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a raw counter without a path identity, accumulating a baseline offset whenever
    /// `raw` regresses below the previous observation.
    pub fn observe_raw(&mut self, raw: u64) -> u64 {
        let delta = if raw >= self.last_anon_raw {
            raw - self.last_anon_raw
        } else {
            raw
        };
        self.last_anon_raw = raw;
        self.total = self.total.saturating_add(delta);
        self.total
    }

    /// Records a selected-path counter keyed by its `TransportAddr`.
    /// - Switching to a fresh path starting at `0` preserves `total` (`delta = 0`), and the
    ///   very first congestion event (`raw = 1`) immediately yields `+1`.
    /// - Switching back to a previously observed path continues from its last known count
    ///   without phantom spikes, while any counter regression resets that path's baseline.
    pub fn observe_path(&mut self, path_key: Option<TransportAddr>, raw: u64) -> u64 {
        let Some(addr) = path_key else {
            return self.observe_raw(raw);
        };
        let delta = match self.per_path_last.get(&addr).copied() {
            Some(prev) if raw >= prev => raw - prev,
            _ => raw,
        };
        if self.per_path_last.len() >= 32 && !self.per_path_last.contains_key(&addr) {
            self.per_path_last.clear();
        }
        self.per_path_last.insert(addr, raw);
        self.total = self.total.saturating_add(delta);
        self.total
    }

    pub fn total(&self) -> u64 {
        self.total
    }
}

/// Extracts `(lost_packets, sent_packets, selected_path_addr, raw_congestion_events)` for an
/// `iroh` connection so `VelaSession` can feed `MonotonicCongestionAccumulator`.
pub(crate) fn p2p_selected_path_stats(conn: &Connection) -> (u64, u64, Option<TransportAddr>, u64) {
    let conn_stats = conn.stats();
    let paths = conn.paths();
    let chosen = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next());
    let (selected_addr, congestion_events) = chosen
        .map(|p| (Some(p.remote_addr().clone()), p.stats().congestion_events))
        .unwrap_or((None, 0));
    (
        conn_stats.lost_packets,
        conn_stats.sent_packets,
        selected_addr,
        congestion_events,
    )
}

/// Extracts cumulative `(lost_packets, sent_packets, congestion_events)` for an `iroh` connection.
pub fn p2p_path_stats(conn: &Connection) -> (u64, u64, u64) {
    let (lost, sent, _, congestion_events) = p2p_selected_path_stats(conn);
    (lost, sent, congestion_events)
}

/// Dials a remote Vela Host by its `EndpointId` over `iroh` P2P (with optional custom relay URL),
/// using the persistent client P2P Ed25519 identity when `client_identity_dir` is configured.
/// Cryptographically verifies `conn.remote_id() == expected_endpoint_id`.
pub async fn dial_p2p(
    endpoint_id_str: &str,
    custom_relay_url: Option<&str>,
    timeout: Duration,
) -> Result<(Endpoint, Connection, String), TransportError> {
    let secret_key = load_or_generate_client_secret_key()?;
    dial_p2p_with_key(endpoint_id_str, custom_relay_url, secret_key, timeout).await
}

/// Dials a remote Vela Host over `iroh` P2P with an explicit client Ed25519 `SecretKey`.
pub async fn dial_p2p_with_key(
    endpoint_id_str: &str,
    custom_relay_url: Option<&str>,
    client_secret_key: SecretKey,
    timeout: Duration,
) -> Result<(Endpoint, Connection, String), TransportError> {
    crate::tls::install_crypto_provider();
    let endpoint_id: EndpointId = endpoint_id_str
        .trim()
        .parse()
        .map_err(|e| TransportError::P2p(format!("invalid P2P endpoint ID: {e}")))?;
    let relay_url = parse_custom_relay_url(custom_relay_url)?;

    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(client_secret_key)
        .transport_config(build_p2p_transport_config());
    if let Some(ref url) = relay_url {
        builder = builder.relay_mode(RelayMode::custom([url.clone()]));
    }

    #[cfg(test)]
    if relay_url.is_none() {
        builder = builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .address_lookup(test_memory_lookup().clone());
    }

    let endpoint = builder
        .bind()
        .await
        .map_err(|e| TransportError::P2p(format!("failed to bind P2P client endpoint: {e}")))?;
    let mut guard = CloseOnDropEndpoint::new(endpoint.clone());

    let target = match relay_url {
        Some(url) => EndpointAddr::from_parts(endpoint_id, [TransportAddr::Relay(url)]),
        None => EndpointAddr::new(endpoint_id),
    };

    let conn = match tokio::time::timeout(timeout, endpoint.connect(target, VELA_P2P_ALPN)).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            if let Some(ep) = guard.take() {
                ep.close().await;
            }
            return Err(TransportError::P2p(format!("P2P connect failed: {e}")));
        }
        Err(_) => {
            if let Some(ep) = guard.take() {
                ep.close().await;
            }
            return Err(TransportError::P2p("P2P handshake timed out".into()));
        }
    };

    // Cryptographically verify peer EndpointId matches the requested host identity.
    if conn.remote_id() != endpoint_id {
        conn.close(401u32.into(), b"peer_id_mismatch");
        if let Some(ep) = guard.take() {
            ep.close().await;
        }
        return Err(TransportError::Tls(format!(
            "P2P remote EndpointId mismatch: expected {}, got {}",
            endpoint_id,
            conn.remote_id()
        )));
    }

    let path_label = classify_p2p_path(&conn);
    let owned_ep = guard.take().unwrap_or(endpoint);
    Ok((owned_ep, conn, path_label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::time::Instant;

    use crate::abr::{AbrController, TransportStatsSample};

    #[test]
    fn monotonic_congestion_accumulator_detects_first_event_after_path_switch_reset() {
        let relay_url: RelayUrl = "https://relay.vela.test".parse().unwrap();
        let relay_path = TransportAddr::Relay(relay_url);
        let direct_path = TransportAddr::Ip(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::new(198, 51, 100, 42),
            4433,
        )));

        let mut acc = MonotonicCongestionAccumulator::new();
        let mut prev_total = acc.observe_path(Some(relay_path.clone()), 0);
        assert_eq!(prev_total, 0);

        // Relay path accrues 10 congestion events.
        let t1 = acc.observe_path(Some(relay_path.clone()), 10);
        assert_eq!(t1, 10);
        assert_eq!(t1.saturating_sub(prev_total), 10);
        prev_total = t1;

        // Selected path switches Relay -> Direct whose fresh path counter starts at 0.
        let t2 = acc.observe_path(Some(direct_path.clone()), 0);
        assert_eq!(t2, 10);
        assert_eq!(t2.saturating_sub(prev_total), 0);
        prev_total = t2;

        // Immediately after the handoff, 1 new congestion event on Direct MUST produce delta = 1!
        let t3 = acc.observe_path(Some(direct_path.clone()), 1);
        assert_eq!(t3, 11);
        let delta_after_switch = t3.saturating_sub(prev_total);
        assert_eq!(
            delta_after_switch, 1,
            "1 new congestion event after Relay->Direct counter reset must not be masked"
        );
        prev_total = t3;

        // Verify ABR reacts immediately to that 1 post-handoff congestion event (0.85x mild backoff).
        let mut abr = AbrController::new(20_000);
        let now = Instant::now();
        let _ = abr.on_network_sample_at(
            now,
            TransportStatsSample {
                rtt: Duration::from_millis(12),
                sent_packets_delta: 50,
                lost_packets_delta: 0,
                congestion_events_delta: 0,
            },
            false,
        );
        let after = abr.on_network_sample_at(
            now + Duration::from_millis(250),
            TransportStatsSample {
                rtt: Duration::from_millis(12),
                sent_packets_delta: 50,
                lost_packets_delta: 0,
                congestion_events_delta: delta_after_switch,
            },
            false,
        );
        assert_eq!(after.target_bitrate_kbps, 17_000);

        // Switching back to Relay with unchanged count (10) produces 0 phantom events,
        // then 1 more event on Relay (11) produces delta = 1.
        let t4 = acc.observe_path(Some(relay_path.clone()), 10);
        assert_eq!(t4.saturating_sub(prev_total), 0);
        prev_total = t4;
        let t5 = acc.observe_path(Some(relay_path), 11);
        assert_eq!(t5.saturating_sub(prev_total), 1);
        prev_total = t5;

        // Same-tick switch to a brand new path that already recorded 1 event yields delta = 1.
        let direct_path_2 = TransportAddr::Ip(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::new(198, 51, 100, 99),
            5544,
        )));
        let t6 = acc.observe_path(Some(direct_path_2), 1);
        assert_eq!(t6.saturating_sub(prev_total), 1);

        // Anonymous raw counter regression (e.g., direct QUIC path migration) stays strictly monotonic.
        let mut raw_acc = MonotonicCongestionAccumulator::new();
        assert_eq!(raw_acc.observe_raw(8), 8);
        assert_eq!(raw_acc.observe_raw(0), 8);
        assert_eq!(raw_acc.observe_raw(1), 9);
    }
}
