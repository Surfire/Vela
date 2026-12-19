//! USB-C wired bridge framing QUIC UDP datagrams over localhost TCP (`adb reverse tcp:47891`).
//!
//! Wire framing on the loopback TCP tunnel:
//! - Each QUIC UDP datagram is prefixed with a 2-byte big-endian length (`u16`).
//! - Packets must satisfy `1 <= len <= MAX_USB_BRIDGE_PACKET_BYTES` (2048B, comfortably above
//!   RFC 9000 QUIC 1200B UDP datagrams cleanly over `adb forward`).
//! - `TCP_NODELAY` is enabled on both ends so small ACKs and 24-byte `FastInputPacket` frames
//!   are never delayed by Nagle's algorithm.
//! - `UsbBridgeClient` notifies the attached QUIC session immediately on TCP EOF (cable unplug)
//!   so reconnect/failover triggers in milliseconds instead of waiting for QUIC's 20s idle timeout.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use socket2::{Domain, Protocol, SockRef, Socket, TcpKeepalive, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Notify, watch};

/// Default loopback TCP port forwarded over USB-C via `adb reverse tcp:47891 tcp:47891`.
pub const DEFAULT_USB_BRIDGE_PORT: u16 = 47891;

/// Maximum QUIC UDP datagram payload accepted by the USB-C bridge.
pub const MAX_USB_BRIDGE_PACKET_BYTES: usize = 2048;

/// Tight TCP connect timeout on `127.0.0.1` (unplugged USB returns `ECONNREFUSED` in <1ms).
pub const USB_BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);

/// Socket send/receive buffer target (4 MiB) for loopback UDP and TCP sockets on the USB ADB
/// bridge so 45–50 Mbps / 120fps bursts do not overflow tiny OS defaults (~64 KiB on Windows).
pub const USB_BRIDGE_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// Bounded TCP write timeout so a stalled/half-open `adb reverse` tunnel tears down cleanly
/// instead of blocking `write_all` indefinitely until QUIC's 20s idle timeout.
pub const USB_BRIDGE_WRITE_TIMEOUT: Duration = Duration::from_secs(4);

/// TCP keepalive idle time on the loopback USB bridge tunnel.
const USB_BRIDGE_KEEPALIVE_TIME: Duration = Duration::from_secs(5);

/// TCP keepalive probe interval on the loopback USB bridge tunnel.
const USB_BRIDGE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);

fn set_socket_buffer_best_effort(
    set_fn: impl Fn(usize) -> std::io::Result<()>,
    target_bytes: usize,
) {
    for size in [target_bytes, 1024 * 1024, 512 * 1024] {
        if size <= target_bytes && set_fn(size).is_ok() {
            break;
        }
    }
}

fn configure_bridge_udp_socket(udp: &UdpSocket) {
    let sock = SockRef::from(udp);
    set_socket_buffer_best_effort(
        |sz| sock.set_recv_buffer_size(sz),
        USB_BRIDGE_SOCKET_BUFFER_BYTES,
    );
    set_socket_buffer_best_effort(
        |sz| sock.set_send_buffer_size(sz),
        USB_BRIDGE_SOCKET_BUFFER_BYTES,
    );
}

fn configure_bridge_tcp_stream(tcp: &TcpStream) {
    let _ = tcp.set_nodelay(true);
    let sock = SockRef::from(tcp);
    set_socket_buffer_best_effort(
        |sz| sock.set_recv_buffer_size(sz),
        USB_BRIDGE_SOCKET_BUFFER_BYTES,
    );
    set_socket_buffer_best_effort(
        |sz| sock.set_send_buffer_size(sz),
        USB_BRIDGE_SOCKET_BUFFER_BYTES,
    );
    // Only set `.with_time` + `.with_interval` (omit `.with_retries` which is unavailable on
    // Windows MSVC in `socket2`) so this compiles cleanly on macOS, Linux/Android, and Windows.
    let keepalive = TcpKeepalive::new()
        .with_time(USB_BRIDGE_KEEPALIVE_TIME)
        .with_interval(USB_BRIDGE_KEEPALIVE_INTERVAL);
    let _ = sock.set_tcp_keepalive(&keepalive);
}

fn normalize_local_udp_target(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        _ => addr,
    }
}

fn bind_reusable_loopback_listener(tcp_port: u16) -> Result<std::net::TcpListener, std::io::Error> {
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], tcp_port));
    const RETRY_DELAYS_MS: [u64; 4] = [10, 20, 40, 80];
    let mut attempt = 0usize;
    loop {
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        let _ = sock.set_reuse_address(true);
        let _ = sock.set_nonblocking(true);
        match sock.bind(&bind_addr.into()) {
            Ok(()) => {
                sock.listen(128)?;
                return Ok(sock.into());
            }
            Err(e)
                if attempt < RETRY_DELAYS_MS.len()
                    && matches!(
                        e.kind(),
                        ErrorKind::AddrInUse | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[attempt]));
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

fn normalize_peer_addr(addr: SocketAddr) -> SocketAddr {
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

/// Tracks live local UDP source addresses owned by active `UsbBridgeServer` TCP->UDP connections.
/// Used by server-side health diagnostics to confirm real USB bridge provenance instead of
/// trusting `peer_addr.is_loopback()`.
#[derive(Clone, Debug, Default)]
pub struct UsbBridgePeerTracker {
    active_udp_peers: Arc<std::sync::Mutex<HashSet<SocketAddr>>>,
}

impl UsbBridgePeerTracker {
    pub fn contains(&self, peer_addr: SocketAddr) -> bool {
        let norm = normalize_peer_addr(peer_addr);
        self.active_udp_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&norm)
    }

    fn insert(&self, local_udp_addr: SocketAddr) -> ActiveBridgePeerGuard {
        let norm = normalize_peer_addr(local_udp_addr);
        self.active_udp_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(norm);
        ActiveBridgePeerGuard {
            tracker: self.clone(),
            addr: norm,
        }
    }
}

struct ActiveBridgePeerGuard {
    tracker: UsbBridgePeerTracker,
    addr: SocketAddr,
}

impl Drop for ActiveBridgePeerGuard {
    fn drop(&mut self) {
        self.tracker
            .active_udp_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.addr);
    }
}

/// Host-side loopback TCP -> local UDP proxy for USB-C wired QUIC connections.
pub struct UsbBridgeServer {
    port: u16,
    peer_tracker: UsbBridgePeerTracker,
    shutdown: Arc<Notify>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl UsbBridgeServer {
    /// Binds `127.0.0.1:{tcp_port}` (pass `0` for an ephemeral port in tests) with `SO_REUSEADDR`
    /// and transient bind retry, forwarding length-prefixed UDP datagrams bidirectionally to
    /// `target_udp_addr`.
    ///
    /// Must be called from within a Tokio runtime context.
    pub fn bind(tcp_port: u16, target_udp_addr: SocketAddr) -> Result<Self, std::io::Error> {
        let std_listener = bind_reusable_loopback_listener(tcp_port)?;
        let port = std_listener.local_addr()?.port();
        let listener = TcpListener::from_std(std_listener)?;
        let target = normalize_local_udp_target(target_udp_addr);
        let peer_tracker = UsbBridgePeerTracker::default();
        let peer_tracker_loop = peer_tracker.clone();
        let shutdown = Arc::new(Notify::new());
        let shutdown_loop = shutdown.clone();

        let accept_task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = shutdown_loop.notified() => break,
                    res = listener.accept() => res,
                };
                match accepted {
                    Ok((tcp, _peer)) => {
                        let conn_shutdown = shutdown_loop.clone();
                        let conn_tracker = peer_tracker_loop.clone();
                        tokio::spawn(async move {
                            let _ = run_server_bridge_conn_tracked(
                                tcp,
                                target,
                                conn_shutdown,
                                USB_BRIDGE_WRITE_TIMEOUT,
                                Some(conn_tracker),
                            )
                            .await;
                        });
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::WouldBlock
                                | ErrorKind::Interrupted
                                | ErrorKind::ConnectionAborted
                                | ErrorKind::ConnectionReset
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => {
                        // Brief backoff on transient descriptor exhaustion (EMFILE/ENFILE) instead
                        // of permanently killing the USB bridge accept loop.
                        tokio::select! {
                            _ = shutdown_loop.notified() => break,
                            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                        }
                    }
                }
            }
        });

        Ok(Self {
            port,
            peer_tracker,
            shutdown,
            accept_task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns a cloneable tracker recording local UDP source sockets owned by live bridge tunnels.
    pub fn peer_tracker(&self) -> UsbBridgePeerTracker {
        self.peer_tracker.clone()
    }

    /// Returns `true` iff `peer_addr` is currently owned by an active USB bridge tunnel.
    pub fn is_active_bridge_peer(&self, peer_addr: SocketAddr) -> bool {
        self.peer_tracker.contains(peer_addr)
    }

    pub fn close(&self) {
        self.shutdown.notify_waiters();
        self.accept_task.abort();
    }
}

impl Drop for UsbBridgeServer {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
async fn run_server_bridge_conn(
    tcp: TcpStream,
    target_udp: SocketAddr,
    shutdown: Arc<Notify>,
    write_timeout: Duration,
) -> Result<(), std::io::Error> {
    run_server_bridge_conn_tracked(tcp, target_udp, shutdown, write_timeout, None).await
}

async fn run_server_bridge_conn_tracked(
    tcp: TcpStream,
    target_udp: SocketAddr,
    shutdown: Arc<Notify>,
    write_timeout: Duration,
    peer_tracker: Option<UsbBridgePeerTracker>,
) -> Result<(), std::io::Error> {
    configure_bridge_tcp_stream(&tcp);
    let (udp, _resolved_target) = if target_udp.is_ipv6() {
        let v6_local = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0);
        match UdpSocket::bind(v6_local).await {
            Ok(sock) if sock.connect(target_udp).await.is_ok() => (Arc::new(sock), target_udp),
            Ok(_) | Err(_) if target_udp.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST) => {
                // Fall back to IPv4 loopback when IPv6 loopback is unavailable but the server is
                // bound dual-stack on `[::]:port`.
                let v4_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), target_udp.port());
                let sock =
                    UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
                sock.connect(v4_target).await?;
                (Arc::new(sock), v4_target)
            }
            Err(e) => return Err(e),
            Ok(sock) => {
                sock.connect(target_udp).await?;
                (Arc::new(sock), target_udp)
            }
        }
    } else {
        let sock = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
        sock.connect(target_udp).await?;
        (Arc::new(sock), target_udp)
    };
    configure_bridge_udp_socket(&udp);
    // Register the bridge's local ephemeral UDP socket strictly BEFORE reading/forwarding any
    // bytes from TCP so `VelaServer::accept()` can prove bridge provenance with zero race.
    let _peer_guard = match (&peer_tracker, udp.local_addr()) {
        (Some(tracker), Ok(local_udp)) => Some(tracker.insert(local_udp)),
        _ => None,
    };

    let (tcp_r, mut tcp_w) = tcp.into_split();
    let mut tcp_r = BufReader::with_capacity(64 * 1024, tcp_r);
    let udp_send = udp.clone();
    let udp_recv = udp;

    let tcp_to_udp = async move {
        let mut len_buf = [0u8; 2];
        let mut pkt_buf = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
        loop {
            if tcp_r.read_exact(&mut len_buf).await.is_err() {
                break;
            }
            let len = u16::from_be_bytes(len_buf) as usize;
            if len == 0 || len > MAX_USB_BRIDGE_PACKET_BYTES {
                break;
            }
            if tcp_r.read_exact(&mut pkt_buf[..len]).await.is_err() {
                break;
            }
            if udp_send.send(&pkt_buf[..len]).await.is_err() {
                break;
            }
        }
    };

    let udp_to_tcp = async move {
        let mut pkt = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
        let mut batch = Vec::with_capacity(32 * 1024);
        loop {
            batch.clear();
            let Ok(n) = udp_recv.recv(&mut pkt).await else {
                break;
            };
            if n > 0 && n <= MAX_USB_BRIDGE_PACKET_BYTES {
                batch.extend_from_slice(&(n as u16).to_be_bytes());
                batch.extend_from_slice(&pkt[..n]);
            }
            // Drain any immediately queued UDP datagrams into one TCP write to slash adb syscalls.
            while batch.len() + 2 + MAX_USB_BRIDGE_PACKET_BYTES <= 32 * 1024 {
                match udp_recv.try_recv(&mut pkt) {
                    Ok(m) if m > 0 && m <= MAX_USB_BRIDGE_PACKET_BYTES => {
                        batch.extend_from_slice(&(m as u16).to_be_bytes());
                        batch.extend_from_slice(&pkt[..m]);
                    }
                    _ => break,
                }
            }
            if !batch.is_empty()
                && !matches!(
                    tokio::time::timeout(write_timeout, tcp_w.write_all(&batch)).await,
                    Ok(Ok(()))
                )
            {
                break;
            }
        }
    };

    tokio::select! {
        _ = shutdown.notified() => {}
        _ = tcp_to_udp => {}
        _ = udp_to_tcp => {}
    }
    Ok(())
}

/// Client-side local UDP <-> loopback TCP bridge for USB-C wired QUIC connections.
/// Dropping this handle cleanly terminates the bridge and closes the underlying TCP tunnel.
pub struct UsbBridgeClient {
    local_udp_addr: SocketAddr,
    shutdown: Arc<Notify>,
    eof_reached: Arc<AtomicBool>,
    eof_notify: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl UsbBridgeClient {
    /// Connects to `127.0.0.1:DEFAULT_USB_BRIDGE_PORT` with a tight 150ms timeout.
    pub async fn connect_default() -> Result<(SocketAddr, Self), std::io::Error> {
        Self::connect(DEFAULT_USB_BRIDGE_PORT).await
    }

    /// Connects to `127.0.0.1:{bridge_port}` with a tight 150ms timeout, binds an ephemeral
    /// local UDP socket, and starts bridging datagrams so `quinn` can dial `local_udp_addr`.
    pub async fn connect(bridge_port: u16) -> Result<(SocketAddr, Self), std::io::Error> {
        Self::connect_with_write_timeout(bridge_port, USB_BRIDGE_WRITE_TIMEOUT).await
    }

    async fn connect_with_write_timeout(
        bridge_port: u16,
        write_timeout: Duration,
    ) -> Result<(SocketAddr, Self), std::io::Error> {
        let target = SocketAddr::from(([127, 0, 0, 1], bridge_port));
        let tcp = tokio::time::timeout(USB_BRIDGE_CONNECT_TIMEOUT, TcpStream::connect(target))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "USB bridge TCP connect timed out",
                )
            })??;
        configure_bridge_tcp_stream(&tcp);

        let udp = Arc::new(UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?);
        configure_bridge_udp_socket(&udp);
        let local_udp_addr = udp.local_addr()?;

        let shutdown = Arc::new(Notify::new());
        let shutdown_task = shutdown.clone();
        let eof_reached = Arc::new(AtomicBool::new(false));
        let eof_reached_task = eof_reached.clone();
        let eof_notify = Arc::new(Notify::new());
        let eof_notify_task = eof_notify.clone();
        let (peer_tx, peer_rx) = watch::channel::<Option<SocketAddr>>(None);

        let task = tokio::spawn(async move {
            let (tcp_r, mut tcp_w) = tcp.into_split();
            let mut tcp_r = BufReader::with_capacity(64 * 1024, tcp_r);
            let udp_recv = udp.clone();
            let udp_send = udp;

            let udp_to_tcp = async move {
                let mut pkt = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
                let mut batch = Vec::with_capacity(32 * 1024);
                loop {
                    batch.clear();
                    let Ok((n, src)) = udp_recv.recv_from(&mut pkt).await else {
                        break;
                    };
                    if n > 0 && n <= MAX_USB_BRIDGE_PACKET_BYTES {
                        peer_tx.send_if_modified(|p| {
                            if *p != Some(src) {
                                *p = Some(src);
                                true
                            } else {
                                false
                            }
                        });
                        batch.extend_from_slice(&(n as u16).to_be_bytes());
                        batch.extend_from_slice(&pkt[..n]);
                    }
                    while batch.len() + 2 + MAX_USB_BRIDGE_PACKET_BYTES <= 32 * 1024 {
                        match udp_recv.try_recv_from(&mut pkt) {
                            Ok((m, _)) if m > 0 && m <= MAX_USB_BRIDGE_PACKET_BYTES => {
                                batch.extend_from_slice(&(m as u16).to_be_bytes());
                                batch.extend_from_slice(&pkt[..m]);
                            }
                            _ => break,
                        }
                    }
                    if !batch.is_empty()
                        && !matches!(
                            tokio::time::timeout(write_timeout, tcp_w.write_all(&batch)).await,
                            Ok(Ok(()))
                        )
                    {
                        break;
                    }
                }
            };

            let tcp_to_udp = async move {
                let mut len_buf = [0u8; 2];
                let mut pkt_buf = [0u8; MAX_USB_BRIDGE_PACKET_BYTES];
                loop {
                    if tcp_r.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = u16::from_be_bytes(len_buf) as usize;
                    if len == 0 || len > MAX_USB_BRIDGE_PACKET_BYTES {
                        break;
                    }
                    if tcp_r.read_exact(&mut pkt_buf[..len]).await.is_err() {
                        break;
                    }
                    let maybe_dst = *peer_rx.borrow();
                    if let Some(dst) = maybe_dst
                        && udp_send.send_to(&pkt_buf[..len], dst).await.is_err()
                    {
                        break;
                    }
                }
            };

            let unexpected_eof = tokio::select! {
                _ = shutdown_task.notified() => false,
                _ = udp_to_tcp => true,
                _ = tcp_to_udp => true,
            };
            if unexpected_eof {
                eof_reached_task.store(true, Ordering::Release);
                eof_notify_task.notify_waiters();
            }
        });

        Ok((
            local_udp_addr,
            Self {
                local_udp_addr,
                shutdown,
                eof_reached,
                eof_notify,
                task,
            },
        ))
    }

    pub fn local_udp_addr(&self) -> SocketAddr {
        self.local_udp_addr
    }

    /// Returns a `Notify` that fires immediately if the underlying loopback TCP tunnel hits EOF
    /// or breaks (e.g. USB-C cable unplugged) so QUIC closes immediately instead of hanging 20s.
    pub fn eof_notify(&self) -> Arc<Notify> {
        self.eof_notify.clone()
    }

    pub fn is_eof(&self) -> bool {
        self.eof_reached.load(Ordering::Acquire)
    }
}

impl Drop for UsbBridgeClient {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn usb_bridge_client_notifies_immediately_on_tcp_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let accept_and_drop = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
            drop(tcp);
        });

        let (_udp_addr, client) = UsbBridgeClient::connect(port).await.unwrap();
        let notify = client.eof_notify();
        if !client.is_eof() {
            tokio::time::timeout(Duration::from_millis(500), notify.notified())
                .await
                .expect("UsbBridgeClient must signal EOF immediately when TCP peer drops");
        }
        assert!(client.is_eof());
        accept_and_drop.await.unwrap();
    }

    #[tokio::test]
    async fn usb_bridge_server_binds_with_reuseaddr_and_rebinds_cleanly() {
        let dummy_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_addr = dummy_udp.local_addr().unwrap();

        let srv1 = UsbBridgeServer::bind(0, udp_addr).unwrap();
        let port = srv1.port();
        assert_ne!(port, 0);
        drop(srv1);
        tokio::task::yield_now().await;

        // Immediately rebinding the same port must succeed cleanly with SO_REUSEADDR + retry.
        let srv2 = UsbBridgeServer::bind(port, udp_addr).unwrap();
        assert_eq!(srv2.port(), port);
        srv2.close();
    }

    #[tokio::test]
    async fn usb_bridge_socket_helpers_configure_nodelay_keepalive_and_buffers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move { listener.accept().await.unwrap().0 });
        let client_tcp = TcpStream::connect(addr).await.unwrap();
        let _server_tcp = accept_task.await.unwrap();

        configure_bridge_tcp_stream(&client_tcp);
        assert!(client_tcp.nodelay().unwrap());
        let tcp_ref = SockRef::from(&client_tcp);
        assert!(tcp_ref.keepalive().unwrap());
        assert!(tcp_ref.recv_buffer_size().unwrap() >= 64 * 1024);
        assert!(tcp_ref.send_buffer_size().unwrap() >= 64 * 1024);

        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        configure_bridge_udp_socket(&udp);
        let udp_ref = SockRef::from(&udp);
        assert!(udp_ref.recv_buffer_size().unwrap() >= 64 * 1024);
        assert!(udp_ref.send_buffer_size().unwrap() >= 64 * 1024);
    }

    fn bind_small_recvbuf_listener() -> TcpListener {
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        let _ = sock.set_reuse_address(true);
        let _ = sock.set_recv_buffer_size(4096);
        let _ = sock.set_nonblocking(true);
        sock.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .unwrap();
        sock.listen(16).unwrap();
        let std_listener: std::net::TcpListener = sock.into();
        TcpListener::from_std(std_listener).unwrap()
    }

    #[tokio::test]
    async fn usb_bridge_client_write_timeout_tears_down_stalled_tunnel_and_signals_eof() {
        let listener = bind_small_recvbuf_listener();
        let port = listener.local_addr().unwrap().port();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        // Accept TCP and hold it open without reading any bytes so the kernel TCP window fills.
        let stalled_peer = tokio::spawn(async move {
            let (peer_tcp, _) = listener.accept().await.unwrap();
            let _ = SockRef::from(&peer_tcp).set_recv_buffer_size(4096);
            let _ = release_rx.await;
            drop(peer_tcp);
        });

        let write_timeout = Duration::from_millis(80);
        let (local_udp_addr, client) =
            UsbBridgeClient::connect_with_write_timeout(port, write_timeout)
                .await
                .unwrap();
        let eof_notify = client.eof_notify();
        let eof_fut = eof_notify.notified();
        tokio::pin!(eof_fut);
        eof_fut.as_mut().enable();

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

        let started = std::time::Instant::now();
        if !client.is_eof() {
            tokio::time::timeout(Duration::from_secs(2), &mut eof_fut)
                .await
                .expect("UsbBridgeClient must signal EOF cleanly when TCP write times out");
        }
        let elapsed = started.elapsed();

        assert!(client.is_eof());
        assert!(
            elapsed >= Duration::from_millis(65),
            "expected EOF via configured ~80ms write timeout, fired too early in {elapsed:?}"
        );

        feeder.abort();
        let _ = release_tx.send(());
        stalled_peer.await.unwrap();
    }

    #[tokio::test]
    async fn usb_bridge_server_write_timeout_tears_down_stalled_tunnel() {
        let target_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target_udp_addr = target_udp.local_addr().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = listener.local_addr().unwrap();

        let shutdown = Arc::new(Notify::new());
        let shutdown_srv = shutdown.clone();
        let write_timeout = Duration::from_millis(80);
        let server_task = tokio::spawn(async move {
            let (server_tcp, _) = listener.accept().await.unwrap();
            run_server_bridge_conn(server_tcp, target_udp_addr, shutdown_srv, write_timeout).await
        });

        // Connect a TCP peer with a tiny receive buffer set before SYN, send one frame to learn
        // the bridge's ephemeral UDP port, then stop reading so `tcp_w.write_all` blocks.
        let client_sock = tokio::net::TcpSocket::new_v4().unwrap();
        let _ = SockRef::from(&client_sock).set_recv_buffer_size(4096);
        let mut client_tcp = client_sock.connect(tcp_addr).await.unwrap();
        let _ = SockRef::from(&client_tcp).set_recv_buffer_size(4096);

        client_tcp.write_all(&[0, 4, 1, 2, 3, 4]).await.unwrap();
        let mut probe = [0u8; 16];
        let (n, bridge_udp_addr) =
            tokio::time::timeout(Duration::from_secs(1), target_udp.recv_from(&mut probe))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(&probe[..n], &[1, 2, 3, 4]);

        let feeder = tokio::spawn(async move {
            let payload = [0x5Au8; 1200];
            let mut sent = 0u64;
            loop {
                if target_udp.send_to(&payload, bridge_udp_addr).await.is_err() {
                    break;
                }
                sent += 1;
                if sent.is_multiple_of(32) {
                    tokio::task::yield_now().await;
                }
            }
        });

        let started = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .expect("run_server_bridge_conn must exit cleanly on TCP write timeout")
            .unwrap()
            .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(65),
            "expected server exit via configured ~80ms write timeout, exited in {elapsed:?}"
        );

        feeder.abort();
        drop(client_tcp);
        shutdown.notify_waiters();
    }

    #[tokio::test]
    async fn usb_bridge_server_forwards_ipv6_unspecified_target_cleanly() {
        // Bind a dual-stack `[::]:0` UDP socket (if IPv6 is enabled on this host) and verify
        // `UsbBridgeServer::bind(0, "[::]:port")` roundtrips datagrams cleanly.
        let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) else {
            return;
        };
        if sock.set_only_v6(false).is_err() {
            return;
        }
        let bind_v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
        if sock.bind(&bind_v6.into()).is_err() {
            return;
        }
        let _ = sock.set_nonblocking(true);
        let std_udp: std::net::UdpSocket = sock.into();
        let server_udp = UdpSocket::from_std(std_udp).unwrap();
        let unspecified_v6 = server_udp.local_addr().unwrap();
        assert!(unspecified_v6.is_ipv6() && unspecified_v6.ip().is_unspecified());

        let srv = UsbBridgeServer::bind(0, unspecified_v6).unwrap();
        let (local_udp_addr, _cli) = UsbBridgeClient::connect(srv.port()).await.unwrap();

        let client_sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sender
            .send_to(b"vela-usb-v6", local_udp_addr)
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let (n, peer) =
            tokio::time::timeout(Duration::from_secs(2), server_udp.recv_from(&mut buf))
                .await
                .expect("dual-stack UDP server must receive forwarded USB datagram")
                .unwrap();
        assert_eq!(&buf[..n], b"vela-usb-v6");

        server_udp.send_to(b"vela-usb-ack", peer).await.unwrap();
        let (rn, _) =
            tokio::time::timeout(Duration::from_secs(2), client_sender.recv_from(&mut buf))
                .await
                .expect("client must receive USB reply from dual-stack server")
                .unwrap();
        assert_eq!(&buf[..rn], b"vela-usb-ack");
        srv.close();
    }
}
