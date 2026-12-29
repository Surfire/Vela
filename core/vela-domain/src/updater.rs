//! Origin-pinned GitHub Releases URL validation and Ed25519 detached manifest signing/verification.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

use crate::DomainError;
use crate::semver::SemVer;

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

/// Maximum accepted update manifest JSON payload size (256 KiB).
pub const MAX_MANIFEST_JSON_BYTES: usize = 256 * 1024;

/// Action returned by [`DownloadSpeedWatchdog::step`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    Continue = 0,
    StallAbort = 1,
}

/// Diagnostic reason recorded when [`DownloadSpeedWatchdog::step`] returns [`WatchdogAction::StallAbort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogAbortReason {
    Stalled {
        stall_window_ms: u64,
    },
    TooSlow {
        bytes_per_sec: u64,
        min_bytes_per_sec: u64,
    },
}

/// Deterministic, clock-injectable streaming download throughput and stall watchdog.
///
/// Setting `min_bytes_per_sec == 0` disables the low-speed cutoff (final-candidate immunity),
/// leaving only full-stall detection active.
#[derive(Debug, Clone)]
pub struct DownloadSpeedWatchdog {
    min_bytes_per_sec: u64,
    grace_ms: u64,
    stall_window_ms: u64,
    window_reset_ms: u64,
    started_at_ms: Option<u64>,
    last_progress_at_ms: u64,
    window_start_ms: u64,
    window_start_bytes: u64,
    last_total_bytes: u64,
    last_abort_reason: Option<WatchdogAbortReason>,
}

impl DownloadSpeedWatchdog {
    /// Creates a watchdog whose start timestamp is latched on the first [`Self::step`] call.
    pub fn new(min_bytes_per_sec: u64, grace_ms: u64, stall_window_ms: u64) -> Self {
        Self {
            min_bytes_per_sec,
            grace_ms,
            stall_window_ms,
            window_reset_ms: grace_ms.saturating_mul(2),
            started_at_ms: None,
            last_progress_at_ms: 0,
            window_start_ms: 0,
            window_start_bytes: 0,
            last_total_bytes: 0,
            last_abort_reason: None,
        }
    }

    /// Creates a watchdog anchored immediately at `started_at_ms` with `0` downloaded bytes.
    pub fn new_at(
        started_at_ms: u64,
        min_bytes_per_sec: u64,
        grace_ms: u64,
        stall_window_ms: u64,
    ) -> Self {
        Self {
            min_bytes_per_sec,
            grace_ms,
            stall_window_ms,
            window_reset_ms: grace_ms.saturating_mul(2),
            started_at_ms: Some(started_at_ms),
            last_progress_at_ms: started_at_ms,
            window_start_ms: started_at_ms,
            window_start_bytes: 0,
            last_total_bytes: 0,
            last_abort_reason: None,
        }
    }

    /// Overrides the sliding throughput window reset duration in milliseconds.
    pub fn with_window_reset_ms(mut self, window_reset_ms: u64) -> Self {
        self.window_reset_ms = window_reset_ms;
        self
    }

    /// Advances the watchdog with monotonic timestamp `now_ms` and cumulative `total_bytes`.
    pub fn step(&mut self, now_ms: u64, total_bytes: u64) -> WatchdogAction {
        let Some(started_at) = self.started_at_ms else {
            self.started_at_ms = Some(now_ms);
            self.last_progress_at_ms = now_ms;
            self.window_start_ms = now_ms;
            self.window_start_bytes = total_bytes;
            self.last_total_bytes = total_bytes;
            self.last_abort_reason = None;
            return WatchdogAction::Continue;
        };

        if total_bytes > self.last_total_bytes {
            self.last_total_bytes = total_bytes;
            self.last_progress_at_ms = now_ms;
        }

        if self.stall_window_ms > 0
            && now_ms.saturating_sub(self.last_progress_at_ms) >= self.stall_window_ms
        {
            self.last_abort_reason = Some(WatchdogAbortReason::Stalled {
                stall_window_ms: self.stall_window_ms,
            });
            return WatchdogAction::StallAbort;
        }

        if self.min_bytes_per_sec > 0 {
            let elapsed_total = now_ms.saturating_sub(started_at);
            if elapsed_total >= self.grace_ms {
                let window_elapsed = now_ms.saturating_sub(self.window_start_ms).max(1);
                if window_elapsed >= self.grace_ms.max(1) {
                    let window_bytes = self
                        .last_total_bytes
                        .saturating_sub(self.window_start_bytes);
                    let rate = window_bytes.saturating_mul(1000) / window_elapsed;
                    if rate < self.min_bytes_per_sec {
                        self.last_abort_reason = Some(WatchdogAbortReason::TooSlow {
                            bytes_per_sec: rate,
                            min_bytes_per_sec: self.min_bytes_per_sec,
                        });
                        return WatchdogAction::StallAbort;
                    }
                    if self.window_reset_ms > 0 && window_elapsed >= self.window_reset_ms {
                        let half = self.grace_ms / 2;
                        self.window_start_ms = now_ms.saturating_sub(half);
                        let kept = rate.saturating_mul(half) / 1000;
                        self.window_start_bytes = self.last_total_bytes.saturating_sub(kept);
                    }
                }
            }
        }

        self.last_abort_reason = None;
        WatchdogAction::Continue
    }

    /// Returns the most recent measured throughput in bytes/sec (0 during the first 300ms).
    pub fn current_bytes_per_sec(&self, now_ms: u64) -> u64 {
        let Some(started_at) = self.started_at_ms else {
            return 0;
        };
        let window_elapsed = now_ms.saturating_sub(self.window_start_ms);
        let window_bytes = self
            .last_total_bytes
            .saturating_sub(self.window_start_bytes);
        if window_bytes > 0 && window_elapsed >= 300 {
            return window_bytes.saturating_mul(1000) / window_elapsed;
        }
        let total_elapsed = now_ms.saturating_sub(started_at);
        if self.last_total_bytes > 0 && total_elapsed >= 300 {
            return self.last_total_bytes.saturating_mul(1000) / total_elapsed;
        }
        0
    }

    /// Returns the structured abort reason from the most recent [`Self::step`] call, if any.
    pub fn last_abort_reason(&self) -> Option<&WatchdogAbortReason> {
        self.last_abort_reason.as_ref()
    }
}

/// Normalized manifest JSON returned by [`parse_and_verify_manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedManifest {
    pub version: String,
    pub build: String,
    pub url: String,
    pub sha256: String,
    pub notes: String,
    pub min_os: Option<String>,
}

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
            let path_lower = path.to_ascii_lowercase();
            let prefix = "/repos/surfire/vela/";
            host_lower == "api.github.com"
                && path_lower.starts_with(prefix)
                && path_lower.len() > prefix.len()
        }
        ReleaseUrlKind::Download => match host_lower.as_str() {
            "github.com" => {
                let path_lower = path.to_ascii_lowercase();
                let prefix = "/surfire/vela/releases/";
                path_lower.starts_with(prefix) && path_lower.len() > prefix.len()
            }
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

fn normalize_channel(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok("stable"),
        "prerelease" => Ok("prerelease"),
        other => Err(format!(
            "unsupported update channel '{other}' (expected 'stable' or 'prerelease')"
        )),
    }
}

fn normalize_platform(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "macos" => Ok("macos"),
        "windows" => Ok("windows"),
        "android" => Ok("android"),
        other => Err(format!(
            "unsupported update platform '{other}' (expected 'macos', 'windows', or 'android')"
        )),
    }
}

/// Strictly parses a JSON mirror prefix list (either a JSON array of prefix strings or a
/// `mirrors.json` object `{version >= 1, github_mirrors: [...]}`), rejecting any non-HTTPS,
/// SSRF/IP/localhost, traversal, or unapproved host entry (fail-closed).
fn parse_strict_mirror_prefixes_json(raw_json: &str) -> Result<Vec<String>, String> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid mirror prefixes JSON: {e}"))?;

    let raw_list: Vec<String> = match val {
        serde_json::Value::Array(items) => {
            let mut list = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| "mirror prefix array entries must be strings".to_string())?;
                list.push(s.to_string());
            }
            list
        }
        serde_json::Value::Object(map) => {
            let version = map
                .get("version")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if version == 0 {
                return Err("mirrors.json version must be >= 1".into());
            }
            let arr = map
                .get("github_mirrors")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "mirrors.json missing 'github_mirrors' array".to_string())?;
            let mut list = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| "github_mirrors entries must be strings".to_string())?;
                list.push(s.to_string());
            }
            list
        }
        _ => {
            return Err(
                "mirror prefixes JSON must be an array of strings or a mirrors.json object".into(),
            );
        }
    };

    if raw_list.len() > MAX_MIRROR_COUNT {
        return Err(format!(
            "mirror prefix count ({}) exceeds MAX_MIRROR_COUNT ({MAX_MIRROR_COUNT})",
            raw_list.len()
        ));
    }

    let mut validated = Vec::with_capacity(raw_list.len());
    for raw in raw_list {
        let norm = validate_mirror_prefix(&raw).map_err(|e| e.to_string())?;
        if !validated.contains(&norm) {
            validated.push(norm);
        }
    }
    Ok(validated)
}

/// Plans ordered, origin-pinned signed `update-feed` manifest URLs for `(channel, platform)`:
/// 1. Allowlisted jsDelivr CDN feeds (`fastly.jsdelivr.net`, `cdn.jsdelivr.net`)
/// 2. Pinned GitHub Raw feed (`https://raw.githubusercontent.com/Surfire/Vela/update-feed/...`)
/// 3. Validated HTTPS mirror-prefixed raw feeds (using `mirror_prefixes_json` when provided, or
///    `DEFAULT_GITHUB_MIRROR_PREFIXES` when `None`/empty).
///
/// Rejects invalid channels/platforms and fails closed on any non-HTTPS, SSRF/IP, localhost, or
/// malformed mirror prefix in `mirror_prefixes_json`.
pub fn plan_feed_urls(
    channel: &str,
    platform: &str,
    mirror_prefixes_json: Option<&str>,
) -> Result<Vec<String>, String> {
    let channel_norm = normalize_channel(channel)?;
    let platform_norm = normalize_platform(platform)?;

    let mirrors: Vec<String> = match mirror_prefixes_json {
        Some(raw) if !raw.trim().is_empty() => parse_strict_mirror_prefixes_json(raw)?,
        _ => DEFAULT_GITHUB_MIRROR_PREFIXES
            .iter()
            .map(|p| validate_mirror_prefix(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?,
    };

    let feed_file = format!("{platform_norm}-{channel_norm}.json");
    let raw_feed_url = format!("{GITHUB_RAW_UPDATE_FEED_PREFIX}{feed_file}");
    validate_raw_feed_url(&raw_feed_url).map_err(|e| e.to_string())?;

    let mut urls = Vec::with_capacity(UPDATE_FEED_CDN_BASES.len() + 1 + mirrors.len());
    for base in UPDATE_FEED_CDN_BASES {
        let cdn_url = format!("{base}{feed_file}");
        validate_cdn_feed_url(&cdn_url).map_err(|e| e.to_string())?;
        urls.push(cdn_url);
    }
    urls.push(raw_feed_url.clone());

    for prefix in &mirrors {
        let mirrored =
            apply_github_mirror_prefix(prefix, &raw_feed_url).map_err(|e| e.to_string())?;
        let (mirror_host, _, _) =
            parse_strict_https_url(prefix, "mirror prefix").map_err(|e| e.to_string())?;
        validate_mirror_request_url(&mirrored, &mirror_host, true).map_err(|e| e.to_string())?;
        urls.push(mirrored);
    }

    Ok(urls)
}

/// Validates a release binary download URL (or redirect hop) against Vela's pinned GitHub Releases
/// origins and optional explicitly authorized mirror prefixes (`allowed_mirrors_json`).
///
/// When `allowed_mirrors_json` is `None` or empty, ONLY direct pinned GitHub download origins
/// (`github.com/Surfire/Vela/releases/...`, `objects.githubusercontent.com/...`,
/// `release-assets.githubusercontent.com/...`) are permitted.
pub fn validate_download_url(url: &str, allowed_mirrors_json: Option<&str>) -> Result<(), String> {
    let mirrors: Vec<String> = match allowed_mirrors_json {
        Some(raw) if !raw.trim().is_empty() => parse_strict_mirror_prefixes_json(raw)?,
        _ => Vec::new(),
    };

    if validate_release_url(url, ReleaseUrlKind::Download).is_ok() {
        return Ok(());
    }

    let trimmed = url.trim();
    for prefix in &mirrors {
        let (mirror_host, prefix_path, _) =
            parse_strict_https_url(prefix, "mirror prefix").map_err(|e| e.to_string())?;
        if validate_mirror_request_url(trimmed, &mirror_host, false).is_ok() {
            if let Ok((url_host, url_path, _)) = parse_strict_https_url(trimmed, "download URL")
                && url_host == mirror_host
                && url_path.to_ascii_lowercase().contains("://")
                && !url_path.starts_with(prefix_path)
            {
                continue;
            }
            return Ok(());
        }
    }

    Err(format!(
        "download URL rejected by origin/mirror allowlist: {}",
        trimmed
    ))
}

fn normalize_sha256_strict(raw: &str, field_name: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "manifest '{field_name}' must be 64 hexadecimal characters"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn value_as_nonempty_string(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Verifies an Ed25519-signed release manifest using the embedded Vela release public key
/// ([`VELA_UPDATE_SIGNING_PUBKEY_HEX`]), validates SemVer, channel, platform, SHA-256, and pinned
/// GitHub Releases URL allowlist, and returns normalized compact JSON
/// `{version, build, url, sha256, notes, min_os}`.
pub fn parse_and_verify_manifest(
    manifest_json: &str,
    signature_b64: &str,
    expected_channel: &str,
    expected_platform: &str,
) -> Result<String, String> {
    parse_and_verify_manifest_with_key(
        manifest_json,
        signature_b64,
        expected_channel,
        expected_platform,
        VELA_UPDATE_SIGNING_PUBKEY_HEX,
    )
}

/// Same as [`parse_and_verify_manifest`], accepting an explicit hex- or base64-encoded Ed25519
/// 32-byte public key (for deterministic testing and key-rotation verification).
pub fn parse_and_verify_manifest_with_key(
    manifest_json: &str,
    signature_b64: &str,
    expected_channel: &str,
    expected_platform: &str,
    public_key_encoded: &str,
) -> Result<String, String> {
    let channel_norm = normalize_channel(expected_channel)?;
    let platform_norm = normalize_platform(expected_platform)?;

    if manifest_json.is_empty() || manifest_json.len() > MAX_MANIFEST_JSON_BYTES {
        return Err(format!(
            "manifest payload must be between 1 and {MAX_MANIFEST_JSON_BYTES} bytes"
        ));
    }
    let sig_trimmed = signature_b64.trim();
    if sig_trimmed.is_empty() {
        return Err("missing required Ed25519 detached signature".into());
    }

    // Fail-closed cryptographic verification BEFORE parsing untrusted JSON.
    verify_manifest_ed25519_encoded(public_key_encoded, manifest_json.as_bytes(), sig_trimmed)
        .map_err(|e| format!("Ed25519 signature verification failed: {e}"))?;

    let val: serde_json::Value =
        serde_json::from_str(manifest_json).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "manifest JSON must be an object".to_string())?;

    if let Some(ch) = obj
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let channel_allowed = match channel_norm {
            "stable" => ch.eq_ignore_ascii_case("stable"),
            // Prerelease feeds are a superset of stable releases (`publish-update-feed.py`
            // publishes stable builds to both stable and prerelease feeds).
            "prerelease" => {
                ch.eq_ignore_ascii_case("prerelease") || ch.eq_ignore_ascii_case("stable")
            }
            _ => false,
        };
        if !channel_allowed {
            return Err(format!(
                "manifest channel '{ch}' does not match expected '{channel_norm}'"
            ));
        }
    }
    if let Some(plat) = obj
        .get("platform")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !plat.eq_ignore_ascii_case(platform_norm)
    {
        return Err(format!(
            "manifest platform '{plat}' does not match expected '{platform_norm}'"
        ));
    }

    let raw_version = obj
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "manifest missing 'version'".to_string())?;
    let semver = SemVer::parse(raw_version)
        .map_err(|e| format!("manifest has invalid SemVer '{raw_version}': {e}"))?;
    if channel_norm == "stable" && !semver.pre_release.is_empty() {
        return Err(format!(
            "prerelease version '{semver}' is not permitted on stable channel"
        ));
    }

    let build = obj
        .get("build")
        .and_then(value_as_nonempty_string)
        .or_else(|| obj.get("version_code").and_then(value_as_nonempty_string))
        .unwrap_or_else(|| "0".to_string());

    let raw_url = obj
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "manifest missing 'url'".to_string())?;
    validate_release_url(raw_url, ReleaseUrlKind::Download)
        .map_err(|e| format!("manifest 'url' rejected: {e}"))?;

    let raw_sha = obj
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "manifest missing 'sha256'".to_string())?;
    let sha256 = normalize_sha256_strict(raw_sha, "sha256")?;

    // Validate optional Windows portable payload fields when present so tampered entries fail closed.
    if let Some(p_url_val) = obj.get("portable_url")
        && !p_url_val.is_null()
    {
        let p_url = p_url_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "manifest 'portable_url' must be a non-empty string".to_string())?;
        validate_release_url(p_url, ReleaseUrlKind::Download)
            .map_err(|e| format!("manifest 'portable_url' rejected: {e}"))?;
        if !p_url
            .to_ascii_lowercase()
            .starts_with(&GITHUB_RELEASES_URL_PREFIX.to_ascii_lowercase())
        {
            return Err("manifest 'portable_url' must use official GitHub Releases origin".into());
        }
    }
    if let Some(p_sha_val) = obj.get("portable_sha256")
        && !p_sha_val.is_null()
    {
        let p_sha = p_sha_val
            .as_str()
            .ok_or_else(|| "manifest 'portable_sha256' must be a string".to_string())?;
        normalize_sha256_strict(p_sha, "portable_sha256")?;
    }
    if let Some(exe_sha_val) = obj.get("exe_sha256")
        && !exe_sha_val.is_null()
    {
        let exe_sha = exe_sha_val
            .as_str()
            .ok_or_else(|| "manifest 'exe_sha256' must be a string".to_string())?;
        normalize_sha256_strict(exe_sha, "exe_sha256")?;
    }

    let notes = obj
        .get("notes")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    let min_os_keys: &[&str] = match platform_norm {
        "macos" => &["min_os", "min_macos", "minMacos"],
        "windows" => &["min_os", "min_windows", "minWindows"],
        "android" => &["min_os", "min_sdk", "minSdk"],
        _ => &["min_os"],
    };
    let min_os = min_os_keys
        .iter()
        .find_map(|k| obj.get(*k).and_then(value_as_nonempty_string));

    let verified = VerifiedManifest {
        version: semver.to_string(),
        build,
        url: raw_url.to_string(),
        sha256,
        notes,
        min_os,
    };

    serde_json::to_string(&verified).map_err(|e| format!("failed to serialize manifest: {e}"))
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

    #[test]
    fn download_speed_watchdog_handles_grace_slow_stall_and_final_candidate_immunity() {
        // Lazy start via `new`: first step anchors start timestamp regardless of epoch
        let mut wd = DownloadSpeedWatchdog::new(100 * 1024, 4_000, 6_000);
        assert_eq!(wd.step(10_000, 0), WatchdogAction::Continue);
        // Inside grace window (2s elapsed) — slow rate still allowed
        assert_eq!(wd.step(12_000, 60 * 1024), WatchdogAction::Continue);
        // Past grace window (4.5s elapsed): 90 KiB / 4.5s = 20 KiB/s < 100 KiB/s -> StallAbort
        assert_eq!(wd.step(14_500, 90 * 1024), WatchdogAction::StallAbort);
        assert!(matches!(
            wd.last_abort_reason(),
            Some(WatchdogAbortReason::TooSlow { .. })
        ));

        // Healthy sustained throughput + sliding window catches mid-stream throttling
        let mut fast =
            DownloadSpeedWatchdog::new_at(0, 100 * 1024, 4_000, 6_000).with_window_reset_ms(8_000);
        assert_eq!(fast.step(4_000, 1_000_000), WatchdogAction::Continue);
        assert!(fast.current_bytes_per_sec(4_000) >= 240_000);
        // 8s triggers sliding window reset (retains 2s @ 250 KB/s = 500 KB)
        assert_eq!(fast.step(8_000, 2_000_000), WatchdogAction::Continue);
        // Now throttle to tiny trickle (1 KiB/s):
        // At t=9.5s, window_elapsed=3.5s < grace_ms(4s) -> still Continue
        assert_eq!(fast.step(9_500, 2_001_500), WatchdogAction::Continue);
        // At t=11.5s, window_elapsed=5.5s -> rate = 503_500 / 5.5s = 91.5 KB/s < 100 KiB/s -> StallAbort
        assert_eq!(fast.step(11_500, 2_003_500), WatchdogAction::StallAbort);

        // Final-candidate immunity (`min_bytes_per_sec == 0`): slow trickle continues, full stall aborts
        let mut final_cand = DownloadSpeedWatchdog::new_at(1_000, 0, 4_000, 6_000);
        assert_eq!(final_cand.step(6_000, 20 * 1024), WatchdogAction::Continue);
        assert_eq!(final_cand.step(11_500, 20 * 1024), WatchdogAction::Continue);
        assert_eq!(
            final_cand.step(12_100, 20 * 1024),
            WatchdogAction::StallAbort
        );
        assert_eq!(
            final_cand.last_abort_reason(),
            Some(&WatchdogAbortReason::Stalled {
                stall_window_ms: 6_000
            })
        );

        // Non-monotonic timestamp never panics
        assert_eq!(final_cand.step(500, 20 * 1024), WatchdogAction::Continue);
    }

    #[test]
    fn plan_feed_urls_orders_pinned_candidates_and_rejects_ssrf_mirrors() {
        let urls = plan_feed_urls("stable", "macos", None).unwrap();
        assert_eq!(
            urls[0],
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json"
        );
        assert_eq!(
            urls[1],
            "https://cdn.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json"
        );
        assert_eq!(
            urls[2],
            "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json"
        );
        assert!(
            urls[3].starts_with("https://gh-proxy.org/https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json")
        );
        assert!(!urls.iter().any(|u| u.contains("gcore.jsdelivr.net")));

        // Custom mirror array (normalizes missing trailing slash & deduplicates)
        let custom = plan_feed_urls(
            "prerelease",
            "windows",
            Some(r#"["https://ghfast.top", "https://ghfast.top/"]"#),
        )
        .unwrap();
        assert_eq!(custom.len(), 4);
        assert_eq!(
            custom[3],
            "https://ghfast.top/https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json"
        );

        // Empty mirror list yields CDN + raw only
        let no_mirrors = plan_feed_urls("stable", "android", Some("[]")).unwrap();
        assert_eq!(no_mirrors.len(), 3);

        // Rejects invalid channel/platform and SSRF / non-HTTPS / unapproved mirror hosts
        assert!(plan_feed_urls("../evil", "macos", None).is_err());
        assert!(plan_feed_urls("stable", "linux", None).is_err());
        for bad_mirrors in [
            r#"["http://gh-proxy.org/"]"#,
            r#"["https://127.0.0.1/"]"#,
            r#"["https://169.254.169.254/"]"#,
            r#"["https://localhost/"]"#,
            r#"["https://0x7f.0.0.1/"]"#,
            r#"["https://[::1]/"]"#,
            r#"["https://gh-proxy.org:8443/"]"#,
            r#"["https://gh-proxy.org/", "http://evil.invalid/"]"#,
            r#"not-json"#,
        ] {
            assert!(
                plan_feed_urls("stable", "macos", Some(bad_mirrors)).is_err(),
                "plan_feed_urls must reject unsafe mirror config: {bad_mirrors}"
            );
        }
    }

    #[test]
    fn validate_download_url_enforces_pinned_origins_and_explicit_mirror_allowlist() {
        let official = "https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.dmg";
        let mirrored = format!("https://ghfast.top/{official}");

        assert!(validate_download_url(official, None).is_ok());
        assert!(
            validate_download_url(
                "https://objects.githubusercontent.com/github-production-release-asset/42?sig=a%2Fb",
                None
            )
            .is_ok()
        );
        // Mirrored URL rejected when no mirrors authorized
        assert!(validate_download_url(&mirrored, None).is_err());
        // Accepted when explicitly authorized
        assert!(validate_download_url(&mirrored, Some(r#"["https://ghfast.top/"]"#)).is_ok());
        // Rejected when mirror embeds unpinned repo or SSRF target
        assert!(
            validate_download_url(
                "https://ghfast.top/https://github.com/EvilOrg/Vela/releases/download/v1/a.dmg",
                Some(r#"["https://ghfast.top/"]"#)
            )
            .is_err()
        );
        assert!(
            validate_download_url(
                "https://ghfast.top/http://127.0.0.1/secret",
                Some(r#"["https://ghfast.top/"]"#)
            )
            .is_err()
        );
        // Rejected when mirror prefix path does not match
        assert!(
            validate_download_url(
                &format!("https://mirror.example.com/other/{official}"),
                Some(r#"["https://mirror.example.com/gh/"]"#)
            )
            .is_err()
        );
        assert!(
            validate_download_url(
                &format!("https://mirror.example.com/gh/{official}"),
                Some(r#"["https://mirror.example.com/gh/"]"#)
            )
            .is_ok()
        );
        // Bare prefix URLs with no filename/endpoint must be rejected fail-closed
        assert!(validate_download_url("https://github.com/Surfire/Vela/releases/", None).is_err());
        assert!(
            validate_release_url(
                "https://api.github.com/repos/Surfire/Vela/",
                ReleaseUrlKind::Api
            )
            .is_err()
        );
        // Rejected when allowed_mirrors_json contains SSRF host
        assert!(validate_download_url(official, Some(r#"["https://127.0.0.1/"]"#)).is_err());
    }

    #[test]
    fn parse_and_verify_manifest_enforces_ed25519_semver_channel_sha_and_url() {
        let (signer, _) = Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();
        let valid_sha = "A".repeat(64);

        // macOS manifest with `min_macos` + numeric build -> normalized compact JSON
        let mac_json = format!(
            r#"{{"version":"v0.8.2","build":43,"url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.zip","sha256":"{valid_sha}","notes":"Fast release","min_macos":"14.0"}}"#
        );
        let mac_sig = signer.sign_base64(mac_json.as_bytes());
        let normalized =
            parse_and_verify_manifest_with_key(&mac_json, &mac_sig, "stable", "macos", &pub_hex)
                .unwrap();
        let parsed: VerifiedManifest = serde_json::from_str(&normalized).unwrap();
        assert_eq!(parsed.version, "0.8.2");
        assert_eq!(parsed.build, "43");
        assert_eq!(parsed.sha256, "a".repeat(64));
        assert_eq!(parsed.notes, "Fast release");
        assert_eq!(parsed.min_os.as_deref(), Some("14.0"));

        // Android manifest with `version_code` + `min_sdk`
        let android_json = format!(
            r#"{{"version":"0.8.3-rc.1","version_code":44,"url":"https://github.com/Surfire/Vela/releases/download/v0.8.3-rc.1/Vela-0.8.3-rc.1.apk","sha256":"{valid_sha}","notes":"RC1","min_sdk":29}}"#
        );
        let android_sig = signer.sign_base64(android_json.as_bytes());
        // Prerelease rejected on stable channel
        assert!(
            parse_and_verify_manifest_with_key(
                &android_json,
                &android_sig,
                "stable",
                "android",
                &pub_hex
            )
            .is_err()
        );
        // Allowed on prerelease channel
        let android_norm = parse_and_verify_manifest_with_key(
            &android_json,
            &android_sig,
            "prerelease",
            "android",
            &pub_hex,
        )
        .unwrap();
        let android_parsed: VerifiedManifest = serde_json::from_str(&android_norm).unwrap();
        assert_eq!(android_parsed.version, "0.8.3-rc.1");
        assert_eq!(android_parsed.build, "44");
        assert_eq!(android_parsed.min_os.as_deref(), Some("29"));

        // Production entrypoint fails closed when signature doesn't match embedded Vela pubkey
        assert!(parse_and_verify_manifest(&mac_json, &mac_sig, "stable", "macos").is_err());
        assert!(parse_and_verify_manifest(&mac_json, "", "stable", "macos").is_err());

        // Tampered payload fails
        let tampered = mac_json.replace("Fast release", "Tampered");
        assert!(
            parse_and_verify_manifest_with_key(&tampered, &mac_sig, "stable", "macos", &pub_hex)
                .is_err()
        );

        // Signed manifest with untrusted URL or invalid SHA-256 still rejected
        let bad_url_json = format!(
            r#"{{"version":"0.8.2","build":"43","url":"https://evil.example.com/Vela.zip","sha256":"{valid_sha}"}}"#
        );
        let bad_url_sig = signer.sign_base64(bad_url_json.as_bytes());
        assert!(
            parse_and_verify_manifest_with_key(
                &bad_url_json,
                &bad_url_sig,
                "stable",
                "macos",
                &pub_hex
            )
            .is_err()
        );

        let bad_sha_json = r#"{"version":"0.8.2","build":"43","url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela.zip","sha256":"not-hex"}"#;
        let bad_sha_sig = signer.sign_base64(bad_sha_json.as_bytes());
        assert!(
            parse_and_verify_manifest_with_key(
                bad_sha_json,
                &bad_sha_sig,
                "stable",
                "macos",
                &pub_hex
            )
            .is_err()
        );

        // Explicit manifest `"channel"` field compatibility:
        // - `"channel": "stable"` MUST be accepted under BOTH `stable` and `prerelease` (superset)
        // - `"channel": "prerelease"` MUST be rejected under `stable`
        // - Unknown `"channel": "nightly"` MUST be rejected under BOTH `stable` and `prerelease`
        let explicit_stable = format!(
            r#"{{"channel":"stable","version":"0.8.2","build":"43","url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.zip","sha256":"{valid_sha}"}}"#
        );
        let explicit_stable_sig = signer.sign_base64(explicit_stable.as_bytes());
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_stable,
                &explicit_stable_sig,
                "stable",
                "macos",
                &pub_hex
            )
            .is_ok()
        );
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_stable,
                &explicit_stable_sig,
                "prerelease",
                "macos",
                &pub_hex
            )
            .is_ok()
        );

        let explicit_pre = format!(
            r#"{{"channel":"prerelease","version":"0.8.2","build":"43","url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.zip","sha256":"{valid_sha}"}}"#
        );
        let explicit_pre_sig = signer.sign_base64(explicit_pre.as_bytes());
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_pre,
                &explicit_pre_sig,
                "stable",
                "macos",
                &pub_hex
            )
            .is_err()
        );
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_pre,
                &explicit_pre_sig,
                "prerelease",
                "macos",
                &pub_hex
            )
            .is_ok()
        );

        let explicit_nightly = format!(
            r#"{{"channel":"nightly","version":"0.8.2","build":"43","url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.zip","sha256":"{valid_sha}"}}"#
        );
        let explicit_nightly_sig = signer.sign_base64(explicit_nightly.as_bytes());
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_nightly,
                &explicit_nightly_sig,
                "stable",
                "macos",
                &pub_hex
            )
            .is_err()
        );
        assert!(
            parse_and_verify_manifest_with_key(
                &explicit_nightly,
                &explicit_nightly_sig,
                "prerelease",
                "macos",
                &pub_hex
            )
            .is_err()
        );
    }
}
