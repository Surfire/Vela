//! Vela pairing QR JSON generation, LAN/Tailscale IPv4 selection, and pure-Rust SVG QR rendering.

use anyhow::{Context, Result};
use qrcode::{EcLevel, QrCode, render::svg};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, Ipv6Addr};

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

/// Candidate network interface IPv6 address for deterministic Global Unicast IPv6 selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceIpv6 {
    pub name: String,
    pub ip: Ipv6Addr,
    pub is_primary: bool,
    pub is_temporary: bool,
    pub is_deprecated_or_invalid: bool,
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

    /// Converts this Windows QR payload into the canonical [`vela_domain::PairingPayload`].
    pub fn to_domain(&self) -> vela_domain::PairingPayload {
        let mut ips = self.ips.clone();
        if ips.is_empty() {
            for candidate in [&self.lan, &self.ts] {
                let trimmed = candidate.trim();
                if !trimmed.is_empty() && !ips.iter().any(|existing| existing == trimmed) {
                    ips.push(trimmed.to_string());
                }
            }
        }
        vela_domain::PairingPayload {
            host: self.name.trim().to_string(),
            port: self.port,
            fp: self.fp.clone(),
            os: (!self.os.trim().is_empty()).then(|| self.os.trim().to_string()),
            ips,
            p2p: (!self.p2p.trim().is_empty()).then(|| self.p2p.trim().to_string()),
            pairing_token: self.pairing_token.clone(),
        }
    }

    /// Validates this payload against canonical `vela_domain::PairingPayload` rules plus
    /// strict QR schema invariants (`v == 1`, valid empty-or-64-hex `fp`, non-zero `port`,
    /// non-empty `name`, and no whitespace/control chars in `fp`/`lan`/`ts`/`ips`/`p2p`/`pairing_token`).
    pub fn validate(&self) -> Result<()> {
        let has_ws_or_ctrl = |s: &str| s.chars().any(|c| c.is_whitespace() || c.is_control());
        if self.v != 1 {
            anyhow::bail!(
                "unsupported pairing payload version {} (expected 1)",
                self.v
            );
        }
        if has_ws_or_ctrl(&self.fp) {
            anyhow::bail!("pairing payload fp must not contain whitespace or control chars");
        }
        if has_ws_or_ctrl(&self.lan) {
            anyhow::bail!("pairing payload lan must not contain whitespace or control chars");
        }
        if has_ws_or_ctrl(&self.ts) {
            anyhow::bail!("pairing payload ts must not contain whitespace or control chars");
        }
        for ip in &self.ips {
            if ip.is_empty() || has_ws_or_ctrl(ip) {
                anyhow::bail!(
                    "pairing payload ips entry must be non-empty without whitespace or control chars"
                );
            }
        }
        if has_ws_or_ctrl(&self.p2p) {
            anyhow::bail!("pairing payload p2p must not contain whitespace or control chars");
        }
        if let Some(ref token) = self.pairing_token
            && (token.is_empty() || has_ws_or_ctrl(token))
        {
            anyhow::bail!(
                "pairing payload pairing_token must be non-empty without whitespace or control chars"
            );
        }
        self.to_domain()
            .validate()
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        Ok(())
    }

    /// Parses and validates either a Windows/macOS QR payload (`{v:1, name, lan, ts, ...}`)
    /// or a canonical `vela_domain::PairingPayload` (`{host, ips, ...}`), rejecting bad `v`,
    /// invalid `fp`, zero `port`, and whitespace/control chars in network/auth fields.
    pub fn from_json(raw: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct RawPairingJson {
            #[serde(default)]
            v: Option<u8>,
            #[serde(default)]
            fp: String,
            #[serde(default)]
            lan: Option<String>,
            #[serde(default)]
            ts: Option<String>,
            #[serde(default)]
            ips: Vec<String>,
            #[serde(default)]
            p2p: Option<String>,
            #[serde(default)]
            pairing_token: Option<String>,
        }

        let has_ws_or_ctrl = |s: &str| s.chars().any(|c| c.is_whitespace() || c.is_control());
        let check_optional_field = |val: &Option<String>, field: &str| -> Result<String> {
            match val {
                None => Ok(String::new()),
                Some(raw_val) if raw_val.trim().is_empty() => Ok(String::new()),
                Some(raw_val) if has_ws_or_ctrl(raw_val) => {
                    anyhow::bail!(
                        "pairing payload {field} must not contain whitespace or control chars"
                    );
                }
                Some(raw_val) => Ok(raw_val.clone()),
            }
        };

        let trimmed = raw.trim();
        let raw_meta: RawPairingJson =
            serde_json::from_str(trimmed).context("invalid pairing payload JSON")?;
        if let Some(version) = raw_meta.v
            && version != 1
        {
            anyhow::bail!("unsupported pairing payload version {version} (expected 1)");
        }
        if has_ws_or_ctrl(&raw_meta.fp) {
            anyhow::bail!("pairing payload fp must not contain whitespace or control chars");
        }
        let mut lan = check_optional_field(&raw_meta.lan, "lan")?;
        let mut ts = check_optional_field(&raw_meta.ts, "ts")?;
        let _ = check_optional_field(&raw_meta.p2p, "p2p")?;
        let _ = check_optional_field(&raw_meta.pairing_token, "pairing_token")?;
        for ip in &raw_meta.ips {
            if ip.is_empty() || has_ws_or_ctrl(ip) {
                anyhow::bail!(
                    "pairing payload ips entry must be non-empty without whitespace or control chars"
                );
            }
        }

        let domain =
            vela_domain::PairingPayload::from_json(trimmed).map_err(|e| anyhow::anyhow!("{e}"))?;

        if lan.is_empty() || ts.is_empty() {
            for ip in &domain.ips {
                if let Ok(v4) = ip.parse::<Ipv4Addr>() {
                    match classify_ipv4(v4, "") {
                        Ipv4Kind::Tailscale => {
                            if ts.is_empty() {
                                ts = ip.clone();
                            }
                        }
                        _ => {
                            if lan.is_empty() {
                                lan = ip.clone();
                            }
                        }
                    }
                } else if lan.is_empty() {
                    lan = ip.clone();
                }
            }
        }

        let payload = Self {
            v: raw_meta.v.unwrap_or(1),
            name: domain.host,
            os: domain.os.unwrap_or_default(),
            lan,
            ts,
            port: domain.port,
            fp: domain.fp,
            ips: domain.ips,
            p2p: domain.p2p.unwrap_or_default(),
            pairing_token: domain.pairing_token,
        };
        payload.validate()?;
        Ok(payload)
    }

    /// Serializes to compact single-line JSON after verifying all canonical pairing invariants.
    pub fn to_validated_json(&self) -> Result<String> {
        self.validate()?;
        serde_json::to_string(self).context("serialize pairing payload")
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

    /// Renders a crisp, dark-on-light SVG QR code using the pure-Rust `qrcode` crate
    /// after validating the payload against canonical `vela_domain` rules.
    pub fn to_qr_svg(&self) -> Result<String> {
        self.validate()?;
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
    if is_ignored_virtual_interface_name(&lower) {
        return Ipv4Kind::Other;
    }

    let is_rfc1918 = (a == 192 && b == 168) || a == 10 || (a == 172 && (16..=31).contains(&b));
    if is_rfc1918 {
        return Ipv4Kind::Lan;
    }

    Ipv4Kind::Other
}

/// Returns `true` when `iface_name` matches a known virtual, container, or VPN/TUN adapter that
/// must be excluded from direct LAN IPv4 / Global IPv6 advertisement.
pub fn is_ignored_virtual_interface_name(iface_name: &str) -> bool {
    let lower = iface_name.to_ascii_lowercase();
    const IGNORED_TOKENS: &[&str] = &[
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
        "teredo",
        "isatap",
        "6to4",
        "tunnel",
        "wireguard",
        "sing-box",
        "tap-windows",
        "openvpn",
    ];
    IGNORED_TOKENS.iter().any(|tok| lower.contains(tok))
}

/// Returns `true` iff `ip` is a routable Global Unicast IPv6 address (`2000::/3`), strictly
/// excluding loopback (`::1`), unspecified (`::`), link-local (`fe80::/10`), ULA (`fc00::/7`,
/// including Tailscale `fd7a:115c:a1e0::/48`), multicast (`ff00::/8`), IPv4-mapped
/// (`::ffff:0:0/96`), and RFC 3849 documentation (`2001:db8::/32`).
pub fn is_global_unicast_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.to_ipv4_mapped().is_some()
    {
        return false;
    }
    let segs = ip.segments();
    // Global unicast prefix is `2000::/3` (top 3 bits == 001 -> first segment 0x2000..=0x3fff).
    if (segs[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Exclude RFC 3849 documentation prefix `2001:db8::/32` and Teredo `2001:0::/32`.
    if segs[0] == 0x2001 && (segs[1] == 0x0db8 || segs[1] == 0x0000) {
        return false;
    }
    true
}

/// Parses and validates a bare Global Unicast IPv6 string literal (rejecting brackets, scope `%`,
/// whitespace, or non-global prefixes).
pub fn is_global_unicast_ipv6_str(raw: &str) -> bool {
    if raw.is_empty()
        || raw.contains('[')
        || raw.contains(']')
        || raw.contains('%')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    raw.parse::<Ipv6Addr>().is_ok_and(is_global_unicast_ipv6)
}

/// Deterministically selects up to `max_count` preferred Global Unicast IPv6 addresses on physical
/// adapters: non-temporary stable IPv6 first, primary gateway adapters first, Ethernet before Wi-Fi.
pub fn select_global_ipv6s(candidates: &[InterfaceIpv6], max_count: usize) -> Vec<String> {
    if max_count == 0 {
        return Vec::new();
    }
    let mut eligible: Vec<&InterfaceIpv6> = candidates
        .iter()
        .filter(|c| {
            !c.is_deprecated_or_invalid
                && is_global_unicast_ipv6(c.ip)
                && !is_ignored_virtual_interface_name(&c.name)
        })
        .collect();

    eligible.sort_by_key(|c| {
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
        (
            c.is_temporary,
            !c.is_primary,
            iface_rank,
            c.name.clone(),
            c.ip.octets(),
        )
    });

    let mut out = Vec::with_capacity(max_count.min(eligible.len()));
    for cand in eligible {
        let formatted = cand.ip.to_string();
        if !out.contains(&formatted) {
            out.push(formatted);
            if out.len() >= max_count {
                break;
            }
        }
    }
    out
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

/// Detects up to 2 live, non-deprecated Global Unicast IPv6 addresses on physical interfaces.
pub fn detect_local_global_ipv6s() -> Vec<String> {
    #[cfg(windows)]
    {
        if let Some(adapters) = windows_enumerate_ipv6s() {
            let selected = select_global_ipv6s(&adapters, 2);
            if !selected.is_empty() {
                return selected;
            }
        }
        udp_probe_local_global_ipv6().into_iter().collect()
    }
    #[cfg(not(windows))]
    {
        udp_probe_local_global_ipv6().into_iter().collect()
    }
}

fn udp_probe_local_global_ipv6() -> Option<String> {
    let sock = std::net::UdpSocket::bind("[::]:0").ok()?;
    sock.connect("[2606:4700:4700::1111]:53").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V6(v6) if is_global_unicast_ipv6(v6) => Some(v6.to_string()),
        _ => None,
    }
}

#[cfg(windows)]
fn windows_enumerate_ipv6s() -> Option<Vec<InterfaceIpv6>> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{
        AF_INET6, IpDadStatePreferred, IpSuffixOriginRandom, SOCKADDR_IN6,
    };

    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;

    let mut buf_len: u32 = 16 * 1024;
    let mut buf: Vec<u8> = vec![0u8; buf_len as usize];

    let mut ok = false;
    for _ in 0..3 {
        let rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET6.0),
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
        ok = true;
        break;
    }
    if !ok {
        return None;
    }

    let mut out = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        // Skip non-operational, software loopback (IF_TYPE_SOFTWARE_LOOPBACK = 24), and tunnel
        // (IF_TYPE_TUNNEL = 131) adapters regardless of custom FriendlyName.
        if adapter.OperStatus.0 == 1 && adapter.IfType != 24 && adapter.IfType != 131 {
            let name = if !adapter.FriendlyName.is_null() {
                unsafe { adapter.FriendlyName.to_string() }.unwrap_or_default()
            } else {
                String::new()
            };
            let description = if !adapter.Description.is_null() {
                unsafe { adapter.Description.to_string() }.unwrap_or_default()
            } else {
                String::new()
            };
            if is_ignored_virtual_interface_name(&description) {
                cur = adapter.Next;
                continue;
            }
            let has_gateway = !adapter.FirstGatewayAddress.is_null();

            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let ua = unsafe { &*unicast };
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET6 {
                    let sin6 = unsafe { &*(sa.cast::<SOCKADDR_IN6>()) };
                    let bytes = unsafe { sin6.sin6_addr.u.Byte };
                    let ip = Ipv6Addr::from(bytes);
                    let is_deprecated_or_invalid =
                        ua.DadState != IpDadStatePreferred || ua.PreferredLifetime == 0;
                    let is_temporary = ua.SuffixOrigin == IpSuffixOriginRandom;
                    out.push(InterfaceIpv6 {
                        name: name.clone(),
                        ip,
                        is_primary: has_gateway,
                        is_temporary,
                        is_deprecated_or_invalid,
                    });
                }
                unicast = ua.Next;
            }
        }
        cur = adapter.Next;
    }
    Some(out)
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
    fn filters_and_prioritizes_global_unicast_ipv6_addresses() {
        assert!(is_global_unicast_ipv6("240e:390:1234::1".parse().unwrap()));
        assert!(is_global_unicast_ipv6(
            "2606:4700:4700::1111".parse().unwrap()
        ));
        assert!(!is_global_unicast_ipv6("::1".parse().unwrap())); // loopback
        assert!(!is_global_unicast_ipv6("::".parse().unwrap())); // unspecified
        assert!(!is_global_unicast_ipv6("fe80::1".parse().unwrap())); // link-local
        assert!(!is_global_unicast_ipv6("fc00::1".parse().unwrap())); // ULA
        assert!(!is_global_unicast_ipv6(
            "fd7a:115c:a1e0::1".parse().unwrap()
        )); // Tailscale ULA
        assert!(!is_global_unicast_ipv6("ff02::1".parse().unwrap())); // multicast
        assert!(!is_global_unicast_ipv6(
            "::ffff:192.168.1.10".parse().unwrap()
        )); // IPv4-mapped
        assert!(!is_global_unicast_ipv6("2001:db8::1".parse().unwrap())); // documentation
        assert!(!is_global_unicast_ipv6("2001::1".parse().unwrap())); // Teredo

        assert!(is_global_unicast_ipv6_str("240e:390::abcd"));
        assert!(!is_global_unicast_ipv6_str("[240e:390::abcd]"));
        assert!(!is_global_unicast_ipv6_str("fe80::1%12"));
        assert!(!is_global_unicast_ipv6_str("192.168.1.10"));

        let candidates = vec![
            InterfaceIpv6 {
                name: "Tailscale".into(),
                ip: "fd7a:115c:a1e0::5".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: false,
            },
            InterfaceIpv6 {
                name: "Clash TUN".into(),
                ip: "240e:390::dead".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: false,
            },
            InterfaceIpv6 {
                name: "Ethernet".into(),
                ip: "fe80::a1b2".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: false,
            },
            InterfaceIpv6 {
                name: "Ethernet".into(),
                ip: "240e:390::9999".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: true, // deprecated/tentative
            },
            InterfaceIpv6 {
                name: "Ethernet".into(),
                ip: "240e:390::2222".parse().unwrap(),
                is_primary: true,
                is_temporary: true,
                is_deprecated_or_invalid: false,
            },
            InterfaceIpv6 {
                name: "Wi-Fi".into(),
                ip: "240e:390::3333".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: false,
            },
            InterfaceIpv6 {
                name: "Ethernet".into(),
                ip: "240e:390::1111".parse().unwrap(),
                is_primary: true,
                is_temporary: false,
                is_deprecated_or_invalid: false,
            },
        ];

        // Stable Ethernet first, then stable Wi-Fi (capped at 2); excludes Tailscale/Clash/link-local/deprecated.
        assert_eq!(
            select_global_ipv6s(&candidates, 2),
            vec!["240e:390::1111".to_string(), "240e:390::3333".to_string()]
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

    #[test]
    fn pairing_payload_validates_against_vela_domain_and_rejects_bad_fp_whitespace_and_version() {
        let valid_fp = "ab".repeat(32);
        let payload = PairingPayload::new(
            "WIN-STUDIO",
            "192.168.1.42",
            "100.88.1.2",
            47890,
            &valid_fp,
            "node-xyz",
        )
        .with_pairing_token(Some("tok-123".into()));
        payload.validate().unwrap();
        let validated_json = payload.to_validated_json().unwrap();
        assert_eq!(PairingPayload::from_json(&validated_json).unwrap(), payload);

        // Canonical vela_domain `{host, ips}` JSON parses cleanly with `v` defaulting to 1.
        let canonical_json = format!(
            r#"{{"host":"MacBook-Pro","port":47890,"fp":"{}","os":"macos","ips":["192.168.1.86","100.97.36.39"],"p2p":"peer-1"}}"#,
            "CD".repeat(32)
        );
        let from_canonical = PairingPayload::from_json(&canonical_json).unwrap();
        assert_eq!(from_canonical.v, 1);
        assert_eq!(from_canonical.name, "MacBook-Pro");
        assert_eq!(from_canonical.os, "macos");
        assert_eq!(from_canonical.lan, "192.168.1.86");
        assert_eq!(from_canonical.ts, "100.97.36.39");
        assert_eq!(from_canonical.fp, "cd".repeat(32));

        // Reject bad `v` (version != 1).
        let mut bad_v = payload.clone();
        bad_v.v = 2;
        assert!(bad_v.validate().is_err());
        assert!(bad_v.to_qr_svg().is_err());
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":2,"name":"WIN","port":47890,"fp":"{valid_fp}"}}"#
            ))
            .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":0,"name":"WIN","port":47890,"fp":"{valid_fp}"}}"#
            ))
            .is_err()
        );

        // Reject invalid `fp` (non-hex, wrong length, or embedded whitespace).
        let mut bad_fp = payload.clone();
        bad_fp.fp = "zzzz".into();
        assert!(bad_fp.validate().is_err());
        assert!(
            PairingPayload::from_json(r#"{"v":1,"name":"WIN","port":47890,"fp":"not-hex"}"#)
                .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":47890,"fp":"{} {}"}}"#,
                "aa".repeat(16),
                "bb".repeat(16)
            ))
            .is_err()
        );

        // Reject whitespace in `ips`, `lan`, `ts`, `p2p`, and `pairing_token`.
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":47890,"fp":"{valid_fp}","ips":["192.168.1.1 evil"]}}"#
            ))
            .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":47890,"fp":"{valid_fp}","lan":"192.168.1.1\t"}}"#
            ))
            .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":47890,"fp":"{valid_fp}","p2p":"node id"}}"#
            ))
            .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":47890,"fp":"{valid_fp}","pairing_token":"tok 123"}}"#
            ))
            .is_err()
        );

        // Reject zero port or empty host name.
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"WIN","port":0,"fp":"{valid_fp}"}}"#
            ))
            .is_err()
        );
        assert!(
            PairingPayload::from_json(&format!(
                r#"{{"v":1,"name":"  ","port":47890,"fp":"{valid_fp}"}}"#
            ))
            .is_err()
        );
    }
}
