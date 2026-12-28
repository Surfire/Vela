//! Bounded O(1)-coalescing client fast-input queue (`FastInputSender` / `FastInputReceiver`)
//! and head-dropping host audio freshness queue (`AudioFreshSender` / `AudioFreshReceiver`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tokio::sync::Notify;
use vela_protocol::{
    AudioFrameHeader, FastInputOp, FastInputPacket, GAMEPAD_FLAG_RELIABLE_EDGE,
    POINTER_DELTA_FLAG_CUMULATIVE, POINTER_DELTA_FLAG_RAW_RELATIVE, unpack_gamepad_triggers,
};

/// Reserved capacity at the tail of the 256-slot client `fast_input_tx` channel kept exclusively
/// for non-coalescable / reliable-edge packets (stick releases to zero, neutral resets, button
/// transitions, stylus lift, scroll) so high-rate 120Hz motion under cellular congestion can never
/// starve a release packet.
pub(crate) const FAST_INPUT_RELIABLE_RESERVE: usize = 32;

/// Tight per-session host video queue ceiling (8 frames ≈ 66–133ms) preventing 0.5–1.0s stale
/// video pileups under congestion while preserving short-burst absorption.
pub(crate) const HOST_VIDEO_QUEUE_CAPACITY: usize = 8;

/// Tight per-session host audio freshness queue ceiling (8 × 20ms = 160ms max queued latency)
/// with head-drop semantics so stale audio can never accumulate multi-second lip-sync drift.
pub(crate) const HOST_AUDIO_QUEUE_CAPACITY: usize = 8;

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

pub(crate) struct FastInputQueueShared {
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

// ============================================================================
// Head-Dropping Host Audio Freshness Queue (`AudioFreshQueue`)
// ============================================================================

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

pub(crate) struct AudioFreshSender {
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

pub(crate) struct AudioFreshPermit<'a> {
    sender: &'a AudioFreshSender,
}

impl AudioFreshSender {
    /// Checks queue liveness BEFORE the caller copies FFI audio bytes into a `Bytes` buffer.
    #[inline]
    pub(crate) fn try_reserve(&self) -> Result<AudioFreshPermit<'_>, ()> {
        if self.shared.receiver_closed.load(Ordering::Acquire) {
            return Err(());
        }
        Ok(AudioFreshPermit { sender: self })
    }

    #[cfg(test)]
    pub(crate) fn dropped_stale_count(&self) -> u64 {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_stale
    }
}

impl AudioFreshPermit<'_> {
    pub(crate) fn send(self, item: (AudioFrameHeader, Bytes)) -> bool {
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

pub(crate) struct AudioFreshReceiver {
    shared: Arc<AudioFreshQueueShared>,
}

impl AudioFreshReceiver {
    pub(crate) async fn recv(&mut self) -> Option<(AudioFrameHeader, Bytes)> {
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
    pub(crate) fn try_recv(&mut self) -> Option<(AudioFrameHeader, Bytes)> {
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

pub(crate) fn audio_fresh_channel(capacity: usize) -> (AudioFreshSender, AudioFreshReceiver) {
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

#[cfg(test)]
mod tests {
    use super::{
        FAST_INPUT_RELIABLE_RESERVE, HOST_AUDIO_QUEUE_CAPACITY, HOST_VIDEO_QUEUE_CAPACITY,
        audio_fresh_channel, enqueue_fast_input, fast_input_channel,
    };
    use bytes::Bytes;
    use std::time::Duration;
    use vela_protocol::{
        AudioCodec, AudioFrameHeader, FastInputOp, FastInputPacket, POINTER_DELTA_FLAG_CUMULATIVE,
        POINTER_DELTA_FLAG_RAW_RELATIVE,
    };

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
}
