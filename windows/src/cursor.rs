//! 120Hz binary cursor separation tracker (`UniStreamKind::CursorUpdate = 0x06`) with
//! deterministic FNV-1a shape deduplication and a zero-dependency RGBA PNG encoder.
//!
//! Runs ONLY while a connected client advertises `supports_client_cursor == true` and emits
//! 0% idle network traffic when neither cursor position nor shape has changed.

use crate::display::{
    DisplayGeometrySnapshot, DisplayRectPx, SharedDisplayGeometry, screen_px_to_norm_rect,
};
use crate::lock_screen::DesktopCoordinator;
use crate::png_util;
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vela_protocol::CursorUpdateHeader;

/// Maximum cursor bitmap edge length sent over the wire (matches macOS & Android LRU cache).
pub const MAX_CURSOR_DIMENSION: u32 = 64;
/// Active cursor polling interval (~120Hz, matching macOS `CursorOverlayTracker`).
pub const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(8);
/// Idle cursor polling interval (10Hz) after the cursor remains stationary past
/// [`IDLE_BACKOFF_THRESHOLD_TICKS`].
pub const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Number of consecutive stationary ~8ms ticks (~250ms) before backing off to [`IDLE_POLL_INTERVAL`].
pub const IDLE_BACKOFF_THRESHOLD_TICKS: u32 = 30;
/// Bounded LRU cache capacity for encoded cursor PNG shapes keyed by Win32 `HCURSOR` handle.
pub const CURSOR_SHAPE_CACHE_CAPACITY: usize = 16;
/// Grace period while Win32 CSRSS asynchronously commits `SendInput` pointer updates.
pub const SYNTHETIC_ECHO_GRACE: Duration = Duration::from_millis(40);
/// Idle ticks (~25ms at 8ms polling) after motion stops before emitting 1 reliable `0x06` anchor.
pub const RELIABLE_SETTLE_IDLE_TICKS: u32 = 3;
/// Minimum elapsed idle time since the last pointer motion before emitting the `0x06` settle anchor.
pub const RELIABLE_SETTLE_DELAY: Duration = Duration::from_millis(25);

/// Selects active (~120Hz) vs idle (10Hz) cursor polling cadence based on consecutive stationary ticks.
#[inline]
pub fn select_cursor_poll_interval(consecutive_idle_ticks: u32) -> Duration {
    if consecutive_idle_ticks >= IDLE_BACKOFF_THRESHOLD_TICKS {
        IDLE_POLL_INTERVAL
    } else {
        ACTIVE_POLL_INTERVAL
    }
}

/// Process-wide mirror of the most recently polled OS hidden-cursor state (`CURSOR_SHOWING == 0`)
/// updated by [`CursorTrackerController`] on every `GetCursorInfo()` tick, used as a fallback
/// when an input worker has not been wired with an explicit [`CursorTrackerController::os_cursor_hidden_flag`].
static LAST_OS_CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Returns the most recently observed OS cursor-hidden state (`CURSOR_SHOWING == 0`).
pub fn last_observed_os_cursor_hidden() -> bool {
    LAST_OS_CURSOR_HIDDEN.load(Ordering::Relaxed)
}

/// Computes the next fixed-cadence poll deadline independent of immediate `pending_notify`
/// wakeups so `>=125Hz` input bursts can never starve `GetCursorInfo()`.
#[inline]
pub fn advance_poll_deadline(now: Instant, prev_deadline: Instant, interval: Duration) -> Instant {
    let next = prev_deadline + interval;
    if next <= now { now + interval } else { next }
}

/// Deterministic 64-bit FNV-1a hash matching macOS `CursorOverlayTracker.fnv1a64`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Downscales an RGBA8 cursor bitmap when larger than `max_dim`, scaling the hotspot proportionally.
pub fn scale_rgba_cursor(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    hot_x: u32,
    hot_y: u32,
    max_dim: u32,
) -> Option<(Vec<u8>, u16, u16, u16, u16)> {
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if src_w == 0 || src_h == 0 || max_dim == 0 || rgba.len() < expected {
        return None;
    }
    let largest = src_w.max(src_h);
    if largest <= max_dim {
        let out_w = src_w as u16;
        let out_h = src_h as u16;
        let hx = hot_x.min(src_w.saturating_sub(1)) as u16;
        let hy = hot_y.min(src_h.saturating_sub(1)) as u16;
        return Some((rgba[..expected].to_vec(), out_w, out_h, hx, hy));
    }

    let scale = f64::from(max_dim) / f64::from(largest);
    let out_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_dim);
    let out_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_dim);
    let mut out = vec![0u8; (out_w * out_h * 4) as usize];

    for dy in 0..out_h {
        let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(out_h)).min(u64::from(src_h - 1))
            as usize;
        for dx in 0..out_w {
            let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(out_w))
                .min(u64::from(src_w - 1)) as usize;
            let src_idx = (sy * src_w as usize + sx) * 4;
            let dst_idx = (dy as usize * out_w as usize + dx as usize) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }

    let hx = ((f64::from(hot_x) * f64::from(out_w) / f64::from(src_w)).round() as u32)
        .min(out_w.saturating_sub(1)) as u16;
    let hy = ((f64::from(hot_y) * f64::from(out_h) / f64::from(src_h)).round() as u32)
        .min(out_h.saturating_sub(1)) as u16;
    Some((out, out_w as u16, out_h as u16, hx, hy))
}

/// Encodes an RGBA8 image into a compact zlib-compressed PNG byte stream using the shared
/// [`crate::png_util::encode_rgba_to_png`] encoder.
pub fn encode_rgba_png(rgba: &[u8], width: u16, height: u16) -> Option<Vec<u8>> {
    png_util::encode_rgba_to_png(rgba, u32::from(width), u32::from(height)).ok()
}

/// Normalizes a screen cursor coordinate against `monitor_bounds` `(left, top, width, height)`
/// using the unified physical pixel-center transform shared with `input.rs` and `input_worker.rs`.
/// Returns `(visible_on_monitor, x_norm, y_norm)`.
pub fn normalize_cursor_pos(
    pt_x: i32,
    pt_y: i32,
    cursor_showing: bool,
    monitor_bounds: (i32, i32, i32, i32),
) -> (bool, f32, f32) {
    let rect = DisplayRectPx::from_tuple(monitor_bounds);
    if !cursor_showing || !rect.contains(pt_x, pt_y) {
        return (false, 0.0, 0.0);
    }
    let (xn, yn) = screen_px_to_norm_rect(pt_x, pt_y, rect);
    (true, xn, yn)
}

/// Returns `true` when `(pt_x, pt_y)` lies strictly inside `monitor_bounds` `(left, top, width, height)`.
#[inline]
pub fn point_in_bounds(pt: (i32, i32), monitor_bounds: (i32, i32, i32, i32)) -> bool {
    let (left, top, width, height) = monitor_bounds;
    width > 0
        && height > 0
        && pt.0 >= left
        && pt.0 < left.saturating_add(width)
        && pt.1 >= top
        && pt.1 < top.saturating_add(height)
}

/// Wrapping 16-bit sequence check ignoring `0` (matching macOS `CursorOverlayTracker.isNewerInputSeq`).
#[inline]
pub fn is_newer_input_seq(candidate: u16, current: u16) -> bool {
    if candidate == 0 {
        return false;
    }
    if current == 0 {
        return true;
    }
    let diff = candidate.wrapping_sub(current);
    diff != 0 && diff < 32_768
}

/// Resolved cursor coordinates and visibility from one polling sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedPolledCursor {
    pub visible: bool,
    pub in_bounds: bool,
    pub x_norm: f32,
    pub y_norm: f32,
    pub clear_pending: bool,
}

/// Pure resolver mirroring macOS `CursorOverlayTracker.resolvePolledCursorState`:
/// prefers an in-bounds `pending_synthetic_pt` while Win32 is still asynchronously committing
/// `SendInput` (`elapsed < SYNTHETIC_ECHO_GRACE`) ONLY when the OS cursor is currently visible
/// (`cursor_showing == true`). When `cursor_showing == false` (e.g. 3D game hiding the OS cursor),
/// never forces synthetic `visible = true` and immediately clears pending synthetic state.
pub fn resolve_polled_cursor_state(
    live_pos: (i32, i32),
    cursor_showing: bool,
    monitor_bounds: (i32, i32, i32, i32),
    pending_synthetic_pt: Option<(i32, i32)>,
    elapsed_since_synthetic: Option<Duration>,
) -> ResolvedPolledCursor {
    let (_, _, width, height) = monitor_bounds;
    if width <= 0 || height <= 0 {
        return ResolvedPolledCursor {
            visible: false,
            in_bounds: false,
            x_norm: 0.0,
            y_norm: 0.0,
            clear_pending: true,
        };
    }
    let keep_synthetic = cursor_showing
        && match (pending_synthetic_pt, elapsed_since_synthetic) {
            (Some(pt), Some(elapsed)) => {
                point_in_bounds(pt, monitor_bounds) && elapsed < SYNTHETIC_ECHO_GRACE
            }
            _ => false,
        };
    let chosen = if keep_synthetic {
        pending_synthetic_pt.unwrap_or(live_pos)
    } else {
        live_pos
    };
    let in_bounds = point_in_bounds(chosen, monitor_bounds);
    if !in_bounds {
        return ResolvedPolledCursor {
            visible: false,
            in_bounds: false,
            x_norm: 0.0,
            y_norm: 0.0,
            clear_pending: !keep_synthetic,
        };
    }
    let (_, x_norm, y_norm) = normalize_cursor_pos(chosen.0, chosen.1, true, monitor_bounds);
    let visible = cursor_showing;
    ResolvedPolledCursor {
        visible,
        in_bounds: true,
        x_norm,
        y_norm,
        clear_pending: !keep_synthetic,
    }
}

/// Shape metadata snapshot shared between poll ticks and immediate causal echoes.
#[derive(Clone, Debug)]
pub struct CursorShapeMeta {
    pub hot_x: u16,
    pub hot_y: u16,
    pub width: u16,
    pub height: u16,
    pub shape_hash: u64,
    pub png: Bytes,
}

/// Raw RGBA8 cursor pixels extracted via fast GDI `GetIconInfo`/`GetDIBits` on the cursor thread,
/// handed off to [`CursorShapeEncodeWorker`] so PNG compression never stalls 120Hz position echoes.
#[derive(Clone, Debug)]
pub struct RawCursorBitmap {
    pub hcursor_raw: isize,
    pub rgba: Vec<u8>,
    pub src_w: u32,
    pub src_h: u32,
    pub hot_x: u32,
    pub hot_y: u32,
}

#[derive(Clone, Debug)]
struct CachedCursorShape {
    hcursor_raw: isize,
    meta: CursorShapeMeta,
}

#[derive(Default)]
struct CursorShapeCacheState {
    entries: Vec<CachedCursorShape>,
    in_flight: Option<isize>,
    latest_meta: Option<CursorShapeMeta>,
    generation: u64,
}

impl CursorShapeCacheState {
    fn get_and_promote(&mut self, hcursor_raw: isize) -> Option<CursorShapeMeta> {
        let pos = self
            .entries
            .iter()
            .position(|entry| entry.hcursor_raw == hcursor_raw)?;
        let entry = self.entries.remove(pos);
        let meta = entry.meta.clone();
        self.entries.push(entry);
        self.latest_meta = Some(meta.clone());
        Some(meta)
    }

    fn insert(&mut self, hcursor_raw: isize, meta: CursorShapeMeta) {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|entry| entry.hcursor_raw == hcursor_raw)
        {
            self.entries.remove(pos);
        } else if self.entries.len() >= CURSOR_SHAPE_CACHE_CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push(CachedCursorShape {
            hcursor_raw,
            meta: meta.clone(),
        });
        self.latest_meta = Some(meta);
    }
}

#[derive(Default)]
struct CursorShapeWorkQueue {
    pending: Option<(u64, RawCursorBitmap)>,
    closed: bool,
}

/// Dedicated background worker (`"vela-win-cursor-shape"`) that downscales, PNG-encodes, and
/// FNV-1a-hashes raw cursor bitmaps off the 120Hz cursor polling thread with a bounded LRU cache.
pub struct CursorShapeEncodeWorker {
    cache: Arc<Mutex<CursorShapeCacheState>>,
    work: Arc<(Mutex<CursorShapeWorkQueue>, Condvar)>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl CursorShapeEncodeWorker {
    /// Spawns `"vela-win-cursor-shape"` and invokes `on_ready` whenever a newly encoded cursor
    /// PNG becomes available in cache so the cursor poll loop can wake and emit it immediately.
    pub fn spawn<F>(on_ready: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let cache = Arc::new(Mutex::new(CursorShapeCacheState::default()));
        let work = Arc::new((Mutex::new(CursorShapeWorkQueue::default()), Condvar::new()));
        let cache_bg = Arc::clone(&cache);
        let work_bg = Arc::clone(&work);

        let handle = std::thread::Builder::new()
            .name("vela-win-cursor-shape".to_string())
            .spawn(move || {
                loop {
                    let job = {
                        let (lock, cvar) = &*work_bg;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(raw) = guard.pending.take() {
                                break Some(raw);
                            }
                            if guard.closed {
                                break None;
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some((job_gen, raw)) = job else {
                        break;
                    };
                    let encoded = scale_rgba_cursor(
                        &raw.rgba,
                        raw.src_w,
                        raw.src_h,
                        raw.hot_x,
                        raw.hot_y,
                        MAX_CURSOR_DIMENSION,
                    )
                    .and_then(|(scaled, width, height, hot_x, hot_y)| {
                        let png_vec = encode_rgba_png(&scaled, width, height)?;
                        let shape_hash = fnv1a64(&png_vec);
                        Some(CursorShapeMeta {
                            hot_x,
                            hot_y,
                            width,
                            height,
                            shape_hash,
                            png: Bytes::from(png_vec),
                        })
                    });
                    let mut notify_ready = false;
                    if let Ok(mut guard) = cache_bg.lock()
                        && guard.generation == job_gen
                    {
                        if guard.in_flight == Some(raw.hcursor_raw) {
                            guard.in_flight = None;
                        }
                        if let Some(meta) = encoded {
                            guard.insert(raw.hcursor_raw, meta);
                            notify_ready = true;
                        }
                    }
                    if notify_ready {
                        on_ready();
                    }
                }
            })
            .ok();

        Self {
            cache,
            work,
            join_handle: Mutex::new(handle),
        }
    }

    /// Returns the most recently cached cursor shape without blocking or extracting.
    pub fn latest_meta(&self) -> Option<CursorShapeMeta> {
        self.cache
            .lock()
            .ok()
            .and_then(|guard| guard.latest_meta.clone())
    }

    /// Clears all cached cursor shapes and invalidates any pending/in-flight encode from a
    /// previous desktop epoch (e.g. after switching between Default and Winlogon desktops).
    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.generation = guard.generation.wrapping_add(1);
            guard.entries.clear();
            guard.in_flight = None;
            guard.latest_meta = None;
        }
        if let Ok(mut guard) = self.work.0.lock() {
            guard.pending = None;
        }
    }

    /// Looks up `hcursor_raw` in the bounded LRU cache. On miss, extracts raw RGBA via
    /// `extract_raw` and submits PNG encoding asynchronously to `"vela-win-cursor-shape"`,
    /// returning the latest cached shape immediately without stalling position echoes.
    pub fn lookup_or_submit<E>(&self, hcursor_raw: isize, extract_raw: E) -> Option<CursorShapeMeta>
    where
        E: FnOnce() -> Option<RawCursorBitmap>,
    {
        let (job_gen, fallback) = {
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(meta) = guard.get_and_promote(hcursor_raw) {
                return Some(meta);
            }
            if guard.in_flight == Some(hcursor_raw) {
                return guard.latest_meta.clone();
            }
            guard.in_flight = Some(hcursor_raw);
            (guard.generation, guard.latest_meta.clone())
        };

        let Some(raw) = extract_raw() else {
            if let Ok(mut guard) = self.cache.lock()
                && guard.generation == job_gen
                && guard.in_flight == Some(hcursor_raw)
            {
                guard.in_flight = None;
            }
            return fallback;
        };

        let (lock, cvar) = &*self.work;
        if let Ok(mut guard) = lock.lock()
            && !guard.closed
        {
            guard.pending = Some((job_gen, raw));
            cvar.notify_one();
        }
        fallback
    }
}

impl Drop for CursorShapeEncodeWorker {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.work;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

/// Deterministic cursor echo & settle-anchor state machine mirroring macOS `CursorOverlayTracker`.
#[derive(Debug)]
pub struct CursorEchoState {
    last_visible: Option<bool>,
    last_in_bounds: Option<bool>,
    last_x: f32,
    last_y: f32,
    last_sent_hash: u64,
    last_applied_input_seq: u16,
    pending_synthetic_pt: Option<(i32, i32)>,
    pending_synthetic_at: Option<Instant>,
    last_motion_at: Option<Instant>,
    consecutive_idle_ticks: u32,
    has_pending_reliable_settle: bool,
    last_emitted_was_settle: bool,
    last_os_cursor_showing: bool,
    relative_mode: bool,
}

impl Default for CursorEchoState {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorEchoState {
    pub fn new() -> Self {
        Self {
            last_visible: None,
            last_in_bounds: None,
            last_x: -1.0,
            last_y: -1.0,
            last_sent_hash: 0,
            last_applied_input_seq: 0,
            pending_synthetic_pt: None,
            pending_synthetic_at: None,
            last_motion_at: None,
            consecutive_idle_ticks: 0,
            has_pending_reliable_settle: false,
            last_emitted_was_settle: false,
            last_os_cursor_showing: true,
            relative_mode: false,
        }
    }

    pub fn last_applied_input_seq(&self) -> u16 {
        self.last_applied_input_seq
    }

    pub fn consecutive_idle_ticks(&self) -> u32 {
        self.consecutive_idle_ticks
    }

    /// Returns `true` iff the most recently emitted packet was a reliable post-motion settle
    /// anchor (`~25ms` after motion stops) that should carry `CursorUpdateHeader::META_FLAG_SETTLE`.
    pub fn last_emitted_was_settle(&self) -> bool {
        self.last_emitted_was_settle
    }

    /// Updates whether the input pipeline is currently injecting in Relative Game Mode.
    /// While `true`, synthetic `visible = true` cursor echoes are strictly suppressed.
    pub fn set_relative_mode(&mut self, active: bool) {
        self.relative_mode = active;
        if active {
            self.pending_synthetic_pt = None;
            self.pending_synthetic_at = None;
            self.has_pending_reliable_settle = false;
        }
    }

    /// Updates the most recently observed OS `CURSOR_SHOWING` state.
    pub fn set_os_cursor_showing(&mut self, showing: bool) {
        self.last_os_cursor_showing = showing;
        if !showing {
            self.pending_synthetic_pt = None;
            self.pending_synthetic_at = None;
            self.has_pending_reliable_settle = false;
        }
    }

    pub fn is_os_cursor_showing(&self) -> bool {
        self.last_os_cursor_showing
    }

    fn build_packet(
        &mut self,
        visible: bool,
        in_bounds: bool,
        x_norm: f32,
        y_norm: f32,
        shape: Option<&CursorShapeMeta>,
        include_png: bool,
    ) -> (CursorUpdateHeader, Bytes) {
        let (hot_x, hot_y, width, height, shape_hash, png) = match shape {
            Some(s) => (
                s.hot_x,
                s.hot_y,
                s.width,
                s.height,
                s.shape_hash,
                if include_png {
                    self.last_sent_hash = s.shape_hash;
                    s.png.clone()
                } else {
                    Bytes::new()
                },
            ),
            None => (0, 0, 0, 0, 0, Bytes::new()),
        };
        let hdr = CursorUpdateHeader {
            visible,
            hot_x,
            hot_y,
            width,
            height,
            x_norm,
            y_norm,
            shape_hash,
            img_len: png.len() as u32,
            in_bounds,
            input_echo_seq: self.last_applied_input_seq,
        };
        (hdr, png)
    }

    /// Processes a `notify_pointer_moved` wakeup: records causal `input_seq`, arms the `40ms`
    /// synthetic echo grace window and reliable settle anchor, and immediately returns a causal
    /// echo when `target_px` is inside `monitor_bounds` AND neither hidden-cursor nor relative
    /// game mode is active.
    pub fn on_notify_pointer_moved(
        &mut self,
        target_px: Option<(i32, i32)>,
        input_seq: u16,
        now: Instant,
        monitor_bounds: (i32, i32, i32, i32),
        shape: Option<&CursorShapeMeta>,
    ) -> Option<(CursorUpdateHeader, Bytes)> {
        self.last_emitted_was_settle = false;
        if is_newer_input_seq(input_seq, self.last_applied_input_seq) {
            self.last_applied_input_seq = input_seq;
        }
        if !self.last_os_cursor_showing || self.relative_mode {
            self.pending_synthetic_pt = None;
            self.pending_synthetic_at = None;
            self.has_pending_reliable_settle = false;
            if self.last_visible == Some(true) {
                self.last_visible = Some(false);
                let in_bounds = self.last_in_bounds.unwrap_or(true);
                let x = self.last_x.clamp(0.0, 1.0);
                let y = self.last_y.clamp(0.0, 1.0);
                return Some(self.build_packet(false, in_bounds, x, y, shape, false));
            }
            return None;
        }
        self.consecutive_idle_ticks = 0;
        self.has_pending_reliable_settle = true;
        self.last_motion_at = Some(now);
        let pt = target_px?;
        if !point_in_bounds(pt, monitor_bounds) {
            return None;
        }
        self.pending_synthetic_pt = Some(pt);
        self.pending_synthetic_at = Some(now);
        let (_, x_norm, y_norm) = normalize_cursor_pos(pt.0, pt.1, true, monitor_bounds);
        let shape_hash = shape.map(|s| s.shape_hash).unwrap_or(0);
        let include_png = shape_hash != 0 && shape_hash != self.last_sent_hash;
        self.last_visible = Some(true);
        self.last_in_bounds = Some(true);
        self.last_x = x_norm;
        self.last_y = y_norm;
        Some(self.build_packet(true, true, x_norm, y_norm, shape, include_png))
    }

    /// Processes one ~120Hz cursor poll sample. Suppresses lagging `live_pos` inside the `40ms`
    /// synthetic grace window (when `cursor_showing && !relative_mode`) and emits exactly ONE
    /// identical-coordinate settle anchor after motion comes to rest (`>= 3` idle ticks and
    /// `>= 25ms` elapsed) so `VelaSession` routes it reliably over `0x06`.
    pub fn on_poll_tick(
        &mut self,
        live_pos: (i32, i32),
        cursor_showing: bool,
        now: Instant,
        monitor_bounds: (i32, i32, i32, i32),
        shape: Option<&CursorShapeMeta>,
    ) -> Option<(CursorUpdateHeader, Bytes)> {
        self.last_emitted_was_settle = false;
        self.last_os_cursor_showing = cursor_showing;
        let effective_showing = cursor_showing && !self.relative_mode;
        let elapsed_synthetic = self
            .pending_synthetic_at
            .map(|t| now.saturating_duration_since(t));
        let resolved = resolve_polled_cursor_state(
            live_pos,
            effective_showing,
            monitor_bounds,
            self.pending_synthetic_pt,
            elapsed_synthetic,
        );
        if resolved.clear_pending {
            self.pending_synthetic_pt = None;
            self.pending_synthetic_at = None;
        }

        let visible = resolved.visible;
        let in_bounds = resolved.in_bounds;
        let x_norm = resolved.x_norm;
        let y_norm = resolved.y_norm;
        let shape_hash = shape.map(|s| s.shape_hash).unwrap_or(0);
        let pos_changed =
            (x_norm - self.last_x).abs() > 1e-4 || (y_norm - self.last_y).abs() > 1e-4;
        let vis_changed = self.last_visible != Some(visible);
        let in_bounds_changed = self.last_in_bounds != Some(in_bounds);
        let shape_changed = visible && shape_hash != 0 && shape_hash != self.last_sent_hash;

        if vis_changed
            || in_bounds_changed
            || (visible && in_bounds && pos_changed)
            || shape_changed
        {
            self.consecutive_idle_ticks = 0;
            self.last_visible = Some(visible);
            self.last_in_bounds = Some(in_bounds);
            self.last_x = x_norm;
            self.last_y = y_norm;
            let include_png = shape_changed;
            if visible && pos_changed {
                self.last_motion_at = Some(now);
            }
            self.has_pending_reliable_settle =
                visible && pos_changed && !vis_changed && !include_png;
            return Some(self.build_packet(visible, in_bounds, x_norm, y_norm, shape, include_png));
        }

        self.consecutive_idle_ticks = self.consecutive_idle_ticks.saturating_add(1);
        let idle_elapsed = self
            .last_motion_at
            .is_some_and(|t| now.saturating_duration_since(t) >= RELIABLE_SETTLE_DELAY);
        if self.has_pending_reliable_settle
            && self.consecutive_idle_ticks >= RELIABLE_SETTLE_IDLE_TICKS
            && idle_elapsed
            && self.last_visible == Some(true)
            && visible
        {
            self.has_pending_reliable_settle = false;
            self.last_emitted_was_settle = true;
            return Some(self.build_packet(true, in_bounds, x_norm, y_norm, shape, false));
        }
        None
    }
}

/// Encodes a `0x06` cursor header + optional PNG payload, explicitly setting
/// [`CursorUpdateHeader::META_FLAG_SETTLE`] (`0x04`) via [`CursorUpdateHeader::encode_settle`]
/// when `is_settle && png.is_empty()` so transport causality checks accept 25ms settle anchors.
pub fn encode_cursor_wire_frame(
    hdr: &CursorUpdateHeader,
    png: &[u8],
    is_settle: bool,
    dst: &mut bytes::BytesMut,
) {
    if is_settle && png.is_empty() {
        hdr.encode_settle(dst);
    } else {
        hdr.encode(dst);
        if !png.is_empty() {
            dst.extend_from_slice(png);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingPointerNotify {
    target_px: Option<(i32, i32)>,
    input_seq: u16,
    #[cfg_attr(not(windows), allow(dead_code))]
    motion_at: Instant,
}

struct CursorNotifyState {
    pending: Option<PendingPointerNotify>,
    #[cfg_attr(not(windows), allow(dead_code))]
    shape_updated: bool,
    stopped: bool,
    #[cfg(windows)]
    wakeup_event: Option<Arc<windows_impl::Win32WakeupEvent>>,
}

impl Default for CursorNotifyState {
    fn default() -> Self {
        Self {
            pending: None,
            shape_updated: false,
            stopped: true,
            #[cfg(windows)]
            wakeup_event: None,
        }
    }
}

/// Lightweight cloneable handle that wakes the cursor tracker immediately after synthetic input.
#[derive(Clone)]
pub struct CursorNotifier {
    running: Arc<AtomicBool>,
    notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
}

impl CursorNotifier {
    /// Signals that remote pointer motion was computed/dispatched, waking the cursor tracker to
    /// emit an immediate causal echo carrying `input_seq` without waiting for `GetCursorInfo`.
    pub fn notify_pointer_moved(&self, target_px: Option<(i32, i32)>, input_seq: u16) {
        if !self.running.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let (lock, cvar) = &*self.notify;
        if let Ok(mut guard) = lock.lock() {
            if guard.stopped {
                return;
            }
            let (merged_pt, merged_seq) = match guard.pending {
                Some(prev) => (
                    target_px.or(prev.target_px),
                    if is_newer_input_seq(input_seq, prev.input_seq) {
                        input_seq
                    } else {
                        prev.input_seq
                    },
                ),
                None => (target_px, input_seq),
            };
            guard.pending = Some(PendingPointerNotify {
                target_px: merged_pt,
                input_seq: merged_seq,
                motion_at: now,
            });
            #[cfg(windows)]
            if let Some(ref ev) = guard.wakeup_event {
                ev.signal();
            }
            cvar.notify_one();
        }
    }
}

/// Normalizes a screen cursor coordinate against an immutable [`DisplayGeometrySnapshot`].
pub fn normalize_cursor_pos_with_geometry(
    pt_x: i32,
    pt_y: i32,
    cursor_showing: bool,
    geometry: &DisplayGeometrySnapshot,
) -> (bool, f32, f32) {
    if !cursor_showing {
        return (false, 0.0, 0.0);
    }
    match geometry.screen_px_to_norm(pt_x, pt_y) {
        Some((xn, yn)) => (true, xn, yn),
        None => (false, 0.0, 0.0),
    }
}

/// Background 120Hz Win32 cursor separation tracker handle.
/// Joins its background OS thread cleanly on [`Self::stop`] and [`Drop`].
pub struct CursorTrackerController {
    running: Arc<AtomicBool>,
    os_cursor_hidden: Arc<AtomicBool>,
    relative_mode: Arc<AtomicBool>,
    notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Default for CursorTrackerController {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorTrackerController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            os_cursor_hidden: Arc::new(AtomicBool::new(false)),
            relative_mode: Arc::new(AtomicBool::new(false)),
            notify: Arc::new((Mutex::new(CursorNotifyState::default()), Condvar::new())),
            join_handle: Mutex::new(None),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Returns the shared live OS cursor-hidden flag updated on every `GetCursorInfo()` poll
    /// (`true` when `(ci.flags & CURSOR_SHOWING) == 0`).
    pub fn os_cursor_hidden_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.os_cursor_hidden)
    }

    /// Returns the shared Relative Game Mode flag so `Win32InputWorker` can suppress synthetic
    /// `visible = true` cursor echoes while 3D relative mouse injection is active.
    pub fn relative_mode_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.relative_mode)
    }

    /// Returns a cheap cloneable notifier for wiring synthetic input workers to causal echoes.
    pub fn notifier(&self) -> CursorNotifier {
        CursorNotifier {
            running: Arc::clone(&self.running),
            notify: Arc::clone(&self.notify),
        }
    }

    /// Wakes the cursor tracker immediately after synthetic pointer motion.
    pub fn notify_pointer_moved(&self, target_px: Option<(i32, i32)>, input_seq: u16) {
        self.notifier().notify_pointer_moved(target_px, input_seq);
    }

    /// Starts polling the Win32 cursor at ~120Hz using `prefer_virtual` monitor selection,
    /// calling `on_update` ONLY when visibility, position, or cursor shape changes (plus one
    /// reliable settle anchor ~25ms after remote motion stops).
    pub fn start<F>(&self, prefer_virtual: Arc<AtomicBool>, on_update: F)
    where
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        self.start_with_bounds(
            move || crate::display::target_monitor_bounds(prefer_virtual.load(Ordering::Relaxed)),
            on_update,
        );
    }

    /// Starts polling the Win32 cursor at ~120Hz using a caller-provided monitor bounds resolver
    /// (e.g. bound to `VirtualDisplayManager::active_device_name()` with fallback),
    /// calling `on_update` ONLY when visibility, position, or cursor shape changes (plus one
    /// reliable settle anchor ~25ms after remote motion stops).
    pub fn start_with_bounds<B, F>(&self, get_bounds: B, on_update: F)
    where
        B: Fn() -> (i32, i32, i32, i32) + Send + 'static,
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        // Reap any previously exited worker handle before storing a new one.
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(prev) = slot.take()
        {
            let _ = prev.join();
        }
        if let Ok(mut guard) = self.notify.0.lock() {
            guard.pending = None;
            guard.shape_updated = false;
            guard.stopped = false;
        }
        let flag = Arc::clone(&self.running);
        let os_cursor_hidden = Arc::clone(&self.os_cursor_hidden);
        let relative_mode = Arc::clone(&self.relative_mode);
        let notify = Arc::clone(&self.notify);
        os_cursor_hidden.store(false, Ordering::Relaxed);
        LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
        #[cfg(windows)]
        {
            let handle = std::thread::Builder::new()
                .name("vela-win-cursor".to_string())
                .spawn(move || {
                    windows_impl::run_cursor_loop(
                        &flag,
                        &os_cursor_hidden,
                        &relative_mode,
                        notify,
                        get_bounds,
                        on_update,
                    );
                    os_cursor_hidden.store(false, Ordering::Relaxed);
                    LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
                    flag.store(false, Ordering::SeqCst);
                })
                .ok();
            if let Ok(mut slot) = self.join_handle.lock() {
                *slot = handle;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (
                flag,
                os_cursor_hidden,
                relative_mode,
                notify,
                get_bounds,
                on_update,
            );
        }
    }

    /// Starts polling the Win32 cursor at ~120Hz reading strictly from a shared immutable
    /// [`SharedDisplayGeometry`] snapshot (zero per-poll Win32 monitor enumeration) and gated by
    /// [`DesktopCoordinator`] epoch/freeze checks.
    pub fn start_with_geometry<F>(
        &self,
        geometry: Arc<SharedDisplayGeometry>,
        desktop_coordinator: Option<Arc<DesktopCoordinator>>,
        on_update: F,
    ) where
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(prev) = slot.take()
        {
            let _ = prev.join();
        }
        if let Ok(mut guard) = self.notify.0.lock() {
            guard.pending = None;
            guard.shape_updated = false;
            guard.stopped = false;
        }
        let flag = Arc::clone(&self.running);
        let os_cursor_hidden = Arc::clone(&self.os_cursor_hidden);
        let relative_mode = Arc::clone(&self.relative_mode);
        let notify = Arc::clone(&self.notify);
        os_cursor_hidden.store(false, Ordering::Relaxed);
        LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
        #[cfg(windows)]
        {
            let handle = std::thread::Builder::new()
                .name("vela-win-cursor".to_string())
                .spawn(move || {
                    windows_impl::run_cursor_loop_with_geometry(
                        &flag,
                        &os_cursor_hidden,
                        &relative_mode,
                        notify,
                        geometry,
                        desktop_coordinator,
                        on_update,
                    );
                    os_cursor_hidden.store(false, Ordering::Relaxed);
                    LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
                    flag.store(false, Ordering::SeqCst);
                })
                .ok();
            if let Ok(mut slot) = self.join_handle.lock() {
                *slot = handle;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (
                flag,
                os_cursor_hidden,
                relative_mode,
                notify,
                geometry,
                desktop_coordinator,
                on_update,
            );
        }
    }

    /// Stops the background cursor tracker thread and joins it cleanly.
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.os_cursor_hidden.store(false, Ordering::Relaxed);
        self.relative_mode.store(false, Ordering::Relaxed);
        LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
        let (lock, cvar) = &*self.notify;
        if let Ok(mut guard) = lock.lock() {
            guard.stopped = true;
            guard.pending = None;
            guard.shape_updated = false;
            #[cfg(windows)]
            if let Some(ref ev) = guard.wakeup_event {
                ev.signal();
            }
            cvar.notify_all();
        }
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for CursorTrackerController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        ACTIVE_POLL_INTERVAL, CursorEchoState, CursorNotifyState, CursorShapeEncodeWorker,
        LAST_OS_CURSOR_HIDDEN, PendingPointerNotify, RawCursorBitmap, advance_poll_deadline,
        point_in_bounds, select_cursor_poll_interval,
    };
    use crate::display::SharedDisplayGeometry;
    use crate::lock_screen::DesktopCoordinator;
    use bytes::Bytes;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};
    use vela_protocol::CursorUpdateHeader;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    };
    use windows::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
        SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HCURSOR, ICONINFO,
    };
    use windows::core::PCWSTR;

    pub(super) struct Win32WakeupEvent(HANDLE);

    // SAFETY: Win32 Event `HANDLE`s are kernel synchronization primitives safe to signal via
    // `SetEvent` and wait on via `WaitForMultipleObjects` across threads until final `CloseHandle`.
    unsafe impl Send for Win32WakeupEvent {}
    unsafe impl Sync for Win32WakeupEvent {}

    impl Win32WakeupEvent {
        fn new() -> Option<Self> {
            let h = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()?;
            if h.is_invalid() {
                return None;
            }
            Some(Self(h))
        }

        pub(super) fn signal(&self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = SetEvent(self.0);
                }
            }
        }

        fn handle(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for Win32WakeupEvent {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    /// Session-scoped high-resolution waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`)
    /// paired with a Win32 wakeup event so 120Hz cursor polling avoids 15.6ms OS timer jitter
    /// while remaining instantaneously wakeable by synthetic input and off-thread PNG encodes.
    struct HighResCursorWaiter {
        timer: Option<HANDLE>,
        wakeup_event: Option<Arc<Win32WakeupEvent>>,
        notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
    }

    impl HighResCursorWaiter {
        fn new(notify: Arc<(Mutex<CursorNotifyState>, Condvar)>) -> Self {
            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            }
            .ok();
            let wakeup_event = timer.and_then(|_| Win32WakeupEvent::new().map(Arc::new));
            if let Some(ref ev) = wakeup_event
                && let Ok(mut guard) = notify.0.lock()
            {
                guard.wakeup_event = Some(Arc::clone(ev));
            }
            Self {
                timer,
                wakeup_event,
                notify,
            }
        }

        fn wait_for_event_or_timeout(
            &self,
            running: &AtomicBool,
            wait_for: Duration,
        ) -> (bool, Option<PendingPointerNotify>, bool) {
            let (lock, cvar) = &*self.notify;
            {
                let Ok(mut guard) = lock.lock() else {
                    return (true, None, false);
                };
                if guard.stopped || !running.load(Ordering::Relaxed) {
                    return (true, None, false);
                }
                if guard.pending.is_some() || guard.shape_updated || wait_for.is_zero() {
                    let pending = guard.pending.take();
                    let shape_updated = std::mem::take(&mut guard.shape_updated);
                    return (false, pending, shape_updated);
                }
                if self.timer.is_none() || self.wakeup_event.is_none() {
                    let (mut g, _) = cvar
                        .wait_timeout_while(guard, wait_for, |s| {
                            s.pending.is_none() && !s.shape_updated && !s.stopped
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    if g.stopped || !running.load(Ordering::Relaxed) {
                        return (true, None, false);
                    }
                    let pending = g.pending.take();
                    let shape_updated = std::mem::take(&mut g.shape_updated);
                    return (false, pending, shape_updated);
                }
            }

            if let (Some(timer), Some(wakeup_ev)) = (self.timer, self.wakeup_event.as_ref()) {
                let due_100ns = -((wait_for.as_nanos() / 100).max(1) as i64);
                if unsafe { SetWaitableTimer(timer, &due_100ns, 0, None, None, false) }.is_ok() {
                    let handles = [wakeup_ev.handle(), timer];
                    unsafe {
                        let _ = WaitForMultipleObjects(&handles, false, INFINITE);
                    }
                } else if let Ok(guard) = lock.lock() {
                    let _ = cvar.wait_timeout_while(guard, wait_for, |s| {
                        s.pending.is_none() && !s.shape_updated && !s.stopped
                    });
                }
            }

            let Ok(mut guard) = lock.lock() else {
                return (true, None, false);
            };
            if guard.stopped || !running.load(Ordering::Relaxed) {
                return (true, None, false);
            }
            let pending = guard.pending.take();
            let shape_updated = std::mem::take(&mut guard.shape_updated);
            (false, pending, shape_updated)
        }
    }

    impl Drop for HighResCursorWaiter {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.notify.0.lock() {
                guard.wakeup_event = None;
            }
            if let Some(timer) = self.timer.take()
                && !timer.is_invalid()
            {
                unsafe {
                    let _ = CloseHandle(timer);
                }
            }
        }
    }

    fn spawn_shape_worker(
        notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
    ) -> CursorShapeEncodeWorker {
        CursorShapeEncodeWorker::spawn(move || {
            let (lock, cvar) = &*notify;
            if let Ok(mut guard) = lock.lock() {
                if guard.stopped {
                    return;
                }
                guard.shape_updated = true;
                if let Some(ref ev) = guard.wakeup_event {
                    ev.signal();
                }
                cvar.notify_one();
            }
        })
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

    fn extract_cursor_raw_bitmap(hcursor: HCURSOR) -> Option<RawCursorBitmap> {
        if hcursor.is_invalid() {
            return None;
        }
        let mut icon = ICONINFO::default();
        unsafe { GetIconInfo(hcursor.into(), &mut icon) }.ok()?;
        let _color_guard = BitmapGuard(icon.hbmColor);
        let _mask_guard = BitmapGuard(icon.hbmMask);

        let hdc = unsafe { GetDC(None) };
        if hdc.is_invalid() {
            return None;
        }
        struct DcGuard(windows::Win32::Graphics::Gdi::HDC);
        impl Drop for DcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
        let _dc_guard = DcGuard(hdc);

        let (rgba, src_w, src_h) = if !icon.hbmColor.is_invalid() {
            let mut bm = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    icon.hbmColor.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
                return None;
            }
            let w = bm.bmWidth as u32;
            let h = bm.bmHeight as u32;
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
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let lines = unsafe {
                GetDIBits(
                    hdc,
                    icon.hbmColor,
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
            // Convert BGRA -> RGBA and handle opaque cursors where all alpha bytes are 0.
            let any_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
            let mut rgba = vec![0u8; bgra.len()];
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(bgra.as_chunks::<4>().0.iter())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = if any_alpha {
                    src[3]
                } else if src[0] != 0 || src[1] != 0 || src[2] != 0 {
                    255
                } else {
                    0
                };
            }
            (rgba, w, h)
        } else if !icon.hbmMask.is_invalid() {
            // Monochrome cursor (e.g. I-beam): hbmMask has double height (top = AND mask, bottom = XOR mask).
            let mut bm = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    icon.hbmMask.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight < 2 {
                return None;
            }
            let w = bm.bmWidth as u32;
            let full_h = bm.bmHeight as u32;
            let h = full_h / 2;
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(full_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * full_h * 4) as usize];
            let lines = unsafe {
                GetDIBits(
                    hdc,
                    icon.hbmMask,
                    0,
                    full_h,
                    Some(buf.as_mut_ptr().cast()),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            };
            if lines == 0 {
                return None;
            }
            let plane_bytes = (w * h * 4) as usize;
            let and_plane = &buf[..plane_bytes];
            let xor_plane = &buf[plane_bytes..plane_bytes * 2];
            let mut rgba = vec![0u8; plane_bytes];
            for idx in 0..(w * h) as usize {
                let p = idx * 4;
                let and_white = and_plane[p] > 127;
                let xor_white = xor_plane[p] > 127;
                match (and_white, xor_white) {
                    (false, false) => {
                        // Opaque black
                        rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 255]);
                    }
                    (false, true) => {
                        // Opaque white
                        rgba[p..p + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                    (true, true) => {
                        // Invert (I-beam stem): render crisp dark gray with high contrast
                        rgba[p..p + 4].copy_from_slice(&[32, 32, 32, 230]);
                    }
                    (true, false) => {
                        // Transparent
                        rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
            }
            (rgba, w, h)
        } else {
            return None;
        };

        Some(RawCursorBitmap {
            hcursor_raw: hcursor.0 as isize,
            rgba,
            src_w,
            src_h,
            hot_x: icon.xHotspot,
            hot_y: icon.yHotspot,
        })
    }

    pub fn run_cursor_loop<B, F>(
        running: &AtomicBool,
        os_cursor_hidden: &AtomicBool,
        relative_mode: &AtomicBool,
        notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
        get_bounds: B,
        on_update: F,
    ) where
        B: Fn() -> (i32, i32, i32, i32) + Send + 'static,
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        let mut bounds = get_bounds();
        let mut last_bounds_refresh = Instant::now();
        let mut last_desktop_attach = Instant::now();
        let waiter = HighResCursorWaiter::new(Arc::clone(&notify));
        let shape_worker = spawn_shape_worker(notify);
        let mut echo_state = CursorEchoState::new();
        let mut next_poll_at = Instant::now();

        // Attach cursor-polling thread to the active interactive input desktop immediately so
        // `GetCursorInfo` succeeds under `VelaHostService` (`LocalSystem` Session 1) instead of
        // silently failing and leaving remote Win-to-Win viewers stuck on their local arrow cursor.
        let _ = crate::lock_screen::switch_current_thread_to_input_desktop();

        while running.load(Ordering::Relaxed) {
            let now = Instant::now();
            let wait_for = next_poll_at.saturating_duration_since(now);
            let (should_stop, pending_notify, shape_updated) =
                waiter.wait_for_event_or_timeout(running, wait_for);
            if should_stop {
                break;
            }

            echo_state.set_relative_mode(relative_mode.load(Ordering::Relaxed));

            if let Some(pending) = pending_notify {
                if let Some(pt) = pending.target_px
                    && !point_in_bounds(pt, bounds)
                {
                    bounds = get_bounds();
                    last_bounds_refresh = Instant::now();
                }
                let latest_shape = shape_worker.latest_meta();
                if let Some((hdr, png)) = echo_state.on_notify_pointer_moved(
                    pending.target_px,
                    pending.input_seq,
                    pending.motion_at,
                    bounds,
                    latest_shape.as_ref(),
                ) {
                    on_update(hdr, png);
                }
                // Snap back immediately from 10Hz idle backoff to 120Hz active polling on motion,
                // while keeping `next_poll_at` bounded so >=125Hz input never starves `GetCursorInfo`.
                let now_after = Instant::now();
                next_poll_at = next_poll_at.min(now_after + ACTIVE_POLL_INTERVAL);
                if now_after < next_poll_at && !shape_updated {
                    continue;
                }
            }

            if last_bounds_refresh.elapsed() >= Duration::from_millis(250) {
                bounds = get_bounds();
                last_bounds_refresh = Instant::now();
            }

            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetCursorInfo(&mut ci) }.is_err() {
                if last_desktop_attach.elapsed() >= Duration::from_millis(250) {
                    let _ = crate::lock_screen::switch_current_thread_to_input_desktop();
                    last_desktop_attach = Instant::now();
                }
                next_poll_at = Instant::now() + Duration::from_millis(16);
                continue;
            }

            let showing = (ci.flags.0 & CURSOR_SHOWING.0) != 0;
            os_cursor_hidden.store(!showing, Ordering::Relaxed);
            LAST_OS_CURSOR_HIDDEN.store(!showing, Ordering::Relaxed);
            let live_pos = (ci.ptScreenPos.x, ci.ptScreenPos.y);
            let active_shape = if showing && point_in_bounds(live_pos, bounds) {
                let raw_handle = ci.hCursor.0 as isize;
                shape_worker.lookup_or_submit(raw_handle, || extract_cursor_raw_bitmap(ci.hCursor))
            } else {
                shape_worker.latest_meta()
            };

            let poll_now = Instant::now();
            if let Some((hdr, png)) =
                echo_state.on_poll_tick(live_pos, showing, poll_now, bounds, active_shape.as_ref())
            {
                on_update(hdr, png);
            }
            let poll_interval = select_cursor_poll_interval(echo_state.consecutive_idle_ticks());
            next_poll_at = advance_poll_deadline(poll_now, next_poll_at, poll_interval);
        }
    }

    pub fn run_cursor_loop_with_geometry<F>(
        running: &AtomicBool,
        os_cursor_hidden: &AtomicBool,
        relative_mode: &AtomicBool,
        notify: Arc<(Mutex<CursorNotifyState>, Condvar)>,
        geometry: Arc<SharedDisplayGeometry>,
        desktop_coordinator: Option<Arc<DesktopCoordinator>>,
        on_update: F,
    ) where
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        let mut last_desktop_attach = Instant::now();
        let waiter = HighResCursorWaiter::new(Arc::clone(&notify));
        let shape_worker = spawn_shape_worker(notify);
        let mut echo_state = CursorEchoState::new();
        let mut next_poll_at = Instant::now();

        let is_system = crate::service::is_running_as_system();
        let mut last_attached_epoch: Option<u64> = None;
        let mut desktop_attached = if is_system {
            let ok = crate::lock_screen::switch_current_thread_to_input_desktop_result().is_ok();
            if ok {
                last_attached_epoch = desktop_coordinator.as_ref().map(|c| c.epoch());
            }
            ok
        } else {
            true
        };

        while running.load(Ordering::Relaxed) {
            let now = Instant::now();
            let wait_for = next_poll_at.saturating_duration_since(now);
            let (should_stop, pending_notify, shape_updated) =
                waiter.wait_for_event_or_timeout(running, wait_for);
            if should_stop {
                break;
            }

            let captured_epoch = if let Some(ref coord) = desktop_coordinator {
                if !coord.allows_cursor() {
                    echo_state = CursorEchoState::new();
                    os_cursor_hidden.store(false, Ordering::Relaxed);
                    LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
                    next_poll_at = Instant::now() + Duration::from_millis(16);
                    continue;
                }
                Some(coord.epoch())
            } else {
                None
            };

            let Some(active_geom) = geometry.load_active() else {
                // Target display vanished -> pause cursor emission without falling back to primary.
                echo_state = CursorEchoState::new();
                os_cursor_hidden.store(false, Ordering::Relaxed);
                LAST_OS_CURSOR_HIDDEN.store(false, Ordering::Relaxed);
                next_poll_at = Instant::now() + Duration::from_millis(16);
                continue;
            };
            let bounds = active_geom.capture_rect_px.to_tuple();
            echo_state.set_relative_mode(relative_mode.load(Ordering::Relaxed));

            if let Some(pending) = pending_notify {
                let latest_shape = shape_worker.latest_meta();
                if let Some((hdr, png)) = echo_state.on_notify_pointer_moved(
                    pending.target_px,
                    pending.input_seq,
                    pending.motion_at,
                    bounds,
                    latest_shape.as_ref(),
                ) {
                    let allowed = match (&desktop_coordinator, captured_epoch) {
                        (Some(coord), Some(epoch)) => coord.can_publish_cursor(epoch),
                        _ => true,
                    };
                    if allowed {
                        on_update(hdr, png);
                    }
                }
                let now_after = Instant::now();
                next_poll_at = next_poll_at.min(now_after + ACTIVE_POLL_INTERVAL);
                if now_after < next_poll_at && !shape_updated {
                    continue;
                }
            }

            let epoch_changed =
                is_system && captured_epoch.is_some() && captured_epoch != last_attached_epoch;
            if epoch_changed {
                desktop_attached = false;
                shape_worker.clear_cache();
            }
            if is_system && !desktop_attached {
                if epoch_changed || last_desktop_attach.elapsed() >= Duration::from_millis(250) {
                    desktop_attached =
                        crate::lock_screen::switch_current_thread_to_input_desktop_result().is_ok();
                    last_desktop_attach = Instant::now();
                    if desktop_attached {
                        last_attached_epoch = captured_epoch;
                    }
                }
                if !desktop_attached {
                    next_poll_at = Instant::now() + Duration::from_millis(16);
                    continue;
                }
            }

            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetCursorInfo(&mut ci) }.is_err() {
                if is_system && last_desktop_attach.elapsed() >= Duration::from_millis(250) {
                    desktop_attached =
                        crate::lock_screen::switch_current_thread_to_input_desktop_result().is_ok();
                    last_desktop_attach = Instant::now();
                    if desktop_attached {
                        last_attached_epoch = captured_epoch;
                    }
                }
                next_poll_at = Instant::now() + Duration::from_millis(16);
                continue;
            }

            let showing = (ci.flags.0 & CURSOR_SHOWING.0) != 0;
            os_cursor_hidden.store(!showing, Ordering::Relaxed);
            LAST_OS_CURSOR_HIDDEN.store(!showing, Ordering::Relaxed);
            let live_pos = (ci.ptScreenPos.x, ci.ptScreenPos.y);
            let active_shape = if showing && point_in_bounds(live_pos, bounds) {
                let raw_handle = ci.hCursor.0 as isize;
                shape_worker.lookup_or_submit(raw_handle, || extract_cursor_raw_bitmap(ci.hCursor))
            } else {
                shape_worker.latest_meta()
            };

            let poll_now = Instant::now();
            if let Some((hdr, png)) =
                echo_state.on_poll_tick(live_pos, showing, poll_now, bounds, active_shape.as_ref())
            {
                let allowed = match (&desktop_coordinator, captured_epoch) {
                    (Some(coord), Some(epoch)) => coord.can_publish_cursor(epoch),
                    _ => true,
                };
                if allowed {
                    on_update(hdr, png);
                }
            }
            let poll_interval = select_cursor_poll_interval(echo_state.consecutive_idle_ticks());
            next_poll_at = advance_poll_deadline(poll_now, next_poll_at, poll_interval);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_matches_reference_vector() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn encodes_valid_rgba_png_and_downscales_large_cursors() {
        let big = vec![0xAAu8; 128 * 128 * 4];
        let (scaled, w, h, hx, hy) = scale_rgba_cursor(&big, 128, 128, 16, 32, 64).unwrap();
        assert_eq!((w, h, hx, hy), (64, 64, 8, 16));
        assert_eq!(scaled.len(), 64 * 64 * 4);

        let png = encode_rgba_png(&scaled, w, h).unwrap();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn normalize_cursor_pos_clips_outside_target_monitor() {
        let (vis, xn, yn) = normalize_cursor_pos(2000, 500, true, (1920, 0, 1920, 1080));
        assert!(vis);
        assert!((xn - (80.5 / 1920.0)).abs() < 1e-6);
        assert!((yn - (500.5 / 1080.0)).abs() < 1e-6);
        assert_eq!(
            crate::display::norm_to_screen_px_rect(
                xn,
                yn,
                DisplayRectPx::from_tuple((1920, 0, 1920, 1080))
            ),
            (2000, 500)
        );
        assert_eq!(
            normalize_cursor_pos(100, 500, true, (1920, 0, 1920, 1080)),
            (false, 0.0, 0.0)
        );
        assert_eq!(
            normalize_cursor_pos(2000, 500, false, (1920, 0, 1920, 1080)),
            (false, 0.0, 0.0)
        );
    }

    #[test]
    fn cursor_tracker_stops_and_joins_cleanly_on_drop() {
        let tracker = CursorTrackerController::new();
        assert!(!tracker.is_running());
        tracker.start_with_bounds(|| (0, 0, 1920, 1080), |_, _| {});
        tracker.stop();
        assert!(!tracker.is_running());
        drop(tracker);
    }

    #[test]
    fn echo_seq_wraps_skipping_zero_and_rejects_stale_values() {
        assert!(!is_newer_input_seq(0, 0));
        assert!(!is_newer_input_seq(0, 10));
        assert!(is_newer_input_seq(1, 0));
        assert!(is_newer_input_seq(11, 10));
        assert!(!is_newer_input_seq(10, 10));
        assert!(!is_newer_input_seq(9, 10));
        // 16-bit wraparound past 65535 -> 1
        assert!(is_newer_input_seq(1, 65_535));
        assert!(!is_newer_input_seq(65_535, 1));
    }

    #[test]
    fn cursor_echo_holds_synthetic_point_during_40ms_grace_and_emits_one_settle_anchor() {
        let bounds = (0, 0, 1920, 1080);
        let t0 = Instant::now();
        let mut state = CursorEchoState::new();

        let (echo, echo_png) = state
            .on_notify_pointer_moved(Some((960, 540)), 7, t0, bounds, None)
            .expect("immediate causal echo expected");
        assert!(echo.visible);
        assert!(echo.in_bounds);
        assert_eq!(echo.input_echo_seq, 7);
        assert!((echo.x_norm - (960.5 / 1920.0)).abs() < 1e-6);
        assert!((echo.y_norm - (540.5 / 1080.0)).abs() < 1e-6);
        assert_eq!(
            crate::display::norm_to_screen_px_rect(
                echo.x_norm,
                echo.y_norm,
                DisplayRectPx::from_tuple(bounds)
            ),
            (960, 540)
        );
        assert!(echo_png.is_empty());

        // Stale input_seq (6 < 7) must not regress last_applied_input_seq.
        let (echo2, _) = state
            .on_notify_pointer_moved(
                Some((1000, 540)),
                6,
                t0 + Duration::from_millis(2),
                bounds,
                None,
            )
            .expect("echo expected");
        assert_eq!(echo2.input_echo_seq, 7);

        // During the 40ms grace window, lagging GetCursorInfo at (500, 540) must NOT pull backward.
        assert!(
            state
                .on_poll_tick(
                    (500, 540),
                    true,
                    t0 + Duration::from_millis(10),
                    bounds,
                    None
                )
                .is_none()
        );
        assert!(
            state
                .on_poll_tick(
                    (500, 540),
                    true,
                    t0 + Duration::from_millis(18),
                    bounds,
                    None
                )
                .is_none()
        );
        // After >= 3 idle ticks and >= 25ms since last motion, emit exactly ONE identical-coord
        // settle anchor so VelaSession routes it reliably over 0x06.
        let (settle, settle_png) = state
            .on_poll_tick(
                (500, 540),
                true,
                t0 + Duration::from_millis(28),
                bounds,
                None,
            )
            .expect("one reliable settle anchor expected");
        assert!(settle.visible);
        assert!(settle.in_bounds);
        assert!(state.last_emitted_was_settle());
        assert_eq!(settle.input_echo_seq, 7);
        let mut settle_wire = bytes::BytesMut::new();
        encode_cursor_wire_frame(
            &settle,
            &settle_png,
            state.last_emitted_was_settle(),
            &mut settle_wire,
        );
        let (decoded_settle, settle_meta) =
            CursorUpdateHeader::decode_body_with_meta(&settle_wire).unwrap();
        assert!(
            settle_meta.is_settle,
            "25ms settle anchor must carry META_FLAG_SETTLE (0x04)"
        );
        assert_eq!(decoded_settle.input_echo_seq, 7);
        assert!((settle.x_norm - (1000.5 / 1920.0)).abs() < 1e-6);
        assert!((settle.y_norm - (540.5 / 1080.0)).abs() < 1e-6);
        assert!(settle_png.is_empty());

        // Subsequent idle tick still inside 40ms grace emits nothing (no duplicate settle flood).
        assert!(
            state
                .on_poll_tick(
                    (500, 540),
                    true,
                    t0 + Duration::from_millis(36),
                    bounds,
                    None
                )
                .is_none()
        );

        // Once the 40ms synthetic grace expires, genuine live OS cursor motion (e.g. physical mouse)
        // is adopted immediately.
        let (live, _) = state
            .on_poll_tick(
                (1200, 600),
                true,
                t0 + Duration::from_millis(45),
                bounds,
                None,
            )
            .expect("live physical cursor move expected after grace expiry");
        assert_eq!(live.input_echo_seq, 7);
        assert!((live.x_norm - (1200.5 / 1920.0)).abs() < 1e-6);
        assert!((live.y_norm - (600.5 / 1080.0)).abs() < 1e-6);
    }

    #[test]
    fn cursor_echo_stays_hidden_when_os_cursor_hidden_or_relative_mode_even_inside_grace() {
        let bounds = (0, 0, 1920, 1080);
        let t0 = Instant::now();
        let mut state = CursorEchoState::new();
        let shape = CursorShapeMeta {
            hot_x: 0,
            hot_y: 0,
            width: 16,
            height: 16,
            shape_hash: 0x1234,
            png: Bytes::from_static(&[1, 2, 3, 4]),
        };

        // Visible desktop cursor emits causal echo cleanly.
        let (echo, png) = state
            .on_notify_pointer_moved(Some((400, 300)), 1, t0, bounds, Some(&shape))
            .expect("echo expected");
        assert!(echo.visible);
        assert_eq!(echo.input_echo_seq, 1);
        assert_eq!(png.len(), 4);

        // When OS hides the cursor (CURSOR_SHOWING == false), resolve_polled_cursor_state MUST
        // stay hidden even inside the 40ms synthetic grace window (zero ghost-flashing in 3D games).
        let res_grace = resolve_polled_cursor_state(
            (400, 300),
            false,
            bounds,
            Some((400, 300)),
            Some(Duration::from_millis(20)),
        );
        assert!(!res_grace.visible);
        assert!(res_grace.in_bounds);
        assert!(res_grace.clear_pending);

        // Poll tick observing CURSOR_SHOWING == false immediately hides cursor once.
        let (hidden_pkt, _) = state
            .on_poll_tick(
                (400, 300),
                false,
                t0 + Duration::from_millis(8),
                bounds,
                Some(&shape),
            )
            .expect("expected single visible=false transition packet");
        assert!(!hidden_pkt.visible);
        assert!(!state.is_os_cursor_showing());

        // Subsequent rapid pointer_moved notifies while OS cursor is hidden MUST NEVER emit visible=true.
        for i in 2..=10u16 {
            let res = state.on_notify_pointer_moved(
                Some((400 + i32::from(i) * 5, 300)),
                i,
                t0 + Duration::from_millis(8 + u64::from(i) * 4),
                bounds,
                Some(&shape),
            );
            assert!(
                res.is_none(),
                "must never emit synthetic visible=true ghost cursor while CURSOR_SHOWING==false"
            );
        }
        assert_eq!(state.last_applied_input_seq(), 10);

        // Once game reveals OS cursor again (e.g. pause menu), visibility restores cleanly.
        let (shown_pkt, _) = state
            .on_poll_tick(
                (500, 320),
                true,
                t0 + Duration::from_millis(60),
                bounds,
                Some(&shape),
            )
            .expect("expected visible=true when OS cursor reappears");
        assert!(shown_pkt.visible);

        // Entering Relative Game Mode hides overlay immediately on notify and suppresses visible=true.
        state.set_relative_mode(true);
        let (rel_hide, _) = state
            .on_notify_pointer_moved(
                Some((510, 320)),
                11,
                t0 + Duration::from_millis(64),
                bounds,
                Some(&shape),
            )
            .expect("expected immediate hide transition upon entering relative mode");
        assert!(!rel_hide.visible);
        assert!(
            state
                .on_notify_pointer_moved(
                    Some((520, 320)),
                    12,
                    t0 + Duration::from_millis(68),
                    bounds,
                    Some(&shape),
                )
                .is_none()
        );
        // Even if OS reports CURSOR_SHOWING == true while forced relative mode is active, stay hidden.
        assert!(
            state
                .on_poll_tick(
                    (520, 320),
                    true,
                    t0 + Duration::from_millis(76),
                    bounds,
                    Some(&shape),
                )
                .is_none()
        );
    }

    #[test]
    fn fixed_8ms_poll_deadline_is_never_starved_by_continuous_240hz_notifies() {
        let t0 = Instant::now();
        let mut next_poll_at = t0 + ACTIVE_POLL_INTERVAL;
        let mut poll_count = 0u32;
        // Simulate 40ms of continuous 240Hz notifies (every 4ms) without resetting next_poll_at.
        for step in 1..=10u64 {
            let now = t0 + Duration::from_millis(step * 4);
            if now >= next_poll_at {
                poll_count += 1;
                next_poll_at = advance_poll_deadline(now, next_poll_at, ACTIVE_POLL_INTERVAL);
            }
        }
        assert_eq!(
            poll_count, 5,
            "40ms at 8ms fixed deadline must execute 5 polls despite 240Hz notifies"
        );

        // Simulate a 50ms scheduler stall: deadline snaps forward cleanly without burst catch-up.
        let stalled_now = t0 + Duration::from_millis(90);
        let after_stall = advance_poll_deadline(stalled_now, next_poll_at, ACTIVE_POLL_INTERVAL);
        assert_eq!(after_stall, stalled_now + ACTIVE_POLL_INTERVAL);

        // Verify CursorTrackerController exposes live shared os_cursor_hidden & relative_mode flags.
        let tracker = CursorTrackerController::new();
        let hidden_flag = tracker.os_cursor_hidden_flag();
        let rel_flag = tracker.relative_mode_flag();
        assert!(!hidden_flag.load(Ordering::Relaxed));
        assert!(!rel_flag.load(Ordering::Relaxed));
        hidden_flag.store(true, Ordering::Relaxed);
        rel_flag.store(true, Ordering::Relaxed);
        tracker.stop();
        assert!(!hidden_flag.load(Ordering::Relaxed));
        assert!(!rel_flag.load(Ordering::Relaxed));
    }

    #[test]
    fn cursor_poll_backs_off_to_10hz_when_idle_and_resets_immediately_on_motion() {
        assert_eq!(select_cursor_poll_interval(0), ACTIVE_POLL_INTERVAL);
        assert_eq!(
            select_cursor_poll_interval(IDLE_BACKOFF_THRESHOLD_TICKS - 1),
            ACTIVE_POLL_INTERVAL
        );
        assert_eq!(
            select_cursor_poll_interval(IDLE_BACKOFF_THRESHOLD_TICKS),
            IDLE_POLL_INTERVAL
        );
        assert_eq!(
            select_cursor_poll_interval(IDLE_BACKOFF_THRESHOLD_TICKS + 100),
            IDLE_POLL_INTERVAL
        );

        let bounds = (0, 0, 1920, 1080);
        let t0 = Instant::now();
        let mut state = CursorEchoState::new();
        let _ = state.on_poll_tick((500, 500), true, t0, bounds, None);
        assert_eq!(state.consecutive_idle_ticks(), 0);

        for tick in 1..=IDLE_BACKOFF_THRESHOLD_TICKS {
            let _ = state.on_poll_tick(
                (500, 500),
                true,
                t0 + Duration::from_millis(u64::from(tick) * 8),
                bounds,
                None,
            );
        }
        assert_eq!(state.consecutive_idle_ticks(), IDLE_BACKOFF_THRESHOLD_TICKS);
        assert_eq!(
            select_cursor_poll_interval(state.consecutive_idle_ticks()),
            IDLE_POLL_INTERVAL
        );

        // Remote pointer motion immediately resets idle backoff to 120Hz.
        let _ = state.on_notify_pointer_moved(
            Some((520, 500)),
            1,
            t0 + Duration::from_millis(400),
            bounds,
            None,
        );
        assert_eq!(state.consecutive_idle_ticks(), 0);
        assert_eq!(
            select_cursor_poll_interval(state.consecutive_idle_ticks()),
            ACTIVE_POLL_INTERVAL
        );
    }

    #[test]
    fn cursor_shape_encode_worker_encodes_off_thread_and_hits_bounded_lru_cache() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let worker = CursorShapeEncodeWorker::spawn(move || {
            let _ = ready_tx.send(());
        });

        let mut extract_calls = 0usize;
        let first = worker.lookup_or_submit(101, || {
            extract_calls += 1;
            Some(RawCursorBitmap {
                hcursor_raw: 101,
                rgba: vec![0xCCu8; 32 * 32 * 4],
                src_w: 32,
                src_h: 32,
                hot_x: 4,
                hot_y: 6,
            })
        });
        assert!(
            first.is_none(),
            "initial cache miss must not block on PNG encode"
        );
        assert_eq!(extract_calls, 1);

        // Wait for off-thread PNG encode to finish and notify.
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shape ready notification expected");

        // Subsequent lookup for hcursor_raw=101 hits LRU cache with zero extraction or encode.
        let cached = worker
            .lookup_or_submit(101, || {
                extract_calls += 1;
                None
            })
            .expect("cached shape expected");
        assert_eq!(extract_calls, 1);
        assert_eq!(
            (cached.width, cached.height, cached.hot_x, cached.hot_y),
            (32, 32, 4, 6)
        );
        assert_eq!(&cached.png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(cached.shape_hash, fnv1a64(&cached.png));

        // Cache miss on a second handle returns the previous cached shape immediately (no stall)
        // and encodes the new shape off-thread.
        let fallback = worker
            .lookup_or_submit(202, || {
                extract_calls += 1;
                Some(RawCursorBitmap {
                    hcursor_raw: 202,
                    rgba: vec![0x33u8; 16 * 16 * 4],
                    src_w: 16,
                    src_h: 16,
                    hot_x: 1,
                    hot_y: 2,
                })
            })
            .expect("fallback to latest cached shape expected");
        assert_eq!(fallback.shape_hash, cached.shape_hash);
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second shape ready notification expected");

        let cached2 = worker
            .lookup_or_submit(202, || {
                extract_calls += 1;
                None
            })
            .expect("second cached shape expected");
        assert_eq!(extract_calls, 2);
        assert_eq!((cached2.width, cached2.height), (16, 16));
        assert_ne!(cached2.shape_hash, cached.shape_hash);

        // Alternating back to 101 is still an instant LRU hit (zero re-extraction).
        let hit_again = worker
            .lookup_or_submit(101, || {
                extract_calls += 1;
                None
            })
            .expect("hcursor 101 must remain cached");
        assert_eq!(extract_calls, 2);
        assert_eq!(hit_again.shape_hash, cached.shape_hash);

        // Clearing cache on desktop epoch switch drops cached entries and forces re-extraction.
        worker.clear_cache();
        assert!(worker.latest_meta().is_none());
        let after_clear = worker.lookup_or_submit(101, || {
            extract_calls += 1;
            Some(RawCursorBitmap {
                hcursor_raw: 101,
                rgba: vec![0x99u8; 32 * 32 * 4],
                src_w: 32,
                src_h: 32,
                hot_x: 2,
                hot_y: 3,
            })
        });
        assert!(after_clear.is_none());
        assert_eq!(extract_calls, 3);
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("re-encoded shape ready notification expected");
        let recached = worker
            .lookup_or_submit(101, || {
                extract_calls += 1;
                None
            })
            .expect("re-encoded shape expected after clear_cache");
        assert_eq!(extract_calls, 3);
        assert_ne!(recached.shape_hash, cached.shape_hash);
        drop(worker);
    }
}
