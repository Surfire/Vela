//! mDNS/DNS-SD advertiser (`_vela._udp.local.`) using `mdns-sd` so Android Vela clients
//! automatically discover Windows hosts on the local network with `os=windows`.

use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;

/// Vela mDNS service type matching macOS `VelaBonjourAdvertiser` and Android `VelaMdnsDiscovery`.
pub const VELA_MDNS_SERVICE_TYPE: &str = "_vela._udp.local.";

/// Builds the exact TXT key-value map expected by Android `VelaMdnsDiscovery.parseTxtAttributes`:
/// `v=1`, `fp=<first16hex>`, `fullfp=<64hex>`, `port=<port>`, `os=windows`, plus optional `lan` & `ts`.
pub fn build_mdns_txt_properties(
    fingerprint: &str,
    lan_ip: &str,
    tailscale_ip: &str,
    port: u16,
) -> HashMap<String, String> {
    let norm_fp = fingerprint.trim().to_ascii_lowercase();
    let short_fp: String = norm_fp.chars().take(16).collect();
    let trimmed_lan = lan_ip.trim();
    let trimmed_ts = tailscale_ip.trim();

    let mut props = HashMap::new();
    props.insert("v".to_string(), "1".to_string());
    props.insert("fp".to_string(), short_fp);
    props.insert("fullfp".to_string(), norm_fp);
    props.insert("port".to_string(), port.to_string());
    props.insert("os".to_string(), "windows".to_string());
    if !trimmed_lan.is_empty() {
        props.insert("lan".to_string(), trimmed_lan.to_string());
    }
    if !trimmed_ts.is_empty() {
        props.insert("ts".to_string(), trimmed_ts.to_string());
    }
    props
}

/// Active mDNS responder handle advertising `_vela._udp.local.`.
pub struct MdnsAdvertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl MdnsAdvertiser {
    /// Registers `_vela._udp.local.` on the local network.
    pub fn start(
        host_name: &str,
        port: u16,
        fingerprint: &str,
        lan_ip: &str,
        tailscale_ip: &str,
    ) -> Result<Self> {
        let daemon = ServiceDaemon::new().context("failed to start mDNS daemon")?;
        let clean_instance = {
            let trimmed = host_name.trim();
            if trimmed.is_empty() {
                "Vela-Windows"
            } else {
                trimmed
            }
        };
        let host_label: String = clean_instance
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let host_fqdn = format!("{}.local.", host_label.trim_matches('-'));
        let props = build_mdns_txt_properties(fingerprint, lan_ip, tailscale_ip, port);

        let ip_hint = if !lan_ip.trim().is_empty() {
            lan_ip.trim()
        } else {
            ""
        };

        let service_info = ServiceInfo::new(
            VELA_MDNS_SERVICE_TYPE,
            clean_instance,
            &host_fqdn,
            ip_hint,
            port,
            props,
        )
        .context("failed to construct mDNS ServiceInfo")?
        .enable_addr_auto();

        let fullname = service_info.get_fullname().to_string();
        daemon
            .register(service_info)
            .context("failed to register _vela._udp.local. mDNS service")?;

        Ok(Self { daemon, fullname })
    }

    /// Explicitly unregisters the service and shuts down the daemon.
    pub fn stop(self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_properties_match_android_discovery_contract() {
        let fp = "ABCDEF0123456789".repeat(4);
        let props = build_mdns_txt_properties(&fp, "192.168.1.42", "100.88.1.2", 47890);
        assert_eq!(props.get("v").map(String::as_str), Some("1"));
        assert_eq!(props.get("os").map(String::as_str), Some("windows"));
        assert_eq!(props.get("port").map(String::as_str), Some("47890"));
        assert_eq!(
            props.get("fp").map(String::as_str),
            Some("abcdef0123456789")
        );
        assert_eq!(
            props.get("fullfp").map(String::as_str),
            Some(fp.to_ascii_lowercase().as_str())
        );
        assert_eq!(props.get("lan").map(String::as_str), Some("192.168.1.42"));
        assert_eq!(props.get("ts").map(String::as_str), Some("100.88.1.2"));

        let no_ts = build_mdns_txt_properties(&fp, "192.168.1.42", "", 47890);
        assert!(!no_ts.contains_key("ts"));
    }
}
