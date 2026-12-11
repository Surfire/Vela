//! Cross-platform translation table from Vela ANSI `mac_keycode` + `MacModifiers`
//! to Windows Virtual-Key (`VK_*`) chords, including intelligent macOS `⌘` <-> Windows `Ctrl`
//! shortcut mapping, `SwitchSpace` (`Ctrl+Win+Left/Right`), and `PinchZoom` (`Ctrl+=`/`Ctrl+-`).

/// Vela `InputEvent::Key.modifiers` bitmask matching Android `MacModifiers` and macOS `CGEventFlags`.
pub mod mac_modifiers {
    pub const SHIFT: u32 = 0x01;
    pub const CONTROL: u32 = 0x02;
    pub const OPTION: u32 = 0x04;
    pub const COMMAND: u32 = 0x08;
}

/// Standard Windows Virtual-Key constants (`WinUser.h`), usable cross-platform in unit tests.
pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12; // Alt
    pub const CAPITAL: u16 = 0x14;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21; // Page Up
    pub const NEXT: u16 = 0x22; // Page Down
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const DELETE: u16 = 0x2E;

    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;

    pub const F1: u16 = 0x70;
    pub const F2: u16 = 0x71;
    pub const F3: u16 = 0x72;
    pub const F4: u16 = 0x73;
    pub const F5: u16 = 0x74;
    pub const F6: u16 = 0x75;
    pub const F7: u16 = 0x76;
    pub const F8: u16 = 0x77;
    pub const F9: u16 = 0x78;
    pub const F10: u16 = 0x79;
    pub const F11: u16 = 0x7A;
    pub const F12: u16 = 0x7B;

    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const LCONTROL: u16 = 0xA2;
    pub const RCONTROL: u16 = 0xA3;
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5;

    pub const OEM_1: u16 = 0xBA; // ;:
    pub const OEM_PLUS: u16 = 0xBB; // =+
    pub const OEM_COMMA: u16 = 0xBC; // ,<
    pub const OEM_MINUS: u16 = 0xBD; // -_
    pub const OEM_PERIOD: u16 = 0xBE; // .>
    pub const OEM_2: u16 = 0xBF; // /?
    pub const OEM_3: u16 = 0xC0; // `~
    pub const OEM_4: u16 = 0xDB; // [{
    pub const OEM_5: u16 = 0xDC; // \|
    pub const OEM_6: u16 = 0xDD; // ]}
    pub const OEM_7: u16 = 0xDE; // '"
}

/// Keyboard chord translation policy applied by Windows Host when receiving `InputEvent::Key`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyTranslationMode {
    /// Mac & Android clients: intelligently remaps `⌘C -> Ctrl+C`, `⌘Q -> Alt+F4`, `⌘Tab -> Alt+Tab`,
    /// `⌘Space -> Win+S`, `⌘←/→ -> Home/End`, while keeping explicit `⌃` as `Ctrl`.
    #[default]
    MacAdaptive,
    /// Windows Desktop Viewer (`form_factor == "desktop-windows"`): preserves 1:1 Windows modifier
    /// semantics (`CONTROL -> Ctrl`, `OPTION -> Alt`, `COMMAND -> Win`, `SHIFT -> Shift`) so
    /// `Win+D`, `Win+E`, `Win+R`, `Win+Shift+S`, `Ctrl+C`, `Alt+Tab`, `Alt+F4` work identically
    /// to a local Windows keyboard.
    WindowsNative,
}

/// Translated Windows Virtual-Key chord ready for `SendInput`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslatedKeyChord {
    /// Windows modifier virtual keys to hold (e.g. `VK_LCONTROL`, `VK_LSHIFT`, `VK_LMENU`, `VK_LWIN`).
    pub modifiers: Vec<u16>,
    /// Primary Windows virtual key.
    pub key: u16,
    /// True if the primary key requires `KEYEVENTF_EXTENDEDKEY` (arrows, Home/End, PageUp/Down, Delete).
    pub is_extended: bool,
}

/// Returns `true` for Windows virtual keys that require `KEYEVENTF_EXTENDEDKEY` in `SendInput`.
pub fn is_extended_vk(code: u16) -> bool {
    matches!(
        code,
        vk::LEFT
            | vk::RIGHT
            | vk::UP
            | vk::DOWN
            | vk::HOME
            | vk::END
            | vk::PRIOR
            | vk::NEXT
            | vk::DELETE
            | vk::LWIN
            | vk::RWIN
            | vk::RCONTROL
            | vk::RMENU
    )
}

/// Translates a US ANSI macOS virtual keycode (`Carbon/HIToolbox/Events.h`) to a Windows `VK_*`.
pub fn mac_keycode_to_vk(mac_keycode: u16) -> Option<u16> {
    let code = match mac_keycode {
        // Letters (A-Z -> 0x41..=0x5A)
        0 => b'A' as u16,
        1 => b'S' as u16,
        2 => b'D' as u16,
        3 => b'F' as u16,
        4 => b'H' as u16,
        5 => b'G' as u16,
        6 => b'Z' as u16,
        7 => b'X' as u16,
        8 => b'C' as u16,
        9 => b'V' as u16,
        11 => b'B' as u16,
        12 => b'Q' as u16,
        13 => b'W' as u16,
        14 => b'E' as u16,
        15 => b'R' as u16,
        16 => b'Y' as u16,
        17 => b'T' as u16,
        31 => b'O' as u16,
        32 => b'U' as u16,
        34 => b'I' as u16,
        35 => b'P' as u16,
        37 => b'L' as u16,
        38 => b'J' as u16,
        40 => b'K' as u16,
        45 => b'N' as u16,
        46 => b'M' as u16,

        // Digits (0-9 -> 0x30..=0x39)
        29 => b'0' as u16,
        18 => b'1' as u16,
        19 => b'2' as u16,
        20 => b'3' as u16,
        21 => b'4' as u16,
        23 => b'5' as u16,
        22 => b'6' as u16,
        26 => b'7' as u16,
        28 => b'8' as u16,
        25 => b'9' as u16,

        // Punctuation / OEM keys
        24 => vk::OEM_PLUS,   // =
        27 => vk::OEM_MINUS,  // -
        30 => vk::OEM_6,      // ]
        33 => vk::OEM_4,      // [
        39 => vk::OEM_7,      // '
        41 => vk::OEM_1,      // ;
        42 => vk::OEM_5,      // \
        43 => vk::OEM_COMMA,  // ,
        44 => vk::OEM_2,      // /
        47 => vk::OEM_PERIOD, // .
        50 => vk::OEM_3,      // `

        // Control & editing keys
        36 | 76 => vk::RETURN,
        48 => vk::TAB,
        49 => vk::SPACE,
        51 => vk::BACK,
        53 => vk::ESCAPE,
        57 => vk::CAPITAL,
        115 => vk::HOME,
        116 => vk::PRIOR,
        117 => vk::DELETE,
        119 => vk::END,
        121 => vk::NEXT,
        123 => vk::LEFT,
        124 => vk::RIGHT,
        125 => vk::DOWN,
        126 => vk::UP,

        // Modifier keys
        54 => vk::RWIN,
        55 => vk::LWIN,
        56 => vk::LSHIFT,
        58 => vk::LMENU,
        59 => vk::LCONTROL,
        60 => vk::RSHIFT,
        61 => vk::RMENU,
        62 => vk::RCONTROL,

        // Function keys F1-F12
        122 => vk::F1,
        120 => vk::F2,
        99 => vk::F3,
        118 => vk::F4,
        96 => vk::F5,
        97 => vk::F6,
        98 => vk::F7,
        100 => vk::F8,
        101 => vk::F9,
        109 => vk::F10,
        103 => vk::F11,
        111 => vk::F12,

        _ => return None,
    };
    Some(code)
}

/// Translates a Vela `InputEvent::Key` (`mac_keycode`, `modifiers`) into a Windows chord using
/// default `KeyTranslationMode::MacAdaptive` (backward-compatible with Mac & Android clients).
pub fn translate_key_chord(mac_keycode: u16, modifiers: u32) -> Option<TranslatedKeyChord> {
    translate_key_chord_with_mode(mac_keycode, modifiers, KeyTranslationMode::MacAdaptive)
}

/// Translates a Vela `InputEvent::Key` (`mac_keycode`, `modifiers`) into a Windows chord under
/// the requested [`KeyTranslationMode`].
///
/// In `MacAdaptive` mode (Mac/Android clients):
/// - `⌘Q` -> `Alt+F4`
/// - `⌘Tab` -> `Alt+Tab`
/// - `⌘Space` -> `Win+S` (Windows Search)
/// - `⌘←` / `⌘→` -> `Home` / `End` (preserves `Shift` for selection)
/// - `⌘↑` / `⌘↓` -> `Ctrl+Home` / `Ctrl+End`
/// - Other `⌘+<key>` (e.g. `⌘C`, `⌘V`, `⌘S`, `⌘Z`, `⌘⇧P`, `⌘/`) -> `Ctrl+<key>` (plus Shift/Alt)
/// - Explicit `⌃` (`CONTROL`) maps directly to `VK_LCONTROL` (preserving terminal `⌃C`/`⌃D`/`⌃L`/`⌃R`)
/// - `⌥` (`OPTION`) maps to `VK_LMENU` (`Alt`)
///
/// In `WindowsNative` mode (Windows Desktop Viewer -> Windows Host):
/// - `CONTROL` -> `VK_LCONTROL`, `COMMAND` -> `VK_LWIN`, `OPTION` -> `VK_LMENU`, `SHIFT` -> `VK_LSHIFT`
///   without macOS `⌘ -> Ctrl` remapping.
///
/// Standalone modifier keys (`LWin`/`RWin`/`LShift`/etc.) always pass through without synthesizing
/// extra modifiers.
pub fn translate_key_chord_with_mode(
    mac_keycode: u16,
    modifiers: u32,
    mode: KeyTranslationMode,
) -> Option<TranslatedKeyChord> {
    let base_vk = mac_keycode_to_vk(mac_keycode)?;

    // Standalone modifier keys never synthesize additional chord modifiers (fixes pressing bare
    // LWin/RWin with `COMMAND` bit set accidentally injecting `Ctrl+LWin`).
    if matches!(
        base_vk,
        vk::SHIFT
            | vk::LSHIFT
            | vk::RSHIFT
            | vk::CONTROL
            | vk::LCONTROL
            | vk::RCONTROL
            | vk::MENU
            | vk::LMENU
            | vk::RMENU
            | vk::LWIN
            | vk::RWIN
    ) {
        return Some(TranslatedKeyChord {
            is_extended: is_extended_vk(base_vk),
            modifiers: Vec::new(),
            key: base_vk,
        });
    }

    let has_shift = (modifiers & mac_modifiers::SHIFT) != 0;
    let has_ctrl = (modifiers & mac_modifiers::CONTROL) != 0;
    let has_opt = (modifiers & mac_modifiers::OPTION) != 0;
    let has_cmd = (modifiers & mac_modifiers::COMMAND) != 0;

    let mut win_mods: Vec<u16> = Vec::with_capacity(4);
    let mut final_key = base_vk;

    if mode == KeyTranslationMode::MacAdaptive && has_cmd && !has_ctrl {
        match base_vk {
            // ⌘Q -> Alt+F4
            x if x == b'Q' as u16 && !has_shift && !has_opt => {
                win_mods.push(vk::LMENU);
                final_key = vk::F4;
            }
            // ⌘Tab -> Alt+Tab (with optional Shift)
            vk::TAB if !has_opt => {
                win_mods.push(vk::LMENU);
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
                final_key = vk::TAB;
            }
            // ⌘Space -> Win+S (Windows Search)
            vk::SPACE if !has_shift && !has_opt => {
                win_mods.push(vk::LWIN);
                final_key = b'S' as u16;
            }
            // ⌘← / ⌘→ -> Home / End (preserves Shift)
            vk::LEFT if !has_opt => {
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
                final_key = vk::HOME;
            }
            vk::RIGHT if !has_opt => {
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
                final_key = vk::END;
            }
            // ⌘↑ / ⌘↓ -> Ctrl+Home / Ctrl+End (preserves Shift)
            vk::UP if !has_opt => {
                win_mods.push(vk::LCONTROL);
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
                final_key = vk::HOME;
            }
            vk::DOWN if !has_opt => {
                win_mods.push(vk::LCONTROL);
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
                final_key = vk::END;
            }
            // Default ⌘+<key> -> Ctrl+<key> (⌘C, ⌘V, ⌘S, ⌘Z, ⌘⇧P, ⌘/, etc.)
            _ => {
                win_mods.push(vk::LCONTROL);
                if has_opt {
                    win_mods.push(vk::LMENU);
                }
                if has_shift {
                    win_mods.push(vk::LSHIFT);
                }
            }
        }
    } else {
        if has_ctrl {
            win_mods.push(vk::LCONTROL);
        }
        if has_cmd {
            // Both Ctrl and Cmd held -> keep LWin alongside Ctrl
            win_mods.push(vk::LWIN);
        }
        if has_opt {
            win_mods.push(vk::LMENU);
        }
        if has_shift {
            win_mods.push(vk::LSHIFT);
        }
    }

    Some(TranslatedKeyChord {
        is_extended: is_extended_vk(final_key),
        modifiers: win_mods,
        key: final_key,
    })
}

/// Translates `ControlMessage::SwitchSpace { direction }` to Windows Virtual Desktop switch chord:
/// - `direction < 0` -> `Ctrl+Win+Left`
/// - `direction > 0` -> `Ctrl+Win+Right`
/// - `direction == 0` -> `None`
pub fn switch_space_chord(direction: i8) -> Option<TranslatedKeyChord> {
    let arrow = if direction < 0 {
        vk::LEFT
    } else if direction > 0 {
        vk::RIGHT
    } else {
        return None;
    };
    Some(TranslatedKeyChord {
        modifiers: vec![vk::LCONTROL, vk::LWIN],
        key: arrow,
        is_extended: true,
    })
}

/// Translates `ControlMessage::PinchZoom { scale_delta, .. }` into `Ctrl+=` or `Ctrl+-`.
pub fn pinch_zoom_chord(scale_delta: f32) -> Option<TranslatedKeyChord> {
    if !scale_delta.is_finite() {
        return None;
    }
    if scale_delta > 0.01 {
        Some(TranslatedKeyChord {
            modifiers: vec![vk::LCONTROL],
            key: vk::OEM_PLUS,
            is_extended: false,
        })
    } else if scale_delta < -0.01 {
        Some(TranslatedKeyChord {
            modifiers: vec![vk::LCONTROL],
            key: vk::OEM_MINUS,
            is_extended: false,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_letters_digits_and_function_keys() {
        let letters = [
            (0, b'A'),
            (11, b'B'),
            (8, b'C'),
            (2, b'D'),
            (14, b'E'),
            (3, b'F'),
            (5, b'G'),
            (4, b'H'),
            (34, b'I'),
            (38, b'J'),
            (40, b'K'),
            (37, b'L'),
            (46, b'M'),
            (45, b'N'),
            (31, b'O'),
            (35, b'P'),
            (12, b'Q'),
            (15, b'R'),
            (1, b'S'),
            (17, b'T'),
            (32, b'U'),
            (9, b'V'),
            (13, b'W'),
            (7, b'X'),
            (16, b'Y'),
            (6, b'Z'),
        ];
        for (mac_code, ch) in letters {
            assert_eq!(mac_keycode_to_vk(mac_code), Some(ch as u16));
        }

        let digits = [
            (29, b'0'),
            (18, b'1'),
            (19, b'2'),
            (20, b'3'),
            (21, b'4'),
            (23, b'5'),
            (22, b'6'),
            (26, b'7'),
            (28, b'8'),
            (25, b'9'),
        ];
        for (mac_code, ch) in digits {
            assert_eq!(mac_keycode_to_vk(mac_code), Some(ch as u16));
        }

        assert_eq!(mac_keycode_to_vk(122), Some(vk::F1));
        assert_eq!(mac_keycode_to_vk(111), Some(vk::F12));
        assert_eq!(mac_keycode_to_vk(999), None);
    }

    #[test]
    fn intelligent_command_to_ctrl_and_special_shortcuts() {
        // ⌘C -> Ctrl+C
        assert_eq!(
            translate_key_chord(8, mac_modifiers::COMMAND),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL],
                key: b'C' as u16,
                is_extended: false,
            })
        );
        // ⌘⇧P -> Ctrl+Shift+P
        assert_eq!(
            translate_key_chord(35, mac_modifiers::COMMAND | mac_modifiers::SHIFT),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL, vk::LSHIFT],
                key: b'P' as u16,
                is_extended: false,
            })
        );
        // ⌘Q -> Alt+F4
        assert_eq!(
            translate_key_chord(12, mac_modifiers::COMMAND),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LMENU],
                key: vk::F4,
                is_extended: false,
            })
        );
        // ⌘Space -> Win+S
        assert_eq!(
            translate_key_chord(49, mac_modifiers::COMMAND),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LWIN],
                key: b'S' as u16,
                is_extended: false,
            })
        );
        // ⌘← + Shift -> Shift+Home (extended)
        assert_eq!(
            translate_key_chord(123, mac_modifiers::COMMAND | mac_modifiers::SHIFT),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LSHIFT],
                key: vk::HOME,
                is_extended: true,
            })
        );
        // Terminal ⌃C -> Ctrl+C
        assert_eq!(
            translate_key_chord(8, mac_modifiers::CONTROL),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL],
                key: b'C' as u16,
                is_extended: false,
            })
        );
        // Standalone LWin key with COMMAND bit must NOT inject VK_LCONTROL
        assert_eq!(
            translate_key_chord(55, mac_modifiers::COMMAND),
            Some(TranslatedKeyChord {
                modifiers: vec![],
                key: vk::LWIN,
                is_extended: true,
            })
        );
    }

    #[test]
    fn windows_native_mode_preserves_win_chords_verbatim() {
        // Win+D -> LWin+D (Show Desktop), NOT Ctrl+D
        assert_eq!(
            translate_key_chord_with_mode(
                2,
                mac_modifiers::COMMAND,
                KeyTranslationMode::WindowsNative
            ),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LWIN],
                key: b'D' as u16,
                is_extended: false,
            })
        );
        // Win+Shift+S -> LWin+LShift+S (Snipping Tool)
        assert_eq!(
            translate_key_chord_with_mode(
                1,
                mac_modifiers::COMMAND | mac_modifiers::SHIFT,
                KeyTranslationMode::WindowsNative
            ),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LWIN, vk::LSHIFT],
                key: b'S' as u16,
                is_extended: false,
            })
        );
        // Ctrl+C -> LCtrl+C, Alt+F4 -> LAlt+F4
        assert_eq!(
            translate_key_chord_with_mode(
                8,
                mac_modifiers::CONTROL,
                KeyTranslationMode::WindowsNative
            ),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL],
                key: b'C' as u16,
                is_extended: false,
            })
        );
        assert_eq!(
            translate_key_chord_with_mode(
                118,
                mac_modifiers::OPTION,
                KeyTranslationMode::WindowsNative
            ),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LMENU],
                key: vk::F4,
                is_extended: false,
            })
        );
    }

    #[test]
    fn switch_space_and_pinch_zoom_chords() {
        assert_eq!(
            switch_space_chord(-1),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL, vk::LWIN],
                key: vk::LEFT,
                is_extended: true,
            })
        );
        assert_eq!(
            switch_space_chord(1),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL, vk::LWIN],
                key: vk::RIGHT,
                is_extended: true,
            })
        );
        assert_eq!(switch_space_chord(0), None);

        assert_eq!(
            pinch_zoom_chord(0.15),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL],
                key: vk::OEM_PLUS,
                is_extended: false,
            })
        );
        assert_eq!(
            pinch_zoom_chord(-0.2),
            Some(TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL],
                key: vk::OEM_MINUS,
                is_extended: false,
            })
        );
        assert_eq!(pinch_zoom_chord(0.0), None);
        assert_eq!(pinch_zoom_chord(f32::NAN), None);
    }
}
