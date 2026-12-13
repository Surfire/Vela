//! Win32 window enumeration (`EnumWindows` + `IsWindowVisible` + `DWMWA_CLOAKED`),
//! pull/focus/return management across physical and virtual monitors,
//! deduplicated 32x32 RGBA PNG app icon extraction, and `PrintWindow` + `HALFTONE`
//! window thumbnail capture.

#[path = "interaction.rs"]
pub mod interaction;

use crate::display::{MonitorDescriptor, selectable_monitor_targets};
use crate::png_util;
use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use vela_protocol::{DisplayThumbnailEntry, WindowInfo, WindowThumbnailEntry};

/// Maximum wall-clock budget for batch window return during disconnect/service shutdown
/// (well below `SESSION_AGENT_GRACEFUL_SHUTDOWN_MS = 3_000ms`).
pub const WINDOW_RETURN_SHUTDOWN_BUDGET: Duration = Duration::from_millis(1_200);

/// Win32 `SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS` bitmask used when returning pulled
/// windows so a hung third-party process never blocks cross-process `SetWindowPos`.
pub const RESTORE_WINDOW_POS_FLAGS_BITS: u32 = 0x0004 | 0x0010 | 0x4000;

/// Normalized edge dimension (pixels) for pushed Windows app icons (32x32 RGBA PNG).
pub const APP_ICON_SIZE: u16 = 32;
/// Hard batch cap on captured window thumbnails per request.
pub const MAX_WINDOW_THUMBNAILS: usize = 16;
/// Hard dimension caps on downscaled HD monitor preview thumbnails (`<= 960x960`).
pub const MAX_DISPLAY_THUMBNAIL_WIDTH: u16 = 960;
pub const MAX_DISPLAY_THUMBNAIL_HEIGHT: u16 = 960;
/// Minimum top-level window dimensions (pixels) eligible for auto-follow onto the virtual display.
pub const AUTO_FOLLOW_MIN_WIDTH: i32 = 200;
pub const AUTO_FOLLOW_MIN_HEIGHT: i32 = 120;

/// Saved original window rectangle and maximized state before pulling onto the target Vela monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedWindowRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub was_maximized: bool,
}

/// Manages window enumeration, pull/return state, app icon extraction, and thumbnail capture.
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

    /// Returns all previously pulled windows back to their original positions using non-blocking
    /// `ShowWindowAsync` + `SetWindowPos(..., SWP_ASYNCWINDOWPOS)` bounded within
    /// [`WINDOW_RETURN_SHUTDOWN_BUDGET`] so a hung external process can never stall teardown.
    pub fn return_all_windows(&self) {
        let entries: Vec<(u32, SavedWindowRect)> = self
            .saved_rects
            .lock()
            .ok()
            .map(|mut map| map.drain().collect())
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        #[cfg(windows)]
        {
            let _ = return_windows_bounded(
                entries,
                WINDOW_RETURN_SHUTDOWN_BUDGET,
                windows_impl::restore_window_rect,
            );
        }
        #[cfg(not(windows))]
        {
            let _ = entries;
        }
    }

    /// Unconditionally evacuates all visible top-level user windows whose center currently lies
    /// inside `vdd_bounds` `(left, top, width, height)` onto `primary_work_area`
    /// `(left, top, width, height)` (`rcWork`), preventing user-dragged or newly opened windows
    /// from being stranded when the virtual display disconnects or detaches.
    pub fn evacuate_windows_from_monitor(
        &self,
        vdd_bounds: (i32, i32, i32, i32),
        primary_work_area: (i32, i32, i32, i32),
    ) -> usize {
        if vdd_bounds.2 <= 0
            || vdd_bounds.3 <= 0
            || primary_work_area.2 <= 0
            || primary_work_area.3 <= 0
        {
            return 0;
        }
        #[cfg(windows)]
        {
            windows_impl::evacuate_windows_from_monitor_win32(vdd_bounds, primary_work_area)
        }
        #[cfg(not(windows))]
        {
            let _ = (vdd_bounds, primary_work_area);
            0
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

    /// Extracts `(bundle_id, png_base64)` for each unseen application in `windows`,
    /// recording newly extracted `bundle_id`s in `sent_bundle_ids` so icons are sent once per app.
    pub fn collect_missing_app_icons(
        &self,
        windows: &[WindowInfo],
        sent_bundle_ids: &mut HashSet<String>,
    ) -> Vec<(String, String)> {
        collect_missing_app_icons_with(windows, sent_bundle_ids, |win| {
            extract_app_icon_png_base64(win.window_id, win.pid)
        })
    }

    /// Captures downscaled PNG-base64 thumbnails for up to `MAX_WINDOW_THUMBNAILS` (16)
    /// visible top-level windows, failing soft per window so protected windows never break the batch.
    pub fn capture_window_thumbnails(
        &self,
        max_width: u16,
        max_height: u16,
    ) -> Vec<WindowThumbnailEntry> {
        if max_width == 0 || max_height == 0 {
            return Vec::new();
        }
        #[cfg(windows)]
        {
            windows_impl::capture_window_thumbnails_win32(max_width.min(1024), max_height.min(1024))
        }
        #[cfg(not(windows))]
        {
            let _ = (max_width, max_height);
            Vec::new()
        }
    }
}

/// Executes window restoration over `entries` on a short-lived helper thread bounded by `budget`
/// so a misbehaving or hung external process can never stall service shutdown past SCM's 3s cap.
/// Returns `(completed_count, finished_within_budget)`.
pub fn return_windows_bounded<F>(
    entries: Vec<(u32, SavedWindowRect)>,
    budget: Duration,
    mut restorer: F,
) -> (usize, bool)
where
    F: FnMut(u32, SavedWindowRect) + Send + 'static,
{
    if entries.is_empty() {
        return (0, true);
    }
    let completed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let completed_bg = std::sync::Arc::clone(&completed);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("vela-win-return-bounded".to_string())
        .spawn(move || {
            for (wid, rect) in entries {
                restorer(wid, rect);
                completed_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let _ = done_tx.send(());
        });
    if spawned.is_err() {
        return (0, false);
    }
    let finished = done_rx.recv_timeout(budget).is_ok();
    (
        completed.load(std::sync::atomic::Ordering::SeqCst),
        finished,
    )
}

/// Extracts a 32x32 RGBA PNG (base64-encoded) for the given window/process.
/// Returns `None` on non-Windows hosts or if the icon cannot be resolved.
pub fn extract_app_icon_png_base64(window_id: u32, pid: i32) -> Option<String> {
    #[cfg(windows)]
    {
        windows_impl::extract_app_icon_png_base64_win32(window_id, pid)
    }
    #[cfg(not(windows))]
    {
        let _ = (window_id, pid);
        None
    }
}

/// Pure-Rust icon batch deduplicator shared by `WindowManager::collect_missing_app_icons` and tests.
pub fn collect_missing_app_icons_with<F>(
    windows: &[WindowInfo],
    sent_bundle_ids: &mut HashSet<String>,
    mut extractor: F,
) -> Vec<(String, String)>
where
    F: FnMut(&WindowInfo) -> Option<String>,
{
    let mut out = Vec::new();
    let mut attempted_in_batch: HashSet<&str> = HashSet::new();

    for win in windows {
        let bundle = win.bundle_id.trim();
        if bundle.is_empty()
            || sent_bundle_ids.contains(bundle)
            || !attempted_in_batch.insert(bundle)
        {
            continue;
        }
        if let Some(png_b64) = extractor(win)
            && !png_b64.is_empty()
        {
            sent_bundle_ids.insert(bundle.to_string());
            out.push((bundle.to_string(), png_b64));
        }
    }
    out
}

/// Checks whether a window center `(cx, cy)` lies inside `monitor_rect` `(left, top, width, height)`.
pub fn is_center_in_monitor(cx: i32, cy: i32, monitor_rect: (i32, i32, i32, i32)) -> bool {
    let (l, t, w, h) = monitor_rect;
    cx >= l && cx < l + w && cy >= t && cy < t + h
}

/// Returns `true` when window dimensions `(width, height)` meet the minimum size (`>= 200x120` px)
/// to be auto-followed onto the virtual display (excluding tiny popups and tooltips).
pub fn is_auto_follow_window_size(width: i32, height: i32) -> bool {
    width >= AUTO_FOLLOW_MIN_WIDTH && height >= AUTO_FOLLOW_MIN_HEIGHT
}

fn is_auto_follow_excluded_window(win: &WindowInfo) -> bool {
    let bundle = win.bundle_id.trim().to_ascii_lowercase();
    if matches!(
        bundle.as_str(),
        "vela-win.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "searchapp.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
    ) {
        return true;
    }
    let title = win.title.trim().to_ascii_lowercase();
    if title.is_empty() {
        return true;
    }
    if bundle == "explorer.exe"
        && matches!(
            title.as_str(),
            "program manager"
                | "start"
                | "taskbar"
                | "task switching"
                | "desktop"
                | "notification center"
                | "system tray overflow window."
                | "shell_traywnd"
                | "shell_secondarytraywnd"
        )
    {
        return true;
    }
    false
}

/// Selects IDs of brand-new visible top-level windows spawned on a physical monitor that should
/// automatically follow the user onto the active virtual display.
///
/// Never steals windows unless `remote_active && local_hid_idle && has_multi_monitor_vdd` all hold,
/// and excludes already-known windows, windows already on the virtual display, `vela-win.exe`, and
/// `explorer.exe` / Windows shell trays.
pub fn select_auto_follow_window_ids(
    windows: &[WindowInfo],
    known_ids: &HashSet<u32>,
    remote_active: bool,
    local_hid_idle: bool,
    has_multi_monitor_vdd: bool,
) -> Vec<u32> {
    if !remote_active || !local_hid_idle || !has_multi_monitor_vdd {
        return Vec::new();
    }
    windows
        .iter()
        .filter(|w| {
            !known_ids.contains(&w.window_id)
                && !w.is_on_virtual_display
                && !is_auto_follow_excluded_window(w)
        })
        .map(|w| w.window_id)
        .collect()
}

/// Selects the currently activated foreground top-level window on a physical monitor when the
/// remote user clicks an existing app in the virtual display's taskbar or switches via `Alt+Tab`.
///
/// Obeys the same safety boundaries as [`select_auto_follow_window_ids`]: requires active remote
/// input, idle physical host HID, an active multi-monitor virtual display, excludes shell/system
/// and Vela windows, and honors `suppressed_return_ids` for windows explicitly sent back.
pub fn select_activated_follow_window_id(
    windows: &[WindowInfo],
    foreground_window_id: Option<u32>,
    suppressed_return_ids: &HashSet<u32>,
    remote_active: bool,
    local_hid_idle: bool,
    has_multi_monitor_vdd: bool,
) -> Option<u32> {
    if !remote_active || !local_hid_idle || !has_multi_monitor_vdd {
        return None;
    }
    let fg_id = foreground_window_id.filter(|&id| id != 0)?;
    if suppressed_return_ids.contains(&fg_id) {
        return None;
    }
    windows
        .iter()
        .find(|w| {
            w.window_id == fg_id && !w.is_on_virtual_display && !is_auto_follow_excluded_window(w)
        })
        .map(|w| w.window_id)
}

/// Returns the active foreground top-level window ID (`HWND` low 32 bits matching
/// `WindowInfo::window_id`), or `None` on non-Windows hosts or when no foreground window exists.
pub fn foreground_window_id() -> Option<u32> {
    #[cfg(windows)]
    {
        windows_impl::foreground_window_id_win32()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Checks on Windows whether a live `HWND` is eligible for auto-follow onto the virtual display
/// (visible, non-minimized, non-shell/tool window, and at least `200x120` px).
pub fn should_auto_follow_hwnd(window_id: u32) -> bool {
    #[cfg(windows)]
    {
        windows_impl::should_auto_follow_hwnd_win32(window_id)
    }
    #[cfg(not(windows))]
    {
        window_id != 0
    }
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
        was_maximized: orig.was_maximized,
    }
}

/// Computes a safe target rectangle `(left, top, width, height)` inside `primary_work_area`
/// `(left, top, width, height)` for a window evacuated from a departing virtual display.
///
/// Preserves the window's dimensions when they fit inside `primary_work_area`, clamps oversized
/// windows cleanly with a modest inset margin when space permits, and centers the resulting box
/// strictly within `primary_work_area`.
pub fn compute_evacuated_rect(
    win_rect: (i32, i32, i32, i32),
    primary_work_area: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (_wl, _wt, ww, wh) = win_rect;
    let (pl, pt, pw, ph) = primary_work_area;
    let safe_pw = pw.max(1);
    let safe_ph = ph.max(1);
    let pad = 24;
    let max_w = if safe_pw > pad * 2 + 320 {
        safe_pw - pad * 2
    } else {
        safe_pw
    };
    let max_h = if safe_ph > pad * 2 + 240 {
        safe_ph - pad * 2
    } else {
        safe_ph
    };
    let min_w = 320.min(safe_pw);
    let min_h = 240.min(safe_ph);
    let w = ww.max(min_w).min(max_w);
    let h = wh.max(min_h).min(max_h);
    let left = pl + ((safe_pw - w) / 2).max(0);
    let top = pt + ((safe_ph - h) / 2).max(0);
    (left, top, w, h)
}

/// Computes aspect-ratio-preserving thumbnail dimensions clamped to `<= max_width x max_height`
/// without upscaling small windows beyond their native size.
pub fn compute_thumbnail_dimensions(
    src_w: i32,
    src_h: i32,
    max_width: u16,
    max_height: u16,
) -> Option<(u16, u16)> {
    if src_w <= 0 || src_h <= 0 || max_width == 0 || max_height == 0 {
        return None;
    }
    let sw = f64::from(src_w);
    let sh = f64::from(src_h);
    let scale = (f64::from(max_width) / sw)
        .min(f64::from(max_height) / sh)
        .min(1.0);
    let dst_w = (sw * scale).round().clamp(1.0, f64::from(max_width)) as u16;
    let dst_h = (sh * scale).round().clamp(1.0, f64::from(max_height)) as u16;
    Some((dst_w, dst_h))
}

/// Converts top-down 32-bit BGRA pixels into RGBA8.
///
/// - When `force_opaque` is `true` (e.g. `PrintWindow` GDI captures whose alpha bytes may be 0),
///   every pixel's alpha is forced to `255`.
/// - When `force_opaque` is `false` (icons), preserves native alpha when any pixel has non-zero alpha;
///   otherwise applies `and_mask_bgra` (when provided) or promotes non-black pixels to alpha `255`.
pub fn bgra_to_rgba(bgra: &[u8], and_mask_bgra: Option<&[u8]>, force_opaque: bool) -> Vec<u8> {
    let pixel_count = bgra.len() / 4;
    let mut rgba = vec![0u8; pixel_count * 4];
    let has_native_alpha = !force_opaque && bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    let usable_mask = if !force_opaque && !has_native_alpha {
        and_mask_bgra.filter(|m| m.len() >= pixel_count * 4)
    } else {
        None
    };

    for i in 0..pixel_count {
        let p = i * 4;
        let b = bgra[p];
        let g = bgra[p + 1];
        let r = bgra[p + 2];
        let a = if force_opaque {
            255
        } else if has_native_alpha {
            bgra[p + 3]
        } else if let Some(mask) = usable_mask {
            // In Win32 icon AND masks, white (>127) means transparent and black (<=127) means opaque.
            if mask[p] > 127 { 0 } else { 255 }
        } else if r != 0 || g != 0 || b != 0 {
            255
        } else {
            0
        };
        rgba[p] = r;
        rgba[p + 1] = g;
        rgba[p + 2] = b;
        rgba[p + 3] = a;
    }
    rgba
}

/// Resizes an RGBA8 image cleanly to `(dst_w, dst_h)` using bilinear interpolation.
pub fn scale_rgba_bilinear(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u16,
    dst_h: u16,
) -> Option<Vec<u8>> {
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || rgba.len() < expected {
        return None;
    }
    if src_w == u32::from(dst_w) && src_h == u32::from(dst_h) {
        return Some(rgba[..expected].to_vec());
    }

    let dw = usize::from(dst_w);
    let dh = usize::from(dst_h);
    let sw = src_w as usize;
    let sh = src_h as usize;
    let mut out = vec![0u8; dw * dh * 4];

    for y in 0..dh {
        let fy = if dh > 1 {
            (y as f64) * ((sh - 1) as f64) / ((dh - 1) as f64)
        } else {
            0.0
        };
        let y0 = (fy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f64;

        for x in 0..dw {
            let fx = if dw > 1 {
                (x as f64) * ((sw - 1) as f64) / ((dw - 1) as f64)
            } else {
                0.0
            };
            let x0 = (fx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f64;

            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            let dst = (y * dw + x) * 4;

            for c in 0..4 {
                let top = f64::from(rgba[i00 + c]) * (1.0 - wx) + f64::from(rgba[i10 + c]) * wx;
                let bot = f64::from(rgba[i01 + c]) * (1.0 - wx) + f64::from(rgba[i11 + c]) * wx;
                let val = top * (1.0 - wy) + bot * wy;
                out[dst + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(out)
}

/// Encodes an RGBA8 pixel buffer into a compact zlib-compressed PNG byte stream using the shared
/// [`crate::png_util::encode_rgba_to_png`] encoder.
pub fn encode_rgba_png_compressed(rgba: &[u8], width: u16, height: u16) -> Option<Vec<u8>> {
    png_util::encode_rgba_to_png(rgba, u32::from(width), u32::from(height)).ok()
}

/// Encodes an RGBA8 buffer as a base64-encoded compressed PNG string.
pub fn encode_rgba_png_base64(rgba: &[u8], width: u16, height: u16) -> Option<String> {
    let png = encode_rgba_png_compressed(rgba, width, height)?;
    Some(base64::engine::general_purpose::STANDARD.encode(png))
}

/// Encodes a top-down BGRA8 thumbnail buffer as compact native Windows WIC JPEG (quality in
/// `[0.1, 1.0]`, e.g. `0.82` for displays / `0.72` for windows), falling back cleanly to opaque
/// compressed PNG on non-Windows test builds or WIC failure, and returns standard base64.
pub fn encode_bgra_thumbnail_base64(
    bgra: &[u8],
    width: u16,
    height: u16,
    jpeg_quality: f32,
) -> Option<String> {
    let stride = usize::from(width).checked_mul(4)?;
    let (bytes, _) = png_util::encode_bgra_thumbnail(
        bgra,
        u32::from(width),
        u32::from(height),
        stride,
        jpeg_quality,
    )
    .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Pure-Rust monitor thumbnail builder shared by Win32 GDI desktop capture and cross-platform tests.
///
/// Maps each active monitor to its canonical protocol `display_id` (`"virtual"`, `"primary"`, or
/// `"physical:<device_name>"`), clamps target dimensions to `<= max_width.min(960) x max_height.min(960)`
/// preserving aspect ratio without upscaling, and encodes compact WIC JPEG (`Q82`, PNG fallback
/// on non-Windows tests or WIC failure) base64 directly from BGRA pixels.
pub fn capture_display_thumbnails_with<F>(
    monitors: &[MonitorDescriptor],
    max_width: u16,
    max_height: u16,
    grabber: F,
) -> Vec<DisplayThumbnailEntry>
where
    F: FnMut(&MonitorDescriptor, u16, u16) -> Option<Vec<u8>>,
{
    capture_display_thumbnails_with_encoder(
        monitors,
        max_width,
        max_height,
        grabber,
        |bgra, w, h| {
            encode_bgra_thumbnail_base64(bgra, w, h, png_util::DISPLAY_THUMBNAIL_JPEG_QUALITY)
        },
    )
}

/// Testable monitor thumbnail builder accepting a custom BGRA -> base64 encoder hook.
pub fn capture_display_thumbnails_with_encoder<F, E>(
    monitors: &[MonitorDescriptor],
    max_width: u16,
    max_height: u16,
    mut grabber: F,
    mut encoder: E,
) -> Vec<DisplayThumbnailEntry>
where
    F: FnMut(&MonitorDescriptor, u16, u16) -> Option<Vec<u8>>,
    E: FnMut(&[u8], u16, u16) -> Option<String>,
{
    if monitors.is_empty() || max_width == 0 || max_height == 0 {
        return Vec::new();
    }
    let capped_w = max_width.min(MAX_DISPLAY_THUMBNAIL_WIDTH);
    let capped_h = max_height.min(MAX_DISPLAY_THUMBNAIL_HEIGHT);
    let targets = selectable_monitor_targets(monitors);
    let mut out = Vec::with_capacity(targets.len());

    for (display_id, mon) in targets {
        if mon.width < 16 || mon.height < 16 {
            continue;
        }
        let Some((dst_w, dst_h)) = compute_thumbnail_dimensions(
            i32::from(mon.width),
            i32::from(mon.height),
            capped_w,
            capped_h,
        ) else {
            continue;
        };
        let Some(bgra) = grabber(&mon, dst_w, dst_h) else {
            continue;
        };
        let expected_bytes = usize::from(dst_w) * usize::from(dst_h) * 4;
        if bgra.len() < expected_bytes {
            continue;
        }
        let Some(encoded_b64) = encoder(&bgra[..expected_bytes], dst_w, dst_h) else {
            continue;
        };
        out.push(DisplayThumbnailEntry {
            display_id,
            width: dst_w,
            height: dst_h,
            jpeg_base64: encoded_b64,
        });
    }
    out
}

/// Captures downscaled preview thumbnails (`DisplayThumbnailEntry`) for all active host monitors.
///
/// On Windows, blits each monitor's desktop rectangle `(left, top, width, height)` via
/// `GetDC(None)` + `StretchBlt(HALFTONE)` into `dst_w x dst_h` (`<= 512x320`), encodes compact
/// native WIC JPEG base64 (falling back cleanly to lossless opaque PNG on non-Windows tests or
/// WIC failure; decoded natively by Android `BitmapFactory` and macOS `NSImage`).
pub fn capture_display_thumbnails(
    monitors: &[MonitorDescriptor],
    max_width: u16,
    max_height: u16,
) -> Vec<DisplayThumbnailEntry> {
    if monitors.is_empty() || max_width == 0 || max_height == 0 {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        windows_impl::capture_display_thumbnails_win32(monitors, max_width, max_height)
    }
    #[cfg(not(windows))]
    {
        let _ = (monitors, max_width, max_height);
        Vec::new()
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        APP_ICON_SIZE, MAX_WINDOW_THUMBNAILS, MonitorDescriptor, SavedWindowRect, bgra_to_rgba,
        capture_display_thumbnails_with, compute_evacuated_rect, compute_pulled_rect,
        compute_thumbnail_dimensions, encode_bgra_thumbnail_base64, encode_rgba_png_base64,
        is_auto_follow_window_size, is_center_in_monitor, scale_rgba_bilinear,
    };
    use crate::png_util;
    use std::ffi::c_void;
    use std::path::Path;
    use vela_protocol::{DisplayThumbnailEntry, WindowInfo, WindowThumbnailEntry};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HALFTONE, HBITMAP,
        HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode,
        StretchBlt,
    };
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, EnumWindows, GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM, GWL_EXSTYLE, GWL_STYLE,
        GetAncestor, GetClassLongPtrW, GetClassNameW, GetForegroundWindow, GetIconInfo,
        GetShellWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2, ICONINFO, IsIconic,
        IsWindow, IsWindowVisible, IsZoomed, PW_RENDERFULLCONTENT, SMTO_ABORTIFHUNG, SW_MAXIMIZE,
        SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW,
        SetForegroundWindow, SetWindowPos, ShowWindow, ShowWindowAsync, WINDOWPLACEMENT,
        WM_GETICON, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    use windows_core::{BOOL, PCWSTR, PWSTR};

    // `user32!PrintWindow` is declared directly via Rust 2024 `unsafe extern "system"` because
    // `Win32_Storage_Xps` is not in `windows/Cargo.toml`'s feature list.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, hdc_blt: HDC, n_flags: u32) -> BOOL;
    }

    fn print_window(hwnd: HWND, hdc: HDC, flags: u32) -> bool {
        unsafe { PrintWindow(hwnd, hdc, flags).as_bool() }
    }

    // ---- RAII GDI & User32 Handle Guards (ZERO handle leaks) ----

    struct OwnedIconGuard(HICON);
    impl Drop for OwnedIconGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }

    struct ScreenDcGuard(HDC);
    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
    }

    struct MemDcGuard(HDC);
    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct SelectedObjGuard {
        dc: HDC,
        prev: HGDIOBJ,
    }
    impl SelectedObjGuard {
        fn select(dc: HDC, obj: HGDIOBJ) -> Option<Self> {
            let prev = unsafe { SelectObject(dc, obj) };
            if prev.is_invalid() {
                None
            } else {
                Some(Self { dc, prev })
            }
        }
    }
    impl Drop for SelectedObjGuard {
        fn drop(&mut self) {
            if !self.dc.is_invalid() && !self.prev.is_invalid() {
                unsafe {
                    let _ = SelectObject(self.dc, self.prev);
                }
            }
        }
    }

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

    fn is_eligible_user_window(hwnd: HWND, shell: HWND) -> bool {
        if hwnd.0.is_null() || hwnd == shell {
            return false;
        }
        if unsafe { !IsWindowVisible(hwnd).as_bool() } {
            return false;
        }
        if unsafe { GetAncestor(hwnd, GA_ROOTOWNER) } != hwnd {
            return false;
        }
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        if (style & WS_CHILD.0) != 0 {
            return false;
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
            return false;
        }
        if is_cloaked(hwnd) {
            return false;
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
                return false;
            }
        }
        true
    }

    fn process_exe_full_path(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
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
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn process_exe_info(pid: u32) -> (String, String) {
        let Some(full) = process_exe_full_path(pid) else {
            return ("Application".to_string(), format!("pid:{pid}"));
        };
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
            if !is_eligible_user_window(hwnd, ctx.shell) {
                return BOOL(1);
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

    pub fn foreground_window_id_win32() -> Option<u32> {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return None;
        }
        // Match `is_eligible_user_window` (GA_ROOTOWNER) so activating an app that has an owned
        // dialog resolves to its enumerated top-level owner window.
        let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
        let target = if root.0.is_null() { fg } else { root };
        let id = (target.0 as usize & 0xFFFF_FFFF) as u32;
        if id == 0 { None } else { Some(id) }
    }

    pub fn move_window_to_monitor(
        window_id: u32,
        target_monitor: (i32, i32, i32, i32),
    ) -> Option<SavedWindowRect> {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() {
            return None;
        }
        let was_iconic = unsafe { IsIconic(hwnd).as_bool() };
        let was_maximized = unsafe { IsZoomed(hwnd).as_bool() };
        let rect = if was_iconic || was_maximized {
            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(hwnd, &mut wp) }.is_ok() {
                wp.rcNormalPosition
            } else {
                let mut r = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
                r
            }
        } else {
            let mut r = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
            r
        };
        let orig = SavedWindowRect {
            left: rect.left,
            top: rect.top,
            width: (rect.right - rect.left).max(320),
            height: (rect.bottom - rect.top).max(240),
            was_maximized,
        };
        if was_iconic || was_maximized {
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
            if was_maximized {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        Some(orig)
    }

    pub fn restore_window_rect(window_id: u32, rect: SavedWindowRect) {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return;
        }
        unsafe {
            // Use asynchronous cross-process window APIs (`ShowWindowAsync` + `SWP_ASYNCWINDOWPOS`)
            // so a hung third-party UI thread can NEVER stall teardown or SCM service stop!
            if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let async_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                async_flags,
            );
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                async_flags,
            );
            if rect.was_maximized {
                let _ = ShowWindowAsync(hwnd, SW_MAXIMIZE);
            }
        }
    }

    pub fn evacuate_windows_from_monitor_win32(
        vdd_bounds: (i32, i32, i32, i32),
        primary_work_area: (i32, i32, i32, i32),
    ) -> usize {
        let windows = enumerate_user_windows(vdd_bounds);
        let mut evacuated = 0usize;

        for win in windows {
            if !win.is_on_virtual_display {
                continue;
            }
            let hwnd = HWND(win.window_id as usize as *mut c_void);
            if hwnd.0.is_null()
                || unsafe { !IsWindow(Some(hwnd)).as_bool() }
                || unsafe { IsIconic(hwnd).as_bool() }
            {
                continue;
            }
            let was_maximized = unsafe { IsZoomed(hwnd).as_bool() };
            let rect = if was_maximized {
                let mut wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if unsafe { GetWindowPlacement(hwnd, &mut wp) }.is_ok() {
                    wp.rcNormalPosition
                } else {
                    let mut r = RECT::default();
                    if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
                        continue;
                    }
                    r
                }
            } else {
                let mut r = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
                    continue;
                }
                r
            };

            let win_rect = (
                rect.left,
                rect.top,
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
            );
            let (new_l, new_t, new_w, new_h) = compute_evacuated_rect(win_rect, primary_work_area);

            unsafe {
                // Use asynchronous cross-process window APIs (`ShowWindowAsync` + `SWP_ASYNCWINDOWPOS`)
                // so a hung third-party UI thread can NEVER stall VDD teardown or SCM service stop!
                if was_maximized {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                }
                let async_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                // Apply twice so Per-Monitor-V2 DPI apps settle WM_DPICHANGED cleanly onto the
                // primary monitor's work area.
                let _ = SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, async_flags);
                let _ = SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, async_flags);
                if was_maximized {
                    let _ = ShowWindowAsync(hwnd, SW_MAXIMIZE);
                }
            }
            tracing::info!(
                "Evacuated stranded window '{}' (app={}, hwnd={:#x}, was_max={}) from virtual monitor {:?} to ({}, {}, {}x{})",
                win.title,
                win.bundle_id,
                win.window_id,
                was_maximized,
                vdd_bounds,
                new_l,
                new_t,
                new_w,
                new_h
            );
            evacuated += 1;
        }

        evacuated
    }

    pub fn should_auto_follow_hwnd_win32(window_id: u32) -> bool {
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() {
            return false;
        }
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return false;
        }
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return false;
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
            return false;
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
                    | "NotifyIconOverflowWindow"
                    | "TopLevelWindowForOverflowXamlIsland"
                    | "TaskListThumbnailWnd"
                    | "Xaml_WindowedPopupClass"
                    | "Windows.UI.Core.CoreWindow"
                    | "#32768"
                    | "tooltips_class32"
            ) {
                return false;
            }
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return false;
        }
        is_auto_follow_window_size(rect.right - rect.left, rect.bottom - rect.top)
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

    // ---- App Icon Extraction (`WM_GETICON` -> `GetClassLongPtrW` -> `SHGetFileInfoW`) ----

    fn send_wm_geticon(hwnd: HWND, icon_type: u32) -> Option<HICON> {
        let mut result: usize = 0;
        let ret = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(icon_type as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                50,
                Some(&mut result),
            )
        };
        if ret.0 != 0 && result != 0 {
            let hicon = HICON(result as *mut c_void);
            if !hicon.is_invalid() {
                return Some(hicon);
            }
        }
        None
    }

    fn resolve_window_hicon(hwnd: HWND, pid: u32) -> Option<(HICON, Option<OwnedIconGuard>)> {
        if !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() } {
            for icon_type in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
                if let Some(hicon) = send_wm_geticon(hwnd, icon_type) {
                    return Some((hicon, None));
                }
            }
            for idx in [GCLP_HICON, GCLP_HICONSM] {
                let raw = unsafe { GetClassLongPtrW(hwnd, idx) };
                if raw != 0 {
                    let hicon = HICON(raw as *mut c_void);
                    if !hicon.is_invalid() {
                        return Some((hicon, None));
                    }
                }
            }
        }

        // Fallback: extract shell icon directly from executable path (owned HICON -> DestroyIcon on drop).
        let exe_path = process_exe_full_path(pid)?;
        let path_w: Vec<u16> = exe_path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut shfi = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR::from_raw(path_w.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut shfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok != 0 && !shfi.hIcon.is_invalid() {
            let hicon = shfi.hIcon;
            return Some((hicon, Some(OwnedIconGuard(hicon))));
        }
        None
    }

    fn read_bitmap_top_down_bgra(hdc: HDC, hbm: HBITMAP) -> Option<(Vec<u8>, u32, u32)> {
        if hbm.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                hbm.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast()),
            )
        };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let w = bm.bmWidth as u32;
        let h = bm.bmHeight as u32;
        let total = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; total];
        let lines = unsafe {
            GetDIBits(
                hdc,
                hbm,
                0,
                h,
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            return None;
        }
        Some((bgra, w, h))
    }

    pub fn extract_app_icon_png_base64_win32(window_id: u32, pid: i32) -> Option<String> {
        let hwnd = HWND(window_id as usize as *mut c_void);
        let pid_u32 = u32::try_from(pid).unwrap_or(0);
        let (hicon, _owned_icon_guard) = resolve_window_hicon(hwnd, pid_u32)?;

        let mut icon_info = ICONINFO::default();
        unsafe { GetIconInfo(hicon, &mut icon_info) }.ok()?;
        let _color_guard = BitmapGuard(icon_info.hbmColor);
        let _mask_guard = BitmapGuard(icon_info.hbmMask);

        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return None;
        }
        let _dc_guard = ScreenDcGuard(screen_dc);

        let (rgba, src_w, src_h) = if !icon_info.hbmColor.is_invalid() {
            let (color_bgra, w, h) = read_bitmap_top_down_bgra(screen_dc, icon_info.hbmColor)?;
            let mask_bgra = if !icon_info.hbmMask.is_invalid() {
                read_bitmap_top_down_bgra(screen_dc, icon_info.hbmMask)
                    .filter(|(_, mw, mh)| *mw == w && *mh == h)
                    .map(|(buf, _, _)| buf)
            } else {
                None
            };
            let rgba = bgra_to_rgba(&color_bgra, mask_bgra.as_deref(), false);
            (rgba, w, h)
        } else if !icon_info.hbmMask.is_invalid() {
            let (buf, w, full_h) = read_bitmap_top_down_bgra(screen_dc, icon_info.hbmMask)?;
            if full_h < 2 {
                return None;
            }
            let h = full_h / 2;
            let plane_bytes = (w as usize) * (h as usize) * 4;
            if buf.len() < plane_bytes * 2 {
                return None;
            }
            let and_plane = &buf[..plane_bytes];
            let xor_plane = &buf[plane_bytes..plane_bytes * 2];
            let mut rgba = vec![0u8; plane_bytes];
            for idx in 0..(w as usize * h as usize) {
                let p = idx * 4;
                let and_white = and_plane[p] > 127;
                let xor_white = xor_plane[p] > 127;
                match (and_white, xor_white) {
                    (false, false) => rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 255]),
                    (false, true) => rgba[p..p + 4].copy_from_slice(&[255, 255, 255, 255]),
                    (true, true) => rgba[p..p + 4].copy_from_slice(&[64, 64, 64, 220]),
                    (true, false) => rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 0]),
                }
            }
            (rgba, w, h)
        } else {
            return None;
        };

        let resized = scale_rgba_bilinear(&rgba, src_w, src_h, APP_ICON_SIZE, APP_ICON_SIZE)?;
        encode_rgba_png_base64(&resized, APP_ICON_SIZE, APP_ICON_SIZE)
    }

    // ---- Window & Display Thumbnails (`HALFTONE` `StretchBlt` + compressed PNG) ----

    #[allow(clippy::too_many_arguments)]
    fn stretch_blt_to_top_down_bgra(
        ref_dc: HDC,
        src_dc: HDC,
        src_left: i32,
        src_top: i32,
        src_w: i32,
        src_h: i32,
        dst_w: u16,
        dst_h: u16,
    ) -> Option<Vec<u8>> {
        if src_w <= 0 || src_h <= 0 || dst_w == 0 || dst_h == 0 {
            return None;
        }
        let dst_dc = unsafe { CreateCompatibleDC(Some(ref_dc)) };
        if dst_dc.is_invalid() {
            return None;
        }
        let _dst_dc_guard = MemDcGuard(dst_dc);

        let dst_bmp = unsafe { CreateCompatibleBitmap(ref_dc, i32::from(dst_w), i32::from(dst_h)) };
        if dst_bmp.is_invalid() {
            return None;
        }
        let _dst_bmp_guard = BitmapGuard(dst_bmp);

        {
            let _dst_sel = SelectedObjGuard::select(dst_dc, dst_bmp.into())?;
            unsafe {
                let _ = SetStretchBltMode(dst_dc, HALFTONE);
                let _ = SetBrushOrgEx(dst_dc, 0, 0, None);
            }
            let stretched = unsafe {
                StretchBlt(
                    dst_dc,
                    0,
                    0,
                    i32::from(dst_w),
                    i32::from(dst_h),
                    Some(src_dc),
                    src_left,
                    src_top,
                    src_w,
                    src_h,
                    SRCCOPY,
                )
                .as_bool()
            };
            if !stretched {
                return None;
            }
        } // `_dst_sel` restores previous bitmap before `GetDIBits` per MSDN requirement.

        let total = usize::from(dst_w) * usize::from(dst_h) * 4;
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: i32::from(dst_w),
                biHeight: -i32::from(dst_h), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; total];
        let lines = unsafe {
            GetDIBits(
                dst_dc,
                dst_bmp,
                0,
                u32::from(dst_h),
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            return None;
        }
        Some(bgra)
    }

    fn capture_single_window_thumbnail(
        hwnd: HWND,
        screen_dc: HDC,
        max_width: u16,
        max_height: u16,
    ) -> Option<WindowThumbnailEntry> {
        if unsafe { IsIconic(hwnd).as_bool() } {
            return None;
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
        let src_w = rect.right - rect.left;
        let src_h = rect.bottom - rect.top;
        if src_w < 16 || src_h < 16 {
            return None;
        }
        let (dst_w, dst_h) = compute_thumbnail_dimensions(src_w, src_h, max_width, max_height)?;

        let src_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if src_dc.is_invalid() {
            return None;
        }
        let _src_dc_guard = MemDcGuard(src_dc);

        let src_bmp = unsafe { CreateCompatibleBitmap(screen_dc, src_w, src_h) };
        if src_bmp.is_invalid() {
            return None;
        }
        let _src_bmp_guard = BitmapGuard(src_bmp);
        let _src_sel = SelectedObjGuard::select(src_dc, src_bmp.into())?;

        // Render full DWM content (falls back to flags=0 for legacy non-DWM windows).
        let printed =
            print_window(hwnd, src_dc, PW_RENDERFULLCONTENT) || print_window(hwnd, src_dc, 0);
        if !printed {
            return None;
        }

        let bgra =
            stretch_blt_to_top_down_bgra(screen_dc, src_dc, 0, 0, src_w, src_h, dst_w, dst_h)?;
        let thumb_b64 = encode_bgra_thumbnail_base64(
            &bgra,
            dst_w,
            dst_h,
            png_util::WINDOW_THUMBNAIL_JPEG_QUALITY,
        )?;
        Some(WindowThumbnailEntry {
            window_id: (hwnd.0 as usize & 0xFFFF_FFFF) as u32,
            width: dst_w,
            height: dst_h,
            jpeg_base64: thumb_b64,
        })
    }

    pub fn capture_display_thumbnails_win32(
        monitors: &[MonitorDescriptor],
        max_width: u16,
        max_height: u16,
    ) -> Vec<DisplayThumbnailEntry> {
        if crate::service::is_running_as_system() {
            let _ = crate::lock_screen::switch_current_thread_to_input_desktop();
        }
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return Vec::new();
        }
        let _dc_guard = ScreenDcGuard(screen_dc);

        capture_display_thumbnails_with(monitors, max_width, max_height, |mon, dst_w, dst_h| {
            stretch_blt_to_top_down_bgra(
                screen_dc,
                screen_dc,
                mon.left,
                mon.top,
                i32::from(mon.width),
                i32::from(mon.height),
                dst_w,
                dst_h,
            )
        })
    }

    pub fn capture_window_thumbnails_win32(
        max_width: u16,
        max_height: u16,
    ) -> Vec<WindowThumbnailEntry> {
        struct EnumCtx {
            shell: HWND,
            hwnds: Vec<HWND>,
        }

        unsafe extern "system" fn collect_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
            if ctx.hwnds.len() >= MAX_WINDOW_THUMBNAILS * 2 {
                return BOOL(0);
            }
            if !is_eligible_user_window(hwnd, ctx.shell) {
                return BOOL(1);
            }
            let mut title_buf = [0u16; 64];
            if unsafe { GetWindowTextW(hwnd, &mut title_buf) } <= 0 {
                return BOOL(1);
            }
            ctx.hwnds.push(hwnd);
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            shell: unsafe { GetShellWindow() },
            hwnds: Vec::new(),
        };
        let ptr = (&raw mut ctx) as isize;
        let _ = unsafe { EnumWindows(Some(collect_cb), LPARAM(ptr)) };

        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return Vec::new();
        }
        let _dc_guard = ScreenDcGuard(screen_dc);

        let mut thumbnails = Vec::with_capacity(MAX_WINDOW_THUMBNAILS);
        for hwnd in ctx.hwnds {
            if thumbnails.len() >= MAX_WINDOW_THUMBNAILS {
                break;
            }
            // Fail-soft per window so one DRM/protected window never breaks the batch.
            if let Some(entry) =
                capture_single_window_thumbnail(hwnd, screen_dc, max_width, max_height)
            {
                thumbnails.push(entry);
            }
        }
        thumbnails
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read as _;

    #[test]
    fn pull_rect_centers_and_clamps_to_target_monitor() {
        let huge = SavedWindowRect {
            left: 100,
            top: 100,
            width: 3000,
            height: 2000,
            was_maximized: true,
        };
        let dst = compute_pulled_rect(huge, (1920, 0, 1920, 1080));
        assert!(dst.was_maximized);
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

    #[test]
    fn computes_aspect_preserving_thumbnail_dimensions_without_upscaling() {
        assert_eq!(
            compute_thumbnail_dimensions(1920, 1080, 320, 240),
            Some((320, 180))
        );
        assert_eq!(
            compute_thumbnail_dimensions(600, 1200, 320, 240),
            Some((120, 240))
        );
        assert_eq!(
            compute_thumbnail_dimensions(160, 120, 320, 240),
            Some((160, 120))
        );
        assert_eq!(compute_thumbnail_dimensions(0, 100, 320, 240), None);
        assert_eq!(compute_thumbnail_dimensions(100, 100, 0, 240), None);
    }

    #[test]
    fn bgra_conversion_handles_native_alpha_mask_and_opaque_thumbnails() {
        // Native alpha preserved: BGRA (10, 20, 30, 128) -> RGBA (30, 20, 10, 128).
        let native = bgra_to_rgba(&[10, 20, 30, 128, 0, 0, 0, 0], None, false);
        assert_eq!(native, vec![30, 20, 10, 128, 0, 0, 0, 0]);

        // Legacy zero-alpha icon with AND mask: black pixel opaque (mask=0), white mask pixel transparent (mask=255).
        let legacy_bgra = [0, 0, 0, 0, 10, 20, 30, 0];
        let mask = [0, 0, 0, 0, 255, 255, 255, 0];
        let masked = bgra_to_rgba(&legacy_bgra, Some(&mask), false);
        assert_eq!(masked, vec![0, 0, 0, 255, 30, 20, 10, 0]);

        // Window thumbnail capture forces alpha = 255 even when GDI leaves alpha = 0.
        let thumb = bgra_to_rgba(&[5, 15, 25, 0], None, true);
        assert_eq!(thumb, vec![25, 15, 5, 255]);
    }

    #[test]
    fn encodes_compressed_zlib_png_with_valid_signature_chunks_and_payload() {
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for (idx, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (idx % 256) as u8;
            px[1] = ((idx / 32) * 8) as u8;
            px[2] = 200;
            px[3] = 255;
        }
        let png = encode_rgba_png_compressed(&rgba, 32, 32).unwrap();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        // Verify IHDR width/height = 32x32, RGBA8.
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 32);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 32);
        assert_eq!(png[24], 8);
        assert_eq!(png[25], 6);

        // Extract IDAT chunk and verify zlib stream decompresses cleanly to 32 * (1 + 32*4) bytes.
        let idat_offset = 8 + 4 + 4 + 13 + 4;
        let idat_len =
            u32::from_be_bytes(png[idat_offset..idat_offset + 4].try_into().unwrap()) as usize;
        assert_eq!(&png[idat_offset + 4..idat_offset + 8], b"IDAT");
        let idat_data = &png[idat_offset + 8..idat_offset + 8 + idat_len];
        assert!(
            idat_len < rgba.len(),
            "expected zlib compression to shrink PNG"
        );

        let mut raw = Vec::new();
        ZlibDecoder::new(idat_data).read_to_end(&mut raw).unwrap();
        assert_eq!(raw.len(), 32 * (1 + 32 * 4));
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

        // Verify base64 roundtrip.
        let b64 = encode_rgba_png_base64(&rgba, 32, 32).unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(decoded, png);
    }

    #[test]
    fn bilinear_scaler_normalizes_icon_dimensions_to_32x32() {
        let src = vec![0x80u8; 64 * 64 * 4];
        let dst = scale_rgba_bilinear(&src, 64, 64, APP_ICON_SIZE, APP_ICON_SIZE).unwrap();
        assert_eq!(dst.len(), 32 * 32 * 4);
        assert!(dst.iter().all(|&b| b == 0x80));
    }

    #[test]
    fn collect_missing_app_icons_deduplicates_seen_and_same_batch_bundles() {
        let make_win = |id: u32, bundle: &str| WindowInfo {
            window_id: id,
            pid: id as i32,
            app_name: bundle.to_string(),
            bundle_id: bundle.to_string(),
            title: format!("Window {id}"),
            display_index: 0,
            is_on_virtual_display: true,
        };

        let windows = vec![
            make_win(1, "code.exe"),
            make_win(2, "code.exe"), // duplicate in same batch
            make_win(3, "chrome.exe"),
            make_win(4, "failed.exe"), // extractor returns None -> not marked sent
            make_win(5, ""),
        ];

        let mut sent = HashSet::new();
        sent.insert("chrome.exe".to_string());

        let mut calls = 0usize;
        let icons = collect_missing_app_icons_with(&windows, &mut sent, |w| {
            calls += 1;
            if w.bundle_id == "failed.exe" {
                None
            } else {
                Some(format!("png-for-{}", w.bundle_id))
            }
        });

        assert_eq!(calls, 2); // code.exe (once) + failed.exe (once); chrome.exe already sent
        assert_eq!(
            icons,
            vec![("code.exe".to_string(), "png-for-code.exe".to_string())]
        );
        assert!(sent.contains("code.exe"));
        assert!(!sent.contains("failed.exe"));

        // Second pass skips code.exe and chrome.exe completely.
        let icons2 = collect_missing_app_icons_with(&windows, &mut sent, |w| {
            Some(format!("retry-{}", w.bundle_id))
        });
        assert_eq!(
            icons2,
            vec![("failed.exe".to_string(), "retry-failed.exe".to_string())]
        );
    }

    #[test]
    fn select_auto_follow_filters_known_virtual_shell_and_guards_local_hid() {
        let mk = |id: u32, bundle: &str, title: &str, on_vdd: bool| WindowInfo {
            window_id: id,
            pid: id as i32,
            app_name: bundle.to_string(),
            bundle_id: bundle.to_string(),
            title: title.to_string(),
            display_index: u8::from(!on_vdd),
            is_on_virtual_display: on_vdd,
        };

        let windows = vec![
            mk(1, "code.exe", "Existing VS Code", false), // already known
            mk(2, "notepad.exe", "Already on VDD", true), // already on virtual display
            mk(3, "vela-win.exe", "Vela Host", false),    // Vela host excluded
            mk(4, "explorer.exe", "Program Manager", false), // shell desktop excluded
            mk(5, "explorer.exe", "Taskbar", false),      // shell tray excluded
            mk(6, "ShellExperienceHost.exe", "Jump List", false), // shell host excluded
            mk(7, "chrome.exe", "New Browser Window", false), // brand-new user window!
            mk(8, "explorer.exe", "Downloads - File Explorer", false), // real Explorer folder!
        ];
        let mut known = HashSet::new();
        known.insert(1);

        // Must never pull if remote is inactive, human HID is active, or no multi-monitor VDD
        assert!(select_auto_follow_window_ids(&windows, &known, false, true, true).is_empty());
        assert!(select_auto_follow_window_ids(&windows, &known, true, false, true).is_empty());
        assert!(select_auto_follow_window_ids(&windows, &known, true, true, false).is_empty());

        // When all 3 guards hold, pulls only brand-new physical-monitor user windows (7 and 8)
        assert_eq!(
            select_auto_follow_window_ids(&windows, &known, true, true, true),
            vec![7, 8]
        );

        // Popup size filter rejects < 200x120 px
        assert!(!is_auto_follow_window_size(199, 120));
        assert!(!is_auto_follow_window_size(200, 119));
        assert!(is_auto_follow_window_size(200, 120));
        assert!(is_auto_follow_window_size(1280, 720));
    }

    #[test]
    fn select_activated_follow_pulls_existing_primary_window_and_respects_suppression_and_guards() {
        let mk = |id: u32, bundle: &str, title: &str, on_vdd: bool| WindowInfo {
            window_id: id,
            pid: id as i32,
            app_name: bundle.to_string(),
            bundle_id: bundle.to_string(),
            title: title.to_string(),
            display_index: u8::from(!on_vdd),
            is_on_virtual_display: on_vdd,
        };

        let windows = vec![
            mk(10, "code.exe", "Existing VS Code on Primary", false),
            mk(11, "notepad.exe", "Already on Virtual Display", true),
            mk(12, "vela-win.exe", "Vela Host", false),
            mk(13, "explorer.exe", "Taskbar", false),
        ];
        let empty = HashSet::new();

        // Clicking an existing primary-monitor window in the virtual taskbar activates it -> pull!
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(10), &empty, true, true, true),
            Some(10)
        );
        // Guards: must never pull if remote inactive, local HID active, or no VDD.
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(10), &empty, false, true, true),
            None
        );
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(10), &empty, true, false, true),
            None
        );
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(10), &empty, true, true, false),
            None
        );
        // Already on virtual display or excluded shell/host windows -> never re-pulled.
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(11), &empty, true, true, true),
            None
        );
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(12), &empty, true, true, true),
            None
        );
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(13), &empty, true, true, true),
            None
        );
        // Explicitly returned window stays suppressed while still foreground.
        let mut suppressed = HashSet::new();
        suppressed.insert(10);
        assert_eq!(
            select_activated_follow_window_id(&windows, Some(10), &suppressed, true, true, true),
            None
        );
    }

    #[test]
    fn capture_display_thumbnails_maps_canonical_ids_clamps_512x320_and_forces_opaque_png() {
        let secondary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "Secondary HDMI".into(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let virtual_mon = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 0,
            width: 2560,
            height: 1600,
            scale: 2,
            refresh_hz: 120,
        };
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
            refresh_hz: 144,
        };
        let monitors = [secondary, virtual_mon, primary];

        // Request oversized 1600x1600 -> clamped to 960x960 max bounds while preserving aspect.
        let entries = capture_display_thumbnails_with(&monitors, 1600, 1600, |mon, dw, dh| {
            if mon.device_name == r"\\.\DISPLAY3" {
                // Verify fail-soft per monitor: if one monitor blt fails, others still succeed.
                return None;
            }
            // Emit BGRA with alpha=0 to verify force_opaque=true sets alpha=255 in PNG output.
            let mut bgra = vec![0u8; usize::from(dw) * usize::from(dh) * 4];
            for px in bgra.as_chunks_mut::<4>().0 {
                px[0] = 0x10; // B
                px[1] = 0x20; // G
                px[2] = 0x30; // R
                px[3] = 0x00; // A (0 from GDI)
            }
            Some(bgra)
        });

        assert_eq!(entries.len(), 2);
        // 1st: virtual 2560x1600 (16:10) fits exactly 960x600.
        assert_eq!(entries[0].display_id, "virtual");
        assert_eq!((entries[0].width, entries[0].height), (960, 600));
        // 2nd: primary 3840x2160 (16:9) inside 960x960 -> 960x540.
        assert_eq!(entries[1].display_id, "primary");
        assert_eq!((entries[1].width, entries[1].height), (960, 540));

        // Decode thumbnail bytes: compact JPEG (Q82) on Windows WIC, lossless opaque PNG fallback
        // on non-Windows CI/test builds.
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&entries[0].jpeg_base64)
            .expect("valid base64");
        #[cfg(windows)]
        {
            assert!(
                png_util::is_valid_jpeg_bytes(&decoded),
                "Windows WIC display thumbnail must be compact JPEG"
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(&decoded[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
            let idat_offset = 8 + 4 + 4 + 13 + 4;
            let idat_len =
                u32::from_be_bytes(decoded[idat_offset..idat_offset + 4].try_into().unwrap())
                    as usize;
            let mut raw = Vec::new();
            ZlibDecoder::new(&decoded[idat_offset + 8..idat_offset + 8 + idat_len])
                .read_to_end(&mut raw)
                .unwrap();
            assert_eq!(raw.len(), 600 * (1 + 960 * 4));
            // Filter byte 1 (Sub) followed by first pixel RGBA [0x30, 0x20, 0x10, 0xFF].
            assert_eq!(&raw[1..5], &[0x30, 0x20, 0x10, 0xFF]);
        }

        // Also verify secondary physical ID mapping when all monitors succeed at 384x240.
        let all_three = capture_display_thumbnails_with(&monitors, 384, 240, |_mon, dw, dh| {
            Some(vec![128u8; usize::from(dw) * usize::from(dh) * 4])
        });
        assert_eq!(all_three.len(), 3);
        assert_eq!(all_three[0].display_id, "virtual");
        assert_eq!((all_three[0].width, all_three[0].height), (384, 240));
        assert_eq!(all_three[1].display_id, "primary");
        assert_eq!((all_three[1].width, all_three[1].height), (384, 216));
        assert_eq!(all_three[2].display_id, r"physical:\\.\DISPLAY3");
        assert_eq!((all_three[2].width, all_three[2].height), (384, 216));

        assert!(capture_display_thumbnails_with(&monitors, 0, 240, |_, _, _| None).is_empty());
    }

    #[test]
    fn return_windows_bounded_completes_under_budget_even_with_hung_external_window() {
        use std::time::Instant;

        // Verify SWP_ASYNCWINDOWPOS bit (0x4000) is always enabled for window restore.
        assert_ne!(RESTORE_WINDOW_POS_FLAGS_BITS & 0x4000, 0);

        let rect = SavedWindowRect {
            left: 100,
            top: 100,
            width: 800,
            height: 600,
            was_maximized: false,
        };
        let entries = vec![(1, rect), (2, rect)];

        // Simulate a completely hung external process blocking window #2 for 5 seconds.
        let t0 = Instant::now();
        let (done_count, finished_in_time) =
            return_windows_bounded(entries, Duration::from_millis(120), |wid, _| {
                if wid == 2 {
                    std::thread::sleep(Duration::from_secs(5));
                }
            });
        let elapsed = t0.elapsed();
        assert!(!finished_in_time);
        assert_eq!(done_count, 1);
        assert!(
            elapsed < Duration::from_millis(600),
            "bounded window return must abort wait well below 3s SCM shutdown cap (took {elapsed:?})"
        );
    }

    #[test]
    fn display_thumbnails_prefer_compact_jpeg_and_fall_back_cleanly_to_png() {
        let primary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "Primary".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let monitors = [primary];

        // Build noisy high-entropy BGRA pixels where lossless PNG is large (>15 KB at 160x90)
        // whereas compact JPEG is tiny (~1-2 KB).
        let make_noisy_bgra = |dw: u16, dh: u16| -> Vec<u8> {
            let mut bgra = vec![0u8; usize::from(dw) * usize::from(dh) * 4];
            let mut state = 0x1234_5678u32;
            for px in bgra.as_chunks_mut::<4>().0 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                px[0] = (state >> 24) as u8;
                px[1] = (state >> 16) as u8;
                px[2] = (state >> 8) as u8;
                px[3] = 0;
            }
            bgra
        };

        // 1. Compact JPEG encoder path produces valid JPEG SOI/EOI and dramatically smaller base64
        //    than lossless PNG fallback.
        let fake_compact_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9];
        let jpeg_entries = capture_display_thumbnails_with_encoder(
            &monitors,
            160,
            90,
            |_, dw, dh| Some(make_noisy_bgra(dw, dh)),
            |bgra, dw, dh| {
                let (bytes, fmt) = png_util::encode_bgra_thumbnail_with(
                    bgra,
                    u32::from(dw),
                    u32::from(dh),
                    usize::from(dw) * 4,
                    png_util::DISPLAY_THUMBNAIL_JPEG_QUALITY,
                    |_, _, _, _, _| Ok(fake_compact_jpeg.clone()),
                )
                .ok()?;
                assert_eq!(fmt, png_util::ThumbnailImageFormat::Jpeg);
                Some(base64::engine::general_purpose::STANDARD.encode(bytes))
            },
        );
        assert_eq!(jpeg_entries.len(), 1);
        let decoded_jpeg = base64::engine::general_purpose::STANDARD
            .decode(&jpeg_entries[0].jpeg_base64)
            .unwrap();
        assert!(png_util::is_valid_jpeg_bytes(&decoded_jpeg));

        // 2. WIC failure falls back cleanly to lossless PNG (strictly larger than compact JPEG).
        let fallback_entries = capture_display_thumbnails_with_encoder(
            &monitors,
            160,
            90,
            |_, dw, dh| Some(make_noisy_bgra(dw, dh)),
            |bgra, dw, dh| {
                let (bytes, fmt) = png_util::encode_bgra_thumbnail_with(
                    bgra,
                    u32::from(dw),
                    u32::from(dh),
                    usize::from(dw) * 4,
                    png_util::WINDOW_THUMBNAIL_JPEG_QUALITY,
                    |_, _, _, _, _| anyhow::bail!("WIC unavailable"),
                )
                .ok()?;
                assert_eq!(fmt, png_util::ThumbnailImageFormat::PngFallback);
                Some(base64::engine::general_purpose::STANDARD.encode(bytes))
            },
        );
        assert_eq!(fallback_entries.len(), 1);
        let decoded_png = base64::engine::general_purpose::STANDARD
            .decode(&fallback_entries[0].jpeg_base64)
            .unwrap();
        assert_eq!(&decoded_png[..8], &png_util::PNG_SIGNATURE);
        assert!(
            jpeg_entries[0].jpeg_base64.len() * 5 < fallback_entries[0].jpeg_base64.len(),
            "compact JPEG base64 must stay 5x+ smaller than lossless PNG"
        );
    }

    #[test]
    fn compute_evacuated_rect_clamps_and_centers_within_primary_work_area() {
        // Normal window on virtual display (e.g. 1200x800) preserves exact size and centers in 1920x1040 work area.
        let work = (0, 0, 1920, 1040);
        let r1 = compute_evacuated_rect((3840, 200, 1200, 800), work);
        assert_eq!(r1, (360, 120, 1200, 800));
        assert!(r1.0 >= work.0 && r1.0 + r1.2 <= work.0 + work.2);
        assert!(r1.1 >= work.1 && r1.1 + r1.3 <= work.1 + work.3);

        // Oversized tablet window (2960x1848 from Tab S9 Ultra) clamps cleanly inside primary work area.
        let r2 = compute_evacuated_rect((1920, 0, 2960, 1848), work);
        assert_eq!(r2, (24, 24, 1872, 992));
        assert!(r2.0 >= work.0 && r2.0 + r2.2 <= work.0 + work.2);
        assert!(r2.1 >= work.1 && r2.1 + r2.3 <= work.1 + work.3);

        // Offset work area (e.g. top taskbar at y=40, left offset -1920) stays strictly inside.
        let offset_work = (-1920, 40, 1920, 1000);
        let r3 = compute_evacuated_rect((5000, 3000, 2400, 1600), offset_work);
        assert!(r3.0 >= offset_work.0 && r3.0 + r3.2 <= offset_work.0 + offset_work.2);
        assert!(r3.1 >= offset_work.1 && r3.1 + r3.3 <= offset_work.1 + offset_work.3);

        // Tiny degenerate work area never panics or overflows.
        let tiny_work = (10, 20, 280, 180);
        let r4 = compute_evacuated_rect((4000, 0, 1000, 800), tiny_work);
        assert_eq!(r4, (10, 20, 280, 180));
    }
}
