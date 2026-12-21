//! SemVer 2.0 + Stable/RC channel update checker (`vela-update-windows.json`)
//! backed by shared `vela-domain` (SemVer 2.0, origin-pinned GitHub Releases URL validation,
//! Ed25519 detached manifest signatures) plus SHA-256 streaming & Win32 Authenticode (`WinVerifyTrust`).

use crate::config::UpdateChannel;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
pub use vela_domain::semver::{PreReleaseId, SemVer};
pub use vela_domain::updater::{
    DEFAULT_GITHUB_MIRROR_PREFIXES, GITHUB_RELEASES_URL_PREFIX, UPDATE_FEED_CDN_BASES,
    UPDATE_FEED_CDN_HOSTS, VELA_UPDATE_SIGNING_PUBKEY_HEX, apply_github_mirror_prefix,
    parse_mirrors_manifest, validate_cdn_feed_url, validate_mirror_prefix,
};
use vela_domain::updater::{
    ReleaseUrlKind, validate_release_url, verify_manifest_ed25519, verify_manifest_ed25519_encoded,
};

/// User-Agent header reported to GitHub Releases & update endpoints.
pub const UPDATER_USER_AGENT: &str = concat!("VelaHost-Windows/", env!("CARGO_PKG_VERSION"));

/// Default GitHub Releases manifest feed URL for Windows Vela stable builds.
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://github.com/Surfire/Vela/releases/latest/download/vela-update-windows.json";

/// GitHub Releases API URL used to discover prerelease manifests when `UpdateChannel::Prerelease` is selected.
pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/Surfire/Vela/releases?per_page=10";

/// Trusted GitHub repository path prefix (case-insensitive) for Vela release manifests & binaries.
pub const TRUSTED_GITHUB_REPO_PATH_PREFIX: &str = "/Surfire/Vela/";

/// Trusted GitHub Releases API path prefix (case-insensitive).
pub const TRUSTED_GITHUB_API_PATH_PREFIX: &str = "/repos/Surfire/Vela/";

/// Asset filename published in GitHub Releases for Windows update checks.
pub const WINDOWS_MANIFEST_ASSET_NAME: &str = "vela-update-windows.json";

/// Pinned GitHub Raw update-feed prefix serving Ed25519-signed channel manifests.
pub const GITHUB_RAW_UPDATE_FEED_PREFIX: &str =
    "https://raw.githubusercontent.com/Surfire/Vela/update-feed/";

/// Direct GitHub Raw URL for the Windows stable signed manifest feed (single-hop mirrored in Tier 3,
/// avoiding cross-origin 302 redirects on `releases/latest/download/...` when CDN caches lag).
pub const STABLE_UPDATE_FEED_RAW_URL: &str =
    "https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-stable.json";

/// Direct GitHub Raw URL for the Windows prerelease signed manifest feed (mirrored in Tier 3).
pub const PRERELEASE_UPDATE_FEED_RAW_URL: &str =
    "https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json";

/// Typed security/origin-policy violation returned by URL, redirect, or signature validation.
///
/// Checked via `err.downcast_ref::<SecurityPolicyError>()` (alongside
/// `err.downcast_ref::<vela_domain::DomainError>()`) so policy rejections always fail closed
/// without invoking Tier-2/3 fallback fetchers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityPolicyError(pub String);

impl std::fmt::Display for SecurityPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SecurityPolicyError {}

fn security_policy_err(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(SecurityPolicyError(msg.into()))
}

/// Returns `true` when `err` (or any cause in its chain) represents a typed
/// [`SecurityPolicyError`] or [`vela_domain::DomainError`] security/policy violation.
pub fn is_security_policy_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<SecurityPolicyError>().is_some()
        || err.downcast_ref::<vela_domain::DomainError>().is_some()
        || err.chain().any(|cause| {
            cause.is::<SecurityPolicyError>() || cause.is::<vela_domain::DomainError>()
        })
}

/// Maximum accepted manifest JSON size (256 KiB).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// Maximum accepted `mirrors.json` payload size (64 KiB).
pub const MAX_MIRRORS_JSON_BYTES: usize = 64 * 1024;
/// Maximum accepted detached `.sig` payload size (1 KiB).
pub const MAX_SIGNATURE_BYTES: usize = 1024;
/// Maximum accepted installer download size (256 MiB).
pub const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum manual HTTP redirect hops enforced per WinHTTP request.
pub const MAX_REDIRECT_HOPS: usize = 5;
/// Minimum sustained throughput (100 KiB/s) enforced when untried fallback sources remain.
pub const MIN_DOWNLOAD_BYTES_PER_SEC: u64 = 100 * 1024;
/// Warmup grace window (4.5s) before enforcing the throughput floor.
pub const SPEED_WARMUP_MS: u64 = 4_500;
/// Maximum no-byte stall duration (6.5s) before aborting the current download source.
pub const STALL_TIMEOUT_MS: u64 = 6_500;
/// Sliding window duration (8s) for detecting mid-stream throttling.
pub const SPEED_WINDOW_MS: u64 = 8_000;
/// Bytes read per candidate during concurrent mirror speed probing (64 KiB).
pub const PROBE_SAMPLE_BYTES: usize = 64 * 1024;
/// Grace window after the first mirror probe succeeds before picking the fastest winner.
pub const PROBE_COLLECT_GRACE_MS: u64 = 900;
/// Grace window after the first CDN update manifest arrives to let Direct GitHub or fresher CDN nodes win.
const CDN_FRESHNESS_GRACE: Duration = Duration::from_millis(1_500);
/// Bounded wait for Direct GitHub after all CDN nodes return a stale (up-to-date) manifest.
const STALE_CDN_DIRECT_WAIT: Duration = Duration::from_millis(5_000);
/// In-memory TTL for Ed25519-verified `mirrors.json` (5 minutes).
const MIRROR_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HttpTimeouts {
    resolve_ms: i32,
    connect_ms: i32,
    send_ms: i32,
    receive_ms: i32,
}

const DIRECT_PROBE_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    resolve_ms: 3_000,
    connect_ms: 4_500,
    send_ms: 5_000,
    receive_ms: 6_000,
};
const CDN_PROBE_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    resolve_ms: 3_000,
    connect_ms: 4_500,
    send_ms: 6_000,
    receive_ms: 8_000,
};
const MIRROR_PROBE_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    resolve_ms: 2_500,
    connect_ms: 3_000,
    send_ms: 3_500,
    receive_ms: 4_000,
};
#[cfg(windows)]
const DOWNLOAD_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    resolve_ms: 3_000,
    connect_ms: 5_000,
    send_ms: 8_000,
    receive_ms: 8_000,
};

#[derive(Default)]
struct UpdaterRouteState {
    last_direct_succeeded: Option<bool>,
    last_fastest_mirror: Option<String>,
    cached_mirrors: Option<(Vec<String>, Instant)>,
}

fn route_state() -> &'static Mutex<UpdaterRouteState> {
    static STATE: OnceLock<Mutex<UpdaterRouteState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(UpdaterRouteState::default()))
}

/// Deterministic streaming throughput & stall watchdog.
/// Enforces `min_throughput_bytes_per_sec` ONLY when `enforce_min_throughput` is true (i.e. untried
/// fallback sources still exist), so slow-network users always complete on the final candidate.
#[derive(Clone, Debug)]
pub struct DownloadSpeedWatchdog {
    started_at_ms: u64,
    last_byte_at_ms: u64,
    window_start_ms: u64,
    window_bytes: u64,
    total_bytes: u64,
    min_throughput_bytes_per_sec: u64,
    warmup_ms: u64,
    stall_timeout_ms: u64,
    window_reset_ms: u64,
    enforce_min_throughput: bool,
}

impl DownloadSpeedWatchdog {
    pub fn new(started_at_ms: u64, enforce_min_throughput: bool) -> Self {
        Self::with_params(
            started_at_ms,
            MIN_DOWNLOAD_BYTES_PER_SEC,
            SPEED_WARMUP_MS,
            STALL_TIMEOUT_MS,
            SPEED_WINDOW_MS,
            enforce_min_throughput,
        )
    }

    pub fn with_params(
        started_at_ms: u64,
        min_throughput_bytes_per_sec: u64,
        warmup_ms: u64,
        stall_timeout_ms: u64,
        window_reset_ms: u64,
        enforce_min_throughput: bool,
    ) -> Self {
        Self {
            started_at_ms,
            last_byte_at_ms: started_at_ms,
            window_start_ms: started_at_ms,
            window_bytes: 0,
            total_bytes: 0,
            min_throughput_bytes_per_sec,
            warmup_ms,
            stall_timeout_ms,
            window_reset_ms,
            enforce_min_throughput,
        }
    }

    pub fn on_chunk(&mut self, now_ms: u64, bytes_read: usize) -> Option<String> {
        if bytes_read > 0 {
            self.last_byte_at_ms = now_ms;
            let n = bytes_read as u64;
            self.total_bytes = self.total_bytes.saturating_add(n);
            self.window_bytes = self.window_bytes.saturating_add(n);
        }
        self.evaluate(now_ms)
    }

    pub fn evaluate(&mut self, now_ms: u64) -> Option<String> {
        let stalled_ms = now_ms.saturating_sub(self.last_byte_at_ms);
        if stalled_ms >= self.stall_timeout_ms {
            return Some(format!(
                "download stalled for {}s",
                self.stall_timeout_ms / 1000
            ));
        }
        if !self.enforce_min_throughput {
            return None;
        }
        let elapsed_total = now_ms.saturating_sub(self.started_at_ms);
        if elapsed_total < self.warmup_ms {
            return None;
        }
        let window_elapsed = now_ms.saturating_sub(self.window_start_ms).max(1);
        if window_elapsed >= self.warmup_ms {
            let rate = self.window_bytes.saturating_mul(1000) / window_elapsed;
            if rate < self.min_throughput_bytes_per_sec {
                return Some(format!("download too slow ({} KB/s)", rate / 1024));
            }
            if window_elapsed >= self.window_reset_ms {
                let half = self.warmup_ms / 2;
                self.window_start_ms = now_ms.saturating_sub(half);
                self.window_bytes = rate.saturating_mul(half) / 1000;
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadCandidate {
    pub id: String,
    pub label: String,
    pub url: String,
    pub is_direct: bool,
    pub mirror_prefix: Option<String>,
    pub policy: FetchOriginPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeScore {
    pub candidate_id: String,
    pub bytes_per_sec: u64,
    pub elapsed_ms: u64,
}

pub fn build_download_candidates(
    release_url: &str,
    mirrors: &[String],
    prefer_mirrors: bool,
    last_fastest_mirror: Option<&str>,
) -> Vec<DownloadCandidate> {
    let direct = DownloadCandidate {
        id: "direct".to_string(),
        label: "GitHub".to_string(),
        url: release_url.to_string(),
        is_direct: true,
        mirror_prefix: None,
        policy: FetchOriginPolicy::DirectDownload,
    };
    let mut mirror_candidates = Vec::new();
    if is_official_github_release_url(release_url) {
        for prefix in mirrors {
            let Ok(mirror_url) = apply_github_mirror_prefix(prefix, release_url) else {
                continue;
            };
            let Ok(parsed_prefix) = parse_https_parts(prefix) else {
                continue;
            };
            mirror_candidates.push(DownloadCandidate {
                id: prefix.clone(),
                label: parsed_prefix.host.clone(),
                url: mirror_url,
                is_direct: false,
                mirror_prefix: Some(prefix.clone()),
                policy: FetchOriginPolicy::Mirror {
                    host: parsed_prefix.host,
                },
            });
        }
    }
    if let Some(best) = last_fastest_mirror
        && let Some(pos) = mirror_candidates
            .iter()
            .position(|c| c.mirror_prefix.as_deref() == Some(best))
    {
        let favored = mirror_candidates.remove(pos);
        mirror_candidates.insert(0, favored);
    }
    if prefer_mirrors && !mirror_candidates.is_empty() {
        mirror_candidates.push(direct);
        mirror_candidates
    } else {
        let mut out = Vec::with_capacity(mirror_candidates.len() + 1);
        out.push(direct);
        out.extend(mirror_candidates);
        out
    }
}

pub fn rank_candidates_with_probe_scores(
    candidates: Vec<DownloadCandidate>,
    scores: &std::collections::HashMap<String, ProbeScore>,
    failed_ids: &std::collections::HashSet<String>,
) -> Vec<DownloadCandidate> {
    if scores.is_empty() && failed_ids.is_empty() {
        return candidates;
    }
    let mut passed: Vec<DownloadCandidate> = candidates
        .iter()
        .filter(|c| scores.contains_key(&c.id))
        .cloned()
        .collect();
    passed.sort_by(|a, b| {
        let sa = scores.get(&a.id).map(|s| s.bytes_per_sec).unwrap_or(0);
        let sb = scores.get(&b.id).map(|s| s.bytes_per_sec).unwrap_or(0);
        sb.cmp(&sa)
    });
    let unprobed: Vec<DownloadCandidate> = candidates
        .iter()
        .filter(|c| !scores.contains_key(&c.id) && !failed_ids.contains(&c.id))
        .cloned()
        .collect();
    let failed: Vec<DownloadCandidate> = candidates
        .iter()
        .filter(|c| failed_ids.contains(&c.id) && !scores.contains_key(&c.id))
        .cloned()
        .collect();
    passed.into_iter().chain(unprobed).chain(failed).collect()
}

/// Origin policy enforced on EVERY initial request and EVERY HTTP redirect hop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOriginPolicy {
    /// Direct GitHub Releases API (`api.github.com/repos/Surfire/Vela/...`).
    DirectApi,
    /// Direct GitHub Releases downloads (`github.com/Surfire/Vela/releases/...`, `objects/release-assets.githubusercontent.com`).
    DirectDownload,
    /// Allowlisted jsDelivr CDN serving Vela's Ed25519-signed `update-feed` branch.
    CdnFeed,
    /// Validated HTTPS mirror host (plus direct GitHub release hosts on final redirect).
    Mirror { host: String },
    /// Loopback HTTP/HTTPS only (unit tests).
    LoopbackTest,
}

/// Windows release manifest (`vela-update-windows.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub build: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe_sha256: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub min_windows: Option<String>,
    /// Optional detached manifest signature (base64/hex) for signed-manifest verification readiness.
    #[serde(default)]
    pub signature: Option<String>,
    /// Optional expected Authenticode signer certificate SHA-256 thumbprint.
    #[serde(default)]
    pub signer_thumbprint: Option<String>,
}

impl WindowsReleaseManifest {
    /// Returns `true` when this manifest carries a complete portable ZIP + extracted `vela-win.exe`
    /// digest tuple suitable for zero-UAC silent binary replacement.
    pub fn has_verified_portable_payload(&self) -> bool {
        self.portable_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
            && self
                .portable_sha256
                .as_deref()
                .is_some_and(|h| normalize_sha256_hex(h).is_ok())
            && self
                .exe_sha256
                .as_deref()
                .is_some_and(|h| normalize_sha256_hex(h).is_ok())
    }

    /// Returns `true` when `url` (and `portable_url`, if present) strictly point to Vela's
    /// official GitHub Releases origin.
    pub fn has_official_github_release_urls(&self) -> bool {
        is_official_github_release_url(&self.url)
            && self
                .portable_url
                .as_deref()
                .is_none_or(is_official_github_release_url)
    }
}

/// Outcome of verifying a Windows installer PE binary with Win32 `WinVerifyTrust`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticodeStatus {
    /// Binary has a valid Authenticode signature chaining to a trusted root.
    Valid,
    /// Binary carries no Authenticode signature (e.g. unsigned local/OSS build).
    Unsigned,
    /// Binary has an invalid, revoked, untrusted, or tampered Authenticode signature.
    Invalid { status_code: i32 },
    /// Verification is unavailable on non-Windows hosts.
    Unsupported,
}

/// Outcome of comparing the running version against the fetched release feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum UpdateCheckOutcome {
    Available { manifest: WindowsReleaseManifest },
    UpToDate { current: String, latest: String },
    Error { message: String },
}

/// Parses a strict SemVer 2.0.0 string (`major.minor.patch[-pre][+build]`, optional leading `v`)
/// via the shared `vela-domain` parser.
pub fn parse_semver(raw: &str) -> Result<SemVer> {
    SemVer::parse(raw).map_err(|err| anyhow::anyhow!("{err}"))
}

/// Returns `true` when `(candidate, candidate_build)` is strictly newer than
/// `(current, current_build)` per shared `vela-domain` SemVer 2.0 + build-number tiebreak.
pub fn is_newer_release(
    candidate: &str,
    candidate_build: Option<&str>,
    current: &str,
    current_build: Option<&str>,
) -> bool {
    let parse_build = |raw: Option<&str>| raw.and_then(|s| s.trim().parse::<u64>().ok());
    vela_domain::is_newer_release(
        current,
        parse_build(current_build),
        candidate,
        parse_build(candidate_build),
    )
    .unwrap_or(false)
}

/// Returns `true` when `candidate` is strictly newer than `current` per shared `vela-domain` SemVer 2.0.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    is_newer_release(candidate, None, current, None)
}

/// Validated download URL parts for WinHTTP transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedDownloadUrl {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Returns `true` when `host` is a loopback test address (`127.0.0.1`, `localhost`, `[::1]`).
fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "[::1]"
}

/// Returns `true` when `(host, path_and_query)` belongs to the pinned GitHub Releases origins
/// enforced by shared `vela-domain` (`github.com/Surfire/Vela/releases/...`,
/// `api.github.com/repos/Surfire/Vela/...`, `objects.githubusercontent.com/...`,
/// `release-assets.githubusercontent.com/...`).
pub fn is_pinned_release_origin(host: &str, path_and_query: &str) -> bool {
    let url = format!("https://{host}{path_and_query}");
    validate_release_url(&url, ReleaseUrlKind::Download).is_ok()
        || validate_release_url(&url, ReleaseUrlKind::Api).is_ok()
}

/// Enforces HTTPS + trusted GitHub Releases host pinning via shared `vela-domain`
/// (or loopback HTTP/HTTPS in test mode), rejecting embedded credentials, path traversal,
/// custom ports, and untrusted download hosts.
pub fn validate_download_url(raw: &str, allow_loopback_http: bool) -> Result<ValidatedDownloadUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(security_policy_err(
            "download URL must be non-empty without whitespace",
        ));
    }
    let (is_https, rest, default_port) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r, 443u16)
    } else if allow_loopback_http && let Some(r) = trimmed.strip_prefix("http://") {
        (false, r, 80u16)
    } else {
        return Err(security_policy_err("download URL must use https://"));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.contains('@') || authority.contains('%') {
        return Err(security_policy_err(
            "download URL cannot include userinfo credentials or percent-encoding",
        ));
    }
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let parsed_port: u16 = p
            .parse()
            .map_err(|_| security_policy_err("invalid port in download URL"))?;
        (h.to_string(), parsed_port)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(security_policy_err("download URL missing host"));
    }
    let loopback = is_loopback_host(&host);
    if !is_https {
        if !loopback {
            return Err(security_policy_err(
                "plain HTTP is only permitted for loopback in tests",
            ));
        }
    } else if !(allow_loopback_http && loopback) {
        let kind = if host.eq_ignore_ascii_case("api.github.com") {
            ReleaseUrlKind::Api
        } else {
            ReleaseUrlKind::Download
        };
        validate_release_url(trimmed, kind)?;
    }

    Ok(ValidatedDownloadUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

/// Returns `true` when `url` is strictly HTTPS on `raw.githubusercontent.com` under Vela's
/// pinned `/Surfire/Vela/update-feed/` branch with no userinfo, custom port, percent-encoding,
/// or `.`/`..` path traversal segments.
pub fn is_pinned_raw_update_feed_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return false;
    }
    let Ok(parts) = parse_https_parts(trimmed) else {
        return false;
    };
    if !parts.host.eq_ignore_ascii_case("raw.githubusercontent.com") {
        return false;
    }
    let path_only = parts
        .path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(&parts.path_and_query);
    if path_only.contains('%') || path_only.split('/').any(|seg| seg == "." || seg == "..") {
        return false;
    }
    let lower = path_only.to_ascii_lowercase();
    let prefix = "/surfire/vela/update-feed/";
    lower.starts_with(prefix) && lower.len() > prefix.len()
}

/// Rewrites an official `https://github.com/Surfire/Vela/releases/...` URL or a pinned
/// `https://raw.githubusercontent.com/Surfire/Vela/update-feed/...` URL through a validated
/// HTTPS mirror prefix.
pub fn apply_mirror_prefix_for_update_url(mirror_prefix: &str, target_url: &str) -> Result<String> {
    let prefix = validate_mirror_prefix(mirror_prefix)?;
    let trimmed = target_url.trim();
    if is_official_github_release_url(trimmed) {
        return Ok(apply_github_mirror_prefix(&prefix, trimmed)?);
    }
    if is_pinned_raw_update_feed_url(trimmed) {
        return Ok(format!("{prefix}{trimmed}"));
    }
    Err(security_policy_err(
        "only official GitHub Releases or pinned raw update-feed URLs may be mirrored",
    ))
}

/// Validates `raw` against an explicit [`FetchOriginPolicy`] (enforced on both the initial
/// request and every manual HTTP `Location` redirect hop in WinHTTP).
pub fn validate_url_for_policy(
    raw: &str,
    policy: &FetchOriginPolicy,
) -> Result<ValidatedDownloadUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return Err(security_policy_err(
            "URL must be non-empty without whitespace, control, or backslash characters",
        ));
    }

    match policy {
        FetchOriginPolicy::DirectApi => {
            validate_release_url(trimmed, ReleaseUrlKind::Api)?;
            parse_https_parts(trimmed)
        }
        FetchOriginPolicy::DirectDownload => {
            validate_release_url(trimmed, ReleaseUrlKind::Download)?;
            parse_https_parts(trimmed)
        }
        FetchOriginPolicy::CdnFeed => {
            validate_cdn_feed_url(trimmed)?;
            let parts = parse_https_parts(trimmed)?;
            let path_only = parts
                .path_and_query
                .split(['?', '#'])
                .next()
                .unwrap_or(&parts.path_and_query);
            let prefix = "/gh/surfire/vela@update-feed/";
            if path_only.to_ascii_lowercase().len() <= prefix.len() {
                return Err(security_policy_err(
                    "CDN feed URL must include a manifest filename under /gh/Surfire/Vela@update-feed/",
                ));
            }
            Ok(parts)
        }
        FetchOriginPolicy::Mirror { host: allowed_host } => {
            let parts = parse_https_parts(trimmed)?;
            let is_mirror_host = parts.host.eq_ignore_ascii_case(allowed_host);
            let is_direct_release = validate_release_url(trimmed, ReleaseUrlKind::Download).is_ok();
            let is_pinned_raw_feed = is_pinned_raw_update_feed_url(trimmed);
            if !(is_mirror_host || is_direct_release || is_pinned_raw_feed) {
                return Err(security_policy_err(format!(
                    "redirected mirror URL host '{}' is neither mirror '{}' nor pinned GitHub release/update-feed origin",
                    parts.host, allowed_host
                )));
            }
            let path_only = parts
                .path_and_query
                .split(['?', '#'])
                .next()
                .unwrap_or(&parts.path_and_query);
            if path_only.len() <= 1
                || path_only.contains('%')
                || path_only.split('/').any(|seg| seg == ".." || seg == ".")
            {
                return Err(security_policy_err(
                    "mirror URL must contain a non-empty path without percent-encoding or '.'/'..' traversal segments",
                ));
            }
            if is_mirror_host && let Some(scheme_sep) = parts.path_and_query.find("://") {
                let prefix_before = &parts.path_and_query[..scheme_sep];
                let scheme_start = prefix_before.rfind('/').map(|i| i + 1).unwrap_or(0);
                let embedded_url = &parts.path_and_query[scheme_start..];
                if !embedded_url.starts_with("https://")
                    || embedded_url["https://".len()..].contains("://")
                {
                    return Err(security_policy_err(
                        "mirror embedded upstream URL must use a single https:// scheme",
                    ));
                }
                if !(is_official_github_release_url(embedded_url)
                    || is_pinned_raw_update_feed_url(embedded_url))
                {
                    return Err(security_policy_err(
                        "mirror embedded upstream URL is not in pinned Vela GitHub release or update-feed allowlist",
                    ));
                }
            }
            Ok(parts)
        }
        FetchOriginPolicy::LoopbackTest => validate_download_url(trimmed, true),
    }
}

fn parse_https_parts(trimmed: &str) -> Result<ValidatedDownloadUrl> {
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| security_policy_err("URL must use https://"))?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains('%') {
        return Err(security_policy_err(
            "URL authority must be non-empty and must not contain userinfo or percent-encoding",
        ));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, "443")) => (h.to_string(), 443u16),
        Some(_) => return Err(security_policy_err("custom ports are not permitted")),
        None => (authority.to_string(), 443u16),
    };
    if host.is_empty() {
        return Err(security_policy_err("URL missing host"));
    }
    Ok(ValidatedDownloadUrl {
        is_https: true,
        host,
        port,
        path_and_query,
    })
}

/// Resolves an HTTP `Location` redirect header relative to `current_url` and strictly validates
/// the resulting target against `policy`.
pub fn resolve_redirect_url(
    current_url: &str,
    location: &str,
    policy: &FetchOriginPolicy,
) -> Result<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err(security_policy_err("empty redirect Location header"));
    }
    let resolved = if loc.starts_with("https://") || loc.starts_with("http://") {
        loc.to_string()
    } else if loc.starts_with('/') {
        let cur = validate_url_for_policy(current_url, policy)?;
        let scheme = if cur.is_https { "https" } else { "http" };
        if (cur.is_https && cur.port == 443) || (!cur.is_https && cur.port == 80) {
            format!("{scheme}://{}{loc}", cur.host)
        } else {
            format!("{scheme}://{}:{}{loc}", cur.host, cur.port)
        }
    } else {
        return Err(security_policy_err(format!(
            "unsupported relative redirect Location '{loc}'"
        )));
    };
    validate_url_for_policy(&resolved, policy)?;
    Ok(resolved)
}

/// Returns `true` when `url` is strictly under Vela's official GitHub Releases path.
pub fn is_official_github_release_url(url: &str) -> bool {
    validate_release_url(url, ReleaseUrlKind::Download).is_ok()
        && url
            .trim()
            .to_ascii_lowercase()
            .starts_with(&GITHUB_RELEASES_URL_PREFIX.to_ascii_lowercase())
}

/// Validates and normalizes a 64-character lowercase SHA-256 hex digest.
pub fn normalize_sha256_hex(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(
        trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()),
        "SHA-256 must be 64 hexadecimal characters"
    );
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates and normalizes an Authenticode leaf certificate SHA-256 thumbprint
/// (allowing optional `:` separators or whitespace, requiring 64 hex characters).
pub fn normalize_signer_thumbprint(raw: &str) -> Result<String> {
    let compact: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != ':')
        .collect();
    ensure!(
        compact.len() == 64 && compact.bytes().all(|b| b.is_ascii_hexdigit()),
        "signer_thumbprint must be 64 hexadecimal SHA-256 characters"
    );
    Ok(compact.to_ascii_lowercase())
}

/// Constant-time byte-slice equality comparison for cryptographic digests and certificate thumbprints.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Computes lowercase SHA-256 hex of an in-memory buffer via shared `vela-domain`.
pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    vela_domain::sha256_hex(bytes)
}

/// Verifies a hex- or base64-encoded Ed25519 detached update manifest signature using shared
/// `vela-domain` (`ring::signature::ED25519`).
pub fn verify_manifest_ed25519_signature(
    public_key_encoded: &str,
    manifest_bytes: &[u8],
    signature_encoded: &str,
) -> Result<()> {
    verify_manifest_ed25519_encoded(public_key_encoded, manifest_bytes, signature_encoded)?;
    Ok(())
}

/// Verifies a raw 64-byte Ed25519 detached update manifest signature using a 32-byte public key.
pub fn verify_manifest_ed25519_raw(
    public_key_32: &[u8],
    manifest_bytes: &[u8],
    signature_64: &[u8],
) -> Result<()> {
    verify_manifest_ed25519(public_key_32, manifest_bytes, signature_64)?;
    Ok(())
}

/// Computes lowercase SHA-256 hex by streaming a file from disk (never buffers large installers).
pub fn sha256_hex_file(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open file for SHA-256: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok((total, out))
}

/// Verifies a downloaded file's exact SHA-256 (and optional expected byte size).
pub fn verify_file_sha256(
    path: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<()> {
    let expected = normalize_sha256_hex(expected_sha256)?;
    let (actual_size, actual_hex) = sha256_hex_file(path)?;
    if let Some(size) = expected_size {
        ensure!(
            actual_size == size,
            "installer size mismatch: expected {size} bytes, got {actual_size}"
        );
    }
    ensure!(
        actual_hex == expected,
        "installer SHA-256 mismatch: expected {expected}, got {actual_hex}"
    );
    Ok(())
}

/// Verifies a PE file's Windows Authenticode signature via Win32 `WinVerifyTrust` and, when valid,
/// extracts the verified leaf signer certificate's lowercase SHA-256 thumbprint BEFORE releasing
/// `hWVTStateData` via `WTD_STATEACTION_CLOSE` (zero TOCTOU between verification and cert read).
pub fn verify_authenticode_signature_with_thumbprint(
    path: &Path,
) -> Result<(AuthenticodeStatus, Option<String>)> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{
            FreeLibrary, GetLastError, HANDLE, HMODULE, HWND, TRUST_E_NOSIGNATURE,
        };
        use windows::Win32::Security::WinTrust::{
            CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
            WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE,
            WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain, WinVerifyTrust,
        };
        use windows::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        use windows::core::{BOOL, PCWSTR, s, w};

        const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B_0001_u32 as i32;
        const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B_0003_u32 as i32;

        struct WinTrustLibGuard(HMODULE);
        impl Drop for WinTrustLibGuard {
            fn drop(&mut self) {
                if !self.0.is_invalid() {
                    unsafe {
                        let _ = FreeLibrary(self.0);
                    }
                }
            }
        }

        // `WTHelperProvDataFromStateData` and `WTHelperGetProvSignerFromChain` are resolved
        // dynamically from System32 `wintrust.dll` so we extract the verified leaf signer cert
        // directly from `hWVTStateData` (zero TOCTOU) without requiring extra `windows` crate
        // Catalog/Sip features.
        fn extract_leaf_signer_sha256_win32(state_data: HANDLE) -> Option<String> {
            if state_data.is_invalid() {
                return None;
            }
            let module =
                unsafe { LoadLibraryExW(w!("wintrust.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                    .ok()?;
            let _lib_guard = WinTrustLibGuard(module);
            let prov_data_proc =
                unsafe { GetProcAddress(module, s!("WTHelperProvDataFromStateData")) }?;
            let prov_signer_proc =
                unsafe { GetProcAddress(module, s!("WTHelperGetProvSignerFromChain")) }?;

            type ProvDataFn = unsafe extern "system" fn(HANDLE) -> *mut core::ffi::c_void;
            type ProvSignerFn = unsafe extern "system" fn(
                *mut core::ffi::c_void,
                u32,
                BOOL,
                u32,
            ) -> *mut CRYPT_PROVIDER_SGNR;
            let prov_data_fn: ProvDataFn = unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, ProvDataFn>(
                    prov_data_proc,
                )
            };
            let prov_signer_fn: ProvSignerFn = unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, ProvSignerFn>(
                    prov_signer_proc,
                )
            };

            let prov_data = unsafe { prov_data_fn(state_data) };
            if prov_data.is_null() {
                return None;
            }
            let signer = unsafe { prov_signer_fn(prov_data, 0, BOOL(0), 0) };
            if signer.is_null() {
                return None;
            }
            let prov_cert = unsafe { WTHelperGetProvCertFromChain(signer, 0) };
            if prov_cert.is_null() {
                return None;
            }
            let cert_ctx = unsafe { (*prov_cert).pCert };
            if cert_ctx.is_null() {
                return None;
            }
            let pb = unsafe { (*cert_ctx).pbCertEncoded };
            let cb = unsafe { (*cert_ctx).cbCertEncoded } as usize;
            if pb.is_null() || cb == 0 || cb > 256 * 1024 {
                return None;
            }
            let der = unsafe { std::slice::from_raw_parts(pb, cb) };
            Some(sha256_hex_bytes(der))
        }

        ensure!(
            path.is_file(),
            "Authenticode target file does not exist: {}",
            path.display()
        );
        let path_w: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR::from_raw(path_w.as_ptr()),
            hFile: HANDLE::default(),
            pgKnownSubject: std::ptr::null_mut(),
        };
        let mut trust_data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            ..Default::default()
        };
        let mut action_guid = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let invalid_hwnd = HWND((-1isize) as *mut core::ffi::c_void);

        let status =
            unsafe { WinVerifyTrust(invalid_hwnd, &mut action_guid, (&raw mut trust_data).cast()) };
        let last_err = unsafe { GetLastError().0 as i32 };
        let leaf_thumbprint = if status == 0 {
            extract_leaf_signer_sha256_win32(trust_data.hWVTStateData)
        } else {
            None
        };

        // Always release WinTrust state data before returning.
        trust_data.dwStateAction = WTD_STATEACTION_CLOSE;
        let _ =
            unsafe { WinVerifyTrust(invalid_hwnd, &mut action_guid, (&raw mut trust_data).cast()) };

        if status == 0 {
            Ok((AuthenticodeStatus::Valid, leaf_thumbprint))
        } else if status == TRUST_E_NOSIGNATURE.0
            && (last_err == 0
                || last_err == TRUST_E_NOSIGNATURE.0
                || last_err == TRUST_E_SUBJECT_FORM_UNKNOWN
                || last_err == TRUST_E_PROVIDER_UNKNOWN)
        {
            Ok((AuthenticodeStatus::Unsigned, None))
        } else {
            let code = if status == TRUST_E_NOSIGNATURE.0 && last_err != 0 {
                last_err
            } else {
                status
            };
            Ok((AuthenticodeStatus::Invalid { status_code: code }, None))
        }
    }
    #[cfg(not(windows))]
    {
        ensure!(
            path.is_file(),
            "Authenticode target file does not exist: {}",
            path.display()
        );
        Ok((AuthenticodeStatus::Unsupported, None))
    }
}

/// Verifies a PE file's Windows Authenticode signature via Win32 `WinVerifyTrust`.
///
/// Always frees `hWVTStateData` via `WTD_STATEACTION_CLOSE` regardless of verification result.
pub fn verify_authenticode_signature(path: &Path) -> Result<AuthenticodeStatus> {
    verify_authenticode_signature_with_thumbprint(path).map(|(status, _)| status)
}

/// Verifies a downloaded installer binary against `manifest` (SHA-256 + expected size) and
/// Win32 Authenticode (`WinVerifyTrust`), enforcing constant-time leaf certificate SHA-256
/// thumbprint equality whenever `manifest.signer_thumbprint` is populated.
///
/// Always rejects corrupted/untrusted Authenticode signatures; when `require_authenticode` is
/// `true` or `manifest.signer_thumbprint` is populated, unsigned binaries are also rejected.
pub fn verify_downloaded_installer(
    path: &Path,
    manifest: &WindowsReleaseManifest,
    require_authenticode: bool,
) -> Result<AuthenticodeStatus> {
    verify_downloaded_installer_with_auth_probe(
        path,
        manifest,
        require_authenticode,
        verify_authenticode_signature_with_thumbprint,
    )
}

/// Injectable core of [`verify_downloaded_installer`] allowing host-side unit tests to verify
/// constant-time Authenticode leaf thumbprint pinning across all platforms.
pub fn verify_downloaded_installer_with_auth_probe<F>(
    path: &Path,
    manifest: &WindowsReleaseManifest,
    require_authenticode: bool,
    auth_probe: F,
) -> Result<AuthenticodeStatus>
where
    F: FnOnce(&Path) -> Result<(AuthenticodeStatus, Option<String>)>,
{
    let expected_size = (manifest.size > 0).then_some(manifest.size);
    verify_file_sha256(path, &manifest.sha256, expected_size)?;

    let pinned_thumbprint = match manifest.signer_thumbprint.as_deref() {
        Some(raw) => Some(normalize_signer_thumbprint(raw)?),
        None => None,
    };
    let must_be_signed = require_authenticode || pinned_thumbprint.is_some();
    let (auth, actual_thumbprint) = auth_probe(path)?;
    match auth {
        AuthenticodeStatus::Valid => {
            if let Some(expected_tp) = pinned_thumbprint {
                let actual_raw = actual_thumbprint.ok_or_else(|| {
                    anyhow::anyhow!(
                        "Authenticode verification succeeded but leaf signer certificate thumbprint could not be extracted"
                    )
                })?;
                let actual_tp = normalize_signer_thumbprint(&actual_raw)?;
                ensure!(
                    constant_time_eq(actual_tp.as_bytes(), expected_tp.as_bytes()),
                    "installer Authenticode signer thumbprint mismatch"
                );
            }
            Ok(AuthenticodeStatus::Valid)
        }
        AuthenticodeStatus::Invalid { status_code } => {
            bail!(
                "installer Authenticode verification failed with status 0x{:08x}",
                status_code as u32
            );
        }
        AuthenticodeStatus::Unsigned => {
            if must_be_signed {
                bail!("installer is unsigned but Authenticode signing is required");
            }
            Ok(AuthenticodeStatus::Unsigned)
        }
        AuthenticodeStatus::Unsupported => {
            if must_be_signed {
                bail!("Authenticode verification is unavailable on this platform");
            }
            Ok(AuthenticodeStatus::Unsupported)
        }
    }
}

/// Parses and validates `vela-update-windows.json`.
pub fn parse_release_manifest(
    bytes: &[u8],
    allow_loopback_http: bool,
) -> Result<WindowsReleaseManifest> {
    ensure!(
        bytes.len() <= MAX_MANIFEST_BYTES,
        "release manifest exceeded {MAX_MANIFEST_BYTES} bytes limit"
    );
    let mut manifest: WindowsReleaseManifest =
        serde_json::from_slice(bytes).context("invalid Windows release manifest JSON")?;
    parse_semver(&manifest.version)
        .with_context(|| format!("invalid manifest version '{}'", manifest.version))?;
    manifest.sha256 = normalize_sha256_hex(&manifest.sha256)?;
    if manifest.size > 0 {
        ensure!(
            manifest.size <= MAX_INSTALLER_BYTES,
            "manifest installer size ({}) exceeds limit ({MAX_INSTALLER_BYTES})",
            manifest.size
        );
    }
    validate_download_url(&manifest.url, allow_loopback_http)
        .context("manifest download URL failed security validation")?;
    if let Some(raw_portable_url) = manifest.portable_url.as_deref() {
        let trimmed = raw_portable_url.trim().to_string();
        validate_download_url(&trimmed, allow_loopback_http)
            .context("manifest portable_url failed security validation")?;
        if !allow_loopback_http && !is_official_github_release_url(&trimmed) {
            return Err(security_policy_err(
                "manifest portable_url is not official GitHub release origin",
            ));
        }
        manifest.portable_url = Some(trimmed);
    }
    if let Some(raw_portable_sha) = manifest.portable_sha256.as_deref() {
        manifest.portable_sha256 = Some(
            normalize_sha256_hex(raw_portable_sha).context("invalid manifest portable_sha256")?,
        );
    }
    if let Some(portable_size) = manifest.portable_size {
        ensure!(
            portable_size > 0 && portable_size <= MAX_INSTALLER_BYTES,
            "manifest portable_size ({portable_size}) must be within 1..={MAX_INSTALLER_BYTES}"
        );
    }
    if let Some(raw_exe_sha) = manifest.exe_sha256.as_deref() {
        manifest.exe_sha256 =
            Some(normalize_sha256_hex(raw_exe_sha).context("invalid manifest exe_sha256")?);
    }
    Ok(manifest)
}

#[derive(Deserialize)]
struct GitHubReleaseAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}

#[derive(Deserialize)]
struct GitHubReleaseItem {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

/// Selects the highest-SemVer `vela-update-windows.json` asset URL from GitHub Releases API JSON
/// honoring `channel` (`Stable` skips prereleases; `Prerelease` includes both stable and RC).
pub fn select_manifest_url_from_github_releases(
    api_json: &[u8],
    channel: UpdateChannel,
) -> Result<Option<String>> {
    let releases: Vec<GitHubReleaseItem> =
        serde_json::from_slice(api_json).context("invalid GitHub Releases API JSON")?;

    let mut best: Option<(SemVer, String)> = None;
    for rel in releases {
        if rel.draft {
            continue;
        }
        let Ok(ver) = parse_semver(&rel.tag_name) else {
            continue;
        };
        let is_pre = rel.prerelease || !ver.pre_release.is_empty();
        if channel == UpdateChannel::Stable && is_pre {
            continue;
        }
        let Some(asset) = rel
            .assets
            .iter()
            .find(|a| a.name == WINDOWS_MANIFEST_ASSET_NAME && !a.browser_download_url.is_empty())
        else {
            continue;
        };
        if validate_download_url(&asset.browser_download_url, false).is_err() {
            continue;
        }
        let is_better = match &best {
            None => true,
            Some((best_ver, _)) => ver > *best_ver,
        };
        if is_better {
            best = Some((ver, asset.browser_download_url.clone()));
        }
    }
    Ok(best.map(|(_, url)| url))
}

/// Compares `current_version` against an already-fetched release manifest.
pub fn evaluate_manifest(
    current_version: &str,
    manifest: WindowsReleaseManifest,
) -> UpdateCheckOutcome {
    evaluate_manifest_with_build(current_version, None, manifest)
}

/// Compares `(current_version, current_build)` against an already-fetched release manifest,
/// aligning Windows with macOS and Android `(SemVer, build)` comparison rules.
pub fn evaluate_manifest_with_build(
    current_version: &str,
    current_build: Option<&str>,
    manifest: WindowsReleaseManifest,
) -> UpdateCheckOutcome {
    if parse_semver(current_version).is_err() {
        return UpdateCheckOutcome::Error {
            message: format!("invalid current version '{current_version}'"),
        };
    }
    let cand_build = (!manifest.build.trim().is_empty()).then_some(manifest.build.as_str());
    if is_newer_release(
        &manifest.version,
        cand_build,
        current_version,
        current_build,
    ) {
        UpdateCheckOutcome::Available { manifest }
    } else {
        UpdateCheckOutcome::UpToDate {
            current: current_version.to_string(),
            latest: manifest.version,
        }
    }
}

/// Checks GitHub Releases (with 3-tier domestic fallback: Direct GitHub -> Signed jsDelivr CDN
/// -> Signed Mirrors) for a newer Windows host version using native WinHTTP on Windows.
pub fn check_for_updates(current_version: &str, channel: UpdateChannel) -> UpdateCheckOutcome {
    check_for_updates_with_build(current_version, None, channel)
}

/// Build-number-aware update check matching macOS/Android `(SemVer, build)` comparison.
pub fn check_for_updates_with_build(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
) -> UpdateCheckOutcome {
    match check_for_updates_inner(current_version, current_build, channel) {
        Ok(outcome) => outcome,
        Err(err) => UpdateCheckOutcome::Error {
            message: err.to_string(),
        },
    }
}

/// Verifies a raw manifest payload + optional detached `.sig` against `public_key_hex`.
/// When `require_signature` is `true` (all CDN & mirror paths), missing or invalid signatures
/// strictly fail closed.
pub fn parse_and_verify_manifest(
    manifest_bytes: &[u8],
    detached_sig_bytes: Option<&[u8]>,
    public_key_hex: &str,
    require_signature: bool,
    allow_loopback_http: bool,
) -> Result<WindowsReleaseManifest> {
    let manifest = parse_release_manifest(manifest_bytes, allow_loopback_http)?;
    if let Some(sig_bytes) = detached_sig_bytes {
        let sig_text = std::str::from_utf8(sig_bytes)
            .context("detached .sig file is not valid UTF-8")?
            .trim();
        ensure!(!sig_text.is_empty(), "detached .sig file is empty");
        verify_manifest_ed25519_signature(public_key_hex, manifest_bytes, sig_text)
            .context("manifest Ed25519 detached signature verification failed")?;
    } else if require_signature {
        bail!("manifest is missing required detached Ed25519 signature");
    }
    Ok(manifest)
}

enum DirectCheckFailure {
    /// Transport/HTTP availability error (e.g. timeout, network failure, missing `.sig` 404,
    /// or empty prerelease Releases API): MUST reject Tier 1 (never accept unsigned) and allow
    /// failover to strictly signed CDN/mirrors.
    Transport(anyhow::Error),
    /// Cryptographic verification failure or URL/redirect policy violation: fail closed immediately.
    Security(anyhow::Error),
}

enum RaceMsg {
    Direct(std::result::Result<UpdateCheckOutcome, DirectCheckFailure>),
    Cdn(Result<UpdateCheckOutcome>),
}

fn is_manifest_newer_than(
    candidate: &WindowsReleaseManifest,
    incumbent: &WindowsReleaseManifest,
) -> bool {
    let Ok(cand_ver) = parse_semver(&candidate.version) else {
        return false;
    };
    let Ok(inc_ver) = parse_semver(&incumbent.version) else {
        return true;
    };
    match cand_ver.cmp(&inc_ver) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => {
            let cand_build = candidate.build.trim().parse::<u64>().unwrap_or(0);
            let inc_build = incumbent.build.trim().parse::<u64>().unwrap_or(0);
            cand_build > inc_build
        }
    }
}

fn merge_update_outcome(
    incumbent: Option<UpdateCheckOutcome>,
    incoming: UpdateCheckOutcome,
) -> UpdateCheckOutcome {
    let Some(current) = incumbent else {
        return incoming;
    };
    match (current, incoming) {
        (
            UpdateCheckOutcome::Available { manifest: inc_m },
            UpdateCheckOutcome::Available { manifest: new_m },
        ) => {
            if is_manifest_newer_than(&new_m, &inc_m) {
                UpdateCheckOutcome::Available { manifest: new_m }
            } else {
                UpdateCheckOutcome::Available { manifest: inc_m }
            }
        }
        (UpdateCheckOutcome::Available { manifest }, _) => {
            UpdateCheckOutcome::Available { manifest }
        }
        (_, UpdateCheckOutcome::Available { manifest }) => {
            UpdateCheckOutcome::Available { manifest }
        }
        (
            UpdateCheckOutcome::UpToDate {
                current: cur,
                latest: inc_latest,
            },
            UpdateCheckOutcome::UpToDate {
                latest: new_latest, ..
            },
        ) => {
            let pick_new = match (parse_semver(&new_latest), parse_semver(&inc_latest)) {
                (Ok(n), Ok(o)) => n > o,
                (Ok(_), Err(_)) => true,
                _ => false,
            };
            UpdateCheckOutcome::UpToDate {
                current: cur,
                latest: if pick_new { new_latest } else { inc_latest },
            }
        }
        (inc, _) => inc,
    }
}

fn race_update_check_channel(
    rx: &std::sync::mpsc::Receiver<RaceMsg>,
    has_direct: bool,
    cdn_count: usize,
    overall_timeout: Duration,
    cdn_freshness_grace: Duration,
    stale_direct_wait: Duration,
) -> Result<(UpdateCheckOutcome, bool)> {
    let overall_deadline = Instant::now() + overall_timeout;
    let mut grace_deadline: Option<Instant> = None;
    let mut remaining_direct = usize::from(has_direct);
    let mut remaining_cdn = cdn_count;
    let mut best: Option<UpdateCheckOutcome> = None;
    let mut direct_err: Option<anyhow::Error> = None;
    let mut last_err: Option<anyhow::Error> = None;

    while remaining_direct + remaining_cdn > 0 {
        let now = Instant::now();
        let active_deadline = match grace_deadline {
            Some(gd) => gd.min(overall_deadline),
            None => overall_deadline,
        };
        if now >= active_deadline {
            break;
        }
        let wait = active_deadline.saturating_duration_since(now);
        let Ok(msg) = rx.recv_timeout(wait) else {
            break;
        };
        match msg {
            RaceMsg::Direct(Ok(outcome)) => {
                let merged = merge_update_outcome(best, outcome);
                return Ok((merged, true));
            }
            RaceMsg::Direct(Err(DirectCheckFailure::Security(sec_err))) => {
                return Err(sec_err);
            }
            RaceMsg::Direct(Err(DirectCheckFailure::Transport(err))) => {
                remaining_direct = 0;
                direct_err = Some(err);
            }
            RaceMsg::Cdn(Ok(outcome)) => {
                remaining_cdn = remaining_cdn.saturating_sub(1);
                let merged = merge_update_outcome(best, outcome);
                let has_update = matches!(merged, UpdateCheckOutcome::Available { .. });
                best = Some(merged);
                if has_update && (remaining_direct + remaining_cdn) > 0 {
                    let target = Instant::now() + cdn_freshness_grace;
                    grace_deadline = Some(match grace_deadline {
                        Some(existing) => existing.min(target),
                        None => target,
                    });
                } else if !has_update && remaining_cdn == 0 && remaining_direct > 0 {
                    let target = Instant::now() + stale_direct_wait;
                    grace_deadline = Some(match grace_deadline {
                        Some(existing) => existing.min(target),
                        None => target,
                    });
                }
            }
            RaceMsg::Cdn(Err(err)) => {
                remaining_cdn = remaining_cdn.saturating_sub(1);
                last_err = Some(err);
                if best.is_some()
                    && remaining_cdn == 0
                    && remaining_direct > 0
                    && grace_deadline.is_none()
                {
                    grace_deadline = Some(Instant::now() + stale_direct_wait);
                }
            }
        }
    }

    if let Some(outcome) = best {
        return Ok((outcome, false));
    }
    Err(direct_err
        .or(last_err)
        .unwrap_or_else(|| anyhow::anyhow!("update check timed out across GitHub and CDN feeds")))
}

fn check_for_updates_inner(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    // Concurrent freshness-aware race: Direct GitHub (authoritative) vs Ed25519-signed jsDelivr CDN nodes.
    // Stale CDN cache hits never short-circuit fresher Direct GitHub or sibling CDN responses, and any
    // typed security/policy or Ed25519 signature failure from Direct GitHub fails closed immediately.
    let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
    let ver_direct = current_version.to_string();
    let build_direct = current_build.map(str::to_string);
    let tx_direct = tx.clone();
    std::thread::spawn(move || {
        let _ = tx_direct.send(RaceMsg::Direct(check_direct_github(
            &ver_direct,
            build_direct.as_deref(),
            channel,
        )));
    });

    for &base in UPDATE_FEED_CDN_BASES {
        let ver_cdn = current_version.to_string();
        let build_cdn = current_build.map(str::to_string);
        let tx_cdn = tx.clone();
        std::thread::spawn(move || {
            let _ = tx_cdn.send(RaceMsg::Cdn(check_signed_cdn_feed_from_base(
                base,
                &ver_cdn,
                build_cdn.as_deref(),
                channel,
            )));
        });
    }
    drop(tx);

    match race_update_check_channel(
        &rx,
        true,
        UPDATE_FEED_CDN_BASES.len(),
        Duration::from_secs(10),
        CDN_FRESHNESS_GRACE,
        STALE_CDN_DIRECT_WAIT,
    ) {
        Ok((outcome, true)) => {
            if let Ok(mut guard) = route_state().lock() {
                guard.last_direct_succeeded = Some(true);
            }
            Ok(outcome)
        }
        Ok((outcome, false)) => {
            if let Ok(mut guard) = route_state().lock() {
                guard.last_direct_succeeded = Some(false);
            }
            if matches!(outcome, UpdateCheckOutcome::UpToDate { .. })
                && let Ok(mirror_outcome) =
                    check_signed_mirrors(current_version, current_build, channel)
            {
                return Ok(merge_update_outcome(Some(outcome), mirror_outcome));
            }
            Ok(outcome)
        }
        Err(err) if is_security_policy_error(&err) => Err(err),
        Err(race_err) => {
            // Tier 3: Signed `mirrors.json` + built-in HTTPS proxies (strictly fail-closed Ed25519,
            // channel-aware for both Stable and Prerelease `windows-prerelease.json`).
            if let Ok(outcome) = check_signed_mirrors(current_version, current_build, channel) {
                if let Ok(mut guard) = route_state().lock() {
                    guard.last_direct_succeeded = Some(false);
                }
                return Ok(outcome);
            }
            Err(race_err)
        }
    }
}

#[cfg(test)]
fn check_for_updates_with_fetcher<F>(
    current_version: &str,
    channel: UpdateChannel,
    public_key_hex: &str,
    mut fetch_bytes: F,
) -> Result<UpdateCheckOutcome>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    // Tier 1: Direct GitHub Releases (strictly fail-closed Ed25519; zero silent unsigned fallback).
    match check_direct_github_with_fetcher(
        current_version,
        None,
        channel,
        public_key_hex,
        &mut fetch_bytes,
    ) {
        Ok(outcome) => Ok(outcome),
        Err(DirectCheckFailure::Security(sec_err)) => Err(sec_err),
        Err(DirectCheckFailure::Transport(direct_err)) => {
            // Tier 2: jsDelivr CDN signed `update-feed` branch (strictly fail-closed Ed25519, freshest wins).
            let cdn_res = check_signed_cdn_feed_with_fetcher(
                current_version,
                None,
                channel,
                public_key_hex,
                &mut fetch_bytes,
            );
            if let Ok(outcome) = cdn_res {
                if matches!(outcome, UpdateCheckOutcome::Available { .. }) {
                    return Ok(outcome);
                }
                if let Ok(mirror_outcome) = check_signed_mirrors_with_fetcher(
                    current_version,
                    None,
                    channel,
                    public_key_hex,
                    &mut fetch_bytes,
                ) {
                    return Ok(merge_update_outcome(Some(outcome), mirror_outcome));
                }
                return Ok(outcome);
            }
            // Tier 3: Signed `mirrors.json` + built-in HTTPS proxies (strictly fail-closed Ed25519).
            if let Ok(outcome) = check_signed_mirrors_with_fetcher(
                current_version,
                None,
                channel,
                public_key_hex,
                &mut fetch_bytes,
            ) {
                return Ok(outcome);
            }
            Err(direct_err)
        }
    }
}

fn check_direct_github(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
) -> std::result::Result<UpdateCheckOutcome, DirectCheckFailure> {
    let mut fetcher = |url: &str, max_bytes: usize, policy: &FetchOriginPolicy| {
        http_get_bytes_with_policy(url, max_bytes, policy, DIRECT_PROBE_TIMEOUTS)
    };
    check_direct_github_with_fetcher(
        current_version,
        current_build,
        channel,
        VELA_UPDATE_SIGNING_PUBKEY_HEX,
        &mut fetcher,
    )
}

fn check_direct_github_with_fetcher<F>(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
    public_key_hex: &str,
    fetch_bytes: &mut F,
) -> std::result::Result<UpdateCheckOutcome, DirectCheckFailure>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    let manifest_url = match channel {
        UpdateChannel::Stable => DEFAULT_UPDATE_FEED_URL.to_string(),
        UpdateChannel::Prerelease => {
            let api_bytes = fetch_bytes(
                DEFAULT_RELEASES_API_URL,
                1024 * 1024,
                &FetchOriginPolicy::DirectApi,
            )
            .map_err(|err| {
                if is_security_policy_error(&err) {
                    DirectCheckFailure::Security(err)
                } else {
                    DirectCheckFailure::Transport(err)
                }
            })?;
            match select_manifest_url_from_github_releases(&api_bytes, channel)
                .map_err(DirectCheckFailure::Security)?
            {
                Some(url) => url,
                None => {
                    return Err(DirectCheckFailure::Transport(anyhow::anyhow!(
                        "GitHub Releases API returned no matching Windows manifest asset for prerelease channel"
                    )));
                }
            }
        }
    };
    let manifest_bytes = fetch_bytes(
        &manifest_url,
        MAX_MANIFEST_BYTES,
        &FetchOriginPolicy::DirectDownload,
    )
    .map_err(|err| {
        if is_security_policy_error(&err) {
            DirectCheckFailure::Security(err)
        } else {
            DirectCheckFailure::Transport(err)
        }
    })?;
    let sig_url = format!("{manifest_url}.sig");
    let detached_sig =
        fetch_bytes(
            &sig_url,
            MAX_SIGNATURE_BYTES,
            &FetchOriginPolicy::DirectDownload,
        )
        .map_err(|err| {
            if is_security_policy_error(&err) {
                DirectCheckFailure::Security(err)
            } else {
                DirectCheckFailure::Transport(err.context(
                    "direct GitHub detached .sig fetch failed (refusing unsigned manifest)",
                ))
            }
        })?;
    let manifest = parse_and_verify_manifest(
        &manifest_bytes,
        Some(&detached_sig),
        public_key_hex,
        true,
        false,
    )
    .map_err(DirectCheckFailure::Security)?;
    if !manifest.has_official_github_release_urls() {
        return Err(DirectCheckFailure::Security(security_policy_err(
            "direct GitHub manifest download URL is not official GitHub release origin",
        )));
    }
    Ok(evaluate_manifest_with_build(
        current_version,
        current_build,
        manifest,
    ))
}

fn check_signed_cdn_feed_from_base(
    base: &str,
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    let file_name = format!("windows-{}.json", channel.as_str());
    let manifest_url = format!("{base}{file_name}");
    let sig_url = format!("{base}{file_name}.sig");
    let manifest_bytes = http_get_bytes_with_policy(
        &manifest_url,
        MAX_MANIFEST_BYTES,
        &FetchOriginPolicy::CdnFeed,
        CDN_PROBE_TIMEOUTS,
    )?;
    let sig_bytes = http_get_bytes_with_policy(
        &sig_url,
        MAX_SIGNATURE_BYTES,
        &FetchOriginPolicy::CdnFeed,
        CDN_PROBE_TIMEOUTS,
    )?;
    let manifest = parse_and_verify_manifest(
        &manifest_bytes,
        Some(&sig_bytes),
        VELA_UPDATE_SIGNING_PUBKEY_HEX,
        true,
        false,
    )?;
    if !manifest.has_official_github_release_urls() {
        return Err(security_policy_err(
            "CDN manifest download URL is not official GitHub",
        ));
    }
    Ok(evaluate_manifest_with_build(
        current_version,
        current_build,
        manifest,
    ))
}

#[cfg(test)]
fn check_signed_cdn_feed_with_fetcher<F>(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
    public_key_hex: &str,
    fetch_bytes: &mut F,
) -> Result<UpdateCheckOutcome>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    let file_name = format!("windows-{}.json", channel.as_str());
    let mut best: Option<UpdateCheckOutcome> = None;
    let mut last_err = anyhow::anyhow!("no jsDelivr CDN feed succeeded");
    for base in UPDATE_FEED_CDN_BASES {
        let manifest_url = format!("{base}{file_name}");
        let sig_url = format!("{base}{file_name}.sig");
        let Ok(manifest_bytes) = fetch_bytes(
            &manifest_url,
            MAX_MANIFEST_BYTES,
            &FetchOriginPolicy::CdnFeed,
        ) else {
            continue;
        };
        let Ok(sig_bytes) = fetch_bytes(&sig_url, MAX_SIGNATURE_BYTES, &FetchOriginPolicy::CdnFeed)
        else {
            continue;
        };
        match parse_and_verify_manifest(
            &manifest_bytes,
            Some(&sig_bytes),
            public_key_hex,
            true,
            false,
        ) {
            Ok(manifest) if manifest.has_official_github_release_urls() => {
                best = Some(merge_update_outcome(
                    best,
                    evaluate_manifest_with_build(current_version, current_build, manifest),
                ));
            }
            Ok(_) => {
                last_err = security_policy_err("CDN manifest download URL is not official GitHub");
            }
            Err(err) => {
                last_err = err;
            }
        }
    }
    best.ok_or(last_err)
}

#[cfg(test)]
fn resolve_github_mirrors_with_fetcher<F>(public_key_hex: &str, fetch_bytes: &mut F) -> Vec<String>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    for base in UPDATE_FEED_CDN_BASES {
        let mirrors_url = format!("{base}mirrors.json");
        let sig_url = format!("{base}mirrors.json.sig");
        if let Ok(data) = fetch_bytes(
            &mirrors_url,
            MAX_MIRRORS_JSON_BYTES,
            &FetchOriginPolicy::CdnFeed,
        ) && let Ok(sig_bytes) =
            fetch_bytes(&sig_url, MAX_SIGNATURE_BYTES, &FetchOriginPolicy::CdnFeed)
            && let Ok(sig_text) = std::str::from_utf8(&sig_bytes)
            && verify_manifest_ed25519_signature(public_key_hex, &data, sig_text).is_ok()
            && let Ok(parsed) = parse_mirrors_manifest(&data)
        {
            return parsed;
        }
    }
    DEFAULT_GITHUB_MIRROR_PREFIXES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Resolves validated HTTPS GitHub mirrors: prefers Ed25519-signed `mirrors.json` via concurrent
/// jsDelivr CDN fetches (5-min in-memory cache), falling back cleanly to `DEFAULT_GITHUB_MIRROR_PREFIXES`.
pub fn resolve_github_mirrors() -> Vec<String> {
    if let Ok(guard) = route_state().lock()
        && let Some((mirrors, ts)) = &guard.cached_mirrors
        && ts.elapsed() < MIRROR_CACHE_TTL
    {
        return mirrors.clone();
    }

    let (tx, rx) = std::sync::mpsc::channel::<Vec<String>>();
    for &base in UPDATE_FEED_CDN_BASES {
        let tx_c = tx.clone();
        std::thread::spawn(move || {
            let mirrors_url = format!("{base}mirrors.json");
            let sig_url = format!("{base}mirrors.json.sig");
            if let Ok(data) = http_get_bytes_with_policy(
                &mirrors_url,
                MAX_MIRRORS_JSON_BYTES,
                &FetchOriginPolicy::CdnFeed,
                CDN_PROBE_TIMEOUTS,
            ) && let Ok(sig_bytes) = http_get_bytes_with_policy(
                &sig_url,
                MAX_SIGNATURE_BYTES,
                &FetchOriginPolicy::CdnFeed,
                CDN_PROBE_TIMEOUTS,
            ) && let Ok(sig_text) = std::str::from_utf8(&sig_bytes)
                && verify_manifest_ed25519_signature(
                    VELA_UPDATE_SIGNING_PUBKEY_HEX,
                    &data,
                    sig_text,
                )
                .is_ok()
                && let Ok(parsed) = parse_mirrors_manifest(&data)
            {
                let _ = tx_c.send(parsed);
            }
        });
    }
    drop(tx);

    if let Ok(parsed) = rx.recv_timeout(Duration::from_secs(6))
        && !parsed.is_empty()
    {
        if let Ok(mut guard) = route_state().lock() {
            guard.cached_mirrors = Some((parsed.clone(), Instant::now()));
        }
        return parsed;
    }

    DEFAULT_GITHUB_MIRROR_PREFIXES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn check_signed_mirrors(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    let mirrors = resolve_github_mirrors();
    let mut fetcher = |url: &str, max_bytes: usize, policy: &FetchOriginPolicy| {
        http_get_bytes_with_policy(url, max_bytes, policy, CDN_PROBE_TIMEOUTS)
    };
    check_signed_mirrors_with_mirrors_and_fetcher(
        current_version,
        current_build,
        channel,
        VELA_UPDATE_SIGNING_PUBKEY_HEX,
        &mirrors,
        &mut fetcher,
    )
}

#[cfg(test)]
fn check_signed_mirrors_with_fetcher<F>(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
    public_key_hex: &str,
    fetch_bytes: &mut F,
) -> Result<UpdateCheckOutcome>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    let mirrors = resolve_github_mirrors_with_fetcher(public_key_hex, fetch_bytes);
    check_signed_mirrors_with_mirrors_and_fetcher(
        current_version,
        current_build,
        channel,
        public_key_hex,
        &mirrors,
        fetch_bytes,
    )
}

fn check_signed_mirrors_with_mirrors_and_fetcher<F>(
    current_version: &str,
    current_build: Option<&str>,
    channel: UpdateChannel,
    public_key_hex: &str,
    mirrors: &[String],
    fetch_bytes: &mut F,
) -> Result<UpdateCheckOutcome>
where
    F: FnMut(&str, usize, &FetchOriginPolicy) -> Result<Vec<u8>>,
{
    let target_feed_url = match channel {
        UpdateChannel::Stable => STABLE_UPDATE_FEED_RAW_URL,
        UpdateChannel::Prerelease => PRERELEASE_UPDATE_FEED_RAW_URL,
    };
    let target_sig_url = format!("{target_feed_url}.sig");
    let mut last_err = anyhow::anyhow!("all mirror sources failed verification");
    for prefix in mirrors {
        let Ok(mirrored_manifest) = apply_mirror_prefix_for_update_url(prefix, target_feed_url)
        else {
            continue;
        };
        let Ok(mirrored_sig) = apply_mirror_prefix_for_update_url(prefix, &target_sig_url) else {
            continue;
        };
        let Ok(parsed_prefix) = parse_https_parts(prefix) else {
            continue;
        };
        let policy = FetchOriginPolicy::Mirror {
            host: parsed_prefix.host,
        };
        let Ok(manifest_bytes) = fetch_bytes(&mirrored_manifest, MAX_MANIFEST_BYTES, &policy)
        else {
            continue;
        };
        let Ok(sig_bytes) = fetch_bytes(&mirrored_sig, MAX_SIGNATURE_BYTES, &policy) else {
            continue;
        };
        match parse_and_verify_manifest(
            &manifest_bytes,
            Some(&sig_bytes),
            public_key_hex,
            true,
            false,
        ) {
            Ok(manifest) if manifest.has_official_github_release_urls() => {
                return Ok(evaluate_manifest_with_build(
                    current_version,
                    current_build,
                    manifest,
                ));
            }
            Ok(_) => {
                last_err = security_policy_err("mirror manifest URL is not official GitHub");
            }
            Err(err) => {
                last_err = err;
            }
        }
    }
    Err(last_err)
}

/// Allocates an unpredictable exclusive staging file alongside `final_path` using
/// `config::generate_hardened_temp_path`, `create_new(true)`, and `FILE_FLAG_OPEN_REPARSE_POINT`
/// on Windows (preventing symlink/junction pre-creation hijacks).
pub fn create_hardened_staging_file(final_path: &Path) -> Result<(File, PathBuf)> {
    crate::config::reject_if_reparse_point(final_path)?;
    for _ in 0..16 {
        let candidate = crate::config::generate_hardened_temp_path(final_path);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to create hardened installer staging file {}",
                        candidate.display()
                    )
                });
            }
        }
    }
    bail!("failed to allocate unique installer staging file after 16 attempts")
}

fn rank_candidates_by_live_probe(candidates: Vec<DownloadCandidate>) -> Vec<DownloadCandidate> {
    if candidates.len() <= 1 {
        return candidates;
    }
    let to_probe: Vec<DownloadCandidate> = candidates.iter().take(4).cloned().collect();
    let (tx, rx) = std::sync::mpsc::channel::<(String, Option<ProbeScore>)>();
    for cand in &to_probe {
        let cand_c = cand.clone();
        let tx_c = tx.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let res = http_probe_sample_with_policy(
                &cand_c.url,
                PROBE_SAMPLE_BYTES,
                &cand_c.policy,
                MIRROR_PROBE_TIMEOUTS,
            );
            let score = res.ok().filter(|&n| n > 0).map(|bytes| {
                let elapsed_ms = started.elapsed().as_millis().max(1) as u64;
                let bps = (bytes as u64).saturating_mul(1000) / elapsed_ms;
                ProbeScore {
                    candidate_id: cand_c.id.clone(),
                    bytes_per_sec: bps,
                    elapsed_ms,
                }
            });
            let _ = tx_c.send((cand_c.id, score));
        });
    }
    drop(tx);

    let mut scores = std::collections::HashMap::new();
    let mut failed = std::collections::HashSet::new();
    let overall_deadline = Instant::now() + Duration::from_millis(4_500);
    let mut grace_deadline: Option<Instant> = None;

    for _ in 0..to_probe.len() {
        let now = Instant::now();
        let deadline = match grace_deadline {
            Some(g) if g < overall_deadline => g,
            _ => overall_deadline,
        };
        if now >= deadline {
            break;
        }
        match rx.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok((id, Some(score))) => {
                scores.insert(id, score);
                if grace_deadline.is_none() {
                    grace_deadline =
                        Some(Instant::now() + Duration::from_millis(PROBE_COLLECT_GRACE_MS));
                }
            }
            Ok((id, None)) => {
                failed.insert(id);
            }
            Err(_) => break,
        }
    }
    rank_candidates_with_probe_scores(candidates, &scores, &failed)
}

/// Downloads the Windows installer with route-aware live mirror probing, streaming throughput/stall
/// watchdog failover, hardened exclusive temp staging (`create_new` + `FILE_FLAG_OPEN_REPARSE_POINT`),
/// strict SHA-256 (+ size + Win32 Authenticode + pinned `signer_thumbprint`) verification, and
/// atomic finalization (`replace_file_atomic`) into `dest_dir`.
pub fn download_and_verify_installer(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
) -> Result<(PathBuf, AuthenticodeStatus)> {
    let (prefer_mirrors, last_fastest) = route_state()
        .lock()
        .map(|g| {
            (
                g.last_direct_succeeded == Some(false),
                g.last_fastest_mirror.clone(),
            )
        })
        .unwrap_or((false, None));
    download_and_verify_installer_inner(
        manifest,
        dest_dir,
        prefer_mirrors,
        last_fastest.as_deref(),
        true,
        http_download_into_file_with_policy,
        resolve_github_mirrors,
        rank_candidates_by_live_probe,
        |path, m| verify_downloaded_installer(path, m, false),
    )
}

#[cfg(test)]
fn download_and_verify_installer_with_ops<D, M, V>(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
    mut downloader: D,
    mirror_resolver: M,
    verifier: V,
) -> Result<(PathBuf, AuthenticodeStatus)>
where
    D: FnMut(&str, &mut File, u64, &FetchOriginPolicy) -> Result<()>,
    M: FnMut() -> Vec<String>,
    V: FnMut(&Path, &WindowsReleaseManifest) -> Result<AuthenticodeStatus>,
{
    download_and_verify_installer_inner(
        manifest,
        dest_dir,
        false,
        None,
        false,
        |url, file, max_bytes, policy, _enforce_min_throughput| {
            downloader(url, file, max_bytes, policy)
        },
        mirror_resolver,
        |candidates| candidates,
        verifier,
    )
}

fn sanitize_release_filename_version(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Downloads the Windows portable ZIP (`Vela-windows-x64-portable.zip`) with the same route-aware
/// mirror probing, throughput/stall watchdog failover, hardened exclusive temp staging, strict
/// SHA-256 (+ optional size) verification, and atomic finalization as [`download_and_verify_installer`].
pub fn download_and_verify_portable_zip(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
) -> Result<PathBuf> {
    let (prefer_mirrors, last_fastest) = route_state()
        .lock()
        .map(|g| {
            (
                g.last_direct_succeeded == Some(false),
                g.last_fastest_mirror.clone(),
            )
        })
        .unwrap_or((false, None));
    download_and_verify_portable_zip_inner(
        manifest,
        dest_dir,
        prefer_mirrors,
        last_fastest.as_deref(),
        true,
        http_download_into_file_with_policy,
        resolve_github_mirrors,
        rank_candidates_by_live_probe,
    )
}

/// Injectable variant of [`download_and_verify_portable_zip`] for deterministic unit testing.
pub fn download_and_verify_portable_zip_with_ops<D, M>(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
    mut downloader: D,
    mirror_resolver: M,
) -> Result<PathBuf>
where
    D: FnMut(&str, &mut File, u64, &FetchOriginPolicy) -> Result<()>,
    M: FnMut() -> Vec<String>,
{
    download_and_verify_portable_zip_inner(
        manifest,
        dest_dir,
        false,
        None,
        false,
        |url, file, max_bytes, policy, _enforce_min_throughput| {
            downloader(url, file, max_bytes, policy)
        },
        mirror_resolver,
        |candidates| candidates,
    )
}

#[allow(clippy::too_many_arguments)]
fn download_and_verify_portable_zip_inner<D, M, P>(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
    prefer_mirrors: bool,
    last_fastest_mirror: Option<&str>,
    update_route_cache: bool,
    downloader: D,
    mirror_resolver: M,
    probe_ranker: P,
) -> Result<PathBuf>
where
    D: FnMut(&str, &mut File, u64, &FetchOriginPolicy, bool) -> Result<()>,
    M: FnMut() -> Vec<String>,
    P: FnMut(Vec<DownloadCandidate>) -> Vec<DownloadCandidate>,
{
    let portable_url = manifest
        .portable_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow::anyhow!("manifest does not provide portable_url"))?;
    ensure!(
        validate_download_url(portable_url, false).is_ok()
            && is_official_github_release_url(portable_url),
        "refusing untrusted portable_url"
    );
    let expected_sha = manifest
        .portable_sha256
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("manifest missing portable_sha256"))?;
    let normalized_sha = normalize_sha256_hex(expected_sha)?;
    let expected_size = manifest.portable_size.filter(|&s| s > 0);
    if let Some(sz) = expected_size {
        ensure!(
            sz <= MAX_INSTALLER_BYTES,
            "manifest portable_size ({sz}) exceeds limit ({MAX_INSTALLER_BYTES})"
        );
    }
    let safe_ver = sanitize_release_filename_version(&manifest.version);
    let file_name = format!("Vela-{safe_ver}-windows-x64-portable.zip");
    let (final_path, ()) = download_and_verify_asset_inner(
        portable_url,
        &file_name,
        dest_dir,
        prefer_mirrors,
        last_fastest_mirror,
        update_route_cache,
        downloader,
        mirror_resolver,
        probe_ranker,
        |part_path| verify_file_sha256(part_path, &normalized_sha, expected_size),
    )?;
    Ok(final_path)
}

#[allow(clippy::too_many_arguments)]
fn download_and_verify_installer_inner<D, M, P, V>(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
    prefer_mirrors: bool,
    last_fastest_mirror: Option<&str>,
    update_route_cache: bool,
    downloader: D,
    mirror_resolver: M,
    probe_ranker: P,
    mut verifier: V,
) -> Result<(PathBuf, AuthenticodeStatus)>
where
    D: FnMut(&str, &mut File, u64, &FetchOriginPolicy, bool) -> Result<()>,
    M: FnMut() -> Vec<String>,
    P: FnMut(Vec<DownloadCandidate>) -> Vec<DownloadCandidate>,
    V: FnMut(&Path, &WindowsReleaseManifest) -> Result<AuthenticodeStatus>,
{
    ensure!(
        validate_download_url(&manifest.url, false).is_ok(),
        "refusing untrusted installer URL"
    );
    let safe_ver = sanitize_release_filename_version(&manifest.version);
    let file_name = format!("Vela-{safe_ver}-win64-setup.exe");
    download_and_verify_asset_inner(
        &manifest.url,
        &file_name,
        dest_dir,
        prefer_mirrors,
        last_fastest_mirror,
        update_route_cache,
        downloader,
        mirror_resolver,
        probe_ranker,
        |part_path| verifier(part_path, manifest),
    )
}

#[allow(clippy::too_many_arguments)]
fn download_and_verify_asset_inner<T, D, M, P, V>(
    asset_url: &str,
    final_file_name: &str,
    dest_dir: &Path,
    prefer_mirrors: bool,
    last_fastest_mirror: Option<&str>,
    update_route_cache: bool,
    mut downloader: D,
    mut mirror_resolver: M,
    mut probe_ranker: P,
    mut verifier: V,
) -> Result<(PathBuf, T)>
where
    D: FnMut(&str, &mut File, u64, &FetchOriginPolicy, bool) -> Result<()>,
    M: FnMut() -> Vec<String>,
    P: FnMut(Vec<DownloadCandidate>) -> Vec<DownloadCandidate>,
    V: FnMut(&Path) -> Result<T>,
{
    crate::config::ensure_safe_directory_no_reparse(dest_dir)
        .with_context(|| format!("unsafe updates directory {}", dest_dir.display()))?;

    let final_path = dest_dir.join(final_file_name);
    crate::config::reject_if_reparse_point(&final_path)?;

    let mirrors = if is_official_github_release_url(asset_url) {
        mirror_resolver()
    } else {
        Vec::new()
    };
    let initial_candidates =
        build_download_candidates(asset_url, &mirrors, prefer_mirrors, last_fastest_mirror);
    let candidates = if prefer_mirrors && initial_candidates.len() > 1 {
        probe_ranker(initial_candidates)
    } else {
        initial_candidates
    };

    let mut last_err: Option<anyhow::Error> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let has_more = idx + 1 < candidates.len();
        let (mut staged_file, part_path) = create_hardened_staging_file(&final_path)?;
        let dl_res = (|| -> Result<()> {
            downloader(
                &cand.url,
                &mut staged_file,
                MAX_INSTALLER_BYTES,
                &cand.policy,
                has_more,
            )?;
            staged_file.flush()?;
            staged_file.sync_all()?;
            Ok(())
        })();
        drop(staged_file);
        if let Err(err) = dl_res {
            let _ = fs::remove_file(&part_path);
            last_err = Some(err);
            continue;
        }
        match verifier(&part_path) {
            Ok(verified_out) => {
                if let Err(err) = crate::config::replace_file_atomic(&part_path, &final_path)
                    .context("failed to atomically finalize verified update asset")
                {
                    let _ = fs::remove_file(&part_path);
                    return Err(err);
                }
                if update_route_cache && let Ok(mut guard) = route_state().lock() {
                    guard.last_direct_succeeded = Some(cand.is_direct);
                    if let Some(prefix) = &cand.mirror_prefix {
                        guard.last_fastest_mirror = Some(prefix.clone());
                    }
                }
                return Ok((final_path, verified_out));
            }
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                if cand.is_direct {
                    return Err(err);
                }
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("all update download sources failed")))
}

#[cfg(windows)]
fn http_fetch_with_policy<F>(
    initial_url: &str,
    policy: &FetchOriginPolicy,
    timeouts: HttpTimeouts,
    mut on_chunk: F,
) -> Result<()>
where
    F: FnMut(&[u8]) -> Result<bool>,
{
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_REFRESH, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };
    use windows_core::PCWSTR;

    struct WinHttpHandle(*mut core::ffi::c_void);
    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let agent_w = to_wide(UPDATER_USER_AGENT);
    let session_raw = unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    ensure!(!session_raw.is_null(), "WinHttpOpen failed");
    let session = WinHttpHandle(session_raw);
    unsafe {
        WinHttpSetTimeouts(
            session.0,
            timeouts.resolve_ms,
            timeouts.connect_ms,
            timeouts.send_ms,
            timeouts.receive_ms,
        )
    }
    .context("WinHttpSetTimeouts failed")?;

    let mut current_url = initial_url.to_string();
    for hop in 0..=MAX_REDIRECT_HOPS {
        let parsed = validate_url_for_policy(&current_url, policy)?;
        let host_clean = parsed.host.trim_start_matches('[').trim_end_matches(']');
        let host_w = to_wide(host_clean);
        let conn_raw =
            unsafe { WinHttpConnect(session.0, PCWSTR::from_raw(host_w.as_ptr()), parsed.port, 0) };
        ensure!(!conn_raw.is_null(), "WinHttpConnect failed");
        let conn = WinHttpHandle(conn_raw);

        let verb_w = to_wide("GET");
        let path_w = to_wide(&parsed.path_and_query);
        let flags = if parsed.is_https {
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH
        } else {
            WINHTTP_FLAG_REFRESH
        };
        let req_raw = unsafe {
            WinHttpOpenRequest(
                conn.0,
                PCWSTR::from_raw(verb_w.as_ptr()),
                PCWSTR::from_raw(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        };
        ensure!(!req_raw.is_null(), "WinHttpOpenRequest failed");
        let req = WinHttpHandle(req_raw);

        // Enforce strict per-hop redirect origin pinning: NEVER let WinHTTP auto-follow redirects
        // to an arbitrary HTTPS host.
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        unsafe {
            WinHttpSetOption(
                Some(req.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&redirect_policy),
            )
        }
        .context("WinHttpSetOption(REDIRECT_POLICY_NEVER) failed")?;

        unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }.context("WinHttpSendRequest")?;
        unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
            .context("WinHttpReceiveResponse")?;

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let mut index: u32 = 0;
        unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &mut status_len,
                &mut index,
            )
        }
        .context("WinHttpQueryHeaders(STATUS_CODE)")?;

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop >= MAX_REDIRECT_HOPS {
                return Err(security_policy_err("too many HTTP redirects"));
            }
            let mut loc_bytes: u32 = 0;
            let mut loc_idx: u32 = 0;
            let _ = unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    PCWSTR::null(),
                    None,
                    &mut loc_bytes,
                    &mut loc_idx,
                )
            };
            if loc_bytes == 0 || loc_bytes > 8192 {
                return Err(security_policy_err(
                    "redirect missing valid Location header",
                ));
            }
            let mut wide = vec![0u16; (loc_bytes as usize / 2) + 1];
            loc_idx = 0;
            unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    PCWSTR::null(),
                    Some(wide.as_mut_ptr().cast()),
                    &mut loc_bytes,
                    &mut loc_idx,
                )
            }
            .context("WinHttpQueryHeaders(LOCATION)")?;
            let chars = (loc_bytes as usize / 2).min(wide.len());
            let location = String::from_utf16_lossy(&wide[..chars])
                .trim_end_matches('\0')
                .to_string();
            current_url = resolve_redirect_url(&current_url, &location, policy)?;
            continue;
        }

        ensure!(
            (200..300).contains(&status),
            "update endpoint returned HTTP {status}"
        );

        loop {
            let mut avail: u32 = 0;
            unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }
                .context("WinHttpQueryDataAvailable")?;
            if avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(64 * 1024);
            let mut chunk = vec![0u8; chunk_len];
            let mut read: u32 = 0;
            unsafe {
                WinHttpReadData(
                    req.0,
                    chunk.as_mut_ptr().cast(),
                    chunk_len as u32,
                    &mut read,
                )
            }
            .context("WinHttpReadData")?;
            if read == 0 {
                break;
            }
            if !on_chunk(&chunk[..read as usize])? {
                break;
            }
        }
        return Ok(());
    }
    Err(security_policy_err("too many HTTP redirects"))
}

#[cfg(windows)]
fn http_get_bytes_with_policy(
    url: &str,
    max_bytes: usize,
    policy: &FetchOriginPolicy,
    timeouts: HttpTimeouts,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    http_fetch_with_policy(url, policy, timeouts, |chunk| {
        ensure!(
            out.len().saturating_add(chunk.len()) <= max_bytes,
            "HTTP response exceeded {max_bytes} bytes limit"
        );
        out.extend_from_slice(chunk);
        Ok(true)
    })?;
    Ok(out)
}

#[cfg(windows)]
fn http_probe_sample_with_policy(
    url: &str,
    sample_bytes: usize,
    policy: &FetchOriginPolicy,
    timeouts: HttpTimeouts,
) -> Result<usize> {
    let mut received = 0usize;
    http_fetch_with_policy(url, policy, timeouts, |chunk| {
        received = received.saturating_add(chunk.len());
        Ok(received < sample_bytes)
    })?;
    Ok(received)
}

#[cfg(windows)]
fn http_download_into_file_with_policy(
    url: &str,
    file: &mut File,
    max_bytes: u64,
    policy: &FetchOriginPolicy,
    enforce_min_throughput: bool,
) -> Result<()> {
    let mut total = 0u64;
    let started = Instant::now();
    let mut watchdog = DownloadSpeedWatchdog::new(0, enforce_min_throughput);
    http_fetch_with_policy(url, policy, DOWNLOAD_TIMEOUTS, |chunk| {
        total = total.saturating_add(chunk.len() as u64);
        ensure!(
            total <= max_bytes,
            "installer download exceeded {max_bytes} bytes limit"
        );
        file.write_all(chunk)?;
        let now_ms = started.elapsed().as_millis() as u64;
        if let Some(reason) = watchdog.on_chunk(now_ms, chunk.len()) {
            bail!("slow update source: {reason}");
        }
        Ok(true)
    })?;
    Ok(())
}

#[cfg(not(windows))]
fn http_get_bytes_with_policy(
    _url: &str,
    _max_bytes: usize,
    _policy: &FetchOriginPolicy,
    _timeouts: HttpTimeouts,
) -> Result<Vec<u8>> {
    anyhow::bail!("native WinHTTP update fetch is only available on Windows")
}

#[cfg(not(windows))]
fn http_probe_sample_with_policy(
    _url: &str,
    _sample_bytes: usize,
    _policy: &FetchOriginPolicy,
    _timeouts: HttpTimeouts,
) -> Result<usize> {
    anyhow::bail!("native WinHTTP update probe is only available on Windows")
}

#[cfg(not(windows))]
fn http_download_into_file_with_policy(
    _url: &str,
    _file: &mut File,
    _max_bytes: u64,
    _policy: &FetchOriginPolicy,
    _enforce_min_throughput: bool,
) -> Result<()> {
    anyhow::bail!("native WinHTTP update download is only available on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_rc_and_stable() {
        assert!(parse_semver("0.1.0-rc.1").unwrap() < parse_semver("0.1.0-rc.2").unwrap());
        assert!(parse_semver("0.1.0-rc.2").unwrap() < parse_semver("0.1.0").unwrap());
        assert!(parse_semver("v0.1.0").unwrap() < parse_semver("0.2.0-rc.1").unwrap());
        assert!(is_newer_version("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer_version("0.2.0-rc.1", "0.2.0"));
        assert!(is_newer_release(
            "0.7.0",
            Some("29"),
            "0.7.0-rc.6",
            Some("27")
        ));
        assert!(is_newer_release("0.7.0", Some("29"), "0.7.0", Some("22")));
        assert!(!is_newer_release("0.7.0", Some("29"), "0.7.0", Some("29")));
        assert!(parse_semver("01.0.0").is_err());
    }

    #[test]
    fn parses_manifest_and_verifies_sha256_file() {
        let dir = std::env::temp_dir().join(format!("vela-upd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("Vela-0.2.0-win64-setup.exe");
        let body = b"fake-vela-windows-installer-payload";
        std::fs::write(&file_path, body).unwrap();
        let sha = sha256_hex_bytes(body);

        verify_file_sha256(&file_path, &sha, Some(body.len() as u64)).unwrap();
        assert!(verify_file_sha256(&file_path, &"0".repeat(64), None).is_err());

        let manifest_json = format!(
            r#"{{"version":"0.2.0","build":"12","url":"https://github.com/Surfire/Vela/releases/download/v0.2.0/Vela-0.2.0-win64-setup.exe","sha256":"{}","size":{},"notes":"Windows release"}}"#,
            sha,
            body.len()
        );
        let manifest = parse_release_manifest(manifest_json.as_bytes(), false).unwrap();
        assert!(matches!(
            evaluate_manifest("0.1.0", manifest.clone()),
            UpdateCheckOutcome::Available { .. }
        ));
        assert!(matches!(
            evaluate_manifest("0.2.0", manifest),
            UpdateCheckOutcome::UpToDate { .. }
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn github_releases_channel_selection() {
        let api = br#"[
            {
                "tag_name": "v0.2.0-rc.1",
                "draft": false,
                "prerelease": true,
                "assets": [
                    {"name": "vela-update-windows.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.2.0-rc.1/vela-update-windows.json"}
                ]
            },
            {
                "tag_name": "v0.1.0",
                "draft": false,
                "prerelease": false,
                "assets": [
                    {"name": "vela-update-windows.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0/vela-update-windows.json"}
                ]
            }
        ]"#;

        assert_eq!(
            select_manifest_url_from_github_releases(api, UpdateChannel::Stable).unwrap(),
            Some(
                "https://github.com/Surfire/Vela/releases/download/v0.1.0/vela-update-windows.json"
                    .to_string()
            )
        );
        assert_eq!(
            select_manifest_url_from_github_releases(api, UpdateChannel::Prerelease).unwrap(),
            Some("https://github.com/Surfire/Vela/releases/download/v0.2.0-rc.1/vela-update-windows.json".to_string())
        );
    }

    #[test]
    fn rejects_insecure_http_userinfo_and_untrusted_download_hosts() {
        assert!(validate_download_url("http://github.com/Surfire/Vela/x.exe", false).is_err());
        assert!(
            validate_download_url("https://user:pass@github.com/Surfire/Vela/x.exe", false)
                .is_err()
        );
        assert!(validate_download_url("https://evil.example.com/Vela-setup.exe", false).is_err());
        assert!(
            validate_download_url(
                "https://github.com/OtherOrg/OtherRepo/releases/download/v1.0.0/x.exe",
                false
            )
            .is_err()
        );
        assert!(
            validate_download_url("https://github.com/Surfire/Vela/../Other/x.exe", false).is_err()
        );
        assert!(
            validate_download_url(
                "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-Setup.exe",
                false
            )
            .is_ok()
        );
        assert!(
            validate_download_url(
                "https://objects.githubusercontent.com/github-production-release-asset-123/asset",
                false
            )
            .is_ok()
        );
        assert!(
            validate_download_url(
                "https://release-assets.githubusercontent.com/github-production-release-asset-123/asset",
                false
            )
            .is_ok()
        );
        assert!(validate_download_url("http://127.0.0.1:8080/x.exe", true).is_ok());
    }

    #[test]
    fn user_agent_tracks_cargo_package_version_and_signed_manifest_fields_parse() {
        assert!(UPDATER_USER_AGENT.starts_with("VelaHost-Windows/"));
        assert_eq!(
            UPDATER_USER_AGENT,
            format!("VelaHost-Windows/{}", env!("CARGO_PKG_VERSION"))
        );

        let dir = std::env::temp_dir().join(format!("vela-upd-signed-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("Vela-0.5.0-win64-setup.exe");
        let body = b"fake-signed-installer";
        std::fs::write(&file_path, body).unwrap();
        let sha = sha256_hex_bytes(body);

        let manifest_json = format!(
            r#"{{"version":"0.5.0","url":"https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0-win64-setup.exe","sha256":"{}","size":{},"signature":"sig-b64","signer_thumbprint":"AABBCC"}}"#,
            sha,
            body.len()
        );
        let manifest = parse_release_manifest(manifest_json.as_bytes(), false).unwrap();
        assert_eq!(manifest.signature.as_deref(), Some("sig-b64"));
        assert_eq!(manifest.signer_thumbprint.as_deref(), Some("AABBCC"));
        // Unsigned payload fails when signer_thumbprint is set (or require_authenticode=true).
        assert!(verify_downloaded_installer(&file_path, &manifest, false).is_err());

        let mut unsigned_manifest = manifest;
        unsigned_manifest.signer_thumbprint = None;
        #[cfg(windows)]
        {
            // On Windows, WinVerifyTrust rejects non-PE garbage files (TRUST_E_SUBJECT_FORM_UNKNOWN).
            assert!(verify_downloaded_installer(&file_path, &unsigned_manifest, false).is_err());

            // Verify against a real PE binary (the current unsigned test runner executable).
            let real_exe = std::env::current_exe().unwrap();
            let (exe_size, exe_sha) = sha256_hex_file(&real_exe).unwrap();
            let exe_manifest = WindowsReleaseManifest {
                size: exe_size,
                sha256: exe_sha,
                ..unsigned_manifest
            };
            let status = verify_downloaded_installer(&real_exe, &exe_manifest, false).unwrap();
            assert!(matches!(
                status,
                AuthenticodeStatus::Unsigned | AuthenticodeStatus::Valid
            ));
            if status == AuthenticodeStatus::Unsigned {
                assert!(verify_downloaded_installer(&real_exe, &exe_manifest, true).is_err());
            }
        }
        #[cfg(not(windows))]
        {
            let status =
                verify_downloaded_installer(&file_path, &unsigned_manifest, false).unwrap();
            assert_eq!(status, AuthenticodeStatus::Unsupported);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_ed25519_detached_manifest_signatures_via_vela_domain() {
        let (signer, _pkcs8) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let manifest_bytes =
            br#"{"version":"0.5.0","url":"https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0-win64-setup.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        let pub_hex = signer.public_key_hex();
        let sig_hex = signer.sign_hex(manifest_bytes);
        let sig_b64 = signer.sign_base64(manifest_bytes);
        let sig_raw = signer.sign(manifest_bytes);

        verify_manifest_ed25519_signature(&pub_hex, manifest_bytes, &sig_hex).unwrap();
        verify_manifest_ed25519_signature(&pub_hex, manifest_bytes, &sig_b64).unwrap();
        verify_manifest_ed25519_raw(&signer.public_key_bytes(), manifest_bytes, &sig_raw).unwrap();

        // Tampered manifest or corrupted signature must be rejected.
        let tampered =
            br#"{"version":"0.5.1","url":"https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0-win64-setup.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        assert!(verify_manifest_ed25519_signature(&pub_hex, tampered, &sig_hex).is_err());
        let mut bad_raw = sig_raw;
        bad_raw[0] ^= 0xFF;
        assert!(
            verify_manifest_ed25519_raw(&signer.public_key_bytes(), manifest_bytes, &bad_raw)
                .is_err()
        );
    }

    #[test]
    fn enforces_per_hop_redirect_pinning_and_fail_closed_cdn_mirror_signatures() {
        // Direct download allows GitHub -> objects.githubusercontent.com, blocks evil redirect
        let ok_redirect = resolve_redirect_url(
            "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.exe",
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            &FetchOriginPolicy::DirectDownload,
        )
        .unwrap();
        assert!(ok_redirect.starts_with("https://objects.githubusercontent.com/"));
        assert!(
            resolve_redirect_url(
                "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.exe",
                "https://evil.example.com/Vela.exe",
                &FetchOriginPolicy::DirectDownload,
            )
            .is_err()
        );

        // CDN feed allows only jsDelivr Surfire/Vela@update-feed
        assert!(
            validate_url_for_policy(
                "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/windows-stable.json",
                &FetchOriginPolicy::CdnFeed,
            )
            .is_ok()
        );
        assert!(
            resolve_redirect_url(
                "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/windows-stable.json",
                "https://evil.example.com/windows-stable.json",
                &FetchOriginPolicy::CdnFeed,
            )
            .is_err()
        );

        // Mirror policy allows only the chosen mirror host or pinned GitHub release hosts
        let mirror_policy = FetchOriginPolicy::Mirror {
            host: "gh-proxy.org".to_string(),
        };
        assert!(
            resolve_redirect_url(
                "https://gh-proxy.org/https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.exe",
                "https://objects.githubusercontent.com/asset/123",
                &mirror_policy,
            )
            .is_ok()
        );
        assert!(
            resolve_redirect_url(
                "https://gh-proxy.org/https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.exe",
                "https://attacker.example.net/payload.exe",
                &mirror_policy,
            )
            .is_err()
        );

        // Fail-closed manifest verification: missing/tampered detached signature must fail
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();
        let payload = br#"{"version":"0.6.0","url":"https://github.com/Surfire/Vela/releases/download/v0.6.0/Vela-0.6.0-win64-setup.exe","sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#;
        let sig = format!("{}\n", signer.sign_base64(payload));

        let ok = parse_and_verify_manifest(payload, Some(sig.as_bytes()), &pub_hex, true, false)
            .unwrap();
        assert_eq!(ok.version, "0.6.0");
        assert!(parse_and_verify_manifest(payload, None, &pub_hex, true, false).is_err());
        let mut tampered = payload.to_vec();
        tampered[2] ^= 0x01;
        assert!(
            parse_and_verify_manifest(&tampered, Some(sig.as_bytes()), &pub_hex, true, false)
                .is_err()
        );
    }

    #[test]
    fn verify_downloaded_installer_enforces_constant_time_signer_thumbprint() {
        let dir = std::env::temp_dir().join(format!("vela-upd-thumbprint-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("Vela-0.7.0-win64-setup.exe");
        let body = b"signed-pe-payload";
        fs::write(&file_path, body).unwrap();
        let sha = sha256_hex_bytes(body);
        let expected_tp = "11".repeat(32);
        let wrong_tp = "22".repeat(32);

        let manifest = WindowsReleaseManifest {
            version: "0.7.0".to_string(),
            build: "1".to_string(),
            url: "https://github.com/Surfire/Vela/releases/download/v0.7.0/Vela-0.7.0-win64-setup.exe"
                .to_string(),
            sha256: sha,
            size: body.len() as u64,
            signer_thumbprint: Some(expected_tp.to_ascii_uppercase()),
            ..WindowsReleaseManifest::default()
        };

        // Trusted-CA valid Authenticode signature with MISMATCHED leaf thumbprint MUST fail!
        let mismatch =
            verify_downloaded_installer_with_auth_probe(&file_path, &manifest, false, |_| {
                Ok((AuthenticodeStatus::Valid, Some(wrong_tp.clone())))
            });
        assert!(mismatch.is_err());

        // Missing extracted thumbprint when manifest pins signer_thumbprint MUST fail!
        let missing_tp =
            verify_downloaded_installer_with_auth_probe(&file_path, &manifest, false, |_| {
                Ok((AuthenticodeStatus::Valid, None))
            });
        assert!(missing_tp.is_err());

        // Matching leaf thumbprint (case/colon-normalized, constant-time compared) succeeds!
        let matched =
            verify_downloaded_installer_with_auth_probe(&file_path, &manifest, false, |_| {
                Ok((AuthenticodeStatus::Valid, Some(expected_tp.clone())))
            })
            .unwrap();
        assert_eq!(matched, AuthenticodeStatus::Valid);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_direct_github_fails_closed_on_missing_sig_and_fails_over_to_signed_cdn() {
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();
        let manifest_bytes = br#"{"version":"0.9.0","url":"https://github.com/Surfire/Vela/releases/download/v0.9.0/Vela-0.9.0-win64-setup.exe","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"}"#;
        let valid_sig = signer.sign_base64(manifest_bytes).into_bytes();
        let mut bad_sig = valid_sig.clone();
        bad_sig[0] = if bad_sig[0] == b'A' { b'B' } else { b'A' };

        // 1. Direct GitHub `.sig` returns 404 AND CDN/mirrors unavailable -> MUST return Err
        //    (NEVER silently accept unsigned manifest!).
        let err_404 = check_for_updates_with_fetcher(
            "0.6.1",
            UpdateChannel::Stable,
            &pub_hex,
            |url, _, _| {
                if url == DEFAULT_UPDATE_FEED_URL {
                    Ok(manifest_bytes.to_vec())
                } else {
                    bail!("update endpoint returned HTTP 404")
                }
            },
        );
        assert!(err_404.is_err());

        // 2. Direct GitHub `.sig` returns 404 -> fails over cleanly to signed Tier 2 CDN!
        let cdn_url = format!("{}windows-stable.json", UPDATE_FEED_CDN_BASES[0]);
        let cdn_sig_url = format!("{cdn_url}.sig");
        let failover = check_for_updates_with_fetcher(
            "0.6.1",
            UpdateChannel::Stable,
            &pub_hex,
            |url, _, _| {
                if url == DEFAULT_UPDATE_FEED_URL {
                    Ok(manifest_bytes.to_vec())
                } else if url == format!("{DEFAULT_UPDATE_FEED_URL}.sig") {
                    bail!("update endpoint returned HTTP 404")
                } else if url == cdn_url {
                    Ok(manifest_bytes.to_vec())
                } else if url == cdn_sig_url {
                    Ok(valid_sig.clone())
                } else {
                    bail!("unexpected url {url}")
                }
            },
        )
        .unwrap();
        assert!(matches!(
            failover,
            UpdateCheckOutcome::Available { manifest } if manifest.version == "0.9.0"
        ));

        // 3. Direct GitHub `.sig` is tampered/invalid -> fails closed immediately (no CDN bypass!).
        let mut cdn_called = false;
        let tampered_res = check_for_updates_with_fetcher(
            "0.6.1",
            UpdateChannel::Stable,
            &pub_hex,
            |url, _, _| {
                if url == DEFAULT_UPDATE_FEED_URL {
                    Ok(manifest_bytes.to_vec())
                } else if url == format!("{DEFAULT_UPDATE_FEED_URL}.sig") {
                    Ok(bad_sig.clone())
                } else {
                    cdn_called = true;
                    Ok(manifest_bytes.to_vec())
                }
            },
        );
        assert!(tampered_res.is_err());
        assert!(
            !cdn_called,
            "Invalid cryptographic signature must fail closed without falling back"
        );
    }

    #[test]
    fn download_and_verify_stages_atomically_with_hardened_temp_file() {
        let dir = std::env::temp_dir().join(format!("vela-upd-stage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let payload = b"new-verified-installer-bytes";
        let sha = sha256_hex_bytes(payload);
        let manifest = WindowsReleaseManifest {
            version: "0.9.1".to_string(),
            build: "1".to_string(),
            url: "https://github.com/Surfire/Vela/releases/download/v0.9.1/Vela-0.9.1-win64-setup.exe"
                .to_string(),
            sha256: sha,
            size: payload.len() as u64,
            ..WindowsReleaseManifest::default()
        };

        // Pre-populate old final_path to verify failed verification preserves it & leaves no temp files.
        let expected_final = dir.join("Vela-0.9.1-win64-setup.exe");
        fs::write(&expected_final, b"existing-good").unwrap();

        let bad_res = download_and_verify_installer_with_ops(
            &manifest,
            &dir,
            |_, file, _, _| {
                file.write_all(b"tampered-bytes")?;
                Ok(())
            },
            Vec::new,
            |p, m| {
                verify_downloaded_installer_with_auth_probe(p, m, false, |_| {
                    Ok((AuthenticodeStatus::Valid, None))
                })
            },
        );
        assert!(bad_res.is_err());
        assert_eq!(fs::read(&expected_final).unwrap(), b"existing-good");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        // Successful download stages in unpredictable non-PID temp file and atomically replaces final_path.
        let mut saw_staged_path = PathBuf::new();
        let (final_path, status) = download_and_verify_installer_with_ops(
            &manifest,
            &dir,
            |_, file, _, _| {
                file.write_all(payload)?;
                Ok(())
            },
            Vec::new,
            |p, m| {
                saw_staged_path = p.to_path_buf();
                verify_downloaded_installer_with_auth_probe(p, m, false, |_| {
                    Ok((AuthenticodeStatus::Valid, None))
                })
            },
        )
        .unwrap();
        assert_eq!(final_path, expected_final);
        assert_eq!(status, AuthenticodeStatus::Valid);
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        let staged_name = saw_staged_path.file_name().unwrap().to_string_lossy();
        assert!(staged_name.ends_with(".tmp"));
        assert!(!staged_name.contains(&format!(".{}.part", std::process::id())));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_security_policy_errors_fail_closed_without_tier2_or_tier3_fallback() {
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();

        let bad_redirects: &[(&str, &str, FetchOriginPolicy)] = &[
            (
                DEFAULT_RELEASES_API_URL,
                "https://api.github.com:8443/repos/Surfire/Vela/releases?per_page=10",
                FetchOriginPolicy::DirectApi,
            ),
            (
                DEFAULT_UPDATE_FEED_URL,
                "https://github.com/Surfire/Vela/releases/%2e%2e/%2e%2e/EvilOrg/Repo/releases/download/v1/vela-update-windows.json",
                FetchOriginPolicy::DirectDownload,
            ),
            (
                DEFAULT_UPDATE_FEED_URL,
                "https://evil.example.com/Surfire/Vela/releases/latest/download/vela-update-windows.json",
                FetchOriginPolicy::DirectDownload,
            ),
        ];

        for (origin_url, bad_target, policy) in bad_redirects {
            let err = resolve_redirect_url(origin_url, bad_target, policy).unwrap_err();
            assert!(
                is_security_policy_error(&err),
                "rejection for {bad_target} must be typed SecurityPolicyError or DomainError, got: {err:#}"
            );

            let mut fallback_invoked = false;
            let channel = if *policy == FetchOriginPolicy::DirectApi {
                UpdateChannel::Prerelease
            } else {
                UpdateChannel::Stable
            };
            let res =
                check_for_updates_with_fetcher("0.6.1", channel, &pub_hex, |url, _, req_policy| {
                    if *req_policy == FetchOriginPolicy::DirectApi
                        || *req_policy == FetchOriginPolicy::DirectDownload
                    {
                        resolve_redirect_url(url, bad_target, req_policy)?;
                        unreachable!()
                    } else {
                        fallback_invoked = true;
                        bail!("fallback must never execute after typed security policy failure")
                    }
                });
            assert!(
                res.is_err(),
                "security rejection for {bad_target} must fail closed"
            );
            assert!(
                !fallback_invoked,
                "Tier-2/3 fallback must NEVER run after typed security policy failure for {bad_target}"
            );
        }

        // Also verify direct custom-port error via parse_https_parts / Mirror policy is typed.
        let mirror_policy = FetchOriginPolicy::Mirror {
            host: "gh-proxy.org".into(),
        };
        let mirror_port_err = validate_url_for_policy(
            "https://gh-proxy.org:8443/https://github.com/Surfire/Vela/releases/latest/download/vela-update-windows.json",
            &mirror_policy,
        )
        .unwrap_err();
        assert!(is_security_policy_error(&mirror_port_err));

        // Pinned raw update-feed redirects are allowed under Mirror policy; foreign raw repos fail closed.
        assert!(
            resolve_redirect_url(
                "https://gh-proxy.org/https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json",
                PRERELEASE_UPDATE_FEED_RAW_URL,
                &mirror_policy,
            )
            .is_ok()
        );
        let evil_raw_err = resolve_redirect_url(
            "https://gh-proxy.org/https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json",
            "https://raw.githubusercontent.com/EvilOrg/Repo/update-feed/windows-prerelease.json",
            &mirror_policy,
        )
        .unwrap_err();
        assert!(is_security_policy_error(&evil_raw_err));

        // Mirror host with spoofed embedded upstream URL or bare CDN prefix must fail closed.
        for bad_mirror_url in [
            "https://gh-proxy.org/https://github.com/EvilOrg/Vela/releases/download/v1/x.exe",
            "https://gh-proxy.org/http://127.0.0.1/secret",
            "https://gh-proxy.org/",
        ] {
            let err = validate_url_for_policy(bad_mirror_url, &mirror_policy).unwrap_err();
            assert!(
                is_security_policy_error(&err),
                "spoofed mirror URL {bad_mirror_url} must fail with SecurityPolicyError"
            );
        }
        let bare_cdn_err = validate_url_for_policy(
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/",
            &FetchOriginPolicy::CdnFeed,
        )
        .unwrap_err();
        assert!(is_security_policy_error(&bare_cdn_err));
    }

    #[test]
    fn prerelease_empty_api_and_tier3_mirrors_route_to_windows_prerelease_json() {
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();
        let rc_manifest = br#"{"version":"0.7.0-rc.1","build":"9","url":"https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.1/Vela-0.7.0-rc.1-win64-setup.exe","sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"}"#;
        let rc_sig = signer.sign_base64(rc_manifest).into_bytes();

        // 1. Tier-1 Prerelease Releases API has no matching Windows asset -> MUST NOT downgrade to
        //    Stable DEFAULT_UPDATE_FEED_URL; MUST fail over to Tier-2 signed CDN windows-prerelease.json!
        let cdn_pre_url = format!("{}windows-prerelease.json", UPDATE_FEED_CDN_BASES[0]);
        let cdn_pre_sig = format!("{cdn_pre_url}.sig");
        let mut requested_urls_cdn = Vec::new();
        let cdn_outcome = check_for_updates_with_fetcher(
            "0.6.1",
            UpdateChannel::Prerelease,
            &pub_hex,
            |url, _, _| {
                requested_urls_cdn.push(url.to_string());
                if url == DEFAULT_RELEASES_API_URL {
                    // Valid JSON release without Windows asset -> select_manifest_url returns Ok(None)
                    Ok(br#"[{"tag_name":"v0.7.0-rc.1","draft":false,"prerelease":true,"assets":[]}]"#.to_vec())
                } else if url == cdn_pre_url {
                    Ok(rc_manifest.to_vec())
                } else if url == cdn_pre_sig {
                    Ok(rc_sig.clone())
                } else {
                    bail!("unexpected or unavailable url: {url}")
                }
            },
        )
        .unwrap();
        assert!(matches!(
            cdn_outcome,
            UpdateCheckOutcome::Available { manifest } if manifest.version == "0.7.0-rc.1"
        ));
        assert!(
            !requested_urls_cdn
                .iter()
                .any(|u| u.contains("vela-update-windows.json")),
            "Prerelease empty API must NOT silently downgrade to Stable DEFAULT_UPDATE_FEED_URL"
        );

        // 2. Both Tier-1 (empty API) AND Tier-2 CDN fail -> Tier-3 signed mirrors MUST fetch
        //    <mirror>https://raw.githubusercontent.com/Surfire/Vela/update-feed/windows-prerelease.json!
        let expected_mirror_manifest = apply_mirror_prefix_for_update_url(
            DEFAULT_GITHUB_MIRROR_PREFIXES[0],
            PRERELEASE_UPDATE_FEED_RAW_URL,
        )
        .unwrap();
        let expected_mirror_sig = format!("{expected_mirror_manifest}.sig");
        assert!(expected_mirror_manifest.ends_with(PRERELEASE_UPDATE_FEED_RAW_URL));

        let mut requested_urls_mirror = Vec::new();
        let mirror_outcome = check_for_updates_with_fetcher(
            "0.6.1",
            UpdateChannel::Prerelease,
            &pub_hex,
            |url, _, policy| {
                requested_urls_mirror.push(url.to_string());
                if url == DEFAULT_RELEASES_API_URL {
                    Ok(b"[]".to_vec())
                } else if url == expected_mirror_manifest {
                    validate_url_for_policy(url, policy)?;
                    Ok(rc_manifest.to_vec())
                } else if url == expected_mirror_sig {
                    validate_url_for_policy(url, policy)?;
                    Ok(rc_sig.clone())
                } else {
                    bail!("transport unavailable: {url}")
                }
            },
        )
        .unwrap();
        assert!(matches!(
            mirror_outcome,
            UpdateCheckOutcome::Available { manifest } if manifest.version == "0.7.0-rc.1"
        ));
        assert!(
            requested_urls_mirror.contains(&expected_mirror_manifest),
            "Tier-3 Prerelease mirror must query windows-prerelease.json"
        );
        assert!(
            !requested_urls_mirror
                .iter()
                .any(|u| u.contains("vela-update-windows.json")),
            "Tier-3 Prerelease mirror must NEVER query Stable vela-update-windows.json"
        );
    }

    #[test]
    fn watchdog_and_mirror_candidate_ranking_enforces_speed_floor_with_final_candidate_immunity() {
        let mut wd =
            DownloadSpeedWatchdog::with_params(1_000, 100 * 1024, 4_000, 6_000, 8_000, true);
        assert!(wd.on_chunk(3_000, 60 * 1024).is_none());
        let slow = wd.on_chunk(5_500, 30 * 1024);
        assert!(slow.is_some());
        assert!(slow.unwrap().contains("too slow"));

        // Final candidate disables low-speed cutoff; only full stall triggers abort.
        let mut last =
            DownloadSpeedWatchdog::with_params(1_000, 100 * 1024, 4_000, 6_000, 8_000, false);
        assert!(last.on_chunk(6_000, 20 * 1024).is_none());
        assert!(last.evaluate(11_500).is_none());
        assert!(last.evaluate(12_100).unwrap().contains("stalled"));

        let url = "https://github.com/Surfire/Vela/releases/download/v0.6.2-rc.1/Vela-0.6.2-rc.1-win64-setup.exe";
        let mirrors = vec![
            "https://gh-proxy.org/".to_string(),
            "https://ghfast.top/".to_string(),
            "https://hk.gh-proxy.com/".to_string(),
        ];
        let ordered = build_download_candidates(url, &mirrors, true, Some("https://ghfast.top/"));
        let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "https://ghfast.top/",
                "https://gh-proxy.org/",
                "https://hk.gh-proxy.com/",
                "direct"
            ]
        );

        let mut scores = std::collections::HashMap::new();
        scores.insert(
            "https://gh-proxy.org/".to_string(),
            ProbeScore {
                candidate_id: "https://gh-proxy.org/".to_string(),
                bytes_per_sec: 160_000,
                elapsed_ms: 400,
            },
        );
        scores.insert(
            "https://hk.gh-proxy.com/".to_string(),
            ProbeScore {
                candidate_id: "https://hk.gh-proxy.com/".to_string(),
                bytes_per_sec: 320_000,
                elapsed_ms: 200,
            },
        );
        let mut failed = std::collections::HashSet::new();
        failed.insert("direct".to_string());
        let ranked = rank_candidates_with_probe_scores(ordered, &scores, &failed);
        let ranked_ids: Vec<&str> = ranked.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ranked_ids,
            vec![
                "https://hk.gh-proxy.com/",
                "https://gh-proxy.org/",
                "https://ghfast.top/",
                "direct"
            ]
        );
    }

    #[test]
    fn stale_cdn_race_never_shadows_fresher_direct_cdn_or_mirror_release() {
        assert!(
            !UPDATE_FEED_CDN_BASES
                .iter()
                .any(|base| base.contains("gcore.jsdelivr.net")),
            "gcore.jsdelivr.net must not be actively polled"
        );

        let make_manifest = |ver: &str, build: &str| WindowsReleaseManifest {
            version: ver.to_string(),
            build: build.to_string(),
            url: format!(
                "https://github.com/Surfire/Vela/releases/download/v{ver}/Vela-{ver}-win64-setup.exe"
            ),
            sha256: "e".repeat(64),
            size: 1024,
            notes: format!("Release {ver}"),
            ..WindowsReleaseManifest::default()
        };

        // 1. Fast stale CDN (UpToDate rc.2 <= installed rc.4) MUST NOT cancel slower Direct GitHub (Available rc.5).
        {
            let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
            let tx_cdn1 = tx.clone();
            let tx_cdn2 = tx.clone();
            let tx_dir = tx.clone();
            drop(tx);

            let rc5 = make_manifest("0.7.0-rc.5", "26");
            std::thread::spawn(move || {
                let _ = tx_cdn1.send(RaceMsg::Cdn(Ok(UpdateCheckOutcome::UpToDate {
                    current: "0.7.0-rc.4".to_string(),
                    latest: "0.7.0-rc.2".to_string(),
                })));
            });
            std::thread::spawn(move || {
                let _ = tx_cdn2.send(RaceMsg::Cdn(Ok(UpdateCheckOutcome::UpToDate {
                    current: "0.7.0-rc.4".to_string(),
                    latest: "0.7.0-rc.2".to_string(),
                })));
            });
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                let _ = tx_dir.send(RaceMsg::Direct(Ok(UpdateCheckOutcome::Available {
                    manifest: rc5,
                })));
            });

            let (outcome, via_direct) = race_update_check_channel(
                &rx,
                true,
                2,
                Duration::from_secs(2),
                Duration::from_millis(200),
                Duration::from_millis(500),
            )
            .unwrap();
            assert!(via_direct);
            assert!(matches!(
                outcome,
                UpdateCheckOutcome::Available { manifest } if manifest.version == "0.7.0-rc.5"
            ));
        }

        // 2. Direct fails + CDN #1 fast returns rc.4 + CDN #2 slower returns rc.5 -> MUST pick rc.5!
        {
            let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
            let tx_cdn1 = tx.clone();
            let tx_cdn2 = tx.clone();
            let tx_dir = tx.clone();
            drop(tx);

            let rc4 = make_manifest("0.7.0-rc.4", "25");
            let rc5 = make_manifest("0.7.0-rc.5", "26");
            std::thread::spawn(move || {
                let _ = tx_dir.send(RaceMsg::Direct(Err(DirectCheckFailure::Transport(
                    anyhow::anyhow!("direct blocked"),
                ))));
            });
            std::thread::spawn(move || {
                let _ = tx_cdn1.send(RaceMsg::Cdn(Ok(UpdateCheckOutcome::Available {
                    manifest: rc4,
                })));
            });
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                let _ = tx_cdn2.send(RaceMsg::Cdn(Ok(UpdateCheckOutcome::Available {
                    manifest: rc5,
                })));
            });

            let (outcome, via_direct) = race_update_check_channel(
                &rx,
                true,
                2,
                Duration::from_secs(2),
                Duration::from_millis(250),
                Duration::from_millis(500),
            )
            .unwrap();
            assert!(!via_direct);
            assert!(matches!(
                outcome,
                UpdateCheckOutcome::Available { manifest } if manifest.version == "0.7.0-rc.5"
            ));
        }

        // 3. Direct fails + ALL CDN nodes stale (rc.2 <= installed rc.4) -> MUST consult Tier-3 signed mirror and find rc.5!
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();
        let rc2_bytes = br#"{"version":"0.7.0-rc.2","build":"23","url":"https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.2/Vela-0.7.0-rc.2-win64-setup.exe","sha256":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}"#;
        let rc2_sig = signer.sign_base64(rc2_bytes).into_bytes();
        let rc5_bytes = br#"{"version":"0.7.0-rc.5","build":"26","url":"https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.5/Vela-0.7.0-rc.5-win64-setup.exe","sha256":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"}"#;
        let rc5_sig = signer.sign_base64(rc5_bytes).into_bytes();
        let mirror_manifest = apply_mirror_prefix_for_update_url(
            DEFAULT_GITHUB_MIRROR_PREFIXES[0],
            PRERELEASE_UPDATE_FEED_RAW_URL,
        )
        .unwrap();
        let mirror_sig = format!("{mirror_manifest}.sig");

        let rescued = check_for_updates_with_fetcher(
            "0.7.0-rc.4",
            UpdateChannel::Prerelease,
            &pub_hex,
            |url, _, _| {
                if url == DEFAULT_RELEASES_API_URL {
                    bail!("direct unreachable")
                } else if url.ends_with("windows-prerelease.json") && url.contains("jsdelivr.net") {
                    Ok(rc2_bytes.to_vec())
                } else if url.ends_with("windows-prerelease.json.sig")
                    && url.contains("jsdelivr.net")
                {
                    Ok(rc2_sig.clone())
                } else if url == mirror_manifest {
                    Ok(rc5_bytes.to_vec())
                } else if url == mirror_sig {
                    Ok(rc5_sig.clone())
                } else {
                    bail!("unavailable: {url}")
                }
            },
        )
        .unwrap();
        assert!(matches!(
            rescued,
            UpdateCheckOutcome::Available { manifest } if manifest.version == "0.7.0-rc.5"
        ));

        // 4. Direct fails + ALL CDN nodes stale on STABLE channel (0.8.3 <= installed 0.8.3) ->
        //    MUST rescue via single-hop mirrored `raw.githubusercontent.com/.../windows-stable.json`!
        let stable_old_bytes = br#"{"version":"0.8.3","build":"45","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        let stable_old_sig = signer.sign_base64(stable_old_bytes).into_bytes();
        let stable_new_bytes = br#"{"version":"0.8.4","build":"46","url":"https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-0.8.4-win64-setup.exe","sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#;
        let stable_new_sig = signer.sign_base64(stable_new_bytes).into_bytes();
        let mirror_stable_manifest = apply_mirror_prefix_for_update_url(
            DEFAULT_GITHUB_MIRROR_PREFIXES[0],
            STABLE_UPDATE_FEED_RAW_URL,
        )
        .unwrap();
        let mirror_stable_sig = format!("{mirror_stable_manifest}.sig");

        let rescued_stable = check_for_updates_with_fetcher(
            "0.8.3",
            UpdateChannel::Stable,
            &pub_hex,
            |url, _, _| {
                if url == DEFAULT_UPDATE_FEED_URL {
                    bail!("direct unreachable")
                } else if url.ends_with("windows-stable.json") && url.contains("jsdelivr.net") {
                    Ok(stable_old_bytes.to_vec())
                } else if url.ends_with("windows-stable.json.sig") && url.contains("jsdelivr.net") {
                    Ok(stable_old_sig.clone())
                } else if url == mirror_stable_manifest {
                    Ok(stable_new_bytes.to_vec())
                } else if url == mirror_stable_sig {
                    Ok(stable_new_sig.clone())
                } else {
                    bail!("unavailable: {url}")
                }
            },
        )
        .unwrap();
        assert!(matches!(
            rescued_stable,
            UpdateCheckOutcome::Available { manifest } if manifest.version == "0.8.4"
        ));
    }

    #[test]
    fn concurrent_loopback_tcp_stale_cdn_race_prefers_fresher_semver_build_and_fails_closed() {
        use std::io::{BufRead, BufReader, Read};
        use std::net::{TcpListener, TcpStream};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();

        let make_signed = |ver: &str, build: &str| -> (Vec<u8>, Vec<u8>) {
            let body = format!(
                r#"{{"version":"{ver}","build":"{build}","url":"https://github.com/Surfire/Vela/releases/download/v{ver}/Vela-{ver}-win64-setup.exe","sha256":"{}","size":4096,"notes":"Release {ver}"}}"#,
                "a".repeat(64)
            )
            .into_bytes();
            let sig = format!("{}\n", signer.sign_base64(&body)).into_bytes();
            (body, sig)
        };

        let (stale_rc2_body, stale_rc2_sig) = make_signed("0.7.0-rc.2", "23");
        let (mid_rc2_body, mid_rc2_sig) = make_signed("0.7.4-rc.2", "41");
        let (fresher_rc2_body, fresher_rc2_sig) = make_signed("0.7.4-rc.2", "42");
        let mut tampered_sig = fresher_rc2_sig.clone();
        tampered_sig[0] = if tampered_sig[0] == b'A' { b'B' } else { b'A' };

        let routes: Arc<std::collections::HashMap<String, (u64, Vec<u8>)>> =
            Arc::new(std::collections::HashMap::from([
                ("/cdn-stale/manifest.json".to_string(), (0, stale_rc2_body)),
                (
                    "/cdn-stale/manifest.json.sig".to_string(),
                    (0, stale_rc2_sig),
                ),
                (
                    "/cdn-mid-build/manifest.json".to_string(),
                    (0, mid_rc2_body),
                ),
                (
                    "/cdn-mid-build/manifest.json.sig".to_string(),
                    (0, mid_rc2_sig),
                ),
                (
                    "/fresher/manifest.json".to_string(),
                    (120, fresher_rc2_body.clone()),
                ),
                (
                    "/fresher/manifest.json.sig".to_string(),
                    (0, fresher_rc2_sig),
                ),
                (
                    "/direct-tampered/manifest.json".to_string(),
                    (40, fresher_rc2_body),
                ),
                (
                    "/direct-tampered/manifest.json.sig".to_string(),
                    (0, tampered_sig),
                ),
            ]));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let routes_srv = Arc::clone(&routes);

        let server_thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let routes_conn = Arc::clone(&routes_srv);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).is_err() {
                        return;
                    }
                    let path = req_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let mut hdr = String::new();
                    while reader.read_line(&mut hdr).is_ok() {
                        if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                            break;
                        }
                        hdr.clear();
                    }
                    let mut stream = reader.into_inner();
                    if let Some((delay_ms, body)) = routes_conn.get(&path) {
                        if *delay_ms > 0 {
                            std::thread::sleep(Duration::from_millis(*delay_ms));
                        }
                        let resp_hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp_hdr.as_bytes());
                        let _ = stream.write_all(body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    let _ = stream.flush();
                });
            }
        });

        let fetch_loopback = move |path: &str| -> Result<Vec<u8>> {
            let mut stream = TcpStream::connect(addr)?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(req.as_bytes())?;
            stream.flush()?;
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw)?;
            let sep = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .ok_or_else(|| anyhow::anyhow!("malformed HTTP response from loopback"))?;
            let head = std::str::from_utf8(&raw[..sep])?;
            if !head.starts_with("HTTP/1.1 200") {
                bail!("loopback returned {head}");
            }
            Ok(raw[sep + 4..].to_vec())
        };

        let fetch_and_eval = move |prefix: &str,
                                   current_ver: &str,
                                   current_build: Option<&str>,
                                   pk_hex: &str|
              -> Result<UpdateCheckOutcome> {
            let body = fetch_loopback(&format!("{prefix}/manifest.json"))?;
            let sig = fetch_loopback(&format!("{prefix}/manifest.json.sig"))?;
            let manifest = parse_and_verify_manifest(&body, Some(&sig), pk_hex, true, false)?;
            Ok(evaluate_manifest_with_build(
                current_ver,
                current_build,
                manifest,
            ))
        };

        // 1. Fast (<5ms) stale CDN returning UpToDate (0.7.0-rc.2 <= current 0.7.4-rc.1) vs
        //    slower (120ms) authoritative Direct GitHub returning 0.7.4-rc.2 (build 42): Direct MUST win.
        {
            let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
            let tx_cdn = tx.clone();
            let tx_dir = tx.clone();
            drop(tx);

            let pk_cdn = pub_hex.clone();
            let t_cdn = std::thread::spawn(move || {
                let res = fetch_and_eval("/cdn-stale", "0.7.4-rc.1", Some("40"), &pk_cdn);
                let _ = tx_cdn.send(RaceMsg::Cdn(res));
            });
            let pk_dir = pub_hex.clone();
            let t_dir = std::thread::spawn(move || {
                let res = fetch_and_eval("/fresher", "0.7.4-rc.1", Some("40"), &pk_dir)
                    .map_err(DirectCheckFailure::Security);
                let _ = tx_dir.send(RaceMsg::Direct(res));
            });

            let (outcome, via_direct) = race_update_check_channel(
                &rx,
                true,
                1,
                Duration::from_secs(3),
                Duration::from_millis(450),
                Duration::from_millis(700),
            )
            .unwrap();
            let _ = t_cdn.join();
            let _ = t_dir.join();
            assert!(via_direct);
            assert!(matches!(
                outcome,
                UpdateCheckOutcome::Available { manifest }
                    if manifest.version == "0.7.4-rc.2" && manifest.build == "42"
            ));
        }

        // 2. Direct blocked + fast (<5ms) CDN #1 returning older update (0.7.0-rc.2, build 23) +
        //    fast (<5ms) CDN #2 returning same SemVer older build (0.7.4-rc.2, build 41) +
        //    slower (120ms) CDN #3 returning fresher (0.7.4-rc.2, build 42): highest (SemVer, build) MUST win.
        {
            let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
            let tx_dir = tx.clone();
            let tx_cdn1 = tx.clone();
            let tx_cdn2 = tx.clone();
            let tx_cdn3 = tx.clone();
            drop(tx);

            let t_dir = std::thread::spawn(move || {
                let _ = tx_dir.send(RaceMsg::Direct(Err(DirectCheckFailure::Transport(
                    anyhow::anyhow!("direct unreachable"),
                ))));
            });
            let pk1 = pub_hex.clone();
            let t_cdn1 = std::thread::spawn(move || {
                let _ = tx_cdn1.send(RaceMsg::Cdn(fetch_and_eval(
                    "/cdn-stale",
                    "0.6.9",
                    Some("10"),
                    &pk1,
                )));
            });
            let pk2 = pub_hex.clone();
            let t_cdn2 = std::thread::spawn(move || {
                let _ = tx_cdn2.send(RaceMsg::Cdn(fetch_and_eval(
                    "/cdn-mid-build",
                    "0.6.9",
                    Some("10"),
                    &pk2,
                )));
            });
            let pk3 = pub_hex.clone();
            let t_cdn3 = std::thread::spawn(move || {
                let _ = tx_cdn3.send(RaceMsg::Cdn(fetch_and_eval(
                    "/fresher",
                    "0.6.9",
                    Some("10"),
                    &pk3,
                )));
            });

            let (outcome, via_direct) = race_update_check_channel(
                &rx,
                true,
                3,
                Duration::from_secs(3),
                Duration::from_millis(450),
                Duration::from_millis(700),
            )
            .unwrap();
            let _ = t_dir.join();
            let _ = t_cdn1.join();
            let _ = t_cdn2.join();
            let _ = t_cdn3.join();
            assert!(!via_direct);
            assert!(matches!(
                outcome,
                UpdateCheckOutcome::Available { manifest }
                    if manifest.version == "0.7.4-rc.2" && manifest.build == "42"
            ));
        }

        // 3. Fast (<5ms) CDN returns valid signed older update while Direct returns tampered Ed25519
        //    signature (40ms, inside grace window): race MUST fail closed immediately!
        {
            let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
            let tx_cdn = tx.clone();
            let tx_dir = tx.clone();
            drop(tx);

            let pk_cdn = pub_hex.clone();
            let t_cdn = std::thread::spawn(move || {
                let _ = tx_cdn.send(RaceMsg::Cdn(fetch_and_eval(
                    "/cdn-stale",
                    "0.6.9",
                    Some("10"),
                    &pk_cdn,
                )));
            });
            let pk_dir = pub_hex.clone();
            let t_dir = std::thread::spawn(move || {
                let res = fetch_and_eval("/direct-tampered", "0.6.9", Some("10"), &pk_dir)
                    .map_err(DirectCheckFailure::Security);
                let _ = tx_dir.send(RaceMsg::Direct(res));
            });

            let sec_res = race_update_check_channel(
                &rx,
                true,
                1,
                Duration::from_secs(3),
                Duration::from_millis(450),
                Duration::from_millis(700),
            );
            let _ = t_cdn.join();
            let _ = t_dir.join();
            let err = sec_res.expect_err("tampered Direct Ed25519 signature must fail closed");
            assert!(
                err.to_string().contains("Ed25519") || is_security_policy_error(&err),
                "unexpected error for tampered Direct signature: {err:#}"
            );
        }

        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(addr);
        let _ = server_thread.join();
    }

    #[test]
    fn portable_manifest_fields_validate_origin_hashes_and_download_atomically() {
        let (signer, _) = vela_domain::Ed25519SigningKey::generate().unwrap();
        let pub_hex = signer.public_key_hex();

        let zip_payload = b"PK-fake-verified-portable-archive-bytes";
        let zip_sha = sha256_hex_bytes(zip_payload);
        let exe_sha = sha256_hex_bytes(b"MZ-fake-vela-win-exe");
        let setup_sha = "1".repeat(64);

        // 1. Valid Ed25519-signed manifest with uppercase portable_sha256 / exe_sha256 normalizes to lowercase.
        let raw_json = format!(
            r#"{{"version":"0.8.3","build":"44","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","size":8192,"portable_url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-windows-x64-portable.zip","portable_sha256":"{}","portable_size":{},"exe_sha256":"{}","notes":"Zero-UAC silent update"}}"#,
            zip_sha.to_ascii_uppercase(),
            zip_payload.len(),
            exe_sha.to_ascii_uppercase()
        );
        let sig = format!("{}\n", signer.sign_base64(raw_json.as_bytes()));
        let parsed = parse_and_verify_manifest(
            raw_json.as_bytes(),
            Some(sig.as_bytes()),
            &pub_hex,
            true,
            false,
        )
        .unwrap();
        assert!(parsed.has_verified_portable_payload());
        assert!(parsed.has_official_github_release_urls());
        assert_eq!(parsed.portable_sha256.as_deref(), Some(zip_sha.as_str()));
        assert_eq!(parsed.exe_sha256.as_deref(), Some(exe_sha.as_str()));
        assert_eq!(parsed.portable_size, Some(zip_payload.len() as u64));

        // 2. Backwards compatibility: legacy manifest without portable fields still parses cleanly.
        let legacy_json = format!(
            r#"{{"version":"0.8.2","build":"43","url":"https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2-win64-setup.exe","sha256":"{setup_sha}","size":8192}}"#
        );
        let legacy = parse_release_manifest(legacy_json.as_bytes(), false).unwrap();
        assert!(!legacy.has_verified_portable_payload());
        assert!(legacy.portable_url.is_none());

        // 3. Untrusted portable_url origin, malformed portable_sha256, malformed exe_sha256, or oversized portable_size MUST fail closed.
        for bad in [
            format!(
                r#"{{"version":"0.8.3","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","portable_url":"https://evil.example.com/Vela-windows-x64-portable.zip","portable_sha256":"{zip_sha}","exe_sha256":"{exe_sha}"}}"#
            ),
            format!(
                r#"{{"version":"0.8.3","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","portable_url":"https://objects.githubusercontent.com/github-production-release-asset/123","portable_sha256":"{zip_sha}","exe_sha256":"{exe_sha}"}}"#
            ),
            format!(
                r#"{{"version":"0.8.3","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","portable_url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-windows-x64-portable.zip","portable_sha256":"bad-hex","exe_sha256":"{exe_sha}"}}"#
            ),
            format!(
                r#"{{"version":"0.8.3","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","portable_url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-windows-x64-portable.zip","portable_sha256":"{zip_sha}","exe_sha256":"1234"}}"#
            ),
            format!(
                r#"{{"version":"0.8.3","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-0.8.3-win64-setup.exe","sha256":"{setup_sha}","portable_url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-windows-x64-portable.zip","portable_sha256":"{zip_sha}","portable_size":0,"exe_sha256":"{exe_sha}"}}"#
            ),
        ] {
            assert!(
                parse_release_manifest(bad.as_bytes(), false).is_err(),
                "expected invalid portable manifest to fail: {bad}"
            );
        }

        // 4. download_and_verify_portable_zip_with_ops rejects tampered mirror & succeeds on valid SHA-256.
        let dir = std::env::temp_dir().join(format!("vela-upd-portable-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let bad_dl = download_and_verify_portable_zip_with_ops(
            &parsed,
            &dir,
            |_, file, _, _| {
                file.write_all(b"corrupted-zip")?;
                Ok(())
            },
            Vec::new,
        );
        assert!(bad_dl.is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        let zip_path = download_and_verify_portable_zip_with_ops(
            &parsed,
            &dir,
            |_, file, _, _| {
                file.write_all(zip_payload)?;
                Ok(())
            },
            Vec::new,
        )
        .unwrap();
        assert_eq!(
            zip_path.file_name().unwrap().to_string_lossy(),
            "Vela-0.8.3-windows-x64-portable.zip"
        );
        assert_eq!(fs::read(&zip_path).unwrap(), zip_payload);

        let _ = fs::remove_dir_all(&dir);
    }
}
