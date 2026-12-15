//! L2 Chaos integration tests for `vela-rfb` banner-verified Happy Eyeballs connection racing.
//!
//! Exercises real loopback TCP listeners simulating:
//! - Android TUN VPN proxies (FlClash / Clash / Mihomo) that synthetically ACK TCP connections
//!   for unreachable LAN IPs and immediately send FIN (`UnexpectedEof`).
//! - Blackhole endpoints that accept TCP and stall indefinitely without sending an RFB banner.
//! - macOS `screensharingd` 15-second idle-exit races that drop the first connection with EOF
//!   and serve `"RFB 003.889\n"` on the immediate retry.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use vela_rfb::{RfbError, connect_rfb_banner_race};

/// Spawns a chaos TCP listener that accepts connections and immediately closes them with FIN
/// (0 bytes sent), mimicking an Android TUN proxy fake SYN-ACK for an unreachable LAN target.
async fn spawn_instant_eof_listener() -> (SocketAddr, Arc<Notify>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind instant-EOF listener");
    let addr = listener.local_addr().expect("instant-EOF local_addr");
    let stop = Arc::new(Notify::new());
    let stop_task = stop.clone();

    let handle = tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop_task.notified() => break,
                res = listener.accept() => res,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let _ = stream.shutdown().await;
            drop(stream);
        }
    });

    (addr, stop, handle)
}

/// Allocates and immediately drops a loopback TCP listener so dialing its port returns
/// `ECONNREFUSED` immediately.
async fn allocate_refused_port() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port for refused check");
    let addr = listener.local_addr().expect("refused local_addr");
    drop(listener);
    addr
}

#[tokio::test]
async fn rfb_banner_race_rejects_tun_fake_syn_ack_instant_eof_and_blackhole() {
    // Candidate 1: accepts & immediately sends FIN (FlClash/Clash TUN fake SYN-ACK).
    let (fake_tun_addr, fake_tun_stop, fake_tun_task) = spawn_instant_eof_listener().await;

    // Candidate 2: accepts & stalls forever without sending any banner bytes (blackhole).
    let blackhole_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind blackhole listener");
    let blackhole_addr = blackhole_listener
        .local_addr()
        .expect("blackhole local_addr");
    let blackhole_stop = Arc::new(Notify::new());
    let blackhole_stop_task = blackhole_stop.clone();
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            tokio::select! {
                _ = blackhole_stop_task.notified() => break,
                res = blackhole_listener.accept() => {
                    match res {
                        Ok((stream, _)) => held.push(stream),
                        Err(_) => break,
                    }
                }
            }
        }
    });

    // Candidate 3: delays ~80ms then sends real macOS Screen Sharing banner `"RFB 003.889\n"`.
    let real_rfb_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind real RFB listener");
    let real_rfb_addr = real_rfb_listener.local_addr().expect("real RFB local_addr");
    let real_rfb_task = tokio::spawn(async move {
        let (mut stream, _) = real_rfb_listener.accept().await.expect("accept real RFB");
        tokio::time::sleep(Duration::from_millis(80)).await;
        stream
            .write_all(b"RFB 003.889\n")
            .await
            .expect("write RFB banner");
        let mut client_ver = [0u8; 12];
        stream
            .read_exact(&mut client_ver)
            .await
            .expect("read client RFB version");
        assert_eq!(&client_ver, b"RFB 003.008\n");
    });

    let started = Instant::now();
    let (mut stream, winning_addr, banner) = connect_rfb_banner_race(
        &[fake_tun_addr, blackhole_addr, real_rfb_addr],
        Duration::from_secs(3),
    )
    .await
    .expect("banner race must reject fake-TUN EOF & blackhole and pick candidate 3");
    let elapsed = started.elapsed();

    assert_eq!(
        winning_addr, real_rfb_addr,
        "expected candidate 3 ({real_rfb_addr}) to win, got {winning_addr}"
    );
    assert_eq!(&banner, b"RFB 003.889\n");
    assert!(
        elapsed < Duration::from_secs(2),
        "banner race must finish well under 2s, took {elapsed:?}"
    );

    // Prove the returned TCP stream is genuinely connected to candidate 3 and usable.
    stream
        .write_all(b"RFB 003.008\n")
        .await
        .expect("write client RFB version");
    drop(stream);

    tokio::time::timeout(Duration::from_secs(2), real_rfb_task)
        .await
        .expect("real RFB task must finish promptly")
        .expect("real RFB task panicked");

    fake_tun_stop.notify_waiters();
    blackhole_stop.notify_waiters();
    let _ = fake_tun_task.await;
    let _ = blackhole_task.await;
}

#[tokio::test]
async fn rfb_banner_race_retries_transient_early_eof() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind transient-EOF listener");
    let addr = listener.local_addr().expect("transient-EOF local_addr");
    let accept_count = Arc::new(AtomicUsize::new(0));
    let accept_count_srv = accept_count.clone();

    let server_task = tokio::spawn(async move {
        // Attempt 1: immediate FIN mimicking macOS `screensharingd` 15s idle-exit race.
        let (mut first, _) = listener.accept().await.expect("accept attempt 1");
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        let _ = first.shutdown().await;
        drop(first);

        // Attempt 2: fresh `screensharingd` serves real RFB 3.889 banner cleanly.
        let (mut second, _) = listener.accept().await.expect("accept attempt 2");
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        second
            .write_all(b"RFB 003.889\n")
            .await
            .expect("write RFB banner on retry");
        let mut client_ver = [0u8; 12];
        second
            .read_exact(&mut client_ver)
            .await
            .expect("read client version on retry");
        assert_eq!(&client_ver, b"RFB 003.008\n");
    });

    let started = Instant::now();
    let (mut stream, winning_addr, banner) =
        connect_rfb_banner_race(&[addr], Duration::from_secs(3))
            .await
            .expect("single transient early EOF must recover cleanly via retry");
    let elapsed = started.elapsed();

    assert_eq!(winning_addr, addr);
    assert_eq!(&banner, b"RFB 003.889\n");
    assert_eq!(
        accept_count.load(Ordering::SeqCst),
        2,
        "expected exactly 2 accepted connections (1 dropped + 1 succeeded)"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "transient early-EOF retry must complete well under 2s, took {elapsed:?}"
    );

    stream
        .write_all(b"RFB 003.008\n")
        .await
        .expect("write client version");
    drop(stream);

    tokio::time::timeout(Duration::from_secs(2), server_task)
        .await
        .expect("server task must finish promptly")
        .expect("server task panicked");
}

#[tokio::test]
async fn rfb_banner_race_all_fake_or_refused_returns_actionable_error() {
    // 1. All instant-EOF (fake TUN proxies) -> fails fast with actionable ConnectFailed guidance.
    let (eof1, stop1, task1) = spawn_instant_eof_listener().await;
    let (eof2, stop2, task2) = spawn_instant_eof_listener().await;

    let started_eof = Instant::now();
    let err_eof = connect_rfb_banner_race(&[eof1, eof2], Duration::from_secs(3))
        .await
        .expect_err("all instant-EOF candidates must fail");
    let elapsed_eof = started_eof.elapsed();

    assert!(
        elapsed_eof < Duration::from_millis(1500),
        "all instant-EOF race must fail fast (<1.5s, timeout=3s), took {elapsed_eof:?}"
    );
    match err_eof {
        RfbError::ConnectFailed(msg) => {
            assert!(
                !msg.trim().is_empty(),
                "ConnectFailed error message must not be empty"
            );
            assert!(
                msg.contains("Tailscale") || msg.contains("5900"),
                "expected actionable Tailscale/5900 guidance on early EOF, got: {msg}"
            );
        }
        other => panic!("expected RfbError::ConnectFailed, got {other:?}"),
    }

    // 2. All connection-refused -> fails immediately without waiting for timeout.
    let refused1 = allocate_refused_port().await;
    let refused2 = allocate_refused_port().await;

    let started_refused = Instant::now();
    let err_refused = connect_rfb_banner_race(&[refused1, refused2], Duration::from_secs(3))
        .await
        .expect_err("all connection-refused candidates must fail");
    let elapsed_refused = started_refused.elapsed();

    assert!(
        elapsed_refused < Duration::from_millis(500),
        "all refused race must fail fast (<500ms, timeout=3s), took {elapsed_refused:?}"
    );
    match err_refused {
        RfbError::ConnectFailed(msg) => {
            assert!(
                !msg.trim().is_empty(),
                "refused ConnectFailed message must be descriptive"
            );
        }
        other => panic!("expected RfbError::ConnectFailed, got {other:?}"),
    }

    // 3. Mixed instant-EOF + refused -> fails fast with actionable ConnectFailed guidance.
    let started_mixed = Instant::now();
    let err_mixed = connect_rfb_banner_race(&[eof1, refused1], Duration::from_secs(3))
        .await
        .expect_err("mixed fake-EOF and refused candidates must fail");
    let elapsed_mixed = started_mixed.elapsed();

    assert!(
        elapsed_mixed < Duration::from_millis(1500),
        "mixed EOF+refused race must fail fast (<1.5s), took {elapsed_mixed:?}"
    );
    assert!(
        matches!(err_mixed, RfbError::ConnectFailed(ref msg) if !msg.trim().is_empty()),
        "expected descriptive ConnectFailed for mixed EOF+refused, got {err_mixed:?}"
    );

    // 4. Empty candidate list -> immediate non-panicking ConnectFailed.
    let err_empty = connect_rfb_banner_race(&[], Duration::from_secs(1))
        .await
        .expect_err("empty candidate list must return ConnectFailed");
    assert!(
        matches!(err_empty, RfbError::ConnectFailed(ref msg) if !msg.trim().is_empty()),
        "expected descriptive ConnectFailed for empty candidates, got {err_empty:?}"
    );

    stop1.notify_waiters();
    stop2.notify_waiters();
    let _ = task1.await;
    let _ = task2.await;
}
