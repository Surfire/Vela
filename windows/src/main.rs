#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Native Windows 10/11 Host entrypoint (`vela-win`).

use anyhow::Result;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::watch;
use tracing::{info, warn};
use vela_protocol::{InputEvent, WindowInfo};
use vela_transport::VelaServer;
use vela_win::audio::WasapiLoopbackController;
use vela_win::clipboard;
use vela_win::config::{self, HostConfig};
use vela_win::display::{self, DisplayModeStatus};
use vela_win::input;
use vela_win::mdns::MdnsAdvertiser;
use vela_win::pairing::{self, PairingPayload};
use vela_win::session::{self, HostPlatform, SessionStatusSnapshot};
use vela_win::windows_mgr::WindowManager;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Default, PartialEq, Eq)]
struct CliOptions {
    smoke: bool,
    start_hidden: bool,
    port_override: Option<u16>,
}

fn parse_cli_args<I>(args: I) -> Result<CliOptions>
where
    I: IntoIterator<Item = OsString>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--smoke" {
            opts.smoke = true;
        } else if arg == "--background" || arg == "--hidden" {
            opts.start_hidden = true;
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

/// Live OS-backed `HostPlatform` bridging `SessionController` to Win32 backends.
struct LiveWindowsPlatform {
    host_name: String,
    p2p_endpoint_id: String,
    config: Arc<RwLock<HostConfig>>,
    windows_mgr: WindowManager,
    audio: WasapiLoopbackController,
}

impl LiveWindowsPlatform {
    fn new(host_name: String, p2p_endpoint_id: String, config: Arc<RwLock<HostConfig>>) -> Self {
        Self {
            host_name,
            p2p_endpoint_id,
            config,
            windows_mgr: WindowManager::new(),
            audio: WasapiLoopbackController::new(),
        }
    }

    fn prefer_virtual(&self) -> bool {
        self.config
            .read()
            .map(|c| c.prefer_virtual_display)
            .unwrap_or(true)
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
        display::probe_displays(self.prefer_virtual())
    }

    fn clipboard_sync_enabled(&self) -> bool {
        self.config.read().map(|c| c.clipboard_sync).unwrap_or(true)
    }

    fn inject_input(&self, event: &InputEvent) {
        let bounds = display::target_monitor_bounds(self.prefer_virtual());
        input::dispatch_input_event(event, bounds);
    }

    fn switch_space(&self, direction: i8) {
        input::dispatch_switch_space(direction);
    }

    fn pinch_zoom(&self, scale_delta: f32, _x_norm: f32, _y_norm: f32) {
        input::dispatch_pinch_zoom(scale_delta);
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        let bounds = display::target_monitor_bounds(self.prefer_virtual());
        self.windows_mgr.list_windows(bounds)
    }

    fn pull_window(&self, window_id: u32) {
        let bounds = display::target_monitor_bounds(self.prefer_virtual());
        self.windows_mgr.pull_window(window_id, bounds);
    }

    fn return_window(&self, window_id: u32) {
        self.windows_mgr.return_window(window_id);
    }

    fn return_all_windows(&self) {
        self.windows_mgr.return_all_windows();
    }

    fn focus_window(&self, window_id: u32) {
        self.windows_mgr.focus_window(window_id);
    }

    fn set_clipboard_text(&self, text: &str) {
        if let Err(err) = clipboard::write_clipboard_text_transient(text) {
            warn!("clipboard text write failed: {err}");
        }
    }

    fn set_clipboard_image(&self, mime: &str, bytes: &[u8]) {
        if let Err(err) = clipboard::write_clipboard_image_transient(mime, bytes) {
            warn!("clipboard image write failed: {err}");
        }
    }

    fn set_audio_enabled(&self, enabled: bool) {
        if enabled {
            if self.config.read().map(|c| c.audio_enabled).unwrap_or(true) {
                self.audio.start(|_hdr, _payload| {
                    // Forwarded into active session media sink when capture loop attaches.
                });
            }
        } else {
            self.audio.stop();
        }
    }

    fn request_keyframe(&self) {}
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = config::app_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join("vela-win-panic.log");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            use std::io::Write;
            let _ = writeln!(file, "panic: {info}");
        }
        prev(info);
    }));
}

fn main() -> Result<()> {
    install_panic_hook();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let opts = parse_cli_args(std::env::args_os().skip(1))?;
    let mut cfg = HostConfig::load_default().unwrap_or_default();
    if let Some(p) = opts.port_override {
        cfg.port = p;
        cfg.normalize();
    }

    if opts.smoke {
        let host_name = pairing::detect_host_name();
        let (lan_ip, ts_ip) = pairing::detect_local_ipv4s();
        let disp = display::probe_displays(cfg.prefer_virtual_display);
        let qr = PairingPayload::new(&host_name, &lan_ip, &ts_ip, cfg.port, "0".repeat(64), "")
            .to_json();
        println!(
            "vela-win {APP_VERSION} smoke OK: host={host_name} display={}x{} qr={qr}",
            disp.width, disp.height
        );
        return Ok(());
    }

    let config_arc = Arc::new(RwLock::new(cfg.clone()));
    let host_name = pairing::detect_host_name();
    let (lan_ip, ts_ip) = pairing::detect_local_ipv4s();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let bind_addr: SocketAddr = ([0, 0, 0, 0], cfg.port).into();
    let cert_dir = config::default_cert_dir();
    let relay_opt = {
        let trimmed = cfg.custom_relay_url.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let server = Arc::new(rt.block_on(async {
        match VelaServer::bind_with_p2p(
            bind_addr,
            Some(&cert_dir),
            cfg.p2p_enabled,
            relay_opt.as_deref(),
        )
        .await
        {
            Ok(srv) => Ok(srv),
            Err(err) if cfg.p2p_enabled => {
                warn!("iroh P2P bind failed ({err}); falling back to direct QUIC listener");
                VelaServer::bind(bind_addr, Some(&cert_dir))
            }
            Err(err) => Err(err),
        }
    })?);
    let fp = server.fingerprint_hex();
    let p2p_endpoint_id = server.p2p_endpoint_id().unwrap_or_default();
    let actual_port = server.local_addr()?.port();
    info!(
        "Vela Windows Host listening on UDP :{actual_port} (fp={}..., p2p={})",
        &fp[..16],
        if p2p_endpoint_id.is_empty() {
            "off"
        } else {
            &p2p_endpoint_id[..p2p_endpoint_id.len().min(12)]
        }
    );

    let _mdns = match MdnsAdvertiser::start(&host_name, actual_port, &fp, &lan_ip, &ts_ip) {
        Ok(adv) => Some(adv),
        Err(err) => {
            warn!("mDNS advertiser unavailable: {err}");
            None
        }
    };

    let (status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());
    let platform: Arc<dyn HostPlatform> = Arc::new(LiveWindowsPlatform::new(
        host_name.clone(),
        p2p_endpoint_id.clone(),
        Arc::clone(&config_arc),
    ));

    let server_bg = Arc::clone(&server);
    let platform_bg = Arc::clone(&platform);
    rt.spawn(async move {
        session::run_server_loop(server_bg, platform_bg, status_tx).await;
    });

    #[cfg(windows)]
    {
        windows_shell::run_desktop_shell(
            host_name,
            lan_ip,
            ts_ip,
            actual_port,
            fp,
            p2p_endpoint_id,
            config_arc,
            status_rx,
            opts.start_hidden,
        )?;
        server.close();
    }

    #[cfg(not(windows))]
    {
        let _ = (status_rx, opts.start_hidden);
        info!("Running Vela Host headless on non-Windows platform; press Ctrl+C to exit.");
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        server.close();
    }

    Ok(())
}

#[cfg(windows)]
mod windows_shell {
    use super::APP_VERSION;
    use anyhow::{Context, Result};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, RwLock, mpsc};
    use tokio::sync::watch;
    use vela_win::clipboard;
    use vela_win::config::{self, HostConfig};
    use vela_win::display::{self, VIRTUAL_DISPLAY_GUIDE_URL};
    use vela_win::pairing::PairingPayload;
    use vela_win::session::SessionStatusSnapshot;
    use vela_win::tray::{
        CMD_TRAY_CHECK_UPDATES, CMD_TRAY_COPY_PAIRING, CMD_TRAY_QUIT, CMD_TRAY_SHOW,
        TrayController, TrayMenuState,
    };
    use vela_win::ui_window::{HostToUi, UiToHost, VelaUiWindow, open_external_url};
    use vela_win::updater;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, MSG, PostQuitMessage, RegisterClassExW,
        SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND,
        WM_DESTROY, WNDCLASSEXW,
    };
    use windows::core::w;

    const WM_VELA_TRAY: u32 = WM_APP + 1;
    const WM_VELA_UI_MSG: u32 = WM_APP + 2;

    struct ShellState {
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        config: Arc<RwLock<HostConfig>>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        tray: RefCell<TrayController>,
        ui_window: VelaUiWindow,
        ui_rx: mpsc::Receiver<UiToHost>,
        ui_tx: mpsc::Sender<UiToHost>,
    }

    impl ShellState {
        fn build_snapshot(&self) -> HostToUi {
            let cfg = self.config.read().map(|c| c.clone()).unwrap_or_default();
            let pairing = PairingPayload::new(
                &self.host_name,
                &self.lan_ip,
                &self.ts_ip,
                self.port,
                &self.fp,
                &self.p2p_endpoint_id,
            );
            let pairing_json = pairing.to_json();
            let qr_svg = pairing.to_qr_svg().unwrap_or_default();
            let disp = display::probe_displays(cfg.prefer_virtual_display);
            let session = self.status_rx.borrow().clone();
            HostToUi::StateSnapshot {
                version: APP_VERSION.to_string(),
                host_name: self.host_name.clone(),
                lan_ip: self.lan_ip.clone(),
                tailscale_ip: self.ts_ip.clone(),
                fingerprint: self.fp.clone(),
                pairing_json,
                qr_svg,
                config: cfg,
                display: disp,
                session,
                virtual_display_guide_url: VIRTUAL_DISPLAY_GUIDE_URL.to_string(),
            }
        }

        fn tray_menu_state(&self) -> TrayMenuState {
            let cfg = self.config.read().map(|c| c.clone()).unwrap_or_default();
            let is_zh = cfg.language != "en";
            let sess = self.status_rx.borrow().clone();
            let status_line = if sess.connected {
                if is_zh {
                    format!("已连接 · {}", sess.client_name)
                } else {
                    format!("Connected · {}", sess.client_name)
                }
            } else if is_zh {
                format!("等待扫码连接 · :{}", self.port)
            } else {
                format!("Ready to Pair · :{}", self.port)
            };
            let disp = display::probe_displays(cfg.prefer_virtual_display);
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
                detail_line,
                update_available_version: None,
            }
        }

        fn handle_ui_command(&self, cmd: UiToHost) {
            match cmd {
                UiToHost::RequestState | UiToHost::RefreshDisplays => {
                    self.ui_window.send_to_ui(&self.build_snapshot());
                }
                UiToHost::SaveConfig { mut config } => {
                    config.normalize();
                    let launch_res = config::set_launch_at_login(config.launch_at_login);
                    let save_res = config.save_default();
                    if let Ok(mut guard) = self.config.write() {
                        *guard = config;
                    }
                    self.ui_window.send_to_ui(&self.build_snapshot());
                    match (save_res, launch_res) {
                        (Ok(()), Ok(())) => {
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: "设置已保存 / Settings saved".to_string(),
                                is_error: false,
                            });
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            self.ui_window.send_to_ui(&HostToUi::Toast {
                                message: format!("保存失败: {e}"),
                                is_error: true,
                            });
                        }
                    }
                }
                UiToHost::CopyPairingJson => {
                    let pairing = PairingPayload::new(
                        &self.host_name,
                        &self.lan_ip,
                        &self.ts_ip,
                        self.port,
                        &self.fp,
                        &self.p2p_endpoint_id,
                    );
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
                UiToHost::CheckUpdates => {
                    let channel = self
                        .config
                        .read()
                        .map(|c| c.update_channel)
                        .unwrap_or_default();
                    let outcome = updater::check_for_updates(APP_VERSION, channel);
                    self.ui_window
                        .send_to_ui(&HostToUi::UpdateResult { outcome });
                }
                UiToHost::OpenExternalUrl { url } => {
                    if let Err(e) = open_external_url(&url) {
                        self.ui_window.send_to_ui(&HostToUi::Toast {
                            message: e.to_string(),
                            is_error: true,
                        });
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_desktop_shell(
        host_name: String,
        lan_ip: String,
        ts_ip: String,
        port: u16,
        fp: String,
        p2p_endpoint_id: String,
        config: Arc<RwLock<HostConfig>>,
        status_rx: watch::Receiver<SessionStatusSnapshot>,
        start_hidden: bool,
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

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("VelaWinHostShell"),
                w!("Vela Host Shell"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
        }
        .context("CreateWindowExW failed for VelaWinHostShell")?;

        let (ui_tx, ui_rx) = mpsc::channel();
        let state = Rc::new(ShellState {
            host_name,
            lan_ip,
            ts_ip,
            port,
            fp,
            p2p_endpoint_id,
            config,
            status_rx,
            tray: RefCell::new(TrayController::new()),
            ui_window: VelaUiWindow::new(),
            ui_rx,
            ui_tx,
        });

        let raw_ptr = Rc::as_ptr(&state) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);
        }

        let _ = clipboard::register_clipboard_listener(hwnd);
        if let Err(err) = state.tray.borrow_mut().install(hwnd, WM_VELA_TRAY) {
            tracing::warn!("System tray icon install failed: {err}");
        }

        if !start_hidden {
            let _ = state.ui_window.show(
                Some(hwnd),
                &config::webview_user_data_dir(),
                state.ui_tx.clone(),
                WM_VELA_UI_MSG,
                false,
            );
            state.ui_window.send_to_ui(&state.build_snapshot());
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        clipboard::unregister_clipboard_listener(hwnd);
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
            WM_COMMAND => {
                let cmd_id = (wparam.0 & 0xFFFF) as u16;
                match cmd_id {
                    CMD_TRAY_SHOW => {
                        let _ = state.ui_window.show(
                            Some(hwnd),
                            &config::webview_user_data_dir(),
                            state.ui_tx.clone(),
                            WM_VELA_UI_MSG,
                            false,
                        );
                        state.ui_window.send_to_ui(&state.build_snapshot());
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
                            false,
                        );
                        state.handle_ui_command(UiToHost::CheckUpdates);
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
    fn parses_cli_flags_cleanly() {
        let args = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            parse_cli_args(args(&["--background", "--port", "47891"])).unwrap(),
            CliOptions {
                smoke: false,
                start_hidden: true,
                port_override: Some(47891),
            }
        );
        assert_eq!(
            parse_cli_args(args(&["--smoke"])).unwrap(),
            CliOptions {
                smoke: true,
                start_hidden: false,
                port_override: None,
            }
        );
        assert!(parse_cli_args(args(&["--unknown"])).is_err());
    }
}
