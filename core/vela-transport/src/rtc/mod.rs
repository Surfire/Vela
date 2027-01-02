//! Pure Rust `vela-rtc` QUIC-Native real-time video media engine.
//!
//! Modules:
//! - [`fec`]: zero-C `GF(2^8)` Systematic Reed-Solomon / XOR 0-RTT erasure coding
//! - [`packet`]: `[VideoFrameHeader || payload]` framing, multi-block sharding, `<= 1080 B` wire encoding
//! - [`pacer`]: Micro-Burst token-bucket frame pacer (`4..10ms` smoothing + urgent NACK queue)
//! - [`nack`]: 1.5-RTT bounded shard history ring buffer and selective NACK retransmission
//! - [`reassembler`]: receiver FEC reassembly, shard NACK bitmaps, TWCC-lite samples, and single-PLI gating
//! - [`gcc`]: TWCC-lite Delay-Gradient Trendline + minimal 3-state physical rate controller
//! - [`probe`]: bounded Toe-Dip + Symmetric Drain micro-probe controller & `η_marg` classifier
//! - [`router`]: path-adaptive `StreamPerFrame <-> VelaRtc` router with hysteresis & roam support

pub mod fec;
pub mod gcc;
pub mod nack;
pub mod pacer;
pub mod packet;
pub mod probe;
pub mod reassembler;
pub mod router;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use vela_protocol::{
    ProtocolError, RTC_MAX_DATAGRAM_BYTES, RTC_MAX_FEEDBACK_TWCC_SAMPLES, RtcCapabilitiesHeader,
    RtcFeedbackRxCountersV2, RtcProbePadDatagram, VideoFeedbackDatagram, VideoFrameHeader,
    VideoShardHeader,
};

use crate::abr::{AbrAction, TransportStatsSample};
use crate::rate_control::UnifiedRateController;

pub use fec::{
    FecError, RollingFecByteBudget, cap_total_parity_shards, compute_parity_shards,
    compute_parity_shards_for_burst, decode_block, decode_block_bytes, encode_block,
    encode_block_into_flat, expected_fec_block_shards_k,
};
pub use gcc::{BandwidthUsage, DeliveryRateSample, GccController};
pub use nack::{DEFAULT_NACK_RING_MAX_BYTES, ShardRingBuffer};
pub use pacer::{FramePacer, PacedItem};
pub use packet::{
    BlockGeometry, PreparedShard, compute_block_count, compute_block_geometry,
    deserialize_frame_envelope, deserialize_frame_envelope_bytes, deserialize_frame_envelope_owned,
    serialize_frame_envelope, shard_frame_with_fec, shard_frame_with_fec_budgeted,
    shard_frame_with_fec_options,
};
pub use probe::{MicroProbeController, MicroProbeStats, PathLossClass, ProbeOutcome, ProbeStage};
pub use reassembler::{
    FeedbackCommitToken, FrameReassembler, GilbertElliottEstimate, PreparedFeedback,
    ReassembledFrame, ReassemblerStats,
};
pub use router::{AdaptiveVideoRouter, RtcRoutingPolicy, VideoTransportMode};

/// Minimum frame payload bytes for offloading non-zero FEC parity encoding to `spawn_blocking`.
pub const FEC_OFFLOAD_MIN_PAYLOAD_BYTES: usize = 16_384;
/// Minimum estimated `GF(2^8)` byte operations (`sum(K * R * shard_size)`) for offloading FEC
/// parity encoding to `spawn_blocking`.
pub const FEC_OFFLOAD_MIN_WORK_BYTE_OPS: usize = 65_536;

/// Short locked snapshot captured before unlocked frame sharding and FEC parity encoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePrepareSnapshot {
    pub path_epoch: u64,
    preparation_epoch: u64,
    pub fec_loss: f64,
    pub burst_mean_len: f64,
    pub max_fec_ratio: Option<f64>,
    pub rolling_total_fec_cap: Option<f64>,
    pub ulp_duplicate_idr_shard0: bool,
}

/// Fast-path decision returned by [`RtcSenderEngine::prepare_frame_snapshot`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FramePrepareDecision {
    /// Frame should be skipped without running FEC sharding (e.g., pending roam IDR or obsolete GOP).
    Skip { needs_idr: bool },
    /// Frame should be sharded outside the sender lock using the captured snapshot.
    Prepare(FramePrepareSnapshot),
}

/// Result of unlocked frame sharding and FEC parity encoding, ready for short locked commit.
#[derive(Debug, Clone)]
pub struct PreparedVideoFrame {
    pub header: VideoFrameHeader,
    pub payload_len: usize,
    pub path_epoch: u64,
    preparation_epoch: u64,
    pub shards: Vec<PreparedShard>,
    pub parity_count: u64,
}

/// Result of committing a [`PreparedVideoFrame`] into [`RtcSenderEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitPreparedOutcome {
    /// Prepared shards were committed into the pacer and sender counters.
    Committed { needs_idr: bool },
    /// Prepared shards were discarded because mode, `path_epoch`, roam state, or `latest_gop_id`
    /// changed during unlocked preparation.
    Discarded { needs_idr: bool },
}

impl CommitPreparedOutcome {
    pub fn is_committed(self) -> bool {
        matches!(self, Self::Committed { .. })
    }

    pub fn needs_idr(self) -> bool {
        match self {
            Self::Committed { needs_idr } | Self::Discarded { needs_idr } => needs_idr,
        }
    }
}

/// Estimates `(total_parity_shards, gf_byte_ops)` for a frame without allocating or encoding.
pub fn estimate_fec_work_bytes(
    header: &VideoFrameHeader,
    payload_len: usize,
    fec_loss: f64,
) -> (usize, usize) {
    if header.is_disposable() || !fec_loss.is_finite() || fec_loss <= 0.002 {
        return (0, 0);
    }
    let Some(frame_len) = VideoFrameHeader::WIRE_LEN.checked_add(payload_len) else {
        return (0, 0);
    };
    let Ok(block_count) = compute_block_count(frame_len) else {
        return (0, 0);
    };
    let mut parity_shards_total = 0usize;
    let mut work_byte_ops = 0usize;
    for block_idx in 0..block_count {
        let Ok(geom) = compute_block_geometry(frame_len, block_count, block_idx) else {
            return (0, 0);
        };
        let r = compute_parity_shards(
            geom.data_shards_k,
            fec_loss,
            header.is_keyframe(),
            header.is_disposable(),
        );
        let r_usize = usize::from(r);
        parity_shards_total = parity_shards_total.saturating_add(r_usize);
        work_byte_ops = work_byte_ops.saturating_add(
            usize::from(geom.data_shards_k)
                .saturating_mul(r_usize)
                .saturating_mul(geom.shard_size),
        );
    }
    (parity_shards_total, work_byte_ops)
}

/// Returns `true` when FEC parity work is large enough to justify offloading
/// [`RtcSenderEngine::prepare_frame_shards`] to `tokio::task::spawn_blocking`.
/// Zero-parity frames and small P-frames stay inline to avoid thread-hop latency.
pub fn should_offload_fec_sharding(
    header: &VideoFrameHeader,
    payload_len: usize,
    fec_loss: f64,
) -> bool {
    let (parity_shards_total, work_byte_ops) =
        estimate_fec_work_bytes(header, payload_len, fec_loss);
    parity_shards_total > 0
        && (payload_len >= FEC_OFFLOAD_MIN_PAYLOAD_BYTES
            || work_byte_ops >= FEC_OFFLOAD_MIN_WORK_BYTE_OPS)
}

/// Point-in-time telemetry snapshot from [`RtcSenderEngine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtcSenderTelemetry {
    pub mode: VideoTransportMode,
    pub mode_switches: u64,
    pub frames_enqueued: u64,
    pub shards_enqueued: u64,
    pub parity_shards_enqueued: u64,
    pub datagrams_sent: u64,
    pub admitted_datagrams: u64,
    pub backpressured_sends: u64,
    pub retransmits_sent: u64,
    pub feedback_received: u64,
    pub pli_received: u64,
    pub observed_loss_rate: f64,
    pub recent_feedback_loss_rate: f64,
    pub acked_receive_kbps: Option<u32>,
    pub fec_overhead_pct: u8,
    pub stream_locked: bool,
    pub target_bitrate_kbps: u32,
    pub wire_budget_kbps: u32,
    pub enc_gain_ewma: f64,
    pub target_fps: u8,
    pub bandwidth_usage: BandwidthUsage,
    pub pending_pacer_shards: usize,
    pub nack_ring_bytes: usize,
}

impl RtcSenderTelemetry {
    /// Live active packet loss rate for congestion gating: prefers the latest `0x18` receiver
    /// feedback window once real feedback has arrived, falling back to the asymmetric FEC EWMA
    /// (`observed_loss_rate`) before the first feedback.
    pub fn active_loss_rate(&self) -> f64 {
        if self.feedback_received > 0 {
            self.recent_feedback_loss_rate
        } else {
            self.observed_loss_rate
        }
    }
}

const RATE_ESTIMATE_WINDOW: Duration = Duration::from_millis(500);
const RATE_ESTIMATE_MIN_SPAN: Duration = Duration::from_millis(250);
/// Minimum idle gap (`max(250ms, 3 * rtt)`) between acknowledged bursts that resets the active
/// receive-rate window so prior static-desktop silence never dilutes a sudden scroll burst's
/// `acked_receive_kbps`, while high-RTT WAN links (150–240ms) never falsely reset on a lost feedback.
const ACKED_IDLE_GAP_MIN_RESET: Duration = Duration::from_millis(250);
const SENT_PACKET_SIZE_HISTORY_TTL: Duration = Duration::from_secs(3);
/// 16384-slot power-of-2 sender flight ring (~1.41s at 100 Mbps, lazily heap-allocated on first
/// `VelaRtc` admission so LAN `StreamPerFrame` pays 0 bytes).
const SENT_PACKET_SIZE_HISTORY_CAP: usize = 16_384;
const SENT_PACKET_RING_MASK: usize = SENT_PACKET_SIZE_HISTORY_CAP - 1;
const SENDER_BURST_WINDOW_TTL: Duration = Duration::from_secs(2);
const SENDER_BURST_REORDER_LAG_PKTS: u32 = 24;
const SENDER_BURST_REORDER_LAG_MIN_TIME: Duration = Duration::from_millis(160);
/// Bounded wire slab capacity (`64 KiB`) reused across paced datagram encodes in [`RtcSenderEngine`].
/// Once QUIC drops outstanding `Bytes` slices from the slab, `BytesMut::reserve` reclaims the
/// underlying allocation in place with zero heap churn.
const TX_WIRE_SLAB_CAPACITY: usize = 64 * 1024;

/// Metadata recorded in `SentPacketRing` strictly AFTER QUIC datagram admission (zero wire bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentPacketMeta {
    pub wire_len: u64,
    pub sent_at: Instant,
    pub rate_epoch: u32,
    pub probe_id: u16,
}

/// Wire-encoded paced datagram staged prior to QUIC admission (`send_datagram`).
///
/// Recorded in `SentPacketRing` and `ShardRingBuffer` ONLY when [`RtcSenderEngine::commit_admitted_datagram`]
/// is called after `send_datagram` returns `Ok(())`; if local QUIC backpressure rejects the send,
/// [`RtcSenderEngine::requeue_backpressured_datagrams`] restores it without burning `transport_seq`
/// or fabricating network loss.
#[derive(Debug, Clone)]
pub struct PreparedTxDatagram {
    pub wire: Bytes,
    pub transport_seq: u32,
    pub wire_len: usize,
    pub rate_epoch: u32,
    pub probe_id: u16,
    item: Option<PacedItem>,
    preparation_epoch: u64,
}

#[derive(Debug, Clone, Copy)]
struct SentPacketSlot {
    epoch_gen: u32,
    seq: u32,
    wire_len: u16,
    probe_id: u16,
    rate_epoch: u32,
    sent_at: Instant,
    cum_wire_bytes: u64,
}

/// Fixed 16384-slot power-of-2 ring indexed by `(transport_seq & 16383)` providing O(1) TWCC
/// packet-size/epoch/probe lookup, O(1) roam reset (via generation bump), and O(log N) exact
/// sliding-window wire-send rate queries via prefix-summed `cum_wire_bytes`.
struct SentPacketRing {
    slots: Option<Box<[SentPacketSlot; SENT_PACKET_SIZE_HISTORY_CAP]>>,
    epoch_gen: u32,
    oldest_seq: u32,
    count: usize,
    total_wire_bytes: u64,
    last_ts: Option<Instant>,
}

impl SentPacketRing {
    fn new(_now: Instant) -> Self {
        // Lazily allocate the 16384-slot ring on the first `VelaRtc` datagram admission so LAN
        // `StreamPerFrame` sessions pay 0 bytes of preallocated RTC slab overhead.
        Self {
            slots: None,
            epoch_gen: 1,
            oldest_seq: 0,
            count: 0,
            total_wire_bytes: 0,
            last_ts: None,
        }
    }

    #[inline]
    fn ensure_slots(
        &mut self,
        now: Instant,
    ) -> &mut [SentPacketSlot; SENT_PACKET_SIZE_HISTORY_CAP] {
        self.slots.get_or_insert_with(|| {
            let empty = SentPacketSlot {
                epoch_gen: 0,
                seq: 0,
                wire_len: 0,
                probe_id: 0,
                rate_epoch: 0,
                sent_at: now,
                cum_wire_bytes: 0,
            };
            vec![empty; SENT_PACKET_SIZE_HISTORY_CAP]
                .into_boxed_slice()
                .try_into()
                .expect("16384 ring slots")
        })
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
        &self
            .slots
            .as_deref()
            .expect("ring allocated when count > 0")[(seq as usize) & SENT_PACKET_RING_MASK]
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

    fn record(&mut self, seq: u32, wire_len: usize, rate_epoch: u32, probe_id: u16, now: Instant) {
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
        let epoch_gen = self.epoch_gen;
        let total_wire_bytes = self.total_wire_bytes;
        let slots = self.ensure_slots(mono_ts);
        slots[(seq as usize) & SENT_PACKET_RING_MASK] = SentPacketSlot {
            epoch_gen,
            seq,
            wire_len: len_u16,
            probe_id,
            rate_epoch,
            sent_at: mono_ts,
            cum_wire_bytes: total_wire_bytes,
        };
        self.count += 1;
    }

    /// Strict O(1) lookup by `transport_seq` with u32 wraparound & TTL safety.
    #[inline]
    fn lookup(&self, seq: u32, now: Instant) -> Option<(u64, Instant)> {
        self.lookup_meta(seq, now).map(|m| (m.wire_len, m.sent_at))
    }

    #[inline]
    fn lookup_meta(&self, seq: u32, now: Instant) -> Option<SentPacketMeta> {
        if self.count == 0 {
            return None;
        }
        let slots = self.slots.as_deref()?;
        let slot = &slots[(seq as usize) & SENT_PACKET_RING_MASK];
        if slot.epoch_gen == self.epoch_gen
            && slot.seq == seq
            && now.saturating_duration_since(slot.sent_at) <= SENT_PACKET_SIZE_HISTORY_TTL
        {
            Some(SentPacketMeta {
                wire_len: u64::from(slot.wire_len),
                sent_at: slot.sent_at,
                rate_epoch: slot.rate_epoch,
                probe_id: slot.probe_id,
            })
        } else {
            None
        }
    }

    /// O(log N) exact sliding-window wire send rate (`[reference_ts - window, reference_ts]`)
    /// using binary search over the timestamp-monotonic ring and `cum_wire_bytes` prefix sums.
    fn wire_send_kbps_in_window(&self, reference_ts: Instant, window: Duration) -> Option<u32> {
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
            if reference_ts.saturating_duration_since(self.slot_at_offset(mid).sent_at) > window {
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
        let actual_span = reference_ts.saturating_duration_since(start_slot.sent_at);
        if bytes == 0 || actual_span < Duration::from_millis(50) {
            return None;
        }
        let min_span = window
            .min(RATE_ESTIMATE_MIN_SPAN)
            .max(Duration::from_millis(50));
        let span = actual_span.max(min_span);
        Some(
            ((bytes as f64 * 8.0) / (span.as_secs_f64() * 1000.0))
                .round()
                .clamp(0.0, u32::MAX as f64) as u32,
        )
    }

    #[allow(dead_code)]
    fn wire_send_kbps_at(&self, reference_ts: Instant) -> Option<u32> {
        self.wire_send_kbps_in_window(reference_ts, RATE_ESTIMATE_WINDOW)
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
    preparation_epoch: u64,
    active_idr_gop_id: Option<u32>,
    active_idr_enqueued_at: Option<Instant>,
    active_idr_payload_bytes: usize,
    last_rtt: Duration,
    pli_pending_gop: Option<u32>,
    last_pli_handled_gop: Option<u32>,
    pending_roam_idr: bool,
    pending_stream_exit_idr: bool,
    had_rtc_frames_this_stint: bool,
    pacer_overflow_needs_idr: bool,
    frames_enqueued: u64,
    shards_enqueued: u64,
    parity_shards_enqueued: u64,
    datagrams_sent: u64,
    admitted_datagrams: u64,
    backpressured_sends: u64,
    retransmits_sent: u64,
    feedback_received: u64,
    pli_received: u64,
    rate_epoch: u32,
    rolling_fec_budget: RollingFecByteBudget,
    send_samples: VecDeque<(Instant, u64)>,
    send_window_bytes: u64,
    // Closed-loop encoder overshoot servo & live RTX budget tracking (Layer 2 byte conservation).
    p_media_samples: VecDeque<(Instant, u64)>,
    p_media_window_bytes: u64,
    p_media_first_at: Option<Instant>,
    cmd_history: VecDeque<(Instant, u32)>,
    last_enc_gain_update_at: Option<Instant>,
    rtx_samples: VecDeque<(Instant, u64)>,
    rtx_window_bytes: u64,
    enc_gain_ewma: f64,
    // Causal post-cut sender-side loss epoch (decouples GCC backoff from 1s sticky LossTracker).
    last_backoff_cut_seq: Option<u32>,
    last_backoff_cut_at: Option<Instant>,
    last_gcc_backoff_at: Option<Instant>,
    blind_gap_end_seq: Option<u32>,
    sent_packet_ring: SentPacketRing,
    acked_seq_tracker: AckedSeqTracker,
    burst_estimator: SenderBurstEstimator,
    acked_samples: VecDeque<(Instant, u64)>,
    acked_window_bytes: u64,
    acked_first_at: Option<Instant>,
    last_acked_at: Option<Instant>,
    recent_acked_kbps: Option<u32>,
    // Protocol v2 receiver-clock delivery rate & settled interval loss truth sensor.
    prev_v2_counters: Option<RtcFeedbackRxCountersV2>,
    last_v2_feedback_seq: Option<u32>,
    last_v2_acked_at: Option<Instant>,
    v2_delivery_samples: VecDeque<(Instant, u64, u64)>,
    v2_delivery_window_bytes: u64,
    v2_delivery_window_us: u64,
    v2_settled_samples: VecDeque<(Instant, u64, u64)>,
    v2_settled_rcvd_sum: u64,
    v2_settled_lost_sum: u64,
    last_v2_interval_loss_rate: Option<f64>,
    last_delivery_sample: DeliveryRateSample,
    /// Saturated bottleneck rate retained strictly for `VelaRtc -> StreamPerFrame` exit handoff
    /// (NEVER re-fed as a 45s stale delivery sample into GCC!).
    last_saturated_exit_kbps: Option<u32>,
    observed_wire_congestion: bool,
    last_acked_packet_sent_at: Option<Instant>,
    last_feedback_seq: Option<u32>,
    last_rx_activity_at: Option<Instant>,
    was_static_app_limited: bool,
    base_pacer_wire_kbps: u32,
    micro_probe: probe::MicroProbeController,
    tx_wire_slab: BytesMut,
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
        let pacer = FramePacer::new(init_target, now);
        let base_pacer_wire_kbps = (pacer.pacing_rate_bps() / 1_000).max(800) as u32;
        Self {
            epoch: now,
            next_transport_seq: 1,
            pacer,
            nack_ring: ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES),
            rate_ctrl,
            router: AdaptiveVideoRouter::new(policy),
            observed_loss_rate: 0.0,
            recent_feedback_loss_rate: 0.0,
            last_feedback_at: None,
            latest_gop_id: 0,
            preparation_epoch: 0,
            active_idr_gop_id: None,
            active_idr_enqueued_at: None,
            active_idr_payload_bytes: 0,
            last_rtt: crate::QUIC_INITIAL_RTT,
            pli_pending_gop: None,
            last_pli_handled_gop: None,
            pending_roam_idr: false,
            pending_stream_exit_idr: false,
            had_rtc_frames_this_stint: false,
            pacer_overflow_needs_idr: false,
            frames_enqueued: 0,
            shards_enqueued: 0,
            parity_shards_enqueued: 0,
            datagrams_sent: 0,
            admitted_datagrams: 0,
            backpressured_sends: 0,
            retransmits_sent: 0,
            feedback_received: 0,
            pli_received: 0,
            rate_epoch: 1,
            rolling_fec_budget: RollingFecByteBudget::default(),
            send_samples: VecDeque::with_capacity(64),
            send_window_bytes: 0,
            p_media_samples: VecDeque::with_capacity(64),
            p_media_window_bytes: 0,
            p_media_first_at: None,
            cmd_history: VecDeque::with_capacity(64),
            last_enc_gain_update_at: None,
            rtx_samples: VecDeque::with_capacity(64),
            rtx_window_bytes: 0,
            enc_gain_ewma: 1.0,
            last_backoff_cut_seq: None,
            last_backoff_cut_at: None,
            last_gcc_backoff_at: None,
            blind_gap_end_seq: None,
            sent_packet_ring: SentPacketRing::new(now),
            acked_seq_tracker: AckedSeqTracker::default(),
            burst_estimator: SenderBurstEstimator::default(),
            acked_samples: VecDeque::with_capacity(64),
            acked_window_bytes: 0,
            acked_first_at: None,
            last_acked_at: None,
            recent_acked_kbps: None,
            prev_v2_counters: None,
            last_v2_feedback_seq: None,
            last_v2_acked_at: None,
            v2_delivery_samples: VecDeque::with_capacity(64),
            v2_delivery_window_bytes: 0,
            v2_delivery_window_us: 0,
            v2_settled_samples: VecDeque::with_capacity(64),
            v2_settled_rcvd_sum: 0,
            v2_settled_lost_sum: 0,
            last_v2_interval_loss_rate: None,
            last_delivery_sample: DeliveryRateSample::Stale,
            last_saturated_exit_kbps: None,
            observed_wire_congestion: false,
            last_acked_packet_sent_at: None,
            last_feedback_seq: None,
            last_rx_activity_at: None,
            was_static_app_limited: false,
            base_pacer_wire_kbps,
            micro_probe: probe::MicroProbeController::new(now),
            // Stream-only peers never need a wire slab. Reserve on the first paced datagram.
            tx_wire_slab: BytesMut::new(),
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

    /// Wall-clock, FPS-agnostic P-frame byte accumulator for delay-aligned encoder overshoot
    /// calibration (`p_media_kbps(t)` vs `cmd_history(t - 250ms)`).
    /// Completely immune to `target_fps` vs actual game FPS mismatches (e.g., 60fps or 35fps game
    /// under a 120fps ceiling) and VBV single-frame variance.
    fn record_p_media_frame(&mut self, bytes: usize, now: Instant) {
        const P_MEDIA_WINDOW: Duration = Duration::from_millis(550);
        if self.p_media_samples.is_empty() {
            self.p_media_first_at = Some(now);
        }
        self.p_media_samples.push_back((now, bytes as u64));
        self.p_media_window_bytes = self.p_media_window_bytes.saturating_add(bytes as u64);
        while let Some(&(ts, old_b)) = self.p_media_samples.front() {
            if now.saturating_duration_since(ts) > P_MEDIA_WINDOW {
                self.p_media_samples.pop_front();
                self.p_media_window_bytes = self.p_media_window_bytes.saturating_sub(old_b);
            } else {
                break;
            }
        }
    }

    fn record_commanded_bitrate(&mut self, commanded_kbps: u32, now: Instant) {
        const CMD_HISTORY_TTL: Duration = Duration::from_secs(2);
        let effective_cmd = commanded_kbps.max(800);
        // When ABR makes a large sharp step-down (> 25%), clear pre-cut P-frame samples so
        // pre-cut large frames are never divided by the new smaller command into a fake 2.25x gain.
        if let Some(&(_, prev_cmd)) = self.cmd_history.back()
            && u64::from(effective_cmd) * 100 < u64::from(prev_cmd) * 75
        {
            self.p_media_samples.clear();
            self.p_media_window_bytes = 0;
            self.p_media_first_at = None;
        }
        self.cmd_history.push_back((now, effective_cmd));
        while let Some(&(ts, _)) = self.cmd_history.front() {
            if now.saturating_duration_since(ts) > CMD_HISTORY_TTL && self.cmd_history.len() > 2 {
                self.cmd_history.pop_front();
            } else {
                break;
            }
        }
    }

    /// Computes exact lag-bracketed command envelope `(cmd_min, cmd_max)` over
    /// `[win_start - 300ms, win_end]`: for ANY hardware VBV actuator lag `L in [0, 300ms]`,
    /// true plant gain `G_enc = actual / cmd(t - L)` is provably bracketed in
    /// `[actual / cmd_max, actual / cmd_min]` — enabling fast, zero-overshoot Startup convergence
    /// AND mathematically eliminating ramp-up / step-down limit-cycle hunting.
    fn lag_bracketed_command_kbps(
        &self,
        win_start: Instant,
        win_end: Instant,
    ) -> Option<(f64, f64)> {
        let guard_start = win_start
            .checked_sub(Duration::from_millis(300))
            .unwrap_or(win_start);
        let mut min_c = u32::MAX;
        let mut max_c = 0u32;
        let mut active_at_guard: Option<u32> = None;
        for &(ts, kbps) in &self.cmd_history {
            if ts <= guard_start {
                active_at_guard = Some(kbps);
            } else if ts <= win_end {
                min_c = min_c.min(kbps);
                max_c = max_c.max(kbps);
            }
        }
        if let Some(base) = active_at_guard {
            min_c = min_c.min(base);
            max_c = max_c.max(base);
        }
        if min_c == 0 || min_c == u32::MAX || max_c == 0 {
            return None;
        }
        Some((f64::from(min_c), f64::from(max_c)))
    }

    fn record_rtx_bytes(&mut self, bytes: usize, now: Instant) {
        while let Some(&(ts, old_b)) = self.rtx_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.rtx_samples.pop_front();
                self.rtx_window_bytes = self.rtx_window_bytes.saturating_sub(old_b);
            } else {
                break;
            }
        }
        let b = bytes as u64;
        self.rtx_samples.push_back((now, b));
        self.rtx_window_bytes = self.rtx_window_bytes.saturating_add(b);
    }

    fn recent_rtx_kbps(&mut self, now: Instant) -> u32 {
        while let Some(&(ts, old_b)) = self.rtx_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.rtx_samples.pop_front();
                self.rtx_window_bytes = self.rtx_window_bytes.saturating_sub(old_b);
            } else {
                break;
            }
        }
        if self.rtx_window_bytes == 0 {
            return 0;
        }
        let span = self
            .rtx_samples
            .front()
            .map_or(RATE_ESTIMATE_MIN_SPAN, |&(first_ts, _)| {
                now.saturating_duration_since(first_ts)
                    .max(RATE_ESTIMATE_MIN_SPAN)
            });
        ((self.rtx_window_bytes as f64 * 8.0) / (span.as_secs_f64() * 1000.0))
            .round()
            .clamp(0.0, u32::MAX as f64) as u32
    }

    /// Delay-aligned, slow-integral encoder overshoot servo (`>= 200ms` step, `tau ~ 1.6s`,
    /// `±6%` relative deadband): measures true 500ms wall-clock P-frame bitrate against
    /// `cmd_history(t - 250ms)` clamped to the unified `800 kbps` host encoder floor.
    fn update_encoder_gain_servo(&mut self, now: Instant) -> f64 {
        const SERVO_MIN_INTERVAL: Duration = Duration::from_millis(200);
        const SERVO_MIN_SPAN: Duration = Duration::from_millis(400);
        if self
            .last_enc_gain_update_at
            .is_some_and(|t| now.saturating_duration_since(t) < SERVO_MIN_INTERVAL)
        {
            return self.enc_gain_ewma;
        }
        let Some(&(oldest_ts, _)) = self.p_media_samples.front() else {
            return self.enc_gain_ewma;
        };
        let Some(&(newest_ts, _)) = self.p_media_samples.back() else {
            return self.enc_gain_ewma;
        };
        if self.p_media_samples.len() < 8
            || now.saturating_duration_since(newest_ts) > Duration::from_millis(250)
        {
            return self.enc_gain_ewma;
        }
        let span = newest_ts.saturating_duration_since(oldest_ts);
        if span < SERVO_MIN_SPAN {
            return self.enc_gain_ewma;
        }
        let Some((cmd_min, cmd_max)) = self.lag_bracketed_command_kbps(oldest_ts, newest_ts) else {
            return self.enc_gain_ewma;
        };
        if cmd_min < 800.0 {
            return self.enc_gain_ewma;
        }
        let oldest_bytes = self.p_media_samples.front().map_or(0, |&(_, b)| b);
        let interval_bytes = self.p_media_window_bytes.saturating_sub(oldest_bytes);
        let wall_clock_kbps = (interval_bytes as f64 * 8.0) / (span.as_secs_f64() * 1000.0);
        // De-bias capture-ingress frame skips strictly from real P-frame bytes & inter-frame
        // timestamps (never from pacer backlog heuristics!): when capture skips frames due to
        // encoder overshoot, wall-clock `interval_bytes / span` drops to `~1.0 * cmd`, hiding
        // real overshoot. Gate de-biasing on `wall_clock_kbps >= 0.65 * cmd_max` so intermittent
        // semi-static desktop pauses (e.g. 150ms scroll + 200ms idle, even while Startup ramps
        // `cmd`) stay frozen as AppLimited instead of having idle gaps discarded as capture skips.
        let actual_kbps = if wall_clock_kbps >= 0.65 * cmd_max {
            self.estimate_unskipped_p_media_kbps(wall_clock_kbps)
        } else {
            wall_clock_kbps
        };
        let gain_lo = actual_kbps / cmd_max;
        let gain_hi = actual_kbps / cmd_min;
        self.last_enc_gain_update_at = Some(now);
        // Freeze on static desktop / app-limited menus (`gain_hi < 0.65`) so idle silence never
        // erases calibrated MFT overshoot compensation.
        if gain_hi >= 0.65 {
            let clamped_lo = gain_lo.clamp(1.0, 2.25);
            let clamped_hi = gain_hi.clamp(1.0, 2.25);
            if clamped_lo > self.enc_gain_ewma * 1.06 {
                self.enc_gain_ewma = (self.enc_gain_ewma
                    + (clamped_lo - self.enc_gain_ewma) * 0.25)
                    .clamp(1.0, 2.25);
            } else if clamped_hi < self.enc_gain_ewma * 0.94
                || (clamped_hi <= 1.02 && self.enc_gain_ewma > 1.0)
            {
                self.enc_gain_ewma = (self.enc_gain_ewma
                    + (clamped_hi - self.enc_gain_ewma) * 0.15)
                    .clamp(1.0, 2.25);
                if self.enc_gain_ewma < 1.015 {
                    self.enc_gain_ewma = 1.0;
                }
            }
        }
        self.enc_gain_ewma
    }

    /// Estimates true active P-frame encoder bitrate (kbps) over `p_media_samples` without
    /// capture-ingress skip dilution, using zero heap allocations.
    fn estimate_unskipped_p_media_kbps(&self, wall_clock_kbps: f64) -> f64 {
        const MAX_PAIRS: usize = 64;
        let n = self.p_media_samples.len();
        if n < 8 {
            return wall_clock_kbps;
        }
        let start_idx = n.saturating_sub(MAX_PAIRS + 1);
        let min_valid_dt = 0.5 / f64::from(self.rate_ctrl.max_fps().max(30));

        let mut pairs = [(0.0f64, 0u64); MAX_PAIRS];
        let mut pair_len = 0usize;
        let mut valid_dts = [0.0f64; MAX_PAIRS];
        let mut valid_len = 0usize;
        let mut max_dt = 0.0f64;

        for idx in (start_idx + 1)..n {
            let (prev_ts, _) = self.p_media_samples[idx - 1];
            let (cur_ts, cur_bytes) = self.p_media_samples[idx];
            let dt = cur_ts.saturating_duration_since(prev_ts).as_secs_f64();
            pairs[pair_len] = (dt, cur_bytes);
            pair_len += 1;
            if dt > max_dt {
                max_dt = dt;
            }
            if dt >= min_valid_dt {
                valid_dts[valid_len] = dt;
                valid_len += 1;
            }
        }
        if valid_len < 6 {
            return wall_clock_kbps;
        }
        valid_dts[..valid_len].sort_unstable_by(f64::total_cmp);
        let base_dt = valid_dts[valid_len / 4];
        // No skip gaps in window: return exact wall-clock rate (zero jitter distortion).
        if max_dt <= base_dt * 1.65 {
            return wall_clock_kbps;
        }
        let lo_dt = base_dt * 0.55;
        let hi_dt = base_dt * 1.65;
        let mut kept_bytes = 0u64;
        let mut kept_dt = 0.0f64;
        let mut kept_count = 0usize;
        for &(dt, bytes) in &pairs[..pair_len] {
            if dt >= lo_dt && dt <= hi_dt {
                kept_bytes = kept_bytes.saturating_add(bytes);
                kept_dt += dt;
                kept_count += 1;
            }
        }
        if kept_count >= 4 && kept_dt >= 0.10 {
            (kept_bytes as f64 * 8.0) / (kept_dt * 1000.0)
        } else {
            wall_clock_kbps
        }
    }

    /// Computes causal sender-side packet loss strictly over packets transmitted *after* the most
    /// recent GCC backoff (`transport_seq >= last_backoff_cut_seq`) during the 1.35s lifetime of
    /// the receiver's `LossTracker` window. Prevents a single burst drop from triggering 2–3
    /// follow-up cuts after send rate is already clean, while reacting within 1 RTT to genuine
    /// multi-step bandwidth drops.
    fn compute_post_cut_causal_loss(
        &self,
        now: Instant,
        rtt: Duration,
        feedback_loss_rate: f64,
    ) -> Option<f64> {
        const STICKY_LOSS_WINDOW_GUARD: Duration = Duration::from_millis(1_350);
        const MIN_SETTLED_POST_CUT_PKTS: u32 = 12;
        const REORDER_MARGIN_PKTS: u32 = 4;

        let cut_seq = self.last_backoff_cut_seq?;
        let cut_at = self.last_backoff_cut_at?;
        if now.saturating_duration_since(cut_at) >= STICKY_LOSS_WINDOW_GUARD {
            return None;
        }
        if feedback_loss_rate <= 0.0 {
            return Some(0.0);
        }
        if self.datagrams_sent == 0 {
            return None;
        }
        let highest_acked = self.acked_seq_tracker.highest()?;
        let start_seq = match self.blind_gap_end_seq {
            Some(blind_end) if wrapping_seq_gt(blind_end, cut_seq) => blind_end,
            _ => cut_seq,
        };
        if !wrapping_seq_gt(highest_acked, start_seq) {
            return Some(0.0);
        }
        let safe_end = highest_acked.wrapping_sub(REORDER_MARGIN_PKTS);
        if !wrapping_seq_gt(safe_end, start_seq) {
            return Some(0.0);
        }
        let span = (safe_end.wrapping_sub(start_seq) as usize).min(512);
        let min_loss_age = rtt
            .saturating_add(Duration::from_millis(25))
            .max(Duration::from_millis(45));
        let mut acked_cnt = 0u32;
        let mut lost_cnt = 0u32;
        for offset in 0..span {
            let seq = start_seq.wrapping_add(offset as u32);
            let Some((_, sent_at)) = self.sent_packet_ring.lookup(seq, now) else {
                continue;
            };
            if self.acked_seq_tracker.is_acked(seq) {
                acked_cnt += 1;
            } else if now.saturating_duration_since(sent_at) >= min_loss_age {
                lost_cnt += 1;
            }
        }
        let settled = acked_cnt + lost_cnt;
        if settled < MIN_SETTLED_POST_CUT_PKTS {
            Some(0.0)
        } else {
            // Causal post-cut loss only filters stale pre-cut loss out of the receiver's 1.0s
            // `LossTracker` window; it can NEVER exceed live wire `feedback.loss_rate()` (which
            // sees every packet without the 48-sample TWCC buffer truncation at > 9 Mbps!).
            let post_loss = f64::from(lost_cnt) / f64::from(settled);
            Some(post_loss.min(feedback_loss_rate))
        }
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

    fn record_sent_packet_size(
        &mut self,
        transport_seq: u32,
        wire_len: usize,
        rate_epoch: u32,
        probe_id: u16,
        now: Instant,
    ) {
        self.sent_packet_ring
            .record(transport_seq, wire_len, rate_epoch, probe_id, now);
    }

    /// Looks up full admitted-packet metadata (`wire_len`, `sent_at`, `rate_epoch`, `probe_id`)
    /// from the 16384-slot sender flight ring.
    #[inline]
    pub fn lookup_sent_packet_meta(
        &self,
        transport_seq: u32,
        now: Instant,
    ) -> Option<SentPacketMeta> {
        self.sent_packet_ring.lookup_meta(transport_seq, now)
    }

    pub fn current_rate_epoch(&self) -> u32 {
        self.rate_epoch
    }

    pub fn last_delivery_sample(&self) -> DeliveryRateSample {
        self.last_delivery_sample
    }

    pub fn last_v2_interval_loss_rate(&self) -> Option<f64> {
        self.last_v2_interval_loss_rate
    }

    /// Computes true receiver-clock delivery rate (`R_deliv = 8 * Δrx_total_wire_bytes / Δrx_now_us`)
    /// and settled interval loss (`p = Δsettled_lost / (Δsettled_rcvd + Δsettled_lost)`) from
    /// the v2 `RtcFeedbackRxCountersV2` cumulative trailer (immune to 48-TWCC truncation and
    /// reverse feedback loss). Returns `(v2_delivery_kbps, v2_settled_loss_rate, saw_rx_activity)`.
    fn ingest_v2_rx_counters(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> (Option<u32>, Option<f64>, bool) {
        let Some(cur) = feedback.rx_counters_v2 else {
            return (None, None, false);
        };
        if self
            .last_v2_feedback_seq
            .is_some_and(|prev_seq| !wrapping_seq_gt(feedback.feedback_seq, prev_seq))
        {
            return (None, None, false);
        }
        self.last_v2_feedback_seq = Some(feedback.feedback_seq);

        while let Some(&(ts, old_b, old_us)) = self.v2_delivery_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.v2_delivery_samples.pop_front();
                self.v2_delivery_window_bytes = self.v2_delivery_window_bytes.saturating_sub(old_b);
                self.v2_delivery_window_us = self.v2_delivery_window_us.saturating_sub(old_us);
            } else {
                break;
            }
        }
        const V2_SETTLED_LOSS_MAX_AGE: Duration = Duration::from_secs(1);
        const V2_SETTLED_LOSS_MAX_PACKETS: u64 = 384;
        while let Some(&(ts, old_rcvd, old_lost)) = self.v2_settled_samples.front() {
            if now.saturating_duration_since(ts) > V2_SETTLED_LOSS_MAX_AGE {
                self.v2_settled_samples.pop_front();
                self.v2_settled_rcvd_sum = self.v2_settled_rcvd_sum.saturating_sub(old_rcvd);
                self.v2_settled_lost_sum = self.v2_settled_lost_sum.saturating_sub(old_lost);
            } else {
                break;
            }
        }

        let Some(prev) = self.prev_v2_counters else {
            self.prev_v2_counters = Some(cur);
            return (None, None, cur.rx_total_wire_bytes > 0);
        };
        self.prev_v2_counters = Some(cur);

        let delta_bytes = u64::from(
            cur.rx_total_wire_bytes
                .wrapping_sub(prev.rx_total_wire_bytes),
        );
        let delta_us = u64::from(cur.rx_now_us.wrapping_sub(prev.rx_now_us));
        let delta_rcvd = u64::from(
            cur.rx_settled_received
                .wrapping_sub(prev.rx_settled_received),
        );
        let delta_lost = u64::from(cur.rx_settled_lost.wrapping_sub(prev.rx_settled_lost));
        let saw_rx_activity = delta_bytes > 0 || delta_rcvd > 0;

        let idle_gap_reset = rtt.saturating_mul(3).max(ACKED_IDLE_GAP_MIN_RESET);
        let mut idle_reset = false;
        if delta_bytes > 0 {
            if self
                .last_v2_acked_at
                .is_some_and(|prev_at| now.saturating_duration_since(prev_at) > idle_gap_reset)
            {
                self.v2_delivery_samples.clear();
                self.v2_delivery_window_bytes = 0;
                self.v2_delivery_window_us = 0;
                idle_reset = true;
            }
            self.last_v2_acked_at = Some(now);
        }

        let mut v2_deliv_kbps = None;
        // Skip pushing the idle-spanning `(delta_bytes, delta_us)` sample on `idle_reset` so the
        // first post-idle feedback cleanly re-anchors `prev_v2_counters` without diluting the
        // resumed burst's delivery rate. Require a minimum receiver-clock window (`100ms`, or
        // `200ms` on `>= 40ms` cellular/WAN paths) paired with exact window-aligned `R_send`
        // (`wire_send_kbps_in_window`) so cold-start IDRs and 5G jitter never emit a false deficit.
        let min_v2_window_us = if rtt >= Duration::from_millis(40) {
            200_000
        } else {
            100_000
        };
        if !idle_reset && delta_us > 0 && delta_us <= 2_000_000 {
            self.v2_delivery_samples
                .push_back((now, delta_bytes, delta_us));
            self.v2_delivery_window_bytes =
                self.v2_delivery_window_bytes.saturating_add(delta_bytes);
            self.v2_delivery_window_us = self.v2_delivery_window_us.saturating_add(delta_us);
            if self.v2_delivery_window_us >= min_v2_window_us && self.v2_delivery_window_bytes > 0 {
                let kbps = ((self.v2_delivery_window_bytes as f64 * 8.0)
                    / (self.v2_delivery_window_us as f64 / 1_000.0))
                    .round()
                    .clamp(0.0, u32::MAX as f64) as u32;
                if kbps > 0 {
                    v2_deliv_kbps = Some(kbps);
                }
            }
        }

        let interval_settled = delta_rcvd.saturating_add(delta_lost);
        let interval_loss = if interval_settled > 0 {
            let rate = (delta_lost as f64 / interval_settled as f64).clamp(0.0, 1.0);
            self.last_v2_interval_loss_rate = Some(rate);
            self.v2_settled_samples
                .push_back((now, delta_rcvd, delta_lost));
            self.v2_settled_rcvd_sum = self.v2_settled_rcvd_sum.saturating_add(delta_rcvd);
            self.v2_settled_lost_sum = self.v2_settled_lost_sum.saturating_add(delta_lost);
            // Bound sliding settled window at <= 384 packets & <= 1.0s so high-rate step-downs
            // (20M -> 3.5M) and shallow policer probes (E20) react promptly while correlated 3%
            // wireless bursts (B=5 in E07) remain smoothed across ~700ms without false blowouts.
            while self.v2_settled_samples.len() > 1
                && self
                    .v2_settled_rcvd_sum
                    .saturating_add(self.v2_settled_lost_sum)
                    > V2_SETTLED_LOSS_MAX_PACKETS
            {
                if let Some((_, old_rcvd, old_lost)) = self.v2_settled_samples.pop_front() {
                    self.v2_settled_rcvd_sum = self.v2_settled_rcvd_sum.saturating_sub(old_rcvd);
                    self.v2_settled_lost_sum = self.v2_settled_lost_sum.saturating_sub(old_lost);
                }
            }
            Some(rate)
        } else {
            None
        };

        let window_settled = self
            .v2_settled_rcvd_sum
            .saturating_add(self.v2_settled_lost_sum);
        let v2_settled_loss = if window_settled >= 16 {
            let window_rate =
                (self.v2_settled_lost_sum as f64 / window_settled as f64).clamp(0.0, 1.0);
            // On a non-bursty path (`mean_burst_len <= 2.0`), react immediately to a sudden
            // massive step-down collapse (`>= 8` lost packets at `>= 25%` loss in one ~10ms
            // feedback interval, e.g. E09 20M -> 3.5M where ~18/23 pkts drop per 10ms) without
            // waiting 250ms for the 500ms delivery window to dilute, while never false-firing
            // on correlated wireless bursts (E07 B=5).
            if let Some(iv_rate) = interval_loss
                && delta_lost >= 8
                && iv_rate >= 0.25
                && self.burst_estimator.mean_burst_len() <= 2.0
            {
                Some(window_rate.max(iv_rate))
            } else {
                Some(window_rate)
            }
        } else {
            None
        };

        // During sudden severe loss onset (>= 8% settled loss or >= 25% interval collapse), the
        // 500ms delivery window still averages ~400ms of pre-collapse throughput (e.g. reporting
        // 16.7 Mbps 100ms after a 20M -> 3.5M step-down, causing 3 cascaded cuts & PLIs). Cap
        // `v2_deliv_kbps` by the recent >= 80ms receiver-clock tail so GCC anchors the true
        // post-collapse capacity on the very first cut, while steady/low-loss paths (< 8%) keep
        // the full 500ms low-variance window.
        let severe_collapse = window_settled >= 128
            && self.burst_estimator.mean_burst_len() <= 2.0
            && (v2_settled_loss.is_some_and(|l| l >= 0.08)
                || (interval_loss.is_some_and(|l| l >= 0.25) && delta_lost >= 8));
        if severe_collapse && let Some(full_kbps) = v2_deliv_kbps {
            let mut tail_bytes = 0u64;
            let mut tail_us = 0u64;
            for &(_, b, us) in self.v2_delivery_samples.iter().rev() {
                tail_bytes = tail_bytes.saturating_add(b);
                tail_us = tail_us.saturating_add(us);
                if tail_us >= 80_000 {
                    break;
                }
            }
            if tail_us >= 60_000 && tail_bytes >= 20_000 {
                let tail_kbps = ((tail_bytes as f64 * 8.0) / (tail_us as f64 / 1_000.0))
                    .round()
                    .clamp(0.0, u32::MAX as f64) as u32;
                if tail_kbps > 0 && u64::from(tail_kbps) * 100 <= u64::from(full_kbps) * 60 {
                    v2_deliv_kbps = Some(tail_kbps);
                }
            }
        }

        (v2_deliv_kbps, v2_settled_loss, saw_rx_activity)
    }

    fn wire_send_kbps_in_window(&self, reference_ts: Instant, window: Duration) -> Option<u32> {
        self.sent_packet_ring
            .wire_send_kbps_in_window(reference_ts, window)
    }

    /// Updates TWCC acknowledged delivery rate, forwards `probe_id`-tagged arrivals to
    /// [`MicroProbeController`], and returns `(acked_kbps, reverse_feedback_lost, saw_activity)`.
    fn update_acked_receive_kbps(
        &mut self,
        feedback: &VideoFeedbackDatagram,
        now: Instant,
        rtt: Duration,
    ) -> (Option<u32>, bool, bool) {
        self.sent_packet_ring.prune_expired(now);
        while let Some(&(ts, bytes)) = self.acked_samples.front() {
            if now.saturating_duration_since(ts) > RATE_ESTIMATE_WINDOW {
                self.acked_samples.pop_front();
                self.acked_window_bytes = self.acked_window_bytes.saturating_sub(bytes);
            } else {
                break;
            }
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

        if self.sent_packet_ring.is_empty() || feedback.twcc_samples.is_empty() {
            if self.acked_samples.is_empty() {
                self.recent_acked_kbps = None;
            }
            return (self.recent_acked_kbps, reverse_feedback_lost, false);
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
            let Some(meta) = self.lookup_sent_packet_meta(sample.transport_seq, now) else {
                continue;
            };
            let wire_len = meta.wire_len;
            let sent_at = meta.sent_at;
            if self.acked_seq_tracker.mark_acked(sample.transport_seq) {
                if meta.probe_id != 0 {
                    self.micro_probe.observe_twcc_sample(
                        meta.probe_id,
                        wire_len,
                        sample.send_ts_us,
                        sample.recv_ts_us,
                    );
                }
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

        let blind_resume_seq = if feedback.twcc_samples.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES
            || reverse_feedback_lost
        {
            // When the 48-sample TWCC buffer saturated (evicting older arrivals) or a reverse
            // `0x18` feedback datagram was dropped, any unacked gap up through `max_seq` may
            // contain evicted packets reordered by jitter; skip past `max_seq` rather than
            // fabricating a forward burst.
            let resume = max_seq
                .or_else(|| {
                    feedback
                        .twcc_samples
                        .iter()
                        .map(|s| s.transport_seq)
                        .max_by(|&a, &b| (a.wrapping_sub(b) as i32).cmp(&0))
                })
                .map(|seq| seq.wrapping_add(1));
            if let Some(rseq) = resume
                && self
                    .blind_gap_end_seq
                    .is_none_or(|prev| wrapping_seq_gt(rseq, prev))
            {
                self.blind_gap_end_seq = Some(rseq);
            }
            resume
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
            return (None, reverse_feedback_lost, matched_count > 0);
        }
        let Some(first_ever) = self.acked_first_at else {
            return (None, reverse_feedback_lost, matched_count > 0);
        };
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
                    }
                }
            }
            return (
                self.recent_acked_kbps,
                reverse_feedback_lost,
                matched_count > 0,
            );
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
        (
            self.recent_acked_kbps,
            reverse_feedback_lost,
            matched_count > 0,
        )
    }

    pub fn set_peer_capabilities(
        &mut self,
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        adaptive_enabled: bool,
    ) {
        let prev_mode = self.router.current_mode();
        self.router.on_peer_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
        self.finish_rtc_exit(prev_mode, Instant::now());
    }

    pub fn set_peer_capabilities_header(&mut self, caps: RtcCapabilitiesHeader) {
        let prev_mode = self.router.current_mode();
        self.router.on_peer_capabilities_header(caps);
        self.finish_rtc_exit(prev_mode, Instant::now());
    }

    pub fn set_routing_policy(&mut self, policy: RtcRoutingPolicy) {
        let prev_mode = self.router.current_mode();
        self.router.set_policy(policy);
        self.finish_rtc_exit(prev_mode, Instant::now());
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
        self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        self.micro_probe.reset_on_path_change(now);
        self.last_rx_activity_at = None;
        self.was_static_app_limited = false;
        self.record_commanded_bitrate(action.target_bitrate_kbps, now);
        self.sync_pacer_rate(action.target_bitrate_kbps);
    }

    /// Seeds the unified rate controller and Micro-Burst pacer to `(kbps, fps)` for converged
    /// mode transitions (e.g. `StreamPerFrame <-> VelaRtc`).
    pub fn seed_rate(&mut self, kbps: u32, fps: u8, now: Instant) {
        let action = self.rate_ctrl.seed_rate(kbps, fps, now);
        self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        self.micro_probe.reset_on_path_change(now);
        self.last_rx_activity_at = None;
        self.was_static_app_limited = false;
        self.record_commanded_bitrate(action.target_bitrate_kbps, now);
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
        self.base_pacer_wire_kbps = (self.pacer.pacing_rate_bps() / 1_000).max(800) as u32;
        self.micro_probe.reset_on_path_change(now);
        self.last_rx_activity_at = None;
        self.was_static_app_limited = false;
        self.nack_ring.clear();
        self.router.reset_on_roam(now);
        self.observed_loss_rate = 0.0;
        self.recent_feedback_loss_rate = 0.0;
        self.last_feedback_at = None;
        self.pli_pending_gop = None;
        self.last_pli_handled_gop = None;
        self.pending_roam_idr = true;
        self.pending_stream_exit_idr = false;
        self.had_rtc_frames_this_stint = false;
        self.pacer_overflow_needs_idr = false;
        self.active_idr_gop_id = None;
        self.active_idr_enqueued_at = None;
        self.active_idr_payload_bytes = 0;
        self.send_samples.clear();
        self.send_window_bytes = 0;
        self.p_media_samples.clear();
        self.p_media_window_bytes = 0;
        self.p_media_first_at = None;
        self.cmd_history.clear();
        self.last_enc_gain_update_at = None;
        self.rtx_samples.clear();
        self.rtx_window_bytes = 0;
        self.enc_gain_ewma = 1.0;
        self.last_backoff_cut_seq = None;
        self.last_backoff_cut_at = None;
        self.last_gcc_backoff_at = None;
        self.blind_gap_end_seq = None;
        self.sent_packet_ring.clear();
        self.acked_seq_tracker.clear();
        self.burst_estimator.clear();
        self.acked_samples.clear();
        self.acked_window_bytes = 0;
        self.acked_first_at = None;
        self.last_acked_at = None;
        self.recent_acked_kbps = None;
        self.prev_v2_counters = None;
        self.last_v2_feedback_seq = None;
        self.last_v2_acked_at = None;
        self.v2_delivery_samples.clear();
        self.v2_delivery_window_bytes = 0;
        self.v2_delivery_window_us = 0;
        self.v2_settled_samples.clear();
        self.v2_settled_rcvd_sum = 0;
        self.v2_settled_lost_sum = 0;
        self.last_v2_interval_loss_rate = None;
        self.last_delivery_sample = DeliveryRateSample::Stale;
        self.last_saturated_exit_kbps = None;
        self.rolling_fec_budget.clear();
        self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        self.observed_wire_congestion = false;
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

    /// Arms a fresh GOP IDR fence on `StreamPerFrame -> VelaRtc` mode handoff so an orphaned
    /// mid-GOP P-frame is never transmitted after `abort_all_for_rtc_handoff()` resets prior streams.
    pub fn arm_handoff_idr(&mut self) {
        self.pending_roam_idr = true;
    }

    /// Consumes the pending IDR fence raised when exiting an active `VelaRtc` stint back to
    /// `StreamPerFrame` (where pacer/NACK ring teardown may drop in-flight datagram frames).
    pub fn take_pending_stream_exit_idr(&mut self) -> bool {
        std::mem::take(&mut self.pending_stream_exit_idr)
    }

    /// Smooth, monotonic effective loss rate passed to the FEC parity allocator:
    /// - **Byte-conservation invariant**: FEC is NEVER zeroed during active loss (`> 0.2%`)!
    /// - **Zero-video-cut micro-probing**: encoder-stealing `probe_shield` is deleted; lightweight
    ///   impulse RS parity (`r = 1..2`) is funded strictly inside `+ε * C_hat` headroom inside
    ///   [`Self::prepare_frame_snapshot`] without cutting `B_video`!
    fn effective_fec_loss_rate_at(&self, _now: Instant) -> f64 {
        const RTC_BASE_MAX_FEC_LOSS_RATE: f64 = 0.030;
        const RTC_BURST_MAX_FEC_LOSS_RATE: f64 = 0.060;
        let max_eff = if self.burst_estimator.mean_burst_len() > 1.5 {
            RTC_BURST_MAX_FEC_LOSS_RATE
        } else {
            RTC_BASE_MAX_FEC_LOSS_RATE
        };
        self.observed_loss_rate
            .max(self.recent_feedback_loss_rate * 0.75)
            .min(max_eff)
    }

    /// Bounded FEC parity ratio cap (never 0% during active loss!):
    /// - Catastrophic non-bursty policer blowout (`>= 15%` loss): cap at `20%` (`3/16`) so wire
    ///   budget drains cleanly without emitting a 40% parity storm.
    /// - Correlated Gilbert-Elliott burst path (`mean_burst > 1.5`): allow up to `45%` burst
    ///   parity (strictly conserved inside `B_wire_budget` via `estimated_fec_overhead_ratio_at`
    ///   so `E07` survives 5-packet bursts in 0-RTT with zero tail drops).
    /// - Proven finite bottleneck ceiling (non-bursty): cap parity at `32%`.
    fn fec_max_ratio_cap(&self) -> Option<f64> {
        if self.observed_loss_rate >= 0.15 {
            Some(0.20)
        } else if self.rate_ctrl.gcc().proven_ceiling_kbps().is_some() {
            Some(0.32)
        } else if self.burst_estimator.mean_burst_len() > 1.5 {
            Some(0.45)
        } else {
            Some(0.25)
        }
    }

    fn estimated_fec_overhead_ratio(&self) -> f64 {
        self.estimated_fec_overhead_ratio_at(self.last_feedback_at.unwrap_or(self.epoch))
    }

    fn estimated_fec_overhead_ratio_at(&self, now: Instant) -> f64 {
        let eff_loss = self.effective_fec_loss_rate_at(now);
        if eff_loss <= 0.002 {
            return 0.0;
        }
        let max_fec_ratio = self.fec_max_ratio_cap();
        let mean_burst = self.burst_estimator.mean_burst_len();
        let cap = max_fec_ratio.unwrap_or(0.45);
        // Deterministic expected block length `k_bar = clamp(ceil((B_media / fps) / (8 * 1050)), 2, 48)`
        // avoids per-frame `k` quantization jitter across E20/E21c while budgeting accurately.
        let action = self.rate_ctrl.gcc().current_action();
        let media_kbps = action
            .target_bitrate_kbps
            .saturating_sub(self.rate_ctrl.audio_bitrate_kbps())
            .max(800);
        let k_bar = expected_fec_block_shards_k(media_kbps, action.target_fps);
        let r = compute_parity_shards_for_burst(
            k_bar,
            1,
            eff_loss,
            mean_burst,
            max_fec_ratio,
            false,
            false,
        );
        // C0-continuous activation ramp over `eff_loss in [0.002, 0.006]` eliminates the binary
        // `0% <-> 25..32%` step cliff on small `k_bar` (`5..8` shards) while keeping full exact
        // `r / k_bar` byte conservation for all active loss (`>= 0.6%`) and ProbeUp (`1.8%`).
        // Under correlated Gilbert-Elliott bursts (`mean_burst > 1.5`), report the honest
        // small-block `r / k_bar` (up to 50%) so `partition_rtc_media_budget` never under-budgets
        // small-block burst parity and fills FramePacer; non-bursty paths stay bounded by `cap`.
        let budget_cap = if mean_burst > 1.5 && self.observed_loss_rate < 0.15 {
            0.50
        } else {
            cap
        };
        let activation = ((eff_loss - 0.002) / 0.004).clamp(0.0, 1.0);
        ((f64::from(r) / f64::from(k_bar)) * activation).clamp(0.0, budget_cap)
    }

    fn sync_pacer_rate(&mut self, _media_bitrate_kbps: u32) {
        let wire_budget_kbps = self.rate_ctrl.gcc().current_action().target_bitrate_kbps;
        let audio_kbps = self.rate_ctrl.audio_bitrate_kbps();
        let pacer_wire_kbps = wire_budget_kbps.saturating_sub(audio_kbps).max(900);
        let gain = self.rate_ctrl.gcc().pacing_gain();
        // - Clean LAN (< 10ms RTT, unconstrained >= 20 Mbps): generous 1.40x burst headroom so
        //   4K120 VBV frames incur 0ms pacer serialization jitter.
        // - All WAN / constrained / proven-ceiling paths: strict single wire-budget authority
        //   (`eff_gain = 1.00`, zero stacked `1.16 * 1.12 = 1.299C` amplification!).
        let eff_gain = if self.rate_ctrl.gcc().proven_ceiling_kbps().is_none()
            && wire_budget_kbps >= 20_000
            && self.last_rtt < Duration::from_millis(10)
        {
            1.40
        } else {
            gain
        };
        // During severe active blackout loss (> 45%) with near-zero live delivery, tighten pacer
        // drain temporarily to avoid flooding a dead cellular tunnel, releasing immediately on 0% loss.
        let blackout_cap = if self.feedback_received > 0
            && self.recent_feedback_loss_rate > 0.45
            && self.recent_acked_kbps.is_none_or(|a| a < 500)
        {
            Some(900u32)
        } else {
            None
        };
        let exact_wire_kbps = ((f64::from(pacer_wire_kbps)) * eff_gain)
            .round()
            .clamp(800.0, 90_000.0) as u32;
        let base_wire_kbps = blackout_cap.map_or(exact_wire_kbps, |cap| exact_wire_kbps.min(cap));
        self.base_pacer_wire_kbps = base_wire_kbps;
        let effective_pacer_kbps =
            if let Some(probe_wire_kbps) = self.micro_probe.pacing_wire_override_kbps() {
                let probe_pacer = probe_wire_kbps.saturating_sub(audio_kbps).max(800);
                blackout_cap.map_or(probe_pacer, |cap| probe_pacer.min(cap))
            } else {
                base_wire_kbps
            };
        self.pacer.set_exact_wire_pacing_kbps(effective_pacer_kbps);
    }

    #[allow(dead_code)]
    fn sync_pacer_rate_with_acked(
        &mut self,
        media_bitrate_kbps: u32,
        _effective_acked: Option<u32>,
        _allow_moderate_loss_cap: bool,
        _unconstrained_wan_burst_headroom: bool,
        _now: Instant,
    ) {
        self.sync_pacer_rate(media_bitrate_kbps);
    }

    /// Live `FramePacer` wire pacing rate (including any active micro-probe `Impulse` /
    /// `DrainShadow` override).
    pub fn pacer_rate_bps(&self) -> u64 {
        self.pacer.pacing_rate_bps()
    }

    /// Non-probe base wire pacing rate fed into `DelayBoundedBbr`'s cooperative `rtc_cwnd_floor`
    /// so bounded micro-probe excess NEVER inflates QUIC's CWND floor.
    pub fn base_pacer_rate_bps(&self) -> u64 {
        u64::from(self.base_pacer_wire_kbps).saturating_mul(1_000)
    }

    pub fn is_micro_probing(&self) -> bool {
        self.micro_probe.is_active()
    }

    pub fn micro_probe_stage(&self) -> probe::ProbeStage {
        self.micro_probe.stage()
    }

    pub fn micro_probe_count(&self) -> u64 {
        self.micro_probe.probes_started()
    }

    pub fn micro_probe_stats(&self) -> probe::MicroProbeStats {
        self.micro_probe.stats()
    }

    pub fn pacer_queue_delay_ms(&self) -> u32 {
        self.pacer.queued_normal_delay_ms()
    }

    /// True queueing backlog delay (ms) for capture-ingress backpressure (excludes single-frame
    /// serialization tail up to `60ms` so single IDRs / VBV ripples never trigger false skips).
    pub fn pacer_ingress_backlog_delay_ms(&self) -> u32 {
        self.pacer.ingress_backlog_delay_ms()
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
            self.pending_stream_exit_idr = false;
            self.had_rtc_frames_this_stint = false;
            // Never seed `observed_loss_rate` from pre-RTC `StreamPerFrame` QUIC burst loss (which
            // immediately injects 40% FEC into a policed pipe before any real `0x18` feedback
            // arrives). Start cleanly at 0% FEC and let real `0x18` feedback converge in 1 RTT.
            self.observed_loss_rate = 0.0;
            self.recent_feedback_loss_rate = 0.0;
            self.last_feedback_at = None;
            self.observed_wire_congestion = false;
            if let Some(hint) = stream_rate_hint {
                self.seed_rate(hint.target_bitrate_kbps, hint.target_fps, now);
            } else {
                self.rate_ctrl
                    .on_mode_transition(prev_mode, next_mode, now, None);
                self.micro_probe.reset_on_path_change(now);
                let action = self.current_abr_action();
                self.sync_pacer_rate(action.target_bitrate_kbps);
            }
        }
        self.finish_rtc_exit(prev_mode, now);
        next_mode
    }

    // Policy changes and capability withdrawal can leave RTC between snapshot and commit,
    // before evaluate_mode runs again. Invalidate both queued and in-flight shards here.
    fn finish_rtc_exit(&mut self, prev_mode: VideoTransportMode, now: Instant) {
        let next_mode = self.router.current_mode();
        if prev_mode == VideoTransportMode::VelaRtc
            && next_mode == VideoTransportMode::StreamPerFrame
        {
            self.preparation_epoch = self.preparation_epoch.wrapping_add(1);
            if self.had_rtc_frames_this_stint || self.pending_roam_idr {
                self.pending_stream_exit_idr = true;
                self.had_rtc_frames_this_stint = false;
                self.pending_roam_idr = false;
            }
            // Export a bottleneck ceiling into `StreamPerFrame` ONLY when genuine wire congestion
            // was observed during the `VelaRtc` stint — zero-loss static/app-limited desktop
            // traffic must NEVER pollute `StreamPerFrame`'s 120s bottleneck ceiling. Prefer the
            // non-app-limited `last_saturated_exit_kbps` so trailing static desktop ticks cannot
            // export an idle 250 kbps rate as a fake bottleneck ceiling.
            let proven_acked = if self.observed_wire_congestion {
                self.rate_ctrl
                    .gcc()
                    .proven_ceiling_kbps()
                    .or(self.last_saturated_exit_kbps)
                    .or(self.recent_acked_kbps)
            } else {
                None
            };
            self.rate_ctrl
                .on_mode_transition(prev_mode, next_mode, now, proven_acked);
            self.rate_ctrl.clear_gcc_history_on_exit(now);
            self.pacer.reset_on_roam(now);
            self.nack_ring.clear();
            self.pli_pending_gop = None;
            self.observed_loss_rate = 0.0;
            self.recent_feedback_loss_rate = 0.0;
            self.last_feedback_at = None;
            self.send_samples.clear();
            self.send_window_bytes = 0;
            self.p_media_samples.clear();
            self.p_media_window_bytes = 0;
            self.p_media_first_at = None;
            self.cmd_history.clear();
            self.last_enc_gain_update_at = None;
            self.last_backoff_cut_seq = None;
            self.last_backoff_cut_at = None;
            self.last_gcc_backoff_at = None;
            self.blind_gap_end_seq = None;
            self.sent_packet_ring.clear();
            self.acked_seq_tracker.clear();
            self.burst_estimator.clear();
            self.acked_samples.clear();
            self.acked_window_bytes = 0;
            self.acked_first_at = None;
            self.last_acked_at = None;
            self.recent_acked_kbps = None;
            self.prev_v2_counters = None;
            self.last_v2_feedback_seq = None;
            self.last_v2_acked_at = None;
            self.v2_delivery_samples.clear();
            self.v2_delivery_window_bytes = 0;
            self.v2_delivery_window_us = 0;
            self.v2_settled_samples.clear();
            self.v2_settled_rcvd_sum = 0;
            self.v2_settled_lost_sum = 0;
            self.last_v2_interval_loss_rate = None;
            self.last_delivery_sample = DeliveryRateSample::Stale;
            self.last_saturated_exit_kbps = None;
            self.rolling_fec_budget.clear();
            self.observed_wire_congestion = false;
            self.last_acked_packet_sent_at = None;
            self.last_feedback_seq = None;
            self.last_rx_activity_at = None;
            self.was_static_app_limited = false;
            self.micro_probe.reset_on_path_change(now);
        }
    }

    pub fn video_transport_mode(&self) -> VideoTransportMode {
        self.router.current_mode()
    }

    /// Captures a short locked snapshot for unlocked frame sharding (including Gilbert-Elliott
    /// burst length, congestion FEC ratio cap, and ULP IDR shard-0 protection), checking
    /// `pending_roam_idr` and obsolete `gop_id` fast paths without mutating pacer state.
    pub fn prepare_frame_snapshot(
        &mut self,
        header: &VideoFrameHeader,
        payload_len: usize,
        now: Instant,
    ) -> FramePrepareDecision {
        if self.pending_roam_idr && !header.is_keyframe() {
            // Establish a clean new GOP IDR immediately after path roaming.
            return FramePrepareDecision::Skip { needs_idr: true };
        }
        if header.gop_id < self.latest_gop_id {
            return FramePrepareDecision::Skip {
                needs_idr: self.take_needs_idr(now),
            };
        }

        let mut fec_loss = self.effective_fec_loss_rate_at(now);
        let mut max_fec_ratio = self.fec_max_ratio_cap();
        if !header.is_disposable()
            && payload_len <= 2 * vela_protocol::RTC_MAX_SHARD_PAYLOAD_BYTES
            && self.observed_loss_rate > 0.0
        {
            fec_loss = fec_loss.max(0.003);
        }
        // Bounded micro-probe impulse protection: fund lightweight `r = 1..2` RS parity strictly
        // inside the `+ε * C_hat` probe headroom on active impulse frames WITHOUT cutting `B_video`
        // (zero encoder bitrate wobble on `E21c`/`E22`/`RC7`, 0-RTT recovery if a shallow policer
        // drops 1-2 shards during the `24-36ms` Toe-Dip).
        if self.micro_probe.is_in_impulse() && !header.is_disposable() && fec_loss <= 0.005 {
            fec_loss = fec_loss.max(0.018);
            max_fec_ratio = Some(0.145);
        }
        let is_small_or_keyframe =
            header.is_keyframe() || payload_len <= 6 * vela_protocol::RTC_MAX_SHARD_PAYLOAD_BYTES;
        let rolling_total_fec_cap =
            self.rolling_fec_budget
                .effective_ratio_cap(now, max_fec_ratio, is_small_or_keyframe);
        let burst_mean_len = self.burst_estimator.mean_burst_len();
        FramePrepareDecision::Prepare(FramePrepareSnapshot {
            path_epoch: self.path_epoch(),
            preparation_epoch: self.preparation_epoch,
            fec_loss,
            burst_mean_len,
            max_fec_ratio,
            rolling_total_fec_cap,
            ulp_duplicate_idr_shard0: fec_loss > 0.002,
        })
    }

    /// Shards and FEC-encodes one video frame without holding any [`RtcSenderEngine`] lock,
    /// applying SIMD RS/XOR FEC, Gilbert-Elliott burst sizing, rolling byte-budget capping, and
    /// ULP IDR shard-0 protection from `snapshot`.
    pub fn prepare_frame_shards(
        header: VideoFrameHeader,
        payload: &[u8],
        snapshot: FramePrepareSnapshot,
    ) -> Result<PreparedVideoFrame, ProtocolError> {
        let shards = shard_frame_with_fec_budgeted(
            &header,
            payload,
            snapshot.fec_loss,
            snapshot.burst_mean_len,
            snapshot.max_fec_ratio,
            snapshot.rolling_total_fec_cap,
            snapshot.ulp_duplicate_idr_shard0,
        )?;
        let parity_count = shards.iter().filter(|s| s.header.is_parity()).count() as u64;
        Ok(PreparedVideoFrame {
            header,
            payload_len: payload.len(),
            path_epoch: snapshot.path_epoch,
            preparation_epoch: snapshot.preparation_epoch,
            shards,
            parity_count,
        })
    }

    /// Commits a [`PreparedVideoFrame`] into the Micro-Burst pacer under a short lock.
    /// Verifies that transport mode is still [`VideoTransportMode::VelaRtc`], `path_epoch` matches
    /// the preparation snapshot, roam IDR gating is satisfied, and `gop_id` is not obsolete
    /// relative to `latest_gop_id`. Stale prepared shards are safely discarded.
    pub fn commit_prepared_frame(
        &mut self,
        prepared: PreparedVideoFrame,
        now: Instant,
    ) -> CommitPreparedOutcome {
        self.commit_prepared_frame_inner(prepared, now, true)
    }

    fn commit_prepared_frame_inner(
        &mut self,
        prepared: PreparedVideoFrame,
        now: Instant,
        require_rtc_mode: bool,
    ) -> CommitPreparedOutcome {
        if require_rtc_mode
            && (self.router.current_mode() != VideoTransportMode::VelaRtc
                || self.preparation_epoch != prepared.preparation_epoch)
        {
            return CommitPreparedOutcome::Discarded {
                needs_idr: self.pending_roam_idr
                    || (!prepared.header.is_disposable()
                        && prepared.header.gop_id >= self.latest_gop_id),
            };
        }
        if prepared.path_epoch != self.path_epoch() {
            return CommitPreparedOutcome::Discarded {
                needs_idr: self.pending_roam_idr || self.take_needs_idr(now),
            };
        }
        let header = &prepared.header;
        if self.pending_roam_idr {
            if header.is_keyframe() {
                self.pending_roam_idr = false;
            } else {
                // Establish a clean new GOP IDR immediately after path roaming.
                return CommitPreparedOutcome::Discarded { needs_idr: true };
            }
        }
        if header.gop_id < self.latest_gop_id {
            return CommitPreparedOutcome::Discarded {
                needs_idr: self.take_needs_idr(now),
            };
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
                    self.nack_ring.drop_obsolete_gop(header.gop_id);
                } else if !prior_idr_still_draining {
                    // Committed-GOP RTX fence: preserve draining prior-GOP normal tail while
                    // purging obsolete prior-GOP NACK/RTX entries so stale retransmits never
                    // steal RTX wire budget from the newly committed GOP.
                    if header.gop_id > 1 {
                        self.pacer.drop_obsolete_gop(header.gop_id - 1);
                    }
                    self.pacer.purge_obsolete_retransmits(header.gop_id);
                    self.nack_ring.drop_obsolete_gop(header.gop_id);
                } else if header.gop_id > 1 {
                    // Prior IDR is still draining within budget: preserve it cleanly and purge
                    // anything older than `prev_gop`.
                    self.pacer.drop_obsolete_gop(header.gop_id - 1);
                    self.nack_ring.drop_obsolete_gop(header.gop_id - 1);
                }
            }
            self.pacer_overflow_needs_idr = false;
            self.active_idr_gop_id = Some(header.gop_id);
            self.active_idr_enqueued_at = Some(now);
            self.active_idr_payload_bytes = prepared.payload_len;
            if self
                .pli_pending_gop
                .is_some_and(|pli_gop| header.gop_id > pli_gop)
            {
                self.pli_pending_gop = None;
            }
        }

        self.frames_enqueued = self.frames_enqueued.saturating_add(1);
        self.had_rtc_frames_this_stint = true;
        self.shards_enqueued = self
            .shards_enqueued
            .saturating_add(prepared.shards.len() as u64);
        self.parity_shards_enqueued = self
            .parity_shards_enqueued
            .saturating_add(prepared.parity_count);
        let mut data_bytes = 0u64;
        let mut parity_bytes = 0u64;
        for s in &prepared.shards {
            let b = (VideoShardHeader::WIRE_LEN + s.payload.len()) as u64;
            if s.header.is_parity() {
                parity_bytes = parity_bytes.saturating_add(b);
            } else {
                data_bytes = data_bytes.saturating_add(b);
            }
        }
        self.rolling_fec_budget
            .record_frame(now, data_bytes, parity_bytes);
        self.record_enqueued_bytes(prepared.payload_len, now);
        if !prepared.header.is_keyframe() {
            if self.cmd_history.is_empty() {
                self.record_commanded_bitrate(self.current_abr_action().target_bitrate_kbps, now);
            }
            self.record_p_media_frame(prepared.payload_len, now);
        }
        self.pacer
            .enqueue_frame_with_policy(prepared.shards, now, drop_prior_gop);
        if self.pacer.take_needs_idr() {
            self.pacer_overflow_needs_idr = true;
        }
        CommitPreparedOutcome::Committed {
            needs_idr: self.take_needs_idr(now),
        }
    }

    /// Shards and enqueues one video frame into the Micro-Burst pacer with adaptive FEC.
    /// Returns `Ok(true)` if a deduplicated PLI for the active GOP requests a fresh keyframe.
    pub fn enqueue_video_frame(
        &mut self,
        header: &VideoFrameHeader,
        payload: &[u8],
        now: Instant,
    ) -> Result<bool, ProtocolError> {
        let snapshot = match self.prepare_frame_snapshot(header, payload.len(), now) {
            FramePrepareDecision::Skip { needs_idr } => return Ok(needs_idr),
            FramePrepareDecision::Prepare(snapshot) => snapshot,
        };
        let prepared = Self::prepare_frame_shards(*header, payload, snapshot)?;
        Ok(self
            .commit_prepared_frame_inner(prepared, now, false)
            .needs_idr())
    }

    /// Stages a single paced datagram ready at `now` WITHOUT heap-allocating a batch `Vec` and
    /// WITHOUT recording it into `sent_packet_ring`, `nack_ring`, or `datagrams_sent` until
    /// [`Self::commit_admitted_datagram`] is called after QUIC admission.
    ///
    /// Active video shards always take strict priority; when no video shard is ready during an
    /// active micro-probe `Impulse`, stages one single-packet-quantum `0x1D RtcProbePad` from
    /// `self.tx_wire_slab` (zero heap allocation, zero burst credit accumulation).
    pub fn prepare_next_datagram(
        &mut self,
        now: Instant,
    ) -> Result<Option<PreparedTxDatagram>, ProtocolError> {
        if self.micro_probe.advance_clock(now, self.epoch) {
            self.sync_pacer_rate(0);
        }
        let send_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        let seq = self.next_transport_seq;
        if let Some(item) = self.pacer.poll_ready(now) {
            if self.tx_wire_slab.capacity() < RTC_MAX_DATAGRAM_BYTES {
                self.tx_wire_slab.reserve(TX_WIRE_SLAB_CAPACITY);
            }
            let wire = item.shard.encode_for_tx_into(
                seq,
                send_ts_us,
                item.is_retransmit,
                &mut self.tx_wire_slab,
            )?;
            let wire_len = wire.len();
            return Ok(Some(PreparedTxDatagram {
                wire,
                transport_seq: seq,
                wire_len,
                rate_epoch: self.rate_epoch,
                probe_id: self.micro_probe.active_probe_id(),
                item: Some(item),
                preparation_epoch: self.preparation_epoch,
            }));
        }
        if let Some((probe_id, pad_len)) = self.micro_probe.poll_next_probe_pad(now, self.epoch) {
            let wire = self.encode_probe_pad_into_slab(seq, send_ts_us, probe_id, 0, pad_len)?;
            let wire_len = wire.len();
            return Ok(Some(PreparedTxDatagram {
                wire,
                transport_seq: seq,
                wire_len,
                rate_epoch: self.rate_epoch,
                probe_id,
                item: None,
                preparation_epoch: self.preparation_epoch,
            }));
        }
        Ok(None)
    }

    fn encode_probe_pad_into_slab(
        &mut self,
        seq: u32,
        send_ts_us: u32,
        probe_id: u16,
        flags: u16,
        pad_len: u16,
    ) -> Result<Bytes, ProtocolError> {
        let pad = RtcProbePadDatagram {
            transport_seq: seq,
            send_ts_us,
            probe_id,
            flags,
            pad_len,
        };
        let wire_len = pad.wire_len();
        if self.tx_wire_slab.capacity() < wire_len {
            self.tx_wire_slab
                .reserve(TX_WIRE_SLAB_CAPACITY.max(wire_len));
        }
        self.tx_wire_slab.clear();
        pad.encode(&mut self.tx_wire_slab)?;
        Ok(self.tx_wire_slab.split().freeze())
    }

    /// Zero-allocation batch staging into a caller-reused `out` buffer: stages up to `max_batch`
    /// paced datagrams ready at `now` with tentative sequential `transport_seq` values WITHOUT
    /// recording them into `sent_packet_ring`, `nack_ring`, or `datagrams_sent`.
    pub fn prepare_tx_batch_into(
        &mut self,
        max_batch: usize,
        now: Instant,
        out: &mut Vec<PreparedTxDatagram>,
    ) -> Result<(), ProtocolError> {
        out.clear();
        if self.micro_probe.advance_clock(now, self.epoch) {
            self.sync_pacer_rate(0);
        }
        let send_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        let rate_epoch = self.rate_epoch;
        let preparation_epoch = self.preparation_epoch;
        let probe_id = self.micro_probe.active_probe_id();
        let mut seq = self.next_transport_seq;
        while out.len() < max_batch {
            let Some(item) = self.pacer.poll_ready(now) else {
                break;
            };
            if self.tx_wire_slab.capacity() < RTC_MAX_DATAGRAM_BYTES {
                self.tx_wire_slab.reserve(TX_WIRE_SLAB_CAPACITY);
            }
            let wire = item.shard.encode_for_tx_into(
                seq,
                send_ts_us,
                item.is_retransmit,
                &mut self.tx_wire_slab,
            )?;
            let wire_len = wire.len();
            out.push(PreparedTxDatagram {
                wire,
                transport_seq: seq,
                wire_len,
                rate_epoch,
                probe_id,
                item: Some(item),
                preparation_epoch,
            });
            seq = seq.wrapping_add(1);
        }
        // Single-packet-quantum `0x1D RtcProbePad` fill when video shards alone do not fill the
        // batch (at most 1 pad per poll — zero burst credit accumulation!).
        if out.len() < max_batch
            && let Some((pad_probe_id, pad_len)) =
                self.micro_probe.poll_next_probe_pad(now, self.epoch)
        {
            let wire =
                self.encode_probe_pad_into_slab(seq, send_ts_us, pad_probe_id, 0, pad_len)?;
            let wire_len = wire.len();
            out.push(PreparedTxDatagram {
                wire,
                transport_seq: seq,
                wire_len,
                rate_epoch,
                probe_id: pad_probe_id,
                item: None,
                preparation_epoch,
            });
        }
        Ok(())
    }

    /// Stages up to `max_batch` paced datagrams ready at `now` with tentative sequential
    /// `transport_seq` values WITHOUT recording them into `sent_packet_ring`, `nack_ring`, or
    /// `datagrams_sent`. Call [`Self::commit_admitted_datagram`] ONLY after QUIC `send_datagram`
    /// succeeds, and [`Self::requeue_backpressured_datagrams`] for any unadmitted remainder.
    pub fn prepare_tx_batch(
        &mut self,
        max_batch: usize,
        now: Instant,
    ) -> Result<Vec<PreparedTxDatagram>, ProtocolError> {
        let mut batch = Vec::with_capacity(max_batch.min(16));
        self.prepare_tx_batch_into(max_batch, now, &mut batch)?;
        Ok(batch)
    }

    /// Stages a disposable `0x1D RtcProbePadDatagram` (requires peer v2 `PROBE_PAD` negotiation)
    /// for post-QUIC-admission commit via [`Self::commit_admitted_datagram`].
    pub fn prepare_probe_pad_datagram(
        &mut self,
        probe_id: u16,
        flags: u16,
        pad_len: u16,
        now: Instant,
    ) -> Result<Option<PreparedTxDatagram>, ProtocolError> {
        if !self.router.peer_supports_probe_pad() {
            return Ok(None);
        }
        let seq = self.next_transport_seq;
        let send_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        let pad = RtcProbePadDatagram {
            transport_seq: seq,
            send_ts_us,
            probe_id,
            flags,
            pad_len,
        };
        let mut buf = BytesMut::with_capacity(pad.wire_len());
        pad.encode(&mut buf)?;
        let wire = buf.freeze();
        let wire_len = wire.len();
        Ok(Some(PreparedTxDatagram {
            wire,
            transport_seq: seq,
            wire_len,
            rate_epoch: self.rate_epoch,
            probe_id,
            item: None,
            preparation_epoch: self.preparation_epoch,
        }))
    }

    /// Commits a staged datagram strictly AFTER QUIC `send_datagram` returned `Ok(())`: advances
    /// `next_transport_seq`, records exact wire bytes + `(rate_epoch, probe_id)` in the flight
    /// ring, updates RTX/NACK state, and increments `admitted_datagrams`.
    pub fn commit_admitted_datagram(&mut self, pkt: PreparedTxDatagram, now: Instant) {
        if pkt.preparation_epoch != self.preparation_epoch {
            return;
        }
        self.next_transport_seq = pkt.transport_seq.wrapping_add(1);
        self.record_sent_packet_size(
            pkt.transport_seq,
            pkt.wire_len,
            pkt.rate_epoch,
            pkt.probe_id,
            now,
        );
        let is_pad = pkt.item.is_none();
        if let Some(item) = pkt.item {
            if item.is_retransmit {
                self.retransmits_sent = self.retransmits_sent.saturating_add(1);
                self.record_rtx_bytes(pkt.wire_len, now);
            } else if !item.shard.header.is_disposable() {
                self.nack_ring.record_sent(item.shard, now);
            }
        }
        self.micro_probe
            .on_datagram_admitted(pkt.probe_id, pkt.wire_len, is_pad);
        self.datagrams_sent = self.datagrams_sent.saturating_add(1);
        self.admitted_datagrams = self.admitted_datagrams.saturating_add(1);
    }

    /// Zero-allocation requeue of backpressured staged datagrams (e.g. `ready_batch.drain(..)`).
    pub fn requeue_backpressured_drain<I>(&mut self, unsent: I, now: Instant)
    where
        I: DoubleEndedIterator<Item = PreparedTxDatagram>,
    {
        let mut any = false;
        for pkt in unsent.rev() {
            any = true;
            if pkt.preparation_epoch != self.preparation_epoch {
                continue;
            }
            if let Some(item) = pkt.item {
                self.pacer.requeue_front(item, now);
            }
        }
        if any {
            self.backpressured_sends = self.backpressured_sends.saturating_add(1);
            self.micro_probe.on_backpressure();
        }
    }

    /// Re-queues datagrams rejected by local QUIC backpressure onto the head of the pacer without
    /// advancing `next_transport_seq` or recording them in `sent_packet_ring` (so local send
    /// backpressure never masquerades as network packet loss).
    pub fn requeue_backpressured_datagrams(
        &mut self,
        unsent: Vec<PreparedTxDatagram>,
        now: Instant,
    ) {
        self.requeue_backpressured_drain(unsent.into_iter(), now);
    }

    /// Polls and immediately commits one paced datagram (zero-alloc convenience wrapper for
    /// discrete-event harnesses where every polled datagram is admitted directly onto the wire).
    pub fn poll_next_datagram(&mut self, now: Instant) -> Result<Option<Bytes>, ProtocolError> {
        let Some(pkt) = self.prepare_next_datagram(now)? else {
            return Ok(None);
        };
        let wire = pkt.wire.clone();
        self.commit_admitted_datagram(pkt, now);
        Ok(Some(wire))
    }

    pub fn next_send_deadline(&self) -> Option<Instant> {
        match (
            self.pacer.next_send_deadline(),
            self.micro_probe.next_deadline(),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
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
        let (v2_deliv_kbps, v2_settled_loss, v2_saw_rx_activity) =
            self.ingest_v2_rx_counters(feedback, now, rtt);
        let sample_loss = v2_settled_loss
            .unwrap_or_else(|| feedback.loss_rate())
            .clamp(0.0, 1.0);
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
            let decay = if self.observed_loss_rate > 0.022 {
                0.35
            } else if self.observed_loss_rate > 0.012 {
                0.15
            } else {
                0.03
            };
            self.observed_loss_rate += (sample_loss - self.observed_loss_rate) * decay;
            if self.observed_loss_rate < 1e-4 {
                self.observed_loss_rate = 0.0;
            }
        }

        let (twcc_acked_kbps, reverse_feedback_lost, twcc_saw_activity) =
            self.update_acked_receive_kbps(feedback, now, rtt);
        if v2_saw_rx_activity || twcc_saw_activity {
            self.last_rx_activity_at = Some(now);
        }
        // When the peer emits v2 cumulative counters, v2 is the authoritative receiver-clock
        // delivery sensor: NEVER fall back to a noisy 25ms TWCC micro-burst sample while
        // `v2_delivery_window_us` is still warming up or resetting after an idle gap!
        let live_acked_kbps = if feedback.rx_counters_v2.is_some() {
            self.recent_acked_kbps = v2_deliv_kbps;
            v2_deliv_kbps
        } else {
            twcc_acked_kbps
        };
        // Align `R_send` to the exact same time window as `R_deliv` so a cold-start `120–144 KB`
        // IDR sent before `v2_delivery_samples` began can never inflate `R_send` relative to
        // `R_deliv` and fabricate a false `delivery_deficit`!
        let send_window = if v2_deliv_kbps.is_some() {
            Duration::from_micros(self.v2_delivery_window_us)
                .clamp(Duration::from_millis(80), RATE_ESTIMATE_WINDOW)
        } else {
            RATE_ESTIMATE_WINDOW
        };
        let send_kbps = self
            .last_acked_packet_sent_at
            .and_then(|ts| self.wire_send_kbps_in_window(ts, send_window))
            .unwrap_or_else(|| self.current_send_kbps(now));
        let blackout_gap = rtt.saturating_mul(3).max(Duration::from_millis(250));
        let blackout_watchdog_active = !v2_saw_rx_activity
            && !twcc_saw_activity
            && send_kbps >= 400
            && self
                .last_rx_activity_at
                .is_some_and(|t| now.saturating_duration_since(t) >= blackout_gap);
        let target_before = self.current_abr_action().target_bitrate_kbps;
        let phase_before = self.rate_ctrl.gcc().phase();
        let wire_before = self.rate_ctrl.gcc().current_action().target_bitrate_kbps;
        let pacer_delay_ms = self.pacer.queued_normal_delay_ms();
        self.rate_ctrl.set_gcc_pacer_queue_delay_ms(pacer_delay_ms);
        self.rate_ctrl
            .set_gcc_burst_mean_len(self.burst_estimator.mean_burst_len());
        let pre_instant_congested = sample_loss > 0.005
            || self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Overusing;
        let pre_static_app_limited = !pre_instant_congested
            && pacer_delay_ms == 0
            && u64::from(send_kbps) * 100 < u64::from(target_before) * 45;
        // BBR app-limited wake hygiene: when waking from static desktop silence into an active
        // burst (e.g. a 170 KB IDR after 1s of 480 kbps idle), flush the prior 500ms static
        // delivery window so pre-wake idle samples never dilute the resumed burst into a false
        // delivery-deficit guillotine!
        let woke_from_static_idle = self.was_static_app_limited && !pre_static_app_limited;
        self.was_static_app_limited = pre_static_app_limited;
        if woke_from_static_idle && !pre_instant_congested {
            self.acked_samples.clear();
            self.acked_window_bytes = 0;
            self.acked_first_at = Some(now);
            self.recent_acked_kbps = None;
            self.v2_delivery_samples.clear();
            self.v2_delivery_window_bytes = 0;
            self.v2_delivery_window_us = 0;
        }
        // Strict delivery-rate tagging (zero 45s stale cache re-feed!).
        let delivery_sample = if woke_from_static_idle && !pre_instant_congested {
            DeliveryRateSample::Stale
        } else {
            match live_acked_kbps.filter(|&k| k > 0) {
                None => DeliveryRateSample::Stale,
                Some(k) if pre_static_app_limited => DeliveryRateSample::AppLimited(k),
                Some(k) => DeliveryRateSample::MeasuredSaturated(k),
            }
        };
        self.last_delivery_sample = delivery_sample;
        let rtx_kbps = self.recent_rtx_kbps(now);
        let enc_gain = self.update_encoder_gain_servo(now);
        let causal_loss = self.compute_post_cut_causal_loss(now, rtt, sample_loss);
        let backoff_before = self.rate_ctrl.gcc().last_backoff_at();
        // Step Layer-1 minimal 3-state GCC FIRST so `fec_ratio` and `MicroProbeController`
        // operate on the post-transition `BbrPhase` and `proven_ceiling_kbps`.
        let mut gcc_action = self
            .rate_ctrl
            .step_rtc_gcc_with_delivery_sample_and_blackout(
                feedback,
                now,
                rtt,
                send_kbps,
                delivery_sample,
                self.last_acked_packet_sent_at,
                causal_loss,
                blackout_watchdog_active,
            );
        if self.rate_ctrl.take_gcc_handover_reanchored() {
            self.micro_probe.reset_on_path_change(now);
        }
        let backoff_after = self.rate_ctrl.gcc().last_backoff_at();
        let phase_after_gcc = self.rate_ctrl.gcc().phase();
        let did_backoff = backoff_after != backoff_before && backoff_after.is_some();
        if did_backoff {
            self.micro_probe.abort_on_congestion(now);
        } else if phase_before == gcc::BbrPhase::Drain && phase_after_gcc == gcc::BbrPhase::Cruise {
            self.micro_probe.schedule_after_drain(now);
        }

        // Advance and resolve active bounded micro-probe cluster (`Impulse` / `DrainShadow` /
        // `Observe`) using `probe_id`-matched TWCC arrivals + v2 cumulative fallback.
        let twcc_truncated = feedback.twcc_samples.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES;
        if let Some(outcome) = self.micro_probe.on_feedback(
            now,
            self.epoch,
            feedback.echo_send_ts_us,
            self.rate_ctrl.gcc().standing_queue_ms(),
            self.rate_ctrl.gcc().standing_queue_hold_ms(),
            sample_loss,
            live_acked_kbps,
            feedback.rx_counters_v2,
            twcc_truncated,
            reverse_feedback_lost,
        ) {
            match outcome {
                probe::ProbeOutcome::Breakthrough {
                    achieved_kbps,
                    should_enter_startup,
                    ..
                } => {
                    gcc_action = self.rate_ctrl.apply_probe_breakthrough(
                        achieved_kbps,
                        should_enter_startup,
                        now,
                    );
                }
                probe::ProbeOutcome::WallHit {
                    confirmed_deliv_kbps,
                    cascade_step,
                } => {
                    gcc_action = self.rate_ctrl.apply_probe_wall_hit(
                        confirmed_deliv_kbps,
                        cascade_step,
                        now,
                    );
                }
                probe::ProbeOutcome::SendStarved | probe::ProbeOutcome::Inconclusive => {}
            }
        }

        // Attempt to start a bounded Toe-Dip / cascading micro-probe when cruising cleanly on
        // an active session (NEVER cuts `B_video`; gated off during static idle `< 500 kbps`).
        if self.rate_ctrl.gcc().phase() == gcc::BbrPhase::Cruise
            && !did_backoff
            && !blackout_watchdog_active
            && let Some(c_hat_kbps) = self.rate_ctrl.gcc().proven_ceiling_kbps()
        {
            let is_static_idle = self.rate_ctrl.gcc().is_app_limited()
                || send_kbps < probe::PROBE_MIN_ACTIVE_SEND_KBPS;
            let _ = self.micro_probe.maybe_start(probe::ProbeStartContext {
                now,
                epoch: self.epoch,
                rtt,
                c_hat_kbps,
                max_kbps: self.rate_ctrl.max_kbps(),
                send_kbps,
                deliv_kbps: live_acked_kbps.unwrap_or(send_kbps),
                loss_rate: sample_loss,
                standing_queue_ms: self.rate_ctrl.gcc().standing_queue_ms(),
                standing_queue_hold_ms: self.rate_ctrl.gcc().standing_queue_hold_ms(),
                is_static_idle,
                peer_supports_probe_pad: self.router.peer_supports_probe_pad(),
            });
        }

        let fec_ratio = self.estimated_fec_overhead_ratio_at(now);
        let action = self.rate_ctrl.partition_rtc_media_budget(
            gcc_action,
            fec_ratio,
            self.observed_loss_rate,
            rtx_kbps,
            enc_gain,
        );
        let phase_after = self.rate_ctrl.gcc().phase();
        let wire_after = self.rate_ctrl.gcc().current_action().target_bitrate_kbps;
        if did_backoff {
            self.last_gcc_backoff_at = backoff_after;
            self.last_backoff_cut_seq = Some(self.next_transport_seq);
            self.last_backoff_cut_at = Some(now);
            self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        } else if phase_after != phase_before
            || u64::from(wire_after.abs_diff(wire_before)) * 100
                >= u64::from(wire_before.max(1)) * 5
        {
            self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        }
        self.record_commanded_bitrate(action.target_bitrate_kbps, now);
        let instant_wire_congested = sample_loss > 0.005
            || self.rate_ctrl.gcc().bandwidth_usage() == BandwidthUsage::Overusing;
        let wire_congested =
            instant_wire_congested || self.rate_ctrl.gcc().had_recent_real_congestion(now);
        if wire_congested {
            self.observed_wire_congestion = true;
        }
        if let DeliveryRateSample::MeasuredSaturated(live) = delivery_sample {
            self.last_saturated_exit_kbps = Some(live);
        }
        self.sync_pacer_rate(action.target_bitrate_kbps);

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
        // This legacy reset does not advance the rate controller's path epoch.
        self.preparation_epoch = self.preparation_epoch.wrapping_add(1);
        self.pacer.reset_on_roam(now);
        self.nack_ring.clear();
        self.rate_ctrl.reset_on_roam(now);
        let action = self.current_abr_action();
        self.pacer
            .set_target_bitrate_kbps(action.target_bitrate_kbps);
        self.base_pacer_wire_kbps = (self.pacer.pacing_rate_bps() / 1_000).max(800) as u32;
        self.micro_probe.reset_on_path_change(now);
        self.last_rx_activity_at = None;
        self.was_static_app_limited = false;
        self.router.reset_on_roam(now);
        self.observed_loss_rate = 0.0;
        self.recent_feedback_loss_rate = 0.0;
        self.last_feedback_at = None;
        self.pli_pending_gop = None;
        self.last_pli_handled_gop = None;
        self.pending_roam_idr = true;
        self.pending_stream_exit_idr = false;
        self.had_rtc_frames_this_stint = false;
        self.pacer_overflow_needs_idr = false;
        self.active_idr_gop_id = None;
        self.active_idr_enqueued_at = None;
        self.active_idr_payload_bytes = 0;
        self.send_samples.clear();
        self.send_window_bytes = 0;
        self.p_media_samples.clear();
        self.p_media_window_bytes = 0;
        self.p_media_first_at = None;
        self.cmd_history.clear();
        self.last_enc_gain_update_at = None;
        self.rtx_samples.clear();
        self.rtx_window_bytes = 0;
        self.enc_gain_ewma = 1.0;
        self.last_backoff_cut_seq = None;
        self.last_backoff_cut_at = None;
        self.last_gcc_backoff_at = None;
        self.blind_gap_end_seq = None;
        self.sent_packet_ring.clear();
        self.acked_seq_tracker.clear();
        self.burst_estimator.clear();
        self.acked_samples.clear();
        self.acked_window_bytes = 0;
        self.acked_first_at = None;
        self.last_acked_at = None;
        self.recent_acked_kbps = None;
        self.prev_v2_counters = None;
        self.last_v2_feedback_seq = None;
        self.last_v2_acked_at = None;
        self.v2_delivery_samples.clear();
        self.v2_delivery_window_bytes = 0;
        self.v2_delivery_window_us = 0;
        self.v2_settled_samples.clear();
        self.v2_settled_rcvd_sum = 0;
        self.v2_settled_lost_sum = 0;
        self.last_v2_interval_loss_rate = None;
        self.last_delivery_sample = DeliveryRateSample::Stale;
        self.last_saturated_exit_kbps = None;
        self.rolling_fec_budget.clear();
        self.rate_epoch = self.rate_epoch.wrapping_add(1).max(1);
        self.observed_wire_congestion = false;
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
            admitted_datagrams: self.admitted_datagrams,
            backpressured_sends: self.backpressured_sends,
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
            wire_budget_kbps: self.rate_ctrl.wire_budget_kbps(self.router.current_mode()),
            enc_gain_ewma: self.enc_gain_ewma,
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

    /// Configures whether the receiver appends the v2 16-byte settled cumulative trailer to `0x18`
    /// feedback datagrams (enabled ONLY after positive v2 `RX_COUNTERS` negotiation).
    pub fn set_emit_rx_counters_v2(&mut self, enabled: bool) {
        self.reassembler.set_emit_rx_counters_v2(enabled);
    }

    pub fn emit_rx_counters_v2(&self) -> bool {
        self.reassembler.emit_rx_counters_v2()
    }

    /// Updates receiver-side v2 feature emission from a received `0x09 RtcCapabilitiesHeader`.
    pub fn set_peer_capabilities_header(&mut self, caps: RtcCapabilitiesHeader) {
        self.reassembler
            .set_emit_rx_counters_v2(caps.adaptive_enabled && caps.supports_rx_counters());
    }

    /// Updates receiver-side v2 feature emission from Stream-0 `RtcMediaCapabilities`.
    pub fn set_peer_capabilities(&mut self, version: u16, fec_schemes: u8, adaptive_enabled: bool) {
        let enabled = adaptive_enabled
            && version >= vela_protocol::RTC_PROTOCOL_VERSION_V2
            && (fec_schemes & vela_protocol::RTC_FEC_CAP_RX_COUNTERS) != 0;
        self.reassembler.set_emit_rx_counters_v2(enabled);
    }

    /// Processes a disposable `0x1D RtcProbePadDatagram`: updates wire bytes, TWCC timing, and
    /// settled counters while NEVER feeding it to frame reassembly, decoder, NACK, or PLI.
    pub fn on_probe_pad_datagram(
        &mut self,
        datagram: &[u8],
        now: Instant,
    ) -> Result<(), ProtocolError> {
        let pad = RtcProbePadDatagram::decode(datagram)?;
        let recv_ts_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        self.reassembler.on_probe_pad(pad, now, recv_ts_us);
        Ok(())
    }

    pub fn on_probe_pad_bytes(
        &mut self,
        datagram: Bytes,
        now: Instant,
    ) -> Result<(), ProtocolError> {
        self.on_probe_pad_datagram(&datagram, now)
    }

    pub fn probe_pads_received(&self) -> u64 {
        self.reassembler.probe_pads_received()
    }

    pub fn rx_total_wire_bytes(&self) -> u32 {
        self.reassembler.rx_total_wire_bytes()
    }

    pub fn settled_counters(&self) -> (u32, u32) {
        self.reassembler.settled_counters()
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
        let rx_now_us = now.saturating_duration_since(self.epoch).as_micros() as u32;
        let Some(prepared) = self.reassembler.prepare_feedback_at(now, rtt, rx_now_us) else {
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
            rx_counters_v2: None,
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
            rx_counters_v2: None,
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
            rx_counters_v2: None,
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
            rx_counters_v2: None,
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
                rx_counters_v2: None,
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
                rx_counters_v2: None,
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
            ring.record(seq, 1_000, 1, 0, t0 + Duration::from_millis(u64::from(i)));
        }
        let t_end = t0 + Duration::from_millis(499);
        // Lookup across wrap boundary is O(1) and exact.
        assert_eq!(
            ring.lookup(u32::MAX, t_end),
            Some((1_000, t0 + Duration::from_millis(200)))
        );
        assert_eq!(
            ring.lookup(0, t_end),
            Some((1_000, t0 + Duration::from_millis(201)))
        );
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
        let FramePrepareDecision::Prepare(snap) =
            sender.prepare_frame_snapshot(&hdr, pay.len(), t0)
        else {
            panic!("expected Prepare decision");
        };
        let prepared = RtcSenderEngine::prepare_frame_shards(hdr, &pay, snap).unwrap();
        assert!(!prepared.shards.is_empty());
        let outcome = sender.commit_prepared_frame(prepared, t0);
        assert!(outcome.is_committed());
        assert!(!outcome.needs_idr());
        assert_eq!(sender.telemetry().frames_enqueued, 1);

        // Layer-2 exact wire pacing: on WAN (80ms RTT) Startup uses bounded 1.14-1.20x gain
        // (never 1.30x * 1.25x = 1.625x stacking), while clean LAN (<10ms) unlocks 1.40x headroom.
        sender.sync_pacer_rate(20_000);
        let wan_rate_bps = sender.pacer_rate_bps();
        assert!(
            (18_000_000..=25_000_000).contains(&wan_rate_bps),
            "WAN Startup wire pacing must stay bounded around 1.14-1.20x, got {wan_rate_bps} bps"
        );
        sender.last_rtt = Duration::from_millis(2);
        sender.sync_pacer_rate(20_000);
        let lan_rate_bps = sender.pacer_rate_bps();
        assert!(
            lan_rate_bps > wan_rate_bps,
            "clean <10ms LAN must unlock higher burst headroom than WAN: {lan_rate_bps} vs {wan_rate_bps}"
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
            ring.record(seq, 1_000, 1, 0, ts);
            acked.mark_acked(seq);
        }
        est.advance(&acked, &ring, t0 + Duration::from_millis(300), rtt, None);
        assert_eq!(est.mean_burst_len(), 1.0);

        // Advance past 40 packets with 100% delivery -> still strictly B=1.0.
        for seq in 17..=48u32 {
            let ts = t0 + Duration::from_millis(u64::from(seq));
            ring.record(seq, 1_000, 1, 0, ts);
            acked.mark_acked(seq);
        }
        est.advance(&acked, &ring, t0 + Duration::from_millis(400), rtt, None);
        assert_eq!(est.mean_burst_len(), 1.0);

        // 2. Saturated 48-sample TWCC eviction + jitter: seqs 50..=64 were evicted from twcc_buf,
        //    seq 49 arrived late alongside 65..=111 -> `blind_resume_seq = Some(112)` skips past
        //    `max_seq` so 50..=64 NEVER fabricate a 15-packet burst.
        for seq in 49..=140u32 {
            let ts = t0 + Duration::from_millis(400 + u64::from(seq - 48));
            ring.record(seq, 1_000, 1, 0, ts);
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

    #[test]
    fn rtc_exit_during_fec_resets_retransmits_and_requests_a_fresh_reference() {
        let now = Instant::now();
        for revoke_caps in [false, true] {
            let mut sender = RtcSenderEngine::new(
                20_000,
                50_000,
                120,
                RtcRoutingPolicy::ForceRtcIfNegotiated,
                now,
            );
            sender.set_peer_capabilities(1, 1080, 0x03, true);
            sender.evaluate_mode(now, Duration::from_millis(60), 0.02, Some(1200));
            let (idr, data) = make_frame(1, 0, true, 24_000);
            sender.enqueue_video_frame(&idr, &data, now).unwrap();
            assert!(sender.poll_next_datagram(now).unwrap().is_some());
            assert!(sender.telemetry().nack_ring_bytes > 0);
            assert!(sender.telemetry().pending_pacer_shards > 0);

            sender.set_observed_loss_rate(0.02);
            let (reference, data) = make_frame(1, 1, false, 32_000);
            let FramePrepareDecision::Prepare(snapshot) =
                sender.prepare_frame_snapshot(&reference, data.len(), now)
            else {
                panic!("missing FEC snapshot");
            };
            let frame = RtcSenderEngine::prepare_frame_shards(reference, &data, snapshot).unwrap();
            assert!(frame.parity_count > 0);
            if revoke_caps {
                sender.set_peer_capabilities(1, 1080, 0x03, false);
            } else {
                sender.set_routing_policy(RtcRoutingPolicy::ForceStream);
            }
            let dropped = sender.commit_prepared_frame(frame, now);
            assert!(!dropped.is_committed());
            assert!(
                dropped.needs_idr(),
                "a skipped reference cannot silently break the GOP"
            );
            assert_eq!(sender.telemetry().pending_pacer_shards, 0);
            assert_eq!(sender.telemetry().nack_ring_bytes, 0);
            assert!(
                sender
                    .poll_next_datagram(now + Duration::from_secs(1))
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn stale_prepared_idr_cannot_cross_a_reset_or_an_rtc_roundtrip() {
        let now = Instant::now();
        for roam in [true, false] {
            let mut sender = RtcSenderEngine::new(
                20_000,
                50_000,
                120,
                RtcRoutingPolicy::ForceRtcIfNegotiated,
                now,
            );
            sender.set_peer_capabilities(1, 1080, 0x03, true);
            sender.evaluate_mode(now, Duration::from_millis(60), 0.02, Some(1200));
            let (idr, data) = make_frame(1, 0, true, 32_000);
            let FramePrepareDecision::Prepare(snapshot) =
                sender.prepare_frame_snapshot(&idr, data.len(), now)
            else {
                panic!("missing IDR snapshot");
            };
            let frame = RtcSenderEngine::prepare_frame_shards(idr, &data, snapshot).unwrap();
            if roam {
                sender.reset_on_roam(now);
            } else {
                sender.set_routing_policy(RtcRoutingPolicy::ForceStream);
                sender.set_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
                sender.evaluate_mode(now, Duration::from_millis(60), 0.02, Some(1200));
            }
            let dropped = sender.commit_prepared_frame(frame, now);
            assert!(!dropped.is_committed(), "stale IDR after roam={roam}");
            assert!(dropped.needs_idr());
            assert_eq!(sender.telemetry().frames_enqueued, 0);
            let (fresh, data) = make_frame(2, 1, true, 10_000);
            sender.enqueue_video_frame(&fresh, &data, now).unwrap();
            assert!(!sender.has_pending_roam_idr());
            let wire = sender.poll_next_datagram(now).unwrap().unwrap();
            assert_eq!(
                VideoShardHeader::decode_datagram(&wire).unwrap().0.gop_id,
                2
            );
        }
    }

    #[test]
    fn commit_prepared_frame_drops_stale_shards_on_path_epoch_advance_or_mode_switch() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            12_000,
            50_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            1,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        assert_eq!(
            sender.evaluate_mode(t0, Duration::from_millis(60), 0.02, Some(1200)),
            VideoTransportMode::VelaRtc
        );
        sender.set_observed_loss_rate(0.20);

        // 1. Advance `path_epoch` while a frame is being prepared unlocked -> commit MUST drop.
        let (hdr1, pay1) = make_frame(1, 0, true, 64_000);
        let FramePrepareDecision::Prepare(snap1) =
            sender.prepare_frame_snapshot(&hdr1, pay1.len(), t0)
        else {
            panic!("expected Prepare decision for GOP 1 IDR");
        };
        let prepared1 = RtcSenderEngine::prepare_frame_shards(hdr1, &pay1, snap1).unwrap();
        assert!(prepared1.parity_count > 0);
        assert!(sender.on_path_changed(snap1.path_epoch + 1, 8_000, 60, t0));
        // Re-enter VelaRtc on the new epoch so only `path_epoch` differs.
        assert_eq!(
            sender.evaluate_mode(
                t0 + Duration::from_millis(5),
                Duration::from_millis(60),
                0.02,
                Some(1200),
            ),
            VideoTransportMode::VelaRtc
        );
        let outcome1 = sender.commit_prepared_frame(prepared1, t0 + Duration::from_millis(6));
        assert!(
            !outcome1.is_committed(),
            "stale path_epoch prepared frame must be discarded"
        );
        assert!(
            outcome1.needs_idr(),
            "discarding stale frame after roam must preserve needs_idr"
        );
        assert_eq!(sender.telemetry().frames_enqueued, 0);
        assert_eq!(sender.telemetry().shards_enqueued, 0);
        assert_eq!(sender.telemetry().pending_pacer_shards, 0);

        // 2. Switch mode to `StreamPerFrame` during unlocked preparation -> commit MUST drop.
        let t1 = t0 + Duration::from_millis(10);
        let (hdr2, pay2) = make_frame(2, 1, true, 64_000);
        let FramePrepareDecision::Prepare(snap2) =
            sender.prepare_frame_snapshot(&hdr2, pay2.len(), t1)
        else {
            panic!("expected Prepare decision for GOP 2 IDR");
        };
        let prepared2 = RtcSenderEngine::prepare_frame_shards(hdr2, &pay2, snap2).unwrap();
        sender.set_routing_policy(RtcRoutingPolicy::ForceStream);
        assert_eq!(
            sender.evaluate_mode(
                t1 + Duration::from_millis(2),
                Duration::from_millis(2),
                0.0,
                Some(1200),
            ),
            VideoTransportMode::StreamPerFrame
        );
        let outcome2 = sender.commit_prepared_frame(prepared2, t1 + Duration::from_millis(3));
        assert!(
            !outcome2.is_committed(),
            "prepared frame must be discarded when mode switched to StreamPerFrame"
        );
        assert_eq!(sender.telemetry().frames_enqueued, 0);
        assert_eq!(sender.telemetry().shards_enqueued, 0);
        assert_eq!(sender.telemetry().pending_pacer_shards, 0);

        // 3. Supersede `latest_gop_id` during unlocked preparation -> commit MUST drop obsolete frame.
        sender.set_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        let t2 = t1 + Duration::from_millis(10);
        assert_eq!(
            sender.evaluate_mode(t2, Duration::from_millis(60), 0.02, Some(1200)),
            VideoTransportMode::VelaRtc
        );
        let (old_hdr, old_pay) = make_frame(2, 2, true, 32_000);
        let FramePrepareDecision::Prepare(snap_old) =
            sender.prepare_frame_snapshot(&old_hdr, old_pay.len(), t2)
        else {
            panic!("expected Prepare decision");
        };
        let prepared_old =
            RtcSenderEngine::prepare_frame_shards(old_hdr, &old_pay, snap_old).unwrap();

        let (new_hdr, new_pay) = make_frame(3, 3, true, 16_000);
        let FramePrepareDecision::Prepare(snap_new) =
            sender.prepare_frame_snapshot(&new_hdr, new_pay.len(), t2)
        else {
            panic!("expected Prepare decision for newer GOP 3");
        };
        let prepared_new =
            RtcSenderEngine::prepare_frame_shards(new_hdr, &new_pay, snap_new).unwrap();
        assert!(
            sender
                .commit_prepared_frame(prepared_new, t2 + Duration::from_millis(1))
                .is_committed()
        );
        let frames_after_new = sender.telemetry().frames_enqueued;
        let shards_after_new = sender.telemetry().shards_enqueued;

        let outcome_old = sender.commit_prepared_frame(prepared_old, t2 + Duration::from_millis(2));
        assert!(
            !outcome_old.is_committed(),
            "superseded GOP prepared frame must be discarded"
        );
        assert_eq!(sender.telemetry().frames_enqueued, frames_after_new);
        assert_eq!(sender.telemetry().shards_enqueued, shards_after_new);
    }

    #[test]
    fn fec_offload_threshold_keeps_zero_parity_and_small_p_frames_inline() {
        let (zero_loss_idr, _) = make_frame(1, 0, true, 120_000);
        assert!(
            !should_offload_fec_sharding(&zero_loss_idr, 120_000, 0.0),
            "zero-parity keyframes must stay inline"
        );

        let (small_p, _) = make_frame(1, 1, false, 4_000);
        assert!(
            !should_offload_fec_sharding(&small_p, 4_000, 0.022),
            "small P-frames must stay inline to avoid thread-hop latency"
        );

        let (heavy_idr, _) = make_frame(1, 2, true, 120_000);
        assert!(
            should_offload_fec_sharding(&heavy_idr, 120_000, 0.022),
            "large lossy keyframes must offload to spawn_blocking"
        );
    }

    #[test]
    fn nack_ring_pruning_releases_shared_envelope_bytes_promptly() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            100_000,
            100_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        let hdr = VideoFrameHeader {
            codec: vela_protocol::VideoCodec::Hevc,
            flags: vela_protocol::VIDEO_FLAG_KEYFRAME,
            gop_id: 1,
            frame_id: 1,
            width: 1920,
            height: 1080,
            pts_us: 16_667,
        };
        let payload = vec![0xABu8; 32 * 1024];
        sender.set_peer_capabilities(1, 1080, 0x03, true);
        sender.evaluate_mode(t0, Duration::from_millis(20), 0.0, Some(1200));
        let enqueue = |sender: &mut RtcSenderEngine, header, now| {
            let FramePrepareDecision::Prepare(snapshot) =
                sender.prepare_frame_snapshot(&header, payload.len(), now)
            else {
                panic!("missing frame snapshot");
            };
            let frame = RtcSenderEngine::prepare_frame_shards(header, &payload, snapshot).unwrap();
            let probe = frame.shards[0].payload.clone();
            assert!(sender.commit_prepared_frame(frame, now).is_committed());
            probe
        };
        let acked = enqueue(&mut sender, hdr, t0);

        let mut now = t0;
        let mut sent = 0usize;
        while let Some(dgram) = sender.poll_next_datagram(now).unwrap() {
            sent += 1;
            drop(dgram);
            now += Duration::from_millis(1);
        }
        assert!(sent > 1);
        assert!(!acked.is_unique());
        assert!(
            sender.telemetry().nack_ring_bytes > 0,
            "transmitted non-disposable shards should be retained in NackRing until ACKed"
        );

        // ACK frame (gop=1, frame=1): NackRing must drop all PreparedShards for that frame immediately.
        let fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 1000,
            hold_time_us: 500,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        sender.on_feedback(
            &fb,
            now + Duration::from_millis(20),
            Duration::from_millis(20),
        );
        assert_eq!(
            sender.telemetry().nack_ring_bytes,
            0,
            "on_ack_decoded must drop all PreparedShard references so shared envelope Bytes buffers are freed"
        );

        assert!(
            acked.is_unique(),
            "ACK must release the actual backing buffer"
        );

        // Also verify expiration pruning drops un-ACKed shards once retention expires.
        let hdr2 = VideoFrameHeader {
            frame_id: 2,
            flags: 0,
            pts_us: 33_334,
            ..hdr
        };
        let t2 = now + Duration::from_millis(30);
        let expired = enqueue(&mut sender, hdr2, t2);
        let mut t_poll = t2;
        while let Some(dgram) = sender.poll_next_datagram(t_poll).unwrap() {
            drop(dgram);
            t_poll += Duration::from_millis(1);
        }
        assert!(sender.telemetry().nack_ring_bytes > 0);

        assert!(!expired.is_unique());
        let fb_stale = VideoFeedbackDatagram {
            feedback_seq: 2,
            ..fb
        };
        sender.on_feedback(
            &fb_stale,
            t_poll + Duration::from_secs(2),
            Duration::from_millis(20),
        );
        assert_eq!(
            sender.telemetry().nack_ring_bytes,
            0,
            "prune_expired must drop expired PreparedShard references so shared envelope Bytes buffers are freed"
        );
        assert!(
            expired.is_unique(),
            "expiry must release the actual backing buffer"
        );
    }

    #[test]
    fn zero_loss_static_rtc_exit_never_pollutes_stream_ceiling_and_clears_windows() {
        use vela_protocol::{
            RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_PROTOCOL_VERSION, TwccArrivalSample,
        };
        let t0 = Instant::now();
        let mut sender =
            RtcSenderEngine::new(20_000, 50_000, 60, RtcRoutingPolicy::AutoPreferRtcOnWan, t0);
        sender.set_peer_capabilities(
            RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            RTC_FEC_XOR | RTC_FEC_RS_GF256,
            true,
        );
        assert_eq!(
            sender.evaluate_mode(t0, Duration::from_millis(30), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );

        // Enqueue tiny static desktop frames (~250 kbps) at 0% loss across 400ms with 4 feedbacks
        // spaced 100ms apart (< idle_gap_reset) so `recent_acked_kbps` is populated.
        let mut now = t0;
        for round in 0..4u32 {
            now += Duration::from_millis(100);
            let fid = round + 1;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: fid,
                pts_us: u64::from(fid) * 100_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 1 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let _ = sender.enqueue_video_frame(&hdr, &[0xAB; 512], now).unwrap();
            let mut seqs = Vec::new();
            while let Some(dg) = sender.poll_next_datagram(now).unwrap() {
                let (sh, _) = VideoShardHeader::decode_datagram(&dg).unwrap();
                seqs.push((sh.transport_seq, sh.send_ts_us));
            }
            let fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: fid,
                echo_send_ts_us: seqs.last().map_or(0, |s| s.1),
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: fid,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: seqs
                    .iter()
                    .map(|&(seq, send_ts)| TwccArrivalSample {
                        transport_seq: seq,
                        send_ts_us: send_ts,
                        recv_ts_us: send_ts.wrapping_add(15_000),
                    })
                    .collect(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            let _ = sender.on_feedback(
                &fb,
                now + Duration::from_millis(30),
                Duration::from_millis(30),
            );
        }
        assert!(
            sender.telemetry().acked_receive_kbps.is_some(),
            "active feedback should compute recent_acked_kbps"
        );
        assert!(
            !sender.observed_wire_congestion,
            "zero-loss static traffic must not set observed_wire_congestion"
        );

        // Exit VelaRtc -> StreamPerFrame: MUST NOT export a fake 4 Mbps bottleneck ceiling,
        // and MUST clear all sliding windows.
        let t_exit = now + Duration::from_secs(1);
        sender.set_routing_policy(RtcRoutingPolicy::ForceStream);
        assert_eq!(
            sender.video_transport_mode(),
            VideoTransportMode::StreamPerFrame
        );
        assert!(
            sender
                .rate_ctrl()
                .stream()
                .measured_ceiling_kbps()
                .is_none(),
            "zero-loss static VelaRtc exit must NEVER pollute StreamPerFrame 120s ceiling: {:?}",
            sender.rate_ctrl().stream().measured_ceiling_kbps()
        );
        assert!(sender.recent_acked_kbps.is_none());
        assert!(sender.acked_samples.is_empty());
        assert_eq!(sender.acked_window_bytes, 0);
        assert!(sender.acked_first_at.is_none());
        assert!(sender.sent_packet_ring.is_empty());

        // Contrast: when genuine wire congestion occurs in VelaRtc, exit DOES record bottleneck ceiling.
        sender.set_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        assert_eq!(
            sender.evaluate_mode(t_exit, Duration::from_millis(30), 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        let mut cong_now = t_exit;
        for round in 0..4u32 {
            cong_now += Duration::from_millis(100);
            let fid = 10 + round;
            let hdr = VideoFrameHeader {
                gop_id: 2,
                frame_id: fid,
                pts_us: u64::from(fid) * 100_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 10 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let _ = sender
                .enqueue_video_frame(&hdr, &[0xCD; 8_000], cong_now)
                .unwrap();
            let mut cong_seqs = Vec::new();
            let mut tp = cong_now;
            let drain_deadline = cong_now + Duration::from_millis(90);
            loop {
                if let Some(dg) = sender.poll_next_datagram(tp).unwrap() {
                    let (sh, _) = VideoShardHeader::decode_datagram(&dg).unwrap();
                    cong_seqs.push((sh.transport_seq, sh.send_ts_us));
                    tp += Duration::from_millis(1);
                } else if let Some(next_at) = sender.next_send_deadline()
                    && next_at <= drain_deadline
                {
                    tp = next_at.max(tp + Duration::from_millis(1));
                } else {
                    break;
                }
            }
            let cong_fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: round + 1,
                echo_send_ts_us: cong_seqs.last().map_or(0, |s| s.1),
                hold_time_us: 0,
                highest_decoded_gop_id: 2,
                highest_decoded_frame_id: fid,
                pli_gop_id: 0,
                loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.10),
                twcc_samples: cong_seqs
                    .iter()
                    .take(48)
                    .map(|&(seq, send_ts)| TwccArrivalSample {
                        transport_seq: seq,
                        send_ts_us: send_ts,
                        recv_ts_us: send_ts.wrapping_add(20_000),
                    })
                    .collect(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            let _ = sender.on_feedback(
                &cong_fb,
                cong_now + Duration::from_millis(30),
                Duration::from_millis(30),
            );
        }
        assert!(sender.observed_wire_congestion);
        let proven_after_congestion = sender.last_saturated_exit_kbps;
        assert!(
            proven_after_congestion.is_some(),
            "active congestion window must populate last_saturated_exit_kbps"
        );
        // Drain any remaining paced shards from the congestion burst before desktop goes static.
        let mut flush_tp = cong_now + Duration::from_millis(100);
        while let Some(next_at) = sender.next_send_deadline() {
            flush_tp = flush_tp.max(next_at);
            while sender.poll_next_datagram(flush_tp).unwrap().is_some() {}
            flush_tp += Duration::from_millis(2);
        }
        assert_eq!(sender.pacer_queue_delay_ms(), 0);
        // Subsequent zero-loss static desktop frames within 10s of real congestion MUST NOT
        // overwrite `last_saturated_exit_kbps` with an idle rate!
        let mut idle_now = flush_tp + Duration::from_secs(1);
        for round in 0..4u32 {
            idle_now += Duration::from_millis(100);
            let fid = 30 + round;
            let hdr = VideoFrameHeader {
                gop_id: 3,
                frame_id: fid,
                pts_us: u64::from(fid) * 100_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if fid == 30 { VIDEO_FLAG_KEYFRAME } else { 0 },
            };
            let _ = sender
                .enqueue_video_frame(&hdr, &[0x11; 256], idle_now)
                .unwrap();
            let mut idle_seqs = Vec::new();
            let mut idle_tp = idle_now;
            let idle_drain_deadline = idle_now + Duration::from_millis(20);
            loop {
                if let Some(dg) = sender.poll_next_datagram(idle_tp).unwrap() {
                    let (sh, _) = VideoShardHeader::decode_datagram(&dg).unwrap();
                    idle_seqs.push((sh.transport_seq, sh.send_ts_us));
                    idle_tp += Duration::from_millis(1);
                } else if let Some(next_at) = sender.next_send_deadline()
                    && next_at <= idle_drain_deadline
                {
                    idle_tp = next_at.max(idle_tp + Duration::from_millis(1));
                } else {
                    break;
                }
            }
            assert_eq!(sender.pacer_queue_delay_ms(), 0);
            let idle_fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: 10 + round,
                echo_send_ts_us: idle_seqs.last().map_or(0, |s| s.1),
                hold_time_us: 0,
                highest_decoded_gop_id: 3,
                highest_decoded_frame_id: fid,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: idle_seqs
                    .iter()
                    .map(|&(seq, send_ts)| TwccArrivalSample {
                        transport_seq: seq,
                        send_ts_us: send_ts,
                        recv_ts_us: send_ts.wrapping_add(15_000),
                    })
                    .collect(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            let _ = sender.on_feedback(
                &idle_fb,
                idle_now + Duration::from_millis(30),
                Duration::from_millis(30),
            );
        }
        let idle_send_kbps = sender.current_send_kbps(idle_now + Duration::from_millis(30));
        assert_eq!(
            sender.last_saturated_exit_kbps,
            proven_after_congestion,
            "zero-loss static traffic within 10s of prior congestion must not overwrite last_saturated_exit_kbps (usage={:?}, pacer_delay_ms={}, target={}, send_kbps={})",
            sender.gcc().bandwidth_usage(),
            sender.pacer_queue_delay_ms(),
            sender.current_abr_action().target_bitrate_kbps,
            idle_send_kbps,
        );
        sender.set_routing_policy(RtcRoutingPolicy::ForceStream);
        assert!(
            sender
                .rate_ctrl()
                .stream()
                .measured_ceiling_kbps()
                .is_some(),
            "genuine congested VelaRtc exit must export proven bottleneck ceiling"
        );
    }

    #[test]
    fn cellular_burst_loss_recovery_releases_pacer_drain_cap_and_decays_fec_promptly() {
        // Reproduce live 2026-12-26 08:20:50Z moving-hotspot burst loss (65% loss -> 0% loss):
        // once live receiver feedback returns to 0% loss with Normal delay, FramePacer MUST
        // immediately release its 800 kbps drain cap back to >= target_bitrate_kbps instead of
        // staying throttled for 15+ feedbacks on stale EWMA `observed_loss_rate`, and FEC EWMA
        // must decay promptly from the burst spike.
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            4_500,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(1, 1080, 0x03, true);
        let _ = sender.evaluate_mode(t0, Duration::from_millis(85), 0.0, Some(1080));

        // 1) Transient 65% cellular burst loss with low acked throughput (77 kbps).
        sender.recent_acked_kbps = Some(77);
        let burst_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 100_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: ((0.65 * 65535.0) as u16),
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let _ = sender.on_feedback(
            &burst_fb,
            t0 + Duration::from_millis(250),
            Duration::from_millis(300),
        );
        assert!(
            sender.pacer_rate_bps() < 1_200_000,
            "active 65% burst loss should engage pacer_drain_cap, got {} bps",
            sender.pacer_rate_bps()
        );

        // 2) Live loss returns to 0% with Normal delay -> pacer_drain_cap must release IMMEDIATELY.
        let clean_fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 2,
            echo_send_ts_us: 200_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 2,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let _ = sender.on_feedback(
            &clean_fb,
            t0 + Duration::from_millis(500),
            Duration::from_millis(90),
        );
        assert!(
            sender.pacer_rate_bps() >= 2_000_000,
            "0%-loss live feedback must immediately release pacer_drain_cap to >= 2 Mbps, got {} bps",
            sender.pacer_rate_bps()
        );

        // 3) After 8 clean feedbacks, burst-spiked observed_loss_rate must decay below 1.5%.
        for seq in 3..=9u32 {
            let fb = VideoFeedbackDatagram {
                feedback_seq: seq,
                ..clean_fb.clone()
            };
            let _ = sender.on_feedback(
                &fb,
                t0 + Duration::from_millis(u64::from(seq) * 250),
                Duration::from_millis(90),
            );
        }
        assert!(
            sender.observed_loss_rate < 0.015,
            "observed_loss_rate should decay cleanly below 1.5% within 8 clean feedbacks, got {:.4}",
            sender.observed_loss_rate
        );
    }

    #[test]
    fn gcc_1s_sticky_loss_tracker_single_wall_hit_never_triple_cuts_or_wipes_ceiling_on_probe() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(24);
        let mut sender = RtcSenderEngine::new(
            8_000,
            50_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        sender.set_audio_bitrate_kbps(128);
        let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(1150));

        let mut receiver = RtcReceiverEngine::new(t0);
        let mut now = t0;
        let mut frame_id = 0u32;

        // Helper to push frames at `kbps` for `dur_ms`, dropping packets above a hard 6.8 Mbps wall
        // (zero buffer, flat 24ms RTT), delivering real `RtcReceiverEngine` feedback every 50ms.
        let mut step_phase = |sender: &mut RtcSenderEngine,
                              receiver: &mut RtcReceiverEngine,
                              now: &mut Instant,
                              dur_ms: u64,
                              send_kbps_override: Option<u32>,
                              policer_kbps: u32,
                              min_wire_seen: &mut u32,
                              max_wire_seen: &mut u32,
                              max_fps_seen: &mut u8| {
            let end = *now + Duration::from_millis(dur_ms);
            let mut next_frame = *now;
            let mut next_fb = *now + Duration::from_millis(50);
            let mut bucket_bytes = 4.0 * (RTC_MAX_DATAGRAM_BYTES as f64);
            let mut last_bucket = *now;
            let mut in_flight: VecDeque<(Instant, Bytes)> = VecDeque::new();
            let mut fb_q: VecDeque<(Instant, Bytes)> = VecDeque::new();
            while *now < end {
                if next_frame <= *now {
                    let act = sender.current_abr_action();
                    let eff_kbps = send_kbps_override.unwrap_or(act.target_bitrate_kbps);
                    let bytes = ((f64::from(eff_kbps) * 125.0) / 60.0)
                        .round()
                        .clamp(1200.0, 40_000.0) as usize;
                    let hdr = VideoFrameHeader {
                        gop_id: 1,
                        frame_id,
                        pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                        width: 2600,
                        height: 1200,
                        codec: VideoCodec::Hevc,
                        flags: if frame_id == 0 {
                            VIDEO_FLAG_KEYFRAME
                        } else {
                            0
                        },
                    };
                    frame_id += 1;
                    let _ = sender.enqueue_video_frame(&hdr, &vec![0x5Au8; bytes], *now);
                    next_frame += Duration::from_micros(16_667);
                }
                while let Some(dg) = sender.poll_next_datagram(*now).unwrap() {
                    let dt = now.saturating_duration_since(last_bucket).as_secs_f64();
                    last_bucket = *now;
                    bucket_bytes = (bucket_bytes + (f64::from(policer_kbps) * 125.0) * dt)
                        .min(4.0 * (RTC_MAX_DATAGRAM_BYTES as f64));
                    if bucket_bytes >= dg.len() as f64 {
                        bucket_bytes -= dg.len() as f64;
                        in_flight.push_back((*now + Duration::from_millis(12), dg));
                    }
                }
                while in_flight.front().is_some_and(|(t, _)| *t <= *now) {
                    let (_, dg) = in_flight.pop_front().unwrap();
                    let _ = receiver.on_shard_bytes(dg, *now);
                }
                if next_fb <= *now {
                    if let Some(fb) = receiver.poll_feedback_datagram(*now, rtt).unwrap() {
                        fb_q.push_back((*now + Duration::from_millis(12), fb));
                    }
                    next_fb += Duration::from_millis(50);
                }
                while fb_q.front().is_some_and(|(t, _)| *t <= *now) {
                    let (_, raw) = fb_q.pop_front().unwrap();
                    let fb = VideoFeedbackDatagram::decode(&raw).unwrap();
                    let _ = sender.on_feedback(&fb, *now, rtt);
                    let wire = sender
                        .rate_ctrl()
                        .wire_budget_kbps(sender.video_transport_mode());
                    *min_wire_seen = (*min_wire_seen).min(wire);
                    *max_wire_seen = (*max_wire_seen).max(wire);
                    *max_fps_seen = (*max_fps_seen).max(sender.current_abr_action().target_fps);
                }
                *now += Duration::from_millis(2);
            }
        };

        let mut min_wire = u32::MAX;
        let mut max_wire = 0u32;
        let mut max_fps = 0u8;
        // 1) Warm cleanly at 6.2 Mbps for 1.5s, then slam into 6.8 Mbps zero-buffer wall at 10 Mbps for 300ms.
        step_phase(
            &mut sender,
            &mut receiver,
            &mut now,
            1_500,
            Some(6_200),
            6_800,
            &mut min_wire,
            &mut max_wire,
            &mut max_fps,
        );
        min_wire = u32::MAX;
        max_wire = 0;
        max_fps = 0;
        step_phase(
            &mut sender,
            &mut receiver,
            &mut now,
            350,
            Some(10_000),
            6_800,
            &mut min_wire,
            &mut max_wire,
            &mut max_fps,
        );
        // 2) Run closed-loop for 12s through the 1s sticky LossTracker window AND multiple ProbeUp cycles.
        max_wire = 0;
        max_fps = 0;
        step_phase(
            &mut sender,
            &mut receiver,
            &mut now,
            12_000,
            None,
            6_800,
            &mut min_wire,
            &mut max_wire,
            &mut max_fps,
        );

        assert!(
            min_wire >= 4_500,
            "1s sticky LossTracker caused multi-cut collapse to {min_wire} kbps (< 4500)"
        );
        assert!(
            max_wire <= 9_200,
            "ProbeUp wiped ceiling and spiked wire_budget to {max_wire} kbps (> 9200)"
        );
        assert!(
            max_fps <= 60,
            "6.8 Mbps policer must NEVER flip target_fps to {max_fps}fps (120fps)"
        );
        let ceil = sender.gcc().proven_ceiling_kbps().unwrap_or(0);
        assert!(
            (5_000..=7_800).contains(&ceil),
            "proven ceiling should stay near 6.8 Mbps [5000..7800], got {ceil}"
        );
    }

    #[test]
    fn enc_gain_servo_60fps_and_35fps_source_under_120fps_cap_with_250ms_vbv_lag_is_monotonic() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(24);
        let mut sender = RtcSenderEngine::new(
            12_000,
            50_000,
            120,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities(
            vela_protocol::RTC_PROTOCOL_VERSION,
            RTC_MAX_DATAGRAM_BYTES as u16,
            vela_protocol::RTC_FEC_XOR | vela_protocol::RTC_FEC_RS_GF256,
            true,
        );
        sender.set_audio_bitrate_kbps(128);
        let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(1150));

        // Force target_fps=120 while actual game emits 60fps for 3s then 35fps for 3s,
        // with exact 1.0x wall-clock bitrate matching a 250ms delayed command!
        let mut now = t0;
        let mut frame_id = 0u32;
        let mut cmd_delay_q: VecDeque<(Instant, u32)> = VecDeque::new();
        let mut applied_kbps = 12_000u32;
        let mut max_gain = 1.0f64;
        let mut prev_target: Option<u32> = None;
        let mut max_drop_pct = 0.0f64;

        for step in 0..240u64 {
            let source_fps: f64 = if step < 120 { 60.0 } else { 35.0 };
            let dt_us = (1_000_000.0f64 / source_fps).round() as u64;
            let act = sender.current_abr_action();
            cmd_delay_q.push_back((now + Duration::from_millis(250), act.target_bitrate_kbps));
            while cmd_delay_q.front().is_some_and(|(t, _)| *t <= now) {
                applied_kbps = cmd_delay_q.pop_front().unwrap().1;
            }
            let bytes = ((f64::from(applied_kbps) * 125.0) / source_fps).round() as usize;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 2600,
                height: 1200,
                codec: VideoCodec::Hevc,
                flags: if frame_id == 0 {
                    VIDEO_FLAG_KEYFRAME
                } else {
                    0
                },
            };
            frame_id += 1;
            let _ = sender.enqueue_video_frame(&hdr, &vec![0x3Cu8; bytes], now);
            // Drain paced datagrams in realistic 2ms slices across the frame interval.
            let frame_end = now + Duration::from_micros(dt_us);
            let mut drain_t = now;
            while drain_t < frame_end {
                while sender.poll_next_datagram(drain_t).unwrap().is_some() {}
                drain_t = (drain_t + Duration::from_millis(2)).min(frame_end);
            }
            while sender.poll_next_datagram(frame_end).unwrap().is_some() {}
            now = frame_end;

            if step % 10 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: (step / 10) as u32 + 1,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                let next_act = sender.on_feedback(&fb, now, rtt);
                max_gain = max_gain.max(sender.telemetry().enc_gain_ewma);
                if step >= 30 {
                    if let Some(prev) = prev_target
                        && next_act.target_bitrate_kbps < prev
                    {
                        let drop_pct = ((prev - next_act.target_bitrate_kbps) as f64
                            / f64::from(prev.max(1)))
                            * 100.0;
                        max_drop_pct = max_drop_pct.max(drop_pct);
                    }
                    prev_target = Some(next_act.target_bitrate_kbps);
                }
            }
        }

        assert!(
            max_gain <= 1.12,
            "60fps/35fps source at 1.0x wall-clock bitrate under 120fps cap hallucinated enc_gain={max_gain:.2}x (> 1.12x)"
        );
        assert!(
            max_drop_pct < 6.0,
            "250ms VBV lag caused false downward target oscillation {max_drop_pct:.1}%/tick (>= 6.0%)"
        );
    }

    #[test]
    fn on_feedback_uses_post_transition_fec_ratio_eliminating_probe_cruise_cliff() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(28);
        let mut sender = RtcSenderEngine::new(
            4_500,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        sender.set_peer_capabilities(1, RTC_MAX_DATAGRAM_BYTES as u16, 0x03, true);
        sender.set_audio_bitrate_kbps(128);
        sender.evaluate_mode(t0, rtt, 0.0, Some(RTC_MAX_DATAGRAM_BYTES));
        sender.seed_rate(4_500, 60, t0);

        // Drive traffic, record sent transport_seqs for realistic TWCC ACKs so `acked_receive_kbps`
        // anchors a real proven ceiling (`Cruise -> ProbeUp -> Cruise`).
        let mut now = t0;
        let mut seq_fb = 1u32;
        let mut frame_id = 1u32;
        let push_active_frames = |s: &mut RtcSenderEngine,
                                  fid: &mut u32,
                                  start: Instant,
                                  dur_ms: u64,
                                  kbps: u32|
         -> (Instant, Vec<vela_protocol::TwccArrivalSample>) {
            let mut t = start;
            let end = start + Duration::from_millis(dur_ms);
            let frame_bytes = ((f64::from(kbps) * 1000.0 / 8.0) / 60.0).round() as usize;
            let mut twcc = Vec::new();
            while t < end {
                let hdr = VideoFrameHeader {
                    gop_id: 1,
                    frame_id: *fid,
                    pts_us: t.saturating_duration_since(t0).as_micros() as u64,
                    width: 1600,
                    height: 738,
                    codec: VideoCodec::Hevc,
                    flags: if *fid == 1 { VIDEO_FLAG_KEYFRAME } else { 0 },
                };
                *fid += 1;
                let _ = s.enqueue_video_frame(&hdr, &vec![0x5Au8; frame_bytes], t);
                let frame_end = (t + Duration::from_millis(16)).min(end);
                let mut drain_t = t;
                while drain_t <= frame_end {
                    while let Some(wire) = s.poll_next_datagram(drain_t).unwrap() {
                        if let Ok((sh, _)) = VideoShardHeader::decode_datagram(&wire) {
                            let ts_us = drain_t.saturating_duration_since(t0).as_micros() as u32;
                            twcc.push(vela_protocol::TwccArrivalSample {
                                transport_seq: sh.transport_seq,
                                send_ts_us: sh.send_ts_us,
                                recv_ts_us: ts_us.wrapping_add(14_000),
                            });
                        }
                    }
                    if drain_t == frame_end {
                        break;
                    }
                    drain_t = (drain_t + Duration::from_millis(2)).min(frame_end);
                }
                t = frame_end;
            }
            if twcc.len() > vela_protocol::RTC_MAX_FEEDBACK_TWCC_SAMPLES {
                let keep_from = twcc.len() - vela_protocol::RTC_MAX_FEEDBACK_TWCC_SAMPLES;
                twcc.drain(..keep_from);
            }
            (end, twcc)
        };

        let (next_now, twcc0) = push_active_frames(&mut sender, &mut frame_id, now, 600, 4_500);
        now = next_now;
        // Seed acked_receive_kbps window first, then trigger congestion backoff to anchor ceiling.
        let fb_seed = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq_fb,
            echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: frame_id - 1,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: twcc0,
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        seq_fb += 1;
        let _ = sender.on_feedback(&fb_seed, now, rtt);

        let (next_now, twcc1) = push_active_frames(&mut sender, &mut frame_id, now, 300, 4_500);
        now = next_now;
        let fb_loss = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq_fb,
            echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: frame_id - 1,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.16),
            twcc_samples: twcc1,
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        seq_fb += 1;
        let _ = sender.on_feedback(&fb_loss, now, rtt);
        assert_eq!(sender.gcc().phase(), gcc::BbrPhase::Drain);
        assert!(
            sender.gcc().proven_ceiling_kbps().is_some(),
            "congestion backoff with TWCC ACKs must anchor proven_ceiling_kbps"
        );

        // Drain + Cruise with 0% loss until a bounded micro-probe Impulse starts and completes:
        // `target_bitrate_kbps` MUST stay completely flat (zero encoder-stealing `probe_shield`
        // cliff!) while `base_pacer_rate_bps()` stays strictly isolated from `pacer_rate_bps()`.
        let mut saw_probe_impulse = false;
        let mut saw_probe_return_idle = false;
        let mut baseline_cruise_target: Option<u32> = None;
        for _ in 0..80 {
            let enc_kbps = sender.current_abr_action().target_bitrate_kbps.min(3_000);
            let (next_now, twcc) =
                push_active_frames(&mut sender, &mut frame_id, now, 250, enc_kbps);
            now = next_now;
            let fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: seq_fb,
                echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: frame_id - 1,
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: twcc,
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            seq_fb += 1;
            let action = sender.on_feedback(&fb, now, rtt);
            let stage = sender.micro_probe_stage();
            let tel = sender.telemetry();
            if sender.gcc().phase() == gcc::BbrPhase::Cruise
                && stage == probe::ProbeStage::Idle
                && tel.observed_loss_rate <= 0.002
            {
                let base_t = *baseline_cruise_target.get_or_insert(action.target_bitrate_kbps);
                if saw_probe_impulse {
                    saw_probe_return_idle = true;
                }
                assert_eq!(
                    action.target_bitrate_kbps, base_t,
                    "zero-loss Cruise target must remain flat across micro-probes"
                );
            }
            if stage == probe::ProbeStage::Impulse {
                saw_probe_impulse = true;
                if let Some(base_t) = baseline_cruise_target {
                    assert_eq!(
                        action.target_bitrate_kbps, base_t,
                        "micro-probe Impulse must NEVER cut video target_bitrate_kbps"
                    );
                }
                assert!(
                    sender.pacer_rate_bps() > sender.base_pacer_rate_bps(),
                    "Impulse must elevate pacer_rate_bps ({}) while isolating base_pacer_rate_bps ({})",
                    sender.pacer_rate_bps(),
                    sender.base_pacer_rate_bps()
                );
            }
        }
        assert!(
            saw_probe_impulse,
            "expected MicroProbeController Impulse while cruising"
        );
        assert!(
            saw_probe_return_idle,
            "expected MicroProbeController to resolve cleanly back to Idle"
        );
    }

    #[test]
    fn v2_idle_reset_skips_idle_spanning_delivery_sample() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(30);
        let mut sender = RtcSenderEngine::new(
            10_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(RTC_MAX_DATAGRAM_BYTES));

        let mk_fb = |seq: u32, rx_bytes: u32, rx_us: u32| VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq,
            echo_send_ts_us: rx_us,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: seq,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: Some(RtcFeedbackRxCountersV2 {
                rx_total_wire_bytes: rx_bytes,
                rx_now_us: rx_us,
                rx_settled_received: seq * 10,
                rx_settled_lost: 0,
            }),
        };

        // 1. Seed initial active v2 baseline at 10 Mbps (125 KB in 100ms).
        let _ = sender.on_feedback(&mk_fb(1, 100_000, 100_000), t0, rtt);
        let _ = sender.on_feedback(
            &mk_fb(2, 225_000, 200_000),
            t0 + Duration::from_millis(100),
            rtt,
        );
        assert!(sender.recent_acked_kbps.is_some_and(|k| k >= 9_500));

        // 2. Idle gap of 1.5s (> 400ms reset threshold), then first resumed packet arrives (20 KB
        //    spanning 1.5s = 106 kbps if erroneously pushed!). `idle_reset` MUST skip pushing it.
        let t_resume = t0 + Duration::from_millis(1_600);
        let _ = sender.on_feedback(&mk_fb(3, 245_000, 1_700_000), t_resume, rtt);
        assert!(
            sender.v2_delivery_samples.is_empty(),
            "idle_reset must skip pushing the idle-spanning sample into v2_delivery_samples"
        );

        // 3. Next active 100ms tick delivers 125 KB -> immediately reports true ~10 Mbps!
        let _ = sender.on_feedback(
            &mk_fb(4, 370_000, 1_800_000),
            t_resume + Duration::from_millis(100),
            rtt,
        );
        assert!(
            sender.recent_acked_kbps.is_some_and(|k| k >= 9_500),
            "post-idle active tick must recover true ~10 Mbps cleanly, got {:?}",
            sender.recent_acked_kbps
        );
    }

    #[test]
    fn pacer_backlog_alone_never_inflates_enc_gain_ewma() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(32);
        let mut sender = RtcSenderEngine::new(
            10_000,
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
        sender.set_audio_bitrate_kbps(128);
        let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(RTC_MAX_DATAGRAM_BYTES));
        sender.seed_rate(10_000, 60, t0);

        let mut now = t0;
        let mut frame_id = 0u32;
        let mut fb_seq = 1u32;

        // 1) Enqueue a normal startup IDR, then wait >500ms while emitting 60fps P-frames at
        //    EXACTLY 1.0x commanded bitrate WITHOUT draining the pacer fast enough so pacer
        //    backlog climbs well above 45ms (>= old 36ms backlog_thresh_ms) across >=6 feedback
        //    intervals. Pure integral servo must NEVER inflate `enc_gain_ewma` above 1.0!
        let mut max_pacer_delay_ms = 0u32;
        for step in 0..120u64 {
            let act = sender.current_abr_action();
            let frame_bytes =
                ((f64::from(act.target_bitrate_kbps) * 125.0) / 60.0).round() as usize;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 3840,
                height: 2160,
                codec: VideoCodec::Hevc,
                flags: if frame_id == 0 {
                    VIDEO_FLAG_KEYFRAME
                } else {
                    0
                },
            };
            frame_id += 1;
            let _ = sender.enqueue_video_frame(&hdr, &vec![0x42u8; frame_bytes], now);

            // Intentionally under-drain pacer (at most ~60% of frame shards) so pacer queue delay
            // stays elevated (~60-120ms) despite zero encoder bitrate overshoot.
            for _ in 0..8 {
                if sender.poll_next_datagram(now).unwrap().is_none() {
                    break;
                }
            }
            max_pacer_delay_ms = max_pacer_delay_ms.max(sender.pacer.queued_normal_delay_ms());

            now += Duration::from_micros(16_667);

            // Trigger feedback every 250ms (15 frames) starting after 500ms (past recent_idr guard).
            if step >= 30 && step % 15 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: fb_seq,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                fb_seq += 1;
                let _ = sender.on_feedback(&fb, now, rtt);
                assert!(
                    (sender.telemetry().enc_gain_ewma - 1.0).abs() < 1e-6,
                    "pacer backlog alone (delay={}ms, step={step}) must never inflate enc_gain_ewma: got {:.4}",
                    sender.pacer.queued_normal_delay_ms(),
                    sender.telemetry().enc_gain_ewma
                );
            }
        }
        assert!(
            max_pacer_delay_ms >= 50,
            "test setup must actually build pacer backlog >= 50ms, got {max_pacer_delay_ms}ms"
        );

        // 1b) Even with transient capture-ingress frame skips (every 4th frame skipped) while
        //     per-frame encoder output remains strictly 1.0x commanded bitrate, `enc_gain_ewma`
        //     must remain strictly 1.0 (no false inflation from skips or pacer backlog).
        for step in 0..60u64 {
            let act = sender.current_abr_action();
            let frame_bytes =
                ((f64::from(act.target_bitrate_kbps) * 125.0) / 60.0).round() as usize;
            if step % 4 != 3 {
                let hdr = VideoFrameHeader {
                    gop_id: 1,
                    frame_id,
                    pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                    width: 3840,
                    height: 2160,
                    codec: VideoCodec::Hevc,
                    flags: 0,
                };
                frame_id += 1;
                let _ = sender.enqueue_video_frame(&hdr, &vec![0x42u8; frame_bytes], now);
            }
            for _ in 0..8 {
                if sender.poll_next_datagram(now).unwrap().is_none() {
                    break;
                }
            }
            now += Duration::from_micros(16_667);
            if step >= 30 && step % 15 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: fb_seq,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                fb_seq += 1;
                let _ = sender.on_feedback(&fb, now, rtt);
                assert!(
                    (sender.telemetry().enc_gain_ewma - 1.0).abs() < 1e-6,
                    "1.0x encoder with transient capture skips must keep enc_gain_ewma == 1.0, got {:.4}",
                    sender.telemetry().enc_gain_ewma
                );
            }
        }

        // 2) Contrast: genuine 1.5x encoder P-frame overshoot (even with zero pacer backlog) MUST
        //    still converge `enc_gain_ewma` upward via the pure 500ms integral servo.
        while sender
            .poll_next_datagram(now + Duration::from_secs(1))
            .unwrap()
            .is_some()
        {}
        now += Duration::from_secs(1);
        for step in 0..90u64 {
            let act = sender.current_abr_action();
            let overshoot_bytes =
                ((f64::from(act.target_bitrate_kbps) * 1.50 * 125.0) / 60.0).round() as usize;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 3840,
                height: 2160,
                codec: VideoCodec::Hevc,
                flags: 0,
            };
            frame_id += 1;
            let _ = sender.enqueue_video_frame(&hdr, &vec![0x42u8; overshoot_bytes], now);
            let frame_end = now + Duration::from_micros(16_667);
            let mut drain_t = now;
            while drain_t <= frame_end {
                while sender.poll_next_datagram(drain_t).unwrap().is_some() {}
                drain_t = (drain_t + Duration::from_millis(2)).min(frame_end);
                if drain_t == frame_end {
                    while sender.poll_next_datagram(drain_t).unwrap().is_some() {}
                    break;
                }
            }
            now = frame_end;
            if step >= 30 && step % 15 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: fb_seq,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                fb_seq += 1;
                let _ = sender.on_feedback(&fb, now, rtt);
            }
        }
        let gain_after_overshoot = sender.telemetry().enc_gain_ewma;
        assert!(
            gain_after_overshoot >= 1.20,
            "pure integral servo must still track genuine 1.5x encoder overshoot, got {gain_after_overshoot:.3}"
        );

        // 3) Static / app-limited P-frames (`gain_hi < 0.65`) must freeze calibrated `enc_gain_ewma`.
        for step in 0..60u64 {
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 3840,
                height: 2160,
                codec: VideoCodec::Hevc,
                flags: 0,
            };
            frame_id += 1;
            let _ = sender.enqueue_video_frame(&hdr, &vec![0x11u8; 400], now);
            now += Duration::from_micros(16_667);
            while sender.poll_next_datagram(now).unwrap().is_some() {}
            if step >= 30 && step % 15 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: fb_seq,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                fb_seq += 1;
                let _ = sender.on_feedback(&fb, now, rtt);
            }
        }
        assert!(
            (sender.telemetry().enc_gain_ewma - gain_after_overshoot).abs() < 1e-6,
            "app-limited static stream (gain_hi < 0.65) must freeze enc_gain_ewma: before={gain_after_overshoot:.3} after={:.3}",
            sender.telemetry().enc_gain_ewma
        );
    }

    fn v2_caps_header() -> RtcCapabilitiesHeader {
        RtcCapabilitiesHeader {
            version: vela_protocol::RTC_PROTOCOL_VERSION_V2,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: vela_protocol::RTC_FEC_XOR
                | vela_protocol::RTC_FEC_RS_GF256
                | vela_protocol::RTC_FEC_CAP_RX_COUNTERS
                | vela_protocol::RTC_FEC_CAP_PROBE_PAD,
            adaptive_enabled: true,
            feature_flags: vela_protocol::RTC_CAPS_FLAG_RX_COUNTERS
                | vela_protocol::RTC_CAPS_FLAG_PROBE_PAD,
        }
    }

    #[test]
    fn semi_static_desktop_intermittent_pauses_freeze_enc_gain_ewma() {
        // Regression for PR-1 advisory: intermittent semi-static desktop bursts (150ms normal
        // scroll + 200ms idle pause -> wall_clock < 0.65 * cmd) MUST stay frozen instead of
        // letting `estimate_unskipped_p_media_kbps` drop the 200ms idle pause as a capture skip.
        let t0 = Instant::now();
        let mut sender =
            RtcSenderEngine::new(6_000, 6_000, 60, RtcRoutingPolicy::ForceRtcIfNegotiated, t0);
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(32);
        let _ = sender.evaluate_mode(t0, rtt, 0.0, Some(1150));

        let mut now = t0;
        let mut frame_id = 0u32;
        let mut fb_seq = 1u32;

        // 1) Calibrate enc_gain_ewma >= 1.20 via genuine sustained 1.5x encoder overshoot.
        for step in 0..96u64 {
            let cmd_kbps = sender.current_abr_action().target_bitrate_kbps;
            let p_bytes = ((f64::from(cmd_kbps) * 1.50 * 1000.0) / (8.0 * 60.0)).round() as usize;
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: if frame_id == 0 {
                    VIDEO_FLAG_KEYFRAME
                } else {
                    0
                },
            };
            frame_id += 1;
            let _ = sender.enqueue_video_frame(&hdr, &vec![0x33u8; p_bytes], now);
            now += Duration::from_micros(16_667);
            while sender.poll_next_datagram(now).unwrap().is_some() {}
            if step >= 30 && step % 15 == 0 {
                let fb = VideoFeedbackDatagram {
                    flags: 0,
                    feedback_seq: fb_seq,
                    echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                    hold_time_us: 0,
                    highest_decoded_gop_id: 1,
                    highest_decoded_frame_id: frame_id.saturating_sub(1),
                    pli_gop_id: 0,
                    loss_rate_q16: 0,
                    twcc_samples: Vec::new(),
                    nack_entries: Vec::new(),
                    rx_counters_v2: None,
                };
                fb_seq += 1;
                let _ = sender.on_feedback(&fb, now, rtt);
            }
        }
        let calibrated_gain = sender.telemetry().enc_gain_ewma;
        assert!(
            calibrated_gain >= 1.20,
            "setup failed: expected calibrated enc_gain_ewma >= 1.20, got {calibrated_gain:.3}"
        );

        // 2) Transition cleanly into intermittent semi-static desktop (initial 500ms pause so
        //    Step 1's 1.5x full-motion frames age out of the 500ms window, then 10 cycles of
        //    150ms active scroll at 1.0x cmd + 200ms idle pause -> 300ms/500ms = 0.60*cmd < 0.65*cmd).
        now += Duration::from_millis(500);
        for _cycle in 0..10 {
            for _ in 0..9 {
                let cmd_kbps = sender.current_abr_action().target_bitrate_kbps;
                let p_bytes =
                    ((f64::from(cmd_kbps) * 1.00 * 1000.0) / (8.0 * 60.0)).round() as usize;
                let hdr = VideoFrameHeader {
                    gop_id: 1,
                    frame_id,
                    pts_us: now.saturating_duration_since(t0).as_micros() as u64,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: 0,
                };
                frame_id += 1;
                let _ = sender.enqueue_video_frame(&hdr, &vec![0x44u8; p_bytes], now);
                now += Duration::from_micros(16_667);
                while sender.poll_next_datagram(now).unwrap().is_some() {}
            }
            let fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: fb_seq,
                echo_send_ts_us: now.saturating_duration_since(t0).as_micros() as u32,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: frame_id.saturating_sub(1),
                pli_gop_id: 0,
                loss_rate_q16: 0,
                twcc_samples: Vec::new(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            fb_seq += 1;
            let _ = sender.on_feedback(&fb, now, rtt);
            now += Duration::from_millis(200);
        }
        assert!(
            (sender.telemetry().enc_gain_ewma - calibrated_gain).abs() < 1e-6,
            "semi-static intermittent 150ms scroll + 200ms idle pauses must freeze enc_gain_ewma: before={calibrated_gain:.4} after={:.4}",
            sender.telemetry().enc_gain_ewma
        );
    }

    #[test]
    fn v2_settled_counters_u32_wraparound_and_receiver_clock_delivery_rate() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            10_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(30);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );

        // Anchor counters right below u32::MAX so the next tick wraps ALL four u32 fields.
        let mut rx_bytes = u32::MAX.wrapping_sub(50_000);
        let mut rx_us = u32::MAX.wrapping_sub(20_000);
        let mut settled_rcvd = u32::MAX.wrapping_sub(40);
        let mut settled_lost = u32::MAX.wrapping_sub(2);

        let base_fb = VideoFeedbackDatagram {
            flags: vela_protocol::RTC_FEEDBACK_FLAG_RX_COUNTERS_V2,
            feedback_seq: 1,
            echo_send_ts_us: 100_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: Some(vela_protocol::RtcFeedbackRxCountersV2 {
                rx_total_wire_bytes: rx_bytes,
                rx_now_us: rx_us,
                rx_settled_received: settled_rcvd,
                rx_settled_lost: settled_lost,
            }),
        };
        let _ = sender.on_feedback(&base_fb, t0 + Duration::from_millis(50), rtt);

        // Feed 4 ticks across u32 wraparound: 125_000 bytes / 100_000 us = exact 10_000 kbps,
        // 98 received + 2 lost per tick = exact 2.0% settled loss.
        for idx in 1..=4u32 {
            rx_bytes = rx_bytes.wrapping_add(125_000);
            rx_us = rx_us.wrapping_add(100_000);
            settled_rcvd = settled_rcvd.wrapping_add(98);
            settled_lost = settled_lost.wrapping_add(2);
            let fb = VideoFeedbackDatagram {
                feedback_seq: 1 + idx,
                rx_counters_v2: Some(vela_protocol::RtcFeedbackRxCountersV2 {
                    rx_total_wire_bytes: rx_bytes,
                    rx_now_us: rx_us,
                    rx_settled_received: settled_rcvd,
                    rx_settled_lost: settled_lost,
                }),
                ..base_fb.clone()
            };
            let _ = sender.on_feedback(
                &fb,
                t0 + Duration::from_millis(50 + u64::from(idx) * 100),
                rtt,
            );
        }
        let tele = sender.telemetry();
        let acked = tele
            .acked_receive_kbps
            .expect("v2 counters must compute receiver-clock delivery rate across u32 wrap");
        assert!(
            (i64::from(acked) - 10_000).abs() <= 50,
            "expected ~10000 kbps across u32 wraparound, got {acked} kbps"
        );
        assert!(
            (tele.recent_feedback_loss_rate - 0.02).abs() < 0.002,
            "expected ~2.0% settled loss across u32 wraparound, got {:.4}",
            tele.recent_feedback_loss_rate
        );
    }

    #[test]
    fn probe_pad_0x1d_counts_wire_bytes_twcc_and_settled_loss_without_touching_decoder_nack_or_pli()
    {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            10_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(25);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );

        let mut rx = RtcReceiverEngine::new(t0);
        rx.set_peer_capabilities_header(v2_caps_header());

        // Emit 10 probe pads via post-QUIC-admission API, dropping seq 5 in transit.
        let pad_len = (1000 - RtcProbePadDatagram::HEADER_LEN) as u16;
        let mut delivered_bytes = 0u32;
        for idx in 0..10u32 {
            let now = t0 + Duration::from_millis(u64::from(idx) * 10);
            let prepared = sender
                .prepare_probe_pad_datagram(7, 0, pad_len, now)
                .unwrap()
                .expect("v2 negotiated sender must stage 0x1D probe pad");
            assert_eq!(prepared.wire.len(), 1000);
            assert_eq!(
                prepared.wire[0],
                vela_protocol::DatagramKind::RtcProbePad as u8
            );
            assert_eq!(prepared.probe_id, 7);
            let seq = prepared.transport_seq;
            let wire = prepared.wire.clone();
            sender.commit_admitted_datagram(prepared, now);

            // Verify sender recorded probe_id & rate_epoch in SentPacketRing.
            let meta = sender
                .lookup_sent_packet_meta(seq, now)
                .expect("admitted probe pad must be recorded in SentPacketRing");
            assert_eq!(meta.probe_id, 7);
            assert!(meta.rate_epoch >= 1);

            if idx != 4 {
                rx.on_probe_pad_bytes(wire.clone(), now + Duration::from_millis(12))
                    .unwrap();
                delivered_bytes = delivered_bytes.wrapping_add(wire.len() as u32);
            }
        }
        assert_eq!(rx.probe_pads_received(), 9);

        // Advance well past reorder grace so dropped probe pad seq 5 settles as lost.
        let fb_time = t0 + Duration::from_millis(350);
        let prep_fb = rx
            .prepare_feedback_datagram(fb_time, rtt)
            .unwrap()
            .expect("receiver must emit v2 feedback after probe pads");
        rx.commit_feedback(prep_fb.token);
        let fb = VideoFeedbackDatagram::decode(&prep_fb.bytes).unwrap();
        assert!(
            fb.flags & vela_protocol::RTC_FEEDBACK_FLAG_RX_COUNTERS_V2 != 0,
            "v2 negotiated receiver must set RX_COUNTERS_V2 flag"
        );
        assert!(
            fb.flags & vela_protocol::RTC_FEEDBACK_FLAG_PLI == 0,
            "dropped 0x1D probe pad must NEVER trigger PLI"
        );
        assert!(
            fb.nack_entries.is_empty(),
            "dropped 0x1D probe pad must NEVER generate NACK entries"
        );
        assert_eq!(
            fb.highest_decoded_frame_id, 0,
            "0x1D probe pad must NEVER feed video reassembler/decoder"
        );
        assert_eq!(
            fb.twcc_samples.len(),
            9,
            "receiver must record TWCC timing for all 9 received probe pads"
        );
        let c = fb
            .rx_counters_v2
            .expect("v2 feedback must include rx_counters_v2 trailer");
        assert_eq!(c.rx_total_wire_bytes, delivered_bytes);
        assert_eq!(c.rx_settled_received, 9);
        assert_eq!(c.rx_settled_lost, 1);
    }

    #[test]
    fn v2_truth_sensor_100mbps_48_twcc_truncation_immunity_under_1pct_error() {
        // 100 Mbps wire traffic = ~12_500 bytes/ms (~12 packets/ms = ~300 packets per 25ms fb,
        // > 6x the 48-sample TWCC wire cap) with exact 2.0% forward loss (1 in 50 dropped).
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            50_000,
            100_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(20);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        let mut rx = RtcReceiverEngine::new(t0);
        rx.set_peer_capabilities_header(v2_caps_header());

        // 1000-byte packets every 80 us = exact 100_000 kbps wire rate.
        const PKT_BYTES: usize = 1000;
        let pad_len = (PKT_BYTES - RtcProbePadDatagram::HEADER_LEN) as u16;
        const PKT_INTERVAL_US: u64 = 80;
        const TOTAL_PKTS: u64 = 10_000; // 800 ms simulated stream
        let mut next_fb_us = 25_000u64;
        let mut last_delivery_kbps = 0u32;
        let mut last_loss = 0.0f64;

        for idx in 1..=TOTAL_PKTS {
            let t_send = t0 + Duration::from_micros(idx * PKT_INTERVAL_US);
            let pad = sender
                .prepare_probe_pad_datagram(1, 0, pad_len, t_send)
                .unwrap()
                .unwrap();
            let wire = pad.wire.clone();
            sender.commit_admitted_datagram(pad, t_send);
            // Exact 2.0% loss (drop every 50th packet).
            if idx % 50 != 0 {
                rx.on_probe_pad_bytes(wire, t_send + Duration::from_millis(10))
                    .unwrap();
            }
            let cur_us = idx * PKT_INTERVAL_US;
            if cur_us >= next_fb_us {
                next_fb_us += 25_000;
                let fb_at = t_send + Duration::from_millis(10);
                if let Some(prep_fb) = rx.prepare_feedback_datagram(fb_at, rtt).unwrap() {
                    rx.commit_feedback(prep_fb.token);
                    let fb = VideoFeedbackDatagram::decode(&prep_fb.bytes).unwrap();
                    assert!(
                        fb.twcc_samples.len() <= vela_protocol::RTC_MAX_FEEDBACK_TWCC_SAMPLES,
                        "wire TWCC stays capped at 48 samples"
                    );
                    let _ = sender.on_feedback(&fb, fb_at + Duration::from_millis(10), rtt);
                    let tele = sender.telemetry();
                    if let Some(kbps) = tele.acked_receive_kbps {
                        last_delivery_kbps = kbps;
                    }
                    last_loss = tele.recent_feedback_loss_rate;
                }
            }
        }
        // True delivered rate is 98_000 kbps (100_000 * 0.98). Require < 1% error!
        let rate_err = ((f64::from(last_delivery_kbps) - 98_000.0) / 98_000.0).abs();
        assert!(
            rate_err < 0.01,
            "100 Mbps v2 receiver-clock delivery rate must have <1% error despite 48-TWCC truncation: got {last_delivery_kbps} kbps (err={:.3}%)",
            rate_err * 100.0
        );
        assert!(
            (last_loss - 0.02).abs() < 0.005,
            "100 Mbps v2 settled loss must stay within 0.5% of 2.0%: got {:.4}",
            last_loss
        );
    }

    #[test]
    fn v2_truth_sensor_10pct_reverse_feedback_loss_immunity_under_1pct_error() {
        // 20 Mbps stream with exact 2.0% forward loss AND 10% dropped reverse 0x18 feedback.
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            20_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(30);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        let mut rx = RtcReceiverEngine::new(t0);
        rx.set_peer_capabilities_header(v2_caps_header());

        // 1000-byte packets every 400 us = exact 20_000 kbps wire rate.
        const PKT_BYTES: usize = 1000;
        let pad_len = (PKT_BYTES - RtcProbePadDatagram::HEADER_LEN) as u16;
        const PKT_INTERVAL_US: u64 = 400;
        const TOTAL_PKTS: u64 = 2_500; // 1.0 s simulated stream
        let mut next_fb_us = 25_000u64;
        let mut dropped_fb_count = 0u32;
        let mut last_delivery_kbps = 0u32;
        let mut last_loss = 0.0f64;

        for idx in 1..=TOTAL_PKTS {
            let t_send = t0 + Duration::from_micros(idx * PKT_INTERVAL_US);
            let pad = sender
                .prepare_probe_pad_datagram(2, 0, pad_len, t_send)
                .unwrap()
                .unwrap();
            let wire = pad.wire.clone();
            sender.commit_admitted_datagram(pad, t_send);
            if idx % 50 != 0 {
                rx.on_probe_pad_bytes(wire, t_send + Duration::from_millis(15))
                    .unwrap();
            }
            let cur_us = idx * PKT_INTERVAL_US;
            if cur_us >= next_fb_us {
                next_fb_us += 25_000;
                let fb_at = t_send + Duration::from_millis(15);
                if let Some(prep_fb) = rx.prepare_feedback_datagram(fb_at, rtt).unwrap() {
                    rx.commit_feedback(prep_fb.token);
                    let fb = VideoFeedbackDatagram::decode(&prep_fb.bytes).unwrap();
                    // Drop 10% of reverse 0x18 feedbacks!
                    if fb.feedback_seq.is_multiple_of(10) {
                        dropped_fb_count += 1;
                        continue;
                    }
                    let _ = sender.on_feedback(&fb, fb_at + Duration::from_millis(15), rtt);
                    let tele = sender.telemetry();
                    if let Some(kbps) = tele.acked_receive_kbps {
                        last_delivery_kbps = kbps;
                    }
                    last_loss = tele.recent_feedback_loss_rate;
                }
            }
        }
        assert!(
            dropped_fb_count >= 3,
            "test must actually drop >=10% reverse feedbacks"
        );
        // True delivered rate is 19_600 kbps (20_000 * 0.98). Require < 1% error!
        let rate_err = ((f64::from(last_delivery_kbps) - 19_600.0) / 19_600.0).abs();
        assert!(
            rate_err < 0.01,
            "10% reverse feedback loss must leave v2 delivery rate within <1% of 19600 kbps: got {last_delivery_kbps} kbps (err={:.3}%)",
            rate_err * 100.0
        );
        assert!(
            (last_loss - 0.02).abs() < 0.005,
            "10% reverse feedback loss must leave v2 settled loss within 0.5% of 2.0%: got {:.4}",
            last_loss
        );
    }

    #[test]
    fn post_quic_admission_backpressure_requeues_without_burning_seq_or_fabricating_loss() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            20_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(20);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );
        let mut rx = RtcReceiverEngine::new(t0);
        rx.set_peer_capabilities_header(v2_caps_header());

        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 0,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let needs_idr = sender
            .enqueue_video_frame(&hdr, &vec![0xABu8; 8_000], t0)
            .unwrap();
        assert!(!needs_idr);

        // Prepare a batch of 8 datagrams; admit only first 2, backpressure the rest.
        let batch = sender
            .prepare_tx_batch(8, t0 + Duration::from_millis(20))
            .unwrap();
        assert!(
            batch.len() >= 4,
            "expected at least 4 paced datagrams in batch"
        );
        let admitted_count = 2usize;

        let mut received_seqs = Vec::new();
        let mut iter = batch.into_iter();
        for _ in 0..admitted_count {
            let item = iter.next().unwrap();
            let wire = item.wire.clone();
            sender.commit_admitted_datagram(item, t0 + Duration::from_millis(20));
            let (sh, _) = VideoShardHeader::decode_datagram(&wire).unwrap();
            received_seqs.push(sh.transport_seq);
            let _ = rx
                .on_shard_datagram(&wire, t0 + Duration::from_millis(30))
                .unwrap();
        }
        let unsent: Vec<_> = iter.collect();
        sender.requeue_backpressured_datagrams(unsent, t0 + Duration::from_millis(20));

        let tele = sender.telemetry();
        assert_eq!(tele.admitted_datagrams, admitted_count as u64);
        assert_eq!(tele.backpressured_sends, 1);
        assert!(
            sender
                .lookup_sent_packet_meta(3, t0 + Duration::from_millis(21))
                .is_none(),
            "backpressured datagrams must NOT be recorded in SentPacketRing before QUIC admission"
        );

        // Next drain must re-emit contiguous sequence numbers starting immediately at 3 (zero gaps!).
        let mut t = t0 + Duration::from_millis(25);
        for _ in 0..20 {
            let next = sender.prepare_tx_batch(16, t).unwrap();
            for item in next {
                let wire = item.wire.clone();
                sender.commit_admitted_datagram(item, t);
                let (sh, _) = VideoShardHeader::decode_datagram(&wire).unwrap();
                received_seqs.push(sh.transport_seq);
                let _ = rx
                    .on_shard_datagram(&wire, t + Duration::from_millis(10))
                    .unwrap();
            }
            t += Duration::from_millis(5);
        }
        assert!(received_seqs.len() >= 8);
        for (i, &seq) in received_seqs.iter().enumerate() {
            assert_eq!(
                seq,
                (i + 1) as u32,
                "requeued backpressure must never burn transport_seq or create seq holes"
            );
        }
        let prep_fb = rx
            .prepare_feedback_datagram(t + Duration::from_millis(200), rtt)
            .unwrap()
            .unwrap();
        rx.commit_feedback(prep_fb.token);
        let fb = VideoFeedbackDatagram::decode(&prep_fb.bytes).unwrap();
        let c = fb.rx_counters_v2.unwrap();
        assert_eq!(
            c.rx_settled_lost, 0,
            "backpressure must fabricate zero packet loss"
        );
        assert_eq!(c.rx_settled_received as usize, received_seqs.len());
    }

    #[test]
    fn delivery_rate_sample_app_limited_lifts_lower_bound_never_lowers_and_stale_never_refeeds() {
        let t0 = Instant::now();
        let mut gcc = gcc::GccController::new(15_000, 50_000, 60);
        let rtt = Duration::from_millis(30);
        let fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 100_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 1,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };

        // 1) Establish a proven ~12 Mbps ceiling via saturated congestion sample (send=14.5M,
        //    acked=12M -> delivery deficit + 10% loss).
        let loss_fb = VideoFeedbackDatagram {
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.10),
            ..fb.clone()
        };
        let _ = gcc.on_feedback_with_delivery_sample(
            &loss_fb,
            t0 + Duration::from_millis(50),
            rtt,
            Some(14_500),
            gcc::DeliveryRateSample::MeasuredSaturated(12_000),
            Some(t0 + Duration::from_millis(20)),
            Some(0.10),
        );
        let ceiling_before = gcc
            .proven_ceiling_kbps()
            .expect("saturated loss must establish proven ceiling");
        let target_before = gcc.current_action().target_bitrate_kbps;

        // 2) Low AppLimited sample (1_500 kbps static desktop) must NEVER lower proven ceiling or target.
        for i in 1..=6u64 {
            let clean = VideoFeedbackDatagram {
                feedback_seq: 1 + i as u32,
                ..fb.clone()
            };
            let now = t0 + Duration::from_millis(50 + i * 100);
            let _ = gcc.on_feedback_with_delivery_sample(
                &clean,
                now,
                rtt,
                Some(1_500),
                gcc::DeliveryRateSample::AppLimited(1_500),
                Some(now - rtt),
                Some(0.0),
            );
        }
        assert!(
            gcc.proven_ceiling_kbps().unwrap() >= ceiling_before,
            "low AppLimited sample must NEVER lower proven ceiling: before={ceiling_before} after={:?}",
            gcc.proven_ceiling_kbps()
        );
        assert!(
            gcc.current_action().target_bitrate_kbps >= target_before,
            "low AppLimited sample must NEVER lower target: before={target_before} after={}",
            gcc.current_action().target_bitrate_kbps
        );

        // 3) High AppLimited sample (18_000 kbps) DOES raise lower bound / ceiling.
        let clean_hi = VideoFeedbackDatagram {
            feedback_seq: 20,
            ..fb.clone()
        };
        let _ = gcc.on_feedback_with_delivery_sample(
            &clean_hi,
            t0 + Duration::from_millis(900),
            rtt,
            Some(18_000),
            gcc::DeliveryRateSample::AppLimited(18_000),
            Some(t0 + Duration::from_millis(870)),
            Some(0.0),
        );
        assert!(
            gcc.proven_ceiling_kbps().unwrap() >= 17_500,
            "high AppLimited sample must raise capacity lower bound: got {:?}",
            gcc.proven_ceiling_kbps()
        );

        // 4) Stale sample after long pause must NEVER re-feed any 45s cached value into GCC.
        let target_before_stale = gcc.current_action().target_bitrate_kbps;
        let stale_fb = VideoFeedbackDatagram {
            feedback_seq: 21,
            ..fb
        };
        let _ = gcc.on_feedback_with_delivery_sample(
            &stale_fb,
            t0 + Duration::from_secs(30),
            rtt,
            None,
            gcc::DeliveryRateSample::Stale,
            None,
            Some(0.0),
        );
        assert!(
            gcc.current_action().target_bitrate_kbps >= target_before_stale,
            "Stale delivery sample must never drag down target"
        );
    }

    #[test]
    fn dp3_single_wire_budget_no_stacked_gain_committed_gop_rtx_fence_and_rolling_fec_budget() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            10_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(32);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );

        // 1) Zero stacked gain on WAN: GCC pacing_gain == 1.00 and pacer_wire <= wire_budget - audio.
        assert!((sender.gcc().pacing_gain() - 1.0).abs() < 1e-6);
        let tele = sender.telemetry();
        let audio = sender.audio_bitrate_kbps();
        let pacer_kbps = (sender.pacer_rate_bps() / 1000) as u32;
        assert!(
            pacer_kbps <= tele.wire_budget_kbps.saturating_sub(audio) + 5,
            "WAN pacer rate ({pacer_kbps} kbps) must obey single wire-budget authority (wire={} - audio={})",
            tele.wire_budget_kbps,
            audio
        );

        // 2) Strict byte-conservation partition with audio + RTX (<=20%) + probe (<=25%) + FEC.
        let gcc_act = AbrAction {
            target_bitrate_kbps: 10_000,
            target_fps: 60,
        };
        let video_act = sender
            .rate_ctrl
            .partition_rtc_media_budget_with_probe(gcc_act, 0.15, 0.02, 1_000, 1_500, 1.0);
        // wire_budget = 10_000; audio (128) + rtx (1_000) + probe (1_500) + video * (1 + fec + hdr) <= 10_000.
        let total_wire = f64::from(sender.audio_bitrate_kbps())
            + 1_000.0
            + 1_500.0
            + f64::from(video_act.target_bitrate_kbps) * (1.0 + 0.15 + 0.045);
        assert!(
            total_wire <= 10_050.0,
            "strict byte conservation violated: sum={total_wire:.1} > wire=10000 (video={}k)",
            video_act.target_bitrate_kbps
        );

        // 3) Committed-GOP RTX fence: old GOP 1 NACK/RTX entries are purged once GOP 2 IDR commits.
        let g1_idr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 0,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let _ = sender
            .enqueue_video_frame(&g1_idr, &vec![0x11u8; 4_000], t0)
            .unwrap();
        let mut drain_t = t0;
        while sender.poll_next_datagram(drain_t).unwrap().is_some() {
            drain_t += Duration::from_millis(1);
        }
        // NACK shard 0 of GOP 1 so it sits in pacer's retransmit queue.
        let nack_g1 = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: 1,
            echo_send_ts_us: 10_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 0,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: Vec::new(),
            nack_entries: vec![ShardNackEntry {
                gop_id: 1,
                frame_id: 0,
                block_idx: 0,
                base_shard_idx: 0,
                missing_bitmap: 0b1,
            }],
            rx_counters_v2: None,
        };
        let _ = sender.on_feedback(&nack_g1, drain_t + Duration::from_millis(10), rtt);
        // Now commit GOP 2 IDR (GOP 1 IDR is already drained -> fence must purge GOP 1 RTX + NACK ring!).
        let g2_idr = VideoFrameHeader {
            gop_id: 2,
            frame_id: 1,
            pts_us: 33_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let t_g2 = drain_t + Duration::from_millis(20);
        let _ = sender
            .enqueue_video_frame(&g2_idr, &vec![0x22u8; 4_000], t_g2)
            .unwrap();
        let first_dg = sender
            .poll_next_datagram(t_g2)
            .unwrap()
            .expect("GOP 2 shard");
        let (sh, _) = VideoShardHeader::decode_datagram(&first_dg).unwrap();
        assert_eq!(
            sh.gop_id, 2,
            "committed GOP 2 IDR must purge obsolete GOP 1 RTX shards from pacer"
        );

        // 4) Rolling FEC byte-budget cap preserves small-block 1-shard floor (E07 guarantee)
        //    while bounding sustained large-block parity overshoot.
        let mut budget = fec::RollingFecByteBudget::default();
        budget.record_frame(t0, 20_000, 8_000); // 40% > 32% cap
        let tight_cap = budget.effective_ratio_cap(t0, Some(0.32), false);
        let capped_large = fec::cap_total_parity_shards(16, 6, tight_cap, false);
        assert!(
            capped_large < 6,
            "rolling budget must throttle excess large-block parity: tight_cap={tight_cap:?} capped={capped_large}"
        );
        let capped_small = fec::cap_total_parity_shards(2, 1, Some(0.0), false);
        assert_eq!(
            capped_small, 1,
            "small-block E07 protection must preserve minimum 1 parity shard"
        );
    }

    #[test]
    fn v2_cold_start_idr_does_not_leak_twcc_or_window_mismatch_into_false_deficit() {
        let t0 = Instant::now();
        let mut sender = RtcSenderEngine::new(
            20_000,
            50_000,
            60,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            t0,
        );
        sender.set_peer_capabilities_header(v2_caps_header());
        let rtt = Duration::from_millis(60);
        assert_eq!(
            sender.evaluate_mode(t0, rtt, 0.0, Some(1150)),
            VideoTransportMode::VelaRtc
        );

        // Cold-start 120 KB IDR over t=0..50ms (120 packets * 1000 B), followed by steady
        // 10.0 Mbps P-frames (1250 B / ms = 10_000 kbps) over t=50..460ms.
        let mut seq = 1u32;
        for i in 0..120u32 {
            let sent_at = t0 + Duration::from_micros(u64::from(i) * 400);
            sender.record_sent_packet_size(seq, 1000, 1, 0, sent_at);
            seq += 1;
        }
        // First feedback arrives at t=60ms anchoring prev_v2_counters AFTER the 120 KB IDR.
        let mut rx_bytes = 120_000u32;
        let mut rx_us = 60_000u32;
        let mut settled_rcvd = 116u32;
        let mut settled_lost = 4u32; // 3.3% small-sample random loss on a 0.5% link
        let fb0 = VideoFeedbackDatagram {
            flags: vela_protocol::RTC_FEEDBACK_FLAG_RX_COUNTERS_V2,
            feedback_seq: 1,
            echo_send_ts_us: 48_000,
            hold_time_us: 0,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: 0,
            pli_gop_id: 0,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.033),
            twcc_samples: vec![vela_protocol::TwccArrivalSample {
                transport_seq: 120,
                send_ts_us: 48_000,
                recv_ts_us: 78_000,
            }],
            nack_entries: Vec::new(),
            rx_counters_v2: Some(vela_protocol::RtcFeedbackRxCountersV2 {
                rx_total_wire_bytes: rx_bytes,
                rx_now_us: rx_us,
                rx_settled_received: settled_rcvd,
                rx_settled_lost: settled_lost,
            }),
        };
        let _ = sender.on_feedback(&fb0, t0 + Duration::from_millis(60), rtt);

        // Emit steady 10 Mbps P-frames (12.5 pkts * 1000 B every 10ms = 10_000 kbps) for 400ms
        // while keeping small-sample loss at ~3.5%. Feed feedbacks every 20ms with >= 24 TWCC
        // samples whose raw TWCC span is jittered down to ~7.5 Mbps during warmup (< 350ms).
        for step in 1..=20u32 {
            let block_start_ms = 50 + u64::from(step - 1) * 20;
            let mut twcc = Vec::with_capacity(25);
            for k in 0..25u32 {
                let sent_us = (block_start_ms * 1000) + u64::from(k) * 800;
                let sent_at = t0 + Duration::from_micros(sent_us);
                sender.record_sent_packet_size(seq, 1000, 1, 0, sent_at);
                // Stretch TWCC span slightly on warmup step 4 so naive TWCC fallback would read ~7.5 Mbps.
                let recv_us = if step == 4 {
                    sent_us + 30_000 + u64::from(k) * 260
                } else {
                    sent_us + 30_000
                };
                twcc.push(vela_protocol::TwccArrivalSample {
                    transport_seq: seq,
                    send_ts_us: sent_us as u32,
                    recv_ts_us: recv_us as u32,
                });
                seq += 1;
            }
            rx_bytes = rx_bytes.wrapping_add(25_000);
            rx_us = rx_us.wrapping_add(20_000);
            settled_rcvd = settled_rcvd.wrapping_add(24);
            if step % 3 == 0 {
                settled_lost = settled_lost.wrapping_add(1);
            }
            let now = t0 + Duration::from_millis(60 + u64::from(step) * 20);
            let fb = VideoFeedbackDatagram {
                flags: vela_protocol::RTC_FEEDBACK_FLAG_RX_COUNTERS_V2,
                feedback_seq: 1 + step,
                echo_send_ts_us: ((block_start_ms + 20) * 1000) as u32,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: step,
                pli_gop_id: 0,
                loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(0.035),
                twcc_samples: twcc,
                nack_entries: Vec::new(),
                rx_counters_v2: Some(vela_protocol::RtcFeedbackRxCountersV2 {
                    rx_total_wire_bytes: rx_bytes,
                    rx_now_us: rx_us,
                    rx_settled_received: settled_rcvd,
                    rx_settled_lost: settled_lost,
                }),
            };
            let _ = sender.on_feedback(&fb, now, rtt);
            if step < 10 {
                // Before 200ms v2 warmup completes, v2 must NOT fall back to 25ms TWCC burst.
                assert_eq!(
                    sender.telemetry().acked_receive_kbps,
                    None,
                    "v2 peer must not leak TWCC burst during <200ms warmup at step={step}"
                );
            }
            assert_eq!(
                sender.gcc().proven_ceiling_kbps(),
                None,
                "cold-start 120 KB IDR window mismatch must never fabricate a false ceiling at step={step} (cur={})",
                sender.gcc().current_action().target_bitrate_kbps
            );
            assert!(
                sender.gcc().current_action().target_bitrate_kbps >= 19_500,
                "cold-start IDR + 3.5% wireless loss must never slash Startup rate at step={step}: got {}",
                sender.gcc().current_action().target_bitrate_kbps
            );
        }
        assert!(
            sender.telemetry().acked_receive_kbps.is_some(),
            "v2 delivery estimate must become active once 350ms receiver window completes"
        );
    }
}
