//! C-ABI (macOS Swift Host) and Android JNI bridge over `vela-transport`.
//!
//! Safety guarantees (v0.5):
//! - Opaque handles are non-zero sequential IDs backed by thread-safe `LazyLock<RwLock<HashMap>>`
//!   handle tables (`Arc`-cloned under brief read locks) — zero raw-pointer UAF or double-free.
//! - Every `extern "C"` boundary is wrapped in `std::panic::catch_unwind` and every `Mutex`/`RwLock`
//!   uses poison-safe recovery (`.unwrap_or_else(|e| e.into_inner())`).
//! - Per-session bounded ordered FIFO `mpsc` pumps (`control_tx`, `audio_tx`, `video_tx`,
//!   `still_tx`, `cursor_tx`) replace per-message `rt.spawn` calls.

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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
use vela_rfb::RfbConnectOptions;
use vela_transport::rtc::VideoTransportMode;
use vela_transport::{
    ABR_DEFAULT_MAX_FPS, ABR_DEFAULT_MAX_KBPS, AbrAction, ClientPermissionTier,
    MAX_AUDIO_FRAME_BYTES, MAX_BINARY_ASSET_BYTES, MAX_CURSOR_IMAGE_BYTES, MAX_INCOMING_FILE_BYTES,
    ReceivedMedia, TransportStatsSample, UsbTransportPriority, VelaServer, VelaSession,
    connect_race_with_p2p_and_usb,
};
use zeroize::Zeroizing;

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

/// Maximum absolute cumulative pointer delta before emitting a reliable non-cumulative `0x05`
/// reset frame (`f2=0, f3=0`, `POINTER_DELTA_FLAG_CUMULATIVE` cleared) and zeroing the sender
/// accumulator. Keeps `f32` cumulative coordinates in high-precision range (`<= 32_768.0`).
const POINTER_DELTA_CUM_RESET_LIMIT: f64 = 32_768.0;

struct FastInputQueueInner {
    queue: VecDeque<FastInputPacket>,
    overflow_pointer_delta: Option<FastInputPacket>,
    capacity: usize,
    sender_closed: bool,
    receiver_closed: bool,
    pointer_delta_cum_x: f64,
    pointer_delta_cum_y: f64,
    pointer_delta_seq: u16,
}

struct FastInputQueueShared {
    inner: Mutex<FastInputQueueInner>,
    notify: Notify,
}

/// Client-side fast-input sender with:
/// - Automatic monotonic cumulative `(cum_dx, cum_dy)` + `POINTER_DELTA_FLAG_CUMULATIVE` stamping
///   on every `FastInputOp::PointerDelta` (preserving caller's `POINTER_DELTA_FLAG_RAW_RELATIVE`
///   and strictly advancing `aux` / `input_echo_seq`).
/// - Lossless `PointerDelta` coalescing when the queue reaches the reliable-edge reserve boundary,
///   returning `true` so callers never drop displacement or fall back to Stream 0 JSON!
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
        if caller_aux != 0 {
            inner.pointer_delta_seq = caller_aux;
            caller_aux
        } else {
            let mut next = inner.pointer_delta_seq.wrapping_add(1);
            if next == 0 {
                next = 1;
            }
            inner.pointer_delta_seq = next;
            next
        }
    }

    fn coalesce_pointer_delta(dst: &mut FastInputPacket, incoming: &FastInputPacket) {
        dst.f0 += incoming.f0;
        dst.f1 += incoming.f1;
        dst.f2 = incoming.f2;
        dst.f3 = incoming.f3;
        dst.aux = incoming.aux;
        dst.flags = incoming.flags;
    }

    pub(crate) fn enqueue(&self, mut pkt: FastInputPacket) -> bool {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.receiver_closed {
            return false;
        }
        let coalescable_limit = inner.capacity.saturating_sub(FAST_INPUT_RELIABLE_RESERVE);

        // Flush any previously overflow-coalesced PointerDelta into FIFO order as soon as space opens.
        if inner.queue.len() < coalescable_limit
            && let Some(pending) = inner.overflow_pointer_delta.take()
        {
            inner.queue.push_back(pending);
        }

        if pkt.op == FastInputOp::PointerDelta as u8 {
            let dx = if pkt.f0.is_finite() { pkt.f0 } else { 0.0 };
            let dy = if pkt.f1.is_finite() { pkt.f1 } else { 0.0 };
            let next_cum_x = inner.pointer_delta_cum_x + f64::from(dx);
            let next_cum_y = inner.pointer_delta_cum_y + f64::from(dy);
            let reset_cum = next_cum_x.abs() > POINTER_DELTA_CUM_RESET_LIMIT
                || next_cum_y.abs() > POINTER_DELTA_CUM_RESET_LIMIT;
            let seq = Self::next_pointer_delta_seq(&mut inner, pkt.aux);
            pkt.aux = seq;
            pkt.f0 = dx;
            pkt.f1 = dy;
            if reset_cum {
                inner.pointer_delta_cum_x = 0.0;
                inner.pointer_delta_cum_y = 0.0;
                pkt.flags &= !POINTER_DELTA_FLAG_CUMULATIVE;
                pkt.f2 = 0.0;
                pkt.f3 = 0.0;
            } else {
                inner.pointer_delta_cum_x = next_cum_x;
                inner.pointer_delta_cum_y = next_cum_y;
                pkt.flags |= POINTER_DELTA_FLAG_CUMULATIVE;
                pkt.f2 = next_cum_x as f32;
                pkt.f3 = next_cum_y as f32;
            }

            // If an overflow PointerDelta is still pending, coalesce directly into it so
            // PointerDelta sequence numbers stay strictly monotonic.
            if let Some(ref mut pending) = inner.overflow_pointer_delta {
                if (pending.flags & POINTER_DELTA_FLAG_CUMULATIVE) == 0 && !reset_cum {
                    // Keep an already-pending non-cumulative reset boundary intact so the host
                    // tracker always resets reliably on `0x05` without stale cumulative totals.
                    pending.f0 += dx;
                    pending.f1 += dy;
                    pending.f2 = 0.0;
                    pending.f3 = 0.0;
                    pending.aux = pkt.aux;
                    pending.flags = pkt.flags & !POINTER_DELTA_FLAG_CUMULATIVE;
                    inner.pointer_delta_cum_x = 0.0;
                    inner.pointer_delta_cum_y = 0.0;
                } else {
                    Self::coalesce_pointer_delta(pending, &pkt);
                }
                drop(inner);
                self.shared.notify.notify_one();
                return true;
            }

            if inner.queue.len() < coalescable_limit {
                inner.queue.push_back(pkt);
            } else if let Some(last_pd) = inner.queue.back_mut().filter(|q| {
                q.op == FastInputOp::PointerDelta as u8
                    && (q.flags & POINTER_DELTA_FLAG_RAW_RELATIVE)
                        == (pkt.flags & POINTER_DELTA_FLAG_RAW_RELATIVE)
                    && (reset_cum || (q.flags & POINTER_DELTA_FLAG_CUMULATIVE) != 0)
            }) {
                Self::coalesce_pointer_delta(last_pd, &pkt);
            } else {
                inner.overflow_pointer_delta = Some(pkt);
            }
            drop(inner);
            self.shared.notify.notify_one();
            return true;
        }

        if pkt.op == FastInputOp::GamepadState as u8 && is_coalescable_fast_input(&pkt) {
            let slot = pkt.flags & vela_protocol::GAMEPAD_FLAG_SLOT_MASK;
            // Eagerly coalesce consecutive steady-analog updates for the same slot & button mask
            // in-place so high-rate (120-240Hz) stick/trigger drags always send the freshest angle
            // with zero FIFO backlog, while never crossing a reliable edge or button change.
            for queued in inner.queue.iter_mut().rev() {
                if queued.op == FastInputOp::GamepadState as u8
                    && (queued.flags & vela_protocol::GAMEPAD_FLAG_SLOT_MASK) == slot
                {
                    if is_coalescable_fast_input(queued) && queued.aux == pkt.aux {
                        *queued = pkt;
                        drop(inner);
                        self.shared.notify.notify_one();
                        return true;
                    }
                    break;
                }
            }
        }

        if is_coalescable_fast_input(&pkt) && inner.queue.len() >= coalescable_limit {
            return false;
        }
        if inner.queue.len() >= inner.capacity {
            return false;
        }
        inner.queue.push_back(pkt);
        drop(inner);
        self.shared.notify.notify_one();
        true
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
        if let Some(pkt) = inner.queue.pop_front() {
            let coalescable_limit = inner.capacity.saturating_sub(FAST_INPUT_RELIABLE_RESERVE);
            if inner.queue.len() < coalescable_limit
                && let Some(pending) = inner.overflow_pointer_delta.take()
            {
                inner.queue.push_back(pending);
            }
            return Some(pkt);
        }
        inner.overflow_pointer_delta.take()
    }

    pub(crate) async fn recv(&mut self) -> Option<FastInputPacket> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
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
pub const VELA_CLIENT_EVENT_FILE_RECEIVED: u32 = 9;

pub const VELA_RFB_EVENT_CONNECTED: u32 = 1;
pub const VELA_RFB_EVENT_FRAME_RGBA: u32 = 2;
pub const VELA_RFB_EVENT_DISCONNECTED: u32 = 3;
pub const VELA_RFB_EVENT_ERROR: u32 = 4;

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

pub type VelaRfbEventCallbackFn = extern "C" fn(
    user_ctx: *mut c_void,
    event_kind: u32,
    width: u16,
    height: u16,
    data: *const u8,
    data_len: usize,
);
pub type VelaRfbEventCallback = Option<VelaRfbEventCallbackFn>;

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
    static CALLBACK_BARRIER_DEPTHS: std::cell::RefCell<Vec<(usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Unified, deadlock-free callback drain barrier shared by C-ABI (`lib.rs`) and Android JNI
/// (`android_jni.rs`).
///
/// Guarantees:
/// - Once `mark_stopped()` returns, no new callback invocation can begin.
/// - `drain()` blocks deterministically until every sibling thread currently executing a callback
///   on this barrier has exited, even when called from a Tokio worker thread or re-entrantly from
///   inside a callback on this barrier (tracked via thread-local depth keyed by barrier address).
/// - Panics unwinding out of a callback still release the active count and wake `drain()`.
pub(crate) struct CallbackBarrier {
    stopped: AtomicBool,
    active: Mutex<usize>,
    cvar: Condvar,
}

impl CallbackBarrier {
    pub(crate) fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            active: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    #[inline]
    fn key(&self) -> usize {
        (self as *const Self) as usize
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Marks the barrier stopped so no future `run()` invocation can start.
    /// Synchronizes through `self.active` so every concurrent `run()` strictly orders either
    /// before (counted in `active` and awaited by `drain()`) or after (rejected immediately).
    pub(crate) fn mark_stopped(&self) {
        let _guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        self.stopped.store(true, Ordering::Release);
    }

    fn inc_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_DEPTHS.try_with(|cell| {
            let mut depths = cell.borrow_mut();
            if let Some((_, count)) = depths.iter_mut().find(|(k, _)| *k == key) {
                *count += 1;
            } else {
                depths.push((key, 1));
            }
        });
    }

    fn dec_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_DEPTHS.try_with(|cell| {
            let mut depths = cell.borrow_mut();
            if let Some(pos) = depths.iter().position(|(k, _)| *k == key) {
                if depths[pos].1 > 1 {
                    depths[pos].1 -= 1;
                } else {
                    depths.swap_remove(pos);
                }
            }
        });
    }

    fn current_thread_depth(key: usize) -> usize {
        CALLBACK_BARRIER_DEPTHS
            .try_with(|cell| {
                cell.borrow()
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map_or(0, |(_, count)| *count)
            })
            .unwrap_or(0)
    }

    /// Executes `f` while counted in `active`, or returns `false` without invoking `f` once stopped.
    pub(crate) fn run<F: FnOnce()>(&self, f: F) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        let key = self.key();
        {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if self.stopped.load(Ordering::Acquire) {
                return false;
            }
            *active += 1;
        }
        Self::inc_thread_depth(key);
        let _guard = CallbackBarrierGuard { barrier: self, key };
        f();
        true
    }

    /// Marks the barrier stopped (if not already) and waits until all sibling threads have exited
    /// their callbacks (`active <= current_thread_depth`), draining all sibling callback threads
    /// deterministically without self-deadlock even on re-entrant teardown.
    pub(crate) fn drain(&self) {
        let key = self.key();
        let self_depth = Self::current_thread_depth(key);
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        self.stopped.store(true, Ordering::Release);
        while *active > self_depth {
            active = self.cvar.wait(active).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        *self.active.lock().unwrap_or_else(|e| e.into_inner())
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
    fn drop(&mut self) {
        CallbackBarrier::dec_thread_depth(self.key);
        let mut active = self
            .barrier
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        self.barrier.cvar.notify_all();
    }
}

#[derive(Clone)]
struct CallbackCtx {
    cb: VelaHostEventCallbackFn,
    userdata: usize, // store raw pointer as usize for Send+Sync across tokio tasks
    barrier: Arc<CallbackBarrier>,
}

impl CallbackCtx {
    fn emit(&self, kind: u32, bytes: &[u8]) -> bool {
        self.barrier.run(|| {
            (self.cb)(
                self.userdata as *mut c_void,
                kind,
                bytes.as_ptr(),
                bytes.len(),
            );
        })
    }
}

type AuthorizedUpload = (u64, Option<vela_transport::tls::FileUploadPermit>);

fn clear_failed_upload<T>(msg: &ControlMessage, pending: &Mutex<HashMap<u64, T>>) {
    if let ControlMessage::FileProgress {
        transfer_id, error, ..
    } = msg
        && !error.is_empty()
    {
        pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(transfer_id);
    }
}

/// Depth-3 drop-oldest outbound host audio queue replacing the legacy `mpsc(256)` FIFO so
/// transient network stalls never accumulate 5+ seconds of stale audio backlog.
pub(crate) const HOST_AUDIO_QUEUE_DEPTH: usize = 3;

#[derive(Debug)]
struct HostAudioQueueInner {
    queue: VecDeque<(AudioFrameHeader, Bytes, bool)>,
    capacity: usize,
    sender_closed: bool,
    receiver_closed: bool,
    dropped_oldest: u64,
}

struct HostAudioQueueShared {
    inner: Mutex<HostAudioQueueInner>,
    notify: Notify,
}

#[derive(Clone)]
pub(crate) struct HostAudioSender {
    shared: Arc<HostAudioQueueShared>,
}

pub(crate) struct HostAudioReceiver {
    shared: Arc<HostAudioQueueShared>,
}

pub(crate) fn host_audio_channel(capacity: usize) -> (HostAudioSender, HostAudioReceiver) {
    let cap = capacity.max(1);
    let shared = Arc::new(HostAudioQueueShared {
        inner: Mutex::new(HostAudioQueueInner {
            queue: VecDeque::with_capacity(cap),
            capacity: cap,
            sender_closed: false,
            receiver_closed: false,
            dropped_oldest: 0,
        }),
        notify: Notify::new(),
    });
    (
        HostAudioSender {
            shared: shared.clone(),
        },
        HostAudioReceiver { shared },
    )
}

impl HostAudioSender {
    pub(crate) fn push_latest(
        &self,
        header: AudioFrameHeader,
        payload: Bytes,
        frame_10ms: bool,
    ) -> bool {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.receiver_closed {
            return false;
        }
        while inner.queue.len() >= inner.capacity {
            inner.queue.pop_front();
            inner.dropped_oldest = inner.dropped_oldest.saturating_add(1);
        }
        inner.queue.push_back((header, payload, frame_10ms));
        drop(inner);
        self.shared.notify.notify_one();
        true
    }

    pub(crate) fn close_sender(&self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sender_closed = true;
        drop(inner);
        self.shared.notify.notify_waiters();
    }

    #[cfg(test)]
    pub(crate) fn dropped_oldest(&self) -> u64 {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_oldest
    }
}

impl HostAudioReceiver {
    pub(crate) async fn recv(&mut self) -> Option<(AudioFrameHeader, Bytes, bool)> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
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
}

impl Drop for HostAudioReceiver {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.receiver_closed = true;
        inner.queue.clear();
    }
}

/// Pure-Rust host Opus encoder (`rusty-opus`, `RestrictedLowDelay`, `128 kbps`) buffering
/// arbitrary-length interleaved float32 capture callbacks (e.g., macOS `ScreenCaptureKit`) into
/// exact 10ms frames (for `ext_v3` `0x19` redundant datagram peers) or 20ms frames (for legacy
/// `0x03` stream peers).
const HOST_OPUS_BITRATE_BPS: i32 = 128_000;

struct HostOpusPcmEncoder {
    encoder: Option<rusty_opus::OpusEncoder>,
    sample_rate: u32,
    channels: u8,
    pcm_fifo: VecDeque<f32>,
    frame_scratch: Vec<f32>,
    out_scratch: Vec<u8>,
    next_seq: u32,
}

impl Default for HostOpusPcmEncoder {
    fn default() -> Self {
        Self {
            encoder: None,
            sample_rate: 0,
            channels: 0,
            pcm_fifo: VecDeque::with_capacity(4_096),
            frame_scratch: Vec::with_capacity(2_048),
            out_scratch: vec![0u8; 1_024],
            next_seq: 1,
        }
    }
}

impl HostOpusPcmEncoder {
    fn ensure_encoder(&mut self, sample_rate: u32, channels: u8) -> bool {
        if !matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
            || !(1..=2).contains(&channels)
        {
            return false;
        }
        if self.encoder.is_some() && self.sample_rate == sample_rate && self.channels == channels {
            return true;
        }
        let Ok(mut enc) = rusty_opus::OpusEncoder::new(
            sample_rate as i32,
            usize::from(channels),
            rusty_opus::Application::RestrictedLowDelay,
        ) else {
            return false;
        };
        enc.bitrate_bps = HOST_OPUS_BITRATE_BPS;
        enc.complexity = 5;
        enc.use_cbr = false;
        enc.use_dtx = true;
        enc.lsb_depth = 16;
        enc.max_bandwidth = rusty_opus::Bandwidth::Fullband;
        self.encoder = Some(enc);
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.pcm_fifo.clear();
        true
    }

    fn submit_pcm_f32(
        &mut self,
        pts_us: u64,
        sample_rate: u32,
        channels: u8,
        pcm_f32: &[f32],
        frame_10ms: bool,
        audio_tx: &HostAudioSender,
    ) -> bool {
        if pcm_f32.is_empty() || !self.ensure_encoder(sample_rate, channels) {
            return false;
        }
        let ch = usize::from(channels);
        let frame_samples_per_ch = if frame_10ms {
            (sample_rate as usize) / 100
        } else {
            (sample_rate as usize) / 50
        };
        let packet_samples = frame_samples_per_ch * ch;
        if packet_samples == 0 {
            return false;
        }
        let frame_duration_us = if frame_10ms { 10_000u64 } else { 20_000u64 };

        // Cap buffered backlog strictly to 3 packets so capture stalls never build unbounded FIFO lag.
        let prior_frames = self.pcm_fifo.len() / ch;
        let max_fifo_samples = packet_samples * HOST_AUDIO_QUEUE_DEPTH;
        for &s in pcm_f32 {
            let clean = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            self.pcm_fifo.push_back(clean);
        }
        let mut dropped_samples = 0usize;
        while self.pcm_fifo.len() > max_fifo_samples {
            let drop_n = (self.pcm_fifo.len() - max_fifo_samples) / ch * ch;
            let drop_n = drop_n.max(ch);
            for _ in 0..drop_n {
                self.pcm_fifo.pop_front();
            }
            dropped_samples = dropped_samples.saturating_add(drop_n);
        }
        let dropped_frames = dropped_samples / ch;
        let base_pts_us = if prior_frames >= dropped_frames {
            let offset_us = ((prior_frames - dropped_frames) as u64).saturating_mul(1_000_000)
                / u64::from(sample_rate);
            pts_us.saturating_sub(offset_us)
        } else {
            let offset_us = ((dropped_frames - prior_frames) as u64).saturating_mul(1_000_000)
                / u64::from(sample_rate);
            pts_us.saturating_add(offset_us)
        };
        // Bound 10ms Opus packets strictly <= 530 B so `20 + curr + prev <= 1080 B` always keeps
        // 1-packet redundancy intact in `0x19` datagrams; give 20ms `0x03` frames full 1024 B VBR headroom.
        let out_cap = if frame_10ms {
            vela_protocol::AudioFrameDatagram::MAX_COMBINED_PAYLOAD_BYTES / 2
        } else {
            self.out_scratch.len()
        };

        let Some(enc) = self.encoder.as_mut() else {
            return false;
        };
        let mut emitted_idx: u64 = 0;
        let mut ok = true;
        while self.pcm_fifo.len() >= packet_samples {
            self.frame_scratch.clear();
            self.frame_scratch.reserve(packet_samples);
            for _ in 0..packet_samples {
                if let Some(s) = self.pcm_fifo.pop_front() {
                    self.frame_scratch.push(s);
                }
            }
            match enc.encode(
                &self.frame_scratch,
                frame_samples_per_ch,
                &mut self.out_scratch[..out_cap],
            ) {
                Ok(n) if n > 0 => {
                    let seq = self.next_seq;
                    self.next_seq = self.next_seq.wrapping_add(1).max(1);
                    let hdr = AudioFrameHeader {
                        seq,
                        pts_us: base_pts_us
                            .saturating_add(emitted_idx.saturating_mul(frame_duration_us)),
                        sample_rate,
                        channels,
                        codec: AudioCodec::Opus,
                    };
                    if !audio_tx.push_latest(
                        hdr,
                        Bytes::copy_from_slice(&self.out_scratch[..n]),
                        frame_10ms,
                    ) {
                        ok = false;
                        break;
                    }
                    emitted_idx += 1;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        ok
    }
}

#[derive(Clone)]
struct ActiveSessionSlot {
    session: Arc<VelaSession>,
    control_tx: mpsc::Sender<ControlMessage>,
    audio_tx: HostAudioSender,
    opus_encoder: Arc<Mutex<HostOpusPcmEncoder>>,
    video_tx: mpsc::Sender<(VideoFrameHeader, Bytes)>,
    still_tx: mpsc::Sender<(StillFrameHeader, Bytes)>,
    cursor_tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>,
    asset_tx: mpsc::Sender<(AssetFrameHeader, Bytes)>,
    authorized_file_transfers: Arc<Mutex<HashMap<u64, AuthorizedUpload>>>,
    direct_endpoints_pushed: Arc<AtomicBool>,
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

pub(crate) fn parse_control_json(raw: &[u8]) -> Option<ControlMessage> {
    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(raw) {
        return Some(msg);
    }
    let val: serde_json::Value = serde_json::from_slice(raw).ok()?;
    if val.get("type").and_then(|v| v.as_str()) == Some("host_direct_endpoints") {
        return parse_direct_endpoints_json(raw, 0);
    }
    None
}

/// Produces a diagnostic summary for rejected control JSON without ever logging `secret`
/// (e.g., `UnlockSessionRequest`) or `pairing_token` values.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn summarize_invalid_control_json_for_log(raw: &[u8]) -> String {
    let raw_lower = String::from_utf8_lossy(raw).to_ascii_lowercase();
    let sensitive = raw_lower.contains("unlocksessionrequest")
        || raw_lower.contains("\"secret\"")
        || raw_lower.contains("pairing_token");

    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(raw) {
        if let Some(obj) = val.as_object() {
            let keys: Vec<&str> = obj.keys().map(String::as_str).take(4).collect();
            if sensitive || keys.contains(&"UnlockSessionRequest") {
                return format!("keys={keys:?} len={} (payload redacted)", raw.len());
            }
            let err = serde_json::from_slice::<ControlMessage>(raw)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown schema error".into());
            return format!("keys={keys:?} len={} err={err}", raw.len());
        }
        return format!("non-object json len={}", raw.len());
    }

    if sensitive {
        return format!("malformed json len={} (payload redacted)", raw.len());
    }
    let err = serde_json::from_slice::<ControlMessage>(raw)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_else(|| "invalid json".into());
    format!("malformed json len={} err={err}", raw.len())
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

async fn wait_for_download_dir(
    notify: &Notify,
    mut current: impl FnMut() -> Option<PathBuf>,
) -> PathBuf {
    loop {
        // notify_waiters() retains no permit for a future created after publication.
        let changed = notify.notified();
        if let Some(dir) = current() {
            return dir;
        }
        changed.await;
    }
}

async fn receive_files(
    session: Arc<VelaSession>,
    directory: Arc<Mutex<Option<PathBuf>>>,
    changed: Arc<Notify>,
    callback: CallbackCtx,
    event_kind: u32,
) {
    while !session.is_closed() {
        let dir = wait_for_download_dir(&changed, || {
            directory.lock().unwrap_or_else(|e| e.into_inner()).clone()
        })
        .await;
        let Ok((transfer_id, path, size_bytes, sha256_hex)) =
            session.accept_file_stream(&dir).await
        else {
            continue;
        };
        let payload = serde_json::json!({
            "transfer_id": transfer_id,
            "path": path.to_string_lossy(),
            "size_bytes": size_bytes,
            "sha256_hex": sha256_hex,
        });
        // A disconnect may have closed the callback barrier during the final ACK.
        // Until the native app receives the path, cleanup still belongs to us.
        if !serde_json::to_vec(&payload).is_ok_and(|json| callback.emit(event_kind, &json)) {
            let _ = std::fs::remove_file(path);
        }
    }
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
                    let (audio_tx, mut audio_rx) = host_audio_channel(HOST_AUDIO_QUEUE_DEPTH);
                    let opus_encoder = Arc::new(Mutex::new(HostOpusPcmEncoder::default()));
                    let (video_tx, video_rx) = mpsc::channel::<(VideoFrameHeader, Bytes)>(64);
                    let (still_tx, mut still_rx) = mpsc::channel::<(StillFrameHeader, Bytes)>(4);
                    let (cursor_tx, mut cursor_rx) =
                        mpsc::channel::<(CursorUpdateHeader, Bytes)>(64);
                    let (asset_tx, mut asset_rx) = mpsc::channel::<(AssetFrameHeader, Bytes)>(16);

                    // Fail-closed file transfer authorizer: every incoming `0x04` file stream MUST
                    // be explicitly authorized via `vela_server_authorize_file_transfer` first.
                    let authorized_file_transfers: Arc<Mutex<HashMap<u64, AuthorizedUpload>>> =
                        Arc::new(Mutex::new(HashMap::new()));
                    let file_auth_map = authorized_file_transfers.clone();
                    session.set_file_transfer_authorizer(move |xfer_id, size_bytes| {
                        let mut allowed = file_auth_map.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some((max_bytes, permit)) = allowed.get(&xfer_id)
                            && size_bytes <= *max_bytes
                            && permit.as_ref().is_none_or(|p| p.is_valid())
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
                    let host_ctrl_tx = control_tx.clone();
                    {
                        let mut guard = sess_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(prev) = guard.take() {
                            prev.audio_tx.close_sender();
                            prev.session.close();
                        }
                        *guard = Some(ActiveSessionSlot {
                            session: session.clone(),
                            control_tx,
                            audio_tx: audio_tx.clone(),
                            opus_encoder,
                            video_tx,
                            still_tx,
                            cursor_tx,
                            asset_tx,
                            authorized_file_transfers: authorized_file_transfers.clone(),
                            direct_endpoints_pushed: direct_endpoints_pushed.clone(),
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

                    // Depth-3 drop-oldest audio sender pump (upgrades to 0x19 datagram on ext_v3)
                    let audio_sess = session.clone();
                    let audio_handle = tokio::spawn(async move {
                        while let Some((hdr, data, frame_10ms)) = audio_rx.recv().await {
                            if audio_sess
                                .send_audio_frame_with_cadence(hdr, data, frame_10ms)
                                .await
                                .is_err()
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
                    let fast_input_handle = tokio::spawn(async move {
                        let mut wire = [0u8; FastInputPacket::WIRE_LEN];
                        while let Ok(pkt) = fast_sess.recv_fast_input().await {
                            // Hard host boundary: drop all FastInput datagrams/streams when the
                            // verified peer is restricted to `ObserveOnly`.
                            if let Some(peer_id) = fast_sess.peer_auth_id()
                                && fast_srv.peer_permission_tier(peer_id)
                                    == ClientPermissionTier::ObserveOnly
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

                    let file_handle = tokio::spawn(receive_files(
                        session.clone(),
                        dl_dir_slot,
                        dl_notify,
                        cb.clone(),
                        VELA_EVENT_FILE_RECEIVED,
                    ));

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
                                clear_failed_upload(&msg, &authorized_file_transfers);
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
        let peer_id = {
            let guard = h.active_session.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|slot| slot.session.peer_auth_id().map(str::to_string))
        };
        match peer_id {
            Some(pid) => h.server.peer_permission_tier(&pid).as_u8(),
            None => ClientPermissionTier::FullControl.as_u8(),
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
        h.server
            .set_peer_permission_tier(pid, parsed_tier)
            .unwrap_or(false)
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
        let active = h.active_session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = active.as_ref() else {
            return false;
        };
        let permit = if let Some(peer) = slot.session.peer_auth_id() {
            let Some(permit) = h.server.auth().file_upload_permit(peer) else {
                return false;
            };
            Some(permit)
        } else {
            None
        };
        let mut allowed = slot
            .authorized_file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        allowed.retain(|_, (_, grant)| grant.as_ref().is_none_or(|p| p.is_valid()));
        allowed.insert(transfer_id, (max_size_bytes, permit));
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
/// sending `ControlMessage::FileProgress` through 100% (done=false) or failure via the ordered control pump.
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
                    done: false, // 0x01 confirms staging. Only the receiver can confirm final save.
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
        let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) });
        let header = StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format,
        };
        still_tx.try_send((header, data)).is_ok()
    })
}

/// Enqueues a single encoded audio frame (Opus or PCM16) onto the active session's ordered FIFO pump.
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
        let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, len) });
        let header = AudioFrameHeader {
            seq,
            pts_us,
            sample_rate,
            channels,
            codec,
        };
        audio_tx.push_latest(header, data, false)
    })
}

/// Submits interleaved float32 PCM audio (`num_frames * channels` floats) from the host capture
/// callback for pure-Rust `rusty-opus` (`RestrictedLowDelay`, `128 kbps`) encoding and delivery:
/// - `ext_v3` peers (`peer_ext_version >= 3 && max_datagram >= 1080`): 10ms frames over `0x19`
///   redundant audio datagrams.
/// - Legacy peers (`v0.8.6` `version = 2` or older): 20ms frames over `0x03` uni-streams.
///
/// # Safety
/// `handle` must be null or a live server handle; `pcm_f32` must be readable for
/// `num_frames * channels` `f32` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_submit_audio_pcm_f32(
    handle: *const VelaServerHandle,
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    pcm_f32: *const f32,
    num_frames: usize,
) -> bool {
    ffi_guard(false, || {
        if pcm_f32.is_null()
            || num_frames == 0
            || !(1..=2).contains(&channels)
            || !matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
        {
            return false;
        }
        let Some(total_samples) = num_frames.checked_mul(usize::from(channels)) else {
            return false;
        };
        // Sanity cap: <= 200ms per callback submission.
        let max_samples = ((sample_rate as usize) / 5).saturating_mul(usize::from(channels));
        if total_samples > max_samples {
            return false;
        }
        let Some(h) = lookup_server_handle(handle) else {
            return false;
        };
        let Some((session, audio_tx, opus_encoder)) = h
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| {
                (
                    s.session.clone(),
                    s.audio_tx.clone(),
                    s.opus_encoder.clone(),
                )
            })
        else {
            return false;
        };
        let pcm = unsafe { slice::from_raw_parts(pcm_f32, total_samples) };
        let frame_10ms = session.can_send_audio_datagram();
        let mut enc = opus_encoder.lock().unwrap_or_else(|e| e.into_inner());
        enc.submit_pcm_f32(pts_us, sample_rate, channels, pcm, frame_10ms, &audio_tx)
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
        cursor_tx.try_send((hdr, png)).is_ok()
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
        asset_tx.try_send((hdr, data)).is_ok()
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
    cb: CallbackCtx,
    control_tx: mpsc::Sender<ControlMessage>,
    fast_input_tx: FastInputSender,
    client_audio_tx: mpsc::Sender<(AudioFrameHeader, Bytes)>,
    asset_tx: mpsc::Sender<(AssetFrameHeader, Bytes)>,
    download_dir: Arc<Mutex<Option<PathBuf>>>,
    download_dir_notify: Arc<Notify>,
    authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>>,
    barrier: Arc<CallbackBarrier>,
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

        // Fail-closed file transfer authorizer: every incoming `0x04` file stream MUST
        // be explicitly authorized via `vela_client_authorize_file_transfer` first.
        let authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let file_auth_map = authorized_file_transfers.clone();
        session.set_file_transfer_authorizer(move |xfer_id, size_bytes| {
            if size_bytes > MAX_INCOMING_FILE_BYTES {
                return false;
            }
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
        let download_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let download_dir_notify = Arc::new(Notify::new());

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
        let media_handle = rt.spawn(async move {
            while let Ok(item) = media_sess.recv_media().await {
                match item {
                    ReceivedMedia::Video { header, payload } => {
                        let mut buf =
                            BytesMut::with_capacity(VideoFrameHeader::WIRE_LEN + payload.len());
                        header.encode_body(&mut buf);
                        buf.extend_from_slice(&payload);
                        media_cb.emit(VELA_CLIENT_EVENT_VIDEO_FRAME, &buf);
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

        let file_handle = rt.spawn(receive_files(
            session.clone(),
            download_dir.clone(),
            download_dir_notify.clone(),
            cb_ctx.clone(),
            VELA_CLIENT_EVENT_FILE_RECEIVED,
        ));

        // Control receive loop (drives session disconnect cleanup)
        let ctrl_files = authorized_file_transfers.clone();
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
                        clear_failed_upload(&msg, &ctrl_files);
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
            file_handle.abort();
            ctrl_cb.emit(VELA_CLIENT_EVENT_DISCONNECTED, reason.as_bytes());
        });

        register_client_c_handle(Arc::new(VelaClientInner {
            rt: SafeRuntime::new(rt),
            session,
            cb: cb_ctx,
            control_tx,
            fast_input_tx,
            client_audio_tx,
            asset_tx,
            download_dir,
            download_dir_notify,
            authorized_file_transfers,
            barrier,
        }))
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
        enqueue_fast_input(&h.fast_input_tx, pkt)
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

/// Sets the destination directory for incoming peer file transfers on this client handle.
/// When set, authorized incoming file streams (bounded to 512 MiB) emit `VELA_CLIENT_EVENT_FILE_RECEIVED`.
///
/// # Safety
/// `handle` must be null or a live client handle; `dir_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_set_file_download_dir(
    handle: *const VelaClientHandle,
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
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        *h.download_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(PathBuf::from(path_str));
        h.download_dir_notify.notify_waiters();
        true
    })
}

/// Authorizes an incoming file transfer (`transfer_id`, bounded to `max_size_bytes <= 512 MiB`)
/// on this client session before `accept_file_stream` creates any temp file on disk.
///
/// # Safety
/// `handle` must be null or a live client handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_authorize_file_transfer(
    handle: *const VelaClientHandle,
    transfer_id: u64,
    max_size_bytes: u64,
) -> bool {
    ffi_guard(false, || {
        if max_size_bytes == 0 || max_size_bytes > MAX_INCOMING_FILE_BYTES {
            return false;
        }
        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let mut allowed = h
            .authorized_file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        allowed.insert(transfer_id, max_size_bytes);
        true
    })
}

/// Streams a local file to the connected host over a secondary bidi QUIC stream (`0x04`),
/// sending `ControlMessage::FileProgress` through 100% (done=false) or failure
/// both to the peer and locally via `VELA_CLIENT_EVENT_CONTROL_JSON`.
///
/// # Safety
/// `handle` must be null or a live client handle; `file_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_client_send_file(
    handle: *const VelaClientHandle,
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
        if total_bytes == 0 || total_bytes > MAX_INCOMING_FILE_BYTES {
            return false;
        }

        let Some(h) = lookup_client_c_handle(handle) else {
            return false;
        };
        let Some(rt_handle) = h.rt.handle() else {
            return false;
        };
        let sess = h.session.clone();
        let control_tx = h.control_tx.clone();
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
                local_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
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
                        progress_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
                    }
                })
                .await
            {
                Ok((sent_bytes, _sha)) => ControlMessage::FileProgress {
                    transfer_id,
                    bytes_done: sent_bytes,
                    total_bytes: sent_bytes,
                    done: false, // 0x01 confirms staging. Only the receiver can confirm final save.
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
                local_cb.emit(VELA_CLIENT_EVENT_CONTROL_JSON, &json);
            }
        });
        true
    })
}

// ============================================================================
// Cross-Platform `vela-rfb` Apple Screen Sharing (RFB 3.8/3.889) C-ABI
// ============================================================================

#[derive(Clone)]
struct RfbCallbackCtx {
    cb: VelaRfbEventCallbackFn,
    user_ctx: usize,
    barrier: Arc<CallbackBarrier>,
}

impl RfbCallbackCtx {
    fn emit(&self, kind: u32, width: u16, height: u16, bytes: &[u8]) {
        self.barrier.run(|| {
            let ptr = if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            };
            (self.cb)(
                self.user_ctx as *mut c_void,
                kind,
                width,
                height,
                ptr,
                bytes.len(),
            );
        });
    }
}

struct VelaRfbInner {
    rt: SafeRuntime,
    client: vela_rfb::RfbClientHandle,
    barrier: Arc<CallbackBarrier>,
}

static NEXT_RFB_C_HANDLE_ID: AtomicU64 = AtomicU64::new(1);
static RFB_C_HANDLES: LazyLock<RwLock<HashMap<u64, Arc<VelaRfbInner>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn allocate_rfb_c_id() -> u64 {
    loop {
        let id = NEXT_RFB_C_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn register_rfb_c_handle(inner: Arc<VelaRfbInner>) -> u64 {
    let id = allocate_rfb_c_id();
    RFB_C_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, inner);
    id
}

fn lookup_rfb_c_handle(handle: u64) -> Option<Arc<VelaRfbInner>> {
    if handle == 0 {
        return None;
    }
    RFB_C_HANDLES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
}

fn remove_rfb_c_handle(handle: u64) -> Option<Arc<VelaRfbInner>> {
    if handle == 0 {
        return None;
    }
    RFB_C_HANDLES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle)
}

fn read_c_utf8_allow_empty(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return Some(String::new());
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(str::to_string)
}

/// Connects to comma-separated `host:port` RFB endpoints (e.g. `"127.0.0.1:5900"`) via
/// `vela-rfb` with `RfbConnectOptions::default()` (never `allow_insecure_none_auth`).
/// Returns a non-zero handle ID on success, or `0` on invalid args or connect/auth failure.
///
/// # Safety
/// Non-null string arguments must be valid NUL-terminated UTF-8 C strings.
/// `user_ctx` must remain valid until `vela_rfb_disconnect` returns (or until `vela_rfb_connect`
/// returns `0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_connect(
    endpoints_csv: *const c_char,
    username: *const c_char,
    password: *const c_char,
    cb: VelaRfbEventCallback,
    user_ctx: *mut c_void,
) -> u64 {
    ffi_guard(0, || {
        let Some(cb_fn) = cb else {
            return 0;
        };
        let mut candidates = Vec::new();
        if let Some(csv) = parse_optional_cstr(endpoints_csv) {
            for part in csv.split(',') {
                let trimmed = part.trim();
                if let Ok(addr) = trimmed.parse::<SocketAddr>() {
                    candidates.push(addr);
                }
            }
        }
        if candidates.is_empty() {
            return 0;
        }
        let Some(user_str) = read_c_utf8_allow_empty(username) else {
            return 0;
        };
        let Some(pass_raw) = read_c_utf8_allow_empty(password) else {
            return 0;
        };
        let mut pass_zeroizing = Zeroizing::new(pass_raw);

        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("vela-rfb-ffi")
            .build()
        else {
            return 0;
        };

        let barrier = Arc::new(CallbackBarrier::new());
        let cb_ctx = RfbCallbackCtx {
            cb: cb_fn,
            user_ctx: user_ctx as usize,
            barrier: barrier.clone(),
        };
        let ev_cb = cb_ctx.clone();
        let pass_for_connect = std::mem::take(&mut *pass_zeroizing);

        let res = rt.block_on(async move {
            vela_rfb::connect_and_run_with_options(
                candidates,
                user_str,
                pass_for_connect,
                false,
                Duration::from_secs(10),
                RfbConnectOptions::default(),
                move |ev| match ev {
                    vela_rfb::RfbEvent::Connected {
                        width,
                        height,
                        server_name,
                    } => ev_cb.emit(
                        VELA_RFB_EVENT_CONNECTED,
                        width,
                        height,
                        server_name.as_bytes(),
                    ),
                    vela_rfb::RfbEvent::Frame {
                        width,
                        height,
                        rgba,
                    } => ev_cb.emit(VELA_RFB_EVENT_FRAME_RGBA, width, height, &rgba),
                    vela_rfb::RfbEvent::Disconnected(reason) => {
                        ev_cb.emit(VELA_RFB_EVENT_DISCONNECTED, 0, 0, reason.as_bytes())
                    }
                    vela_rfb::RfbEvent::Error(msg) => {
                        ev_cb.emit(VELA_RFB_EVENT_ERROR, 0, 0, msg.as_bytes())
                    }
                },
            )
            .await
        });

        match res {
            Ok(client) => register_rfb_c_handle(Arc::new(VelaRfbInner {
                rt: SafeRuntime::new(rt),
                client,
                barrier,
            })),
            Err(e) => {
                let err_msg = e.to_string();
                cb_ctx.emit(VELA_RFB_EVENT_ERROR, 0, 0, err_msg.as_bytes());
                barrier.mark_stopped();
                barrier.drain();
                SafeRuntime::new(rt).shutdown();
                0
            }
        }
    })
}

/// Queues lock-screen wake + password typing over an active RFB handle.
///
/// # Safety
/// `password` must be NULL or a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_type_unlock_password(
    handle: u64,
    password: *const c_char,
) -> bool {
    ffi_guard(false, || {
        if password.is_null() {
            return false;
        }
        let Some(h) = lookup_rfb_c_handle(handle) else {
            return false;
        };
        let Ok(s) = unsafe { CStr::from_ptr(password) }.to_str() else {
            return false;
        };
        if s.is_empty() {
            return false;
        }
        let mut pass = Zeroizing::new(s.to_string());
        h.client.type_unlock_password(std::mem::take(&mut *pass));
        true
    })
}

/// Sends a normalized pointer event (`x_norm`, `y_norm` in `[0.0, 1.0]`, RFB `button_mask`).
///
/// # Safety
/// `handle` may be `0` or any handle ID returned by `vela_rfb_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_send_pointer(
    handle: u64,
    x_norm: f32,
    y_norm: f32,
    button_mask: u8,
) -> bool {
    ffi_guard(false, || {
        if !x_norm.is_finite() || !y_norm.is_finite() {
            return false;
        }
        let Some(h) = lookup_rfb_c_handle(handle) else {
            return false;
        };
        h.client.send_pointer(x_norm, y_norm, button_mask);
        true
    })
}

/// Sends an X11 keysym press/release event over an active RFB handle.
///
/// # Safety
/// `handle` may be `0` or any handle ID returned by `vela_rfb_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_send_key(handle: u64, keysym: u32, down: bool) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_rfb_c_handle(handle) else {
            return false;
        };
        h.client.send_key(keysym, down);
        true
    })
}

/// Pauses or resumes RFB framebuffer rendering while keeping the TCP session alive.
///
/// # Safety
/// `handle` may be `0` or any handle ID returned by `vela_rfb_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_set_paused(handle: u64, paused: bool) -> bool {
    ffi_guard(false, || {
        let Some(h) = lookup_rfb_c_handle(handle) else {
            return false;
        };
        h.client.set_paused(paused);
        true
    })
}

/// Disconnects an active RFB handle, suppresses future callbacks, drains in-flight callbacks,
/// and shuts down the underlying runtime cleanly. Idempotent for `0` or unknown handles.
///
/// # Safety
/// `handle` may be `0` or any handle ID returned by `vela_rfb_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_rfb_disconnect(handle: u64) {
    ffi_guard((), || {
        let Some(h) = remove_rfb_c_handle(handle) else {
            return;
        };
        h.barrier.mark_stopped();
        h.client.close();
        h.barrier.drain();
        h.rt.shutdown();
        drop(h);
    });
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
                    bytes_done,
                    total_bytes,
                    done: false,
                    ..
                } if bytes_done == total_bytes && total_bytes == srv_payload.len() as u64
            ));

            assert!(unsafe {
                vela_server_authorize_file_transfer(handle, 303, cli_payload.len() as u64)
            });
            let peer = lookup_server_handle(handle)
                .unwrap()
                .active_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .session
                .peer_auth_id()
                .unwrap()
                .to_owned();
            let peer = CString::new(peer).unwrap();
            assert!(unsafe { vela_server_set_peer_permission_tier(handle, peer.as_ptr(), 0) });
            assert!(!unsafe {
                vela_server_authorize_file_transfer(handle, 304, cli_payload.len() as u64)
            });
            assert!(unsafe { vela_server_set_peer_permission_tier(handle, peer.as_ptr(), 2) });
            assert!(
                client.send_file_stream(303, &cli_src).await.is_err(),
                "upgrade cannot revive a revoked offer"
            );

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

            // Fire HOST_AUDIO_QUEUE_DEPTH (3) audio frames rapidly; depth-3 drop-oldest audio pump
            // preserves all 3 in-budget frames in order without dropping or blocking.
            let audio_payload = b"OPUS20MS";
            for seq in 1..=(HOST_AUDIO_QUEUE_DEPTH as u32) {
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
            for _ in 0..HOST_AUDIO_QUEUE_DEPTH {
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
            assert_eq!(
                got_seqs,
                (1..=(HOST_AUDIO_QUEUE_DEPTH as u32)).collect::<Vec<u32>>()
            );

            // Flooding 10 rapid audio frames into the depth-3 drop-oldest ring must never block and
            // must always deliver the freshest tail frame (seq 20).
            for seq in 11..=20u32 {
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
            let mut saw_latest = false;
            for _ in 0..10 {
                match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                    .await
                    .unwrap()
                    .unwrap()
                {
                    ReceivedMedia::Audio { header, .. } => {
                        if header.seq == 20 {
                            saw_latest = true;
                            break;
                        }
                    }
                    other => panic!("expected audio, got {other:?}"),
                }
            }
            assert!(
                saw_latest,
                "depth-3 drop-oldest audio pump must deliver freshest tail packet seq=20"
            );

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

            // Exercise actual loopback video traffic: idle timer ticks cannot establish bandwidth.
            let payload = vec![0x42; 16 * 1024];
            for fid in 0..150 {
                assert!(unsafe {
                    vela_server_send_video(
                        handle, 1, fid, u64::from(fid) * 50_000, 1280, 720, VideoCodec::Hevc as u8,
                        if fid == 0 { vela_protocol::VIDEO_FLAG_KEYFRAME } else { 0 },
                        payload.as_ptr(), payload.len(),
                    )
                });
                let media = tokio::time::timeout(Duration::from_secs(1), client.recv_media())
                    .await.expect("video receive deadline").expect("loopback video");
                assert!(matches!(media, ReceivedMedia::Video { header, .. } if header.frame_id == fid));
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
            // updates through 100% without synthesizing a peer receipt.
            let src_c = CString::new(large_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 707, src_c.as_ptr()) });
            let (xfer_id, _recv_path, recv_bytes, _sha) =
                client.accept_file_stream(&client_dl).await.unwrap();
            assert_eq!(xfer_id, 707);
            assert_eq!(recv_bytes, large_len as u64);

            let mut intermediate_bytes = Vec::new();
            let mut saw_all_bytes = false;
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
                    assert!(!done, "stream ACK is not a receipt");
                    if bytes_done == total_bytes {
                        assert_eq!(bytes_done, large_len as u64);
                        saw_all_bytes = true;
                        break;
                    } else if bytes_done > 0 {
                        intermediate_bytes.push(bytes_done);
                    }
                }
            }
            assert!(saw_all_bytes, "must receive 100% nonterminal byte progress");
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

            // 1. Local transport reports bytes only, even after the staging-file ACK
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
                                bytes_done,
                                total_bytes,
                                ..
                            } if bytes_done == total_bytes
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
                progress_808.iter().any(|(b, total, done, err)| !*done
                    && err.is_empty()
                    && *b == large_len as u64
                    && *total == large_len as u64),
                "expected nonterminal local byte progress, got {progress_808:?}"
            );

            assert!(!progress_808.iter().any(|(_, _, done, _)| *done));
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
        // 1. High-rate GamepadState drags eagerly coalesce in-place to the latest sample per slot
        //    (zero FIFO backlog!), never blocking reliable edges or crossing button transitions.
        for i in 1..=300u32 {
            let drag = vela_protocol::GamepadState {
                slot: 0,
                buttons: 0,
                lx: (i as f32) / 300.0,
                ly: -0.25,
                rx: 0.0,
                ry: 0.0,
                lt: 0,
                rt: 0,
            }
            .to_fast_packet(false);
            assert!(enqueue_fast_input(&tx, drag));
        }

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
            "reliable stick release must succeed after continuous drag flood"
        );

        // Post-edge analog drag MUST NOT overwrite the pre-edge drag or cross `reliable_release`.
        let post_edge_drag = vela_protocol::GamepadState {
            slot: 0,
            buttons: 0,
            lx: -0.5,
            ly: 0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        }
        .to_fast_packet(false);
        assert!(enqueue_fast_input(&tx, post_edge_drag));

        let neutral_without_flag = vela_protocol::GamepadState::default().to_fast_packet(false);
        assert!(
            enqueue_fast_input(&tx, neutral_without_flag),
            "neutral reset snapshot must succeed"
        );

        let mut drained = Vec::new();
        while let Some(p) = rx.try_recv() {
            drained.push(p);
        }
        assert_eq!(
            drained.len(),
            4,
            "300 continuous drags must coalesce to 1 latest packet ahead of reliable edges"
        );
        assert!((drained[0].f0 - 1.0).abs() < 1e-6);
        assert_eq!(drained[1], reliable_release);
        assert_eq!(drained[2], post_edge_drag);
        assert_eq!(drained[3], neutral_without_flag);

        // 2. Non-coalescing PointerMove floods still shed at `256 - FAST_INPUT_RELIABLE_RESERVE`
        //    so reliable gamepad releases ALWAYS succeed using the reserved tail slots.
        let pm = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let mut accepted_moves = 0usize;
        for _ in 0..300 {
            if enqueue_fast_input(&tx, pm) {
                accepted_moves += 1;
            }
        }
        assert_eq!(
            accepted_moves,
            256 - FAST_INPUT_RELIABLE_RESERVE,
            "PointerMove flood must stop before exhausting the reliable-edge reserve"
        );
        assert!(enqueue_fast_input(&tx, reliable_release));
        assert!(enqueue_fast_input(&tx, neutral_without_flag));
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
    fn fast_input_pointer_delta_resets_above_32768_and_preserves_caller_aux() {
        let (tx, mut rx) = fast_input_channel(64);
        let make = |dx: f32, dy: f32, aux: u16, raw: bool| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: if raw {
                POINTER_DELTA_FLAG_RAW_RELATIVE
            } else {
                0
            },
            aux,
            f0: dx,
            f1: dy,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };

        // 1. Caller-supplied non-zero aux is preserved (even across non-sequential jumps).
        assert!(enqueue_fast_input(&tx, make(20_000.0, -500.0, 42, true)));
        // 2. aux == 0 falls back to internal wrapping non-zero counter continuing from 42 -> 43.
        assert!(enqueue_fast_input(&tx, make(12_000.0, 200.0, 0, true)));
        // 3. Crossing > 32_768.0 emits a non-cumulative reset frame (0x02 cleared, f2=0, f3=0)
        //    while still preserving caller's non-zero aux and RAW_RELATIVE flag.
        assert!(enqueue_fast_input(&tx, make(1_000.0, 50.0, 100, true)));
        // 4. Subsequent frame starts a fresh cumulative baseline from 0.0.
        assert!(enqueue_fast_input(&tx, make(12.5, -7.25, 101, true)));
        // 5. Negative Y crossing < -32_768.0 also triggers a non-cumulative reset.
        assert!(enqueue_fast_input(&tx, make(0.0, -33_000.0, 102, false)));
        // 6. Frame after Y reset restarts cumulative baseline cleanly at (3.5, 4.5).
        assert!(enqueue_fast_input(&tx, make(3.5, 4.5, 103, false)));

        let p1 = rx.try_recv().unwrap();
        assert_eq!(
            p1.flags,
            POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
        );
        assert_eq!(p1.aux, 42);
        assert_eq!((p1.f2, p1.f3), (20_000.0, -500.0));

        let p2 = rx.try_recv().unwrap();
        assert_eq!(
            p2.flags,
            POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
        );
        assert_eq!(p2.aux, 43);
        assert_eq!((p2.f2, p2.f3), (32_000.0, -300.0));

        let p3 = rx.try_recv().unwrap();
        assert_eq!(
            p3.flags, POINTER_DELTA_FLAG_RAW_RELATIVE,
            "> 32_768.0 reset MUST clear POINTER_DELTA_FLAG_CUMULATIVE so transport uses reliable 0x05"
        );
        assert_eq!(p3.aux, 100);
        assert_eq!((p3.f0, p3.f1), (1_000.0, 50.0));
        assert_eq!((p3.f2, p3.f3), (0.0, 0.0));

        let p4 = rx.try_recv().unwrap();
        assert_eq!(
            p4.flags,
            POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
        );
        assert_eq!(p4.aux, 101);
        assert_eq!((p4.f2, p4.f3), (12.5, -7.25));

        let p5 = rx.try_recv().unwrap();
        assert_eq!(p5.flags, 0);
        assert_eq!(p5.aux, 102);
        assert_eq!((p5.f0, p5.f1), (0.0, -33_000.0));
        assert_eq!((p5.f2, p5.f3), (0.0, 0.0));

        let p6 = rx.try_recv().unwrap();
        assert_eq!(p6.flags, POINTER_DELTA_FLAG_CUMULATIVE);
        assert_eq!(p6.aux, 103);
        assert_eq!((p6.f2, p6.f3), (3.5, 4.5));

        // Feed all 6 packets through host PointerDeltaCumTracker: zero jumps, exact total.
        let mut tracker = vela_protocol::PointerDeltaCumTracker::new();
        assert_eq!(tracker.resolve(&p1), Some((20_000.0, -500.0)));
        assert_eq!(tracker.resolve(&p2), Some((12_000.0, 200.0)));
        assert_eq!(tracker.resolve(&p3), Some((1_000.0, 50.0)));
        assert_eq!(tracker.last_seq(), None);
        assert_eq!(tracker.resolve(&p4), Some((12.5, -7.25)));
        assert_eq!(tracker.resolve(&p5), Some((0.0, -33_000.0)));
        assert_eq!(tracker.last_seq(), None);
        assert_eq!(tracker.resolve(&p6), Some((3.5, 4.5)));
    }

    #[test]
    fn fast_input_pointer_delta_overflow_never_coalesces_past_reset_or_button() {
        // Minimum capacity = FAST_INPUT_RELIABLE_RESERVE + 1, so use + 4 => coalescable_limit = 4.
        let cap = FAST_INPUT_RELIABLE_RESERVE + 4;
        let (tx, mut rx) = fast_input_channel(cap);
        let make_pd = |dx: f32, dy: f32, aux: u16| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux,
            f0: dx,
            f1: dy,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };

        // Fill coalescable_limit (= 4) slots so the queue ends with [..., cum(32_000), reset(0x05)].
        assert!(enqueue_fast_input(&tx, make_pd(10_000.0, 0.0, 1)));
        assert!(enqueue_fast_input(&tx, make_pd(10_000.0, 0.0, 2)));
        assert!(enqueue_fast_input(&tx, make_pd(12_000.0, 0.0, 3)));
        // 4th packet crosses > 32_768.0 -> non-cumulative reset frame at tail of queue.
        assert!(enqueue_fast_input(&tx, make_pd(1_000.0, 0.0, 4)));
        // Queue is now at coalescable_limit (4). Next post-reset cumulative delta MUST go into
        // overflow_pointer_delta rather than skipping backwards past the reset frame to mutate #3!
        assert!(enqueue_fast_input(&tx, make_pd(10.0, -5.0, 5)));
        // A second post-reset cumulative delta coalesces into overflow_pointer_delta cleanly.
        assert!(enqueue_fast_input(&tx, make_pd(2.5, 1.5, 6)));

        let mut drained = Vec::new();
        while let Some(p) = rx.try_recv() {
            drained.push(p);
        }
        assert_eq!(drained.len(), 5);
        assert_eq!(drained[2].aux, 3);
        assert_eq!(
            drained[2].f2, 32_000.0,
            "pre-reset PointerDelta must never be overwritten by post-reset delta"
        );
        assert_eq!(drained[3].aux, 4);
        assert_eq!(
            drained[3].flags, POINTER_DELTA_FLAG_RAW_RELATIVE,
            "reset frame must stay non-cumulative ahead of post-reset deltas"
        );
        assert_eq!(drained[4].aux, 6);
        assert_eq!(
            drained[4].flags,
            POINTER_DELTA_FLAG_RAW_RELATIVE | POINTER_DELTA_FLAG_CUMULATIVE
        );
        assert_eq!((drained[4].f0, drained[4].f1), (12.5, -3.5));
        assert_eq!((drained[4].f2, drained[4].f3), (12.5, -3.5));

        let mut tracker = vela_protocol::PointerDeltaCumTracker::new();
        let mut total_x = 0.0f64;
        let mut total_y = 0.0f64;
        for p in &drained {
            let (dx, dy) = tracker.resolve(p).expect("every packet resolves cleanly");
            total_x += f64::from(dx);
            total_y += f64::from(dy);
        }
        assert!((total_x - 33_012.5).abs() < 1e-3);
        assert!((total_y - (-3.5)).abs() < 1e-3);

        // Also verify PointerDelta at saturation never coalesces backwards past a queued PointerButton.
        let (tx2, mut rx2) = fast_input_channel(FAST_INPUT_RELIABLE_RESERVE + 2);
        let btn = FastInputPacket::pointer_button(
            0.5,
            0.5,
            vela_protocol::MouseButton::Left,
            true,
            false,
        );
        assert!(enqueue_fast_input(&tx2, make_pd(4.0, 0.0, 10)));
        assert!(enqueue_fast_input(&tx2, btn));
        // Queue is at coalescable_limit (2) with tail = PointerButton; delta must stay AFTER btn.
        assert!(enqueue_fast_input(&tx2, make_pd(6.0, 0.0, 11)));
        let p0 = rx2.try_recv().unwrap();
        let p1 = rx2.try_recv().unwrap();
        let p2 = rx2.try_recv().unwrap();
        assert_eq!(p0.aux, 10);
        assert_eq!(p0.f0, 4.0);
        assert_eq!(p1, btn);
        assert_eq!(p2.aux, 11);
        assert_eq!(p2.f0, 6.0);
    }

    #[test]
    fn host_audio_and_fast_input_receiver_wake_on_sender_close() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (audio_tx, mut audio_rx) = host_audio_channel(4);
            let audio_task = tokio::spawn(async move { audio_rx.recv().await });
            tokio::task::yield_now().await;
            audio_tx.close_sender();
            assert!(
                tokio::time::timeout(Duration::from_secs(1), audio_task)
                    .await
                    .expect("HostAudioReceiver::recv must not miss close_sender wakeup")
                    .unwrap()
                    .is_none()
            );

            let (input_tx, mut input_rx) = fast_input_channel(16);
            let input_task = tokio::spawn(async move { input_rx.recv().await });
            tokio::task::yield_now().await;
            drop(input_tx);
            assert!(
                tokio::time::timeout(Duration::from_secs(1), input_task)
                    .await
                    .expect("FastInputReceiver::recv must not miss Drop wakeup")
                    .unwrap()
                    .is_none()
            );
        });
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
            let (audio_tx, _audio_rx) = host_audio_channel(HOST_AUDIO_QUEUE_DEPTH);
            let (video_tx, video_rx) = mpsc::channel(4);
            let (still_tx, _still_rx) = mpsc::channel(4);
            let (cursor_tx, _cursor_rx) = mpsc::channel(4);
            let (asset_tx, _asset_rx) = mpsc::channel(4);
            let sess_slot = Arc::new(Mutex::new(Some(ActiveSessionSlot {
                session: srv_sess.clone(),
                control_tx,
                audio_tx,
                opus_encoder: Arc::new(Mutex::new(HostOpusPcmEncoder::default())),
                video_tx: video_tx.clone(),
                still_tx,
                cursor_tx,
                asset_tx,
                authorized_file_transfers: Arc::new(Mutex::new(HashMap::new())),
                direct_endpoints_pushed: Arc::new(AtomicBool::new(false)),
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
    fn parse_control_json_roundtrips_prelogon_and_unlock_session_and_redacts_secrets() {
        use vela_protocol::DesktopStateKind;

        let samples = vec![
            ControlMessage::DesktopStateV2 {
                session_id: 2,
                desktop_epoch: 9,
                state: DesktopStateKind::PreLogon,
                desktop_name: "LoginWindow".into(),
                can_capture_secure_desktop: false,
                can_send_sas: false,
                input_frozen: true,
                suggested_username: "alice".into(),
            },
            ControlMessage::UnlockSessionRequest {
                request_id: 101,
                username: "alice".into(),
                secret: "top-secret-pw".into(),
                auto_submit: true,
            },
            ControlMessage::UnlockSessionResponse {
                request_id: 101,
                accepted: false,
                error_code: Some("bad_credentials".into()),
                message: "invalid password".into(),
            },
        ];

        for expected in samples {
            let json = serde_json::to_string(&expected).expect("serialize control json");
            let parsed = parse_control_json(json.as_bytes()).expect("parse control json");
            assert_eq!(parsed, expected);
        }

        // Diagnostic redaction MUST never leak secret bytes from malformed UnlockSessionRequest.
        let malformed_unlock = br#"{"UnlockSessionRequest":{"request_id":"bad","secret":"NEVER_LOG_THIS_SECRET_9876"}}"#;
        assert!(parse_control_json(malformed_unlock).is_none());
        let summary = summarize_invalid_control_json_for_log(malformed_unlock);
        assert!(
            !summary.contains("NEVER_LOG_THIS_SECRET_9876"),
            "diagnostic summary leaked secret: {summary}"
        );
        assert!(
            summary.contains("redacted"),
            "expected redacted summary, got: {summary}"
        );

        let unknown_variant = br#"{"FutureUnknownVariant":{"foo":1}}"#;
        assert!(parse_control_json(unknown_variant).is_none());
        let unknown_summary = summarize_invalid_control_json_for_log(unknown_variant);
        assert!(
            unknown_summary.contains("FutureUnknownVariant"),
            "expected variant name in diagnostic summary, got: {unknown_summary}"
        );
    }

    #[test]
    fn rfb_c_ffi_handles_invalid_handles_and_closed_loopback_cleanly() {
        #[derive(Default)]
        struct RfbTestState {
            events: Mutex<Vec<(u32, u16, u16, String)>>,
        }

        extern "C" fn rfb_test_cb(
            user_ctx: *mut c_void,
            event_kind: u32,
            width: u16,
            height: u16,
            data: *const u8,
            data_len: usize,
        ) {
            if user_ctx.is_null() {
                return;
            }
            let st = unsafe { &*(user_ctx as *const RfbTestState) };
            let text = if !data.is_null() && data_len > 0 {
                String::from_utf8_lossy(unsafe { slice::from_raw_parts(data, data_len) })
                    .into_owned()
            } else {
                String::new()
            };
            st.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((event_kind, width, height, text));
        }

        // 1. Invalid / 0 handles must fail safely without panicking.
        let pw = CString::new("secret").unwrap();
        assert!(!unsafe { vela_rfb_type_unlock_password(0, pw.as_ptr()) });
        assert!(!unsafe { vela_rfb_type_unlock_password(999_999, pw.as_ptr()) });
        assert!(!unsafe { vela_rfb_type_unlock_password(999_999, std::ptr::null()) });
        assert!(!unsafe { vela_rfb_send_pointer(0, 0.5, 0.5, 1) });
        assert!(!unsafe { vela_rfb_send_pointer(999_999, f32::NAN, 0.5, 1) });
        assert!(!unsafe { vela_rfb_send_key(0, 0xFF0D, true) });
        assert!(!unsafe { vela_rfb_set_paused(0, true) });

        // 2. Disconnect is idempotent on 0 and unknown handles.
        unsafe {
            vela_rfb_disconnect(0);
            vela_rfb_disconnect(0);
            vela_rfb_disconnect(999_999);
            vela_rfb_disconnect(999_999);
        }

        // 3. Invalid arguments to vela_rfb_connect return 0 immediately.
        let user = CString::new("alice").unwrap();
        let empty = CString::new("").unwrap();
        let bad_ep = CString::new("not-an-endpoint").unwrap();
        let state = Box::new(RfbTestState::default());
        let ctx = &*state as *const RfbTestState as *mut c_void;
        assert_eq!(
            unsafe {
                vela_rfb_connect(
                    std::ptr::null(),
                    user.as_ptr(),
                    pw.as_ptr(),
                    Some(rfb_test_cb),
                    ctx,
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                vela_rfb_connect(
                    empty.as_ptr(),
                    user.as_ptr(),
                    pw.as_ptr(),
                    Some(rfb_test_cb),
                    ctx,
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                vela_rfb_connect(
                    bad_ep.as_ptr(),
                    user.as_ptr(),
                    pw.as_ptr(),
                    Some(rfb_test_cb),
                    ctx,
                )
            },
            0
        );
        assert_eq!(
            unsafe { vela_rfb_connect(bad_ep.as_ptr(), user.as_ptr(), pw.as_ptr(), None, ctx) },
            0
        );

        // 4. Connecting against a guaranteed-closed loopback port delivers VELA_RFB_EVENT_ERROR
        //    cleanly without panicking or hanging, and returns 0.
        let closed_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
            listener.local_addr().unwrap().port()
        };
        let ep_cstr = CString::new(format!("127.0.0.1:{closed_port}")).unwrap();
        let handle = unsafe {
            vela_rfb_connect(
                ep_cstr.as_ptr(),
                user.as_ptr(),
                pw.as_ptr(),
                Some(rfb_test_cb),
                ctx,
            )
        };
        assert_eq!(
            handle, 0,
            "closed loopback port must fail connect and return 0"
        );
        unsafe { vela_rfb_disconnect(handle) };

        let events = state.events.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            events.iter().any(|(kind, _, _, msg)| {
                (*kind == VELA_RFB_EVENT_ERROR || *kind == VELA_RFB_EVENT_DISCONNECTED)
                    && !msg.is_empty()
            }),
            "expected VELA_RFB_EVENT_ERROR or DISCONNECTED with non-empty reason, got: {events:?}"
        );
    }

    #[tokio::test]
    async fn file_receiver_stopped_callback_does_not_orphan_staged_file() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let root = std::env::temp_dir().join(format!(
            "vela_stopped_files_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let dst = root.join("downloads");
        std::fs::create_dir_all(&dst).unwrap();
        let source = root.join("sample");
        std::fs::write(&source, b"staged").unwrap();
        let directory = Arc::new(Mutex::new(Some(dst.clone())));
        let receiver = tokio::spawn(async move {
            let session = server.accept().await.unwrap();
            session.recv_control().await.unwrap();
            let callback = CallbackCtx {
                cb: test_cb,
                userdata: 0,
                barrier: Arc::new(CallbackBarrier::new()),
            };
            // Disconnect suppresses callbacks even if the transfer itself completes.
            callback.barrier.mark_stopped();
            receive_files(
                Arc::new(session),
                directory,
                Arc::new(Notify::new()),
                callback,
                VELA_CLIENT_EVENT_FILE_RECEIVED,
            )
            .await;
        });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        client.send_file_stream(9, &source).await.unwrap();
        client.close();
        tokio::time::timeout(Duration::from_secs(3), receiver)
            .await
            .unwrap()
            .unwrap();
        let remaining = std::fs::read_dir(&dst).unwrap().count();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(remaining, 0, "callback refused the transfer of ownership");
    }

    #[tokio::test]
    async fn file_receiver_observes_directory_set_between_read_and_wait() {
        let notify = Notify::new();
        let mut directory = None;
        let waiting = wait_for_download_dir(&notify, || {
            let snapshot = directory.clone();
            if snapshot.is_none() {
                // Publish exactly once while the reader still holds its empty snapshot.
                directory = Some(PathBuf::from("downloads"));
                notify.notify_waiters();
            }
            snapshot
        });
        let dir = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("the only directory notification must not be lost");
        assert_eq!(dir, PathBuf::from("downloads"));
    }

    #[test]
    fn ffi_client_file_transfer_auth_progress_and_512mib_guard() {
        use std::sync::atomic::AtomicBool;

        type ProgressTuple = (u64, u64, u64, bool, String);
        struct CliState {
            connected: AtomicBool,
            files_received: Mutex<Vec<serde_json::Value>>,
            progress_events: Mutex<Vec<ProgressTuple>>,
        }

        extern "C" fn cli_cb(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize) {
            let st = unsafe { &*(userdata as *const CliState) };
            match event_kind {
                VELA_CLIENT_EVENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_CLIENT_EVENT_FILE_RECEIVED if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                        st.files_received
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(val);
                    }
                }
                VELA_CLIENT_EVENT_CONTROL_JSON if !data.is_null() && len > 0 => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    if let Ok(ControlMessage::FileProgress {
                        transfer_id,
                        bytes_done,
                        total_bytes,
                        done,
                        error,
                    }) = serde_json::from_slice::<ControlMessage>(bytes)
                    {
                        st.progress_events
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((transfer_id, bytes_done, total_bytes, done, error));
                    }
                }
                _ => {}
            }
        }

        extern "C" fn srv_cb(
            _userdata: *mut c_void,
            _event_kind: u32,
            _data: *const u8,
            _len: usize,
        ) {
        }

        let tmp = std::env::temp_dir().join(format!(
            "vela-ffi-client-xfer-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cert_dir = tmp.join("cert");
        let srv_dl_dir = tmp.join("srv_dl");
        let cli_dl_dir = tmp.join("cli_dl");
        let _ = std::fs::create_dir_all(&cert_dir);
        let _ = std::fs::create_dir_all(&srv_dl_dir);
        let _ = std::fs::create_dir_all(&cli_dl_dir);

        let bind_c = CString::new("127.0.0.1:0").unwrap();
        let cert_c = CString::new(cert_dir.to_string_lossy().as_ref()).unwrap();
        let srv_handle = unsafe {
            vela_server_start(
                bind_c.as_ptr(),
                cert_c.as_ptr(),
                Some(srv_cb),
                std::ptr::null_mut(),
            )
        };
        assert!(!srv_handle.is_null());
        assert!(unsafe { vela_server_set_auth_policy(srv_handle, false) });
        let srv_dl_c = CString::new(srv_dl_dir.to_string_lossy().as_ref()).unwrap();
        assert!(unsafe { vela_server_set_file_download_dir(srv_handle, srv_dl_c.as_ptr()) });

        let port = unsafe { vela_server_port(srv_handle) };
        let mut fp_buf = [0u8; 128];
        let fp_len = unsafe {
            vela_server_fingerprint(srv_handle, fp_buf.as_mut_ptr() as *mut c_char, fp_buf.len())
        };
        assert_eq!(fp_len, 64);
        let fp_str = std::str::from_utf8(&fp_buf[..fp_len]).unwrap().to_string();

        let state = Box::new(CliState {
            connected: AtomicBool::new(false),
            files_received: Mutex::new(Vec::new()),
            progress_events: Mutex::new(Vec::new()),
        });
        let cand_c = CString::new(format!("127.0.0.1:{port}")).unwrap();
        let fp_c = CString::new(fp_str).unwrap();
        let cli_handle = unsafe {
            vela_client_connect(
                cand_c.as_ptr(),
                fp_c.as_ptr(),
                std::ptr::null(),
                Some(cli_cb),
                (&*state as *const CliState) as *mut c_void,
            )
        };
        assert!(!cli_handle.is_null());
        assert!(state.connected.load(Ordering::SeqCst));

        // 1. Validate 512 MiB and zero-byte guards on client authorization.
        assert!(!unsafe { vela_client_authorize_file_transfer(cli_handle, 1, 0) });
        assert!(!unsafe {
            vela_client_authorize_file_transfer(cli_handle, 1, MAX_INCOMING_FILE_BYTES + 1)
        });
        assert!(!unsafe { vela_client_set_file_download_dir(cli_handle, std::ptr::null()) });

        let cli_dl_c = CString::new(cli_dl_dir.to_string_lossy().as_ref()).unwrap();
        assert!(unsafe { vela_client_set_file_download_dir(cli_handle, cli_dl_c.as_ptr()) });

        // Send Hello so the server completes session registration.
        let hello_json = serde_json::to_vec(&ControlMessage::Hello {
            protocol_version: vela_protocol::PROTOCOL_VERSION,
            client_name: "test-viewer".into(),
            width: 1280,
            height: 720,
            scale: 1,
            orientation: vela_protocol::Orientation::Landscape,
            prefer_codec: vela_protocol::VideoCodec::Hevc,
            pairing_token: None,
            client_id: Some("test-viewer-id".into()),
        })
        .unwrap();
        assert!(unsafe {
            vela_client_send_control_json(cli_handle, hello_json.as_ptr(), hello_json.len())
        });

        // Wait briefly for server to register active_session after Hello.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let srv_src = tmp.join("host_push.bin");
        let srv_payload = b"hello desktop viewer from vela host!".repeat(128);
        std::fs::write(&srv_src, &srv_payload).unwrap();
        let srv_src_c = CString::new(srv_src.to_string_lossy().as_ref()).unwrap();

        // 2. Host -> Client transfer BEFORE client authorizes must fail closed (no FILE_RECEIVED).
        let mut scheduled = false;
        while std::time::Instant::now() < deadline {
            if unsafe { vela_server_send_file(srv_handle, 501, srv_src_c.as_ptr()) } {
                scheduled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            scheduled,
            "server should accept send_file once session is active"
        );

        // Wait for error FileProgress from server rejecting unauthorized stream.
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut saw_unauth_err = false;
        while std::time::Instant::now() < deadline {
            if state
                .progress_events
                .lock()
                .unwrap()
                .iter()
                .any(|(tid, _, _, done, err)| *tid == 501 && *done && !err.is_empty())
            {
                saw_unauth_err = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_unauth_err,
            "unauthorized Host->Client transfer must fail closed"
        );
        assert!(state.files_received.lock().unwrap().is_empty());

        // 3. Authorize transfer 502 and verify client receives VELA_CLIENT_EVENT_FILE_RECEIVED.
        assert!(unsafe {
            vela_client_authorize_file_transfer(cli_handle, 502, srv_payload.len() as u64)
        });
        assert!(unsafe { vela_server_send_file(srv_handle, 502, srv_src_c.as_ptr()) });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut received_val = None;
        while std::time::Instant::now() < deadline {
            if let Some(v) = state.files_received.lock().unwrap().first().cloned() {
                received_val = Some(v);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let received = received_val.expect("expected VELA_CLIENT_EVENT_FILE_RECEIVED");
        assert_eq!(received["transfer_id"].as_u64(), Some(502));
        assert_eq!(
            received["size_bytes"].as_u64(),
            Some(srv_payload.len() as u64)
        );
        let recv_path = PathBuf::from(received["path"].as_str().unwrap());
        assert_eq!(std::fs::read(&recv_path).unwrap(), srv_payload);
        assert_eq!(received["sha256_hex"].as_str().unwrap().len(), 64);

        // 4. Client -> Host transfer (> 1 MiB) emits only nonterminal byte progress.
        let empty_src = tmp.join("empty.bin");
        std::fs::write(&empty_src, b"").unwrap();
        let empty_c = CString::new(empty_src.to_string_lossy().as_ref()).unwrap();
        assert!(!unsafe { vela_client_send_file(cli_handle, 600, empty_c.as_ptr()) });

        let cli_src = tmp.join("client_drop.bin");
        let cli_payload = vec![0x5Au8; 1_200_000];
        std::fs::write(&cli_src, &cli_payload).unwrap();
        let cli_src_c = CString::new(cli_src.to_string_lossy().as_ref()).unwrap();
        assert!(unsafe {
            vela_server_authorize_file_transfer(srv_handle, 601, cli_payload.len() as u64)
        });
        assert!(unsafe { vela_client_send_file(cli_handle, 601, cli_src_c.as_ptr()) });

        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        let mut saw_all_bytes = false;
        while std::time::Instant::now() < deadline {
            if state.progress_events.lock().unwrap().iter().any(
                |(tid, done_b, total_b, done, err)| {
                    *tid == 601
                        && !*done
                        && err.is_empty()
                        && *done_b == cli_payload.len() as u64
                        && *total_b == cli_payload.len() as u64
                },
            ) {
                saw_all_bytes = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_all_bytes,
            "expected nonterminal 100% byte progress for 601"
        );
        let saw_intermediate = state.progress_events.lock().unwrap().iter().any(
            |(tid, done_b, total_b, done, err)| {
                *tid == 601 && !*done && *done_b > 0 && *done_b < *total_b && err.is_empty()
            },
        );
        assert!(
            saw_intermediate,
            "expected throttled intermediate done=false FileProgress for 1.2MB upload"
        );

        assert!(
            !state
                .progress_events
                .lock()
                .unwrap()
                .iter()
                .any(|(id, _, _, done, _)| *id == 601 && *done)
        );
        // 5. Disconnect cleans up cleanly and subsequent calls fail safely.
        unsafe { vela_client_disconnect(cli_handle) };
        assert!(!unsafe { vela_client_authorize_file_transfer(cli_handle, 700, 1024) });
        assert!(!unsafe { vela_client_send_file(cli_handle, 701, cli_src_c.as_ptr()) });
        unsafe { vela_server_stop(srv_handle) };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn host_audio_queue_depth_3_drops_oldest_stale_packets() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = host_audio_channel(HOST_AUDIO_QUEUE_DEPTH);
            for seq in 1..=10u32 {
                let hdr = AudioFrameHeader {
                    seq,
                    pts_us: u64::from(seq) * 10_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                };
                assert!(tx.push_latest(hdr, Bytes::from(vec![seq as u8; 4]), true));
            }
            assert_eq!(tx.dropped_oldest(), 7);
            tx.close_sender();
            let mut got = Vec::new();
            while let Some((h, payload, is_10ms)) = rx.recv().await {
                assert!(is_10ms);
                assert_eq!(payload[0], h.seq as u8);
                got.push(h.seq);
            }
            assert_eq!(got, vec![8, 9, 10]);
        });
    }

    #[test]
    fn ffi_submit_audio_pcm_f32_encodes_20ms_for_legacy_v2_and_10ms_0x19_for_v3() {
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

        // Reject invalid inputs cleanly.
        let dummy = [0.0f32; 4];
        assert!(!unsafe {
            vela_server_submit_audio_pcm_f32(std::ptr::null(), 0, 48_000, 2, dummy.as_ptr(), 2)
        });
        assert!(!unsafe {
            vela_server_submit_audio_pcm_f32(handle, 0, 44_100, 2, dummy.as_ptr(), 2)
        });
        assert!(!unsafe {
            vela_server_submit_audio_pcm_f32(handle, 0, 48_000, 3, dummy.as_ptr(), 2)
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
            // 1. Legacy v0.8.6 peer (ext_version = 2) -> must encode 20ms (960 frames) over 0x03.
            client
                .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                    version: 2,
                    supports_desktop_state_v2: true,
                    supports_display_geometry_v2: true,
                })
                .await
                .unwrap();
            for _ in 0..50 {
                if connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(connected.load(Ordering::SeqCst));
            tokio::time::sleep(Duration::from_millis(30)).await;

            // Submit 20ms stereo sine in two 480-frame callbacks (tests cross-chunk accumulation).
            let mut sine_960 = vec![0.0f32; 960 * 2];
            for i in 0..960 {
                let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.4;
                sine_960[i * 2] = v;
                sine_960[i * 2 + 1] = v;
            }
            assert!(unsafe {
                vela_server_submit_audio_pcm_f32(handle, 1_000, 48_000, 2, sine_960.as_ptr(), 480)
            });
            assert!(unsafe {
                vela_server_submit_audio_pcm_f32(
                    handle,
                    11_000,
                    48_000,
                    2,
                    sine_960[960..].as_ptr(),
                    480,
                )
            });

            let mut dec = rusty_opus::OpusDecoder::new(48_000, 2).unwrap();
            let mut pcm_out = vec![0.0f32; 1920 * 2];
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .unwrap()
                .unwrap()
            {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.codec, AudioCodec::Opus);
                    assert_eq!(header.sample_rate, 48_000);
                    assert_eq!(header.channels, 2);
                    assert_eq!(
                        header.pts_us, 1_000,
                        "cross-chunk 20ms packet must preserve start PTS of first buffered 10ms chunk"
                    );
                    let frames = dec.decode(&payload, 1920, &mut pcm_out).unwrap();
                    assert_eq!(
                        frames, 960,
                        "legacy v2 peer must receive 20ms (960-frame) Opus"
                    );
                }
                other => panic!("expected Audio, got {other:?}"),
            }

            // 2. Upgrade peer to ext_v3 -> must switch to 10ms (480-frame) Opus over 0x19 datagram!
            client
                .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                    version: vela_protocol::PROTOCOL_EXTENSION_VERSION_V3,
                    supports_desktop_state_v2: true,
                    supports_display_geometry_v2: true,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;

            // Submit a 512-frame ScreenCaptureKit-style chunk -> emits one 480-frame (10ms) packet!
            let mut sine_512 = vec![0.0f32; 512 * 2];
            for i in 0..512 {
                let v = (2.0 * std::f32::consts::PI * 880.0 * (i as f32) / 48_000.0).sin() * 0.4;
                sine_512[i * 2] = v;
                sine_512[i * 2 + 1] = v;
            }
            assert!(unsafe {
                vela_server_submit_audio_pcm_f32(handle, 50_000, 48_000, 2, sine_512.as_ptr(), 512)
            });
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .unwrap()
                .unwrap()
            {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.codec, AudioCodec::Opus);
                    assert!(
                        payload.len()
                            <= vela_protocol::AudioFrameDatagram::MAX_COMBINED_PAYLOAD_BYTES / 2,
                        "10ms Opus packet must stay <= 530 B so 0x19 curr+prev always fits <= 1080 B"
                    );
                    let frames = dec.decode(&payload, 1920, &mut pcm_out).unwrap();
                    assert_eq!(
                        frames, 480,
                        "ext_v3 peer must receive 10ms (480-frame) Opus"
                    );
                }
                other => panic!("expected Audio, got {other:?}"),
            }
        });

        unsafe { vela_server_stop(handle) };
    }
}
