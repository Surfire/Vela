//! OS-agnostic domain logic shared across macOS, Windows, Android, and iPadOS Vela builds:
//! - Strict SemVer 2.0 parsing & build-aware release comparison (`semver`)
//! - Origin-pinned GitHub Releases URL validation & Ed25519 manifest signatures (`updater`)
//! - Canonical Pairing QR JSON codec (`pairing`)
//! - Cross-platform filename sanitization & SHA-256 clipboard dedup ring (`sanitize`)

pub mod pairing;
pub mod sanitize;
pub mod semver;
pub mod updater;

use thiserror::Error;

pub use pairing::PairingPayload;
pub use sanitize::{ClipboardDedupRing, sanitize_filename, sha256_bytes, sha256_hex};
pub use semver::{PreReleaseId, SemVer, is_newer_release};
pub use updater::{
    DEFAULT_GITHUB_MIRROR_PREFIXES, DownloadSpeedWatchdog, Ed25519SigningKey,
    GITHUB_RELEASES_URL_PREFIX, MAX_MANIFEST_JSON_BYTES, MAX_MIRROR_COUNT, ReleaseUrlKind,
    UPDATE_FEED_CDN_BASES, UPDATE_FEED_CDN_HOSTS, VELA_UPDATE_SIGNING_PUBKEY_HEX, VerifiedManifest,
    WatchdogAbortReason, WatchdogAction, apply_github_mirror_prefix, parse_and_verify_manifest,
    parse_and_verify_manifest_with_key, parse_mirrors_manifest, plan_feed_urls,
    validate_cdn_feed_url, validate_download_url, validate_mirror_prefix, validate_redirect_url,
    validate_release_url, verify_manifest_ed25519, verify_manifest_ed25519_encoded,
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid semver string: {0}")]
    InvalidSemVer(String),
    #[error("invalid release URL: {0}")]
    InvalidReleaseUrl(String),
    #[error("signature verification failed: {0}")]
    InvalidSignature(String),
    #[error("invalid pairing payload: {0}")]
    InvalidPairingPayload(String),
}

#[cfg(test)]
mod fuzz_stress_tests {
    use super::*;

    fn xorshift64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn adversarial_malformed_inputs_never_panic_in_vela_domain() {
        let mut seed = 0x5EED_D0A1_CAFE_BABEu64;
        for i in 0..2000usize {
            let len = (xorshift64(&mut seed) as usize) % 96;
            let bytes: Vec<u8> = (0..len)
                .map(|_| (xorshift64(&mut seed) & 0xFF) as u8)
                .collect();
            let lossy = String::from_utf8_lossy(&bytes);

            let _ = SemVer::parse(&lossy);
            let _ = is_newer_release(&lossy, Some(i as u64), "0.5.0", Some(500));
            let _ = validate_release_url(&lossy, ReleaseUrlKind::Api);
            let _ = validate_release_url(&lossy, ReleaseUrlKind::Download);
            let _ = PairingPayload::from_json(&lossy);

            let clean = sanitize_filename(&lossy);
            assert!(!clean.is_empty());
            assert!(!clean.contains('/'));
            assert!(!clean.contains('\\'));
            assert!(!clean.contains('\0'));
            assert!(clean != "." && clean != "..");

            let _ = verify_manifest_ed25519(&bytes, &bytes, &bytes);
            let _ = verify_manifest_ed25519_encoded(&lossy, &bytes, &lossy);
        }
    }
}
