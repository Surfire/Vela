//! L2 Chaos Proxy & L4 Soak integration tests for `vela-transport`.
//!
//! Default CI tests (fast, deterministic, zero flakiness):
//! - `usb_bridge_instant_eof_and_rst_fail_fast_and_fallback`
//! - `usb_bridge_half_open_write_stall_tears_down_bounded`
//! - `cross_transport_unified_ed25519_roam_and_atomic_revocation`
//! - `usb_bridge_sustained_high_bitrate_fast`
//!
//! Nightly / on-demand L4 Soak tests (`cargo test --test chaos_and_soak -- --ignored --nocapture`):
//! - `soak_usb_bridge_high_bitrate_90s`
//! - `soak_lossy_wan_jitter_60s`

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    ControlMessage, Orientation, PROTOCOL_VERSION, VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME,
    VideoCodec, VideoFrameHeader,
};
use vela_transport::usb_bridge::{
    MAX_USB_BRIDGE_PACKET_BYTES, USB_BRIDGE_WRITE_TIMEOUT, UsbBridgeClient, UsbBridgeServer,
};
use vela_transport::{
    ClientIdentity, ReceivedMedia, TransportError, UsbTransportPriority, VelaServer,
    connect_direct_with_identity, connect_race, connect_race_with_options, default_client_identity,
    tls,
};

/// Fast deterministic SplitMix64 PRNG so chaos packet loss, jitter, and payload patterns are
/// 100% reproducible across platforms with zero extra crate dependencies.
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Pre-generated 16 x 128 KiB pseudo-random templates enabling full byte-for-byte frame integrity
/// checks at native `memcpy`/`memcmp` speeds even in unoptimized debug builds.
struct FrameIntegrityTemplates {
    banks: Vec<Vec<u8>>,
}

impl FrameIntegrityTemplates {
    const BANK_COUNT: usize = 16;
    const MAX_FRAME_LEN: usize = 128 * 1024;

    fn new(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let mut banks = Vec::with_capacity(Self::BANK_COUNT);
        for _ in 0..Self::BANK_COUNT {
            let mut buf = vec![0u8; Self::MAX_FRAME_LEN];
            for offset in (0..Self::MAX_FRAME_LEN).step_by(8) {
                buf[offset..offset + 8].copy_from_slice(&rng.next_u64().to_le_bytes());
            }
            banks.push(buf);
        }
        Self { banks }
    }

    fn build(&self, header: &VideoFrameHeader, len: usize) -> Bytes {
        assert!(
            (24..=Self::MAX_FRAME_LEN).contains(&len),
            "frame len {len} out of template range"
        );
        let bank = &self.banks[(header.frame_id as usize) & (Self::BANK_COUNT - 1)];
        let mut buf = bank[..len].to_vec();
        buf[0..4].copy_from_slice(&header.gop_id.to_be_bytes());
        buf[4..8].copy_from_slice(&header.frame_id.to_be_bytes());
        buf[8..16].copy_from_slice(&header.pts_us.to_be_bytes());
        buf[len - 8..len - 4].copy_from_slice(&(!header.gop_id).to_be_bytes());
        buf[len - 4..len].copy_from_slice(&(!header.frame_id).to_be_bytes());
        Bytes::from(buf)
    }

    fn verify(&self, header: &VideoFrameHeader, payload: &[u8]) -> bool {
        let len = payload.len();
        if !(24..=Self::MAX_FRAME_LEN).contains(&len) {
            return false;
        }
        if payload[0..4] != header.gop_id.to_be_bytes()
            || payload[4..8] != header.frame_id.to_be_bytes()
            || payload[8..16] != header.pts_us.to_be_bytes()
            || payload[len - 8..len - 4] != (!header.gop_id).to_be_bytes()
            || payload[len - 4..len] != (!header.frame_id).to_be_bytes()
        {
            return false;
        }
        let bank = &self.banks[(header.frame_id as usize) & (Self::BANK_COUNT - 1)];
        payload[16..len - 8] == bank[16..len - 8]
    }
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "vela_chaos_{prefix}_{}_{nanos}_{seq}",
        std::process::id()
    ))
}

fn make_hello(client_id: &str, client_name: &str, pairing_token: Option<String>) -> ControlMessage {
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

fn make_hello_ack() -> ControlMessage {
    ControlMessage::HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name: "VelaChaosHost".to_string(),
        display_width: 1920,
        display_height: 1080,
        scale: 2,
        orientation: Orientation::Landscape,
        active_codec: VideoCodec::Hevc,
    }
}

#[derive(Clone, Copy)]
enum TcpChaosCloseMode {
    InstantFin,
    DelayedRst(Duration),
}

async fn spawn_tcp_chaos_listener(
    mode: TcpChaosCloseMode,
) -> (u16, Arc<Notify>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TCP chaos listener");
    let port = listener.local_addr().expect("chaos local_addr").port();
    let stop = Arc::new(Notify::new());
    let stop_task = stop.clone();

    let handle = tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop_task.notified() => break,
                res = listener.accept() => res,
            };
            let Ok((mut tcp, _)) = accepted else {
                break;
            };
            match mode {
                TcpChaosCloseMode::InstantFin => {
                    let _ = tcp.shutdown().await;
                    drop(tcp);
                }
                TcpChaosCloseMode::DelayedRst(delay) => {
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        // SO_LINGER(0) emits a real TCP RST immediately upon close().
                        let _ = SockRef::from(&tcp).set_linger(Some(Duration::ZERO));
                        drop(tcp);
                    });
                }
            }
        }
    });

    (port, stop, handle)
}

fn bind_small_recvbuf_tcp_listener() -> TcpListener {
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
        .expect("create TCP socket for chaos proxy");
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_recv_buffer_size(4096);
    let _ = sock.set_nonblocking(true);
    sock.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
        .expect("bind chaos proxy listener");
    sock.listen(16).expect("listen chaos proxy");
    let std_listener: std::net::TcpListener = sock.into();
    TcpListener::from_std(std_listener).expect("convert to tokio TcpListener")
}

/// Programmable TCP loopback proxy forwarding initial traffic between `UsbBridgeClient` and
/// `UsbBridgeServer`, then pausing reads on the client-facing socket while keeping both sockets
/// open (half-open TCP write stall).
struct StallableTcpProxy {
    port: u16,
    pause_reads: Arc<AtomicBool>,
    pause_notify: Arc<Notify>,
    release_notify: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl StallableTcpProxy {
    fn start(upstream_port: u16) -> Self {
        let listener = bind_small_recvbuf_tcp_listener();
        let port = listener.local_addr().expect("proxy local_addr").port();
        let pause_reads = Arc::new(AtomicBool::new(false));
        let pause_notify = Arc::new(Notify::new());
        let release_notify = Arc::new(Notify::new());

        let pause_reads_task = pause_reads.clone();
        let pause_notify_task = pause_notify.clone();
        let release_notify_task = release_notify.clone();

        let task = tokio::spawn(async move {
            let accepted = tokio::select! {
                _ = release_notify_task.notified() => return,
                res = listener.accept() => res,
            };
            let Ok((client_tcp, _)) = accepted else {
                return;
            };
            let _ = client_tcp.set_nodelay(true);
            let _ = SockRef::from(&client_tcp).set_recv_buffer_size(4096);

            let upstream_addr = SocketAddr::from(([127, 0, 0, 1], upstream_port));
            let Ok(upstream_tcp) = TcpStream::connect(upstream_addr).await else {
                return;
            };
            let _ = upstream_tcp.set_nodelay(true);

            let (mut c_read, mut c_write) = client_tcp.into_split();
            let (mut u_read, mut u_write) = upstream_tcp.into_split();

            let pause_c2u = pause_reads_task.clone();
            let pause_notify_c2u = pause_notify_task.clone();
            let release_c2u = release_notify_task.clone();

            let c2u = tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    if pause_c2u.load(Ordering::Acquire) {
                        // Hold the socket open without draining SO_RCVBUF (true half-open stall).
                        release_c2u.notified().await;
                        break;
                    }
                    let notified = pause_notify_c2u.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if pause_c2u.load(Ordering::Acquire) {
                        release_c2u.notified().await;
                        break;
                    }
                    tokio::select! {
                        biased;
                        _ = release_c2u.notified() => break,
                        _ = &mut notified => {
                            if pause_c2u.load(Ordering::Acquire) {
                                release_c2u.notified().await;
                                break;
                            }
                        }
                        res = c_read.read(&mut buf) => match res {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if u_write.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                drop((c_read, u_write));
            });

            let pause_u2c = pause_reads_task;
            let pause_notify_u2c = pause_notify_task;
            let release_u2c = release_notify_task;

            let u2c = tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    if pause_u2c.load(Ordering::Acquire) {
                        release_u2c.notified().await;
                        break;
                    }
                    let notified = pause_notify_u2c.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if pause_u2c.load(Ordering::Acquire) {
                        release_u2c.notified().await;
                        break;
                    }
                    tokio::select! {
                        biased;
                        _ = release_u2c.notified() => break,
                        _ = &mut notified => {
                            if pause_u2c.load(Ordering::Acquire) {
                                release_u2c.notified().await;
                                break;
                            }
                        }
                        res = u_read.read(&mut buf) => match res {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if c_write.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                drop((u_read, c_write));
            });

            let _ = tokio::join!(c2u, u2c);
        });

        Self {
            port,
            pause_reads,
            pause_notify,
            release_notify,
            task,
        }
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn pause_reading(&self) {
        self.pause_reads.store(true, Ordering::Release);
        self.pause_notify.notify_waiters();
    }

    async fn close(self) {
        self.release_notify.notify_waiters();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

/// Bidirectional UDP chaos proxy injecting deterministic packet loss and per-packet jitter using
/// one bounded delay min-heap per direction (zero per-packet spawned tasks).
struct UdpChaosProxy {
    front_addr: SocketAddr,
    forwarded_packets: Arc<AtomicU64>,
    dropped_packets: Arc<AtomicU64>,
    stop: Arc<Notify>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl UdpChaosProxy {
    async fn start(
        upstream_addr: SocketAddr,
        loss_percent: u64,
        min_delay_ms: u64,
        max_delay_ms: u64,
        seed: u64,
    ) -> Self {
        assert!(loss_percent <= 100);
        assert!(min_delay_ms <= max_delay_ms);

        let front = Arc::new(
            UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("bind chaos front UDP"),
        );
        let back = Arc::new(
            UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("bind chaos back UDP"),
        );
        for sock in [&front, &back] {
            let sref = SockRef::from(sock.as_ref());
            let _ = sref.set_recv_buffer_size(2 * 1024 * 1024);
            let _ = sref.set_send_buffer_size(2 * 1024 * 1024);
        }
        back.connect(upstream_addr)
            .await
            .expect("connect chaos back UDP to server");
        let front_addr = front.local_addr().expect("chaos front local_addr");

        let client_addr: Arc<std::sync::Mutex<Option<SocketAddr>>> =
            Arc::new(std::sync::Mutex::new(None));
        let forwarded_packets = Arc::new(AtomicU64::new(0));
        let dropped_packets = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(Notify::new());

        let (c2s_tx, c2s_rx) = mpsc::channel::<(Instant, Vec<u8>)>(4096);
        let (s2c_tx, s2c_rx) = mpsc::channel::<(Instant, Vec<u8>)>(4096);

        let delay_span = (max_delay_ms - min_delay_ms) + 1;

        // Task 1: client -> proxy_front reader
        let t_c2s_read = {
            let front = front.clone();
            let client_addr = client_addr.clone();
            let dropped = dropped_packets.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let mut rng = SplitMix64::new(seed ^ 0xC11E_0001);
                let mut current_base_ms = min_delay_ms;
                let mut pkt_idx = 0u64;
                let mut buf = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
                loop {
                    let recv = tokio::select! {
                        _ = stop.notified() => break,
                        res = front.recv_from(&mut buf) => res,
                    };
                    let Ok((n, src)) = recv else {
                        break;
                    };
                    *client_addr.lock().unwrap_or_else(|e| e.into_inner()) = Some(src);
                    if (rng.next_u64() % 100) < loss_percent {
                        dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    // Correlated WAN jitter across [min_delay_ms, max_delay_ms]: smoothly varying
                    // link delay plus per-packet micro-jitter so packets experience real 40-80ms
                    // WAN jitter and mild reordering without 45% artificial white-noise reorder storms.
                    let base_span = delay_span.saturating_sub(8).max(1);
                    let micro_span = (delay_span - base_span).max(1);
                    if pkt_idx.is_multiple_of(16) {
                        current_base_ms = min_delay_ms + (rng.next_u64() % base_span);
                    }
                    pkt_idx = pkt_idx.wrapping_add(1);
                    let delay_ms =
                        (current_base_ms + (rng.next_u64() % micro_span)).min(max_delay_ms);
                    let due = Instant::now() + Duration::from_millis(delay_ms);
                    if c2s_tx.try_send((due, buf[..n].to_vec())).is_err() {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
        };

        // Task 2: proxy_back -> server delay flusher
        let t_c2s_flush = {
            let back = back.clone();
            let forwarded = forwarded_packets.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                Self::run_delay_flusher(c2s_rx, stop, forwarded, move |pkt| {
                    let back = back.clone();
                    async move {
                        let _ = back.send(&pkt).await;
                    }
                })
                .await;
            })
        };

        // Task 3: server -> proxy_back reader
        let t_s2c_read = {
            let back = back.clone();
            let dropped = dropped_packets.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let mut rng = SplitMix64::new(seed ^ 0x5E20_0002);
                let mut current_base_ms = min_delay_ms;
                let mut pkt_idx = 0u64;
                let mut buf = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
                loop {
                    let recv = tokio::select! {
                        _ = stop.notified() => break,
                        res = back.recv(&mut buf) => res,
                    };
                    let Ok(n) = recv else {
                        break;
                    };
                    if (rng.next_u64() % 100) < loss_percent {
                        dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let base_span = delay_span.saturating_sub(8).max(1);
                    let micro_span = (delay_span - base_span).max(1);
                    if pkt_idx.is_multiple_of(16) {
                        current_base_ms = min_delay_ms + (rng.next_u64() % base_span);
                    }
                    pkt_idx = pkt_idx.wrapping_add(1);
                    let delay_ms =
                        (current_base_ms + (rng.next_u64() % micro_span)).min(max_delay_ms);
                    let due = Instant::now() + Duration::from_millis(delay_ms);
                    if s2c_tx.try_send((due, buf[..n].to_vec())).is_err() {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
        };

        // Task 4: proxy_front -> client delay flusher
        let t_s2c_flush = {
            let front = front.clone();
            let client_addr = client_addr.clone();
            let forwarded = forwarded_packets.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                Self::run_delay_flusher(s2c_rx, stop, forwarded, move |pkt| {
                    let front = front.clone();
                    let dst = *client_addr.lock().unwrap_or_else(|e| e.into_inner());
                    async move {
                        if let Some(addr) = dst {
                            let _ = front.send_to(&pkt, addr).await;
                        }
                    }
                })
                .await;
            })
        };

        Self {
            front_addr,
            forwarded_packets,
            dropped_packets,
            stop,
            tasks: vec![t_c2s_read, t_c2s_flush, t_s2c_read, t_s2c_flush],
        }
    }

    async fn run_delay_flusher<F, Fut>(
        mut rx: mpsc::Receiver<(Instant, Vec<u8>)>,
        stop: Arc<Notify>,
        forwarded: Arc<AtomicU64>,
        send_fn: F,
    ) where
        F: Fn(Vec<u8>) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        const MAX_HEAP_ITEMS: usize = 8192;
        let mut heap: BinaryHeap<Reverse<(Instant, u64, Vec<u8>)>> = BinaryHeap::new();
        let mut seq = 0u64;

        loop {
            // Drain all already-due packets before awaiting the next event.
            let now = Instant::now();
            while let Some(Reverse((due, _, _))) = heap.peek() {
                if *due <= now {
                    let Reverse((_, _, pkt)) = heap.pop().expect("peeked element exists");
                    send_fn(pkt).await;
                    forwarded.fetch_add(1, Ordering::Relaxed);
                } else {
                    break;
                }
            }

            let next_due = heap.peek().map(|Reverse((due, _, _))| *due);
            tokio::select! {
                biased;
                _ = stop.notified() => break,
                _ = async {
                    if let Some(due) = next_due {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if next_due.is_some() => {}
                item = rx.recv() => match item {
                    Some((due, pkt)) => {
                        if heap.len() < MAX_HEAP_ITEMS {
                            seq = seq.wrapping_add(1);
                            heap.push(Reverse((due, seq, pkt)));
                        }
                    }
                    None => break,
                }
            }
        }
    }

    fn front_addr(&self) -> SocketAddr {
        self.front_addr
    }

    fn stats(&self) -> (u64, u64) {
        (
            self.forwarded_packets.load(Ordering::Relaxed),
            self.dropped_packets.load(Ordering::Relaxed),
        )
    }

    async fn close(self) {
        self.stop.notify_waiters();
        for task in self.tasks {
            task.abort();
            let _ = task.await;
        }
    }
}

#[tokio::test]
async fn usb_bridge_instant_eof_and_rst_fail_fast_and_fallback() {
    // Warm up TLS crypto provider and default client identity so cold keygen does not skew timing.
    tls::install_crypto_provider();
    let _ = default_client_identity().expect("default client identity");

    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let lan_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let srv_ref = Arc::clone(&server);
    let srv_task = tokio::spawn(async move {
        while let Some(sess) = srv_ref.accept().await {
            tokio::spawn(async move {
                while let Ok(msg) = sess.recv_control().await {
                    if let ControlMessage::Ping { ts_us } = msg {
                        let _ = sess
                            .send_control(&ControlMessage::Pong {
                                ts_us,
                                rtt_us: 100,
                                fps: 120,
                                bitrate_kbps: 45_000,
                            })
                            .await;
                    }
                }
            });
        }
    });

    for (label_mode, mode, ping_ts) in [
        ("instant-FIN", TcpChaosCloseMode::InstantFin, 9101u64),
        (
            "1ms-RST",
            TcpChaosCloseMode::DelayedRst(Duration::from_millis(1)),
            9102u64,
        ),
    ] {
        let (chaos_port, chaos_stop, chaos_task) = spawn_tcp_chaos_listener(mode).await;

        // 1. PreferUsb: must reject dead USB bridge well under 1500ms (vs 5s timeout) and fall back
        //    cleanly to the real LAN VelaServer.
        let started_prefer = Instant::now();
        let (client, connected_label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(chaos_port),
            UsbTransportPriority::PreferUsb,
            Duration::from_secs(5),
        )
        .await
        .unwrap_or_else(|e| {
            panic!("PreferUsb ({label_mode}) must fall back to LAN, failed with: {e}")
        });
        let elapsed_prefer = started_prefer.elapsed();

        assert!(
            elapsed_prefer < Duration::from_millis(1500),
            "PreferUsb ({label_mode}) must reject dead USB and connect LAN in <1500ms, took {elapsed_prefer:?}"
        );
        assert_eq!(connected_label, lan_addr.to_string());
        assert_eq!(observed_fp, fp);

        client
            .send_control(&ControlMessage::Ping { ts_us: ping_ts })
            .await
            .expect("send fallback ping");
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("fallback pong timeout")
            .expect("fallback pong recv");
        assert!(matches!(pong, ControlMessage::Pong { ts_us, .. } if ts_us == ping_ts));
        client.close();

        // 2. UsbOnly: must fail fast (<1500ms) with EOF/reset error and NEVER touch LAN candidates.
        let udp_sentinel = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sentinel_addr = udp_sentinel.local_addr().unwrap();

        let started_usb_only = Instant::now();
        let err = match connect_race_with_options(
            &[sentinel_addr, lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(chaos_port),
            UsbTransportPriority::UsbOnly,
            Duration::from_secs(5),
        )
        .await
        {
            Ok((_, lbl, _)) => {
                panic!("UsbOnly ({label_mode}) must fail against dead USB listener, got {lbl}")
            }
            Err(e) => e,
        };
        let elapsed_usb_only = started_usb_only.elapsed();

        assert!(
            elapsed_usb_only < Duration::from_millis(1500),
            "UsbOnly ({label_mode}) must fail fast in <1500ms (timeout=5s), took {elapsed_usb_only:?}"
        );
        match err {
            TransportError::AllEndpointsFailed(msg) => {
                let lower = msg.to_ascii_lowercase();
                assert!(
                    msg.starts_with(&format!("usb-only: usb:{chaos_port}:")),
                    "expected usb-only prefix ({label_mode}), got: {msg}"
                );
                assert!(
                    lower.contains("eof") || lower.contains("reset"),
                    "expected EOF/reset error ({label_mode}), got: {msg}"
                );
                assert!(
                    !lower.contains("handshake timed out"),
                    "must not report misleading QUIC handshake timeout ({label_mode}): {msg}"
                );
            }
            other => panic!("expected AllEndpointsFailed ({label_mode}), got {other:?}"),
        }

        let mut sentinel_buf = [0u8; 64];
        assert!(
            udp_sentinel.try_recv(&mut sentinel_buf).is_err(),
            "UsbOnly ({label_mode}) must NEVER send UDP packets to LAN candidates"
        );

        chaos_stop.notify_waiters();
        let _ = chaos_task.await;
    }

    server.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
}

#[tokio::test]
async fn usb_bridge_half_open_write_stall_tears_down_bounded() {
    tls::install_crypto_provider();

    // Real VelaServer + explicit real UsbBridgeServer -> StallableTcpProxy -> real UsbBridgeClient.
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let server_udp_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let usb_server = UsbBridgeServer::bind(0, server_udp_addr).expect("bind UsbBridgeServer");
    let proxy = StallableTcpProxy::start(usb_server.port());

    let srv_ref = Arc::clone(&server);
    let srv_task = tokio::spawn(async move {
        if let Some(sess) = srv_ref.accept().await
            && let Ok(ControlMessage::Ping { ts_us }) = sess.recv_control().await
        {
            let _ = sess
                .send_control(&ControlMessage::Pong {
                    ts_us,
                    rtt_us: 100,
                    fps: 120,
                    bitrate_kbps: 45_000,
                })
                .await;
            // Keep server-side session alive until closed by test teardown.
            let _ = tokio::time::timeout(Duration::from_secs(12), sess.recv_control()).await;
        }
    });

    // Connect real UsbBridgeClient (with production 4s USB_BRIDGE_WRITE_TIMEOUT) through the proxy.
    let (local_udp_addr, bridge_client) = UsbBridgeClient::connect(proxy.port())
        .await
        .expect("connect UsbBridgeClient to proxy");

    // Verify full bidirectional QUIC traffic flows cleanly through UsbBridgeClient -> Proxy ->
    // UsbBridgeServer -> VelaServer before injecting the half-open write stall.
    let (client_sess, _, observed_fp) =
        connect_race(&[local_udp_addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("QUIC handshake through proxy + USB bridge must succeed");
    assert_eq!(observed_fp, fp);

    client_sess
        .send_control(&ControlMessage::Ping { ts_us: 9201 })
        .await
        .expect("send initial ping through USB bridge proxy");
    let pong = tokio::time::timeout(Duration::from_secs(2), client_sess.recv_control())
        .await
        .expect("initial pong timeout")
        .expect("initial pong recv");
    assert!(matches!(pong, ControlMessage::Pong { ts_us: 9201, .. }));

    // Arm EOF notification before triggering the half-open stall.
    let eof_notify = bridge_client.eof_notify();
    let eof_fut = eof_notify.notified();
    tokio::pin!(eof_fut);
    eof_fut.as_mut().enable();

    // Pause proxy reads while holding TCP open so kernel TCP send buffer fills and write_all stalls.
    proxy.pause_reading();

    let feeder = tokio::spawn(async move {
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let payload = [0xA5u8; 1200];
        let mut sent = 0u64;
        loop {
            if sender.send_to(&payload, local_udp_addr).await.is_err() {
                break;
            }
            sent += 1;
            if sent.is_multiple_of(32) {
                tokio::task::yield_now().await;
            }
        }
    });

    let stall_started = Instant::now();
    if !bridge_client.is_eof() {
        tokio::time::timeout(Duration::from_secs(10), &mut eof_fut)
            .await
            .expect(
                "UsbBridgeClient must tear down half-open stalled tunnel within <10s via 4s write timeout",
            );
    }
    let elapsed = stall_started.elapsed();

    assert!(
        bridge_client.is_eof(),
        "UsbBridgeClient must mark is_eof() after write timeout teardown"
    );
    let min_expected = USB_BRIDGE_WRITE_TIMEOUT.saturating_sub(Duration::from_millis(500));
    assert!(
        elapsed >= min_expected,
        "expected teardown via bounded {USB_BRIDGE_WRITE_TIMEOUT:?} write timeout, fired too early in {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "teardown must stay well below QUIC 20s idle timeout (<10s), took {elapsed:?}"
    );

    feeder.abort();
    client_sess.close();
    drop(bridge_client);
    proxy.close().await;
    usb_server.close();
    server.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
}

#[tokio::test]
async fn cross_transport_unified_ed25519_roam_and_atomic_revocation() {
    tls::install_crypto_provider();

    let host_cert_dir = unique_temp_dir("host_cert");
    let client_id_dir = unique_temp_dir("client_id");
    let _ = std::fs::remove_dir_all(&host_cert_dir);
    let _ = std::fs::remove_dir_all(&client_id_dir);

    // Real auth-enforced VelaServer with persistent temp cert_dir.
    let server = Arc::new(
        VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&host_cert_dir))
            .expect("bind auth-enforced VelaServer"),
    );
    assert!(server.is_auth_enforced());
    let lan_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let usb_bridge_port = server
        .usb_bridge_port()
        .expect("VelaServer must bind ephemeral UsbBridgeServer");
    let initial_token = server.pairing_token();

    // Persistent client Ed25519 identity backed by client_key.der + client_cert.der on disk.
    let client_id =
        ClientIdentity::load_or_generate(&client_id_dir).expect("generate persistent client id");
    assert!(
        client_id_dir.join("client_key.der").exists(),
        "persistent client_key.der must be written to disk"
    );
    assert!(
        client_id_dir.join("client_cert.der").exists(),
        "persistent client_cert.der must be written to disk"
    );

    let srv_ref = Arc::clone(&server);
    let srv_task = tokio::spawn(async move {
        while let Some(sess) = srv_ref.accept().await {
            tokio::spawn(async move {
                while let Ok(msg) = sess.recv_control().await {
                    let reply = match msg {
                        ControlMessage::Hello { .. } => Some(make_hello_ack()),
                        ControlMessage::Ping { ts_us } => Some(ControlMessage::Pong {
                            ts_us,
                            rtt_us: 80,
                            fps: 120,
                            bitrate_kbps: 45_000,
                        }),
                        _ => None,
                    };
                    if let Some(reply) = reply
                        && sess.send_control(&reply).await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    // 1. Pair once over LAN mTLS using the single-use pairing token.
    let (lan_sess, _, observed_fp) =
        connect_direct_with_identity(lan_addr, Some(&fp), &client_id, Duration::from_secs(3))
            .await
            .expect("initial LAN mTLS connect");
    assert_eq!(observed_fp, fp);
    lan_sess
        .send_control(&make_hello(
            "vela-roam-device",
            "VelaTestClient",
            Some(initial_token.clone()),
        ))
        .await
        .expect("send initial LAN Hello");
    let ack_lan = tokio::time::timeout(Duration::from_secs(3), lan_sess.recv_control())
        .await
        .expect("LAN HelloAck timeout")
        .expect("LAN HelloAck must succeed");
    assert!(matches!(ack_lan, ControlMessage::HelloAck { .. }));
    assert_eq!(server.authorized_peer_count(), 1);
    assert_ne!(
        server.pairing_token(),
        initial_token,
        "single-use pairing token must rotate immediately after enrollment"
    );
    lan_sess.close();

    // 2. Reload persistent `client_key.der` from disk and roam over real USB Bridge WITHOUT a
    //    pairing token -> assert zero 401!
    let reloaded_id =
        ClientIdentity::load_or_generate(&client_id_dir).expect("reload persistent client id");
    assert_eq!(reloaded_id.key_der, client_id.key_der);
    assert_eq!(reloaded_id.ed25519_pubkey(), client_id.ed25519_pubkey());

    let (usb_local_udp, usb_bridge_client) = UsbBridgeClient::connect(usb_bridge_port)
        .await
        .expect("connect UsbBridgeClient for roam");
    let (usb_sess, _, usb_fp) = connect_direct_with_identity(
        usb_local_udp,
        Some(&fp),
        &reloaded_id,
        Duration::from_secs(3),
    )
    .await
    .expect("USB Bridge mTLS connect");
    assert_eq!(usb_fp, fp);

    usb_sess
        .send_control(&make_hello("vela-roam-device", "VelaTestClient", None))
        .await
        .expect("send tokenless USB Hello");
    let ack_usb = tokio::time::timeout(Duration::from_secs(3), usb_sess.recv_control())
        .await
        .expect("USB HelloAck timeout")
        .expect("USB roam with enrolled Ed25519 identity must succeed with zero 401");
    assert!(matches!(ack_usb, ControlMessage::HelloAck { .. }));

    // Confirm the roamed USB session is live and active.
    usb_sess
        .send_control(&ControlMessage::Ping { ts_us: 9301 })
        .await
        .expect("send active USB ping");
    let pong_usb = tokio::time::timeout(Duration::from_secs(2), usb_sess.recv_control())
        .await
        .expect("active USB pong timeout")
        .expect("active USB pong recv");
    assert!(matches!(pong_usb, ControlMessage::Pong { ts_us: 9301, .. }));
    assert!(!usb_sess.is_closed());

    // 3. Keep USB session active -> invoke per-peer revocation -> assert active session is
    //    terminated immediately with 401 and subsequent reconnect is rejected!
    let enrolled_peer_id = server.authorized_peers()[0].peer_id.clone();
    assert!(
        server
            .revoke_authorized_peer(&enrolled_peer_id)
            .expect("revoke_authorized_peer"),
        "enrolled peer must be revoked"
    );
    assert_eq!(server.authorized_peer_count(), 0);

    let active_err = tokio::time::timeout(Duration::from_secs(2), usb_sess.recv_control())
        .await
        .expect("active session must terminate promptly after revoke_authorized_peer")
        .expect_err("revoked active session must disconnect");
    assert!(
        matches!(active_err, TransportError::Unauthorized(_)),
        "expected Unauthorized (401: revoked) on active session, got {active_err:?}"
    );
    assert!(
        usb_sess.is_closed(),
        "revoked active session must report is_closed() == true"
    );
    drop(usb_sess);
    drop(usb_bridge_client);

    // Subsequent reconnect over USB Bridge without fresh token must be rejected with Unauthorized.
    let (usb_local_udp_after, usb_bridge_after) = UsbBridgeClient::connect(usb_bridge_port)
        .await
        .expect("connect UsbBridgeClient post-revoke");
    let (rejected_usb, _, _) = connect_direct_with_identity(
        usb_local_udp_after,
        Some(&fp),
        &reloaded_id,
        Duration::from_secs(3),
    )
    .await
    .expect("QUIC transport connect before auth gate");
    rejected_usb
        .send_control(&make_hello("vela-roam-device", "VelaTestClient", None))
        .await
        .expect("send post-revoke Hello");
    let reconn_usb_err = tokio::time::timeout(Duration::from_secs(3), rejected_usb.recv_control())
        .await
        .expect("post-revoke USB rejection timeout")
        .expect_err("revoked client must be rejected on USB reconnect");
    assert!(
        matches!(reconn_usb_err, TransportError::Unauthorized(_)),
        "expected Unauthorized on post-revoke USB reconnect, got {reconn_usb_err:?}"
    );
    rejected_usb.close();
    drop(usb_bridge_after);

    // 4. Re-enroll using the current rotated token over USB Bridge, keep active, then invoke
    //    `revoke_all_authorized_peers_and_rotate` -> verify active teardown + token rotation +
    //    LAN reconnect rejection.
    let current_token = server.pairing_token();
    let (usb_local_udp_2, usb_bridge_2) = UsbBridgeClient::connect(usb_bridge_port)
        .await
        .expect("connect UsbBridgeClient for revoke-all");
    let (usb_sess_2, _, _) = connect_direct_with_identity(
        usb_local_udp_2,
        Some(&fp),
        &reloaded_id,
        Duration::from_secs(3),
    )
    .await
    .expect("USB re-enroll connect");
    usb_sess_2
        .send_control(&make_hello(
            "vela-roam-device",
            "VelaTestClient",
            Some(current_token.clone()),
        ))
        .await
        .expect("send re-enroll Hello");
    let ack2 = tokio::time::timeout(Duration::from_secs(3), usb_sess_2.recv_control())
        .await
        .expect("re-enroll HelloAck timeout")
        .expect("re-enroll HelloAck");
    assert!(matches!(ack2, ControlMessage::HelloAck { .. }));
    assert_eq!(server.authorized_peer_count(), 1);

    let (revoked_count, post_revoke_token) = server
        .revoke_all_authorized_peers_and_rotate()
        .expect("revoke_all_authorized_peers_and_rotate");
    assert_eq!(revoked_count, 1);
    assert_eq!(server.authorized_peer_count(), 0);
    assert_ne!(post_revoke_token, current_token);

    let active_err_2 = tokio::time::timeout(Duration::from_secs(2), usb_sess_2.recv_control())
        .await
        .expect("active session must terminate promptly after revoke_all")
        .expect_err("revoke_all must disconnect active session");
    assert!(
        matches!(active_err_2, TransportError::Unauthorized(_)),
        "expected Unauthorized on active session after revoke_all, got {active_err_2:?}"
    );
    usb_sess_2.close();
    drop(usb_bridge_2);

    // Subsequent LAN reconnect with stale token must fail with Unauthorized.
    let (rejected_lan, _, _) =
        connect_direct_with_identity(lan_addr, Some(&fp), &reloaded_id, Duration::from_secs(3))
            .await
            .expect("LAN connect post-revoke-all");
    rejected_lan
        .send_control(&make_hello(
            "vela-roam-device",
            "VelaTestClient",
            Some(current_token),
        ))
        .await
        .expect("send stale-token LAN Hello");
    let lan_err = tokio::time::timeout(Duration::from_secs(3), rejected_lan.recv_control())
        .await
        .expect("post-revoke-all LAN rejection timeout")
        .expect_err("revoked client with stale token must be rejected on LAN");
    assert!(
        matches!(lan_err, TransportError::Unauthorized(_)),
        "expected Unauthorized on post-revoke-all LAN reconnect, got {lan_err:?}"
    );
    rejected_lan.close();

    server.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    let _ = std::fs::remove_dir_all(&host_cert_dir);
    let _ = std::fs::remove_dir_all(&client_id_dir);
}

#[tokio::test]
async fn usb_bridge_sustained_high_bitrate_fast() {
    tls::install_crypto_provider();

    // ~45 Mbps at 120fps for ~2.0s: 240 frames in a single GOP so zero frames are aborted by GOP
    // fencing and we can assert 240/240 exact ordered byte-for-byte delivery.
    const TOTAL_FRAMES: u32 = 240;
    const IDR_BYTES: usize = 120_000;
    const PFRAME_BYTES: usize = 46_200; // (120k + 239*46.2k) / 2s ≈ 44.6 Mbps
    const FRAME_INTERVAL: Duration = Duration::from_micros(8_333);

    let templates = Arc::new(FrameIntegrityTemplates::new(0xFA57_4500_0001));
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let bridge_port = server
        .usb_bridge_port()
        .expect("VelaServer must expose UsbBridgeServer port");
    let fp = server.fingerprint_hex();

    let templates_srv = Arc::clone(&templates);
    let srv_ref = Arc::clone(&server);
    let srv_task = tokio::spawn(async move {
        let sess = srv_ref.accept().await.expect("accept USB high-bitrate");
        let hello = tokio::time::timeout(Duration::from_secs(3), sess.recv_control())
            .await
            .expect("server recv Hello timeout")
            .expect("server recv Hello");
        assert!(matches!(hello, ControlMessage::Hello { .. }));
        sess.send_control(&make_hello_ack())
            .await
            .expect("server send HelloAck");

        let start = Instant::now();
        let mut next_tick = start;
        for frame_id in 0..TOTAL_FRAMES {
            let now = Instant::now();
            if next_tick > now {
                tokio::time::sleep(next_tick - now).await;
            } else if now.duration_since(next_tick) > Duration::from_millis(50) {
                next_tick = now;
            }
            next_tick += FRAME_INTERVAL;

            let is_idr = frame_id == 0;
            let header = VideoFrameHeader {
                gop_id: 0,
                frame_id,
                pts_us: u64::from(frame_id) * 8_333,
                width: 2560,
                height: 1600,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let payload_len = if is_idr { IDR_BYTES } else { PFRAME_BYTES };
            let payload = templates_srv.build(&header, payload_len);
            sess.send_video_frame(header, payload)
                .await
                .unwrap_or_else(|e| panic!("send_video_frame({frame_id}) failed: {e}"));
        }
        // Wait for client's final control Ping to prove all frames drained before closing.
        let ping = tokio::time::timeout(Duration::from_secs(10), sess.recv_control())
            .await
            .expect("server waiting for completion ping timed out")
            .expect("server recv completion ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 9401 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 9401,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 45_000,
        })
        .await
        .expect("server send completion pong");
        tokio::time::sleep(Duration::from_millis(20)).await;
    });

    let (client, label, observed_fp) = connect_race_with_options(
        &[],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        UsbTransportPriority::UsbOnly,
        Duration::from_secs(3),
    )
    .await
    .expect("UsbOnly connect over real UsbBridgeServer + UsbBridgeClient");
    assert_eq!(label, "usb:wired");
    assert_eq!(observed_fp, fp);

    // Open Stream 0 on the wire via real Hello/HelloAck handshake before video streaming begins.
    client
        .send_control(&make_hello("usb-fast", "VelaUsbFastClient", None))
        .await
        .expect("send Hello");
    let ack = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
        .await
        .expect("HelloAck timeout")
        .expect("HelloAck recv");
    assert!(matches!(ack, ControlMessage::HelloAck { .. }));

    let started = Instant::now();
    let mut received = 0u32;
    let mut total_bytes = 0u64;
    let mut last_frame_at: Option<Instant> = None;
    let mut worst_gap = Duration::ZERO;

    while received < TOTAL_FRAMES {
        let media = tokio::time::timeout(Duration::from_secs(5), client.recv_media())
            .await
            .unwrap_or_else(|_| {
                panic!("timed out waiting for frame {received}/{TOTAL_FRAMES} over USB bridge")
            })
            .unwrap_or_else(|e| {
                panic!("unexpected disconnect at frame {received}/{TOTAL_FRAMES}: {e}")
            });
        let ReceivedMedia::Video { header, payload } = media else {
            continue;
        };
        let now = Instant::now();
        if let Some(prev) = last_frame_at {
            worst_gap = worst_gap.max(now.duration_since(prev));
        }
        last_frame_at = Some(now);

        assert_eq!(header.gop_id, 0);
        assert_eq!(
            header.frame_id, received,
            "frames must arrive in exact order without drops"
        );
        let expected_len = if received == 0 {
            IDR_BYTES
        } else {
            PFRAME_BYTES
        };
        assert_eq!(payload.len(), expected_len, "payload length mismatch");
        assert!(
            templates.verify(&header, &payload),
            "data corruption detected in frame {received}"
        );
        total_bytes += payload.len() as u64;
        received += 1;
    }

    let elapsed = started.elapsed();
    let mbps = (total_bytes as f64 * 8.0) / (elapsed.as_secs_f64() * 1_000_000.0);
    println!(
        "[usb-fast] frames={received}/{TOTAL_FRAMES} bytes={total_bytes} elapsed={elapsed:.2?} throughput={mbps:.1} Mbps worst_gap={:.1}ms rtt={:.2}ms",
        worst_gap.as_secs_f64() * 1000.0,
        client.rtt().as_secs_f64() * 1000.0,
    );

    assert!(!client.is_closed(), "session must remain open after burst");
    assert!(
        elapsed < Duration::from_secs(12),
        "2s high-bitrate burst exceeded budget (<12s), took {elapsed:?}"
    );
    assert!(
        worst_gap < Duration::from_millis(1000),
        "inter-frame gap exceeded 1000ms: {worst_gap:?}"
    );

    client
        .send_control(&ControlMessage::Ping { ts_us: 9401 })
        .await
        .expect("send completion ping");
    let pong = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
        .await
        .expect("completion pong timeout")
        .expect("completion pong recv");
    assert!(matches!(pong, ControlMessage::Pong { ts_us: 9401, .. }));

    client.close();
    server.close();
    tokio::time::timeout(Duration::from_secs(3), srv_task)
        .await
        .expect("server task finish timeout")
        .expect("server task panicked");
}

#[tokio::test]
#[ignore = "90-second L4 soak test; run with --ignored --nocapture"]
async fn soak_usb_bridge_high_bitrate_90s() {
    tls::install_crypto_provider();

    const SOAK_DURATION: Duration = Duration::from_secs(90);
    const REPORT_INTERVAL: Duration = Duration::from_secs(10);
    const FRAME_INTERVAL: Duration = Duration::from_micros(8_333); // 120 fps
    const IDR_INTERVAL_FRAMES: u32 = 240; // 2s GOP at 120fps
    const IDR_BYTES: usize = 120_000;
    const PFRAME_BYTES: usize = 49_000; // ~47.5 Mbps average at 120fps

    let templates = Arc::new(FrameIntegrityTemplates::new(0x50A4_0090_0001));
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let bridge_port = server
        .usb_bridge_port()
        .expect("VelaServer must expose UsbBridgeServer port");
    let fp = server.fingerprint_hex();

    let stop_sending = Arc::new(AtomicBool::new(false));
    let stop_sending_srv = Arc::clone(&stop_sending);
    let templates_srv = Arc::clone(&templates);
    let srv_ref = Arc::clone(&server);

    let srv_task = tokio::spawn(async move {
        let sess = srv_ref.accept().await.expect("accept 90s USB soak session");
        let hello = tokio::time::timeout(Duration::from_secs(5), sess.recv_control())
            .await
            .expect("90s USB soak server recv Hello timeout")
            .expect("90s USB soak server recv Hello");
        assert!(matches!(hello, ControlMessage::Hello { .. }));
        sess.send_control(&make_hello_ack())
            .await
            .expect("90s USB soak server send HelloAck");

        let start = Instant::now();
        let mut next_tick = start;
        let mut gop_id = 1u32;
        let mut frame_in_gop = 0u32;
        let mut total_sent = 0u64;
        let mut force_idr = true;

        while start.elapsed() < SOAK_DURATION && !stop_sending_srv.load(Ordering::Relaxed) {
            let now = Instant::now();
            if next_tick > now {
                tokio::time::sleep(next_tick - now).await;
            } else if now.duration_since(next_tick) > Duration::from_millis(50) {
                next_tick = now;
            }
            next_tick += FRAME_INTERVAL;

            let is_idr = force_idr || frame_in_gop >= IDR_INTERVAL_FRAMES;
            if is_idr && total_sent > 0 {
                gop_id = gop_id.wrapping_add(1);
                frame_in_gop = 0;
            }
            force_idr = false;

            let header = VideoFrameHeader {
                gop_id,
                frame_id: frame_in_gop,
                pts_us: start.elapsed().as_micros() as u64,
                width: 2560,
                height: 1600,
                codec: VideoCodec::Hevc,
                flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let len = if is_idr { IDR_BYTES } else { PFRAME_BYTES };
            let payload = templates_srv.build(&header, len);

            let needs_idr = sess
                .send_video_frame(header, payload)
                .await
                .expect("90s USB soak send_video_frame must not disconnect");
            if needs_idr && frame_in_gop >= 15 {
                force_idr = true;
            }

            frame_in_gop = frame_in_gop.wrapping_add(1);
            total_sent += 1;
        }

        // Send explicit Stream-0 completion marker so receiver exits cleanly after the 90s run.
        sess.send_control(&ControlMessage::Pong {
            ts_us: total_sent,
            rtt_us: sess.rtt().as_micros().min(u32::MAX as u128) as u32,
            fps: 120,
            bitrate_kbps: 47_500,
        })
        .await
        .expect("send 90s soak completion control marker");

        // Wait briefly for client ack Ping before tearing down.
        let _ = tokio::time::timeout(Duration::from_secs(5), sess.recv_control()).await;
        total_sent
    });

    let (client, label, observed_fp) = connect_race_with_options(
        &[],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        UsbTransportPriority::UsbOnly,
        Duration::from_secs(5),
    )
    .await
    .expect("90s USB soak connect");
    assert_eq!(label, "usb:wired");
    assert_eq!(observed_fp, fp);

    client
        .send_control(&make_hello("usb-soak-90s", "VelaUsbSoakClient", None))
        .await
        .expect("90s USB soak send Hello");
    let ack = tokio::time::timeout(Duration::from_secs(5), client.recv_control())
        .await
        .expect("90s USB soak HelloAck timeout")
        .expect("90s USB soak HelloAck recv");
    assert!(matches!(ack, ControlMessage::HelloAck { .. }));

    let soak_start = Instant::now();
    let mut last_report_at = soak_start;
    let mut last_frame_at: Option<Instant> = None;
    let mut worst_gap = Duration::ZERO;
    let mut window_worst_gap = Duration::ZERO;
    let mut window_frames = 0u64;
    let mut window_bytes = 0u64;
    let mut total_frames = 0u64;
    let mut total_bytes = 0u64;
    let mut total_idrs = 0u64;
    let mut last_gop: Option<u32> = None;
    let mut last_frame_id: Option<u32> = None;

    let done_ctrl = client.recv_control();
    tokio::pin!(done_ctrl);

    loop {
        tokio::select! {
            biased;
            ctrl_res = &mut done_ctrl => {
                let msg = ctrl_res.expect("90s USB soak completion control must succeed without disconnect");
                assert!(matches!(msg, ControlMessage::Pong { .. }));
                break;
            }
            media_res = tokio::time::timeout(Duration::from_secs(2), client.recv_media()) => {
                let media = media_res
                    .expect("90s USB soak stalled >2000ms waiting for video frame")
                    .expect("90s USB soak must not disconnect unexpectedly");
                let ReceivedMedia::Video { header, payload } = media else {
                    continue;
                };
                let now = Instant::now();
                if let Some(prev) = last_frame_at {
                    let gap = now.duration_since(prev);
                    worst_gap = worst_gap.max(gap);
                    window_worst_gap = window_worst_gap.max(gap);
                }
                last_frame_at = Some(now);

                assert!(
                    templates.verify(&header, &payload),
                    "90s USB soak data corruption at gop={} frame={}",
                    header.gop_id,
                    header.frame_id
                );
                if let Some(prev_gop) = last_gop {
                    assert!(
                        header.gop_id >= prev_gop,
                        "obsolete GOP {} emitted after GOP {}",
                        header.gop_id,
                        prev_gop
                    );
                    if header.gop_id == prev_gop
                        && let Some(prev_fid) = last_frame_id
                    {
                        assert!(
                            header.frame_id > prev_fid,
                            "non-monotonic frame_id {} after {} in GOP {}",
                            header.frame_id,
                            prev_fid,
                            header.gop_id
                        );
                    }
                }
                last_gop = Some(header.gop_id);
                last_frame_id = Some(header.frame_id);

                if header.is_keyframe() {
                    total_idrs += 1;
                }
                total_frames += 1;
                total_bytes += payload.len() as u64;
                window_frames += 1;
                window_bytes += payload.len() as u64;

                let since_report = now.duration_since(last_report_at);
                if since_report >= REPORT_INTERVAL {
                    let win_secs = since_report.as_secs_f64();
                    let win_mbps = (window_bytes as f64 * 8.0) / (win_secs * 1_000_000.0);
                    let win_fps = window_frames as f64 / win_secs;
                    println!(
                        "[soak-usb-90s t={:.1}s] frames={total_frames} (+{window_frames}, {win_fps:.1} fps) throughput={win_mbps:.1} Mbps window_worst_gap={:.1}ms overall_worst_gap={:.1}ms rtt={:.2}ms idrs={total_idrs}",
                        now.duration_since(soak_start).as_secs_f64(),
                        window_worst_gap.as_secs_f64() * 1000.0,
                        worst_gap.as_secs_f64() * 1000.0,
                        client.rtt().as_secs_f64() * 1000.0,
                    );
                    last_report_at = now;
                    window_frames = 0;
                    window_bytes = 0;
                    window_worst_gap = Duration::ZERO;
                }
            }
        }
    }

    let elapsed = soak_start.elapsed();
    let avg_mbps = (total_bytes as f64 * 8.0) / (elapsed.as_secs_f64() * 1_000_000.0);
    let avg_fps = total_frames as f64 / elapsed.as_secs_f64();
    println!(
        "[soak-usb-90s SUMMARY] elapsed={elapsed:.2?} frames={total_frames} ({avg_fps:.1} fps) avg_throughput={avg_mbps:.1} Mbps worst_gap={:.1}ms idrs={total_idrs}",
        worst_gap.as_secs_f64() * 1000.0,
    );

    stop_sending.store(true, Ordering::Relaxed);
    assert!(!client.is_closed(), "90s USB soak session must remain open");
    assert!(
        worst_gap < Duration::from_millis(1000),
        "90s USB soak encountered stall >1000ms: worst_gap={worst_gap:?}"
    );
    assert!(
        total_frames >= 3_600,
        "90s USB soak delivered too few frames: {total_frames}"
    );
    assert!(
        total_idrs >= 20,
        "expected periodic IDR keyframes across 90s soak, got {total_idrs}"
    );

    let _ = client
        .send_control(&ControlMessage::Ping { ts_us: 9501 })
        .await;
    client.close();
    server.close();
    let total_sent = tokio::time::timeout(Duration::from_secs(5), srv_task)
        .await
        .expect("90s USB soak server task timeout")
        .expect("90s USB soak server task panicked");
    assert!(total_sent >= total_frames);
}

#[tokio::test]
#[ignore = "60-second L4 lossy WAN soak test; run with --ignored --nocapture"]
async fn soak_lossy_wan_jitter_60s() {
    tls::install_crypto_provider();

    const SOAK_DURATION: Duration = Duration::from_secs(60);
    const REPORT_INTERVAL: Duration = Duration::from_secs(10);
    const FRAME_INTERVAL: Duration = Duration::from_micros(16_667); // 60 fps
    const IDR_INTERVAL_FRAMES: u32 = 90; // 1.5s GOP
    const IDR_BYTES: usize = 24_000;
    const PFRAME_BYTES: usize = 6_000; // ~3.0 Mbps over 5%-loss 120ms-RTT WAN

    let templates = Arc::new(FrameIntegrityTemplates::new(0x50A4_0060_BEEF));
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let server_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    // Bidirectional UDP chaos proxy: ~5% packet loss + 40..=80ms one-way jitter (~80..160ms RTT).
    let chaos_proxy = UdpChaosProxy::start(server_addr, 5, 40, 80, 0x5EED_CAFE_1234_5678).await;
    let proxy_addr = chaos_proxy.front_addr();

    let stop_sending = Arc::new(AtomicBool::new(false));
    let stop_sending_srv = Arc::clone(&stop_sending);
    let templates_srv = Arc::clone(&templates);
    let srv_ref = Arc::clone(&server);

    let srv_task = tokio::spawn(async move {
        let sess = srv_ref
            .accept()
            .await
            .expect("accept 60s lossy WAN soak session");
        let hello = tokio::time::timeout(Duration::from_secs(10), sess.recv_control())
            .await
            .expect("60s WAN soak server recv Hello timeout")
            .expect("60s WAN soak server recv Hello");
        assert!(matches!(hello, ControlMessage::Hello { .. }));
        sess.send_control(&make_hello_ack())
            .await
            .expect("60s WAN soak server send HelloAck");

        let start = Instant::now();
        let mut next_tick = start;
        let mut gop_id = 1u32;
        let mut frame_in_gop = 0u32;
        let mut total_sent = 0u64;
        let mut idrs_sent = 0u64;
        let mut force_idr = true;

        while start.elapsed() < SOAK_DURATION && !stop_sending_srv.load(Ordering::Relaxed) {
            let now = Instant::now();
            if next_tick > now {
                tokio::time::sleep(next_tick - now).await;
            } else if now.duration_since(next_tick) > Duration::from_millis(80) {
                next_tick = now;
            }
            next_tick += FRAME_INTERVAL;

            let is_idr = force_idr || frame_in_gop >= IDR_INTERVAL_FRAMES;
            if is_idr && total_sent > 0 {
                gop_id = gop_id.wrapping_add(1);
                frame_in_gop = 0;
            }
            force_idr = false;

            let is_disposable = !is_idr && frame_in_gop.is_multiple_of(3);
            let flags = if is_idr {
                VIDEO_FLAG_KEYFRAME
            } else if is_disposable {
                VIDEO_FLAG_DISPOSABLE
            } else {
                0
            };

            let header = VideoFrameHeader {
                gop_id,
                frame_id: frame_in_gop,
                pts_us: start.elapsed().as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags,
            };
            let len = if is_idr { IDR_BYTES } else { PFRAME_BYTES };
            let payload = templates_srv.build(&header, len);

            let needs_idr = sess
                .send_video_frame(header, payload)
                .await
                .expect("60s lossy WAN send_video_frame must not disconnect");
            if is_idr {
                idrs_sent += 1;
            }
            if needs_idr && frame_in_gop >= 10 {
                force_idr = true;
            }

            frame_in_gop = frame_in_gop.wrapping_add(1);
            total_sent += 1;
        }

        sess.send_control(&ControlMessage::Pong {
            ts_us: total_sent,
            rtt_us: sess.rtt().as_micros().min(u32::MAX as u128) as u32,
            fps: 60,
            bitrate_kbps: 5_000,
        })
        .await
        .expect("send 60s WAN soak completion marker");

        let _ = tokio::time::timeout(Duration::from_secs(5), sess.recv_control()).await;
        (total_sent, idrs_sent)
    });

    let (client, connected_addr, observed_fp) =
        connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(10))
            .await
            .expect("QUIC connect through 5%-loss 40-80ms-jitter UDP proxy must succeed");
    assert_eq!(connected_addr, proxy_addr);
    assert_eq!(observed_fp, fp);

    client
        .send_control(&make_hello("wan-soak-60s", "VelaWanSoakClient", None))
        .await
        .expect("60s WAN soak send Hello");
    let ack = tokio::time::timeout(Duration::from_secs(10), client.recv_control())
        .await
        .expect("60s WAN soak HelloAck timeout")
        .expect("60s WAN soak HelloAck recv");
    assert!(matches!(ack, ControlMessage::HelloAck { .. }));

    let soak_start = Instant::now();
    let mut last_report_at = soak_start;
    let mut last_frame_at: Option<Instant> = None;
    let mut last_frame_elapsed = Duration::ZERO;
    let mut worst_gap = Duration::ZERO;
    let mut total_frames = 0u64;
    let mut total_idrs = 0u64;
    let mut gops_seen = 0u64;
    let mut last_gop: Option<u32> = None;
    let mut last_frame_id: Option<u32> = None;

    let done_ctrl = client.recv_control();
    tokio::pin!(done_ctrl);

    loop {
        tokio::select! {
            biased;
            ctrl_res = &mut done_ctrl => {
                let msg = ctrl_res.expect("60s WAN soak completion control must succeed");
                assert!(matches!(msg, ControlMessage::Pong { .. }));
                break;
            }
            media_res = tokio::time::timeout(Duration::from_secs(10), client.recv_media()) => {
                let media = media_res
                    .expect("60s lossy WAN soak deadlocked (>10s without receiving any video frame)")
                    .expect("60s lossy WAN soak must not disconnect unexpectedly");
                let ReceivedMedia::Video { header, payload } = media else {
                    continue;
                };
                let now = Instant::now();
                if let Some(prev) = last_frame_at {
                    worst_gap = worst_gap.max(now.duration_since(prev));
                }
                last_frame_at = Some(now);
                last_frame_elapsed = now.duration_since(soak_start);

                assert!(
                    templates.verify(&header, &payload),
                    "60s lossy WAN data corruption at gop={} frame={}",
                    header.gop_id,
                    header.frame_id
                );

                match last_gop {
                    None => {
                        gops_seen = 1;
                    }
                    Some(prev_gop) => {
                        assert!(
                            header.gop_id >= prev_gop,
                            "GOP fencing violation: obsolete GOP {} arrived after GOP {}",
                            header.gop_id,
                            prev_gop
                        );
                        if header.gop_id > prev_gop {
                            gops_seen += 1;
                        } else if let Some(prev_fid) = last_frame_id {
                            assert!(
                                header.frame_id > prev_fid,
                                "non-monotonic frame_id {} after {} in GOP {}",
                                header.frame_id,
                                prev_fid,
                                header.gop_id
                            );
                        }
                    }
                }
                last_gop = Some(header.gop_id);
                last_frame_id = Some(header.frame_id);

                if header.is_keyframe() {
                    total_idrs += 1;
                }
                total_frames += 1;

                if now.duration_since(last_report_at) >= REPORT_INTERVAL {
                    let (fwd, drop_cnt) = chaos_proxy.stats();
                    let loss_pct = if fwd + drop_cnt > 0 {
                        (drop_cnt as f64 * 100.0) / (fwd + drop_cnt) as f64
                    } else {
                        0.0
                    };
                    println!(
                        "[soak-wan-60s t={:.1}s] frames={total_frames} idrs={total_idrs} gops={gops_seen} udp_fwd={fwd} udp_drop={drop_cnt} ({loss_pct:.2}%) worst_gap={:.1}ms rtt={:.1}ms",
                        last_frame_elapsed.as_secs_f64(),
                        worst_gap.as_secs_f64() * 1000.0,
                        client.rtt().as_secs_f64() * 1000.0,
                    );
                    last_report_at = now;
                }
            }
        }
    }

    let (fwd, drop_cnt) = chaos_proxy.stats();
    let total_udp = fwd + drop_cnt;
    let loss_pct = if total_udp > 0 {
        (drop_cnt as f64 * 100.0) / total_udp as f64
    } else {
        0.0
    };
    let (lost_pkts, sent_pkts, cong_events) = client.connection_stats_snapshot();
    println!(
        "[soak-wan-60s SUMMARY] frames={total_frames} idrs={total_idrs} gops={gops_seen} last_frame_t={last_frame_elapsed:.1?} worst_gap={:.1}ms udp_drop={drop_cnt}/{total_udp} ({loss_pct:.2}%) quic_lost={lost_pkts}/{sent_pkts} cong={cong_events}",
        worst_gap.as_secs_f64() * 1000.0,
    );

    stop_sending.store(true, Ordering::Relaxed);
    assert!(!client.is_closed(), "60s WAN soak session must remain open");
    assert!(
        total_frames >= 1_000,
        "expected sustained video delivery across 60s lossy WAN, got {total_frames}"
    );
    assert!(
        gops_seen >= 15 && total_idrs >= 15,
        "expected smooth periodic IDR recovery across GOPs (gops={gops_seen}, idrs={total_idrs})"
    );
    assert!(
        last_frame_elapsed >= Duration::from_secs(50),
        "stream must keep recovering smoothly through end of 60s soak (last frame at {last_frame_elapsed:?})"
    );
    assert!(
        drop_cnt > 0 && (2.0..=10.0).contains(&loss_pct),
        "expected ~5% empirical UDP loss from chaos proxy, observed {loss_pct:.2}% ({drop_cnt}/{total_udp})"
    );

    let _ = client
        .send_control(&ControlMessage::Ping { ts_us: 9601 })
        .await;
    client.close();
    server.close();
    let (total_sent, idrs_sent) = tokio::time::timeout(Duration::from_secs(5), srv_task)
        .await
        .expect("60s WAN soak server task timeout")
        .expect("60s WAN soak server task panicked");
    assert!(total_sent >= total_frames && idrs_sent >= total_idrs);
    chaos_proxy.close().await;
}
