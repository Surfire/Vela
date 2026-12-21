//! Unified mixed-DPI physical-pixel display geometry snapshot and forward/inverse coordinate
//! mapping shared across `input_worker.rs`, `input.rs`, `cursor.rs`, and `session/mod.rs`.
//!
//! Design invariants (D3):
//! - Per-Monitor V2 physical pixels end-to-end: NEVER multiply coordinates by DPI scale.
//! - Signed `i32` origins: negative monitor coordinates (monitors left/above primary) map cleanly.
//! - Pixel-center forward/inverse transforms guarantee `<= 1px` (0px exact integer) roundtrip error
//!   across mixed DPI, portrait/rotated displays, and multi-monitor virtual desktops.
//! - High-frequency input & cursor paths read a shared immutable `Arc<DisplayGeometrySnapshot>`
//!   with zero per-input Win32 monitor enumeration.
//! - When an explicitly bound target display disappears, active geometry clears to `None`
//!   (`target_missing = true`) so input stops and requests reselection instead of silently jumping
//!   to the physical primary monitor.

use crate::display::{MonitorDescriptor, display_id_for_device};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use vela_protocol::{ControlMessage, DisplayGeometryEntryV2};

/// Signed physical-pixel rectangle (`left`, `top`, `width`, `height`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayRectPx {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl DisplayRectPx {
    pub const fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    pub const fn from_tuple(rect: (i32, i32, i32, i32)) -> Self {
        Self {
            left: rect.0,
            top: rect.1,
            width: rect.2,
            height: rect.3,
        }
    }

    pub const fn to_tuple(self) -> (i32, i32, i32, i32) {
        (self.left, self.top, self.width, self.height)
    }

    pub const fn to_array(self) -> [i32; 4] {
        [self.left, self.top, self.width, self.height]
    }

    pub const fn right(self) -> i32 {
        self.left.saturating_add(self.width)
    }

    pub const fn bottom(self) -> i32 {
        self.top.saturating_add(self.height)
    }

    pub const fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub const fn contains(self, x: i32, y: i32) -> bool {
        self.width > 0
            && self.height > 0
            && x >= self.left
            && x < self.right()
            && y >= self.top
            && y < self.bottom()
    }
}

/// Active content viewport inside the encoded frame (handles letterboxing/pillarboxing cleanly).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentViewportPx {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ContentViewportPx {
    pub const fn full(width: u16, height: u16) -> Self {
        Self {
            x: 0,
            y: 0,
            width: width as i32,
            height: height as i32,
        }
    }

    pub const fn to_array(self) -> [i32; 4] {
        [self.x, self.y, self.width, self.height]
    }
}

/// Immutable mixed-DPI physical-pixel geometry snapshot for one display target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGeometrySnapshot {
    pub epoch: u64,
    pub stable_device_id: String,
    pub device_name: String,
    pub display_id: String,
    pub desktop_epoch: u64,
    pub monitor_rect_px: DisplayRectPx,
    pub work_area_px: DisplayRectPx,
    pub virtual_desktop_rect_px: DisplayRectPx,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub dpi_percent: u32,
    pub rotation: u16,
    pub capture_rect_px: DisplayRectPx,
    pub encoded_size: (u16, u16),
    pub content_viewport: ContentViewportPx,
    pub is_primary: bool,
    pub is_virtual: bool,
}

/// Computes the union virtual desktop bounding rectangle across all active monitors.
pub fn compute_virtual_desktop_rect(monitors: &[MonitorDescriptor]) -> DisplayRectPx {
    if monitors.is_empty() {
        return DisplayRectPx::new(0, 0, 1920, 1080);
    }
    let mut min_l = i32::MAX;
    let mut min_t = i32::MAX;
    let mut max_r = i32::MIN;
    let mut max_b = i32::MIN;
    for m in monitors {
        let w = i32::from(m.width).max(1);
        let h = i32::from(m.height).max(1);
        min_l = min_l.min(m.left);
        min_t = min_t.min(m.top);
        max_r = max_r.max(m.left.saturating_add(w));
        max_b = max_b.max(m.top.saturating_add(h));
    }
    DisplayRectPx::new(
        min_l,
        min_t,
        max_r.saturating_sub(min_l).max(1),
        max_b.saturating_sub(min_t).max(1),
    )
}

/// Deterministic 64-bit FNV-1a hash for normalizing long CCD monitor device paths into compact IDs.
fn fnv1a64_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for b in s.bytes() {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(PRIME);
    }
    h
}

/// Formats a stable CCD path identity immune to volatile GDI `\\.\DISPLAY<N>` renumbering.
pub fn format_ccd_stable_device_id(
    adapter_luid_high: i32,
    adapter_luid_low: u32,
    target_id: u32,
    monitor_device_path: Option<&str>,
) -> String {
    let path_clean = monitor_device_path.map(str::trim).filter(|s| !s.is_empty());
    match path_clean {
        Some(path) => format!(
            "ccd:{:08x}:{:08x}:{}:{:016x}",
            adapter_luid_high as u32,
            adapter_luid_low,
            target_id,
            fnv1a64_str(path)
        ),
        None => format!(
            "ccd:{:08x}:{:08x}:{}",
            adapter_luid_high as u32, adapter_luid_low, target_id
        ),
    }
}

/// Fallback stable device ID when CCD path metadata is unavailable (e.g. non-Windows tests).
pub fn fallback_stable_device_id(monitor: &MonitorDescriptor) -> String {
    let dev = monitor.device_name.trim().to_ascii_lowercase();
    let adapter = monitor.adapter_string.trim().to_ascii_lowercase();
    if !dev.is_empty() {
        format!(
            "dev:{dev}:{:08x}",
            (fnv1a64_str(&adapter) & 0xFFFF_FFFF) as u32
        )
    } else {
        format!(
            "dev:primary:{:08x}",
            (fnv1a64_str(&adapter) & 0xFFFF_FFFF) as u32
        )
    }
}

/// Maps normalized `[0.0, 1.0]` coordinates into physical screen pixel coordinates inside `rect`
/// using pixel-center rounding with signed `i32` origins (never multiplying by DPI).
pub fn norm_to_screen_px_rect(x_norm: f32, y_norm: f32, rect: DisplayRectPx) -> (i32, i32) {
    let w = rect.width.max(1);
    let h = rect.height.max(1);
    let xn = if x_norm.is_finite() {
        x_norm.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let yn = if y_norm.is_finite() {
        y_norm.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rel_x = (f64::from(xn) * f64::from(w))
        .floor()
        .clamp(0.0, f64::from(w - 1)) as i32;
    let rel_y = (f64::from(yn) * f64::from(h))
        .floor()
        .clamp(0.0, f64::from(h - 1)) as i32;
    (
        rect.left.saturating_add(rel_x),
        rect.top.saturating_add(rel_y),
    )
}

/// Converts physical screen pixel coordinates `(sx, sy)` into pixel-center normalized `[0.0, 1.0]`
/// coordinates inside `rect`. Exact inverse of [`norm_to_screen_px_rect`] (`0px` integer roundtrip).
pub fn screen_px_to_norm_rect(sx: i32, sy: i32, rect: DisplayRectPx) -> (f32, f32) {
    let w = rect.width.max(1);
    let h = rect.height.max(1);
    let rel_x = sx.saturating_sub(rect.left).clamp(0, w - 1);
    let rel_y = sy.saturating_sub(rect.top).clamp(0, h - 1);
    let xn = ((f64::from(rel_x) + 0.5) / f64::from(w)).clamp(0.0, 1.0) as f32;
    let yn = ((f64::from(rel_y) + 0.5) / f64::from(h)).clamp(0.0, 1.0) as f32;
    (xn, yn)
}

#[inline]
fn rel_px_to_virtual_65535(rel_px: i64, span: i32) -> i32 {
    let span_i64 = i64::from(span.max(1));
    if span_i64 <= 1 {
        return 0;
    }
    let denom = span_i64 - 1;
    let clamped = rel_px.clamp(0, denom);
    // Exact integer ceiling `ceil(clamped * 65535 / (span - 1))`: guarantees 0px exact integer
    // reconstruction across every pixel `0..span` (`span <= 65536`) under BOTH Windows kernel
    // inverse formulas `floor(v * span / 65536)` and `floor(v * (span - 1) / 65535)`, preventing
    // 1px left/top void-space undercut at multi-monitor boundaries (e.g. x=3840 on vw=5040).
    ((clamped * 65_535 + (denom - 1)) / denom).clamp(0, 65_535) as i32
}

/// Maps a physical desktop pixel `(abs_x, abs_y)` into Win32 `MOUSEEVENTF_ABSOLUTE |
/// MOUSEEVENTF_VIRTUALDESK` `[0..=65535]` coordinates using ceiling-safe integer quantization.
pub fn screen_px_to_virtual_desktop_rect(
    abs_x: i32,
    abs_y: i32,
    virtual_desktop: DisplayRectPx,
) -> (i32, i32) {
    let vw = virtual_desktop.width.max(1);
    let vh = virtual_desktop.height.max(1);
    let clamped_x = abs_x.clamp(
        virtual_desktop.left,
        virtual_desktop.left.saturating_add(vw - 1),
    );
    let clamped_y = abs_y.clamp(
        virtual_desktop.top,
        virtual_desktop.top.saturating_add(vh - 1),
    );
    let rel_x = i64::from(clamped_x) - i64::from(virtual_desktop.left);
    let rel_y = i64::from(clamped_y) - i64::from(virtual_desktop.top);
    (
        rel_px_to_virtual_65535(rel_x, vw),
        rel_px_to_virtual_65535(rel_y, vh),
    )
}

/// Inverse of Win32 `MOUSEEVENTF_VIRTUALDESK` mapping (`[0..=65535] -> physical screen px`),
/// matching Windows kernel `(v * span) / 65536` desktop coordinate reconstruction.
pub fn virtual_desktop_to_screen_px_rect(
    vx: i32,
    vy: i32,
    virtual_desktop: DisplayRectPx,
) -> (i32, i32) {
    let vw = i64::from(virtual_desktop.width.max(1));
    let vh = i64::from(virtual_desktop.height.max(1));
    let cx = i64::from(vx.clamp(0, 65535));
    let cy = i64::from(vy.clamp(0, 65535));
    let abs_x = virtual_desktop
        .left
        .saturating_add(((cx * vw) / 65536) as i32);
    let abs_y = virtual_desktop
        .top
        .saturating_add(((cy * vh) / 65536) as i32);
    (abs_x, abs_y)
}

/// Alternate Windows kernel `(v * (span - 1)) / 65535` desktop coordinate reconstruction, exposed
/// so unit tests verify 0px undercut across both kernel formulas.
pub fn virtual_desktop_to_screen_px_span_minus_one_rect(
    vx: i32,
    vy: i32,
    virtual_desktop: DisplayRectPx,
) -> (i32, i32) {
    let vw = i64::from(virtual_desktop.width.max(1));
    let vh = i64::from(virtual_desktop.height.max(1));
    let cx = i64::from(vx.clamp(0, 65535));
    let cy = i64::from(vy.clamp(0, 65535));
    let rx = if vw <= 1 { 0 } else { (cx * (vw - 1)) / 65_535 };
    let ry = if vh <= 1 { 0 } else { (cy * (vh - 1)) / 65_535 };
    (
        virtual_desktop.left.saturating_add(rx as i32),
        virtual_desktop.top.saturating_add(ry as i32),
    )
}

impl DisplayGeometrySnapshot {
    /// Builds a snapshot from a [`MonitorDescriptor`] and optional CCD/capture metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn from_monitor(
        epoch: u64,
        desktop_epoch: u64,
        monitor: &MonitorDescriptor,
        display_id: String,
        virtual_desktop_rect_px: DisplayRectPx,
        stable_device_id: Option<String>,
        work_area_px: Option<DisplayRectPx>,
        dpi_xy_percent: Option<(u32, u32, u32)>,
        rotation: u16,
        encoded_size: Option<(u16, u16)>,
    ) -> Self {
        let monitor_rect_px = DisplayRectPx::new(
            monitor.left,
            monitor.top,
            i32::from(monitor.width).max(1),
            i32::from(monitor.height).max(1),
        );
        let work_area_px = work_area_px
            .filter(|r| r.is_valid())
            .unwrap_or(monitor_rect_px);
        let (dpi_x, dpi_y, dpi_percent) = dpi_xy_percent.unwrap_or_else(|| {
            let pct = u32::from(monitor.scale.clamp(1, 3)) * 100;
            let dpi = (pct * 96) / 100;
            (dpi, dpi, pct)
        });
        let enc = encoded_size
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((monitor.width.max(1), monitor.height.max(1)));
        let content_viewport = ContentViewportPx::full(enc.0, enc.1);
        let stable_device_id = stable_device_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_stable_device_id(monitor));

        Self {
            epoch,
            stable_device_id,
            device_name: monitor.device_name.clone(),
            display_id,
            desktop_epoch,
            monitor_rect_px,
            work_area_px,
            virtual_desktop_rect_px,
            dpi_x,
            dpi_y,
            dpi_percent,
            rotation,
            capture_rect_px: monitor_rect_px,
            encoded_size: enc,
            content_viewport,
            is_primary: monitor.is_primary,
            is_virtual: monitor.is_virtual,
        }
    }

    /// Maps normalized client coordinates `[0.0, 1.0]` (in encoded frame space) into physical
    /// Windows desktop pixel coordinates, accounting for `content_viewport` and `capture_rect_px`.
    pub fn norm_to_screen_px(&self, x_norm: f32, y_norm: f32) -> (i32, i32) {
        let (u, v) = self.encoded_norm_to_content_norm(x_norm, y_norm);
        norm_to_screen_px_rect(u, v, self.capture_rect_px)
    }

    /// Maps physical Windows desktop pixel coordinates into normalized `[0.0, 1.0]` encoded-frame
    /// coordinates, returning `None` if `(sx, sy)` lies outside `capture_rect_px`.
    pub fn screen_px_to_norm(&self, sx: i32, sy: i32) -> Option<(f32, f32)> {
        if !self.capture_rect_px.contains(sx, sy) {
            return None;
        }
        Some(self.screen_px_to_norm_clamped(sx, sy))
    }

    /// Maps physical Windows desktop pixel coordinates into clamped normalized `[0.0, 1.0]`
    /// encoded-frame coordinates.
    pub fn screen_px_to_norm_clamped(&self, sx: i32, sy: i32) -> (f32, f32) {
        let (u, v) = screen_px_to_norm_rect(sx, sy, self.capture_rect_px);
        self.content_norm_to_encoded_norm(u, v)
    }

    /// Maps normalized client coordinates directly into Win32 `MOUSEEVENTF_VIRTUALDESK` `[0..=65535]`.
    pub fn norm_to_virtual_desktop(&self, x_norm: f32, y_norm: f32) -> (i32, i32) {
        let (sx, sy) = self.norm_to_screen_px(x_norm, y_norm);
        screen_px_to_virtual_desktop_rect(sx, sy, self.virtual_desktop_rect_px)
    }

    /// Maps a physical screen pixel into Win32 `MOUSEEVENTF_VIRTUALDESK` `[0..=65535]`.
    pub fn screen_px_to_virtual_desktop(&self, sx: i32, sy: i32) -> (i32, i32) {
        screen_px_to_virtual_desktop_rect(sx, sy, self.virtual_desktop_rect_px)
    }

    fn encoded_norm_to_content_norm(&self, x_norm: f32, y_norm: f32) -> (f32, f32) {
        let enc_w = f64::from(self.encoded_size.0.max(1));
        let enc_h = f64::from(self.encoded_size.1.max(1));
        let vp_w = f64::from(self.content_viewport.width.max(1));
        let vp_h = f64::from(self.content_viewport.height.max(1));
        let xn = if x_norm.is_finite() {
            f64::from(x_norm.clamp(0.0, 1.0))
        } else {
            0.0
        };
        let yn = if y_norm.is_finite() {
            f64::from(y_norm.clamp(0.0, 1.0))
        } else {
            0.0
        };
        let fx = xn * enc_w;
        let fy = yn * enc_h;
        let u = ((fx - f64::from(self.content_viewport.x)) / vp_w).clamp(0.0, 1.0) as f32;
        let v = ((fy - f64::from(self.content_viewport.y)) / vp_h).clamp(0.0, 1.0) as f32;
        (u, v)
    }

    fn content_norm_to_encoded_norm(&self, u: f32, v: f32) -> (f32, f32) {
        let enc_w = f64::from(self.encoded_size.0.max(1));
        let enc_h = f64::from(self.encoded_size.1.max(1));
        let vp_w = f64::from(self.content_viewport.width.max(1));
        let vp_h = f64::from(self.content_viewport.height.max(1));
        let fx = f64::from(self.content_viewport.x) + f64::from(u.clamp(0.0, 1.0)) * vp_w;
        let fy = f64::from(self.content_viewport.y) + f64::from(v.clamp(0.0, 1.0)) * vp_h;
        (
            (fx / enc_w).clamp(0.0, 1.0) as f32,
            (fy / enc_h).clamp(0.0, 1.0) as f32,
        )
    }

    pub fn to_wire_entry(&self) -> DisplayGeometryEntryV2 {
        DisplayGeometryEntryV2 {
            epoch: self.epoch,
            stable_device_id: self.stable_device_id.clone(),
            display_id: self.display_id.clone(),
            desktop_epoch: self.desktop_epoch,
            monitor_rect_px: self.monitor_rect_px.to_array(),
            work_area_px: self.work_area_px.to_array(),
            virtual_desktop_rect_px: self.virtual_desktop_rect_px.to_array(),
            dpi_x: self.dpi_x,
            dpi_y: self.dpi_y,
            dpi_percent: self.dpi_percent,
            rotation: self.rotation,
            capture_rect_px: self.capture_rect_px.to_array(),
            encoded_width: self.encoded_size.0,
            encoded_height: self.encoded_size.1,
            content_viewport_px: self.content_viewport.to_array(),
            is_primary: self.is_primary,
            is_virtual: self.is_virtual,
        }
    }
}

/// Optional per-device CCD/Win32 metadata merged into [`DisplayGeometrySnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CcdDisplayMeta {
    pub stable_device_id: String,
    pub work_area_px: Option<DisplayRectPx>,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub dpi_percent: u32,
    pub rotation: u16,
}

/// Outcome of refreshing [`SharedDisplayGeometry`] against live OS display topology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeometryRefreshOutcome {
    /// Active target resolved cleanly to a live snapshot.
    Active(Arc<DisplayGeometrySnapshot>),
    /// Explicitly bound target display disappeared from live topology — input MUST stop and
    /// request target reselection (NEVER silently switch to the physical primary display).
    TargetMissing {
        expected_stable_id: Option<String>,
        expected_device_name: Option<String>,
    },
    /// No display target has been bound yet and no active displays are available.
    Empty,
}

#[derive(Default)]
struct SharedGeometryInner {
    active: Option<Arc<DisplayGeometrySnapshot>>,
    all: Vec<Arc<DisplayGeometrySnapshot>>,
    bound_stable_device_id: Option<String>,
    bound_device_name: Option<String>,
    explicit_binding: bool,
    target_missing: bool,
}

/// Shared read-only display geometry cache read by high-frequency input & cursor paths without
/// calling Win32 display enumeration APIs.
pub struct SharedDisplayGeometry {
    epoch: AtomicU64,
    inner: RwLock<SharedGeometryInner>,
}

impl Default for SharedDisplayGeometry {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedDisplayGeometry {
    pub fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            inner: RwLock::new(SharedGeometryInner::default()),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Lock-light read of the currently active immutable geometry snapshot.
    /// Returns `None` if an explicitly bound display disappeared (`target_missing == true`).
    pub fn load_active(&self) -> Option<Arc<DisplayGeometrySnapshot>> {
        self.inner.read().ok().and_then(|g| g.active.clone())
    }

    pub fn is_target_missing(&self) -> bool {
        self.inner.read().map(|g| g.target_missing).unwrap_or(false)
    }

    pub fn clear_binding(&self) {
        if let Ok(mut g) = self.inner.write() {
            g.active = None;
            g.bound_stable_device_id = None;
            g.bound_device_name = None;
            g.explicit_binding = false;
            g.target_missing = false;
        }
    }

    /// Binds to a specific display (identified by `stable_device_id` and/or `device_name`) and
    /// publishes a fresh immutable snapshot list.
    pub fn bind_and_refresh(
        &self,
        snapshots: Vec<DisplayGeometrySnapshot>,
        target_stable_id: Option<&str>,
        target_device_name: Option<&str>,
    ) -> GeometryRefreshOutcome {
        let next_epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let arcs: Vec<Arc<DisplayGeometrySnapshot>> = snapshots
            .into_iter()
            .map(|mut s| {
                s.epoch = next_epoch;
                Arc::new(s)
            })
            .collect();

        let explicit = target_stable_id.is_some_and(|s| !s.trim().is_empty())
            || target_device_name.is_some_and(|s| !s.trim().is_empty());

        let matched = Self::find_matching(&arcs, target_stable_id, target_device_name);

        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.all = arcs;
        g.explicit_binding = explicit;

        if let Some(found) = matched {
            g.bound_stable_device_id = Some(found.stable_device_id.clone());
            g.bound_device_name = Some(found.device_name.clone());
            g.active = Some(Arc::clone(&found));
            g.target_missing = false;
            GeometryRefreshOutcome::Active(found)
        } else if explicit {
            // Explicitly bound display vanished -> STOP input & request reselection!
            g.bound_stable_device_id = target_stable_id.map(str::to_string);
            g.bound_device_name = target_device_name.map(str::to_string);
            g.active = None;
            g.target_missing = true;
            GeometryRefreshOutcome::TargetMissing {
                expected_stable_id: g.bound_stable_device_id.clone(),
                expected_device_name: g.bound_device_name.clone(),
            }
        } else if let Some(first) = g
            .all
            .iter()
            .find(|s| s.is_primary)
            .or_else(|| g.all.first())
            .cloned()
        {
            g.bound_stable_device_id = Some(first.stable_device_id.clone());
            g.bound_device_name = Some(first.device_name.clone());
            g.active = Some(Arc::clone(&first));
            g.target_missing = false;
            GeometryRefreshOutcome::Active(first)
        } else {
            g.active = None;
            g.target_missing = false;
            GeometryRefreshOutcome::Empty
        }
    }

    /// Reconciles live topology against the existing binding (prefers `stable_device_id` over
    /// volatile `device_name`). Never silently switches to primary if an explicitly bound display
    /// disappeared.
    pub fn refresh_topology(
        &self,
        snapshots: Vec<DisplayGeometrySnapshot>,
    ) -> GeometryRefreshOutcome {
        let (explicit, stable_id, dev_name) = {
            let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
            (
                g.explicit_binding,
                g.bound_stable_device_id.clone(),
                g.bound_device_name.clone(),
            )
        };
        if explicit {
            self.bind_and_refresh(snapshots, stable_id.as_deref(), dev_name.as_deref())
        } else {
            self.bind_and_refresh(snapshots, None, None)
        }
    }

    /// Builds `ControlMessage::DisplayGeometryV2` (`62`) for negotiated peers.
    pub fn to_wire_message(&self) -> ControlMessage {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        ControlMessage::DisplayGeometryV2 {
            displays: g.all.iter().map(|s| s.to_wire_entry()).collect(),
            active_stable_device_id: g.active.as_ref().map(|a| a.stable_device_id.clone()),
            target_reselect_required: g.target_missing,
        }
    }

    fn find_matching(
        all: &[Arc<DisplayGeometrySnapshot>],
        stable_id: Option<&str>,
        device_name: Option<&str>,
    ) -> Option<Arc<DisplayGeometrySnapshot>> {
        if let Some(sid) = stable_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(found) = all.iter().find(|s| s.stable_device_id == sid)
        {
            return Some(Arc::clone(found));
        }
        if let Some(dev) = device_name.map(str::trim).filter(|s| !s.is_empty())
            && let Some(found) = all.iter().find(|s| s.device_name.eq_ignore_ascii_case(dev))
        {
            return Some(Arc::clone(found));
        }
        None
    }
}

/// Builds immutable [`DisplayGeometrySnapshot`] entries for all active `monitors`, enriching them
/// with live CCD path IDs, per-monitor DPI, rotation, and work areas on Windows.
pub fn build_display_geometry_snapshots(
    monitors: &[MonitorDescriptor],
    desktop_epoch: u64,
    encoded_override: Option<(&str, u16, u16)>,
) -> Vec<DisplayGeometrySnapshot> {
    #[cfg(windows)]
    let meta_map = windows_impl::collect_ccd_display_meta_win32();
    #[cfg(not(windows))]
    let meta_map: std::collections::HashMap<String, CcdDisplayMeta> =
        std::collections::HashMap::new();

    #[cfg(windows)]
    let vdesk = windows_impl::query_virtual_desktop_rect_win32()
        .unwrap_or_else(|| compute_virtual_desktop_rect(monitors));
    #[cfg(not(windows))]
    let vdesk = compute_virtual_desktop_rect(monitors);

    monitors
        .iter()
        .map(|m| {
            let key = m.device_name.trim().to_ascii_lowercase();
            let meta = meta_map.get(&key);
            let display_id = display_id_for_device(monitors, Some(&m.device_name));
            let enc_override = encoded_override
                .and_then(|(dev, w, h)| m.device_name.eq_ignore_ascii_case(dev).then_some((w, h)));
            DisplayGeometrySnapshot::from_monitor(
                0,
                desktop_epoch,
                m,
                display_id,
                vdesk,
                meta.map(|c| c.stable_device_id.clone()),
                meta.and_then(|c| c.work_area_px),
                meta.map(|c| (c.dpi_x, c.dpi_y, c.dpi_percent)),
                meta.map(|c| c.rotation).unwrap_or(0),
                enc_override,
            )
        })
        .collect()
}

/// Queries the stable CCD path identity for `device_name` (if active on Windows).
pub fn stable_device_id_for_device(device_name: &str) -> Option<String> {
    let needle = device_name.trim();
    if needle.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        let meta = windows_impl::collect_ccd_display_meta_win32();
        meta.get(&needle.to_ascii_lowercase())
            .map(|m| m.stable_device_id.clone())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{CcdDisplayMeta, DisplayRectPx, format_ccd_stable_device_id};
    use std::collections::HashMap;
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_ROTATION_IDENTITY, DISPLAYCONFIG_ROTATION_ROTATE90,
        DISPLAYCONFIG_ROTATION_ROTATE180, DISPLAYCONFIG_ROTATION_ROTATE270,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    use windows_core::BOOL;

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    pub fn query_virtual_desktop_rect_win32() -> Option<DisplayRectPx> {
        let (l, t, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if w > 0 && h > 0 {
            Some(DisplayRectPx::new(l, t, w, h))
        } else {
            None
        }
    }

    fn collect_monitor_work_and_dpi() -> HashMap<String, (DisplayRectPx, u32, u32)> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let map =
                unsafe { &mut *(lparam.0 as *mut HashMap<String, (DisplayRectPx, u32, u32)>) };
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() }
            {
                let dev = utf16_z_to_string(&info.szDevice);
                if !dev.is_empty() {
                    let w = info.monitorInfo.rcWork;
                    let work = DisplayRectPx::new(
                        w.left,
                        w.top,
                        (w.right - w.left).max(1),
                        (w.bottom - w.top).max(1),
                    );
                    let mut dpi_x: u32 = 96;
                    let mut dpi_y: u32 = 96;
                    let _ = unsafe {
                        GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
                    };
                    map.insert(
                        dev.to_ascii_lowercase(),
                        (work, dpi_x.max(48), dpi_y.max(48)),
                    );
                }
            }
            BOOL(1)
        }

        let mut map = HashMap::new();
        let ptr = (&raw mut map) as isize;
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(ptr)) };
        map
    }

    pub fn collect_ccd_display_meta_win32() -> HashMap<String, CcdDisplayMeta> {
        let mut out = HashMap::new();
        let work_dpi = collect_monitor_work_and_dpi();

        let mut num_paths: u32 = 0;
        let mut num_modes: u32 = 0;
        if unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
        } == ERROR_SUCCESS
            && num_paths > 0
        {
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
            if unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut num_paths,
                    paths.as_mut_ptr(),
                    &mut num_modes,
                    modes.as_mut_ptr(),
                    None,
                )
            } == ERROR_SUCCESS
            {
                paths.truncate(num_paths as usize);
                for path in &paths {
                    let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                            size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                            adapterId: path.sourceInfo.adapterId,
                            id: path.sourceInfo.id,
                        },
                        ..Default::default()
                    };
                    if unsafe {
                        DisplayConfigGetDeviceInfo(
                            (&raw mut src_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                        )
                    } != ERROR_SUCCESS.0 as i32
                    {
                        continue;
                    }
                    let gdi = utf16_z_to_string(&src_name.viewGdiDeviceName);
                    if gdi.trim().is_empty() {
                        continue;
                    }
                    let key = gdi.trim().to_ascii_lowercase();

                    let mut tgt_name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                            adapterId: path.targetInfo.adapterId,
                            id: path.targetInfo.id,
                        },
                        ..Default::default()
                    };
                    let mon_path = if unsafe {
                        DisplayConfigGetDeviceInfo(
                            (&raw mut tgt_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                        )
                    } == ERROR_SUCCESS.0 as i32
                    {
                        let p = utf16_z_to_string(&tgt_name.monitorDevicePath);
                        (!p.trim().is_empty()).then_some(p)
                    } else {
                        None
                    };

                    let stable_id = format_ccd_stable_device_id(
                        path.targetInfo.adapterId.HighPart,
                        path.targetInfo.adapterId.LowPart,
                        path.targetInfo.id,
                        mon_path.as_deref(),
                    );
                    let rotation = match path.targetInfo.rotation {
                        DISPLAYCONFIG_ROTATION_IDENTITY => 0,
                        DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
                        DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
                        DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
                        _ => 0,
                    };
                    let (work, dpi_x, dpi_y) = work_dpi
                        .get(&key)
                        .copied()
                        .map(|(w, dx, dy)| (Some(w), dx, dy))
                        .unwrap_or((None, 96, 96));
                    let dpi_percent = crate::display::vdd::query_monitor_dpi_percent(&gdi)
                        .unwrap_or_else(|| ((dpi_x * 100) + 48) / 96);

                    out.insert(
                        key,
                        CcdDisplayMeta {
                            stable_device_id: stable_id,
                            work_area_px: work,
                            dpi_x,
                            dpi_y,
                            dpi_percent,
                            rotation,
                        },
                    );
                }
            }
        }

        // Fill any active GDI monitors missed by CCD query with work-area/DPI metadata.
        for (key, (work, dpi_x, dpi_y)) in work_dpi {
            out.entry(key.clone()).or_insert_with(|| CcdDisplayMeta {
                stable_device_id: format!("gdi:{key}"),
                work_area_px: Some(work),
                dpi_x,
                dpi_y,
                dpi_percent: ((dpi_x * 100) + 48) / 96,
                rotation: 0,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_mixed_dpi_layout() -> (
        DisplayGeometrySnapshot,
        DisplayGeometrySnapshot,
        DisplayGeometrySnapshot,
    ) {
        // Left portrait monitor at negative origin (-1440, -300), 1440x2560 @ 150% DPI, rotated 90deg.
        let left_portrait = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "Dell Portrait".into(),
            is_primary: false,
            is_virtual: false,
            left: -1440,
            top: -300,
            width: 1440,
            height: 2560,
            scale: 2,
            refresh_hz: 60,
        };
        // Primary 4K monitor at (0, 0), 3840x2160 @ 200% DPI.
        let primary_4k = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "Primary 4K".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 3840,
            height: 2160,
            scale: 2,
            refresh_hz: 144,
        };
        // Right virtual display at (3840, 200), 1260x2800 @ 175% DPI, portrait.
        let right_vdd = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 200,
            width: 1260,
            height: 2800,
            scale: 2,
            refresh_hz: 120,
        };
        let monitors = [left_portrait.clone(), primary_4k.clone(), right_vdd.clone()];
        let vdesk = compute_virtual_desktop_rect(&monitors);
        assert_eq!(vdesk, DisplayRectPx::new(-1440, -300, 6540, 3300));

        let s_left = DisplayGeometrySnapshot::from_monitor(
            1,
            1,
            &left_portrait,
            r"physical:\\.\DISPLAY2".into(),
            vdesk,
            Some(format_ccd_stable_device_id(
                0,
                0x1001,
                2,
                Some(r"\\?\DISPLAY#DEL0001"),
            )),
            Some(DisplayRectPx::new(-1440, -300, 1440, 2520)),
            Some((144, 144, 150)),
            90,
            None,
        );
        let s_primary = DisplayGeometrySnapshot::from_monitor(
            1,
            1,
            &primary_4k,
            "primary".into(),
            vdesk,
            Some(format_ccd_stable_device_id(
                0,
                0x1001,
                1,
                Some(r"\\?\DISPLAY#PRI0001"),
            )),
            Some(DisplayRectPx::new(0, 0, 3840, 2100)),
            Some((192, 192, 200)),
            0,
            None,
        );
        let s_vdd = DisplayGeometrySnapshot::from_monitor(
            1,
            1,
            &right_vdd,
            "virtual".into(),
            vdesk,
            Some(format_ccd_stable_device_id(
                0,
                0x2002,
                7,
                Some(r"\\?\DISPLAY#VDD0001"),
            )),
            Some(DisplayRectPx::new(3840, 200, 1260, 2760)),
            Some((168, 168, 175)),
            270,
            None,
        );
        (s_left, s_primary, s_vdd)
    }

    #[test]
    fn mixed_dpi_negative_origin_and_portrait_roundtrip_within_1px() {
        let (left_portrait, primary_4k, right_vdd) = make_mixed_dpi_layout();

        for snap in [&left_portrait, &primary_4k, &right_vdd] {
            let r = snap.monitor_rect_px;
            // Sample corners, edges, midpoints, and dense interior points across every display.
            let xs = [
                r.left,
                r.left + 1,
                r.left + r.width / 4,
                r.left + r.width / 2,
                r.left + (r.width * 3) / 4,
                r.right() - 2,
                r.right() - 1,
            ];
            let ys = [
                r.top,
                r.top + 1,
                r.top + r.height / 4,
                r.top + r.height / 2,
                r.top + (r.height * 3) / 4,
                r.bottom() - 2,
                r.bottom() - 1,
            ];
            for &sx in &xs {
                for &sy in &ys {
                    let (xn, yn) = snap.screen_px_to_norm(sx, sy).expect("in-bounds pixel");
                    let (rx, ry) = snap.norm_to_screen_px(xn, yn);
                    assert!(
                        (rx - sx).abs() <= 1 && (ry - sy).abs() <= 1,
                        "screen<->norm drift >1px on {}: ({sx},{sy}) -> ({xn},{yn}) -> ({rx},{ry})",
                        snap.display_id
                    );
                    assert_eq!((rx, ry), (sx, sy), "exact 0px integer center roundtrip");

                    // Also verify MOUSEEVENTF_VIRTUALDESK [0..=65535] roundtrip <= 1px!
                    let (vx, vy) = snap.norm_to_virtual_desktop(xn, yn);
                    let (vx_back, vy_back) =
                        virtual_desktop_to_screen_px_rect(vx, vy, snap.virtual_desktop_rect_px);
                    assert!(
                        (vx_back - sx).abs() <= 1 && (vy_back - sy).abs() <= 1,
                        "virtual desktop roundtrip drift >1px on {}: ({sx},{sy}) -> vdesk({vx},{vy}) -> ({vx_back},{vy_back})",
                        snap.display_id
                    );
                }
            }
            // Out-of-bounds pixels return None (never leak onto neighboring display).
            assert!(snap.screen_px_to_norm(r.left - 1, r.top).is_none());
            assert!(snap.screen_px_to_norm(r.right(), r.top).is_none());
        }
    }

    #[test]
    fn shared_geometry_tracks_ccd_stable_id_across_gdi_renumbering_and_halts_on_missing_target() {
        let (left_portrait, primary_4k, right_vdd) = make_mixed_dpi_layout();
        let store = SharedDisplayGeometry::new();

        // Bind explicitly to left_portrait by its CCD stable ID + GDI name.
        let r1 = store.bind_and_refresh(
            vec![left_portrait.clone(), primary_4k.clone(), right_vdd.clone()],
            Some(&left_portrait.stable_device_id),
            Some(&left_portrait.device_name),
        );
        assert!(matches!(r1, GeometryRefreshOutcome::Active(_)));
        assert_eq!(
            store.load_active().unwrap().stable_device_id,
            left_portrait.stable_device_id
        );

        // Windows renumbers \\.\DISPLAY2 -> \\.\DISPLAY5 while keeping the same CCD stable_device_id!
        let mut renumbered = left_portrait.clone();
        renumbered.device_name = r"\\.\DISPLAY5".into();
        let r2 = store.refresh_topology(vec![primary_4k.clone(), renumbered.clone()]);
        match r2 {
            GeometryRefreshOutcome::Active(s) => {
                assert_eq!(s.stable_device_id, left_portrait.stable_device_id);
                assert_eq!(s.device_name, r"\\.\DISPLAY5");
            }
            other => panic!("expected CCD rebind across GDI renumbering, got {other:?}"),
        }

        // Now unplug left_portrait completely: MUST clear active geometry and request reselection
        // rather than silently switching input to primary_4k!
        let r3 = store.refresh_topology(vec![primary_4k.clone()]);
        assert!(matches!(r3, GeometryRefreshOutcome::TargetMissing { .. }));
        assert!(store.is_target_missing());
        assert!(
            store.load_active().is_none(),
            "disappeared target monitor MUST stop input instead of falling back to physical primary"
        );
    }

    #[test]
    fn diagonal_corner_layout_5040x4760_has_zero_undercut_across_every_single_pixel() {
        // Diagonal corner topology: Primary (0, 0) 3840x2160 + Portrait VDD (3840, 2160) 1200x2600
        // -> union virtual desktop = (0, 0, 5040, 4760).
        let vdesk = DisplayRectPx::new(0, 0, 5040, 4760);

        // Explicitly check all 4 VDD corners never reconstruct into void space (3839 or 2159).
        for &(cx, cy) in &[(3840, 2160), (3840, 4759), (5039, 2160), (5039, 4759)] {
            let (vx, vy) = screen_px_to_virtual_desktop_rect(cx, cy, vdesk);
            assert_eq!(
                virtual_desktop_to_screen_px_rect(vx, vy, vdesk),
                (cx, cy),
                "65536 kernel reconstruction undercut at corner ({cx}, {cy}) -> ({vx}, {vy})"
            );
            assert_eq!(
                virtual_desktop_to_screen_px_span_minus_one_rect(vx, vy, vdesk),
                (cx, cy),
                "65535 (span-1) kernel reconstruction undercut at corner ({cx}, {cy}) -> ({vx}, {vy})"
            );
        }

        // Exhaustively verify EVERY SINGLE X pixel 0..5040 and EVERY SINGLE Y pixel 0..4760!
        for x in 0..5040 {
            let (vx, _) = screen_px_to_virtual_desktop_rect(x, 2160, vdesk);
            let (rx_65536, _) = virtual_desktop_to_screen_px_rect(vx, 0, vdesk);
            let (rx_65535, _) = virtual_desktop_to_screen_px_span_minus_one_rect(vx, 0, vdesk);
            assert_eq!(
                rx_65536, x,
                "x={x} vx={vx} reconstructed {rx_65536} (/65536)"
            );
            assert_eq!(
                rx_65535, x,
                "x={x} vx={vx} reconstructed {rx_65535} (/65535)"
            );
        }
        for y in 0..4760 {
            let (_, vy) = screen_px_to_virtual_desktop_rect(3840, y, vdesk);
            let (_, ry_65536) = virtual_desktop_to_screen_px_rect(0, vy, vdesk);
            let (_, ry_65535) = virtual_desktop_to_screen_px_span_minus_one_rect(0, vy, vdesk);
            assert_eq!(
                ry_65536, y,
                "y={y} vy={vy} reconstructed {ry_65536} (/65536)"
            );
            assert_eq!(
                ry_65535, y,
                "y={y} vy={vy} reconstructed {ry_65535} (/65535)"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn win32_live_monitor_boundary_pixels_roundtrip_without_undercut() {
        let monitors = crate::display::enumerate_monitors();
        let vdesk = super::windows_impl::query_virtual_desktop_rect_win32()
            .unwrap_or_else(|| compute_virtual_desktop_rect(&monitors));
        for m in &monitors {
            let left = m.left;
            let top = m.top;
            let right = m.left.saturating_add(i32::from(m.width).max(1) - 1);
            let bottom = m.top.saturating_add(i32::from(m.height).max(1) - 1);
            for &(cx, cy) in &[
                (left, top),
                (left, bottom),
                (right, top),
                (right, bottom),
                (
                    left.saturating_add(i32::from(m.width) / 2),
                    top.saturating_add(i32::from(m.height) / 2),
                ),
            ] {
                let (vx, vy) = screen_px_to_virtual_desktop_rect(cx, cy, vdesk);
                assert_eq!(virtual_desktop_to_screen_px_rect(vx, vy, vdesk), (cx, cy));
                assert_eq!(
                    virtual_desktop_to_screen_px_span_minus_one_rect(vx, vy, vdesk),
                    (cx, cy)
                );
            }
        }
    }
}
