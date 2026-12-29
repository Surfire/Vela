//! Canonical Pairing QR JSON codec shared across macOS Host, Windows Host, and Android/iPadOS Clients.

use serde::{Deserialize, Serialize};

use crate::DomainError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPayload {
    pub host: String,
    pub port: u16,
    pub fp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_token: Option<String>,
}

impl PairingPayload {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.host.trim().is_empty() {
            return Err(DomainError::InvalidPairingPayload("host is empty".into()));
        }
        if self.port == 0 {
            return Err(DomainError::InvalidPairingPayload(
                "port must be > 0".into(),
            ));
        }
        let clean_fp: String = self
            .fp
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect();
        if !clean_fp.is_empty()
            && (clean_fp.len() != 64 || !clean_fp.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(DomainError::InvalidPairingPayload(
                "fp must be empty or 64 hex chars".into(),
            ));
        }
        for ip in &self.ips {
            if ip.is_empty() || ip.chars().any(char::is_whitespace) {
                return Err(DomainError::InvalidPairingPayload(
                    "ips entries must be non-empty and contain no whitespace".into(),
                ));
            }
        }
        if let Some(p2p) = &self.p2p
            && (p2p.is_empty() || p2p.chars().any(char::is_whitespace))
        {
            return Err(DomainError::InvalidPairingPayload(
                "p2p must be non-empty and contain no whitespace".into(),
            ));
        }
        if let Some(token) = &self.pairing_token
            && (token.is_empty() || token.chars().any(char::is_whitespace))
        {
            return Err(DomainError::InvalidPairingPayload(
                "pairing_token must be non-empty and contain no whitespace".into(),
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<String, DomainError> {
        self.validate()?;
        serde_json::to_string(self).map_err(|e| DomainError::InvalidPairingPayload(e.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, DomainError> {
        #[derive(Deserialize)]
        struct RawPairingPayload {
            #[serde(default)]
            v: Option<u32>,
            #[serde(alias = "name")]
            host: String,
            port: u16,
            #[serde(default)]
            fp: String,
            #[serde(default)]
            os: Option<String>,
            #[serde(default)]
            ips: Vec<String>,
            #[serde(default)]
            lan: Option<String>,
            #[serde(default)]
            ipv6: Option<String>,
            #[serde(default)]
            ts: Option<String>,
            #[serde(default)]
            p2p: Option<String>,
            #[serde(default)]
            pairing_token: Option<String>,
        }

        let trimmed = raw.trim();
        let raw_parsed: RawPairingPayload = serde_json::from_str(trimmed)
            .map_err(|e| DomainError::InvalidPairingPayload(e.to_string()))?;
        if let Some(version) = raw_parsed.v
            && version != 1
        {
            return Err(DomainError::InvalidPairingPayload(format!(
                "unsupported pairing payload version: {version}"
            )));
        }

        let mut ips: Vec<String> = Vec::new();
        for raw_ip in raw_parsed.ips {
            if raw_ip.is_empty() {
                continue;
            }
            if raw_ip.chars().any(char::is_whitespace) {
                return Err(DomainError::InvalidPairingPayload(
                    "ips entries must not contain whitespace".into(),
                ));
            }
            if !ips.iter().any(|existing| existing == &raw_ip) {
                ips.push(raw_ip);
            }
        }
        for candidate in [raw_parsed.lan, raw_parsed.ipv6, raw_parsed.ts]
            .into_iter()
            .flatten()
        {
            let trimmed_cand = candidate.trim();
            if trimmed_cand.is_empty() {
                continue;
            }
            if candidate.chars().any(char::is_whitespace) {
                return Err(DomainError::InvalidPairingPayload(
                    "lan/ipv6/ts entries must not contain whitespace".into(),
                ));
            }
            if !ips.iter().any(|existing| existing == trimmed_cand) {
                ips.push(trimmed_cand.to_string());
            }
        }

        let parse_no_ws_opt =
            |field: &str, opt: Option<String>| -> Result<Option<String>, DomainError> {
                match opt {
                    None => Ok(None),
                    Some(s) => {
                        if s.trim().is_empty() {
                            Ok(None)
                        } else if s.chars().any(char::is_whitespace) {
                            Err(DomainError::InvalidPairingPayload(format!(
                                "{field} must not contain whitespace"
                            )))
                        } else {
                            Ok(Some(s))
                        }
                    }
                }
            };

        let parsed = Self {
            host: raw_parsed.host.trim().to_string(),
            port: raw_parsed.port,
            fp: raw_parsed
                .fp
                .chars()
                .filter(|c| !c.is_whitespace() && *c != ':')
                .collect::<String>()
                .to_ascii_lowercase(),
            os: raw_parsed.os.and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            }),
            ips,
            p2p: parse_no_ws_opt("p2p", raw_parsed.p2p)?,
            pairing_token: parse_no_ws_opt("pairing_token", raw_parsed.pairing_token)?,
        };
        parsed.validate()?;
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_payload_roundtrip_and_validation() {
        let payload = PairingPayload {
            host: "MacBook-Pro.local".into(),
            port: 47890,
            fp: "a1".repeat(32),
            os: Some("macos".into()),
            ips: vec!["192.168.1.86".into(), "100.97.36.39".into()],
            p2p: Some("node-id-xyz".into()),
            pairing_token: Some("0123456789abcdef0123456789abcdef".into()),
        };
        let json = payload.to_json().unwrap();
        let decoded = PairingPayload::from_json(&json).unwrap();
        assert_eq!(decoded, payload);

        // Legacy v0.3 QR without `pairing_token` or `os` still parses cleanly
        let legacy = format!(
            r#"{{"host":"mac.local","port":47890,"fp":"{}","ips":["192.168.1.10"]}}"#,
            "AB".repeat(32)
        );
        let parsed_legacy = PairingPayload::from_json(&legacy).unwrap();
        assert_eq!(parsed_legacy.fp, "ab".repeat(32));
        assert!(parsed_legacy.pairing_token.is_none());

        // Live macOS/Windows QR JSON uses `v:1`, `name`, `lan`, optional `ipv6`, `ts`
        let live_qr = format!(
            r#"{{"v":1,"name":"MacBook Pro","lan":"192.168.1.86","ipv6":"240e:390::42","ts":"100.97.36.39","port":47890,"fp":"{}","os":"macos"}}"#,
            "CD".repeat(32)
        );
        let parsed_live = PairingPayload::from_json(&live_qr).unwrap();
        assert_eq!(parsed_live.host, "MacBook Pro");
        assert_eq!(
            parsed_live.ips,
            vec!["192.168.1.86", "240e:390::42", "100.97.36.39"]
        );

        // Reject invalid version, invalid port, bad fp, and whitespace in ips/p2p/pairing_token
        assert!(
            PairingPayload::from_json(r#"{"v":2,"name":"mac","lan":"192.168.1.10","port":47890}"#)
                .is_err()
        );
        assert!(
            PairingPayload::from_json(r#"{"v":0,"name":"mac","lan":"192.168.1.10","port":47890}"#)
                .is_err()
        );
        assert!(PairingPayload::from_json(r#"{"host":"mac","port":0,"fp":""}"#).is_err());
        assert!(PairingPayload::from_json(r#"{"host":"mac","port":47890,"fp":"zzzz"}"#).is_err());
        assert!(
            PairingPayload::from_json(
                r#"{"host":"mac","port":47890,"fp":"","ips":["192.168.1.10 10.0.0.1"]}"#
            )
            .is_err()
        );
        assert!(
            PairingPayload::from_json(
                r#"{"v":1,"name":"mac","lan":"192.168.1.10\n","port":47890,"fp":""}"#
            )
            .is_err()
        );
        assert!(
            PairingPayload::from_json(r#"{"host":"mac","port":47890,"fp":"","p2p":"bad id"}"#)
                .is_err()
        );
        assert!(
            PairingPayload::from_json(
                r#"{"host":"mac","port":47890,"fp":"","pairing_token":"bad token"}"#
            )
            .is_err()
        );
    }
}
