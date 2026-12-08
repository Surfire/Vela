//! Origin-pinned GitHub Releases URL validation and Ed25519 detached manifest signing/verification.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

use crate::DomainError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseUrlKind {
    Api,
    Download,
}

/// Validates that `url` is strictly HTTPS and pinned to Vela's official GitHub Releases origins:
/// - `Api`: `https://api.github.com/repos/Surfire/Vela/...`
/// - `Download`: `https://github.com/Surfire/Vela/releases/...`,
///   `https://objects.githubusercontent.com/...`, or
///   `https://release-assets.githubusercontent.com/...`.
pub fn validate_release_url(url: &str, kind: ReleaseUrlKind) -> Result<(), DomainError> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return Err(DomainError::InvalidReleaseUrl(
            "URL contains empty, whitespace, control, or backslash characters".into(),
        ));
    }

    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(DomainError::InvalidReleaseUrl(
            "release URL must use https:// scheme".into(),
        ));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => {
            return Err(DomainError::InvalidReleaseUrl(
                "release URL must contain a non-empty path".into(),
            ));
        }
    };

    // Reject embedded userinfo (`attacker.com@github.com`) and non-443 ports.
    if authority.is_empty() || authority.contains('@') {
        return Err(DomainError::InvalidReleaseUrl(
            "authority must not contain userinfo".into(),
        ));
    }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => {
            return Err(DomainError::InvalidReleaseUrl(
                "custom ports are not permitted".into(),
            ));
        }
        None => authority,
    };
    let host_lower = host.to_ascii_lowercase();

    let path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_query);
    if path.split('/').any(|seg| seg == "..") {
        return Err(DomainError::InvalidReleaseUrl(
            "path traversal segment '..' is not permitted".into(),
        ));
    }

    let allowed = match kind {
        ReleaseUrlKind::Api => {
            host_lower == "api.github.com"
                && path
                    .to_ascii_lowercase()
                    .starts_with("/repos/surfire/vela/")
        }
        ReleaseUrlKind::Download => match host_lower.as_str() {
            "github.com" => path
                .to_ascii_lowercase()
                .starts_with("/surfire/vela/releases/"),
            "objects.githubusercontent.com" | "release-assets.githubusercontent.com" => {
                path.len() > 1
            }
            _ => false,
        },
    };

    if !allowed {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "URL host/path not in pinned Vela GitHub Releases allowlist: {host_lower}"
        )));
    }
    Ok(())
}

/// Validates an HTTP redirect hop against the exact same pinned origin rules as `validate_release_url`.
pub fn validate_redirect_url(next_url: &str, kind: ReleaseUrlKind) -> Result<(), DomainError> {
    validate_release_url(next_url, kind)
}

/// Ed25519 keypair for generating detached update manifest signatures (`ring::signature::Ed25519KeyPair`).
pub struct Ed25519SigningKey {
    key_pair: Ed25519KeyPair,
}

impl Ed25519SigningKey {
    pub fn generate() -> Result<(Self, Vec<u8>), DomainError> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| DomainError::InvalidSignature("Ed25519 keygen failed".into()))?;
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .map_err(|_| DomainError::InvalidSignature("Ed25519 pkcs8 parse failed".into()))?;
        Ok((Self { key_pair }, pkcs8.as_ref().to_vec()))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, DomainError> {
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| DomainError::InvalidSignature("invalid Ed25519 PKCS#8 key".into()))?;
        Ok(Self { key_pair })
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.key_pair.public_key().as_ref());
        out
    }

    pub fn public_key_hex(&self) -> String {
        encode_hex(&self.public_key_bytes())
    }

    pub fn sign(&self, manifest_bytes: &[u8]) -> [u8; 64] {
        let sig = self.key_pair.sign(manifest_bytes);
        let mut out = [0u8; 64];
        out.copy_from_slice(sig.as_ref());
        out
    }

    pub fn sign_hex(&self, manifest_bytes: &[u8]) -> String {
        encode_hex(&self.sign(manifest_bytes))
    }

    pub fn sign_base64(&self, manifest_bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.sign(manifest_bytes))
    }
}

/// Verifies a raw 64-byte Ed25519 detached signature over `manifest_bytes` using a 32-byte public key.
pub fn verify_manifest_ed25519(
    public_key_32: &[u8],
    manifest_bytes: &[u8],
    signature_64: &[u8],
) -> Result<(), DomainError> {
    if public_key_32.len() != 32 {
        return Err(DomainError::InvalidSignature(format!(
            "expected 32-byte Ed25519 public key, got {}",
            public_key_32.len()
        )));
    }
    if signature_64.len() != 64 {
        return Err(DomainError::InvalidSignature(format!(
            "expected 64-byte Ed25519 signature, got {}",
            signature_64.len()
        )));
    }
    UnparsedPublicKey::new(&ED25519, public_key_32)
        .verify(manifest_bytes, signature_64)
        .map_err(|_| DomainError::InvalidSignature("Ed25519 signature mismatch".into()))
}

/// Verifies a hex- or base64-encoded Ed25519 detached signature over `manifest_bytes`.
pub fn verify_manifest_ed25519_encoded(
    public_key_encoded: &str,
    manifest_bytes: &[u8],
    signature_encoded: &str,
) -> Result<(), DomainError> {
    let pub_bytes = decode_hex_or_b64(public_key_encoded, 32)?;
    let sig_bytes = decode_hex_or_b64(signature_encoded, 64)?;
    verify_manifest_ed25519(&pub_bytes, manifest_bytes, &sig_bytes)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn decode_hex_or_b64(encoded: &str, expected_len: usize) -> Result<Vec<u8>, DomainError> {
    let clean = encoded.trim();
    if clean.len() == expected_len * 2 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Vec::with_capacity(expected_len);
        for i in 0..expected_len {
            let byte = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16)
                .map_err(|_| DomainError::InvalidSignature("invalid hex byte".into()))?;
            out.push(byte);
        }
        return Ok(out);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(clean))
        .map_err(|_| DomainError::InvalidSignature("invalid hex/base64 encoding".into()))?;
    if decoded.len() != expected_len {
        return Err(DomainError::InvalidSignature(format!(
            "decoded length mismatch: expected {expected_len}, got {}",
            decoded.len()
        )));
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_url_validator_pins_github_origins_and_blocks_spoofs() {
        assert!(
            validate_release_url(
                "https://api.github.com/repos/Surfire/Vela/releases/latest",
                ReleaseUrlKind::Api
            )
            .is_ok()
        );
        assert!(
            validate_release_url(
                "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0.dmg",
                ReleaseUrlKind::Download
            )
            .is_ok()
        );
        assert!(
            validate_release_url(
                "https://objects.githubusercontent.com/github-production-release-asset/123?sig=abc",
                ReleaseUrlKind::Download
            )
            .is_ok()
        );
        assert!(
            validate_release_url(
                "https://release-assets.githubusercontent.com/assets/vela.exe",
                ReleaseUrlKind::Download
            )
            .is_ok()
        );

        // Reject HTTP, wrong org/repo, spoofed subdomains, userinfo, traversal, non-443 ports
        for (url, kind) in [
            (
                "http://github.com/Surfire/Vela/releases/download/v0.5.0/a.dmg",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com/EvilOrg/Vela/releases/download/v0.5.0/a.dmg",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com.evil.example/Surfire/Vela/releases/download/v0.5.0/a.dmg",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com@evil.example/Surfire/Vela/releases/download/v0.5.0/a.dmg",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com/Surfire/Vela/releases/../../Evil/a.dmg",
                ReleaseUrlKind::Download,
            ),
            (
                "https://api.github.com:8443/repos/Surfire/Vela/releases/latest",
                ReleaseUrlKind::Api,
            ),
            (
                "https://objects.githubusercontent.com/asset",
                ReleaseUrlKind::Api,
            ),
        ] {
            assert!(
                validate_release_url(url, kind).is_err(),
                "must reject spoofed URL: {url}"
            );
        }
    }

    #[test]
    fn ed25519_manifest_sign_and_verify_detects_tampering() {
        let (signer, pkcs8) = Ed25519SigningKey::generate().unwrap();
        let reloaded = Ed25519SigningKey::from_pkcs8(&pkcs8).unwrap();
        assert_eq!(signer.public_key_bytes(), reloaded.public_key_bytes());

        let manifest = br#"{"version":"0.5.0","sha256":"deadbeef"}"#;
        let sig = signer.sign(manifest);
        assert!(verify_manifest_ed25519(&signer.public_key_bytes(), manifest, &sig).is_ok());
        assert!(
            verify_manifest_ed25519_encoded(
                &signer.public_key_hex(),
                manifest,
                &signer.sign_hex(manifest)
            )
            .is_ok()
        );
        assert!(
            verify_manifest_ed25519_encoded(
                &signer.public_key_hex(),
                manifest,
                &signer.sign_base64(manifest)
            )
            .is_ok()
        );

        // Tampered manifest or signature must fail
        let tampered = br#"{"version":"0.5.0","sha256":"badc0ffe"}"#;
        assert!(verify_manifest_ed25519(&signer.public_key_bytes(), tampered, &sig).is_err());
        let mut bad_sig = sig;
        bad_sig[0] ^= 0x01;
        assert!(verify_manifest_ed25519(&signer.public_key_bytes(), manifest, &bad_sig).is_err());
    }
}
