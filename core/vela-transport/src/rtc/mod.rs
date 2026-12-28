//! Pure Rust `vela-rtc` QUIC-Native real-time video media engine.
//!
//! Modules:
//! - [`fec`]: zero-C `GF(2^8)` Systematic Reed-Solomon / XOR 0-RTT erasure coding
//! - [`packet`]: `[VideoFrameHeader || payload]` framing, multi-block sharding, `<= 1080 B` wire encoding
//! - [`pacer`]: Micro-Burst token-bucket frame pacer (`4..10ms` smoothing + urgent NACK queue)
//! - [`nack`]: 1.5-RTT bounded shard history ring buffer and selective NACK retransmission
//! - [`reassembler`]: receiver FEC reassembly, shard NACK bitmaps, TWCC-lite samples, and single-PLI gating
//! - [`gcc`]: TWCC-lite Delay-Gradient Trendline ABR 3.0 controller
//! - [`router`]: path-adaptive `StreamPerFrame <-> VelaRtc` router with hysteresis & roam support

pub mod fec;
pub mod gcc;
pub mod nack;
pub mod pacer;
pub mod packet;
pub mod reassembler;
pub mod router;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use vela_protocol::{
    ProtocolError, RTC_MAX_FEEDBACK_TWCC_SAMPLES, VideoFeedbackDatagram, VideoFrameHeader,
    VideoShardHeader,
};

use crate::abr::{AbrAction, TransportStatsSample};
use crate::rate_control::UnifiedRateController;

pub use fec::{
    FecError, compute_parity_shards, compute_parity_shards_for_burst, decode_block,
    decode_block_bytes, encode_block, encode_block_into_flat,
};
pub use gcc::{BandwidthUsage, GccController};
pub use nack::{DEFAULT_NACK_RING_MAX_BYTES, ShardRingBuffer};
pub use pacer::{FramePacer, PacedItem};
pub use packet::{
    BlockGeometry, PreparedShard, compute_block_count, compute_block_geometry,
    deserialize_frame_envelope, deserialize_frame_envelope_bytes, deserialize_frame_envelope_owned,
    serialize_frame_envelope, shard_frame_with_fec, shard_frame_with_fec_options,
};
pub use reassembler::{
    FeedbackCommitToken, FrameReassembler, GilbertElliottEstimate, PreparedFeedback,
    ReassembledFrame, ReassemblerStats,
};
pub use router::{AdaptiveVideoRouter, RtcRoutingPolicy, VideoTransportMode};

/// Point-in-time telemetry snapshot from [`RtcSenderEngine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtcSenderTelemetry {
    pub mode: VideoTransportMode,
    pub mode_switches: u64,
    pub frames_enqueued: u64,
    pub shards_enqueued: u64,
    pub parity_shards_enqueued: u64,
    pub datagrams_sent: u64,
    pub retransmits_sent: u64,
    pub feedback_received: u64,
    pub pli_received: u64,
    pub observed_loss_rate: f64,
    pub recent_feedback_loss_rate: f64,
    pub acked_receive_kbps: Option<u32>,
    pub fec_overhead_pct: u8,
    pub stream_locked: bool,
    pub target_bitrate_kbps: u32,
    pub target_fps: u8,
    pub bandwidth_usage: BandwidthUsage,
    pub pending_pacer_shards: usize,
    pub nack_ring_bytes: usize,
}

const RATE_ESTIMATE_WINDOW: Duration = Duration::from_millis(500);
const RATE_ESTIMATE_MIN_SPAN: Duration = Duration::from_millis(250);
/// Minimum idle gap (`max(250ms, 3 * rtt)`) between acknowledged bursts that resets the active
/// receive-rate window so prior static-desktop silence never dilutes a sudden scroll burst's
/// `acked_receive_kbps`, while high-RTT WAN links (150–240ms) never falsely reset on a lost feedback.
const ACKED_IDLE_GAP_MIN_RESET: Duration = Duration::from_millis(250);
const SENT_PACKET_SIZE_HISTORY_TTL: Duration = Duration::from_secs(3);
const SENT_PACKET_SIZE_HISTORY_CAP: usize = 4096;
const SENT_PACKET_RING_MASK: usize = SENT_PACKET_SIZE_HISTORY_CAP - 1;
const SENDER_BURST_WINDOW_TTL: Duration = Duration::from_secs(2);
const SENDER_BURST_REORDER_LAG_PKTS: u32 = 24;
const SENDER_BURST_REORDER_LAG_MIN_TIME: Duration = Duration::from_millis(160);

#[derive(Debug, Clone, Copy)]
struct SentPacketSlot {
    epoch_gen: u32,
    seq: u32,
    wire_len: u16,
    sent_at: Instant,
    cum_wire_bytes: u64,
}

/// Fixed 4096-slot power-of-2 ring indexed by `(transport_seq & 4095)` providing O(1) TWCC
/// packet-size lookup, O(1) roam reset (via generation bump), and O(log N) exact sliding-window
/// wire-send rate queries via prefix-summed `cum_wire_bytes`.
struct SentPacketRing {
    slots: Box<[SentPacketSlot; SENT_PACKET_SIZE_HISTORY_CAP]>,
    epoch_gen: u32,
    oldest_seq: u32,
    count: usize,
    total_wire_bytes: u64,
    last_ts: Option<Instant>,
}

impl SentPacketRing {
    fn new(now: Instant) -> Self {
        let empty = SentPacketSlot {
            epoch_gen: 0,
            seq: 0,
            wire_len: 0,
            sent_at: now,
            cum_wire_bytes: 0,
        };
        let slots: Box<[SentPacketSlot; SENT_PACKET_SIZE_HISTORY_CAP]> =
            vec![empty; SENT_PACKET_SIZE_HISTORY_CAP]
                .into_boxed_slice()
                .try_into()
                .expect("4096 ring slots");
        Self {
            slots,
            epoch_gen: 1,
            oldest_seq: 0,
            count: 0,
            total_wire_bytes: 0,
            last_ts: None,
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.epoch_gen = self.epoch_gen.wrapping_add(1);
        if self.epoch_gen == 0 {
            self.epoch_gen = 1;
        }
        self.oldest_seq = 0;
        self.count = 0;
        self.total_wire_bytes = 0;
        self.last_ts = None;
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    fn oldest_seq(&self) -> Option<u32> {
        (self.count > 0).then_some(self.oldest_seq)
    }

    #[inline]
    fn slot_at_offset(&self, offset: usize) -> &SentPacketSlot {
        let seq = self.oldest_seq.wrapping_add(offset as u32);
        &self.slots[(seq as usize) & SENT_PACKET_RING_MASK]
    }

    fn prune_expired(&mut self, now: Instant) {
        while self.count > 0 {
            let oldest = self.slot_at_offset(0);
            if oldest.epoch_gen != self.epoch_gen
                || now.saturating_duration_since(oldest.sent_at) > SENT_PACKET_SIZE_HISTORY_TTL
            {
                self.oldest_seq = self.oldest_seq.wrapping_add(1);
                self.count -= 1;
            } else {
                break;
            }
        }
    }

    fn record(&mut self, seq: u32, wire_len: usize, now: Instant) {
        self.prune_expired(now);
        let mono_ts = self.last_ts.map_or(now, |prev| now.max(prev));
        self.last_ts = Some(mono_ts);

        if self.count > 0 {
            let expected = self.oldest_seq.wrapping_add(self.count as u32);
            if seq != expected {
                self.clear();
                self.last_ts = Some(mono_ts);
            }
        }
        if self.count == 0 {
            self.oldest_seq = seq;
        } else if self.count >= SENT_PACKET_SIZE_HISTORY_CAP {
            self.oldest_seq = self.oldest_seq.wrapping_add(1);
            self.count -= 1;
        }

        let len_u16 = wire_len.min(usize::from(u16::MAX)) as u16;
        self.total_wire_bytes = self.total_wire_bytes.wrapping_add(u64::from(len_u16));
        self.slots[(seq as usize) & SENT_PACKET_RING_MASK] = SentPacketSlot {
            epoch_gen: self.epoch_gen,
            seq,
            wire_len: len_u16,
            sent_at: mono_ts,
            cum_wire_bytes: self.total_wire_bytes,
        };
        self.count += 1;
    }

    /// Strict O(1) lookup by `transport_seq` with u32 wraparound & TTL safety.
    #[inline]
    fn lookup(&self, seq: u32, now: Instant) -> Option<(u64, Instant)> {
        if self.count == 0 {
            return None;
        }
        let slot = &self.slots[(seq as usize) & SENT_PACKET_RING_MASK];
        if slot.epoch_gen == self.epoch_gen
            && slot.seq == seq
            && now.saturating_duration_since(slot.sent_at) <= SENT_PACKET_SIZE_HISTORY_TTL
        {
            Some((u64::from(slot.wire_len), slot.sent_at))
        } else {
            None
        }
    }

    /// O(log N) exact sliding-window wire send rate (`[reference_ts - 500ms, reference_ts]`)
    /// using binary search over the timestamp-monotonic ring and `cum_wire_bytes` prefix sums.
    fn wire_send_kbps_at(&self, reference_ts: Instant) -> Option<u32> {
        if self.count == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.slot_at_offset(mid).sent_at <= reference_ts {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let end_idx = lo - 1;

        let mut start_lo = 0usize;
        let mut start_hi = end_idx + 1;
        while start_lo < start_hi {
            let mid = start_lo + (start_hi - start_lo) / 2;
            if reference_ts.saturating_duration_since(self.slot_at_offset(mid).sent_at)
                > RATE_ESTIMATE_WINDOW
            {
                start_lo = mid + 1;
            } else {
                start_hi = mid;
            }
        }
        if start_lo > end_idx {
            return None;
        }
        let start_slot = self.slot_at_offset(start_lo);
        let end_slot = self.slot_at_offset(end_idx);
        let bytes = end_slot
            .cum_wire_bytes
            .wrapping_sub(start_slot.cum_wire_bytes)
            .saturating_add(u64::from(start_slot.wire_len));
        if bytes == 0
            || reference_ts.saturating_duration_since(start_slot.sent_at)
                < Duration::from_millis(50)
        {
            return None;
        }
        let span = reference_ts
            .saturating_duration_since(start_slot.sent_at)
            .max(RATE_ESTIMATE_MIN_SPAN);
        Some(
            ((bytes as f64 * 8.0) / (span.as_secs_f64() * 1000.0))
                .round()
                .clamp(0.0, u32::MAX as f64) as u32,
        )
    }
}

/// Sender-side 2-state Gilbert-Elliott erasure-run estimator driven by finalized unacked runs in
/// `AckedSeqTracker`, enabling burst-aware FEC sizing without wire-protocol changes.
#[derive(Debug, Default)]
struct SenderBurstEstimator {
    eval_cursor: Option<u32>,
    current_run_len: u32,
    recent_runs: VecDeque<(Instant, u32)>,
    run_sum: u64,
}

impl SenderBurstEstimator {
    fn clear(&mut self) {
        self.eval_cursor = None;
        self.current_run_len = 0;
        self.recent_runs.clear();
        self.run_sum = 0;
    }

    fn push_run(&mut self, now: Instant, run_len: u32) {
        if run_len == 0 {
            return;
        }
        let capped = run_len.min(48);
        self.recent_runs.push_back((now, capped));
        self.run_sum = self.run_sum.saturating_add(u64::from(capped));
        while self.recent_runs.len() > 128 {
            if let Some((_, old)) = self.recent_runs.pop_front() {
                self.run_sum = self.run_sum.saturating_sub(u64::from(old));
            }
        }
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&(ts, old)) = self.recent_runs.front() {
            if now.saturating_duration_since(ts) > SENDER_BURST_WINDOW_TTL {
                self.recent_runs.pop_front();
                self.run_sum = self.run_sum.saturating_sub(u64::from(old));
            } else {
                break;
            }
        }
    }

    fn advance(
        &mut self,
        acked: &AckedSeqTracker,
        sent_ring: &SentPacketRing,
        now: Instant,
        rtt: Duration,
        blind_resume_seq: Option<u32>,
    ) {
        self.prune(now);
        let Some(oldest_sent) = sent_ring.oldest_seq() else {
            return;
        };
        if let Some(resume_seq) = blind_resume_seq
            && self
                .eval_cursor
                .is_none_or(|cur| wrapping_seq_gt(resume_seq, cur))
        {
            // Skip blind gaps caused by 48-sample TWCC overflow (e.g. 50ms 5G stall release)
            // or dropped reverse `0x18` feedback datagrams so they never fabricate forward bursts.
            self.current_run_len = 0;
            self.eval_cursor = Some(resume_seq);
        }
        let Some(highest) = acked.highest() else {
            return;
        };
        let safe_end = highest.wrapping_sub(SENDER_BURST_REORDER_LAG_PKTS);
        // Never wrap `safe_end` below `oldest_sent` during startup (< 24 packets sent), which
        // would otherwise scan non-existent sequence numbers and fabricate a giant phantom burst.
        if !wrapping_seq_gt(safe_end, oldest_sent) {
            return;
        }
        let mut cursor = match self.eval_cursor {
            Some(cur) if wrapping_seq_gt(oldest_sent, cur) => {
                self.current_run_len = 0;
                oldest_sent
            }
            Some(cur) => cur,
            None => oldest_sent,
        };
        let lag = safe_end.wrapping_sub(cursor) as i32;
        if lag <= 0 {
            self.eval_cursor = Some(cursor);
            return;
        }
        if lag > 512 {
            self.current_run_len = 0;
            self.eval_cursor = Some(safe_end);
            return;
        }
        // Only finalize an unacked packet as lost once it is older than `max(2 * rtt + 60ms, 160ms)`
        // so in-flight WAN packets and 50ms 5G radio scheduling stalls are NEVER hallucinated as bursts.
        let min_loss_age = rtt
            .saturating_mul(2)
            .saturating_add(Duration::from_millis(60))
            .max(SENDER_BURST_REORDER_LAG_MIN_TIME);
        while wrapping_seq_gt(safe_end, cursor) {
            let Some((_, sent_at)) = sent_ring.lookup(cursor, now) else {
                // Sequence was never sent or already expired from `sent_ring`: never count as loss.
                self.current_run_len = 0;
                cursor = cursor.wrapping_add(1);
                continue;
            };
            if now.saturating_duration_since(sent_at) < min_loss_age {
                break;
            }
            if acked.is_acked(cursor) {
                if self.current_run_len > 0 {
                    let run = self.current_run_len;
                    self.current_run_len = 0;
                    self.push_run(now, run);
                }
            } else {
                self.current_run_len = self.current_run_len.saturating_add(1);
            }
            cursor = cursor.wrapping_add(1);
        }
        self.eval_cursor = Some(cursor);
    }

    fn mean_burst_len(&self) -> f64 {
        let active = usize::from(self.current_run_len > 0);
        let total_runs = self.recent_runs.len() + active;
        let total_lost = self.run_sum + u64::from(self.current_run_len);
        // Require at least 2 observed erasure runs before departing from B=1.0 so a single
        // coincidental adjacent drop on a clean 0.5% link never inflates FEC overhead.
        if total_runs >= 2 && total_lost > 0 {
            (total_lost as f64 / total_runs as f64).max(1.0)
        } else {
            1.0
        }
    }
}

/// Snapshot of FEC/ULP encode parameters taken under brief sender lock so callers can run
/// CPU-heavy RS/SIMD sharding (`prepare_video_frame_shards`) completely outside the mutex.
#[derive(Debug, Clone, Copy)]
pub struct VideoEncodeParams {
    pub fec_loss_rate: f64,
    pub burst_mean_len: f64,
    pub max_fec_ratio: Option<f64>,
    pub ulp_duplicate_idr_shard0: bool,
    pub skip_obsolete_frame: bool,
    pub immediate_needs_idr: bool,
}

#[inline]
fn wrapping_seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
fn wrapping_ts_diff_us(later: u32, earlier: u32) -> i64 {
    i64::from(later.wrapping_sub(earlier) as i32)
}

/// Bounded 1024-packet sliding bitmap tracking recently acknowledged `transport_seq` values so
/// out-of-order cellular/WAN shards arriving in subsequent `0x18` feedback datagrams are counted
/// accurately once (never discarded by `seq > prev_highest` and never double-counted).
const ACKED_SEQ_WINDOW_WORDS: usize = 16;
const ACKED_SEQ_WINDOW_BITS: usize = ACKED_SEQ_WINDOW_WORDS * 64;

#[derive(Debug, Clone, Default)]
struct AckedSeqTracker {
    highest_seq: Option<u32>,
    bitmap: [u64; ACKED_SEQ_WINDOW_WORDS],
}

impl AckedSeqTracker {
    fn clear(&mut self) {
        self.highest_seq = None;
        self.bitmap = [0; ACKED_SEQ_WINDOW_WORDS];
    }

    fn highest(&self) -> Option<u32> {
        self.highest_seq
    }

    fn is_acked(&self, seq: u32) -> bool {
        let Some(highest) = self.highest_seq else {
            return false;
        };
        let delta = seq.wrapping_sub(highest) as i32;
        if delta > 0 {
            return false;
        }
        let back = (-delta) as usize;
        if back >= ACKED_SEQ_WINDOW_BITS {
            return false;
        }
        (self.bitmap[back / 64] & (1u64 << (back % 64))) != 0
    }

    /// Marks `seq` as acknowledged. Returns `true` iff `seq` was not previously acknowledged
    /// within the 1024-packet sliding window.
    fn mark_acked(&mut self, seq: u32) -> bool {
        let Some(highest) = self.highest_seq else {
            self.highest_seq = Some(seq);
            self.bitmap = [0; ACKED_SEQ_WINDOW_WORDS];
            self.bitmap[0] = 1;
            return true;
        };
        let delta = seq.wrapping_sub(highest) as i32;
        if delta > 0 {
            self.shift_left(delta as usize);
            self.highest_seq = Some(seq);
            self.bitmap[0] |= 1;
            return true;
        }
        let back = (-delta) as usize;
        if back >= ACKED_SEQ_WINDOW_BITS {
            return false;
        }
        let word = back / 64;
        let bit = 1u64 << (back % 64);
        if (self.bitmap[word] & bit) != 0 {
            return false;
        }
        self.bitmap[word] |= bit;
        true
    }

    fn shift_left(&mut self, bits: usize) {
        if bits >= ACKED_SEQ_WINDOW_BITS {
            self.bitmap = [0; ACKED_SEQ_WINDOW_WORDS];
            return;
        }
        let word_shift = bits / 64;
        let bit_shift = bits % 64;
        if word_shift > 0 {
            for i in (word_shift..ACKED_SEQ_WINDOW_WORDS).rev() {
                self.bitmap[i] = self.bitmap[i - word_shift];
            }
            for w in &mut self.bitmap[..word_shift] {
                *w = 0;
            }
        }
        if bit_shift > 0 {
            for i in (1..ACKED_SEQ_WINDOW_WORDS).rev() {
                self.bitmap[i] =
                    (self.bitmap[i] << bit_shift) | (self.bitmap[i - 1] >> (64 - bit_shift));
            }
            self.bitmap[0] <<= bit_shift;
        }
    }
}

/// Cohesive, clock-injectable sender-side `vela-rtc` engine combining adaptive routing,
/// FEC sharding, Micro-Burst pacing, 1.5-RTT selective NACK ring, GCC ABR 3.0, and single-PLI gating.
pub struct RtcSenderEngine {
    epoch: Instant,
    next_transport_seq: u32,
    pacer: FramePacer,
    nack_ring: ShardRingBuffer,
    rate_ctrl: UnifiedRateController,
    router: AdaptiveVideoRouter,
    observed_loss_rate: f64,
    recent_feedback_loss_rate: f64,
    last_feedback_at: Option<Instant>,
    latest_gop_id: u32,
    active_idr_gop_id: Option<u32>,
    active_idr_enqueued_at: Option<Instant>,
    active_idr_payload_bytes: usize,
    last_rtt: Duration,
    pli_pending_gop: Option<u32>,
    last_pli_handled_gop: Option<u32>,
    pending_roam_idr: bool,
    pacer_overflow_needs_idr: bool,
    frames_enqueued: u64,
    shards_enqueued: u64,
    parity_shards_enqueued: u64,
    datagrams_sent: u64,
    retransmits_sent: u64,
    feedback_received: u64,
    pli_received: u64,
    send_samples: VecDeque<(Instant, u64)>,
    send_window_bytes: u64,
    sent_packet_ring: SentPacketRing,
    acked_seq_tracker: AckedSeqTracker,
    burst_estimator: SenderBurstEstimator,
    acked_samples: VecDeque<(Instant, u64)>,
    acked_window_bytes: u64,
    acked_first_at: Option<Instant>,
    last_acked_at: Option<Instant>,
    recent_acked_kbps: Option<u32>,
    last_proven_acked_kbps: Option<(Instant, u32)>,
    last_acked_packet_sent_at: Option<Instant>,
    last_feedback_seq: Option<u32>,
}

impl RtcSenderEngine {
    pub fn new(
        initial_kbps: u32,
        max_kbps: u32,
        max_fps: u8,
        policy: RtcRoutingPolicy,
        now: Instant,
    ) -> Self {
        let rate_ctrl = UnifiedRateController::new(initial_kbps, max_kbps, max_fps);
        let init_target = rate_ctrl
            .current_action(VideoTransportMode::StreamPerFrame)
            .target_bitrate_kbps;
        Self {
            epoch: now,
            next_transport_seq: 1,
            pacer: FramePacer::new(init_target, now),
            nack_ring: ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES),
            rate_ctrl,
            router: AdaptiveVideoRouter::new(policy),
            observed_loss_rate: 0.0,
            recent_feedback_loss_rate: 0.0,
            last_feedback_at: None,
            latest_gop_id: 0,
            active_idr_gop_id: None,
            active_idr_enqueued_at: None,
            active_idr_payload_bytes: 0,
            last_rtt: crate::QUIC_INITIAL_RTT,
            pli_pending_gop: None,
            last_pli_handled_gop: None,
            pending_roam_idr: false,
            pacer_overflow_needs_idr: false,
            frames_enqueued: 0,
            shards_enqueued: 0,
            parity_shards_enqueued: 0,
            datagrams_sent: 0,
            retransmits_sent: 0,
            feedback_received: 0,
            pli_received: 0,
            send_samples: VecDeque::with_capacity(64),
            send_window_bytes: 0,
            sent_packet_ring: SentPacketRing::new(now),
            acked_seq_tracker: AckedSeqTracker::default(),
            burst_estimator: SenderBurstEstimator::default(),
            acked_samples: VecDeque::with_capacity(64),
            acked_window_bytes: 0,
            acked_first_at: None,
            last_acked_at: None,
            recent_acked_kbps: None,
            last_proven_acked_kbps: None,
            last_acked_packet_sent_at: None,
            last_feedback_seq: None,
        }
    }

    fn prune_send_samples(&mut self, now: Instant) {
        while let Some(&(ts, bytes)) = self.send_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.send_samples.pop_front();
                self.send_window_bytes = self.send_window_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
    }

    fn record_enqueued_bytes(&mut self, bytes: usize, now: Instant) {
        self.prune_send_samples(now);
        let b = bytes as u64;
        self.send_samples.push_back((now, b));
        self.send_window_bytes = self.send_window_bytes.saturating_add(b);
    }

    fn current_send_kbps(&mut self, now: Instant) -> u32 {
        self.prune_send_samples(now);
        if self.send_window_bytes == 0 {
            return 0;
        }
        let span = self
            .send_samples
            .front()
            .map_or(RATE_ESTIMATE_MIN_SPAN, |&(first_ts, _)| {
                now.saturating_duration_since(first_ts)
                    .max(RATE_ESTIMATE_MIN_SPAN)
            });
        ((self.send_window_bytes as f64 * 8.0) / (span.as_secs_f64() * 1000.0))
            .round()
            .clamp(0.0, u32::MAX as f64) as u32
    }

    fn record_sent_packet_size(&mut self, transport_seq: u32, wire_len: usize, now: Instant) {
        self.sent_packet_ring.record(transport_seq, wire_len, now);
    }

    #[inline]
    fn lookup_sent_packet(&self, transport_seq: u32, now: Instant) -> Option<(u64, Instant)> {
        self.sent_packet_ring.lookup(transport_seq, now)
    }

    fn wire_send_kbps_at(&self, reference_ts: Instant) -> Option<u32> {
        self.sent_packet_ring.wire_send_kbps_at(reference_ts)
    }

    fn update_acked_receive_kbps(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> Option<u32> {
        self.sent_packet_ring.prune_expired(now);
        while let Some(&(ts, bytes)) = self.acked_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.acked_samples.pop_front();
                self.acked_window_bytes = self.acked_window_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }

        if self.sent_packet_ring.is_empty() || feedback.twcc_samples.is_empty() {
            if self.acked_samples.is_empty() {
                self.recent_acked_kbps = None;
            }
            return self.recent_acked_kbps;
        }

        let prev_highest = self.acked_seq_tracker.highest();
        let mut acked_bytes = 0u64;
        let mut min_new_seq: Option<u32> = None;
        let mut max_seq: Option<u32> = None;
        let mut max_seq_sent_at: Option<Instant> = None;
        let mut matched_count = 0usize;
        let mut first_recv_us: Option<u32> = None;
        let mut last_recv_us: Option<u32> = None;
        let mut first_sample_bytes = 0u64;

        for sample in &feedback.twcc_samples {
            let Some((wire_len, sent_at)) = self.lookup_sent_packet(sample.transport_seq, now)
            else {
                continue;
            };
            if self.acked_seq_tracker.mark_acked(sample.transport_seq) {
                acked_bytes = acked_bytes.saturating_add(wire_len);
                matched_count += 1;
                if first_recv_us.is_none() {
                    first_recv_us = Some(sample.recv_ts_us);
                    first_sample_bytes = wire_len;
                }
                last_recv_us = Some(sample.recv_ts_us);
                if prev_highest.is_none_or(|prev| wrapping_seq_gt(sample.transport_seq, prev)) {
                    min_new_seq = Some(match min_new_seq {
                        Some(cur) if !wrapping_seq_gt(cur, sample.transport_seq) => cur,
                        _ => sample.transport_seq,
                    });
                }
                if max_seq.is_none_or(|cur| wrapping_seq_gt(sample.transport_seq, cur)) {
                    max_seq = Some(sample.transport_seq);
                    max_seq_sent_at = Some(sent_at);
                }
            }
        }
        if let Some(sent_at) = max_seq_sent_at {
            self.last_acked_packet_sent_at = Some(sent_at);
        }

        let reverse_feedback_lost = self
            .last_feedback_seq
            .is_some_and(|prev_fb| wrapping_seq_gt(feedback.feedback_seq, prev_fb.wrapping_add(1)));
        if self
            .last_feedback_seq
            .is_none_or(|prev_fb| wrapping_seq_gt(feedback.feedback_seq, prev_fb))
        {
            self.last_feedback_seq = Some(feedback.feedback_seq);
        }
        let mut gap_acked_bytes = 0u64;
        if (feedback.twcc_samples.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES || reverse_feedback_lost)
            && let (Some(prev), Some(first_new)) = (prev_highest, min_new_seq)
            && wrapping_seq_gt(first_new, prev.wrapping_add(1))
        {
            let gap_len = (first_new.wrapping_sub(prev.wrapping_add(1)) as usize)
                .min(SENT_PACKET_SIZE_HISTORY_CAP);
            let mut gap_sent_bytes = 0u64;
            for offset in 0..gap_len {
                let seq = prev.wrapping_add(1 + offset as u32);
                if !self.acked_seq_tracker.is_acked(seq)
                    && let Some((wire_len, _)) = self.sent_packet_ring.lookup(seq, now)
                {
                    gap_sent_bytes = gap_sent_bytes.saturating_add(wire_len);
                    let _ = self.acked_seq_tracker.mark_acked(seq);
                }
            }
            let survival = (1.0 - feedback.loss_rate().clamp(0.0, 1.0)).clamp(0.0, 1.0);
            gap_acked_bytes = ((gap_sent_bytes as f64) * survival).round() as u64;
            acked_bytes = acked_bytes.saturating_add(gap_acked_bytes);
        }

        let blind_resume_seq =
            if feedback.twcc_samples.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES || reverse_feedback_lost
            {
                // When the 48-sample TWCC buffer saturated (evicting older arrivals) or a reverse
                // `0x18` feedback datagram was dropped, any unacked gap up through `max_seq` may
                // contain evicted packets reordered by jitter; skip past `max_seq` rather than
                // fabricating a forward burst.
                max_seq
                    .or_else(|| {
                        feedback
                            .twcc_samples
                            .iter()
                            .map(|s| s.transport_seq)
                            .max_by(|&a, &b| (a.wrapping_sub(b) as i32).cmp(&0))
                    })
                    .map(|seq| seq.wrapping_add(1))
            } else {
                None
            };
        self.burst_estimator.advance(
            &self.acked_seq_tracker,
            &self.sent_packet_ring,
            now,
            rtt,
            blind_resume_seq,
        );

        if acked_bytes > 0 {
            let idle_gap_reset = rtt.saturating_mul(3).max(ACKED_IDLE_GAP_MIN_RESET);
            if self
                .last_acked_at
                .is_some_and(|prev| now.saturating_duration_since(prev) > idle_gap_reset)
            {
                // Silent/static-desktop gap ended: reset the active receive-rate window so prior
                // silence never dilutes a sudden high-motion burst's `acked_receive_kbps`.
                self.acked_samples.clear();
                self.acked_window_bytes = 0;
                self.acked_first_at = Some(now);
                self.recent_acked_kbps = None;
            }
            self.last_acked_at = Some(now);
            self.acked_first_at.get_or_insert(now);
            self.acked_samples.push_back((now, acked_bytes));
            self.acked_window_bytes = self.acked_window_bytes.saturating_add(acked_bytes);
        }

        if self.acked_window_bytes == 0 {
            self.recent_acked_kbps = None;
            return None;
        }
        let first_ever = self.acked_first_at?;
        if now.saturating_duration_since(first_ever) < RATE_ESTIMATE_MIN_SPAN {
            // While a newly active burst is warming up (< 250ms), measure instantaneous receive
            // throughput directly from the receiver's `recv_ts_us` arrival span when at least 8
            // shards arrived over >= 15ms so sudden static -> 120Hz bursts get an immediate,
            // zero-dilution bottleneck estimate instead of a diluted window average.
            if matched_count >= 24
                && let (Some(first_ts), Some(last_ts)) = (first_recv_us, last_recv_us)
            {
                let span_us = wrapping_ts_diff_us(last_ts, first_ts);
                if (20_000..=500_000).contains(&span_us) {
                    let span_bytes = acked_bytes
                        .saturating_sub(gap_acked_bytes)
                        .saturating_sub(first_sample_bytes);
                    let burst_kbps = ((span_bytes as f64 * 8.0)
                        / ((span_us as f64 / 1_000_000.0) * 1000.0))
                        .round()
                        .clamp(0.0, u32::MAX as f64) as u32;
                    if burst_kbps > 0 {
                        self.recent_acked_kbps = Some(burst_kbps);
                        self.last_proven_acked_kbps = Some((now, burst_kbps));
                    }
                }
            }
            return self.recent_acked_kbps;
        }

        let window_start = self.acked_samples.front().map_or(first_ever, |&(ts, _)| ts);
        let span_secs = now
            .saturating_duration_since(window_start)
            .max(RATE_ESTIMATE_MIN_SPAN)
            .as_secs_f64();
        let kbps = ((self.acked_window_bytes as f64 * 8.0) / (span_secs * 1000.0))
            .round()
            .clamp(0.0, u32::MAX as f64) as u32;
        self.recent_acked_kbps = (kbps > 0).then_some(kbps);
        if let Some(live) = self.recent_acked_kbps {
            self.last_proven_acked_kbps = Some((now, live));
        }
        self.recent_acked_kbps
    }

    fn effective_acked_kbps(&self, now: Instant) -> Option<u32> {
        const PROVEN_ACKED_TTL: Duration = Duration::from_secs(45);
        self.recent_acked_kbps.or_else(|| {
            self.last_proven_acked_kbps
                .filter(|&(ts, _)| now.saturating_duration_since(ts) <= PROVEN_ACKED_TTL)
                .map(|(_, kbps)| kbps)
        })
    }

    pub fn set_peer_capabilities(
        &mut self,
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        adaptive_enabled: bool,
    ) {
        self.router.on_peer_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
    }

    pub fn set_routing_policy(&mut self, policy: RtcRoutingPolicy) {
        self.router.set_policy(policy);
    }

    pub fn set_target_caps(&mut self, max_kbps: u32, max_fps: u8) -> (u32, u8) {
        let caps = self.rate_ctrl.set_caps(max_kbps, max_fps);
        let action = self.current_abr_action();
        self.sync_pacer_rate(action.target_bitrate_kbps);
        caps
    }

    pub fn set_ultra_low_rtt_floor_kbps(&mut self, floor_kbps: u32) -> (u32, u8) {
        let caps = self.rate_ctrl.set_ultra_low_rtt_floor_kbps(floor_kbps);
        let action = self.current_abr_action();
        self.sync_pacer_rate(action.target_bitrate_kbps);
        caps
    }

    pub fn target_caps(&self) -> (u32, u8) {
        (self.rate_ctrl.max_kbps(), self.rate_ctrl.max_fps())
    }

    pub fn set_audio_bitrate_kbps(&mut self, kbps: u32) {
        self.rate_ctrl.set_audio_bitrate_kbps(kbps);
        let action = self.current_abr_action();
        self.sync_pacer_rate(action.target_bitrate_kbps);
    }

    pub fn audio_bitrate_kbps(&self) -> u32 {
        self.rate_ctrl.audio_bitrate_kbps()
    }

    pub fn on_stream_sample(
        &mut self,
        now: Instant,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        let mode = self.router.current_mode();
        self.rate_ctrl
            .on_stream_sample(mode, now, sample, ref_stalled)
    }

    pub fn on_stream_sample_for_epoch(
        &mut self,
        epoch: u64,
        now: Instant,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        let mode = self.router.current_mode();
        self.rate_ctrl
            .on_stream_sample_for_epoch(epoch, mode, now, sample, ref_stalled)
    }

    pub fn path_epoch(&self) -> u64 {
        self.rate_ctrl.path_epoch()
    }

    pub fn current_abr_action(&self) -> AbrAction {
        self.rate_ctrl.current_action(self.router.current_mode())
    }

    /// Cold-start rate seeding that keeps startup ramp enabled and clears stale BWE/action state.
    pub fn seed_cold_start(&mut self, kbps: u32, fps: u8, now: Instant) {
        let action = self.rate_ctrl.seed_cold_start(kbps, fps, now);
        self.sync_pacer_rate(action.target_bitrate_kbps);
    }

    /// Seeds the unified rate controller and Micro-Burst pacer to `(kbps, fps)` for converged
    /// mode transitions (e.g. `StreamPerFrame <-> VelaRtc`).
    pub fn seed_rate(&mut self, kbps: u32, fps: u8, now: Instant) {
        let action = self.rate_ctrl.seed_rate(kbps, fps, now);
        self.sync_pacer_rate(action.target_bitrate_kbps);
    }

    /// Fully resets BWE, pacer, NACK ring, router hysteresis, and feedback windows on a genuine
    /// path switch (`new_epoch > self.path_epoch()`), installs the new conservative seed bitrate,
    /// and schedules a new GOP IDR on the next frame without forcing a socket rebind.
    pub fn on_path_changed(
        &mut self,
        new_epoch: u64,
        initial_kbps: u32,
        fps: u8,
        now: Instant,
    ) -> bool {
        if !self
            .rate_ctrl
            .reset_on_path_change(new_epoch, initial_kbps, fps, now)
        {
            return false;
        }
        self.pacer.reset_on_roam(now);
        let action = self.current_abr_action();
        self.pacer
            .set_target_bitrate_kbps(action.target_bitrate_kbps);
        self.nack_ring.clear();
        self.router.reset_on_roam(now);
        self.observed_loss_rate = 0.0;
        self.recent_feedback_loss_rate = 0.0;
        self.last_feedback_at = None;
        self.pli_pending_gop = None;
        self.last_pli_handled_gop = None;
        self.pending_roam_idr = true;
        self.pacer_overflow_needs_idr = false;
        self.active_idr_gop_id = None;
        self.active_idr_enqueued_at = None;
        self.active_idr_payload_bytes = 0;
        self.send_samples.clear();
        self.send_window_bytes = 0;
        self.sent_packet_ring.clear();
        self.acked_seq_tracker.clear();
        self.burst_estimator.clear();
        self.acked_samples.clear();
        self.acked_window_bytes = 0;
        self.acked_first_at = None;
        self.last_acked_at = None;
        self.recent_acked_kbps = None;
        self.last_proven_acked_kbps = None;
        self.last_acked_packet_sent_at = None;
        self.last_feedback_seq = None;
        true
    }

    pub fn has_pending_roam_idr(&self) -> bool {
        self.pending_roam_idr
    }

    pub fn burst_mean_len(&self) -> f64 {
        self.burst_estimator.mean_burst_len()
    }

    /// Smooth, monotonic effective loss rate passed to the FEC parity allocator:
    /// - Under i.i.d. / non-bursty loss (`mean_burst <= 1.5`), caps at `2.2%` (`<= 20%` overhead)
    ///   so shallow policers never get blasted with 40% parity.
    /// - When correlated Gilbert-Elliott bursts (`mean_burst > 1.5`) are actively observed on an
    ///   uncongested link, lifts the ceiling smoothly up to `6%` while [`Self::fec_congestion_ratio_cap`]
    ///   strictly enforces `media + fec <= 0.95 * acked` whenever the path is congested.
    fn effective_fec_loss_rate(&self) -> f64 {
        const RTC_BASE_MAX_FEC_LOSS_RATE: f64 = 0.022;
        const RTC_BURST_MAX_FEC_LOSS_RATE: f64 = 0.060;
        let max_eff = if self.burst_estimator.mean_burst_len() > 1.5
            && self.rate_ctrl.gcc().bandwidth_usage() != BandwidthUsage::Overusing
            && self.observed_loss_rate <= gcc::GCC_SEVERE_LOSS_THRESHOLD
        {
            RTC_BURST_MAX_FEC_LOSS_RATE
        } else {
            RTC_BASE_MAX_FEC_LOSS_RATE
        };
        self.observed_loss_rate.min(max_eff)
    }

    /// Computes a strict `media + fec <= 0.95 * acked` parity ratio cap for burst FEC headroom
    /// whenever the path is bandwidth/policer constrained, preventing burst FEC from amplifying
    /// congestion tail-drop on shallow policers while keeping uncongested wireless burst recovery.
    fn fec_congestion_ratio_cap(&self, now: Instant) -> Option<f64> {
        let acked = self.effective_acked_kbps(now);
        let wire_send = self
            .last_acked_packet_sent_at
            .and_then(|ts| self.wire_send_kbps_at(ts));
        let wire_bottlenecked = wire_send.is_some_and(|send| {
            send > 0 && acked.is_some_and(|a| u64::from(a) * 100 < u64::from(send) * 85)
        });
        let congested = self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Overusing
            || self.observed_loss_rate > gcc::GCC_SEVERE_LOSS_THRESHOLD
            || wire_bottlenecked
            || (self.rate_ctrl.gcc().is_recently_backed_off(now)
                && self.last_rtt < router::ROUTER_WAN_RTT_TRIGGER);
        if !congested {
            return None;
        }
        let acked_kbps = acked?;
        if acked_kbps == 0 {
            return Some(0.0);
        }
        let media_kbps = self
            .send_window_bytes
            .checked_mul(8)
            .map(|bits| {
                let span_secs = self
                    .send_samples
                    .front()
                    .map_or(RATE_ESTIMATE_MIN_SPAN, |&(ts, _)| {
                        now.saturating_duration_since(ts).max(RATE_ESTIMATE_MIN_SPAN)
                    })
                    .as_secs_f64();
                (bits as f64 / (span_secs * 1000.0)).round() as u32
            })
            .filter(|&k| k > 0)
            .unwrap_or_else(|| self.current_abr_action().target_bitrate_kbps)
            .max(1);
        let allowed = ((f64::from(acked_kbps) * 0.95) / f64::from(media_kbps) - 1.0).clamp(0.0, 0.20);
        Some(allowed)
    }

    fn estimated_fec_overhead_ratio(&self) -> f64 {
        let eff_loss = self.effective_fec_loss_rate();
        if eff_loss <= 0.002 {
            return 0.0;
        }
        let mean_burst = self.burst_estimator.mean_burst_len();
        let cap = if mean_burst > 1.5 { 0.45 } else { 0.20 };
        let r = compute_parity_shards_for_burst(16, 1, eff_loss, mean_burst, None, false, false);
        (f64::from(r) / 16.0).clamp(0.0, cap)
    }

    fn sync_pacer_rate(&mut self, media_bitrate_kbps: u32) {
        self.sync_pacer_rate_with_acked(media_bitrate_kbps, self.recent_acked_kbps, true, false);
    }

    fn sync_pacer_rate_with_acked(
        &mut self,
        media_bitrate_kbps: u32,
        effective_acked: Option<u32>,
        allow_moderate_loss_cap: bool,
        unconstrained_wan_burst_headroom: bool,
    ) {
        // Give FramePacer exact headroom for `media * (1 + fec)` so parity overhead never backlogs
        // the pacer queue, while bounding total wire rate against `effective_acked` under genuine
        // congestion/policer overload. Tighten `wan_burst_mult` from `1.30` to `1.0` whenever
        // `target * 1.25 > acked` so we never hammer carrier policers at `1.625x`.
        let fec_ratio = self.estimated_fec_overhead_ratio();
        let floor_kbps = f64::from(media_bitrate_kbps).min(80_000.0);
        let wan_burst_mult = if unconstrained_wan_burst_headroom
            && effective_acked.is_none_or(|acked| {
                (f64::from(media_bitrate_kbps) * 1.25) <= f64::from(acked)
            })
        {
            1.30
        } else {
            1.0
        };
        let mut wire_target_kbps =
            ((f64::from(media_bitrate_kbps)) * (1.0 + fec_ratio) * wan_burst_mult)
                .round()
                .clamp(floor_kbps, 80_000.0) as u32;
        if (self.observed_loss_rate > gcc::GCC_SEVERE_LOSS_THRESHOLD
            || (allow_moderate_loss_cap && self.observed_loss_rate > 0.035)
            || self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Overusing)
            && let Some(acked_kbps) = effective_acked
            && acked_kbps > 0
        {
            let mult = pacer::effective_rate_multiplier(wire_target_kbps);
            let pacer_drain_cap = ((f64::from(acked_kbps)) * 0.98 / mult)
                .round()
                .max(f64::from(pacer::PACER_MIN_BITRATE_KBPS))
                as u32;
            wire_target_kbps = wire_target_kbps.min(pacer_drain_cap);
        }
        self.pacer.set_target_bitrate_kbps(wire_target_kbps);
    }

    pub fn pacer_rate_bps(&self) -> u64 {
        self.pacer.pacing_rate_bps()
    }

    pub fn pacer_queue_delay_ms(&self) -> u32 {
        self.pacer.queued_normal_delay_ms()
    }

    pub fn set_observed_loss_rate(&mut self, loss_rate: f64) {
        if loss_rate.is_finite() {
            self.observed_loss_rate = loss_rate.clamp(0.0, 1.0);
        }
    }

    pub fn evaluate_mode(
        &mut self,
        now: Instant,
        rtt: Duration,
        quic_loss_rate: f64,
        conn_max_datagram: Option<usize>,
    ) -> VideoTransportMode {
        self.evaluate_mode_with_seed(now, rtt, quic_loss_rate, conn_max_datagram, None)
    }

    /// Evaluates `StreamPerFrame <-> VelaRtc` routing and, on a `StreamPerFrame -> VelaRtc`
    /// transition, immediately seeds GCC and `FramePacer` from `stream_rate_hint` before the
    /// first `VelaRtc` frame is enqueued or paced.
    pub fn evaluate_mode_with_seed(
        &mut self,
        now: Instant,
        rtt: Duration,
        quic_loss_rate: f64,
        conn_max_datagram: Option<usize>,
        stream_rate_hint: Option<AbrAction>,
    ) -> VideoTransportMode {
        let prev_mode = self.router.current_mode();
        if !rtt.is_zero() {
            self.last_rtt = rtt;
        }
        // Decouple Rule 2 degrade detection from sticky FEC EWMA (`observed_loss_rate`):
        // pass fresh receiver wire loss (`recent_feedback_loss_rate`) when feedback arrived
        // within the last 1s so a single drained burst never lingers >2s to falsely trip Rule 2.
        let feedback_fresh = self
            .last_feedback_at
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_secs(1));
        let effective_loss =
            if prev_mode == VideoTransportMode::VelaRtc && self.feedback_received > 0 {
                if feedback_fresh {
                    self.recent_feedback_loss_rate
                } else {
                    0.0
                }
            } else {
                quic_loss_rate
            };
        let gcc_kbps = if prev_mode == VideoTransportMode::VelaRtc && self.feedback_received > 0 {
            Some(self.rate_ctrl.gcc().current_action().target_bitrate_kbps)
        } else {
            None
        };
        let next_mode = self.router.evaluate_with_diagnostics(
            now,
            rtt,
            effective_loss,
            quic_loss_rate,
            gcc_kbps,
            conn_max_datagram,
        );
        if prev_mode == VideoTransportMode::StreamPerFrame
            && next_mode == VideoTransportMode::VelaRtc
        {
            // Never seed `observed_loss_rate` from pre-RTC `StreamPerFrame` QUIC burst loss (which
            // immediately injects 40% FEC into a policed pipe before any real `0x18` feedback
            // arrives). Start cleanly at 0% FEC and let real `0x18` feedback converge in 1 RTT.
            self.observed_loss_rate = 0.0;
            self.recent_feedback_loss_rate = 0.0;
            self.last_feedback_at = None;
            if let Some(hint) = stream_rate_hint {
                self.seed_rate(hint.target_bitrate_kbps, hint.target_fps, now);
            } else {
                self.rate_ctrl
                    .on_mode_transition(prev_mode, next_mode, now, None);
                let action = self.current_abr_action();
                self.sync_pacer_rate(action.target_bitrate_kbps);
            }
        }
        if prev_mode == VideoTransportMode::VelaRtc
            && next_mode == VideoTransportMode::StreamPerFrame
        {
            let proven_acked = self.effective_acked_kbps(now);
            self.rate_ctrl
                .on_mode_transition(prev_mode, next_mode, now, proven_acked);
            self.pacer.reset_on_roam(now);
            self.nack_ring.clear();
            self.pli_pending_gop = None;
            self.observed_loss_rate = 0.0;
            self.recent_feedback_loss_rate = 0.0;
            self.last_feedback_at = None;
            self.burst_estimator.clear();
            self.last_proven_acked_kbps = None;
            self.last_acked_packet_sent_at = None;
            self.last_feedback_seq = None;
        }
        next_mode
    }

    pub fn video_transport_mode(&self) -> VideoTransportMode {
        self.router.current_mode()
    }

    /// Phase 1 (brief lock): snapshots current FEC/burst/ULP encode parameters so callers can
    /// perform RS/SIMD sharding via [`Self::prepare_video_frame_shards`] completely outside the
    /// sender mutex before committing via [`Self::enqueue_prepared_video_shards`].
    pub fn snapshot_video_encode_params(
        &self,
        header: &VideoFrameHeader,
        payload_len: usize,
        now: Instant,
    ) -> VideoEncodeParams {
        if self.pending_roam_idr && !header.is_keyframe() {
            return VideoEncodeParams {
                fec_loss_rate: 0.0,
                burst_mean_len: 1.0,
                max_fec_ratio: None,
                ulp_duplicate_idr_shard0: false,
                skip_obsolete_frame: true,
                immediate_needs_idr: true,
            };
        }
        if !header.is_keyframe() && header.gop_id < self.latest_gop_id {
            return VideoEncodeParams {
                fec_loss_rate: 0.0,
                burst_mean_len: 1.0,
                max_fec_ratio: None,
                ulp_duplicate_idr_shard0: false,
                skip_obsolete_frame: true,
                immediate_needs_idr: false,
            };
        }
        let mut fec_loss = self.effective_fec_loss_rate();
        if !header.is_disposable()
            && payload_len <= 2 * vela_protocol::RTC_MAX_SHARD_PAYLOAD_BYTES
            && self.observed_loss_rate > 0.0
        {
            fec_loss = fec_loss.max(0.003);
        }
        let max_fec_ratio = self.fec_congestion_ratio_cap(now);
        let burst_mean_len = self.burst_estimator.mean_burst_len();
        VideoEncodeParams {
            fec_loss_rate: fec_loss,
            burst_mean_len,
            max_fec_ratio,
            ulp_duplicate_idr_shard0: fec_loss > 0.002,
            skip_obsolete_frame: false,
            immediate_needs_idr: false,
        }
    }

    /// Phase 2 (LOCK-FREE): shards `[VideoFrameHeader || payload]` with SIMD FEC and ULP protection
    /// using the snapshot returned by [`Self::snapshot_video_encode_params`].
    pub fn prepare_video_frame_shards(
        header: &VideoFrameHeader,
        payload: &[u8],
        params: VideoEncodeParams,
    ) -> Result<Vec<PreparedShard>, ProtocolError> {
        if params.skip_obsolete_frame {
            return Ok(Vec::new());
        }
        shard_frame_with_fec_options(
            header,
            payload,
            params.fec_loss_rate,
            params.burst_mean_len,
            params.max_fec_ratio,
            params.ulp_duplicate_idr_shard0,
        )
    }

    /// Phase 3 (brief lock): commits pre-sharded video datagrams into the Micro-Burst pacer.
    /// Returns `Ok(true)` if a deduplicated PLI, roam IDR, or pacer overflow requests a keyframe.
    pub fn enqueue_prepared_video_shards(
        &mut self,
        header: &VideoFrameHeader,
        payload_len: usize,
        shards: Vec<PreparedShard>,
        now: Instant,
    ) -> Result<bool, ProtocolError> {
        if self.pending_roam_idr {
            if header.is_keyframe() {
                self.pending_roam_idr = false;
            } else {
                return Ok(true);
            }
        }
        let mut drop_prior_gop = true;
        if header.is_keyframe() && header.gop_id >= self.latest_gop_id {
            if header.gop_id > self.latest_gop_id {
                let prev_gop = self.latest_gop_id;
                let pli_recovery = self.pli_pending_gop.is_some()
                    || self.last_pli_handled_gop.is_some_and(|pg| pg >= prev_gop);
                let healthy_non_pli_rollover = !pli_recovery
                    && self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Normal
                    && self.observed_loss_rate <= 0.05;
                let backlog_limit = if healthy_non_pli_rollover {
                    Duration::from_millis(260)
                } else {
                    Duration::from_millis(120)
                };
                let severe_backlog = self.pacer.queued_normal_delay() > backlog_limit;
                let prior_idr_still_draining =
                    prev_gop > 0 && self.is_idr_draining_within_budget(prev_gop, now);
                // NEVER abort a still-draining IDR within `compute_idr_stall_budget_ms` (prevents
                // endless IDR abort spirals on 2–3 Mbps WAN links while preserving the new GOP).
                drop_prior_gop =
                    !prior_idr_still_draining && (prev_gop == 0 || pli_recovery || severe_backlog);
                self.latest_gop_id = header.gop_id;
                if drop_prior_gop {
                    self.pacer.drop_obsolete_gop(header.gop_id);
                    if header.gop_id > 0 {
                        self.nack_ring.on_ack_decoded(header.gop_id - 1, u32::MAX);
                    }
                } else if header.gop_id > 1 {
                    self.pacer.drop_obsolete_gop(header.gop_id - 1);
                    self.nack_ring.on_ack_decoded(header.gop_id - 2, u32::MAX);
                }
            }
            self.pacer_overflow_needs_idr = false;
            self.active_idr_gop_id = Some(header.gop_id);
            self.active_idr_enqueued_at = Some(now);
            self.active_idr_payload_bytes = payload_len;
            if self
                .pli_pending_gop
                .is_some_and(|pli_gop| header.gop_id > pli_gop)
            {
                self.pli_pending_gop = None;
            }
        } else if !header.is_keyframe() && header.gop_id < self.latest_gop_id {
            return Ok(self.take_needs_idr(now));
        }

        if shards.is_empty() {
            return Ok(self.take_needs_idr(now));
        }

        let parity_count = shards.iter().filter(|s| s.header.is_parity()).count() as u64;
        self.frames_enqueued = self.frames_enqueued.saturating_add(1);
        self.shards_enqueued = self.shards_enqueued.saturating_add(shards.len() as u64);
        self.parity_shards_enqueued = self.parity_shards_enqueued.saturating_add(parity_count);
        self.record_enqueued_bytes(payload_len, now);
        self.pacer
            .enqueue_frame_with_policy(shards, now, drop_prior_gop);
        if self.pacer.take_needs_idr() {
            self.pacer_overflow_needs_idr = true;
        }
        Ok(self.take_needs_idr(now))
    }

    /// Shards and enqueues one video frame into the Micro-Burst pacer with adaptive FEC.
    /// Returns `Ok(true)` if a deduplicated PLI for the active GOP requests a fresh keyframe.
    pub fn enqueue_video_frame(
        &mut self,
        header: &VideoFrameHeader,
        payload: &[u8],
        now: Instant,
    ) -> Result<bool, ProtocolError> {
        let params = self.snapshot_video_encode_params(header, payload.len(), now);
        if params.immediate_needs_idr {
            return Ok(true);
        }
        if params.skip_obsolete_frame {
            return Ok(self.take_needs_idr(now));
        }
        let shards = Self::prepare_video_frame_shards(header, payload, params)?;
        self.enqueue_prepared_video_shards(header, payload.len(), shards, now)
    }

    /// Polls the next paced datagram ready at `now`, stamping monotonic `transport_seq` and live
    /// `send_ts_us`, recording non-disposable original shards in the 1.5-RTT NACK ring.
    pub fn poll_next_datagram(&mut self, now: Instant) -> Result<Option<Bytes>, ProtocolError> {
        let Some(item) = self.pacer.poll_ready(now) else {
            return Ok(None);
        };
        let transport_seq = self.next_transport_seq;
        self.next_transport_seq = self.next_transport_seq.wrapping_add(1);
        let send_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        let wire = item
            .shard
            .encode_for_tx(transport_seq, send_ts_us, item.is_retransmit)?;
        self.record_sent_packet_size(transport_seq, wire.len(), now);

        if item.is_retransmit {
            self.retransmits_sent = self.retransmits_sent.saturating_add(1);
        } else if !item.shard.header.is_disposable() {
            self.nack_ring.record_sent(item.shard, now);
        }
        self.datagrams_sent = self.datagrams_sent.saturating_add(1);
        Ok(Some(wire))
    }

    pub fn next_send_deadline(&self) -> Option<Instant> {
        self.pacer.next_send_deadline()
    }

    /// Epoch-guarded [`Self::on_feedback`]: ignores feedback from an obsolete `path_epoch`.
    pub fn on_feedback_for_epoch(
        &mut self,
        epoch: u64,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> AbrAction {
        if epoch != self.rate_ctrl.path_epoch() {
            return self.current_abr_action();
        }
        self.on_feedback(feedback, now, rtt)
    }

    /// Processes a receiver `0x18 VideoFeedbackDatagram`: updates GCC ABR 3.0, updates pacing
    /// bitrate, prunes ACKed/expired NACK ring entries, enqueues urgent NACK retransmits, and
    /// records deduplicated PLI requests.
    pub fn on_feedback(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> AbrAction {
        self.feedback_received = self.feedback_received.saturating_add(1);
        if !rtt.is_zero() {
            self.last_rtt = rtt;
        }
        let sample_loss = feedback.loss_rate().clamp(0.0, 1.0);
        self.recent_feedback_loss_rate = sample_loss;
        self.last_feedback_at = Some(now);
        // Asymmetric EWMA: fast rise on loss onset (`0.45`), prompt recovery (`0.15`) from
        // transient congestion spikes while keeping gentle decay (`0.03`) only around the
        // `0.2%` FEC activation boundary (`1/512 = 0.195%` on 0.5% 5G links) so 5G never
        // locks into excessive 29% FEC overhead yet never flaps to R=0 on a 512-pkt dip.
        if sample_loss == 0.0 && self.observed_loss_rate < 1e-4 {
            self.observed_loss_rate = 0.0;
        } else if sample_loss >= self.observed_loss_rate {
            self.observed_loss_rate += (sample_loss - self.observed_loss_rate) * 0.45;
        } else {
            let decay = if self.observed_loss_rate > 0.012 {
                0.15
            } else {
                0.03
            };
            self.observed_loss_rate += (sample_loss - self.observed_loss_rate) * decay;
            if self.observed_loss_rate < 1e-4 {
                self.observed_loss_rate = 0.0;
            }
        }

        let _live_acked_kbps = self.update_acked_receive_kbps(feedback, now, rtt);
        let send_kbps = self
            .last_acked_packet_sent_at
            .and_then(|ts| self.wire_send_kbps_at(ts))
            .unwrap_or_else(|| self.current_send_kbps(now));
        let effective_acked_kbps = self.effective_acked_kbps(now);
        let fec_ratio = self.estimated_fec_overhead_ratio();
        let action = self.rate_ctrl.on_rtc_feedback_with_send_epoch(
            feedback,
            now,
            rtt,
            send_kbps,
            effective_acked_kbps,
            self.last_acked_packet_sent_at,
            fec_ratio,
            self.observed_loss_rate,
        );
        let allow_moderate_loss_cap = rtt < router::ROUTER_WAN_RTT_TRIGGER
            || self.rate_ctrl.gcc().is_recently_backed_off(now);
        let unconstrained_wan_burst_headroom = action.target_bitrate_kbps >= 14_000
            && rtt >= Duration::from_millis(50)
            && self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Normal
            && !self.rate_ctrl.gcc().is_recently_backed_off(now)
            && self.observed_loss_rate <= 0.05;
        self.sync_pacer_rate_with_acked(
            action.target_bitrate_kbps,
            effective_acked_kbps,
            allow_moderate_loss_cap,
            unconstrained_wan_burst_headroom,
        );

        let mut ack = (
            feedback.highest_decoded_gop_id,
            feedback.highest_decoded_frame_id,
        );
        if let Some((min_gop, min_frame)) = feedback
            .nack_entries
            .iter()
            .map(|e| (e.gop_id, e.frame_id))
            .min()
            && ack >= (min_gop, min_frame)
        {
            ack = if min_frame > 0 {
                (min_gop, min_frame - 1)
            } else if min_gop > 0 {
                (min_gop - 1, u32::MAX)
            } else {
                (0, 0)
            };
        }
        self.nack_ring.on_ack_decoded(ack.0, ack.1);
        self.nack_ring.prune_expired(now, rtt);

        if !feedback.nack_entries.is_empty() {
            let retransmits = self
                .nack_ring
                .handle_nack_entries(&feedback.nack_entries, now, rtt);
            for shard in retransmits {
                self.pacer.enqueue_retransmit(shard, now);
            }
        }

        if feedback.is_pli() {
            self.pli_received = self.pli_received.saturating_add(1);
            if feedback.pli_gop_id >= self.latest_gop_id
                && self.last_pli_handled_gop != Some(feedback.pli_gop_id)
            {
                self.pli_pending_gop = Some(feedback.pli_gop_id);
            }
        }

        action
    }

    pub fn has_pending_pli(&self) -> bool {
        self.pli_pending_gop.is_some()
    }

    pub fn latest_abr_action(&self) -> Option<AbrAction> {
        self.rate_ctrl.latest_rtc_action()
    }

    pub fn gcc(&self) -> &GccController {
        self.rate_ctrl.gcc()
    }

    pub fn rate_ctrl(&self) -> &UnifiedRateController {
        &self.rate_ctrl
    }

    pub fn router(&self) -> &AdaptiveVideoRouter {
        &self.router
    }

    pub fn reset_on_roam(&mut self, now: Instant) {
        self.pacer.reset_on_roam(now);
        self.nack_ring.clear();
        self.rate_ctrl.reset_on_roam(now);
        let action = self.current_abr_action();
        self.pacer
            .set_target_bitrate_kbps(action.target_bitrate_kbps);
        self.router.reset_on_roam(now);
        self.observed_loss_rate = 0.0;
        self.recent_feedback_loss_rate = 0.0;
        self.last_feedback_at = None;
        self.pli_pending_gop = None;
        self.last_pli_handled_gop = None;
        self.pending_roam_idr = true;
        self.pacer_overflow_needs_idr = false;
        self.active_idr_gop_id = None;
        self.active_idr_enqueued_at = None;
        self.active_idr_payload_bytes = 0;
        self.send_samples.clear();
        self.send_window_bytes = 0;
        self.sent_packet_ring.clear();
        self.acked_seq_tracker.clear();
        self.burst_estimator.clear();
        self.acked_samples.clear();
        self.acked_window_bytes = 0;
        self.acked_first_at = None;
        self.last_acked_at = None;
        self.recent_acked_kbps = None;
        self.last_proven_acked_kbps = None;
        self.last_acked_packet_sent_at = None;
        self.last_feedback_seq = None;
    }

    pub fn telemetry(&self) -> RtcSenderTelemetry {
        let action = self.current_abr_action();
        RtcSenderTelemetry {
            mode: self.router.current_mode(),
            mode_switches: self.router.mode_switches(),
            frames_enqueued: self.frames_enqueued,
            shards_enqueued: self.shards_enqueued,
            parity_shards_enqueued: self.parity_shards_enqueued,
            datagrams_sent: self.datagrams_sent,
            retransmits_sent: self.retransmits_sent,
            feedback_received: self.feedback_received,
            pli_received: self.pli_received,
            observed_loss_rate: self.observed_loss_rate,
            recent_feedback_loss_rate: self.recent_feedback_loss_rate,
            acked_receive_kbps: self.recent_acked_kbps,
            fec_overhead_pct: (self.estimated_fec_overhead_ratio() * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8,
            stream_locked: self.router.is_stream_locked(),
            target_bitrate_kbps: action.target_bitrate_kbps,
            target_fps: action.target_fps,
            bandwidth_usage: self.rate_ctrl.gcc().bandwidth_usage(),
            pending_pacer_shards: self.pacer.pending_len(),
            nack_ring_bytes: self.nack_ring.buffered_bytes(),
        }
    }

    fn is_idr_draining_within_budget(&self, gop_id: u32, now: Instant) -> bool {
        self.active_idr_gop_id == Some(gop_id)
            && self.pacer.is_draining_keyframe_for_gop(gop_id)
            && self.active_idr_enqueued_at.is_some_and(|enq_at| {
                let budget_ms = crate::compute_idr_stall_budget_ms(
                    self.last_rtt,
                    self.active_idr_payload_bytes,
                );
                now.saturating_duration_since(enq_at) < Duration::from_millis(budget_ms)
            })
    }

    fn take_needs_idr(&mut self, now: Instant) -> bool {
        if self.pacer_overflow_needs_idr {
            self.pacer_overflow_needs_idr = false;
            return true;
        }
        if let Some(pli_gop) = self.pli_pending_gop
            && self.last_pli_handled_gop != Some(pli_gop)
        {
            if self.is_idr_draining_within_budget(pli_gop, now) {
                return false;
            }
            self.last_pli_handled_gop = Some(pli_gop);
            self.pli_pending_gop = None;
            return true;
        }
        false
    }
}

/// Wire-encoded `0x18` feedback datagram paired with its commit token so callers only consume
/// NACK/PLI/TWCC state after local `send_datagram` succeeds.
#[derive(Debug, Clone)]
pub struct PreparedFeedbackDatagram {
    pub bytes: Bytes,
    pub token: FeedbackCommitToken,
}

/// Cohesive, clock-injectable receiver-side `vela-rtc` engine wrapping [`FrameReassembler`]
/// with live `recv_ts_us` stamping and `0x18` feedback datagram serialization.
pub struct RtcReceiverEngine {
    epoch: Instant,
    reassembler: FrameReassembler,
    feedback_sent: u64,
}

impl RtcReceiverEngine {
    pub fn new(now: Instant) -> Self {
        Self {
            epoch: now,
            reassembler: FrameReassembler::new(),
            feedback_sent: 0,
        }
    }

    pub fn on_shard_datagram(
        &mut self,
        datagram: &[u8],
        now: Instant,
    ) -> Result<Option<ReassembledFrame>, ProtocolError> {
        let (header, payload_slice) = VideoShardHeader::decode_datagram(datagram)?;
        let recv_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        self.reassembler.on_shard(
            header,
            Bytes::copy_from_slice(payload_slice),
            now,
            recv_ts_us,
        )
    }

    /// Zero-copy variant accepting owned `Bytes` directly from QUIC `read_datagram()`.
    pub fn on_shard_bytes(
        &mut self,
        datagram: Bytes,
        now: Instant,
    ) -> Result<Option<ReassembledFrame>, ProtocolError> {
        let (header, _) = VideoShardHeader::decode_datagram(&datagram)?;
        let payload = datagram.slice(VideoShardHeader::WIRE_LEN..);
        let recv_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        self.reassembler.on_shard(header, payload, now, recv_ts_us)
    }

    /// Prepares a wire-encoded `0x18` feedback datagram without consuming NACK/PLI/TWCC state.
    /// Call [`Self::commit_feedback`] strictly after `send_datagram` returns `Ok(())`.
    pub fn prepare_feedback_datagram(
        &mut self,
        now: Instant,
        rtt: Duration,
    ) -> Result<Option<PreparedFeedbackDatagram>, ProtocolError> {
        let Some(prepared) = self.reassembler.prepare_feedback(now, rtt) else {
            return Ok(None);
        };
        let mut buf = BytesMut::with_capacity(prepared.datagram.wire_len());
        prepared.datagram.encode(&mut buf)?;
        Ok(Some(PreparedFeedbackDatagram {
            bytes: buf.freeze(),
            token: prepared.token,
        }))
    }

    /// Commits a prepared feedback datagram after local `send_datagram` succeeded.
    pub fn commit_feedback(&mut self, token: FeedbackCommitToken) {
        if self.reassembler.commit_feedback(token) {
            self.feedback_sent = self.feedback_sent.saturating_add(1);
        }
    }

    pub fn poll_feedback_datagram(
        &mut self,
        now: Instant,
        rtt: Duration,
    ) -> Result<Option<Bytes>, ProtocolError> {
        let Some(prepared) = self.prepare_feedback_datagram(now, rtt)? else {
            return Ok(None);
        };
        self.commit_feedback(prepared.token);
        Ok(Some(prepared.bytes))
    }

    pub fn has_pending_pli_retry(&self) -> bool {
        self.reassembler.has_pending_pli_retry()
    }

    pub fn reset_on_roam(&mut self, _now: Instant) {
        self.reassembler.reset_on_roam();
    }

    pub fn stats(&self) -> ReassemblerStats {
        self.reassembler.stats()
    }

    pub fn observed_loss_rate(&self) -> f64 {
        self.reassembler.observed_loss_rate()
    }

    pub fn gilbert_elliott_estimate(&self) -> GilbertElliottEstimate {
        self.reassembler.gilbert_elliott_estimate()
    }

    pub fn estimated_jitter(&self) -> Duration {
        self.reassembler.estimated_jitter()
    }

    pub fn feedback_sent(&self) -> u64 {
        self.feedback_sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::{
        RTC_FEEDBACK_FLAG_PLI, RTC_MAX_DATAGRAM_BYTES, ShardNackEntry, VIDEO_FLAG_KEYFRAME,
        VideoCodec,
    };

    fn make_frame(
        gop_id: u32,
        frame_id: u32,
        is_keyframe: bool,
        len: usize,
    ) -> (VideoFrameHeader, Vec<u8>) {
        let header = VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_666,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if is_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 },
        };
        let payload: Vec<u8> = (0..len)
            .map(|i| ((i as u32).wrapping_mul(31).wrapping_add(frame_id) & 0xFF) as u8)
            .collect();
        (header, payload)
    }

    #[test]
    fn sender_and_receiver_engines_roundtrip_zero_loss_and_single_loss_fec() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(20_000, 50_000, 120, RtcRoutingPolicy::Auto, t0);
        let mut receiver = RtcReceiverEngine::new(t0);

        // 1. Zero loss => strictly 0 parity shards (R == 0), every datagram <= 1080 B.
        let (hdr0, pay0) = make_frame(1, 0, true, 6_000);
        assert!(!sender.enqueue_video_frame(&hdr0, &pay0, t0).unwrap());
        assert_eq!(sender.telemetry().parity_shards_enqueued, 0);

        let mut now = t0;
        let mut assembled = None;
        while let Some(due) = sender.next_send_deadline() {
            if due > now {
                now = due;
            }
            if let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                assert!(dg.len() <= RTC_MAX_DATAGRAM_BYTES);
                if let Some(frame) = receiver
                    .on_shard_bytes(dg, now + Duration::from_millis(2))
                    .unwrap()
                {
                    assembled = Some(frame);
                }
            }
        }
        let frame0 = assembled.expect("zero-loss frame must reassemble");
        assert_eq!(frame0.header, hdr0);
        assert_eq!(frame0.payload.as_ref(), pay0.as_slice());
        assert!(!frame0.recovered_by_fec);

        // 2. 1% loss => FEC parity generated; drop shard 0 (which carries VideoFrameHeader)
        //    and verify 0-RTT FEC recovers the complete frame cleanly!
        sender.set_observed_loss_rate(0.01);
        let (hdr1, pay1) = make_frame(1, 1, false, 4_000);
        assert!(!sender.enqueue_video_frame(&hdr1, &pay1, now).unwrap());
        assert!(sender.telemetry().parity_shards_enqueued > 0);

        let mut dropped_first = false;
        let mut assembled1 = None;
        while let Some(due) = sender.next_send_deadline() {
            if due > now {
                now = due;
            }
            if let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                assert!(dg.len() <= RTC_MAX_DATAGRAM_BYTES);
                if !dropped_first {
                    dropped_first = true;
                    continue;
                }
                if let Some(frame) = receiver
                    .on_shard_bytes(dg, now + Duration::from_millis(20))
                    .unwrap()
                {
                    assembled1 = Some(frame);
                }
            }
        }
        let frame1 = assembled1.expect("single lost shard must recover via 0-RTT FEC");
        assert_eq!(frame1.header, hdr1);
        assert_eq!(frame1.payload.as_ref(), pay1.as_slice());
        assert!(frame1.recovered_by_fec);

        // Feedback roundtrip decodes cleanly and feeds GCC.
        let fb_bytes = receiver
            .poll_feedback_datagram(now + Duration::from_millis(30), Duration::from_millis(40))
            .unwrap()
            .expect("feedback datagram due");
        assert!(fb_bytes.len() <= RTC_MAX_DATAGRAM_BYTES);
        let fb = VideoFeedbackDatagram::decode(&fb_bytes).unwrap();
        let act = sender.on_feedback(
            &fb,
            now + Duration::from_millis(50),
            Duration::from_millis(40),
        );
        assert!(act.target_bitrate_kbps >= 2_000);
        assert_eq!(sender.telemetry().feedback_received, 1);
    }

    #[test]
    fn sender_engine_pli_deduplication_and_nack_retransmit_priority() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(20_000, 50_000, 60, RtcRoutingPolicy::Auto, t0);

        let (hdr, pay) = make_frame(1, 0, true, 4_000);
        assert!(!sender.enqueue_video_frame(&hdr, &pay, t0).unwrap());

        let mut now = t0;
        let mut sent_dgs = Vec::new();
        while let Some(due) = sender.next_send_deadline() {
            if due > now {
                now = due;
            }
            if let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                sent_dgs.push(dg);
            }
        }
        assert!(sent_dgs.len() >= 4);

        // Send feedback with both a NACK for shard 0 and a PLI for GOP 1.
        let fb = VideoFeedbackDatagram {
            flags: RTC_FEEDBACK_FLAG_PLI,
            feedback_seq: 1,
            echo_send_ts_us: 0,
            hold_time_us: 0,
            highest_decoded_gop_id: 0,
            highest_decoded_frame_id: 0,
            pli_gop_id: 1,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: vec![ShardNackEntry {
                gop_id: 1,
                frame_id: 0,
                block_idx: 0,
                base_shard_idx: 0,
                missing_bitmap: 0b1, // shard 0
            }],
        };
        let t_fb = now + Duration::from_millis(40);
        let _ = sender.on_feedback(&fb, t_fb, Duration::from_millis(40));
        assert!(sender.has_pending_pli());

        // Urgent NACK retransmit must drain cleanly with RETRANSMIT flag set.
        let rtx = sender
            .poll_next_datagram(t_fb)
            .unwrap()
            .expect("NACK retransmit must be immediately ready");
        let (rtx_hdr, _) = VideoShardHeader::decode_datagram(&rtx).unwrap();
        assert!(rtx_hdr.is_retransmit());
        assert_eq!(rtx_hdr.shard_idx, 0);
        assert_eq!(sender.telemetry().retransmits_sent, 1);

        // First subsequent P-frame in GOP 1 reports needs_idr = true; duplicate PLI for GOP 1 is deduplicated!
        let (p1, p1_pay) = make_frame(1, 1, false, 1_200);
        assert!(sender.enqueue_video_frame(&p1, &p1_pay, t_fb).unwrap());
        let _ = sender.on_feedback(
            &fb,
            t_fb + Duration::from_millis(20),
            Duration::from_millis(40),
        );
        let (p2, p2_pay) = make_frame(1, 2, false, 1_200);
        assert!(
            !sender
                .enqueue_video_frame(&p2, &p2_pay, t_fb + Duration::from_millis(25))
                .unwrap(),
            "duplicate PLI for same GOP 1 must not trigger IDR storm"
        );

        // Roam reset clears queues & state cleanly.
        sender.reset_on_roam(t_fb + Duration::from_millis(30));
        assert_eq!(sender.telemetry().pending_pacer_shards, 0);
        assert_eq!(sender.telemetry().nack_ring_bytes, 0);
    }

    #[test]
    fn sender_engine_mode_switch_seeds_gcc_and_pacer_without_rate_spike() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(20_000, 50_000, 120, RtcRoutingPolicy::Auto, t0);
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        sender.set_target_caps(50_000, 120);
        assert_eq!(sender.telemetry().target_bitrate_kbps, 20_000);
        assert_eq!(sender.telemetry().target_fps, 120);

        let stream_converged = AbrAction {
            target_bitrate_kbps: 2_000,
            target_fps: 30,
        };
        // Simulate 325ms relay sustaining >= 2s -> switches StreamPerFrame -> VelaRtc and
        // immediately inherits (2_000 kbps, 30 fps) before the first RTC frame is enqueued.
        assert_eq!(
            sender.evaluate_mode_with_seed(
                t0,
                Duration::from_millis(325),
                0.0,
                Some(1150),
                Some(stream_converged),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            sender.evaluate_mode_with_seed(
                t0 + Duration::from_secs(2),
                Duration::from_millis(325),
                0.0,
                Some(1150),
                Some(stream_converged),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(sender.latest_abr_action(), Some(stream_converged));
        assert_eq!(sender.telemetry().target_bitrate_kbps, 2_000);
        assert_eq!(sender.telemetry().target_fps, 30);

        // Also verify sustained real loss (>= 1.5% for >= 1.5s) on 35ms 5G smoothly enters VelaRtc
        // inheriting a converged 8_500 kbps / 60 fps StreamPerFrame rate without spiking to 20 Mbps.
        let mut sender_5g = RtcSenderEngine::new(20_000, 50_000, 120, RtcRoutingPolicy::Auto, t0);
        sender_5g.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        sender_5g.set_target_caps(50_000, 120);
        let hint_5g = AbrAction {
            target_bitrate_kbps: 8_500,
            target_fps: 60,
        };
        assert_eq!(
            sender_5g.evaluate_mode_with_seed(
                t0,
                Duration::from_millis(35),
                0.02,
                Some(1150),
                Some(hint_5g),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(
            sender_5g.evaluate_mode_with_seed(
                t0 + Duration::from_millis(1_500),
                Duration::from_millis(35),
                0.02,
                Some(1150),
                Some(hint_5g),
            ),
            VideoTransportMode::VelaRtc
        );
        assert_eq!(sender_5g.latest_abr_action(), Some(hint_5g));
        assert_eq!(sender_5g.telemetry().target_bitrate_kbps, 8_500);
        assert_eq!(sender_5g.telemetry().target_fps, 60);
    }

    #[test]
    fn sender_engine_drained_burst_with_clean_feedback_never_trips_rule2_lock() {
        // Reproduce live 05:16:43.591 -> 05:16:45.905Z regression:
        // After a single burst loss spikes sticky FEC `observed_loss_rate`, fresh `0%` feedback
        // must immediately clear Rule 2's degrade timer instead of letting sticky FEC EWMA decay
        // kick `VelaRtc` back to `StreamPerFrame` 2 seconds later!
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(9_000, 50_000, 120, RtcRoutingPolicy::Auto, t0);
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        let hint = AbrAction {
            target_bitrate_kbps: 2_800,
            target_fps: 60,
        };
        let _ = sender.evaluate_mode_with_seed(
            t0,
            Duration::from_millis(36),
            0.03,
            Some(1150),
            Some(hint),
        );
        let t_rtc = t0 + Duration::from_millis(1_500);
        assert_eq!(
            sender.evaluate_mode_with_seed(
                t_rtc,
                Duration::from_millis(36),
                0.03,
                Some(1150),
                Some(hint),
            ),
            VideoTransportMode::VelaRtc
        );

        // Single burst feedback reports 12% loss -> sticky FEC EWMA rises, Rule 2 timer starts.
        let burst_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 0,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.12),
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
        };
        let _ = sender.on_feedback(
            &burst_fb,
            t_rtc + Duration::from_millis(200),
            Duration::from_millis(36),
        );
        assert_eq!(
            sender.evaluate_mode_with_seed(
                t_rtc + Duration::from_millis(250),
                Duration::from_millis(36),
                0.0,
                Some(1150),
                None,
            ),
            VideoTransportMode::VelaRtc
        );

        // Next feedback 400ms later reports 0% real wire loss; even though sticky FEC EWMA
        // (`observed_loss_rate`) is still > 4%, Rule 2 must NOT kick VelaRtc out 2s later!
        let clean_fb = VideoFeedbackDatagram {
            feedback_seq: 2,
            loss_rate_q16: 0,
            ..burst_fb
        };
        let _ = sender.on_feedback(
            &clean_fb,
            t_rtc + Duration::from_millis(600),
            Duration::from_millis(34),
        );
        assert!(
            sender.telemetry().observed_loss_rate > 0.03,
            "FEC EWMA keeps protective parity alive during clean tail"
        );
        assert_eq!(sender.telemetry().recent_feedback_loss_rate, 0.0);

        for step in 1..=10u64 {
            let ti = t_rtc + Duration::from_millis(600 + step * 250);
            let _ = sender.on_feedback(&clean_fb, ti, Duration::from_millis(34));
            assert_eq!(
                sender.evaluate_mode_with_seed(
                    ti,
                    Duration::from_millis(34),
                    0.0,
                    Some(1150),
                    None
                ),
                VideoTransportMode::VelaRtc,
                "clean 0% wire feedback must never trip Rule 2 degrade lock (step={step})"
            );
        }
        assert!(!sender.telemetry().stream_locked);
    }

    #[test]
    fn sender_entry_never_seeds_40pct_fec_from_quic_loss_and_caps_policer_fec_at_20pct() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(10_000, 50_000, 60, RtcRoutingPolicy::Auto, t0);
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        // Enter VelaRtc after 1.5s of 25% StreamPerFrame burst loss on 30ms 5G.
        let _ = sender.evaluate_mode(t0, Duration::from_millis(30), 0.25, Some(1150));
        let t_rtc = t0 + Duration::from_millis(1_500);
        assert_eq!(
            sender.evaluate_mode(t_rtc, Duration::from_millis(30), 0.25, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        // Zero-feedback entry MUST start at 0% FEC (never 40% parity bomb from pre-RTC loss!).
        assert_eq!(sender.telemetry().fec_overhead_pct, 0);

        // Under severe 30% policer loss, FEC overhead MUST stay capped <= 20%.
        sender.set_observed_loss_rate(0.30);
        assert!(
            sender.telemetry().fec_overhead_pct <= 20,
            "policer FEC must stay <= 20%, got {}%",
            sender.telemetry().fec_overhead_pct
        );

        // Exiting back to clean LAN StreamPerFrame clears stale `observed_loss_rate` completely.
        let t_lan = t_rtc + Duration::from_secs(1);
        let _ = sender.evaluate_mode(t_lan, Duration::from_millis(5), 0.0, Some(1150));
        assert_eq!(
            sender.evaluate_mode(
                t_lan + Duration::from_secs(5),
                Duration::from_millis(5),
                0.0,
                Some(1150),
            ),
            VideoTransportMode::StreamPerFrame
        );
        assert_eq!(sender.telemetry().fec_overhead_pct, 0);
        assert_eq!(sender.telemetry().observed_loss_rate, 0.0);
    }

    #[test]
    fn sender_static_stop_to_idr_burst_does_not_guillotine_gcc_rate() {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);
        let one_way = rtt / 2;
        let mut sender = RtcSenderEngine::new(
            20_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        let mut receiver = RtcReceiverEngine::new(t0);

        #[derive(Eq, PartialEq)]
        struct Pkt {
            at: Instant,
            seq: u64,
            bytes: Bytes,
        }
        impl Ord for Pkt {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.at
                    .cmp(&other.at)
                    .then_with(|| self.seq.cmp(&other.seq))
            }
        }
        impl PartialOrd for Pkt {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let mut fwd: BinaryHeap<Reverse<Pkt>> = BinaryHeap::new();
        let mut rev: BinaryHeap<Reverse<Pkt>> = BinaryHeap::new();
        let mut order = 0u64;
        let mut now = t0;
        let mut min_kbps = u32::MAX;

        // 1.0s of 60fps 1 KB static frames (~480 kbps) followed by a 170 KB IDR burst + 0.5s motion.
        for fid in 0..90u32 {
            let frame_at = t0 + Duration::from_micros(u64::from(fid) * 16_667);
            while now < frame_at {
                let next = now + Duration::from_millis(2);
                now = next.min(frame_at);
                while let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                    order += 1;
                    fwd.push(Reverse(Pkt {
                        at: now + one_way,
                        seq: order,
                        bytes: dg,
                    }));
                }
                while fwd.peek().is_some_and(|p| p.0.at <= now) {
                    let pkt = fwd.pop().unwrap().0;
                    let _ = receiver.on_shard_bytes(pkt.bytes, now).unwrap();
                    if let Some(fb) = receiver.poll_feedback_datagram(now, rtt).unwrap() {
                        order += 1;
                        rev.push(Reverse(Pkt {
                            at: now + one_way,
                            seq: order,
                            bytes: fb,
                        }));
                    }
                }
                while rev.peek().is_some_and(|p| p.0.at <= now) {
                    let pkt = rev.pop().unwrap().0;
                    let fb = VideoFeedbackDatagram::decode(&pkt.bytes).unwrap();
                    let act = sender.on_feedback(&fb, now, rtt);
                    min_kbps = min_kbps.min(act.target_bitrate_kbps);
                }
            }
            let (gop_id, is_key, len) = if fid == 60 {
                (2, true, 170_000)
            } else if fid > 60 {
                (2, false, 18_000)
            } else {
                (1, fid == 0, 1_000)
            };
            let (hdr, pay) = make_frame(gop_id, fid, is_key, len);
            let _ = sender.enqueue_video_frame(&hdr, &pay, now).unwrap();
        }
        assert!(
            min_kbps >= 18_000,
            "static stop -> 170 KB IDR burst must not guillotine GCC rate: min_kbps={min_kbps}"
        );
    }

    #[test]
    fn healthy_non_pli_keyframe_with_180ms_backlog_preserves_prior_gop_tail() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            20_000,
            30_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        let _ = sender.evaluate_mode(t0, Duration::from_millis(240), 0.0, Some(1150));

        // Seed ~180ms of queued healthy GOP 1 shards at 20 Mbps * 1.25 = 25 Mbps (3.125 KB/ms -> ~562 KB).
        let (k1, k1p) = make_frame(1, 0, true, 180_000);
        let _ = sender.enqueue_video_frame(&k1, &k1p, t0).unwrap();
        for fid in 1..=7u32 {
            let (p, pp) = make_frame(1, fid, false, 58_000);
            let _ = sender.enqueue_video_frame(&p, &pp, t0).unwrap();
        }
        let delay_ms = sender.pacer_queue_delay_ms();
        assert!(
            (130..=250).contains(&delay_ms),
            "expected ~180ms queued delay for test setup, got {delay_ms}ms"
        );

        // Healthy non-PLI GOP 2 keyframe arrives -> MUST preserve GOP 1 tail FIFO ahead of GOP 2.
        let (k2, k2p) = make_frame(2, 8, true, 90_000);
        let _ = sender.enqueue_video_frame(&k2, &k2p, t0).unwrap();
        let first_dg = sender
            .poll_next_datagram(t0)
            .unwrap()
            .expect("queued shard");
        let (sh, _) = vela_protocol::VideoShardHeader::decode_datagram(&first_dg).unwrap();
        assert_eq!(
            sh.gop_id, 1,
            "healthy 180ms rollover must keep draining GOP 1 tail FIFO"
        );

        // Under PLI recovery, obsolete GOP must still be dropped immediately.
        let pli_fb = VideoFeedbackDatagram {
            flags: vela_protocol::RTC_FEEDBACK_FLAG_PLI,
            feedback_seq: 1,
            echo_send_ts_us: 0,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 0,
            pli_gop_id: 2,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
        };
        let _ = sender.on_feedback(&pli_fb, t0, Duration::from_millis(240));
        let (k3, k3p) = make_frame(3, 9, true, 60_000);
        let _ = sender.enqueue_video_frame(&k3, &k3p, t0).unwrap();
        let next_dg = sender.poll_next_datagram(t0).unwrap().expect("GOP 3 shard");
        let (sh3, _) = vela_protocol::VideoShardHeader::decode_datagram(&next_dg).unwrap();
        assert_eq!(
            sh3.gop_id, 3,
            "PLI recovery keyframe must drop obsolete prior GOP immediately"
        );
    }

    #[test]
    fn on_path_changed_resets_pacer_rejects_stale_epoch_and_requests_new_gop_idr() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            45_000,
            50_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(1, 1080, 0x03, true);
        let _ = sender.evaluate_mode(t0, Duration::from_millis(2), 0.0, Some(1080));
        assert!(sender.pacer_rate_bps() > 40_000_000);

        let t1 = t0 + Duration::from_millis(500);
        assert!(sender.on_path_changed(1, 4_000, 30, t1));
        assert_eq!(sender.path_epoch(), 1);
        assert_eq!(sender.current_abr_action().target_bitrate_kbps, 4_000);
        assert!(
            sender.pacer_rate_bps() <= 5_000_000,
            "pacer must immediately reset to new 4 Mbps seed, got {} bps",
            sender.pacer_rate_bps()
        );
        assert!(sender.has_pending_roam_idr());

        // Stale epoch 0 feedback must not overwrite epoch 1 rate state.
        let stale_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 9,
            echo_send_ts_us: 1000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 9,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
        };
        let after_stale = sender.on_feedback_for_epoch(0, &stale_fb, t1, Duration::from_millis(2));
        assert_eq!(after_stale.target_bitrate_kbps, 4_000);

        // Next non-keyframe after roam MUST demand a new GOP IDR and keep pending_roam_idr set.
        let (p_hdr, p_pay) = make_frame(1, 2, false, 1024);
        assert!(sender.enqueue_video_frame(&p_hdr, &p_pay, t1).unwrap());
        assert!(sender.has_pending_roam_idr());

        // Keyframe clears pending_roam_idr cleanly.
        let (k_hdr, k_pay) = make_frame(2, 1, true, 1024);
        let _ = sender.enqueue_video_frame(&k_hdr, &k_pay, t1).unwrap();
        assert!(!sender.has_pending_roam_idr());
    }

    #[test]
    fn acked_seq_tracker_counts_out_of_order_shards_once_without_double_counting() {
        // Reproduce live cellular WAN bug where out-of-order shards arriving in subsequent 0x18
        // feedback datagrams were discarded by `seq > prev_highest`, underreporting `acked` by 50%.
        let mut tracker = AckedSeqTracker::default();
        assert!(tracker.mark_acked(105));
        assert!(!tracker.mark_acked(105));
        // Earlier seqs arriving out-of-order MUST be counted once, never discarded or double-counted.
        assert!(tracker.mark_acked(101));
        assert!(tracker.mark_acked(102));
        assert!(tracker.mark_acked(103));
        assert!(tracker.mark_acked(104));
        assert!(!tracker.mark_acked(101));
        assert!(!tracker.mark_acked(104));
        assert!(tracker.is_acked(101));
        assert!(tracker.is_acked(105));
        assert!(!tracker.is_acked(100));

        // End-to-end RtcSenderEngine check: send 40 shards (~43 KB) over 400ms (~860 kbps),
        // acknowledging even seqs in odd feedbacks and odd seqs in even feedbacks (out of order).
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            6_000,
            25_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(1, 1080, 0x03, true);
        let _ = sender.evaluate_mode(t0, Duration::from_millis(25), 0.0, Some(1080));

        let mut sent_seqs = Vec::new();
        for f in 1..=20u32 {
            let now = t0 + Duration::from_millis(u64::from(f) * 20);
            let (hdr, pay) = make_frame(1, f, f == 1, 2_000);
            let _ = sender.enqueue_video_frame(&hdr, &pay, now).unwrap();
            while let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                let (shdr, _) = VideoShardHeader::decode_datagram(&dg).unwrap();
                sent_seqs.push((shdr.transport_seq, shdr.send_ts_us, now));
            }
        }
        assert!(sent_seqs.len() >= 40);

        let mut fb_seq = 1u32;
        for chunk in sent_seqs.chunks(4) {
            if chunk.len() < 4 {
                break;
            }
            // Deliver seqs [2, 3] first, then out-of-order [0, 1] in the next feedback datagram.
            let t_fb1 = chunk[3].2 + Duration::from_millis(12);
            let fb1 = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: fb_seq,
                echo_send_ts_us: chunk[3].1,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: 1,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: vec![
                    vela_protocol::TwccArrivalSample {
                        transport_seq: chunk[2].0,
                        send_ts_us: chunk[2].1,
                        recv_ts_us: chunk[2].1 + 12_000,
                    },
                    vela_protocol::TwccArrivalSample {
                        transport_seq: chunk[3].0,
                        send_ts_us: chunk[3].1,
                        recv_ts_us: chunk[3].1 + 12_000,
                    },
                ],
                nack_entries: Vec::new(),
            };
            fb_seq += 1;
            let _ = sender.on_feedback(&fb1, t_fb1, Duration::from_millis(25));

            let t_fb2 = t_fb1 + Duration::from_millis(4);
            let fb2 = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: fb_seq,
                echo_send_ts_us: chunk[1].1,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: 1,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: vec![
                    vela_protocol::TwccArrivalSample {
                        transport_seq: chunk[0].0,
                        send_ts_us: chunk[0].1,
                        recv_ts_us: chunk[0].1 + 16_000,
                    },
                    vela_protocol::TwccArrivalSample {
                        transport_seq: chunk[1].0,
                        send_ts_us: chunk[1].1,
                        recv_ts_us: chunk[1].1 + 16_000,
                    },
                    // Duplicate of chunk[3] must NOT be double-counted.
                    vela_protocol::TwccArrivalSample {
                        transport_seq: chunk[3].0,
                        send_ts_us: chunk[3].1,
                        recv_ts_us: chunk[3].1 + 12_000,
                    },
                ],
                nack_entries: Vec::new(),
            };
            fb_seq += 1;
            let _ = sender.on_feedback(&fb2, t_fb2, Duration::from_millis(25));
        }
        let acked = sender
            .telemetry()
            .acked_receive_kbps
            .expect("acked_receive_kbps must be populated");
        // Previously out-of-order [0, 1] were discarded, dropping acked to ~420 kbps.
        // With the sliding bitmap, all 40 shards (~840 kbps) are accurately counted once.
        assert!(
            (700..=1_100).contains(&acked),
            "out-of-order cellular shards must be counted accurately once (~840 kbps), got {acked} kbps"
        );
    }

    #[test]
    fn still_draining_idr_is_never_aborted_within_stall_budget_and_pacer_overflow_requests_idr() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            2_000,
            20_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            vela_protocol::RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        let rtt = Duration::from_millis(40);
        sender.evaluate_mode(t0, rtt, 0.0, Some(1150));

        // 150 KB IDR at 2 Mbps -> compute_idr_stall_budget_ms(40ms, 150_000) = 1_160ms.
        let idr_payload = vec![0x5Au8; 150_000];
        let idr1 = VideoFrameHeader {
            codec: vela_protocol::VideoCodec::Hevc,
            flags: vela_protocol::VIDEO_FLAG_KEYFRAME,
            gop_id: 1,
            frame_id: 1,
            width: 1920,
            height: 1080,
            pts_us: 1_000,
        };
        let needs_idr = sender.enqueue_video_frame(&idr1, &idr_payload, t0).unwrap();
        assert!(!needs_idr);
        let idr1_shards = sender.pacer.normal_len();
        assert!(idr1_shards > 100);

        // 250ms later (< 1_160ms stall budget), even if a PLI-driven keyframe (GOP 2) arrives,
        // the still-draining GOP 1 IDR MUST NOT be aborted mid-drain!
        let t_early = t0 + Duration::from_millis(250);
        let idr2 = VideoFrameHeader {
            gop_id: 2,
            frame_id: 2,
            pts_us: 251_000,
            ..idr1
        };
        let _ = sender
            .enqueue_video_frame(&idr2, &idr_payload[..40_000], t_early)
            .unwrap();
        assert!(
            sender.pacer.has_pending_keyframe_for_gop(1),
            "still-draining GOP 1 IDR must NOT be aborted within compute_idr_stall_budget_ms"
        );
        assert!(
            sender.pacer.has_pending_keyframe_for_gop(2),
            "new GOP 2 IDR must also remain queued cleanly behind draining GOP 1 IDR"
        );

        // Once stall budget expires (> 1_160ms), a genuinely stalled IDR CAN be aborted by GOP 3.
        let t_late = t0 + Duration::from_millis(1_300);
        let idr3 = VideoFrameHeader {
            gop_id: 3,
            frame_id: 3,
            pts_us: 1_301_000,
            ..idr1
        };
        let _ = sender
            .enqueue_video_frame(&idr3, &idr_payload[..30_000], t_late)
            .unwrap();
        assert!(
            !sender.pacer.has_pending_keyframe_for_gop(1),
            "genuinely stalled GOP 1 IDR past stall budget should be evicted"
        );

        // Pacer normal_queue overflow on reference P-frames MUST fence GOP 3 and return Ok(true)
        // (`needs_idr = true`) to the caller instead of silently shredding a mid-GOP P-frame.
        let p_payload = vec![0x3Cu8; 25_000];
        let mut saw_overflow_idr_req = false;
        for fid in 4..=160u32 {
            let phdr = VideoFrameHeader {
                codec: vela_protocol::VideoCodec::Hevc,
                flags: 0,
                gop_id: 3,
                frame_id: fid,
                width: 1920,
                height: 1080,
                pts_us: 1_301_000 + u64::from(fid) * 16_666,
            };
            if sender
                .enqueue_video_frame(
                    &phdr,
                    &p_payload,
                    t_late + Duration::from_millis(u64::from(fid)),
                )
                .unwrap()
            {
                saw_overflow_idr_req = true;
                break;
            }
        }
        assert!(
            saw_overflow_idr_req,
            "normal_queue reference P-frame overflow must signal needs_idr=true to RtcSenderEngine"
        );
    }

    #[test]
    fn sent_packet_ring_handles_u32_wraparound_and_exact_window_rate() {
        let t0 = Instant::now();
        let mut ring = SentPacketRing::new(t0);
        // Record 500 packets straddling u32::MAX -> 0 wraparound (1000 B every 1ms = 8 Mbps).
        let start_seq = u32::MAX - 200;
        for i in 0..500u32 {
            let seq = start_seq.wrapping_add(i);
            ring.record(seq, 1_000, t0 + Duration::from_millis(u64::from(i)));
        }
        let t_end = t0 + Duration::from_millis(499);
        // Lookup across wrap boundary is O(1) and exact.
        assert_eq!(ring.lookup(u32::MAX, t_end), Some((1_000, t0 + Duration::from_millis(200))));
        assert_eq!(ring.lookup(0, t_end), Some((1_000, t0 + Duration::from_millis(201))));
        assert_eq!(ring.lookup(start_seq.wrapping_sub(1), t_end), None);
        let kbps = ring.wire_send_kbps_at(t_end).expect("window rate");
        assert!(
            (7_800..=8_200).contains(&kbps),
            "expected ~8000 kbps wire send rate across wraparound, got {kbps}"
        );
        // O(1) generation clear invalidates all previous slots immediately.
        ring.clear();
        assert_eq!(ring.lookup(0, t_end), None);
    }

    #[test]
    fn two_phase_lock_free_encode_and_tightened_wan_burst_mult() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            20_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        let _ = sender.evaluate_mode(t0, Duration::from_millis(80), 0.0, Some(1150));

        // 2-phase lock-free encode roundtrip matches enqueue_video_frame cleanly.
        let (hdr, pay) = make_frame(1, 0, true, 24_000);
        let params = sender.snapshot_video_encode_params(&hdr, pay.len(), t0);
        assert!(!params.skip_obsolete_frame && !params.immediate_needs_idr);
        let shards = RtcSenderEngine::prepare_video_frame_shards(&hdr, &pay, params).unwrap();
        assert!(!shards.is_empty());
        assert!(!sender.enqueue_prepared_video_shards(&hdr, pay.len(), shards, t0).unwrap());
        assert_eq!(sender.telemetry().frames_enqueued, 1);

        // Tightened `wan_burst_mult`: when `target * 1.25 > acked` (20_000 * 1.25 = 25_000 > 18_000),
        // `wan_burst_mult` MUST stay `1.0` (never 1.30x = 32.5 Mbps hammering a 18 Mbps policer!).
        sender.sync_pacer_rate_with_acked(20_000, Some(18_000), false, true);
        let tight_rate_bps = sender.pacer_rate_bps();
        assert!(
            tight_rate_bps <= 26_000_000,
            "when target*1.25 > acked, wan_burst_mult must tighten to 1.0 (<=25 Mbps), got {tight_rate_bps} bps"
        );
        // When `acked >= target * 1.25` (30_000 >= 25_000), unconstrained 1.30x headroom is allowed.
        sender.sync_pacer_rate_with_acked(20_000, Some(30_000), false, true);
        let headroom_rate_bps = sender.pacer_rate_bps();
        assert!(
            headroom_rate_bps > tight_rate_bps,
            "when acked >= target*1.25, unconstrained WAN headroom should apply: {headroom_rate_bps} vs {tight_rate_bps}"
        );
    }

    #[test]
    fn sender_burst_estimator_ignores_startup_underflow_and_saturated_twcc_evictions() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);
        let mut ring = SentPacketRing::new(t0);
        let mut acked = AckedSeqTracker::default();
        let mut est = SenderBurstEstimator::default();

        // 1. Startup (< 24 packets sent): seq 1..=16 acked. `highest - 24` wraps below 0,
        //    which MUST NOT scan non-existent seqs as a phantom burst.
        for seq in 1..=16u32 {
            let ts = t0 + Duration::from_millis(u64::from(seq));
            ring.record(seq, 1_000, ts);
            acked.mark_acked(seq);
        }
        est.advance(&acked, &ring, t0 + Duration::from_millis(300), rtt, None);
        assert_eq!(est.mean_burst_len(), 1.0);

        // Advance past 40 packets with 100% delivery -> still strictly B=1.0.
        for seq in 17..=48u32 {
            let ts = t0 + Duration::from_millis(u64::from(seq));
            ring.record(seq, 1_000, ts);
            acked.mark_acked(seq);
        }
        est.advance(&acked, &ring, t0 + Duration::from_millis(400), rtt, None);
        assert_eq!(est.mean_burst_len(), 1.0);

        // 2. Saturated 48-sample TWCC eviction + jitter: seqs 50..=64 were evicted from twcc_buf,
        //    seq 49 arrived late alongside 65..=111 -> `blind_resume_seq = Some(112)` skips past
        //    `max_seq` so 50..=64 NEVER fabricate a 15-packet burst.
        for seq in 49..=140u32 {
            let ts = t0 + Duration::from_millis(400 + u64::from(seq - 48));
            ring.record(seq, 1_000, ts);
        }
        acked.mark_acked(49);
        for seq in 65..=111u32 {
            acked.mark_acked(seq);
        }
        est.advance(
            &acked,
            &ring,
            t0 + Duration::from_millis(800),
            rtt,
            Some(112),
        );
        for seq in 112..=140u32 {
            acked.mark_acked(seq);
        }
        est.advance(&acked, &ring, t0 + Duration::from_millis(900), rtt, None);
        assert_eq!(
            est.mean_burst_len(),
            1.0,
            "saturated TWCC evictions must never fabricate bursts"
        );
    }
}
