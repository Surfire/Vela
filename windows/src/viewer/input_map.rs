//! Cross-platform pure-Rust input translation for Windows Desktop Viewer:
//! - Win32 Virtual-Key (`VK_*`) -> Vela ANSI `mac_keycode` + `MacModifiers` (complete round-trip
//!   with `windows/src/keymap.rs` AND clean Windows -> macOS ergonomics)
//! - Aspect-fitted letterbox canvas coordinate mapping (`canvas_px -> (x_norm, y_norm)`)
//! - 8ms (120Hz) pointer-move coalescing helper
//! - Windows mouse wheel (`WHEEL_DELTA = 120`) -> Vela scroll delta normalization
//! - Viewer hotkeys (`F11` / `Ctrl+Alt+F` fullscreen, `Ctrl+Alt+1..4` / `Ctrl+Alt+Tab` host switch)

use crate::keymap::{mac_modifiers, vk};
use std::time::{Duration, Instant};

/// Canonical shortcut hint displaying both local fullscreen hotkeys.
pub const FULLSCREEN_SHORTCUT_HINT: &str = "F11 / Ctrl+Alt+F";

/// Canonical shortcut hint for opt-in FPS raw relative mouse capture toggle/release.
pub const RAW_MOUSE_SHORTCUT_HINT: &str = "Ctrl+Alt+M";

/// Canonical shortcut hint for cycling connected host tabs.
pub const HOST_SWITCH_CYCLE_HINT: &str = "Ctrl+Alt+Tab";

/// Returns the `Ctrl+Alt+1..4` (or compact `1..4`) shortcut badge label for a connected host tab
/// at `tab_index` (0-based) when `total_tabs > 1` (parity with macOS `⌘1..4` multi-host badges).
///
/// Single-host sessions (`total_tabs <= 1`) and indices `>= 4` return `None`.
pub const fn host_tab_shortcut_label(
    tab_index: usize,
    total_tabs: usize,
    compact: bool,
) -> Option<&'static str> {
    if total_tabs <= 1 {
        return None;
    }
    match (tab_index, compact) {
        (0, false) => Some("Ctrl+Alt+1"),
        (1, false) => Some("Ctrl+Alt+2"),
        (2, false) => Some("Ctrl+Alt+3"),
        (3, false) => Some("Ctrl+Alt+4"),
        (0, true) => Some("1"),
        (1, true) => Some("2"),
        (2, true) => Some("3"),
        (3, true) => Some("4"),
        _ => None,
    }
}

/// Local Desktop Viewer hotkey recognized before forwarding to the remote host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerShortcut {
    ToggleFullScreen,
    SwitchHostTab(usize),
    CycleHostTab { forward: bool },
}

/// Evaluates whether a Windows key-down (`vk_code`, `ctrl`, `alt`, `shift`, `win`) is a local
/// Desktop Viewer hotkey (`F11` fullscreen, `Ctrl+Alt+F` fullscreen, `Ctrl+Alt+1..4` / `Ctrl+Alt+Tab`
/// multi-host switch when `connected_slot_count > 1`).
pub fn match_viewer_shortcut(
    vk_code: u16,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    connected_slot_count: usize,
) -> Option<ViewerShortcut> {
    if win {
        return None;
    }
    // `Ctrl+Alt+F` toggles full screen universally (never conflicts with remote apps like F11 in IDE/browser
    // unless bare F11 is pressed? Wait: bare F11 with no modifiers is standard Windows fullscreen toggle,
    // and users can also press Ctrl+Alt+F!).
    if ctrl && alt && !shift && vk_code == b'F' as u16 {
        return Some(ViewerShortcut::ToggleFullScreen);
    }
    if !ctrl && !alt && !shift && vk_code == vk::F11 {
        return Some(ViewerShortcut::ToggleFullScreen);
    }
    if connected_slot_count > 1 && ctrl && alt {
        if !shift && (b'1' as u16..=b'4' as u16).contains(&vk_code) {
            return Some(ViewerShortcut::SwitchHostTab(
                (vk_code - b'0' as u16) as usize,
            ));
        }
        if vk_code == vk::TAB {
            return Some(ViewerShortcut::CycleHostTab { forward: !shift });
        }
    }
    None
}

/// Translates a Windows Virtual-Key (`VK_*`, distinguishing left/right modifiers and numpad Enter)
/// into the canonical Vela ANSI `mac_keycode`.
pub fn vk_to_mac_keycode(vk_code: u16, is_extended: bool) -> Option<u16> {
    let code = match vk_code {
        // Letters A-Z
        x if x == b'A' as u16 => 0,
        x if x == b'S' as u16 => 1,
        x if x == b'D' as u16 => 2,
        x if x == b'F' as u16 => 3,
        x if x == b'H' as u16 => 4,
        x if x == b'G' as u16 => 5,
        x if x == b'Z' as u16 => 6,
        x if x == b'X' as u16 => 7,
        x if x == b'C' as u16 => 8,
        x if x == b'V' as u16 => 9,
        x if x == b'B' as u16 => 11,
        x if x == b'Q' as u16 => 12,
        x if x == b'W' as u16 => 13,
        x if x == b'E' as u16 => 14,
        x if x == b'R' as u16 => 15,
        x if x == b'Y' as u16 => 16,
        x if x == b'T' as u16 => 17,
        x if x == b'O' as u16 => 31,
        x if x == b'U' as u16 => 32,
        x if x == b'I' as u16 => 34,
        x if x == b'P' as u16 => 35,
        x if x == b'L' as u16 => 37,
        x if x == b'J' as u16 => 38,
        x if x == b'K' as u16 => 40,
        x if x == b'N' as u16 => 45,
        x if x == b'M' as u16 => 46,

        // Digits 0-9
        x if x == b'0' as u16 => 29,
        x if x == b'1' as u16 => 18,
        x if x == b'2' as u16 => 19,
        x if x == b'3' as u16 => 20,
        x if x == b'4' as u16 => 21,
        x if x == b'5' as u16 => 23,
        x if x == b'6' as u16 => 22,
        x if x == b'7' as u16 => 26,
        x if x == b'8' as u16 => 28,
        x if x == b'9' as u16 => 25,

        // Numpad 0-9 (0x60..=0x69 -> map cleanly to standard digit keys when NumLock is on)
        0x60 => 29,
        0x61 => 18,
        0x62 => 19,
        0x63 => 20,
        0x64 => 21,
        0x65 => 23,
        0x66 => 22,
        0x67 => 26,
        0x68 => 28,
        0x69 => 25,

        // OEM Punctuation
        vk::OEM_PLUS => 24,
        vk::OEM_MINUS => 27,
        vk::OEM_6 => 30,
        vk::OEM_4 => 33,
        vk::OEM_7 => 39,
        vk::OEM_1 => 41,
        vk::OEM_5 => 42,
        vk::OEM_COMMA => 43,
        vk::OEM_2 => 44,
        vk::OEM_PERIOD => 47,
        vk::OEM_3 => 50,

        // Control & editing keys
        vk::RETURN => {
            if is_extended {
                76
            } else {
                36
            }
        }
        vk::TAB => 48,
        vk::SPACE => 49,
        vk::BACK => 51,
        vk::ESCAPE => 53,
        vk::CAPITAL => 57,
        vk::HOME => 115,
        vk::PRIOR => 116,
        vk::DELETE => 117,
        vk::END => 119,
        vk::NEXT => 121,
        vk::LEFT => 123,
        vk::RIGHT => 124,
        vk::DOWN => 125,
        vk::UP => 126,

        // Modifier keys (resolve generic VK_SHIFT/CONTROL/MENU using extended flag)
        vk::RWIN => 54,
        vk::LWIN => 55,
        vk::LSHIFT => 56,
        vk::RSHIFT => 60,
        vk::SHIFT => {
            if is_extended {
                60
            } else {
                56
            }
        }
        vk::LMENU => 58,
        vk::RMENU => 61,
        vk::MENU => {
            if is_extended {
                61
            } else {
                58
            }
        }
        vk::LCONTROL => 59,
        vk::RCONTROL => 62,
        vk::CONTROL => {
            if is_extended {
                62
            } else {
                59
            }
        }

        // Function keys F1-F12
        vk::F1 => 122,
        vk::F2 => 120,
        vk::F3 => 99,
        vk::F4 => 118,
        vk::F5 => 96,
        vk::F6 => 97,
        vk::F7 => 98,
        vk::F8 => 100,
        vk::F9 => 101,
        vk::F10 => 109,
        vk::F11 => 103,
        vk::F12 => 111,

        _ => return None,
    };
    Some(code)
}

/// Builds the Vela `MacModifiers` bitmask from live Windows modifier key state.
/// - `Shift -> SHIFT (0x01)`
/// - `Ctrl  -> CONTROL (0x02)`
/// - `Alt   -> OPTION (0x04)`
/// - `Win   -> COMMAND (0x08)`
pub const fn build_vela_modifiers(shift: bool, ctrl: bool, alt: bool, win: bool) -> u32 {
    let mut mask = 0u32;
    if shift {
        mask |= mac_modifiers::SHIFT;
    }
    if ctrl {
        mask |= mac_modifiers::CONTROL;
    }
    if alt {
        mask |= mac_modifiers::OPTION;
    }
    if win {
        mask |= mac_modifiers::COMMAND;
    }
    mask
}

/// Normalizes Win32 `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` `wheel_delta` (where `120` = 1 notch)
/// into Vela's `FastInputOp::Scroll` `(dx, dy)` units.
///
/// Matches Windows Host `input.rs` (`v_delta = dy * 12.0`, `h_delta = -dx * 12.0`) for exact 1:1
/// notch round-trip on Windows->Windows AND natural smooth scrolling on Windows->macOS.
pub fn normalize_wheel_delta(wheel_delta: i16, horizontal: bool) -> (f32, f32) {
    let scaled = f32::from(wheel_delta) / 12.0;
    if horizontal {
        (-scaled, 0.0)
    } else {
        (0.0, scaled)
    }
}

/// Aspect-fitted video destination rectangle inside the viewer canvas client rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoDestRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl VideoDestRect {
    /// Computes an aspect-preserving letterboxed/pillarboxed rectangle centered inside
    /// `(canvas_w, canvas_h)` for a remote stream of `(video_w, video_h)`.
    pub fn aspect_fit(canvas_w: i32, canvas_h: i32, video_w: u32, video_h: u32) -> Self {
        let cw = canvas_w.max(1);
        let ch = canvas_h.max(1);
        if video_w == 0 || video_h == 0 {
            return Self {
                left: 0,
                top: 0,
                width: cw,
                height: ch,
            };
        }
        let canvas_aspect = f64::from(cw) / f64::from(ch);
        let video_aspect = f64::from(video_w) / f64::from(video_h);
        if video_aspect > canvas_aspect {
            let draw_h = (f64::from(cw) / video_aspect)
                .round()
                .clamp(1.0, f64::from(ch)) as i32;
            let top = (ch - draw_h) / 2;
            Self {
                left: 0,
                top,
                width: cw,
                height: draw_h,
            }
        } else {
            let draw_w = (f64::from(ch) * video_aspect)
                .round()
                .clamp(1.0, f64::from(cw)) as i32;
            let left = (cw - draw_w) / 2;
            Self {
                left,
                top: 0,
                width: draw_w,
                height: ch,
            }
        }
    }

    /// Maps a local canvas client pixel `(px, py)` into clamped normalized `[0.0, 1.0]` coordinates
    /// relative to the aspect-fitted remote video area.
    pub fn normalize_point(&self, px: i32, py: i32) -> (f64, f64) {
        let w = f64::from(self.width.max(1));
        let h = f64::from(self.height.max(1));
        let x = ((f64::from(px - self.left)) / w).clamp(0.0, 1.0);
        let y = ((f64::from(py - self.top)) / h).clamp(0.0, 1.0);
        (x, y)
    }
}

/// 8ms (~125Hz) pointer-move coalescer preventing 1000Hz gaming mice from flooding QUIC while
/// flushing immediately before any click or wheel event.
pub struct PointerCoalescer {
    min_interval: Duration,
    last_sent: Option<Instant>,
    pending: Option<(f32, f32)>,
}

impl PointerCoalescer {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_sent: None,
            pending: None,
        }
    }

    pub fn push(&mut self, x: f32, y: f32, now: Instant) -> Option<(f32, f32)> {
        if let Some(last) = self.last_sent
            && now.duration_since(last) < self.min_interval
        {
            self.pending = Some((x, y));
            return None;
        }
        self.pending = None;
        self.last_sent = Some(now);
        Some((x, y))
    }

    pub fn flush(&mut self, now: Instant) -> Option<(f32, f32)> {
        let pt = self.pending.take()?;
        self.last_sent = Some(now);
        Some(pt)
    }

    pub fn flush_if_due(&mut self, now: Instant) -> Option<(f32, f32)> {
        self.pending?;
        if let Some(last) = self.last_sent
            && now.duration_since(last) < self.min_interval
        {
            return None;
        }
        self.flush(now)
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{KeyTranslationMode, mac_keycode_to_vk, translate_key_chord_with_mode};

    #[test]
    fn vk_roundtrips_with_windows_host_keymap_for_all_core_keys() {
        let test_vks = [
            b'A' as u16,
            b'C' as u16,
            b'D' as u16,
            b'V' as u16,
            b'Z' as u16,
            b'0' as u16,
            b'9' as u16,
            vk::RETURN,
            vk::TAB,
            vk::SPACE,
            vk::BACK,
            vk::ESCAPE,
            vk::HOME,
            vk::END,
            vk::PRIOR,
            vk::NEXT,
            vk::DELETE,
            vk::LEFT,
            vk::RIGHT,
            vk::UP,
            vk::DOWN,
            vk::F1,
            vk::F4,
            vk::F12,
            vk::OEM_1,
            vk::OEM_PLUS,
            vk::OEM_MINUS,
            vk::OEM_COMMA,
            vk::OEM_PERIOD,
            vk::OEM_2,
            vk::OEM_3,
            vk::OEM_4,
            vk::OEM_5,
            vk::OEM_6,
            vk::OEM_7,
            vk::LSHIFT,
            vk::RSHIFT,
            vk::LCONTROL,
            vk::RCONTROL,
            vk::LMENU,
            vk::RMENU,
            vk::LWIN,
            vk::RWIN,
        ];
        for v in test_vks {
            let mac = vk_to_mac_keycode(v, false).unwrap_or_else(|| panic!("missing vk 0x{v:X}"));
            assert_eq!(
                mac_keycode_to_vk(mac),
                Some(v),
                "roundtrip failed for vk 0x{v:X}"
            );
        }

        // Win+D in WindowsNative mode roundtrips to LWin+D
        let d_mac = vk_to_mac_keycode(b'D' as u16, false).unwrap();
        let mods = build_vela_modifiers(false, false, false, true);
        let chord =
            translate_key_chord_with_mode(d_mac, mods, KeyTranslationMode::WindowsNative).unwrap();
        assert_eq!(chord.modifiers, vec![vk::LWIN]);
        assert_eq!(chord.key, b'D' as u16);
    }

    #[test]
    fn wheel_normalization_and_aspect_fit_are_exact() {
        let (dx, dy) = normalize_wheel_delta(120, false);
        assert_eq!(dx, 0.0);
        assert_eq!((dy * 12.0).round() as i32, 120);

        let (hdx, hdy) = normalize_wheel_delta(120, true);
        assert_eq!(hdy, 0.0);
        assert_eq!((-hdx * 12.0).round() as i32, 120);

        // 16:9 video inside 1600x1000 canvas -> pillar/letterboxed top=50, h=900
        let rect = VideoDestRect::aspect_fit(1600, 1000, 1920, 1080);
        assert_eq!(
            rect,
            VideoDestRect {
                left: 0,
                top: 50,
                width: 1600,
                height: 900
            }
        );
        assert_eq!(rect.normalize_point(0, 50), (0.0, 0.0));
        assert_eq!(rect.normalize_point(1600, 950), (1.0, 1.0));
        assert_eq!(rect.normalize_point(800, 500), (0.5, 0.5));
    }

    #[test]
    fn viewer_shortcuts_and_coalescer_behave_deterministically() {
        assert_eq!(
            match_viewer_shortcut(vk::F11, false, false, false, false, 1),
            Some(ViewerShortcut::ToggleFullScreen)
        );
        assert_eq!(
            match_viewer_shortcut(b'F' as u16, true, true, false, false, 1),
            Some(ViewerShortcut::ToggleFullScreen)
        );
        assert_eq!(
            match_viewer_shortcut(b'2' as u16, true, true, false, false, 2),
            Some(ViewerShortcut::SwitchHostTab(2))
        );
        assert_eq!(
            match_viewer_shortcut(b'2' as u16, true, true, false, false, 1),
            None
        );
        for (idx, vk_digit, full, compact) in [
            (0usize, b'1' as u16, "Ctrl+Alt+1", "1"),
            (1, b'2' as u16, "Ctrl+Alt+2", "2"),
            (2, b'3' as u16, "Ctrl+Alt+3", "3"),
            (3, b'4' as u16, "Ctrl+Alt+4", "4"),
        ] {
            assert_eq!(host_tab_shortcut_label(idx, 1, false), None);
            assert_eq!(host_tab_shortcut_label(idx, 1, true), None);
            assert_eq!(host_tab_shortcut_label(idx, 2, false), Some(full));
            assert_eq!(host_tab_shortcut_label(idx, 4, true), Some(compact));
            assert_eq!(
                match_viewer_shortcut(vk_digit, true, true, false, false, 4),
                Some(ViewerShortcut::SwitchHostTab(idx + 1))
            );
        }
        assert_eq!(host_tab_shortcut_label(4, 5, false), None);
        assert_eq!(host_tab_shortcut_label(4, 5, true), None);
        assert_eq!(
            match_viewer_shortcut(vk::TAB, true, true, false, false, 3),
            Some(ViewerShortcut::CycleHostTab { forward: true })
        );
        assert_eq!(
            match_viewer_shortcut(vk::TAB, true, true, true, false, 3),
            Some(ViewerShortcut::CycleHostTab { forward: false })
        );

        let mut c = PointerCoalescer::new(Duration::from_millis(8));
        let t0 = Instant::now();
        assert_eq!(c.push(0.1, 0.2, t0), Some((0.1, 0.2)));
        assert_eq!(c.push(0.3, 0.4, t0 + Duration::from_millis(2)), None);
        assert_eq!(c.push(0.5, 0.6, t0 + Duration::from_millis(4)), None);
        assert_eq!(c.flush(t0 + Duration::from_millis(5)), Some((0.5, 0.6)));
    }
}
