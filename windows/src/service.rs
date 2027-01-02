//! Unified single-binary Windows `LocalSystem` Service (`VelaHostService`).
//!
//! When installed via `vela-win.exe --install-service`, Windows starts `vela-win.exe --service`
//! as `LocalSystem` in Session 0. The service supervisor tracks the active interactive desktop
//! session (local console or active RDP session) and launches `vela-win.exe --session-agent`
//! inside that interactive session while retaining `LocalSystem` token privileges — enabling:
//! - `WinSta0\Winlogon` lock-screen capture and remote unlock (`SendSAS`),
//! - Seamless `SendInput` across UAC prompts and elevated Administrator windows,
//! - Automatic respawn when the active Windows session changes or the agent exits.

use anyhow::Result;
use std::path::{Path, PathBuf};
use vela_protocol::DEFAULT_PORT;

/// Windows Service Control Manager internal service name.
pub const VELA_SERVICE_NAME: &str = "VelaHostService";

/// Human-readable display name shown in `services.msc`.
pub const VELA_SERVICE_DISPLAY: &str = "Vela Remote Desktop Host Service";

/// Service description registered with SCM.
pub const VELA_SERVICE_DESCRIPTION: &str =
    "Keeps Vela Remote Desktop Host active across lock screen, UAC prompts, and user sessions.";

/// Windows Firewall rule name created during service installation.
pub const VELA_FIREWALL_RULE_NAME: &str = "Vela Remote Desktop Host (UDP 47890)";
pub const VELA_SERVICE_APP_FIREWALL_RULE_NAME: &str = "Vela Remote Desktop Host (Service UDP)";

/// Registry policy key enabling `sas.dll!SendSAS` from Windows services.
pub const SOFTWARE_SAS_POLICY_SUBKEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

/// Registry DWORD value name for Software SAS generation policy.
pub const SOFTWARE_SAS_POLICY_VALUE: &str = "SoftwareSASGeneration";

/// Policy value `3`: allow both Windows services and Ease of Access applications to invoke `SendSAS`.
pub const SOFTWARE_SAS_GENERATION_ALL: u32 = 3;

/// CLI flag passed by SCM to run the Session 0 service supervisor.
pub const SERVICE_MODE_FLAG: &str = "--service";

/// CLI flag passed by the service supervisor when spawning the privileged interactive session agent.
pub const SESSION_AGENT_FLAG: &str = "--session-agent";

/// Internal `LocalSystem`-only CLI flag spawned by `VelaHostService` to wait for supervisor exit,
/// start the newly swapped service binary, verify `service-instance.json` health, or roll back.
pub const COMPLETE_SERVICE_UPDATE_FLAG: &str = "--complete-service-update";

/// Post-swap CLI flag asking the newly launched instance to clean up `<current_exe>.old`.
pub const CLEANUP_OLD_EXE_FLAG: &str = "--cleanup-old-exe";

/// Zero-data ACL-protected Win32 event (`Global\VelaServiceTriggerUpdate`) allowing the active
/// interactive user's Companion UI to ask `VelaHostService` to check & apply official updates now
/// without passing any URLs, file paths, or bytes across the user -> `LocalSystem` boundary.
pub const SERVICE_TRIGGER_UPDATE_EVENT_NAME: &str = r"Global\VelaServiceTriggerUpdate";

/// Companion zero-data ACL-protected Win32 event (`Global\VelaServiceTriggerPrereleaseUpdate`)
/// allowing the active interactive user's Companion UI (when switched to the Prerelease channel or
/// invoked via `--trigger-update --prerelease`) to request an Ed25519-verified Prerelease feed
/// check without passing any untrusted payload across the user -> `LocalSystem` boundary.
pub const SERVICE_TRIGGER_PRERELEASE_UPDATE_EVENT_NAME: &str =
    r"Global\VelaServiceTriggerPrereleaseUpdate";

/// Sentinel returned by `WTSGetActiveConsoleSessionId` when no console session is attached.
pub const INVALID_SESSION_ID: u32 = 0xFFFF_FFFF;

/// Graceful shutdown timeout (ms) before the service supervisor falls back to `TerminateProcess`.
pub const SESSION_AGENT_GRACEFUL_SHUTDOWN_MS: u32 = 3_000;

#[cfg(windows)]
#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(uperiod: u32) -> u32;
    fn timeEndPeriod(uperiod: u32) -> u32;
}

/// RAII session-scoped Windows multimedia timer resolution guard (`timeBeginPeriod(1)` /
/// `timeEndPeriod(1)`).
///
/// While a remote streaming session is connected, raising the Windows system timer resolution
/// from the default 15.625ms tick to 1ms lets `tokio::time::sleep_until` and the `vela-rtc`
/// micro-burst pacer wake on time instead of truncating pacer tokens by up to 87% on Tailscale/WAN.
/// Restores the timer period automatically on `Drop` so idle hosts never waste battery.
#[derive(Debug)]
pub struct HighResolutionTimerGuard {
    period_ms: u32,
    active: bool,
}

impl HighResolutionTimerGuard {
    /// Acquires a 1ms system timer period for the lifetime of this guard.
    pub fn acquire_1ms() -> Self {
        Self::new(1)
    }

    /// Acquires the requested timer period (`1..=16` ms) on Windows; no-op on non-Windows hosts.
    pub fn new(period_ms: u32) -> Self {
        let clamped = period_ms.clamp(1, 16);
        #[cfg(windows)]
        {
            // TIMERR_NOERROR == 0
            let rc = unsafe { timeBeginPeriod(clamped) };
            let active = rc == 0;
            if active {
                tracing::debug!(
                    "[vela-win-timer] Acquired session-scoped timeBeginPeriod({clamped}ms)"
                );
            } else {
                tracing::warn!("[vela-win-timer] timeBeginPeriod({clamped}ms) failed with rc={rc}");
            }
            Self {
                period_ms: clamped,
                active,
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                period_ms: clamped,
                active: false,
            }
        }
    }

    /// Returns the requested timer period in milliseconds.
    pub fn period_ms(&self) -> u32 {
        self.period_ms
    }

    /// Returns `true` when `timeBeginPeriod` succeeded and `timeEndPeriod` will run on `Drop`.
    pub fn is_active(&self) -> bool {
        self.active
    }
}

impl Drop for HighResolutionTimerGuard {
    fn drop(&mut self) {
        if self.active {
            #[cfg(windows)]
            {
                let rc = unsafe { timeEndPeriod(self.period_ms) };
                if rc != 0 {
                    tracing::warn!(
                        "[vela-win-timer] timeEndPeriod({}ms) failed with rc={rc}",
                        self.period_ms
                    );
                } else {
                    tracing::debug!(
                        "[vela-win-timer] Released session-scoped timeEndPeriod({}ms)",
                        self.period_ms
                    );
                }
            }
            self.active = false;
        }
    }
}

/// Returns the protected directory (`%ProgramFiles%\Vela`) where the elevated service binary is staged.
pub fn staged_service_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(pf) = std::env::var_os("ProgramFiles")
            && !pf.is_empty()
        {
            return PathBuf::from(pf).join("Vela");
        }
        PathBuf::from(r"C:\Program Files").join("Vela")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(r"C:\Program Files").join("Vela")
    }
}

/// Returns the protected `LocalSystem` service executable path (`%ProgramFiles%\Vela\vela-win.exe`).
pub fn staged_service_exe_path() -> PathBuf {
    staged_service_dir().join("vela-win.exe")
}

/// Validates that `path` is an absolute system-owned service binary path (under `Program Files`)
/// and NEVER points inside user-writable locations (`AppData`, `Users`, `Temp`, relative paths).
pub fn is_safe_service_binary_path(path: &Path) -> bool {
    let raw = path.to_string_lossy().replace('/', "\\");
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() || !lower.ends_with(".exe") {
        return false;
    }
    // Require Windows drive-letter absolute path (`X:\...`).
    let bytes = lower.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    if lower.contains("..\\")
        || lower.contains("\\users\\")
        || lower.contains("\\appdata\\")
        || lower.contains("\\temp\\")
        || lower.contains("\\tmp\\")
    {
        return false;
    }
    lower.contains("\\program files\\") || lower.contains("\\program files (x86)\\")
}

/// Resolves a Windows system executable strictly under `%SystemRoot%\System32\<exe_name>`
/// so privileged processes never rely on unqualified PATH lookup.
pub fn system32_executable_path(exe_name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("WINDIR").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(exe_name)
}

/// Returns the named Win32 graceful shutdown event (`Global\VelaSessionAgentStop_<sid>`)
/// used by `VelaHostService` to ask `--session-agent` to restore displays/windows cleanly.
pub fn session_agent_stop_event_name(session_id: u32) -> String {
    format!(r"Global\VelaSessionAgentStop_{session_id}")
}

/// Returns the named Win32 event signaled by Service Companion UI to rotate the pairing token.
pub fn session_agent_rotate_token_event_name(session_id: u32) -> String {
    format!(r"Global\VelaSessionAgentRotateToken_{session_id}")
}

/// Returns the named Win32 event signaled by Service Companion UI to revoke all paired clients.
pub fn session_agent_revoke_peers_event_name(session_id: u32) -> String {
    format!(r"Global\VelaSessionAgentRevokePeers_{session_id}")
}

/// Returns the named Win32 event signaled by Service Companion UI to disconnect ONLY the active
/// session (non-destructive; keeps all authorized devices paired).
pub fn session_agent_disconnect_event_name(session_id: u32) -> String {
    format!(r"Global\VelaSessionAgentDisconnect_{session_id}")
}

/// Returns the current process's Windows Terminal Services session ID (`None` on non-Windows).
pub fn current_windows_session_id() -> Option<u32> {
    #[cfg(windows)]
    {
        windows_impl::current_session_id_win32()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Opens or creates the named manual-reset graceful shutdown event (`Global\VelaSessionAgentStop_<sid>`)
/// for the current `--session-agent` process.
#[cfg(windows)]
pub fn open_current_session_stop_event() -> Option<(u32, windows::Win32::Foundation::HANDLE)> {
    windows_impl::open_current_session_stop_event_win32()
}

/// Tracks the interactive user SID currently granted access on `--session-agent` security events
/// (`RotateToken` / `RevokePeers`) and emits updated protected SDDLs whenever the session user
/// transitions (e.g., pre-login `None -> Some(user_sid)` on logon, user switch, or logoff).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecurityEventAclTracker {
    applied_user_sid: Option<String>,
}

impl SecurityEventAclTracker {
    pub fn new(initial_user_sid: Option<&str>) -> Self {
        Self {
            applied_user_sid: Self::normalize(initial_user_sid),
        }
    }

    fn normalize(raw: Option<&str>) -> Option<String> {
        raw.map(str::trim)
            .filter(|sid| crate::config::is_valid_windows_sid(sid))
            .map(ToString::to_string)
    }

    /// Returns the currently applied validated interactive user SID, if any.
    pub fn applied_user_sid(&self) -> Option<&str> {
        self.applied_user_sid.as_deref()
    }

    /// Compares `current_user_sid` against the last applied SID. When it changes (for example,
    /// `None -> Some(sid)` after an interactive user signs in following a boot/Winlogon startup),
    /// updates internal state and returns `Some(new_sddl)` to apply via `SetSecurityInfo`.
    pub fn poll_next_sddl(&mut self, current_user_sid: Option<&str>) -> Option<String> {
        let next = Self::normalize(current_user_sid);
        if next == self.applied_user_sid {
            return None;
        }
        let sddl = crate::config::service_command_event_sddl(next.as_deref());
        self.applied_user_sid = next;
        Some(sddl)
    }
}

/// Creates ACL-hardened auto-reset security command events (`rotate_token`, `revoke_peers`)
/// for `--session-agent` restricted to `SYSTEM`, `Administrators`, and (when present) the active
/// interactive user SID, returning `(rotate_handle, revoke_handle, initial_user_sid)`.
#[cfg(windows)]
pub fn create_current_session_security_events() -> Option<(
    windows::Win32::Foundation::HANDLE,
    windows::Win32::Foundation::HANDLE,
    Option<String>,
)> {
    windows_impl::create_current_session_security_events_win32()
}

/// Updates the protected DACL (`SetSecurityInfo`) on existing `RotateToken`, `RevokePeers`,
/// and `Disconnect` event handles when the active interactive user SID transitions
/// (e.g., `None -> Some(sid)` on login).
#[cfg(windows)]
pub fn update_current_session_security_events_dacl(
    rotate_handle: Option<windows::Win32::Foundation::HANDLE>,
    revoke_handle: Option<windows::Win32::Foundation::HANDLE>,
    disconnect_handle: Option<windows::Win32::Foundation::HANDLE>,
    sddl: &str,
) -> Result<()> {
    windows_impl::update_session_security_events_dacl_win32(
        rotate_handle,
        revoke_handle,
        disconnect_handle,
        sddl,
    )
}

/// Creates an ACL-hardened auto-reset event allowing the interactive user's Service Companion UI
/// to disconnect ONLY the active session without revoking paired devices.
#[cfg(windows)]
pub fn create_current_session_disconnect_event() -> Option<windows::Win32::Foundation::HANDLE> {
    windows_impl::create_current_session_disconnect_event_win32()
}

/// Signals the running `VelaHostService` `--session-agent` in the current Windows session to
/// immediately rotate its pairing token (returns `true` if signaled).
pub fn signal_service_rotate_token() -> bool {
    #[cfg(windows)]
    {
        windows_impl::signal_session_security_event_win32(session_agent_rotate_token_event_name)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Signals the running `VelaHostService` `--session-agent` in the current Windows session to
/// immediately disconnect ONLY the currently active remote session (keeping paired devices intact).
pub fn signal_service_disconnect_session() -> bool {
    #[cfg(windows)]
    {
        windows_impl::signal_session_security_event_win32(session_agent_disconnect_event_name)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Signals the running `VelaHostService` `--session-agent` in the current Windows session to
/// immediately revoke all authorized peers, disconnect any active session, and rotate its token.
pub fn signal_service_revoke_all_peers() -> bool {
    #[cfg(windows)]
    {
        windows_impl::signal_session_security_event_win32(session_agent_revoke_peers_event_name)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Resolves the effective update channel for `LocalSystem` `VelaHostService`.
///
/// - When `%ProgramData%\Vela\config.json` exists (`has_explicit_system_config == true`), strictly
///   honors its `configured_channel` (allowing administrators to pin `Stable` or `Prerelease`).
/// - When no privileged system config file exists yet (`has_explicit_system_config == false`) and
///   the running service binary itself is a SemVer prerelease (e.g. `0.8.5-rc.1`), defaults to
///   [`config::UpdateChannel::Prerelease`] so RC installs can silently self-update from the signed
///   prerelease feed without hitting HTTP 404 on a non-existent stable feed.
pub fn resolve_service_update_channel(
    configured_channel: crate::config::UpdateChannel,
    has_explicit_system_config: bool,
    service_version: &str,
) -> crate::config::UpdateChannel {
    resolve_service_update_channel_for_trigger(
        configured_channel,
        has_explicit_system_config,
        service_version,
        false,
    )
}

/// Resolves the effective update channel for `LocalSystem` `VelaHostService`, taking into account
/// whether the interactive user explicitly signaled [`SERVICE_TRIGGER_PRERELEASE_UPDATE_EVENT_NAME`].
///
/// - When `%ProgramData%\Vela\config.json` exists (`has_explicit_system_config == true`), strictly
///   honors its administrator-pinned `configured_channel`.
/// - Otherwise, if `trigger_requested_prerelease == true`, checks the signed Prerelease feed even
///   when the currently running service binary is a Stable build.
pub fn resolve_service_update_channel_for_trigger(
    configured_channel: crate::config::UpdateChannel,
    has_explicit_system_config: bool,
    service_version: &str,
    trigger_requested_prerelease: bool,
) -> crate::config::UpdateChannel {
    if has_explicit_system_config {
        return configured_channel;
    }
    if trigger_requested_prerelease
        || configured_channel == crate::config::UpdateChannel::Prerelease
    {
        return crate::config::UpdateChannel::Prerelease;
    }
    if let Ok(ver) = crate::updater::parse_semver(service_version)
        && !ver.pre_release.is_empty()
    {
        return crate::config::UpdateChannel::Prerelease;
    }
    configured_channel
}

/// Selects the zero-data Win32 service trigger event name for the requested update channel.
pub fn trigger_update_event_name_for_channel(
    channel: crate::config::UpdateChannel,
) -> &'static str {
    match channel {
        crate::config::UpdateChannel::Stable => SERVICE_TRIGGER_UPDATE_EVENT_NAME,
        crate::config::UpdateChannel::Prerelease => SERVICE_TRIGGER_PRERELEASE_UPDATE_EVENT_NAME,
    }
}

/// Signals `VelaHostService` in Session 0 via the zero-data ACL-protected event
/// `Global\VelaServiceTriggerUpdate` to run an immediate Ed25519-verified silent update check.
pub fn signal_service_trigger_update() -> bool {
    signal_service_trigger_update_for_channel(crate::config::UpdateChannel::Stable)
}

/// Signals `VelaHostService` in Session 0 via the channel-appropriate zero-data ACL-protected event
/// (`Global\VelaServiceTriggerUpdate` for Stable, `Global\VelaServiceTriggerPrereleaseUpdate` for
/// Prerelease).
pub fn signal_service_trigger_update_for_channel(channel: crate::config::UpdateChannel) -> bool {
    #[cfg(windows)]
    {
        windows_impl::signal_named_event_win32(trigger_update_event_name_for_channel(channel))
    }
    #[cfg(not(windows))]
    {
        let _ = channel;
        false
    }
}

/// Decision for self-healing a stale per-user tray binary (`%LOCALAPPDATA%\Programs\Vela\vela-win.exe`)
/// when `VelaHostService` is running a strictly newer release from `%ProgramFiles%\Vela\vela-win.exe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaleTrayHandoffDecision {
    KeepCurrent,
    HandoffToServiceBinary { target_exe: PathBuf },
}

/// Returns `true` when `path` is a per-user installed `vela-win.exe` (e.g.
/// `%LOCALAPPDATA%\Programs\Vela\vela-win.exe` or `%LOCALAPPDATA%\Vela\vela-win.exe`).
pub fn is_per_user_vela_exe_path(path: &Path) -> bool {
    let norm = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    norm.ends_with("\\vela-win.exe")
        && (norm.contains("\\appdata\\local\\programs\\vela\\")
            || norm.contains("\\appdata\\local\\vela\\"))
}

/// Pure testable decision helper: determines whether a running interactive tray process launched
/// from a stale per-user path should hand off to the verified `%ProgramFiles%\Vela\vela-win.exe`
/// service binary and exit.
pub fn decide_stale_per_user_tray_handoff(
    current_exe: &Path,
    service_exe: &Path,
    service_exe_exists: bool,
    service_version: &str,
    service_build: Option<&str>,
    app_version: &str,
    app_build: Option<&str>,
) -> StaleTrayHandoffDecision {
    if !service_exe_exists || !is_safe_service_binary_path(service_exe) {
        return StaleTrayHandoffDecision::KeepCurrent;
    }
    if is_safe_service_binary_path(current_exe) || !is_per_user_vela_exe_path(current_exe) {
        return StaleTrayHandoffDecision::KeepCurrent;
    }
    if !crate::updater::is_newer_release(service_version, service_build, app_version, app_build) {
        return StaleTrayHandoffDecision::KeepCurrent;
    }
    StaleTrayHandoffDecision::HandoffToServiceBinary {
        target_exe: service_exe.to_path_buf(),
    }
}

/// Builds the `LocalSystem` Session 0 post-swap completion helper command line
/// (`"<exe_path>" --complete-service-update`).
pub fn build_complete_service_update_command_line(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    format!("\"{trimmed}\" {COMPLETE_SERVICE_UPDATE_FLAG}")
}

/// Fail-closed privilege verification for `--complete-service-update`:
/// requires a real `NT AUTHORITY\SYSTEM` OS process token inside Session 0.
pub fn validate_complete_service_update_privilege(
    running_as_system: bool,
    wts_session_id: Option<u32>,
) -> Result<()> {
    anyhow::ensure!(
        running_as_system,
        "refusing --complete-service-update: real LocalSystem process token required"
    );
    if let Some(sid) = wts_session_id {
        anyhow::ensure!(
            sid == 0,
            "refusing --complete-service-update outside Session 0 (got WTS session {sid})"
        );
    }
    Ok(())
}

/// Executes `--complete-service-update` strictly as `LocalSystem` in Session 0: waits for the old
/// `VelaHostService` supervisor to reach `SERVICE_STOPPED`, refreshes SAS/firewall rules, starts
/// the upgraded service, verifies `SERVICE_RUNNING` + `service-instance.json` version/build/PID
/// within 15s, and automatically rolls back `vela-win.exe.old -> vela-win.exe` on any failure.
pub fn complete_service_update() -> Result<crate::auto_update::ServiceUpdateCompletionOutcome> {
    validate_complete_service_update_privilege(
        is_running_as_system(),
        current_windows_session_id(),
    )?;
    #[cfg(windows)]
    {
        windows_impl::complete_service_update_win32()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("--complete-service-update is only supported on Windows")
    }
}

/// Builds the SCM binary command line (`"<exe_path>" --service`) for `CreateServiceW` / `ChangeServiceConfigW`.
pub fn build_service_command_line(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    format!("\"{trimmed}\" {SERVICE_MODE_FLAG}")
}

/// Returns the argument vector passed to the spawned interactive `LocalSystem` session agent.
pub fn build_session_agent_args() -> Vec<String> {
    vec![SESSION_AGENT_FLAG.to_string()]
}

/// Builds the full Win32 command line for `CreateProcessAsUserW` (`"<exe_path>" --session-agent`).
pub fn build_session_agent_command_line(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    let args = build_session_agent_args().join(" ");
    if args.is_empty() {
        format!("\"{trimmed}\"")
    } else {
        format!("\"{trimmed}\" {args}")
    }
}

/// Builds `netsh advfirewall` arguments that allow inbound UDP traffic on `port` (default `47890`)
/// strictly on trusted `private,domain` networks (never exposing `public`/`any` silently).
pub fn build_firewall_netsh_args(port: u16) -> Vec<String> {
    let effective_port = if port == 0 { DEFAULT_PORT } else { port };
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "add".to_string(),
        "rule".to_string(),
        format!("name={VELA_FIREWALL_RULE_NAME}"),
        "dir=in".to_string(),
        "action=allow".to_string(),
        "protocol=UDP".to_string(),
        format!("localport={effective_port}"),
        "profile=private,domain".to_string(),
    ]
}

/// Builds `netsh advfirewall` arguments that allow inbound UDP specifically for the protected
/// `%ProgramFiles%\Vela\vela-win.exe` service binary across Private/Domain/Public profiles so
/// mTLS-authenticated QUIC (including FlClash Public TUN & iroh P2P ephemeral UDP) traverses cleanly.
pub fn build_service_program_firewall_netsh_args(service_exe: &Path) -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "add".to_string(),
        "rule".to_string(),
        format!("name={VELA_SERVICE_APP_FIREWALL_RULE_NAME}"),
        "dir=in".to_string(),
        "action=allow".to_string(),
        "protocol=UDP".to_string(),
        format!("program={}", service_exe.display()),
        "profile=private,domain,public".to_string(),
    ]
}

/// Minimal session descriptor extracted from `WTSEnumerateSessionsW` for pure-Rust selection logic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WtsSessionCandidate {
    pub session_id: u32,
    pub is_active: bool,
}

/// Selects the target interactive Windows session for spawning the privileged session agent:
/// 1. Prefers `active_console_session_id` when valid (`!= 0xFFFF_FFFF`) and active (or when
///    no enumerated session list is available).
/// 2. Otherwise falls back to the first `WTSActive` non-zero session (e.g. an active RDP session
///    while the physical console is disconnected).
/// 3. Finally falls back to `active_console_session_id` if valid (e.g. boot/pre-login lock screen).
pub fn select_target_interactive_session(
    active_console_session_id: u32,
    enumerated_sessions: &[WtsSessionCandidate],
) -> Option<u32> {
    let console_valid = active_console_session_id != INVALID_SESSION_ID;
    if console_valid
        && (enumerated_sessions.is_empty()
            || enumerated_sessions
                .iter()
                .any(|s| s.session_id == active_console_session_id && s.is_active))
    {
        return Some(active_console_session_id);
    }

    if let Some(active_rdp) = enumerated_sessions
        .iter()
        .find(|s| s.is_active && s.session_id != 0 && s.session_id != INVALID_SESSION_ID)
    {
        return Some(active_rdp.session_id);
    }

    console_valid.then_some(active_console_session_id)
}

/// Supervisor state-machine decision for managing the interactive `--session-agent` child process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceSessionDecision {
    /// SCM requested stop or shutdown; terminate any running child agent and exit cleanly.
    Stop,
    /// No interactive session is attached yet; terminate any stale child and sleep before retrying.
    WaitNoActiveSession { terminate_existing: bool },
    /// Existing child agent is alive and bound to the current active session; keep monitoring.
    KeepRunning { session_id: u32 },
    /// Spawn a new session agent in `session_id` (optionally stopping a previous session's agent).
    SpawnAgent {
        session_id: u32,
        terminate_existing: bool,
    },
}

/// Pure-Rust decision function driving the Session 0 Windows Service supervisor loop.
pub fn decide_service_session_action(
    stop_requested: bool,
    active_session_id: Option<u32>,
    running_agent_session_id: Option<u32>,
    agent_alive: bool,
) -> ServiceSessionDecision {
    if stop_requested {
        return ServiceSessionDecision::Stop;
    }

    let valid_active = active_session_id.filter(|&sid| sid != INVALID_SESSION_ID);
    let has_live_agent = agent_alive && running_agent_session_id.is_some();

    match valid_active {
        None => ServiceSessionDecision::WaitNoActiveSession {
            terminate_existing: has_live_agent,
        },
        Some(sid) => {
            if has_live_agent && running_agent_session_id == Some(sid) {
                ServiceSessionDecision::KeepRunning { session_id: sid }
            } else {
                ServiceSessionDecision::SpawnAgent {
                    session_id: sid,
                    terminate_existing: has_live_agent,
                }
            }
        }
    }
}

/// Returns `true` when the current process token runs as `NT AUTHORITY\SYSTEM` (`WinLocalSystemSid`).
/// Always returns `false` on non-Windows platforms.
pub fn is_running_as_system() -> bool {
    #[cfg(windows)]
    {
        windows_impl::is_running_as_system_win32()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Finite SCM crash-recovery restart delays (ms) for `VelaHostService` itself:
/// 1st failure -> restart after 5s, 2nd failure -> restart after 30s, 3rd+ -> stop (`SC_ACTION_NONE`).
pub const SERVICE_RECOVERY_RESET_PERIOD_SECS: u32 = 86_400;

pub fn service_recovery_delays_ms() -> [u32; 3] {
    [5_000, 30_000, 0]
}

/// Queries `VelaHostService` status via least-privilege SCM handles
/// (`SC_MANAGER_CONNECT` + `SERVICE_QUERY_STATUS`). Safe to call from unprivileged interactive
/// users on a background thread; NEVER call on the UI thread.
pub fn query_service_scm_status() -> crate::health::ScmServiceStatus {
    #[cfg(windows)]
    {
        windows_impl::query_service_scm_status_win32()
    }
    #[cfg(not(windows))]
    {
        crate::health::ScmServiceStatus::Unsupported
    }
}

/// Verified runtime privilege and WTS session identity for `vela-win`.
///
/// Security invariant (D1): `--session-agent` on the command line is NEVER treated as proof of
/// privilege. Elevated service-agent privileges (`effective_service_agent`) are derived strictly
/// from the real OS process token (`WinLocalSystemSid`) and verified WTS session ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentPrivilegeContext {
    pub cli_requested_session_agent: bool,
    pub running_as_system: bool,
    pub wts_session_id: Option<u32>,
    /// True strictly when the real process token is `LocalSystem` (never inferred from CLI flags).
    pub effective_service_agent: bool,
}

/// Validates `--session-agent` invocation against the real OS process token and WTS session ID.
///
/// - On Windows, passing `--session-agent` without a real `LocalSystem` token fails closed.
/// - On Windows, passing `--session-agent` inside Session 0 (`wts_session_id == Some(0)`) fails
///   closed because the interactive session agent must execute in a non-zero user WTS session.
/// - `effective_service_agent` is ALWAYS equal to `running_as_system` (never `cli_session_agent`).
pub fn resolve_agent_privilege_context(
    cli_session_agent: bool,
    running_as_system: bool,
    wts_session_id: Option<u32>,
    is_windows: bool,
) -> Result<AgentPrivilegeContext> {
    if cli_session_agent && is_windows {
        if !running_as_system {
            anyhow::bail!(
                "refusing --session-agent: real LocalSystem process token required (CLI flag is not a privilege proof)"
            );
        }
        if matches!(wts_session_id, Some(0) | Some(INVALID_SESSION_ID)) {
            anyhow::bail!(
                "refusing --session-agent inside non-interactive WTS session {:?}",
                wts_session_id
            );
        }
    }
    Ok(AgentPrivilegeContext {
        cli_requested_session_agent: cli_session_agent,
        running_as_system,
        wts_session_id,
        effective_service_agent: running_as_system,
    })
}

/// Returns the Windows Terminal Services session ID owning `pid` (`None` if unavailable or non-Windows).
pub fn process_session_id(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        windows_impl::process_session_id_win32(pid)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Returns `true` when `pid` still refers to a live OS process (`false` for dead/invalid PIDs).
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(windows)]
    {
        windows_impl::is_process_alive_win32(pid)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Installs (or updates) `VelaHostService` as a `LocalSystem` auto-start service, enables
/// `SoftwareSASGeneration = 3` for `SendSAS`, opens Windows Firewall inbound UDP `47890`,
/// and starts the service cleanly.
pub fn install_service(exe_path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::install_service_win32(exe_path)
    }
    #[cfg(not(windows))]
    {
        let _ = build_service_command_line(exe_path);
        anyhow::bail!("Windows service installation is only supported on Windows")
    }
}

/// Stops and removes `VelaHostService` cleanly from the Windows Service Control Manager.
pub fn uninstall_service() -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::uninstall_service_win32()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("Windows service uninstallation is only supported on Windows")
    }
}

/// Elevates the current Windows Host process (`--session-agent`, interactive host, or headless
/// host — never the passive companion viewer UI) to `HIGH_PRIORITY_CLASS` (13, never `REALTIME`)
/// and disables Windows 11 EcoQoS + background timer-resolution throttling so high-priority 3D
/// game threads (`Highest=10`) cannot starve capture, QUIC I/O, or input injection.
pub fn elevate_host_process_priority() {
    #[cfg(windows)]
    {
        windows_impl::elevate_host_process_priority_win32();
    }
}

/// Elevates the current Tokio runtime worker thread (`THREAD_PRIORITY_ABOVE_NORMAL`, effective
/// priority `14` under `HIGH_PRIORITY_CLASS`) so QUIC packet processing and keyboard/mouse/gamepad
/// input injection stay responsive under 99% CPU/GPU game loads without reaching `TimeCritical=15`.
pub fn elevate_realtime_io_thread_priority() {
    #[cfg(windows)]
    {
        windows_impl::elevate_realtime_io_thread_priority_win32();
    }
}

/// RAII thread-priority guard for the real-time DXGI capture & NVENC encoding thread.
///
/// Registers the thread with Windows MMCSS (`"Games"` first for higher Windows 11 scheduling
/// priority under 3D game load, falling back to `"Capture"`, and promoting to `AVRT_PRIORITY_HIGH`
/// via `AvSetMmThreadPriority`, reverting on `Drop`), falling back to `THREAD_PRIORITY_ABOVE_NORMAL`
/// when MMCSS is unavailable.
pub struct CaptureThreadPriorityGuard {
    #[cfg(windows)]
    mmcss_handle: Option<windows::Win32::Foundation::HANDLE>,
}

impl CaptureThreadPriorityGuard {
    pub fn enter() -> Self {
        #[cfg(windows)]
        {
            Self {
                mmcss_handle: windows_impl::enter_capture_thread_priority_win32(),
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    /// Registers a real-time audio/media thread with Windows MMCSS `"Pro Audio"` +
    /// `AVRT_PRIORITY_HIGH`, falling back to `THREAD_PRIORITY_ABOVE_NORMAL`.
    pub fn enter_pro_audio() -> Self {
        #[cfg(windows)]
        {
            Self {
                mmcss_handle: windows_impl::enter_mmcss_thread_priority_win32(&[
                    "Pro Audio",
                    "Audio",
                ]),
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for CaptureThreadPriorityGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.mmcss_handle.take() {
            windows_impl::leave_capture_thread_priority_win32(handle);
        }
    }
}

/// Coalescing settle window (`280ms`) for rapid WTS session-change bursts (`tscon` `type=2,4,1,7,8`)
/// so transient console detaches settle back onto the running session without killing `--session-agent`.
pub const WTS_SESSION_CHANGE_COALESCE_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(280);

/// Hard upper bound (`600ms`) on total WTS burst coalescing wait so continuous events cannot starve handoffs.
pub const WTS_SESSION_CHANGE_COALESCE_MAX_WAIT: std::time::Duration =
    std::time::Duration::from_millis(600);

/// Per-session rapid-respawn window (`2s`) used to detect tight crash loops in the *same* WTS session.
pub const SESSION_CRASH_THROTTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// Backoff delay (`1,500ms`) applied ONLY when the *same* WTS session respawns within [`SESSION_CRASH_THROTTLE_WINDOW`].
pub const SESSION_CRASH_THROTTLE_DELAY: std::time::Duration =
    std::time::Duration::from_millis(1_500);

/// Returns `true` strictly when `target_session_id` matches the previous spawned session ID AND
/// elapsed time since `prev_spawn_at` is under `min_interval`.
///
/// Cross-session handoffs (e.g. `Session 2 PreLogon -> Session 1 Interactive` after login or `tscon`)
/// NEVER suffer the `1,500ms` crash-throttle sleep!
pub fn should_throttle_session_respawn(
    last_spawn: Option<(u32, std::time::Instant)>,
    target_session_id: u32,
    now: std::time::Instant,
    min_interval: std::time::Duration,
) -> bool {
    matches!(
        last_spawn,
        Some((prev_sid, prev_at))
            if prev_sid == target_session_id && now.saturating_duration_since(prev_at) < min_interval
    )
}

/// Connects to the Windows Service Control Manager via `StartServiceCtrlDispatcherW` and runs
/// the `VelaHostService` Session 0 supervisor loop until stopped.
pub fn run_windows_service() -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::run_windows_service_win32()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("Windows service dispatcher is only supported on Windows")
    }
}

/// Keep the marker content and process identity intact during a same-session logon.
/// Commit the observed SID only after the OS accepts the protected DACL.
#[cfg(any(windows, test))]
fn refresh_marker_acl(
    applied: &mut Option<String>,
    current: Option<String>,
    force: bool,
    apply: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    if force || current != *applied {
        apply(&crate::config::service_state_sddl(current.as_deref()))?;
        *applied = current;
    }
    Ok(())
}

/// Named auto-reset event created by Session-0 `VelaHostService` with a `LocalSystem`+`Admins`
/// DACL so `--session-agent` (Session 1/2/3) can relay `SendSAS(FALSE)` into Session 0 where
/// Windows actually honors `sas.dll!SendSAS(FALSE)`.
pub const SESSION0_SAS_REQUEST_EVENT: &str = r"Global\VelaHostSasRequest";

/// Strict SDDL granting access ONLY to `LocalSystem` (`SY`) and `Built-in Administrators` (`BA`).
pub const SESSION0_SAS_EVENT_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";

/// Signals Session-0 `VelaHostService` to invoke `sas.dll!SendSAS(FALSE)` in Session 0.
pub fn signal_session0_sas_request() -> bool {
    #[cfg(windows)]
    {
        windows_impl::signal_named_event_win32(SESSION0_SAS_REQUEST_EVENT)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
pub(crate) use windows_impl::enumerate_wts_sessions;

/// Wake signal delivered to `vela-service-updater` by either a zero-data Win32 trigger event
/// (`Global\VelaServiceTriggerUpdate` / `Global\VelaServiceTriggerPrereleaseUpdate`) or a
/// periodic background poll timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceUpdateWake {
    pub trigger: crate::auto_update::AutoUpdateTrigger,
    pub prerelease_requested: bool,
}

/// Supervisor outcome reported back to `vela-service-updater` after a prepared update handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceUpdateHandoffOutcome {
    /// Supervisor swapped the binary cleanly and spawned `--complete-service-update`; updater exits.
    Applied,
    /// Supervisor apply/swap failed; `apply_ready_flag` and `prepared` are reset and updater stays alive.
    Failed,
    /// Service shutdown requested while awaiting supervisor handoff; updater exits cleanly.
    Stopped,
}

struct ServiceUpdateHandoffState<T> {
    prepared: Option<T>,
    in_flight: bool,
    last_outcome: Option<ServiceUpdateHandoffOutcome>,
    stopped: bool,
}

/// Thread-safe handoff bridge between `vela-service-updater` and the `VelaHostService` supervisor.
///
/// Prevents the updater thread from exiting permanently before `apply_prepared_service_update_and_handoff`
/// actually succeeds, resets `apply_ready_flag` and `prepared` deterministically on failure, and
/// wakes promptly on service shutdown so `thread::join()` never deadlocks.
pub struct ServiceUpdateHandoffBridge<T> {
    apply_ready_flag: std::sync::atomic::AtomicBool,
    state: std::sync::Mutex<ServiceUpdateHandoffState<T>>,
    cv: std::sync::Condvar,
}

impl<T> Default for ServiceUpdateHandoffBridge<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ServiceUpdateHandoffBridge<T> {
    pub fn new() -> Self {
        Self {
            apply_ready_flag: std::sync::atomic::AtomicBool::new(false),
            state: std::sync::Mutex::new(ServiceUpdateHandoffState {
                prepared: None,
                in_flight: false,
                last_outcome: None,
                stopped: false,
            }),
            cv: std::sync::Condvar::new(),
        }
    }

    pub fn is_apply_ready(&self) -> bool {
        self.apply_ready_flag
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn has_prepared(&self) -> bool {
        let guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.prepared.is_some()
    }

    /// Submits `prepared` to the supervisor, invokes `wake_supervisor()`, and waits until the
    /// supervisor confirms [`ServiceUpdateHandoffOutcome::Applied`], reports
    /// [`ServiceUpdateHandoffOutcome::Failed`], or signals shutdown.
    pub fn submit_and_wait(
        &self,
        prepared: T,
        stop_flag: &std::sync::atomic::AtomicBool,
        wake_supervisor: impl FnOnce(),
    ) -> ServiceUpdateHandoffOutcome {
        use std::sync::atomic::Ordering;

        {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if guard.stopped || stop_flag.load(Ordering::SeqCst) {
                return ServiceUpdateHandoffOutcome::Stopped;
            }
            guard.prepared = Some(prepared);
            guard.in_flight = true;
            guard.last_outcome = None;
            self.apply_ready_flag.store(true, Ordering::SeqCst);
        }
        wake_supervisor();

        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        loop {
            if let Some(outcome) = guard.last_outcome.take() {
                guard.in_flight = false;
                return outcome;
            }
            if guard.stopped || stop_flag.load(Ordering::SeqCst) {
                guard.prepared = None;
                guard.in_flight = false;
                self.apply_ready_flag.store(false, Ordering::SeqCst);
                return ServiceUpdateHandoffOutcome::Stopped;
            }
            let (next_guard, _) = match self
                .cv
                .wait_timeout(guard, std::time::Duration::from_millis(200))
            {
                Ok(res) => res,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard = next_guard;
        }
    }

    /// Fast-path check (`AtomicBool` only when idle) used by the supervisor loop to take a
    /// pending prepared update and atomically clear `apply_ready_flag`.
    pub fn take_pending(&self) -> Option<T> {
        use std::sync::atomic::Ordering;

        if !self.apply_ready_flag.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.apply_ready_flag.store(false, Ordering::SeqCst);
        guard.prepared.take()
    }

    /// Records the supervisor's apply result (`succeeded == true` -> `Applied`, `false` -> `Failed`),
    /// guarantees `apply_ready_flag` and `prepared` are reset, and wakes the waiting updater thread.
    pub fn complete_handoff(&self, succeeded: bool) {
        use std::sync::atomic::Ordering;

        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.prepared = None;
        guard.in_flight = false;
        self.apply_ready_flag.store(false, Ordering::SeqCst);
        guard.last_outcome = Some(if succeeded {
            ServiceUpdateHandoffOutcome::Applied
        } else {
            ServiceUpdateHandoffOutcome::Failed
        });
        self.cv.notify_all();
    }

    /// Cancels any pending/in-flight handoff during service shutdown and wakes the updater thread.
    pub fn cancel_and_stop(&self) {
        use std::sync::atomic::Ordering;

        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.stopped = true;
        guard.prepared = None;
        guard.in_flight = false;
        self.apply_ready_flag.store(false, Ordering::SeqCst);
        self.cv.notify_all();
    }
}

/// Cross-platform core driver for `vela-service-updater` coordinating with the supervisor via
/// [`ServiceUpdateHandoffBridge`].
///
/// Guarantees that a failed `apply_prepared_service_update_and_handoff` never kills the updater
/// thread: the loop stays alive, applies progressive retry backoff (`5m -> 15m -> 30m -> 60m`) on
/// transient check/download/handoff errors instead of sleeping 6 hours, dynamically re-reads the
/// active update channel (`Stable` 6h vs `Prerelease` 60m), and still responds immediately to
/// `UserRequested` trigger wakes.
#[allow(clippy::too_many_arguments)]
pub fn drive_service_auto_updater_loop<
    T,
    WaitFn,
    ChannelFn,
    AutoUpdateFn,
    PrepareFn,
    ActivityFn,
    PendingIdleFn,
    WakeSupFn,
    CleanupFn,
>(
    handoff: std::sync::Arc<ServiceUpdateHandoffBridge<T>>,
    stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    initial_delay: std::time::Duration,
    pending_idle_retry: std::time::Duration,
    mut current_update_channel: ChannelFn,
    mut wait_next_wake: WaitFn,
    mut is_auto_update_enabled: AutoUpdateFn,
    mut prepare_update: PrepareFn,
    mut query_activity: ActivityFn,
    mut on_wait_for_idle: PendingIdleFn,
    mut wake_supervisor: WakeSupFn,
    mut cleanup_staged: CleanupFn,
) where
    ChannelFn: FnMut() -> crate::config::UpdateChannel,
    WaitFn: FnMut(std::time::Duration, &std::sync::atomic::AtomicBool) -> Option<ServiceUpdateWake>,
    AutoUpdateFn: FnMut() -> bool,
    PrepareFn: FnMut(ServiceUpdateWake) -> crate::auto_update::ServiceUpdatePrepareOutcome<T>,
    ActivityFn: FnMut() -> (usize, u64),
    PendingIdleFn: FnMut(&T),
    WakeSupFn: FnMut(),
    CleanupFn: FnMut(T, bool),
{
    let mut first_wait = true;
    let mut cached_staged: Option<T> = None;
    let mut consecutive_failures: u32 = 0;

    loop {
        let wait_dur = if first_wait {
            first_wait = false;
            initial_delay
        } else if cached_staged.is_some() {
            pending_idle_retry
        } else {
            let channel = current_update_channel();
            crate::auto_update::next_service_update_wait(channel, consecutive_failures)
        };

        let Some(wake) = wait_next_wake(wait_dur, &stop_flag) else {
            break;
        };

        let auto_update_enabled = is_auto_update_enabled();
        if wake.trigger == crate::auto_update::AutoUpdateTrigger::BackgroundPoll
            && !auto_update_enabled
        {
            consecutive_failures = 0;
            if let Some(prev) = cached_staged.take() {
                cleanup_staged(prev, true);
            }
            continue;
        }

        if wake.prerelease_requested
            && let Some(prev) = cached_staged.take()
        {
            cleanup_staged(prev, false);
        }

        if cached_staged.is_none() {
            match prepare_update(wake) {
                crate::auto_update::ServiceUpdatePrepareOutcome::Prepared(prepared) => {
                    consecutive_failures = 0;
                    cached_staged = Some(prepared);
                }
                crate::auto_update::ServiceUpdatePrepareOutcome::UpToDate => {
                    consecutive_failures = 0;
                    continue;
                }
                crate::auto_update::ServiceUpdatePrepareOutcome::TransientError => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let next_wait = crate::auto_update::next_service_update_wait(
                        current_update_channel(),
                        consecutive_failures,
                    );
                    tracing::warn!(
                        "Service auto-update prepare failed (consecutive_failures={consecutive_failures}); next retry in {}s",
                        next_wait.as_secs()
                    );
                    continue;
                }
            }
        }

        if let Some(ref prepared) = cached_staged {
            let (active_clients, idle_secs) = query_activity();
            let decision = crate::auto_update::decide_service_auto_update_action(
                wake.trigger,
                auto_update_enabled,
                active_clients,
                idle_secs,
                true,
                true,
            );
            match decision {
                crate::auto_update::AutoUpdateDecision::WaitForIdle => {
                    on_wait_for_idle(prepared);
                }
                crate::auto_update::AutoUpdateDecision::ApplySilentPortable => {
                    if let Some(to_apply) = cached_staged.take() {
                        match handoff.submit_and_wait(to_apply, &stop_flag, &mut wake_supervisor) {
                            ServiceUpdateHandoffOutcome::Applied
                            | ServiceUpdateHandoffOutcome::Stopped => break,
                            ServiceUpdateHandoffOutcome::Failed => {
                                // Supervisor reset `apply_ready_flag` and `prepared`; remain alive
                                // and schedule progressive retry backoff instead of sleeping 6h.
                                consecutive_failures = consecutive_failures.saturating_add(1);
                                let next_wait = crate::auto_update::next_service_update_wait(
                                    current_update_channel(),
                                    consecutive_failures,
                                );
                                tracing::warn!(
                                    "Service update handoff failed (consecutive_failures={consecutive_failures}); next retry in {}s",
                                    next_wait.as_secs()
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(leftover) = cached_staged.take() {
        cleanup_staged(leftover, false);
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        COMPLETE_SERVICE_UPDATE_FLAG, SERVICE_TRIGGER_PRERELEASE_UPDATE_EVENT_NAME,
        SERVICE_TRIGGER_UPDATE_EVENT_NAME, SESSION_AGENT_GRACEFUL_SHUTDOWN_MS,
        SESSION_CRASH_THROTTLE_DELAY, SESSION_CRASH_THROTTLE_WINDOW, SOFTWARE_SAS_GENERATION_ALL,
        SOFTWARE_SAS_POLICY_SUBKEY, SOFTWARE_SAS_POLICY_VALUE, SecurityEventAclTracker,
        ServiceSessionDecision, ServiceUpdateHandoffBridge, ServiceUpdateWake,
        VELA_FIREWALL_RULE_NAME, VELA_SERVICE_APP_FIREWALL_RULE_NAME, VELA_SERVICE_DESCRIPTION,
        VELA_SERVICE_DISPLAY, VELA_SERVICE_NAME, WTS_SESSION_CHANGE_COALESCE_MAX_WAIT,
        WTS_SESSION_CHANGE_COALESCE_WINDOW, WtsSessionCandidate, build_firewall_netsh_args,
        build_service_command_line, build_service_program_firewall_netsh_args,
        build_session_agent_command_line, decide_service_session_action,
        drive_service_auto_updater_loop, is_safe_service_binary_path,
        resolve_service_update_channel, resolve_service_update_channel_for_trigger,
        select_target_interactive_session, session_agent_stop_event_name,
        should_throttle_session_respawn, staged_service_dir, staged_service_exe_path,
        system32_executable_path,
    };
    use crate::{auto_update, config, updater};
    use anyhow::{Context, Result, ensure};
    use std::ffi::c_void;
    use std::io::Write as _;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::time::{Duration, Instant};
    use tracing::{error, info, warn};
    use vela_protocol::DEFAULT_PORT;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED,
        ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS,
        ERROR_SERVICE_NOT_ACTIVE, ERROR_SUCCESS, HANDLE, NO_ERROR, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Security::{
        CreateWellKnownSid, DuplicateTokenEx, EqualSid, GetTokenInformation, PSID,
        SECURITY_MAX_SID_SIZE, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS,
        TOKEN_QUERY, TOKEN_USER, TokenPrimary, TokenSessionId, TokenUser, WinLocalSystemSid,
    };
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive,
        WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId,
    };
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
        CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
        RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_NONE, SC_ACTION_RESTART, SC_HANDLE,
        SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SERVICE_ACCEPT_SESSIONCHANGE,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
        SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTINUE_PENDING,
        SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
        SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW,
        SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE,
        SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
        SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
    };
    use windows::Win32::System::Threading::{
        AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
        AvSetMmThreadPriority, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateEventW,
        CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread,
        GetExitCodeProcess, HIGH_PRIORITY_CLASS, OpenProcessToken, PROCESS_INFORMATION,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, ResetEvent, STARTUPINFOW, SetEvent, SetPriorityClass,
        SetProcessInformation, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, TerminateProcess,
        WaitForMultipleObjects, WaitForSingleObject,
    };
    use windows::core::{HRESULT, PCWSTR, PWSTR};

    static SERVICE_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
    static MARKER_ACL_REFRESH: AtomicBool = AtomicBool::new(false);
    static SESSION_CHANGE_SIGNALED: AtomicBool = AtomicBool::new(false);
    static SERVICE_STATUS_HANDLE_RAW: AtomicIsize = AtomicIsize::new(0);
    static SERVICE_SUPERVISOR_WAKE_EVENT_RAW: AtomicIsize = AtomicIsize::new(0);

    fn signal_supervisor_wake_event() {
        let raw = SERVICE_SUPERVISOR_WAKE_EVENT_RAW.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = SetEvent(HANDLE(raw as *mut c_void));
            }
        }
    }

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

    struct ScHandleGuard(SC_HANDLE);

    impl Drop for ScHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseServiceHandle(self.0);
                }
            }
        }
    }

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

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn current_session_id_win32() -> Option<u32> {
        process_session_id_win32(unsafe { GetCurrentProcessId() })
    }

    pub fn process_session_id_win32(pid: u32) -> Option<u32> {
        let mut sid = 0u32;
        unsafe { ProcessIdToSessionId(pid, &mut sid) }
            .ok()
            .map(|()| sid)
    }

    pub fn is_process_alive_win32(pid: u32) -> bool {
        use windows::Win32::Foundation::STILL_ACTIVE;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let _guard = HandleGuard(handle);
        let mut exit_code: u32 = 0;
        if unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_err() {
            return false;
        }
        exit_code == STILL_ACTIVE.0 as u32
    }

    fn create_session_stop_event_win32(session_id: u32) -> Result<HandleGuard> {
        let name = session_agent_stop_event_name(session_id);
        let name_w = to_wide_null(&name);
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::from_raw(name_w.as_ptr())) }
            .with_context(|| format!("CreateEventW({name}) failed"))?;
        Ok(HandleGuard(handle))
    }

    pub fn open_current_session_stop_event_win32() -> Option<(u32, HANDLE)> {
        let sid = current_session_id_win32()?;
        let name = session_agent_stop_event_name(sid);
        let name_w = to_wide_null(&name);
        let handle =
            unsafe { CreateEventW(None, true, false, PCWSTR::from_raw(name_w.as_ptr())) }.ok()?;
        Some((sid, handle))
    }

    fn create_acl_auto_reset_event(name: &str, sddl: &str) -> Option<HANDLE> {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

        let sddl_w = to_wide_null(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR::from_raw(sddl_w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .is_err()
        {
            return None;
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let name_w = to_wide_null(name);
        let res =
            unsafe { CreateEventW(Some(&sa), false, false, PCWSTR::from_raw(name_w.as_ptr())) };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        res.ok()
    }

    pub fn create_current_session_security_events_win32() -> Option<(HANDLE, HANDLE, Option<String>)>
    {
        let sid = current_session_id_win32()?;
        let user_sid = config::active_interactive_user_sid();
        let sddl = config::service_command_event_sddl(user_sid.as_deref());
        let rot_name = super::session_agent_rotate_token_event_name(sid);
        let rev_name = super::session_agent_revoke_peers_event_name(sid);
        let rot = create_acl_auto_reset_event(&rot_name, &sddl)?;
        let Some(rev) = create_acl_auto_reset_event(&rev_name, &sddl) else {
            unsafe {
                let _ = CloseHandle(rot);
            }
            return None;
        };
        Some((rot, rev, user_sid))
    }

    fn apply_kernel_object_dacl_from_sddl_win32(handle: HANDLE, sddl: &str) -> Result<()> {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            SE_KERNEL_OBJECT, SetSecurityInfo,
        };
        use windows::Win32::Security::{
            ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        };
        use windows::core::BOOL;

        ensure!(!handle.is_invalid(), "invalid kernel event handle");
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
        struct SdGuard(HLOCAL);
        impl Drop for SdGuard {
            fn drop(&mut self) {
                if !self.0.0.is_null() {
                    unsafe {
                        let _ = LocalFree(Some(self.0));
                    }
                }
            }
        }
        let _sd_guard = SdGuard(HLOCAL(sd.0));

        let mut dacl_present = BOOL(0);
        let mut dacl_defaulted = BOOL(0);
        let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl_ptr, &mut dacl_defaulted)
        }
        .context("GetSecurityDescriptorDacl failed")?;
        ensure!(
            dacl_present.as_bool() && !dacl_ptr.is_null(),
            "parsed event SDDL '{sddl}' did not yield a valid DACL"
        );

        let rc = unsafe {
            SetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl_ptr as *const ACL),
                None,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                rc.0,
            )))
            .context("SetSecurityInfo failed while updating security event DACL");
        }
        Ok(())
    }

    pub fn update_session_security_events_dacl_win32(
        rotate_handle: Option<HANDLE>,
        revoke_handle: Option<HANDLE>,
        disconnect_handle: Option<HANDLE>,
        sddl: &str,
    ) -> Result<()> {
        if let Some(handle) = rotate_handle {
            apply_kernel_object_dacl_from_sddl_win32(handle, sddl)
                .context("failed to update RotateToken event DACL")?;
        }
        if let Some(handle) = revoke_handle {
            apply_kernel_object_dacl_from_sddl_win32(handle, sddl)
                .context("failed to update RevokePeers event DACL")?;
        }
        if let Some(handle) = disconnect_handle {
            apply_kernel_object_dacl_from_sddl_win32(handle, sddl)
                .context("failed to update Disconnect event DACL")?;
        }
        Ok(())
    }

    pub fn create_current_session_disconnect_event_win32() -> Option<HANDLE> {
        let sid = current_session_id_win32()?;
        let user_sid = config::active_interactive_user_sid();
        let sddl = config::service_command_event_sddl(user_sid.as_deref());
        let name = super::session_agent_disconnect_event_name(sid);
        create_acl_auto_reset_event(&name, &sddl)
    }

    pub fn signal_named_event_win32(name: &str) -> bool {
        use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
        let name_w = to_wide_null(name);
        let Ok(h) =
            (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR::from_raw(name_w.as_ptr())) })
        else {
            return false;
        };
        let ok = unsafe { SetEvent(h) }.is_ok();
        unsafe {
            let _ = CloseHandle(h);
        }
        ok
    }

    pub fn signal_session_security_event_win32(name_fn: fn(u32) -> String) -> bool {
        let Some(sid) = current_session_id_win32() else {
            return false;
        };
        let name = name_fn(sid);
        signal_named_event_win32(&name)
    }

    pub fn elevate_host_process_priority_win32() {
        let proc_handle = unsafe { GetCurrentProcess() };
        let high_ok = unsafe { SetPriorityClass(proc_handle, HIGH_PRIORITY_CLASS) }.is_ok();

        // Disable Windows 11 EcoQoS (`EXECUTION_SPEED`) and background timer-resolution throttling
        // (`IGNORE_TIMER_RESOLUTION`) so windowless `--session-agent` processes retain sub-ms
        // `CreateWaitableTimerExW` pacing and full CPU scheduling under 3D game load.
        let full_mask = PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let full_state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: full_mask,
            StateMask: 0,
        };
        let (eco_disabled, timer_throttle_disabled) = if unsafe {
            SetProcessInformation(
                proc_handle,
                ProcessPowerThrottling,
                (&full_state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .is_ok()
        {
            (true, true)
        } else {
            let eco_only = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: 0,
            };
            let eco_ok = unsafe {
                SetProcessInformation(
                    proc_handle,
                    ProcessPowerThrottling,
                    (&eco_only as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
            }
            .is_ok();
            (eco_ok, false)
        };

        static LOGGED_ONCE: AtomicBool = AtomicBool::new(false);
        if !LOGGED_ONCE.swap(true, Ordering::Relaxed) {
            info!(
                "Host process scheduling configured (high_priority={high_ok}, eco_qos_disabled={eco_disabled}, timer_throttling_disabled={timer_throttle_disabled})"
            );
        } else {
            tracing::debug!(
                "Host process scheduling re-confirmed (high_priority={high_ok}, eco_qos_disabled={eco_disabled}, timer_throttling_disabled={timer_throttle_disabled})"
            );
        }
    }

    pub fn elevate_realtime_io_thread_priority_win32() {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }

    pub fn enter_mmcss_thread_priority_win32(task_names: &[&str]) -> Option<HANDLE> {
        for &task in task_names {
            let task_name = to_wide_null(task);
            let mut task_index: u32 = 0;
            if let Ok(handle) = unsafe {
                AvSetMmThreadCharacteristicsW(PCWSTR::from_raw(task_name.as_ptr()), &mut task_index)
            } && !handle.is_invalid()
            {
                unsafe {
                    let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH);
                }
                return Some(handle);
            }
        }
        // Fallback when MMCSS (`avrt.dll`) is unavailable (e.g. headless Windows Server).
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        None
    }

    pub fn enter_capture_thread_priority_win32() -> Option<HANDLE> {
        // Prefer MMCSS "Games" (Scheduling Category: High, GPU Priority: 8) over "Capture"
        // (Scheduling Category: Medium) so DXGI capture + NVENC encoding stay scheduled smoothly
        // alongside CPU/GPU-saturated 3D games, falling back cleanly to "Capture".
        enter_mmcss_thread_priority_win32(&["Games", "Capture"])
    }

    pub fn leave_capture_thread_priority_win32(handle: HANDLE) {
        if !handle.is_invalid() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(handle);
            }
        }
    }

    pub fn is_running_as_system_win32() -> bool {
        static IS_SYSTEM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *IS_SYSTEM.get_or_init(query_is_running_as_system_win32)
    }

    fn query_is_running_as_system_win32() -> bool {
        let mut token = HANDLE::default();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return false;
        }

        let mut buf = vec![0u8; needed as usize];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr() as *mut c_void),
                needed,
                &mut needed,
            )
        }
        .is_err()
        {
            return false;
        }

        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sys_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut sys_sid_len = sys_sid.len() as u32;
        if unsafe {
            CreateWellKnownSid(
                WinLocalSystemSid,
                None,
                Some(PSID(sys_sid.as_mut_ptr() as *mut c_void)),
                &mut sys_sid_len,
            )
        }
        .is_err()
        {
            return false;
        }

        unsafe {
            EqualSid(
                token_user.User.Sid,
                PSID(sys_sid.as_mut_ptr() as *mut c_void),
            )
        }
        .is_ok()
    }

    fn set_software_sas_policy() -> Result<()> {
        let subkey_wide = to_wide_null(SOFTWARE_SAS_POLICY_SUBKEY);
        let value_wide = to_wide_null(SOFTWARE_SAS_POLICY_VALUE);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(subkey_wide.as_ptr()),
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
            .context("RegCreateKeyExW failed for HKLM Policies\\System");
        }
        let _guard = RegKeyGuard(hkey);

        let dword_bytes = SOFTWARE_SAS_GENERATION_ALL.to_le_bytes();
        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR::from_raw(value_wide.as_ptr()),
                None,
                REG_DWORD,
                Some(&dword_bytes),
            )
        };
        if set_status != ERROR_SUCCESS {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                set_status.0,
            )))
            .context("RegSetValueExW failed for SoftwareSASGeneration");
        }
        Ok(())
    }

    fn configure_windows_firewall(allow: bool) {
        let netsh_exe = system32_executable_path("netsh.exe");
        // Always delete any previous rules with the same names first to avoid duplicate entries.
        for rule_name in [VELA_FIREWALL_RULE_NAME, VELA_SERVICE_APP_FIREWALL_RULE_NAME] {
            let delete_res = Command::new(&netsh_exe)
                .args([
                    "advfirewall",
                    "firewall",
                    "delete",
                    "rule",
                    &format!("name={rule_name}"),
                ])
                .creation_flags(CREATE_NO_WINDOW.0)
                .output();
            if let Err(err) = delete_res {
                warn!(
                    "{} firewall delete rule '{rule_name}' failed to execute: {err}",
                    netsh_exe.display()
                );
                return;
            }
        }

        if allow {
            let port_args = build_firewall_netsh_args(DEFAULT_PORT);
            let app_exe = staged_service_exe_path();
            let app_args = build_service_program_firewall_netsh_args(&app_exe);
            for (label, add_args) in [
                (VELA_FIREWALL_RULE_NAME, port_args),
                (VELA_SERVICE_APP_FIREWALL_RULE_NAME, app_args),
            ] {
                match Command::new(&netsh_exe)
                    .args(&add_args)
                    .creation_flags(CREATE_NO_WINDOW.0)
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        info!("Configured Windows Firewall rule '{label}'");
                    }
                    Ok(out) => {
                        warn!(
                            "netsh firewall add rule '{label}' exited with status {:?}: {}",
                            out.status.code(),
                            String::from_utf8_lossy(&out.stderr).trim()
                        );
                    }
                    Err(err) => {
                        warn!(
                            "{} firewall add rule '{label}' failed to execute: {err}",
                            netsh_exe.display()
                        );
                    }
                }
            }
        }
    }

    fn paths_same_location(a: &Path, b: &Path) -> bool {
        let norm = |p: &Path| {
            std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.to_path_buf())
                .to_string_lossy()
                .replace('/', "\\")
                .trim_start_matches(r"\\?\")
                .to_ascii_lowercase()
        };
        norm(a) == norm(b)
    }

    fn stop_service_if_running(scm: SC_HANDLE) {
        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let Ok(raw_svc) = (unsafe {
            OpenServiceW(
                scm,
                PCWSTR::from_raw(name_wide.as_ptr()),
                SERVICE_ALL_ACCESS,
            )
        }) else {
            return;
        };
        let svc = ScHandleGuard(raw_svc);
        let mut status = SERVICE_STATUS::default();
        if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }.is_ok() {
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                if unsafe { QueryServiceStatus(svc.0, &mut status) }.is_ok()
                    && status.dwCurrentState == SERVICE_STOPPED
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    fn stage_service_binary(source_exe: &Path) -> Result<PathBuf> {
        let target_dir = staged_service_dir();
        let target_exe = staged_service_exe_path();
        ensure!(
            is_safe_service_binary_path(&target_exe),
            "refusing unsafe LocalSystem service path: {}",
            target_exe.display()
        );

        std::fs::create_dir_all(&target_dir).with_context(|| {
            format!(
                "failed to create protected service dir {}",
                target_dir.display()
            )
        })?;
        config::harden_path_dacl(&target_dir, config::SDDL_PROGRAM_FILES_BIN)
            .context("failed to lock down %ProgramFiles%\\Vela DACL")?;

        if !paths_same_location(source_exe, &target_exe) {
            let tmp_exe = config::generate_hardened_temp_path(&target_exe);
            std::fs::copy(source_exe, &tmp_exe).with_context(|| {
                format!(
                    "failed to stage service binary {} -> {}",
                    source_exe.display(),
                    tmp_exe.display()
                )
            })?;
            if let Err(err) = config::harden_path_dacl(&tmp_exe, config::SDDL_PROGRAM_FILES_BIN) {
                let _ = std::fs::remove_file(&tmp_exe);
                return Err(err).context("failed to apply DACL to staged service binary");
            }
            let tmp_w = to_wide_null(&tmp_exe.to_string_lossy());
            let dst_w = to_wide_null(&target_exe.to_string_lossy());
            if let Err(err) = unsafe {
                MoveFileExW(
                    PCWSTR::from_raw(tmp_w.as_ptr()),
                    PCWSTR::from_raw(dst_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } {
                let _ = std::fs::remove_file(&tmp_exe);
                return Err(err).with_context(|| {
                    format!(
                        "failed to move staged service binary into {}",
                        target_exe.display()
                    )
                });
            }
        }

        config::harden_path_dacl(&target_exe, config::SDDL_PROGRAM_FILES_BIN)
            .context("failed to enforce protected DACL on staged service binary")?;
        Ok(target_exe)
    }

    fn cleanup_staged_service_binary() {
        let target_exe = staged_service_exe_path();
        if target_exe.exists() && std::fs::remove_file(&target_exe).is_err() {
            let target_w = to_wide_null(&target_exe.to_string_lossy());
            unsafe {
                let _ = MoveFileExW(
                    PCWSTR::from_raw(target_w.as_ptr()),
                    PCWSTR::null(),
                    MOVEFILE_DELAY_UNTIL_REBOOT,
                );
            }
        }
        let target_dir = staged_service_dir();
        let _ = std::fs::remove_dir(&target_dir);
    }

    pub fn install_service_win32(exe_path: &Path) -> Result<()> {
        let scm_raw =
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .context("OpenSCManagerW failed (Administrator privileges required)")?;
        let scm = ScHandleGuard(scm_raw);

        // Stop any running instance first so the staged `%ProgramFiles%\Vela\vela-win.exe` binary
        // can be upgraded atomically without sharing violations.
        if !paths_same_location(exe_path, &staged_service_exe_path()) {
            stop_service_if_running(scm.0);
        }

        // Harden `%ProgramData%\Vela` and `%ProgramData%\Vela\certs` before starting LocalSystem.
        config::ensure_program_data_certs_hardened()
            .context("failed to harden %ProgramData%\\Vela DACLs")?;

        // Never point LocalSystem at user-writable `{localappdata}\Programs\Vela`; always stage
        // into `%ProgramFiles%\Vela\vela-win.exe` with SYSTEM/Admin write + Users read-execute.
        let staged_exe = stage_service_binary(exe_path)?;

        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let display_wide = to_wide_null(VELA_SERVICE_DISPLAY);
        let bin_cmd = build_service_command_line(&staged_exe);
        let bin_wide = to_wide_null(&bin_cmd);

        let svc = match unsafe {
            CreateServiceW(
                scm.0,
                PCWSTR::from_raw(name_wide.as_ptr()),
                PCWSTR::from_raw(display_wide.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR::from_raw(bin_wide.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(), // LocalSystem
                PCWSTR::null(),
            )
        } {
            Ok(handle) => ScHandleGuard(handle),
            Err(err) if err.code() == HRESULT::from_win32(ERROR_SERVICE_EXISTS.0) => {
                let existing = unsafe {
                    OpenServiceW(
                        scm.0,
                        PCWSTR::from_raw(name_wide.as_ptr()),
                        SERVICE_ALL_ACCESS,
                    )
                }
                .context("OpenServiceW failed for existing VelaHostService")?;
                let guard = ScHandleGuard(existing);
                unsafe {
                    ChangeServiceConfigW(
                        guard.0,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR::from_raw(bin_wide.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::from_raw(display_wide.as_ptr()),
                    )
                }
                .context("ChangeServiceConfigW failed for existing VelaHostService")?;
                guard
            }
            Err(err) => return Err(err).context("CreateServiceW failed for VelaHostService"),
        };

        let mut desc_wide = to_wide_null(VELA_SERVICE_DESCRIPTION);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_wide.as_mut_ptr()),
        };
        let _ = unsafe {
            ChangeServiceConfig2W(
                svc.0,
                SERVICE_CONFIG_DESCRIPTION,
                Some(&desc as *const SERVICE_DESCRIPTIONW as *const c_void),
            )
        };
        // Finite crash recovery strictly for VelaHostService itself (5s restart, 30s restart, then stop).
        configure_service_recovery_actions(svc.0);

        set_software_sas_policy()?;
        configure_windows_firewall(true);

        match unsafe { StartServiceW(svc.0, None) } {
            Ok(()) => info!("Installed and started {VELA_SERVICE_NAME} ({bin_cmd})"),
            Err(err) if err.code() == HRESULT::from_win32(ERROR_SERVICE_ALREADY_RUNNING.0) => {
                info!("{VELA_SERVICE_NAME} is already running (config updated: {bin_cmd})");
            }
            Err(err) => return Err(err).context("StartServiceW failed for VelaHostService"),
        }

        Ok(())
    }

    pub fn uninstall_service_win32() -> Result<()> {
        let scm_raw =
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .context("OpenSCManagerW failed (Administrator privileges required)")?;
        let scm = ScHandleGuard(scm_raw);

        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let svc = match unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR::from_raw(name_wide.as_ptr()),
                SERVICE_ALL_ACCESS,
            )
        } {
            Ok(handle) => ScHandleGuard(handle),
            Err(err) if err.code() == HRESULT::from_win32(ERROR_SERVICE_DOES_NOT_EXIST.0) => {
                configure_windows_firewall(false);
                cleanup_staged_service_binary();
                return Ok(());
            }
            Err(err) => return Err(err).context("OpenServiceW failed for VelaHostService"),
        };

        let mut status = SERVICE_STATUS::default();
        match unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) } {
            Ok(()) => {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if unsafe { QueryServiceStatus(svc.0, &mut status) }.is_ok()
                        && status.dwCurrentState == SERVICE_STOPPED
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            Err(err) if err.code() == HRESULT::from_win32(ERROR_SERVICE_NOT_ACTIVE.0) => {}
            Err(err) => {
                warn!("ControlService(STOP) returned warning: {err}");
            }
        }

        unsafe { DeleteService(svc.0) }.context("DeleteService failed for VelaHostService")?;
        configure_windows_firewall(false);
        cleanup_staged_service_binary();
        info!("Uninstalled {VELA_SERVICE_NAME}");
        Ok(())
    }

    fn report_service_status(
        handle: SERVICE_STATUS_HANDLE,
        state: SERVICE_STATUS_CURRENT_STATE,
        exit_code: u32,
        wait_hint_ms: u32,
    ) {
        if handle.is_invalid() {
            return;
        }
        let controls_accepted = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls_accepted,
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        unsafe {
            let _ = SetServiceStatus(handle, &status);
        }
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                SERVICE_STOP_REQUESTED.store(true, Ordering::SeqCst);
                signal_supervisor_wake_event();
                let raw = SERVICE_STATUS_HANDLE_RAW.load(Ordering::SeqCst);
                let handle = SERVICE_STATUS_HANDLE(raw as *mut c_void);
                report_service_status(handle, SERVICE_STOP_PENDING, NO_ERROR.0, 4000);
                NO_ERROR.0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                use windows::Win32::UI::WindowsAndMessaging::{
                    WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
                };
                // Keep the repair request latched through burst coalescing.
                if matches!(
                    event_type,
                    WTS_CONSOLE_CONNECT
                        | WTS_REMOTE_CONNECT
                        | WTS_SESSION_LOGON
                        | WTS_SESSION_UNLOCK
                ) {
                    MARKER_ACL_REFRESH.store(true, Ordering::Release);
                }
                SESSION_CHANGE_SIGNALED.store(true, Ordering::SeqCst);
                signal_supervisor_wake_event();
                info!("SCM session change event received (type={event_type})");
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    fn query_active_interactive_session() -> Option<u32> {
        let console_sid = unsafe { WTSGetActiveConsoleSessionId() };
        select_target_interactive_session(console_sid, &enumerate_wts_sessions())
    }

    pub(crate) fn enumerate_wts_sessions() -> Vec<WtsSessionCandidate> {
        let mut sessions_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        let mut candidates = Vec::new();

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
                    candidates.push(WtsSessionCandidate {
                        session_id: entry.SessionId,
                        is_active: entry.State == WTSActive,
                    });
                }
            }
            if !sessions_ptr.is_null() {
                unsafe {
                    WTSFreeMemory(sessions_ptr as *mut c_void);
                }
            }
        }

        candidates
    }

    pub fn query_service_scm_status_win32() -> crate::health::ScmServiceStatus {
        use crate::health::ScmServiceStatus;
        let scm_raw =
            match unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) } {
                Ok(h) => h,
                Err(err) => {
                    return if err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
                        ScmServiceStatus::AccessDenied
                    } else {
                        ScmServiceStatus::QueryError
                    };
                }
            };
        let scm = ScHandleGuard(scm_raw);
        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let svc_raw = match unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR::from_raw(name_wide.as_ptr()),
                SERVICE_QUERY_STATUS,
            )
        } {
            Ok(h) => h,
            Err(err) => {
                return if err.code() == HRESULT::from_win32(ERROR_SERVICE_DOES_NOT_EXIST.0) {
                    ScmServiceStatus::NotInstalled
                } else if err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
                    ScmServiceStatus::AccessDenied
                } else {
                    ScmServiceStatus::QueryError
                };
            }
        };
        let svc = ScHandleGuard(svc_raw);
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(svc.0, &mut status) }.is_err() {
            return ScmServiceStatus::QueryError;
        }
        match status.dwCurrentState {
            SERVICE_RUNNING => ScmServiceStatus::Running,
            SERVICE_START_PENDING => ScmServiceStatus::StartPending,
            SERVICE_STOP_PENDING => ScmServiceStatus::StopPending,
            SERVICE_STOPPED => ScmServiceStatus::Stopped,
            SERVICE_PAUSED | SERVICE_PAUSE_PENDING | SERVICE_CONTINUE_PENDING => {
                ScmServiceStatus::Paused
            }
            _ => ScmServiceStatus::QueryError,
        }
    }

    fn configure_service_recovery_actions(svc: SC_HANDLE) {
        let delays = super::service_recovery_delays_ms();
        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: delays[0],
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: delays[1],
            },
            SC_ACTION {
                Type: SC_ACTION_NONE,
                Delay: delays[2],
            },
        ];
        let failure_actions = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: super::SERVICE_RECOVERY_RESET_PERIOD_SECS,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        if let Err(err) = unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some(&failure_actions as *const SERVICE_FAILURE_ACTIONSW as *const c_void),
            )
        } {
            warn!("ChangeServiceConfig2W(FAILURE_ACTIONS) failed: {err}");
        }
    }

    fn spawn_system_session_agent(
        exe_path: &Path,
        target_session_id: u32,
    ) -> Result<(HandleGuard, HandleGuard, u32)> {
        let stop_event = create_session_stop_event_win32(target_session_id)?;
        unsafe {
            let _ = ResetEvent(stop_event.0);
        }

        let mut proc_token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut proc_token) }
            .context("OpenProcessToken failed for LocalSystem service")?;
        let proc_token_guard = HandleGuard(proc_token);

        let mut dup_token = HANDLE::default();
        unsafe {
            DuplicateTokenEx(
                proc_token_guard.0,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut dup_token,
            )
        }
        .context("DuplicateTokenEx failed for session agent token")?;
        let dup_token_guard = HandleGuard(dup_token);

        unsafe {
            SetTokenInformation(
                dup_token_guard.0,
                TokenSessionId,
                &target_session_id as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
        }
        .with_context(|| {
            format!("SetTokenInformation(TokenSessionId={target_session_id}) failed")
        })?;

        // Security boundary (WIN-F1): NEVER inherit an interactive user's HKCU\Environment block
        // via CreateEnvironmentBlock(user_token) into a LocalSystem process! Pass `None` so
        // `--session-agent` inherits only LocalSystem's clean Session 0 system environment and
        // resolves user-profile paths strictly via WTSQueryUserToken + SHGetKnownFolderPath.
        let mut desktop_wide = to_wide_null(r"winsta0\default");
        let cmd_line = build_session_agent_command_line(exe_path);
        let mut cmd_wide = to_wide_null(&cmd_line);

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop_wide.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let creation_flags = CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS;

        unsafe {
            CreateProcessAsUserW(
                Some(dup_token_guard.0),
                PCWSTR::null(),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                creation_flags,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        }
        .with_context(|| {
            format!("CreateProcessAsUserW failed for session {target_session_id} ({cmd_line})")
        })?;

        if !pi.hThread.is_invalid() {
            unsafe {
                let _ = CloseHandle(pi.hThread);
            }
        }
        info!(
            "Spawned privileged session agent pid={} in Windows session {} (sanitized LocalSystem env)",
            pi.dwProcessId, target_session_id,
        );
        Ok((HandleGuard(pi.hProcess), stop_event, pi.dwProcessId))
    }

    fn terminate_child(child: &mut Option<(u32, HandleGuard, HandleGuard)>) {
        if let Some((sid, handle, stop_event)) = child.take() {
            unsafe {
                if WaitForSingleObject(handle.0, 0) == WAIT_OBJECT_0 {
                    let mut exit_code: u32 = 0;
                    let _ = GetExitCodeProcess(handle.0, &mut exit_code);
                    if exit_code == 0 {
                        info!(
                            "Session agent for Windows session {sid} had already exited (exit_code=0)"
                        );
                    } else {
                        error!(
                            "Session agent for Windows session {sid} terminated unexpectedly (exit_code=0x{exit_code:08X})"
                        );
                    }
                    return;
                }
                info!("Requesting graceful shutdown of session agent for Windows session {sid}");
                let _ = SetEvent(stop_event.0);
                let wait = WaitForSingleObject(handle.0, SESSION_AGENT_GRACEFUL_SHUTDOWN_MS);
                if wait == WAIT_OBJECT_0 {
                    let mut exit_code: u32 = 0;
                    let _ = GetExitCodeProcess(handle.0, &mut exit_code);
                    if exit_code == 0 {
                        info!("Session agent for Windows session {sid} exited cleanly");
                    } else {
                        error!(
                            "Session agent for Windows session {sid} exited with non-zero code 0x{exit_code:08X}"
                        );
                    }
                } else {
                    warn!(
                        "Session agent for Windows session {sid} did not exit within {}ms; falling back to TerminateProcess",
                        SESSION_AGENT_GRACEFUL_SHUTDOWN_MS
                    );
                    let _ = TerminateProcess(handle.0, 0);
                    let _ = WaitForSingleObject(handle.0, 2000);
                }
            }
        }
    }

    struct PreparedServiceUpdate {
        manifest: updater::WindowsReleaseManifest,
        staged_exe_path: PathBuf,
    }

    fn query_service_activity_for_update(service_started_at: Instant) -> (usize, u64) {
        if let Some(st) = config::read_fresh_service_state(20_000) {
            if st.connected {
                return (1, 0);
            }
            return (0, st.host_idle_secs.unwrap_or(0));
        }
        if query_active_interactive_session().is_none() {
            // Headless Session 0 with no interactive WTS session attached.
            (0, service_started_at.elapsed().as_secs())
        } else {
            // Interactive session exists without a fresh agent heartbeat yet: treat as busy (0s idle).
            (0, 0)
        }
    }

    fn wait_on_update_trigger_or_stop(
        trigger_raw: isize,
        prerelease_trigger_raw: isize,
        duration: Duration,
        stop_flag: &AtomicBool,
    ) -> Option<ServiceUpdateWake> {
        let deadline = Instant::now() + duration;
        loop {
            if stop_flag.load(Ordering::SeqCst) || SERVICE_STOP_REQUESTED.load(Ordering::SeqCst) {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return Some(ServiceUpdateWake {
                    trigger: auto_update::AutoUpdateTrigger::BackgroundPoll,
                    prerelease_requested: false,
                });
            }
            let slice_ms = (deadline - now).as_millis().min(1_000) as u32;
            match (trigger_raw != 0, prerelease_trigger_raw != 0) {
                (true, true) => {
                    let handles = [
                        HANDLE(trigger_raw as *mut c_void),
                        HANDLE(prerelease_trigger_raw as *mut c_void),
                    ];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, slice_ms) };
                    if wait == WAIT_OBJECT_0 {
                        return Some(ServiceUpdateWake {
                            trigger: auto_update::AutoUpdateTrigger::UserRequested,
                            prerelease_requested: false,
                        });
                    }
                    if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        return Some(ServiceUpdateWake {
                            trigger: auto_update::AutoUpdateTrigger::UserRequested,
                            prerelease_requested: true,
                        });
                    }
                }
                (true, false) => {
                    let h = HANDLE(trigger_raw as *mut c_void);
                    if unsafe { WaitForSingleObject(h, slice_ms) } == WAIT_OBJECT_0 {
                        return Some(ServiceUpdateWake {
                            trigger: auto_update::AutoUpdateTrigger::UserRequested,
                            prerelease_requested: false,
                        });
                    }
                }
                (false, true) => {
                    let h = HANDLE(prerelease_trigger_raw as *mut c_void);
                    if unsafe { WaitForSingleObject(h, slice_ms) } == WAIT_OBJECT_0 {
                        return Some(ServiceUpdateWake {
                            trigger: auto_update::AutoUpdateTrigger::UserRequested,
                            prerelease_requested: true,
                        });
                    }
                }
                (false, false) => {
                    std::thread::sleep(Duration::from_millis(slice_ms as u64));
                }
            }
        }
    }

    fn stage_and_extract_portable_service_update(
        manifest: &updater::WindowsReleaseManifest,
        service_version: &str,
        service_build: &str,
    ) -> Result<PathBuf> {
        let staging_dir = config::ensure_program_data_update_staging_hardened()
            .context("failed to harden %ProgramData%\\Vela\\update-staging")?;
        let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
            phase: auto_update::UpdateStatusPhase::Downloading,
            current_version: service_version.to_string(),
            current_build: service_build.to_string(),
            target_version: Some(manifest.version.clone()),
            target_build: (!manifest.build.trim().is_empty()).then(|| manifest.build.clone()),
            message: format!("正在后台下载并校验 Vela v{}…", manifest.version),
            updated_unix_ms: config::current_unix_ms(),
        });

        let zip_path = updater::download_and_verify_portable_zip(manifest, &staging_dir)?;
        let safe_ver: String = manifest
            .version
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let extracted_exe = staging_dir.join(format!("vela-win-{safe_ver}.exe"));
        let expected_exe_sha = manifest
            .exe_sha256
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("manifest missing required exe_sha256"))?;
        let extract_res = auto_update::extract_vela_win_exe_from_zip(
            &zip_path,
            &extracted_exe,
            Some(expected_exe_sha),
            manifest.signer_thumbprint.as_deref(),
        );
        let _ = std::fs::remove_file(&zip_path);
        let (verified_exe, _) = extract_res?;
        config::harden_path_dacl(&verified_exe, config::SDDL_PROGRAM_DATA_CERTS)
            .context("failed to lock staged service update binary DACL")?;
        Ok(verified_exe)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_service_auto_updater_loop(
        exe_path: PathBuf,
        service_version: String,
        service_build: String,
        service_started_at: Instant,
        trigger_raw: isize,
        prerelease_trigger_raw: isize,
        stop_flag: Arc<AtomicBool>,
        handoff: Arc<ServiceUpdateHandoffBridge<PreparedServiceUpdate>>,
    ) {
        let last_channel = std::cell::Cell::new(config::UpdateChannel::Stable);
        let channel_service_version = service_version.clone();
        drive_service_auto_updater_loop(
            handoff,
            stop_flag,
            auto_update::SERVICE_UPDATE_INITIAL_DELAY,
            auto_update::SERVICE_UPDATE_PENDING_IDLE_RETRY,
            move || {
                let cfg = config::HostConfig::load_for_service_agent();
                resolve_service_update_channel(
                    cfg.update_channel,
                    config::system_service_config_path().is_file(),
                    &channel_service_version,
                )
            },
            |wait_dur, stop| {
                wait_on_update_trigger_or_stop(trigger_raw, prerelease_trigger_raw, wait_dur, stop)
            },
            || {
                if auto_update::read_system_update_pending().is_none() {
                    let _ = auto_update::prune_retired_backup_executables(&exe_path);
                }
                let cfg = config::HostConfig::load_for_service_agent();
                last_channel.set(cfg.update_channel);
                cfg.auto_update
            },
            |wake| {
                if wake.trigger == auto_update::AutoUpdateTrigger::UserRequested {
                    let _ =
                        auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                            phase: auto_update::UpdateStatusPhase::Checking,
                            current_version: service_version.clone(),
                            current_build: service_build.clone(),
                            target_version: None,
                            target_build: None,
                            message: "正在检查官方签名更新…".to_string(),
                            updated_unix_ms: config::current_unix_ms(),
                        });
                }

                let effective_channel = resolve_service_update_channel_for_trigger(
                    last_channel.get(),
                    config::system_service_config_path().is_file(),
                    &service_version,
                    wake.prerelease_requested,
                );
                match updater::check_for_updates_with_build(
                    &service_version,
                    Some(&service_build),
                    effective_channel,
                ) {
                    updater::UpdateCheckOutcome::UpToDate { .. } => {
                        if wake.trigger == auto_update::AutoUpdateTrigger::UserRequested {
                            let _ = auto_update::write_system_update_status(
                                &auto_update::UpdateStatusRecord {
                                    phase: auto_update::UpdateStatusPhase::Idle,
                                    current_version: service_version.clone(),
                                    current_build: service_build.clone(),
                                    target_version: None,
                                    target_build: None,
                                    message: format!("当前已是最新版本 v{service_version}"),
                                    updated_unix_ms: config::current_unix_ms(),
                                },
                            );
                        }
                        auto_update::ServiceUpdatePrepareOutcome::UpToDate
                    }
                    updater::UpdateCheckOutcome::Error { message } => {
                        warn!("Service background update check failed: {message}");
                        if wake.trigger == auto_update::AutoUpdateTrigger::UserRequested {
                            let _ = auto_update::write_system_update_status(
                                &auto_update::UpdateStatusRecord {
                                    phase: auto_update::UpdateStatusPhase::Error,
                                    current_version: service_version.clone(),
                                    current_build: service_build.clone(),
                                    target_version: None,
                                    target_build: None,
                                    message: format!("检查更新失败: {message}"),
                                    updated_unix_ms: config::current_unix_ms(),
                                },
                            );
                        }
                        auto_update::ServiceUpdatePrepareOutcome::TransientError
                    }
                    updater::UpdateCheckOutcome::Available { manifest } => {
                        let cand_build =
                            (!manifest.build.trim().is_empty()).then_some(manifest.build.as_str());
                        if !updater::is_newer_release(
                            &manifest.version,
                            cand_build,
                            &service_version,
                            Some(&service_build),
                        ) {
                            return auto_update::ServiceUpdatePrepareOutcome::UpToDate;
                        }
                        if !manifest.has_verified_portable_payload() {
                            info!(
                                "Update v{} lacks portable silent payload; deferring to interactive installer",
                                manifest.version
                            );
                            return auto_update::ServiceUpdatePrepareOutcome::UpToDate;
                        }
                        match stage_and_extract_portable_service_update(
                            &manifest,
                            &service_version,
                            &service_build,
                        ) {
                            Ok(staged_exe_path) => {
                                auto_update::ServiceUpdatePrepareOutcome::Prepared(
                                    PreparedServiceUpdate {
                                        manifest,
                                        staged_exe_path,
                                    },
                                )
                            }
                            Err(err) => {
                                warn!("Service portable update download/extract failed: {err:#}");
                                let _ = auto_update::write_system_update_status(
                                    &auto_update::UpdateStatusRecord {
                                        phase: auto_update::UpdateStatusPhase::Error,
                                        current_version: service_version.clone(),
                                        current_build: service_build.clone(),
                                        target_version: Some(manifest.version),
                                        target_build: (!manifest.build.trim().is_empty())
                                            .then_some(manifest.build),
                                        message: format!("下载或校验更新包失败: {err}"),
                                        updated_unix_ms: config::current_unix_ms(),
                                    },
                                );
                                auto_update::ServiceUpdatePrepareOutcome::TransientError
                            }
                        }
                    }
                }
            },
            || query_service_activity_for_update(service_started_at),
            |prepared| {
                let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                    phase: auto_update::UpdateStatusPhase::ReadyPendingIdle,
                    current_version: service_version.clone(),
                    current_build: service_build.clone(),
                    target_version: Some(prepared.manifest.version.clone()),
                    target_build: (!prepared.manifest.build.trim().is_empty())
                        .then(|| prepared.manifest.build.clone()),
                    message: format!(
                        "新版本 v{} 已就绪，将在无远程连接且空闲满 60 秒后自动无感升级",
                        prepared.manifest.version
                    ),
                    updated_unix_ms: config::current_unix_ms(),
                });
            },
            signal_supervisor_wake_event,
            |prev, reset_status| {
                let _ = std::fs::remove_file(&prev.staged_exe_path);
                if reset_status {
                    let _ =
                        auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                            phase: auto_update::UpdateStatusPhase::Idle,
                            current_version: service_version.clone(),
                            current_build: service_build.clone(),
                            target_version: None,
                            target_build: None,
                            message: String::new(),
                            updated_unix_ms: config::current_unix_ms(),
                        });
                }
            },
        );
    }

    fn apply_prepared_service_update_and_handoff(
        exe_path: &Path,
        service_version: &str,
        service_build: &str,
        prepared: PreparedServiceUpdate,
        running_child: &mut Option<(u32, HandleGuard, HandleGuard)>,
    ) -> Result<()> {
        ensure!(
            is_safe_service_binary_path(exe_path),
            "refusing silent service self-swap outside Program Files: {}",
            exe_path.display()
        );
        ensure!(
            prepared.staged_exe_path.is_file(),
            "prepared staged service executable missing: {}",
            prepared.staged_exe_path.display()
        );

        // Copy verified binary from SY+BA-only `update-staging/` into a hardened sibling temp file
        // inside `%ProgramFiles%\Vela\` and apply `SDDL_PROGRAM_FILES_BIN` (`Users` read+execute)
        // BEFORE `swap_running_executable` so same-volume `MoveFileExW` preserves `Users` RX access.
        let (mut pf_file, pf_staged_path) = updater::create_hardened_staging_file(exe_path)?;
        let copy_res = (|| -> Result<()> {
            let mut src = std::fs::File::open(&prepared.staged_exe_path)?;
            std::io::copy(&mut src, &mut pf_file)?;
            pf_file.flush()?;
            pf_file.sync_all()?;
            Ok(())
        })();
        drop(pf_file);
        let _ = std::fs::remove_file(&prepared.staged_exe_path);
        if let Err(err) = copy_res {
            let _ = std::fs::remove_file(&pf_staged_path);
            return Err(err).context("failed to copy verified update into Program Files staging");
        }
        if let Err(err) = config::harden_path_dacl(&pf_staged_path, config::SDDL_PROGRAM_FILES_BIN)
        {
            let _ = std::fs::remove_file(&pf_staged_path);
            return Err(err).context("failed to apply SDDL_PROGRAM_FILES_BIN to staged binary");
        }

        let backup_exe = auto_update::backup_old_exe_path(exe_path);
        let pending = auto_update::UpdatePendingRecord {
            previous_version: service_version.to_string(),
            previous_build: service_build.to_string(),
            target_version: prepared.manifest.version.clone(),
            target_build: prepared.manifest.build.clone(),
            target_exe_sha256: prepared.manifest.exe_sha256.clone().unwrap_or_default(),
            service_exe_path: exe_path.to_string_lossy().into_owned(),
            backup_exe_path: backup_exe.to_string_lossy().into_owned(),
            started_unix_ms: config::current_unix_ms(),
        };
        if let Err(err) = auto_update::write_system_update_pending(&pending) {
            let _ = std::fs::remove_file(&pf_staged_path);
            return Err(err);
        }
        let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
            phase: auto_update::UpdateStatusPhase::Applying,
            current_version: service_version.to_string(),
            current_build: service_build.to_string(),
            target_version: Some(prepared.manifest.version.clone()),
            target_build: (!prepared.manifest.build.trim().is_empty())
                .then(|| prepared.manifest.build.clone()),
            message: format!(
                "正在后台无感升级服务至 v{}，约 2–3 秒自动重连…",
                prepared.manifest.version
            ),
            updated_unix_ms: config::current_unix_ms(),
        });

        // Stop `--session-agent` cleanly before swapping `%ProgramFiles%\Vela\vela-win.exe`.
        terminate_child(running_child);

        // Best-effort prune any unlocked stale `.old` / `.old.<ts>` files prior to swap rotation.
        let _ = auto_update::prune_retired_backup_executables(exe_path);

        if let Err(err) =
            auto_update::swap_running_executable(exe_path, &pf_staged_path, &backup_exe)
        {
            let _ = std::fs::remove_file(&pf_staged_path);
            auto_update::remove_system_update_pending();
            let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                phase: auto_update::UpdateStatusPhase::Error,
                current_version: service_version.to_string(),
                current_build: service_build.to_string(),
                target_version: Some(prepared.manifest.version),
                target_build: None,
                message: format!("无感替换服务可执行文件失败: {err}"),
                updated_unix_ms: config::current_unix_ms(),
            });
            return Err(err);
        }
        let _ = config::harden_path_dacl(exe_path, config::SDDL_PROGRAM_FILES_BIN);

        match Command::new(exe_path)
            .arg(COMPLETE_SERVICE_UPDATE_FLAG)
            .creation_flags(CREATE_NO_WINDOW.0 | CREATE_NEW_PROCESS_GROUP.0)
            .spawn()
        {
            Ok(child) => {
                info!(
                    "Spawned LocalSystem --complete-service-update helper (pid={}) for target v{}",
                    child.id(),
                    prepared.manifest.version
                );
                Ok(())
            }
            Err(spawn_err) => {
                error!(
                    "Failed to spawn --complete-service-update ({spawn_err}); rolling back binary in-place"
                );
                let _ = auto_update::rollback_swapped_executable(exe_path, &backup_exe);
                let _ = config::harden_path_dacl(exe_path, config::SDDL_PROGRAM_FILES_BIN);
                auto_update::remove_system_update_pending();
                let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                    phase: auto_update::UpdateStatusPhase::RolledBack,
                    current_version: service_version.to_string(),
                    current_build: service_build.to_string(),
                    target_version: Some(prepared.manifest.version),
                    target_build: None,
                    message: format!("启动升级完成助手失败，已原地恢复旧版本: {spawn_err}"),
                    updated_unix_ms: config::current_unix_ms(),
                });
                Err(spawn_err).context("failed to spawn --complete-service-update helper")
            }
        }
    }

    pub fn complete_service_update_win32() -> Result<auto_update::ServiceUpdateCompletionOutcome> {
        let pending = auto_update::read_system_update_pending()
            .ok_or_else(|| anyhow::anyhow!("missing or unreadable update-pending.json"))?;
        let service_exe = PathBuf::from(&pending.service_exe_path);
        let expected_backup = auto_update::backup_old_exe_path(&service_exe);
        ensure!(
            is_safe_service_binary_path(&service_exe)
                && Path::new(&pending.backup_exe_path) == expected_backup,
            "refusing --complete-service-update with untrusted pending binary paths"
        );

        let scm_raw =
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .context("OpenSCManagerW failed in --complete-service-update")?;
        let scm = ScHandleGuard(scm_raw);
        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let svc_raw = unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR::from_raw(name_wide.as_ptr()),
                SERVICE_ALL_ACCESS,
            )
        }
        .context("OpenServiceW failed in --complete-service-update")?;
        let svc = ScHandleGuard(svc_raw);

        let target_ver = pending.target_version.clone();
        let target_build = pending.target_build.clone();
        let service_exe_for_cleanup = service_exe.clone();

        auto_update::complete_service_update_with_ops(
            &pending,
            || {
                let start = Instant::now();
                let deadline = start + Duration::from_secs(10);
                let mut nudged_stop = false;
                let mut status = SERVICE_STATUS::default();
                while Instant::now() < deadline {
                    if unsafe { QueryServiceStatus(svc.0, &mut status) }.is_ok()
                        && status.dwCurrentState == SERVICE_STOPPED
                    {
                        return true;
                    }
                    if !nudged_stop && start.elapsed() >= Duration::from_secs(5) {
                        nudged_stop = true;
                        let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                false
            },
            || {
                if let Err(err) = set_software_sas_policy() {
                    warn!("SoftwareSASGeneration refresh warning during service update: {err:#}");
                }
                configure_windows_firewall(true);
            },
            || match unsafe { StartServiceW(svc.0, None) } {
                Ok(()) => Ok(()),
                Err(err) if err.code() == HRESULT::from_win32(ERROR_SERVICE_ALREADY_RUNNING.0) => {
                    Ok(())
                }
                Err(err) => Err(err).context("StartServiceW failed"),
            },
            || {
                let marker_floor_ms = config::current_unix_ms().saturating_sub(1_000);
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut status = SERVICE_STATUS::default();
                while Instant::now() < deadline {
                    let scm_running = unsafe { QueryServiceStatus(svc.0, &mut status) }.is_ok()
                        && status.dwCurrentState == SERVICE_RUNNING;
                    let marker = config::read_service_instance_marker();
                    if auto_update::verify_upgraded_service_health(
                        scm_running,
                        marker.as_ref(),
                        &target_ver,
                        &target_build,
                        marker_floor_ms,
                        is_process_alive_win32,
                    ) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                false
            },
            || {
                stop_service_if_running(scm.0);
            },
            |cur, bak| {
                auto_update::rollback_swapped_executable(cur, bak)?;
                config::harden_path_dacl(cur, config::SDDL_PROGRAM_FILES_BIN)
            },
            auto_update::write_system_update_status,
            auto_update::remove_system_update_pending,
            |old| {
                let _ =
                    auto_update::cleanup_old_executable_with_retries(old, Duration::from_secs(3));
                let _ = auto_update::prune_retired_backup_executables(&service_exe_for_cleanup);
            },
            config::current_unix_ms,
        )
    }

    fn wait_on_supervisor_wake(timeout_ms: u32) {
        let wake_raw = SERVICE_SUPERVISOR_WAKE_EVENT_RAW.load(Ordering::Acquire);
        if wake_raw != 0 {
            let wake_h = HANDLE(wake_raw as *mut c_void);
            let _ = unsafe { WaitForSingleObject(wake_h, timeout_ms) };
        } else {
            std::thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
        }
    }

    fn wait_for_child_or_supervisor_wake(child_handle: HANDLE, timeout_ms: u32) {
        let wake_raw = SERVICE_SUPERVISOR_WAKE_EVENT_RAW.load(Ordering::Acquire);
        if wake_raw != 0 {
            let handles = [child_handle, HANDLE(wake_raw as *mut c_void)];
            let _ = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
        } else {
            let _ = unsafe { WaitForSingleObject(child_handle, timeout_ms) };
        }
    }

    fn sleep_interruptible(duration: Duration) {
        let deadline = Instant::now() + duration;
        while !SERVICE_STOP_REQUESTED.load(Ordering::SeqCst)
            && !SESSION_CHANGE_SIGNALED.load(Ordering::SeqCst)
        {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice_ms = (deadline - now).as_millis().min(500) as u32;
            wait_on_supervisor_wake(slice_ms.max(1));
        }
    }

    /// Coalesces rapid WTS session-change bursts (`tscon` `type=2,4,1,7,8`) over a `280ms` quiet
    /// window (capped at `600ms` total) while `child_handle` remains alive so transient console
    /// detaches that settle back onto `running_sid` keep `--session-agent` running with 0ms drop.
    fn coalesce_wts_session_change_burst(child_handle: HANDLE) {
        let burst_started = Instant::now();
        let mut quiet_deadline = burst_started + WTS_SESSION_CHANGE_COALESCE_WINDOW;
        let hard_deadline = burst_started + WTS_SESSION_CHANGE_COALESCE_MAX_WAIT;
        loop {
            if SERVICE_STOP_REQUESTED.load(Ordering::SeqCst) {
                break;
            }
            if unsafe { WaitForSingleObject(child_handle, 0) } != WAIT_TIMEOUT {
                break;
            }
            let now = Instant::now();
            let effective_deadline = quiet_deadline.min(hard_deadline);
            if now >= effective_deadline {
                break;
            }
            let wait_ms = (effective_deadline - now).as_millis().clamp(1, 280) as u32;
            wait_for_child_or_supervisor_wake(child_handle, wait_ms);
            if SESSION_CHANGE_SIGNALED.swap(false, Ordering::SeqCst) {
                quiet_deadline = Instant::now() + WTS_SESSION_CHANGE_COALESCE_WINDOW;
            }
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        SERVICE_STOP_REQUESTED.store(false, Ordering::SeqCst);
        SESSION_CHANGE_SIGNALED.store(false, Ordering::SeqCst);
        MARKER_ACL_REFRESH.store(false, Ordering::Release);

        let name_wide = to_wide_null(VELA_SERVICE_NAME);
        let status_handle = match unsafe {
            RegisterServiceCtrlHandlerExW(
                PCWSTR::from_raw(name_wide.as_ptr()),
                Some(service_ctrl_handler),
                None,
            )
        } {
            Ok(h) => h,
            Err(err) => {
                error!("RegisterServiceCtrlHandlerExW failed: {err}");
                return;
            }
        };

        SERVICE_STATUS_HANDLE_RAW.store(status_handle.0 as isize, Ordering::SeqCst);
        elevate_host_process_priority_win32();
        report_service_status(status_handle, SERVICE_START_PENDING, NO_ERROR.0, 3000);

        let exe_path = match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                error!("Failed to resolve current_exe inside Windows service: {err}");
                report_service_status(status_handle, SERVICE_STOPPED, 1, 0);
                return;
            }
        };

        report_service_status(status_handle, SERVICE_RUNNING, NO_ERROR.0, 0);
        info!("{VELA_SERVICE_NAME} running (exe={})", exe_path.display());

        let _ = config::ensure_program_data_hardened();
        let _ = config::ensure_program_data_certs_hardened();
        let _ = config::ensure_program_data_update_staging_hardened();

        // Clean up any leftover `vela-win.exe.old` and retired `.old.<ts>` backups from prior upgrades.
        let stale_old_exe = auto_update::backup_old_exe_path(&exe_path);
        if stale_old_exe.exists() {
            let _ = auto_update::cleanup_old_executable_with_retries(
                &stale_old_exe,
                Duration::from_secs(2),
            );
        }
        let _ = auto_update::prune_retired_backup_executables(&exe_path);

        let service_pid = std::process::id();
        let service_started_at = Instant::now();
        let service_instance_id = format!("svc-{service_pid}-{}", config::current_unix_ms());
        let service_version = env!("VELA_APP_VERSION").to_string();
        let service_build = env!("VELA_APP_BUILD").to_string();

        // Reconcile orphaned `update-pending.json` (>60s old) if power was lost right after StartServiceW.
        if let Some(pending) = auto_update::read_system_update_pending()
            && config::current_unix_ms().saturating_sub(pending.started_unix_ms) > 60_000
            && pending.target_version == service_version
        {
            auto_update::remove_system_update_pending();
            let _ = auto_update::write_system_update_status(&auto_update::UpdateStatusRecord {
                phase: auto_update::UpdateStatusPhase::Succeeded,
                current_version: service_version.clone(),
                current_build: service_build.clone(),
                target_version: Some(service_version.clone()),
                target_build: Some(service_build.clone()),
                message: format!("已无感升级至 Vela v{service_version}"),
                updated_unix_ms: config::current_unix_ms(),
            });
        }

        let mut marker = config::ServiceInstanceMarker {
            edition: config::SERVICE_EDITION.into(),
            service_instance_id,
            service_version: service_version.clone(),
            service_build: service_build.clone(),
            service_pid,
            active_session_id: None,
            agent_pid: None,
            supports_silent_update: true,
            updated_unix_ms: 0,
        };
        let mut published_binding = None;
        let mut applied_reader = None;
        let mut publish_marker = |marker: &mut config::ServiceInstanceMarker| {
            let force = MARKER_ACL_REFRESH.swap(false, Ordering::AcqRel);
            let binding = (marker.active_session_id, marker.agent_pid);
            if published_binding == Some(binding) {
                let reader = config::service_instance_reader_sid(marker.active_session_id);
                match super::refresh_marker_acl(&mut applied_reader, reader, force, |sddl| {
                    config::harden_path_dacl(&config::service_instance_marker_path(), sddl)
                }) {
                    Ok(()) => return,
                    Err(err) => {
                        warn!("Failed to refresh service-instance.json DACL; republishing: {err:#}")
                    }
                }
            }
            marker.updated_unix_ms = config::current_unix_ms();
            match config::write_service_instance_marker(marker, marker.active_session_id) {
                Ok(reader) => {
                    published_binding = Some(binding);
                    applied_reader = reader;
                }
                Err(err) => {
                    published_binding = None;
                    warn!("failed to write service-instance.json: {err:#}");
                }
            }
        };
        publish_marker(&mut marker);

        let initial_user_sid = config::active_interactive_user_sid();
        let initial_trigger_sddl = config::service_command_event_sddl(initial_user_sid.as_deref());
        let trigger_event_guard =
            create_acl_auto_reset_event(SERVICE_TRIGGER_UPDATE_EVENT_NAME, &initial_trigger_sddl)
                .map(HandleGuard);
        let prerelease_trigger_event_guard = create_acl_auto_reset_event(
            SERVICE_TRIGGER_PRERELEASE_UPDATE_EVENT_NAME,
            &initial_trigger_sddl,
        )
        .map(HandleGuard);
        let mut trigger_acl_tracker = SecurityEventAclTracker::new(initial_user_sid.as_deref());
        let trigger_raw = trigger_event_guard
            .as_ref()
            .map(|g| g.0.0 as isize)
            .unwrap_or(0);
        let prerelease_trigger_raw = prerelease_trigger_event_guard
            .as_ref()
            .map(|g| g.0.0 as isize)
            .unwrap_or(0);

        let supervisor_wake_guard = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .ok()
            .map(HandleGuard);
        let supervisor_wake_raw = supervisor_wake_guard
            .as_ref()
            .map(|g| g.0.0 as isize)
            .unwrap_or(0);
        SERVICE_SUPERVISOR_WAKE_EVENT_RAW.store(supervisor_wake_raw, Ordering::Release);

        let updater_stop = Arc::new(AtomicBool::new(false));
        let handoff_bridge = Arc::new(ServiceUpdateHandoffBridge::<PreparedServiceUpdate>::new());
        let updater_thread = {
            let exe_bg = exe_path.clone();
            let ver_bg = service_version.clone();
            let build_bg = service_build.clone();
            let stop_bg = Arc::clone(&updater_stop);
            let handoff_bg = Arc::clone(&handoff_bridge);
            std::thread::Builder::new()
                .name("vela-service-updater".to_string())
                .spawn(move || {
                    run_service_auto_updater_loop(
                        exe_bg,
                        ver_bg,
                        build_bg,
                        service_started_at,
                        trigger_raw,
                        prerelease_trigger_raw,
                        stop_bg,
                        handoff_bg,
                    );
                })
                .ok()
        };

        let sas_event_guard = create_acl_auto_reset_event(
            super::SESSION0_SAS_REQUEST_EVENT,
            super::SESSION0_SAS_EVENT_SDDL,
        )
        .map(HandleGuard);
        let sas_stop = Arc::new(AtomicBool::new(false));
        let sas_relay_thread = sas_event_guard.as_ref().and_then(|evt| {
            let sas_raw = evt.0.0 as isize;
            let stop_bg = Arc::clone(&sas_stop);
            std::thread::Builder::new()
                .name("vela-sas-relay".to_string())
                .spawn(move || {
                    let h = HANDLE(sas_raw as *mut c_void);
                    while !stop_bg.load(Ordering::Relaxed) {
                        let wait = unsafe { WaitForSingleObject(h, 500) };
                        if stop_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        if wait == WAIT_OBJECT_0
                            && let Err(err) = crate::lock_screen::trigger_sas_in_current_process()
                        {
                            warn!("Session-0 SendSAS relay failed: {err:#}");
                        }
                    }
                })
                .ok()
        });

        let mut running_child: Option<(u32, HandleGuard, HandleGuard)> = None;
        let mut last_spawn_by_session: Option<(u32, Instant)> = None;

        loop {
            if trigger_event_guard.is_some() || prerelease_trigger_event_guard.is_some() {
                let cur_user_sid = config::active_interactive_user_sid();
                let mut next_tracker = trigger_acl_tracker.clone();
                if let Some(new_sddl) = next_tracker.poll_next_sddl(cur_user_sid.as_deref()) {
                    let mut all_ok = true;
                    if let Some(ref trig) = trigger_event_guard {
                        all_ok &=
                            apply_kernel_object_dacl_from_sddl_win32(trig.0, &new_sddl).is_ok();
                    }
                    if let Some(ref pre_trig) = prerelease_trigger_event_guard {
                        all_ok &=
                            apply_kernel_object_dacl_from_sddl_win32(pre_trig.0, &new_sddl).is_ok();
                    }
                    if all_ok {
                        trigger_acl_tracker = next_tracker;
                    }
                }
            }

            if let Some(prepared) = handoff_bridge.take_pending() {
                match apply_prepared_service_update_and_handoff(
                    &exe_path,
                    &service_version,
                    &service_build,
                    prepared,
                    &mut running_child,
                ) {
                    Ok(()) => {
                        handoff_bridge.complete_handoff(true);
                        info!(
                            "Service binary swapped cleanly; exiting old VelaHostService supervisor for restart"
                        );
                        break;
                    }
                    Err(err) => {
                        handoff_bridge.complete_handoff(false);
                        error!(
                            "Silent service update handoff aborted ({err:#}); continuing existing VelaHostService with updater loop active"
                        );
                    }
                }
            }

            let session_change_arrived = SESSION_CHANGE_SIGNALED.swap(false, Ordering::SeqCst);
            if session_change_arrived
                && !SERVICE_STOP_REQUESTED.load(Ordering::SeqCst)
                && let Some((_, ref child_guard, _)) = running_child
                && unsafe { WaitForSingleObject(child_guard.0, 0) } == WAIT_TIMEOUT
            {
                coalesce_wts_session_change_burst(child_guard.0);
            }

            let stop_requested = SERVICE_STOP_REQUESTED.load(Ordering::SeqCst);
            let active_session = query_active_interactive_session();
            let (running_sid, agent_alive) = match running_child.as_ref() {
                Some((sid, guard, _)) => {
                    let alive = unsafe { WaitForSingleObject(guard.0, 0) } == WAIT_TIMEOUT;
                    (Some(*sid), alive)
                }
                None => (None, false),
            };

            match decide_service_session_action(
                stop_requested,
                active_session,
                running_sid,
                agent_alive,
            ) {
                ServiceSessionDecision::Stop => {
                    terminate_child(&mut running_child);
                    break;
                }
                ServiceSessionDecision::WaitNoActiveSession { terminate_existing } => {
                    if terminate_existing || !agent_alive {
                        terminate_child(&mut running_child);
                        marker.active_session_id = None;
                        marker.agent_pid = None;
                        publish_marker(&mut marker);
                    }
                    sleep_interruptible(Duration::from_millis(500));
                }
                ServiceSessionDecision::KeepRunning { .. } => {
                    publish_marker(&mut marker);
                    if let Some((_, guard, _)) = running_child.as_ref() {
                        wait_for_child_or_supervisor_wake(guard.0, 500);
                    } else {
                        sleep_interruptible(Duration::from_millis(500));
                    }
                }
                ServiceSessionDecision::SpawnAgent {
                    session_id,
                    terminate_existing,
                } => {
                    if terminate_existing || !agent_alive {
                        terminate_child(&mut running_child);
                    }
                    // Prevent tight crash-respawn loops ONLY within the same session; never penalize
                    // legitimate Session 2 -> Session 1 login / tscon handoffs with 1,500ms sleep!
                    if should_throttle_session_respawn(
                        last_spawn_by_session,
                        session_id,
                        Instant::now(),
                        SESSION_CRASH_THROTTLE_WINDOW,
                    ) {
                        sleep_interruptible(SESSION_CRASH_THROTTLE_DELAY);
                        if SERVICE_STOP_REQUESTED.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                    last_spawn_by_session = Some((session_id, Instant::now()));
                    marker.active_session_id = Some(session_id);
                    match spawn_system_session_agent(&exe_path, session_id) {
                        Ok((guard, stop_evt, agent_pid)) => {
                            running_child = Some((session_id, guard, stop_evt));
                            marker.agent_pid = Some(agent_pid);
                            publish_marker(&mut marker);
                        }
                        Err(err) => {
                            error!("Failed to launch session agent in session {session_id}: {err}");
                            marker.agent_pid = None;
                            publish_marker(&mut marker);
                            sleep_interruptible(SESSION_CRASH_THROTTLE_DELAY);
                        }
                    }
                }
            }
        }

        SERVICE_SUPERVISOR_WAKE_EVENT_RAW.store(0, Ordering::Release);
        drop(supervisor_wake_guard);

        sas_stop.store(true, Ordering::SeqCst);
        if let Some(ref sas_evt) = sas_event_guard {
            unsafe {
                let _ = SetEvent(sas_evt.0);
            }
        }
        if let Some(handle) = sas_relay_thread {
            let _ = handle.join();
        }
        drop(sas_event_guard);

        updater_stop.store(true, Ordering::SeqCst);
        handoff_bridge.cancel_and_stop();
        if let Some(ref trig) = trigger_event_guard {
            unsafe {
                let _ = SetEvent(trig.0);
            }
        }
        if let Some(ref pre_trig) = prerelease_trigger_event_guard {
            unsafe {
                let _ = SetEvent(pre_trig.0);
            }
        }
        if let Some(handle) = updater_thread {
            let _ = handle.join();
        }
        drop(trigger_event_guard);
        drop(prerelease_trigger_event_guard);

        config::remove_service_instance_marker();
        SERVICE_STATUS_HANDLE_RAW.store(0, Ordering::SeqCst);
        report_service_status(status_handle, SERVICE_STOPPED, NO_ERROR.0, 0);
        info!("{VELA_SERVICE_NAME} stopped cleanly");
    }

    pub fn run_windows_service_win32() -> Result<()> {
        let mut name_wide = to_wide_null(VELA_SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_wide.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR::null(),
                lpServiceProc: None,
            },
        ];

        unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
            .context("StartServiceCtrlDispatcherW failed (must be started by Windows SCM)")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_quoted_service_and_session_agent_command_lines() {
        let path = PathBuf::from(r"C:\Program Files\Vela\vela-win.exe");
        assert_eq!(
            build_service_command_line(&path),
            r#""C:\Program Files\Vela\vela-win.exe" --service"#
        );
        assert_eq!(build_session_agent_args(), vec!["--session-agent"]);
        assert_eq!(
            build_session_agent_command_line(&path),
            r#""C:\Program Files\Vela\vela-win.exe" --session-agent"#
        );
    }

    #[test]
    fn strips_redundant_outer_quotes_in_service_command_line() {
        let already_quoted = PathBuf::from(r#""C:\Vela\vela-win.exe""#);
        assert_eq!(
            build_service_command_line(&already_quoted),
            r#""C:\Vela\vela-win.exe" --service"#
        );
    }

    #[test]
    fn session_agent_flag_never_acts_as_privilege_proof() {
        // Non-SYSTEM caller passing --session-agent on Windows MUST be rejected fail-closed.
        let err = resolve_agent_privilege_context(true, false, Some(1), true).unwrap_err();
        assert!(
            err.to_string().contains("LocalSystem"),
            "unexpected error: {err}"
        );

        // Session 0 cannot run the interactive session agent even as LocalSystem.
        assert!(resolve_agent_privilege_context(true, true, Some(0), true).is_err());
        assert!(
            resolve_agent_privilege_context(true, true, Some(INVALID_SESSION_ID), true).is_err()
        );

        // Real LocalSystem inside interactive session 1 succeeds with effective_service_agent=true.
        let ok = resolve_agent_privilege_context(true, true, Some(1), true).unwrap();
        assert!(ok.effective_service_agent);
        assert!(ok.running_as_system);
        assert_eq!(ok.wts_session_id, Some(1));

        // Normal interactive user without --session-agent never gets service-agent privilege.
        let user = resolve_agent_privilege_context(false, false, Some(1), true).unwrap();
        assert!(!user.effective_service_agent);

        // Even on non-Windows tests, passing --session-agent without LocalSystem never grants privilege.
        let non_win = resolve_agent_privilege_context(true, false, None, false).unwrap();
        assert!(!non_win.effective_service_agent);
    }

    #[test]
    fn builds_firewall_netsh_args_for_udp_port() {
        let args = build_firewall_netsh_args(DEFAULT_PORT);
        assert!(args.contains(&"protocol=UDP".to_string()));
        assert!(args.contains(&"localport=47890".to_string()));
        assert!(args.contains(&"dir=in".to_string()));
        assert!(args.contains(&"action=allow".to_string()));
        assert!(args.contains(&"profile=private,domain".to_string()));
        assert!(!args.contains(&"profile=any".to_string()));

        // Port 0 safely defaults back to DEFAULT_PORT.
        let fallback = build_firewall_netsh_args(0);
        assert!(fallback.contains(&format!("localport={DEFAULT_PORT}")));

        let app_args = build_service_program_firewall_netsh_args(Path::new(
            r"C:\Program Files\Vela\vela-win.exe",
        ));
        assert!(app_args.contains(&"protocol=UDP".to_string()));
        assert!(app_args.contains(&r"program=C:\Program Files\Vela\vela-win.exe".to_string()));
        assert!(app_args.contains(&"profile=private,domain,public".to_string()));
    }

    #[test]
    fn validates_safe_service_binary_paths_and_stop_event_names() {
        assert!(is_safe_service_binary_path(Path::new(
            r"C:\Program Files\Vela\vela-win.exe"
        )));
        assert!(is_safe_service_binary_path(Path::new(
            r"D:\Program Files (x86)\Vela\vela-win.exe"
        )));
        // Must NEVER allow user-writable LocalAppData / Users / Temp / relative paths!
        assert!(!is_safe_service_binary_path(Path::new(
            r"C:\Users\Alice\AppData\Local\Programs\Vela\vela-win.exe"
        )));
        assert!(!is_safe_service_binary_path(Path::new(
            r"C:\Temp\vela-win.exe"
        )));
        assert!(!is_safe_service_binary_path(Path::new("vela-win.exe")));
        assert!(!is_safe_service_binary_path(Path::new(
            r"C:\Program Files\Vela\..\Users\evil.exe"
        )));

        assert_eq!(
            session_agent_stop_event_name(2),
            r"Global\VelaSessionAgentStop_2"
        );
        assert_eq!(
            session_agent_disconnect_event_name(2),
            r"Global\VelaSessionAgentDisconnect_2"
        );
        let netsh = system32_executable_path("netsh.exe");
        assert!(
            netsh
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with("system32\\netsh.exe")
                || netsh
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with("system32/netsh.exe")
        );
    }

    #[test]
    fn selects_active_console_or_falls_back_to_active_rdp_session() {
        // Active local console session preferred.
        let local = [
            WtsSessionCandidate {
                session_id: 0,
                is_active: false,
            },
            WtsSessionCandidate {
                session_id: 1,
                is_active: true,
            },
        ];
        assert_eq!(select_target_interactive_session(1, &local), Some(1));

        // Disconnected console with active RDP session 2 -> pick RDP session 2.
        let rdp = [
            WtsSessionCandidate {
                session_id: 0,
                is_active: false,
            },
            WtsSessionCandidate {
                session_id: 1,
                is_active: false,
            },
            WtsSessionCandidate {
                session_id: 2,
                is_active: true,
            },
        ];
        assert_eq!(select_target_interactive_session(1, &rdp), Some(2));
        assert_eq!(
            select_target_interactive_session(INVALID_SESSION_ID, &rdp),
            Some(2)
        );

        // Pre-login console session (no WTSActive yet) -> still attach to console session 1.
        let pre_login = [WtsSessionCandidate {
            session_id: 1,
            is_active: false,
        }];
        assert_eq!(select_target_interactive_session(1, &pre_login), Some(1));

        // Completely headless / no session at all -> None.
        assert_eq!(
            select_target_interactive_session(INVALID_SESSION_ID, &[]),
            None
        );
    }

    #[test]
    fn service_session_state_machine_handles_spawn_keep_switch_crash_and_stop() {
        // Initial boot with active session 1 -> spawn without terminating.
        assert_eq!(
            decide_service_session_action(false, Some(1), None, false),
            ServiceSessionDecision::SpawnAgent {
                session_id: 1,
                terminate_existing: false,
            }
        );

        // Agent running in session 1 -> keep running.
        assert_eq!(
            decide_service_session_action(false, Some(1), Some(1), true),
            ServiceSessionDecision::KeepRunning { session_id: 1 }
        );

        // Agent crashed in session 1 -> respawn cleanly without terminating.
        assert_eq!(
            decide_service_session_action(false, Some(1), Some(1), false),
            ServiceSessionDecision::SpawnAgent {
                session_id: 1,
                terminate_existing: false,
            }
        );

        // User switched from session 1 to session 2 (Fast User Switch / RDP) -> terminate old + spawn in 2.
        assert_eq!(
            decide_service_session_action(false, Some(2), Some(1), true),
            ServiceSessionDecision::SpawnAgent {
                session_id: 2,
                terminate_existing: true,
            }
        );

        // Active session disappears -> wait and clean up old agent.
        assert_eq!(
            decide_service_session_action(false, None, Some(1), true),
            ServiceSessionDecision::WaitNoActiveSession {
                terminate_existing: true,
            }
        );
        assert_eq!(
            decide_service_session_action(false, Some(INVALID_SESSION_ID), None, false),
            ServiceSessionDecision::WaitNoActiveSession {
                terminate_existing: false,
            }
        );

        // Stop requested always overrides everything.
        assert_eq!(
            decide_service_session_action(true, Some(1), Some(1), true),
            ServiceSessionDecision::Stop
        );
    }

    #[test]
    fn per_session_crash_backoff_never_throttles_cross_session_handoffs() {
        let t0 = std::time::Instant::now();
        // Same session crashing within 2s MUST throttle.
        assert!(should_throttle_session_respawn(
            Some((1, t0)),
            1,
            t0 + std::time::Duration::from_millis(400),
            SESSION_CRASH_THROTTLE_WINDOW,
        ));
        // Same session after 2s window expires MUST NOT throttle.
        assert!(!should_throttle_session_respawn(
            Some((1, t0)),
            1,
            t0 + std::time::Duration::from_millis(2_100),
            SESSION_CRASH_THROTTLE_WINDOW,
        ));
        // Session 2 (PreLogon) -> Session 1 (Interactive user login / tscon) within 100ms MUST NOT throttle!
        assert!(!should_throttle_session_respawn(
            Some((2, t0)),
            1,
            t0 + std::time::Duration::from_millis(100),
            SESSION_CRASH_THROTTLE_WINDOW,
        ));
        // Cold boot (`None`) never throttles.
        assert!(!should_throttle_session_respawn(
            None,
            1,
            t0,
            SESSION_CRASH_THROTTLE_WINDOW,
        ));
        assert_eq!(
            WTS_SESSION_CHANGE_COALESCE_WINDOW,
            std::time::Duration::from_millis(280)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_is_not_running_as_system() {
        assert!(!is_running_as_system());
        assert_eq!(
            query_service_scm_status(),
            crate::health::ScmServiceStatus::Unsupported
        );
    }

    #[test]
    fn finite_service_recovery_delays_restart_twice_then_stop() {
        assert_eq!(service_recovery_delays_ms(), [5_000, 30_000, 0]);
        assert_eq!(SERVICE_RECOVERY_RESET_PERIOD_SECS, 86_400);
    }

    #[test]
    fn marker_acl_tracks_login_switch_logoff_and_repairs_on_unlock_or_reconnect() {
        let user = "S-1-5-21-1-2-3-1002";
        let other = "S-1-5-21-1-2-3-1003";
        let mut applied = None;
        let mut writes = Vec::new();
        for (sid, force) in [
            (None, false),
            (Some(user), false), // token first appears while the same agent keeps running
            (Some(user), false),
            (Some(user), true), // unlock
            (Some(user), true), // RDP reconnect
            (Some(other), false),
            (None, false),
            (None, false),
        ] {
            refresh_marker_acl(&mut applied, sid.map(str::to_owned), force, |sddl| {
                writes.push(sddl.to_owned());
                Ok(())
            })
            .unwrap();
        }
        let user_acl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{user})");
        assert_eq!(
            writes,
            [
                user_acl.clone(),
                user_acl.clone(),
                user_acl,
                format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{other})"),
                "D:P(A;;FA;;;SY)(A;;FA;;;BA)".to_string(),
            ]
        );
        assert!(
            refresh_marker_acl(&mut applied, Some(user.into()), false, |_| anyhow::bail!(
                "access denied"
            ))
            .is_err()
        );
        assert_eq!(applied, None, "failed DACL update must not be cached");
    }

    #[test]
    fn security_event_acl_tracker_handles_pre_login_to_user_logon_and_logoff() {
        // Boot at Winlogon (no interactive user yet): initial SDDL grants SY+BA only.
        let initial_sddl = crate::config::service_command_event_sddl(None);
        assert_eq!(initial_sddl, "D:P(A;;GA;;;SY)(A;;GA;;;BA)");

        let mut tracker = SecurityEventAclTracker::new(None);
        assert_eq!(tracker.applied_user_sid(), None);
        // No change while still at Winlogon.
        assert_eq!(tracker.poll_next_sddl(None), None);
        // Malformed SID injection ignored.
        assert_eq!(tracker.poll_next_sddl(Some("S-1-5-21-1)(A;;GA;;;WD")), None);

        // User signs in (None -> Some(user_sid)) -> emits updated SDDL granting SYNCHRONIZE|EVENT_MODIFY_STATE.
        let alice = "S-1-5-21-3623811015-3361044348-30300820-1001";
        let login_sddl = tracker
            .poll_next_sddl(Some(alice))
            .expect("None -> Some(sid) must emit updated DACL");
        assert_eq!(
            login_sddl,
            format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100002;;;{alice})")
        );
        assert_eq!(tracker.applied_user_sid(), Some(alice));
        // Repeated polls with same user are no-ops.
        assert_eq!(tracker.poll_next_sddl(Some(alice)), None);

        // Switching interactive user replaces previous user's ACE.
        let bob = "S-1-5-21-3623811015-3361044348-30300820-1002";
        let switch_sddl = tracker
            .poll_next_sddl(Some(bob))
            .expect("user switch must emit updated DACL");
        assert!(switch_sddl.contains(bob));
        assert!(!switch_sddl.contains(alice));

        // User signs out -> reverts strictly to SY+BA.
        let logoff_sddl = tracker
            .poll_next_sddl(None)
            .expect("logoff must revoke user ACE");
        assert_eq!(logoff_sddl, "D:P(A;;GA;;;SY)(A;;GA;;;BA)");
        assert_eq!(tracker.applied_user_sid(), None);
    }

    #[test]
    fn complete_service_update_rejects_non_system_and_non_session0_callers_fail_closed() {
        // Non-SYSTEM user or elevated admin in Session 1 MUST fail closed.
        assert!(validate_complete_service_update_privilege(false, Some(1)).is_err());
        assert!(validate_complete_service_update_privilege(false, Some(0)).is_err());
        assert!(validate_complete_service_update_privilege(false, None).is_err());

        // Even LocalSystem inside interactive Session 1 MUST fail closed for --complete-service-update.
        assert!(validate_complete_service_update_privilege(true, Some(1)).is_err());

        // Only real LocalSystem in Session 0 passes privilege validation.
        assert!(validate_complete_service_update_privilege(true, Some(0)).is_ok());

        // Live `complete_service_update()` on non-SYSTEM test runner MUST fail closed immediately.
        if !is_running_as_system() {
            let err = complete_service_update().unwrap_err();
            assert!(err.to_string().contains("LocalSystem"));
        }

        let path = PathBuf::from(r"C:\Program Files\Vela\vela-win.exe");
        assert_eq!(
            build_complete_service_update_command_line(&path),
            r#""C:\Program Files\Vela\vela-win.exe" --complete-service-update"#
        );
        assert_eq!(
            SERVICE_TRIGGER_UPDATE_EVENT_NAME,
            r"Global\VelaServiceTriggerUpdate"
        );
    }

    #[test]
    fn service_update_channel_follows_prerelease_for_rc_binary_unless_system_pinned() {
        use crate::config::UpdateChannel;
        // RC binary without %ProgramData%\Vela\config.json follows signed prerelease feed.
        assert_eq!(
            resolve_service_update_channel(UpdateChannel::Stable, false, "0.8.5-rc.1"),
            UpdateChannel::Prerelease
        );
        // Explicit %ProgramData%\Vela\config.json pinning Stable is strictly honored.
        assert_eq!(
            resolve_service_update_channel(UpdateChannel::Stable, true, "0.8.5-rc.1"),
            UpdateChannel::Stable
        );
        // Stable binary without system config remains on Stable.
        assert_eq!(
            resolve_service_update_channel(UpdateChannel::Stable, false, "0.8.5"),
            UpdateChannel::Stable
        );
        // Explicit Prerelease stays Prerelease regardless of current binary version.
        assert_eq!(
            resolve_service_update_channel(UpdateChannel::Prerelease, true, "0.8.5"),
            UpdateChannel::Prerelease
        );
        // Zero-data prerelease trigger event lets Stable service binary check signed Prerelease
        // feed when no %ProgramData%\Vela\config.json pins Stable.
        assert_eq!(
            resolve_service_update_channel_for_trigger(UpdateChannel::Stable, false, "0.8.6", true),
            UpdateChannel::Prerelease
        );
        // Explicit %ProgramData%\Vela\config.json pinning Stable still overrides interactive trigger.
        assert_eq!(
            resolve_service_update_channel_for_trigger(UpdateChannel::Stable, true, "0.8.6", true),
            UpdateChannel::Stable
        );
        assert_eq!(
            trigger_update_event_name_for_channel(UpdateChannel::Stable),
            r"Global\VelaServiceTriggerUpdate"
        );
        assert_eq!(
            trigger_update_event_name_for_channel(UpdateChannel::Prerelease),
            r"Global\VelaServiceTriggerPrereleaseUpdate"
        );
    }

    #[test]
    fn stale_per_user_tray_hands_off_only_to_newer_program_files_service_binary() {
        let per_user = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Vela\vela-win.exe");
        let prog_files = Path::new(r"C:\Program Files\Vela\vela-win.exe");
        let dev_build = Path::new(r"D:\src\vela\target\debug\vela-win.exe");

        assert_eq!(
            decide_stale_per_user_tray_handoff(
                per_user,
                prog_files,
                true,
                "0.8.7-rc.1",
                Some("53"),
                "0.8.5",
                Some("48"),
            ),
            StaleTrayHandoffDecision::HandoffToServiceBinary {
                target_exe: prog_files.to_path_buf()
            }
        );
        // Same or older service version -> KeepCurrent
        assert_eq!(
            decide_stale_per_user_tray_handoff(
                per_user,
                prog_files,
                true,
                "0.8.5",
                Some("48"),
                "0.8.5",
                Some("48"),
            ),
            StaleTrayHandoffDecision::KeepCurrent
        );
        // Already running from Program Files -> KeepCurrent
        assert_eq!(
            decide_stale_per_user_tray_handoff(
                prog_files,
                prog_files,
                true,
                "0.8.7-rc.1",
                Some("53"),
                "0.8.5",
                Some("48"),
            ),
            StaleTrayHandoffDecision::KeepCurrent
        );
        // Dev build outside per-user install dir -> KeepCurrent
        assert_eq!(
            decide_stale_per_user_tray_handoff(
                dev_build,
                prog_files,
                true,
                "0.8.7-rc.1",
                Some("53"),
                "0.8.5",
                Some("48"),
            ),
            StaleTrayHandoffDecision::KeepCurrent
        );
        // Missing Program Files binary -> KeepCurrent
        assert_eq!(
            decide_stale_per_user_tray_handoff(
                per_user,
                prog_files,
                false,
                "0.8.7-rc.1",
                Some("53"),
                "0.8.5",
                Some("48"),
            ),
            StaleTrayHandoffDecision::KeepCurrent
        );
    }

    #[test]
    fn high_resolution_timer_guard_clamps_period_and_drops_cleanly() {
        let guard_1ms = HighResolutionTimerGuard::acquire_1ms();
        assert_eq!(guard_1ms.period_ms(), 1);
        #[cfg(windows)]
        assert!(guard_1ms.is_active());
        #[cfg(not(windows))]
        assert!(!guard_1ms.is_active());
        drop(guard_1ms);

        let guard_clamped_low = HighResolutionTimerGuard::new(0);
        assert_eq!(guard_clamped_low.period_ms(), 1);
        let guard_clamped_high = HighResolutionTimerGuard::new(50);
        assert_eq!(guard_clamped_high.period_ms(), 16);
    }

    #[test]
    fn service_updater_loop_stays_alive_after_failed_handoff_and_applies_next_trigger() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let handoff = Arc::new(ServiceUpdateHandoffBridge::<String>::new());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (trigger_tx, trigger_rx) = mpsc::channel::<ServiceUpdateWake>();
        let (sup_wake_tx, sup_wake_rx) = mpsc::channel::<()>();
        let prepare_calls = Arc::new(AtomicUsize::new(0));

        let handoff_bg = Arc::clone(&handoff);
        let stop_bg = Arc::clone(&stop_flag);
        let prepare_bg = Arc::clone(&prepare_calls);
        let updater_handle = std::thread::spawn(move || {
            drive_service_auto_updater_loop(
                handoff_bg,
                stop_bg,
                Duration::from_secs(60),
                Duration::from_secs(60),
                || crate::config::UpdateChannel::Stable,
                |_wait_dur, stop| {
                    while !stop.load(Ordering::SeqCst) {
                        match trigger_rx.recv_timeout(Duration::from_millis(20)) {
                            Ok(wake) => return Some(wake),
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                        }
                    }
                    None
                },
                || true,
                |wake| {
                    let n = prepare_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    crate::auto_update::ServiceUpdatePrepareOutcome::Prepared(format!(
                        "prepared-attempt-{n}-pre={}",
                        wake.prerelease_requested
                    ))
                },
                || (0, 120),
                |_| {},
                || {
                    let _ = sup_wake_tx.send(());
                },
                |_, _| {},
            );
        });

        // Trigger #1 (Stable): supervisor simulates `apply_prepared_service_update_and_handoff`
        // returning `Err(...)` (e.g. locked binary or transient failure).
        trigger_tx
            .send(ServiceUpdateWake {
                trigger: crate::auto_update::AutoUpdateTrigger::UserRequested,
                prerelease_requested: false,
            })
            .unwrap();
        sup_wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("updater must wake supervisor for trigger #1");
        assert!(handoff.is_apply_ready());
        assert!(handoff.has_prepared());
        let attempt1 = handoff
            .take_pending()
            .expect("supervisor must receive attempt #1");
        assert_eq!(attempt1, "prepared-attempt-1-pre=false");

        // Report failure back to updater: flag & slot MUST be cleanly reset and updater MUST stay alive!
        handoff.complete_handoff(false);
        assert!(!handoff.is_apply_ready());
        assert!(!handoff.has_prepared());
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            !updater_handle.is_finished(),
            "vela-service-updater MUST stay alive after failed handoff"
        );

        // Trigger #2 (periodic BackgroundPoll after failure): updater MUST also remain responsive
        // to background polls without restarting VelaHostService! Simulate a 2nd failure here too.
        trigger_tx
            .send(ServiceUpdateWake {
                trigger: crate::auto_update::AutoUpdateTrigger::BackgroundPoll,
                prerelease_requested: false,
            })
            .unwrap();
        sup_wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("updater must remain responsive to periodic background polls after failure");
        let attempt2 = handoff
            .take_pending()
            .expect("supervisor must receive attempt #2");
        assert_eq!(attempt2, "prepared-attempt-2-pre=false");
        handoff.complete_handoff(false);
        assert!(!handoff.is_apply_ready());
        assert!(!handoff.has_prepared());
        assert!(
            !updater_handle.is_finished(),
            "vela-service-updater MUST stay alive after repeated handoff failures"
        );

        // Trigger #3 (Prerelease event): updater MUST immediately respond without restarting service
        // and this time supervisor succeeds!
        trigger_tx
            .send(ServiceUpdateWake {
                trigger: crate::auto_update::AutoUpdateTrigger::UserRequested,
                prerelease_requested: true,
            })
            .unwrap();
        sup_wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("updater must remain responsive and wake supervisor for trigger #3");
        let attempt3 = handoff
            .take_pending()
            .expect("supervisor must receive attempt #3");
        assert_eq!(attempt3, "prepared-attempt-3-pre=true");
        handoff.complete_handoff(true);

        updater_handle
            .join()
            .expect("updater thread must exit cleanly once handoff succeeds");
        assert_eq!(prepare_calls.load(Ordering::SeqCst), 3);
        assert!(!handoff.is_apply_ready());
        assert!(!handoff.has_prepared());
    }

    #[test]
    fn service_updater_handoff_bridge_cancels_cleanly_on_service_stop() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let handoff = Arc::new(ServiceUpdateHandoffBridge::<String>::new());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (submitted_tx, submitted_rx) = std::sync::mpsc::channel();

        let handoff_bg = Arc::clone(&handoff);
        let stop_bg = Arc::clone(&stop_flag);
        let t = std::thread::spawn(move || {
            handoff_bg.submit_and_wait("pending-v2".to_string(), &stop_bg, || {
                let _ = submitted_tx.send(());
            })
        });

        submitted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("updater must submit pending update");
        assert!(handoff.is_apply_ready());
        assert!(handoff.has_prepared());

        handoff.cancel_and_stop();
        let outcome = t
            .join()
            .expect("waiting updater must wake cleanly on cancel_and_stop");
        assert_eq!(outcome, ServiceUpdateHandoffOutcome::Stopped);
        assert!(!handoff.is_apply_ready());
        assert!(!handoff.has_prepared());
    }

    #[test]
    fn service_updater_loop_backs_off_on_transient_errors_resets_and_tracks_live_channel_switch() {
        use crate::auto_update::{
            AutoUpdateTrigger, SERVICE_UPDATE_POLL_INTERVAL,
            SERVICE_UPDATE_PRERELEASE_POLL_INTERVAL, ServiceUpdatePrepareOutcome,
        };
        use crate::config::UpdateChannel;
        use std::collections::VecDeque;
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let handoff = Arc::new(ServiceUpdateHandoffBridge::<String>::new());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let channel = Arc::new(Mutex::new(UpdateChannel::Stable));
        let observed_waits = Arc::new(Mutex::new(Vec::<Duration>::new()));

        let mut outcomes = VecDeque::from([
            ServiceUpdatePrepareOutcome::TransientError, // wake 1 -> fail 1 -> 5m
            ServiceUpdatePrepareOutcome::TransientError, // wake 2 -> fail 2 -> 15m
            ServiceUpdatePrepareOutcome::TransientError, // wake 3 -> fail 3 -> 30m
            ServiceUpdatePrepareOutcome::TransientError, // wake 4 -> fail 4 -> 60m
            ServiceUpdatePrepareOutcome::TransientError, // wake 5 -> fail 5 -> 60m (cap)
            ServiceUpdatePrepareOutcome::UpToDate,       // wake 6 -> reset -> Stable 6h
            ServiceUpdatePrepareOutcome::UpToDate,       // wake 7 -> switches to Prerelease -> 60m
            ServiceUpdatePrepareOutcome::Prepared("v0.9.0-rc.10".to_string()), // wake 8 -> WaitForIdle -> 15s
        ]);

        let waits_ref = Arc::clone(&observed_waits);
        let chan_read = Arc::clone(&channel);
        let chan_write = Arc::clone(&channel);
        let mut wake_step = 0usize;

        drive_service_auto_updater_loop(
            handoff,
            stop_flag,
            Duration::from_secs(120),
            Duration::from_secs(15),
            move || *chan_read.lock().unwrap(),
            move |wait_dur, _stop| {
                waits_ref.lock().unwrap().push(wait_dur);
                wake_step += 1;
                if wake_step == 7 {
                    // Live channel switch to Prerelease takes effect immediately without restart!
                    *chan_write.lock().unwrap() = UpdateChannel::Prerelease;
                }
                if wake_step > 8 {
                    return None;
                }
                Some(ServiceUpdateWake {
                    trigger: AutoUpdateTrigger::BackgroundPoll,
                    prerelease_requested: false,
                })
            },
            || true,
            move |_wake| {
                outcomes
                    .pop_front()
                    .unwrap_or(ServiceUpdatePrepareOutcome::UpToDate)
            },
            || (1, 0), // active client present -> WaitForIdle on Prepared
            |_| {},
            || {},
            |_, _| {},
        );

        let waits = observed_waits.lock().unwrap().clone();
        assert_eq!(
            waits,
            vec![
                Duration::from_secs(120),                // 1: initial delay
                Duration::from_secs(5 * 60),             // 2: after TransientError #1
                Duration::from_secs(15 * 60),            // 3: after TransientError #2
                Duration::from_secs(30 * 60),            // 4: after TransientError #3
                Duration::from_secs(60 * 60),            // 5: after TransientError #4
                Duration::from_secs(60 * 60),            // 6: after TransientError #5 (capped)
                SERVICE_UPDATE_POLL_INTERVAL,            // 7: reset on UpToDate (Stable 6h)
                SERVICE_UPDATE_PRERELEASE_POLL_INTERVAL, // 8: live switch to Prerelease (60m)
                Duration::from_secs(15),                 // 9: Prepared waiting for idle (15s)
            ]
        );
    }

    #[test]
    fn service_updater_loop_user_requested_bypasses_backoff_and_failed_handoff_uses_backoff() {
        use crate::auto_update::{AutoUpdateTrigger, ServiceUpdatePrepareOutcome};
        use crate::config::UpdateChannel;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::{Duration, Instant};

        let handoff = Arc::new(ServiceUpdateHandoffBridge::<String>::new());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (trigger_tx, trigger_rx) = mpsc::channel::<ServiceUpdateWake>();
        let (sup_wake_tx, sup_wake_rx) = mpsc::channel::<()>();
        let observed_waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let prepare_step = Arc::new(AtomicUsize::new(0));

        let handoff_bg = Arc::clone(&handoff);
        let stop_bg = Arc::clone(&stop_flag);
        let waits_bg = Arc::clone(&observed_waits);
        let step_bg = Arc::clone(&prepare_step);
        let t = std::thread::spawn(move || {
            drive_service_auto_updater_loop(
                handoff_bg,
                stop_bg,
                Duration::from_secs(120),
                Duration::from_secs(15),
                || UpdateChannel::Stable,
                move |wait_dur, stop| {
                    waits_bg.lock().unwrap().push(wait_dur);
                    while !stop.load(Ordering::SeqCst) {
                        match trigger_rx.recv_timeout(Duration::from_millis(10)) {
                            Ok(wake) => return Some(wake),
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                        }
                    }
                    None
                },
                || true,
                move |_wake| {
                    let n = step_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    match n {
                        1 => ServiceUpdatePrepareOutcome::TransientError,
                        _ => ServiceUpdatePrepareOutcome::Prepared(format!("pkg-{n}")),
                    }
                },
                || (0, 120),
                |_| {},
                || {
                    let _ = sup_wake_tx.send(());
                },
                |_, _| {},
            );
        });

        // 1. BackgroundPoll hits TransientError -> updater enters 5m backoff wait.
        trigger_tx
            .send(ServiceUpdateWake {
                trigger: AutoUpdateTrigger::BackgroundPoll,
                prerelease_requested: false,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while observed_waits.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            observed_waits.lock().unwrap()[1],
            Duration::from_secs(5 * 60)
        );

        // 2. UserRequested wakes immediately despite 5m backoff and resets failure counter on Prepared.
        let t_req = Instant::now();
        trigger_tx
            .send(ServiceUpdateWake {
                trigger: AutoUpdateTrigger::UserRequested,
                prerelease_requested: false,
            })
            .unwrap();
        sup_wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("UserRequested must bypass 5m backoff immediately");
        assert!(
            t_req.elapsed() < Duration::from_secs(1),
            "UserRequested wake should be immediate"
        );
        let pkg = handoff.take_pending().expect("prepared update ready");
        assert_eq!(pkg, "pkg-2");

        // 3. Failed handoff increments consecutive_failures -> schedules 5m retry (NOT 6h).
        handoff.complete_handoff(false);
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while observed_waits.lock().unwrap().len() < 3 && Instant::now() < deadline2 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            observed_waits.lock().unwrap()[2],
            Duration::from_secs(5 * 60),
            "failed handoff must schedule 5m retry backoff instead of 6h"
        );

        stop_flag.store(true, Ordering::SeqCst);
        drop(trigger_tx);
        t.join().expect("updater exits cleanly on stop");
    }
}
