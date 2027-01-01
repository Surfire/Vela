//! Persistent settings JSON for Vela Windows Host (`%APPDATA%\Vela\config.json`).

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::RandomState;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use vela_protocol::DEFAULT_PORT;

/// Protected Windows SDDL for `%ProgramData%\Vela`:
/// `SYSTEM` + `Administrators` full control; `Users` read-only (zero user write access).
pub const SDDL_PROGRAM_DATA_ROOT: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)";

/// Protected Windows SDDL for `%ProgramData%\Vela\certs`:
/// `SYSTEM` + `Administrators` full control ONLY (zero `Users` read or write access).
pub const SDDL_PROGRAM_DATA_CERTS: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Protected Windows SDDL for `%ProgramFiles%\Vela` and staged `vela-win.exe`:
/// `SYSTEM` + `Administrators` full control; `Users` read & execute only.
pub const SDDL_PROGRAM_FILES_BIN: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)";

/// Returns `true` when `sid` is a valid Windows SID string (`S-1-...`, ASCII digits and `-` only).
pub fn is_valid_windows_sid(sid: &str) -> bool {
    let trimmed = sid.trim();
    if !trimmed.starts_with("S-1-") {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    parts.len() >= 4
        && parts[0] == "S"
        && parts[1..]
            .iter()
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
}

/// Builds a protected Windows SDDL (`D:P`) for `%ProgramData%\Vela\service-state.json`.
///
/// Always grants `SYSTEM` + `Administrators` full control and blocks inherited `BU` (Built-in Users)
/// read access so other local users on a multi-user Windows host cannot read `pairing_token`.
/// When an interactive user SID is present (active or sole disconnected console/RDP user), grants
/// read-only (`FR`) solely to that SID so the user's companion GUI can display live state without
/// `Permission denied` across RDP/PreLogon session transitions.
pub fn service_state_sddl(interactive_user_sid: Option<&str>) -> String {
    match interactive_user_sid.map(str::trim) {
        Some(sid) if is_valid_windows_sid(sid) => {
            format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})")
        }
        _ => "D:P(A;;FA;;;SY)(A;;FA;;;BA)".to_string(),
    }
}

/// Resolves which user SID should receive read-only `(A;;FR;;;{sid})` access on
/// `service-state.json`:
/// - Prefers the currently active logged-in interactive user SID (`active_sid`).
/// - When the active console session is at `PreLogon` (`active_sid == None`, e.g. Session 2 right
///   after RDP disconnect), preserves read access strictly for the **sole unique** valid
///   `WTSDisconnected` interactive user SID until a different user logs in (or logs off).
/// - Fails closed (`None`, SY+BA only) whenever zero or multiple distinct users are disconnected.
pub fn resolve_service_state_reader_sid(
    active_sid: Option<&str>,
    disconnected_sids: &[String],
) -> Option<String> {
    if let Some(sid) = active_sid
        .map(str::trim)
        .filter(|s| is_valid_windows_sid(s))
    {
        return Some(sid.to_string());
    }
    let mut unique_valid: Option<&str> = None;
    for raw in disconnected_sids {
        let sid = raw.trim();
        if !is_valid_windows_sid(sid) {
            continue;
        }
        match unique_valid {
            None => unique_valid = Some(sid),
            Some(existing) if existing == sid => {}
            Some(_) => return None,
        }
    }
    unique_valid.map(ToString::to_string)
}

/// Builds a protected Windows SDDL (`D:P`) for `--session-agent` security command events
/// (`RotateToken` / `RevokeAllPeers`): grants `SYSTEM` + `Administrators` full control and
/// grants strictly `SYNCHRONIZE | EVENT_MODIFY_STATE` (`0x00100002`) solely to the active
/// interactive user SID (never `BU` Built-in Users).
pub fn service_command_event_sddl(interactive_user_sid: Option<&str>) -> String {
    match interactive_user_sid.map(str::trim) {
        Some(sid) if is_valid_windows_sid(sid) => {
            format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100002;;;{sid})")
        }
        _ => "D:P(A;;GA;;;SY)(A;;GA;;;BA)".to_string(),
    }
}

/// Trusted Windows owner SID policy enforced by [`harden_path_dacl`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardenedOwnerSid {
    /// `NT AUTHORITY\SYSTEM` (`S-1-5-18`), used when running as `LocalSystem`.
    LocalSystem,
    /// `BUILTIN\Administrators` (`S-1-5-32-544`), used when running as an elevated installer/admin.
    BuiltinAdministrators,
}

impl HardenedOwnerSid {
    pub fn sddl_alias(self) -> &'static str {
        match self {
            Self::LocalSystem => "SY",
            Self::BuiltinAdministrators => "BA",
        }
    }
}

/// Selects the explicit `OWNER_SECURITY_INFORMATION` target SID for hardened system paths.
pub fn preferred_hardened_owner_sid(is_system: bool) -> HardenedOwnerSid {
    if is_system {
        HardenedOwnerSid::LocalSystem
    } else {
        HardenedOwnerSid::BuiltinAdministrators
    }
}

/// Evaluates whether an existing `%ProgramData%\Vela` or `%ProgramData%\Vela\certs` directory
/// can be safely trusted and hardened without accepting attacker-preplanted files or junctions.
///
/// - Rejects any reparse point / symlink on the directory itself or any direct child entry.
/// - Fails closed when `child_entries` is `None` (directory could not be enumerated, e.g., hostile
///   deny-read DACL hiding pre-planted files).
/// - Rejects any pre-existing child entry whose Owner SID is neither `SYSTEM` nor `Administrators`.
/// - Rejects a non-empty directory whose own Owner SID is untrusted (an empty pre-created dir may
///   still have ownership forcibly transferred to `SYSTEM`/`Administrators` and its DACL locked).
pub fn evaluate_program_data_dir_trust(
    exists: bool,
    is_reparse: bool,
    owner_trusted: bool,
    child_entries: Option<&[(bool, bool)]>,
) -> Result<()> {
    if !exists {
        return Ok(());
    }
    ensure!(
        !is_reparse,
        "refusing to trust reparse point / symlink in ProgramData path"
    );
    let children = child_entries
        .ok_or_else(|| anyhow::anyhow!("refusing to trust unreadable ProgramData directory"))?;
    for &(child_is_reparse, child_owner_trusted) in children {
        ensure!(
            !child_is_reparse,
            "refusing to trust reparse point / symlink inside ProgramData directory"
        );
        ensure!(
            child_owner_trusted,
            "refusing to trust pre-existing ProgramData file owned by untrusted SID"
        );
    }
    if !owner_trusted && !children.is_empty() {
        anyhow::bail!("refusing to trust non-empty ProgramData directory owned by untrusted SID");
    }
    Ok(())
}

/// Resolves the Windows `%ProgramData%\Vela` directory strictly from OS `FOLDERID_ProgramData`
/// (ignoring `ProgramData` / `ALLUSERSPROFILE` environment variables that an attacker could spoof).
pub fn resolve_windows_program_data_dir(known_folder: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = known_folder
        && !dir.as_os_str().is_empty()
    {
        return dir.join("Vela");
    }
    PathBuf::from(r"C:\ProgramData").join("Vela")
}

/// Returns the active interactive Windows user's SID string (e.g. `"S-1-5-21-..."`) when running
/// on Windows, or `None` on non-Windows platforms.
pub fn active_interactive_user_sid() -> Option<String> {
    #[cfg(windows)]
    {
        windows_security::active_interactive_user_sid()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

static ATOMIC_TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Release channel for automatic/manual update checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Prerelease,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "prerelease",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Persistent host configuration stored in `%APPDATA%\Vela\config.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostConfig {
    pub port: u16,
    pub launch_at_login: bool,
    pub clipboard_sync: bool,
    pub p2p_enabled: bool,
    pub custom_relay_url: String,
    pub prefer_virtual_display: bool,
    #[serde(default = "default_true")]
    pub auto_detach_virtual_display: bool,
    #[serde(default)]
    pub virtual_display_as_primary: bool,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    pub update_channel: UpdateChannel,
    pub audio_enabled: bool,
    pub language: String,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            launch_at_login: false,
            clipboard_sync: true,
            p2p_enabled: true,
            custom_relay_url: String::new(),
            prefer_virtual_display: true,
            auto_detach_virtual_display: true,
            virtual_display_as_primary: false,
            auto_update: true,
            update_channel: UpdateChannel::Stable,
            audio_enabled: true,
            language: "zh-Hans".to_string(),
        }
    }
}

impl HostConfig {
    /// Normalizes fields after deserialization or user edit so invalid values never persist.
    pub fn normalize(&mut self) {
        if self.port == 0 {
            self.port = DEFAULT_PORT;
        }
        self.custom_relay_url = normalize_relay_url(&self.custom_relay_url);
        let lang = self.language.trim();
        if lang.eq_ignore_ascii_case("en") || lang.eq_ignore_ascii_case("en-us") {
            self.language = "en".to_string();
        } else {
            self.language = "zh-Hans".to_string();
        }
    }

    /// Applies the `--no-vdd` CLI alias override (`prefer_virtual_display = false`).
    pub fn apply_no_vdd_override(&mut self, no_vdd: bool) {
        if no_vdd {
            self.prefer_virtual_display = false;
        }
    }

    /// Loads configuration from `path`, falling back to defaults when the file is absent.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut cfg: Self = serde_json::from_str(strip_utf8_bom(&raw))
            .with_context(|| format!("failed to parse config JSON {}", path.display()))?;
        cfg.normalize();
        Ok(cfg)
    }

    /// Persists configuration atomically (unpredictable exclusive temp file + atomic replace) to `path`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut clean = self.clone();
        clean.normalize();
        let json = serde_json::to_string_pretty(&clean).context("failed to serialize config")?;
        write_file_atomic_hardened(path, format!("{json}\n").as_bytes())
            .with_context(|| format!("failed to save config to {}", path.display()))
    }

    /// Loads from the active interactive user's configuration path (`%APPDATA%\Vela\config.json`),
    /// resolving the real logged-in user's profile when running as `LocalSystem`.
    pub fn load_default() -> Result<Self> {
        Self::load_from(&active_user_config_path())
    }

    /// Merges ONLY non-security-sensitive UX preferences (`clipboard_sync`, `prefer_virtual_display`,
    /// `auto_detach_virtual_display`, `virtual_display_as_primary`, `auto_update`, `audio_enabled`,
    /// `language`) from `user_cfg`
    /// onto a privileged base config (`self`).
    ///
    /// Security-sensitive host settings (`port`, `p2p_enabled`, `custom_relay_url`,
    /// `update_channel`, `launch_at_login`) remain strictly anchored to the privileged base so an
    /// unprivileged user writing `%APPDATA%\Vela\config.json` can never hijack `LocalSystem` relay,
    /// listener port, P2P exposure, or update channel policy. Allowing `auto_update` as a UX opt-in
    /// toggle is safe because `LocalSystem` still independently enforces the system-anchored
    /// `update_channel`, pinned GitHub/CDN origins, Ed25519 manifest signature, SHA-256,
    /// Authenticode verification, and strict `is_newer_release` anti-rollback.
    pub fn merge_user_ux_preferences(&self, user_cfg: &Self) -> Self {
        let mut merged = self.clone();
        merged.clipboard_sync = user_cfg.clipboard_sync;
        merged.prefer_virtual_display = user_cfg.prefer_virtual_display;
        merged.auto_detach_virtual_display = user_cfg.auto_detach_virtual_display;
        merged.virtual_display_as_primary = user_cfg.virtual_display_as_primary;
        merged.auto_update = user_cfg.auto_update;
        merged.audio_enabled = user_cfg.audio_enabled;
        merged.language = user_cfg.language.clone();
        merged.normalize();
        merged
    }

    /// Loads `LocalSystem` service-agent configuration from a privileged `system_path`
    /// (`%ProgramData%\Vela\config.json`), optionally overlaying ONLY harmless UX preferences from
    /// an interactive user config path after validating neither path nor its parent directory
    /// traverses symlinks/reparse points and `is_trusted_owner` accepts `system_path` and its parent.
    pub fn load_for_service_agent_from_with_owner_check<F>(
        system_path: &Path,
        user_path: Option<&Path>,
        is_trusted_owner: F,
    ) -> Self
    where
        F: Fn(&Path) -> bool,
    {
        let sys_parent_safe = system_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(reject_dir_and_parent_reparse_points)
            .transpose()
            .is_ok();
        let sys_self_safe = reject_if_reparse_point(system_path).is_ok();
        let parent_owner_ok = system_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.exists())
            .map(&is_trusted_owner)
            .unwrap_or(true);
        let file_owner_ok = if system_path.exists() {
            is_trusted_owner(system_path)
        } else {
            true
        };

        let mut base = if sys_parent_safe && sys_self_safe && parent_owner_ok && file_owner_ok {
            Self::load_from(system_path).unwrap_or_default()
        } else {
            Self::default()
        };
        base.normalize();

        if let Some(u_path) = user_path
            && u_path != system_path
            && reject_if_reparse_point(u_path).is_ok()
            && u_path
                .parent()
                .map(reject_dir_and_parent_reparse_points)
                .transpose()
                .is_ok()
            && let Ok(user_cfg) = Self::load_from(u_path)
        {
            return base.merge_user_ux_preferences(&user_cfg);
        }
        base
    }

    /// Loads `LocalSystem` service-agent configuration from a privileged `system_path`
    /// (`%ProgramData%\Vela\config.json`), enforcing symlink/reparse checks and (on Windows)
    /// `SYSTEM`/`Administrators` ownership verification on `system_path` and its parent directory.
    pub fn load_for_service_agent_from(system_path: &Path, user_path: Option<&Path>) -> Self {
        #[cfg(windows)]
        let owner_check =
            |p: &Path| windows_security::is_path_owned_by_system_or_admin_win32(p).unwrap_or(false);
        #[cfg(not(windows))]
        let owner_check = |_p: &Path| true;
        Self::load_for_service_agent_from_with_owner_check(system_path, user_path, owner_check)
    }

    /// Loads configuration safely for `LocalSystem` (`--session-agent`), never trusting
    /// user-writable AppData for security-sensitive overrides (`port`, `custom_relay_url`,
    /// `p2p_enabled`, `update_channel`).
    pub fn load_for_service_agent() -> Self {
        let sys_path = system_service_config_path();
        let user_path = active_interactive_user_config_path();
        Self::load_for_service_agent_from(&sys_path, user_path.as_deref())
    }

    pub fn save_user_edit(&mut self, edit: Self) -> Result<()> {
        self.save_user_edit_to(edit, &active_user_config_path(), |enabled| {
            let previous = query_launch_at_login().context("could not read launch at login")?;
            if previous != enabled {
                set_launch_at_login(enabled)?;
                if query_launch_at_login() != Some(enabled) {
                    set_launch_at_login(previous).context("could not restore launch at login")?;
                    anyhow::bail!("could not confirm launch at login");
                }
            }
            Ok(previous)
        })
    }

    fn save_user_edit_to(
        &mut self,
        mut edit: Self,
        path: &Path,
        apply_login: impl Fn(bool) -> Result<bool>,
    ) -> Result<()> {
        ensure!(edit.port >= 1024, "invalid listen port");
        let has_relay = !edit.custom_relay_url.trim().is_empty();
        edit.normalize();
        ensure!(
            !has_relay
                || edit
                    .custom_relay_url
                    .strip_prefix("https://")
                    .is_some_and(|s| {
                        !s.split(['/', '?', '#'])
                            .next()
                            .unwrap_or_default()
                            .is_empty()
                    }),
            "invalid relay URL"
        );
        // The UI thread serializes edits. Do not publish any runtime settings until
        // both stores have succeeded. Undo the HKCU change if atomic replace fails.
        let previous_login = if edit.launch_at_login != self.launch_at_login {
            Some(apply_login(edit.launch_at_login)?)
        } else {
            None
        };
        if let Err(err) = edit.save_to(path) {
            if let Some(previous) = previous_login
                && previous != edit.launch_at_login
            {
                apply_login(previous).context("could not restore launch at login")?;
            }
            return Err(err);
        }
        *self = edit;
        Ok(())
    }

    /// Saves to the default OS configuration path.
    pub fn save_default(&self) -> Result<()> {
        self.save_to(&active_user_config_path())
    }
}

/// Validates and trims a custom P2P relay URL (must be empty or start with `https://`).
pub fn normalize_relay_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("https://") && !trimmed.chars().any(char::is_whitespace) {
        trimmed.trim_end_matches('/').to_string()
    } else {
        String::new()
    }
}

/// Returns `%APPDATA%\Vela` on Windows, or `$HOME/.config/vela` on Unix.
pub fn app_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA")
            && !appdata.is_empty()
        {
            return PathBuf::from(appdata).join("Vela");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join("Vela");
        }
        PathBuf::from("Vela")
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("vela");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join(".config").join("vela");
        }
        std::env::temp_dir().join("vela")
    }
}

/// Returns `%LOCALAPPDATA%\Vela\WebView2` on Windows for the isolated WebView2 profile.
pub fn webview_user_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local).join("Vela").join("WebView2");
        }
    }
    app_data_dir().join("WebView2")
}

/// Returns `true` when `path` points inside Windows Session 0's `systemprofile` directory.
pub fn is_systemprofile_path(path: &Path) -> bool {
    path.to_string_lossy()
        .split(['\\', '/'])
        .any(|seg| seg.eq_ignore_ascii_case("systemprofile"))
}

/// Applies an explicit protected Windows DACL (`SDDL`) to `path` (directory or file),
/// blocking inheritance (`D:P`) so non-admin users cannot hijack or read restricted paths.
/// Validates SDDL syntax minimally and returns `Ok(())` on non-Windows hosts.
pub fn harden_path_dacl(path: &Path, sddl: &str) -> Result<()> {
    ensure!(!sddl.trim().is_empty(), "SDDL string must not be empty");
    #[cfg(windows)]
    {
        windows_security::harden_path_dacl_win32(path, sddl)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Returns `true` for `%ProgramData%\Vela` direct children that carry a stricter protected DACL
/// than [`SDDL_PROGRAM_DATA_ROOT`] (`certs`, `update-staging`, `update-pending.json`,
/// `service-state.json`, and their atomic staging temp files) so root hardening never downgrades
/// them to `Users`-readable.
pub fn should_skip_program_data_root_child_dacl(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "certs"
        || lower == "update-staging"
        || lower == "update-pending.json"
        || lower.starts_with(".update-pending.json.")
        || lower == "service-state.json"
        || lower.starts_with(".service-state.json.")
        || lower == "service-instance.json"
        || lower.starts_with(".service-instance.json.")
}

/// Creates `%ProgramData%\Vela` (if absent), verifies no reparse points or untrusted pre-planted
/// files exist (inspecting all direct children and failing closed if unreadable), transfers Owner
/// SID to `SYSTEM`/`Administrators`, and enforces its protected DACL (`SYSTEM`+`Administrators`
/// full control, `Users` read-only).
pub fn ensure_program_data_hardened() -> Result<PathBuf> {
    let dir = program_data_dir();
    reject_if_reparse_point(&dir)?;
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&dir)?;
    fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create program data dir {}", dir.display()))?;
    reject_if_reparse_point(&dir)?;
    harden_path_dacl(&dir, SDDL_PROGRAM_DATA_ROOT)?;
    // Re-verify after locking the directory DACL to close any pre-lock child-planting TOCTOU.
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&dir)?;
    harden_direct_children_dacl(
        &dir,
        SDDL_PROGRAM_DATA_ROOT,
        should_skip_program_data_root_child_dacl,
    )?;
    Ok(dir)
}

/// Creates `%ProgramData%\Vela\certs` (if absent), rejects reparse points or untrusted owners on
/// any pre-existing certificate/authorization files (failing closed if unreadable), transfers
/// Owner SID to `SYSTEM`/`Administrators`, and enforces its protected DACL
/// (`SYSTEM`+`Administrators` ONLY).
pub fn ensure_program_data_certs_hardened() -> Result<PathBuf> {
    let root = ensure_program_data_hardened()?;
    let certs = root.join("certs");
    reject_if_reparse_point(&certs)?;
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&certs)?;
    fs::create_dir_all(&certs)
        .with_context(|| format!("failed to create certs dir {}", certs.display()))?;
    reject_if_reparse_point(&certs)?;
    harden_path_dacl(&certs, SDDL_PROGRAM_DATA_CERTS)?;
    // Re-verify after locking certs DACL so raced untrusted files are rejected before hardening.
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&certs)?;
    harden_direct_children_dacl(&certs, SDDL_PROGRAM_DATA_CERTS, |_| false)?;
    Ok(certs)
}

/// Returns `%ProgramData%\Vela\update-staging` (SYSTEM + Administrators ONLY staging directory for
/// autonomous `VelaHostService` portable downloads & extracted binaries).
pub fn program_data_update_staging_dir() -> PathBuf {
    program_data_dir().join("update-staging")
}

/// Returns `%ProgramData%\Vela\update-pending.json` (SYSTEM + Administrators ONLY transaction log
/// consumed by `--complete-service-update` for health verification & automatic rollback).
pub fn program_data_update_pending_path() -> PathBuf {
    program_data_dir().join("update-pending.json")
}

/// Returns `%ProgramData%\Vela\update-status.json` (`SYSTEM` + `Administrators` full control,
/// `Users` read-only via [`SDDL_PROGRAM_DATA_ROOT`] so Companion UI can display live status).
pub fn program_data_update_status_path() -> PathBuf {
    program_data_dir().join("update-status.json")
}

/// Returns `%APPDATA%\Vela\updates\update-status.json` for standalone user-mode updates.
pub fn user_update_status_path() -> PathBuf {
    app_data_dir().join("updates").join("update-status.json")
}

/// Creates `%ProgramData%\Vela\update-staging` (if absent), rejects reparse points or untrusted
/// owners on any pre-existing staging files (failing closed if unreadable), transfers Owner SID to
/// `SYSTEM`/`Administrators`, and enforces [`SDDL_PROGRAM_DATA_CERTS`] (`SY` + `BA` ONLY; zero
/// `Users` read or write access).
pub fn ensure_program_data_update_staging_hardened() -> Result<PathBuf> {
    let root = ensure_program_data_hardened()?;
    let staging = root.join("update-staging");
    reject_if_reparse_point(&staging)?;
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&staging)?;
    fs::create_dir_all(&staging)
        .with_context(|| format!("failed to create update-staging dir {}", staging.display()))?;
    reject_if_reparse_point(&staging)?;
    harden_path_dacl(&staging, SDDL_PROGRAM_DATA_CERTS)?;
    #[cfg(windows)]
    windows_security::verify_program_data_dir_before_trust(&staging)?;
    harden_direct_children_dacl(&staging, SDDL_PROGRAM_DATA_CERTS, |_| false)?;
    Ok(staging)
}

fn harden_direct_children_dacl<F>(dir: &Path, sddl: &str, should_skip: F) -> Result<()>
where
    F: Fn(&str) -> bool,
{
    let entries = fs::read_dir(dir)
        .with_context(|| format!("failed to enumerate ProgramData dir {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("failed reading entry in {}", dir.display()))?;
        let name = entry.file_name();
        if should_skip(&name.to_string_lossy()) {
            continue;
        }
        let child = entry.path();
        reject_if_reparse_point(&child)?;
        harden_path_dacl(&child, sddl)?;
    }
    Ok(())
}

/// Rejects `path` if it exists as a symlink or (on Windows) an NTFS reparse point / junction.
pub fn reject_if_reparse_point(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(
            !meta.file_type().is_symlink(),
            "refusing to operate on symlink/reparse point {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        windows_security::reject_reparse_point_win32(path)?;
    }
    Ok(())
}

/// Checks both `dir` and its immediate parent directory (when not a filesystem root) for symlinks
/// or NTFS directory junctions (e.g. catches `Downloads` being a junction when targeting
/// `Downloads\Vela`).
pub fn reject_dir_and_parent_reparse_points(dir: &Path) -> Result<()> {
    if let Some(parent) = dir.parent()
        && parent.file_name().is_some()
    {
        reject_if_reparse_point(parent)?;
    }
    reject_if_reparse_point(dir)?;
    Ok(())
}

/// Ensures `dir` exists and neither `dir` nor its immediate parent is a symlink/junction.
pub fn ensure_safe_directory_no_reparse(dir: &Path) -> Result<()> {
    reject_dir_and_parent_reparse_points(dir)?;
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create directory {}", dir.display()))?;
    reject_dir_and_parent_reparse_points(dir)?;
    let meta = fs::symlink_metadata(dir)
        .with_context(|| format!("failed to stat directory {}", dir.display()))?;
    ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "path {} is not a safe regular directory",
        dir.display()
    );
    Ok(())
}

/// Safely opens/creates an append-only log file (`dir/filename`) refusing symlinks and NTFS
/// junctions on `dir`, its immediate parent, and the target file itself (`FILE_FLAG_OPEN_REPARSE_POINT`).
pub fn open_log_file_hardened(dir: &Path, filename: &str) -> Result<fs::File> {
    ensure!(
        !filename.is_empty()
            && !filename.contains(['/', '\\'])
            && filename != "."
            && filename != "..",
        "invalid log filename '{filename}'"
    );
    ensure_safe_directory_no_reparse(dir)?;
    let log_path = dir.join(filename);
    reject_if_reparse_point(&log_path)?;
    if let Ok(meta) = fs::symlink_metadata(&log_path) {
        ensure!(
            meta.is_file() && !meta.file_type().is_symlink(),
            "refusing to write log to non-regular file {}",
            log_path.display()
        );
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = opts
        .open(&log_path)
        .with_context(|| format!("failed to open hardened log file {}", log_path.display()))?;
    #[cfg(windows)]
    windows_security::verify_open_file_not_reparse_win32(&file, &log_path)?;
    let opened_meta = file
        .metadata()
        .with_context(|| format!("failed to inspect opened log file {}", log_path.display()))?;
    ensure!(
        opened_meta.is_file(),
        "opened log target {} is not a regular file",
        log_path.display()
    );
    Ok(file)
}

/// Maximum attempts for Windows `MoveFileExW` atomic replacement when a concurrent reader (e.g.
/// companion tray UI polling `service-state.json` or Defender scanning a fresh temp file) briefly
/// holds an open handle.
pub const ATOMIC_REPLACE_MAX_ATTEMPTS: usize = 8;

/// Base backoff step between transient Windows `MoveFileExW` atomic-replace retries.
pub const ATOMIC_REPLACE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

/// Linear progressive backoff for transient `MoveFileExW` retries (`10ms * attempt`, capped at
/// `80ms`; `0ms` overhead on the normal first-attempt success path, up to `~280ms` worst case).
pub const fn atomic_replace_backoff_delay(attempt: usize) -> std::time::Duration {
    let mult = if attempt == 0 {
        1
    } else if attempt > 8 {
        8
    } else {
        attempt as u64
    };
    std::time::Duration::from_millis(10 * mult)
}

/// Returns `true` when a raw Windows `HRESULT` represents transient `ERROR_ACCESS_DENIED`
/// (`0x8007_0005`) or `ERROR_SHARING_VIOLATION` (`0x8007_0020`, Win32 error 32).
pub const fn is_transient_win32_replace_hresult(hresult_bits: u32) -> bool {
    hresult_bits == 0x8007_0005 || hresult_bits == 0x8007_0020
}

/// Retries an atomic replace operation up to `max_attempts` times when `is_retryable(&err)` returns
/// `true`, calling `sleep_fn(attempt)` between attempts and failing fast on non-retryable errors.
pub fn retry_transient_atomic_replace<T, E, Op, Pred, Sleep>(
    max_attempts: usize,
    mut op: Op,
    is_retryable: Pred,
    mut sleep_fn: Sleep,
) -> std::result::Result<T, E>
where
    Op: FnMut() -> std::result::Result<T, E>,
    Pred: Fn(&E) -> bool,
    Sleep: FnMut(usize),
{
    let attempts = max_attempts.max(1);
    for attempt in 1..=attempts {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if attempt < attempts && is_retryable(&err) => {
                sleep_fn(attempt);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("attempts >= 1 always returns inside the loop")
}

/// Atomically replaces `dst` with `tmp` (`MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` on
/// Windows, `fs::rename` on Unix) after rejecting symlinks/reparse points on both paths.
pub fn replace_file_atomic(tmp: &Path, dst: &Path) -> Result<()> {
    reject_if_reparse_point(tmp)?;
    reject_if_reparse_point(dst)?;
    #[cfg(windows)]
    {
        windows_security::replace_file_atomic_win32(tmp, dst)
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp, dst)
            .with_context(|| format!("failed to atomically replace {}", dst.display()))
    }
}

fn reject_if_symlink(path: &Path) -> Result<()> {
    reject_if_reparse_point(path)
}

/// Generates an unpredictable per-write sibling temp path (never predictable `*.tmp` or PID-only).
pub fn generate_hardened_temp_path(target: &Path) -> PathBuf {
    let seq = ATOMIC_TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u32(std::process::id());
    h1.write_u64(seq);
    h1.write_u64(nanos);
    let token_hi = h1.finish();
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(token_hi ^ 0x9E37_79B9_7F4A_7C15);
    h2.write_u64(seq.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    let token_lo = h2.finish();

    let stem = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("vela");
    let file_name = format!(".{stem}.{token_hi:016x}{token_lo:016x}.tmp");
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

/// Writes `bytes` atomically to `path` using an unpredictable, exclusively created (`create_new`)
/// sibling temp file (refusing symlinks/reparse points) followed by an atomic replace.
pub fn write_file_atomic_hardened(path: &Path, bytes: &[u8]) -> Result<()> {
    write_file_atomic_hardened_with_sddl(path, bytes, None)
}

/// Like [`write_file_atomic_hardened`], optionally applying a protected Windows DACL (`sddl`)
/// directly to the exclusive temp file BEFORE atomic replace so no exposure window exists.
pub fn write_file_atomic_hardened_with_sddl(
    path: &Path,
    bytes: &[u8],
    sddl: Option<&str>,
) -> Result<()> {
    reject_if_symlink(path)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        reject_if_symlink(parent)?;
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent directory {}", parent.display()))?;
        reject_if_symlink(parent)?;
    }

    let mut created: Option<(fs::File, PathBuf)> = None;
    for _ in 0..16 {
        let candidate = generate_hardened_temp_path(path);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                created = Some((file, candidate));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to create exclusive temp file {}",
                        candidate.display()
                    )
                });
            }
        }
    }

    let (mut file, tmp_path) =
        created.context("failed to allocate unique temp file after 16 attempts")?;

    let write_res = (|| -> Result<()> {
        file.write_all(bytes)
            .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to flush temp file {}", tmp_path.display()))?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Some(sddl_str) = sddl
        && let Err(err) = harden_path_dacl(&tmp_path, sddl_str)
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    #[cfg(windows)]
    let replace_res = windows_security::replace_file_atomic_win32(&tmp_path, path);
    #[cfg(not(windows))]
    let replace_res = fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to atomically replace {}", path.display()));

    if let Err(err) = replace_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Returns `%APPDATA%\Vela\config.json` on Windows.
pub fn default_config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

/// Returns `%ProgramData%\Vela\config.json` (privileged `LocalSystem` base config).
pub fn system_service_config_path() -> PathBuf {
    program_data_dir().join("config.json")
}

/// Returns the interactive logged-in user's `config.json` path via `WTSQueryUserToken` +
/// `SHGetKnownFolderPath(FOLDERID_RoamingAppData)` without reading untrusted process env vars.
pub fn active_interactive_user_config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_security::resolve_interactive_roaming_appdata()
            .map(|roaming| roaming.join("Vela").join("config.json"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Resolves the active interactive user's `config.json` path.
///
/// When running as `LocalSystem` (`VelaHostService --session-agent`), queries the logged-in
/// interactive user's real `FOLDERID_RoamingAppData` via `WTSQueryUserToken` +
/// `SHGetKnownFolderPath` instead of trusting process environment variables or Session 0's
/// `systemprofile`.
pub fn active_user_config_path() -> PathBuf {
    #[cfg(windows)]
    {
        if crate::service::is_running_as_system() {
            if let Some(path) = active_interactive_user_config_path() {
                return path;
            }
            return system_service_config_path();
        }
    }
    default_config_path()
}

/// Returns the disk path used to persist pre-session virtual display recovery snapshots.
pub fn vdd_recovery_snapshot_path(is_system: bool) -> PathBuf {
    if is_system {
        program_data_dir().join("vdd-recovery-snapshot.json")
    } else {
        app_data_dir().join("vdd-recovery-snapshot.json")
    }
}

/// Returns the disk path used to persist write-before-mutate `DisplayLease` records.
pub fn vdd_display_lease_path(is_system: bool) -> PathBuf {
    if is_system {
        program_data_dir().join("vdd-display-lease.json")
    } else {
        app_data_dir().join("vdd-display-lease.json")
    }
}

/// Returns `%ProgramData%\Vela` on Windows (resolved strictly via `SHGetKnownFolderPath(FOLDERID_ProgramData)`
/// so environment variable spoofing cannot redirect privileged state/certs), falling back to
/// [`app_data_dir()`] on non-Windows.
pub fn program_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        resolve_windows_program_data_dir(windows_security::resolve_program_data_known_folder())
    }
    #[cfg(not(windows))]
    {
        app_data_dir()
    }
}

/// Returns `%APPDATA%\Vela\certs` for persistent host TLS identity storage (user mode).
pub fn default_cert_dir() -> PathBuf {
    app_data_dir().join("certs")
}

/// Returns `%ProgramData%\Vela\certs` when running as `LocalSystem` (`is_system == true`) so
/// `VelaHostService` persists its TLS certificate & P2P identity outside `systemprofile`, and
/// [`default_cert_dir()`] otherwise.
pub fn active_cert_dir(is_system: bool) -> PathBuf {
    if is_system {
        program_data_dir().join("certs")
    } else {
        default_cert_dir()
    }
}

/// Returns `%ProgramData%\Vela\service-state.json` on Windows (or `app_data_dir()/service-state.json`
/// on non-Windows) where the `SYSTEM` session agent publishes live pairing & connection metadata
/// for the interactive desktop GUI companion viewer.
pub fn service_state_path() -> PathBuf {
    program_data_dir().join("service-state.json")
}

/// Returns `%ProgramData%\Vela\service-instance.json` written by the `VelaHostService` supervisor
/// so interactive companions can verify that the heartbeat's agent belongs to the live service instance.
pub fn service_instance_marker_path() -> PathBuf {
    program_data_dir().join("service-instance.json")
}

/// The original service-state schema did not identify the distribution.
pub const SERVICE_EDITION: &str = "oss";

fn legacy_service_edition() -> String {
    "oss".to_string()
}

/// Non-secret supervisor marker identifying the currently running `VelaHostService` instance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInstanceMarker {
    #[serde(default = "legacy_service_edition")]
    pub edition: String,
    pub service_instance_id: String,
    pub service_version: String,
    pub service_build: String,
    pub service_pid: u32,
    #[serde(default)]
    pub active_session_id: Option<u32>,
    #[serde(default)]
    pub agent_pid: Option<u32>,
    #[serde(default)]
    pub supports_silent_update: bool,
    pub updated_unix_ms: u64,
}

/// Outcome of reading `service-state.json` without discarding parse-error vs missing distinction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceStateReadResult {
    Missing,
    ParseError,
    Loaded(Box<ServiceRuntimeState>),
}

/// Live runtime state published by `VelaHostService --session-agent` for the desktop GUI companion viewer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRuntimeState {
    #[serde(default = "legacy_service_edition")]
    pub edition: String,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub app_build: String,
    #[serde(default)]
    pub service_version: String,
    #[serde(default)]
    pub service_build: String,
    #[serde(default)]
    pub session_id: Option<u32>,
    #[serde(default)]
    pub service_instance_id: String,
    #[serde(default)]
    pub agent_instance_id: String,
    #[serde(default)]
    pub agent_pid: Option<u32>,
    #[serde(default)]
    pub listener_bound: Option<bool>,
    #[serde(default)]
    pub listener_port: Option<u16>,
    #[serde(default)]
    pub accept_loop_alive: Option<bool>,
    #[serde(default)]
    pub usb_bridge_port: Option<u16>,
    #[serde(default)]
    pub transport_kind: Option<String>,
    #[serde(default)]
    pub hello_completed: Option<bool>,
    #[serde(default)]
    pub protocol_data_seen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_permille: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_send_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_height: Option<u16>,
    pub host_name: String,
    pub lan_ip: String,
    pub tailscale_ip: String,
    pub port: u16,
    pub fingerprint: String,
    pub p2p_endpoint_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_token: Option<String>,
    #[serde(default)]
    pub authorized_peer_count: usize,
    pub vdd_driver: String,
    pub connected: bool,
    pub client_name: String,
    pub rtt_ms: u32,
    pub bitrate_kbps: u32,
    /// Seconds the interactive desktop host has had zero remote session AND zero local HID input
    /// (`Some(0)` while connected). Omitted from `same_visible_state` to avoid 5s UI redraw churn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_idle_secs: Option<u64>,
    pub updated_unix_ms: u64,
}

impl ServiceRuntimeState {
    /// Returns `true` when `updated_unix_ms` is non-zero, not in the future, and within `max_age_ms`.
    pub fn is_fresh_at(&self, now_unix_ms: u64, max_age_ms: u64) -> bool {
        self.updated_unix_ms > 0
            && self.updated_unix_ms <= now_unix_ms
            && (now_unix_ms - self.updated_unix_ms) <= max_age_ms
    }

    /// Compares all UI-visible and health-relevant fields while ignoring heartbeat timestamp refreshes.
    pub fn same_visible_state(&self, other: &Self) -> bool {
        self.edition == other.edition
            && self.schema_version == other.schema_version
            && self.app_version == other.app_version
            && self.app_build == other.app_build
            && self.service_version == other.service_version
            && self.service_build == other.service_build
            && self.session_id == other.session_id
            && self.service_instance_id == other.service_instance_id
            && self.agent_instance_id == other.agent_instance_id
            && self.agent_pid == other.agent_pid
            && self.listener_bound == other.listener_bound
            && self.listener_port == other.listener_port
            && self.accept_loop_alive == other.accept_loop_alive
            && self.usb_bridge_port == other.usb_bridge_port
            && self.transport_kind == other.transport_kind
            && self.hello_completed == other.hello_completed
            && self.protocol_data_seen == other.protocol_data_seen
            && self.host_name == other.host_name
            && self.lan_ip == other.lan_ip
            && self.tailscale_ip == other.tailscale_ip
            && self.port == other.port
            && self.fingerprint == other.fingerprint
            && self.p2p_endpoint_id == other.p2p_endpoint_id
            && self.pairing_token == other.pairing_token
            && self.authorized_peer_count == other.authorized_peer_count
            && self.vdd_driver == other.vdd_driver
            && self.connected == other.connected
            && self.client_name == other.client_name
            && self.rtt_ms == other.rtt_ms
            && self.bitrate_kbps == other.bitrate_kbps
            && self.path_kind == other.path_kind
            && self.transport_mode == other.transport_mode
            && self.loss_permille == other.loss_permille
            && self.actual_send_kbps == other.actual_send_kbps
            && self.adaptation_reason == other.adaptation_reason
            && self.encode_width == other.encode_width
            && self.encode_height == other.encode_height
    }
}

/// Returns the current wall-clock timestamp in Unix milliseconds.
pub fn current_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Atomically writes `state` (unpredictable exclusive temp file + atomic replace) to `path`.
pub fn write_service_state_to(path: &Path, state: &ServiceRuntimeState) -> Result<()> {
    let json =
        serde_json::to_string_pretty(state).context("failed to serialize ServiceRuntimeState")?;
    write_file_atomic_hardened(path, format!("{json}\n").as_bytes())
        .with_context(|| format!("failed to write service state to {}", path.display()))
}

/// Atomically writes `state` to [`service_state_path()`], ensuring `%ProgramData%\Vela` has
/// protected DACLs and restricting `service-state.json` itself to `SYSTEM`, `Administrators`,
/// and (when logged in) the active interactive user SID — never `BU` (Built-in Users).
pub fn write_service_state(state: &ServiceRuntimeState) -> Result<()> {
    #[cfg(windows)]
    if crate::service::is_running_as_system() {
        let _ = ensure_program_data_hardened();
        let reader_sid = windows_security::effective_service_state_reader_sid();
        let sddl = service_state_sddl(reader_sid.as_deref());
        let json = serde_json::to_string_pretty(state)
            .context("failed to serialize ServiceRuntimeState")?;
        let path = service_state_path();
        return write_file_atomic_hardened_with_sddl(
            &path,
            format!("{json}\n").as_bytes(),
            Some(&sddl),
        )
        .with_context(|| format!("failed to write service state to {}", path.display()));
    }
    write_service_state_to(&service_state_path(), state)
}

/// The supervisor runs in Session 0. Only the agent's own session can authorize
/// a reader, even when another console or disconnected session has a valid token.
#[cfg(any(windows, test))]
fn resolve_marker_reader_sid(
    target: Option<u32>,
    enumerate: impl FnOnce() -> Vec<crate::service::WtsSessionCandidate>,
    query_sid: impl Fn(u32) -> Option<String>,
) -> Option<String> {
    use crate::service::INVALID_SESSION_ID;
    if let Some(id) = target {
        return match id {
            0 | INVALID_SESSION_ID => None,
            _ => query_sid(id),
        };
    }
    // Before the agent has been selected, only an unambiguous active user may read.
    let active: Vec<_> = enumerate()
        .into_iter()
        .filter(|s| s.is_active && s.session_id != 0 && s.session_id != INVALID_SESSION_ID)
        .filter_map(|s| query_sid(s.session_id))
        .collect();
    resolve_service_state_reader_sid(None, &active)
}

#[cfg(windows)]
pub(crate) fn service_instance_reader_sid(target: Option<u32>) -> Option<String> {
    resolve_marker_reader_sid(
        target,
        crate::service::enumerate_wts_sessions,
        windows_security::sid_string_for_session_win32,
    )
}

/// Atomically publishes the marker and returns the SID granted read access on success.
pub fn write_service_instance_marker(
    marker: &ServiceInstanceMarker,
    session_id: Option<u32>,
) -> Result<Option<String>> {
    ensure!(
        session_id == marker.active_session_id,
        "marker session mismatch"
    );
    #[cfg(windows)]
    let reader_sid = if crate::service::is_running_as_system() {
        ensure_program_data_hardened()?;
        service_instance_reader_sid(session_id)
    } else {
        None
    };
    #[cfg(not(windows))]
    let reader_sid: Option<String> = None;
    let path = service_instance_marker_path();
    let json = serde_json::to_string_pretty(marker)
        .context("failed to serialize ServiceInstanceMarker")?;
    let sddl = service_state_sddl(reader_sid.as_deref());
    write_file_atomic_hardened_with_sddl(&path, format!("{json}\n").as_bytes(), Some(&sddl))
        .with_context(|| {
            format!(
                "failed to write service instance marker to {}",
                path.display()
            )
        })?;
    Ok(reader_sid)
}

fn strip_utf8_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{FEFF}').unwrap_or(raw)
}

/// Reads [`ServiceInstanceMarker`] from `path`.
pub fn read_service_instance_marker_from(path: &Path) -> Option<ServiceInstanceMarker> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(strip_utf8_bom(&raw)).ok()
}

/// Reads [`ServiceInstanceMarker`] from [`service_instance_marker_path()`].
pub fn read_service_instance_marker() -> Option<ServiceInstanceMarker> {
    read_service_instance_marker_from(&service_instance_marker_path())
}

/// Removes [`service_instance_marker_path()`] best-effort on clean service shutdown.
pub fn remove_service_instance_marker() {
    let _ = fs::remove_file(service_instance_marker_path());
}

/// Reads raw [`ServiceRuntimeState`] from `path`, distinguishing missing vs parse error.
pub fn read_service_state_raw_from(path: &Path) -> ServiceStateReadResult {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ServiceStateReadResult::Missing;
        }
        Err(_) => return ServiceStateReadResult::ParseError,
    };
    match serde_json::from_str::<ServiceRuntimeState>(strip_utf8_bom(&raw)) {
        Ok(state) => ServiceStateReadResult::Loaded(Box::new(state)),
        Err(_) => ServiceStateReadResult::ParseError,
    }
}

/// Reads raw [`ServiceRuntimeState`] from [`service_state_path()`].
pub fn read_service_state_raw() -> ServiceStateReadResult {
    read_service_state_raw_from(&service_state_path())
}

/// Reads [`ServiceRuntimeState`] from `path`, returning `Some` only when the file parses cleanly
/// and its `updated_unix_ms` timestamp is non-zero, not in the future, and within `max_age_ms`.
pub fn read_fresh_service_state_from(path: &Path, max_age_ms: u64) -> Option<ServiceRuntimeState> {
    match read_service_state_raw_from(path) {
        ServiceStateReadResult::Loaded(state)
            if state.is_fresh_at(current_unix_ms(), max_age_ms) =>
        {
            Some(*state)
        }
        _ => None,
    }
}

/// Reads [`ServiceRuntimeState`] from [`service_state_path()`] if fresh within `max_age_ms`.
pub fn read_fresh_service_state(max_age_ms: u64) -> Option<ServiceRuntimeState> {
    read_fresh_service_state_from(&service_state_path(), max_age_ms)
}

/// Removes the service state file at `path` if it exists (best-effort cleanup on agent shutdown).
pub fn remove_service_state_at(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Removes [`service_state_path()`] if it exists (best-effort cleanup on agent shutdown).
pub fn remove_service_state() {
    remove_service_state_at(&service_state_path());
}

/// Returns the default incoming file-transfer directory (`Downloads\Vela`).
///
/// On Windows:
/// - In `LocalSystem` service mode, resolves the active interactive user's real `FOLDERID_Downloads`
///   via `WTSQueryUserToken` + `SHGetKnownFolderPath` (never silently writing to `systemprofile`).
/// - In normal user mode, queries `SHGetKnownFolderPath(FOLDERID_Downloads)` so relocated Downloads
///   folders are respected automatically.
pub fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if crate::service::is_running_as_system() {
            if let Some(downloads) = windows_security::resolve_interactive_downloads_dir() {
                return downloads.join("Vela");
            }
            return program_data_dir().join("Downloads");
        }
        if let Some(downloads) = windows_security::resolve_current_user_downloads_dir() {
            return downloads.join("Vela");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile).join("Downloads").join("Vela");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join("Downloads").join("Vela");
        }
    }
    app_data_dir().join("Downloads")
}

#[cfg(windows)]
mod windows_security {
    use super::{HardenedOwnerSid, evaluate_program_data_dir_trust, preferred_hardened_owner_sid};
    use anyhow::{Context, Result, ensure};
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE, HLOCAL, LUID, LocalFree,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, AdjustTokenPrivileges, CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid,
        GetSecurityDescriptorDacl, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME, SE_TAKE_OWNERSHIP_NAME, SECURITY_MAX_SID_SIZE,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        GetFileAttributesW, GetFileInformationByHandle, INVALID_FILE_ATTRIBUTES,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSDisconnected,
        WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData,
        FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    use windows::core::{BOOL, GUID, HRESULT, PCWSTR, PWSTR};

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalFreeGuard(HLOCAL);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                unsafe {
                    let _ = LocalFree(Some(self.0));
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn reject_reparse_point_win32(path: &Path) -> Result<()> {
        let path_w = to_wide_null(&path.to_string_lossy());
        let attrs = unsafe { GetFileAttributesW(PCWSTR::from_raw(path_w.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            anyhow::bail!(
                "refusing to operate on Windows reparse point / junction {}",
                path.display()
            );
        }
        Ok(())
    }

    pub fn verify_open_file_not_reparse_win32(file: &std::fs::File, path: &Path) -> Result<()> {
        let handle = HANDLE(file.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(handle, &mut info) }
            .with_context(|| format!("GetFileInformationByHandle failed for {}", path.display()))?;
        ensure!(
            (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0,
            "opened handle {} is a reparse point / symlink",
            path.display()
        );
        ensure!(
            (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0,
            "opened handle {} is a directory",
            path.display()
        );
        Ok(())
    }

    fn enable_process_privilege_win32(priv_name: PCWSTR) {
        let mut token = HANDLE::default();
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
        }
        .is_err()
        {
            return;
        }
        let _guard = HandleGuard(token);
        let mut luid = LUID::default();
        if unsafe { LookupPrivilegeValueW(PCWSTR::null(), priv_name, &mut luid) }.is_err() {
            return;
        }
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        unsafe {
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
    }

    fn create_well_known_sid_buf(
        kind: HardenedOwnerSid,
    ) -> Result<[u8; SECURITY_MAX_SID_SIZE as usize]> {
        let mut buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut len = buf.len() as u32;
        let wk = match kind {
            HardenedOwnerSid::LocalSystem => WinLocalSystemSid,
            HardenedOwnerSid::BuiltinAdministrators => WinBuiltinAdministratorsSid,
        };
        unsafe {
            CreateWellKnownSid(
                wk,
                None,
                Some(PSID(buf.as_mut_ptr() as *mut c_void)),
                &mut len,
            )
        }
        .context("CreateWellKnownSid failed")?;
        Ok(buf)
    }

    pub fn is_path_owned_by_system_or_admin_win32(path: &Path) -> Result<bool> {
        let path_w = to_wide_null(&path.to_string_lossy());
        let mut owner_sid = PSID::default();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let rc = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR::from_raw(path_w.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner_sid),
                None,
                None,
                None,
                &mut sd,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                rc.0,
            )))
            .with_context(|| format!("GetNamedSecurityInfoW failed for {}", path.display()));
        }
        let _sd_guard = LocalFreeGuard(HLOCAL(sd.0));
        if owner_sid.0.is_null() {
            return Ok(false);
        }
        let mut sys_buf = create_well_known_sid_buf(HardenedOwnerSid::LocalSystem)?;
        let mut ba_buf = create_well_known_sid_buf(HardenedOwnerSid::BuiltinAdministrators)?;
        let is_sys =
            unsafe { EqualSid(owner_sid, PSID(sys_buf.as_mut_ptr() as *mut c_void)) }.is_ok();
        let is_ba =
            unsafe { EqualSid(owner_sid, PSID(ba_buf.as_mut_ptr() as *mut c_void)) }.is_ok();
        Ok(is_sys || is_ba)
    }

    pub fn verify_program_data_dir_before_trust(dir: &Path) -> Result<()> {
        let path_w = to_wide_null(&dir.to_string_lossy());
        let attrs = unsafe { GetFileAttributesW(PCWSTR::from_raw(path_w.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Ok(());
        }
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
        if is_reparse {
            return evaluate_program_data_dir_trust(true, true, false, None);
        }
        ensure!(
            (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0,
            "refusing to trust non-directory ProgramData path {}",
            dir.display()
        );
        let owner_trusted = is_path_owned_by_system_or_admin_win32(dir).unwrap_or(false);
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                // Fail closed: an unreadable directory (e.g. attacker deny-read DACL) must NEVER
                // be treated as empty!
                return evaluate_program_data_dir_trust(true, false, owner_trusted, None);
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            let entry = entry
                .with_context(|| format!("failed reading ProgramData dir {}", dir.display()))?;
            let child_path = entry.path();
            let child_w = to_wide_null(&child_path.to_string_lossy());
            let c_attrs = unsafe { GetFileAttributesW(PCWSTR::from_raw(child_w.as_ptr())) };
            let c_reparse = c_attrs != INVALID_FILE_ATTRIBUTES
                && (c_attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
            let c_trusted = if c_reparse {
                false
            } else {
                is_path_owned_by_system_or_admin_win32(&child_path).unwrap_or(false)
            };
            children.push((c_reparse, c_trusted));
        }
        evaluate_program_data_dir_trust(true, false, owner_trusted, Some(&children))
    }

    pub fn harden_path_dacl_win32(path: &Path, sddl: &str) -> Result<()> {
        reject_reparse_point_win32(path)?;
        enable_process_privilege_win32(SE_TAKE_OWNERSHIP_NAME);
        enable_process_privilege_win32(SE_RESTORE_NAME);

        let sddl_w = to_wide_null(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR::from_raw(sddl_w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .with_context(|| {
            format!("ConvertStringSecurityDescriptorToSecurityDescriptorW({sddl}) failed")
        })?;
        let _sd_guard = LocalFreeGuard(HLOCAL(sd.0));

        let mut dacl_present = BOOL(0);
        let mut dacl_defaulted = BOOL(0);
        let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl_ptr, &mut dacl_defaulted)
        }
        .context("GetSecurityDescriptorDacl failed")?;
        ensure!(
            dacl_present.as_bool() && !dacl_ptr.is_null(),
            "parsed SDDL '{sddl}' did not yield a valid DACL"
        );

        let owner_kind = preferred_hardened_owner_sid(crate::service::is_running_as_system());
        let mut owner_buf = create_well_known_sid_buf(owner_kind)?;
        let owner_psid = PSID(owner_buf.as_mut_ptr() as *mut c_void);

        let path_w = to_wide_null(&path.to_string_lossy());
        let mut rc = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR::from_raw(path_w.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                Some(owner_psid),
                None,
                Some(dacl_ptr as *const ACL),
                None,
            )
        };
        if rc == ERROR_ACCESS_DENIED {
            // Hostile pre-created directory may deny WRITE_DAC until ownership is taken first.
            let take_rc = unsafe {
                SetNamedSecurityInfoW(
                    PCWSTR::from_raw(path_w.as_ptr()),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    Some(owner_psid),
                    None,
                    None,
                    None,
                )
            };
            if take_rc == ERROR_SUCCESS {
                rc = unsafe {
                    SetNamedSecurityInfoW(
                        PCWSTR::from_raw(path_w.as_ptr()),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        None,
                        None,
                        Some(dacl_ptr as *const ACL),
                        None,
                    )
                };
            } else {
                rc = take_rc;
            }
        }
        if rc != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                rc.0,
            )))
            .with_context(|| format!("SetNamedSecurityInfoW failed for {}", path.display()));
        }
        ensure!(
            is_path_owned_by_system_or_admin_win32(path)?,
            "hardened path {} owner is neither SYSTEM nor Administrators",
            path.display()
        );
        Ok(())
    }

    pub fn resolve_program_data_known_folder() -> Option<PathBuf> {
        resolve_known_folder(&FOLDERID_ProgramData, None)
    }

    pub fn replace_file_atomic_win32(tmp: &Path, dst: &Path) -> Result<()> {
        let tmp_w = to_wide_null(&tmp.to_string_lossy());
        let dst_w = to_wide_null(&dst.to_string_lossy());
        super::retry_transient_atomic_replace(
            super::ATOMIC_REPLACE_MAX_ATTEMPTS,
            || unsafe {
                MoveFileExW(
                    PCWSTR::from_raw(tmp_w.as_ptr()),
                    PCWSTR::from_raw(dst_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            },
            |err| super::is_transient_win32_replace_hresult(err.code().0 as u32),
            |attempt| std::thread::sleep(super::atomic_replace_backoff_delay(attempt)),
        )
        .with_context(|| {
            format!(
                "MoveFileExW atomic replace failed ({} -> {})",
                tmp.display(),
                dst.display()
            )
        })
    }

    fn active_interactive_session_id() -> Option<u32> {
        let mut sid = 0u32;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) }.is_ok()
            && sid != 0
            && sid != 0xFFFF_FFFF
        {
            return Some(sid);
        }
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        (console != 0 && console != 0xFFFF_FFFF).then_some(console)
    }

    fn resolve_known_folder(folder_id: &GUID, token: Option<HANDLE>) -> Option<PathBuf> {
        let pwstr = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, token) }.ok()?;
        let path_str = unsafe { pwstr.to_string() }.ok();
        unsafe {
            CoTaskMemFree(Some(pwstr.0.cast()));
        }
        path_str
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn resolve_interactive_user_folder(folder_id: &GUID) -> Option<PathBuf> {
        let sid = active_interactive_session_id()?;
        let mut user_token = HANDLE::default();
        unsafe { WTSQueryUserToken(sid, &mut user_token) }.ok()?;
        let token_guard = HandleGuard(user_token);
        let path = resolve_known_folder(folder_id, Some(token_guard.0))?;
        (!super::is_systemprofile_path(&path)).then_some(path)
    }

    pub fn resolve_interactive_roaming_appdata() -> Option<PathBuf> {
        resolve_interactive_user_folder(&FOLDERID_RoamingAppData)
    }

    pub fn resolve_interactive_local_appdata() -> Option<PathBuf> {
        resolve_interactive_user_folder(&FOLDERID_LocalAppData)
    }

    pub fn resolve_interactive_profile_dir() -> Option<PathBuf> {
        resolve_interactive_user_folder(&FOLDERID_Profile)
    }

    pub fn resolve_interactive_downloads_dir() -> Option<PathBuf> {
        resolve_interactive_user_folder(&FOLDERID_Downloads)
    }

    pub fn resolve_current_user_downloads_dir() -> Option<PathBuf> {
        resolve_known_folder(&FOLDERID_Downloads, None)
    }

    pub(super) fn sid_string_for_session_win32(session_id: u32) -> Option<String> {
        if session_id == 0 || session_id == 0xFFFF_FFFF {
            return None;
        }
        let mut user_token = HANDLE::default();
        unsafe { WTSQueryUserToken(session_id, &mut user_token) }.ok()?;
        let token_guard = HandleGuard(user_token);

        let mut needed: u32 = 0;
        let _ = unsafe { GetTokenInformation(token_guard.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        unsafe {
            GetTokenInformation(
                token_guard.0,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .ok()?;
        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sid_pwstr = PWSTR::null();
        unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr) }.ok()?;
        let _sid_guard = LocalFreeGuard(HLOCAL(sid_pwstr.0.cast()));
        let sid_str = unsafe { sid_pwstr.to_string() }.ok()?;
        super::is_valid_windows_sid(&sid_str).then_some(sid_str)
    }

    /// Resolves the string SID (`S-1-5-21-...`) of the currently logged-in interactive desktop
    /// session user via `WTSQueryUserToken` + `GetTokenInformation(TokenUser)`.
    pub fn active_interactive_user_sid() -> Option<String> {
        let sid = active_interactive_session_id()?;
        sid_string_for_session_win32(sid)
    }

    fn disconnected_interactive_user_sids() -> Vec<String> {
        let mut sessions_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        let mut sids = Vec::new();
        if unsafe {
            WTSEnumerateSessionsW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                0,
                1,
                &mut sessions_ptr,
                &mut count,
            )
        }
        .is_ok()
        {
            if !sessions_ptr.is_null() && count > 0 {
                let slice = unsafe { std::slice::from_raw_parts(sessions_ptr, count as usize) };
                for entry in slice {
                    if entry.SessionId != 0
                        && entry.SessionId != 0xFFFF_FFFF
                        && entry.State == WTSDisconnected
                        && let Some(sid_str) = sid_string_for_session_win32(entry.SessionId)
                    {
                        sids.push(sid_str);
                    }
                }
            }
            if !sessions_ptr.is_null() {
                unsafe {
                    WTSFreeMemory(sessions_ptr as *mut c_void);
                }
            }
        }
        sids
    }

    /// Resolves the effective user SID allowed to read `service-state.json`,
    /// preserving read ACE `(A;;FR;;;{sid})` for the sole disconnected
    /// interactive user when the active console session is at `PreLogon`.
    pub fn effective_service_state_reader_sid() -> Option<String> {
        let active = active_interactive_user_sid();
        if active.is_some() {
            return active;
        }
        let disconnected = disconnected_interactive_user_sids();
        super::resolve_service_state_reader_sid(None, &disconnected)
    }
}

/// Resolves the active interactive user's `LocalAppData` directory (returns `None` when no
/// interactive user is logged in or on non-Windows hosts).
pub fn resolve_interactive_local_appdata() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_security::resolve_interactive_local_appdata()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Resolves the active interactive user's profile directory (`C:\Users\<User>`) (returns `None`
/// when no interactive user is logged in or on non-Windows hosts).
pub fn resolve_interactive_profile_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_security::resolve_interactive_profile_dir()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Queries whether Vela Host is currently registered to launch at Windows sign-in
/// (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela`).
///
/// Returns `Some(true)` if the registry entry exists, `Some(false)` if absent, or `None` when
/// running on non-Windows or if the registry cannot be queried.
pub fn query_launch_at_login() -> Option<bool> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
        use windows::core::{PCWSTR, w};

        const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let mut byte_len: u32 = 0;
        let q_status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                w!("Vela"),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut byte_len),
            )
        };
        if q_status == ERROR_SUCCESS {
            Some(byte_len > 2)
        } else if q_status == ERROR_FILE_NOT_FOUND {
            Some(false)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Enables or disables launching Vela Host at Windows sign-in
/// (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela`).
pub fn set_launch_at_login(enabled: bool) -> Result<()> {
    #[cfg(windows)]
    {
        if enabled {
            let exe = std::env::current_exe().context("failed to resolve current executable")?;
            set_launch_at_login_exe(&exe)
        } else {
            delete_launch_at_login_value()
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// Extracts the normalized executable path from a Windows `HKCU\...\Run` command line
/// (e.g. `"C:\Users\Alice\AppData\Local\Programs\Vela\vela-win.exe" --background`).
pub fn extract_run_command_exe_path(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"').map(|(exe, _)| exe).unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    let clean = raw_exe.trim();
    (!clean.is_empty()).then(|| clean.replace('/', "\\").to_ascii_lowercase())
}

/// Returns `true` when `existing_cmd` in `HKCU\...\Run\Vela` currently launches `old_exe`.
pub fn should_repoint_hkcu_run_value(existing_cmd: &str, old_exe: &Path) -> bool {
    let Some(existing_norm) = extract_run_command_exe_path(existing_cmd) else {
        return false;
    };
    let old_norm = old_exe
        .to_string_lossy()
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_ascii_lowercase();
    !old_norm.is_empty() && existing_norm == old_norm
}

/// Updates `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela` to `new_exe` ONLY when the
/// existing startup entry currently points to `old_exe`. Returns `Ok(true)` if updated.
pub fn repoint_hkcu_run_if_pointing_to(old_exe: &Path, new_exe: &Path) -> Result<bool> {
    #[cfg(windows)]
    {
        let Some(existing_cmd) = query_launch_at_login_command() else {
            return Ok(false);
        };
        if !should_repoint_hkcu_run_value(&existing_cmd, old_exe) {
            return Ok(false);
        }
        set_launch_at_login_exe(new_exe)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = (old_exe, new_exe);
        Ok(false)
    }
}

#[cfg(windows)]
fn query_launch_at_login_command() -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{PCWSTR, w};

    const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut byte_len: u32 = 0;
    let q_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            w!("Vela"),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if q_status != ERROR_SUCCESS || byte_len < 2 {
        return None;
    }
    let word_len = (byte_len as usize).div_ceil(2);
    let mut wide = vec![0u16; word_len];
    let mut out_bytes = (word_len * 2) as u32;
    let read_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            w!("Vela"),
            RRF_RT_REG_SZ,
            None,
            Some(wide.as_mut_ptr().cast()),
            Some(&mut out_bytes),
        )
    };
    if read_status != ERROR_SUCCESS {
        return None;
    }
    let nul = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    Some(String::from_utf16_lossy(&wide[..nul]))
}

#[cfg(windows)]
fn set_launch_at_login_exe(exe: &Path) -> Result<()> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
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

    const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let command = format!("\"{}\" --background", exe.display());
    let bytes: Vec<u8> = command
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
            status.0,
        )))
        .context("RegCreateKeyExW failed for HKCU Run key");
    }
    let _guard = RegKeyGuard(hkey);

    let set_status = unsafe { RegSetValueExW(hkey, w!("Vela"), None, REG_SZ, Some(&bytes)) };
    if set_status != ERROR_SUCCESS {
        return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
            set_status.0,
        )))
        .context("RegSetValueExW failed for Vela launch-at-login value");
    }
    Ok(())
}

#[cfg(windows)]
fn delete_launch_at_login_value() -> Result<()> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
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

    const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if status != ERROR_SUCCESS {
        return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
            status.0,
        )))
        .context("RegOpenKeyExW failed for HKCU Run key");
    }
    let _guard = RegKeyGuard(hkey);

    let del_status = unsafe { RegDeleteValueW(hkey, w!("Vela")) };
    if del_status != ERROR_SUCCESS && del_status != ERROR_FILE_NOT_FOUND {
        return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
            del_status.0,
        )))
        .context("RegDeleteValueW failed for Vela launch-at-login value");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("vela-win-config-{tag}-{nanos}"))
            .join("config.json")
    }

    #[test]
    fn user_edit_keeps_previous_settings_on_disk_and_login_failures_then_retries() {
        let path = temp_config_path("save-edit");
        let mut current = HostConfig::default();
        current.save_to(&path).unwrap();
        let previous = current.clone();
        let edit = HostConfig {
            port: 48123,
            launch_at_login: true,
            custom_relay_url: "https://relay.example/".into(),
            ..previous.clone()
        };

        // The file is deliberately used as a directory, forcing a real atomic write failure.
        let login = std::cell::Cell::new(false);
        let apply_login = |enabled| Ok(login.replace(enabled));
        assert!(
            current
                .save_user_edit_to(edit.clone(), &path.join("bad"), apply_login)
                .is_err()
        );
        assert_eq!(current, previous);
        assert!(!login.get());
        assert_eq!(HostConfig::load_from(&path).unwrap(), previous);

        // Another program enabled startup since our snapshot. A file failure
        // must not undo a registry entry that this save never had to change.
        login.set(true);
        assert!(
            current
                .save_user_edit_to(edit.clone(), &path.join("bad"), apply_login)
                .is_err()
        );
        assert!(login.get());
        login.set(false);

        assert!(
            current
                .save_user_edit_to(edit.clone(), &path, |_| anyhow::bail!("HKCU denied"))
                .is_err()
        );
        assert_eq!(current, previous);
        assert_eq!(HostConfig::load_from(&path).unwrap(), previous);

        current.save_user_edit_to(edit, &path, apply_login).unwrap();
        assert!(login.get());
        assert_eq!(current.port, 48123);
        assert_eq!(current.custom_relay_url, "https://relay.example");
        assert_eq!(HostConfig::load_from(&path).unwrap(), current);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn user_edit_rejects_invalid_input_without_replacing_existing_settings() {
        let path = temp_config_path("invalid-edit");
        let mut current = HostConfig::default();
        current.save_to(&path).unwrap();
        for edit in [
            HostConfig {
                port: 80,
                ..current.clone()
            },
            HostConfig {
                custom_relay_url: "http://insecure.example".into(),
                ..current.clone()
            },
        ] {
            assert!(
                current
                    .save_user_edit_to(edit, &path, |_| Ok(false))
                    .is_err()
            );
            assert_eq!(current, HostConfig::default());
            assert_eq!(HostConfig::load_from(&path).unwrap(), current);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn config_roundtrip_and_normalization() {
        let path = temp_config_path("roundtrip");
        let cfg = HostConfig {
            port: 48000,
            launch_at_login: true,
            clipboard_sync: false,
            p2p_enabled: true,
            custom_relay_url: "  https://relay.vela.example/  ".to_string(),
            prefer_virtual_display: false,
            auto_detach_virtual_display: true,
            virtual_display_as_primary: true,
            auto_update: false,
            update_channel: UpdateChannel::Prerelease,
            audio_enabled: false,
            language: "en-US".to_string(),
        };
        cfg.save_to(&path).unwrap();

        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded.port, 48000);
        assert!(loaded.launch_at_login);
        assert!(!loaded.clipboard_sync);
        assert!(loaded.p2p_enabled);
        assert_eq!(loaded.custom_relay_url, "https://relay.vela.example");
        assert!(!loaded.prefer_virtual_display);
        assert!(loaded.virtual_display_as_primary);
        assert!(!loaded.auto_update);
        assert_eq!(loaded.update_channel, UpdateChannel::Prerelease);
        assert!(!loaded.audio_enabled);
        assert_eq!(loaded.language, "en");

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn config_partial_json_and_unsafe_values_fallback_cleanly() {
        let path = temp_config_path("partial");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"port":0,"custom_relay_url":"http://insecure.local","update_channel":"stable"}"#,
        )
        .unwrap();

        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded.port, DEFAULT_PORT);
        assert_eq!(loaded.custom_relay_url, "");
        assert!(loaded.clipboard_sync);
        assert!(loaded.prefer_virtual_display);
        assert_eq!(loaded.update_channel, UpdateChannel::Stable);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_config_returns_defaults() {
        let path = temp_config_path("missing");
        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded, HostConfig::default());
    }

    #[test]
    fn service_edition_legacy_and_explicit_round_trip() {
        for (is_marker, mut json) in [
            (
                true,
                serde_json::to_value(ServiceInstanceMarker::default()).unwrap(),
            ),
            (
                false,
                serde_json::to_value(ServiceRuntimeState::default()).unwrap(),
            ),
        ] {
            json.as_object_mut().unwrap().remove("edition");
            for expected in ["oss", "alternate"] {
                if expected != "oss" {
                    json["edition"] = expected.into();
                }
                let encoded = if is_marker {
                    serde_json::to_value(
                        serde_json::from_value::<ServiceInstanceMarker>(json.clone()).unwrap(),
                    )
                    .unwrap()
                } else {
                    serde_json::to_value(
                        serde_json::from_value::<ServiceRuntimeState>(json.clone()).unwrap(),
                    )
                    .unwrap()
                };
                assert_eq!(encoded["edition"], expected);
            }
        }
    }

    #[test]
    fn service_runtime_state_json_roundtrip_and_freshness_check() {
        let dir = temp_config_path("service-state")
            .parent()
            .unwrap()
            .to_path_buf();
        let state_path = dir.join("service-state.json");
        assert!(read_fresh_service_state_from(&state_path, 15_000).is_none());

        let now = current_unix_ms();
        let fresh = ServiceRuntimeState {
            edition: SERVICE_EDITION.into(),
            schema_version: crate::health::SERVICE_STATE_SCHEMA_VERSION,
            app_version: "0.8.0".into(),
            app_build: "38".into(),
            service_version: "0.8.0".into(),
            service_build: "38".into(),
            session_id: Some(1),
            service_instance_id: "svc-1-100".into(),
            agent_instance_id: "agent-1-2-101".into(),
            agent_pid: Some(2),
            listener_bound: Some(true),
            listener_port: Some(DEFAULT_PORT),
            accept_loop_alive: Some(true),
            usb_bridge_port: Some(47891),
            transport_kind: Some("usb_bridge".into()),
            hello_completed: Some(true),
            protocol_data_seen: Some(true),
            path_kind: Some("usb_bridge".into()),
            transport_mode: Some("stream_per_frame".into()),
            loss_permille: Some(0),
            actual_send_kbps: Some(24_500),
            adaptation_reason: Some("healthy".into()),
            encode_width: Some(2560),
            encode_height: Some(1600),
            host_name: "DESKTOP-VELA".to_string(),
            lan_ip: "192.168.1.42".to_string(),
            tailscale_ip: "100.64.0.10".to_string(),
            port: DEFAULT_PORT,
            fingerprint: "ab".repeat(32),
            p2p_endpoint_id: "node1234567890".to_string(),
            pairing_token: Some("pair-tok-42".to_string()),
            authorized_peer_count: 1,
            vdd_driver: "SudoVDA".to_string(),
            connected: true,
            client_name: "Pixel Tablet".to_string(),
            rtt_ms: 4,
            bitrate_kbps: 28_000,
            host_idle_secs: Some(0),
            updated_unix_ms: now,
        };
        write_service_state_to(&state_path, &fresh).unwrap();

        let loaded = read_fresh_service_state_from(&state_path, 15_000).expect("fresh state");
        assert_eq!(loaded, fresh);
        assert!(loaded.same_visible_state(&ServiceRuntimeState {
            updated_unix_ms: now + 5_000,
            ..fresh.clone()
        }));
        assert!(!loaded.same_visible_state(&ServiceRuntimeState {
            connected: false,
            ..fresh.clone()
        }));
        assert!(!loaded.same_visible_state(&ServiceRuntimeState {
            pairing_token: Some("pair-tok-99".to_string()),
            ..fresh.clone()
        }));

        // Stale state beyond max_age_ms must be rejected.
        let stale = ServiceRuntimeState {
            updated_unix_ms: now.saturating_sub(30_000),
            ..fresh.clone()
        };
        write_service_state_to(&state_path, &stale).unwrap();
        assert!(read_fresh_service_state_from(&state_path, 15_000).is_none());
        assert!(read_fresh_service_state_from(&state_path, 60_000).is_some());

        // Zero timestamp is never considered fresh.
        let zero_ts = ServiceRuntimeState {
            updated_unix_ms: 0,
            ..fresh.clone()
        };
        write_service_state_to(&state_path, &zero_ts).unwrap();
        assert!(read_fresh_service_state_from(&state_path, 60_000).is_none());

        // Future timestamp is strictly rejected.
        let future_ts = ServiceRuntimeState {
            updated_unix_ms: now + 5_000,
            ..fresh
        };
        write_service_state_to(&state_path, &future_ts).unwrap();
        assert!(read_fresh_service_state_from(&state_path, 60_000).is_none());

        // Legacy JSON missing new health fields parses as schema_version=0 for UpgradeRequired classification.
        fs::write(
            &state_path,
            format!(
                r#"{{"host_name":"OLD","lan_ip":"","tailscale_ip":"","port":47890,"fingerprint":"ab","p2p_endpoint_id":"","vdd_driver":"","connected":false,"client_name":"","rtt_ms":0,"bitrate_kbps":0,"updated_unix_ms":{now}}}"#
            ),
        )
        .unwrap();
        match read_service_state_raw_from(&state_path) {
            ServiceStateReadResult::Loaded(s) => {
                assert_eq!(s.schema_version, 0);
                assert!(s.app_version.is_empty());
                assert!(s.service_version.is_empty());
                assert!(s.listener_bound.is_none());
                assert!(s.path_kind.is_none());
                assert!(s.transport_mode.is_none());
                assert!(s.loss_permille.is_none());
                assert!(s.actual_send_kbps.is_none());
                assert!(s.adaptation_reason.is_none());
                assert!(s.encode_width.is_none());
                assert!(s.encode_height.is_none());
            }
            other => panic!("expected legacy JSON Loaded, got {other:?}"),
        }

        // Corrupt JSON reports ParseError (distinct from Missing).
        fs::write(&state_path, "{not-valid-json").unwrap();
        assert_eq!(
            read_service_state_raw_from(&state_path),
            ServiceStateReadResult::ParseError
        );

        remove_service_state_at(&state_path);
        assert!(!state_path.exists());
        assert_eq!(
            read_service_state_raw_from(&state_path),
            ServiceStateReadResult::Missing
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_utf8_bom_in_config_marker_and_service_state_files() {
        let dir = std::env::temp_dir().join(format!(
            "vela-utf8-bom-test-{}-{}",
            current_unix_ms(),
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cfg_path = dir.join("config.json");
        fs::write(&cfg_path, "\u{FEFF}{\"update_channel\":\"prerelease\"}").unwrap();
        let cfg = HostConfig::load_from(&cfg_path).expect("BOM config.json must parse");
        assert_eq!(cfg.update_channel, UpdateChannel::Prerelease);

        let marker_path = dir.join("service-instance.json");
        let marker_json = serde_json::to_string(&ServiceInstanceMarker {
            edition: SERVICE_EDITION.into(),
            service_instance_id: "inst-bom".into(),
            service_pid: 4242,
            service_version: "0.8.7-rc.1".into(),
            service_build: "53".into(),
            supports_silent_update: true,
            updated_unix_ms: 1_700_000_000_000,
            ..Default::default()
        })
        .unwrap();
        fs::write(&marker_path, format!("\u{FEFF}{marker_json}")).unwrap();
        let marker =
            read_service_instance_marker_from(&marker_path).expect("BOM marker must parse");
        assert_eq!(marker.service_version, "0.8.7-rc.1");

        let state_path = dir.join("service-state.json");
        let state_json = format!(
            "\u{FEFF}{{\"host_name\":\"BOM-HOST\",\"lan_ip\":\"192.168.1.42\",\"tailscale_ip\":\"\",\"port\":47890,\"fingerprint\":\"ab\",\"p2p_endpoint_id\":\"\",\"vdd_driver\":\"\",\"connected\":false,\"client_name\":\"\",\"rtt_ms\":0,\"bitrate_kbps\":0,\"updated_unix_ms\":{}}}",
            current_unix_ms()
        );
        fs::write(&state_path, state_json).unwrap();
        match read_service_state_raw_from(&state_path) {
            ServiceStateReadResult::Loaded(s) => assert_eq!(s.host_name, "BOM-HOST"),
            other => panic!("expected BOM service-state Loaded, got {other:?}"),
        }

        // Verify HKCU Run value repointing decision helper
        let old_exe = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Vela\vela-win.exe");
        assert!(should_repoint_hkcu_run_value(
            r#""C:\Users\alice\AppData\Local\Programs\Vela\vela-win.exe" --background"#,
            old_exe
        ));
        assert!(!should_repoint_hkcu_run_value(
            r#""C:\Program Files\Vela\vela-win.exe" --background"#,
            old_exe
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_cert_dir_separates_system_and_user_modes() {
        assert_eq!(active_cert_dir(false), default_cert_dir());
        assert_eq!(active_cert_dir(true), program_data_dir().join("certs"));
        assert_eq!(
            service_state_path(),
            program_data_dir().join("service-state.json")
        );
        #[cfg(windows)]
        {
            assert_ne!(active_cert_dir(true), active_cert_dir(false));
        }
    }

    #[test]
    fn marker_reader_is_bound_to_the_agent_and_never_borrows_another_session() {
        use crate::service::WtsSessionCandidate;
        let sessions = || {
            vec![
                WtsSessionCandidate {
                    session_id: 0,
                    is_active: true,
                },
                WtsSessionCandidate {
                    session_id: 1,
                    is_active: false,
                },
                WtsSessionCandidate {
                    session_id: 2,
                    is_active: true,
                },
            ]
        };
        let console = "S-1-5-21-1-2-3-1001";
        let rdp = "S-1-5-21-1-2-3-1002";
        let sid = |id| match id {
            1 => Some(console.to_string()),
            2 => Some(rdp.to_string()),
            _ => None,
        };
        let expected = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{rdp})");
        for target in [Some(2), None] {
            let reader = resolve_marker_reader_sid(target, sessions, sid);
            assert_eq!(service_state_sddl(reader.as_deref()), expected);
        }
        for target in [Some(3), Some(0), Some(u32::MAX)] {
            let reader = resolve_marker_reader_sid(target, sessions, sid);
            assert_eq!(
                service_state_sddl(reader.as_deref()),
                "D:P(A;;FA;;;SY)(A;;FA;;;BA)"
            );
        }
        assert_eq!(resolve_marker_reader_sid(None, Vec::new, sid), None);
        let mut both = sessions();
        both[1].is_active = true;
        assert_eq!(resolve_marker_reader_sid(None, || both, sid), None);
        let unavailable = resolve_marker_reader_sid(
            Some(2),
            || panic!("never enumerate other sessions for an explicit target"),
            |_| None,
        );
        assert_eq!(unavailable, None);
    }

    #[test]
    fn dacl_sddl_policies_protect_certs_and_root_appropriately() {
        // Root: protected DACL, SYSTEM + Admin full, Users read-only (no write).
        assert!(SDDL_PROGRAM_DATA_ROOT.starts_with("D:P"));
        assert!(SDDL_PROGRAM_DATA_ROOT.contains("FA;;;SY"));
        assert!(SDDL_PROGRAM_DATA_ROOT.contains("FA;;;BA"));
        assert!(SDDL_PROGRAM_DATA_ROOT.contains("FR;;;BU"));
        assert!(!SDDL_PROGRAM_DATA_ROOT.contains("FW;;;BU"));
        assert!(!SDDL_PROGRAM_DATA_ROOT.contains("FA;;;BU"));

        // Certs: protected DACL, SYSTEM + Admin ONLY (zero Users access!).
        assert!(SDDL_PROGRAM_DATA_CERTS.starts_with("D:P"));
        assert!(SDDL_PROGRAM_DATA_CERTS.contains("FA;;;SY"));
        assert!(SDDL_PROGRAM_DATA_CERTS.contains("FA;;;BA"));
        assert!(!SDDL_PROGRAM_DATA_CERTS.contains(";;;BU"));
        assert!(!SDDL_PROGRAM_DATA_CERTS.contains(";;;WD"));

        // Program Files staged binary: SYSTEM + Admin full, Users read+execute only.
        assert!(SDDL_PROGRAM_FILES_BIN.starts_with("D:P"));
        assert!(SDDL_PROGRAM_FILES_BIN.contains("FRFX;;;BU"));
        assert!(!SDDL_PROGRAM_FILES_BIN.contains("FW;;;BU"));

        // service-state.json: protected DACL blocking BU inheritance, scoped strictly to active user SID.
        let lock_screen_sddl = service_state_sddl(None);
        assert_eq!(lock_screen_sddl, "D:P(A;;FA;;;SY)(A;;FA;;;BA)");
        assert!(!lock_screen_sddl.contains(";;;BU"));

        let user_sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        let interactive_sddl = service_state_sddl(Some(user_sid));
        assert_eq!(
            interactive_sddl,
            format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{user_sid})")
        );
        assert!(!interactive_sddl.contains(";;;BU"));
        assert!(!interactive_sddl.contains(";;;WD"));

        // Reject malformed/injected SID strings and fall back to SY+BA only.
        assert_eq!(
            service_state_sddl(Some("S-1-5-21-1)(A;;FA;;;WD")),
            "D:P(A;;FA;;;SY)(A;;FA;;;BA)"
        );
        assert!(!is_valid_windows_sid("BU"));
        assert!(!is_valid_windows_sid("S-1-"));
        assert!(is_valid_windows_sid(user_sid));

        // PreLogon sole-disconnected-user ACL preservation:
        let other_sid = "S-1-5-21-3623811015-3361044348-30300820-1014";
        // Active user always wins over disconnected user.
        assert_eq!(
            resolve_service_state_reader_sid(Some(other_sid), &[user_sid.to_string()]),
            Some(other_sid.to_string())
        );
        // Active=None (Session 2 PreLogon) + single disconnected user -> preserves user_sid read ACE!
        assert_eq!(
            resolve_service_state_reader_sid(None, &[user_sid.to_string()]),
            Some(user_sid.to_string())
        );
        // Duplicate disconnected sessions of the SAME user still preserve that user's SID.
        assert_eq!(
            resolve_service_state_reader_sid(None, &[user_sid.to_string(), user_sid.to_string()]),
            Some(user_sid.to_string())
        );
        // Multiple DISTINCT disconnected users fail closed to None (SY+BA only).
        assert_eq!(
            resolve_service_state_reader_sid(None, &[user_sid.to_string(), other_sid.to_string()]),
            None
        );
        // Zero disconnected users (after logoff / clean boot) -> None (SY+BA only).
        assert_eq!(resolve_service_state_reader_sid(None, &[]), None);
    }

    #[test]
    fn hardened_atomic_write_generates_unique_unpredictable_temps_and_detects_systemprofile() {
        let dir = temp_config_path("hardened-atomic")
            .parent()
            .unwrap()
            .to_path_buf();
        let target = dir.join("service-state.json");

        let t1 = generate_hardened_temp_path(&target);
        let t2 = generate_hardened_temp_path(&target);
        assert_ne!(t1, t2);
        assert_eq!(t1.parent(), Some(dir.as_path()));
        let name1 = t1.file_name().unwrap().to_string_lossy();
        assert!(name1.ends_with(".tmp"));
        assert!(!name1.contains(&format!(".{}.tmp", std::process::id())));

        write_file_atomic_hardened(&target, b"{\"ok\":1}\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"ok\":1}\n");
        write_file_atomic_hardened(&target, b"{\"ok\":2}\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"ok\":2}\n");

        // No stray temp files remain after atomic replace.
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).collect();
        assert_eq!(entries.len(), 1);

        assert!(is_systemprofile_path(Path::new(
            r"C:\Windows\system32\config\systemprofile\AppData\Roaming\Vela"
        )));
        assert!(is_systemprofile_path(Path::new(
            "/Windows/System32/config/SystemProfile/Downloads"
        )));
        assert!(!is_systemprofile_path(Path::new(
            r"C:\Users\Alice\AppData\Roaming\Vela"
        )));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn program_data_dir_ignores_env_and_uses_known_folder_or_default() {
        let known = PathBuf::from(r"D:\SystemProgramData");
        assert_eq!(
            resolve_windows_program_data_dir(Some(known.clone())),
            known.join("Vela")
        );
        assert_eq!(
            resolve_windows_program_data_dir(None),
            PathBuf::from(r"C:\ProgramData").join("Vela")
        );
        assert_eq!(
            resolve_windows_program_data_dir(Some(PathBuf::new())),
            PathBuf::from(r"C:\ProgramData").join("Vela")
        );
    }

    #[test]
    fn hardened_owner_policy_and_program_data_trust_reject_reparse_or_untrusted_owners() {
        assert_eq!(
            preferred_hardened_owner_sid(true),
            HardenedOwnerSid::LocalSystem
        );
        assert_eq!(preferred_hardened_owner_sid(true).sddl_alias(), "SY");
        assert_eq!(
            preferred_hardened_owner_sid(false),
            HardenedOwnerSid::BuiltinAdministrators
        );
        assert_eq!(preferred_hardened_owner_sid(false).sddl_alias(), "BA");

        // Absent or clean SYSTEM/Admin owned directories are trusted.
        assert!(evaluate_program_data_dir_trust(false, false, false, Some(&[])).is_ok());
        assert!(
            evaluate_program_data_dir_trust(
                true,
                false,
                true,
                Some(&[(false, true), (false, true)]),
            )
            .is_ok()
        );
        // Empty readable pre-created dir with untrusted owner can have ownership forcibly taken.
        assert!(evaluate_program_data_dir_trust(true, false, false, Some(&[])).is_ok());

        // Unreadable directory (e.g. deny-read DACL hiding pre-planted files) MUST fail closed!
        assert!(evaluate_program_data_dir_trust(true, false, true, None).is_err());
        assert!(evaluate_program_data_dir_trust(true, false, false, None).is_err());

        // Directory reparse point / junction MUST be rejected.
        assert!(evaluate_program_data_dir_trust(true, true, true, Some(&[])).is_err());
        // Child reparse point / symlink inside ProgramData MUST be rejected.
        assert!(evaluate_program_data_dir_trust(true, false, true, Some(&[(true, true)])).is_err());
        // Pre-planted file (e.g. attacker config.json or certs) owned by untrusted SID MUST be rejected.
        assert!(
            evaluate_program_data_dir_trust(true, false, true, Some(&[(false, false)])).is_err()
        );
        // Non-empty dir owned by an untrusted SID MUST be rejected (both root and certs).
        assert!(
            evaluate_program_data_dir_trust(true, false, false, Some(&[(false, true)])).is_err()
        );
        assert!(
            evaluate_program_data_dir_trust(true, false, false, Some(&[(false, false)])).is_err()
        );

        // Root child DACL hardening MUST skip stricter-ACL entries (`certs`, `service-state.json`,
        // and atomic staging temps) while still hardening normal root files.
        assert!(should_skip_program_data_root_child_dacl("certs"));
        assert!(should_skip_program_data_root_child_dacl("CERTS"));
        assert!(should_skip_program_data_root_child_dacl("update-staging"));
        assert!(should_skip_program_data_root_child_dacl("UPDATE-STAGING"));
        assert!(should_skip_program_data_root_child_dacl(
            "update-pending.json"
        ));
        assert!(should_skip_program_data_root_child_dacl(
            "UPDATE-PENDING.JSON"
        ));
        let staged_pending_name = generate_hardened_temp_path(Path::new("update-pending.json"))
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            should_skip_program_data_root_child_dacl(&staged_pending_name),
            "staged pending temp '{staged_pending_name}' must be skipped by root BU-readable hardening"
        );
        assert!(!should_skip_program_data_root_child_dacl(
            "update-status.json"
        ));
        assert!(should_skip_program_data_root_child_dacl(
            "service-state.json"
        ));
        assert!(should_skip_program_data_root_child_dacl(
            "SERVICE-STATE.JSON"
        ));
        assert!(should_skip_program_data_root_child_dacl(
            "service-instance.json"
        ));
        let staged_name = generate_hardened_temp_path(Path::new("service-state.json"))
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            should_skip_program_data_root_child_dacl(&staged_name),
            "staged temp '{staged_name}' must be skipped by root BU-readable hardening"
        );
        assert!(!should_skip_program_data_root_child_dacl("config.json"));
        assert!(!should_skip_program_data_root_child_dacl(
            "vdd-recovery-snapshot.json"
        ));
        assert!(!should_skip_program_data_root_child_dacl(
            "vela-win-panic.log"
        ));
    }

    #[test]
    fn service_agent_config_ignores_user_security_overrides_and_rejects_symlinks() {
        let dir = temp_config_path("svc-agent-cfg")
            .parent()
            .unwrap()
            .to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let sys_cfg_path = dir.join("system-config.json");
        let user_cfg_path = dir.join("user-config.json");

        let sys_cfg = HostConfig {
            port: 47890,
            p2p_enabled: false,
            custom_relay_url: "https://trusted.relay.internal".to_string(),
            update_channel: UpdateChannel::Stable,
            clipboard_sync: true,
            prefer_virtual_display: true,
            auto_detach_virtual_display: true,
            virtual_display_as_primary: false,
            auto_update: true,
            audio_enabled: true,
            language: "zh-Hans".to_string(),
            launch_at_login: false,
        };
        sys_cfg.save_to(&sys_cfg_path).unwrap();

        // Attacker/standard user tries to override port, relay URL, P2P, and update channel.
        let user_cfg = HostConfig {
            port: 31337,
            p2p_enabled: true,
            custom_relay_url: "https://evil.relay.example".to_string(),
            update_channel: UpdateChannel::Prerelease,
            clipboard_sync: false,
            prefer_virtual_display: false,
            auto_detach_virtual_display: false,
            virtual_display_as_primary: true,
            auto_update: false,
            audio_enabled: false,
            language: "en".to_string(),
            launch_at_login: true,
        };
        user_cfg.save_to(&user_cfg_path).unwrap();

        let effective = HostConfig::load_for_service_agent_from_with_owner_check(
            &sys_cfg_path,
            Some(&user_cfg_path),
            |_| true,
        );
        // Security-sensitive fields MUST come strictly from system config.
        assert_eq!(effective.port, 47890);
        assert!(!effective.p2p_enabled);
        assert_eq!(effective.custom_relay_url, "https://trusted.relay.internal");
        assert_eq!(effective.update_channel, UpdateChannel::Stable);
        assert!(!effective.launch_at_login);
        // Harmless UX preferences still flow cleanly.
        assert!(!effective.clipboard_sync);
        assert!(!effective.prefer_virtual_display);
        assert!(!effective.auto_detach_virtual_display);
        assert!(effective.virtual_display_as_primary);
        assert!(!effective.auto_update);
        assert!(!effective.audio_enabled);
        assert_eq!(effective.language, "en");

        // Untrusted owner on system_path (or its parent) MUST fall back to safe defaults!
        let untrusted = HostConfig::load_for_service_agent_from_with_owner_check(
            &sys_cfg_path,
            Some(&user_cfg_path),
            |_| false,
        );
        assert_eq!(untrusted.port, DEFAULT_PORT);
        assert!(untrusted.custom_relay_url.is_empty());
        assert_eq!(untrusted.update_channel, UpdateChannel::Stable);
        assert_eq!(untrusted.language, "en");

        // Symlinked parent directory on system_path MUST be rejected (falls back to safe defaults).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let attacker_dir = dir.join("attacker-progdata");
            fs::create_dir_all(&attacker_dir).unwrap();
            let attacker_cfg = HostConfig {
                port: 31337,
                custom_relay_url: "https://hijacked.relay.example".to_string(),
                ..HostConfig::default()
            };
            attacker_cfg
                .save_to(&attacker_dir.join("config.json"))
                .unwrap();
            let symlinked_parent = dir.join("linked-progdata");
            symlink(&attacker_dir, &symlinked_parent).unwrap();
            let loaded = HostConfig::load_for_service_agent_from_with_owner_check(
                &symlinked_parent.join("config.json"),
                None,
                |_| true,
            );
            assert_eq!(loaded.port, DEFAULT_PORT);
            assert!(loaded.custom_relay_url.is_empty());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn hardened_log_and_downloads_reject_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = temp_config_path("symlink-guard")
            .parent()
            .unwrap()
            .to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let victim = dir.join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();

        // Direct file symlink for panic log MUST be rejected.
        let log_dir = dir.join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let symlink_log = log_dir.join("vela-win-panic.log");
        symlink(&victim, &symlink_log).unwrap();
        assert!(open_log_file_hardened(&log_dir, "vela-win-panic.log").is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");

        // Directory symlink (simulating NTFS junction on Downloads or Downloads\Vela) MUST be rejected.
        let real_target = dir.join("real-target");
        fs::create_dir_all(&real_target).unwrap();
        let junction_downloads = dir.join("Downloads");
        symlink(&real_target, &junction_downloads).unwrap();
        assert!(ensure_safe_directory_no_reparse(&junction_downloads).is_err());
        assert!(ensure_safe_directory_no_reparse(&junction_downloads.join("Vela")).is_err());

        // Normal regular directory works cleanly.
        let ok_dir = dir.join("ok-logs");
        let mut f = open_log_file_hardened(&ok_dir, "vela-win-panic.log").unwrap();
        writeln!(f, "ok").unwrap();
        assert!(ok_dir.join("vela-win-panic.log").is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_detach_virtual_display_defaults_true_and_roundtrips() {
        let dir = temp_config_path("auto-detach")
            .parent()
            .unwrap()
            .to_path_buf();
        let path = dir.join("config.json");

        // Legacy config JSON lacking `auto_detach_virtual_display` must default to `true`.
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, r#"{"port":47890,"prefer_virtual_display":true}"#).unwrap();
        let legacy_loaded = HostConfig::load_from(&path).unwrap();
        assert!(legacy_loaded.auto_detach_virtual_display);
        assert!(HostConfig::default().auto_detach_virtual_display);

        // Explicit `false` must roundtrip cleanly.
        let cfg = HostConfig {
            auto_detach_virtual_display: false,
            ..HostConfig::default()
        };
        cfg.save_to(&path).unwrap();
        let loaded = HostConfig::load_from(&path).unwrap();
        assert!(!loaded.auto_detach_virtual_display);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtual_display_as_primary_defaults_false_and_roundtrips() {
        let dir = temp_config_path("vdd-as-primary")
            .parent()
            .unwrap()
            .to_path_buf();
        let path = dir.join("config.json");

        // Legacy config JSON lacking `virtual_display_as_primary` must default to `false` (opt-in).
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, r#"{"port":47890,"prefer_virtual_display":true}"#).unwrap();
        let legacy_loaded = HostConfig::load_from(&path).unwrap();
        assert!(!legacy_loaded.virtual_display_as_primary);
        assert!(!HostConfig::default().virtual_display_as_primary);

        // Explicit `true` must roundtrip cleanly.
        let cfg = HostConfig {
            virtual_display_as_primary: true,
            ..HostConfig::default()
        };
        cfg.save_to(&path).unwrap();
        let loaded = HostConfig::load_from(&path).unwrap();
        assert!(loaded.virtual_display_as_primary);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_transient_atomic_replace_retries_access_denied_and_sharing_violation_only() {
        assert!(is_transient_win32_replace_hresult(0x8007_0005));
        assert!(is_transient_win32_replace_hresult(0x8007_0020));
        assert!(!is_transient_win32_replace_hresult(0x8007_0002));
        assert!(!is_transient_win32_replace_hresult(0x8007_0003));
        assert!(!is_transient_win32_replace_hresult(0x8000_4005));

        // 1. Succeeds on attempt 4 after transient ERROR_ACCESS_DENIED + ERROR_SHARING_VIOLATION.
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let seq = [0x8007_0005u32, 0x8007_0020u32, 0x8007_0005u32];
        let res = retry_transient_atomic_replace(
            ATOMIC_REPLACE_MAX_ATTEMPTS,
            || {
                attempts += 1;
                if attempts <= seq.len() {
                    Err(seq[attempts - 1])
                } else {
                    Ok("replaced")
                }
            },
            |&hr| is_transient_win32_replace_hresult(hr),
            |n| sleeps.push(n),
        );
        assert_eq!(res, Ok("replaced"));
        assert_eq!(attempts, 4);
        assert_eq!(sleeps, vec![1, 2, 3]);

        // 2. Exhausts all 5 attempts when transient lock persists.
        let mut attempts2 = 0usize;
        let mut sleeps2 = 0usize;
        let res2: std::result::Result<(), u32> = retry_transient_atomic_replace(
            ATOMIC_REPLACE_MAX_ATTEMPTS,
            || {
                attempts2 += 1;
                Err(0x8007_0005)
            },
            |&hr| is_transient_win32_replace_hresult(hr),
            |_| sleeps2 += 1,
        );
        assert_eq!(res2, Err(0x8007_0005));
        assert_eq!(attempts2, ATOMIC_REPLACE_MAX_ATTEMPTS);
        assert_eq!(sleeps2, ATOMIC_REPLACE_MAX_ATTEMPTS - 1);

        // 3. Fails immediately without sleeping on non-retryable errors (e.g. ERROR_FILE_NOT_FOUND).
        let mut attempts3 = 0usize;
        let mut sleeps3 = 0usize;
        let res3: std::result::Result<(), u32> = retry_transient_atomic_replace(
            ATOMIC_REPLACE_MAX_ATTEMPTS,
            || {
                attempts3 += 1;
                Err(0x8007_0002)
            },
            |&hr| is_transient_win32_replace_hresult(hr),
            |_| sleeps3 += 1,
        );
        assert_eq!(res3, Err(0x8007_0002));
        assert_eq!(attempts3, 1);
        assert_eq!(sleeps3, 0);

        // 4. Progressive backoff scales linearly from 10ms up to 80ms cap.
        assert_eq!(
            atomic_replace_backoff_delay(1),
            std::time::Duration::from_millis(10)
        );
        assert_eq!(
            atomic_replace_backoff_delay(4),
            std::time::Duration::from_millis(40)
        );
        assert_eq!(
            atomic_replace_backoff_delay(99),
            std::time::Duration::from_millis(80)
        );
    }

    #[test]
    fn auto_start_and_service_user_config_lifecycle_write_reload_reconcile_mutate() {
        let dir = temp_config_path("autostart-lifecycle")
            .parent()
            .unwrap()
            .to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let sys_path = dir.join("programdata-config.json");
        let user_path = dir.join("appdata-config.json");

        // 1. Write user config with `launch_at_login` (auto-start) enabled + dirty normalizable values.
        let mut user_cfg = HostConfig {
            port: 47910,
            launch_at_login: true,
            clipboard_sync: false,
            p2p_enabled: false,
            custom_relay_url: "  https://user-relay.example.com///  ".to_string(),
            prefer_virtual_display: false,
            auto_detach_virtual_display: false,
            virtual_display_as_primary: true,
            auto_update: false,
            update_channel: UpdateChannel::Prerelease,
            audio_enabled: false,
            language: "en-US".to_string(),
        };
        user_cfg.save_to(&user_path).unwrap();

        // 2. Reload user config directly: `launch_at_login` persists and dirty fields normalize.
        let user_reloaded = HostConfig::load_from(&user_path).unwrap();
        assert!(
            user_reloaded.launch_at_login,
            "launch_at_login (auto-start) must survive Write -> Reload without resetting"
        );
        assert_eq!(
            user_reloaded.custom_relay_url,
            "https://user-relay.example.com"
        );
        assert_eq!(user_reloaded.language, "en");
        assert_eq!(user_reloaded.update_channel, UpdateChannel::Prerelease);

        // 3. Write privileged system config with `launch_at_login: false` and reconcile via both
        //    `merge_user_ux_preferences` and `load_for_service_agent_from`.
        let mut sys_cfg = HostConfig {
            port: 47890,
            launch_at_login: false,
            clipboard_sync: true,
            p2p_enabled: true,
            custom_relay_url: "https://corp-relay.internal/".to_string(),
            prefer_virtual_display: true,
            auto_detach_virtual_display: true,
            virtual_display_as_primary: false,
            auto_update: true,
            update_channel: UpdateChannel::Stable,
            audio_enabled: true,
            language: "zh-Hans".to_string(),
        };
        sys_cfg.save_to(&sys_path).unwrap();

        let direct_merged = sys_cfg.merge_user_ux_preferences(&user_reloaded);
        let svc_loaded = HostConfig::load_for_service_agent_from_with_owner_check(
            &sys_path,
            Some(&user_path),
            |_| true,
        );
        assert_eq!(direct_merged, svc_loaded);

        // System-anchored fields (`launch_at_login`, `port`, `p2p_enabled`, `custom_relay_url`,
        // `update_channel`) stay strictly governed by system config.
        assert!(!svc_loaded.launch_at_login);
        assert_eq!(svc_loaded.port, 47890);
        assert!(svc_loaded.p2p_enabled);
        assert_eq!(svc_loaded.custom_relay_url, "https://corp-relay.internal");
        assert_eq!(svc_loaded.update_channel, UpdateChannel::Stable);
        // User UX preferences flow cleanly across the service/user boundary.
        assert!(!svc_loaded.clipboard_sync);
        assert!(!svc_loaded.prefer_virtual_display);
        assert!(!svc_loaded.auto_detach_virtual_display);
        assert!(svc_loaded.virtual_display_as_primary);
        assert!(!svc_loaded.audio_enabled);
        assert_eq!(svc_loaded.language, "en");

        // Also exercise `load_for_service_agent_from` directly: regardless of whether the test
        // process runs elevated (trusted owner) or as a standard user (falls back to default base),
        // user-config security overrides must never leak and UX preferences must still reconcile.
        let svc_direct = HostConfig::load_for_service_agent_from(&sys_path, Some(&user_path));
        assert!(!svc_direct.launch_at_login);
        assert_eq!(svc_direct.port, 47890);
        assert_ne!(
            svc_direct.custom_relay_url,
            "https://user-relay.example.com"
        );
        assert_eq!(svc_direct.update_channel, UpdateChannel::Stable);
        assert!(!svc_direct.clipboard_sync);
        assert!(!svc_direct.audio_enabled);
        assert_eq!(svc_direct.language, "en");

        // 4. Mutate both configs (enable system `launch_at_login`, toggle user `launch_at_login`
        //    off while changing UX prefs), re-serialize, and reload to verify reconciliation.
        sys_cfg.launch_at_login = true;
        sys_cfg.save_to(&sys_path).unwrap();

        user_cfg.launch_at_login = false;
        user_cfg.clipboard_sync = true;
        user_cfg.audio_enabled = true;
        user_cfg.language = "zh-CN".to_string();
        user_cfg.save_to(&user_path).unwrap();

        let user_after_mutate = HostConfig::load_from(&user_path).unwrap();
        assert!(!user_after_mutate.launch_at_login);
        assert_eq!(user_after_mutate.language, "zh-Hans");

        let svc_after_mutate = HostConfig::load_for_service_agent_from_with_owner_check(
            &sys_path,
            Some(&user_path),
            |_| true,
        );
        assert!(
            svc_after_mutate.launch_at_login,
            "system launch_at_login=true must survive user UX mutation and service reload"
        );
        assert!(svc_after_mutate.clipboard_sync);
        assert!(svc_after_mutate.audio_enabled);
        assert_eq!(svc_after_mutate.language, "zh-Hans");

        // 5. Re-enable user `launch_at_login` and confirm zero leftover atomic temp files.
        user_cfg.launch_at_login = true;
        user_cfg.save_to(&user_path).unwrap();
        assert!(HostConfig::load_from(&user_path).unwrap().launch_at_login);

        let leftover_temps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "atomic saves must leave zero stray .tmp files: {leftover_temps:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_vdd_override_maps_to_prefer_virtual_display_false() {
        let mut cfg = HostConfig::default();
        assert!(cfg.prefer_virtual_display);
        cfg.apply_no_vdd_override(false);
        assert!(cfg.prefer_virtual_display);
        cfg.apply_no_vdd_override(true);
        assert!(!cfg.prefer_virtual_display);
    }
}
