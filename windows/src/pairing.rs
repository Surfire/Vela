//! Vela pairing QR JSON generation, LAN/Tailscale IPv4 selection, and pure-Rust SVG QR rendering.

use anyhow::{Context, Result};
use qrcode::{EcLevel, QrCode, render::svg};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

/// Classification of a local IPv4 address for pairing discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ipv4Kind {
    Lan,
    Tailscale,
    Other,
}

/// Candidate network interface IPv4 address for deterministic LAN/Tailscale selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceIpv4 {
    pub name: String,
    pub ip: Ipv4Addr,
    pub is_primary: bool,
}

/// Compact pairing JSON payload compatible with BOTH Vela v0.1 Android (`lan`, `ts`)
/// and v0.2 multi-IP/P2P clients (`ips`, `p2p`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPayload {
    pub v: u8,
    pub name: String,
    pub os: String,
    pub lan: String,
    pub ts: String,
    pub port: u16,
    pub fp: String,
    pub ips: Vec<String>,
    pub p2p: String,
    /// Optional one-time mutual-auth pairing token for trust-on-first-use registration.
    /// Omitted from serialized JSON when `None` to preserve v0.1-v0.3 QR compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_token: Option<String>,
}

impl PairingPayload {
    /// Builds a normalized pairing payload from host metadata and detected IPs.
    pub fn new(
        host_name: impl Into<String>,
        lan_ip: impl Into<String>,
        tailscale_ip: impl Into<String>,
        port: u16,
        fingerprint_hex: impl Into<String>,
        p2p_endpoint_id: impl Into<String>,
    ) -> Self {
        let lan = lan_ip.into().trim().to_string();
        let ts = tailscale_ip.into().trim().to_string();
        let mut ips = Vec::with_capacity(2);
        if !lan.is_empty() {
            ips.push(lan.clone());
        }
        if !ts.is_empty() && ts != lan {
            ips.push(ts.clone());
        }
        Self {
            v: 1,
            name: host_name.into().trim().to_string(),
            os: "windows".to_string(),
            lan,
            ts,
            port,
            fp: fingerprint_hex.into().trim().to_ascii_lowercase(),
            ips,
            p2p: p2p_endpoint_id.into().trim().to_string(),
            pairing_token: None,
        }
    }

    /// Attaches an optional mutual-auth pairing token (empty/whitespace tokens normalize to `None`).
    pub fn with_pairing_token(mut self, token: Option<String>) -> Self {
        self.pairing_token = token.and_then(|t| {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        self
    }

    /// Serializes to compact single-line JSON for QR encoding and clipboard sharing.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"v":1,"name":"","lan":"","ts":"","port":{},"fp":"","ips":[],"p2p":""}}"#,
                self.port
            )
        })
    }

    /// Renders a crisp, dark-on-light SVG QR code using the pure-Rust `qrcode` crate.
    pub fn to_qr_svg(&self) -> Result<String> {
        render_qr_svg(&self.to_json())
    }
}

/// Renders arbitrary pairing JSON into a scalable pure-SVG QR code with quiet zone.
pub fn render_qr_svg(payload: &str) -> Result<String> {
    let code =
        QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).context("QR encode")?;
    let svg_markup = code
        .render::<svg::Color<'_>>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(svg::Color("#1C1917"))
        .light_color(svg::Color("#FFFFFF"))
        .build();
    Ok(svg_markup)
}

/// Classifies an IPv4 address + interface name into `Lan`, `Tailscale`, or `Other`.
///
/// - Tailscale: RFC 6598 CGNAT `100.64.0.0/10` (`100.64.0.0` .. `100.127.255.255`)
/// - Rejects loopback (`127.0.0.0/8`), link-local (`169.254.0.0/16`), unspecified/broadcast/multicast,
///   and virtual/tunnel adapters (WSL, Hyper-V, Docker, Clash/mihomo TUN, VMware, VirtualBox) for LAN.
/// - Accepts RFC 1918 private LAN addresses (`10/8`, `172.16/12`, `192.168/16`) on physical interfaces.
pub fn classify_ipv4(ip: Ipv4Addr, iface_name: &str) -> Ipv4Kind {
    let [a, b, _, _] = ip.octets();

    if ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
    {
        return Ipv4Kind::Other;
    }

    // Tailscale CGNAT: 100.64.0.0/10
    if a == 100 && (64..=127).contains(&b) {
        return Ipv4Kind::Tailscale;
    }

    // Reject benchmark/fake-IP range commonly used by Clash/mihomo TUN (198.18.0.0/15)
    if a == 198 && (b == 18 || b == 19) {
        return Ipv4Kind::Other;
    }

    let lower = iface_name.to_ascii_lowercase();
    let ignored_tokens = [
        "loopback",
        "vethernet",
        "wsl",
        "hyper-v",
        "docker",
        "vmware",
        "virtualbox",
        "vbox",
        "tailscale",
        "zerotier",
        "clash",
        "mihomo",
        "wintun",
        "utun",
        "awdl",
        "llw",
        "bridge",
        "npcap",
    ];
    if ignored_tokens.iter().any(|tok| lower.contains(tok)) {
        return Ipv4Kind::Other;
    }

    let is_rfc1918 = (a == 192 && b == 168) || a == 10 || (a == 172 && (16..=31).contains(&b));
    if is_rfc1918 {
        return Ipv4Kind::Lan;
    }

    Ipv4Kind::Other
}

/// Deterministically selects `(primary_lan_ip, tailscale_ip)` from discovered interfaces.
pub fn select_primary_ips(candidates: &[InterfaceIpv4]) -> (String, String) {
    let mut lan: Vec<&InterfaceIpv4> = Vec::new();
    let mut ts: Vec<&InterfaceIpv4> = Vec::new();

    for cand in candidates {
        match classify_ipv4(cand.ip, &cand.name) {
            Ipv4Kind::Lan => lan.push(cand),
            Ipv4Kind::Tailscale => ts.push(cand),
            Ipv4Kind::Other => {}
        }
    }

    lan.sort_by_key(|c| {
        let lower = c.name.to_ascii_lowercase();
        let iface_rank: u8 =
            if lower.contains("ethernet") || lower.starts_with("eth") || c.name.contains("以太网")
            {
                0
            } else if lower.contains("wi-fi")
                || lower.contains("wifi")
                || lower.contains("wlan")
                || c.name.contains("无线")
            {
                1
            } else {
                2
            };
        (!c.is_primary, iface_rank, c.name.clone(), c.ip.octets())
    });

    ts.sort_by_key(|c| {
        let lower = c.name.to_ascii_lowercase();
        let is_ts_named = lower.contains("tailscale") || lower.starts_with("utun");
        (!is_ts_named, c.name.clone(), c.ip.octets())
    });

    (
        lan.first().map(|c| c.ip.to_string()).unwrap_or_default(),
        ts.first().map(|c| c.ip.to_string()).unwrap_or_default(),
    )
}

/// Returns the local machine hostname for pairing QR & mDNS discovery.
pub fn detect_host_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "Windows PC".to_string()
}

/// Detects live `(lan_ipv4, tailscale_ipv4)` on the current machine.
pub fn detect_local_ipv4s() -> (String, String) {
    #[cfg(windows)]
    {
        if let Some(adapters) = windows_enumerate_ipv4s() {
            let pair = select_primary_ips(&adapters);
            if !pair.0.is_empty() || !pair.1.is_empty() {
                return pair;
            }
        }
        (udp_probe_local_ipv4().unwrap_or_default(), String::new())
    }
    #[cfg(not(windows))]
    {
        (udp_probe_local_ipv4().unwrap_or_default(), String::new())
    }
}

fn udp_probe_local_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:53").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if classify_ipv4(v4, "") == Ipv4Kind::Lan => Some(v4.to_string()),
        _ => None,
    }
}

#[cfg(windows)]
fn windows_enumerate_ipv4s() -> Option<Vec<InterfaceIpv4>> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;

    let mut buf_len: u32 = 16 * 1024;
    let mut buf: Vec<u8> = vec![0u8; buf_len as usize];

    for _ in 0..3 {
        let rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET.0),
                flags,
                None,
                Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut buf_len,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(buf_len as usize, 0);
            continue;
        }
        if rc != ERROR_SUCCESS.0 {
            return None;
        }
        break;
    }

    let mut out = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        // IfOperStatusUp == 1
        if adapter.OperStatus.0 == 1 {
            let name = if !adapter.FriendlyName.is_null() {
                unsafe { adapter.FriendlyName.to_string() }.unwrap_or_default()
            } else {
                String::new()
            };
            let has_gateway = !adapter.FirstGatewayAddress.is_null();

            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let ua = unsafe { &*unicast };
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                    let sin = unsafe { &*(sa.cast::<SOCKADDR_IN>()) };
                    let raw = unsafe { sin.sin_addr.S_un.S_addr };
                    let ip = Ipv4Addr::from(u32::from_be(raw));
                    out.push(InterfaceIpv4 {
                        name: name.clone(),
                        ip,
                        is_primary: has_gateway,
                    });
                }
                unicast = ua.Next;
            }
        }
        cur = adapter.Next;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_lan_tailscale_and_ignored_interfaces() {
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(192, 168, 1, 42), "Ethernet"),
            Ipv4Kind::Lan
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(10, 0, 0, 5), "Wi-Fi"),
            Ipv4Kind::Lan
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(172, 20, 10, 4), "Wi-Fi"),
            Ipv4Kind::Lan
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(100, 64, 12, 99), "Tailscale"),
            Ipv4Kind::Tailscale
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(100, 127, 255, 1), "utun4"),
            Ipv4Kind::Tailscale
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(127, 0, 0, 1), "Loopback"),
            Ipv4Kind::Other
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(169, 254, 10, 1), "Ethernet"),
            Ipv4Kind::Other
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(172, 25, 0, 1), "vEthernet (WSL)"),
            Ipv4Kind::Other
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(198, 18, 0, 1), "Clash"),
            Ipv4Kind::Other
        );
    }

    #[test]
    fn selects_primary_ethernet_and_tailscale_ips() {
        let candidates = vec![
            InterfaceIpv4 {
                name: "vEthernet (WSL)".into(),
                ip: Ipv4Addr::new(172, 24, 16, 1),
                is_primary: false,
            },
            InterfaceIpv4 {
                name: "Wi-Fi".into(),
                ip: Ipv4Addr::new(192, 168, 1, 80),
                is_primary: true,
            },
            InterfaceIpv4 {
                name: "Ethernet".into(),
                ip: Ipv4Addr::new(192, 168, 1, 42),
                is_primary: true,
            },
            InterfaceIpv4 {
                name: "Tailscale".into(),
                ip: Ipv4Addr::new(100, 101, 2, 3),
                is_primary: false,
            },
        ];
        assert_eq!(
            select_primary_ips(&candidates),
            ("192.168.1.42".to_string(), "100.101.2.3".to_string())
        );
    }

    #[test]
    fn pairing_payload_json_and_svg_qr_are_valid() {
        let fp = "A".repeat(64);
        let payload = PairingPayload::new(
            "WIN-STUDIO",
            "192.168.1.42",
            "100.88.1.2",
            47890,
            fp,
            "node-xyz",
        );
        let json = payload.to_json();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["v"], 1);
        assert_eq!(parsed["name"], "WIN-STUDIO");
        assert_eq!(parsed["os"], "windows");
        assert_eq!(parsed["lan"], "192.168.1.42");
        assert_eq!(parsed["ts"], "100.88.1.2");
        assert_eq!(parsed["port"], 47890);
        assert_eq!(parsed["fp"], "a".repeat(64));
        assert_eq!(
            parsed["ips"],
            serde_json::json!(["192.168.1.42", "100.88.1.2"])
        );
        assert_eq!(parsed["p2p"], "node-xyz");
        assert!(parsed.get("pairing_token").is_none());

        let svg = payload.to_qr_svg().unwrap();
        assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"));
        assert!(svg.contains("<svg") && svg.contains("</svg>"));
    }

    #[test]
    fn pairing_payload_serializes_optional_pairing_token_only_when_non_empty() {
        let base = PairingPayload::new("WIN-STUDIO", "192.168.1.42", "", 47890, "b".repeat(64), "");
        let blank = base.clone().with_pairing_token(Some("   ".to_string()));
        assert_eq!(blank.pairing_token, None);
        assert!(!blank.to_json().contains("pairing_token"));

        let with_token = base.with_pairing_token(Some(" tok-mutual-auth-99 ".to_string()));
        assert_eq!(
            with_token.pairing_token.as_deref(),
            Some("tok-mutual-auth-99")
        );
        let json = with_token.to_json();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["pairing_token"], "tok-mutual-auth-99");

        let roundtrip: PairingPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, with_token);
        let svg = with_token.to_qr_svg().unwrap();
        assert!(svg.contains("<svg") && svg.contains("</svg>"));
    }
}
