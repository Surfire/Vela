//! Win32 window enumeration (`EnumWindows` + `IsWindowVisible` + `DWMWA_CLOAKED`),
//! pull/focus/return management across physical and virtual monitors,
//! deduplicated 32x32 RGBA PNG app icon extraction, and `PrintWindow` + `HALFTONE`
//! window thumbnail capture.

#[path = "interaction.rs"]
pub mod interaction;

use crate::display::{
    DisplayTargetRequest, MonitorDescriptor, parse_display_target, selectable_monitor_targets,
};
use crate::png_util;
use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use vela_protocol::{DisplayThumbnailEntry, WindowInfo, WindowLocationEntry, WindowThumbnailEntry};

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

/// Bounds and work-area metadata for an active host display target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayPlacementBounds {
    pub display_id: String,
    pub label: String,
    pub device_name: String,
    pub is_virtual: bool,
    pub is_primary: bool,
    pub monitor_rect: (i32, i32, i32, i32),
    pub work_area: (i32, i32, i32, i32),
}

/// Snapshot of a window moved by Vela, preserving its true original display & rect across hops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedWindowRecord {
    pub window_id: u32,
    pub pid: u32,
    pub app_name: String,
    pub bundle_id: String,
    pub original_display_id: String,
    pub current_display_id: String,
    pub original_rect: SavedWindowRect,
}

/// Raw OS window metadata prior to merging Vela move tracking state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSpatialWindow {
    pub window_id: u32,
    pub pid: u32,
    pub app_name: String,
    pub bundle_id: String,
    pub title: String,
    pub display_id: String,
    pub is_frontmost: bool,
    pub rect: (i32, i32, i32, i32),
}

/// Successful spatial move result returned to `AxActionResponse` / `WindowsLocalExecutor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveWindowOutcome {
    pub window_id: u32,
    pub app_name: String,
    pub display_id: String,
    pub original_display_id: String,
    pub moved_by_vela: bool,
}

impl MoveWindowOutcome {
    pub fn to_ax_message_json(&self) -> String {
        serde_json::json!({
            "window_id": self.window_id,
            "app_name": self.app_name,
            "display_id": self.display_id,
            "original_display_id": self.original_display_id,
            "moved_by_vela": self.moved_by_vela,
        })
        .to_string()
    }
}

/// Pure testable spatial window state tracker shared by `PullWindow` and `MoveWindowToDisplay`.
#[derive(Debug, Default)]
pub struct WindowSpatialTracker {
    records: HashMap<u32, MovedWindowRecord>,
}

impl WindowSpatialTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn get(&self, window_id: u32) -> Option<&MovedWindowRecord> {
        self.records.get(&window_id)
    }

    /// Records a move of `window_id` to `new_display_id`.
    /// On the first move, snapshots `original_display_id` and `original_rect`; subsequent hops
    /// preserve the true origin while updating `current_display_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_move(
        &mut self,
        window_id: u32,
        pid: u32,
        app_name: String,
        bundle_id: String,
        original_display_id: String,
        new_display_id: String,
        original_rect: SavedWindowRect,
    ) -> MovedWindowRecord {
        if let Some(existing) = self.records.get_mut(&window_id) {
            existing.current_display_id = new_display_id;
            if existing.app_name.is_empty() && !app_name.is_empty() {
                existing.app_name = app_name;
            }
            if existing.bundle_id.is_empty() && !bundle_id.is_empty() {
                existing.bundle_id = bundle_id;
            }
            if existing.pid == 0 && pid > 0 {
                existing.pid = pid;
            }
            return existing.clone();
        }
        let rec = MovedWindowRecord {
            window_id,
            pid,
            app_name,
            bundle_id,
            original_display_id,
            current_display_id: new_display_id,
            original_rect,
        };
        self.records.insert(window_id, rec.clone());
        rec
    }

    pub fn remove_return(&mut self, window_id: u32) -> Option<MovedWindowRecord> {
        self.records.remove(&window_id)
    }

    pub fn drain_all(&mut self) -> Vec<MovedWindowRecord> {
        self.records.drain().map(|(_, rec)| rec).collect()
    }

    pub fn moved_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.records.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

const CATEGORY_ALIAS_GROUPS: &[(&[&str], &[&str], bool)] = &[
    (
        &["browser", "浏览器"],
        &[
            "chrome", "msedge", "edge", "firefox", "brave", "arc", "opera", "vivaldi", "safari",
        ],
        false,
    ),
    (
        &["terminal", "终端", "命令行"],
        &[
            "windowsterminal",
            "wt",
            "cmd",
            "powershell",
            "pwsh",
            "terminal",
            "iterm",
        ],
        false,
    ),
    (
        &["code", "代码", "编辑器"],
        &[
            "code",
            "vscode",
            "visual studio code",
            "com.microsoft.vscode",
            "cursor",
            "windsurf",
        ],
        true,
    ),
    (
        &["music", "音乐", "网易云", "网易云音乐"],
        &["qqmusic", "cloudmusic", "netease", "spotify", "music"],
        false,
    ),
    (
        &["文档", "office"],
        &["wps", "et", "wpp", "winword", "excel", "powerpnt"],
        false,
    ),
];

const APP_SYNONYM_GROUPS: &[&[&str]] = &[
    &["wechat", "weixin", "微信"],
    &["wxwork", "wecom", "企业微信"],
    &["chrome", "google chrome", "谷歌", "谷歌浏览器"],
    &["msedge", "microsoft edge", "edge", "微软浏览器"],
    &["notepad", "notepad++", "记事本"],
    &["feishu", "lark", "飞书"],
    &["dingtalk", "ding", "钉钉"],
    &[
        "explorer",
        "file explorer",
        "finder",
        "访达",
        "资源管理器",
        "文件资源管理器",
    ],
    &["systemsettings", "settings", "设置", "系统设置"],
    &["calc", "calculator", "calculatorapp", "计算器"],
];

fn normalize_exe_stem(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed.strip_suffix(".exe").unwrap_or(&trimmed).to_string()
}

fn is_code_keyword(q: &str) -> bool {
    matches!(q, "code" | "代码")
}

fn is_exact_code_app(app_stem: &str, bundle_stem: &str) -> bool {
    const CODE_EXACT: &[&str] = &[
        "code",
        "vscode",
        "visual studio code",
        "com.microsoft.vscode",
        "cursor",
        "windsurf",
    ];
    CODE_EXACT
        .iter()
        .any(|c| app_stem == *c || bundle_stem == *c)
}

struct NormalizedAppFields {
    app_lower: String,
    app_stem: String,
    bundle_lower: String,
    bundle_stem: String,
    title_lower: String,
    is_uwp_host: bool,
}

impl NormalizedAppFields {
    fn from_raw(app_name: &str, bundle_id: &str, title: &str) -> Self {
        let app_stem = normalize_exe_stem(app_name);
        let is_uwp_host = app_stem == "applicationframehost";
        Self {
            app_lower: app_name.trim().to_ascii_lowercase(),
            app_stem,
            bundle_lower: bundle_id.trim().to_ascii_lowercase(),
            bundle_stem: normalize_exe_stem(bundle_id),
            title_lower: title.trim().to_ascii_lowercase(),
            is_uwp_host,
        }
    }

    fn matches_token(&self, token: &str, exact_only: bool) -> bool {
        if exact_only {
            return self.app_stem == token || self.bundle_stem == token;
        }
        self.app_lower == token
            || self.app_stem == token
            || self.bundle_lower == token
            || self.bundle_stem == token
            || (token.len() >= 3
                && (self.app_stem.contains(token) || self.bundle_stem.contains(token)))
            || (self.is_uwp_host && self.title_lower.contains(token))
    }
}

/// Fuzzy CN/EN application filter matcher across `app_name`, `bundle_id`, and `title`,
/// guarding against false positives (e.g. `"code"` / `"代码"` must not match `"Xcode"` or `"codex"`,
/// and querying `"chrome"` must not match `"msedge.exe"`).
pub fn matches_app_filter(app_name: &str, bundle_id: &str, title: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let fields = NormalizedAppFields::from_raw(app_name, bundle_id, title);

    if is_code_keyword(&q) {
        return is_exact_code_app(&fields.app_stem, &fields.bundle_stem);
    }

    if fields.app_lower.contains(&q)
        || fields.app_stem.contains(&q)
        || fields.bundle_lower.contains(&q)
        || fields.bundle_stem.contains(&q)
        || fields.title_lower.contains(&q)
    {
        return true;
    }

    for (queries, targets, exact_only) in CATEGORY_ALIAS_GROUPS {
        if queries.contains(&q.as_str())
            && targets
                .iter()
                .any(|&target| fields.matches_token(target, *exact_only))
        {
            return true;
        }
    }

    for group in APP_SYNONYM_GROUPS {
        if group.contains(&q.as_str())
            && group
                .iter()
                .any(|&synonym| fields.matches_token(synonym, false))
        {
            return true;
        }
    }
    false
}

/// Mapping from Win32 monitor `device_name` to work area `(left, top, width, height)`.
pub type MonitorWorkAreaMap = HashMap<String, (i32, i32, i32, i32)>;

/// Converts enumerated [`MonitorDescriptor`]s into [`DisplayPlacementBounds`] with canonical IDs.
pub fn display_placement_bounds_from_monitors(
    monitors: &[MonitorDescriptor],
    work_areas: Option<&MonitorWorkAreaMap>,
) -> Vec<DisplayPlacementBounds> {
    selectable_monitor_targets(monitors)
        .into_iter()
        .map(|(display_id, m)| {
            let display_id = if m.is_virtual {
                "virtual".to_string()
            } else {
                display_id
            };
            let monitor_rect = (m.left, m.top, i32::from(m.width), i32::from(m.height));
            let work_area = work_areas
                .and_then(|map| map.get(&m.device_name).copied())
                .filter(|r| r.2 > 0 && r.3 > 0)
                .unwrap_or(monitor_rect);
            let label = if m.is_virtual {
                "Vela 虚拟屏".to_string()
            } else if m.is_primary {
                "Primary".to_string()
            } else if !m.adapter_string.trim().is_empty() {
                m.adapter_string.trim().to_string()
            } else {
                display_id.clone()
            };
            DisplayPlacementBounds {
                display_id,
                label,
                device_name: m.device_name,
                is_virtual: m.is_virtual,
                is_primary: m.is_primary,
                monitor_rect,
                work_area,
            }
        })
        .collect()
}

/// Strictly resolves a protocol display target (`"virtual"`, `"primary"`, `"physical:<id>"`)
/// without silent fallback to another display when the requested target is missing.
pub fn resolve_strict_display_target<'a>(
    displays: &'a [DisplayPlacementBounds],
    raw_target: &str,
) -> Result<&'a DisplayPlacementBounds, (String, String, bool)> {
    let Some(parsed) = parse_display_target(raw_target) else {
        return Err((
            "INVALID_PARAM".to_string(),
            format!("invalid display target: {raw_target}"),
            false,
        ));
    };
    match parsed {
        DisplayTargetRequest::Virtual => displays
            .iter()
            .find(|d| d.is_virtual || d.display_id.eq_ignore_ascii_case("virtual"))
            .ok_or_else(|| {
                (
                    "TARGET_NOT_FOUND".to_string(),
                    "virtual display is not active".to_string(),
                    true,
                )
            }),
        DisplayTargetRequest::Primary => displays
            .iter()
            .find(|d| {
                d.display_id.eq_ignore_ascii_case("primary") || (d.is_primary && !d.is_virtual)
            })
            .or_else(|| displays.iter().find(|d| !d.is_virtual))
            .ok_or_else(|| {
                (
                    "TARGET_NOT_FOUND".to_string(),
                    "primary display not found".to_string(),
                    true,
                )
            }),
        DisplayTargetRequest::Physical(dev) => {
            let physical_id = format!("physical:{dev}");
            displays
                .iter()
                .find(|d| {
                    !d.is_virtual
                        && (d.display_id.eq_ignore_ascii_case(&physical_id)
                            || d.device_name.eq_ignore_ascii_case(&dev)
                            || (!d.device_name.is_empty()
                                && d.device_name
                                    .trim_start_matches(r"\\.\")
                                    .eq_ignore_ascii_case(&dev)))
                })
                .ok_or_else(|| {
                    (
                        "TARGET_NOT_FOUND".to_string(),
                        format!("display '{raw_target}' not found"),
                        false,
                    )
                })
        }
    }
}

/// Computes destination `(left, top, width, height)` for a spatial move onto `target`.
/// - `fit_to_display == true`: fits/clamps window size cleanly within `target.work_area` and centers.
/// - `fit_to_display == false`: preserves original size (up to non-zero floor) and centers onto `target.work_area`, keeping titlebar visible inside the target bounds.
pub fn compute_spatial_target_rect(
    original: (i32, i32, i32, i32),
    target: &DisplayPlacementBounds,
    fit_to_display: bool,
) -> (i32, i32, i32, i32) {
    let (wl, wt, ww, wh) = if target.work_area.2 > 0 && target.work_area.3 > 0 {
        target.work_area
    } else {
        target.monitor_rect
    };
    if ww <= 0 || wh <= 0 {
        return (original.0, original.1, original.2.max(1), original.3.max(1));
    }
    if fit_to_display {
        let (_, _, ow, oh) = original;
        return compute_evacuated_rect(
            (original.0, original.1, ow.max(1), oh.max(1)),
            (wl, wt, ww, wh),
        );
    }
    let new_w = original.2.max(200.min(ww));
    let new_h = original.3.max(150.min(wh));
    let desired_x = wl + (ww - new_w) / 2;
    let desired_y = wt + (wh - new_h) / 2;
    let clamped_x = desired_x.clamp(wl, wl + (ww - 80).max(0));
    let clamped_y = desired_y.clamp(wt, wt + (wh - 40).max(0));
    (clamped_x, clamped_y, new_w, new_h)
}

/// Builds protocol [`WindowLocationEntry`] values, enforcing the `self_pid` exclusion red line
/// and enriching `moved_by_vela` + `original_display_id` from `tracker`.
pub fn build_window_location_entries(
    raw_windows: &[RawSpatialWindow],
    displays: &[DisplayPlacementBounds],
    tracker: &WindowSpatialTracker,
    app_filter: Option<&str>,
    self_pid: u32,
) -> Vec<WindowLocationEntry> {
    let filter = app_filter.map(str::trim).filter(|s| !s.is_empty());
    let display_labels: HashMap<&str, (&str, bool)> = displays
        .iter()
        .map(|d| (d.display_id.as_str(), (d.label.as_str(), d.is_virtual)))
        .collect();
    let mut entries: Vec<WindowLocationEntry> = raw_windows
        .iter()
        .filter(|w| w.window_id != 0 && w.pid > 0 && w.pid != self_pid)
        .filter(|w| {
            filter
                .map(|q| matches_app_filter(&w.app_name, &w.bundle_id, &w.title, q))
                .unwrap_or(true)
        })
        .map(|w| {
            let tracked = tracker.get(w.window_id);
            let display_id = if !w.display_id.is_empty() {
                w.display_id.clone()
            } else if let Some(rec) = tracked {
                rec.current_display_id.clone()
            } else {
                "primary".to_string()
            };
            let (display_name, is_on_virtual) = display_labels
                .get(display_id.as_str())
                .map(|(lbl, is_v)| ((*lbl).to_string(), *is_v))
                .unwrap_or_else(|| {
                    let is_v = display_id.eq_ignore_ascii_case("virtual");
                    let name = if is_v {
                        "Vela 虚拟屏".to_string()
                    } else if display_id.eq_ignore_ascii_case("primary") {
                        "Primary".to_string()
                    } else {
                        display_id.clone()
                    };
                    (name, is_v)
                });
            WindowLocationEntry {
                window_id: w.window_id,
                pid: w.pid,
                app_name: w.app_name.clone(),
                bundle_id: w.bundle_id.clone(),
                title: w.title.clone(),
                display_id,
                display_name,
                is_on_virtual_display: is_on_virtual,
                moved_by_vela: tracked.is_some(),
                original_display_id: tracked.map(|r| r.original_display_id.clone()),
                is_frontmost: w.is_frontmost,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_frontmost
            .cmp(&a.is_frontmost)
            .then_with(|| b.moved_by_vela.cmp(&a.moved_by_vela))
            .then_with(|| a.app_name.cmp(&b.app_name))
            .then_with(|| a.window_id.cmp(&b.window_id))
    });
    entries
}

/// Resolves the best matching `window_id` for an app query from `entries`, prioritizing moved
/// windows (when `prefer_moved_by_vela` is true for `return_window`) and frontmost windows.
pub fn resolve_window_id_in_locations(
    entries: &[WindowLocationEntry],
    app_query: &str,
    prefer_moved_by_vela: bool,
) -> Option<u32> {
    let q = app_query.trim();
    if q.is_empty() {
        return None;
    }
    entries
        .iter()
        .filter(|e| matches_app_filter(&e.app_name, &e.bundle_id, &e.title, q))
        .max_by_key(|e| (prefer_moved_by_vela && e.moved_by_vela, e.is_frontmost))
        .map(|e| e.window_id)
}

/// Bounded LRU cache mapping Windows `pid -> (app_name, exe_name, full_path, creation_time)`
/// validated against OS `GetProcessTimes` (`FILETIME`) to remain 100% immune to Windows PID reuse,
/// while strictly rejecting `pid == 0` and `pid == self_pid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedProcessIdentity {
    pub app_name: String,
    pub exe_name: String,
    pub full_path: String,
    pub creation_time: u64,
}

#[derive(Debug)]
pub struct ProcessIdentityCache {
    entries: HashMap<u32, CachedProcessIdentity>,
    lru_order: Vec<u32>,
    max_entries: usize,
}

impl Default for ProcessIdentityCache {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_ENTRIES)
    }
}

impl ProcessIdentityCache {
    pub const DEFAULT_MAX_ENTRIES: usize = 256;

    pub fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: HashMap::with_capacity(cap.min(256)),
            lru_order: Vec::with_capacity(cap.min(256)),
            max_entries: cap,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, pid: u32) {
        if let Some(pos) = self.lru_order.iter().position(|&p| p == pid) {
            self.lru_order.remove(pos);
            self.lru_order.push(pid);
        }
    }

    /// Returns a cached entry iff `pid` is valid (`!= 0 && != self_pid`), `creation_time > 0`,
    /// and the stored `creation_time` matches the live OS `GetProcessTimes` timestamp.
    pub fn get_validated(
        &mut self,
        pid: u32,
        self_pid: u32,
        live_creation_time: u64,
    ) -> Option<CachedProcessIdentity> {
        if pid == 0 || pid == self_pid || live_creation_time == 0 {
            return None;
        }
        let matches = self
            .entries
            .get(&pid)
            .is_some_and(|e| e.creation_time == live_creation_time);
        if matches {
            self.touch(pid);
            return self.entries.get(&pid).cloned();
        }
        // PID was reused by a new process -> evict stale entry immediately.
        if self.entries.remove(&pid).is_some()
            && let Some(pos) = self.lru_order.iter().position(|&p| p == pid)
        {
            self.lru_order.remove(pos);
        }
        None
    }

    pub fn insert(&mut self, pid: u32, self_pid: u32, identity: CachedProcessIdentity) {
        if pid == 0 || pid == self_pid || identity.creation_time == 0 {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.entries.entry(pid) {
            e.insert(identity);
            self.touch(pid);
            return;
        }
        if self.entries.len() >= self.max_entries
            && let Some(evict_pid) = self.lru_order.first().copied()
        {
            self.lru_order.remove(0);
            self.entries.remove(&evict_pid);
        }
        self.entries.insert(pid, identity);
        self.lru_order.push(pid);
    }

    /// Resolves `(app_name, exe_name, full_path)` using `live_creation_time` validation, invoking
    /// `query_full_path` strictly on cache miss or PID reuse (never for `pid == 0` or `self_pid`).
    pub fn resolve_with<FPath>(
        &mut self,
        pid: u32,
        self_pid: u32,
        live_creation_time: u64,
        query_full_path: FPath,
    ) -> Option<CachedProcessIdentity>
    where
        FPath: FnOnce() -> Option<String>,
    {
        if pid == 0 || pid == self_pid {
            return None;
        }
        if let Some(hit) = self.get_validated(pid, self_pid, live_creation_time) {
            return Some(hit);
        }
        let full_path = query_full_path()?;
        let raw_file = full_path.rsplit(['\\', '/']).find(|s| !s.is_empty());
        let exe_name = raw_file.unwrap_or("app.exe").to_ascii_lowercase();
        let app_name = raw_file
            .map(|f| match f.rsplit_once('.') {
                Some((stem, _)) if !stem.is_empty() => stem,
                _ => f,
            })
            .unwrap_or("Application")
            .to_string();
        let entry = CachedProcessIdentity {
            app_name,
            exe_name,
            full_path,
            creation_time: live_creation_time,
        };
        if live_creation_time > 0 {
            self.insert(pid, self_pid, entry.clone());
        }
        Some(entry)
    }
}

/// Planned action for [`WindowManager::pull_window`] so physical displays handle both
/// single-monitor bring-to-front/unminimize and multi-monitor cross-display pulls cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullWindowAction {
    /// Window is already visible on the active physical monitor — raise & focus in place
    /// without needlessly shrinking/centering or polluting cross-display return tracking.
    BringToFrontOnly,
    /// Move (or unminimize) the window onto `target_monitor` at `dst` and record the move
    /// against `target_display_id` (`"virtual"`, `"primary"`, or `"physical:..."`).
    MoveAndRecord {
        dst: SavedWindowRect,
        target_display_id: String,
    },
}

/// Resolves the canonical display ID (`"virtual"`, `"primary"`, or `"physical:..."`) matching
/// `bounds` `(left, top, width, height)` in `displays`.
pub fn resolve_display_id_for_bounds(
    bounds: (i32, i32, i32, i32),
    displays: &[DisplayPlacementBounds],
) -> String {
    if let Some(exact) = displays.iter().find(|d| d.monitor_rect == bounds) {
        return exact.display_id.clone();
    }
    let cx = bounds.0 + bounds.2 / 2;
    let cy = bounds.1 + bounds.3 / 2;
    if let Some(containing) = displays
        .iter()
        .find(|d| is_center_in_monitor(cx, cy, d.monitor_rect))
    {
        return containing.display_id.clone();
    }
    "primary".to_string()
}

/// Resolves the canonical display ID containing the center of `rect`.
pub fn resolve_display_id_for_rect(
    rect: SavedWindowRect,
    displays: &[DisplayPlacementBounds],
) -> String {
    resolve_display_id_for_bounds((rect.left, rect.top, rect.width, rect.height), displays)
}

/// Pure testable planner for `PullWindow` across both virtual and physical displays.
pub fn plan_pull_window_action(
    orig: SavedWindowRect,
    was_iconic: bool,
    origin_display_id: &str,
    target_monitor: (i32, i32, i32, i32),
    displays: &[DisplayPlacementBounds],
) -> PullWindowAction {
    let target_display_id = resolve_display_id_for_bounds(target_monitor, displays);
    let already_on_target = origin_display_id.eq_ignore_ascii_case(&target_display_id);
    if !was_iconic && already_on_target && !target_display_id.eq_ignore_ascii_case("virtual") {
        return PullWindowAction::BringToFrontOnly;
    }
    let dst = compute_pulled_rect(orig, target_monitor);
    PullWindowAction::MoveAndRecord {
        dst,
        target_display_id,
    }
}

/// Manages window enumeration, cross-display spatial moves, pull/return state, app icons, and thumbnails.
#[derive(Default)]
pub struct WindowManager {
    spatial: Mutex<WindowSpatialTracker>,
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

    /// Returns active displays (`DisplayPlacementBounds`) using live Win32 monitor + work area queries.
    pub fn display_placement_bounds(&self) -> Vec<DisplayPlacementBounds> {
        #[cfg(windows)]
        {
            windows_impl::enumerate_display_placement_bounds_win32()
        }
        #[cfg(not(windows))]
        {
            let monitors = crate::display::enumerate_monitors();
            display_placement_bounds_from_monitors(&monitors, None)
        }
    }

    /// Lists windows with live display IDs, optional CN/EN `app_filter`, and Vela spatial move metadata.
    pub fn list_window_locations(&self, app_filter: Option<&str>) -> Vec<WindowLocationEntry> {
        #[cfg(windows)]
        {
            let displays = windows_impl::enumerate_display_placement_bounds_win32();
            let raw = windows_impl::enumerate_spatial_windows_win32(&displays);
            let Ok(tracker) = self.spatial.lock() else {
                return Vec::new();
            };
            build_window_location_entries(&raw, &displays, &tracker, app_filter, std::process::id())
        }
        #[cfg(not(windows))]
        {
            let _ = app_filter;
            Vec::new()
        }
    }

    /// Enumerates visible top-level windows in Z-order for UIA target-display selection.
    pub fn list_raw_spatial_windows(
        &self,
        displays: &[DisplayPlacementBounds],
    ) -> Vec<RawSpatialWindow> {
        #[cfg(windows)]
        {
            windows_impl::enumerate_spatial_windows_win32(displays)
        }
        #[cfg(not(windows))]
        {
            let _ = displays;
            Vec::new()
        }
    }

    /// Resolves a window ID matching `app_query` using CN/EN fuzzy alias rules.
    pub fn resolve_window_id_by_app(
        &self,
        app_query: &str,
        prefer_moved_by_vela: bool,
    ) -> Option<u32> {
        let entries = self.list_window_locations(None);
        resolve_window_id_in_locations(&entries, app_query, prefer_moved_by_vela)
    }

    /// Number of windows currently moved/pulled by Vela and awaiting return.
    pub fn moved_window_count(&self) -> usize {
        self.spatial.lock().map(|t| t.len()).unwrap_or(0)
    }

    /// Sorted window IDs currently tracked as moved by Vela.
    pub fn moved_window_ids(&self) -> Vec<u32> {
        self.spatial
            .lock()
            .map(|t| t.moved_ids())
            .unwrap_or_default()
    }

    /// Moves `window_id` onto `target_display` (`"virtual"`, `"primary"`, `"physical:<id>"`),
    /// snapshotting its true original rect + display ID on the first hop.
    pub fn move_window_to_display(
        &self,
        window_id: u32,
        target_display: &str,
        fit_to_display: bool,
    ) -> Result<MoveWindowOutcome, (String, String, bool)> {
        if window_id == 0 {
            return Err((
                "INVALID_PARAM".to_string(),
                "window_id must be non-zero".to_string(),
                false,
            ));
        }
        #[cfg(windows)]
        {
            let displays = windows_impl::enumerate_display_placement_bounds_win32();
            let target = resolve_strict_display_target(&displays, target_display)?;
            let outcome = windows_impl::move_window_spatial_win32(
                window_id,
                &displays,
                target,
                fit_to_display,
            )?;
            let mut tracker = self.spatial.lock().map_err(|_| {
                (
                    "INTERNAL_ERROR".to_string(),
                    "window spatial tracker mutex poisoned".to_string(),
                    false,
                )
            })?;
            let rec = tracker.record_move(
                window_id,
                outcome.pid,
                outcome.app_name.clone(),
                outcome.bundle_id.clone(),
                outcome.origin_display_id.clone(),
                target.display_id.clone(),
                outcome.prev_rect,
            );
            Ok(MoveWindowOutcome {
                window_id,
                app_name: rec.app_name,
                display_id: rec.current_display_id,
                original_display_id: rec.original_display_id,
                moved_by_vela: true,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (window_id, target_display, fit_to_display);
            Err((
                "UNSUPPORTED_PLATFORM".to_string(),
                "Win32 window move is only available on Windows".to_string(),
                false,
            ))
        }
    }

    /// Pulls `window_id` onto the target monitor, remembering its true original display & geometry.
    pub fn pull_window(&self, window_id: u32, target_monitor: (i32, i32, i32, i32)) {
        #[cfg(windows)]
        {
            let _ = crate::lock_screen::switch_current_thread_to_default_desktop_only_result();
            let displays = windows_impl::enumerate_display_placement_bounds_win32();
            if let Some((orig, was_iconic)) = windows_impl::snapshot_window_rect_win32(window_id) {
                let origin_display_id = resolve_display_id_for_rect(orig, &displays);
                match plan_pull_window_action(
                    orig,
                    was_iconic,
                    &origin_display_id,
                    target_monitor,
                    &displays,
                ) {
                    PullWindowAction::BringToFrontOnly => {
                        windows_impl::focus_window_win32(window_id);
                    }
                    PullWindowAction::MoveAndRecord {
                        dst,
                        target_display_id,
                    } => {
                        windows_impl::apply_pulled_window_rect_win32(
                            window_id,
                            dst,
                            was_iconic,
                            orig.was_maximized,
                        );
                        if !origin_display_id.eq_ignore_ascii_case(&target_display_id)
                            && let Ok(mut tracker) = self.spatial.lock()
                        {
                            let (pid, app_name, bundle_id) =
                                windows_impl::window_identity_win32(window_id);
                            tracker.record_move(
                                window_id,
                                pid,
                                app_name,
                                bundle_id,
                                origin_display_id,
                                target_display_id,
                                orig,
                            );
                        }
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (window_id, target_monitor);
        }
    }

    /// Restores a previously moved or pulled window to its original display and coordinates.
    pub fn return_window(&self, window_id: u32) {
        let removed = self
            .spatial
            .lock()
            .ok()
            .and_then(|mut tracker| tracker.remove_return(window_id));
        #[cfg(windows)]
        if let Some(rec) = removed {
            windows_impl::restore_window_rect(window_id, rec.original_rect);
        }
        #[cfg(not(windows))]
        {
            let _ = removed;
        }
    }

    /// Returns all previously moved/pulled windows back to their original positions using non-blocking
    /// `ShowWindowAsync` + `SetWindowPos(..., SWP_ASYNCWINDOWPOS)` bounded within
    /// [`WINDOW_RETURN_SHUTDOWN_BUDGET`] so a hung external process can never stall teardown.
    pub fn return_all_windows(&self) {
        let entries: Vec<(u32, SavedWindowRect)> = self
            .spatial
            .lock()
            .ok()
            .map(|mut tracker| {
                tracker
                    .drain_all()
                    .into_iter()
                    .map(|rec| (rec.window_id, rec.original_rect))
                    .collect()
            })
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
    /// `(left, top, width, height)` (`rcWork`), after verifying HWND validity, owner PID != self,
    /// and matching WTS session ID.
    pub fn evacuate_windows_from_monitor(
        &self,
        vdd_bounds: (i32, i32, i32, i32),
        primary_work_area: (i32, i32, i32, i32),
    ) -> usize {
        evacuate_windows_from_monitor_verified(vdd_bounds, primary_work_area).0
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

/// Verifies that a window's owner PID and WTS session ID belong to the active interactive
/// session (and never the Vela host process itself) before evacuating it across displays.
pub fn should_evacuate_window_for_session(
    window_pid: u32,
    self_pid: u32,
    window_session_id: Option<u32>,
    expected_session_id: Option<u32>,
) -> bool {
    if window_pid == 0 || window_pid == self_pid {
        return false;
    }
    if let Some(expected) = expected_session_id {
        return window_session_id == Some(expected);
    }
    true
}

/// Verifies that a post-evacuation window rectangle no longer has its center stranded inside
/// `vdd_bounds` and intersects `primary_work_area`.
pub fn verify_window_evacuated_into_work_area(
    actual_rect: (i32, i32, i32, i32),
    vdd_bounds: (i32, i32, i32, i32),
    primary_work_area: (i32, i32, i32, i32),
) -> bool {
    let (l, t, w, h) = actual_rect;
    let cx = l.saturating_add(w.max(1) / 2);
    let cy = t.saturating_add(h.max(1) / 2);
    let (vl, vt, vw, vh) = vdd_bounds;
    let still_on_vdd = vw > 0
        && vh > 0
        && cx >= vl
        && cx < vl.saturating_add(vw)
        && cy >= vt
        && cy < vt.saturating_add(vh);
    if still_on_vdd {
        return false;
    }
    let (pl, pt, pw, ph) = primary_work_area;
    pw > 0
        && ph > 0
        && l < pl.saturating_add(pw)
        && l.saturating_add(w.max(1)) > pl
        && t < pt.saturating_add(ph)
        && t.saturating_add(h.max(1)) > pt
}

/// Evacuates verified top-level windows from `vdd_bounds` to `primary_work_area` (`rcWork`)
/// using non-blocking Win32 calls, returning `(evacuated_count, all_verified_clear)`.
pub fn evacuate_windows_from_monitor_verified(
    vdd_bounds: (i32, i32, i32, i32),
    primary_work_area: (i32, i32, i32, i32),
) -> (usize, bool) {
    if vdd_bounds.2 <= 0
        || vdd_bounds.3 <= 0
        || primary_work_area.2 <= 0
        || primary_work_area.3 <= 0
    {
        return (0, true);
    }
    #[cfg(windows)]
    {
        windows_impl::evacuate_windows_from_monitor_win32(vdd_bounds, primary_work_area)
    }
    #[cfg(not(windows))]
    {
        let _ = (vdd_bounds, primary_work_area);
        (0, true)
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
        APP_ICON_SIZE, CachedProcessIdentity, DisplayPlacementBounds, MAX_WINDOW_THUMBNAILS,
        MonitorDescriptor, ProcessIdentityCache, SavedWindowRect, bgra_to_rgba,
        capture_display_thumbnails_with, compute_evacuated_rect, compute_thumbnail_dimensions,
        encode_bgra_thumbnail_base64, encode_rgba_png_base64, is_auto_follow_window_size,
        is_center_in_monitor, scale_rgba_bilinear,
    };
    use crate::png_util;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock};
    use vela_protocol::{DisplayThumbnailEntry, WindowInfo, WindowThumbnailEntry};
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HALFTONE, HBITMAP,
        HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode,
        StretchBlt,
    };
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, DestroyIcon, EnumWindows, GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM,
        GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassLongPtrW, GetClassNameW, GetForegroundWindow,
        GetIconInfo, GetShellWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, HICON, HWND_TOP, ICON_BIG, ICON_SMALL,
        ICON_SMALL2, ICONINFO, IsIconic, IsWindow, IsWindowVisible, IsZoomed, PW_RENDERFULLCONTENT,
        SMTO_ABORTIFHUNG, SW_MAXIMIZE, SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetForegroundWindow,
        SetWindowPos, ShowWindow, ShowWindowAsync, WINDOWPLACEMENT, WM_GETICON, WS_CHILD,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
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

    struct ProcessHandleGuard(HANDLE);
    impl Drop for ProcessHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn process_identity_cache() -> &'static Mutex<ProcessIdentityCache> {
        static CACHE: OnceLock<Mutex<ProcessIdentityCache>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(ProcessIdentityCache::default()))
    }

    fn query_process_identity_cached(pid: u32) -> Option<CachedProcessIdentity> {
        let self_pid = std::process::id();
        if pid == 0 || pid == self_pid {
            return None;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let _handle_guard = ProcessHandleGuard(handle);

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let creation_time =
            if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
                .is_ok()
            {
                (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime)
            } else {
                0
            };

        let mut cache = process_identity_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.resolve_with(pid, self_pid, creation_time, || {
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
            if !ok || len == 0 {
                None
            } else {
                Some(String::from_utf16_lossy(&buf[..len as usize]))
            }
        })
    }

    fn process_exe_full_path(pid: u32) -> Option<String> {
        query_process_identity_cached(pid).map(|id| id.full_path)
    }

    fn process_exe_info(pid: u32) -> (String, String) {
        let Some(id) = query_process_identity_cached(pid) else {
            return ("Application".to_string(), format!("pid:{pid}"));
        };
        (id.app_name, id.exe_name)
    }

    pub fn enumerate_user_windows(target_monitor: (i32, i32, i32, i32)) -> Vec<WindowInfo> {
        struct Ctx {
            shell: HWND,
            self_pid: u32,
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
            if pid == 0 || pid == ctx.self_pid {
                return BOOL(1);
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
            self_pid: std::process::id(),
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

    /// Reliably raises and focuses `hwnd` even when invoked from a background session-agent
    /// process subject to Windows `ForegroundLockTimeout` (attaching thread input to the current
    /// foreground thread for the duration of the raise, and always detaching).
    fn bring_window_to_front_win32(hwnd: HWND) {
        let _ = crate::lock_screen::switch_current_thread_to_default_desktop_only_result();
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return;
        }
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let cur_tid = GetCurrentThreadId();
            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.0.is_null() {
                GetWindowThreadProcessId(fg_hwnd, None)
            } else {
                0
            };
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }

    pub fn snapshot_window_rect_win32(window_id: u32) -> Option<(SavedWindowRect, bool)> {
        let _ = crate::lock_screen::switch_current_thread_to_default_desktop_only_result();
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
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
        Some((
            SavedWindowRect {
                left: rect.left,
                top: rect.top,
                width: (rect.right - rect.left).max(320),
                height: (rect.bottom - rect.top).max(240),
                was_maximized,
            },
            was_iconic,
        ))
    }

    pub fn apply_pulled_window_rect_win32(
        window_id: u32,
        dst: SavedWindowRect,
        was_iconic: bool,
        was_maximized: bool,
    ) {
        let _ = crate::lock_screen::switch_current_thread_to_default_desktop_only_result();
        let hwnd = HWND(window_id as usize as *mut c_void);
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return;
        }
        if was_iconic || was_maximized {
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                dst.left,
                dst.top,
                dst.width,
                dst.height,
                SWP_SHOWWINDOW,
            );
            if was_maximized {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
        bring_window_to_front_win32(hwnd);
    }

    pub fn restore_window_rect(window_id: u32, rect: SavedWindowRect) {
        let _ = crate::lock_screen::switch_current_thread_to_default_desktop_only_result();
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
    ) -> (usize, bool) {
        let self_pid = std::process::id();
        let expected_sid = crate::service::current_windows_session_id();
        let windows = enumerate_user_windows(vdd_bounds);
        let mut evacuated = 0usize;
        let mut all_verified = true;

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
            let mut win_pid: u32 = 0;
            unsafe {
                let _ = GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
            }
            let win_sid = crate::service::process_session_id(win_pid);
            if !super::should_evacuate_window_for_session(win_pid, self_pid, win_sid, expected_sid)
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

            let moved_ok = unsafe {
                // Use asynchronous cross-process window APIs (`ShowWindowAsync` + `SWP_ASYNCWINDOWPOS`)
                // so a hung third-party UI thread can NEVER stall VDD teardown or SCM service stop!
                if was_maximized {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                }
                let async_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                // Apply twice so Per-Monitor-V2 DPI apps settle WM_DPICHANGED cleanly onto the
                // primary monitor's work area.
                let r1 = SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, async_flags).is_ok();
                let r2 = SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, async_flags).is_ok();
                if was_maximized {
                    let _ = ShowWindowAsync(hwnd, SW_MAXIMIZE);
                }
                r1 || r2
            };
            if !moved_ok {
                all_verified = false;
            }
            tracing::info!(
                "Evacuated stranded window '{}' (app={}, pid={}, sid={:?}, hwnd={:#x}, was_max={}) from virtual monitor {:?} to ({}, {}, {}x{})",
                win.title,
                win.bundle_id,
                win_pid,
                win_sid,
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

        (evacuated, all_verified)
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
        bring_window_to_front_win32(hwnd);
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

    pub struct Win32SpatialMoveResult {
        pub prev_rect: SavedWindowRect,
        pub origin_display_id: String,
        pub pid: u32,
        pub app_name: String,
        pub bundle_id: String,
    }

    fn monitor_work_areas_win32() -> HashMap<String, (i32, i32, i32, i32)> {
        use windows::Win32::Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
        };
        let mut map = HashMap::<String, (i32, i32, i32, i32)>::new();
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let out = unsafe { &mut *(lparam.0 as *mut HashMap<String, (i32, i32, i32, i32)>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let nul = info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len());
                let dev = String::from_utf16_lossy(&info.szDevice[..nul]);
                let rc = info.monitorInfo.rcWork;
                out.insert(
                    dev,
                    (
                        rc.left,
                        rc.top,
                        (rc.right - rc.left).max(0),
                        (rc.bottom - rc.top).max(0),
                    ),
                );
            }
            BOOL(1)
        }
        let ptr = &mut map as *mut _ as isize;
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(ptr)) };
        map
    }

    pub fn enumerate_display_placement_bounds_win32() -> Vec<DisplayPlacementBounds> {
        let monitors = crate::display::enumerate_monitors();
        let work_areas = monitor_work_areas_win32();
        super::display_placement_bounds_from_monitors(&monitors, Some(&work_areas))
    }

    pub fn window_identity_win32(window_id: u32) -> (u32, String, String) {
        let hwnd = HWND(window_id as isize as *mut c_void);
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return (0, String::new(), String::new());
        }
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let (app_name, bundle_id) = process_exe_info(pid);
        (pid, app_name, bundle_id)
    }

    fn resolve_hwnd_display_id(
        hwnd: HWND,
        displays: &[DisplayPlacementBounds],
        rect: (i32, i32, i32, i32),
    ) -> String {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
        };
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if !hmon.0.is_null() {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let nul = info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len());
                let dev = String::from_utf16_lossy(&info.szDevice[..nul]);
                if let Some(found) = displays
                    .iter()
                    .find(|d| !d.device_name.is_empty() && d.device_name.eq_ignore_ascii_case(&dev))
                {
                    return found.display_id.clone();
                }
            }
        }
        let cx = rect.0 + rect.2 / 2;
        let cy = rect.1 + rect.3 / 2;
        if let Some(found) = displays.iter().find(|d| {
            let (ml, mt, mw, mh) = d.monitor_rect;
            cx >= ml && cx < ml + mw && cy >= mt && cy < mt + mh
        }) {
            return found.display_id.clone();
        }
        displays
            .iter()
            .find(|d| d.display_id.eq_ignore_ascii_case("primary") || d.is_primary)
            .map(|d| d.display_id.clone())
            .unwrap_or_else(|| "primary".to_string())
    }

    pub fn enumerate_spatial_windows_win32(
        displays: &[DisplayPlacementBounds],
    ) -> Vec<super::RawSpatialWindow> {
        struct EnumCtx<'a> {
            displays: &'a [DisplayPlacementBounds],
            shell: HWND,
            fg: HWND,
            self_pid: u32,
            out: Vec<super::RawSpatialWindow>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
            if !is_eligible_user_window(hwnd, ctx.shell) {
                return BOOL(1);
            }
            let mut pid: u32 = 0;
            let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 || pid == ctx.self_pid {
                return BOOL(1);
            }
            let (app_name, bundle_id) = process_exe_info(pid);
            let mut title_buf = [0u16; 256];
            let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
            let title = if title_len > 0 {
                String::from_utf16_lossy(&title_buf[..title_len as usize])
            } else {
                String::new()
            };
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return BOOL(1);
            }
            let rect_tuple = (
                rect.left,
                rect.top,
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
            );
            let display_id = resolve_hwnd_display_id(hwnd, ctx.displays, rect_tuple);
            ctx.out.push(super::RawSpatialWindow {
                window_id: hwnd.0 as isize as u32,
                pid,
                app_name,
                bundle_id,
                title,
                display_id,
                is_frontmost: hwnd == ctx.fg,
                rect: rect_tuple,
            });
            BOOL(1)
        }
        let fg = unsafe { GetForegroundWindow() };
        let shell = unsafe { GetShellWindow() };
        let mut ctx = EnumCtx {
            displays,
            shell,
            fg,
            self_pid: std::process::id(),
            out: Vec::new(),
        };
        let ptr = (&raw mut ctx) as isize;
        let _ = unsafe { EnumWindows(Some(cb), LPARAM(ptr)) };
        ctx.out
    }

    pub fn move_window_spatial_win32(
        window_id: u32,
        displays: &[DisplayPlacementBounds],
        target: &DisplayPlacementBounds,
        fit_to_display: bool,
    ) -> Result<Win32SpatialMoveResult, (String, String, bool)> {
        let hwnd = HWND(window_id as isize as *mut c_void);
        if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err((
                "TARGET_NOT_FOUND".to_string(),
                format!("window #{window_id} does not exist"),
                true,
            ));
        }
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 || pid == std::process::id() {
            return Err((
                "PERMISSION_DENIED".to_string(),
                "cannot move Vela host own window".to_string(),
                false,
            ));
        }
        if is_cloaked(hwnd) || unsafe { !IsWindowVisible(hwnd).as_bool() } {
            return Err((
                "TARGET_NOT_FOUND".to_string(),
                format!("window #{window_id} is not visible"),
                true,
            ));
        }

        let was_maximized = unsafe { IsZoomed(hwnd).as_bool() };
        let was_minimized = unsafe { IsIconic(hwnd).as_bool() };
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let have_wp = unsafe { GetWindowPlacement(hwnd, &mut wp) }.is_ok();
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() && !have_wp {
            return Err((
                "TARGET_NOT_FOUND".to_string(),
                format!("window #{window_id} rect unavailable"),
                true,
            ));
        }
        let prev_rect = if (was_maximized || was_minimized) && have_wp {
            let nr = wp.rcNormalPosition;
            if nr.right > nr.left && nr.bottom > nr.top {
                SavedWindowRect {
                    left: nr.left,
                    top: nr.top,
                    width: (nr.right - nr.left).max(1),
                    height: (nr.bottom - nr.top).max(1),
                    was_maximized,
                }
            } else {
                SavedWindowRect {
                    left: rect.left,
                    top: rect.top,
                    width: (rect.right - rect.left).max(1),
                    height: (rect.bottom - rect.top).max(1),
                    was_maximized,
                }
            }
        } else {
            SavedWindowRect {
                left: rect.left,
                top: rect.top,
                width: (rect.right - rect.left).max(1),
                height: (rect.bottom - rect.top).max(1),
                was_maximized,
            }
        };

        let cur_tuple = (
            prev_rect.left,
            prev_rect.top,
            prev_rect.width,
            prev_rect.height,
        );
        let origin_display_id = resolve_hwnd_display_id(hwnd, displays, cur_tuple);

        if was_maximized || was_minimized {
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
        let (new_l, new_t, new_w, new_h) =
            super::compute_spatial_target_rect(cur_tuple, target, fit_to_display);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        // Double SetWindowPos settles Per-Monitor-V2 WM_DPICHANGED resizing without stealing focus.
        if let Err(err) = unsafe { SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, flags) } {
            return Err((
                "PERMISSION_DENIED".to_string(),
                format!("SetWindowPos rejected move for window #{window_id}: {err}"),
                false,
            ));
        }
        let _ = unsafe { SetWindowPos(hwnd, None, new_l, new_t, new_w, new_h, flags) };
        if was_maximized && !fit_to_display {
            let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        }

        let (app_name, bundle_id) = process_exe_info(pid);
        Ok(Win32SpatialMoveResult {
            prev_rect,
            origin_display_id,
            pid,
            app_name,
            bundle_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read as _;

    #[test]
    fn spatial_tracker_preserves_original_rect_and_display_across_multi_hop_moves() {
        let mut tracker = WindowSpatialTracker::new();
        let orig_rect = SavedWindowRect {
            left: 120,
            top: 80,
            width: 1280,
            height: 820,
            was_maximized: true,
        };
        let r1 = tracker.record_move(
            42,
            1001,
            "WeChat".into(),
            "WeChat.exe".into(),
            "primary".into(),
            "virtual".into(),
            orig_rect,
        );
        assert_eq!(r1.original_display_id, "primary");
        assert_eq!(r1.current_display_id, "virtual");

        // Second hop: virtual -> physical:2 must KEEP original_display_id="primary" & orig_rect!
        let second_rect = SavedWindowRect {
            left: 1920,
            top: 0,
            width: 1080,
            height: 700,
            was_maximized: false,
        };
        let r2 = tracker.record_move(
            42,
            1001,
            "WeChat".into(),
            "WeChat.exe".into(),
            "virtual".into(),
            r"physical:\\.\DISPLAY2".into(),
            second_rect,
        );
        assert_eq!(r2.original_display_id, "primary");
        assert_eq!(r2.original_rect, orig_rect);
        assert_eq!(r2.current_display_id, r"physical:\\.\DISPLAY2");

        let restored = tracker.remove_return(42).expect("tracked window");
        assert_eq!(restored.original_display_id, "primary");
        assert_eq!(restored.original_rect, orig_rect);
        assert!(tracker.is_empty());
    }

    #[test]
    fn cn_en_app_matcher_handles_aliases_uwp_and_guards_code_false_positives() {
        assert!(matches_app_filter(
            "WeChat.exe",
            "WeChat.exe",
            "微信",
            "微信"
        ));
        assert!(matches_app_filter(
            "msedge.exe",
            "msedge.exe",
            "Docs",
            "浏览器"
        ));
        assert!(matches_app_filter(
            "chrome.exe",
            "chrome.exe",
            "Home",
            "谷歌"
        ));
        assert!(matches_app_filter(
            "WindowsTerminal.exe",
            "WindowsTerminal.exe",
            "PowerShell",
            "终端"
        ));
        assert!(matches_app_filter(
            "notepad.exe",
            "notepad.exe",
            "todo.txt",
            "记事本"
        ));
        assert!(matches_app_filter(
            "Feishu.exe",
            "Feishu.exe",
            "Messages",
            "飞书"
        ));
        assert!(matches_app_filter(
            "DingTalk.exe",
            "DingTalk.exe",
            "Work",
            "钉钉"
        ));
        assert!(matches_app_filter(
            "WXWork.exe",
            "WXWork.exe",
            "Corp",
            "企业微信"
        ));
        assert!(matches_app_filter("Code.exe", "Code.exe", "vela", "代码"));
        assert!(matches_app_filter(
            "Cursor.exe",
            "Cursor.exe",
            "main.rs",
            "code"
        ));
        assert!(matches_app_filter(
            "ApplicationFrameHost.exe",
            "ApplicationFrameHost.exe",
            "计算器",
            "calculator"
        ));
        // Must NOT false-match Xcode / codex / Notepad title mentioning code, nor confuse browsers.
        assert!(!matches_app_filter(
            "Xcode.exe",
            "Xcode.exe",
            "Project",
            "代码"
        ));
        assert!(!matches_app_filter("codex.exe", "codex.exe", "CLI", "code"));
        assert!(!matches_app_filter(
            "msedge.exe",
            "msedge.exe",
            "Docs",
            "chrome"
        ));
        assert!(!matches_app_filter(
            "Code.exe", "Code.exe", "repo", "cursor"
        ));
        assert!(!matches_app_filter(
            "notepad.exe",
            "notepad.exe",
            "code notes.txt",
            "代码"
        ));
    }

    #[test]
    fn spatial_display_resolution_rect_fit_and_self_pid_exclusion() {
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
                display_id: r"physical:\\.\DISPLAY2".into(),
                label: "Dell U2723QE".into(),
                device_name: r"\\.\DISPLAY2".into(),
                is_virtual: false,
                is_primary: false,
                monitor_rect: (1920, 0, 2560, 1440),
                work_area: (1920, 0, 2560, 1400),
            },
            DisplayPlacementBounds {
                display_id: "virtual".into(),
                label: "Vela 虚拟屏".into(),
                device_name: r"\\.\DISPLAY3".into(),
                is_virtual: true,
                is_primary: false,
                monitor_rect: (-1080, 0, 1080, 1920),
                work_area: (-1080, 0, 1080, 1920),
            },
        ];

        assert_eq!(
            resolve_strict_display_target(&displays, "virtual")
                .unwrap()
                .display_id,
            "virtual"
        );
        assert_eq!(
            resolve_strict_display_target(&displays, "physical:DISPLAY2")
                .unwrap()
                .display_id,
            r"physical:\\.\DISPLAY2"
        );
        assert_eq!(
            resolve_strict_display_target(&displays, "physical:9999")
                .unwrap_err()
                .0,
            "TARGET_NOT_FOUND"
        );

        let fitted = compute_spatial_target_rect((50, 50, 1600, 1000), &displays[2], true);
        assert!(fitted.0 >= -1080 && fitted.0 + fitted.2 <= 0);
        assert!(fitted.2 <= 1080 && fitted.3 <= 1920);

        let kept = compute_spatial_target_rect((50, 50, 1600, 1000), &displays[2], false);
        assert_eq!((kept.2, kept.3), (1600, 1000));
        assert!(kept.0 >= -1080 && kept.1 >= 0);

        let mut tracker = WindowSpatialTracker::new();
        tracker.record_move(
            101,
            200,
            "WeChat.exe".into(),
            "WeChat.exe".into(),
            "primary".into(),
            "virtual".into(),
            SavedWindowRect {
                left: 100,
                top: 100,
                width: 900,
                height: 700,
                was_maximized: false,
            },
        );
        let raw = vec![
            RawSpatialWindow {
                window_id: 99,
                pid: 9999,
                app_name: "vela-win.exe".into(),
                bundle_id: "vela-win.exe".into(),
                title: "Vela".into(),
                display_id: "primary".into(),
                is_frontmost: false,
                rect: (0, 0, 500, 500),
            },
            RawSpatialWindow {
                window_id: 101,
                pid: 200,
                app_name: "WeChat.exe".into(),
                bundle_id: "WeChat.exe".into(),
                title: "微信".into(),
                display_id: "virtual".into(),
                is_frontmost: true,
                rect: (-1000, 100, 900, 700),
            },
        ];
        let entries = build_window_location_entries(&raw, &displays, &tracker, Some("微信"), 9999);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].window_id, 101);
        assert!(entries[0].moved_by_vela);
        assert_eq!(entries[0].original_display_id.as_deref(), Some("primary"));
        assert!(entries[0].is_on_virtual_display);
    }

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

        // Verify standard 13-byte sRGB chunk precedes IDAT, then verify zlib stream decompresses
        // cleanly to 32 * (1 + 32*4) bytes.
        let srgb_offset = 8 + 4 + 4 + 13 + 4;
        assert_eq!(&png[srgb_offset + 4..srgb_offset + 8], b"sRGB");
        let idat_offset = srgb_offset + 4 + 4 + 1 + 4;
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
            // Opaque PNG fallback emits PNG color type 2 (RGB24, 3 B/px) with sRGB chunk.
            assert_eq!(decoded[25], 2, "expected RGB24 color type 2 for opaque PNG");
            let srgb_offset = 8 + 4 + 4 + 13 + 4;
            assert_eq!(&decoded[srgb_offset + 4..srgb_offset + 8], b"sRGB");
            let idat_offset = srgb_offset + 4 + 4 + 1 + 4;
            assert_eq!(&decoded[idat_offset + 4..idat_offset + 8], b"IDAT");
            let idat_len =
                u32::from_be_bytes(decoded[idat_offset..idat_offset + 4].try_into().unwrap())
                    as usize;
            let mut raw = Vec::new();
            ZlibDecoder::new(&decoded[idat_offset + 8..idat_offset + 8 + idat_len])
                .read_to_end(&mut raw)
                .unwrap();
            assert_eq!(raw.len(), 600 * (1 + 960 * 3));
            // Filter byte 1 (Sub) followed by first pixel RGB [0x30, 0x20, 0x10].
            assert_eq!(&raw[1..4], &[0x30, 0x20, 0x10]);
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

    #[test]
    fn evacuate_window_session_filter_and_work_area_verification() {
        // Rejects invalid PID=0, own process PID, and windows belonging to another WTS session.
        assert!(!should_evacuate_window_for_session(
            0,
            1000,
            Some(1),
            Some(1)
        ));
        assert!(!should_evacuate_window_for_session(
            1000,
            1000,
            Some(1),
            Some(1)
        ));
        assert!(!should_evacuate_window_for_session(
            2000,
            1000,
            Some(2),
            Some(1)
        ));
        assert!(!should_evacuate_window_for_session(
            2000,
            1000,
            None,
            Some(1)
        ));
        assert!(should_evacuate_window_for_session(
            2000,
            1000,
            Some(1),
            Some(1)
        ));

        let vdd = (2560, 0, 1920, 1080);
        let primary_work = (0, 0, 2560, 1400);
        // Window still centered inside VDD fails verification.
        assert!(!verify_window_evacuated_into_work_area(
            (2700, 100, 1000, 700),
            vdd,
            primary_work
        ));
        // Window cleanly moved into primary work area passes verification.
        assert!(verify_window_evacuated_into_work_area(
            (200, 100, 1000, 700),
            vdd,
            primary_work
        ));
        // Window off-screen outside both VDD and primary work area fails verification.
        assert!(!verify_window_evacuated_into_work_area(
            (-4000, -4000, 800, 600),
            vdd,
            primary_work
        ));
    }

    #[test]
    fn process_identity_cache_validates_creation_time_guards_self_pid_and_evicts_lru() {
        let mut cache = ProcessIdentityCache::new(2);
        let self_pid = 4242u32;
        let mut os_queries = 0usize;

        // Strictly guards pid == 0 and pid == self_pid without touching OS query closure.
        assert!(
            cache
                .resolve_with(0, self_pid, 100, || {
                    os_queries += 1;
                    Some(r"C:\bad.exe".into())
                })
                .is_none()
        );
        assert!(
            cache
                .resolve_with(self_pid, self_pid, 100, || {
                    os_queries += 1;
                    Some(r"C:\vela.exe".into())
                })
                .is_none()
        );
        assert_eq!(os_queries, 0);

        // First lookup misses and populates cache.
        let id1 = cache
            .resolve_with(1001, self_pid, 999_001, || {
                os_queries += 1;
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into())
            })
            .expect("chrome identity");
        assert_eq!(id1.app_name, "chrome");
        assert_eq!(id1.exe_name, "chrome.exe");
        assert_eq!(os_queries, 1);

        // Repeat lookup with matching creation_time hits cache with ZERO OS path query.
        let id1_hit = cache
            .resolve_with(1001, self_pid, 999_001, || {
                panic!("expected cache hit for matching (pid, creation_time)")
            })
            .expect("cached chrome");
        assert_eq!(id1_hit, id1);

        // Windows PID reuse: same PID 1001, NEW creation_time -> invalidates stale entry & refreshes!
        let id1_reused = cache
            .resolve_with(1001, self_pid, 999_999, || {
                os_queries += 1;
                Some(r"C:\Windows\System32\notepad.exe".into())
            })
            .expect("reused pid notepad");
        assert_eq!(id1_reused.app_name, "notepad");
        assert_eq!(id1_reused.exe_name, "notepad.exe");
        assert_eq!(os_queries, 2);

        // Bounded LRU eviction: inserting 2 more PIDs evicts oldest without exceeding max_entries=2.
        let _ = cache.resolve_with(2002, self_pid, 100_002, || {
            os_queries += 1;
            Some(r"C:\Apps\Code.exe".into())
        });
        assert_eq!(cache.len(), 2);
        // Touch 1001 so 2002 becomes LRU.
        let _ = cache.get_validated(1001, self_pid, 999_999).unwrap();
        let _ = cache.resolve_with(3003, self_pid, 100_003, || {
            os_queries += 1;
            Some(r"C:\Apps\wt.exe".into())
        });
        assert_eq!(cache.len(), 2);
        assert!(cache.get_validated(1001, self_pid, 999_999).is_some());
        assert!(cache.get_validated(2002, self_pid, 100_002).is_none());
        assert!(cache.get_validated(3003, self_pid, 100_003).is_some());
    }

    #[test]
    fn pull_window_planner_handles_single_and_multi_monitor_physical_and_virtual_displays() {
        let primary = DisplayPlacementBounds {
            display_id: "primary".into(),
            label: "Primary".into(),
            device_name: r"\\.\DISPLAY1".into(),
            is_virtual: false,
            is_primary: true,
            monitor_rect: (0, 0, 1920, 1080),
            work_area: (0, 0, 1920, 1040),
        };
        let secondary = DisplayPlacementBounds {
            display_id: r"physical:\\.\DISPLAY2".into(),
            label: "Secondary".into(),
            device_name: r"\\.\DISPLAY2".into(),
            is_virtual: false,
            is_primary: false,
            monitor_rect: (1920, 0, 2560, 1440),
            work_area: (1920, 0, 2560, 1400),
        };
        let vdd = DisplayPlacementBounds {
            display_id: "virtual".into(),
            label: "Vela Virtual".into(),
            device_name: r"\\.\DISPLAY3".into(),
            is_virtual: true,
            is_primary: false,
            monitor_rect: (-1200, 0, 1200, 2000),
            work_area: (-1200, 0, 1200, 2000),
        };
        let displays = vec![primary.clone(), secondary.clone(), vdd.clone()];

        // 1. Single-monitor / same physical monitor visible window -> BringToFrontOnly (no resize/tracker pollution).
        let on_primary = SavedWindowRect {
            left: 100,
            top: 100,
            width: 900,
            height: 600,
            was_maximized: false,
        };
        assert_eq!(
            resolve_display_id_for_rect(on_primary, &displays),
            "primary"
        );
        assert_eq!(
            plan_pull_window_action(on_primary, false, "primary", (0, 0, 1920, 1080), &displays),
            PullWindowAction::BringToFrontOnly
        );

        // 2. Minimized window whose normal rect is on the same physical monitor -> restores & fits cleanly.
        assert!(matches!(
            plan_pull_window_action(on_primary, true, "primary", (0, 0, 1920, 1080), &displays),
            PullWindowAction::MoveAndRecord {
                ref target_display_id,
                ..
            } if target_display_id == "primary"
        ));

        // 3. Multi-monitor physical pull (Secondary -> Primary): moves onto Primary, records actual
        //    "primary" target_display_id (NOT hardcoded "virtual"), and returns cleanly to Secondary!
        let on_secondary = SavedWindowRect {
            left: 2100,
            top: 120,
            width: 1200,
            height: 800,
            was_maximized: false,
        };
        let origin = resolve_display_id_for_rect(on_secondary, &displays);
        assert_eq!(origin, r"physical:\\.\DISPLAY2");
        let action =
            plan_pull_window_action(on_secondary, false, &origin, (0, 0, 1920, 1080), &displays);
        let (dst, target_id) = match action {
            PullWindowAction::MoveAndRecord {
                dst,
                target_display_id,
            } => (dst, target_display_id),
            other => panic!("expected MoveAndRecord, got {other:?}"),
        };
        assert_eq!(target_id, "primary");
        assert!(
            is_center_in_monitor(
                dst.left + dst.width / 2,
                dst.top + dst.height / 2,
                (0, 0, 1920, 1080)
            ),
            "pulled rect must land inside active physical monitor: {dst:?}"
        );

        let mut tracker = WindowSpatialTracker::new();
        tracker.record_move(
            777,
            4242,
            "Code".into(),
            "code.exe".into(),
            origin.clone(),
            target_id,
            on_secondary,
        );
        let returned = tracker
            .remove_return(777)
            .expect("tracked physical pull must return");
        assert_eq!(returned.original_display_id, r"physical:\\.\DISPLAY2");
        assert_eq!(returned.original_rect, on_secondary);

        // 4. Virtual display pull still targets "virtual".
        assert!(matches!(
            plan_pull_window_action(on_primary, false, "primary", (-1200, 0, 1200, 2000), &displays),
            PullWindowAction::MoveAndRecord {
                ref target_display_id,
                ..
            } if target_display_id == "virtual"
        ));
    }
}
