//! SemVer 2.0 + Stable/RC channel update checker (`vela-update-windows.json`)
//! backed by shared `vela-domain` (SemVer 2.0, origin-pinned GitHub Releases URL validation,
//! Ed25519 detached manifest signatures) plus SHA-256 streaming & Win32 Authenticode (`WinVerifyTrust`).

use crate::config::UpdateChannel;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub build: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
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

/// Returns `true` when `candidate` is strictly newer than `current` per shared `vela-domain` SemVer 2.0.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    vela_domain::is_newer_release(current, None, candidate, None).unwrap_or(false)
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
    ensure!(
        !trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace),
        "download URL must be non-empty without whitespace"
    );
    let (is_https, rest, default_port) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r, 443u16)
    } else if allow_loopback_http && let Some(r) = trimmed.strip_prefix("http://") {
        (false, r, 80u16)
    } else {
        anyhow::bail!("download URL must use https://");
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    ensure!(
        !authority.contains('@'),
        "download URL cannot include userinfo credentials"
    );
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let parsed_port: u16 = p.parse().context("invalid port in download URL")?;
        (h.to_string(), parsed_port)
    } else {
        (authority.to_string(), default_port)
    };
    ensure!(!host.is_empty(), "download URL missing host");
    let loopback = is_loopback_host(&host);
    if !is_https {
        ensure!(
            loopback,
            "plain HTTP is only permitted for loopback in tests"
        );
    } else if !(allow_loopback_http && loopback) {
        let kind = if host.eq_ignore_ascii_case("api.github.com") {
            ReleaseUrlKind::Api
        } else {
            ReleaseUrlKind::Download
        };
        validate_release_url(trimmed, kind).map_err(|err| anyhow::anyhow!("{err}"))?;
    }

    Ok(ValidatedDownloadUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

/// Validates `raw` against an explicit [`FetchOriginPolicy`] (enforced on both the initial
/// request and every manual HTTP `Location` redirect hop in WinHTTP).
pub fn validate_url_for_policy(
    raw: &str,
    policy: &FetchOriginPolicy,
) -> Result<ValidatedDownloadUrl> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty()
            && !trimmed
                .bytes()
                .any(|b| b <= 0x20 || b == 0x7F || b == b'\\'),
        "URL must be non-empty without whitespace, control, or backslash characters"
    );

    match policy {
        FetchOriginPolicy::DirectApi => {
            validate_release_url(trimmed, ReleaseUrlKind::Api)
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            parse_https_parts(trimmed)
        }
        FetchOriginPolicy::DirectDownload => {
            validate_release_url(trimmed, ReleaseUrlKind::Download)
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            parse_https_parts(trimmed)
        }
        FetchOriginPolicy::CdnFeed => {
            validate_cdn_feed_url(trimmed).map_err(|err| anyhow::anyhow!("{err}"))?;
            parse_https_parts(trimmed)
        }
        FetchOriginPolicy::Mirror { host: allowed_host } => {
            let parts = parse_https_parts(trimmed)?;
            let is_mirror_host = parts.host.eq_ignore_ascii_case(allowed_host);
            let is_direct_release = validate_release_url(trimmed, ReleaseUrlKind::Download).is_ok();
            ensure!(
                is_mirror_host || is_direct_release,
                "redirected mirror URL host '{}' is neither mirror '{}' nor pinned GitHub release origin",
                parts.host,
                allowed_host
            );
            let path_only = parts
                .path_and_query
                .split(['?', '#'])
                .next()
                .unwrap_or(&parts.path_and_query);
            ensure!(
                !path_only.split('/').any(|seg| seg == ".."),
                "mirror URL must not contain '..' traversal segments"
            );
            Ok(parts)
        }
        FetchOriginPolicy::LoopbackTest => validate_download_url(trimmed, true),
    }
}

fn parse_https_parts(trimmed: &str) -> Result<ValidatedDownloadUrl> {
    let rest = trimmed
        .strip_prefix("https://")
        .context("URL must use https://")?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    ensure!(
        !authority.is_empty() && !authority.contains('@'),
        "URL authority must be non-empty and must not contain userinfo"
    );
    let (host, port) = match authority.split_once(':') {
        Some((h, "443")) => (h.to_string(), 443u16),
        Some(_) => bail!("custom ports are not permitted"),
        None => (authority.to_string(), 443u16),
    };
    ensure!(!host.is_empty(), "URL missing host");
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
    ensure!(!loc.is_empty(), "empty redirect Location header");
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
        bail!("unsupported relative redirect Location '{loc}'");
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
    verify_manifest_ed25519_encoded(public_key_encoded, manifest_bytes, signature_encoded)
        .map_err(|err| anyhow::anyhow!("{err}"))
}

/// Verifies a raw 64-byte Ed25519 detached update manifest signature using a 32-byte public key.
pub fn verify_manifest_ed25519_raw(
    public_key_32: &[u8],
    manifest_bytes: &[u8],
    signature_64: &[u8],
) -> Result<()> {
    verify_manifest_ed25519(public_key_32, manifest_bytes, signature_64)
        .map_err(|err| anyhow::anyhow!("{err}"))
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

/// Verifies a PE file's Windows Authenticode signature via Win32 `WinVerifyTrust`.
///
/// Always frees `hWVTStateData` via `WTD_STATEACTION_CLOSE` regardless of verification result.
pub fn verify_authenticode_signature(path: &Path) -> Result<AuthenticodeStatus> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{GetLastError, HANDLE, HWND, TRUST_E_NOSIGNATURE};
        use windows::Win32::Security::WinTrust::{
            WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
            WTD_CHOICE_FILE, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
            WTD_UI_NONE, WinVerifyTrust,
        };
        use windows_core::PCWSTR;

        const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B_0001_u32 as i32;
        const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B_0003_u32 as i32;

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

        // Always release WinTrust state data before returning.
        trust_data.dwStateAction = WTD_STATEACTION_CLOSE;
        let _ =
            unsafe { WinVerifyTrust(invalid_hwnd, &mut action_guid, (&raw mut trust_data).cast()) };

        if status == 0 {
            Ok(AuthenticodeStatus::Valid)
        } else if status == TRUST_E_NOSIGNATURE.0
            && (last_err == 0
                || last_err == TRUST_E_NOSIGNATURE.0
                || last_err == TRUST_E_SUBJECT_FORM_UNKNOWN
                || last_err == TRUST_E_PROVIDER_UNKNOWN)
        {
            Ok(AuthenticodeStatus::Unsigned)
        } else {
            let code = if status == TRUST_E_NOSIGNATURE.0 && last_err != 0 {
                last_err
            } else {
                status
            };
            Ok(AuthenticodeStatus::Invalid { status_code: code })
        }
    }
    #[cfg(not(windows))]
    {
        ensure!(
            path.is_file(),
            "Authenticode target file does not exist: {}",
            path.display()
        );
        Ok(AuthenticodeStatus::Unsupported)
    }
}

/// Verifies a downloaded installer binary against `manifest` (SHA-256 + expected size) and
/// Win32 Authenticode (`WinVerifyTrust`).
///
/// Always rejects corrupted/untrusted Authenticode signatures; when `require_authenticode` is
/// `true` or `manifest.signer_thumbprint` is populated, unsigned binaries are also rejected.
pub fn verify_downloaded_installer(
    path: &Path,
    manifest: &WindowsReleaseManifest,
    require_authenticode: bool,
) -> Result<AuthenticodeStatus> {
    let expected_size = (manifest.size > 0).then_some(manifest.size);
    verify_file_sha256(path, &manifest.sha256, expected_size)?;

    let must_be_signed = require_authenticode || manifest.signer_thumbprint.is_some();
    let auth = verify_authenticode_signature(path)?;
    match auth {
        AuthenticodeStatus::Valid => Ok(AuthenticodeStatus::Valid),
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
    if parse_semver(current_version).is_err() {
        return UpdateCheckOutcome::Error {
            message: format!("invalid current version '{current_version}'"),
        };
    }
    if is_newer_version(&manifest.version, current_version) {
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
    match check_for_updates_inner(current_version, channel) {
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

fn check_for_updates_inner(
    current_version: &str,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    // Concurrent Happy-Eyeballs race: Direct GitHub (4.5s/6s) vs Ed25519-signed jsDelivr CDN nodes.
    // Whichever returns a valid verified outcome first wins immediately; any Ed25519 signature
    // failure from Direct GitHub fails closed and is never bypassed.
    enum RaceMsg {
        Direct(Result<UpdateCheckOutcome>),
        Cdn(Result<UpdateCheckOutcome>),
    }

    let (tx, rx) = std::sync::mpsc::channel::<RaceMsg>();
    let ver_direct = current_version.to_string();
    let tx_direct = tx.clone();
    std::thread::spawn(move || {
        let _ = tx_direct.send(RaceMsg::Direct(check_direct_github(&ver_direct, channel)));
    });

    let mut total_tasks = 1usize;
    for &base in UPDATE_FEED_CDN_BASES {
        let ver_cdn = current_version.to_string();
        let tx_cdn = tx.clone();
        total_tasks += 1;
        std::thread::spawn(move || {
            let _ = tx_cdn.send(RaceMsg::Cdn(check_signed_cdn_feed_from_base(
                base, &ver_cdn, channel,
            )));
        });
    }
    drop(tx);

    let mut direct_err: Option<anyhow::Error> = None;
    let mut last_err: Option<anyhow::Error> = None;
    for _ in 0..total_tasks {
        let Ok(msg) = rx.recv_timeout(Duration::from_secs(10)) else {
            break;
        };
        match msg {
            RaceMsg::Direct(Ok(outcome)) => {
                if let Ok(mut guard) = route_state().lock() {
                    guard.last_direct_succeeded = Some(true);
                }
                return Ok(outcome);
            }
            RaceMsg::Direct(Err(err)) => {
                let lower = err.to_string().to_ascii_lowercase();
                if lower.contains("signature") || lower.contains("ed25519") {
                    return Err(err);
                }
                direct_err = Some(err);
            }
            RaceMsg::Cdn(Ok(outcome)) => {
                if let Ok(mut guard) = route_state().lock() {
                    guard.last_direct_succeeded = Some(false);
                }
                return Ok(outcome);
            }
            RaceMsg::Cdn(Err(err)) => {
                last_err = Some(err);
            }
        }
    }

    // Tier 3: Signed `mirrors.json` + built-in HTTPS proxies (strictly fail-closed Ed25519).
    if let Ok(outcome) = check_signed_mirrors(current_version) {
        if let Ok(mut guard) = route_state().lock() {
            guard.last_direct_succeeded = Some(false);
        }
        return Ok(outcome);
    }
    Err(direct_err
        .or(last_err)
        .unwrap_or_else(|| anyhow::anyhow!("update check timed out across GitHub and CDN feeds")))
}

fn check_direct_github(
    current_version: &str,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    let manifest_url = match channel {
        UpdateChannel::Stable => DEFAULT_UPDATE_FEED_URL.to_string(),
        UpdateChannel::Prerelease => {
            let api_bytes = http_get_bytes_with_policy(
                DEFAULT_RELEASES_API_URL,
                1024 * 1024,
                &FetchOriginPolicy::DirectApi,
                DIRECT_PROBE_TIMEOUTS,
            )?;
            match select_manifest_url_from_github_releases(&api_bytes, channel)? {
                Some(url) => url,
                None => DEFAULT_UPDATE_FEED_URL.to_string(),
            }
        }
    };
    let manifest_bytes = http_get_bytes_with_policy(
        &manifest_url,
        MAX_MANIFEST_BYTES,
        &FetchOriginPolicy::DirectDownload,
        DIRECT_PROBE_TIMEOUTS,
    )?;
    let sig_url = format!("{manifest_url}.sig");
    let detached_sig = http_get_bytes_with_policy(
        &sig_url,
        MAX_SIGNATURE_BYTES,
        &FetchOriginPolicy::DirectDownload,
        DIRECT_PROBE_TIMEOUTS,
    )
    .ok();
    let require_sig = detached_sig.is_some();
    let manifest = parse_and_verify_manifest(
        &manifest_bytes,
        detached_sig.as_deref(),
        VELA_UPDATE_SIGNING_PUBKEY_HEX,
        require_sig,
        false,
    )?;
    Ok(evaluate_manifest(current_version, manifest))
}

fn check_signed_cdn_feed_from_base(
    base: &str,
    current_version: &str,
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
    ensure!(
        is_official_github_release_url(&manifest.url),
        "CDN manifest download URL is not official GitHub"
    );
    Ok(evaluate_manifest(current_version, manifest))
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

fn check_signed_mirrors(current_version: &str) -> Result<UpdateCheckOutcome> {
    let mirrors = resolve_github_mirrors();
    let direct_sig_url = format!("{DEFAULT_UPDATE_FEED_URL}.sig");
    let mut last_err = anyhow::anyhow!("all mirror sources failed verification");
    for prefix in mirrors {
        let Ok(mirrored_manifest) = apply_github_mirror_prefix(&prefix, DEFAULT_UPDATE_FEED_URL)
        else {
            continue;
        };
        let Ok(mirrored_sig) = apply_github_mirror_prefix(&prefix, &direct_sig_url) else {
            continue;
        };
        let Ok(parsed_prefix) = parse_https_parts(&prefix) else {
            continue;
        };
        let policy = FetchOriginPolicy::Mirror {
            host: parsed_prefix.host,
        };
        let Ok(manifest_bytes) = http_get_bytes_with_policy(
            &mirrored_manifest,
            MAX_MANIFEST_BYTES,
            &policy,
            CDN_PROBE_TIMEOUTS,
        ) else {
            continue;
        };
        let Ok(sig_bytes) = http_get_bytes_with_policy(
            &mirrored_sig,
            MAX_SIGNATURE_BYTES,
            &policy,
            CDN_PROBE_TIMEOUTS,
        ) else {
            continue;
        };
        match parse_and_verify_manifest(
            &manifest_bytes,
            Some(&sig_bytes),
            VELA_UPDATE_SIGNING_PUBKEY_HEX,
            true,
            false,
        ) {
            Ok(manifest) if is_official_github_release_url(&manifest.url) => {
                return Ok(evaluate_manifest(current_version, manifest));
            }
            Ok(_) => {
                last_err = anyhow::anyhow!("mirror manifest URL is not official GitHub");
            }
            Err(err) => {
                last_err = err;
            }
        }
    }
    Err(last_err)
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
/// watchdog failover, and strict SHA-256 (+ size + Win32 Authenticode) verification before moving
/// atomically into `dest_dir`.
pub fn download_and_verify_installer(
    manifest: &WindowsReleaseManifest,
    dest_dir: &Path,
) -> Result<(PathBuf, AuthenticodeStatus)> {
    ensure!(
        validate_download_url(&manifest.url, false).is_ok(),
        "refusing untrusted installer URL"
    );
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("failed to create updates dir {}", dest_dir.display()))?;

    let safe_ver: String = manifest
        .version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_path = dest_dir.join(format!("Vela-{safe_ver}-win64-setup.exe"));
    let part_path = dest_dir.join(format!(
        "Vela-{safe_ver}-win64-setup.{}.part",
        std::process::id()
    ));
    let _ = fs::remove_file(&part_path);

    let (prefer_mirrors, last_fastest) = route_state()
        .lock()
        .map(|g| (g.last_direct_succeeded == Some(false), g.last_fastest_mirror.clone()))
        .unwrap_or((false, None));
    let mirrors = if is_official_github_release_url(&manifest.url) {
        resolve_github_mirrors()
    } else {
        Vec::new()
    };
    let initial_candidates = build_download_candidates(
        &manifest.url,
        &mirrors,
        prefer_mirrors,
        last_fastest.as_deref(),
    );
    let candidates = if prefer_mirrors && initial_candidates.len() > 1 {
        rank_candidates_by_live_probe(initial_candidates)
    } else {
        initial_candidates
    };

    let mut last_err: Option<anyhow::Error> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let has_more = idx + 1 < candidates.len();
        let _ = fs::remove_file(&part_path);
        if let Err(err) = http_download_file_with_policy(
            &cand.url,
            &part_path,
            MAX_INSTALLER_BYTES,
            &cand.policy,
            has_more,
        ) {
            let _ = fs::remove_file(&part_path);
            last_err = Some(err);
            continue;
        }
        match verify_downloaded_installer(&part_path, manifest, false) {
            Ok(status) => {
                let _ = fs::remove_file(&final_path);
                fs::rename(&part_path, &final_path)
                    .context("failed to finalize verified installer")?;
                if let Ok(mut guard) = route_state().lock() {
                    guard.last_direct_succeeded = Some(cand.is_direct);
                    if let Some(prefix) = &cand.mirror_prefix {
                        guard.last_fastest_mirror = Some(prefix.clone());
                    }
                }
                return Ok((final_path, status));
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
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("all installer download sources failed")))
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
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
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
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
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
            ensure!(hop < MAX_REDIRECT_HOPS, "too many HTTP redirects");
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
            ensure!(
                loc_bytes > 0 && loc_bytes <= 8192,
                "redirect missing valid Location header"
            );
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
    bail!("too many HTTP redirects")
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
fn http_download_file_with_policy(
    url: &str,
    dest_path: &Path,
    max_bytes: u64,
    policy: &FetchOriginPolicy,
    enforce_min_throughput: bool,
) -> Result<()> {
    let mut file = File::create(dest_path)
        .with_context(|| format!("failed to create download file {}", dest_path.display()))?;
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
    file.sync_all()?;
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
fn http_download_file_with_policy(
    _url: &str,
    _dest_path: &Path,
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
    fn watchdog_and_mirror_candidate_ranking_enforces_speed_floor_with_final_candidate_immunity() {
        let mut wd = DownloadSpeedWatchdog::with_params(
            1_000,
            100 * 1024,
            4_000,
            6_000,
            8_000,
            true,
        );
        assert!(wd.on_chunk(3_000, 60 * 1024).is_none());
        let slow = wd.on_chunk(5_500, 30 * 1024);
        assert!(slow.is_some());
        assert!(slow.unwrap().contains("too slow"));

        // Final candidate disables low-speed cutoff; only full stall triggers abort.
        let mut last = DownloadSpeedWatchdog::with_params(
            1_000,
            100 * 1024,
            4_000,
            6_000,
            8_000,
            false,
        );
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
}
