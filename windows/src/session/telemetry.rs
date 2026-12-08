//! Zero-allocation opt-in Glass-to-Glass latency & frame telemetry (matching macOS Wave 2
//! `SessionTelemetry` / `ZeroAllocLatencyRing`).
//!
//! Disabled by default (`enabled == false`) so disabled sessions incur only a single relaxed
//! `AtomicBool` load on the hot path. When enabled, records capture+encode durations, QUIC RTT,
//! and `Ping` handler processing times into fixed-size stack-backed ring buffers (`N = 256`) with
//! zero heap allocations and exact nearest-rank `p50`/`p95`/`p99` percentile snapshots.

use serde::Serialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Fixed circular sample window per metric (zero heap allocation).
pub const LATENCY_RING_CAPACITY: usize = 256;

/// Nearest-rank latency percentiles in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LatencyPercentiles {
    pub count: usize,
    pub min_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// Fixed-capacity ring buffer storing microsecond samples inline with zero heap allocation on
/// [`Self::record`] or [`Self::percentiles`].
#[derive(Clone, Debug)]
pub struct ZeroAllocLatencyRing<const N: usize> {
    samples: [u64; N],
    head: usize,
    count: usize,
}

impl<const N: usize> Default for ZeroAllocLatencyRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> ZeroAllocLatencyRing<N> {
    pub const fn new() -> Self {
        Self {
            samples: [0; N],
            head: 0,
            count: 0,
        }
    }

    /// Appends one sample in O(1) with zero heap allocation, overwriting the oldest entry when full.
    #[inline]
    pub fn record(&mut self, sample_us: u64) {
        if N == 0 {
            return;
        }
        self.samples[self.head] = sample_us;
        self.head = (self.head + 1) % N;
        if self.count < N {
            self.count += 1;
        }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.count = 0;
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Computes exact nearest-rank `min`, `p50`, `p95`, `p99`, `max` using an inline stack buffer
    /// (zero heap allocations).
    pub fn percentiles(&self) -> LatencyPercentiles {
        let len = self.count;
        if len == 0 {
            return LatencyPercentiles::default();
        }
        let mut sorted = [0u64; N];
        sorted[..len].copy_from_slice(&self.samples[..len]);
        let slice = &mut sorted[..len];
        slice.sort_unstable();

        let pick = |pct: usize| -> u64 {
            let idx = (len * pct).div_ceil(100).saturating_sub(1).min(len - 1);
            slice[idx]
        };

        LatencyPercentiles {
            count: len,
            min_us: slice[0],
            p50_us: pick(50),
            p95_us: pick(95),
            p99_us: pick(99),
            max_us: slice[len - 1],
        }
    }
}

/// Complete Glass-to-Glass telemetry snapshot for diagnostics and HUD inspection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TelemetrySnapshot {
    pub enabled: bool,
    pub frames_recorded: u64,
    pub capture_encode: LatencyPercentiles,
    pub rtt: LatencyPercentiles,
    pub ping_processing: LatencyPercentiles,
}

#[derive(Default)]
struct TelemetryRings {
    capture_encode: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
    rtt: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
    ping_processing: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
}

/// Opt-in session latency tracker wired into capture encode completions and `Ping`/`Pong`.
pub struct SessionTelemetry {
    enabled: AtomicBool,
    frames_recorded: AtomicU64,
    rings: Mutex<TelemetryRings>,
}

impl Default for SessionTelemetry {
    fn default() -> Self {
        Self::new(false)
    }
}

impl SessionTelemetry {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            frames_recorded: AtomicU64::new(0),
            rings: Mutex::new(TelemetryRings::default()),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn record_encode_us(&self, encode_us: u64) {
        if !self.is_enabled() {
            return;
        }
        self.frames_recorded.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut rings) = self.rings.lock() {
            rings.capture_encode.record(encode_us);
        }
    }

    #[inline]
    pub fn record_rtt_us(&self, rtt_us: u64) {
        if !self.is_enabled() {
            return;
        }
        if let Ok(mut rings) = self.rings.lock() {
            rings.rtt.record(rtt_us);
        }
    }

    #[inline]
    pub fn record_ping_processing_us(&self, processing_us: u64) {
        if !self.is_enabled() {
            return;
        }
        if let Ok(mut rings) = self.rings.lock() {
            rings.ping_processing.record(processing_us);
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let enabled = self.is_enabled();
        let frames_recorded = self.frames_recorded.load(Ordering::Relaxed);
        let (capture_encode, rtt, ping_processing) = self
            .rings
            .lock()
            .map(|r| {
                (
                    r.capture_encode.percentiles(),
                    r.rtt.percentiles(),
                    r.ping_processing.percentiles(),
                )
            })
            .unwrap_or_default();
        TelemetrySnapshot {
            enabled,
            frames_recorded,
            capture_encode,
            rtt,
            ping_processing,
        }
    }

    pub fn reset(&self) {
        self.frames_recorded.store(0, Ordering::Relaxed);
        if let Ok(mut rings) = self.rings.lock() {
            rings.capture_encode.clear();
            rings.rtt.clear();
            rings.ping_processing.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_alloc_ring_computes_exact_nearest_rank_percentiles_and_wraps() {
        let mut ring = ZeroAllocLatencyRing::<100>::new();
        assert_eq!(ring.percentiles(), LatencyPercentiles::default());

        for v in 1..=100u64 {
            ring.record(v * 10);
        }
        let p = ring.percentiles();
        assert_eq!(p.count, 100);
        assert_eq!(p.min_us, 10);
        assert_eq!(p.p50_us, 500);
        assert_eq!(p.p95_us, 950);
        assert_eq!(p.p99_us, 990);
        assert_eq!(p.max_us, 1000);

        // Overwrite entire ring with 2000..2099 to verify wraparound drops old entries cleanly.
        for v in 0..100u64 {
            ring.record(2000 + v);
        }
        let wrapped = ring.percentiles();
        assert_eq!(wrapped.count, 100);
        assert_eq!(wrapped.min_us, 2000);
        assert_eq!(wrapped.p50_us, 2049);
        assert_eq!(wrapped.p99_us, 2098);
        assert_eq!(wrapped.max_us, 2099);
    }

    #[test]
    fn session_telemetry_opt_in_gate_ignores_samples_when_disabled() {
        let telemetry = SessionTelemetry::default();
        assert!(!telemetry.is_enabled());
        telemetry.record_encode_us(4200);
        telemetry.record_rtt_us(1500);
        telemetry.record_ping_processing_us(80);
        let off = telemetry.snapshot();
        assert!(!off.enabled);
        assert_eq!(off.frames_recorded, 0);
        assert_eq!(off.capture_encode.count, 0);
        assert_eq!(off.rtt.count, 0);

        telemetry.set_enabled(true);
        telemetry.record_encode_us(3000);
        telemetry.record_encode_us(5000);
        telemetry.record_rtt_us(1200);
        telemetry.record_ping_processing_us(45);
        let on = telemetry.snapshot();
        assert!(on.enabled);
        assert_eq!(on.frames_recorded, 2);
        assert_eq!(on.capture_encode.p50_us, 3000);
        assert_eq!(on.capture_encode.max_us, 5000);
        assert_eq!(on.rtt.p50_us, 1200);
        assert_eq!(on.ping_processing.p50_us, 45);
    }
}
