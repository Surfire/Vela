//! Low-latency datagram media helpers: drop-oldest fresh audio channel, RFC 2198-style
//! adaptive 2x RED audio sender/receiver, K=6 reliable-edge `InputBundle` datagram state,
//! and gamepad/fast-input wire state tracking.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AUDIO_DATAGRAM_MAX_RED_FRAMES, AudioDatagram, AudioFrameHeader, AudioRedFrame, ControlMessage,
    CursorUpdateHeader, DatagramKind, FastInputOp, FastInputPacket, GAMEPAD_MAX_SLOTS,
    GamepadState, INPUT_BUNDLE_MAX_EDGES, InputAckDatagram, InputAckRumble, InputBundleDatagram,
    InputBundleEdge, InputBundleGamepadState, InputBundlePointerState, InputEdgePayload,
    InputEvent, MouseButton, POINTER_DELTA_FLAG_CUMULATIVE, POINTER_DELTA_FLAG_RAW_RELATIVE,
    PointerDeltaCumTracker, RTC_MAX_DATAGRAM_BYTES,
};

pub(crate) fn is_newer_dgram_seq(seq: u32, last: Option<u32>) -> bool {
    match last {
        None => true,
        Some(prev) => {
            let diff = seq.wrapping_sub(prev);
            diff != 0 && diff < (u32::MAX / 2)
        }
    }
}

pub(crate) fn is_newer_u16_seq(candidate: u16, current: u16) -> bool {
    if candidate == 0 {
        return false;
    }
    if current == 0 {
        return true;
    }
    let diff = candidate.wrapping_sub(current);
    diff != 0 && diff < 32_768
}

/// Reconciles a reliable `0x06` `CursorUpdate` header against the freshest received `0x16`
/// `CursorPosition` datagram `(ts, dx, dy, decho)` so neither a retransmitted PNG sprite packet
/// nor a delayed `0x06` settle anchor can pull the cursor backward over a fresher `0x16` update:
/// - `!hdr.visible`: strictly authoritative and clears `pos_guard`.
/// - `elapsed > 1,500ms`: `pos_guard` expired; accept `hdr` and clear `pos_guard`.
/// - `has_png`: if the sprite carries a strictly newer `input_echo_seq` trailer than live `0x16`,
///   trust the sprite directly; otherwise preserve live `0x16` coords without downgrading echo.
/// - `!has_png && is_settle`: explicit `META_FLAG_SETTLE` anchors (e.g. 25ms settle) are accepted
///   cleanly unless live `0x16` carries a strictly newer `input_echo_seq`.
/// - `!has_png && !is_settle` (legacy v0.8.x peers): preserve live `0x16` whenever `decho` is
///   monotonically newer than `hdr.input_echo_seq` OR `< 45ms` has elapsed.
pub(crate) fn reconcile_reliable_cursor_with_datagram(
    hdr: &mut CursorUpdateHeader,
    has_png: bool,
    is_settle: bool,
    pos_guard: &mut Option<(Instant, f32, f32, u16)>,
    now: Instant,
) {
    if !hdr.visible {
        *pos_guard = None;
        return;
    }
    let Some((ts, dx, dy, decho)) = *pos_guard else {
        return;
    };
    let elapsed = now.saturating_duration_since(ts);
    if elapsed > Duration::from_millis(1_500) {
        *pos_guard = None;
        return;
    }
    if has_png {
        let sprite_is_newer =
            hdr.input_echo_seq != 0 && decho != 0 && is_newer_u16_seq(hdr.input_echo_seq, decho);
        if sprite_is_newer {
            *pos_guard = None;
        } else {
            hdr.x_norm = dx;
            hdr.y_norm = dy;
            if decho != 0
                && (hdr.input_echo_seq == 0 || is_newer_u16_seq(decho, hdr.input_echo_seq))
            {
                hdr.input_echo_seq = decho;
            }
        }
    } else if is_settle {
        if decho != 0 && hdr.input_echo_seq != 0 && is_newer_u16_seq(decho, hdr.input_echo_seq) {
            hdr.x_norm = dx;
            hdr.y_norm = dy;
            hdr.input_echo_seq = decho;
        } else {
            *pos_guard = None;
        }
    } else if is_newer_u16_seq(decho, hdr.input_echo_seq) || elapsed < Duration::from_millis(45) {
        hdr.x_norm = dx;
        hdr.y_norm = dy;
        if is_newer_u16_seq(decho, hdr.input_echo_seq) {
            hdr.input_echo_seq = decho;
        }
    } else {
        *pos_guard = None;
    }
}

/// Steady-state bounded Host -> Client audio queue depth (`8 * 20ms = 160ms`).
/// Whenever a stalled consumer lets queued packets age past `AUDIO_RX_STALE_DROP_AGE`, oldest
/// stale packets are evicted so playback never accumulates >160ms of transport backlog.
pub(crate) const MAX_AUDIO_RX_QUEUE_PACKETS: usize = 8;
/// Short-burst headroom (`12` packets) for instantaneous loopback/QUIC bursts (`< 40ms` old)
/// before hard-capping by dropping oldest packets.
pub(crate) const MAX_AUDIO_RX_BURST_PACKETS: usize = 12;
const AUDIO_RX_STALE_DROP_AGE: Duration = Duration::from_millis(40);

/// Decorrelated retransmit delay (`5ms`) for unacked `0x1B InputBundle` discrete edges.
pub(crate) const INPUT_BUNDLE_DECORRELATED_DELAY: Duration = Duration::from_millis(5);

struct AudioFreshQueueInner {
    queue: VecDeque<(Instant, AudioFrameHeader, Bytes)>,
    closed: bool,
    dropped_stale: u64,
}

struct AudioFreshShared {
    inner: std::sync::Mutex<AudioFreshQueueInner>,
    notify: Notify,
    sender_count: AtomicUsize,
    steady_capacity: usize,
    burst_capacity: usize,
}

pub(crate) struct AudioFreshSender {
    shared: Arc<AudioFreshShared>,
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
            {
                let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.closed = true;
            }
            self.shared.notify.notify_waiters();
        }
    }
}

impl AudioFreshSender {
    pub(crate) fn is_closed(&self) -> bool {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    pub(crate) fn send_fresh(&self, item: (AudioFrameHeader, Bytes)) -> Result<(), ()> {
        self.send_fresh_at(item, Instant::now())
    }

    pub(crate) fn send_fresh_at(
        &self,
        item: (AudioFrameHeader, Bytes),
        now: Instant,
    ) -> Result<(), ()> {
        {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                return Err(());
            }
            while inner.queue.len() >= self.shared.burst_capacity {
                inner.queue.pop_front();
                inner.dropped_stale = inner.dropped_stale.saturating_add(1);
            }
            while inner.queue.len() >= self.shared.steady_capacity {
                let oldest_stale = inner.queue.front().is_some_and(|(enqueued_at, _, _)| {
                    now.saturating_duration_since(*enqueued_at) >= AUDIO_RX_STALE_DROP_AGE
                });
                if !oldest_stale {
                    break;
                }
                inner.queue.pop_front();
                inner.dropped_stale = inner.dropped_stale.saturating_add(1);
            }
            inner.queue.push_back((now, item.0, item.1));
        }
        self.shared.notify.notify_one();
        Ok(())
    }
}

pub(crate) struct AudioFreshReceiver {
    shared: Arc<AudioFreshShared>,
}

impl Drop for AudioFreshReceiver {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.closed = true;
        inner.queue.clear();
    }
}

impl AudioFreshReceiver {
    pub(crate) fn try_recv(&self) -> Result<(AudioFrameHeader, Bytes), mpsc::error::TryRecvError> {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, header, payload)) = inner.queue.pop_front() {
            Ok((header, payload))
        } else if inner.closed {
            Err(mpsc::error::TryRecvError::Disconnected)
        } else {
            Err(mpsc::error::TryRecvError::Empty)
        }
    }

    /// Cancel-safe & lost-wakeup-free async receive (`enable()` before lock).
    pub(crate) async fn recv(&self) -> Option<(AudioFrameHeader, Bytes)> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, header, payload)) = inner.queue.pop_front() {
                    return Some((header, payload));
                }
                if inner.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn dropped_stale(&self) -> u64 {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_stale
    }
}

pub(crate) fn audio_fresh_channel() -> (AudioFreshSender, AudioFreshReceiver) {
    let steady = MAX_AUDIO_RX_QUEUE_PACKETS.max(1);
    let burst = MAX_AUDIO_RX_BURST_PACKETS.max(steady);
    let shared = Arc::new(AudioFreshShared {
        inner: std::sync::Mutex::new(AudioFreshQueueInner {
            queue: VecDeque::with_capacity(burst),
            closed: false,
            dropped_stale: 0,
        }),
        notify: Notify::new(),
        sender_count: AtomicUsize::new(1),
        steady_capacity: steady,
        burst_capacity: burst,
    });
    (
        AudioFreshSender {
            shared: shared.clone(),
        },
        AudioFreshReceiver { shared },
    )
}

/// Sender-side 2-frame history ring building adaptive `0x`/`1x`/`2x` RED `AudioDatagram`s
/// (`0x19` / `0x1A`) strictly bounded to `<= RTC_MAX_DATAGRAM_BYTES` (`1080 B`).
#[derive(Debug, Default)]
pub(crate) struct AudioRedSenderState {
    history: VecDeque<(AudioFrameHeader, Bytes)>,
}

impl AudioRedSenderState {
    pub(crate) fn select_red_count(loss_rate: f64, mean_burst_len: f64) -> usize {
        if !loss_rate.is_finite() {
            return 0;
        }
        if loss_rate > 0.03
            || (mean_burst_len.is_finite() && mean_burst_len > 1.5 && loss_rate > 0.0)
        {
            2
        } else if loss_rate >= 0.005 {
            1
        } else {
            0
        }
    }

    pub(crate) fn build_datagram(
        &mut self,
        kind: DatagramKind,
        header: AudioFrameHeader,
        payload: Bytes,
        loss_rate: f64,
        mean_burst_len: f64,
        max_wire_bytes: usize,
    ) -> Result<AudioDatagram, vela_protocol::ProtocolError> {
        let cap = max_wire_bytes.min(RTC_MAX_DATAGRAM_BYTES);
        let desired_red =
            Self::select_red_count(loss_rate, mean_burst_len).min(AUDIO_DATAGRAM_MAX_RED_FRAMES);
        let mut wire_len = AudioDatagram::FIXED_HEADER_LEN.saturating_add(payload.len());
        let mut red_frames = Vec::with_capacity(desired_red);

        // Attach newest prior frames first (`seq-1`, then `seq-2`) and drop oldest RED copy
        // automatically whenever combined wire length would exceed `<= 1080 B` (or peer max).
        for (prev_hdr, prev_payload) in self.history.iter().rev() {
            if red_frames.len() >= desired_red {
                break;
            }
            if prev_hdr.sample_rate != header.sample_rate
                || prev_hdr.channels != header.channels
                || prev_hdr.codec != header.codec
                || prev_payload.is_empty()
            {
                continue;
            }
            let diff = header.seq.wrapping_sub(prev_hdr.seq);
            let Ok(seq_offset) = u8::try_from(diff) else {
                continue;
            };
            if seq_offset == 0
                || red_frames
                    .iter()
                    .any(|r: &AudioRedFrame| r.seq_offset == seq_offset)
            {
                continue;
            }
            let added = AudioRedFrame::HEADER_WIRE_LEN.saturating_add(prev_payload.len());
            if wire_len.saturating_add(added) > cap {
                continue;
            }
            let pts_delta_us = header
                .pts_us
                .saturating_sub(prev_hdr.pts_us)
                .min(u64::from(u32::MAX)) as u32;
            red_frames.push(AudioRedFrame {
                seq_offset,
                pts_delta_us,
                payload: prev_payload.clone(),
            });
            wire_len = wire_len.saturating_add(added);
        }

        if self.history.len() >= AUDIO_DATAGRAM_MAX_RED_FRAMES {
            self.history.pop_front();
        }
        self.history.push_back((header, payload.clone()));

        let dg = AudioDatagram {
            kind,
            primary_seq: header.seq,
            pts_us: header.pts_us,
            sample_rate: header.sample_rate,
            channels: header.channels,
            codec: header.codec,
            primary_payload: payload,
            red_frames,
        };
        dg.validate()?;
        Ok(dg)
    }
}

/// Receiver-side `0x19` / `0x1A` RED deduplicator and in-order gap recoverer.
#[derive(Debug, Default)]
pub(crate) struct AudioRedReceiverState {
    highest_delivered_seq: Option<u32>,
    last_received_at: Option<Instant>,
}

impl AudioRedReceiverState {
    pub(crate) fn on_datagram(
        &mut self,
        dg: AudioDatagram,
        now: Instant,
    ) -> Vec<(AudioFrameHeader, Bytes)> {
        if self
            .last_received_at
            .is_some_and(|prev| now.saturating_duration_since(prev) > Duration::from_secs(2))
        {
            self.highest_delivered_seq = None;
        }
        self.last_received_at = Some(now);

        if let Some(highest) = self.highest_delivered_seq {
            let primary_delta = dg.primary_seq.wrapping_sub(highest) as i32;
            if primary_delta < -1000 {
                // Capture pipeline restarted sequence numbering from 0/1.
                self.highest_delivered_seq = None;
            }
        }

        // Order candidates oldest-to-newest: largest `seq_offset` first, primary frame last.
        let mut candidates: Vec<(u8, AudioFrameHeader, Bytes)> =
            Vec::with_capacity(1 + dg.red_frames.len());
        for red in &dg.red_frames {
            candidates.push((red.seq_offset, dg.red_header(red), red.payload.clone()));
        }
        candidates.sort_unstable_by_key(|b| std::cmp::Reverse(b.0));
        let primary_hdr = dg.primary_header();
        candidates.push((0, primary_hdr, dg.primary_payload));

        let mut delivered = Vec::with_capacity(candidates.len());
        for (_, hdr, payload) in candidates {
            let is_new = match self.highest_delivered_seq {
                None => true,
                Some(highest) => (hdr.seq.wrapping_sub(highest) as i32) > 0,
            };
            if is_new {
                self.highest_delivered_seq = Some(hdr.seq);
                delivered.push((hdr, payload));
            }
        }
        delivered
    }
}

/// Sender-side K=6 unacked edge ring for `0x1B InputBundle` with 1x immediate + 1x decorrelated
/// 5ms delivery retired on `0x1C InputAck`.
#[derive(Debug)]
pub(crate) struct InputBundleTxState {
    next_bundle_seq: u32,
    next_edge_seq: u32,
    button_mask: u8,
    unacked_edges: VecDeque<InputBundleEdge>,
    last_pointer_state: Option<InputBundlePointerState>,
    last_gamepad_state: Option<InputBundleGamepadState>,
    retransmit_deadline: Option<Instant>,
}

impl Default for InputBundleTxState {
    fn default() -> Self {
        Self {
            next_bundle_seq: 1,
            next_edge_seq: 1,
            button_mask: 0,
            unacked_edges: VecDeque::with_capacity(INPUT_BUNDLE_MAX_EDGES),
            last_pointer_state: None,
            last_gamepad_state: None,
            retransmit_deadline: None,
        }
    }
}

impl InputBundleTxState {
    pub(crate) fn try_push_edge_and_build(
        &mut self,
        mut edge: InputBundleEdge,
        pointer_state: Option<InputBundlePointerState>,
        gamepad_state: Option<InputBundleGamepadState>,
        ack_feedback_seq: u16,
        now: Instant,
        max_wire_bytes: usize,
    ) -> Option<InputBundleDatagram> {
        let cap = max_wire_bytes.min(RTC_MAX_DATAGRAM_BYTES);
        let next_edge_seq_candidate = if edge.edge_seq == 0 {
            edge.edge_seq = self.next_edge_seq;
            self.next_edge_seq.wrapping_add(1).max(1)
        } else if (edge.edge_seq.wrapping_sub(self.next_edge_seq) as i32) >= 0 {
            edge.edge_seq.wrapping_add(1).max(1)
        } else {
            self.next_edge_seq
        };
        let next_pointer = pointer_state.or(self.last_pointer_state);
        let next_gamepad = gamepad_state.or(self.last_gamepad_state);
        let mut next_edges: Vec<InputBundleEdge> =
            Vec::with_capacity(self.unacked_edges.len().min(INPUT_BUNDLE_MAX_EDGES - 1) + 1);
        let skip = self
            .unacked_edges
            .len()
            .saturating_sub(INPUT_BUNDLE_MAX_EDGES - 1);
        next_edges.extend(self.unacked_edges.iter().skip(skip).copied());
        next_edges.push(edge);

        let mut next_button_mask = self.button_mask;
        if let InputEdgePayload::PointerButton { button, down, .. } = edge.payload {
            let bit = match button {
                MouseButton::Left => 0x01,
                MouseButton::Right => 0x02,
                MouseButton::Middle => 0x04,
            };
            if down {
                next_button_mask |= bit;
            } else {
                next_button_mask &= !bit;
            }
        }

        let bundle = InputBundleDatagram {
            bundle_seq: self.next_bundle_seq,
            ack_feedback_seq,
            button_mask: next_button_mask,
            pointer_raw_relative: false,
            pointer_state: next_pointer,
            gamepad_state: next_gamepad,
            edges: next_edges,
        };
        if bundle.wire_len() > cap || bundle.validate().is_err() {
            return None;
        }

        self.next_bundle_seq = self.next_bundle_seq.wrapping_add(1).max(1);
        self.next_edge_seq = next_edge_seq_candidate;
        self.button_mask = next_button_mask;
        self.last_pointer_state = next_pointer;
        self.last_gamepad_state = next_gamepad;
        while self.unacked_edges.len() >= INPUT_BUNDLE_MAX_EDGES {
            self.unacked_edges.pop_front();
        }
        self.unacked_edges.push_back(edge);
        self.retransmit_deadline = Some(now + INPUT_BUNDLE_DECORRELATED_DELAY);
        Some(bundle)
    }

    #[cfg(test)]
    pub(crate) fn push_edge_and_build(
        &mut self,
        edge: InputBundleEdge,
        pointer_state: Option<InputBundlePointerState>,
        gamepad_state: Option<InputBundleGamepadState>,
        ack_feedback_seq: u16,
        now: Instant,
    ) -> InputBundleDatagram {
        self.try_push_edge_and_build(
            edge,
            pointer_state,
            gamepad_state,
            ack_feedback_seq,
            now,
            RTC_MAX_DATAGRAM_BYTES,
        )
        .expect("input bundle within 1080B cap")
    }

    pub(crate) fn build_decorrelated_if_due(
        &mut self,
        now: Instant,
        ack_feedback_seq: u16,
    ) -> Option<InputBundleDatagram> {
        let deadline = self.retransmit_deadline?;
        if now < deadline {
            return None;
        }
        self.retransmit_deadline = None;
        if self.unacked_edges.is_empty() {
            return None;
        }
        Some(self.build_current_bundle(ack_feedback_seq))
    }

    fn build_current_bundle(&mut self, ack_feedback_seq: u16) -> InputBundleDatagram {
        let bundle_seq = self.next_bundle_seq;
        self.next_bundle_seq = self.next_bundle_seq.wrapping_add(1).max(1);
        InputBundleDatagram {
            bundle_seq,
            ack_feedback_seq,
            button_mask: self.button_mask,
            pointer_raw_relative: false,
            pointer_state: self.last_pointer_state,
            gamepad_state: self.last_gamepad_state,
            edges: self.unacked_edges.iter().copied().collect(),
        }
    }

    pub(crate) fn on_ack(&mut self, ack: &InputAckDatagram) {
        self.unacked_edges.retain(|edge| {
            let diff = edge.edge_seq.wrapping_sub(ack.ack_edge_seq) as i32;
            if diff <= 0 {
                return false;
            }
            // Bit `i` (0..=15) of `selective_ack_bitmap` represents `ack_edge_seq + 2 + i`
            // (`diff in 2..=17`), because `ack_edge_seq + 1` (`diff == 1`) is the missing hole.
            if (2..=17).contains(&diff)
                && (ack.selective_ack_bitmap & (1u16 << ((diff - 2) as u32))) != 0
            {
                return false;
            }
            true
        });
        if self.unacked_edges.is_empty() {
            self.retransmit_deadline = None;
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.retransmit_deadline
    }

    #[cfg(test)]
    pub(crate) fn unacked_len(&self) -> usize {
        self.unacked_edges.len()
    }

    #[cfg(test)]
    pub(crate) fn unacked_edge_seqs(&self) -> Vec<u32> {
        self.unacked_edges.iter().map(|e| e.edge_seq).collect()
    }
}

/// Receiver-side `0x1B InputBundle` deduplicator tracking contiguous `ack_edge_seq`, 16-bit
/// `selective_ack_bitmap` (bit `i` = `ack_edge_seq + 2 + i` for `diff in 2..=17`), and latest
/// pointer/gamepad bundle ordering.
#[derive(Debug, Default)]
pub(crate) struct InputBundleRxState {
    contiguous_edge_seq: Option<u32>,
    selective_ack_bitmap: u16,
    last_bundle_seq: Option<u32>,
    last_echo_seq: u16,
    last_cum_dx: f32,
    last_cum_dy: f32,
    have_cum_baseline: bool,
}

impl InputBundleRxState {
    fn mark_edge_if_new(&mut self, seq: u32) -> bool {
        let Some(mut contig) = self.contiguous_edge_seq else {
            self.contiguous_edge_seq = Some(seq);
            self.selective_ack_bitmap = 0;
            return true;
        };
        let diff = seq.wrapping_sub(contig) as i32;
        if diff <= 0 {
            return false;
        }
        if diff == 1 {
            contig = contig.wrapping_add(1);
            while (self.selective_ack_bitmap & 1) != 0 {
                self.selective_ack_bitmap >>= 1;
                contig = contig.wrapping_add(1);
            }
            self.selective_ack_bitmap >>= 1;
            self.contiguous_edge_seq = Some(contig);
            return true;
        }
        if diff <= 17 {
            let bit = 1u16 << ((diff - 2) as u32);
            if (self.selective_ack_bitmap & bit) != 0 {
                return false;
            }
            self.selective_ack_bitmap |= bit;
            return true;
        }
        // Large forward jump: advance contiguous watermark cleanly.
        self.contiguous_edge_seq = Some(seq);
        self.selective_ack_bitmap = 0;
        true
    }

    pub(crate) fn ack_snapshot(&self, rumble: Option<InputAckRumble>) -> InputAckDatagram {
        InputAckDatagram {
            ack_edge_seq: self.contiguous_edge_seq.unwrap_or(0),
            selective_ack_bitmap: self.selective_ack_bitmap,
            echo_seq: self.last_echo_seq,
            rumble,
        }
    }

    pub(crate) fn on_bundle(
        &mut self,
        bundle: InputBundleDatagram,
    ) -> (
        Vec<(FastInputPacket, bool)>,
        Vec<ControlMessage>,
        Option<InputAckDatagram>,
    ) {
        let mut fast_pkts = Vec::new();
        let mut controls = Vec::new();

        let bundle_is_newer = is_newer_dgram_seq(bundle.bundle_seq, self.last_bundle_seq);
        if bundle_is_newer {
            self.last_bundle_seq = Some(bundle.bundle_seq);
            if let Some(p) = bundle.pointer_state {
                if p.input_seq != 0 {
                    self.last_echo_seq = p.input_seq;
                }
                if bundle.pointer_raw_relative || p.cum_dx != 0.0 || p.cum_dy != 0.0 {
                    let (dx, dy) = if self.have_cum_baseline {
                        (p.cum_dx - self.last_cum_dx, p.cum_dy - self.last_cum_dy)
                    } else {
                        (p.cum_dx, p.cum_dy)
                    };
                    self.last_cum_dx = p.cum_dx;
                    self.last_cum_dy = p.cum_dy;
                    self.have_cum_baseline = true;
                    let mut flags = POINTER_DELTA_FLAG_CUMULATIVE;
                    if bundle.pointer_raw_relative {
                        flags |= POINTER_DELTA_FLAG_RAW_RELATIVE;
                    }
                    fast_pkts.push((
                        FastInputPacket {
                            op: FastInputOp::PointerDelta as u8,
                            flags,
                            aux: p.input_seq,
                            f0: dx,
                            f1: dy,
                            f2: p.cum_dx,
                            f3: p.cum_dy,
                            f4: 0.0,
                        },
                        false,
                    ));
                } else {
                    fast_pkts.push((
                        FastInputPacket {
                            op: FastInputOp::PointerMove as u8,
                            flags: 0,
                            aux: p.input_seq,
                            f0: p.x_norm,
                            f1: p.y_norm,
                            f2: 0.0,
                            f3: 0.0,
                            f4: 0.0,
                        },
                        false,
                    ));
                }
            }
            if let Some(gp) = bundle.gamepad_state {
                fast_pkts.push((gp.to_gamepad_state().to_fast_packet(false), false));
            }
        }

        let has_edges = !bundle.edges.is_empty();
        let mut sorted_edges = bundle.edges;
        if sorted_edges.len() > 1 {
            sorted_edges.sort_by(|a, b| (a.edge_seq.wrapping_sub(b.edge_seq) as i32).cmp(&0));
        }
        for edge in sorted_edges {
            if !self.mark_edge_if_new(edge.edge_seq) {
                continue;
            }
            match edge.payload {
                InputEdgePayload::PointerButton {
                    button,
                    down,
                    use_current_pos,
                    x_norm,
                    y_norm,
                } => {
                    controls.push(ControlMessage::Input(InputEvent::PointerButton {
                        x_norm,
                        y_norm,
                        button,
                        down,
                        use_current_pos,
                    }));
                }
                InputEdgePayload::Key {
                    mac_keycode,
                    modifiers,
                    down,
                } => {
                    controls.push(ControlMessage::Input(InputEvent::Key {
                        mac_keycode,
                        modifiers,
                        down,
                    }));
                }
                InputEdgePayload::Scroll {
                    x_norm,
                    y_norm,
                    dx,
                    dy,
                    phase,
                } => {
                    controls.push(ControlMessage::Input(InputEvent::Scroll {
                        x_norm,
                        y_norm,
                        dx,
                        dy,
                        phase,
                    }));
                }
                InputEdgePayload::GamepadEdge {
                    slot,
                    buttons,
                    lt,
                    rt,
                    neutral_reset,
                } => {
                    let mut gp = bundle
                        .gamepad_state
                        .filter(|s| s.slot == slot && !neutral_reset)
                        .map(|s| s.to_gamepad_state())
                        .unwrap_or(GamepadState {
                            slot,
                            ..Default::default()
                        });
                    gp.slot = slot;
                    gp.buttons = buttons;
                    gp.lt = lt;
                    gp.rt = rt;
                    if neutral_reset {
                        gp.lx = 0.0;
                        gp.ly = 0.0;
                        gp.rx = 0.0;
                        gp.ry = 0.0;
                    }
                    fast_pkts.push((gp.to_fast_packet(true), true));
                }
            }
        }

        let ack = has_edges.then(|| self.ack_snapshot(None));
        (fast_pkts, controls, ack)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct GamepadRxGenState {
    /// Unwrapped monotonic generation of the latest reliable `0x05` packet received (`0` before any).
    reliable_gen: u64,
    /// Unwrapped monotonic generation of the latest emitted gamepad packet (`0` before any).
    applied_gen: u64,
}

impl GamepadRxGenState {
    /// Evaluates cross-channel generation fencing for a `FastInputOp::GamepadState` packet.
    ///
    /// - Reliable `0x05`: advances unwrapped `reliable_gen`; drops if already applied speculatively
    ///   via `0x15` (`reliable_gen <= applied_gen`) so a delayed retransmission can never duplicate
    ///   an edge or overwrite fresher `0x15` analog stick motion; preserves `step == 0` fallback
    ///   analog packets when datagrams are unavailable (`reliable_gen == applied_gen`).
    /// - Unreliable `0x15`: accepts steady analog updates at the currently applied generation
    ///   (`diff == 0 && applied_gen > 0`) OR a contiguous single-step speculative edge (`diff == 1`
    ///   with lead `< 14`) so 5G `0x05` HOL stalls cannot delay button presses/releases while
    ///   non-contiguous jumps (e.g. dropped `A Down` followed by `A Up`) wait for reliable `0x05`
    ///   and 4-bit wraparound aliasing is structurally impossible.
    pub(crate) fn accept(&mut self, pkt_gen: u8, via_reliable_stream: bool) -> bool {
        if via_reliable_stream {
            let step = pkt_gen.wrapping_sub((self.reliable_gen & 0x0F) as u8) & 0x0F;
            if step == 0 {
                return self.reliable_gen >= self.applied_gen;
            }
            self.reliable_gen = self.reliable_gen.saturating_add(u64::from(step));
            if self.reliable_gen <= self.applied_gen {
                return false;
            }
            self.applied_gen = self.reliable_gen;
            true
        } else {
            let diff = pkt_gen.wrapping_sub((self.applied_gen & 0x0F) as u8) & 0x0F;
            if diff == 0 && self.applied_gen > 0 {
                true
            } else if diff == 1 && self.applied_gen.saturating_sub(self.reliable_gen) < 14 {
                self.applied_gen = self.applied_gen.saturating_add(1);
                true
            } else {
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LastGamepadWireState {
    pub(crate) buttons: u16,
    pub(crate) lx: f32,
    pub(crate) ly: f32,
    pub(crate) rx: f32,
    pub(crate) ry: f32,
    pub(crate) lt: u8,
    pub(crate) rt: u8,
    pub(crate) gen_val: u8,
}

impl LastGamepadWireState {
    pub(crate) fn analog_returned_to_zero(
        &self,
        lx: f32,
        ly: f32,
        rx: f32,
        ry: f32,
        lt: u8,
        rt: u8,
    ) -> bool {
        (self.lx != 0.0 && lx == 0.0)
            || (self.ly != 0.0 && ly == 0.0)
            || (self.rx != 0.0 && rx == 0.0)
            || (self.ry != 0.0 && ry == 0.0)
            || (self.lt != 0 && lt == 0)
            || (self.rt != 0 && rt == 0)
    }
}

pub(crate) struct FastInputRxState {
    pub(crate) rx: mpsc::Receiver<(FastInputPacket, bool)>,
    pub(crate) gamepad_gen_state: [GamepadRxGenState; GAMEPAD_MAX_SLOTS as usize],
    pub(crate) pointer_delta_tracker: PointerDeltaCumTracker,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VelaServer, connect_race};
    use vela_protocol::{AudioCodec, FastInputDatagram, GAMEPAD_FLAG_GEN_MASK, encode_gamepad_gen};

    #[test]
    fn datagram_sequence_filter_rejects_stale_and_handles_wraparound() {
        assert!(is_newer_dgram_seq(1, None));
        assert!(is_newer_dgram_seq(2, Some(1)));
        assert!(!is_newer_dgram_seq(1, Some(1)));
        assert!(!is_newer_dgram_seq(1, Some(2)));
        assert!(is_newer_dgram_seq(0, Some(u32::MAX)));
        assert!(!is_newer_dgram_seq(u32::MAX, Some(0)));
    }

    #[test]
    fn wave1b_audio_red_adaptive_sizing_1080b_trim_and_inorder_gap_recovery() {
        let mut tx = AudioRedSenderState::default();
        let mut rx = AudioRedReceiverState::default();
        let t0 = Instant::now();
        let hdr = |seq: u32| AudioFrameHeader {
            seq,
            pts_us: u64::from(seq) * 20_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };

        // 0% loss -> 0x RED.
        let dg1 = tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(1),
                Bytes::from(vec![0x11; 160]),
                0.0,
                1.0,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        assert_eq!(dg1.red_frames.len(), 0);
        let out1 = rx.on_datagram(dg1, t0);
        assert_eq!(out1.len(), 1);
        assert_eq!(out1[0].0.seq, 1);

        // 1% loss -> 1x RED carrying seq=1.
        let dg2 = tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(2),
                Bytes::from(vec![0x22; 160]),
                0.01,
                1.0,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        assert_eq!(dg2.red_frames.len(), 1);
        assert_eq!(dg2.red_frames[0].seq_offset, 1);

        // Drop dg2! Build dg3 at 4% loss -> 2x RED carrying seq=2 and seq=1.
        let dg3 = tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(3),
                Bytes::from(vec![0x33; 160]),
                0.04,
                1.0,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        assert_eq!(dg3.red_frames.len(), 2);
        let out3 = rx.on_datagram(dg3, t0 + Duration::from_millis(40));
        // seq=1 was already delivered; seq=2 MUST be recovered BEFORE seq=3 in exact order!
        assert_eq!(out3.len(), 2);
        assert_eq!(out3[0].0.seq, 2);
        assert_eq!(out3[0].1.as_ref(), &[0x22; 160]);
        assert_eq!(out3[1].0.seq, 3);
        assert_eq!(out3[1].1.as_ref(), &[0x33; 160]);

        // Late arrival of dropped dg2 is deduplicated cleanly.
        assert!(
            rx.on_datagram(dg2, t0 + Duration::from_millis(60))
                .is_empty()
        );

        // Oversized combined RED (> 1080 B) automatically drops oldest RED copy to obey <= 1080 B.
        let mut big_tx = AudioRedSenderState::default();
        let _ = big_tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(10),
                Bytes::from(vec![0xAA; 500]),
                0.05,
                2.5,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        let _ = big_tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(11),
                Bytes::from(vec![0xBB; 500]),
                0.05,
                2.5,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        let dg12 = big_tx
            .build_datagram(
                DatagramKind::AudioFrame,
                hdr(12),
                Bytes::from(vec![0xCC; 500]),
                0.05,
                2.5,
                RTC_MAX_DATAGRAM_BYTES,
            )
            .unwrap();
        assert!(dg12.wire_len() <= RTC_MAX_DATAGRAM_BYTES);
        assert_eq!(
            dg12.red_frames.len(),
            1,
            "oldest RED frame must be dropped when 2x RED exceeds 1080B cap"
        );
        assert_eq!(dg12.red_frames[0].seq_offset, 1);

        // Bounded capacity-12 audio freshness channel head-drops oldest frames cleanly.
        let (fresh_tx, fresh_rx) = audio_fresh_channel();
        for seq in 1..=20u32 {
            fresh_tx
                .send_fresh((hdr(seq), Bytes::from_static(b"opus")))
                .unwrap();
        }
        let mut drained = Vec::new();
        while let Ok((h, _)) = fresh_rx.try_recv() {
            drained.push(h.seq);
        }
        assert_eq!(drained, (9..=20u32).collect::<Vec<_>>());
    }

    #[test]
    fn wave1b_input_bundle_k6_ring_ack_retirement_and_selective_dedup() {
        let t0 = Instant::now();
        let mut tx = InputBundleTxState::default();
        let mut rx = InputBundleRxState::default();

        for i in 1..=8u32 {
            let b = tx.push_edge_and_build(
                InputBundleEdge {
                    edge_seq: i,
                    payload: InputEdgePayload::Key {
                        mac_keycode: i as u16,
                        modifiers: 0,
                        down: true,
                    },
                },
                None,
                None,
                0,
                t0 + Duration::from_millis(u64::from(i)),
            );
            assert!(b.edges.len() <= INPUT_BUNDLE_MAX_EDGES);
            assert!(b.wire_len() <= RTC_MAX_DATAGRAM_BYTES);
        }
        assert_eq!(tx.unacked_len(), INPUT_BUNDLE_MAX_EDGES);

        // Decorrelated 5ms copy fires once due, carrying K=6 edges.
        let due = tx
            .build_decorrelated_if_due(t0 + Duration::from_millis(20), 0)
            .expect("decorrelated copy due");
        assert_eq!(due.edges.len(), INPUT_BUNDLE_MAX_EDGES);
        assert!(
            tx.build_decorrelated_if_due(t0 + Duration::from_millis(25), 0)
                .is_none(),
            "decorrelated copy fires strictly 1x per edge"
        );

        // Deliver duplicate copy twice to receiver -> emits each edge strictly ONCE!
        let (_, ctrl_1, ack_1) = rx.on_bundle(due.clone());
        assert_eq!(ctrl_1.len(), INPUT_BUNDLE_MAX_EDGES);
        let ack = ack_1.expect("ack generated");
        assert_eq!(ack.ack_edge_seq, 8);
        let (_, ctrl_2, _) = rx.on_bundle(due);
        assert!(
            ctrl_2.is_empty(),
            "duplicate bundle edges must be deduplicated"
        );

        // Applying 0x1C ack retires all 6 edges cleanly.
        tx.on_ack(&ack);
        assert_eq!(tx.unacked_len(), 0);
        assert!(tx.next_deadline().is_none());
    }

    #[test]
    fn wave1b_input_bundle_selective_ack_bitmap_preserves_missing_hole_and_respects_mtu_cap() {
        let t0 = Instant::now();
        let mut tx = InputBundleTxState::default();
        let mut rx = InputBundleRxState::default();
        let key_edge = |seq: u32| InputBundleEdge {
            edge_seq: seq,
            payload: InputEdgePayload::Key {
                mac_keycode: seq as u16,
                modifiers: 0,
                down: true,
            },
        };

        // 1. Send edges 1, 2, 3 from TX.
        let b1 = tx.push_edge_and_build(key_edge(1), None, None, 0, t0);
        let b2 = tx.push_edge_and_build(key_edge(2), None, None, 0, t0 + Duration::from_millis(1));
        let b3_full =
            tx.push_edge_and_build(key_edge(3), None, None, 0, t0 + Duration::from_millis(2));
        assert_eq!(tx.unacked_edge_seqs(), vec![1, 2, 3]);

        // Deliver ONLY edge 1 (clean).
        let (_, c1, ack1) = rx.on_bundle(b1);
        assert_eq!(c1.len(), 1);
        let ack1 = ack1.unwrap();
        assert_eq!(ack1.ack_edge_seq, 1);
        assert_eq!(ack1.selective_ack_bitmap, 0);

        // Edge 2 is DROPPED; deliver ONLY edge 3 out-of-order (`diff = 2` -> bit 0 = 0x0001).
        let b3_only = InputBundleDatagram {
            edges: vec![key_edge(3)],
            ..b3_full
        };
        let (_, c3, ack3) = rx.on_bundle(b3_only);
        assert_eq!(c3.len(), 1);
        let ack3 = ack3.unwrap();
        assert_eq!(ack3.ack_edge_seq, 1);
        assert_eq!(
            ack3.selective_ack_bitmap, 0x0001,
            "bit 0 must encode ack_edge_seq + 2 (edge 3)"
        );

        // TX processes `ack3`: MUST retire 1 & 3 while KEEPING lost edge 2 unacked!
        tx.on_ack(&ack3);
        assert_eq!(
            tx.unacked_edge_seqs(),
            vec![2],
            "lost edge 2 (ack_edge_seq + 1) must NEVER be retired by bit 0 (edge 3)"
        );

        // Later arrival of edge 2 fills the hole: emits ONLY edge 2 (no dup 3), advances
        // `ack_edge_seq` to 3 with `selective_ack_bitmap == 0`, and retires edge 2 on TX!
        let (_, c2, ack2) = rx.on_bundle(b2);
        assert_eq!(c2.len(), 1);
        let ack2 = ack2.unwrap();
        assert_eq!(ack2.ack_edge_seq, 3);
        assert_eq!(ack2.selective_ack_bitmap, 0);
        tx.on_ack(&ack2);
        assert_eq!(tx.unacked_len(), 0);

        // 2. Verify top bit 15 (`diff = 17`: edge 20 when `contig = 3`) works end-to-end!
        let b20 = InputBundleDatagram {
            bundle_seq: 99,
            ack_feedback_seq: 0,
            button_mask: 0,
            pointer_raw_relative: false,
            pointer_state: None,
            gamepad_state: None,
            edges: vec![key_edge(20)],
        };
        let (_, c20, ack20) = rx.on_bundle(b20);
        assert_eq!(c20.len(), 1);
        let ack20 = ack20.unwrap();
        assert_eq!(ack20.ack_edge_seq, 3);
        assert_eq!(ack20.selective_ack_bitmap, 1u16 << 15);
        let _ = tx.push_edge_and_build(key_edge(4), None, None, 0, t0 + Duration::from_millis(5));
        let _ = tx.push_edge_and_build(key_edge(20), None, None, 0, t0 + Duration::from_millis(6));
        tx.on_ack(&ack20);
        assert_eq!(
            tx.unacked_edge_seqs(),
            vec![4],
            "bit 15 must retire edge 20 (diff=17) while keeping missing edge 4"
        );

        // 3. Hardening: `try_push_edge_and_build` returns None without mutating state when the
        //    bundle exceeds peer `max_datagram_size` (caller falls back cleanly to Stream 0).
        let before = tx.unacked_edge_seqs();
        assert!(
            tx.try_push_edge_and_build(
                key_edge(21),
                Some(InputBundlePointerState {
                    x_norm: 0.5,
                    y_norm: 0.5,
                    cum_dx: 0.0,
                    cum_dy: 0.0,
                    input_seq: 1,
                }),
                None,
                0,
                t0 + Duration::from_millis(7),
                32,
            )
            .is_none()
        );
        assert_eq!(
            tx.unacked_edge_seqs(),
            before,
            "rejected oversized bundle must not mutate unacked ring"
        );

        // 4. Wave 2 hardening: clamping `cap` with transient `datagram_send_buffer_space()`
        //    prevents mutating `unacked_edges` / `button_mask` when the datagram send buffer is
        //    transiently saturated (< bundle wire_len) prior to Stream-0 fallback.
        let max_dgram = 1200usize;
        let saturated_buffer_space = 20usize;
        let clamped_cap = max_dgram
            .min(RTC_MAX_DATAGRAM_BYTES)
            .min(saturated_buffer_space);
        let btn_edge = InputBundleEdge {
            edge_seq: 22,
            payload: InputEdgePayload::PointerButton {
                button: MouseButton::Left,
                down: true,
                use_current_pos: false,
                x_norm: 0.5,
                y_norm: 0.5,
            },
        };
        assert!(
            tx.try_push_edge_and_build(
                btn_edge,
                None,
                None,
                0,
                t0 + Duration::from_millis(8),
                clamped_cap
            )
            .is_none(),
            "saturated datagram buffer cap must reject bundle before mutating tx state"
        );
        assert_eq!(tx.unacked_edge_seqs(), before);
        assert_eq!(tx.button_mask, 0);
    }

    #[tokio::test]
    async fn gamepad_fast_input_steady_analog_datagram_and_reliable_button_edge_roundtrip() {
        use vela_protocol::{GAMEPAD_BTN_EAST, GAMEPAD_BTN_SOUTH, GamepadState};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<GamepadState>(16);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            for _ in 0..7 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("gamepad fast input timeout")
                    .expect("recv gamepad fast input");
                assert_eq!(pkt.op_kind().unwrap(), FastInputOp::GamepadState);
                let state = GamepadState::from_fast_packet(&pkt).expect("decode gamepad state");
                ack_tx.send(state).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 101 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. First packet for slot 0 -> reliable uni-stream (no prior button baseline)
        let s1 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.25,
            ly: 0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 10,
            rt: 200,
        };
        client
            .send_fast_input(s1.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "initial slot state must use reliable stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s1);

        // 2. Steady analog update on slot 0 (same buttons, reliable_edge=false) -> datagram
        let s2 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.75,
            ly: -0.5,
            rx: 0.125,
            ry: 0.25,
            lt: 30,
            rt: 240,
        };
        client
            .send_fast_input(s2.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "steady-button analog motion must use unreliable FastInputDatagram"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s2);

        // 3. First packet for slot 1 -> reliable uni-stream (independent per-slot cache)
        let s3 = GamepadState {
            slot: 1,
            buttons: 0,
            lx: -0.5,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s3.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "first packet on slot 1 must use reliable stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s3);

        // 4. Steady analog update on slot 1 -> datagram (slot 0 cache unaffected)
        let s4 = GamepadState {
            slot: 1,
            buttons: 0,
            lx: -0.75,
            ly: 0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 64,
        };
        client
            .send_fast_input(s4.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "steady-button analog update on slot 1 must use datagram"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s4);

        // 5. Button mask edge on slot 0 without GAMEPAD_FLAG_RELIABLE_EDGE -> reliable stream
        let s5 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.75,
            ly: -0.5,
            rx: 0.125,
            ry: 0.25,
            lt: 30,
            rt: 240,
        };
        client
            .send_fast_input(s5.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "button bitmask change must force reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s5);

        // 6. Explicit GAMEPAD_FLAG_RELIABLE_EDGE with unchanged buttons -> reliable stream
        let s6 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s6.to_fast_packet(true))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "GAMEPAD_FLAG_RELIABLE_EDGE must force reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s6);

        // 7. Full neutral release with GAMEPAD_FLAG_RELIABLE_EDGE -> reliable stream
        let s7 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s7.to_fast_packet(true))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq + 2);
        assert_eq!(ack_rx.recv().await.unwrap(), s7);

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn gamepad_analog_return_to_zero_auto_promotes_to_reliable_and_drops_stale_late_datagram()
    {
        use vela_protocol::GamepadState;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<GamepadState>(16);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            // Expect exactly 5 valid states (s1, s2, s3, s4, s5); the delayed stale s2 datagram
            // arriving between s4 and s5 MUST be dropped by generation fencing.
            for _ in 0..5 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("gamepad fast input timeout")
                    .expect("recv gamepad fast input");
                assert_eq!(
                    pkt.flags & GAMEPAD_FLAG_GEN_MASK,
                    0,
                    "transport generation bits must be stripped before returning to callers"
                );
                let state = GamepadState::from_fast_packet(&pkt).expect("decode gamepad state");
                ack_tx.send(state).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 103 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Initial non-zero deflection on slot 0 -> reliable stream (gen=1)
        let s1 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.8,
            ly: 0.6,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s1.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq);
        assert_eq!(ack_rx.recv().await.unwrap(), s1);

        // 2. Steady non-zero drag -> unreliable datagram (gen=1, dgram_seq + 1)
        let s2 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.9,
            ly: 0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s2.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq + 1);
        assert_eq!(ack_rx.recv().await.unwrap(), s2);

        // 3. Left stick releases to (0, 0) while RT is still held AND reliable_edge=false ->
        //    transport MUST auto-promote to reliable 0x05 uni-stream and bump gen (1 -> 2).
        let s3 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s3.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "stick return-to-zero must auto-promote to reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s3);

        // 4. RT trigger releases to 0 with reliable_edge=false -> MUST also auto-promote (gen 2 -> 3).
        let s4 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s4.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "trigger return-to-zero must auto-promote to reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s4);

        // 5. Inject a delayed cellular unreliable 0x15 datagram from stale gen=1 (`lx=0.9, ly=0.5`)
        //    with a fresh datagram sequence number AFTER the reliable neutral release (`gen=3`).
        let mut stale_pkt = s2.to_fast_packet(false);
        stale_pkt.flags |= encode_gamepad_gen(1);
        let stale_seq = {
            let mut seq_guard = client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let seq = *seq_guard;
            *seq_guard = seq.wrapping_add(1);
            seq
        };
        let stale_dg = FastInputDatagram {
            seq: stale_seq,
            packet: stale_pkt,
        };
        let mut wire = [0u8; FastInputDatagram::WIRE_LEN];
        stale_dg.encode(&mut wire);
        client
            .conn
            .send_datagram(Bytes::copy_from_slice(&wire))
            .expect("send simulated delayed cellular datagram");

        // Give the delayed datagram a brief window to arrive before sending the next real drag.
        tokio::time::sleep(Duration::from_millis(25)).await;

        // 6. Send a new valid post-release drag (`gen=3`) -> MUST be delivered immediately and
        //    must be the very next state received (proving the delayed stale datagram was dropped).
        let s5 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: -0.4,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s5.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            ack_rx.recv().await.unwrap(),
            s5,
            "delayed out-of-order non-zero datagram from prior generation must be dropped and never overwrite neutral release"
        );

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn pointer_delta_uses_reliable_uni_stream_while_pointer_move_uses_datagram() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<FastInputPacket>(8);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            for _ in 0..3 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("pointer fast input timeout")
                    .expect("recv pointer fast input");
                ack_tx.send(pkt).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 102 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Cumulative relative PointerDelta must stay on reliable 0x05 uni-stream
        let delta_a = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 0,
            f0: 12.5,
            f1: -8.25,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(delta_a).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "cumulative PointerDelta must not use unreliable FastInputDatagram"
        );
        let rx_a = ack_rx.recv().await.unwrap();
        assert_eq!(rx_a.op_kind().unwrap(), FastInputOp::PointerDelta);
        assert_eq!(rx_a.f0, 12.5);
        assert_eq!(rx_a.f1, -8.25);

        // 2. Subsequent PointerDelta also stays ordered & reliable
        let delta_b = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 0,
            f0: -3.5,
            f1: 19.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(delta_b).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "every cumulative PointerDelta must stay on reliable 0x05 uni-stream"
        );
        let rx_b = ack_rx.recv().await.unwrap();
        assert_eq!(rx_b.op_kind().unwrap(), FastInputOp::PointerDelta);
        assert_eq!(rx_b.f0, -3.5);
        assert_eq!(rx_b.f1, 19.0);

        // 3. Idempotent absolute PointerMove still uses unreliable FastInputDatagram
        let abs_move = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.42,
            f1: 0.68,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(abs_move).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "idempotent absolute PointerMove should keep using FastInputDatagram"
        );
        let rx_c = ack_rx.recv().await.unwrap();
        assert_eq!(rx_c.op_kind().unwrap(), FastInputOp::PointerMove);
        assert_eq!(rx_c.f0, 0.42);
        assert_eq!(rx_c.f1, 0.68);

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn cumulative_pointer_delta_uses_datagram_and_recovers_10pct_loss_and_reorder() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<FastInputPacket>(64);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("initial ping");
            while let Ok(pkt) = session.recv_fast_input().await {
                let _ = ack_tx.send(pkt).await;
            }
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 103 })
            .await
            .unwrap();
        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Cumulative PointerDelta routes over zero-HOL QUIC datagram 0x15!
        let mut cum_x = 0.0f64;
        let mut cum_y = 0.0f64;
        let mut expected_total_x = 0.0f64;
        let mut expected_total_y = 0.0f64;
        let mut wire_packets = Vec::new();
        for i in 1..=20u16 {
            let dx = (i as f32) * 1.5 - 5.0;
            let dy = -(i as f32) * 0.75 + 2.0;
            cum_x += f64::from(dx);
            cum_y += f64::from(dy);
            expected_total_x += f64::from(dx);
            expected_total_y += f64::from(dy);
            wire_packets.push(FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: POINTER_DELTA_FLAG_CUMULATIVE
                    | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE,
                aux: i,
                f0: dx,
                f1: dy,
                f2: cum_x as f32,
                f3: cum_y as f32,
                f4: 0.0,
            });
        }

        client.send_fast_input(wire_packets[0]).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "cumulative PointerDelta must route over unreliable FastInputDatagram 0x15"
        );
        // Simulate >10% packet loss + out-of-order delivery across remaining packets.
        let mut delivered_indices = vec![2usize, 3, 5, 4, 7, 8, 10, 12, 11, 14, 16, 17, 19];
        for &idx in &delivered_indices {
            client.send_fast_input(wire_packets[idx]).await.unwrap();
        }
        assert_eq!(dgram_seq(), base_seq + 1 + delivered_indices.len() as u32);

        // Server receives monotonic packets whose resolved (f0, f1) AND PointerDeltaCumTracker
        // sums both equal exact 100% net displacement despite dropped + reordered packets!
        let mut rx_sum_x = 0.0f64;
        let mut rx_sum_y = 0.0f64;
        let mut peer_tracker = PointerDeltaCumTracker::new();
        let mut peer_sum_x = 0.0f64;
        let mut peer_sum_y = 0.0f64;
        delivered_indices.retain(|&idx| idx != 4 && idx != 11);
        let expected_rx_count = 1 + delivered_indices.len();
        for _ in 0..expected_rx_count {
            let pkt = tokio::time::timeout(Duration::from_secs(2), ack_rx.recv())
                .await
                .expect("receive cumulative PointerDelta")
                .expect("channel open");
            assert_eq!(
                pkt.flags,
                POINTER_DELTA_FLAG_CUMULATIVE | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE
            );
            rx_sum_x += f64::from(pkt.f0);
            rx_sum_y += f64::from(pkt.f1);
            let (pdx, pdy) = peer_tracker
                .resolve(&pkt)
                .expect("downstream tracker must stay idempotent");
            assert!((pdx - pkt.f0).abs() < 1e-4);
            assert!((pdy - pkt.f1).abs() < 1e-4);
            peer_sum_x += f64::from(pdx);
            peer_sum_y += f64::from(pdy);
        }
        assert!(
            (rx_sum_x - expected_total_x).abs() < 1e-3
                && (rx_sum_y - expected_total_y).abs() < 1e-3,
            "net displacement must recover 100% across drops+reorder: got ({rx_sum_x}, {rx_sum_y}), expected ({expected_total_x}, {expected_total_y})"
        );
        assert!(
            (peer_sum_x - expected_total_x).abs() < 1e-3
                && (peer_sum_y - expected_total_y).abs() < 1e-3
        );

        client.close();
        server_task.await.unwrap();
    }

    #[test]
    fn reconcile_reliable_cursor_fences_delayed_settle_by_monotonic_echo_seq() {
        let make_hdr = |visible: bool, x: f32, y: f32, echo: u16| CursorUpdateHeader {
            visible,
            in_bounds: true,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: x,
            y_norm: y,
            shape_hash: 1,
            img_len: 0,
            input_echo_seq: echo,
        };

        let t0 = Instant::now();

        // 1. Delayed 0x06 settle (seq=50, png empty) arriving 80ms after fresher 0x16 (seq=55)
        //    MUST preserve 0x16's (dx, dy, 55) and MUST NOT snap backward or clear pos_guard.
        let mut pos_guard = Some((t0, 0.75_f32, 0.60_f32, 55_u16));
        let mut stale_settle = make_hdr(true, 0.25, 0.20, 50);
        reconcile_reliable_cursor_with_datagram(
            &mut stale_settle,
            false,
            false,
            &mut pos_guard,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(stale_settle.x_norm, 0.75);
        assert_eq!(stale_settle.y_norm, 0.60);
        assert_eq!(stale_settle.input_echo_seq, 55);
        assert!(
            pos_guard.is_some(),
            "stale 0x06 settle must keep pos_guard active until caught up"
        );

        // 2. Caught-up 0x06 settle anchor (seq=55) arriving 50ms after 0x16 (seq=55)
        //    IS accepted and clears pos_guard.
        let mut caught_up_settle = make_hdr(true, 0.78, 0.62, 55);
        reconcile_reliable_cursor_with_datagram(
            &mut caught_up_settle,
            false,
            false,
            &mut pos_guard,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(caught_up_settle.x_norm, 0.78);
        assert_eq!(caught_up_settle.y_norm, 0.62);
        assert_eq!(caught_up_settle.input_echo_seq, 55);
        assert!(
            pos_guard.is_none(),
            "caught-up 0x06 settle >=45ms must clear pos_guard"
        );

        // 2b. Even a caught-up legacy 0x06 settle (seq=55) arriving <45ms after 0x16 preserves 0x16.
        let mut pos_guard_recent = Some((t0, 0.80_f32, 0.65_f32, 55_u16));
        let mut early_settle = make_hdr(true, 0.79, 0.64, 55);
        reconcile_reliable_cursor_with_datagram(
            &mut early_settle,
            false,
            false,
            &mut pos_guard_recent,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(early_settle.x_norm, 0.80);
        assert_eq!(early_settle.y_norm, 0.65);
        assert!(pos_guard_recent.is_some());

        // 3. 0x06 with visible=false clears pos_guard immediately and is accepted untouched.
        let mut pos_guard_hide = Some((t0, 0.80_f32, 0.65_f32, 55_u16));
        let mut hidden = make_hdr(false, 0.10, 0.10, 40);
        reconcile_reliable_cursor_with_datagram(
            &mut hidden,
            false,
            false,
            &mut pos_guard_hide,
            t0 + Duration::from_millis(5),
        );
        assert!(!hidden.visible);
        assert_eq!(hidden.x_norm, 0.10);
        assert_eq!(hidden.input_echo_seq, 40);
        assert!(pos_guard_hide.is_none());

        // 4. u16 sequence wraparound (65535 -> 1):
        let mut pos_guard_wrap = Some((t0, 0.90_f32, 0.85_f32, 1_u16));
        let mut pre_wrap_settle = make_hdr(true, 0.30, 0.35, 65_535);
        reconcile_reliable_cursor_with_datagram(
            &mut pre_wrap_settle,
            false,
            false,
            &mut pos_guard_wrap,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(pre_wrap_settle.x_norm, 0.90);
        assert_eq!(pre_wrap_settle.y_norm, 0.85);
        assert_eq!(pre_wrap_settle.input_echo_seq, 1);
        assert!(pos_guard_wrap.is_some());

        let mut pos_guard_wrap2 = Some((t0, 0.30_f32, 0.35_f32, 65_535_u16));
        let mut post_wrap_settle = make_hdr(true, 0.92, 0.88, 1);
        reconcile_reliable_cursor_with_datagram(
            &mut post_wrap_settle,
            false,
            false,
            &mut pos_guard_wrap2,
            t0 + Duration::from_millis(60),
        );
        assert_eq!(post_wrap_settle.x_norm, 0.92);
        assert_eq!(post_wrap_settle.y_norm, 0.88);
        assert_eq!(post_wrap_settle.input_echo_seq, 1);
        assert!(pos_guard_wrap2.is_none());

        // 5. After >1,500ms staleness cap, pos_guard expires and 0x06 is accepted.
        let mut pos_guard_expired = Some((t0, 0.90_f32, 0.85_f32, 100_u16));
        let mut late_settle = make_hdr(true, 0.40, 0.45, 50);
        reconcile_reliable_cursor_with_datagram(
            &mut late_settle,
            false,
            false,
            &mut pos_guard_expired,
            t0 + Duration::from_millis(1_501),
        );
        assert_eq!(late_settle.x_norm, 0.40);
        assert_eq!(late_settle.y_norm, 0.45);
        assert_eq!(late_settle.input_echo_seq, 50);
        assert!(pos_guard_expired.is_none());
    }

    #[tokio::test]
    async fn bounded_audio_rx_queue_drops_oldest_stale_packets_beyond_8_packets() {
        assert_eq!(MAX_AUDIO_RX_QUEUE_PACKETS, 8);
        let (tx, rx) = audio_fresh_channel();
        let t0 = Instant::now();

        for seq in 1..=20u32 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                codec: AudioCodec::Opus,
                sample_rate: 48_000,
                channels: 2,
            };
            let _ = tx.send_fresh_at(
                (hdr, Bytes::from(vec![seq as u8; 4])),
                t0 + Duration::from_millis(u64::from(seq) * 20),
            );
        }
        assert_eq!(
            rx.dropped_stale(),
            12,
            "12 oldest stale audio packets must be dropped to bound backlog to 8 packets (160ms)"
        );

        let mut received_seqs = Vec::new();
        while let Ok((hdr, payload)) = rx.try_recv() {
            assert_eq!(payload[0], hdr.seq as u8);
            received_seqs.push(hdr.seq);
        }
        assert_eq!(received_seqs, (13..=20).collect::<Vec<u32>>());

        let tx_clone = tx.clone();
        let waiter = tokio::spawn(async move {
            let first = rx.recv().await.map(|(h, _)| h.seq);
            let closed = rx.recv().await;
            (first, closed)
        });
        tokio::task::yield_now().await;
        let _ = tx_clone.send_fresh((
            AudioFrameHeader {
                seq: 21,
                pts_us: 420_000,
                codec: AudioCodec::Opus,
                sample_rate: 48_000,
                channels: 2,
            },
            Bytes::from_static(b"fresh"),
        ));
        drop(tx_clone);
        drop(tx);
        let (first, closed) = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("recv must not hang")
            .expect("task join");
        assert_eq!(first, Some(21));
        assert!(closed.is_none());
    }

    #[test]
    fn gamepad_rx_gen_state_dedups_dual_path_preserves_quick_taps_and_survives_wraparound() {
        let mut st = GamepadRxGenState::default();

        assert!(st.accept(1, false), "first speculative 0x15 edge accepted");
        assert!(st.accept(1, false), "steady 0x15 analog at gen=1 accepted");
        assert!(
            !st.accept(1, true),
            "delayed 0x05 backup for already-applied gen=1 must be dropped"
        );

        assert!(
            !st.accept(3, false),
            "non-contiguous 0x15 (gen=3 while applied=1) must not swallow dropped A Down"
        );
        assert!(st.accept(2, true), "reliable 0x05 delivers A Down (gen=2)");
        assert!(st.accept(3, true), "reliable 0x05 delivers A Up (gen=3)");
        assert!(
            !st.accept(2, false),
            "stale delayed 0x15 (gen=2) after gen=3 must be dropped"
        );

        for i in 1u8..=14 {
            let g = (3u8.wrapping_add(i)) & 0x0F;
            assert!(
                st.accept(g, false),
                "speculative lead {i}/14 (gen={g}) must be accepted"
            );
        }
        let blocked_g = (3u8.wrapping_add(15)) & 0x0F;
        assert!(
            !st.accept(blocked_g, false),
            "15th speculative lead must hold off to prevent 4-bit wraparound aliasing"
        );
        for i in 1u8..=14 {
            let g = (3u8.wrapping_add(i)) & 0x0F;
            assert!(
                !st.accept(g, true),
                "caught-up 0x05 duplicate {i}/14 (gen={g}) must be dropped"
            );
        }
        assert!(
            st.accept(blocked_g, true),
            "15th edge arrives reliably on 0x05 once caught up"
        );
        let mut cur = blocked_g;
        for _ in 0..24 {
            cur = cur.wrapping_add(1) & 0x0F;
            assert!(st.accept(cur, false));
            assert!(!st.accept(cur, true));
        }

        assert!(
            st.accept(cur, true),
            "step=0 0x05 fallback accepted when caught up"
        );
        let next = cur.wrapping_add(1) & 0x0F;
        assert!(st.accept(next, false));
        assert!(
            !st.accept(cur, true),
            "step=0 0x05 fallback dropped when speculative 0x15 edge is already ahead"
        );
    }

    #[tokio::test]
    async fn audio_0x19_v3_gating_redundancy_1loss_recovery_and_v3_fast_input_loopback() {
        use crate::ReceivedMedia;
        use bytes::BytesMut;
        use vela_protocol::{
            AUDIO_DGRAM_FLAG_FRAME_10MS, AudioFrameDatagram, PROTOCOL_EXTENSION_VERSION_V3,
            PROTOCOL_EXTENSION_VERSION_V4, PROTOCOL_EXTENSION_VERSION_V5,
        };

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex().to_string();

        let accept_task = tokio::spawn(async move { server.accept().await.expect("accept") });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        // Open stream-0 with v0.8.6 version=2 capabilities first: MUST NOT enable 0x19 datagram!
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: 2,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let host = accept_task.await.unwrap();
        let _ = host.recv_control().await.unwrap();
        assert_eq!(host.peer_ext_version(), 2);
        assert!(
            !host.can_send_audio_datagram(),
            "v0.8.6 peer (ext_version=2) MUST NOT receive 0x19 audio datagrams"
        );

        // Upgrade peer to v3: enables 0x19 audio datagrams!
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V3,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let _ = host.recv_control().await.unwrap();
        assert_eq!(host.peer_ext_version(), 3);
        assert!(host.can_send_audio_datagram());

        let h1 = AudioFrameHeader {
            seq: 1,
            pts_us: 10_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        assert!(
            host.try_send_audio_datagram(h1, &Bytes::from_static(b"pkt1"), true)
                .unwrap()
        );
        let dg3 = AudioFrameDatagram {
            seq: 3,
            pts_us: 30_000,
            sample_rate_khz: 48,
            channels: 2,
            flags: AUDIO_DGRAM_FLAG_FRAME_10MS,
            curr_opus: Bytes::from_static(b"pkt3"),
            prev_opus: Bytes::from_static(b"pkt2"),
        };
        let mut wire3 = BytesMut::new();
        dg3.encode(&mut wire3).unwrap();
        host.conn.send_datagram(wire3.freeze()).unwrap();

        let mut got = Vec::new();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .expect("recv audio timeout")
                .expect("recv audio")
            {
                ReceivedMedia::Audio { header, payload } => {
                    got.push((header.seq, header.pts_us, payload));
                }
                other => panic!("expected Audio, got {other:?}"),
            }
        }
        assert_eq!(
            got,
            vec![
                (1, 10_000, Bytes::from_static(b"pkt1")),
                (2, 20_000, Bytes::from_static(b"pkt2")),
                (3, 30_000, Bytes::from_static(b"pkt3")),
            ],
            "0x19 redundancy must recover 1-packet drop in exact sequence and 10ms PTS order"
        );

        let btn_pkt = FastInputPacket::pointer_button(
            0.4,
            0.6,
            vela_protocol::MouseButton::Left,
            true,
            false,
        );
        let key_pkt = FastInputPacket::key(0x31, 0x0012_0004, true);
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: 2,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(!client.supports_fast_input_v3());
        client.send_fast_input(btn_pkt).await.unwrap();
        client.send_fast_input(key_pkt).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Input(btn_pkt.decode_pointer_button().unwrap())
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Input(key_pkt.decode_key().unwrap())
        );

        let telemetry = ControlMessage::ClientMediaTelemetry {
            ndk_decoder_active: true,
            ultra_low_latency_active: true,
            feeder_queue_depth: 1,
            playout_delay_ms_x10: 12,
            decode_time_us_p95: 2500,
            rendered_fps: 120,
            aaudio_direct_bound: true,
            aaudio_exclusive: true,
            aaudio_ring_ms_x10: 90,
            aaudio_underruns: 0,
            pointer_delta_dgram_sent: 64,
            pointer_delta_stream_sent: 1,
        };
        client.send_control(&telemetry).await.unwrap();
        let sentinel_ping = ControlMessage::Ping { ts_us: 42_424 };
        client.send_control(&sentinel_ping).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            sentinel_ping,
            "v2 peer must never receive ClientMediaTelemetry over Stream 0"
        );

        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V3,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(client.supports_fast_input_v3());
        client.send_control(&telemetry).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            telemetry,
            "v3 peer must receive ClientMediaTelemetry cleanly"
        );
        client.send_fast_input(btn_pkt).await.unwrap();
        client.send_fast_input(key_pkt).await.unwrap();
        let rx_btn = tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
            .await
            .unwrap()
            .unwrap();
        let rx_key = tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            rx_btn.decode_pointer_button(),
            btn_pkt.decode_pointer_button()
        );
        assert_eq!(rx_key.decode_key(), key_pkt.decode_key());

        // Defense-in-depth v5 gate: v0.8.7 GA (`ext_version == 4`) MUST NOT receive
        // `MediaCapabilitiesV2` (discriminant 67); v5 peers MUST receive it cleanly!
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V4,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        let v5_caps = ControlMessage::MediaCapabilitiesV2 {
            supports_unlocked_still_overlay: Some(true),
            color_range: Some("full".into()),
            media_flags: 0x07,
        };
        client.send_control(&v5_caps).await.unwrap();
        let sentinel_v4 = ControlMessage::Ping { ts_us: 99_999 };
        client.send_control(&sentinel_v4).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            sentinel_v4,
            "v0.8.7 GA peer (ext_version=4) must never receive discriminant 67 MediaCapabilitiesV2"
        );

        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V5,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        client.send_control(&v5_caps).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            v5_caps,
            "v5 peer must receive MediaCapabilitiesV2 cleanly"
        );
    }

    #[tokio::test]
    async fn audio_0x19_burst_loss_recovers_prev_opus_and_v4_gamepad_dual_path_dedups_loopback() {
        use crate::ReceivedMedia;
        use bytes::BytesMut;
        use vela_protocol::{
            AUDIO_DGRAM_FLAG_FRAME_10MS, AudioFrameDatagram, GAMEPAD_BTN_EAST, GAMEPAD_BTN_SOUTH,
            GamepadState, PROTOCOL_EXTENSION_VERSION_V4,
        };

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex().to_string();

        let accept_task = tokio::spawn(async move { server.accept().await.expect("accept") });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V4,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let host = accept_task.await.unwrap();
        let _ = host.recv_control().await.unwrap();
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V4,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(client.supports_gamepad_dual_path_v4());
        assert!(host.supports_gamepad_dual_path_v4());

        let h1 = AudioFrameHeader {
            seq: 1,
            pts_us: 10_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        assert!(
            host.try_send_audio_datagram(h1, &Bytes::from_static(b"pkt1"), true)
                .unwrap()
        );
        let dg4 = AudioFrameDatagram {
            seq: 4,
            pts_us: 40_000,
            sample_rate_khz: 48,
            channels: 2,
            flags: AUDIO_DGRAM_FLAG_FRAME_10MS,
            curr_opus: Bytes::from_static(b"pkt4"),
            prev_opus: Bytes::from_static(b"pkt3"),
        };
        let mut wire4 = BytesMut::new();
        dg4.encode(&mut wire4).unwrap();
        host.conn.send_datagram(wire4.freeze()).unwrap();

        let mut got_audio = Vec::new();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .expect("recv audio timeout")
                .expect("recv audio")
            {
                ReceivedMedia::Audio { header, payload } => {
                    got_audio.push((header.seq, header.pts_us, payload));
                }
                other => panic!("expected Audio, got {other:?}"),
            }
        }
        assert_eq!(
            got_audio,
            vec![
                (1, 10_000, Bytes::from_static(b"pkt1")),
                (3, 30_000, Bytes::from_static(b"pkt3")),
                (4, 40_000, Bytes::from_static(b"pkt4")),
            ],
            "0x19 burst loss (gap=3) must still recover seq-1 (prev_opus) ahead of curr_opus"
        );

        let dgram_seq_before = *client
            .fast_input_dgram_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let press_a = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.25,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        let drag_a = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.85,
            ly: -0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        let press_b = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.85,
            ly: -0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        client
            .send_fast_input(press_a.to_fast_packet(true))
            .await
            .unwrap();
        client
            .send_fast_input(drag_a.to_fast_packet(false))
            .await
            .unwrap();
        client
            .send_fast_input(press_b.to_fast_packet(false))
            .await
            .unwrap();
        let dgram_seq_after = *client
            .fast_input_dgram_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            dgram_seq_after - dgram_seq_before,
            3,
            "ext_v4 must send speculative 0x15 datagrams for both reliable edges + steady analog"
        );

        let r1 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let r2 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let r3 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(r1, press_a);
        assert_eq!(r2, drag_a);
        assert_eq!(r3, press_b);
        assert!(
            tokio::time::timeout(Duration::from_millis(60), host.recv_fast_input())
                .await
                .is_err(),
            "reliable 0x05 backups must be deduplicated cleanly on receiver"
        );
    }
}
