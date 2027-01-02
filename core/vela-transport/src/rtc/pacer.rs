//! True wire-rate byte token-bucket shard pacer.
//!
//! Paces ALL video shards (tiny P-frames, multi-shard P-frames, IDR keyframes, and FEC parity)
//! strictly through a single byte token bucket bounded to a `2..=6` datagram adaptive micro-burst
//! ceiling (`2` datagrams on constrained `<= 8 Mbps` links, scaling smoothly with a `2.0ms` horizon
//! up to `6` datagrams at `>= 26 Mbps` so OS timer coalescing never starves high-bitrate WAN streams).
//! Urgent NACK retransmits jump ahead of queued video shards while sharing the wire
//! budget, and unsent disposable frames are evicted cleanly whenever queued wire delay exceeds
//! [`PACER_DISPOSABLE_MAX_QUEUE_DELAY`] (`25ms`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use vela_protocol::{RTC_MAX_DATAGRAM_BYTES, VideoShardHeader};

use super::packet::PreparedShard;

/// Minimum inter-shard spacing for tiny FEC-protected frames (`count <= 5`) so `quinn`/`noq-proto`
/// never coalesces data and parity datagrams into the same 1200 B UDP packet (which would turn a
/// single UDP drop into an unrecoverable double erasure).
pub const PACER_FEC_MIN_SHARD_SPACING: Duration = Duration::from_millis(2);
/// Pacing headroom multiplier on high-bandwidth (`>= 12 Mbps`) links.
pub const PACER_RATE_MULTIPLIER: f64 = 1.25;
/// Tighter wire-pacing headroom multiplier (`1.08x`) on constrained WAN/5G links (`<= 10 Mbps`)
/// so `(media + FEC) * multiplier` never stacks into a policer-blasting burst.
pub const PACER_CONSTRAINED_RATE_MULTIPLIER: f64 = 1.08;
pub const PACER_CONSTRAINED_LOW_KBPS: u32 = 10_000;
pub const PACER_CONSTRAINED_THRESHOLD_KBPS: u32 = 12_000;
pub const PACER_UNCONSTRAINED_HIGH_KBPS: u32 = 18_000;
/// Minimum target bitrate fed into the pacer (`800 kbps`) so `pacer_drain_cap` actually drains
/// when `acked_receive_kbps < 2 Mbps`.
pub const PACER_MIN_BITRATE_KBPS: u32 = 800;
/// Hard floor for pacing rate in bps (`800_000 bps`).
pub const PACER_MIN_PACING_RATE_BPS: u64 = 800_000;
/// Maximum share of wire pacing budget allocated to urgent NACK retransmits (`20%`), aligned
/// strictly with `rate_control`'s `20%` RTX budget reserve so retransmits can never multiply wire rate.
pub const PACER_RETRANSMIT_MAX_SHARE: f64 = 0.20;

/// Smooth, monotonic pacing headroom multiplier:
/// - `<= 10 Mbps`: `1.08x` (constrained WAN/5G/policer safety)
/// - `10..=18 Mbps`: linear ramp `1.08x -> 1.25x` (zero discontinuous burst cliff at `12 Mbps`)
/// - `>= 18 Mbps`: `1.25x` (unconstrained high-bandwidth links)
pub fn effective_rate_multiplier(target_bitrate_kbps: u32) -> f64 {
    if target_bitrate_kbps <= PACER_CONSTRAINED_LOW_KBPS {
        PACER_CONSTRAINED_RATE_MULTIPLIER
    } else if target_bitrate_kbps >= PACER_UNCONSTRAINED_HIGH_KBPS {
        PACER_RATE_MULTIPLIER
    } else {
        let frac = f64::from(target_bitrate_kbps - PACER_CONSTRAINED_LOW_KBPS)
            / f64::from(PACER_UNCONSTRAINED_HIGH_KBPS - PACER_CONSTRAINED_LOW_KBPS);
        PACER_CONSTRAINED_RATE_MULTIPLIER
            + frac * (PACER_RATE_MULTIPLIER - PACER_CONSTRAINED_RATE_MULTIPLIER)
    }
}
pub const PACER_MAX_QUEUE_SHARDS: usize = 2048;
/// Maximum queued wire delay (`25ms`) before unsent disposable frames are evicted to keep
/// interactive latency tight without ever shredding in-flight or mid-GOP reference frames.
pub const PACER_DISPOSABLE_MAX_QUEUE_DELAY: Duration = Duration::from_millis(25);
/// Single-frame serialization grace (`60ms`) subtracted from total wire delay when computing
/// capture-ingress backpressure: prevents a single 70–90 KiB IDR or transient VBV P-frame on a
/// healthy low-utilization link from triggering false capture frame skips, while still engaging
/// immediately on giant low-bitrate IDRs (`> 98ms` total) or multi-frame backlog (`> 38ms` waiting).
pub const PACER_INGRESS_SINGLE_FRAME_GRACE_MS: u32 = 60;

const PACER_MAX_URGENT_SHARDS: usize = PACER_MAX_QUEUE_SHARDS / 2;
const PACER_BURST_HORIZON_SECS: f64 = 0.0020; // 2.0ms adaptive burst horizon on <= 15 Mbps links
const PACER_HIGH_BW_BURST_HORIZON_SECS: f64 = 0.0040; // 4.0ms burst horizon above 15 Mbps
const PACER_HIGH_BW_BURST_THRESHOLD_KBPS: u32 = 15_000;
const PACER_MIN_BURST_BYTES: f64 = (2 * RTC_MAX_DATAGRAM_BYTES) as f64;
const PACER_BASE_MAX_BURST_BYTES: f64 = (6 * RTC_MAX_DATAGRAM_BYTES) as f64;
const PACER_DYNAMIC_MAX_BURST_CEILING_BYTES: f64 = (32 * RTC_MAX_DATAGRAM_BYTES) as f64;
/// Allow burst NACK retransmissions (up to 6 shards) to leave immediately in one burst so
/// correlated Gilbert-Elliott drops (B=3..6) heal within 1 RTT instead of stalling in urgent_queue
/// until Fast-PLI fires a 100 KiB IDR.
const PACER_RETRANSMIT_MAX_BURST_BYTES: f64 = (6 * RTC_MAX_DATAGRAM_BYTES) as f64;
const TOKEN_EPSILON: f64 = 1e-6;

#[derive(Debug, Clone)]
pub struct PacedItem {
    pub shard: PreparedShard,
    pub is_retransmit: bool,
}

#[derive(Debug, Clone)]
struct QueuedNormalShard {
    shard: PreparedShard,
    wire_bytes: usize,
    release_at: Instant,
}

#[derive(Debug, Clone)]
struct QueuedUrgentShard {
    shard: PreparedShard,
    wire_bytes: usize,
}

pub struct FramePacer {
    target_bitrate_kbps: u32,
    pacing_rate_bps: u64,
    urgent_queue: VecDeque<QueuedUrgentShard>,
    normal_queue: VecDeque<QueuedNormalShard>,
    queued_normal_bytes: usize,
    queued_disposable_shards: usize,
    in_progress_normal_frame: Option<(u32, u32)>,
    tokens_bytes: f64,
    retransmit_tokens_bytes: f64,
    last_refill: Instant,
    latest_gop_id: Option<u32>,
    min_normal_gop_id: Option<u32>,
    min_retransmit_gop_id: Option<u32>,
    dropped_overflow_shards: u64,
    overflow_needs_idr: bool,
}

impl FramePacer {
    pub fn new(initial_target_bitrate_kbps: u32, now: Instant) -> Self {
        let mut pacer = Self {
            target_bitrate_kbps: initial_target_bitrate_kbps.max(PACER_MIN_BITRATE_KBPS),
            pacing_rate_bps: 0,
            urgent_queue: VecDeque::new(),
            normal_queue: VecDeque::new(),
            queued_normal_bytes: 0,
            queued_disposable_shards: 0,
            in_progress_normal_frame: None,
            tokens_bytes: 0.0,
            retransmit_tokens_bytes: PACER_RETRANSMIT_MAX_BURST_BYTES,
            last_refill: now,
            latest_gop_id: None,
            min_normal_gop_id: None,
            min_retransmit_gop_id: None,
            dropped_overflow_shards: 0,
            overflow_needs_idr: false,
        };
        pacer.set_target_bitrate_kbps(initial_target_bitrate_kbps);
        pacer.tokens_bytes = pacer.max_burst_bytes();
        pacer
    }

    pub fn set_target_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        let clamped = bitrate_kbps.max(PACER_MIN_BITRATE_KBPS);
        self.target_bitrate_kbps = clamped;
        let mult = effective_rate_multiplier(clamped);
        self.pacing_rate_bps =
            (((f64::from(clamped) * 1000.0) * mult).round() as u64).max(PACER_MIN_PACING_RATE_BPS);
        self.tokens_bytes = self.tokens_bytes.min(self.max_burst_bytes());
    }

    /// Sets the exact wire pacing rate in kbps directly (no extra `effective_rate_multiplier`
    /// stacking) for byte-conservation Layer-2 pacing where `B_pacer_wire * phase_gain` already
    /// accounts for FEC, headers, RTX, and BBR-Media pacing gain.
    pub fn set_exact_wire_pacing_kbps(&mut self, wire_kbps: u32) {
        let clamped = wire_kbps.max(PACER_MIN_BITRATE_KBPS);
        self.target_bitrate_kbps = clamped;
        self.pacing_rate_bps =
            (u64::from(clamped).saturating_mul(1_000)).max(PACER_MIN_PACING_RATE_BPS);
        self.tokens_bytes = self.tokens_bytes.min(self.max_burst_bytes());
    }

    pub fn pacing_rate_bps(&self) -> u64 {
        self.pacing_rate_bps
    }

    /// Adaptive burst ceiling:
    /// - `<= 15 Mbps` (incl. constrained `<= 10 Mbps` links): tight `2..=6 * MTU` (`2ms` horizon).
    /// - `> 15 Mbps`: scales dynamically `max(6 * MTU, min(32 * MTU, rate_bps * 0.004 / 8))` so
    ///   OS timer coalescing never starves high-bitrate streams.
    pub fn max_burst_bytes(&self) -> f64 {
        if self.target_bitrate_kbps > PACER_HIGH_BW_BURST_THRESHOLD_KBPS {
            (self.bytes_per_sec() * PACER_HIGH_BW_BURST_HORIZON_SECS).clamp(
                PACER_BASE_MAX_BURST_BYTES,
                PACER_DYNAMIC_MAX_BURST_CEILING_BYTES,
            )
        } else {
            (self.bytes_per_sec() * PACER_BURST_HORIZON_SECS)
                .clamp(PACER_MIN_BURST_BYTES, PACER_BASE_MAX_BURST_BYTES)
        }
    }

    pub fn queued_normal_delay(&self) -> Duration {
        if self.queued_normal_bytes == 0 {
            return Duration::ZERO;
        }
        let secs = (self.queued_normal_bytes as f64) / self.bytes_per_sec().max(1.0);
        if !secs.is_finite() || secs <= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(secs.min(60.0))
        }
    }

    pub fn queued_normal_delay_ms(&self) -> u32 {
        self.queued_normal_delay().as_millis().min(u32::MAX as u128) as u32
    }

    /// True queueing backlog delay (ms) for host capture-ingress backpressure:
    /// separates single-frame serialization time (the front-most frame currently draining, up to
    /// [`PACER_INGRESS_SINGLE_FRAME_GRACE_MS`] = `60ms`) from genuine multi-frame backlog queued
    /// behind it.
    ///
    /// - Single `85 KiB` IDR draining at `9.5–11.8 Mbps` (`58–72ms` total, `0` waiting frames):
    ///   `max(0, 72 - 60) = 12ms <= 38ms` -> **0 false capture skips** at 12% link utilization.
    /// - Active `3.5–4.1 Mbps` 60fps gameplay with a transient `24 KiB` VBV P-frame (`56ms`) +
    ///   1 normal P-frame (`16ms` waiting): `max(16, 56 - 60) = 16ms <= 38ms` -> **0 false skips**.
    /// - Sustained encoder overshoot stacking multiple frames behind the head frame (`waiting > 38ms`),
    ///   OR a giant `120 KiB` IDR on a `3.0 Mbps` link (`320ms` total -> `320 - 60 = 260ms > 38ms`):
    ///   engages ingress backpressure immediately so latency stays bounded.
    pub fn ingress_backlog_delay_ms(&self) -> u32 {
        if self.queued_normal_bytes == 0 {
            return 0;
        }
        let total_ms = self.queued_normal_delay_ms();
        let Some(head) = self.normal_queue.front() else {
            return total_ms;
        };
        let head_id = (head.shard.header.gop_id, head.shard.header.frame_id);
        let head_bytes: usize = self
            .normal_queue
            .iter()
            .take_while(|q| (q.shard.header.gop_id, q.shard.header.frame_id) == head_id)
            .map(|q| q.wire_bytes)
            .sum();
        let waiting_bytes = self.queued_normal_bytes.saturating_sub(head_bytes);
        let waiting_ms = if waiting_bytes == 0 {
            0
        } else {
            let secs = (waiting_bytes as f64) / self.bytes_per_sec().max(1.0);
            if !secs.is_finite() || secs <= 0.0 {
                0
            } else {
                Duration::from_secs_f64(secs.min(60.0))
                    .as_millis()
                    .min(u32::MAX as u128) as u32
            }
        };
        waiting_ms.max(total_ms.saturating_sub(PACER_INGRESS_SINGLE_FRAME_GRACE_MS))
    }

    pub fn urgent_len(&self) -> usize {
        self.urgent_queue.len()
    }

    pub fn normal_len(&self) -> usize {
        self.normal_queue.len()
    }

    pub fn dropped_overflow_shards(&self) -> u64 {
        self.dropped_overflow_shards
    }

    /// Returns `true` if a `normal_queue` overflow fenced an obsolete GOP and requires a fresh IDR.
    pub fn needs_idr(&self) -> bool {
        self.overflow_needs_idr
    }

    /// Consumes and returns whether a `normal_queue` GOP-fenced overflow requires an immediate IDR.
    pub fn take_needs_idr(&mut self) -> bool {
        std::mem::take(&mut self.overflow_needs_idr)
    }

    /// Returns `true` iff any shard of a keyframe belonging to `gop_id` is still queued in `normal_queue`.
    pub fn has_pending_keyframe_for_gop(&self, gop_id: u32) -> bool {
        self.normal_queue
            .iter()
            .any(|q| q.shard.header.gop_id == gop_id && q.shard.header.is_keyframe())
    }

    /// Returns `true` iff the front of `normal_queue` is currently draining a keyframe for `gop_id`.
    pub fn is_draining_keyframe_for_gop(&self, gop_id: u32) -> bool {
        self.normal_queue
            .front()
            .is_some_and(|q| q.shard.header.gop_id == gop_id && q.shard.header.is_keyframe())
    }

    pub fn enqueue_frame(&mut self, shards: Vec<PreparedShard>, now: Instant) {
        self.enqueue_frame_with_policy(shards, now, true);
    }

    pub fn enqueue_frame_with_policy(
        &mut self,
        shards: Vec<PreparedShard>,
        now: Instant,
        drop_obsolete_gop: bool,
    ) {
        self.refill(now);
        let Some(first) = shards.first() else {
            return;
        };
        let gop_id = first.header.gop_id;
        let is_keyframe = first.header.is_keyframe();
        let is_disposable = first.header.is_disposable();
        if is_keyframe && self.latest_gop_id.is_none_or(|latest| gop_id >= latest) {
            self.latest_gop_id = Some(gop_id);
            self.overflow_needs_idr = false;
            if drop_obsolete_gop {
                self.drop_obsolete_gop(gop_id);
            } else {
                self.drop_obsolete_gop(gop_id.saturating_sub(1));
            }
        }
        if self.latest_gop_id.is_some_and(|latest| gop_id < latest) {
            return;
        }

        // Bound queuing latency strictly by evicting unsent disposable frames whenever queued wire
        // delay exceeds 25ms, without ever shredding in-flight or mid-GOP reference frames.
        if self.queued_normal_delay() > PACER_DISPOSABLE_MAX_QUEUE_DELAY {
            self.evict_unsent_disposable_frames();
        }
        if is_disposable && self.queued_normal_delay() > PACER_DISPOSABLE_MAX_QUEUE_DELAY {
            self.dropped_overflow_shards = self
                .dropped_overflow_shards
                .saturating_add(shards.len() as u64);
            return;
        }

        let count = shards.len();
        let has_parity = first.header.parity_shards_r > 0;
        // ULP: space tiny FEC frames (count <= 5) AND small reference P-frames (K <= 6, even when
        // count > 5) by >= 2ms between shards to defeat UDP coalescing and micro-bursts.
        let space_small_fec = has_parity
            && (count <= 5 || (!is_disposable && !is_keyframe && first.header.data_shards_k <= 6));
        let base_time = self
            .normal_queue
            .back()
            .map_or(now, |tail| tail.release_at.max(now))
            .min(now + Duration::from_millis(8));

        for (idx, shard) in shards.into_iter().enumerate() {
            if self
                .latest_gop_id
                .is_some_and(|latest| shard.header.gop_id < latest)
            {
                self.dropped_overflow_shards = self.dropped_overflow_shards.saturating_add(1);
                continue;
            }
            let wire_bytes = Self::shard_wire_bytes(&shard);
            let release_at = if space_small_fec && idx > 0 {
                base_time + PACER_FEC_MIN_SHARD_SPACING.saturating_mul(idx as u32)
            } else {
                now
            };
            self.push_normal(QueuedNormalShard {
                shard,
                wire_bytes,
                release_at,
            });
        }
    }

    pub fn enqueue_retransmit(&mut self, shard: PreparedShard, now: Instant) {
        self.refill(now);
        if self
            .min_retransmit_gop_id
            .is_some_and(|min_gop| shard.header.gop_id < min_gop)
        {
            return;
        }
        if self.urgent_queue.len() >= PACER_MAX_URGENT_SHARDS {
            self.urgent_queue.pop_front();
            self.dropped_overflow_shards = self.dropped_overflow_shards.saturating_add(1);
        }
        let wire_bytes = Self::shard_wire_bytes(&shard);
        self.urgent_queue
            .push_back(QueuedUrgentShard { shard, wire_bytes });
    }

    pub fn drop_obsolete_gop(&mut self, min_gop_id: u32) -> usize {
        self.min_normal_gop_id = Some(
            self.min_normal_gop_id
                .map_or(min_gop_id, |cur| cur.max(min_gop_id)),
        );
        self.min_retransmit_gop_id = Some(
            self.min_retransmit_gop_id
                .map_or(min_gop_id, |cur| cur.max(min_gop_id)),
        );
        let before = self.normal_queue.len() + self.urgent_queue.len();
        let mut removed_bytes = 0usize;
        let mut removed_disp = 0usize;
        self.normal_queue.retain(|entry| {
            if entry.shard.header.gop_id >= min_gop_id {
                true
            } else {
                removed_bytes = removed_bytes.saturating_add(entry.wire_bytes);
                if entry.shard.header.is_disposable() {
                    removed_disp = removed_disp.saturating_add(1);
                }
                false
            }
        });
        self.urgent_queue
            .retain(|entry| entry.shard.header.gop_id >= min_gop_id);
        self.queued_normal_bytes = self.queued_normal_bytes.saturating_sub(removed_bytes);
        self.queued_disposable_shards = self.queued_disposable_shards.saturating_sub(removed_disp);
        self.sync_in_progress_normal_frame();
        before.saturating_sub(self.normal_queue.len() + self.urgent_queue.len())
    }

    /// Purges obsolete prior-GOP NACK retransmissions (`gop_id < min_gop_id`) from `urgent_queue`
    /// and raises `min_retransmit_gop_id` WITHOUT aborting any draining prior-GOP normal tail.
    pub fn purge_obsolete_retransmits(&mut self, min_gop_id: u32) -> usize {
        self.min_retransmit_gop_id = Some(
            self.min_retransmit_gop_id
                .map_or(min_gop_id, |cur| cur.max(min_gop_id)),
        );
        let before = self.urgent_queue.len();
        self.urgent_queue
            .retain(|entry| entry.shard.header.gop_id >= min_gop_id);
        before.saturating_sub(self.urgent_queue.len())
    }

    /// Pushes a backpressured (unadmitted) datagram back onto the head of its original queue
    /// and refunds its wire bytes to the token bucket(s) so local QUIC backpressure never drops
    /// shards or distorts pacing rate.
    pub fn requeue_front(&mut self, item: PacedItem, now: Instant) {
        let wire_bytes = Self::shard_wire_bytes(&item.shard);
        let needed = wire_bytes as f64;
        self.tokens_bytes = (self.tokens_bytes + needed).min(self.max_burst_bytes());
        if item.is_retransmit {
            self.retransmit_tokens_bytes =
                (self.retransmit_tokens_bytes + needed).min(PACER_RETRANSMIT_MAX_BURST_BYTES);
            if self
                .min_retransmit_gop_id
                .is_none_or(|min_gop| item.shard.header.gop_id >= min_gop)
            {
                self.urgent_queue.push_front(QueuedUrgentShard {
                    shard: item.shard,
                    wire_bytes,
                });
            }
        } else if self
            .min_normal_gop_id
            .is_none_or(|min_gop| item.shard.header.gop_id >= min_gop)
        {
            self.queued_normal_bytes = self.queued_normal_bytes.saturating_add(wire_bytes);
            if item.shard.header.is_disposable() {
                self.queued_disposable_shards = self.queued_disposable_shards.saturating_add(1);
            }
            self.normal_queue.push_front(QueuedNormalShard {
                shard: item.shard,
                wire_bytes,
                release_at: now,
            });
            self.sync_in_progress_normal_frame();
        }
    }

    pub fn reset_on_roam(&mut self, now: Instant) {
        self.urgent_queue.clear();
        self.normal_queue.clear();
        self.queued_normal_bytes = 0;
        self.queued_disposable_shards = 0;
        self.in_progress_normal_frame = None;
        self.latest_gop_id = None;
        self.min_normal_gop_id = None;
        self.min_retransmit_gop_id = None;
        self.overflow_needs_idr = false;
        self.last_refill = now;
        self.tokens_bytes = self.max_burst_bytes();
        self.retransmit_tokens_bytes = PACER_RETRANSMIT_MAX_BURST_BYTES;
    }

    pub fn poll_ready(&mut self, now: Instant) -> Option<PacedItem> {
        self.refill(now);

        if let Some(front) = self.urgent_queue.front() {
            let needed = front.wire_bytes as f64;
            // Gate urgent NACK retransmits strictly on BOTH their <=35% retransmit share bucket
            // AND the shared wire token bucket so retransmits can never multiply total wire rate.
            if self.retransmit_tokens_bytes + TOKEN_EPSILON >= needed
                && self.tokens_bytes + TOKEN_EPSILON >= needed
            {
                let item = self.urgent_queue.pop_front()?;
                self.retransmit_tokens_bytes = (self.retransmit_tokens_bytes - needed).max(0.0);
                self.tokens_bytes = (self.tokens_bytes - needed).max(0.0);
                return Some(PacedItem {
                    shard: item.shard,
                    is_retransmit: true,
                });
            }
        }

        let front = self.normal_queue.front()?;
        if now < front.release_at {
            return None;
        }
        let needed = front.wire_bytes as f64;
        if self.tokens_bytes + TOKEN_EPSILON < needed {
            return None;
        }
        let item = self.normal_queue.pop_front()?;
        self.tokens_bytes = (self.tokens_bytes - needed).max(0.0);
        self.queued_normal_bytes = self.queued_normal_bytes.saturating_sub(item.wire_bytes);
        if item.shard.header.is_disposable() {
            self.queued_disposable_shards = self.queued_disposable_shards.saturating_sub(1);
        }
        let popped_key = (item.shard.header.gop_id, item.shard.header.frame_id);
        self.in_progress_normal_frame = self.normal_queue.front().and_then(|next| {
            let next_key = (next.shard.header.gop_id, next.shard.header.frame_id);
            (next_key == popped_key).then_some(popped_key)
        });
        Some(PacedItem {
            shard: item.shard,
            is_retransmit: false,
        })
    }

    pub fn next_send_deadline(&self) -> Option<Instant> {
        let urgent_dl = self.urgent_queue.front().map(|front| {
            let needed = front.wire_bytes as f64;
            let wait_rtx = if self.retransmit_tokens_bytes + TOKEN_EPSILON >= needed {
                Duration::ZERO
            } else {
                Self::ceil_wait_duration(
                    needed - self.retransmit_tokens_bytes,
                    self.retransmit_bytes_per_sec(),
                )
            };
            let wait_wire = if self.tokens_bytes + TOKEN_EPSILON >= needed {
                Duration::ZERO
            } else {
                Self::ceil_wait_duration(needed - self.tokens_bytes, self.bytes_per_sec())
            };
            self.last_refill + wait_rtx.max(wait_wire)
        });

        let normal_dl = self.normal_queue.front().map(|front| {
            let needed = front.wire_bytes as f64;
            if self.tokens_bytes + TOKEN_EPSILON >= needed {
                front.release_at.max(self.last_refill)
            } else {
                let deficit = needed - self.tokens_bytes;
                let wait = Self::ceil_wait_duration(deficit, self.bytes_per_sec());
                front.release_at.max(self.last_refill + wait)
            }
        });

        match (urgent_dl, normal_dl) {
            (Some(u), Some(n)) => Some(u.min(n)),
            (Some(u), None) => Some(u),
            (None, Some(n)) => Some(n),
            (None, None) => None,
        }
    }

    pub fn pending_len(&self) -> usize {
        self.urgent_queue.len() + self.normal_queue.len()
    }

    fn evict_unsent_disposable_frames(&mut self) {
        if self.queued_disposable_shards == 0 {
            return;
        }
        let in_progress = self.in_progress_normal_frame;
        let before = self.normal_queue.len();
        let mut removed_bytes = 0usize;
        let mut removed_disp = 0usize;
        self.normal_queue.retain(|q| {
            let key = (q.shard.header.gop_id, q.shard.header.frame_id);
            if !q.shard.header.is_disposable() || Some(key) == in_progress {
                true
            } else {
                removed_bytes = removed_bytes.saturating_add(q.wire_bytes);
                removed_disp = removed_disp.saturating_add(1);
                false
            }
        });
        let dropped = before.saturating_sub(self.normal_queue.len());
        if dropped > 0 {
            self.dropped_overflow_shards =
                self.dropped_overflow_shards.saturating_add(dropped as u64);
            self.queued_normal_bytes = self.queued_normal_bytes.saturating_sub(removed_bytes);
            self.queued_disposable_shards =
                self.queued_disposable_shards.saturating_sub(removed_disp);
            self.sync_in_progress_normal_frame();
        }
    }

    #[inline]
    fn sync_in_progress_normal_frame(&mut self) {
        if let Some(in_prog) = self.in_progress_normal_frame {
            let still_at_front = self
                .normal_queue
                .front()
                .is_some_and(|q| (q.shard.header.gop_id, q.shard.header.frame_id) == in_prog);
            if !still_at_front {
                self.in_progress_normal_frame = None;
            }
        }
    }

    fn push_normal(&mut self, item: QueuedNormalShard) {
        if self.normal_queue.len() >= PACER_MAX_QUEUE_SHARDS {
            // Prefer evicting an entire disposable frame first rather than shredding a single
            // shard off an in-flight mid-GOP reference frame (O(1) fast skip when none exist).
            if self.queued_disposable_shards > 0
                && let Some(pos) = self
                    .normal_queue
                    .iter()
                    .position(|q| q.shard.header.is_disposable())
            {
                let target_key = (
                    self.normal_queue[pos].shard.header.gop_id,
                    self.normal_queue[pos].shard.header.frame_id,
                );
                let before = self.normal_queue.len();
                let mut removed_bytes = 0usize;
                let mut removed_disp = 0usize;
                self.normal_queue.retain(|q| {
                    if (q.shard.header.gop_id, q.shard.header.frame_id) != target_key {
                        true
                    } else {
                        removed_bytes = removed_bytes.saturating_add(q.wire_bytes);
                        if q.shard.header.is_disposable() {
                            removed_disp = removed_disp.saturating_add(1);
                        }
                        false
                    }
                });
                self.dropped_overflow_shards = self
                    .dropped_overflow_shards
                    .saturating_add((before - self.normal_queue.len()) as u64);
                self.queued_normal_bytes = self.queued_normal_bytes.saturating_sub(removed_bytes);
                self.queued_disposable_shards =
                    self.queued_disposable_shards.saturating_sub(removed_disp);
                self.sync_in_progress_normal_frame();
            } else if let Some(oldest) = self.normal_queue.front() {
                // Hard engineering red line: NEVER silently drop a single mid-GOP reference
                // P-frame while leaving subsequent dependent P-frames in the same GOP queued.
                // Fence on `gop_id`, evict the entire obsolete GOP cleanly, and request an IDR.
                let obsolete_gop = oldest.shard.header.gop_id;
                let next_gop = obsolete_gop.saturating_add(1);
                let dropped = self.drop_obsolete_gop(next_gop);
                self.latest_gop_id =
                    Some(self.latest_gop_id.map_or(next_gop, |cur| cur.max(next_gop)));
                self.dropped_overflow_shards =
                    self.dropped_overflow_shards.saturating_add(dropped as u64);
                self.overflow_needs_idr = true;
                if item.shard.header.gop_id < next_gop {
                    self.dropped_overflow_shards = self.dropped_overflow_shards.saturating_add(1);
                    return;
                }
            }
        }
        self.queued_normal_bytes = self.queued_normal_bytes.saturating_add(item.wire_bytes);
        if item.shard.header.is_disposable() {
            self.queued_disposable_shards = self.queued_disposable_shards.saturating_add(1);
        }
        self.normal_queue.push_back(item);
    }

    fn refill(&mut self, now: Instant) {
        if now <= self.last_refill {
            return;
        }
        let elapsed_secs = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.last_refill = now;

        let max_burst = self.max_burst_bytes();
        self.tokens_bytes =
            (self.tokens_bytes + elapsed_secs * self.bytes_per_sec()).min(max_burst);

        self.retransmit_tokens_bytes = (self.retransmit_tokens_bytes
            + elapsed_secs * self.retransmit_bytes_per_sec())
        .min(PACER_RETRANSMIT_MAX_BURST_BYTES);
    }

    fn bytes_per_sec(&self) -> f64 {
        (self.pacing_rate_bps.max(1) as f64) / 8.0
    }

    fn retransmit_bytes_per_sec(&self) -> f64 {
        (self.bytes_per_sec() * PACER_RETRANSMIT_MAX_SHARE).max(1.0)
    }

    fn shard_wire_bytes(shard: &PreparedShard) -> usize {
        VideoShardHeader::WIRE_LEN + shard.payload.len()
    }

    fn ceil_wait_duration(deficit_bytes: f64, rate_bytes_per_sec: f64) -> Duration {
        if deficit_bytes <= 0.0 || rate_bytes_per_sec <= 0.0 {
            return Duration::ZERO;
        }
        let nanos = ((deficit_bytes / rate_bytes_per_sec) * 1_000_000_000.0).ceil();
        if !nanos.is_finite() || nanos <= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_nanos(nanos.min(u64::MAX as f64) as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use vela_protocol::{RTC_MAX_SHARD_PAYLOAD_BYTES, RTC_SHARD_FLAG_KEYFRAME, VideoShardHeader};

    use super::*;

    fn make_shard(
        gop_id: u32,
        frame_id: u32,
        shard_idx: u8,
        k: u8,
        payload_len: usize,
        is_keyframe: bool,
    ) -> PreparedShard {
        let flags = if is_keyframe {
            RTC_SHARD_FLAG_KEYFRAME
        } else {
            0
        };
        PreparedShard {
            header: VideoShardHeader {
                flags,
                transport_seq: 0,
                gop_id,
                frame_id,
                send_ts_us: 0,
                frame_len: (usize::from(k) * payload_len).max(22) as u32,
                block_idx: 0,
                block_count: 1,
                data_shards_k: k.max(1),
                parity_shards_r: 0,
                shard_idx,
                payload_len: payload_len as u16,
            },
            payload: Bytes::from(vec![0xAB; payload_len]),
        }
    }

    fn make_frame(
        gop_id: u32,
        frame_id: u32,
        num_shards: usize,
        payload_len: usize,
        is_keyframe: bool,
    ) -> Vec<PreparedShard> {
        let mut out = Vec::with_capacity(num_shards);
        let blocks = num_shards.div_ceil(48).max(1) as u8;
        for i in 0..num_shards {
            let block_idx = (i / 48) as u8;
            let shard_idx = (i % 48) as u8;
            let mut s = make_shard(gop_id, frame_id, shard_idx, 48, payload_len, is_keyframe);
            s.header.block_idx = block_idx;
            s.header.block_count = blocks;
            out.push(s);
        }
        out
    }

    #[test]
    fn large_idr_and_p_frames_strictly_respect_token_bucket_wire_rate() {
        let t0 = Instant::now();
        // Regression test: previously `>= 4`-shard frames bypassed `tokens_bytes` and clamped to
        // 10ms (P-frame) / 35ms (IDR), firing a 40 KB P-frame at >30 Mbps onto a 2 Mbps 5G pipe!
        let mut pacer_2m = FramePacer::new(2_000, t0);
        // 38 shards * 1080 B = 41,040 B at 2.16 Mbps constrained pacing (270,000 B/s) -> ~144ms drain.
        pacer_2m.enqueue_frame(make_frame(1, 2, 38, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        let mut send_times = Vec::new();
        let mut now = t0;
        while let Some(deadline) = pacer_2m.next_send_deadline() {
            assert!(deadline >= now);
            now = deadline;
            let item = pacer_2m
                .poll_ready(now)
                .expect("next_send_deadline must yield an immediately ready shard");
            assert!(!item.is_retransmit);
            send_times.push(now);
        }
        assert_eq!(send_times.len(), 38);
        let at_t0 = send_times.iter().filter(|&&ts| ts == t0).count();
        assert!(
            at_t0 <= 3,
            "initial micro-burst must stay <= 3 shards, got {at_t0}"
        );
        let span_2m = send_times
            .last()
            .unwrap()
            .saturating_duration_since(*send_times.first().unwrap());
        assert!(
            span_2m >= Duration::from_millis(130) && span_2m <= Duration::from_millis(165),
            "41 KB frame at 2.16 Mbps constrained pacing must drain smoothly (~144ms), got {span_2m:?}"
        );

        // 150 KB IDR (144 shards * 1080 B = 155,520 B) at 20 Mbps (25 Mbps pacing = 3.125 MB/s)
        // drains strictly at wire rate (~49ms) with <= 6 shard adaptive burst ceiling.
        let mut pacer_20m = FramePacer::new(20_000, t0);
        pacer_20m.enqueue_frame(make_frame(1, 1, 144, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        let mut idr_times = Vec::new();
        while let Some(dl) = pacer_20m.next_send_deadline() {
            let _ = pacer_20m.poll_ready(dl).expect("ready");
            idr_times.push(dl);
        }
        assert_eq!(idr_times.len(), 144);
        let idr_burst = idr_times.iter().filter(|&&ts| ts == t0).count();
        assert!(
            idr_burst <= 12,
            "20 Mbps IDR dynamic 4ms burst must stay <= 12 shards, got {idr_burst}"
        );
        let idr_span = idr_times
            .last()
            .unwrap()
            .saturating_duration_since(*idr_times.first().unwrap());
        assert!(
            idr_span >= Duration::from_millis(42) && idr_span <= Duration::from_millis(60),
            "155 KB IDR at 25 Mbps pacing must drain in ~46ms, got {idr_span:?}"
        );
    }

    #[test]
    fn queued_delay_over_25ms_evicts_unsent_disposable_frames_without_shredding_reference_frames() {
        let t0 = Instant::now();
        // 2_000 kbps target -> 2.5 Mbps pacing (312,500 B/s). 25ms budget = 7,812 B (~7 shards).
        let mut pacer = FramePacer::new(2_000, t0);
        // Enqueue a 12-shard reference frame (~41ms wire delay) and pop 1 shard so it is in-flight.
        pacer.enqueue_frame(make_frame(1, 1, 12, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        let first = pacer.poll_ready(t0).expect("first ref shard leaves");
        assert_eq!(first.shard.header.frame_id, 1);
        assert!(pacer.queued_normal_delay() > PACER_DISPOSABLE_MAX_QUEUE_DELAY);

        // Incoming disposable frame while queued delay > 25ms MUST be dropped cleanly without
        // touching the remaining 11 shards of the in-flight reference frame.
        let mut disp = make_frame(1, 2, 4, RTC_MAX_SHARD_PAYLOAD_BYTES, false);
        for s in &mut disp {
            s.header.flags |= vela_protocol::VIDEO_FLAG_DISPOSABLE;
        }
        pacer.enqueue_frame(disp, t0);
        assert_eq!(pacer.normal_len(), 11);
        assert_eq!(pacer.dropped_overflow_shards(), 4);
    }

    #[test]
    fn tiny_fec_protected_frame_spaces_parity_shards_to_prevent_quinn_coalescing() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(12_000, t0);
        // Simulate a 322 B static-screen P-frame with K=1, R=2 (3 tiny shards)
        let mut shards = Vec::new();
        for idx in 0..3u8 {
            let mut s = make_shard(1, 10, idx, 1, 350, false);
            s.header.parity_shards_r = 2;
            shards.push(s);
        }
        pacer.enqueue_frame(shards, t0);

        // Data shard 0 leaves immediately at t0 (0ms latency tax on clean delivery)
        let s0 = pacer.poll_ready(t0).expect("data shard 0 leaves at t0");
        assert_eq!(s0.shard.header.shard_idx, 0);
        // Parity shard 1 MUST NOT leave in the same 0ms batch (prevents quinn UDP coalescing!)
        assert!(
            pacer.poll_ready(t0).is_none(),
            "parity shard must be spaced >= 2ms after data shard to avoid UDP coalescing"
        );
        let dl1 = pacer.next_send_deadline().expect("parity 0 deadline");
        assert_eq!(
            dl1.saturating_duration_since(t0),
            PACER_FEC_MIN_SHARD_SPACING
        );
        let s1 = pacer.poll_ready(dl1).expect("parity 0 ready at t0+2ms");
        assert_eq!(s1.shard.header.shard_idx, 1);
        assert!(pacer.poll_ready(dl1).is_none());

        let dl2 = pacer.next_send_deadline().expect("parity 1 deadline");
        assert_eq!(
            dl2.saturating_duration_since(t0),
            PACER_FEC_MIN_SHARD_SPACING * 2
        );
        let s2 = pacer.poll_ready(dl2).expect("parity 1 ready at t0+4ms");
        assert_eq!(s2.shard.header.shard_idx, 2);
        assert_eq!(pacer.pending_len(), 0);
    }

    #[test]
    fn tiny_p_frame_paces_without_artificial_4ms_delay() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(10_000, t0);
        let tiny = make_frame(1, 2, 2, 900, false);
        pacer.enqueue_frame(tiny, t0);

        let a = pacer.poll_ready(t0).expect("first tiny shard leaves at t0");
        let b = pacer
            .poll_ready(t0)
            .expect("second tiny shard fits in initial micro-burst at t0");
        assert!(!a.is_retransmit && !b.is_retransmit);
        assert!(pacer.next_send_deadline().is_none());
    }

    #[test]
    fn tiny_frames_back_to_back_respect_token_bucket_rate() {
        let t0 = Instant::now();
        // Minimum bitrate: 800 kbps -> 800 * 1.08 = 864 kbps pacing -> 108,000 B/s; max_burst = 2160 B (2 shards)
        let mut pacer = FramePacer::new(500, t0);
        assert_eq!(pacer.pacing_rate_bps(), 864_000);

        // Enqueue two 2-shard frames (4 shards * 1080 B = 4320 B total)
        pacer.enqueue_frame(make_frame(1, 1, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        pacer.enqueue_frame(make_frame(1, 2, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);

        assert!(pacer.poll_ready(t0).is_some());
        assert!(pacer.poll_ready(t0).is_some());
        // 3rd shard must wait for token refill (~10.0 ms at 108,000 B/s)
        assert!(pacer.poll_ready(t0).is_none());
        let dl3 = pacer.next_send_deadline().expect("3rd shard deadline");
        let wait3 = dl3.saturating_duration_since(t0);
        assert!(
            wait3 >= Duration::from_millis(9) && wait3 <= Duration::from_millis(11),
            "expected ~10ms token wait at 864 kbps floor, got {wait3:?}"
        );
        assert!(pacer.poll_ready(dl3).is_some());
        let dl4 = pacer.next_send_deadline().expect("4th shard deadline");
        assert!(pacer.poll_ready(dl4).is_some());
        assert_eq!(pacer.pending_len(), 0);
    }

    #[test]
    fn urgent_nack_jumps_ahead_of_queued_idr_shards() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(15_000, t0);
        let idr = make_frame(2, 10, 100, RTC_MAX_SHARD_PAYLOAD_BYTES, true);
        pacer.enqueue_frame(idr, t0);

        // Drain initial adaptive burst (<= 6 IDR shards) until normal tokens are exhausted at t0.
        let mut drained = 0usize;
        while let Some(item) = pacer.poll_ready(t0) {
            assert!(!item.is_retransmit);
            drained += 1;
        }
        assert!((1..=6).contains(&drained));
        assert!(pacer.poll_ready(t0).is_none());

        let r1 = make_shard(2, 9, 3, 10, 1000, false);
        let r2 = make_shard(2, 9, 4, 10, 1000, false);
        pacer.enqueue_retransmit(r1, t0);
        pacer.enqueue_retransmit(r2, t0);

        // Urgent NACKs respect the shared wire token bucket (no 2x burst at t0) yet still jump
        // ahead of all remaining 94 queued IDR shards on the very next token refills!
        let dl1 = pacer.next_send_deadline().expect("urgent NACK 1 deadline");
        let p1 = pacer.poll_ready(dl1).expect("urgent NACK 1 leaves first");
        let dl2 = pacer.next_send_deadline().expect("urgent NACK 2 deadline");
        let p2 = pacer.poll_ready(dl2).expect("urgent NACK 2 leaves second");
        assert!(p1.is_retransmit && p1.shard.header.shard_idx == 3);
        assert!(p2.is_retransmit && p2.shard.header.shard_idx == 4);
        assert_eq!(pacer.urgent_len(), 0);
        assert_eq!(pacer.normal_len(), 100 - drained);
    }

    #[test]
    fn urgent_retransmits_capped_at_35pct_share_and_total_wire_budget() {
        let t0 = Instant::now();
        // 2_000 kbps target -> 2.16 Mbps pacing (270,000 B/s).
        let mut pacer = FramePacer::new(2_000, t0);
        // Enqueue 250 normal shards + 200 urgent retransmit shards.
        pacer.enqueue_frame(
            make_frame(1, 1, 250, RTC_MAX_SHARD_PAYLOAD_BYTES, false),
            t0,
        );
        for i in 0..200u8 {
            pacer.enqueue_retransmit(
                make_shard(1, 0, i % 48, 48, RTC_MAX_SHARD_PAYLOAD_BYTES, false),
                t0,
            );
        }

        let mut now = t0;
        let window_end = t0 + Duration::from_secs(1);
        let mut total_bytes = 0usize;
        let mut rtx_bytes = 0usize;
        let mut normal_bytes = 0usize;
        while let Some(dl) = pacer.next_send_deadline() {
            if dl > window_end {
                break;
            }
            now = dl.max(now);
            let item = pacer
                .poll_ready(now)
                .expect("next_send_deadline must yield an immediately ready shard");
            let wire = VideoShardHeader::WIRE_LEN + item.shard.payload.len();
            total_bytes += wire;
            if item.is_retransmit {
                rtx_bytes += wire;
            } else {
                normal_bytes += wire;
            }
        }
        // Total wire bytes over 1s must stay strictly bounded by ~1.0x pacing rate + initial burst
        // (270,000 B + 2,160 B burst -> never 3.6x / 7.25 Mbps!).
        assert!(
            total_bytes <= 278_000,
            "total wire bytes over 1s must stay within 2.16 Mbps pacing budget, got {total_bytes}"
        );
        // Retransmit bytes must stay <= ~35% of wire budget + 2-datagram initial rtx burst.
        assert!(
            rtx_bytes <= 102_000,
            "urgent NACK retransmits must stay capped <= 35% wire share (~94.5 KB + 2 KB burst), got {rtx_bytes}"
        );
        assert!(
            normal_bytes >= 160_000,
            "normal frames must never starve while urgent retransmits hit their 35% cap, got {normal_bytes}"
        );
    }

    #[test]
    fn normal_queue_overflow_fences_obsolete_gop_and_flags_needs_idr() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(2_000, t0);
        assert!(!pacer.needs_idr());

        // Fill normal_queue past PACER_MAX_QUEUE_SHARDS (2048) with GOP 1 reference P-frames.
        for frame_id in 1..=120u32 {
            pacer.enqueue_frame(make_frame(1, frame_id, 20, 1000, false), t0);
        }
        assert!(
            pacer.needs_idr(),
            "overflowing reference P-frames must fence GOP 1 and request an immediate IDR"
        );
        assert_eq!(
            pacer.normal_len(),
            0,
            "all orphaned GOP 1 reference P-frames must be evicted cleanly (zero mid-GOP shredding)"
        );
        assert!(pacer.take_needs_idr());
        assert!(!pacer.needs_idr());

        // Further orphaned GOP 1 P-frames are rejected until GOP 2 IDR arrives.
        pacer.enqueue_frame(make_frame(1, 121, 10, 1000, false), t0);
        assert_eq!(pacer.normal_len(), 0);

        // Fresh GOP 2 IDR is accepted cleanly!
        pacer.enqueue_frame(make_frame(2, 122, 16, 1000, true), t0);
        assert_eq!(pacer.normal_len(), 16);
        let first = pacer.poll_ready(t0).expect("GOP 2 IDR ready");
        assert_eq!(first.shard.header.gop_id, 2);
        assert!(first.shard.header.is_keyframe());
    }

    #[test]
    fn new_idr_drops_obsolete_gop_regular_and_retransmit_shards() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(20_000, t0);

        pacer.enqueue_frame(make_frame(1, 5, 20, 1000, false), t0);
        pacer.enqueue_retransmit(make_shard(1, 4, 0, 8, 1000, false), t0);
        assert_eq!(pacer.pending_len(), 21);

        // Newer GOP 2 keyframe arrives -> drops all GOP 1 normal & urgent shards immediately
        pacer.enqueue_frame(make_frame(2, 6, 12, 1000, true), t0);
        assert_eq!(pacer.urgent_len(), 0);
        assert_eq!(pacer.normal_len(), 12);

        // Late obsolete GOP 1 frame or retransmit is silently ignored
        pacer.enqueue_frame(make_frame(1, 7, 5, 1000, false), t0);
        pacer.enqueue_retransmit(make_shard(1, 5, 1, 8, 1000, false), t0);
        assert_eq!(pacer.pending_len(), 12);

        let first = pacer.poll_ready(t0).expect("GOP 2 shard");
        assert_eq!(first.shard.header.gop_id, 2);
    }

    #[test]
    fn reset_on_roam_clears_queues_and_prevents_post_idle_burst() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(2_000, t0);
        // Drain initial burst completely at t0
        pacer.enqueue_frame(make_frame(1, 1, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        assert!(pacer.poll_ready(t0).is_some());
        assert!(pacer.poll_ready(t0).is_some());
        pacer.enqueue_frame(make_frame(1, 2, 10, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        assert!(pacer.pending_len() > 0);

        // 60 seconds idle + Wi-Fi <-> 5G roam
        let t_roam = t0 + Duration::from_secs(60);
        pacer.reset_on_roam(t_roam);
        assert_eq!(pacer.pending_len(), 0);
        assert!(pacer.next_send_deadline().is_none());

        // Enqueue 4 tiny shards (in two 2-shard frames); tokens MUST be capped at max_burst (2 shards),
        // NEVER 60 seconds worth of accumulated credit!
        pacer.enqueue_frame(
            make_frame(1, 1, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, false),
            t_roam,
        );
        pacer.enqueue_frame(
            make_frame(1, 2, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, false),
            t_roam,
        );
        assert!(pacer.poll_ready(t_roam).is_some());
        assert!(pacer.poll_ready(t_roam).is_some());
        assert!(
            pacer.poll_ready(t_roam).is_none(),
            "post-roam burst must remain capped at max_burst_bytes"
        );
    }

    #[test]
    fn hard_queue_cap_never_grows_unbounded() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(10_000, t0);
        for frame_id in 0..300u32 {
            pacer.enqueue_frame(make_frame(1, frame_id, 20, 1000, false), t0);
            pacer.enqueue_retransmit(make_shard(1, frame_id, 0, 20, 1000, false), t0);
        }
        assert!(pacer.normal_len() <= PACER_MAX_QUEUE_SHARDS);
        assert!(pacer.urgent_len() <= PACER_MAX_URGENT_SHARDS);
        assert!(pacer.dropped_overflow_shards() > 0);
    }

    #[test]
    fn sustained_120hz_scrolling_p_frames_never_build_unbounded_pacer_backlog() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(20_000, t0);
        // Simulate 1 second of 120Hz scrolling within wire budget (20 shards = 21.6 KB/frame =
        // 20.7 Mbps inside 25 Mbps pacing), stepping the pacer clock every millisecond.
        let mut max_queue_delay = Duration::ZERO;
        let mut now = t0;
        for fid in 1..=120u32 {
            let frame_at = t0 + Duration::from_micros(u64::from(fid) * 8_333);
            while let Some(dl) = pacer.next_send_deadline() {
                if dl > frame_at {
                    break;
                }
                now = dl.max(now);
                let _ = pacer.poll_ready(now);
            }
            now = frame_at;
            pacer.enqueue_frame(
                make_frame(1, fid, 20, RTC_MAX_SHARD_PAYLOAD_BYTES, false),
                now,
            );
            max_queue_delay = max_queue_delay.max(pacer.queued_normal_delay());
        }
        assert!(
            max_queue_delay <= Duration::from_millis(20),
            "120Hz scrolling pacer delay exploded to {max_queue_delay:?}"
        );
        assert_eq!(
            pacer.dropped_overflow_shards(),
            0,
            "within-budget 120Hz scrolling must never overflow pacer queue"
        );
    }

    #[test]
    fn fec_protected_small_p_frames_with_pacer_backlog_never_panic() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(20_000, t0);

        // Seed a 35ms IDR backlog so `backlog >= 12ms` and `!normal_queue.is_empty()` both trigger.
        pacer.enqueue_frame(make_frame(1, 1, 60, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        assert!(!pacer.normal_queue.is_empty());

        // Regression test: 4- and 5-shard FEC-protected P-frames compute `min_window = 6ms / 8ms`
        // (2ms inter-shard FEC spacing). Previously `max_window` was compressed to 4ms/6ms under
        // backlog, causing `Duration::clamp(min_window, max_window)` to panic (`min > max`) and
        // kill the session video pump permanently!
        for (idx, count) in [4usize, 5, 6].into_iter().enumerate() {
            let mut shards =
                make_frame(1, 2 + idx as u32, count, RTC_MAX_SHARD_PAYLOAD_BYTES, false);
            for s in &mut shards {
                s.header.data_shards_k = (count - 1) as u8;
                s.header.parity_shards_r = 1;
            }
            pacer.enqueue_frame(shards, t0 + Duration::from_millis(1));
        }

        // Also verify mid-backlog (`0 < backlog < 12ms`) with 5-shard FEC frame (`min=8ms, raw max=6ms`).
        let mut pacer2 = FramePacer::new(20_000, t0);
        pacer2.enqueue_frame(make_frame(1, 1, 10, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        let mut five = make_frame(1, 2, 5, RTC_MAX_SHARD_PAYLOAD_BYTES, false);
        for s in &mut five {
            s.header.data_shards_k = 4;
            s.header.parity_shards_r = 1;
        }
        pacer2.enqueue_frame(five, t0 + Duration::from_millis(1));
        assert!(pacer2.normal_len() >= 5);
    }

    #[test]
    fn healthy_non_pli_keyframe_preserves_draining_prior_gop_tail_fifo() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(20_000, t0);

        pacer.enqueue_frame_with_policy(make_frame(1, 5, 10, 1000, false), t0, false);
        pacer.enqueue_frame_with_policy(make_frame(2, 6, 10, 1000, false), t0, false);
        pacer.enqueue_retransmit(make_shard(2, 5, 0, 8, 1000, false), t0);

        // Healthy periodic/scene-cut GOP 3 keyframe arrives (`drop_obsolete_gop = false`):
        // - GOP 1 (>= 2 GOPs old) is purged.
        // - GOP 2 (draining prior GOP tail + urgent retransmit) is preserved FIFO ahead of GOP 3.
        pacer.enqueue_frame_with_policy(make_frame(3, 7, 6, 1000, true), t0, false);
        assert_eq!(pacer.urgent_len(), 1);
        assert_eq!(pacer.normal_len(), 16);

        let rtx = pacer.poll_ready(t0).expect("GOP 2 retransmit preserved");
        assert!(rtx.is_retransmit && rtx.shard.header.gop_id == 2);
        let first_norm = pacer
            .poll_ready(t0)
            .expect("GOP 2 tail drains ahead of GOP 3");
        assert!(!first_norm.is_retransmit && first_norm.shard.header.gop_id == 2);

        // Late retransmit for explicitly purged GOP 1 is still rejected.
        pacer.enqueue_retransmit(make_shard(1, 5, 1, 8, 1000, false), t0);
        assert_eq!(pacer.urgent_len(), 0);
    }

    #[test]
    fn effective_rate_multiplier_ramps_smoothly_without_12mbps_cliff() {
        assert!(
            (effective_rate_multiplier(2_000) - PACER_CONSTRAINED_RATE_MULTIPLIER).abs() < 1e-9
        );
        assert!(
            (effective_rate_multiplier(PACER_CONSTRAINED_LOW_KBPS)
                - PACER_CONSTRAINED_RATE_MULTIPLIER)
                .abs()
                < 1e-9
        );
        assert!(
            (effective_rate_multiplier(PACER_UNCONSTRAINED_HIGH_KBPS) - PACER_RATE_MULTIPLIER)
                .abs()
                < 1e-9
        );
        assert!((effective_rate_multiplier(30_000) - PACER_RATE_MULTIPLIER).abs() < 1e-9);

        let m_12 = effective_rate_multiplier(12_000);
        assert!(
            (m_12 - 1.1225).abs() < 1e-6,
            "expected 1.1225x at 12 Mbps, got {m_12}"
        );

        let mut prev = effective_rate_multiplier(2_000);
        let mut prev_bps = 2_000.0 * prev;
        for kbps in (2_500..=30_000).step_by(500) {
            let cur = effective_rate_multiplier(kbps);
            let cur_bps = f64::from(kbps) * cur;
            assert!(cur + 1e-12 >= prev, "multiplier regressed at {kbps} kbps");
            assert!(cur - prev < 0.02, "discontinuous jump at {kbps} kbps");
            assert!(
                cur_bps > prev_bps,
                "effective pacing rate regressed at {kbps} kbps"
            );
            prev = cur;
            prev_bps = cur_bps;
        }
    }

    #[test]
    fn high_bitrate_pacer_sustains_35mbps_under_1_5ms_os_timer_slack() {
        let t0 = Instant::now();
        // Constrained 3 Mbps link MUST still stay tightly pinned to a 2-datagram micro-burst.
        let low = FramePacer::new(3_000, t0);
        assert!(
            (low.max_burst_bytes() - (2 * RTC_MAX_DATAGRAM_BYTES) as f64).abs() < 1e-6,
            "3 Mbps pacer burst must stay 2 datagrams, got {}",
            low.max_burst_bytes()
        );

        // High-bitrate 35 Mbps link polled every 1.5ms (realistic macOS/Android timer coalescing)
        // must sustain >= 32 Mbps instead of getting clipped at ~17 Mbps by a 3-datagram bucket.
        let mut high = FramePacer::new(35_000, t0);
        for fid in 0..10u32 {
            high.enqueue_frame(
                make_frame(1, fid, 120, RTC_MAX_SHARD_PAYLOAD_BYTES, fid == 0),
                t0,
            );
        }
        let mut now = t0;
        let mut bytes_sent = 0usize;
        let end = t0 + Duration::from_millis(120);
        while now < end {
            while let Some(item) = high.poll_ready(now) {
                bytes_sent += FramePacer::shard_wire_bytes(&item.shard);
            }
            now += Duration::from_micros(1_500);
        }
        let kbps = (bytes_sent as f64 * 8.0) / (0.120 * 1000.0);
        assert!(
            kbps >= 32_000.0,
            "35 Mbps pacer under 1.5ms OS timer slack must sustain >= 32 Mbps, got {kbps:.0} kbps"
        );

        // Verify dynamic burst scaling strictly above 15 Mbps while keeping <= 10 Mbps tight.
        let p_10m = FramePacer::new(10_000, t0);
        assert!(p_10m.max_burst_bytes() <= (6 * RTC_MAX_DATAGRAM_BYTES) as f64);
        let p_15m = FramePacer::new(15_000, t0);
        assert!(p_15m.max_burst_bytes() <= (6 * RTC_MAX_DATAGRAM_BYTES) as f64);
        let p_50m = FramePacer::new(50_000, t0);
        assert!(
            p_50m.max_burst_bytes() > (20 * RTC_MAX_DATAGRAM_BYTES) as f64
                && p_50m.max_burst_bytes() <= (32 * RTC_MAX_DATAGRAM_BYTES) as f64,
            "50 Mbps pacer burst should scale dynamically within 6..=32 MTU, got {}",
            p_50m.max_burst_bytes()
        );

        // ULP: small reference P-frame (K = 6, R = 2, count = 8 > 5) must still space shards >= 2ms.
        let mut ulp_pacer = FramePacer::new(20_000, t0);
        let mut small_ref = Vec::new();
        for idx in 0..8u8 {
            let mut s = make_shard(1, 50, idx, 6, 900, false);
            s.header.parity_shards_r = 2;
            small_ref.push(s);
        }
        ulp_pacer.enqueue_frame(small_ref, t0);
        let first = ulp_pacer.poll_ready(t0).expect("shard 0 immediate");
        assert_eq!(first.shard.header.shard_idx, 0);
        assert!(
            ulp_pacer.poll_ready(t0).is_none(),
            "K<=6 reference P-frame with count>5 must space subsequent shards >= 2ms"
        );
        let dl = ulp_pacer.next_send_deadline().expect("shard 1 deadline");
        assert_eq!(
            dl.saturating_duration_since(t0),
            PACER_FEC_MIN_SHARD_SPACING
        );
    }

    #[test]
    fn high_bitrate_pacer_sustains_50mbps_burst_without_breaking_weak_link_floor() {
        let t0 = Instant::now();
        // Weak link (2 Mbps) stays strictly pinned to 2-datagram burst (2,160 B).
        let weak = FramePacer::new(2_000, t0);
        assert!(
            (weak.max_burst_bytes() - (2 * RTC_MAX_DATAGRAM_BYTES) as f64).abs() < 1e-6,
            "2 Mbps pacer burst must remain 2 datagrams"
        );

        // 50 Mbps target (62.5 Mbps pacing) polled every 1.5ms OS timer coalescing window
        // must sustain >= 48 Mbps instead of clipping at ~34.5 Mbps under the old 6-datagram cap.
        let mut fast = FramePacer::new(50_000, t0);
        assert!(
            fast.max_burst_bytes() <= PACER_DYNAMIC_MAX_BURST_CEILING_BYTES + 1e-6,
            "burst cap must stay <= 32 datagrams (34,560 B)"
        );
        for fid in 0..16u32 {
            fast.enqueue_frame(
                make_frame(1, fid, 120, RTC_MAX_SHARD_PAYLOAD_BYTES, fid == 0),
                t0,
            );
        }
        let mut now = t0;
        let mut bytes_sent = 0usize;
        let end = t0 + Duration::from_millis(120);
        while now < end {
            while let Some(item) = fast.poll_ready(now) {
                bytes_sent += FramePacer::shard_wire_bytes(&item.shard);
            }
            now += Duration::from_micros(1_500);
        }
        let kbps = (bytes_sent as f64 * 8.0) / (0.120 * 1000.0);
        assert!(
            kbps >= 48_000.0,
            "50 Mbps pacer under 1.5ms OS timer slack must sustain >= 48 Mbps, got {kbps:.0} kbps"
        );
    }

    #[test]
    fn ingress_backlog_delay_ignores_single_draining_idr_but_flags_multi_frame_and_giant_idr() {
        let t0 = Instant::now();

        // 1. 11.8 Mbps healthy link with ONE 85 KiB IDR draining (~58ms raw delay, 0 waiting frames):
        //    must report 0ms ingress backlog so capture never drops 10 frames/10s at 12% utilization.
        let mut p11 = FramePacer::new(11_800, t0);
        p11.set_exact_wire_pacing_kbps(11_800);
        p11.enqueue_frame(make_frame(1, 1, 80, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        assert!(
            p11.queued_normal_delay_ms() >= 55,
            "raw single-frame IDR serialization delay should be >= 55ms, got {}",
            p11.queued_normal_delay_ms()
        );
        assert_eq!(
            p11.ingress_backlog_delay_ms(),
            0,
            "single draining IDR within 60ms grace must report 0ms ingress backlog"
        );

        // 2. 9.5 Mbps link with ONE 85 KiB IDR draining (~72ms raw delay, 0 waiting frames):
        //    backlog = max(0, 72 - 60) <= 18ms (well below 38ms 60fps skip gate).
        let mut p9 = FramePacer::new(9_500, t0);
        p9.set_exact_wire_pacing_kbps(9_500);
        p9.enqueue_frame(make_frame(1, 1, 80, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        assert!(
            p9.ingress_backlog_delay_ms() <= 20,
            "single draining IDR at 9.5 Mbps must stay <= 20ms ingress backlog, got {}",
            p9.ingress_backlog_delay_ms()
        );

        // 3. 3.4 Mbps active 60fps gameplay: 24 KiB VBV P-frame (~56ms) + ONE normal 7 KiB P-frame
        //    queued behind it (~16ms waiting) -> must NOT falsely trip the >38ms skip gate.
        let mut p34 = FramePacer::new(3_400, t0);
        p34.set_exact_wire_pacing_kbps(3_400);
        p34.enqueue_frame(make_frame(1, 1, 22, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        p34.enqueue_frame(make_frame(1, 2, 7, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        let two_frame_backlog = p34.ingress_backlog_delay_ms();
        assert!(
            two_frame_backlog <= 30,
            "single 24 KiB VBV ripple + 1 normal P-frame must stay <= 30ms backlog, got {two_frame_backlog}ms"
        );

        // 4. Sustained multi-frame overshoot: stacking 3 more 10 KiB P-frames behind the head
        //    frame pushes waiting backlog well past 38ms -> MUST trigger ingress backpressure!
        p34.enqueue_frame(make_frame(1, 3, 10, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        p34.enqueue_frame(make_frame(1, 4, 10, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        p34.enqueue_frame(make_frame(1, 5, 10, RTC_MAX_SHARD_PAYLOAD_BYTES, false), t0);
        assert!(
            p34.ingress_backlog_delay_ms() > 38,
            "multi-frame overshoot backlog must exceed 38ms gate, got {}ms",
            p34.ingress_backlog_delay_ms()
        );

        // 5. Giant 120 KiB IDR on constrained 3.0 Mbps link (~320ms raw delay):
        //    exceeds 60ms single-frame grace -> MUST engage ingress skip immediately.
        let mut p30 = FramePacer::new(3_000, t0);
        p30.set_exact_wire_pacing_kbps(3_000);
        p30.enqueue_frame(make_frame(1, 1, 112, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        assert!(
            p30.ingress_backlog_delay_ms() > 200,
            "giant 120 KiB IDR at 3 Mbps must exceed 200ms ingress backlog, got {}ms",
            p30.ingress_backlog_delay_ms()
        );
    }

    #[test]
    fn requeue_front_preserves_draining_prior_gop_idr_when_new_gop_keeps_prior_tail() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(4_000, t0);
        // Enqueue GOP 1 IDR (4 shards) and start draining shard 0.
        pacer.enqueue_frame(make_frame(1, 1, 4, RTC_MAX_SHARD_PAYLOAD_BYTES, true), t0);
        let first = pacer.poll_ready(t0).expect("gop 1 shard 0 ready");
        assert_eq!(first.shard.header.gop_id, 1);

        // Enqueue GOP 2 IDR with `drop_obsolete_gop = false` (preserving draining GOP 1 IDR tail).
        pacer.enqueue_frame_with_policy(
            make_frame(2, 1, 4, RTC_MAX_SHARD_PAYLOAD_BYTES, true),
            t0,
            false,
        );
        // Pop GOP 1 shard 1 and simulate local QUIC backpressure -> `requeue_front` MUST retain it!
        let second = pacer.poll_ready(t0).expect("gop 1 shard 1 ready");
        assert_eq!(second.shard.header.gop_id, 1);
        let len_before_requeue = pacer.normal_len();
        pacer.requeue_front(second, t0);
        assert_eq!(
            pacer.normal_len(),
            len_before_requeue + 1,
            "requeue_front must preserve backpressured draining prior-GOP IDR shard"
        );
        let re_polled = pacer.poll_ready(t0).expect("requeued gop 1 shard 1 ready");
        assert_eq!(re_polled.shard.header.gop_id, 1);
        assert_eq!(re_polled.shard.header.shard_idx, 1);

        // Conversely, once GOP 3 explicitly drops obsolete GOPs (`drop_obsolete_gop = true`),
        // requeueing an obsolete GOP 1 shard MUST discard it cleanly.
        pacer.enqueue_frame_with_policy(
            make_frame(3, 1, 2, RTC_MAX_SHARD_PAYLOAD_BYTES, true),
            t0,
            true,
        );
        let len_gop3 = pacer.normal_len();
        pacer.requeue_front(re_polled, t0);
        assert_eq!(
            pacer.normal_len(),
            len_gop3,
            "requeue_front must still discard shards older than drop_obsolete_gop fence"
        );
    }
}
