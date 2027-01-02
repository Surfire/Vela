#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Native Windows 10/11 Host entrypoint (`vela-win`).

use anyhow::{Context, Result};
use bytes::Bytes;
use std::collections::HashSet;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, warn};
use tracing_subscriber::fmt::writer::MakeWriterExt as _;
use vela_protocol::{
    AppIconEntry, CursorUpdateHeader, DisplayThumbnailEntry, FastInputOp, FastInputPacket,
    GamepadKind, GamepadState, InputEvent, StillFormat, VideoCodec, WindowInfo,
    WindowLocationEntry, WindowThumbnailEntry,
};
use vela_transport::{TransportError, VelaServer};
use vela_win::audio::WasapiLoopbackController;
use vela_win::ax_tree::{WinAxActionOutcome, WinAxTreeCapture, WinAxTreeEngine};
use vela_win::capture::{
    CaptureConfig, CaptureControl, CaptureExtras, CapturePipeline, CaptureTargetEvent,
    EncodedStillFrame, EncodedVideoFrame, VideoColorMode, capture_display_jpeg_in_memory,
    capture_gdi_still_frame_with_cursor, capture_on_demand_snapshot, probe_capture_backend,
    probe_gpu_encoder_pipeline, probe_gpu_encoder_pipeline_with_color,
    spawn_capture_loop_with_events,
};
#[cfg(windows)]
use vela_win::clipboard;
use vela_win::config::{self, HostConfig};
use vela_win::cursor::CursorTrackerController;
use vela_win::diag_log;
use vela_win::display::vdd::{
    DisplayPlacement, VirtualDisplayManager, VirtualDisplayResult, VirtualDisplaySpec,
};
use vela_win::display::{
    self, DisplayModeStatus, MonitorDescriptor, SharedDisplayGeometry,
    build_display_geometry_snapshots,
};
use vela_win::gamepad::{
    ActiveGamepadSummary, GamepadManager, GamepadRumbleEvent, GamepadStatusSnapshot,
};
use vela_win::health::{self, SERVICE_STATE_SCHEMA_VERSION, SERVICE_STATE_TTL_MS};
use vela_win::input;
use vela_win::keymap::KeyTranslationMode;
use vela_win::lock_screen::{
    self, DesktopCapabilities, DesktopCoordinator, DesktopSwitchPolicy, LockStateMonitor,
    LockStateSnapshot,
};
use vela_win::mdns::MdnsAdvertiser;
use vela_win::pairing::{self, PairingPayload};
use vela_win::service;
use vela_win::session::{
    self, HostPlatform, SessionControlHandle, SessionStatusSnapshot, StartedVideoSession,
    VideoSessionRequest,
};
use vela_win::usb_bridge::{DEFAULT_USB_BRIDGE_PORT, UsbAdbBridgeWatcher};
use vela_win::viewer::{ViewerProbeOptions, run_probe_viewer};
use vela_win::windows_mgr::WindowManager;
use vela_win::windows_mgr::interaction::{
    ActiveAppInfo, ActiveAppWatcher, EditableFocusProber, EditableFocusResult, FocusArbitrator,
    FocusDecision, query_foreground_app,
};

const APP_VERSION: &str = env!("VELA_APP_VERSION");
const APP_BUILD: &str = env!("VELA_APP_BUILD");
const SESSION_AGENT_MUTEX_NAME: &str = r"Global\VelaWinSessionAgent";
const DESKTOP_HOST_MUTEX_NAME: &str = r"Local\VelaWinHost";
const SERVICE_STATE_MAX_AGE_MS: u64 = SERVICE_STATE_TTL_MS;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CliOptions {
    smoke: bool,
    probe_capture: bool,
    probe_encoder: bool,
    probe_viewer_addr: Option<String>,
    probe_viewer_token: Option<String>,
    probe_viewer_fp: Option<String>,
    probe_viewer_display: Option<String>,
    probe_viewer_seconds: u64,
    probe_viewer_no_audio: bool,
    open_viewer: bool,
    headless: bool,
    print_pairing_once: bool,
    start_hidden: bool,
    service: bool,
    install_service: bool,
    uninstall_service: bool,
    complete_service_update: bool,
    cleanup_old_exe: bool,
    trigger_update: bool,
    trigger_update_prerelease: bool,
    session_agent: bool,
    no_vdd: bool,
    port_override: Option<u16>,
}

fn parse_cli_args<I>(args: I) -> Result<CliOptions>
where
    I: IntoIterator<Item = OsString>,
{
    let mut opts = CliOptions {
        probe_viewer_seconds: 8,
        ..CliOptions::default()
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--smoke" {
            opts.smoke = true;
        } else if arg == "--probe-capture" {
            opts.probe_capture = true;
        } else if arg == "--probe-encoder" {
            opts.probe_encoder = true;
        } else if arg == "--probe-viewer" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--probe-viewer requires host:port"))?;
            opts.probe_viewer_addr = Some(val.to_string_lossy().into_owned());
        } else if arg == "--token" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--token requires a pairing token"))?;
            opts.probe_viewer_token = Some(val.to_string_lossy().into_owned());
        } else if arg == "--fp" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--fp requires a fingerprint hex string"))?;
            opts.probe_viewer_fp = Some(val.to_string_lossy().into_owned());
        } else if arg == "--display" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--display requires a display target id"))?;
            opts.probe_viewer_display = Some(val.to_string_lossy().into_owned());
        } else if arg == "--seconds" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--seconds requires a positive integer"))?;
            opts.probe_viewer_seconds = val
                .to_string_lossy()
                .parse::<u64>()
                .map_err(|_| anyhow::anyhow!("invalid --seconds value"))?;
        } else if arg == "--no-audio" {
            opts.probe_viewer_no_audio = true;
        } else if arg == "--viewer" {
            opts.open_viewer = true;
        } else if arg == "--headless" {
            opts.headless = true;
        } else if arg == "--print-pairing-once" {
            opts.print_pairing_once = true;
        } else if arg == "--background" || arg == "--hidden" {
            opts.start_hidden = true;
        } else if arg == "--service" {
            opts.service = true;
        } else if arg == "--install-service" {
            opts.install_service = true;
        } else if arg == "--uninstall-service" {
            opts.uninstall_service = true;
        } else if arg == "--complete-service-update" {
            opts.complete_service_update = true;
        } else if arg == "--cleanup-old-exe" {
            opts.cleanup_old_exe = true;
        } else if arg == "--trigger-update" {
            opts.trigger_update = true;
        } else if arg == "--prerelease" {
            opts.trigger_update_prerelease = true;
        } else if arg == "--session-agent" {
            opts.session_agent = true;
        } else if arg == "--no-vdd" {
            opts.no_vdd = true;
        } else if arg == "--port" {
            let val = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--port requires a numeric port"))?;
            let port: u16 = val
                .to_string_lossy()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid --port value"))?;
            opts.port_override = Some(port);
        } else {
            anyhow::bail!("unknown argument: {}", arg.to_string_lossy());
        }
    }
    Ok(opts)
}

/// Named Win32 mutex guard coordinating single-instance `--session-agent` execution.
struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

/// Acquires a Windows named mutex for single-instance coordination, retrying briefly during
/// rapid session switches while a departing instance exits. Returns `Ok(None)` if another
/// instance remains active after the grace window.
fn acquire_single_instance_guard(
    mutex_name: &str,
    max_attempts: usize,
) -> Result<Option<SingleInstanceGuard>> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::HSTRING;

        let attempts = max_attempts.max(1);
        let wide = HSTRING::from(mutex_name);
        for attempt in 0..attempts {
            let handle = unsafe { CreateMutexW(None, false, &wide) }
                .with_context(|| format!("CreateMutexW({mutex_name}) failed"))?;
            let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            if !already_exists {
                return Ok(Some(SingleInstanceGuard { handle }));
            }
            unsafe {
                let _ = CloseHandle(handle);
            }
            if attempt + 1 < attempts {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        Ok(None)
    }
    #[cfg(not(windows))]
    {
        let _ = (mutex_name, max_attempts);
        Ok(Some(SingleInstanceGuard {}))
    }
}

// Only a confirmed absence of the service permits the desktop's separate pairing store.
fn needs_service_companion(status: health::ScmServiceStatus, agent_running: bool) -> bool {
    agent_running
        || !matches!(
            status,
            health::ScmServiceStatus::NotInstalled | health::ScmServiceStatus::Unsupported
        )
}

/// Checks whether a live `VelaHostService` `--session-agent` currently holds the global mutex.
///
/// Treats both an opened handle and `ERROR_ACCESS_DENIED` as active because a `LocalSystem`-owned
/// `Global\` mutex resolves by name before DACL checks from standard interactive user processes.
fn is_session_agent_running() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
        use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS};
        use windows::core::{HRESULT, HSTRING};

        // Standard Win32 `SYNCHRONIZE` access right (`0x0010_0000`).
        const SYNCHRONIZE_ACCESS: SYNCHRONIZATION_ACCESS_RIGHTS =
            SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000);
        let wide = HSTRING::from(SESSION_AGENT_MUTEX_NAME);
        match unsafe { OpenMutexW(SYNCHRONIZE_ACCESS, false, &wide) } {
            Ok(handle) => {
                if !handle.is_invalid() {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                }
                true
            }
            Err(err) => err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0),
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn is_addr_in_use(err: &TransportError) -> bool {
    matches!(err, TransportError::Io(io_err) if io_err.kind() == std::io::ErrorKind::AddrInUse)
}

/// Formats the optional one-time `--headless` pairing stdout line.
///
/// Never emits `PAIRING_JSON` or `pairing_token` to stdout by default; callers MUST pass
/// `--print-pairing-once` explicitly alongside `--headless` to opt in to printing credentials.
fn format_headless_pairing_stdout(pairing: &PairingPayload, opts: &CliOptions) -> Option<String> {
    if opts.headless && opts.print_pairing_once {
        Some(format!("PAIRING_JSON={}", pairing.to_json()))
    } else {
        None
    }
}

/// Removes `service-state.json` on drop when the `SYSTEM` session agent shuts down.
struct ServiceStateCleanupGuard(bool);

impl Drop for ServiceStateCleanupGuard {
    fn drop(&mut self) {
        if self.0 {
            config::remove_service_state();
        }
    }
}

/// Queries seconds since the last local interactive keyboard/mouse event in the current desktop
/// session via `GetLastInputInfo` (`None` on non-Windows or pre-login desktops without input state).
fn probe_local_hid_idle_secs() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetTickCount64;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut lii).as_bool() } {
            let now32 = (unsafe { GetTickCount64() }) as u32;
            let elapsed_ms = now32.wrapping_sub(lii.dwTime) as u64;
            Some(elapsed_ms / 1_000)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Returns `(path, is_live_ntfs_path)` for the current process on Windows via
/// `QueryFullProcessImageNameW` (which reflects in-place renames to `.old` / `.old.<ts>`),
/// falling back to `(std::env::current_exe(), false)`.
fn current_live_process_image_path() -> Result<(PathBuf, bool)> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
        use windows::Win32::System::Threading::{
            GetCurrentProcess, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
        };
        use windows::core::{HRESULT, PWSTR};

        let mut capacity = 1024usize;
        while capacity <= 32_768 {
            let mut buf = vec![0u16; capacity];
            let mut len = buf.len() as u32;
            match unsafe {
                QueryFullProcessImageNameW(
                    GetCurrentProcess(),
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                )
            } {
                Ok(()) if len > 0 => {
                    let full = String::from_utf16_lossy(&buf[..len as usize]);
                    if !full.trim().is_empty() {
                        return Ok((PathBuf::from(full), true));
                    }
                    break;
                }
                Ok(()) => break,
                Err(err) if err.code() == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0) => {
                    capacity *= 2;
                }
                Err(_) => break,
            }
        }
    }
    Ok((
        std::env::current_exe().context("failed to resolve current tray exe")?,
        false,
    ))
}

/// Interactive user-session tray self-handoff check (NEVER runs in Session 0 `VelaHostService`):
/// detects when the running tray image has been retired (`.old` / `.old.<ts>`) OR when
/// live `VelaHostService` metadata / target-scoped `update-status.json` (`Succeeded`) reports a
/// strictly newer installed release, validates target reparse points + Authenticode + anti-loop
/// guard, repoints stale per-user `HKCU\...\Run\Vela` if applicable, and returns
/// `(canonical_exe, guard_value)`.
fn try_handoff_interactive_tray() -> Result<Option<(PathBuf, String)>> {
    let (current_image, current_image_is_live_ntfs_path) = current_live_process_image_path()?;
    let service_running = service::query_service_scm_status() == health::ScmServiceStatus::Running;
    let running_service_release: Option<(String, Option<String>)> = if service_running {
        if let Some(marker) = config::read_service_instance_marker()
            && marker.service_pid != 0
            && service::is_process_alive(marker.service_pid)
            && !marker.service_version.trim().is_empty()
        {
            Some((
                marker.service_version,
                (!marker.service_build.trim().is_empty()).then_some(marker.service_build),
            ))
        } else if let Some(state) = config::read_fresh_service_state(SERVICE_STATE_MAX_AGE_MS)
            && !state.service_version.trim().is_empty()
        {
            Some((state.service_version, None))
        } else {
            None
        }
    } else {
        None
    };

    let service_exe = service::staged_service_exe_path();
    let Some(canonical_exe) = vela_win::auto_update::resolve_tray_handoff_canonical_exe(
        &current_image,
        &service_exe,
        service_running,
    ) else {
        return Ok(None);
    };
    let update_status = vela_win::auto_update::read_update_status_for_tray_target(&canonical_exe);
    let canonical_exe_exists =
        canonical_exe.is_file() && std::fs::metadata(&canonical_exe).is_ok_and(|m| m.len() > 0);
    let handoff_guard_env = std::env::var(vela_win::auto_update::TRAY_HANDOFF_GUARD_ENV).ok();
    let service_release_ref = running_service_release
        .as_ref()
        .map(|(v, b)| (v.as_str(), b.as_deref()));

    let decision = vela_win::auto_update::decide_interactive_tray_self_handoff(
        &vela_win::auto_update::TraySelfHandoffInput {
            current_image_path: &current_image,
            current_image_is_live_ntfs_path,
            canonical_exe_path: &canonical_exe,
            canonical_exe_exists,
            running_version: APP_VERSION,
            running_build: Some(APP_BUILD),
            update_status: update_status.as_ref(),
            running_service_release: service_release_ref,
            handoff_guard_env: handoff_guard_env.as_deref(),
        },
    );
    let vela_win::auto_update::TraySelfHandoffDecision::Handoff {
        target_exe,
        reason,
        guard_value,
    } = decision
    else {
        return Ok(None);
    };

    config::reject_if_reparse_point(&target_exe)?;
    if let Some(parent) = target_exe.parent() {
        config::reject_dir_and_parent_reparse_points(parent)?;
    }
    if matches!(
        vela_win::updater::verify_authenticode_signature(&target_exe)?,
        vela_win::updater::AuthenticodeStatus::Invalid { .. }
    ) {
        anyhow::bail!(
            "refusing interactive tray handoff to invalid Authenticode binary {}",
            target_exe.display()
        );
    }

    if service::is_safe_service_binary_path(&target_exe) {
        let current_for_run =
            vela_win::auto_update::canonical_exe_path_from_retired_image(&current_image)
                .unwrap_or_else(|| current_image.clone());
        if service::is_per_user_vela_exe_path(&current_for_run) {
            match config::repoint_hkcu_run_if_pointing_to(&current_for_run, &target_exe) {
                Ok(true) => info!(
                    "Updated HKCU Run\\Vela from stale per-user path {} to {}",
                    current_for_run.display(),
                    target_exe.display()
                ),
                Ok(false) => {}
                Err(err) => warn!("Failed to repoint HKCU Run\\Vela during tray handoff: {err:#}"),
            }
        }
        let newer_ver = running_service_release
            .as_ref()
            .map(|(v, _)| v.as_str())
            .or_else(|| {
                update_status
                    .as_ref()
                    .filter(|s| s.phase == vela_win::auto_update::UpdateStatusPhase::Succeeded)
                    .map(|s| s.current_version.as_str())
            });
        if let Some(ver) = newer_ver {
            let _ = vela_win::auto_update::update_hkcu_uninstall_display_version(ver);
        }
    }

    info!(
        "Interactive tray self-handoff triggered ({reason:?}): {} -> {}",
        current_image.display(),
        target_exe.display()
    );
    Ok(Some((target_exe, guard_value)))
}

fn spawn_companion_handoff(
    exe_path: &std::path::Path,
    background: bool,
    open_viewer: bool,
    handoff_guard: Option<&str>,
) -> Result<()> {
    config::reject_if_reparse_point(exe_path)?;
    let mut cmd = std::process::Command::new(exe_path);
    if background {
        cmd.arg("--background");
    }
    if open_viewer {
        cmd.arg("--viewer");
    }
    cmd.arg(service::CLEANUP_OLD_EXE_FLAG);
    if let Some(guard) = handoff_guard {
        cmd.env(vela_win::auto_update::TRAY_HANDOFF_GUARD_ENV, guard);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP.0);
    }
    cmd.spawn()
        .with_context(|| format!("failed to launch companion handoff {}", exe_path.display()))?;
    Ok(())
}

/// Stages a verified copy of `%ProgramFiles%\Vela\vela-win.exe` into `{localappdata}\Programs\Vela\vela-win.exe.new`
/// (alongside `current_exe`) and performs an atomic zero-UAC `swap_running_executable` whenever
/// `VelaHostService` is running a strictly newer `(service_version, service_build)` than this
/// interactive companion process.
fn try_self_sync_companion_to_service_binary() -> Result<Option<PathBuf>> {
    if service::query_service_scm_status() != health::ScmServiceStatus::Running {
        return Ok(None);
    }
    let Some(marker) = config::read_service_instance_marker() else {
        return Ok(None);
    };
    if marker.service_pid == 0 || !service::is_process_alive(marker.service_pid) {
        return Ok(None);
    }
    let svc_build =
        (!marker.service_build.trim().is_empty()).then_some(marker.service_build.as_str());
    if !vela_win::updater::is_newer_release(
        &marker.service_version,
        svc_build,
        APP_VERSION,
        Some(APP_BUILD),
    ) {
        return Ok(None);
    }

    let service_exe = service::staged_service_exe_path();
    if !service::is_safe_service_binary_path(&service_exe) || !service_exe.is_file() {
        return Ok(None);
    }
    config::reject_if_reparse_point(&service_exe)?;
    if let Some(parent) = service_exe.parent() {
        config::reject_dir_and_parent_reparse_points(parent)?;
    }
    if matches!(
        vela_win::updater::verify_authenticode_signature(&service_exe)?,
        vela_win::updater::AuthenticodeStatus::Invalid { .. }
    ) {
        anyhow::bail!(
            "refusing companion self-sync from invalid Authenticode service binary {}",
            service_exe.display()
        );
    }

    let current_exe = std::env::current_exe().context("failed to resolve current companion exe")?;
    if service::is_safe_service_binary_path(&current_exe)
        || !vela_win::auto_update::is_exe_dir_user_writable(&current_exe)
    {
        return Ok(None);
    }

    let mut new_os = current_exe.as_os_str().to_os_string();
    new_os.push(".new");
    let staged_new_exe = PathBuf::from(new_os);
    config::reject_if_reparse_point(&staged_new_exe)?;
    if staged_new_exe.exists() {
        let _ = std::fs::remove_file(&staged_new_exe);
    }

    {
        use std::io::Write as _;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        let mut dst = opts.open(&staged_new_exe).with_context(|| {
            format!(
                "failed to create companion staging file {}",
                staged_new_exe.display()
            )
        })?;
        let mut src = std::fs::File::open(&service_exe)?;
        if let Err(err) = (|| -> Result<()> {
            std::io::copy(&mut src, &mut dst)?;
            dst.flush()?;
            dst.sync_all()?;
            Ok(())
        })() {
            drop(dst);
            let _ = std::fs::remove_file(&staged_new_exe);
            return Err(err);
        }
    }

    let backup_old = vela_win::auto_update::backup_old_exe_path(&current_exe);
    if let Err(err) =
        vela_win::auto_update::swap_running_executable(&current_exe, &staged_new_exe, &backup_old)
    {
        let _ = std::fs::remove_file(&staged_new_exe);
        return Err(err);
    }
    let _ = vela_win::auto_update::update_hkcu_uninstall_display_version(&marker.service_version);
    Ok(Some(current_exe))
}

fn spawn_relaunched_self(exe_path: &std::path::Path, background: bool) -> Result<()> {
    config::reject_if_reparse_point(exe_path)?;
    let mut cmd = std::process::Command::new(exe_path);
    if background {
        cmd.arg("--background");
    }
    cmd.arg(service::CLEANUP_OLD_EXE_FLAG);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP.0);
    }
    cmd.spawn()
        .with_context(|| format!("failed to relaunch upgraded {}", exe_path.display()))?;
    Ok(())
}

/// Waits briefly for a freshly spawned `--session-agent` to write `service-state.json`, falling
/// back to local host placeholders (populated automatically on the 2s companion refresh tick).
fn wait_for_initial_service_state(
    fallback_port: u16,
    prefer_virtual_display: bool,
) -> config::ServiceRuntimeState {
    for attempt in 0..10 {
        if let Some(state) = config::read_fresh_service_state(SERVICE_STATE_MAX_AGE_MS) {
            return state;
        }
        if attempt < 9 && is_session_agent_running() {
            std::thread::sleep(std::time::Duration::from_millis(150));
        } else {
            break;
        }
    }
    let host_name = pairing::detect_host_name();
    let (lan_ip, tailscale_ip) = pairing::detect_local_ipv4s();
    let vdd_driver = vela_win::ui_window::format_vdd_driver_label(
        vela_win::display::vdd::detect_installed_vdd_driver_if_enabled(prefer_virtual_display),
    )
    .to_string();
    config::ServiceRuntimeState {
        host_name,
        lan_ip,
        tailscale_ip,
        port: fallback_port,
        fingerprint: String::new(),
        p2p_endpoint_id: String::new(),
        pairing_token: None,
        authorized_peer_count: 0,
        vdd_driver,
        connected: false,
        client_name: String::new(),
        rtt_ms: 0,
        bitrate_kbps: 0,
        updated_unix_ms: 0,
        ..Default::default()
    }
}

fn run_service_companion_ui(
    rt: tokio::runtime::Runtime,
    cfg: HostConfig,
    initial_state: config::ServiceRuntimeState,
    start_hidden: bool,
    open_viewer_tab: bool,
) -> Result<()> {
    #[cfg(windows)]
    {
        let prefer_virtual_flag = Arc::new(AtomicBool::new(cfg.prefer_virtual_display));
        let config_arc = Arc::new(RwLock::new(cfg));
        let initial_port = initial_state.port;
        let initial_usb_bridge_port = initial_state
            .usb_bridge_port
            .unwrap_or(DEFAULT_USB_BRIDGE_PORT);
        let companion_state = Arc::new(RwLock::new(initial_state));
        let (host_clip_tx, _) = broadcast::channel::<String>(4);
        let (_status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());
        let usb_evidence = Arc::new(Mutex::new(health::UsbWatcherEvidence {
            tool_available: false,
            bridge_tcp_port: initial_usb_bridge_port,
            quic_udp_port: initial_port,
            ..Default::default()
        }));
        let status_changed_pending = Arc::new(AtomicBool::new(false));
        let shell_hwnd_slot = Arc::new(std::sync::atomic::AtomicIsize::new(0));
        let usb_ev_cb = Arc::clone(&usb_evidence);
        let pending_cb = Arc::clone(&status_changed_pending);
        let hwnd_cb = Arc::clone(&shell_hwnd_slot);
        let usb_watcher = Arc::new(UsbAdbBridgeWatcher::start_with_observer(
            initial_usb_bridge_port,
            initial_port,
            move |ev| {
                if let Ok(mut guard) = usb_ev_cb.lock() {
                    *guard = ev;
                }
                windows_shell::post_status_changed_coalesced(&hwnd_cb, &pending_cb);
            },
        ));
        windows_shell::run_service_companion_shell(
            rt.handle().clone(),
            companion_state,
            config_arc,
            prefer_virtual_flag,
            host_clip_tx,
            status_rx,
            usb_watcher,
            usb_evidence,
            status_changed_pending,
            shell_hwnd_slot,
            start_hidden,
            open_viewer_tab,
        )?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (cfg, start_hidden, open_viewer_tab);
        info!(
            "Running Vela Service Companion Viewer (port={}, fp={}...); press Ctrl+C to exit.",
            initial_state.port,
            &initial_state.fingerprint[..initial_state.fingerprint.len().min(16)]
        );
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct SessionDisplayBinding {
    device_name: Option<String>,
    is_virtual_override: Option<bool>,
}

#[cfg(test)]
fn resolve_target_bounds_against_monitors(
    monitors: &[MonitorDescriptor],
    binding: &SessionDisplayBinding,
    vdd_active_device: Option<&str>,
    prefer_virtual_default: bool,
) -> Option<(i32, i32, i32, i32)> {
    if let Some(ref dev) = binding.device_name {
        // Explicit target binding must never silently fall back to physical primary when the
        // target monitor disappears; return `None` so input halts and reselection is requested.
        return display::find_monitor_bounds_for_device(monitors, dev);
    }
    if binding.is_virtual_override == Some(false) {
        return display::select_active_display(monitors, false)
            .1
            .map(|m| (m.left, m.top, i32::from(m.width), i32::from(m.height)));
    }
    let effective_prefer_virtual = binding
        .is_virtual_override
        .unwrap_or(prefer_virtual_default);
    if effective_prefer_virtual
        && let Some(vdd_dev) = vdd_active_device
        && let Some(bounds) = display::find_monitor_bounds_for_device(monitors, vdd_dev)
    {
        return Some(bounds);
    }
    display::select_active_display(monitors, effective_prefer_virtual)
        .1
        .map(|m| (m.left, m.top, i32::from(m.width), i32::from(m.height)))
}

/// Live OS-backed `HostPlatform` bridging `SessionController` to Win32/WGC/MF/WASAPI/VDD/UIA backends.
struct LiveWindowsPlatform {
    host_name: String,
    p2p_endpoint_id: String,
    config: Arc<RwLock<HostConfig>>,
    prefer_virtual_flag: Arc<AtomicBool>,
    session_target: Arc<RwLock<SessionDisplayBinding>>,
    vdd: Arc<VirtualDisplayManager>,
    desktop_coordinator: Arc<DesktopCoordinator>,
    shared_geometry: Arc<SharedDisplayGeometry>,
    input_worker: input::Win32InputWorker,
    windows_mgr: WindowManager,
    active_app_watcher: ActiveAppWatcher,
    focus_prober: Mutex<Option<EditableFocusProber>>,
    focus_arbitrator: Arc<FocusArbitrator>,
    lock_monitor: Mutex<Option<LockStateMonitor>>,
    audio: WasapiLoopbackController,
    cursor: CursorTrackerController,
    host_clip_tx: broadcast::Sender<String>,
    workspace_profiles: Arc<session::WorkspaceProfileStore>,
    telemetry: Arc<session::SessionTelemetry>,
    client_mic: Arc<session::ClientMicReceiver>,
    gamepad_manager: Arc<GamepadManager>,
    ax_tree: WinAxTreeEngine,
    emergency_stop_monitor: Mutex<Option<vela_win::emergency_stop::EmergencyStopMonitor>>,
}

impl LiveWindowsPlatform {
    fn new(
        host_name: String,
        p2p_endpoint_id: String,
        config: Arc<RwLock<HostConfig>>,
        prefer_virtual_flag: Arc<AtomicBool>,
        vdd: Arc<VirtualDisplayManager>,
        host_clip_tx: broadcast::Sender<String>,
    ) -> Self {
        let initial_lock = lock_screen::probe_lock_state();
        let desktop_coordinator = Arc::new(DesktopCoordinator::new(
            service::current_windows_session_id().unwrap_or(0),
            &initial_lock,
            DesktopCapabilities::from_system_privilege(service::is_running_as_system()),
        ));
        let shared_geometry = Arc::new(SharedDisplayGeometry::new());
        let focus_arbitrator = Arc::new(FocusArbitrator::new());
        let cursor = CursorTrackerController::new();
        let input_worker =
            input::Win32InputWorker::spawn_with_epoch(desktop_coordinator.epoch_handle());
        let cursor_notifier = cursor.notifier();
        input_worker.set_pointer_move_callback(Some(Arc::new(move |pt, seq| {
            cursor_notifier.notify_pointer_moved(pt, seq);
        })));
        input_worker.set_os_cursor_hidden_flag(Some(cursor.os_cursor_hidden_flag()));
        input_worker.set_relative_mode_flag(Some(cursor.relative_mode_flag()));
        input_worker.set_focus_arbitrator(Some(Arc::clone(&focus_arbitrator)));
        let platform = Self {
            host_name,
            p2p_endpoint_id,
            config,
            prefer_virtual_flag,
            session_target: Arc::new(RwLock::new(SessionDisplayBinding::default())),
            vdd,
            desktop_coordinator,
            shared_geometry,
            input_worker,
            windows_mgr: WindowManager::new(),
            active_app_watcher: ActiveAppWatcher::new(),
            focus_prober: Mutex::new(None),
            focus_arbitrator,
            lock_monitor: Mutex::new(None),
            audio: WasapiLoopbackController::new(),
            cursor,
            host_clip_tx,
            workspace_profiles: Arc::new(session::WorkspaceProfileStore::load_default()),
            telemetry: {
                let t = Arc::new(session::SessionTelemetry::from_env());
                if t.is_enabled() {
                    info!(
                        "[vela-diagnostics] Opt-in telemetry enabled via {}=1 (redacted zero-PII export active)",
                        session::DIAGNOSTICS_ENV_VAR
                    );
                }
                t
            },
            client_mic: Arc::new(session::ClientMicReceiver::new()),
            gamepad_manager: Arc::new(GamepadManager::new_default()),
            ax_tree: WinAxTreeEngine::new(),
            emergency_stop_monitor: Mutex::new(None),
        };
        platform.refresh_current_geometry(None);
        platform
    }

    fn prefer_virtual(&self) -> bool {
        self.prefer_virtual_flag.load(Ordering::Relaxed)
    }

    fn effective_prefer_virtual(&self) -> bool {
        self.session_target
            .read()
            .ok()
            .and_then(|g| g.is_virtual_override)
            .unwrap_or_else(|| self.prefer_virtual())
    }

    fn refresh_current_geometry(&self, encoded_override: Option<(&str, u16, u16)>) {
        HostPlatform::refresh_shared_geometry(
            self,
            self.desktop_coordinator.epoch(),
            encoded_override,
        );
    }

    fn resolved_monitor_bounds(&self) -> (i32, i32, i32, i32) {
        if let Some(geo) = self.shared_geometry.load_active() {
            return geo.monitor_rect_px.to_tuple();
        }
        if self.shared_geometry.is_target_missing() {
            return (0, 0, 1920, 1080);
        }
        self.refresh_current_geometry(None);
        self.shared_geometry
            .load_active()
            .map(|g| g.monitor_rect_px.to_tuple())
            .unwrap_or((0, 0, 1920, 1080))
    }
}

impl HostPlatform for LiveWindowsPlatform {
    fn host_name(&self) -> String {
        self.host_name.clone()
    }

    fn p2p_endpoint_id(&self) -> String {
        self.p2p_endpoint_id.clone()
    }

    fn downloads_dir(&self) -> PathBuf {
        config::default_downloads_dir()
    }

    fn display_status(&self) -> DisplayModeStatus {
        if let Some(dev) = self
            .session_target
            .read()
            .ok()
            .and_then(|g| g.device_name.clone())
        {
            let monitors = display::enumerate_monitors();
            if let Some(m) = monitors
                .iter()
                .find(|m| m.device_name.eq_ignore_ascii_case(&dev))
            {
                let label = if m.adapter_string.trim().is_empty() {
                    m.device_name.clone()
                } else {
                    m.adapter_string.clone()
                };
                return DisplayModeStatus {
                    has_virtual_display: m.is_virtual,
                    active_monitor_name: label,
                    width: m.width.max(640),
                    height: m.height.max(480),
                    scale: m.scale.clamp(1, 3),
                };
            }
        }
        display::probe_displays(self.effective_prefer_virtual())
    }

    fn prefers_virtual_display(&self) -> bool {
        self.prefer_virtual()
    }

    fn virtual_display_as_primary(&self) -> bool {
        self.config
            .read()
            .map(|c| c.virtual_display_as_primary)
            .unwrap_or(false)
    }

    fn virtual_display_supported(&self) -> bool {
        self.vdd.detected_driver().is_available()
            || display::enumerate_monitors().iter().any(|m| m.is_virtual)
    }

    fn enumerate_displays(&self) -> Vec<MonitorDescriptor> {
        display::enumerate_monitors()
    }

    fn bind_session_display_target(&self, device_name: Option<String>, is_virtual: bool) {
        if let Ok(mut guard) = self.session_target.write() {
            guard.device_name = device_name;
            guard.is_virtual_override = Some(is_virtual);
        }
        self.input_worker.reset_virtual_cursor();
        self.refresh_current_geometry(None);
    }

    fn clear_session_display_target(&self) {
        if let Ok(mut guard) = self.session_target.write() {
            *guard = SessionDisplayBinding::default();
        }
        self.input_worker.reset_virtual_cursor();
        self.shared_geometry.clear_binding();
        self.refresh_current_geometry(None);
    }

    fn clipboard_sync_enabled(&self) -> bool {
        self.config.read().map(|c| c.clipboard_sync).unwrap_or(true)
    }

    fn target_monitor_bounds(&self) -> (i32, i32, i32, i32) {
        self.resolved_monitor_bounds()
    }

    fn current_cursor_screen_pos(&self) -> Option<(i32, i32)> {
        input::current_cursor_screen_pos()
    }

    fn ensure_virtual_display(&self, spec: VirtualDisplaySpec) -> Option<VirtualDisplayResult> {
        if !self.effective_prefer_virtual() {
            let _ = self.vdd.restore_and_release();
            self.refresh_current_geometry(None);
            return None;
        }
        if let Ok(cfg) = self.config.read() {
            self.vdd
                .set_auto_detach_virtual_display(cfg.auto_detach_virtual_display);
            self.vdd
                .set_virtual_display_as_primary(cfg.virtual_display_as_primary);
        }
        let res = self.vdd.ensure_display(spec);
        self.refresh_current_geometry(None);
        Some(res)
    }

    fn set_display_placement(&self, placement: DisplayPlacement) -> Option<VirtualDisplayResult> {
        let res = self.vdd.set_placement(placement);
        self.refresh_current_geometry(None);
        res
    }

    fn active_display_device_name(&self) -> Option<String> {
        self.session_target
            .read()
            .ok()
            .and_then(|g| g.device_name.clone())
            .or_else(|| self.vdd.active_device_name())
    }

    fn is_active_display_hdr(&self, target_device_name: Option<&str>) -> bool {
        vela_win::capture::is_display_hdr(self.effective_prefer_virtual(), target_device_name)
    }

    fn reconcile_virtual_display_hdr(
        &self,
        client_supports_hdr_pq: bool,
        requested_color_mode: VideoColorMode,
    ) -> bool {
        self.vdd
            .reconcile_virtual_display_hdr(client_supports_hdr_pq, requested_color_mode)
    }

    fn restore_virtual_display(&self) {
        let auto_detach = self
            .config
            .read()
            .map(|c| c.auto_detach_virtual_display)
            .unwrap_or(true);
        self.vdd.set_auto_detach_virtual_display(auto_detach);
        let _ = self.vdd.restore_and_release_with_detach(auto_detach);
        self.refresh_current_geometry(None);
    }

    fn restore_virtual_display_without_detach(&self) {
        let _ = self.vdd.restore_and_release_with_detach(false);
        self.refresh_current_geometry(None);
    }

    fn begin_vdd_lease_generation(&self) -> u64 {
        self.vdd.begin_session_lease_generation()
    }

    fn restore_virtual_display_for_generation(&self, generation: u64, allow_detach: bool) {
        let auto_detach = allow_detach
            && self
                .config
                .read()
                .map(|c| c.auto_detach_virtual_display)
                .unwrap_or(true);
        self.vdd.set_auto_detach_virtual_display(auto_detach);
        let _ = self
            .vdd
            .restore_and_release_for_generation(generation, auto_detach);
        self.refresh_current_geometry(None);
    }

    fn desktop_coordinator(&self) -> Option<Arc<DesktopCoordinator>> {
        Some(Arc::clone(&self.desktop_coordinator))
    }

    fn shared_display_geometry(&self) -> Option<Arc<SharedDisplayGeometry>> {
        Some(Arc::clone(&self.shared_geometry))
    }

    fn refresh_shared_geometry(
        &self,
        desktop_epoch: u64,
        encoded_override: Option<(&str, u16, u16)>,
    ) {
        let binding = self
            .session_target
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let monitors = display::enumerate_monitors();
        let effective_epoch = if desktop_epoch == 0 {
            self.desktop_coordinator.epoch()
        } else {
            desktop_epoch
        };
        let snapshots =
            build_display_geometry_snapshots(&monitors, effective_epoch, encoded_override);
        if let Some(ref explicit_dev) = binding.device_name {
            let _ =
                self.shared_geometry
                    .bind_and_refresh(snapshots, None, Some(explicit_dev.as_str()));
            return;
        }
        let effective_prefer_virtual = binding
            .is_virtual_override
            .unwrap_or_else(|| self.prefer_virtual());
        if effective_prefer_virtual
            && let Some(vdd_dev) = self.vdd.active_device_name()
            && snapshots
                .iter()
                .any(|s| s.device_name.eq_ignore_ascii_case(&vdd_dev))
        {
            let _ = self
                .shared_geometry
                .bind_and_refresh(snapshots, None, Some(vdd_dev.as_str()));
            return;
        }
        let _ = self.shared_geometry.bind_and_refresh(snapshots, None, None);
    }

    fn set_desktop_epoch(&self, epoch: u64) {
        self.input_worker.set_active_desktop_epoch(epoch);
    }

    fn set_logical_delta_mode(&self, enabled: bool) {
        self.input_worker.set_logical_delta_mode(enabled);
    }

    fn inject_input(&self, event: &InputEvent) {
        // Check `Ctrl+Alt+Del` (`SendSAS`) gated by `allows_sas_chord()` BEFORE `required_input_policy()`
        // so SAS always works on `PreLogon`, `Locked`, `SecurePrompt`, and `Transitioning`!
        if let Some(down) = input::intercept_sas_key(event) {
            if self.desktop_coordinator.allows_sas_chord() {
                self.focus_arbitrator.record_remote_input_now();
                if down && let Err(err) = lock_screen::trigger_secure_attention_sequence() {
                    warn!("Windows SendSAS trigger failed: {err:#}");
                }
            }
            return;
        }
        let Some(policy) = self.desktop_coordinator.required_input_policy() else {
            return;
        };
        self.inject_input_with_policy(event, policy);
    }

    fn inject_input_with_policy(&self, event: &InputEvent, policy: DesktopSwitchPolicy) {
        if let Some(down) = input::intercept_sas_key(event) {
            if self.desktop_coordinator.allows_sas_chord() {
                self.focus_arbitrator.record_remote_input_now();
                if down && let Err(err) = lock_screen::trigger_secure_attention_sequence() {
                    warn!("Windows SendSAS trigger failed: {err:#}");
                }
            }
            return;
        }
        if self.shared_geometry.is_target_missing() {
            return;
        }
        let Some(geo) = self.shared_geometry.load_active() else {
            return;
        };
        let bounds = geo.monitor_rect_px.to_tuple();
        let epoch = self.desktop_coordinator.epoch();
        self.focus_arbitrator.record_remote_input_now();
        self.input_worker.send_input_with_geometry_and_policy(
            event.clone(),
            bounds,
            Some(geo),
            Some(epoch),
            policy,
        );
    }

    fn inject_winlogon_unlock_text(
        &self,
        text: &str,
        wake_curtain_first: bool,
        press_enter: bool,
        cancel: Arc<AtomicBool>,
    ) {
        self.focus_arbitrator.record_remote_input_now();
        let _ = input::dispatch_winlogon_unlock_text_cancellable(
            text,
            wake_curtain_first,
            press_enter,
            cancel,
        );
        self.focus_arbitrator.record_remote_input_now();
    }

    fn inject_fast_input(&self, pkt: &FastInputPacket) {
        let Some(policy) = self.desktop_coordinator.required_input_policy() else {
            return;
        };
        self.inject_fast_input_with_policy(pkt, policy);
    }

    fn inject_fast_input_with_policy(&self, pkt: &FastInputPacket, policy: DesktopSwitchPolicy) {
        if self.shared_geometry.is_target_missing() {
            return;
        }
        self.focus_arbitrator.record_remote_input_now();
        if matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState)) {
            if policy == DesktopSwitchPolicy::DefaultOnly
                && let Ok(state) = GamepadState::from_fast_packet(pkt)
            {
                self.gamepad_manager.update_state(&state);
            }
            return;
        }
        let Some(geo) = self.shared_geometry.load_active() else {
            return;
        };
        let bounds = geo.monitor_rect_px.to_tuple();
        let epoch = self.desktop_coordinator.epoch();
        self.input_worker.send_fast_input_with_geometry_and_policy(
            *pkt,
            bounds,
            Some(geo),
            Some(epoch),
            policy,
        );
    }

    fn release_all_keys(&self) {
        self.input_worker.release_all_keys();
        self.gamepad_manager.reset_all_neutral();
    }

    fn set_windows_native_keys(&self, enabled: bool) {
        self.input_worker.set_key_translation_mode(if enabled {
            KeyTranslationMode::WindowsNative
        } else {
            KeyTranslationMode::MacAdaptive
        });
    }

    fn switch_space(&self, direction: i8) {
        if !self.desktop_coordinator.allows_normal_input()
            || self.shared_geometry.is_target_missing()
        {
            return;
        }
        let epoch = self.desktop_coordinator.epoch();
        self.focus_arbitrator.record_remote_input_now();
        self.input_worker.send_switch_space_with_policy(
            direction,
            Some(epoch),
            DesktopSwitchPolicy::DefaultOnly,
        );
    }

    fn pinch_zoom(&self, scale_delta: f32, _x_norm: f32, _y_norm: f32) {
        if !self.desktop_coordinator.allows_normal_input()
            || self.shared_geometry.is_target_missing()
        {
            return;
        }
        let epoch = self.desktop_coordinator.epoch();
        self.focus_arbitrator.record_remote_input_now();
        self.input_worker.send_pinch_zoom_with_policy(
            scale_delta,
            Some(epoch),
            DesktopSwitchPolicy::DefaultOnly,
        );
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        let bounds = self.resolved_monitor_bounds();
        self.windows_mgr.list_windows(bounds)
    }

    fn foreground_window_id(&self) -> Option<u32> {
        vela_win::windows_mgr::foreground_window_id()
    }

    fn pull_window(&self, window_id: u32) {
        let bounds = self.resolved_monitor_bounds();
        self.windows_mgr.pull_window(window_id, bounds);
    }

    fn should_auto_follow_window(&self, window_id: u32) -> bool {
        vela_win::windows_mgr::should_auto_follow_hwnd(window_id)
    }

    fn return_window(&self, window_id: u32) {
        self.windows_mgr.return_window(window_id);
    }

    fn return_all_windows(&self) {
        self.windows_mgr.return_all_windows();
    }

    fn list_display_bounds(&self) -> Vec<vela_win::windows_mgr::DisplayPlacementBounds> {
        self.windows_mgr.display_placement_bounds()
    }

    fn list_window_locations(&self, app_filter: Option<&str>) -> Vec<WindowLocationEntry> {
        self.windows_mgr.list_window_locations(app_filter)
    }

    fn resolve_window_id_by_app(&self, app_query: &str, prefer_moved_by_vela: bool) -> Option<u32> {
        self.windows_mgr
            .resolve_window_id_by_app(app_query, prefer_moved_by_vela)
    }

    fn move_window_to_display(
        &self,
        window_id: u32,
        target_display: &str,
        fit_to_display: bool,
    ) -> std::result::Result<vela_win::windows_mgr::MoveWindowOutcome, (String, String, bool)> {
        if matches!(
            display::parse_display_target(target_display),
            Some(display::DisplayTargetRequest::Virtual)
        ) {
            let has_virtual = display::enumerate_monitors().iter().any(|m| m.is_virtual);
            if !has_virtual && self.virtual_display_supported() {
                let _ = self.ensure_virtual_display(VirtualDisplaySpec {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    scale: 1,
                    orientation: vela_protocol::Orientation::Landscape,
                    placement: DisplayPlacement::Corner,
                });
            }
        }
        self.windows_mgr
            .move_window_to_display(window_id, target_display, fit_to_display)
    }

    fn moved_window_count(&self) -> usize {
        self.windows_mgr.moved_window_count()
    }

    fn evacuate_virtual_display_windows(&self) -> usize {
        // Strictly evacuate windows only from the virtual display explicitly owned by this
        // session/lease — never fall back to an arbitrary user-owned virtual display.
        let Some(owned_dev) = self.vdd.owned_virtual_device_name() else {
            return 0;
        };
        let monitors = display::enumerate_monitors();
        if monitors.len() < 2 {
            return 0;
        }
        let Some(vdd_mon) = monitors
            .iter()
            .find(|m| m.is_virtual && m.device_name.eq_ignore_ascii_case(&owned_dev))
        else {
            return 0;
        };
        let dest_work_area = if vdd_mon.is_primary {
            // If Vela temporarily promoted this VDD to primary, evacuate windows onto the saved
            // original physical primary monitor before restoring primary status. Never evacuate
            // windows off a user's genuinely permanent primary virtual display.
            let Some(orig_primary) = self.vdd.original_primary_device_name() else {
                return 0;
            };
            let Some(orig_mon) = monitors
                .iter()
                .find(|m| !m.is_virtual && m.device_name.eq_ignore_ascii_case(&orig_primary))
            else {
                return 0;
            };
            (
                orig_mon.left,
                orig_mon.top,
                i32::from(orig_mon.width),
                i32::from(orig_mon.height),
            )
        } else {
            let Some(primary_work_area) = display::primary_monitor_work_area().or_else(|| {
                display::find_primary_monitor(&monitors)
                    .map(|p| (p.left, p.top, i32::from(p.width), i32::from(p.height)))
            }) else {
                return 0;
            };
            primary_work_area
        };
        let vdd_bounds = (
            vdd_mon.left,
            vdd_mon.top,
            i32::from(vdd_mon.width),
            i32::from(vdd_mon.height),
        );
        vela_win::windows_mgr::evacuate_windows_from_monitor_verified(vdd_bounds, dest_work_area).0
    }

    fn focus_window(&self, window_id: u32) {
        self.windows_mgr.focus_window(window_id);
    }

    fn collect_missing_app_icons(
        &self,
        windows: &[WindowInfo],
        sent_bundle_ids: &mut HashSet<String>,
    ) -> Vec<AppIconEntry> {
        self.windows_mgr
            .collect_missing_app_icons(windows, sent_bundle_ids)
            .into_iter()
            .map(|(bundle_id, png_base64)| AppIconEntry {
                bundle_id,
                png_base64,
            })
            .collect()
    }

    fn capture_window_thumbnails(
        &self,
        max_width: u16,
        max_height: u16,
    ) -> Vec<WindowThumbnailEntry> {
        self.windows_mgr
            .capture_window_thumbnails(max_width, max_height)
    }

    fn capture_display_thumbnails(
        &self,
        max_width: u16,
        max_height: u16,
    ) -> Vec<DisplayThumbnailEntry> {
        let monitors = display::enumerate_monitors();
        display::capture_display_thumbnails(&monitors, max_width, max_height)
    }

    fn query_foreground_app(&self) -> Option<ActiveAppInfo> {
        query_foreground_app()
    }

    fn start_active_app_watcher(&self, tx: mpsc::Sender<ActiveAppInfo>) {
        self.active_app_watcher.stop();
        self.active_app_watcher.start(move |info| {
            let _ = tx.try_send(info);
        });
    }

    fn stop_active_app_watcher(&self) {
        self.active_app_watcher.stop();
    }

    fn start_focus_prober(&self, tx: mpsc::Sender<EditableFocusResult>) {
        let prober = EditableFocusProber::start(move |res| {
            let _ = tx.try_send(res);
        });
        if let Ok(mut guard) = self.focus_prober.lock() {
            *guard = Some(prober);
        }
    }

    fn probe_editable_focus_after_click(
        &self,
        screen_x: i32,
        screen_y: i32,
        monitor_bounds: (i32, i32, i32, i32),
    ) {
        if let Ok(guard) = self.focus_prober.lock()
            && let Some(prober) = guard.as_ref()
        {
            prober.probe_after_click(screen_x, screen_y, monitor_bounds);
        }
    }

    fn stop_focus_prober(&self) {
        if let Ok(mut guard) = self.focus_prober.lock() {
            let _ = guard.take();
        }
    }

    fn record_remote_input(&self) {
        self.focus_arbitrator.record_remote_input_now();
    }

    fn check_focus_click(&self, force_borrow: bool) -> FocusDecision {
        self.focus_arbitrator.check_click(force_borrow)
    }

    fn confirm_focus_borrow(&self) {
        self.focus_arbitrator.confirm_borrow_now();
    }

    fn probe_lock_state(&self) -> LockStateSnapshot {
        lock_screen::probe_lock_state()
    }

    fn start_lock_monitor(&self, tx: mpsc::Sender<LockStateSnapshot>) {
        let monitor = LockStateMonitor::start(move |snap| {
            let _ = tx.try_send(snap);
        });
        if let Ok(mut guard) = self.lock_monitor.lock() {
            *guard = Some(monitor);
        }
    }

    fn stop_lock_monitor(&self) {
        if let Ok(mut guard) = self.lock_monitor.lock() {
            let _ = guard.take();
        }
    }

    fn wake_lock_monitor(&self) {
        if let Ok(guard) = self.lock_monitor.lock()
            && let Some(monitor) = guard.as_ref()
        {
            monitor.wake_now();
        }
    }

    fn dismiss_lock_app_curtain_if_needed(&self) -> bool {
        lock_screen::dismiss_lock_app_curtain_if_verified()
    }

    fn capture_lock_screen_frame(&self, gop_id: u32, frame_id: u32) -> Option<EncodedStillFrame> {
        self.capture_lock_screen_frame_checked(gop_id, frame_id)
            .ok()
    }

    fn capture_lock_screen_frame_checked(
        &self,
        gop_id: u32,
        frame_id: u32,
    ) -> Result<EncodedStillFrame> {
        self.capture_lock_screen_frame_with_cursor_checked(gop_id, frame_id, false)
    }

    fn capture_lock_screen_frame_with_cursor_checked(
        &self,
        gop_id: u32,
        frame_id: u32,
        draw_cursor: bool,
    ) -> Result<EncodedStillFrame> {
        lock_screen::capture_lock_screen_frame_with_switch(
            lock_screen::switch_current_thread_to_winlogon_desktop_only_result,
            |_desktop| capture_gdi_still_frame_with_cursor(gop_id, frame_id, draw_cursor),
        )
    }

    fn capture_snapshot(
        &self,
        request_id: u32,
        display_id: Option<&str>,
        window_id: Option<u32>,
        max_width: u16,
        format: StillFormat,
    ) -> Result<EncodedStillFrame, (String, String, bool)> {
        let bounds = if let Some(raw) = display_id
            && !raw.trim().is_empty()
        {
            let monitors = display::enumerate_monitors();
            let norm = raw.trim().to_ascii_lowercase();
            monitors
                .iter()
                .find(|m| {
                    (norm == "virtual" && m.is_virtual)
                        || (norm == "primary" && m.is_primary && !m.is_virtual)
                        || norm == format!("physical:{}", m.device_name.to_ascii_lowercase())
                })
                .map(|m| (m.left, m.top, i32::from(m.width), i32::from(m.height)))
                .unwrap_or_else(|| self.resolved_monitor_bounds())
        } else {
            self.resolved_monitor_bounds()
        };
        capture_on_demand_snapshot(request_id, bounds, window_id, max_width, format)
            .map_err(|e| ("CAPTURE_FAILED".into(), e.to_string(), true))
    }

    fn capture_display_jpeg(
        &self,
        display_id: Option<&str>,
        max_width: u16,
        quality: f32,
    ) -> std::result::Result<(u16, u16, Vec<u8>, String), (String, String, bool)> {
        let bounds_list = self.windows_mgr.display_placement_bounds();
        let (target_bounds, resolved_id) = if let Some(raw) =
            display_id.map(str::trim).filter(|s| !s.is_empty())
        {
            let target = vela_win::windows_mgr::resolve_strict_display_target(&bounds_list, raw)?;
            (target.monitor_rect, target.display_id.clone())
        } else {
            let fallback = self.resolved_monitor_bounds();
            let matched = bounds_list
                .iter()
                .find(|d| d.monitor_rect == fallback)
                .map(|d| d.display_id.clone())
                .unwrap_or_else(|| "primary".to_string());
            (fallback, matched)
        };
        let (w, h, bytes) = capture_display_jpeg_in_memory(target_bounds, max_width, quality)
            .map_err(|e| ("CAPTURE_FAILED".into(), e.to_string(), true))?;
        Ok((w, h, bytes, resolved_id))
    }

    fn capture_ax_tree(
        &self,
        display_id: Option<&str>,
        window_id: Option<u32>,
        max_depth: u8,
        max_nodes: u16,
    ) -> Result<WinAxTreeCapture, (String, String, bool)> {
        let bounds_list = self.windows_mgr.display_placement_bounds();
        let target_bounds = vela_win::ax_tree::resolve_ax_tree_display_bounds(
            &bounds_list,
            display_id,
            self.resolved_monitor_bounds(),
        )?;
        let candidates: Vec<vela_win::ax_tree::DisplayWindowCandidate> = self
            .windows_mgr
            .list_raw_spatial_windows(&bounds_list)
            .into_iter()
            .map(|w| vela_win::ax_tree::DisplayWindowCandidate {
                window_id: w.window_id,
                rect: w.rect,
                is_foreground: w.is_frontmost,
            })
            .collect();
        self.ax_tree.capture_tree_for_display(
            window_id,
            target_bounds,
            candidates,
            max_depth,
            max_nodes,
        )
    }

    fn perform_ax_action(
        &self,
        token: &str,
        action: &str,
        text: Option<&str>,
    ) -> WinAxActionOutcome {
        self.ax_tree.perform_action(token, action, text)
    }

    fn inspect_ax_at(&self, x_norm: f32, y_norm: f32) -> (String, String, String, Vec<String>) {
        let (l, t, w, h) = self.resolved_monitor_bounds();
        let sx =
            l + ((f64::from(x_norm.clamp(0.0, 1.0)) * f64::from((w - 1).max(0))).round() as i32);
        let sy =
            t + ((f64::from(y_norm.clamp(0.0, 1.0)) * f64::from((h - 1).max(0))).round() as i32);
        self.ax_tree.inspect_at(sx, sy)
    }

    fn reset_ax_tree_session(&self) {
        self.ax_tree.reset_session();
    }

    fn start_emergency_stop_monitor(&self, tx: mpsc::Sender<()>) {
        let monitor = vela_win::emergency_stop::EmergencyStopMonitor::start(move || {
            let _ = tx.try_send(());
        });
        if let Ok(mut guard) = self.emergency_stop_monitor.lock() {
            *guard = Some(monitor);
        }
    }

    fn stop_emergency_stop_monitor(&self) {
        if let Ok(mut guard) = self.emergency_stop_monitor.lock() {
            let _ = guard.take();
        }
    }

    fn set_clipboard_text(&self, text: &str) {
        self.input_worker.send_clipboard_text(text.to_string());
    }

    fn set_clipboard_image(&self, mime: &str, bytes: &[u8]) {
        self.input_worker
            .send_clipboard_image(mime.to_string(), bytes.to_vec());
    }

    fn subscribe_host_clipboard(&self) -> Option<broadcast::Receiver<String>> {
        Some(self.host_clip_tx.subscribe())
    }

    fn start_video_session(
        &self,
        req: VideoSessionRequest,
        video_tx: mpsc::Sender<EncodedVideoFrame>,
    ) -> Option<StartedVideoSession> {
        self.start_video_session_with_events(req, video_tx, None)
    }

    fn start_video_session_with_events(
        &self,
        req: VideoSessionRequest,
        video_tx: mpsc::Sender<EncodedVideoFrame>,
        target_event_tx: Option<mpsc::UnboundedSender<CaptureTargetEvent>>,
    ) -> Option<StartedVideoSession> {
        let prefer_virtual = self.effective_prefer_virtual();
        let bound_dev = self
            .session_target
            .read()
            .ok()
            .and_then(|g| g.device_name.clone());
        let target_device_name = req.target_device_name.or(bound_dev).or_else(|| {
            prefer_virtual
                .then(|| self.vdd.active_device_name())
                .flatten()
        });
        self.refresh_current_geometry(
            target_device_name
                .as_deref()
                .map(|dev| (dev, req.width, req.height)),
        );
        let cfg = CaptureConfig {
            width: req.width,
            height: req.height,
            fps: req.fps,
            bitrate_kbps: req.bitrate_kbps,
            codec: req.codec,
            prefer_virtual_display: prefer_virtual,
            hide_cursor: req.hide_cursor,
        };
        let extras = CaptureExtras {
            color_mode: req.color_mode,
            target_device_name,
            ..CaptureExtras::default()
        };
        let control = CaptureControl::new(req.fps, req.bitrate_kbps, req.hide_cursor);
        // Single-stream capture loop with VisionEngine content-aware budget & progressive low-QP
        // P-frame refinement (zero unlocked idle PNG StillOverlay side-channel).
        let handle = spawn_capture_loop_with_events(
            cfg,
            extras,
            Arc::clone(&control),
            video_tx,
            target_event_tx,
        );
        Some(StartedVideoSession::new(control, Some(handle)))
    }

    fn start_audio_stream(
        &self,
        tx: vela_win::audio::AudioRingSender,
        frame_10ms: Arc<std::sync::atomic::AtomicBool>,
    ) {
        if self.config.read().map(|c| c.audio_enabled).unwrap_or(true) {
            self.audio
                .start_with_cadence(false, frame_10ms, move |hdr, payload, is_10ms| {
                    let _ = tx.push(hdr, payload, is_10ms);
                });
        }
    }

    fn stop_audio_stream(&self) {
        self.audio.stop();
    }

    fn start_cursor_tracker(&self, tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>) {
        self.focus_arbitrator.start_raw_hid_monitor();
        self.cursor.start_with_geometry(
            Arc::clone(&self.shared_geometry),
            Some(Arc::clone(&self.desktop_coordinator)),
            move |hdr, png| {
                let _ = tx.try_send((hdr, png));
            },
        );
    }

    fn stop_cursor_tracker(&self) {
        self.cursor.stop();
        self.focus_arbitrator.stop_raw_hid_monitor();
        self.input_worker.reset_virtual_cursor();
    }

    fn echo_suppressed_cursor_seq(&self, input_seq: u16) {
        if input_seq != 0
            && let Some(pt) = self.current_cursor_screen_pos()
        {
            self.cursor.notify_pointer_moved(Some(pt), input_seq);
        }
    }

    fn workspace_profile_store(&self) -> Option<Arc<session::WorkspaceProfileStore>> {
        Some(Arc::clone(&self.workspace_profiles))
    }

    fn telemetry(&self) -> Option<Arc<session::SessionTelemetry>> {
        Some(Arc::clone(&self.telemetry))
    }

    fn client_mic_receiver(&self) -> Option<Arc<session::ClientMicReceiver>> {
        Some(Arc::clone(&self.client_mic))
    }

    fn gamepad_driver_ready(&self) -> bool {
        self.gamepad_manager.is_driver_installed()
    }

    fn connect_gamepad(
        &self,
        slot: u8,
        kind: GamepadKind,
        name: &str,
        rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    ) -> GamepadStatusSnapshot {
        self.gamepad_manager
            .connect_slot(slot, kind, name.to_string(), rumble_tx)
    }

    fn disconnect_gamepad(&self, slot: u8) -> GamepadStatusSnapshot {
        self.gamepad_manager.disconnect_slot(slot)
    }

    fn disconnect_all_gamepads(&self) {
        self.gamepad_manager.disconnect_all();
    }

    fn active_gamepads(&self) -> Vec<ActiveGamepadSummary> {
        self.gamepad_manager.active_gamepads()
    }
}

fn run_probe_capture(prefer_virtual: bool) -> Result<()> {
    let status = probe_capture_backend(VideoCodec::Hevc);
    println!(
        "probe_backend: wgc_available={} mf_hw={} active_codec={:?} fallback={:?}",
        status.wgc_available,
        status.mf_hardware_encoder,
        status.active_codec,
        status.fallback_reason
    );
    let disp = display::probe_displays(prefer_virtual);
    println!(
        "display: name='{}' virtual={} {}x{} scale={}",
        disp.active_monitor_name, disp.has_virtual_display, disp.width, disp.height, disp.scale
    );

    let cfg = CaptureConfig {
        width: 2560,
        height: 1600,
        fps: 120,
        bitrate_kbps: 25_000,
        codec: VideoCodec::Hevc,
        prefer_virtual_display: prefer_virtual,
        hide_cursor: false,
    };
    let mut pipe = CapturePipeline::start(cfg)?;
    let (ew, eh) = pipe.active_dimensions();
    println!(
        "pipeline_started: {}x{} codec={:?} hw={} gpu_zero_copy={}",
        ew,
        eh,
        pipe.active_codec(),
        pipe.is_hardware_encoder(),
        pipe.is_gpu_zero_copy()
    );

    let t0 = std::time::Instant::now();
    let mut frames = 0u32;
    let mut keyframes = 0u32;
    let mut total_bytes = 0usize;
    let mut forced_static_idr = false;
    while t0.elapsed() < std::time::Duration::from_secs(2) && frames < 30 {
        let want_kf = frames == 0 || (frames == 5 && !forced_static_idr);
        if frames == 5 && !forced_static_idr {
            forced_static_idr = true;
        }
        if let Some(frame) = pipe.poll_encoded_frame(want_kf)? {
            frames += 1;
            if frame.header.is_keyframe() {
                keyframes += 1;
            }
            total_bytes += frame.payload.len();
            if frames <= 3 || frame.header.is_keyframe() {
                println!(
                    "frame #{}: gop={} id={} keyframe={} bytes={} elapsed_ms={}",
                    frames,
                    frame.header.gop_id,
                    frame.header.frame_id,
                    frame.header.is_keyframe(),
                    frame.payload.len(),
                    t0.elapsed().as_millis()
                );
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    println!(
        "probe_summary: frames={} keyframes={} total_bytes={} elapsed_ms={}",
        frames,
        keyframes,
        total_bytes,
        t0.elapsed().as_millis()
    );
    Ok(())
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = if service::is_running_as_system() {
            config::program_data_dir()
        } else {
            config::app_data_dir()
        };
        if let Ok(mut file) = config::open_log_file_hardened(&dir, "vela-win-panic.log") {
            use std::io::Write;
            let _ = writeln!(file, "panic: {info}");
        }
        prev(info);
    }));
}

fn enable_per_monitor_v2_dpi_awareness() {
    #[cfg(windows)]
    {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }
}

/// Interactive message-only loop for `--session-agent` on Windows:
/// 1. Registers a `WM_CLIPBOARDUPDATE` listener so Host -> Android clipboard sync works in service mode.
/// 2. Waits cleanly on `Global\VelaSessionAgentStop_<sid>` (or Ctrl+C) via `MsgWaitForMultipleObjects`
///    so `--session-agent` can return windows and restore VDD cleanly before exiting.
#[cfg(windows)]
fn wait_session_agent_with_clipboard(
    host_clip_tx: broadcast::Sender<String>,
    rt_handle: tokio::runtime::Handle,
    server: Arc<VelaServer>,
    session_control: SessionControlHandle,
    state_refresh_notify: Arc<tokio::sync::Notify>,
    vdd: Arc<VirtualDisplayManager>,
    platform: Arc<dyn HostPlatform>,
) {
    use windows::Win32::Foundation::{
        CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetWindowLongPtrW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW,
        PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SetWindowLongPtrW, TranslateMessage,
        WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_QUIT, WM_WTSSESSION_CHANGE,
        WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK,
        WTS_SESSION_LOGOFF, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
    };
    use windows::core::w;

    struct AgentMsgWindowCtx {
        host_clip_tx: broadcast::Sender<String>,
        display_change_latched: AtomicBool,
        wts_unlock_latched: AtomicBool,
        wts_lock_latched: AtomicBool,
        wts_logon_logoff_latched: AtomicBool,
    }

    unsafe extern "system" fn agent_msg_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const AgentMsgWindowCtx;
        match msg {
            WM_CLIPBOARDUPDATE => {
                if !ptr.is_null()
                    && let Some(text) = clipboard::read_clipboard_text_if_safe()
                {
                    let ctx = unsafe { &*ptr };
                    let _ = ctx.host_clip_tx.send(text);
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                if !ptr.is_null() {
                    let ctx = unsafe { &*ptr };
                    ctx.display_change_latched.store(true, Ordering::Release);
                }
                LRESULT(0)
            }
            WM_WTSSESSION_CHANGE => {
                if !ptr.is_null() {
                    let ctx = unsafe { &*ptr };
                    let evt = wparam.0 as u32;
                    if matches!(evt, WTS_SESSION_LOGON | WTS_SESSION_LOGOFF) {
                        ctx.wts_logon_logoff_latched.store(true, Ordering::Release);
                    }
                    if evt == WTS_SESSION_UNLOCK {
                        ctx.wts_unlock_latched.store(true, Ordering::Release);
                    }
                    if evt == WTS_SESSION_LOCK {
                        ctx.wts_lock_latched.store(true, Ordering::Release);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h.into(),
        Err(err) => {
            warn!("GetModuleHandleW failed in session agent clipboard loop: {err}");
            rt_handle.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            return;
        }
    };
    let cls = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(agent_msg_wnd_proc),
        hInstance: hinstance,
        lpszClassName: w!("VelaWinSessionAgentMsg"),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassExW(&cls) };

    // Hidden 0x0 top-level `WS_POPUP` window (`parent = None`, never shown) instead of
    // `HWND_MESSAGE` so `--session-agent` genuinely receives broadcast `WM_DISPLAYCHANGE`!
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("VelaWinSessionAgentMsg"),
            w!("Vela Session Agent"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            warn!("CreateWindowExW failed in session agent loop: {err}");
            rt_handle.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            return;
        }
    };

    let ctx_box = Box::new(AgentMsgWindowCtx {
        host_clip_tx,
        display_change_latched: AtomicBool::new(false),
        wts_unlock_latched: AtomicBool::new(false),
        wts_lock_latched: AtomicBool::new(false),
        wts_logon_logoff_latched: AtomicBool::new(false),
    });
    let ctx_ptr = (&*ctx_box as *const AgentMsgWindowCtx) as isize;
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr);
    }
    if let Err(err) = clipboard::register_clipboard_listener(hwnd) {
        warn!("session-agent clipboard listener registration failed: {err:#}");
    }
    let wts_notified =
        unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();

    let stop_event = service::open_current_session_stop_event();
    if let Some((sid, _)) = stop_event {
        info!(
            "Session agent registered Host->Android clipboard listener & stop event for session {sid}"
        );
    }
    let (security_events, initial_user_sid) =
        match service::create_current_session_security_events() {
            Some((rot, rev, sid)) => (Some((rot, rev)), sid),
            None => (None, config::active_interactive_user_sid()),
        };
    let disconnect_event = service::create_current_session_disconnect_event();
    let mut acl_tracker = service::SecurityEventAclTracker::new(initial_user_sid.as_deref());
    if security_events.is_some() || disconnect_event.is_some() {
        info!(
            "Session agent registered ACL-hardened disconnect/rotate/revoke security events (initial_user_sid={:?}).",
            acl_tracker.applied_user_sid()
        );
    }

    let hwnd_raw = hwnd.0 as isize;
    let ctrl_c_task = rt_handle.spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(Some(target), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    });

    let mut wait_handles: Vec<windows::Win32::Foundation::HANDLE> = Vec::with_capacity(4);
    let stop_idx = stop_event.map(|(_, ev)| {
        let idx = wait_handles.len();
        wait_handles.push(ev);
        idx
    });
    let (rotate_idx, revoke_idx) = match security_events {
        Some((rot, rev)) => {
            let r1 = wait_handles.len();
            wait_handles.push(rot);
            let r2 = wait_handles.len();
            wait_handles.push(rev);
            (Some(r1), Some(r2))
        }
        None => (None, None),
    };
    let disconnect_idx = disconnect_event.map(|ev| {
        let idx = wait_handles.len();
        wait_handles.push(ev);
        idx
    });

    let mut last_pending_vdd_retry = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    let mut running = true;
    while running {
        let wait_res = if !wait_handles.is_empty() {
            unsafe { MsgWaitForMultipleObjects(Some(&wait_handles), false, 1_000, QS_ALLINPUT) }
        } else {
            unsafe { MsgWaitForMultipleObjects(None, false, 1_000, QS_ALLINPUT) }
        };

        if let Some(idx) = stop_idx
            && wait_res.0 == WAIT_OBJECT_0.0 + (idx as u32)
        {
            info!("Session agent received graceful stop event from VelaHostService.");
            break;
        }
        if let Some(idx) = rotate_idx
            && wait_res.0 == WAIT_OBJECT_0.0 + (idx as u32)
        {
            match server.rotate_pairing_token() {
                Ok(_) => {
                    info!("Session agent rotated pairing token upon Service Companion request.");
                    state_refresh_notify.notify_one();
                }
                Err(err) => warn!("Session agent rotate_pairing_token failed: {err}"),
            }
        }
        if let Some(idx) = revoke_idx
            && wait_res.0 == WAIT_OBJECT_0.0 + (idx as u32)
        {
            match server.revoke_all_authorized_peers_and_rotate() {
                Ok((removed, _)) => {
                    session_control.disconnect_active();
                    info!(
                        "Session agent revoked {removed} authorized peer(s) and rotated pairing token."
                    );
                    state_refresh_notify.notify_one();
                }
                Err(err) => warn!("Session agent revoke_all_authorized_peers failed: {err}"),
            }
        }
        if let Some(idx) = disconnect_idx
            && wait_res.0 == WAIT_OBJECT_0.0 + (idx as u32)
        {
            let closed = session_control.disconnect_active();
            info!("Session agent handled non-destructive disconnect request (closed={closed}).");
            state_refresh_notify.notify_one();
        }

        let mut should_retry_vdd_now = false;
        let mut should_refresh_geometry = false;
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            if msg.message == WM_QUIT {
                running = false;
                break;
            }
            if msg.message == WM_DISPLAYCHANGE {
                should_refresh_geometry = true;
                should_retry_vdd_now = true;
            }
            if msg.message == WM_WTSSESSION_CHANGE {
                let evt = msg.wParam.0 as u32;
                if matches!(evt, WTS_SESSION_LOGON | WTS_SESSION_LOGOFF) {
                    info!(
                        "Session agent observed WM_WTSSESSION_CHANGE (event={evt}); refreshing event DACLs"
                    );
                    platform.wake_lock_monitor();
                }
                if evt == WTS_SESSION_LOCK {
                    platform.wake_lock_monitor();
                }
                if evt == WTS_SESSION_UNLOCK {
                    info!(
                        "Session agent observed WTS_SESSION_UNLOCK; waking lock monitor, refreshing geometry, and retrying pending VDD leases."
                    );
                    platform.wake_lock_monitor();
                    should_refresh_geometry = true;
                    should_retry_vdd_now = true;
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if ctx_box.display_change_latched.swap(false, Ordering::AcqRel) {
            should_refresh_geometry = true;
            should_retry_vdd_now = true;
        }
        if ctx_box
            .wts_logon_logoff_latched
            .swap(false, Ordering::AcqRel)
        {
            info!("Session agent observed WM_WTSSESSION_CHANGE (logon/logoff); refreshing DACLs");
            platform.wake_lock_monitor();
            state_refresh_notify.notify_one();
        }
        if ctx_box.wts_lock_latched.swap(false, Ordering::AcqRel) {
            platform.wake_lock_monitor();
        }
        if ctx_box.wts_unlock_latched.swap(false, Ordering::AcqRel) {
            info!(
                "Session agent observed WTS_SESSION_UNLOCK; waking lock monitor, refreshing geometry, and retrying pending VDD leases."
            );
            platform.wake_lock_monitor();
            should_refresh_geometry = true;
            should_retry_vdd_now = true;
        }

        if should_refresh_geometry {
            let desktop_epoch = platform
                .desktop_coordinator()
                .map(|c| c.epoch())
                .unwrap_or(1);
            platform.refresh_shared_geometry(desktop_epoch, None);
        }

        // Non-blocking retry of pending VDD snapshots/leases after unlock or display topology
        // changes (also throttled on 1s wakeup since HWND_MESSAGE misses broadcast WM_DISPLAYCHANGE).
        let has_pending_vdd = vela_win::display::vdd::has_pending_recovery_snapshots()
            || vela_win::display::vdd::has_pending_display_leases();
        if has_pending_vdd
            && (should_retry_vdd_now
                || last_pending_vdd_retry.elapsed() >= std::time::Duration::from_secs(3))
        {
            let desktop_interactive = platform
                .desktop_coordinator()
                .map(|c| c.state().is_interactive())
                .unwrap_or_else(|| {
                    lock_screen::probe_lock_state()
                        .effective_state()
                        .is_interactive()
                });
            if desktop_interactive {
                last_pending_vdd_retry = std::time::Instant::now();
                let _ = vdd.retry_pending_recovery_on_display_change();
            }
        }

        // WIN-F7: Reconcile RotateToken/RevokePeers/Disconnect named event DACLs (and service-state.json)
        // whenever the interactive user SID transitions (e.g. pre-login None -> Some(sid)).
        if security_events.is_some() || disconnect_event.is_some() {
            let live_user_sid = config::active_interactive_user_sid();
            let mut next_tracker = acl_tracker.clone();
            if let Some(new_sddl) = next_tracker.poll_next_sddl(live_user_sid.as_deref()) {
                let (rot, rev) = match security_events {
                    Some((r, v)) => (Some(r), Some(v)),
                    None => (None, None),
                };
                match service::update_current_session_security_events_dacl(
                    rot,
                    rev,
                    disconnect_event,
                    &new_sddl,
                ) {
                    Ok(()) => {
                        acl_tracker = next_tracker;
                        info!(
                            "Updated session security event DACLs for interactive user SID {:?}",
                            acl_tracker.applied_user_sid()
                        );
                        state_refresh_notify.notify_one();
                    }
                    Err(err) => {
                        warn!("Failed to update session security event DACLs: {err:#}");
                    }
                }
            }
        }
    }

    ctrl_c_task.abort();
    if wts_notified {
        unsafe {
            let _ = WTSUnRegisterSessionNotification(hwnd);
        }
    }
    clipboard::unregister_clipboard_listener(hwnd);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        if let Some((_, ev)) = stop_event
            && !ev.is_invalid()
        {
            let _ = CloseHandle(ev);
        }
        if let Some((rot, rev)) = security_events {
            if !rot.is_invalid() {
                let _ = CloseHandle(rot);
            }
            if !rev.is_invalid() {
                let _ = CloseHandle(rev);
            }
        }
        if let Some(disc) = disconnect_event
            && !disc.is_invalid()
        {
            let _ = CloseHandle(disc);
        }
    }
    drop(ctx_box);
}

fn close_host_transport(rt: &tokio::runtime::Runtime, server: &VelaServer, is_service_agent: bool) {
    let reason: &[u8] = if is_service_agent {
        b"session handoff"
    } else {
        b"server shutdown"
    };
    rt.block_on(server.close_gracefully(reason));
}

/// Send a reasoned QUIC close before dropping the endpoint or starting slow desktop teardown.
/// Release the server for incoming agents, await bounded session teardown, evacuate virtual windows,
/// restore VDD topology before window return, then clean up `service-state.json`.
#[allow(clippy::too_many_arguments)]
fn shutdown_host_cleanly(
    rt: &tokio::runtime::Runtime,
    server: Arc<VelaServer>,
    service_state_task: Option<tokio::task::JoinHandle<()>>,
    accept_loop_task: tokio::task::JoinHandle<()>,
    session_control: &SessionControlHandle,
    platform: &Arc<dyn HostPlatform>,
    vdd: &VirtualDisplayManager,
    is_service_agent: bool,
) {
    close_host_transport(rt, &server, is_service_agent);
    if let Some(ref task) = service_state_task {
        task.abort();
    }
    drop(server);
    if let Some(task) = service_state_task {
        let _ = rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_millis(50), task).await
        });
    }
    let _ = session_control.disconnect_and_wait_teardown(std::time::Duration::from_millis(1_800));
    accept_loop_task.abort();
    let _ = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_millis(50), accept_loop_task).await
    });
    platform.release_all_keys();
    let _ = platform.evacuate_virtual_display_windows();
    let _ = vdd.restore_and_release();
    platform.return_all_windows();
    if is_service_agent {
        config::remove_service_state();
    }
}

#[cfg(windows)]
#[derive(Clone)]
struct HeadlessConsoleShutdownCtx {
    vdd: Arc<VirtualDisplayManager>,
    platform: Arc<dyn HostPlatform>,
    session_control: SessionControlHandle,
    shutdown_notify: Arc<tokio::sync::Notify>,
}

#[cfg(windows)]
static HEADLESS_CONSOLE_SHUTDOWN_CTX: Mutex<Option<HeadlessConsoleShutdownCtx>> = Mutex::new(None);

#[cfg(windows)]
unsafe extern "system" fn headless_console_ctrl_handler(ctrl_type: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{
        CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };

    match ctrl_type {
        CTRL_SHUTDOWN_EVENT | CTRL_LOGOFF_EVENT | CTRL_CLOSE_EVENT => {
            info!(
                "Headless console control event ({ctrl_type}) received; restoring display topology before exit."
            );
            let ctx = HEADLESS_CONSOLE_SHUTDOWN_CTX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(ctx) = ctx {
                ctx.session_control.disconnect_active();
                ctx.platform.release_all_keys();
                let _ = ctx.platform.evacuate_virtual_display_windows();
                let _ = ctx.vdd.restore_and_release();
                ctx.platform.return_all_windows();
                ctx.shutdown_notify.notify_waiters();
            }
            windows::core::BOOL(1)
        }
        _ => windows::core::BOOL(0),
    }
}

#[cfg(windows)]
struct HeadlessConsoleCtrlGuard;

#[cfg(windows)]
impl Drop for HeadlessConsoleCtrlGuard {
    fn drop(&mut self) {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(headless_console_ctrl_handler), false);
        }
        *HEADLESS_CONSOLE_SHUTDOWN_CTX
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(windows)]
fn install_headless_console_ctrl_handler(
    vdd: Arc<VirtualDisplayManager>,
    platform: Arc<dyn HostPlatform>,
    session_control: SessionControlHandle,
    shutdown_notify: Arc<tokio::sync::Notify>,
) -> Option<HeadlessConsoleCtrlGuard> {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    *HEADLESS_CONSOLE_SHUTDOWN_CTX
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(HeadlessConsoleShutdownCtx {
        vdd,
        platform,
        session_control,
        shutdown_notify,
    });
    match unsafe { SetConsoleCtrlHandler(Some(headless_console_ctrl_handler), true) } {
        Ok(()) => Some(HeadlessConsoleCtrlGuard),
        Err(err) => {
            warn!("SetConsoleCtrlHandler registration failed in --headless mode: {err}");
            *HEADLESS_CONSOLE_SHUTDOWN_CTX
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            None
        }
    }
}

/// Default `tracing_subscriber::EnvFilter` directives for the Windows host process.
///
/// Silences noisy background `iroh` discovery/relay chatter (`WARN iroh::address_lookup::pkarr`,
/// `WARN iroh::net_report`, `INFO iroh::socket::transports::relay::actor` home-relay flaps, and
/// `INFO iroh::socket`) that otherwise floods `vela-host.log` over multi-hour sessions, while
/// keeping `info` for Vela and `error`/`warn` for genuine `iroh` failures. Overridden cleanly
/// whenever `RUST_LOG` is explicitly set.
const DEFAULT_TRACING_ENV_FILTER: &str = concat!(
    "info,",
    "iroh::address_lookup::pkarr=error,",
    "iroh::net_report=error,",
    "iroh::socket::transports::relay=warn,",
    "iroh::socket=warn",
);

fn build_tracing_env_filter(rust_log_override: Option<&str>) -> tracing_subscriber::EnvFilter {
    if let Some(raw) = rust_log_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && let Ok(filter) = tracing_subscriber::EnvFilter::try_new(trimmed)
        {
            return filter;
        }
    }
    tracing_subscriber::EnvFilter::new(DEFAULT_TRACING_ENV_FILTER)
}

fn main() -> Result<()> {
    install_panic_hook();
    enable_per_monitor_v2_dpi_awareness();

    let opts = parse_cli_args(std::env::args_os().skip(1))?;
    let running_as_system = service::is_running_as_system();
    let is_service_log_mode = opts.service || running_as_system;
    let rolling_log_writer = diag_log::RollingLogWriter::new(is_service_log_mode);
    let combined_writer = diag_log::BestEffortStderr.and(rolling_log_writer);
    let env_filter = build_tracing_env_filter(std::env::var("RUST_LOG").ok().as_deref());
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .with_writer(combined_writer)
        .init();

    if opts.service {
        return service::run_windows_service();
    }
    if opts.install_service {
        let exe = std::env::current_exe().context("failed to resolve current executable path")?;
        return service::install_service(&exe);
    }
    if opts.uninstall_service {
        return service::uninstall_service();
    }
    if opts.complete_service_update {
        let outcome = service::complete_service_update()?;
        info!("--complete-service-update completed: {outcome:?}");
        return Ok(());
    }
    if opts.trigger_update {
        let channel = if opts.trigger_update_prerelease {
            config::UpdateChannel::Prerelease
        } else {
            config::UpdateChannel::Stable
        };
        if service::signal_service_trigger_update_for_channel(channel) {
            println!(
                "Triggered VelaHostService silent update check (channel={}).",
                channel.as_str()
            );
            return Ok(());
        }
        anyhow::bail!(
            "failed to signal VelaHostService silent update event ({})",
            service::trigger_update_event_name_for_channel(channel)
        );
    }
    if opts.cleanup_old_exe
        && let Ok((cur_exe, _)) = current_live_process_image_path()
    {
        let old_exe = vela_win::auto_update::backup_old_exe_path(&cur_exe);
        let _ = std::thread::Builder::new()
            .name("vela-cleanup-old-exe".to_string())
            .spawn(move || {
                let _ = vela_win::auto_update::cleanup_old_executable_with_retries(
                    &old_exe,
                    std::time::Duration::from_secs(8),
                );
                let _ = vela_win::auto_update::prune_retired_backup_executables(&cur_exe);
            });
    }

    // Never trust `--session-agent` CLI flag alone as privilege proof: verify real OS process
    // token (`LocalSystem`) and interactive WTS session ID.
    let priv_ctx = service::resolve_agent_privilege_context(
        opts.session_agent,
        running_as_system,
        service::current_windows_session_id(),
        cfg!(windows),
    )?;
    let is_service_agent = priv_ctx.effective_service_agent;
    let is_smoke_or_probe =
        opts.smoke || opts.probe_capture || opts.probe_encoder || opts.probe_viewer_addr.is_some();
    if is_service_agent && !is_smoke_or_probe {
        // WIN-F1: Verify and harden %ProgramData%\Vela and %ProgramData%\Vela\certs BEFORE reading
        // system config, recovering VDD snapshots, or binding TLS identity certs.
        config::ensure_program_data_hardened().context(
            "refusing to start LocalSystem service agent with untrusted ProgramData dir",
        )?;
        config::ensure_program_data_certs_hardened().context(
            "refusing to start LocalSystem service agent with untrusted ProgramData certs dir",
        )?;
    }
    let mut cfg = if is_service_agent {
        HostConfig::load_for_service_agent()
    } else {
        let mut loaded = HostConfig::load_default().unwrap_or_default();
        // Reconcile `launch_at_login` against the real HKCU Run registry key so the UI never
        // contradicts Windows startup state (e.g. after installer sets HKCU\Run\Vela before
        // `config.json` exists, or after reboot).
        if let Some(reg_enabled) = config::query_launch_at_login() {
            loaded.launch_at_login = reg_enabled;
        }
        loaded
    };
    // A command-line override applies to this listener only. Editing another
    // preference must not persist that override as the next startup port.
    let bind_port = match opts.port_override {
        Some(0) => vela_protocol::DEFAULT_PORT,
        Some(port) => port,
        None => cfg.port,
    };
    cfg.apply_no_vdd_override(opts.no_vdd);

    if opts.smoke {
        let host_name = pairing::detect_host_name();
        let (lan_ip, ts_ip) = pairing::detect_local_ipv4s();
        let disp = display::probe_displays(cfg.prefer_virtual_display);
        let smoke_token = vela_transport::tls::generate_pairing_token()
            .unwrap_or_else(|_| "vela-smoke-token".to_string());
        let qr = PairingPayload::new(&host_name, &lan_ip, &ts_ip, bind_port, "0".repeat(64), "")
            .with_pairing_token(Some(smoke_token))
            .to_json();
        println!(
            "vela-win {APP_VERSION} (build {APP_BUILD}) smoke OK: host={host_name} display={}x{} qr={qr}",
            disp.width, disp.height
        );
        return Ok(());
    }

    if opts.probe_capture {
        return run_probe_capture(cfg.prefer_virtual_display);
    }

    if opts.probe_encoder {
        let hevc = probe_gpu_encoder_pipeline(VideoCodec::Hevc, 2560, 1440, 120, 60)?;
        println!("{hevc}");
        let h264 = probe_gpu_encoder_pipeline(VideoCodec::H264, 2560, 1440, 120, 60)?;
        println!("{h264}");
        match probe_gpu_encoder_pipeline_with_color(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420,
            true,
            2560,
            1440,
            120,
            60,
        ) {
            Ok(hdr10) => println!("{hdr10}"),
            Err(err) => println!("gpu_encoder_probe hdr10_skipped: {err:#}"),
        }
        return Ok(());
    }

    if let Some(addr) = opts.probe_viewer_addr.clone() {
        return run_probe_viewer(ViewerProbeOptions {
            address: addr,
            pairing_token: opts.probe_viewer_token,
            fingerprint: opts.probe_viewer_fp,
            display_target: opts.probe_viewer_display,
            duration_secs: opts.probe_viewer_seconds,
            enable_audio: !opts.probe_viewer_no_audio,
        });
    }

    let is_normal_gui = !is_service_agent && !opts.headless && !opts.service;

    // Interactive tray self-handoff: if launched from a retired `.old` / `.old.*` image OR a stale
    // per-user / Program Files binary while a strictly newer installed `vela-win.exe` is ready on
    // disk, hand off cleanly inside the interactive user session and exit to release image locks.
    if is_normal_gui {
        match try_handoff_interactive_tray() {
            Ok(Some((target_exe, guard_value))) => {
                info!(
                    "Interactive tray handing off on startup to canonical binary {}",
                    target_exe.display()
                );
                spawn_companion_handoff(
                    &target_exe,
                    opts.start_hidden,
                    opts.open_viewer,
                    Some(&guard_value),
                )?;
                return Ok(());
            }
            Ok(None) => {}
            Err(err) => {
                warn!("Interactive tray startup handoff skipped: {err:#}");
            }
        }
    }

    // Zero-UAC Companion cold-start sync: if `VelaHostService` already silently upgraded in the
    // background to a strictly newer `(service_version, service_build)`, self-swap this user-mode
    // companion binary from `%ProgramFiles%\Vela\vela-win.exe` before opening the UI/tray.
    if is_normal_gui && is_session_agent_running() {
        match try_self_sync_companion_to_service_binary() {
            Ok(Some(upgraded_exe)) => {
                info!(
                    "Companion binary synced to newer VelaHostService release; relaunching --background --cleanup-old-exe"
                );
                spawn_relaunched_self(&upgraded_exe, true)?;
                return Ok(());
            }
            Ok(None) => {}
            Err(err) => {
                warn!("Companion startup self-sync skipped: {err:#}");
            }
        }
    }

    // Single-instance coordination:
    // - `--session-agent` holds `Global\VelaWinSessionAgent` across console/RDP transitions.
    // - Normal GUI / Service Companion holds `Local\VelaWinHost` (matching Inno Setup `AppMutex`)
    //   so upgrades detect running GUI instances and users never spawn duplicate tray icons.
    let gui_mutex_attempts = if opts.cleanup_old_exe { 25 } else { 10 };
    let _instance_guard = if is_service_agent {
        match acquire_single_instance_guard(SESSION_AGENT_MUTEX_NAME, 10)? {
            Some(guard) => Some(guard),
            None => {
                info!("Another Vela --session-agent instance is already active; exiting cleanly.");
                return Ok(());
            }
        }
    } else if is_normal_gui {
        match acquire_single_instance_guard(DESKTOP_HOST_MUTEX_NAME, gui_mutex_attempts)? {
            Some(guard) => Some(guard),
            None => {
                info!("Another Vela desktop host instance is already running; exiting cleanly.");
                return Ok(());
            }
        }
    } else {
        None
    };

    let is_companion_only = is_normal_gui
        && needs_service_companion(
            service::query_service_scm_status(),
            is_session_agent_running(),
        );
    if !is_companion_only {
        // Elevate active host processes (`--session-agent`, interactive host, `--headless`) to
        // `HIGH_PRIORITY_CLASS` and disable Windows 11 EcoQoS/timer throttling so high-priority
        // 3D games cannot starve capture, QUIC I/O, or input injection.
        vela_win::service::elevate_host_process_priority();
    }

    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
    rt_builder.enable_all();
    if !is_companion_only {
        rt_builder.on_thread_start(|| {
            vela_win::service::elevate_realtime_io_thread_priority();
        });
    }
    let rt = rt_builder.build()?;

    // A stopped or inaccessible service still owns the device pairing identity.
    if is_companion_only {
        let svc_state = wait_for_initial_service_state(bind_port, cfg.prefer_virtual_display);
        info!(
            "Opening Service Companion Viewer (port={}).",
            svc_state.port
        );
        return run_service_companion_ui(rt, cfg, svc_state, opts.start_hidden, opts.open_viewer);
    }

    let prefer_virtual_flag = Arc::new(AtomicBool::new(cfg.prefer_virtual_display));
    let config_arc = Arc::new(RwLock::new(cfg.clone()));

    // First recover any persistent `DisplayLease` entries orphaned by a prior agent crash/reboot
    // before accepting client connections (evacuates windows, restores/detaches only Vela-owned
    // leases, and retains pending entries for retry if the desktop is currently locked).
    match vela_win::display::vdd::recover_orphaned_leases_excluding(None) {
        vela_win::display::vdd::LeaseReclaimOutcome::NothingPending => {}
        outcome => {
            info!("Startup DisplayLease orphan recovery outcome: {outcome:?}");
        }
    }

    // Recover any display topology snapshot orphaned by an unexpected crash/reboot
    // or a previous partial/failed restore (retains un-restored fields on disk for retry).
    match vela_win::display::vdd::recover_orphaned_snapshot_detailed() {
        Some(vela_win::display::vdd::SnapshotRestoreStatus::Complete) => {
            info!("Recovered orphaned virtual display snapshot from previous run.");
        }
        Some(vela_win::display::vdd::SnapshotRestoreStatus::Partial {
            mode_restored,
            dpi_restored,
        }) => {
            warn!(
                "Partially recovered orphaned virtual display snapshot (mode_restored={mode_restored}, dpi_restored={dpi_restored}); remaining entries retained for retry."
            );
        }
        Some(vela_win::display::vdd::SnapshotRestoreStatus::Failed) => {
            warn!(
                "Deferred orphaned virtual display snapshot recovery (display unavailable); snapshot retained for retry."
            );
        }
        None => {}
    }

    let vdd = Arc::new(VirtualDisplayManager::new());
    vdd.set_auto_detach_virtual_display(cfg.auto_detach_virtual_display);
    vdd.set_virtual_display_as_primary(cfg.virtual_display_as_primary);
    let host_name = pairing::detect_host_name();
    let (lan_ip, ts_ip) = pairing::detect_local_ipv4s();

    let bind_addr: SocketAddr = ([0, 0, 0, 0], bind_port).into();
    let cert_dir = config::active_cert_dir(is_service_agent);
    let relay_opt = {
        let trimmed = cfg.custom_relay_url.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let bind_res = rt.block_on(async {
        match VelaServer::bind_with_p2p(
            bind_addr,
            Some(&cert_dir),
            cfg.p2p_enabled,
            relay_opt.as_deref(),
        )
        .await
        {
            Ok(srv) => Ok(srv),
            Err(err) if cfg.p2p_enabled && !is_addr_in_use(&err) => {
                warn!("iroh P2P bind failed ({err}); falling back to direct QUIC listener");
                VelaServer::bind(bind_addr, Some(&cert_dir))
            }
            Err(err) => Err(err),
        }
    });
    let server = match bind_res {
        Ok(srv) => Arc::new(srv),
        Err(err) if is_normal_gui && is_addr_in_use(&err) => {
            if let Some(svc_state) = config::read_fresh_service_state(SERVICE_STATE_MAX_AGE_MS) {
                info!(
                    "UDP :{} is already bound by VelaHostService; opening Service Companion Viewer.",
                    svc_state.port
                );
                return run_service_companion_ui(
                    rt,
                    cfg,
                    svc_state,
                    opts.start_hidden,
                    opts.open_viewer,
                );
            }
            return Err(err.into());
        }
        Err(err) => return Err(err.into()),
    };
    let fp = server.fingerprint_hex();
    let p2p_endpoint_id = server.p2p_endpoint_id().unwrap_or_default();
    let initial_pairing_token = server.active_pairing_token();
    let actual_port = server.local_addr()?.port();
    let actual_usb_bridge_port = server.usb_bridge_port();
    info!(
        "Vela Windows Host {APP_VERSION} listening on UDP :{actual_port} (lan={lan_ip}, fp={}..., p2p={}, system={}, usb_bridge={:?}, cert_dir={})",
        &fp[..16],
        if p2p_endpoint_id.is_empty() {
            "off"
        } else {
            &p2p_endpoint_id[..p2p_endpoint_id.len().min(12)]
        },
        service::is_running_as_system(),
        actual_usb_bridge_port,
        cert_dir.display()
    );

    let usb_evidence = Arc::new(Mutex::new(health::UsbWatcherEvidence {
        tool_available: false,
        bridge_listener_ready: actual_usb_bridge_port.is_some(),
        quic_udp_port: actual_port,
        bridge_tcp_port: actual_usb_bridge_port.unwrap_or(DEFAULT_USB_BRIDGE_PORT),
        ..Default::default()
    }));
    let status_changed_pending = Arc::new(AtomicBool::new(false));
    let shell_hwnd_slot = Arc::new(std::sync::atomic::AtomicIsize::new(0));
    let usb_watcher = Arc::new({
        let usb_ev_cb = Arc::clone(&usb_evidence);
        let pending_cb = Arc::clone(&status_changed_pending);
        let hwnd_cb = Arc::clone(&shell_hwnd_slot);
        let bridge_port_for_watcher = actual_usb_bridge_port.unwrap_or(DEFAULT_USB_BRIDGE_PORT);
        UsbAdbBridgeWatcher::start_with_observer(bridge_port_for_watcher, actual_port, move |ev| {
            if let Ok(mut guard) = usb_ev_cb.lock() {
                *guard = ev;
            }
            #[cfg(windows)]
            windows_shell::post_status_changed_coalesced(&hwnd_cb, &pending_cb);
            #[cfg(not(windows))]
            let _ = (&hwnd_cb, &pending_cb);
        })
    });

    let mdns_holder: Arc<Mutex<Option<MdnsAdvertiser>>> = Arc::new(Mutex::new(
        match MdnsAdvertiser::start(&host_name, actual_port, &fp, &lan_ip, &ts_ip) {
            Ok(adv) => Some(adv),
            Err(err) => {
                warn!("mDNS advertiser unavailable: {err}");
                None
            }
        },
    ));

    let (status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());
    let (host_clip_tx, _) = broadcast::channel::<String>(16);
    let platform: Arc<dyn HostPlatform> = Arc::new(LiveWindowsPlatform::new(
        host_name.clone(),
        p2p_endpoint_id.clone(),
        Arc::clone(&config_arc),
        Arc::clone(&prefer_virtual_flag),
        Arc::clone(&vdd),
        host_clip_tx.clone(),
    ));

    let _service_state_cleanup = ServiceStateCleanupGuard(is_service_agent);
    let state_refresh_notify = Arc::new(tokio::sync::Notify::new());
    let service_state_task = if is_service_agent {
        let no_vdd_cli = opts.no_vdd;
        let initial_vdd_driver = vela_win::ui_window::format_vdd_driver_label(
            vela_win::display::vdd::detect_installed_vdd_driver_if_enabled(
                cfg.prefer_virtual_display,
            ),
        )
        .to_string();
        let self_pid = std::process::id();
        let self_session_id = service::current_windows_session_id();
        let agent_instance_id = format!(
            "agent-{}-{self_pid}-{}",
            self_session_id.unwrap_or(0),
            config::current_unix_ms()
        );
        let make_state = {
            let host_name = host_name.clone();
            let fp = fp.clone();
            let p2p_endpoint_id = p2p_endpoint_id.clone();
            let server_for_state = Arc::clone(&server);
            let agent_instance_id = agent_instance_id.clone();
            let last_remote_active = Mutex::new(std::time::Instant::now());
            move |snap: &SessionStatusSnapshot, cur_lan: &str, cur_ts: &str, cur_vdd: &str| {
                let host_idle_secs = if snap.connected {
                    if let Ok(mut g) = last_remote_active.lock() {
                        *g = std::time::Instant::now();
                    }
                    Some(0)
                } else {
                    let since_remote = last_remote_active
                        .lock()
                        .map(|g| g.elapsed().as_secs())
                        .unwrap_or(0);
                    Some(match probe_local_hid_idle_secs() {
                        Some(hid_idle) => since_remote.min(hid_idle),
                        None => since_remote,
                    })
                };
                let marker = config::read_service_instance_marker();
                let (svc_inst_id, svc_ver, svc_build) = match marker {
                    Some(m) if m.agent_pid == Some(self_pid) => {
                        (m.service_instance_id, m.service_version, m.service_build)
                    }
                    _ => (String::new(), String::new(), String::new()),
                };
                let listener_port = server_for_state.local_addr().ok().map(|a| a.port());
                let listener_bound = listener_port.is_some_and(|p| p > 0);
                let accept_loop_alive = server_for_state.is_accept_loop_alive();
                config::ServiceRuntimeState {
                    edition: config::SERVICE_EDITION.into(),
                    schema_version: SERVICE_STATE_SCHEMA_VERSION,
                    app_version: APP_VERSION.to_string(),
                    app_build: APP_BUILD.to_string(),
                    service_version: svc_ver,
                    service_build: svc_build,
                    session_id: self_session_id,
                    service_instance_id: svc_inst_id,
                    agent_instance_id: agent_instance_id.clone(),
                    agent_pid: Some(self_pid),
                    listener_bound: Some(listener_bound),
                    listener_port,
                    accept_loop_alive: Some(accept_loop_alive),
                    usb_bridge_port: server_for_state.usb_bridge_port(),
                    transport_kind: Some(snap.transport_kind.clone()),
                    hello_completed: Some(snap.hello_completed),
                    protocol_data_seen: Some(snap.protocol_data_seen),
                    path_kind: snap.path_kind.clone(),
                    transport_mode: snap.transport_mode.clone(),
                    loss_permille: snap.loss_permille,
                    actual_send_kbps: snap.actual_send_kbps,
                    adaptation_reason: snap.adaptation_reason.clone(),
                    encode_width: snap.encode_width,
                    encode_height: snap.encode_height,
                    host_name: host_name.clone(),
                    lan_ip: cur_lan.to_string(),
                    tailscale_ip: cur_ts.to_string(),
                    port: actual_port,
                    fingerprint: fp.clone(),
                    p2p_endpoint_id: p2p_endpoint_id.clone(),
                    pairing_token: server_for_state.active_pairing_token(),
                    authorized_peer_count: server_for_state.authorized_peer_count(),
                    vdd_driver: cur_vdd.to_string(),
                    connected: snap.connected,
                    client_name: snap.client_name.clone(),
                    rtt_ms: snap.rtt_ms,
                    bitrate_kbps: snap.bitrate_kbps,
                    host_idle_secs,
                    updated_unix_ms: config::current_unix_ms(),
                }
            }
        };
        let initial = make_state(&status_rx.borrow(), &lan_ip, &ts_ip, &initial_vdd_driver);
        if let Err(err) = config::write_service_state(&initial) {
            warn!("failed to write initial service-state.json: {err:#}");
        }
        let mut state_rx = status_rx.clone();
        let mut cur_lan = lan_ip.clone();
        let mut cur_ts = ts_ip.clone();
        let mut cur_vdd = initial_vdd_driver;
        let mdns_ref = Arc::clone(&mdns_holder);
        let cfg_ref = Arc::clone(&config_arc);
        let prefer_vdd_ref = Arc::clone(&prefer_virtual_flag);
        let vdd_ref = Arc::clone(&vdd);
        let mdns_host = host_name.clone();
        let mdns_fp = fp.clone();
        let refresh_notify_bg = Arc::clone(&state_refresh_notify);
        Some(rt.spawn(async move {
            let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(5));
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            heartbeat.tick().await;
            loop {
                tokio::select! {
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let snap = state_rx.borrow().clone();
                        let state = make_state(&snap, &cur_lan, &cur_ts, &cur_vdd);
                        if let Err(err) = config::write_service_state(&state) {
                            warn!("failed to update service-state.json: {err:#}");
                        }
                    }
                    _ = refresh_notify_bg.notified() => {
                        let snap = state_rx.borrow().clone();
                        let state = make_state(&snap, &cur_lan, &cur_ts, &cur_vdd);
                        if let Err(err) = config::write_service_state(&state) {
                            warn!("failed to refresh service-state.json after security event: {err:#}");
                        }
                    }
                    _ = heartbeat.tick() => {
                        // Re-probe live LAN/Tailscale IPs, VDD driver status, and interactive user
                        // HostConfig every 5s so boot-time races (DHCP/Tailscale/login after
                        // service startup) and Companion GUI config saves converge automatically.
                        let (fresh_lan, fresh_ts) = pairing::detect_local_ipv4s();
                        if fresh_lan != cur_lan || fresh_ts != cur_ts {
                            info!(
                                "VelaHostService network interfaces updated: lan='{}' -> '{}', ts='{}' -> '{}'",
                                cur_lan, fresh_lan, cur_ts, fresh_ts
                            );
                            cur_lan = fresh_lan;
                            cur_ts = fresh_ts;
                            if let Ok(mut guard) = mdns_ref.lock() {
                                *guard = None;
                                match MdnsAdvertiser::start(
                                    &mdns_host,
                                    actual_port,
                                    &mdns_fp,
                                    &cur_lan,
                                    &cur_ts,
                                ) {
                                    Ok(adv) => *guard = Some(adv),
                                    Err(err) => warn!("mDNS advertiser rebind failed: {err}"),
                                }
                            }
                        }
                        let mut reloaded = HostConfig::load_for_service_agent();
                        reloaded.apply_no_vdd_override(no_vdd_cli);
                        prefer_vdd_ref.store(reloaded.prefer_virtual_display, Ordering::Relaxed);
                        cur_vdd = vela_win::ui_window::format_vdd_driver_label(
                            vela_win::display::vdd::detect_installed_vdd_driver_if_enabled(
                                reloaded.prefer_virtual_display,
                            ),
                        )
                        .to_string();
                        vdd_ref.set_auto_detach_virtual_display(
                            reloaded.auto_detach_virtual_display,
                        );
                        vdd_ref.set_virtual_display_as_primary(
                            reloaded.virtual_display_as_primary,
                        );
                        if let Ok(mut guard) = cfg_ref.write() {
                            *guard = reloaded;
                        }

                        let snap = state_rx.borrow().clone();
                        let state = make_state(&snap, &cur_lan, &cur_ts, &cur_vdd);
                        if let Err(err) = config::write_service_state(&state) {
                            warn!("failed to refresh service-state.json heartbeat: {err:#}");
                        }
                    }
                }
            }
        }))
    } else {
        None
    };

    let session_control = SessionControlHandle::new();
    let server_bg = Arc::clone(&server);
    let platform_bg = Arc::clone(&platform);
    let session_control_bg = session_control.clone();
    let accept_loop_task = rt.spawn(async move {
        session::run_server_loop_with_control(
            server_bg,
            platform_bg,
            status_tx,
            session_control_bg,
        )
        .await;
    });

    if opts.headless || is_service_agent {
        let pairing = PairingPayload::new(
            &host_name,
            &lan_ip,
            &ts_ip,
            actual_port,
            &fp,
            &p2p_endpoint_id,
        )
        .with_pairing_token(initial_pairing_token.clone());
        if let Some(pairing_line) = format_headless_pairing_stdout(&pairing, &opts) {
            println!("{pairing_line}");
        } else if opts.headless {
            info!(
                "Headless pairing credentials redacted from stdout by default; pass --print-pairing-once to emit PAIRING_JSON once."
            );
        }
        info!(
            "Running Vela Windows Host in {} mode (system={}); awaiting termination signal.",
            if is_service_agent {
                "--session-agent"
            } else {
                "--headless"
            },
            service::is_running_as_system()
        );
        #[cfg(windows)]
        if is_service_agent {
            wait_session_agent_with_clipboard(
                host_clip_tx.clone(),
                rt.handle().clone(),
                Arc::clone(&server),
                session_control.clone(),
                Arc::clone(&state_refresh_notify),
                Arc::clone(&vdd),
                Arc::clone(&platform),
            );
        } else {
            let shutdown_notify = Arc::new(tokio::sync::Notify::new());
            let _console_ctrl_guard = install_headless_console_ctrl_handler(
                Arc::clone(&vdd),
                Arc::clone(&platform),
                session_control.clone(),
                Arc::clone(&shutdown_notify),
            );
            rt.block_on(async {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = shutdown_notify.notified() => {}
                }
            });
        }
        #[cfg(not(windows))]
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });

        shutdown_host_cleanly(
            &rt,
            server,
            service_state_task,
            accept_loop_task,
            &session_control,
            &platform,
            &vdd,
            is_service_agent,
        );
        return Ok(());
    }

    #[cfg(windows)]
    {
        windows_shell::run_desktop_shell(
            rt.handle().clone(),
            host_name,
            lan_ip,
            ts_ip,
            actual_port,
            fp,
            p2p_endpoint_id,
            Arc::clone(&server),
            config_arc,
            prefer_virtual_flag,
            host_clip_tx,
            status_rx,
            session_control.clone(),
            Arc::clone(&platform),
            Arc::clone(&vdd),
            usb_watcher,
            usb_evidence,
            status_changed_pending,
            shell_hwnd_slot,
            opts.start_hidden,
            opts.open_viewer,
        )?;
        shutdown_host_cleanly(
            &rt,
            server,
            service_state_task,
            accept_loop_task,
            &session_control,
            &platform,
            &vdd,
            is_service_agent,
        );
    }

    #[cfg(not(windows))]
    {
        let _ = (
            status_rx,
            opts.start_hidden,
            host_clip_tx,
            initial_pairing_token,
            &usb_watcher,
            &usb_evidence,
            &status_changed_pending,
            &shell_hwnd_slot,
        );
        info!("Running Vela Host headless on non-Windows platform; press Ctrl+C to exit.");
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        shutdown_host_cleanly(
            &rt,
            server,
            service_state_task,
            accept_loop_task,
            &session_control,
            &platform,
            &vdd,
            is_service_agent,
        );
    }

    Ok(())
}

#[cfg(windows)]
mod windows_shell {
    use super::{
        APP_BUILD, APP_VERSION, SERVICE_STATE_MAX_AGE_MS, spawn_relaunched_self,
        try_self_sync_companion_to_service_binary,
    };
    use anyhow::{Context, Result};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, RwLock, mpsc};
    use tokio::sync::{broadcast, watch};
    use vela_transport::VelaServer;
    #[cfg(windows)]
    use vela_win::clipboard;
    use vela_win::config::{self, HostConfig, ServiceRuntimeState};
    use vela_win::diag_log;
    use vela_win::display;
    use vela_win::display::vdd::{
        SUDOVDA_RELEASE_URL, SnapshotRestoreStatus, VDD_GUIDE_URL, VDD_PROBE_TIMEOUT_MS,
        VddHealthSnapshot, VddProbeCoordinator, VddRetrySchedule, VirtualDisplayManager,
        has_pending_recovery_snapshots, probe_vdd_health_bounded_with_preference,
    };
    use vela_win::health::{
        self, COMPANION_POLL_INTERVAL_MS, ServiceHealthSnapshot, ServiceRuntimeEvidence,
        SessionPathEvidence, SessionTransportKind, SystemHealthSnapshot, UsbWatcherEvidence,
        evaluate_service_health, evaluate_usb_health, format_health_summary_line,
    };
    use vela_win::pairing::PairingPayload;
    use vela_win::service;
    use vela_win::session::{HostPlatform, SessionControlHandle, SessionStatusSnapshot};
    use vela_win::tray::{
        CMD_TRAY_CHECK_UPDATES, CMD_TRAY_COPY_PAIRING, CMD_TRAY_OPEN_VIEWER, CMD_TRAY_QUIT,
        CMD_TRAY_SHOW, TrayController, TrayMenuState, format_tray_tooltip,
    };
    use vela_win::ui_window::{
        HostToUi, UiToHost, VelaUiWindow, format_vdd_driver_label, launch_local_installer,
        open_external_url, system_prefers_dark_mode,
    };
    use vela_win::updater::{self, UpdateCheckOutcome, WindowsReleaseManifest};
    use vela_win::usb_bridge::{DEVICE_CHANGE_DEBOUNCE_MS, UsbAdbBridgeWatcher};
    use vela_win::viewer::discovery::{DiscoveredHost, MdnsHostBrowser};
    use vela_win::viewer::saved_hosts::{
        SavedHost, SavedHostsStore, generate_host_id, now_unix_secs,
    };
    use vela_win::viewer::window::{ViewerActiveSlotSummary, ViewerWindowController};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetMessageW, GetWindowLongPtrW, KillTimer, MSG, PostMessageW, PostQuitMessage,
        RegisterClassExW, SetTimer, SetWindowLongPtrW, TranslateMessage, WINDOW_STYLE, WM_APP,
        WM_CLIPBOARDUPDATE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_ENDSESSION,
        WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    };
    use windows::core::w;

    const WM_VELA_TRAY: u32 = WM_APP + 1;
    const WM_VELA_UI_MSG: u32 = WM_APP + 2;
    const WM_VELA_STATUS_CHANGED: u32 = WM_APP + 3;
    const WM_VELA_UPDATE_RESULT: u32 = WM_APP + 4;
    const WM_VELA_UPDATE_INSTALL_RESULT: u32 = WM_APP + 5;
    const WM_VELA_VIEWER_STATE_CHANGED: u32 = WM_APP + 6;
    const WM_VELA_OPEN_VIEWER_TAB: u32 = WM_APP + 7;
    const WM_VELA_VDD_HEALTH_RESULT: u32 = WM_APP + 8;
    const WM_VELA_UI_ACTIVATED: u32 = WM_APP + 9;
    const WM_VELA_COMPANION_SELF_SYNC: u32 = WM_APP + 10;
    const WM_VELA_REPAIR_RESULT: u32 = WM_APP + 11;

    enum PendingInstallOutcome {
        LaunchInstaller(std::path::PathBuf),
        SelfSwappedRelaunch(std::path::PathBuf),
    }
    const WM_DEVICECHANGE: u32 = 0x0219;
    const DBT_DEVNODES_CHANGED: usize = 0x0007;
    const DBT_DEVICEARRIVAL: usize = 0x8000;
    const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
    const TIMER_VDD_RETRY: usize = 1;
    const TIMER_USB_DEBOUNCE: usize = 2;
    const VDD_GUIDE_RETURN_WINDOW_SECS: u64 = 15 * 60;

    pub fn post_status_changed_coalesced(
        hwnd_slot: &std::sync::atomic::AtomicIsize,
        pending: &AtomicBool,
    ) {
        let hwnd_raw = hwnd_slot.load(Ordering::Acquire);
        if hwnd_raw == 0 {
            return;
        }
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(Some(target), WM_VELA_STATUS_CHANGED, WPARAM(0), LPARAM(0));
        }
    }

    struct EffectiveHostIdentity {
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        pairing_token: Option<String>,
        authorized_peer_count: usize,
        vdd_driver: String,
        session: SessionStatusSnapshot,
        health: SystemHealthSnapshot,
        service_mode_active: bool,
        can_copy_pairing: bool,
    }

    struct ShellState {
        host_hwnd: Cell<isize>,
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        server: Option<Arc<VelaServer>>,
        companion_state: Option<Arc<RwLock<ServiceRuntimeState>>>,
        service_health: Arc<RwLock<ServiceHealthSnapshot>>,
        companion_refresh_notify: Arc<tokio::sync::Notify>,
        repair_pending: Cell<bool>,
        usb_watcher: Arc<UsbAdbBridgeWatcher>,
        usb_evidence: Arc<Mutex<UsbWatcherEvidence>>,
        status_changed_pending: Arc<AtomicBool>,
        shell_hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
        session_control: Option<SessionControlHandle>,
        platform: Option<Arc<dyn HostPlatform>>,
        vdd: Option<Arc<VirtualDisplayManager>>,
        config: Arc<RwLock<HostConfig>>,
        prefer_virtual_flag: Arc<AtomicBool>,
        host_clip_tx: broadcast::Sender<String>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        update_check_in_flight: Arc<AtomicBool>,
        update_check_notify_ui: Arc<AtomicBool>,
        update_install_in_flight: Arc<AtomicBool>,
        self_sync_posted: Arc<AtomicBool>,
        pending_update_result: Arc<Mutex<Option<(UpdateCheckOutcome, bool)>>>,
        pending_install_result: Arc<Mutex<Option<Result<PendingInstallOutcome, String>>>>,
        update_available_version: RefCell<Option<String>>,
        available_update_manifest: RefCell<Option<WindowsReleaseManifest>>,
        silent_update_supported: Arc<AtomicBool>,
        live_update_status: Arc<RwLock<Option<vela_win::auto_update::UpdateStatusRecord>>>,
        start_hidden: bool,
        vdd_probe: RefCell<VddProbeCoordinator>,
        vdd_retry: RefCell<VddRetrySchedule>,
        vdd_probe_thread_active: Arc<AtomicBool>,
        pending_vdd_result: Arc<Mutex<Option<VddHealthSnapshot>>>,
        vdd_guide_opened_at: Cell<Option<std::time::Instant>>,
        tray: RefCell<TrayController>,
        ui_window: VelaUiWindow,
        ui_rx: mpsc::Receiver<UiToHost>,
        ui_tx: mpsc::Sender<UiToHost>,
        saved_hosts: Arc<SavedHostsStore>,
        discovered_hosts: Arc<Mutex<Vec<DiscoveredHost>>>,
        active_viewer_slots: Arc<Mutex<Vec<ViewerActiveSlotSummary>>>,
        viewer_relay: Arc<RwLock<String>>,
        viewer_is_zh: Arc<AtomicBool>,
        viewer: ViewerWindowController,
        _mdns_browser: Option<MdnsHostBrowser>,
    }

    fn companion_health(
        scm_status: health::ScmServiceStatus,
        marker: Option<&config::ServiceInstanceMarker>,
    ) -> (ServiceHealthSnapshot, Option<ServiceRuntimeState>) {
        let raw = config::read_service_state_raw();
        let cur_sid = service::current_windows_session_id();
        let (state_opt, parse_err) = match raw {
            config::ServiceStateReadResult::Loaded(s) => (Some(*s), false),
            config::ServiceStateReadResult::ParseError => (None, true),
            config::ServiceStateReadResult::Missing => (None, false),
        };
        let ev = ServiceRuntimeEvidence {
            is_companion_mode: true,
            scm_status,
            expected_service_instance_id: marker.map(|m| m.service_instance_id.clone()),
            expected_agent_pid: marker.and_then(|m| m.agent_pid),
            current_session_id: cur_sid,
            desktop_version: APP_VERSION.to_string(),
            desktop_build: APP_BUILD.to_string(),
            now_unix_ms: config::current_unix_ms(),
            max_age_ms: SERVICE_STATE_MAX_AGE_MS,
            state_parse_error: parse_err,
            service_state: state_opt.clone(),
            ..Default::default()
        };
        let next_health = evaluate_service_health(&ev);
        (next_health, state_opt)
    }

    impl ShellState {
        fn request_companion_refresh_async(&self) {
            self.companion_refresh_notify.notify_one();
        }

        fn current_health_and_session(
            &self,
        ) -> (
            ServiceHealthSnapshot,
            health::UsbHealthSnapshot,
            SessionStatusSnapshot,
        ) {
            let svc_health = self
                .service_health
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            let mut usb_ev = self
                .usb_evidence
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let (session, bridge_port) = if let Some(ref shared) = self.companion_state {
                let svc = shared.read().map(|s| s.clone()).unwrap_or_default();
                let port = if svc_health.identity_trusted {
                    svc.usb_bridge_port
                } else {
                    None
                };
                let sess = if svc_health.identity_trusted {
                    let t_kind = svc.transport_kind.as_deref().unwrap_or("none").to_string();
                    SessionStatusSnapshot {
                        connected: svc.connected,
                        client_name: svc.client_name,
                        remote_addr: String::new(),
                        rtt_ms: svc.rtt_ms,
                        bitrate_kbps: svc.bitrate_kbps,
                        audio_streaming: false,
                        active_gamepads: Vec::new(),
                        via_usb_bridge: t_kind == "usb_bridge",
                        hello_completed: svc.hello_completed.unwrap_or(false),
                        protocol_data_seen: svc.protocol_data_seen.unwrap_or(false),
                        transport_kind: t_kind,
                        path_kind: svc.path_kind,
                        transport_mode: svc.transport_mode,
                        loss_permille: svc.loss_permille,
                        actual_send_kbps: svc.actual_send_kbps,
                        adaptation_reason: svc.adaptation_reason,
                        encode_width: svc.encode_width,
                        encode_height: svc.encode_height,
                    }
                } else {
                    SessionStatusSnapshot::default()
                };
                (sess, port)
            } else {
                let sess = self.status_rx.borrow().clone();
                let port = self.server.as_ref().and_then(|s| s.usb_bridge_port());
                (sess, port)
            };
            usb_ev.bridge_listener_ready = bridge_port.is_some();
            if let Some(p) = bridge_port {
                usb_ev.bridge_tcp_port = p;
            }
            if usb_ev.quic_udp_port == 0 {
                usb_ev.quic_udp_port = self.port;
            }
            let path_ev = SessionPathEvidence {
                connected: session.connected,
                transport_kind: SessionTransportKind::from_wire(&session.transport_kind),
                from_usb_bridge: session.via_usb_bridge,
                hello_completed: session.hello_completed,
                protocol_data_seen: session.protocol_data_seen,
            };
            let usb_health = evaluate_usb_health(&usb_ev, &path_ev);
            (svc_health, usb_health, session)
        }

        fn effective_identity(&self) -> EffectiveHostIdentity {
            let vdd_kind = self.vdd_probe.borrow().snapshot().driver_kind;
            let fallback_vdd = format_vdd_driver_label(vdd_kind).to_string();
            let (svc_health, usb_health, session) = self.current_health_and_session();
            let service_mode_active = svc_health.service_mode_active;
            if let Some(ref shared) = self.companion_state {
                let svc = shared.read().map(|s| s.clone()).unwrap_or_default();
                let vdd_driver = if svc.vdd_driver.trim().is_empty()
                    || (svc.vdd_driver == "None (Mirror Mode)" && vdd_kind.is_available())
                {
                    fallback_vdd
                } else {
                    svc.vdd_driver
                };
                let trusted = svc_health.identity_trusted && !svc.fingerprint.trim().is_empty();
                let pairing_token = svc.pairing_token.and_then(|t| {
                    let trimmed = t.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                });
                if trusted {
                    let can_copy = pairing_token.is_some();
                    EffectiveHostIdentity {
                        host_name: svc.host_name,
                        lan_ip: svc.lan_ip,
                        ts_ip: svc.tailscale_ip,
                        port: svc.port,
                        fp: svc.fingerprint,
                        p2p_endpoint_id: svc.p2p_endpoint_id,
                        pairing_token,
                        authorized_peer_count: svc.authorized_peer_count,
                        vdd_driver,
                        session,
                        health: SystemHealthSnapshot {
                            service: svc_health,
                            usb: usb_health,
                        },
                        service_mode_active,
                        can_copy_pairing: can_copy,
                    }
                } else {
                    EffectiveHostIdentity {
                        host_name: "Windows PC".to_string(),
                        lan_ip: String::new(),
                        ts_ip: String::new(),
                        port: svc.port,
                        fp: String::new(),
                        p2p_endpoint_id: String::new(),
                        pairing_token: None,
                        authorized_peer_count: 0,
                        vdd_driver,
                        session: SessionStatusSnapshot::default(),
                        health: SystemHealthSnapshot {
                            service: svc_health,
                            usb: usb_health,
                        },
                        service_mode_active: false,
                        can_copy_pairing: false,
                    }
                }
            } else {
                let pairing_token = self.server.as_ref().and_then(|s| s.active_pairing_token());
                let can_copy = svc_health.identity_trusted
                    && !self.fp.trim().is_empty()
                    && pairing_token.is_some();
                EffectiveHostIdentity {
                    host_name: self.host_name.clone(),
                    lan_ip: self.lan_ip.clone(),
                    ts_ip: self.ts_ip.clone(),
                    port: self.port,
                    fp: self.fp.clone(),
                    p2p_endpoint_id: self.p2p_endpoint_id.clone(),
                    pairing_token,
                    authorized_peer_count: self
                        .server
                        .as_ref()
                        .map(|s| s.authorized_peer_count())
                        .unwrap_or(0),
                    vdd_driver: fallback_vdd,
                    session,
                    health: SystemHealthSnapshot {
                        service: svc_health,
                        usb: usb_health,
                    },
                    service_mode_active,
                    can_copy_pairing: can_copy,
                }
            }
        }

        fn build_snapshot(&self) -> HostToUi {
            let cfg = self.config.read().map(|c| c.clone()).unwrap_or_default();
            let id = self.effective_identity();
            let listening_port = (id.port != 0
                && (self.server.is_some() || id.health.service.identity_trusted))
                .then_some(id.port);
            let (pairing_json, qr_svg) =
                if id.can_copy_pairing && !id.fp.is_empty() && id.pairing_token.is_some() {
                    let pairing = PairingPayload::new(
                        &id.host_name,
                        &id.lan_ip,
                        &id.ts_ip,
                        id.port,
                        &id.fp,
                        &id.p2p_endpoint_id,
                    )
                    .with_pairing_token(id.pairing_token.clone());
                    let json = pairing.to_json();
                    let svg = pairing.to_qr_svg().unwrap_or_default();
                    (json, svg)
                } else {
                    (String::new(), String::new())
                };
            let disp = self
                .platform
                .as_ref()
                .map(|p| p.display_status())
                .unwrap_or_else(|| display::probe_displays(cfg.prefer_virtual_display));
            let vdd_health = self.vdd_probe.borrow().snapshot().clone();
            let discovered = self
                .discovered_hosts
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let active_slots = self
                .active_viewer_slots
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let can_manage_security = self.server.is_some() || self.companion_state.is_some();
            let vigem_installed = self
                .platform
                .as_ref()
                .map(|p| p.gamepad_driver_ready())
                .unwrap_or_else(vela_win::gamepad::probe_vigembus_installed);
            let active_gamepads = if !id.session.active_gamepads.is_empty() {
                id.session.active_gamepads.clone()
            } else {
                self.platform
                    .as_ref()
                    .map(|p| p.active_gamepads())
                    .unwrap_or_default()
            };
            let serving_display_mode = if disp.has_virtual_display {
                "virtual"
            } else {
                "primary"
            }
            .to_string();
            HostToUi::StateSnapshot {
                version: APP_VERSION.to_string(),
                build: APP_BUILD.to_string(),
                host_name: id.host_name,
                lan_ip: id.lan_ip,
                tailscale_ip: id.ts_ip,
                fingerprint: id.fp,
                pairing_token: id.pairing_token,
                authorized_peer_count: id.authorized_peer_count,
                pairing_json,
                qr_svg,
                listening_port,
                config: cfg,
                display: disp,
                session: id.session,
                control_mode: "full_control".to_string(),
                serving_display_mode,
                virtual_display_guide_url: vdd_health.recommended_guide_url().to_string(),
                vdd_driver: id.vdd_driver,
                vdd_health,
                health: id.health,
                can_copy_pairing: id.can_copy_pairing,
                vigem_installed,
                vigem_download_url: vela_win::gamepad::VIGEMBUS_DOWNLOAD_URL.to_string(),
                active_gamepads,
                service_mode_active: id.service_mode_active,
                silent_update_supported: self.silent_update_supported.load(Ordering::Relaxed),
                update_available_version: self.update_available_version.borrow().clone(),
                update_status: self.live_update_status.read().ok().and_then(|g| g.clone()),
                session_controls_available: self.session_control.is_some()
                    || self.companion_state.is_some(),
                can_return_windows: self.platform.is_some(),
                can_rotate_pairing_token: can_manage_security,
                can_revoke_authorized_peers: can_manage_security,
                saved_hosts: self.saved_hosts.list(),
                discovered_hosts: discovered,
                active_viewer_slots: active_slots,
            }
        }

        fn tray_menu_state(&self) -> TrayMenuState {
            let cfg = self.config.read().map(|c| c.clone()).unwrap_or_default();
            let is_zh = cfg.language != "en";
            let id = self.effective_identity();
            let status_line = if id.session.connected {
                if is_zh {
                    format!("已连接 · {}", id.session.client_name)
                } else {
                    format!("Connected · {}", id.session.client_name)
                }
            } else if !id.health.service.identity_trusted {
                if is_zh {
                    "等待服务恢复".to_string()
                } else {
                    "Waiting for Service".to_string()
                }
            } else if !id.can_copy_pairing {
                if is_zh {
                    "配对码已过期 · 请刷新".to_string()
                } else {
                    "Pairing Code Expired · Refresh".to_string()
                }
            } else if is_zh {
                format!("等待扫码连接 · :{}", id.port)
            } else {
                format!("Ready to Pair · :{}", id.port)
            };
            let health_line = format_health_summary_line(&id.health, is_zh);
            let disp = self
                .platform
                .as_ref()
                .map(|p| p.display_status())
                .unwrap_or_else(|| display::probe_displays(cfg.prefer_virtual_display));
            let detail_line = Some(if disp.has_virtual_display {
                if is_zh {
                    format!("虚拟显示器 · {}×{}", disp.width, disp.height)
                } else {
                    format!("Virtual Display · {}×{}", disp.width, disp.height)
                }
            } else if is_zh {
                format!("物理显示器 · {}×{}", disp.width, disp.height)
            } else {
                format!("Physical Monitor · {}×{}", disp.width, disp.height)
            });
            TrayMenuState {
                is_zh,
                status_line,
                health_line,
                detail_line,
                update_available_version: self.update_available_version.borrow().clone(),
                can_copy_pairing: id.can_copy_pairing,
            }
        }

        fn kill_vdd_retry_timer(&self) {
            let hwnd_raw = self.host_hwnd.get();
            if hwnd_raw != 0 {
                let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                unsafe {
                    let _ = KillTimer(Some(target), TIMER_VDD_RETRY);
                }
            }
        }

        fn schedule_vdd_retry_timer(&self, delay_ms: u64) {
            let hwnd_raw = self.host_hwnd.get();
            if hwnd_raw == 0 {
                return;
            }
            if delay_ms == 0 {
                self.spawn_vdd_probe_once();
                return;
            }
            let target = HWND(hwnd_raw as *mut core::ffi::c_void);
            unsafe {
                let _ = SetTimer(
                    Some(target),
                    TIMER_VDD_RETRY,
                    delay_ms.min(u32::MAX as u64) as u32,
                    None,
                );
            }
        }

        fn spawn_vdd_probe_once(&self) {
            if self.vdd_probe_thread_active.swap(true, Ordering::SeqCst) {
                return;
            }
            let is_rdp = display::is_rdp_session();
            let Some(generation) = self.vdd_probe.borrow_mut().begin_probe(is_rdp) else {
                self.vdd_probe_thread_active.store(false, Ordering::SeqCst);
                return;
            };
            let prefer_virtual = self.prefer_virtual_flag.load(Ordering::Relaxed);
            if !prefer_virtual {
                self.vdd_probe_thread_active.store(false, Ordering::SeqCst);
                let skipped = VddHealthSnapshot::disabled_by_policy(generation, is_rdp);
                self.vdd_probe.borrow_mut().apply_result(skipped);
                self.vdd_retry.borrow_mut().cancel();
                return;
            }
            let active_flag = Arc::clone(&self.vdd_probe_thread_active);
            let pending = Arc::clone(&self.pending_vdd_result);
            let hwnd_raw = self.host_hwnd.get();
            let spawn_res = std::thread::Builder::new()
                .name(format!("vela-win-vdd-health-{generation}"))
                .spawn(move || {
                    let snapshot = probe_vdd_health_bounded_with_preference(
                        generation,
                        std::time::Duration::from_millis(VDD_PROBE_TIMEOUT_MS),
                        prefer_virtual,
                    );
                    if let Ok(mut guard) = pending.lock() {
                        let should_replace = guard.as_ref().is_none_or(|prev| {
                            snapshot.checked_generation >= prev.checked_generation
                        });
                        if should_replace {
                            *guard = Some(snapshot);
                        }
                    }
                    active_flag.store(false, Ordering::SeqCst);
                    if hwnd_raw != 0 {
                        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VELA_VDD_HEALTH_RESULT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                });
            if let Err(err) = spawn_res {
                self.vdd_probe_thread_active.store(false, Ordering::SeqCst);
                let fallback = VddHealthSnapshot::probe_error(
                    generation,
                    is_rdp,
                    format!("spawn_failed:{err}"),
                );
                self.vdd_probe.borrow_mut().apply_result(fallback);
            }
        }

        fn trigger_vdd_probe(&self, with_retry: bool) {
            if with_retry {
                if let Some(delay_ms) = self.vdd_retry.borrow_mut().start() {
                    self.schedule_vdd_retry_timer(delay_ms);
                } else {
                    self.spawn_vdd_probe_once();
                }
            } else {
                self.spawn_vdd_probe_once();
            }
        }

        fn handle_vdd_retry_timer(&self) {
            self.kill_vdd_retry_timer();
            self.spawn_vdd_probe_once();
        }

        fn handle_vdd_health_result(&self) {
            let result = self
                .pending_vdd_result
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let Some(snapshot) = result else {
                return;
            };
            let accepted = self.vdd_probe.borrow_mut().apply_result(snapshot.clone());
            if !accepted {
                return;
            }
            let next_delay = self.vdd_retry.borrow_mut().on_probe_finished(&snapshot);
            if let Some(delay_ms) = next_delay {
                self.schedule_vdd_retry_timer(delay_ms);
            } else {
                self.kill_vdd_retry_timer();
            }
            self.ui_window.send_to_ui(&self.build_snapshot());
        }

        fn handle_ui_activated(&self) {
            let Some(opened_at) = self.vdd_guide_opened_at.get() else {
                return;
            };
            if opened_at.elapsed() <= std::time::Duration::from_secs(VDD_GUIDE_RETURN_WINDOW_SECS) {
                self.vdd_guide_opened_at.set(None);
                self.trigger_vdd_probe(true);
                self.ui_window.send_to_ui(&self.build_snapshot());
            } else {
                self.vdd_guide_opened_at.set(None);
            }
        }

        fn trigger_async_update_check(
            &self,
            notify_ui: bool,
            channel: Option<config::UpdateChannel>,
        ) {
            if notify_ui {
                self.update_check_notify_ui.store(true, Ordering::SeqCst);
            }
            if self.update_check_in_flight.swap(true, Ordering::SeqCst) {
                return;
            }
            let channel = channel.unwrap_or_else(|| {
                self.config
                    .read()
                    .map(|c| c.update_channel)
                    .unwrap_or_default()
            });
            let in_flight = Arc::clone(&self.update_check_in_flight);
            let notify_flag = Arc::clone(&self.update_check_notify_ui);
            let pending = Arc::clone(&self.pending_update_result);
            let hwnd_raw = self.host_hwnd.get();
            let spawn_res = std::thread::Builder::new()
                .name("vela-win-updater".to_string())
                .spawn(move || {
                    let outcome = updater::check_for_updates_with_build(
                        APP_VERSION,
                        Some(APP_BUILD),
                        channel,
                    );
                    let should_notify = notify_flag.swap(false, Ordering::SeqCst) || notify_ui;
                    if let Ok(mut guard) = pending.lock() {
                        *guard = Some((outcome, should_notify));
                    }
                    in_flight.store(false, Ordering::SeqCst);
                    if hwnd_raw != 0 {
                        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VELA_UPDATE_RESULT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                });
            if spawn_res.is_err() {
                self.update_check_notify_ui.store(false, Ordering::SeqCst);
                self.update_check_in_flight.store(false, Ordering::SeqCst);
            }
        }

        fn handle_update_result(&self) {
            let result = self
                .pending_update_result
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let Some((outcome, notify_ui)) = result else {
                return;
            };
            match &outcome {
                UpdateCheckOutcome::Available { manifest } => {
                    *self.update_available_version.borrow_mut() = Some(manifest.version.clone());
                    *self.available_update_manifest.borrow_mut() = Some(manifest.clone());
                }
                UpdateCheckOutcome::UpToDate { .. } => {
                    *self.update_available_version.borrow_mut() = None;
                    *self.available_update_manifest.borrow_mut() = None;
                }
                UpdateCheckOutcome::Error { .. } => {}
            }
            if notify_ui {
                let is_zh = self
                    .config
                    .read()
                    .map(|c| c.language != "en")
                    .unwrap_or(true);
                let (toast_msg, is_error) = match &outcome {
                    UpdateCheckOutcome::Available { manifest } => (
                        if is_zh {
                            format!(
                                "发现新版本 Vela v{} (build {})",
                                manifest.version, manifest.build
                            )
                        } else {
                            format!(
                                "Vela v{} (build {}) is available",
                                manifest.version, manifest.build
                            )
                        },
                        false,
                    ),
                    UpdateCheckOutcome::UpToDate { current, .. } => (
                        if is_zh {
                            format!("当前已是最新版本 v{current} (build {APP_BUILD})")
                        } else {
                            format!("Vela is up to date (v{current} · build {APP_BUILD})")
                        },
                        false,
                    ),
                    UpdateCheckOutcome::Error { message } => (
                        if is_zh {
                            format!("检查更新失败: {message}")
                        } else {
                            format!("Update check failed: {message}")
                        },
                        true,
                    ),
                };
                self.ui_window
                    .send_to_ui(&HostToUi::UpdateResult { outcome });
                self.ui_window.send_to_ui(&HostToUi::Toast {
                    message: toast_msg,
                    is_error,
                });
            }
            self.ui_window.send_to_ui(&self.build_snapshot());
            let menu_state = self.tray_menu_state();
            self.tray.borrow().update_tooltip(&format_tray_tooltip(
                &menu_state.status_line,
                &menu_state.health_line,
            ));
        }

        fn trigger_async_update_install(&self) {
            let Some(manifest) = self.available_update_manifest.borrow().clone() else {
                self.ui_window.send_to_ui(&HostToUi::Toast {
                    message: "请先检查更新 / Please check for updates first".to_string(),
                    is_error: true,
                });
                return;
            };
            if self.update_install_in_flight.swap(true, Ordering::SeqCst) {
                return;
            }
            let in_flight = Arc::clone(&self.update_install_in_flight);
            let pending = Arc::clone(&self.pending_install_result);
            let live_status = Arc::clone(&self.live_update_status);
            let hwnd_raw = self.host_hwnd.get();
            let is_zh = self
                .config
                .read()
                .map(|c| c.language != "en")
                .unwrap_or(true);
            let scm_status = service::query_service_scm_status();
            let service_installed = !matches!(
                scm_status,
                health::ScmServiceStatus::NotInstalled | health::ScmServiceStatus::Unsupported
            );
            let service_supports_silent = config::read_service_instance_marker().is_some_and(|m| {
                m.supports_silent_update
                    && m.service_pid != 0
                    && service::is_process_alive(m.service_pid)
            });
            let current_exe_opt = std::env::current_exe().ok();
            let exe_dir_writable = current_exe_opt
                .as_deref()
                .is_some_and(vela_win::auto_update::is_exe_dir_user_writable);
            let has_portable = manifest.has_verified_portable_payload();

            let mut route = vela_win::auto_update::decide_user_install_update_route(
                service_installed,
                service_supports_silent,
                has_portable,
                exe_dir_writable,
            );
            if route == vela_win::auto_update::UserInstallUpdateRoute::SignalSilentService {
                let configured_channel = self
                    .config
                    .read()
                    .map(|c| c.update_channel)
                    .unwrap_or(config::UpdateChannel::Stable);
                let manifest_is_prerelease = vela_win::updater::parse_semver(&manifest.version)
                    .is_ok_and(|v| !v.pre_release.is_empty());
                let trigger_channel = if configured_channel == config::UpdateChannel::Prerelease
                    || manifest_is_prerelease
                {
                    config::UpdateChannel::Prerelease
                } else {
                    config::UpdateChannel::Stable
                };
                if service::signal_service_trigger_update_for_channel(trigger_channel) {
                    in_flight.store(false, Ordering::SeqCst);
                    self.request_companion_refresh_async();
                    self.ui_window.send_to_ui(&HostToUi::Toast {
                        message: if is_zh {
                            "正在后台无感升级服务，约 2–3 秒自动重连…".to_string()
                        } else {
                            "Upgrading service silently in background; reconnecting in ~2–3s…"
                                .to_string()
                        },
                        is_error: false,
                    });
                    return;
                }
                // Legacy or stopped service did not accept trigger event: fall back cleanly.
                route = vela_win::auto_update::UserInstallUpdateRoute::LegacyInstaller;
            }

            if route == vela_win::auto_update::UserInstallUpdateRoute::StandaloneSelfSwap
                && let Some(current_exe) = current_exe_opt
            {
                self.ui_window.send_to_ui(&HostToUi::Toast {
                    message: if is_zh {
                        format!("正在下载并无感升级 Vela v{}（免 UAC）…", manifest.version)
                    } else {
                        format!(
                            "Downloading & silently upgrading to Vela v{} (no UAC)…",
                            manifest.version
                        )
                    },
                    is_error: false,
                });
                let updates_dir = config::app_data_dir().join("updates");
                let spawn_res = std::thread::Builder::new()
                    .name("vela-win-portable-self-swap".to_string())
                    .spawn(move || {
                        let write_usr_phase =
                            |phase: vela_win::auto_update::UpdateStatusPhase, msg: String| {
                                let rec = vela_win::auto_update::UpdateStatusRecord {
                                    phase,
                                    current_version: APP_VERSION.to_string(),
                                    current_build: APP_BUILD.to_string(),
                                    target_version: Some(manifest.version.clone()),
                                    target_build: (!manifest.build.trim().is_empty())
                                        .then(|| manifest.build.clone()),
                                    message: msg,
                                    updated_unix_ms: config::current_unix_ms(),
                                };
                                let _ = vela_win::auto_update::write_user_update_status(&rec);
                                if let Ok(mut g) = live_status.write() {
                                    *g = Some(rec);
                                }
                            };
                        let res = (|| -> std::result::Result<PendingInstallOutcome, String> {
                            write_usr_phase(
                                vela_win::auto_update::UpdateStatusPhase::Downloading,
                                format!("正在下载并校验 Vela v{}…", manifest.version),
                            );
                            let zip_path =
                                updater::download_and_verify_portable_zip(&manifest, &updates_dir)
                                    .map_err(|e| e.to_string())?;
                            let mut new_os = current_exe.as_os_str().to_os_string();
                            new_os.push(".new");
                            let staged_new_exe = std::path::PathBuf::from(new_os);
                            let expected_exe_sha = manifest
                                .exe_sha256
                                .as_deref()
                                .ok_or_else(|| "manifest missing exe_sha256".to_string())?;
                            let extract_res = vela_win::auto_update::extract_vela_win_exe_from_zip(
                                &zip_path,
                                &staged_new_exe,
                                Some(expected_exe_sha),
                                manifest.signer_thumbprint.as_deref(),
                            );
                            let _ = std::fs::remove_file(&zip_path);
                            extract_res.map_err(|e| e.to_string())?;

                            write_usr_phase(
                                vela_win::auto_update::UpdateStatusPhase::Applying,
                                format!("正在无感替换可执行文件至 v{}…", manifest.version),
                            );
                            let backup_old =
                                vela_win::auto_update::backup_old_exe_path(&current_exe);
                            if let Err(err) = vela_win::auto_update::swap_running_executable(
                                &current_exe,
                                &staged_new_exe,
                                &backup_old,
                            ) {
                                let _ = std::fs::remove_file(&staged_new_exe);
                                return Err(err.to_string());
                            }
                            let _ = vela_win::auto_update::update_hkcu_uninstall_display_version(
                                &manifest.version,
                            );
                            let ok_rec = vela_win::auto_update::UpdateStatusRecord {
                                phase: vela_win::auto_update::UpdateStatusPhase::Succeeded,
                                current_version: manifest.version.clone(),
                                current_build: manifest.build.clone(),
                                target_version: Some(manifest.version.clone()),
                                target_build: (!manifest.build.trim().is_empty())
                                    .then(|| manifest.build.clone()),
                                message: format!("已无感升级至 Vela v{}", manifest.version),
                                updated_unix_ms: config::current_unix_ms(),
                            };
                            let _ = vela_win::auto_update::write_user_update_status(&ok_rec);
                            if let Ok(mut g) = live_status.write() {
                                *g = Some(ok_rec);
                            }
                            Ok(PendingInstallOutcome::SelfSwappedRelaunch(current_exe))
                        })();
                        if let Err(ref err_msg) = res {
                            write_usr_phase(
                                vela_win::auto_update::UpdateStatusPhase::Error,
                                format!("无感升级失败: {err_msg}"),
                            );
                        }
                        if let Ok(mut guard) = pending.lock() {
                            *guard = Some(res);
                        }
                        in_flight.store(false, Ordering::SeqCst);
                        if hwnd_raw != 0 {
                            let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                            unsafe {
                                let _ = PostMessageW(
                                    Some(target),
                                    WM_VELA_UPDATE_INSTALL_RESULT,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    });
                if spawn_res.is_err() {
                    self.update_install_in_flight.store(false, Ordering::SeqCst);
                }
                return;
            }

            self.ui_window.send_to_ui(&HostToUi::Toast {
                message: format!(
                    "正在下载并校验 Vela v{}（支持国内镜像加速）…",
                    manifest.version
                ),
                is_error: false,
            });
            let updates_dir = config::app_data_dir().join("updates");
            let spawn_res = std::thread::Builder::new()
                .name("vela-win-update-dl".to_string())
                .spawn(move || {
                    let res = updater::download_and_verify_installer(&manifest, &updates_dir)
                        .map(|(path, _)| PendingInstallOutcome::LaunchInstaller(path))
                        .map_err(|e| e.to_string());
                    if let Ok(mut guard) = pending.lock() {
                        *guard = Some(res);
                    }
                    in_flight.store(false, Ordering::SeqCst);
                    if hwnd_raw != 0 {
                        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VELA_UPDATE_INSTALL_RESULT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                });
            if spawn_res.is_err() {
                self.update_install_in_flight.store(false, Ordering::SeqCst);
            }
        }

        fn handle_update_install_result(&self) {
            let res = self
                .pending_install_result
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let Some(outcome) = res else { return };
            self.ui_window.send_to_ui(&self.build_snapshot());
            match outcome {
                Ok(PendingInstallOutcome::LaunchInstaller(installer_path)) => {
                    if let Err(err) = launch_local_installer(&installer_path) {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: format!("启动安装程序失败: {err}"),
                            is_error: true,
                        });
                    } else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "SHA-256 校验通过，已启动安装程序".to_string(),
                            is_error: false,
                        });
                    }
                }
                Ok(PendingInstallOutcome::SelfSwappedRelaunch(exe_path)) => {
                    if let Err(err) = spawn_relaunched_self(&exe_path, self.start_hidden) {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: format!("重启新版本失败，下次启动自动生效: {err}"),
                            is_error: true,
                        });
                    } else {
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                }
                Err(err) => {
                    self.ui_window.send_to_ui(&HostToUi::Toast {
                        message: format!("下载更新失败: {err}"),
                        is_error: true,
                    });
                }
            }
        }

        fn handle_ui_command(&self, cmd: UiToHost) {
            match cmd {
                UiToHost::RequestState => {
                    self.request_companion_refresh_async();
                    let needs_initial_probe = {
                        let probe = self.vdd_probe.borrow();
                        probe.latest_applied_generation() == 0 && !probe.is_in_flight()
                    };
                    if needs_initial_probe {
                        self.trigger_vdd_probe(false);
                    }
                    self.ui_window.send_to_ui(&self.build_snapshot());
                }
                UiToHost::RefreshDisplays => {
                    self.request_companion_refresh_async();
                    self.trigger_vdd_probe(true);
                    self.ui_window.send_to_ui(&self.build_snapshot());
                }
                UiToHost::RepairService => {
                    if self.companion_state.is_none() || self.repair_pending.get() {
                        return;
                    }
                    let hwnd = self.host_hwnd.get();
                    self.repair_pending.set(true);
                    let launch = std::thread::Builder::new()
                        .name("service-repair".into())
                        .spawn(move || {
                            let (health, session) = companion_health(
                                service::query_service_scm_status(),
                                config::read_service_instance_marker().as_ref(),
                            );
                            // A stale snapshot or a forged UI command cannot initiate an upgrade.
                            let busy = session.is_some_and(|s| {
                                s.connected
                                    && s.is_fresh_at(
                                        config::current_unix_ms(),
                                        SERVICE_STATE_MAX_AGE_MS,
                                    )
                            });
                            let ok = health.can_repair()
                                && !busy
                                && vela_win::ui_window::run_service_repair().is_ok();
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd as *mut core::ffi::c_void)),
                                    WM_VELA_REPAIR_RESULT,
                                    WPARAM(usize::from(ok)),
                                    LPARAM(0),
                                );
                            }
                        });
                    if launch.is_err() {
                        self.repair_pending.set(false);
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            is_error: true,
                            message: "无法启动服务修复 / Could not start service repair".into(),
                        });
                    }
                }
                UiToHost::RefreshUsb => {
                    self.usb_watcher.trigger_recheck();
                    self.request_companion_refresh_async();
                    self.ui_window.send_to_ui(&self.build_snapshot());
                }
                UiToHost::SaveConfig { request_id, config } => {
                    // Keep file and registry I/O outside the lock used by live sessions.
                    let mut saved = self
                        .config
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Err(err) = saved.save_user_edit(config) {
                        tracing::warn!("Settings save failed: {err}");
                        self.ui_window.send_to_ui(&HostToUi::ConfigSaveResult {
                            request_id,
                            config: None,
                        });
                        return;
                    }
                    self.prefer_virtual_flag
                        .store(saved.prefer_virtual_display, Ordering::Relaxed);
                    if let Some(ref vdd) = self.vdd {
                        vdd.set_auto_detach_virtual_display(saved.auto_detach_virtual_display);
                        vdd.set_virtual_display_as_primary(saved.virtual_display_as_primary);
                    }
                    self.viewer_is_zh
                        .store(saved.language != "en", Ordering::Relaxed);
                    self.viewer_relay
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone_from(&saved.custom_relay_url);
                    *self.config.write().unwrap_or_else(|e| e.into_inner()) = saved.clone();
                    self.ui_window.send_to_ui(&HostToUi::ConfigSaveResult {
                        request_id,
                        config: Some(saved),
                    });
                }
                UiToHost::CopyPairingJson => {
                    let id = self.effective_identity();
                    if !id.can_copy_pairing || id.fp.trim().is_empty() || id.pairing_token.is_none()
                    {
                        let msg = if id.health.service.identity_trusted && !id.fp.trim().is_empty()
                        {
                            "配对码已过期或不可用，请点击「刷新配对码」重新生成 / Pairing code expired; click Refresh Code"
                        } else {
                            "后台服务状态异常或配对身份已失效，暂不可复制配对 JSON / Service unavailable; pairing JSON disabled"
                        };
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: msg.to_string(),
                            is_error: true,
                        });
                        return;
                    }
                    let pairing = PairingPayload::new(
                        &id.host_name,
                        &id.lan_ip,
                        &id.ts_ip,
                        id.port,
                        &id.fp,
                        &id.p2p_endpoint_id,
                    )
                    .with_pairing_token(id.pairing_token.clone());
                    let ok = clipboard::write_clipboard_text_transient(&pairing.to_json()).is_ok();
                    self.ui_window.send_to_ui(&HostToUi::Toast {
                        message: if ok {
                            "已复制配对 JSON / Pairing JSON copied".to_string()
                        } else {
                            "复制失败 / Failed to copy".to_string()
                        },
                        is_error: !ok,
                    });
                }
                UiToHost::RotatePairingToken => {
                    if let Some(ref srv) = self.server {
                        match srv.rotate_pairing_token() {
                            Ok(_) => {
                                self.ui_window.send_to_ui(&self.build_snapshot());
                                self.ui_window.send_to_ui(&HostToUi::Toast {
                                    message:
                                        "配对码已刷新，旧二维码立即失效 / Pairing code refreshed"
                                            .to_string(),
                                    is_error: false,
                                });
                            }
                            Err(err) => {
                                self.ui_window.send_to_ui(&HostToUi::Toast {
                                    message: format!("刷新配对码失败: {err}"),
                                    is_error: true,
                                });
                            }
                        }
                    } else if service::signal_service_rotate_token() {
                        self.request_companion_refresh_async();
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "已通知后台服务刷新配对码 / Requested pairing code refresh"
                                .to_string(),
                            is_error: false,
                        });
                    } else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message:
                                "无法通知后台服务刷新配对码，请重启 Vela 服务后重试 / Could not signal service"
                                    .to_string(),
                            is_error: true,
                        });
                    }
                }
                UiToHost::RevokeAllAuthorizedPeers => {
                    if let Some(ref srv) = self.server {
                        match srv.revoke_all_authorized_peers_and_rotate() {
                            Ok((removed, _)) => {
                                if let Some(ref ctrl) = self.session_control {
                                    ctrl.disconnect_active();
                                }
                                self.ui_window.send_to_ui(&self.build_snapshot());
                                self.ui_window.send_to_ui(&HostToUi::Toast {
                                    message: format!(
                                        "已撤销 {removed} 台授权设备并刷新配对码 / Revoked {removed} device(s) & rotated code"
                                    ),
                                    is_error: false,
                                });
                            }
                            Err(err) => {
                                self.ui_window.send_to_ui(&HostToUi::Toast {
                                    message: format!("撤销授权失败: {err}"),
                                    is_error: true,
                                });
                            }
                        }
                    } else if service::signal_service_revoke_all_peers() {
                        self.request_companion_refresh_async();
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message:
                                "已通知后台服务撤销所有授权设备 / Requested revoke all devices"
                                    .to_string(),
                            is_error: false,
                        });
                    } else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message:
                                "无法通知后台服务撤销授权 / Could not signal service to revoke peers"
                                    .to_string(),
                            is_error: true,
                        });
                    }
                }
                UiToHost::CheckUpdates { channel } => {
                    // A manual check must never persist an unconfirmed settings draft.
                    self.trigger_async_update_check(true, channel);
                }
                UiToHost::InstallUpdate => {
                    self.trigger_async_update_install();
                }
                UiToHost::ReturnAllWindows => {
                    if let Some(ref plat) = self.platform {
                        let plat_bg = Arc::clone(plat);
                        let _ = std::thread::Builder::new()
                            .name("vela-win-return-windows".to_string())
                            .spawn(move || {
                                plat_bg.return_all_windows();
                                let _ = plat_bg.evacuate_virtual_display_windows();
                            });
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "已归还所有窗口 / Returned all windows".to_string(),
                            is_error: false,
                        });
                    }
                }
                UiToHost::DisconnectSession => {
                    if let Some(ref ctrl) = self.session_control {
                        let closed = ctrl.disconnect_active();
                        self.ui_window.send_to_ui(&self.build_snapshot());
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: if closed {
                                "已停止控制并断开当前连接 / Stopped control & disconnected"
                                    .to_string()
                            } else {
                                "当前无活动连接 / No active session".to_string()
                            },
                            is_error: false,
                        });
                    } else if service::signal_service_disconnect_session() {
                        self.request_companion_refresh_async();
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "已通知后台服务断开当前连接 / Requested disconnect"
                                .to_string(),
                            is_error: false,
                        });
                    } else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message:
                                "无法通知后台服务断开当前连接 / Could not signal service to disconnect"
                                    .to_string(),
                            is_error: true,
                        });
                    }
                }
                UiToHost::ExportDiagnosticsLog => {
                    let id = self.effective_identity();
                    let extra_header = vec![
                        ("Service Mode Active", id.service_mode_active.to_string()),
                        (
                            "Service Health State",
                            format!("{:?}", id.health.service.state),
                        ),
                        (
                            "Service Health Reason",
                            format!("{:?}", id.health.service.reason),
                        ),
                        ("USB Health State", format!("{:?}", id.health.usb.state)),
                        ("USB Health Reason", id.health.usb.reason_code.clone()),
                        ("Session Connected", id.session.connected.to_string()),
                        (
                            "Connected Client",
                            if id.session.client_name.is_empty() {
                                "(none)".to_string()
                            } else {
                                id.session.client_name.clone()
                            },
                        ),
                        ("VDD Driver Label", id.vdd_driver.clone()),
                    ];
                    match diag_log::export_diagnostics_log(&extra_header) {
                        Ok(path) => {
                            let reveal_res = diag_log::reveal_in_explorer(&path);
                            let fname = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            if let Err(err) = reveal_res {
                                tracing::warn!(
                                    "Failed to reveal exported diagnostics log: {err:#}"
                                );
                            }
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: format!(
                                    "已导出诊断日志: {fname} / Exported diagnostics: {fname}"
                                ),
                                is_error: false,
                            });
                        }
                        Err(err) => {
                            tracing::warn!("Failed to export diagnostics log: {err:#}");
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: format!("导出诊断日志失败: {err}"),
                                is_error: true,
                            });
                        }
                    }
                }
                UiToHost::OpenExternalUrl { url } => match open_external_url(&url) {
                    Ok(()) => {
                        let trimmed = url.trim();
                        if trimmed == VDD_GUIDE_URL || trimmed == SUDOVDA_RELEASE_URL {
                            self.vdd_guide_opened_at
                                .set(Some(std::time::Instant::now()));
                        }
                    }
                    Err(e) => {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: e.to_string(),
                            is_error: true,
                        });
                    }
                },
                UiToHost::ViewerConnectSaved { id } => {
                    if let Some(host) = self.saved_hosts.get(&id) {
                        self.viewer.connect_host(host);
                    } else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "未找到该已保存主机 / Saved host not found".to_string(),
                            is_error: true,
                        });
                    }
                }
                UiToHost::ViewerConnectDiscovered {
                    name,
                    host_os,
                    lan_ip,
                    tailscale_ip,
                    port,
                    fingerprint,
                } => {
                    let target = if let Some(mut existing) = self.saved_hosts.find(&fingerprint, "")
                    {
                        if !lan_ip.trim().is_empty() {
                            existing.lan_ip = lan_ip;
                        }
                        if !tailscale_ip.trim().is_empty() {
                            existing.tailscale_ip = tailscale_ip;
                        }
                        if port > 0 {
                            existing.port = port;
                        }
                        if !host_os.trim().is_empty() && host_os != "unknown" {
                            existing.host_os = host_os;
                        }
                        existing.last_connected_at = now_unix_secs();
                        self.saved_hosts.upsert(existing)
                    } else {
                        let mut draft = SavedHost {
                            id: generate_host_id(),
                            name,
                            host_os,
                            lan_ip,
                            tailscale_ip,
                            global_ipv6s: Vec::new(),
                            port: if port == 0 { 47890 } else { port },
                            fingerprint,
                            p2p_endpoint_id: String::new(),
                            pairing_token: String::new(),
                            display_mode: Default::default(),
                            preferred_refresh_hz: 0,
                            audio_enabled: true,
                            preferred_display_target: None,
                            last_connected_at: now_unix_secs(),
                        };
                        draft.normalize();
                        draft
                    };
                    self.viewer.connect_host(target);
                    self.ui_window.send_to_ui(&self.build_snapshot());
                }
                UiToHost::ViewerPastePairingAndConnect => {
                    let Some(raw) = clipboard::read_clipboard_text_if_safe() else {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message:
                                "剪贴板中没有文本，请先复制目标电脑的配对 JSON / Clipboard is empty"
                                    .to_string(),
                            is_error: true,
                        });
                        return;
                    };
                    match SavedHost::from_pairing_json(&raw) {
                        Ok(parsed) => {
                            // Defer `saved_hosts.upsert` until `HelloAck` succeeds inside
                            // `ViewerState::persist_connected_host` so rejected/expired pairing
                            // tokens are never saved to disk.
                            let label = parsed.name.clone();
                            self.viewer.connect_host(parsed);
                            self.ui_window.send_to_ui(&self.build_snapshot());
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: format!(
                                    "正在验证并连接「{label}」（配对确认后自动保存）…"
                                ),
                                is_error: false,
                            });
                        }
                        Err(_) => {
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: "剪贴板中未检测到有效的 Vela 配对 JSON / Invalid Vela pairing JSON"
                                    .to_string(),
                                is_error: true,
                            });
                        }
                    }
                }
                UiToHost::ViewerSaveManual {
                    id,
                    name,
                    address,
                    pairing_token,
                    p2p_endpoint_id,
                    display_mode,
                    connect_now,
                } => {
                    let host = SavedHost::from_manual_form(
                        id,
                        &name,
                        &address,
                        &pairing_token,
                        &p2p_endpoint_id,
                        "",
                        display_mode,
                        0,
                        true,
                    );
                    if host.candidate_socket_addrs().is_empty() && host.p2p_endpoint_id.is_empty() {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: "请填写有效的 IP:端口 或 P2P Endpoint ID / Invalid address"
                                .to_string(),
                            is_error: true,
                        });
                        return;
                    }
                    let label = host.name.clone();
                    if connect_now {
                        // Defer persistence until `HelloAck` succeeds so invalid/expired tokens
                        // are never written to `saved-hosts.json`.
                        self.viewer.connect_host(host);
                    } else {
                        let _ = self.saved_hosts.upsert(host);
                    }
                    self.ui_window.send_to_ui(&self.build_snapshot());
                    self.ui_window.send_to_ui(&HostToUi::Toast {
                        message: if connect_now {
                            format!("正在验证并连接「{label}」（配对确认后自动保存）…")
                        } else {
                            format!("已保存「{label}」")
                        },
                        is_error: false,
                    });
                }
                UiToHost::ViewerRenameSaved { id, new_name } => {
                    if self.saved_hosts.rename(&id, &new_name) {
                        self.ui_window.send_to_ui(&self.build_snapshot());
                    }
                }
                UiToHost::ViewerDeleteSaved { id } => {
                    self.viewer.disconnect_slot(id.clone());
                    if self.saved_hosts.delete(&id) {
                        self.ui_window.send_to_ui(&self.build_snapshot());
                    }
                }
                UiToHost::ViewerSwitchSlot { slot_id } => {
                    let is_disconnected = self
                        .active_viewer_slots
                        .lock()
                        .ok()
                        .and_then(|slots| {
                            slots
                                .iter()
                                .find(|s| s.id == slot_id)
                                .map(|s| s.is_disconnected)
                        })
                        .unwrap_or(false);
                    self.viewer.switch_slot(slot_id.clone());
                    if is_disconnected {
                        self.viewer.reconnect_slot(slot_id);
                    }
                    self.viewer.bring_to_front();
                }
                UiToHost::ViewerDisconnectSlot { slot_id } => {
                    self.viewer.disconnect_slot(slot_id);
                }
                UiToHost::ViewerOpenWindow => {
                    self.viewer.bring_to_front();
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_desktop_shell(
        rt_handle: tokio::runtime::Handle,
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        server: Arc<VelaServer>,
        config: Arc<RwLock<HostConfig>>,
        prefer_virtual_flag: Arc<AtomicBool>,
        host_clip_tx: broadcast::Sender<String>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        session_control: SessionControlHandle,
        platform: Arc<dyn HostPlatform>,
        vdd: Arc<VirtualDisplayManager>,
        usb_watcher: Arc<UsbAdbBridgeWatcher>,
        usb_evidence: Arc<Mutex<UsbWatcherEvidence>>,
        status_changed_pending: Arc<AtomicBool>,
        shell_hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
        start_hidden: bool,
        open_viewer_tab: bool,
    ) -> Result<()> {
        run_shell_inner(
            rt_handle,
            host_name,
            lan_ip,
            ts_ip,
            port,
            fp,
            p2p_endpoint_id,
            Some(server),
            None,
            Some(session_control),
            Some(platform),
            Some(vdd),
            usb_watcher,
            usb_evidence,
            status_changed_pending,
            shell_hwnd_slot,
            config,
            prefer_virtual_flag,
            host_clip_tx,
            status_rx,
            start_hidden,
            open_viewer_tab,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_service_companion_shell(
        rt_handle: tokio::runtime::Handle,
        companion_state: Arc<RwLock<ServiceRuntimeState>>,
        config: Arc<RwLock<HostConfig>>,
        prefer_virtual_flag: Arc<AtomicBool>,
        host_clip_tx: broadcast::Sender<String>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        usb_watcher: Arc<UsbAdbBridgeWatcher>,
        usb_evidence: Arc<Mutex<UsbWatcherEvidence>>,
        status_changed_pending: Arc<AtomicBool>,
        shell_hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
        start_hidden: bool,
        open_viewer_tab: bool,
    ) -> Result<()> {
        run_shell_inner(
            rt_handle,
            String::new(),
            String::new(),
            String::new(),
            0,
            String::new(),
            String::new(),
            None,
            Some(companion_state),
            None,
            None,
            None,
            usb_watcher,
            usb_evidence,
            status_changed_pending,
            shell_hwnd_slot,
            config,
            prefer_virtual_flag,
            host_clip_tx,
            status_rx,
            start_hidden,
            open_viewer_tab,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_shell_inner(
        rt_handle: tokio::runtime::Handle,
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        server: Option<Arc<VelaServer>>,
        companion_state: Option<Arc<RwLock<ServiceRuntimeState>>>,
        session_control: Option<SessionControlHandle>,
        platform: Option<Arc<dyn HostPlatform>>,
        vdd: Option<Arc<VirtualDisplayManager>>,
        usb_watcher: Arc<UsbAdbBridgeWatcher>,
        usb_evidence: Arc<Mutex<UsbWatcherEvidence>>,
        status_changed_pending: Arc<AtomicBool>,
        shell_hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
        config: Arc<RwLock<HostConfig>>,
        prefer_virtual_flag: Arc<AtomicBool>,
        host_clip_tx: broadcast::Sender<String>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        start_hidden: bool,
        open_viewer_tab: bool,
    ) -> Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance,
            lpszClassName: w!("VelaWinHostShell"),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&cls) };

        // Hidden top-level tool window (NOT `HWND_MESSAGE`) so Windows delivers broadcast system
        // notifications (`WM_QUERYENDSESSION`, `WM_ENDSESSION`, `WM_DISPLAYCHANGE`, `WM_SETTINGCHANGE`).
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("VelaWinHostShell"),
                w!("Vela Host Shell"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .context("CreateWindowExW failed for VelaWinHostShell")?;

        let is_companion = companion_state.is_some();
        let (ui_tx, ui_rx) = mpsc::channel();
        let saved_hosts = Arc::new(SavedHostsStore::load_default());
        let discovered_hosts: Arc<Mutex<Vec<DiscoveredHost>>> = Arc::new(Mutex::new(Vec::new()));
        let active_viewer_slots: Arc<Mutex<Vec<ViewerActiveSlotSummary>>> =
            Arc::new(Mutex::new(Vec::new()));
        let (init_relay, init_is_zh) = config
            .read()
            .map(|c| (c.custom_relay_url.clone(), c.language != "en"))
            .unwrap_or_else(|_| (String::new(), true));
        let viewer_relay = Arc::new(RwLock::new(init_relay));
        let viewer_is_zh = Arc::new(AtomicBool::new(init_is_zh));
        let self_fp_for_mdns = if !fp.is_empty() {
            fp.clone()
        } else {
            companion_state
                .as_ref()
                .and_then(|c| c.read().ok().map(|s| s.fingerprint.clone()))
                .unwrap_or_default()
        };
        let hwnd_raw_init = hwnd.0 as isize;
        let disc_cb_store = Arc::clone(&discovered_hosts);
        let mdns_browser = Some(MdnsHostBrowser::start(self_fp_for_mdns, move |list| {
            if let Ok(mut g) = disc_cb_store.lock() {
                *g = list;
            }
            let target = HWND(hwnd_raw_init as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(
                    Some(target),
                    WM_VELA_VIEWER_STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }));
        let slots_cb_store = Arc::clone(&active_viewer_slots);
        let viewer = ViewerWindowController::new(
            rt_handle.clone(),
            Arc::clone(&saved_hosts),
            Arc::clone(&viewer_relay),
            Arc::clone(&viewer_is_zh),
            Arc::new(move || {
                let target = HWND(hwnd_raw_init as *mut core::ffi::c_void);
                unsafe {
                    let _ =
                        PostMessageW(Some(target), WM_VELA_OPEN_VIEWER_TAB, WPARAM(0), LPARAM(0));
                }
            }),
            Arc::new(move |slots| {
                if let Ok(mut g) = slots_cb_store.lock() {
                    *g = slots;
                }
                let target = HWND(hwnd_raw_init as *mut core::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(
                        Some(target),
                        WM_VELA_VIEWER_STATE_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }),
        );

        let initial_service_health = if is_companion {
            ServiceHealthSnapshot::default()
        } else {
            let local_port = server
                .as_ref()
                .and_then(|s| s.local_addr().ok())
                .map(|a| a.port());
            let local_accept = server.as_ref().map(|s| s.is_accept_loop_alive());
            evaluate_service_health(&ServiceRuntimeEvidence {
                is_desktop_host: true,
                local_listener_port: local_port,
                local_accept_loop_alive: local_accept,
                desktop_version: APP_VERSION.to_string(),
                desktop_build: APP_BUILD.to_string(),
                now_unix_ms: config::current_unix_ms(),
                max_age_ms: SERVICE_STATE_MAX_AGE_MS,
                ..Default::default()
            })
        };
        let service_health_arc = Arc::new(RwLock::new(initial_service_health));
        let companion_refresh_notify = Arc::new(tokio::sync::Notify::new());
        shell_hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        let initial_silent_supported = if is_companion {
            config::read_service_instance_marker().is_some_and(|m| {
                m.supports_silent_update
                    && m.service_pid != 0
                    && service::is_process_alive(m.service_pid)
            })
        } else {
            std::env::current_exe()
                .ok()
                .as_deref()
                .is_some_and(vela_win::auto_update::is_exe_dir_user_writable)
        };
        let initial_update_status = vela_win::auto_update::read_active_update_status(is_companion);
        let silent_update_supported_arc = Arc::new(AtomicBool::new(initial_silent_supported));
        let live_update_status_arc = Arc::new(RwLock::new(initial_update_status));

        let state = Rc::new(ShellState {
            host_hwnd: Cell::new(hwnd.0 as isize),
            host_name,
            lan_ip,
            ts_ip,
            port,
            fp,
            p2p_endpoint_id,
            server,
            companion_state,
            service_health: Arc::clone(&service_health_arc),
            companion_refresh_notify: Arc::clone(&companion_refresh_notify),
            repair_pending: Cell::new(false),
            usb_watcher,
            usb_evidence,
            status_changed_pending: Arc::clone(&status_changed_pending),
            shell_hwnd_slot: Arc::clone(&shell_hwnd_slot),
            session_control,
            platform,
            vdd,
            config,
            prefer_virtual_flag,
            host_clip_tx,
            status_rx,
            update_check_in_flight: Arc::new(AtomicBool::new(false)),
            update_check_notify_ui: Arc::new(AtomicBool::new(false)),
            update_install_in_flight: Arc::new(AtomicBool::new(false)),
            self_sync_posted: Arc::new(AtomicBool::new(false)),
            pending_update_result: Arc::new(Mutex::new(None)),
            pending_install_result: Arc::new(Mutex::new(None)),
            update_available_version: RefCell::new(None),
            available_update_manifest: RefCell::new(None),
            silent_update_supported: Arc::clone(&silent_update_supported_arc),
            live_update_status: Arc::clone(&live_update_status_arc),
            start_hidden,
            vdd_probe: RefCell::new(VddProbeCoordinator::new()),
            vdd_retry: RefCell::new(VddRetrySchedule::new()),
            vdd_probe_thread_active: Arc::new(AtomicBool::new(false)),
            pending_vdd_result: Arc::new(Mutex::new(None)),
            vdd_guide_opened_at: Cell::new(None),
            tray: RefCell::new(TrayController::new()),
            ui_window: VelaUiWindow::new(),
            ui_rx,
            ui_tx,
            saved_hosts,
            discovered_hosts,
            active_viewer_slots,
            viewer_relay,
            viewer_is_zh,
            viewer,
            _mdns_browser: mdns_browser,
        });

        let raw_ptr = Rc::as_ptr(&state) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);
        }

        if !is_companion {
            let _ = clipboard::register_clipboard_listener(hwnd);
        }
        if let Err(err) = state.tray.borrow_mut().install(hwnd, WM_VELA_TRAY) {
            tracing::warn!("System tray icon install failed: {err}");
        }

        // Push live session updates + real service health off the UI thread (zero SCM/disk/subprocess on UI thread).
        let status_pump = if let Some(ref comp) = state.companion_state {
            let comp_bg = Arc::clone(comp);
            let svc_health_bg = Arc::clone(&state.service_health);
            let silent_sup_bg = Arc::clone(&state.silent_update_supported);
            let upd_status_bg = Arc::clone(&state.live_update_status);
            let refresh_bg = Arc::clone(&state.companion_refresh_notify);
            let pending_bg = Arc::clone(&state.status_changed_pending);
            let hwnd_slot_bg = Arc::clone(&state.shell_hwnd_slot);
            let self_sync_posted = Arc::clone(&state.self_sync_posted);
            let viewer_slots_bg = Arc::clone(&state.active_viewer_slots);
            let install_in_flight_bg = Arc::clone(&state.update_install_in_flight);
            rt_handle.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(
                    COMPANION_POLL_INTERVAL_MS,
                ));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut last_tick_instant = std::time::Instant::now();
                let eval_once = || {
                    let scm_status = service::query_service_scm_status();
                    let marker = config::read_service_instance_marker();
                    let service_running = scm_status == health::ScmServiceStatus::Running;

                    let next_silent_sup = marker.as_ref().is_some_and(|m| {
                        m.supports_silent_update
                            && m.service_pid != 0
                            && service::is_process_alive(m.service_pid)
                    });
                    let mut changed =
                        silent_sup_bg.swap(next_silent_sup, Ordering::Relaxed) != next_silent_sup;

                    let next_upd_status = vela_win::auto_update::read_active_update_status(true);
                    if let Ok(mut ug) = upd_status_bg.write()
                        && *ug != next_upd_status
                    {
                        *ug = next_upd_status;
                        changed = true;
                    }

                    let (next_health, state_opt) = companion_health(scm_status, marker.as_ref());

                    // Live interactive tray self-handoff / companion sync: check BOTH retired
                    // `.old` / `.old.<ts>` process image AND newer live service / scoped status,
                    // deferring while outgoing Viewer sessions or an install are active.
                    let active_viewer_count = viewer_slots_bg.lock().map(|g| g.len()).unwrap_or(0);
                    let defer_handoff = vela_win::auto_update::should_defer_interactive_tray_handoff(
                        active_viewer_count,
                        install_in_flight_bg.load(Ordering::Acquire),
                        false,
                    );
                    if !defer_handoff {
                        let svc_release: Option<(String, Option<String>)> = if service_running {
                            if let Some(ref m) = marker
                                && m.service_pid != 0
                                && service::is_process_alive(m.service_pid)
                                && !m.service_version.trim().is_empty()
                            {
                                Some((
                                    m.service_version.clone(),
                                    (!m.service_build.trim().is_empty())
                                        .then(|| m.service_build.clone()),
                                ))
                            } else if let Some(ref st) = state_opt
                                && !st.service_version.trim().is_empty()
                            {
                                Some((st.service_version.clone(), None))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let svc_release_ref = svc_release
                            .as_ref()
                            .map(|(v, b)| (v.as_str(), b.as_deref()));
                        let mut should_post_handoff = false;
                        if let Ok((live_image, live_is_ntfs)) =
                            super::current_live_process_image_path()
                        {
                            let service_exe = service::staged_service_exe_path();
                            let handoff_guard_env =
                                std::env::var(vela_win::auto_update::TRAY_HANDOFF_GUARD_ENV).ok();
                            if let Some(canon) =
                                vela_win::auto_update::resolve_tray_handoff_canonical_exe(
                                    &live_image,
                                    &service_exe,
                                    service_running,
                                )
                            {
                                let canon_exists = canon.is_file()
                                    && std::fs::metadata(&canon).is_ok_and(|m| m.len() > 0);
                                let target_upd_status =
                                    vela_win::auto_update::read_update_status_for_tray_target(
                                        &canon,
                                    );
                                if matches!(
                                    vela_win::auto_update::decide_interactive_tray_self_handoff(
                                        &vela_win::auto_update::TraySelfHandoffInput {
                                            current_image_path: &live_image,
                                            current_image_is_live_ntfs_path: live_is_ntfs,
                                            canonical_exe_path: &canon,
                                            canonical_exe_exists: canon_exists,
                                            running_version: APP_VERSION,
                                            running_build: Some(APP_BUILD),
                                            update_status: target_upd_status.as_ref(),
                                            running_service_release: svc_release_ref,
                                            handoff_guard_env: handoff_guard_env.as_deref(),
                                        },
                                    ),
                                    vela_win::auto_update::TraySelfHandoffDecision::Handoff { .. }
                                ) {
                                    should_post_handoff = true;
                                }
                            } else if svc_release_ref.is_some_and(|(ver, build)| {
                                updater::is_newer_release(ver, build, APP_VERSION, Some(APP_BUILD))
                            }) && !service::is_safe_service_binary_path(&live_image)
                                && vela_win::auto_update::is_exe_dir_user_writable(&live_image)
                            {
                                should_post_handoff = true;
                            }
                        }
                        if should_post_handoff {
                            let hwnd_raw = hwnd_slot_bg.load(Ordering::Acquire);
                            if hwnd_raw != 0 && !self_sync_posted.swap(true, Ordering::AcqRel) {
                                let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(target),
                                        WM_VELA_COMPANION_SELF_SYNC,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                    if let Ok(mut hg) = svc_health_bg.write()
                        && *hg != next_health
                    {
                        *hg = next_health.clone();
                        changed = true;
                    }
                    if let Ok(mut guard) = comp_bg.write() {
                        if next_health.identity_trusted {
                            if let Some(next) = state_opt
                                && !guard.same_visible_state(&next)
                            {
                                *guard = next;
                                changed = true;
                            }
                        } else if guard.connected
                            || guard.pairing_token.is_some()
                            || !guard.fingerprint.is_empty()
                        {
                            guard.connected = false;
                            guard.client_name.clear();
                            guard.rtt_ms = 0;
                            guard.bitrate_kbps = 0;
                            guard.pairing_token = None;
                            guard.fingerprint.clear();
                            guard.lan_ip.clear();
                            guard.tailscale_ip.clear();
                            guard.p2p_endpoint_id.clear();
                            guard.authorized_peer_count = 0;
                            guard.usb_bridge_port = None;
                            guard.transport_kind = None;
                            guard.hello_completed = None;
                            guard.protocol_data_seen = None;
                            changed = true;
                        }
                    }
                    if changed {
                        post_status_changed_coalesced(&hwnd_slot_bg, &pending_bg);
                    }
                };
                eval_once();
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {}
                        _ = refresh_bg.notified() => {}
                    }
                    let woke_from_sleep =
                        last_tick_instant.elapsed() > std::time::Duration::from_secs(10);
                    last_tick_instant = std::time::Instant::now();
                    if woke_from_sleep {
                        tracing::info!("Detected system sleep/wake jump; re-verifying service health immediately");
                    }
                    eval_once();
                }
            })
        } else {
            let mut status_watch = state.status_rx.clone();
            let server_bg = state.server.clone();
            let svc_health_bg = Arc::clone(&state.service_health);
            let upd_status_bg = Arc::clone(&state.live_update_status);
            let pending_bg = Arc::clone(&state.status_changed_pending);
            let hwnd_slot_bg = Arc::clone(&state.shell_hwnd_slot);
            let self_sync_posted = Arc::clone(&state.self_sync_posted);
            let viewer_slots_bg = Arc::clone(&state.active_viewer_slots);
            let install_in_flight_bg = Arc::clone(&state.update_install_in_flight);
            rt_handle.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(
                    COMPANION_POLL_INTERVAL_MS,
                ));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        res = status_watch.changed() => {
                            if res.is_err() {
                                break;
                            }
                            post_status_changed_coalesced(&hwnd_slot_bg, &pending_bg);
                        }
                        _ = ticker.tick() => {
                            let local_port = server_bg
                                .as_ref()
                                .and_then(|s| s.local_addr().ok())
                                .map(|a| a.port());
                            let local_accept = server_bg.as_ref().map(|s| s.is_accept_loop_alive());
                            let next_health = evaluate_service_health(&ServiceRuntimeEvidence {
                                is_desktop_host: true,
                                local_listener_port: local_port,
                                local_accept_loop_alive: local_accept,
                                desktop_version: APP_VERSION.to_string(),
                                desktop_build: APP_BUILD.to_string(),
                                now_unix_ms: config::current_unix_ms(),
                                max_age_ms: SERVICE_STATE_MAX_AGE_MS,
                                ..Default::default()
                            });
                            let mut changed = false;
                            if let Ok(mut hg) = svc_health_bg.write()
                                && *hg != next_health
                            {
                                *hg = next_health;
                                changed = true;
                            }
                            let next_upd = vela_win::auto_update::read_active_update_status(false);
                            if let Ok(mut ug) = upd_status_bg.write()
                                && *ug != next_upd
                            {
                                *ug = next_upd;
                                changed = true;
                            }
                            let active_viewer_count =
                                viewer_slots_bg.lock().map(|g| g.len()).unwrap_or(0);
                            let defer_handoff =
                                vela_win::auto_update::should_defer_interactive_tray_handoff(
                                    active_viewer_count,
                                    install_in_flight_bg.load(Ordering::Acquire),
                                    status_watch.borrow().connected,
                                );
                            if !defer_handoff
                                && let Ok((live_image, live_is_ntfs)) =
                                    super::current_live_process_image_path()
                            {
                                let service_exe = service::staged_service_exe_path();
                                let handoff_guard_env =
                                    std::env::var(vela_win::auto_update::TRAY_HANDOFF_GUARD_ENV).ok();
                                if let Some(canon) =
                                    vela_win::auto_update::resolve_tray_handoff_canonical_exe(
                                        &live_image,
                                        &service_exe,
                                        false,
                                    )
                                {
                                    let canon_exists = canon.is_file()
                                        && std::fs::metadata(&canon).is_ok_and(|m| m.len() > 0);
                                    let target_upd_status =
                                        vela_win::auto_update::read_update_status_for_tray_target(
                                            &canon,
                                        );
                                    if matches!(
                                        vela_win::auto_update::decide_interactive_tray_self_handoff(
                                            &vela_win::auto_update::TraySelfHandoffInput {
                                                current_image_path: &live_image,
                                                current_image_is_live_ntfs_path: live_is_ntfs,
                                                canonical_exe_path: &canon,
                                                canonical_exe_exists: canon_exists,
                                                running_version: APP_VERSION,
                                                running_build: Some(APP_BUILD),
                                                update_status: target_upd_status.as_ref(),
                                                running_service_release: None,
                                                handoff_guard_env: handoff_guard_env.as_deref(),
                                            },
                                        ),
                                        vela_win::auto_update::TraySelfHandoffDecision::Handoff { .. }
                                    ) {
                                        let hwnd_raw = hwnd_slot_bg.load(Ordering::Acquire);
                                        if hwnd_raw != 0
                                            && !self_sync_posted.swap(true, Ordering::AcqRel)
                                        {
                                            let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                                            unsafe {
                                                let _ = PostMessageW(
                                                    Some(target),
                                                    WM_VELA_COMPANION_SELF_SYNC,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            if changed {
                                post_status_changed_coalesced(&hwnd_slot_bg, &pending_bg);
                            }
                        }
                    }
                }
            })
        };

        state.ui_window.set_activated_notify(WM_VELA_UI_ACTIVATED);

        if !start_hidden || open_viewer_tab {
            let _ = state.ui_window.show(
                Some(hwnd),
                &config::webview_user_data_dir(),
                state.ui_tx.clone(),
                WM_VELA_UI_MSG,
                system_prefers_dark_mode(),
            );
            state.ui_window.send_to_ui(&state.build_snapshot());
            if open_viewer_tab {
                state.ui_window.send_to_ui(&HostToUi::SwitchTab {
                    tab: "viewer".to_string(),
                });
            }
        }

        // Kick off one silent background update check and one read-only VDD health probe off the UI thread.
        state.trigger_async_update_check(false, None);
        state.trigger_vdd_probe(false);

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        state.kill_vdd_retry_timer();
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_USB_DEBOUNCE);
        }
        state.shell_hwnd_slot.store(0, Ordering::Release);
        status_pump.abort();
        state.viewer.shutdown();
        if !is_companion {
            clipboard::unregister_clipboard_listener(hwnd);
        }
        state.ui_window.close();
        state.tray.borrow_mut().remove();
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            CoUninitialize();
        }
        Ok(())
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ShellState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let state = unsafe { &*ptr };
        match msg {
            WM_CLIPBOARDUPDATE => {
                if state.companion_state.is_none()
                    && let Some(text) = clipboard::read_clipboard_text_if_safe()
                {
                    let _ = state.host_clip_tx.send(text);
                }
                LRESULT(0)
            }
            WM_VELA_TRAY => {
                let menu_state = state.tray_menu_state();
                state
                    .tray
                    .borrow()
                    .handle_callback(hwnd, lparam, &menu_state);
                LRESULT(0)
            }
            WM_VELA_UI_MSG => {
                while let Ok(cmd) = state.ui_rx.try_recv() {
                    state.handle_ui_command(cmd);
                }
                LRESULT(0)
            }
            WM_VELA_STATUS_CHANGED => {
                state.status_changed_pending.store(false, Ordering::Release);
                state.ui_window.send_to_ui(&state.build_snapshot());
                let menu_state = state.tray_menu_state();
                state.tray.borrow().update_tooltip(&format_tray_tooltip(
                    &menu_state.status_line,
                    &menu_state.health_line,
                ));
                LRESULT(0)
            }
            WM_DEVICECHANGE => {
                if matches!(
                    wparam.0,
                    DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE | DBT_DEVNODES_CHANGED
                ) {
                    unsafe {
                        let _ = SetTimer(
                            Some(hwnd),
                            TIMER_USB_DEBOUNCE,
                            DEVICE_CHANGE_DEBOUNCE_MS as u32,
                            None,
                        );
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_VELA_UPDATE_RESULT => {
                state.handle_update_result();
                LRESULT(0)
            }
            WM_VELA_UPDATE_INSTALL_RESULT => {
                state.handle_update_install_result();
                LRESULT(0)
            }
            WM_VELA_VDD_HEALTH_RESULT => {
                state.handle_vdd_health_result();
                LRESULT(0)
            }
            WM_VELA_UI_ACTIVATED => {
                state.handle_ui_activated();
                LRESULT(0)
            }
            WM_VELA_REPAIR_RESULT => {
                state.repair_pending.set(false);
                state.request_companion_refresh_async();
                let message = if wparam.0 != 0 {
                    "正在检查服务状态 / Checking service health"
                } else {
                    "未完成修复，请检查服务状态和管理员授权 / Repair did not complete. Check service status and administrator approval."
                };
                state.ui_window.send_to_ui(&HostToUi::Toast {
                    is_error: wparam.0 == 0,
                    message: message.into(),
                });
                LRESULT(0)
            }
            WM_VELA_COMPANION_SELF_SYNC => {
                let active_viewer_count = state
                    .active_viewer_slots
                    .lock()
                    .map(|g| g.len())
                    .unwrap_or(0);
                let install_in_flight = state.update_install_in_flight.load(Ordering::Acquire);
                let standalone_connected =
                    state.companion_state.is_none() && state.status_rx.borrow().connected;
                if vela_win::auto_update::should_defer_interactive_tray_handoff(
                    active_viewer_count,
                    install_in_flight,
                    standalone_connected,
                ) {
                    state.self_sync_posted.store(false, Ordering::Release);
                    return LRESULT(0);
                }

                let mut quitting = false;
                match super::try_handoff_interactive_tray() {
                    Ok(Some((target_exe, guard_value))) => {
                        tracing::info!(
                            "Live interactive tray handing off to canonical binary {}",
                            target_exe.display()
                        );
                        if let Err(err) = super::spawn_companion_handoff(
                            &target_exe,
                            true,
                            false,
                            Some(&guard_value),
                        ) {
                            tracing::warn!("Live interactive tray handoff failed: {err:#}");
                        } else {
                            quitting = true;
                            unsafe {
                                PostQuitMessage(0);
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!("Live interactive tray handoff skipped: {err:#}");
                    }
                }
                if !quitting && state.companion_state.is_some() {
                    match try_self_sync_companion_to_service_binary() {
                        Ok(Some(upgraded_exe)) => {
                            tracing::info!(
                                "Live Companion synced to upgraded VelaHostService binary; relaunching --background --cleanup-old-exe"
                            );
                            if let Err(err) = spawn_relaunched_self(&upgraded_exe, true) {
                                tracing::warn!("Live Companion relaunch failed: {err:#}");
                            } else {
                                quitting = true;
                                unsafe {
                                    PostQuitMessage(0);
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!("Live Companion self-sync skipped: {err:#}");
                        }
                    }
                }
                if !quitting {
                    state.self_sync_posted.store(false, Ordering::Release);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_VDD_RETRY {
                    state.handle_vdd_retry_timer();
                } else if wparam.0 == TIMER_USB_DEBOUNCE {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_USB_DEBOUNCE);
                    }
                    state.usb_watcher.trigger_recheck();
                }
                LRESULT(0)
            }
            WM_VELA_VIEWER_STATE_CHANGED => {
                state.ui_window.send_to_ui(&state.build_snapshot());
                LRESULT(0)
            }
            WM_VELA_OPEN_VIEWER_TAB => {
                let _ = state.ui_window.show(
                    Some(hwnd),
                    &config::webview_user_data_dir(),
                    state.ui_tx.clone(),
                    WM_VELA_UI_MSG,
                    system_prefers_dark_mode(),
                );
                state.ui_window.send_to_ui(&state.build_snapshot());
                state.ui_window.send_to_ui(&HostToUi::SwitchTab {
                    tab: "viewer".to_string(),
                });
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                state.ui_window.set_dark_mode(system_prefers_dark_mode());
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DISPLAYCHANGE => {
                if let Some(ref vdd) = state.vdd
                    && (has_pending_recovery_snapshots()
                        || vela_win::display::vdd::has_pending_display_leases())
                {
                    match vdd.retry_pending_recovery_on_display_change() {
                        Some(SnapshotRestoreStatus::Complete) => {
                            tracing::info!(
                                "Recovered pending VDD recovery snapshot(s) on WM_DISPLAYCHANGE."
                            );
                        }
                        Some(SnapshotRestoreStatus::Partial {
                            mode_restored,
                            dpi_restored,
                        }) => {
                            tracing::warn!(
                                "Partially recovered pending VDD snapshot(s) on WM_DISPLAYCHANGE (mode_restored={mode_restored}, dpi_restored={dpi_restored}); remaining entries retained."
                            );
                        }
                        Some(SnapshotRestoreStatus::Failed) => {
                            tracing::debug!(
                                "Deferred pending VDD snapshot recovery on WM_DISPLAYCHANGE (display still unavailable)."
                            );
                        }
                        None => {}
                    }
                }
                if let Some(ref platform) = state.platform
                    && let Some(shared_geo) = platform.shared_display_geometry()
                {
                    let monitors = display::enumerate_monitors();
                    let desktop_epoch = platform
                        .desktop_coordinator()
                        .map(|c| c.epoch())
                        .unwrap_or(1);
                    let snapshots =
                        display::build_display_geometry_snapshots(&monitors, desktop_epoch, None);
                    let _ = shared_geo.refresh_topology(snapshots);
                }
                state.trigger_vdd_probe(true);
                state.ui_window.send_to_ui(&state.build_snapshot());
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    tracing::info!(
                        "WM_ENDSESSION received; releasing remote session and restoring display topology."
                    );
                    if let Some(ref ctrl) = state.session_control {
                        ctrl.disconnect_active();
                    }
                    if let Some(ref platform) = state.platform {
                        platform.release_all_keys();
                        let _ = platform.evacuate_virtual_display_windows();
                    }
                    if let Some(ref vdd) = state.vdd {
                        let _ = vdd.restore_and_release();
                    }
                    if let Some(ref platform) = state.platform {
                        platform.return_all_windows();
                    }
                    unsafe { PostQuitMessage(0) };
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd_id = (wparam.0 & 0xFFFF) as u16;
                match cmd_id {
                    CMD_TRAY_SHOW => {
                        let _ = state.ui_window.show(
                            Some(hwnd),
                            &config::webview_user_data_dir(),
                            state.ui_tx.clone(),
                            WM_VELA_UI_MSG,
                            system_prefers_dark_mode(),
                        );
                        state.ui_window.send_to_ui(&state.build_snapshot());
                    }
                    CMD_TRAY_OPEN_VIEWER => {
                        let _ = state.ui_window.show(
                            Some(hwnd),
                            &config::webview_user_data_dir(),
                            state.ui_tx.clone(),
                            WM_VELA_UI_MSG,
                            system_prefers_dark_mode(),
                        );
                        state.ui_window.send_to_ui(&state.build_snapshot());
                        state.ui_window.send_to_ui(&HostToUi::SwitchTab {
                            tab: "viewer".to_string(),
                        });
                    }
                    CMD_TRAY_COPY_PAIRING => {
                        state.handle_ui_command(UiToHost::CopyPairingJson);
                    }
                    CMD_TRAY_CHECK_UPDATES => {
                        let _ = state.ui_window.show(
                            Some(hwnd),
                            &config::webview_user_data_dir(),
                            state.ui_tx.clone(),
                            WM_VELA_UI_MSG,
                            system_prefers_dark_mode(),
                        );
                        state.handle_ui_command(UiToHost::CheckUpdates { channel: None });
                    }
                    CMD_TRAY_QUIT => unsafe {
                        PostQuitMessage(0);
                    },
                    _ => {}
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_agent_shutdown_delivers_handoff_to_quic_peer_before_exit() {
        use std::time::Duration;
        use vela_protocol::ControlMessage;
        let runtime = || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
        };
        for via_usb in [false, true] {
            let agent_rt = runtime();
            let peer_rt = runtime();
            let server = agent_rt.block_on(async {
                VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap()
            });
            let addr = server.local_addr().unwrap();
            let bridge = server.usb_bridge_port().expect("loopback USB bridge");
            let fp = server.fingerprint_hex();
            let peer = peer_rt.spawn(async move {
                let (client, _, _) = vela_transport::connect_race_with_p2p_and_usb(
                    if via_usb {
                        &[]
                    } else {
                        std::slice::from_ref(&addr)
                    },
                    Some(&fp),
                    None,
                    false,
                    None,
                    via_usb.then_some(bridge),
                    Duration::from_secs(3),
                )
                .await
                .unwrap();
                client
                    .send_control(&ControlMessage::Ping { ts_us: 85 })
                    .await
                    .unwrap();
                client
            });
            let host = agent_rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    let host = server.accept().await.unwrap();
                    assert_eq!(host.is_via_usb_bridge(), via_usb);
                    assert!(matches!(
                        host.recv_control().await.unwrap(),
                        ControlMessage::Ping { ts_us: 85 }
                    ));
                    host
                })
                .await
                .unwrap()
            });
            let client = peer_rt.block_on(peer).unwrap();
            close_host_transport(&agent_rt, &server, true);
            drop(host);
            drop(server);
            drop(agent_rt);
            let err = peer_rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), client.recv_control())
                    .await
                    .expect("peer must not wait for QUIC idle timeout")
                    .unwrap_err()
            });
            assert!(
                matches!(&err, TransportError::PeerShutdown(reason) if reason == "session handoff"),
                "via_usb={via_usb}: {err}"
            );
        }
    }

    #[test]
    fn parses_cli_flags_cleanly() {
        let args = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
        let default_opts = CliOptions {
            probe_viewer_seconds: 8,
            ..CliOptions::default()
        };
        assert_eq!(
            parse_cli_args(args(&["--background", "--port", "47891"])).unwrap(),
            CliOptions {
                start_hidden: true,
                port_override: Some(47891),
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--probe-capture"])).unwrap(),
            CliOptions {
                probe_capture: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&[
                "--probe-viewer",
                "192.168.1.86:47890",
                "--token",
                "abc",
                "--seconds",
                "5"
            ]))
            .unwrap(),
            CliOptions {
                probe_viewer_addr: Some("192.168.1.86:47890".into()),
                probe_viewer_token: Some("abc".into()),
                probe_viewer_seconds: 5,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--viewer"])).unwrap(),
            CliOptions {
                open_viewer: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--headless"])).unwrap(),
            CliOptions {
                headless: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--headless", "--print-pairing-once"])).unwrap(),
            CliOptions {
                headless: true,
                print_pairing_once: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--smoke"])).unwrap(),
            CliOptions {
                smoke: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--trigger-update"])).unwrap(),
            CliOptions {
                trigger_update: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--trigger-update", "--prerelease"])).unwrap(),
            CliOptions {
                trigger_update: true,
                trigger_update_prerelease: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--service"])).unwrap(),
            CliOptions {
                service: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--install-service"])).unwrap(),
            CliOptions {
                install_service: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--uninstall-service"])).unwrap(),
            CliOptions {
                uninstall_service: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--complete-service-update"])).unwrap(),
            CliOptions {
                complete_service_update: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--background", "--cleanup-old-exe"])).unwrap(),
            CliOptions {
                start_hidden: true,
                cleanup_old_exe: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--session-agent"])).unwrap(),
            CliOptions {
                session_agent: true,
                ..default_opts.clone()
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--no-vdd", "--headless"])).unwrap(),
            CliOptions {
                no_vdd: true,
                headless: true,
                ..default_opts
            }
        );
        let mut cfg = HostConfig::default();
        assert!(cfg.prefer_virtual_display);
        cfg.apply_no_vdd_override(true);
        assert!(!cfg.prefer_virtual_display);
        assert!(parse_cli_args(args(&["--unknown"])).is_err());
    }

    #[test]
    fn headless_stdout_omits_pairing_token_unless_print_pairing_once_is_passed() {
        let args = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
        let secret_token = "super-secret-single-use-token-9f8e7d";
        let pairing = PairingPayload::new(
            "WIN-HEADLESS",
            "192.168.1.50",
            "100.64.0.9",
            47890,
            "a".repeat(64),
            "peer-abc",
        )
        .with_pairing_token(Some(secret_token.to_string()));

        // Default `--headless` MUST omit `PAIRING_JSON` and `pairing_token` from stdout.
        let default_headless = parse_cli_args(args(&["--headless"])).unwrap();
        assert!(!default_headless.print_pairing_once);
        let default_out = format_headless_pairing_stdout(&pairing, &default_headless);
        assert_eq!(default_out, None);

        // `--session-agent` MUST also omit stdout credentials even if `--print-pairing-once` is passed.
        let session_agent =
            parse_cli_args(args(&["--session-agent", "--print-pairing-once"])).unwrap();
        assert_eq!(
            format_headless_pairing_stdout(&pairing, &session_agent),
            None
        );

        // Explicit `--headless --print-pairing-once` emits single-line `PAIRING_JSON=...` with token.
        let opt_in = parse_cli_args(args(&["--headless", "--print-pairing-once"])).unwrap();
        let printed = format_headless_pairing_stdout(&pairing, &opt_in)
            .expect("--print-pairing-once must emit PAIRING_JSON in --headless mode");
        assert!(printed.starts_with("PAIRING_JSON="));
        assert!(printed.contains("pairing_token"));
        assert!(printed.contains(secret_token));
        let json_part = printed.strip_prefix("PAIRING_JSON=").unwrap();
        let parsed = PairingPayload::from_json(json_part).unwrap();
        assert_eq!(parsed.pairing_token.as_deref(), Some(secret_token));
    }

    #[test]
    fn installed_service_never_falls_back_to_a_different_pairing_store() {
        use health::ScmServiceStatus::*;
        for status in [
            Running,
            StartPending,
            StopPending,
            Stopped,
            Paused,
            AccessDenied,
            QueryError,
        ] {
            assert!(needs_service_companion(status, false), "{status:?}");
        }
        assert!(needs_service_companion(NotInstalled, true));
        assert!(!needs_service_companion(NotInstalled, false));
        assert!(!needs_service_companion(Unsupported, false));
    }

    #[test]
    fn detects_addr_in_use_transport_error_accurately() {
        let in_use = TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "address in use",
        ));
        let denied = TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert!(is_addr_in_use(&in_use));
        assert!(!is_addr_in_use(&denied));
        assert!(!is_addr_in_use(&TransportError::Closed));
    }

    #[test]
    fn live_target_bounds_follows_active_physical_or_virtual_session_target() {
        let primary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "Dell U2723QE".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 3840,
            height: 2160,
            scale: 2,
            refresh_hz: 60,
        };
        let virtual_disp = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 2160,
            width: 2560,
            height: 1600,
            scale: 2,
            refresh_hz: 120,
        };
        let secondary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "LG UltraFine".into(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let monitors = [primary, virtual_disp, secondary];

        // Default with no session override and `prefer_virtual = true` selects virtual display.
        assert_eq!(
            resolve_target_bounds_against_monitors(
                &monitors,
                &SessionDisplayBinding::default(),
                Some(r"\\.\DISPLAY2"),
                true,
            ),
            Some((3840, 2160, 2560, 1600))
        );

        // Explicit physical primary override ignores static `prefer_virtual = true` and VDD device.
        assert_eq!(
            resolve_target_bounds_against_monitors(
                &monitors,
                &SessionDisplayBinding {
                    device_name: Some(r"\\.\DISPLAY1".into()),
                    is_virtual_override: Some(false),
                },
                Some(r"\\.\DISPLAY2"),
                true,
            ),
            Some((0, 0, 3840, 2160))
        );

        // Explicit secondary physical monitor (`\\.\DISPLAY3`) maps strictly to its negative-origin bounds.
        assert_eq!(
            resolve_target_bounds_against_monitors(
                &monitors,
                &SessionDisplayBinding {
                    device_name: Some(r"\\.\DISPLAY3".into()),
                    is_virtual_override: Some(false),
                },
                Some(r"\\.\DISPLAY2"),
                true,
            ),
            Some((-1920, 0, 1920, 1080))
        );

        // Unplugged explicitly bound monitor MUST return `None` (never silently fall back to
        // physical primary or virtual display).
        assert_eq!(
            resolve_target_bounds_against_monitors(
                &monitors,
                &SessionDisplayBinding {
                    device_name: Some(r"\\.\DISPLAY9".into()),
                    is_virtual_override: Some(false),
                },
                Some(r"\\.\DISPLAY2"),
                true,
            ),
            None
        );
    }

    #[test]
    fn exam_rc8_default_tracing_env_filter_quiets_iroh_spam_and_honors_rust_log() {
        use std::io::Write;
        use std::sync::Mutex;

        #[derive(Clone, Default)]
        struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

        struct CaptureGuard(Arc<Mutex<Vec<u8>>>);

        impl Write for CaptureGuard {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
            type Writer = CaptureGuard;

            fn make_writer(&'a self) -> Self::Writer {
                CaptureGuard(Arc::clone(&self.0))
            }
        }

        let run_with_override = |rust_log: Option<&str>| -> String {
            let writer = CaptureWriter::default();
            let subscriber = tracing_subscriber::fmt()
                .with_env_filter(build_tracing_env_filter(rust_log))
                .with_ansi(false)
                .with_writer(writer.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                tracing::info!(target: "vela_win", "host_ready_marker");
                tracing::warn!(target: "iroh::address_lookup::pkarr", "pkarr_warn_noise");
                tracing::error!(target: "iroh::address_lookup::pkarr", "pkarr_error_keep");
                tracing::warn!(target: "iroh::net_report", "net_report_warn_noise");
                tracing::error!(target: "iroh::net_report", "net_report_error_keep");
                tracing::info!(
                    target: "iroh::socket::transports::relay::actor",
                    "relay_home_flap_noise"
                );
                tracing::warn!(
                    target: "iroh::socket::transports::relay::actor",
                    "relay_warn_keep"
                );
                tracing::info!(target: "iroh::socket", "socket_info_noise");
                tracing::warn!(target: "iroh::socket", "socket_warn_keep");
            });
            let bytes = writer.0.lock().unwrap().clone();
            String::from_utf8(bytes).expect("utf8 log output")
        };

        // 1. Default (no RUST_LOG) and blank RUST_LOG quiet noisy iroh targets while keeping
        //    Vela info and genuine iroh error/warn events.
        for empty_override in [None, Some(""), Some("   ")] {
            let logs = run_with_override(empty_override);
            assert!(logs.contains("host_ready_marker"), "logs={logs}");
            assert!(!logs.contains("pkarr_warn_noise"), "logs={logs}");
            assert!(logs.contains("pkarr_error_keep"), "logs={logs}");
            assert!(!logs.contains("net_report_warn_noise"), "logs={logs}");
            assert!(logs.contains("net_report_error_keep"), "logs={logs}");
            assert!(!logs.contains("relay_home_flap_noise"), "logs={logs}");
            assert!(logs.contains("relay_warn_keep"), "logs={logs}");
            assert!(!logs.contains("socket_info_noise"), "logs={logs}");
            assert!(logs.contains("socket_warn_keep"), "logs={logs}");
        }

        // 2. Explicit RUST_LOG override is honored cleanly for deep iroh diagnostics.
        let override_logs = run_with_override(Some(
            "info,iroh::address_lookup::pkarr=warn,iroh::socket::transports::relay=info",
        ));
        assert!(
            override_logs.contains("host_ready_marker"),
            "override_logs={override_logs}"
        );
        assert!(
            override_logs.contains("pkarr_warn_noise"),
            "override_logs={override_logs}"
        );
        assert!(
            override_logs.contains("relay_home_flap_noise"),
            "override_logs={override_logs}"
        );
    }
}
