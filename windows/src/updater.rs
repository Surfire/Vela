//! SemVer 2.0 + Stable/RC channel update checker (`vela-update-windows.json`)
//! backed by shared `vela-domain` (SemVer 2.0, origin-pinned GitHub Releases URL validation,
//! Ed25519 detached manifest signatures) plus SHA-256 streaming & Win32 Authenticode (`WinVerifyTrust`).

use crate::config::UpdateChannel;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;
pub use vela_domain::semver::{PreReleaseId, SemVer};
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
}
