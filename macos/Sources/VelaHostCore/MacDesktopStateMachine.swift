import Carbon
import CoreGraphics
import Foundation

/// Point-in-time macOS desktop/session telemetry read off the hot path by `MacDesktopStateMachine`.
public struct MacDesktopSystemSnapshot: Sendable, Equatable {
    public let screenIsLocked: Bool
    public let onConsole: Bool
    public let loginDone: Bool
    public let screenSharingAvailable: Bool
    public let secureEventInputEnabled: Bool
    public let securityAgentOnScreen: Bool
    public let securityAgentOnPrimaryWhileViewingVirtual: Bool
    public let suggestedUsername: String

    public init(
        screenIsLocked: Bool,
        onConsole: Bool = true,
        loginDone: Bool = true,
        screenSharingAvailable: Bool = true,
        secureEventInputEnabled: Bool = false,
        securityAgentOnScreen: Bool = false,
        securityAgentOnPrimaryWhileViewingVirtual: Bool = false,
        suggestedUsername: String = ""
    ) {
        self.screenIsLocked = screenIsLocked
        self.onConsole = onConsole
        self.loginDone = loginDone
        self.screenSharingAvailable = screenSharingAvailable
        self.secureEventInputEnabled = secureEventInputEnabled
        self.securityAgentOnScreen = securityAgentOnScreen
        self.securityAgentOnPrimaryWhileViewingVirtual = securityAgentOnPrimaryWhileViewingVirtual
        self.suggestedUsername = suggestedUsername
    }
}

/// Live OS boundary reader for macOS session lock, console ownership, Carbon secure event input,
/// and on-screen SecurityAgent / CoreAuthUI authorization prompts.
public enum MacDesktopSystemProbe {
    /// Actual modal credential/authorization agents (`SecurityAgent`, `CoreAuthUI`).
    /// Deliberately excludes `universalAccessAuthWarn`, which is a normal-layer (`layer=0`)
    /// informational TCC sheet that can linger behind windows or after re-signing and would
    /// otherwise trap remote sessions in `.securePrompt` ("UAC 安全输入模式") indefinitely.
    public static let securityPromptOwnerNames: Set<String> = [
        "SecurityAgent",
        "CoreAuthUI",
    ]

    /// Parses `CGSessionCopyCurrentDictionary()` safely, handling both `Bool` and `NSNumber`
    /// representations and both `kCGSession*` / `kCGSSession*` key spellings.
    public static func parseSessionDictionary(
        _ dict: [String: Any]?
    ) -> (screenIsLocked: Bool, onConsole: Bool, loginDone: Bool) {
        guard let dict else {
            return (screenIsLocked: false, onConsole: true, loginDone: true)
        }
        func readBool(_ keys: [String], default fallback: Bool) -> Bool {
            for key in keys {
                if let b = dict[key] as? Bool { return b }
                if let n = dict[key] as? NSNumber { return n.boolValue }
            }
            return fallback
        }
        let locked = readBool(["CGSSessionScreenIsLocked"], default: false)
        let onConsole = readBool(
            [kCGSessionOnConsoleKey as String, "kCGSSessionOnConsoleKey", "CGSSessionOnConsoleKey"],
            default: true
        )
        let loginDone = readBool(
            [kCGSessionLoginDoneKey as String, "kCGSSessionLoginDoneKey", "CGSSessionLoginDoneKey"],
            default: true
        )
        return (screenIsLocked: locked, onConsole: onConsole, loginDone: loginDone)
    }

    public static func isScreenLocked() -> Bool {
        let dict = CGSessionCopyCurrentDictionary() as? [String: Any]
        return parseSessionDictionary(dict).screenIsLocked
    }

    public static func isSessionOnConsole() -> Bool {
        let dict = CGSessionCopyCurrentDictionary() as? [String: Any]
        let parsed = parseSessionDictionary(dict)
        return parsed.onConsole && parsed.loginDone
    }

    public static func isSecureEventInputEnabled() -> Bool {
        IsSecureEventInputEnabled()
    }

    /// Inspects on-screen windows off the hot path to detect macOS authorization/password prompts
    /// (`SecurityAgent`, `CoreAuthUI`, `universalAccessAuthWarn`) and whether any prompt is
    /// rendered on the primary display while the remote client is viewing the virtual display.
    public static func detectSecurityAgentWindows(
        activeDisplayTargetId: String,
        primaryBounds: CGRect = CGDisplayBounds(CGMainDisplayID())
    ) -> (onScreen: Bool, onPrimaryWhileViewingVirtual: Bool) {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] else {
            return (false, false)
        }
        var found = false
        var onPrimary = false
        let viewingVirtual = (activeDisplayTargetId == "virtual")
        for info in list {
            guard let owner = info[kCGWindowOwnerName as String] as? String,
                  securityPromptOwnerNames.contains(owner) else {
                continue
            }
            var rect = CGRect.zero
            if let boundsDict = info[kCGWindowBounds as String] as? NSDictionary {
                _ = CGRectMakeWithDictionaryRepresentation(boundsDict, &rect)
            }
            if rect.width < 10 || rect.height < 10 {
                continue
            }
            found = true
            if viewingVirtual && !primaryBounds.isEmpty && primaryBounds.intersects(rect) {
                onPrimary = true
            }
        }
        return (found, onPrimary)
    }

    /// Captures a complete live snapshot of macOS desktop/lock/secure-prompt state.
    public static func captureLiveSnapshot(
        screenSharingAvailable: Bool,
        activeDisplayTargetId: String,
        suggestedUsername: String = NSUserName()
    ) -> MacDesktopSystemSnapshot {
        let dict = CGSessionCopyCurrentDictionary() as? [String: Any]
        let session = parseSessionDictionary(dict)
        let secureInput = isSecureEventInputEnabled()
        let securityAgent = (session.screenIsLocked || !session.onConsole || !session.loginDone)
            ? (onScreen: false, onPrimaryWhileViewingVirtual: false)
            : detectSecurityAgentWindows(activeDisplayTargetId: activeDisplayTargetId)
        return MacDesktopSystemSnapshot(
            screenIsLocked: session.screenIsLocked,
            onConsole: session.onConsole,
            loginDone: session.loginDone,
            screenSharingAvailable: screenSharingAvailable,
            secureEventInputEnabled: secureInput,
            securityAgentOnScreen: securityAgent.onScreen,
            securityAgentOnPrimaryWhileViewingVirtual: securityAgent.onPrimaryWhileViewingVirtual,
            suggestedUsername: suggestedUsername
        )
    }
}

/// Cohesive, pure unit-testable 6-state macOS desktop state machine (`DesktopStateV2`).
///
/// States:
/// - `.preLogon`: `!loginDone || !onConsole` (Fast User Switching / pre-logon LoginWindow)
/// - `.locked`: `screenIsLocked && screenSharingAvailable`
/// - `.accessDenied`: `screenIsLocked && !screenSharingAvailable`
/// - `.transitioning`: post-unlock window until first real post-unlock keyframe OR `1.5s` watchdog
/// - `.securePrompt`: unlocked + (`IsSecureEventInputEnabled()` OR `SecurityAgent`/`CoreAuthUI` on-screen)
/// - `.interactive`: normal unlocked desktop
public final class MacDesktopStateMachine: @unchecked Sendable {
    public static let defaultTransitionWatchdogSec: TimeInterval = 1.5

    public struct EvaluationOutcome: Sendable, Equatable {
        public let previousState: VelaDesktopStateKind
        public let state: VelaDesktopStateKind
        public let desktopEpoch: UInt64
        public let stateChanged: Bool
        public let desktopName: String
        public let canCaptureSecureDesktop: Bool
        public let canSendSas: Bool
        public let inputFrozen: Bool
        public let suggestedUsername: String
        public let securityAgentOnPrimaryWhileViewingVirtual: Bool
    }

    private let lock = NSLock()
    private let transitionWatchdogSec: TimeInterval
    private var sessionId: UInt32
    private var _state: VelaDesktopStateKind = .interactive
    private var _desktopEpoch: UInt64 = 1
    private var _transitioningSinceUptime: TimeInterval?
    private var _hasReceivedPostUnlockKeyframe: Bool = false
    private var _lastSnapshot: MacDesktopSystemSnapshot = MacDesktopSystemSnapshot(screenIsLocked: false)
    private var _desktopName: String = "Desktop"
    private var _canCaptureSecureDesktop: Bool = true
    private var _inputFrozen: Bool = false

    public init(
        sessionId: UInt32 = 1,
        transitionWatchdogSec: TimeInterval = MacDesktopStateMachine.defaultTransitionWatchdogSec
    ) {
        self.sessionId = sessionId
        self.transitionWatchdogSec = max(0.05, transitionWatchdogSec)
    }

    public var currentState: VelaDesktopStateKind {
        lock.withLock { _state }
    }

    public var desktopEpoch: UInt64 {
        lock.withLock { _desktopEpoch }
    }

    public var isInputFrozen: Bool {
        lock.withLock { _inputFrozen }
    }

    public var isTransitioning: Bool {
        lock.withLock { _state == .transitioning }
    }

    public var lastSnapshot: MacDesktopSystemSnapshot {
        lock.withLock { _lastSnapshot }
    }

    /// Evaluates a fresh system snapshot against the state machine and returns the resolved state.
    @discardableResult
    public func evaluate(
        snapshot: MacDesktopSystemSnapshot,
        nowUptime: TimeInterval
    ) -> EvaluationOutcome {
        lock.withLock {
            evaluateLocked(snapshot: snapshot, nowUptime: nowUptime, forceEpochBump: false)
        }
    }

    /// Marks an explicit screen-lock event (`com.apple.screenIsLocked`), clearing any in-flight
    /// post-unlock transition and evaluating the locked/preLogon/accessDenied state immediately.
    @discardableResult
    public func markScreenLocked(
        snapshot: MacDesktopSystemSnapshot,
        nowUptime: TimeInterval
    ) -> EvaluationOutcome {
        lock.withLock {
            _transitioningSinceUptime = nil
            _hasReceivedPostUnlockKeyframe = false
            return evaluateLocked(snapshot: snapshot, nowUptime: nowUptime, forceEpochBump: false)
        }
    }

    /// Enters `.transitioning` on `com.apple.screenIsUnlocked` so the host does NOT emit
    /// `locked: false` / `.interactive` prematurely before `CGVirtualDisplay` & `SCStream` produce
    /// the first real post-unlock keyframe (bounded by the `1.5s` hard watchdog).
    @discardableResult
    public func beginPostUnlockTransition(
        snapshot: MacDesktopSystemSnapshot,
        nowUptime: TimeInterval
    ) -> EvaluationOutcome {
        lock.withLock {
            _transitioningSinceUptime = nowUptime
            _hasReceivedPostUnlockKeyframe = false
            return evaluateLocked(snapshot: snapshot, nowUptime: nowUptime, forceEpochBump: false)
        }
    }

    /// Promotes `.transitioning` immediately upon receiving the first real post-unlock keyframe.
    @discardableResult
    public func markPostUnlockKeyframeArrived(
        snapshot: MacDesktopSystemSnapshot,
        nowUptime: TimeInterval
    ) -> EvaluationOutcome {
        lock.withLock {
            guard _transitioningSinceUptime != nil else {
                return currentOutcomeLocked(previousState: _state, stateChanged: false)
            }
            _hasReceivedPostUnlockKeyframe = true
            return evaluateLocked(snapshot: snapshot, nowUptime: nowUptime, forceEpochBump: false)
        }
    }

    /// Re-evaluates the `1.5s` watchdog deadline using the last known snapshot.
    @discardableResult
    public func checkTransitionWatchdog(nowUptime: TimeInterval) -> EvaluationOutcome {
        lock.withLock {
            guard _transitioningSinceUptime != nil else {
                return currentOutcomeLocked(previousState: _state, stateChanged: false)
            }
            return evaluateLocked(snapshot: _lastSnapshot, nowUptime: nowUptime, forceEpochBump: false)
        }
    }

    /// Builds a wire `VelaDesktopStateV2` payload tailored to the peer's negotiated extension version
    /// (`PreLogon` downgrades cleanly to `Locked` for `v1` peers per protocol contract).
    public func makeWireState(peerExtensionVersion: UInt16) -> VelaDesktopStateV2 {
        lock.withLock {
            let wireKind: VelaDesktopStateKind = (_state == .preLogon && peerExtensionVersion < 2)
                ? .locked
                : _state
            return VelaDesktopStateV2(
                sessionId: sessionId,
                desktopEpoch: _desktopEpoch,
                state: wireKind,
                desktopName: _desktopName,
                canCaptureSecureDesktop: _canCaptureSecureDesktop,
                canSendSas: false,
                inputFrozen: _inputFrozen,
                suggestedUsername: _lastSnapshot.suggestedUsername
            )
        }
    }

    /// Projects the current 6-state machine into legacy `ScreenLockState (24)` fields.
    public func legacyScreenLockState() -> (locked: Bool, screenSharingAvailable: Bool, suggestedUsername: String) {
        lock.withLock {
            let locked: Bool
            switch _state {
            case .locked, .preLogon, .accessDenied, .transitioning:
                locked = true
            case .interactive, .securePrompt:
                locked = false
            }
            let sharingOk: Bool = (_state == .accessDenied) ? false : _lastSnapshot.screenSharingAvailable
            return (locked: locked, screenSharingAvailable: sharingOk, suggestedUsername: _lastSnapshot.suggestedUsername)
        }
    }

    /// Whether normal QUIC user-session input (`InputAndAXEngine`) is permitted in the current state.
    public static func allowsNormalUserSessionInput(_ state: VelaDesktopStateKind) -> Bool {
        state == .interactive || state == .securePrompt
    }

    /// Whether `NSPasteboard.general` (`TransientClipboard` or `ClipboardSyncManager`) may be touched.
    /// Strictly allowed ONLY in `.interactive` (never while locked, preLogon, accessDenied,
    /// transitioning, or during a `SecurePrompt` password/authorization dialog!).
    public static func allowsPasteboardAccess(_ state: VelaDesktopStateKind) -> Bool {
        state == .interactive
    }

    /// Whether on-demand `SnapshotRequest` must fail fast with `HOST_LOCKED` instead of invoking SCK.
    public static func shouldRejectSnapshotAsLocked(_ state: VelaDesktopStateKind) -> Bool {
        switch state {
        case .locked, .preLogon, .accessDenied, .transitioning:
            return true
        case .interactive, .securePrompt:
            return false
        }
    }

    // MARK: - Private

    private func evaluateLocked(
        snapshot: MacDesktopSystemSnapshot,
        nowUptime: TimeInterval,
        forceEpochBump: Bool
    ) -> EvaluationOutcome {
        _lastSnapshot = snapshot
        let prev = _state

        let resolved: VelaDesktopStateKind
        let desktopName: String
        let canCaptureSecure: Bool
        let inputFrozen: Bool

        if !snapshot.loginDone || !snapshot.onConsole {
            _transitioningSinceUptime = nil
            _hasReceivedPostUnlockKeyframe = false
            resolved = .preLogon
            desktopName = "LoginWindow"
            canCaptureSecure = snapshot.screenSharingAvailable
            inputFrozen = true
        } else if snapshot.screenIsLocked {
            _transitioningSinceUptime = nil
            _hasReceivedPostUnlockKeyframe = false
            if snapshot.screenSharingAvailable {
                resolved = .locked
                desktopName = "LockScreen"
                canCaptureSecure = true
                inputFrozen = true
            } else {
                resolved = .accessDenied
                desktopName = "LockScreen"
                canCaptureSecure = false
                inputFrozen = true
            }
        } else if let since = _transitioningSinceUptime {
            let elapsed = nowUptime - since
            if _hasReceivedPostUnlockKeyframe || elapsed >= transitionWatchdogSec {
                _transitioningSinceUptime = nil
                _hasReceivedPostUnlockKeyframe = false
                if snapshot.secureEventInputEnabled || snapshot.securityAgentOnScreen {
                    resolved = .securePrompt
                    desktopName = snapshot.securityAgentOnPrimaryWhileViewingVirtual
                        ? "SecurityAgent:Primary"
                        : "SecurityAgent"
                    canCaptureSecure = true
                    inputFrozen = false
                } else {
                    resolved = .interactive
                    desktopName = "Desktop"
                    canCaptureSecure = true
                    inputFrozen = false
                }
            } else {
                resolved = .transitioning
                desktopName = "Transitioning"
                canCaptureSecure = false
                inputFrozen = true
            }
        } else if snapshot.secureEventInputEnabled || snapshot.securityAgentOnScreen {
            resolved = .securePrompt
            desktopName = snapshot.securityAgentOnPrimaryWhileViewingVirtual
                ? "SecurityAgent:Primary"
                : "SecurityAgent"
            canCaptureSecure = true
            inputFrozen = false
        } else {
            resolved = .interactive
            desktopName = "Desktop"
            canCaptureSecure = true
            inputFrozen = false
        }

        let changed = (resolved != prev)
            || (_desktopName != desktopName)
            || (_canCaptureSecureDesktop != canCaptureSecure)
            || (_inputFrozen != inputFrozen)

        if changed || forceEpochBump {
            _desktopEpoch &+= 1
        }
        _state = resolved
        _desktopName = desktopName
        _canCaptureSecureDesktop = canCaptureSecure
        _inputFrozen = inputFrozen

        return currentOutcomeLocked(previousState: prev, stateChanged: changed)
    }

    private func currentOutcomeLocked(
        previousState: VelaDesktopStateKind,
        stateChanged: Bool
    ) -> EvaluationOutcome {
        EvaluationOutcome(
            previousState: previousState,
            state: _state,
            desktopEpoch: _desktopEpoch,
            stateChanged: stateChanged,
            desktopName: _desktopName,
            canCaptureSecureDesktop: _canCaptureSecureDesktop,
            canSendSas: false,
            inputFrozen: _inputFrozen,
            suggestedUsername: _lastSnapshot.suggestedUsername,
            securityAgentOnPrimaryWhileViewingVirtual: _lastSnapshot.securityAgentOnPrimaryWhileViewingVirtual
        )
    }
}
