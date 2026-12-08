//! SemVer 2.0 + Stable/RC channel update checker (`vela-update-windows.json`)
//! with HTTPS enforcement and SHA-256 verification.

use crate::config::UpdateChannel;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Default GitHub Releases manifest feed URL for Windows Vela stable builds.
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://github.com/Surfire/Vela/releases/latest/download/vela-update-windows.json";

/// GitHub Releases API URL used to discover prerelease manifests when `UpdateChannel::Prerelease` is selected.
pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/Surfire/Vela/releases?per_page=10";

/// Asset filename published in GitHub Releases for Windows update checks.
pub const WINDOWS_MANIFEST_ASSET_NAME: &str = "vela-update-windows.json";

/// Maximum accepted manifest JSON size (256 KiB).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// Maximum accepted installer download size (256 MiB).
pub const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;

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
}

/// Outcome of comparing the running version against the fetched release feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateCheckOutcome {
    Available { manifest: WindowsReleaseManifest },
    UpToDate { current: String, latest: String },
    Error { message: String },
}

/// Parsed SemVer 2.0.0 version supporting prerelease precedence (`0.1.0-rc.1 < 0.1.0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdentifier>,
}

impl SemVer {
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

/// Single dot-separated prerelease identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreIdentifier {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreIdentifier {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdentifier {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            },
            non_eq => non_eq,
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver_num(raw: &str) -> Result<u64> {
    ensure!(
        !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()),
        "invalid numeric SemVer component '{raw}'"
    );
    ensure!(
        raw == "0" || !raw.starts_with('0'),
        "SemVer numeric component '{raw}' cannot have leading zeros"
    );
    raw.parse::<u64>()
        .with_context(|| format!("SemVer numeric component '{raw}' out of range"))
}

/// Parses a SemVer string (`major.minor.patch[-pre][+build]`, optional leading `v`).
pub fn parse_semver(raw: &str) -> Result<SemVer> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v
        .split_once('+')
        .map_or(without_v, |(core, _)| core);
    let (core, pre_raw) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major = parse_semver_num(parts.next().context("missing major version")?)?;
    let minor = parse_semver_num(parts.next().context("missing minor version")?)?;
    let patch = parse_semver_num(parts.next().context("missing patch version")?)?;
    ensure!(
        parts.next().is_none(),
        "unexpected extra version components in '{raw}'"
    );

    let mut pre = Vec::new();
    if let Some(pre_str) = pre_raw {
        ensure!(
            !pre_str.is_empty(),
            "empty prerelease suffix in SemVer '{raw}'"
        );
        for seg in pre_str.split('.') {
            ensure!(
                !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid SemVer prerelease identifier '{seg}'"
            );
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                pre.push(PreIdentifier::Numeric(parse_semver_num(seg)?));
            } else {
                pre.push(PreIdentifier::AlphaNumeric(seg.to_string()));
            }
        }
    }

    Ok(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

/// Returns `true` when `candidate` is strictly newer than `current` per SemVer 2.0.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let Ok(cand) = parse_semver(candidate) else {
        return false;
    };
    let Ok(curr) = parse_semver(current) else {
        return false;
    };
    cand > curr
}

/// Validated download URL parts for WinHTTP transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedDownloadUrl {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Enforces HTTPS (or loopback HTTP in test mode), rejects embedded credentials and whitespace.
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
    if !is_https {
        ensure!(
            host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "[::1]",
            "plain HTTP is only permitted for loopback in tests"
        );
    }

    Ok(ValidatedDownloadUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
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

/// Computes lowercase SHA-256 hex of an in-memory buffer.
pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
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
        let is_pre = rel.prerelease || ver.is_prerelease();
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

/// Checks GitHub Releases for a newer Windows host version using native WinHTTP on Windows.
pub fn check_for_updates(current_version: &str, channel: UpdateChannel) -> UpdateCheckOutcome {
    match check_for_updates_inner(current_version, channel) {
        Ok(outcome) => outcome,
        Err(err) => UpdateCheckOutcome::Error {
            message: err.to_string(),
        },
    }
}

fn check_for_updates_inner(
    current_version: &str,
    channel: UpdateChannel,
) -> Result<UpdateCheckOutcome> {
    let manifest_url = match channel {
        UpdateChannel::Stable => DEFAULT_UPDATE_FEED_URL.to_string(),
        UpdateChannel::Prerelease => {
            let api_bytes = http_get_bytes(DEFAULT_RELEASES_API_URL, 1024 * 1024, false)?;
            match select_manifest_url_from_github_releases(&api_bytes, channel)? {
                Some(url) => url,
                None => DEFAULT_UPDATE_FEED_URL.to_string(),
            }
        }
    };
    let manifest_bytes = http_get_bytes(&manifest_url, MAX_MANIFEST_BYTES, false)?;
    let manifest = parse_release_manifest(&manifest_bytes, false)?;
    Ok(evaluate_manifest(current_version, manifest))
}

#[cfg(windows)]
fn http_get_bytes(url: &str, max_bytes: usize, allow_loopback_http: bool) -> Result<Vec<u8>> {
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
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

    let parsed = validate_download_url(url, allow_loopback_http)?;
    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };

    let agent_w = to_wide("VelaHost-Windows/0.1");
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
    unsafe { WinHttpSetTimeouts(session.0, 5_000, 10_000, 15_000, 30_000) }
        .context("WinHttpSetTimeouts failed")?;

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

    let redirect_policy = if parsed.is_https {
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_le_bytes()
    } else {
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes()
    };
    unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
    }
    .context("WinHttpSetOption(REDIRECT_POLICY) failed")?;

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
    ensure!(
        (200..300).contains(&status),
        "update endpoint returned HTTP {status}"
    );

    let mut out = Vec::new();
    loop {
        let mut avail: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }
            .context("WinHttpQueryDataAvailable")?;
        if avail == 0 {
            break;
        }
        let chunk_len = (avail as usize).min(64 * 1024);
        ensure!(
            out.len().saturating_add(chunk_len) <= max_bytes,
            "HTTP response exceeded {max_bytes} bytes limit"
        );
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
        out.extend_from_slice(&chunk[..read as usize]);
    }
    Ok(out)
}

#[cfg(not(windows))]
fn http_get_bytes(_url: &str, _max_bytes: usize, _allow_loopback_http: bool) -> Result<Vec<u8>> {
    anyhow::bail!("native WinHTTP update fetch is only available on Windows")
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
    fn rejects_insecure_http_and_userinfo_urls() {
        assert!(validate_download_url("http://github.com/Surfire/Vela/x.exe", false).is_err());
        assert!(validate_download_url("https://user:pass@github.com/x.exe", false).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/x.exe", true).is_ok());
    }
}
