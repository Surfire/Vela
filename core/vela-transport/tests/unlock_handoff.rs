use std::collections::VecDeque;
use std::future::pending;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use vela_protocol::ControlMessage;
use vela_transport::{
    ClientIdentity, HostIdentity, UsbTransportPriority, VelaServer, VelaSession,
    connect_direct_with_identity, connect_race_with_handoff, format_fingerprint_hex, tls,
};

const TEST_LIMIT: Duration = Duration::from_secs(5);
const RECOVERY_LIMIT: Duration = Duration::from_millis(750);
const HEALTHY_WAIT: Duration = Duration::from_millis(1_100);
const WAN_ONE_WAY: Duration = Duration::from_millis(75);
const WAN_RECOVERY_LIMIT: Duration = Duration::from_millis(550);

#[derive(Default)]
struct RelayState {
    // Odd generations drop arriving packets. Advancing this also discards in-flight packets.
    generation: AtomicUsize,
    host_packets_forwarded: AtomicUsize,
}

/// Passes unchanged QUIC datagrams in both directions, including during the real TLS handshake.
struct Relay {
    addr: SocketAddr,
    state: Arc<RelayState>,
    forward: JoinHandle<()>,
}

impl Relay {
    async fn start(host: SocketAddr, one_way: Duration) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let state = Arc::new(RelayState::default());
        let forwarding = state.clone();
        let forward = tokio::spawn(async move {
            let mut packet = [0; 65_536];
            let mut client = None;
            let mut queue = VecDeque::<(Instant, SocketAddr, Vec<u8>, usize)>::new();
            loop {
                let next_due = queue.front().map(|&(due, ..)| due);
                tokio::select! {
                    biased;
                    _ = async {
                        if let Some(due) = next_due {
                            sleep_until(due).await;
                        } else {
                            pending::<()>().await;
                        }
                    } => {
                        let (_, dest, bytes, generation) = queue.pop_front().unwrap();
                        if forwarding.generation.load(Ordering::SeqCst) == generation {
                            socket.send_to(&bytes, dest).await.unwrap();
                            if dest != host {
                                forwarding.host_packets_forwarded.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    incoming = socket.recv_from(&mut packet) => {
                        let (len, from) = incoming.unwrap();
                        let generation = forwarding.generation.load(Ordering::SeqCst);
                        if !generation.is_multiple_of(2) {
                            continue;
                        }
                        let dest = if from == host {
                            let Some(client) = client else { continue };
                            client
                        } else {
                            client.get_or_insert(from);
                            host
                        };
                        // A packet's delay never pauses reception of packets in either direction.
                        queue.push_back((Instant::now() + one_way, dest, packet[..len].to_vec(), generation));
                    }
                }
            }
        });
        Self {
            addr,
            state,
            forward,
        }
    }

    fn cut(&self) -> Instant {
        let now = Instant::now();
        self.state.generation.fetch_add(1, Ordering::SeqCst);
        now
    }

    fn restore(&self) {
        self.state.generation.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.forward.abort();
    }
}

struct SessionPair {
    client: VelaSession,
    host: VelaSession,
    relay: Relay,
    _server: VelaServer,
}

impl SessionPair {
    async fn connect(host_os: &str, locked: bool) -> Self {
        Self::connect_with_delay(host_os, locked, Duration::ZERO).await
    }

    async fn connect_with_delay(host_os: &str, locked: bool, one_way: Duration) -> Self {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let relay = Relay::start(server.local_addr().unwrap(), one_way).await;
        let identity = ClientIdentity::generate_ephemeral().unwrap();
        let dial = async {
            let (client, _, _) = connect_direct_with_identity(
                relay.addr,
                Some(&server.fingerprint_hex()),
                &identity,
                Duration::from_secs(3),
            )
            .await
            .expect("dial through relay");
            client
                .send_control(&ControlMessage::Ping { ts_us: 0 })
                .await
                .unwrap();
            client
        };
        let (host, client) = tokio::join!(server.accept(), dial);
        let host = host.expect("accept relayed connection");
        assert_eq!(
            host.recv_control().await.unwrap(),
            ControlMessage::Ping { ts_us: 0 }
        );
        for message in [
            ControlMessage::HostCapabilities {
                host_os: host_os.into(),
                audio_supported: false,
                p2p_endpoint_id: String::new(),
                file_transfer_supported: false,
            },
            ControlMessage::ScreenLockState {
                locked,
                screen_sharing_available: true,
                suggested_username: String::new(),
            },
        ] {
            host.send_control(&message).await.unwrap();
            assert_eq!(client.recv_control().await.unwrap(), message);
        }
        Self {
            client,
            host,
            relay,
            _server: server,
        }
    }

    async fn submit_unlock(&self, request_id: u32) {
        self.client
            .send_control(&ControlMessage::UnlockSessionRequest {
                request_id,
                username: "fixture".into(),
                secret: "synthetic".into(),
                auto_submit: true,
            })
            .await
            .expect("send unlock request");
        assert!(matches!(
            self.host.recv_control().await.expect("host received unlock request"),
            ControlMessage::UnlockSessionRequest { request_id: received, .. } if received == request_id
        ));
    }

    async fn reject_unlock(&self, request_id: u32) {
        let rejection = ControlMessage::UnlockSessionResponse {
            request_id,
            accepted: false,
            error_code: Some("AUTH_FAILED".into()),
            message: String::new(),
        };
        self.host.send_control(&rejection).await.unwrap();
        assert_eq!(self.client.recv_control().await.unwrap(), rejection);
    }

    async fn expect_cut_detected(&self, limit: Duration) {
        let rtt = self.client.rtt();
        let cut_at = self.relay.cut();
        let result = timeout_at(cut_at + limit, self.client.recv_control())
            .await
            .unwrap_or_else(|_| {
                panic!("Windows unlock blackhole undetected after {limit:?} (QUIC RTT {rtt:?})")
            });
        let elapsed = cut_at.elapsed();
        assert!(
            elapsed < limit,
            "Windows unlock blackhole detection exceeded {limit:?}: {elapsed:?}"
        );
        assert_eq!(
            result.expect_err("blackhole must fail").to_string(),
            "unlock probe timeout"
        );
        assert!(self.client.is_closed(), "old QUIC connection remains open");
    }

    async fn expect_no_false_close(&self) {
        assert!(
            timeout(HEALTHY_WAIT, self.client.recv_control())
                .await
                .is_err(),
            "idle control stream unexpectedly returned during the observation window"
        );
        assert!(!self.client.is_closed());
    }

    async fn expect_no_unlock_probe(&self) {
        self.relay.cut();
        self.expect_no_false_close().await;
        self.relay.restore();
        // Prove the original connection still delivers real control after the outage.
        let ping = ControlMessage::Ping { ts_us: 1 };
        self.host.send_control(&ping).await.unwrap();
        assert_eq!(self.client.recv_control().await.unwrap(), ping);
    }

    async fn expect_short_cut_recovered(&self) {
        let cut_at = self.relay.cut();
        let ping = ControlMessage::Ping { ts_us: 1 };
        let pong = ControlMessage::Pong {
            ts_us: 1,
            rtt_us: 0,
            fps: 0,
            bitrate_kbps: 0,
        };
        let restore = async {
            self.client.send_control(&ping).await.unwrap();
            self.host.send_control(&pong).await.unwrap();
            sleep_until(cut_at + Duration::from_millis(150)).await;
            self.relay.restore();
        };
        let ((), received) = tokio::join!(restore, self.client.recv_control());
        assert_eq!(received.unwrap(), pong);
        assert_eq!(self.host.recv_control().await.unwrap(), ping);
        assert!(!self.client.is_closed());
    }
}

#[tokio::test]
async fn windows_unlock_detects_bidirectional_blackhole_within_750ms() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.submit_unlock(1).await;
        pair.expect_cut_detected(RECOVERY_LIMIT).await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn delayed_rejection_does_not_cancel_the_newer_unlock() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.submit_unlock(1).await;
        pair.submit_unlock(2).await;
        pair.reject_unlock(1).await;
        pair.expect_cut_detected(RECOVERY_LIMIT).await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn matching_rejection_disarms_unlock_detection() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.submit_unlock(1).await;
        pair.reject_unlock(1).await;
        pair.expect_no_unlock_probe().await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn macos_unlock_does_not_arm_windows_detection() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("macos", true).await;
        pair.submit_unlock(1).await;
        pair.expect_no_unlock_probe().await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn unlocked_windows_does_not_arm_detection() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", false).await;
        pair.submit_unlock(1).await;
        pair.expect_no_unlock_probe().await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn locked_windows_without_an_unlock_request_does_not_arm_detection() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.expect_no_unlock_probe().await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn short_bidirectional_loss_does_not_close_windows_unlock_connection() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.submit_unlock(1).await;
        pair.expect_short_cut_recovered().await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn responsive_quic_stays_live_without_app_reply_then_detects_a_later_cut() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect("windows", true).await;
        pair.submit_unlock(1).await;
        let before = pair
            .relay
            .state
            .host_packets_forwarded
            .load(Ordering::Relaxed);
        // The host app never reads this message or replies, but the QUIC peer can ACK its data.
        pair.client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        pair.expect_no_false_close().await;
        assert!(
            pair.relay
                .state
                .host_packets_forwarded
                .load(Ordering::Relaxed)
                > before,
            "relay did not observe return QUIC traffic while the host app was idle"
        );
        pair.expect_cut_detected(RECOVERY_LIMIT).await;
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn wan_unlock_survives_brief_loss_then_detects_blackhole_within_550ms() {
    let check = async |one_way| {
        let pair = SessionPair::connect_with_delay("windows", true, one_way).await;
        pair.submit_unlock(1).await;
        pair.expect_short_cut_recovered().await;
        pair.expect_no_false_close().await;
        pair.expect_cut_detected(WAN_RECOVERY_LIMIT).await;
    };
    timeout(TEST_LIMIT, async {
        // At 174 ms RTT, the outbound half-trip and the return ACK after
        // a 150 ms interruption already account for more than 400 ms.
        tokio::join!(check(WAN_ONE_WAY), check(Duration::from_millis(87)));
    })
    .await
    .expect("test deadline");
}

#[tokio::test]
async fn wan_unlock_detects_blackhole_immediately_after_submission_within_550ms() {
    timeout(TEST_LIMIT, async {
        let pair = SessionPair::connect_with_delay("windows", true, WAN_ONE_WAY).await;
        pair.submit_unlock(1).await;
        pair.expect_cut_detected(WAN_RECOVERY_LIMIT).await;
    })
    .await
    .expect("test deadline");
}

fn handoff_listener() -> (quinn::Endpoint, quinn::ServerConfig, String) {
    tls::install_crypto_provider();
    let identity = HostIdentity::generate_ephemeral().unwrap();
    let pin = format_fingerprint_hex(&identity.fingerprint);
    let config = tls::build_server_config(&identity).unwrap();
    let old = quinn::Endpoint::server(config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    (old, config, pin)
}

async fn expect_handoff(restart: Duration, budget: Duration) {
    let (old, config, pin) = handoff_listener();
    let addr = old.local_addr().unwrap();
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let candidates = [silent.local_addr().unwrap(), addr];
    let ping = ControlMessage::Ping { ts_us: 42 };
    let pong = ControlMessage::Pong {
        ts_us: 42,
        rtt_us: 100,
        fps: 60,
        bitrate_kbps: 12_000,
    };
    let handoff = async {
        old.accept().await.unwrap().refuse();
        let refused = Instant::now();
        // Refuse additional attempts while the retiring agent owns the port.
        let shutdown = refused + restart - Duration::from_millis(150);
        while let Ok(Some(attempt)) = timeout_at(shutdown, old.accept()).await {
            attempt.refuse();
        }
        drop(old);
        sleep_until(refused + restart).await;
        let new = quinn::Endpoint::server(config, addr).unwrap();
        let conn = new.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let expected = vela_protocol::encode_control(&ping).unwrap();
        let mut frame = vec![0; expected.len()];
        recv.read_exact(&mut frame).await.unwrap();
        assert_eq!(frame, expected);
        send.write_all(&vela_protocol::encode_control(&pong).unwrap())
            .await
            .unwrap();
        (refused, new, conn)
    };
    let dial = async {
        let (session, label, observed) = connect_race_with_handoff(
            &candidates,
            Some(&pin),
            None,
            false,
            None,
            None,
            UsbTransportPriority::PreferLan,
            Duration::from_secs(10),
            Some(addr),
        )
        .await
        .expect("recover the pinned direct path");
        assert_eq!(label, addr.to_string());
        assert_eq!(observed, pin);
        session.send_control(&ping).await.unwrap();
        assert_eq!(session.recv_control().await.unwrap(), pong);
        Instant::now()
    };
    let ((refused, _endpoint, _conn), received, ready) = timeout(TEST_LIMIT, async {
        tokio::join!(handoff, dial, silent.readable())
    })
    .await
    .expect("handoff waited for an unrelated 10s QUIC timeout");
    ready.unwrap();
    let elapsed = received - refused;
    assert!(
        elapsed < budget,
        "Pong after {elapsed:?}, expected under {budget:?}"
    );
}

#[tokio::test]
async fn handoff_redials_refused_address_while_another_candidate_is_silent() {
    expect_handoff(Duration::from_secs(1), Duration::from_secs(3)).await;
}

#[tokio::test]
async fn handoff_700ms_restart_returns_pong_within_one_second() {
    expect_handoff(Duration::from_millis(700), Duration::from_secs(1)).await;
}

#[tokio::test]
async fn handoff_never_retries_other_addresses_unpinned_dials_or_bad_certificates() {
    let (server, _, pin) = handoff_listener();
    let addr = server.local_addr().unwrap();
    let other = "127.0.0.1:0".parse().unwrap();
    let wrong_pin = "00".repeat(32);
    for (hint, fingerprint, bad_cert) in [
        (None, Some(pin.as_str()), false),
        (Some(other), Some(pin.as_str()), false),
        (Some(addr), None, false),
        (Some(addr), Some(wrong_pin.as_str()), true),
    ] {
        let candidates = [addr];
        let dial = connect_race_with_handoff(
            &candidates,
            fingerprint,
            None,
            false,
            None,
            None,
            UsbTransportPriority::PreferLan,
            TEST_LIMIT,
            hint,
        );
        let accept = async {
            let attempt = server.accept().await.unwrap();
            if bad_cert {
                assert!(attempt.await.is_err());
            } else {
                attempt.refuse();
            }
        };
        let (result, ()) = timeout(TEST_LIMIT, async { tokio::join!(dial, accept) })
            .await
            .expect("unexpected redial");
        let error = result.err().expect("must fail closed").to_string();
        if bad_cert {
            assert!(error.contains("fingerprint mismatch"), "{error}");
        } else {
            assert!(error.contains("refused"), "{error}");
        }
    }
}

#[tokio::test]
async fn handoff_cancellation_stops_pending_redial() {
    let (server, _, pin) = handoff_listener();
    let addr = server.local_addr().unwrap();
    let candidates = [addr];
    let original = {
        let dial = connect_race_with_handoff(
            &candidates,
            Some(&pin),
            None,
            false,
            None,
            None,
            UsbTransportPriority::PreferLan,
            TEST_LIMIT,
            Some(addr),
        );
        tokio::select! {
            _ = dial => panic!("premature dial result"),
            attempt = timeout(TEST_LIMIT, server.accept()) => {
                let attempt = attempt.unwrap().unwrap();
                let id = attempt.orig_dst_cid();
                attempt.refuse();
                id
            },
        }
    };
    // Cancelling Connecting can emit a close in another Initial for the same CID.
    // A new connection ID would indicate an orphaned redial.
    let until = Instant::now() + Duration::from_millis(500);
    while let Ok(Some(attempt)) = timeout_at(until, server.accept()).await {
        assert_eq!(
            attempt.orig_dst_cid(),
            original,
            "redial after cancellation"
        );
    }
}
