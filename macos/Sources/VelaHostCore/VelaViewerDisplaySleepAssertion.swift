import Foundation

/// Coordinates an Apple-native `ProcessInfo` display-sleep & latency-critical activity assertion
/// for the macOS Desktop Viewer so active remote streaming and raw USB gamepad play
/// (`IOUSBHostInterface`, which does not reset the macOS HID idle timer) never put the Mac display to sleep.
///
/// Lock-protected, Sendable, and idempotent:
/// - Acquires at most one activity token when `hasConnectedSession && isWindowVisible`.
/// - Immediately releases the token when all sessions disconnect, `stopSessionSidecars()` runs,
///   the viewer window miniaturizes or closes, or the coordinator deallocates.
/// - Cleanly re-acquires when the window deminiaturizes while a session is still connected.
public final class VelaViewerDisplaySleepAssertion: @unchecked Sendable {
    public static let defaultOptions: ProcessInfo.ActivityOptions = [
        .idleDisplaySleepDisabled,
        .latencyCritical,
    ]
    public static let defaultReason = "Vela Desktop Viewer active remote streaming session"

    private let lock = NSLock()
    private let beginActivity: @Sendable (ProcessInfo.ActivityOptions, String) -> any NSObjectProtocol
    private let endActivity: @Sendable (any NSObjectProtocol) -> Void
    private var activeToken: (any NSObjectProtocol)?
    private var hasConnectedSession: Bool = false
    private var isWindowVisible: Bool = false

    public init(
        beginActivity: (@Sendable (ProcessInfo.ActivityOptions, String) -> any NSObjectProtocol)? = nil,
        endActivity: (@Sendable (any NSObjectProtocol) -> Void)? = nil
    ) {
        self.beginActivity = beginActivity ?? { options, reason in
            ProcessInfo.processInfo.beginActivity(options: options, reason: reason)
        }
        self.endActivity = endActivity ?? { token in
            ProcessInfo.processInfo.endActivity(token)
        }
    }

    deinit {
        release(resetVisibility: true)
    }

    /// Pure predicate deciding whether a display-sleep prevention assertion should be held.
    public static func shouldHoldAssertion(hasConnectedSession: Bool, isWindowVisible: Bool) -> Bool {
        hasConnectedSession && isWindowVisible
    }

    /// Returns `true` while an OS activity assertion token is currently held.
    public var isActive: Bool {
        lock.withLock { activeToken != nil }
    }

    /// Reconciles the OS activity token against the latest session connectivity and window visibility.
    /// Idempotent: repeated calls with the same effective state never double-acquire or leak tokens.
    @discardableResult
    public func sync(hasConnectedSession: Bool, isWindowVisible: Bool) -> Bool {
        enum Action {
            case none(active: Bool)
            case acquire
            case release(any NSObjectProtocol)
        }

        let action: Action = lock.withLock {
            self.hasConnectedSession = hasConnectedSession
            self.isWindowVisible = isWindowVisible
            let desired = Self.shouldHoldAssertion(
                hasConnectedSession: hasConnectedSession,
                isWindowVisible: isWindowVisible
            )
            if desired {
                if activeToken == nil {
                    return .acquire
                }
                return .none(active: true)
            } else {
                if let token = activeToken {
                    activeToken = nil
                    return .release(token)
                }
                return .none(active: false)
            }
        }

        switch action {
        case let .none(active):
            return active
        case .acquire:
            let newToken = beginActivity(Self.defaultOptions, Self.defaultReason)
            var staleTokenToRelease: (any NSObjectProtocol)?
            let activeNow: Bool = lock.withLock {
                let stillDesired = Self.shouldHoldAssertion(
                    hasConnectedSession: self.hasConnectedSession,
                    isWindowVisible: self.isWindowVisible
                )
                if stillDesired && self.activeToken == nil {
                    self.activeToken = newToken
                    return true
                }
                staleTokenToRelease = newToken
                return self.activeToken != nil
            }
            if let staleTokenToRelease {
                endActivity(staleTokenToRelease)
            }
            return activeNow
        case let .release(token):
            endActivity(token)
            return false
        }
    }

    /// Updates only session connectivity while preserving tracked window visibility.
    @discardableResult
    public func setSessionConnected(_ connected: Bool) -> Bool {
        let visible = lock.withLock { isWindowVisible }
        return sync(hasConnectedSession: connected, isWindowVisible: visible)
    }

    /// Updates only window visibility (open/deminiaturize vs miniaturize/close) while preserving connectivity.
    @discardableResult
    public func setWindowVisible(_ visible: Bool) -> Bool {
        let connected = lock.withLock { hasConnectedSession }
        return sync(hasConnectedSession: connected, isWindowVisible: visible)
    }

    /// Unconditionally releases any held assertion token.
    /// Pass `resetVisibility: false` when stopping session sidecars while the viewer window remains open,
    /// or `resetVisibility: true` on window close / `deinit`.
    public func release(resetVisibility: Bool = false) {
        let tokenToEnd: (any NSObjectProtocol)? = lock.withLock {
            self.hasConnectedSession = false
            if resetVisibility {
                self.isWindowVisible = false
            }
            let token = self.activeToken
            self.activeToken = nil
            return token
        }
        if let tokenToEnd {
            endActivity(tokenToEnd)
        }
    }
}
