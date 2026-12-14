//! Origin-pinned GitHub Releases URL validation and Ed25519 detached manifest signing/verification.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::Deserialize;
use std::net::IpAddr;

use crate::DomainError;

/// Embedded Vela Ed25519 release-manifest signing public key (32 bytes, lowercase hex).
/// Matches the offline private key configured as `VELA_UPDATE_SIGNING_KEY_PEM` in CI.
pub const VELA_UPDATE_SIGNING_PUBKEY_HEX: &str =
    "08c28947ff13c66ff4e6b6569df6786edb7ce1e1d435783c995aaf81607a8002";

/// Required official GitHub Releases URL prefix for downloadable release binaries.
pub const GITHUB_RELEASES_URL_PREFIX: &str = "https://github.com/Surfire/Vela/releases/";

/// Required official GitHub raw `update-feed` branch prefix for signed release/prerelease feeds.
pub const GITHUB_RAW_UPDATE_FEED_PREFIX: &str =
    "https://raw.githubusercontent.com/Surfire/Vela/update-feed/";

/// jsDelivr CDN base URLs actively polled for the Ed25519-signed `update-feed` branch.
/// Note: `gcore.jsdelivr.net` is intentionally omitted here because `purge.jsdelivr.net`
/// does not purge its Cloudflare edge cache (`s-maxage=43200`), causing stale manifests
/// to linger for hours after a release.
pub const UPDATE_FEED_CDN_BASES: &[&str] = &[
    "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/",
    "https://cdn.jsdelivr.net/gh/Surfire/Vela@update-feed/",
];

/// Strict allowlist of jsDelivr CDN hosts for signed `update-feed` manifest/mirror fetches.
pub const UPDATE_FEED_CDN_HOSTS: &[&str] = &[
    "fastly.jsdelivr.net",
    "gcore.jsdelivr.net",
    "cdn.jsdelivr.net",
];

/// Built-in HTTPS GitHub Releases mirror prefixes (trailing `/`) used as Tier 3 fallback
/// when direct GitHub is unreachable (strictly paired with Ed25519 + SHA-256 verification).
pub const DEFAULT_GITHUB_MIRROR_PREFIXES: &[&str] = &[
    "https://gh-proxy.org/",
    "https://ghfast.top/",
    "https://gh-proxy.com/",
    "https://hk.gh-proxy.com/",
];

/// Maximum number of mirror prefixes accepted from a signed `mirrors.json`.
pub const MAX_MIRROR_COUNT: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseUrlKind {
    Api,
    Download,
}

fn parse_strict_https_url<'a>(
    url: &'a str,
    label: &str,
) -> Result<(String, &'a str, &'a str), DomainError> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "{label} contains empty, whitespace, control, or backslash characters"
        )));
    }

    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "{label} must use https:// scheme"
        )));
    };

    let Some(slash_idx) = rest.find('/') else {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "{label} must contain a non-empty path"
        )));
    };
    let (authority, path_and_query) = (&rest[..slash_idx], &rest[slash_idx..]);

    // Reject embedded userinfo (`attacker.com@github.com`), percent-encoding in authority, and non-443 ports.
    if authority.is_empty() || authority.contains('@') || authority.contains('%') {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "{label} authority must not contain userinfo or percent-encoding"
        )));
    }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => {
            return Err(DomainError::InvalidReleaseUrl(format!(
                "custom ports are not permitted on {label}"
            )));
        }
        None => authority,
    };
    if host.is_empty() {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "{label} missing host"
        )));
    }
    let host_lower = host.to_ascii_lowercase();

    let path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_query);
    if path.contains('%') {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "percent-encoded characters are not permitted in {label} path"
        )));
    }
    if path.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "path traversal segments '.' or '..' are not permitted in {label}"
        )));
    }

    Ok((host_lower, path, path_and_query))
}

/// Validates that `url` is strictly HTTPS and pinned to Vela's official GitHub Releases origins:
/// - `Api`: `https://api.github.com/repos/Surfire/Vela/...`
/// - `Download`: `https://github.com/Surfire/Vela/releases/...`,
///   `https://objects.githubusercontent.com/...`, or
///   `https://release-assets.githubusercontent.com/...`.
pub fn validate_release_url(url: &str, kind: ReleaseUrlKind) -> Result<(), DomainError> {
    let (host_lower, path, _) = parse_strict_https_url(url, "release URL")?;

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

/// Validates that `url` is strictly HTTPS on an allowlisted jsDelivr CDN host serving Vela's
/// signed `update-feed` branch (`/gh/Surfire/Vela@update-feed/...`).
pub fn validate_cdn_feed_url(url: &str) -> Result<(), DomainError> {
    let (host_lower, path, _) = parse_strict_https_url(url, "CDN feed URL")?;
    if !UPDATE_FEED_CDN_HOSTS.contains(&host_lower.as_str()) {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "CDN feed host not allowlisted: {host_lower}"
        )));
    }
    let path_lower = path.to_ascii_lowercase();
    let required_prefix = "/gh/surfire/vela@update-feed/";
    if !path_lower.starts_with(required_prefix) || path_lower.len() <= required_prefix.len() {
        return Err(DomainError::InvalidReleaseUrl(
            "CDN feed path must stay under /gh/Surfire/Vela@update-feed/".into(),
        ));
    }
    Ok(())
}

/// Validates that `url` is strictly HTTPS on `raw.githubusercontent.com` pinned to Vela's
/// signed `update-feed` branch (`https://raw.githubusercontent.com/Surfire/Vela/update-feed/<file>`).
pub fn validate_raw_feed_url(url: &str) -> Result<(), DomainError> {
    let (host_lower, path, _) = parse_strict_https_url(url, "raw update-feed URL")?;
    let path_lower = path.to_ascii_lowercase();
    let required_prefix = "/surfire/vela/update-feed/";
    if host_lower != "raw.githubusercontent.com"
        || !path_lower.starts_with(required_prefix)
        || path_lower.len() <= required_prefix.len()
    {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "raw update-feed URL must stay under {GITHUB_RAW_UPDATE_FEED_PREFIX}: {host_lower}"
        )));
    }
    Ok(())
}

/// Validates and normalizes an HTTPS GitHub mirror prefix (e.g. `https://gh-proxy.org/`).
/// Rejects plain HTTP, embedded credentials, custom ports, raw IP literals, localhost,
/// query/fragment strings, and `..` traversal segments.
pub fn validate_mirror_prefix(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror prefix contains empty, whitespace, control, or backslash characters".into(),
        ));
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror prefix must use https:// scheme".into(),
        ));
    };
    if rest.contains('?') || rest.contains('#') {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror prefix must not contain query or fragment".into(),
        ));
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains('%') {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror authority must not contain userinfo or percent-encoding".into(),
        ));
    }
    if path.contains('%') {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror prefix must not contain percent-encoded characters".into(),
        ));
    }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => {
            return Err(DomainError::InvalidReleaseUrl(
                "mirror prefix must not specify a custom port".into(),
            ));
        }
        None => authority,
    };
    let host_lower = host.to_ascii_lowercase();
    if host_lower.ends_with('.') {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "mirror host must not have a trailing dot: {host_lower}"
        )));
    }
    let unbracketed = host_lower.trim_start_matches('[').trim_end_matches(']');
    if !is_valid_public_mirror_host(&host_lower, unbracketed) {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "mirror host must be a public domain name: {host_lower}"
        )));
    }
    if path.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err(DomainError::InvalidReleaseUrl(
            "mirror prefix must not contain '.' or '..' traversal segments".into(),
        ));
    }
    let mut normalized = format!("https://{host_lower}{path}");
    if !normalized.ends_with('/') {
        normalized.push('/');
    }
    Ok(normalized)
}

/// Returns `true` if a DNS label looks like a canonical or non-canonical IPv4 numeric component
/// (decimal digits, leading-zero octal, or `0x`/`0X` hex).
fn is_ipv4_numeric_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex) = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    label.bytes().all(|b| b.is_ascii_digit())
}

/// Rejects IP literals (IPv4/IPv6 including loopback/private/link-local), non-canonical numeric
/// IPv4 forms (`127.1`, `0x7f.0.0.1`, `0177.0.0.1`, `127.0.1`, `2130706433`), `localhost`/`.localhost`,
/// and malformed DNS labels.
fn is_valid_public_mirror_host(normalized_host: &str, unbracketed: &str) -> bool {
    if normalized_host.is_empty()
        || normalized_host.len() > 253
        || normalized_host == "localhost"
        || normalized_host.ends_with(".localhost")
        || normalized_host.ends_with(".local")
        || normalized_host.ends_with(".internal")
        || !normalized_host.contains('.')
        || normalized_host.starts_with('.')
        || normalized_host.ends_with('.')
        || normalized_host.contains("..")
    {
        return false;
    }
    if unbracketed.parse::<IpAddr>().is_ok() {
        return false;
    }
    let labels: Vec<&str> = normalized_host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    // Validate RFC 1123 hostname label characters.
    for &label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    // Reject shorthand/hex/octal/decimal IPv4 literals (1..=4 numeric labels) and numeric TLDs.
    if labels.len() <= 4 && labels.iter().all(|l| is_ipv4_numeric_label(l)) {
        return false;
    }
    if let Some(&tld) = labels.last()
        && is_ipv4_numeric_label(tld)
    {
        return false;
    }
    true
}

#[derive(Deserialize)]
struct MirrorsDocument {
    version: u32,
    github_mirrors: Vec<String>,
}

/// Parses and validates a signed `mirrors.json` document into a deduplicated list of
/// normalized HTTPS mirror prefixes (capped at [`MAX_MIRROR_COUNT`]).
pub fn parse_mirrors_manifest(bytes: &[u8]) -> Result<Vec<String>, DomainError> {
    let doc: MirrorsDocument = serde_json::from_slice(bytes)
        .map_err(|e| DomainError::InvalidReleaseUrl(format!("invalid mirrors.json: {e}")))?;
    if doc.version == 0 {
        return Err(DomainError::InvalidReleaseUrl(
            "mirrors.json version must be >= 1".into(),
        ));
    }
    let mut out = Vec::new();
    for raw in doc.github_mirrors.into_iter().take(MAX_MIRROR_COUNT) {
        if let Ok(valid) = validate_mirror_prefix(&raw)
            && !out.contains(&valid)
        {
            out.push(valid);
        }
    }
    if out.is_empty() {
        return Err(DomainError::InvalidReleaseUrl(
            "mirrors.json contains no valid HTTPS mirror prefixes".into(),
        ));
    }
    Ok(out)
}

/// Rewrites an official `https://github.com/Surfire/Vela/releases/...` or
/// `https://raw.githubusercontent.com/Surfire/Vela/update-feed/...` URL through a validated
/// HTTPS mirror prefix (`<mirror_prefix><github_url>`).
pub fn apply_github_mirror_prefix(
    mirror_prefix: &str,
    github_url: &str,
) -> Result<String, DomainError> {
    let prefix = validate_mirror_prefix(mirror_prefix)?;
    let trimmed = github_url.trim();
    let is_official_release = validate_release_url(trimmed, ReleaseUrlKind::Download).is_ok()
        && trimmed
            .to_ascii_lowercase()
            .starts_with(&GITHUB_RELEASES_URL_PREFIX.to_ascii_lowercase());
    let is_official_raw_feed = validate_raw_feed_url(trimmed).is_ok();
    if !is_official_release && !is_official_raw_feed {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "only official {GITHUB_RELEASES_URL_PREFIX} or {GITHUB_RAW_UPDATE_FEED_PREFIX} URLs may be mirrored"
        )));
    }
    Ok(format!("{prefix}{trimmed}"))
}

/// Validates a Tier-3 mirror initial request or HTTP redirect hop URL against the active public
/// `mirror_host` and pinned Vela GitHub origins.
///
/// Permits ONLY:
/// - Requests on the validated public `mirror_host` itself (if the path embeds an upstream URL
///   scheme, it MUST be a pinned `https://github.com/Surfire/Vela/releases/...` URL or, when
///   `allow_raw_feed` is `true`, a pinned `https://raw.githubusercontent.com/Surfire/Vela/update-feed/...` URL).
/// - Redirect hops onto pinned GitHub release download origins (`github.com/Surfire/Vela/releases/...`,
///   `objects.githubusercontent.com/...`, `release-assets.githubusercontent.com/...`).
/// - Redirect hops onto `raw.githubusercontent.com/Surfire/Vela/update-feed/...` strictly when
///   `allow_raw_feed` is `true`.
pub fn validate_mirror_request_url(
    url: &str,
    mirror_host: &str,
    allow_raw_feed: bool,
) -> Result<(), DomainError> {
    let expected_host = mirror_host.trim().to_ascii_lowercase();
    let expected_unbracketed = expected_host.trim_start_matches('[').trim_end_matches(']');
    if !is_valid_public_mirror_host(&expected_host, expected_unbracketed) {
        return Err(DomainError::InvalidReleaseUrl(format!(
            "mirror host is not a valid public domain: {mirror_host}"
        )));
    }

    let (host_lower, path, path_and_query) = parse_strict_https_url(url, "mirror request URL")?;

    if host_lower == expected_host {
        if path.len() <= 1 {
            return Err(DomainError::InvalidReleaseUrl(
                "mirror request URL must contain a non-empty path".into(),
            ));
        }
        let path_lower = path.to_ascii_lowercase();
        if path_lower.contains("://") {
            let Some(pos) = path_lower.find("https://") else {
                return Err(DomainError::InvalidReleaseUrl(
                    "mirror request URL embeds a non-HTTPS upstream scheme".into(),
                ));
            };
            if path_lower[..pos].contains("://") {
                return Err(DomainError::InvalidReleaseUrl(
                    "mirror request URL embeds a disallowed upstream scheme".into(),
                ));
            }
            let embedded = &path_and_query[pos..];
            let is_official_release = validate_release_url(embedded, ReleaseUrlKind::Download)
                .is_ok()
                && embedded
                    .to_ascii_lowercase()
                    .starts_with(&GITHUB_RELEASES_URL_PREFIX.to_ascii_lowercase());
            let is_official_raw = allow_raw_feed && validate_raw_feed_url(embedded).is_ok();
            if !is_official_release && !is_official_raw {
                return Err(DomainError::InvalidReleaseUrl(
                    "mirror request URL embeds an unpinned upstream URL".into(),
                ));
            }
        }
        return Ok(());
    }

    if validate_release_url(url, ReleaseUrlKind::Download).is_ok() {
        return Ok(());
    }
    if allow_raw_feed && validate_raw_feed_url(url).is_ok() {
        return Ok(());
    }

    Err(DomainError::InvalidReleaseUrl(format!(
        "mirror request URL host/path not allowed: {host_lower}"
    )))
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

    #[test]
    fn cdn_feed_and_mirror_prefix_validation_blocks_unsafe_origins() {
        assert_eq!(VELA_UPDATE_SIGNING_PUBKEY_HEX.len(), 64);
        assert!(
            decode_hex_or_b64(VELA_UPDATE_SIGNING_PUBKEY_HEX, 32).is_ok(),
            "embedded Ed25519 pubkey must decode to 32 bytes"
        );

        assert!(
            !UPDATE_FEED_CDN_BASES
                .iter()
                .any(|base| base.contains("gcore.jsdelivr.net")),
            "gcore.jsdelivr.net must not be actively polled (unpurged by purge.jsdelivr.net)"
        );
        for base in UPDATE_FEED_CDN_BASES {
            assert!(validate_cdn_feed_url(&format!("{base}macos-stable.json")).is_ok());
            assert!(validate_cdn_feed_url(&format!("{base}mirrors.json.sig")).is_ok());
        }
        assert!(
            validate_cdn_feed_url("https://fastly.jsdelivr.net/gh/Other/Repo@update-feed/a.json")
                .is_err()
        );
        assert!(
            validate_cdn_feed_url(
                "https://evil.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json"
            )
            .is_err()
        );
        assert!(
            validate_cdn_feed_url(
                "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/../secret"
            )
            .is_err()
        );

        assert_eq!(
            validate_mirror_prefix("https://gh-proxy.org").unwrap(),
            "https://gh-proxy.org/"
        );
        assert_eq!(
            apply_github_mirror_prefix(
                "https://ghfast.top/",
                "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0-win64-setup.exe"
            )
            .unwrap(),
            "https://ghfast.top/https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0-win64-setup.exe"
        );
        assert!(validate_mirror_prefix("http://gh-proxy.org/").is_err());
        assert!(validate_mirror_prefix("https://user:pass@gh-proxy.org/").is_err());
        assert!(validate_mirror_prefix("https://127.0.0.1/").is_err());
        assert!(validate_mirror_prefix("https://localhost/").is_err());
        assert!(validate_mirror_prefix("https://gh-proxy.org:8443/").is_err());
        assert!(
            apply_github_mirror_prefix(
                "https://gh-proxy.org/",
                "https://github.com/Evil/Repo/releases/download/v1.0.0/x.exe"
            )
            .is_err()
        );

        let mirrors_json = br#"{
            "version": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "github_mirrors": [
                "https://gh-proxy.org/",
                "http://insecure.invalid/",
                "https://ghfast.top",
                "https://gh-proxy.org/"
            ]
        }"#;
        let parsed = parse_mirrors_manifest(mirrors_json).unwrap();
        assert_eq!(parsed, vec!["https://gh-proxy.org/", "https://ghfast.top/"]);
    }

    #[test]
    fn url_validators_reject_percent_encoded_traversal_and_noncanonical_ips() {
        // 1. Percent-encoded traversal in release, redirect, CDN, and mirror URLs (VLA-005)
        for (url, kind) in [
            (
                "https://github.com/Surfire/Vela/releases/%2e%2e/%2e%2e/EvilOrg/Repo/releases/download/v1/x.exe",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com/Surfire/Vela/releases/%2E%2E/%2E%2E/EvilOrg/Repo/releases/download/v1/x.exe",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com/Surfire/Vela/releases/download/v1%2f..%2fevil/x.exe",
                ReleaseUrlKind::Download,
            ),
            (
                "https://api.github.com/repos/Surfire/Vela/%2e%2e/Evil/releases/latest",
                ReleaseUrlKind::Api,
            ),
            (
                "https://objects.githubusercontent.com/github-production-release-asset/%2e%2e/evil",
                ReleaseUrlKind::Download,
            ),
            (
                "https://github.com/Surfire/Vela/releases/./download/v1/x.dmg",
                ReleaseUrlKind::Download,
            ),
        ] {
            assert!(
                validate_release_url(url, kind).is_err(),
                "validate_release_url must reject percent-encoded/dot traversal: {url}"
            );
            assert!(
                validate_redirect_url(url, kind).is_err(),
                "validate_redirect_url must reject percent-encoded/dot traversal: {url}"
            );
        }

        // S3 presigned redirect URLs legitimately use percent-encoding in query parameters only
        assert!(
            validate_redirect_url(
                "https://objects.githubusercontent.com/github-production-release-asset/123?X-Amz-Credential=AKIA%2F2026&response-content-disposition=attachment%3B%20filename%3DVela.dmg",
                ReleaseUrlKind::Download
            )
            .is_ok()
        );

        for cdn_url in [
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/%2e%2e/%2e%2e/EvilOrg/Repo@main/macos-stable.json",
            "https://gcore.jsdelivr.net/gh/Surfire/Vela@update-feed/%2E%2E/evil.json",
            "https://cdn.jsdelivr.net/gh/Surfire/Vela@update-feed/a%2fb.json",
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/./macos-stable.json",
        ] {
            assert!(
                validate_cdn_feed_url(cdn_url).is_err(),
                "validate_cdn_feed_url must reject percent-encoded/dot traversal: {cdn_url}"
            );
        }

        // 2. Trailing-dot, numeric-TLD & non-canonical loopback/private/link-local IP rejection
        //    (unified fail-closed across Rust, Swift, Kotlin, and Python CI).
        for bad_mirror in [
            "https://gh-proxy.org./",
            "https://127.0.0.1./",
            "https://127.0.0.1../",
            "https://localhost./",
            "https://sub.localhost/",
            "https://sub.localhost./",
            "https://mirror.local/",
            "https://mirror.internal/",
            "https://evil.123/",
            "https://0x7f.0.0.1/",
            "https://0x7F.0x00.0x00.0x01/",
            "https://0177.0.0.1/",
            "https://0177.0000.0000.0001/",
            "https://127.1/",
            "https://127.1./",
            "https://127.0.1/",
            "https://2130706433/",
            "https://10.0.0.1/",
            "https://10.0.0.1./",
            "https://192.168.1.1/",
            "https://192.168.1.1./",
            "https://169.254.169.254/",
            "https://169.254.169.254./",
            "https://[::1]/",
            "https://[fe80::1]/",
            "https://gh-proxy.org/%2e%2e/",
            "https://gh-proxy.org/%2E%2E/",
            "https://gh-proxy.org/proxy%2f/",
            "https://gh-proxy.org/./",
            "https://gh-proxy.org../",
            "https://.gh-proxy.org/",
            "https://gh..proxy.org/",
        ] {
            assert!(
                validate_mirror_prefix(bad_mirror).is_err(),
                "validate_mirror_prefix must reject unsafe mirror: {bad_mirror}"
            );
        }
    }

    #[test]
    fn raw_feed_and_mirror_request_url_validation_enforce_pinning() {
        let raw_win =
            "https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json";
        assert!(validate_raw_feed_url(raw_win).is_ok());
        assert!(
            validate_raw_feed_url("https://raw.githubusercontent.com/Surfire/Vela/main/a.json")
                .is_err()
        );
        assert!(
            validate_raw_feed_url("https://raw.githubusercontent.com/Evil/Vela/update-feed/a.json")
                .is_err()
        );
        assert!(validate_raw_feed_url(GITHUB_RAW_UPDATE_FEED_PREFIX).is_err());

        let mirrored_raw = apply_github_mirror_prefix("https://ghfast.top/", raw_win).unwrap();
        assert_eq!(mirrored_raw, format!("https://ghfast.top/{raw_win}"));
        assert!(validate_mirror_request_url(&mirrored_raw, "ghfast.top", true).is_ok());
        assert!(validate_mirror_request_url(&mirrored_raw, "ghfast.top", false).is_err());
        assert!(validate_mirror_request_url(raw_win, "ghfast.top", true).is_ok());
        assert!(validate_mirror_request_url(raw_win, "ghfast.top", false).is_err());

        let mirrored_rel = apply_github_mirror_prefix(
            "https://ghfast.top/",
            "https://github.com/Surfire/Vela/releases/download/v0.6.1/Vela-0.6.1-win64-setup.exe",
        )
        .unwrap();
        assert!(validate_mirror_request_url(&mirrored_rel, "ghfast.top", false).is_ok());
        assert!(
            validate_mirror_request_url(
                "https://objects.githubusercontent.com/asset/1?sig=a%2Fb",
                "ghfast.top",
                false
            )
            .is_ok()
        );
        assert!(
            validate_mirror_request_url(
                "https://ghfast.top/https://github.com/EvilOrg/Vela/releases/download/v1/a.exe",
                "ghfast.top",
                true
            )
            .is_err()
        );
        assert!(
            validate_mirror_request_url(
                "https://ghfast.top/http://127.0.0.1/secret",
                "ghfast.top",
                true
            )
            .is_err()
        );
        assert!(
            validate_mirror_request_url(
                "https://github.com/EvilOrg/Vela/releases/download/v1/a.exe",
                "ghfast.top",
                true
            )
            .is_err()
        );
        assert!(
            validate_mirror_request_url(
                "https://ghfast.top:8443/https://github.com/Surfire/Vela/releases/download/v0.6.1/a.exe",
                "ghfast.top",
                false
            )
            .is_err()
        );
        assert!(validate_mirror_request_url(&mirrored_rel, "127.0.0.1", false).is_err());
    }
}
