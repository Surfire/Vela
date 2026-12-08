//! Win32 window enumeration (`EnumWindows` + `IsWindowVisible` + `DWMWA_CLOAKED`)
//! and pull/focus/return management across physical and virtual monitors.

use std::collections::HashMap;
use std::sync::Mutex;
use vela_protocol::WindowInfo;

/// Saved original window rectangle before pulling onto the target Vela monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedWindowRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// Manages window enumeration and pull/return state cleanly across monitors.
#[derive(Default)]
pub struct WindowManager {
    saved_rects: Mutex<HashMap<u32, SavedWindowRect>>,
}

impl WindowManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enumerates visible, non-cloaked top-level user windows.
    pub fn list_windows(&self, target_monitor: (i32, i32, i32, i32)) -> Vec<WindowInfo> {
        #[cfg(windows)]
        {
            windows_impl::enumerate_user_windows(target_monitor)
        }
        #[cfg(not(windows))]
        {
            let _ = target_monitor;
            Vec::new()
        }
    }

    /// Pulls `window_id` onto the target monitor, remembering its prior geometry for return.
    pub fn pull_window(&self, window_id: u32, target_monitor: (i32, i32, i32, i32)) {
        #[cfg(windows)]
        {
            if let Some(prev) = windows_impl::move_window_to_monitor(window_id, target_monitor)
                && let Ok(mut map) = self.saved_rects.lock()
            {
                map.entry(window_id).or_insert(prev);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (window_id, target_monitor);
        }
    }

    /// Restores a previously pulled window to its original physical monitor coordinates.
    pub fn return_window(&self, window_id: u32) {
        let saved = self
            .saved_rects
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&window_id));
        #[cfg(windows)]
        if let Some(rect) = saved {
            windows_impl::restore_window_rect(window_id, rect);
        }
        #[cfg(not(windows))]
        {
            let _ = saved;
        }
    }

    /// Returns all previously pulled windows back to their original positions.
    pub fn return_all_windows(&self) {
        let entries: Vec<(u32, SavedWindowRect)> = self
            .saved_rects
            .lock()
            .ok()
            .map(|mut map| map.drain().collect())
            .unwrap_or_default();
        #[cfg(windows)]
        for (wid, rect) in entries {
            windows_impl::restore_window_rect(wid, rect);
        }
        #[cfg(not(windows))]
        {
            let _ = entries;
        }
    }

    /// Raises and activates `window_id`.
    pub fn focus_window(&self, window_id: u32) {
        #[cfg(windows)]
        {
            windows_impl::focus_window_win32(window_id);
        }
        #[cfg(not(windows))]
        {
            let _ = window_id;
        }
    }
}

/// Checks whether a window center `(cx, cy)` lies inside `monitor_rect` `(left, top, width, height)`.
pub fn is_center_in_monitor(cx: i32, cy: i32, monitor_rect: (i32, i32, i32, i32)) -> bool {
    let (l, t, w, h) = monitor_rect;
    cx >= l && cx < l + w && cy >= t && cy < t + h
}

/// Computes a centered, clamped rectangle on `target_monitor` when pulling a window.
pub fn compute_pulled_rect(
    orig: SavedWindowRect,
    target_monitor: (i32, i32, i32, i32),
) -> SavedWindowRect {
    let (ml, mt, mw, mh) = target_monitor;
    let pad = 24;
    let max_w = (mw - pad * 2).max(320);
    let max_h = (mh - pad * 2).max(240);
    let w = orig.width.clamp(320, max_w);
    let h = orig.height.clamp(240, max_h);
    let left = ml + (mw - w) / 2;
    let top = mt + (mh - h) / 2;
    SavedWindowRect {
        left,
        top,
        width: w,
        height: h,
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{SavedWindowRect, compute_pulled_rect, is_center_in_monitor};
    use std::ffi::c_void;
    use std::path::Path;
    use vela_protocol::WindowInfo;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GA_ROOTOWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW,
        GetShellWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, IsZoomed, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER,
        SetForegroundWindow, SetWindowPos, ShowWindow, WS_CHILD, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW,
    };
    use windows_core::{BOOL, PWSTR};

    fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        let res = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        res.is_ok() && cloaked != 0
    }

    fn process_exe_info(pid: u32) -> (String, String) {
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return ("Application".to_string(), format!("pid:{pid}"));
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR::from_raw(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        if !ok || len == 0 {
            return ("Application".to_string(), format!("pid:{pid}"));
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let path = Path::new(&full);
        let exe_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("app.exe")
            .to_ascii_lowercase();
        let app_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Application")
            .to_string();
        (app_name, exe_name)
    }

    pub fn enumerate_user_windows(target_monitor: (i32, i32, i32, i32)) -> Vec<WindowInfo> {
        struct Ctx {
            shell: HWND,
            target_monitor: (i32, i32, i32, i32),
            windows: Vec<WindowInfo>,
        }

        unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
            if hwnd.0.is_null() || hwnd == ctx.shell {
                return BOOL(1);
            }
            if unsafe { !IsWindowVisible(hwnd).as_bool() } {
                return BOOL(1);
            }
            if unsafe { GetAncestor(hwnd, GA_ROOTOWNER) } != hwnd {
                return BOOL(1);
            }
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
            if (style & WS_CHILD.0) != 0 {
                return BOOL(1);
            }
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
                return BOOL(1);
            }
            if is_cloaked(hwnd) {
                return BOOL(1);
            }

            let mut class_buf = [0u16; 128];
            let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
            if class_len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
                if matches!(
                    class_name.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "Windows.UI.Core.CoreWindow"
                ) {
                    return BOOL(1);
                }
            }

            let mut title_buf = [0u16; 256];
            let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
            if title_len <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&title_buf[..title_len as usize]);

            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return BOOL(1);
            }
            let cx = (rect.left + rect.right) / 2;
            let cy = (rect.top + rect.bottom) / 2;
            let on_target = is_center_in_monitor(cx, cy, ctx.target_monitor);

            let mut pid: u32 = 0;
            unsafe {
                let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            let (app_name, bundle_id) = process_exe_info(pid);

            ctx.windows.push(WindowInfo {
                window_id: (hwnd.0 as usize & 0xFFFF_FFFF) as u32,
                pid: pid as i32,
                app_name,
                bundle_id,
                title,
                display_index: u8::from(!on_target),
                is_on_virtual_display: on_target,
            });
            BOOL(1)
        }

        let mut ctx = Ctx {
            shell: unsafe { GetShellWindow() },
            target_monitor,
            windows: Vec::new(),
        };
        let ptr = (&raw mut ctx) as isize;
        let _ = unsafe { EnumWindows(Some(callback), LPARAM(ptr)) };
        ctx.windows
    }

    pub fn move_window_to_monitor(
        window_id: u32,
        target_monitor: (i32, i32, i32, i32),
    ) -> Option<SavedWindowRect> {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() {
            return None;
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
        let orig = SavedWindowRect {
            left: rect.left,
            top: rect.top,
            width: (rect.right - rect.left).max(320),
            height: (rect.bottom - rect.top).max(240),
        };
        if unsafe { IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() } {
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
        let dst = compute_pulled_rect(orig, target_monitor);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                dst.left,
                dst.top,
                dst.width,
                dst.height,
                SWP_NOZORDER,
            );
            let _ = SetForegroundWindow(hwnd);
        }
        Some(orig)
    }

    pub fn restore_window_rect(window_id: u32, rect: SavedWindowRect) {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn focus_window_win32(window_id: u32) {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_rect_centers_and_clamps_to_target_monitor() {
        let huge = SavedWindowRect {
            left: 100,
            top: 100,
            width: 3000,
            height: 2000,
        };
        let dst = compute_pulled_rect(huge, (1920, 0, 1920, 1080));
        assert_eq!(dst.width, 1920 - 48);
        assert_eq!(dst.height, 1080 - 48);
        assert_eq!(dst.left, 1920 + 24);
        assert_eq!(dst.top, 24);
        assert!(is_center_in_monitor(
            dst.left + dst.width / 2,
            dst.top + dst.height / 2,
            (1920, 0, 1920, 1080)
        ));
    }
}
