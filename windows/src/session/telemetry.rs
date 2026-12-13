//! Zero-allocation opt-in Glass-to-Glass latency & frame telemetry (matching macOS Wave 2
//! `SessionTelemetry` / `ZeroAllocLatencyRing`).
//!
//! Disabled by default (`enabled == false`) so disabled sessions incur only a single relaxed
//! `AtomicBool` load on the hot path. When enabled, records capture+encode durations, QUIC RTT,
//! and `Ping` handler processing times into fixed-size stack-backed ring buffers (`N = 256`) with
//! zero heap allocations and exact nearest-rank `p50`/`p95`/`p99` percentile snapshots.

use serde::Serialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// Environment variable that opts into Glass-to-Glass diagnostic telemetry (`VELA_DIAGNOSTICS=1`).
pub const DIAGNOSTICS_ENV_VAR: &str = "VELA_DIAGNOSTICS";

/// Schema version for redacted diagnostic JSON exports.
pub const TELEMETRY_REPORT_SCHEMA_VERSION: u32 = 1;

/// Fixed circular sample window per metric (zero heap allocation).
pub const LATENCY_RING_CAPACITY: usize = 256;

/// Parses a `VELA_DIAGNOSTICS` environment variable value cleanly (opt-in only).
pub fn parse_diagnostics_env(raw: Option<&str>) -> bool {
    let Some(val) = raw else {
        return false;
    };
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns `true` only when the user explicitly opted into diagnostics via `VELA_DIAGNOSTICS=1`.
pub fn diagnostics_enabled_from_env() -> bool {
    parse_diagnostics_env(std::env::var(DIAGNOSTICS_ENV_VAR).ok().as_deref())
}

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
    pub frames_dropped_disposable: u64,
    pub frames_dropped_reference: u64,
    pub queue_full_events: u64,
    pub target_hz: u16,
    pub actual_hz_x100: u32,
    pub capture_encode: LatencyPercentiles,
    pub rtt: LatencyPercentiles,
    pub ping_processing: LatencyPercentiles,
}

/// Redacted, strictly zero-PII diagnostic telemetry report suitable for JSON export or issue
/// reports (never contains IP addresses, hostnames, client names, pairing codes, tokens, or
/// clipboard content).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TelemetryReport {
    pub schema_version: u32,
    pub platform: &'static str,
    pub diagnostics_enabled: bool,
    pub frames_recorded: u64,
    pub frames_dropped_disposable: u64,
    pub frames_dropped_reference: u64,
    pub queue_full_events: u64,
    pub target_hz: u16,
    pub actual_hz: f64,
    pub capture_encode: LatencyPercentiles,
    pub rtt: LatencyPercentiles,
    pub ping_processing: LatencyPercentiles,
}

impl From<TelemetrySnapshot> for TelemetryReport {
    fn from(snap: TelemetrySnapshot) -> Self {
        Self {
            schema_version: TELEMETRY_REPORT_SCHEMA_VERSION,
            platform: "windows",
            diagnostics_enabled: snap.enabled,
            frames_recorded: snap.frames_recorded,
            frames_dropped_disposable: snap.frames_dropped_disposable,
            frames_dropped_reference: snap.frames_dropped_reference,
            queue_full_events: snap.queue_full_events,
            target_hz: snap.target_hz,
            actual_hz: f64::from(snap.actual_hz_x100) / 100.0,
            capture_encode: snap.capture_encode,
            rtt: snap.rtt,
            ping_processing: snap.ping_processing,
        }
    }
}

#[derive(Default)]
struct TelemetryRings {
    capture_encode: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
    rtt: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
    ping_processing: ZeroAllocLatencyRing<LATENCY_RING_CAPACITY>,
    first_frame_at: Option<Instant>,
    last_frame_at: Option<Instant>,
    window_frames: u64,
}

/// Opt-in session latency tracker wired into capture encode completions and `Ping`/`Pong`.
pub struct SessionTelemetry {
    enabled: AtomicBool,
    frames_recorded: AtomicU64,
    frames_dropped_disposable: AtomicU64,
    frames_dropped_reference: AtomicU64,
    queue_full_events: AtomicU64,
    target_hz: AtomicU32,
    actual_hz_x100: AtomicU32,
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
            frames_dropped_disposable: AtomicU64::new(0),
            frames_dropped_reference: AtomicU64::new(0),
            queue_full_events: AtomicU64::new(0),
            target_hz: AtomicU32::new(0),
            actual_hz_x100: AtomicU32::new(0),
            rings: Mutex::new(TelemetryRings::default()),
        }
    }

    /// Creates a `SessionTelemetry` instance gated strictly on `VELA_DIAGNOSTICS=1`.
    pub fn from_env() -> Self {
        Self::new(diagnostics_enabled_from_env())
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
        let now = Instant::now();
        if let Ok(mut rings) = self.rings.lock() {
            rings.capture_encode.record(encode_us);
            if rings.first_frame_at.is_none() {
                rings.first_frame_at = Some(now);
            }
            rings.last_frame_at = Some(now);
            rings.window_frames = rings.window_frames.saturating_add(1);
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

    #[inline]
    pub fn record_dropped_disposable(&self) {
        if !self.is_enabled() {
            return;
        }
        self.frames_dropped_disposable
            .fetch_add(1, Ordering::Relaxed);
        self.queue_full_events.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_dropped_reference(&self) {
        if !self.is_enabled() {
            return;
        }
        self.frames_dropped_reference
            .fetch_add(1, Ordering::Relaxed);
        self.queue_full_events.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_queue_full(&self) {
        if !self.is_enabled() {
            return;
        }
        self.queue_full_events.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn add_drop_counters(&self, disposable: u64, reference: u64, queue_full: u64) {
        if !self.is_enabled() {
            return;
        }
        if disposable > 0 {
            self.frames_dropped_disposable
                .fetch_add(disposable, Ordering::Relaxed);
        }
        if reference > 0 {
            self.frames_dropped_reference
                .fetch_add(reference, Ordering::Relaxed);
        }
        if queue_full > 0 {
            self.queue_full_events
                .fetch_add(queue_full, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn set_target_hz(&self, hz: u16) {
        if !self.is_enabled() {
            return;
        }
        self.target_hz.store(u32::from(hz), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_actual_hz(&self, hz: f64) {
        if !self.is_enabled() {
            return;
        }
        if !hz.is_finite() || hz <= 0.0 {
            self.actual_hz_x100.store(0, Ordering::Relaxed);
            return;
        }
        let centi = (hz.clamp(0.0, 1000.0) * 100.0).round() as u32;
        self.actual_hz_x100.store(centi, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_actual_hz_x100(&self, hz_x100: u32) {
        if !self.is_enabled() {
            return;
        }
        self.actual_hz_x100
            .store(hz_x100.min(100_000), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let enabled = self.is_enabled();
        let frames_recorded = self.frames_recorded.load(Ordering::Relaxed);
        let frames_dropped_disposable = self.frames_dropped_disposable.load(Ordering::Relaxed);
        let frames_dropped_reference = self.frames_dropped_reference.load(Ordering::Relaxed);
        let queue_full_events = self.queue_full_events.load(Ordering::Relaxed);
        let target_hz = self
            .target_hz
            .load(Ordering::Relaxed)
            .min(u32::from(u16::MAX)) as u16;
        let recorded_actual_x100 = self.actual_hz_x100.load(Ordering::Relaxed);
        let (capture_encode, rtt, ping_processing, fallback_actual_x100) = self
            .rings
            .lock()
            .map(|r| {
                let fallback_hz = match (r.first_frame_at, r.last_frame_at) {
                    (Some(first), Some(last)) if r.window_frames >= 2 => {
                        let elapsed = last.saturating_duration_since(first).as_secs_f64();
                        if elapsed >= 0.05 {
                            ((((r.window_frames - 1) as f64) / elapsed).clamp(0.0, 1000.0) * 100.0)
                                .round() as u32
                        } else {
                            0
                        }
                    }
                    _ => 0,
                };
                (
                    r.capture_encode.percentiles(),
                    r.rtt.percentiles(),
                    r.ping_processing.percentiles(),
                    fallback_hz,
                )
            })
            .unwrap_or_default();
        let actual_hz_x100 = if recorded_actual_x100 > 0 {
            recorded_actual_x100
        } else {
            fallback_actual_x100
        };
        TelemetrySnapshot {
            enabled,
            frames_recorded,
            frames_dropped_disposable,
            frames_dropped_reference,
            queue_full_events,
            target_hz,
            actual_hz_x100,
            capture_encode,
            rtt,
            ping_processing,
        }
    }

    /// Builds a strictly redacted, zero-PII [`TelemetryReport`].
    pub fn report(&self) -> TelemetryReport {
        TelemetryReport::from(self.snapshot())
    }

    /// Serializes the redacted [`TelemetryReport`] as compact JSON with zero PII.
    pub fn export_diagnostic_json(&self) -> String {
        serde_json::to_string(&self.report()).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn reset(&self) {
        self.frames_recorded.store(0, Ordering::Relaxed);
        self.frames_dropped_disposable.store(0, Ordering::Relaxed);
        self.frames_dropped_reference.store(0, Ordering::Relaxed);
        self.queue_full_events.store(0, Ordering::Relaxed);
        self.target_hz.store(0, Ordering::Relaxed);
        self.actual_hz_x100.store(0, Ordering::Relaxed);
        if let Ok(mut rings) = self.rings.lock() {
            rings.capture_encode.clear();
            rings.rtt.clear();
            rings.ping_processing.clear();
            rings.first_frame_at = None;
            rings.last_frame_at = None;
            rings.window_frames = 0;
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
        telemetry.record_dropped_disposable();
        telemetry.record_dropped_reference();
        telemetry.record_queue_full();
        telemetry.set_target_hz(120);
        telemetry.set_actual_hz(119.5);
        let off = telemetry.snapshot();
        assert!(!off.enabled);
        assert_eq!(off.frames_recorded, 0);
        assert_eq!(off.frames_dropped_disposable, 0);
        assert_eq!(off.frames_dropped_reference, 0);
        assert_eq!(off.queue_full_events, 0);
        assert_eq!(off.target_hz, 0);
        assert_eq!(off.actual_hz_x100, 0);
        assert_eq!(off.capture_encode.count, 0);
        assert_eq!(off.rtt.count, 0);

        telemetry.set_enabled(true);
        telemetry.record_encode_us(3000);
        telemetry.record_encode_us(5000);
        telemetry.record_rtt_us(1200);
        telemetry.record_ping_processing_us(45);
        telemetry.record_dropped_disposable();
        telemetry.record_dropped_reference();
        telemetry.set_target_hz(120);
        telemetry.set_actual_hz(118.75);
        let on = telemetry.snapshot();
        assert!(on.enabled);
        assert_eq!(on.frames_recorded, 2);
        assert_eq!(on.frames_dropped_disposable, 1);
        assert_eq!(on.frames_dropped_reference, 1);
        assert_eq!(on.queue_full_events, 2);
        assert_eq!(on.target_hz, 120);
        assert_eq!(on.actual_hz_x100, 11875);
        assert_eq!(on.capture_encode.p50_us, 3000);
        assert_eq!(on.capture_encode.max_us, 5000);
        assert_eq!(on.rtt.p50_us, 1200);
        assert_eq!(on.ping_processing.p50_us, 45);
    }

    #[test]
    fn diagnostics_env_parser_is_strictly_opt_in() {
        assert!(!parse_diagnostics_env(None));
        assert!(!parse_diagnostics_env(Some("")));
        assert!(!parse_diagnostics_env(Some("0")));
        assert!(!parse_diagnostics_env(Some("false")));
        assert!(!parse_diagnostics_env(Some("off")));
        assert!(parse_diagnostics_env(Some("1")));
        assert!(parse_diagnostics_env(Some(" true ")));
        assert!(parse_diagnostics_env(Some("YES")));
        assert!(parse_diagnostics_env(Some("On")));
    }

    #[test]
    fn exported_diagnostic_json_contains_exact_metrics_and_strictly_zero_pii() {
        let telemetry = SessionTelemetry::new(true);
        for v in 1..=20u64 {
            telemetry.record_encode_us(v * 100);
            telemetry.record_rtt_us(v * 50);
            telemetry.record_ping_processing_us(v * 5);
        }
        telemetry.add_drop_counters(3, 1, 5);
        telemetry.set_target_hz(120);
        telemetry.set_actual_hz(119.42);

        let json = telemetry.export_diagnostic_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("diagnostic JSON must parse");

        assert_eq!(parsed["schema_version"], TELEMETRY_REPORT_SCHEMA_VERSION);
        assert_eq!(parsed["platform"], "windows");
        assert_eq!(parsed["diagnostics_enabled"], true);
        assert_eq!(parsed["frames_recorded"], 20);
        assert_eq!(parsed["frames_dropped_disposable"], 3);
        assert_eq!(parsed["frames_dropped_reference"], 1);
        assert_eq!(parsed["queue_full_events"], 5);
        assert_eq!(parsed["target_hz"], 120);
        assert_eq!(parsed["actual_hz"], 119.42);
        assert_eq!(parsed["capture_encode"]["count"], 20);
        assert_eq!(parsed["capture_encode"]["p50_us"], 1000);
        assert_eq!(parsed["capture_encode"]["p95_us"], 1900);
        assert_eq!(parsed["capture_encode"]["p99_us"], 2000);
        assert_eq!(parsed["rtt"]["p50_us"], 500);
        assert_eq!(parsed["ping_processing"]["p95_us"], 95);

        // Enforce strict allow-list of top-level keys so PII fields can never leak silently.
        let obj = parsed.as_object().expect("top-level JSON object");
        let allowed_keys = [
            "schema_version",
            "platform",
            "diagnostics_enabled",
            "frames_recorded",
            "frames_dropped_disposable",
            "frames_dropped_reference",
            "queue_full_events",
            "target_hz",
            "actual_hz",
            "capture_encode",
            "rtt",
            "ping_processing",
        ];
        for key in obj.keys() {
            assert!(
                allowed_keys.contains(&key.as_str()),
                "unexpected telemetry export key '{key}' (must stay strictly zero-PII)"
            );
        }
        let lower = json.to_ascii_lowercase();
        for forbidden in [
            "ip",
            "host_name",
            "hostname",
            "client_name",
            "pairing",
            "token",
            "clipboard",
            "fingerprint",
            "password",
        ] {
            assert!(
                !lower.contains(forbidden),
                "diagnostic JSON must never contain PII token '{forbidden}': {json}"
            );
        }
    }
}
