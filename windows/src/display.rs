//! Graceful Dual-Mode Virtual Display probing & monitor selection for Windows 10/11.
//!
//! Probes installed IddCx indirect/virtual display adapters (e.g. SudoMaker Virtual Display Driver,
//! Parsec VDD, Indirect Display Driver) via `EnumDisplayDevicesW`, preferring a virtual monitor
//! when available and falling back seamlessly to the active physical monitor otherwise.

use serde::{Deserialize, Serialize};
use vela_protocol::HostDisplayInfo;

pub use crate::windows_mgr::{
    MAX_DISPLAY_THUMBNAIL_HEIGHT, MAX_DISPLAY_THUMBNAIL_WIDTH, capture_display_thumbnails,
    capture_display_thumbnails_with,
};

/// Dynamic Windows Virtual Display Driver (IddCx) lifecycle and mode controller.
#[path = "vdd.rs"]
pub mod vdd;

/// Mixed-DPI unified physical-pixel display geometry snapshot & coordinate transforms.
#[path = "display_geometry.rs"]
pub mod geometry;

pub use geometry::{
    CcdDisplayMeta, ContentViewportPx, DisplayGeometrySnapshot, DisplayRectPx,
    GeometryRefreshOutcome, SharedDisplayGeometry, build_display_geometry_snapshots,
    compute_virtual_desktop_rect, fallback_stable_device_id, format_ccd_stable_device_id,
    norm_to_screen_px_rect, screen_px_to_norm_rect, screen_px_to_virtual_desktop_rect,
    stable_device_id_for_device, virtual_desktop_to_screen_px_rect,
};

/// Guided install URL surfaced in Settings UI when no IddCx virtual display driver is installed.
pub const VIRTUAL_DISPLAY_GUIDE_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";

/// Public status summary exposed to `SessionController` and WebView2 UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayModeStatus {
    pub has_virtual_display: bool,
    pub active_monitor_name: String,
    pub width: u16,
    pub height: u16,
    pub scale: u8,
}

impl Default for DisplayModeStatus {
    fn default() -> Self {
        Self {
            has_virtual_display: false,
            active_monitor_name: "Primary Display".to_string(),
            width: 1920,
            height: 1080,
            scale: 1,
        }
    }
}

/// Normalized geometry and metadata for one active Windows display adapter/monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorDescriptor {
    pub device_name: String,
    pub adapter_string: String,
    pub is_primary: bool,
    pub is_virtual: bool,
    pub left: i32,
    pub top: i32,
    pub width: u16,
    pub height: u16,
    pub scale: u8,
    pub refresh_hz: u16,
}

impl Default for MonitorDescriptor {
    fn default() -> Self {
        Self {
            device_name: String::new(),
            adapter_string: "Primary Display".to_string(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        }
    }
}

/// Converts an effective Windows monitor DPI (e.g. `96`, `144`, `192`, `288`) into Vela's
/// integer scale factor (`1..=3`), replacing the broken `DEVMODEW.dmLogPixels` lookup.
pub fn dpi_to_scale(dpi_x: u32) -> u8 {
    if dpi_x == 0 {
        return 1;
    }
    ((f64::from(dpi_x) / 96.0).round() as u8).clamp(1, 3)
}

/// Converts a Windows CCD percentage scale (e.g. `100`, `150`, `200`, `300`) into Vela's
/// integer scale factor (`1..=3`).
pub fn dpi_percent_to_scale(percent: u32) -> u8 {
    if percent == 0 {
        return 1;
    }
    dpi_to_scale((percent.saturating_mul(96) + 50) / 100)
}

/// Identifies known Windows IddCx virtual display adapters by `DeviceString` or `DeviceID`.
pub fn is_virtual_display_adapter(adapter_string: &str, device_id: &str) -> bool {
    let combined = format!(
        "{} {}",
        adapter_string.to_ascii_lowercase(),
        device_id.to_ascii_lowercase()
    );
    const MARKERS: &[&str] = &[
        "virtual display",
        "sudovda",
        "sudomaker",
        "mttvdd",
        "mtt virtual",
        "virtual-display-driver",
        "parsec virtual",
        "parsec vdd",
        "parsecvdd",
        "indirect display",
        "iddsampledriver",
        "iddcx",
        "usb mobile monitor",
        "spacedesk",
        "amyuni",
        "orayidd",
        "oray virtual",
        "sunlogin",
        "apollo virtual",
    ];
    MARKERS.iter().any(|m| combined.contains(m))
}

/// Selects the active monitor for capture/input honoring `prefer_virtual`.
/// Falls back seamlessly to the primary physical monitor if no virtual display is present.
pub fn select_active_display(
    monitors: &[MonitorDescriptor],
    prefer_virtual: bool,
) -> (DisplayModeStatus, Option<MonitorDescriptor>) {
    let has_virtual = monitors.iter().any(|m| m.is_virtual);
    let chosen = if prefer_virtual {
        monitors
            .iter()
            .find(|m| m.is_virtual)
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first())
    } else {
        monitors
            .iter()
            .find(|m| m.is_primary && !m.is_virtual)
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first())
    };

    match chosen {
        Some(m) => {
            let label = if m.adapter_string.trim().is_empty() {
                m.device_name.clone()
            } else {
                m.adapter_string.clone()
            };
            (
                DisplayModeStatus {
                    has_virtual_display: has_virtual,
                    active_monitor_name: label,
                    width: m.width.max(640),
                    height: m.height.max(480),
                    scale: m.scale.clamp(1, 3),
                },
                Some(m.clone()),
            )
        }
        None => (DisplayModeStatus::default(), None),
    }
}

/// Probes connected Windows displays via `EnumDisplayDevicesW` & `EnumDisplaySettingsW`.
pub fn probe_displays(prefer_virtual: bool) -> DisplayModeStatus {
    let monitors = enumerate_monitors();
    select_active_display(&monitors, prefer_virtual).0
}

/// Probes connected Windows displays and returns both the summary status and the selected
/// `MonitorDescriptor` (including `device_name`, exact bounds, and `refresh_hz`).
pub fn probe_displays_detailed(
    prefer_virtual: bool,
) -> (DisplayModeStatus, Option<MonitorDescriptor>) {
    let monitors = enumerate_monitors();
    select_active_display(&monitors, prefer_virtual)
}

/// Selects the primary monitor from a monitor list (preferring a physical primary monitor).
pub fn find_primary_monitor(monitors: &[MonitorDescriptor]) -> Option<MonitorDescriptor> {
    monitors
        .iter()
        .find(|m| m.is_primary && !m.is_virtual)
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())
        .cloned()
}

/// Returns the host's primary monitor descriptor, if any active display is present.
pub fn primary_monitor() -> Option<MonitorDescriptor> {
    let monitors = enumerate_monitors();
    find_primary_monitor(&monitors)
}

/// Returns the primary monitor's work area `(left, top, width, height)` (`rcWork`, excluding the
/// Windows taskbar), falling back to the primary monitor's full bounds if unavailable.
pub fn primary_monitor_work_area() -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    {
        if let Some(work) = windows_impl::primary_monitor_work_area_win32() {
            return Some(work);
        }
    }
    primary_monitor().map(|m| (m.left, m.top, i32::from(m.width), i32::from(m.height)))
}

/// Looks up desktop pixel bounds `(left, top, width, height)` for an exact Win32 device name
/// (e.g. `\\.\DISPLAY2`) inside a monitor list.
pub fn find_monitor_bounds_for_device(
    monitors: &[MonitorDescriptor],
    device_name: &str,
) -> Option<(i32, i32, i32, i32)> {
    let needle = device_name.trim();
    if needle.is_empty() {
        return None;
    }
    monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(needle))
        .map(|m| (m.left, m.top, i32::from(m.width), i32::from(m.height)))
}

/// Returns the desktop bounding rectangle `(left, top, width, height)` for an exact Win32 display
/// device name (e.g. `\\.\DISPLAY2`), or `None` if that monitor is not currently active.
pub fn monitor_bounds_for_device(device_name: &str) -> Option<(i32, i32, i32, i32)> {
    let monitors = enumerate_monitors();
    find_monitor_bounds_for_device(&monitors, device_name)
}

/// Returns the target monitor's desktop bounding rectangle `(left, top, width, height)` in pixels.
pub fn target_monitor_bounds(prefer_virtual: bool) -> (i32, i32, i32, i32) {
    let monitors = enumerate_monitors();
    match select_active_display(&monitors, prefer_virtual).1 {
        Some(m) => (m.left, m.top, i32::from(m.width), i32::from(m.height)),
        None => (0, 0, 1920, 1080),
    }
}

/// Parsed display target requested by a client (`DisplayTargetControl`) or saved in
/// [`crate::session::WorkspaceProfile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayTargetRequest {
    /// Adaptive virtual display (`"virtual"`).
    Virtual,
    /// Host's primary physical display (`"primary"`).
    Primary,
    /// Specific physical monitor identified by Win32 device name (`"physical:<device_name>"`).
    Physical(String),
}

/// Concrete resolution of a requested display target against active host monitors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDisplayTarget {
    pub request: DisplayTargetRequest,
    pub active_display_id: String,
    pub is_virtual: bool,
    pub monitor: Option<MonitorDescriptor>,
}

impl ResolvedDisplayTarget {
    /// Returns desktop pixel bounds `(left, top, width, height)` for the resolved monitor,
    /// defaulting to `(0, 0, 1920, 1080)` when no monitor descriptor is available.
    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        match self.monitor.as_ref() {
            Some(m) => (m.left, m.top, i32::from(m.width), i32::from(m.height)),
            None => (0, 0, 1920, 1080),
        }
    }
}

/// Parses and validates a wire/persisted display target string:
/// - `"virtual"` -> `Some(DisplayTargetRequest::Virtual)`
/// - `"primary"` -> `Some(DisplayTargetRequest::Primary)`
/// - `"physical:<device_name>"` (non-empty `<device_name>` without control chars, `<= 64` bytes)
///   -> `Some(DisplayTargetRequest::Physical(device_name))`
pub fn parse_display_target(raw: &str) -> Option<DisplayTargetRequest> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("virtual") {
        return Some(DisplayTargetRequest::Virtual);
    }
    if trimmed.eq_ignore_ascii_case("primary") {
        return Some(DisplayTargetRequest::Primary);
    }
    if trimmed.len() > 9 && trimmed[..9].eq_ignore_ascii_case("physical:") {
        let dev = trimmed[9..].trim();
        if !dev.is_empty() && dev.len() <= 64 && !dev.chars().any(char::is_control) {
            return Some(DisplayTargetRequest::Physical(dev.to_string()));
        }
    }
    None
}

/// Canonicalizes a display target string into `"virtual"`, `"primary"`, or `"physical:<dev>"`.
/// Returns `None` for empty or unrecognized strings.
pub fn sanitize_display_target(raw: &str) -> Option<String> {
    match parse_display_target(raw)? {
        DisplayTargetRequest::Virtual => Some("virtual".to_string()),
        DisplayTargetRequest::Primary => Some("primary".to_string()),
        DisplayTargetRequest::Physical(dev) => Some(format!("physical:{dev}")),
    }
}

fn find_primary_physical_index(monitors: &[MonitorDescriptor]) -> Option<usize> {
    monitors
        .iter()
        .position(|m| !m.is_virtual && m.is_primary)
        .or_else(|| monitors.iter().position(|m| !m.is_virtual))
}

/// Maps a Win32 monitor `device_name` (if known) to its canonical protocol display ID
/// (`"virtual"`, `"primary"`, or `"physical:<device_name>"`) within `monitors`.
pub fn display_id_for_device(monitors: &[MonitorDescriptor], device_name: Option<&str>) -> String {
    if let Some(dev) = device_name.map(str::trim).filter(|s| !s.is_empty())
        && let Some(idx) = monitors
            .iter()
            .position(|m| m.device_name.eq_ignore_ascii_case(dev))
    {
        if monitors[idx].is_virtual {
            return "virtual".to_string();
        }
        if Some(idx) == find_primary_physical_index(monitors) {
            return "primary".to_string();
        }
        return format!("physical:{}", monitors[idx].device_name.trim());
    }
    "primary".to_string()
}

/// Returns active monitors paired with their canonical protocol `display_id`
/// (`"virtual"`, `"primary"`, or `"physical:<device_name>"`) in the same order advertised by
/// [`build_host_display_list`].
pub fn selectable_monitor_targets(
    monitors: &[MonitorDescriptor],
) -> Vec<(String, MonitorDescriptor)> {
    let mut out = Vec::with_capacity(monitors.len());
    if let Some(vm) = monitors.iter().find(|m| m.is_virtual) {
        let id = if vm.device_name.trim().is_empty() {
            "virtual".to_string()
        } else {
            display_id_for_device(monitors, Some(&vm.device_name))
        };
        out.push((id, vm.clone()));
    }

    let primary_idx = find_primary_physical_index(monitors);
    let mut ordered_physical_indices = Vec::new();
    if let Some(pidx) = primary_idx {
        ordered_physical_indices.push(pidx);
    }
    for (idx, m) in monitors.iter().enumerate() {
        if !m.is_virtual && Some(idx) != primary_idx {
            ordered_physical_indices.push(idx);
        }
    }

    for (ord, &idx) in ordered_physical_indices.iter().enumerate() {
        let m = &monitors[idx];
        let id = if Some(idx) == primary_idx {
            "primary".to_string()
        } else if !m.device_name.trim().is_empty() {
            display_id_for_device(monitors, Some(&m.device_name))
        } else {
            format!("physical:display-{}", ord + 1)
        };
        out.push((id, m.clone()));
    }
    out
}

fn base_physical_label(m: &MonitorDescriptor, is_primary: bool, ord: usize) -> String {
    let adapter = m.adapter_string.trim();
    if !adapter.is_empty() {
        return adapter.to_string();
    }
    let dev = m.device_name.trim();
    if !dev.is_empty() {
        return dev.trim_start_matches(r"\\.\").to_string();
    }
    if is_primary {
        "Primary Display".to_string()
    } else {
        format!("Display {ord}")
    }
}

/// Builds the protocol `Vec<HostDisplayInfo>` list advertised in `ControlMessage::HostDisplaysUpdate`.
pub fn build_host_display_list(
    monitors: &[MonitorDescriptor],
    virtual_supported: bool,
) -> Vec<HostDisplayInfo> {
    build_host_display_list_with_virtual_hint(monitors, virtual_supported, None)
}

/// Builds `Vec<HostDisplayInfo>` with an optional `(width, height, scale)` geometry hint for
/// `"virtual"` when no virtual display is currently attached (e.g. while viewing `"primary"`).
pub fn build_host_display_list_with_virtual_hint(
    monitors: &[MonitorDescriptor],
    virtual_supported: bool,
    virtual_hint: Option<(u16, u16, u8)>,
) -> Vec<HostDisplayInfo> {
    let active_virtual = monitors.iter().find(|m| m.is_virtual);
    let mut out = Vec::new();

    if virtual_supported || active_virtual.is_some() {
        let (vw, vh, vs) = match active_virtual {
            Some(vm) => (vm.width.max(360), vm.height.max(360), vm.scale.clamp(1, 3)),
            None => match virtual_hint {
                Some((w, h, s)) if w > 0 && h > 0 => (w.max(360), h.max(360), s.clamp(1, 3)),
                _ => (1920, 1080, 1),
            },
        };
        out.push(HostDisplayInfo {
            id: "virtual".to_string(),
            name: "虚拟副屏".to_string(),
            width: vw,
            height: vh,
            scale: vs,
            is_primary: false,
            is_virtual: true,
        });
    }

    let primary_idx = find_primary_physical_index(monitors);
    let mut ordered_physical_indices = Vec::new();
    if let Some(pidx) = primary_idx {
        ordered_physical_indices.push(pidx);
    }
    for (idx, m) in monitors.iter().enumerate() {
        if !m.is_virtual && Some(idx) != primary_idx {
            ordered_physical_indices.push(idx);
        }
    }

    let base_labels: Vec<String> = ordered_physical_indices
        .iter()
        .enumerate()
        .map(|(ord, &idx)| base_physical_label(&monitors[idx], Some(idx) == primary_idx, ord + 1))
        .collect();

    for (ord, &idx) in ordered_physical_indices.iter().enumerate() {
        let m = &monitors[idx];
        let is_primary = Some(idx) == primary_idx;
        let base = &base_labels[ord];
        let duplicate_label = base_labels
            .iter()
            .filter(|other| other.eq_ignore_ascii_case(base))
            .count()
            > 1;
        let name = if duplicate_label {
            let short_dev = m.device_name.trim().trim_start_matches(r"\\.\");
            if !short_dev.is_empty() {
                format!("{base} ({short_dev})")
            } else {
                format!("{base} (#{})", ord + 1)
            }
        } else {
            base.clone()
        };
        let id = if is_primary {
            "primary".to_string()
        } else {
            let dev = m.device_name.trim();
            if dev.is_empty() {
                format!("physical:display-{}", ord + 1)
            } else {
                format!("physical:{dev}")
            }
        };
        out.push(HostDisplayInfo {
            id,
            name,
            width: m.width.max(360),
            height: m.height.max(360),
            scale: m.scale.clamp(1, 3),
            is_primary,
            is_virtual: false,
        });
    }

    if out.is_empty() {
        out.push(HostDisplayInfo {
            id: "primary".to_string(),
            name: "Primary Display".to_string(),
            width: 1920,
            height: 1080,
            scale: 1,
            is_primary: true,
            is_virtual: false,
        });
    }

    out
}

/// Resolves a requested display target (`"virtual"`, `"primary"`, or `"physical:<device_name>"`)
/// against `monitors` without mutating any display settings.
///
/// If a requested secondary `"physical:<device_name>"` monitor is no longer connected, falls back
/// gracefully to the host's primary physical monitor (`"primary"`).
pub fn resolve_display_target(
    target: &str,
    monitors: &[MonitorDescriptor],
) -> ResolvedDisplayTarget {
    let request = parse_display_target(target).unwrap_or(DisplayTargetRequest::Virtual);
    let primary_idx = find_primary_physical_index(monitors);

    match &request {
        DisplayTargetRequest::Virtual => {
            let vm = monitors.iter().find(|m| m.is_virtual).cloned();
            ResolvedDisplayTarget {
                request,
                active_display_id: "virtual".to_string(),
                is_virtual: true,
                monitor: vm,
            }
        }
        DisplayTargetRequest::Primary => {
            if let Some(idx) = primary_idx {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: "primary".to_string(),
                    is_virtual: false,
                    monitor: Some(monitors[idx].clone()),
                }
            } else if let Some(first) = monitors.first() {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: if first.is_virtual {
                        "virtual".to_string()
                    } else {
                        "primary".to_string()
                    },
                    is_virtual: first.is_virtual,
                    monitor: Some(first.clone()),
                }
            } else {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: "primary".to_string(),
                    is_virtual: false,
                    monitor: None,
                }
            }
        }
        DisplayTargetRequest::Physical(dev) => {
            if let Some(idx) = monitors
                .iter()
                .position(|m| !m.is_virtual && m.device_name.eq_ignore_ascii_case(dev))
            {
                let m = &monitors[idx];
                let id = if Some(idx) == primary_idx {
                    "primary".to_string()
                } else {
                    format!("physical:{}", m.device_name.trim())
                };
                ResolvedDisplayTarget {
                    request,
                    active_display_id: id,
                    is_virtual: false,
                    monitor: Some(m.clone()),
                }
            } else if let Some(idx) = primary_idx {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: "primary".to_string(),
                    is_virtual: false,
                    monitor: Some(monitors[idx].clone()),
                }
            } else if let Some(first) = monitors.first() {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: if first.is_virtual {
                        "virtual".to_string()
                    } else {
                        "primary".to_string()
                    },
                    is_virtual: first.is_virtual,
                    monitor: Some(first.clone()),
                }
            } else {
                ResolvedDisplayTarget {
                    request,
                    active_display_id: "primary".to_string(),
                    is_virtual: false,
                    monitor: None,
                }
            }
        }
    }
}

/// Validates and resolves live OS monitor geometry from `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`
/// and/or `EnumDisplayMonitors`/`GetMonitorInfoW` bounds.
///
/// Enforces end-state truth:
/// - Rejects half-detached or unready `0x0` (`< 360px`) virtual display adapters instead of
///   clamping `0` up to `360` or fabricating `(0, 0, 1920, 1080)` overlapping the primary monitor.
/// - Falls back to live `hmonitor_rect` when `ENUM_CURRENT_SETTINGS` transiently lags behind
///   `EnumDisplayMonitors` during an IddCx topology transition.
/// - Only falls back to `(0, 0, 1920, 1080, 60)` for an active primary physical display when both
///   OS geometry queries transiently fail (e.g. Session 0 / disconnected RDP probe).
pub fn resolve_enumerated_monitor_geometry(
    devmode_geometry: Option<(i32, i32, u32, u32, u32)>,
    hmonitor_rect: Option<(i32, i32, i32, i32)>,
    is_virtual: bool,
    is_primary: bool,
) -> Option<(i32, i32, u16, u16, u16)> {
    if let Some((x, y, raw_w, raw_h, raw_hz)) = devmode_geometry
        && raw_w >= 360
        && raw_h >= 360
    {
        let w = raw_w.min(u32::from(u16::MAX)) as u16;
        let h = raw_h.min(u32::from(u16::MAX)) as u16;
        let hz = if (24..=480).contains(&raw_hz) {
            raw_hz as u16
        } else {
            60
        };
        return Some((x, y, w, h, hz));
    }

    if let Some((left, top, right, bottom)) = hmonitor_rect {
        let raw_w = right.saturating_sub(left);
        let raw_h = bottom.saturating_sub(top);
        if raw_w >= 360 && raw_h >= 360 {
            let w = raw_w.min(i32::from(u16::MAX)) as u16;
            let h = raw_h.min(i32::from(u16::MAX)) as u16;
            return Some((left, top, w, h, 60));
        }
    }

    if !is_virtual && is_primary {
        Some((0, 0, 1920, 1080, 60))
    } else {
        None
    }
}

/// Enumerates active displays on Windows; returns an empty list on non-Windows hosts.
pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
    #[cfg(windows)]
    {
        windows_impl::enumerate_monitors_win32()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Returns `true` when the current Windows process is running inside a Remote Desktop (RDP) session.
///
/// Uses Win32 `GetSystemMetrics(SM_REMOTESESSION)` (100% read-only). Always returns `false` on
/// non-Windows platforms.
pub fn is_rdp_session() -> bool {
    #[cfg(windows)]
    {
        windows_impl::is_rdp_session_win32()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns `true` when `device_name` is attached to the live Windows desktop monitor table with a
/// valid `HMONITOR` and non-zero bounds (`>= 360x360`) so WGC/DXGI capture can bind immediately.
pub fn is_monitor_capture_ready(device_name: &str) -> bool {
    let needle = device_name.trim();
    if needle.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        windows_impl::monitor_is_capture_ready_win32(needle)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Returns the Win32 `HMONITOR` for the currently selected capture monitor.
#[cfg(windows)]
pub fn target_hmonitor(prefer_virtual: bool) -> Option<windows::Win32::Graphics::Gdi::HMONITOR> {
    windows_impl::target_hmonitor_win32(prefer_virtual)
}

/// Returns the exact Win32 `HMONITOR` matching `device_name` (e.g. `\\.\DISPLAY2`).
#[cfg(windows)]
pub fn target_hmonitor_for_device(
    device_name: &str,
) -> Option<windows::Win32::Graphics::Gdi::HMONITOR> {
    windows_impl::target_hmonitor_for_device_win32(device_name)
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        MonitorDescriptor, dpi_percent_to_scale, dpi_to_scale, is_virtual_display_adapter,
        resolve_enumerated_monitor_geometry, select_active_display,
    };
    use std::collections::HashMap;
    use windows::Win32::Foundation::{LPARAM, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW,
        ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW,
        GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
        MONITORINFOEXW, MonitorFromPoint,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_core::{BOOL, PCWSTR};

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn query_scale_for_hmonitor(hmon: Option<HMONITOR>, device_name: &str) -> u8 {
        if let Some(hm) = hmon {
            let mut dpi_x: u32 = 0;
            let mut dpi_y: u32 = 0;
            if unsafe { GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
                && dpi_x >= 48
            {
                return dpi_to_scale(dpi_x);
            }
        }
        if let Some(pct) = super::vdd::query_monitor_dpi_percent(device_name) {
            return dpi_percent_to_scale(pct);
        }
        1
    }

    fn collect_hmonitors_by_device() -> HashMap<String, (HMONITOR, RECT)> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let map = unsafe { &mut *(lparam.0 as *mut HashMap<String, (HMONITOR, RECT)>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let dev = utf16_z_to_string(&info.szDevice);
                if !dev.is_empty() {
                    map.insert(dev.to_ascii_lowercase(), (hmon, info.monitorInfo.rcMonitor));
                }
            }
            BOOL(1)
        }

        let mut map = HashMap::new();
        let ptr = (&raw mut map) as isize;
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(ptr)) };
        map
    }

    fn fallback_enum_display_monitors() -> Vec<MonitorDescriptor> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let out = unsafe { &mut *(lparam.0 as *mut Vec<MonitorDescriptor>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let r = info.monitorInfo.rcMonitor;
                let w = (r.right - r.left).clamp(640, i32::from(u16::MAX)) as u16;
                let h = (r.bottom - r.top).clamp(480, i32::from(u16::MAX)) as u16;
                let dev_name = utf16_z_to_string(&info.szDevice);
                let is_primary = (info.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY
                let is_virtual = is_virtual_display_adapter(&dev_name, "");
                let scale = query_scale_for_hmonitor(Some(hmon), &dev_name);
                out.push(MonitorDescriptor {
                    device_name: dev_name.clone(),
                    adapter_string: if dev_name.is_empty() {
                        "Primary Display".to_string()
                    } else {
                        dev_name
                    },
                    is_primary,
                    is_virtual,
                    left: r.left,
                    top: r.top,
                    width: w,
                    height: h,
                    scale,
                    refresh_hz: 60,
                });
            }
            BOOL(1)
        }

        let mut out = Vec::new();
        let ptr = (&raw mut out) as isize;
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(ptr)) };
        out
    }

    pub fn enumerate_monitors_win32() -> Vec<MonitorDescriptor> {
        let hmonitors = collect_hmonitors_by_device();
        let mut out = Vec::new();
        let mut idx: u32 = 0;

        loop {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0).as_bool() };
            if !ok {
                break;
            }
            idx += 1;

            if (dd.StateFlags.0 & DISPLAY_DEVICE_ACTIVE.0) == 0 {
                continue;
            }

            let device_name = utf16_z_to_string(&dd.DeviceName);
            let adapter_string = utf16_z_to_string(&dd.DeviceString);
            let device_id = utf16_z_to_string(&dd.DeviceID);
            let is_primary = (dd.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0) != 0;

            // Also inspect the attached monitor string (second-level EnumDisplayDevicesW)
            // because some IddCx drivers advertise "Virtual Display" on the monitor node.
            let mut monitor_string = String::new();
            let mut monitor_id = String::new();
            let mut mon_dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if unsafe {
                EnumDisplayDevicesW(PCWSTR::from_raw(dd.DeviceName.as_ptr()), 0, &mut mon_dd, 0)
                    .as_bool()
            } {
                monitor_string = utf16_z_to_string(&mon_dd.DeviceString);
                monitor_id = utf16_z_to_string(&mon_dd.DeviceID);
            }

            let is_virtual = is_virtual_display_adapter(&adapter_string, &device_id)
                || is_virtual_display_adapter(&monitor_string, &monitor_id);

            let hmon_entry = hmonitors.get(&device_name.to_ascii_lowercase()).copied();
            let hmon_opt = hmon_entry.map(|(hm, _)| hm);
            let hmon_rect = hmon_entry.map(|(_, r)| (r.left, r.top, r.right, r.bottom));
            let scale = query_scale_for_hmonitor(hmon_opt, &device_name);

            let mut devmode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let devmode_geom = if unsafe {
                EnumDisplaySettingsW(
                    PCWSTR::from_raw(dd.DeviceName.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut devmode,
                )
                .as_bool()
            } {
                let pos = unsafe { devmode.Anonymous1.Anonymous2.dmPosition };
                Some((
                    pos.x,
                    pos.y,
                    devmode.dmPelsWidth,
                    devmode.dmPelsHeight,
                    devmode.dmDisplayFrequency,
                ))
            } else {
                None
            };
            let Some((left, top, width, height, refresh_hz)) = resolve_enumerated_monitor_geometry(
                devmode_geom,
                hmon_rect,
                is_virtual,
                is_primary,
            ) else {
                continue;
            };

            let display_label = if !monitor_string.trim().is_empty()
                && !monitor_string.eq_ignore_ascii_case("Generic PnP Monitor")
            {
                monitor_string
            } else {
                adapter_string
            };

            out.push(MonitorDescriptor {
                device_name,
                adapter_string: display_label,
                is_primary,
                is_virtual,
                left,
                top,
                width,
                height,
                scale,
                refresh_hz,
            });
        }

        if out.is_empty() {
            return fallback_enum_display_monitors();
        }
        out
    }

    pub fn target_hmonitor_for_device_win32(device_name: &str) -> Option<HMONITOR> {
        let needle = device_name.trim();
        if needle.is_empty() {
            return None;
        }

        struct SearchCtx<'a> {
            needle: &'a str,
            found: Option<HMONITOR>,
        }

        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx<'_>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let dev_name = utf16_z_to_string(&info.szDevice);
                if dev_name.eq_ignore_ascii_case(ctx.needle) {
                    ctx.found = Some(hmon);
                    return BOOL(0); // Stop enumeration once matched.
                }
            }
            BOOL(1)
        }

        let mut ctx = SearchCtx {
            needle,
            found: None,
        };
        let ptr = (&raw mut ctx) as isize;
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(ptr)) };
        ctx.found
    }

    pub fn monitor_is_capture_ready_win32(device_name: &str) -> bool {
        let Some(hmon) = target_hmonitor_for_device_win32(device_name) else {
            return false;
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() } {
            return false;
        }
        let r = info.monitorInfo.rcMonitor;
        r.right.saturating_sub(r.left) >= 360 && r.bottom.saturating_sub(r.top) >= 360
    }

    pub fn is_rdp_session_win32() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
        unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
    }

    pub fn target_hmonitor_win32(prefer_virtual: bool) -> Option<HMONITOR> {
        let monitors = enumerate_monitors_win32();
        if let Some(chosen) = select_active_display(&monitors, prefer_virtual).1 {
            if let Some(exact) = target_hmonitor_for_device_win32(&chosen.device_name) {
                return Some(exact);
            }
            let center = POINT {
                x: chosen.left + i32::from(chosen.width) / 2,
                y: chosen.top + i32::from(chosen.height) / 2,
            };
            let hm = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
            if !hm.is_invalid() {
                return Some(hm);
            }
        }
        let fallback = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        (!fallback.is_invalid()).then_some(fallback)
    }

    pub fn primary_monitor_work_area_win32() -> Option<(i32, i32, i32, i32)> {
        let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        if hmon.is_invalid() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() } {
            return None;
        }
        let r = info.monitorInfo.rcWork;
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w > 0 && h > 0 {
            Some((r.left, r.top, w, h))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_virtual_display_drivers() {
        assert!(is_virtual_display_adapter(
            "SudoMaker Virtual Display Adapter",
            "ROOT\\MttVDD"
        ));
        assert!(is_virtual_display_adapter(
            "Parsec Virtual Display Adapter",
            "ROOT\\DISPLAY\\0001"
        ));
        assert!(is_virtual_display_adapter(
            "Indirect Display Device",
            "IddSampleDriver"
        ));
        assert!(is_virtual_display_adapter(
            "OrayIddDriver Device",
            "ROOT\\DISPLAY\\0000"
        ));
        assert!(!is_virtual_display_adapter(
            "NVIDIA GeForce RTX 4080",
            "PCI\\VEN_10DE"
        ));
    }

    #[test]
    fn dual_mode_prefers_virtual_and_falls_back_to_physical() {
        let physical = MonitorDescriptor {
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
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 120,
        };

        let (status_v, chosen_v) =
            select_active_display(&[physical.clone(), virtual_disp.clone()], true);
        assert!(status_v.has_virtual_display);
        assert_eq!(status_v.active_monitor_name, "SudoMaker Virtual Display");
        assert_eq!(status_v.width, 1920);
        let chosen_v = chosen_v.unwrap();
        assert_eq!(chosen_v.device_name, r"\\.\DISPLAY2");
        assert_eq!(chosen_v.refresh_hz, 120);

        let (status_p, _) = select_active_display(&[physical], true);
        assert!(!status_p.has_virtual_display);
        assert_eq!(status_p.active_monitor_name, "Dell U2723QE");
        assert_eq!(status_p.width, 3840);
    }

    #[test]
    fn finds_primary_and_device_bounds_case_insensitively() {
        let primary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "Primary LCD".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 2560,
            height: 1440,
            scale: 1,
            refresh_hz: 144,
        };
        let virtual_disp = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 2560,
            top: 1440,
            width: 1260,
            height: 2800,
            scale: 2,
            refresh_hz: 120,
        };
        let list = [virtual_disp.clone(), primary.clone()];

        let found_primary = find_primary_monitor(&list).unwrap();
        assert_eq!(found_primary.device_name, r"\\.\DISPLAY1");
        assert_eq!(found_primary.refresh_hz, 144);

        assert_eq!(
            find_monitor_bounds_for_device(&list, r"\\.\display2"),
            Some((2560, 1440, 1260, 2800))
        );
        assert_eq!(find_monitor_bounds_for_device(&list, r"\\.\DISPLAY9"), None);
        assert_eq!(find_monitor_bounds_for_device(&list, "   "), None);
    }

    #[test]
    fn converts_effective_dpi_and_ccd_percent_to_scale() {
        assert_eq!(dpi_to_scale(0), 1);
        assert_eq!(dpi_to_scale(96), 1);
        assert_eq!(dpi_to_scale(120), 1);
        assert_eq!(dpi_to_scale(144), 2);
        assert_eq!(dpi_to_scale(192), 2);
        assert_eq!(dpi_to_scale(240), 3);
        assert_eq!(dpi_to_scale(288), 3);
        assert_eq!(dpi_to_scale(384), 3);

        assert_eq!(dpi_percent_to_scale(100), 1);
        assert_eq!(dpi_percent_to_scale(125), 1);
        assert_eq!(dpi_percent_to_scale(150), 2);
        assert_eq!(dpi_percent_to_scale(200), 2);
        assert_eq!(dpi_percent_to_scale(250), 3);
        assert_eq!(dpi_percent_to_scale(300), 3);
    }

    #[test]
    fn sanitizes_and_parses_display_targets() {
        assert_eq!(
            sanitize_display_target("  VIRTUAL "),
            Some("virtual".to_string())
        );
        assert_eq!(
            sanitize_display_target("Primary"),
            Some("primary".to_string())
        );
        assert_eq!(
            sanitize_display_target(r" PHYSICAL:\\.\DISPLAY3 "),
            Some(r"physical:\\.\DISPLAY3".to_string())
        );
        assert_eq!(sanitize_display_target(""), None);
        assert_eq!(sanitize_display_target("physical:   "), None);
        assert_eq!(sanitize_display_target("physical:bad\nname"), None);
        assert_eq!(sanitize_display_target("mirror"), None);
    }

    #[test]
    fn builds_host_display_list_and_resolves_targets_across_multi_monitor_layouts() {
        let secondary_left = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "NVIDIA GeForce RTX 4080".into(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let primary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "NVIDIA GeForce RTX 4080".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 3840,
            height: 2160,
            scale: 2,
            refresh_hz: 144,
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
        let monitors = [
            secondary_left.clone(),
            virtual_disp.clone(),
            primary.clone(),
        ];

        let list = build_host_display_list(&monitors, true);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, "virtual");
        assert!(list[0].is_virtual && !list[0].is_primary);
        assert_eq!(
            (list[0].width, list[0].height, list[0].scale),
            (2560, 1600, 2)
        );

        assert_eq!(list[1].id, "primary");
        assert!(list[1].is_primary && !list[1].is_virtual);
        assert_eq!(list[1].name, "NVIDIA GeForce RTX 4080 (DISPLAY1)");
        assert_eq!(
            (list[1].width, list[1].height, list[1].scale),
            (3840, 2160, 2)
        );

        assert_eq!(list[2].id, r"physical:\\.\DISPLAY3");
        assert!(!list[2].is_primary && !list[2].is_virtual);
        assert_eq!(list[2].name, "NVIDIA GeForce RTX 4080 (DISPLAY3)");
        assert_eq!(
            (list[2].width, list[2].height, list[2].scale),
            (1920, 1080, 1)
        );

        // Even when VDD is torn down (only physical monitors active), `virtual_supported == true`
        // keeps `"virtual"` selectable with the hint geometry.
        let physical_only = [primary.clone(), secondary_left.clone()];
        let list_no_active_vdd =
            build_host_display_list_with_virtual_hint(&physical_only, true, Some((2800, 1752, 2)));
        assert_eq!(list_no_active_vdd.len(), 3);
        assert_eq!(list_no_active_vdd[0].id, "virtual");
        assert_eq!(
            (
                list_no_active_vdd[0].width,
                list_no_active_vdd[0].height,
                list_no_active_vdd[0].scale
            ),
            (2800, 1752, 2)
        );

        // When no VDD driver is installed (`virtual_supported == false`), `"virtual"` is omitted.
        let list_physical_host = build_host_display_list(&physical_only, false);
        assert_eq!(list_physical_host.len(), 2);
        assert_eq!(list_physical_host[0].id, "primary");
        assert_eq!(list_physical_host[1].id, r"physical:\\.\DISPLAY3");

        // Target resolution across virtual, primary, secondary physical, and disconnected fallback:
        let res_virt = resolve_display_target("virtual", &monitors);
        assert!(res_virt.is_virtual);
        assert_eq!(res_virt.active_display_id, "virtual");
        assert_eq!(res_virt.bounds(), (3840, 2160, 2560, 1600));

        let res_prim = resolve_display_target("primary", &monitors);
        assert!(!res_prim.is_virtual);
        assert_eq!(res_prim.active_display_id, "primary");
        assert_eq!(res_prim.bounds(), (0, 0, 3840, 2160));

        let res_sec = resolve_display_target(r"physical:\\.\display3", &monitors);
        assert!(!res_sec.is_virtual);
        assert_eq!(res_sec.active_display_id, r"physical:\\.\DISPLAY3");
        assert_eq!(res_sec.bounds(), (-1920, 0, 1920, 1080));

        // Targeting primary by `physical:\\.\DISPLAY1` canonicalizes cleanly to `"primary"`.
        let res_prim_by_dev = resolve_display_target(r"physical:\\.\DISPLAY1", &monitors);
        assert!(!res_prim_by_dev.is_virtual);
        assert_eq!(res_prim_by_dev.active_display_id, "primary");
        assert_eq!(res_prim_by_dev.bounds(), (0, 0, 3840, 2160));

        // Targeting an unplugged physical monitor falls back cleanly to `"primary"`.
        let res_missing = resolve_display_target(r"physical:\\.\DISPLAY9", &monitors);
        assert!(!res_missing.is_virtual);
        assert_eq!(res_missing.active_display_id, "primary");
        assert_eq!(res_missing.bounds(), (0, 0, 3840, 2160));
    }

    #[test]
    fn enumerated_monitor_geometry_rejects_unready_zero_virtual_adapters() {
        // Live valid virtual display passes through with exact bounds & normalized Hz.
        assert_eq!(
            resolve_enumerated_monitor_geometry(
                Some((3840, 0, 2560, 1600, 120)),
                Some((3840, 0, 6400, 1600)),
                true,
                false,
            ),
            Some((3840, 0, 2560, 1600, 120))
        );
        // Half-detached 0x0 virtual adapter with no HMONITOR MUST be rejected (not clamped to 360x360!).
        assert_eq!(
            resolve_enumerated_monitor_geometry(Some((0, 0, 0, 0, 0)), None, true, false),
            None
        );
        // Failed ENUM_CURRENT_SETTINGS on a virtual adapter without HMONITOR MUST NOT fabricate (0,0,1920,1080)!
        assert_eq!(
            resolve_enumerated_monitor_geometry(None, None, true, false),
            None
        );
        // If ENUM_CURRENT_SETTINGS transiently lags while live HMONITOR already has valid bounds, use HMONITOR bounds.
        assert_eq!(
            resolve_enumerated_monitor_geometry(None, Some((2560, 0, 4480, 1080)), true, false),
            Some((2560, 0, 1920, 1080, 60))
        );
        // Primary physical fallback remains safe in Session 0 / RDP probes when both queries fail.
        assert_eq!(
            resolve_enumerated_monitor_geometry(None, None, false, true),
            Some((0, 0, 1920, 1080, 60))
        );
        // Unready secondary physical 0x0 adapter without HMONITOR is skipped cleanly.
        assert_eq!(
            resolve_enumerated_monitor_geometry(Some((0, 0, 0, 0, 0)), None, false, false),
            None
        );
    }
}
