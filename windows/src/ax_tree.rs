//! On-demand, bounded sparse Windows UI Automation (UIA) tree capture, `element_token`
//! semantic executor, `AxInspectRequest` parity, and Host permission-tier gate.
//!
//! Hard engineering invariants:
//! - Runs on a dedicated background COM MTA worker thread (`ConnectionTimeout = 80ms`,
//!   `TransactionTimeout = 80ms`, wall-clock budget `<= 250ms`, `max_depth <= 6`, `max_nodes <= 150`).
//! - Never registers permanent UIA event listeners or blocks the Win32 UI / video hot paths.
//! - Hard zero-read invariant on password fields: checks `UIA_IsPasswordPropertyId` /
//!   `ES_PASSWORD` BEFORE ever reading `UIA_ValueValuePropertyId` or `ValuePattern::CurrentValue`.

use crate::windows_mgr::{DisplayPlacementBounds, resolve_strict_display_target};
use vela_protocol::{AX_TREE_MAX_DEPTH, AX_TREE_MAX_NODES, AxElementNode, ControlMessage};
use vela_transport::ClientPermissionTier;

/// Default maximum number of intersecting top-level windows traversed on a target display
/// when `window_id` is omitted.
pub const AX_TREE_MAX_DISPLAY_WINDOWS: usize = 4;

/// Candidate top-level window metadata (Z-order) used for display-scoped UIA window selection
/// and off-display culling before touching COM/UIA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayWindowCandidate {
    pub window_id: u32,
    /// `(left, top, width, height)` in virtual-desktop screen pixels (may have negative origin).
    pub rect: (i32, i32, i32, i32),
    pub is_foreground: bool,
}

/// Structured result of an on-demand sparse UIA tree capture.
#[derive(Debug, Clone, PartialEq)]
pub struct WinAxTreeCapture {
    pub generation: u32,
    pub window_id: Option<u32>,
    pub truncated: bool,
    pub elapsed_ms: u16,
    pub elements: Vec<AxElementNode>,
}

/// Structured result of executing an action against a snapshot-bound `element_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinAxActionOutcome {
    pub ok: bool,
    pub error_code: Option<String>,
    pub message: String,
    pub retryable: bool,
}

/// Hard OS-boundary security predicate: returns `true` for password / secure input fields.
/// Callers MUST invoke this BEFORE reading UIA `Value` or text pattern contents.
pub fn is_secure_password_control(
    is_password_prop: bool,
    control_type_name: &str,
    class_name: &str,
    name: &str,
) -> bool {
    if is_password_prop {
        return true;
    }
    let lower_class = class_name.to_ascii_lowercase();
    let lower_role = control_type_name.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    lower_class.contains("passwordbox")
        || lower_role.contains("securetextfield")
        || (lower_role.contains("edit") && lower_class.contains("password"))
        || (lower_role.contains("edit") && lower_name == "password")
}

/// Clamps requested tree traversal depth & node bounds to hard host safety ceilings.
pub fn clamp_tree_limits(max_depth: u8, max_nodes: u16) -> (u8, usize) {
    let depth = if max_depth == 0 {
        5
    } else {
        max_depth.clamp(1, AX_TREE_MAX_DEPTH)
    };
    let nodes = if max_nodes == 0 {
        120
    } else {
        usize::from(max_nodes.clamp(1, AX_TREE_MAX_NODES))
    };
    (depth, nodes)
}

/// Formats a snapshot-bound generation token (`"s<8hex>:<index>"`).
pub fn format_token(generation: u32, index: usize) -> String {
    format!("s{generation:08x}:{index}")
}

/// Parses `"s<8hex>:<index>"` into `(generation, index)`.
pub fn parse_token(raw: &str) -> Option<(u32, usize)> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('s')?;
    let (gen_str, idx_str) = rest.split_once(':')?;
    if gen_str.len() != 8 {
        return None;
    }
    let gen_id = u32::from_str_radix(gen_str, 16).ok()?;
    if gen_id == 0 {
        return None;
    }
    let idx = idx_str.parse::<usize>().ok()?;
    Some((gen_id, idx))
}

/// Computes the overlapping pixel area between `window_rect` `(left, top, width, height)`
/// and `display_bounds` `(left, top, width, height)` using overflow-safe `i64` arithmetic.
/// Supports negative-origin secondary monitors (left/above primary).
pub fn intersection_area_with_display(
    window_rect: (i32, i32, i32, i32),
    display_bounds: (i32, i32, i32, i32),
) -> i64 {
    let (wl, wt, ww, wh) = window_rect;
    let (dl, dt, dw, dh) = display_bounds;
    if ww <= 0 || wh <= 0 || dw <= 0 || dh <= 0 {
        return 0;
    }
    let w_left = i64::from(wl);
    let w_top = i64::from(wt);
    let w_right = w_left + i64::from(ww);
    let w_bottom = w_top + i64::from(wh);

    let d_left = i64::from(dl);
    let d_top = i64::from(dt);
    let d_right = d_left + i64::from(dw);
    let d_bottom = d_top + i64::from(dh);

    let ix = w_right.min(d_right) - w_left.max(d_left);
    let iy = w_bottom.min(d_bottom) - w_top.max(d_top);
    if ix > 0 && iy > 0 { ix * iy } else { 0 }
}

/// Returns `true` iff `window_rect` `(left, top, width, height)` intersects `display_bounds`
/// `(left, top, width, height)` with non-zero overlapping area.
pub fn rect_intersects_display(
    window_rect: (i32, i32, i32, i32),
    display_bounds: (i32, i32, i32, i32),
) -> bool {
    intersection_area_with_display(window_rect, display_bounds) > 0
}

/// Display/window rectangle `(left, top, width, height)` in virtual-desktop pixels.
pub type ScreenRect = (i32, i32, i32, i32);

/// Resolves the exact target display bounds `(left, top, width, height)` for `capture_ax_tree`.
///
/// When `display_id` is non-empty, strictly routes through [`resolve_strict_display_target`]
/// without silently falling back to another monitor. When omitted/blank, uses `fallback_bounds`.
pub fn resolve_ax_tree_display_bounds(
    displays: &[DisplayPlacementBounds],
    display_id: Option<&str>,
    fallback_bounds: ScreenRect,
) -> Result<ScreenRect, (String, String, bool)> {
    if let Some(raw) = display_id.map(str::trim).filter(|s| !s.is_empty()) {
        let target = resolve_strict_display_target(displays, raw)?;
        Ok(target.monitor_rect)
    } else {
        Ok(fallback_bounds)
    }
}

/// Selects top-level window ID(s) belonging to `display_bounds` and culls off-display windows
/// before UIA traversal.
///
/// - When `requested_window_id` is `Some(wid)` (`wid != 0`): if `wid` appears in `candidates`,
///   culls it if disjoint from `display_bounds`; otherwise returns `[wid]` for Win32 rect check.
/// - When `requested_window_id` is `None` (or `Some(0)`): culls every candidate disjoint from
///   `display_bounds`, prioritizes the foreground window ONLY when it intersects `display_bounds`,
///   and keeps up to `max_windows` intersecting windows in Z-order.
pub fn select_target_display_windows(
    candidates: &[DisplayWindowCandidate],
    display_bounds: (i32, i32, i32, i32),
    requested_window_id: Option<u32>,
    max_windows: usize,
) -> Vec<u32> {
    if let Some(wid) = requested_window_id.filter(|&id| id != 0) {
        if let Some(found) = candidates.iter().find(|c| c.window_id == wid) {
            return if rect_intersects_display(found.rect, display_bounds) {
                vec![wid]
            } else {
                Vec::new()
            };
        }
        return vec![wid];
    }

    let cap = max_windows.max(1);
    let mut selected = Vec::with_capacity(cap);
    if let Some(fg) = candidates.iter().find(|c| {
        c.window_id != 0 && c.is_foreground && rect_intersects_display(c.rect, display_bounds)
    }) {
        selected.push(fg.window_id);
    }
    for cand in candidates {
        if selected.len() >= cap {
            break;
        }
        if cand.window_id == 0 || selected.contains(&cand.window_id) {
            continue;
        }
        if rect_intersects_display(cand.rect, display_bounds) {
            selected.push(cand.window_id);
        }
    }
    selected
}

/// Normalizes a screen-space rectangle `(left, top, right, bottom)` against `container_bounds`
/// `(c_left, c_top, c_width, c_height)` into `[x, y, w, h]` clamped to `[0.0, 1.0]`.
/// Properly handles negative-origin secondary monitors (e.g. `c_left = -1920`, `c_top = -1080`).
pub fn normalize_rect(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    container_bounds: (i32, i32, i32, i32),
) -> [f32; 4] {
    let (cl, ct, cw, ch) = container_bounds;
    if cw <= 0 || ch <= 0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let cl_f = f64::from(cl);
    let ct_f = f64::from(ct);
    let cw_f = f64::from(cw);
    let ch_f = f64::from(ch);
    let x0 = ((f64::from(left) - cl_f) / cw_f).clamp(0.0, 1.0);
    let y0 = ((f64::from(top) - ct_f) / ch_f).clamp(0.0, 1.0);
    let x1 = ((f64::from(right) - cl_f) / cw_f).clamp(x0, 1.0);
    let y1 = ((f64::from(bottom) - ct_f) / ch_f).clamp(y0, 1.0);
    [
        x0 as f32,
        y0 as f32,
        (x1 - x0).max(0.0) as f32,
        (y1 - y0).max(0.0) as f32,
    ]
}

/// Normalizes a screen-space rectangle `(left, top, right, bottom)` relative to `display_bounds`,
/// returning `None` when a non-empty rectangle is completely outside `display_bounds`.
pub fn normalize_rect_on_display(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    display_bounds: (i32, i32, i32, i32),
) -> Option<[f32; 4]> {
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    if width > 0
        && height > 0
        && !rect_intersects_display((left, top, width, height), display_bounds)
    {
        return None;
    }
    Some(normalize_rect(left, top, right, bottom, display_bounds))
}

/// Converts normalized `[x, y, w, h]` in `[0.0, 1.0]` to `[x0, y0, w, h]` in `norm1000`
/// using dual-endpoint `(x0, y0)` / `(x1, y1)` quantization before computing `w = x1 - x0`
/// and `h = y1 - y0`, avoiding cumulative rounding drift (`<= 2px` on 1920p/2560p).
pub fn quantize_rect_norm_to_1000(rect_norm: [f32; 4]) -> [u16; 4] {
    let x0_f = f64::from(rect_norm[0]).clamp(0.0, 1.0);
    let y0_f = f64::from(rect_norm[1]).clamp(0.0, 1.0);
    let x1_f = (x0_f + f64::from(rect_norm[2]).max(0.0)).clamp(x0_f, 1.0);
    let y1_f = (y0_f + f64::from(rect_norm[3]).max(0.0)).clamp(y0_f, 1.0);

    let x0 = (x0_f * 1000.0).round().clamp(0.0, 1000.0) as u16;
    let y0 = (y0_f * 1000.0).round().clamp(0.0, 1000.0) as u16;
    let x1 = (x1_f * 1000.0).round().clamp(f64::from(x0), 1000.0) as u16;
    let y1 = (y1_f * 1000.0).round().clamp(f64::from(y0), 1000.0) as u16;
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

/// Normalizes screen-space `(left, top, right, bottom)` directly against `display_bounds` into
/// dual-endpoint quantized `norm1000` `[x0, y0, w, h]`.
pub fn normalize_rect_to_1000(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    display_bounds: (i32, i32, i32, i32),
) -> [u16; 4] {
    quantize_rect_norm_to_1000(normalize_rect(left, top, right, bottom, display_bounds))
}

/// Extracts correlated `request_id` from v0.8 request messages (`0` for unsolicited/other frames).
pub fn control_request_id(msg: &ControlMessage) -> u32 {
    match msg {
        ControlMessage::SnapshotRequest { request_id, .. }
        | ControlMessage::AxTreeRequest { request_id, .. }
        | ControlMessage::AxActionRequest { request_id, .. }
        | ControlMessage::WindowLocationsRequest { request_id, .. }
        | ControlMessage::MoveWindowToDisplay { request_id, .. }
        | ControlMessage::UnlockSessionRequest { request_id, .. } => *request_id,
        _ => 0,
    }
}

/// Pure testable host-boundary permission tier gate matching macOS `HostSessionController`.
/// Returns `None` if allowed, or `Some(reason)` if the verified peer's tier blocks this message.
pub fn check_permission_tier(
    tier: ClientPermissionTier,
    msg: &ControlMessage,
    active_display_id: &str,
) -> Option<&'static str> {
    match tier {
        ClientPermissionTier::FullControl => None,
        ClientPermissionTier::ObserveOnly => match msg {
            ControlMessage::Hello { .. }
            | ControlMessage::WindowListRequest
            | ControlMessage::WindowThumbnailsRequest { .. }
            | ControlMessage::DisplayThumbnailsRequest { .. }
            | ControlMessage::AxInspectRequest { .. }
            | ControlMessage::SnapshotRequest { .. }
            | ControlMessage::AxTreeRequest { .. }
            | ControlMessage::GuideOverlay { .. }
            | ControlMessage::WindowLocationsRequest { .. }
            | ControlMessage::VideoStreamControl { .. }
            | ControlMessage::ClientCapabilities { .. }
            | ControlMessage::ProtocolExtensionCapabilities { .. }
            | ControlMessage::RtcMediaCapabilities { .. }
            | ControlMessage::ClientMediaTelemetry { .. }
            | ControlMessage::RequestKeyframe
            | ControlMessage::Ping { .. }
            | ControlMessage::Disconnect
            | ControlMessage::AudioControl { .. }
            | ControlMessage::AudioMicControl { .. }
            | ControlMessage::RefreshRateControl { .. }
            | ControlMessage::VideoQualityControl { .. } => None,
            ControlMessage::LiveSessionControl { control_mode, .. } => {
                let is_execute_mode = control_mode
                    .as_deref()
                    .map(|m| {
                        matches!(
                            m.trim().to_ascii_lowercase().as_str(),
                            "live" | "execute" | "live_execute"
                        )
                    })
                    .unwrap_or(false);
                if is_execute_mode {
                    Some("client permission tier observe_only blocks live execute mode")
                } else {
                    None
                }
            }
            _ => Some("client permission tier observe_only blocks write/control operations"),
        },
        ClientPermissionTier::VirtualOnly => match msg {
            ControlMessage::Input(vela_protocol::InputEvent::ConfirmFocusBorrow { .. }) => {
                Some("client permission tier virtual_only blocks ConfirmFocusBorrow")
            }
            ControlMessage::DisplayTargetControl { target } => {
                if target.trim().eq_ignore_ascii_case("virtual") {
                    None
                } else {
                    Some("client permission tier virtual_only restricts display target to virtual")
                }
            }
            ControlMessage::MoveWindowToDisplay { target_display, .. } => {
                if target_display.trim().eq_ignore_ascii_case("virtual") {
                    None
                } else {
                    Some(
                        "client permission tier virtual_only restricts MoveWindowToDisplay target to virtual",
                    )
                }
            }
            ControlMessage::Input(_)
            | ControlMessage::AxActionRequest { .. }
            | ControlMessage::SwitchSpace { .. }
            | ControlMessage::PinchZoom { .. } => {
                if active_display_id.eq_ignore_ascii_case("virtual") {
                    None
                } else {
                    Some(
                        "client permission tier virtual_only blocks input while active display is not virtual",
                    )
                }
            }
            _ => None,
        },
    }
}

/// Dedicated background UIA worker engine (real COM MTA + `IUIAutomation` on Windows,
/// safe stub on non-Windows targets for cross-platform compilation & testing).
pub struct WinAxTreeEngine {
    #[cfg(windows)]
    tx: std::sync::mpsc::Sender<WorkerCmd>,
}

#[cfg(windows)]
enum WorkerCmd {
    CaptureTree {
        window_id: Option<u32>,
        container_bounds: (i32, i32, i32, i32),
        candidates: Vec<DisplayWindowCandidate>,
        max_depth: u8,
        max_nodes: u16,
        reply: std::sync::mpsc::Sender<Result<WinAxTreeCapture, (String, String, bool)>>,
    },
    PerformAction {
        token: String,
        action: String,
        text: Option<String>,
        reply: std::sync::mpsc::Sender<WinAxActionOutcome>,
    },
    InspectAt {
        screen_x: i32,
        screen_y: i32,
        reply: std::sync::mpsc::Sender<(String, String, String, Vec<String>)>,
    },
    Reset,
}

impl Default for WinAxTreeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WinAxTreeEngine {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            let (tx, rx) = std::sync::mpsc::channel::<WorkerCmd>();
            let _ = std::thread::Builder::new()
                .name("vela-win-uia-tree".into())
                .spawn(move || windows_uia::run_worker(rx));
            Self { tx }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    pub fn reset_session(&self) {
        #[cfg(windows)]
        {
            let _ = self.tx.send(WorkerCmd::Reset);
        }
    }

    pub fn capture_tree(
        &self,
        window_id: Option<u32>,
        container_bounds: (i32, i32, i32, i32),
        max_depth: u8,
        max_nodes: u16,
    ) -> Result<WinAxTreeCapture, (String, String, bool)> {
        self.capture_tree_for_display(
            window_id,
            container_bounds,
            Vec::new(),
            max_depth,
            max_nodes,
        )
    }

    pub fn capture_tree_for_display(
        &self,
        window_id: Option<u32>,
        container_bounds: (i32, i32, i32, i32),
        candidates: Vec<DisplayWindowCandidate>,
        max_depth: u8,
        max_nodes: u16,
    ) -> Result<WinAxTreeCapture, (String, String, bool)> {
        #[cfg(windows)]
        {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            self.tx
                .send(WorkerCmd::CaptureTree {
                    window_id,
                    container_bounds,
                    candidates,
                    max_depth,
                    max_nodes,
                    reply: reply_tx,
                })
                .map_err(|_| {
                    (
                        "CAPTURE_FAILED".into(),
                        "Windows UIA worker stopped".into(),
                        true,
                    )
                })?;
            reply_rx
                .recv_timeout(std::time::Duration::from_millis(600))
                .map_err(|_| {
                    (
                        "TIMEOUT_80MS".into(),
                        "Windows UIA tree capture timed out".into(),
                        true,
                    )
                })?
        }
        #[cfg(not(windows))]
        {
            let _ = (
                window_id,
                container_bounds,
                candidates,
                max_depth,
                max_nodes,
            );
            Err((
                "NOT_SUPPORTED".into(),
                "Windows UIA tree capture is only available on Windows".into(),
                false,
            ))
        }
    }

    pub fn perform_action(
        &self,
        token: &str,
        action: &str,
        text: Option<&str>,
    ) -> WinAxActionOutcome {
        #[cfg(windows)]
        {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if self
                .tx
                .send(WorkerCmd::PerformAction {
                    token: token.to_string(),
                    action: action.to_string(),
                    text: text.map(str::to_string),
                    reply: reply_tx,
                })
                .is_err()
            {
                return WinAxActionOutcome {
                    ok: false,
                    error_code: Some("NOT_SUPPORTED".into()),
                    message: "Windows UIA worker unavailable".into(),
                    retryable: true,
                };
            }
            reply_rx
                .recv_timeout(std::time::Duration::from_millis(500))
                .unwrap_or_else(|_| WinAxActionOutcome {
                    ok: false,
                    error_code: Some("TIMEOUT_80MS".into()),
                    message: "Windows UIA action timed out".into(),
                    retryable: true,
                })
        }
        #[cfg(not(windows))]
        {
            let _ = (token, action, text);
            WinAxActionOutcome {
                ok: false,
                error_code: Some("NOT_SUPPORTED".into()),
                message: "Windows UIA actions are only available on Windows".into(),
                retryable: false,
            }
        }
    }

    pub fn inspect_at(
        &self,
        screen_x: i32,
        screen_y: i32,
    ) -> (String, String, String, Vec<String>) {
        #[cfg(windows)]
        {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if self
                .tx
                .send(WorkerCmd::InspectAt {
                    screen_x,
                    screen_y,
                    reply: reply_tx,
                })
                .is_err()
            {
                return ("Unknown".into(), String::new(), String::new(), Vec::new());
            }
            reply_rx
                .recv_timeout(std::time::Duration::from_millis(300))
                .unwrap_or_else(|_| ("Unknown".into(), String::new(), String::new(), Vec::new()))
        }
        #[cfg(not(windows))]
        {
            let _ = (screen_x, screen_y);
            ("Unknown".into(), String::new(), String::new(), Vec::new())
        }
    }
}

#[cfg(windows)]
mod windows_uia {
    use super::{
        AX_TREE_MAX_DISPLAY_WINDOWS, DisplayWindowCandidate, WinAxActionOutcome, WinAxTreeCapture,
        WorkerCmd, clamp_tree_limits, format_token, is_secure_password_control,
        normalize_rect_on_display, parse_token, rect_intersects_display,
        select_target_display_windows,
    };
    use std::collections::{HashMap, VecDeque};
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use vela_protocol::AxElementNode;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation6, IUIAutomationElement,
        IUIAutomationInvokePattern, IUIAutomationValuePattern, UIA_ButtonControlTypeId,
        UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_EditControlTypeId,
        UIA_HyperlinkControlTypeId, UIA_InvokePatternId, UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId, UIA_ListItemControlTypeId,
        UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_SliderControlTypeId,
        UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_ValuePatternId,
        UIA_WindowControlTypeId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    use windows_core::{BSTR, Interface};

    const HARD_BUDGET: Duration = Duration::from_millis(250);

    struct CachedUiaNode {
        element: IUIAutomationElement,
        is_secure: bool,
    }

    fn create_automation() -> Option<IUIAutomation> {
        let uia: IUIAutomation = unsafe {
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .ok()?
        };
        if let Ok(uia6) = uia.cast::<IUIAutomation6>() {
            let _ = unsafe { uia6.SetConnectionTimeout(80) };
            let _ = unsafe { uia6.SetTransactionTimeout(80) };
        }
        Some(uia)
    }

    fn control_type_label(id: i32) -> &'static str {
        if id == UIA_ButtonControlTypeId.0 {
            "Button"
        } else if id == UIA_EditControlTypeId.0 {
            "Edit"
        } else if id == UIA_TextControlTypeId.0 {
            "Text"
        } else if id == UIA_CheckBoxControlTypeId.0 {
            "CheckBox"
        } else if id == UIA_RadioButtonControlTypeId.0 {
            "RadioButton"
        } else if id == UIA_ComboBoxControlTypeId.0 {
            "ComboBox"
        } else if id == UIA_MenuItemControlTypeId.0 {
            "MenuItem"
        } else if id == UIA_TabItemControlTypeId.0 {
            "TabItem"
        } else if id == UIA_HyperlinkControlTypeId.0 {
            "Link"
        } else if id == UIA_ListItemControlTypeId.0 {
            "ListItem"
        } else if id == UIA_SliderControlTypeId.0 {
            "Slider"
        } else if id == UIA_WindowControlTypeId.0 {
            "Window"
        } else {
            "Control"
        }
    }

    fn truncate_chars(s: &str, max: usize) -> String {
        let trimmed = s.trim();
        if trimmed.chars().count() <= max {
            trimmed.to_string()
        } else {
            trimmed.chars().take(max).collect()
        }
    }

    pub fn run_worker(rx: Receiver<WorkerCmd>) {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let mut automation = if com_ok { create_automation() } else { None };
        let mut generation: u32 = 0;
        let mut cache: HashMap<usize, CachedUiaNode> = HashMap::new();

        while let Ok(cmd) = rx.recv() {
            match cmd {
                WorkerCmd::Reset => {
                    cache.clear();
                }
                WorkerCmd::CaptureTree {
                    window_id,
                    container_bounds,
                    candidates,
                    max_depth,
                    max_nodes,
                    reply,
                } => {
                    if automation.is_none() && com_ok {
                        automation = create_automation();
                    }
                    let Some(ref uia) = automation else {
                        let _ = reply.send(Err((
                            "PERMISSION_DENIED".into(),
                            "Windows UI Automation COM unavailable".into(),
                            false,
                        )));
                        continue;
                    };
                    let res = capture_tree_impl(
                        uia,
                        CaptureTreeRequest {
                            window_id,
                            container_bounds,
                            candidates: &candidates,
                            max_depth,
                            max_nodes,
                        },
                        &mut generation,
                        &mut cache,
                    );
                    let _ = reply.send(res);
                }
                WorkerCmd::PerformAction {
                    token,
                    action,
                    text,
                    reply,
                } => {
                    let out =
                        perform_action_impl(&token, &action, text.as_deref(), generation, &cache);
                    let _ = reply.send(out);
                }
                WorkerCmd::InspectAt {
                    screen_x,
                    screen_y,
                    reply,
                } => {
                    if automation.is_none() && com_ok {
                        automation = create_automation();
                    }
                    let out = automation
                        .as_ref()
                        .map(|uia| inspect_at_impl(uia, screen_x, screen_y))
                        .unwrap_or_else(|| {
                            ("Unknown".into(), String::new(), String::new(), Vec::new())
                        });
                    let _ = reply.send(out);
                }
            }
        }

        cache.clear();
        drop(automation);
        if com_ok {
            unsafe { CoUninitialize() };
        }
    }

    struct CaptureTreeRequest<'a> {
        window_id: Option<u32>,
        container_bounds: (i32, i32, i32, i32),
        candidates: &'a [DisplayWindowCandidate],
        max_depth: u8,
        max_nodes: u16,
    }

    fn capture_tree_impl(
        uia: &IUIAutomation,
        req: CaptureTreeRequest<'_>,
        generation: &mut u32,
        cache: &mut HashMap<usize, CachedUiaNode>,
    ) -> Result<WinAxTreeCapture, (String, String, bool)> {
        let CaptureTreeRequest {
            window_id,
            container_bounds,
            candidates,
            max_depth,
            max_nodes,
        } = req;
        let start = Instant::now();
        let (depth_cap, node_cap) = clamp_tree_limits(max_depth, max_nodes);

        let mut target_wids = select_target_display_windows(
            candidates,
            container_bounds,
            window_id,
            AX_TREE_MAX_DISPLAY_WINDOWS,
        );
        if target_wids.is_empty() && candidates.is_empty() && window_id.is_none() {
            let fg = unsafe { GetForegroundWindow() };
            if !fg.0.is_null() {
                let mut wr = RECT::default();
                let on_display = if unsafe { GetWindowRect(fg, &mut wr) }.is_ok() {
                    rect_intersects_display(
                        (
                            wr.left,
                            wr.top,
                            wr.right.saturating_sub(wr.left),
                            wr.bottom.saturating_sub(wr.top),
                        ),
                        container_bounds,
                    )
                } else {
                    true
                };
                if on_display {
                    target_wids.push(fg.0 as usize as u32);
                }
            }
        }

        // Always normalize coordinates relative to the target display's exact rect
        // (never per-window rect), matching macOS `AxTreeSnapshotEngine`.
        let display_bounds = container_bounds;

        let mut roots: Vec<(u32, IUIAutomationElement)> = Vec::new();
        for wid in target_wids {
            let hwnd = HWND(wid as usize as *mut core::ffi::c_void);
            if hwnd.0.is_null() {
                continue;
            }
            let mut wr = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                let rw = wr.right.saturating_sub(wr.left);
                let rh = wr.bottom.saturating_sub(wr.top);
                if rw > 0
                    && rh > 0
                    && !rect_intersects_display((wr.left, wr.top, rw, rh), display_bounds)
                {
                    // Cull off-display window before UIA COM traversal.
                    continue;
                }
            }
            if let Ok(root) = unsafe { uia.ElementFromHandle(hwnd) } {
                roots.push((wid, root));
            }
        }

        *generation = generation.wrapping_add(1);
        if *generation == 0 {
            *generation = 1;
        }
        let gen_id = *generation;

        if roots.is_empty() {
            cache.clear();
            let elapsed_ms = start.elapsed().as_millis().min(u128::from(u16::MAX)) as u16;
            return Ok(WinAxTreeCapture {
                generation: gen_id,
                window_id: None,
                truncated: false,
                elapsed_ms,
                elements: Vec::new(),
            });
        }

        let primary_wid = roots.first().map(|(wid, _)| *wid);
        let walker = unsafe { uia.ControlViewWalker() }.map_err(|e| {
            (
                "CAPTURE_FAILED".into(),
                format!("UIA ControlViewWalker failed: {e}"),
                true,
            )
        })?;

        let mut next_cache: HashMap<usize, CachedUiaNode> = HashMap::with_capacity(node_cap);
        let mut elements: Vec<AxElementNode> = Vec::with_capacity(node_cap);
        let mut queue: VecDeque<(IUIAutomationElement, u8)> = VecDeque::new();
        for (_, root) in roots {
            queue.push_back((root, 0));
        }

        let mut truncated = false;
        let mut visited = 0usize;
        let max_visited = node_cap * 6;

        while let Some((el, depth)) = queue.pop_front() {
            if start.elapsed() >= HARD_BUDGET
                || elements.len() >= node_cap
                || visited >= max_visited
            {
                truncated = true;
                break;
            }
            visited += 1;

            let ctrl_type_id = unsafe { el.CurrentControlType() }.map(|c| c.0).unwrap_or(0);
            let role = control_type_label(ctrl_type_id).to_string();
            let class_name = unsafe { el.CurrentClassName() }
                .map(|b| b.to_string())
                .unwrap_or_default();
            let name = truncate_chars(
                &unsafe { el.CurrentName() }
                    .map(|b| b.to_string())
                    .unwrap_or_default(),
                240,
            );
            let is_password = unsafe { el.CurrentIsPassword() }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let is_secure = is_secure_password_control(is_password, &role, &class_name, &name);

            let can_invoke = !is_secure
                && unsafe { el.GetCurrentPropertyValue(UIA_IsInvokePatternAvailablePropertyId) }
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false);
            let can_value = !is_secure
                && unsafe { el.GetCurrentPropertyValue(UIA_IsValuePatternAvailablePropertyId) }
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false);

            // HARD SECURITY INVARIANT: never read ValuePattern on password controls.
            let value = if is_secure || !can_value {
                String::new()
            } else {
                unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                    .ok()
                    .and_then(|vp| unsafe { vp.CurrentValue() }.ok())
                    .map(|b| truncate_chars(&b.to_string(), 256))
                    .unwrap_or_default()
            };

            let mut actions = Vec::new();
            if can_invoke {
                actions.push("AXPress".to_string());
            }
            if can_value && !is_secure {
                actions.push("set_value".to_string());
            }

            let enabled = unsafe { el.CurrentIsEnabled() }
                .map(|b| b.as_bool())
                .unwrap_or(true);
            let focused = unsafe { el.CurrentHasKeyboardFocus() }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let rect_norm = match unsafe { el.CurrentBoundingRectangle() } {
                Ok(r) => match normalize_rect_on_display(
                    r.left,
                    r.top,
                    r.right,
                    r.bottom,
                    display_bounds,
                ) {
                    Some(norm) => norm,
                    None => continue,
                },
                Err(_) => [0.0, 0.0, 0.0, 0.0],
            };

            if is_secure || focused || !actions.is_empty() || !name.is_empty() || !value.is_empty()
            {
                let idx = elements.len();
                let token = format_token(gen_id, idx);
                next_cache.insert(
                    idx,
                    CachedUiaNode {
                        element: el.clone(),
                        is_secure,
                    },
                );
                elements.push(AxElementNode {
                    token,
                    role,
                    subrole: class_name,
                    name,
                    value,
                    rect_norm,
                    actions,
                    enabled,
                    focused,
                    is_secure,
                });
                if elements.len() >= node_cap {
                    truncated = !queue.is_empty();
                    break;
                }
            }

            if depth < depth_cap {
                let mut child_opt = unsafe { walker.GetFirstChildElement(&el) }.ok();
                let mut child_count = 0usize;
                while let Some(child) = child_opt {
                    if child_count >= 48 {
                        truncated = true;
                        break;
                    }
                    child_count += 1;
                    let next_sib = unsafe { walker.GetNextSiblingElement(&child) }.ok();
                    queue.push_back((child, depth + 1));
                    child_opt = next_sib;
                }
            }
        }

        *cache = next_cache;
        let elapsed_ms = start.elapsed().as_millis().min(u128::from(u16::MAX)) as u16;
        Ok(WinAxTreeCapture {
            generation: gen_id,
            window_id: primary_wid,
            truncated,
            elapsed_ms,
            elements,
        })
    }

    fn perform_action_impl(
        token: &str,
        action: &str,
        text: Option<&str>,
        current_gen: u32,
        cache: &HashMap<usize, CachedUiaNode>,
    ) -> WinAxActionOutcome {
        let Some((gen_id, idx)) = parse_token(token) else {
            return WinAxActionOutcome {
                ok: false,
                error_code: Some("TARGET_NOT_FOUND".into()),
                message: format!("Malformed element token: {token}"),
                retryable: false,
            };
        };
        if gen_id != current_gen {
            return WinAxActionOutcome {
                ok: false,
                error_code: Some("STALE_ELEMENT".into()),
                message: format!(
                    "Element token {token} belongs to outdated generation (current: {current_gen})"
                ),
                retryable: true,
            };
        }
        let Some(cached) = cache.get(&idx) else {
            return WinAxActionOutcome {
                ok: false,
                error_code: Some("TARGET_NOT_FOUND".into()),
                message: format!("Element index {idx} not found"),
                retryable: true,
            };
        };
        if cached.is_secure {
            return WinAxActionOutcome {
                ok: false,
                error_code: Some("SECURE_FIELD_BLOCKED".into()),
                message: "Direct UIA actions against password fields are blocked by host policy"
                    .into(),
                retryable: false,
            };
        }

        match action.trim().to_ascii_lowercase().as_str() {
            "press" | "click" | "invoke" | "axpress" => {
                match unsafe {
                    cached
                        .element
                        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                } {
                    Ok(inv) => match unsafe { inv.Invoke() } {
                        Ok(()) => WinAxActionOutcome {
                            ok: true,
                            error_code: None,
                            message: String::new(),
                            retryable: false,
                        },
                        Err(e) => WinAxActionOutcome {
                            ok: false,
                            error_code: Some("STALE_ELEMENT".into()),
                            message: format!("UIA Invoke failed: {e}"),
                            retryable: true,
                        },
                    },
                    Err(_) => WinAxActionOutcome {
                        ok: false,
                        error_code: Some("NOT_SUPPORTED".into()),
                        message: "Control does not expose InvokePattern".into(),
                        retryable: false,
                    },
                }
            }
            "focus" => match unsafe { cached.element.SetFocus() } {
                Ok(()) => WinAxActionOutcome {
                    ok: true,
                    error_code: None,
                    message: String::new(),
                    retryable: false,
                },
                Err(e) => WinAxActionOutcome {
                    ok: false,
                    error_code: Some("STALE_ELEMENT".into()),
                    message: format!("UIA SetFocus failed: {e}"),
                    retryable: true,
                },
            },
            "set_value" => {
                let Some(payload) = text else {
                    return WinAxActionOutcome {
                        ok: false,
                        error_code: Some("NOT_SUPPORTED".into()),
                        message: "set_value requires text payload".into(),
                        retryable: false,
                    };
                };
                match unsafe {
                    cached
                        .element
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                } {
                    Ok(vp) => match unsafe { vp.SetValue(&BSTR::from(payload)) } {
                        Ok(()) => WinAxActionOutcome {
                            ok: true,
                            error_code: None,
                            message: String::new(),
                            retryable: false,
                        },
                        Err(e) => WinAxActionOutcome {
                            ok: false,
                            error_code: Some("NOT_SUPPORTED".into()),
                            message: format!("UIA SetValue failed: {e}"),
                            retryable: true,
                        },
                    },
                    Err(_) => WinAxActionOutcome {
                        ok: false,
                        error_code: Some("NOT_SUPPORTED".into()),
                        message: "Control does not expose ValuePattern".into(),
                        retryable: false,
                    },
                }
            }
            other => WinAxActionOutcome {
                ok: false,
                error_code: Some("NOT_SUPPORTED".into()),
                message: format!("Unsupported UIA action '{other}'"),
                retryable: false,
            },
        }
    }

    fn inspect_at_impl(
        uia: &IUIAutomation,
        screen_x: i32,
        screen_y: i32,
    ) -> (String, String, String, Vec<String>) {
        let Ok(el) = (unsafe {
            uia.ElementFromPoint(POINT {
                x: screen_x,
                y: screen_y,
            })
        }) else {
            return ("Unknown".into(), String::new(), String::new(), Vec::new());
        };
        let ctrl_type = unsafe { el.CurrentControlType() }.map(|c| c.0).unwrap_or(0);
        let role = control_type_label(ctrl_type).to_string();
        let class_name = unsafe { el.CurrentClassName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let name = unsafe { el.CurrentName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let is_password = unsafe { el.CurrentIsPassword() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if is_secure_password_control(is_password, &role, &class_name, &name) {
            return (role, name, String::new(), Vec::new());
        }
        let text =
            unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .ok()
                .and_then(|vp| unsafe { vp.CurrentValue() }.ok())
                .map(|b| truncate_chars(&b.to_string(), 16_384))
                .unwrap_or_default();
        let mut actions = Vec::new();
        if unsafe { el.GetCurrentPropertyValue(UIA_IsInvokePatternAvailablePropertyId) }
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false)
        {
            actions.push("AXPress".to_string());
        }
        (role, name, text, actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_session_control_permission_tiers_enforce_execute_mode() {
        let stop_msg = ControlMessage::LiveSessionControl {
            active: false,
            provider: None,
            tts_model: None,
            control_mode: None,
            text_input: None,
            barge_in: false,
            confirm_token: None,
            follow_agent_display: None,
        };
        let guide_msg = ControlMessage::LiveSessionControl {
            active: true,
            provider: Some("mira".into()),
            tts_model: None,
            control_mode: Some("guide".into()),
            text_input: None,
            barge_in: false,
            confirm_token: None,
            follow_agent_display: None,
        };
        let live_msg = ControlMessage::LiveSessionControl {
            active: true,
            provider: Some("gemini".into()),
            tts_model: None,
            control_mode: Some("live".into()),
            text_input: None,
            barge_in: false,
            confirm_token: None,
            follow_agent_display: None,
        };
        let move_phys2 = ControlMessage::MoveWindowToDisplay {
            request_id: 99,
            window_id: 1,
            target_display: "physical:2".into(),
            fit_to_display: true,
        };
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &stop_msg, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &guide_msg, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &live_msg, "primary")
                .is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &live_msg, "virtual")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &move_phys2, "virtual")
                .is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::FullControl, &move_phys2, "primary")
                .is_none()
        );
    }
    use vela_protocol::{InputEvent, MouseButton, StillFormat};

    #[test]
    fn secure_password_predicate_token_codec_and_bounds() {
        assert!(is_secure_password_control(true, "Edit", "", "User"));
        assert!(is_secure_password_control(false, "Edit", "PasswordBox", ""));
        assert!(is_secure_password_control(false, "Edit", "", "Password"));
        assert!(!is_secure_password_control(
            false, "Edit", "TextBox", "Search"
        ));
        assert!(!is_secure_password_control(false, "Button", "", "Sign in"));

        assert_eq!(clamp_tree_limits(0, 0), (5, 120));
        assert_eq!(clamp_tree_limits(99, 9999), (6, 150));

        let tok = format_token(42, 7);
        assert_eq!(tok, "s0000002a:7");
        assert_eq!(parse_token(&tok), Some((42, 7)));
        assert_eq!(parse_token("s00000000:0"), None);
        assert_eq!(parse_token("invalid"), None);

        let rect = normalize_rect(350, 300, 600, 400, (100, 200, 1000, 500));
        assert!((rect[0] - 0.25).abs() < 1e-5);
        assert!((rect[1] - 0.20).abs() < 1e-5);
        assert!((rect[2] - 0.25).abs() < 1e-5);
        assert!((rect[3] - 0.20).abs() < 1e-5);
    }

    #[test]
    fn negative_origin_secondary_monitors_normalize_without_clamping_to_zero() {
        // Left secondary display: x in [-1920, 0), y in [0, 1080)
        let left_display = (-1920, 0, 1920, 1080);
        let btn = normalize_rect(-1440, 270, -960, 540, left_display);
        assert!((btn[0] - 0.25).abs() < 1e-5);
        assert!((btn[1] - 0.25).abs() < 1e-5);
        assert!((btn[2] - 0.25).abs() < 1e-5);
        assert!((btn[3] - 0.25).abs() < 1e-5);

        // Above secondary display: x in [0, 2560), y in [-1440, 0)
        let above_display = (0, -1440, 2560, 1440);
        let top_btn = normalize_rect(640, -1080, 1280, -720, above_display);
        assert!((top_btn[0] - 0.25).abs() < 1e-5);
        assert!((top_btn[1] - 0.25).abs() < 1e-5);
        assert!((top_btn[2] - 0.25).abs() < 1e-5);
        assert!((top_btn[3] - 0.25).abs() < 1e-5);

        // Diagonal negative-origin display: x in [-2560, 0), y in [-1440, 0)
        let diag_display = (-2560, -1440, 2560, 1440);
        let diag_btn = normalize_rect(-1280, -720, -640, -360, diag_display);
        assert!((diag_btn[0] - 0.50).abs() < 1e-5);
        assert!((diag_btn[1] - 0.50).abs() < 1e-5);
        assert!((diag_btn[2] - 0.25).abs() < 1e-5);
        assert!((diag_btn[3] - 0.25).abs() < 1e-5);
    }

    #[test]
    fn resolve_ax_tree_display_bounds_uses_strict_target_including_negative_monitors() {
        let displays = vec![
            DisplayPlacementBounds {
                display_id: "primary".into(),
                label: "Primary".into(),
                device_name: r"\\.\DISPLAY1".into(),
                is_virtual: false,
                is_primary: true,
                monitor_rect: (0, 0, 1920, 1080),
                work_area: (0, 0, 1920, 1040),
            },
            DisplayPlacementBounds {
                display_id: "physical:DISPLAY2".into(),
                label: "Left Monitor".into(),
                device_name: r"\\.\DISPLAY2".into(),
                is_virtual: false,
                is_primary: false,
                monitor_rect: (-1920, -240, 1920, 1080),
                work_area: (-1920, -240, 1920, 1040),
            },
            DisplayPlacementBounds {
                display_id: "virtual".into(),
                label: "Vela Virtual".into(),
                device_name: r"\\.\DISPLAY3".into(),
                is_virtual: true,
                is_primary: false,
                monitor_rect: (1920, 0, 1440, 900),
                work_area: (1920, 0, 1440, 860),
            },
        ];

        assert_eq!(
            resolve_ax_tree_display_bounds(
                &displays,
                Some("physical:DISPLAY2"),
                (0, 0, 1920, 1080)
            ),
            Ok((-1920, -240, 1920, 1080))
        );
        assert_eq!(
            resolve_ax_tree_display_bounds(&displays, Some("virtual"), (0, 0, 1920, 1080)),
            Ok((1920, 0, 1440, 900))
        );
        assert_eq!(
            resolve_ax_tree_display_bounds(&displays, None, (0, 0, 1920, 1080)),
            Ok((0, 0, 1920, 1080))
        );
        let err = resolve_ax_tree_display_bounds(
            &displays,
            Some("physical:DISPLAY99"),
            (0, 0, 1920, 1080),
        )
        .expect_err("unknown display must not silently fall back");
        assert_eq!(err.0, "TARGET_NOT_FOUND");
    }

    #[test]
    fn off_monitor_window_culling_selects_target_display_windows_not_blind_foreground() {
        let left_display = (-1920, 0, 1920, 1080);
        let candidates = vec![
            // Foreground window is on primary display (0..1920) -> MUST be culled for left_display
            DisplayWindowCandidate {
                window_id: 100,
                rect: (100, 100, 800, 600),
                is_foreground: true,
            },
            // Touches boundary x == -1920 + 1920 == 0 with 0 overlap -> MUST be culled
            DisplayWindowCandidate {
                window_id: 101,
                rect: (0, 50, 600, 400),
                is_foreground: false,
            },
            // Topmost window on left secondary display -> MUST be selected first
            DisplayWindowCandidate {
                window_id: 201,
                rect: (-1700, 80, 1200, 800),
                is_foreground: false,
            },
            // Window spanning across boundary into left display -> intersects, kept in Z-order
            DisplayWindowCandidate {
                window_id: 202,
                rect: (-200, 100, 500, 400),
                is_foreground: false,
            },
        ];

        assert_eq!(
            select_target_display_windows(&candidates, left_display, None, 4),
            vec![201, 202]
        );
        // Explicit window_id on primary display is culled when targeting left display
        assert_eq!(
            select_target_display_windows(&candidates, left_display, Some(100), 4),
            Vec::<u32>::new()
        );
        // Explicit window_id on left display is preserved
        assert_eq!(
            select_target_display_windows(&candidates, left_display, Some(201), 4),
            vec![201]
        );
        // Off-display UIA element rect returns None instead of clamping to x=1.0 edge
        assert_eq!(
            normalize_rect_on_display(100, 100, 300, 200, left_display),
            None
        );
        // On-display negative-coord element normalizes accurately
        assert!(normalize_rect_on_display(-1600, 100, -1200, 300, left_display).is_some());

        // When foreground IS on left_display, it is prioritized ahead of earlier Z-order entries
        let mut fg_on_left = candidates;
        fg_on_left[0].is_foreground = false;
        fg_on_left[3].is_foreground = true;
        assert_eq!(
            select_target_display_windows(&fg_on_left, left_display, None, 4),
            vec![202, 201]
        );
    }

    #[test]
    fn dual_endpoint_quantization_preserves_sub_2px_accuracy_across_monitors() {
        // Classic single-width drift case: x0=0.0004, w=0.0004 -> x1=0.0008.
        // Naive round(x0)+round(w) yields [0, 0, 0, 0]; dual-endpoint yields [0, 0, 1, 1].
        let q = quantize_rect_norm_to_1000([0.0004, 0.0004, 0.0004, 0.0004]);
        assert_eq!(q, [0, 0, 1, 1]);

        // Sweep boxes across negative-origin 1920x1080 and 2560x1440 monitors:
        // round-trip error on all 4 edges must remain <= 2.0 px!
        for &(dl, dt, dw, dh) in &[
            (-1920, 0, 1920, 1080),
            (0, -1440, 2560, 1440),
            (-2560, -1440, 2560, 1440),
        ] {
            for step in 0..20 {
                let x = dl + step * (dw / 22);
                let y = dt + step * (dh / 22);
                let w = 137;
                let h = 41;
                let q1000 = normalize_rect_to_1000(x, y, x + w, y + h, (dl, dt, dw, dh));
                let rx0 = f64::from(dl) + (f64::from(q1000[0]) / 1000.0) * f64::from(dw);
                let ry0 = f64::from(dt) + (f64::from(q1000[1]) / 1000.0) * f64::from(dh);
                let rx1 = f64::from(dl) + (f64::from(q1000[0] + q1000[2]) / 1000.0) * f64::from(dw);
                let ry1 = f64::from(dt) + (f64::from(q1000[1] + q1000[3]) / 1000.0) * f64::from(dh);
                assert!(
                    (rx0 - f64::from(x)).abs() <= 2.0,
                    "x0 drift > 2px: got {rx0}, expected {x} on ({dl},{dt},{dw},{dh})"
                );
                assert!(
                    (ry0 - f64::from(y)).abs() <= 2.0,
                    "y0 drift > 2px: got {ry0}, expected {y} on ({dl},{dt},{dw},{dh})"
                );
                assert!(
                    (rx1 - f64::from(x + w)).abs() <= 2.0,
                    "x1 drift > 2px: got {rx1}, expected {} on ({dl},{dt},{dw},{dh})",
                    x + w
                );
                assert!(
                    (ry1 - f64::from(y + h)).abs() <= 2.0,
                    "y1 drift > 2px: got {ry1}, expected {} on ({dl},{dt},{dw},{dh})",
                    y + h
                );
            }
        }
    }

    #[test]
    fn permission_tier_matrix_enforces_observe_only_and_virtual_only() {
        let click = ControlMessage::Input(InputEvent::PointerButton {
            x_norm: 0.5,
            y_norm: 0.5,
            button: MouseButton::Left,
            down: true,
            use_current_pos: false,
        });
        let borrow = ControlMessage::Input(InputEvent::ConfirmFocusBorrow {
            x_norm: 0.5,
            y_norm: 0.5,
            button: MouseButton::Left,
        });
        let snap = ControlMessage::SnapshotRequest {
            request_id: 9,
            display_id: Some("primary".into()),
            window_id: None,
            max_width: 1280,
            format: StillFormat::Png,
        };
        let to_primary = ControlMessage::DisplayTargetControl {
            target: "primary".into(),
        };
        let to_virtual = ControlMessage::DisplayTargetControl {
            target: "virtual".into(),
        };
        let telemetry = ControlMessage::ClientMediaTelemetry {
            ndk_decoder_active: true,
            ultra_low_latency_active: true,
            feeder_queue_depth: 1,
            playout_delay_ms_x10: 85,
            decode_time_us_p95: 3_200,
            rendered_fps: 60,
            aaudio_direct_bound: true,
            aaudio_exclusive: true,
            aaudio_ring_ms_x10: 120,
            aaudio_underruns: 0,
            pointer_delta_dgram_sent: 100,
            pointer_delta_stream_sent: 2,
        };

        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &telemetry, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &telemetry, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &snap, "primary").is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &click, "virtual").is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &to_virtual, "virtual")
                .is_some()
        );

        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &snap, "primary").is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &click, "virtual").is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &to_virtual, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &click, "primary").is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &to_primary, "virtual")
                .is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &borrow, "virtual").is_some()
        );

        assert!(
            check_permission_tier(ClientPermissionTier::FullControl, &click, "primary").is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::FullControl, &borrow, "primary").is_none()
        );

        let win_loc_req = ControlMessage::WindowLocationsRequest {
            request_id: 17,
            app_filter: None,
        };
        let move_virtual = ControlMessage::MoveWindowToDisplay {
            request_id: 18,
            window_id: 42,
            target_display: "virtual".into(),
            fit_to_display: true,
        };
        let move_primary = ControlMessage::MoveWindowToDisplay {
            request_id: 19,
            window_id: 42,
            target_display: "primary".into(),
            fit_to_display: true,
        };
        assert_eq!(control_request_id(&win_loc_req), 17);
        assert_eq!(control_request_id(&move_primary), 19);
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &win_loc_req, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &move_virtual, "virtual")
                .is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &move_virtual, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &move_primary, "virtual")
                .is_some()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::FullControl, &move_primary, "primary")
                .is_none()
        );

        let rtc_caps = ControlMessage::RtcMediaCapabilities {
            version: 1,
            max_datagram_bytes: 1080,
            fec_schemes: 3,
            adaptive_enabled: true,
        };
        assert!(
            check_permission_tier(ClientPermissionTier::ObserveOnly, &rtc_caps, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::VirtualOnly, &rtc_caps, "primary")
                .is_none()
        );
        assert!(
            check_permission_tier(ClientPermissionTier::FullControl, &rtc_caps, "primary")
                .is_none()
        );
    }
}
