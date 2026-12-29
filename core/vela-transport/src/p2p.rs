//! Pure-Rust `iroh` P2P NAT traversal & relay transport for Vela.
//!
//! Provides Ed25519 identity persistence (`p2p_secret.key` / `p2p_client_secret.key`),
//! custom relay URL support, delay-bounded CUBIC congestion control, QUIC datagrams, and
//! NAT hole-punching + encrypted relay fallback over QUIC without any Go runtime or
//! Android `VpnService` conflict.

use std::any::Any;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, QuicTransportConfig, VarInt, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use noq_proto::RttEstimator;
use noq_proto::congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig};
use vela_protocol::QUIC_RFC9000_MIN_UDP_PAYLOAD;

use crate::{DIRECT_QUIC_INITIAL_WINDOW_BYTES, DelayBoundState, TransportError};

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

/// Delay- & BDP-bounded CUBIC congestion controller for `iroh` P2P (`noq-proto`), sharing the
/// exact [`DelayBoundState`] physics as direct QUIC:
/// - Eliminates `noq-proto` BBRv3's 4.8 KiB (`min_pipe_cwnd`) + ~250 kbps pacing death spiral on
///   bursty/app-limited remote-desktop traffic after a hole-punch path switch or scroll loss spike.
/// - Still trims `cwnd` smoothly on zero-loss TCP-backed `iroh` relay bufferbloat while keeping a
///   healthy >= 16 KiB floor on direct 5G UDP paths.
#[derive(Debug, Clone)]
pub(crate) struct P2pDelayBoundedCubicConfig {
    cubic: Arc<CubicConfig>,
    rtc_cwnd_floor: Arc<std::sync::atomic::AtomicU64>,
}

impl P2pDelayBoundedCubicConfig {
    pub(crate) fn with_rtc_cwnd_floor(rtc_cwnd_floor: Arc<std::sync::atomic::AtomicU64>) -> Self {
        let mut cubic = CubicConfig::default();
        cubic.initial_window(DIRECT_QUIC_INITIAL_WINDOW_BYTES);
        Self {
            cubic: Arc::new(cubic),
            rtc_cwnd_floor,
        }
    }
}

impl Default for P2pDelayBoundedCubicConfig {
    fn default() -> Self {
        Self::with_rtc_cwnd_floor(Arc::new(std::sync::atomic::AtomicU64::new(0)))
    }
}

impl ControllerFactory for P2pDelayBoundedCubicConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        let inner = ControllerFactory::build(self.cubic.clone(), now, current_mtu);
        Box::new(P2pDelayBoundedCubic {
            inner,
            state: DelayBoundState::with_rtc_cwnd_floor(current_mtu, self.rtc_cwnd_floor.clone()),
        })
    }
}

#[derive(Debug)]
struct P2pDelayBoundedCubic {
    inner: Box<dyn Controller>,
    state: DelayBoundState,
}

impl P2pDelayBoundedCubic {
    fn handle_ack_rtt(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        pn: u64,
        app_limited: bool,
        srtt: Duration,
    ) {
        if self
            .state
            .on_ack_rtt(now, bytes, app_limited, srtt, self.inner.window())
        {
            self.inner
                .on_congestion_event(now, sent, false, true, 0, pn);
        }
    }
}

impl Controller for P2pDelayBoundedCubic {
    fn on_sent(&mut self, now: Instant, bytes: u64, largest_pn: u64) {
        self.inner.on_sent(now, bytes, largest_pn);
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, pn: u64) {
        self.inner.on_packet_sent(now, bytes, pn);
    }

    fn on_cwnd_limited(&mut self) {
        self.inner.on_cwnd_limited();
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        pn: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.inner.on_ack(now, sent, bytes, pn, app_limited, rtt);
        let srtt = rtt.get();
        if !self
            .state
            .should_skip_uninitialized_initial_rtt(now, sent, srtt, rtt.min())
        {
            self.handle_ack_rtt(now, sent, bytes, pn, app_limited, srtt);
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
        is_ecn: bool,
        lost_bytes: u64,
        largest_lost_pn: u64,
    ) {
        self.inner.on_congestion_event(
            now,
            sent,
            is_persistent_congestion,
            is_ecn,
            lost_bytes,
            largest_lost_pn,
        );
        self.state.on_congestion_event(
            now,
            self.inner.window(),
            is_persistent_congestion,
            if is_ecn { 0 } else { lost_bytes },
        );
    }

    fn on_packet_lost(&mut self, lost_bytes: u16, pn: u64, now: Instant) {
        self.inner.on_packet_lost(lost_bytes, pn, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.inner.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.state.on_mtu_update(new_mtu);
        self.inner.on_mtu_update(new_mtu);
    }

    fn on_ack_frequency_update(
        &mut self,
        ack_eliciting_threshold: u64,
        requested_max_ack_delay: Duration,
    ) {
        self.inner
            .on_ack_frequency_update(ack_eliciting_threshold, requested_max_ack_delay);
    }

    fn window(&self) -> u64 {
        self.state.effective_window(self.inner.window())
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = self.inner.metrics();
        let cwnd = self.window();
        m.congestion_window = cwnd;
        if let Some((pacing_rate, send_quantum)) = self.state.wan_pacing_metrics(cwnd) {
            m.pacing_rate = Some(pacing_rate);
            m.send_quantum = Some(send_quantum);
        }
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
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

pub(crate) fn build_p2p_transport_config() -> QuicTransportConfig {
    build_p2p_transport_config_with_rtc_floor(Arc::new(std::sync::atomic::AtomicU64::new(0)))
}

pub(crate) fn build_p2p_transport_config_with_rtc_floor(
    rtc_cwnd_floor: Arc<std::sync::atomic::AtomicU64>,
) -> QuicTransportConfig {
    let mut builder = QuicTransportConfig::builder()
        .initial_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD)
        .min_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD)
        .mtu_discovery_config(None)
        .congestion_controller_factory(Arc::new(P2pDelayBoundedCubicConfig::with_rtc_cwnd_floor(
            rtc_cwnd_floor,
        )))
        .initial_rtt(crate::QUIC_INITIAL_RTT)
        .packet_threshold(10)
        .time_threshold(1.625)
        .send_window(crate::QUIC_SEND_WINDOW_BYTES)
        .receive_window(VarInt::from_u32(crate::QUIC_RECEIVE_WINDOW_BYTES))
        .stream_receive_window(VarInt::from_u32(crate::QUIC_STREAM_RECEIVE_WINDOW_BYTES))
        .datagram_receive_buffer_size(Some(crate::QUIC_DATAGRAM_BUFFER_BYTES))
        .datagram_send_buffer_size(crate::QUIC_DATAGRAM_BUFFER_BYTES)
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
    bind_p2p_server_with_rtc_floor(
        cert_dir,
        custom_relay_url,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    )
    .await
}

pub async fn bind_p2p_server_with_rtc_floor(
    cert_dir: Option<&Path>,
    custom_relay_url: Option<&str>,
    rtc_cwnd_floor: Arc<std::sync::atomic::AtomicU64>,
) -> Result<Endpoint, TransportError> {
    crate::tls::install_crypto_provider();
    let secret_key = load_or_generate_secret_key(cert_dir)?;
    let relay_url = parse_custom_relay_url(custom_relay_url)?;

    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .alpns(vec![VELA_P2P_ALPN.to_vec()])
        .transport_config(build_p2p_transport_config_with_rtc_floor(rtc_cwnd_floor));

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
                ..Default::default()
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
                ..Default::default()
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

    #[test]
    fn p2p_delay_bounded_cubic_avoids_4k_bbr_collapse_and_trims_relay_bufferbloat() {
        let t0 = Instant::now();
        let factory = Arc::new(P2pDelayBoundedCubicConfig::default());
        let mut ctrl = *Arc::clone(&factory)
            .build(t0, 1200)
            .into_any()
            .downcast::<P2pDelayBoundedCubic>()
            .expect("P2pDelayBoundedCubic");
        assert_eq!(ctrl.window(), DIRECT_QUIC_INITIAL_WINDOW_BYTES);

        // 1. Direct 5G hole-punch (32ms RTT) after a single burst loss keeps healthy cwnd
        //    (~22.4 KiB, NEVER collapsing to BBRv3's 4.8 KiB min_pipe_cwnd!) and stays >= 16 KiB.
        let t1 = t0 + Duration::from_millis(32);
        ctrl.handle_ack_rtt(t1, t0, 12_000, 1, false, Duration::from_millis(32));
        assert_eq!(ctrl.window(), DIRECT_QUIC_INITIAL_WINDOW_BYTES);
        let t2 = t1 + Duration::from_millis(32);
        ctrl.on_congestion_event(t2, t1, false, false, 12_000, 2);
        assert!(
            ctrl.window() >= crate::DIRECT_QUIC_MIN_WINDOW_BYTES,
            "single 5G loss burst must not collapse P2P cwnd to 4 KiB: got {}",
            ctrl.window()
        );

        // 2. Static-screen 5G DRX keepalive RTT spikes while `app_limited == true` must NOT
        //    slash cwnd.
        let before_drx = ctrl.window();
        let t3 = t2 + Duration::from_millis(250);
        ctrl.handle_ack_rtt(t3, t2, 64, 3, true, Duration::from_millis(280));
        ctrl.handle_ack_rtt(
            t3 + Duration::from_millis(250),
            t3,
            64,
            4,
            true,
            Duration::from_millis(320),
        );
        assert_eq!(
            ctrl.window(),
            before_drx,
            "app-limited 5G DRX keepalive spikes must not slash P2P cwnd"
        );

        // 3. Sustained active relay zero-loss bufferbloat (32ms -> 280ms) trims cwnd smoothly
        //    while respecting the 16 KiB floor.
        let t4 = t3 + Duration::from_millis(500);
        ctrl.handle_ack_rtt(t4, t3, 12_000, 5, false, Duration::from_millis(280));
        let t5 = t4 + Duration::from_millis(40);
        ctrl.handle_ack_rtt(t5, t3, 12_000, 6, false, Duration::from_millis(290));
        assert!(
            ctrl.window() < before_drx || ctrl.window() == crate::DIRECT_QUIC_MIN_WINDOW_BYTES,
            "sustained active relay bloat must trim cwnd smoothly: before={before_drx}, after={}",
            ctrl.window()
        );
        assert!(ctrl.window() >= crate::DIRECT_QUIC_MIN_WINDOW_BYTES);

        // 4. Repeated flat-RTT (32ms) burst losses MUST NOT collapse cwnd below 16 KiB (killing
        //    the `cwnd=2K` regression) and WAN metrics MUST report micro-burst `send_quantum` +
        //    smooth `pacing_rate`.
        let mut t_loss = t5 + Duration::from_secs(1);
        ctrl.handle_ack_rtt(t_loss, t5, 12_000, 7, false, Duration::from_millis(32));
        for round in 0..8u64 {
            t_loss += Duration::from_millis(40);
            ctrl.on_congestion_event(
                t_loss,
                t_loss - Duration::from_millis(5),
                false,
                false,
                6_000,
                10 + round,
            );
            assert!(
                ctrl.window() >= crate::DIRECT_QUIC_MIN_WINDOW_BYTES,
                "flat-RTT non-persistent loss round {round} collapsed cwnd below 16 KiB: {}",
                ctrl.window()
            );
        }
        let wan_metrics = ctrl.metrics();
        assert_eq!(wan_metrics.send_quantum, Some(2_400));
        assert!(wan_metrics.pacing_rate.is_some());

        // True persistent congestion (RTO blackout) still allows RFC 9002 collapse below 16 KiB.
        ctrl.on_congestion_event(
            t_loss + Duration::from_millis(500),
            t_loss,
            true,
            false,
            12_000,
            99,
        );
        assert!(ctrl.window() < crate::DIRECT_QUIC_MIN_WINDOW_BYTES);

        // LAN paths (< 15ms) must keep pacing_rate & send_quantum None (zero LAN hot-path tax).
        let mut lan_ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<P2pDelayBoundedCubic>()
            .expect("P2pDelayBoundedCubic");
        lan_ctrl.handle_ack_rtt(
            t0 + Duration::from_millis(4),
            t0,
            12_000,
            1,
            false,
            Duration::from_millis(4),
        );
        let lan_metrics = lan_ctrl.metrics();
        assert_eq!(lan_metrics.pacing_rate, None);
        assert_eq!(lan_metrics.send_quantum, None);
    }
}
