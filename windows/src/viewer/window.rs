//! Native Win32 Desktop Viewer Window (`VelaDesktopViewerWindow`) running on a dedicated GUI
//! thread with a crisp DPI-aware native owner-drawn toolbar, borderless full-screen mode with
//! top-edge auto-hide HUD, child D3D11 SwapChain canvas, hardware remote `HCURSOR`, and
//! bidirectional Win32 clipboard sync.

use crate::viewer::client_conn::{
    DisconnectKind, SESSION_HANDOFF_RETRY_DELAYS_MS, is_session_handoff_disconnect,
};
use crate::viewer::input_map::{ViewerShortcut, match_viewer_shortcut};
use crate::viewer::renderer::VideoColorRange;
use crate::viewer::saved_hosts::{SavedHost, SavedHostsStore};
use crate::viewer::session_pool::{ViewerHostSlotState, ViewerSessionPool, ViewerSlotCommand};
use bytes::Bytes;
use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(any(windows, test))]
use std::sync::atomic::Ordering;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU32},
};
use std::time::{Duration, Instant};
use vela_protocol::{
    ControlMessage, DesktopStateKind, FastInputOp, FastInputPacket, InputEvent, MouseButton,
    POINTER_DELTA_FLAG_CUMULATIVE, POINTER_DELTA_FLAG_RAW_RELATIVE, StillFrameHeader, VideoCodec,
    VideoFrameHeader,
};
use vela_transport::playout_pacer::AdaptivePlayoutPacer;
use zeroize::Zeroizing;

/// Maximum queued video/still frames held by [`ViewerMediaQueue`] before non-blocking backpressure
/// drops stale/excess frames rather than blocking Tokio network worker threads.
pub const VIEWER_MEDIA_QUEUE_CAPACITY: usize = 32;

/// Outcome of pushing a [`VideoFrameHeader`] into [`ViewerMediaQueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaPushOutcome {
    Queued,
    DroppedDisposable,
    DroppedNeedsKeyframe,
    Closed,
}

/// Command consumed by the dedicated Viewer D3D11/MF media worker thread.
#[derive(Debug)]
pub enum ViewerMediaCmd {
    VideoFrame {
        conn_gen: u64,
        header: VideoFrameHeader,
        payload: Bytes,
        received_at: Instant,
    },
    StillFrame {
        conn_gen: u64,
        header: StillFrameHeader,
        payload: Bytes,
    },
    SetColorSpace {
        is_hdr_pq: bool,
        color_range: VideoColorRange,
    },
    Resize(u32, u32),
    /// Resets video decoder state across a fast session handoff WITHOUT clearing the D3D11
    /// swapchain to black so the last rendered frame remains visible until the new IDR arrives.
    SoftReconnect,
    Reset,
    Shutdown,
}

enum QueuedMediaItem {
    Video {
        conn_gen: u64,
        header: VideoFrameHeader,
        payload: Bytes,
        received_at: Instant,
    },
    Still {
        conn_gen: u64,
        header: StillFrameHeader,
        payload: Bytes,
    },
}

#[derive(Default)]
struct MediaQueueState {
    frames: VecDeque<QueuedMediaItem>,
    pending_resize: Option<(u32, u32)>,
    pending_color_space: Option<(bool, VideoColorRange)>,
    pending_soft_reconnect: bool,
    pending_reset: bool,
    shutdown: bool,
    shutdown_delivered: bool,
}

/// Bounded, strictly non-blocking media handoff queue from Tokio network tasks to the dedicated
/// D3D11/Media Foundation decode thread.
///
/// Producers (`push_video` / `push_still` / `send_resize` / `send_reset` / `send_shutdown`) NEVER
/// wait on the consumer thread: if the 32-frame queue saturates, fresh keyframes evict stale queued
/// frames, non-disposable frames evict disposable/still items or signal
/// [`MediaPushOutcome::DroppedNeedsKeyframe`] for IDR recovery, and Tokio worker threads remain
/// 100% responsive even if GPU decoding or SwapChain Present stalls.
#[derive(Clone)]
pub struct ViewerMediaQueue {
    inner: Arc<(Mutex<MediaQueueState>, Condvar)>,
}

impl Default for ViewerMediaQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewerMediaQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(MediaQueueState::default()), Condvar::new())),
        }
    }

    pub fn push_video(&self, header: VideoFrameHeader, payload: Bytes) -> MediaPushOutcome {
        self.push_video_for_gen(0, header, payload)
    }

    pub fn push_video_for_gen(
        &self,
        conn_gen: u64,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> MediaPushOutcome {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.shutdown {
            return MediaPushOutcome::Closed;
        }
        let received_at = Instant::now();
        if header.is_keyframe() {
            // Fresh IDR supersedes all older queued frames; evict backlog to minimize latency.
            g.frames.clear();
            g.frames.push_back(QueuedMediaItem::Video {
                conn_gen,
                header,
                payload,
                received_at,
            });
            cvar.notify_one();
            return MediaPushOutcome::Queued;
        }
        if g.frames.len() < VIEWER_MEDIA_QUEUE_CAPACITY {
            g.frames.push_back(QueuedMediaItem::Video {
                conn_gen,
                header,
                payload,
                received_at,
            });
            cvar.notify_one();
            return MediaPushOutcome::Queued;
        }
        if header.is_disposable() {
            return MediaPushOutcome::DroppedDisposable;
        }
        // Try evicting the oldest still or disposable video frame before dropping a reference frame.
        if let Some(evict_idx) = g.frames.iter().position(|item| match item {
            QueuedMediaItem::Still { .. } => true,
            QueuedMediaItem::Video { header: h, .. } => h.is_disposable() && !h.is_keyframe(),
        }) {
            g.frames.remove(evict_idx);
            g.frames.push_back(QueuedMediaItem::Video {
                conn_gen,
                header,
                payload,
                received_at,
            });
            cvar.notify_one();
            return MediaPushOutcome::Queued;
        }
        MediaPushOutcome::DroppedNeedsKeyframe
    }

    pub fn push_still(&self, header: StillFrameHeader, payload: Bytes) -> bool {
        self.push_still_for_gen(0, header, payload)
    }

    pub fn push_still_for_gen(
        &self,
        conn_gen: u64,
        header: StillFrameHeader,
        payload: Bytes,
    ) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.shutdown || g.frames.len() >= VIEWER_MEDIA_QUEUE_CAPACITY {
            return false;
        }
        g.frames.push_back(QueuedMediaItem::Still {
            conn_gen,
            header,
            payload,
        });
        cvar.notify_one();
        true
    }

    pub fn send_resize(&self, width: u32, height: u32) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.shutdown {
            g.pending_resize = Some((width, height));
            cvar.notify_one();
        }
    }

    pub fn send_color_space(&self, is_hdr_pq: bool, color_range: VideoColorRange) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.shutdown {
            g.pending_color_space = Some((is_hdr_pq, color_range));
            cvar.notify_one();
        }
    }

    pub fn send_soft_reconnect(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.shutdown {
            g.frames.clear();
            g.pending_soft_reconnect = true;
            cvar.notify_one();
        }
    }

    pub fn send_reset(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.shutdown {
            g.frames.clear();
            g.pending_color_space = None;
            g.pending_soft_reconnect = false;
            g.pending_reset = true;
            cvar.notify_one();
        }
    }

    pub fn send_shutdown(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.shutdown = true;
        g.frames.clear();
        cvar.notify_all();
    }

    pub fn queued_len(&self) -> usize {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frames
            .len()
    }

    /// Waits for up to `delay` to pace a bursty decoded frame while waking immediately on
    /// `Reset`, `Shutdown`, or `Resize`. Returns `false` if interrupted by `Reset` or `Shutdown`
    /// (signaling that the caller should skip presenting the now-obsolete frame).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn wait_pacing_interruptible(&self, delay: Duration) -> bool {
        if delay.is_zero() {
            return true;
        }
        let deadline = Instant::now() + delay;
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if g.shutdown || g.pending_reset {
                return false;
            }
            if g.pending_resize.is_some() {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return true;
            };
            if remaining.is_zero() {
                return true;
            }
            let (next_g, timeout) = cvar
                .wait_timeout(g, remaining)
                .unwrap_or_else(|e| e.into_inner());
            g = next_g;
            if timeout.timed_out() {
                return !(g.shutdown || g.pending_reset);
            }
        }
    }

    pub fn recv(&self) -> Option<ViewerMediaCmd> {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if g.shutdown {
                if g.shutdown_delivered {
                    return None;
                }
                g.shutdown_delivered = true;
                return Some(ViewerMediaCmd::Shutdown);
            }
            if g.pending_reset {
                g.pending_reset = false;
                g.pending_soft_reconnect = false;
                return Some(ViewerMediaCmd::Reset);
            }
            if g.pending_soft_reconnect {
                g.pending_soft_reconnect = false;
                return Some(ViewerMediaCmd::SoftReconnect);
            }
            if let Some((w, h)) = g.pending_resize.take() {
                return Some(ViewerMediaCmd::Resize(w, h));
            }
            if let Some((is_hdr_pq, color_range)) = g.pending_color_space.take() {
                return Some(ViewerMediaCmd::SetColorSpace {
                    is_hdr_pq,
                    color_range,
                });
            }
            if let Some(item) = g.frames.pop_front() {
                return Some(match item {
                    QueuedMediaItem::Video {
                        conn_gen,
                        header,
                        payload,
                        received_at,
                    } => ViewerMediaCmd::VideoFrame {
                        conn_gen,
                        header,
                        payload,
                        received_at,
                    },
                    QueuedMediaItem::Still {
                        conn_gen,
                        header,
                        payload,
                    } => ViewerMediaCmd::StillFrame {
                        conn_gen,
                        header,
                        payload,
                    },
                });
            }
            g = cvar.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Telemetry emitted from the media worker to the GUI thread via `WM_VIEWER_MEDIA_STATS`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct MediaStatsMsg {
    conn_gen: u64,
    fps: u32,
    width: u32,
    height: u32,
    codec_label: &'static str,
    hw_accel: bool,
}

/// Pure-Rust state tracked by the media worker thread (negotiated HDR PQ flag, anchor fencing,
/// and first-frame reporting for both live VideoFrames and lock-screen StillFrames).
#[cfg_attr(not(windows), allow(dead_code))]
struct MediaWorkerState {
    is_hdr_pq: bool,
    color_range: VideoColorRange,
    frame_count: u32,
    first_frame_reported: bool,
    last_stats: Instant,
    latest_anchor: (u32, u32),
}

#[cfg_attr(not(windows), allow(dead_code))]
impl MediaWorkerState {
    fn new(now: Instant) -> Self {
        Self {
            is_hdr_pq: false,
            color_range: VideoColorRange::Limited,
            frame_count: 0,
            first_frame_reported: false,
            last_stats: now,
            latest_anchor: (0, 0),
        }
    }

    fn on_reset(&mut self, now: Instant) {
        self.is_hdr_pq = false;
        self.color_range = VideoColorRange::Limited;
        self.frame_count = 0;
        self.first_frame_reported = false;
        self.last_stats = now;
        self.latest_anchor = (0, 0);
    }

    fn on_set_color_space(&mut self, is_hdr_pq: bool, color_range: VideoColorRange) {
        self.is_hdr_pq = is_hdr_pq;
        self.color_range = color_range;
    }

    fn is_hdr_pq(&self) -> bool {
        self.is_hdr_pq
    }

    fn color_range(&self) -> VideoColorRange {
        self.color_range
    }

    fn should_accept_still(&self, gop_id: u32, frame_id: u32) -> bool {
        !(self.latest_anchor.0 > gop_id
            || (self.latest_anchor.0 == gop_id && self.latest_anchor.1 > frame_id))
    }

    fn on_still_presented(
        &mut self,
        conn_gen: u64,
        width: u32,
        height: u32,
        now: Instant,
    ) -> Option<MediaStatsMsg> {
        if width == 0 || height == 0 {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last_stats);
        if !self.first_frame_reported || elapsed >= Duration::from_millis(500) {
            self.first_frame_reported = true;
            self.last_stats = now;
            return Some(MediaStatsMsg {
                conn_gen,
                fps: self.frame_count,
                width,
                height,
                codec_label: "Still",
                hw_accel: false,
            });
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn on_video_presented(
        &mut self,
        conn_gen: u64,
        gop_id: u32,
        frame_id: u32,
        width: u32,
        height: u32,
        codec: VideoCodec,
        hw_accel: bool,
        now: Instant,
    ) -> Option<MediaStatsMsg> {
        self.latest_anchor = (gop_id, frame_id);
        self.frame_count += 1;
        let elapsed = now.saturating_duration_since(self.last_stats);
        if !self.first_frame_reported || elapsed >= Duration::from_millis(500) {
            let fps = if !self.first_frame_reported {
                self.first_frame_reported = true;
                self.frame_count.max(1)
            } else {
                let secs = elapsed.as_secs_f64().max(0.001);
                ((f64::from(self.frame_count) / secs).round() as u32).clamp(1, 240)
            };
            self.frame_count = 0;
            self.last_stats = now;
            let codec_label = match codec {
                VideoCodec::Hevc => "HEVC",
                VideoCodec::H264 => "H.264",
            };
            return Some(MediaStatsMsg {
                conn_gen,
                fps,
                width,
                height,
                codec_label,
                hw_accel,
            });
        }
        None
    }
}

/// Maximum bounded wait for a single paced decoded frame so the media worker remains
/// immediately responsive to resize/reset/shutdown commands even on extreme 5G fades.
#[cfg_attr(not(windows), allow(dead_code))]
const VIEWER_PLAYOUT_MAX_WAIT_MS: u64 = 35;

/// Playout presentation decision produced by [`evaluate_viewer_playout_step`] for an
/// already-decoded video frame (never drops undecoded reference P-frames).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum ViewerPlayoutAction {
    PresentNow,
    WaitAndPresent(Duration),
    DropStaleDisplayFrame,
}

/// Evaluates [`AdaptivePlayoutPacer`] for an already-decoded display frame.
///
/// - On clean LAN/USB links (`peak_jitter < 4ms`), `compute_render_timestamp_ns` returns `None`,
///   yielding `PresentNow` with 0.0ms added latency.
/// - On jittery 5G/Wi-Fi links where multiple frames arrive in a micro-burst, spaces presentation
///   smoothly via `WaitAndPresent(delay)` capped at [`VIEWER_PLAYOUT_MAX_WAIT_MS`].
/// - If a decoded display frame is already stale behind a queued backlog (`> 2` frames), skips
///   `Present` via `DropStaleDisplayFrame` while preserving the decoder's DPB reference chain.
#[cfg_attr(not(windows), allow(dead_code))]
fn evaluate_viewer_playout_step(
    pacer: &mut AdaptivePlayoutPacer,
    pts_us: u64,
    received_at: Instant,
    now: Instant,
    origin: Instant,
    queued_backlog_frames: usize,
) -> ViewerPlayoutAction {
    let now_ns = now
        .saturating_duration_since(origin)
        .as_nanos()
        .min(u128::from(i64::MAX as u64)) as i64;
    let fallback_fps = pacer.estimated_cadence_fps();
    let render_ts_ns = pacer.compute_render_timestamp_ns(now_ns, pts_us, fallback_fps);
    let frame_age_ms = now
        .saturating_duration_since(received_at)
        .as_millis()
        .min(u128::from(u32::MAX)) as u32;
    if pacer.should_drop_stale_decoded_frame(queued_backlog_frames, frame_age_ms) {
        return ViewerPlayoutAction::DropStaleDisplayFrame;
    }
    if let Some(target_ns) = render_ts_ns {
        let wait_ns = target_ns.saturating_sub(now_ns);
        if wait_ns > 0 {
            let capped = Duration::from_nanos(wait_ns as u64)
                .min(Duration::from_millis(VIEWER_PLAYOUT_MAX_WAIT_MS));
            return ViewerPlayoutAction::WaitAndPresent(capped);
        }
    }
    ViewerPlayoutAction::PresentNow
}

/// OS timer transition requested by [`OnDemandPointerTimer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum PointerTimerAction {
    NoChange,
    Arm,
    Disarm,
}

/// Tracks whether the 8ms pointer-coalescing Win32 timer needs to be armed.
///
/// Unlike an always-on 125Hz `SetTimer(8)` that burns CPU wakeups while idle, this arms the timer
/// ONLY while a coalesced pointer move is pending and disarms it immediately on flush, clear,
/// focus loss, or disconnect (surviving early OS timer ticks while a move is still pending).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct OnDemandPointerTimer {
    armed: bool,
    pending: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl OnDemandPointerTimer {
    #[cfg(test)]
    fn is_armed(&self) -> bool {
        self.armed
    }

    fn on_push_result(&mut self, sent_immediately: bool) -> PointerTimerAction {
        if sent_immediately {
            self.pending = false;
            if self.armed {
                self.armed = false;
                PointerTimerAction::Disarm
            } else {
                PointerTimerAction::NoChange
            }
        } else {
            self.pending = true;
            if !self.armed {
                self.armed = true;
                PointerTimerAction::Arm
            } else {
                PointerTimerAction::NoChange
            }
        }
    }

    fn on_flush_or_clear(&mut self) -> PointerTimerAction {
        self.pending = false;
        if self.armed {
            self.armed = false;
            PointerTimerAction::Disarm
        } else {
            PointerTimerAction::NoChange
        }
    }

    fn on_timer_tick(&mut self, flushed: bool) -> PointerTimerAction {
        if flushed || !self.pending {
            self.pending = false;
            if self.armed {
                self.armed = false;
                PointerTimerAction::Disarm
            } else {
                PointerTimerAction::NoChange
            }
        } else {
            // Early Win32 timer wakeup before min_interval elapsed: remain armed until flushed.
            PointerTimerAction::NoChange
        }
    }
}

/// FastInput scroll `flags` byte matching macOS `VelaScrollPhase.fromFastInputFlag` and Android
/// `VelaNativeClient.sendFastScroll`: `0 = Changed`, `1 = Momentum`, `2 = Ended`, `3 = Began`.
#[cfg_attr(not(windows), allow(dead_code))]
const FAST_SCROLL_FLAG_CHANGED: u8 = 0;
#[cfg_attr(not(windows), allow(dead_code))]
const FAST_SCROLL_FLAG_ENDED: u8 = 2;
#[cfg_attr(not(windows), allow(dead_code))]
const FAST_SCROLL_FLAG_BEGAN: u8 = 3;
/// Idle timeout (ms) after the last `WM_MOUSEWHEEL`/`WM_MOUSEHWHEEL` notch before emitting
/// `ScrollPhase::Ended`.
#[cfg_attr(not(windows), allow(dead_code))]
const SCROLL_IDLE_END_MS: u32 = 120;

/// Synthesizes explicit `ScrollPhase::Began -> Changed -> Ended` lifecycle flags for discrete
/// Windows mouse wheels and precision touchpads over `FastInputOp::Scroll`.
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct ScrollPhaseTracker {
    active: bool,
    last_norm: (f32, f32),
    last_event: Option<Instant>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ScrollPhaseTracker {
    fn on_wheel(
        &mut self,
        x_norm: f32,
        y_norm: f32,
        dx: f32,
        dy: f32,
        now: Instant,
    ) -> FastInputPacket {
        let idle_elapsed = self.last_event.is_none_or(|prev| {
            now.saturating_duration_since(prev)
                >= Duration::from_millis(u64::from(SCROLL_IDLE_END_MS))
        });
        let flags = if !self.active || idle_elapsed {
            self.active = true;
            FAST_SCROLL_FLAG_BEGAN
        } else {
            FAST_SCROLL_FLAG_CHANGED
        };
        self.last_norm = (x_norm, y_norm);
        self.last_event = Some(now);
        FastInputPacket {
            op: FastInputOp::Scroll as u8,
            flags,
            aux: 0,
            f0: x_norm,
            f1: y_norm,
            f2: dx,
            f3: dy,
            f4: 0.0,
        }
    }

    fn end_if_active(&mut self) -> Option<FastInputPacket> {
        if !self.active {
            return None;
        }
        self.active = false;
        self.last_event = None;
        let (x_norm, y_norm) = self.last_norm;
        Some(FastInputPacket {
            op: FastInputOp::Scroll as u8,
            flags: FAST_SCROLL_FLAG_ENDED,
            aux: 0,
            f0: x_norm,
            f1: y_norm,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        })
    }

    fn clear_without_emitting(&mut self) {
        self.active = false;
        self.last_event = None;
    }
}

/// OS raw-mouse transition requested by [`RawMouseCaptureController`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum RawMouseTransition {
    NoChange,
    Enter,
    Exit,
}

/// Opt-in shortcut (`Ctrl+Alt+M`) toggling raw relative mouse capture for FPS / 3D / hidden-cursor
/// remote apps without colliding with `F11`, `Ctrl+Alt+F`, `Ctrl+Alt+1..4`, or `Ctrl+Alt+Tab`.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_raw_mouse_toggle_shortcut(
    vk_code: u16,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
) -> bool {
    ctrl && alt && !shift && !win && vk_code == u16::from(b'M')
}

/// State machine for opt-in `WM_INPUT` raw relative mouse capture (FPS / cursor-hidden mode).
///
/// - Defaults strictly to opted-out (`opted_in == false`) so normal desktop sessions never clip
///   or hide the user's local mouse cursor unexpectedly.
/// - Emits lossless cumulative [`FastInputOp::PointerDelta`] packets tagged with
///   [`POINTER_DELTA_FLAG_RAW_RELATIVE`] | [`POINTER_DELTA_FLAG_CUMULATIVE`] and a non-zero
///   wrapping `u16` sequence number compatible with `vela_protocol::PointerDeltaCumTracker`.
/// - Strictly releases OS capture on `WM_KILLFOCUS`, `WM_ACTIVATEAPP(false)` (Alt+Tab),
///   `WM_CAPTURECHANGED`, `WM_CLOSE`/`WM_DESTROY`, disconnect, and host tab switch.
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct RawMouseCaptureController {
    opted_in: bool,
    active: bool,
    remote_cursor_hidden: bool,
    seq: u16,
    cum_dx: f32,
    cum_dy: f32,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl RawMouseCaptureController {
    fn is_opted_in(&self) -> bool {
        self.opted_in
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn reset_delta_counters(&mut self) {
        self.seq = 0;
        self.cum_dx = 0.0;
        self.cum_dy = 0.0;
    }

    fn toggle_opt_in(&mut self, can_capture_now: bool) -> RawMouseTransition {
        self.set_opted_in(!self.opted_in, can_capture_now)
    }

    fn set_opted_in(&mut self, opted_in: bool, can_capture_now: bool) -> RawMouseTransition {
        self.opted_in = opted_in;
        if opted_in {
            if can_capture_now && !self.active {
                self.active = true;
                RawMouseTransition::Enter
            } else {
                RawMouseTransition::NoChange
            }
        } else if self.active {
            self.active = false;
            RawMouseTransition::Exit
        } else {
            RawMouseTransition::NoChange
        }
    }

    fn on_remote_cursor_visibility(
        &mut self,
        visible: bool,
        can_capture_now: bool,
    ) -> RawMouseTransition {
        self.remote_cursor_hidden = !visible;
        if self.opted_in && self.remote_cursor_hidden && can_capture_now && !self.active {
            self.active = true;
            return RawMouseTransition::Enter;
        }
        RawMouseTransition::NoChange
    }

    fn on_focus_gained(&mut self, can_capture_now: bool) -> RawMouseTransition {
        if self.opted_in && self.remote_cursor_hidden && can_capture_now && !self.active {
            self.active = true;
            return RawMouseTransition::Enter;
        }
        RawMouseTransition::NoChange
    }

    fn rollback_enter(&mut self) {
        self.active = false;
    }

    fn force_release(&mut self, clear_opt_in: bool) -> RawMouseTransition {
        if clear_opt_in {
            self.opted_in = false;
            self.remote_cursor_hidden = false;
            self.reset_delta_counters();
        }
        if self.active {
            self.active = false;
            RawMouseTransition::Exit
        } else {
            RawMouseTransition::NoChange
        }
    }

    fn on_relative_delta(&mut self, dx: i32, dy: i32) -> Option<FastInputPacket> {
        if !self.active || (dx == 0 && dy == 0) {
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        let fdx = dx as f32;
        let fdy = dy as f32;
        let next_x = self.cum_dx + fdx;
        let next_y = self.cum_dy + fdy;
        if next_x.is_finite() && next_y.is_finite() {
            self.cum_dx = next_x;
            self.cum_dy = next_y;
        } else {
            self.cum_dx = fdx;
            self.cum_dy = fdy;
        }
        Some(FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE,
            aux: self.seq,
            f0: fdx,
            f1: fdy,
            f2: self.cum_dx,
            f3: self.cum_dy,
            f4: 0.0,
        })
    }
}

/// Predicate governing whether `canvas_hwnd` is visible (`SW_SHOW`) vs hidden behind status UI.
///
/// Preserves `SW_SHOW` across `"session handoff"` / `"server shutdown (code 0)"` auto-reconnects
/// (`is_handoff_reconnecting`) so the last rendered frame stays intact without black flicker.
#[cfg_attr(not(windows), allow(dead_code))]
fn should_show_viewer_canvas(slot: Option<&ViewerHostSlotState>) -> bool {
    slot.is_some_and(|s| {
        s.has_received_first_frame && (s.is_connected || s.is_handoff_reconnecting)
    })
}

/// Tracks locally held remote keys and mouse buttons for the currently active host slot, ensuring
/// `ReleaseCapture` runs ONLY when zero buttons remain held and every held key/button can be
/// flushed strictly to the outgoing slot handle BEFORE active-slot mutations.
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct HeldRemoteInputState {
    keys: HashSet<u16>,
    buttons: [bool; 3],
    capture_active: bool,
    last_pointer_norm: (f32, f32),
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Default for HeldRemoteInputState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl HeldRemoteInputState {
    fn new() -> Self {
        Self {
            keys: HashSet::new(),
            buttons: [false; 3],
            capture_active: false,
            last_pointer_norm: (0.5, 0.5),
        }
    }

    fn button_index(button: MouseButton) -> usize {
        match button {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
        }
    }

    fn index_button(idx: usize) -> MouseButton {
        match idx {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            _ => MouseButton::Middle,
        }
    }

    fn is_modifier_mac_keycode(code: u16) -> bool {
        matches!(code, 54..=63)
    }

    fn on_pointer_move(&mut self, x_norm: f32, y_norm: f32) {
        self.last_pointer_norm = (x_norm, y_norm);
    }

    fn on_key_down(&mut self, mac_keycode: u16) {
        self.keys.insert(mac_keycode);
    }

    fn on_key_up(&mut self, mac_keycode: u16) {
        self.keys.remove(&mac_keycode);
    }

    fn on_button_down(&mut self, button: MouseButton, x_norm: f32, y_norm: f32) {
        self.last_pointer_norm = (x_norm, y_norm);
        self.buttons[Self::button_index(button)] = true;
        self.capture_active = true;
    }

    /// Records a mouse button release and returns `true` ONLY when mouse capture was active and
    /// zero mouse buttons remain held (so `ReleaseCapture` is never called while another button is
    /// still pressed).
    fn on_button_up(&mut self, button: MouseButton, x_norm: f32, y_norm: f32) -> bool {
        self.last_pointer_norm = (x_norm, y_norm);
        self.buttons[Self::button_index(button)] = false;
        if self.capture_active && !self.any_button_held() {
            self.capture_active = false;
            true
        } else {
            false
        }
    }

    fn any_button_held(&self) -> bool {
        self.buttons.iter().any(|&b| b)
    }

    fn clear_without_emitting(&mut self) {
        self.keys.clear();
        self.buttons = [false; 3];
        self.capture_active = false;
    }

    /// Drains all held mouse buttons and keys into synthetic release events (mouse buttons first,
    /// then non-modifier keys, then modifier keys) and returns `(events, had_capture)`.
    fn drain_release_events(&mut self) -> (Vec<InputEvent>, bool) {
        let mut events = Vec::new();
        let (x_norm, y_norm) = self.last_pointer_norm;
        for (idx, held) in self.buttons.iter_mut().enumerate() {
            if *held {
                *held = false;
                events.push(InputEvent::PointerButton {
                    x_norm,
                    y_norm,
                    button: Self::index_button(idx),
                    down: false,
                    use_current_pos: true,
                });
            }
        }
        let mut regular = Vec::new();
        let mut modifiers = Vec::new();
        for code in self.keys.drain() {
            if Self::is_modifier_mac_keycode(code) {
                modifiers.push(code);
            } else {
                regular.push(code);
            }
        }
        regular.sort_unstable();
        modifiers.sort_unstable();
        for mac_keycode in regular.into_iter().chain(modifiers) {
            events.push(InputEvent::Key {
                mac_keycode,
                modifiers: 0,
                down: false,
            });
        }
        let had_capture = self.capture_active;
        self.capture_active = false;
        (events, had_capture)
    }
}

/// Flushes held input strictly to the outgoing slot handle BEFORE any pool active-slot mutation.
#[cfg_attr(not(windows), allow(dead_code))]
fn flush_held_input_to_outgoing_slot<F>(
    held: &mut HeldRemoteInputState,
    outgoing_slot_id: Option<&str>,
    mut send_to_slot: F,
) -> bool
where
    F: FnMut(&str, InputEvent),
{
    let (events, had_capture) = held.drain_release_events();
    if let Some(slot_id) = outgoing_slot_id {
        for ev in events {
            send_to_slot(slot_id, ev);
        }
    }
    had_capture
}

/// Returns `true` when Windows Desktop Viewer can unlock a locked / pre-logon remote host over QUIC
/// (`UnlockSessionRequest` on v0.8.3+ Windows AND macOS hosts, or `TextCommit` on legacy Windows).
pub fn is_remote_lock_live_unlock_available(
    _host_os: &str,
    screen_sharing_available: bool,
) -> bool {
    screen_sharing_available
}

/// Builds the pair of `ControlMessage::Input(InputEvent::Key)` frames forwarding a bare `F11`
/// keystroke to the remote host (since local bare `F11` toggles Desktop Viewer fullscreen).
pub fn build_remote_f11_messages() -> [ControlMessage; 2] {
    let mac_keycode =
        crate::viewer::input_map::vk_to_mac_keycode(crate::keymap::vk::F11, false).unwrap_or(103);
    [
        ControlMessage::Input(InputEvent::Key {
            mac_keycode,
            modifiers: 0,
            down: true,
        }),
        ControlMessage::Input(InputEvent::Key {
            mac_keycode,
            modifiers: 0,
            down: false,
        }),
    ]
}

/// Builds the pair of `ControlMessage::Input(InputEvent::Key)` frames representing a one-click
/// `Ctrl+Alt+Del` (`SendSAS`) chord for Windows hosts.
pub fn build_ctrl_alt_del_messages() -> [ControlMessage; 2] {
    let modifiers = crate::keymap::mac_modifiers::CONTROL | crate::keymap::mac_modifiers::OPTION;
    let mac_keycode = crate::lock_screen::MAC_KEYCODE_FORWARD_DELETE;
    [
        ControlMessage::Input(InputEvent::Key {
            mac_keycode,
            modifiers,
            down: true,
        }),
        ControlMessage::Input(InputEvent::Key {
            mac_keycode,
            modifiers,
            down: false,
        }),
    ]
}

/// Formats the honest lock-screen status text shown in the Desktop Viewer toolbar/overlay.
pub fn format_remote_lock_banner_text(
    host_os: &str,
    screen_sharing_available: bool,
    zh: bool,
) -> String {
    if is_remote_lock_live_unlock_available(host_os, screen_sharing_available) {
        if zh {
            "远程已锁屏 · 可在上方解锁栏输密码解锁".to_string()
        } else {
            "Locked · Enter password in Unlock Bar".to_string()
        }
    } else if host_os.trim().eq_ignore_ascii_case("macos") {
        if zh {
            "请先在远程 Mac 开启屏幕共享".to_string()
        } else {
            "Enable Screen Sharing on remote Mac first".to_string()
        }
    } else if zh {
        "远程已锁屏 · 请在远程电脑本地解锁".to_string()
    } else {
        "Remote locked · Unlock on host".to_string()
    }
}

/// Inline focus field inside the Viewer compact Unlock Bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnlockBarFocusField {
    #[default]
    None,
    Username,
    Password,
}

static NEXT_VIEWER_UNLOCK_REQ_ID: AtomicU32 = AtomicU32::new(1);

fn next_unlock_request_id() -> u32 {
    NEXT_VIEWER_UNLOCK_REQ_ID
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .max(1)
}

/// Per-slot desktop state (`DesktopStateV2` + legacy `ScreenLockState`) and compact inline Unlock
/// Bar state tracked in `ViewerState` and unit-tested across Windows + macOS hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerLockUiState {
    pub desktop_state: DesktopStateKind,
    pub locked: bool,
    pub screen_sharing_available: bool,
    pub remote_lock_unlock_available: bool,
    pub can_send_sas: bool,
    pub peer_supports_ext_v2: bool,
    pub suggested_username: String,
    pub username_input: String,
    pub username_dirty: bool,
    pub password_input: Zeroizing<String>,
    pub focused_field: UnlockBarFocusField,
    pub unlock_in_flight_req_id: Option<u32>,
    windows_unlock: Option<(u32, crate::viewer::client_conn::SendReceipt)>,
    pub feedback_message: Option<String>,
    pub feedback_is_error: bool,
}

impl Default for ViewerLockUiState {
    fn default() -> Self {
        Self {
            desktop_state: DesktopStateKind::Interactive,
            locked: false,
            screen_sharing_available: false,
            remote_lock_unlock_available: false,
            can_send_sas: false,
            peer_supports_ext_v2: false,
            suggested_username: String::new(),
            username_input: String::new(),
            username_dirty: false,
            password_input: Zeroizing::new(String::new()),
            focused_field: UnlockBarFocusField::None,
            unlock_in_flight_req_id: None,
            windows_unlock: None,
            feedback_message: None,
            feedback_is_error: false,
        }
    }
}

impl ViewerLockUiState {
    pub fn clear_secrets(&mut self) {
        self.password_input.clear();
        self.unlock_in_flight_req_id = None;
    }

    fn sync_suggested_username(&mut self, suggested: &str) {
        let trimmed = suggested.trim();
        if !trimmed.is_empty() {
            self.suggested_username = trimmed.to_string();
            if !self.username_dirty && self.username_input.is_empty() {
                self.username_input = trimmed.to_string();
            }
        }
    }

    fn ensure_default_focus_when_unlockable(&mut self, host_os: &str) {
        if !self.should_show_unlock_bar(host_os) {
            self.focused_field = UnlockBarFocusField::None;
            return;
        }
        if self.focused_field == UnlockBarFocusField::None && self.remote_lock_unlock_available {
            if (host_os.trim().eq_ignore_ascii_case("macos")
                || self.desktop_state == DesktopStateKind::PreLogon)
                && self.username_input.trim().is_empty()
            {
                self.focused_field = UnlockBarFocusField::Username;
            } else {
                self.focused_field = UnlockBarFocusField::Password;
            }
        }
    }

    pub fn should_show_unlock_bar(&self, host_os: &str) -> bool {
        matches!(
            self.desktop_state,
            DesktopStateKind::PreLogon | DesktopStateKind::Locked
        ) && (self.remote_lock_unlock_available || self.should_show_sas_button(host_os))
    }

    pub fn should_show_sas_button(&self, host_os: &str) -> bool {
        host_os.trim().eq_ignore_ascii_case("windows")
            && (self.can_send_sas || self.screen_sharing_available)
            && matches!(
                self.desktop_state,
                DesktopStateKind::PreLogon
                    | DesktopStateKind::Locked
                    | DesktopStateKind::SecurePrompt
            )
    }

    pub fn is_secure_prompt(&self) -> bool {
        self.desktop_state == DesktopStateKind::SecurePrompt
    }

    pub fn is_access_denied(&self) -> bool {
        self.desktop_state == DesktopStateKind::AccessDenied
    }

    pub fn apply_screen_lock(
        &mut self,
        host_os: &str,
        locked: bool,
        screen_sharing_available: bool,
    ) {
        self.apply_screen_lock_with_user(host_os, locked, screen_sharing_available, "");
    }

    pub fn apply_screen_lock_with_user(
        &mut self,
        host_os: &str,
        locked: bool,
        screen_sharing_available: bool,
        suggested_username: &str,
    ) {
        self.sync_suggested_username(suggested_username);
        if self.peer_supports_ext_v2 {
            return;
        }
        if !locked {
            self.desktop_state = DesktopStateKind::Interactive;
            self.locked = false;
            self.screen_sharing_available = false;
            self.remote_lock_unlock_available = false;
            self.can_send_sas = false;
            self.focused_field = UnlockBarFocusField::None;
            self.feedback_message = None;
            self.feedback_is_error = false;
            self.clear_secrets();
            return;
        }
        self.locked = true;
        self.screen_sharing_available = screen_sharing_available;
        if host_os.trim().eq_ignore_ascii_case("macos") && !screen_sharing_available {
            self.desktop_state = DesktopStateKind::AccessDenied;
            self.remote_lock_unlock_available = false;
            self.can_send_sas = false;
        } else {
            self.desktop_state = DesktopStateKind::Locked;
            self.remote_lock_unlock_available =
                is_remote_lock_live_unlock_available(host_os, screen_sharing_available);
            self.can_send_sas =
                host_os.trim().eq_ignore_ascii_case("windows") && screen_sharing_available;
        }
        self.ensure_default_focus_when_unlockable(host_os);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_desktop_state_v2(
        &mut self,
        host_os: &str,
        state: DesktopStateKind,
        can_capture_secure_desktop: bool,
        can_send_sas: bool,
        suggested_username: &str,
    ) {
        self.peer_supports_ext_v2 = true;
        self.sync_suggested_username(suggested_username);
        self.desktop_state = state;
        self.can_send_sas = can_send_sas;
        match state {
            DesktopStateKind::Interactive => {
                self.locked = false;
                self.screen_sharing_available = false;
                self.remote_lock_unlock_available = false;
                self.focused_field = UnlockBarFocusField::None;
                self.feedback_message = None;
                self.feedback_is_error = false;
                self.clear_secrets();
            }
            DesktopStateKind::PreLogon | DesktopStateKind::Locked => {
                self.locked = true;
                self.screen_sharing_available = can_capture_secure_desktop;
                self.remote_lock_unlock_available =
                    is_remote_lock_live_unlock_available(host_os, can_capture_secure_desktop);
                self.ensure_default_focus_when_unlockable(host_os);
            }
            DesktopStateKind::AccessDenied => {
                self.windows_unlock = None;
                self.locked = true;
                self.screen_sharing_available = false;
                self.remote_lock_unlock_available = false;
                self.focused_field = UnlockBarFocusField::None;
                self.clear_secrets();
            }
            DesktopStateKind::SecurePrompt => {
                self.locked = false;
                self.screen_sharing_available = can_capture_secure_desktop;
                self.remote_lock_unlock_available = false;
                self.focused_field = UnlockBarFocusField::None;
                self.feedback_message = None;
                self.feedback_is_error = false;
                self.clear_secrets();
            }
            DesktopStateKind::Transitioning => {
                self.focused_field = UnlockBarFocusField::None;
            }
        }
    }

    pub fn apply_unlock_response(
        &mut self,
        request_id: u32,
        accepted: bool,
        error_code: Option<&str>,
        message: &str,
        zh: bool,
    ) {
        if !accepted
            && self
                .windows_unlock
                .as_ref()
                .is_some_and(|(id, _)| *id == request_id)
        {
            self.windows_unlock = None;
        }
        if self.unlock_in_flight_req_id == Some(request_id)
            || self.unlock_in_flight_req_id.is_none()
        {
            self.unlock_in_flight_req_id = None;
        }
        if accepted {
            self.feedback_is_error = false;
            self.feedback_message = Some(if zh {
                "正在验证解锁…".to_string()
            } else {
                "Verifying unlock…".to_string()
            });
        } else {
            self.feedback_is_error = true;
            let fallback = match error_code {
                Some(code) if !code.is_empty() => {
                    if zh {
                        format!("解锁失败 ({code})")
                    } else {
                        format!("Unlock failed ({code})")
                    }
                }
                _ => {
                    if zh {
                        "解锁被拒绝，请重试".to_string()
                    } else {
                        "Unlock rejected; please retry".to_string()
                    }
                }
            };
            let trimmed = message.trim();
            self.feedback_message = Some(if trimmed.is_empty() {
                fallback
            } else {
                trimmed.to_string()
            });
            if self.remote_lock_unlock_available {
                self.focused_field = UnlockBarFocusField::Password;
            }
        }
    }

    pub fn refresh_host_os(&mut self, host_os: &str) {
        if !host_os.trim().eq_ignore_ascii_case("windows") {
            self.windows_unlock = None;
        }
        if self.desktop_state == DesktopStateKind::Locked
            && !self.peer_supports_ext_v2
            && host_os.trim().eq_ignore_ascii_case("macos")
            && !self.screen_sharing_available
        {
            self.desktop_state = DesktopStateKind::AccessDenied;
        }
        self.remote_lock_unlock_available =
            matches!(
                self.desktop_state,
                DesktopStateKind::PreLogon | DesktopStateKind::Locked
            ) && is_remote_lock_live_unlock_available(host_os, self.screen_sharing_available);
        if !self.peer_supports_ext_v2 {
            self.can_send_sas =
                host_os.trim().eq_ignore_ascii_case("windows") && self.screen_sharing_available;
        }
        self.ensure_default_focus_when_unlockable(host_os);
    }

    pub fn push_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        match self.focused_field {
            UnlockBarFocusField::None => false,
            UnlockBarFocusField::Username => {
                if self.username_input.chars().count() < 128 {
                    self.username_input.push(ch);
                    self.username_dirty = true;
                    self.feedback_message = None;
                    true
                } else {
                    false
                }
            }
            UnlockBarFocusField::Password => {
                if self.password_input.chars().count() < 256 {
                    self.password_input.push(ch);
                    self.feedback_message = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn push_text(&mut self, text: &str) -> bool {
        let mut changed = false;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if self.push_char(ch) {
                changed = true;
            }
        }
        changed
    }

    pub fn backspace(&mut self) -> bool {
        match self.focused_field {
            UnlockBarFocusField::None => false,
            UnlockBarFocusField::Username => {
                let popped = self.username_input.pop().is_some();
                if popped {
                    self.username_dirty = true;
                    self.feedback_message = None;
                }
                popped
            }
            UnlockBarFocusField::Password => {
                let popped = self.password_input.pop().is_some();
                if popped {
                    self.feedback_message = None;
                }
                popped
            }
        }
    }

    pub fn toggle_focus_field(&mut self) {
        self.focused_field = match self.focused_field {
            UnlockBarFocusField::Username => UnlockBarFocusField::Password,
            UnlockBarFocusField::Password | UnlockBarFocusField::None => {
                UnlockBarFocusField::Username
            }
        };
    }

    pub fn build_submit_unlock_message(&mut self, host_os: &str) -> Option<ControlMessage> {
        if !self.remote_lock_unlock_available || self.password_input.is_empty() {
            return None;
        }
        let secret_zeroizing = Zeroizing::new(self.password_input.as_str().to_string());
        self.password_input.clear();
        self.feedback_message = None;
        self.feedback_is_error = false;

        if self.peer_supports_ext_v2 || host_os.trim().eq_ignore_ascii_case("macos") {
            let req_id = next_unlock_request_id();
            self.unlock_in_flight_req_id = Some(req_id);
            let username = if self.username_input.trim().is_empty() {
                self.suggested_username.trim().to_string()
            } else {
                self.username_input.trim().to_string()
            };
            Some(ControlMessage::UnlockSessionRequest {
                request_id: req_id,
                username,
                secret: secret_zeroizing.as_str().to_string(),
                auto_submit: true,
            })
        } else {
            Some(ControlMessage::Input(InputEvent::TextCommit {
                text: secret_zeroizing.as_str().to_string(),
                bracketed_paste_if_multiline: false,
            }))
        }
    }

    #[cfg(any(windows, test))]
    fn submit_unlock(
        &mut self,
        host_os: &str,
        handle: &crate::viewer::client_conn::ViewerSlotHandle,
    ) -> bool {
        let Some(msg) = self.build_submit_unlock_message(host_os) else {
            return false;
        };
        self.windows_unlock = match &msg {
            ControlMessage::UnlockSessionRequest { request_id, .. }
                if host_os.trim().eq_ignore_ascii_case("windows")
                    && matches!(
                        self.desktop_state,
                        DesktopStateKind::PreLogon | DesktopStateKind::Locked
                    ) =>
            {
                Some((*request_id, Default::default()))
            }
            _ => None,
        };
        let receipt = self
            .windows_unlock
            .as_ref()
            .map(|(_, receipt)| Arc::clone(receipt));
        if !handle.send_control_with_receipt(msg, receipt) {
            self.unlock_in_flight_req_id = None;
            self.windows_unlock = None;
            return false;
        }
        true
    }

    /// A successful response can precede the old session disappearing. Keep only its write
    /// timestamp until disconnect, never the password or a command to replay.
    #[cfg(any(windows, test))]
    fn take_recent_windows_unlock(&mut self, now: Instant) -> bool {
        self.clear_secrets();
        self.windows_unlock.take().is_some_and(|(_, receipt)| {
            receipt
                .get()
                .is_some_and(|&sent| now.saturating_duration_since(sent) <= Duration::from_secs(30))
        })
    }

    pub fn status_banner(&self, host_os: &str, zh: bool) -> Option<String> {
        match self.desktop_state {
            DesktopStateKind::Interactive => None,
            DesktopStateKind::SecurePrompt => Some(if zh {
                "安全输入 / UAC".to_string()
            } else {
                "Secure Input / UAC".to_string()
            }),
            DesktopStateKind::AccessDenied => {
                Some(if host_os.trim().eq_ignore_ascii_case("macos") {
                    if zh {
                        "请先在远程 Mac 开启屏幕共享".to_string()
                    } else {
                        "Enable Screen Sharing on remote Mac first".to_string()
                    }
                } else if zh {
                    "安全桌面无权限 · 请启动 VelaHostService".to_string()
                } else {
                    "Secure desktop denied · Start VelaHostService".to_string()
                })
            }
            DesktopStateKind::Transitioning => Some(if zh {
                "正在切换远程桌面…".to_string()
            } else {
                "Switching remote desktop…".to_string()
            }),
            DesktopStateKind::PreLogon => {
                if let Some(ref fb) = self.feedback_message {
                    return Some(fb.clone());
                }
                if self.remote_lock_unlock_available {
                    Some(if zh {
                        "远程待登录 · 可在上方解锁栏输入账号密码".to_string()
                    } else {
                        "Pre-logon · Sign in via Unlock Bar".to_string()
                    })
                } else {
                    Some(format_remote_lock_banner_text(
                        host_os,
                        self.screen_sharing_available,
                        zh,
                    ))
                }
            }
            DesktopStateKind::Locked => {
                if let Some(ref fb) = self.feedback_message {
                    return Some(fb.clone());
                }
                Some(format_remote_lock_banner_text(
                    host_os,
                    self.screen_sharing_available,
                    zh,
                ))
            }
        }
    }
}

/// Builds a [`ControlMessage::FileResponse`] rejecting an incoming [`ControlMessage::FileOffer`]
/// with an explicit reason so Hosts immediately clear `outgoingFiles`.
pub fn reject_incoming_file_offer_with_reason(transfer_id: u64, reason: &str) -> ControlMessage {
    ControlMessage::FileResponse {
        transfer_id,
        accepted: false,
        reason: reason.to_string(),
    }
}

/// Formats a byte count into a concise human-readable label (e.g. `1.5 MB`, `512 KB`, `42 B`).
pub fn format_file_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingFileOfferUi {
    pub transfer_id: u64,
    pub filename: String,
    pub size_bytes: u64,
    pub expected_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundFilePending {
    pub transfer_id: u64,
    pub path: std::path::PathBuf,
    pub filename: String,
    pub size_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileTransferDirection {
    Sending,
    Receiving,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFileTransferUi {
    pub transfer_id: u64,
    pub direction: FileTransferDirection,
    pub filename: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTransferBannerUi {
    pub message: String,
    pub is_error: bool,
    pub awaiting_receipt: bool,
    pub saved_path: Option<std::path::PathBuf>,
}

/// Per-slot bidirectional file-transfer UI state machine shared between the Win32 Desktop Viewer
/// and cross-platform unit tests.
#[derive(Clone, Debug)]
pub struct ViewerFileTransferState {
    pub pending_incoming: std::collections::VecDeque<IncomingFileOfferUi>,
    pub accepted_incoming: std::collections::HashMap<u64, IncomingFileOfferUi>,
    pub pending_outgoing: std::collections::HashMap<u64, OutboundFilePending>,
    awaiting_receipt: std::collections::HashMap<u64, (String, u64)>,
    pub active_transfer: Option<ActiveFileTransferUi>,
    pub banner: Option<FileTransferBannerUi>,
    next_transfer_id: u64,
}

impl Default for ViewerFileTransferState {
    fn default() -> Self {
        Self {
            pending_incoming: std::collections::VecDeque::new(),
            accepted_incoming: std::collections::HashMap::new(),
            pending_outgoing: std::collections::HashMap::new(),
            active_transfer: None,
            banner: None,
            awaiting_receipt: Default::default(),
            next_transfer_id: 1 << 40, // Keep viewer offers distinct from legacy and host IDs.
        }
    }
}

impl ViewerFileTransferState {
    pub fn allocate_transfer_id(&mut self) -> u64 {
        let id = self.next_transfer_id;
        self.next_transfer_id = self.next_transfer_id.wrapping_add(1).max(1);
        id
    }

    pub fn has_visible_bar(&self) -> bool {
        !self.pending_incoming.is_empty() || self.active_transfer.is_some() || self.banner.is_some()
    }

    pub fn front_incoming_offer(&self) -> Option<&IncomingFileOfferUi> {
        self.pending_incoming.front()
    }

    /// Validates an incoming `FileOffer`. Returns `Some(FileResponse(accepted=false))` ONLY for
    /// invalid/empty/oversized (`> 512 MiB`) offers; valid offers are queued for explicit user
    /// consent and return `None`.
    pub fn on_incoming_offer(
        &mut self,
        transfer_id: u64,
        raw_filename: &str,
        size_bytes: u64,
        sha256_hex: &str,
        zh: bool,
    ) -> Option<ControlMessage> {
        if self.pending_outgoing.contains_key(&transfer_id)
            || self.awaiting_receipt.contains_key(&transfer_id)
            || self.accepted_incoming.contains_key(&transfer_id)
            || self
                .pending_incoming
                .iter()
                .any(|offer| offer.transfer_id == transfer_id)
        {
            return Some(reject_incoming_file_offer_with_reason(
                transfer_id,
                "duplicate transfer ID",
            ));
        }
        let Some(safe_name) = crate::session::file_transfer::sanitize_offer_filename(raw_filename)
        else {
            return Some(reject_incoming_file_offer_with_reason(
                transfer_id,
                "invalid filename",
            ));
        };
        if size_bytes == 0 {
            return Some(reject_incoming_file_offer_with_reason(
                transfer_id,
                "empty file",
            ));
        }
        if size_bytes > crate::session::file_transfer::MAX_INCOMING_FILE_BYTES {
            self.banner = Some(FileTransferBannerUi {
                message: if zh {
                    format!("已拒收「{safe_name}」：超过 512 MiB 传输上限")
                } else {
                    format!("Rejected '{safe_name}': exceeds 512 MiB limit")
                },
                is_error: true,
                awaiting_receipt: false,
                saved_path: None,
            });
            return Some(reject_incoming_file_offer_with_reason(
                transfer_id,
                "file exceeds 512 MiB limit",
            ));
        }
        if self.pending_incoming.len() >= crate::session::file_transfer::MAX_PENDING_FILE_OFFERS {
            return Some(reject_incoming_file_offer_with_reason(
                transfer_id,
                "too many pending file offers",
            ));
        }
        self.pending_incoming.push_back(IncomingFileOfferUi {
            transfer_id,
            filename: safe_name,
            size_bytes,
            expected_sha256: sha256_hex.trim().to_ascii_lowercase(),
        });
        None
    }

    /// Accepts a queued incoming offer by `transfer_id`, returning the `PendingFileOffer` to
    /// authorize in `ViewerSlotHandle::authorize_incoming_file`.
    pub fn accept_incoming_offer(
        &mut self,
        transfer_id: u64,
    ) -> Option<crate::session::file_transfer::PendingFileOffer> {
        let pos = self
            .pending_incoming
            .iter()
            .position(|o| o.transfer_id == transfer_id)?;
        let offer = self.pending_incoming.remove(pos)?;
        let pending = crate::session::file_transfer::PendingFileOffer {
            filename: offer.filename.clone(),
            size_bytes: offer.size_bytes,
            expected_sha256: offer.expected_sha256.clone(),
        };
        self.active_transfer = Some(ActiveFileTransferUi {
            transfer_id,
            direction: FileTransferDirection::Receiving,
            filename: offer.filename.clone(),
            bytes_done: 0,
            total_bytes: offer.size_bytes,
        });
        self.banner = None;
        self.accepted_incoming.insert(transfer_id, offer);
        Some(pending)
    }

    /// Declines a queued incoming offer and returns `ControlMessage::FileResponse(accepted=false)`.
    pub fn decline_incoming_offer(&mut self, transfer_id: u64) -> Option<ControlMessage> {
        let pos = self
            .pending_incoming
            .iter()
            .position(|o| o.transfer_id == transfer_id)?;
        self.pending_incoming.remove(pos);
        Some(reject_incoming_file_offer_with_reason(
            transfer_id,
            "user_declined",
        ))
    }

    /// Validates a local file before computing SHA-256 or sending `FileOffer`.
    pub fn validate_outbound_file(
        path: &std::path::Path,
        zh: bool,
    ) -> Result<(String, u64), String> {
        let meta = std::fs::metadata(path).map_err(|_| {
            if zh {
                "无法读取本地文件".to_string()
            } else {
                "Cannot read local file".to_string()
            }
        })?;
        if !meta.is_file() {
            return Err(if zh {
                "仅支持发送单个文件，暂不支持直接拖拽文件夹".to_string()
            } else {
                "Only regular files can be sent (folders are not supported)".to_string()
            });
        }
        let size = meta.len();
        if size == 0 {
            return Err(if zh {
                "无法发送空文件".to_string()
            } else {
                "Cannot send an empty file".to_string()
            });
        }
        if size > crate::session::file_transfer::MAX_INCOMING_FILE_BYTES {
            return Err(if zh {
                "文件超过 512 MiB 传输上限".to_string()
            } else {
                "File exceeds 512 MiB transfer limit".to_string()
            });
        }
        let raw_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let safe_name = crate::session::file_transfer::sanitize_offer_filename(raw_name)
            .ok_or_else(|| {
                if zh {
                    "文件名无效".to_string()
                } else {
                    "Invalid filename".to_string()
                }
            })?;
        Ok((safe_name, size))
    }

    pub fn register_outgoing_offer(
        &mut self,
        transfer_id: u64,
        path: std::path::PathBuf,
        filename: String,
        size_bytes: u64,
    ) {
        self.pending_outgoing.insert(
            transfer_id,
            OutboundFilePending {
                transfer_id,
                path,
                filename: filename.clone(),
                size_bytes,
            },
        );
        self.active_transfer = Some(ActiveFileTransferUi {
            transfer_id,
            direction: FileTransferDirection::Sending,
            filename,
            bytes_done: 0,
            total_bytes: size_bytes,
        });
        self.banner = None;
    }

    pub fn set_error_banner(&mut self, msg: String) {
        self.banner = Some(FileTransferBannerUi {
            message: msg,
            is_error: true,
            awaiting_receipt: false,
            saved_path: None,
        });
    }

    /// Handles `ControlMessage::FileResponse` for an outbound file offer.
    /// Returns `Some(OutboundFilePending)` when the remote host accepted and streaming should start.
    pub fn on_file_response(
        &mut self,
        transfer_id: u64,
        accepted: bool,
        reason: &str,
        zh: bool,
    ) -> Option<OutboundFilePending> {
        let pending = self.pending_outgoing.remove(&transfer_id)?;
        if accepted {
            self.awaiting_receipt
                .insert(transfer_id, (pending.filename.clone(), pending.size_bytes));
            self.active_transfer = Some(ActiveFileTransferUi {
                transfer_id,
                direction: FileTransferDirection::Sending,
                filename: pending.filename.clone(),
                bytes_done: 0,
                total_bytes: pending.size_bytes,
            });
            self.banner = None;
            Some(pending)
        } else {
            if self
                .active_transfer
                .as_ref()
                .is_some_and(|a| a.transfer_id == transfer_id)
            {
                self.active_transfer = None;
            }
            let detail = reason.trim();
            let message = if detail.is_empty() {
                if zh {
                    format!("对方已拒绝接收「{}」", pending.filename)
                } else {
                    format!("Remote host declined '{}'", pending.filename)
                }
            } else if zh {
                format!("对方拒绝了「{}」：{detail}", pending.filename)
            } else {
                format!("Remote host declined '{}': {detail}", pending.filename)
            };
            self.banner = Some(FileTransferBannerUi {
                message,
                is_error: true,
                awaiting_receipt: false,
                saved_path: None,
            });
            None
        }
    }

    /// Handles `ControlMessage::FileProgress` for both outbound and incoming transfers.
    pub fn on_file_progress(
        &mut self,
        transfer_id: u64,
        bytes_done: u64,
        total_bytes: u64,
        done: bool,
        error: &str,
        zh: bool,
    ) {
        let outgoing = self.awaiting_receipt.get(&transfer_id);
        let incoming = self.accepted_incoming.get(&transfer_id);
        let Some((name, size)) = outgoing
            .map(|(name, size)| (name, *size))
            .or_else(|| incoming.map(|offer| (&offer.filename, offer.size_bytes)))
        else {
            return;
        };
        let active = self
            .active_transfer
            .as_mut()
            .filter(|t| t.transfer_id == transfer_id);
        if error.is_empty() && (incoming.is_some() || (!done && bytes_done < size)) {
            // A legacy sender can report done before our local verification and rename.
            if let Some(active) = active {
                active.bytes_done = bytes_done.min(size);
            }
            return;
        }
        let mismatch = bytes_done != size || total_bytes != size;
        let failed = !error.is_empty() || mismatch;
        let message = if failed {
            let detail = if !error.is_empty() {
                error
            } else if zh {
                "回执大小不符"
            } else {
                "receipt size mismatch"
            };
            if zh {
                format!("文件「{name}」传输失败：{detail}")
            } else {
                format!("Transfer failed for '{name}': {detail}")
            }
        } else if !done {
            if zh {
                format!("对方保存未确认：「{name}」")
            } else {
                format!("Remote save unconfirmed: '{name}'")
            }
        } else if zh {
            format!("对方已保存「{name}」")
        } else {
            format!("Remote saved '{name}'")
        };
        if active.is_some() {
            self.active_transfer = None;
        }
        if done || failed {
            self.awaiting_receipt.remove(&transfer_id);
            self.accepted_incoming.remove(&transfer_id);
        }
        self.banner = Some(FileTransferBannerUi {
            message,
            is_error: failed,
            awaiting_receipt: !failed && !done,
            saved_path: None,
        });
    }

    /// Handles local completion of an incoming QUIC file stream after SHA-256 verification and
    /// collision-safe commit into Downloads.
    pub fn on_file_received(
        &mut self,
        transfer_id: u64,
        filename: &str,
        saved_path: Option<std::path::PathBuf>,
        size_bytes: u64,
        error: &str,
        zh: bool,
    ) {
        let accepted = self.accepted_incoming.remove(&transfer_id);
        if self
            .active_transfer
            .as_ref()
            .is_some_and(|a| a.transfer_id == transfer_id)
        {
            self.active_transfer = None;
        }
        let display_name = if !filename.is_empty() {
            filename.to_string()
        } else if let Some(ref p) = saved_path {
            p.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string()
        } else {
            accepted
                .map(|o| o.filename)
                .unwrap_or_else(|| format!("#{transfer_id}"))
        };

        let trimmed_err = error.trim();
        if !trimmed_err.is_empty() || saved_path.is_none() {
            self.banner = Some(FileTransferBannerUi {
                message: if zh {
                    format!("接收「{display_name}」失败：{trimmed_err}")
                } else {
                    format!("Failed to receive '{display_name}': {trimmed_err}")
                },
                is_error: true,
                awaiting_receipt: false,
                saved_path: None,
            });
        } else {
            let final_name = saved_path
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or(&display_name);
            let size_label = format_file_size(size_bytes);
            self.banner = Some(FileTransferBannerUi {
                message: if zh {
                    format!("已保存到下载：{final_name} ({size_label})")
                } else {
                    format!("Saved to Downloads: {final_name} ({size_label})")
                },
                is_error: false,
                awaiting_receipt: false,
                saved_path,
            });
        }
    }

    pub fn dismiss_banner(&mut self) {
        self.banner = None;
    }

    pub fn reset_on_disconnect(&mut self, zh: bool) {
        if !self.banner.as_ref().is_some_and(|b| b.is_error)
            && (!self.awaiting_receipt.is_empty()
                || !self.pending_outgoing.is_empty()
                || !self.accepted_incoming.is_empty())
        {
            self.set_error_banner(
                if zh {
                    "连接中断，文件保存未确认"
                } else {
                    "Disconnected — file save unconfirmed"
                }
                .into(),
            );
        }
        self.awaiting_receipt.clear();
        self.pending_incoming.clear();
        self.accepted_incoming.clear();
        self.pending_outgoing.clear();
        self.active_transfer = None;
    }
}

/// Pure policy handler for `ProtocolExtensionCapabilities`, `DesktopStateV2`, `UnlockSessionResponse`,
/// and `ScreenLockState` control messages shared between `win32::ViewerState::handle_host_control`
/// and cross-platform unit tests. Incoming `FileOffer` messages are handled by
/// [`ViewerFileTransferState`] for explicit user consent instead of auto-rejection.
pub fn handle_viewer_lock_or_file_control(
    host_os: &str,
    lock_state: &mut ViewerLockUiState,
    msg: &ControlMessage,
) -> Option<ControlMessage> {
    handle_viewer_lock_or_file_control_i18n(host_os, lock_state, msg, true)
}

pub fn handle_viewer_lock_or_file_control_i18n(
    host_os: &str,
    lock_state: &mut ViewerLockUiState,
    msg: &ControlMessage,
    zh: bool,
) -> Option<ControlMessage> {
    match msg {
        ControlMessage::ProtocolExtensionCapabilities {
            supports_desktop_state_v2,
            ..
        } => {
            if *supports_desktop_state_v2 {
                lock_state.peer_supports_ext_v2 = true;
            }
            None
        }
        ControlMessage::DesktopStateV2 {
            state,
            can_capture_secure_desktop,
            can_send_sas,
            suggested_username,
            ..
        } => {
            lock_state.apply_desktop_state_v2(
                host_os,
                *state,
                *can_capture_secure_desktop,
                *can_send_sas,
                suggested_username,
            );
            None
        }
        ControlMessage::UnlockSessionResponse {
            request_id,
            accepted,
            error_code,
            message,
        } => {
            lock_state.apply_unlock_response(
                *request_id,
                *accepted,
                error_code.as_deref(),
                message,
                zh,
            );
            None
        }
        ControlMessage::ScreenLockState {
            locked,
            screen_sharing_available,
            suggested_username,
        } => {
            lock_state.apply_screen_lock_with_user(
                host_os,
                *locked,
                *screen_sharing_available,
                suggested_username,
            );
            None
        }
        _ => None,
    }
}

/// Generation-fenced coordinator tracking the active Viewer GUI thread so a timed-out or exiting
/// earlier thread can NEVER wipe a respawned thread's `tx` / `viewer_hwnd` or leak thread handles.
#[cfg_attr(not(windows), allow(dead_code))]
struct GuiThreadCoordinator<M> {
    next_generation: u64,
    active_generation: u64,
    tx: Option<std::sync::mpsc::Sender<M>>,
    viewer_hwnd: isize,
    gui_thread: Option<std::thread::JoinHandle<()>>,
    retired_threads: Vec<std::thread::JoinHandle<()>>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<M> Default for GuiThreadCoordinator<M> {
    fn default() -> Self {
        Self {
            next_generation: 0,
            active_generation: 0,
            tx: None,
            viewer_hwnd: 0,
            gui_thread: None,
            retired_threads: Vec::new(),
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<M> GuiThreadCoordinator<M> {
    fn is_ready(&self) -> bool {
        self.tx.is_some() && self.viewer_hwnd != 0
    }

    fn reap_finished_retired(&mut self) {
        let mut still_running = Vec::new();
        for handle in self.retired_threads.drain(..) {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                still_running.push(handle);
            }
        }
        self.retired_threads = still_running;
    }

    fn allocate_generation(&mut self) -> u64 {
        self.reap_finished_retired();
        if let Some(prev) = self.gui_thread.take() {
            if prev.is_finished() {
                let _ = prev.join();
            } else {
                self.retired_threads.push(prev);
            }
        }
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    fn commit_ready(
        &mut self,
        generation: u64,
        tx: std::sync::mpsc::Sender<M>,
        viewer_hwnd: isize,
        handle: Option<std::thread::JoinHandle<()>>,
    ) {
        self.active_generation = generation;
        self.tx = Some(tx);
        self.viewer_hwnd = viewer_hwnd;
        self.gui_thread = handle;
    }

    fn retire_timed_out(&mut self, handle: Option<std::thread::JoinHandle<()>>) {
        if let Some(h) = handle {
            if h.is_finished() {
                let _ = h.join();
            } else {
                self.retired_threads.push(h);
            }
        }
    }

    /// Clears `tx`/`viewer_hwnd` ONLY if `exiting_generation` matches the currently active GUI thread.
    fn on_thread_exit(&mut self, exiting_generation: u64) -> bool {
        if self.active_generation == exiting_generation {
            self.tx = None;
            self.viewer_hwnd = 0;
            true
        } else {
            false
        }
    }

    fn take_for_shutdown(
        &mut self,
    ) -> (
        Option<std::sync::mpsc::Sender<M>>,
        isize,
        Vec<std::thread::JoinHandle<()>>,
    ) {
        let tx = self.tx.take();
        let hwnd = self.viewer_hwnd;
        self.viewer_hwnd = 0;
        self.active_generation = 0;
        let mut handles = std::mem::take(&mut self.retired_threads);
        if let Some(h) = self.gui_thread.take() {
            handles.push(h);
        }
        (tx, hwnd, handles)
    }
}

/// Summary of an active Viewer session slot surfaced back to the main WebView2 hub UI.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ViewerActiveSlotSummary {
    pub id: String,
    pub name: String,
    pub host_os: String,
    pub is_active: bool,
    pub is_connected: bool,
    pub is_connecting: bool,
    pub is_disconnected: bool,
    pub has_received_first_frame: bool,
    pub disconnect_kind: String,
    pub status_text: String,
    pub live_fps: u32,
    pub live_rtt_ms: Option<u32>,
}

/// Commands dispatched from the main Host UI / Tray into the dedicated Viewer GUI thread.
#[derive(Debug)]
pub enum ViewerControlMsg {
    ConnectHost(Box<SavedHost>),
    SwitchSlot(String),
    CancelConnectingSlot(String),
    ReconnectSlot(String),
    DisconnectSlot(String),
    DisconnectAll,
    BringToFront,
    Shutdown,
}

/// Thread-safe handle owned by `ShellState` (works identically in Desktop & Service Companion mode).
#[derive(Clone)]
pub struct ViewerWindowController {
    #[cfg_attr(not(windows), allow(dead_code))]
    inner: Arc<Mutex<ViewerControllerInner>>,
}

#[cfg_attr(not(windows), allow(dead_code))]
struct ViewerControllerInner {
    rt_handle: tokio::runtime::Handle,
    saved_store: Arc<SavedHostsStore>,
    custom_relay_url: Arc<std::sync::RwLock<String>>,
    is_zh: Arc<AtomicBool>,
    on_request_add_host: Arc<dyn Fn() + Send + Sync>,
    on_slots_changed: Arc<dyn Fn(Vec<ViewerActiveSlotSummary>) + Send + Sync>,
    #[cfg(windows)]
    gui: GuiThreadCoordinator<ViewerControlMsg>,
}

impl ViewerWindowController {
    pub fn new(
        rt_handle: tokio::runtime::Handle,
        saved_store: Arc<SavedHostsStore>,
        custom_relay_url: Arc<std::sync::RwLock<String>>,
        is_zh: Arc<AtomicBool>,
        on_request_add_host: Arc<dyn Fn() + Send + Sync>,
        on_slots_changed: Arc<dyn Fn(Vec<ViewerActiveSlotSummary>) + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ViewerControllerInner {
                rt_handle,
                saved_store,
                custom_relay_url,
                is_zh,
                on_request_add_host,
                on_slots_changed,
                #[cfg(windows)]
                gui: GuiThreadCoordinator::default(),
            })),
        }
    }

    pub fn connect_host(&self, host: SavedHost) {
        self.send_or_spawn(ViewerControlMsg::ConnectHost(Box::new(host)));
    }

    pub fn switch_slot(&self, slot_id: String) {
        self.send_if_running(ViewerControlMsg::SwitchSlot(slot_id));
    }

    pub fn reconnect_slot(&self, slot_id: String) {
        self.send_if_running(ViewerControlMsg::ReconnectSlot(slot_id));
    }

    pub fn cancel_connecting_slot(&self, slot_id: String) {
        self.send_if_running(ViewerControlMsg::CancelConnectingSlot(slot_id));
    }

    pub fn disconnect_slot(&self, slot_id: String) {
        self.send_if_running(ViewerControlMsg::DisconnectSlot(slot_id));
    }

    pub fn bring_to_front(&self) {
        self.send_if_running(ViewerControlMsg::BringToFront);
    }

    pub fn shutdown(&self) {
        #[cfg(windows)]
        {
            let handles = {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let (tx, hwnd, handles) = g.gui.take_for_shutdown();
                if let Some(ref tx) = tx {
                    let _ = tx.send(ViewerControlMsg::Shutdown);
                }
                if hwnd != 0 {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(windows::Win32::Foundation::HWND(
                                hwnd as *mut core::ffi::c_void,
                            )),
                            win32::WM_VIEWER_CMD,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
                handles
            };
            for h in handles {
                let _ = h.join();
            }
        }
    }

    fn send_if_running(&self, msg: ViewerControlMsg) {
        #[cfg(windows)]
        {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref tx) = g.gui.tx {
                let _ = tx.send(msg);
                if g.gui.viewer_hwnd != 0 {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(windows::Win32::Foundation::HWND(
                                g.gui.viewer_hwnd as *mut core::ffi::c_void,
                            )),
                            win32::WM_VIEWER_CMD,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = msg;
        }
    }

    fn send_or_spawn(&self, msg: ViewerControlMsg) {
        #[cfg(windows)]
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !g.gui.is_ready() {
                let my_gen = g.gui.allocate_generation();
                let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<ViewerControlMsg>();
                // Rendezvous channel (cap=0): `ready_tx.send(hwnd)` returns `Ok(())` IFF
                // `ready_rx.recv_timeout(...)` actually receives `hwnd`. On timeout we explicitly
                // `drop(ready_rx)` so a late GUI thread's `send` is guaranteed to return `Err` and
                // skip `GetMessageW`, preventing orphaned windows and `shutdown()` join deadlocks.
                let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<isize>(0);
                let cancelled = Arc::new(AtomicBool::new(false));
                let cancelled_bg = Arc::clone(&cancelled);
                let rt_handle = g.rt_handle.clone();
                let saved_store = Arc::clone(&g.saved_store);
                let relay = Arc::clone(&g.custom_relay_url);
                let is_zh = Arc::clone(&g.is_zh);
                let on_add = Arc::clone(&g.on_request_add_host);
                let on_slots = Arc::clone(&g.on_slots_changed);
                let inner_weak = Arc::downgrade(&self.inner);

                let thread = std::thread::Builder::new()
                    .name(format!("vela-viewer-gui-{my_gen}"))
                    .spawn(move || {
                        win32::run_viewer_gui_thread(
                            rt_handle,
                            saved_store,
                            relay,
                            is_zh,
                            on_add,
                            on_slots,
                            cmd_rx,
                            ready_tx,
                            cancelled_bg,
                        );
                        if let Some(strong) = inner_weak.upgrade()
                            && let Ok(mut guard) = strong.lock()
                        {
                            let _ = guard.gui.on_thread_exit(my_gen);
                        }
                    })
                    .ok();
                let hwnd_raw = ready_rx
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap_or(0);
                drop(ready_rx);
                if hwnd_raw != 0 {
                    g.gui.commit_ready(my_gen, cmd_tx, hwnd_raw, thread);
                } else {
                    cancelled.store(true, Ordering::SeqCst);
                    let _ = cmd_tx.send(ViewerControlMsg::Shutdown);
                    g.gui.retire_timed_out(thread);
                }
            }

            if let Some(ref tx) = g.gui.tx {
                let _ = tx.send(msg);
                if g.gui.viewer_hwnd != 0 {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(windows::Win32::Foundation::HWND(
                                g.gui.viewer_hwnd as *mut core::ffi::c_void,
                            )),
                            win32::WM_VIEWER_CMD,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = msg;
        }
    }
}

/// Result of evaluating a Viewer keyboard shortcut on key-down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutDispatch {
    /// Not a Viewer local shortcut — forward normally to the remote host (e.g. bare `Esc`).
    NotHandled,
    /// Recognized Viewer shortcut suppressed on auto-repeat so holding `F11` / `Ctrl+Alt+F`
    /// never bounces fullscreen on/off or leaks to the remote host.
    ConsumedNoOp,
    /// Execute this local Viewer shortcut after releasing any locally held remote modifiers.
    Execute(ViewerShortcut),
}

/// Output of preparing an in-place retry for a failed/cancelled Viewer tab.
#[derive(Clone, Debug, PartialEq)]
pub struct InPlaceRetryPlan {
    pub host: SavedHost,
    pub conn_gen: u64,
    pub is_active: bool,
    pub switch_commands: Vec<ViewerSlotCommand>,
}

/// Scheduled auto-reconnect for a host session switch or silent loss after Windows unlock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandoffReconnectSchedule {
    pub delay_ms: u64,
    pub attempt_number: usize,
    pub max_attempts: usize,
}

/// Cross-platform pure-Rust Viewer session lifecycle coordinator (generation gating, connecting-tab
/// cancellation, in-place retry focus tracking, seamless session-handoff auto-reconnect, and
/// fullscreen/HUD state transitions).
#[derive(Debug, Default)]
pub struct ViewerSessionCoordinator {
    next_conn_gen: u64,
    slot_generations: HashMap<String, u64>,
    handoff_retries: HashMap<String, usize>,
    is_fullscreen: bool,
    hud_visible: bool,
    focus_restore_slot_id: Option<String>,
}

impl ViewerSessionCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    fn bump_gen(&mut self) -> u64 {
        let mut next = self.next_conn_gen.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        self.next_conn_gen = next;
        next
    }

    /// Allocates and registers a fresh non-zero generation token for `slot_id`.
    pub fn allocate_generation(&mut self, slot_id: &str) -> u64 {
        let conn_gen = self.bump_gen();
        self.slot_generations.insert(slot_id.to_string(), conn_gen);
        conn_gen
    }

    /// Moves a slot's registered generation (and pending focus-restore marker) if `slot_id` is
    /// reconciled under a new persisted ID.
    pub fn rename_slot(&mut self, old_id: &str, new_id: &str) {
        if let Some(moved_gen) = self.slot_generations.remove(old_id) {
            self.slot_generations.insert(new_id.to_string(), moved_gen);
        }
        if let Some(moved_retry) = self.handoff_retries.remove(old_id) {
            self.handoff_retries.insert(new_id.to_string(), moved_retry);
        }
        if self.focus_restore_slot_id.as_deref() == Some(old_id) {
            self.focus_restore_slot_id = Some(new_id.to_string());
        }
    }

    /// Monotonically bumps the generation counter and invalidates any in-flight events for
    /// `slot_id` so stale callbacks from a cancelled or closed connection are strictly ignored.
    pub fn invalidate_slot(&mut self, slot_id: &str) -> u64 {
        self.slot_generations.remove(slot_id);
        self.handoff_retries.remove(slot_id);
        if self.focus_restore_slot_id.as_deref() == Some(slot_id) {
            self.focus_restore_slot_id = None;
        }
        self.bump_gen()
    }

    /// Invalidates all active slot generations (e.g. on `disconnect_all`).
    pub fn clear_all_generations(&mut self) {
        self.slot_generations.clear();
        self.handoff_retries.clear();
        self.focus_restore_slot_id = None;
        let _ = self.bump_gen();
    }

    /// Clears any in-progress session-handoff retry counter once `slot_id` reconnects cleanly.
    pub fn clear_handoff_retry(&mut self, slot_id: &str) {
        self.handoff_retries.remove(slot_id);
    }

    /// Evaluates whether a disconnect on `slot_id` should trigger frame-preserving &
    /// fullscreen-preserving auto-reconnect (`[200, 450, 900, 1800, 3500, 6000]` ms) with subtle
    /// status `"正在切换远程会话…"`. A confirmed unlock probe timeout consumes the first attempt immediately.
    pub fn evaluate_handoff_disconnect(
        &mut self,
        pool: &ViewerSessionPool,
        slot_id: &str,
        kind: DisconnectKind,
        reason: &str,
        recent_windows_unlock: bool,
        zh: bool,
    ) -> Option<HandoffReconnectSchedule> {
        if matches!(
            kind,
            DisconnectKind::UserRequested
                | DisconnectKind::PairingRejected
                | DisconnectKind::RemoteClosed
        ) {
            self.handoff_retries.remove(slot_id);
            return None;
        }
        let in_progress = self.handoff_retries.contains_key(slot_id);
        if !in_progress && !recent_windows_unlock && !is_session_handoff_disconnect(reason) {
            return None;
        }
        let attempt_idx = self.handoff_retries.get(slot_id).copied().unwrap_or(0);
        let Some(&scheduled_delay) = SESSION_HANDOFF_RETRY_DELAYS_MS.get(attempt_idx) else {
            self.handoff_retries.remove(slot_id);
            return None;
        };
        // The transport already waited for the unlocked host. Spend the usual first
        // attempt immediately, preserving the remaining retry budget and backoff.
        let delay_ms = if attempt_idx == 0
            && recent_windows_unlock
            && reason == vela_transport::TransportError::UnlockProbeTimeout.to_string()
        {
            0
        } else {
            scheduled_delay
        };
        let status = if zh {
            "正在切换远程会话…"
        } else {
            "Switching remote session…"
        };
        pool.mark_slot_handoff_reconnecting(slot_id, status)?;
        self.slot_generations.remove(slot_id);
        let _ = self.bump_gen();
        self.handoff_retries
            .insert(slot_id.to_string(), attempt_idx + 1);
        Some(HandoffReconnectSchedule {
            delay_ms,
            attempt_number: attempt_idx + 1,
            max_attempts: SESSION_HANDOFF_RETRY_DELAYS_MS.len(),
        })
    }

    /// Allocates a fresh connection generation for a due session-handoff auto-reconnect timer tick
    /// while preserving `is_handoff_reconnecting`, fullscreen, and the last rendered frame.
    pub fn begin_scheduled_handoff_attempt(
        &mut self,
        pool: &ViewerSessionPool,
        slot_id: &str,
    ) -> Option<InPlaceRetryPlan> {
        if !self.handoff_retries.contains_key(slot_id) {
            return None;
        }
        let slot = pool.slot(slot_id)?;
        if !slot.is_handoff_reconnecting {
            return None;
        }
        let conn_gen = self.allocate_generation(slot_id);
        self.focus_restore_slot_id = Some(slot_id.to_string());
        Some(InPlaceRetryPlan {
            host: slot.saved_host,
            conn_gen,
            is_active: pool.is_slot_active(slot_id),
            switch_commands: Vec::new(),
        })
    }

    /// Returns the currently valid generation for `active_slot_id` (or `0` if none).
    pub fn active_generation(&self, active_slot_id: Option<&str>) -> u64 {
        active_slot_id
            .and_then(|id| self.slot_generations.get(id).copied())
            .unwrap_or(0)
    }

    /// Returns `true` strictly when `(slot_id, conn_gen)` matches the live connection attempt.
    pub fn accepts_event(&self, slot_id: &str, conn_gen: u64) -> bool {
        self.slot_generations.get(slot_id).copied() == Some(conn_gen)
    }

    /// Immediately cancels an in-flight connecting tab: bumps generation to reject late callbacks
    /// and resets the slot into an idle cancelled state ready for in-place retry or tab close.
    pub fn cancel_connecting_slot(
        &mut self,
        pool: &ViewerSessionPool,
        slot_id: &str,
    ) -> Option<bool> {
        let is_active = pool.cancel_connecting_slot(slot_id)?;
        self.invalidate_slot(slot_id);
        Some(is_active)
    }

    /// Prepares a failed/cancelled tab for in-place retry: invalidates any prior generation,
    /// switches back to the original tab if needed, records `focus_restore_slot_id` so window and
    /// keyboard focus return to that tab, and allocates a fresh generation.
    pub fn begin_in_place_retry(
        &mut self,
        pool: &ViewerSessionPool,
        slot_id: &str,
    ) -> Option<InPlaceRetryPlan> {
        self.invalidate_slot(slot_id);
        let sw = pool.switch_to_slot(slot_id);
        let host = pool.mark_slot_reconnecting(slot_id)?;
        let conn_gen = self.allocate_generation(slot_id);
        self.focus_restore_slot_id = Some(slot_id.to_string());
        Some(InPlaceRetryPlan {
            host,
            conn_gen,
            is_active: pool.is_slot_active(slot_id),
            switch_commands: sw.commands,
        })
    }

    /// Checks whether keyboard/window focus should be restored to `slot_id` upon connection
    /// completion, consuming any pending in-place retry focus target for `slot_id`.
    pub fn take_focus_restore_for_slot(
        &mut self,
        slot_id: &str,
        active_slot_id: Option<&str>,
    ) -> bool {
        let matched_pending = self.focus_restore_slot_id.as_deref() == Some(slot_id);
        if matched_pending {
            self.focus_restore_slot_id = None;
        }
        active_slot_id == Some(slot_id)
    }

    pub fn pending_focus_restore_slot(&self) -> Option<&str> {
        self.focus_restore_slot_id.as_deref()
    }

    /// Transitions fullscreen state, resetting HUD visibility cleanly. Returns `true` if changed.
    pub fn set_fullscreen(&mut self, enable: bool) -> bool {
        if self.is_fullscreen == enable {
            return false;
        }
        self.is_fullscreen = enable;
        self.hud_visible = enable;
        true
    }

    pub fn is_fullscreen(&self) -> bool {
        self.is_fullscreen
    }

    pub fn hud_visible(&self) -> bool {
        self.hud_visible
    }

    pub fn set_hud_visible(&mut self, visible: bool) {
        self.hud_visible = visible && self.is_fullscreen;
    }

    /// Evaluates a keyboard key-down event for local Viewer shortcuts (`F11`, `Ctrl+Alt+F`,
    /// `Ctrl+Alt+1..4`, `Ctrl+Alt+Tab`), suppressing auto-repeat fullscreen bounces while NEVER
    /// eating bare `Esc` (so `Esc` always reaches the remote host).
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_shortcut_keydown(
        &self,
        vk_code: u16,
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
        is_repeat: bool,
        connected_slot_count: usize,
    ) -> ShortcutDispatch {
        let Some(shortcut) =
            match_viewer_shortcut(vk_code, ctrl, alt, shift, win, connected_slot_count)
        else {
            return ShortcutDispatch::NotHandled;
        };
        if is_repeat && matches!(shortcut, ViewerShortcut::ToggleFullScreen) {
            return ShortcutDispatch::ConsumedNoOp;
        }
        ShortcutDispatch::Execute(shortcut)
    }
}

/// Rounds a 96-DPI logical pixel count to physical pixels for `dpi` (clamped at >= 96 DPI).
pub(crate) fn scale_px(base: i32, dpi: u32) -> i32 {
    ((base as i64 * i64::from(dpi.max(96)) + 48) / 96) as i32
}

/// Computes the horizontal padding inset (`left` and `right`) inside a toolbar pill button.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn toolbar_pill_text_inset_x(dpi: u32) -> i32 {
    scale_px(6, dpi)
}

/// Computes the DPI-scaled toolbar pill width from a measured single-line text width `text_w`.
///
/// Mirrors `win32::paint_toolbar` so both Win32 GDI tests and cross-platform layout tests
/// exercise the exact production arithmetic.
#[cfg(any(windows, test))]
pub(crate) fn toolbar_pill_width(text_w: i32, dpi: u32) -> i32 {
    (text_w.max(0) + scale_px(22, dpi)).clamp(scale_px(52, dpi), scale_px(184, dpi))
}

/// Lays out right-side toolbar pills right-to-left and returns each pill's `(left, right)` span.
#[cfg(any(windows, test))]
pub(crate) fn layout_right_toolbar_pills(
    client_right: i32,
    dpi: u32,
    text_widths: &[i32],
) -> Vec<(i32, i32)> {
    let pill_widths: Vec<i32> = text_widths
        .iter()
        .map(|&tw| toolbar_pill_width(tw, dpi))
        .collect();
    layout_right_toolbar_pill_widths(client_right, dpi, &pill_widths)
}

/// Lays out pre-measured pill widths right-to-left starting from `client_right - pad`.
#[cfg(any(windows, test))]
pub(crate) fn layout_right_toolbar_pill_widths(
    client_right: i32,
    dpi: u32,
    pill_widths: &[i32],
) -> Vec<(i32, i32)> {
    let pad = scale_px(8, dpi);
    let gap = scale_px(6, dpi);
    let mut rx = client_right - pad;
    let mut spans = Vec::with_capacity(pill_widths.len());
    for &w in pill_widths {
        let left = rx - w;
        spans.push((left, rx));
        rx = left - gap;
    }
    spans
}

/// Canonical right-side Desktop Viewer toolbar controls shared between inline toolbar layout
/// and the native `More (⋯)` overflow menu.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ToolbarRightControlKind {
    // Primary controls (anchored right-to-left: Disconnect | More | Fullscreen | Audio | DisplayTarget)
    Disconnect,
    More,
    ToggleFullScreen,
    ToggleAudio,
    DisplayTarget,
    // Secondary controls (promoted inline on wide windows; overflowed into More menu when tight)
    RawMouse,
    Clipboard,
    SendFile,
    DisplayMode,
    RefreshRate,
}

#[cfg(any(windows, test))]
impl ToolbarRightControlKind {
    /// Visual ordering right-to-left so `[Audio | Fullscreen | More ⋯ | Disconnect]` stay anchored
    /// on the far right while `[DisplayTarget | DisplayMode | RefreshRate | SendFile | Clipboard | FPS]`
    /// group naturally to their left without shifting primary button positions.
    pub(crate) const fn right_to_left_rank(self) -> u8 {
        match self {
            Self::Disconnect => 0,
            Self::More => 1,
            Self::ToggleFullScreen => 2,
            Self::ToggleAudio => 3,
            Self::RawMouse => 4,
            Self::Clipboard => 5,
            Self::SendFile => 6,
            Self::RefreshRate => 7,
            Self::DisplayMode => 8,
            Self::DisplayTarget => 9,
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolbarControlCandidate {
    pub kind: ToolbarRightControlKind,
    pub pill_width: i32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabBadgeMode {
    None,
    Compact,
    Full,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolbarTabSpec {
    pub index: usize,
    pub is_active: bool,
    pub full_width: i32,
    pub compact_width: i32,
    pub min_width: i32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlannedToolbarTab {
    pub index: usize,
    pub left: i32,
    pub right: i32,
    pub badge_mode: TabBadgeMode,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlannedToolbarControl {
    pub kind: ToolbarRightControlKind,
    pub left: i32,
    pub right: i32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewerToolbarLayoutPlan {
    pub visible_tabs: Vec<PlannedToolbarTab>,
    pub overflow_tab_indices: Vec<usize>,
    pub add_host_span: Option<(i32, i32)>,
    pub add_host_overflowed: bool,
    pub inline_right: Vec<PlannedToolbarControl>,
    pub overflow_controls: Vec<ToolbarRightControlKind>,
    pub center_span: (i32, i32),
}

/// Computes the guaranteed minimum width reserved for the center telemetry / lock status banner
/// whenever `has_center_status` is true so 4 host tabs + high DPI never silently crush it to 0px.
#[cfg(any(windows, test))]
pub(crate) fn toolbar_min_center_status_width(
    client_width: i32,
    dpi: u32,
    has_center_status: bool,
) -> i32 {
    if !has_center_status {
        return scale_px(12, dpi);
    }
    let ideal = scale_px(128, dpi);
    let floor = scale_px(76, dpi);
    if client_width <= floor * 2 {
        return (client_width / 4).max(1);
    }
    (client_width / 4).clamp(floor, ideal)
}

#[cfg(any(windows, test))]
fn total_row_width(widths: &[i32], gap: i32) -> i32 {
    if widths.is_empty() {
        0
    } else {
        widths.iter().sum::<i32>() + gap * ((widths.len() as i32) - 1)
    }
}

/// Pure responsive layout & overflow planner for the Windows Desktop Viewer toolbar.
///
/// Guarantees:
/// 1. Primary right controls (`DisplayTarget | Audio | Fullscreen | More ⋯ | Disconnect`) stay inline
///    across standard desktop widths while secondary controls (`RawMouse`, `Clipboard`, `SendFile`,
///    `DisplayMode`, `RefreshRate`) promote inline when space permits and demote cleanly into `More ⋯`.
/// 2. Connected host tabs display `Ctrl+Alt+1..4` badges (`Full` on standard widths, `Compact` `1..4`
///    on tighter multi-tab toolbars) whenever `tabs.len() > 1`, and overflow non-active tabs into
///    `More ⋯` on ultra-narrow high-DPI viewports rather than colliding with right controls.
/// 3. When `has_center_status` is true, `center_span.1 - center_span.0` is strictly positive and
///    never silently crushed to 0px across 1..4 tabs and 100%..200% DPI.
#[cfg(any(windows, test))]
pub(crate) fn plan_viewer_toolbar_layout(
    client_width: i32,
    dpi: u32,
    tabs: &[ToolbarTabSpec],
    show_add_host_btn: bool,
    has_center_status: bool,
    primary_candidates: &[ToolbarControlCandidate],
    secondary_candidates_by_priority: &[ToolbarControlCandidate],
) -> ViewerToolbarLayoutPlan {
    let pad = scale_px(8, dpi);
    let gap = scale_px(6, dpi);
    let add_btn_w = scale_px(26, dpi);
    let min_center_w = toolbar_min_center_status_width(client_width, dpi, has_center_status);
    let inner_budget = (client_width - 2 * pad).max(1);

    let active_tab_min_w = tabs
        .iter()
        .find(|t| t.is_active)
        .or_else(|| tabs.first())
        .map(|t| t.min_width)
        .unwrap_or(0);

    // Emergency pressure valve for pathological ultra-narrow widths (<420 logical px): keep core
    // primary anchors (`Disconnect`, `More`, `ToggleFullScreen`) inline and overflow `DisplayTarget`
    // then `ToggleAudio` into `More ⋯` only if keeping all 5 primary pills would collide with 1 tab + center.
    let mut inline_primary: Vec<ToolbarControlCandidate> = primary_candidates.to_vec();
    let mut overflow_controls: Vec<ToolbarRightControlKind> = Vec::new();
    for demotable in [
        ToolbarRightControlKind::DisplayTarget,
        ToolbarRightControlKind::ToggleAudio,
    ] {
        let prim_widths: Vec<i32> = inline_primary.iter().map(|c| c.pill_width).collect();
        let prim_total = total_row_width(&prim_widths, gap);
        let min_left_needed = if active_tab_min_w > 0 {
            active_tab_min_w
        } else if show_add_host_btn {
            add_btn_w
        } else {
            0
        };
        if min_left_needed + min_center_w + prim_total <= inner_budget {
            break;
        }
        if let Some(pos) = inline_primary.iter().position(|c| c.kind == demotable) {
            let removed = inline_primary.remove(pos);
            overflow_controls.push(removed.kind);
        }
    }

    let prim_widths: Vec<i32> = inline_primary.iter().map(|c| c.pill_width).collect();
    let primary_right_w = total_row_width(&prim_widths, gap);
    let max_left_w = (inner_budget - primary_right_w - min_center_w)
        .max(active_tab_min_w.min((inner_budget - primary_right_w - scale_px(48, dpi)).max(0)));

    let multi_tabs = tabs.len() > 1;
    let mut chosen_tabs: Vec<(usize, i32, TabBadgeMode)> = Vec::new();
    let mut overflow_tab_indices: Vec<usize> = Vec::new();
    let mut inline_add_host = false;
    let mut add_host_overflowed = false;

    if tabs.is_empty() {
        if show_add_host_btn {
            if add_btn_w <= max_left_w {
                inline_add_host = true;
            } else {
                add_host_overflowed = true;
            }
        }
    } else {
        let add_extra = if show_add_host_btn {
            add_btn_w + gap
        } else {
            0
        };
        let full_widths: Vec<i32> = tabs.iter().map(|t| t.full_width).collect();
        let compact_widths: Vec<i32> = tabs.iter().map(|t| t.compact_width).collect();
        let min_widths: Vec<i32> = tabs.iter().map(|t| t.min_width).collect();

        let full_total = total_row_width(&full_widths, gap);
        let compact_total = total_row_width(&compact_widths, gap);
        let min_total = total_row_width(&min_widths, gap);

        if full_total + add_extra <= max_left_w {
            let mode = if multi_tabs {
                TabBadgeMode::Full
            } else {
                TabBadgeMode::None
            };
            for t in tabs {
                chosen_tabs.push((t.index, t.full_width, mode));
            }
            inline_add_host = show_add_host_btn;
        } else if compact_total + add_extra <= max_left_w {
            let mode = if multi_tabs {
                TabBadgeMode::Compact
            } else {
                TabBadgeMode::None
            };
            let slack = max_left_w - (compact_total + add_extra);
            let bonus_each = slack / (tabs.len() as i32);
            for t in tabs {
                let w = (t.compact_width + bonus_each).min(t.full_width);
                let item_mode = if multi_tabs && w >= t.full_width {
                    TabBadgeMode::Full
                } else {
                    mode
                };
                chosen_tabs.push((t.index, w, item_mode));
            }
            inline_add_host = show_add_host_btn;
        } else if min_total <= max_left_w {
            if show_add_host_btn && min_total + add_extra <= max_left_w {
                inline_add_host = true;
            } else if show_add_host_btn {
                add_host_overflowed = true;
            }
            let used_add = if inline_add_host { add_extra } else { 0 };
            let slack = (max_left_w - (min_total + used_add)).max(0);
            let bonus_each = slack / (tabs.len() as i32);
            for t in tabs {
                let w = (t.min_width + bonus_each).min(t.compact_width);
                let mode = if multi_tabs && w >= t.compact_width {
                    TabBadgeMode::Compact
                } else {
                    TabBadgeMode::None
                };
                chosen_tabs.push((t.index, w, mode));
            }
        } else {
            // Ultra-tight viewport (e.g. 4 tabs @ 150%-200% DPI in narrow window): keep active tab
            // + fitting neighbors inline and overflow remaining tabs into `More ⋯` so center status
            // banner is NEVER crushed to 0px.
            if show_add_host_btn {
                add_host_overflowed = true;
            }
            let active_pos = tabs.iter().position(|t| t.is_active).unwrap_or(0);
            let mut keep_flags = vec![false; tabs.len()];
            keep_flags[active_pos] = true;
            let mut used_w = tabs[active_pos].min_width;

            for pos in 0..tabs.len() {
                if pos == active_pos {
                    continue;
                }
                let next_w = tabs[pos].min_width + gap;
                if used_w + next_w <= max_left_w {
                    keep_flags[pos] = true;
                    used_w += next_w;
                }
            }

            let kept_count = keep_flags.iter().filter(|&&k| k).count().max(1) as i32;
            let slack = (max_left_w - used_w).max(0);
            let bonus_each = slack / kept_count;

            for (pos, t) in tabs.iter().enumerate() {
                if keep_flags[pos] {
                    let w = (t.min_width + bonus_each).min(t.full_width);
                    let mode = if !multi_tabs {
                        TabBadgeMode::None
                    } else if w >= t.full_width {
                        TabBadgeMode::Full
                    } else if w >= t.compact_width {
                        TabBadgeMode::Compact
                    } else {
                        TabBadgeMode::None
                    };
                    chosen_tabs.push((t.index, w, mode));
                } else {
                    overflow_tab_indices.push(t.index);
                }
            }
        }
    }

    let mut x = pad;
    let mut visible_tabs = Vec::with_capacity(chosen_tabs.len());
    for (index, w, badge_mode) in chosen_tabs {
        let left = x;
        let right = x + w;
        visible_tabs.push(PlannedToolbarTab {
            index,
            left,
            right,
            badge_mode,
        });
        x = right + gap;
    }

    let add_host_span = if inline_add_host {
        let left = x;
        let right = x + add_btn_w;
        x = right + gap;
        Some((left, right))
    } else {
        None
    };

    let left_end = if visible_tabs.is_empty() && add_host_span.is_none() {
        pad
    } else {
        x - gap
    };

    // Promote secondary right controls in priority order whenever slack beyond `min_center_w` allows.
    let mut chosen_right = inline_primary;
    let mut cur_right_w = primary_right_w;
    for cand in secondary_candidates_by_priority {
        let add_w = if chosen_right.is_empty() {
            cand.pill_width
        } else {
            cand.pill_width + gap
        };
        let available_between = (client_width - pad) - left_end - (cur_right_w + add_w);
        if overflow_controls.is_empty() && available_between >= min_center_w {
            chosen_right.push(*cand);
            cur_right_w += add_w;
        } else {
            overflow_controls.push(cand.kind);
        }
    }

    chosen_right.sort_by_key(|c| c.kind.right_to_left_rank());
    let right_widths: Vec<i32> = chosen_right.iter().map(|c| c.pill_width).collect();
    let right_spans = layout_right_toolbar_pill_widths(client_width, dpi, &right_widths);
    let inline_right: Vec<PlannedToolbarControl> = chosen_right
        .iter()
        .zip(right_spans.iter())
        .map(|(c, &(left, right))| PlannedToolbarControl {
            kind: c.kind,
            left,
            right,
        })
        .collect();

    let right_start = inline_right
        .last()
        .map(|c| c.left)
        .unwrap_or(client_width - pad);

    ViewerToolbarLayoutPlan {
        visible_tabs,
        overflow_tab_indices,
        add_host_span,
        add_host_overflowed,
        inline_right,
        overflow_controls,
        center_span: (left_end, right_start),
    }
}

#[cfg(any(windows, test))]
pub(crate) const ID_MORE_TOGGLE_RAW_MOUSE: u32 = 4301;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_TOGGLE_CLIPBOARD: u32 = 4302;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_SEND_FILE: u32 = 4303;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_DISPLAY_TARGET: u32 = 4304;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_DISPLAY_MODE: u32 = 4305;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_REFRESH_RATE: u32 = 4306;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_TOGGLE_AUDIO: u32 = 4307;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_TOGGLE_FULLSCREEN: u32 = 4308;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_SEND_REMOTE_F11: u32 = 4310;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_SEND_REMOTE_CAD: u32 = 4311;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_ADD_HOST: u32 = 4312;
#[cfg(any(windows, test))]
pub(crate) const ID_MORE_SWITCH_TAB_BASE: u32 = 4320;

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewerMoreMenuTabItem {
    pub label: String,
    pub is_active: bool,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug)]
pub(crate) struct ViewerMoreMenuContext<'a> {
    pub zh: bool,
    pub tabs: &'a [ViewerMoreMenuTabItem],
    pub has_overflow_tabs: bool,
    pub add_host_overflowed: bool,
    pub overflow_controls: &'a [ToolbarRightControlKind],
    pub has_active_slot: bool,
    pub is_connected: bool,
    pub is_fullscreen: bool,
    pub raw_mouse_opted_in: bool,
    pub raw_mouse_active: bool,
    pub clipboard_sync_enabled: bool,
    pub audio_enabled: bool,
    pub has_display_targets: bool,
    pub display_target_label: &'a str,
    pub display_mode_label: &'a str,
    pub refresh_rate_label: &'a str,
    pub remote_host_os: &'a str,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewerMoreMenuEntry {
    Separator,
    Item {
        id: u32,
        label: String,
        enabled: bool,
        checked: bool,
    },
}

/// Builds the native `More (⋯)` popup menu entries, combining overflowed secondary controls,
/// multi-host tab switchers (when tabs overflow or as shortcut hints), fullscreen hotkey clarity
/// (`F11 / Ctrl+Alt+F`), and "Send to Remote" (`F11` / `Ctrl+Alt+Del`).
#[cfg(any(windows, test))]
pub(crate) fn build_viewer_more_menu_items(
    ctx: &ViewerMoreMenuContext<'_>,
) -> Vec<ViewerMoreMenuEntry> {
    use crate::viewer::input_map::{
        FULLSCREEN_SHORTCUT_HINT, HOST_SWITCH_CYCLE_HINT, RAW_MOUSE_SHORTCUT_HINT,
        host_tab_shortcut_label,
    };

    let zh = ctx.zh;
    let pick = |z: &str, e: &str| if zh { z } else { e }.to_string();
    let mut items = Vec::new();

    // 1. Overflowed host tabs (clickable with Ctrl+Alt+1..4 accelerator hints)
    if ctx.has_overflow_tabs || ctx.add_host_overflowed {
        for (idx, tab) in ctx.tabs.iter().enumerate() {
            let label = match host_tab_shortcut_label(idx, ctx.tabs.len(), false) {
                Some(sc) => format!("{}\t{sc}", tab.label),
                None => tab.label.clone(),
            };
            items.push(ViewerMoreMenuEntry::Item {
                id: ID_MORE_SWITCH_TAB_BASE + (idx as u32),
                label,
                enabled: true,
                checked: tab.is_active,
            });
        }
        if ctx.add_host_overflowed {
            items.push(ViewerMoreMenuEntry::Item {
                id: ID_MORE_ADD_HOST,
                label: pick("+ 其他电脑…", "+ Other Computers…"),
                enabled: true,
                checked: false,
            });
        }
    }

    // 2. Overflowed secondary (and any emergency-overflowed primary) controls
    if !ctx.overflow_controls.is_empty() {
        if !items.is_empty() {
            items.push(ViewerMoreMenuEntry::Separator);
        }
        for &kind in ctx.overflow_controls {
            match kind {
                ToolbarRightControlKind::RawMouse => {
                    let base = if ctx.raw_mouse_active {
                        if zh {
                            "释放 FPS 相对鼠标"
                        } else {
                            "Release FPS Relative Mouse"
                        }
                    } else if zh {
                        "FPS 相对鼠标"
                    } else {
                        "FPS Relative Mouse"
                    };
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_TOGGLE_RAW_MOUSE,
                        label: format!("{base}\t{RAW_MOUSE_SHORTCUT_HINT}"),
                        enabled: ctx.has_active_slot && ctx.is_connected,
                        checked: ctx.raw_mouse_opted_in || ctx.raw_mouse_active,
                    });
                }
                ToolbarRightControlKind::Clipboard => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_TOGGLE_CLIPBOARD,
                        label: pick("双向剪贴板同步", "Clipboard Sync"),
                        enabled: true,
                        checked: ctx.clipboard_sync_enabled,
                    });
                }
                ToolbarRightControlKind::SendFile => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_SEND_FILE,
                        label: pick("发送文件到远程…", "Send File to Remote…"),
                        enabled: ctx.has_active_slot && ctx.is_connected,
                        checked: false,
                    });
                }
                ToolbarRightControlKind::DisplayTarget => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_DISPLAY_TARGET,
                        label: if zh {
                            format!("切换屏幕（{}）…", ctx.display_target_label)
                        } else {
                            format!("Display Target ({})…", ctx.display_target_label)
                        },
                        enabled: ctx.has_active_slot && ctx.has_display_targets,
                        checked: false,
                    });
                }
                ToolbarRightControlKind::DisplayMode => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_DISPLAY_MODE,
                        label: if zh {
                            format!("画质与分辨率（{}）…", ctx.display_mode_label)
                        } else {
                            format!("Display Mode ({})…", ctx.display_mode_label)
                        },
                        enabled: ctx.has_active_slot,
                        checked: false,
                    });
                }
                ToolbarRightControlKind::RefreshRate => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_REFRESH_RATE,
                        label: if zh {
                            format!("刷新率（{}）…", ctx.refresh_rate_label)
                        } else {
                            format!("Refresh Rate ({})…", ctx.refresh_rate_label)
                        },
                        enabled: ctx.has_active_slot,
                        checked: false,
                    });
                }
                ToolbarRightControlKind::ToggleAudio => {
                    items.push(ViewerMoreMenuEntry::Item {
                        id: ID_MORE_TOGGLE_AUDIO,
                        label: pick("远程声音", "Remote Audio"),
                        enabled: ctx.has_active_slot,
                        checked: ctx.audio_enabled,
                    });
                }
                ToolbarRightControlKind::Disconnect
                | ToolbarRightControlKind::More
                | ToolbarRightControlKind::ToggleFullScreen => {}
            }
        }
    }

    // 3. Window & Local Shortcuts (always surfaces both F11 and Ctrl+Alt+F clearly)
    if !items.is_empty() {
        items.push(ViewerMoreMenuEntry::Separator);
    }
    let fs_base = if ctx.is_fullscreen {
        if zh {
            "退出全屏"
        } else {
            "Exit Fullscreen"
        }
    } else if zh {
        "全屏显示"
    } else {
        "Fullscreen"
    };
    items.push(ViewerMoreMenuEntry::Item {
        id: ID_MORE_TOGGLE_FULLSCREEN,
        label: format!("{fs_base}\t{FULLSCREEN_SHORTCUT_HINT}"),
        enabled: true,
        checked: ctx.is_fullscreen,
    });
    if ctx.tabs.len() > 1 && !ctx.has_overflow_tabs {
        let max_n = ctx.tabs.len().min(4);
        let hint_label = if zh {
            format!("切换电脑标签\tCtrl+Alt+1..{max_n} / {HOST_SWITCH_CYCLE_HINT}")
        } else {
            format!("Switch Computer Tabs\tCtrl+Alt+1..{max_n} / {HOST_SWITCH_CYCLE_HINT}")
        };
        items.push(ViewerMoreMenuEntry::Item {
            id: 0,
            label: hint_label,
            enabled: false,
            checked: false,
        });
    }

    // 4. Send Shortcut to Remote (F11 + Windows Ctrl+Alt+Del)
    items.push(ViewerMoreMenuEntry::Separator);
    items.push(ViewerMoreMenuEntry::Item {
        id: 0,
        label: pick("发送到远程", "Send to Remote"),
        enabled: false,
        checked: false,
    });
    items.push(ViewerMoreMenuEntry::Item {
        id: ID_MORE_SEND_REMOTE_F11,
        label: pick("发送 F11 到远程", "Send F11 to Remote"),
        enabled: ctx.has_active_slot && ctx.is_connected,
        checked: false,
    });
    if !ctx.remote_host_os.trim().eq_ignore_ascii_case("macos") {
        items.push(ViewerMoreMenuEntry::Item {
            id: ID_MORE_SEND_REMOTE_CAD,
            label: pick("发送 Ctrl+Alt+Del 到远程", "Send Ctrl+Alt+Del to Remote"),
            enabled: ctx.has_active_slot && ctx.is_connected,
            checked: false,
        });
    }

    items
}

#[cfg(test)]
const PRODUCTION_TOOLBAR_PILL_LABELS: &[&str] = &[
    "实体主屏",
    "虚拟副屏",
    "声音开",
    "声音关",
    "静音",
    "剪贴板",
    "FPS鼠标",
    "FPS鼠标开",
    "释放鼠标 Ctrl+Alt+M",
    "更多 ⋯",
    "⋯",
    "传文件",
    "Send",
    "窗口",
    "全屏",
    "全屏 F11",
    "退出全屏",
    "退出全屏 F11",
    "断开",
    "断开连接",
    "重新连接",
    "匹配本机",
    "自动 60Hz",
    "自动 120Hz",
    "Primary",
    "Virtual",
    "Audio",
    "Muted",
    "Clip",
    "FPS Mouse",
    "FPS Mouse On",
    "Release Ctrl+Alt+M",
    "More ⋯",
    "Full",
    "Full F11",
    "Exit FS",
    "Exit FS F11",
    "End",
    "Reconnect",
    "Auto",
    "Auto 60Hz",
    "Auto 120Hz",
    "1080p",
    "1440p",
    "4K",
    "100%",
    "200%",
    "60Hz",
    "120Hz",
];

#[cfg(windows)]
mod win32 {
    use super::{
        FileTransferDirection, HeldRemoteInputState, ID_MORE_ADD_HOST, ID_MORE_DISPLAY_MODE,
        ID_MORE_DISPLAY_TARGET, ID_MORE_REFRESH_RATE, ID_MORE_SEND_FILE, ID_MORE_SEND_REMOTE_CAD,
        ID_MORE_SEND_REMOTE_F11, ID_MORE_SWITCH_TAB_BASE, ID_MORE_TOGGLE_AUDIO,
        ID_MORE_TOGGLE_CLIPBOARD, ID_MORE_TOGGLE_FULLSCREEN, ID_MORE_TOGGLE_RAW_MOUSE,
        MediaPushOutcome, MediaStatsMsg, MediaWorkerState, OnDemandPointerTimer,
        PointerTimerAction, RawMouseCaptureController, RawMouseTransition, SCROLL_IDLE_END_MS,
        ScrollPhaseTracker, ShortcutDispatch, TabBadgeMode, ToolbarControlCandidate,
        ToolbarRightControlKind, ToolbarTabSpec, UnlockBarFocusField, ViewerActiveSlotSummary,
        ViewerControlMsg, ViewerFileTransferState, ViewerLockUiState, ViewerMediaCmd,
        ViewerMediaQueue, ViewerMoreMenuContext, ViewerMoreMenuEntry, ViewerMoreMenuTabItem,
        ViewerPlayoutAction, ViewerSessionCoordinator, build_ctrl_alt_del_messages,
        build_remote_f11_messages, build_viewer_more_menu_items, evaluate_viewer_playout_step,
        flush_held_input_to_outgoing_slot, format_file_size, format_remote_lock_banner_text,
        handle_viewer_lock_or_file_control_i18n, is_raw_mouse_toggle_shortcut,
        is_remote_lock_live_unlock_available, plan_viewer_toolbar_layout, scale_px,
        should_show_viewer_canvas, toolbar_pill_text_inset_x, toolbar_pill_width,
    };
    use crate::clipboard;
    use crate::viewer::audio_player::ViewerAudioPlayer;
    use crate::viewer::client_conn::{
        ClientSlotEvent, DisconnectKind, ViewerSlotHandle, is_likely_wan_remote, spawn_viewer_slot,
    };
    use crate::viewer::display_planner::{
        ViewerDisplayMode, ViewerDisplayTarget, corrective_fallback_target, plan_display_target,
        recommended_auto_refresh_hz,
    };
    use crate::viewer::input_map::{
        FULLSCREEN_SHORTCUT_HINT, PointerCoalescer, RAW_MOUSE_SHORTCUT_HINT, VideoDestRect,
        ViewerShortcut, build_vela_modifiers, host_tab_shortcut_label, normalize_wheel_delta,
        vk_to_mac_keycode,
    };
    use crate::viewer::renderer::win32::{
        D3d11ViewerRenderer, RemoteCursorCache, decode_image_to_bgra,
    };
    use crate::viewer::renderer::{VideoColorRange, is_hdr_pq_color_space};
    use crate::viewer::saved_hosts::{SavedHost, SavedHostsStore, now_unix_secs};
    use crate::viewer::session_pool::{
        MAX_CONCURRENT_HOSTS, ViewerSessionPool, ViewerSlotCommand, ViewerSlotCommandKind,
    };
    use crate::viewer::video_decoder::win32::{DecodeOutcome, MfVideoDecoder};
    use bytes::Bytes;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender},
    };
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use vela_domain::ClipboardDedupRing;
    use vela_protocol::{
        ControlMessage, CursorUpdateHeader, DesktopStateKind, FastInputOp, FastInputPacket,
        InputEvent, MouseButton,
    };
    use vela_transport::playout_pacer::AdaptivePlayoutPacer;
    use windows::Win32::Foundation::{
        COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CLEARTYPE_QUALITY, ClientToScreen, CreateFontW, CreatePen, CreateSolidBrush,
        DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_MEDIUM,
        FW_SEMIBOLD, FillRect, GetMonitorInfoW, HDC, HFONT, HGDIOBJ, InvalidateRect,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, PS_SOLID, RoundRect,
        SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
        VK_SHIFT,
    };
    use windows::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE,
        RegisterRawInputDevices,
    };
    use windows::Win32::UI::Shell::{
        DragAcceptFiles, DragFinish, DragQueryFileW, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
        FOS_PATHMUSTEXIST, FileOpenDialog, HDROP, IFileOpenDialog, SIGDN_FILESYSPATH,
        ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, ClipCursor, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, GetClientRect,
        GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowLongW, GetWindowRect,
        HCURSOR, HMENU, IDC_ARROW, IsIconic, KillTimer, LoadCursorW, MF_CHECKED, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE,
        SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOOWNERZORDER, SWP_NOZORDER,
        SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        SetWindowTextW, ShowCursor, ShowWindow, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_TOPALIGN, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_ACTIVATEAPP, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE,
        WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
        WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
        WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
        WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_CHILD,
        WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    pub const WM_VIEWER_CMD: u32 = WM_APP + 201;
    const WM_VIEWER_NET_EVENT: u32 = WM_APP + 202;
    const WM_VIEWER_MEDIA_STATS: u32 = WM_APP + 203;
    const WM_VIEWER_CURSOR_READY: u32 = WM_APP + 204;
    const TIMER_POINTER_FLUSH: usize = 1;
    const TIMER_HUD_AUTOHIDE: usize = 2;
    const TIMER_RESIZE_DEBOUNCE: usize = 3;
    const TIMER_FOCUS_NOTICE_CLEAR: usize = 4;
    const TIMER_SCROLL_END: usize = 5;
    const TIMER_HANDOFF_RECONNECT: usize = 6;

    const TOOLBAR_BASE_H: i32 = 42;
    const UNLOCK_BAR_BASE_H: i32 = 38;
    const FILE_BAR_BASE_H: i32 = 36;
    const ID_MENU_DISPLAY_BASE: u32 = 4000;
    const ID_MENU_MODE_BASE: u32 = 4100;
    const ID_MENU_REFRESH_AUTO: u32 = 4200;
    const ID_MENU_REFRESH_60: u32 = 4201;
    const ID_MENU_REFRESH_120: u32 = 4202;

    fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r))
    }

    fn create_toolbar_font(dpi: u32) -> HFONT {
        let font_h = -scale_px(12, dpi);
        unsafe {
            CreateFontW(
                font_h,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            )
        }
    }

    fn now_unix_us() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

    fn key_down(vk: u16) -> bool {
        (unsafe { GetKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
    }

    fn current_modifiers() -> (bool, bool, bool, bool) {
        (
            key_down(VK_SHIFT.0),
            key_down(VK_CONTROL.0),
            key_down(VK_MENU.0),
            key_down(VK_LWIN.0) || key_down(VK_RWIN.0),
        )
    }

    fn is_in_rect(r: RECT, x: i32, y: i32) -> bool {
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    #[derive(Clone)]
    enum ToolbarHitAction {
        SwitchSlot(String),
        CloseSlot(String),
        CancelConnectingSlot(String),
        ReconnectSlot(String),
        ReconnectLast,
        AddHost,
        DisplayTargetMenu(RECT),
        DisplayModeMenu(RECT),
        RefreshMenu(RECT),
        MoreMenu(RECT),
        ToggleAudio,
        ToggleClipboard,
        ToggleRawMouse,
        SendFile,
        ToggleFullScreen,
        DisconnectActive,
        ConfirmFocusBorrow,
        FocusUnlockUsername,
        FocusUnlockPassword,
        SubmitRemoteUnlock,
        SendCtrlAltDel,
        AcceptIncomingFile(u64),
        DeclineIncomingFile(u64),
        RevealReceivedFile,
        DismissFileBanner,
    }

    struct ToolbarHitBox {
        rect: RECT,
        action: ToolbarHitAction,
        hover_hint: Option<String>,
    }

    struct PendingCursorMsg {
        slot_id: String,
        conn_gen: u64,
        header: CursorUpdateHeader,
        png: Bytes,
    }

    enum NetUiMsg {
        Connected {
            slot_id: String,
            conn_gen: u64,
            remote_label: String,
            fingerprint: String,
        },
        Disconnected {
            slot_id: String,
            conn_gen: u64,
            kind: DisconnectKind,
            reason: String,
        },
        Control {
            slot_id: String,
            conn_gen: u64,
            msg: ControlMessage,
        },
        FileReceived {
            slot_id: String,
            conn_gen: u64,
            transfer_id: u64,
            filename: String,
            saved_path: Option<std::path::PathBuf>,
            size_bytes: u64,
            error: String,
        },
        OutboundOfferReady {
            slot_id: String,
            conn_gen: u64,
            transfer_id: u64,
            path: std::path::PathBuf,
            filename: String,
            size_bytes: u64,
            sha256_hex: String,
        },
        OutboundOfferError {
            slot_id: String,
            conn_gen: u64,
            message: String,
        },
    }

    /// Dedicated D3D11 + Media Foundation video decode/present worker thread.
    struct MediaWorkerHandle {
        queue: ViewerMediaQueue,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MediaWorkerHandle {
        fn spawn(
            canvas_hwnd: HWND,
            root_hwnd: HWND,
            stats_out: Arc<Mutex<Option<MediaStatsMsg>>>,
            active_conn_gen: Arc<AtomicU64>,
            on_request_keyframe: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            let queue = ViewerMediaQueue::new();
            let queue_rx = queue.clone();
            let canvas_raw = canvas_hwnd.0 as isize;
            let root_raw = root_hwnd.0 as isize;
            let thread = std::thread::Builder::new()
                .name("vela-viewer-media".to_string())
                .spawn(move || {
                    let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                    let hwnd_c = HWND(canvas_raw as *mut core::ffi::c_void);
                    let mut rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd_c, &mut rect);
                    }
                    let cw = (rect.right - rect.left).max(2) as u32;
                    let ch = (rect.bottom - rect.top).max(2) as u32;

                    let mut renderer = match D3d11ViewerRenderer::new_for_hwnd(hwnd_c, cw, ch) {
                        Ok(r) => r,
                        Err(err) => {
                            tracing::error!("D3d11ViewerRenderer init failed: {err:#}");
                            if co_ok {
                                unsafe { CoUninitialize() };
                            }
                            return;
                        }
                    };
                    let mut decoder =
                        match MfVideoDecoder::new(renderer.device(), renderer.context()) {
                            Ok(d) => d,
                            Err(err) => {
                                tracing::error!("MfVideoDecoder init failed: {err:#}");
                                if co_ok {
                                    unsafe { CoUninitialize() };
                                }
                                return;
                            }
                        };

                    renderer.clear_black();
                    let playout_origin = Instant::now();
                    let mut worker_state = MediaWorkerState::new(playout_origin);
                    let mut playout_pacer = AdaptivePlayoutPacer::new(60);
                    let mut last_video_conn_gen = 0u64;
                    let mut last_kf_req = Instant::now() - Duration::from_secs(5);

                    while let Some(cmd) = queue_rx.recv() {
                        match cmd {
                            ViewerMediaCmd::Shutdown => break,
                            ViewerMediaCmd::Resize(w, h) => {
                                renderer.resize(w, h);
                            }
                            ViewerMediaCmd::SetColorSpace {
                                is_hdr_pq,
                                color_range,
                            } => {
                                worker_state.on_set_color_space(is_hdr_pq, color_range);
                            }
                            ViewerMediaCmd::SoftReconnect => {
                                decoder.hard_reset();
                                worker_state.on_reset(Instant::now());
                            }
                            ViewerMediaCmd::Reset => {
                                decoder.hard_reset();
                                playout_pacer.reset();
                                last_video_conn_gen = 0;
                                worker_state.on_reset(Instant::now());
                                renderer.clear_black();
                            }
                            ViewerMediaCmd::StillFrame {
                                conn_gen,
                                header,
                                payload,
                            } => {
                                if active_conn_gen.load(Ordering::Acquire) != conn_gen {
                                    continue;
                                }
                                if !worker_state.should_accept_still(header.gop_id, header.frame_id)
                                {
                                    continue;
                                }
                                if let Ok((w, h, bgra)) = decode_image_to_bgra(&payload)
                                    && active_conn_gen.load(Ordering::Acquire) == conn_gen
                                    && renderer.present_still_bgra(w, h, &bgra).is_ok()
                                    && let Some(msg) = worker_state.on_still_presented(
                                        conn_gen,
                                        w,
                                        h,
                                        Instant::now(),
                                    )
                                {
                                    if let Ok(mut slot) = stats_out.lock() {
                                        *slot = Some(msg);
                                    }
                                    let target = HWND(root_raw as *mut core::ffi::c_void);
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(target),
                                            WM_VIEWER_MEDIA_STATS,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            }
                            ViewerMediaCmd::VideoFrame {
                                conn_gen,
                                header,
                                payload,
                                received_at,
                            } => {
                                if active_conn_gen.load(Ordering::Acquire) != conn_gen {
                                    continue;
                                }
                                if conn_gen != last_video_conn_gen {
                                    playout_pacer.reset();
                                    last_video_conn_gen = conn_gen;
                                }
                                match decoder.decode(&header, &payload) {
                                    DecodeOutcome::Decoded(frame) => {
                                        if active_conn_gen.load(Ordering::Acquire) != conn_gen {
                                            continue;
                                        }
                                        let action = evaluate_viewer_playout_step(
                                            &mut playout_pacer,
                                            header.pts_us,
                                            received_at,
                                            Instant::now(),
                                            playout_origin,
                                            queue_rx.queued_len(),
                                        );
                                        match action {
                                            ViewerPlayoutAction::DropStaleDisplayFrame => {
                                                continue;
                                            }
                                            ViewerPlayoutAction::WaitAndPresent(delay) => {
                                                if !queue_rx.wait_pacing_interruptible(delay)
                                                    || active_conn_gen.load(Ordering::Acquire)
                                                        != conn_gen
                                                {
                                                    continue;
                                                }
                                            }
                                            ViewerPlayoutAction::PresentNow => {}
                                        }
                                        let _ = renderer.present_video_texture_with_range(
                                            &frame.texture,
                                            frame.subresource,
                                            frame.width,
                                            frame.height,
                                            frame.is_p010,
                                            worker_state.is_hdr_pq(),
                                            worker_state.color_range(),
                                        );
                                        if let Some(msg) = worker_state.on_video_presented(
                                            conn_gen,
                                            header.gop_id,
                                            header.frame_id,
                                            frame.width,
                                            frame.height,
                                            header.codec,
                                            frame.is_hw_gpu,
                                            Instant::now(),
                                        ) {
                                            if let Ok(mut slot) = stats_out.lock() {
                                                *slot = Some(msg);
                                            }
                                            let target = HWND(root_raw as *mut core::ffi::c_void);
                                            unsafe {
                                                let _ = PostMessageW(
                                                    Some(target),
                                                    WM_VIEWER_MEDIA_STATS,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                        }
                                    }
                                    DecodeOutcome::NeedsKeyframe => {
                                        if last_kf_req.elapsed() >= Duration::from_millis(280) {
                                            last_kf_req = Instant::now();
                                            on_request_keyframe();
                                        }
                                    }
                                    DecodeOutcome::Error(err) => {
                                        tracing::warn!("Viewer video decode error: {err}");
                                        if last_kf_req.elapsed() >= Duration::from_millis(280) {
                                            last_kf_req = Instant::now();
                                            on_request_keyframe();
                                        }
                                    }
                                    DecodeOutcome::IgnoredStale | DecodeOutcome::NoOutputYet => {}
                                }
                            }
                        }
                    }

                    drop(decoder);
                    drop(renderer);
                    if co_ok {
                        unsafe { CoUninitialize() };
                    }
                })
                .ok();
            Self { queue, thread }
        }

        fn resize(&self, w: u32, h: u32) {
            self.queue.send_resize(w, h);
        }

        fn set_color_space(&self, is_hdr_pq: bool, color_range: VideoColorRange) {
            self.queue.send_color_space(is_hdr_pq, color_range);
        }

        fn soft_reconnect(&self) {
            self.queue.send_soft_reconnect();
        }

        fn reset(&self) {
            self.queue.send_reset();
        }

        fn shutdown(&mut self) {
            self.queue.send_shutdown();
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    impl Drop for MediaWorkerHandle {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    struct ViewerState {
        root_hwnd: HWND,
        canvas_hwnd: HWND,
        rt_handle: tokio::runtime::Handle,
        saved_store: Arc<SavedHostsStore>,
        custom_relay_url: Arc<std::sync::RwLock<String>>,
        is_zh: Arc<AtomicBool>,
        on_request_add_host: Arc<dyn Fn() + Send + Sync>,
        on_slots_changed: Arc<dyn Fn(Vec<ViewerActiveSlotSummary>) + Send + Sync>,

        cmd_rx: Receiver<ViewerControlMsg>,
        net_rx: Receiver<NetUiMsg>,
        net_tx: std::sync::mpsc::Sender<NetUiMsg>,
        stats_slot: Arc<Mutex<Option<MediaStatsMsg>>>,
        cursor_queue: Arc<Mutex<Vec<PendingCursorMsg>>>,

        pool: Arc<ViewerSessionPool>,
        slots: RefCell<HashMap<String, ViewerSlotHandle>>,
        coordinator: RefCell<ViewerSessionCoordinator>,
        active_conn_gen: Arc<AtomicU64>,
        slot_lock_states: RefCell<HashMap<String, ViewerLockUiState>>,
        slot_file_states: RefCell<HashMap<String, ViewerFileTransferState>>,
        pending_handoff_deadlines: RefCell<HashMap<String, Instant>>,
        active_kf_slot: Arc<Mutex<Option<ViewerSlotHandle>>>,
        media: RefCell<Option<MediaWorkerHandle>>,
        audio: Arc<ViewerAudioPlayer>,
        cursor_cache: RefCell<RemoteCursorCache>,
        coalescer: RefCell<PointerCoalescer>,
        pointer_timer: RefCell<OnDemandPointerTimer>,
        scroll_tracker: RefCell<ScrollPhaseTracker>,
        raw_mouse: RefCell<RawMouseCaptureController>,
        raw_cursor_hidden_locally: Cell<bool>,
        held_input: RefCell<HeldRemoteInputState>,
        releasing_capture_internally: Cell<bool>,

        clipboard_sync_enabled: RefCell<bool>,
        clipboard_dedup: RefCell<ClipboardDedupRing>,

        saved_window_style: RefCell<i32>,
        saved_window_ex_style: RefCell<i32>,
        saved_window_rect: RefCell<RECT>,
        hit_boxes: RefCell<Vec<ToolbarHitBox>>,
        hovered_toolbar_hint: RefCell<Option<String>>,
        overflow_toolbar_controls: RefCell<Vec<ToolbarRightControlKind>>,
        has_overflow_toolbar_tabs: Cell<bool>,
        add_host_toolbar_overflowed: Cell<bool>,
        last_disconnected_host: RefCell<Option<SavedHost>>,
    }

    impl ViewerState {
        fn is_zh(&self) -> bool {
            self.is_zh.load(Ordering::Relaxed)
        }

        fn is_fullscreen(&self) -> bool {
            self.coordinator.borrow().is_fullscreen()
        }

        fn dpi(&self) -> u32 {
            let d = unsafe { GetDpiForWindow(self.root_hwnd) };
            if d == 0 { 96 } else { d }
        }

        fn toolbar_height(&self) -> i32 {
            let (is_fs, hud_vis) = {
                let c = self.coordinator.borrow();
                (c.is_fullscreen(), c.hud_visible())
            };
            if is_fs {
                if hud_vis {
                    scale_px(TOOLBAR_BASE_H, self.dpi())
                } else {
                    0
                }
            } else {
                scale_px(TOOLBAR_BASE_H, self.dpi())
            }
        }

        fn active_slot_shows_unlock_bar(&self) -> bool {
            let Some(slot) = self.pool.active_slot() else {
                return false;
            };
            if !slot.is_connected {
                return false;
            }
            self.slot_lock_states
                .borrow()
                .get(&slot.id)
                .is_some_and(|st| st.should_show_unlock_bar(&slot.host_os))
        }

        fn active_unlock_bar_has_focus(&self) -> bool {
            let Some(slot) = self.pool.active_slot() else {
                return false;
            };
            if !slot.is_connected {
                return false;
            }
            self.slot_lock_states
                .borrow()
                .get(&slot.id)
                .is_some_and(|st| {
                    st.should_show_unlock_bar(&slot.host_os)
                        && st.focused_field != UnlockBarFocusField::None
                })
        }

        fn unlock_bar_height(&self) -> i32 {
            if self.active_slot_shows_unlock_bar() {
                scale_px(UNLOCK_BAR_BASE_H, self.dpi())
            } else {
                0
            }
        }

        fn active_slot_shows_file_bar(&self) -> bool {
            let Some(slot) = self.pool.active_slot() else {
                return false;
            };
            self.slot_file_states
                .borrow()
                .get(&slot.id)
                .is_some_and(ViewerFileTransferState::has_visible_bar)
        }

        fn file_bar_height(&self) -> i32 {
            if self.active_slot_shows_file_bar() {
                scale_px(FILE_BAR_BASE_H, self.dpi())
            } else {
                0
            }
        }

        fn active_handle(&self) -> Option<ViewerSlotHandle> {
            let id = self.pool.active_slot_id()?;
            self.slots.borrow().get(&id).cloned()
        }

        fn sync_active_conn_gen(&self) {
            let active_id = self.pool.active_slot_id();
            let active_gen = self
                .coordinator
                .borrow()
                .active_generation(active_id.as_deref());
            self.active_conn_gen.store(active_gen, Ordering::Release);
        }

        fn sync_active_kf_handle(&self) {
            let handle = self.active_handle();
            if let Ok(mut g) = self.active_kf_slot.lock() {
                *g = handle;
            }
            self.sync_active_conn_gen();
        }

        fn notify_slots_changed(&self) {
            let active_id = self.pool.active_slot_id();
            let list: Vec<ViewerActiveSlotSummary> = self
                .pool
                .ordered_slots()
                .into_iter()
                .map(|s| ViewerActiveSlotSummary {
                    is_active: active_id.as_deref() == Some(s.id.as_str()),
                    id: s.id,
                    name: s.host_name,
                    host_os: s.host_os,
                    is_connected: s.is_connected,
                    is_connecting: s.is_connecting,
                    is_disconnected: s.is_disconnected,
                    has_received_first_frame: s.has_received_first_frame,
                    disconnect_kind: s
                        .disconnect_kind
                        .map(|k| k.as_wire_str().to_string())
                        .unwrap_or_default(),
                    status_text: s.status_text,
                    live_fps: s.live_fps,
                    live_rtt_ms: s.live_rtt_ms,
                })
                .collect();
            (self.on_slots_changed)(list);
        }

        fn active_remote_scale(&self) -> u8 {
            self.pool
                .active_slot()
                .map(|s| s.remote_resolved_scale.max(1))
                .unwrap_or(1)
        }

        fn reapply_active_cursor_for_dpi(&self, dpi: u32) {
            let remote_scale = self.active_remote_scale();
            let cur = self
                .cursor_cache
                .borrow_mut()
                .reapply_for_scale(dpi.max(96), remote_scale);
            unsafe {
                SetCursor(cur);
            }
        }

        fn reapply_active_cursor_for_scale(&self) {
            self.reapply_active_cursor_for_dpi(self.dpi());
        }

        /// Shows the D3D11 video canvas only when the active slot has both completed `HelloAck`
        /// handshake AND rendered its first video/still frame; otherwise keeps `canvas_hwnd` hidden
        /// so `root_hwnd` paints a clean status / pairing-rejected / reconnect overlay card.
        fn sync_canvas_visibility(&self) {
            let active = self.pool.active_slot();
            let show_video = should_show_viewer_canvas(active.as_ref());
            unsafe {
                let _ = ShowWindow(self.canvas_hwnd, if show_video { SW_SHOW } else { SW_HIDE });
            }
        }

        fn layout_children(&self) {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.root_hwnd, &mut rc);
            }
            let total_w = (rc.right - rc.left).max(2);
            let total_h = (rc.bottom - rc.top).max(2);
            let tb_h = self.toolbar_height();
            let ub_h = self.unlock_bar_height();
            let fb_h = self.file_bar_height();
            let canvas_y = if self.is_fullscreen() {
                ub_h + fb_h
            } else {
                tb_h + ub_h + fb_h
            };
            let canvas_h = (total_h - canvas_y).max(2);

            unsafe {
                let _ = SetWindowPos(
                    self.canvas_hwnd,
                    None,
                    0,
                    canvas_y,
                    total_w,
                    canvas_h,
                    SWP_NOZORDER,
                );
            }
            if let Some(ref media) = *self.media.borrow() {
                media.resize(total_w as u32, canvas_h as u32);
            }
            unsafe {
                let _ = InvalidateRect(Some(self.root_hwnd), None, false);
            }
        }

        fn repaint_toolbar(&self) {
            let zh = self.is_zh();
            let base = if zh {
                "Vela · 其他电脑"
            } else {
                "Vela · Other Computers"
            };
            let title = match self.pool.active_slot() {
                Some(slot) if !slot.host_name.is_empty() => {
                    format!("{base} · {}", slot.host_name)
                }
                _ => base.to_string(),
            };
            unsafe {
                let _ = SetWindowTextW(self.root_hwnd, &HSTRING::from(title.as_str()));
                let _ = InvalidateRect(Some(self.root_hwnd), None, false);
            }
        }

        fn restore_focus_for_active_tab(&self) {
            if self.active_unlock_bar_has_focus() {
                unsafe {
                    let _ = SetFocus(Some(self.root_hwnd));
                }
                return;
            }
            let active = self.pool.active_slot();
            let show_video = should_show_viewer_canvas(active.as_ref());
            let target = if show_video {
                self.canvas_hwnd
            } else {
                self.root_hwnd
            };
            unsafe {
                let _ = SetFocus(Some(target));
            }
        }

        fn bring_to_front(&self) {
            unsafe {
                if IsIconic(self.root_hwnd).as_bool() {
                    let _ = ShowWindow(self.root_hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(self.root_hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(self.root_hwnd);
            }
            self.restore_focus_for_active_tab();
        }

        fn release_capture_safe(&self) {
            self.releasing_capture_internally.set(true);
            unsafe {
                let _ = ReleaseCapture();
            }
            self.releasing_capture_internally.set(false);
        }

        fn apply_pointer_timer_action(&self, action: PointerTimerAction) {
            match action {
                PointerTimerAction::NoChange => {}
                PointerTimerAction::Arm => unsafe {
                    let _ = SetTimer(Some(self.root_hwnd), TIMER_POINTER_FLUSH, 8, None);
                },
                PointerTimerAction::Disarm => unsafe {
                    let _ = KillTimer(Some(self.root_hwnd), TIMER_POINTER_FLUSH);
                },
            }
        }

        fn disarm_pointer_flush_timer(&self) {
            let action = self.pointer_timer.borrow_mut().on_flush_or_clear();
            self.apply_pointer_timer_action(action);
        }

        fn clear_scroll_phase_timer(&self) {
            unsafe {
                let _ = KillTimer(Some(self.root_hwnd), TIMER_SCROLL_END);
            }
        }

        fn flush_scroll_end_to_slot(&self, slot_id: Option<&str>) {
            self.clear_scroll_phase_timer();
            if let Some(pkt) = self.scroll_tracker.borrow_mut().end_if_active()
                && let Some(id) = slot_id
                && let Some(h) = self.slots.borrow().get(id)
            {
                h.send_fast_input(pkt);
            }
        }

        fn can_capture_raw_mouse(&self) -> bool {
            let slot_ready = self
                .pool
                .active_slot()
                .is_some_and(|s| s.is_connected && s.has_received_first_frame);
            if !slot_ready {
                return false;
            }
            let fg = unsafe { GetForegroundWindow() };
            fg == self.root_hwnd || fg == self.canvas_hwnd
        }

        fn update_raw_mouse_clip_rect(&self) {
            let mut rc = RECT::default();
            unsafe {
                if GetClientRect(self.canvas_hwnd, &mut rc).is_err() {
                    return;
                }
            }
            let mut tl = POINT {
                x: rc.left,
                y: rc.top,
            };
            let mut br = POINT {
                x: rc.right.max(rc.left + 1),
                y: rc.bottom.max(rc.top + 1),
            };
            unsafe {
                let _ = ClientToScreen(self.canvas_hwnd, &mut tl);
                let _ = ClientToScreen(self.canvas_hwnd, &mut br);
                let clip = RECT {
                    left: tl.x,
                    top: tl.y,
                    right: br.x,
                    bottom: br.y,
                };
                let _ = ClipCursor(Some(&clip));
            }
        }

        fn apply_raw_mouse_transition(&self, transition: RawMouseTransition) {
            match transition {
                RawMouseTransition::NoChange => {}
                RawMouseTransition::Enter => {
                    let rid = RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x02,
                        dwFlags: RAWINPUTDEVICE_FLAGS(0),
                        hwndTarget: self.canvas_hwnd,
                    };
                    let reg = unsafe {
                        RegisterRawInputDevices(
                            &[rid],
                            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                        )
                    };
                    if let Err(err) = reg {
                        tracing::warn!("RegisterRawInputDevices(mouse) failed: {err:?}");
                        self.raw_mouse.borrow_mut().rollback_enter();
                        return;
                    }
                    self.update_raw_mouse_clip_rect();
                    if !self.raw_cursor_hidden_locally.get() {
                        unsafe {
                            ShowCursor(false);
                        }
                        self.raw_cursor_hidden_locally.set(true);
                    }
                    unsafe {
                        SetCursor(None);
                    }
                    tracing::info!(
                        "Viewer raw relative mouse capture enabled (Ctrl+Alt+M / Alt+Tab to release)"
                    );
                }
                RawMouseTransition::Exit => {
                    let rid = RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x02,
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: HWND::default(),
                    };
                    unsafe {
                        let _ = RegisterRawInputDevices(
                            &[rid],
                            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                        );
                        let _ = ClipCursor(None);
                    }
                    if self.raw_cursor_hidden_locally.get() {
                        unsafe {
                            ShowCursor(true);
                        }
                        self.raw_cursor_hidden_locally.set(false);
                    }
                    let cur = self.cursor_cache.borrow().current_cursor();
                    unsafe {
                        SetCursor(cur);
                    }
                    tracing::info!("Viewer raw relative mouse capture released");
                }
            }
        }

        fn toggle_raw_mouse_opt_in(&self) {
            let can_capture = self.can_capture_raw_mouse();
            let tr = self.raw_mouse.borrow_mut().toggle_opt_in(can_capture);
            self.apply_raw_mouse_transition(tr);
            self.repaint_toolbar();
        }

        fn release_raw_mouse_capture(&self, clear_opt_in: bool) {
            let was_opted_in = self.raw_mouse.borrow().is_opted_in();
            let tr = self.raw_mouse.borrow_mut().force_release(clear_opt_in);
            let changed =
                !matches!(tr, RawMouseTransition::NoChange) || (clear_opt_in && was_opted_in);
            self.apply_raw_mouse_transition(tr);
            if changed {
                self.repaint_toolbar();
            }
        }

        /// Flushes held remote keys and mouse buttons strictly to `slot_id` (BEFORE any active
        /// slot mutation or disconnect so outgoing-host releases never leak onto an incoming host).
        fn release_held_input_to_slot(&self, slot_id: Option<&str>, allow_release_capture: bool) {
            self.flush_scroll_end_to_slot(slot_id);
            self.coalescer.borrow_mut().clear();
            self.disarm_pointer_flush_timer();
            let slots = self.slots.borrow();
            let had_capture = flush_held_input_to_outgoing_slot(
                &mut self.held_input.borrow_mut(),
                slot_id,
                |id, ev| {
                    if let Some(h) = slots.get(id) {
                        h.send_control(ControlMessage::Input(ev));
                    }
                },
            );
            drop(slots);
            if allow_release_capture && had_capture {
                self.release_capture_safe();
            }
        }

        fn release_held_input_to_active_slot(&self, allow_release_capture: bool) {
            let active_id = self.pool.active_slot_id();
            self.release_held_input_to_slot(active_id.as_deref(), allow_release_capture);
        }

        fn reset_shared_pipeline(&self) {
            self.release_raw_mouse_capture(true);
            self.clear_scroll_phase_timer();
            self.scroll_tracker.borrow_mut().clear_without_emitting();
            if let Ok(mut q) = self.cursor_queue.lock() {
                q.clear();
            }
            if let Ok(mut st) = self.stats_slot.lock() {
                *st = None;
            }
            if let Some(ref media) = *self.media.borrow() {
                media.reset();
            }
            self.audio.reset_stream();
            self.cursor_cache.borrow_mut().reset();
            self.coalescer.borrow_mut().clear();
            self.disarm_pointer_flush_timer();
            // Any outgoing-slot releases were already flushed prior to pool mutation; clear any
            // residual local state without emitting orphan ups to the incoming slot.
            self.held_input.borrow_mut().clear_without_emitting();
        }

        fn apply_local_audio_state(&self) {
            match self.pool.active_slot() {
                Some(slot) if slot.is_connected && slot.audio_enabled => {
                    self.audio.set_muted(false);
                    self.audio.start();
                }
                _ => {
                    self.audio.set_muted(true);
                    self.audio.stop();
                }
            }
        }

        fn execute_slot_commands(&self, cmds: &[ViewerSlotCommand]) {
            let slots = self.slots.borrow();
            for cmd in cmds {
                let Some(handle) = slots.get(&cmd.slot_id) else {
                    continue;
                };
                match &cmd.kind {
                    ViewerSlotCommandKind::VideoStreamPaused(paused) => {
                        handle.send_control(ControlMessage::VideoStreamControl { paused: *paused });
                    }
                    ViewerSlotCommandKind::AudioEnabled(enabled) => {
                        handle.send_control(ControlMessage::AudioControl { enabled: *enabled });
                    }
                    ViewerSlotCommandKind::RequestKeyframe => {
                        handle.send_control(ControlMessage::RequestKeyframe);
                    }
                    ViewerSlotCommandKind::DisplayTarget(target) => {
                        handle.send_control(ControlMessage::DisplayTargetControl {
                            target: target.clone(),
                        });
                    }
                }
            }
        }

        fn current_monitor_info(&self) -> (f64, f64, f64, u16) {
            let dpi = self.dpi();
            let scale = (f64::from(dpi) / 96.0).clamp(1.0, 2.0);
            let hmon = unsafe { MonitorFromWindow(self.root_hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (mw, mh) = if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
                let pw = (mi.rcMonitor.right - mi.rcMonitor.left).max(640) as f64;
                let ph = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480) as f64;
                (pw / scale, ph / scale)
            } else {
                (1920.0, 1080.0)
            };
            (mw, mh, scale, 120)
        }

        fn plan_target_for(
            &self,
            mode: ViewerDisplayMode,
            host_os: &str,
            is_wan: bool,
        ) -> ViewerDisplayTarget {
            let (mw, mh, scale, _) = self.current_monitor_info();
            let is_fs = self.is_fullscreen();
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.canvas_hwnd, &mut rc);
            }
            let cw = ((rc.right - rc.left).max(640) as f64) / scale;
            let ch = ((rc.bottom - rc.top).max(360) as f64) / scale;
            plan_display_target(
                mode,
                if is_fs { mw } else { cw },
                if is_fs { mh } else { ch },
                scale,
                is_fs,
                host_os,
                Some((mw, mh)),
                is_wan,
            )
        }

        fn effective_refresh_hz(&self, pref_hz: u16, rtt_ms: Option<u32>, is_wan: bool) -> u16 {
            if pref_hz >= 30 {
                return pref_hz.min(120);
            }
            let (_, _, _, screen_max) = self.current_monitor_info();
            recommended_auto_refresh_hz(screen_max, rtt_ms, is_wan)
        }

        fn connect_host(&self, host: SavedHost) {
            self.bring_to_front();
            // Flush held keys + mouse buttons to the outgoing active slot BEFORE pool mutation!
            self.release_held_input_to_active_slot(true);
            let open = self.pool.open_slot(host.clone());
            if open.at_capacity {
                self.repaint_toolbar();
                return;
            }
            if open.did_switch_existing {
                self.activate_switched_slot(&open.commands);
                return;
            }

            if open.did_reopen_disconnected {
                self.coordinator.borrow_mut().invalidate_slot(&open.slot_id);
                if let Some(prev) = self.slots.borrow_mut().remove(&open.slot_id) {
                    prev.disconnect();
                }
            }

            self.active_conn_gen.store(0, Ordering::Release);
            self.execute_slot_commands(&open.commands);
            self.reset_shared_pipeline();
            *self.last_disconnected_host.borrow_mut() = None;
            let conn_gen = self
                .coordinator
                .borrow_mut()
                .allocate_generation(&open.slot_id);
            self.spawn_slot_connection_with_gen(open.slot_id, host, conn_gen);
        }

        fn cancel_connecting_slot(&self, slot_id: &str) {
            self.pending_handoff_deadlines.borrow_mut().remove(slot_id);
            let Some(was_active) = self
                .coordinator
                .borrow_mut()
                .cancel_connecting_slot(&self.pool, slot_id)
            else {
                return;
            };
            if let Some(mut st) = self.slot_lock_states.borrow_mut().remove(slot_id) {
                st.clear_secrets();
            }
            self.sync_active_conn_gen();
            if let Some(prev) = self.slots.borrow_mut().remove(slot_id) {
                prev.disconnect();
            }
            self.sync_active_kf_handle();
            if was_active {
                self.reset_shared_pipeline();
                self.audio.stop();
                if self.is_fullscreen() {
                    self.set_fullscreen(false);
                }
            }
            self.sync_canvas_visibility();
            self.restore_focus_for_active_tab();
            self.repaint_toolbar();
            self.notify_slots_changed();
        }

        fn reconnect_slot(&self, slot_id: &str) {
            if let Some(state) = self.slot_file_states.borrow_mut().get_mut(slot_id) {
                state.reset_on_disconnect(self.is_zh());
            }
            self.pending_handoff_deadlines.borrow_mut().remove(slot_id);
            if self.pool.is_slot_active(slot_id) {
                self.release_held_input_to_slot(Some(slot_id), true);
            }
            if let Some(prev) = self.slots.borrow_mut().remove(slot_id) {
                prev.disconnect();
            }
            let Some(plan) = self
                .coordinator
                .borrow_mut()
                .begin_in_place_retry(&self.pool, slot_id)
            else {
                return;
            };
            self.active_conn_gen.store(0, Ordering::Release);
            self.execute_slot_commands(&plan.switch_commands);
            if plan.is_active {
                self.reset_shared_pipeline();
            }
            self.spawn_slot_connection_with_gen(slot_id.to_string(), plan.host, plan.conn_gen);
            self.bring_to_front();
        }

        fn spawn_slot_connection_with_gen(&self, slot_id: String, host: SavedHost, conn_gen: u64) {
            self.spawn_slot_connection_inner(slot_id, host, conn_gen, false);
        }

        fn spawn_slot_connection_inner(
            &self,
            slot_id: String,
            host: SavedHost,
            conn_gen: u64,
            preserve_handoff_lock_state: bool,
        ) {
            if !preserve_handoff_lock_state
                && let Some(mut st) = self.slot_lock_states.borrow_mut().remove(&slot_id)
            {
                st.clear_secrets();
            }
            self.sync_active_conn_gen();

            let initial_target = self.plan_target_for(host.display_mode, &host.host_os, false);
            let target_hz = self.effective_refresh_hz(host.preferred_refresh_hz, None, false);
            self.pool.update_slot(&slot_id, |s| {
                s.last_requested_target = Some(initial_target);
                s.last_applied_refresh_hz = target_hz;
                s.did_auto_correct_dpi = false;
            });

            let relay = self
                .custom_relay_url
                .read()
                .ok()
                .map(|r| r.clone())
                .filter(|s| !s.trim().is_empty());

            let pool_cb = Arc::clone(&self.pool);
            let active_conn_gen_cb = Arc::clone(&self.active_conn_gen);
            let audio_cb = Arc::clone(&self.audio);
            let media_queue_opt = self.media.borrow().as_ref().map(|m| m.queue.clone());
            let kf_slot_cb = Arc::clone(&self.active_kf_slot);
            let last_kf_drop_ms = Arc::new(AtomicU64::new(0));
            let cursor_q_cb = Arc::clone(&self.cursor_queue);
            let net_tx_cb = self.net_tx.clone();
            let root_raw = self.root_hwnd.0 as isize;

            let handle = spawn_viewer_slot(
                &self.rt_handle,
                slot_id.clone(),
                host,
                initial_target,
                target_hz,
                relay,
                move |event| match event {
                    ClientSlotEvent::VideoFrame {
                        slot_id,
                        header,
                        payload,
                    } => {
                        if active_conn_gen_cb.load(Ordering::Acquire) != conn_gen
                            || !pool_cb.is_slot_active(&slot_id)
                        {
                            return;
                        }
                        if let Some(ref queue) = media_queue_opt
                            && queue.push_video_for_gen(conn_gen, header, payload)
                                == MediaPushOutcome::DroppedNeedsKeyframe
                        {
                            let now_ms = now_unix_us() / 1_000;
                            let prev = last_kf_drop_ms.load(Ordering::Relaxed);
                            if now_ms.saturating_sub(prev) >= 280
                                && last_kf_drop_ms
                                    .compare_exchange(
                                        prev,
                                        now_ms,
                                        Ordering::SeqCst,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                                && let Ok(g) = kf_slot_cb.lock()
                                && let Some(ref h) = *g
                            {
                                h.send_control(ControlMessage::RequestKeyframe);
                            }
                        }
                    }
                    ClientSlotEvent::StillFrame {
                        slot_id,
                        header,
                        payload,
                    } => {
                        if active_conn_gen_cb.load(Ordering::Acquire) != conn_gen
                            || !pool_cb.is_slot_active(&slot_id)
                        {
                            return;
                        }
                        if let Some(ref queue) = media_queue_opt {
                            let _ = queue.push_still_for_gen(conn_gen, header, payload);
                        }
                    }
                    ClientSlotEvent::AudioFrame {
                        slot_id,
                        header,
                        payload,
                    } => {
                        if active_conn_gen_cb.load(Ordering::Acquire) != conn_gen
                            || !pool_cb.is_slot_active(&slot_id)
                        {
                            return;
                        }
                        audio_cb.enqueue(header, payload);
                    }
                    ClientSlotEvent::CursorUpdate {
                        slot_id,
                        header,
                        png,
                    } => {
                        if active_conn_gen_cb.load(Ordering::Acquire) != conn_gen
                            || !pool_cb.is_slot_active(&slot_id)
                        {
                            return;
                        }
                        if let Ok(mut q) = cursor_q_cb.lock()
                            && q.len() < 16
                        {
                            q.push(PendingCursorMsg {
                                slot_id,
                                conn_gen,
                                header,
                                png,
                            });
                        }
                        let target = HWND(root_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VIEWER_CURSOR_READY,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ClientSlotEvent::Connected {
                        slot_id,
                        remote_label,
                        fingerprint,
                    } => {
                        let _ = net_tx_cb.send(NetUiMsg::Connected {
                            slot_id,
                            conn_gen,
                            remote_label,
                            fingerprint,
                        });
                        let target = HWND(root_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VIEWER_NET_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ClientSlotEvent::Disconnected {
                        slot_id,
                        kind,
                        reason,
                    } => {
                        let _ = net_tx_cb.send(NetUiMsg::Disconnected {
                            slot_id,
                            conn_gen,
                            kind,
                            reason,
                        });
                        let target = HWND(root_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VIEWER_NET_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ClientSlotEvent::Control { slot_id, msg } => {
                        let _ = net_tx_cb.send(NetUiMsg::Control {
                            slot_id,
                            conn_gen,
                            msg,
                        });
                        let target = HWND(root_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VIEWER_NET_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ClientSlotEvent::FileReceived {
                        slot_id,
                        transfer_id,
                        filename,
                        saved_path,
                        size_bytes,
                        error,
                    } => {
                        let _ = net_tx_cb.send(NetUiMsg::FileReceived {
                            slot_id,
                            conn_gen,
                            transfer_id,
                            filename,
                            saved_path,
                            size_bytes,
                            error,
                        });
                        let target = HWND(root_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(
                                Some(target),
                                WM_VIEWER_NET_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                },
            );

            self.slots.borrow_mut().insert(slot_id, handle);
            self.sync_active_kf_handle();
            self.sync_canvas_visibility();
            self.repaint_toolbar();
            self.notify_slots_changed();
        }

        fn activate_switched_slot(&self, cmds: &[ViewerSlotCommand]) {
            self.active_conn_gen.store(0, Ordering::Release);
            self.reset_shared_pipeline();
            if let Some(slot) = self.pool.active_slot()
                && let Some(ref media) = *self.media.borrow()
            {
                media.set_color_space(slot.color_is_hdr_pq, slot.color_range);
            }
            self.execute_slot_commands(cmds);
            self.sync_active_kf_handle();
            self.apply_local_audio_state();
            self.apply_display_target_to_remote(false);
            self.layout_children();
            self.sync_canvas_visibility();
            self.repaint_toolbar();
            self.notify_slots_changed();
            self.restore_focus_for_active_tab();
        }

        fn switch_slot(&self, target_id: &str) {
            if self.pool.active_slot_id().as_deref() != Some(target_id)
                && self.pool.slot(target_id).is_some()
            {
                self.release_raw_mouse_capture(true);
                self.release_held_input_to_active_slot(true);
            }
            let sw = self.pool.switch_to_slot(target_id);
            if sw.switched {
                self.activate_switched_slot(&sw.commands);
            }
        }

        fn cycle_slot(&self, forward: bool) {
            if self.pool.slot_order().len() > 1 {
                self.release_raw_mouse_capture(true);
                self.release_held_input_to_active_slot(true);
            }
            let sw = self.pool.cycle_slot(forward);
            if sw.switched {
                self.activate_switched_slot(&sw.commands);
            }
        }

        fn disconnect_slot(&self, id_or_saved_host_id: &str) {
            let mut targets = self.pool.find_slot_ids_matching(id_or_saved_host_id);
            if targets.is_empty() {
                targets.push(id_or_saved_host_id.to_string());
            }
            for target_id in targets {
                self.disconnect_runtime_slot(&target_id);
            }
        }

        fn disconnect_runtime_slot(&self, slot_id: &str) {
            self.slot_file_states.borrow_mut().remove(slot_id);
            self.pending_handoff_deadlines.borrow_mut().remove(slot_id);
            if self.pool.is_slot_active(slot_id) {
                self.release_raw_mouse_capture(true);
                self.release_held_input_to_slot(Some(slot_id), true);
            }
            let closing_host = self.pool.slot(slot_id).map(|s| s.saved_host);
            self.coordinator.borrow_mut().invalidate_slot(slot_id);
            if let Some(mut st) = self.slot_lock_states.borrow_mut().remove(slot_id) {
                st.clear_secrets();
            }
            if let Some(h) = self.slots.borrow_mut().remove(slot_id) {
                h.disconnect();
            }
            let rem = self.pool.remove_slot(slot_id);
            self.sync_active_kf_handle();
            if rem.next_active_slot_id.is_none() {
                if let Some(host) = closing_host {
                    *self.last_disconnected_host.borrow_mut() = Some(host);
                }
                self.reset_shared_pipeline();
                self.audio.stop();
                if self.is_fullscreen() {
                    self.set_fullscreen(false);
                }
                // Keep the Viewer window visible when the last slot is closed so users see a
                // clear disconnected state with 1-click Reconnect / Add Host actions instead of
                // the window vanishing silently (closing via window X still hides via WM_CLOSE).
                self.sync_canvas_visibility();
                self.restore_focus_for_active_tab();
            } else {
                self.activate_switched_slot(&rem.commands);
            }
            self.repaint_toolbar();
            self.notify_slots_changed();
        }

        fn disconnect_all(&self) {
            self.release_raw_mouse_capture(true);
            self.release_held_input_to_active_slot(true);
            let ids = self.pool.clear_all();
            self.coordinator.borrow_mut().clear_all_generations();
            self.pending_handoff_deadlines.borrow_mut().clear();
            let _ = unsafe { KillTimer(Some(self.root_hwnd), TIMER_HANDOFF_RECONNECT) };
            for (_, mut st) in self.slot_lock_states.borrow_mut().drain() {
                st.clear_secrets();
            }
            let mut slots = self.slots.borrow_mut();
            for id in ids {
                if let Some(h) = slots.remove(&id) {
                    h.disconnect();
                }
            }
            for (_, h) in slots.drain() {
                h.disconnect();
            }
            drop(slots);
            self.sync_active_kf_handle();
            self.reset_shared_pipeline();
            self.audio.stop();
            if self.is_fullscreen() {
                self.set_fullscreen(false);
            }
            unsafe {
                let _ = ShowWindow(self.root_hwnd, SW_HIDE);
            }
            self.notify_slots_changed();
        }

        fn arm_next_handoff_timer(&self) {
            let now = Instant::now();
            let min_rem = self
                .pending_handoff_deadlines
                .borrow()
                .values()
                .map(|&dl| dl.saturating_duration_since(now))
                .min();
            if let Some(rem) = min_rem {
                let ms = (rem.as_millis() as u32).clamp(15, 10_000);
                unsafe {
                    let _ = SetTimer(Some(self.root_hwnd), TIMER_HANDOFF_RECONNECT, ms, None);
                }
            } else {
                unsafe {
                    let _ = KillTimer(Some(self.root_hwnd), TIMER_HANDOFF_RECONNECT);
                }
            }
        }

        fn process_due_handoff_reconnects(&self) {
            let now = Instant::now() + Duration::from_millis(5);
            let due_ids: Vec<String> = self
                .pending_handoff_deadlines
                .borrow()
                .iter()
                .filter(|&(_, &dl)| dl <= now)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &due_ids {
                self.pending_handoff_deadlines.borrow_mut().remove(id);
            }
            self.arm_next_handoff_timer();

            for slot_id in due_ids {
                let Some(plan) = self
                    .coordinator
                    .borrow_mut()
                    .begin_scheduled_handoff_attempt(&self.pool, &slot_id)
                else {
                    continue;
                };
                self.spawn_slot_connection_inner(slot_id, plan.host, plan.conn_gen, true);
            }
        }

        fn submit_active_unlock(&self) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if let Some(st) = self.slot_lock_states.borrow_mut().get_mut(&slot.id)
                && let Some(h) = self.slots.borrow().get(&slot.id)
            {
                st.submit_unlock(&slot.host_os, h);
            }
            self.repaint_toolbar();
        }

        fn send_active_ctrl_alt_del(&self) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if let Some(h) = self.slots.borrow().get(&slot.id) {
                for msg in build_ctrl_alt_del_messages() {
                    h.send_control(msg);
                }
            }
        }

        fn send_active_remote_f11(&self) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if let Some(h) = self.slots.borrow().get(&slot.id) {
                for msg in build_remote_f11_messages() {
                    h.send_control(msg);
                }
            }
        }

        fn handle_unlock_bar_keydown(&self, vk_code: u16) -> bool {
            use crate::keymap::vk;
            let Some(slot) = self.pool.active_slot() else {
                return false;
            };
            if !self.active_unlock_bar_has_focus() {
                return false;
            }
            let (_, ctrl, alt, win) = current_modifiers();
            if ctrl && !alt && !win && vk_code == b'V' as u16 {
                if let Some(clip) = clipboard::read_clipboard_text_if_safe() {
                    let mut states = self.slot_lock_states.borrow_mut();
                    if let Some(st) = states.get_mut(&slot.id)
                        && st.push_text(&clip)
                    {
                        drop(states);
                        self.repaint_toolbar();
                    }
                }
                return true;
            }
            match vk_code {
                vk::RETURN => {
                    self.submit_active_unlock();
                    true
                }
                vk::TAB => {
                    if let Some(st) = self.slot_lock_states.borrow_mut().get_mut(&slot.id) {
                        st.toggle_focus_field();
                    }
                    self.repaint_toolbar();
                    true
                }
                vk::BACK => {
                    let changed = self
                        .slot_lock_states
                        .borrow_mut()
                        .get_mut(&slot.id)
                        .is_some_and(ViewerLockUiState::backspace);
                    if changed {
                        self.repaint_toolbar();
                    }
                    true
                }
                vk::ESCAPE => {
                    if let Some(st) = self.slot_lock_states.borrow_mut().get_mut(&slot.id) {
                        st.focused_field = UnlockBarFocusField::None;
                    }
                    self.restore_focus_for_active_tab();
                    self.repaint_toolbar();
                    true
                }
                _ => true,
            }
        }

        fn handle_unlock_bar_char(&self, ch: char) -> bool {
            let Some(slot) = self.pool.active_slot() else {
                return false;
            };
            if !self.active_unlock_bar_has_focus() {
                return false;
            }
            let changed = self
                .slot_lock_states
                .borrow_mut()
                .get_mut(&slot.id)
                .is_some_and(|st| st.push_char(ch));
            if changed {
                self.repaint_toolbar();
            }
            true
        }

        fn handle_net_events(&self) {
            while let Ok(ev) = self.net_rx.try_recv() {
                match ev {
                    NetUiMsg::Connected {
                        slot_id,
                        conn_gen,
                        remote_label,
                        fingerprint,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        self.pending_handoff_deadlines.borrow_mut().remove(&slot_id);
                        self.arm_next_handoff_timer();
                        let is_wan = is_likely_wan_remote(&remote_label);
                        let final_id =
                            self.persist_connected_host(&slot_id, &remote_label, &fingerprint);
                        self.coordinator.borrow_mut().clear_handoff_retry(&final_id);
                        if let Some(outcome) =
                            self.pool
                                .mark_slot_connected(&final_id, &remote_label, is_wan)
                        {
                            if outcome.is_active {
                                self.apply_local_audio_state();
                                if let Some(h) = self.slots.borrow().get(&final_id) {
                                    h.send_control(ControlMessage::AudioControl {
                                        enabled: outcome.audio_enabled,
                                    });
                                }
                            } else if let Some(h) = self.slots.borrow().get(&final_id) {
                                h.send_control(ControlMessage::AudioControl { enabled: false });
                            }
                        }
                        let active_id = self.pool.active_slot_id();
                        let should_restore_focus = self
                            .coordinator
                            .borrow_mut()
                            .take_focus_restore_for_slot(&final_id, active_id.as_deref());
                        self.layout_children();
                        self.sync_canvas_visibility();
                        if should_restore_focus {
                            self.restore_focus_for_active_tab();
                        }
                        self.repaint_toolbar();
                        self.notify_slots_changed();
                    }
                    NetUiMsg::Disconnected {
                        slot_id,
                        conn_gen,
                        kind,
                        reason,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        if self.pool.is_slot_active(&slot_id) {
                            let (_, had_capture) =
                                self.held_input.borrow_mut().drain_release_events();
                            if had_capture {
                                self.release_capture_safe();
                            }
                        }
                        if let Some(h) = self.slots.borrow_mut().remove(&slot_id) {
                            h.disconnect();
                        }

                        if let Some(state) = self.slot_file_states.borrow_mut().get_mut(&slot_id) {
                            state.reset_on_disconnect(self.is_zh());
                        }
                        // Only the matching generation may consume this slot's unlock receipt.
                        let recent_windows_unlock = self
                            .slot_lock_states
                            .borrow_mut()
                            .get_mut(&slot_id)
                            .is_some_and(|st| st.take_recent_windows_unlock(Instant::now()));
                        let handoff_sched =
                            self.coordinator.borrow_mut().evaluate_handoff_disconnect(
                                &self.pool,
                                &slot_id,
                                kind,
                                &reason,
                                recent_windows_unlock,
                                self.is_zh(),
                            );
                        if let Some(sched) = handoff_sched {
                            tracing::info!(
                                "Viewer slot '{slot_id}' observed session handoff ({reason}); scheduling auto-reconnect #{}/{} in {}ms",
                                sched.attempt_number,
                                sched.max_attempts,
                                sched.delay_ms
                            );
                            self.sync_active_kf_handle();
                            if self.pool.is_slot_active(&slot_id) {
                                if let Some(ref media) = *self.media.borrow() {
                                    media.soft_reconnect();
                                }
                                self.audio.stop();
                                self.coalescer.borrow_mut().clear();
                                self.held_input.borrow_mut().clear_without_emitting();
                            }
                            self.pending_handoff_deadlines.borrow_mut().insert(
                                slot_id.clone(),
                                Instant::now() + Duration::from_millis(sched.delay_ms),
                            );
                            if sched.delay_ms == 0 {
                                self.process_due_handoff_reconnects();
                            } else {
                                self.arm_next_handoff_timer();
                            }
                            self.layout_children();
                            self.sync_canvas_visibility();
                            self.repaint_toolbar();
                            self.notify_slots_changed();
                            continue;
                        }

                        self.pending_handoff_deadlines.borrow_mut().remove(&slot_id);
                        self.arm_next_handoff_timer();
                        self.coordinator.borrow_mut().invalidate_slot(&slot_id);
                        self.slot_lock_states.borrow_mut().remove(&slot_id);
                        if kind == DisconnectKind::UserRequested {
                            self.slot_file_states.borrow_mut().remove(&slot_id);
                            // Explicit local disconnect already removed the slot in disconnect_slot.
                            if self.pool.slot(&slot_id).is_some() {
                                let rem = self.pool.remove_slot(&slot_id);
                                self.sync_active_kf_handle();
                                if rem.next_active_slot_id.is_none() {
                                    self.reset_shared_pipeline();
                                    self.audio.stop();
                                    if self.is_fullscreen() {
                                        self.set_fullscreen(false);
                                    }
                                } else {
                                    self.activate_switched_slot(&rem.commands);
                                }
                            }
                        } else {
                            // Keep slot and window visible so pairing rejection (`401`) or
                            // transient network drops are clearly surfaced with Re-pair / Reconnect.
                            if !reason.is_empty() {
                                tracing::info!(
                                    "Viewer slot '{slot_id}' disconnected ({kind:?}): {reason}"
                                );
                            }
                            let was_active = self
                                .pool
                                .mark_slot_disconnected(&slot_id, kind, reason)
                                .unwrap_or(false);
                            self.sync_active_kf_handle();
                            if was_active {
                                self.reset_shared_pipeline();
                                self.audio.stop();
                                if self.is_fullscreen() {
                                    self.set_fullscreen(false);
                                }
                            }
                        }
                        self.layout_children();
                        self.sync_canvas_visibility();
                        self.restore_focus_for_active_tab();
                        self.repaint_toolbar();
                        self.notify_slots_changed();
                    }
                    NetUiMsg::Control {
                        slot_id,
                        conn_gen,
                        msg,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        self.handle_host_control(&slot_id, msg);
                    }
                    NetUiMsg::FileReceived {
                        slot_id,
                        conn_gen,
                        transfer_id,
                        filename,
                        saved_path,
                        size_bytes,
                        error,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        let zh = self.is_zh();
                        self.slot_file_states
                            .borrow_mut()
                            .entry(slot_id.clone())
                            .or_default()
                            .on_file_received(
                                transfer_id,
                                &filename,
                                saved_path,
                                size_bytes,
                                &error,
                                zh,
                            );
                        if self.pool.is_slot_active(&slot_id) {
                            self.layout_children();
                            self.repaint_toolbar();
                        }
                    }
                    NetUiMsg::OutboundOfferReady {
                        slot_id,
                        conn_gen,
                        transfer_id,
                        path,
                        filename,
                        size_bytes,
                        sha256_hex,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        if let Some(h) = self.slots.borrow().get(&slot_id).cloned() {
                            self.slot_file_states
                                .borrow_mut()
                                .entry(slot_id.clone())
                                .or_default()
                                .register_outgoing_offer(
                                    transfer_id,
                                    path,
                                    filename.clone(),
                                    size_bytes,
                                );
                            if !h.send_control(ControlMessage::FileOffer {
                                transfer_id,
                                filename,
                                size_bytes,
                                sha256_hex,
                            }) {
                                let mut states = self.slot_file_states.borrow_mut();
                                let st = states.entry(slot_id.clone()).or_default();
                                st.pending_outgoing.remove(&transfer_id);
                                st.active_transfer = None;
                                st.set_error_banner(
                                    if self.is_zh() {
                                        "发送文件请求失败"
                                    } else {
                                        "Failed to send file offer"
                                    }
                                    .into(),
                                );
                            }
                            if self.pool.is_slot_active(&slot_id) {
                                self.layout_children();
                                self.repaint_toolbar();
                            }
                        }
                    }
                    NetUiMsg::OutboundOfferError {
                        slot_id,
                        conn_gen,
                        message,
                    } => {
                        if !self.coordinator.borrow().accepts_event(&slot_id, conn_gen) {
                            continue;
                        }
                        self.slot_file_states
                            .borrow_mut()
                            .entry(slot_id.clone())
                            .or_default()
                            .set_error_banner(message);
                        if self.pool.is_slot_active(&slot_id) {
                            self.layout_children();
                            self.repaint_toolbar();
                        }
                    }
                }
            }
        }

        fn persist_connected_host(
            &self,
            slot_id: &str,
            remote_label: &str,
            fingerprint: &str,
        ) -> String {
            let Some(mut draft) = self.pool.slot(slot_id).map(|s| s.saved_host) else {
                return slot_id.to_string();
            };
            if SavedHost::is_valid_tls_fingerprint_hex(fingerprint) {
                draft.fingerprint = fingerprint
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != ':')
                    .collect::<String>()
                    .to_ascii_lowercase();
            } else if let Some(recovered_p2p) =
                SavedHost::extract_p2p_endpoint_id_from_peer_id(fingerprint)
                && draft.p2p_endpoint_id.is_empty()
            {
                draft.p2p_endpoint_id = recovered_p2p;
            }
            if !remote_label.is_empty()
                && !remote_label.contains("p2p")
                && let Ok(sock) = remote_label.parse::<std::net::SocketAddr>()
            {
                let ip = sock.ip().to_string();
                match sock.ip() {
                    std::net::IpAddr::V6(v6) if crate::pairing::is_global_unicast_ipv6(v6) => {
                        if !draft.global_ipv6s.contains(&ip) {
                            draft.global_ipv6s.insert(0, ip);
                            draft.global_ipv6s.truncate(8);
                        }
                    }
                    std::net::IpAddr::V6(v6)
                        if v6.segments()[0] == 0xfd7a
                            && v6.segments()[1] == 0x115c
                            && v6.segments()[2] == 0xa1e0 =>
                    {
                        draft.tailscale_ip = ip;
                    }
                    _ if draft.lan_ip.is_empty() => {
                        if ip.starts_with("100.") {
                            draft.tailscale_ip = ip;
                        } else {
                            draft.lan_ip = ip;
                        }
                    }
                    _ => {}
                }
                draft.port = sock.port();
            }
            // Single-use pairing token has now been consumed for mTLS cert enrollment; do not
            // persist stale one-time tokens on disk.
            draft.pairing_token.clear();
            draft.last_connected_at = now_unix_secs();
            let saved = self.saved_store.upsert(draft);
            let (final_id, dup_id) = self.pool.reconcile_persisted_host(slot_id, saved);
            if final_id != slot_id {
                {
                    let mut slots = self.slots.borrow_mut();
                    if let Some(moved) = slots.remove(slot_id) {
                        slots.insert(final_id.clone(), moved);
                    }
                }
                {
                    let mut lock_states = self.slot_lock_states.borrow_mut();
                    if let Some(moved_lock) = lock_states.remove(slot_id) {
                        lock_states.insert(final_id.clone(), moved_lock);
                    }
                }
                self.coordinator
                    .borrow_mut()
                    .rename_slot(slot_id, &final_id);
            }
            if let Some(dup) = dup_id
                && dup != final_id
            {
                self.coordinator.borrow_mut().invalidate_slot(&dup);
                self.slot_lock_states.borrow_mut().remove(&dup);
                if let Some(h) = self.slots.borrow_mut().remove(&dup) {
                    h.disconnect();
                }
                let _ = self.pool.remove_slot(&dup);
            }
            self.sync_active_kf_handle();
            final_id
        }

        fn handle_host_control(&self, slot_id: &str, msg: ControlMessage) {
            let is_active = self.pool.is_slot_active(slot_id);
            match msg {
                ControlMessage::HelloAck {
                    host_name,
                    display_width,
                    display_height,
                    scale,
                    active_codec,
                    ..
                } => {
                    let codec_s = match active_codec {
                        vela_protocol::VideoCodec::Hevc => "HEVC",
                        vela_protocol::VideoCodec::H264 => "H.264",
                    };
                    let mut saved_update = None;
                    self.pool.update_slot(slot_id, |s| {
                        if !host_name.trim().is_empty() {
                            s.host_name = host_name.clone();
                            s.saved_host.name = host_name.clone();
                            saved_update = Some(s.saved_host.clone());
                        }
                        s.remote_resolved_scale = scale;
                        if display_width > 0 && display_height > 0 {
                            s.remote_video_size =
                                (u32::from(display_width), u32::from(display_height));
                            s.remote_resolution_text =
                                format!("{display_width}x{display_height} · {codec_s}");
                        }
                    });
                    if let Some(su) = saved_update {
                        let _ = self.saved_store.upsert(su);
                    }
                    if let Some(slot) = self.pool.slot(slot_id) {
                        let target_hz = self.effective_refresh_hz(
                            slot.preferred_refresh_hz,
                            slot.live_rtt_ms,
                            slot.is_likely_wan_route,
                        );
                        self.pool.update_slot(slot_id, |s| {
                            s.last_applied_refresh_hz = target_hz;
                        });
                        if let Some(h) = self.slots.borrow().get(slot_id) {
                            h.send_control(ControlMessage::RefreshRateControl { target_hz });
                        }
                        self.maybe_auto_correct_dpi(slot_id, display_width, display_height, scale);
                        if is_active && let Some(ref media) = *self.media.borrow() {
                            media.set_color_space(slot.color_is_hdr_pq, slot.color_range);
                        }
                    }
                    if is_active {
                        self.repaint_toolbar();
                    }
                    self.notify_slots_changed();
                }
                ControlMessage::HostCapabilities {
                    host_os,
                    audio_supported,
                    p2p_endpoint_id,
                    ..
                } => {
                    let mut saved_update = None;
                    let mut should_replan = false;
                    let mut normalized_host_os = String::new();
                    let mut slot_color = (false, VideoColorRange::Limited);
                    self.pool.update_slot(slot_id, |s| {
                        let prev_os = s.host_os.clone();
                        s.host_os = host_os.to_ascii_lowercase();
                        normalized_host_os = s.host_os.clone();
                        s.host_audio_supported = audio_supported;
                        s.saved_host.host_os = s.host_os.clone();
                        let range = s.refresh_color_range();
                        slot_color = (s.color_is_hdr_pq, range);
                        if !p2p_endpoint_id.trim().is_empty() {
                            s.saved_host.p2p_endpoint_id = p2p_endpoint_id.clone();
                        }
                        saved_update = Some(s.saved_host.clone());
                        should_replan = prev_os == "unknown"
                            && s.host_os != "unknown"
                            && s.display_mode == ViewerDisplayMode::Auto;
                    });
                    if let Some(lock_state) = self.slot_lock_states.borrow_mut().get_mut(slot_id) {
                        lock_state.refresh_host_os(&normalized_host_os);
                    }
                    if let Some(su) = saved_update {
                        let _ = self.saved_store.upsert(su);
                    }
                    if is_active {
                        if let Some(ref media) = *self.media.borrow() {
                            media.set_color_space(slot_color.0, slot_color.1);
                        }
                        self.apply_local_audio_state();
                        if should_replan {
                            self.apply_display_target_to_remote(false);
                        }
                        self.repaint_toolbar();
                    }
                    self.notify_slots_changed();
                }
                ControlMessage::MediaCapabilitiesV2 { color_range, .. } => {
                    let mut slot_color = None;
                    self.pool.update_slot(slot_id, |s| {
                        s.negotiated_color_range = color_range.clone();
                        let resolved = s.refresh_color_range();
                        slot_color = Some((s.color_is_hdr_pq, resolved));
                    });
                    if is_active
                        && let Some((is_hdr_pq, resolved_range)) = slot_color
                        && let Some(ref media) = *self.media.borrow()
                    {
                        media.set_color_space(is_hdr_pq, resolved_range);
                    }
                }
                ControlMessage::HostDirectEndpoints {
                    lan_ipv4,
                    tailscale_ip,
                    global_ipv6s,
                    port,
                } => {
                    let mut saved_update = None;
                    self.pool.update_slot(slot_id, |s| {
                        if s.saved_host.apply_direct_endpoints(
                            &lan_ipv4,
                            &tailscale_ip,
                            &global_ipv6s,
                            port,
                        ) {
                            saved_update = Some(s.saved_host.clone());
                        }
                    });
                    if let Some(su) = saved_update {
                        let _ = self.saved_store.upsert(su);
                    }
                    self.notify_slots_changed();
                }
                ControlMessage::HostDisplaysUpdate {
                    displays,
                    active_display_id,
                    virtual_supported,
                } => {
                    let cmds = self.pool.handle_host_displays_update(
                        slot_id,
                        displays,
                        active_display_id,
                        virtual_supported,
                    );
                    self.execute_slot_commands(&cmds);
                    if is_active {
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::DisplayChanged {
                    width,
                    height,
                    scale,
                    color_primaries,
                    color_transfer,
                    ..
                } => {
                    let is_hdr_pq = is_hdr_pq_color_space(
                        color_primaries.as_deref(),
                        color_transfer.as_deref(),
                    );
                    let mut scale_changed = false;
                    let mut color_range = VideoColorRange::Limited;
                    self.pool.update_slot(slot_id, |s| {
                        scale_changed = s.remote_resolved_scale != scale;
                        s.remote_resolved_scale = scale;
                        s.color_is_hdr_pq = is_hdr_pq;
                        color_range = s.color_range;
                        if width > 0 && height > 0 {
                            s.remote_video_size = (u32::from(width), u32::from(height));
                            s.remote_resolution_text = format!("{width}x{height}");
                        }
                    });
                    self.maybe_auto_correct_dpi(slot_id, width, height, scale);
                    if is_active {
                        if let Some(ref media) = *self.media.borrow() {
                            media.set_color_space(is_hdr_pq, color_range);
                        }
                        if scale_changed {
                            self.reapply_active_cursor_for_scale();
                        }
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::Pong {
                    ts_us,
                    rtt_us,
                    bitrate_kbps,
                    ..
                } => {
                    let now_us = now_unix_us();
                    let rtt_ms = if ts_us > 0 && now_us >= ts_us && now_us - ts_us < 10_000_000 {
                        Some(((now_us - ts_us) / 1000).max(1) as u32)
                    } else if rtt_us > 0 {
                        Some((rtt_us / 1000).max(1))
                    } else {
                        None
                    };
                    let mut hz_update = None;
                    self.pool.update_slot(slot_id, |s| {
                        if let Some(r) = rtt_ms {
                            s.live_rtt_ms = Some(r);
                        }
                        s.remote_bitrate_kbps = bitrate_kbps;
                        if s.preferred_refresh_hz == 0 {
                            let desired =
                                self.effective_refresh_hz(0, s.live_rtt_ms, s.is_likely_wan_route);
                            if desired != s.last_applied_refresh_hz {
                                s.last_applied_refresh_hz = desired;
                                hz_update = Some(desired);
                            }
                        }
                    });
                    if let Some(hz) = hz_update
                        && let Some(h) = self.slots.borrow().get(slot_id)
                    {
                        h.send_control(ControlMessage::RefreshRateControl { target_hz: hz });
                    }
                    if is_active {
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::ClipboardPush { text } => {
                    if is_active
                        && *self.clipboard_sync_enabled.borrow()
                        && !text.is_empty()
                        && self
                            .clipboard_dedup
                            .borrow_mut()
                            .check_and_record(text.as_bytes())
                    {
                        let _ = clipboard::write_clipboard_text_transient(&text);
                    }
                }
                ControlMessage::FocusRequiredNotice {
                    reason,
                    x_norm,
                    y_norm,
                } => {
                    self.pool.update_slot(slot_id, |s| {
                        s.focus_notice_text = Some(reason);
                        s.pending_focus_notice_point = (f64::from(x_norm), f64::from(y_norm));
                    });
                    if is_active {
                        unsafe {
                            let _ = SetTimer(
                                Some(self.root_hwnd),
                                TIMER_FOCUS_NOTICE_CLEAR,
                                4000,
                                None,
                            );
                        }
                        self.repaint_toolbar();
                    }
                }
                msg @ (ControlMessage::ProtocolExtensionCapabilities { .. }
                | ControlMessage::DesktopStateV2 { .. }
                | ControlMessage::UnlockSessionResponse { .. }
                | ControlMessage::ScreenLockState { .. }) => {
                    let host_os = self
                        .pool
                        .slot(slot_id)
                        .map(|s| s.host_os)
                        .unwrap_or_default();
                    let zh = self.is_zh();
                    let locked = {
                        let mut states = self.slot_lock_states.borrow_mut();
                        let entry = states.entry(slot_id.to_string()).or_default();
                        let _ = handle_viewer_lock_or_file_control_i18n(&host_os, entry, &msg, zh);
                        let locked = entry.locked;
                        let keep = locked
                            || entry.desktop_state != DesktopStateKind::Interactive
                            || entry.peer_supports_ext_v2;
                        if !keep {
                            entry.clear_secrets();
                            states.remove(slot_id);
                        }
                        locked
                    };
                    self.pool.update_slot(slot_id, |s| {
                        s.remote_screen_locked = locked;
                    });
                    if is_active {
                        self.layout_children();
                        self.restore_focus_for_active_tab();
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::FileOffer {
                    transfer_id,
                    filename,
                    size_bytes,
                    sha256_hex,
                } => {
                    let zh = self.is_zh();
                    let immediate_reject = self
                        .slot_file_states
                        .borrow_mut()
                        .entry(slot_id.to_string())
                        .or_default()
                        .on_incoming_offer(transfer_id, &filename, size_bytes, &sha256_hex, zh);
                    if let Some(reply) = immediate_reject
                        && let Some(h) = self.slots.borrow().get(slot_id)
                    {
                        h.send_control(reply);
                    }
                    if is_active {
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::FileResponse {
                    transfer_id,
                    accepted,
                    reason,
                } => {
                    let zh = self.is_zh();
                    let accepted_pending = self
                        .slot_file_states
                        .borrow_mut()
                        .entry(slot_id.to_string())
                        .or_default()
                        .on_file_response(transfer_id, accepted, &reason, zh);
                    if let Some(pending) = accepted_pending
                        && !self.slots.borrow().get(slot_id).is_some_and(|h| {
                            h.send_file(pending.transfer_id, pending.path, pending.size_bytes)
                        })
                    {
                        self.slot_file_states
                            .borrow_mut()
                            .entry(slot_id.to_string())
                            .or_default()
                            .on_file_progress(
                                transfer_id,
                                0,
                                pending.size_bytes,
                                true,
                                if zh {
                                    "无法启动发送"
                                } else {
                                    "could not start sending"
                                },
                                zh,
                            );
                    }
                    if is_active {
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                ControlMessage::FileProgress {
                    transfer_id,
                    bytes_done,
                    total_bytes,
                    done,
                    error,
                } => {
                    let zh = self.is_zh();
                    self.slot_file_states
                        .borrow_mut()
                        .entry(slot_id.to_string())
                        .or_default()
                        .on_file_progress(transfer_id, bytes_done, total_bytes, done, &error, zh);
                    if is_active {
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                _ => {}
            }
        }

        fn maybe_auto_correct_dpi(&self, slot_id: &str, width: u16, height: u16, scale: u8) {
            let Some(slot) = self.pool.slot(slot_id) else {
                return;
            };
            if slot.supports_display_target_and_pause && slot.active_display_id != "virtual" {
                return;
            }
            if slot.did_auto_correct_dpi {
                return;
            }
            let Some(fix) = corrective_fallback_target(
                slot.display_mode,
                slot.last_requested_target,
                width,
                height,
                scale,
            ) else {
                return;
            };
            self.pool.update_slot(slot_id, |s| {
                s.did_auto_correct_dpi = true;
                s.last_requested_target = Some(fix);
            });
            if let Some(h) = self.slots.borrow().get(slot_id) {
                h.send_control(ControlMessage::SetOrientation {
                    orientation: fix.orientation,
                    width: fix.width,
                    height: fix.height,
                    scale: fix.scale,
                });
            }
        }

        fn apply_display_target_to_remote(&self, force: bool) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            let target =
                self.plan_target_for(slot.display_mode, &slot.host_os, slot.is_likely_wan_route);
            if !slot.should_apply_display_target(target, force) {
                return;
            }
            self.pool.update_slot(&slot.id, |s| {
                s.last_requested_target = Some(target);
                s.did_auto_correct_dpi = false;
            });
            if let Some(h) = self.slots.borrow().get(&slot.id) {
                h.send_control(ControlMessage::SetOrientation {
                    orientation: target.orientation,
                    width: target.width,
                    height: target.height,
                    scale: target.scale,
                });
            }
        }

        fn set_fullscreen(&self, enable: bool) {
            if !self.coordinator.borrow_mut().set_fullscreen(enable) {
                return;
            }
            if enable {
                let style = unsafe { GetWindowLongW(self.root_hwnd, GWL_STYLE) };
                let ex_style = unsafe { GetWindowLongW(self.root_hwnd, GWL_EXSTYLE) };
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.root_hwnd, &mut rc);
                }
                *self.saved_window_style.borrow_mut() = style;
                *self.saved_window_ex_style.borrow_mut() = ex_style;
                *self.saved_window_rect.borrow_mut() = rc;

                let hmon = unsafe { MonitorFromWindow(self.root_hwnd, MONITOR_DEFAULTTONEAREST) };
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ = unsafe { GetMonitorInfoW(hmon, &mut mi) };
                let mon = mi.rcMonitor;

                unsafe {
                    SetWindowLongW(
                        self.root_hwnd,
                        GWL_STYLE,
                        (WS_POPUP.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0) as i32,
                    );
                    let _ = SetWindowPos(
                        self.root_hwnd,
                        None,
                        mon.left,
                        mon.top,
                        mon.right - mon.left,
                        mon.bottom - mon.top,
                        SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                    let _ = SetTimer(Some(self.root_hwnd), TIMER_HUD_AUTOHIDE, 2400, None);
                }
            } else {
                let _ = unsafe { KillTimer(Some(self.root_hwnd), TIMER_HUD_AUTOHIDE) };
                let style = *self.saved_window_style.borrow();
                let ex_style = *self.saved_window_ex_style.borrow();
                let rc = *self.saved_window_rect.borrow();
                unsafe {
                    SetWindowLongW(self.root_hwnd, GWL_STYLE, style);
                    SetWindowLongW(self.root_hwnd, GWL_EXSTYLE, ex_style);
                    let _ = SetWindowPos(
                        self.root_hwnd,
                        None,
                        rc.left,
                        rc.top,
                        (rc.right - rc.left).max(960),
                        (rc.bottom - rc.top).max(600),
                        SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            }
            self.layout_children();
            unsafe {
                let _ = SetTimer(Some(self.root_hwnd), TIMER_RESIZE_DEBOUNCE, 420, None);
            }
            self.restore_focus_for_active_tab();
        }

        fn handle_fullscreen_top_hover(&self, y_in_root: i32) {
            let (is_fs, currently_shown) = {
                let c = self.coordinator.borrow();
                (c.is_fullscreen(), c.hud_visible())
            };
            if !is_fs {
                return;
            }
            let tb_h = scale_px(TOOLBAR_BASE_H, self.dpi());
            if y_in_root <= 6 && !currently_shown {
                self.coordinator.borrow_mut().set_hud_visible(true);
                let _ = unsafe { KillTimer(Some(self.root_hwnd), TIMER_HUD_AUTOHIDE) };
                self.layout_children();
            } else if y_in_root > tb_h + 16 && currently_shown {
                unsafe {
                    let _ = SetTimer(Some(self.root_hwnd), TIMER_HUD_AUTOHIDE, 900, None);
                }
            }
        }

        fn try_handle_shortcut_keydown(&self, vk_code: u16, is_repeat: bool) -> bool {
            let (shift, ctrl, alt, win) = current_modifiers();
            if is_raw_mouse_toggle_shortcut(vk_code, ctrl, alt, shift, win) {
                if !is_repeat {
                    self.release_held_input_to_active_slot(false);
                    self.toggle_raw_mouse_opt_in();
                }
                return true;
            }
            let slot_count = self.pool.slot_order().len();
            let dispatch = self
                .coordinator
                .borrow()
                .dispatch_shortcut_keydown(vk_code, ctrl, alt, shift, win, is_repeat, slot_count);
            match dispatch {
                ShortcutDispatch::NotHandled => false,
                ShortcutDispatch::ConsumedNoOp => true,
                ShortcutDispatch::Execute(shortcut) => {
                    self.release_raw_mouse_capture(false);
                    self.release_held_input_to_active_slot(true);
                    match shortcut {
                        ViewerShortcut::ToggleFullScreen => {
                            let next = !self.is_fullscreen();
                            self.set_fullscreen(next);
                        }
                        ViewerShortcut::SwitchHostTab(num) => {
                            if let Some(target) = self.pool.slot_id_at_shortcut(num) {
                                self.switch_slot(&target);
                            }
                        }
                        ViewerShortcut::CycleHostTab { forward } => {
                            self.cycle_slot(forward);
                        }
                    }
                    true
                }
            }
        }

        fn show_display_target_menu(&self, anchor: RECT) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if slot.displays.is_empty() {
                return;
            }
            let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
                return;
            };
            let zh = self.is_zh();
            for (idx, d) in slot.displays.iter().enumerate() {
                let base = if d.is_virtual {
                    if zh {
                        "虚拟副屏".to_string()
                    } else {
                        "Virtual Display".to_string()
                    }
                } else if d.is_primary {
                    if zh {
                        format!("实体主屏 · {}", d.name)
                    } else {
                        format!("Primary · {}", d.name)
                    }
                } else {
                    d.name.clone()
                };
                let label = if d.width > 0 && d.height > 0 {
                    format!("{base} ({}x{})", d.width, d.height)
                } else {
                    base
                };
                let mut flags = MF_STRING;
                if d.id == slot.active_display_id {
                    flags |= MF_CHECKED;
                }
                if d.is_virtual && !slot.virtual_supported {
                    flags |= MF_GRAYED;
                }
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let _ = AppendMenuW(
                        menu,
                        flags,
                        (ID_MENU_DISPLAY_BASE as usize) + idx,
                        PCWSTR::from_raw(wide.as_ptr()),
                    );
                }
            }
            let selected = self.track_popup(menu, anchor);
            unsafe {
                let _ = DestroyMenu(menu);
            }
            if selected >= ID_MENU_DISPLAY_BASE {
                let idx = (selected - ID_MENU_DISPLAY_BASE) as usize;
                if let Some(d) = slot.displays.get(idx) {
                    let target = d.id.clone();
                    if let Some(h) = self.slots.borrow().get(&slot.id) {
                        h.send_control(ControlMessage::DisplayTargetControl {
                            target: target.clone(),
                        });
                    }
                    self.pool.update_slot(&slot.id, |s| {
                        s.active_display_id = target.clone();
                        s.saved_host.preferred_display_target = Some(target.clone());
                        s.did_apply_initial_display_target = true;
                    });
                    let _ = self.saved_store.update_preferences(
                        &slot.saved_host.id,
                        None,
                        None,
                        None,
                        Some(&target),
                    );
                    self.repaint_toolbar();
                }
            }
        }

        fn show_display_mode_menu(&self, anchor: RECT) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
                return;
            };
            let zh = self.is_zh();
            for (idx, mode) in ViewerDisplayMode::ALL.iter().enumerate() {
                let mut flags = MF_STRING;
                if *mode == slot.display_mode {
                    flags |= MF_CHECKED;
                }
                let wide: Vec<u16> = mode
                    .label(zh)
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    let _ = AppendMenuW(
                        menu,
                        flags,
                        (ID_MENU_MODE_BASE as usize) + idx,
                        PCWSTR::from_raw(wide.as_ptr()),
                    );
                }
            }
            let selected = self.track_popup(menu, anchor);
            unsafe {
                let _ = DestroyMenu(menu);
            }
            if selected >= ID_MENU_MODE_BASE {
                let idx = (selected - ID_MENU_MODE_BASE) as usize;
                if let Some(&mode) = ViewerDisplayMode::ALL.get(idx) {
                    self.pool.update_slot(&slot.id, |s| {
                        s.display_mode = mode;
                        s.saved_host.display_mode = mode;
                        s.did_auto_correct_dpi = false;
                    });
                    let _ = self.saved_store.update_preferences(
                        &slot.saved_host.id,
                        Some(mode),
                        None,
                        None,
                        None,
                    );
                    self.apply_display_target_to_remote(true);
                    self.repaint_toolbar();
                }
            }
        }

        fn show_refresh_menu(&self, anchor: RECT) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
                return;
            };
            let zh = self.is_zh();
            let entries = [
                (
                    ID_MENU_REFRESH_AUTO,
                    if zh {
                        "自动（局域网高刷 / 远程 60Hz）"
                    } else {
                        "Auto (LAN High-Hz / WAN 60Hz)"
                    },
                    slot.preferred_refresh_hz == 0,
                ),
                (
                    ID_MENU_REFRESH_60,
                    if zh {
                        "60 Hz（省电稳定）"
                    } else {
                        "60 Hz (Balanced)"
                    },
                    slot.preferred_refresh_hz == 60,
                ),
                (
                    ID_MENU_REFRESH_120,
                    if zh {
                        "120 Hz（极速顺滑）"
                    } else {
                        "120 Hz (Ultra Smooth)"
                    },
                    slot.preferred_refresh_hz == 120,
                ),
            ];
            for (id, label, checked) in entries {
                let flags = if checked {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let _ = AppendMenuW(menu, flags, id as usize, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
            let selected = self.track_popup(menu, anchor);
            unsafe {
                let _ = DestroyMenu(menu);
            }
            let next_hz = match selected {
                ID_MENU_REFRESH_AUTO => Some(0u16),
                ID_MENU_REFRESH_60 => Some(60u16),
                ID_MENU_REFRESH_120 => Some(120u16),
                _ => None,
            };
            if let Some(hz) = next_hz {
                let eff = self.effective_refresh_hz(hz, slot.live_rtt_ms, slot.is_likely_wan_route);
                self.pool.update_slot(&slot.id, |s| {
                    s.preferred_refresh_hz = hz;
                    s.saved_host.preferred_refresh_hz = hz;
                    s.last_applied_refresh_hz = eff;
                });
                let _ = self.saved_store.update_preferences(
                    &slot.saved_host.id,
                    None,
                    Some(hz),
                    None,
                    None,
                );
                if let Some(h) = self.slots.borrow().get(&slot.id) {
                    h.send_control(ControlMessage::RefreshRateControl { target_hz: eff });
                }
                self.repaint_toolbar();
            }
        }

        fn update_toolbar_hover_hint(&self, x_in_root: i32, y_in_root: i32) {
            let next_hint = self
                .hit_boxes
                .borrow()
                .iter()
                .find(|b| is_in_rect(b.rect, x_in_root, y_in_root))
                .and_then(|b| b.hover_hint.clone());
            let changed = {
                let mut cur = self.hovered_toolbar_hint.borrow_mut();
                if *cur != next_hint {
                    *cur = next_hint;
                    true
                } else {
                    false
                }
            };
            if changed {
                self.repaint_toolbar();
            }
        }

        fn clear_toolbar_hover_hint(&self) {
            let was_some = self.hovered_toolbar_hint.borrow_mut().take().is_some();
            if was_some {
                self.repaint_toolbar();
            }
        }

        fn toggle_active_audio(&self) {
            if let Some(slot) = self.pool.active_slot() {
                let next = !slot.audio_enabled;
                self.pool.update_slot(&slot.id, |s| {
                    s.audio_enabled = next;
                    s.saved_host.audio_enabled = next;
                });
                let _ = self.saved_store.update_preferences(
                    &slot.saved_host.id,
                    None,
                    None,
                    Some(next),
                    None,
                );
                self.apply_local_audio_state();
                if let Some(h) = self.slots.borrow().get(&slot.id) {
                    h.send_control(ControlMessage::AudioControl { enabled: next });
                }
                self.repaint_toolbar();
            }
        }

        fn toggle_clipboard_sync(&self) {
            let mut c = self.clipboard_sync_enabled.borrow_mut();
            *c = !*c;
            drop(c);
            self.repaint_toolbar();
        }

        fn show_more_menu(&self, anchor: RECT) {
            let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
                return;
            };
            let zh = self.is_zh();
            let ordered = self.pool.ordered_slots();
            let active_id = self.pool.active_slot_id();
            let active_slot = self.pool.active_slot();

            let menu_tabs: Vec<ViewerMoreMenuTabItem> = ordered
                .iter()
                .map(|s| {
                    let os_tag = match s.host_os.as_str() {
                        "macos" => "Mac",
                        "windows" => "Win",
                        _ => "PC",
                    };
                    ViewerMoreMenuTabItem {
                        label: format!("{os_tag} · {}", s.host_name),
                        is_active: active_id.as_deref() == Some(s.id.as_str()),
                    }
                })
                .collect();

            let (raw_opted_in, raw_active) = {
                let rm = self.raw_mouse.borrow();
                (rm.is_opted_in(), rm.is_active())
            };
            let display_target_label = active_slot
                .as_ref()
                .and_then(|slot| {
                    slot.displays
                        .iter()
                        .find(|d| d.id == slot.active_display_id)
                        .map(|d| {
                            if d.is_virtual {
                                if zh {
                                    "虚拟副屏".to_string()
                                } else {
                                    "Virtual".to_string()
                                }
                            } else if d.is_primary {
                                if zh {
                                    "实体主屏".to_string()
                                } else {
                                    "Primary".to_string()
                                }
                            } else {
                                d.name.clone()
                            }
                        })
                })
                .unwrap_or_else(|| {
                    if zh {
                        "实体主屏".to_string()
                    } else {
                        "Primary".to_string()
                    }
                });
            let display_mode_label = active_slot
                .as_ref()
                .map(|s| s.display_mode.short_badge(zh).to_string())
                .unwrap_or_default();
            let refresh_rate_label = active_slot
                .as_ref()
                .map(|slot| {
                    if slot.preferred_refresh_hz == 0 {
                        let eff = self.effective_refresh_hz(
                            0,
                            slot.live_rtt_ms,
                            slot.is_likely_wan_route,
                        );
                        if zh {
                            format!("自动 {eff}Hz")
                        } else {
                            format!("Auto {eff}Hz")
                        }
                    } else {
                        format!("{}Hz", slot.preferred_refresh_hz)
                    }
                })
                .unwrap_or_default();
            let remote_host_os = active_slot
                .as_ref()
                .map(|s| s.host_os.clone())
                .unwrap_or_default();
            let overflow_snapshot = self.overflow_toolbar_controls.borrow().clone();

            let ctx = ViewerMoreMenuContext {
                zh,
                tabs: &menu_tabs,
                has_overflow_tabs: self.has_overflow_toolbar_tabs.get(),
                add_host_overflowed: self.add_host_toolbar_overflowed.get(),
                overflow_controls: &overflow_snapshot,
                has_active_slot: active_slot.is_some(),
                is_connected: active_slot.as_ref().is_some_and(|s| s.is_connected),
                is_fullscreen: self.is_fullscreen(),
                raw_mouse_opted_in: raw_opted_in,
                raw_mouse_active: raw_active,
                clipboard_sync_enabled: *self.clipboard_sync_enabled.borrow(),
                audio_enabled: active_slot.as_ref().is_some_and(|s| s.audio_enabled),
                has_display_targets: active_slot
                    .as_ref()
                    .is_some_and(|s| s.supports_display_target_and_pause && !s.displays.is_empty()),
                display_target_label: &display_target_label,
                display_mode_label: &display_mode_label,
                refresh_rate_label: &refresh_rate_label,
                remote_host_os: &remote_host_os,
            };

            let items = build_viewer_more_menu_items(&ctx);
            unsafe {
                for entry in &items {
                    match entry {
                        ViewerMoreMenuEntry::Separator => {
                            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                        }
                        ViewerMoreMenuEntry::Item {
                            id,
                            label,
                            enabled,
                            checked,
                        } => {
                            let mut flags = MF_STRING;
                            if !*enabled {
                                flags |= MF_GRAYED;
                            }
                            if *checked {
                                flags |= MF_CHECKED;
                            }
                            let wide: Vec<u16> =
                                label.encode_utf16().chain(std::iter::once(0)).collect();
                            let _ = AppendMenuW(
                                menu,
                                flags,
                                *id as usize,
                                PCWSTR::from_raw(wide.as_ptr()),
                            );
                        }
                    }
                }
            }

            let selected = self.track_popup(menu, anchor);
            unsafe {
                let _ = DestroyMenu(menu);
            }

            match selected {
                ID_MORE_TOGGLE_RAW_MOUSE => {
                    self.release_held_input_to_active_slot(false);
                    self.toggle_raw_mouse_opt_in();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_TOGGLE_CLIPBOARD => {
                    self.toggle_clipboard_sync();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_SEND_FILE => {
                    self.open_send_file_dialog();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_DISPLAY_TARGET => {
                    self.show_display_target_menu(anchor);
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_DISPLAY_MODE => {
                    self.show_display_mode_menu(anchor);
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_REFRESH_RATE => {
                    self.show_refresh_menu(anchor);
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_TOGGLE_AUDIO => {
                    self.toggle_active_audio();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_TOGGLE_FULLSCREEN => {
                    let next = !self.is_fullscreen();
                    self.set_fullscreen(next);
                }
                ID_MORE_SEND_REMOTE_F11 => {
                    self.send_active_remote_f11();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_SEND_REMOTE_CAD => {
                    self.send_active_ctrl_alt_del();
                    self.restore_focus_for_active_tab();
                }
                ID_MORE_ADD_HOST => {
                    (self.on_request_add_host)();
                }
                id if id >= ID_MORE_SWITCH_TAB_BASE
                    && (id - ID_MORE_SWITCH_TAB_BASE) < (ordered.len() as u32) =>
                {
                    let idx = (id - ID_MORE_SWITCH_TAB_BASE) as usize;
                    if let Some(target_slot) = ordered.get(idx) {
                        self.switch_slot(&target_slot.id);
                    }
                }
                _ => {
                    self.restore_focus_for_active_tab();
                }
            }
        }

        fn track_popup(&self, menu: HMENU, anchor: RECT) -> u32 {
            let mut win_rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.root_hwnd, &mut win_rc);
            }
            let mut client_pt = POINT {
                x: anchor.left,
                y: anchor.bottom + 2,
            };
            unsafe {
                let _ =
                    windows::Win32::Graphics::Gdi::ClientToScreen(self.root_hwnd, &mut client_pt);
                let _ = SetForegroundWindow(self.root_hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                    client_pt.x,
                    client_pt.y,
                    None,
                    self.root_hwnd,
                    None,
                );
                cmd.0 as u32
            }
        }

        fn paint_toolbar(&self, hdc: HDC, client_rc: RECT) {
            let dpi = self.dpi();
            let tb_h = self.toolbar_height();
            let ub_h = self.unlock_bar_height();
            let mut hit_boxes = Vec::new();
            let full_bg = unsafe { CreateSolidBrush(rgb(0x0B, 0x0C, 0x10)) };
            unsafe {
                FillRect(hdc, &client_rc, full_bg);
                let _ = DeleteObject(HGDIOBJ(full_bg.0));
            }
            if tb_h <= 0 && ub_h <= 0 {
                *self.hit_boxes.borrow_mut() = hit_boxes;
                return;
            }

            let bar_rc = RECT {
                left: 0,
                top: 0,
                right: client_rc.right,
                bottom: tb_h,
            };
            let bar_bg = unsafe { CreateSolidBrush(rgb(0x16, 0x17, 0x1D)) };
            let border_brush = unsafe { CreateSolidBrush(rgb(0x28, 0x2B, 0x35)) };
            unsafe {
                FillRect(hdc, &bar_rc, bar_bg);
                let line_rc = RECT {
                    left: 0,
                    top: tb_h - 1,
                    right: client_rc.right,
                    bottom: tb_h,
                };
                FillRect(hdc, &line_rc, border_brush);
                let _ = DeleteObject(HGDIOBJ(bar_bg.0));
                let _ = DeleteObject(HGDIOBJ(border_brush.0));
            }

            let font = create_toolbar_font(dpi);
            let font_small = unsafe {
                CreateFontW(
                    -scale_px(11, dpi),
                    0,
                    0,
                    0,
                    FW_MEDIUM.0 as i32,
                    0,
                    0,
                    0,
                    FONT_CHARSET(0),
                    FONT_OUTPUT_PRECISION(0),
                    FONT_CLIP_PRECISION(0),
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                )
            };
            let old_font = unsafe { SelectObject(hdc, HGDIOBJ(font.0)) };
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
            }

            let pad = scale_px(8, dpi);
            let btn_h = scale_px(26, dpi);
            let btn_y = (tb_h - btn_h) / 2;
            let zh = self.is_zh();
            let ordered = self.pool.ordered_slots();
            let active_id = self.pool.active_slot_id();
            let active_slot = self.pool.active_slot();
            let total_tabs = ordered.len();
            let show_add_host = total_tabs < MAX_CONCURRENT_HOSTS;
            let client_width = (client_rc.right - client_rc.left).max(1);

            let (raw_opted_in, raw_active) = {
                let rm = self.raw_mouse.borrow();
                (rm.is_opted_in(), rm.is_active())
            };

            // Build center status / telemetry summary upfront so layout planner guarantees space for it.
            let mut center_summary = String::new();
            let mut center_color = rgb(0x7A, 0xF0, 0xFA);
            let mut center_click_focus_borrow = false;

            if let Some(ref slot) = active_slot {
                let slot_lock_state = self
                    .slot_lock_states
                    .borrow()
                    .get(&slot.id)
                    .cloned()
                    .unwrap_or_default();
                let remote_lock_unlock_available = is_remote_lock_live_unlock_available(
                    &slot.host_os,
                    slot_lock_state.screen_sharing_available,
                );
                let mut parts: Vec<String> = Vec::new();
                if slot.is_handoff_reconnecting || slot.is_disconnected {
                    parts.push(slot.status_text.clone());
                } else if slot.is_connecting {
                    parts.push(if zh {
                        "正在握手验证…".into()
                    } else {
                        "Handshaking…".into()
                    });
                } else if let Some(lock_banner) = slot_lock_state.status_banner(&slot.host_os, zh) {
                    parts.push(lock_banner);
                } else if !slot.has_received_first_frame {
                    parts.push(if zh {
                        "已连接 · 等待首帧…".into()
                    } else {
                        "Connected · Waiting for frame…".into()
                    });
                } else if slot.focus_notice_text.is_some() {
                    parts.push(if zh {
                        "点击接管焦点".into()
                    } else {
                        "Click to borrow".into()
                    });
                    center_click_focus_borrow = !slot.is_disconnected;
                } else if let Some(ref hover_hint) = *self.hovered_toolbar_hint.borrow() {
                    parts.push(hover_hint.clone());
                } else if raw_active {
                    parts.push(if zh {
                        format!("FPS 鼠标已锁定（按 {RAW_MOUSE_SHORTCUT_HINT} 释放）")
                    } else {
                        format!("FPS Mouse Locked ({RAW_MOUSE_SHORTCUT_HINT} to release)")
                    });
                } else {
                    if slot.live_fps > 0 {
                        parts.push(format!("{} FPS", slot.live_fps));
                    }
                    if let Some(rtt) = slot.live_rtt_ms {
                        parts.push(format!("{rtt} ms"));
                    }
                    if !slot.remote_resolution_text.is_empty() {
                        parts.push(slot.remote_resolution_text.clone());
                    }
                }

                if !parts.is_empty() {
                    center_summary = parts.join(" · ");
                    center_color = if slot.is_disconnected || slot_lock_state.feedback_is_error {
                        rgb(0xFF, 0x8A, 0x80)
                    } else if slot.is_handoff_reconnecting
                        || slot.is_connecting
                        || slot.focus_notice_text.is_some()
                        || slot_lock_state.is_secure_prompt()
                        || slot_lock_state.is_access_denied()
                        || (slot.remote_screen_locked && !remote_lock_unlock_available)
                    {
                        rgb(0xFB, 0xBF, 0x24)
                    } else {
                        rgb(0x7A, 0xF0, 0xFA)
                    };
                }
            }

            // Measure connected host tabs + optional Ctrl+Alt+1..4 shortcut badges with GDI font metrics.
            let mut tab_labels = Vec::with_capacity(total_tabs);
            let mut tab_specs = Vec::with_capacity(total_tabs);
            for (idx, slot) in ordered.iter().enumerate() {
                let is_active = active_id.as_deref() == Some(slot.id.as_str());
                let os_tag = match slot.host_os.as_str() {
                    "macos" => "Mac",
                    "windows" => "Win",
                    _ => "PC",
                };
                let label = format!("{os_tag} · {}", slot.host_name);
                unsafe {
                    SelectObject(hdc, HGDIOBJ(font.0));
                }
                let label_w = measure_text_width(hdc, &label);
                let base_chrome = scale_px(8 + 7 + 6 + 20 + 6, dpi); // dot + gaps + close '×'
                let no_badge_pref =
                    (base_chrome + label_w).clamp(scale_px(88, dpi), scale_px(185, dpi));

                let (full_badge_extra, compact_badge_extra) = if total_tabs > 1 && idx < 4 {
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font_small.0));
                    }
                    let full_sc = host_tab_shortcut_label(idx, total_tabs, false).unwrap_or("");
                    let comp_sc = host_tab_shortcut_label(idx, total_tabs, true).unwrap_or("");
                    let fw = measure_text_width(hdc, full_sc) + scale_px(14, dpi);
                    let cw = measure_text_width(hdc, comp_sc) + scale_px(12, dpi);
                    (fw, cw)
                } else {
                    (0, 0)
                };
                let full_w = if full_badge_extra > 0 {
                    (base_chrome + label_w + full_badge_extra)
                        .clamp(scale_px(132, dpi), scale_px(216, dpi))
                } else {
                    no_badge_pref
                };
                let compact_w = if compact_badge_extra > 0 {
                    (scale_px(76, dpi) + compact_badge_extra).min(full_w)
                } else {
                    scale_px(76, dpi).min(full_w)
                };
                let min_w = scale_px(68, dpi).min(compact_w);

                tab_labels.push(label);
                tab_specs.push(ToolbarTabSpec {
                    index: idx,
                    is_active,
                    full_width: full_w,
                    compact_width: compact_w,
                    min_width: min_w,
                });
            }
            unsafe {
                SelectObject(hdc, HGDIOBJ(font.0));
            }

            // Prepare right-side toolbar control descriptors & measure GDI pill widths.
            struct ControlRenderSpec {
                kind: ToolbarRightControlKind,
                label: String,
                pill_width: i32,
                fill: COLORREF,
                border: COLORREF,
                fg: COLORREF,
                action: ToolbarHitAction,
                hover_hint: String,
            }

            let tight_logical = client_width < scale_px(820, dpi);
            let is_fs = self.is_fullscreen();
            let clip_on = *self.clipboard_sync_enabled.borrow();
            let audio_on = active_slot.as_ref().is_some_and(|s| s.audio_enabled);

            let make_spec = |kind: ToolbarRightControlKind,
                             label: String,
                             fill: COLORREF,
                             border: COLORREF,
                             fg: COLORREF,
                             action: ToolbarHitAction,
                             hover_hint: String|
             -> ControlRenderSpec {
                let text_w = measure_text_width(hdc, &label);
                let pill_width = toolbar_pill_width(text_w, dpi);
                ControlRenderSpec {
                    kind,
                    label,
                    pill_width,
                    fill,
                    border,
                    fg,
                    action,
                    hover_hint,
                }
            };

            let mut specs_by_kind: Vec<ControlRenderSpec> = Vec::with_capacity(10);
            let mut primary_candidates: Vec<ToolbarControlCandidate> = Vec::with_capacity(5);
            let mut secondary_candidates: Vec<ToolbarControlCandidate> = Vec::with_capacity(5);

            // Primary 1: Disconnect
            let disc_spec = make_spec(
                ToolbarRightControlKind::Disconnect,
                if zh { "断开" } else { "End" }.into(),
                rgb(0x3E, 0x1E, 0x22),
                rgb(0x7F, 0x2D, 0x34),
                rgb(0xFF, 0x8A, 0x80),
                ToolbarHitAction::DisconnectActive,
                if zh {
                    "断开当前电脑连接".into()
                } else {
                    "Disconnect current computer".into()
                },
            );
            primary_candidates.push(ToolbarControlCandidate {
                kind: disc_spec.kind,
                pill_width: disc_spec.pill_width,
            });
            specs_by_kind.push(disc_spec);

            // Primary 2: More (⋯)
            let more_active = raw_active || raw_opted_in;
            let more_label = if tight_logical {
                "⋯".to_string()
            } else if zh {
                "更多 ⋯".to_string()
            } else {
                "More ⋯".to_string()
            };
            let more_spec = make_spec(
                ToolbarRightControlKind::More,
                more_label,
                if more_active {
                    rgb(0x13, 0x2B, 0x35)
                } else {
                    rgb(0x1E, 0x22, 0x2B)
                },
                if more_active {
                    rgb(0x17, 0xC2, 0xD6)
                } else {
                    rgb(0x32, 0x37, 0x45)
                },
                rgb(0xE2, 0xE8, 0xF0),
                ToolbarHitAction::MoreMenu(RECT::default()),
                if zh {
                    "更多操作 · 发送 F11 / Ctrl+Alt+Del 到远程".into()
                } else {
                    "More controls · Send F11 / Ctrl+Alt+Del to remote".into()
                },
            );
            primary_candidates.push(ToolbarControlCandidate {
                kind: more_spec.kind,
                pill_width: more_spec.pill_width,
            });
            specs_by_kind.push(more_spec);

            // Primary 3: Fullscreen (F11 / Ctrl+Alt+F)
            let fs_label = if is_fs {
                if tight_logical {
                    if zh { "退出全屏" } else { "Exit FS" }
                } else if zh {
                    "退出全屏 F11"
                } else {
                    "Exit FS F11"
                }
            } else if tight_logical {
                if zh { "全屏" } else { "Full" }
            } else if zh {
                "全屏 F11"
            } else {
                "Full F11"
            };
            let fs_spec = make_spec(
                ToolbarRightControlKind::ToggleFullScreen,
                fs_label.into(),
                rgb(0x1E, 0x22, 0x2B),
                rgb(0x32, 0x37, 0x45),
                rgb(0xE2, 0xE8, 0xF0),
                ToolbarHitAction::ToggleFullScreen,
                if is_fs {
                    if zh {
                        format!("退出全屏 ({FULLSCREEN_SHORTCUT_HINT})")
                    } else {
                        format!("Exit Fullscreen ({FULLSCREEN_SHORTCUT_HINT})")
                    }
                } else if zh {
                    format!("全屏显示 ({FULLSCREEN_SHORTCUT_HINT})")
                } else {
                    format!("Fullscreen ({FULLSCREEN_SHORTCUT_HINT})")
                },
            );
            primary_candidates.push(ToolbarControlCandidate {
                kind: fs_spec.kind,
                pill_width: fs_spec.pill_width,
            });
            specs_by_kind.push(fs_spec);

            // Primary 4: Audio
            let audio_spec = make_spec(
                ToolbarRightControlKind::ToggleAudio,
                if audio_on {
                    if zh { "声音开" } else { "Audio" }
                } else if zh {
                    "静音"
                } else {
                    "Muted"
                }
                .into(),
                if audio_on {
                    rgb(0x10, 0x2E, 0x38)
                } else {
                    rgb(0x1E, 0x22, 0x2B)
                },
                if audio_on {
                    rgb(0x17, 0xC2, 0xD6)
                } else {
                    rgb(0x32, 0x37, 0x45)
                },
                if audio_on {
                    rgb(0x7A, 0xF0, 0xFA)
                } else {
                    rgb(0x94, 0xA3, 0xB8)
                },
                ToolbarHitAction::ToggleAudio,
                if zh {
                    "切换远程声音开关".into()
                } else {
                    "Toggle remote audio".into()
                },
            );
            primary_candidates.push(ToolbarControlCandidate {
                kind: audio_spec.kind,
                pill_width: audio_spec.pill_width,
            });
            specs_by_kind.push(audio_spec);

            // Primary 5: Display target (when host supports display switching)
            if let Some(ref slot) = active_slot
                && slot.supports_display_target_and_pause
                && !slot.displays.is_empty()
            {
                let badge = slot
                    .displays
                    .iter()
                    .find(|d| d.id == slot.active_display_id)
                    .map(|d| {
                        if d.is_virtual {
                            if zh { "虚拟副屏" } else { "Virtual" }
                        } else if d.is_primary {
                            if zh { "实体主屏" } else { "Primary" }
                        } else {
                            d.name.as_str()
                        }
                    })
                    .unwrap_or(if zh { "实体主屏" } else { "Primary" });
                let dt_spec = make_spec(
                    ToolbarRightControlKind::DisplayTarget,
                    badge.into(),
                    rgb(0x10, 0x2E, 0x38),
                    rgb(0x17, 0xC2, 0xD6),
                    rgb(0x7A, 0xF0, 0xFA),
                    ToolbarHitAction::DisplayTargetMenu(RECT::default()),
                    if zh {
                        "切换远程屏幕".into()
                    } else {
                        "Switch remote display".into()
                    },
                );
                primary_candidates.push(ToolbarControlCandidate {
                    kind: dt_spec.kind,
                    pill_width: dt_spec.pill_width,
                });
                specs_by_kind.push(dt_spec);
            }

            // Secondary 1: FPS Relative Mouse (`Ctrl+Alt+M`) with active/release state
            if active_slot.as_ref().is_some_and(|s| s.is_connected) {
                let raw_label = if raw_active {
                    if zh {
                        "释放鼠标 Ctrl+Alt+M"
                    } else {
                        "Release Ctrl+Alt+M"
                    }
                } else if raw_opted_in {
                    if zh { "FPS鼠标开" } else { "FPS Mouse On" }
                } else if zh {
                    "FPS鼠标"
                } else {
                    "FPS Mouse"
                };
                let raw_on = raw_active || raw_opted_in;
                let raw_spec = make_spec(
                    ToolbarRightControlKind::RawMouse,
                    raw_label.into(),
                    if raw_on {
                        rgb(0x10, 0x2E, 0x38)
                    } else {
                        rgb(0x1E, 0x22, 0x2B)
                    },
                    if raw_on {
                        rgb(0x17, 0xC2, 0xD6)
                    } else {
                        rgb(0x32, 0x37, 0x45)
                    },
                    if raw_on {
                        rgb(0x7A, 0xF0, 0xFA)
                    } else {
                        rgb(0x94, 0xA3, 0xB8)
                    },
                    ToolbarHitAction::ToggleRawMouse,
                    if raw_on {
                        if zh {
                            format!("释放 FPS 相对鼠标捕获 ({RAW_MOUSE_SHORTCUT_HINT})")
                        } else {
                            format!("Release FPS Relative Mouse ({RAW_MOUSE_SHORTCUT_HINT})")
                        }
                    } else if zh {
                        format!("开启 FPS 相对鼠标捕获 ({RAW_MOUSE_SHORTCUT_HINT})")
                    } else {
                        format!("Enable FPS Relative Mouse ({RAW_MOUSE_SHORTCUT_HINT})")
                    },
                );
                secondary_candidates.push(ToolbarControlCandidate {
                    kind: raw_spec.kind,
                    pill_width: raw_spec.pill_width,
                });
                specs_by_kind.push(raw_spec);
            }

            // Secondary 2: Clipboard Sync
            let clip_spec = make_spec(
                ToolbarRightControlKind::Clipboard,
                if zh { "剪贴板" } else { "Clip" }.into(),
                if clip_on {
                    rgb(0x10, 0x2E, 0x38)
                } else {
                    rgb(0x1E, 0x22, 0x2B)
                },
                if clip_on {
                    rgb(0x17, 0xC2, 0xD6)
                } else {
                    rgb(0x32, 0x37, 0x45)
                },
                if clip_on {
                    rgb(0x7A, 0xF0, 0xFA)
                } else {
                    rgb(0x94, 0xA3, 0xB8)
                },
                ToolbarHitAction::ToggleClipboard,
                if zh {
                    "双向剪贴板同步".into()
                } else {
                    "Bidirectional clipboard sync".into()
                },
            );
            secondary_candidates.push(ToolbarControlCandidate {
                kind: clip_spec.kind,
                pill_width: clip_spec.pill_width,
            });
            specs_by_kind.push(clip_spec);

            // Secondary 3: Send File
            if active_slot.as_ref().is_some_and(|s| s.is_connected) {
                let send_spec = make_spec(
                    ToolbarRightControlKind::SendFile,
                    if zh { "传文件" } else { "Send" }.into(),
                    rgb(0x1E, 0x22, 0x2B),
                    rgb(0x32, 0x37, 0x45),
                    rgb(0xE2, 0xE8, 0xF0),
                    ToolbarHitAction::SendFile,
                    if zh {
                        "发送文件到远程电脑（支持拖拽）".into()
                    } else {
                        "Send file to remote computer (or drag & drop)".into()
                    },
                );
                secondary_candidates.push(ToolbarControlCandidate {
                    kind: send_spec.kind,
                    pill_width: send_spec.pill_width,
                });
                specs_by_kind.push(send_spec);
            }

            // Secondary 4 & 5: Display Mode + Refresh Rate
            if let Some(ref slot) = active_slot {
                if !slot.supports_display_target_and_pause || slot.active_display_id == "virtual" {
                    let mode_spec = make_spec(
                        ToolbarRightControlKind::DisplayMode,
                        slot.display_mode.short_badge(zh).into(),
                        rgb(0x1E, 0x22, 0x2B),
                        rgb(0x32, 0x37, 0x45),
                        rgb(0xD5, 0xDC, 0xE8),
                        ToolbarHitAction::DisplayModeMenu(RECT::default()),
                        if zh {
                            "调整虚拟副屏画质与分辨率".into()
                        } else {
                            "Virtual display resolution & scale".into()
                        },
                    );
                    secondary_candidates.push(ToolbarControlCandidate {
                        kind: mode_spec.kind,
                        pill_width: mode_spec.pill_width,
                    });
                    specs_by_kind.push(mode_spec);
                }

                let hz_label = if slot.preferred_refresh_hz == 0 {
                    let eff =
                        self.effective_refresh_hz(0, slot.live_rtt_ms, slot.is_likely_wan_route);
                    if zh {
                        format!("自动 {eff}Hz")
                    } else {
                        format!("Auto {eff}Hz")
                    }
                } else {
                    format!("{}Hz", slot.preferred_refresh_hz)
                };
                let hz_spec = make_spec(
                    ToolbarRightControlKind::RefreshRate,
                    hz_label,
                    rgb(0x1E, 0x22, 0x2B),
                    rgb(0x32, 0x37, 0x45),
                    rgb(0xD5, 0xDC, 0xE8),
                    ToolbarHitAction::RefreshMenu(RECT::default()),
                    if zh {
                        "调整目标刷新率 (60Hz / 120Hz)".into()
                    } else {
                        "Target refresh rate (60Hz / 120Hz)".into()
                    },
                );
                secondary_candidates.push(ToolbarControlCandidate {
                    kind: hz_spec.kind,
                    pill_width: hz_spec.pill_width,
                });
                specs_by_kind.push(hz_spec);
            }

            let plan = plan_viewer_toolbar_layout(
                client_width,
                dpi,
                &tab_specs,
                show_add_host,
                !center_summary.is_empty(),
                &primary_candidates,
                &secondary_candidates,
            );

            *self.overflow_toolbar_controls.borrow_mut() = plan.overflow_controls.clone();
            self.has_overflow_toolbar_tabs
                .set(!plan.overflow_tab_indices.is_empty());
            self.add_host_toolbar_overflowed
                .set(plan.add_host_overflowed);

            // Draw planned left-side host tabs + Ctrl+Alt+1..4 shortcut badges
            for ptab in &plan.visible_tabs {
                let slot = &ordered[ptab.index];
                let label = &tab_labels[ptab.index];
                let is_active = active_id.as_deref() == Some(slot.id.as_str());
                let tab_rc = RECT {
                    left: ptab.left,
                    top: btn_y,
                    right: ptab.right,
                    bottom: btn_y + btn_h,
                };
                let fill = if is_active {
                    rgb(0x23, 0x29, 0x36)
                } else {
                    rgb(0x1D, 0x1F, 0x26)
                };
                let border = if is_active {
                    rgb(0x17, 0xC2, 0xD6)
                } else {
                    rgb(0x2F, 0x33, 0x40)
                };
                draw_pill(hdc, tab_rc, fill, border, scale_px(7, dpi));

                let dot_color = if slot.is_disconnected {
                    rgb(0xEF, 0x44, 0x44)
                } else if slot.is_connecting {
                    rgb(0xF5, 0x9E, 0x0B)
                } else if is_active {
                    rgb(0x22, 0xC5, 0x5E)
                } else {
                    rgb(0x3B, 0x82, 0xF6)
                };
                let dot_sz = scale_px(7, dpi);
                let dot_rc = RECT {
                    left: tab_rc.left + scale_px(8, dpi),
                    top: tab_rc.top + (btn_h - dot_sz) / 2,
                    right: tab_rc.left + scale_px(8, dpi) + dot_sz,
                    bottom: tab_rc.top + (btn_h + dot_sz) / 2,
                };
                draw_pill(hdc, dot_rc, dot_color, dot_color, dot_sz);

                let close_w = scale_px(20, dpi);
                let close_rc = RECT {
                    left: tab_rc.right - close_w,
                    top: tab_rc.top,
                    right: tab_rc.right,
                    bottom: tab_rc.bottom,
                };

                let badge_str = match ptab.badge_mode {
                    TabBadgeMode::Full => host_tab_shortcut_label(ptab.index, total_tabs, false),
                    TabBadgeMode::Compact => host_tab_shortcut_label(ptab.index, total_tabs, true),
                    TabBadgeMode::None => None,
                };
                let mut text_right = close_rc.left;
                if let Some(btxt) = badge_str {
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font_small.0));
                    }
                    let bw = measure_text_width(hdc, btxt) + scale_px(10, dpi);
                    let badge_rc = RECT {
                        left: close_rc.left - scale_px(2, dpi) - bw,
                        top: tab_rc.top + scale_px(4, dpi),
                        right: close_rc.left - scale_px(2, dpi),
                        bottom: tab_rc.bottom - scale_px(4, dpi),
                    };
                    if badge_rc.left > dot_rc.right + scale_px(28, dpi) {
                        let b_fill = if is_active {
                            rgb(0x13, 0x33, 0x40)
                        } else {
                            rgb(0x25, 0x28, 0x33)
                        };
                        let b_border = if is_active {
                            rgb(0x17, 0xC2, 0xD6)
                        } else {
                            rgb(0x38, 0x3D, 0x4D)
                        };
                        draw_pill(hdc, badge_rc, b_fill, b_border, scale_px(4, dpi));
                        draw_text_aligned(
                            hdc,
                            btxt,
                            badge_rc,
                            if is_active {
                                rgb(0x7A, 0xF0, 0xFA)
                            } else {
                                rgb(0xC8, 0xD0, 0xDF)
                            },
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                        text_right = badge_rc.left - scale_px(4, dpi);
                    }
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font.0));
                    }
                }

                let text_rc = RECT {
                    left: dot_rc.right + scale_px(6, dpi),
                    top: tab_rc.top,
                    right: text_right.max(dot_rc.right + scale_px(8, dpi)),
                    bottom: tab_rc.bottom,
                };
                draw_text_aligned(
                    hdc,
                    label,
                    text_rc,
                    if is_active {
                        rgb(0xF5, 0xF7, 0xFA)
                    } else {
                        rgb(0x9E, 0xA5, 0xB5)
                    },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                draw_text_aligned(
                    hdc,
                    "×",
                    close_rc,
                    rgb(0x9E, 0xA5, 0xB5),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                let tab_hint = match host_tab_shortcut_label(ptab.index, total_tabs, false) {
                    Some(sc) => {
                        if zh {
                            Some(format!("切换到 {label} ({sc})"))
                        } else {
                            Some(format!("Switch to {label} ({sc})"))
                        }
                    }
                    None => None,
                };
                let switch_rc = RECT {
                    left: tab_rc.left,
                    top: tab_rc.top,
                    right: close_rc.left,
                    bottom: tab_rc.bottom,
                };
                hit_boxes.push(ToolbarHitBox {
                    rect: switch_rc,
                    action: ToolbarHitAction::SwitchSlot(slot.id.clone()),
                    hover_hint: tab_hint,
                });
                hit_boxes.push(ToolbarHitBox {
                    rect: close_rc,
                    action: ToolbarHitAction::CloseSlot(slot.id.clone()),
                    hover_hint: Some(if zh {
                        format!("关闭 {label}")
                    } else {
                        format!("Close {label}")
                    }),
                });
            }

            if let Some((add_left, add_right)) = plan.add_host_span {
                let add_rc = RECT {
                    left: add_left,
                    top: btn_y,
                    right: add_right,
                    bottom: btn_y + btn_h,
                };
                draw_pill(
                    hdc,
                    add_rc,
                    rgb(0x1E, 0x21, 0x2A),
                    rgb(0x32, 0x37, 0x45),
                    scale_px(7, dpi),
                );
                draw_text_aligned(
                    hdc,
                    "+",
                    add_rc,
                    rgb(0xD5, 0xDC, 0xE8),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                hit_boxes.push(ToolbarHitBox {
                    rect: add_rc,
                    action: ToolbarHitAction::AddHost,
                    hover_hint: Some(if zh {
                        "打开其他电脑列表".into()
                    } else {
                        "Other Computers".into()
                    }),
                });
            }

            // Draw planned right-side pills
            let inset_x = toolbar_pill_text_inset_x(dpi);
            for pctrl in &plan.inline_right {
                let Some(spec) = specs_by_kind.iter().find(|s| s.kind == pctrl.kind) else {
                    continue;
                };
                let rc = RECT {
                    left: pctrl.left,
                    top: btn_y,
                    right: pctrl.right,
                    bottom: btn_y + btn_h,
                };
                draw_pill(hdc, rc, spec.fill, spec.border, scale_px(7, dpi));
                let text_rc = RECT {
                    left: rc.left + inset_x,
                    top: rc.top,
                    right: rc.right - inset_x,
                    bottom: rc.bottom,
                };
                draw_text_aligned(
                    hdc,
                    &spec.label,
                    text_rc,
                    spec.fg,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                let final_action = match spec.action.clone() {
                    ToolbarHitAction::DisplayTargetMenu(_) => {
                        ToolbarHitAction::DisplayTargetMenu(rc)
                    }
                    ToolbarHitAction::DisplayModeMenu(_) => ToolbarHitAction::DisplayModeMenu(rc),
                    ToolbarHitAction::RefreshMenu(_) => ToolbarHitAction::RefreshMenu(rc),
                    ToolbarHitAction::MoreMenu(_) => ToolbarHitAction::MoreMenu(rc),
                    other => other,
                };
                hit_boxes.push(ToolbarHitBox {
                    rect: rc,
                    action: final_action,
                    hover_hint: Some(spec.hover_hint.clone()),
                });
            }

            // Draw center telemetry / lock status / hover shortcut hint in guaranteed center_span
            let (center_left, center_right) = plan.center_span;
            if !center_summary.is_empty() && center_right - center_left >= scale_px(48, dpi) {
                unsafe {
                    SelectObject(hdc, HGDIOBJ(font_small.0));
                }
                let tel_rc = RECT {
                    left: center_left + scale_px(6, dpi),
                    top: btn_y,
                    right: (center_right - scale_px(6, dpi)).max(center_left + scale_px(8, dpi)),
                    bottom: btn_y + btn_h,
                };
                draw_text_aligned(
                    hdc,
                    &center_summary,
                    tel_rc,
                    center_color,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                if center_click_focus_borrow {
                    hit_boxes.push(ToolbarHitBox {
                        rect: tel_rc,
                        action: ToolbarHitAction::ConfirmFocusBorrow,
                        hover_hint: None,
                    });
                }
                unsafe {
                    SelectObject(hdc, HGDIOBJ(font.0));
                }
            }

            // Compact inline Unlock Bar (shown for BOTH Windows AND macOS hosts on PreLogon/Locked):
            // Username (optional/pre-filled) + masked Password input + Unlock button + Windows Ctrl+Alt+Del button.
            let fb_h = self.file_bar_height();
            let chrome_bottom = tb_h.max(0) + ub_h + fb_h;
            if ub_h > 0
                && let Some(ref slot) = active_slot
            {
                let gap = scale_px(6, dpi);
                let ub_top = tb_h.max(0);
                let ub_rc = RECT {
                    left: 0,
                    top: ub_top,
                    right: client_rc.right,
                    bottom: ub_top + ub_h,
                };
                let ub_bg = unsafe { CreateSolidBrush(rgb(0x13, 0x16, 0x1F)) };
                let ub_border = unsafe { CreateSolidBrush(rgb(0x28, 0x30, 0x3F)) };
                unsafe {
                    FillRect(hdc, &ub_rc, ub_bg);
                    let line_rc = RECT {
                        left: 0,
                        top: ub_rc.bottom - 1,
                        right: client_rc.right,
                        bottom: ub_rc.bottom,
                    };
                    FillRect(hdc, &line_rc, ub_border);
                    let _ = DeleteObject(HGDIOBJ(ub_bg.0));
                    let _ = DeleteObject(HGDIOBJ(ub_border.0));
                    SelectObject(hdc, HGDIOBJ(font.0));
                }

                let lock_st = self
                    .slot_lock_states
                    .borrow()
                    .get(&slot.id)
                    .cloned()
                    .unwrap_or_default();
                let u_btn_h = scale_px(26, dpi);
                let u_y = ub_top + (ub_h - u_btn_h) / 2;
                let mut ux = pad;

                let tag_label = if lock_st.desktop_state == DesktopStateKind::PreLogon {
                    if zh { "远程登录" } else { "Sign In" }
                } else if zh {
                    "远程解锁"
                } else {
                    "Unlock"
                };
                let tag_w = measure_text_width(hdc, tag_label) + scale_px(12, dpi);
                let tag_rc = RECT {
                    left: ux,
                    top: u_y,
                    right: ux + tag_w,
                    bottom: u_y + u_btn_h,
                };
                draw_text_aligned(
                    hdc,
                    tag_label,
                    tag_rc,
                    rgb(0x7A, 0xF0, 0xFA),
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                ux = tag_rc.right + gap;

                if lock_st.remote_lock_unlock_available {
                    let user_focused = lock_st.focused_field == UnlockBarFocusField::Username;
                    let user_rc = RECT {
                        left: ux,
                        top: u_y,
                        right: ux + scale_px(150, dpi),
                        bottom: u_y + u_btn_h,
                    };
                    draw_pill(
                        hdc,
                        user_rc,
                        rgb(0x1B, 0x1F, 0x2B),
                        if user_focused {
                            rgb(0x17, 0xC2, 0xD6)
                        } else {
                            rgb(0x32, 0x37, 0x45)
                        },
                        scale_px(6, dpi),
                    );
                    let (user_disp, user_fg) = if !lock_st.username_input.is_empty() {
                        (lock_st.username_input.clone(), rgb(0xF5, 0xF7, 0xFA))
                    } else if zh {
                        ("用户名(可选)".to_string(), rgb(0x6E, 0x77, 0x8A))
                    } else {
                        ("Username (opt)".to_string(), rgb(0x6E, 0x77, 0x8A))
                    };
                    let user_text_rc = RECT {
                        left: user_rc.left + scale_px(8, dpi),
                        top: user_rc.top,
                        right: user_rc.right - scale_px(8, dpi),
                        bottom: user_rc.bottom,
                    };
                    draw_text_aligned(
                        hdc,
                        &user_disp,
                        user_text_rc,
                        user_fg,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    hit_boxes.push(ToolbarHitBox {
                        rect: user_rc,
                        action: ToolbarHitAction::FocusUnlockUsername,
                        hover_hint: None,
                    });
                    ux = user_rc.right + gap;

                    let pass_focused = lock_st.focused_field == UnlockBarFocusField::Password;
                    let pass_rc = RECT {
                        left: ux,
                        top: u_y,
                        right: ux + scale_px(188, dpi),
                        bottom: u_y + u_btn_h,
                    };
                    draw_pill(
                        hdc,
                        pass_rc,
                        rgb(0x1B, 0x1F, 0x2B),
                        if pass_focused {
                            rgb(0x17, 0xC2, 0xD6)
                        } else {
                            rgb(0x32, 0x37, 0x45)
                        },
                        scale_px(6, dpi),
                    );
                    let pass_len = lock_st.password_input.chars().count();
                    let (pass_disp, pass_fg) = if pass_len > 0 {
                        ("•".repeat(pass_len.min(28)), rgb(0xF5, 0xF7, 0xFA))
                    } else if zh {
                        ("输入密码 / PIN 回车解锁".to_string(), rgb(0x6E, 0x77, 0x8A))
                    } else {
                        ("Password / PIN (Enter)".to_string(), rgb(0x6E, 0x77, 0x8A))
                    };
                    let pass_text_rc = RECT {
                        left: pass_rc.left + scale_px(8, dpi),
                        top: pass_rc.top,
                        right: pass_rc.right - scale_px(8, dpi),
                        bottom: pass_rc.bottom,
                    };
                    draw_text_aligned(
                        hdc,
                        &pass_disp,
                        pass_text_rc,
                        pass_fg,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    hit_boxes.push(ToolbarHitBox {
                        rect: pass_rc,
                        action: ToolbarHitAction::FocusUnlockPassword,
                        hover_hint: None,
                    });
                    ux = pass_rc.right + gap;

                    let submit_label = if lock_st.unlock_in_flight_req_id.is_some() {
                        if zh { "解锁中…" } else { "Unlocking…" }
                    } else if zh {
                        "解锁"
                    } else {
                        "Unlock"
                    };
                    let submit_w = toolbar_pill_width(measure_text_width(hdc, submit_label), dpi);
                    let submit_rc = RECT {
                        left: ux,
                        top: u_y,
                        right: ux + submit_w,
                        bottom: u_y + u_btn_h,
                    };
                    draw_pill(
                        hdc,
                        submit_rc,
                        rgb(0x10, 0x38, 0x44),
                        rgb(0x17, 0xC2, 0xD6),
                        scale_px(6, dpi),
                    );
                    draw_text_aligned(
                        hdc,
                        submit_label,
                        submit_rc,
                        rgb(0xF5, 0xF7, 0xFA),
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                    hit_boxes.push(ToolbarHitBox {
                        rect: submit_rc,
                        action: ToolbarHitAction::SubmitRemoteUnlock,
                        hover_hint: None,
                    });
                    ux = submit_rc.right + gap;
                }

                if lock_st.should_show_sas_button(&slot.host_os) {
                    let sas_label = "Ctrl+Alt+Del";
                    let sas_w = toolbar_pill_width(measure_text_width(hdc, sas_label), dpi);
                    let sas_rc = RECT {
                        left: ux,
                        top: u_y,
                        right: ux + sas_w,
                        bottom: u_y + u_btn_h,
                    };
                    draw_pill(
                        hdc,
                        sas_rc,
                        rgb(0x1E, 0x22, 0x2B),
                        rgb(0x3B, 0x42, 0x54),
                        scale_px(6, dpi),
                    );
                    draw_text_aligned(
                        hdc,
                        sas_label,
                        sas_rc,
                        rgb(0xE2, 0xE8, 0xF0),
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                    hit_boxes.push(ToolbarHitBox {
                        rect: sas_rc,
                        action: ToolbarHitAction::SendCtrlAltDel,
                        hover_hint: None,
                    });
                    ux = sas_rc.right + gap;
                }

                if let Some(ref fb) = lock_st.feedback_message
                    && client_rc.right - ux > scale_px(80, dpi)
                {
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font_small.0));
                    }
                    let fb_rc = RECT {
                        left: ux + scale_px(4, dpi),
                        top: u_y,
                        right: client_rc.right - pad,
                        bottom: u_y + u_btn_h,
                    };
                    draw_text_aligned(
                        hdc,
                        fb,
                        fb_rc,
                        if lock_st.feedback_is_error {
                            rgb(0xFF, 0x8A, 0x80)
                        } else {
                            rgb(0x7A, 0xF0, 0xFA)
                        },
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }
            }

            // Compact inline File Transfer Bar (incoming consent / active progress / completed reveal or error).
            if fb_h > 0
                && let Some(ref slot) = active_slot
                && let Some(ft_state) = self.slot_file_states.borrow().get(&slot.id).cloned()
            {
                let fb_top = tb_h.max(0) + ub_h;
                let fb_rc = RECT {
                    left: 0,
                    top: fb_top,
                    right: client_rc.right,
                    bottom: fb_top + fb_h,
                };
                let fb_bg = unsafe { CreateSolidBrush(rgb(0x11, 0x18, 0x22)) };
                let fb_border = unsafe { CreateSolidBrush(rgb(0x1E, 0x3A, 0x4A)) };
                unsafe {
                    FillRect(hdc, &fb_rc, fb_bg);
                    let line_rc = RECT {
                        left: 0,
                        top: fb_rc.bottom - 1,
                        right: client_rc.right,
                        bottom: fb_rc.bottom,
                    };
                    FillRect(hdc, &line_rc, fb_border);
                    let _ = DeleteObject(HGDIOBJ(fb_bg.0));
                    let _ = DeleteObject(HGDIOBJ(fb_border.0));
                }

                let f_btn_h = scale_px(24, dpi);
                let f_y = fb_top + (fb_h - f_btn_h) / 2;
                let mut frx = client_rc.right - pad;
                let mut add_file_btn =
                    |label: &str,
                     bg: COLORREF,
                     border: COLORREF,
                     fg: COLORREF,
                     action: ToolbarHitAction| {
                        unsafe {
                            SelectObject(hdc, HGDIOBJ(font.0));
                        }
                        let tw = measure_text_width(hdc, label);
                        let w =
                            (tw + scale_px(20, dpi)).clamp(scale_px(56, dpi), scale_px(160, dpi));
                        let left = frx - w;
                        let rc = RECT {
                            left,
                            top: f_y,
                            right: frx,
                            bottom: f_y + f_btn_h,
                        };
                        draw_pill(hdc, rc, bg, border, scale_px(6, dpi));
                        draw_text_aligned(
                            hdc,
                            label,
                            rc,
                            fg,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                        hit_boxes.push(ToolbarHitBox {
                            rect: rc,
                            action,
                            hover_hint: None,
                        });
                        frx = left - scale_px(6, dpi);
                    };

                let (text_msg, text_color) = if let Some(offer) = ft_state.front_incoming_offer() {
                    add_file_btn(
                        if zh { "拒绝" } else { "Decline" },
                        rgb(0x3E, 0x1E, 0x22),
                        rgb(0x7F, 0x2D, 0x34),
                        rgb(0xFF, 0x8A, 0x80),
                        ToolbarHitAction::DeclineIncomingFile(offer.transfer_id),
                    );
                    add_file_btn(
                        if zh { "接收" } else { "Accept" },
                        rgb(0x10, 0x3A, 0x44),
                        rgb(0x17, 0xC2, 0xD6),
                        rgb(0x7A, 0xF0, 0xFA),
                        ToolbarHitAction::AcceptIncomingFile(offer.transfer_id),
                    );
                    let size_lbl = format_file_size(offer.size_bytes);
                    let msg = if zh {
                        format!(
                            "收到来自 {} 的文件：{} ({size_lbl})",
                            slot.host_name, offer.filename
                        )
                    } else {
                        format!(
                            "Incoming file from {}: {} ({size_lbl})",
                            slot.host_name, offer.filename
                        )
                    };
                    (msg, rgb(0xE2, 0xE8, 0xF0))
                } else if let Some(ref active) = ft_state.active_transfer {
                    let pct = active
                        .bytes_done
                        .saturating_mul(100)
                        .checked_div(active.total_bytes)
                        .unwrap_or(0)
                        .min(100);
                    let verb = match active.direction {
                        FileTransferDirection::Sending => {
                            if zh {
                                "正在发送"
                            } else {
                                "Sending"
                            }
                        }
                        FileTransferDirection::Receiving => {
                            if zh {
                                "正在接收"
                            } else {
                                "Receiving"
                            }
                        }
                    };
                    let msg = format!(
                        "{verb} {} · {pct}% ({} / {})",
                        active.filename,
                        format_file_size(active.bytes_done),
                        format_file_size(active.total_bytes),
                    );
                    (msg, rgb(0x7A, 0xF0, 0xFA))
                } else if let Some(ref banner) = ft_state.banner {
                    add_file_btn(
                        if zh { "关闭" } else { "Dismiss" },
                        rgb(0x1E, 0x22, 0x2B),
                        rgb(0x32, 0x37, 0x45),
                        rgb(0x94, 0xA3, 0xB8),
                        ToolbarHitAction::DismissFileBanner,
                    );
                    if banner.saved_path.is_some() {
                        add_file_btn(
                            if zh {
                                "打开文件夹"
                            } else {
                                "Show in Folder"
                            },
                            rgb(0x10, 0x2E, 0x38),
                            rgb(0x17, 0xC2, 0xD6),
                            rgb(0x7A, 0xF0, 0xFA),
                            ToolbarHitAction::RevealReceivedFile,
                        );
                    }
                    let col = if banner.is_error {
                        rgb(0xFF, 0x8A, 0x80)
                    } else if banner.awaiting_receipt {
                        rgb(0xFF, 0xCC, 0x80)
                    } else {
                        rgb(0x86, 0xEF, 0xAC)
                    };
                    (banner.message.clone(), col)
                } else {
                    (String::new(), rgb(0xE2, 0xE8, 0xF0))
                };

                if !text_msg.is_empty() && frx > pad + scale_px(60, dpi) {
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font.0));
                    }
                    let txt_rc = RECT {
                        left: pad + scale_px(4, dpi),
                        top: f_y,
                        right: frx - scale_px(8, dpi),
                        bottom: f_y + f_btn_h,
                    };
                    draw_text_aligned(
                        hdc,
                        &text_msg,
                        txt_rc,
                        text_color,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }
            }

            // When video canvas is hidden (handshaking, waiting for first frame, pairing rejected,
            // network lost, or idle after last disconnect), paint a clean dark status card below
            // the toolbar with 1-click Re-pair / Reconnect / Add Host action buttons.
            let show_overlay = !should_show_viewer_canvas(active_slot.as_ref());
            if show_overlay && client_rc.bottom > chrome_bottom {
                let body_rc = RECT {
                    left: 0,
                    top: chrome_bottom,
                    right: client_rc.right,
                    bottom: client_rc.bottom,
                };
                let body_bg = unsafe { CreateSolidBrush(rgb(0x0D, 0x0F, 0x14)) };
                unsafe {
                    FillRect(hdc, &body_rc, body_bg);
                    let _ = DeleteObject(HGDIOBJ(body_bg.0));
                }

                let cx = (body_rc.left + body_rc.right) / 2;
                let cy = (body_rc.top + body_rc.bottom) / 2;
                let card_w =
                    scale_px(480, dpi).min((body_rc.right - body_rc.left) - scale_px(32, dpi));
                let card_h = scale_px(180, dpi);
                let card_rc = RECT {
                    left: cx - card_w / 2,
                    top: (cy - card_h / 2).max(chrome_bottom + scale_px(16, dpi)),
                    right: cx + card_w / 2,
                    bottom: (cy + card_h / 2).max(chrome_bottom + scale_px(16, dpi) + card_h),
                };

                let (headline, detail, accent, primary_btn): (
                    String,
                    String,
                    COLORREF,
                    Option<(String, ToolbarHitAction)>,
                ) = match active_slot {
                    Some(ref slot) if slot.is_disconnected => match slot.disconnect_kind {
                        Some(DisconnectKind::PairingRejected) => (
                            if zh {
                                "配对被拒绝（配对码无效或已过期）".to_string()
                            } else {
                                "Pairing Rejected (Invalid or Expired Code)".to_string()
                            },
                            if zh {
                                "请前往主界面重新扫码或粘贴目标电脑最新的配对码。".to_string()
                            } else {
                                "Return to Vela Hub and scan/paste a fresh pairing code."
                                    .to_string()
                            },
                            rgb(0xEF, 0x44, 0x44),
                            Some((
                                if zh { "重新配对" } else { "Re-pair" }.to_string(),
                                ToolbarHitAction::AddHost,
                            )),
                        ),
                        Some(DisconnectKind::RemoteClosed) => (
                            if zh {
                                format!("{} 已断开连接", slot.host_name)
                            } else {
                                format!("{} Disconnected", slot.host_name)
                            },
                            if !slot.disconnect_reason.is_empty() {
                                slot.disconnect_reason.clone()
                            } else if zh {
                                "远程主机结束了当前会话，可随时重新连接。".to_string()
                            } else {
                                "The remote host ended the session. Click Reconnect to resume."
                                    .to_string()
                            },
                            rgb(0xF5, 0x9E, 0x0B),
                            Some((
                                if zh { "重新连接" } else { "Reconnect" }.to_string(),
                                ToolbarHitAction::ReconnectSlot(slot.id.clone()),
                            )),
                        ),
                        Some(DisconnectKind::UserRequested) => (
                            if zh {
                                format!("已取消连接 {}", slot.host_name)
                            } else {
                                format!("Cancelled Connection to {}", slot.host_name)
                            },
                            if zh {
                                "已中止本次连接，可随时点击下方按钮原地重试。".to_string()
                            } else {
                                "Connection attempt cancelled. Click Reconnect to retry in place."
                                    .to_string()
                            },
                            rgb(0x64, 0x74, 0x8B),
                            Some((
                                if zh { "重新连接" } else { "Reconnect" }.to_string(),
                                ToolbarHitAction::ReconnectSlot(slot.id.clone()),
                            )),
                        ),
                        _ => (
                            if zh {
                                format!("与 {} 的网络连接中断", slot.host_name)
                            } else {
                                format!("Connection to {} Lost", slot.host_name)
                            },
                            if !slot.disconnect_reason.is_empty() {
                                slot.disconnect_reason.clone()
                            } else if zh {
                                "请检查网络或点击下方按钮立即重试连接。".to_string()
                            } else {
                                "Check network connectivity and click Reconnect.".to_string()
                            },
                            rgb(0xF5, 0x9E, 0x0B),
                            Some((
                                if zh { "重新连接" } else { "Reconnect" }.to_string(),
                                ToolbarHitAction::ReconnectSlot(slot.id.clone()),
                            )),
                        ),
                    },
                    Some(ref slot) if slot.is_handoff_reconnecting => (
                        slot.status_text.clone(),
                        if zh {
                            "远程主机正在切换桌面会话，即将自动恢复画面…".to_string()
                        } else {
                            "Remote host is switching desktop sessions; reconnecting automatically…"
                                .to_string()
                        },
                        rgb(0x17, 0xC2, 0xD6),
                        Some((
                            if zh { "取消重连" } else { "Cancel" }.to_string(),
                            ToolbarHitAction::CancelConnectingSlot(slot.id.clone()),
                        )),
                    ),
                    Some(ref slot) if slot.is_connecting => (
                        if zh {
                            format!("正在连接 {}…", slot.host_name)
                        } else {
                            format!("Connecting to {}…", slot.host_name)
                        },
                        if zh {
                            "正在建立 mTLS 1.3 QUIC 通道并等待对端确认握手…".to_string()
                        } else {
                            "Establishing mTLS 1.3 QUIC tunnel and awaiting HelloAck…".to_string()
                        },
                        rgb(0x17, 0xC2, 0xD6),
                        Some((
                            if zh { "取消连接" } else { "Cancel" }.to_string(),
                            ToolbarHitAction::CancelConnectingSlot(slot.id.clone()),
                        )),
                    ),
                    Some(ref slot) if slot.remote_screen_locked => {
                        let lock_state = self
                            .slot_lock_states
                            .borrow()
                            .get(&slot.id)
                            .cloned()
                            .unwrap_or_default();
                        let detail = if lock_state.remote_lock_unlock_available {
                            if zh {
                                "可直接在上方解锁栏输入密码并回车完成远程解锁。".to_string()
                            } else {
                                "Enter your password in the Unlock Bar above to unlock remotely."
                                    .to_string()
                            }
                        } else if slot.host_os.eq_ignore_ascii_case("macos") {
                            if zh {
                                "请先在远程 Mac「系统设置 → 通用 → 共享」中开启「屏幕共享」，即可远程预览锁屏并直接输密码解锁。".to_string()
                            } else {
                                "Enable Screen Sharing in System Settings → General → Sharing on the remote Mac to unlock remotely.".to_string()
                            }
                        } else if zh {
                            "该电脑未启用后台解锁服务，请在远程电脑本地解锁后自动恢复画面。"
                                .to_string()
                        } else {
                            "Host unlock service is unavailable; unlock the remote PC locally to resume."
                                .to_string()
                        };
                        (
                            lock_state
                                .status_banner(&slot.host_os, zh)
                                .unwrap_or_else(|| {
                                    format_remote_lock_banner_text(
                                        &slot.host_os,
                                        lock_state.screen_sharing_available,
                                        zh,
                                    )
                                }),
                            detail,
                            rgb(0xF5, 0x9E, 0x0B),
                            None,
                        )
                    }
                    Some(ref slot) => (
                        if zh {
                            format!("已与 {} 握手成功", slot.host_name)
                        } else {
                            format!("Connected to {}", slot.host_name)
                        },
                        if zh {
                            "正在等待远程主机推送首帧画面…".to_string()
                        } else {
                            "Waiting for the first video frame…".to_string()
                        },
                        rgb(0x22, 0xC5, 0x5E),
                        None,
                    ),
                    None => {
                        let last_name = self
                            .last_disconnected_host
                            .borrow()
                            .as_ref()
                            .map(|h| h.name.clone());
                        let btn = if let Some(ref name) = last_name {
                            Some((
                                if zh {
                                    format!("重新连接 {name}")
                                } else {
                                    format!("Reconnect {name}")
                                },
                                ToolbarHitAction::ReconnectLast,
                            ))
                        } else {
                            Some((
                                if zh {
                                    "+ 其他电脑"
                                } else {
                                    "+ Other Computers"
                                }
                                .to_string(),
                                ToolbarHitAction::AddHost,
                            ))
                        };
                        (
                            if zh {
                                "已断开所有远程会话".to_string()
                            } else {
                                "All Remote Sessions Disconnected".to_string()
                            },
                            if zh {
                                "可一键重新连接上一台电脑，或点击「+」选择其他电脑。".to_string()
                            } else {
                                "Reconnect your previous host or click + to connect another PC."
                                    .to_string()
                            },
                            rgb(0x64, 0x74, 0x8B),
                            btn,
                        )
                    }
                };

                draw_pill(
                    hdc,
                    card_rc,
                    rgb(0x16, 0x19, 0x22),
                    accent,
                    scale_px(12, dpi),
                );
                unsafe {
                    SelectObject(hdc, HGDIOBJ(font.0));
                }
                let title_rc = RECT {
                    left: card_rc.left + scale_px(20, dpi),
                    top: card_rc.top + scale_px(24, dpi),
                    right: card_rc.right - scale_px(20, dpi),
                    bottom: card_rc.top + scale_px(56, dpi),
                };
                draw_text_aligned(
                    hdc,
                    &headline,
                    title_rc,
                    rgb(0xF5, 0xF7, 0xFA),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                unsafe {
                    SelectObject(hdc, HGDIOBJ(font_small.0));
                }
                let desc_rc = RECT {
                    left: card_rc.left + scale_px(20, dpi),
                    top: title_rc.bottom + scale_px(6, dpi),
                    right: card_rc.right - scale_px(20, dpi),
                    bottom: title_rc.bottom + scale_px(42, dpi),
                };
                draw_text_aligned(
                    hdc,
                    &detail,
                    desc_rc,
                    rgb(0x9E, 0xA5, 0xB5),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );

                if let Some((btn_label, btn_action)) = primary_btn {
                    unsafe {
                        SelectObject(hdc, HGDIOBJ(font.0));
                    }
                    let btn_text_w = measure_text_width(hdc, &btn_label);
                    let max_bw = (card_w - scale_px(40, dpi)).max(scale_px(164, dpi));
                    let bw = (btn_text_w + scale_px(32, dpi)).clamp(scale_px(156, dpi), max_bw);
                    let bh = scale_px(34, dpi);
                    let b_rc = RECT {
                        left: cx - bw / 2,
                        top: card_rc.bottom - bh - scale_px(22, dpi),
                        right: cx + bw / 2,
                        bottom: card_rc.bottom - scale_px(22, dpi),
                    };
                    draw_pill(hdc, b_rc, rgb(0x10, 0x2E, 0x38), accent, scale_px(8, dpi));
                    let b_text_rc = RECT {
                        left: b_rc.left + scale_px(12, dpi),
                        top: b_rc.top,
                        right: b_rc.right - scale_px(12, dpi),
                        bottom: b_rc.bottom,
                    };
                    draw_text_aligned(
                        hdc,
                        &btn_label,
                        b_text_rc,
                        rgb(0xF5, 0xF7, 0xFA),
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    hit_boxes.push(ToolbarHitBox {
                        rect: b_rc,
                        action: btn_action,
                        hover_hint: None,
                    });
                }
            }

            unsafe {
                SelectObject(hdc, old_font);
                let _ = DeleteObject(HGDIOBJ(font.0));
                let _ = DeleteObject(HGDIOBJ(font_small.0));
            }
            *self.hit_boxes.borrow_mut() = hit_boxes;
        }

        fn handle_toolbar_click(&self, x: i32, y: i32) {
            let matched = self
                .hit_boxes
                .borrow()
                .iter()
                .find(|b| is_in_rect(b.rect, x, y))
                .map(|b| b.action.clone());
            let Some(action) = matched else {
                return;
            };
            match action {
                ToolbarHitAction::SwitchSlot(id) => self.switch_slot(&id),
                ToolbarHitAction::CloseSlot(id) => self.disconnect_slot(&id),
                ToolbarHitAction::CancelConnectingSlot(id) => self.cancel_connecting_slot(&id),
                ToolbarHitAction::ReconnectSlot(id) => self.reconnect_slot(&id),
                ToolbarHitAction::ReconnectLast => {
                    let host = self.last_disconnected_host.borrow_mut().take();
                    if let Some(h) = host {
                        self.connect_host(h);
                    } else {
                        (self.on_request_add_host)();
                    }
                }
                ToolbarHitAction::AddHost => (self.on_request_add_host)(),
                ToolbarHitAction::DisplayTargetMenu(rc) => {
                    self.show_display_target_menu(rc);
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::DisplayModeMenu(rc) => {
                    self.show_display_mode_menu(rc);
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::RefreshMenu(rc) => {
                    self.show_refresh_menu(rc);
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::MoreMenu(rc) => self.show_more_menu(rc),
                ToolbarHitAction::ToggleAudio => {
                    self.toggle_active_audio();
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::ToggleClipboard => {
                    self.toggle_clipboard_sync();
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::ToggleRawMouse => {
                    self.release_held_input_to_active_slot(false);
                    self.toggle_raw_mouse_opt_in();
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::SendFile => {
                    self.open_send_file_dialog();
                    self.restore_focus_for_active_tab();
                }
                ToolbarHitAction::AcceptIncomingFile(transfer_id) => {
                    if let Some(slot_id) = self.pool.active_slot_id() {
                        let pending = self
                            .slot_file_states
                            .borrow_mut()
                            .get_mut(&slot_id)
                            .and_then(|st| st.accept_incoming_offer(transfer_id));
                        if let Some(offer) = pending
                            && !self
                                .slots
                                .borrow()
                                .get(&slot_id)
                                .is_some_and(|h| h.authorize_incoming_file(transfer_id, offer))
                        {
                            let zh = self.is_zh();
                            self.slot_file_states
                                .borrow_mut()
                                .entry(slot_id)
                                .or_default()
                                .on_file_received(
                                    transfer_id,
                                    "",
                                    None,
                                    0,
                                    if zh {
                                        "无法授权接收"
                                    } else {
                                        "could not authorize transfer"
                                    },
                                    zh,
                                );
                        }
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                ToolbarHitAction::DeclineIncomingFile(transfer_id) => {
                    if let Some(slot_id) = self.pool.active_slot_id() {
                        let reply = self
                            .slot_file_states
                            .borrow_mut()
                            .get_mut(&slot_id)
                            .and_then(|st| st.decline_incoming_offer(transfer_id));
                        if let Some(msg) = reply
                            && let Some(h) = self.slots.borrow().get(&slot_id)
                        {
                            h.send_control(msg);
                        }
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                ToolbarHitAction::RevealReceivedFile => {
                    if let Some(slot_id) = self.pool.active_slot_id() {
                        let saved = self
                            .slot_file_states
                            .borrow()
                            .get(&slot_id)
                            .and_then(|st| st.banner.as_ref())
                            .and_then(|b| b.saved_path.clone());
                        if let Some(path) = saved {
                            Self::reveal_file_in_explorer(&path);
                        }
                    }
                }
                ToolbarHitAction::DismissFileBanner => {
                    if let Some(slot_id) = self.pool.active_slot_id() {
                        if let Some(st) = self.slot_file_states.borrow_mut().get_mut(&slot_id) {
                            st.dismiss_banner();
                        }
                        self.layout_children();
                        self.repaint_toolbar();
                    }
                }
                ToolbarHitAction::ToggleFullScreen => {
                    let next = !self.is_fullscreen();
                    self.set_fullscreen(next);
                }
                ToolbarHitAction::DisconnectActive => {
                    if let Some(id) = self.pool.active_slot_id() {
                        self.disconnect_slot(&id);
                    } else {
                        self.disconnect_all();
                    }
                }
                ToolbarHitAction::ConfirmFocusBorrow => {
                    if let Some(slot) = self.pool.active_slot() {
                        let (x_norm, y_norm) = slot.pending_focus_notice_point;
                        if let Some(h) = self.slots.borrow().get(&slot.id) {
                            h.send_control(ControlMessage::Input(InputEvent::ConfirmFocusBorrow {
                                x_norm: x_norm as f32,
                                y_norm: y_norm as f32,
                                button: MouseButton::Left,
                            }));
                        }
                        self.pool
                            .update_slot(&slot.id, |s| s.focus_notice_text = None);
                        self.repaint_toolbar();
                    }
                }
                ToolbarHitAction::FocusUnlockUsername => {
                    if let Some(id) = self.pool.active_slot_id()
                        && let Some(st) = self.slot_lock_states.borrow_mut().get_mut(&id)
                    {
                        st.focused_field = UnlockBarFocusField::Username;
                    }
                    unsafe {
                        let _ = SetFocus(Some(self.root_hwnd));
                    }
                    self.repaint_toolbar();
                }
                ToolbarHitAction::FocusUnlockPassword => {
                    if let Some(id) = self.pool.active_slot_id()
                        && let Some(st) = self.slot_lock_states.borrow_mut().get_mut(&id)
                    {
                        st.focused_field = UnlockBarFocusField::Password;
                    }
                    unsafe {
                        let _ = SetFocus(Some(self.root_hwnd));
                    }
                    self.repaint_toolbar();
                }
                ToolbarHitAction::SubmitRemoteUnlock => {
                    self.submit_active_unlock();
                }
                ToolbarHitAction::SendCtrlAltDel => {
                    self.send_active_ctrl_alt_del();
                }
            }
        }

        fn open_send_file_dialog(&self) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if !slot.is_connected {
                return;
            }
            let picked: Vec<std::path::PathBuf> = unsafe {
                let Ok(dialog): windows::core::Result<IFileOpenDialog> =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                else {
                    return;
                };
                if let Ok(opts) = dialog.GetOptions() {
                    let _ = dialog.SetOptions(
                        opts | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST,
                    );
                }
                if dialog.Show(Some(self.root_hwnd)).is_err() {
                    return;
                }
                let Ok(results) = dialog.GetResults() else {
                    return;
                };
                let count = results.GetCount().unwrap_or(0);
                let mut paths = Vec::with_capacity(count as usize);
                for idx in 0..count {
                    if let Ok(item) = results.GetItemAt(idx)
                        && let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH)
                    {
                        if let Ok(s) = pwstr.to_string()
                            && !s.is_empty()
                        {
                            paths.push(std::path::PathBuf::from(s));
                        }
                        CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
                    }
                }
                paths
            };
            if !picked.is_empty() {
                self.send_files_to_active_slot(picked);
            }
        }

        fn handle_drop_files(&self, hdrop: HDROP) {
            let mut paths = Vec::new();
            unsafe {
                let count = DragQueryFileW(hdrop, u32::MAX, None);
                for idx in 0..count {
                    let len = DragQueryFileW(hdrop, idx, None);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let copied = DragQueryFileW(hdrop, idx, Some(&mut buf));
                    if copied > 0 {
                        let s = String::from_utf16_lossy(&buf[..copied as usize]);
                        if !s.is_empty() {
                            paths.push(std::path::PathBuf::from(s));
                        }
                    }
                }
                DragFinish(hdrop);
            }
            if !paths.is_empty() {
                self.send_files_to_active_slot(paths);
            }
        }

        fn send_files_to_active_slot(&self, paths: Vec<std::path::PathBuf>) {
            let Some(slot) = self.pool.active_slot() else {
                return;
            };
            if !slot.is_connected {
                return;
            }
            let slot_id = slot.id;
            let conn_gen = self.coordinator.borrow().active_generation(Some(&slot_id));
            let zh = self.is_zh();
            let root_raw = self.root_hwnd.0 as isize;
            let net_tx = self.net_tx.clone();

            for path in paths {
                let (safe_name, size_bytes) =
                    match ViewerFileTransferState::validate_outbound_file(&path, zh) {
                        Ok(v) => v,
                        Err(err) => {
                            self.slot_file_states
                                .borrow_mut()
                                .entry(slot_id.clone())
                                .or_default()
                                .set_error_banner(err);
                            self.layout_children();
                            self.repaint_toolbar();
                            continue;
                        }
                    };
                let transfer_id = self
                    .slot_file_states
                    .borrow_mut()
                    .entry(slot_id.clone())
                    .or_default()
                    .allocate_transfer_id();
                let slot_bg = slot_id.clone();
                let tx_bg = net_tx.clone();
                self.rt_handle.spawn_blocking(move || {
                    use sha2::{Digest, Sha256};
                    use std::io::Read;

                    let hash_res: std::io::Result<String> = (|| {
                        let mut file = std::fs::File::open(&path)?;
                        let mut hasher = Sha256::new();
                        let mut buf = vec![0u8; 256 * 1024];
                        loop {
                            let n = file.read(&mut buf)?;
                            if n == 0 {
                                break;
                            }
                            hasher.update(&buf[..n]);
                        }
                        let digest = hasher.finalize();
                        Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
                    })();

                    match hash_res {
                        Ok(sha256_hex) => {
                            let _ = tx_bg.send(NetUiMsg::OutboundOfferReady {
                                slot_id: slot_bg,
                                conn_gen,
                                transfer_id,
                                path,
                                filename: safe_name,
                                size_bytes,
                                sha256_hex,
                            });
                        }
                        Err(err) => {
                            let message = if zh {
                                format!("读取文件失败：{err}")
                            } else {
                                format!("Failed to read file: {err}")
                            };
                            let _ = tx_bg.send(NetUiMsg::OutboundOfferError {
                                slot_id: slot_bg,
                                conn_gen,
                                message,
                            });
                        }
                    }
                    let target = HWND(root_raw as *mut core::ffi::c_void);
                    unsafe {
                        let _ =
                            PostMessageW(Some(target), WM_VIEWER_NET_EVENT, WPARAM(0), LPARAM(0));
                    }
                });
            }
        }

        fn reveal_file_in_explorer(path: &std::path::Path) {
            let arg = format!("/select,\"{}\"", path.display());
            let arg_h = HSTRING::from(arg.as_str());
            unsafe {
                let _ = ShellExecuteW(
                    None,
                    w!("open"),
                    w!("explorer.exe"),
                    PCWSTR(arg_h.as_ptr()),
                    None,
                    SW_SHOWNORMAL,
                );
            }
        }

        fn canvas_dest_rect(&self) -> VideoDestRect {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.canvas_hwnd, &mut rc);
            }
            let (vw, vh) = self
                .pool
                .active_slot()
                .map(|s| s.remote_video_size)
                .unwrap_or((0, 0));
            VideoDestRect::aspect_fit(rc.right - rc.left, rc.bottom - rc.top, vw, vh)
        }

        fn flush_pending_pointer(&self) {
            if let Some((x, y)) = self.coalescer.borrow_mut().flush(Instant::now())
                && let Some(h) = self.active_handle()
            {
                h.send_fast_input(FastInputPacket {
                    op: FastInputOp::PointerMove as u8,
                    flags: 0,
                    aux: 0,
                    f0: x,
                    f1: y,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                });
            }
            self.disarm_pointer_flush_timer();
        }
    }

    fn draw_pill(hdc: HDC, rc: RECT, fill: COLORREF, border: COLORREF, radius: i32) {
        let brush = unsafe { CreateSolidBrush(fill) };
        let pen = unsafe { CreatePen(PS_SOLID, 1, border) };
        unsafe {
            let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_b);
            SelectObject(hdc, old_p);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    fn measure_text_width(hdc: HDC, text: &str) -> i32 {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return 0;
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = DrawTextW(hdc, &mut wide, &mut rc, DT_CALCRECT | DT_SINGLELINE);
        }
        (rc.right - rc.left).max(0)
    }

    fn draw_text_aligned(
        hdc: HDC,
        text: &str,
        mut rc: RECT,
        color: COLORREF,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            SetTextColor(hdc, color);
            let _ = DrawTextW(hdc, &mut wide, &mut rc, flags);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_viewer_gui_thread(
        rt_handle: tokio::runtime::Handle,
        saved_store: Arc<SavedHostsStore>,
        custom_relay_url: Arc<std::sync::RwLock<String>>,
        is_zh: Arc<AtomicBool>,
        on_request_add_host: Arc<dyn Fn() + Send + Sync>,
        on_slots_changed: Arc<dyn Fn(Vec<ViewerActiveSlotSummary>) + Send + Sync>,
        cmd_rx: Receiver<ViewerControlMsg>,
        ready_tx: SyncSender<isize>,
        cancelled: Arc<AtomicBool>,
    ) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
            Ok(h) => h.into(),
            Err(_) => {
                let _ = ready_tx.send(0);
                unsafe { CoUninitialize() };
                return;
            }
        };

        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let root_cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(root_wnd_proc),
            hInstance: hinstance,
            hCursor: arrow,
            lpszClassName: w!("VelaDesktopViewerRoot"),
            ..Default::default()
        };
        let canvas_cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(canvas_wnd_proc),
            hInstance: hinstance,
            hCursor: arrow,
            lpszClassName: w!("VelaDesktopViewerCanvas"),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&root_cls);
            let _ = RegisterClassExW(&canvas_cls);
        }

        let root_hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("VelaDesktopViewerRoot"),
                w!("Vela · 其他电脑"),
                WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0),
                120,
                80,
                1280,
                780,
                None,
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(_) => {
                let _ = ready_tx.send(0);
                unsafe { CoUninitialize() };
                return;
            }
        };

        let dark_val: i32 = 1;
        unsafe {
            let _ = DwmSetWindowAttribute(
                root_hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_val).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }

        let canvas_hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("VelaDesktopViewerCanvas"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0),
                0,
                TOOLBAR_BASE_H,
                1280,
                738,
                Some(root_hwnd),
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(_) => {
                unsafe {
                    let _ = DestroyWindow(root_hwnd);
                    CoUninitialize();
                }
                let _ = ready_tx.send(0);
                return;
            }
        };

        let (net_tx, net_rx) = std::sync::mpsc::channel::<NetUiMsg>();
        let stats_slot = Arc::new(Mutex::new(None));
        let cursor_queue = Arc::new(Mutex::new(Vec::new()));
        let active_kf_slot: Arc<Mutex<Option<ViewerSlotHandle>>> = Arc::new(Mutex::new(None));
        let active_conn_gen = Arc::new(AtomicU64::new(0));
        let kf_ref = Arc::clone(&active_kf_slot);
        let media = MediaWorkerHandle::spawn(
            canvas_hwnd,
            root_hwnd,
            Arc::clone(&stats_slot),
            Arc::clone(&active_conn_gen),
            Arc::new(move || {
                if let Ok(g) = kf_ref.lock()
                    && let Some(ref h) = *g
                {
                    h.send_control(ControlMessage::RequestKeyframe);
                }
            }),
        );

        let state = Rc::new(ViewerState {
            root_hwnd,
            canvas_hwnd,
            rt_handle,
            saved_store,
            custom_relay_url,
            is_zh,
            on_request_add_host,
            on_slots_changed,
            cmd_rx,
            net_rx,
            net_tx,
            stats_slot,
            cursor_queue,
            pool: Arc::new(ViewerSessionPool::new()),
            slots: RefCell::new(HashMap::new()),
            coordinator: RefCell::new(ViewerSessionCoordinator::new()),
            active_conn_gen,
            slot_lock_states: RefCell::new(HashMap::new()),
            slot_file_states: RefCell::new(HashMap::new()),
            pending_handoff_deadlines: RefCell::new(HashMap::new()),
            active_kf_slot,
            media: RefCell::new(Some(media)),
            audio: Arc::new(ViewerAudioPlayer::new()),
            cursor_cache: RefCell::new(RemoteCursorCache::new()),
            coalescer: RefCell::new(PointerCoalescer::new(Duration::from_millis(8))),
            pointer_timer: RefCell::new(OnDemandPointerTimer::default()),
            scroll_tracker: RefCell::new(ScrollPhaseTracker::default()),
            raw_mouse: RefCell::new(RawMouseCaptureController::default()),
            raw_cursor_hidden_locally: Cell::new(false),
            held_input: RefCell::new(HeldRemoteInputState::new()),
            releasing_capture_internally: Cell::new(false),
            clipboard_sync_enabled: RefCell::new(true),
            clipboard_dedup: RefCell::new(ClipboardDedupRing::new(16)),
            saved_window_style: RefCell::new(0),
            saved_window_ex_style: RefCell::new(0),
            saved_window_rect: RefCell::new(RECT::default()),
            hit_boxes: RefCell::new(Vec::new()),
            hovered_toolbar_hint: RefCell::new(None),
            overflow_toolbar_controls: RefCell::new(Vec::new()),
            has_overflow_toolbar_tabs: Cell::new(false),
            add_host_toolbar_overflowed: Cell::new(false),
            last_disconnected_host: RefCell::new(None),
        });

        let raw_ptr = Rc::as_ptr(&state) as isize;
        unsafe {
            SetWindowLongPtrW(root_hwnd, GWLP_USERDATA, raw_ptr);
            SetWindowLongPtrW(canvas_hwnd, GWLP_USERDATA, raw_ptr);
            DragAcceptFiles(root_hwnd, true);
            DragAcceptFiles(canvas_hwnd, true);
            let _ = clipboard::register_clipboard_listener(root_hwnd);
        }
        state.layout_children();
        let handoff_accepted = ready_tx.send(root_hwnd.0 as isize).is_ok();

        if handoff_accepted && !cancelled.load(Ordering::SeqCst) {
            let mut msg = MSG::default();
            while !cancelled.load(Ordering::SeqCst)
                && unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() }
            {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if cancelled.load(Ordering::SeqCst) {
                    break;
                }
            }
        }

        state.disconnect_all();
        state.release_raw_mouse_capture(true);
        state.disarm_pointer_flush_timer();
        state.clear_scroll_phase_timer();
        if let Some(mut m) = state.media.borrow_mut().take() {
            m.shutdown();
        }
        unsafe {
            clipboard::unregister_clipboard_listener(root_hwnd);
            let _ = KillTimer(Some(root_hwnd), TIMER_POINTER_FLUSH);
            let _ = KillTimer(Some(root_hwnd), TIMER_SCROLL_END);
            let _ = KillTimer(Some(root_hwnd), TIMER_HANDOFF_RECONNECT);
            SetWindowLongPtrW(canvas_hwnd, GWLP_USERDATA, 0);
            SetWindowLongPtrW(root_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(root_hwnd);
            CoUninitialize();
        }
    }

    unsafe extern "system" fn root_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ViewerState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let state = unsafe { &*ptr };
        match msg {
            WM_VIEWER_CMD => {
                while let Ok(cmd) = state.cmd_rx.try_recv() {
                    match cmd {
                        ViewerControlMsg::ConnectHost(h) => state.connect_host(*h),
                        ViewerControlMsg::SwitchSlot(id) => state.switch_slot(&id),
                        ViewerControlMsg::CancelConnectingSlot(id) => {
                            state.cancel_connecting_slot(&id);
                        }
                        ViewerControlMsg::ReconnectSlot(id) => state.reconnect_slot(&id),
                        ViewerControlMsg::DisconnectSlot(id) => state.disconnect_slot(&id),
                        ViewerControlMsg::DisconnectAll => state.disconnect_all(),
                        ViewerControlMsg::BringToFront => state.bring_to_front(),
                        ViewerControlMsg::Shutdown => {
                            state.disconnect_all();
                            unsafe { PostQuitMessage(0) };
                            return LRESULT(0);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_VIEWER_NET_EVENT => {
                state.handle_net_events();
                LRESULT(0)
            }
            WM_VIEWER_MEDIA_STATS => {
                let stats = state.stats_slot.lock().ok().and_then(|mut g| g.take());
                let expected_gen = state.active_conn_gen.load(Ordering::Acquire);
                if let Some(st) = stats
                    && st.conn_gen == expected_gen
                    && let Some(active_id) = state.pool.active_slot_id()
                {
                    let was_first = state
                        .pool
                        .slot(&active_id)
                        .is_some_and(|s| !s.has_received_first_frame);
                    state.pool.mark_slot_media_stats(
                        &active_id,
                        st.fps,
                        st.width,
                        st.height,
                        st.codec_label,
                        st.hw_accel,
                    );
                    if was_first {
                        state.sync_canvas_visibility();
                        state.restore_focus_for_active_tab();
                    }
                    state.repaint_toolbar();
                    state.notify_slots_changed();
                }
                LRESULT(0)
            }
            WM_VIEWER_CURSOR_READY => {
                let batch: Vec<PendingCursorMsg> = state
                    .cursor_queue
                    .lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                let active_id = state.pool.active_slot_id();
                let viewer_dpi = state.dpi();
                let remote_scale = state.active_remote_scale();
                let expected_gen = state.active_conn_gen.load(Ordering::Acquire);
                let mut updated = false;
                let mut last_cursor_visible = None;
                for item in batch {
                    if active_id.as_deref() != Some(item.slot_id.as_str())
                        || item.conn_gen != expected_gen
                    {
                        continue;
                    }
                    last_cursor_visible = Some(item.header.visible);
                    let _ = state.cursor_cache.borrow_mut().apply(
                        item.header.shape_hash,
                        item.header.visible,
                        item.header.hot_x,
                        item.header.hot_y,
                        &item.png,
                        viewer_dpi,
                        remote_scale,
                    );
                    updated = true;
                }
                if let Some(visible) = last_cursor_visible {
                    let can_capture = state.can_capture_raw_mouse();
                    let tr = state
                        .raw_mouse
                        .borrow_mut()
                        .on_remote_cursor_visibility(visible, can_capture);
                    state.apply_raw_mouse_transition(tr);
                }
                if updated && !state.raw_mouse.borrow().is_active() {
                    let cur = state.cursor_cache.borrow().current_cursor();
                    unsafe {
                        SetCursor(cur);
                    }
                }
                LRESULT(0)
            }
            WM_CLIPBOARDUPDATE => {
                if *state.clipboard_sync_enabled.borrow()
                    && let Some(h) = state.active_handle()
                    && let Some(text) = clipboard::read_clipboard_text_if_safe()
                    && state
                        .clipboard_dedup
                        .borrow_mut()
                        .check_and_record(text.as_bytes())
                {
                    h.send_control(ControlMessage::ClipboardPush { text });
                }
                LRESULT(0)
            }
            WM_SIZE | WM_DPICHANGED => {
                if msg == WM_DPICHANGED {
                    let wparam_dpi = (wparam.0 & 0xFFFF) as u32;
                    let new_dpi = if wparam_dpi >= 96 {
                        wparam_dpi
                    } else {
                        state.dpi()
                    };
                    state.reapply_active_cursor_for_dpi(new_dpi);
                }
                state.layout_children();
                if state.raw_mouse.borrow().is_active() {
                    state.update_raw_mouse_clip_rect();
                }
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_RESIZE_DEBOUNCE, 420, None);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_POINTER_FLUSH => {
                        let flushed = if let Some((x, y)) =
                            state.coalescer.borrow_mut().flush_if_due(Instant::now())
                        {
                            if let Some(h) = state.active_handle() {
                                h.send_fast_input(FastInputPacket {
                                    op: FastInputOp::PointerMove as u8,
                                    flags: 0,
                                    aux: 0,
                                    f0: x,
                                    f1: y,
                                    f2: 0.0,
                                    f3: 0.0,
                                    f4: 0.0,
                                });
                            }
                            true
                        } else {
                            false
                        };
                        let action = state.pointer_timer.borrow_mut().on_timer_tick(flushed);
                        state.apply_pointer_timer_action(action);
                    }
                    TIMER_SCROLL_END => {
                        let active_id = state.pool.active_slot_id();
                        state.flush_scroll_end_to_slot(active_id.as_deref());
                    }
                    TIMER_HUD_AUTOHIDE => {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_HUD_AUTOHIDE) };
                        if state.is_fullscreen() {
                            state.coordinator.borrow_mut().set_hud_visible(false);
                            state.layout_children();
                        }
                    }
                    TIMER_RESIZE_DEBOUNCE => {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_RESIZE_DEBOUNCE) };
                        if let Some(slot) = state.pool.active_slot()
                            && slot.display_mode.adapts_to_window_resize()
                        {
                            state.apply_display_target_to_remote(false);
                        }
                    }
                    TIMER_FOCUS_NOTICE_CLEAR => {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_FOCUS_NOTICE_CLEAR) };
                        if let Some(id) = state.pool.active_slot_id() {
                            state.pool.update_slot(&id, |s| s.focus_notice_text = None);
                            state.repaint_toolbar();
                        }
                    }
                    TIMER_HANDOFF_RECONNECT => {
                        state.process_due_handoff_reconnects();
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                state.handle_toolbar_click(x, y);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                state.handle_fullscreen_top_hover(y);
                state.update_toolbar_hover_hint(x, y);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                if !state.active_unlock_bar_has_focus() {
                    let active = state.pool.active_slot();
                    if should_show_viewer_canvas(active.as_ref()) {
                        unsafe {
                            let _ = SetFocus(Some(state.canvas_hwnd));
                        }
                    }
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                let gaining = HWND(wparam.0 as *mut core::ffi::c_void);
                if gaining != state.canvas_hwnd {
                    state.release_raw_mouse_capture(false);
                    state.release_held_input_to_active_slot(true);
                }
                LRESULT(0)
            }
            WM_ACTIVATEAPP => {
                if wparam.0 == 0 {
                    state.release_raw_mouse_capture(false);
                    state.release_held_input_to_active_slot(true);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk_code = (wparam.0 & 0xFFFF) as u16;
                let is_repeat = ((lparam.0 >> 30) & 1) != 0;
                if state.try_handle_shortcut_keydown(vk_code, is_repeat) {
                    return LRESULT(0);
                }
                if state.handle_unlock_bar_keydown(vk_code) {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam.0 as u32)
                    && state.handle_unlock_bar_char(ch)
                {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_DROPFILES => {
                state.handle_drop_files(HDROP(wparam.0 as *mut core::ffi::c_void));
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                state.paint_toolbar(hdc, rc);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                state.release_raw_mouse_capture(true);
                state.disconnect_all();
                LRESULT(0)
            }
            WM_DESTROY => {
                state.release_raw_mouse_capture(true);
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe extern "system" fn canvas_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ViewerState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let state = unsafe { &*ptr };
        match msg {
            WM_DROPFILES => {
                state.handle_drop_files(HDROP(wparam.0 as *mut core::ffi::c_void));
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == 1 {
                    if state.raw_mouse.borrow().is_active() {
                        unsafe {
                            SetCursor(None);
                        }
                        return LRESULT(1);
                    }
                    let cur: Option<HCURSOR> = state.cursor_cache.borrow().current_cursor();
                    unsafe {
                        SetCursor(cur);
                    }
                    return LRESULT(1);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_INPUT => {
                if state.raw_mouse.borrow().is_active() {
                    let mut raw = RAWINPUT::default();
                    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
                    let written = unsafe {
                        GetRawInputData(
                            HRAWINPUT(lparam.0 as *mut core::ffi::c_void),
                            RID_INPUT,
                            Some(&mut raw as *mut RAWINPUT as *mut core::ffi::c_void),
                            &mut size,
                            std::mem::size_of::<RAWINPUTHEADER>() as u32,
                        )
                    };
                    if written != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE.0 {
                        let mouse = unsafe { raw.data.mouse };
                        if (mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0) == 0
                            && let Some(pkt) = state
                                .raw_mouse
                                .borrow_mut()
                                .on_relative_delta(mouse.lLastX, mouse.lLastY)
                            && let Some(h) = state.active_handle()
                        {
                            h.send_fast_input(pkt);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_MOUSEMOVE => {
                if state.hovered_toolbar_hint.borrow().is_some() {
                    state.clear_toolbar_hover_hint();
                }
                if state.raw_mouse.borrow().is_active() {
                    return LRESULT(0);
                }
                let px = (lparam.0 & 0xFFFF) as i16 as i32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if state.is_fullscreen() {
                    state.handle_fullscreen_top_hover(py);
                }
                let dest = state.canvas_dest_rect();
                let (nx, ny) = dest.normalize_point(px, py);
                state
                    .held_input
                    .borrow_mut()
                    .on_pointer_move(nx as f32, ny as f32);
                let pushed =
                    state
                        .coalescer
                        .borrow_mut()
                        .push(nx as f32, ny as f32, Instant::now());
                let action = state
                    .pointer_timer
                    .borrow_mut()
                    .on_push_result(pushed.is_some());
                state.apply_pointer_timer_action(action);
                if let Some((fx, fy)) = pushed
                    && let Some(h) = state.active_handle()
                {
                    h.send_fast_input(FastInputPacket {
                        op: FastInputOp::PointerMove as u8,
                        flags: 0,
                        aux: 0,
                        f0: fx,
                        f1: fy,
                        f2: 0.0,
                        f3: 0.0,
                        f4: 0.0,
                    });
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP => {
                let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton::Right,
                    _ => MouseButton::Middle,
                };
                state.flush_pending_pointer();
                if down {
                    let active_id = state.pool.active_slot_id();
                    state.flush_scroll_end_to_slot(active_id.as_deref());
                }
                let px = (lparam.0 & 0xFFFF) as i16 as i32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let (x_norm, y_norm) = state.canvas_dest_rect().normalize_point(px, py);
                if down {
                    if state.active_unlock_bar_has_focus() {
                        if let Some(id) = state.pool.active_slot_id()
                            && let Some(st) = state.slot_lock_states.borrow_mut().get_mut(&id)
                        {
                            st.focused_field = UnlockBarFocusField::None;
                        }
                        state.repaint_toolbar();
                    }
                    state.held_input.borrow_mut().on_button_down(
                        button,
                        x_norm as f32,
                        y_norm as f32,
                    );
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                        let _ = SetCapture(hwnd);
                    }
                } else {
                    let should_release_capture = state.held_input.borrow_mut().on_button_up(
                        button,
                        x_norm as f32,
                        y_norm as f32,
                    );
                    if should_release_capture {
                        state.release_capture_safe();
                    }
                }
                if let Some(h) = state.active_handle() {
                    let use_current_pos = state.raw_mouse.borrow().is_active();
                    h.send_control(ControlMessage::Input(InputEvent::PointerButton {
                        x_norm: x_norm as f32,
                        y_norm: y_norm as f32,
                        button,
                        down,
                        use_current_pos,
                    }));
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                state.flush_pending_pointer();
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let horizontal = msg == WM_MOUSEHWHEEL;
                let (dx, dy) = normalize_wheel_delta(delta, horizontal);
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let (nx, ny) = state.canvas_dest_rect().normalize_point(pt.x, pt.y);
                let pkt = state.scroll_tracker.borrow_mut().on_wheel(
                    nx as f32,
                    ny as f32,
                    dx,
                    dy,
                    Instant::now(),
                );
                unsafe {
                    let _ = SetTimer(
                        Some(state.root_hwnd),
                        TIMER_SCROLL_END,
                        SCROLL_IDLE_END_MS,
                        None,
                    );
                }
                if let Some(h) = state.active_handle() {
                    h.send_fast_input(pkt);
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk_code = (wparam.0 & 0xFFFF) as u16;
                let is_extended = ((lparam.0 >> 24) & 1) != 0;
                let is_repeat = ((lparam.0 >> 30) & 1) != 0;
                let (shift, ctrl, alt, win) = current_modifiers();

                if down && state.try_handle_shortcut_keydown(vk_code, is_repeat) {
                    return LRESULT(0);
                }

                if let Some(mac_code) = vk_to_mac_keycode(vk_code, is_extended) {
                    let mods = build_vela_modifiers(shift, ctrl, alt, win);
                    if down {
                        state.held_input.borrow_mut().on_key_down(mac_code);
                    } else {
                        state.held_input.borrow_mut().on_key_up(mac_code);
                    }
                    if let Some(h) = state.active_handle() {
                        h.send_control(ControlMessage::Input(InputEvent::Key {
                            mac_keycode: mac_code,
                            modifiers: mods,
                            down,
                        }));
                    }
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                let can_capture = state.can_capture_raw_mouse();
                let tr = state.raw_mouse.borrow_mut().on_focus_gained(can_capture);
                state.apply_raw_mouse_transition(tr);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                state.release_raw_mouse_capture(false);
                state.release_held_input_to_active_slot(true);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if !state.releasing_capture_internally.get() {
                    state.release_raw_mouse_capture(false);
                    state.release_held_input_to_active_slot(false);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    #[cfg(test)]
    mod gdi_tests {
        use super::super::{
            PRODUCTION_TOOLBAR_PILL_LABELS, layout_right_toolbar_pills, scale_px,
            toolbar_pill_text_inset_x, toolbar_pill_width,
        };
        use super::{create_toolbar_font, measure_text_width};
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, DeleteObject, HDC, HFONT, HGDIOBJ, SelectObject,
        };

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

        struct FontGuard(HFONT);
        impl Drop for FontGuard {
            fn drop(&mut self) {
                if !self.0.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(self.0.0));
                    }
                }
            }
        }

        struct SelectObjectGuard {
            dc: HDC,
            old: HGDIOBJ,
        }
        impl Drop for SelectObjectGuard {
            fn drop(&mut self) {
                if !self.dc.is_invalid() && !self.old.is_invalid() {
                    unsafe {
                        let _ = SelectObject(self.dc, self.old);
                    }
                }
            }
        }

        #[test]
        fn gdi_toolbar_cjk_and_english_pills_fit_without_truncation_across_dpis() {
            let dpis = [96u32, 144, 192];
            let mut widths_by_dpi = Vec::with_capacity(dpis.len());

            for dpi in dpis {
                let mem_dc = unsafe { CreateCompatibleDC(None) };
                assert!(
                    !mem_dc.is_invalid(),
                    "CreateCompatibleDC(None) failed at {dpi} DPI"
                );
                let _dc_guard = MemDcGuard(mem_dc);

                let font = create_toolbar_font(dpi);
                assert!(
                    !font.is_invalid(),
                    "create_toolbar_font({dpi}) returned invalid HFONT"
                );
                let _font_guard = FontGuard(font);

                let old_font = unsafe { SelectObject(mem_dc, HGDIOBJ(font.0)) };
                let _sel_guard = SelectObjectGuard {
                    dc: mem_dc,
                    old: old_font,
                };

                assert_eq!(
                    measure_text_width(mem_dc, ""),
                    0,
                    "empty string must measure 0px at {dpi} DPI"
                );

                let inset_x = toolbar_pill_text_inset_x(dpi);
                let min_padding = scale_px(22, dpi);
                let mut entries = Vec::with_capacity(PRODUCTION_TOOLBAR_PILL_LABELS.len());

                for &label in PRODUCTION_TOOLBAR_PILL_LABELS {
                    let text_w = measure_text_width(mem_dc, label);
                    assert!(
                        text_w > 0,
                        "GDI DrawTextW(DT_CALCRECT) returned non-positive width ({text_w}) for '{label}' at {dpi} DPI"
                    );
                    let pill_w = toolbar_pill_width(text_w, dpi);
                    assert!(
                        pill_w >= text_w + min_padding,
                        "pill width ({pill_w}px) hit upper clamp or lacks padding ({min_padding}px) for '{label}' (text_w={text_w}px) at {dpi} DPI"
                    );
                    let inner_text_w = pill_w - 2 * inset_x;
                    assert!(
                        inner_text_w > text_w,
                        "inner text box ({inner_text_w}px) must strictly exceed measured glyph width ({text_w}px) for '{label}' at {dpi} DPI"
                    );
                    entries.push((label, text_w, pill_w));
                }

                // Verify a complete right-side Chinese toolbar row lays out with zero overlap.
                let live_zh_row = [
                    "断开",
                    "退出全屏 F11",
                    "剪贴板",
                    "声音开",
                    "自动 120Hz",
                    "匹配本机",
                    "虚拟副屏",
                ];
                let measured_row: Vec<i32> = live_zh_row
                    .iter()
                    .map(|label| measure_text_width(mem_dc, label))
                    .collect();
                let client_right = scale_px(1280, dpi);
                let spans = layout_right_toolbar_pills(client_right, dpi, &measured_row);
                let gap = scale_px(6, dpi);
                let pad = scale_px(8, dpi);
                assert_eq!(spans.len(), live_zh_row.len());
                assert_eq!(spans[0].1, client_right - pad);
                for (idx, &(left, right)) in spans.iter().enumerate() {
                    assert!(
                        left > 0 && right > left,
                        "pill '{}' out of bounds ({left}..{right}) at {dpi} DPI",
                        live_zh_row[idx]
                    );
                    if idx > 0 {
                        let prev_left = spans[idx - 1].0;
                        assert_eq!(
                            right + gap,
                            prev_left,
                            "adjacent pills overlapped or lost gap at index {idx} ({dpi} DPI)"
                        );
                    }
                }

                widths_by_dpi.push((dpi, entries));
            }

            // Confirm DPI scaling is strictly monotonic between 100% (96 DPI) and 200% (192 DPI).
            let (_, entries_96) = &widths_by_dpi[0];
            let (_, entries_192) = &widths_by_dpi[2];
            for ((label, tw_96, pw_96), (_, tw_192, pw_192)) in
                entries_96.iter().zip(entries_192.iter())
            {
                assert!(
                    tw_192 > tw_96,
                    "measured GDI width for '{label}' must grow from 96 DPI ({tw_96}px) to 192 DPI ({tw_192}px)"
                );
                assert!(
                    pw_192 > pw_96,
                    "pill width for '{label}' must grow from 96 DPI ({pw_96}px) to 192 DPI ({pw_192}px)"
                );
            }
        }
    }
}

#[cfg(test)]
mod cross_platform_tests {
    use super::*;
    use crate::keymap::vk;
    use crate::viewer::client_conn::{ClientSlotEvent, DisconnectKind, ViewerSlotHandle};
    use crate::viewer::display_planner::ViewerDisplayMode;
    use tokio::sync::mpsc::UnboundedReceiver;
    use vela_transport::{VelaServer, VelaSession};

    fn sample_host(id: &str, name: &str) -> SavedHost {
        SavedHost {
            id: id.into(),
            name: name.into(),
            host_os: "windows".into(),
            lan_ip: "192.168.1.50".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: 47890,
            fingerprint: String::new(),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        }
    }

    #[test]
    fn connecting_tab_cancellation_bumps_generation_and_resets_slot_cleanly() {
        let pool = ViewerSessionPool::new();
        let mut coord = ViewerSessionCoordinator::new();

        let open = pool.open_slot(sample_host("slot-a", "Workstation"));
        let gen1 = coord.allocate_generation(&open.slot_id);
        assert!(gen1 > 0);
        assert_eq!(coord.active_generation(Some("slot-a")), gen1);
        assert!(coord.accepts_event("slot-a", gen1));
        assert!(pool.slot("slot-a").unwrap().is_connecting);

        // Immediately cancel the connecting tab.
        let was_active = coord
            .cancel_connecting_slot(&pool, "slot-a")
            .expect("connecting slot should cancel");
        assert!(was_active);

        // Slot resets cleanly to cancelled/disconnected without removing the tab,
        // and stale events carrying the cancelled generation are strictly rejected.
        let slot = pool.slot("slot-a").expect("slot remains in tab bar");
        assert!(!slot.is_connecting);
        assert!(!slot.is_connected);
        assert!(slot.is_disconnected);
        assert_eq!(slot.disconnect_kind, Some(DisconnectKind::UserRequested));
        assert_eq!(coord.active_generation(Some("slot-a")), 0);
        assert!(!coord.accepts_event("slot-a", gen1));

        // Cancelling an already-cancelled slot is a clean no-op.
        assert!(coord.cancel_connecting_slot(&pool, "slot-a").is_none());
    }

    #[test]
    fn in_place_retry_preserves_tab_order_gates_generations_and_restores_focus() {
        let pool = ViewerSessionPool::new();
        let mut coord = ViewerSessionCoordinator::new();

        let o1 = pool.open_slot(sample_host("slot-1", "Host-1"));
        let gen1 = coord.allocate_generation(&o1.slot_id);
        let o2 = pool.open_slot(sample_host("slot-2", "Host-2"));
        let gen2 = coord.allocate_generation(&o2.slot_id);
        assert_eq!(pool.slot_order(), vec!["slot-1", "slot-2"]);
        assert_eq!(pool.active_slot_id().as_deref(), Some("slot-2"));

        // Mark slot-1 failed while user is viewing slot-2.
        pool.mark_slot_disconnected("slot-1", DisconnectKind::NetworkLost, "timeout".into());
        assert!(pool.slot("slot-1").unwrap().is_disconnected);

        // Retry slot-1 in place: tab order stays ["slot-1", "slot-2"], focus returns to slot-1,
        // generation monotonically advances, and stale events from gen1 are strictly rejected.
        let plan = coord
            .begin_in_place_retry(&pool, "slot-1")
            .expect("retry plan");
        assert!(plan.is_active);
        assert!(plan.conn_gen > gen1);
        assert!(plan.conn_gen > gen2);
        assert_eq!(pool.slot_order(), vec!["slot-1", "slot-2"]);
        assert_eq!(pool.active_slot_id().as_deref(), Some("slot-1"));
        assert!(pool.slot("slot-1").unwrap().is_connecting);
        assert!(!pool.slot("slot-1").unwrap().is_disconnected);
        assert!(!coord.accepts_event("slot-1", gen1));
        assert!(coord.accepts_event("slot-1", plan.conn_gen));
        assert_eq!(coord.pending_focus_restore_slot(), Some("slot-1"));

        // When HelloAck completes for the new generation, focus restoration fires for slot-1
        // and clears the pending focus-restore marker.
        assert!(coord.take_focus_restore_for_slot("slot-1", pool.active_slot_id().as_deref()));
        assert_eq!(coord.pending_focus_restore_slot(), None);
        // Meanwhile slot-2's existing generation stays valid.
        assert!(coord.accepts_event("slot-2", gen2));
    }

    #[test]
    fn fullscreen_toggle_and_keyboard_exit_preserve_remote_escape() {
        let mut coord = ViewerSessionCoordinator::new();
        assert!(!coord.is_fullscreen());
        assert!(!coord.hud_visible());

        // Enter fullscreen via F11.
        assert_eq!(
            coord.dispatch_shortcut_keydown(vk::F11, false, false, false, false, false, 1),
            ShortcutDispatch::Execute(ViewerShortcut::ToggleFullScreen)
        );
        assert!(coord.set_fullscreen(true));
        assert!(coord.is_fullscreen());
        assert!(coord.hud_visible());
        // Redundant enable is a no-op.
        assert!(!coord.set_fullscreen(true));

        // Auto-repeat F11 or Ctrl+Alt+F must be consumed without bouncing fullscreen.
        assert_eq!(
            coord.dispatch_shortcut_keydown(vk::F11, false, false, false, false, true, 1),
            ShortcutDispatch::ConsumedNoOp
        );
        assert_eq!(
            coord.dispatch_shortcut_keydown(b'F' as u16, true, true, false, false, true, 1),
            ShortcutDispatch::ConsumedNoOp
        );
        assert!(coord.is_fullscreen());

        // Bare Esc MUST NEVER be eaten by Viewer fullscreen mode (must reach remote app).
        assert_eq!(
            coord.dispatch_shortcut_keydown(vk::ESCAPE, false, false, false, false, false, 1),
            ShortcutDispatch::NotHandled
        );

        // Reliable keyboard-only exit via Ctrl+Alt+F (even after HUD auto-hides).
        coord.set_hud_visible(false);
        assert!(!coord.hud_visible());
        assert_eq!(
            coord.dispatch_shortcut_keydown(b'F' as u16, true, true, false, false, false, 1),
            ShortcutDispatch::Execute(ViewerShortcut::ToggleFullScreen)
        );
        assert!(coord.set_fullscreen(false));
        assert!(!coord.is_fullscreen());
        assert!(!coord.hud_visible());
    }

    async fn open_unlock_slot(
        server: &VelaServer,
        host: SavedHost,
        pool: &ViewerSessionPool,
    ) -> (
        ViewerSlotHandle,
        VelaSession,
        UnboundedReceiver<ClientSlotEvent>,
    ) {
        use crate::viewer::client_conn::spawn_viewer_slot;
        use crate::viewer::display_planner::ViewerDisplayTarget;
        use vela_protocol::{Orientation, PROTOCOL_VERSION};

        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let handle = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "win".into(),
            host,
            ViewerDisplayTarget {
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
            },
            60,
            None,
            move |event| {
                let _ = tx.send(event);
            },
        );
        let sess = server.accept().await.unwrap();
        let ControlMessage::Hello {
            prefer_codec,
            pairing_token,
            ..
        } = sess.recv_control().await.unwrap()
        else {
            panic!("missing Hello")
        };
        if pool.slot("win").unwrap().is_handoff_reconnecting {
            assert!(pairing_token.is_none(), "pairing token was replayed");
        }
        sess.send_control(&ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            host_name: "WinStation".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
            active_codec: prefer_codec,
        })
        .await
        .unwrap();
        sess.send_control(&ControlMessage::HostCapabilities {
            host_os: "windows".into(),
            audio_supported: true,
            file_transfer_supported: true,
            p2p_endpoint_id: String::new(),
        })
        .await
        .unwrap();
        assert!(matches!(
            sess.recv_control().await.unwrap(),
            ControlMessage::ClientCapabilities { .. }
        ));
        assert!(matches!(
            sess.recv_control().await.unwrap(),
            ControlMessage::ProtocolExtensionCapabilities {
                supports_desktop_state_v2: true,
                ..
            }
        ));
        let Some(ClientSlotEvent::Connected {
            fingerprint,
            remote_label,
            ..
        }) = events.recv().await
        else {
            panic!("missing Connected")
        };
        assert!(fingerprint == server.fingerprint_hex());
        pool.mark_slot_connected("win", &remote_label, false)
            .unwrap();
        assert!(matches!(
            events.recv().await,
            Some(ClientSlotEvent::Control {
                msg: ControlMessage::HelloAck { .. },
                ..
            })
        ));
        let Some(ClientSlotEvent::Control {
            msg: ControlMessage::HostCapabilities { host_os, .. },
            ..
        }) = events.recv().await
        else {
            panic!("missing HostCapabilities")
        };
        assert_eq!(host_os, "windows");
        pool.update_slot("win", |slot| slot.host_os = host_os);
        (handle, sess, events)
    }

    async fn echo_ping(session: &VelaSession, ts_us: u64) {
        session
            .send_control(&ControlMessage::Pong {
                ts_us,
                rtt_us: 0,
                fps: 60,
                bitrate_kbps: 0,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn windows_unlock_silent_loss_before_response() {
        verify_silent_unlock_recovery(None).await;
    }

    #[tokio::test]
    async fn windows_unlock_silent_loss_after_acceptance() {
        verify_silent_unlock_recovery(Some(Duration::ZERO)).await;
    }

    #[tokio::test]
    async fn windows_unlock_silent_loss_after_healthy_probes() {
        // Remain connected longer than the recovery deadline before cutting the link.
        verify_silent_unlock_recovery(Some(Duration::from_millis(1150))).await;
    }

    async fn verify_silent_unlock_recovery(delay: Option<Duration>) {
        use tokio::net::UdpSocket;
        let local = "127.0.0.1:0".parse().unwrap();
        let server = VelaServer::bind_with_auth_policy(local, None, true).unwrap();
        let dest = server.local_addr().unwrap();
        let relay = UdpSocket::bind(local).await.unwrap();
        let mut host = sample_host("win", "WinStation");
        host.lan_ip = "127.0.0.1".into();
        host.port = relay.local_addr().unwrap().port();
        host.fingerprint = server.fingerprint_hex();
        host.pairing_token = server.pairing_token();
        let pool = ViewerSessionPool::new();
        pool.open_slot(host.clone());
        let mut coord = ViewerSessionCoordinator::new();
        let generation = coord.allocate_generation("win");
        let mut lock = ViewerLockUiState::default();

        // Keep both UDP endpoints open. Drop packets in both directions without sending
        // a close, handoff notice or ICMP error to the viewer.
        let cut = Arc::new(AtomicBool::new(false));
        let blocked = cut.clone();
        let proxy = tokio::spawn(async move {
            let mut buf = [0; 65536];
            let mut client = None;
            loop {
                let (len, src) = relay.recv_from(&mut buf).await.unwrap();
                if blocked.load(Ordering::Relaxed) {
                    continue;
                }
                let dst = if src == dest {
                    client.unwrap()
                } else {
                    client = Some(src);
                    dest
                };
                relay.send_to(&buf[..len], dst).await.unwrap();
            }
        });

        let (handle, old, mut events) = tokio::time::timeout(Duration::from_secs(5), async {
            let (handle, old, mut events) = open_unlock_slot(&server, host.clone(), &pool).await;
            host.pairing_token.clear();
            pool.reconcile_persisted_host("win", host);
            let host_os = pool.slot("win").unwrap().host_os;
            let state = if delay.is_some() {
                DesktopStateKind::PreLogon
            } else {
                DesktopStateKind::Locked
            };
            old.send_control(&ControlMessage::DesktopStateV2 {
                session_id: 1,
                desktop_epoch: 1,
                state,
                desktop_name: "Winlogon".into(),
                can_capture_secure_desktop: true,
                can_send_sas: true,
                input_frozen: false,
                suggested_username: "alice".into(),
            })
            .await
            .unwrap();
            let Some(ClientSlotEvent::Control { msg, .. }) = events.recv().await else {
                panic!("missing desktop state")
            };
            handle_viewer_lock_or_file_control(&host_os, &mut lock, &msg);
            assert_eq!(lock.desktop_state, state);
            assert!(lock.push_text("test"));
            assert!(lock.submit_unlock(&host_os, &handle));
            let request_id = loop {
                if let ControlMessage::UnlockSessionRequest { request_id, .. } =
                    old.recv_control().await.unwrap()
                {
                    break request_id;
                }
            };
            if let Some(delay) = delay {
                old.send_control(&ControlMessage::UnlockSessionResponse {
                    request_id,
                    accepted: true,
                    error_code: None,
                    message: String::new(),
                })
                .await
                .unwrap();
                let Some(ClientSlotEvent::Control { msg, .. }) = events.recv().await else {
                    panic!("missing unlock response")
                };
                handle_viewer_lock_or_file_control(&host_os, &mut lock, &msg);
                assert!(lock.unlock_in_flight_req_id.is_none());
                // If the old desktop stays reachable for a while, answer its probes normally.
                if !delay.is_zero() {
                    let until = tokio::time::sleep(delay);
                    tokio::pin!(until);
                    loop {
                        tokio::select! {
                            _ = &mut until => break,
                            msg = old.recv_control() => {
                                let ControlMessage::Ping { ts_us } = msg.unwrap() else {
                                    panic!("unexpected command after unlock")
                                };
                                echo_ping(&old, ts_us).await;
                            }
                        }
                    }
                }
            }

            (handle, old, events)
        })
        .await
        .expect("unlock on original authenticated connection");

        assert!(
            !handle.is_closed(),
            "viewer disconnected before the silent cut"
        );
        let start = Instant::now();
        cut.store(true, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(1), async {
            let (kind, reason) = loop {
                match events.recv().await.unwrap() {
                    ClientSlotEvent::Control {
                        msg: ControlMessage::Pong { .. },
                        ..
                    } => continue,
                    ClientSlotEvent::Disconnected { kind, reason, .. } => break (kind, reason),
                    _ => panic!("unexpected event during loss"),
                }
            };
            let detection = start.elapsed();
            assert!(handle.is_closed());
            assert_eq!(kind, DisconnectKind::NetworkLost);
            assert_eq!(reason, "unlock probe timeout");
            let schedule = coord
                .evaluate_handoff_disconnect(
                    &pool,
                    "win",
                    kind,
                    &reason,
                    lock.take_recent_windows_unlock(Instant::now()),
                    true,
                )
                .expect("a recent unlock must trigger recovery on silent loss");
            assert_eq!(schedule.delay_ms, 0);
            assert!(!coord.accepts_event("win", generation));
            let plan = coord.begin_scheduled_handoff_attempt(&pool, "win").unwrap();
            assert!(coord.accepts_event("win", plan.conn_gen));
            assert!(plan.host.pairing_token.is_empty());
            assert!(lock.build_submit_unlock_message("windows").is_none());
            cut.store(false, Ordering::Relaxed);
            let (handle, fresh, mut events) = open_unlock_slot(&server, plan.host, &pool).await;
            assert!(old.peer_auth_id().is_some() && old.peer_auth_id() == fresh.peer_auth_id());
            assert!(handle.send_control(ControlMessage::Ping { ts_us: 12345 }));
            loop {
                match fresh.recv_control().await.unwrap() {
                    ControlMessage::UnlockSessionRequest { .. } => panic!("replayed unlock"),
                    ControlMessage::Ping { ts_us: 12345 } => break,
                    _ => {}
                }
            }
            echo_ping(&fresh, 12345).await;
            assert!(matches!(
                events.recv().await,
                Some(ClientSlotEvent::Control {
                    msg: ControlMessage::Pong { ts_us: 12345, .. },
                    ..
                })
            ));
            let total = start.elapsed();
            eprintln!("unlock recovery delay={delay:?} detection={detection:?} total={total:?}");
            assert!(total < Duration::from_secs(1));
        })
        .await
        .expect("silent cut to authenticated Pong in under one second");
        proxy.abort();
    }

    #[tokio::test]
    async fn windows_unlock_handoff_recovers_after_quic_timeout() {
        use crate::viewer::client_conn::classify_disconnect_reason;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let mut host = sample_host("win", "WinStation");
        host.lan_ip = "127.0.0.1".into();
        host.port = server.local_addr().unwrap().port();
        host.fingerprint = server.fingerprint_hex();
        host.pairing_token = server.pairing_token();
        let pool = ViewerSessionPool::new();
        let mut coord = ViewerSessionCoordinator::new();
        pool.open_slot(host.clone());
        let conn_gen = coord.allocate_generation("win");
        let mut lock = ViewerLockUiState::default();
        tokio::time::timeout(Duration::from_secs(5), async {
            let (handle, sess, _events) = open_unlock_slot(&server, host, &pool).await;
            for (os, state) in [
                ("macos", DesktopStateKind::Locked),
                ("windows", DesktopStateKind::Locked),
                ("windows", DesktopStateKind::PreLogon),
            ] {
                lock.apply_desktop_state_v2(os, state, true, true, "alice");
                assert!(lock.push_text("test"));
                assert!(lock.submit_unlock(os, &handle));
                // The single-threaded runtime has not yet polled the writer.
                assert!(!lock.clone().take_recent_windows_unlock(Instant::now()));
                let request_id = loop {
                    if let ControlMessage::UnlockSessionRequest { request_id, .. } =
                        sess.recv_control().await.unwrap()
                    {
                        break request_id;
                    }
                };
                let now = Instant::now();
                assert_eq!(
                    lock.clone().take_recent_windows_unlock(now),
                    os == "windows"
                );
                assert!(
                    !lock
                        .clone()
                        .take_recent_windows_unlock(now + Duration::from_secs(31))
                );
                let mut rejected = lock.clone();
                rejected.apply_unlock_response(request_id, false, None, "", true);
                assert!(!rejected.take_recent_windows_unlock(now));
                lock.apply_unlock_response(request_id, true, None, "", true);
            }
            sess.close();
        })
        .await
        .expect("host must receive the unlock request");
        assert!(lock.password_input.is_empty());
        let reason = "control closed: QUIC read error: connection lost (timed out)";
        let schedule = coord
            .evaluate_handoff_disconnect(
                &pool,
                "win",
                classify_disconnect_reason(reason, false),
                reason,
                lock.take_recent_windows_unlock(Instant::now() + Duration::from_secs(20)),
                true,
            )
            .expect("timeout after Windows pre-logon unlock must retry");
        assert_eq!(schedule.delay_ms, 200);
        assert!(!coord.accepts_event("win", conn_gen));
        assert!(pool.slot("win").unwrap().is_handoff_reconnecting);
        assert!(!lock.take_recent_windows_unlock(Instant::now()));
        assert!(lock.build_submit_unlock_message("windows").is_none());
        let plan = coord.begin_scheduled_handoff_attempt(&pool, "win").unwrap();
        assert!(!coord.accepts_event("win", conn_gen));
        assert!(!coord.accepts_event("other-device", plan.conn_gen));
        assert!(coord.accepts_event("win", plan.conn_gen));
        assert!(
            coord
                .evaluate_handoff_disconnect(
                    &pool,
                    "win",
                    classify_disconnect_reason("certificate fingerprint mismatch", false),
                    "certificate fingerprint mismatch",
                    false,
                    true
                )
                .is_none()
        );
        assert!(
            coord
                .begin_scheduled_handoff_attempt(&pool, "win")
                .is_none()
        );
        server.close();
    }

    #[test]
    fn windows_unlock_probe_only_accelerates_the_first_valid_attempt() {
        let pool = ViewerSessionPool::new();
        let mut coord = ViewerSessionCoordinator::new();
        pool.open_slot(sample_host("win", "WinStation"));
        coord.allocate_generation("win");
        pool.mark_slot_connected("win", "127.0.0.1", false);
        let reason = "unlock probe timeout";
        let mut next = |recent| {
            coord
                .evaluate_handoff_disconnect(
                    &pool,
                    "win",
                    DisconnectKind::NetworkLost,
                    reason,
                    recent,
                    true,
                )
                .map(|s| s.delay_ms)
        };
        assert_eq!(next(false), None);
        assert_eq!(next(true), Some(0));
        for delay in [450, 900, 1800, 3500, 6000] {
            assert_eq!(next(false), Some(delay));
        }
        assert_eq!(next(false), None);
    }

    #[test]
    fn windows_unlock_does_not_override_intentional_close_or_auth_rejection() {
        use crate::viewer::client_conn::classify_disconnect_reason;
        for (reason, user_closed) in [
            ("connection closed", true),
            ("unlock probe timeout", true),
            ("remote host disconnected", false),
            ("error 401", false),
            ("cancelled", false),
            ("closed by peer: session handoff (code 503)", false),
            ("closed by peer: maintenance (code 503)", false),
            ("closed by peer: session handoff failed (code 0)", false),
            (
                "TLS error: peer closed connection (503: session handoff)",
                false,
            ),
        ] {
            let kind = classify_disconnect_reason(reason, user_closed);
            let pool = ViewerSessionPool::new();
            let mut coord = ViewerSessionCoordinator::new();
            pool.open_slot(sample_host("win", "WinStation"));
            coord.allocate_generation("win");
            pool.mark_slot_connected("win", "127.0.0.1", false);
            assert!(
                coord
                    .evaluate_handoff_disconnect(&pool, "win", kind, reason, true, true)
                    .is_none(),
                "{reason}"
            );
        }
    }

    #[test]
    fn windows_explicit_handoff_reconnects_without_an_unlock() {
        for (reason, should_retry) in [
            ("session handoff", true),
            ("server shutdown", true),
            ("closed by peer: session handoff (code 503)", false),
            (
                "QUIC read error: connection lost (closed by peer: session handoff failed (code 0))",
                false,
            ),
            ("closed by peer: unexpected server shutdown (code 0)", false),
        ] {
            let pool = ViewerSessionPool::new();
            let mut coord = ViewerSessionCoordinator::new();
            pool.open_slot(sample_host("win", "WinStation"));
            coord.allocate_generation("win");
            pool.mark_slot_connected("win", "127.0.0.1", false);
            assert_eq!(
                coord
                    .evaluate_handoff_disconnect(
                        &pool,
                        "win",
                        DisconnectKind::NetworkLost,
                        reason,
                        false,
                        true
                    )
                    .is_some(),
                should_retry,
                "{reason}"
            );
        }
    }

    #[test]
    fn session_handoff_auto_reconnect_preserves_fullscreen_and_last_frame_across_schedule() {
        let pool = ViewerSessionPool::new();
        let mut coord = ViewerSessionCoordinator::new();
        assert!(coord.set_fullscreen(true));

        let open = pool.open_slot(sample_host("win-handoff", "WinStation"));
        let gen1 = coord.allocate_generation(&open.slot_id);
        let _ = pool.mark_slot_connected("win-handoff", "192.168.1.50:47890", false);
        pool.mark_slot_media_stats("win-handoff", 120, 2560, 1440, "HEVC", true);
        assert!(should_show_viewer_canvas(pool.active_slot().as_ref()));

        // 1. Remote host exits for session switch (`"server shutdown (code 0)"`):
        //    schedules retry #1 at 200ms, keeps fullscreen=true, and preserves last rendered frame!
        let sched1 = coord
            .evaluate_handoff_disconnect(
                &pool,
                "win-handoff",
                DisconnectKind::NetworkLost,
                "closed by peer: server shutdown (code 0)",
                false,
                true,
            )
            .expect("server shutdown (code 0) must schedule handoff retry");
        assert_eq!(sched1.delay_ms, 200);
        assert_eq!(sched1.attempt_number, 1);
        assert_eq!(sched1.max_attempts, 6);
        assert!(coord.is_fullscreen());
        assert!(!coord.accepts_event("win-handoff", gen1));
        let slot_h1 = pool.slot("win-handoff").unwrap();
        assert!(slot_h1.is_handoff_reconnecting);
        assert!(slot_h1.has_received_first_frame);
        assert_eq!(slot_h1.status_text, "正在切换远程会话…");
        assert!(should_show_viewer_canvas(Some(&slot_h1)));

        // 2. Subsequent transient dial failures while Session 1 agent is still starting advance
        //    through `[450, 900, 1800, 3500, 6000]` ms while keeping last frame visible.
        let expected_delays = [450u64, 900, 1_800, 3_500, 6_000];
        let mut latest_gen = gen1;
        for (idx, &expected_ms) in expected_delays.iter().enumerate() {
            let plan = coord
                .begin_scheduled_handoff_attempt(&pool, "win-handoff")
                .expect("due handoff attempt plan");
            assert!(plan.conn_gen > latest_gen);
            latest_gen = plan.conn_gen;
            let sched = coord
                .evaluate_handoff_disconnect(
                    &pool,
                    "win-handoff",
                    DisconnectKind::NetworkLost,
                    "connect timeout while new session agent starting",
                    false,
                    true,
                )
                .expect("intermediate transient failure should advance handoff schedule");
            assert_eq!(sched.delay_ms, expected_ms);
            assert_eq!(sched.attempt_number, idx + 2);
            assert!(should_show_viewer_canvas(pool.active_slot().as_ref()));
        }

        // 3. Attempt #6 succeeds -> `has_received_first_frame` stays true (0 black flash) and
        //    handoff retry counter resets so a later normal network drop does NOT masquerade as handoff!
        let final_plan = coord
            .begin_scheduled_handoff_attempt(&pool, "win-handoff")
            .expect("6th attempt plan");
        assert!(coord.accepts_event("win-handoff", final_plan.conn_gen));
        coord.clear_handoff_retry("win-handoff");
        let _ = pool.mark_slot_connected("win-handoff", "192.168.1.50:47890", false);
        let recovered = pool.slot("win-handoff").unwrap();
        assert!(recovered.is_connected);
        assert!(!recovered.is_handoff_reconnecting);
        assert!(recovered.has_received_first_frame);
        assert!(should_show_viewer_canvas(Some(&recovered)));

        assert!(
            coord
                .evaluate_handoff_disconnect(
                    &pool,
                    "win-handoff",
                    DisconnectKind::NetworkLost,
                    "ordinary network idle timeout",
                    false,
                    true,
                )
                .is_none()
        );
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::viewer::display_planner::ViewerDisplayMode;
    use std::sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClientRect, IsWindowVisible, PostMessageW, SMTO_ABORTIFHUNG,
        SendMessageTimeoutW, WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL,
    };
    use windows::core::w;

    fn assert_gui_responsive(controller: &ViewerWindowController, label: &str) -> HWND {
        let raw_hwnd = controller
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .gui
            .viewer_hwnd;
        assert_ne!(raw_hwnd, 0, "{label}: viewer HWND should be created");
        let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        let mut res_out: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                1500,
                Some(&mut res_out),
            )
        };
        assert_ne!(
            ok.0, 0,
            "{label}: Viewer GUI thread hung / deadlocked (WM_NULL timed out)"
        );
        hwnd
    }

    fn shutdown_with_timeout(controller: ViewerWindowController, timeout: Duration) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            controller.shutdown();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(timeout).is_ok(),
            "ViewerWindowController::shutdown() timed out (GUI thread stuck)"
        );
    }

    #[test]
    fn viewer_gui_thread_first_connect_does_not_deadlock_on_loopback() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let server = Arc::new(
            rt.block_on(async {
                vela_transport::VelaServer::bind("127.0.0.1:0".parse().unwrap(), None)
            })
            .expect("bind loopback VelaServer"),
        );
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex();

        let srv = Arc::clone(&server);
        let srv_task = rt.spawn(async move {
            if let Some(sess) = srv.accept().await {
                if let Ok(vela_protocol::ControlMessage::Hello { prefer_codec, .. }) =
                    sess.recv_control().await
                {
                    let _ = sess
                        .send_control(&vela_protocol::ControlMessage::HelloAck {
                            protocol_version: vela_protocol::PROTOCOL_VERSION,
                            host_name: "LoopbackHost".to_string(),
                            display_width: 1920,
                            display_height: 1080,
                            scale: 1,
                            orientation: vela_protocol::Orientation::Landscape,
                            active_codec: prefer_codec,
                        })
                        .await;
                    tokio::time::sleep(Duration::from_millis(800)).await;
                }
                sess.close();
            }
        });

        let tmp_dir = std::env::temp_dir().join(format!(
            "vela-viewer-gui-deadlock-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let store = Arc::new(SavedHostsStore::open(tmp_dir.join("saved-hosts.json")));
        let latest_slots = Arc::new(Mutex::new(Vec::<ViewerActiveSlotSummary>::new()));
        let (connected_tx, connected_rx) = mpsc::channel::<ViewerActiveSlotSummary>();
        let slots_cb_ref = Arc::clone(&latest_slots);
        let connected_tx = Arc::new(Mutex::new(Some(connected_tx)));
        let connected_tx_cb = Arc::clone(&connected_tx);

        let controller = ViewerWindowController::new(
            rt.handle().clone(),
            Arc::clone(&store),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(|| {}),
            Arc::new(move |slots| {
                if let Ok(mut g) = slots_cb_ref.lock() {
                    *g = slots.clone();
                }
                if let Some(conn) = slots.iter().find(|s| s.is_connected && !s.is_connecting)
                    && let Ok(mut tx_opt) = connected_tx_cb.lock()
                    && let Some(tx) = tx_opt.take()
                {
                    let _ = tx.send(conn.clone());
                }
            }),
        );

        let host = SavedHost {
            id: "loopback-slot".to_string(),
            name: "LoopbackHost".to_string(),
            host_os: "windows".to_string(),
            lan_ip: "127.0.0.1".to_string(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".to_string()),
            last_connected_at: 0,
        };
        controller.connect_host(host);

        let connected = connected_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first connect deadlocked or timed out before reporting is_connected=true");
        assert!(connected.is_active);
        assert!(connected.is_connected);
        assert!(!connected.is_connecting);

        // Prove the Win32 GUI message loop is responsive immediately after NetUiMsg::Connected.
        let _ = assert_gui_responsive(&controller, "post-first-connect");

        shutdown_with_timeout(controller, Duration::from_secs(3));
        srv_task.abort();
        server.close();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    #[ignore = "Live Windows 11 GUI E2E verification against real Mac + Windows hosts"]
    fn live_windows_gui_viewer_e2e_mac_and_windows_switch() {
        let host1_json = std::env::var("VELA_GUI_E2E_HOST1_JSON")
            .expect("VELA_GUI_E2E_HOST1_JSON env var required");
        let host2_json = std::env::var("VELA_GUI_E2E_HOST2_JSON")
            .expect("VELA_GUI_E2E_HOST2_JSON env var required");

        let mut h1 = SavedHost::from_pairing_json(&host1_json).expect("parse host1 JSON");
        h1.id = "live-host-1".to_string();
        h1.audio_enabled = false;
        let mut h2 = SavedHost::from_pairing_json(&host2_json).expect("parse host2 JSON");
        h2.id = "live-host-2".to_string();
        h2.audio_enabled = false;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let tmp_dir =
            std::env::temp_dir().join(format!("vela-viewer-gui-live-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let store = Arc::new(SavedHostsStore::open(tmp_dir.join("saved-hosts.json")));
        let snapshots = Arc::new(Mutex::new(Vec::<ViewerActiveSlotSummary>::new()));
        let cb_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let snaps_cb = Arc::clone(&snapshots);
        let seq_cb = Arc::clone(&cb_seq);

        let controller = ViewerWindowController::new(
            rt.handle().clone(),
            Arc::clone(&store),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(|| {}),
            Arc::new(move |slots| {
                if let Ok(mut g) = snaps_cb.lock() {
                    *g = slots;
                }
                seq_cb.fetch_add(1, Ordering::SeqCst);
            }),
        );

        let wait_for = |pred: &dyn Fn(&[ViewerActiveSlotSummary], u64) -> bool,
                        timeout: Duration,
                        desc: &str|
         -> Vec<ViewerActiveSlotSummary> {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                let seq = cb_seq.load(Ordering::SeqCst);
                let cur = snapshots.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if pred(&cur, seq) {
                    return cur;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            let last = snapshots.lock().unwrap_or_else(|e| e.into_inner()).clone();
            panic!(
                "Timed out waiting for {desc}; seq={} last slots={last:?}",
                cb_seq.load(Ordering::SeqCst)
            );
        };

        let send_gui_input = |root_hwnd: HWND, label: &str| {
            let canvas = unsafe {
                FindWindowExW(Some(root_hwnd), None, w!("VelaDesktopViewerCanvas"), None)
            }
            .expect("find VelaDesktopViewerCanvas child HWND");
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(canvas, &mut rc);
            }
            let cx = ((rc.right - rc.left) / 2).max(40);
            let cy = ((rc.bottom - rc.top) / 2).max(40);
            let lp1 = LPARAM(((cy as isize) << 16) | (cx as isize & 0xFFFF));
            let lp2 = LPARAM((((cy + 36) as isize) << 16) | ((cx + 48) as isize & 0xFFFF));
            unsafe {
                let _ = PostMessageW(Some(canvas), WM_MOUSEMOVE, WPARAM(0), lp1);
                let _ = PostMessageW(Some(canvas), WM_MOUSEMOVE, WPARAM(0), lp2);
                // Safe non-destructive scroll + modifier key round-trip through real canvas_wnd_proc
                let _ = PostMessageW(
                    Some(canvas),
                    WM_MOUSEWHEEL,
                    WPARAM((120u16 as usize) << 16),
                    lp2,
                );
                let _ = PostMessageW(
                    Some(canvas),
                    WM_KEYDOWN,
                    WPARAM(usize::from(VK_SHIFT.0)),
                    LPARAM(0),
                );
                let _ = PostMessageW(
                    Some(canvas),
                    WM_KEYUP,
                    WPARAM(usize::from(VK_SHIFT.0)),
                    LPARAM(0),
                );
            }
            std::thread::sleep(Duration::from_millis(250));
            println!(
                "[gui-e2e] posted real Win32 mouse+wheel+keyboard input on {label} at ({cx},{cy})->({},{})",
                cx + 48,
                cy + 36
            );
        };

        // 0. (Optional) Verify wrong pairing token against live Host 1 before valid enrollment.
        if std::env::var("VELA_GUI_E2E_VERIFY_BAD_TOKEN").as_deref() == Ok("1") {
            println!(
                "[gui-e2e] 0) Testing wrong pairing token against live Host 1 ({})...",
                h1.name
            );
            let mut bad_h1 = h1.clone();
            bad_h1.pairing_token = "invalid-token-live-e2e-check".to_string();
            controller.connect_host(bad_h1);
            let s0 = wait_for(
                &|slots, _| {
                    slots.iter().any(|s| {
                        s.id == "live-host-1"
                            && s.is_disconnected
                            && !s.is_connected
                            && s.disconnect_kind == "pairing_rejected"
                    })
                },
                Duration::from_secs(10),
                "Host 1 rejects invalid pairing token visibly",
            );
            let root_hwnd0 = assert_gui_responsive(&controller, "host1-pairing-rejected");
            assert!(
                unsafe { IsWindowVisible(root_hwnd0) }.as_bool(),
                "Viewer window must remain visible on live pairing rejection"
            );
            assert!(
                store.list().is_empty(),
                "Rejected live host MUST NOT be persisted to saved-hosts.json"
            );
            assert!(
                s0.iter()
                    .any(|s| s.id == "live-host-1" && s.status_text.contains("重新配对")),
                "Expected re-pair guidance in status_text, got: {s0:?}"
            );
            println!(
                "[gui-e2e] Host 1 rejected wrong token cleanly (not saved, window visible): {s0:?}"
            );
        }

        // 1. Connect Host 1 (Mac) -> verify zero deadlock, HelloAck, first frame, real input.
        println!(
            "[gui-e2e] 1) Connecting Host 1 ({} / {})...",
            h1.name, h1.host_os
        );
        controller.connect_host(h1.clone());
        let s1 = wait_for(
            &|slots, _| {
                slots.iter().any(|s| {
                    s.id == "live-host-1"
                        && s.is_active
                        && s.is_connected
                        && s.has_received_first_frame
                        && s.live_fps > 0
                })
            },
            Duration::from_secs(12),
            "Host 1 connected + first frame (has_received_first_frame && live_fps > 0)",
        );
        let saved_after_h1 = store.list();
        assert!(
            saved_after_h1.len() == 1 && saved_after_h1[0].pairing_token.is_empty(),
            "Host 1 should be saved after HelloAck without retaining raw pairing_token: {saved_after_h1:?}"
        );
        let root_hwnd = assert_gui_responsive(&controller, "host1-connected");
        println!("[gui-e2e] Host 1 live: {s1:?}");
        send_gui_input(root_hwnd, "Host 1");
        let _ = assert_gui_responsive(&controller, "host1-post-input");

        // 2. Connect Host 2 (Windows) in same GUI window -> verify first frame + real input.
        println!(
            "[gui-e2e] 2) Connecting Host 2 ({} / {})...",
            h2.name, h2.host_os
        );
        controller.connect_host(h2.clone());
        let s2 = wait_for(
            &|slots, _| {
                slots.len() == 2
                    && slots
                        .iter()
                        .any(|s| s.id == "live-host-1" && !s.is_active && s.is_connected)
                    && slots.iter().any(|s| {
                        s.id == "live-host-2"
                            && s.is_active
                            && s.is_connected
                            && s.has_received_first_frame
                            && s.live_fps > 0
                    })
            },
            Duration::from_secs(12),
            "Host 2 connected + first frame while Host 1 in standby",
        );
        let _ = assert_gui_responsive(&controller, "host2-connected");
        println!("[gui-e2e] Host 2 live (Host 1 standby): {s2:?}");
        send_gui_input(root_hwnd, "Host 2");
        let _ = assert_gui_responsive(&controller, "host2-post-input");

        // 3. Switch back to Host 1 (Mac) -> verify active & fresh post-switch frames resume.
        println!("[gui-e2e] 3) Switching back to Host 1...");
        let seq_before_s3 = cb_seq.load(Ordering::SeqCst);
        controller.switch_slot("live-host-1".to_string());
        let s3 = wait_for(
            &|slots, seq| {
                seq >= seq_before_s3 + 2
                    && slots.iter().any(|s| {
                        s.id == "live-host-1" && s.is_active && s.is_connected && s.live_fps > 0
                    })
            },
            Duration::from_secs(8),
            "Switch back to Host 1 + fresh post-switch frames",
        );
        let _ = assert_gui_responsive(&controller, "switched-back-host1");
        println!("[gui-e2e] Switched back to Host 1: {s3:?}");
        send_gui_input(root_hwnd, "Host 1 (post-switch)");

        // 4. Switch to Host 2 (Windows) again -> verify active & fresh post-switch frames resume.
        println!("[gui-e2e] 4) Switching to Host 2 again...");
        let seq_before_s4 = cb_seq.load(Ordering::SeqCst);
        controller.switch_slot("live-host-2".to_string());
        let s4 = wait_for(
            &|slots, seq| {
                seq >= seq_before_s4 + 2
                    && slots.iter().any(|s| {
                        s.id == "live-host-2" && s.is_active && s.is_connected && s.live_fps > 0
                    })
            },
            Duration::from_secs(8),
            "Switch to Host 2 again + fresh post-switch frames",
        );
        let _ = assert_gui_responsive(&controller, "switched-host2-again");
        println!("[gui-e2e] Switched to Host 2 again: {s4:?}");

        // 5. Disconnect Host 2 -> verify Host 1 auto-activates, then disconnect Host 1 & clean exit.
        println!("[gui-e2e] 5) Disconnecting Host 2 -> verifying Host 1 auto-activates...");
        controller.disconnect_slot("live-host-2".to_string());
        let s5 = wait_for(
            &|slots, _| slots.len() == 1 && slots[0].id == "live-host-1" && slots[0].is_active,
            Duration::from_secs(5),
            "Host 1 auto-activated after Host 2 disconnect",
        );
        println!("[gui-e2e] After Host 2 disconnect: {s5:?}");
        controller.disconnect_slot("live-host-1".to_string());
        let s6 = wait_for(
            &|slots, _| slots.is_empty(),
            Duration::from_secs(5),
            "All slots disconnected cleanly",
        );
        assert!(
            unsafe { IsWindowVisible(root_hwnd) }.as_bool(),
            "Viewer window must remain visible after disconnecting the last host"
        );
        println!("[gui-e2e] After Host 1 disconnect (window still visible): {s6:?}");
        shutdown_with_timeout(controller, Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        println!("[gui-e2e] ALL LIVE WINDOWS GUI E2E CHECKS PASSED!");
    }

    #[test]
    fn viewer_gui_rejects_wrong_pairing_token_without_saving_or_hiding_window() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let tmp_dir =
            std::env::temp_dir().join(format!("vela-viewer-gui-bad-tok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cert_dir = tmp_dir.join("server-certs");
        std::fs::create_dir_all(&cert_dir).unwrap();

        let server = Arc::new(
            rt.block_on(async {
                vela_transport::VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir))
            })
            .expect("bind auth-enforced VelaServer"),
        );
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex();

        let srv = Arc::clone(&server);
        let srv_task = rt.spawn(async move {
            // Unauthorized client is rejected with `401: unauthorized` inside `accept()`.
            let _ = srv.accept().await;
        });

        let store = Arc::new(SavedHostsStore::open(tmp_dir.join("saved-hosts.json")));
        let ever_connected = Arc::new(AtomicBool::new(false));
        let ever_conn_cb = Arc::clone(&ever_connected);
        let (rejected_tx, rejected_rx) = mpsc::channel::<ViewerActiveSlotSummary>();
        let rejected_tx = Arc::new(Mutex::new(Some(rejected_tx)));
        let rej_cb = Arc::clone(&rejected_tx);

        let controller = ViewerWindowController::new(
            rt.handle().clone(),
            Arc::clone(&store),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(|| {}),
            Arc::new(move |slots| {
                if slots.iter().any(|s| s.is_connected) {
                    ever_conn_cb.store(true, Ordering::SeqCst);
                }
                if let Some(rej) = slots.iter().find(|s| s.is_disconnected)
                    && let Ok(mut g) = rej_cb.lock()
                    && let Some(tx) = g.take()
                {
                    let _ = tx.send(rej.clone());
                }
            }),
        );

        let bad_host = SavedHost {
            id: "wrong-token-slot".to_string(),
            name: "ProtectedHost".to_string(),
            host_os: "windows".to_string(),
            lan_ip: "127.0.0.1".to_string(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: "invalid-token-9999".to_string(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".to_string()),
            last_connected_at: 0,
        };
        controller.connect_host(bad_host);

        let rejected = rejected_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("expected visible PairingRejected slot within 5s");
        assert!(
            !ever_connected.load(Ordering::SeqCst),
            "Viewer MUST NOT report is_connected=true before HelloAck / on wrong pairing token"
        );
        assert!(rejected.is_disconnected);
        assert!(!rejected.is_connected);
        assert_eq!(rejected.disconnect_kind, "pairing_rejected");
        assert!(
            rejected.status_text.contains("重新配对"),
            "Expected re-pair guidance in status_text, got: {}",
            rejected.status_text
        );
        assert!(
            store.list().is_empty(),
            "Rejected host MUST NOT be saved into saved-hosts.json"
        );

        let hwnd = assert_gui_responsive(&controller, "pairing-rejected");
        assert!(
            unsafe { IsWindowVisible(hwnd) }.as_bool(),
            "Viewer window must remain visible on pairing rejection so user sees re-pair prompt"
        );

        shutdown_with_timeout(controller, Duration::from_secs(3));
        srv_task.abort();
        server.close();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn viewer_gui_network_drop_recovers_on_reconnect_and_last_disconnect_keeps_window_visible() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let tmp_dir =
            std::env::temp_dir().join(format!("vela-viewer-gui-net-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let server = Arc::new(
            rt.block_on(async {
                vela_transport::VelaServer::bind("127.0.0.1:0".parse().unwrap(), None)
            })
            .expect("bind loopback VelaServer"),
        );
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex();

        let (drop_now_tx, drop_now_rx) = tokio::sync::oneshot::channel::<()>();
        let srv = Arc::clone(&server);
        let srv_task = rt.spawn(async move {
            // Session 1: accept, confirm HelloAck, then abruptly close when signaled (transient drop)
            if let Some(sess) = srv.accept().await
                && let Ok(vela_protocol::ControlMessage::Hello { prefer_codec, .. }) =
                    sess.recv_control().await
            {
                let _ = sess
                    .send_control(&vela_protocol::ControlMessage::HelloAck {
                        protocol_version: vela_protocol::PROTOCOL_VERSION,
                        host_name: "FlakyHost".to_string(),
                        display_width: 1920,
                        display_height: 1080,
                        scale: 1,
                        orientation: vela_protocol::Orientation::Landscape,
                        active_codec: prefer_codec,
                    })
                    .await;
                let _ = drop_now_rx.await;
                sess.close();
            }
            // Session 2 (after reconnect): accept, confirm HelloAck, stay open until client closes
            if let Some(sess) = srv.accept().await
                && let Ok(vela_protocol::ControlMessage::Hello { prefer_codec, .. }) =
                    sess.recv_control().await
            {
                let _ = sess
                    .send_control(&vela_protocol::ControlMessage::HelloAck {
                        protocol_version: vela_protocol::PROTOCOL_VERSION,
                        host_name: "FlakyHost".to_string(),
                        display_width: 1920,
                        display_height: 1080,
                        scale: 1,
                        orientation: vela_protocol::Orientation::Landscape,
                        active_codec: prefer_codec,
                    })
                    .await;
                tokio::time::sleep(Duration::from_secs(5)).await;
                sess.close();
            }
        });

        let store = Arc::new(SavedHostsStore::open(tmp_dir.join("saved-hosts.json")));
        let snapshots = Arc::new(Mutex::new(Vec::<ViewerActiveSlotSummary>::new()));
        let snaps_cb = Arc::clone(&snapshots);
        let controller = ViewerWindowController::new(
            rt.handle().clone(),
            Arc::clone(&store),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(|| {}),
            Arc::new(move |slots| {
                if let Ok(mut g) = snaps_cb.lock() {
                    *g = slots;
                }
            }),
        );

        let wait_for = |pred: &dyn Fn(&[ViewerActiveSlotSummary]) -> bool, desc: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let cur = snapshots.lock().unwrap().clone();
                if pred(&cur) {
                    return cur;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            panic!(
                "Timed out waiting for {desc}; last={:?}",
                snapshots.lock().unwrap()
            );
        };

        let host = SavedHost {
            id: "flaky-slot".to_string(),
            name: "FlakyHost".to_string(),
            host_os: "windows".to_string(),
            lan_ip: "127.0.0.1".to_string(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".to_string()),
            last_connected_at: 0,
        };
        controller.connect_host(host);

        // 1. Handshake confirms Connected (has_received_first_frame=false since no video sent yet),
        //    and host IS now persisted in saved-hosts.json.
        let s_conn = wait_for(
            &|slots| slots.iter().any(|s| s.id == "flaky-slot" && s.is_connected),
            "initial HelloAck connected",
        );
        assert!(!s_conn[0].has_received_first_frame);
        assert_eq!(store.list().len(), 1);
        let hwnd = assert_gui_responsive(&controller, "initial-connected");

        // 2. Simulate transient network drop -> slot stays visible with NetworkLost & Reconnect CTA
        let _ = drop_now_tx.send(());
        let s_drop = wait_for(
            &|slots| {
                slots
                    .iter()
                    .any(|s| s.id == "flaky-slot" && s.is_disconnected && !s.is_connected)
            },
            "visible network drop state",
        );
        assert_eq!(s_drop[0].disconnect_kind, "network_lost");
        assert!(
            unsafe { IsWindowVisible(hwnd) }.as_bool(),
            "Viewer window must remain visible on transient network drop"
        );

        // 3. Reconnect in place -> recovers to is_connected=true cleanly
        controller.reconnect_slot("flaky-slot".to_string());
        let _s_rec = wait_for(
            &|slots| {
                slots
                    .iter()
                    .any(|s| s.id == "flaky-slot" && s.is_connected && !s.is_disconnected)
            },
            "recovered connection after reconnect_slot",
        );
        assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());

        // 4. Explicitly disconnect the LAST host -> slot clears AND window remains visible!
        controller.disconnect_slot("flaky-slot".to_string());
        let _s_empty = wait_for(&|slots| slots.is_empty(), "last host disconnected");
        let _ = assert_gui_responsive(&controller, "after-last-disconnect");
        assert!(
            unsafe { IsWindowVisible(hwnd) }.as_bool(),
            "Viewer window must NOT silently hide when disconnecting the last host"
        );

        shutdown_with_timeout(controller, Duration::from_secs(3));
        srv_task.abort();
        server.close();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use std::time::Duration;
    use vela_protocol::{VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VideoCodec};

    fn make_video_hdr(gop: u32, frame: u32, flags: u8) -> VideoFrameHeader {
        VideoFrameHeader {
            gop_id: gop,
            frame_id: frame,
            pts_us: u64::from(frame) * 16_666,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        }
    }

    #[test]
    fn viewer_media_queue_handles_stall_nonblocking_and_prioritizes_idr() {
        let q = ViewerMediaQueue::new();

        // Fill all 32 slots with non-disposable frames while consumer is completely stalled.
        for i in 0..VIEWER_MEDIA_QUEUE_CAPACITY as u32 {
            assert_eq!(
                q.push_video(make_video_hdr(1, i, 0), Bytes::from_static(b"p")),
                MediaPushOutcome::Queued
            );
        }
        assert_eq!(q.queued_len(), VIEWER_MEDIA_QUEUE_CAPACITY);

        // Next non-disposable frame must NOT block; signals DroppedNeedsKeyframe immediately.
        assert_eq!(
            q.push_video(make_video_hdr(1, 32, 0), Bytes::from_static(b"p32")),
            MediaPushOutcome::DroppedNeedsKeyframe
        );
        // Disposable frame drops cleanly without requesting keyframe.
        assert_eq!(
            q.push_video(
                make_video_hdr(1, 33, VIDEO_FLAG_DISPOSABLE),
                Bytes::from_static(b"d")
            ),
            MediaPushOutcome::DroppedDisposable
        );

        // Fresh keyframe evicts stale backlog so latency stays minimal.
        assert_eq!(
            q.push_video(
                make_video_hdr(2, 0, VIDEO_FLAG_KEYFRAME),
                Bytes::from_static(b"idr")
            ),
            MediaPushOutcome::Queued
        );
        assert_eq!(q.queued_len(), 1);
        match q.recv() {
            Some(ViewerMediaCmd::VideoFrame { header, .. }) => {
                assert_eq!(header.gop_id, 2);
                assert!(header.is_keyframe());
            }
            other => panic!("expected fresh IDR frame, got {other:?}"),
        }

        // Shutdown unblocks cleanly and rejects future frames.
        q.send_shutdown();
        assert_eq!(
            q.push_video(make_video_hdr(2, 1, 0), Bytes::from_static(b"after")),
            MediaPushOutcome::Closed
        );
        assert!(matches!(q.recv(), Some(ViewerMediaCmd::Shutdown)));
        assert!(q.recv().is_none());
    }

    #[test]
    fn gui_thread_coordinator_timeout_and_respawn_never_clobbers_new_thread() {
        let coord = Arc::new(Mutex::new(
            GuiThreadCoordinator::<ViewerControlMsg>::default(),
        ));

        // Thread #1 simulates slow startup exceeding the ready timeout, then attempts rendezvous
        // handoff AFTER timeout. Using capacity-0 rendezvous + `drop(ready_rx)` guarantees Thread #1
        // observes `send().is_err()` and NEVER enters the message loop even if `cancelled1` races!
        let (release_t1_tx, release_t1_rx) = std::sync::mpsc::channel::<()>();
        let gen1 = coord.lock().unwrap().allocate_generation();
        let (tx1, _rx1) = std::sync::mpsc::channel::<ViewerControlMsg>();
        let (ready_tx1, ready_rx1) = std::sync::mpsc::sync_channel::<isize>(0);
        let cancelled1 = Arc::new(AtomicBool::new(false));
        let cancelled1_bg = Arc::clone(&cancelled1);
        let t1_entered_loop = Arc::new(AtomicBool::new(false));
        let t1_entered_loop_bg = Arc::clone(&t1_entered_loop);
        let coord_t1 = Arc::clone(&coord);
        let h1 = std::thread::spawn(move || {
            let _ = release_t1_rx.recv();
            let handoff_accepted = ready_tx1.send(0x1111).is_ok();
            if handoff_accepted && !cancelled1_bg.load(Ordering::SeqCst) {
                t1_entered_loop_bg.store(true, Ordering::SeqCst);
                // Would hang forever in GetMessageW without rendezvous rejection!
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            // Even if thread #1 runs its exit cleanup after thread #2 is active, it MUST NOT wipe #2!
            let _ = coord_t1.lock().unwrap().on_thread_exit(gen1);
        });

        // Simulate startup timeout on thread #1: explicitly drop `ready_rx1` before retiring.
        assert!(ready_rx1.recv_timeout(Duration::from_millis(30)).is_err());
        drop(ready_rx1);
        // Leave `cancelled1` false until after T1 wakes to prove rendezvous rejection alone stops
        // T1 from entering the message loop even in the narrow window before `cancelled1` flips.
        let _ = tx1.send(ViewerControlMsg::Shutdown);
        coord.lock().unwrap().retire_timed_out(Some(h1));
        assert!(!coord.lock().unwrap().is_ready());

        // Spawn Thread #2 cleanly using rendezvous sync_channel(0); succeeds immediately.
        let gen2 = coord.lock().unwrap().allocate_generation();
        let (tx2, rx2) = std::sync::mpsc::channel::<ViewerControlMsg>();
        let (ready_tx2, ready_rx2) = std::sync::mpsc::sync_channel::<isize>(0);
        let coord_t2 = Arc::clone(&coord);
        let h2 = std::thread::spawn(move || {
            if ready_tx2.send(0x2222).is_ok() {
                while let Ok(msg) = rx2.recv() {
                    if matches!(msg, ViewerControlMsg::Shutdown) {
                        break;
                    }
                }
            }
            let _ = coord_t2.lock().unwrap().on_thread_exit(gen2);
        });
        let hwnd2 = ready_rx2.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(ready_rx2);
        coord
            .lock()
            .unwrap()
            .commit_ready(gen2, tx2, hwnd2, Some(h2));
        assert!(coord.lock().unwrap().is_ready());
        assert_eq!(coord.lock().unwrap().viewer_hwnd, 0x2222);

        // Now let timed-out Thread #1 attempt its late ready_tx1.send(0x1111) BEFORE cancelled1 is
        // even flipped: rendezvous MUST reject it so Thread #1 never enters GetMessageW and never
        // deadlocks shutdown() join or clobbers Thread #2!
        let _ = release_t1_tx.send(());
        std::thread::sleep(Duration::from_millis(60));
        cancelled1.store(true, Ordering::SeqCst);
        assert!(
            !t1_entered_loop.load(Ordering::SeqCst),
            "post-timeout rendezvous MUST reject late GUI thread before GetMessageW"
        );

        // Thread #2's tx and viewer_hwnd MUST STILL BE INTACT!
        {
            let g = coord.lock().unwrap();
            assert!(g.is_ready(), "exiting timed-out thread #1 wiped thread #2!");
            assert_eq!(g.viewer_hwnd, 0x2222);
            assert_eq!(g.active_generation, gen2);
            assert!(
                g.tx.as_ref()
                    .unwrap()
                    .send(ViewerControlMsg::BringToFront)
                    .is_ok()
            );
        }

        // Shutdown joins BOTH active thread #2 and retired thread #1 cleanly!
        let (tx_sd, _, handles) = coord.lock().unwrap().take_for_shutdown();
        if let Some(tx) = tx_sd {
            let _ = tx.send(ViewerControlMsg::Shutdown);
        }
        assert_eq!(handles.len(), 2);
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn outgoing_slot_receives_held_key_and_button_releases_and_release_capture_waits_for_zero_buttons()
     {
        use crate::viewer::display_planner::ViewerDisplayMode;
        use crate::viewer::session_pool::ViewerSessionPool;
        use std::collections::HashMap;

        fn mk_host(id: &str, fp: &str) -> SavedHost {
            SavedHost {
                id: id.into(),
                name: id.into(),
                host_os: "macos".into(),
                lan_ip: "192.168.1.20".into(),
                tailscale_ip: String::new(),
                global_ipv6s: Vec::new(),
                port: 47890,
                fingerprint: fp.into(),
                p2p_endpoint_id: String::new(),
                pairing_token: String::new(),
                display_mode: ViewerDisplayMode::Auto,
                preferred_refresh_hz: 60,
                audio_enabled: true,
                preferred_display_target: None,
                last_connected_at: 1,
            }
        }

        let pool = ViewerSessionPool::new();
        let _ = pool.open_slot(mk_host("host-a", &"aa".repeat(32)));
        let _ = pool.open_slot(mk_host("host-b", &"bb".repeat(32)));
        let _ = pool.switch_to_slot("host-a");
        assert_eq!(pool.active_slot_id().as_deref(), Some("host-a"));

        let mut held = HeldRemoteInputState::new();
        let mut sent: HashMap<String, Vec<InputEvent>> = HashMap::new();

        // 1. Multi-button capture safety: ReleaseCapture fires ONLY when zero buttons remain held.
        held.on_button_down(MouseButton::Left, 0.25, 0.5);
        held.on_button_down(MouseButton::Right, 0.25, 0.5);
        assert!(
            !held.on_button_up(MouseButton::Left, 0.25, 0.5),
            "must NOT release capture while Right button is still held"
        );
        assert!(
            held.on_button_up(MouseButton::Right, 0.25, 0.5),
            "must release capture once last held button goes up"
        );
        assert!(
            !held.on_button_up(MouseButton::Middle, 0.25, 0.5),
            "no spurious capture release when no capture is active"
        );

        // Helper simulating Ctrl (59) + Alt (58) + LeftMouse held on current active slot.
        let press_chord = |h: &mut HeldRemoteInputState| {
            h.on_key_down(59);
            h.on_key_down(58);
            h.on_button_down(MouseButton::Left, 0.4, 0.6);
        };

        // 2. switch_slot: releases flush exclusively to Host A before switching to Host B.
        press_chord(&mut held);
        let outgoing = pool.active_slot_id();
        let had_cap =
            flush_held_input_to_outgoing_slot(&mut held, outgoing.as_deref(), |id, ev| {
                sent.entry(id.to_string()).or_default().push(ev);
            });
        assert!(had_cap);
        assert!(pool.switch_to_slot("host-b").switched);
        assert_eq!(sent.get("host-a").map(Vec::len), Some(3));
        assert!(
            !sent.contains_key("host-b"),
            "zero orphan releases may reach Host B on switch_slot"
        );

        // 3. cycle_slot: releases flush exclusively to Host B before cycling back to Host A.
        sent.clear();
        press_chord(&mut held);
        let outgoing = pool.active_slot_id();
        let _ = flush_held_input_to_outgoing_slot(&mut held, outgoing.as_deref(), |id, ev| {
            sent.entry(id.to_string()).or_default().push(ev);
        });
        assert!(pool.cycle_slot(true).switched);
        assert_eq!(pool.active_slot_id().as_deref(), Some("host-a"));
        assert_eq!(sent.get("host-b").map(Vec::len), Some(3));
        assert!(!sent.contains_key("host-a"));

        // 4. disconnect_runtime_slot: releases flush to Host A BEFORE remove_slot activates Host B.
        sent.clear();
        press_chord(&mut held);
        let outgoing = pool.active_slot_id();
        let _ = flush_held_input_to_outgoing_slot(&mut held, outgoing.as_deref(), |id, ev| {
            sent.entry(id.to_string()).or_default().push(ev);
        });
        let rem = pool.remove_slot("host-a");
        assert_eq!(rem.next_active_slot_id.as_deref(), Some("host-b"));
        assert_eq!(sent.get("host-a").map(Vec::len), Some(3));
        assert!(!sent.contains_key("host-b"));

        // 5. WM_KILLFOCUS & WM_CAPTURECHANGED flush both held keys and held mouse buttons.
        for _event_kind in ["WM_KILLFOCUS", "WM_CAPTURECHANGED"] {
            sent.clear();
            press_chord(&mut held);
            let outgoing = pool.active_slot_id();
            let had_cap =
                flush_held_input_to_outgoing_slot(&mut held, outgoing.as_deref(), |id, ev| {
                    sent.entry(id.to_string()).or_default().push(ev);
                });
            assert!(had_cap);
            let evs = sent.get("host-b").expect("releases for active slot");
            assert!(evs.iter().any(|e| matches!(
                e,
                InputEvent::PointerButton {
                    button: MouseButton::Left,
                    down: false,
                    ..
                }
            )));
            assert!(evs.iter().any(|e| matches!(
                e,
                InputEvent::Key {
                    mac_keycode: 59,
                    down: false,
                    ..
                }
            )));
            assert!(evs.iter().any(|e| matches!(
                e,
                InputEvent::Key {
                    mac_keycode: 58,
                    down: false,
                    ..
                }
            )));
            assert!(!held.any_button_held());
        }
    }

    #[test]
    fn hdr_pq_color_space_plumbing_and_lock_screen_still_frame_show_canvas() {
        use crate::viewer::display_planner::ViewerDisplayMode;
        use crate::viewer::renderer::{is_hdr_pq_color_space, select_video_input_is_hdr_pq};
        use crate::viewer::session_pool::ViewerSessionPool;

        // 1. DisplayChanged(bt2020, pq) -> ViewerMediaQueue -> MediaWorkerState passes is_hdr_pq=true.
        let q = ViewerMediaQueue::new();
        let negotiated_hdr = is_hdr_pq_color_space(Some("bt2020"), Some("pq"));
        assert!(negotiated_hdr);
        q.send_color_space(negotiated_hdr, VideoColorRange::Limited);
        assert_eq!(
            q.push_video(
                make_video_hdr(1, 1, VIDEO_FLAG_KEYFRAME),
                Bytes::from_static(b"idr")
            ),
            MediaPushOutcome::Queued
        );

        let t0 = Instant::now();
        let mut worker = MediaWorkerState::new(t0);
        match q.recv().unwrap() {
            ViewerMediaCmd::SetColorSpace {
                is_hdr_pq,
                color_range,
            } => worker.on_set_color_space(is_hdr_pq, color_range),
            other => panic!("expected SetColorSpace first, got {other:?}"),
        }
        assert!(worker.is_hdr_pq());
        assert_eq!(worker.color_range(), VideoColorRange::Limited);
        assert!(select_video_input_is_hdr_pq(true, worker.is_hdr_pq()));
        assert!(matches!(q.recv(), Some(ViewerMediaCmd::VideoFrame { .. })));

        // Reset clears HDR flag, color_range, and first_frame_reported.
        q.send_reset();
        assert!(matches!(q.recv(), Some(ViewerMediaCmd::Reset)));
        worker.on_reset(t0);
        assert!(!worker.is_hdr_pq());
        assert_eq!(worker.color_range(), VideoColorRange::Limited);

        // 2. Lock-screen StillFrame-only sequence emits MediaStatsMsg so canvas_hwnd shows!
        let pool = ViewerSessionPool::new();
        let host = SavedHost {
            id: "locked-win".into(),
            name: "Locked PC".into(),
            host_os: "windows".into(),
            lan_ip: "192.168.1.99".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: 47890,
            fingerprint: "ee".repeat(32),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 1,
        };
        let _ = pool.open_slot(host);
        let _ = pool.mark_slot_connected("locked-win", "192.168.1.99:47890", false);
        assert!(
            !should_show_viewer_canvas(pool.active_slot().as_ref()),
            "canvas stays hidden before first video or still frame"
        );

        assert!(worker.should_accept_still(0, 1));
        let stats = worker
            .on_still_presented(1, 1920, 1080, t0)
            .expect("first StillFrame must emit WM_VIEWER_MEDIA_STATS payload");
        assert_eq!(stats.conn_gen, 1);
        assert_eq!(stats.width, 1920);
        assert_eq!(stats.height, 1080);
        assert_eq!(stats.codec_label, "Still");

        pool.mark_slot_media_stats(
            "locked-win",
            stats.fps,
            stats.width,
            stats.height,
            stats.codec_label,
            stats.hw_accel,
        );
        let slot = pool.active_slot().unwrap();
        assert!(slot.has_received_first_frame);
        assert!(
            should_show_viewer_canvas(Some(&slot)),
            "canvas_hwnd must become SW_SHOW after lock-screen StillFrame renders"
        );
    }

    #[test]
    fn color_range_media_caps_v2_and_legacy_macos_fallback_flow_to_renderer_input_cs() {
        use crate::viewer::display_planner::ViewerDisplayMode;
        use crate::viewer::renderer::{
            VideoColorRange, VideoInputColorSpace, select_video_input_color_space,
        };
        use crate::viewer::session_pool::ViewerSessionPool;

        let q = ViewerMediaQueue::new();
        let mut worker = MediaWorkerState::new(Instant::now());
        let pool = ViewerSessionPool::new();

        // 1. Explicit MediaCapabilitiesV2 { color_range: Some("full") } on a host -> YCbCrFullBt709.
        let host = SavedHost {
            id: "mac-v2".into(),
            name: "Mac Studio".into(),
            host_os: "unknown".into(),
            lan_ip: "192.168.1.50".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: 47890,
            fingerprint: "aa".repeat(32),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 1,
        };
        let _ = pool.open_slot(host);
        let mut negotiated_range = VideoColorRange::Limited;
        pool.update_slot("mac-v2", |s| {
            s.negotiated_color_range = Some("full".to_string());
            negotiated_range = s.refresh_color_range();
        });
        assert_eq!(negotiated_range, VideoColorRange::Full);
        q.send_color_space(false, negotiated_range);
        match q.recv().unwrap() {
            ViewerMediaCmd::SetColorSpace {
                is_hdr_pq,
                color_range,
            } => worker.on_set_color_space(is_hdr_pq, color_range),
            other => panic!("expected SetColorSpace, got {other:?}"),
        }
        assert_eq!(worker.color_range(), VideoColorRange::Full);
        assert_eq!(
            select_video_input_color_space(false, worker.is_hdr_pq(), worker.color_range()),
            VideoInputColorSpace::YCbCrFullBt709
        );

        // 2. Legacy v0.8.x macOS host (no MediaCapabilitiesV2; HostCapabilities sets host_os="macos")
        //    falls back cleanly to VideoColorRange::Full -> YCbCrFullBt709.
        let legacy_mac = SavedHost {
            id: "mac-legacy".into(),
            name: "Legacy Mac".into(),
            host_os: "unknown".into(),
            lan_ip: "192.168.1.51".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: 47890,
            fingerprint: "bb".repeat(32),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 2,
        };
        let _ = pool.open_slot(legacy_mac);
        let mut fallback_range = VideoColorRange::Limited;
        pool.update_slot("mac-legacy", |s| {
            s.host_os = "macos".to_string();
            fallback_range = s.refresh_color_range();
        });
        assert_eq!(fallback_range, VideoColorRange::Full);
        q.send_color_space(false, fallback_range);
        match q.recv().unwrap() {
            ViewerMediaCmd::SetColorSpace {
                is_hdr_pq,
                color_range,
            } => worker.on_set_color_space(is_hdr_pq, color_range),
            other => panic!("expected SetColorSpace, got {other:?}"),
        }
        assert_eq!(
            select_video_input_color_space(false, worker.is_hdr_pq(), worker.color_range()),
            VideoInputColorSpace::YCbCrFullBt709
        );

        // 3. Explicit MediaCapabilitiesV2 { color_range: Some("limited") } selects Studio BT.709,
        //    and HDR10 PQ (P010 + is_hdr_pq) always selects Studio PQ BT.2020.
        q.send_color_space(false, VideoColorRange::Limited);
        match q.recv().unwrap() {
            ViewerMediaCmd::SetColorSpace {
                is_hdr_pq,
                color_range,
            } => worker.on_set_color_space(is_hdr_pq, color_range),
            other => panic!("expected SetColorSpace, got {other:?}"),
        }
        assert_eq!(
            select_video_input_color_space(false, worker.is_hdr_pq(), worker.color_range()),
            VideoInputColorSpace::YCbCrStudioBt709
        );
        q.send_color_space(true, VideoColorRange::Full);
        match q.recv().unwrap() {
            ViewerMediaCmd::SetColorSpace {
                is_hdr_pq,
                color_range,
            } => worker.on_set_color_space(is_hdr_pq, color_range),
            other => panic!("expected SetColorSpace, got {other:?}"),
        }
        assert_eq!(
            select_video_input_color_space(true, worker.is_hdr_pq(), worker.color_range()),
            VideoInputColorSpace::YCbCrStudioPqBt2020
        );
    }

    #[test]
    fn screen_lock_state_gates_live_password_prompt_and_file_offer_returns_rejection() {
        // 1. Windows Host DesktopStateV2(PreLogon) -> pre-fills suggested_username ("alice"),
        //    enables Unlock Bar + Ctrl+Alt+Del button, sends UnlockSessionRequest, and zeroizes secret!
        let mut win_lock = ViewerLockUiState::default();
        let reply = handle_viewer_lock_or_file_control(
            "windows",
            &mut win_lock,
            &ControlMessage::DesktopStateV2 {
                session_id: 2,
                desktop_epoch: 3,
                state: DesktopStateKind::PreLogon,
                desktop_name: "Winlogon".into(),
                can_capture_secure_desktop: true,
                can_send_sas: true,
                input_frozen: false,
                suggested_username: "alice".into(),
            },
        );
        assert!(reply.is_none());
        assert!(win_lock.locked);
        assert!(win_lock.remote_lock_unlock_available);
        assert!(win_lock.should_show_unlock_bar("windows"));
        assert!(win_lock.should_show_sas_button("windows"));
        assert_eq!(win_lock.username_input, "alice");
        assert_eq!(win_lock.focused_field, UnlockBarFocusField::Password);

        // Verify Ctrl+Alt+Del chord matches host `is_sas_key_chord`.
        for msg in build_ctrl_alt_del_messages() {
            match msg {
                ControlMessage::Input(InputEvent::Key {
                    mac_keycode,
                    modifiers,
                    ..
                }) => assert!(crate::lock_screen::is_sas_key_chord(mac_keycode, modifiers)),
                other => panic!("unexpected SAS message: {other:?}"),
            }
        }

        // Type password into Unlock Bar -> submit emits UnlockSessionRequest & zeroizes password_input!
        assert!(win_lock.push_text("MyPin9900"));
        let unlock_req = win_lock
            .build_submit_unlock_message("windows")
            .expect("must emit UnlockSessionRequest");
        assert!(
            win_lock.password_input.is_empty(),
            "password buffer must be zeroized immediately upon submit"
        );
        let req_id = match unlock_req {
            ControlMessage::UnlockSessionRequest {
                request_id,
                username,
                secret,
                auto_submit,
            } => {
                assert_eq!(username, "alice");
                assert_eq!(secret, "MyPin9900");
                assert!(auto_submit);
                request_id
            }
            other => panic!("expected UnlockSessionRequest, got {other:?}"),
        };

        // UnlockSessionResponse(accepted=false) surfaces error and re-focuses Password.
        win_lock.focused_field = UnlockBarFocusField::None;
        let _ = handle_viewer_lock_or_file_control(
            "windows",
            &mut win_lock,
            &ControlMessage::UnlockSessionResponse {
                request_id: req_id,
                accepted: false,
                error_code: Some("INVALID_PIN".into()),
                message: "PIN 错误，请重试".into(),
            },
        );
        assert!(win_lock.feedback_is_error);
        assert_eq!(
            win_lock.status_banner("windows", true).as_deref(),
            Some("PIN 错误，请重试")
        );
        assert_eq!(win_lock.focused_field, UnlockBarFocusField::Password);

        // SecurePrompt (UAC) shows subtle `"安全输入 / UAC"` indicator without locking screen.
        let _ = handle_viewer_lock_or_file_control(
            "windows",
            &mut win_lock,
            &ControlMessage::DesktopStateV2 {
                session_id: 1,
                desktop_epoch: 4,
                state: DesktopStateKind::SecurePrompt,
                desktop_name: "Winlogon".into(),
                can_capture_secure_desktop: true,
                can_send_sas: true,
                input_frozen: false,
                suggested_username: "alice".into(),
            },
        );
        assert!(!win_lock.locked);
        assert!(win_lock.is_secure_prompt());
        assert!(!win_lock.should_show_unlock_bar("windows"));
        assert_eq!(
            win_lock.status_banner("windows", true).as_deref(),
            Some("安全输入 / UAC")
        );

        // 2. Windows Host without service (`can_capture_secure_desktop=false, can_send_sas=false`) -> honest local unlock hint.
        let mut win_no_svc = ViewerLockUiState::default();
        let _ = handle_viewer_lock_or_file_control(
            "windows",
            &mut win_no_svc,
            &ControlMessage::ScreenLockState {
                locked: true,
                screen_sharing_available: false,
                suggested_username: "Alice".into(),
            },
        );
        assert!(win_no_svc.locked);
        assert!(!win_no_svc.remote_lock_unlock_available);
        assert!(!win_no_svc.should_show_unlock_bar("windows"));

        // 3. macOS Host Parity:
        //    - Locked with `can_capture_secure_desktop=true` (Screen Sharing enabled) -> Unlock Bar ENABLED
        //      (no Ctrl+Alt+Del button on macOS), sends `UnlockSessionRequest`!
        //    - `AccessDenied` (Screen Sharing disabled) -> actionable `"请先在远程 Mac 开启屏幕共享"` hint!
        let mut mac_lock = ViewerLockUiState::default();
        let _ = handle_viewer_lock_or_file_control(
            "macos",
            &mut mac_lock,
            &ControlMessage::DesktopStateV2 {
                session_id: 1,
                desktop_epoch: 2,
                state: DesktopStateKind::Locked,
                desktop_name: "LoginWindow".into(),
                can_capture_secure_desktop: true,
                can_send_sas: false,
                input_frozen: true,
                suggested_username: "bob".into(),
            },
        );
        assert!(mac_lock.locked);
        assert!(mac_lock.remote_lock_unlock_available);
        assert!(mac_lock.should_show_unlock_bar("macos"));
        assert!(!mac_lock.should_show_sas_button("macos"));
        assert_eq!(mac_lock.username_input, "bob");
        assert!(mac_lock.push_text("MacSecret!"));
        match mac_lock.build_submit_unlock_message("macos") {
            Some(ControlMessage::UnlockSessionRequest {
                username, secret, ..
            }) => {
                assert_eq!(username, "bob");
                assert_eq!(secret, "MacSecret!");
            }
            other => panic!("expected macOS UnlockSessionRequest, got {other:?}"),
        }

        let _ = handle_viewer_lock_or_file_control(
            "macos",
            &mut mac_lock,
            &ControlMessage::DesktopStateV2 {
                session_id: 1,
                desktop_epoch: 3,
                state: DesktopStateKind::AccessDenied,
                desktop_name: "LoginWindow".into(),
                can_capture_secure_desktop: false,
                can_send_sas: false,
                input_frozen: true,
                suggested_username: "bob".into(),
            },
        );
        assert!(mac_lock.is_access_denied());
        assert!(!mac_lock.should_show_unlock_bar("macos"));
        assert_eq!(
            mac_lock.status_banner("macos", true).as_deref(),
            Some("请先在远程 Mac 开启屏幕共享")
        );

        // 4. Interactive transition clears lock state and zeroizes secrets.
        let _ = handle_viewer_lock_or_file_control(
            "macos",
            &mut mac_lock,
            &ControlMessage::DesktopStateV2 {
                session_id: 1,
                desktop_epoch: 4,
                state: DesktopStateKind::Interactive,
                desktop_name: "Default".into(),
                can_capture_secure_desktop: true,
                can_send_sas: false,
                input_frozen: false,
                suggested_username: "bob".into(),
            },
        );
        assert!(!mac_lock.locked);
        assert!(!mac_lock.remote_lock_unlock_available);
        assert_eq!(mac_lock.status_banner("macos", false), None);

        // 5. Incoming ControlMessage::FileOffer MUST NOT be auto-rejected by the lock helper;
        //    it is queued in ViewerFileTransferState for explicit user consent.
        let mut lock_dummy = ViewerLockUiState::default();
        let response = handle_viewer_lock_or_file_control(
            "macos",
            &mut lock_dummy,
            &ControlMessage::FileOffer {
                transfer_id: 7742,
                filename: "deck.pdf".into(),
                size_bytes: 123_456,
                sha256_hex: "aa".repeat(32),
            },
        );
        assert!(
            response.is_none(),
            "FileOffer should be routed to ViewerFileTransferState for explicit user consent, not auto-rejected"
        );
    }

    #[test]
    fn toolbar_pill_width_clamping_and_right_to_left_layout_never_overlap_across_dpis() {
        // 1. Sub-96 DPI floors safely to 96 DPI; 150% and 200% scale cleanly.
        assert_eq!(scale_px(22, 72), 22);
        assert_eq!(scale_px(22, 96), 22);
        assert_eq!(scale_px(22, 144), 33);
        assert_eq!(scale_px(22, 192), 44);

        // Ensure production label catalogue stays non-empty and covers key CJK/EN controls.
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"实体主屏"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"虚拟副屏"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"声音开"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"剪贴板"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"传文件"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"Send"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"退出全屏 F11"));
        assert!(PRODUCTION_TOOLBAR_PILL_LABELS.contains(&"重新连接"));

        for dpi in [96u32, 120, 144, 192] {
            let min_w = scale_px(52, dpi);
            let max_w = scale_px(184, dpi);
            let pad_w = scale_px(22, dpi);
            let inset_x = toolbar_pill_text_inset_x(dpi);

            // Lower clamp protects tiny or negative measurements.
            assert_eq!(toolbar_pill_width(-10, dpi), min_w);
            assert_eq!(toolbar_pill_width(0, dpi), min_w);
            assert_eq!(toolbar_pill_width(scale_px(10, dpi), dpi), min_w);

            // Interior text widths get exact +scale_px(22, dpi) breathing room with >=9 logical px
            // inner slack (accounting for half-up DPI rounding of the two 6px insets).
            for logical_text_w in [36, 48, 64, 84, 120, 150] {
                let text_w = scale_px(logical_text_w, dpi);
                let pill_w = toolbar_pill_width(text_w, dpi);
                assert_eq!(pill_w, text_w + pad_w);
                assert_eq!(pill_w - 2 * inset_x, text_w + (pad_w - 2 * inset_x));
                assert!(
                    pill_w - 2 * inset_x >= text_w + scale_px(9, dpi),
                    "inner text box must leave >=9 logical px slack at {dpi} DPI"
                );
            }

            // Upper clamp caps pathological strings so one tab/button cannot starve the toolbar.
            assert_eq!(toolbar_pill_width(scale_px(300, dpi), dpi), max_w);

            // Right-to-left pill geometry across a full 7-button CJK toolbar stays strictly non-overlapping.
            let simulated_cjk_widths: Vec<i32> = [28, 76, 38, 38, 66, 48, 48]
                .into_iter()
                .map(|w| scale_px(w, dpi))
                .collect();
            let client_right = scale_px(1280, dpi);
            let spans = layout_right_toolbar_pills(client_right, dpi, &simulated_cjk_widths);
            let gap = scale_px(6, dpi);
            let right_pad = scale_px(8, dpi);

            assert_eq!(spans.len(), simulated_cjk_widths.len());
            assert_eq!(spans[0].1, client_right - right_pad);

            for (idx, (&(left, right), &tw)) in
                spans.iter().zip(simulated_cjk_widths.iter()).enumerate()
            {
                let expected_w = toolbar_pill_width(tw, dpi);
                assert_eq!(right - left, expected_w);
                assert!(left > 0, "pill {idx} overflowed left edge at {dpi} DPI");
                if idx > 0 {
                    let prev_left = spans[idx - 1].0;
                    assert_eq!(
                        right + gap,
                        prev_left,
                        "pill {idx} overlapped previous pill at {dpi} DPI"
                    );
                }
            }
        }
    }

    #[test]
    fn viewer_playout_pacer_is_zero_tax_on_lan_paces_bursts_and_drops_stale_decoded_frames() {
        let mut pacer = AdaptivePlayoutPacer::new(60);
        let origin = Instant::now();

        // 1. Steady 60fps LAN/USB arrival: 0.0ms added latency (PresentNow).
        for idx in 0..8u64 {
            let t = origin + Duration::from_micros(idx * 16_667);
            let action = evaluate_viewer_playout_step(&mut pacer, idx * 16_667, t, t, origin, 0);
            assert_eq!(
                action,
                ViewerPlayoutAction::PresentNow,
                "clean LAN frame {idx} must present immediately"
            );
        }

        // 2. 5G burst fade: 3 frames stall 40ms then arrive back-to-back within 1ms -> pacer
        // schedules bounded pacing wait rather than collapsing the burst onto one display refresh.
        let burst_base = origin + Duration::from_micros(8 * 16_667 + 40_000);
        let a0 =
            evaluate_viewer_playout_step(&mut pacer, 8 * 16_667, burst_base, burst_base, origin, 2);
        let a1 = evaluate_viewer_playout_step(
            &mut pacer,
            9 * 16_667,
            burst_base + Duration::from_micros(500),
            burst_base + Duration::from_micros(500),
            origin,
            1,
        );
        match (a0, a1) {
            (ViewerPlayoutAction::WaitAndPresent(d), _)
            | (_, ViewerPlayoutAction::WaitAndPresent(d)) => {
                assert!(
                    d > Duration::ZERO && d <= Duration::from_millis(VIEWER_PLAYOUT_MAX_WAIT_MS)
                );
            }
            other => panic!("expected burst frame to be paced, got {other:?}"),
        }

        // 3. Stale already-decoded display frame with deep queue backlog (>2) and excessive age
        // is skipped cleanly (never touching undecoded reference frames).
        let stale_recv = burst_base;
        let stale_now = burst_base + Duration::from_millis(160);
        assert_eq!(
            evaluate_viewer_playout_step(&mut pacer, 10 * 16_667, stale_recv, stale_now, origin, 4),
            ViewerPlayoutAction::DropStaleDisplayFrame
        );

        // 4. Interruptible wait immediately cancels when Reset is signaled.
        let q = ViewerMediaQueue::new();
        q.send_reset();
        assert!(!q.wait_pacing_interruptible(Duration::from_millis(25)));
    }

    #[test]
    fn on_demand_pointer_timer_arms_only_while_pending_and_survives_early_ticks() {
        let mut timer = OnDemandPointerTimer::default();
        assert!(!timer.is_armed());

        // Immediate send never arms the timer.
        assert_eq!(timer.on_push_result(true), PointerTimerAction::NoChange);
        assert!(!timer.is_armed());

        // Coalesced move arms the timer once; subsequent coalesced moves don't re-arm.
        assert_eq!(timer.on_push_result(false), PointerTimerAction::Arm);
        assert!(timer.is_armed());
        assert_eq!(timer.on_push_result(false), PointerTimerAction::NoChange);

        // Early OS timer tick before coalescer deadline keeps timer armed.
        assert_eq!(timer.on_timer_tick(false), PointerTimerAction::NoChange);
        assert!(timer.is_armed());

        // Actual flush disarms the timer immediately.
        assert_eq!(timer.on_timer_tick(true), PointerTimerAction::Disarm);
        assert!(!timer.is_armed());

        // Clear/focus-loss disarms an armed timer.
        assert_eq!(timer.on_push_result(false), PointerTimerAction::Arm);
        assert_eq!(timer.on_flush_or_clear(), PointerTimerAction::Disarm);
        assert!(!timer.is_armed());
        assert_eq!(timer.on_flush_or_clear(), PointerTimerAction::NoChange);
    }

    #[test]
    fn scroll_phase_tracker_emits_began_changed_ended_lifecycle() {
        let mut tracker = ScrollPhaseTracker::default();
        let t0 = Instant::now();

        let p0 = tracker.on_wheel(0.4, 0.6, 0.0, 10.0, t0);
        assert_eq!(p0.op, FastInputOp::Scroll as u8);
        assert_eq!(p0.flags, FAST_SCROLL_FLAG_BEGAN);

        let p1 = tracker.on_wheel(0.4, 0.6, 0.0, 10.0, t0 + Duration::from_millis(30));
        assert_eq!(p1.flags, FAST_SCROLL_FLAG_CHANGED);

        let end = tracker
            .end_if_active()
            .expect("active scroll must emit Ended");
        assert_eq!(end.op, FastInputOp::Scroll as u8);
        assert_eq!(end.flags, FAST_SCROLL_FLAG_ENDED);
        assert_eq!(end.f2, 0.0);
        assert_eq!(end.f3, 0.0);
        assert!(tracker.end_if_active().is_none());

        // After idle timeout (>=120ms), the next wheel notch restarts with Began.
        let p2 = tracker.on_wheel(0.5, 0.5, -5.0, 0.0, t0 + Duration::from_millis(200));
        assert_eq!(p2.flags, FAST_SCROLL_FLAG_BEGAN);
        tracker.clear_without_emitting();
        assert!(tracker.end_if_active().is_none());
    }

    #[test]
    fn raw_mouse_capture_controller_requires_opt_in_releases_strictly_and_roundtrips_cumulative_deltas()
     {
        use vela_protocol::PointerDeltaCumTracker;

        assert!(is_raw_mouse_toggle_shortcut(
            u16::from(b'M'),
            true,
            true,
            false,
            false
        ));
        assert!(!is_raw_mouse_toggle_shortcut(
            u16::from(b'M'),
            true,
            false,
            false,
            false
        ));

        let mut ctl = RawMouseCaptureController::default();
        assert!(!ctl.is_opted_in());
        assert!(!ctl.is_active());

        // Cursor hiding NEVER hijacks the mouse without explicit opt-in.
        assert_eq!(
            ctl.on_remote_cursor_visibility(false, true),
            RawMouseTransition::NoChange
        );
        assert!(!ctl.is_active());
        assert!(ctl.on_relative_delta(5, -3).is_none());

        // Opting in while focused enters raw capture and emits lossless cumulative deltas.
        assert_eq!(ctl.toggle_opt_in(true), RawMouseTransition::Enter);
        assert!(ctl.is_opted_in());
        assert!(ctl.is_active());

        let mut host_tracker = PointerDeltaCumTracker::new();
        let pkt0 = ctl.on_relative_delta(3, 2).expect("raw delta 0");
        assert_eq!(
            pkt0.flags,
            POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
        );
        assert_eq!(pkt0.aux, 1);
        assert_eq!(host_tracker.resolve(&pkt0), Some((3.0, 2.0)));

        let pkt1 = ctl.on_relative_delta(12, -8).expect("raw delta 1");
        let pkt2 = ctl.on_relative_delta(-4, 15).expect("raw delta 2");
        assert_eq!(pkt1.aux, 2);
        assert_eq!(pkt2.aux, 3);
        // Simulate dropping pkt1 in flight: host cumulative tracker recovers total (12 - 4, -8 + 15) = (8, 7) from pkt2!
        assert_eq!(host_tracker.resolve(&pkt2), Some((8.0, 7.0)));
        // Late out-of-order pkt1 is cleanly rejected.
        assert_eq!(host_tracker.resolve(&pkt1), None);

        // Focus loss / Alt+Tab releases capture immediately while remembering opt-in and
        // preserving monotonic `seq`/cumulative baseline so re-entry never drops packets!
        assert_eq!(ctl.force_release(false), RawMouseTransition::Exit);
        assert!(!ctl.is_active());
        assert!(ctl.is_opted_in());
        assert!(ctl.on_relative_delta(3, 3).is_none());

        // Returning focus to a cursor-hidden FPS window re-engages cleanly with monotonic seq.
        assert_eq!(ctl.on_focus_gained(true), RawMouseTransition::Enter);
        assert!(ctl.is_active());
        let pkt3 = ctl
            .on_relative_delta(5, -2)
            .expect("raw delta after refocus");
        assert_eq!(pkt3.aux, 4);
        assert_eq!(host_tracker.resolve(&pkt3), Some((5.0, -2.0)));

        // Disconnect / slot switch strictly clears both active capture AND opt-in (and resets seq).
        assert_eq!(ctl.force_release(true), RawMouseTransition::Exit);
        assert!(!ctl.is_active());
        assert!(!ctl.is_opted_in());
    }

    #[test]
    fn file_receipts_are_bound_to_accepted_transfers_even_with_duplicate_names() {
        let mut state = ViewerFileTransferState::default();
        for id in [20, 21] {
            state.register_outgoing_offer(id, "report.pdf".into(), "report.pdf".into(), id);
            state.on_file_progress(id, id, id, true, "", false);
            assert!(
                state.banner.is_none(),
                "an unaccepted offer cannot be delivered"
            );
            assert!(state.on_file_response(id, true, "", false).is_some());
        }
        state.on_file_progress(20, 20, 20, false, "", false);
        assert!(
            state
                .banner
                .as_ref()
                .unwrap()
                .message
                .contains("unconfirmed")
        );
        assert!(state.banner.as_ref().unwrap().awaiting_receipt);
        state.on_file_progress(20, 20, 20, true, "", false);
        assert!(state.banner.as_ref().unwrap().message.contains("saved"));
        assert_eq!(state.active_transfer.as_ref().unwrap().transfer_id, 21);
        state.on_file_progress(20, 20, 20, true, "stale", false);
        assert!(!state.banner.as_ref().unwrap().is_error);
        state.on_file_progress(21, 21, 22, true, "", false);
        assert!(state.banner.as_ref().unwrap().is_error);
        state.reset_on_disconnect(false);
        assert!(state.banner.as_ref().unwrap().is_error);
        state.register_outgoing_offer(22, "old.bin".into(), "old.bin".into(), 8);
        state.on_file_response(22, true, "", false);
        state.on_file_progress(22, 8, 8, false, "", false);
        state.reset_on_disconnect(false);
        state.on_file_progress(22, 8, 8, true, "", false);
        assert!(
            state
                .banner
                .as_ref()
                .unwrap()
                .message
                .contains("unconfirmed")
        );
        state.on_incoming_offer(23, "blocked.bin", 8, "", false);
        state.accept_incoming_offer(23);
        state.on_file_progress(23, 8, 8, true, "", false);
        state.on_file_received(23, "blocked.bin", None, 8, "commit_failed", false);
        state.reset_on_disconnect(false);
        assert!(
            state
                .banner
                .as_ref()
                .unwrap()
                .message
                .contains("commit_failed")
        );
    }

    #[test]
    fn viewer_file_transfer_state_consent_progress_and_limits() {
        let mut state = ViewerFileTransferState::default();
        assert!(!state.has_visible_bar());

        // 1. Oversized (> 512 MiB) and 0-byte incoming offers are rejected immediately.
        let oversized = state
            .on_incoming_offer(
                10,
                "huge.bin",
                crate::session::file_transfer::MAX_INCOMING_FILE_BYTES + 1,
                &"aa".repeat(32),
                true,
            )
            .expect("oversized offer must be rejected");
        assert!(matches!(
            oversized,
            ControlMessage::FileResponse {
                transfer_id: 10,
                accepted: false,
                ..
            }
        ));
        assert!(state.banner.as_ref().is_some_and(|b| b.is_error));
        state.dismiss_banner();

        let empty = state
            .on_incoming_offer(11, "empty.txt", 0, &"bb".repeat(32), false)
            .expect("0-byte offer must be rejected");
        assert!(matches!(
            empty,
            ControlMessage::FileResponse {
                transfer_id: 11,
                accepted: false,
                ..
            }
        ));

        // 2. Valid offer with traversal characters is sanitized and queued for explicit consent.
        assert!(
            state
                .on_incoming_offer(42, "../../secret/report.pdf", 4096, &"CC".repeat(32), true)
                .is_none()
        );
        assert!(state.has_visible_bar());
        let front = state.front_incoming_offer().expect("queued offer");
        assert_eq!(front.transfer_id, 42);
        assert_eq!(front.filename, "report.pdf");
        assert_eq!(front.expected_sha256, "cc".repeat(32));

        // 3. Declining a queued offer emits FileResponse(accepted=false).
        assert!(
            state
                .on_incoming_offer(43, "notes.txt", 128, &"dd".repeat(32), false)
                .is_none()
        );
        let decline = state
            .decline_incoming_offer(43)
            .expect("decline must emit FileResponse");
        assert!(matches!(
            decline,
            ControlMessage::FileResponse {
                transfer_id: 43,
                accepted: false,
                ..
            }
        ));

        // 4. Accepting offer #42 authorizes it and transitions active_transfer to Receiving.
        let accepted = state
            .accept_incoming_offer(42)
            .expect("accept should return PendingFileOffer");
        assert_eq!(accepted.filename, "report.pdf");
        assert_eq!(accepted.size_bytes, 4096);
        assert_eq!(
            state.active_transfer.as_ref().map(|a| a.direction),
            Some(FileTransferDirection::Receiving)
        );

        state.on_file_progress(42, 4096, 4096, true, "", false);
        assert!(state.accepted_incoming.contains_key(&42));
        assert!(state.banner.is_none());
        // 5. Completing receipt with a saved path clears active_transfer and sets a revealable banner.
        let saved = std::path::PathBuf::from("/tmp/Downloads/report.pdf");
        state.on_file_received(42, "report.pdf", Some(saved.clone()), 4096, "", false);
        assert!(state.active_transfer.is_none());
        let banner = state.banner.as_ref().expect("completion banner");
        assert!(!banner.is_error);
        assert_eq!(banner.saved_path.as_ref(), Some(&saved));

        // 6. Outbound offer -> FileResponse(accepted=true) -> FileProgress(done=true).
        let tid = state.allocate_transfer_id();
        state.register_outgoing_offer(
            tid,
            std::path::PathBuf::from("/tmp/send.bin"),
            "send.bin".into(),
            2048,
        );
        let started = state
            .on_file_response(tid, true, "", false)
            .expect("accepted response should return pending outbound file");
        assert_eq!(started.transfer_id, tid);
        state.on_file_progress(tid, 1024, 2048, false, "", false);
        assert_eq!(
            state.active_transfer.as_ref().map(|a| a.bytes_done),
            Some(1024)
        );
        state.on_file_progress(tid, 2048, 2048, true, "", false);
        assert!(state.active_transfer.is_none());
        assert!(state.banner.as_ref().is_some_and(|b| !b.is_error));

        // 7. Outbound offer rejected by peer sets error banner and returns None.
        let tid2 = state.allocate_transfer_id();
        state.register_outgoing_offer(
            tid2,
            std::path::PathBuf::from("/tmp/blocked.bin"),
            "blocked.bin".into(),
            512,
        );
        assert!(
            state
                .on_file_response(tid2, false, "user_declined", true)
                .is_none()
        );
        assert!(state.active_transfer.is_none());
        assert!(state.banner.as_ref().is_some_and(|b| b.is_error));

        // 8. Dismissed errors stay dismissed after disconnect.
        state.dismiss_banner();
        state.reset_on_disconnect(false);
        assert!(!state.has_visible_bar());
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn responsive_toolbar_layout_promotes_and_overflows_cleanly_and_never_crushes_center_banner_across_dpis()
     {
        let all_secondary_kinds = [
            ToolbarRightControlKind::RawMouse,
            ToolbarRightControlKind::Clipboard,
            ToolbarRightControlKind::SendFile,
            ToolbarRightControlKind::DisplayMode,
            ToolbarRightControlKind::RefreshRate,
        ];

        for dpi in [96u32, 120, 144, 192] {
            let pad = scale_px(8, dpi);
            let gap = scale_px(6, dpi);
            let primary = [
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::Disconnect,
                    pill_width: toolbar_pill_width(scale_px(28, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::More,
                    pill_width: toolbar_pill_width(scale_px(34, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::ToggleFullScreen,
                    pill_width: toolbar_pill_width(scale_px(56, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::ToggleAudio,
                    pill_width: toolbar_pill_width(scale_px(38, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::DisplayTarget,
                    pill_width: toolbar_pill_width(scale_px(50, dpi), dpi),
                },
            ];
            let secondary = [
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::RawMouse,
                    pill_width: toolbar_pill_width(scale_px(54, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::Clipboard,
                    pill_width: toolbar_pill_width(scale_px(40, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::SendFile,
                    pill_width: toolbar_pill_width(scale_px(40, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::DisplayMode,
                    pill_width: toolbar_pill_width(scale_px(50, dpi), dpi),
                },
                ToolbarControlCandidate {
                    kind: ToolbarRightControlKind::RefreshRate,
                    pill_width: toolbar_pill_width(scale_px(54, dpi), dpi),
                },
            ];

            for tab_count in 1..=4usize {
                let active_idx = tab_count - 1;
                let tabs: Vec<ToolbarTabSpec> = (0..tab_count)
                    .map(|idx| ToolbarTabSpec {
                        index: idx,
                        is_active: idx == active_idx,
                        full_width: if tab_count > 1 {
                            scale_px(158, dpi)
                        } else {
                            scale_px(136, dpi)
                        },
                        compact_width: scale_px(96, dpi),
                        min_width: scale_px(68, dpi),
                    })
                    .collect();
                let show_add = tab_count < 4;

                // Sweep across wide (1920 logical), default (1280 logical), medium (960 logical),
                // 1280px physical @ high DPI (e.g. 640 logical @ 200%), min restored (480 logical),
                // and pathological ultra-narrow (340 logical).
                for logical_w in [1920, 1440, 1280, 960, 800, 640, 480, 340] {
                    let client_w = scale_px(logical_w, dpi);
                    let plan = plan_viewer_toolbar_layout(
                        client_w, dpi, &tabs, show_add, true, &primary, &secondary,
                    );

                    // 1. Active tab is ALWAYS kept visible inline.
                    assert!(
                        plan.visible_tabs.iter().any(|t| t.index == active_idx),
                        "active tab {active_idx} missing at logical_w={logical_w}, dpi={dpi}"
                    );
                    assert_eq!(
                        plan.visible_tabs.len() + plan.overflow_tab_indices.len(),
                        tab_count,
                        "tabs must partition cleanly between visible and overflow"
                    );

                    // 2. Single-host tab NEVER renders shortcut badge; multi-host renders Full on wide.
                    if tab_count == 1 {
                        assert_eq!(plan.visible_tabs[0].badge_mode, TabBadgeMode::None);
                    } else if logical_w >= 1440 {
                        assert_eq!(plan.visible_tabs.len(), tab_count);
                        assert!(
                            plan.visible_tabs
                                .iter()
                                .all(|t| t.badge_mode == TabBadgeMode::Full),
                            "multi-host tabs on wide window must show Full Ctrl+Alt+1..4 badges"
                        );
                    }

                    // 3. Center status / lock banner is NEVER silently crushed to 0px!
                    let center_w = plan.center_span.1 - plan.center_span.0;
                    assert!(
                        center_w >= scale_px(48, dpi),
                        "center status crushed to {center_w}px at logical_w={logical_w}, dpi={dpi}, tabs={tab_count}"
                    );
                    if logical_w >= 480 {
                        assert!(
                            center_w >= scale_px(76, dpi),
                            "desktop viewport center status too narrow ({center_w}px) at logical_w={logical_w}, dpi={dpi}, tabs={tab_count}"
                        );
                    }

                    // 4. Strictly non-overlapping geometry across left tabs, '+', center, and right pills.
                    for (i, t) in plan.visible_tabs.iter().enumerate() {
                        assert!(t.left >= pad && t.right > t.left);
                        if i > 0 {
                            assert_eq!(plan.visible_tabs[i - 1].right + gap, t.left);
                        }
                    }
                    if let Some((al, ar)) = plan.add_host_span {
                        assert!(ar > al);
                        if let Some(last_tab) = plan.visible_tabs.last() {
                            assert_eq!(last_tab.right + gap, al);
                        }
                        assert_eq!(ar, plan.center_span.0);
                    } else if let Some(last_tab) = plan.visible_tabs.last() {
                        assert_eq!(last_tab.right, plan.center_span.0);
                    }

                    assert!(!plan.inline_right.is_empty());
                    assert_eq!(plan.inline_right[0].right, client_w - pad);
                    assert_eq!(
                        plan.inline_right[0].kind,
                        ToolbarRightControlKind::Disconnect
                    );
                    assert_eq!(plan.inline_right[1].kind, ToolbarRightControlKind::More);
                    assert_eq!(
                        plan.inline_right[2].kind,
                        ToolbarRightControlKind::ToggleFullScreen
                    );
                    for (i, c) in plan.inline_right.iter().enumerate() {
                        assert!(c.right > c.left);
                        if i > 0 {
                            assert_eq!(c.right + gap, plan.inline_right[i - 1].left);
                        }
                    }
                    assert_eq!(plan.inline_right.last().unwrap().left, plan.center_span.1);

                    // 5. Partition completeness: every secondary control is inline XOR overflowed.
                    for kind in all_secondary_kinds {
                        let in_inline = plan.inline_right.iter().filter(|c| c.kind == kind).count();
                        let in_overflow = plan
                            .overflow_controls
                            .iter()
                            .filter(|&&k| k == kind)
                            .count();
                        assert_eq!(
                            in_inline + in_overflow,
                            1,
                            "control {kind:?} must appear exactly once across inline+overflow (logical_w={logical_w}, dpi={dpi})"
                        );
                    }

                    // 6. Wide 1920-logical-px toolbar promotes ALL secondary controls inline;
                    //    tight 640-logical-px 4-tab toolbar overflows secondary controls cleanly.
                    if logical_w == 1920 && tab_count <= 3 {
                        assert!(
                            plan.overflow_controls.is_empty(),
                            "all secondary controls must promote inline on 1920px wide window"
                        );
                    }
                    if logical_w == 640 && tab_count == 4 {
                        assert_eq!(
                            plan.overflow_controls.len(),
                            all_secondary_kinds.len(),
                            "all secondary controls must overflow cleanly on 640-logical-px 4-tab window"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn more_popup_menu_surfaces_overflow_controls_dual_fullscreen_hotkeys_and_send_to_remote() {
        let tabs = vec![
            ViewerMoreMenuTabItem {
                label: "Win · Office".into(),
                is_active: true,
            },
            ViewerMoreMenuTabItem {
                label: "Mac · Studio".into(),
                is_active: false,
            },
        ];
        let overflow = vec![
            ToolbarRightControlKind::RawMouse,
            ToolbarRightControlKind::Clipboard,
            ToolbarRightControlKind::SendFile,
            ToolbarRightControlKind::DisplayMode,
            ToolbarRightControlKind::RefreshRate,
        ];

        // 1. Windows remote host, FPS mouse active, tabs overflowed (Chinese).
        let zh_items = build_viewer_more_menu_items(&ViewerMoreMenuContext {
            zh: true,
            tabs: &tabs,
            has_overflow_tabs: true,
            add_host_overflowed: true,
            overflow_controls: &overflow,
            has_active_slot: true,
            is_connected: true,
            is_fullscreen: false,
            raw_mouse_opted_in: true,
            raw_mouse_active: true,
            clipboard_sync_enabled: true,
            audio_enabled: true,
            has_display_targets: true,
            display_target_label: "虚拟副屏",
            display_mode_label: "匹配本机",
            refresh_rate_label: "自动 120Hz",
            remote_host_os: "windows",
        });

        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id, label, checked: true, enabled: true }
                if *id == ID_MORE_SWITCH_TAB_BASE && label == "Win · Office\tCtrl+Alt+1"
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id, label, checked: false, enabled: true }
                if *id == ID_MORE_SWITCH_TAB_BASE + 1 && label == "Mac · Studio\tCtrl+Alt+2"
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_ADD_HOST, label, enabled: true, .. }
                if label.contains("其他电脑")
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_TOGGLE_RAW_MOUSE, label, checked: true, enabled: true }
                if label.contains("释放 FPS 相对鼠标") && label.contains("Ctrl+Alt+M")
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_TOGGLE_FULLSCREEN, label, checked: false, enabled: true }
                if label.contains("F11 / Ctrl+Alt+F")
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_SEND_REMOTE_F11, label, enabled: true, .. }
                if label == "发送 F11 到远程"
        )));
        assert!(zh_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_SEND_REMOTE_CAD, label, enabled: true, .. }
                if label == "发送 Ctrl+Alt+Del 到远程"
        )));

        // 2. macOS remote host, fullscreen active, zero overflowed controls (English):
        //    Ctrl+Alt+Del is omitted for macOS, Send F11 + F11/Ctrl+Alt+F + tab shortcut hint remain.
        let en_items = build_viewer_more_menu_items(&ViewerMoreMenuContext {
            zh: false,
            tabs: &tabs,
            has_overflow_tabs: false,
            add_host_overflowed: false,
            overflow_controls: &[],
            has_active_slot: true,
            is_connected: true,
            is_fullscreen: true,
            raw_mouse_opted_in: false,
            raw_mouse_active: false,
            clipboard_sync_enabled: true,
            audio_enabled: false,
            has_display_targets: true,
            display_target_label: "Primary",
            display_mode_label: "Auto",
            refresh_rate_label: "Auto 60Hz",
            remote_host_os: "macos",
        });

        assert!(en_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_TOGGLE_FULLSCREEN, label, checked: true, enabled: true }
                if label == "Exit Fullscreen\tF11 / Ctrl+Alt+F"
        )));
        assert!(en_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: 0, label, enabled: false, .. }
                if label.contains("Ctrl+Alt+1..2") && label.contains("Ctrl+Alt+Tab")
        )));
        assert!(en_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item { id: ID_MORE_SEND_REMOTE_F11, label, enabled: true, .. }
                if label == "Send F11 to Remote"
        )));
        assert!(!en_items.iter().any(|it| matches!(
            it,
            ViewerMoreMenuEntry::Item {
                id: ID_MORE_SEND_REMOTE_CAD,
                ..
            }
        )));
    }

    #[test]
    fn build_remote_f11_messages_roundtrips_cleanly_to_vk_f11() {
        use crate::keymap::{mac_keycode_to_vk, vk};

        let msgs = build_remote_f11_messages();
        match (&msgs[0], &msgs[1]) {
            (
                ControlMessage::Input(InputEvent::Key {
                    mac_keycode: down_code,
                    modifiers: down_mods,
                    down: true,
                }),
                ControlMessage::Input(InputEvent::Key {
                    mac_keycode: up_code,
                    modifiers: up_mods,
                    down: false,
                }),
            ) => {
                assert_eq!(*down_code, 103);
                assert_eq!(*up_code, 103);
                assert_eq!(*down_mods, 0);
                assert_eq!(*up_mods, 0);
                assert_eq!(mac_keycode_to_vk(*down_code), Some(vk::F11));
            }
            other => panic!("unexpected remote F11 messages: {other:?}"),
        }
    }
}
