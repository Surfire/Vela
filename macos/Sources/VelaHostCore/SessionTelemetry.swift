import Foundation
import os

/// Percentile summary (microseconds) computed from a fixed-capacity zero-alloc ring buffer.
public struct LatencyPercentiles: Sendable, Equatable, Codable {
    public let count: Int
    public let minUs: UInt32
    public let p50Us: UInt32
    public let p95Us: UInt32
    public let p99Us: UInt32
    public let maxUs: UInt32

    public static let empty = LatencyPercentiles(count: 0, minUs: 0, p50Us: 0, p95Us: 0, p99Us: 0, maxUs: 0)

    enum CodingKeys: String, CodingKey {
        case count
        case minUs = "min_us"
        case p50Us = "p50_us"
        case p95Us = "p95_us"
        case p99Us = "p99_us"
        case maxUs = "max_us"
    }

    public init(count: Int, minUs: UInt32, p50Us: UInt32, p95Us: UInt32, p99Us: UInt32, maxUs: UInt32) {
        self.count = count
        self.minUs = minUs
        self.p50Us = p50Us
        self.p95Us = p95Us
        self.p99Us = p99Us
        self.maxUs = maxUs
    }
}

/// One cumulative bucket in a fixed-boundary microsecond latency histogram.
/// `upperBoundUs == nil` denotes the open-ended overflow bucket (`> maxUpperBoundUs`).
public struct LatencyHistogramBucket: Sendable, Equatable, Codable {
    public let upperBoundUs: UInt32?
    public let count: UInt64

    enum CodingKeys: String, CodingKey {
        case upperBoundUs = "upper_bound_us"
        case count
    }

    public init(upperBoundUs: UInt32?, count: UInt64) {
        self.upperBoundUs = upperBoundUs
        self.count = count
    }
}

/// Fixed-boundary microsecond latency histogram exported without averaging percentiles across windows.
public struct LatencyHistogram: Sendable, Equatable, Codable {
    public let totalCount: UInt64
    public let buckets: [LatencyHistogramBucket]

    public static let empty = LatencyHistogram(totalCount: 0, buckets: [])

    enum CodingKeys: String, CodingKey {
        case totalCount = "total_count"
        case buckets
    }

    public init(totalCount: UInt64, buckets: [LatencyHistogramBucket]) {
        self.totalCount = totalCount
        self.buckets = buckets
    }
}

/// Snapshot of opt-in Glass-to-Glass host capture/encode/RTT telemetry.
public struct SessionTelemetrySnapshot: Sendable, Equatable {
    public let enabled: Bool
    public let encodeLatencyUs: LatencyPercentiles
    public let pingProcessingUs: LatencyPercentiles
    public let encodedFrames: UInt64
    public let encodeErrors: UInt64
    public let totalEncodedBytes: UInt64
    public let droppedFrames: UInt64
    public let droppedReferenceFrames: UInt64
    public let droppedDisposableFrames: UInt64
    public let queueFullCount: UInt64
    public let targetRefreshHz: UInt16
    public let actualHz: Double
    public let sampleWindowMs: UInt64
    public let encodeLatencyHistogram: LatencyHistogram
    public let pingProcessingHistogram: LatencyHistogram

    public init(
        enabled: Bool,
        encodeLatencyUs: LatencyPercentiles,
        pingProcessingUs: LatencyPercentiles,
        encodedFrames: UInt64,
        encodeErrors: UInt64,
        totalEncodedBytes: UInt64,
        droppedFrames: UInt64 = 0,
        droppedReferenceFrames: UInt64 = 0,
        droppedDisposableFrames: UInt64 = 0,
        queueFullCount: UInt64 = 0,
        targetRefreshHz: UInt16 = 0,
        actualHz: Double = 0,
        sampleWindowMs: UInt64 = 0,
        encodeLatencyHistogram: LatencyHistogram = .empty,
        pingProcessingHistogram: LatencyHistogram = .empty
    ) {
        self.enabled = enabled
        self.encodeLatencyUs = encodeLatencyUs
        self.pingProcessingUs = pingProcessingUs
        self.encodedFrames = encodedFrames
        self.encodeErrors = encodeErrors
        self.totalEncodedBytes = totalEncodedBytes
        self.droppedFrames = droppedFrames
        self.droppedReferenceFrames = droppedReferenceFrames
        self.droppedDisposableFrames = droppedDisposableFrames
        self.queueFullCount = queueFullCount
        self.targetRefreshHz = targetRefreshHz
        self.actualHz = actualHz
        self.sampleWindowMs = sampleWindowMs
        self.encodeLatencyHistogram = encodeLatencyHistogram
        self.pingProcessingHistogram = pingProcessingHistogram
    }
}

/// Redacted, zero-PII diagnostic JSON report for offline latency & stability triage.
/// Contains strictly numeric counters, percentiles, histograms, and static schema metadata
/// (never IPs, hostnames, client names, pairing tokens, fingerprints, clipboard data, or raw text).
public struct SessionTelemetryReport: Sendable, Equatable, Codable {
    public static let currentSchemaVersion: Int = 1

    public let schemaVersion: Int
    public let platform: String
    public let redacted: Bool
    public let enabled: Bool
    public let targetRefreshHz: UInt16
    public let actualHz: Double
    public let sampleWindowMs: UInt64
    public let encodedFrames: UInt64
    public let encodeErrors: UInt64
    public let totalEncodedBytes: UInt64
    public let droppedFrames: UInt64
    public let droppedReferenceFrames: UInt64
    public let droppedDisposableFrames: UInt64
    public let queueFullCount: UInt64
    public let encodeLatencyUs: LatencyPercentiles
    public let encodeLatencyHistogram: LatencyHistogram
    public let pingProcessingUs: LatencyPercentiles
    public let pingProcessingHistogram: LatencyHistogram

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case platform
        case redacted
        case enabled
        case targetRefreshHz = "target_refresh_hz"
        case actualHz = "actual_hz"
        case sampleWindowMs = "sample_window_ms"
        case encodedFrames = "encoded_frames"
        case encodeErrors = "encode_errors"
        case totalEncodedBytes = "total_encoded_bytes"
        case droppedFrames = "dropped_frames"
        case droppedReferenceFrames = "dropped_reference_frames"
        case droppedDisposableFrames = "dropped_disposable_frames"
        case queueFullCount = "queue_full_count"
        case encodeLatencyUs = "encode_latency_us"
        case encodeLatencyHistogram = "encode_latency_histogram"
        case pingProcessingUs = "ping_processing_us"
        case pingProcessingHistogram = "ping_processing_histogram"
    }

    public init(snapshot: SessionTelemetrySnapshot) {
        self.schemaVersion = Self.currentSchemaVersion
        self.platform = "macos"
        self.redacted = true
        self.enabled = snapshot.enabled
        self.targetRefreshHz = snapshot.targetRefreshHz
        self.actualHz = snapshot.actualHz
        self.sampleWindowMs = snapshot.sampleWindowMs
        self.encodedFrames = snapshot.encodedFrames
        self.encodeErrors = snapshot.encodeErrors
        self.totalEncodedBytes = snapshot.totalEncodedBytes
        self.droppedFrames = snapshot.droppedFrames
        self.droppedReferenceFrames = snapshot.droppedReferenceFrames
        self.droppedDisposableFrames = snapshot.droppedDisposableFrames
        self.queueFullCount = snapshot.queueFullCount
        self.encodeLatencyUs = snapshot.encodeLatencyUs
        self.encodeLatencyHistogram = snapshot.encodeLatencyHistogram
        self.pingProcessingUs = snapshot.pingProcessingUs
        self.pingProcessingHistogram = snapshot.pingProcessingHistogram
    }
}

/// Pre-allocated fixed-capacity circular ring buffer + fixed-boundary histogram for microsecond latency samples.
/// `record(_:)` performs ZERO heap allocations and uses a fast unfair lock.
/// Percentile sorting runs strictly on-demand inside `percentiles()` using a reusable scratch buffer.
public final class ZeroAllocLatencyRing: @unchecked Sendable {
    public static let defaultEncodeHistogramBoundsUs: [UInt32] = [500, 1_000, 2_000, 4_000, 8_000, 16_000, 33_000]
    public static let defaultPingHistogramBoundsUs: [UInt32] = [100, 250, 500, 1_000, 2_000, 5_000, 10_000]

    private struct State {
        var samples: [UInt32]
        var scratch: [UInt32]
        var writeIndex: Int = 0
        var count: Int = 0
        var bucketCounts: [UInt64]
        var totalHistogramSamples: UInt64 = 0
    }

    public let capacity: Int
    public let histogramUpperBoundsUs: [UInt32]
    private let state: OSAllocatedUnfairLock<State>

    public init(
        capacity: Int = 256,
        histogramUpperBoundsUs: [UInt32] = ZeroAllocLatencyRing.defaultEncodeHistogramBoundsUs
    ) {
        let cap = max(1, capacity)
        let sortedBounds = histogramUpperBoundsUs.sorted()
        self.capacity = cap
        self.histogramUpperBoundsUs = sortedBounds
        self.state = OSAllocatedUnfairLock(initialState: State(
            samples: [UInt32](repeating: 0, count: cap),
            scratch: [UInt32](repeating: 0, count: cap),
            bucketCounts: [UInt64](repeating: 0, count: sortedBounds.count + 1)
        ))
    }

    /// Appends one microsecond sample and increments its histogram bucket with zero heap allocation.
    public func record(_ sampleUs: UInt32) {
        var bucketIndex = histogramUpperBoundsUs.count
        for i in 0..<histogramUpperBoundsUs.count {
            if sampleUs <= histogramUpperBoundsUs[i] {
                bucketIndex = i
                break
            }
        }
        let resolvedBucketIndex = bucketIndex
        state.withLock { s in
            s.samples[s.writeIndex] = sampleUs
            s.writeIndex = (s.writeIndex + 1) % capacity
            if s.count < capacity {
                s.count += 1
            }
            s.bucketCounts[resolvedBucketIndex] &+= 1
            s.totalHistogramSamples &+= 1
        }
    }

    /// Resets stored sample count and histogram counters without releasing pre-allocated storage.
    public func reset() {
        state.withLock { s in
            s.writeIndex = 0
            s.count = 0
            s.totalHistogramSamples = 0
            for i in 0..<s.bucketCounts.count {
                s.bucketCounts[i] = 0
            }
        }
    }

    /// Computes nearest-rank p50 / p95 / p99 / min / max over currently buffered samples.
    public func percentiles() -> LatencyPercentiles {
        state.withLock { s in
            let n = s.count
            guard n > 0 else { return .empty }
            for i in 0..<n {
                s.scratch[i] = s.samples[i]
            }
            s.scratch[0..<n].sort()

            func nearestRank(_ p: Double) -> UInt32 {
                let rank = Int(ceil(p * Double(n)))
                let idx = max(0, min(n - 1, rank - 1))
                return s.scratch[idx]
            }

            return LatencyPercentiles(
                count: n,
                minUs: s.scratch[0],
                p50Us: nearestRank(0.50),
                p95Us: nearestRank(0.95),
                p99Us: nearestRank(0.99),
                maxUs: s.scratch[n - 1]
            )
        }
    }

    /// Returns a point-in-time snapshot of cumulative histogram buckets.
    public func histogram() -> LatencyHistogram {
        let (total, counts) = state.withLock { s in
            (s.totalHistogramSamples, s.bucketCounts)
        }
        var buckets: [LatencyHistogramBucket] = []
        buckets.reserveCapacity(counts.count)
        for i in 0..<histogramUpperBoundsUs.count {
            buckets.append(LatencyHistogramBucket(upperBoundUs: histogramUpperBoundsUs[i], count: counts[i]))
        }
        if let overflow = counts.last {
            buckets.append(LatencyHistogramBucket(upperBoundUs: nil, count: overflow))
        }
        return LatencyHistogram(totalCount: total, buckets: buckets)
    }
}

/// Lightweight opt-in Glass-to-Glass telemetry tracker for capture/encode latency, Ping/Pong RTT,
/// backpressure drops, and target-vs-actual cadence.
/// Disabled by default (`isEnabled == false`) for zero hot-path overhead; opt in via
/// `VELA_DIAGNOSTICS=1` or explicit programmatic enablement on `HostSessionController`.
public final class SessionTelemetry: @unchecked Sendable {
    public static let diagnosticsEnvKey = "VELA_DIAGNOSTICS"

    public static func isDiagnosticsEnvironmentEnabled(
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> Bool {
        guard let raw = environment[diagnosticsEnvKey]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else {
            return false
        }
        return raw == "1" || raw == "true" || raw == "yes" || raw == "on"
    }

    private struct Counters {
        var enabled: Bool
        var encodedFrames: UInt64 = 0
        var encodeErrors: UInt64 = 0
        var totalEncodedBytes: UInt64 = 0
        var droppedFrames: UInt64 = 0
        var droppedReferenceFrames: UInt64 = 0
        var droppedDisposableFrames: UInt64 = 0
        var queueFullCount: UInt64 = 0
        var targetRefreshHz: UInt16 = 0
        var firstEncodeTimestampNs: UInt64 = 0
        var lastEncodeTimestampNs: UInt64 = 0
    }

    private let counters: OSAllocatedUnfairLock<Counters>
    private let encodeRing: ZeroAllocLatencyRing
    private let pingRing: ZeroAllocLatencyRing

    public init(enabled: Bool = false, ringCapacity: Int = 256) {
        self.counters = OSAllocatedUnfairLock(initialState: Counters(enabled: enabled))
        self.encodeRing = ZeroAllocLatencyRing(
            capacity: ringCapacity,
            histogramUpperBoundsUs: ZeroAllocLatencyRing.defaultEncodeHistogramBoundsUs
        )
        self.pingRing = ZeroAllocLatencyRing(
            capacity: ringCapacity,
            histogramUpperBoundsUs: ZeroAllocLatencyRing.defaultPingHistogramBoundsUs
        )
    }

    public var isEnabled: Bool {
        get { counters.withLock { $0.enabled } }
        set { counters.withLock { $0.enabled = newValue } }
    }

    /// Updates the configured target display refresh rate (Hz) on the low-frequency control path.
    public func setTargetRefreshHz(_ hz: UInt16) {
        counters.withLock { c in
            c.targetRefreshHz = hz
        }
    }

    /// Records a single VideoToolbox encode duration in microseconds plus output frame size.
    public func recordEncode(
        durationUs: UInt32,
        byteCount: Int,
        timestampNs: UInt64 = DispatchTime.now().uptimeNanoseconds
    ) {
        let active = counters.withLock { c -> Bool in
            guard c.enabled else { return false }
            c.encodedFrames &+= 1
            c.totalEncodedBytes &+= UInt64(max(0, byteCount))
            if c.firstEncodeTimestampNs == 0 {
                c.firstEncodeTimestampNs = timestampNs
            }
            if timestampNs >= c.lastEncodeTimestampNs {
                c.lastEncodeTimestampNs = timestampNs
            }
            return true
        }
        guard active else { return }
        encodeRing.record(durationUs)
    }

    /// Records an encoder error when telemetry is enabled.
    public func recordEncodeError() {
        counters.withLock { c in
            guard c.enabled else { return }
            c.encodeErrors &+= 1
        }
    }

    /// Records a capture/encoder dropped video frame when telemetry is enabled.
    public func recordDroppedFrame() {
        counters.withLock { c in
            guard c.enabled else { return }
            c.droppedFrames &+= 1
        }
    }

    /// Records a transport send-queue full backpressure event when telemetry is enabled.
    public func recordQueueFull(isDisposable: Bool) {
        counters.withLock { c in
            guard c.enabled else { return }
            c.queueFullCount &+= 1
            c.droppedFrames &+= 1
            if isDisposable {
                c.droppedDisposableFrames &+= 1
            } else {
                c.droppedReferenceFrames &+= 1
            }
        }
    }

    /// Records a host-side Ping->Pong processing latency in microseconds.
    public func recordPingProcessing(durationUs: UInt32) {
        let active = counters.withLock { $0.enabled }
        guard active else { return }
        pingRing.record(durationUs)
    }

    /// Clears all counters and buffered latency samples without freeing ring storage.
    /// Preserves `isEnabled` and `targetRefreshHz`.
    public func reset() {
        counters.withLock { c in
            c.encodedFrames = 0
            c.encodeErrors = 0
            c.totalEncodedBytes = 0
            c.droppedFrames = 0
            c.droppedReferenceFrames = 0
            c.droppedDisposableFrames = 0
            c.queueFullCount = 0
            c.firstEncodeTimestampNs = 0
            c.lastEncodeTimestampNs = 0
        }
        encodeRing.reset()
        pingRing.reset()
    }

    /// Produces a consistent point-in-time telemetry snapshot including p50/p95/p99 percentiles,
    /// histograms, backpressure drop counts, and target-vs-actual cadence.
    public func snapshot() -> SessionTelemetrySnapshot {
        let c = counters.withLock { $0 }
        let elapsedNs: UInt64 = (c.lastEncodeTimestampNs > c.firstEncodeTimestampNs)
            ? (c.lastEncodeTimestampNs - c.firstEncodeTimestampNs)
            : 0
        let sampleWindowMs = elapsedNs / 1_000_000
        let actualHz: Double
        if c.encodedFrames >= 2 && elapsedNs > 0 {
            let elapsedSec = Double(elapsedNs) / 1_000_000_000.0
            actualHz = (Double(c.encodedFrames - 1) / elapsedSec * 100.0).rounded() / 100.0
        } else {
            actualHz = 0.0
        }

        return SessionTelemetrySnapshot(
            enabled: c.enabled,
            encodeLatencyUs: encodeRing.percentiles(),
            pingProcessingUs: pingRing.percentiles(),
            encodedFrames: c.encodedFrames,
            encodeErrors: c.encodeErrors,
            totalEncodedBytes: c.totalEncodedBytes,
            droppedFrames: c.droppedFrames,
            droppedReferenceFrames: c.droppedReferenceFrames,
            droppedDisposableFrames: c.droppedDisposableFrames,
            queueFullCount: c.queueFullCount,
            targetRefreshHz: c.targetRefreshHz,
            actualHz: actualHz,
            sampleWindowMs: sampleWindowMs,
            encodeLatencyHistogram: encodeRing.histogram(),
            pingProcessingHistogram: pingRing.histogram()
        )
    }

    /// Builds a redacted, zero-PII diagnostic report from the current telemetry state.
    public func diagnosticReport() -> SessionTelemetryReport {
        SessionTelemetryReport(snapshot: snapshot())
    }

    /// Serializes the redacted diagnostic report as deterministic JSON bytes.
    public func exportDiagnosticJSON(prettyPrinted: Bool = true) throws -> Data {
        let encoder = JSONEncoder()
        var formatting: JSONEncoder.OutputFormatting = [.sortedKeys]
        if prettyPrinted {
            formatting.insert(.prettyPrinted)
        }
        encoder.outputFormatting = formatting
        return try encoder.encode(diagnosticReport())
    }

    /// Serializes the redacted diagnostic report as a UTF-8 JSON string.
    public func exportDiagnosticJSONString(prettyPrinted: Bool = true) throws -> String {
        let data = try exportDiagnosticJSON(prettyPrinted: prettyPrinted)
        return String(decoding: data, as: UTF8.self)
    }
}
