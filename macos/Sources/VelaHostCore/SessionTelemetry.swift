import Foundation
import os

/// Percentile summary (microseconds) computed from a fixed-capacity zero-alloc ring buffer.
public struct LatencyPercentiles: Sendable, Equatable {
    public let count: Int
    public let minUs: UInt32
    public let p50Us: UInt32
    public let p95Us: UInt32
    public let p99Us: UInt32
    public let maxUs: UInt32

    public static let empty = LatencyPercentiles(count: 0, minUs: 0, p50Us: 0, p95Us: 0, p99Us: 0, maxUs: 0)

    public init(count: Int, minUs: UInt32, p50Us: UInt32, p95Us: UInt32, p99Us: UInt32, maxUs: UInt32) {
        self.count = count
        self.minUs = minUs
        self.p50Us = p50Us
        self.p95Us = p95Us
        self.p99Us = p99Us
        self.maxUs = maxUs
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

    public init(
        enabled: Bool,
        encodeLatencyUs: LatencyPercentiles,
        pingProcessingUs: LatencyPercentiles,
        encodedFrames: UInt64,
        encodeErrors: UInt64,
        totalEncodedBytes: UInt64
    ) {
        self.enabled = enabled
        self.encodeLatencyUs = encodeLatencyUs
        self.pingProcessingUs = pingProcessingUs
        self.encodedFrames = encodedFrames
        self.encodeErrors = encodeErrors
        self.totalEncodedBytes = totalEncodedBytes
    }
}

/// Pre-allocated fixed-capacity circular ring buffer for microsecond latency samples.
/// `record(_:)` performs ZERO heap allocations and uses a fast unfair lock.
/// Percentile sorting runs strictly on-demand inside `percentiles()` using a reusable scratch buffer.
public final class ZeroAllocLatencyRing: @unchecked Sendable {
    private struct State {
        var samples: [UInt32]
        var scratch: [UInt32]
        var writeIndex: Int = 0
        var count: Int = 0
    }

    public let capacity: Int
    private let state: OSAllocatedUnfairLock<State>

    public init(capacity: Int = 256) {
        let cap = max(1, capacity)
        self.capacity = cap
        self.state = OSAllocatedUnfairLock(initialState: State(
            samples: [UInt32](repeating: 0, count: cap),
            scratch: [UInt32](repeating: 0, count: cap)
        ))
    }

    /// Appends one microsecond sample with zero heap allocation.
    public func record(_ sampleUs: UInt32) {
        state.withLock { s in
            s.samples[s.writeIndex] = sampleUs
            s.writeIndex = (s.writeIndex + 1) % capacity
            if s.count < capacity {
                s.count += 1
            }
        }
    }

    /// Resets stored sample count without releasing pre-allocated storage.
    public func reset() {
        state.withLock { s in
            s.writeIndex = 0
            s.count = 0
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
}

/// Lightweight opt-in Glass-to-Glass telemetry tracker for capture/encode latency and Ping/Pong RTT.
/// Disabled by default (`isEnabled == false`) for zero hot-path overhead; when enabled, records
/// into pre-allocated zero-alloc rings without blocking `workQueue`.
public final class SessionTelemetry: @unchecked Sendable {
    private struct Counters {
        var enabled: Bool
        var encodedFrames: UInt64 = 0
        var encodeErrors: UInt64 = 0
        var totalEncodedBytes: UInt64 = 0
    }

    private let counters: OSAllocatedUnfairLock<Counters>
    private let encodeRing: ZeroAllocLatencyRing
    private let pingRing: ZeroAllocLatencyRing

    public init(enabled: Bool = false, ringCapacity: Int = 256) {
        self.counters = OSAllocatedUnfairLock(initialState: Counters(enabled: enabled))
        self.encodeRing = ZeroAllocLatencyRing(capacity: ringCapacity)
        self.pingRing = ZeroAllocLatencyRing(capacity: ringCapacity)
    }

    public var isEnabled: Bool {
        get { counters.withLock { $0.enabled } }
        set { counters.withLock { $0.enabled = newValue } }
    }

    /// Records a single VideoToolbox encode duration in microseconds plus output frame size.
    public func recordEncode(durationUs: UInt32, byteCount: Int) {
        let active = counters.withLock { c -> Bool in
            guard c.enabled else { return false }
            c.encodedFrames &+= 1
            c.totalEncodedBytes &+= UInt64(max(0, byteCount))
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

    /// Records a host-side Ping->Pong processing latency in microseconds.
    public func recordPingProcessing(durationUs: UInt32) {
        let active = counters.withLock { $0.enabled }
        guard active else { return }
        pingRing.record(durationUs)
    }

    /// Clears all counters and buffered latency samples without freeing ring storage.
    public func reset() {
        counters.withLock { c in
            c.encodedFrames = 0
            c.encodeErrors = 0
            c.totalEncodedBytes = 0
        }
        encodeRing.reset()
        pingRing.reset()
    }

    /// Produces a consistent point-in-time telemetry snapshot including p50/p95/p99 percentiles.
    public func snapshot() -> SessionTelemetrySnapshot {
        let c = counters.withLock { $0 }
        return SessionTelemetrySnapshot(
            enabled: c.enabled,
            encodeLatencyUs: encodeRing.percentiles(),
            pingProcessingUs: pingRing.percentiles(),
            encodedFrames: c.encodedFrames,
            encodeErrors: c.encodeErrors,
            totalEncodedBytes: c.totalEncodedBytes
        )
    }
}
