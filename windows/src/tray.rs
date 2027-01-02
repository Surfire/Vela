//! Win32 System Tray icon lifecycle and localized context menu (`Shell_NotifyIconW`).

pub const CMD_TRAY_SHOW: u16 = 2001;
pub const CMD_TRAY_COPY_PAIRING: u16 = 2002;
pub const CMD_TRAY_CHECK_UPDATES: u16 = 2003;
pub const CMD_TRAY_QUIT: u16 = 2004;
pub const CMD_TRAY_OPEN_VIEWER: u16 = 2005;

/// Dynamic status rendered into the Windows system tray context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuState {
    pub is_zh: bool,
    pub status_line: String,
    /// Independent privacy-safe service + USB health summary line.
    pub health_line: String,
    pub detail_line: Option<String>,
    pub update_available_version: Option<String>,
    /// False when service identity is stale/stopped/invalid so Copy Pairing Info is disabled.
    pub can_copy_pairing: bool,
}

/// Controller for the Windows notification-area tray icon and menu.
#[derive(Debug, Default)]
pub struct TrayController {
    #[cfg(windows)]
    hwnd_raw: Option<isize>,
    #[cfg(windows)]
    installed: bool,
}

/// Loads the embedded Vela app icon from the executable PE resource (`IDI = 1`),
/// falling back gracefully to `IDI_APPLICATION` in test harnesses without embedded resources.
#[cfg(windows)]
pub fn load_app_icon(small: bool) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
        LoadIconW, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    };
    use windows::core::PCWSTR;

    let (cx, cy) = if small {
        unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) }
    } else {
        unsafe { (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON)) }
    };
    if let Ok(hmod) = unsafe { GetModuleHandleW(None) } {
        let hinst: HINSTANCE = hmod.into();
        if let Ok(handle) = unsafe {
            LoadImageW(
                Some(hinst),
                PCWSTR(std::ptr::without_provenance::<u16>(1)),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
        } && !handle.0.is_null()
        {
            return HICON(handle.0);
        }
    }
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

impl TrayController {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(windows)]
    pub fn install(
        &mut self,
        hwnd: windows::Win32::Foundation::HWND,
        callback_msg: u32,
    ) -> anyhow::Result<()> {
        use windows::Win32::UI::Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW, Shell_NotifyIconW,
        };

        self.remove();
        let icon = load_app_icon(true);
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: callback_msg,
            hIcon: icon,
            szTip: encode_utf16_fixed::<128>("Vela Host"),
            ..Default::default()
        };

        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            anyhow::bail!("Shell_NotifyIconW(NIM_ADD) failed");
        }
        self.hwnd_raw = Some(hwnd.0 as isize);
        self.installed = true;
        Ok(())
    }

    #[cfg(windows)]
    pub fn update_tooltip(&self, tooltip: &str) {
        if !self.installed {
            return;
        }
        let Some(hwnd) = self.hwnd() else {
            return;
        };
        use windows::Win32::UI::Shell::{NIF_TIP, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_TIP,
            szTip: encode_utf16_fixed::<128>(tooltip),
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    #[cfg(windows)]
    pub fn handle_callback(
        &self,
        hwnd: windows::Win32::Foundation::HWND,
        lparam: windows::Win32::Foundation::LPARAM,
        state: &TrayMenuState,
    ) {
        use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_GRAYED, MF_SEPARATOR,
            MF_STRING, PostMessageW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTBUTTON, TrackPopupMenu, WM_COMMAND, WM_CONTEXTMENU, WM_LBUTTONUP,
            WM_RBUTTONUP,
        };
        use windows::core::PCWSTR;

        let event = (lparam.0 as u32) & 0xFFFF;
        match event {
            WM_LBUTTONUP => unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_COMMAND,
                    WPARAM(CMD_TRAY_SHOW as usize),
                    LPARAM(0),
                );
            },
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = SetForegroundWindow(hwnd);
                }
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
                    return;
                };
                let items = build_tray_menu_items(state);
                unsafe {
                    for item in &items {
                        match item {
                            TrayMenuEntry::Separator => {
                                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                            }
                            TrayMenuEntry::Item { id, label, enabled } => {
                                let wide: Vec<u16> =
                                    label.encode_utf16().chain(std::iter::once(0)).collect();
                                let flags = if *enabled {
                                    MF_STRING
                                } else {
                                    MF_STRING | MF_GRAYED
                                };
                                let _ = AppendMenuW(
                                    menu,
                                    flags,
                                    usize::from(*id),
                                    PCWSTR::from_raw(wide.as_ptr()),
                                );
                            }
                        }
                    }
                    let selected = TrackPopupMenu(
                        menu,
                        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                        pt.x,
                        pt.y,
                        None,
                        hwnd,
                        None,
                    );
                    let _ = DestroyMenu(menu);
                    if selected.0 != 0 {
                        let _ = PostMessageW(
                            Some(hwnd),
                            WM_COMMAND,
                            WPARAM(selected.0 as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    #[cfg(windows)]
    pub fn remove(&mut self) {
        if self.installed
            && let Some(hwnd) = self.hwnd()
        {
            use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        self.installed = false;
        self.hwnd_raw = None;
    }

    #[cfg(windows)]
    fn hwnd(&self) -> Option<windows::Win32::Foundation::HWND> {
        self.hwnd_raw
            .map(|raw| windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void))
    }
}

#[cfg(windows)]
impl Drop for TrayController {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Formats a tray tooltip capped strictly at 127 UTF-16 code units without splitting surrogate pairs.
pub fn format_tray_tooltip(status_line: &str, health_line: &str) -> String {
    let raw = if health_line.trim().is_empty() {
        format!("Vela Host · {}", status_line.trim())
    } else {
        format!(
            "Vela Host · {} · {}",
            status_line.trim(),
            health_line.trim()
        )
    };
    crate::health::truncate_utf16_no_split_surrogate(
        &raw,
        crate::health::TRAY_TOOLTIP_MAX_UTF16_UNITS,
    )
}

#[cfg(any(windows, test))]
fn encode_utf16_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N == 0 {
        return buf;
    }
    let truncated = crate::health::truncate_utf16_no_split_surrogate(text, N - 1);
    for (dst, code_unit) in buf[..N - 1].iter_mut().zip(truncated.encode_utf16()) {
        *dst = code_unit;
    }
    buf
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Separator,
    Item {
        id: u16,
        label: String,
        enabled: bool,
    },
}

#[cfg(any(windows, test))]
pub fn build_tray_menu_items(state: &TrayMenuState) -> Vec<TrayMenuEntry> {
    let pick = |zh: &str, en: &str| if state.is_zh { zh } else { en }.to_string();
    let mut items = vec![TrayMenuEntry::Item {
        id: 0,
        label: state.status_line.clone(),
        enabled: false,
    }];
    let health = state.health_line.trim();
    if !health.is_empty() {
        items.push(TrayMenuEntry::Item {
            id: 0,
            label: health.to_string(),
            enabled: false,
        });
    }
    if let Some(detail) = state
        .detail_line
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        items.push(TrayMenuEntry::Item {
            id: 0,
            label: detail.to_string(),
            enabled: false,
        });
    }
    let update_label = match state
        .update_available_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(ver) => {
            let clean = ver.trim_start_matches(['v', 'V']);
            if state.is_zh {
                format!("发现新版本 (v{clean})…")
            } else {
                format!("Update Available (v{clean})…")
            }
        }
        None => pick("检查更新…", "Check for Updates…"),
    };

    items.extend([
        TrayMenuEntry::Separator,
        TrayMenuEntry::Item {
            id: CMD_TRAY_SHOW,
            label: pick("此电脑（打开 Vela）", "This Computer (Open Vela)"),
            enabled: true,
        },
        TrayMenuEntry::Item {
            id: CMD_TRAY_OPEN_VIEWER,
            label: pick("其他电脑…", "Other Computers…"),
            enabled: true,
        },
        TrayMenuEntry::Item {
            id: CMD_TRAY_COPY_PAIRING,
            label: pick("复制配对信息", "Copy Pairing Info"),
            enabled: state.can_copy_pairing,
        },
        TrayMenuEntry::Item {
            id: CMD_TRAY_CHECK_UPDATES,
            label: update_label,
            enabled: true,
        },
        TrayMenuEntry::Separator,
        TrayMenuEntry::Item {
            id: CMD_TRAY_QUIT,
            label: pick("退出 Vela", "Quit Vela"),
            enabled: true,
        },
    ]);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_localized_tray_menu_and_encodes_tooltip() {
        let state = TrayMenuState {
            is_zh: true,
            status_line: "等待连接 · :47890".into(),
            health_line: "后台服务就绪 · USB-C 有线传输".into(),
            detail_line: Some("虚拟显示器已就绪".into()),
            update_available_version: Some("0.2.0".into()),
            can_copy_pairing: false,
        };
        let items = build_tray_menu_items(&state);
        assert!(items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: 0, label, enabled: false } if label == "后台服务就绪 · USB-C 有线传输"
        )));
        assert!(items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item {
                id: CMD_TRAY_COPY_PAIRING,
                label,
                enabled: false,
            } if label == "复制配对信息"
        )));
        assert!(items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_SHOW, label, enabled: true } if label == "此电脑（打开 Vela）"
        )));
        assert!(items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_OPEN_VIEWER, label, enabled: true } if label == "其他电脑…"
        )));
        assert!(items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_CHECK_UPDATES, label, enabled: true } if label == "发现新版本 (v0.2.0)…"
        )));

        let en_state = TrayMenuState {
            is_zh: false,
            can_copy_pairing: true,
            update_available_version: None,
            ..state.clone()
        };
        let en_items = build_tray_menu_items(&en_state);
        assert!(en_items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_SHOW, label, enabled: true } if label == "This Computer (Open Vela)"
        )));
        assert!(en_items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_OPEN_VIEWER, label, enabled: true } if label == "Other Computers…"
        )));
        assert!(en_items.iter().any(|it| matches!(
            it,
            TrayMenuEntry::Item { id: CMD_TRAY_COPY_PAIRING, label, enabled: true } if label == "Copy Pairing Info"
        )));

        let tip = encode_utf16_fixed::<16>("Vela Host");
        assert_eq!(tip[0], 'V' as u16);
        assert_eq!(tip[9], 0);

        // Tooltip truncation never exceeds 127 UTF-16 units and never leaves a dangling surrogate.
        let long_status = format!("{}😀", "状态".repeat(62));
        let tooltip = format_tray_tooltip(&long_status, "后台服务就绪");
        let units: Vec<u16> = tooltip.encode_utf16().collect();
        assert!(units.len() <= 127);
        assert!(String::from_utf16(&units).is_ok());
        let fixed = encode_utf16_fixed::<128>(&tooltip);
        assert_eq!(fixed[127], 0);
        assert!(String::from_utf16(&fixed[..units.len()]).is_ok());
    }
}
