//! Native Win32 + WebView2 (`webview2-com`) Editorial UI host locked strictly to `UI_ORIGIN`.
//!
//! Serves embedded `windows/ui/{index.html,styles.css,app.js}` via `WebResourceRequested` with
//! strict CSP and zero external network access inside the WebView2 surface.

use crate::auto_update::UpdateStatusRecord;
use crate::config::{HostConfig, UpdateChannel};
use crate::display::DisplayModeStatus;
use crate::display::vdd::{SUDOVDA_RELEASE_URL, VDD_GUIDE_URL, VddDriverKind, VddHealthSnapshot};
use crate::gamepad::ActiveGamepadSummary;
use crate::health::{ADB_PLATFORM_TOOLS_URL, SystemHealthSnapshot};
use crate::session::SessionStatusSnapshot;
use crate::updater::UpdateCheckOutcome;
use crate::viewer::discovery::DiscoveredHost;
use crate::viewer::display_planner::ViewerDisplayMode;
use crate::viewer::saved_hosts::SavedHost;
use crate::viewer::window::ViewerActiveSlotSummary;
use serde::{Deserialize, Serialize};

/// Virtual HTTPS origin serving the embedded Vela Windows Host UI bundle.
pub const UI_ORIGIN: &str = "https://vela-ui.invalid";

/// Registered Win32 window class name for Vela's native WebView2 host window.
pub const VELA_UI_CLASS: &str = "VelaWinHostUI";

const INDEX_HTML: &[u8] = include_bytes!("../ui/index.html");
const STYLES_CSS: &[u8] = include_bytes!("../ui/styles.css");
const APP_JS: &[u8] = include_bytes!("../ui/app.js");

/// Formats the concise VDD driver badge label shown in the WebView2 Host UI.
pub fn format_vdd_driver_label(kind: VddDriverKind) -> &'static str {
    match kind {
        VddDriverKind::SudoVda => "SudoVDA",
        VddDriverKind::MttVdd => "MTT VDD",
        VddDriverKind::ParsecVdd => "Parsec VDD",
        VddDriverKind::GenericIdd => "Indirect Display (IddCx)",
        VddDriverKind::None => "None (Mirror Mode)",
    }
}

/// Host -> WebView2 JSON bridge messages.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum HostToUi {
    StateSnapshot {
        version: String,
        build: String,
        host_name: String,
        lan_ip: String,
        tailscale_ip: String,
        fingerprint: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pairing_token: Option<String>,
        authorized_peer_count: usize,
        pairing_json: String,
        qr_svg: String,
        listening_port: Option<u16>,
        config: HostConfig,
        display: DisplayModeStatus,
        session: SessionStatusSnapshot,
        control_mode: String,
        serving_display_mode: String,
        virtual_display_guide_url: String,
        vdd_driver: String,
        vdd_health: VddHealthSnapshot,
        health: SystemHealthSnapshot,
        can_copy_pairing: bool,
        vigem_installed: bool,
        vigem_download_url: String,
        active_gamepads: Vec<ActiveGamepadSummary>,
        service_mode_active: bool,
        silent_update_supported: bool,
        update_available_version: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        update_status: Option<UpdateStatusRecord>,
        session_controls_available: bool,
        can_return_windows: bool,
        can_rotate_pairing_token: bool,
        can_revoke_authorized_peers: bool,
        saved_hosts: Vec<SavedHost>,
        discovered_hosts: Vec<DiscoveredHost>,
        active_viewer_slots: Vec<ViewerActiveSlotSummary>,
    },
    ConfigSaveResult {
        request_id: u64,
        config: Option<HostConfig>,
    },
    SwitchTab {
        tab: String,
    },
    UpdateResult {
        outcome: UpdateCheckOutcome,
    },
    Toast {
        message: String,
        is_error: bool,
    },
}

/// WebView2 -> Host JSON bridge commands.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToHost {
    RequestState,
    SaveConfig {
        request_id: u64,
        config: HostConfig,
    },
    CopyPairingJson,
    RotatePairingToken,
    RevokeAllAuthorizedPeers,
    RefreshDisplays,
    RefreshUsb,
    RepairService,
    CheckUpdates {
        #[serde(default)]
        channel: Option<UpdateChannel>,
    },
    InstallUpdate,
    ReturnAllWindows,
    DisconnectSession,
    ExportDiagnosticsLog,
    OpenExternalUrl {
        url: String,
    },
    ViewerConnectSaved {
        id: String,
    },
    ViewerConnectDiscovered {
        name: String,
        host_os: String,
        lan_ip: String,
        tailscale_ip: String,
        port: u16,
        fingerprint: String,
    },
    ViewerPastePairingAndConnect,
    ViewerSaveManual {
        #[serde(default)]
        id: Option<String>,
        name: String,
        address: String,
        #[serde(default)]
        pairing_token: String,
        #[serde(default)]
        p2p_endpoint_id: String,
        #[serde(default)]
        display_mode: ViewerDisplayMode,
        #[serde(default)]
        connect_now: bool,
    },
    ViewerRenameSaved {
        id: String,
        new_name: String,
    },
    ViewerDeleteSaved {
        id: String,
    },
    ViewerSwitchSlot {
        slot_id: String,
    },
    ViewerDisconnectSlot {
        slot_id: String,
    },
    ViewerOpenWindow,
}

/// Queries the current Windows user's Dark Mode preference from
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
///
/// Returns `true` when Windows Apps Dark Mode is active (`AppsUseLightTheme == 0`), and `false`
/// on light mode or non-Windows platforms.
pub fn system_prefers_dark_mode() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
        use windows::core::w;

        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&mut size),
            )
        };
        err == ERROR_SUCCESS && value == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Strict CSP header applied to `index.html`.
pub fn ui_csp_header() -> &'static str {
    "default-src 'self' https://vela-ui.invalid; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'none'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
}

/// Returns `true` only for URLs inside `UI_ORIGIN`.
pub fn is_allowed_ui_url(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix(UI_ORIGIN) else {
        return false;
    };
    rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
}

/// Validates an external URL requested from the Settings UI (strictly HTTPS allow-listed).
///
/// Virtual display driver links are locked to the exact official release pages so arbitrary
/// external URLs, lookalike hostnames, query strings, or unexpected subpaths are refused.
pub fn is_allowed_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed == VDD_GUIDE_URL
        || trimmed == SUDOVDA_RELEASE_URL
        || trimmed == ADB_PLATFORM_TOOLS_URL
        || trimmed == crate::gamepad::VIGEMBUS_DOWNLOAD_URL
        || trimmed == "https://github.com/Surfire/Vela"
        || trimmed.starts_with("https://github.com/Surfire/Vela/")
        || trimmed == "https://github.com/nefarius/ViGEmBus"
        || trimmed.starts_with("https://github.com/nefarius/ViGEmBus/")
}

/// Resolves an embedded UI asset by path under `UI_ORIGIN`.
pub fn resolve_ui_asset(uri: &str) -> Option<(&'static str, &'static [u8], Option<&'static str>)> {
    if !is_allowed_ui_url(uri) {
        return None;
    }
    let rest = uri.strip_prefix(UI_ORIGIN)?;
    let path_only = rest
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches('/');
    if path_only.contains("..") || path_only.contains('\\') {
        return None;
    }
    match path_only {
        "" | "index.html" => Some((
            "text/html; charset=utf-8",
            INDEX_HTML,
            Some(ui_csp_header()),
        )),
        "styles.css" => Some(("text/css; charset=utf-8", STYLES_CSS, None)),
        "app.js" => Some(("application/javascript; charset=utf-8", APP_JS, None)),
        _ => None,
    }
}

/// Decodes a `WebMessageAsJson` string from WebView2 into `UiToHost`.
pub fn decode_ui_message(raw_json: &str) -> anyhow::Result<UiToHost> {
    match serde_json::from_str::<UiToHost>(raw_json) {
        Ok(msg) => Ok(msg),
        Err(first_err) => {
            if let Ok(inner) = serde_json::from_str::<String>(raw_json)
                && let Ok(msg) = serde_json::from_str::<UiToHost>(&inner)
            {
                return Ok(msg);
            }
            Err(first_err.into())
        }
    }
}

/// Validates a Win32 `ShellExecuteW` return value (`HINSTANCE` interpreted as `isize`):
/// values `> 32` indicate success; values `<= 32` are Win32 Shell error codes.
pub fn validate_shell_execute_result(code: isize) -> anyhow::Result<()> {
    anyhow::ensure!(code > 32, "ShellExecuteW failed with error code {code}");
    Ok(())
}

/// Launch only this companion and a fixed operation. Never accept paths or arguments from WebView.
#[cfg(windows)]
pub fn run_service_repair() -> anyhow::Result<()> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::core::{HSTRING, PCWSTR, w};

    let exe = std::env::current_exe()?;
    crate::config::reject_if_reparse_point(&exe)?;
    let target = HSTRING::from(exe.as_os_str());
    let mut command = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(target.as_ptr()),
        lpParameters: w!("--install-service"),
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut command) }?;
    let process = command.hProcess;
    anyhow::ensure!(!process.is_invalid(), "no installer process handle");
    let mut code = 0;
    let completed = unsafe {
        let ok = WaitForSingleObject(process, 60_000) == WAIT_OBJECT_0
            && GetExitCodeProcess(process, &mut code).is_ok();
        let _ = CloseHandle(process);
        ok
    };
    anyhow::ensure!(
        completed && code == 0,
        "service installer did not complete successfully"
    );
    Ok(())
}

/// Launches a verified local installer executable via Win32 `ShellExecuteW`.
pub fn launch_local_installer(path: &std::path::Path) -> anyhow::Result<()> {
    crate::config::reject_if_reparse_point(path)?;
    anyhow::ensure!(
        path.is_file(),
        "verified installer not found: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use anyhow::Context as _;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, PCWSTR, w};

        let target = HSTRING::from(path.as_os_str());
        let res = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &target,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        validate_shell_execute_result(res.0 as isize)
            .with_context(|| format!("failed to launch installer {}", path.display()))?;
    }
    Ok(())
}

/// Opens an allow-listed external HTTPS URL in the user's default Windows browser.
pub fn open_external_url(url: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        is_allowed_external_url(url),
        "refused disallowed external URL: {url}"
    );
    #[cfg(windows)]
    {
        use anyhow::Context as _;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, PCWSTR, w};

        let target = HSTRING::from(url);
        let res = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &target,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        validate_shell_execute_result(res.0 as isize)
            .with_context(|| format!("failed to open external URL {url}"))?;
    }
    Ok(())
}

/// Computes a clamped, centered outer window rectangle `(x, y, width, height)` inside the target
/// monitor's work area so the UI never overflows small, RDP, or high-DPI screens on startup.
pub fn compute_initial_window_rect(
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
    desired_outer_w: i32,
    desired_outer_h: i32,
) -> (i32, i32, i32, i32) {
    let work_w = (work_right - work_left).max(320);
    let work_h = (work_bottom - work_top).max(240);
    let margin = 24;
    let max_w = (work_w - margin).max(320.min(work_w));
    let max_h = (work_h - margin).max(240.min(work_h));
    let w = desired_outer_w.clamp(1, max_w);
    let h = desired_outer_h.clamp(1, max_h);
    let x = work_left + ((work_w - w) / 2).max(0);
    let y = work_top + ((work_h - h) / 2).max(0);
    (x, y, w, h)
}

/// Native Win32 + WebView2 window handle (no-op stub on non-Windows).
#[derive(Default)]
pub struct VelaUiWindow {
    #[cfg(windows)]
    inner: std::rc::Rc<windows_impl::UiWindowInner>,
}

impl VelaUiWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn send_to_ui(&self, msg: &HostToUi) {
        #[cfg(windows)]
        {
            self.inner.send_to_ui(msg);
        }
        #[cfg(not(windows))]
        {
            let _ = msg;
        }
    }

    pub fn set_dark_mode(&self, dark_mode: bool) {
        #[cfg(windows)]
        {
            self.inner.set_dark_mode(dark_mode);
        }
        #[cfg(not(windows))]
        {
            let _ = dark_mode;
        }
    }

    /// Registers an optional Win32 `WM_APP + N` message posted to `owner_hwnd` whenever the UI
    /// window becomes active again (used to re-probe VDD state after returning from the guide page).
    pub fn set_activated_notify(&self, msg: u32) {
        #[cfg(windows)]
        {
            self.inner.set_activated_notify(msg);
        }
        #[cfg(not(windows))]
        {
            let _ = msg;
        }
    }

    #[cfg(windows)]
    pub fn show(
        &self,
        owner_hwnd: Option<windows::Win32::Foundation::HWND>,
        user_data_dir: &std::path::Path,
        inbound_tx: std::sync::mpsc::Sender<UiToHost>,
        notify_msg: u32,
        dark_mode: bool,
    ) -> anyhow::Result<()> {
        windows_impl::show_ui_window(
            &self.inner,
            owner_hwnd,
            user_data_dir,
            inbound_tx,
            notify_msg,
            dark_mode,
        )
    }

    #[cfg(windows)]
    pub fn close(&self) {
        self.inner.close();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        HostToUi, UI_ORIGIN, UiToHost, VELA_UI_CLASS, decode_ui_message, is_allowed_ui_url,
        resolve_ui_asset,
    };
    use anyhow::{Context, Result};
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::OnceLock;
    use std::sync::mpsc::Sender;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_COLOR, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, CreateCoreWebView2EnvironmentWithOptions,
        ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Environment,
        ICoreWebView2EnvironmentOptions, ICoreWebView2Settings3,
    };
    use webview2_com::{
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler,
        NewWindowRequestedEventHandler, WebMessageReceivedEventHandler,
        WebResourceRequestedEventHandler, take_pwstr,
    };
    use windows::Win32::Foundation::{
        COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateSolidBrush, DeleteObject, FillRect, GetMonitorInfoW, HBRUSH, HDC, HGDIOBJ,
        InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::System::Com::STREAM_SEEK_SET;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
    };
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
        GetClientRect, GetCursorPos, GetWindowLongPtrW, IDC_ARROW, IsIconic, LoadCursorW,
        MINMAXINFO, PostMessageW, RegisterClassExW, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE,
        SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_DPICHANGED,
        WM_ERASEBKGND, WM_GETMINMAXINFO, WM_NCCREATE, WM_NCDESTROY, WM_SETFOCUS, WM_SETTINGCHANGE,
        WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::{Error, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, w};

    const LOGICAL_W: i32 = 940;
    const LOGICAL_H: i32 = 680;
    const MIN_W: i32 = 680;
    const MIN_H: i32 = 500;
    const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0);
    const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0);
    const BG_DARK_RGB: (u8, u8, u8) = (0x1C, 0x1C, 0x1F);
    const BG_LIGHT_RGB: (u8, u8, u8) = (0xFA, 0xF8, 0xF5);
    /// Windows 10 1903-1909 dark titlebar DWM attribute fallback before Win10 20H1 attribute 20.
    const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(19);

    fn bg_colorref(dark_mode: bool) -> COLORREF {
        let (r, g, b) = if dark_mode { BG_DARK_RGB } else { BG_LIGHT_RGB };
        COLORREF((u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r))
    }

    fn webview_bg_color(dark_mode: bool) -> COREWEBVIEW2_COLOR {
        let (r, g, b) = if dark_mode { BG_DARK_RGB } else { BG_LIGHT_RGB };
        COREWEBVIEW2_COLOR {
            A: 255,
            R: r,
            G: g,
            B: b,
        }
    }

    struct WebViewInstance {
        controller: ICoreWebView2Controller,
        webview: ICoreWebView2,
        web_resource_token: i64,
        nav_token: i64,
        new_win_token: i64,
        msg_token: i64,
        closed: bool,
    }

    impl WebViewInstance {
        fn create(
            parent_hwnd: HWND,
            user_data_dir: &Path,
            inbound_tx: Sender<UiToHost>,
            notify_msg: u32,
            dark_mode: bool,
        ) -> Result<Self> {
            std::fs::create_dir_all(user_data_dir)?;
            let user_data_wide = HSTRING::from(user_data_dir.as_os_str());
            let env_slot: Rc<RefCell<Option<ICoreWebView2Environment>>> =
                Rc::new(RefCell::new(None));
            let env_cb = Rc::clone(&env_slot);

            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        PCWSTR::null(),
                        &user_data_wide,
                        None::<&ICoreWebView2EnvironmentOptions>,
                        &handler,
                    )
                    .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |res, env| {
                    res?;
                    *env_cb.borrow_mut() = env;
                    Ok(())
                }),
            )
            .map_err(|e| anyhow::anyhow!("WebView2 environment failed: {e}"))?;

            let env = env_slot
                .borrow_mut()
                .take()
                .ok_or_else(|| anyhow::anyhow!("WebView2 environment missing"))?;

            let ctrl_slot: Rc<RefCell<Option<ICoreWebView2Controller>>> =
                Rc::new(RefCell::new(None));
            let ctrl_cb = Rc::clone(&ctrl_slot);
            let env_ctrl = env.clone();
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    env_ctrl
                        .CreateCoreWebView2Controller(parent_hwnd, &handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |res, ctrl| {
                    res?;
                    *ctrl_cb.borrow_mut() = ctrl;
                    Ok(())
                }),
            )
            .map_err(|e| anyhow::anyhow!("WebView2 controller failed: {e}"))?;

            let controller = ctrl_slot
                .borrow_mut()
                .take()
                .ok_or_else(|| anyhow::anyhow!("WebView2 controller missing"))?;
            let webview = unsafe { controller.CoreWebView2() }?;

            let settings = unsafe { webview.Settings() }?;
            unsafe {
                settings.SetIsScriptEnabled(true)?;
                settings.SetIsWebMessageEnabled(true)?;
                settings.SetAreDefaultContextMenusEnabled(false)?;
                settings.SetAreDevToolsEnabled(false)?;
                settings.SetIsStatusBarEnabled(false)?;
                settings.SetAreDefaultScriptDialogsEnabled(false)?;
                settings.SetIsZoomControlEnabled(false)?;
                settings.SetAreHostObjectsAllowed(false)?;
                if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
                    let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false);
                }
                webview.AddWebResourceRequestedFilter(
                    w!("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )?;
            }

            let env_res = env.clone();
            let mut web_resource_token = 0i64;
            let res_handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let req = unsafe { args.Request()? };
                let mut uri_pwstr = PWSTR::null();
                unsafe { req.Uri(&mut uri_pwstr)? };
                let uri = take_pwstr(uri_pwstr);
                let (status, reason, headers, body) = match resolve_ui_asset(&uri) {
                    Some((mime, bytes, csp)) => {
                        let mut hdr = format!(
                            "Content-Type: {mime}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store"
                        );
                        if let Some(p) = csp {
                            hdr.push_str("\r\nContent-Security-Policy: ");
                            hdr.push_str(p);
                        }
                        (200, "OK", hdr, Some(bytes))
                    }
                    None => (
                        403,
                        "Forbidden",
                        "Content-Type: text/plain; charset=utf-8\r\nCache-Control: no-store"
                            .to_string(),
                        None,
                    ),
                };
                let stream = unsafe { SHCreateMemStream(body) };
                if let Some(ref s) = stream {
                    unsafe {
                        let _ = s.Seek(0, STREAM_SEEK_SET, None);
                    }
                }
                let resp = unsafe {
                    env_res.CreateWebResourceResponse(
                        stream.as_ref(),
                        status,
                        &HSTRING::from(reason),
                        &HSTRING::from(headers.as_str()),
                    )?
                };
                unsafe { args.SetResponse(&resp)? };
                Ok(())
            }));
            unsafe {
                webview.add_WebResourceRequested(&res_handler, &mut web_resource_token)?;
            }

            let mut nav_token = 0i64;
            let nav_handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri_pwstr = PWSTR::null();
                unsafe { args.Uri(&mut uri_pwstr)? };
                let uri = take_pwstr(uri_pwstr);
                if !is_allowed_ui_url(&uri) {
                    unsafe { args.SetCancel(true)? };
                }
                Ok(())
            }));
            unsafe {
                webview.add_NavigationStarting(&nav_handler, &mut nav_token)?;
            }

            let mut new_win_token = 0i64;
            let new_win_handler =
                NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        unsafe { args.SetHandled(true)? };
                    }
                    Ok(())
                }));
            unsafe {
                webview.add_NewWindowRequested(&new_win_handler, &mut new_win_token)?;
            }

            let mut msg_token = 0i64;
            let notify_raw = parent_hwnd.0 as isize;
            let msg_handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut json_pwstr = PWSTR::null();
                unsafe { args.WebMessageAsJson(&mut json_pwstr)? };
                let json = take_pwstr(json_pwstr);
                if let Ok(decoded) = decode_ui_message(&json) {
                    let _ = inbound_tx.send(decoded);
                    let hwnd = HWND(notify_raw as *mut core::ffi::c_void);
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), notify_msg, WPARAM(0), LPARAM(0));
                    }
                }
                Ok(())
            }));
            unsafe {
                webview.add_WebMessageReceived(&msg_handler, &mut msg_token)?;
            }

            let mut rect = RECT::default();
            unsafe {
                if let Ok(ctrl2) = controller.cast::<ICoreWebView2Controller2>() {
                    let _ = ctrl2.SetDefaultBackgroundColor(webview_bg_color(dark_mode));
                }
                let _ = GetClientRect(parent_hwnd, &mut rect);
                controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: rect.right.max(1),
                    bottom: rect.bottom.max(1),
                })?;
                controller.SetIsVisible(true)?;
                webview.Navigate(&HSTRING::from(format!("{UI_ORIGIN}/index.html").as_str()))?;
            }

            Ok(Self {
                controller,
                webview,
                web_resource_token,
                nav_token,
                new_win_token,
                msg_token,
                closed: false,
            })
        }

        fn post_message(&self, msg: &HostToUi) -> Result<()> {
            let json = serde_json::to_string(msg)?;
            let wide = HSTRING::from(json.as_str());
            unsafe { self.webview.PostWebMessageAsJson(&wide)? };
            Ok(())
        }

        fn resize(&self, w: i32, h: i32) {
            unsafe {
                let _ = self.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: w.max(1),
                    bottom: h.max(1),
                });
            }
        }

        fn set_visible(&self, visible: bool) {
            unsafe {
                let _ = self.controller.SetIsVisible(visible);
            }
        }

        fn set_dark_mode(&self, dark_mode: bool) {
            if let Ok(ctrl2) = self.controller.cast::<ICoreWebView2Controller2>() {
                unsafe {
                    let _ = ctrl2.SetDefaultBackgroundColor(webview_bg_color(dark_mode));
                }
            }
        }

        fn focus(&self) {
            unsafe {
                let _ = self
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }

        fn close(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            unsafe {
                let _ = self
                    .webview
                    .remove_WebResourceRequested(self.web_resource_token);
                let _ = self.webview.remove_NavigationStarting(self.nav_token);
                let _ = self.webview.remove_NewWindowRequested(self.new_win_token);
                let _ = self.webview.remove_WebMessageReceived(self.msg_token);
                let _ = self.controller.Close();
            }
        }
    }

    #[derive(Default)]
    pub struct UiWindowInner {
        hwnd: Cell<isize>,
        owner_hwnd: Cell<isize>,
        notify_msg: Cell<u32>,
        activated_msg: Cell<u32>,
        dark_mode: Cell<bool>,
        webview: RefCell<Option<WebViewInstance>>,
    }

    impl UiWindowInner {
        pub fn send_to_ui(&self, msg: &HostToUi) {
            if let Ok(guard) = self.webview.try_borrow()
                && let Some(wv) = guard.as_ref()
            {
                let _ = wv.post_message(msg);
            }
        }

        pub fn set_dark_mode(&self, dark_mode: bool) {
            self.dark_mode.set(dark_mode);
            let raw = self.hwnd.get();
            if raw != 0 {
                let hwnd = HWND(raw as *mut core::ffi::c_void);
                apply_theme(hwnd, dark_mode);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            if let Ok(guard) = self.webview.try_borrow()
                && let Some(wv) = guard.as_ref()
            {
                wv.set_dark_mode(dark_mode);
            }
        }

        pub fn set_activated_notify(&self, msg: u32) {
            self.activated_msg.set(msg);
        }

        pub fn close(&self) {
            if let Some(mut wv) = self.webview.borrow_mut().take() {
                wv.close();
            }
            let raw = self.hwnd.replace(0);
            if raw != 0 {
                unsafe {
                    let _ = DestroyWindow(HWND(raw as *mut core::ffi::c_void));
                }
            }
        }
    }

    fn scale_dip(dip: i32, dpi: u32) -> i32 {
        ((i64::from(dip) * i64::from(dpi.max(96)) + 48) / 96) as i32
    }

    fn outer_size(w_dip: i32, h_dip: i32, dpi: u32) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: scale_dip(w_dip, dpi),
            bottom: scale_dip(h_dip, dpi),
        };
        if unsafe { AdjustWindowRectExForDpi(&mut rect, STYLE, false, EX_STYLE, dpi) }.is_ok() {
            (
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
            )
        } else {
            (scale_dip(w_dip, dpi).max(1), scale_dip(h_dip, dpi).max(1))
        }
    }

    fn apply_theme(hwnd: HWND, dark_mode: bool) {
        let corner = DWMWCP_ROUND;
        let dark_val = i32::from(dark_mode);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            if DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_val as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            )
            .is_err()
            {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                    (&dark_val as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }
    }

    fn ensure_class(hinstance: HINSTANCE) -> Result<()> {
        static REG: OnceLock<std::result::Result<(), u32>> = OnceLock::new();
        let res = REG.get_or_init(|| {
            let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
            let icon_big = crate::tray::load_app_icon(false);
            let icon_small = crate::tray::load_app_icon(true);
            let cls = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ui_wnd_proc),
                hInstance: hinstance,
                hIcon: icon_big,
                hIconSm: icon_small,
                hCursor: cursor,
                // Paint dark/light background directly in WM_ERASEBKGND to avoid white flash.
                hbrBackground: HBRUSH::default(),
                lpszClassName: w!("VelaWinHostUI"),
                ..Default::default()
            };
            if unsafe { RegisterClassExW(&cls) } == 0 {
                let err = Error::from_thread();
                if err.code() != HRESULT::from_win32(ERROR_CLASS_ALREADY_EXISTS.0) {
                    return Err(err.code().0 as u32);
                }
            }
            Ok(())
        });
        if let Err(code) = res {
            anyhow::bail!("RegisterClassExW({VELA_UI_CLASS}) failed: 0x{code:08x}");
        }
        Ok(())
    }

    pub fn show_ui_window(
        inner: &Rc<UiWindowInner>,
        owner_hwnd: Option<HWND>,
        user_data_dir: &Path,
        inbound_tx: Sender<UiToHost>,
        notify_msg: u32,
        dark_mode: bool,
    ) -> Result<()> {
        inner.owner_hwnd.set(owner_hwnd.map_or(0, |h| h.0 as isize));
        inner.notify_msg.set(notify_msg);
        inner.dark_mode.set(dark_mode);

        let hwnd = if inner.hwnd.get() != 0 {
            let existing = HWND(inner.hwnd.get() as *mut core::ffi::c_void);
            apply_theme(existing, dark_mode);
            existing
        } else {
            let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
            ensure_class(hinstance)?;

            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (wl, wt, wr, wb) = if unsafe { GetMonitorInfoW(mon, &mut mi).as_bool() } {
                (
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                )
            } else {
                (0, 0, 1920, 1080)
            };
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let monitor_dpi =
                if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
                    .is_ok()
                    && dpi_x >= 96
                {
                    dpi_x
                } else {
                    96
                };
            let (desired_w, desired_h) = outer_size(LOGICAL_W, LOGICAL_H, monitor_dpi);
            let (x, y, ow, oh) =
                super::compute_initial_window_rect(wl, wt, wr, wb, desired_w, desired_h);

            let raw_ptr = Rc::as_ptr(inner) as *const core::ffi::c_void;
            let created = unsafe {
                CreateWindowExW(
                    EX_STYLE,
                    w!("VelaWinHostUI"),
                    w!("Vela Host"),
                    STYLE,
                    x,
                    y,
                    ow,
                    oh,
                    None,
                    None,
                    Some(hinstance),
                    Some(raw_ptr),
                )
            }
            .context("CreateWindowExW failed for VelaWinHostUI")?;
            inner.hwnd.set(created.0 as isize);
            apply_theme(created, dark_mode);
            created
        };

        if inner.webview.borrow().is_none() {
            let wv =
                WebViewInstance::create(hwnd, user_data_dir, inbound_tx, notify_msg, dark_mode)?;
            *inner.webview.borrow_mut() = Some(wv);
        }

        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut client);
            let _ = ShowWindow(
                hwnd,
                if IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            let _ = SetForegroundWindow(hwnd);
        }
        if let Some(wv) = inner.webview.borrow().as_ref() {
            wv.set_dark_mode(dark_mode);
            wv.resize(client.right.max(1), client.bottom.max(1));
            wv.set_visible(true);
            wv.focus();
        }
        Ok(())
    }

    unsafe extern "system" fn ui_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            let ptr = cs.lpCreateParams as *const UiWindowInner;
            if !ptr.is_null() {
                unsafe {
                    Rc::increment_strong_count(ptr);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const UiWindowInner;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_NCDESTROY {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            let inner = unsafe { Rc::from_raw(ptr) };
            inner.hwnd.set(0);
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        unsafe { Rc::increment_strong_count(ptr) };
        let inner = unsafe { Rc::from_raw(ptr) };

        match msg {
            WM_ERASEBKGND => {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rect);
                    let brush = CreateSolidBrush(bg_colorref(inner.dark_mode.get()));
                    if !brush.is_invalid() {
                        let _ = FillRect(hdc, &rect, brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                }
                LRESULT(1)
            }
            WM_SETTINGCHANGE => {
                let dark = super::system_prefers_dark_mode();
                inner.set_dark_mode(dark);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                if let Ok(g) = inner.webview.try_borrow()
                    && let Some(wv) = g.as_ref()
                {
                    wv.set_visible(false);
                }
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                let activated_msg = inner.activated_msg.get();
                if state != WA_INACTIVE && activated_msg != 0 {
                    let owner_raw = inner.owner_hwnd.get();
                    if owner_raw != 0 {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(owner_raw as *mut core::ffi::c_void)),
                                activated_msg,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_SETFOCUS => {
                if let Ok(g) = inner.webview.try_borrow()
                    && let Some(wv) = g.as_ref()
                {
                    wv.focus();
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rect);
                }
                if let Ok(g) = inner.webview.try_borrow()
                    && let Some(wv) = g.as_ref()
                {
                    wv.resize(rect.right.max(1), rect.bottom.max(1));
                }
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let (mw, mh) = outer_size(MIN_W, MIN_H, dpi);
                let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                mmi.ptMinTrackSize.x = mw;
                mmi.ptMinTrackSize.y = mh;
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        (r.right - r.left).max(1),
                        (r.bottom - r.top).max(1),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let mut client = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut client);
                }
                if let Ok(g) = inner.webview.try_borrow()
                    && let Some(wv) = g.as_ref()
                {
                    wv.resize(client.right.max(1), client.bottom.max(1));
                }
                LRESULT(0)
            }
            _ => {
                let notify = inner.notify_msg.get();
                if notify != 0 && msg == notify {
                    let owner_raw = inner.owner_hwnd.get();
                    if owner_raw != 0 {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(owner_raw as *mut core::ffi::c_void)),
                                msg,
                                wparam,
                                lparam,
                            );
                        }
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_repair_is_a_parameterless_host_command() {
        assert_eq!(
            decode_ui_message(r#"{"type":"repair_service"}"#).unwrap(),
            UiToHost::RepairService
        );
    }

    #[test]
    fn ui_origin_routing_and_security_lockdown() {
        assert!(is_allowed_ui_url("https://vela-ui.invalid/index.html"));
        assert!(!is_allowed_ui_url("https://example.com/"));
        assert!(resolve_ui_asset("https://vela-ui.invalid/").is_some());
        assert!(resolve_ui_asset("https://vela-ui.invalid/styles.css").is_some());
        assert!(resolve_ui_asset("https://vela-ui.invalid/app.js").is_some());
        assert!(resolve_ui_asset("https://vela-ui.invalid/../secret").is_none());
        assert!(resolve_ui_asset("https://evil.example/index.html").is_none());

        assert!(is_allowed_external_url(
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases"
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/VirtualDrivers/Virtual-Display-Driver"
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases?evil=1"
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/VirtualDrivers/Virtual-Display-Driver.evil.com/releases"
        ));
        assert!(is_allowed_external_url(
            "https://github.com/SudoMaker/SudoVDA/releases"
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/SudoMaker/SudoVDA/releases#frag"
        ));
        assert!(is_allowed_external_url(
            crate::gamepad::VIGEMBUS_DOWNLOAD_URL
        ));
        assert!(is_allowed_external_url("https://github.com/Surfire/Vela"));
        assert!(!is_allowed_external_url(
            "https://github.com/Surfire/Vela.evil.com"
        ));
        assert!(!is_allowed_external_url("https://evil.example/"));
    }

    #[test]
    fn clamps_initial_window_rect_within_small_or_high_dpi_work_area() {
        // Fits comfortably on 1920x1040 work area at 100% DPI.
        let (x, y, w, h) = compute_initial_window_rect(0, 0, 1920, 1040, 956, 719);
        assert_eq!((w, h), (956, 719));
        assert_eq!((x, y), ((1920 - 956) / 2, (1040 - 719) / 2));

        // 200% DPI desired window (1912x1400) on 1800x1082 RDP work area clamps cleanly inside work area.
        let (x2, y2, w2, h2) = compute_initial_window_rect(0, 0, 1800, 1082, 1912, 1400);
        assert_eq!((w2, h2), (1776, 1058));
        assert!(x2 >= 0 && y2 >= 0);
        assert!(x2 + w2 <= 1800 && y2 + h2 <= 1082);
    }

    #[test]
    fn formats_vdd_driver_labels_and_serializes_service_mode_snapshot() {
        assert_eq!(format_vdd_driver_label(VddDriverKind::SudoVda), "SudoVDA");
        assert_eq!(format_vdd_driver_label(VddDriverKind::MttVdd), "MTT VDD");
        assert_eq!(
            format_vdd_driver_label(VddDriverKind::ParsecVdd),
            "Parsec VDD"
        );
        assert_eq!(
            format_vdd_driver_label(VddDriverKind::None),
            "None (Mirror Mode)"
        );

        let snap = HostToUi::StateSnapshot {
            version: "0.7.0-rc.6".into(),
            build: "27".into(),
            host_name: "WIN".into(),
            lan_ip: "192.168.1.2".into(),
            tailscale_ip: String::new(),
            fingerprint: "abc".into(),
            pairing_token: Some("tok-win-123".into()),
            authorized_peer_count: 2,
            pairing_json: "{}".into(),
            qr_svg: String::new(),
            listening_port: Some(47901),
            config: HostConfig::default(),
            display: DisplayModeStatus::default(),
            session: SessionStatusSnapshot::default(),
            control_mode: "full_control".into(),
            serving_display_mode: "primary".into(),
            virtual_display_guide_url: crate::display::VIRTUAL_DISPLAY_GUIDE_URL.into(),
            vdd_driver: format_vdd_driver_label(VddDriverKind::SudoVda).into(),
            vdd_health: VddHealthSnapshot {
                driver_kind: VddDriverKind::SudoVda,
                state: crate::display::vdd::VddHealthState::Active,
                reason_code: crate::display::vdd::VddReasonCode::VirtualMonitorReady,
                evidence: vec![
                    r"active_monitor:\\.\DISPLAY2:SudoVDA:1920x1080:capture_ready".into(),
                ],
                active_monitor: Some(r"\\.\DISPLAY2".into()),
                is_rdp: false,
                capture_ready: true,
                checked_generation: 3,
                recommended_action: crate::display::vdd::VddRecommendedAction::None,
            },
            health: SystemHealthSnapshot::default(),
            can_copy_pairing: true,
            vigem_installed: true,
            vigem_download_url: crate::gamepad::VIGEMBUS_DOWNLOAD_URL.into(),
            active_gamepads: vec![ActiveGamepadSummary {
                slot: 0,
                kind: vela_protocol::GamepadKind::Xbox360,
                name: "Xbox 360 Controller".into(),
            }],
            service_mode_active: true,
            silent_update_supported: true,
            update_available_version: Some("0.5.0".into()),
            update_status: None,
            session_controls_available: true,
            can_return_windows: true,
            can_rotate_pairing_token: true,
            can_revoke_authorized_peers: true,
            saved_hosts: Vec::new(),
            discovered_hosts: Vec::new(),
            active_viewer_slots: Vec::new(),
        };
        let json = serde_json::to_string(&snap).unwrap();
        assert!(json.contains("\"vdd_driver\":\"SudoVDA\""));
        assert!(json.contains("\"vdd_health\":{"));
        assert!(json.contains("\"state\":\"active\""));
        assert!(json.contains("\"reason_code\":\"virtual_monitor_ready\""));
        assert!(json.contains("\"checked_generation\":3"));
        assert!(json.contains("\"vigem_installed\":true"));
        assert!(json.contains(
            "\"vigem_download_url\":\"https://github.com/nefarius/ViGEmBus/releases/latest\""
        ));
        assert!(json.contains("\"active_gamepads\":[{\"slot\":0,\"kind\":\"xbox360\",\"name\":\"Xbox 360 Controller\"}]"));
        assert!(json.contains("\"pairing_token\":\"tok-win-123\""));
        assert!(json.contains("\"control_mode\":\"full_control\""));
        assert!(json.contains("\"serving_display_mode\":\"primary\""));
        assert!(json.contains("\"service_mode_active\":true"));
        assert!(json.contains("\"listening_port\":47901"));
        assert!(json.contains("\"update_available_version\":\"0.5.0\""));
        assert!(json.contains("\"session_controls_available\":true"));
        assert!(json.contains("\"can_return_windows\":true"));
        assert!(json.contains("\"can_rotate_pairing_token\":true"));

        let snap_without_token = HostToUi::StateSnapshot {
            version: "0.3.0".into(),
            build: "22".into(),
            host_name: "WIN".into(),
            lan_ip: "192.168.1.2".into(),
            tailscale_ip: String::new(),
            fingerprint: "abc".into(),
            pairing_token: None,
            authorized_peer_count: 0,
            pairing_json: "{}".into(),
            qr_svg: String::new(),
            listening_port: Some(47901),
            config: HostConfig::default(),
            display: DisplayModeStatus::default(),
            session: SessionStatusSnapshot::default(),
            control_mode: "full_control".into(),
            serving_display_mode: "virtual".into(),
            virtual_display_guide_url: crate::display::VIRTUAL_DISPLAY_GUIDE_URL.into(),
            vdd_driver: format_vdd_driver_label(VddDriverKind::None).into(),
            vdd_health: VddHealthSnapshot {
                driver_kind: VddDriverKind::None,
                state: crate::display::vdd::VddHealthState::Missing,
                reason_code: crate::display::vdd::VddReasonCode::NoDriverFound,
                evidence: vec!["scan_complete:no_vdd_found".into()],
                active_monitor: None,
                is_rdp: false,
                capture_ready: false,
                checked_generation: 1,
                recommended_action: crate::display::vdd::VddRecommendedAction::InstallDriver,
            },
            health: SystemHealthSnapshot::default(),
            can_copy_pairing: false,
            vigem_installed: false,
            vigem_download_url: crate::gamepad::VIGEMBUS_DOWNLOAD_URL.into(),
            active_gamepads: Vec::new(),
            service_mode_active: false,
            silent_update_supported: false,
            update_available_version: None,
            update_status: None,
            session_controls_available: false,
            can_return_windows: false,
            can_rotate_pairing_token: false,
            can_revoke_authorized_peers: false,
            saved_hosts: Vec::new(),
            discovered_hosts: Vec::new(),
            active_viewer_slots: Vec::new(),
        };
        let json_no_tok = serde_json::to_string(&snap_without_token).unwrap();
        assert!(!json_no_tok.contains("\"pairing_token\""));
    }

    #[test]
    fn decodes_ui_messages_plain_and_double_encoded() {
        let msg = decode_ui_message(r#"{"type":"request_state"}"#).unwrap();
        assert_eq!(msg, UiToHost::RequestState);
        let save =
            decode_ui_message(r#"{"type":"save_config","request_id":42,"config":{"port":48123}}"#)
                .unwrap();
        let UiToHost::SaveConfig { request_id, config } = save else {
            panic!("expected save_config");
        };
        assert_eq!(request_id, 42);
        assert_eq!(config.port, 48123);
        let failed = serde_json::to_value(HostToUi::ConfigSaveResult {
            request_id,
            config: None,
        })
        .unwrap();
        assert_eq!(
            failed,
            serde_json::json!({"type":"config_save_result","request_id":42,"config":null})
        );
        let saved = serde_json::to_value(HostToUi::ConfigSaveResult {
            request_id,
            config: Some(config),
        })
        .unwrap();
        assert_eq!(saved["config"]["port"], 48123);
        let nested = decode_ui_message(r#""{\"type\":\"check_updates\"}""#).unwrap();
        assert_eq!(nested, UiToHost::CheckUpdates { channel: None });
        let with_channel =
            decode_ui_message(r#"{"type":"check_updates","channel":"prerelease"}"#).unwrap();
        assert_eq!(
            with_channel,
            UiToHost::CheckUpdates {
                channel: Some(UpdateChannel::Prerelease)
            }
        );
        assert_eq!(
            decode_ui_message(r#"{"type":"return_all_windows"}"#).unwrap(),
            UiToHost::ReturnAllWindows
        );
        assert_eq!(
            decode_ui_message(r#"{"type":"disconnect_session"}"#).unwrap(),
            UiToHost::DisconnectSession
        );
        assert_eq!(
            decode_ui_message(r#"{"type":"rotate_pairing_token"}"#).unwrap(),
            UiToHost::RotatePairingToken
        );
        assert_eq!(
            decode_ui_message(r#"{"type":"export_diagnostics_log"}"#).unwrap(),
            UiToHost::ExportDiagnosticsLog
        );
        assert_eq!(
            decode_ui_message(r#"{"type":"refresh_usb"}"#).unwrap(),
            UiToHost::RefreshUsb
        );
        assert!(is_allowed_external_url(ADB_PLATFORM_TOOLS_URL));
        assert!(!is_allowed_external_url(&format!(
            "{ADB_PLATFORM_TOOLS_URL}?x=1"
        )));
        assert!(!is_allowed_external_url(
            "https://evil.example/platform-tools"
        ));
    }

    #[test]
    fn launch_local_installer_validates_shell_execute_codes_and_paths() {
        assert!(validate_shell_execute_result(0).is_err());
        assert!(validate_shell_execute_result(2).is_err());
        assert!(validate_shell_execute_result(5).is_err());
        assert!(validate_shell_execute_result(32).is_err());
        assert!(validate_shell_execute_result(33).is_ok());
        assert!(validate_shell_execute_result(42).is_ok());

        let missing = std::env::temp_dir().join("vela-nonexistent-installer-999999.exe");
        assert!(launch_local_installer(&missing).is_err());

        let dir = std::env::temp_dir().join(format!("vela-ui-launch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(launch_local_installer(&dir).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = dir.join("real.exe");
            std::fs::write(&real, b"bin").unwrap();
            let link = dir.join("link.exe");
            symlink(&real, &link).unwrap();
            assert!(launch_local_installer(&link).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
