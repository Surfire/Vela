//! Receiver-side FEC frame reassembler, shard-level selective NACK generator with redundant
//! piggybacking, TWCC-lite arrival recorder, sliding-window loss estimator, and backoff-retried
//! PLI trigger.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{
    ProtocolError, RTC_FEEDBACK_FLAG_PLI, RTC_FEEDBACK_FLAG_RX_COUNTERS_V2, RTC_MAX_DATAGRAM_BYTES,
    RTC_MAX_FEEDBACK_NACK_ENTRIES, RTC_MAX_FEEDBACK_TWCC_SAMPLES, RtcFeedbackRxCountersV2,
    RtcProbePadDatagram, ShardNackEntry, TwccArrivalSample, VideoFeedbackDatagram,
    VideoFrameHeader, VideoShardHeader,
};

use super::fec::decode_block_bytes;
use super::packet::{
    BlockGeometry, compute_block_geometry, deserialize_frame_envelope_bytes,
    deserialize_frame_envelope_owned,
};

pub const REASSEMBLER_MAX_INFLIGHT_FRAMES: usize = 64;
pub const REASSEMBLER_MAX_COMPLETED_HISTORY: usize = 256;
pub const REASSEMBLER_FEEDBACK_CADENCE: Duration = Duration::from_millis(16);
pub const REASSEMBLER_MIN_FEEDBACK_SPACING: Duration = Duration::from_millis(5);
pub const REASSEMBLER_NACK_FEC_GRACE_MIN: Duration = Duration::from_millis(25);
pub const REASSEMBLER_NACK_FEC_GRACE_MAX: Duration = Duration::from_millis(90);
/// Upper bound (`120ms`) for pacing-aware dynamic NACK grace so low-bitrate paced 3D frames do not
/// trigger false NACK storms while genuine loss recovery stays fast.
pub const REASSEMBLER_NACK_PACING_GRACE_MAX: Duration = Duration::from_millis(120);
pub const REASSEMBLER_NACK_FEC_GRACE: Duration = REASSEMBLER_NACK_FEC_GRACE_MIN;
pub const REASSEMBLER_NACK_MIN_REPEAT: Duration = Duration::from_millis(40);
pub const REASSEMBLER_NACK_MAX_ATTEMPTS: u8 = 2;
/// Number of subsequent `0x18` feedback datagrams that redundantly piggyback the most recent
/// active `ShardNackEntry` list so single/double uplink drops do not stall recovery for a full RTT.
pub const REASSEMBLER_NACK_PIGGYBACK_COPIES: u8 = 2;
pub const REASSEMBLER_PLI_DEADLINE_MIN: Duration = Duration::from_millis(260);
pub const REASSEMBLER_PLI_DEADLINE_MAX: Duration = Duration::from_millis(750);
/// Minimum exponential backoff interval before re-emitting an unacknowledged PLI (`max(1.25*rtt, 120ms)`).
pub const REASSEMBLER_PLI_RETRY_MIN: Duration = Duration::from_millis(120);
/// Maximum exponential backoff interval for PLI retries (`2s`).
pub const REASSEMBLER_PLI_RETRY_MAX: Duration = Duration::from_secs(2);
/// Maximum PLI emission attempts per stalled GOP before waiting for natural GOP rollover.
pub const REASSEMBLER_PLI_MAX_ATTEMPTS: u8 = 4;
/// Minimum shard arrival silence required before expiring an actively-arriving large non-disposable
/// frame (e.g. a 100–140 KB Retina IDR paced over 320–500ms at 2.5 Mbps) into a PLI freeze spiral.
pub const REASSEMBLER_PLI_STALL_MIN: Duration = Duration::from_millis(140);
/// Hard upper bound (`1200ms`) for expiring any incomplete frame even if shards trickle endlessly.
pub const REASSEMBLER_PLI_HARD_CEILING: Duration = Duration::from_millis(1_200);

const LOSS_REORDER_GRACE_TIME: Duration = Duration::from_millis(30);
const LOSS_REORDER_GRACE_MAX: Duration = Duration::from_millis(120);
const JITTER_PEAK_WINDOW: Duration = Duration::from_secs(1);
const JITTER_LOW_THRESHOLD: Duration = Duration::from_millis(2);
const LOSS_WINDOW_MAX_SAMPLES: usize = 512;
const LOSS_WINDOW_MAX_AGE: Duration = Duration::from_secs(1);
const LOSS_BURST_WINDOW_MAX_AGE: Duration = Duration::from_secs(2);
const LOSS_BURST_WINDOW_MAX_ENTRIES: usize = 128;
const LOSS_MAX_PENDING_GAPS: usize = 256;
const LOSS_MAX_SEQ_JUMP: i32 = 10_000;
/// Fast-PLI minimum wait after the 1st NACK when a non-disposable frame still has `> parity_r + 2`
/// interior missing shards (`max(1.85 * rtt, 115ms) + jitter`), giving 1st-RTT NACK retransmits
/// full time to arrive over bursty 5G/WAN links while still firing well before 260–1200ms.
pub const REASSEMBLER_FAST_PLI_MIN_WAIT: Duration = Duration::from_millis(115);

/// 2-state Gilbert-Elliott correlated burst-loss parameters estimated from `transport_seq` erasures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GilbertElliottEstimate {
    pub loss_rate: f64,
    pub p_gb: f64,
    pub p_bg: f64,
    pub mean_burst_len: f64,
}

impl Default for GilbertElliottEstimate {
    fn default() -> Self {
        Self {
            loss_rate: 0.0,
            p_gb: 0.0,
            p_bg: 1.0,
            mean_burst_len: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReassembledFrame {
    pub header: VideoFrameHeader,
    pub payload: Bytes,
    pub recovered_by_fec: bool,
    pub recovered_by_nack: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblerStats {
    pub total_shards_received: u64,
    pub total_frames_assembled: u64,
    pub fec_recovered_frames: u64,
    pub nack_recovered_frames: u64,
    pub unrecoverable_frames: u64,
    pub pli_requests_emitted: u64,
}

/// Reorder-tolerant sliding-window wire packet loss & 2-state Gilbert-Elliott burst estimator
/// using unwrapped `transport_seq` erasure runs.
#[derive(Debug, Default)]
struct LossTracker {
    initialized: bool,
    highest_ext_seq: u64,
    /// Highest extended sequence number for which every `seq <= settled_cursor` has been
    /// finalized exactly once into either `settled_received` or `settled_lost`.
    settled_cursor: u64,
    settled_received: u32,
    settled_lost: u32,
    pending_missing: BTreeMap<u64, Instant>,
    window: VecDeque<(Instant, bool)>,
    lost_in_window: usize,
    // 2-state Gilbert-Elliott erasure-run estimator
    last_lost_ext_seq: Option<u64>,
    current_burst_len: u32,
    current_burst_at: Option<Instant>,
    recent_bursts: VecDeque<(Instant, u32)>,
    burst_sum: u64,
}

impl LossTracker {
    fn reset(&mut self) {
        self.initialized = false;
        self.highest_ext_seq = 0;
        self.settled_cursor = 0;
        // Preserve cumulative wrapping `settled_received` & `settled_lost` monotonically across
        // roams; the sender resets its baseline snapshot on roam/path change.
        self.pending_missing.clear();
        self.window.clear();
        self.lost_in_window = 0;
        self.last_lost_ext_seq = None;
        self.current_burst_len = 0;
        self.current_burst_at = None;
        self.recent_bursts.clear();
        self.burst_sum = 0;
    }

    fn settled_counters(&self) -> (u32, u32) {
        (self.settled_received, self.settled_lost)
    }

    /// Finalizes `lost_seq` (strictly the smallest pending gap) and every received packet in
    /// `(self.settled_cursor, lost_seq)` in exact sequence order.
    fn settle_lost_seq(&mut self, lost_seq: u64) {
        if lost_seq > self.settled_cursor {
            let rcvd_before = lost_seq
                .saturating_sub(1)
                .saturating_sub(self.settled_cursor);
            self.settled_received = self.settled_received.wrapping_add(rcvd_before as u32);
            self.settled_lost = self.settled_lost.wrapping_add(1);
            self.settled_cursor = lost_seq;
        }
    }

    /// Advances `settled_cursor` up to just before the oldest remaining pending gap (or up to
    /// `highest_ext_seq` when no gaps remain), crediting every contiguous received packet once.
    fn advance_settled_watermark(&mut self) {
        if !self.initialized {
            return;
        }
        let next_limit = self
            .pending_missing
            .first_key_value()
            .map_or(self.highest_ext_seq, |(&oldest_missing, _)| {
                oldest_missing.saturating_sub(1)
            });
        if next_limit > self.settled_cursor {
            let delta = next_limit - self.settled_cursor;
            self.settled_received = self.settled_received.wrapping_add(delta as u32);
            self.settled_cursor = next_limit;
        }
    }

    #[cfg(test)]
    fn on_packet(&mut self, transport_seq: u32, now: Instant) {
        let _ = self.on_packet_with_grace(transport_seq, now, LOSS_REORDER_GRACE_TIME);
    }

    /// Records a packet arrival (`0x17` shard or `0x1D` probe pad). Returns `true` iff this
    /// `transport_seq` was not a duplicate/post-expiry arrival (used to keep cumulative wire bytes
    /// immune to network packet duplication).
    fn on_packet_with_grace(
        &mut self,
        transport_seq: u32,
        now: Instant,
        reorder_grace: Duration,
    ) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest_ext_seq = u64::from(transport_seq);
            self.settled_cursor = self.highest_ext_seq;
            self.settled_received = self.settled_received.wrapping_add(1);
            self.push_outcome(now, false);
            return true;
        }

        let delta = transport_seq.wrapping_sub(self.highest_ext_seq as u32) as i32;
        if delta > LOSS_MAX_SEQ_JUMP {
            // Re-anchor cleanly on a large discontinuity rather than exploding pending_missing.
            self.pending_missing.clear();
            self.flush_active_burst();
            self.highest_ext_seq = self.highest_ext_seq.saturating_add(delta as u64);
            self.settled_cursor = self.highest_ext_seq;
            self.settled_received = self.settled_received.wrapping_add(1);
            self.push_outcome(now, false);
            return true;
        }
        if delta < -LOSS_MAX_SEQ_JUMP {
            return false;
        }

        let is_unique = if delta > 0 {
            let new_ext = self.highest_ext_seq.saturating_add(delta as u64);
            let gap_start = self.highest_ext_seq.saturating_add(1);
            for missing_seq in gap_start..new_ext {
                if self.pending_missing.len() >= LOSS_MAX_PENDING_GAPS
                    && let Some((evicted_seq, _)) = self.pending_missing.pop_first()
                {
                    self.record_lost_seq(evicted_seq, now);
                    self.settle_lost_seq(evicted_seq);
                    self.push_outcome(now, true);
                }
                self.pending_missing.insert(missing_seq, now);
            }
            self.highest_ext_seq = new_ext;
            self.push_outcome(now, false);
            true
        } else {
            let back = (-delta) as u64;
            if let Some(ext_seq) = self.highest_ext_seq.checked_sub(back)
                && self.pending_missing.remove(&ext_seq).is_some()
            {
                // Arrived out-of-order within the reorder grace window: NOT lost!
                self.push_outcome(now, false);
                true
            } else {
                false
            }
        };

        self.flush_aged_with_grace(now, reorder_grace);
        is_unique
    }

    #[cfg(test)]
    fn flush_aged(&mut self, now: Instant) {
        self.flush_aged_with_grace(now, LOSS_REORDER_GRACE_TIME);
    }

    fn flush_aged_with_grace(&mut self, now: Instant, reorder_grace: Duration) {
        while let Some((_, &gap_at)) = self.pending_missing.first_key_value() {
            // Use jitter-adaptive time-based reorder grace so high-bitrate micro-bursts and
            // 50ms 5G radio scheduling stalls are never misclassified as severe packet loss.
            if now.saturating_duration_since(gap_at) >= reorder_grace {
                if let Some((lost_seq, _)) = self.pending_missing.pop_first() {
                    self.record_lost_seq(lost_seq, now);
                    self.settle_lost_seq(lost_seq);
                    self.push_outcome(now, true);
                }
            } else {
                break;
            }
        }
        self.advance_settled_watermark();
        self.prune_window(now);
    }

    fn record_lost_seq(&mut self, ext_seq: u64, now: Instant) {
        if self.last_lost_ext_seq == Some(ext_seq.saturating_sub(1)) && self.current_burst_len > 0 {
            self.current_burst_len = self.current_burst_len.saturating_add(1);
            self.current_burst_at = Some(now);
        } else {
            self.flush_active_burst();
            self.current_burst_len = 1;
            self.current_burst_at = Some(now);
        }
        self.last_lost_ext_seq = Some(ext_seq);
    }

    fn flush_active_burst(&mut self) {
        if self.current_burst_len > 0
            && let Some(ts) = self.current_burst_at.take()
        {
            self.recent_bursts.push_back((ts, self.current_burst_len));
            self.burst_sum = self
                .burst_sum
                .saturating_add(u64::from(self.current_burst_len));
            while self.recent_bursts.len() > LOSS_BURST_WINDOW_MAX_ENTRIES {
                if let Some((_, old)) = self.recent_bursts.pop_front() {
                    self.burst_sum = self.burst_sum.saturating_sub(u64::from(old));
                }
            }
        }
        self.current_burst_len = 0;
        self.last_lost_ext_seq = None;
    }

    fn push_outcome(&mut self, now: Instant, is_lost: bool) {
        self.window.push_back((now, is_lost));
        if is_lost {
            self.lost_in_window = self.lost_in_window.saturating_add(1);
        }
        while self.window.len() > LOSS_WINDOW_MAX_SAMPLES {
            if let Some((_, old_lost)) = self.window.pop_front()
                && old_lost
            {
                self.lost_in_window = self.lost_in_window.saturating_sub(1);
            }
        }
    }

    fn prune_window(&mut self, now: Instant) {
        while let Some(&(ts, _)) = self.window.front() {
            let age = now.saturating_duration_since(ts);
            if (self.window.len() > 8 && age > LOSS_WINDOW_MAX_AGE)
                || age > LOSS_WINDOW_MAX_AGE.saturating_mul(2)
            {
                if let Some((_, old_lost)) = self.window.pop_front()
                    && old_lost
                {
                    self.lost_in_window = self.lost_in_window.saturating_sub(1);
                }
            } else {
                break;
            }
        }
        while let Some(&(ts, old_len)) = self.recent_bursts.front() {
            if now.saturating_duration_since(ts) > LOSS_BURST_WINDOW_MAX_AGE {
                self.recent_bursts.pop_front();
                self.burst_sum = self.burst_sum.saturating_sub(u64::from(old_len));
            } else {
                break;
            }
        }
        if let Some(ts) = self.current_burst_at
            && now.saturating_duration_since(ts) > LOSS_BURST_WINDOW_MAX_AGE
        {
            self.current_burst_len = 0;
            self.current_burst_at = None;
            self.last_lost_ext_seq = None;
        }
    }

    fn loss_rate(&self) -> f64 {
        if self.window.is_empty() {
            0.0
        } else {
            (self.lost_in_window as f64) / (self.window.len() as f64)
        }
    }

    fn gilbert_elliott_estimate(&self) -> GilbertElliottEstimate {
        let loss_rate = self.loss_rate().clamp(0.0, 1.0);
        let active_count = usize::from(self.current_burst_len > 0);
        let total_bursts = self.recent_bursts.len() + active_count;
        let total_lost_in_bursts = self.burst_sum + u64::from(self.current_burst_len);
        let mean_burst_len = if total_bursts > 0 && total_lost_in_bursts > 0 {
            (total_lost_in_bursts as f64 / total_bursts as f64).max(1.0)
        } else {
            1.0
        };
        let p_bg = (1.0 / mean_burst_len).clamp(0.0, 1.0);
        let p_gb = if loss_rate >= 1.0 {
            1.0
        } else {
            (p_bg * loss_rate / (1.0 - loss_rate).max(1e-6)).clamp(0.0, 1.0)
        };
        GilbertElliottEstimate {
            loss_rate,
            p_gb,
            p_bg,
            mean_burst_len,
        }
    }
}

struct BlockAssembly {
    geom: BlockGeometry,
    parity_r: u8,
    shards: Vec<Option<Bytes>>,
    received_count: usize,
    highest_shard_idx: Option<u8>,
    saw_tail_shard: bool,
    recovered_by_fec: bool,
    completed: bool,
}

struct FrameAssembly {
    frame_len: usize,
    block_count: u8,
    is_keyframe: bool,
    is_disposable: bool,
    first_shard_at: Instant,
    last_shard_at: Instant,
    first_send_ts_us: u32,
    last_send_ts_us: u32,
    received_shards: u32,
    blocks: Vec<Option<BlockAssembly>>,
    saw_retransmit: bool,
    first_nack_at: Option<Instant>,
    last_nack_at: Option<Instant>,
    nack_attempts: u8,
}

impl FrameAssembly {
    /// Estimates the active pacing span of this frame from received shard send timestamps so
    /// low-bitrate multi-shard frames (e.g. 2 Mbps 3D frames draining over 40–120ms) do not trip
    /// premature tail-NACKs while shards are still leaving the sender pacer.
    fn estimated_pacing_span(&self) -> Duration {
        if self.received_shards < 2 {
            return Duration::ZERO;
        }
        let span_us = self.last_send_ts_us.wrapping_sub(self.first_send_ts_us) as i32;
        if span_us <= 0 {
            return Duration::ZERO;
        }
        let span_u64 = span_us as u64;
        if span_u64 > 1_000_000 {
            return Duration::ZERO;
        }
        let per_shard_us = span_u64 / u64::from(self.received_shards.saturating_sub(1).max(1));
        // Cover either the observed send span or a 4-shard pacing micro-gap (bounded by 120ms).
        let grace_us = span_u64.max(per_shard_us.saturating_mul(4));
        Duration::from_micros(grace_us).min(REASSEMBLER_NACK_PACING_GRACE_MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PliRetryState {
    pli_gop: u32,
    last_sent_at: Instant,
    attempts: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PiggybackNack {
    entry: ShardNackEntry,
    remaining_sends: u8,
}

/// Opaque commit token produced by [`FrameReassembler::prepare_feedback`] and consumed by
/// [`FrameReassembler::commit_feedback`] strictly after local `send_datagram` returns `Ok(())`.
#[derive(Debug, Clone)]
pub struct FeedbackCommitToken {
    generation: u64,
    now: Instant,
    feedback_seq: u32,
    twcc_push_seq_end: u64,
    twcc_count: usize,
    fresh_nack_frames: Vec<(u32, u32)>,
    fresh_nack_entries: Vec<ShardNackEntry>,
    emitted_pli_gop: Option<u32>,
}

/// Prepared `0x18` feedback datagram paired with its commit token so callers can release mutexes
/// before calling `send_datagram` and preserve NACK/PLI/TWCC state if local send fails.
#[derive(Debug, Clone)]
pub struct PreparedFeedback {
    pub datagram: VideoFeedbackDatagram,
    pub token: FeedbackCommitToken,
}

pub struct FrameReassembler {
    latest_gop_id: u32,
    highest_decoded_gop_id: u32,
    highest_decoded_frame_id: u32,
    // Highest complete delta still waiting for its GOP's IDR, and first arrival time.
    // The media reorder buffer owns the payloads.
    deferred_ack: Option<((u32, u32), Instant)>,
    highest_seen_frame: Option<(u32, u32)>,
    feedback_seq: u32,
    frames: BTreeMap<(u32, u32), FrameAssembly>,
    completed_frames: HashSet<(u32, u32)>,
    completed_order: VecDeque<(u32, u32)>,
    twcc_buf: VecDeque<TwccArrivalSample>,
    twcc_push_seq: u64,
    loss_tracker: LossTracker,
    last_feedback_at: Option<Instant>,
    last_echo_send_ts_us: u32,
    last_echo_recv_at: Option<Instant>,
    prev_jitter_sample: Option<(u32, u32)>,
    jitter_ewma_us: f64,
    jitter_bucket_started_at: Option<Instant>,
    jitter_curr_peak_us: f64,
    jitter_prev_peak_us: f64,
    observed_loss_rate: f64,
    pending_pli_gop: Option<u32>,
    pli_retry: Option<PliRetryState>,
    recent_nack_piggyback: Vec<PiggybackNack>,
    feedback_commit_gen: u64,
    emit_rx_counters_v2: bool,
    rx_total_wire_bytes: u32,
    probe_pads_received: u64,
    stats: ReassemblerStats,
}

impl Default for FrameReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameReassembler {
    pub fn new() -> Self {
        Self {
            latest_gop_id: 0,
            highest_decoded_gop_id: 0,
            highest_decoded_frame_id: 0,
            deferred_ack: None,
            highest_seen_frame: None,
            feedback_seq: 0,
            frames: BTreeMap::new(),
            completed_frames: HashSet::with_capacity(REASSEMBLER_MAX_COMPLETED_HISTORY),
            completed_order: VecDeque::with_capacity(REASSEMBLER_MAX_COMPLETED_HISTORY),
            twcc_buf: VecDeque::with_capacity(RTC_MAX_FEEDBACK_TWCC_SAMPLES),
            twcc_push_seq: 0,
            loss_tracker: LossTracker::default(),
            last_feedback_at: None,
            last_echo_send_ts_us: 0,
            last_echo_recv_at: None,
            prev_jitter_sample: None,
            jitter_ewma_us: 0.0,
            jitter_bucket_started_at: None,
            jitter_curr_peak_us: 0.0,
            jitter_prev_peak_us: 0.0,
            observed_loss_rate: 0.0,
            pending_pli_gop: None,
            pli_retry: None,
            recent_nack_piggyback: Vec::new(),
            feedback_commit_gen: 0,
            emit_rx_counters_v2: false,
            rx_total_wire_bytes: 0,
            probe_pads_received: 0,
            stats: ReassemblerStats::default(),
        }
    }

    pub fn set_emit_rx_counters_v2(&mut self, enabled: bool) {
        self.emit_rx_counters_v2 = enabled;
    }

    pub fn emit_rx_counters_v2(&self) -> bool {
        self.emit_rx_counters_v2
    }

    pub fn rx_total_wire_bytes(&self) -> u32 {
        self.rx_total_wire_bytes
    }

    pub fn settled_counters(&self) -> (u32, u32) {
        self.loss_tracker.settled_counters()
    }

    pub fn probe_pads_received(&self) -> u64 {
        self.probe_pads_received
    }

    /// Computes exponential backoff interval before the next PLI retry after `attempts_sent`
    /// emissions: `min(max(1.25 * rtt, 120ms) * 2^(attempts_sent - 1), 2s)`.
    pub fn pli_retry_delay(rtt: Duration, attempts_sent: u8) -> Duration {
        let base = Duration::from_secs_f64(
            (rtt.as_secs_f64() * 1.25).max(REASSEMBLER_PLI_RETRY_MIN.as_secs_f64()),
        )
        .min(REASSEMBLER_PLI_RETRY_MAX);
        let shift = u32::from(attempts_sent.saturating_sub(1)).min(4);
        base.saturating_mul(1u32 << shift)
            .min(REASSEMBLER_PLI_RETRY_MAX)
    }

    /// Returns `true` when an unacknowledged PLI is either pending initial emission or scheduled
    /// for exponential-backoff retry (waiting for an IDR with `gop_id > pli_gop`).
    pub fn has_pending_pli_retry(&self) -> bool {
        self.pending_pli_gop
            .is_some_and(|gop| gop >= self.latest_gop_id)
            || self.pli_retry.is_some_and(|st| {
                st.pli_gop >= self.latest_gop_id && st.attempts < REASSEMBLER_PLI_MAX_ATTEMPTS
            })
    }

    pub fn delivery_deadline_for_rtt(rtt: Duration) -> Duration {
        Self::delivery_deadline_for_rtt_and_jitter(rtt, Duration::ZERO)
    }

    pub fn delivery_deadline_for_rtt_and_jitter(rtt: Duration, jitter: Duration) -> Duration {
        rtt.saturating_mul(3)
            .saturating_add(jitter.saturating_mul(3))
            .clamp(REASSEMBLER_PLI_DEADLINE_MIN, REASSEMBLER_PLI_DEADLINE_MAX)
    }

    pub fn nack_grace_for_jitter(jitter: Duration) -> Duration {
        jitter
            .saturating_mul(2)
            .saturating_add(Duration::from_millis(15))
            .clamp(
                REASSEMBLER_NACK_FEC_GRACE_MIN,
                REASSEMBLER_NACK_FEC_GRACE_MAX,
            )
    }

    pub fn nack_grace_for_jitter_and_pacing(
        jitter: Duration,
        estimated_frame_pacing_span: Duration,
    ) -> Duration {
        let jitter_grace = jitter
            .saturating_mul(2)
            .saturating_add(Duration::from_millis(15));
        let pacing_grace = estimated_frame_pacing_span.min(REASSEMBLER_NACK_PACING_GRACE_MAX);
        jitter_grace.max(pacing_grace).clamp(
            REASSEMBLER_NACK_FEC_GRACE_MIN,
            REASSEMBLER_NACK_PACING_GRACE_MAX,
        )
    }

    pub fn estimated_jitter(&self) -> Duration {
        let peak_component = self.jitter_curr_peak_us.max(self.jitter_prev_peak_us) * 0.6;
        let effective_us = self.jitter_ewma_us.max(peak_component);
        Duration::from_micros(effective_us.round().max(0.0) as u64)
    }

    fn loss_reorder_grace(&self) -> Duration {
        let jitter = self.estimated_jitter();
        LOSS_REORDER_GRACE_TIME.max(
            jitter
                .saturating_mul(3)
                .saturating_add(Duration::from_millis(15))
                .min(LOSS_REORDER_GRACE_MAX),
        )
    }

    fn update_jitter(&mut self, send_ts_us: u32, recv_ts_us: u32, now: Instant) {
        if let Some(started) = self.jitter_bucket_started_at {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= JITTER_PEAK_WINDOW.saturating_mul(2) {
                self.jitter_prev_peak_us = 0.0;
                self.jitter_curr_peak_us = 0.0;
                self.jitter_bucket_started_at = Some(now);
            } else if elapsed >= JITTER_PEAK_WINDOW {
                self.jitter_prev_peak_us = self.jitter_curr_peak_us;
                self.jitter_curr_peak_us = 0.0;
                self.jitter_bucket_started_at = Some(now);
            }
        } else {
            self.jitter_bucket_started_at = Some(now);
        }

        if let Some((prev_send, prev_recv)) = self.prev_jitter_sample {
            let d_recv = recv_ts_us.wrapping_sub(prev_recv) as i32 as f64;
            let d_send = send_ts_us.wrapping_sub(prev_send) as i32 as f64;
            let transit_delta = (d_recv - d_send).abs();
            if transit_delta <= 500_000.0 {
                self.jitter_ewma_us += (transit_delta - self.jitter_ewma_us) / 16.0;
                if transit_delta > self.jitter_curr_peak_us {
                    self.jitter_curr_peak_us = transit_delta;
                }
            }
        }
        self.prev_jitter_sample = Some((send_ts_us, recv_ts_us));
    }

    pub fn inflight_frames(&self) -> usize {
        self.frames.len()
    }

    pub fn completed_history_len(&self) -> usize {
        self.completed_frames.len()
    }

    pub fn on_shard(
        &mut self,
        header: VideoShardHeader,
        payload: Bytes,
        now: Instant,
        recv_ts_us: u32,
    ) -> Result<Option<ReassembledFrame>, ProtocolError> {
        header.validate()?;
        if payload.len() != usize::from(header.payload_len) {
            return Err(ProtocolError::InvalidDatagram(
                "reassembler shard payload length mismatch",
            ));
        }

        self.stats.total_shards_received = self.stats.total_shards_received.saturating_add(1);
        self.update_jitter(header.send_ts_us, recv_ts_us, now);
        let reorder_grace = self.loss_reorder_grace();
        if self
            .loss_tracker
            .on_packet_with_grace(header.transport_seq, now, reorder_grace)
        {
            let wire_len = VideoShardHeader::WIRE_LEN + payload.len();
            self.rx_total_wire_bytes = self.rx_total_wire_bytes.wrapping_add(wire_len as u32);
        }
        self.observed_loss_rate = self.loss_tracker.loss_rate();

        if self.twcc_buf.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES {
            self.twcc_buf.pop_front();
        }
        self.twcc_buf.push_back(TwccArrivalSample {
            transport_seq: header.transport_seq,
            send_ts_us: header.send_ts_us,
            recv_ts_us,
        });
        self.twcc_push_seq = self.twcc_push_seq.wrapping_add(1);
        self.last_echo_send_ts_us = header.send_ts_us;
        self.last_echo_recv_at = Some(now);

        if header.is_keyframe() && header.gop_id > self.latest_gop_id {
            self.latest_gop_id = header.gop_id;
            self.frames.retain(|&(gop, _), _| gop >= self.latest_gop_id);
            self.completed_frames
                .retain(|&(gop, _)| gop >= self.latest_gop_id);
            self.completed_order
                .retain(|&(gop, _)| gop >= self.latest_gop_id);
            self.recent_nack_piggyback
                .retain(|p| p.entry.gop_id >= self.latest_gop_id);
            if self
                .pending_pli_gop
                .is_some_and(|gop| gop < self.latest_gop_id)
            {
                self.pending_pli_gop = None;
            }
            if self
                .pli_retry
                .is_some_and(|st| st.pli_gop < self.latest_gop_id)
            {
                self.pli_retry = None;
            }
        } else if header.gop_id < self.latest_gop_id {
            return Ok(None);
        }

        let geom = compute_block_geometry(
            header.frame_len as usize,
            header.block_count,
            header.block_idx,
        )?;
        if geom.data_shards_k != header.data_shards_k || geom.shard_size != payload.len() {
            return Err(ProtocolError::InvalidDatagram(
                "video shard geometry mismatch",
            ));
        }

        let key = (header.gop_id, header.frame_id);
        if self.highest_seen_frame.is_none_or(|highest| key > highest) {
            self.highest_seen_frame = Some(key);
        }
        if self.completed_frames.contains(&key) {
            return Ok(None);
        }

        if !self.frames.contains_key(&key) {
            self.enforce_inflight_cap();
        }

        let frame = self.frames.entry(key).or_insert_with(|| FrameAssembly {
            frame_len: header.frame_len as usize,
            block_count: header.block_count,
            is_keyframe: header.is_keyframe(),
            is_disposable: header.is_disposable(),
            first_shard_at: now,
            last_shard_at: now,
            first_send_ts_us: header.send_ts_us,
            last_send_ts_us: header.send_ts_us,
            received_shards: 0,
            blocks: (0..header.block_count).map(|_| None).collect(),
            saw_retransmit: false,
            first_nack_at: None,
            last_nack_at: None,
            nack_attempts: 0,
        });
        frame.last_shard_at = now;
        frame.received_shards = frame.received_shards.saturating_add(1);
        if (header.send_ts_us.wrapping_sub(frame.last_send_ts_us) as i32) > 0 {
            frame.last_send_ts_us = header.send_ts_us;
        }

        if frame.frame_len != header.frame_len as usize || frame.block_count != header.block_count {
            return Err(ProtocolError::InvalidDatagram(
                "conflicting frame geometry for in-flight frame",
            ));
        }

        let b_idx = usize::from(header.block_idx);
        let total_shards = usize::from(header.data_shards_k) + usize::from(header.parity_shards_r);
        let block = frame.blocks[b_idx].get_or_insert_with(|| BlockAssembly {
            geom,
            parity_r: header.parity_shards_r,
            shards: vec![None; total_shards],
            received_count: 0,
            highest_shard_idx: None,
            saw_tail_shard: false,
            recovered_by_fec: false,
            completed: false,
        });
        if block.parity_r != header.parity_shards_r {
            return Err(ProtocolError::InvalidDatagram(
                "conflicting parity count for in-flight block",
            ));
        }

        let s_idx = usize::from(header.shard_idx);
        block.highest_shard_idx = Some(
            block
                .highest_shard_idx
                .map_or(header.shard_idx, |prev| prev.max(header.shard_idx)),
        );
        if s_idx + 1 == total_shards {
            block.saw_tail_shard = true;
        }
        if !block.completed && s_idx < block.shards.len() && block.shards[s_idx].is_none() {
            // Zero-copy storage of incoming QUIC datagram `Bytes` slice.
            block.shards[s_idx] = Some(payload);
            block.received_count += 1;
            if header.is_retransmit() {
                frame.saw_retransmit = true;
            }
        }

        let k = usize::from(block.geom.data_shards_k);
        if !block.completed
            && block.received_count >= k
            && let Ok(used_fec) = decode_block_bytes(
                &mut block.shards,
                k,
                usize::from(block.parity_r),
                block.geom.shard_size,
            )
        {
            block.recovered_by_fec = used_fec;
            block.completed = true;
        }

        let all_done = frame
            .blocks
            .iter()
            .all(|b| b.as_ref().is_some_and(|blk| blk.completed));
        if !all_done {
            return Ok(None);
        }

        let finished = self.frames.remove(&key).expect("present");
        self.record_completed(key);
        self.recent_nack_piggyback
            .retain(|p| (p.entry.gop_id, p.entry.frame_id) != key);

        let mut any_fec = false;
        let (video_hdr, video_payload) = if finished.block_count == 1
            && let Some(blk) = finished.blocks[0].as_ref()
            && blk.geom.data_shards_k == 1
        {
            any_fec = blk.recovered_by_fec;
            let shard0 = blk.shards[0].as_ref().expect("decoded single shard");
            deserialize_frame_envelope_bytes(shard0.slice(..finished.frame_len))?
        } else {
            let mut envelope = Vec::with_capacity(finished.frame_len);
            for blk_opt in &finished.blocks {
                let blk = blk_opt.as_ref().expect("completed");
                any_fec |= blk.recovered_by_fec;
                debug_assert_eq!(envelope.len(), blk.geom.byte_offset);
                let mut copied = 0usize;
                for data_slot in blk.shards.iter().take(usize::from(blk.geom.data_shards_k)) {
                    let data = data_slot.as_ref().expect("decoded data shard");
                    let remaining = blk.geom.byte_len.saturating_sub(copied);
                    if remaining == 0 {
                        break;
                    }
                    let take = remaining.min(data.len());
                    debug_assert_eq!(envelope.len(), blk.geom.byte_offset + copied);
                    envelope.extend_from_slice(&data[..take]);
                    copied += take;
                }
            }
            debug_assert_eq!(envelope.len(), finished.frame_len);
            deserialize_frame_envelope_owned(envelope)?
        };
        self.stats.total_frames_assembled = self.stats.total_frames_assembled.saturating_add(1);
        if any_fec {
            self.stats.fec_recovered_frames = self.stats.fec_recovered_frames.saturating_add(1);
        }
        if finished.saw_retransmit {
            self.stats.nack_recovered_frames = self.stats.nack_recovered_frames.saturating_add(1);
        }
        let mut ack = (video_hdr.gop_id, video_hdr.frame_id);
        if !video_hdr.is_keyframe() && video_hdr.gop_id > self.highest_decoded_gop_id {
            // A delta may beat every shard of its keyframe. ACKing it now would
            // retire the missing keyframe from the sender's NACK ring.
            match &mut self.deferred_ack {
                Some((pending, _)) if pending.0 == ack.0 => *pending = (*pending).max(ack),
                Some((pending, _)) if pending.0 > ack.0 => {}
                _ => self.deferred_ack = Some((ack, now)),
            }
        } else {
            if let Some((pending, _)) = self.deferred_ack
                && pending.0 <= ack.0
            {
                ack = ack.max(pending);
                self.deferred_ack = None;
            }
            if ack > (self.highest_decoded_gop_id, self.highest_decoded_frame_id) {
                (self.highest_decoded_gop_id, self.highest_decoded_frame_id) = ack;
            }
        }
        Ok(Some(ReassembledFrame {
            header: video_hdr,
            payload: video_payload,
            recovered_by_fec: any_fec,
            recovered_by_nack: finished.saw_retransmit,
        }))
    }

    /// Processes a disposable `0x1D RtcProbePadDatagram`: counts its wire bytes, TWCC arrival
    /// timing, and settled receipt/loss, and NEVER feeds it to frame reassembly, NACK, or PLI.
    pub fn on_probe_pad(&mut self, pad: RtcProbePadDatagram, now: Instant, recv_ts_us: u32) {
        self.probe_pads_received = self.probe_pads_received.saturating_add(1);
        self.update_jitter(pad.send_ts_us, recv_ts_us, now);
        let reorder_grace = self.loss_reorder_grace();
        if self
            .loss_tracker
            .on_packet_with_grace(pad.transport_seq, now, reorder_grace)
        {
            self.rx_total_wire_bytes = self.rx_total_wire_bytes.wrapping_add(pad.wire_len() as u32);
        }
        self.observed_loss_rate = self.loss_tracker.loss_rate();
        if self.twcc_buf.len() >= RTC_MAX_FEEDBACK_TWCC_SAMPLES {
            self.twcc_buf.pop_front();
        }
        self.twcc_buf.push_back(TwccArrivalSample {
            transport_seq: pad.transport_seq,
            send_ts_us: pad.send_ts_us,
            recv_ts_us,
        });
        self.twcc_push_seq = self.twcc_push_seq.wrapping_add(1);
        self.last_echo_send_ts_us = pad.send_ts_us;
        self.last_echo_recv_at = Some(now);
    }

    /// Prepares a `0x18` feedback datagram without consuming NACK attempt counters, PLI retry
    /// state, or TWCC samples until [`Self::commit_feedback`] is called after `send_datagram`
    /// succeeds locally.
    pub fn prepare_feedback(&mut self, now: Instant, rtt: Duration) -> Option<PreparedFeedback> {
        self.prepare_feedback_at(now, rtt, 0)
    }

    /// Like [`Self::prepare_feedback`], stamping receiver monotonic microsecond clock `rx_now_us`
    /// into the v2 settled cumulative trailer when `emit_rx_counters_v2` is negotiated.
    pub fn prepare_feedback_at(
        &mut self,
        now: Instant,
        rtt: Duration,
        rx_now_us: u32,
    ) -> Option<PreparedFeedback> {
        let reorder_grace = self.loss_reorder_grace();
        self.loss_tracker.flush_aged_with_grace(now, reorder_grace);
        self.observed_loss_rate = self.loss_tracker.loss_rate();

        self.expire_overdue_frames(now, rtt);
        self.check_fast_pli(now, rtt);

        if self
            .last_feedback_at
            .is_some_and(|t| now.saturating_duration_since(t) < REASSEMBLER_MIN_FEEDBACK_SPACING)
        {
            return None;
        }

        // A totally lost IDR or a partial IDR discarded on roam has no assembly
        // to expire. Let normal NACK/stall handling cover any still in flight.
        if let Some(((gop, _), first_delta)) = self.deferred_ack
            && gop >= self.latest_gop_id
            && self.pli_retry.is_none_or(|st| st.pli_gop < gop)
            && now.saturating_duration_since(first_delta)
                >= Self::delivery_deadline_for_rtt_and_jitter(rtt, self.estimated_jitter())
            && !self
                .frames
                .iter()
                .any(|(&(id, _), frame)| id == gop && frame.is_keyframe)
        {
            self.schedule_pli(gop);
        }

        let (fresh_nack_entries, fresh_nack_frames) = self.collect_nack_entries_readonly(now, rtt);
        let pli_gop_to_emit = self.ready_pli_gop(now, rtt);
        let has_urgent = !fresh_nack_entries.is_empty() || pli_gop_to_emit.is_some();

        if !has_urgent {
            let cadence_due = self
                .last_feedback_at
                .is_none_or(|t| now.saturating_duration_since(t) >= REASSEMBLER_FEEDBACK_CADENCE);
            if !cadence_due || self.twcc_buf.is_empty() {
                return None;
            }
        }

        let mut flags = 0u8;
        let mut pli_gop_id = 0u32;
        if let Some(pli_gop) = pli_gop_to_emit {
            flags |= RTC_FEEDBACK_FLAG_PLI;
            pli_gop_id = pli_gop;
        }
        let v2_trailer_len = if self.emit_rx_counters_v2 {
            flags |= RTC_FEEDBACK_FLAG_RX_COUNTERS_V2;
            RtcFeedbackRxCountersV2::WIRE_LEN
        } else {
            0
        };

        let next_feedback_seq = self.feedback_seq.wrapping_add(1);
        let twcc_samples: Vec<TwccArrivalSample> = self.twcc_buf.iter().copied().collect();
        let twcc_count = twcc_samples.len();
        let hold_time_us = self.last_echo_recv_at.map_or(0, |t| {
            now.saturating_duration_since(t)
                .as_micros()
                .min(u32::MAX as u128) as u32
        });

        // Build final NACK list: fresh entries first, then redundantly piggybacked active entries
        // strictly bounded by `RTC_MAX_FEEDBACK_NACK_ENTRIES` and `RTC_MAX_DATAGRAM_BYTES <= 1080 B`.
        let mut nack_entries = Vec::with_capacity(
            (fresh_nack_entries.len() + self.recent_nack_piggyback.len())
                .min(RTC_MAX_FEEDBACK_NACK_ENTRIES),
        );
        let mut wire_len = VideoFeedbackDatagram::FIXED_HEADER_LEN
            + twcc_count * TwccArrivalSample::WIRE_LEN
            + v2_trailer_len;
        for entry in &fresh_nack_entries {
            if nack_entries.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES
                || wire_len + ShardNackEntry::WIRE_LEN > RTC_MAX_DATAGRAM_BYTES
            {
                break;
            }
            nack_entries.push(*entry);
            wire_len += ShardNackEntry::WIRE_LEN;
        }
        for piggy in &self.recent_nack_piggyback {
            if piggy.remaining_sends == 0 {
                continue;
            }
            if nack_entries.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES
                || wire_len + ShardNackEntry::WIRE_LEN > RTC_MAX_DATAGRAM_BYTES
            {
                break;
            }
            let duplicate = nack_entries.iter().any(|existing| {
                existing.gop_id == piggy.entry.gop_id
                    && existing.frame_id == piggy.entry.frame_id
                    && existing.block_idx == piggy.entry.block_idx
                    && existing.base_shard_idx == piggy.entry.base_shard_idx
            });
            if duplicate {
                continue;
            }
            if let Some(active) = self.filter_active_piggyback_entry(piggy.entry) {
                nack_entries.push(active);
                wire_len += ShardNackEntry::WIRE_LEN;
            }
        }

        let (highest_decoded_gop_id, highest_decoded_frame_id) =
            self.cumulative_decoded_watermark();

        let rx_counters_v2 = if self.emit_rx_counters_v2 {
            let (rx_settled_received, rx_settled_lost) = self.loss_tracker.settled_counters();
            Some(RtcFeedbackRxCountersV2 {
                rx_total_wire_bytes: self.rx_total_wire_bytes,
                rx_now_us,
                rx_settled_received,
                rx_settled_lost,
            })
        } else {
            None
        };

        let datagram = VideoFeedbackDatagram {
            flags,
            feedback_seq: next_feedback_seq,
            echo_send_ts_us: self.last_echo_send_ts_us,
            hold_time_us,
            highest_decoded_gop_id,
            highest_decoded_frame_id,
            pli_gop_id,
            loss_rate_q16: VideoFeedbackDatagram::quantize_loss_rate(self.observed_loss_rate),
            twcc_samples,
            nack_entries,
            rx_counters_v2,
        };
        debug_assert!(datagram.wire_len() <= RTC_MAX_DATAGRAM_BYTES);

        let token = FeedbackCommitToken {
            generation: self.feedback_commit_gen,
            now,
            feedback_seq: next_feedback_seq,
            twcc_push_seq_end: self.twcc_push_seq,
            twcc_count,
            fresh_nack_frames,
            fresh_nack_entries,
            emitted_pli_gop: pli_gop_to_emit,
        };
        Some(PreparedFeedback { datagram, token })
    }

    /// Commits NACK attempt counters, PLI retry backoff state, piggyback queue, and TWCC samples
    /// after local `send_datagram` succeeded. Returns `true` if committed, or `false` if a
    /// concurrent commit or `reset_on_roam` already invalidated `token`.
    pub fn commit_feedback(&mut self, token: FeedbackCommitToken) -> bool {
        if token.generation != self.feedback_commit_gen {
            return false;
        }
        self.feedback_commit_gen = self.feedback_commit_gen.wrapping_add(1);
        self.last_feedback_at = Some(token.now);
        self.feedback_seq = token.feedback_seq;

        let new_twcc_arrivals = self.twcc_push_seq.wrapping_sub(token.twcc_push_seq_end) as usize;
        let to_drain = self
            .twcc_buf
            .len()
            .saturating_sub(new_twcc_arrivals)
            .min(token.twcc_count);
        if to_drain > 0 {
            self.twcc_buf.drain(..to_drain);
        }

        for key in token.fresh_nack_frames {
            if let Some(frame) = self.frames.get_mut(&key) {
                frame.nack_attempts = frame.nack_attempts.saturating_add(1);
                frame.first_nack_at.get_or_insert(token.now);
                frame.last_nack_at = Some(token.now);
            }
        }

        // Advance piggyback TTL for previously queued entries and prepend any fresh NACK wave.
        let mut next_piggyback = Vec::with_capacity(RTC_MAX_FEEDBACK_NACK_ENTRIES);
        for fresh in token.fresh_nack_entries {
            if next_piggyback.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES {
                break;
            }
            if self.frames.contains_key(&(fresh.gop_id, fresh.frame_id)) {
                next_piggyback.push(PiggybackNack {
                    entry: fresh,
                    remaining_sends: REASSEMBLER_NACK_PIGGYBACK_COPIES,
                });
            }
        }
        let prev_piggyback = std::mem::take(&mut self.recent_nack_piggyback);
        for mut old in prev_piggyback {
            if next_piggyback.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES {
                break;
            }
            old.remaining_sends = old.remaining_sends.saturating_sub(1);
            if old.remaining_sends == 0 {
                continue;
            }
            let overwritten = next_piggyback.iter().any(|p| {
                p.entry.gop_id == old.entry.gop_id
                    && p.entry.frame_id == old.entry.frame_id
                    && p.entry.block_idx == old.entry.block_idx
                    && p.entry.base_shard_idx == old.entry.base_shard_idx
            });
            if overwritten {
                continue;
            }
            if let Some(active) = self.filter_active_piggyback_entry(old.entry) {
                next_piggyback.push(PiggybackNack {
                    entry: active,
                    remaining_sends: old.remaining_sends,
                });
            }
        }
        self.recent_nack_piggyback = next_piggyback;

        if let Some(pli_gop) = token.emitted_pli_gop {
            if self.pending_pli_gop.is_some_and(|gop| gop <= pli_gop) {
                self.pending_pli_gop = None;
            }
            if pli_gop >= self.latest_gop_id {
                match self.pli_retry {
                    Some(ref mut st) if st.pli_gop == pli_gop => {
                        st.attempts = st.attempts.saturating_add(1);
                        st.last_sent_at = token.now;
                    }
                    _ => {
                        self.pli_retry = Some(PliRetryState {
                            pli_gop,
                            last_sent_at: token.now,
                            attempts: 1,
                        });
                    }
                }
            }
            self.stats.pli_requests_emitted = self.stats.pli_requests_emitted.saturating_add(1);
        }
        true
    }

    pub fn poll_feedback(&mut self, now: Instant, rtt: Duration) -> Option<VideoFeedbackDatagram> {
        let prepared = self.prepare_feedback(now, rtt)?;
        let datagram = prepared.datagram;
        self.commit_feedback(prepared.token);
        Some(datagram)
    }

    fn schedule_pli(&mut self, gop: u32) {
        if gop < self.latest_gop_id {
            return;
        }
        if let Some(st) = self.pli_retry {
            if gop > st.pli_gop {
                self.pli_retry = None;
                self.pending_pli_gop = Some(gop);
            }
            // Same or older GOP already has active retry state; never bypass backoff or reset cap.
            return;
        }
        self.pending_pli_gop = Some(self.pending_pli_gop.map_or(gop, |prev| prev.max(gop)));
    }

    fn ready_pli_gop(&self, now: Instant, rtt: Duration) -> Option<u32> {
        if let Some(gop) = self.pending_pli_gop
            && gop >= self.latest_gop_id
            && self.pli_retry.is_none_or(|st| st.pli_gop < gop)
        {
            return Some(gop);
        }
        if let Some(st) = self.pli_retry
            && st.pli_gop >= self.latest_gop_id
            && st.attempts < REASSEMBLER_PLI_MAX_ATTEMPTS
        {
            let delay = Self::pli_retry_delay(rtt, st.attempts);
            if now.saturating_duration_since(st.last_sent_at) >= delay {
                return Some(st.pli_gop);
            }
        }
        None
    }

    fn filter_active_piggyback_entry(&self, entry: ShardNackEntry) -> Option<ShardNackEntry> {
        let frame = self.frames.get(&(entry.gop_id, entry.frame_id))?;
        if frame.is_disposable {
            return None;
        }
        let block_opt = frame.blocks.get(usize::from(entry.block_idx))?;
        match block_opt {
            Some(block) => {
                if block.completed {
                    return None;
                }
                let k = usize::from(block.geom.data_shards_k);
                let needed = k.saturating_sub(block.received_count);
                if needed == 0 {
                    return None;
                }
                let base = usize::from(entry.base_shard_idx);
                let mut live_bitmap = 0u64;
                let mut selected = 0usize;
                let mut mask = entry.missing_bitmap;
                while mask != 0 && selected < needed {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let shard_idx = base + bit;
                    if shard_idx < k && block.shards[shard_idx].is_none() {
                        live_bitmap |= 1u64 << bit;
                        selected += 1;
                    }
                }
                (live_bitmap != 0).then_some(ShardNackEntry {
                    missing_bitmap: live_bitmap,
                    ..entry
                })
            }
            None => (entry.missing_bitmap != 0).then_some(entry),
        }
    }

    /// Returns a contiguous cumulative decoded watermark that never advances past any older
    /// incomplete non-disposable frame, preventing sender-side `on_ack_decoded` from evicting
    /// shards that still require selective NACK retransmission.
    fn cumulative_decoded_watermark(&self) -> (u32, u32) {
        let mut ack = (self.highest_decoded_gop_id, self.highest_decoded_frame_id);
        if let Some((&(oldest_gop, oldest_frame), _)) =
            self.frames.iter().find(|(_, frame)| !frame.is_disposable)
            && ack >= (oldest_gop, oldest_frame)
        {
            ack = if oldest_frame > 0 {
                (oldest_gop, oldest_frame - 1)
            } else if oldest_gop > 0 {
                (oldest_gop - 1, u32::MAX)
            } else {
                (0, 0)
            };
        }
        ack
    }

    pub fn reset_on_roam(&mut self) {
        self.frames.clear();
        self.completed_frames.clear();
        self.completed_order.clear();
        self.twcc_buf.clear();
        self.loss_tracker.reset();
        self.highest_seen_frame = None;
        self.deferred_ack = None;
        self.last_feedback_at = None;
        self.last_echo_recv_at = None;
        self.prev_jitter_sample = None;
        self.jitter_ewma_us = 0.0;
        self.jitter_bucket_started_at = None;
        self.jitter_curr_peak_us = 0.0;
        self.jitter_prev_peak_us = 0.0;
        self.observed_loss_rate = 0.0;
        self.pending_pli_gop = None;
        self.pli_retry = None;
        self.recent_nack_piggyback.clear();
        self.feedback_commit_gen = self.feedback_commit_gen.wrapping_add(1);
    }

    pub fn observed_loss_rate(&self) -> f64 {
        self.observed_loss_rate
    }

    pub fn gilbert_elliott_estimate(&self) -> GilbertElliottEstimate {
        self.loss_tracker.gilbert_elliott_estimate()
    }

    pub fn stats(&self) -> ReassemblerStats {
        self.stats
    }

    /// Deterministic Fast-PLI: when a non-disposable frame still has `> parity_r + 2` interior
    /// missing shards (behind already-received higher shards) `>= max(1.25 * rtt, 40ms)` after
    /// its 1st NACK failed to heal the hole, trigger PLI immediately instead of waiting 260–1200ms.
    fn check_fast_pli(&mut self, now: Instant, rtt: Duration) {
        let fast_pli_wait = Duration::from_secs_f64(
            (rtt.as_secs_f64() * 1.85).max(REASSEMBLER_FAST_PLI_MIN_WAIT.as_secs_f64()),
        )
        .saturating_add(self.estimated_jitter());
        let mut trigger_gop: Option<u32> = None;
        for (&(gop_id, _), frame) in &self.frames {
            if frame.is_disposable || frame.nack_attempts < 1 {
                continue;
            }
            let Some(first_nack) = frame.first_nack_at else {
                continue;
            };
            if now.saturating_duration_since(first_nack) < fast_pli_wait {
                continue;
            }
            let severely_holed = frame.blocks.iter().any(|blk_opt| {
                let Some(block) = blk_opt.as_ref() else {
                    return false;
                };
                if block.completed {
                    return false;
                }
                let k = usize::from(block.geom.data_shards_k);
                let highest_idx = usize::from(block.highest_shard_idx.unwrap_or(0)).min(k);
                let interior_missing = block
                    .shards
                    .iter()
                    .take(highest_idx)
                    .filter(|slot| slot.is_none())
                    .count();
                interior_missing > usize::from(block.parity_r).saturating_add(2)
            });
            if severely_holed {
                trigger_gop = Some(trigger_gop.map_or(gop_id, |prev| prev.max(gop_id)));
            }
        }
        if let Some(gop) = trigger_gop {
            self.schedule_pli(gop);
        }
    }

    fn record_completed(&mut self, key: (u32, u32)) {
        if self.completed_frames.insert(key) {
            self.completed_order.push_back(key);
            while self.completed_order.len() > REASSEMBLER_MAX_COMPLETED_HISTORY {
                if let Some(evicted) = self.completed_order.pop_front() {
                    self.completed_frames.remove(&evicted);
                }
            }
        }
    }

    fn enforce_inflight_cap(&mut self) {
        while self.frames.len() >= REASSEMBLER_MAX_INFLIGHT_FRAMES {
            let Some((evicted_key, evicted)) = self.frames.pop_first() else {
                break;
            };
            self.record_completed(evicted_key);
            if !evicted.is_disposable {
                self.stats.unrecoverable_frames = self.stats.unrecoverable_frames.saturating_add(1);
                self.schedule_pli(evicted_key.0);
            }
            self.recent_nack_piggyback
                .retain(|p| (p.entry.gop_id, p.entry.frame_id) != evicted_key);
        }
    }

    fn expire_overdue_frames(&mut self, now: Instant, rtt: Duration) {
        let jitter = self.estimated_jitter();
        let deadline = Self::delivery_deadline_for_rtt_and_jitter(rtt, jitter);
        let stall_grace = rtt
            .saturating_mul(3)
            .saturating_add(jitter.saturating_mul(2))
            .max(REASSEMBLER_PLI_STALL_MIN);
        let expired_keys: Vec<(u32, u32)> = self
            .frames
            .iter()
            .filter(|(_, frame)| {
                let age = now.saturating_duration_since(frame.first_shard_at);
                if frame.is_disposable {
                    age >= deadline
                } else {
                    let quiet = now.saturating_duration_since(frame.last_shard_at);
                    (age >= deadline && quiet >= stall_grace) || age >= REASSEMBLER_PLI_HARD_CEILING
                }
            })
            .map(|(&key, _)| key)
            .collect();

        for key in expired_keys {
            let Some(frame) = self.frames.remove(&key) else {
                continue;
            };
            self.record_completed(key);
            self.recent_nack_piggyback
                .retain(|p| (p.entry.gop_id, p.entry.frame_id) != key);
            if frame.is_disposable {
                continue;
            }
            self.stats.unrecoverable_frames = self.stats.unrecoverable_frames.saturating_add(1);
            self.schedule_pli(key.0);
        }
    }

    fn collect_nack_entries_readonly(
        &self,
        now: Instant,
        rtt: Duration,
    ) -> (Vec<ShardNackEntry>, Vec<(u32, u32)>) {
        let jitter = self.estimated_jitter();
        let base_nack_grace = Self::nack_grace_for_jitter(jitter);
        let reorder_grace = self.loss_reorder_grace();
        let zero_observed_loss = self.observed_loss_rate == 0.0;
        let low_jitter = jitter < JITTER_LOW_THRESHOLD;
        let repeat_interval = Duration::from_secs_f64(
            (rtt.as_secs_f64() * 1.1).max(REASSEMBLER_NACK_MIN_REPEAT.as_secs_f64()),
        );
        let highest_seen = self.highest_seen_frame;
        let mut entries = Vec::new();
        let mut touched_frames = Vec::new();

        for (&(gop_id, frame_id), frame) in &self.frames {
            if entries.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES {
                break;
            }
            if frame.is_disposable || frame.nack_attempts >= REASSEMBLER_NACK_MAX_ATTEMPTS {
                continue;
            }
            if let Some(last_nack) = frame.last_nack_at
                && now.saturating_duration_since(last_nack) < repeat_interval
            {
                continue;
            }

            let pacing_span = frame.estimated_pacing_span();
            let frame_nack_grace = Self::nack_grace_for_jitter_and_pacing(jitter, pacing_span);
            let quiet_elapsed = now.saturating_duration_since(frame.last_shard_at);
            let elapsed_quiet = quiet_elapsed >= base_nack_grace;
            let quiet_past_reorder_and_pacing =
                quiet_elapsed >= frame_nack_grace.max(reorder_grace);
            let age = now.saturating_duration_since(frame.first_shard_at);
            let frame_aged_past_grace = age >= base_nack_grace;
            let newer_frame_seen = highest_seen.is_some_and(|highest| highest > (gop_id, frame_id));
            // The two NACK attempts are shared across blocks. While the frame is
            // still being paced, batch interior holes with later losses.
            if frame.block_count > 1
                && frame.nack_attempts == 0
                && !newer_frame_seen
                && !elapsed_quiet
            {
                // Wait at most one-way propagation, reserving the initial RTT,
                // retry interval and jitter margin before the oldest shard expires.
                let batch_until = super::nack::ShardRingBuffer::retention_for_rtt(rtt)
                    .saturating_sub(rtt + repeat_interval + base_nack_grace)
                    .min(rtt / 2);
                if age < batch_until
                    && !frame
                        .blocks
                        .iter()
                        .all(|b| b.as_ref().is_some_and(|b| b.completed || b.saw_tail_shard))
                {
                    continue;
                }
            }
            let mut emitted_for_frame = false;

            for (block_idx, block_opt) in frame.blocks.iter().enumerate() {
                if entries.len() >= RTC_MAX_FEEDBACK_NACK_ENTRIES {
                    break;
                }
                let missing_bitmap = match block_opt {
                    Some(block) => {
                        if block.completed {
                            continue;
                        }
                        let k = usize::from(block.geom.data_shards_k);
                        let needed = k.saturating_sub(block.received_count);
                        if needed == 0 {
                            continue;
                        }
                        // On a 0%-loss link where neither the tail shard nor a newer frame has
                        // arrived yet, wait for both reorder grace and estimated pacing span so
                        // cellular jitter / low-bitrate pacing never triggers false NACK storms.
                        let quiet_tail_ready =
                            if zero_observed_loss && !newer_frame_seen && !block.saw_tail_shard {
                                quiet_past_reorder_and_pacing
                            } else {
                                elapsed_quiet
                            };
                        let tail_ready = quiet_tail_ready
                            || (low_jitter && (newer_frame_seen || block.saw_tail_shard))
                            || (block.saw_tail_shard && frame_aged_past_grace);
                        if tail_ready {
                            Self::build_missing_data_bitmap_up_to(&block.shards, k, needed)
                        } else if frame_aged_past_grace {
                            // Frame is actively streaming through the token-bucket pacer: NEVER
                            // NACK unsent trailing shards past `highest_shard_idx`. Only NACK
                            // interior holes behind already-received higher shards once interior
                            // erasures exceed this block's 0-RTT FEC parity budget.
                            let highest_idx =
                                usize::from(block.highest_shard_idx.unwrap_or(0)).min(k);
                            let interior_missing = block
                                .shards
                                .iter()
                                .take(highest_idx)
                                .filter(|slot| slot.is_none())
                                .count();
                            let unrecoverable_excess =
                                interior_missing.saturating_sub(usize::from(block.parity_r));
                            if unrecoverable_excess == 0 {
                                continue;
                            }
                            Self::build_missing_data_bitmap_up_to(
                                &block.shards,
                                highest_idx,
                                unrecoverable_excess.min(needed),
                            )
                        } else {
                            continue;
                        }
                    }
                    None => {
                        let block_quiet_ready = if zero_observed_loss && !newer_frame_seen {
                            quiet_past_reorder_and_pacing
                        } else {
                            elapsed_quiet
                        };
                        if !(block_quiet_ready || (low_jitter && newer_frame_seen)) {
                            continue;
                        }
                        let Ok(geom) = compute_block_geometry(
                            frame.frame_len,
                            frame.block_count,
                            block_idx as u8,
                        ) else {
                            continue;
                        };
                        let k = usize::from(geom.data_shards_k);
                        if k == 0 || k >= 64 {
                            0
                        } else {
                            (1u64 << k) - 1
                        }
                    }
                };

                if missing_bitmap != 0 {
                    entries.push(ShardNackEntry {
                        gop_id,
                        frame_id,
                        block_idx: block_idx as u8,
                        base_shard_idx: 0,
                        missing_bitmap,
                    });
                    emitted_for_frame = true;
                }
            }

            if emitted_for_frame {
                touched_frames.push((gop_id, frame_id));
            }
        }

        (entries, touched_frames)
    }

    fn build_missing_data_bitmap_up_to<T>(
        shards: &[Option<T>],
        limit_idx: usize,
        max_bits: usize,
    ) -> u64 {
        let mut bitmap = 0u64;
        let mut selected = 0usize;
        for (idx, slot) in shards.iter().enumerate().take(limit_idx.min(64)) {
            if slot.is_none() {
                bitmap |= 1u64 << idx;
                selected += 1;
                if selected >= max_bits {
                    break;
                }
            }
        }
        bitmap
    }
}

#[cfg(test)]
mod tests {
    use vela_protocol::{
        RTC_SHARD_FLAG_RETRANSMIT, VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VideoCodec,
    };

    use super::*;
    use crate::rtc::nack::{DEFAULT_NACK_RING_MAX_BYTES, ShardRingBuffer};
    use crate::rtc::packet::{PreparedShard, shard_frame_with_fec};

    fn make_video_header(
        gop_id: u32,
        frame_id: u32,
        is_keyframe: bool,
        is_disposable: bool,
    ) -> VideoFrameHeader {
        let mut flags = 0u8;
        if is_keyframe {
            flags |= VIDEO_FLAG_KEYFRAME;
        }
        if is_disposable {
            flags |= VIDEO_FLAG_DISPOSABLE;
        }
        VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_667,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        }
    }

    fn make_payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i.wrapping_mul(31) ^ (i >> 3)) as u8))
            .collect()
    }

    fn stamp_seq(shards: &mut [PreparedShard], next_seq: &mut u32, send_ts_us: u32) {
        for shard in shards {
            shard.header.transport_seq = *next_seq;
            shard.header.send_ts_us = send_ts_us;
            *next_seq = next_seq.wrapping_add(1);
        }
    }

    #[test]
    fn in_order_and_out_of_order_assembly_roundtrip() {
        let t0 = Instant::now();
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // In-order frame
        let hdr1 = make_video_header(1, 1, true, false);
        let payload1 = make_payload(6000, 0x11);
        let mut shards1 = shard_frame_with_fec(&hdr1, &payload1, 0.0).unwrap();
        stamp_seq(&mut shards1, &mut seq, 1000);

        let mut assembled = None;
        for s in shards1 {
            assembled = reassembler.on_shard(s.header, s.payload, t0, 1500).unwrap();
        }
        let f1 = assembled.expect("in-order frame assembled");
        assert_eq!(f1.header, hdr1);
        assert_eq!(f1.payload.as_ref(), payload1.as_slice());
        assert!(!f1.recovered_by_fec);
        assert!(!f1.recovered_by_nack);

        // Out-of-order frame (reversed arrival order)
        let hdr2 = make_video_header(1, 2, false, false);
        let payload2 = make_payload(5000, 0x42);
        let mut shards2 = shard_frame_with_fec(&hdr2, &payload2, 0.0).unwrap();
        stamp_seq(&mut shards2, &mut seq, 2000);
        shards2.reverse();

        let mut assembled2 = None;
        for s in shards2 {
            assembled2 = reassembler
                .on_shard(s.header, s.payload, t0 + Duration::from_millis(1), 2500)
                .unwrap();
        }
        let f2 = assembled2.expect("out-of-order frame assembled");
        assert_eq!(f2.header, hdr2);
        assert_eq!(f2.payload.as_ref(), payload2.as_slice());
        assert!(!f2.recovered_by_fec);
        assert_eq!(reassembler.observed_loss_rate(), 0.0);
    }

    #[test]
    fn zero_rtt_fec_recovers_dropped_shard_and_deduplicates_late_shards() {
        let t0 = Instant::now();
        let mut reassembler = FrameReassembler::new();
        let mut seq = 10u32;

        let hdr = make_video_header(1, 1, false, false);
        let payload = make_payload(5000, 0x77);
        // 1% loss triggers parity_shards_r >= 1 (compatible with Stage 0 XOR and full Cauchy RS)
        let mut shards = shard_frame_with_fec(&hdr, &payload, 0.01).unwrap();
        let k = usize::from(shards[0].header.data_shards_k);
        let r = usize::from(shards[0].header.parity_shards_r);
        assert!(r >= 1, "expected FEC parity shards");
        stamp_seq(&mut shards, &mut seq, 5000);

        // Drop data shard 0 (contains VideoFrameHeader!) and feed remaining data + first parity shard
        let dropped = shards.remove(0);
        let mut assembled = None;
        let mut extra_parity = Vec::new();
        for s in shards {
            if assembled.is_some() {
                extra_parity.push(s);
                continue;
            }
            assembled = reassembler.on_shard(s.header, s.payload, t0, 5500).unwrap();
        }
        let frame = assembled.expect("0-RTT FEC should recover dropped shard 0");
        assert_eq!(frame.header, hdr);
        assert_eq!(frame.payload.as_ref(), payload.as_slice());
        assert!(frame.recovered_by_fec);
        assert!(!frame.recovered_by_nack);
        assert_eq!(reassembler.inflight_frames(), 0);
        assert_eq!(reassembler.stats().fec_recovered_frames, 1);

        // Feeding late dropped data shard + extra parity must NEVER recreate a ghost FrameAssembly!
        assert!(
            reassembler
                .on_shard(
                    dropped.header,
                    dropped.payload,
                    t0 + Duration::from_millis(5),
                    10_000
                )
                .unwrap()
                .is_none()
        );
        for extra in extra_parity {
            assert!(
                reassembler
                    .on_shard(
                        extra.header,
                        extra.payload,
                        t0 + Duration::from_millis(6),
                        11_000
                    )
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(reassembler.inflight_frames(), 0);
        assert_eq!(reassembler.stats().total_frames_assembled, 1);
        assert!(k >= 5);
    }

    #[test]
    fn selective_nack_recovers_frame_when_loss_exceeds_fec() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(80);
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 100u32;

        let hdr = make_video_header(1, 5, false, false);
        let payload = make_payload(8000, 0x33);
        // 0% loss -> R = 0, so losing 2 shards requires selective NACK
        let mut shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
        stamp_seq(&mut shards, &mut seq, 10_000);
        for s in &shards {
            ring.record_sent(s.clone(), t0);
        }

        // Drop shards 1 and 4; deliver the rest (including the last shard, triggering tail grace)
        for s in shards {
            if s.header.shard_idx == 1 || s.header.shard_idx == 4 {
                continue;
            }
            assert!(
                reassembler
                    .on_shard(s.header, s.payload, t0, 10_500)
                    .unwrap()
                    .is_none()
            );
        }

        // Feedback immediately emits selective NACK requesting ONLY missing data shards 1 and 4
        let fb = reassembler
            .poll_feedback(t0 + Duration::from_millis(1), rtt)
            .expect("urgent NACK feedback should fire immediately");
        assert!(!fb.is_pli());
        assert_eq!(fb.nack_entries.len(), 1);
        let entry = fb.nack_entries[0];
        assert_eq!(entry.gop_id, 1);
        assert_eq!(entry.frame_id, 5);
        assert_eq!(entry.base_shard_idx, 0);
        assert_eq!(entry.missing_bitmap, (1u64 << 1) | (1u64 << 4));

        // Sender retrieves exact shards from ShardRingBuffer after 1 RTT (>= 0.75*RTT in-flight
        // guard) and retransmits with RETRANSMIT flag.
        let retrans =
            ring.handle_nack_entries(&fb.nack_entries, t0 + Duration::from_millis(82), rtt);
        assert_eq!(retrans.len(), 2);

        let mut assembled = None;
        for mut s in retrans {
            s.header.transport_seq = seq;
            seq += 1;
            s.header.flags |= RTC_SHARD_FLAG_RETRANSMIT;
            assembled = reassembler
                .on_shard(
                    s.header,
                    s.payload,
                    t0 + Duration::from_millis(122),
                    132_000,
                )
                .unwrap();
        }
        let frame = assembled.expect("NACK retransmit must complete frame");
        assert_eq!(frame.header, hdr);
        assert_eq!(frame.payload.as_ref(), payload.as_slice());
        assert!(frame.recovered_by_nack);
        assert_eq!(reassembler.stats().nack_recovered_frames, 1);
    }

    #[test]
    fn complete_delta_after_total_idr_loss_needs_one_pli_without_acknowledging_the_idr() {
        let start = Instant::now();
        let rtt = Duration::from_millis(40);
        let mut seq = 1;
        let mut frame = |gop, id, key| {
            let header = make_video_header(gop, id, key, false);
            let mut shards =
                shard_frame_with_fec(&header, &make_payload(4000, id as u8), 0.01).unwrap();
            stamp_seq(&mut shards, &mut seq, 1000);
            shards
        };
        let mut rx = FrameReassembler::new();
        let deliver = |rx: &mut FrameReassembler, now, shards: Vec<PreparedShard>| {
            for shard in shards {
                rx.on_shard(shard.header, shard.payload, now, 1000).unwrap();
            }
        };
        deliver(&mut rx, start, frame(1, 1, true));
        let late_idr = frame(2, 2, true);
        deliver(&mut rx, start, frame(2, 3, false));
        let early = rx.poll_feedback(start, rtt).unwrap();
        assert!(!early.is_pli());

        // A reordered IDR must release the deferred ACK and cancel the loss timer.
        let deadline = FrameReassembler::delivery_deadline_for_rtt(rtt);
        deliver(&mut rx, start + deadline / 2, late_idr);
        let recovered = rx.poll_feedback(start + deadline, rtt).unwrap();
        assert!(!recovered.is_pli());
        assert_eq!(
            (
                recovered.highest_decoded_gop_id,
                recovered.highest_decoded_frame_id
            ),
            (2, 3)
        );

        // Drop every data and FEC shard of GOP 3's IDR. Later P frames must not
        // restart the deadline or be acknowledged as decodable.
        let _lost_idr = frame(3, 4, true);
        let now = start + deadline * 2;
        deliver(&mut rx, now, frame(3, 5, false));
        deliver(&mut rx, now + deadline / 2, frame(3, 6, false));
        let request = rx.poll_feedback(now + deadline, rtt).unwrap();
        assert!(request.is_pli());
        assert_eq!(
            (early.highest_decoded_gop_id, early.highest_decoded_frame_id),
            (1, 1)
        );
        assert_eq!(request.pli_gop_id, 3);
        assert_eq!(request.highest_decoded_gop_id, 2);
        // A late, partial reference from GOP 2 may expire after the GOP 3 PLI.
        let mut stale = frame(2, 9, false);
        stale.truncate(1);
        deliver(&mut rx, now + deadline * 2, stale);
        deliver(&mut rx, now + deadline * 2, frame(3, 7, false));
        // Wave 1A exponential-backoff PLI retry (60s retry loop) may re-request GOP 3 after
        // `>= 120ms` when GOP 4 has not yet arrived, but expired GOP 2 `stale` must NEVER
        // regress `pli_gop_id` to 2 or acknowledge un-keyframed GOP 3.
        let follow_up = rx.poll_feedback(now + deadline * 3, rtt).unwrap();
        if follow_up.is_pli() {
            assert_eq!(follow_up.pli_gop_id, 3);
        }
        assert_eq!(follow_up.highest_decoded_gop_id, 2);
        deliver(&mut rx, now + deadline * 4, frame(4, 8, true));
        let fresh = rx.poll_feedback(now + deadline * 4, rtt).unwrap();
        assert_eq!(fresh.highest_decoded_gop_id, 4);
        assert!(!fresh.is_pli());

        // Roam preserves an already completed IDR but clears partial assemblies.
        let resume = now + deadline * 5;
        rx.reset_on_roam();
        deliver(&mut rx, resume, frame(4, 9, false));
        let continued = rx.poll_feedback(resume + deadline, rtt).unwrap();
        assert!(!continued.is_pli());
        assert_eq!(continued.highest_decoded_frame_id, 9);

        let mut partial = frame(5, 10, true);
        partial.truncate(1);
        deliver(&mut rx, resume + deadline, frame(5, 11, false));
        deliver(&mut rx, resume + deadline + deadline / 2, partial);
        let in_flight = rx.poll_feedback(resume + deadline * 2, rtt).unwrap();
        assert!(!in_flight.is_pli());
        rx.reset_on_roam();
        let after_roam = resume + deadline * 3;
        assert!(rx.poll_feedback(after_roam, rtt).is_none());
        deliver(&mut rx, after_roam, frame(5, 12, false));
        let lost = rx.poll_feedback(after_roam + deadline, rtt).unwrap();
        assert!(lost.is_pli());
        assert_eq!(lost.pli_gop_id, 5);
        assert_eq!(lost.highest_decoded_gop_id, 4);
    }

    #[test]
    fn single_pli_per_gop_on_unrecoverable_timeout_and_quiet_disposable_expiry() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(80); // deadline = 260ms (clamp(3 * RTT, 260ms, 750ms))
        let deadline = FrameReassembler::delivery_deadline_for_rtt(rtt);
        assert_eq!(deadline, Duration::from_millis(260));
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Incomplete disposable frame in GOP 1 -> should expire silently with NO PLI
        let disp_hdr = make_video_header(1, 1, false, true);
        let mut disp_shards = shard_frame_with_fec(&disp_hdr, &make_payload(4000, 1), 0.0).unwrap();
        stamp_seq(&mut disp_shards, &mut seq, 1000);
        reassembler
            .on_shard(
                disp_shards[0].header,
                disp_shards[0].payload.clone(),
                t0,
                1000,
            )
            .unwrap();
        let _ = reassembler.poll_feedback(t0 + deadline + Duration::from_millis(10), rtt);
        assert_eq!(reassembler.stats().pli_requests_emitted, 0);
        assert_eq!(reassembler.stats().unrecoverable_frames, 0);
        assert_eq!(reassembler.inflight_frames(), 0);

        // Two incomplete reference frames in GOP 2 -> MUST emit PLI at most ONCE for GOP 2
        let t1 = t0 + deadline + Duration::from_millis(50);
        for frame_id in [10u32, 11u32] {
            let hdr = make_video_header(2, frame_id, false, false);
            let mut shards =
                shard_frame_with_fec(&hdr, &make_payload(4000, frame_id as u8), 0.0).unwrap();
            stamp_seq(&mut shards, &mut seq, 250_000);
            reassembler
                .on_shard(shards[0].header, shards[0].payload.clone(), t1, 250_000)
                .unwrap();
        }
        // Cross 260ms delivery deadline -> Attempt #1 PLI fires once for both failed frames
        let t_pli1 = t1 + deadline + Duration::from_millis(5);
        let fb_pli = reassembler
            .poll_feedback(t_pli1, rtt)
            .expect("PLI feedback must fire on unrecoverable reference frame timeout");
        assert!(fb_pli.is_pli());
        assert_eq!(fb_pli.pli_gop_id, 2);
        assert_eq!(reassembler.stats().pli_requests_emitted, 1);
        assert_eq!(reassembler.stats().unrecoverable_frames, 2);
        assert_eq!(reassembler.inflight_frames(), 0);
        assert!(reassembler.has_pending_pli_retry());

        // Another failing reference frame in the SAME GOP 2 must NOT cause an immediate PLI storm
        // before the exponential backoff interval (max(1.25 * 80ms, 120ms) = 120ms) elapses!
        let t_early = t_pli1 + Duration::from_millis(60);
        let fb_early = reassembler.poll_feedback(t_early, rtt);
        assert!(fb_early.is_none_or(|fb| !fb.is_pli()));
        assert_eq!(reassembler.stats().pli_requests_emitted, 1);

        // If no IDR arrives after backoff (>= 120ms), Attempt #2 PLI fires instead of freezing!
        let t_pli2 = t_pli1 + Duration::from_millis(120);
        let fb_pli2 = reassembler
            .poll_feedback(t_pli2, rtt)
            .expect("Attempt #2 PLI retry must fire after exponential backoff");
        assert!(fb_pli2.is_pli());
        assert_eq!(fb_pli2.pli_gop_id, 2);
        assert_eq!(reassembler.stats().pli_requests_emitted, 2);

        // Once GOP 3 IDR arrives (gop_id > pli_gop), PLI retries for GOP 2 stop immediately!
        let idr3 = make_video_header(3, 20, true, false);
        let mut s3 = shard_frame_with_fec(&idr3, &make_payload(4000, 20), 0.0).unwrap();
        stamp_seq(&mut s3, &mut seq, 500_000);
        let mut assembled_idr3 = None;
        for shard in s3 {
            assembled_idr3 = reassembler
                .on_shard(
                    shard.header,
                    shard.payload,
                    t_pli2 + Duration::from_millis(20),
                    500_000,
                )
                .unwrap();
        }
        assert!(assembled_idr3.is_some());
        assert!(!reassembler.has_pending_pli_retry());
        let fb_after_idr = reassembler.poll_feedback(t_pli2 + Duration::from_secs(1), rtt);
        assert!(fb_after_idr.is_none_or(|fb| !fb.is_pli()));
        assert_eq!(reassembler.stats().pli_requests_emitted, 2);
    }

    #[test]
    fn pli_exponential_backoff_caps_at_2s_and_4_attempts_and_clears_on_idr() {
        // Verify backoff formula: max(1.25 * rtt, 120ms) * 2^(attempts - 1), capped at 2s.
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(40), 1),
            Duration::from_millis(120)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(40), 2),
            Duration::from_millis(240)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(40), 3),
            Duration::from_millis(480)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(160), 1),
            Duration::from_millis(200)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(160), 2),
            Duration::from_millis(400)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(160), 3),
            Duration::from_millis(800)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(1_500), 1),
            Duration::from_millis(1_875)
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_millis(1_500), 2),
            REASSEMBLER_PLI_RETRY_MAX
        );
        assert_eq!(
            FrameReassembler::pli_retry_delay(Duration::from_secs(5), 1),
            REASSEMBLER_PLI_RETRY_MAX
        );

        let t0 = Instant::now();
        let rtt = Duration::from_millis(160); // base retry = 200ms -> 400ms -> 800ms
        let deadline = FrameReassembler::delivery_deadline_for_rtt(rtt);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        let hdr = make_video_header(4, 1, false, false);
        let mut shards = shard_frame_with_fec(&hdr, &make_payload(4000, 4), 0.0).unwrap();
        stamp_seq(&mut shards, &mut seq, 1000);
        reassembler
            .on_shard(shards[0].header, shards[0].payload.clone(), t0, 1000)
            .unwrap();

        // Attempt #1 at deadline + 5ms.
        let t1 = t0 + deadline + Duration::from_millis(5);
        let fb1 = reassembler.poll_feedback(t1, rtt).expect("PLI attempt 1");
        assert!(fb1.is_pli() && fb1.pli_gop_id == 4);
        assert_eq!(reassembler.stats().pli_requests_emitted, 1);

        // Before 200ms backoff -> suppressed.
        assert!(
            reassembler
                .poll_feedback(t1 + Duration::from_millis(199), rtt)
                .is_none()
        );
        // Attempt #2 at +200ms.
        let t2 = t1 + Duration::from_millis(200);
        let fb2 = reassembler.poll_feedback(t2, rtt).expect("PLI attempt 2");
        assert!(fb2.is_pli() && fb2.pli_gop_id == 4);
        assert_eq!(reassembler.stats().pli_requests_emitted, 2);

        // Before 400ms backoff -> suppressed.
        assert!(
            reassembler
                .poll_feedback(t2 + Duration::from_millis(399), rtt)
                .is_none()
        );
        // Attempt #3 at +400ms.
        let t3 = t2 + Duration::from_millis(400);
        let fb3 = reassembler.poll_feedback(t3, rtt).expect("PLI attempt 3");
        assert!(fb3.is_pli() && fb3.pli_gop_id == 4);
        assert_eq!(reassembler.stats().pli_requests_emitted, 3);

        // Before 800ms backoff -> suppressed.
        assert!(
            reassembler
                .poll_feedback(t3 + Duration::from_millis(799), rtt)
                .is_none()
        );
        // Attempt #4 at +800ms (final attempt).
        let t4 = t3 + Duration::from_millis(800);
        let fb4 = reassembler.poll_feedback(t4, rtt).expect("PLI attempt 4");
        assert!(fb4.is_pli() && fb4.pli_gop_id == 4);
        assert_eq!(reassembler.stats().pli_requests_emitted, 4);
        assert!(!reassembler.has_pending_pli_retry());

        // No 5th attempt even 10 seconds later or after another frame in GOP 4 expires!
        assert!(
            reassembler
                .poll_feedback(t4 + Duration::from_secs(10), rtt)
                .is_none()
        );
        assert_eq!(reassembler.stats().pli_requests_emitted, 4);
    }

    #[test]
    fn redundant_nack_piggybacking_survives_uplink_drop_and_respects_1080b_cap() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(120); // repeat_interval = 132ms
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Frame 5 loses shards 1 and 4 -> fresh NACK emitted on fb1.
        let hdr5 = make_video_header(1, 5, false, false);
        let mut shards5 = shard_frame_with_fec(&hdr5, &make_payload(8000, 0x33), 0.0).unwrap();
        stamp_seq(&mut shards5, &mut seq, 10_000);
        for s in &shards5 {
            if s.header.shard_idx == 1 || s.header.shard_idx == 4 {
                continue;
            }
            let _ = reassembler
                .on_shard(s.header, s.payload.clone(), t0, 10_000)
                .unwrap();
        }

        let t_fb1 = t0 + Duration::from_millis(2);
        let fb1 = reassembler
            .poll_feedback(t_fb1, rtt)
            .expect("fresh NACK on fb1");
        assert_eq!(fb1.nack_entries.len(), 1);
        assert_eq!(fb1.nack_entries[0].frame_id, 5);
        let expected_mask = (1u64 << 1) | (1u64 << 4);
        assert_eq!(fb1.nack_entries[0].missing_bitmap, expected_mask);
        assert!(fb1.wire_len() <= RTC_MAX_DATAGRAM_BYTES);

        // Suppose fb1 is DROPPED on the uplink! 16ms later, frame 6 arrives -> fb2 fires on TWCC
        // cadence and MUST redundantly piggyback frame 5's still-missing NACK entry!
        let t_fb2 = t_fb1 + Duration::from_millis(18);
        let hdr6 = make_video_header(1, 6, false, false);
        let mut shards6 = shard_frame_with_fec(&hdr6, &make_payload(2000, 0x44), 0.0).unwrap();
        stamp_seq(&mut shards6, &mut seq, 28_000);
        for s in shards6 {
            let _ = reassembler
                .on_shard(s.header, s.payload, t_fb2, 28_000)
                .unwrap();
        }
        let fb2 = reassembler
            .poll_feedback(t_fb2, rtt)
            .expect("cadence feedback fb2 with piggybacked NACK copy #1");
        assert_eq!(fb2.nack_entries.len(), 1);
        assert_eq!(fb2.nack_entries[0].frame_id, 5);
        assert_eq!(fb2.nack_entries[0].missing_bitmap, expected_mask);
        assert!(fb2.wire_len() <= RTC_MAX_DATAGRAM_BYTES);

        // Shard 1 arrives before fb3 -> fb3 piggybacks ONLY the still-missing shard 4!
        let t_fb3 = t_fb2 + Duration::from_millis(18);
        let mut s5_1 = shards5[1].clone();
        s5_1.header.transport_seq = seq;
        seq += 1;
        let _ = reassembler
            .on_shard(s5_1.header, s5_1.payload, t_fb3, 46_000)
            .unwrap();
        let fb3 = reassembler
            .poll_feedback(t_fb3, rtt)
            .expect("cadence feedback fb3 with piggybacked NACK copy #2");
        assert_eq!(fb3.nack_entries.len(), 1);
        assert_eq!(fb3.nack_entries[0].frame_id, 5);
        assert_eq!(fb3.nack_entries[0].missing_bitmap, 1u64 << 4);
        assert!(fb3.wire_len() <= RTC_MAX_DATAGRAM_BYTES);

        // After 2 piggyback copies, fb4 (before 1.1*RTT repeat) MUST NOT piggyback a 3rd copy!
        let t_fb4 = t_fb3 + Duration::from_millis(18);
        let hdr7 = make_video_header(1, 7, false, false);
        let mut shards7 = shard_frame_with_fec(&hdr7, &make_payload(2000, 0x55), 0.0).unwrap();
        stamp_seq(&mut shards7, &mut seq, 64_000);
        for s in shards7 {
            let _ = reassembler
                .on_shard(s.header, s.payload, t_fb4, 64_000)
                .unwrap();
        }
        let fb4 = reassembler
            .poll_feedback(t_fb4, rtt)
            .expect("cadence feedback fb4");
        assert!(
            fb4.nack_entries.is_empty(),
            "piggyback must stop after REASSEMBLER_NACK_PIGGYBACK_COPIES copies"
        );
    }

    #[test]
    fn uncommitted_prepared_feedback_preserves_nack_attempts_pli_and_twcc() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(80);
        let deadline = FrameReassembler::delivery_deadline_for_rtt(rtt);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // 1. NACK path: failed send_datagram (dropping PreparedFeedback without commit) must NOT
        //    consume nack_attempts, TWCC samples, feedback_seq, or min-spacing cooldown!
        let hdr1 = make_video_header(1, 1, false, false);
        let mut shards1 = shard_frame_with_fec(&hdr1, &make_payload(6000, 0x11), 0.0).unwrap();
        stamp_seq(&mut shards1, &mut seq, 1000);
        for s in shards1 {
            if s.header.shard_idx == 2 {
                continue;
            }
            let _ = reassembler.on_shard(s.header, s.payload, t0, 1000).unwrap();
        }

        let failed_prep = reassembler
            .prepare_feedback(t0 + Duration::from_millis(2), rtt)
            .expect("initial NACK prepared");
        assert_eq!(failed_prep.datagram.nack_entries.len(), 1);
        assert_eq!(failed_prep.datagram.feedback_seq, 1);
        let twcc_len = failed_prep.datagram.twcc_samples.len();
        assert!(twcc_len > 0);
        // Simulate local send_datagram returning Err: drop `failed_prep` without commit!
        drop(failed_prep);

        // 1ms later (< 5ms spacing): MUST retry immediately with identical feedback_seq & TWCC!
        let retry_prep = reassembler
            .prepare_feedback(t0 + Duration::from_millis(3), rtt)
            .expect("uncommitted NACK must remain immediately retryable");
        assert_eq!(retry_prep.datagram.feedback_seq, 1);
        assert_eq!(retry_prep.datagram.nack_entries.len(), 1);
        assert_eq!(retry_prep.datagram.twcc_samples.len(), twcc_len);
        assert!(reassembler.commit_feedback(retry_prep.token));

        // 2. PLI path: uncommitted PLI must NOT mark PLI emitted or advance attempts!
        let t_expire = t0 + deadline + Duration::from_millis(50);
        let failed_pli = reassembler
            .prepare_feedback(t_expire, rtt)
            .expect("initial PLI prepared");
        assert!(failed_pli.datagram.is_pli());
        assert_eq!(failed_pli.datagram.pli_gop_id, 1);
        assert_eq!(reassembler.stats().pli_requests_emitted, 0);
        let stale_token = failed_pli.token;

        // Without committing, next prepare 1ms later still prepares Attempt #1 PLI!
        let retry_pli = reassembler
            .prepare_feedback(t_expire + Duration::from_millis(1), rtt)
            .expect("uncommitted PLI must remain pending immediately");
        assert!(retry_pli.datagram.is_pli());
        assert_eq!(retry_pli.datagram.pli_gop_id, 1);
        assert!(reassembler.commit_feedback(retry_pli.token));
        assert_eq!(reassembler.stats().pli_requests_emitted, 1);

        // Stale token from the earlier prepare is safely rejected without double-incrementing!
        assert!(!reassembler.commit_feedback(stale_token));
        assert_eq!(reassembler.stats().pli_requests_emitted, 1);
    }

    #[test]
    fn obsolete_gop_purged_instantly_on_new_keyframe() {
        let t0 = Instant::now();
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Partial GOP 1 frame
        let hdr1 = make_video_header(1, 5, false, false);
        let mut s1 = shard_frame_with_fec(&hdr1, &make_payload(5000, 0x10), 0.0).unwrap();
        stamp_seq(&mut s1, &mut seq, 1000);
        reassembler
            .on_shard(s1[0].header, s1[0].payload.clone(), t0, 1000)
            .unwrap();
        assert_eq!(reassembler.inflight_frames(), 1);

        // GOP 2 keyframe arrives -> purges GOP 1 immediately
        let hdr2 = make_video_header(2, 6, true, false);
        let mut s2 = shard_frame_with_fec(&hdr2, &make_payload(5000, 0x20), 0.0).unwrap();
        stamp_seq(&mut s2, &mut seq, 2000);
        reassembler
            .on_shard(
                s2[0].header,
                s2[0].payload.clone(),
                t0 + Duration::from_millis(5),
                6000,
            )
            .unwrap();
        assert_eq!(reassembler.inflight_frames(), 1);

        // Late shard from GOP 1 is ignored
        assert!(
            reassembler
                .on_shard(
                    s1[1].header,
                    s1[1].payload.clone(),
                    t0 + Duration::from_millis(6),
                    7000
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(reassembler.inflight_frames(), 1);
    }

    #[test]
    fn sliding_window_loss_estimator_ignores_mild_reordering_and_handles_wrap() {
        let t0 = Instant::now();
        let mut tracker = LossTracker::default();

        // Start right before u32::MAX wrap boundary with mild out-of-order swaps (distance <= 4)
        let base = u32::MAX - 5;
        let order: [u32; 16] = [
            base,
            base.wrapping_add(1),
            base.wrapping_add(3),
            base.wrapping_add(4),
            base.wrapping_add(2),
            base.wrapping_add(5),
            base.wrapping_add(6), // wraps to 0
            base.wrapping_add(8), // 2
            base.wrapping_add(9), // 3
            base.wrapping_add(10),
            base.wrapping_add(7), // delayed by 3 packets across wrap!
            base.wrapping_add(11),
            base.wrapping_add(12),
            base.wrapping_add(13),
            base.wrapping_add(14),
            base.wrapping_add(15),
        ];
        for (i, seq) in order.into_iter().enumerate() {
            tracker.on_packet(seq, t0 + Duration::from_millis(i as u64));
        }
        tracker.flush_aged(t0 + Duration::from_millis(100));
        assert_eq!(
            tracker.loss_rate(),
            0.0,
            "mild UDP reordering across u32 wrap must report 0% loss"
        );

        // Now drop exactly 5 out of 100 packets (5% loss)
        let mut tracker2 = LossTracker::default();
        for seq in 0..100u32 {
            if seq == 10 || seq == 30 || seq == 50 || seq == 70 || seq == 90 {
                continue;
            }
            tracker2.on_packet(seq, t0 + Duration::from_millis(u64::from(seq)));
        }
        tracker2.flush_aged(t0 + Duration::from_millis(200));
        let rate = tracker2.loss_rate();
        assert!(
            (rate - 0.05).abs() < 0.01,
            "expected ~5% loss rate, got {rate:.4}"
        );
    }

    #[test]
    fn memory_bounds_feedback_spacing_and_roam_reset_hold() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(40);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Feed 80 distinct incomplete frames (all with 1 shard only) -> inflight must stay <= 64
        for frame_id in 1..=80u32 {
            let hdr = make_video_header(1, frame_id, false, false);
            let mut shards =
                shard_frame_with_fec(&hdr, &make_payload(4000, frame_id as u8), 0.0).unwrap();
            stamp_seq(&mut shards, &mut seq, frame_id * 1000);
            reassembler
                .on_shard(
                    shards[0].header,
                    shards[0].payload.clone(),
                    t0,
                    frame_id * 1000,
                )
                .unwrap();
        }
        assert!(reassembler.inflight_frames() <= REASSEMBLER_MAX_INFLIGHT_FRAMES);
        assert!(reassembler.completed_history_len() <= REASSEMBLER_MAX_COMPLETED_HISTORY);

        // Feedback fires with TWCC capped at 48 and NACK capped at 16
        let fb1 = reassembler
            .poll_feedback(t0 + Duration::from_millis(15), rtt)
            .expect("feedback with capped TWCC and NACK");
        assert!(fb1.twcc_samples.len() <= RTC_MAX_FEEDBACK_TWCC_SAMPLES);
        assert!(fb1.nack_entries.len() <= RTC_MAX_FEEDBACK_NACK_ENTRIES);
        assert!(fb1.wire_len() <= vela_protocol::RTC_MAX_DATAGRAM_BYTES);

        // Min spacing of 5ms suppresses immediate follow-up feedback
        assert!(
            reassembler
                .poll_feedback(t0 + Duration::from_millis(18), rtt)
                .is_none()
        );

        // Roam reset clears transient buffers & loss rate cleanly
        reassembler.reset_on_roam();
        assert_eq!(reassembler.inflight_frames(), 0);
        assert_eq!(reassembler.completed_history_len(), 0);
        assert_eq!(reassembler.observed_loss_rate(), 0.0);
    }

    #[test]
    fn high_rate_micro_burst_reordering_under_5g_jitter_reports_zero_false_loss() {
        let t0 = Instant::now();
        let mut tracker = LossTracker::default();

        // Anchor stream at seq 0, then simulate a 24-shard micro-burst paced over 4ms where
        // shards 17..24 arrive 4ms ahead of shards 1..17 due to +-2ms 5G jitter.
        tracker.on_packet(0, t0);
        for seq in 17..25u32 {
            tracker.on_packet(seq, t0 + Duration::from_micros(u64::from(seq) * 150));
        }
        for seq in 1..17u32 {
            tracker.on_packet(
                seq,
                t0 + Duration::from_millis(5) + Duration::from_micros(u64::from(seq) * 150),
            );
        }
        tracker.flush_aged(t0 + Duration::from_millis(100));
        assert_eq!(
            tracker.loss_rate(),
            0.0,
            "16-packet micro-burst reordering within 5ms must never inflate loss rate"
        );
    }

    #[test]
    fn burst_loss_ages_out_within_one_second_even_at_low_packet_rate() {
        let t0 = Instant::now();
        let mut tracker = LossTracker::default();
        // Initial burst: 40 packets with 6 drops (15% burst loss).
        for seq in 0..40u32 {
            if matches!(seq, 5 | 6 | 7 | 20 | 21 | 22) {
                continue;
            }
            tracker.on_packet(seq, t0 + Duration::from_millis(u64::from(seq) * 2));
        }
        tracker.flush_aged(t0 + Duration::from_millis(200));
        assert!(tracker.loss_rate() > 0.10);

        // Next 1.1s at low rate (only 12 clean packets, e.g. post-backoff 2 Mbps 30fps):
        // old burst MUST age out within 1s instead of lingering 2s to trip router Rule 2.
        for i in 0..12u32 {
            tracker.on_packet(
                40 + i,
                t0 + Duration::from_millis(1_150 + u64::from(i) * 20),
            );
        }
        tracker.flush_aged(t0 + Duration::from_millis(1_450));
        assert_eq!(
            tracker.loss_rate(),
            0.0,
            "old 1s+ burst drops must age out cleanly even at low packet rate"
        );
    }

    #[test]
    fn cumulative_decoded_watermark_never_evicts_older_incomplete_nack_frame() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Frame 9 completes cleanly
        let hdr9 = make_video_header(1, 9, true, false);
        let mut s9 = shard_frame_with_fec(&hdr9, &make_payload(4000, 9), 0.0).unwrap();
        stamp_seq(&mut s9, &mut seq, 1000);
        for s in s9 {
            let _ = reassembler.on_shard(s.header, s.payload, t0, 1000).unwrap();
        }

        // Frame 10 loses shard 1 and remains incomplete
        let hdr10 = make_video_header(1, 10, false, false);
        let mut s10 = shard_frame_with_fec(&hdr10, &make_payload(4000, 10), 0.0).unwrap();
        stamp_seq(&mut s10, &mut seq, 17_000);
        for s in s10 {
            if s.header.shard_idx == 1 {
                continue;
            }
            let _ = reassembler
                .on_shard(s.header, s.payload, t0 + Duration::from_millis(16), 17_000)
                .unwrap();
        }

        // Frame 11 arrives and completes BEFORE Frame 10 is recovered
        let hdr11 = make_video_header(1, 11, false, false);
        let mut s11 = shard_frame_with_fec(&hdr11, &make_payload(4000, 11), 0.0).unwrap();
        stamp_seq(&mut s11, &mut seq, 33_000);
        for s in s11 {
            let _ = reassembler
                .on_shard(s.header, s.payload, t0 + Duration::from_millis(32), 33_000)
                .unwrap();
        }

        // Feedback NACKing Frame 10 MUST clamp highest_decoded_frame_id to 9 (NOT 11)
        let fb = reassembler
            .poll_feedback(t0 + Duration::from_millis(33), rtt)
            .expect("feedback with NACK for frame 10");
        assert_eq!(fb.highest_decoded_gop_id, 1);
        assert_eq!(fb.highest_decoded_frame_id, 9);
        assert_eq!(fb.nack_entries.len(), 1);
        assert_eq!(fb.nack_entries[0].frame_id, 10);
    }

    #[test]
    fn five_g_50ms_radio_stall_does_not_trigger_false_nack_storm_or_false_pli() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // Warm up jitter tracker with a realistic 5G 50ms radio stall on frame 1
        let hdr1 = make_video_header(1, 1, true, false);
        let mut s1 = shard_frame_with_fec(&hdr1, &make_payload(6000, 1), 0.01).unwrap();
        stamp_seq(&mut s1, &mut seq, 10_000);
        let split = s1.len() / 2;
        for s in &s1[..split] {
            let _ = reassembler
                .on_shard(s.header, s.payload.clone(), t0, 10_000)
                .unwrap();
        }
        // Remaining shards delayed 50ms by 5G radio scheduling pause
        for s in &s1[split..] {
            let _ = reassembler
                .on_shard(
                    s.header,
                    s.payload.clone(),
                    t0 + Duration::from_millis(50),
                    60_000,
                )
                .unwrap();
        }
        let jitter = reassembler.estimated_jitter();
        assert!(
            jitter >= Duration::from_millis(25),
            "5G 50ms stall must elevate estimated jitter, got {jitter:?}"
        );
        let grace = FrameReassembler::nack_grace_for_jitter(jitter);
        assert!(
            grace >= Duration::from_millis(60),
            "5G adaptive NACK grace must absorb 50ms radio stall, got {grace:?}"
        );

        // Frame 2 is split by another 50ms stall; polling at +15ms and +45ms MUST emit ZERO NACKs and ZERO PLIs!
        let t2 = t0 + Duration::from_millis(80);
        let hdr2 = make_video_header(1, 2, false, false);
        let payload2 = make_payload(8000, 2);
        let mut s2 = shard_frame_with_fec(&hdr2, &payload2, 0.01).unwrap();
        stamp_seq(&mut s2, &mut seq, 90_000);
        let split2 = s2.len() / 2;
        for s in &s2[..split2] {
            assert!(
                reassembler
                    .on_shard(s.header, s.payload.clone(), t2, 90_000)
                    .unwrap()
                    .is_none()
            );
        }
        for poll_ms in [15u64, 35, 48] {
            if let Some(fb) = reassembler.poll_feedback(t2 + Duration::from_millis(poll_ms), rtt) {
                assert!(
                    fb.nack_entries.is_empty(),
                    "must not emit false NACK at +{poll_ms}ms during 50ms 5G stall"
                );
                assert!(!fb.is_pli(), "must not emit false PLI during 50ms 5G stall");
            }
        }
        // Stalled half arrives at +50ms -> completes cleanly with zero NACKs and zero false loss!
        let mut assembled = None;
        for s in &s2[split2..] {
            if let Some(f) = reassembler
                .on_shard(
                    s.header,
                    s.payload.clone(),
                    t2 + Duration::from_millis(50),
                    140_000,
                )
                .unwrap()
            {
                assembled = Some(f);
            }
        }
        let frame2 = assembled.expect("frame 2 must assemble cleanly after 50ms 5G stall");
        assert_eq!(frame2.payload.as_ref(), payload2.as_slice());
        assert_eq!(reassembler.stats().pli_requests_emitted, 0);
        assert_eq!(reassembler.stats().unrecoverable_frames, 0);
        assert_eq!(reassembler.observed_loss_rate(), 0.0);
    }

    #[test]
    fn nack_bitmap_requests_only_needed_shards_even_on_retry_and_respects_1_1_rtt_cooldown() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(100);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // K >= 5, R >= 2 (1% loss): drop 3 data shards (0, 1, 2) while keeping parity shards,
        // so received_count = K - 1 -> only 1 shard is needed to complete the block!
        let hdr = make_video_header(1, 5, false, false);
        let mut shards = shard_frame_with_fec(&hdr, &make_payload(6000, 5), 0.01).unwrap();
        let k = usize::from(shards[0].header.data_shards_k);
        let r = usize::from(shards[0].header.parity_shards_r);
        assert!(r >= 2 && k >= 5);
        stamp_seq(&mut shards, &mut seq, 1000);

        // Drop r + 1 data shards (indices 0..=r), keep remaining data + all r parity shards
        // => received_count == k - 1 (ONLY 1 shard needed, NOT r+1 shards!)
        for s in shards {
            if usize::from(s.header.shard_idx) <= r {
                continue;
            }
            assert!(
                reassembler
                    .on_shard(s.header, s.payload, t0, 1000)
                    .unwrap()
                    .is_none()
            );
        }

        // First NACK: must request ONLY 1 bit (needed = K - (K - 1) = 1), NOT r+1 bits!
        let fb1 = reassembler
            .poll_feedback(t0 + Duration::from_millis(30), rtt)
            .expect("first NACK");
        assert_eq!(fb1.nack_entries.len(), 1);
        assert_eq!(fb1.nack_entries[0].missing_bitmap.count_ones(), 1);

        // Before 1.1 * RTT (110ms) elapses (at +100ms): MUST NOT repeat NACK!
        let fb_early = reassembler.poll_feedback(t0 + Duration::from_millis(130), rtt);
        assert!(fb_early.is_none_or(|fb| fb.nack_entries.is_empty()));

        // After 1.1 * RTT (at +145ms): retry NACK STILL requests ONLY 1 bit (needed = 1)!
        let fb2 = reassembler
            .poll_feedback(t0 + Duration::from_millis(145), rtt)
            .expect("retry NACK after 1.1*RTT");
        assert_eq!(fb2.nack_entries.len(), 1);
        assert_eq!(fb2.nack_entries[0].missing_bitmap.count_ones(), 1);
    }

    #[test]
    fn paced_idr_recovers_late_loss_even_if_its_first_retransmission_is_lost() {
        // Cold RTC handoff at 240ms RTT, before feedback has enabled FEC.
        let start = Instant::now();
        let rtt = Duration::from_millis(240);
        let mut rx = FrameReassembler::new();
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        let hdr = make_video_header(5, 0, true, false);
        let payload = make_payload(120_000, 0x5a);
        let shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
        let late = &shards[shards.len() - 6].header;
        let late_key = (late.block_idx, late.shard_idx);
        let mut arrivals = VecDeque::new();
        let mut seq = 1;
        // ~25 Mbps pacing: the second erasure only becomes visible after
        // the first interior gap becomes eligible for a NACK.
        for (idx, mut shard) in shards.into_iter().enumerate() {
            let delay = Duration::from_micros(idx as u64 * 340);
            shard.header.transport_seq = seq;
            seq += 1;
            shard.header.send_ts_us = delay.as_micros() as u32;
            ring.record_sent(shard.clone(), start + delay);
            if idx != 5 && (shard.header.block_idx, shard.header.shard_idx) != late_key {
                arrivals.push_back((start + delay + rtt / 2, shard));
            }
        }
        let mut lost_retry = false;
        let mut retransmits = 0;
        for ms in 120..1_000 {
            let now = start + Duration::from_millis(ms);
            while arrivals.front().is_some_and(|(at, _)| *at <= now) {
                let (_, shard) = arrivals.pop_front().unwrap();
                if let Some(frame) = rx
                    .on_shard(shard.header, shard.payload, now, ms as u32 * 1000)
                    .unwrap()
                {
                    assert!(lost_retry);
                    assert_eq!(retransmits, 3, "only the lost retransmit needs a retry");
                    assert_eq!(frame.payload.as_ref(), payload.as_slice());
                    return;
                }
            }
            if let Some(fb) = rx.poll_feedback(now, rtt) {
                for mut shard in ring.handle_nack_entries(&fb.nack_entries, now + rtt / 2, rtt) {
                    let key = (shard.header.block_idx, shard.header.shard_idx);
                    retransmits += 1;
                    if key == late_key && !lost_retry {
                        lost_retry = true;
                        continue;
                    }
                    shard.header.transport_seq = seq;
                    seq += 1;
                    shard.header.flags |= RTC_SHARD_FLAG_RETRANSMIT;
                    shard.header.send_ts_us = (ms as u32 + 120) * 1000;
                    arrivals.push_back((now + rtt, shard));
                }
            }
        }
        panic!("lost the entire GOP anchor: {:?}", rx.stats());
    }

    #[test]
    fn actively_paced_large_idr_never_triggers_phantom_nack_or_260ms_pli_murder() {
        // Reproduce live 13:52:07..34 regression: a 110 KB Retina IDR paced smoothly at 2.5 Mbps
        // (~3.5ms/shard = ~380ms total) over a 40ms 5G link must NEVER emit phantom NACKs at
        // +65ms or get murdered by the 260ms PLI deadline while shards are actively arriving!
        let t0 = Instant::now();
        let rtt = Duration::from_millis(40);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        let payload = make_payload(110_000, 42);
        let hdr = make_video_header(2, 10, true, false);
        let mut shards = shard_frame_with_fec(&hdr, &payload, 0.02).unwrap();
        assert!(shards.len() >= 100, "110 KB IDR must span >= 100 shards");
        for (i, s) in shards.iter_mut().enumerate() {
            s.header.transport_seq = seq;
            seq = seq.wrapping_add(1);
            s.header.send_ts_us = (i as u32) * 3_500;
        }

        let mut assembled = None;
        for (i, s) in shards.into_iter().enumerate() {
            let now = t0 + Duration::from_micros((i as u64) * 3_500);
            let recv_ts_us = 20_000 + (i as u32) * 3_500;
            if let Some(frame) = reassembler
                .on_shard(s.header, s.payload, now, recv_ts_us)
                .unwrap()
            {
                assembled = Some(frame);
                break;
            }
            if let Some(fb) = reassembler.poll_feedback(now, rtt) {
                assert!(
                    fb.nack_entries.is_empty(),
                    "actively streaming IDR must emit ZERO phantom NACKs at shard {i} (+{}ms)",
                    now.saturating_duration_since(t0).as_millis()
                );
                assert!(
                    !fb.is_pli(),
                    "actively streaming IDR must NEVER be murdered by PLI at shard {i} (+{}ms)",
                    now.saturating_duration_since(t0).as_millis()
                );
            }
        }
        let frame = assembled.expect("110 KB paced IDR must complete cleanly over ~380ms");
        assert_eq!(frame.payload.as_ref(), payload.as_slice());
        assert_eq!(reassembler.stats().pli_requests_emitted, 0);
        assert_eq!(reassembler.stats().unrecoverable_frames, 0);
    }

    #[test]
    fn zero_loss_low_bitrate_paced_frame_with_35ms_jitter_emits_zero_false_nacks() {
        // Reproduce live 2026-12-20 04:49..04:50Z `rtx=127..447` at `rtc(loss=0.0%)`:
        // A low-bitrate (~2 Mbps) multi-shard 3D frame paused 35ms mid-frame by cellular scheduling
        // must NOT emit premature `elapsed_quiet` tail-NACKs at +26ms while observed loss is 0%.
        let t0 = Instant::now();
        let rtt = Duration::from_millis(30);
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        let payload = make_payload(18_000, 0x5A);
        let hdr = make_video_header(1, 20, false, false);
        let mut shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
        assert!(shards.len() >= 16);
        for (i, s) in shards.iter_mut().enumerate() {
            s.header.transport_seq = seq;
            seq = seq.wrapping_add(1);
            // 2.16 Mbps pacing: ~4ms per shard -> 16 shards span ~64ms.
            s.header.send_ts_us = (i as u32) * 4_000;
        }

        // First 10 shards arrive smoothly over 36ms.
        let split = 10;
        for (i, s) in shards[..split].iter().enumerate() {
            let now = t0 + Duration::from_millis((i as u64) * 4);
            assert!(
                reassembler
                    .on_shard(
                        s.header,
                        s.payload.clone(),
                        now,
                        15_000 + (i as u32) * 4_000
                    )
                    .unwrap()
                    .is_none()
            );
        }
        let last_arrived = t0 + Duration::from_millis(((split - 1) as u64) * 4);

        // Cellular scheduling pauses 32ms before delivering the remaining shards.
        // Polling at +26ms and +30ms quiet MUST emit ZERO false NACKs!
        for quiet_ms in [26u64, 30] {
            if let Some(fb) =
                reassembler.poll_feedback(last_arrived + Duration::from_millis(quiet_ms), rtt)
            {
                assert!(
                    fb.nack_entries.is_empty(),
                    "0%-loss paced frame must not emit false NACK after {quiet_ms}ms cellular gap"
                );
            }
        }

        // Remaining shards arrive at +32ms -> frame completes cleanly with 0 NACKs and 0% loss.
        let mut assembled = None;
        for (j, s) in shards[split..].iter().enumerate() {
            let now = last_arrived + Duration::from_millis(32 + (j as u64) * 4);
            if let Some(f) = reassembler
                .on_shard(
                    s.header,
                    s.payload.clone(),
                    now,
                    15_000 + ((split + j) as u32) * 4_000 + 32_000,
                )
                .unwrap()
            {
                assembled = Some(f);
            }
        }
        let frame = assembled.expect("paced frame must assemble cleanly after 32ms gap");
        assert_eq!(frame.payload.as_ref(), payload.as_slice());
        assert_eq!(reassembler.observed_loss_rate(), 0.0);

        // Genuine tail drop (shards never arrive past reorder + pacing grace) MUST still trigger NACK!
        let t_drop = t0 + Duration::from_millis(300);
        let hdr2 = make_video_header(1, 21, false, false);
        let mut shards2 = shard_frame_with_fec(&hdr2, &make_payload(8_000, 0x6B), 0.0).unwrap();
        for (i, s) in shards2.iter_mut().enumerate() {
            s.header.transport_seq = seq;
            seq = seq.wrapping_add(1);
            s.header.send_ts_us = 300_000 + (i as u32) * 4_000;
        }
        // Deliver only first half; drop the tail shards permanently.
        for (i, s) in shards2[..shards2.len() / 2].iter().enumerate() {
            let _ = reassembler
                .on_shard(
                    s.header,
                    s.payload.clone(),
                    t_drop + Duration::from_millis((i as u64) * 4),
                    315_000 + (i as u32) * 4_000,
                )
                .unwrap();
        }
        let fb_real_tail_loss = reassembler
            .poll_feedback(t_drop + Duration::from_millis(140), rtt)
            .expect("genuine tail drop must still emit NACK once pacing+reorder grace expires");
        assert_eq!(fb_real_tail_loss.nack_entries.len(), 1);
        assert_eq!(fb_real_tail_loss.nack_entries[0].frame_id, 21);
    }

    #[test]
    fn loss_tracker_gilbert_elliott_estimator_tracks_correlated_burst_runs() {
        let t0 = Instant::now();
        let mut tracker = LossTracker::default();
        // Send 200 packets with 3 distinct correlated bursts of exact length 6:
        // [20..26], [80..86], [140..146].
        for seq in 0..200u32 {
            if (20..26).contains(&seq) || (80..86).contains(&seq) || (140..146).contains(&seq) {
                continue;
            }
            tracker.on_packet(seq, t0 + Duration::from_millis(u64::from(seq) * 2));
        }
        tracker.flush_aged(t0 + Duration::from_millis(500));
        let ge = tracker.gilbert_elliott_estimate();
        assert!(
            (ge.mean_burst_len - 6.0).abs() < 0.1,
            "expected mean_burst_len == 6.0, got {:.2}",
            ge.mean_burst_len
        );
        assert!(
            (ge.p_bg - (1.0 / 6.0)).abs() < 0.01,
            "expected p_bg == 1/6, got {:.4}",
            ge.p_bg
        );
        assert!(
            ge.p_gb > 0.0 && ge.p_gb < 0.05,
            "expected positive p_gb matching ~9% loss, got {:.4}",
            ge.p_gb
        );
    }

    #[test]
    fn fast_pli_triggers_after_1_25_rtt_when_interior_hole_exceeds_parity_plus_2() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(80); // 1.25 * RTT = 100ms, normal PLI deadline = 260ms
        let mut reassembler = FrameReassembler::new();
        let mut seq = 1u32;

        // 16 KB reference P-frame at 0% loss (R=0, K=16). Drop 4 interior shards (2,3,4,5 ->
        // interior_missing = 4 > parity_r + 2 = 2) while delivering shard 0, 1, and 6..16.
        let hdr = make_video_header(2, 10, false, false);
        let mut shards = shard_frame_with_fec(&hdr, &make_payload(16_000, 0x7E), 0.0).unwrap();
        stamp_seq(&mut shards, &mut seq, 1000);
        for s in shards {
            if (2..6).contains(&s.header.shard_idx) {
                continue;
            }
            let _ = reassembler.on_shard(s.header, s.payload, t0, 1000).unwrap();
        }

        // 1st NACK fires immediately at +2ms.
        let t_nack = t0 + Duration::from_millis(2);
        let fb1 = reassembler.poll_feedback(t_nack, rtt).expect("1st NACK");
        assert!(!fb1.is_pli());
        assert_eq!(fb1.nack_entries.len(), 1);

        // Before 1.85 * RTT (+140ms after 1st NACK): Fast-PLI must NOT fire yet (gives 1st NACK
        // retransmits room to arrive and heal correlated bursts without spurious IDR storms).
        let fb_before = reassembler.poll_feedback(t_nack + Duration::from_millis(140), rtt);
        assert!(fb_before.is_none_or(|fb| !fb.is_pli()));

        // At 1.85 * RTT (+155ms after 1st NACK, well before 260ms normal PLI deadline!):
        // Fast-PLI MUST fire immediately!
        let fb_fast_pli = reassembler
            .poll_feedback(t_nack + Duration::from_millis(155), rtt)
            .expect("Fast-PLI must trigger at 1.85*RTT instead of waiting 260-1200ms");
        assert!(fb_fast_pli.is_pli());
        assert_eq!(fb_fast_pli.pli_gop_id, 2);
    }

    #[test]
    fn poll_feedback_retains_twcc_buf_capacity_across_cycles() {
        let mut reassembler = FrameReassembler::new();
        let initial_cap = reassembler.twcc_buf.capacity();
        assert!(
            initial_cap >= RTC_MAX_FEEDBACK_TWCC_SAMPLES,
            "twcc_buf should be pre-allocated with at least {RTC_MAX_FEEDBACK_TWCC_SAMPLES} slots"
        );

        let t0 = Instant::now();
        let rtt = Duration::from_millis(20);
        let mut seq = 1u32;

        for cycle in 0..4u32 {
            let hdr = make_video_header(1, cycle + 1, cycle == 0, false);
            let payload = make_payload(4_000, cycle as u8 + 1);
            let mut shards = shard_frame_with_fec(&hdr, &payload, 0.0).unwrap();
            let cycle_t = t0 + Duration::from_millis(u64::from(cycle) * 25);
            for (i, s) in shards.iter_mut().enumerate() {
                s.header.transport_seq = seq;
                seq = seq.wrapping_add(1);
                s.header.send_ts_us = cycle * 25_000 + (i as u32) * 100;
                let _ = reassembler
                    .on_shard(
                        s.header,
                        s.payload.clone(),
                        cycle_t + Duration::from_micros(u64::from(i as u32) * 100),
                        cycle * 25_000 + (i as u32) * 100 + 5_000,
                    )
                    .unwrap();
            }

            let fb = reassembler
                .poll_feedback(cycle_t + Duration::from_millis(20), rtt)
                .expect("feedback due each cycle");
            assert!(!fb.twcc_samples.is_empty());
            assert!(reassembler.twcc_buf.is_empty());
            assert!(
                reassembler.twcc_buf.capacity() >= initial_cap,
                "twcc_buf capacity must be retained after drain (cycle {cycle}: cap={}, initial={initial_cap})",
                reassembler.twcc_buf.capacity()
            );
        }
    }
}
