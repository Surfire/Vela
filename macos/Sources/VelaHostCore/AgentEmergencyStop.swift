import Foundation

/// Pure, deterministic state machine detecting an emergency Double-`Esc` kill gesture
/// (`kVK_Escape = 53` pressed twice within `windowSeconds`).
///
/// Activated on the Host ONLY while an AI agent (`form_factor == "agent"`) is connected,
/// incurring zero event-tap or idle overhead during human sessions or standby.
public struct DoubleEscDetector: Sendable, Equatable {
    public static let escapeKeyCode: UInt16 = 53
    public static let defaultWindowSeconds: TimeInterval = 0.45

    public let windowSeconds: TimeInterval
    private var lastEscTimestamp: TimeInterval?

    public init(windowSeconds: TimeInterval = Self.defaultWindowSeconds) {
        self.windowSeconds = max(0.15, windowSeconds)
    }

    public mutating func reset() {
        lastEscTimestamp = nil
    }

    /// Records a key-down event at monotonic `timestamp` (seconds).
    /// Returns `true` strictly on the second `Esc` within `windowSeconds`, then resets.
    public mutating func recordKeyDown(keyCode: UInt16, at timestamp: TimeInterval) -> Bool {
        guard keyCode == Self.escapeKeyCode else {
            lastEscTimestamp = nil
            return false
        }
        if let prev = lastEscTimestamp, timestamp >= prev, (timestamp - prev) <= windowSeconds {
            lastEscTimestamp = nil
            return true
        }
        lastEscTimestamp = timestamp
        return false
    }
}
