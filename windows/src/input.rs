//! Win32 `SendInput` & synthetic Pen (`InjectSyntheticPointerInput`) dispatcher for mouse, wheel,
//! keyboard chords, native UTF-16 `KEYEVENTF_UNICODE` text injection (Chinese/Emoji),
//! `FastInputPacket` (`0x05`) binary pointer/scroll/stylus events, `SwitchSpace`, and `PinchZoom`.

use crate::keymap::{
    TranslatedKeyChord, pinch_zoom_chord, switch_space_chord, translate_key_chord,
};
use vela_protocol::{FastInputOp, FastInputPacket, InputEvent, ScrollPhase};

pub const STYLUS_FLAG_CONTACT: u8 = 0x01;
pub const STYLUS_FLAG_HOVER: u8 = 0x02;
pub const STYLUS_FLAG_BARREL: u8 = 0x04;
pub const STYLUS_FLAG_ERASER: u8 = 0x08;

/// Normalized Win32 pen parameters derived from a binary `FastInputPacket` (`op == 4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32PenParams {
    pub screen_x: i32,
    pub screen_y: i32,
    pub pressure: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub in_contact: bool,
    pub in_hover: bool,
    pub barrel: bool,
    pub eraser: bool,
}

/// Converts normalized stylus fields (`x_norm`, `y_norm`, `pressure`, `tilt_x`, `tilt_y`, `flags`)
/// into Win32 `POINTER_PEN_INFO` coordinates, pressure (`0..=1024`), and tilt (`-90..=90` deg).
pub fn map_stylus_to_pen_params(
    pkt: &FastInputPacket,
    monitor_rect: (i32, i32, i32, i32),
) -> Win32PenParams {
    let (ml, mt, mw, mh) = monitor_rect;
    let xn = pkt.f0.clamp(0.0, 1.0);
    let yn = pkt.f1.clamp(0.0, 1.0);
    let screen_x = ml + ((f64::from(xn) * f64::from((mw - 1).max(0))).round() as i32);
    let screen_y = mt + ((f64::from(yn) * f64::from((mh - 1).max(0))).round() as i32);
    let in_contact = (pkt.flags & STYLUS_FLAG_CONTACT) != 0;
    let in_hover = (pkt.flags & STYLUS_FLAG_HOVER) != 0;
    let barrel = (pkt.flags & STYLUS_FLAG_BARREL) != 0;
    let eraser = (pkt.flags & STYLUS_FLAG_ERASER) != 0;
    let pressure = if in_contact {
        (pkt.f2.clamp(0.0, 1.0) * 1024.0).round() as u32
    } else {
        0
    };
    let tilt_x = (pkt.f3.clamp(-1.0, 1.0) * 90.0).round() as i32;
    let tilt_y = (pkt.f4.clamp(-1.0, 1.0) * 90.0).round() as i32;
    Win32PenParams {
        screen_x,
        screen_y,
        pressure,
        tilt_x,
        tilt_y,
        in_contact,
        in_hover,
        barrel,
        eraser,
    }
}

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

/// Returns `Some(is_key_down)` when `event` is a Windows Secure Attention Sequence
/// (`Ctrl+Alt+Del` / `Ctrl+Alt+Backspace`) key chord that must invoke `SendSAS` instead of
/// injecting a raw Delete key event.
pub fn intercept_sas_key(event: &InputEvent) -> Option<bool> {
    match event {
        InputEvent::Key {
            mac_keycode,
            modifiers,
            down,
        } if crate::lock_screen::is_sas_key_chord(*mac_keycode, *modifiers) => Some(*down),
        _ => None,
    }
}

/// Returns the current Win32 desktop cursor position `(x, y)` in pixels (`None` on non-Windows).
pub fn current_cursor_screen_pos() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        windows_impl::current_cursor_pos()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Dispatches one Vela `InputEvent` using Win32 `SendInput` (no-op on non-Windows).
/// Intercepts `Ctrl+Alt+Del` SAS chords on `down == true` via `lock_screen::trigger_secure_attention_sequence`.
pub fn dispatch_input_event(event: &InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
    if let Some(down) = intercept_sas_key(event) {
        if down && let Err(err) = crate::lock_screen::trigger_secure_attention_sequence() {
            tracing::warn!("Windows SendSAS trigger failed: {err:#}");
        }
        return;
    }
    #[cfg(windows)]
    {
        windows_impl::dispatch_win32(event, monitor_bounds);
    }
    #[cfg(not(windows))]
    {
        let _ = (event, monitor_bounds);
    }
}

/// Dispatches one 24-byte binary `FastInputPacket` (`UniStreamKind::FastInput = 0x05`) directly
/// to Win32 `SendInput` or native Win32 Pen `InjectSyntheticPointerInput`.
pub fn dispatch_fast_input(pkt: &FastInputPacket, monitor_bounds: (i32, i32, i32, i32)) {
    let Ok(op) = pkt.op_kind() else {
        return;
    };
    match op {
        FastInputOp::PointerMove => {
            dispatch_input_event(
                &InputEvent::PointerMove {
                    x_norm: pkt.f0,
                    y_norm: pkt.f1,
                },
                monitor_bounds,
            );
        }
        FastInputOp::PointerDelta => {
            dispatch_input_event(
                &InputEvent::PointerDelta {
                    dx: pkt.f0,
                    dy: pkt.f1,
                },
                monitor_bounds,
            );
        }
        FastInputOp::Scroll => {
            dispatch_input_event(
                &InputEvent::Scroll {
                    x_norm: pkt.f0,
                    y_norm: pkt.f1,
                    dx: pkt.f2,
                    dy: pkt.f3,
                    phase: ScrollPhase::Changed,
                },
                monitor_bounds,
            );
        }
        FastInputOp::Stylus => {
            #[cfg(windows)]
            {
                windows_impl::dispatch_stylus_win32(pkt, monitor_bounds);
            }
            #[cfg(not(windows))]
            {
                let _ = map_stylus_to_pen_params(pkt, monitor_bounds);
            }
        }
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
    use super::{encode_unicode_units, map_norm_to_virtual_desktop, map_stylus_to_pen_params};
    use crate::keymap::{TranslatedKeyChord, is_extended_vk, translate_key_chord};
    use std::sync::{Mutex, OnceLock};
    use vela_protocol::{FastInputPacket, InputEvent, MouseButton};
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Controls::{
        CreateSyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT,
        POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
        VIRTUAL_KEY,
    };
    use windows::Win32::UI::Input::Pointer::{
        InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
        POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
        POINTER_INFO, POINTER_PEN_INFO,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED,
        PEN_FLAG_NONE, PEN_MASK_PRESSURE, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, PT_PEN,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    struct SyntheticPenState {
        device_raw: isize,
        init_attempted: bool,
        was_in_contact: bool,
        was_in_range: bool,
    }

    static PEN_STATE: OnceLock<Mutex<SyntheticPenState>> = OnceLock::new();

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

    fn ensure_input_desktop_if_system() {
        if crate::service::is_running_as_system() {
            let _ = crate::lock_screen::switch_current_thread_to_input_desktop();
        }
    }

    pub fn current_cursor_pos() -> Option<(i32, i32)> {
        ensure_input_desktop_if_system();
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }

    fn send_inputs(inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        ensure_input_desktop_if_system();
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

    pub fn dispatch_stylus_win32(pkt: &FastInputPacket, monitor_bounds: (i32, i32, i32, i32)) {
        ensure_input_desktop_if_system();
        let params = map_stylus_to_pen_params(pkt, monitor_bounds);
        let state_mutex = PEN_STATE.get_or_init(|| {
            Mutex::new(SyntheticPenState {
                device_raw: 0,
                init_attempted: false,
                was_in_contact: false,
                was_in_range: false,
            })
        });
        let Ok(mut state) = state_mutex.lock() else {
            return;
        };

        if !state.init_attempted {
            state.init_attempted = true;
            if let Ok(dev) =
                unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }
            {
                state.device_raw = dev.0 as isize;
            }
        }

        if state.device_raw != 0 {
            let now_contact = params.in_contact;
            let now_range = params.in_contact || params.in_hover;
            let mut ptr_flags = POINTER_FLAG_NONE;
            if now_contact && !state.was_in_contact {
                ptr_flags |= POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
            } else if now_contact {
                ptr_flags |= POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
            } else if state.was_in_contact {
                ptr_flags |= POINTER_FLAG_UP;
                if now_range {
                    ptr_flags |= POINTER_FLAG_INRANGE;
                }
            } else if now_range {
                ptr_flags |= POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE;
            } else if state.was_in_range {
                ptr_flags |= POINTER_FLAG_UPDATE;
            } else {
                return;
            }

            let mut pen_flags = PEN_FLAG_NONE;
            if params.barrel {
                pen_flags |= PEN_FLAG_BARREL;
            }
            if params.eraser {
                pen_flags |= PEN_FLAG_ERASER | PEN_FLAG_INVERTED;
            }

            let info = POINTER_TYPE_INFO {
                r#type: PT_PEN,
                Anonymous: POINTER_TYPE_INFO_0 {
                    penInfo: POINTER_PEN_INFO {
                        pointerInfo: POINTER_INFO {
                            pointerType: PT_PEN,
                            pointerId: 1,
                            pointerFlags: ptr_flags,
                            ptPixelLocation: POINT {
                                x: params.screen_x,
                                y: params.screen_y,
                            },
                            ..Default::default()
                        },
                        penFlags: pen_flags,
                        penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
                        pressure: params.pressure,
                        rotation: 0,
                        tiltX: params.tilt_x,
                        tiltY: params.tilt_y,
                    },
                },
            };

            let dev = HSYNTHETICPOINTERDEVICE(state.device_raw as *mut core::ffi::c_void);
            let ok = unsafe { InjectSyntheticPointerInput(dev, &[info]) }.is_ok();
            state.was_in_contact = now_contact;
            state.was_in_range = now_range;
            if ok {
                return;
            }
        }

        // Graceful mouse fallback if synthetic pen device is restricted by session/OS policy.
        let (vx, vy) =
            map_norm_to_virtual_desktop(pkt.f0, pkt.f1, monitor_bounds, virtual_desktop_rect());
        let mut seq = Vec::with_capacity(2);
        seq.push(mouse_input(
            vx,
            vy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ));
        if params.in_contact && !state.was_in_contact {
            seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN));
        } else if !params.in_contact && state.was_in_contact {
            seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP));
        }
        state.was_in_contact = params.in_contact;
        state.was_in_range = params.in_contact || params.in_hover;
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

    #[test]
    fn maps_stylus_packet_to_win32_pen_pressure_and_tilt() {
        let pkt = FastInputPacket {
            op: FastInputOp::Stylus as u8,
            flags: STYLUS_FLAG_CONTACT | STYLUS_FLAG_BARREL,
            aux: 0,
            f0: 0.5,
            f1: 0.25,
            f2: 0.75,
            f3: -0.5,
            f4: 0.5,
        };
        let p = map_stylus_to_pen_params(&pkt, (1920, 0, 1920, 1080));
        assert_eq!(p.screen_x, 1920 + 960);
        assert_eq!(p.screen_y, 270);
        assert_eq!(p.pressure, 768);
        assert_eq!(p.tilt_x, -45);
        assert_eq!(p.tilt_y, 45);
        assert!(p.in_contact);
        assert!(p.barrel);
        assert!(!p.eraser);
    }

    #[test]
    fn intercepts_ctrl_alt_del_sas_chord_without_touching_normal_keys() {
        use crate::keymap::mac_modifiers;
        let ctrl_alt = mac_modifiers::CONTROL | mac_modifiers::OPTION;
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: ctrl_alt,
                down: true,
            }),
            Some(true)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: ctrl_alt,
                down: false,
            }),
            Some(false)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 51,
                modifiers: ctrl_alt,
                down: true,
            }),
            Some(true)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: 0,
                down: true,
            }),
            None
        );
    }
}
