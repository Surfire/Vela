import Foundation

/// Wire-protocol constants for Double-`Esc` emergency stop signaling, reusing existing
/// `ControlMessage::AgentError` (discriminant 52) with zero new protocol variants.
public enum EmergencyStopProtocol {
    public static let requestId: UInt32 = 0
    public static let errorCode: String = "EMERGENCY_STOP"
    public static let defaultMessage: String = "Double-Esc emergency stop"
    public static let retryable: Bool = false
    public static let targetBudgetMs: Double = 50.0
    public static let localClearBudgetMs: Double = 5.0
}

/// Active host session scopes that mount the Double-`Esc` emergency stop monitor.
/// When the active scope set is empty (idle / standby / normal human remote sessions),
/// zero event monitors are installed (zero idle overhead).
public enum EmergencyStopScope: String, Hashable, Sendable, CaseIterable {
    /// Active remote AI agent session (`form_factor == "agent"`).
    case remoteAgent
    /// Active local interactive / live host session.
    case localInteractive
}

/// Structured timing & delivery outcome returned by `HostSessionController.emergencyStopSession`.
public struct EmergencyStopOutcome: Sendable, Equatable {
    public let hadRemoteSession: Bool
    public let hadAgentSession: Bool
    public let hadLocalInteractiveSession: Bool
    public let sentAgentError: Bool
    public let sentDisconnect: Bool
    public let localClearElapsedMs: Double
    public let totalElapsedMs: Double

    public init(
        hadRemoteSession: Bool,
        hadAgentSession: Bool,
        hadLocalInteractiveSession: Bool,
        sentAgentError: Bool,
        sentDisconnect: Bool,
        localClearElapsedMs: Double,
        totalElapsedMs: Double
    ) {
        self.hadRemoteSession = hadRemoteSession
        self.hadAgentSession = hadAgentSession
        self.hadLocalInteractiveSession = hadLocalInteractiveSession
        self.sentAgentError = sentAgentError
        self.sentDisconnect = sentDisconnect
        self.localClearElapsedMs = localClearElapsedMs
        self.totalElapsedMs = totalElapsedMs
    }
}

/// Pure, deterministic state machine detecting an emergency Double-`Esc` kill gesture
/// (`kVK_Escape = 53` pressed twice within `windowSeconds`).
///
/// Activated on the Host ONLY while an AI agent (`form_factor == "agent"`) OR a local
/// interactive/live host session is active, incurring zero event-tap or idle overhead
/// during standby or ordinary human remote-desktop sessions.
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

/// Thread-safe, scope-aware lifecycle coordinator for Double-`Esc` emergency stop monitoring.
///
/// Guarantees:
/// - Mounts underlying OS key monitors ONLY when at least one `EmergencyStopScope`
///   (`.remoteAgent` or `.localInteractive`) is active (idle = 0 monitors, 0 overhead).
/// - Keeps monitors mounted when one scope ends while another remains active.
/// - Atomically unmounts monitors and dispatches `onTrigger(triggeredScopes)` on Double-`Esc`.
public final class EmergencyStopSessionCoordinator: @unchecked Sendable {
    private let lock = NSLock()
    private var detector: DoubleEscDetector
    private var _activeScopes: Set<EmergencyStopScope> = []
    private var _isMonitorMounted: Bool = false

    private let onMountMonitor: @Sendable () -> Void
    private let onUnmountMonitor: @Sendable () -> Void
    private let onTrigger: @Sendable (_ triggeredScopes: Set<EmergencyStopScope>) -> Void

    public init(
        windowSeconds: TimeInterval = DoubleEscDetector.defaultWindowSeconds,
        onMountMonitor: @escaping @Sendable () -> Void,
        onUnmountMonitor: @escaping @Sendable () -> Void,
        onTrigger: @escaping @Sendable (_ triggeredScopes: Set<EmergencyStopScope>) -> Void
    ) {
        self.detector = DoubleEscDetector(windowSeconds: windowSeconds)
        self.onMountMonitor = onMountMonitor
        self.onUnmountMonitor = onUnmountMonitor
        self.onTrigger = onTrigger
    }

    public var activeScopes: Set<EmergencyStopScope> {
        lock.withLock { _activeScopes }
    }

    public var isMonitorMounted: Bool {
        lock.withLock { _isMonitorMounted }
    }

    /// Activates or deactivates a monitoring scope, mounting or unmounting OS hooks strictly on
    /// `empty <-> non-empty` transitions.
    public func setScope(_ scope: EmergencyStopScope, active: Bool) {
        enum Transition {
            case none
            case mount
            case unmount
        }
        let transition: Transition = lock.withLock {
            if active {
                _activeScopes.insert(scope)
                if !_isMonitorMounted {
                    _isMonitorMounted = true
                    detector.reset()
                    return .mount
                }
                return .none
            } else {
                _activeScopes.remove(scope)
                if _activeScopes.isEmpty && _isMonitorMounted {
                    _isMonitorMounted = false
                    detector.reset()
                    return .unmount
                }
                return .none
            }
        }
        switch transition {
        case .mount:
            onMountMonitor()
        case .unmount:
            onUnmountMonitor()
        case .none:
            break
        }
    }

    /// Clears all scopes and unmounts OS hooks immediately without invoking `onTrigger`.
    public func stopAll() {
        let shouldUnmount: Bool = lock.withLock {
            _activeScopes.removeAll()
            detector.reset()
            guard _isMonitorMounted else { return false }
            _isMonitorMounted = false
            return true
        }
        if shouldUnmount {
            onUnmountMonitor()
        }
    }

    /// Processes a key-down event while at least one scope is active.
    /// Returns `true` if Double-`Esc` triggered an emergency stop.
    @discardableResult
    public func recordKeyDown(keyCode: UInt16, at timestamp: TimeInterval) -> Bool {
        let triggeredScopes: Set<EmergencyStopScope>? = lock.withLock {
            guard _isMonitorMounted, !_activeScopes.isEmpty else { return nil }
            guard detector.recordKeyDown(keyCode: keyCode, at: timestamp) else { return nil }
            let scopes = _activeScopes
            _activeScopes.removeAll()
            _isMonitorMounted = false
            detector.reset()
            return scopes
        }
        guard let scopes = triggeredScopes else { return false }
        onUnmountMonitor()
        onTrigger(scopes)
        return true
    }

    /// Programmatically triggers emergency stop across all currently active scopes.
    @discardableResult
    public func triggerNow() -> Set<EmergencyStopScope> {
        let (scopes, shouldUnmount): (Set<EmergencyStopScope>, Bool) = lock.withLock {
            let current = _activeScopes
            let mounted = _isMonitorMounted
            _activeScopes.removeAll()
            _isMonitorMounted = false
            detector.reset()
            return (current, mounted)
        }
        if shouldUnmount {
            onUnmountMonitor()
        }
        onTrigger(scopes)
        return scopes
    }
}
