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
        Ok(())
    }

    pub fn to_json(&self) -> Result<String, DomainError> {
        self.validate()?;
        serde_json::to_string(self).map_err(|e| DomainError::InvalidPairingPayload(e.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        let mut parsed: Self = serde_json::from_str(trimmed)
            .map_err(|e| DomainError::InvalidPairingPayload(e.to_string()))?;
        parsed.host = parsed.host.trim().to_string();
        parsed.fp = parsed
            .fp
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect::<String>()
            .to_ascii_lowercase();
        parsed.os = parsed.os.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        parsed.p2p = parsed.p2p.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        parsed.pairing_token = parsed.pairing_token.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        parsed.ips = parsed
            .ips
            .into_iter()
            .map(|ip| ip.trim().to_string())
            .filter(|ip| !ip.is_empty())
            .collect();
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

        // Reject invalid port / bad fp
        assert!(PairingPayload::from_json(r#"{"host":"mac","port":0,"fp":""}"#).is_err());
        assert!(PairingPayload::from_json(r#"{"host":"mac","port":47890,"fp":"zzzz"}"#).is_err());
    }
}
