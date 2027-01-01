//! Zero-UAC, Zero-LPE autonomous & silent Windows self-upgrade engine.
//!
//! Cohesive cross-platform core powering:
//! 1. Pure-Rust hardened single-entry ZIP extractor (`vela-win.exe` only) with EOCD + Central
//!    Directory validation, path-traversal/symlink/encryption/zip-bomb defenses, IEEE 802.3 CRC32,
//!    streaming SHA-256, and Win32 Authenticode + pinned leaf-certificate SHA-256 verification.
//! 2. Pure decision state machine gating background `VelaHostService` silent upgrades on
//!    `auto_update && active_clients == 0 && idle_secs >= 60` (never interrupting active sessions)
//!    while applying user-requested updates immediately.
//! 3. Atomic `%ProgramData%\Vela\update-status.json` & `update-pending.json` persistence,
//!    NTFS running-executable atomic rename-swap (`MoveFileExW`), health-verified service restart
//!    with automatic rollback, and UAC-free `HKCU` Inno Setup `DisplayVersion` reconciliation.

use crate::config::{self, ServiceInstanceMarker};
use crate::updater::{
    self, AuthenticodeStatus, MAX_INSTALLER_BYTES, constant_time_eq, normalize_sha256_hex,
    normalize_signer_thumbprint, verify_authenticode_signature_with_thumbprint,
};
use anyhow::{Context, Result, bail, ensure};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Minimum continuous host idle duration (zero active clients + zero local HID activity) required
/// before a background `VelaHostService` poll applies a silent binary upgrade.
pub const AUTO_UPDATE_MIN_IDLE_SECS: u64 = 60;

/// Initial delay after `VelaHostService` startup before the first background update check.
pub const SERVICE_UPDATE_INITIAL_DELAY: Duration = Duration::from_secs(2 * 60);

/// Periodic background update polling interval inside `VelaHostService` on the Stable channel.
pub const SERVICE_UPDATE_POLL_INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// Periodic background update polling interval inside `VelaHostService` on the Prerelease (RC) channel.
pub const SERVICE_UPDATE_PRERELEASE_POLL_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Progressive retry backoff ladder after transient update check, download, or handoff errors.
pub const SERVICE_UPDATE_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];

/// Re-evaluation interval when a verified portable update is staged and waiting for host idle.
pub const SERVICE_UPDATE_PENDING_IDLE_RETRY: Duration = Duration::from_secs(15);

/// Outcome of checking and staging an update inside `VelaHostService`'s background updater loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceUpdatePrepareOutcome<T> {
    /// A verified newer release was downloaded/staged and is ready to hand off.
    Prepared(T),
    /// Host is already up to date (or release lacks a silent portable payload); resume steady poll cadence.
    UpToDate,
    /// Transient network, manifest, download, or verification error; schedule progressive retry backoff.
    TransientError,
}

/// Returns the steady-state background update polling interval for `channel`:
/// `60 min` on [`config::UpdateChannel::Prerelease`], `6 hours` on [`config::UpdateChannel::Stable`].
pub fn service_update_poll_interval_for_channel(channel: config::UpdateChannel) -> Duration {
    match channel {
        config::UpdateChannel::Stable => SERVICE_UPDATE_POLL_INTERVAL,
        config::UpdateChannel::Prerelease => SERVICE_UPDATE_PRERELEASE_POLL_INTERVAL,
    }
}

/// Computes the next wait duration for `VelaHostService`'s background updater loop.
///
/// - When `consecutive_failures == 0`, returns the channel's normal poll interval.
/// - When `consecutive_failures > 0`, selects `SERVICE_UPDATE_RETRY_BACKOFFS[(consecutive_failures - 1).min(len - 1)]`,
///   capped at the channel's normal poll interval.
pub fn next_service_update_wait(
    channel: config::UpdateChannel,
    consecutive_failures: u32,
) -> Duration {
    let poll_interval = service_update_poll_interval_for_channel(channel);
    if consecutive_failures == 0 || SERVICE_UPDATE_RETRY_BACKOFFS.is_empty() {
        return poll_interval;
    }
    let idx = (consecutive_failures.saturating_sub(1) as usize)
        .min(SERVICE_UPDATE_RETRY_BACKOFFS.len() - 1);
    SERVICE_UPDATE_RETRY_BACKOFFS[idx].min(poll_interval)
}

/// Maximum number of Central Directory entries accepted in a Vela Windows portable ZIP archive.
pub const MAX_PORTABLE_ZIP_ENTRIES: usize = 256;

/// Per-user Inno Setup 6 uninstall registry key (`AppId={{7E82D2B4-3C1A-49E1-8B59-9C0F2A4D61E0}}`).
pub const VELA_HKCU_UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{7E82D2B4-3C1A-49E1-8B59-9C0F2A4D61E0}_is1";

const ZIP_EOCD_SIG: u32 = 0x0605_4B50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4B50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4B50;
const ZIP_CD_SIG: u32 = 0x0201_4B50;
const ZIP_LFH_SIG: u32 = 0x0403_4B50;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_GP_ENCRYPTED_MASK: u16 = 0x0001 | (1 << 13);
const ZIP64_EXTRA_HEADER_ID: u16 = 0x0001;
const WIN_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Pure-Rust streaming IEEE 802.3 CRC-32 calculator (zero external crates).
#[derive(Clone, Copy, Debug)]
pub struct Crc32Hasher {
    state: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.state = crc;
    }

    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

/// Computes the IEEE 802.3 CRC-32 checksum of `bytes`.
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut h = Crc32Hasher::new();
    h.update(bytes);
    h.finalize()
}

fn read_u16_le(buf: &[u8], offset: usize) -> Result<u16> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow::anyhow!("truncated ZIP structure at offset {offset}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow::anyhow!("truncated ZIP structure at offset {offset}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Result<u64> {
    let slice = buf
        .get(offset..offset + 8)
        .ok_or_else(|| anyhow::anyhow!("truncated ZIP64 structure at offset {offset}"))?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn is_zip_entry_symlink_or_reparse(version_made_by: u16, external_attrs: u32) -> bool {
    let host_os = version_made_by >> 8;
    // Unix (3) or macOS/Darwin (19) stores `st_mode` in upper 16 bits (`S_IFMT = 0o170000`, `S_IFLNK = 0o120000`).
    let unix_mode_type = (external_attrs >> 16) & 0o170000;
    if (host_os == 3 || host_os == 19) && unix_mode_type == 0o120000 {
        return true;
    }
    // Even if `host_os` was forged, reject explicit `S_IFLNK` upper mode bits when non-zero.
    if unix_mode_type == 0o120000 {
        return true;
    }
    // DOS / Windows NTFS attributes live in low 16 bits when `host_os` is FAT/NTFS (0, 10, 11, 14).
    if matches!(host_os, 0 | 10 | 11 | 14)
        && (external_attrs & WIN_FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return true;
    }
    false
}

/// Validates a ZIP Central Directory member name against path traversal, drive letters, NTFS ADS,
/// leading slashes, control characters, and unexpected backslashes.
///
///Note: Windows PowerShell `Compress-Archive` emits `Licenses\LICENSE` with a backslash for the
/// bundled `Licenses` subdirectory while root `vela-win.exe` has no separator; backslashes outside
/// `Licenses\` are strictly rejected so `sub\vela-win.exe` or `..\vela-win.exe` always fail closed.
pub fn validate_portable_zip_member_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "portable ZIP contains empty entry name");
    ensure!(
        !name.bytes().any(|b| b <= 0x1F || b == 0x7F),
        "portable ZIP entry contains control characters"
    );
    ensure!(
        !name.starts_with('/') && !name.starts_with('\\'),
        "portable ZIP entry starts with root slash: {name}"
    );
    ensure!(
        !name.contains(':'),
        "portable ZIP entry contains drive letter or stream colon: {name}"
    );
    for seg in name.split(['/', '\\']) {
        ensure!(
            seg != "." && seg != "..",
            "portable ZIP entry contains path traversal segment: {name}"
        );
    }
    if name.contains('\\') {
        let lower = name.to_ascii_lowercase();
        ensure!(
            lower.starts_with("licenses\\")
                && !name[.."licenses\\".len()].contains("..")
                && !lower.ends_with(".exe"),
            "portable ZIP entry contains disallowed backslash path: {name}"
        );
    }
    // Never allow `vela-win.exe` inside a subdirectory (`sub/vela-win.exe`).
    if let Some(base) = name.rsplit(['/', '\\']).next()
        && base.eq_ignore_ascii_case("vela-win.exe")
    {
        ensure!(
            name == "vela-win.exe",
            "portable ZIP vela-win.exe must reside strictly at archive root, got '{name}'"
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct ZipTargetEntry {
    compression_method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn parse_zip64_extra(
    extra: &[u8],
    uncomp32: u32,
    comp32: u32,
    offset32: u32,
) -> Result<(u64, u64, u64)> {
    let mut uncomp = uncomp32 as u64;
    let mut comp = comp32 as u64;
    let mut offset = offset32 as u64;
    if uncomp32 != u32::MAX && comp32 != u32::MAX && offset32 != u32::MAX {
        return Ok((uncomp, comp, offset));
    }
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = read_u16_le(extra, pos)?;
        let data_size = read_u16_le(extra, pos + 2)? as usize;
        let data_start = pos + 4;
        let data_end = data_start.saturating_add(data_size);
        ensure!(data_end <= extra.len(), "truncated ZIP extra field");
        if header_id == ZIP64_EXTRA_HEADER_ID {
            let field = &extra[data_start..data_end];
            let mut cursor = 0usize;
            if uncomp32 == u32::MAX {
                uncomp = read_u64_le(field, cursor)?;
                cursor += 8;
            }
            if comp32 == u32::MAX {
                comp = read_u64_le(field, cursor)?;
                cursor += 8;
            }
            if offset32 == u32::MAX {
                offset = read_u64_le(field, cursor)?;
            }
            return Ok((uncomp, comp, offset));
        }
        pos = data_end;
    }
    bail!("ZIP entry requires ZIP64 extended information extra field (0x0001) but none was found")
}

fn locate_central_directory(file: &mut File, file_len: u64) -> Result<(u64, u64, u64)> {
    ensure!(file_len >= 22, "ZIP archive is smaller than 22-byte EOCD");
    let tail_len = file_len.min(22 + 65_535) as usize;
    let tail_start = file_len - (tail_len as u64);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    let mut found_eocd_rel: Option<usize> = None;
    for idx in (0..=tail_len - 22).rev() {
        if read_u32_le(&tail, idx)? == ZIP_EOCD_SIG {
            let comment_len = read_u16_le(&tail, idx + 20)? as usize;
            if idx + 22 + comment_len == tail_len {
                found_eocd_rel = Some(idx);
                break;
            }
        }
    }
    let eocd_rel = found_eocd_rel
        .ok_or_else(|| anyhow::anyhow!("missing valid ZIP End of Central Directory (EOCD)"))?;
    let eocd_abs = tail_start + (eocd_rel as u64);

    let disk_num = read_u16_le(&tail, eocd_rel + 4)?;
    let cd_disk = read_u16_le(&tail, eocd_rel + 6)?;
    let disk_entries = read_u16_le(&tail, eocd_rel + 8)?;
    let total_entries16 = read_u16_le(&tail, eocd_rel + 10)?;
    let cd_size32 = read_u32_le(&tail, eocd_rel + 12)?;
    let cd_offset32 = read_u32_le(&tail, eocd_rel + 16)?;

    if total_entries16 == u16::MAX || cd_size32 == u32::MAX || cd_offset32 == u32::MAX {
        ensure!(
            eocd_abs >= 20,
            "truncated ZIP64 End of Central Directory locator"
        );
        file.seek(SeekFrom::Start(eocd_abs - 20))?;
        let mut loc = [0u8; 20];
        file.read_exact(&mut loc)?;
        ensure!(
            read_u32_le(&loc, 0)? == ZIP64_EOCD_LOCATOR_SIG,
            "missing ZIP64 EOCD locator signature"
        );
        let loc_disk = read_u32_le(&loc, 4)?;
        let z64_offset = read_u64_le(&loc, 8)?;
        let total_disks = read_u32_le(&loc, 16)?;
        ensure!(
            loc_disk == 0 && total_disks <= 1,
            "multi-disk ZIP64 archives are not supported"
        );
        ensure!(
            z64_offset + 56 <= eocd_abs - 20,
            "invalid ZIP64 EOCD record offset"
        );
        file.seek(SeekFrom::Start(z64_offset))?;
        let mut z64 = [0u8; 56];
        file.read_exact(&mut z64)?;
        ensure!(
            read_u32_le(&z64, 0)? == ZIP64_EOCD_SIG,
            "invalid ZIP64 EOCD signature"
        );
        let z_disk = read_u32_le(&z64, 16)?;
        let z_cd_disk = read_u32_le(&z64, 20)?;
        let z_disk_entries = read_u64_le(&z64, 24)?;
        let z_total_entries = read_u64_le(&z64, 32)?;
        let z_cd_size = read_u64_le(&z64, 40)?;
        let z_cd_offset = read_u64_le(&z64, 48)?;
        ensure!(
            z_disk == 0 && z_cd_disk == 0 && z_disk_entries == z_total_entries,
            "multi-disk ZIP64 Central Directory is not permitted"
        );
        ensure!(
            z_cd_offset.saturating_add(z_cd_size) <= z64_offset,
            "ZIP64 Central Directory exceeds archive bounds"
        );
        return Ok((z_total_entries, z_cd_offset, z_cd_size));
    }

    ensure!(
        disk_num == 0 && cd_disk == 0 && disk_entries == total_entries16,
        "multi-disk ZIP archives are not permitted"
    );
    let cd_offset = cd_offset32 as u64;
    let cd_size = cd_size32 as u64;
    ensure!(
        cd_offset.saturating_add(cd_size) <= eocd_abs,
        "ZIP Central Directory exceeds archive bounds"
    );
    Ok((total_entries16 as u64, cd_offset, cd_size))
}

fn find_target_vela_exe_in_central_directory(
    file: &mut File,
    total_entries: u64,
    cd_offset: u64,
    cd_size: u64,
) -> Result<ZipTargetEntry> {
    ensure!(
        total_entries > 0 && total_entries <= (MAX_PORTABLE_ZIP_ENTRIES as u64),
        "portable ZIP entry count ({total_entries}) outside allowed 1..={MAX_PORTABLE_ZIP_ENTRIES}"
    );
    ensure!(
        cd_size <= 4 * 1024 * 1024,
        "portable ZIP Central Directory size ({cd_size}) exceeds 4 MiB safety cap"
    );

    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)?;

    let mut cursor = 0usize;
    let mut total_uncompressed: u64 = 0;
    let mut target: Option<ZipTargetEntry> = None;

    for _ in 0..total_entries {
        ensure!(
            cursor + 46 <= cd.len() && read_u32_le(&cd, cursor)? == ZIP_CD_SIG,
            "corrupt ZIP Central Directory entry header"
        );
        let version_made_by = read_u16_le(&cd, cursor + 4)?;
        let gp_flags = read_u16_le(&cd, cursor + 8)?;
        let method = read_u16_le(&cd, cursor + 10)?;
        let crc32 = read_u32_le(&cd, cursor + 16)?;
        let comp32 = read_u32_le(&cd, cursor + 20)?;
        let uncomp32 = read_u32_le(&cd, cursor + 24)?;
        let name_len = read_u16_le(&cd, cursor + 28)? as usize;
        let extra_len = read_u16_le(&cd, cursor + 30)? as usize;
        let comment_len = read_u16_le(&cd, cursor + 32)? as usize;
        let external_attrs = read_u32_le(&cd, cursor + 38)?;
        let lfh_offset32 = read_u32_le(&cd, cursor + 42)?;

        let name_start = cursor + 46;
        let extra_start = name_start.saturating_add(name_len);
        let comment_start = extra_start.saturating_add(extra_len);
        let next_cursor = comment_start.saturating_add(comment_len);
        ensure!(
            next_cursor <= cd.len(),
            "ZIP Central Directory entry extends past Central Directory end"
        );

        ensure!(
            (gp_flags & ZIP_GP_ENCRYPTED_MASK) == 0,
            "encrypted ZIP entries are strictly rejected"
        );
        ensure!(
            !is_zip_entry_symlink_or_reparse(version_made_by, external_attrs),
            "symlink / reparse-point ZIP entries are strictly rejected"
        );

        let name = std::str::from_utf8(&cd[name_start..extra_start])
            .context("portable ZIP entry filename is not valid UTF-8")?;
        validate_portable_zip_member_name(name)?;

        let (uncomp_size, comp_size, lfh_offset) = parse_zip64_extra(
            &cd[extra_start..comment_start],
            uncomp32,
            comp32,
            lfh_offset32,
        )?;
        ensure!(
            uncomp_size <= MAX_INSTALLER_BYTES && comp_size <= MAX_INSTALLER_BYTES,
            "ZIP entry '{name}' exceeds {MAX_INSTALLER_BYTES}-byte zip-bomb cap"
        );
        total_uncompressed = total_uncompressed.saturating_add(uncomp_size);
        ensure!(
            total_uncompressed <= MAX_INSTALLER_BYTES,
            "portable ZIP total uncompressed payload exceeds {MAX_INSTALLER_BYTES}-byte zip-bomb cap"
        );

        if name == "vela-win.exe" {
            ensure!(
                target.is_none(),
                "portable ZIP contains duplicate vela-win.exe entries"
            );
            ensure!(
                method == ZIP_METHOD_STORED || method == ZIP_METHOD_DEFLATE,
                "unsupported ZIP compression method {method} for vela-win.exe"
            );
            ensure!(
                uncomp_size > 0,
                "portable ZIP vela-win.exe entry is empty (0 bytes)"
            );
            if method == ZIP_METHOD_STORED {
                ensure!(
                    comp_size == uncomp_size,
                    "stored ZIP entry compressed_size ({comp_size}) != uncompressed_size ({uncomp_size})"
                );
            }
            target = Some(ZipTargetEntry {
                compression_method: method,
                crc32,
                compressed_size: comp_size,
                uncompressed_size: uncomp_size,
                local_header_offset: lfh_offset,
            });
        }

        cursor = next_cursor;
    }

    target.ok_or_else(|| anyhow::anyhow!("portable ZIP does not contain root vela-win.exe"))
}

/// Extracts ONLY root `vela-win.exe` from `zip_path` into `dest_exe_path` via hardened sibling
/// temp staging, verifying EOCD + Central Directory integrity, streaming zip-bomb bounds
/// (`<= MAX_INSTALLER_BYTES`), IEEE CRC32, `expected_exe_sha256`, and Win32 Authenticode
/// (`WinVerifyTrust` + optional leaf certificate `expected_signer_thumbprint`).
pub fn extract_vela_win_exe_from_zip(
    zip_path: &Path,
    dest_exe_path: &Path,
    expected_exe_sha256: Option<&str>,
    expected_signer_thumbprint: Option<&str>,
) -> Result<(PathBuf, AuthenticodeStatus)> {
    extract_vela_win_exe_from_zip_with_auth_probe(
        zip_path,
        dest_exe_path,
        expected_exe_sha256,
        expected_signer_thumbprint,
        verify_authenticode_signature_with_thumbprint,
    )
}

/// Injectable core of [`extract_vela_win_exe_from_zip`] enabling cross-platform unit tests to
/// verify Authenticode failure rejection and leaf-certificate SHA-256 thumbprint pinning.
pub fn extract_vela_win_exe_from_zip_with_auth_probe<F>(
    zip_path: &Path,
    dest_exe_path: &Path,
    expected_exe_sha256: Option<&str>,
    expected_signer_thumbprint: Option<&str>,
    auth_probe: F,
) -> Result<(PathBuf, AuthenticodeStatus)>
where
    F: FnOnce(&Path) -> Result<(AuthenticodeStatus, Option<String>)>,
{
    config::reject_if_reparse_point(zip_path)?;
    ensure!(
        zip_path.is_file(),
        "portable ZIP archive does not exist: {}",
        zip_path.display()
    );
    if let Some(parent) = dest_exe_path.parent()
        && !parent.as_os_str().is_empty()
    {
        config::ensure_safe_directory_no_reparse(parent)?;
    }
    config::reject_if_reparse_point(dest_exe_path)?;

    let normalized_expected_sha = match expected_exe_sha256 {
        Some(raw) => Some(normalize_sha256_hex(raw)?),
        None => None,
    };
    let pinned_thumbprint = match expected_signer_thumbprint {
        Some(raw) => Some(normalize_signer_thumbprint(raw)?),
        None => None,
    };

    let mut zip_file = File::open(zip_path)
        .with_context(|| format!("failed to open portable ZIP {}", zip_path.display()))?;
    let file_len = zip_file.metadata()?.len();
    ensure!(
        file_len <= MAX_INSTALLER_BYTES,
        "portable ZIP size ({file_len}) exceeds {MAX_INSTALLER_BYTES} bytes limit"
    );

    let (total_entries, cd_offset, cd_size) = locate_central_directory(&mut zip_file, file_len)?;
    let entry = find_target_vela_exe_in_central_directory(
        &mut zip_file,
        total_entries,
        cd_offset,
        cd_size,
    )?;

    // Validate Local File Header (`PK\x03\x04`) matches Central Directory filename & bounds.
    ensure!(
        entry.local_header_offset.saturating_add(30) <= cd_offset,
        "vela-win.exe Local File Header overlaps Central Directory"
    );
    zip_file.seek(SeekFrom::Start(entry.local_header_offset))?;
    let mut lfh = [0u8; 30];
    zip_file.read_exact(&mut lfh)?;
    ensure!(
        read_u32_le(&lfh, 0)? == ZIP_LFH_SIG,
        "invalid Local File Header signature for vela-win.exe"
    );
    let lfh_flags = read_u16_le(&lfh, 6)?;
    let lfh_method = read_u16_le(&lfh, 8)?;
    let lfh_name_len = read_u16_le(&lfh, 26)? as usize;
    let lfh_extra_len = read_u16_le(&lfh, 28)? as usize;
    ensure!(
        (lfh_flags & ZIP_GP_ENCRYPTED_MASK) == 0 && lfh_method == entry.compression_method,
        "Local File Header flags/method mismatch Central Directory for vela-win.exe"
    );
    let mut lfh_name_buf = vec![0u8; lfh_name_len];
    zip_file.read_exact(&mut lfh_name_buf)?;
    ensure!(
        lfh_name_buf == b"vela-win.exe",
        "Local File Header filename does not match root 'vela-win.exe'"
    );
    let data_offset = entry
        .local_header_offset
        .saturating_add(30)
        .saturating_add(lfh_name_len as u64)
        .saturating_add(lfh_extra_len as u64);
    ensure!(
        data_offset.saturating_add(entry.compressed_size) <= cd_offset,
        "vela-win.exe compressed data overlaps Central Directory"
    );
    zip_file.seek(SeekFrom::Start(data_offset))?;

    let (mut staged_file, part_path) = updater::create_hardened_staging_file(dest_exe_path)?;
    let stream_res = (|| -> Result<(u64, u32, String)> {
        let bounded_raw = (&mut zip_file).take(entry.compressed_size);
        let mut reader: Box<dyn Read> = match entry.compression_method {
            ZIP_METHOD_STORED => Box::new(bounded_raw),
            ZIP_METHOD_DEFLATE => Box::new(DeflateDecoder::new(bounded_raw)),
            other => bail!("unsupported ZIP compression method {other}"),
        };

        let mut crc_hasher = Crc32Hasher::new();
        let mut sha_hasher = Sha256::new();
        let mut total_written: u64 = 0;
        let mut buf = [0u8; 64 * 1024];

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let next_total = total_written.saturating_add(n as u64);
            ensure!(
                next_total <= MAX_INSTALLER_BYTES,
                "zip-bomb detected: decompressed vela-win.exe exceeded {MAX_INSTALLER_BYTES} bytes"
            );
            ensure!(
                next_total <= entry.uncompressed_size,
                "zip-bomb / header mismatch: decompressed bytes ({next_total}) exceeded Central Directory size ({})",
                entry.uncompressed_size
            );
            crc_hasher.update(&buf[..n]);
            sha_hasher.update(&buf[..n]);
            staged_file.write_all(&buf[..n])?;
            total_written = next_total;
        }
        staged_file.flush()?;
        staged_file.sync_all()?;

        let digest = sha_hasher.finalize();
        let mut sha_hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut sha_hex, "{b:02x}");
        }
        Ok((total_written, crc_hasher.finalize(), sha_hex))
    })();
    drop(staged_file);

    let (actual_size, actual_crc, actual_sha) = match stream_res {
        Ok(vals) => vals,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    let verify_res = (|| -> Result<AuthenticodeStatus> {
        ensure!(
            actual_size == entry.uncompressed_size,
            "extracted vela-win.exe truncated: expected {} bytes, got {actual_size}",
            entry.uncompressed_size
        );
        ensure!(
            actual_crc == entry.crc32,
            "extracted vela-win.exe ZIP CRC-32 mismatch: expected 0x{:08x}, got 0x{actual_crc:08x}",
            entry.crc32
        );
        if let Some(ref expected_sha) = normalized_expected_sha {
            ensure!(
                constant_time_eq(actual_sha.as_bytes(), expected_sha.as_bytes()),
                "extracted vela-win.exe SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
            );
        }

        let must_be_signed = pinned_thumbprint.is_some();
        let (auth_status, actual_tp) = auth_probe(&part_path)?;
        match auth_status {
            AuthenticodeStatus::Valid => {
                if let Some(ref expected_tp) = pinned_thumbprint {
                    let raw_tp = actual_tp.ok_or_else(|| {
                        anyhow::anyhow!(
                            "Authenticode verification succeeded on vela-win.exe but leaf thumbprint could not be extracted"
                        )
                    })?;
                    let norm_tp = normalize_signer_thumbprint(&raw_tp)?;
                    ensure!(
                        constant_time_eq(norm_tp.as_bytes(), expected_tp.as_bytes()),
                        "extracted vela-win.exe Authenticode signer thumbprint mismatch"
                    );
                }
                Ok(AuthenticodeStatus::Valid)
            }
            AuthenticodeStatus::Invalid { status_code } => {
                bail!(
                    "extracted vela-win.exe Authenticode signature invalid (0x{:08x})",
                    status_code as u32
                );
            }
            AuthenticodeStatus::Unsigned => {
                if must_be_signed {
                    bail!("extracted vela-win.exe is unsigned but signer_thumbprint is required");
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
    })();

    let auth_status = match verify_res {
        Ok(status) => status,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    if let Err(err) = config::replace_file_atomic(&part_path, dest_exe_path)
        .context("failed to finalize extracted vela-win.exe atomically")
    {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    Ok((dest_exe_path.to_path_buf(), auth_status))
}

/// Trigger source for a Windows automatic/manual update cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUpdateTrigger {
    BackgroundPoll,
    UserRequested,
}

/// Pure policy decision emitted by [`decide_service_auto_update_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUpdateDecision {
    SkipUpToDate,
    SkipDisabled,
    WaitForIdle,
    ApplySilentPortable,
    FallbackLegacyInstaller,
}

/// Pure decision function governing `VelaHostService` silent upgrades:
/// - Anti-rollback / equal version (`!is_newer`) ALWAYS returns [`AutoUpdateDecision::SkipUpToDate`].
/// - [`AutoUpdateTrigger::BackgroundPoll`] applies ONLY when
///   `auto_update_enabled && has_portable_payload && active_clients == 0 && idle_secs >= 60`;
///   any active remote client or recent activity defers via [`AutoUpdateDecision::WaitForIdle`].
/// - [`AutoUpdateTrigger::UserRequested`] applies immediately (`ApplySilentPortable` when portable
///   payload is present, else `FallbackLegacyInstaller`).
pub fn decide_service_auto_update_action(
    trigger: AutoUpdateTrigger,
    auto_update_enabled: bool,
    active_clients: usize,
    idle_secs: u64,
    has_portable_payload: bool,
    is_newer: bool,
) -> AutoUpdateDecision {
    if !is_newer {
        return AutoUpdateDecision::SkipUpToDate;
    }
    match trigger {
        AutoUpdateTrigger::UserRequested => {
            if has_portable_payload {
                AutoUpdateDecision::ApplySilentPortable
            } else {
                AutoUpdateDecision::FallbackLegacyInstaller
            }
        }
        AutoUpdateTrigger::BackgroundPoll => {
            if !auto_update_enabled {
                return AutoUpdateDecision::SkipDisabled;
            }
            if !has_portable_payload {
                return AutoUpdateDecision::FallbackLegacyInstaller;
            }
            if active_clients > 0 || idle_secs < AUTO_UPDATE_MIN_IDLE_SECS {
                AutoUpdateDecision::WaitForIdle
            } else {
                AutoUpdateDecision::ApplySilentPortable
            }
        }
    }
}

/// Execution route selected when the user clicks "Install Update" in the desktop UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserInstallUpdateRoute {
    /// Signal `Global\VelaServiceTriggerUpdate` so `VelaHostService` upgrades silently (zero UAC).
    SignalSilentService,
    /// Download portable ZIP and self-swap user-mode `vela-win.exe` directly (zero UAC).
    StandaloneSelfSwap,
    /// Legacy `<= v0.8.2` service or legacy manifest lacking `portable_url`: run Inno Setup installer.
    LegacyInstaller,
}

/// Pure routing function selecting the optimal zero-UAC or fallback installer path for user-triggered
/// updates in the interactive UI.
pub fn decide_user_install_update_route(
    service_installed: bool,
    service_supports_silent_update: bool,
    has_portable_payload: bool,
    exe_dir_writable: bool,
) -> UserInstallUpdateRoute {
    if service_installed {
        if service_supports_silent_update && has_portable_payload {
            UserInstallUpdateRoute::SignalSilentService
        } else {
            UserInstallUpdateRoute::LegacyInstaller
        }
    } else if has_portable_payload && exe_dir_writable {
        UserInstallUpdateRoute::StandaloneSelfSwap
    } else {
        UserInstallUpdateRoute::LegacyInstaller
    }
}

/// Observable lifecycle phases persisted in `update-status.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatusPhase {
    #[default]
    Idle,
    Checking,
    Downloading,
    ReadyPendingIdle,
    Applying,
    Succeeded,
    RolledBack,
    Error,
}

/// Structured update status record persisted atomically at `%ProgramData%\Vela\update-status.json`
/// (service mode) or `%APPDATA%\Vela\updates\update-status.json` (standalone desktop mode).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatusRecord {
    pub phase: UpdateStatusPhase,
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub current_build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_build: Option<String>,
    #[serde(default)]
    pub message: String,
    pub updated_unix_ms: u64,
}

/// Protected (`SY` + `BA` only) transaction record written before `VelaHostService` swaps its
/// binary and consumed by `--complete-service-update` for verification and automatic rollback.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePendingRecord {
    pub previous_version: String,
    pub previous_build: String,
    pub target_version: String,
    pub target_build: String,
    pub target_exe_sha256: String,
    pub service_exe_path: String,
    pub backup_exe_path: String,
    pub started_unix_ms: u64,
}

/// Writes `record` atomically to `path` with an optional Windows DACL (`sddl`).
pub fn write_update_status_to(
    path: &Path,
    record: &UpdateStatusRecord,
    sddl: Option<&str>,
) -> Result<()> {
    let json =
        serde_json::to_string_pretty(record).context("failed to serialize UpdateStatusRecord")?;
    config::write_file_atomic_hardened_with_sddl(path, format!("{json}\n").as_bytes(), sddl)
        .with_context(|| format!("failed to write update status to {}", path.display()))
}

/// Writes `record` atomically to `%ProgramData%\Vela\update-status.json` with
/// [`config::SDDL_PROGRAM_DATA_ROOT`] (`SY+BA` full control, `Users` read-only).
pub fn write_system_update_status(record: &UpdateStatusRecord) -> Result<()> {
    #[cfg(windows)]
    if crate::service::is_running_as_system() {
        let _ = config::ensure_program_data_hardened();
        return write_update_status_to(
            &config::program_data_update_status_path(),
            record,
            Some(config::SDDL_PROGRAM_DATA_ROOT),
        );
    }
    write_update_status_to(&config::program_data_update_status_path(), record, None)
}

/// Writes `record` atomically to `%APPDATA%\Vela\updates\update-status.json` for standalone mode.
pub fn write_user_update_status(record: &UpdateStatusRecord) -> Result<()> {
    write_update_status_to(&config::user_update_status_path(), record, None)
}

/// Reads [`UpdateStatusRecord`] from `path`, returning `None` if absent or unreadable.
pub fn read_update_status_from(path: &Path) -> Option<UpdateStatusRecord> {
    if config::reject_if_reparse_point(path).is_err() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Reads the freshest relevant [`UpdateStatusRecord`] off the UI thread (`%ProgramData%\Vela\update-status.json`
/// when `prefer_system` is true, falling back to `%APPDATA%\Vela\updates\update-status.json`).
pub fn read_active_update_status(prefer_system: bool) -> Option<UpdateStatusRecord> {
    let sys = read_update_status_from(&config::program_data_update_status_path());
    let usr = read_update_status_from(&config::user_update_status_path());
    match (sys, usr) {
        (Some(s), Some(u)) => {
            if prefer_system {
                Some(s)
            } else if u.updated_unix_ms >= s.updated_unix_ms {
                Some(u)
            } else {
                Some(s)
            }
        }
        (Some(s), None) => Some(s),
        (None, Some(u)) => Some(u),
        (None, None) => None,
    }
}

/// Writes `record` atomically to `path` with optional SDDL.
pub fn write_update_pending_to(
    path: &Path,
    record: &UpdatePendingRecord,
    sddl: Option<&str>,
) -> Result<()> {
    let json =
        serde_json::to_string_pretty(record).context("failed to serialize UpdatePendingRecord")?;
    config::write_file_atomic_hardened_with_sddl(path, format!("{json}\n").as_bytes(), sddl)
        .with_context(|| format!("failed to write update-pending.json to {}", path.display()))
}

/// Writes `record` atomically to `%ProgramData%\Vela\update-pending.json` protected with
/// [`config::SDDL_PROGRAM_DATA_CERTS`] (`SYSTEM` + `Administrators` ONLY; zero `Users` access).
pub fn write_system_update_pending(record: &UpdatePendingRecord) -> Result<()> {
    #[cfg(windows)]
    if crate::service::is_running_as_system() {
        let _ = config::ensure_program_data_hardened();
        return write_update_pending_to(
            &config::program_data_update_pending_path(),
            record,
            Some(config::SDDL_PROGRAM_DATA_CERTS),
        );
    }
    write_update_pending_to(&config::program_data_update_pending_path(), record, None)
}

/// Reads [`UpdatePendingRecord`] from `path`.
pub fn read_update_pending_from(path: &Path) -> Option<UpdatePendingRecord> {
    if config::reject_if_reparse_point(path).is_err() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Reads [`UpdatePendingRecord`] from `%ProgramData%\Vela\update-pending.json`.
pub fn read_system_update_pending() -> Option<UpdatePendingRecord> {
    read_update_pending_from(&config::program_data_update_pending_path())
}

/// Removes `%ProgramData%\Vela\update-pending.json` best-effort.
pub fn remove_system_update_pending() {
    let path = config::program_data_update_pending_path();
    if config::reject_if_reparse_point(&path).is_ok() {
        let _ = fs::remove_file(path);
    }
}

/// Derives the canonical backup path (`<exe_filename>.old`, e.g. `vela-win.exe.old`) alongside `exe_path`.
pub fn backup_old_exe_path(exe_path: &Path) -> PathBuf {
    let mut os = exe_path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Returns `true` when `candidate_name` is a stale or retired backup of `exe_file_name`:
/// `<exe>.old`, `<exe>.old.<digits>`, or `<exe>.old.<digits>.<digits>` (collision suffix).
pub fn is_retired_backup_filename(exe_file_name: &str, candidate_name: &str) -> bool {
    if exe_file_name.is_empty() {
        return false;
    }
    let old_prefix = format!("{exe_file_name}.old");
    if candidate_name.eq_ignore_ascii_case(&old_prefix) {
        return true;
    }
    let dotted_prefix = format!("{old_prefix}.");
    if candidate_name.len() <= dotted_prefix.len() {
        return false;
    }
    let Some(head) = candidate_name.get(..dotted_prefix.len()) else {
        return false;
    };
    if !head.eq_ignore_ascii_case(&dotted_prefix) {
        return false;
    }
    let suffix = &candidate_name[dotted_prefix.len()..];
    let mut parts = suffix.split('.');
    let Some(ts) = parts.next() else {
        return false;
    };
    if ts.is_empty() || !ts.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(seq) => {
            !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit()) && parts.next().is_none()
        }
    }
}

/// If `path` points to a retired executable image (`<name>.exe.old`, `<name>.exe.old.<digits>`,
/// or `<name>.exe.old.<digits>.<digits>`), returns the canonical sibling path (`<name>.exe`).
///
/// Works identically for both Windows (`\`) and POSIX (`/`) path separators across platforms.
pub fn canonical_exe_path_from_retired_image(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    let sep_idx = raw.rfind(['/', '\\']);
    let file_start = sep_idx.map(|i| i + 1).unwrap_or(0);
    let file_name = &raw[file_start..];
    let lower_name = file_name.to_ascii_lowercase();
    let rel_idx = lower_name.rfind(".exe.old")?;
    let exe_name_end = rel_idx + ".exe".len();
    let base_exe_name = &file_name[..exe_name_end];
    if base_exe_name.len() <= ".exe".len() {
        return None;
    }
    if is_retired_backup_filename(base_exe_name, file_name) {
        Some(PathBuf::from(&raw[..file_start + exe_name_end]))
    } else {
        None
    }
}

fn next_retired_backup_path(backup_old_exe: &Path, unix_ms: u64) -> Result<PathBuf> {
    let parent = backup_old_exe
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "backup executable path has no parent directory: {}",
                backup_old_exe.display()
            )
        })?;
    let base_name = backup_old_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "backup executable path has invalid filename: {}",
                backup_old_exe.display()
            )
        })?;

    for attempt in 0u32..64 {
        let candidate_name = if attempt == 0 {
            format!("{base_name}.{unix_ms}")
        } else {
            format!("{base_name}.{unix_ms}.{attempt}")
        };
        let candidate = parent.join(candidate_name);
        match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to inspect retired backup candidate {}",
                        candidate.display()
                    )
                });
            }
        }
    }

    bail!(
        "failed to allocate unique retired backup path for {} at timestamp {unix_ms}",
        backup_old_exe.display()
    )
}

/// Best-effort deletion of stale `.old` and retired `.old.<digits>[.<digits>]` backup executables
/// in `exe_path`'s directory. Rejects reparse points, ignores subdirectories/unrelated files, and
/// silently skips still-locked files without returning an error.
pub fn prune_retired_backup_executables(exe_path: &Path) -> usize {
    let canonical = canonical_exe_path_from_retired_image(exe_path);
    let base_path = canonical.as_deref().unwrap_or(exe_path);
    let Some(parent) = base_path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return 0;
    };
    let Some(base_exe_name) = base_path.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    if config::reject_dir_and_parent_reparse_points(parent).is_err() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };

    let mut removed = 0usize;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !is_retired_backup_filename(base_exe_name, name_str) {
            continue;
        }
        let path = entry.path();
        if config::reject_if_reparse_point(&path).is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Environment variable passed to a newly spawned canonical interactive tray process so an
/// unchanged binary on disk never enters a relaunch loop while consecutive upgrades (`v1 -> v2 -> v3`)
/// still hand off cleanly.
pub const TRAY_HANDOFF_GUARD_ENV: &str = "VELA_TRAY_HANDOFF_FROM";

/// Reason an interactive user-session tray process should hand off to the canonical `vela-win.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayHandoffReason {
    /// Current process image was renamed on NTFS to `.old` / `.old.<digits>` while canonical
    /// `vela-win.exe` exists alongside it.
    RetiredProcessImage,
    /// `update-status.json` (`Succeeded`) or live `VelaHostService` metadata reports a strictly
    /// newer installed release than this running tray binary.
    NewerInstalledVersion,
}

/// Outcome of the pure interactive user-session tray self-handoff decision helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraySelfHandoffDecision {
    KeepCurrent,
    Handoff {
        target_exe: PathBuf,
        reason: TrayHandoffReason,
        guard_value: String,
    },
}

/// Pure inputs for [`decide_interactive_tray_self_handoff`].
#[derive(Clone, Debug)]
pub struct TraySelfHandoffInput<'a> {
    /// Current live process image path (preferring Win32 `QueryFullProcessImageNameW` so
    /// in-place NTFS renames to `.old` / `.old.<digits>` are observed immediately).
    pub current_image_path: &'a Path,
    /// `true` when `current_image_path` came from live NTFS kernel state
    /// (`QueryFullProcessImageNameW`), proving whether `canonical_exe_path` is physically the
    /// exact active `SEC_IMAGE` file on disk.
    pub current_image_is_live_ntfs_path: bool,
    /// Canonical `vela-win.exe` path expected on disk.
    pub canonical_exe_path: &'a Path,
    /// Whether `canonical_exe_path` currently exists as a non-empty file on disk.
    pub canonical_exe_exists: bool,
    /// Compiled version of this running tray process.
    pub running_version: &'a str,
    /// Compiled build number of this running tray process.
    pub running_build: Option<&'a str>,
    /// Latest relevant `update-status.json` record for `canonical_exe_path` (if any).
    pub update_status: Option<&'a UpdateStatusRecord>,
    /// Live `VelaHostService` `(version, build)` from `service-instance.json` / `service-state.json`.
    pub running_service_release: Option<(&'a str, Option<&'a str>)>,
    /// Inherited value of [`TRAY_HANDOFF_GUARD_ENV`] from a prior handoff (if any).
    pub handoff_guard_env: Option<&'a str>,
}

/// Returns `true` when an interactive tray process must defer self-handoff to avoid dropping an
/// active outgoing Viewer connection, an active Standalone Host session, or an in-flight update
/// install. Deferring never blocks consecutive service swaps because `swap_running_executable`
/// rotates locked `.old -> .old.<unix_ms>`.
pub fn should_defer_interactive_tray_handoff(
    active_viewer_count: usize,
    update_install_in_flight: bool,
    is_standalone_host_connected: bool,
) -> bool {
    active_viewer_count > 0 || update_install_in_flight || is_standalone_host_connected
}

/// Reads the `update-status.json` scoped to `canonical_exe` from explicit system/user paths:
/// - Protected service binaries (`%ProgramFiles%\Vela\vela-win.exe`) read `system_status_path`.
/// - Standalone / per-user binaries read ONLY `user_status_path`, strictly ignoring leftover
///   `%ProgramData%\Vela\update-status.json` after service uninstall.
pub fn read_update_status_for_tray_target_from(
    canonical_exe: &Path,
    system_status_path: &Path,
    user_status_path: &Path,
) -> Option<UpdateStatusRecord> {
    if crate::service::is_safe_service_binary_path(canonical_exe) {
        read_update_status_from(system_status_path)
    } else {
        read_update_status_from(user_status_path)
    }
}

/// Reads the `update-status.json` scoped strictly to `canonical_exe` (`%ProgramData%` for
/// protected service binaries, `%APPDATA%\Vela\updates` for standalone / per-user binaries).
pub fn read_update_status_for_tray_target(canonical_exe: &Path) -> Option<UpdateStatusRecord> {
    read_update_status_for_tray_target_from(
        canonical_exe,
        &config::program_data_update_status_path(),
        &config::user_update_status_path(),
    )
}

fn normalize_compare_path(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

/// Formats the deterministic [`TRAY_HANDOFF_GUARD_ENV`] token binding the departing process's
/// `(version, build)` and target executable path.
pub fn format_tray_handoff_guard(
    running_version: &str,
    running_build: Option<&str>,
    target_exe: &Path,
) -> String {
    let ver = running_version.trim();
    let build = running_build.map(str::trim).unwrap_or("");
    let target_norm = normalize_compare_path(target_exe);
    format!("{ver}|{build}|{target_norm}")
}

/// Resolves the canonical `vela-win.exe` path that an interactive tray process should hand off to:
/// - Retired image (`*.exe.old` / `*.exe.old.<digits>`) -> canonical sibling `*.exe` (or protected
///   `%ProgramFiles%\Vela\vela-win.exe` if the sibling is a stale per-user install while the
///   service is running).
/// - Protected service binary (`%ProgramFiles%\Vela\vela-win.exe`) -> itself (so live in-place
///   service upgrades hand off cleanly to the new on-disk `vela-win.exe`).
/// - Per-user install (`%LOCALAPPDATA%\Programs\Vela\vela-win.exe`) -> `%ProgramFiles%\Vela\vela-win.exe`
///   when the service is running, otherwise itself.
/// - Unrelated / dev builds (e.g. `target\debug\vela-win.exe`) -> `None` unless retired (`.old*`).
pub fn resolve_tray_handoff_canonical_exe(
    current_image_path: &Path,
    service_exe_path: &Path,
    service_running: bool,
) -> Option<PathBuf> {
    if let Some(sibling) = canonical_exe_path_from_retired_image(current_image_path) {
        if service_running
            && crate::service::is_per_user_vela_exe_path(&sibling)
            && crate::service::is_safe_service_binary_path(service_exe_path)
        {
            return Some(service_exe_path.to_path_buf());
        }
        return Some(sibling);
    }
    if crate::service::is_safe_service_binary_path(current_image_path) {
        return Some(current_image_path.to_path_buf());
    }
    if crate::service::is_per_user_vela_exe_path(current_image_path) {
        if service_running && crate::service::is_safe_service_binary_path(service_exe_path) {
            return Some(service_exe_path.to_path_buf());
        }
        return Some(current_image_path.to_path_buf());
    }
    None
}

/// Pure, cross-platform decision helper determining whether an interactive user-session tray
/// process should spawn the canonical `vela-win.exe` binary and gracefully exit to release its
/// OS image lock on `.old` / `.old.<digits>`.
pub fn decide_interactive_tray_self_handoff(
    input: &TraySelfHandoffInput<'_>,
) -> TraySelfHandoffDecision {
    if !input.canonical_exe_exists {
        return TraySelfHandoffDecision::KeepCurrent;
    }
    // Never race a service swap transaction that is actively mid-flight (`Applying`).
    if input
        .update_status
        .is_some_and(|st| st.phase == UpdateStatusPhase::Applying)
    {
        return TraySelfHandoffDecision::KeepCurrent;
    }
    // Canonical target must be a `.exe` binary (never another `.old*` backup).
    let current_norm = normalize_compare_path(input.current_image_path);
    let canonical_norm = normalize_compare_path(input.canonical_exe_path);
    if canonical_exe_path_from_retired_image(input.canonical_exe_path).is_some()
        || !canonical_norm.ends_with(".exe")
    {
        return TraySelfHandoffDecision::KeepCurrent;
    }

    // On Windows NTFS, an active `SEC_IMAGE` executable cannot be overwritten in-place without
    // renaming it (which immediately updates `QueryFullProcessImageNameW` to `.old` / `.old.*`).
    // If the live NTFS image path still equals `canonical_exe_path`, disk and memory are the
    // exact same binary — never trigger a bogus same-file self-relaunch on stale status files.
    if input.current_image_is_live_ntfs_path && current_norm == canonical_norm {
        return TraySelfHandoffDecision::KeepCurrent;
    }

    let guard_value = format_tray_handoff_guard(
        input.running_version,
        input.running_build,
        input.canonical_exe_path,
    );
    if input
        .handoff_guard_env
        .map(str::trim)
        .is_some_and(|existing| existing == guard_value)
    {
        return TraySelfHandoffDecision::KeepCurrent;
    }

    if canonical_exe_path_from_retired_image(input.current_image_path).is_some()
        && current_norm != canonical_norm
    {
        return TraySelfHandoffDecision::Handoff {
            target_exe: input.canonical_exe_path.to_path_buf(),
            reason: TrayHandoffReason::RetiredProcessImage,
            guard_value,
        };
    }

    // When live `VelaHostService` release metadata is available, treat it as authoritative so a
    // stale `update-status.json` from before a reinstall/downgrade never overrides live OS truth.
    let newer_installed = if let Some((ver, build)) = input.running_service_release {
        !ver.trim().is_empty()
            && updater::is_newer_release(ver, build, input.running_version, input.running_build)
    } else {
        input.update_status.is_some_and(|st| {
            st.phase == UpdateStatusPhase::Succeeded
                && !st.current_version.trim().is_empty()
                && updater::is_newer_release(
                    &st.current_version,
                    (!st.current_build.trim().is_empty()).then_some(st.current_build.as_str()),
                    input.running_version,
                    input.running_build,
                )
        })
    };

    if newer_installed {
        return TraySelfHandoffDecision::Handoff {
            target_exe: input.canonical_exe_path.to_path_buf(),
            reason: TrayHandoffReason::NewerInstalledVersion,
            guard_value,
        };
    }

    TraySelfHandoffDecision::KeepCurrent
}

/// Probes whether `dir` is safely writable by the current process without UAC (rejecting symlinks,
/// NTFS junctions, and protected `Program Files` service directories).
pub fn is_exe_dir_user_writable(exe_path: &Path) -> bool {
    if crate::service::is_safe_service_binary_path(exe_path) {
        return false;
    }
    if config::reject_if_reparse_point(exe_path).is_err() {
        return false;
    }
    let Some(dir) = exe_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    if config::reject_dir_and_parent_reparse_points(dir).is_err() {
        return false;
    }
    match updater::create_hardened_staging_file(exe_path) {
        Ok((file, probe_path)) => {
            drop(file);
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

/// Atomically swaps a running Windows executable on the same NTFS volume:
/// 1. Rejects symlinks/reparse points on `current_exe`, `staged_new_exe`, `backup_old_exe`, and
///    their parent directories.
/// 2. Removes any stale `backup_old_exe`; if deletion fails (e.g. `PermissionDenied` / sharing
///    violation because a stale interactive tray still maps `.old`), rotates it aside to a unique
///    retired sibling (`<backup_old_exe>.<unix_ms>[.<n>]`) so consecutive upgrades never stall.
/// 3. Renames `current_exe -> backup_old_exe` (`MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` on
///    Windows, `fs::rename` on Unix).
/// 4. Renames `staged_new_exe -> current_exe`, automatically rolling back
///    `backup_old_exe -> current_exe` if step 4 fails!
pub fn swap_running_executable(
    current_exe: &Path,
    staged_new_exe: &Path,
    backup_old_exe: &Path,
) -> Result<()> {
    swap_running_executable_with_ops(
        current_exe,
        staged_new_exe,
        backup_old_exe,
        |p| fs::remove_file(p),
        config::replace_file_atomic,
        config::current_unix_ms,
    )
}

/// Injectable core of [`swap_running_executable`] so unit tests can simulate step-2 rename failures
/// and verify deterministic rollback of `backup_old_exe -> current_exe`.
pub fn swap_running_executable_with_mover<M>(
    current_exe: &Path,
    staged_new_exe: &Path,
    backup_old_exe: &Path,
    move_atomic: M,
) -> Result<()>
where
    M: FnMut(&Path, &Path) -> Result<()>,
{
    swap_running_executable_with_ops(
        current_exe,
        staged_new_exe,
        backup_old_exe,
        |p| fs::remove_file(p),
        move_atomic,
        config::current_unix_ms,
    )
}

/// Fully injectable core of [`swap_running_executable`] enabling cross-platform tests to simulate
/// locked `.old` deletion failures (`PermissionDenied` / sharing violations), rotation to unique
/// `.old.<unix_ms>[.<n>]` paths, and deterministic step-2 rollback.
pub fn swap_running_executable_with_ops<R, M, C>(
    current_exe: &Path,
    staged_new_exe: &Path,
    backup_old_exe: &Path,
    mut remove_old: R,
    mut move_atomic: M,
    mut now_unix_ms: C,
) -> Result<()>
where
    R: FnMut(&Path) -> std::io::Result<()>,
    M: FnMut(&Path, &Path) -> Result<()>,
    C: FnMut() -> u64,
{
    for p in [current_exe, staged_new_exe, backup_old_exe] {
        config::reject_if_reparse_point(p)?;
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            config::reject_dir_and_parent_reparse_points(parent)?;
        }
    }
    ensure!(
        current_exe.is_file() && current_exe.metadata()?.len() > 0,
        "current executable missing or empty: {}",
        current_exe.display()
    );
    ensure!(
        staged_new_exe.is_file() && staged_new_exe.metadata()?.len() > 0,
        "staged new executable missing or empty: {}",
        staged_new_exe.display()
    );
    if backup_old_exe.exists() {
        match remove_old(backup_old_exe) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(remove_err) => {
                let retired_path = next_retired_backup_path(backup_old_exe, now_unix_ms())?;
                config::reject_if_reparse_point(&retired_path)?;
                move_atomic(backup_old_exe, &retired_path).with_context(|| {
                    format!(
                        "failed to remove stale backup executable {} ({remove_err}) AND failed to rotate it to {}",
                        backup_old_exe.display(),
                        retired_path.display()
                    )
                })?;
                tracing::info!(
                    "Rotated locked stale backup executable {} -> {} before swap",
                    backup_old_exe.display(),
                    retired_path.display()
                );
            }
        }
    }

    move_atomic(current_exe, backup_old_exe).with_context(|| {
        format!(
            "swap step 1 failed ({} -> {})",
            current_exe.display(),
            backup_old_exe.display()
        )
    })?;

    if let Err(step2_err) = move_atomic(staged_new_exe, current_exe) {
        match move_atomic(backup_old_exe, current_exe) {
            Ok(()) => {
                bail!(
                    "swap step 2 failed ({step2_err:#}); rolled back {} -> {} cleanly",
                    backup_old_exe.display(),
                    current_exe.display()
                );
            }
            Err(rb_err) => {
                bail!(
                    "swap step 2 failed ({step2_err:#}) AND rollback {} -> {} failed ({rb_err:#})",
                    backup_old_exe.display(),
                    current_exe.display()
                );
            }
        }
    }

    Ok(())
}

/// Restores `backup_old_exe -> current_exe` when an upgraded service binary fails post-swap health
/// verification in `--complete-service-update`.
pub fn rollback_swapped_executable(current_exe: &Path, backup_old_exe: &Path) -> Result<()> {
    config::reject_if_reparse_point(current_exe)?;
    config::reject_if_reparse_point(backup_old_exe)?;
    if let Some(parent) = current_exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        config::reject_dir_and_parent_reparse_points(parent)?;
    }
    ensure!(
        backup_old_exe.is_file() && backup_old_exe.metadata()?.len() > 0,
        "rollback backup executable missing or empty: {}",
        backup_old_exe.display()
    );

    if let Err(direct_err) = config::replace_file_atomic(backup_old_exe, current_exe) {
        // If the failed `current_exe` image handle is briefly lingering, park it at a temp path first.
        let failed_park = config::generate_hardened_temp_path(current_exe);
        if current_exe.exists() {
            let _ = config::replace_file_atomic(current_exe, &failed_park);
        }
        let res = config::replace_file_atomic(backup_old_exe, current_exe).with_context(|| {
            format!(
                "failed to roll back {} -> {} after initial error ({direct_err:#})",
                backup_old_exe.display(),
                current_exe.display()
            )
        });
        let _ = fs::remove_file(&failed_park);
        return res;
    }
    Ok(())
}

/// Best-effort deletion of a swapped-out `vela-win.exe.old` binary, retrying up to `max_wait` while
/// the exiting predecessor process releases its image section handle.
pub fn cleanup_old_executable_with_retries(old_exe_path: &Path, max_wait: Duration) -> bool {
    if config::reject_if_reparse_point(old_exe_path).is_err() {
        return false;
    }
    if !old_exe_path.exists() {
        return true;
    }
    let deadline = Instant::now() + max_wait;
    loop {
        if config::reject_if_reparse_point(old_exe_path).is_err() {
            return false;
        }
        match fs::remove_file(old_exe_path) {
            Ok(()) => return true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(_) => return false,
        }
    }
}

/// Pure end-state verification check for `--complete-service-update` (Anti-Regression Law #1):
/// requires SCM `SERVICE_RUNNING` AND a fresh `service-instance.json` marker matching the exact
/// `target_version` (+ `target_build` if non-empty) owned by a live OS PID.
pub fn verify_upgraded_service_health(
    scm_running: bool,
    marker: Option<&ServiceInstanceMarker>,
    target_version: &str,
    target_build: &str,
    marker_started_after_unix_ms: u64,
    is_pid_alive: impl Fn(u32) -> bool,
) -> bool {
    if !scm_running {
        return false;
    }
    let Some(m) = marker else {
        return false;
    };
    if m.service_pid == 0 || !is_pid_alive(m.service_pid) {
        return false;
    }
    if m.updated_unix_ms < marker_started_after_unix_ms {
        return false;
    }
    if m.service_version.trim() != target_version.trim() {
        return false;
    }
    let expected_build = target_build.trim();
    expected_build.is_empty() || m.service_build.trim() == expected_build
}

/// Outcome of the `--complete-service-update` verification & automatic-rollback state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceUpdateCompletionOutcome {
    Succeeded,
    RolledBack { reason: String },
}

/// Pure state-machine executor for `--complete-service-update`:
/// 1. Waits for the departing old `VelaHostService` supervisor to reach `SERVICE_STOPPED`.
/// 2. Refreshes SAS/firewall hooks and starts the upgraded `VelaHostService`.
/// 3. Polls end-state health (`SERVICE_RUNNING` + `service-instance.json` version/build + live PID).
/// 4. On start failure or health timeout, stops the broken service, rolls back
///    `vela-win.exe.old -> vela-win.exe`, restarts the previous service, and records `RolledBack`.
#[allow(clippy::too_many_arguments)]
pub fn complete_service_update_with_ops<
    WaitStop,
    RefreshEnv,
    StartSvc,
    ProbeHealthy,
    StopSvc,
    RollbackBin,
    WriteStatus,
    ClearPending,
    CleanupOld,
>(
    pending: &UpdatePendingRecord,
    mut wait_for_stopped: WaitStop,
    mut refresh_sas_and_firewall: RefreshEnv,
    mut start_service: StartSvc,
    mut wait_until_healthy: ProbeHealthy,
    mut stop_service: StopSvc,
    mut rollback_binary: RollbackBin,
    mut write_status: WriteStatus,
    mut clear_pending: ClearPending,
    mut cleanup_old: CleanupOld,
    now_unix_ms: impl Fn() -> u64,
) -> Result<ServiceUpdateCompletionOutcome>
where
    WaitStop: FnMut() -> bool,
    RefreshEnv: FnMut(),
    StartSvc: FnMut() -> Result<()>,
    ProbeHealthy: FnMut() -> bool,
    StopSvc: FnMut(),
    RollbackBin: FnMut(&Path, &Path) -> Result<()>,
    WriteStatus: FnMut(&UpdateStatusRecord) -> Result<()>,
    ClearPending: FnMut(),
    CleanupOld: FnMut(&Path),
{
    let service_exe = PathBuf::from(&pending.service_exe_path);
    let backup_exe = PathBuf::from(&pending.backup_exe_path);

    let _ = wait_for_stopped();
    refresh_sas_and_firewall();

    let failure_reason = match start_service() {
        Ok(()) => {
            if wait_until_healthy() {
                None
            } else {
                Some(format!(
                    "upgraded VelaHostService v{} did not pass health probe within 15s",
                    pending.target_version
                ))
            }
        }
        Err(err) => Some(format!(
            "StartServiceW failed for upgraded VelaHostService v{}: {err:#}",
            pending.target_version
        )),
    };

    if let Some(reason) = failure_reason {
        stop_service();
        let rollback_res = rollback_binary(&service_exe, &backup_exe);
        let restart_res = start_service();
        clear_pending();
        let msg = match (&rollback_res, &restart_res) {
            (Ok(()), Ok(())) => format!(
                "v{} 启动校验未通过（{reason}），已自动回滚并恢复至 v{}",
                pending.target_version, pending.previous_version
            ),
            (Err(rb_err), _) => format!(
                "v{} 启动失败（{reason}），且自动回滚失败: {rb_err:#}",
                pending.target_version
            ),
            (Ok(()), Err(st_err)) => format!(
                "v{} 启动失败（{reason}），已回滚至 v{} 但重启服务失败: {st_err:#}",
                pending.target_version, pending.previous_version
            ),
        };
        let _ = write_status(&UpdateStatusRecord {
            phase: UpdateStatusPhase::RolledBack,
            current_version: pending.previous_version.clone(),
            current_build: pending.previous_build.clone(),
            target_version: Some(pending.target_version.clone()),
            target_build: (!pending.target_build.is_empty()).then(|| pending.target_build.clone()),
            message: msg,
            updated_unix_ms: now_unix_ms(),
        });
        rollback_res?;
        return Ok(ServiceUpdateCompletionOutcome::RolledBack { reason });
    }

    clear_pending();
    cleanup_old(&backup_exe);
    let _ = write_status(&UpdateStatusRecord {
        phase: UpdateStatusPhase::Succeeded,
        current_version: pending.target_version.clone(),
        current_build: pending.target_build.clone(),
        target_version: Some(pending.target_version.clone()),
        target_build: (!pending.target_build.is_empty()).then(|| pending.target_build.clone()),
        message: format!("已无感升级至 Vela v{}", pending.target_version),
        updated_unix_ms: now_unix_ms(),
    });
    Ok(ServiceUpdateCompletionOutcome::Succeeded)
}

/// Updates `DisplayVersion` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{7E82D2B4-3C1A-49E1-8B59-9C0F2A4D61E0}_is1`
/// when a per-user Inno Setup installation exists (zero UAC required; no-op returning `Ok(false)`
/// for pure portable runs where the uninstall key is absent).
pub fn update_hkcu_uninstall_display_version(version: &str) -> Result<bool> {
    let trimmed = version.trim();
    updater::parse_semver(trimmed).with_context(|| {
        format!("refusing to write invalid SemVer '{trimmed}' to HKCU DisplayVersion")
    })?;

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegOpenKeyExW,
            RegSetValueExW,
        };
        use windows::core::{HRESULT, PCWSTR, w};

        struct RegKeyGuard(HKEY);
        impl Drop for RegKeyGuard {
            fn drop(&mut self) {
                if !self.0.is_invalid() {
                    unsafe {
                        let _ = RegCloseKey(self.0);
                    }
                }
            }
        }

        let subkey_w: Vec<u16> = VELA_HKCU_UNINSTALL_SUBKEY
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut hkey = HKEY::default();
        let open_rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(subkey_w.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_rc == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if open_rc != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                open_rc.0,
            )))
            .context("RegOpenKeyExW failed for Vela HKCU Uninstall key");
        }
        let _guard = RegKeyGuard(hkey);

        let val_bytes: Vec<u8> = trimmed
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let set_rc =
            unsafe { RegSetValueExW(hkey, w!("DisplayVersion"), None, REG_SZ, Some(&val_bytes)) };
        if set_rc != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                set_rc.0,
            )))
            .context("RegSetValueExW(DisplayVersion) failed");
        }
        Ok(true)
    }

    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    struct SyntheticZipEntry<'a> {
        name: &'a str,
        lfh_name_override: Option<&'a str>,
        data: &'a [u8],
        deflate: bool,
        use_data_descriptor_zero_lfh: bool,
        gp_flags: u16,
        version_made_by: u16,
        external_attrs: u32,
        declared_uncomp_override: Option<u32>,
        crc_override: Option<u32>,
    }

    impl<'a> SyntheticZipEntry<'a> {
        fn normal(name: &'a str, data: &'a [u8], deflate: bool) -> Self {
            Self {
                name,
                lfh_name_override: None,
                data,
                deflate,
                use_data_descriptor_zero_lfh: false,
                gp_flags: 0,
                version_made_by: 20,
                external_attrs: 0,
                declared_uncomp_override: None,
                crc_override: None,
            }
        }
    }

    fn build_synthetic_zip(entries: &[SyntheticZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for e in entries {
            let lfh_offset = out.len() as u32;
            let crc = e.crc_override.unwrap_or_else(|| crc32_ieee(e.data));
            let payload: Vec<u8> = if e.deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(e.data).unwrap();
                enc.finish().unwrap()
            } else {
                e.data.to_vec()
            };
            let method = if e.deflate {
                ZIP_METHOD_DEFLATE
            } else {
                ZIP_METHOD_STORED
            };
            let comp_len = payload.len() as u32;
            let uncomp_len = e.declared_uncomp_override.unwrap_or(e.data.len() as u32);
            let lfh_name = e.lfh_name_override.unwrap_or(e.name).as_bytes();
            let flags = if e.use_data_descriptor_zero_lfh {
                e.gp_flags | 0x0008
            } else {
                e.gp_flags
            };

            // Local File Header
            out.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            if e.use_data_descriptor_zero_lfh {
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            } else {
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&comp_len.to_le_bytes());
                out.extend_from_slice(&uncomp_len.to_le_bytes());
            }
            out.extend_from_slice(&(lfh_name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(lfh_name);
            out.extend_from_slice(&payload);
            if e.use_data_descriptor_zero_lfh {
                out.extend_from_slice(&0x0807_4B50u32.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&comp_len.to_le_bytes());
                out.extend_from_slice(&uncomp_len.to_le_bytes());
            }

            // Central Directory Header
            let cd_name = e.name.as_bytes();
            cd.extend_from_slice(&ZIP_CD_SIG.to_le_bytes());
            cd.extend_from_slice(&e.version_made_by.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&(cd_name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&e.external_attrs.to_le_bytes());
            cd.extend_from_slice(&lfh_offset.to_le_bytes());
            cd.extend_from_slice(cd_name);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // EOCD
        let count = entries.len() as u16;
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "vela-auto-update-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn crc32_ieee_matches_standard_check_vector() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn zip_extractor_verifies_crc_sha256_authenticode_and_powershell_licenses_layout() {
        let dir = temp_test_dir("zip-valid");
        let exe_bytes = b"MZ\x90\x00-synthetic-vela-win-0.8.3-binary-payload-".repeat(256);
        let exe_sha = updater::sha256_hex_bytes(&exe_bytes);
        let signer_tp = "aa".repeat(32);

        // Simulate real Windows PowerShell `Compress-Archive` output:
        // - `vela-win.exe` deflated with bit-3 data descriptor (zeroed LFH sizes, authoritative CD)
        // - `Licenses\LICENSE` with Windows backslash separator (must be tolerated & ignored!)
        let mut vela_entry = SyntheticZipEntry::normal("vela-win.exe", &exe_bytes, true);
        vela_entry.use_data_descriptor_zero_lfh = true;
        let zip_bytes = build_synthetic_zip(&[
            vela_entry,
            SyntheticZipEntry::normal(r"Licenses\LICENSE", b"AGPL-3.0-or-later", true),
            SyntheticZipEntry::normal(
                "Licenses/SOURCE.md",
                b"https://github.com/Surfire/Vela",
                false,
            ),
        ]);

        let zip_path = dir.join("Vela-windows-x64-portable.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();
        let out_exe = dir.join("extracted").join("vela-win.exe");

        let (final_exe, auth) = extract_vela_win_exe_from_zip_with_auth_probe(
            &zip_path,
            &out_exe,
            Some(&exe_sha),
            Some(&signer_tp),
            |_| {
                Ok((
                    AuthenticodeStatus::Valid,
                    Some(signer_tp.to_ascii_uppercase()),
                ))
            },
        )
        .unwrap();
        assert_eq!(final_exe, out_exe);
        assert_eq!(auth, AuthenticodeStatus::Valid);
        assert_eq!(fs::read(&out_exe).unwrap(), exe_bytes);
        // Must ONLY extract `vela-win.exe` (never `Licenses/*`).
        assert!(!dir.join("extracted").join("Licenses").exists());

        // Wrong exe_sha256, invalid Authenticode, or wrong signer_thumbprint MUST fail closed and leave no temp files.
        let bad_target = dir.join("extracted").join("should-not-exist.exe");
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(
                &zip_path,
                &bad_target,
                Some(&"0".repeat(64)),
                None,
                |_| Ok((AuthenticodeStatus::Valid, None)),
            )
            .is_err()
        );
        assert!(!bad_target.exists());

        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(
                &zip_path,
                &bad_target,
                Some(&exe_sha),
                None,
                |_| Ok((AuthenticodeStatus::Invalid { status_code: -1 }, None)),
            )
            .is_err()
        );
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(
                &zip_path,
                &bad_target,
                Some(&exe_sha),
                Some(&signer_tp),
                |_| Ok((AuthenticodeStatus::Valid, Some("bb".repeat(32)))),
            )
            .is_err()
        );
        assert!(!bad_target.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_extractor_rejects_traversal_drive_letters_backslashes_symlinks_encryption_and_zip_bombs()
    {
        let dir = temp_test_dir("zip-attacks");
        let exe_bytes = b"MZ-clean-payload";
        let out_exe = dir.join("vela-win.exe");

        // 1. Path traversal, drive letters, NTFS ADS, leading slash, and backslash outside Licenses\
        for malicious_name in [
            "../vela-win.exe",
            r"..\vela-win.exe",
            "Licenses/../../evil.txt",
            r"Licenses\..\evil.txt",
            r"C:\vela-win.exe",
            "C:vela-win.exe",
            "vela-win.exe:Zone.Identifier",
            "/vela-win.exe",
            r"\vela-win.exe",
            r"sub\vela-win.exe",
            "sub/vela-win.exe",
            r"other\file.txt",
        ] {
            let zip_bytes = build_synthetic_zip(&[
                SyntheticZipEntry::normal("vela-win.exe", exe_bytes, false),
                SyntheticZipEntry::normal(malicious_name, b"x", false),
            ]);
            let zp = dir.join("bad-name.zip");
            fs::write(&zp, &zip_bytes).unwrap();
            assert!(
                extract_vela_win_exe_from_zip_with_auth_probe(&zp, &out_exe, None, None, |_| {
                    Ok((AuthenticodeStatus::Unsupported, None))
                })
                .is_err(),
                "expected malicious ZIP entry '{malicious_name}' to be rejected"
            );
            assert!(!out_exe.exists());
        }

        // 2. Unix symlink entry (`S_IFLNK = 0o120000`) & Windows reparse point (`0x0400`)
        let mut unix_symlink = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, false);
        unix_symlink.version_made_by = 3 << 8;
        unix_symlink.external_attrs = 0o120777 << 16;
        let zp_sym = dir.join("unix-symlink.zip");
        fs::write(&zp_sym, build_synthetic_zip(&[unix_symlink])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_sym, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        let mut win_reparse = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, false);
        win_reparse.version_made_by = 10 << 8;
        win_reparse.external_attrs = WIN_FILE_ATTRIBUTE_REPARSE_POINT;
        let zp_rep = dir.join("win-reparse.zip");
        fs::write(&zp_rep, build_synthetic_zip(&[win_reparse])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_rep, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        // 3. Encrypted ZIP entry (`gp_flags & 0x0001 != 0`)
        let mut encrypted = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, false);
        encrypted.gp_flags = 0x0001;
        let zp_enc = dir.join("encrypted.zip");
        fs::write(&zp_enc, build_synthetic_zip(&[encrypted])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_enc, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        // 4. Zip-bomb: declared uncompressed > MAX_INSTALLER_BYTES AND lying header where deflate expands beyond declared size
        let mut declared_bomb = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, true);
        declared_bomb.declared_uncomp_override = Some((MAX_INSTALLER_BYTES as u32) + 1024);
        let zp_bomb1 = dir.join("bomb-declared.zip");
        fs::write(&zp_bomb1, build_synthetic_zip(&[declared_bomb])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_bomb1, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        let expanded = vec![0u8; 64 * 1024];
        let mut lying_bomb = SyntheticZipEntry::normal("vela-win.exe", &expanded, true);
        lying_bomb.declared_uncomp_override = Some(1024);
        let zp_bomb2 = dir.join("bomb-lying.zip");
        fs::write(&zp_bomb2, build_synthetic_zip(&[lying_bomb])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_bomb2, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        // 5. Corrupted CRC32 & CD/LFH filename polyglot mismatch
        let mut bad_crc = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, true);
        bad_crc.crc_override = Some(0xDEAD_BEEF);
        let zp_crc = dir.join("bad-crc.zip");
        fs::write(&zp_crc, build_synthetic_zip(&[bad_crc])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_crc, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );

        let mut polyglot = SyntheticZipEntry::normal("vela-win.exe", exe_bytes, false);
        polyglot.lfh_name_override = Some("decoy123.exe");
        let zp_poly = dir.join("polyglot.zip");
        fs::write(&zp_poly, build_synthetic_zip(&[polyglot])).unwrap();
        assert!(
            extract_vela_win_exe_from_zip_with_auth_probe(&zp_poly, &out_exe, None, None, |_| {
                Ok((AuthenticodeStatus::Unsupported, None))
            })
            .is_err()
        );
        assert!(!out_exe.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn policy_engine_enforces_anti_rollback_idle_protection_and_user_override() {
        // 1. Anti-rollback / up-to-date (`is_newer == false`) NEVER applies even if user-requested.
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::BackgroundPoll,
                true,
                0,
                999,
                true,
                false
            ),
            AutoUpdateDecision::SkipUpToDate
        );
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::UserRequested,
                true,
                0,
                999,
                true,
                false
            ),
            AutoUpdateDecision::SkipUpToDate
        );

        // 2. Background poll disabled by `auto_update = false` -> SkipDisabled.
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::BackgroundPoll,
                false,
                0,
                300,
                true,
                true
            ),
            AutoUpdateDecision::SkipDisabled
        );

        // 3. Background poll NEVER kicks an active remote session (`active_clients > 0`) or recent activity (`idle_secs < 60`).
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::BackgroundPoll,
                true,
                1,
                3600,
                true,
                true
            ),
            AutoUpdateDecision::WaitForIdle
        );
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::BackgroundPoll,
                true,
                0,
                59,
                true,
                true
            ),
            AutoUpdateDecision::WaitForIdle
        );

        // 4. Background poll with `auto_update && active_clients == 0 && idle_secs >= 60` -> ApplySilentPortable!
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::BackgroundPoll,
                true,
                0,
                60,
                true,
                true
            ),
            AutoUpdateDecision::ApplySilentPortable
        );

        // 5. User-requested update applies immediately regardless of `auto_update` toggle or idle state.
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::UserRequested,
                false,
                1,
                0,
                true,
                true
            ),
            AutoUpdateDecision::ApplySilentPortable
        );
        assert_eq!(
            decide_service_auto_update_action(
                AutoUpdateTrigger::UserRequested,
                true,
                0,
                120,
                false,
                true
            ),
            AutoUpdateDecision::FallbackLegacyInstaller
        );

        // 6. Desktop UI 3-way user install routing.
        assert_eq!(
            decide_user_install_update_route(true, true, true, false),
            UserInstallUpdateRoute::SignalSilentService
        );
        assert_eq!(
            decide_user_install_update_route(true, false, true, true),
            UserInstallUpdateRoute::LegacyInstaller
        );
        assert_eq!(
            decide_user_install_update_route(false, false, true, true),
            UserInstallUpdateRoute::StandaloneSelfSwap
        );
        assert_eq!(
            decide_user_install_update_route(false, false, false, true),
            UserInstallUpdateRoute::LegacyInstaller
        );
        assert_eq!(
            decide_user_install_update_route(false, false, true, false),
            UserInstallUpdateRoute::LegacyInstaller
        );
    }

    #[test]
    fn swap_running_executable_and_service_completion_state_machine_roll_back_on_failure() {
        let dir = temp_test_dir("swap-and-rollback");
        let cur = dir.join("vela-win.exe");
        let staged = dir.join("vela-win.exe.new");
        let backup = backup_old_exe_path(&cur);

        fs::write(&cur, b"v0.8.2-known-good").unwrap();
        fs::write(&staged, b"v0.8.3-upgraded").unwrap();

        // 1. Simulated step-2 rename failure MUST automatically roll back `backup -> cur`!
        let mut call_count = 0usize;
        let step2_err = swap_running_executable_with_mover(&cur, &staged, &backup, |src, dst| {
            call_count += 1;
            if call_count == 2 {
                bail!("simulated sharing violation on step 2");
            }
            fs::rename(src, dst)?;
            Ok(())
        });
        assert!(step2_err.is_err());
        assert_eq!(fs::read(&cur).unwrap(), b"v0.8.2-known-good");
        assert!(!backup.exists());
        assert_eq!(fs::read(&staged).unwrap(), b"v0.8.3-upgraded");

        // 2. Normal atomic swap moves `cur -> backup` and `staged -> cur`.
        swap_running_executable(&cur, &staged, &backup).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"v0.8.3-upgraded");
        assert_eq!(fs::read(&backup).unwrap(), b"v0.8.2-known-good");
        assert!(!staged.exists());

        // 3. Health probe fails in `--complete-service-update` -> stops broken service, rolls back
        //    `vela-win.exe.old -> vela-win.exe`, restarts known-good service, writes `RolledBack`!
        let status_path = dir.join("update-status.json");
        let pending_path = dir.join("update-pending.json");
        let pending = UpdatePendingRecord {
            previous_version: "0.8.2".into(),
            previous_build: "43".into(),
            target_version: "0.8.3".into(),
            target_build: "44".into(),
            target_exe_sha256: "a".repeat(64),
            service_exe_path: cur.to_string_lossy().into_owned(),
            backup_exe_path: backup.to_string_lossy().into_owned(),
            started_unix_ms: 1_000,
        };
        write_update_pending_to(&pending_path, &pending, None).unwrap();

        let mut start_calls = 0usize;
        let mut stop_calls = 0usize;
        let rb_outcome = complete_service_update_with_ops(
            &pending,
            || true,
            || {},
            || {
                start_calls += 1;
                Ok(())
            },
            || false, // Simulate crashed/unhealthy v0.8.3 service!
            || {
                stop_calls += 1;
            },
            rollback_swapped_executable,
            |rec| write_update_status_to(&status_path, rec, None),
            || {
                let _ = fs::remove_file(&pending_path);
            },
            |old| {
                let _ = cleanup_old_executable_with_retries(old, Duration::from_millis(50));
            },
            || 2_000,
        )
        .unwrap();
        assert!(matches!(
            rb_outcome,
            ServiceUpdateCompletionOutcome::RolledBack { .. }
        ));
        assert_eq!(stop_calls, 1);
        assert_eq!(
            start_calls, 2,
            "must start v0.8.3 once, then restart rolled-back v0.8.2"
        );
        assert_eq!(fs::read(&cur).unwrap(), b"v0.8.2-known-good");
        assert!(!backup.exists());
        assert!(!pending_path.exists());
        let recorded = read_update_status_from(&status_path).unwrap();
        assert_eq!(recorded.phase, UpdateStatusPhase::RolledBack);
        assert_eq!(recorded.current_version, "0.8.2");

        // 4. Happy-path swap + healthy `service-instance.json` verification -> `Succeeded` + `.old` cleaned up!
        let staged2 = dir.join("vela-win.exe.new2");
        fs::write(&staged2, b"v0.8.4-healthy").unwrap();
        swap_running_executable(&cur, &staged2, &backup).unwrap();
        let pending2 = UpdatePendingRecord {
            target_version: "0.8.4".into(),
            target_build: "45".into(),
            ..pending
        };
        write_update_pending_to(&pending_path, &pending2, None).unwrap();

        let good_marker = ServiceInstanceMarker {
            edition: crate::config::SERVICE_EDITION.into(),
            service_instance_id: "svc-900-3000".into(),
            service_version: "0.8.4".into(),
            service_build: "45".into(),
            service_pid: 900,
            active_session_id: Some(1),
            agent_pid: Some(901),
            supports_silent_update: true,
            updated_unix_ms: 3_000,
        };
        assert!(verify_upgraded_service_health(
            true,
            Some(&good_marker),
            "0.8.4",
            "45",
            1_000,
            |pid| pid == 900
        ));
        assert!(!verify_upgraded_service_health(
            true,
            Some(&good_marker),
            "0.8.4",
            "45",
            1_000,
            |_| false
        ));
        assert!(!verify_upgraded_service_health(
            true,
            Some(&good_marker),
            "0.8.5",
            "45",
            1_000,
            |_| true
        ));

        let ok_outcome = complete_service_update_with_ops(
            &pending2,
            || true,
            || {},
            || Ok(()),
            || {
                verify_upgraded_service_health(
                    true,
                    Some(&good_marker),
                    "0.8.4",
                    "45",
                    1_000,
                    |pid| pid == 900,
                )
            },
            || unreachable!("healthy upgrade must not stop service"),
            rollback_swapped_executable,
            |rec| write_update_status_to(&status_path, rec, None),
            || {
                let _ = fs::remove_file(&pending_path);
            },
            |old| {
                assert!(cleanup_old_executable_with_retries(
                    old,
                    Duration::from_millis(50)
                ));
            },
            || 3_500,
        )
        .unwrap();
        assert_eq!(ok_outcome, ServiceUpdateCompletionOutcome::Succeeded);
        assert_eq!(fs::read(&cur).unwrap(), b"v0.8.4-healthy");
        assert!(!backup.exists());
        assert!(!pending_path.exists());
        let ok_status = read_update_status_from(&status_path).unwrap();
        assert_eq!(ok_status.phase, UpdateStatusPhase::Succeeded);
        assert_eq!(ok_status.current_version, "0.8.4");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn consecutive_swaps_rotate_locked_old_backup_preserve_rollback_and_prune_when_unlocked() {
        let dir = temp_test_dir("consecutive-locked-old");
        let cur = dir.join("vela-win.exe");
        let backup = backup_old_exe_path(&cur);
        let unrelated = dir.join("README.txt");
        let non_digit_old = dir.join("vela-win.exe.old.keep");
        fs::write(&cur, b"v1-binary").unwrap();
        fs::write(&unrelated, b"keep-me").unwrap();
        fs::write(&non_digit_old, b"keep-me-too").unwrap();

        // Swap #1 (v1 -> v2): moves v1 into `vela-win.exe.old`, v2 into `vela-win.exe`.
        let staged_v2 = dir.join("vela-win.exe.new-v2");
        fs::write(&staged_v2, b"v2-binary").unwrap();
        swap_running_executable(&cur, &staged_v2, &backup).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"v2-binary");
        assert_eq!(fs::read(&backup).unwrap(), b"v1-binary");

        // Swap #2 (v2 -> v3) while `vela-win.exe.old` is image-locked (cannot delete, CAN rename!):
        // MUST rotate `vela-win.exe.old` -> `vela-win.exe.old.1700000000000` and succeed cleanly!
        let staged_v3 = dir.join("vela-win.exe.new-v3");
        fs::write(&staged_v3, b"v3-binary").unwrap();
        swap_running_executable_with_ops(
            &cur,
            &staged_v3,
            &backup,
            |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated Windows image lock on vela-win.exe.old (os error 5)",
                ))
            },
            |src, dst| {
                fs::rename(src, dst)?;
                Ok(())
            },
            || 1_700_000_000_000,
        )
        .unwrap();
        let retired1 = dir.join("vela-win.exe.old.1700000000000");
        assert_eq!(fs::read(&cur).unwrap(), b"v3-binary");
        assert_eq!(fs::read(&backup).unwrap(), b"v2-binary");
        assert_eq!(fs::read(&retired1).unwrap(), b"v1-binary");

        // Swap #3 (v3 -> v4) at the EXACT same unix_ms while `.old` is STILL locked:
        // collision guard MUST pick `.old.1700000000000.1`, AND a simulated step-2 failure MUST
        // roll back `v3` cleanly without corrupting `cur` or losing `retired1`/`retired2`!
        let staged_v4 = dir.join("vela-win.exe.new-v4");
        fs::write(&staged_v4, b"v4-binary").unwrap();
        let mut move_calls = 0usize;
        let step2_fail = swap_running_executable_with_ops(
            &cur,
            &staged_v4,
            &backup,
            |_| Err(std::io::Error::from_raw_os_error(32)),
            |src, dst| {
                move_calls += 1;
                // Call 1 = retire `.old -> .old.<ts>.1`, Call 2 = step 1 (`cur -> .old`),
                // Call 3 = step 2 (`staged -> cur`) -> fail!, Call 4 = rollback (`.old -> cur`).
                if move_calls == 3 {
                    bail!("simulated step-2 sharing violation");
                }
                fs::rename(src, dst)?;
                Ok(())
            },
            || 1_700_000_000_000,
        );
        assert!(step2_fail.is_err());
        let retired2 = dir.join("vela-win.exe.old.1700000000000.1");
        assert_eq!(
            fs::read(&cur).unwrap(),
            b"v3-binary",
            "step-2 failure after retiring locked .old must cleanly roll back cur to v3"
        );
        assert!(!backup.exists(), "rollback moved .old back into cur");
        assert_eq!(fs::read(&retired1).unwrap(), b"v1-binary");
        assert_eq!(fs::read(&retired2).unwrap(), b"v2-binary");
        assert_eq!(fs::read(&staged_v4).unwrap(), b"v4-binary");

        // Re-run Swap #3 cleanly so `backup` exists again alongside `retired1` and `retired2`.
        swap_running_executable(&cur, &staged_v4, &backup).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"v4-binary");
        assert_eq!(fs::read(&backup).unwrap(), b"v3-binary");

        // Once locks are released, `prune_retired_backup_executables` removes `.old`, `.old.<ts>`,
        // and `.old.<ts>.1` while preserving `vela-win.exe` and all non-matching sibling files!
        let removed = prune_retired_backup_executables(&cur);
        assert_eq!(removed, 3);
        assert!(!backup.exists());
        assert!(!retired1.exists());
        assert!(!retired2.exists());
        assert_eq!(fs::read(&cur).unwrap(), b"v4-binary");
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep-me");
        assert_eq!(fs::read(&non_digit_old).unwrap(), b"keep-me-too");

        // Second prune is a clean idempotent no-op.
        assert_eq!(prune_retired_backup_executables(&cur), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_tray_self_handoff_triggers_on_retired_image_or_newer_version_without_looping() {
        let prog_exe = Path::new(r"C:\Program Files\Vela\vela-win.exe");
        let prog_old = Path::new(r"C:\Program Files\Vela\vela-win.exe.old");
        let prog_retired = Path::new(r"C:\Program Files\Vela\vela-win.exe.old.1700000000000");
        let prog_retired_seq = Path::new(r"C:\Program Files\Vela\vela-win.exe.old.1700000000000.2");
        let per_user = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Vela\vela-win.exe");
        let dev_build = Path::new(r"D:\src\vela\target\debug\vela-win.exe");

        // Filename & retired-path parsing.
        assert!(is_retired_backup_filename(
            "vela-win.exe",
            "vela-win.exe.old"
        ));
        assert!(is_retired_backup_filename(
            "vela-win.exe",
            "vela-win.exe.old.1700000000000"
        ));
        assert!(is_retired_backup_filename(
            "vela-win.exe",
            "VELA-WIN.EXE.OLD.1700000000000.1"
        ));
        assert!(!is_retired_backup_filename("vela-win.exe", "vela-win.exe"));
        assert!(!is_retired_backup_filename(
            "vela-win.exe",
            "vela-win.exe.old.bak"
        ));
        assert!(!is_retired_backup_filename(
            "vela-win.exe",
            "vela-win.exe.old."
        ));
        assert_eq!(
            canonical_exe_path_from_retired_image(prog_old).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(
            canonical_exe_path_from_retired_image(prog_retired).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(
            canonical_exe_path_from_retired_image(prog_retired_seq).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(canonical_exe_path_from_retired_image(prog_exe), None);

        // Canonical path resolution preserves dev builds and resolves Program Files / per-user / retired.
        assert_eq!(
            resolve_tray_handoff_canonical_exe(prog_old, prog_exe, true).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(
            resolve_tray_handoff_canonical_exe(prog_exe, prog_exe, true).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(
            resolve_tray_handoff_canonical_exe(per_user, prog_exe, true).as_deref(),
            Some(prog_exe)
        );
        assert_eq!(
            resolve_tray_handoff_canonical_exe(dev_build, prog_exe, true),
            None
        );

        // 1. Running image is `.old` or `.old.<ts>` (even with live NTFS path = true!) while
        //    canonical `vela-win.exe` exists -> Handoff!
        let retired_decision = decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
            current_image_path: prog_retired,
            current_image_is_live_ntfs_path: true,
            canonical_exe_path: prog_exe,
            canonical_exe_exists: true,
            running_version: "0.8.7",
            running_build: Some("58"),
            update_status: None,
            running_service_release: None,
            handoff_guard_env: None,
        });
        let guard_v1 = match retired_decision {
            TraySelfHandoffDecision::Handoff {
                target_exe,
                reason,
                guard_value,
            } => {
                assert_eq!(target_exe, prog_exe);
                assert_eq!(reason, TrayHandoffReason::RetiredProcessImage);
                guard_value
            }
            other => panic!("expected RetiredProcessImage handoff, got {other:?}"),
        };

        // 2. `update-status.json` (`Succeeded`) reports strictly newer version or build when
        //    fallback `current_exe` is used (`live_ntfs = false`) -> Handoff!
        let succeeded_newer_build = UpdateStatusRecord {
            phase: UpdateStatusPhase::Succeeded,
            current_version: "0.8.7".into(),
            current_build: "59".into(),
            target_version: Some("0.8.7".into()),
            target_build: Some("59".into()),
            message: "upgraded".into(),
            updated_unix_ms: 10_000,
        };
        let status_decision = decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
            current_image_path: prog_exe,
            current_image_is_live_ntfs_path: false,
            canonical_exe_path: prog_exe,
            canonical_exe_exists: true,
            running_version: "0.8.7",
            running_build: Some("58"),
            update_status: Some(&succeeded_newer_build),
            running_service_release: None,
            handoff_guard_env: None,
        });
        assert!(matches!(
            status_decision,
            TraySelfHandoffDecision::Handoff {
                reason: TrayHandoffReason::NewerInstalledVersion,
                ..
            }
        ));

        // 2b. Live NTFS same-file guard: when `QueryFullProcessImageNameW` (`live_ntfs = true`)
        //     confirms the process is STILL running the exact canonical `vela-win.exe` on disk,
        //     NEVER trigger a bogus same-file self-relaunch even if `update-status.json` is stale!
        assert_eq!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: prog_exe,
                current_image_is_live_ntfs_path: true,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: Some(&succeeded_newer_build),
                running_service_release: Some(("0.8.8", Some("60"))),
                handoff_guard_env: None,
            }),
            TraySelfHandoffDecision::KeepCurrent
        );

        // 2c. Live NTFS path differs (per-user tray -> Program Files service binary) AND
        //     authoritative `running_service_release` overrides stale `update-status.json`!
        let stale_status_v88 = UpdateStatusRecord {
            phase: UpdateStatusPhase::Succeeded,
            current_version: "0.8.8".into(),
            current_build: "60".into(),
            ..succeeded_newer_build.clone()
        };
        assert_eq!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: per_user,
                current_image_is_live_ntfs_path: true,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: Some(&stale_status_v88),
                running_service_release: Some(("0.8.7", Some("58"))),
                handoff_guard_env: None,
            }),
            TraySelfHandoffDecision::KeepCurrent,
            "authoritative running_service_release (0.8.7) must override stale update-status.json (0.8.8)"
        );
        // When live `running_service_release` IS newer than per-user tray, handoff fires even with live_ntfs=true!
        assert!(matches!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: per_user,
                current_image_is_live_ntfs_path: true,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: None,
                running_service_release: Some(("0.8.8", Some("60"))),
                handoff_guard_env: None,
            }),
            TraySelfHandoffDecision::Handoff {
                reason: TrayHandoffReason::NewerInstalledVersion,
                ..
            }
        ));

        // 3. Anti-loop guard: if the spawned process somehow STILL runs the same `(version, build)`
        //    targeting the same exe, guard MUST return `KeepCurrent` (max 1 handoff attempt)!
        assert_eq!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: prog_exe,
                current_image_is_live_ntfs_path: false,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: Some(&succeeded_newer_build),
                running_service_release: Some(("0.8.8", Some("60"))),
                handoff_guard_env: Some(&guard_v1),
            }),
            TraySelfHandoffDecision::KeepCurrent
        );

        // 4. Consecutive upgrade (`v1 -> v2 -> v3`): once the spawned tray actually advanced to
        //    build 59 (`v2`), the inherited `v1` guard MUST NOT block a subsequent handoff to `v3`!
        let succeeded_v3 = UpdateStatusRecord {
            phase: UpdateStatusPhase::Succeeded,
            current_version: "0.8.8".into(),
            current_build: "60".into(),
            ..succeeded_newer_build.clone()
        };
        assert!(matches!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: prog_exe,
                current_image_is_live_ntfs_path: false,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("59"),
                update_status: Some(&succeeded_v3),
                running_service_release: Some(("0.8.8", Some("60"))),
                handoff_guard_env: Some(&guard_v1),
            }),
            TraySelfHandoffDecision::Handoff {
                reason: TrayHandoffReason::NewerInstalledVersion,
                ..
            }
        ));

        // 5. Already running canonical latest binary, `Applying`, `Error`, `RolledBack`, or missing
        //    canonical binary MUST NOT trigger handoff!
        for status in [
            UpdateStatusRecord {
                phase: UpdateStatusPhase::Succeeded,
                current_version: "0.8.8".into(),
                current_build: "60".into(),
                ..Default::default()
            },
            UpdateStatusRecord {
                phase: UpdateStatusPhase::Error,
                current_version: "0.8.9".into(),
                current_build: "61".into(),
                ..Default::default()
            },
            UpdateStatusRecord {
                phase: UpdateStatusPhase::RolledBack,
                current_version: "0.8.9".into(),
                current_build: "61".into(),
                ..Default::default()
            },
            UpdateStatusRecord {
                phase: UpdateStatusPhase::Applying,
                current_version: "0.8.8".into(),
                current_build: "60".into(),
                ..Default::default()
            },
        ] {
            assert_eq!(
                decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                    current_image_path: prog_exe,
                    current_image_is_live_ntfs_path: false,
                    canonical_exe_path: prog_exe,
                    canonical_exe_exists: true,
                    running_version: "0.8.8",
                    running_build: Some("60"),
                    update_status: Some(&status),
                    running_service_release: Some(("0.8.8", Some("60"))),
                    handoff_guard_env: None,
                }),
                TraySelfHandoffDecision::KeepCurrent,
                "must not hand off for phase {:?}",
                status.phase
            );
        }

        // Mid-swap `Applying` defers even when current image is already `.old`!
        let applying = UpdateStatusRecord {
            phase: UpdateStatusPhase::Applying,
            current_version: "0.8.7".into(),
            current_build: "58".into(),
            ..Default::default()
        };
        assert_eq!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: prog_old,
                current_image_is_live_ntfs_path: true,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: true,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: Some(&applying),
                running_service_release: None,
                handoff_guard_env: None,
            }),
            TraySelfHandoffDecision::KeepCurrent
        );

        // Missing canonical exe on disk -> KeepCurrent even if running `.old`.
        assert_eq!(
            decide_interactive_tray_self_handoff(&TraySelfHandoffInput {
                current_image_path: prog_old,
                current_image_is_live_ntfs_path: true,
                canonical_exe_path: prog_exe,
                canonical_exe_exists: false,
                running_version: "0.8.7",
                running_build: Some("58"),
                update_status: Some(&succeeded_v3),
                running_service_release: Some(("0.8.8", Some("60"))),
                handoff_guard_env: None,
            }),
            TraySelfHandoffDecision::KeepCurrent
        );

        // 6. Active session deferral: MUST defer while Viewer slots, install, or standalone host
        //    connection is active, and allow immediately once all three are idle!
        assert!(should_defer_interactive_tray_handoff(1, false, false));
        assert!(should_defer_interactive_tray_handoff(0, true, false));
        assert!(should_defer_interactive_tray_handoff(0, false, true));
        assert!(!should_defer_interactive_tray_handoff(0, false, false));

        // 7. Scoped `update-status.json` lookup: standalone per-user binary MUST ignore leftover
        //    `%ProgramData%\Vela\update-status.json` when user status is absent!
        let scope_dir = temp_test_dir("tray-status-scope");
        let sys_status_path = scope_dir.join("programdata-update-status.json");
        let usr_status_path = scope_dir.join("appdata-update-status.json");
        write_update_status_to(&sys_status_path, &stale_status_v88, None).unwrap();
        assert_eq!(
            read_update_status_for_tray_target_from(per_user, &sys_status_path, &usr_status_path),
            None,
            "standalone per-user target must ignore leftover ProgramData service update-status.json"
        );
        assert_eq!(
            read_update_status_for_tray_target_from(prog_exe, &sys_status_path, &usr_status_path),
            Some(stale_status_v88.clone()),
            "Program Files service target reads ProgramData update-status.json"
        );
        write_update_status_to(&usr_status_path, &succeeded_newer_build, None).unwrap();
        assert_eq!(
            read_update_status_for_tray_target_from(per_user, &sys_status_path, &usr_status_path),
            Some(succeeded_newer_build),
            "standalone per-user target reads user update-status.json"
        );
        let _ = fs::remove_dir_all(&scope_dir);
    }

    #[test]
    fn service_update_poll_intervals_and_transient_error_backoff_ladder() {
        assert_eq!(
            service_update_poll_interval_for_channel(config::UpdateChannel::Stable),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            service_update_poll_interval_for_channel(config::UpdateChannel::Prerelease),
            Duration::from_secs(60 * 60)
        );

        // Zero consecutive failures -> steady channel poll interval.
        assert_eq!(
            next_service_update_wait(config::UpdateChannel::Stable, 0),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            next_service_update_wait(config::UpdateChannel::Prerelease, 0),
            Duration::from_secs(60 * 60)
        );

        // Transient failures step through 5m -> 15m -> 30m -> 60m -> 60m (capped at channel poll).
        for channel in [
            config::UpdateChannel::Stable,
            config::UpdateChannel::Prerelease,
        ] {
            assert_eq!(
                next_service_update_wait(channel, 1),
                Duration::from_secs(5 * 60)
            );
            assert_eq!(
                next_service_update_wait(channel, 2),
                Duration::from_secs(15 * 60)
            );
            assert_eq!(
                next_service_update_wait(channel, 3),
                Duration::from_secs(30 * 60)
            );
            assert_eq!(
                next_service_update_wait(channel, 4),
                Duration::from_secs(60 * 60)
            );
            assert_eq!(
                next_service_update_wait(channel, 99),
                Duration::from_secs(60 * 60)
            );
            assert_eq!(
                next_service_update_wait(channel, u32::MAX),
                Duration::from_secs(60 * 60)
            );
        }
    }
}
