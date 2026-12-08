//! Graceful Dual-Mode Virtual Display probing & monitor selection for Windows 10/11.
//!
//! Probes installed IddCx indirect/virtual display adapters (e.g. SudoMaker Virtual Display Driver,
//! Parsec VDD, Indirect Display Driver) via `EnumDisplayDevicesW`, preferring a virtual monitor
//! when available and falling back seamlessly to the active physical monitor otherwise.

use serde::{Deserialize, Serialize};

/// Dynamic Windows Virtual Display Driver (IddCx) lifecycle and mode controller.
#[path = "vdd.rs"]
pub mod vdd;

/// Guided install URL surfaced in Settings UI when no IddCx virtual display driver is installed.
pub const VIRTUAL_DISPLAY_GUIDE_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver";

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
        "parsec virtual",
        "parsec vdd",
        "parsecvdd",
        "indirect display",
        "iddsampledriver",
        "iddcx",
        "usb mobile monitor",
        "spacedesk",
        "amyuni",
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
        select_active_display,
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

    fn collect_hmonitors_by_device() -> HashMap<String, HMONITOR> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let map = unsafe { &mut *(lparam.0 as *mut HashMap<String, HMONITOR>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let dev = utf16_z_to_string(&info.szDevice);
                if !dev.is_empty() {
                    map.insert(dev.to_ascii_lowercase(), hmon);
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

            let hmon_opt = hmonitors.get(&device_name.to_ascii_lowercase()).copied();
            let scale = query_scale_for_hmonitor(hmon_opt, &device_name);

            let mut devmode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let (left, top, width, height, refresh_hz) = if unsafe {
                EnumDisplaySettingsW(
                    PCWSTR::from_raw(dd.DeviceName.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut devmode,
                )
                .as_bool()
            } {
                let pos = unsafe { devmode.Anonymous1.Anonymous2.dmPosition };
                let w = devmode.dmPelsWidth.clamp(360, u32::from(u16::MAX)) as u16;
                let h = devmode.dmPelsHeight.clamp(360, u32::from(u16::MAX)) as u16;
                let hz = if (24..=480).contains(&devmode.dmDisplayFrequency) {
                    devmode.dmDisplayFrequency as u16
                } else {
                    60
                };
                (pos.x, pos.y, w, h, hz)
            } else {
                (0, 0, 1920, 1080, 60)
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
}
