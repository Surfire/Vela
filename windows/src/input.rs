//! Win32 `SendInput` & synthetic Pen (`InjectSyntheticPointerInput`) dispatcher for mouse, wheel,
//! keyboard chords, native UTF-16 `KEYEVENTF_UNICODE` text injection (Chinese/Emoji),
//! `FastInputPacket` (`0x05`) binary pointer/scroll/stylus events, `SwitchSpace`, and `PinchZoom`.

use crate::keymap::{
    KeyTranslationMode, TranslatedKeyChord, is_extended_vk, pinch_zoom_chord, switch_space_chord,
    translate_key_chord, translate_key_chord_with_mode, vk,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use vela_protocol::{FastInputOp, FastInputPacket, InputEvent, ScrollPhase};

/// One low-level Win32 keyboard transition emitted by `KeyboardStateTracker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyAction {
    pub vk: u16,
    pub key_up: bool,
    pub is_extended: bool,
}

/// Returns `true` when `vk_code` is a standalone Windows modifier virtual key.
pub fn is_modifier_vk(vk_code: u16) -> bool {
    matches!(
        vk_code,
        vk::SHIFT
            | vk::CONTROL
            | vk::MENU
            | vk::LSHIFT
            | vk::RSHIFT
            | vk::LCONTROL
            | vk::RCONTROL
            | vk::LMENU
            | vk::RMENU
            | vk::LWIN
            | vk::RWIN
    )
}

#[derive(Clone, Debug)]
struct HeldKeyEntry {
    vk: u16,
    is_extended: bool,
    synth_mods: Vec<u16>,
}

/// Stateful keyboard modifier & chord hold tracker preventing premature modifier release on
/// hardware keyboards (`Shift+Arrow`, `Alt+Tab`) and stuck keys on remapped chords or disconnect.
#[derive(Default, Debug)]
pub struct KeyboardStateTracker {
    explicit_modifiers: HashSet<u16>,
    held_keys: HashMap<u16, HeldKeyEntry>,
    synthesized_mod_counts: HashMap<u16, usize>,
    translation_mode: KeyTranslationMode,
}

impl KeyboardStateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_translation_mode(&mut self, mode: KeyTranslationMode) {
        self.translation_mode = mode;
    }

    pub fn translation_mode(&self) -> KeyTranslationMode {
        self.translation_mode
    }

    fn is_modifier_physically_down(&self, mod_vk: u16) -> bool {
        self.explicit_modifiers.contains(&mod_vk)
            || self
                .synthesized_mod_counts
                .get(&mod_vk)
                .copied()
                .unwrap_or(0)
                > 0
    }

    /// Processes a Vela `InputEvent::Key` (`mac_keycode`, `modifiers`, `down`) and returns the
    /// exact sequence of Win32 virtual-key press/release transitions to inject.
    pub fn process_key(&mut self, mac_keycode: u16, modifiers: u32, down: bool) -> Vec<KeyAction> {
        let mut actions = Vec::new();

        if !down {
            // Release using the originally pressed entry for `mac_keycode` first, even if
            // modifiers changed before key-up (e.g. `⌘Q` -> `Alt+F4` where `⌘` released early).
            if let Some(entry) = self.held_keys.remove(&mac_keycode) {
                actions.push(KeyAction {
                    vk: entry.vk,
                    key_up: true,
                    is_extended: entry.is_extended,
                });
                for mod_vk in entry.synth_mods.into_iter().rev() {
                    let remaining = self
                        .synthesized_mod_counts
                        .get_mut(&mod_vk)
                        .map(|c| {
                            *c = c.saturating_sub(1);
                            *c
                        })
                        .unwrap_or(0);
                    if remaining == 0 {
                        self.synthesized_mod_counts.remove(&mod_vk);
                        if !self.explicit_modifiers.contains(&mod_vk) {
                            actions.push(KeyAction {
                                vk: mod_vk,
                                key_up: true,
                                is_extended: is_extended_vk(mod_vk),
                            });
                        }
                    }
                }
                return actions;
            }
        }

        let Some(chord) =
            translate_key_chord_with_mode(mac_keycode, modifiers, self.translation_mode)
        else {
            return actions;
        };

        if is_modifier_vk(chord.key) {
            if down {
                let already_down = self.is_modifier_physically_down(chord.key);
                self.explicit_modifiers.insert(chord.key);
                if !already_down {
                    actions.push(KeyAction {
                        vk: chord.key,
                        key_up: false,
                        is_extended: chord.is_extended,
                    });
                }
            } else {
                let was_explicit = self.explicit_modifiers.remove(&chord.key);
                if was_explicit
                    && self
                        .synthesized_mod_counts
                        .get(&chord.key)
                        .copied()
                        .unwrap_or(0)
                        == 0
                {
                    actions.push(KeyAction {
                        vk: chord.key,
                        key_up: true,
                        is_extended: chord.is_extended,
                    });
                }
            }
            return actions;
        }

        if down {
            // Key auto-repeat while already held: re-emit primary key down without double-counting
            // synthesized modifiers.
            if let Some(existing) = self.held_keys.get(&mac_keycode) {
                actions.push(KeyAction {
                    vk: existing.vk,
                    key_up: false,
                    is_extended: existing.is_extended,
                });
                return actions;
            }

            let mut synth_mods = Vec::new();
            for &mod_vk in &chord.modifiers {
                if !self.explicit_modifiers.contains(&mod_vk) {
                    let count = self.synthesized_mod_counts.entry(mod_vk).or_insert(0);
                    if *count == 0 {
                        actions.push(KeyAction {
                            vk: mod_vk,
                            key_up: false,
                            is_extended: is_extended_vk(mod_vk),
                        });
                    }
                    *count += 1;
                    synth_mods.push(mod_vk);
                }
            }
            actions.push(KeyAction {
                vk: chord.key,
                key_up: false,
                is_extended: chord.is_extended,
            });
            self.held_keys.insert(
                mac_keycode,
                HeldKeyEntry {
                    vk: chord.key,
                    is_extended: chord.is_extended,
                    synth_mods,
                },
            );
        } else {
            // Key-up for a key we didn't track as held (e.g. reconnected mid-press): pass through.
            actions.push(KeyAction {
                vk: chord.key,
                key_up: true,
                is_extended: chord.is_extended,
            });
        }

        actions
    }

    /// Releases every tracked non-modifier key, synthesized chord modifier, and explicit modifier
    /// so no key can ever remain stuck down after a disconnect or focus loss.
    pub fn release_all(&mut self) -> Vec<KeyAction> {
        let mut actions = Vec::new();
        let mut held_codes: Vec<u16> = self.held_keys.keys().copied().collect();
        held_codes.sort_unstable();
        for mac_code in held_codes {
            if let Some(entry) = self.held_keys.remove(&mac_code) {
                actions.push(KeyAction {
                    vk: entry.vk,
                    key_up: true,
                    is_extended: entry.is_extended,
                });
            }
        }

        let mut mods: Vec<u16> = self
            .synthesized_mod_counts
            .keys()
            .copied()
            .chain(self.explicit_modifiers.iter().copied())
            .collect();
        mods.sort_unstable();
        mods.dedup();
        self.synthesized_mod_counts.clear();
        self.explicit_modifiers.clear();

        for mod_vk in mods {
            actions.push(KeyAction {
                vk: mod_vk,
                key_up: true,
                is_extended: is_extended_vk(mod_vk),
            });
        }
        actions
    }
}

/// Releases all held virtual keys tracked by the process keyboard state (call on session teardown).
pub fn release_all_held_keys() {
    #[cfg(windows)]
    {
        windows_impl::release_all_keys_win32();
    }
}

/// Switches the active keyboard chord translation policy (Windows-native vs macOS-adaptive).
pub fn set_key_translation_mode(mode: KeyTranslationMode) {
    #[cfg(windows)]
    {
        windows_impl::set_key_translation_mode_win32(mode);
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
    }
}

enum InputWorkerCmd {
    Input {
        event: InputEvent,
        monitor_bounds: (i32, i32, i32, i32),
    },
    FastInput {
        pkt: FastInputPacket,
        monitor_bounds: (i32, i32, i32, i32),
    },
    SwitchSpace(i8),
    PinchZoom(f32),
    ClipboardText(String),
    ClipboardImage {
        mime: String,
        bytes: Vec<u8>,
    },
    SetKeyTranslationMode(KeyTranslationMode),
    ReleaseAllKeys,
    Shutdown,
}

/// Dedicated OS worker thread isolating all blocking Win32 `SendInput`, `SetThreadDesktop`, and
/// clipboard calls off Tokio runtime worker threads. Joins cleanly on drop.
pub struct Win32InputWorker {
    tx: mpsc::Sender<InputWorkerCmd>,
    pending_fast_moves: Arc<AtomicUsize>,
    join_handle: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl Win32InputWorker {
    /// Spawns the dedicated `"vela-win-input"` OS worker thread.
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<InputWorkerCmd>();
        let pending_fast_moves = Arc::new(AtomicUsize::new(0));
        let pending_bg = Arc::clone(&pending_fast_moves);

        let handle = std::thread::Builder::new()
            .name("vela-win-input".to_string())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        InputWorkerCmd::Input {
                            event,
                            monitor_bounds,
                        } => {
                            dispatch_input_event(&event, monitor_bounds);
                        }
                        InputWorkerCmd::FastInput {
                            pkt,
                            monitor_bounds,
                        } => {
                            if is_coalescible_fast_packet(&pkt) {
                                pending_bg.fetch_sub(1, Ordering::Relaxed);
                            }
                            dispatch_fast_input(&pkt, monitor_bounds);
                        }
                        InputWorkerCmd::SwitchSpace(direction) => {
                            dispatch_switch_space(direction);
                        }
                        InputWorkerCmd::PinchZoom(scale_delta) => {
                            dispatch_pinch_zoom(scale_delta);
                        }
                        InputWorkerCmd::ClipboardText(text) => {
                            if let Err(err) =
                                crate::clipboard::write_clipboard_text_transient(&text)
                            {
                                tracing::warn!("write_clipboard_text_transient failed: {err:#}");
                            }
                        }
                        InputWorkerCmd::ClipboardImage { mime, bytes } => {
                            if let Err(err) =
                                crate::clipboard::write_clipboard_image_transient(&mime, &bytes)
                            {
                                tracing::warn!("write_clipboard_image_transient failed: {err:#}");
                            }
                        }
                        InputWorkerCmd::SetKeyTranslationMode(mode) => {
                            set_key_translation_mode(mode);
                        }
                        InputWorkerCmd::ReleaseAllKeys => {
                            release_all_held_keys();
                        }
                        InputWorkerCmd::Shutdown => break,
                    }
                }
                release_all_held_keys();
            })
            .ok();

        Self {
            tx,
            pending_fast_moves,
            join_handle: std::sync::Mutex::new(handle),
        }
    }

    pub fn send_input(&self, event: InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
        let _ = self.tx.send(InputWorkerCmd::Input {
            event,
            monitor_bounds,
        });
    }

    pub fn send_fast_input(&self, pkt: FastInputPacket, monitor_bounds: (i32, i32, i32, i32)) {
        if is_coalescible_fast_packet(&pkt) {
            let depth = self.pending_fast_moves.load(Ordering::Relaxed);
            if depth >= 128 {
                return;
            }
            self.pending_fast_moves.fetch_add(1, Ordering::Relaxed);
        }
        if self
            .tx
            .send(InputWorkerCmd::FastInput {
                pkt,
                monitor_bounds,
            })
            .is_err()
            && is_coalescible_fast_packet(&pkt)
        {
            self.pending_fast_moves.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub fn send_switch_space(&self, direction: i8) {
        let _ = self.tx.send(InputWorkerCmd::SwitchSpace(direction));
    }

    pub fn send_pinch_zoom(&self, scale_delta: f32) {
        let _ = self.tx.send(InputWorkerCmd::PinchZoom(scale_delta));
    }

    pub fn send_clipboard_text(&self, text: String) {
        let _ = self.tx.send(InputWorkerCmd::ClipboardText(text));
    }

    pub fn send_clipboard_image(&self, mime: String, bytes: Vec<u8>) {
        let _ = self.tx.send(InputWorkerCmd::ClipboardImage { mime, bytes });
    }

    pub fn set_key_translation_mode(&self, mode: KeyTranslationMode) {
        let _ = self.tx.send(InputWorkerCmd::SetKeyTranslationMode(mode));
    }

    pub fn release_all_keys(&self) {
        let _ = self.tx.send(InputWorkerCmd::ReleaseAllKeys);
    }
}

impl Drop for Win32InputWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(InputWorkerCmd::Shutdown);
        if let Ok(mut guard) = self.join_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

fn is_coalescible_fast_packet(pkt: &FastInputPacket) -> bool {
    matches!(
        pkt.op_kind(),
        Ok(FastInputOp::PointerMove | FastInputOp::PointerDelta | FastInputOp::Scroll)
    )
}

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

/// Returns `true` when screen pixel point `pt` lies strictly inside `monitor_bounds`
/// `(left, top, width, height)`.
pub fn is_point_in_monitor(pt: (i32, i32), monitor_bounds: (i32, i32, i32, i32)) -> bool {
    let (ml, mt, mw, mh) = monitor_bounds;
    mw > 0
        && mh > 0
        && pt.0 >= ml
        && pt.0 < ml.saturating_add(mw)
        && pt.1 >= mt
        && pt.1 < mt.saturating_add(mh)
}

/// Applies a relative trackpad delta `(dx, dy)` while clamping strictly inside `monitor_bounds`
/// `(left, top, width, height)`.
///
/// If `cur_pos` is `Some((cx, cy))` and inside `monitor_bounds`, adds `(dx.round(), dy.round())`
/// to `(cx, cy)`. Otherwise (cursor is unknown or stranded on another monitor such as primary
/// `DISPLAY1` after login/unlock), teleports to the center of `monitor_bounds` first, applies
/// the delta, and clamps strictly inside `[left, left+width-1] x [top, top+height-1]`.
pub fn apply_clamped_delta_in_monitor(
    cur_pos: Option<(i32, i32)>,
    dx: f32,
    dy: f32,
    monitor_bounds: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (ml, mt, mw, mh) = monitor_bounds;
    let w = mw.max(1);
    let h = mh.max(1);
    let max_x = ml.saturating_add(w - 1);
    let max_y = mt.saturating_add(h - 1);

    let (base_x, base_y) = match cur_pos {
        Some(pos) if is_point_in_monitor(pos, (ml, mt, w, h)) => pos,
        _ => (ml.saturating_add(w / 2), mt.saturating_add(h / 2)),
    };

    let step_x = if dx.is_finite() {
        dx.round().clamp(-100_000.0, 100_000.0) as i32
    } else {
        0
    };
    let step_y = if dy.is_finite() {
        dy.round().clamp(-100_000.0, 100_000.0) as i32
    } else {
        0
    };

    (
        base_x.saturating_add(step_x).clamp(ml, max_x),
        base_y.saturating_add(step_y).clamp(mt, max_y),
    )
}

/// Maps an absolute desktop pixel coordinate `(abs_x, abs_y)` into the Windows virtual desktop
/// `[0..=65535]` coordinate space for `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, targeting
/// the pixel center so every single-pixel step survives Win32 coordinate scaling cleanly.
pub fn map_screen_px_to_virtual_desktop(
    abs_x: i32,
    abs_y: i32,
    virtual_desktop: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (vl, vt, vw, vh) = virtual_desktop;
    let vx = (((f64::from(abs_x) - f64::from(vl) + 0.5) * 65536.0) / f64::from(vw.max(1)))
        .floor()
        .clamp(0.0, 65535.0) as i32;
    let vy = (((f64::from(abs_y) - f64::from(vt) + 0.5) * 65536.0) / f64::from(vh.max(1)))
        .floor()
        .clamp(0.0, 65535.0) as i32;
    (vx, vy)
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

/// Returns `true` when `ch` should be typed on Windows LogonUI using hardware `VkKeyScanW` +
/// `MapVirtualKeyW(MAPVK_VK_TO_VSC)` scancodes instead of `KEYEVENTF_UNICODE` fallback.
///
/// Printable ASCII characters (`' '..='~'`) use hardware VK + scancode injection so Windows 11
/// LogonUI / Windows Hello PIN boxes never drop characters; non-ASCII characters fall back to
/// `KEYEVENTF_UNICODE`.
pub fn classify_unlock_char_vk(ch: char) -> bool {
    ch.is_ascii() && !ch.is_ascii_control()
}

/// Types an unlock PIN/password onto Windows `Winlogon` / LogonUI using hardware virtual-key +
/// scancode `SendInput` events with deliberate pacing so Windows 11 LogonUI never drops input.
///
/// When `wake_curtain_first` is `true`, invokes `SendSAS` + hardware `VK_SPACE` and waits `700ms`
/// for the lock-screen wallpaper curtain to slide up and focus the credential field, then clears
/// any stale text with hardware `Ctrl+A` + `Backspace` before typing and optionally submitting
/// hardware `VK_RETURN`.
pub fn dispatch_winlogon_unlock_text(text: &str, wake_curtain_first: bool, press_enter: bool) {
    #[cfg(windows)]
    {
        windows_impl::dispatch_winlogon_unlock_text_win32(text, wake_curtain_first, press_enter);
    }
    #[cfg(not(windows))]
    {
        let _ = (text, wake_curtain_first, press_enter);
    }
}

/// Win32 `VK_INSERT` (`0x2D`), an extended navigation/editing key used for universal
/// `Shift+Insert` terminal paste.
pub const VK_INSERT: u16 = 0x2D;

/// Modern standalone terminal emulators where `Ctrl+Shift+V` is the canonical paste chord.
const CTRL_SHIFT_V_TERMINAL_EXES: &[&str] = &[
    "windowsterminal.exe",
    "wt.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "kitty.exe",
    "tabby.exe",
    "hyper.exe",
];

/// Classic Windows consoles, shells, POSIX terminals, and IDEs with integrated terminals where
/// `Shift+Insert` pastes cleanly without colliding with editor shortcuts (e.g. VS Code `Ctrl+Shift+V`).
const SHIFT_INSERT_TERMINAL_EXES: &[&str] = &[
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "mintty.exe",
    "wsl.exe",
    "putty.exe",
    "code.exe",
    "code - insiders.exe",
    "cursor.exe",
    "windsurf.exe",
    "idea64.exe",
    "clion64.exe",
    "pycharm64.exe",
    "devenv.exe",
    "zed.exe",
];

fn normalized_exe_leaf(exe_name: &str) -> Option<String> {
    let trimmed = exe_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let leaf = trimmed
        .rsplit(['\\', '/'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(leaf.to_ascii_lowercase())
}

/// Returns `true` when `exe_name` (either a bare filename like `"WindowsTerminal.exe"` or a full
/// path like `"C:\\Windows\\System32\\cmd.exe"`) identifies a Windows terminal or IDE terminal host.
pub fn is_terminal_process_name(exe_name: &str) -> bool {
    let Some(lower) = normalized_exe_leaf(exe_name) else {
        return false;
    };
    CTRL_SHIFT_V_TERMINAL_EXES.contains(&lower.as_str())
        || SHIFT_INSERT_TERMINAL_EXES.contains(&lower.as_str())
}

/// Paste chord used by Windows transient-clipboard multiline terminal paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalPasteShortcut {
    /// `Shift+Insert` — universal across conhost, cmd, PowerShell, mintty, PuTTY, and IDEs.
    ShiftInsert,
    /// `Ctrl+Shift+V` — standard paste chord for modern GPU/Electron terminal emulators.
    CtrlShiftV,
}

impl TerminalPasteShortcut {
    /// Returns the translated Win32 key chord for this paste shortcut.
    pub fn paste_chord(self) -> TranslatedKeyChord {
        match self {
            Self::ShiftInsert => TranslatedKeyChord {
                modifiers: vec![vk::LSHIFT],
                key: VK_INSERT,
                is_extended: true,
            },
            Self::CtrlShiftV => TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL, vk::LSHIFT],
                key: b'V' as u16,
                is_extended: false,
            },
        }
    }
}

/// Pure routing decision produced by `plan_text_commit(...)` for `InputEvent::TextCommit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextCommitPlan {
    /// Empty string — no-op.
    Empty,
    /// Direct UTF-16 `KEYEVENTF_UNICODE` injection (zero clipboard pollution).
    UnicodeSendInput { text: String },
    /// Atomic transient clipboard paste (`CF_UNICODETEXT` + history-exclusion markers + paste
    /// shortcut + delayed restore when clipboard sequence is unchanged). Never injects raw
    /// `\x1b[200~` escape bytes and never auto-appends Enter.
    TransientClipboardPaste {
        text: String,
        shortcut: TerminalPasteShortcut,
    },
}

/// Normalizes CRLF (`\r\n`) and standalone CR (`\r`) to LF (`\n`) without ever appending
/// a trailing newline or Enter.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Plans how `InputEvent::TextCommit` should be injected on Windows:
/// - Multiline text (`\n` / `\r`) with `bracketed_paste_if_multiline == true` targeting a
///   recognized terminal/IDE routes through `TransientClipboardPaste` (normalizing `\r\n`/`\r`
///   to `\n`, never injecting raw `\x1b[200~` escape bytes and never auto-appending Enter).
/// - Single-line text, `bracketed_paste_if_multiline == false`, and ordinary non-terminal editors
///   stay on direct UTF-16 `KEYEVENTF_UNICODE` (`UnicodeSendInput`) with zero clipboard touch.
pub fn plan_text_commit(
    text: &str,
    bracketed_paste_if_multiline: bool,
    foreground_process_name: Option<&str>,
) -> TextCommitPlan {
    if text.is_empty() {
        return TextCommitPlan::Empty;
    }
    let normalized = normalize_newlines(text);
    let is_multiline = text.contains('\n') || text.contains('\r');
    if bracketed_paste_if_multiline
        && is_multiline
        && let Some(proc_name) = foreground_process_name
        && let Some(lower) = normalized_exe_leaf(proc_name)
    {
        if CTRL_SHIFT_V_TERMINAL_EXES.contains(&lower.as_str()) {
            return TextCommitPlan::TransientClipboardPaste {
                text: normalized,
                shortcut: TerminalPasteShortcut::CtrlShiftV,
            };
        }
        if SHIFT_INSERT_TERMINAL_EXES.contains(&lower.as_str()) {
            return TextCommitPlan::TransientClipboardPaste {
                text: normalized,
                shortcut: TerminalPasteShortcut::ShiftInsert,
            };
        }
    }
    TextCommitPlan::UnicodeSendInput { text: normalized }
}

/// Pure guard ensuring saved clipboard contents are only restored if no external copy changed
/// Win32 `GetClipboardSequenceNumber()` during the 180ms transient paste window.
pub fn should_restore_clipboard_seq(current_seq: u32, expected_seq: u32) -> bool {
    current_seq == expected_seq
}

/// Encodes a UTF-8 string into UTF-16 code units suitable for Win32 `KEYEVENTF_UNICODE`.
/// Normalizes `\r\n` and `\r` to `\n` and never appends trailing newlines on its own.
pub fn encode_unicode_units(text: &str) -> Vec<u16> {
    let normalized = normalize_newlines(text);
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
/// Uses a brief modifier settling interval so Windows 11 Explorer reliably catches the shell
/// Virtual Desktop hotkey without dropping the arrow key or triggering a stray Start Menu open.
pub fn dispatch_switch_space(direction: i8) {
    if let Some(chord) = switch_space_chord(direction) {
        send_translated_shell_chord_tap(&chord);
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

/// Sends a shell-level shortcut chord with short modifier settling delays between modifier down,
/// primary key tap, and modifier release (reliable for Windows 11 Explorer `Ctrl+Win+Arrow`).
pub fn send_translated_shell_chord_tap(chord: &TranslatedKeyChord) {
    #[cfg(windows)]
    {
        windows_impl::send_spaced_chord_tap(chord, std::time::Duration::from_millis(12));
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
    use super::{
        KeyAction, KeyboardStateTracker, TerminalPasteShortcut, TextCommitPlan,
        apply_clamped_delta_in_monitor, classify_unlock_char_vk, encode_unicode_units,
        is_point_in_monitor, map_norm_to_virtual_desktop, map_screen_px_to_virtual_desktop,
        map_stylus_to_pen_params, plan_text_commit, should_restore_clipboard_seq,
    };
    use crate::keymap::{TranslatedKeyChord, is_extended_vk, vk};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use vela_protocol::{FastInputPacket, InputEvent, MouseButton};
    use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, POINT};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Controls::{
        CreateSyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT,
        POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
        MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanW,
    };
    use windows::Win32::UI::Input::Pointer::{
        InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
        POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
        POINTER_INFO, POINTER_PEN_INFO,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
        PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_FLAG_NONE, PEN_MASK_PRESSURE,
        PEN_MASK_TILT_X, PEN_MASK_TILT_Y, PT_PEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    use windows_core::{PCWSTR, PWSTR};

    struct SyntheticPenState {
        device_raw: isize,
        init_attempted: bool,
        was_in_contact: bool,
        was_in_range: bool,
    }

    static PEN_STATE: OnceLock<Mutex<SyntheticPenState>> = OnceLock::new();
    static KEYBOARD_STATE: OnceLock<Mutex<KeyboardStateTracker>> = OnceLock::new();

    fn keyboard_state() -> &'static Mutex<KeyboardStateTracker> {
        KEYBOARD_STATE.get_or_init(|| Mutex::new(KeyboardStateTracker::new()))
    }

    fn send_key_actions(actions: &[KeyAction]) {
        if actions.is_empty() {
            return;
        }
        let seq: Vec<INPUT> = actions
            .iter()
            .map(|a| vk_input(a.vk, a.key_up, a.is_extended))
            .collect();
        send_inputs(&seq);
    }

    pub fn release_all_keys_win32() {
        let actions = keyboard_state()
            .lock()
            .map(|mut tracker| tracker.release_all())
            .unwrap_or_default();
        send_key_actions(&actions);
    }

    pub fn set_key_translation_mode_win32(mode: super::KeyTranslationMode) {
        if let Ok(mut tracker) = keyboard_state().lock() {
            tracker.set_translation_mode(mode);
        }
    }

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
        let scan = unsafe { MapVirtualKeyW(u32::from(vk_code), MAPVK_VK_TO_VSC) } as u16;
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
                    wScan: scan,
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

    fn hw_vk_input(vk_code: u16, key_up: bool) -> INPUT {
        vk_input(vk_code, key_up, is_extended_vk(vk_code))
    }

    pub fn dispatch_winlogon_unlock_text_win32(
        text: &str,
        wake_curtain_first: bool,
        press_enter: bool,
    ) {
        ensure_input_desktop_if_system();

        if wake_curtain_first {
            let _ = crate::lock_screen::trigger_secure_attention_sequence();
            send_inputs(&[hw_vk_input(vk::SPACE, false), hw_vk_input(vk::SPACE, true)]);
            std::thread::sleep(Duration::from_millis(700));
        }

        ensure_input_desktop_if_system();

        // Clear any stale characters left in LogonUI's PIN/Password box with hardware Ctrl+A + Backspace.
        send_inputs(&[hw_vk_input(vk::CONTROL, false)]);
        std::thread::sleep(Duration::from_millis(25));
        send_inputs(&[
            hw_vk_input(b'A' as u16, false),
            hw_vk_input(b'A' as u16, true),
        ]);
        std::thread::sleep(Duration::from_millis(25));
        send_inputs(&[hw_vk_input(vk::CONTROL, true)]);
        std::thread::sleep(Duration::from_millis(25));
        send_inputs(&[hw_vk_input(vk::BACK, false), hw_vk_input(vk::BACK, true)]);
        std::thread::sleep(Duration::from_millis(80));

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if classify_unlock_char_vk(ch) {
                let scan_res = unsafe { VkKeyScanW(ch as u16) };
                if scan_res != -1 && (scan_res & 0xFF) != 0xFF {
                    let vk_code = (scan_res & 0xFF) as u16;
                    let need_shift = (scan_res & 0x0100) != 0;
                    let need_ctrl = (scan_res & 0x0200) != 0;
                    let need_alt = (scan_res & 0x0400) != 0;
                    let mut seq = Vec::with_capacity(8);
                    if need_ctrl {
                        seq.push(hw_vk_input(vk::CONTROL, false));
                    }
                    if need_alt {
                        seq.push(hw_vk_input(vk::MENU, false));
                    }
                    if need_shift {
                        seq.push(hw_vk_input(vk::SHIFT, false));
                    }
                    seq.push(hw_vk_input(vk_code, false));
                    seq.push(hw_vk_input(vk_code, true));
                    if need_shift {
                        seq.push(hw_vk_input(vk::SHIFT, true));
                    }
                    if need_alt {
                        seq.push(hw_vk_input(vk::MENU, true));
                    }
                    if need_ctrl {
                        seq.push(hw_vk_input(vk::CONTROL, true));
                    }
                    send_inputs(&seq);
                    std::thread::sleep(Duration::from_millis(22));
                    continue;
                }
            }

            let mut utf16 = [0u16; 2];
            let units = ch.encode_utf16(&mut utf16);
            let mut seq = Vec::with_capacity(units.len() * 2);
            for &unit in units.iter() {
                seq.push(unicode_input(unit, false));
                seq.push(unicode_input(unit, true));
            }
            send_inputs(&seq);
            std::thread::sleep(Duration::from_millis(22));
        }

        if press_enter {
            std::thread::sleep(Duration::from_millis(100));
            send_inputs(&[
                hw_vk_input(vk::RETURN, false),
                hw_vk_input(vk::RETURN, true),
            ]);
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

    pub fn send_spaced_chord_tap(chord: &TranslatedKeyChord, settle: Duration) {
        let mod_downs: Vec<INPUT> = chord
            .modifiers
            .iter()
            .map(|&m| vk_input(m, false, is_extended_vk(m)))
            .collect();
        let key_tap = [
            vk_input(chord.key, false, chord.is_extended),
            vk_input(chord.key, true, chord.is_extended),
        ];
        let mod_ups: Vec<INPUT> = chord
            .modifiers
            .iter()
            .rev()
            .map(|&m| vk_input(m, true, is_extended_vk(m)))
            .collect();
        send_inputs(&mod_downs);
        std::thread::sleep(settle);
        send_inputs(&key_tap);
        std::thread::sleep(settle);
        send_inputs(&mod_ups);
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

    struct SavedClipboardSnapshot {
        entries: Vec<(u32, Vec<u8>)>,
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_format(name: &str) -> u32 {
        let w = to_wide_null(name);
        unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(w.as_ptr())) }
    }

    fn open_clipboard_with_retry() -> bool {
        for attempt in 0..4 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return true;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        false
    }

    fn read_hglobal_format_bytes(format: u32) -> Option<Vec<u8>> {
        if format == 0 || unsafe { IsClipboardFormatAvailable(format) }.is_err() {
            return None;
        }
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        let hmem = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hmem) };
        if size == 0 || size > 32 * 1024 * 1024 {
            return None;
        }
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            return None;
        }
        let mut out = vec![0u8; size];
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), size);
            let _ = GlobalUnlock(hmem);
        }
        Some(out)
    }

    fn set_hglobal_format_bytes(format: u32, bytes: &[u8]) -> bool {
        if format == 0 || bytes.is_empty() {
            return false;
        }
        let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
            return false;
        };
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hmem);
        }
        if unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) }.is_err() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return false;
        }
        true
    }

    fn set_transient_clipboard_markers() {
        let zero_dword = 0u32.to_le_bytes();
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_EXCLUDE_FROM_MONITOR),
            &zero_dword,
        );
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_CAN_INCLUDE_IN_HISTORY),
            &zero_dword,
        );
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_CAN_UPLOAD_TO_CLOUD),
            &zero_dword,
        );
    }

    fn foreground_process_name() -> Option<String> {
        ensure_input_desktop_if_system();
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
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

    fn swap_clipboard_with_transient_text(text: &str) -> Option<(SavedClipboardSnapshot, u32)> {
        ensure_input_desktop_if_system();
        if !open_clipboard_with_retry() {
            return None;
        }
        let snapshot = {
            let _guard = ClipboardGuard;
            let formats = [
                u32::from(CF_UNICODETEXT.0),
                u32::from(CF_DIB.0),
                reg_format("PNG"),
            ];
            let mut entries = Vec::new();
            for fmt in formats {
                if let Some(bytes) = read_hglobal_format_bytes(fmt) {
                    entries.push((fmt, bytes));
                }
            }
            if unsafe { EmptyClipboard() }.is_err() {
                return None;
            }
            let wide = to_wide_null(text);
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    wide.as_ptr().cast::<u8>(),
                    wide.len() * std::mem::size_of::<u16>(),
                )
            };
            if !set_hglobal_format_bytes(u32::from(CF_UNICODETEXT.0), bytes) {
                return None;
            }
            set_transient_clipboard_markers();
            SavedClipboardSnapshot { entries }
        };
        let expected_seq = unsafe { GetClipboardSequenceNumber() };
        Some((snapshot, expected_seq))
    }

    fn restore_clipboard_snapshot(snapshot: &SavedClipboardSnapshot) {
        ensure_input_desktop_if_system();
        if !open_clipboard_with_retry() {
            return;
        }
        let _guard = ClipboardGuard;
        if unsafe { EmptyClipboard() }.is_err() {
            return;
        }
        for (fmt, bytes) in &snapshot.entries {
            let _ = set_hglobal_format_bytes(*fmt, bytes);
        }
        if !snapshot.entries.is_empty() {
            set_transient_clipboard_markers();
        }
    }

    fn send_unicode_text(text: &str) {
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

    fn paste_with_transient_clipboard_win32(text: &str, shortcut: TerminalPasteShortcut) {
        let Some((snapshot, expected_seq)) = swap_clipboard_with_transient_text(text) else {
            tracing::warn!(
                "transient terminal paste skipped: atomic clipboard swap failed (refusing raw newline execution)"
            );
            return;
        };
        let chord = shortcut.paste_chord();
        send_spaced_chord_tap(&chord, Duration::from_millis(8));

        // Restore previous clipboard asynchronously (never blocking vela-win-input) ONLY if
        // no external copy modified the clipboard during the 180ms paste window.
        let _ = std::thread::Builder::new()
            .name("vela-win-clip-restore".to_string())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(180));
                let current_seq = unsafe { GetClipboardSequenceNumber() };
                if should_restore_clipboard_seq(current_seq, expected_seq) {
                    restore_clipboard_snapshot(&snapshot);
                }
            });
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
                let cur = current_cursor_pos();
                let inside = cur.is_some_and(|p| is_point_in_monitor(p, monitor_bounds));
                let (nx, ny) = apply_clamped_delta_in_monitor(cur, *dx, *dy, monitor_bounds);
                if !inside || cur != Some((nx, ny)) {
                    let (vx, vy) = map_screen_px_to_virtual_desktop(nx, ny, virtual_desktop_rect());
                    send_inputs(&[mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    )]);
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
                } else {
                    let cur = current_cursor_pos();
                    if !cur.is_some_and(|p| is_point_in_monitor(p, monitor_bounds)) {
                        let (cx, cy) =
                            apply_clamped_delta_in_monitor(None, 0.0, 0.0, monitor_bounds);
                        let (vx, vy) =
                            map_screen_px_to_virtual_desktop(cx, cy, virtual_desktop_rect());
                        seq.push(mouse_input(
                            vx,
                            vy,
                            0,
                            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        ));
                    }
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
                let actions = keyboard_state()
                    .lock()
                    .map(|mut tracker| tracker.process_key(*mac_keycode, *modifiers, *down))
                    .unwrap_or_default();
                send_key_actions(&actions);
            }
            InputEvent::TextCommit {
                text,
                bracketed_paste_if_multiline,
            } => {
                let fg_proc = if *bracketed_paste_if_multiline
                    && (text.contains('\n') || text.contains('\r'))
                {
                    foreground_process_name()
                } else {
                    None
                };
                match plan_text_commit(text, *bracketed_paste_if_multiline, fg_proc.as_deref()) {
                    TextCommitPlan::Empty => {}
                    TextCommitPlan::UnicodeSendInput { text: payload } => {
                        send_unicode_text(&payload);
                    }
                    TextCommitPlan::TransientClipboardPaste {
                        text: payload,
                        shortcut,
                    } => {
                        paste_with_transient_clipboard_win32(&payload, shortcut);
                    }
                }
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

    #[test]
    fn clamped_delta_teleports_off_primary_monitor_and_stays_inside_virtual_display() {
        // Corner-placed virtual display at (2560, 1440), size 1600x2560
        let vdd = (2560, 1440, 1600, 2560);

        // Cursor stranded on primary monitor (500, 500) -> warps to center (3360, 2720) + delta
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((500, 500)), 12.4, -7.6, vdd),
            (3360 + 12, 2720 - 8)
        );
        // Unknown cursor pos -> also starts from center
        assert_eq!(
            apply_clamped_delta_in_monitor(None, 0.0, 0.0, vdd),
            (3360, 2720)
        );
        // Cursor already inside virtual display -> applies relative delta and clamps to edges
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((2570, 1450)), -50.0, -50.0, vdd),
            (2560, 1440)
        );
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((4150, 3990)), 100.0, 100.0, vdd),
            (2560 + 1600 - 1, 1440 + 2560 - 1)
        );
        // Non-finite delta does not corrupt cursor position
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((3000, 2000)), f32::NAN, f32::INFINITY, vdd),
            (3000, 2000)
        );
    }

    #[test]
    fn maps_screen_pixels_to_virtual_desktop_without_single_pixel_stalling() {
        let vdesk = (0, 0, 3840, 2160);
        let (x0, y0) = map_screen_px_to_virtual_desktop(0, 0, vdesk);
        let (x1, y1) = map_screen_px_to_virtual_desktop(1, 1, vdesk);
        assert_eq!((x0 as u64 * 3840) / 65536, 0);
        assert_eq!((y0 as u64 * 2160) / 65536, 0);
        assert_eq!((x1 as u64 * 3840) / 65536, 1);
        assert_eq!((y1 as u64 * 2160) / 65536, 1);

        let (xm, ym) = map_screen_px_to_virtual_desktop(3839, 2159, vdesk);
        assert_eq!((xm as u64 * 3840) / 65536, 3839);
        assert_eq!((ym as u64 * 2160) / 65536, 2159);
    }

    #[test]
    fn classifies_unlock_chars_between_hardware_vk_and_unicode_fallback() {
        for ch in ['a', 'Z', '0', '9', '!', '@', '#', ' ', '~', '-', '_'] {
            assert!(
                classify_unlock_char_vk(ch),
                "expected printable ASCII '{ch}' to use hardware VK"
            );
        }
        for ch in ['你', 'é', '🚀', '\n', '\r', '\t', '\0'] {
            assert!(
                !classify_unlock_char_vk(ch),
                "expected '{ch:?}' to NOT use hardware VK"
            );
        }
    }

    #[test]
    fn keyboard_state_tracker_preserves_explicit_modifier_holds_and_releases_chords_cleanly() {
        use crate::keymap::{mac_modifiers, vk};

        let mut tracker = KeyboardStateTracker::new();

        // 1. Hardware keyboard holds Shift (mac_keycode 56), taps Right (124) twice, releases Shift.
        assert_eq!(
            tracker.process_key(56, mac_modifiers::SHIFT, true),
            vec![KeyAction {
                vk: vk::LSHIFT,
                key_up: false,
                is_extended: false
            }]
        );
        assert_eq!(
            tracker.process_key(124, mac_modifiers::SHIFT, true),
            vec![KeyAction {
                vk: vk::RIGHT,
                key_up: false,
                is_extended: true
            }]
        );
        assert_eq!(
            tracker.process_key(124, mac_modifiers::SHIFT, false),
            vec![KeyAction {
                vk: vk::RIGHT,
                key_up: true,
                is_extended: true
            }]
        );
        assert_eq!(
            tracker.process_key(56, 0, false),
            vec![KeyAction {
                vk: vk::LSHIFT,
                key_up: true,
                is_extended: false
            }]
        );

        // 2. Soft shortcut button sends Cmd+Q (mac_keycode 12 -> Alt+F4) and releases key even
        //    if modifiers already cleared before key-up.
        assert_eq!(
            tracker.process_key(12, mac_modifiers::COMMAND, true),
            vec![
                KeyAction {
                    vk: vk::LMENU,
                    key_up: false,
                    is_extended: false
                },
                KeyAction {
                    vk: vk::F4,
                    key_up: false,
                    is_extended: false
                },
            ]
        );
        assert_eq!(
            tracker.process_key(12, 0, false),
            vec![
                KeyAction {
                    vk: vk::F4,
                    key_up: true,
                    is_extended: false
                },
                KeyAction {
                    vk: vk::LMENU,
                    key_up: true,
                    is_extended: false
                },
            ]
        );

        // 3. Disconnect releases every held key and modifier cleanly.
        let _ = tracker.process_key(8, mac_modifiers::COMMAND, true);
        let released = tracker.release_all();
        assert!(released.contains(&KeyAction {
            vk: b'C' as u16,
            key_up: true,
            is_extended: false
        }));
        assert!(released.contains(&KeyAction {
            vk: vk::LCONTROL,
            key_up: true,
            is_extended: false
        }));
        assert!(tracker.release_all().is_empty());
    }

    #[test]
    fn win32_input_worker_spawns_and_joins_cleanly() {
        let worker = Win32InputWorker::spawn();
        worker.release_all_keys();
        drop(worker);
    }

    #[test]
    fn terminal_process_name_classifier_handles_bare_and_full_paths() {
        for exe in [
            "WindowsTerminal.exe",
            "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal\\wt.exe",
            "C:\\Windows\\System32\\conhost.exe",
            "CMD.EXE",
            "powershell.exe",
            "pwsh.exe",
            "C:/Program Files/Git/usr/bin/mintty.exe",
            "alacritty.exe",
            "wezterm-gui.exe",
            "kitty.exe",
            "Code.exe",
            "C:\\Users\\dev\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe",
            "cursor.exe",
            "idea64.exe",
        ] {
            assert!(
                is_terminal_process_name(exe),
                "expected '{exe}' to classify as terminal/IDE"
            );
        }

        for non_term in [
            "",
            "   ",
            "notepad.exe",
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "WINWORD.EXE",
            "explorer.exe",
            "WeChat.exe",
        ] {
            assert!(
                !is_terminal_process_name(non_term),
                "expected '{non_term}' to NOT classify as terminal/IDE"
            );
        }
    }

    #[test]
    fn normalize_newlines_converts_crlf_and_cr_without_appending_enter() {
        assert_eq!(
            normalize_newlines("git status\r\necho hi\rls -la"),
            "git status\necho hi\nls -la"
        );
        assert_eq!(normalize_newlines("你好世界"), "你好世界");
        assert!(!normalize_newlines("echo 1").ends_with('\n'));
        assert!(!normalize_newlines("echo 1").ends_with('\r'));
    }

    #[test]
    fn plan_text_commit_routes_terminal_multiline_safely_and_keeps_editors_unicode() {
        assert_eq!(
            plan_text_commit("", true, Some("WindowsTerminal.exe")),
            TextCommitPlan::Empty
        );

        // Modern Windows Terminal multiline -> TransientClipboardPaste with Ctrl+Shift+V
        let wt_plan = plan_text_commit(
            "git status\r\ngit diff\rls",
            true,
            Some("C:\\Program Files\\WindowsApps\\WindowsTerminal.exe"),
        );
        assert_eq!(
            wt_plan,
            TextCommitPlan::TransientClipboardPaste {
                text: "git status\ngit diff\nls".into(),
                shortcut: TerminalPasteShortcut::CtrlShiftV,
            }
        );
        if let TextCommitPlan::TransientClipboardPaste { text, shortcut } = wt_plan {
            assert!(!text.contains("\x1b[200~"));
            assert!(!text.contains("\x1b[201~"));
            assert!(!text.ends_with('\n'));
            assert_eq!(
                shortcut.paste_chord(),
                TranslatedKeyChord {
                    modifiers: vec![vk::LCONTROL, vk::LSHIFT],
                    key: b'V' as u16,
                    is_extended: false,
                }
            );
        }

        // Classic console / mintty / VS Code multiline -> Shift+Insert (avoids VS Code Ctrl+Shift+V conflict)
        for proc_name in [
            "conhost.exe",
            "cmd.exe",
            "pwsh.exe",
            "mintty.exe",
            "Code.exe",
        ] {
            let plan = plan_text_commit("line1\r\nline2", true, Some(proc_name));
            assert_eq!(
                plan,
                TextCommitPlan::TransientClipboardPaste {
                    text: "line1\nline2".into(),
                    shortcut: TerminalPasteShortcut::ShiftInsert,
                },
                "expected ShiftInsert clipboard paste for {proc_name}"
            );
        }
        assert_eq!(
            TerminalPasteShortcut::ShiftInsert.paste_chord(),
            TranslatedKeyChord {
                modifiers: vec![vk::LSHIFT],
                key: VK_INSERT,
                is_extended: true,
            }
        );

        // Single-line terminal commit stays on direct UTF-16 KEYEVENTF_UNICODE (zero clipboard touch)
        assert_eq!(
            plan_text_commit("ls -la", true, Some("WindowsTerminal.exe")),
            TextCommitPlan::UnicodeSendInput {
                text: "ls -la".into(),
            }
        );

        // Multiline with bracketed_paste_if_multiline=false stays on UnicodeSendInput
        assert_eq!(
            plan_text_commit("echo 1\necho 2", false, Some("WindowsTerminal.exe")),
            TextCommitPlan::UnicodeSendInput {
                text: "echo 1\necho 2".into(),
            }
        );

        // Ordinary non-terminal editor multiline stays on clean UnicodeSendInput with ZERO \x1b[200~ leakage
        let notepad_plan = plan_text_commit("第一行\r\n第二行", true, Some("notepad.exe"));
        assert_eq!(
            notepad_plan,
            TextCommitPlan::UnicodeSendInput {
                text: "第一行\n第二行".into(),
            }
        );
        if let TextCommitPlan::UnicodeSendInput { text } = notepad_plan {
            assert!(!text.contains("\x1b[200~"));
            assert!(!text.contains("\x1b[201~"));
        }

        // Unknown foreground process falls back safely to UnicodeSendInput
        assert_eq!(
            plan_text_commit("a\nb", true, None),
            TextCommitPlan::UnicodeSendInput {
                text: "a\nb".into(),
            }
        );

        // Clipboard sequence restore guard
        assert!(should_restore_clipboard_seq(99, 99));
        assert!(!should_restore_clipboard_seq(100, 99));
    }
}
