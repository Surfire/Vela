//! USB-C wired bridge framing QUIC UDP datagrams over localhost TCP (`adb reverse tcp:47891`).
//!
//! Wire framing on the loopback TCP tunnel:
//! - Each QUIC UDP datagram is prefixed with a 2-byte big-endian length (`u16`).
//! - Packets must satisfy `1 <= len <= MAX_USB_BRIDGE_PACKET_BYTES` (2048B, comfortably above
//!   `SAFE_QUIC_MAX_UDP_PAYLOAD = 1120`).
//! - `TCP_NODELAY` is enabled on both ends so small ACKs and 24-byte `FastInputPacket` frames
//!   are never delayed by Nagle's algorithm.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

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

/// Host-side loopback TCP -> local UDP proxy for USB-C wired QUIC connections.
pub struct UsbBridgeServer {
    port: u16,
    shutdown: Arc<Notify>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl UsbBridgeServer {
    /// Binds `127.0.0.1:{tcp_port}` (pass `0` for an ephemeral port in tests) and forwards
    /// length-prefixed UDP datagrams bidirectionally to `target_udp_addr`.
    ///
    /// Must be called from within a Tokio runtime context.
    pub fn bind(tcp_port: u16, target_udp_addr: SocketAddr) -> Result<Self, std::io::Error> {
        let std_listener =
            std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], tcp_port)))?;
        std_listener.set_nonblocking(true)?;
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
                let Ok((tcp, _peer)) = accepted else {
                    break;
                };
                let conn_shutdown = shutdown_loop.clone();
                tokio::spawn(async move {
                    let _ = run_server_bridge_conn(tcp, target, conn_shutdown).await;
                });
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

            tokio::select! {
                _ = shutdown_task.notified() => {}
                _ = udp_to_tcp => {}
                _ = tcp_to_udp => {}
            }
        });

        Ok((
            local_udp_addr,
            Self {
                local_udp_addr,
                shutdown,
                task,
            },
        ))
    }

    pub fn local_udp_addr(&self) -> SocketAddr {
        self.local_udp_addr
    }
}

impl Drop for UsbBridgeClient {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
        self.task.abort();
    }
}
