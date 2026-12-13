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

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Notify, watch};

/// Default loopback TCP port forwarded over USB-C via `adb reverse tcp:47891 tcp:47891`.
pub const DEFAULT_USB_BRIDGE_PORT: u16 = 47891;

/// Maximum QUIC UDP datagram payload accepted by the USB-C bridge.
pub const MAX_USB_BRIDGE_PACKET_BYTES: usize = 2048;

/// Tight TCP connect timeout on `127.0.0.1` (unplugged USB returns `ECONNREFUSED` in <1ms).
pub const USB_BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);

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

/// Host-side loopback TCP -> local UDP proxy for USB-C wired QUIC connections.
pub struct UsbBridgeServer {
    port: u16,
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
                        tokio::spawn(async move {
                            let _ = run_server_bridge_conn(tcp, target, conn_shutdown).await;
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
            shutdown,
            accept_task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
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

async fn run_server_bridge_conn(
    tcp: TcpStream,
    target_udp: SocketAddr,
    shutdown: Arc<Notify>,
) -> Result<(), std::io::Error> {
    let _ = tcp.set_nodelay(true);
    let local_bind: SocketAddr = if target_udp.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
    };
    let udp = Arc::new(UdpSocket::bind(local_bind).await?);
    udp.connect(target_udp).await?;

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
            if !batch.is_empty() && tcp_w.write_all(&batch).await.is_err() {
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
        let target = SocketAddr::from(([127, 0, 0, 1], bridge_port));
        let tcp = tokio::time::timeout(USB_BRIDGE_CONNECT_TIMEOUT, TcpStream::connect(target))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "USB bridge TCP connect timed out",
                )
            })??;
        let _ = tcp.set_nodelay(true);

        let udp = Arc::new(UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?);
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
                    if !batch.is_empty() && tcp_w.write_all(&batch).await.is_err() {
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
}
