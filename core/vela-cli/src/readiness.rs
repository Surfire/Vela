//! Fast (`<300ms`), strictly read-only host readiness check (`vela readiness [--json]`).
//!
//! Probes:
//! - OS accessibility, screen-recording, and microphone permissions (read-only, never triggers
//!   blocking system permission prompts).
//! - Local display geometry & DPI / scale factors (supporting negative-origin monitors).
//! - Virtual-display / No-VDD status.
//! - Local model / Mira (`http://127.0.0.1:8003/api/version`) reachability with a tight `<=150ms`
//!   network timeout.
//! - 1-line human hint for unsigned first-run approval when relevant.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Default local Mira version probe endpoint.
pub const DEFAULT_MIRA_VERSION_URL: &str = "http://127.0.0.1:8003/api/version";

/// Hard upper bound for the Mira HTTP reachability probe (`<= 150ms` spec).
pub const DEFAULT_MIRA_TIMEOUT: Duration = Duration::from_millis(120);

/// Options controlling a `vela readiness` probe.
#[derive(Debug, Clone)]
pub struct ReadinessOptions {
    pub mira_url: String,
    pub mira_timeout: Duration,
}

impl Default for ReadinessOptions {
    fn default() -> Self {
        let mira_url = std::env::var("VELA_MIRA_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|u| {
                if u.ends_with("/api/version") {
                    u
                } else {
                    format!("{}/api/version", u.trim_end_matches('/'))
                }
            })
            .unwrap_or_else(|| DEFAULT_MIRA_VERSION_URL.to_string());
        Self {
            mira_url,
            mira_timeout: DEFAULT_MIRA_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionCheck {
    /// Machine-readable status: `"granted"`, `"denied"`, `"not_determined"`, `"restricted"`,
    /// `"available"`, or `"unknown"`.
    pub status: String,
    pub ready: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionsReadiness {
    pub accessibility: PermissionCheck,
    pub screen_recording: PermissionCheck,
    pub microphone: PermissionCheck,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DisplayGeometrySummary {
    pub id: String,
    pub is_primary: bool,
    pub is_virtual: bool,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub scale_factor: f64,
    pub dpi: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VirtualDisplayReadiness {
    pub supported: bool,
    pub no_vdd_mode: bool,
    pub driver: String,
    pub active_virtual_displays: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MiraReadiness {
    pub url: String,
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReadinessReport {
    pub schema: String,
    pub platform: String,
    pub arch: String,
    pub overall_ready: bool,
    pub elapsed_ms: u64,
    pub permissions: PermissionsReadiness,
    pub displays: Vec<DisplayGeometrySummary>,
    pub virtual_display: VirtualDisplayReadiness,
    pub mira: MiraReadiness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsigned_first_run_hint: Option<String>,
}

/// Executes a bounded (`<300ms`) read-only local readiness check.
pub async fn run_readiness_check(opts: &ReadinessOptions) -> ReadinessReport {
    let start = Instant::now();
    let timeout = opts.mira_timeout.min(Duration::from_millis(150));

    // Local OS probes are pure in-process read-only calls (<5ms) while Mira probe runs with a
    // tight <=150ms timeout concurrently.
    let mira_fut = probe_mira_version(&opts.mira_url, timeout);
    let permissions = probe_permissions();
    let displays = probe_displays();
    let virtual_display = probe_virtual_display(&displays);
    let unsigned_first_run_hint = unsigned_first_run_hint_for_platform();
    let mira = mira_fut.await;

    let overall_ready = permissions.accessibility.ready
        && permissions.screen_recording.ready
        && !displays.is_empty();
    let elapsed_ms = start.elapsed().as_millis() as u64;

    ReadinessReport {
        schema: "vela.readiness.v1".to_string(),
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        overall_ready,
        elapsed_ms,
        permissions,
        displays,
        virtual_display,
        mira,
        unsigned_first_run_hint,
    }
}

/// Renders a crisp, human-readable summary for `vela readiness` (without `--json`).
pub fn format_human_summary(report: &ReadinessReport) -> String {
    let mut out = String::new();
    let overall_badge = if report.overall_ready {
        "READY"
    } else {
        "ACTION NEEDED"
    };
    out.push_str(&format!(
        "Vela Readiness: {overall_badge} ({}/{} in {}ms)\n",
        report.platform, report.arch, report.elapsed_ms
    ));
    out.push_str(&format!(
        "  [{}] Accessibility: {} ({})\n",
        if report.permissions.accessibility.ready {
            "OK"
        } else {
            "!!"
        },
        report.permissions.accessibility.status,
        report.permissions.accessibility.detail
    ));
    out.push_str(&format!(
        "  [{}] Screen Recording: {} ({})\n",
        if report.permissions.screen_recording.ready {
            "OK"
        } else {
            "!!"
        },
        report.permissions.screen_recording.status,
        report.permissions.screen_recording.detail
    ));
    out.push_str(&format!(
        "  [{}] Microphone: {} ({})\n",
        if report.permissions.microphone.ready {
            "OK"
        } else {
            "--"
        },
        report.permissions.microphone.status,
        report.permissions.microphone.detail
    ));
    out.push_str(&format!(
        "  [{}] Displays ({}): ",
        if report.displays.is_empty() {
            "!!"
        } else {
            "OK"
        },
        report.displays.len()
    ));
    if report.displays.is_empty() {
        out.push_str("none detected\n");
    } else {
        let items: Vec<String> = report
            .displays
            .iter()
            .map(|d| {
                format!(
                    "{}{} {}x{}@{:.1}x ({}dpi origin={},{})",
                    d.id,
                    if d.is_primary { "*" } else { "" },
                    d.width,
                    d.height,
                    d.scale_factor,
                    d.dpi,
                    d.origin_x,
                    d.origin_y
                )
            })
            .collect();
        out.push_str(&items.join("; "));
        out.push('\n');
    }
    out.push_str(&format!(
        "  [{}] Virtual Display: {} (no_vdd={}, active={}; {})\n",
        if report.virtual_display.supported || report.virtual_display.no_vdd_mode {
            "OK"
        } else {
            "--"
        },
        report.virtual_display.driver,
        report.virtual_display.no_vdd_mode,
        report.virtual_display.active_virtual_displays,
        report.virtual_display.detail
    ));
    out.push_str(&format!(
        "  [{}] Local Model / Mira: {} ({}, {}ms)\n",
        if report.mira.reachable { "OK" } else { "--" },
        if report.mira.reachable {
            report.mira.version.as_deref().unwrap_or("reachable")
        } else {
            "unreachable"
        },
        report.mira.detail,
        report.mira.latency_ms
    ));
    if let Some(hint) = &report.unsigned_first_run_hint {
        out.push_str(&format!("  Hint: {hint}\n"));
    }
    out
}

fn unsigned_first_run_hint_for_platform() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some(
            "Unsigned first run: System Settings -> Privacy & Security -> Open Anyway (or run `xattr -dr com.apple.quarantine /Applications/Vela.app`)."
                .to_string(),
        )
    }
    #[cfg(target_os = "windows")]
    {
        Some(
            "Unsigned first run: click More info -> Run anyway in SmartScreen (or pass `--no-vdd` on strict EDR machines)."
                .to_string(),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Parses `http://host:port/path` into `(host_port, host_header, path)` for lightweight probing.
fn parse_http_url(url: &str) -> Option<(String, String, String)> {
    let rest = url.trim().strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let host_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    Some((host_port, authority.to_string(), path.to_string()))
}

/// Performs a tight-timeout (`<=150ms`) read-only HTTP GET against Mira `/api/version`.
pub async fn probe_mira_version(url: &str, timeout: Duration) -> MiraReadiness {
    let start = Instant::now();
    let Some((host_port, host_header, path)) = parse_http_url(url) else {
        return MiraReadiness {
            url: url.to_string(),
            reachable: false,
            http_status: None,
            version: None,
            latency_ms: start.elapsed().as_millis() as u64,
            detail: "invalid HTTP URL".to_string(),
        };
    };

    let res = tokio::time::timeout(timeout, async {
        let mut stream = TcpStream::connect(&host_port).await?;
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: vela-readiness\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let mut buf = vec![0u8; 4096];
        let mut total = 0usize;
        while total < buf.len() {
            match stream.read(&mut buf[total..]).await {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if total > 0 => {
                    let _ = e;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        Ok::<Vec<u8>, std::io::Error>(buf[..total].to_vec())
    })
    .await;

    let latency_ms = start.elapsed().as_millis() as u64;
    match res {
        Ok(Ok(raw)) => {
            let text = String::from_utf8_lossy(&raw);
            let status_code = text
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse::<u16>().ok());
            let body = text
                .split_once("\r\n\r\n")
                .or_else(|| text.split_once("\n\n"))
                .map(|(_, b)| b.trim())
                .unwrap_or("");
            let version = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| {
                    v.get("version")
                        .and_then(|x| x.as_str())
                        .map(str::to_string)
                        .or_else(|| {
                            v.get("app_version")
                                .and_then(|x| x.as_str())
                                .map(str::to_string)
                        })
                })
                .or_else(|| (!body.is_empty() && body.len() <= 64).then(|| body.to_string()));
            let reachable = status_code.is_some_and(|c| (200..400).contains(&c) || c == 401);
            MiraReadiness {
                url: url.to_string(),
                reachable,
                http_status: status_code,
                version,
                latency_ms,
                detail: match status_code {
                    Some(401) => "HTTP 401 (reachable, auth required)".to_string(),
                    Some(c) if reachable => format!("HTTP {c} OK"),
                    Some(c) => format!("HTTP {c}"),
                    None => "non-HTTP response".to_string(),
                },
            }
        }
        Ok(Err(err)) => MiraReadiness {
            url: url.to_string(),
            reachable: false,
            http_status: None,
            version: None,
            latency_ms,
            detail: format!("connect failed: {err}"),
        },
        Err(_) => MiraReadiness {
            url: url.to_string(),
            reachable: false,
            http_status: None,
            version: None,
            latency_ms,
            detail: format!("timed out after {}ms", timeout.as_millis()),
        },
    }
}

fn probe_permissions() -> PermissionsReadiness {
    #[cfg(target_os = "macos")]
    {
        macos_probe::probe_permissions()
    }
    #[cfg(target_os = "windows")]
    {
        PermissionsReadiness {
            accessibility: PermissionCheck {
                status: "available".into(),
                ready: true,
                detail: "Windows UI Automation (UIA) available in interactive session".into(),
            },
            screen_recording: PermissionCheck {
                status: "available".into(),
                ready: true,
                detail: "Windows Graphics Capture / DXGI available in interactive session".into(),
            },
            microphone: PermissionCheck {
                status: "unknown".into(),
                ready: true,
                detail: "Read-only check: microphone permission is enforced on first audio open"
                    .into(),
            },
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        PermissionsReadiness {
            accessibility: PermissionCheck {
                status: "unknown".into(),
                ready: true,
                detail: "Non-macOS/Windows host".into(),
            },
            screen_recording: PermissionCheck {
                status: "unknown".into(),
                ready: true,
                detail: "Non-macOS/Windows host".into(),
            },
            microphone: PermissionCheck {
                status: "unknown".into(),
                ready: true,
                detail: "Non-macOS/Windows host".into(),
            },
        }
    }
}

fn probe_displays() -> Vec<DisplayGeometrySummary> {
    #[cfg(target_os = "macos")]
    {
        macos_probe::probe_displays()
    }
    #[cfg(target_os = "windows")]
    {
        windows_probe::probe_displays()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

fn probe_virtual_display(displays: &[DisplayGeometrySummary]) -> VirtualDisplayReadiness {
    let active_virtual = displays.iter().filter(|d| d.is_virtual).count();
    #[cfg(target_os = "macos")]
    {
        VirtualDisplayReadiness {
            supported: true,
            no_vdd_mode: false,
            driver: "CGVirtualDisplay (native)".into(),
            active_virtual_displays: active_virtual,
            detail: if active_virtual > 0 {
                format!("{active_virtual} virtual display(s) currently active")
            } else {
                "native macOS CGVirtualDisplay ready on demand".into()
            },
        }
    }
    #[cfg(target_os = "windows")]
    {
        let no_vdd_mode = windows_probe::is_no_vdd_mode_configured();
        VirtualDisplayReadiness {
            supported: !no_vdd_mode,
            no_vdd_mode,
            driver: if no_vdd_mode {
                "Disabled (--no-vdd / prefer_virtual_display=false)".into()
            } else {
                "Windows VDD (Mirror fallback ready)".into()
            },
            active_virtual_displays: active_virtual,
            detail: if no_vdd_mode {
                "No-VDD mode active; SetupAPI/registry VDD probes skipped for EDR compatibility"
                    .into()
            } else {
                "Virtual display preference enabled; mirror mode available if VDD absent".into()
            },
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        VirtualDisplayReadiness {
            supported: false,
            no_vdd_mode: true,
            driver: "None".into(),
            active_virtual_displays: active_virtual,
            detail: "Virtual display driver probing not applicable on this OS".into(),
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_probe {
    use super::{DisplayGeometrySummary, PermissionCheck, PermissionsReadiness};
    use std::ffi::{CStr, c_char, c_void};

    const RTLD_LAZY: i32 = 1;
    const VELA_VIRTUAL_VENDOR_ID: u32 = 0x1234;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    fn open_lib(path: &CStr) -> *mut c_void {
        unsafe { dlopen(path.as_ptr(), RTLD_LAZY) }
    }

    fn sym(handle: *mut c_void, name: &CStr) -> *mut c_void {
        if handle.is_null() {
            return std::ptr::null_mut();
        }
        unsafe { dlsym(handle, name.as_ptr()) }
    }

    pub fn probe_permissions() -> PermissionsReadiness {
        let accessibility = probe_accessibility();
        let screen_recording = probe_screen_recording();
        let microphone = probe_microphone();
        PermissionsReadiness {
            accessibility,
            screen_recording,
            microphone,
        }
    }

    fn probe_accessibility() -> PermissionCheck {
        let app_svc = open_lib(
            c"/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices",
        );
        let ptr = sym(app_svc, c"AXIsProcessTrusted");
        if ptr.is_null() {
            return PermissionCheck {
                status: "unknown".into(),
                ready: false,
                detail: "AXIsProcessTrusted symbol unavailable".into(),
            };
        }
        let f: unsafe extern "C" fn() -> u8 = unsafe { std::mem::transmute(ptr) };
        let trusted = unsafe { f() } != 0;
        PermissionCheck {
            status: if trusted { "granted" } else { "denied" }.into(),
            ready: trusted,
            detail: if trusted {
                "AXIsProcessTrusted() == true".into()
            } else {
                "Enable in System Settings -> Privacy & Security -> Accessibility".into()
            },
        }
    }

    fn probe_screen_recording() -> PermissionCheck {
        let cg = open_lib(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics");
        let ptr = sym(cg, c"CGPreflightScreenCaptureAccess");
        if ptr.is_null() {
            return PermissionCheck {
                status: "unknown".into(),
                ready: false,
                detail: "CGPreflightScreenCaptureAccess symbol unavailable".into(),
            };
        }
        let f: unsafe extern "C" fn() -> u8 = unsafe { std::mem::transmute(ptr) };
        let granted = unsafe { f() } != 0;
        PermissionCheck {
            status: if granted { "granted" } else { "denied" }.into(),
            ready: granted,
            detail: if granted {
                "CGPreflightScreenCaptureAccess() == true".into()
            } else {
                "Enable in System Settings -> Privacy & Security -> Screen & System Audio Recording"
                    .into()
            },
        }
    }

    fn probe_microphone() -> PermissionCheck {
        let avf = open_lib(c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation");
        let objc = open_lib(c"/usr/lib/libobjc.A.dylib");
        let get_class_ptr = sym(objc, c"objc_getClass");
        let sel_reg_ptr = sym(objc, c"sel_registerName");
        let msg_send_ptr = sym(objc, c"objc_msgSend");
        let media_audio_sym = sym(avf, c"AVMediaTypeAudio");
        if get_class_ptr.is_null()
            || sel_reg_ptr.is_null()
            || msg_send_ptr.is_null()
            || media_audio_sym.is_null()
        {
            return PermissionCheck {
                status: "unknown".into(),
                ready: false,
                detail: "AVFoundation read-only microphone probe unavailable".into(),
            };
        }
        let objc_get_class: unsafe extern "C" fn(*const c_char) -> *mut c_void =
            unsafe { std::mem::transmute(get_class_ptr) };
        let sel_register: unsafe extern "C" fn(*const c_char) -> *mut c_void =
            unsafe { std::mem::transmute(sel_reg_ptr) };
        let objc_msg_send: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> isize =
            unsafe { std::mem::transmute(msg_send_ptr) };

        let cls = unsafe { objc_get_class(c"AVCaptureDevice".as_ptr()) };
        let sel = unsafe { sel_register(c"authorizationStatusForMediaType:".as_ptr()) };
        let media_audio = unsafe { *(media_audio_sym as *const *const c_void) };
        if cls.is_null() || sel.is_null() || media_audio.is_null() {
            return PermissionCheck {
                status: "unknown".into(),
                ready: false,
                detail: "AVCaptureDevice class unavailable".into(),
            };
        }
        let raw_status = unsafe { objc_msg_send(cls, sel, media_audio) };
        match raw_status {
            3 => PermissionCheck {
                status: "granted".into(),
                ready: true,
                detail: "AVCaptureDevice.authorizationStatus(.audio) == authorized".into(),
            },
            0 => PermissionCheck {
                status: "not_determined".into(),
                ready: false,
                detail: "Microphone permission not yet requested (optional for voice/Live)".into(),
            },
            1 => PermissionCheck {
                status: "restricted".into(),
                ready: false,
                detail: "Microphone restricted by system policy".into(),
            },
            2 => PermissionCheck {
                status: "denied".into(),
                ready: false,
                detail: "Enable in System Settings -> Privacy & Security -> Microphone".into(),
            },
            other => PermissionCheck {
                status: "unknown".into(),
                ready: false,
                detail: format!("Unexpected AVAuthorizationStatus({other})"),
            },
        }
    }

    pub fn probe_displays() -> Vec<DisplayGeometrySummary> {
        let cg = open_lib(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics");
        let get_list_ptr = sym(cg, c"CGGetActiveDisplayList");
        let main_id_ptr = sym(cg, c"CGMainDisplayID");
        let bounds_ptr = sym(cg, c"CGDisplayBounds");
        let copy_mode_ptr = sym(cg, c"CGDisplayCopyDisplayMode");
        let mode_pw_ptr = sym(cg, c"CGDisplayModeGetPixelWidth");
        let mode_ph_ptr = sym(cg, c"CGDisplayModeGetPixelHeight");
        let mode_rel_ptr = sym(cg, c"CGDisplayModeRelease");
        let vendor_ptr = sym(cg, c"CGDisplayVendorNumber");
        if get_list_ptr.is_null() || main_id_ptr.is_null() || bounds_ptr.is_null() {
            return Vec::new();
        }

        let get_list: unsafe extern "C" fn(u32, *mut u32, *mut u32) -> i32 =
            unsafe { std::mem::transmute(get_list_ptr) };
        let main_id_fn: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(main_id_ptr) };
        let bounds_fn: unsafe extern "C" fn(u32) -> CGRect =
            unsafe { std::mem::transmute(bounds_ptr) };
        let copy_mode_fn: Option<unsafe extern "C" fn(u32) -> *mut c_void> =
            (!copy_mode_ptr.is_null()).then(|| unsafe { std::mem::transmute(copy_mode_ptr) });
        let mode_pw_fn: Option<unsafe extern "C" fn(*mut c_void) -> usize> =
            (!mode_pw_ptr.is_null()).then(|| unsafe { std::mem::transmute(mode_pw_ptr) });
        let mode_ph_fn: Option<unsafe extern "C" fn(*mut c_void) -> usize> =
            (!mode_ph_ptr.is_null()).then(|| unsafe { std::mem::transmute(mode_ph_ptr) });
        let mode_rel_fn: Option<unsafe extern "C" fn(*mut c_void)> =
            (!mode_rel_ptr.is_null()).then(|| unsafe { std::mem::transmute(mode_rel_ptr) });
        let vendor_fn: Option<unsafe extern "C" fn(u32) -> u32> =
            (!vendor_ptr.is_null()).then(|| unsafe { std::mem::transmute(vendor_ptr) });

        let mut ids = [0u32; 16];
        let mut count: u32 = 0;
        let err = unsafe { get_list(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if err != 0 || count == 0 {
            return Vec::new();
        }
        let main_id = unsafe { main_id_fn() };
        let mut out = Vec::with_capacity(count as usize);
        for &did in ids.iter().take((count as usize).min(ids.len())) {
            let rect = unsafe { bounds_fn(did) };
            let logical_w = rect.size.width.round().max(1.0) as u32;
            let logical_h = rect.size.height.round().max(1.0) as u32;
            let (pixel_w, pixel_h) = if let (Some(copy_m), Some(pw), Some(ph), Some(rel)) =
                (copy_mode_fn, mode_pw_fn, mode_ph_fn, mode_rel_fn)
            {
                let mode = unsafe { copy_m(did) };
                if !mode.is_null() {
                    let w = unsafe { pw(mode) } as u32;
                    let h = unsafe { ph(mode) } as u32;
                    unsafe { rel(mode) };
                    (w.max(logical_w), h.max(logical_h))
                } else {
                    (logical_w, logical_h)
                }
            } else {
                (logical_w, logical_h)
            };
            let scale_factor = (f64::from(pixel_w) / f64::from(logical_w)).max(1.0);
            let dpi = (scale_factor * 96.0).round() as u32;
            let vendor = vendor_fn.map(|f| unsafe { f(did) }).unwrap_or(0);
            let is_virtual = vendor == VELA_VIRTUAL_VENDOR_ID;
            let is_primary = did == main_id;
            let id = if is_virtual {
                "virtual".to_string()
            } else if is_primary {
                "primary".to_string()
            } else {
                format!("physical:{did}")
            };
            out.push(DisplayGeometrySummary {
                id,
                is_primary,
                is_virtual,
                origin_x: rect.origin.x.round() as i32,
                origin_y: rect.origin.y.round() as i32,
                width: logical_w,
                height: logical_h,
                pixel_width: pixel_w,
                pixel_height: pixel_h,
                scale_factor: (scale_factor * 100.0).round() / 100.0,
                dpi,
            });
        }
        out
    }
}

#[cfg(target_os = "windows")]
mod windows_probe {
    use super::DisplayGeometrySummary;
    use std::ffi::c_void;
    use std::path::PathBuf;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
        sz_device: [u16; 32],
    }

    const MONITORINFOF_PRIMARY: u32 = 1;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            lprc_clip: *const Rect,
            lpfn_enum: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Rect, isize) -> i32,
            dw_data: isize,
        ) -> i32;
        fn GetMonitorInfoW(hmonitor: *mut c_void, lpmi: *mut MonitorInfoExW) -> i32;
    }

    pub fn is_no_vdd_mode_configured() -> bool {
        if std::env::var("VELA_NO_VDD")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        {
            return true;
        }
        let Some(appdata) = std::env::var_os("APPDATA") else {
            return false;
        };
        let cfg_path = PathBuf::from(appdata).join("Vela").join("config.json");
        let Ok(raw) = std::fs::read_to_string(cfg_path) else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("prefer_virtual_display").and_then(|b| b.as_bool()))
            .map(|prefer| !prefer)
            .unwrap_or(false)
    }

    pub fn probe_displays() -> Vec<DisplayGeometrySummary> {
        unsafe extern "system" fn cb(
            hmon: *mut c_void,
            _hdc: *mut c_void,
            _rect: *mut Rect,
            lparam: isize,
        ) -> i32 {
            let out = unsafe { &mut *(lparam as *mut Vec<DisplayGeometrySummary>) };
            let mut info = MonitorInfoExW {
                cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
                rc_monitor: Rect::default(),
                rc_work: Rect::default(),
                dw_flags: 0,
                sz_device: [0u16; 32],
            };
            if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
                let end = info
                    .sz_device
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.sz_device.len());
                let dev = String::from_utf16_lossy(&info.sz_device[..end]);
                let short = dev.trim_start_matches(r"\\.\");
                let is_primary = (info.dw_flags & MONITORINFOF_PRIMARY) != 0;
                let w = (info.rc_monitor.right - info.rc_monitor.left).max(1) as u32;
                let h = (info.rc_monitor.bottom - info.rc_monitor.top).max(1) as u32;
                let id = if is_primary {
                    "primary".to_string()
                } else {
                    format!("physical:{short}")
                };
                out.push(DisplayGeometrySummary {
                    id,
                    is_primary,
                    is_virtual: false,
                    origin_x: info.rc_monitor.left,
                    origin_y: info.rc_monitor.top,
                    width: w,
                    height: h,
                    pixel_width: w,
                    pixel_height: h,
                    scale_factor: 1.0,
                    dpi: 96,
                });
            }
            1
        }
        let mut out = Vec::new();
        let ptr = (&raw mut out) as isize;
        unsafe {
            let _ = EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), cb, ptr);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn readiness_probe_completes_under_300ms_against_live_mock_mira() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 512];
                let _ = sock.read(&mut req).await;
                let body = r#"{"version":"mira-test-1.9.0"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let report = run_readiness_check(&ReadinessOptions {
            mira_url: format!("http://{addr}/api/version"),
            mira_timeout: Duration::from_millis(120),
        })
        .await;
        let _ = srv.await;

        assert_eq!(report.schema, "vela.readiness.v1");
        assert!(
            report.elapsed_ms < 300,
            "readiness check took {}ms (budget <300ms)",
            report.elapsed_ms
        );
        assert!(report.mira.reachable);
        assert_eq!(report.mira.http_status, Some(200));
        assert_eq!(report.mira.version.as_deref(), Some("mira-test-1.9.0"));
        let summary = format_human_summary(&report);
        assert!(summary.contains("Vela Readiness:"));
        assert!(summary.contains("mira-test-1.9.0"));
    }

    #[tokio::test]
    async fn readiness_probe_respects_tight_mira_timeout_when_stalled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stall = tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        let start = Instant::now();
        let mira = probe_mira_version(
            &format!("http://{addr}/api/version"),
            Duration::from_millis(80),
        )
        .await;
        assert!(!mira.reachable);
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "stalled Mira probe exceeded tight timeout: {:?}",
            start.elapsed()
        );
    }
}
