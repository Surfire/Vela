//! GOP-epoch fenced Stream-per-Frame video sending (`SendVideoState`, `ResetOnDropStream`,
//! `InFlightStream`) and receiver-side in-order `VideoReorderBuffer`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{AudioFrameHeader, StillFrameHeader, VideoFrameHeader};

use crate::TransportError;
#[cfg(test)]
use crate::framing::VIDEO_REORDER_TIMEOUT;
use crate::framing::{
    MAX_VIDEO_REORDER_FRAMES, compute_disposable_frame_stall_budget_ms,
    compute_idr_stall_budget_ms, compute_ref_frame_stall_budget_ms,
};
use crate::quic_types::QuicSendStream;

#[derive(Debug)]
pub enum ReceivedMedia {
    Video {
        header: VideoFrameHeader,
        payload: Bytes,
    },
    Still {
        header: StillFrameHeader,
        payload: Bytes,
    },
    Audio {
        header: AudioFrameHeader,
        payload: Bytes,
    },
}

pub(crate) struct InFlightStream {
    pub(crate) gop_id: u32,
    pub(crate) is_keyframe: bool,
    pub(crate) is_disposable: bool,
    pub(crate) payload_bytes: usize,
    pub(crate) started_at: Instant,
    pub(crate) abort_handle: tokio::task::AbortHandle,
}

#[derive(Default)]
pub(crate) struct SendVideoState {
    pub(crate) active_gop: Option<u32>,
    pub(crate) stall_notified_gop: Option<u32>,
    pub(crate) gop_epoch: u64,
    pub(crate) in_flight: Vec<InFlightStream>,
    /// Prior-GOP IDRs that were still draining within their IDR transmission budget when a newer
    /// GOP IDR arrived; allowed to finish cleanly (or aborted once their IDR budget expires)
    /// without polluting `in_flight` or triggering false stalls on the new GOP.
    pub(crate) draining_prior_idrs: Vec<InFlightStream>,
    /// Timestamp when the current `active_gop`'s in-flight IDR was observed finished, so same-GOP
    /// P-frames queued behind a legitimately draining IDR aren't falsely flagged stalled at 200ms.
    pub(crate) active_gop_idr_finished_at: Option<(u32, Instant)>,
    /// Starting `frame_id` of `active_gop` (usually `0`), used to compute strictly decreasing
    /// per-GOP relative frame priorities even if a host emits globally monotonic `frame_id`s.
    pub(crate) active_gop_base_frame_id: u32,
}

impl SendVideoState {
    pub(crate) fn abort_all_for_rtc_handoff(&mut self) {
        self.gop_epoch = self.gop_epoch.wrapping_add(1);
        self.active_gop_idr_finished_at = None;
        for item in self.in_flight.drain(..) {
            if !item.abort_handle.is_finished() {
                item.abort_handle.abort();
            }
        }
        for item in self.draining_prior_idrs.drain(..) {
            if !item.abort_handle.is_finished() {
                item.abort_handle.abort();
            }
        }
    }

    pub(crate) fn prune_draining_prior_idrs(&mut self, now: Instant, rtt: Duration) {
        self.draining_prior_idrs.retain(|item| {
            if item.abort_handle.is_finished() {
                return false;
            }
            let age_ms = now.duration_since(item.started_at).as_millis() as u64;
            let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
            if age_ms > budget_ms {
                item.abort_handle.abort();
                return false;
            }
            true
        });
    }

    /// Updates GOP epoch and stall state before opening a uni-stream.
    /// Returns `None` if `header` already belongs to an obsolete older GOP; otherwise returns
    /// `Some((captured_epoch, needs_idr))`.
    pub(crate) fn prepare_frame(
        &mut self,
        header: &VideoFrameHeader,
        now: Instant,
        rtt: Duration,
    ) -> Option<(u64, bool)> {
        if self.active_gop.is_some_and(|active| header.gop_id < active) {
            return None;
        }

        self.prune_draining_prior_idrs(now, rtt);

        if header.is_keyframe() && self.active_gop.is_none_or(|active| header.gop_id > active) {
            self.active_gop = Some(header.gop_id);
            self.gop_epoch = self.gop_epoch.wrapping_add(1);
            self.active_gop_idr_finished_at = None;
            self.active_gop_base_frame_id = header.frame_id;
            // Abort obsolete P-frames and expired prior IDRs from older GOPs so they never block
            // bandwidth, while letting any actively draining prior IDR still within its size/RTT
            // budget finish cleanly instead of triggering a RESET_STREAM(1) abort spiral.
            let old_in_flight = std::mem::take(&mut self.in_flight);
            for item in old_in_flight {
                if item.abort_handle.is_finished() {
                    continue;
                }
                if item.gop_id < header.gop_id {
                    if item.is_keyframe {
                        let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                        let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                        if age_ms <= budget_ms {
                            self.draining_prior_idrs.push(item);
                            continue;
                        }
                    }
                    item.abort_handle.abort();
                } else {
                    self.in_flight.push(item);
                }
            }
            return Some((self.gop_epoch, false));
        }

        if self.active_gop.is_none() {
            self.active_gop = Some(header.gop_id);
            self.active_gop_base_frame_id = header.frame_id;
        }

        // Pass 1: prune completed tasks and detect whether the current GOP's IDR is actively
        // draining within its size/RTT-aware transmission budget.
        let active_gop = self.active_gop;
        let mut active_idr_draining = false;
        let mut idr_just_finished_at = None;
        self.in_flight.retain(|item| {
            if item.abort_handle.is_finished() {
                if item.is_keyframe && Some(item.gop_id) == active_gop {
                    idr_just_finished_at = Some((item.gop_id, now));
                }
                return false;
            }
            if item.is_keyframe && Some(item.gop_id) == active_gop {
                let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                if age_ms <= budget_ms {
                    active_idr_draining = true;
                }
            }
            true
        });
        if let Some(finished) = idr_just_finished_at {
            self.active_gop_idr_finished_at = Some(finished);
        }

        // Pass 2: prune stalled disposable frames (RTT-adaptive `[80ms, 280ms]`) and detect stalls:
        // - In-flight IDRs use `compute_idr_stall_budget_ms(rtt, payload_bytes)` ([600ms, 1800ms]).
        // - Reference P-frames use `compute_ref_frame_stall_budget_ms(rtt)` ([200ms, 900ms]),
        //   excluding wait time spent queued behind their own GOP's actively draining IDR.
        // Requests at most ONE new IDR per GOP (including GOP 0) instead of cascading drops.
        let mut saw_ref_stall = false;
        let idr_finished_at = self.active_gop_idr_finished_at;
        let disposable_budget_ms = compute_disposable_frame_stall_budget_ms(rtt);
        let ref_budget_ms = compute_ref_frame_stall_budget_ms(rtt);
        self.in_flight.retain(|item| {
            let age_ms = now.duration_since(item.started_at).as_millis() as u64;
            if item.is_disposable && age_ms > disposable_budget_ms {
                item.abort_handle.abort();
                return false;
            }
            if item.is_keyframe {
                let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                if age_ms > budget_ms {
                    saw_ref_stall = true;
                }
            } else if !item.is_disposable && !active_idr_draining {
                let effective_start = match idr_finished_at {
                    Some((gop, done_at)) if gop == item.gop_id && item.started_at < done_at => {
                        done_at
                    }
                    _ => item.started_at,
                };
                let ref_age_ms = now.duration_since(effective_start).as_millis() as u64;
                if ref_age_ms > ref_budget_ms {
                    saw_ref_stall = true;
                }
            }
            true
        });
        let mut needs_idr = false;
        if saw_ref_stall
            && let Some(active) = self.active_gop
            && self
                .stall_notified_gop
                .is_none_or(|notified| notified < active)
        {
            self.stall_notified_gop = Some(active);
            needs_idr = true;
        }
        Some((self.gop_epoch, needs_idr))
    }

    pub(crate) fn note_open_uni_timeout(&mut self) -> bool {
        if let Some(active) = self.active_gop
            && self
                .stall_notified_gop
                .is_none_or(|notified| notified < active)
        {
            self.stall_notified_gop = Some(active);
            return true;
        }
        false
    }

    pub(crate) fn is_epoch_current(&self, gop_id: u32, captured_epoch: u64) -> bool {
        self.gop_epoch == captured_epoch && self.active_gop.is_none_or(|active| gop_id >= active)
    }
}

/// Maximum single-burst video chunk size (`16 KiB`) on `StreamPerFrame` when real-time audio is
/// active, guaranteeing 10ms Opus audio frames interleave smoothly without queueing behind a large
/// IDR or high-entropy P-frame burst.
pub const STREAM_BURST_AUDIO_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum single-burst video chunk size (`24 KiB`) on `StreamPerFrame` when audio is inactive,
/// keeping bursts strictly below shallow 64–128 KiB asymmetric LAN (10GbE -> 2.5GbE) switch queues.
pub const STREAM_BURST_IDLE_CHUNK_BYTES: usize = 24 * 1024;
/// Maximum fraction (`45%`) of one frame interval that a large `StreamPerFrame` P-frame may spread
/// across, ensuring frame `N` finishes pacing well ahead of frame `N + 1`.
pub const STREAM_BURST_MAX_PFRAME_SPREAD_RATIO: f64 = 0.45;
/// Hard ceiling (`12ms`) on micro-burst spread for normal `StreamPerFrame` keyframes (`<= 120 KiB`).
pub const STREAM_BURST_MAX_IDR_SPREAD: Duration = Duration::from_millis(12);
/// Payload threshold (`120 KiB`) above which an oversized cold-start / resize IDR switches from
/// the `12ms` normal-IDR spread cap to the Wi-Fi-safe dynamic spread cap so a `450–600 KB` IDR is
/// never crushed into `12ms` at `300+ Mbps`.
pub const STREAM_BURST_OVERSIZED_IDR_THRESHOLD_BYTES: usize = 120 * 1024;
/// Upper ceiling (`45ms`) on micro-burst spread for oversized `StreamPerFrame` keyframes
/// (`> 120 KiB`), bounding peak Wi-Fi burst rate to `<= 120 Mbps` for up to `600+ KiB` IDRs while
/// keeping interactive resize/cold-start latency bounded.
pub const STREAM_BURST_MAX_OVERSIZED_IDR_SPREAD: Duration = Duration::from_millis(45);
/// Payload threshold (`200 KiB`) above which a massive scene-change `StreamPerFrame` P-frame
/// switches from the `45%` frame-interval cap to a Wi-Fi-safe dynamic spread cap (up to `30ms`),
/// preventing `250–600 KiB` 120Hz P-frames from blasting at `600–1200 Mbps` in `3.75ms`.
pub const STREAM_BURST_OVERSIZED_PFRAME_THRESHOLD_BYTES: usize = 200 * 1024;
/// Upper ceiling (`30ms`) on micro-burst spread for oversized `StreamPerFrame` P-frames (`> 200 KiB`).
pub const STREAM_BURST_MAX_OVERSIZED_PFRAME_SPREAD: Duration = Duration::from_millis(30);
/// Minimum wire pacing rate (`96 Mbps`) for `StreamPerFrame` P-frame micro-burst smoothing so
/// clean LAN links never experience artificial bitrate throttling while eliminating 10 Gbps walls.
pub const STREAM_BURST_MIN_PACING_KBPS: u32 = 96_000;
/// Minimum wire pacing rate (`96 Mbps`) for `StreamPerFrame` IDR micro-burst smoothing: keeps
/// normal `<= 120 KiB` IDRs `<= 10.3ms` (`<= 12ms`) while scaling gently with lower LAN targets.
pub const STREAM_BURST_MIN_IDR_PACING_KBPS: u32 = 96_000;
/// Maximum wire pacing rate (`160 Mbps`) for large `StreamPerFrame` P-frames (down from `300 Mbps`
/// so high-motion 150–500 KB frames do not tail-drop Android UDP `SO_RCVBUF` / Wi-Fi micro-queues).
pub const STREAM_BURST_MAX_PFRAME_PACING_KBPS: u32 = 160_000;
/// Wi-Fi-safe maximum wire pacing rate (`120 Mbps`) for `StreamPerFrame` IDRs (prevents
/// `450–600 KB` cold-start/resize IDRs from blasting consumer Wi-Fi routers at `335+ Mbps` and
/// starving 10ms audio).
pub const STREAM_BURST_MAX_IDR_PACING_KBPS: u32 = 120_000;

/// Zero-allocation pacing plan for a single `StreamPerFrame` video frame.
///
/// Small frames (`payload_bytes <= chunk_bytes`) return `is_paced() == false` and execute a direct
/// single `write_all` with `0.0ms` added latency and zero timer syscalls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamBurstPacerPlan {
    pub chunk_bytes: usize,
    pub chunk_count: usize,
    pub inter_chunk_delay: Duration,
    pub total_spread: Duration,
}

impl StreamBurstPacerPlan {
    #[inline]
    pub const fn zero_tax(payload_bytes: usize) -> Self {
        Self {
            chunk_bytes: payload_bytes,
            chunk_count: 1,
            inter_chunk_delay: Duration::ZERO,
            total_spread: Duration::ZERO,
        }
    }

    #[inline]
    pub const fn is_paced(&self) -> bool {
        self.chunk_count > 1 && !self.inter_chunk_delay.is_zero()
    }
}

/// Computes a deterministic, zero-allocation micro-burst pacing plan for `StreamPerFrame`.
///
/// - Normal frames (`<= 16 KiB` with active audio, `<= 24 KiB` without audio): zero-tax fast path.
/// - Normal IDRs (`<= 120 KiB`): paced smoothly within `<= 12ms` at `96..=120 Mbps`.
/// - Oversized cold-start/resize IDRs (`> 120 KiB`, e.g. `250–600 KiB`): paced strictly at a
///   Wi-Fi-safe `min(target * 3, 120 Mbps)` ceiling (clamped to `[96, 120] Mbps`) with dynamic
///   spread up to `45ms` in `16 KiB` audio-interleaving chunks instead of crushing into `12ms` at
///   `335+ Mbps`.
/// - Large P-frames: splits writes into `<= 16–24 KiB` chunks bounded to `<= 45%` of one frame
///   interval so asymmetric LAN switch queues never tail-drop and 10ms audio is never starved.
pub fn compute_stream_burst_pacer_plan(
    payload_bytes: usize,
    is_keyframe: bool,
    audio_active: bool,
    target_bitrate_kbps: u32,
    target_fps: u8,
) -> StreamBurstPacerPlan {
    let chunk_bytes = if audio_active {
        STREAM_BURST_AUDIO_CHUNK_BYTES
    } else {
        STREAM_BURST_IDLE_CHUNK_BYTES
    };
    if payload_bytes <= chunk_bytes {
        return StreamBurstPacerPlan::zero_tax(payload_bytes);
    }

    let chunk_count = payload_bytes.div_ceil(chunk_bytes);
    let intervals = (chunk_count - 1) as u64;
    if intervals == 0 {
        return StreamBurstPacerPlan::zero_tax(payload_bytes);
    }

    let fps = u64::from(target_fps.clamp(30, 120));
    let frame_interval_us = 1_000_000u64 / fps;
    let max_spread_us = if is_keyframe {
        if payload_bytes > STREAM_BURST_OVERSIZED_IDR_THRESHOLD_BYTES {
            STREAM_BURST_MAX_OVERSIZED_IDR_SPREAD.as_micros() as u64
        } else {
            STREAM_BURST_MAX_IDR_SPREAD.as_micros() as u64
        }
    } else if payload_bytes > STREAM_BURST_OVERSIZED_PFRAME_THRESHOLD_BYTES {
        STREAM_BURST_MAX_OVERSIZED_PFRAME_SPREAD.as_micros() as u64
    } else {
        ((frame_interval_us as f64) * STREAM_BURST_MAX_PFRAME_SPREAD_RATIO).round() as u64
    };

    let pacing_kbps = if is_keyframe {
        target_bitrate_kbps.saturating_mul(3).clamp(
            STREAM_BURST_MIN_IDR_PACING_KBPS,
            STREAM_BURST_MAX_IDR_PACING_KBPS,
        )
    } else {
        target_bitrate_kbps.saturating_mul(3).clamp(
            STREAM_BURST_MIN_PACING_KBPS,
            STREAM_BURST_MAX_PFRAME_PACING_KBPS,
        )
    };
    // Wire bits = payload_bytes * 8; pacing_kbps bits/ms == pacing_kbps / 1000 bits/us.
    // natural_spread_us = (payload_bytes * 8 * 1000) / pacing_kbps.
    let natural_spread_us = ((payload_bytes as u128) * 8_000) / u128::from(pacing_kbps.max(1));
    let clamped_to_max = natural_spread_us >= u128::from(max_spread_us);
    let total_spread_us = (natural_spread_us.min(u128::from(max_spread_us)) as u64).max(intervals);
    let inter_chunk_us = if clamped_to_max {
        (total_spread_us / intervals).max(1)
    } else {
        let ceil_us = total_spread_us.div_ceil(intervals).max(1);
        if ceil_us.saturating_mul(intervals) <= max_spread_us {
            ceil_us
        } else {
            (total_spread_us / intervals).max(1)
        }
    };
    let actual_total_us = inter_chunk_us.saturating_mul(intervals);

    StreamBurstPacerPlan {
        chunk_bytes,
        chunk_count,
        inter_chunk_delay: Duration::from_micros(inter_chunk_us),
        total_spread: Duration::from_micros(actual_total_us),
    }
}

/// RAII guard guaranteeing that any aborted/cancelled video `QuicSendStream` explicitly emits
/// QUIC `RESET_STREAM(1)` instead of implicitly finishing a truncated stream on `Drop`.
pub(crate) struct ResetOnDropStream(Option<QuicSendStream>);

impl ResetOnDropStream {
    pub(crate) fn new(stream: QuicSendStream) -> Self {
        Self(Some(stream))
    }

    pub(crate) async fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        if let Some(s) = self.0.as_mut() {
            s.write_all(buf).await
        } else {
            Err(TransportError::Closed)
        }
    }

    /// Writes `head` + `payload` using either the zero-tax direct fast path (`!plan.is_paced()`)
    /// or deadline-anchored micro-burst chunk pacing (`plan.is_paced()`). Because every `.await`
    /// runs while `self` holds the `QuicSendStream`, task abortion on obsolete GOPs or expired
    /// disposable frames still triggers immediate `Drop` -> `RESET_STREAM(1)`.
    pub(crate) async fn write_paced(
        &mut self,
        head: &[u8],
        payload: &[u8],
        plan: StreamBurstPacerPlan,
    ) -> Result<(), TransportError> {
        if !plan.is_paced() || payload.len() <= plan.chunk_bytes {
            self.write_all(head).await?;
            return self.write_all(payload).await;
        }

        let start = Instant::now();
        let first_end = plan.chunk_bytes.min(payload.len());
        self.write_all(head).await?;
        self.write_all(&payload[..first_end]).await?;

        let mut offset = first_end;
        let mut chunk_idx = 1u32;
        while offset < payload.len() {
            let deadline = start + plan.inter_chunk_delay.saturating_mul(chunk_idx);
            if let Some(remaining) = deadline.checked_duration_since(Instant::now())
                && !remaining.is_zero()
            {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            } else {
                // Even when a previous write ran past a sub-ms chunk deadline (e.g. 1ms OS timer
                // granularity), yield once so concurrent high-priority 0x19 audio datagrams and
                // input packets interleave between every 16-24 KiB video chunk.
                tokio::task::yield_now().await;
            }
            let end = offset.saturating_add(plan.chunk_bytes).min(payload.len());
            self.write_all(&payload[offset..end]).await?;
            offset = end;
            chunk_idx = chunk_idx.saturating_add(1);
        }
        Ok(())
    }

    /// Marks the stream finished (FIN queued) and awaits peer acknowledgment of all buffered data
    /// (`stopped().await`). While bytes remain buffered or in flight, aborting the enclosing task
    /// (obsolete GOP or expired disposable frame) triggers `Drop` -> `RESET_STREAM(1)`, immediately
    /// freeing QUIC send-buffer bytes and peer uni-stream concurrency slots.
    pub(crate) async fn finish_and_await_delivery(&mut self) {
        if let Some(s) = self.0.as_mut() {
            s.finish();
            s.stopped().await;
            self.0 = None;
        }
    }

    pub(crate) fn reset(&mut self, code: u32) {
        if let Some(mut s) = self.0.take() {
            s.reset(code);
        }
    }
}

impl Drop for ResetOnDropStream {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            s.reset(1);
        }
    }
}

/// Small bounded GOP-aware reorder buffer that heals minor Wi-Fi/QUIC uni-stream reordering
/// (e.g. a small P-frame arriving 0.5ms ahead of a larger preceding frame) while ensuring:
/// - Dropped disposable frames skip with **0ms stall** when stream reset is observed.
/// - Any other missing frame within `self.latest_gop` times out after
///   `compute_video_reorder_timeout(rtt)` (`3 * RTT`, clamped to `[80ms, 200ms]`, default
///   `VIDEO_REORDER_TIMEOUT = 80ms`) instead of stalling for 16 frames.
/// - Gap timeouts and overflow drains operate strictly within `self.latest_gop` and NEVER promote
///   `latest_gop` on a non-IDR frame; future-GOP deltas wait in a bounded side map until their
///   matching IDR arrives (or are discarded if superseded / cap exceeded without an IDR).
#[derive(Default)]
pub(crate) struct VideoReorderBuffer {
    pub(crate) latest_gop: u32,
    next_expected_frame: Option<u32>,
    /// Out-of-order frames belonging strictly to `self.latest_gop`, tagged with arrival time
    /// so healing an older gap automatically re-anchors `gap_started_at` to the next gap's
    /// true start time instead of prematurely expiring newly buffered frames.
    buffered: BTreeMap<u32, (Instant, VideoFrameHeader, Bytes)>,
    /// Early non-keyframe deltas from future GOPs (`gop_id > self.latest_gop`).
    future_gop_buffered: BTreeMap<(u32, u32), (Instant, VideoFrameHeader, Bytes)>,
    dropped_disposable: BTreeSet<(u32, u32)>,
    gap_started_at: Option<Instant>,
}

impl VideoReorderBuffer {
    fn advance_over_dropped_disposable(&mut self) {
        while let Some(expected) = self.next_expected_frame {
            if self.dropped_disposable.remove(&(self.latest_gop, expected)) {
                self.next_expected_frame = Some(expected.wrapping_add(1));
            } else {
                break;
            }
        }
    }

    fn sync_gap_timer_from_oldest(&mut self) {
        self.gap_started_at = self
            .buffered
            .first_key_value()
            .map(|(_, (arrived_at, _, _))| *arrived_at);
    }

    pub(crate) fn mark_disposable_dropped(&mut self, gop_id: u32, frame_id: u32) -> bool {
        if gop_id < self.latest_gop {
            return false;
        }
        if self.dropped_disposable.len() >= 256 {
            self.dropped_disposable.pop_first();
        }
        self.dropped_disposable.insert((gop_id, frame_id));
        if gop_id == self.latest_gop {
            self.advance_over_dropped_disposable();
        }
        true
    }

    pub(crate) fn pop_ready(&mut self) -> Option<(VideoFrameHeader, Bytes)> {
        self.advance_over_dropped_disposable();
        let expected = self.next_expected_frame?;
        let (_, header, payload) = self.buffered.remove(&expected)?;
        self.next_expected_frame = Some(expected.wrapping_add(1));
        self.advance_over_dropped_disposable();
        self.sync_gap_timer_from_oldest();
        Some((header, payload))
    }

    #[cfg(test)]
    fn next_gap_deadline(&self) -> Option<Instant> {
        self.next_gap_deadline_with(VIDEO_REORDER_TIMEOUT)
    }

    pub(crate) fn next_gap_deadline_with(&self, timeout: Duration) -> Option<Instant> {
        if self.buffered.is_empty() {
            return None;
        }
        self.gap_started_at.map(|t| t + timeout)
    }

    #[cfg(test)]
    fn pop_timed_out(&mut self, now: Instant) -> Option<(VideoFrameHeader, Bytes)> {
        self.pop_timed_out_with(now, VIDEO_REORDER_TIMEOUT)
    }

    pub(crate) fn pop_timed_out_with(
        &mut self,
        now: Instant,
        timeout: Duration,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        if let Some(ready) = self.pop_ready() {
            return Some(ready);
        }
        let started = self.gap_started_at?;
        if now.saturating_duration_since(started) < timeout {
            return None;
        }
        // Strictly drain within `self.latest_gop`; NEVER promote `latest_gop` on non-IDR frames.
        let (fid, (_, header, payload)) = self.buffered.pop_first()?;
        self.next_expected_frame = Some(fid.wrapping_add(1));
        self.advance_over_dropped_disposable();
        self.gap_started_at = self
            .buffered
            .first_key_value()
            .map(|(_, (ts, _, _))| (*ts).max(now));
        Some((header, payload))
    }

    pub(crate) fn should_accept_header(&self, header: &VideoFrameHeader) -> bool {
        if header.is_keyframe() && header.gop_id >= self.latest_gop {
            return true;
        }
        if header.gop_id < self.latest_gop {
            return false;
        }
        if header.gop_id == self.latest_gop
            && let Some(expected) = self.next_expected_frame
            && header.frame_id < expected
        {
            return false;
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn push(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        self.push_at(Instant::now(), header, payload)
    }

    pub(crate) fn push_at(
        &mut self,
        now: Instant,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        if header.is_keyframe() && header.gop_id >= self.latest_gop {
            // Keep any delta frames from this exact new GOP that arrived slightly ahead of the IDR,
            // and drop everything from obsolete older GOPs.
            let new_gop = header.gop_id;
            let key_fid = header.frame_id;
            if new_gop == self.latest_gop {
                self.buffered.retain(|&f, _| f > key_fid);
            } else {
                self.buffered.clear();
            }
            let old_future = std::mem::take(&mut self.future_gop_buffered);
            for ((g, f), item) in old_future {
                if g == new_gop && f > key_fid {
                    self.buffered.insert(f, item);
                } else if g > new_gop {
                    self.future_gop_buffered.insert((g, f), item);
                }
            }
            self.dropped_disposable
                .retain(|&(g, f)| (g == new_gop && f > key_fid) || g > new_gop);
            self.latest_gop = new_gop;
            self.next_expected_frame = Some(key_fid.wrapping_add(1));
            self.advance_over_dropped_disposable();
            self.gap_started_at = if self.buffered.is_empty() {
                None
            } else {
                Some(now)
            };
            return Some((header, payload));
        }

        if header.gop_id < self.latest_gop {
            return None;
        }

        if header.gop_id == self.latest_gop {
            self.advance_over_dropped_disposable();
            match self.next_expected_frame {
                None => {
                    self.next_expected_frame = Some(header.frame_id.wrapping_add(1));
                    self.advance_over_dropped_disposable();
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id == expected => {
                    self.next_expected_frame = Some(expected.wrapping_add(1));
                    self.advance_over_dropped_disposable();
                    self.sync_gap_timer_from_oldest();
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id < expected => {
                    return None;
                }
                Some(_) => {}
            }

            // Out-of-order P-frame within the current GOP (`self.latest_gop`).
            self.buffered
                .insert(header.frame_id, (now, header, payload));
            self.sync_gap_timer_from_oldest();
            if self.buffered.len() > MAX_VIDEO_REORDER_FRAMES
                && let Some((fid, (_, hdr, pay))) = self.buffered.pop_first()
            {
                self.next_expected_frame = Some(fid.wrapping_add(1));
                self.advance_over_dropped_disposable();
                self.gap_started_at = self
                    .buffered
                    .first_key_value()
                    .map(|(_, (ts, _, _))| (*ts).max(now));
                return Some((hdr, pay));
            }
            return None;
        }

        // Non-keyframe delta from a future GOP (`header.gop_id > self.latest_gop`) that beat its
        // IDR. Hold in bounded `future_gop_buffered` without arming `gap_started_at` and NEVER
        // promote `latest_gop` or emit ahead of the matching IDR.
        let key = (header.gop_id, header.frame_id);
        if let std::collections::btree_map::Entry::Occupied(mut e) =
            self.future_gop_buffered.entry(key)
        {
            e.insert((now, header, payload));
            return None;
        }
        if self.future_gop_buffered.len() >= MAX_VIDEO_REORDER_FRAMES {
            if let Some(&(min_gop, _)) = self.future_gop_buffered.keys().next() {
                if min_gop < header.gop_id {
                    self.future_gop_buffered.pop_first();
                    self.future_gop_buffered.insert(key, (now, header, payload));
                } else if let Some(&max_key) = self.future_gop_buffered.keys().next_back()
                    && key < max_key
                {
                    self.future_gop_buffered.pop_last();
                    self.future_gop_buffered.insert(key, (now, header, payload));
                }
            }
            return None;
        }
        self.future_gop_buffered.insert(key, (now, header, payload));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abr::{self, AbrAction, AbrController, TransportStatsSample};
    use crate::framing::{
        REF_FRAME_STALL_MS, VIDEO_REORDER_TIMEOUT_MAX, compute_rtc_video_reorder_timeout,
        compute_video_reorder_timeout,
    };
    use crate::{VelaServer, connect_race};
    use std::sync::Arc;
    use vela_protocol::{ControlMessage, VIDEO_FLAG_KEYFRAME, VideoCodec};

    #[test]
    fn video_reorder_buffer_heals_out_of_order_p_frames_and_new_gop_races() {
        let make_hdr = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 16_666,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        let mut buf = VideoReorderBuffer::default();
        // Receive IDR gop=1 frame=1
        let f1 = buf
            .push(make_hdr(1, 1, true), Bytes::from_static(b"idr1"))
            .expect("idr immediate");
        assert_eq!(f1.0.frame_id, 1);

        // Frame 3 arrives slightly before Frame 2 over Wi-Fi: must wait cleanly
        assert!(
            buf.push(make_hdr(1, 3, false), Bytes::from_static(b"p3"))
                .is_none()
        );
        // Frame 2 arrives: delivered immediately, then pop_ready yields Frame 3 in strict order
        let f2 = buf
            .push(make_hdr(1, 2, false), Bytes::from_static(b"p2"))
            .expect("frame 2 immediate");
        assert_eq!(f2.0.frame_id, 2);
        let f3 = buf.pop_ready().expect("frame 3 released in order");
        assert_eq!(f3.0.frame_id, 3);
        assert!(buf.pop_ready().is_none());

        // New GOP race: P-frame (gop=2, frame=11) arrives before IDR (gop=2, frame=10)
        assert!(
            buf.push(make_hdr(2, 11, false), Bytes::from_static(b"g2p11"))
                .is_none()
        );
        let f10 = buf
            .push(make_hdr(2, 10, true), Bytes::from_static(b"g2idr10"))
            .expect("gop 2 idr immediate");
        assert_eq!((f10.0.gop_id, f10.0.frame_id), (2, 10));
        let f11 = buf
            .pop_ready()
            .expect("gop 2 p11 preserved and delivered right after idr");
        assert_eq!((f11.0.gop_id, f11.0.frame_id), (2, 11));

        // Obsolete GOP 1 frame is rejected outright
        assert!(!buf.should_accept_header(&make_hdr(1, 99, false)));

        // Genuine gap exceeding MAX_VIDEO_REORDER_FRAMES drains without deadlocking
        for fid in 13..=(13 + MAX_VIDEO_REORDER_FRAMES as u32) {
            let res = buf.push(make_hdr(2, fid, false), Bytes::from_static(b"gap"));
            if fid < 13 + MAX_VIDEO_REORDER_FRAMES as u32 {
                assert!(res.is_none());
            } else {
                let drained = res.expect("overflow must drain lowest frame");
                assert_eq!(drained.0.frame_id, 13);
            }
        }
    }

    #[test]
    fn video_reorder_buffer_skips_disposable_in_0ms_and_times_out_within_dynamic_window() {
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();
        assert_eq!(
            buf.push_at(
                t0,
                make(1, 1, VIDEO_FLAG_KEYFRAME),
                Bytes::from_static(b"idr")
            )
            .unwrap()
            .0
            .frame_id,
            1
        );

        // Frame 3 arrives while disposable frame 2 is missing -> buffers briefly
        assert!(
            buf.push_at(t0, make(1, 3, 0), Bytes::from_static(b"p3"))
                .is_none()
        );
        // Sender resets disposable frame 2 -> 0ms skip immediately releases frame 3!
        buf.mark_disposable_dropped(1, 2);
        let f3 = buf
            .pop_ready()
            .expect("disposable skip must release frame 3 immediately with 0ms stall");
        assert_eq!(f3.0.frame_id, 3);
        assert!(buf.next_gap_deadline().is_none());

        // Now frame 5 arrives while frame 4 is missing (no reset signal):
        assert!(
            buf.push_at(t0, make(1, 5, 0), Bytes::from_static(b"p5"))
                .is_none()
        );
        assert!(buf.pop_timed_out(t0 + Duration::from_millis(5)).is_none());
        let f5 = buf
            .pop_timed_out(t0 + VIDEO_REORDER_TIMEOUT)
            .expect("80ms min reorder timeout must release frame 5 without waiting 16 frames");
        assert_eq!(f5.0.frame_id, 5);
    }

    #[test]
    fn chaos_packet_loss_jitter_rtt_shift_abr2_and_reorder_recovery() {
        use vela_protocol::VIDEO_FLAG_DISPOSABLE;

        // Part 1: Multi-phase deterministic network chaos simulation for ABR 2.0
        // Phases:
        //   0..12:  Clean 3ms LAN -> fast ramp to 50 Mbps / 120 fps
        //  12..24:  Roaming onto 52ms 5G with +/-6ms jitter + 4% packet-loss burst -> safe step-down
        //  24..120: Stabilized 50ms 5G with +/-3ms jitter, 0% loss -> 20s sliding window re-anchors & recovers
        // 120..145: Return to 4ms Wi-Fi -> rapid re-acceleration back to 120 fps
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut now = Instant::now();
        let mut state: u64 = 0xCAFE_BABE_1234_5678;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut lan_peak = 0u32;
        for _ in 0..12 {
            now += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(3),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
            lan_peak = lan_peak.max(act.target_bitrate_kbps);
        }
        assert_eq!(lan_peak, 50_000, "clean LAN startup must hit 50 Mbps");

        let mut chaos_min = u32::MAX;
        for _ in 0..12 {
            now += Duration::from_millis(250);
            let jitter_ms = next_u64() % 12;
            let act = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(48 + jitter_ms),
                    sent_packets_delta: 150,
                    lost_packets_delta: 6, // 4% packet loss
                    congestion_events_delta: 2,
                    ..Default::default()
                },
                false,
            );
            assert!(
                act.target_bitrate_kbps >= abr::ABR_MIN_KBPS
                    && act.target_bitrate_kbps <= abr::ABR_HARD_MAX_KBPS
            );
            chaos_min = chaos_min.min(act.target_bitrate_kbps);
        }
        assert!(
            chaos_min < 15_000,
            "4% loss + 50ms jump must throttle aggressively: got min {chaos_min}"
        );

        let mut five_g_recovered = AbrAction {
            target_bitrate_kbps: 0,
            target_fps: 30,
        };
        for _ in 0..110 {
            now += Duration::from_millis(250);
            let jitter_ms = next_u64() % 4;
            five_g_recovered = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(49 + jitter_ms),
                    sent_packets_delta: 180,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert!(
            abr.baseline_rtt_ms() >= 48.0 && abr.baseline_rtt_ms() <= 54.0,
            "sliding-window baseline must re-anchor to ~50ms on 5G, got {}",
            abr.baseline_rtt_ms()
        );
        assert!(
            five_g_recovered.target_bitrate_kbps >= 18_000,
            "ABR 2.0 must recover cleanly on jittery zero-loss 5G: got {:?}",
            five_g_recovered
        );
        assert_eq!(
            five_g_recovered.target_fps, 120,
            "clean 50ms 5G path must restore 120fps once queuing inflation settles"
        );

        // Part 2: Deterministic 300-frame chaos schedule through VideoReorderBuffer:
        // out-of-order arrivals, disposable resets (0ms skip), reference losses (80–200ms timeout),
        // and GOP IDR fences (obsolete GOP frames dropped cleanly).
        let mut reorder = VideoReorderBuffer::default();
        let mut sim_t = Instant::now();
        let mut delivered: Vec<(u32, u32, bool)> = Vec::new();
        let mut last_gop = 0u32;
        let mut last_fid = 0u32;

        let mk = |gop_id: u32, frame_id: u32, flags: u8| {
            (
                VideoFrameHeader {
                    gop_id,
                    frame_id,
                    pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags,
                },
                Bytes::from_static(b"chaos-frame"),
            )
        };

        for gop in 1u32..=6 {
            // Deliver IDR at frame 0 (plus occasionally inject an obsolete frame from gop - 1)
            let (idr, idr_data) = mk(gop, 0, VIDEO_FLAG_KEYFRAME);
            if let Some((h, _)) = reorder.push_at(sim_t, idr, idr_data) {
                delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
            }
            if gop > 1 {
                // Late obsolete frame from previous GOP MUST be dropped silently
                let (stale, stale_data) = mk(gop - 1, 99, 0);
                assert!(reorder.push_at(sim_t, stale, stale_data).is_none());
            }

            // Build 48 frames in this GOP with deterministic reordering, disposable resets & drops
            let mut batch: Vec<(u32, u8, bool, bool)> = (1u32..=48)
                .map(|fid| {
                    let roll = next_u64() % 20;
                    let is_disp = fid % 3 == 0;
                    let flags = if is_disp { VIDEO_FLAG_DISPOSABLE } else { 0 };
                    let drop_disp = is_disp && roll < 4; // 20% disposable resets
                    let drop_ref = !is_disp && roll == 19; // 5% non-disposable loss
                    (fid, flags, drop_disp, drop_ref)
                })
                .collect();

            // Locally swap adjacent pairs deterministically to simulate Wi-Fi stream reordering
            for idx in (0..batch.len().saturating_sub(1)).step_by(3) {
                if (next_u64() & 1) == 1 {
                    batch.swap(idx, idx + 1);
                }
            }

            for (fid, flags, drop_disp, drop_ref) in batch {
                sim_t += Duration::from_millis(4);
                if drop_disp {
                    reorder.mark_disposable_dropped(gop, fid);
                } else if !drop_ref {
                    let (hdr, data) = mk(gop, fid, flags);
                    if let Some((h, _)) = reorder.push_at(sim_t, hdr, data) {
                        delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
                    }
                }
                while let Some((h, _)) =
                    reorder.pop_ready().or_else(|| reorder.pop_timed_out(sim_t))
                {
                    delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
                }
            }

            // Advance past VIDEO_REORDER_TIMEOUT to flush any trailing buffered gap before next GOP IDR
            sim_t += VIDEO_REORDER_TIMEOUT;
            while let Some((h, _)) = reorder.pop_ready().or_else(|| reorder.pop_timed_out(sim_t)) {
                delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
            }
        }

        // Invariant check: delivered frames MUST be strictly monotonic in (gop_id, frame_id)
        // and every GOP IDR must have been delivered without hanging!
        assert!(
            delivered.len() >= 200,
            "expected >=200 delivered frames under chaos, got {}",
            delivered.len()
        );
        let mut idrs = 0usize;
        for (gop, fid, is_idr) in delivered {
            if is_idr {
                idrs += 1;
            }
            assert!(
                (gop, fid) > (last_gop, last_fid) || (last_gop == 0 && last_fid == 0),
                "out-of-order frame delivered: ({gop}, {fid}) after ({last_gop}, {last_fid})"
            );
            last_gop = gop;
            last_fid = fid;
        }
        assert_eq!(idrs, 6, "all 6 GOP IDRs must be delivered");
    }

    #[test]
    fn video_reorder_buffer_never_promotes_latest_gop_on_non_idr_timeout_or_overflow() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();

        // 1. Establish GOP 1 with IDR (1, 0)
        let f10 = buf
            .push_at(t0, make(1, 0, true), Bytes::from_static(b"g1-idr"))
            .expect("gop 1 IDR must emit immediately");
        assert_eq!((f10.0.gop_id, f10.0.frame_id), (1, 0));
        assert_eq!(buf.latest_gop, 1);

        // 2. Future-GOP P-frame (2, 1) arrives before IDR (2, 0)
        assert!(
            buf.push_at(t0, make(2, 1, false), Bytes::from_static(b"g2-p1"))
                .is_none()
        );
        assert_eq!(buf.latest_gop, 1);
        assert!(
            buf.next_gap_deadline_with(VIDEO_REORDER_TIMEOUT_MAX)
                .is_none(),
            "future-GOP deltas must not arm current-GOP gap timer"
        );

        // 3. Advance clock well past VIDEO_REORDER_TIMEOUT_MAX before (2, 0) IDR arrives:
        //    pop_timed_out_with MUST NOT promote latest_gop or emit (2, 1) ahead of IDR!
        let t_late = t0 + VIDEO_REORDER_TIMEOUT_MAX + Duration::from_millis(100);
        assert!(
            buf.pop_timed_out_with(t_late, VIDEO_REORDER_TIMEOUT_MAX)
                .is_none(),
            "pop_timed_out_with must never emit future-GOP non-IDR frame"
        );
        assert_eq!(
            buf.latest_gop, 1,
            "latest_gop must remain 1 until a real IDR for GOP 2 arrives"
        );

        // 4. Even flooding > MAX_VIDEO_REORDER_FRAMES future-GOP P-frames without IDR
        //    must NEVER promote latest_gop or emit any non-IDR frame!
        for fid in 2..=(MAX_VIDEO_REORDER_FRAMES as u32 + 12) {
            assert!(
                buf.push_at(t_late, make(2, fid, false), Bytes::from_static(b"g2-p"))
                    .is_none(),
                "future-GOP overflow must never emit non-IDR frame fid={fid}"
            );
            assert_eq!(buf.latest_gop, 1);
        }
        assert!(buf.future_gop_buffered.len() <= MAX_VIDEO_REORDER_FRAMES);

        // 5. Delayed IDR (2, 0) arrives: delivers (2, 0) first, then (2, 1) in strict order!
        let f20 = buf
            .push_at(t_late, make(2, 0, true), Bytes::from_static(b"g2-idr"))
            .expect("gop 2 IDR must emit immediately");
        assert_eq!((f20.0.gop_id, f20.0.frame_id), (2, 0));
        assert_eq!(buf.latest_gop, 2);

        let f21 = buf
            .pop_ready()
            .expect("buffered (2, 1) must be delivered strictly after (2, 0) IDR");
        assert_eq!((f21.0.gop_id, f21.0.frame_id), (2, 1));
    }

    #[tokio::test]
    async fn send_video_state_recovers_gop_0_stall_and_aborts_obsolete_open_uni_race() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        // Part 1: Verify gop_id = 0 stall (> REF_FRAME_STALL_MS) sets needs_idr = true exactly once
        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(20);
        let (ep0, needs_idr_0) = state
            .prepare_frame(&make(0, 0, true), t0, rtt)
            .expect("gop 0 IDR must be accepted");
        assert!(!needs_idr_0);
        assert_eq!(state.active_gop, Some(0));

        // Simulate an unfinished in-flight non-keyframe reference frame on GOP 0
        let stalled_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let stalled_abort = stalled_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 0,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: stalled_abort.clone(),
        });

        let t_stalled = t0 + Duration::from_millis(REF_FRAME_STALL_MS + 50);
        let (ep1, needs_idr_1) = state
            .prepare_frame(&make(0, 1, false), t_stalled, rtt)
            .expect("gop 0 P-frame must be accepted");
        assert_eq!(ep1, ep0);
        assert!(
            needs_idr_1,
            "stalled reference frame on gop_id=0 (> REF_FRAME_STALL_MS) MUST set needs_idr=true"
        );

        // Subsequent P-frame still on GOP 0 must NOT re-fire duplicate IDR signal
        let (_, needs_idr_dup) = state
            .prepare_frame(
                &make(0, 2, false),
                t_stalled + Duration::from_millis(20),
                rtt,
            )
            .unwrap();
        assert!(
            !needs_idr_dup,
            "GOP 0 must signal needs_idr at most once per GOP"
        );
        stalled_abort.abort();

        // Part 2: Real QUIC loopback race — obsolete gop=1 P-frame awaiting open_uni() while
        // gop=2 IDR completes MUST be reset/aborted rather than transmitted.
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (srv_done_tx, srv_done_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server.accept().await.expect("accept"));
            let _ = sess.recv_control().await.unwrap();

            // Send initial GOP 1 IDR so active_gop = Some(1)
            sess.send_video_frame(make(1, 0, true), Bytes::from_static(b"g1-idr"))
                .await
                .unwrap();

            // Start GOP 1 P-frame (1, 1) and pause it right before `open_uni().await`
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
            let sess_p = sess.clone();
            let p_task = tokio::spawn(async move {
                sess_p
                    .send_video_frame_inner(
                        make(1, 1, false),
                        Bytes::from_static(b"STALE_GOP1_P1_MUST_NOT_TRANSMIT"),
                        Some((entered_tx, release_rx)),
                    )
                    .await
                    .unwrap()
            });

            // Wait until gop=1 P-frame has unlocked send_video_state before open_uni()
            entered_rx.await.unwrap();

            // Concurrently send GOP 2 IDR -> bumps active_gop to Some(2) & increments gop_epoch!
            sess.send_video_frame(make(2, 0, true), Bytes::from_static(b"g2-idr"))
                .await
                .unwrap();

            // Now release the stalled gop=1 P-frame -> it opens uni-stream, sees obsolete epoch,
            // and MUST reset it without transmitting payload or inserting into in_flight!
            let _ = release_tx.send(());
            p_task.await.unwrap();
            assert!(
                sess.send_video_state
                    .lock()
                    .await
                    .in_flight
                    .iter()
                    .all(|item| item.gop_id >= 2),
                "obsolete gop=1 stream must never be registered in in_flight under gop=2"
            );

            // Also send GOP 2 P-frame (2, 1) so client sees clean GOP 2 continuation
            sess.send_video_frame(make(2, 1, false), Bytes::from_static(b"g2-p1"))
                .await
                .unwrap();

            let _ = srv_done_rx.await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        let mut received = Vec::new();
        while received.len() < 3 {
            if let ReceivedMedia::Video { header, payload } =
                tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                    .await
                    .unwrap()
                    .unwrap()
            {
                assert_ne!(
                    &payload[..],
                    b"STALE_GOP1_P1_MUST_NOT_TRANSMIT",
                    "obsolete gop=1 frame racing open_uni() behind gop=2 IDR must NEVER be transmitted"
                );
                received.push((header.gop_id, header.frame_id));
                if (header.gop_id, header.frame_id) == (2, 1) {
                    break;
                }
            }
        }
        assert!(
            received.contains(&(2, 0)),
            "gop=2 IDR must arrive: {received:?}"
        );
        assert!(
            received.contains(&(2, 1)),
            "gop=2 P1 must arrive: {received:?}"
        );
        assert!(
            !received.contains(&(1, 1)),
            "obsolete (1, 1) must never arrive: {received:?}"
        );

        let _ = srv_done_tx.send(());
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn send_video_state_idr_budget_exempts_draining_idr_and_aborts_expired_idr() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 33_333,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        // Formula sanity: max(600ms, 4*rtt + payload/150_000 B/s) clamped to [600ms, 1800ms].
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(5), 10_000),
            600
        );
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(50), 120_000),
            1_000
        );
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(60), 350 * 1024),
            1_800
        );

        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);

        // Start GOP 1 with an actively draining 350 KB IDR (budget = 1800ms).
        let (_, needs_idr_0) = state.prepare_frame(&make(1, 0, true), t0, rtt).unwrap();
        assert!(!needs_idr_0);
        let idr_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let idr_abort = idr_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: true,
            is_disposable: false,
            payload_bytes: 350 * 1024,
            started_at: t0,
            abort_handle: idr_abort.clone(),
        });

        // Push a P-frame at t0 + 33ms queued behind the actively draining IDR.
        let p_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort = p_task.abort_handle();
        let (_, needs_idr_p1) = state
            .prepare_frame(&make(1, 1, false), t0 + Duration::from_millis(33), rtt)
            .unwrap();
        assert!(!needs_idr_p1);
        state.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 12 * 1024,
            started_at: t0 + Duration::from_millis(33),
            abort_handle: p_abort.clone(),
        });

        // Well past REF_FRAME_STALL_MS (200ms) while 350 KB IDR is still within 1800ms budget:
        // MUST NOT falsely flag needs_idr!
        for elapsed_ms in [250u64, 600, 1_200, 1_750] {
            let (_, needs_idr) = state
                .prepare_frame(
                    &make(1, 2, false),
                    t0 + Duration::from_millis(elapsed_ms),
                    rtt,
                )
                .unwrap();
            assert!(
                !needs_idr,
                "actively draining 350 KB IDR must not trigger false stall at {elapsed_ms}ms"
            );
        }

        // If a replacement GOP 2 IDR arrives at t0 + 400ms while GOP 1's IDR is still within its
        // budget, GOP 1's obsolete P-frame is aborted immediately, while GOP 1's actively draining
        // IDR is NOT aborted with RESET_STREAM(1)!
        let (_, needs_idr_g2) = state
            .prepare_frame(&make(2, 0, true), t0 + Duration::from_millis(400), rtt)
            .unwrap();
        assert!(!needs_idr_g2);
        tokio::task::yield_now().await;
        assert!(
            p_abort.is_finished(),
            "obsolete GOP 1 P-frame must be aborted on GOP 2 IDR"
        );
        assert!(
            !idr_abort.is_finished(),
            "actively draining GOP 1 IDR within budget must NOT be aborted on GOP 2 IDR"
        );
        assert_eq!(state.draining_prior_idrs.len(), 1);
        assert!(state.in_flight.iter().all(|item| item.gop_id >= 2));

        // Once GOP 1's prior IDR exceeds its 1800ms budget, it IS cleanly aborted without blaming GOP 2.
        let (_, needs_idr_g2_p1) = state
            .prepare_frame(&make(2, 1, false), t0 + Duration::from_millis(1_850), rtt)
            .unwrap();
        assert!(!needs_idr_g2_p1);
        tokio::task::yield_now().await;
        assert!(
            idr_abort.is_finished(),
            "prior IDR past its 1800ms budget must be aborted"
        );
        assert!(state.draining_prior_idrs.is_empty());

        // Conversely, an active GOP 2 IDR that truly stalls past its 1800ms budget MUST flag needs_idr.
        let stalled_idr = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let stalled_idr_abort = stalled_idr.abort_handle();
        let t_g2 = t0 + Duration::from_millis(2_000);
        state.in_flight.push(InFlightStream {
            gop_id: 2,
            is_keyframe: true,
            is_disposable: false,
            payload_bytes: 350 * 1024,
            started_at: t_g2,
            abort_handle: stalled_idr_abort.clone(),
        });
        let (_, stalled_past_budget) = state
            .prepare_frame(&make(2, 2, false), t_g2 + Duration::from_millis(1_850), rtt)
            .unwrap();
        assert!(
            stalled_past_budget,
            "stalled active IDR exceeding its 1800ms budget must trigger needs_idr"
        );
        stalled_idr_abort.abort();
    }

    #[tokio::test]
    async fn send_video_state_fences_gop_zero_and_throttles_idr_once_per_gop() {
        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(20);
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        // First GOP starting at gop_id = 0 MUST initialize active_gop = Some(0)
        assert!(
            !state
                .prepare_frame(&make(0, 0, VIDEO_FLAG_KEYFRAME), t0, rtt)
                .expect("gop 0 IDR must be accepted")
                .1
        );
        assert_eq!(state.active_gop, Some(0));

        let stalled_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let stalled_abort = stalled_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 0,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: stalled_abort.clone(),
        });

        // After REF_FRAME_STALL_MS on gop_id = 0, MUST emit needs_idr exactly ONCE
        let t_stalled = t0 + Duration::from_millis(REF_FRAME_STALL_MS + 10);
        assert!(
            state
                .prepare_frame(&make(0, 1, 0), t_stalled, rtt)
                .expect("gop 0 P-frame must be accepted")
                .1,
            "gop_id == 0 reference stall MUST trigger needs_idr"
        );
        assert!(
            !state
                .prepare_frame(&make(0, 2, 0), t_stalled + Duration::from_millis(10), rtt)
                .expect("second gop 0 P-frame must be accepted")
                .1,
            "second stalled check in the same GOP MUST NOT storm IDR requests"
        );

        // New IDR with gop_id = 1 aborts obsolete gop 0 stream and re-arms IDR signaling
        assert!(
            !state
                .prepare_frame(
                    &make(1, 3, VIDEO_FLAG_KEYFRAME),
                    t_stalled + Duration::from_millis(20),
                    rtt,
                )
                .expect("gop 1 IDR must be accepted")
                .1
        );
        assert_eq!(state.active_gop, Some(1));
        assert!(state.in_flight.is_empty());
        let _ = stalled_task.await;
    }

    #[tokio::test]
    async fn send_video_state_high_rtt_150ms_and_240ms_p_frame_retransmit_no_false_idr_storm() {
        // Formula sanity across LAN, 5G, and intercontinental WAN RTTs:
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(2)),
            200
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(20)),
            200
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(60)),
            240
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(150)),
            510
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(240)),
            780
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(400)),
            900
        );

        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(20)),
            80
        );
        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(150)),
            190
        );
        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(240)),
            280
        );

        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 16_667,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        // Case 1: 150ms RTT with 1 QUIC retransmit (~320ms in flight, > old 200ms REF_FRAME_STALL_MS
        // but < 510ms adaptive budget) MUST NOT trigger needs_idr!
        let mut state_150 = SendVideoState::default();
        let t0 = Instant::now();
        let rtt_150 = Duration::from_millis(150);
        assert!(
            !state_150
                .prepare_frame(&make(1, 0, VIDEO_FLAG_KEYFRAME), t0, rtt_150)
                .unwrap()
                .1
        );
        let p_task_150 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort_150 = p_task_150.abort_handle();
        let disp_task_150 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let disp_abort_150 = disp_task_150.abort_handle();
        state_150.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: p_abort_150.clone(),
        });
        state_150.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: true,
            payload_bytes: 6 * 1024,
            started_at: t0,
            abort_handle: disp_abort_150.clone(),
        });

        // At 160ms (> 1 RTT), disposable frame must still be alive (< 190ms budget)
        let (_, needs_idr_160) = state_150
            .prepare_frame(&make(1, 2, 0), t0 + Duration::from_millis(160), rtt_150)
            .unwrap();
        assert!(!needs_idr_160);
        tokio::task::yield_now().await;
        assert!(
            !disp_abort_150.is_finished(),
            "disposable frame at 150ms RTT must survive 1 RTT (160ms < 190ms)"
        );

        // At 320ms (1 retransmit on 150ms RTT), reference P-frame must NOT trigger false IDR storm;
        // disposable frame (> 190ms) is pruned cleanly.
        let (_, needs_idr_320) = state_150
            .prepare_frame(&make(1, 3, 0), t0 + Duration::from_millis(320), rtt_150)
            .unwrap();
        assert!(
            !needs_idr_320,
            "150ms RTT + 1 retransmit (320ms < 510ms) must NOT falsely flag needs_idr"
        );
        tokio::task::yield_now().await;
        assert!(disp_abort_150.is_finished());

        // Past 510ms budget (520ms), genuine stall triggers needs_idr once
        let (_, needs_idr_520) = state_150
            .prepare_frame(&make(1, 4, 0), t0 + Duration::from_millis(520), rtt_150)
            .unwrap();
        assert!(
            needs_idr_520,
            "stall past 510ms budget at 150ms RTT must flag needs_idr"
        );
        p_abort_150.abort();

        // Case 2: 240ms RTT with 1 QUIC retransmit (~520ms in flight < 780ms budget) MUST NOT trigger needs_idr!
        let mut state_240 = SendVideoState::default();
        let rtt_240 = Duration::from_millis(240);
        assert!(
            !state_240
                .prepare_frame(&make(1, 0, VIDEO_FLAG_KEYFRAME), t0, rtt_240)
                .unwrap()
                .1
        );
        let p_task_240 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort_240 = p_task_240.abort_handle();
        state_240.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: p_abort_240.clone(),
        });
        for elapsed_ms in [250u64, 480, 540, 750] {
            let (_, needs_idr) = state_240
                .prepare_frame(
                    &make(1, 2, 0),
                    t0 + Duration::from_millis(elapsed_ms),
                    rtt_240,
                )
                .unwrap();
            assert!(
                !needs_idr,
                "240ms RTT P-frame at {elapsed_ms}ms (< 780ms budget) must NOT trigger false needs_idr"
            );
        }
        let (_, stalled_240) = state_240
            .prepare_frame(&make(1, 3, 0), t0 + Duration::from_millis(800), rtt_240)
            .unwrap();
        assert!(
            stalled_240,
            "stall past 780ms budget at 240ms RTT must flag needs_idr"
        );
        p_abort_240.abort();
    }

    #[test]
    fn rtc_video_reorder_timeout_accommodates_240ms_wan_nack_while_preserving_stream_bounds() {
        // StreamPerFrame bounds remain untouched ([80ms, 200ms])
        assert_eq!(
            compute_video_reorder_timeout(Duration::from_millis(2)),
            Duration::from_millis(80)
        );
        assert_eq!(
            compute_video_reorder_timeout(Duration::from_millis(240)),
            Duration::from_millis(200)
        );

        // VelaRtc reorder bounds stay strictly >= FrameReassembler's delivery_deadline (260..=750ms)
        // so 5G & 240ms WAN NACKs and slow-paced IDRs never trip premature decoder keyframe freezes.
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(2), Duration::ZERO),
            Duration::from_millis(280)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(60), Duration::from_millis(30)),
            Duration::from_millis(310)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(150), Duration::from_millis(5)),
            Duration::from_millis(505)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(240), Duration::from_millis(8)),
            Duration::from_millis(784)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(
                Duration::from_millis(400),
                Duration::from_millis(20)
            ),
            Duration::from_millis(800)
        );

        // Regression test: healing an older gap must re-anchor gap_started_at to the newer gap's
        // arrival timestamp rather than immediately expiring the newer gap!
        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();
        let mk = |fid: u32, is_idr: bool| VideoFrameHeader {
            gop_id: 1,
            frame_id: fid,
            pts_us: u64::from(fid) * 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::H264,
            flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
        };
        assert!(
            buf.push_at(t0, mk(0, true), Bytes::from_static(b"idr"))
                .is_some()
        );
        // Gap 1: fid 1 missing; fid 2 arrives at t0 + 20ms
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(20),
                mk(2, false),
                Bytes::from_static(b"f2")
            )
            .is_none()
        );
        // Gap 2: fid 3 missing; fid 4 arrives much later at t0 + 170ms
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(170),
                mk(4, false),
                Bytes::from_static(b"f4")
            )
            .is_none()
        );
        // Gap 1 heals at t0 + 180ms: fid 1 arrives and fid 2 drains cleanly
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(180),
                mk(1, false),
                Bytes::from_static(b"f1")
            )
            .is_some()
        );
        assert_eq!(buf.pop_ready().unwrap().0.frame_id, 2);
        // At t0 + 210ms (190ms after Gap 1, but ONLY 40ms after Gap 2 started at t0+170ms!),
        // fid 4 MUST NOT prematurely time out under a 180ms timeout!
        assert!(
            buf.pop_timed_out_with(t0 + Duration::from_millis(210), Duration::from_millis(180))
                .is_none(),
            "healing Gap 1 must re-anchor gap_started_at to Gap 2's arrival (t0+170ms)"
        );
        // At t0 + 350ms (180ms after t0 + 170ms), Gap 2 times out cleanly
        assert_eq!(
            buf.pop_timed_out_with(t0 + Duration::from_millis(350), Duration::from_millis(180))
                .unwrap()
                .0
                .frame_id,
            4
        );
    }

    #[test]
    fn stream_burst_pacer_bounds_500kb_oversized_idr_to_wifi_safe_rate_with_zero_small_frame_tax() {
        // 1. Small P-frames stay strictly 0.0ms zero-tax.
        let small_p_audio = compute_stream_burst_pacer_plan(
            STREAM_BURST_AUDIO_CHUNK_BYTES,
            false,
            true,
            40_000,
            120,
        );
        assert!(!small_p_audio.is_paced());
        assert_eq!(small_p_audio.total_spread, Duration::ZERO);

        let small_p_idle = compute_stream_burst_pacer_plan(
            STREAM_BURST_IDLE_CHUNK_BYTES,
            false,
            false,
            40_000,
            120,
        );
        assert!(!small_p_idle.is_paced());
        assert_eq!(small_p_idle.total_spread, Duration::ZERO);

        // 2. Normal <= 120 KiB IDRs stay fast (<= 12ms) and Wi-Fi-safe (<= 120 Mbps).
        let normal_idr = compute_stream_burst_pacer_plan(120 * 1024, true, true, 40_000, 120);
        assert!(normal_idr.is_paced());
        assert_eq!(normal_idr.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
        assert!(
            normal_idr.total_spread <= STREAM_BURST_MAX_IDR_SPREAD,
            "120 KiB normal IDR spread {:?} exceeded 12ms",
            normal_idr.total_spread
        );

        // 3. Real rc.7 oversized 503 KB & 448 KB Windows LAN IDRs MUST NOT be crushed into 12ms
        //    (335 Mbps peak burst!): must spread cleanly at <= 120 Mbps (<= 45ms) using 16 KiB chunks.
        for &(idr_bytes, target_kbps) in &[
            (503_028usize, 35_000u32),
            (503_028, 40_000),
            (503_028, 80_000),
            (448_792, 40_000),
            (600 * 1024, 45_000),
        ] {
            let plan = compute_stream_burst_pacer_plan(idr_bytes, true, true, target_kbps, 120);
            assert!(plan.is_paced());
            assert_eq!(plan.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
            assert!(
                plan.total_spread > STREAM_BURST_MAX_IDR_SPREAD,
                "oversized {idr_bytes}B IDR @ {target_kbps}k must not be crushed into 12ms ({:?})",
                plan.total_spread
            );
            assert!(
                plan.total_spread <= STREAM_BURST_MAX_OVERSIZED_IDR_SPREAD,
                "oversized {idr_bytes}B IDR spread {:?} exceeded 45ms cap",
                plan.total_spread
            );
            let effective_burst_kbps =
                ((idr_bytes as u128) * 8_000) / plan.total_spread.as_micros().max(1);
            assert!(
                effective_burst_kbps <= u128::from(STREAM_BURST_MAX_IDR_PACING_KBPS),
                "oversized {idr_bytes}B IDR @ {target_kbps}k burst rate {effective_burst_kbps} kbps exceeded {} kbps Wi-Fi-safe ceiling",
                STREAM_BURST_MAX_IDR_PACING_KBPS
            );
        }
    }
}
