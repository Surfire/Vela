//! Win32 `SendInput` dispatcher for mouse, wheel, keyboard chords, native UTF-16 `KEYEVENTF_UNICODE`
//! text injection (Chinese/Emoji), `SwitchSpace` (`Ctrl+Win+Left/Right`), and `PinchZoom` (`Ctrl+=`/`Ctrl+-`).

use crate::keymap::{
    TranslatedKeyChord, pinch_zoom_chord, switch_space_chord, translate_key_chord,
};
use vela_protocol::InputEvent;

/// Maps normalized display coordinates `[0.0, 1.0]` inside `monitor_rect` `(left, top, w, h)`
/// onto the Windows virtual desktop `[0..=65535]` coordinate space for `MOUSEEVENTF_VIRTUALDESK`.
pub fn map_norm_to_virtual_desktop(
    x_norm: f32,
    y_norm: f32,
    monitor_rect: (i32, i32, i32, i32),
    virtual_desktop: (i32, i32, i32, i32),
) -> (i32, i32) {
    let xn = x_norm.clamp(0.0, 1.0);
    let yn = y_norm.clamp(0.0, 1.0);
    let (ml, mt, mw, mh) = monitor_rect;
    let (vl, vt, vw, vh) = virtual_desktop;
    let abs_x = ml as f64 + (xn as f64) * (mw.max(1) - 1) as f64;
    let abs_y = mt as f64 + (yn as f64) * (mh.max(1) - 1) as f64;
    let vx = (((abs_x - vl as f64) * 65535.0) / (vw.max(2) - 1) as f64)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let vy = (((abs_y - vt as f64) * 65535.0) / (vh.max(2) - 1) as f64)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (vx, vy)
}

/// Encodes a UTF-8 string into UTF-16 code units suitable for Win32 `KEYEVENTF_UNICODE`.
/// Strips raw `\r` when paired with `\n` and never appends trailing newlines on its own.
pub fn encode_unicode_units(text: &str) -> Vec<u16> {
    let normalized = text.replace("\r\n", "\n");
    normalized.encode_utf16().collect()
}

/// Dispatches one Vela `InputEvent` using Win32 `SendInput` (no-op on non-Windows).
pub fn dispatch_input_event(event: &InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
    #[cfg(windows)]
    {
        windows_impl::dispatch_win32(event, monitor_bounds);
    }
    #[cfg(not(windows))]
    {
        let _ = (event, monitor_bounds);
    }
}

/// Dispatches `SwitchSpace` (`Ctrl+Win+Left` / `Ctrl+Win+Right`) via Win32 `SendInput`.
pub fn dispatch_switch_space(direction: i8) {
    if let Some(chord) = switch_space_chord(direction) {
        send_translated_chord_tap(&chord);
    }
}

/// Dispatches `PinchZoom` (`Ctrl+=` / `Ctrl+-`) via Win32 `SendInput`.
pub fn dispatch_pinch_zoom(scale_delta: f32) {
    if let Some(chord) = pinch_zoom_chord(scale_delta) {
        send_translated_chord_tap(&chord);
    }
}

/// Sends a full press+release chord (modifiers down -> key down -> key up -> modifiers up).
pub fn send_translated_chord_tap(chord: &TranslatedKeyChord) {
    #[cfg(windows)]
    {
        windows_impl::send_chord_tap(chord);
    }
    #[cfg(not(windows))]
    {
        let _ = chord;
    }
}

/// Translates `InputEvent::Key` cleanly for callers/tests.
pub fn translate_input_key(mac_keycode: u16, modifiers: u32) -> Option<TranslatedKeyChord> {
    translate_key_chord(mac_keycode, modifiers)
}

#[cfg(windows)]
mod windows_impl {
    use super::{encode_unicode_units, map_norm_to_virtual_desktop};
    use crate::keymap::{TranslatedKeyChord, is_extended_vk, translate_key_chord};
    use vela_protocol::{InputEvent, MouseButton};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
        VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    fn virtual_desktop_rect() -> (i32, i32, i32, i32) {
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        }
    }

    fn send_inputs(inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        unsafe {
            let _ = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn mouse_input(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn vk_input(vk_code: u16, key_up: bool, extended: bool) -> INPUT {
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk_code),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn unicode_input(unit: u16, key_up: bool) -> INPUT {
        let flags = if key_up {
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
        } else {
            KEYEVENTF_UNICODE
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn send_chord_tap(chord: &TranslatedKeyChord) {
        let mut seq = Vec::with_capacity(chord.modifiers.len() * 2 + 2);
        for &m in &chord.modifiers {
            seq.push(vk_input(m, false, is_extended_vk(m)));
        }
        seq.push(vk_input(chord.key, false, chord.is_extended));
        seq.push(vk_input(chord.key, true, chord.is_extended));
        for &m in chord.modifiers.iter().rev() {
            seq.push(vk_input(m, true, is_extended_vk(m)));
        }
        send_inputs(&seq);
    }

    pub fn dispatch_win32(event: &InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
        match event {
            InputEvent::PointerMove { x_norm, y_norm } => {
                let (vx, vy) = map_norm_to_virtual_desktop(
                    *x_norm,
                    *y_norm,
                    monitor_bounds,
                    virtual_desktop_rect(),
                );
                send_inputs(&[mouse_input(
                    vx,
                    vy,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                )]);
            }
            InputEvent::PointerDelta { dx, dy } => {
                let ix = dx.round().clamp(-2000.0, 2000.0) as i32;
                let iy = dy.round().clamp(-2000.0, 2000.0) as i32;
                if ix != 0 || iy != 0 {
                    send_inputs(&[mouse_input(ix, iy, 0, MOUSEEVENTF_MOVE)]);
                }
            }
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down,
                use_current_pos,
            } => {
                let mut seq = Vec::with_capacity(2);
                if !use_current_pos {
                    let (vx, vy) = map_norm_to_virtual_desktop(
                        *x_norm,
                        *y_norm,
                        monitor_bounds,
                        virtual_desktop_rect(),
                    );
                    seq.push(mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ));
                }
                let btn_flag = match (button, *down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                };
                seq.push(mouse_input(0, 0, 0, btn_flag));
                send_inputs(&seq);
            }
            InputEvent::Scroll { dx, dy, .. } => {
                let mut seq = Vec::with_capacity(2);
                let v_delta = (dy * 12.0).round().clamp(-3600.0, 3600.0) as i32;
                if v_delta != 0 {
                    seq.push(mouse_input(0, 0, v_delta as u32, MOUSEEVENTF_WHEEL));
                }
                let h_delta = (-dx * 12.0).round().clamp(-3600.0, 3600.0) as i32;
                if h_delta != 0 {
                    seq.push(mouse_input(0, 0, h_delta as u32, MOUSEEVENTF_HWHEEL));
                }
                send_inputs(&seq);
            }
            InputEvent::Key {
                mac_keycode,
                modifiers,
                down,
            } => {
                if let Some(chord) = translate_key_chord(*mac_keycode, *modifiers) {
                    if *down {
                        if chord.modifiers.is_empty() {
                            send_inputs(&[vk_input(chord.key, false, chord.is_extended)]);
                        } else {
                            send_chord_tap(&chord);
                        }
                    } else if chord.modifiers.is_empty() {
                        send_inputs(&[vk_input(chord.key, true, chord.is_extended)]);
                    }
                }
            }
            InputEvent::TextCommit { text, .. } => {
                let units = encode_unicode_units(text);
                if units.is_empty() {
                    return;
                }
                let mut seq = Vec::with_capacity(units.len() * 2);
                for u in units {
                    seq.push(unicode_input(u, false));
                    seq.push(unicode_input(u, true));
                }
                send_inputs(&seq);
            }
            InputEvent::SemanticTap { x_norm, y_norm } => {
                let (vx, vy) = map_norm_to_virtual_desktop(
                    *x_norm,
                    *y_norm,
                    monitor_bounds,
                    virtual_desktop_rect(),
                );
                send_inputs(&[
                    mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ),
                    mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN),
                    mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP),
                ]);
            }
            InputEvent::ConfirmFocusBorrow {
                x_norm,
                y_norm,
                button,
            } => {
                let (vx, vy) = map_norm_to_virtual_desktop(
                    *x_norm,
                    *y_norm,
                    monitor_bounds,
                    virtual_desktop_rect(),
                );
                let (down_f, up_f) = match button {
                    MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                };
                send_inputs(&[
                    mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ),
                    mouse_input(0, 0, 0, down_f),
                    mouse_input(0, 0, 0, up_f),
                ]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_normalized_coords_across_multi_monitor_virtual_desktop() {
        // Two 1920x1080 monitors side-by-side: virtual desktop is (0, 0, 3840, 1080).
        // Monitor 2 starts at x=1920.
        let (x0, y0) =
            map_norm_to_virtual_desktop(0.0, 0.0, (1920, 0, 1920, 1080), (0, 0, 3840, 1080));
        let (x1, y1) =
            map_norm_to_virtual_desktop(1.0, 1.0, (1920, 0, 1920, 1080), (0, 0, 3840, 1080));
        assert!((32700..=32850).contains(&x0));
        assert_eq!(y0, 0);
        assert_eq!(x1, 65535);
        assert_eq!(y1, 65535);
    }

    #[test]
    fn encodes_chinese_and_emoji_surrogate_pairs_without_appending_newline() {
        let units = encode_unicode_units("你好🚀\r\nok");
        assert_eq!(String::from_utf16(&units).unwrap(), "你好🚀\nok");
    }
}
