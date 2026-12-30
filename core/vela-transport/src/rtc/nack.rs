//! Sender-side 1.5-RTT bounded shard history ring buffer and selective NACK responder.
//!
//! Retains recently transmitted shards for `clamp(1.5 * rtt, 80ms, 600ms)` under a hard byte
//! ceiling (default `4 MiB`), supports O(removed) pruning on decoded watermarks or GOP advances,
//! and enforces per-shard retransmit cooldowns and retry caps to prevent retransmit storms.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use vela_protocol::{RTC_MAX_DATAGRAM_BYTES, ShardNackEntry};

use super::packet::PreparedShard;

pub const DEFAULT_NACK_RING_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Minimum shard retention duration in the sender NACK ring. Must exceed `rtt + max_nack_grace`
/// (`60ms + 90ms = 150ms` on 5G with 50ms radio stalls) so jitter-delayed NACKs always find their
/// target shards in the ring before expiry.
pub const NACK_RETENTION_MIN: Duration = Duration::from_millis(450);
pub const NACK_RETENTION_MAX: Duration = Duration::from_millis(1_200);
/// Minimum cooldown between retransmissions of the same shard (`25ms`, strictly greater than the
/// `2 * 10ms` redundant NACK piggyback window while remaining below the receiver's `40ms` genuine
/// 2nd-attempt NACK repeat interval, so redundant piggybacks never trigger phantom double-sends).
pub const NACK_MIN_RETRANSMIT_COOLDOWN: Duration = Duration::from_millis(25);
/// Minimum age (`max(0.75 * rtt, 15ms)`) a newly transmitted shard must reach before a first NACK
/// retransmit is allowed, preventing phantom NACKs from duplicating shards still in flight.
pub const NACK_MIN_INFLIGHT_AGE: Duration = Duration::from_millis(15);
pub const NACK_MAX_RETRANSMITS_PER_SHARD: u8 = 3;

type ShardKey = (u32, u32, u8, u8); // (gop_id, frame_id, block_idx, shard_idx)

struct StoredShard {
    shard: PreparedShard,
    sent_at: Instant,
    last_retransmit_at: Option<Instant>,
    retransmit_count: u8,
    byte_len: usize,
    insert_seq: u64,
}

pub struct ShardRingBuffer {
    max_bytes: usize,
    buffered_bytes: usize,
    shards: BTreeMap<ShardKey, StoredShard>,
    fifo_order: VecDeque<(ShardKey, u64)>,
    next_insert_seq: u64,
    total_retransmits: u64,
}

impl ShardRingBuffer {
    pub fn new(max_bytes: usize) -> Self {
        let effective_max = if max_bytes == 0 {
            DEFAULT_NACK_RING_MAX_BYTES
        } else {
            max_bytes.max(RTC_MAX_DATAGRAM_BYTES)
        };
        Self {
            max_bytes: effective_max,
            buffered_bytes: 0,
            shards: BTreeMap::new(),
            fifo_order: VecDeque::new(),
            next_insert_seq: 0,
            total_retransmits: 0,
        }
    }

    pub fn retention_for_rtt(rtt: Duration) -> Duration {
        rtt.saturating_mul(2)
            .saturating_add(Duration::from_millis(100))
            .clamp(NACK_RETENTION_MIN, NACK_RETENTION_MAX)
    }

    pub fn record_sent(&mut self, shard: PreparedShard, now: Instant) {
        let key = (
            shard.header.gop_id,
            shard.header.frame_id,
            shard.header.block_idx,
            shard.header.shard_idx,
        );
        let byte_len = shard.payload.len();
        let insert_seq = self.next_insert_seq;
        self.next_insert_seq = self.next_insert_seq.wrapping_add(1);

        if let Some(old) = self.shards.insert(
            key,
            StoredShard {
                shard,
                sent_at: now,
                last_retransmit_at: None,
                retransmit_count: 0,
                byte_len,
                insert_seq,
            },
        ) {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(old.byte_len);
        }
        self.buffered_bytes = self.buffered_bytes.saturating_add(byte_len);
        self.fifo_order.push_back((key, insert_seq));

        while self.buffered_bytes > self.max_bytes {
            if !self.evict_oldest_live() {
                break;
            }
        }
        self.maybe_compact_fifo();
    }

    pub fn on_ack_decoded(&mut self, highest_gop_id: u32, highest_frame_id: u32) {
        while let Some((&(gop, frame, _, _), _)) = self.shards.first_key_value() {
            if gop < highest_gop_id || (gop == highest_gop_id && frame <= highest_frame_id) {
                if let Some((_, removed)) = self.shards.pop_first() {
                    self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_len);
                }
            } else {
                break;
            }
        }
        self.trim_dead_fifo_front();
        self.maybe_compact_fifo();
    }

    pub fn drop_obsolete_gop(&mut self, min_gop_id: u32) -> usize {
        let mut removed_count = 0usize;
        while let Some((&(gop, _, _, _), _)) = self.shards.first_key_value() {
            if gop < min_gop_id {
                if let Some((_, removed)) = self.shards.pop_first() {
                    self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_len);
                    removed_count += 1;
                }
            } else {
                break;
            }
        }
        self.trim_dead_fifo_front();
        self.maybe_compact_fifo();
        removed_count
    }

    pub fn prune_expired(&mut self, now: Instant, rtt: Duration) {
        let retention = Self::retention_for_rtt(rtt);
        while let Some(&(key, seq)) = self.fifo_order.front() {
            let Some(entry) = self.shards.get(&key) else {
                self.fifo_order.pop_front();
                continue;
            };
            if entry.insert_seq != seq {
                self.fifo_order.pop_front();
                continue;
            }
            if now.saturating_duration_since(entry.sent_at) > retention {
                self.fifo_order.pop_front();
                if let Some(removed) = self.shards.remove(&key) {
                    self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_len);
                }
            } else {
                break;
            }
        }
    }

    pub fn handle_nack_entries(
        &mut self,
        entries: &[ShardNackEntry],
        now: Instant,
        rtt: Duration,
    ) -> Vec<PreparedShard> {
        self.prune_expired(now, rtt);
        let cooldown = (rtt / 2).max(NACK_MIN_RETRANSMIT_COOLDOWN);
        let min_inflight_age = Duration::from_secs_f64(
            (rtt.as_secs_f64() * 0.75).max(NACK_MIN_INFLIGHT_AGE.as_secs_f64()),
        );
        let mut out = Vec::new();
        for entry in entries {
            let mut mask = entry.missing_bitmap;
            while mask != 0 {
                let bit = mask.trailing_zeros() as u8;
                mask &= mask - 1;
                let Some(shard_idx) = entry.base_shard_idx.checked_add(bit) else {
                    continue;
                };
                let key = (entry.gop_id, entry.frame_id, entry.block_idx, shard_idx);
                if let Some(stored) = self.shards.get_mut(&key) {
                    if stored.retransmit_count >= NACK_MAX_RETRANSMITS_PER_SHARD {
                        continue;
                    }
                    let ready = match stored.last_retransmit_at {
                        Some(t) => now.saturating_duration_since(t) >= cooldown,
                        None => now.saturating_duration_since(stored.sent_at) >= min_inflight_age,
                    };
                    if ready {
                        stored.last_retransmit_at = Some(now);
                        stored.retransmit_count = stored.retransmit_count.saturating_add(1);
                        self.total_retransmits = self.total_retransmits.saturating_add(1);
                        out.push(stored.shard.clone());
                    }
                }
            }
        }
        out
    }

    pub fn clear(&mut self) {
        self.shards.clear();
        self.fifo_order.clear();
        self.buffered_bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.shards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shards.is_empty()
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn total_retransmits(&self) -> u64 {
        self.total_retransmits
    }

    fn evict_oldest_live(&mut self) -> bool {
        while let Some((key, seq)) = self.fifo_order.pop_front() {
            let is_live = self
                .shards
                .get(&key)
                .is_some_and(|entry| entry.insert_seq == seq);
            if is_live && let Some(removed) = self.shards.remove(&key) {
                self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_len);
                return true;
            }
        }
        if let Some((_, removed)) = self.shards.pop_first() {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_len);
            return true;
        }
        false
    }

    fn trim_dead_fifo_front(&mut self) {
        while let Some(&(key, seq)) = self.fifo_order.front() {
            let is_live = self
                .shards
                .get(&key)
                .is_some_and(|entry| entry.insert_seq == seq);
            if !is_live {
                self.fifo_order.pop_front();
            } else {
                break;
            }
        }
    }

    fn maybe_compact_fifo(&mut self) {
        let threshold = self.shards.len().saturating_mul(2).saturating_add(128);
        if self.fifo_order.len() > threshold {
            self.fifo_order.retain(|&(key, seq)| {
                self.shards
                    .get(&key)
                    .is_some_and(|entry| entry.insert_seq == seq)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use vela_protocol::VideoShardHeader;

    use super::*;

    fn make_shard(
        gop_id: u32,
        frame_id: u32,
        block_idx: u8,
        shard_idx: u8,
        payload_len: usize,
    ) -> PreparedShard {
        PreparedShard {
            header: VideoShardHeader {
                flags: 0,
                transport_seq: 0,
                gop_id,
                frame_id,
                send_ts_us: 0,
                frame_len: 10_000,
                block_idx,
                block_count: 1,
                data_shards_k: 16,
                parity_shards_r: 2,
                shard_idx,
                payload_len: payload_len as u16,
            },
            payload: Bytes::from(vec![shard_idx; payload_len]),
        }
    }

    #[test]
    fn bitmap_lookup_supports_base_offset_and_multiple_bits() {
        let t0 = Instant::now();
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        for idx in 0..16u8 {
            ring.record_sent(make_shard(3, 12, 0, idx, 1000), t0);
        }

        let entry = ShardNackEntry {
            gop_id: 3,
            frame_id: 12,
            block_idx: 0,
            base_shard_idx: 4,
            // Requests shards 4 + 0 = 4, 4 + 2 = 6, 4 + 11 = 15 (and out-of-range 4 + 20 = 24 ignored)
            missing_bitmap: (1u64 << 0) | (1u64 << 2) | (1u64 << 11) | (1u64 << 20),
        };
        // Phantom NACK arriving before 0.75 * RTT (45ms) MUST be suppressed so in-flight shards
        // are never duplicated into the pacer urgent queue.
        let premature = ring.handle_nack_entries(
            &[entry],
            t0 + Duration::from_millis(20),
            Duration::from_millis(60),
        );
        assert!(
            premature.is_empty(),
            "in-flight shards younger than 0.75 * RTT must never be retransmitted"
        );

        let retrans = ring.handle_nack_entries(
            &[entry],
            t0 + Duration::from_millis(50),
            Duration::from_millis(60),
        );
        let indices: Vec<u8> = retrans.iter().map(|s| s.header.shard_idx).collect();
        assert_eq!(indices, vec![4, 6, 15]);
        assert_eq!(ring.total_retransmits(), 3);
    }

    #[test]
    fn retransmit_cooldown_and_max_retry_cap_prevent_storms() {
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60); // cooldown = max(12ms, 30ms) = 30ms, retention = 90ms
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        ring.record_sent(make_shard(1, 1, 0, 2, 1000), t0);

        let req = ShardNackEntry {
            gop_id: 1,
            frame_id: 1,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 1u64 << 2,
        };

        // 1st NACK after >= 0.75*RTT (45ms) succeeds (duplicate in same slice suppressed immediately)
        let r1 = ring.handle_nack_entries(&[req, req], t0 + Duration::from_millis(50), rtt);
        assert_eq!(r1.len(), 1);

        // Within 30ms cooldown -> suppressed
        let suppressed = ring.handle_nack_entries(&[req], t0 + Duration::from_millis(79), rtt);
        assert!(suppressed.is_empty());

        // After 30ms cooldown -> 2nd retransmit succeeds
        let r2 = ring.handle_nack_entries(&[req], t0 + Duration::from_millis(80), rtt);
        assert_eq!(r2.len(), 1);

        // 3rd retransmit at +110ms succeeds
        let r3 = ring.handle_nack_entries(&[req], t0 + Duration::from_millis(110), rtt);
        assert_eq!(r3.len(), 1);

        // 4th attempt MUST be capped at NACK_MAX_RETRANSMITS_PER_SHARD (3)
        let r4 = ring.handle_nack_entries(
            &[req],
            t0 + Duration::from_millis(220),
            Duration::from_millis(200),
        );
        assert!(
            r4.is_empty(),
            "4th retransmit must be suppressed by retry cap"
        );
        assert_eq!(
            ring.total_retransmits(),
            u64::from(NACK_MAX_RETRANSMITS_PER_SHARD)
        );
    }

    #[test]
    fn on_ack_decoded_and_drop_obsolete_gop_prune_accurately() {
        let t0 = Instant::now();
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        for frame_id in 1..=5u32 {
            ring.record_sent(make_shard(1, frame_id, 0, 0, 500), t0);
        }
        for frame_id in 6..=8u32 {
            ring.record_sent(make_shard(2, frame_id, 0, 0, 500), t0);
        }
        assert_eq!(ring.len(), 8);
        assert_eq!(ring.buffered_bytes(), 4000);

        ring.on_ack_decoded(1, 3);
        assert_eq!(ring.len(), 5);
        assert_eq!(ring.buffered_bytes(), 2500);

        let dropped = ring.drop_obsolete_gop(2);
        assert_eq!(dropped, 2);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.buffered_bytes(), 1500);

        ring.on_ack_decoded(2, 8);
        assert!(ring.is_empty());
        assert_eq!(ring.buffered_bytes(), 0);
    }

    #[test]
    fn retention_rtt_clamped_covers_nack_grace_and_expires_old_shards() {
        assert_eq!(
            ShardRingBuffer::retention_for_rtt(Duration::from_millis(10)),
            NACK_RETENTION_MIN
        );
        assert_eq!(
            ShardRingBuffer::retention_for_rtt(Duration::from_millis(60)),
            NACK_RETENTION_MIN
        );
        assert_eq!(
            ShardRingBuffer::retention_for_rtt(Duration::from_millis(240)),
            Duration::from_millis(580)
        );
        assert_eq!(
            ShardRingBuffer::retention_for_rtt(Duration::from_millis(1000)),
            NACK_RETENTION_MAX
        );

        let t0 = Instant::now();
        let rtt = Duration::from_millis(240); // retention = 580ms
        let mut ring = ShardRingBuffer::new(DEFAULT_NACK_RING_MAX_BYTES);
        ring.record_sent(make_shard(1, 1, 0, 0, 800), t0);
        ring.record_sent(make_shard(1, 2, 0, 0, 800), t0 + Duration::from_millis(100));

        // At t0 + 580ms: both still retained
        ring.prune_expired(t0 + Duration::from_millis(580), rtt);
        assert_eq!(ring.len(), 2);

        // At t0 + 581ms: frame 1 expired, frame 2 retained
        ring.prune_expired(t0 + Duration::from_millis(581), rtt);
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.buffered_bytes(), 800);
    }

    #[test]
    fn hard_byte_cap_evicts_oldest_fifo() {
        let t0 = Instant::now();
        let mut ring = ShardRingBuffer::new(3000);
        for i in 0..10u32 {
            ring.record_sent(
                make_shard(1, i, 0, 0, 1000),
                t0 + Duration::from_millis(u64::from(i)),
            );
            assert!(ring.buffered_bytes() <= 3000);
        }
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.buffered_bytes(), 3000);

        // Only the 3 newest frames (7, 8, 9) should remain
        let old_req = ShardNackEntry {
            gop_id: 1,
            frame_id: 6,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 1,
        };
        let new_req = ShardNackEntry {
            gop_id: 1,
            frame_id: 7,
            block_idx: 0,
            base_shard_idx: 0,
            missing_bitmap: 1,
        };
        let res = ring.handle_nack_entries(
            &[old_req, new_req],
            t0 + Duration::from_millis(60),
            Duration::from_millis(60),
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].header.frame_id, 7);
    }
}
