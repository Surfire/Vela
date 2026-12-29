//! QUIC `VelaServer` listener, dual-stack / USB bridge / `iroh` P2P accept pipeline,
//! pre-authentication `IncomingClient` admission, and active connection management.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quinn::{Endpoint, EndpointConfig};
use tokio::sync::{Mutex, Notify, mpsc};
use vela_protocol::ControlMessage;

use crate::congestion::{build_transport_config_with_profile, create_server_udp_socket};
use crate::dial::{DirectCandidateTier, classify_direct_candidate_tier};
use crate::framing::{ControlFrameReader, MAX_CONCURRENT_PREAUTH_HANDSHAKES};
use crate::quic_types::{QuicConn, close_p2p_endpoint, normalize_mapped_v4};
use crate::tls::{
    AuthorizedClientRecord, ClientPermissionTier, HostAuthManager, HostIdentity,
    format_fingerprint_hex,
};
use crate::usb_bridge::{DEFAULT_USB_BRIDGE_PORT, UsbBridgePeerTracker, UsbBridgeServer};
use crate::{TransportError, VelaSession, p2p, tls};

struct AcceptPipeline {
    ready_rx: Mutex<mpsc::Receiver<VelaSession>>,
    pump_task: tokio::task::AbortHandle,
}

struct ActiveServerConnection {
    peer_auth_id: Option<String>,
    peer_ed25519_pubkey: Option<String>,
    conn: QuicConn,
}

pub struct VelaServer {
    endpoint: Endpoint,
    wan_server_config: Arc<quinn::ServerConfig>,
    identity: HostIdentity,
    auth: Arc<HostAuthManager>,
    active_connections: Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    pub(crate) p2p_endpoint: Option<iroh::Endpoint>,
    p2p_runtime: Option<tokio::runtime::Handle>,
    usb_bridge: Option<UsbBridgeServer>,
    closed: Arc<AtomicBool>,
    shutdown: Arc<Notify>,
    accept_pipeline: std::sync::Mutex<Option<Arc<AcceptPipeline>>>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

async fn accept_incoming_pair(
    endpoint: &Endpoint,
    wan_server_config: &Arc<quinn::ServerConfig>,
    p2p_endpoint: Option<&iroh::Endpoint>,
    auth: &Arc<HostAuthManager>,
    active_connections: &Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    rtc_cwnd_floor: &Arc<AtomicU64>,
    usb_bridge_peers: Option<&UsbBridgePeerTracker>,
) -> Option<IncomingClient> {
    let auth = auth.clone();
    let wan_server_config = wan_server_config.clone();
    let active_connections = active_connections.clone();
    let rtc_cwnd_floor = rtc_cwnd_floor.clone();
    let usb_bridge_peers = usb_bridge_peers.cloned();
    if let Some(p2p_ep) = p2p_endpoint {
        tokio::select! {
            direct = endpoint.accept() => direct.map(|inc| IncomingClient {
                kind: IncomingKind::Direct(inc),
                wan_server_config,
                auth,
                active_connections,
                rtc_cwnd_floor,
                usb_bridge_peers,
            }),
            p2p_inc = p2p_ep.accept() => match p2p_inc {
                Some(inc) => Some(IncomingClient {
                    kind: IncomingKind::P2p(inc),
                    wan_server_config,
                    auth,
                    active_connections,
                    rtc_cwnd_floor,
                    usb_bridge_peers,
                }),
                None => endpoint.accept().await.map(|inc| IncomingClient {
                    kind: IncomingKind::Direct(inc),
                    wan_server_config,
                    auth,
                    active_connections,
                    rtc_cwnd_floor,
                    usb_bridge_peers,
                }),
            },
        }
    } else {
        endpoint.accept().await.map(|inc| IncomingClient {
            kind: IncomingKind::Direct(inc),
            wan_server_config,
            auth,
            active_connections,
            rtc_cwnd_floor,
            usb_bridge_peers,
        })
    }
}

enum IncomingKind {
    Direct(quinn::Incoming),
    P2p(iroh::endpoint::Incoming),
}

/// Pending QUIC incoming client connection awaiting TLS + Stream-0 + mutual auth verification.
pub struct IncomingClient {
    kind: IncomingKind,
    wan_server_config: Arc<quinn::ServerConfig>,
    auth: Arc<HostAuthManager>,
    active_connections: Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    rtc_cwnd_floor: Arc<AtomicU64>,
    usb_bridge_peers: Option<UsbBridgePeerTracker>,
}

const HANDSHAKE_WARN_RATE_LIMIT: Duration = Duration::from_secs(60);
const HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES: usize = 256;

/// Returns `true` for stray RFC 9001 Initial AEAD decryption failures (`"authentication failed"`)
/// caused by non-Vela UDP scanners / stale NAT packets hitting the iroh/QUIC UDP port before
/// TLS handshake establishment.
fn is_rfc9001_initial_aead_noise(err_msg: &str) -> bool {
    err_msg
        .to_ascii_lowercase()
        .contains("authentication failed")
}

#[derive(Default)]
struct HandshakeNoiseTracker {
    initial_aead_counts: BTreeMap<String, u64>,
    warn_state: BTreeMap<String, (Instant, u64)>,
}

impl HandshakeNoiseTracker {
    fn record_initial_aead_noise(&mut self, remote_key: &str) -> u64 {
        if !self.initial_aead_counts.contains_key(remote_key)
            && self.initial_aead_counts.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES
        {
            self.initial_aead_counts.clear();
        }
        let entry = self
            .initial_aead_counts
            .entry(remote_key.to_owned())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Returns `Some(suppressed_since_last_warn)` when a `WARN` should be emitted for `remote_key`,
    /// or `None` when suppressed inside the 60s per-IP rate-limit window.
    fn check_warn_rate_limit(&mut self, remote_key: &str, now: Instant) -> Option<u64> {
        if !self.warn_state.contains_key(remote_key)
            && self.warn_state.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES
        {
            self.warn_state.retain(|_, (ts, _)| {
                now.saturating_duration_since(*ts) < HANDSHAKE_WARN_RATE_LIMIT
            });
            if self.warn_state.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES {
                self.warn_state.clear();
            }
        }
        if let Some((last_warn, suppressed)) = self.warn_state.get_mut(remote_key) {
            if now.saturating_duration_since(*last_warn) < HANDSHAKE_WARN_RATE_LIMIT {
                *suppressed = suppressed.saturating_add(1);
                return None;
            }
            let prev_suppressed = *suppressed;
            *last_warn = now;
            *suppressed = 0;
            return Some(prev_suppressed);
        }
        self.warn_state.insert(remote_key.to_owned(), (now, 0));
        Some(0)
    }
}

fn incoming_p2p_remote_key(remote: &iroh::endpoint::IncomingAddr) -> String {
    match remote {
        iroh::endpoint::IncomingAddr::Ip(addr) => normalize_mapped_v4(*addr).ip().to_string(),
        iroh::endpoint::IncomingAddr::Relay { url, endpoint_id } => {
            format!("relay:{url}:{endpoint_id}")
        }
        other => format!("{other:?}"),
    }
}

impl IncomingClient {
    fn remote_log_info(&self) -> (String, String) {
        match &self.kind {
            IncomingKind::Direct(inc) => {
                let addr = normalize_mapped_v4(inc.remote_address());
                (addr.ip().to_string(), addr.to_string())
            }
            IncomingKind::P2p(inc) => {
                let remote = inc.remote_addr();
                (incoming_p2p_remote_key(&remote), format!("{remote:?}"))
            }
        }
    }

    /// Completes the QUIC/TLS handshake, opens Stream-0, and enforces host mutual peer
    /// authentication BEFORE constructing `VelaSession` or spawning any media/input demuxers.
    /// Bounded by a 10-second handshake timeout so stalled/aborted peers never leak tasks.
    pub async fn accept(self) -> Result<VelaSession, TransportError> {
        let conn = match self.kind {
            IncomingKind::Direct(inc) => {
                let is_wan =
                    classify_direct_candidate_tier(normalize_mapped_v4(inc.remote_address()))
                        != DirectCandidateTier::Lan;
                let connecting = if is_wan {
                    inc.accept_with(self.wan_server_config)?
                } else {
                    inc.accept()?
                };
                let c = tokio::time::timeout(Duration::from_secs(10), connecting)
                    .await
                    .map_err(|_| {
                        TransportError::Tls("incoming QUIC handshake timed out".into())
                    })??;
                QuicConn::Direct {
                    conn: c,
                    client_endpoint: None,
                }
            }
            IncomingKind::P2p(inc) => {
                let remote = inc.remote_addr();
                let accepting = inc.accept().map_err(|e| {
                    TransportError::P2p(format!(
                        "incoming P2P pre-handshake failed (remote={remote:?}): {e}"
                    ))
                })?;
                let c = tokio::time::timeout(Duration::from_secs(10), accepting)
                    .await
                    .map_err(|_| {
                        TransportError::P2p(format!(
                            "incoming P2P handshake timed out (remote={remote:?})"
                        ))
                    })?
                    .map_err(|e| {
                        TransportError::P2p(format!(
                            "incoming P2P handshake failed (remote={remote:?}): {e}"
                        ))
                    })?;
                QuicConn::P2p {
                    conn: c,
                    owned_endpoint: None,
                }
            }
        };
        let (ctrl_send, ctrl_recv) =
            match tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => {
                    conn.close();
                    return Err(e);
                }
                Err(_) => {
                    conn.close();
                    return Err(TransportError::Tls(
                        "incoming control stream timed out".into(),
                    ));
                }
            };
        let mut ctrl_reader = ControlFrameReader::new(ctrl_recv);

        let peer_auth_id = conn.peer_auth_id();
        let peer_ed25519_pubkey = conn.peer_ed25519_pubkey_hex();
        let mut prefetched_control: Option<ControlMessage> = None;

        if self.auth.is_enforced() {
            let Some(ref peer_id) = peer_auth_id else {
                tracing::warn!(
                    "Rejecting peer with no mTLS client certificate (legacy v0.3 client? upgrade client to Vela v0.5+)"
                );
                conn.close_with_code(401, b"client_upgrade_required_v0_5");
                return Err(TransportError::Unauthorized(
                    "peer presented no verifiable cryptographic identity (client upgrade to Vela v0.5+ required)".into(),
                ));
            };
            if self
                .auth
                .is_authorized_identity(peer_id, peer_ed25519_pubkey.as_deref())
            {
                // Auto-backfill unified Ed25519 public key onto legacy `tls:<fp>` records so
                // already-paired devices seamlessly roam between LAN/Tailscale and iroh P2P.
                if let Some(ref pk) = peer_ed25519_pubkey {
                    let _ = self.auth.backfill_ed25519_pubkey(peer_id, pk);
                }
            } else {
                // Peer is not yet enrolled: require the very first control frame to be a bounded
                // `Hello` (<= 16 KiB, leading postcard discriminant == 0) carrying a valid host
                // `pairing_token` BEFORE admitting the session.
                let first_msg = match tokio::time::timeout(
                    Duration::from_secs(5),
                    ctrl_reader.read_preauth_hello_frame(),
                )
                .await
                {
                    Ok(Ok(msg)) => msg,
                    Ok(Err(e)) => {
                        conn.close_with_code(401, b"auth_read_failed");
                        return Err(TransportError::Unauthorized(format!(
                            "failed reading pairing Hello: {e}"
                        )));
                    }
                    Err(_) => {
                        conn.close_with_code(401, b"auth_timeout");
                        return Err(TransportError::Unauthorized(
                            "timed out waiting for Hello pairing_token".into(),
                        ));
                    }
                };

                let enrolled = match &first_msg {
                    ControlMessage::Hello {
                        pairing_token: Some(token),
                        client_id,
                        client_name,
                        ..
                    } => match self.auth.verify_token_and_enroll_with_pubkey(
                        peer_id,
                        peer_ed25519_pubkey.as_deref(),
                        token,
                        client_id.clone(),
                        Some(client_name.clone()),
                    ) {
                        Ok(true) => true,
                        Ok(false) => false,
                        Err(err) => {
                            tracing::warn!(
                                "Rejecting pairing enrollment for peer {peer_id}: atomic persistence/RNG failed ({err})"
                            );
                            conn.close_with_code(401, b"unauthorized");
                            return Err(TransportError::Unauthorized(format!(
                                "peer {peer_id} enrollment rejected"
                            )));
                        }
                    },
                    _ => false,
                };

                if !enrolled {
                    conn.close_with_code(401, b"unauthorized");
                    return Err(TransportError::Unauthorized(format!(
                        "peer {peer_id} not authorized and did not provide a valid pairing_token"
                    )));
                }
                prefetched_control = Some(first_msg);
            }
        }

        // Track this server connection for atomic revocation while pruning closed handles so
        // memory stays strictly bounded with zero hot-path overhead.
        {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|entry| !entry.conn.is_closed());
            guard.push(ActiveServerConnection {
                peer_auth_id: peer_auth_id.clone(),
                peer_ed25519_pubkey: peer_ed25519_pubkey.clone(),
                conn: conn.clone(),
            });
        }
        // Close any sub-millisecond TOCTOU window where revocation happened between auth check and
        // registry insertion.
        if self.auth.is_enforced()
            && let Some(ref peer_id) = peer_auth_id
            && !self
                .auth
                .is_authorized_identity(peer_id, peer_ed25519_pubkey.as_deref())
        {
            conn.close_with_code(401, b"revoked");
            return Err(TransportError::Unauthorized(format!(
                "peer {peer_id} was revoked during handshake"
            )));
        }

        let is_direct = matches!(conn, QuicConn::Direct { .. });
        let accepted_usb_bridge_tracker = if is_direct {
            let peer = conn.remote_address();
            self.usb_bridge_peers
                .clone()
                .filter(|tracker| tracker.contains(peer))
        } else {
            None
        };
        let mut session = VelaSession::new(
            conn,
            ctrl_send,
            ctrl_reader.into_inner(),
            prefetched_control,
            peer_auth_id,
            self.rtc_cwnd_floor,
        );
        session.server_usb_bridge_peers = accepted_usb_bridge_tracker;
        Ok(session)
    }
}

impl VelaServer {
    pub fn bind(bind_addr: SocketAddr, cert_dir: Option<&Path>) -> Result<Self, TransportError> {
        // Real persistent hosts (`cert_dir.is_some()`) enforce mutual auth by default;
        // ephemeral loopback servers (`cert_dir.is_none()`) start unenforced for ergonomic unit tests
        // and can enable enforcement anytime via `set_auth_enforced(true)`.
        Self::bind_with_auth_policy(bind_addr, cert_dir, cert_dir.is_some())
    }

    pub fn bind_with_auth_policy(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        auth_enforced: bool,
    ) -> Result<Self, TransportError> {
        let auth = Arc::new(HostAuthManager::new(cert_dir, auth_enforced)?);
        Self::bind_with_auth_manager(bind_addr, cert_dir, auth)
    }

    pub fn bind_with_auth_manager(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        auth: Arc<HostAuthManager>,
    ) -> Result<Self, TransportError> {
        tls::install_crypto_provider();
        let identity = match cert_dir {
            Some(dir) => HostIdentity::load_or_generate(dir)?,
            None => HostIdentity::generate_ephemeral()?,
        };
        let rtc_cwnd_floor = Arc::new(AtomicU64::new(0));
        let mut server_config = tls::build_server_config(&identity)?;
        let mut wan_cfg = server_config.clone();
        server_config.transport_config(build_transport_config_with_profile(
            rtc_cwnd_floor.clone(),
            false,
        ));
        wan_cfg.transport_config(build_transport_config_with_profile(
            rtc_cwnd_floor.clone(),
            true,
        ));
        let wan_server_config = Arc::new(wan_cfg);

        let (udp_sock, is_dual_stack_v6) = create_server_udp_socket(bind_addr)?;
        let endpoint = Endpoint::new(
            EndpointConfig::default(),
            Some(server_config),
            udp_sock,
            Arc::new(quinn::TokioRuntime),
        )?;
        let usb_bridge = endpoint.local_addr().ok().and_then(|udp_addr| {
            // Production servers (non-zero port) bind DEFAULT_USB_BRIDGE_PORT (47891) best-effort;
            // ephemeral test servers (port 0) bind an ephemeral loopback port to avoid collisions.
            let tcp_port = if bind_addr.port() == 0 {
                0
            } else {
                DEFAULT_USB_BRIDGE_PORT
            };
            // On dual-stack `[::]:port` (`IPV6_V6ONLY = false`), forward the loopback USB bridge
            // to `127.0.0.1:port` (which `normalize_mapped_v4` presents as `127.0.0.1:<ephemeral>`
            // on the server), while `UsbBridgeServer::bind` also natively handles `[::]:port`.
            let target_udp = if is_dual_stack_v6 && udp_addr.ip().is_unspecified() {
                SocketAddr::from((Ipv4Addr::LOCALHOST, udp_addr.port()))
            } else {
                udp_addr
            };
            UsbBridgeServer::bind(tcp_port, target_udp).ok()
        });
        Ok(Self {
            endpoint,
            wan_server_config,
            identity,
            auth,
            active_connections: Arc::new(std::sync::Mutex::new(Vec::new())),
            p2p_endpoint: None,
            p2p_runtime: tokio::runtime::Handle::try_current().ok(),
            usb_bridge,
            closed: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(Notify::new()),
            accept_pipeline: std::sync::Mutex::new(None),
            rtc_cwnd_floor,
        })
    }

    /// Binds both the direct `quinn` QUIC listener and (when `p2p_enabled`) an `iroh` P2P endpoint.
    pub async fn bind_with_p2p(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        p2p_enabled: bool,
        custom_relay_url: Option<&str>,
    ) -> Result<Self, TransportError> {
        let mut server = Self::bind(bind_addr, cert_dir)?;
        if p2p_enabled {
            match p2p::bind_p2p_server_with_rtc_floor(
                cert_dir,
                custom_relay_url,
                server.rtc_cwnd_floor.clone(),
            )
            .await
            {
                Ok(p2p_ep) => {
                    server.p2p_endpoint = Some(p2p_ep);
                    server.p2p_runtime = tokio::runtime::Handle::try_current().ok();
                }
                Err(e) => {
                    server.close();
                    return Err(e);
                }
            }
        }
        Ok(server)
    }

    pub fn auth(&self) -> &Arc<HostAuthManager> {
        &self.auth
    }

    pub fn active_pairing_token(&self) -> Option<String> {
        self.auth.active_pairing_token()
    }

    pub fn pairing_token(&self) -> String {
        self.auth.pairing_token()
    }

    pub fn rotate_pairing_token(&self) -> Result<String, TransportError> {
        self.auth.rotate_pairing_token()
    }

    pub fn authorized_peer_count(&self) -> usize {
        self.auth.authorized_peer_count()
    }

    pub fn authorized_peers(&self) -> Vec<AuthorizedClientRecord> {
        self.auth.authorized_peers()
    }

    pub fn peer_permission_tier(&self, peer_id: &str) -> ClientPermissionTier {
        self.auth.permission_tier(peer_id)
    }

    pub fn set_peer_permission_tier(
        &self,
        peer_id: &str,
        tier: ClientPermissionTier,
    ) -> Result<bool, TransportError> {
        self.auth.set_permission_tier(peer_id, tier)
    }

    pub fn revoke_authorized_peer(&self, peer_id: &str) -> Result<bool, TransportError> {
        // Capture any unified Ed25519 public key linked to `peer_id` BEFORE removing the record so
        // revoking a `tls:<fp>` record also closes any active `p2p:<pk>` or roamed session for the
        // same cryptographic device identity.
        let target_pk = self
            .auth
            .authorized_peers()
            .into_iter()
            .find(|rec| rec.peer_id == peer_id)
            .and_then(|rec| rec.ed25519_pubkey)
            .or_else(|| {
                peer_id
                    .strip_prefix("p2p:")
                    .map(|s| s.trim().to_ascii_lowercase())
            });
        let removed = self.auth.revoke_peer(peer_id)?;
        let to_close: Vec<QuicConn> = {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut matched = Vec::new();
            guard.retain(|entry| {
                if entry.conn.is_closed() {
                    return false;
                }
                let matches_id = entry.peer_auth_id.as_deref() == Some(peer_id);
                let matches_pk = target_pk.is_some()
                    && entry.peer_ed25519_pubkey.as_deref() == target_pk.as_deref();
                if matches_id || matches_pk {
                    matched.push(entry.conn.clone());
                    false
                } else {
                    true
                }
            });
            matched
        };
        for conn in to_close {
            conn.close_with_code(401, b"revoked");
        }
        Ok(removed)
    }

    pub fn revoke_all_authorized_peers_and_rotate(
        &self,
    ) -> Result<(usize, String), TransportError> {
        let res = self.auth.revoke_all_peers_and_rotate()?;
        let to_close: Vec<ActiveServerConnection> = {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for entry in to_close {
            if !entry.conn.is_closed() {
                entry.conn.close_with_code(401, b"revoked");
            }
        }
        Ok(res)
    }

    pub fn is_auth_enforced(&self) -> bool {
        self.auth.is_enforced()
    }

    pub fn set_auth_enforced(&self, enforced: bool) {
        self.auth.set_enforced(enforced);
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.endpoint.local_addr()?)
    }

    pub fn fingerprint_hex(&self) -> String {
        format_fingerprint_hex(&self.identity.fingerprint)
    }

    /// Returns the server's `iroh` P2P EndpointId string when P2P is enabled.
    pub fn p2p_endpoint_id(&self) -> Option<String> {
        self.p2p_endpoint.as_ref().map(|ep| ep.id().to_string())
    }

    /// Returns the loopback TCP port bound by the USB-C wired bridge, if active.
    pub fn usb_bridge_port(&self) -> Option<u16> {
        self.usb_bridge.as_ref().map(UsbBridgeServer::port)
    }

    /// Returns `true` iff `peer_addr` currently belongs to an active server-side USB bridge tunnel.
    pub fn is_active_usb_bridge_peer(&self, peer_addr: SocketAddr) -> bool {
        self.usb_bridge
            .as_ref()
            .is_some_and(|b| b.is_active_bridge_peer(peer_addr))
    }

    /// Returns `true` when the server is not closed and its accept pipeline task is currently alive.
    pub fn is_accept_loop_alive(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let guard = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|p| !p.pump_task.is_finished())
    }

    /// Returns the next raw incoming QUIC connection immediately without blocking on handshake.
    /// Races both direct `quinn` and `iroh` P2P endpoints when P2P is enabled.
    /// Returns `None` only when the server endpoint itself has been closed.
    pub async fn accept_incoming(&self) -> Option<IncomingClient> {
        let tracker = self.usb_bridge.as_ref().map(UsbBridgeServer::peer_tracker);
        accept_incoming_pair(
            &self.endpoint,
            &self.wan_server_config,
            self.p2p_endpoint.as_ref(),
            &self.auth,
            &self.active_connections,
            &self.rtc_cwnd_floor,
            tracker.as_ref(),
        )
        .await
    }

    fn get_or_init_accept_pipeline(&self) -> Arc<AcceptPipeline> {
        let mut guard = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return existing.clone();
        }
        let (ready_tx, ready_rx) = mpsc::channel::<VelaSession>(MAX_CONCURRENT_PREAUTH_HANDSHAKES);
        let endpoint = self.endpoint.clone();
        let wan_server_config = self.wan_server_config.clone();
        let p2p_endpoint = self.p2p_endpoint.clone();
        let auth = self.auth.clone();
        let active_connections = self.active_connections.clone();
        let closed = self.closed.clone();
        let shutdown = self.shutdown.clone();
        let rtc_cwnd_floor = self.rtc_cwnd_floor.clone();
        let usb_bridge_peers = self.usb_bridge.as_ref().map(UsbBridgeServer::peer_tracker);

        let pump_handle = tokio::spawn(async move {
            let sem = Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_PREAUTH_HANDSHAKES,
            ));
            let noise_tracker = Arc::new(std::sync::Mutex::new(HandshakeNoiseTracker::default()));
            loop {
                let shutdown_notified = shutdown.notified();
                tokio::pin!(shutdown_notified);
                shutdown_notified.as_mut().enable();
                if closed.load(Ordering::Acquire) {
                    break;
                }
                let permit = tokio::select! {
                    biased;
                    _ = shutdown_notified.as_mut() => break,
                    res = sem.clone().acquire_owned() => match res {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                };
                let incoming = tokio::select! {
                    biased;
                    _ = shutdown_notified.as_mut() => {
                        drop(permit);
                        break;
                    }
                    inc = accept_incoming_pair(
                        &endpoint,
                        &wan_server_config,
                        p2p_endpoint.as_ref(),
                        &auth,
                        &active_connections,
                        &rtc_cwnd_floor,
                        usb_bridge_peers.as_ref(),
                    ) => match inc {
                        Some(inc) => inc,
                        None => {
                            drop(permit);
                            break;
                        }
                    }
                };
                let tx = ready_tx.clone();
                let task_shutdown = shutdown.clone();
                let task_closed = closed.clone();
                let task_noise = noise_tracker.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let n = task_shutdown.notified();
                    tokio::pin!(n);
                    n.as_mut().enable();
                    if task_closed.load(Ordering::Acquire) {
                        return;
                    }
                    let (remote_key, remote) = incoming.remote_log_info();
                    let session = tokio::select! {
                        biased;
                        _ = n.as_mut() => return,
                        res = incoming.accept() => match res {
                            Ok(s) => s,
                            Err(err) => {
                                let err_str = err.to_string();
                                if is_rfc9001_initial_aead_noise(&err_str) {
                                    let count = task_noise
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .record_initial_aead_noise(&remote_key);
                                    tracing::debug!(
                                        ?remote,
                                        count,
                                        "Ignored stray pre-handshake RFC 9001 Initial AEAD UDP packet: {err}"
                                    );
                                } else {
                                    let warn_suppressed = task_noise
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .check_warn_rate_limit(&remote_key, Instant::now());
                                    if let Some(suppressed) = warn_suppressed {
                                        tracing::warn!(
                                            ?remote,
                                            suppressed,
                                            "Incoming connection rejected/failed during handshake: {err}"
                                        );
                                    } else {
                                        tracing::debug!(
                                            ?remote,
                                            "Rate-limited incoming connection handshake failure: {err}"
                                        );
                                    }
                                }
                                return;
                            }
                        }
                    };
                    if task_closed.load(Ordering::Acquire) {
                        session.close();
                        return;
                    }
                    tokio::select! {
                        biased;
                        _ = n.as_mut() => {
                            session.close();
                        }
                        res = tx.reserve() => match res {
                            Ok(send_permit) => send_permit.send(session),
                            Err(_) => session.close(),
                        }
                    }
                });
            }
        });

        let pipeline = Arc::new(AcceptPipeline {
            ready_rx: Mutex::new(ready_rx),
            pump_task: pump_handle.abort_handle(),
        });
        *guard = Some(pipeline.clone());
        pipeline
    }

    /// Accepts the next fully-established client session, driving pre-auth handshakes concurrently
    /// behind a bounded semaphore (`MAX_CONCURRENT_PREAUTH_HANDSHAKES`) + channel so stalled or
    /// unauthorized peers can never head-of-line block valid clients.
    pub async fn accept(&self) -> Option<VelaSession> {
        let notified = self.shutdown.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let pipeline = self.get_or_init_accept_pipeline();
        let mut rx = pipeline.ready_rx.lock().await;
        tokio::select! {
            biased;
            _ = notified => None,
            sess = rx.recv() => sess,
        }
    }

    /// The first QUIC close wins. Close the live sessions (including iroh) before
    /// waking the accept loop or letting session destructors send a generic "bye".
    fn begin_close(&self, reason: &[u8]) {
        self.closed.store(true, Ordering::SeqCst);
        let active = std::mem::take(
            &mut *self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for entry in active {
            entry.conn.close_with_code(0, reason);
        }
        self.endpoint.close(0u32.into(), reason);
        self.shutdown.notify_waiters();
        if let Some(pipeline) = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pipeline.pump_task.abort();
        }
    }

    /// Keep the runtime and USB relay alive long enough to forward CONNECTION_CLOSE.
    /// This window is bounded and does not imply acknowledgement by the peer.
    pub async fn close_gracefully(&self, reason: &[u8]) {
        self.begin_close(reason);
        tokio::time::sleep(Duration::from_millis(80)).await;
        self.close_bridges();
    }

    pub fn close(&self) {
        self.begin_close(b"server shutdown");
        self.close_bridges();
    }

    fn close_bridges(&self) {
        if let Some(bridge) = &self.usb_bridge {
            bridge.close();
        }
        if let Some(p2p_ep) = &self.p2p_endpoint {
            close_p2p_endpoint(p2p_ep, self.p2p_runtime.as_ref());
        }
    }
}

impl Drop for VelaServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.shutdown.notify_waiters();
        if let Some(pipeline) = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pipeline.pump_task.abort();
        }
        if let Some(p2p_ep) = &self.p2p_endpoint {
            close_p2p_endpoint(p2p_ep, self.p2p_runtime.as_ref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::congestion::{build_transport_config, create_client_udp_socket};
    use crate::framing::TEMP_FILE_SEQ;
    use crate::tls::ClientIdentity;
    use crate::{
        connect_direct_with_identity, connect_race, connect_race_with_p2p_and_usb,
        parse_fingerprint_hex,
    };
    use std::net::SocketAddrV6;
    use std::time::Instant;
    use vela_protocol::{Orientation, PROTOCOL_VERSION, VideoCodec, encode_control};

    #[test]
    fn handshake_noise_tracker_classifies_initial_aead_and_rate_limits_warns_per_ip() {
        assert!(is_rfc9001_initial_aead_noise(
            "incoming P2P handshake failed: authentication failed"
        ));
        assert!(is_rfc9001_initial_aead_noise("AUTHENTICATION FAILED"));
        assert!(!is_rfc9001_initial_aead_noise("peer closed connection"));

        let mut tracker = HandshakeNoiseTracker::default();
        assert_eq!(tracker.record_initial_aead_noise("203.0.113.9"), 1);
        assert_eq!(tracker.record_initial_aead_noise("203.0.113.9"), 2);
        assert_eq!(tracker.record_initial_aead_noise("198.51.100.4"), 1);

        let t0 = Instant::now();
        assert_eq!(tracker.check_warn_rate_limit("203.0.113.9", t0), Some(0));
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(10)),
            None
        );
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(59)),
            None
        );
        assert_eq!(
            tracker.check_warn_rate_limit("198.51.100.4", t0 + Duration::from_secs(10)),
            Some(0)
        );
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(60)),
            Some(2)
        );
        let p2p_a = iroh::endpoint::IncomingAddr::Ip("203.0.113.9:50001".parse().unwrap());
        let p2p_b = iroh::endpoint::IncomingAddr::Ip("203.0.113.9:50002".parse().unwrap());
        let p2p_mapped =
            iroh::endpoint::IncomingAddr::Ip("[::ffff:203.0.113.9]:50003".parse().unwrap());
        assert_eq!(incoming_p2p_remote_key(&p2p_a), "203.0.113.9");
        assert_eq!(incoming_p2p_remote_key(&p2p_b), "203.0.113.9");
        assert_eq!(incoming_p2p_remote_key(&p2p_mapped), "203.0.113.9");
    }

    #[tokio::test]
    async fn server_accept_concurrent_preauth_not_blocked_by_stalled_or_2mib_rogue_peers() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_preauth_dos_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.pairing_token();
        let pinned = parse_fingerprint_hex(&fp).unwrap();

        let srv_ref = server.clone();
        let srv_task = tokio::spawn(async move {
            let sess = srv_ref
                .accept()
                .await
                .expect("valid pinned client must be accepted while rogue peers stall");
            let hello = sess.recv_control().await.expect("prefetched Hello");
            assert!(matches!(hello, ControlMessage::Hello { .. }));
            sess.send_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "HardenedMac".into(),
                display_width: 1280,
                display_height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                active_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        // Helper to dial raw quinn connection without calling open_bi() automatically
        let dial_raw = |addr: SocketAddr, pinned: [u8; 32]| async move {
            let rogue_id = ClientIdentity::generate_ephemeral().unwrap();
            let (udp_sock, is_dual_stack_v6) = create_client_udp_socket(true).unwrap();
            let mut ep = Endpoint::new(
                EndpointConfig::default(),
                None,
                udp_sock,
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let (mut cfg, _) =
                tls::build_client_config_with_identity(Some(pinned), &rogue_id).unwrap();
            cfg.transport_config(build_transport_config());
            ep.set_default_client_config(cfg);
            let dial_addr = match (is_dual_stack_v6, addr) {
                (true, SocketAddr::V4(v4)) => {
                    SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
                }
                _ => addr,
            };
            let conn = ep.connect(dial_addr, "vela.local").unwrap().await.unwrap();
            (ep, conn)
        };

        // Rogue Peer 1: completes QUIC handshake and stalls forever without opening Stream-0
        let (_ep1, rogue1) = dial_raw(addr, pinned).await;

        // Rogue Peer 2: opens Stream-0, sends a 0x00200000 (2 MiB) length prefix and stalls
        let (_ep2, rogue2) = dial_raw(addr, pinned).await;
        let (mut r2_send, mut r2_recv) = rogue2.open_bi().await.unwrap();
        r2_send
            .write_all(&0x0020_0000u32.to_be_bytes())
            .await
            .unwrap();

        // Rogue Peer 3: sends a valid small length prefix with non-Hello discriminant (Ping = 15)
        let (_ep3, rogue3) = dial_raw(addr, pinned).await;
        let (mut r3_send, mut r3_recv) = rogue3.open_bi().await.unwrap();
        let ping_bytes = encode_control(&ControlMessage::Ping { ts_us: 123 }).unwrap();
        assert_ne!(ping_bytes[4], 0, "Ping discriminant must be non-zero");
        r3_send.write_all(&ping_bytes).await.unwrap();

        // Give rogue peers a brief head start so server definitely begins handling them first
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Valid pinned client connects concurrently and MUST succeed in < 1s!
        let valid_id = ClientIdentity::generate_ephemeral().unwrap();
        let started = Instant::now();
        let (valid_client, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &valid_id, Duration::from_secs(2))
                .await
                .expect("valid pinned client connect");
        valid_client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "ValidClient".into(),
                width: 1280,
                height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(token),
                client_id: Some("valid-1".into()),
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(1), valid_client.recv_control())
            .await
            .expect("valid client MUST complete handshake within <1s despite stalled rogue peers")
            .expect("HelloAck");
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "valid client took {:?} (>= 1s)",
            started.elapsed()
        );

        // Verify Rogue Peer 2 (2 MiB prefix) and Rogue Peer 3 (non-Hello discriminant) were rejected immediately
        let mut tmp = [0u8; 1];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), r2_recv.read(&mut tmp))
                .await
                .expect(
                    "2 MiB pre-auth prefix must be rejected immediately without waiting for timeout"
                )
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), r3_recv.read(&mut tmp))
                .await
                .expect("non-Hello pre-auth discriminant must be rejected immediately")
                .is_err()
        );

        rogue1.close(0u32.into(), b"done");
        rogue2.close(0u32.into(), b"done");
        rogue3.close(0u32.into(), b"done");
        valid_client.close();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn usb_bridge_eof_closes_quic_session_immediately_and_rebind_works() {
        // 1. USB bridge EOF immediately terminates QUIC session (no 20s idle timeout hang!)
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let bridge_port = server.usb_bridge_port().unwrap();
        let fp = server.fingerprint_hex();

        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap();
            let _ = ready_tx.send(());
            tokio::time::sleep(Duration::from_millis(20)).await;
            // Drop ONLY the USB bridge (simulating cable unplug without QUIC CONNECTION_CLOSE)
            if let Some(b) = &server.usb_bridge {
                b.close();
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            server.close();
        });

        let (client, label, _) = connect_race_with_p2p_and_usb(
            &[],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(label, "usb:wired");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        ready_rx.await.unwrap();

        let closed_err = tokio::time::timeout(Duration::from_millis(800), client.recv_control())
            .await
            .expect("USB TCP EOF MUST close QUIC session within <800ms (no 20s hang!)");
        assert!(closed_err.is_err());
        srv_task.await.unwrap();

        // 2. Client dual-stack socket rebind keeps direct QUIC session alive across network changes
        let server2 = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr2 = server2.local_addr().unwrap();
        let fp2 = server2.fingerprint_hex();
        let srv2_task = tokio::spawn(async move {
            let sess = server2.accept().await.unwrap();
            for _ in 0..2 {
                if let Ok(ControlMessage::Ping { ts_us }) = sess.recv_control().await {
                    let _ = sess
                        .send_control(&ControlMessage::Pong {
                            ts_us,
                            rtt_us: 100,
                            fps: 60,
                            bitrate_kbps: 20_000,
                        })
                        .await;
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            server2.close();
        });

        let (c2, _, _) = connect_race(&[addr2], Some(&fp2), Duration::from_secs(3))
            .await
            .unwrap();
        c2.send_control(&ControlMessage::Ping { ts_us: 10 })
            .await
            .unwrap();
        assert!(matches!(
            c2.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 10, .. }
        ));
        c2.rebind_network().await.expect("rebind_network");
        c2.send_control(&ControlMessage::Ping { ts_us: 20 })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), c2.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 20, .. }
        ));
        c2.close();
        srv2_task.await.unwrap();
    }
}
