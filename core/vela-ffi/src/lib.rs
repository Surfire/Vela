//! C-ABI (macOS Swift Host) and Android JNI bridge over `vela-transport`.
//!
//! Safety guarantees (v0.5):
//! - Opaque handles are non-zero sequential IDs backed by thread-safe `LazyLock<RwLock<HashMap>>`
//!   handle tables (`Arc`-cloned under brief read locks) — zero raw-pointer UAF or double-free.
//! - Every `extern "C"` boundary is wrapped in `std::panic::catch_unwind` and every `Mutex`/`RwLock`
//!   uses poison-safe recovery (`.unwrap_or_else(|e| e.into_inner())`).
//! - Per-session bounded ordered FIFO `mpsc` pumps (`control_tx`, `audio_tx`, `video_tx`,
//!   `still_tx`, `cursor_tx`) replace per-message `rt.spawn` calls.

#[allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
mod android_aaudio;
#[cfg(target_os = "android")]
mod android_jni;
mod android_ndk_codec;

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, RwLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use tokio::runtime::Runtime;
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AssetFrameHeader, AssetKind, AudioCodec, AudioFrameHeader, ControlMessage, CursorUpdateHeader,
    FastInputOp, FastInputPacket, GAMEPAD_FLAG_RELIABLE_EDGE, POINTER_DELTA_FLAG_CUMULATIVE,
    POINTER_DELTA_FLAG_RAW_RELATIVE, StillFormat, StillFrameHeader, VideoCodec, VideoFrameHeader,
    unpack_gamepad_triggers,
};
use vela_transport::rtc::VideoTransportMode;
use vela_transport::{
    ABR_DEFAULT_MAX_FPS, ABR_DEFAULT_MAX_KBPS, AbrAction, ClientPermissionTier,
    MAX_AUDIO_FRAME_BYTES, MAX_BINARY_ASSET_BYTES, MAX_CURSOR_IMAGE_BYTES, MAX_INCOMING_FILE_BYTES,
    ReceivedMedia, TransportStatsSample, UsbTransportPriority, VelaServer, VelaSession,
    connect_race_with_p2p_and_usb,
};

/// Reserved capacity at the tail of the 256-slot client `fast_input_tx` channel kept exclusively
/// for non-coalescable / reliable-edge packets (stick releases to zero, neutral resets, button
/// transitions, stylus lift, scroll) so high-rate 120Hz motion under cellular congestion can never
/// starve a release packet.
pub(crate) const FAST_INPUT_RELIABLE_RESERVE: usize = 32;

/// Returns `true` when `pkt` is continuous coalescable motion that may safely shed under severe
/// queue saturation to preserve [`FAST_INPUT_RELIABLE_RESERVE`] slots for reliable edges.
pub(crate) fn is_coalescable_fast_input(pkt: &FastInputPacket) -> bool {
    match pkt.op_kind() {
        Ok(FastInputOp::PointerMove) => true,
        Ok(FastInputOp::GamepadState) => {
            if (pkt.flags & GAMEPAD_FLAG_RELIABLE_EDGE) != 0 {
                return false;
            }
            let (lt, rt) = unpack_gamepad_triggers(pkt.f4);
            let is_neutral = pkt.aux == 0
                && pkt.f0 == 0.0
                && pkt.f1 == 0.0
                && pkt.f2 == 0.0
                && pkt.f3 == 0.0
                && lt == 0
                && rt == 0;
            // Any non-neutral, non-reliable-edge analog motion is coalescable and sheds once
            // only the reliable-edge reserve remains; neutral resets & reliable edges never shed.
            !is_neutral
        }
        _ => false,
    }
}

struct FastInputQueueInner {
    queue: VecDeque<FastInputPacket>,
    overflow_pointer_delta: Option<FastInputPacket>,
    capacity: usize,
    sender_closed: bool,
    receiver_closed: bool,
    pointer_delta_cum_x: f64,
    pointer_delta_cum_y: f64,
    pointer_delta_seq: u16,
    last_pointer_delta_seq: Option<u16>,
    /// Monotonic logical index of `queue.front()`, incremented on every `pop_front()`.
    head_seq: u64,
    /// O(1) logical index of the most recent queued `PointerDelta` for each
    /// `POINTER_DELTA_FLAG_RAW_RELATIVE` mode (`0 = desktop`, `1 = raw relative`).
    last_pointer_delta_idx: [Option<u64>; 2],
}

impl FastInputQueueInner {
    #[inline]
    fn pointer_delta_mode(flags: u8) -> usize {
        usize::from((flags & POINTER_DELTA_FLAG_RAW_RELATIVE) != 0)
    }

    #[inline]
    fn push_queue_back(&mut self, pkt: FastInputPacket) {
        let logical_idx = self.head_seq.wrapping_add(self.queue.len() as u64);
        if pkt.op == FastInputOp::PointerDelta as u8 {
            self.last_pointer_delta_idx[Self::pointer_delta_mode(pkt.flags)] = Some(logical_idx);
        }
        self.queue.push_back(pkt);
    }

    #[inline]
    fn pop_queue_front(&mut self) -> Option<FastInputPacket> {
        let pkt = self.queue.pop_front()?;
        let popped_idx = self.head_seq;
        self.head_seq = self.head_seq.wrapping_add(1);
        for slot in &mut self.last_pointer_delta_idx {
            if *slot == Some(popped_idx) {
                *slot = None;
            }
        }
        Some(pkt)
    }

    #[inline]
    fn last_pointer_delta_mut(&mut self, flags: u8) -> Option<&mut FastInputPacket> {
        let mode = Self::pointer_delta_mode(flags);
        let logical_idx = self.last_pointer_delta_idx[mode]?;
        let offset = logical_idx.wrapping_sub(self.head_seq) as usize;
        if offset >= self.queue.len() {
            self.last_pointer_delta_idx[mode] = None;
            return None;
        }
        let slot = &mut self.queue[offset];
        if slot.op == FastInputOp::PointerDelta as u8
            && (slot.flags & POINTER_DELTA_FLAG_RAW_RELATIVE)
                == (flags & POINTER_DELTA_FLAG_RAW_RELATIVE)
        {
            Some(slot)
        } else {
            self.last_pointer_delta_idx[mode] = None;
            None
        }
    }
}

struct FastInputQueueShared {
    inner: Mutex<FastInputQueueInner>,
    notify: Notify,
}

/// Client-side fast-input sender with:
/// - Automatic monotonic cumulative `(cum_dx, cum_dy)` + `POINTER_DELTA_FLAG_CUMULATIVE` stamping
///   on every `FastInputOp::PointerDelta` (preserving caller's `POINTER_DELTA_FLAG_RAW_RELATIVE`
///   and strictly advancing `aux` / `input_echo_seq`).
/// - Lossless O(1) `PointerDelta` coalescing when the queue reaches the reliable-edge reserve
///   boundary, returning `true` so callers never drop displacement or fall back to Stream 0 JSON!
/// - Reserved [`FAST_INPUT_RELIABLE_RESERVE`] slots protected for reliable button/stick-release edges.
pub(crate) struct FastInputSender {
    shared: Arc<FastInputQueueShared>,
}

pub(crate) struct FastInputReceiver {
    shared: Arc<FastInputQueueShared>,
}

pub(crate) fn fast_input_channel(capacity: usize) -> (FastInputSender, FastInputReceiver) {
    let cap = capacity.max(FAST_INPUT_RELIABLE_RESERVE + 1);
    let shared = Arc::new(FastInputQueueShared {
        inner: Mutex::new(FastInputQueueInner {
            queue: VecDeque::with_capacity(cap.min(256)),
            overflow_pointer_delta: None,
            capacity: cap,
            sender_closed: false,
            receiver_closed: false,
            pointer_delta_cum_x: 0.0,
            pointer_delta_cum_y: 0.0,
            pointer_delta_seq: 0,
            last_pointer_delta_seq: None,
            head_seq: 0,
            last_pointer_delta_idx: [None, None],
        }),
        notify: Notify::new(),
    });
    (
        FastInputSender {
            shared: shared.clone(),
        },
        FastInputReceiver { shared },
    )
}

impl FastInputSender {
    fn next_pointer_delta_seq(inner: &mut FastInputQueueInner, caller_aux: u16) -> u16 {
        let seq = if caller_aux != 0 && inner.last_pointer_delta_seq != Some(caller_aux) {
            inner.pointer_delta_seq = caller_aux;
            caller_aux
        } else {
            let mut next = inner.pointer_delta_seq.wrapping_add(1);
            if next == 0 {
                next = 1;
            }
            inner.pointer_delta_seq = next;
            next
        };
        inner.last_pointer_delta_seq = Some(seq);
        seq
    }

    fn coalesce_pointer_delta(dst: &mut FastInputPacket, incoming: &FastInputPacket) {
        dst.f0 += incoming.f0;
        dst.f1 += incoming.f1;
        dst.f2 = incoming.f2;
        dst.f3 = incoming.f3;
        dst.aux = incoming.aux;
        dst.flags = incoming.flags;
    }

    fn stamp_pointer_delta_locked(inner: &mut FastInputQueueInner, pkt: &mut FastInputPacket) {
        if pkt.op != FastInputOp::PointerDelta as u8 {
            return;
        }
        let dx = if pkt.f0.is_finite() { pkt.f0 } else { 0.0 };
        let dy = if pkt.f1.is_finite() { pkt.f1 } else { 0.0 };
        inner.pointer_delta_cum_x += f64::from(dx);
        inner.pointer_delta_cum_y += f64::from(dy);
        let seq = Self::next_pointer_delta_seq(inner, pkt.aux);
        pkt.flags = (pkt.flags & POINTER_DELTA_FLAG_RAW_RELATIVE)
            | POINTER_DELTA_FLAG_CUMULATIVE
            | (pkt.flags & !(POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE));
        pkt.aux = seq;
        pkt.f0 = dx;
        pkt.f1 = dy;
        pkt.f2 = inner.pointer_delta_cum_x as f32;
        pkt.f3 = inner.pointer_delta_cum_y as f32;
    }

    fn enqueue_stamped_locked(inner: &mut FastInputQueueInner, pkt: FastInputPacket) -> bool {
        let coalescable_limit = inner.capacity.saturating_sub(FAST_INPUT_RELIABLE_RESERVE);

        // Flush any previously overflow-coalesced PointerDelta into FIFO order as soon as space opens.
        if inner.queue.len() < coalescable_limit
            && let Some(pending) = inner.overflow_pointer_delta.take()
        {
            inner.push_queue_back(pending);
        }

        if pkt.op == FastInputOp::PointerDelta as u8 {
            // If an overflow PointerDelta is still pending, coalesce directly into it so
            // PointerDelta sequence numbers stay strictly monotonic.
            if let Some(ref mut pending) = inner.overflow_pointer_delta {
                Self::coalesce_pointer_delta(pending, &pkt);
                return true;
            }

            if inner.queue.len() < coalescable_limit {
                inner.push_queue_back(pkt);
            } else if let Some(last_pd) = inner.last_pointer_delta_mut(pkt.flags) {
                Self::coalesce_pointer_delta(last_pd, &pkt);
            } else {
                inner.overflow_pointer_delta = Some(pkt);
            }
            return true;
        }

        if is_coalescable_fast_input(&pkt) && inner.queue.len() >= coalescable_limit {
            return false;
        }
        if inner.queue.len() >= inner.capacity {
            return false;
        }
        inner.push_queue_back(pkt);
        true
    }

    #[cfg(test)]
    pub(crate) fn enqueue(&self, mut pkt: FastInputPacket) -> bool {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.receiver_closed {
            return false;
        }
        Self::stamp_pointer_delta_locked(&mut inner, &mut pkt);
        let ok = Self::enqueue_stamped_locked(&mut inner, pkt);
        drop(inner);
        if ok {
            self.shared.notify.notify_one();
        }
        ok
    }

    /// Attempts a non-blocking lock-free `0x15` datagram send directly on the caller thread
    /// whenever the fallback queue is empty (preserving strict FIFO ordering and monotonic
    /// cumulative `PointerDelta` stamping with zero Tokio pump hop). Falls back to
    /// [`FastInputQueueShared`] when the queue is non-empty or `try_direct` returns `Ok(false)`
    /// (reliable `0x05` edge or full datagram send space).
    pub(crate) fn send_or_enqueue<E, F>(&self, mut pkt: FastInputPacket, try_direct: F) -> bool
    where
        F: FnOnce(FastInputPacket) -> Result<bool, E>,
    {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.receiver_closed {
            return false;
        }
        Self::stamp_pointer_delta_locked(&mut inner, &mut pkt);
        if inner.queue.is_empty() && inner.overflow_pointer_delta.is_none() {
            match try_direct(pkt) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(_) => return false,
            }
        }
        let ok = Self::enqueue_stamped_locked(&mut inner, pkt);
        drop(inner);
        if ok {
            self.shared.notify.notify_one();
        }
        ok
    }
}

impl Drop for FastInputSender {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sender_closed = true;
        drop(inner);
        self.shared.notify.notify_waiters();
    }
}

impl FastInputReceiver {
    fn pop_locked(inner: &mut FastInputQueueInner) -> Option<FastInputPacket> {
        if let Some(pkt) = inner.pop_queue_front() {
            let coalescable_limit = inner.capacity.saturating_sub(FAST_INPUT_RELIABLE_RESERVE);
            if inner.queue.len() < coalescable_limit
                && let Some(pending) = inner.overflow_pointer_delta.take()
            {
                inner.push_queue_back(pending);
            }
            return Some(pkt);
        }
        inner.overflow_pointer_delta.take()
    }

    pub(crate) async fn recv(&mut self) -> Option<FastInputPacket> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            // Register waiter BEFORE inspecting `sender_closed` so `notify_waiters()` on
            // `Drop for FastInputSender` can never fire into an unregistered future.
            notified.as_mut().enable();
            {
                let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pkt) = Self::pop_locked(&mut inner) {
                    return Some(pkt);
                }
                if inner.sender_closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Option<FastInputPacket> {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::pop_locked(&mut inner)
    }
}

impl Drop for FastInputReceiver {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.receiver_closed = true;
    }
}

#[cfg(test)]
pub(crate) fn enqueue_fast_input(tx: &FastInputSender, pkt: FastInputPacket) -> bool {
    tx.enqueue(pkt)
}

/// Maps an FFI/JNI integer USB transport mode code to [`UsbTransportPriority`]:
/// - `0` => [`UsbTransportPriority::PreferUsb`] (default)
/// - `1` => [`UsbTransportPriority::UsbOnly`]
/// - `2` => [`UsbTransportPriority::PreferLan`]
/// - any other value => [`UsbTransportPriority::PreferUsb`]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn parse_usb_transport_priority(code: i32) -> UsbTransportPriority {
    match code {
        0 => UsbTransportPriority::PreferUsb,
        1 => UsbTransportPriority::UsbOnly,
        2 => UsbTransportPriority::PreferLan,
        _ => UsbTransportPriority::PreferUsb,
    }
}

pub const VELA_EVENT_CLIENT_CONNECTED: u32 = 1;
pub const VELA_EVENT_CLIENT_DISCONNECTED: u32 = 2;
pub const VELA_EVENT_CONTROL_JSON: u32 = 3;
pub const VELA_EVENT_ABR_UPDATE: u32 = 4;
pub const VELA_EVENT_REQUEST_KEYFRAME: u32 = 5;
pub const VELA_EVENT_FILE_RECEIVED: u32 = 6;
pub const VELA_EVENT_FAST_INPUT: u32 = 7;
pub const VELA_EVENT_CLIENT_AUDIO: u32 = 8;
pub const VELA_EVENT_BINARY_ASSET: u32 = 9;
pub const VELA_EVENT_TRANSPORT_DIAGNOSTIC: u32 = 10;

pub const VELA_CLIENT_EVENT_CONNECTED: u32 = 1;
pub const VELA_CLIENT_EVENT_DISCONNECTED: u32 = 2;
pub const VELA_CLIENT_EVENT_CONTROL_JSON: u32 = 3;
pub const VELA_CLIENT_EVENT_VIDEO_FRAME: u32 = 4;
pub const VELA_CLIENT_EVENT_STILL_FRAME: u32 = 5;
pub const VELA_CLIENT_EVENT_AUDIO_FRAME: u32 = 6;
pub const VELA_CLIENT_EVENT_CURSOR_UPDATE: u32 = 7;
pub const VELA_CLIENT_EVENT_BINARY_ASSET: u32 = 8;

/// Status codes returned by `vela_server_send_video_ex` so hosts distinguish transient
/// queue backpressure from disconnect without copying payloads into a full queue.
pub const VELA_SEND_OK: i32 = 0;
pub const VELA_SEND_QUEUE_FULL: i32 = 1;
pub const VELA_SEND_DISCONNECTED: i32 = 2;
pub const VELA_SEND_INVALID_ARG: i32 = 3;

pub type VelaHostEventCallbackFn =
    extern "C" fn(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize);
pub type VelaHostEventCallback = Option<VelaHostEventCallbackFn>;

pub type VelaClientEventCallbackFn =
    extern "C" fn(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize);
pub type VelaClientEventCallback = Option<VelaClientEventCallbackFn>;

/// Zero-concat split-slice video callback passing decoded `VideoFrameHeader` fields by value
/// alongside a direct borrowed slice into the incoming Annex-B payload bytes.
pub type VelaClientVideoSplitCallbackFn = extern "C" fn(
    userdata: *mut c_void,
    gop_id: u32,
    frame_id: u32,
    pts_us: u64,
    width: u16,
    height: u16,
    codec: u8,
    flags: u8,
    payload: *const u8,
    payload_len: usize,
);
pub type VelaClientVideoSplitCallback = Option<VelaClientVideoSplitCallbackFn>;

/// Opaque C handle type. Actual values are sequential non-zero IDs stored in `SERVER_HANDLES`,
/// NEVER dereferenced as raw pointers.
#[repr(C)]
pub struct VelaServerHandle {
    _private: [u8; 0],
}

/// Opaque C handle type for desktop/cross-platform client sessions. Actual values are sequential
/// non-zero IDs stored in `CLIENT_C_HANDLES`, NEVER dereferenced as raw pointers.
#[repr(C)]
pub struct VelaClientHandle {
    _private: [u8; 0],
}

fn ffi_guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}

fn copy_c_string(src: &str, out_buf: *mut c_char, out_len: usize) -> usize {
    if out_buf.is_null() || out_len == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    let n = bytes.len().min(out_len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), n);
        *out_buf.add(n) = 0;
    }
    n
}

/// Wrapper around `tokio::runtime::Runtime` that shuts down deterministically with a bounded
/// timeout whenever invoked from a non-Tokio thread or a *different* Tokio runtime (via a short
/// helper OS thread), falling back to `shutdown_background()` ONLY when invoked re-entrantly from
/// one of its own worker threads.
pub(crate) struct SafeRuntime {
    rt: RwLock<Option<Runtime>>,
    rt_id: tokio::runtime::Id,
}

impl SafeRuntime {
    pub(crate) fn new(rt: Runtime) -> Self {
        let rt_id = rt.handle().id();
        Self {
            rt: RwLock::new(Some(rt)),
            rt_id,
        }
    }

    pub(crate) fn handle(&self) -> Option<tokio::runtime::Handle> {
        self.rt
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|rt| rt.handle().clone())
    }

    pub(crate) fn shutdown(&self) {
        let rt = self.rt.write().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(rt) = rt {
            match tokio::runtime::Handle::try_current() {
                Err(_) => {
                    rt.shutdown_timeout(Duration::from_millis(250));
                }
                Ok(curr) if curr.id() == self.rt_id => {
                    rt.shutdown_background();
                }
                Ok(_) => {
                    // Called from a different Tokio runtime: offload `shutdown_timeout` to a
                    // brief helper OS thread so we wait deterministically without triggering
                    // Tokio's nested-runtime drop panic.
                    let slot = Arc::new(Mutex::new(Some(rt)));
                    let slot_bg = slot.clone();
                    match std::thread::Builder::new()
                        .name("vela-rt-shutdown".into())
                        .spawn(move || {
                            if let Some(rt) =
                                slot_bg.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                rt.shutdown_timeout(Duration::from_millis(250));
                            }
                        }) {
                        Ok(jh) => {
                            let _ = jh.join();
                        }
                        Err(_) => {
                            if let Some(rt) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                rt.shutdown_background();
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Drop for SafeRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

thread_local! {
    /// Zero-allocation single-slot fast TLS depth cache `(barrier_key, depth)` for the 99.99%
    /// single-barrier case; spills to `CALLBACK_BARRIER_OVERFLOW` only if a single thread nests
    /// two distinct `CallbackBarrier` instances simultaneously.
    static CALLBACK_BARRIER_FAST_DEPTH: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
    static CALLBACK_BARRIER_OVERFLOW_LEN: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static CALLBACK_BARRIER_OVERFLOW: std::cell::RefCell<Vec<(usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Unified, lock-free-hot-path, deadlock-free callback drain barrier shared by C-ABI (`lib.rs`)
/// and Android JNI (`android_jni.rs`).
///
/// Guarantees:
/// - Hot-path `run()` performs a single `AtomicUsize::fetch_add` on entry and `fetch_sub` on exit
///   with ZERO mutex or condvar operations unless `STOPPED_BIT` has been set.
/// - Once `mark_stopped()` returns, no new callback invocation can begin (strict `AcqRel`
///   linearization on the single atomic `state` word).
/// - `drain()` blocks deterministically until every sibling thread currently executing a callback
///   on this barrier has exited, even when called from a Tokio worker thread or re-entrantly from
///   inside a callback on this barrier.
/// - Panics unwinding out of a callback still release the in-flight count and wake `drain()`.
pub(crate) struct CallbackBarrier {
    /// High bit = `STOPPED_BIT`; lower bits = live in-flight callback count.
    state: AtomicUsize,
    drain_lock: Mutex<()>,
    drain_cvar: Condvar,
}

impl CallbackBarrier {
    const STOPPED_BIT: usize = 1usize << (usize::BITS - 1);
    const COUNT_MASK: usize = !Self::STOPPED_BIT;

    pub(crate) fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            drain_lock: Mutex::new(()),
            drain_cvar: Condvar::new(),
        }
    }

    #[inline]
    fn key(&self) -> usize {
        (self as *const Self) as usize
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        (self.state.load(Ordering::Acquire) & Self::STOPPED_BIT) != 0
    }

    /// Marks the barrier stopped so no future `run()` invocation can start.
    /// Linearizes strictly on `self.state`'s single atomic modification order so every concurrent
    /// `run()` orders either before (counted in `state & COUNT_MASK` and awaited by `drain()`)
    /// or after (rejected immediately without executing `f`).
    pub(crate) fn mark_stopped(&self) {
        self.state.fetch_or(Self::STOPPED_BIT, Ordering::AcqRel);
    }

    #[inline]
    fn inc_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_FAST_DEPTH.try_with(|fast| {
            let (fk, fd) = fast.get();
            if fk == key {
                fast.set((key, fd + 1));
            } else if fd == 0 {
                fast.set((key, 1));
            } else {
                let _ = CALLBACK_BARRIER_OVERFLOW.try_with(|ov| {
                    let mut depths = ov.borrow_mut();
                    if let Some((_, count)) = depths.iter_mut().find(|(k, _)| *k == key) {
                        *count += 1;
                    } else {
                        depths.push((key, 1));
                        let _ = CALLBACK_BARRIER_OVERFLOW_LEN.try_with(|n| n.set(depths.len()));
                    }
                });
            }
        });
    }

    #[inline]
    fn dec_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_FAST_DEPTH.try_with(|fast| {
            let (fk, fd) = fast.get();
            if fk == key && fd > 0 {
                if fd == 1 {
                    fast.set((0, 0));
                } else {
                    fast.set((key, fd - 1));
                }
            } else {
                let _ = CALLBACK_BARRIER_OVERFLOW.try_with(|ov| {
                    let mut depths = ov.borrow_mut();
                    if let Some(pos) = depths.iter().position(|(k, _)| *k == key) {
                        if depths[pos].1 > 1 {
                            depths[pos].1 -= 1;
                        } else {
                            depths.swap_remove(pos);
                            let _ = CALLBACK_BARRIER_OVERFLOW_LEN.try_with(|n| n.set(depths.len()));
                        }
                    }
                });
            }
        });
    }

    #[inline]
    fn current_thread_depth(key: usize) -> usize {
        let fast_d = CALLBACK_BARRIER_FAST_DEPTH
            .try_with(|fast| {
                let (fk, fd) = fast.get();
                if fk == key { fd } else { 0 }
            })
            .unwrap_or(0);
        let ov_len = CALLBACK_BARRIER_OVERFLOW_LEN
            .try_with(std::cell::Cell::get)
            .unwrap_or(0);
        if ov_len == 0 {
            return fast_d;
        }
        let ov_d = CALLBACK_BARRIER_OVERFLOW
            .try_with(|ov| {
                ov.borrow()
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map_or(0, |(_, count)| *count)
            })
            .unwrap_or(0);
        fast_d + ov_d
    }

    #[inline]
    fn notify_drain_waiters(&self) {
        let _guard = self.drain_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.drain_cvar.notify_all();
    }

    /// Executes `f` while counted in `state`, or returns `false` without invoking `f` once stopped.
    #[inline]
    pub(crate) fn run<F: FnOnce()>(&self, f: F) -> bool {
        if (self.state.load(Ordering::Acquire) & Self::STOPPED_BIT) != 0 {
            return false;
        }
        let prev = self.state.fetch_add(1, Ordering::AcqRel);
        if (prev & Self::STOPPED_BIT) != 0 {
            self.state.fetch_sub(1, Ordering::AcqRel);
            self.notify_drain_waiters();
            return false;
        }
        let key = self.key();
        Self::inc_thread_depth(key);
        let _guard = CallbackBarrierGuard { barrier: self, key };
        f();
        true
    }

    /// Marks the barrier stopped (if not already) and waits until all sibling threads have exited
    /// their callbacks (`in_flight <= current_thread_depth`), draining all sibling callback threads
    /// deterministically without self-deadlock even on re-entrant teardown.
    pub(crate) fn drain(&self) {
        let key = self.key();
        let self_depth = Self::current_thread_depth(key);
        let prev = self.state.fetch_or(Self::STOPPED_BIT, Ordering::AcqRel);
        if (prev & Self::COUNT_MASK) <= self_depth {
            return;
        }
        let mut guard = self.drain_lock.lock().unwrap_or_else(|e| e.into_inner());
        while (self.state.load(Ordering::Acquire) & Self::COUNT_MASK) > self_depth {
            guard = self
                .drain_cvar
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.state.load(Ordering::Acquire) & Self::COUNT_MASK
    }

    #[cfg(test)]
    fn current_thread_depth_for_test(&self) -> usize {
        Self::current_thread_depth(self.key())
    }
}

struct CallbackBarrierGuard<'a> {
    barrier: &'a CallbackBarrier,
    key: usize,
}

impl Drop for CallbackBarrierGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        CallbackBarrier::dec_thread_depth(self.key);
        let prev = self.barrier.state.fetch_sub(1, Ordering::AcqRel);
        if (prev & CallbackBarrier::STOPPED_BIT) != 0 {
            self.barrier.notify_drain_waiters();
        }
    }
}

/// Tight per-session host video queue ceiling (8 frames ≈ 66–133ms) preventing 0.5–1.0s stale
/// video pileups under congestion while preserving short-burst absorption.
pub(crate) const HOST_VIDEO_QUEUE_CAPACITY: usize = 8;
/// Tight per-session host audio freshness queue ceiling (8 × 20ms = 160ms max queued latency)
/// with head-drop semantics so stale audio can never accumulate multi-second lip-sync drift.
pub(crate) const HOST_AUDIO_QUEUE_CAPACITY: usize = 8;

struct AudioFreshQueueInner {
    queue: VecDeque<(AudioFrameHeader, Bytes)>,
    capacity: usize,
    sender_closed: bool,
    receiver_closed: bool,
    dropped_stale: u64,
}

struct AudioFreshQueueShared {
    inner: Mutex<AudioFreshQueueInner>,
    receiver_closed: AtomicBool,
    sender_count: AtomicUsize,
    notify: Notify,
}

struct AudioFreshSender {
    shared: Arc<AudioFreshQueueShared>,
}

impl Clone for AudioFreshSender {
    fn clone(&self) -> Self {
        self.shared.sender_count.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl Drop for AudioFreshSender {
    fn drop(&mut self) {
        if self.shared.sender_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.sender_closed = true;
            drop(inner);
            self.shared.notify.notify_waiters();
        }
    }
}

struct AudioFreshPermit<'a> {
    sender: &'a AudioFreshSender,
}

impl AudioFreshSender {
    /// Checks queue liveness BEFORE the caller copies FFI audio bytes into a `Bytes` buffer.
    #[inline]
    fn try_reserve(&self) -> Result<AudioFreshPermit<'_>, ()> {
        if self.shared.receiver_closed.load(Ordering::Acquire) {
            return Err(());
        }
        Ok(AudioFreshPermit { sender: self })
    }

    #[cfg(test)]
    fn dropped_stale_count(&self) -> u64 {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_stale
    }
}

impl AudioFreshPermit<'_> {
    fn send(self, item: (AudioFrameHeader, Bytes)) -> bool {
        let mut inner = self
            .sender
            .shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inner.receiver_closed {
            return false;
        }
        while inner.queue.len() >= inner.capacity {
            inner.queue.pop_front();
            inner.dropped_stale = inner.dropped_stale.saturating_add(1);
        }
        inner.queue.push_back(item);
        drop(inner);
        self.sender.shared.notify.notify_one();
        true
    }
}

struct AudioFreshReceiver {
    shared: Arc<AudioFreshQueueShared>,
}

impl AudioFreshReceiver {
    async fn recv(&mut self) -> Option<(AudioFrameHeader, Bytes)> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            // Register waiter BEFORE inspecting `sender_closed` so `notify_waiters()` on the
            // final `AudioFreshSender::drop` can never be missed between unlock and `.await`.
            notified.as_mut().enable();
            {
                let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(item) = inner.queue.pop_front() {
                    return Some(item);
                }
                if inner.sender_closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    fn try_recv(&mut self) -> Option<(AudioFrameHeader, Bytes)> {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .pop_front()
    }
}

impl Drop for AudioFreshReceiver {
    fn drop(&mut self) {
        self.shared.receiver_closed.store(true, Ordering::Release);
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.receiver_closed = true;
        inner.queue.clear();
    }
}

fn audio_fresh_channel(capacity: usize) -> (AudioFreshSender, AudioFreshReceiver) {
    let cap = capacity.max(1);
    let shared = Arc::new(AudioFreshQueueShared {
        inner: Mutex::new(AudioFreshQueueInner {
            queue: VecDeque::with_capacity(cap),
            capacity: cap,
            sender_closed: false,
            receiver_closed: false,
            dropped_stale: 0,
        }),
        receiver_closed: AtomicBool::new(false),
        sender_count: AtomicUsize::new(1),
        notify: Notify::new(),
    });
    (
        AudioFreshSender {
            shared: shared.clone(),
        },
        AudioFreshReceiver { shared },
    )
}

#[derive(Clone)]
struct CallbackCtx {
    cb: VelaHostEventCallbackFn,
    userdata: usize, // store raw pointer as usize for Send+Sync across tokio tasks
    barrier: Arc<CallbackBarrier>,
}

impl CallbackCtx {
    fn emit(&self, kind: u32, bytes: &[u8]) {
        self.barrier.run(|| {
            (self.cb)(
                self.userdata as *mut c_void,
                kind,
                bytes.as_ptr(),
                bytes.len(),
            );
        });
    }
}

#[derive(Clone)]
struct ActiveSessionSlot {
    session: Arc<VelaSession>,
    control_tx: mpsc::Sender<ControlMessage>,
    audio_tx: AudioFreshSender,
    video_tx: mpsc::Sender<(VideoFrameHeader, Bytes)>,
    still_tx: mpsc::Sender<(StillFrameHeader, Bytes)>,
    cursor_tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>,
    asset_tx: mpsc::Sender<(AssetFrameHeader, Bytes)>,
    authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>>,
    direct_endpoints_pushed: Arc<AtomicBool>,
    peer_permission_tier: Arc<AtomicU8>,
}

const MAX_DIRECT_ENDPOINTS_JSON_BYTES: usize = 16 * 1024;
const MAX_DIRECT_ENDPOINT_IPV6S: usize = 8;

fn parse_direct_endpoints_json(raw: &[u8], fallback_port: u16) -> Option<ControlMessage> {
    let val: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let root = val.as_object()?;
    let obj = if let Some(inner) = root.get("HostDirectEndpoints") {
        inner.as_object()?
    } else {
        if let Some(ty_val) = root.get("type")
            && ty_val.as_str() != Some("host_direct_endpoints")
        {
            return None;
        }
        let has_known_field = root.contains_key("lan_ipv4")
            || root.contains_key("tailscale_ip")
            || root.contains_key("global_ipv6s")
            || root.contains_key("port");
        if !has_known_field {
            return None;
        }
        root
    };

    let lan_ipv4 = match obj.get("lan_ipv4") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(_) => return None,
    };
    let tailscale_ip = match obj.get("tailscale_ip") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(_) => return None,
    };
    let mut global_ipv6s = Vec::new();
    match obj.get("global_ipv6s") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                let raw_ip = item.as_str()?;
                let trimmed = raw_ip.trim();
                if !trimmed.is_empty() && !global_ipv6s.iter().any(|existing| existing == trimmed) {
                    global_ipv6s.push(trimmed.to_string());
                    if global_ipv6s.len() >= MAX_DIRECT_ENDPOINT_IPV6S {
                        break;
                    }
                }
            }
        }
        Some(_) => return None,
    }
    let parsed_port = match obj.get("port") {
        None | Some(serde_json::Value::Null) => 0u16,
        Some(v) => {
            let n = v.as_u64()?;
            u16::try_from(n).ok()?
        }
    };
    let port = if parsed_port == 0 {
        fallback_port
    } else {
        parsed_port
    };
    if port == 0 {
        return None;
    }

    Some(ControlMessage::HostDirectEndpoints {
        lan_ipv4,
        tailscale_ip,
        global_ipv6s,
        port,
    })
}

fn parse_control_json(raw: &[u8]) -> Option<ControlMessage> {
    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(raw) {
        return Some(msg);
    }
    let val: serde_json::Value = serde_json::from_slice(raw).ok()?;
    if val.get("type").and_then(|v| v.as_str()) == Some("host_direct_endpoints") {
        return parse_direct_endpoints_json(raw, 0);
    }
    None
}

fn push_initial_direct_endpoints(
    session: &VelaSession,
    direct_endpoints_slot: &Arc<Mutex<Option<ControlMessage>>>,
    direct_endpoints_pushed: &Arc<AtomicBool>,
    control_tx: &mpsc::Sender<ControlMessage>,
) {
    if !session.is_rtc_peer_capable() {
        return;
    }
    let maybe_ep = direct_endpoints_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(ep) = maybe_ep
        && direct_endpoints_pushed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        let _ = control_tx.try_send(ep);
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_video_pump(
    mut video_rx: mpsc::Receiver<(VideoFrameHeader, Bytes)>,
    video_sess: Arc<VelaSession>,
    video_last_abr: Arc<Mutex<Option<AbrAction>>>,
    video_cb: CallbackCtx,
    video_sess_slot: Arc<Mutex<Option<ActiveSessionSlot>>>,
    video_remote: String,
) {
    while let Some((header, data)) = video_rx.recv().await {
        match video_sess.send_video_frame(header, data).await {
            Ok(true) => {
                let rtt = video_sess.rtt();
                let cur_stats = video_sess.connection_abr_stats_snapshot();
                let sample = TransportStatsSample {
                    rtt,
                    cwnd_bytes: cur_stats.cwnd_bytes,
                    ..TransportStatsSample::default()
                };
                // Single-source-of-truth: in `VelaRtc` mode `on_stream_abr_sample` is a
                // guaranteed no-op returning GCC's authoritative action; in `StreamPerFrame`
                // it steps down cleanly on reference-frame stall.
                let action = video_sess.on_stream_abr_sample(sample, true);
                let changed = {
                    let mut prev = video_last_abr.lock().unwrap_or_else(|e| e.into_inner());
                    if *prev != Some(action) {
                        *prev = Some(action);
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    let path = video_sess.remote_label();
                    let active_mode = video_sess.video_transport_mode();
                    let mode = match active_mode {
                        VideoTransportMode::VelaRtc => "rtc",
                        VideoTransportMode::StreamPerFrame => "stream",
                    };
                    let json = if active_mode == VideoTransportMode::VelaRtc {
                        let tele = video_sess.rtc_sender_telemetry();
                        format!(
                            "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1},\"cwnd_bytes\":{},\"path\":\"{}\",\"mode\":\"{}\",\"reason\":\"pli\",\"rtc_loss_pct\":{:.2},\"rtc_acked_kbps\":{},\"rtc_fec_pct\":{},\"rtc_rtx\":{},\"rtc_pli\":{},\"rtc_locked\":{}}}",
                            action.target_bitrate_kbps,
                            action.target_fps,
                            rtt.as_secs_f64() * 1000.0,
                            cur_stats.cwnd_bytes,
                            path,
                            mode,
                            tele.recent_feedback_loss_rate * 100.0,
                            tele.acked_receive_kbps.unwrap_or(0),
                            tele.fec_overhead_pct,
                            tele.retransmits_sent,
                            tele.pli_received,
                            tele.stream_locked
                        )
                    } else {
                        format!(
                            "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1},\"cwnd_bytes\":{},\"path\":\"{}\",\"mode\":\"{}\",\"reason\":\"pli\"}}",
                            action.target_bitrate_kbps,
                            action.target_fps,
                            rtt.as_secs_f64() * 1000.0,
                            cur_stats.cwnd_bytes,
                            path,
                            mode
                        )
                    };
                    video_cb.emit(VELA_EVENT_ABR_UPDATE, json.as_bytes());
                }
                video_cb.emit(VELA_EVENT_REQUEST_KEYFRAME, &[]);
            }
            Ok(false) => {}
            Err(err) => {
                let is_fatal = video_sess.is_closed()
                    || matches!(
                        err,
                        vela_transport::TransportError::Closed
                            | vela_transport::TransportError::Connection(_)
                    );
                eprintln!(
                    "[vela-ffi] video_handle send_video_frame failed (gop={}, frame={}, remote={}, fatal={is_fatal}): {err}",
                    header.gop_id, header.frame_id, video_remote
                );
                let diag = serde_json::json!({
                    "source": "video_handle",
                    "gop_id": header.gop_id,
                    "frame_id": header.frame_id,
                    "remote": video_remote,
                    "fatal": is_fatal,
                    "error": err.to_string(),
                });
                if let Ok(bytes) = serde_json::to_vec(&diag) {
                    video_cb.emit(VELA_EVENT_TRANSPORT_DIAGNOSTIC, &bytes);
                }
                if is_fatal {
                    video_sess.close();
                    let was_active = {
                        let mut guard = video_sess_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(curr) = guard.as_ref() {
                            if Arc::ptr_eq(&curr.session, &video_sess) {
                                *guard = None;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if was_active {
                        let live_remote = video_sess.remote_label();
                        let label = if live_remote.is_empty() {
                            video_remote.as_str()
                        } else {
                            live_remote.as_str()
                        };
                        video_cb.emit(VELA_EVENT_CLIENT_DISCONNECTED, label.as_bytes());
                    }
                    break;
                }
            }
        }
    }
}

/// Returns true when the peer label represents a USB-C wired bridge connection (client-side
/// `"usb:wired"` or server-side loopback `127.0.0.1:<port>` / `[::1]:<port>`).
fn is_usb_or_loopback_remote(remote: &str) -> bool {
    remote.starts_with("usb:") || remote.starts_with("127.0.0.1:") || remote.starts_with("[::1]:")
}

struct VelaServerInner {
    rt: SafeRuntime,
    server: Arc<VelaServer>,
    active_session: Arc<Mutex<Option<ActiveSessionSlot>>>,
    direct_endpoints: Arc<Mutex<Option<ControlMessage>>>,
    download_dir: Arc<Mutex<Option<PathBuf>>>,
    download_dir_notify: Arc<Notify>,
    barrier: Arc<CallbackBarrier>,
    cb: CallbackCtx,
    fingerprint: String,
    p2p_endpoint_id: Option<String>,
    port: u16,
}

static NEXT_SERVER_HANDLE_ID: AtomicUsize = AtomicUsize::new(1);
static SERVER_HANDLES: LazyLock<RwLock<HashMap<usize, Arc<VelaServerInner>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn allocate_server_id() -> usize {
    loop {
        let id = NEXT_SERVER_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn register_server_handle(inner: Arc<VelaServerInner>) -> *mut VelaServerHandle {
    let id = allocate_server_id();
    SERVER_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, inner);
    id as *mut VelaServerHandle
}

fn lookup_server_handle(handle: *const VelaServerHandle) -> Option<Arc<VelaServerInner>> {
    let id = handle as usize;
    if id == 0 {
        return None;
    }
    SERVER_HANDLES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
}

fn remove_server_handle(handle: *mut VelaServerHandle) -> Option<Arc<VelaServerInner>> {
    let id = handle as usize;
    if id == 0 {
        return None;
    }
    SERVER_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
}

/// Starts the Vela QUIC host server on `bind_addr` using certificates in `cert_dir`.
///
/// # Safety
/// `bind_addr` (and `cert_dir` when non-null) must be valid NUL-terminated C strings.
/// `userdata` must remain valid for the lifetime of the server until `vela_server_stop` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_start(
    bind_addr: *const c_char,
    cert_dir: *const c_char,
    callback: VelaHostEventCallback,
    userdata: *mut c_void,
) -> *mut VelaServerHandle {
    unsafe {
        vela_server_start_ex(
            bind_addr,
            cert_dir,
            false,
            std::ptr::null(),
            callback,
            userdata,
        )
    }
}

/// Starts the Vela QUIC host server on `bind_addr` with optional pure-Rust `iroh` P2P support.
///
/// # Safety
/// `bind_addr` (and `cert_dir` / `custom_relay_url` when non-null) must be valid NUL-terminated
/// C strings. `userdata` must remain valid for the lifetime of the server until `vela_server_stop`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_start_ex(
    bind_addr: *const c_char,
    cert_dir: *const c_char,
    p2p_enabled: bool,
    custom_relay_url: *const c_char,
    callback: VelaHostEventCallback,
    userdata: *mut c_void,
) -> *mut VelaServerHandle {
    ffi_guard(std::ptr::null_mut(), || {
        let Some(callback_fn) = callback else {
            return std::ptr::null_mut();
        };
        if bind_addr.is_null() {
            return std::ptr::null_mut();
        }
        let Ok(addr_str) = (unsafe { CStr::from_ptr(bind_addr) }).to_str() else {
            return std::ptr::null_mut();
        };
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return std::ptr::null_mut();
        };
        let cert_path = if cert_dir.is_null() {
            None
        } else {
            (unsafe { CStr::from_ptr(cert_dir) })
                .to_str()
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        };
        let relay_url = if custom_relay_url.is_null() {
            None
        } else {
            let Ok(s) = (unsafe { CStr::from_ptr(custom_relay_url) }).to_str() else {
                return std::ptr::null_mut();
            };
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };

        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("vela-host-quic")
            .build()
        else {
            return std::ptr::null_mut();
        };

        let server_res = rt.block_on(async {
            VelaServer::bind_with_p2p(
                addr,
                cert_path.as_deref(),
                p2p_enabled,
                relay_url.as_deref(),
            )
            .await
        });
        let Ok(server) = server_res else {
            rt.shutdown_background();
            return std::ptr::null_mut();
        };
        let fingerprint = server.fingerprint_hex();
        let p2p_endpoint_id = server.p2p_endpoint_id();
        let port = server.local_addr().map(|a| a.port()).unwrap_or(addr.port());
        let server = Arc::new(server);
        let active_session: Arc<Mutex<Option<ActiveSessionSlot>>> = Arc::new(Mutex::new(None));
        let direct_endpoints: Arc<Mutex<Option<ControlMessage>>> = Arc::new(Mutex::new(None));
        let download_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let download_dir_notify = Arc::new(Notify::new());
        let barrier = Arc::new(CallbackBarrier::new());
        let cb = CallbackCtx {
            cb: callback_fn,
            userdata: userdata as usize,
            barrier: barrier.clone(),
        };

        // Non-blocking accept loop: spawn each incoming handshake & mutual-auth check so an
        // unauthorized/stalled peer NEVER blocks or displaces an active authorized session.
        let srv_clone = server.clone();
        let sess_slot = active_session.clone();
        let direct_ep_slot = direct_endpoints.clone();
        let dl_dir_slot = download_dir.clone();
        let dl_notify = download_dir_notify.clone();
        let accept_cb = cb.clone();
        rt.spawn(async move {
            while let Some(incoming) = srv_clone.accept_incoming().await {
                let sess_slot = sess_slot.clone();
                let direct_ep_slot = direct_ep_slot.clone();
                let dl_dir_slot = dl_dir_slot.clone();
                let dl_notify = dl_notify.clone();
                let cb = accept_cb.clone();
                let fast_srv = srv_clone.clone();
                tokio::spawn(async move {
                    // `incoming.accept()` cryptographically verifies mTLS / P2P peer identity and
                    // enforces `AuthorizedClientsStore` + `Hello.pairing_token` BEFORE returning.
                    let Ok(session) = incoming.accept().await else {
                        return;
                    };
                    if cb.barrier.is_stopped() {
                        session.close();
                        return;
                    }
                    let session = Arc::new(session);
                    let remote = session.remote_label();

                    // Bounded ordered FIFO per-session sender pumps (zero per-message `rt.spawn`).
                    let (control_tx, mut control_rx) = mpsc::channel::<ControlMessage>(256);
                    let (audio_tx, mut audio_rx) = audio_fresh_channel(HOST_AUDIO_QUEUE_CAPACITY);
                    let (video_tx, video_rx) =
                        mpsc::channel::<(VideoFrameHeader, Bytes)>(HOST_VIDEO_QUEUE_CAPACITY);
                    let (still_tx, mut still_rx) = mpsc::channel::<(StillFrameHeader, Bytes)>(4);
                    let (cursor_tx, mut cursor_rx) =
                        mpsc::channel::<(CursorUpdateHeader, Bytes)>(64);
                    let (asset_tx, mut asset_rx) = mpsc::channel::<(AssetFrameHeader, Bytes)>(16);

                    // Fail-closed file transfer authorizer: every incoming `0x04` file stream MUST
                    // be explicitly authorized via `vela_server_authorize_file_transfer` first.
                    let authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>> =
                        Arc::new(Mutex::new(HashMap::new()));
                    let file_auth_map = authorized_file_transfers.clone();
                    session.set_file_transfer_authorizer(move |xfer_id, size_bytes| {
                        let mut allowed = file_auth_map.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(&max_bytes) = allowed.get(&xfer_id)
                            && size_bytes <= max_bytes
                        {
                            allowed.remove(&xfer_id);
                            true
                        } else {
                            false
                        }
                    });

                    let remote_is_usb = is_usb_or_loopback_remote(&remote);
                    // Fresh per-session unified rate controller owned directly by `VelaSession`.
                    let _ = session.set_abr_caps(ABR_DEFAULT_MAX_KBPS, ABR_DEFAULT_MAX_FPS);
                    if remote_is_usb {
                        let _ = session.set_abr_ultra_low_rtt_floor_kbps(45_000);
                    }
                    let last_abr_emitted = Arc::new(Mutex::new(None::<AbrAction>));
                    let direct_endpoints_pushed = Arc::new(AtomicBool::new(false));
                    let initial_perm_tier = session
                        .peer_auth_id()
                        .map(|pid| fast_srv.peer_permission_tier(pid))
                        .unwrap_or(ClientPermissionTier::FullControl);
                    let peer_permission_tier = Arc::new(AtomicU8::new(initial_perm_tier.as_u8()));
                    drop(fast_srv);
                    let host_ctrl_tx = control_tx.clone();
                    {
                        let mut guard = sess_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(prev) = guard.take() {
                            prev.session.close();
                        }
                        *guard = Some(ActiveSessionSlot {
                            session: session.clone(),
                            control_tx,
                            audio_tx,
                            video_tx,
                            still_tx,
                            cursor_tx,
                            asset_tx,
                            authorized_file_transfers,
                            direct_endpoints_pushed: direct_endpoints_pushed.clone(),
                            peer_permission_tier: peer_permission_tier.clone(),
                        });
                    }
                    cb.emit(VELA_EVENT_CLIENT_CONNECTED, remote.as_bytes());

                    // Strictly ordered FIFO control sender pump
                    let ctrl_send_sess = session.clone();
                    let control_send_handle = tokio::spawn(async move {
                        while let Some(msg) = control_rx.recv().await {
                            if ctrl_send_sess.send_control(&msg).await.is_err()
                                && ctrl_send_sess.is_closed()
                            {
                                break;
                            }
                        }
                    });

                    // Strictly ordered FIFO audio sender pump
                    let audio_sess = session.clone();
                    let audio_handle = tokio::spawn(async move {
                        while let Some((hdr, data)) = audio_rx.recv().await {
                            if audio_sess.send_audio_frame(hdr, data).await.is_err()
                                && audio_sess.is_closed()
                            {
                                break;
                            }
                        }
                    });

                    // Strictly ordered FIFO still-overlay sender pump (lower priority than live video)
                    let still_sess = session.clone();
                    let still_handle = tokio::spawn(async move {
                        while let Some((hdr, data)) = still_rx.recv().await {
                            if still_sess.send_still_frame(hdr, data).await.is_err()
                                && still_sess.is_closed()
                            {
                                break;
                            }
                        }
                    });

                    // Strictly ordered per-session video sender pump so consecutive IPPP frames
                    // never invert across multi-threaded Tokio worker spawns.
                    let video_handle = tokio::spawn(run_video_pump(
                        video_rx,
                        session.clone(),
                        last_abr_emitted.clone(),
                        cb.clone(),
                        sess_slot.clone(),
                        remote.clone(),
                    ));

                    // Strictly ordered per-session cursor update pump so rapid 120Hz cursor position
                    // and shape updates never reorder across Tokio worker threads.
                    let cursor_sess = session.clone();
                    let cursor_handle = tokio::spawn(async move {
                        while let Some((hdr, png)) = cursor_rx.recv().await {
                            if cursor_sess.send_cursor_update(hdr, png).await.is_err()
                                && cursor_sess.is_closed()
                            {
                                break;
                            }
                        }
                    });

                    // Strictly ordered low-priority binary asset (`0x07`) sender pump
                    let asset_send_sess = session.clone();
                    let asset_send_handle = tokio::spawn(async move {
                        while let Some((hdr, data)) = asset_rx.recv().await {
                            if asset_send_sess.send_binary_asset(hdr, data).await.is_err()
                                && asset_send_sess.is_closed()
                            {
                                break;
                            }
                        }
                    });

                    // Periodic RTT + QUIC stats -> UnifiedRateController loop + dynamic iroh path refresh.
                    let abr_sess = session.clone();
                    let abr_last = last_abr_emitted.clone();
                    let abr_cb = cb.clone();
                    let mut last_path = remote.clone();
                    let abr_handle = tokio::spawn(async move {
                        let mut ultra_low_rtt_boosted = remote_is_usb;
                        if !ultra_low_rtt_boosted
                            && abr_sess.rtt() < Duration::from_micros(2_500)
                        {
                            ultra_low_rtt_boosted = true;
                            let _ = abr_sess.set_abr_ultra_low_rtt_floor_kbps(45_000);
                        }
                        // Skip Tick-0 (`t = 0ms`, where `elapsed < 100ms` leaves `actual_send_kbps`
                        // as `None` and falsely defeats ABR's app-limited/idle guards on Frame #0).
                        let first_tick =
                            tokio::time::Instant::now() + Duration::from_millis(250);
                        let mut tick =
                            tokio::time::interval_at(first_tick, Duration::from_millis(250));
                        let mut prev_stats = abr_sess.connection_abr_stats_snapshot();
                        let mut prev_tick_at = std::time::Instant::now();
                        let mut prev_mode = abr_sess.video_transport_mode();
                        loop {
                            tick.tick().await;
                            let now = std::time::Instant::now();
                            let elapsed = now.saturating_duration_since(prev_tick_at);
                            let rtt = abr_sess.rtt();
                            let cur_stats = abr_sess.connection_abr_stats_snapshot();
                            let actual_send_kbps = if elapsed >= Duration::from_millis(100) {
                                let sent_bytes_delta =
                                    cur_stats.sent_bytes.saturating_sub(prev_stats.sent_bytes);
                                let kbps = ((sent_bytes_delta as f64 * 8.0)
                                    / (elapsed.as_secs_f64() * 1000.0))
                                    .round()
                                    .clamp(0.0, u32::MAX as f64)
                                    as u32;
                                Some(kbps)
                            } else {
                                None
                            };
                            let sample = TransportStatsSample {
                                rtt,
                                lost_packets_delta: cur_stats
                                    .lost_packets
                                    .saturating_sub(prev_stats.lost_packets),
                                sent_packets_delta: cur_stats
                                    .sent_packets
                                    .saturating_sub(prev_stats.sent_packets),
                                congestion_events_delta: cur_stats
                                    .congestion_events
                                    .saturating_sub(prev_stats.congestion_events),
                                cwnd_bytes: cur_stats.cwnd_bytes,
                                actual_send_kbps,
                            };
                            prev_stats = cur_stats;
                            prev_tick_at = now;

                            if !ultra_low_rtt_boosted
                                && (remote_is_usb || rtt < Duration::from_micros(2_500))
                            {
                                ultra_low_rtt_boosted = true;
                                let _ = abr_sess.set_abr_ultra_low_rtt_floor_kbps(45_000);
                            }

                            let active_mode = abr_sess.video_transport_mode();
                            let mode_changed = active_mode != prev_mode;
                            if mode_changed {
                                prev_mode = active_mode;
                            }
                            let action = abr_sess.on_stream_abr_sample(sample, false);
                            let cur_path = abr_sess.remote_label();
                            let path_changed = cur_path != last_path;
                            if path_changed {
                                last_path = cur_path.clone();
                            }
                            let mode_str = match active_mode {
                                VideoTransportMode::VelaRtc => "rtc",
                                VideoTransportMode::StreamPerFrame => "stream",
                            };
                            let action_changed = {
                                let mut prev =
                                    abr_last.lock().unwrap_or_else(|e| e.into_inner());
                                if *prev != Some(action) {
                                    *prev = Some(action);
                                    true
                                } else {
                                    false
                                }
                            };
                            if action_changed || path_changed || mode_changed {
                                let json = if active_mode == VideoTransportMode::VelaRtc
                                    || mode_changed
                                {
                                    let tele = abr_sess.rtc_sender_telemetry();
                                    format!(
                                        "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1},\"cwnd_bytes\":{},\"actual_send_kbps\":{},\"lost_delta\":{},\"sent_delta\":{},\"cong_delta\":{},\"path\":\"{}\",\"mode\":\"{}\",\"rtc_loss_pct\":{:.2},\"rtc_acked_kbps\":{},\"rtc_fec_pct\":{},\"rtc_rtx\":{},\"rtc_pli\":{},\"rtc_locked\":{}}}",
                                        action.target_bitrate_kbps,
                                        action.target_fps,
                                        rtt.as_secs_f64() * 1000.0,
                                        cur_stats.cwnd_bytes,
                                        actual_send_kbps.unwrap_or(0),
                                        sample.lost_packets_delta,
                                        sample.sent_packets_delta,
                                        sample.congestion_events_delta,
                                        cur_path,
                                        mode_str,
                                        tele.recent_feedback_loss_rate * 100.0,
                                        tele.acked_receive_kbps.unwrap_or(0),
                                        tele.fec_overhead_pct,
                                        tele.retransmits_sent,
                                        tele.pli_received,
                                        tele.stream_locked
                                    )
                                } else {
                                    format!(
                                        "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1},\"cwnd_bytes\":{},\"actual_send_kbps\":{},\"lost_delta\":{},\"sent_delta\":{},\"cong_delta\":{},\"path\":\"{}\",\"mode\":\"{}\"}}",
                                        action.target_bitrate_kbps,
                                        action.target_fps,
                                        rtt.as_secs_f64() * 1000.0,
                                        cur_stats.cwnd_bytes,
                                        actual_send_kbps.unwrap_or(0),
                                        sample.lost_packets_delta,
                                        sample.sent_packets_delta,
                                        sample.congestion_events_delta,
                                        cur_path,
                                        mode_str
                                    )
                                };
                                abr_cb.emit(VELA_EVENT_ABR_UPDATE, json.as_bytes());
                            }
                        }
                    });

                    // High-rate zero-JSON binary FastInput receive loop (uni-stream + QUIC datagrams)
                    let fast_sess = session.clone();
                    let fast_cb = cb.clone();
                    let fast_perm_tier = peer_permission_tier.clone();
                    let fast_input_handle = tokio::spawn(async move {
                        let mut wire = [0u8; FastInputPacket::WIRE_LEN];
                        while let Ok(pkt) = fast_sess.recv_fast_input().await {
                            // Hard host boundary: drop all FastInput datagrams/streams when the
                            // verified peer is restricted to `ObserveOnly` (lock-free AtomicU8
                            // cache updated on connect and `vela_server_set_peer_permission_tier`).
                            if fast_perm_tier.load(Ordering::Acquire)
                                == ClientPermissionTier::ObserveOnly.as_u8()
                            {
                                continue;
                            }
                            pkt.encode(&mut wire);
                            fast_cb.emit(VELA_EVENT_FAST_INPUT, &wire);
                        }
                    });

                    // Client -> Host virtual-microphone audio receive loop (`0x08`)
                    let mic_sess = session.clone();
                    let mic_cb = cb.clone();
                    let client_audio_recv_handle = tokio::spawn(async move {
                        while let Ok((hdr, payload)) = mic_sess.recv_client_audio_frame().await {
                            let mut buf =
                                BytesMut::with_capacity(AudioFrameHeader::WIRE_LEN + payload.len());
                            hdr.encode_body(&mut buf);
                            buf.extend_from_slice(&payload);
                            mic_cb.emit(VELA_EVENT_CLIENT_AUDIO, &buf);
                        }
                    });

                    // Peer -> Host low-priority binary asset receive loop (`0x07`)
                    let asset_recv_sess = session.clone();
                    let asset_recv_cb = cb.clone();
                    let asset_recv_handle = tokio::spawn(async move {
                        while let Ok((hdr, payload)) = asset_recv_sess.recv_binary_asset().await {
                            let mut buf =
                                BytesMut::with_capacity(AssetFrameHeader::WIRE_LEN + payload.len());
                            hdr.encode_body(&mut buf);
                            buf.extend_from_slice(&payload);
                            asset_recv_cb.emit(VELA_EVENT_BINARY_ASSET, &buf);
                        }
                    });

                    // Background incoming file transfer loop (activates once download_dir is set)
                    let file_sess = session.clone();
                    let file_cb = cb.clone();
                    let file_handle = tokio::spawn(async move {
                        loop {
                            let maybe_dir = dl_dir_slot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            let Some(dir) = maybe_dir else {
                                dl_notify.notified().await;
                                continue;
                            };
                            match file_sess.accept_file_stream(&dir).await {
                                Ok((transfer_id, path, size_bytes, sha256_hex)) => {
                                    let payload = serde_json::json!({
                                        "transfer_id": transfer_id,
                                        "path": path.to_string_lossy(),
                                        "size_bytes": size_bytes,
                                        "sha256_hex": sha256_hex,
                                    });
                                    if let Ok(json) = serde_json::to_vec(&payload) {
                                        file_cb.emit(VELA_EVENT_FILE_RECEIVED, &json);
                                    }
                                }
                                Err(_) => {
                                    if file_sess.is_closed() {
                                        break;
                                    }
                                }
                            }
                        }
                    });

                    // Backward-compatible 0x09 RtcCapabilities uni-stream receive & reply loop
                    let rtc_caps_sess = session.clone();
                    let rtc_caps_cb = cb.clone();
                    let rtc_caps_ctrl_tx = host_ctrl_tx.clone();
                    let rtc_caps_ep_slot = direct_ep_slot.clone();
                    let rtc_caps_ep_pushed = direct_endpoints_pushed.clone();
                    let rtc_caps_recv_handle = tokio::spawn(async move {
                        let mut replied_stream = false;
                        while let Ok(caps) = rtc_caps_sess.recv_rtc_capabilities().await {
                            if !replied_stream {
                                let _ = rtc_caps_sess
                                    .send_rtc_capabilities_stream(
                                        VelaSession::local_rtc_capabilities_header(),
                                    )
                                    .await;
                                replied_stream = true;
                            }
                            push_initial_direct_endpoints(
                                &rtc_caps_sess,
                                &rtc_caps_ep_slot,
                                &rtc_caps_ep_pushed,
                                &rtc_caps_ctrl_tx,
                            );
                            if let Ok(json) = serde_json::to_vec(&caps.into_control_message()) {
                                rtc_caps_cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                            }
                        }
                    });

                    // Control receive loop
                    let mut sent_rtc_caps = false;
                    loop {
                        match session.recv_control().await {
                            Ok(ControlMessage::Disconnect) => {
                                if let Ok(json) = serde_json::to_vec(&ControlMessage::Disconnect) {
                                    cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                                }
                                break;
                            }
                            Ok(ControlMessage::RequestKeyframe) => {
                                cb.emit(VELA_EVENT_REQUEST_KEYFRAME, &[]);
                            }
                            Ok(msg) => {
                                if let ControlMessage::RtcMediaCapabilities {
                                    version,
                                    max_datagram_bytes,
                                    fec_schemes,
                                    adaptive_enabled,
                                } = &msg
                                {
                                    session.set_peer_rtc_capabilities(
                                        *version,
                                        *max_datagram_bytes,
                                        *fec_schemes,
                                        *adaptive_enabled,
                                    );
                                    if !sent_rtc_caps {
                                        let _ = host_ctrl_tx
                                            .try_send(VelaSession::local_rtc_capabilities());
                                        sent_rtc_caps = true;
                                    }
                                    push_initial_direct_endpoints(
                                        &session,
                                        &direct_ep_slot,
                                        &direct_endpoints_pushed,
                                        &host_ctrl_tx,
                                    );
                                }
                                if let Ok(json) = serde_json::to_vec(&msg) {
                                    cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    control_send_handle.abort();
                    audio_handle.abort();
                    still_handle.abort();
                    video_handle.abort();
                    cursor_handle.abort();
                    asset_send_handle.abort();
                    abr_handle.abort();
                    fast_input_handle.abort();
                    client_audio_recv_handle.abort();
                    asset_recv_handle.abort();
                    rtc_caps_recv_handle.abort();
                    file_handle.abort();
                    let was_active = {
                        let mut guard = sess_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(curr) = guard.as_ref() {
                            if Arc::ptr_eq(&curr.session, &session) {
                                *guard = None;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if was_active {
                        let live_remote = session.remote_label();
                        let label = if live_remote.is_empty() {
                            remote.as_str()
                        } else {
                            live_remote.as_str()
                        };
                        cb.emit(VELA_EVENT_CLIENT_DISCONNECTED, label.as_bytes());
                    }
                });
            }
        });

        register_server_handle(Arc::new(VelaServerInner {
            rt: SafeRuntime::new(rt),
            server,
            active_session,
            direct_endpoints,
            download_dir,
            download_dir_notify,
            barrier,
            cb,
            fingerprint,
            p2p_endpoint_id,
            port,
        }))
    })
}

/// Copies the host TLS SHA-256 hex fingerprint into `out_buf` (NUL-terminated).
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; `out_buf` must be writable
/// for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_fingerprint(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        copy_c_string(&h.fingerprint, out_buf, out_len)
    })
}

/// Copies the host `iroh` P2P EndpointId into `out_buf` (NUL-terminated).
/// Returns bytes written, or 0 if P2P is disabled.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; `out_buf` must be writable
/// for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_p2p_endpoint_id(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        if out_buf.is_null() || out_len == 0 {
            return 0;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        let Some(ref id) = h.p2p_endpoint_id else {
            unsafe { *out_buf = 0 };
            return 0;
        };
        copy_c_string(id, out_buf, out_len)
    })
}

/// Copies the server's active pairing token into `out_buf` (NUL-terminated).
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; `out_buf` must be writable
/// for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_pairing_token(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            if !out_buf.is_null() && out_len > 0 {
                unsafe { *out_buf = 0 };
            }
            return 0;
        };
        let Some(token) = h.server.active_pairing_token() else {
            if !out_buf.is_null() && out_len > 0 {
                unsafe { *out_buf = 0 };
            }
            return 0;
        };
        copy_c_string(&token, out_buf, out_len)
    })
}

/// Rotates the server's pairing token to a fresh cryptographically random secret.
/// Previously enrolled peers remain authorized. Copies the new NUL-terminated token if `out_buf`
/// is non-null and `out_len > 0`.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; when `out_buf` is non-null,
/// it must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_rotate_pairing_token(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            if !out_buf.is_null() && out_len > 0 {
                unsafe { *out_buf = 0 };
            }
            return 0;
        };
        let Ok(token) = h.server.rotate_pairing_token() else {
            if !out_buf.is_null() && out_len > 0 {
                unsafe { *out_buf = 0 };
            }
            return 0;
        };
        copy_c_string(&token, out_buf, out_len)
    })
}

/// Returns the number of persistently authorized client certificates stored on this host.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_authorized_peer_count(
    handle: *const VelaServerHandle,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        h.server.authorized_peer_count()
    })
}

/// Returns the live host-enforced permission tier (`0 = observe_only`, `1 = virtual_only`,
/// `2 = full_control`) for the currently active client session, looked up dynamically from
/// `AuthorizedClientsStore` by its cryptographically verified `peer_id`.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_active_client_permission_tier(
    handle: *const VelaServerHandle,
) -> u8 {
    ffi_guard(ClientPermissionTier::FullControl.as_u8(), || {
        let Some(h) = lookup_server_handle(handle) else {
            return ClientPermissionTier::FullControl.as_u8();
        };
        let active = {
            let guard = h.active_session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|slot| {
                (
                    slot.peer_permission_tier.clone(),
                    slot.session.peer_auth_id().map(str::to_string),
                )
            })
        };
        match active {
            Some((cached_tier, Some(_))) => cached_tier.load(Ordering::Acquire),
            _ => ClientPermissionTier::FullControl.as_u8(),
        }
    })
}

/// Copies the cryptographically verified `peer_id` of the currently active session into `out_buf`.
/// Returns bytes written (excluding NUL), or `0` if no session is active.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; `out_buf` must be writable
/// for `out_len` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_active_client_peer_id(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        let peer_id = {
            let guard = h.active_session.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|slot| slot.session.peer_auth_id().map(str::to_string))
        };
        match peer_id {
            Some(pid) => copy_c_string(&pid, out_buf, out_len),
            None => 0,
        }
    })
}

/// Updates the persisted permission tier (`0 = observe_only`, `1 = virtual_only`,
/// `2 = full_control`) for an enrolled `peer_id` in `authorized_clients.json`.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; `peer_id` must be a valid
/// NUL-terminated UTF-8 string when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_peer_permission_tier(
    handle: *const VelaServerHandle,
    peer_id: *const c_char,
    tier: u8,
) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        if peer_id.is_null() {
            return false;
        }
        let Ok(pid) = unsafe { CStr::from_ptr(peer_id) }.to_str() else {
            return false;
        };
        let Some(parsed_tier) = ClientPermissionTier::from_u8(tier) else {
            return false;
        };
        let updated = h
            .server
            .set_peer_permission_tier(pid, parsed_tier)
            .unwrap_or(false);
        if updated {
            let guard = h.active_session.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = guard.as_ref()
                && slot.session.peer_auth_id() == Some(pid)
            {
                slot.peer_permission_tier
                    .store(parsed_tier.as_u8(), Ordering::Release);
            }
        }
        updated
    })
}

/// Emergency security reset: revokes ALL persistently authorized clients, closes any active
/// session immediately, and rotates the host pairing token. Copies the new NUL-terminated token
/// into `out_buf` when non-null.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`; when `out_buf` is non-null,
/// it must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_revoke_all_peers(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        let Ok((_, token)) = h.server.revoke_all_authorized_peers_and_rotate() else {
            if !out_buf.is_null() && out_len > 0 {
                unsafe { *out_buf = 0 };
            }
            return 0;
        };
        if let Some(slot) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            slot.session.close();
        }
        copy_c_string(&token, out_buf, out_len)
    })
}

/// Enables or disables mutual peer authentication enforcement on `handle`.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_auth_policy(
    handle: *const VelaServerHandle,
    enforced: bool,
) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        h.server.set_auth_enforced(enforced);
        true
    })
}

/// Configures the persistent directory for client Ed25519 TLS & P2P identities.
/// Passing NULL or an empty string switches to a fresh ephemeral identity.
///
/// # Safety
/// When non-null, `dir_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_set_identity_dir(dir_path: *const c_char) -> bool {
    ffi_guard(false, || {
        let dir = if dir_path.is_null() {
            None
        } else {
            let Ok(s) = (unsafe { CStr::from_ptr(dir_path) }).to_str() else {
                return false;
            };
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        };
        vela_transport::set_client_identity_dir(dir).is_ok()
    })
}

/// Copies the active client Ed25519 TLS certificate SHA-256 hex fingerprint into `out_buf`.
///
/// # Safety
/// `out_buf` must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_fingerprint(out_buf: *mut c_char, out_len: usize) -> usize {
    ffi_guard(0, || {
        let Ok(id) = vela_transport::default_client_identity() else {
            return 0;
        };
        copy_c_string(&id.fingerprint_hex(), out_buf, out_len)
    })
}

/// Authorizes an incoming file transfer (`transfer_id`, bounded to `max_size_bytes <= 512 MiB`)
/// on the active session before `accept_file_stream` creates any temp file on disk.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_authorize_file_transfer(
    handle: *const VelaServerHandle,
    transfer_id: u64,
    max_size_bytes: u64,
) -> bool {
    ffi_guard(false, || {
        if max_size_bytes > MAX_INCOMING_FILE_BYTES {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(auth_map) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.authorized_file_transfers.clone())
        else {
            return false;
        };
        let mut allowed = auth_map.lock().unwrap_or_else(|e| e.into_inner());
        allowed.insert(transfer_id, max_size_bytes);
        true
    })
}

/// Sets the destination directory for incoming peer file transfers.
/// When set, each active session accepts incoming file streams and emits `VELA_EVENT_FILE_RECEIVED`.
///
/// # Safety
/// `handle` must be null or a live server handle; `dir_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_file_download_dir(
    handle: *const VelaServerHandle,
    dir_path: *const c_char,
) -> bool {
    ffi_guard(false, || {
        if dir_path.is_null() {
            return false;
        }
        let Ok(path_str) = (unsafe { CStr::from_ptr(dir_path) }).to_str() else {
            return false;
        };
        if path_str.is_empty() {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        *h.download_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(PathBuf::from(path_str));
        h.download_dir_notify.notify_waiters();
        true
    })
}

/// Streams a local file to the active client over a secondary bidi QUIC stream,
/// sending `ControlMessage::FileProgress` at start and completion/failure via the ordered control pump.
///
/// # Safety
/// `handle` must be null or a live server handle; `file_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_file(
    handle: *const VelaServerHandle,
    transfer_id: u64,
    file_path: *const c_char,
) -> bool {
    ffi_guard(false, || {
        if file_path.is_null() {
            return false;
        }
        let Ok(path_str) = (unsafe { CStr::from_ptr(file_path) }).to_str() else {
            return false;
        };
        if path_str.is_empty() {
            return false;
        }
        let path = PathBuf::from(path_str);
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let total_bytes = meta.len();

        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(rt_handle) = h.rt.handle() else {
            return false;
        };
        let Some((sess, control_tx)) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| (s.session.clone(), s.control_tx.clone()))
        else {
            return false;
        };

        let local_cb = h.cb.clone();
        rt_handle.spawn(async move {
            let start_msg = ControlMessage::FileProgress {
                transfer_id,
                bytes_done: 0,
                total_bytes,
                done: false,
                error: String::new(),
            };
            let _ = control_tx.send(start_msg.clone()).await;
            if let Ok(json) = serde_json::to_vec(&start_msg) {
                local_cb.emit(VELA_EVENT_CONTROL_JSON, &json);
            }

            let progress_tx = control_tx.clone();
            let progress_cb = local_cb.clone();
            let done_msg = match sess
                .send_file_stream_with_progress(transfer_id, &path, move |bytes_done, total| {
                    let progress_msg = ControlMessage::FileProgress {
                        transfer_id,
                        bytes_done,
                        total_bytes: total,
                        done: false,
                        error: String::new(),
                    };
                    let _ = progress_tx.try_send(progress_msg.clone());
                    if let Ok(json) = serde_json::to_vec(&progress_msg) {
                        progress_cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                    }
                })
                .await
            {
                Ok((sent_bytes, _sha)) => ControlMessage::FileProgress {
                    transfer_id,
                    bytes_done: sent_bytes,
                    total_bytes: sent_bytes,
                    done: true,
                    error: String::new(),
                },
                Err(e) => ControlMessage::FileProgress {
                    transfer_id,
                    bytes_done: 0,
                    total_bytes,
                    done: true,
                    error: e.to_string(),
                },
            };
            let _ = control_tx.send(done_msg.clone()).await;
            if let Ok(json) = serde_json::to_vec(&done_msg) {
                local_cb.emit(VELA_EVENT_CONTROL_JSON, &json);
            }
        });
        true
    })
}

/// Returns the bound UDP port of the server.
///
/// # Safety
/// `handle` must be null or a handle returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_port(handle: *const VelaServerHandle) -> u16 {
    ffi_guard(0, || {
        lookup_server_handle(handle).map(|h| h.port).unwrap_or(0)
    })
}

/// Enqueues a JSON-encoded `ControlMessage` onto the active session's strictly ordered FIFO pump.
///
/// # Safety
/// `handle` must be null or a live server handle; `json_utf8` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_control_json(
    handle: *const VelaServerHandle,
    json_utf8: *const u8,
    len: usize,
) -> bool {
    ffi_guard(false, || {
        if json_utf8.is_null() || len == 0 {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let raw = unsafe { slice::from_raw_parts(json_utf8, len) };
        let Some(msg) = parse_control_json(raw) else {
            return false;
        };
        let Some(control_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.control_tx.clone())
        else {
            return false;
        };
        control_tx.try_send(msg).is_ok()
    })
}

/// Updates the host's live direct network endpoints JSON (`lan_ipv4`, `tailscale_ip`,
/// `global_ipv6s`, `port`) stored on `handle`. Accepts both flat JSON (with or without
/// `"type":"host_direct_endpoints"`) and externally-tagged `{"HostDirectEndpoints":{...}}`.
///
/// Immediately pushes `ControlMessage::HostDirectEndpoints` to the active connected session ONLY
/// when the peer has already negotiated `vela-rtc` capabilities (`is_rtc_peer_capable() == true`).
/// Legacy v0.1..v0.8.0 clients that never advertise `RtcMediaCapabilities` NEVER receive
/// discriminant 60.
///
/// # Safety
/// `handle` must be null or a live server handle; `json_ptr` must be readable for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_direct_endpoints(
    handle: *const VelaServerHandle,
    json_ptr: *const u8,
    json_len: usize,
) -> bool {
    ffi_guard(false, || {
        if json_ptr.is_null() || json_len == 0 || json_len > MAX_DIRECT_ENDPOINTS_JSON_BYTES {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let raw = unsafe { slice::from_raw_parts(json_ptr, json_len) };
        let Some(msg) = parse_direct_endpoints_json(raw, h.port) else {
            return false;
        };
        {
            let mut guard = h.direct_endpoints.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(msg.clone());
        }
        let target = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|slot| {
                (
                    slot.session.clone(),
                    slot.control_tx.clone(),
                    slot.direct_endpoints_pushed.clone(),
                )
            });
        if let Some((session, control_tx, pushed)) = target
            && session.is_rtc_peer_capable()
        {
            pushed.store(true, Ordering::Release);
            let _ = control_tx.try_send(msg);
        }
        true
    })
}

/// Enqueues a single encoded video frame on a unidirectional QUIC stream in strict FIFO call order,
/// returning a granular `VELA_SEND_*` status code (`0=OK`, `1=QUEUE_FULL`, `2=DISCONNECTED`,
/// `3=INVALID_ARG`). Reserves queue capacity BEFORE copying `payload` so backpressure incurs zero
/// wasted allocations and callers can request an IDR when a reference frame cannot be enqueued.
///
/// # Safety
/// `handle` must be null or a live server handle; `payload` must be readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_video_ex(
    handle: *const VelaServerHandle,
    gop_id: u32,
    frame_id: u32,
    pts_us: u64,
    width: u16,
    height: u16,
    codec: u8,
    flags: u8,
    payload: *const u8,
    payload_len: usize,
) -> i32 {
    ffi_guard(VELA_SEND_INVALID_ARG, || {
        if payload.is_null() || payload_len == 0 {
            return VELA_SEND_INVALID_ARG;
        }
        let Ok(codec) = VideoCodec::try_from(codec) else {
            return VELA_SEND_INVALID_ARG;
        };
        let Some(h) = lookup_server_handle(handle) else {
            return VELA_SEND_DISCONNECTED;
        };
        let Some(video_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.video_tx.clone())
        else {
            return VELA_SEND_DISCONNECTED;
        };
        match video_tx.try_reserve() {
            Ok(permit) => {
                let data =
                    Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) });
                let header = VideoFrameHeader {
                    gop_id,
                    frame_id,
                    pts_us,
                    width,
                    height,
                    codec,
                    flags,
                };
                permit.send((header, data));
                VELA_SEND_OK
            }
            Err(mpsc::error::TrySendError::Full(())) => VELA_SEND_QUEUE_FULL,
            Err(mpsc::error::TrySendError::Closed(())) => VELA_SEND_DISCONNECTED,
        }
    })
}

/// Enqueues a single encoded video frame on a unidirectional QUIC stream in strict FIFO call order.
/// Preserves legacy `bool` ABI; delegates to [`vela_server_send_video_ex`].
///
/// # Safety
/// `handle` must be null or a live server handle; `payload` must be readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_video(
    handle: *const VelaServerHandle,
    gop_id: u32,
    frame_id: u32,
    pts_us: u64,
    width: u16,
    height: u16,
    codec: u8,
    flags: u8,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    unsafe {
        vela_server_send_video_ex(
            handle,
            gop_id,
            frame_id,
            pts_us,
            width,
            height,
            codec,
            flags,
            payload,
            payload_len,
        ) == VELA_SEND_OK
    }
}

/// Enqueues a crisp still-sharpness frame asynchronously at lower priority than live video.
///
/// # Safety
/// `handle` must be null or a live server handle; `payload` must be readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_still(
    handle: *const VelaServerHandle,
    gop_id: u32,
    frame_id: u32,
    width: u16,
    height: u16,
    format: u8,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    ffi_guard(false, || {
        if payload.is_null() || payload_len == 0 {
            return false;
        }
        let Ok(format) = StillFormat::try_from(format) else {
            return false;
        };
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(still_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.still_tx.clone())
        else {
            return false;
        };
        let Ok(permit) = still_tx.try_reserve() else {
            return false;
        };
        let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) });
        let header = StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format,
        };
        permit.send((header, data));
        true
    })
}

/// Enqueues a single encoded audio frame (Opus or PCM16) onto the active session's ordered FIFO
/// freshness pump (head-drops oldest stale audio when the 8-frame ceiling fills).
///
/// # Safety
/// `handle` must be null or a live server handle; `payload` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_audio_frame(
    handle: *const VelaServerHandle,
    seq: u32,
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    codec: u8,
    payload: *const u8,
    len: usize,
) -> bool {
    ffi_guard(false, || {
        if payload.is_null() || len == 0 || len > MAX_AUDIO_FRAME_BYTES {
            return false;
        }
        let Ok(codec) = AudioCodec::try_from(codec) else {
            return false;
        };
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(audio_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.audio_tx.clone())
        else {
            return false;
        };
        let Ok(permit) = audio_tx.try_reserve() else {
            return false;
        };
        let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, len) });
        let header = AudioFrameHeader {
            seq,
            pts_us,
            sample_rate,
            channels,
            codec,
        };
        permit.send((header, data))
    })
}

/// Enqueues a client-rendered cursor update (position/visibility + optional PNG bitmap).
/// `png_bytes` may be null when `png_len == 0`.
///
/// # Safety
/// `handle` must be null or a live server handle; when `png_len > 0`, `png_bytes` must be readable
/// for `png_len` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vela_server_send_cursor_update(
    handle: *const VelaServerHandle,
    visible: bool,
    hot_x: u16,
    hot_y: u16,
    width: u16,
    height: u16,
    x_norm: f32,
    y_norm: f32,
    shape_hash: u64,
    png_bytes: *const u8,
    png_len: usize,
) -> bool {
    unsafe {
        vela_server_send_cursor_update_ex(
            handle, visible, hot_x, hot_y, width, height, x_norm, y_norm, shape_hash, png_bytes,
            png_len, visible, 0,
        )
    }
}

/// Extended cursor update C-ABI carrying `in_bounds` (preserving real display coordinates across
/// typing auto-hide) and `input_echo_seq` (16-bit causal echo of the latest applied `FastInput`
/// `aux` sequence number).
///
/// # Safety
/// `handle` must be null or a live server handle; when `png_len > 0`, `png_bytes` must be readable
/// for `png_len` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vela_server_send_cursor_update_ex(
    handle: *const VelaServerHandle,
    visible: bool,
    hot_x: u16,
    hot_y: u16,
    width: u16,
    height: u16,
    x_norm: f32,
    y_norm: f32,
    shape_hash: u64,
    png_bytes: *const u8,
    png_len: usize,
    in_bounds: bool,
    input_echo_seq: u16,
) -> bool {
    ffi_guard(false, || {
        if png_len > MAX_CURSOR_IMAGE_BYTES || (png_len > 0 && png_bytes.is_null()) {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(cursor_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.cursor_tx.clone())
        else {
            return false;
        };
        let Ok(permit) = cursor_tx.try_reserve() else {
            return false;
        };
        let png = if png_len > 0 {
            Bytes::copy_from_slice(unsafe { slice::from_raw_parts(png_bytes, png_len) })
        } else {
            Bytes::new()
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
            in_bounds: visible || in_bounds,
            input_echo_seq,
        };
        permit.send((hdr, png));
        true
    })
}

/// Dynamically updates the active session's ABR frame-rate and bitrate ceilings
/// (up to 120 fps / 50_000 kbps).
///
/// # Safety
/// `handle` must be null or a live server handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_target_fps_cap(
    handle: *const VelaServerHandle,
    max_fps: u8,
    max_bitrate_kbps: u32,
) -> bool {
    ffi_guard(false, || {
        if max_fps == 0 || max_bitrate_kbps == 0 {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(session) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.session.clone())
        else {
            return false;
        };
        let _ = session.set_abr_caps(max_bitrate_kbps, max_fps);
        true
    })
}

/// Returns the active session's lock-free `VelaRtc` pacer queued wire delay in milliseconds
/// (`0` on LAN `StreamPerFrame` sessions or when idle/disconnected) so host capture ingress can
/// skip raw frames prior to encoding when a constrained 5G/WAN link builds backlog.
///
/// # Safety
/// `handle` must be null or a live server handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_video_queue_delay_ms(handle: *const VelaServerHandle) -> u32 {
    ffi_guard(0, || {
        let Some(h) = lookup_server_handle(handle) else {
            return 0;
        };
        h.active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |s| s.session.rtc_pacer_queue_delay_ms())
    })
}

/// Enqueues a low-priority offloaded binary asset (`0x07`, asset_kind: 1=AppIcon,
/// 2=WindowThumbnail, 3=ClipboardImage) strictly below live video priority.
///
/// # Safety
/// `handle` must be null or a live server handle; when `payload_len > 0`, `payload` must be
/// readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_binary_asset(
    handle: *const VelaServerHandle,
    asset_kind: u8,
    asset_id: u64,
    flags: u16,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    ffi_guard(false, || {
        if payload_len > MAX_BINARY_ASSET_BYTES || (payload_len > 0 && payload.is_null()) {
            return false;
        }
        let Ok(kind) = AssetKind::try_from(asset_kind) else {
            return false;
        };
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some(asset_tx) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.asset_tx.clone())
        else {
            return false;
        };
        let Ok(permit) = asset_tx.try_reserve() else {
            return false;
        };
        let data = if payload_len > 0 {
            Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) })
        } else {
            Bytes::new()
        };
        let hdr = AssetFrameHeader {
            asset_kind: kind,
            asset_id,
            flags,
            payload_len: data.len() as u32,
        };
        permit.send((hdr, data));
        true
    })
}

/// Stops a server handle returned by `vela_server_start*`, removing it from the thread-safe handle
/// table, gating and draining all in-flight C callbacks so `userdata` is guaranteed never accessed
/// after return, and shutting down the runtime cleanly. Double-stop is a safe no-op.
///
/// # Safety
/// `handle` may be null or any value previously returned by `vela_server_start*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_stop(handle: *mut VelaServerHandle) {
    ffi_guard((), || {
        let Some(h) = remove_server_handle(handle) else {
            return;
        };
        h.barrier.mark_stopped();
        if let Some(slot) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            slot.session.close();
        }
        h.server.close();
        h.barrier.drain();
        h.rt.shutdown();
        drop(h);
    });
}

// ============================================================================
// Shared `vela-domain` security & sanitization C-ABI helpers
// ============================================================================

pub(crate) fn verify_ed25519_flexible(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    if public_key.len() == 32 && signature.len() == 64 {
        return vela_domain::verify_manifest_ed25519(public_key, message, signature).is_ok();
    }
    let Ok(pk_str) = std::str::from_utf8(public_key) else {
        return false;
    };
    let Ok(sig_str) = std::str::from_utf8(signature) else {
        return false;
    };
    vela_domain::verify_manifest_ed25519_encoded(pk_str, message, sig_str).is_ok()
}

/// Verifies an Ed25519 signature over `message`.
/// Accepts either raw 32-byte public key + raw 64-byte signature, or UTF-8 hex/base64 encoded
/// key/signature bytes. Never panics; returns false on any malformed input or bad signature.
///
/// # Safety
/// `public_key`, `message` (when `message_len > 0`), and `signature` must be valid readable buffers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_domain_verify_manifest_ed25519(
    public_key: *const u8,
    public_key_len: usize,
    message: *const u8,
    message_len: usize,
    signature: *const u8,
    signature_len: usize,
) -> bool {
    ffi_guard(false, || {
        if public_key.is_null()
            || public_key_len == 0
            || signature.is_null()
            || signature_len == 0
            || (message_len > 0 && message.is_null())
        {
            return false;
        }
        let pk = unsafe { slice::from_raw_parts(public_key, public_key_len) };
        let msg = if message_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(message, message_len) }
        };
        let sig = unsafe { slice::from_raw_parts(signature, signature_len) };
        verify_ed25519_flexible(pk, msg, sig)
    })
}

/// Sanitizes an untrusted peer filename into `out_buf` (NUL-terminated UTF-8).
/// Returns bytes written (excluding NUL), or 0 on invalid arguments.
///
/// # Safety
/// `raw_name` must be a valid NUL-terminated C string; `out_buf` must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_domain_sanitize_filename(
    raw_name: *const c_char,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        if raw_name.is_null() || out_buf.is_null() || out_len == 0 {
            return 0;
        }
        let raw = unsafe { CStr::from_ptr(raw_name) }.to_string_lossy();
        let clean = vela_domain::sanitize_filename(&raw);
        copy_c_string(&clean, out_buf, out_len)
    })
}

// ============================================================================
// Desktop / Cross-Platform Client Mode C-ABI (HandleTable + CallbackCtx + SafeRuntime)
// ============================================================================

struct VelaClientInner {
    rt: SafeRuntime,
    session: Arc<VelaSession>,
    control_tx: mpsc::Sender<ControlMessage>,
    fast_input_tx: FastInputSender,
    client_audio_tx: mpsc::Sender<(AudioFrameHeader, Bytes)>,
    asset_tx: mpsc::Sender<(AssetFrameHeader, Bytes)>,
    barrier: Arc<CallbackBarrier>,
    video_split_cb: Arc<Mutex<Option<(VelaClientVideoSplitCallbackFn, usize)>>>,
}

static NEXT_CLIENT_C_HANDLE_ID: AtomicUsize = AtomicUsize::new(1);
static CLIENT_C_HANDLES: LazyLock<RwLock<HashMap<usize, Arc<VelaClientInner>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn allocate_client_c_id() -> usize {
    loop {
        let id = NEXT_CLIENT_C_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn register_client_c_handle(inner: Arc<VelaClientInner>) -> *mut VelaClientHandle {
    let id = allocate_client_c_id();
    CLIENT_C_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, inner);
    id as *mut VelaClientHandle
}

fn lookup_client_c_handle(handle: *const VelaClientHandle) -> Option<Arc<VelaClientInner>> {
    let id = handle as usize;
    if id == 0 {
        return None;
    }
    CLIENT_C_HANDLES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
}

fn remove_client_c_handle(handle: *mut VelaClientHandle) -> Option<Arc<VelaClientInner>> {
    let id = handle as usize;
    if id == 0 {
        return None;
    }
    CLIENT_C_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
}

fn parse_optional_cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Connects a Vela QUIC client to comma-separated `candidates_csv` and/or `p2p_endpoint_id`
/// with optional SHA-256 hex certificate pinning. Uses the persistent Ed25519 client identity
/// configured by `vela_client_set_identity_dir`.
///
/// # Safety
/// Non-null string arguments must be valid NUL-terminated UTF-8 C strings.
/// `userdata` must remain valid until `vela_client_disconnect` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_connect(
    candidates_csv: *const c_char,
    pinned_fp_hex: *const c_char,
    p2p_endpoint_id: *const c_char,
    cb: VelaClientEventCallback,
    userdata: *mut c_void,
) -> *mut VelaClientHandle {
    ffi_guard(std::ptr::null_mut(), || {
        let Some(cb_fn) = cb else {
            return std::ptr::null_mut();
        };
        let mut candidates = Vec::new();
        if let Some(csv) = parse_optional_cstr(candidates_csv) {
            for part in csv.split(',') {
                let trimmed = part.trim();
                if let Ok(addr) = trimmed.parse::<SocketAddr>() {
                    candidates.push(addr);
                }
            }
        }
        let pinned_fp = parse_optional_cstr(pinned_fp_hex);
        let p2p_id = parse_optional_cstr(p2p_endpoint_id);
        let p2p_enabled = p2p_id.is_some();

        if candidates.is_empty() && !p2p_enabled {
            return std::ptr::null_mut();
        }

        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("vela-client-quic")
            .build()
        else {
            return std::ptr::null_mut();
        };

        let barrier = Arc::new(CallbackBarrier::new());
        let cb_ctx = CallbackCtx {
            cb: cb_fn,
            userdata: userdata as usize,
            barrier: barrier.clone(),
        };

        let timeout = if p2p_enabled {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(5)
        };

        let connect_res = rt.block_on(async {
            // Desktop Viewer runs in the same process as VelaHost (which listens locally on
            // 127.0.0.1:47891 for Android USB ADB reverse), so never dial the local USB bridge.
            connect_race_with_p2p_and_usb(
                &candidates,
                pinned_fp.as_deref(),
                p2p_id.as_deref(),
                p2p_enabled,
                None,
                None,
                timeout,
            )
            .await
        });

        let (session, remote_label, host_fp) = match connect_res {
            Ok(v) => v,
            Err(e) => {
                let reason = format!("connect failed: {e}");
                cb_ctx.emit(VELA_CLIENT_EVENT_DISCONNECTED, reason.as_bytes());
                rt.shutdown_background();
                return std::ptr::null_mut();
            }
        };

        let session = Arc::new(session);
        let connected_json = serde_json::json!({
            "remote": remote_label,
            "fingerprint": host_fp,
        });
        if let Ok(bytes) = serde_json::to_vec(&connected_json) {
            cb_ctx.emit(VELA_CLIENT_EVENT_CONNECTED, &bytes);
        }

        // Strictly ordered bounded FIFO sender pumps (zero per-message `rt.spawn`).
        let (control_tx, mut control_rx) = mpsc::channel::<ControlMessage>(256);
        let (fast_input_tx, mut fast_input_rx) = fast_input_channel(256);
        let (client_audio_tx, mut client_audio_rx) = mpsc::channel::<(AudioFrameHeader, Bytes)>(64);
        let (asset_tx, mut asset_rx) = mpsc::channel::<(AssetFrameHeader, Bytes)>(16);

        let ctrl_send_sess = session.clone();
        let ctrl_send_handle = rt.spawn(async move {
            while let Some(msg) = control_rx.recv().await {
                if ctrl_send_sess.send_control(&msg).await.is_err() && ctrl_send_sess.is_closed() {
                    break;
                }
            }
        });

        let fast_send_sess = session.clone();
        let fast_send_handle = rt.spawn(async move {
            while let Some(pkt) = fast_input_rx.recv().await {
                if fast_send_sess.send_fast_input(pkt).await.is_err() && fast_send_sess.is_closed()
                {
                    break;
                }
            }
        });

        let mic_send_sess = session.clone();
        let mic_send_handle = rt.spawn(async move {
            while let Some((hdr, payload)) = client_audio_rx.recv().await {
                if mic_send_sess
                    .send_client_audio_frame(hdr, payload)
                    .await
                    .is_err()
                    && mic_send_sess.is_closed()
                {
                    break;
                }
            }
        });

        let asset_send_sess = session.clone();
        let asset_send_handle = rt.spawn(async move {
            while let Some((hdr, payload)) = asset_rx.recv().await {
                if asset_send_sess
                    .send_binary_asset(hdr, payload)
                    .await
                    .is_err()
                    && asset_send_sess.is_closed()
                {
                    break;
                }
            }
        });

        // Media receive loop (Video 0x01, Still 0x02, Audio 0x03)
        let media_sess = session.clone();
        let media_cb = cb_ctx.clone();
        let video_split_cb: Arc<Mutex<Option<(VelaClientVideoSplitCallbackFn, usize)>>> =
            Arc::new(Mutex::new(None));
        let media_split_cb = video_split_cb.clone();
        let media_handle = rt.spawn(async move {
            while let Ok(item) = media_sess.recv_media().await {
                match item {
                    ReceivedMedia::Video { header, payload } => {
                        let split = *media_split_cb.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some((cb_fn, ud)) = split {
                            media_cb.barrier.run(|| {
                                cb_fn(
                                    ud as *mut c_void,
                                    header.gop_id,
                                    header.frame_id,
                                    header.pts_us,
                                    header.width,
                                    header.height,
                                    header.codec as u8,
                                    header.flags,
                                    payload.as_ptr(),
                                    payload.len(),
                                );
                            });
                        } else {
                            let mut buf =
                                BytesMut::with_capacity(VideoFrameHeader::WIRE_LEN + payload.len());
                            header.encode_body(&mut buf);
                            buf.extend_from_slice(&payload);
                            media_cb.emit(VELA_CLIENT_EVENT_VIDEO_FRAME, &buf);
                        }
                    }
                    ReceivedMedia::Still { header, payload } => {
                        let mut buf =
                            BytesMut::with_capacity(StillFrameHeader::WIRE_LEN + payload.len());
                        header.encode_body(&mut buf);
                        buf.extend_from_slice(&payload);
                        media_cb.emit(VELA_CLIENT_EVENT_STILL_FRAME, &buf);
                    }
                    ReceivedMedia::Audio { header, payload } => {
                        let mut buf =
                            BytesMut::with_capacity(AudioFrameHeader::WIRE_LEN + payload.len());
                        header.encode_body(&mut buf);
                        buf.extend_from_slice(&payload);
                        media_cb.emit(VELA_CLIENT_EVENT_AUDIO_FRAME, &buf);
                    }
                }
            }
        });

        // Cursor receive loop (0x06 uni-stream + QUIC position datagrams)
        let cur_sess = session.clone();
        let cur_cb = cb_ctx.clone();
        let cursor_handle = rt.spawn(async move {
            while let Ok((hdr, png)) = cur_sess.recv_cursor_update().await {
                let mut buf = BytesMut::with_capacity(CursorUpdateHeader::WIRE_LEN + png.len());
                hdr.encode(&mut buf);
                if !png.is_empty() {
                    buf.extend_from_slice(&png);
                }
                cur_cb.emit(VELA_CLIENT_EVENT_CURSOR_UPDATE, &buf);
            }
        });

        // Binary asset receive loop (`0x07`)
        let asset_recv_sess = session.clone();
        let asset_recv_cb = cb_ctx.clone();
        let asset_recv_handle = rt.spawn(async move {
            while let Ok((hdr, payload)) = asset_recv_sess.recv_binary_asset().await {
                let mut buf = BytesMut::with_capacity(AssetFrameHeader::WIRE_LEN + payload.len());
                hdr.encode_body(&mut buf);
                buf.extend_from_slice(&payload);
                asset_recv_cb.emit(VELA_CLIENT_EVENT_BINARY_ASSET, &buf);
            }
        });

        // 0x09 RtcCapabilities uni-stream receive loop
        let rtc_caps_recv_sess = session.clone();
        let rtc_caps_recv_cb = cb_ctx.clone();
        let rtc_caps_recv_handle = rt.spawn(async move {
            while let Ok(caps) = rtc_caps_recv_sess.recv_rtc_capabilities().await {
                if let Ok(json) = serde_json::to_vec(&caps.into_control_message()) {
                    rtc_caps_recv_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
                }
            }
        });

        // Control receive loop (drives session disconnect cleanup)
        let ctrl_recv_sess = session.clone();
        let ctrl_cb = cb_ctx.clone();
        rt.spawn(async move {
            let mut sent_rtc_caps = false;
            let reason = loop {
                match ctrl_recv_sess.recv_control().await {
                    Ok(ControlMessage::Disconnect) => {
                        if let Ok(json) = serde_json::to_vec(&ControlMessage::Disconnect) {
                            ctrl_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
                        }
                        break "peer disconnected".to_string();
                    }
                    Ok(msg) => {
                        match &msg {
                            ControlMessage::HelloAck { .. } if !sent_rtc_caps => {
                                // Advertise vela-rtc over UniStreamKind::RtcCapabilities (0x09),
                                // NEVER Stream-0 discriminant 59, so legacy v0.6/v0.7 hosts safely
                                // drop 0x09 without failing Stream-0 postcard decode.
                                sent_rtc_caps = true;
                                let caps_sess = ctrl_recv_sess.clone();
                                tokio::spawn(async move {
                                    let _ = caps_sess
                                        .send_rtc_capabilities_stream(
                                            VelaSession::local_rtc_capabilities_header(),
                                        )
                                        .await;
                                });
                            }
                            ControlMessage::RtcMediaCapabilities {
                                version,
                                max_datagram_bytes,
                                fec_schemes,
                                adaptive_enabled,
                            } => {
                                ctrl_recv_sess.set_peer_rtc_capabilities(
                                    *version,
                                    *max_datagram_bytes,
                                    *fec_schemes,
                                    *adaptive_enabled,
                                );
                            }
                            _ => {}
                        }
                        if let Ok(json) = serde_json::to_vec(&msg) {
                            ctrl_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
                        }
                    }
                    Err(e) => break format!("control closed: {e}"),
                }
            };
            ctrl_send_handle.abort();
            fast_send_handle.abort();
            mic_send_handle.abort();
            asset_send_handle.abort();
            rtc_caps_recv_handle.abort();
            media_handle.abort();
            cursor_handle.abort();
            asset_recv_handle.abort();
            ctrl_cb.emit(VELA_CLIENT_EVENT_DISCONNECTED, reason.as_bytes());
        });

        register_client_c_handle(Arc::new(VelaClientInner {
            rt: SafeRuntime::new(rt),
            session,
            control_tx,
            fast_input_tx,
            client_audio_tx,
            asset_tx,
            barrier,
            video_split_cb,
        }))
    })
}

/// Registers (or clears when `cb` is NULL) a zero-concat split-slice video callback on a live
/// client handle so macOS/native viewers receive decoded header fields + borrowed Annex-B bytes
/// directly without intermediate header+payload concatenation copies.
///
/// # Safety
/// `handle` must be null or a live client handle returned by `vela_client_connect`.
/// `userdata` must remain valid until cleared or `vela_client_disconnect` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_set_video_split_callback(
    handle: *const VelaClientHandle,
    cb: VelaClientVideoSplitCallback,
    userdata: *mut c_void,
) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let mut guard = h.video_split_cb.lock().unwrap_or_else(|e| e.into_inner());
        *guard = cb.map(|f| (f, userdata as usize));
        true
    })
}

/// Disconnects and destroys a client handle returned by `vela_client_connect`, gating and draining
/// all in-flight C callbacks so `userdata` is guaranteed never accessed after return.
/// Double-disconnect is a safe no-op.
///
/// # Safety
/// `handle` may be null or any value previously returned by `vela_client_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_disconnect(handle: *mut VelaClientHandle) {
    ffi_guard((), || {
        let Some(h) = remove_client_c_handle(handle) else {
            return;
        };
        *h.video_split_cb.lock().unwrap_or_else(|e| e.into_inner()) = None;
        h.barrier.mark_stopped();
        h.session.close();
        h.barrier.drain();
        h.rt.shutdown();
        drop(h);
    });
}

/// Enqueues a JSON-encoded `ControlMessage` onto the client's strictly ordered FIFO control pump.
///
/// # Safety
/// `handle` must be null or a live client handle; `json_utf8` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_send_control_json(
    handle: *const VelaClientHandle,
    json_utf8: *const u8,
    len: usize,
) -> bool {
    ffi_guard(false, || {
        if json_utf8.is_null() || len == 0 {
            return false;
        }
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let raw = unsafe { slice::from_raw_parts(json_utf8, len) };
        let Some(msg) = parse_control_json(raw) else {
            return false;
        };
        h.control_tx.try_send(msg).is_ok()
    })
}

/// Enqueues a high-rate binary `FastInputPacket` (`op`: 1=PointerMove, 2=PointerDelta, 3=Scroll,
/// 4=Stylus, 5=GamepadState) onto the client's ordered pump (coalesced pointer/stylus/analog
/// gamepad motion uses QUIC datagrams). Use `vela_client_send_fast_input_ex` when `aux` or `f4`
/// must be populated (e.g. `GamepadState` button bitmask & packed triggers).
///
/// # Safety
/// `handle` must be null or a live client handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_send_fast_input(
    handle: *const VelaClientHandle,
    op: u8,
    flags: u8,
    a: f32,
    b: f32,
    c: f32,
    d: f32,
) -> bool {
    unsafe { vela_client_send_fast_input_ex(handle, op, flags, 0, a, b, c, d, 0.0) }
}

/// Enqueues a full 24-byte binary `FastInputPacket` (`op`: 1=PointerMove, 2=PointerDelta,
/// 3=Scroll, 4=Stylus, 5=GamepadState) preserving `flags`, `aux`, and `f0..f4`.
///
/// # Safety
/// `handle` must be null or a live client handle.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vela_client_send_fast_input_ex(
    handle: *const VelaClientHandle,
    op: u8,
    flags: u8,
    aux: u16,
    f0: f32,
    f1: f32,
    f2: f32,
    f3: f32,
    f4: f32,
) -> bool {
    ffi_guard(false, || {
        if FastInputOp::try_from(op).is_err() {
            return false;
        }
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let pkt = FastInputPacket {
            op,
            flags,
            aux,
            f0,
            f1,
            f2,
            f3,
            f4,
        };
        h.fast_input_tx
            .send_or_enqueue(pkt, |p| h.session.try_send_fast_input_datagram(p))
    })
}

/// Returns the live QUIC transport smoothed RTT in milliseconds for an active client handle,
/// or `0` if `handle` is null or disconnected.
///
/// # Safety
/// `handle` must be null or a live client handle returned by `vela_client_connect*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_rtt_ms(handle: *const VelaClientHandle) -> u32 {
    ffi_guard(0, || {
        let Some(h) = lookup_client_c_handle(handle) else {
            return 0;
        };
        h.session.live_rtt_ms()
    })
}

/// Enqueues a Client -> Host virtual-microphone Opus audio packet (`0x08`) onto the client's
/// strictly ordered FIFO pump.
///
/// # Safety
/// `handle` must be null or a live client handle; `payload` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_send_client_audio(
    handle: *const VelaClientHandle,
    seq: u32,
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    payload: *const u8,
    len: usize,
) -> bool {
    ffi_guard(false, || {
        if payload.is_null()
            || len == 0
            || len > MAX_AUDIO_FRAME_BYTES
            || sample_rate == 0
            || channels == 0
        {
            return false;
        }
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, len) });
        let hdr = AudioFrameHeader {
            seq,
            pts_us,
            sample_rate,
            channels,
            codec: AudioCodec::Opus,
        };
        h.client_audio_tx.try_send((hdr, data)).is_ok()
    })
}

/// Enqueues a Client -> Host low-priority binary asset (`0x07`) onto the client's ordered pump.
///
/// # Safety
/// `handle` must be null or a live client handle; when `payload_len > 0`, `payload` must be
/// readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_send_binary_asset(
    handle: *const VelaClientHandle,
    asset_kind: u8,
    asset_id: u64,
    flags: u16,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    ffi_guard(false, || {
        if payload_len > MAX_BINARY_ASSET_BYTES || (payload_len > 0 && payload.is_null()) {
            return false;
        }
        let Ok(kind) = AssetKind::try_from(asset_kind) else {
            return false;
        };
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let data = if payload_len > 0 {
            Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) })
        } else {
            Bytes::new()
        };
        let hdr = AssetFrameHeader {
            asset_kind: kind,
            asset_id,
            flags,
            payload_len: data.len() as u32,
        };
        h.asset_tx.try_send((hdr, data)).is_ok()
    })
}

/// Rebinds the client's underlying UDP socket / notifies `iroh` after a network interface switch.
///
/// # Safety
/// `handle` must be null or a live client handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_rebind_network(handle: *const VelaClientHandle) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let Some(rt_handle) = h.rt.handle() else {
            return false;
        };
        let sess = h.session.clone();
        rt_handle.spawn(async move {
            let _ = sess.rebind_network().await;
        });
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use vela_protocol::{Orientation, PROTOCOL_VERSION};
    use vela_transport::{
        ClientIdentity, ReceivedMedia, connect_direct_with_identity, connect_race,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    extern "C" fn test_cb(userdata: *mut c_void, event_kind: u32, _data: *const u8, _len: usize) {
        if event_kind == VELA_EVENT_CLIENT_CONNECTED && !userdata.is_null() {
            let flag = unsafe { &*(userdata as *const AtomicBool) };
            flag.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn v02_control_json_schema_matches_swift_and_kotlin() {
        let samples = vec![
            (
                r#"{"HostCapabilities":{"host_os":"macos","audio_supported":true,"p2p_endpoint_id":"ep1","file_transfer_supported":false}}"#,
                ControlMessage::HostCapabilities {
                    host_os: "macos".into(),
                    audio_supported: true,
                    p2p_endpoint_id: "ep1".into(),
                    file_transfer_supported: false,
                },
            ),
            (
                r#"{"SwitchSpace":{"direction":-1}}"#,
                ControlMessage::SwitchSpace { direction: -1 },
            ),
            (
                r#"{"PinchZoom":{"scale_delta":0.15,"x_norm":0.5,"y_norm":0.5}}"#,
                ControlMessage::PinchZoom {
                    scale_delta: 0.15,
                    x_norm: 0.5,
                    y_norm: 0.5,
                },
            ),
            (
                r#"{"AudioControl":{"enabled":true}}"#,
                ControlMessage::AudioControl { enabled: true },
            ),
            (
                r#"{"ClipboardImage":{"mime":"image/png","data_base64":"AAAA","content_hash":"deadbeef"}}"#,
                ControlMessage::ClipboardImage {
                    mime: "image/png".into(),
                    data_base64: "AAAA".into(),
                    content_hash: "deadbeef".into(),
                },
            ),
            (
                r#"{"FileOffer":{"transfer_id":7,"filename":"a.txt","size_bytes":12,"sha256_hex":"abc"}}"#,
                ControlMessage::FileOffer {
                    transfer_id: 7,
                    filename: "a.txt".into(),
                    size_bytes: 12,
                    sha256_hex: "abc".into(),
                },
            ),
            (
                r#"{"FileResponse":{"transfer_id":7,"accepted":true,"reason":""}}"#,
                ControlMessage::FileResponse {
                    transfer_id: 7,
                    accepted: true,
                    reason: String::new(),
                },
            ),
            (
                r#"{"FileProgress":{"transfer_id":7,"bytes_done":6,"total_bytes":12,"done":false,"error":""}}"#,
                ControlMessage::FileProgress {
                    transfer_id: 7,
                    bytes_done: 6,
                    total_bytes: 12,
                    done: false,
                    error: String::new(),
                },
            ),
        ];
        for (json, expected) in samples {
            let parsed: ControlMessage = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, expected);
            let encoded = serde_json::to_string(&expected).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&encoded).unwrap();
            assert_eq!(reparsed, expected);
        }
    }

    #[test]
    fn ffi_send_audio_frame_validates_inputs_and_delivers_over_loopback() {
        let connected = Box::new(AtomicBool::new(false));
        let connected_ptr = &*connected as *const AtomicBool as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(test_cb),
                connected_ptr,
            )
        };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let fp_len = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        assert_eq!(fp_len, 64);
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Reject invalid inputs before client connects
        let sample = b"OPUS_FRAME";
        assert!(!unsafe {
            vela_server_send_audio_frame(
                std::ptr::null(),
                1,
                100,
                48_000,
                2,
                AudioCodec::Opus as u8,
                sample.as_ptr(),
                sample.len(),
            )
        });
        assert!(!unsafe {
            vela_server_send_audio_frame(
                handle,
                1,
                100,
                48_000,
                2,
                99, // invalid codec
                sample.as_ptr(),
                sample.len(),
            )
        });
        assert!(!unsafe {
            vela_server_send_audio_frame(
                handle,
                1,
                100,
                48_000,
                2,
                AudioCodec::Opus as u8,
                sample.as_ptr(),
                0,
            )
        });

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect client");

            // QUIC bidi stream-0 opens on the wire upon first write, completing server accept_bi().
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .expect("open control stream");

            // Wait briefly for server accept callback to register active_session
            for _ in 0..50 {
                if connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(connected.load(Ordering::SeqCst));

            let ok = unsafe {
                vela_server_send_audio_frame(
                    handle,
                    5,
                    55_555,
                    48_000,
                    2,
                    AudioCodec::Opus as u8,
                    sample.as_ptr(),
                    sample.len(),
                )
            };
            assert!(ok);

            match client.recv_media().await.expect("recv audio") {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.seq, 5);
                    assert_eq!(header.pts_us, 55_555);
                    assert_eq!(header.sample_rate, 48_000);
                    assert_eq!(header.channels, 2);
                    assert_eq!(header.codec, AudioCodec::Opus);
                    assert_eq!(&payload[..], sample);
                }
                other => panic!("expected audio, got {other:?}"),
            }
            client.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn ffi_p2p_start_ex_and_file_transfer_callbacks_roundtrip() {
        struct CaptureState {
            connected: AtomicBool,
            file_received_json: Mutex<Option<String>>,
        }

        extern "C" fn capture_cb(
            userdata: *mut c_void,
            event_kind: u32,
            data: *const u8,
            len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const CaptureState) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_FILE_RECEIVED if !data.is_null() && len > 0 => {
                    let s = String::from_utf8_lossy(unsafe { slice::from_raw_parts(data, len) })
                        .into_owned();
                    *st.file_received_json
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(s);
                }
                _ => {}
            }
        }

        let state = Box::new(CaptureState {
            connected: AtomicBool::new(false),
            file_received_json: Mutex::new(None),
        });
        let state_ptr = &*state as *const CaptureState as *mut c_void;

        let temp_root = std::env::temp_dir().join(format!(
            "vela_ffi_p2p_file_test_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&temp_root);
        let cert_dir = temp_root.join("certs");
        let server_dl = temp_root.join("srv_dl");
        let client_dl = temp_root.join("cli_dl");
        std::fs::create_dir_all(&server_dl).unwrap();
        std::fs::create_dir_all(&client_dl).unwrap();

        let bind = CString::new("127.0.0.1:0").unwrap();
        let cert_c = CString::new(cert_dir.to_str().unwrap()).unwrap();
        let handle = unsafe {
            vela_server_start_ex(
                bind.as_ptr(),
                cert_c.as_ptr(),
                true,
                std::ptr::null(),
                Some(capture_cb),
                state_ptr,
            )
        };
        assert!(!handle.is_null());

        let mut tok_buf = [0 as c_char; 128];
        let tok_len =
            unsafe { vela_server_pairing_token(handle, tok_buf.as_mut_ptr(), tok_buf.len()) };
        assert_eq!(tok_len, 32);
        let pairing_token = unsafe { CStr::from_ptr(tok_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let mut p2p_buf = [0 as c_char; 128];
        let p2p_len =
            unsafe { vela_server_p2p_endpoint_id(handle, p2p_buf.as_mut_ptr(), p2p_buf.len()) };
        assert!(p2p_len > 0, "expected non-empty P2P endpoint ID");
        let p2p_id = unsafe { CStr::from_ptr(p2p_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(p2p_id.len(), p2p_len);

        let srv_dl_c = CString::new(server_dl.to_str().unwrap()).unwrap();
        assert!(unsafe { vela_server_set_file_download_dir(handle, srv_dl_c.as_ptr()) });

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Prepare files for both directions
        let cli_src = temp_root.join("from_client.bin");
        let srv_src = temp_root.join("from_server.bin");
        let cli_payload = b"hello from android client over file stream!".repeat(64);
        let srv_payload = b"hello from mac host over vela_server_send_file!".repeat(64);
        std::fs::write(&cli_src, &cli_payload).unwrap();
        std::fs::write(&srv_src, &srv_payload).unwrap();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let client_id = ClientIdentity::generate_ephemeral().unwrap();
            let (client, _, _) =
                connect_direct_with_identity(addr, Some(&fp), &client_id, Duration::from_secs(3))
                    .await
                    .expect("connect");
            // Host with persistent cert_dir enforces mutual auth by default: pair via Hello.pairing_token.
            client
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "FfiTestClient".into(),
                    width: 1280,
                    height: 720,
                    scale: 2,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: Some(pairing_token),
                    client_id: Some("ffi-client".into()),
                })
                .await
                .unwrap();

            for _ in 0..50 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // 0. Fail-closed check: unsolicited file transfer (never authorized) MUST be rejected
            // before writing any `.part` file into `server_dl`.
            let unauth_res = client.send_file_stream(999, &cli_src).await;
            assert!(
                unauth_res.is_err(),
                "unsolicited file transfer must fail closed when not authorized"
            );
            assert!(
                std::fs::read_dir(&server_dl).unwrap().next().is_none(),
                "rejected unsolicited file stream must not leave any temp file in server_dl"
            );

            // Authorize transfer 101 explicitly via FFI offer-auth hook
            assert!(unsafe {
                vela_server_authorize_file_transfer(handle, 101, cli_payload.len() as u64)
            });

            // 1. Client -> Host file stream should emit VELA_EVENT_FILE_RECEIVED
            let (sent_bytes, sent_sha) = client.send_file_stream(101, &cli_src).await.unwrap();
            assert_eq!(sent_bytes, cli_payload.len() as u64);

            for _ in 0..100 {
                if state
                    .file_received_json
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let json_str = state
                .file_received_json
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .expect("expected VELA_EVENT_FILE_RECEIVED");
            let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
            assert_eq!(parsed["transfer_id"], 101);
            assert_eq!(parsed["size_bytes"], cli_payload.len() as u64);
            assert_eq!(parsed["sha256_hex"], sent_sha);
            let recv_path = parsed["path"].as_str().unwrap();
            assert_eq!(std::fs::read(recv_path).unwrap(), cli_payload);

            // 2. Host -> Client via vela_server_send_file emits FileProgress + streams file
            let srv_src_c = CString::new(srv_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 202, srv_src_c.as_ptr()) });

            let (xfer_id, cli_recv_path, cli_recv_bytes, _sha) =
                client.accept_file_stream(&client_dl).await.unwrap();
            assert_eq!(xfer_id, 202);
            assert_eq!(cli_recv_bytes, srv_payload.len() as u64);
            assert_eq!(std::fs::read(&cli_recv_path).unwrap(), srv_payload);

            let p1 = client.recv_control().await.unwrap();
            let p2 = client.recv_control().await.unwrap();
            assert!(matches!(
                p1,
                ControlMessage::FileProgress {
                    transfer_id: 202,
                    done: false,
                    ..
                }
            ));
            assert!(matches!(
                p2,
                ControlMessage::FileProgress {
                    transfer_id: 202,
                    done: true,
                    ..
                }
            ));

            client.close();
        });

        unsafe { vela_server_stop(handle) };
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn v03_control_json_schema_matches_swift_and_kotlin() {
        let samples = vec![
            (
                r#"{"ClientCapabilities":{"max_refresh_hz":120,"form_factor":"tablet","display_placement":"right","supports_hevc_10bit":true,"supports_hevc_444":false,"supports_client_cursor":true,"supports_stylus":true}}"#,
                ControlMessage::ClientCapabilities {
                    max_refresh_hz: 120,
                    form_factor: "tablet".into(),
                    display_placement: "right".into(),
                    supports_hevc_10bit: true,
                    supports_hevc_444: false,
                    supports_client_cursor: true,
                    supports_stylus: true,
                    supports_client_mic: false,
                    color_primaries: None,
                    color_transfer: None,
                },
            ),
            (
                r#"{"ClientCapabilities":{"max_refresh_hz":120,"form_factor":"tablet","display_placement":"right","supports_hevc_10bit":true,"supports_hevc_444":true,"supports_client_cursor":true,"supports_stylus":true,"supports_client_mic":true,"color_primaries":"display_p3","color_transfer":"pq"}}"#,
                ControlMessage::ClientCapabilities {
                    max_refresh_hz: 120,
                    form_factor: "tablet".into(),
                    display_placement: "right".into(),
                    supports_hevc_10bit: true,
                    supports_hevc_444: true,
                    supports_client_cursor: true,
                    supports_stylus: true,
                    supports_client_mic: true,
                    color_primaries: Some("display_p3".into()),
                    color_transfer: Some("pq".into()),
                },
            ),
            (
                r#"{"DisplayChanged":{"width":2800,"height":1752,"scale":2,"orientation":"Landscape"}}"#,
                ControlMessage::DisplayChanged {
                    width: 2800,
                    height: 1752,
                    scale: 2,
                    orientation: Orientation::Landscape,
                    color_primaries: None,
                    color_transfer: None,
                },
            ),
            (
                r#"{"AudioMicControl":{"mic_enabled":true}}"#,
                ControlMessage::AudioMicControl { mic_enabled: true },
            ),
            (
                r#"{"DisplayPlacementControl":{"placement":"left"}}"#,
                ControlMessage::DisplayPlacementControl {
                    placement: "left".into(),
                },
            ),
            (
                r#"{"RefreshRateControl":{"target_hz":120}}"#,
                ControlMessage::RefreshRateControl { target_hz: 120 },
            ),
            (
                r#"{"VideoQualityControl":{"color_mode":"10bit_420"}}"#,
                ControlMessage::VideoQualityControl {
                    color_mode: "10bit_420".into(),
                },
            ),
            // Old v0.1/v0.3 Hello JSON without pairing_token/client_id must deserialize cleanly via #[serde(default)]
            (
                r#"{"Hello":{"protocol_version":1,"client_name":"OldClient","width":1200,"height":2400,"scale":2,"orientation":"Portrait","prefer_codec":"Hevc"}}"#,
                ControlMessage::Hello {
                    protocol_version: 1,
                    client_name: "OldClient".into(),
                    width: 1200,
                    height: 2400,
                    scale: 2,
                    orientation: Orientation::Portrait,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: None,
                    client_id: None,
                },
            ),
        ];
        for (json, expected) in samples {
            let parsed: ControlMessage = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, expected);
            let encoded = serde_json::to_string(&expected).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&encoded).unwrap();
            assert_eq!(reparsed, expected);
        }
    }

    #[test]
    fn ffi_v03_fast_input_cursor_update_and_fps_cap_roundtrip() {
        use vela_protocol::FastInputOp;

        struct V03State {
            connected: AtomicBool,
            fast_input: Mutex<Option<[u8; FastInputPacket::WIRE_LEN]>>,
        }

        extern "C" fn v03_cb(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const V03State) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_FAST_INPUT if !data.is_null() && len == FastInputPacket::WIRE_LEN => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    let mut arr = [0u8; FastInputPacket::WIRE_LEN];
                    arr.copy_from_slice(bytes);
                    *st.fast_input.lock().unwrap_or_else(|e| e.into_inner()) = Some(arr);
                }
                _ => {}
            }
        }

        let state = Box::new(V03State {
            connected: AtomicBool::new(false),
            fast_input: Mutex::new(None),
        });
        let state_ptr = &*state as *const V03State as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle =
            unsafe { vela_server_start(bind.as_ptr(), std::ptr::null(), Some(v03_cb), state_ptr) };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Validation checks before client connects
        assert!(!unsafe { vela_server_set_target_fps_cap(handle, 120, 50_000) });
        assert!(!unsafe {
            vela_server_send_cursor_update(
                handle,
                true,
                0,
                0,
                16,
                16,
                0.5,
                0.5,
                1,
                std::ptr::null(),
                4, // non-zero len with null ptr must fail
            )
        });

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 3 })
                .await
                .unwrap();
            for _ in 0..50 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // 1. Update ABR cap up to 120 fps / 50_000 kbps
            assert!(unsafe { vela_server_set_target_fps_cap(handle, 120, 50_000) });

            // 2. Client -> Host binary FastInput triggers VELA_EVENT_FAST_INPUT (24B, zero JSON)
            let sent_pkt = FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: 1,
                aux: 7,
                f0: 3.5,
                f1: -2.25,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            };
            client.send_fast_input(sent_pkt).await.unwrap();
            for _ in 0..50 {
                if state
                    .fast_input
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let raw = state
                .fast_input
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .expect("expected VELA_EVENT_FAST_INPUT");
            assert_eq!(FastInputPacket::decode(&raw).unwrap(), sent_pkt);

            // 3. Host -> Client cursor update with PNG + cursor hide transition (both reliable!)
            let png = b"\x89PNGCURSOR";
            assert!(unsafe {
                vela_server_send_cursor_update(
                    handle,
                    true,
                    2,
                    4,
                    32,
                    32,
                    0.2,
                    0.8,
                    0xABCD,
                    png.as_ptr(),
                    png.len(),
                )
            });
            let (hdr, recv_png) = client.recv_cursor_update().await.expect("cursor png");
            assert!(hdr.visible);
            assert_eq!(
                (hdr.hot_x, hdr.hot_y, hdr.width, hdr.height),
                (2, 4, 32, 32)
            );
            assert_eq!(hdr.shape_hash, 0xABCD);
            assert_eq!(&recv_png[..], png);

            assert!(unsafe {
                vela_server_send_cursor_update(
                    handle,
                    false,
                    0,
                    0,
                    0,
                    0,
                    0.5,
                    0.5,
                    0xABCD,
                    std::ptr::null(),
                    0,
                )
            });
            let (hdr2, recv_png2) = client.recv_cursor_update().await.expect("cursor hide");
            assert!(!hdr2.visible);
            assert_eq!(hdr2.img_len, 0);
            assert!(recv_png2.is_empty());

            client.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn ffi_mutual_auth_rejects_intruder_without_displacing_active_client_and_rotates_token() {
        let connected_count = Box::new(AtomicUsize::new(0));
        let disconnected_count = Box::new(AtomicUsize::new(0));

        struct AuthEvents {
            connected: *const AtomicUsize,
            disconnected: *const AtomicUsize,
        }
        let ev = Box::new(AuthEvents {
            connected: &*connected_count,
            disconnected: &*disconnected_count,
        });
        let ev_ptr = &*ev as *const AuthEvents as *mut c_void;

        extern "C" fn auth_cb(userdata: *mut c_void, kind: u32, _data: *const u8, _len: usize) {
            if userdata.is_null() {
                return;
            }
            let ev = unsafe { &*(userdata as *const AuthEvents) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    unsafe { &*ev.connected }.fetch_add(1, Ordering::SeqCst);
                }
                VELA_EVENT_CLIENT_DISCONNECTED => {
                    unsafe { &*ev.disconnected }.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }

        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle =
            unsafe { vela_server_start(bind.as_ptr(), std::ptr::null(), Some(auth_cb), ev_ptr) };
        assert!(!handle.is_null());
        // Explicitly enable mutual auth enforcement via additive C-ABI
        assert!(unsafe { vela_server_set_auth_policy(handle, true) });

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let mut tok_buf = [0 as c_char; 128];
        let tok_len =
            unsafe { vela_server_pairing_token(handle, tok_buf.as_mut_ptr(), tok_buf.len()) };
        assert_eq!(tok_len, 32);
        let token1 = unsafe { CStr::from_ptr(tok_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        let good_id = ClientIdentity::generate_ephemeral().unwrap();
        let intruder_id = ClientIdentity::generate_ephemeral().unwrap();

        client_rt.block_on(async {
            // 1. Authorized client pairs with token1
            let (good, _, _) =
                connect_direct_with_identity(addr, Some(&fp), &good_id, Duration::from_secs(3))
                    .await
                    .unwrap();
            good.send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "OwnerPhone".into(),
                width: 1200,
                height: 2600,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(token1.clone()),
                client_id: Some("owner".into()),
            })
            .await
            .unwrap();

            for _ in 0..50 {
                if connected_count.load(Ordering::SeqCst) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(connected_count.load(Ordering::SeqCst), 1);

            // 2. Rotate token; intruder with old token1 MUST be rejected and CANNOT displace OwnerPhone!
            let mut tok2_buf = [0 as c_char; 128];
            let tok2_len = unsafe {
                vela_server_rotate_pairing_token(handle, tok2_buf.as_mut_ptr(), tok2_buf.len())
            };
            assert_eq!(tok2_len, 32);
            let token2 = unsafe { CStr::from_ptr(tok2_buf.as_ptr()) }
                .to_str()
                .unwrap()
                .to_string();
            assert_ne!(token1, token2);

            let (intruder, _, _) =
                connect_direct_with_identity(addr, Some(&fp), &intruder_id, Duration::from_secs(3))
                    .await
                    .unwrap();
            intruder
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "Intruder".into(),
                    width: 800,
                    height: 600,
                    scale: 1,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::H264,
                    pairing_token: Some(token1),
                    client_id: None,
                })
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_secs(2), intruder.recv_control())
                    .await
                    .unwrap()
                    .is_err()
            );

            // OwnerPhone is still active and undisturbed (connected == 1, disconnected == 0)
            assert_eq!(connected_count.load(Ordering::SeqCst), 1);
            assert_eq!(disconnected_count.load(Ordering::SeqCst), 0);
            let pong_json = br#"{"Pong":{"ts_us":99,"rtt_us":10,"fps":60,"bitrate_kbps":20000}}"#;
            assert!(unsafe {
                vela_server_send_control_json(handle, pong_json.as_ptr(), pong_json.len())
            });
            let received = tokio::time::timeout(Duration::from_secs(2), good.recv_control())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(received, ControlMessage::Pong { ts_us: 99, .. }));

            good.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn ffi_handle_table_concurrent_calls_and_double_stop_no_uaf() {
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(test_cb),
                std::ptr::null_mut(),
            )
        };
        assert!(!handle.is_null());
        let handle_raw = handle as usize;

        let mut threads = Vec::new();
        for _ in 0..8 {
            threads.push(std::thread::spawn(move || {
                let h = handle_raw as *const VelaServerHandle;
                let mut buf = [0 as c_char; 128];
                let payload = b"FRAME";
                let ctrl = br#"{"Ping":{"ts_us":1}}"#;
                for i in 0..200u32 {
                    unsafe {
                        let _ = vela_server_port(h);
                        let _ = vela_server_fingerprint(h, buf.as_mut_ptr(), buf.len());
                        let _ = vela_server_pairing_token(h, buf.as_mut_ptr(), buf.len());
                        let _ = vela_server_send_control_json(h, ctrl.as_ptr(), ctrl.len());
                        let _ = vela_server_send_video(
                            h,
                            1,
                            i,
                            i as u64,
                            1280,
                            720,
                            VideoCodec::Hevc as u8,
                            0,
                            payload.as_ptr(),
                            payload.len(),
                        );
                        let _ = vela_server_send_audio_frame(
                            h,
                            i,
                            i as u64,
                            48_000,
                            2,
                            AudioCodec::Opus as u8,
                            payload.as_ptr(),
                            payload.len(),
                        );
                    }
                }
            }));
        }

        // Stop concurrently while worker threads hammer the handle; double-stop must be a safe no-op!
        std::thread::sleep(Duration::from_millis(2));
        unsafe { vela_server_stop(handle) };
        unsafe { vela_server_stop(handle) };

        for t in threads {
            t.join().expect("worker thread must never panic or UAF");
        }

        // Post-stop calls safely return false / 0 without UAF
        assert_eq!(unsafe { vela_server_port(handle) }, 0);
        assert!(!unsafe { vela_server_set_auth_policy(handle, true) });
    }

    #[test]
    fn ffi_ordered_control_and_audio_pumps_preserve_fifo_order() {
        let connected = Box::new(AtomicBool::new(false));
        let connected_ptr = &*connected as *const AtomicBool as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(test_cb),
                connected_ptr,
            )
        };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Ping { ts_us: 0 })
                .await
                .unwrap();
            for _ in 0..50 {
                if connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(connected.load(Ordering::SeqCst));

            // Fire 20 control messages rapidly; bounded FIFO pump MUST preserve exact order 1..=20
            for seq in 1..=20u64 {
                let json = format!("{{\"Ping\":{{\"ts_us\":{seq}}}}}");
                assert!(unsafe {
                    vela_server_send_control_json(handle, json.as_ptr(), json.len())
                });
            }
            for expected in 1..=20u64 {
                let msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(msg, ControlMessage::Ping { ts_us: expected });
            }

            // Fire HOST_AUDIO_QUEUE_CAPACITY (8) audio frames rapidly; bounded FIFO pump opens
            // QUIC streams in strict call order without exceeding the 8-frame freshness cap.
            let audio_payload = b"OPUS20MS";
            let count = HOST_AUDIO_QUEUE_CAPACITY as u32;
            for seq in 1..=count {
                assert!(unsafe {
                    vela_server_send_audio_frame(
                        handle,
                        seq,
                        seq as u64 * 20_000,
                        48_000,
                        2,
                        AudioCodec::Opus as u8,
                        audio_payload.as_ptr(),
                        audio_payload.len(),
                    )
                });
            }
            let mut got_seqs = Vec::new();
            for _ in 0..count {
                match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                    .await
                    .unwrap()
                    .unwrap()
                {
                    ReceivedMedia::Audio { header, .. } => got_seqs.push(header.seq),
                    other => panic!("expected audio, got {other:?}"),
                }
            }
            got_seqs.sort_unstable();
            assert_eq!(got_seqs, (1..=count).collect::<Vec<u32>>());

            client.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    static CLIENT_IDENTITY_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[test]
    fn ffi_client_identity_dir_persists_fingerprint() {
        let _id_guard = CLIENT_IDENTITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "vela_ffi_client_id_test_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_c = CString::new(dir.to_str().unwrap()).unwrap();
        assert!(unsafe { vela_client_set_identity_dir(dir_c.as_ptr()) });

        let mut fp1_buf = [0 as c_char; 128];
        let n1 = unsafe { vela_client_fingerprint(fp1_buf.as_mut_ptr(), fp1_buf.len()) };
        assert_eq!(n1, 64);
        let fp1 = unsafe { CStr::from_ptr(fp1_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Reloading the same identity dir produces the identical Ed25519 cert fingerprint
        assert!(unsafe { vela_client_set_identity_dir(dir_c.as_ptr()) });
        let mut fp2_buf = [0 as c_char; 128];
        let n2 = unsafe { vela_client_fingerprint(fp2_buf.as_mut_ptr(), fp2_buf.len()) };
        assert_eq!(n2, 64);
        let fp2 = unsafe { CStr::from_ptr(fp2_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(fp1, fp2);

        // Reset back to ephemeral for isolation
        assert!(unsafe { vela_client_set_identity_dir(std::ptr::null()) });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ffi_stop_guarantees_zero_callbacks_after_return_under_active_traffic() {
        use vela_protocol::FastInputOp;

        struct StopRaceState {
            connected: AtomicBool,
            stopped_returned: AtomicBool,
            callbacks_before_stop: AtomicUsize,
            callbacks_after_stop: AtomicUsize,
        }

        extern "C" fn race_cb(userdata: *mut c_void, kind: u32, _data: *const u8, _len: usize) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const StopRaceState) };
            if st.stopped_returned.load(Ordering::Acquire) {
                st.callbacks_after_stop.fetch_add(1, Ordering::SeqCst);
                return;
            }
            st.callbacks_before_stop.fetch_add(1, Ordering::SeqCst);
            if kind == VELA_EVENT_CLIENT_CONNECTED {
                st.connected.store(true, Ordering::SeqCst);
            } else if kind == VELA_EVENT_FAST_INPUT {
                // Simulate a brief host-side callback execution window during teardown.
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        let state = Arc::new(StopRaceState {
            connected: AtomicBool::new(false),
            stopped_returned: AtomicBool::new(false),
            callbacks_before_stop: AtomicUsize::new(0),
            callbacks_after_stop: AtomicUsize::new(0),
        });
        let state_ptr = Arc::as_ptr(&state) as *mut c_void;

        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle =
            unsafe { vela_server_start(bind.as_ptr(), std::ptr::null(), Some(race_cb), state_ptr) };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let client_done = Arc::new(AtomicBool::new(false));
        let client_done_bg = client_done.clone();
        let state_bg = state.clone();
        let client_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
            rt.block_on(async {
                let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .expect("connect");
                let _ = client
                    .send_control(&ControlMessage::Ping { ts_us: 1 })
                    .await;
                for _ in 0..50 {
                    if state_bg.connected.load(Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                // Flood control & fast-input traffic continuously while server stops.
                let mut i = 0u64;
                while !client_done_bg.load(Ordering::Relaxed) {
                    i += 1;
                    let _ = client
                        .send_fast_input(FastInputPacket {
                            op: FastInputOp::PointerDelta as u8,
                            flags: 0,
                            aux: 0,
                            f0: 1.0,
                            f1: -1.0,
                            f2: 0.0,
                            f3: 0.0,
                            f4: 0.0,
                        })
                        .await;
                    if i.is_multiple_of(4) {
                        let _ = client
                            .send_control(&ControlMessage::Ping { ts_us: i })
                            .await;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                client.close();
            });
        });

        // Wait until traffic is actively firing callbacks before stopping server mid-stream.
        for _ in 0..200 {
            if state.callbacks_before_stop.load(Ordering::SeqCst) >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.callbacks_before_stop.load(Ordering::SeqCst) >= 1);

        unsafe { vela_server_stop(handle) };
        state.stopped_returned.store(true, Ordering::Release);

        // Give any leaked background tasks a generous window to expose a UAF callback bug.
        std::thread::sleep(Duration::from_millis(80));
        client_done.store(true, Ordering::Relaxed);
        client_thread.join().unwrap();

        assert_eq!(
            state.callbacks_after_stop.load(Ordering::SeqCst),
            0,
            "ZERO callbacks may ever execute after vela_server_stop returns"
        );
    }

    #[test]
    fn usb_or_loopback_remote_detection_covers_bridge_and_excludes_lan_p2p() {
        assert!(is_usb_or_loopback_remote("usb:wired"));
        assert!(is_usb_or_loopback_remote("127.0.0.1:64509"));
        assert!(is_usb_or_loopback_remote("[::1]:47891"));
        assert!(!is_usb_or_loopback_remote("192.168.1.50:47890"));
        assert!(!is_usb_or_loopback_remote("10.0.0.2:47890"));
        assert!(!is_usb_or_loopback_remote("p2p:direct:abcd1234"));
        assert!(!is_usb_or_loopback_remote("p2p:relay:abcd1234"));
    }

    #[test]
    fn ffi_domain_verify_manifest_ed25519_and_sanitize_filename() {
        let (signer, _pkcs8) =
            vela_domain::Ed25519SigningKey::generate().expect("generate ed25519");
        let manifest = br#"{"version":"0.5.0","sha256":"deadbeef"}"#;
        let sig = signer.sign(manifest);
        let pk = signer.public_key_bytes();

        // Raw 32B pubkey + 64B sig -> valid
        assert!(unsafe {
            vela_domain_verify_manifest_ed25519(
                pk.as_ptr(),
                pk.len(),
                manifest.as_ptr(),
                manifest.len(),
                sig.as_ptr(),
                sig.len(),
            )
        });

        // Tampered message -> rejected
        let tampered = br#"{"version":"0.5.0","sha256":"badc0ffe"}"#;
        assert!(!unsafe {
            vela_domain_verify_manifest_ed25519(
                pk.as_ptr(),
                pk.len(),
                tampered.as_ptr(),
                tampered.len(),
                sig.as_ptr(),
                sig.len(),
            )
        });

        // Encoded hex pubkey + base64 sig also verified cleanly
        let pk_hex = signer.public_key_hex();
        let sig_b64 = signer.sign_base64(manifest);
        assert!(unsafe {
            vela_domain_verify_manifest_ed25519(
                pk_hex.as_ptr(),
                pk_hex.len(),
                manifest.as_ptr(),
                manifest.len(),
                sig_b64.as_ptr(),
                sig_b64.len(),
            )
        });

        // Null / malformed inputs -> false, zero panic
        assert!(!unsafe {
            vela_domain_verify_manifest_ed25519(
                std::ptr::null(),
                0,
                manifest.as_ptr(),
                manifest.len(),
                sig.as_ptr(),
                sig.len(),
            )
        });

        // Sanitize filename over C-ABI
        let bad = CString::new("../../evil\\CON.txt").unwrap();
        let mut out = [0 as c_char; 128];
        let n = unsafe { vela_domain_sanitize_filename(bad.as_ptr(), out.as_mut_ptr(), out.len()) };
        assert!(n > 0);
        let clean = unsafe { CStr::from_ptr(out.as_ptr()) }.to_str().unwrap();
        assert_eq!(clean, "_CON.txt");
        assert_eq!(
            unsafe { vela_domain_sanitize_filename(std::ptr::null(), out.as_mut_ptr(), out.len()) },
            0
        );
    }

    #[test]
    fn ffi_client_mode_c_abi_loopback_end_to_end_and_zero_post_disconnect_callbacks() {
        let _id_guard = CLIENT_IDENTITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let temp_root = std::env::temp_dir().join(format!(
            "vela_ffi_client_mode_e2e_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let host_cert_dir = temp_root.join("host_certs");
        let client_id_dir = temp_root.join("client_id");
        let _ = std::fs::remove_dir_all(&temp_root);

        let host_dir_c = CString::new(host_cert_dir.to_str().unwrap()).unwrap();
        let client_dir_c = CString::new(client_id_dir.to_str().unwrap()).unwrap();
        assert!(unsafe { vela_client_set_identity_dir(client_dir_c.as_ptr()) });

        struct ServerState {
            connected: AtomicBool,
            fast_inputs: AtomicUsize,
            client_audio_packets: Mutex<Vec<(AudioFrameHeader, Vec<u8>)>>,
            binary_assets: Mutex<Vec<(AssetFrameHeader, Vec<u8>)>>,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(userdata: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const ServerState) };
            let bytes = if data.is_null() || len == 0 {
                &[]
            } else {
                unsafe { slice::from_raw_parts(data, len) }
            };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_CONTROL_JSON => {
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                VELA_EVENT_FAST_INPUT => {
                    if bytes.len() == FastInputPacket::WIRE_LEN {
                        st.fast_inputs.fetch_add(1, Ordering::SeqCst);
                    }
                }
                VELA_EVENT_CLIENT_AUDIO => {
                    if bytes.len() >= AudioFrameHeader::WIRE_LEN
                        && let Ok(hdr) =
                            AudioFrameHeader::decode_body(&bytes[..AudioFrameHeader::WIRE_LEN])
                    {
                        st.client_audio_packets
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((hdr, bytes[AudioFrameHeader::WIRE_LEN..].to_vec()));
                    }
                }
                VELA_EVENT_BINARY_ASSET => {
                    if bytes.len() >= AssetFrameHeader::WIRE_LEN
                        && let Ok(hdr) =
                            AssetFrameHeader::decode_body(&bytes[..AssetFrameHeader::WIRE_LEN])
                    {
                        st.binary_assets
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((hdr, bytes[AssetFrameHeader::WIRE_LEN..].to_vec()));
                    }
                }
                _ => {}
            }
        }

        struct ClientState {
            connected: AtomicBool,
            disconnected_returned: AtomicBool,
            callbacks_after_disconnect: AtomicUsize,
            video_frames: Mutex<Vec<(VideoFrameHeader, Vec<u8>)>>,
            binary_assets: Mutex<Vec<(AssetFrameHeader, Vec<u8>)>>,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn cli_cb(userdata: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const ClientState) };
            if st.disconnected_returned.load(Ordering::Acquire) {
                st.callbacks_after_disconnect.fetch_add(1, Ordering::SeqCst);
                return;
            }
            let bytes = if data.is_null() || len == 0 {
                &[]
            } else {
                unsafe { slice::from_raw_parts(data, len) }
            };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_CLIENT_EVENT_CONTROL_JSON => {
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                VELA_CLIENT_EVENT_VIDEO_FRAME => {
                    // Simulate brief client decode callback latency to stress disconnect barrier
                    std::thread::sleep(Duration::from_millis(2));
                    if bytes.len() >= VideoFrameHeader::WIRE_LEN
                        && let Ok(hdr) =
                            VideoFrameHeader::decode_body(&bytes[..VideoFrameHeader::WIRE_LEN])
                    {
                        st.video_frames
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((hdr, bytes[VideoFrameHeader::WIRE_LEN..].to_vec()));
                    }
                }
                VELA_CLIENT_EVENT_BINARY_ASSET => {
                    if bytes.len() >= AssetFrameHeader::WIRE_LEN
                        && let Ok(hdr) =
                            AssetFrameHeader::decode_body(&bytes[..AssetFrameHeader::WIRE_LEN])
                    {
                        st.binary_assets
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((hdr, bytes[AssetFrameHeader::WIRE_LEN..].to_vec()));
                    }
                }
                _ => {}
            }
        }

        let srv_state = Arc::new(ServerState {
            connected: AtomicBool::new(false),
            fast_inputs: AtomicUsize::new(0),
            client_audio_packets: Mutex::new(Vec::new()),
            binary_assets: Mutex::new(Vec::new()),
            controls: Mutex::new(Vec::new()),
        });
        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                host_dir_c.as_ptr(),
                Some(srv_cb),
                Arc::as_ptr(&srv_state) as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let mut tok_buf = [0 as c_char; 128];
        let tok_len =
            unsafe { vela_server_pairing_token(srv_handle, tok_buf.as_mut_ptr(), tok_buf.len()) };
        assert!(tok_len >= 16);
        let pairing_token = unsafe { CStr::from_ptr(tok_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let cli_state = Arc::new(ClientState {
            connected: AtomicBool::new(false),
            disconnected_returned: AtomicBool::new(false),
            callbacks_after_disconnect: AtomicUsize::new(0),
            video_frames: Mutex::new(Vec::new()),
            binary_assets: Mutex::new(Vec::new()),
            controls: Mutex::new(Vec::new()),
        });

        let candidates_c = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp.clone()).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                candidates_c.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                Arc::as_ptr(&cli_state) as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());
        assert!(cli_state.connected.load(Ordering::SeqCst));

        // 1. Send Hello with host pairing_token to enroll this client's Ed25519 identity
        let hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Vela Desktop C-ABI Client".into(),
            width: 2560,
            height: 1600,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(pairing_token),
            client_id: Some("desktop-c-abi".into()),
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        // Wait for server to authorize and promote the client session
        for _ in 0..200 {
            if srv_state.connected.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            srv_state.connected.load(Ordering::SeqCst),
            "server must authorize and accept C-ABI client via Ed25519 + pairing_token"
        );

        // 2. Client -> Server: FastInput datagram + Client Virtual Mic audio (0x08) + BinaryAsset (0x07)
        assert!(unsafe {
            vela_client_send_fast_input(
                cli_handle,
                FastInputOp::PointerDelta as u8,
                0,
                4.5,
                -2.25,
                0.0,
                0.0,
            )
        });
        let mic_payload = b"opus-virtual-mic-packet-48k";
        assert!(unsafe {
            vela_client_send_client_audio(
                cli_handle,
                12,
                99_000,
                48_000,
                1,
                mic_payload.as_ptr(),
                mic_payload.len(),
            )
        });
        let clip_payload = b"clipboard-image-bytes";
        assert!(unsafe {
            vela_client_send_binary_asset(
                cli_handle,
                AssetKind::ClipboardImage as u8,
                777,
                1,
                clip_payload.as_ptr(),
                clip_payload.len(),
            )
        });

        // 3. Server -> Client: Video IDR frame + BinaryAsset (AppIcon 0x07) + HelloAck control JSON
        let video_payload = b"\x00\x00\x00\x01\x40\x01-hevc-idr";
        assert!(unsafe {
            vela_server_send_video(
                srv_handle,
                1,
                0,
                1000,
                2560,
                1600,
                VideoCodec::Hevc as u8,
                vela_protocol::VIDEO_FLAG_KEYFRAME,
                video_payload.as_ptr(),
                video_payload.len(),
            )
        });
        let icon_payload = b"\x89PNG-host-icon";
        assert!(unsafe {
            vela_server_send_binary_asset(
                srv_handle,
                AssetKind::AppIcon as u8,
                555,
                0,
                icon_payload.as_ptr(),
                icon_payload.len(),
            )
        });
        let pong_json = serde_json::to_vec(&ControlMessage::Pong {
            ts_us: 42,
            rtt_us: 200,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .unwrap();
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, pong_json.as_ptr(), pong_json.len())
        });

        // Wait for all bidirectional payloads to land
        for _ in 0..200 {
            let srv_ok = srv_state.fast_inputs.load(Ordering::SeqCst) >= 1
                && !srv_state
                    .client_audio_packets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
                && !srv_state
                    .binary_assets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty();
            let cli_ok = !cli_state
                .video_frames
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
                && !cli_state
                    .binary_assets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
                && !cli_state
                    .controls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty();
            if srv_ok && cli_ok {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(srv_state.fast_inputs.load(Ordering::SeqCst) >= 1);
        {
            let audio = srv_state
                .client_audio_packets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert_eq!(audio.len(), 1);
            assert_eq!(audio[0].0.seq, 12);
            assert_eq!(audio[0].0.sample_rate, 48_000);
            assert_eq!(audio[0].0.codec, AudioCodec::Opus);
            assert_eq!(audio[0].1.as_slice(), mic_payload);
        }
        {
            let assets = srv_state
                .binary_assets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert_eq!(assets.len(), 1);
            assert_eq!(assets[0].0.asset_kind, AssetKind::ClipboardImage);
            assert_eq!(assets[0].0.asset_id, 777);
            assert_eq!(assets[0].1.as_slice(), clip_payload);
        }
        {
            let vids = cli_state
                .video_frames
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert_eq!(vids.len(), 1);
            assert_eq!(vids[0].0.gop_id, 1);
            assert_eq!(vids[0].1.as_slice(), video_payload);
        }
        {
            let cli_assets = cli_state
                .binary_assets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert_eq!(cli_assets.len(), 1);
            assert_eq!(cli_assets[0].0.asset_kind, AssetKind::AppIcon);
            assert_eq!(cli_assets[0].0.asset_id, 555);
            assert_eq!(cli_assets[0].1.as_slice(), icon_payload);
        }

        // 4. Test network rebind hook works cleanly
        assert!(unsafe { vela_client_rebind_network(cli_handle) });

        // 5. Flood video frames from server while disconnecting client -> ZERO post-disconnect callbacks!
        let flood_stop = Arc::new(AtomicBool::new(false));
        let flood_stop_bg = flood_stop.clone();
        let srv_handle_num = srv_handle as usize;
        let flooder = std::thread::spawn(move || {
            let mut fid = 1u32;
            while !flood_stop_bg.load(Ordering::Relaxed) {
                let _ = unsafe {
                    vela_server_send_video(
                        srv_handle_num as *const VelaServerHandle,
                        1,
                        fid,
                        1000 + (fid as u64) * 8_333,
                        2560,
                        1600,
                        VideoCodec::Hevc as u8,
                        0,
                        video_payload.as_ptr(),
                        video_payload.len(),
                    )
                };
                fid = fid.wrapping_add(1);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        std::thread::sleep(Duration::from_millis(15));

        unsafe { vela_client_disconnect(cli_handle) };
        cli_state
            .disconnected_returned
            .store(true, Ordering::Release);
        // Double-disconnect MUST be a safe no-op
        unsafe { vela_client_disconnect(cli_handle) };

        std::thread::sleep(Duration::from_millis(60));
        flood_stop.store(true, Ordering::Relaxed);
        flooder.join().unwrap();
        assert_eq!(
            cli_state.callbacks_after_disconnect.load(Ordering::SeqCst),
            0,
            "ZERO callbacks may execute after vela_client_disconnect returns"
        );

        // 6. Reconnect using the SAME persisted Ed25519 client identity WITHOUT pairing_token!
        srv_state.connected.store(false, Ordering::SeqCst);
        let cli_state2 = Arc::new(ClientState {
            connected: AtomicBool::new(false),
            disconnected_returned: AtomicBool::new(false),
            callbacks_after_disconnect: AtomicUsize::new(0),
            video_frames: Mutex::new(Vec::new()),
            binary_assets: Mutex::new(Vec::new()),
            controls: Mutex::new(Vec::new()),
        });
        let cli_handle2 = unsafe {
            vela_client_connect(
                candidates_c.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                Arc::as_ptr(&cli_state2) as *mut c_void,
            )
        };
        assert!(!cli_handle2.is_null());
        let hello_no_tok = serde_json::to_vec(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Vela Desktop Reconnect".into(),
            width: 2560,
            height: 1600,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: Some("desktop-c-abi".into()),
        })
        .unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle2, hello_no_tok.as_ptr(), hello_no_tok.len())
        });
        for _ in 0..200 {
            if srv_state.connected.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            srv_state.connected.load(Ordering::SeqCst),
            "enrolled Ed25519 client identity must reconnect without pairing_token"
        );

        unsafe { vela_client_disconnect(cli_handle2) };
        unsafe { vela_server_stop(srv_handle) };
        assert!(unsafe { vela_client_set_identity_dir(std::ptr::null()) });
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn ffi_null_callbacks_return_null_cleanly_without_ub() {
        assert_eq!(
            std::mem::size_of::<VelaHostEventCallback>(),
            std::mem::size_of::<*const c_void>()
        );
        assert_eq!(
            std::mem::size_of::<VelaClientEventCallback>(),
            std::mem::size_of::<*const c_void>()
        );
        let null_host_cb: VelaHostEventCallback = unsafe {
            std::mem::transmute::<*const c_void, VelaHostEventCallback>(std::ptr::null())
        };
        let null_client_cb: VelaClientEventCallback = unsafe {
            std::mem::transmute::<*const c_void, VelaClientEventCallback>(std::ptr::null())
        };
        assert!(null_host_cb.is_none());
        assert!(null_client_cb.is_none());

        let bind = CString::new("127.0.0.1:0").unwrap();
        let h1 = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                null_host_cb,
                std::ptr::null_mut(),
            )
        };
        assert!(h1.is_null());

        let h2 = unsafe {
            vela_server_start_ex(
                bind.as_ptr(),
                std::ptr::null(),
                false,
                std::ptr::null(),
                None,
                std::ptr::null_mut(),
            )
        };
        assert!(h2.is_null());

        let candidates = CString::new("127.0.0.1:47890").unwrap();
        let h3 = unsafe {
            vela_client_connect(
                candidates.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                null_client_cb,
                std::ptr::null_mut(),
            )
        };
        assert!(h3.is_null());
    }

    #[test]
    fn ffi_reentrant_client_disconnect_drains_sibling_tokio_callbacks_without_deadlock_or_uaf() {
        let _id_guard = CLIENT_IDENTITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(unsafe { vela_client_set_identity_dir(std::ptr::null()) });

        let srv_connected = Arc::new(AtomicBool::new(false));
        extern "C" fn srv_cb(userdata: *mut c_void, kind: u32, _data: *const u8, _len: usize) {
            if kind == VELA_EVENT_CLIENT_CONNECTED && !userdata.is_null() {
                let flag = unsafe { &*(userdata as *const AtomicBool) };
                flag.store(true, Ordering::SeqCst);
            }
        }

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                Arc::as_ptr(&srv_connected) as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());
        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        struct ReentrantClientState {
            handle_slot: AtomicUsize,
            sibling_entered: AtomicBool,
            sibling_finished_cleanly: AtomicBool,
            disconnect_started: AtomicBool,
            disconnect_returned: AtomicBool,
            userdata_invalidated: AtomicBool,
            touches_after_invalidate: AtomicUsize,
            disconnect_elapsed_ms: AtomicU64,
        }

        extern "C" fn reentrant_cli_cb(
            userdata: *mut c_void,
            kind: u32,
            _data: *const u8,
            _len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const ReentrantClientState) };
            if st.userdata_invalidated.load(Ordering::Acquire) {
                st.touches_after_invalidate.fetch_add(1, Ordering::SeqCst);
                return;
            }
            match kind {
                VELA_CLIENT_EVENT_VIDEO_FRAME => {
                    st.sibling_entered.store(true, Ordering::Release);
                    // Hold sibling Tokio worker thread inside C callback for 40ms.
                    std::thread::sleep(Duration::from_millis(40));
                    if st.userdata_invalidated.load(Ordering::Acquire) {
                        st.touches_after_invalidate.fetch_add(1, Ordering::SeqCst);
                    } else {
                        st.sibling_finished_cleanly.store(true, Ordering::Release);
                    }
                }
                VELA_CLIENT_EVENT_CONTROL_JSON
                    if !st.disconnect_started.swap(true, Ordering::AcqRel) =>
                {
                    let raw_handle = st.handle_slot.load(Ordering::Acquire);
                    assert_ne!(raw_handle, 0);
                    let started = std::time::Instant::now();
                    // Re-entrantly disconnect from inside `vela-client-quic` Tokio worker!
                    unsafe { vela_client_disconnect(raw_handle as *mut VelaClientHandle) };
                    st.disconnect_elapsed_ms
                        .store(started.elapsed().as_millis() as u64, Ordering::Release);
                    // Immediately invalidate userdata upon return (simulating free/release).
                    st.userdata_invalidated.store(true, Ordering::Release);
                    st.disconnect_returned.store(true, Ordering::Release);
                }
                _ => {}
            }
        }

        let cli_state = Arc::new(ReentrantClientState {
            handle_slot: AtomicUsize::new(0),
            sibling_entered: AtomicBool::new(false),
            sibling_finished_cleanly: AtomicBool::new(false),
            disconnect_started: AtomicBool::new(false),
            disconnect_returned: AtomicBool::new(false),
            userdata_invalidated: AtomicBool::new(false),
            touches_after_invalidate: AtomicUsize::new(0),
            disconnect_elapsed_ms: AtomicU64::new(0),
        });

        let candidates_c = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                candidates_c.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(reentrant_cli_cb),
                Arc::as_ptr(&cli_state) as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());
        cli_state
            .handle_slot
            .store(cli_handle as usize, Ordering::Release);

        // Open Stream-0 on server so active_session registers
        let ping_json = serde_json::to_vec(&ControlMessage::Ping { ts_us: 1 }).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, ping_json.as_ptr(), ping_json.len())
        });
        for _ in 0..200 {
            if srv_connected.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(srv_connected.load(Ordering::SeqCst));

        // 1. Trigger a 40ms sleeping video callback on sibling worker thread #1
        let video_payload = b"\x00\x00\x00\x01\x40\x01-reentrant-drain";
        assert!(unsafe {
            vela_server_send_video(
                srv_handle,
                1,
                0,
                1000,
                1280,
                720,
                VideoCodec::Hevc as u8,
                vela_protocol::VIDEO_FLAG_KEYFRAME,
                video_payload.as_ptr(),
                video_payload.len(),
            )
        });
        for _ in 0..200 {
            if cli_state.sibling_entered.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            cli_state.sibling_entered.load(Ordering::Acquire),
            "video callback must enter sibling Tokio worker before triggering re-entrant disconnect"
        );

        // 2. While worker #1 is sleeping inside video callback, trigger control callback on worker #2
        //    which invokes `vela_client_disconnect` re-entrantly and invalidates userdata on return.
        let pong_json = serde_json::to_vec(&ControlMessage::Pong {
            ts_us: 7,
            rtt_us: 100,
            fps: 60,
            bitrate_kbps: 20_000,
        })
        .unwrap();
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, pong_json.as_ptr(), pong_json.len())
        });

        for _ in 0..400 {
            if cli_state.disconnect_returned.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            cli_state.disconnect_returned.load(Ordering::Acquire),
            "re-entrant vela_client_disconnect must complete without self-deadlock"
        );
        // Give any leaked sibling callbacks time to manifest if drain had been skipped.
        std::thread::sleep(Duration::from_millis(80));

        assert!(
            cli_state.sibling_finished_cleanly.load(Ordering::Acquire),
            "sibling video callback must have finished BEFORE re-entrant vela_client_disconnect returned"
        );
        assert_eq!(
            cli_state.touches_after_invalidate.load(Ordering::SeqCst),
            0,
            "ZERO sibling callbacks may touch userdata after re-entrant vela_client_disconnect returns"
        );
        assert!(
            cli_state.disconnect_elapsed_ms.load(Ordering::Acquire) >= 15,
            "re-entrant vela_client_disconnect must wait for sleeping sibling callback"
        );

        unsafe { vela_server_stop(srv_handle) };
    }

    #[test]
    fn ffi_reentrant_server_stop_drains_sibling_tokio_callbacks_without_deadlock_or_uaf() {
        struct ReentrantServerState {
            handle_slot: AtomicUsize,
            connected: AtomicBool,
            sibling_entered: AtomicBool,
            sibling_finished_cleanly: AtomicBool,
            stop_started: AtomicBool,
            stop_returned: AtomicBool,
            userdata_invalidated: AtomicBool,
            touches_after_invalidate: AtomicUsize,
            stop_elapsed_ms: AtomicU64,
        }

        extern "C" fn reentrant_srv_cb(
            userdata: *mut c_void,
            kind: u32,
            _data: *const u8,
            _len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const ReentrantServerState) };
            if st.userdata_invalidated.load(Ordering::Acquire) {
                st.touches_after_invalidate.fetch_add(1, Ordering::SeqCst);
                return;
            }
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::Release);
                }
                VELA_EVENT_FAST_INPUT => {
                    st.sibling_entered.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(40));
                    if st.userdata_invalidated.load(Ordering::Acquire) {
                        st.touches_after_invalidate.fetch_add(1, Ordering::SeqCst);
                    } else {
                        st.sibling_finished_cleanly.store(true, Ordering::Release);
                    }
                }
                VELA_EVENT_CONTROL_JSON
                    // Only trigger stop once sibling FastInput callback is active.
                    if st.sibling_entered.load(Ordering::Acquire)
                        && !st.stop_started.swap(true, Ordering::AcqRel) =>
                {
                    let raw_handle = st.handle_slot.load(Ordering::Acquire);
                    assert_ne!(raw_handle, 0);
                    let started = std::time::Instant::now();
                    unsafe { vela_server_stop(raw_handle as *mut VelaServerHandle) };
                    st.stop_elapsed_ms
                        .store(started.elapsed().as_millis() as u64, Ordering::Release);
                    st.userdata_invalidated.store(true, Ordering::Release);
                    st.stop_returned.store(true, Ordering::Release);
                }
                _ => {}
            }
        }

        let srv_state = Arc::new(ReentrantServerState {
            handle_slot: AtomicUsize::new(0),
            connected: AtomicBool::new(false),
            sibling_entered: AtomicBool::new(false),
            sibling_finished_cleanly: AtomicBool::new(false),
            stop_started: AtomicBool::new(false),
            stop_returned: AtomicBool::new(false),
            userdata_invalidated: AtomicBool::new(false),
            touches_after_invalidate: AtomicUsize::new(0),
            stop_elapsed_ms: AtomicU64::new(0),
        });

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(reentrant_srv_cb),
                Arc::as_ptr(&srv_state) as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());
        srv_state
            .handle_slot
            .store(srv_handle as usize, Ordering::Release);

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();
            for _ in 0..200 {
                if srv_state.connected.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(srv_state.connected.load(Ordering::Acquire));

            // Enter 40ms sleeping FastInput callback on server worker #1
            client
                .send_fast_input(FastInputPacket {
                    op: FastInputOp::PointerDelta as u8,
                    flags: 0,
                    aux: 0,
                    f0: 1.0,
                    f1: 1.0,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                })
                .await
                .unwrap();
            for _ in 0..200 {
                if srv_state.sibling_entered.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            assert!(srv_state.sibling_entered.load(Ordering::Acquire));

            // Trigger re-entrant vela_server_stop from server control callback worker #2
            let _ = client
                .send_control(&ControlMessage::Ping { ts_us: 2 })
                .await;
            for _ in 0..400 {
                if srv_state.stop_returned.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            client.close();
        });

        assert!(
            srv_state.stop_returned.load(Ordering::Acquire),
            "re-entrant vela_server_stop must complete without self-deadlock"
        );
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            srv_state.sibling_finished_cleanly.load(Ordering::Acquire),
            "sibling FastInput callback must finish BEFORE re-entrant vela_server_stop returns"
        );
        assert_eq!(
            srv_state.touches_after_invalidate.load(Ordering::SeqCst),
            0,
            "ZERO sibling callbacks may touch userdata after re-entrant vela_server_stop returns"
        );
        assert!(
            srv_state.stop_elapsed_ms.load(Ordering::Acquire) >= 15,
            "re-entrant vela_server_stop must drain sleeping sibling callback"
        );
    }

    #[test]
    fn callback_barrier_intentional_disconnect_suppresses_disconnected_and_waits_300ms_inflight() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("vela-jni-barrier-test")
            .build()
            .unwrap();
        let barrier = Arc::new(CallbackBarrier::new());
        let close_notify = Arc::new(Notify::new());

        let inflight_started = Arc::new(AtomicBool::new(false));
        let inflight_finished_before_return = Arc::new(AtomicBool::new(false));
        let disconnect_returned = Arc::new(AtomicBool::new(false));
        let post_disconnect_callbacks = Arc::new(AtomicUsize::new(0));
        let disconnected_emitted = Arc::new(AtomicUsize::new(0));

        // 1. Slow 300ms in-flight callback (longer than SafeRuntime's 250ms shutdown timeout)
        {
            let barrier = barrier.clone();
            let started = inflight_started.clone();
            let finished = inflight_finished_before_return.clone();
            let returned = disconnect_returned.clone();
            let post = post_disconnect_callbacks.clone();
            rt.spawn(async move {
                barrier.run(|| {
                    started.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(300));
                    if returned.load(Ordering::Acquire) {
                        post.fetch_add(1, Ordering::SeqCst);
                    } else {
                        finished.store(true, Ordering::Release);
                    }
                });
            });
        }

        // 2. Simulated control receive loop that emits `onDisconnected` when session closes
        {
            let barrier = barrier.clone();
            let notify = close_notify.clone();
            let disc = disconnected_emitted.clone();
            let returned = disconnect_returned.clone();
            let post = post_disconnect_callbacks.clone();
            rt.spawn(async move {
                notify.notified().await;
                barrier.run(|| {
                    disc.fetch_add(1, Ordering::SeqCst);
                    if returned.load(Ordering::Acquire) {
                        post.fetch_add(1, Ordering::SeqCst);
                    }
                });
            });
        }

        for _ in 0..200 {
            if inflight_started.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(inflight_started.load(Ordering::Acquire));

        let safe_rt = SafeRuntime::new(rt);
        let t0 = std::time::Instant::now();
        // Exact nativeDisconnect / nativeRfbDisconnect sequence:
        barrier.mark_stopped();
        close_notify.notify_waiters();
        barrier.drain();
        safe_rt.shutdown();
        disconnect_returned.store(true, Ordering::Release);
        let elapsed = t0.elapsed();

        assert!(
            elapsed >= Duration::from_millis(250),
            "barrier.drain() must wait for full 300ms in-flight callback (elapsed={elapsed:?})"
        );
        assert!(
            inflight_finished_before_return.load(Ordering::Acquire),
            "300ms in-flight callback must finish BEFORE disconnect returns"
        );
        assert_eq!(
            disconnected_emitted.load(Ordering::SeqCst),
            0,
            "intentional disconnect must suppress spurious onDisconnected"
        );
        assert_eq!(
            post_disconnect_callbacks.load(Ordering::SeqCst),
            0,
            "ZERO callbacks may execute after disconnect returns"
        );
    }

    #[test]
    fn safe_runtime_cross_runtime_shutdown_waits_without_panic_and_self_runtime_uses_background() {
        // 1. Cross-runtime shutdown: shutting down Runtime A from inside a DIFFERENT Runtime B
        //    must offload `shutdown_timeout` to a helper OS thread (waits for blocking task, zero panic).
        let rt_a = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let blocking_started = Arc::new(AtomicBool::new(false));
        let blocking_finished = Arc::new(AtomicBool::new(false));
        {
            let started = blocking_started.clone();
            let finished = blocking_finished.clone();
            rt_a.spawn_blocking(move || {
                started.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(60));
                finished.store(true, Ordering::Release);
            });
        }
        for _ in 0..200 {
            if blocking_started.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(blocking_started.load(Ordering::Acquire));

        let safe_rt_a = SafeRuntime::new(rt_a);
        let rt_b = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt_b.block_on(async move {
            safe_rt_a.shutdown();
        });
        assert!(
            blocking_finished.load(Ordering::Acquire),
            "cross-runtime SafeRuntime::shutdown must wait via helper OS thread shutdown_timeout"
        );
        rt_b.shutdown_timeout(Duration::from_millis(250));

        // 2. Self-runtime shutdown: shutting down Runtime C from its OWN worker thread must
        //    detect matching runtime ID and use `shutdown_background()` with zero panic/deadlock.
        let rt_c = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let handle_c = rt_c.handle().clone();
        let safe_rt_c = Arc::new(SafeRuntime::new(rt_c));
        let done = Arc::new(AtomicBool::new(false));
        let safe_rt_c_bg = safe_rt_c.clone();
        let done_bg = done.clone();
        handle_c.spawn(async move {
            safe_rt_c_bg.shutdown();
            done_bg.store(true, Ordering::Release);
        });
        for _ in 0..200 {
            if done.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            done.load(Ordering::Acquire),
            "self-runtime SafeRuntime::shutdown must complete cleanly via shutdown_background"
        );
    }

    #[test]
    fn callback_barrier_persistent_worker_2500_emissions_and_panic_unwind_keep_depth_zero() {
        let barrier = Arc::new(CallbackBarrier::new());
        let executed = Arc::new(AtomicUsize::new(0));
        let b_bg = barrier.clone();
        let e_bg = executed.clone();

        let jh = std::thread::spawn(move || {
            for i in 0..2_500usize {
                let ran = b_bg.run(|| {
                    e_bg.fetch_add(1, Ordering::Relaxed);
                    // Exercise nested re-entrant emission periodically
                    if i.is_multiple_of(250) {
                        assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                        b_bg.run(|| {
                            assert_eq!(b_bg.current_thread_depth_for_test(), 2);
                        });
                        assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                    }
                });
                assert!(ran);
                assert_eq!(b_bg.current_thread_depth_for_test(), 0);
            }

            // Verify panic inside callback still runs Drop guard and cleans depth + active count.
            let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
                b_bg.run(|| {
                    assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                    panic!("simulated callback panic");
                });
            }));
            assert!(panicked.is_err());
            assert_eq!(b_bg.current_thread_depth_for_test(), 0);
            assert_eq!(b_bg.active_count(), 0);
        });
        jh.join().unwrap();

        assert_eq!(executed.load(Ordering::SeqCst), 2_500);
        barrier.mark_stopped();
        assert!(!barrier.run(|| {
            executed.fetch_add(1, Ordering::SeqCst);
        }));
        barrier.drain();
        assert_eq!(barrier.active_count(), 0);
        assert_eq!(executed.load(Ordering::SeqCst), 2_500);
    }

    #[test]
    fn ffi_late_set_target_fps_cap_60hz_25mbps_preserves_usb_45mbps_ceiling_and_file_progress() {
        struct UsbAbrState {
            connected: AtomicBool,
            abr_updates: Mutex<Vec<(u32, u8)>>,
        }

        extern "C" fn usb_abr_cb(
            userdata: *mut c_void,
            event_kind: u32,
            data: *const u8,
            len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const UsbAbrState) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_ABR_UPDATE if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes)
                        && let (Some(kbps), Some(fps)) =
                            (v["target_bitrate_kbps"].as_u64(), v["target_fps"].as_u64())
                    {
                        st.abr_updates
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((kbps as u32, fps as u8));
                    }
                }
                _ => {}
            }
        }

        let state = Box::new(UsbAbrState {
            connected: AtomicBool::new(false),
            abr_updates: Mutex::new(Vec::new()),
        });
        let state_ptr = &*state as *const UsbAbrState as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(bind.as_ptr(), std::ptr::null(), Some(usb_abr_cb), state_ptr)
        };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let temp_root =
            std::env::temp_dir().join(format!("vela_ffi_progress_test_{}", std::process::id()));
        let client_dl = temp_root.join("client_dl");
        std::fs::create_dir_all(&client_dl).unwrap();
        let large_src = temp_root.join("large_host_file.bin");
        let large_len = 1_600 * 1024; // ~1.6 MiB -> >= 3 throttled intermediate FileProgress events
        std::fs::write(&large_src, vec![0xABu8; large_len]).unwrap();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect loopback/USB");
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();

            for _ in 0..100 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // Wait for at least one ABR tick so the ultra-low-RTT / USB-C 45 Mbps boost is active.
            for _ in 0..100 {
                if !state
                    .abr_updates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            // Simulate a late 60Hz ClientCapabilities/RefreshRateControl cap (60 fps, 25 Mbps).
            assert!(unsafe { vela_server_set_target_fps_cap(handle, 60, 25_000) });

            // Verify unified ABR controller preserved its 45 Mbps ceiling floor while applying 60 fps.
            let inner = lookup_server_handle(handle).expect("live server handle");
            let (max_kbps, max_fps) = {
                let guard = inner.active_session.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().expect("active session").session.abr_caps()
            };
            assert_eq!(
                max_kbps, 45_000,
                "late vela_server_set_target_fps_cap(60, 25_000) must preserve active 45 Mbps USB ceiling"
            );
            assert_eq!(max_fps, 60);

            // Also verify ABR ticks actually ramp above 25 Mbps all the way to 45 Mbps @ 60 fps.
            for _ in 0..150 {
                let hit_45m = state
                    .abr_updates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|&(kbps, fps)| kbps >= 45_000 && fps == 60);
                if hit_45m {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let updates = state
                .abr_updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            assert!(
                updates.iter().any(|&(kbps, fps)| kbps >= 45_000 && fps == 60),
                "expected ABR to climb to 45_000 kbps @ 60 fps after late 25_000 cap, got {updates:?}"
            );

            // Verify vela_server_send_file emits throttled intermediate done=false FileProgress
            // updates followed by final done=true.
            let src_c = CString::new(large_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 707, src_c.as_ptr()) });
            let (xfer_id, _recv_path, recv_bytes, _sha) =
                client.accept_file_stream(&client_dl).await.unwrap();
            assert_eq!(xfer_id, 707);
            assert_eq!(recv_bytes, large_len as u64);

            let mut intermediate_bytes = Vec::new();
            let mut saw_done = false;
            for _ in 0..32 {
                let msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                    .await
                    .expect("FileProgress")
                    .unwrap();
                if let ControlMessage::FileProgress {
                    transfer_id: 707,
                    bytes_done,
                    total_bytes,
                    done,
                    error,
                } = msg
                {
                    assert!(error.is_empty());
                    assert_eq!(total_bytes, large_len as u64);
                    if done {
                        assert_eq!(bytes_done, large_len as u64);
                        saw_done = true;
                        break;
                    } else if bytes_done > 0 {
                        intermediate_bytes.push(bytes_done);
                    }
                }
            }
            assert!(saw_done, "must receive final done=true FileProgress");
            assert!(
                intermediate_bytes.len() >= 2,
                "expected >= 2 intermediate done=false FileProgress events, got {intermediate_bytes:?}"
            );
            assert!(
                intermediate_bytes.windows(2).all(|w| w[0] < w[1]),
                "intermediate bytes_done must be strictly monotonic: {intermediate_bytes:?}"
            );

            client.close();
        });

        unsafe { vela_server_stop(handle) };
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn ffi_server_send_file_emits_local_file_progress_and_error_events() {
        struct LocalProgressState {
            connected: AtomicBool,
            local_controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn local_cb(
            userdata: *mut c_void,
            event_kind: u32,
            data: *const u8,
            len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const LocalProgressState) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let raw = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(raw) {
                        st.local_controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let state = Box::new(LocalProgressState {
            connected: AtomicBool::new(false),
            local_controls: Mutex::new(Vec::new()),
        });
        let state_ptr = &*state as *const LocalProgressState as *mut c_void;

        let temp_root = std::env::temp_dir().join(format!(
            "vela_ffi_local_file_progress_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&temp_root);
        let client_dl = temp_root.join("cli_dl");
        std::fs::create_dir_all(&client_dl).unwrap();

        let large_len = 1_536 * 1024usize;
        let large_src = temp_root.join("host_outgoing.bin");
        let large_data = vec![0x5Au8; large_len];
        std::fs::write(&large_src, &large_data).unwrap();

        let small_src = temp_root.join("host_rejected.bin");
        std::fs::write(&small_src, b"rejected payload").unwrap();

        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(bind.as_ptr(), std::ptr::null(), Some(local_cb), state_ptr)
        };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();

            for _ in 0..50 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // 1. Successful transfer emits local intermediate done=false AND terminal done=true events
            let large_c = CString::new(large_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 808, large_c.as_ptr()) });
            let (xfer_id, _recv_path, recv_bytes, _sha) =
                client.accept_file_stream(&client_dl).await.unwrap();
            assert_eq!(xfer_id, 808);
            assert_eq!(recv_bytes, large_len as u64);

            for _ in 0..100 {
                let done_seen = state
                    .local_controls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|m| {
                        matches!(
                            m,
                            ControlMessage::FileProgress {
                                transfer_id: 808,
                                done: true,
                                ..
                            }
                        )
                    });
                if done_seen {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            let progress_808: Vec<(u64, u64, bool, String)> = state
                .local_controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter_map(|m| match m {
                    ControlMessage::FileProgress {
                        transfer_id: 808,
                        bytes_done,
                        total_bytes,
                        done,
                        error,
                    } => Some((*bytes_done, *total_bytes, *done, error.clone())),
                    _ => None,
                })
                .collect();

            let intermediate_808: Vec<u64> = progress_808
                .iter()
                .filter(|(b, total, done, err)| !done && err.is_empty() && *b > 0 && *b < *total)
                .map(|(b, _, _, _)| *b)
                .collect();
            assert!(
                intermediate_808.len() >= 2,
                "expected >= 2 local intermediate done=false FileProgress events, got {progress_808:?}"
            );
            assert!(
                intermediate_808.windows(2).all(|w| w[0] < w[1]),
                "local intermediate bytes_done must be monotonic: {intermediate_808:?}"
            );
            assert!(
                progress_808.iter().any(|(b, total, done, err)| *done
                    && err.is_empty()
                    && *b == large_len as u64
                    && *total == large_len as u64),
                "expected local terminal done=true success FileProgress, got {progress_808:?}"
            );

            // 2. Peer-rejected transfer emits local terminal done=true error FileProgress event
            client.set_file_transfer_authorizer(|_, _| false);
            let small_c = CString::new(small_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 809, small_c.as_ptr()) });
            let reject_res = client.accept_file_stream(&client_dl).await;
            assert!(reject_res.is_err(), "unauthorized transfer must be rejected by client");

            for _ in 0..100 {
                let err_seen = state
                    .local_controls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|m| {
                        matches!(
                            m,
                            ControlMessage::FileProgress {
                                transfer_id: 809,
                                done: true,
                                error,
                                ..
                            } if !error.is_empty()
                        )
                    });
                if err_seen {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            let progress_809: Vec<(bool, String)> = state
                .local_controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter_map(|m| match m {
                    ControlMessage::FileProgress {
                        transfer_id: 809,
                        done,
                        error,
                        ..
                    } => Some((*done, error.clone())),
                    _ => None,
                })
                .collect();
            assert!(
                progress_809.iter().any(|(done, err)| *done && !err.is_empty()),
                "expected local terminal done=true error FileProgress on peer rejection, got {progress_809:?}"
            );

            client.close();
        });

        unsafe { vela_server_stop(handle) };
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn send_video_ex_distinguishes_invalid_arg_disconnected_ok_and_queue_full() {
        let sample = [0u8, 0, 0, 1, 0x26];
        // Invalid args
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    std::ptr::null(),
                    1,
                    1,
                    0,
                    1280,
                    720,
                    2,
                    1,
                    std::ptr::null(),
                    0,
                )
            },
            VELA_SEND_INVALID_ARG
        );
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    std::ptr::null(),
                    1,
                    1,
                    0,
                    1280,
                    720,
                    99, // unknown codec
                    1,
                    sample.as_ptr(),
                    sample.len(),
                )
            },
            VELA_SEND_INVALID_ARG
        );
        // Null/unknown server handle -> disconnected
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    std::ptr::null(),
                    1,
                    1,
                    0,
                    1280,
                    720,
                    2,
                    1,
                    sample.as_ptr(),
                    sample.len(),
                )
            },
            VELA_SEND_DISCONNECTED
        );

        // Live server with no client -> disconnected
        extern "C" fn noop_cb(_: *mut c_void, _: u32, _: *const u8, _: usize) {}
        let bind_c = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind_c.as_ptr(),
                std::ptr::null(),
                Some(noop_cb),
                std::ptr::null_mut(),
            )
        };
        assert!(!srv_handle.is_null());
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    srv_handle,
                    1,
                    1,
                    0,
                    1280,
                    720,
                    2,
                    1,
                    sample.as_ptr(),
                    sample.len(),
                )
            },
            VELA_SEND_DISCONNECTED
        );

        // Connect a real loopback client so `active_session` is populated, then swap in a 1-slot
        // bounded `video_tx` with a held receiver to verify `VELA_SEND_OK` -> `VELA_SEND_QUEUE_FULL`.
        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let fp_len =
            unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = String::from_utf8(
            fp_buf[..fp_len]
                .iter()
                .map(|&b| b as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let h = lookup_server_handle(srv_handle).unwrap();
        let rt = Runtime::new().unwrap();
        let _client = rt.block_on(async {
            let (c, _, _) =
                vela_transport::connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .unwrap();
            c.send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();
            c
        });
        for _ in 0..200 {
            if h.active_session.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (v_tx, _v_rx) = mpsc::channel::<(VideoFrameHeader, Bytes)>(1);
        {
            let mut guard = h.active_session.lock().unwrap();
            let slot = guard.as_mut().expect("active loopback session");
            slot.video_tx = v_tx;
        }

        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    srv_handle,
                    1,
                    1,
                    1000,
                    1280,
                    720,
                    2,
                    1,
                    sample.as_ptr(),
                    sample.len(),
                )
            },
            VELA_SEND_OK
        );
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    srv_handle,
                    1,
                    2,
                    2000,
                    1280,
                    720,
                    2,
                    0,
                    sample.as_ptr(),
                    sample.len(),
                )
            },
            VELA_SEND_QUEUE_FULL
        );
        unsafe { vela_server_stop(srv_handle) };
    }

    #[test]
    fn ffi_v07_gamepad_fast_input_ex_and_control_roundtrip() {
        use vela_protocol::{
            GAMEPAD_BTN_NORTH, GAMEPAD_BTN_RIGHT_SHOULDER, GAMEPAD_BTN_SOUTH, GamepadKind,
            GamepadState,
        };

        struct SrvState {
            connected: AtomicBool,
            fast_pkt: Mutex<Option<[u8; FastInputPacket::WIRE_LEN]>>,
            controls: Mutex<Vec<ControlMessage>>,
        }
        struct CliState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_FAST_INPUT if !data.is_null() && len == FastInputPacket::WIRE_LEN => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    let mut arr = [0u8; FastInputPacket::WIRE_LEN];
                    arr.copy_from_slice(bytes);
                    *st.fast_pkt.lock().unwrap_or_else(|e| e.into_inner()) = Some(arr);
                }
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        extern "C" fn cli_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const CliState) };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            fast_pkt: Mutex::new(None),
            controls: Mutex::new(Vec::new()),
        });
        let cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let cand = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());

        // Client -> Server: GamepadConnect
        let connect_msg = ControlMessage::GamepadConnect {
            slot: 2,
            kind: GamepadKind::DualShock4,
            name: "DualSense".into(),
        };
        let connect_json = serde_json::to_vec(&connect_msg).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, connect_json.as_ptr(), connect_json.len())
        });

        for _ in 0..200 {
            if srv_state.connected.load(Ordering::SeqCst)
                && cli_state.connected.load(Ordering::SeqCst)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(srv_state.connected.load(Ordering::SeqCst));
        assert!(cli_state.connected.load(Ordering::SeqCst));

        // Reject invalid op on vela_client_send_fast_input_ex
        assert!(!unsafe {
            vela_client_send_fast_input_ex(cli_handle, 99, 0, 0, 0.0, 0.0, 0.0, 0.0, 0.0)
        });

        // Client -> Server: full 24-byte GamepadState via vela_client_send_fast_input_ex
        let expected_state = GamepadState {
            slot: 2,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_NORTH | GAMEPAD_BTN_RIGHT_SHOULDER,
            lx: -0.625,
            ly: 0.875,
            rx: 0.25,
            ry: -0.5,
            lt: 77,
            rt: 211,
        };
        let sent_pkt = expected_state.to_fast_packet(true);
        assert!(unsafe {
            vela_client_send_fast_input_ex(
                cli_handle,
                sent_pkt.op,
                sent_pkt.flags,
                sent_pkt.aux,
                sent_pkt.f0,
                sent_pkt.f1,
                sent_pkt.f2,
                sent_pkt.f3,
                sent_pkt.f4,
            )
        });

        // Server -> Client: GamepadStatus + GamepadRumble
        let status_msg = ControlMessage::GamepadStatus {
            slot: 2,
            connected: true,
            driver_ready: true,
            kind: GamepadKind::DualShock4,
            message: "ready".into(),
        };
        let rumble_msg = ControlMessage::GamepadRumble {
            slot: 2,
            large_motor: 190,
            small_motor: 85,
            duration_ms: 160,
        };
        for m in [&status_msg, &rumble_msg] {
            let j = serde_json::to_vec(m).unwrap();
            assert!(unsafe { vela_server_send_control_json(srv_handle, j.as_ptr(), j.len()) });
        }

        for _ in 0..200 {
            let got_fast = srv_state
                .fast_pkt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            let got_srv_ctrl = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&connect_msg);
            let cli_ctrls = cli_state.controls.lock().unwrap_or_else(|e| e.into_inner());
            let got_cli_ctrl = cli_ctrls.contains(&status_msg) && cli_ctrls.contains(&rumble_msg);
            drop(cli_ctrls);
            if got_fast && got_srv_ctrl && got_cli_ctrl {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let raw_fast = srv_state
            .fast_pkt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expect("server must receive VELA_EVENT_FAST_INPUT for op=5 GamepadState");
        let decoded_pkt = FastInputPacket::decode(&raw_fast).unwrap();
        assert_eq!(decoded_pkt, sent_pkt);
        assert_eq!(
            GamepadState::from_fast_packet(&decoded_pkt).unwrap(),
            expected_state
        );
        assert!(
            srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&connect_msg)
        );
        let cli_ctrls = cli_state.controls.lock().unwrap_or_else(|e| e.into_inner());
        assert!(cli_ctrls.contains(&status_msg));
        assert!(cli_ctrls.contains(&rumble_msg));
        drop(cli_ctrls);

        unsafe { vela_client_disconnect(cli_handle) };
        unsafe { vela_server_stop(srv_handle) };
    }

    #[test]
    fn enqueue_fast_input_reserves_capacity_for_reliable_stick_release_under_drag_flood() {
        let (tx, mut rx) = fast_input_channel(256);
        let drag = vela_protocol::GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.85,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        }
        .to_fast_packet(false);

        let mut accepted_drags = 0usize;
        for _ in 0..300 {
            if enqueue_fast_input(&tx, drag) {
                accepted_drags += 1;
            }
        }
        assert_eq!(
            accepted_drags,
            256 - FAST_INPUT_RELIABLE_RESERVE,
            "continuous drag motion must stop before exhausting the reliable-edge reserve"
        );

        let reliable_release = vela_protocol::GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        }
        .to_fast_packet(true);
        assert!(
            enqueue_fast_input(&tx, reliable_release),
            "reliable stick release must succeed even when continuous drag saturated the non-reserved queue"
        );

        let neutral_without_flag = vela_protocol::GamepadState::default().to_fast_packet(false);
        assert!(
            enqueue_fast_input(&tx, neutral_without_flag),
            "neutral reset snapshot must succeed using the reliable-edge reserve"
        );

        let mut drained = Vec::new();
        while let Some(p) = rx.try_recv() {
            drained.push(p);
        }
        assert_eq!(drained.len(), accepted_drags + 2);
        assert_eq!(drained[drained.len() - 2], reliable_release);
        assert_eq!(drained[drained.len() - 1], neutral_without_flag);
    }

    #[test]
    fn fast_input_pointer_delta_stamps_cumulative_and_coalesces_when_full() {
        let (tx, mut rx) = fast_input_channel(256);
        let mut expected_dx = 0.0f64;
        let mut expected_dy = 0.0f64;

        // Enqueue 400 PointerDelta packets (> 256 queue capacity!) without draining:
        // every single call MUST succeed (never failing / falling back to Stream 0),
        // stamp POINTER_DELTA_FLAG_CUMULATIVE while preserving RAW_RELATIVE, and coalesce
        // pending displacement without losing a single pixel or touching reliable reserve!
        for i in 1..=400u32 {
            let dx = 1.25f32;
            let dy = -0.5f32;
            expected_dx += f64::from(dx);
            expected_dy += f64::from(dy);
            let pkt = FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: POINTER_DELTA_FLAG_RAW_RELATIVE,
                aux: 0,
                f0: dx,
                f1: dy,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            };
            assert!(
                enqueue_fast_input(&tx, pkt),
                "PointerDelta #{i} must coalesce and return true when queue is full"
            );
        }

        // Reliable gamepad release edge MUST still fit in the reserved tail slots!
        let reliable_release = vela_protocol::GamepadState::default().to_fast_packet(true);
        assert!(enqueue_fast_input(&tx, reliable_release));

        let mut drained = Vec::new();
        while let Some(p) = rx.try_recv() {
            drained.push(p);
        }
        assert_eq!(drained.last().copied(), Some(reliable_release));

        let mut tracker = vela_protocol::PointerDeltaCumTracker::new();
        let mut sum_inc_x = 0.0f64;
        let mut sum_inc_y = 0.0f64;
        let mut sum_tracked_x = 0.0f64;
        let mut sum_tracked_y = 0.0f64;
        let mut prev_seq = 0u16;
        for p in drained
            .iter()
            .filter(|p| p.op == FastInputOp::PointerDelta as u8)
        {
            assert_eq!(
                p.flags,
                POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
            );
            assert_ne!(p.aux, 0);
            assert!(p.aux > prev_seq);
            prev_seq = p.aux;
            sum_inc_x += f64::from(p.f0);
            sum_inc_y += f64::from(p.f1);
            let (tdx, tdy) = tracker
                .resolve(p)
                .expect("strictly monotonic cumulative seq");
            sum_tracked_x += f64::from(tdx);
            sum_tracked_y += f64::from(tdy);
        }
        assert!((sum_inc_x - expected_dx).abs() < 1e-3);
        assert!((sum_inc_y - expected_dy).abs() < 1e-3);
        assert!((sum_tracked_x - expected_dx).abs() < 1e-3);
        assert!((sum_tracked_y - expected_dy).abs() < 1e-3);
    }

    #[test]
    fn parse_usb_transport_priority_maps_known_and_unknown_codes() {
        assert_eq!(
            parse_usb_transport_priority(0),
            UsbTransportPriority::PreferUsb
        );
        assert_eq!(
            parse_usb_transport_priority(1),
            UsbTransportPriority::UsbOnly
        );
        assert_eq!(
            parse_usb_transport_priority(2),
            UsbTransportPriority::PreferLan
        );
        assert_eq!(
            parse_usb_transport_priority(-1),
            UsbTransportPriority::PreferUsb
        );
        assert_eq!(
            parse_usb_transport_priority(99),
            UsbTransportPriority::PreferUsb
        );
    }

    #[test]
    fn ffi_rtc_capabilities_handshake_activates_both_sides_and_keeps_legacy_client_silent() {
        use vela_protocol::{Orientation, VIDEO_FLAG_KEYFRAME};
        use vela_transport::rtc::RtcRoutingPolicy;

        struct SrvState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }
        struct CliState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        extern "C" fn cli_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const CliState) };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });
        let cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Part 1: Modern FFI client (`vela_client_connect`) performs automatic
        // `HelloAck -> RtcMediaCapabilities` bidirectional activation.
        let cand = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp.clone()).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());

        let hello = ControlMessage::Hello {
            protocol_version: 1,
            client_name: "vela-ffi-rtc-test".into(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        for _ in 0..200 {
            let srv_got_hello = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|m| matches!(m, ControlMessage::Hello { .. }));
            if srv_state.connected.load(Ordering::SeqCst)
                && cli_state.connected.load(Ordering::SeqCst)
                && srv_got_hello
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(srv_state.connected.load(Ordering::SeqCst));
        assert!(cli_state.connected.load(Ordering::SeqCst));

        // Host replies with `HelloAck`; client MUST automatically send `RtcMediaCapabilities`,
        // and host MUST automatically reply with its own `RtcMediaCapabilities`.
        let hello_ack = ControlMessage::HelloAck {
            protocol_version: 1,
            host_name: "vela-host-test".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        };
        let hello_ack_json = serde_json::to_vec(&hello_ack).unwrap();
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, hello_ack_json.as_ptr(), hello_ack_json.len())
        });

        let expected_caps = VelaSession::local_rtc_capabilities();
        for _ in 0..300 {
            let srv_got_caps = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps);
            let cli_got_caps = cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps);
            if srv_got_caps && cli_got_caps {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps),
            "host must automatically receive client's RtcMediaCapabilities after HelloAck"
        );
        assert!(
            cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps),
            "client must automatically receive host's RtcMediaCapabilities reply"
        );

        // Verify `peer_rtc_capable` is live on BOTH host and client sessions by checking that
        // `ForceRtcIfNegotiated` transitions both sessions into `VideoTransportMode::VelaRtc`.
        let srv_inner = lookup_server_handle(srv_handle).expect("live server handle");
        let srv_sess = srv_inner
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .expect("active host session")
            .session
            .clone();
        let cli_inner = lookup_client_c_handle(cli_handle).expect("live client handle");
        let cli_sess = cli_inner.session.clone();

        srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        cli_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: 1,
                pts_us: 16_666,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            let _ = srv_sess
                .send_video_frame(hdr, Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]))
                .await
                .unwrap();
            let _ = cli_sess
                .send_video_frame(hdr, Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]))
                .await
                .unwrap();
        });
        assert_eq!(
            srv_sess.video_transport_mode(),
            VideoTransportMode::VelaRtc,
            "host session must have peer_rtc_capable activated after handshake"
        );
        assert_eq!(
            cli_sess.video_transport_mode(),
            VideoTransportMode::VelaRtc,
            "client session must have peer_rtc_capable activated after handshake"
        );

        unsafe { vela_client_disconnect(cli_handle) };

        // Part 2: Legacy client (never sends `RtcMediaCapabilities`) receives ZERO unsolicited
        // `RtcMediaCapabilities` from host and remains pinned to `StreamPerFrame`.
        srv_state.connected.store(false, Ordering::SeqCst);
        srv_state
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        rt.block_on(async {
            let (legacy_client, _, _) =
                vela_transport::connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .expect("legacy connect");
            legacy_client.send_control(&hello).await.unwrap();

            for _ in 0..200 {
                let got_hello = srv_state
                    .controls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|m| matches!(m, ControlMessage::Hello { .. }));
                if srv_state.connected.load(Ordering::SeqCst) && got_hello {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(srv_state.connected.load(Ordering::SeqCst));

            assert!(unsafe {
                vela_server_send_control_json(
                    srv_handle,
                    hello_ack_json.as_ptr(),
                    hello_ack_json.len(),
                )
            });
            let ping = ControlMessage::Ping { ts_us: 9001 };
            let ping_json = serde_json::to_vec(&ping).unwrap();
            assert!(unsafe {
                vela_server_send_control_json(srv_handle, ping_json.as_ptr(), ping_json.len())
            });

            let m1 = tokio::time::timeout(Duration::from_secs(2), legacy_client.recv_control())
                .await
                .expect("legacy HelloAck timeout")
                .unwrap();
            assert_eq!(m1, hello_ack);
            let m2 = tokio::time::timeout(Duration::from_secs(2), legacy_client.recv_control())
                .await
                .expect("legacy Ping timeout")
                .unwrap();
            assert_eq!(m2, ping);

            let extra =
                tokio::time::timeout(Duration::from_millis(120), legacy_client.recv_control())
                    .await;
            assert!(
                extra.is_err(),
                "legacy client must receive ZERO unsolicited RtcMediaCapabilities, got {extra:?}"
            );

            let legacy_srv_sess = srv_inner
                .active_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .expect("active legacy session")
                .session
                .clone();
            legacy_srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
            let hdr = VideoFrameHeader {
                gop_id: 2,
                frame_id: 1,
                pts_us: 33_332,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            let _ = legacy_srv_sess
                .send_video_frame(hdr, Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]))
                .await
                .unwrap();
            assert_eq!(
                legacy_srv_sess.video_transport_mode(),
                VideoTransportMode::StreamPerFrame,
                "legacy peer without RtcMediaCapabilities must stay pinned to StreamPerFrame"
            );

            legacy_client.close();
        });

        unsafe { vela_server_stop(srv_handle) };

        // Part 3: Modern v0.8 FFI client (`vela_client_connect`) connecting to a host that NEVER
        // speaks `0x09` MUST NOT send Stream-0 `ControlMessage::RtcMediaCapabilities` (discriminant
        // 59) after `HelloAck`, so legacy v0.6/v0.7 hosts never hit a Stream-0 postcard decode crash.
        let legacy_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let legacy_srv = legacy_rt
            .block_on(async { VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap() });
        let legacy_port = legacy_srv.local_addr().unwrap().port();
        let legacy_fp = legacy_srv.fingerprint_hex();
        let legacy_cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });
        let legacy_cand = CString::new(format!("127.0.0.1:{legacy_port}")).unwrap();
        let legacy_fp_c = CString::new(legacy_fp).unwrap();

        let legacy_srv_handle = legacy_rt.spawn(async move {
            let sess = legacy_srv.accept().await.expect("legacy srv accept");
            let first = tokio::time::timeout(Duration::from_secs(3), sess.recv_control())
                .await
                .expect("legacy srv hello timeout")
                .expect("legacy srv hello");
            assert!(matches!(first, ControlMessage::Hello { .. }));
            sess.send_control(&hello_ack).await.unwrap();
            let ping = ControlMessage::Ping { ts_us: 77_001 };
            sess.send_control(&ping).await.unwrap();
            let next = tokio::time::timeout(Duration::from_secs(3), sess.recv_control())
                .await
                .expect("legacy srv pong timeout")
                .expect("legacy srv pong");
            assert!(
                matches!(next, ControlMessage::Pong { ts_us: 77_001, .. }),
                "v0.8 FFI client MUST NOT send Stream-0 RtcMediaCapabilities (discriminant 59) after HelloAck; got {next:?}"
            );
            sess
        });

        let legacy_cli_handle = unsafe {
            vela_client_connect(
                legacy_cand.as_ptr(),
                legacy_fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*legacy_cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!legacy_cli_handle.is_null());
        assert!(unsafe {
            vela_client_send_control_json(legacy_cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        for _ in 0..300 {
            let got_ping = legacy_cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|m| matches!(m, ControlMessage::Ping { ts_us: 77_001 }));
            if got_ping {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let pong_json = serde_json::to_vec(&ControlMessage::Pong {
            ts_us: 77_001,
            rtt_us: 500,
            fps: 60,
            bitrate_kbps: 20_000,
        })
        .unwrap();
        assert!(unsafe {
            vela_client_send_control_json(legacy_cli_handle, pong_json.as_ptr(), pong_json.len())
        });

        let legacy_srv_sess = legacy_rt.block_on(async { legacy_srv_handle.await.unwrap() });
        let legacy_cli_inner =
            lookup_client_c_handle(legacy_cli_handle).expect("live v0.8 client handle");
        let legacy_cli_sess = legacy_cli_inner.session.clone();
        legacy_cli_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        legacy_rt.block_on(async {
            let hdr = VideoFrameHeader {
                gop_id: 3,
                frame_id: 1,
                pts_us: 16_666,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            let _ = legacy_cli_sess
                .send_video_frame(hdr, Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]))
                .await
                .unwrap();
        });
        assert_eq!(
            legacy_cli_sess.video_transport_mode(),
            VideoTransportMode::StreamPerFrame,
            "v0.8 FFI client talking to non-RTC host must remain pinned to StreamPerFrame"
        );
        legacy_srv_sess.close();
        unsafe { vela_client_disconnect(legacy_cli_handle) };
    }

    #[test]
    fn ffi_vela_rtc_target_caps_and_gcc_abr_single_source_of_truth() {
        use vela_protocol::{Orientation, VIDEO_FLAG_KEYFRAME};
        use vela_transport::rtc::RtcRoutingPolicy;

        struct SrvState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
            abr_updates: Mutex<Vec<(u32, u8)>>,
        }
        struct CliState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                VELA_EVENT_ABR_UPDATE if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes)
                        && let (Some(kbps), Some(fps)) =
                            (v["target_bitrate_kbps"].as_u64(), v["target_fps"].as_u64())
                    {
                        st.abr_updates
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((kbps as u32, fps as u8));
                    }
                }
                _ => {}
            }
        }

        extern "C" fn cli_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const CliState) };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
            abr_updates: Mutex::new(Vec::new()),
        });
        let cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let cand = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());

        let hello = ControlMessage::Hello {
            protocol_version: 1,
            client_name: "vela-ffi-gcc-test".into(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        for _ in 0..200 {
            let got_hello = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|m| matches!(m, ControlMessage::Hello { .. }));
            if srv_state.connected.load(Ordering::SeqCst)
                && cli_state.connected.load(Ordering::SeqCst)
                && got_hello
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let hello_ack = ControlMessage::HelloAck {
            protocol_version: 1,
            host_name: "vela-host-gcc".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        };
        let hello_ack_json = serde_json::to_vec(&hello_ack).unwrap();
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, hello_ack_json.as_ptr(), hello_ack_json.len())
        });

        let expected_caps = VelaSession::local_rtc_capabilities();
        for _ in 0..300 {
            let srv_got = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps);
            let cli_got = cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps);
            if srv_got && cli_got {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps)
        );

        let srv_inner = lookup_server_handle(srv_handle).expect("live server handle");
        let srv_sess = {
            let guard = srv_inner
                .active_session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.as_ref().expect("active host session").session.clone()
        };

        // 1. Verify `vela_server_set_target_fps_cap` propagates both FPS and bitrate caps into
        //    `VelaSession`'s unified rate controller.
        assert!(unsafe { vela_server_set_target_fps_cap(srv_handle, 120, 48_000) });
        assert_eq!(
            srv_sess.rtc_sender_telemetry().target_fps,
            120,
            "120fps cap must propagate into VelaSession unified rate controller"
        );

        // Clear the loopback ultra-low-RTT floor so a lower bitrate cap (12 Mbps / 60 fps)
        // directly clamps the unified controller's active target bitrate & fps.
        let _ = srv_sess.set_abr_ultra_low_rtt_floor_kbps(0);
        assert!(unsafe { vela_server_set_target_fps_cap(srv_handle, 60, 12_000) });
        let clamped_tele = srv_sess.rtc_sender_telemetry();
        assert_eq!(clamped_tele.target_bitrate_kbps, 12_000);
        assert_eq!(clamped_tele.target_fps, 60);

        // Raise cap back to 48 Mbps / 120 fps and force `VelaRtc` mode over negotiated peers.
        // Clear any pre-VelaRtc updates before forcing VelaRtc so the check below is immune to
        // whether the 250ms ABR tick fires slightly before or after Step 1 completes.
        srv_state
            .abr_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        assert!(unsafe { vela_server_set_target_fps_cap(srv_handle, 120, 48_000) });
        srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);

        // Send real video frames over FFI so the client emits real `0x18` feedback datagrams
        // and GCC ABR 3.0 produces a live `latest_rtc_abr_action()`.
        let payload = vec![0x42u8; 6_000];
        for frame_id in 1..=12u32 {
            let flags = if frame_id == 1 {
                VIDEO_FLAG_KEYFRAME
            } else {
                0
            };
            assert_eq!(
                unsafe {
                    vela_server_send_video_ex(
                        srv_handle,
                        1,
                        frame_id,
                        u64::from(frame_id) * 16_666,
                        1920,
                        1080,
                        2,
                        flags,
                        payload.as_ptr(),
                        payload.len(),
                    )
                },
                VELA_SEND_OK
            );
            std::thread::sleep(Duration::from_millis(15));
        }

        for _ in 0..200 {
            if srv_sess.video_transport_mode() == VideoTransportMode::VelaRtc
                && srv_sess.latest_rtc_abr_action().is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(srv_sess.video_transport_mode(), VideoTransportMode::VelaRtc);
        let gcc_action = srv_sess
            .latest_rtc_abr_action()
            .expect("GCC ABR 3.0 must produce a live action after 0x18 feedback");
        assert!(
            gcc_action.target_bitrate_kbps >= 12_000 - vela_transport::STARTUP_AUDIO_RESERVE_KBPS,
            "GCC ABR 3.0 on clean loopback must stay high (accounting for default 96 kbps audio reserve), got {gcc_action:?}"
        );

        // 2. Deliberately inject poisonous StreamPerFrame samples into `on_stream_abr_sample`
        //    while in `VelaRtc` mode and verify `UnifiedRateController` ignores them completely
        //    so `VELA_EVENT_ABR_UPDATE` emits authoritative GCC ABR 3.0 actions only.
        for _ in 0..20 {
            let _ = srv_sess.on_stream_abr_sample(
                TransportStatsSample {
                    rtt: Duration::from_millis(200),
                    lost_packets_delta: 40,
                    sent_packets_delta: 100,
                    congestion_events_delta: 5,
                    cwnd_bytes: 4 * 1024,
                    actual_send_kbps: Some(1_000),
                },
                true,
            );
        }

        // Keep sending frames for ~650ms (2-3 ABR ticks) so GCC updates & ticks run in VelaRtc.
        for frame_id in 13..=35u32 {
            let _ = unsafe {
                vela_server_send_video_ex(
                    srv_handle,
                    1,
                    frame_id,
                    u64::from(frame_id) * 16_666,
                    1920,
                    1080,
                    2,
                    0,
                    payload.as_ptr(),
                    payload.len(),
                )
            };
            std::thread::sleep(Duration::from_millis(30));
        }

        // Stop sending frames and allow up to 600ms (>2 ABR 250ms ticks) for final feedback
        // and the authoritative GCC ABR 3.0 tick to converge into `VELA_EVENT_ABR_UPDATE`.
        let mut live_gcc = srv_sess
            .latest_rtc_abr_action()
            .expect("live GCC action in VelaRtc");
        let mut updates = Vec::new();
        for _ in 0..60 {
            live_gcc = srv_sess
                .latest_rtc_abr_action()
                .expect("live GCC action in VelaRtc");
            updates = srv_state
                .abr_updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if updates.last().copied() == Some((live_gcc.target_bitrate_kbps, live_gcc.target_fps))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !updates.is_empty(),
            "expected VELA_EVENT_ABR_UPDATE emitted from GCC ABR 3.0 in VelaRtc mode"
        );
        assert!(
            updates.iter().all(|&(kbps, fps)| {
                kbps >= 12_000 - vela_transport::STARTUP_AUDIO_RESERVE_KBPS && fps >= 60
            }),
            "legacy ABR 2.5 (poisoned to 2_000 kbps / 30 fps) must NEVER clobber GCC in VelaRtc mode: updates={updates:?}"
        );
        assert_eq!(
            updates.last().copied(),
            Some((live_gcc.target_bitrate_kbps, live_gcc.target_fps)),
            "latest VELA_EVENT_ABR_UPDATE must match authoritative GCC ABR 3.0 action"
        );

        unsafe { vela_client_disconnect(cli_handle) };
        unsafe { vela_server_stop(srv_handle) };
    }

    #[test]
    fn video_handle_reports_fatal_send_error_with_structured_diagnostic_and_disconnect() {
        use vela_protocol::VIDEO_FLAG_KEYFRAME;
        use vela_transport::connect_race;

        struct SrvDiagState {
            disconnected: AtomicUsize,
            diagnostics: Mutex<Vec<serde_json::Value>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvDiagState) };
            match kind {
                VELA_EVENT_CLIENT_DISCONNECTED => {
                    st.disconnected.fetch_add(1, Ordering::SeqCst);
                }
                VELA_EVENT_TRANSPORT_DIAGNOSTIC if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                        st.diagnostics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(val);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvDiagState {
            disconnected: AtomicUsize::new(0),
            diagnostics: Mutex::new(Vec::new()),
        });
        let cb = CallbackCtx {
            cb: srv_cb,
            userdata: &*srv_state as *const SrvDiagState as usize,
            barrier: Arc::new(CallbackBarrier::new()),
        };

        let rt = Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let accept_task = tokio::spawn(async move { server.accept().await.unwrap() });
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .unwrap();
            let srv_sess = Arc::new(accept_task.await.unwrap());

            let (control_tx, _control_rx) = mpsc::channel(4);
            let (audio_tx, _audio_rx) = audio_fresh_channel(4);
            let (video_tx, video_rx) = mpsc::channel(4);
            let (still_tx, _still_rx) = mpsc::channel(4);
            let (cursor_tx, _cursor_rx) = mpsc::channel(4);
            let (asset_tx, _asset_rx) = mpsc::channel(4);
            let sess_slot = Arc::new(Mutex::new(Some(ActiveSessionSlot {
                session: srv_sess.clone(),
                control_tx,
                audio_tx,
                video_tx: video_tx.clone(),
                still_tx,
                cursor_tx,
                asset_tx,
                authorized_file_transfers: Arc::new(Mutex::new(HashMap::new())),
                direct_endpoints_pushed: Arc::new(AtomicBool::new(false)),
                peer_permission_tier: Arc::new(AtomicU8::new(
                    ClientPermissionTier::FullControl.as_u8(),
                )),
            })));

            // Close the real QUIC transport and drive the exact production `run_video_pump`
            // loop so `send_video_frame` returns a real fatal transport error.
            srv_sess.close();
            let hdr = VideoFrameHeader {
                gop_id: 9,
                frame_id: 1,
                pts_us: 16_666,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            video_tx
                .send((hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26])))
                .await
                .unwrap();

            run_video_pump(
                video_rx,
                srv_sess.clone(),
                Arc::new(Mutex::new(None)),
                cb.clone(),
                sess_slot.clone(),
                "127.0.0.1:test".into(),
            )
            .await;

            assert!(
                sess_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none(),
                "fatal video_handle closure must clear active session slot"
            );
            client.close();
        });

        let diags = srv_state
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            diags.iter().any(|d| d["source"] == "video_handle"
                && d["fatal"] == true
                && d["gop_id"] == 9
                && d["frame_id"] == 1
                && d["error"].as_str().is_some_and(|s| !s.is_empty())),
            "expected structured fatal video_handle diagnostic, got {diags:?}"
        );
        assert_eq!(
            srv_state.disconnected.load(Ordering::SeqCst),
            1,
            "fatal video_handle closure must emit exactly one VELA_EVENT_CLIENT_DISCONNECTED"
        );
    }

    #[test]
    fn ffi_host_direct_endpoints_gated_on_rtc_capability_and_ipv6_client_connect() {
        use vela_protocol::Orientation;

        struct SrvState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }
        struct CliState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        extern "C" fn cli_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const CliState) };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });
        let bind = CString::new("0.0.0.0:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());
        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Invalid payloads must fail closed.
        assert!(!unsafe { vela_server_set_direct_endpoints(srv_handle, std::ptr::null(), 0) });
        let bad_json = br#"{"type":"other","port":47890}"#;
        assert!(!unsafe {
            vela_server_set_direct_endpoints(srv_handle, bad_json.as_ptr(), bad_json.len())
        });
        let unrelated_json = br#"{"foo":"bar"}"#;
        assert!(!unsafe {
            vela_server_set_direct_endpoints(
                srv_handle,
                unrelated_json.as_ptr(),
                unrelated_json.len(),
            )
        });

        // Pre-populate direct endpoints with flat JSON (`port: 0` defaults to server's bound port).
        let init_ep = br#"{"lan_ipv4":"192.168.1.50","tailscale_ip":"100.64.0.5","global_ipv6s":["240e:390::1"],"port":0}"#;
        assert!(unsafe {
            vela_server_set_direct_endpoints(srv_handle, init_ep.as_ptr(), init_ep.len())
        });

        let hello = ControlMessage::Hello {
            protocol_version: 1,
            client_name: "legacy-client".into(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        };
        let hello_ack = ControlMessage::HelloAck {
            protocol_version: 1,
            host_name: "vela-host".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        };
        let hello_ack_json = serde_json::to_vec(&hello_ack).unwrap();

        // Part 1: Legacy client (never sends RtcMediaCapabilities) MUST NEVER receive discriminant 60,
        // even when `vela_server_set_direct_endpoints` is called before AND during the session!
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
            let (legacy_client, _, _) =
                vela_transport::connect_race(&[v4_addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .expect("legacy connect");
            legacy_client.send_control(&hello).await.unwrap();
            for _ in 0..200 {
                let got_hello = srv_state
                    .controls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|m| matches!(m, ControlMessage::Hello { .. }));
                if srv_state.connected.load(Ordering::SeqCst) && got_hello {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(unsafe {
                vela_server_send_control_json(
                    srv_handle,
                    hello_ack_json.as_ptr(),
                    hello_ack_json.len(),
                )
            });
            // Update direct endpoints while legacy client is active -> MUST stay suppressed!
            let live_ep = br#"{"type":"host_direct_endpoints","lan_ipv4":"192.168.1.50","tailscale_ip":"100.64.0.5","global_ipv6s":["240e:390::1"],"port":0}"#;
            assert!(unsafe {
                vela_server_set_direct_endpoints(srv_handle, live_ep.as_ptr(), live_ep.len())
            });
            let ping = ControlMessage::Ping { ts_us: 4242 };
            let ping_json = serde_json::to_vec(&ping).unwrap();
            assert!(unsafe {
                vela_server_send_control_json(srv_handle, ping_json.as_ptr(), ping_json.len())
            });
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), legacy_client.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                hello_ack
            );
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), legacy_client.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                ping
            );
            let extra =
                tokio::time::timeout(Duration::from_millis(120), legacy_client.recv_control())
                    .await;
            assert!(
                extra.is_err(),
                "legacy client MUST NEVER receive HostDirectEndpoints (discriminant 60), got {extra:?}"
            );
            legacy_client.close();
        });

        // Part 2: Modern FFI client dialing over IPv6 literal (`[::1]:port`, falling back to IPv4
        // only if OS disabled IPv6) negotiates 0x09 RtcCapabilities, automatically receives the
        // stored HostDirectEndpoints, AND immediately receives live updates!
        srv_state.connected.store(false, Ordering::SeqCst);
        srv_state
            .controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });
        let srv_inner = lookup_server_handle(srv_handle).unwrap();
        let dial_str = if srv_inner
            .server
            .local_addr()
            .map(|a| a.is_ipv6())
            .unwrap_or(false)
        {
            format!("[::1]:{port}")
        } else {
            format!("127.0.0.1:{port}")
        };
        let cand = CString::new(dial_str).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());

        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });
        for _ in 0..200 {
            let got_hello = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|m| matches!(m, ControlMessage::Hello { .. }));
            if srv_state.connected.load(Ordering::SeqCst)
                && cli_state.connected.load(Ordering::SeqCst)
                && got_hello
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, hello_ack_json.as_ptr(), hello_ack_json.len())
        });

        let expected_initial = ControlMessage::HostDirectEndpoints {
            lan_ipv4: "192.168.1.50".into(),
            tailscale_ip: "100.64.0.5".into(),
            global_ipv6s: vec!["240e:390::1".into()],
            port,
        };
        for _ in 0..300 {
            if cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_initial)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_initial),
            "capable client must automatically receive stored HostDirectEndpoints after RTC negotiation"
        );

        // Live network change update pushes immediately to connected capable peer!
        let updated_ep = format!(
            "{{\"type\":\"host_direct_endpoints\",\"lan_ipv4\":\"192.168.2.88\",\"tailscale_ip\":\"100.64.0.5\",\"global_ipv6s\":[\"240e:390::2\",\"240e:390::2\"],\"port\":{port}}}"
        );
        assert!(unsafe {
            vela_server_set_direct_endpoints(srv_handle, updated_ep.as_ptr(), updated_ep.len())
        });
        let expected_updated = ControlMessage::HostDirectEndpoints {
            lan_ipv4: "192.168.2.88".into(),
            tailscale_ip: "100.64.0.5".into(),
            global_ipv6s: vec!["240e:390::2".into()],
            port,
        };
        for _ in 0..300 {
            if cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_updated)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            cli_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_updated),
            "live vela_server_set_direct_endpoints update must push immediately to capable peer"
        );

        unsafe {
            vela_client_disconnect(cli_handle);
            vela_server_stop(srv_handle);
        }
    }

    #[test]
    fn ffi_smooth_stream_to_rtc_rate_handoff_no_20mbps_spike() {
        use vela_protocol::{Orientation, VIDEO_FLAG_KEYFRAME};
        use vela_transport::rtc::RtcRoutingPolicy;

        struct SrvState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
            abr_events: Mutex<Vec<(u32, u8, String)>>,
        }
        struct CliState {
            connected: AtomicBool,
            controls: Mutex<Vec<ControlMessage>>,
        }

        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                VELA_EVENT_ABR_UPDATE if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes)
                        && let (Some(kbps), Some(fps), Some(mode)) = (
                            v["target_bitrate_kbps"].as_u64(),
                            v["target_fps"].as_u64(),
                            v["mode"].as_str(),
                        )
                    {
                        st.abr_events
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((kbps as u32, fps as u8, mode.to_string()));
                    }
                }
                _ => {}
            }
        }

        extern "C" fn cli_cb(ud: *mut c_void, kind: u32, data: *const u8, len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const CliState) };
            match kind {
                VELA_CLIENT_EVENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(bytes) {
                        st.controls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(msg);
                    }
                }
                _ => {}
            }
        }

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
            abr_events: Mutex::new(Vec::new()),
        });
        let cli_state = Box::new(CliState {
            connected: AtomicBool::new(false),
            controls: Mutex::new(Vec::new()),
        });

        let bind = CString::new("127.0.0.1:0").unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());
        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        let cand = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                &*cli_state as *const CliState as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());

        let hello = ControlMessage::Hello {
            protocol_version: 1,
            client_name: "handoff-test".into(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });
        for _ in 0..200 {
            let got = srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|m| matches!(m, ControlMessage::Hello { .. }));
            if srv_state.connected.load(Ordering::SeqCst)
                && cli_state.connected.load(Ordering::SeqCst)
                && got
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let hello_ack = ControlMessage::HelloAck {
            protocol_version: 1,
            host_name: "vela-host".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        };
        let hello_ack_json = serde_json::to_vec(&hello_ack).unwrap();
        assert!(unsafe {
            vela_server_send_control_json(srv_handle, hello_ack_json.as_ptr(), hello_ack_json.len())
        });
        let expected_caps = VelaSession::local_rtc_capabilities();
        for _ in 0..300 {
            if srv_state
                .controls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&expected_caps)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Raise client cap to 50 Mbps / 120 fps (which used to snap GCC to 20 Mbps / 120 fps).
        assert!(unsafe { vela_server_set_target_fps_cap(srv_handle, 120, 50_000) });

        let srv_inner = lookup_server_handle(srv_handle).unwrap();
        let srv_sess = {
            let guard = srv_inner
                .active_session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.as_ref().unwrap().session.clone()
        };

        // Converge unified rate controller to 2_000 kbps / 30 fps (constrained relay).
        srv_sess.seed_abr_rate(2_000, 30);
        srv_state
            .abr_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        // Trigger transition StreamPerFrame -> VelaRtc via first video frame.
        srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        let payload = vec![0x33u8; 4_000];
        assert_eq!(
            unsafe {
                vela_server_send_video_ex(
                    srv_handle,
                    1,
                    1,
                    16_666,
                    1920,
                    1080,
                    2,
                    VIDEO_FLAG_KEYFRAME,
                    payload.as_ptr(),
                    payload.len(),
                )
            },
            VELA_SEND_OK
        );

        for _ in 0..200 {
            if srv_sess.video_transport_mode() == VideoTransportMode::VelaRtc {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(srv_sess.video_transport_mode(), VideoTransportMode::VelaRtc);
        let handoff = srv_sess
            .latest_rtc_abr_action()
            .expect("mode switch must immediately seed latest_rtc_abr_action");
        assert!(
            handoff.target_bitrate_kbps <= 4_000 && handoff.target_fps <= 60,
            "StreamPerFrame(2_000k/30fps) -> VelaRtc handoff MUST NOT snap to 20_000k/120fps: got {handoff:?}"
        );

        unsafe {
            vela_client_disconnect(cli_handle);
            vela_server_stop(srv_handle);
        }
    }

    #[test]
    fn ffi_pairing_token_returns_empty_when_disabled_and_recovers_on_manual_rotate() {
        extern "C" fn noop_cb(_: *mut c_void, _: u32, _: *const u8, _: usize) {}

        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle = unsafe {
            vela_server_start(
                bind.as_ptr(),
                std::ptr::null(),
                Some(noop_cb),
                std::ptr::null_mut(),
            )
        };
        assert!(!handle.is_null());

        let mut buf = [0x41 as c_char; 128];
        let n1 = unsafe { vela_server_pairing_token(handle, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(n1, 32);

        // Force pairing into Disabled via RNG failure on manual rotate.
        let inner = lookup_server_handle(handle).expect("registered server handle");
        inner.server.auth().set_token_generator(Arc::new(|| {
            Err(vela_transport::TransportError::Tls(
                "injected FFI RNG fail".into(),
            ))
        }));
        buf.fill(0x41 as c_char);
        let n_fail =
            unsafe { vela_server_rotate_pairing_token(handle, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(n_fail, 0);
        assert_eq!(buf[0], 0, "failed rotate must NUL-terminate out_buf");

        // Subsequent vela_server_pairing_token MUST return 0 and clear out_buf (no stale token).
        buf.fill(0x42 as c_char);
        let n_empty = unsafe { vela_server_pairing_token(handle, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(n_empty, 0);
        assert_eq!(
            buf[0], 0,
            "disabled pairing token must return empty C string"
        );

        // Restore RNG and manually rotate -> fresh 32-char token returned cleanly.
        inner
            .server
            .auth()
            .set_token_generator(Arc::new(vela_transport::tls::generate_pairing_token));
        let n_ok = unsafe { vela_server_rotate_pairing_token(handle, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(n_ok, 32);
        let n_live = unsafe { vela_server_pairing_token(handle, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(n_live, 32);

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn callback_barrier_lock_free_reentrant_drain_waits_for_sibling_without_self_deadlock() {
        let barrier = Arc::new(CallbackBarrier::new());
        let sibling_entered = Arc::new(AtomicBool::new(false));
        let sibling_done = Arc::new(AtomicBool::new(false));
        let reentrant_drain_done = Arc::new(AtomicBool::new(false));

        let b_sib = barrier.clone();
        let sib_in = sibling_entered.clone();
        let sib_out = sibling_done.clone();
        let sibling = std::thread::spawn(move || {
            let ran = b_sib.run(|| {
                sib_in.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(80));
                sib_out.store(true, Ordering::Release);
            });
            assert!(ran);
        });

        for _ in 0..200 {
            if sibling_entered.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(sibling_entered.load(Ordering::Acquire));

        // Re-entrant drain from inside `barrier.run(...)` on this thread must wait for sibling
        // to exit (active_count drops 2 -> 1), then return immediately without deadlocking on self.
        let ran = barrier.run(|| {
            assert_eq!(barrier.current_thread_depth_for_test(), 1);
            barrier.drain();
            assert!(
                sibling_done.load(Ordering::Acquire),
                "re-entrant drain must wait until sibling thread finishes its callback"
            );
            reentrant_drain_done.store(true, Ordering::Release);
        });
        assert!(ran);
        sibling.join().unwrap();
        assert!(reentrant_drain_done.load(Ordering::Acquire));
        assert!(barrier.is_stopped());
        assert_eq!(barrier.active_count(), 0);
        assert_eq!(barrier.current_thread_depth_for_test(), 0);
        assert!(!barrier.run(|| panic!("must never invoke callback after drain")));
    }

    #[test]
    fn audio_fresh_queue_capacity_8_head_drops_stale_frames_and_rejects_after_close() {
        let (tx, mut rx) = audio_fresh_channel(HOST_AUDIO_QUEUE_CAPACITY);
        assert_eq!(HOST_AUDIO_QUEUE_CAPACITY, 8);
        assert_eq!(HOST_VIDEO_QUEUE_CAPACITY, 8);

        for seq in 1..=20u32 {
            let permit = tx.try_reserve().expect("open audio queue reserves permit");
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            };
            assert!(permit.send((hdr, Bytes::from_static(b"OPUS"))));
        }
        assert_eq!(
            tx.dropped_stale_count(),
            12,
            "20 frames pushed into capacity-8 queue must head-drop 12 oldest stale frames"
        );

        let mut received = Vec::new();
        while let Some((hdr, _)) = rx.try_recv() {
            received.push(hdr.seq);
        }
        assert_eq!(
            received,
            (13..=20).collect::<Vec<u32>>(),
            "only the freshest 8 audio frames must survive in strict FIFO order"
        );

        drop(rx);
        assert!(
            tx.try_reserve().is_err(),
            "try_reserve must fail BEFORE payload copy once audio receiver is closed"
        );
    }

    #[test]
    fn audio_fresh_and_fast_input_receivers_never_lose_sender_drop_wakeup() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            for _ in 0..200 {
                // AudioFreshReceiver: drop last cloned sender concurrently with recv().await
                let (tx1, mut rx) = audio_fresh_channel(HOST_AUDIO_QUEUE_CAPACITY);
                let tx2 = tx1.clone();
                let dropper = tokio::spawn(async move {
                    drop(tx1);
                    tokio::task::yield_now().await;
                    drop(tx2);
                });
                let res = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .expect("AudioFreshReceiver::recv must not hang on concurrent last sender drop");
                assert!(res.is_none());
                dropper.await.unwrap();

                // FastInputReceiver: drop sender concurrently with recv().await
                let (ftx, mut frx) = fast_input_channel(64);
                let fdropper = tokio::spawn(async move {
                    drop(ftx);
                });
                let fres = tokio::time::timeout(Duration::from_secs(2), frx.recv())
                    .await
                    .expect("FastInputReceiver::recv must not hang on concurrent sender drop");
                assert!(fres.is_none());
                fdropper.await.unwrap();
            }
        });
    }

    #[test]
    fn fast_input_o1_last_pointer_delta_idx_tracks_modes_and_pop_invalidation() {
        // Capacity 36 -> coalescable_limit = 36 - 32 = 4 slots before reliable reserve.
        let (tx, mut rx) = fast_input_channel(36);
        let mk_pd = |dx: f32, dy: f32, raw: bool| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: if raw {
                POINTER_DELTA_FLAG_RAW_RELATIVE
            } else {
                0
            },
            aux: 0,
            f0: dx,
            f1: dy,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let scroll = FastInputPacket {
            op: FastInputOp::Scroll as u8,
            flags: 0,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: -1.0,
            f4: 0.0,
        };

        // Fill all 4 coalescable slots: [desktop_pd(1), scroll, raw_pd(2), scroll]
        assert!(tx.enqueue(mk_pd(1.0, 2.0, false)));
        assert!(tx.enqueue(scroll));
        assert!(tx.enqueue(mk_pd(10.0, 20.0, true)));
        assert!(tx.enqueue(scroll));

        // Now queue.len() == coalescable_limit (4):
        // Desktop PD must O(1)-coalesce into slot 0; Raw PD must O(1)-coalesce into slot 2!
        assert!(tx.enqueue(mk_pd(3.0, 4.0, false)));
        assert!(tx.enqueue(mk_pd(5.0, 6.0, true)));

        // Pop slot 0 (desktop PD) -> desktop PD index invalidated!
        let p0 = rx.try_recv().unwrap();
        assert_eq!(p0.op, FastInputOp::PointerDelta as u8);
        assert_eq!(p0.flags & POINTER_DELTA_FLAG_RAW_RELATIVE, 0);
        assert!((p0.f0 - 4.0).abs() < 1e-5 && (p0.f1 - 6.0).abs() < 1e-5);

        // Refill slot 4 with scroll so queue is back at limit 4 with NO desktop PD inside.
        assert!(tx.enqueue(scroll));
        // Incoming desktop PD has no queued desktop PD -> lands in overflow_pointer_delta!
        assert!(tx.enqueue(mk_pd(7.0, 8.0, false)));
        // Follow-up desktop PD coalesces into overflow_pointer_delta!
        assert!(tx.enqueue(mk_pd(2.0, 1.0, false)));

        let mut remaining = Vec::new();
        while let Some(p) = rx.try_recv() {
            remaining.push(p);
        }
        // Raw PD (slot 2 originally) accumulated 10+5=15, 20+6=26; overflow desktop PD accumulated 7+2=9, 8+1=9.
        let raw_pds: Vec<_> = remaining
            .iter()
            .filter(|p| {
                p.op == FastInputOp::PointerDelta as u8
                    && (p.flags & POINTER_DELTA_FLAG_RAW_RELATIVE) != 0
            })
            .collect();
        let desk_pds: Vec<_> = remaining
            .iter()
            .filter(|p| {
                p.op == FastInputOp::PointerDelta as u8
                    && (p.flags & POINTER_DELTA_FLAG_RAW_RELATIVE) == 0
            })
            .collect();
        assert_eq!(raw_pds.len(), 1);
        assert!((raw_pds[0].f0 - 15.0).abs() < 1e-5 && (raw_pds[0].f1 - 26.0).abs() < 1e-5);
        assert_eq!(desk_pds.len(), 1);
        assert!((desk_pds[0].f0 - 9.0).abs() < 1e-5 && (desk_pds[0].f1 - 9.0).abs() < 1e-5);
    }

    #[test]
    fn fast_input_send_or_enqueue_preserves_direct_fallback_and_fifo_without_double_stamp() {
        let (tx, mut rx) = fast_input_channel(FAST_INPUT_RELIABLE_RESERVE + 8);
        let mk_pd = |dx: f32, dy: f32, aux: u16| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux,
            f0: dx,
            f1: dy,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let scroll = FastInputPacket {
            op: FastInputOp::Scroll as u8,
            flags: 1,
            aux: 7,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: -2.0,
            f4: 0.0,
        };

        // 1. Empty queue + direct Ok(true): sent immediately with cumulative stamp and ZERO queue enqueue.
        let mut direct_seen = Vec::new();
        assert!(tx.send_or_enqueue(mk_pd(3.0, -2.0, 10), |p| -> Result<bool, ()> {
            direct_seen.push(p);
            Ok(true)
        }));
        assert_eq!(direct_seen.len(), 1);
        assert_eq!(direct_seen[0].aux, 10);
        assert_ne!(direct_seen[0].flags & POINTER_DELTA_FLAG_CUMULATIVE, 0);
        assert!((direct_seen[0].f2 - 3.0).abs() < 1e-5);
        assert!((direct_seen[0].f3 - (-2.0)).abs() < 1e-5);
        assert!(rx.try_recv().is_none(), "direct send must skip fallback queue");

        // 2. Empty queue + direct Ok(false) (datagram full / reliable edge): falls back to queue
        //    WITHOUT double-stamping cumulative (f2, f3) or aux!
        assert!(tx.send_or_enqueue(mk_pd(4.0, 5.0, 11), |_| -> Result<bool, ()> {
            Ok(false)
        }));

        // 3. Non-empty queue: MUST NOT call try_direct (strict FIFO!) and stamps cleanly in order.
        let mut direct_called_while_queued = false;
        assert!(tx.send_or_enqueue(scroll, |_| -> Result<bool, ()> {
            direct_called_while_queued = true;
            Ok(true)
        }));
        assert!(
            !direct_called_while_queued,
            "non-empty fallback queue must bypass try_direct to preserve FIFO order"
        );
        assert!(tx.send_or_enqueue(mk_pd(1.0, 1.0, 12), |_| -> Result<bool, ()> {
            direct_called_while_queued = true;
            Ok(true)
        }));
        assert!(!direct_called_while_queued);

        let q0 = rx.try_recv().unwrap();
        assert_eq!(q0.op, FastInputOp::PointerDelta as u8);
        assert_eq!(q0.aux, 11);
        assert!((q0.f0 - 4.0).abs() < 1e-5 && (q0.f1 - 5.0).abs() < 1e-5);
        assert!((q0.f2 - 7.0).abs() < 1e-5 && (q0.f3 - 3.0).abs() < 1e-5);

        let q1 = rx.try_recv().unwrap();
        assert_eq!(q1.op, FastInputOp::Scroll as u8);
        assert_eq!(q1.aux, 7);

        let q2 = rx.try_recv().unwrap();
        assert_eq!(q2.op, FastInputOp::PointerDelta as u8);
        assert_eq!(q2.aux, 12);
        assert!((q2.f2 - 8.0).abs() < 1e-5 && (q2.f3 - 4.0).abs() < 1e-5);
        assert!(rx.try_recv().is_none());

        // 4. Transport error from direct send returns false cleanly without queueing.
        assert!(!tx.send_or_enqueue(mk_pd(2.0, 0.0, 13), |_| -> Result<bool, ()> {
            Err(())
        }));
        assert!(rx.try_recv().is_none());
    }

    #[test]
    fn ffi_server_cached_permission_tier_updates_live_and_client_rtt_ms_works() {
        use std::ffi::CString;

        assert_eq!(
            unsafe { vela_client_rtt_ms(std::ptr::null()) },
            0,
            "null client handle must return 0 RTT"
        );

        struct SrvState {
            connected: AtomicBool,
            fast_inputs: AtomicUsize,
        }
        extern "C" fn srv_cb(ud: *mut c_void, kind: u32, _data: *const u8, _len: usize) {
            if ud.is_null() {
                return;
            }
            let st = unsafe { &*(ud as *const SrvState) };
            match kind {
                VELA_EVENT_CLIENT_CONNECTED => st.connected.store(true, Ordering::SeqCst),
                VELA_EVENT_FAST_INPUT => {
                    st.fast_inputs.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
        extern "C" fn cli_cb(_ud: *mut c_void, _kind: u32, _data: *const u8, _len: usize) {}

        let tmp = std::env::temp_dir().join(format!(
            "vela_ffi_perm_cache_{}_{}",
            std::process::id(),
            NEXT_SERVER_HANDLE_ID.load(Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let data_dir_c = CString::new(tmp.to_string_lossy().as_ref()).unwrap();
        let bind_c = CString::new("127.0.0.1:0").unwrap();

        let srv_state = Box::new(SrvState {
            connected: AtomicBool::new(false),
            fast_inputs: AtomicUsize::new(0),
        });
        let srv_handle = unsafe {
            vela_server_start(
                bind_c.as_ptr(),
                data_dir_c.as_ptr(),
                Some(srv_cb),
                &*srv_state as *const SrvState as *mut c_void,
            )
        };
        assert!(!srv_handle.is_null());

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0u8; 128];
        let fp_len = unsafe {
            vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr().cast(), fp_buf.len())
        };
        let fp = std::str::from_utf8(&fp_buf[..fp_len]).unwrap().to_string();
        let mut tok_buf = [0u8; 128];
        let tok_len = unsafe {
            vela_server_pairing_token(srv_handle, tok_buf.as_mut_ptr().cast(), tok_buf.len())
        };
        let token = std::str::from_utf8(&tok_buf[..tok_len]).unwrap().to_string();

        let ep = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                ep.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                std::ptr::null_mut(),
            )
        };
        assert!(!cli_handle.is_null());

        // Authenticate via Hello carrying pairing_token + client_id so peer_auth_id() is enrolled.
        let hello = ControlMessage::Hello {
            protocol_version: vela_protocol::PROTOCOL_VERSION,
            client_name: "PermTest".into(),
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: vela_protocol::Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(token),
            client_id: Some("perm-cache-test".into()),
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !srv_state.connected.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(srv_state.connected.load(Ordering::SeqCst));

        // Verify live peer_id & cached initial FullControl permission tier.
        let mut peer_buf = [0u8; 128];
        let peer_len = unsafe {
            vela_server_active_client_peer_id(
                srv_handle,
                peer_buf.as_mut_ptr().cast(),
                peer_buf.len(),
            )
        };
        assert!(peer_len > 0);
        let peer_id = std::str::from_utf8(&peer_buf[..peer_len]).unwrap().to_string();
        assert_eq!(
            unsafe { vela_server_active_client_permission_tier(srv_handle) },
            ClientPermissionTier::FullControl.as_u8()
        );

        // Live RTT getter on loopback QUIC must succeed and report a sane sub-second RTT.
        let rtt_ms = unsafe { vela_client_rtt_ms(cli_handle) };
        assert!(rtt_ms < 1_000, "loopback QUIC RTT must be < 1000ms, got {rtt_ms}");

        // Live FastInput flows under FullControl (exercising direct 0x15 send_or_enqueue!).
        assert!(unsafe {
            vela_client_send_fast_input_ex(
                cli_handle,
                FastInputOp::PointerDelta as u8,
                0,
                1,
                5.0,
                -3.0,
                0.0,
                0.0,
                0.0,
            )
        });
        let fast_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while srv_state.fast_inputs.load(Ordering::SeqCst) == 0
            && std::time::Instant::now() < fast_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(srv_state.fast_inputs.load(Ordering::SeqCst) >= 1);

        // Downgrade active peer live to ObserveOnly -> cached AtomicU8 updates immediately & drops FastInput!
        let peer_c = CString::new(peer_id).unwrap();
        assert!(unsafe {
            vela_server_set_peer_permission_tier(
                srv_handle,
                peer_c.as_ptr(),
                ClientPermissionTier::ObserveOnly.as_u8(),
            )
        });
        assert_eq!(
            unsafe { vela_server_active_client_permission_tier(srv_handle) },
            ClientPermissionTier::ObserveOnly.as_u8()
        );
        let count_before_observe = srv_state.fast_inputs.load(Ordering::SeqCst);
        for seq in 2..=6 {
            assert!(unsafe {
                vela_client_send_fast_input_ex(
                    cli_handle,
                    FastInputOp::PointerDelta as u8,
                    0,
                    seq,
                    2.0,
                    1.0,
                    0.0,
                    0.0,
                    0.0,
                )
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            srv_state.fast_inputs.load(Ordering::SeqCst),
            count_before_observe,
            "ObserveOnly cached AtomicU8 tier must drop all FastInput packets"
        );

        unsafe {
            vela_client_disconnect(cli_handle);
            vela_server_stop(srv_handle);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
