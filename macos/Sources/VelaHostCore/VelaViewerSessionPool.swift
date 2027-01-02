import AVFoundation
import CoreGraphics
import CoreMedia
import CoreVideo
import CVelaCore
import Foundation
import ImageIO
import os
import QuartzCore
import Synchronization

/// Thread-safe mutable slot-routing handle shared between a live `VelaClientBridge` callback
/// closure and `VelaDesktopViewerViewModel`. Atomically updated when `reconcilePersistedHost`
/// rekeys a temporary draft UUID to an existing persisted `VelaSavedHost.id`, and invalidated
/// when the bridge is disconnected or superseded by a reconnect.
public final class SlotRouteHandle: @unchecked Sendable {
    private let lock = NSLock()
    private var currentSlotId: String
    private var valid: Bool = true

    public init(slotId: String) {
        self.currentSlotId = slotId
    }

    public var slotId: String {
        lock.withLock { currentSlotId }
    }

    public var isValid: Bool {
        lock.withLock { valid }
    }

    public func updateSlotId(_ newSlotId: String) {
        lock.withLock {
            currentSlotId = newSlotId
        }
    }

    public func invalidate() {
        lock.withLock {
            valid = false
        }
    }
}

/// Normalized 2D focus-borrow anchor point.
public struct VelaNormalizedPoint: Sendable, Equatable {
    public var xNorm: Double
    public var yNorm: Double

    public init(xNorm: Double = 0.5, yNorm: Double = 0.5) {
        self.xNorm = xNorm
        self.yNorm = yNorm
    }
}

/// Pure, testable classifier for macOS Desktop Viewer local keyboard shortcuts.
/// Ensures `Ctrl+Cmd+F` reliably toggles/exits fullscreen regardless of IME/CapsLock/focus,
/// while plain `Esc` (keyCode 53) is NEVER swallowed and always forwards to the remote host.
public enum VelaViewerKeyboardShortcut: Sendable, Equatable {
    case toggleFullScreen
    case switchHostTab(Int)
    case cycleHostTab(forward: Bool)
    case forwardToRemote

    public static func classify(
        keyCode: UInt16,
        charactersIgnoringModifiers: String? = nil,
        hasControl: Bool,
        hasCommand: Bool,
        hasOption: Bool,
        hasShift: Bool
    ) -> VelaViewerKeyboardShortcut {
        // Ctrl+Cmd+F (physical ANSI F keyCode 3, or 'f' on remapped layouts) reliably toggles fullscreen
        // without conflicting with Option chords or swallowing remote Esc (keyCode 53).
        let isFKey = (keyCode == 3) || (charactersIgnoringModifiers?.lowercased() == "f")
        if hasControl && hasCommand && !hasOption && isFKey {
            return .toggleFullScreen
        }
        // Cmd+1..Cmd+4 switches tabs directly
        if hasCommand && !hasControl && !hasOption && !hasShift {
            switch keyCode {
            case 18: return .switchHostTab(1)
            case 19: return .switchHostTab(2)
            case 20: return .switchHostTab(3)
            case 21: return .switchHostTab(4)
            default: break
            }
        }
        // Ctrl+Tab / Ctrl+Shift+Tab cycles open tabs
        if hasControl && !hasCommand && !hasOption && keyCode == 48 {
            return .cycleHostTab(forward: !hasShift)
        }
        return .forwardToRemote
    }
}

/// Per-host session state stored inside `VelaViewerSessionPool` for multi-host warm standby.
public struct VelaViewerHostSlotState: Sendable, Equatable, Identifiable {
    public let id: String
    public var connectionEpoch: UInt64
    public var savedHost: VelaSavedHost
    public var hostName: String
    public var hostOs: String
    public var isConnecting: Bool
    public var isTransportConnected: Bool
    public var isConnected: Bool
    public var isStandby: Bool
    public var failureMessage: String?
    public var statusText: String
    public var remoteAddress: String
    public var verifiedFingerprint: String

    public var isFailed: Bool {
        !isConnecting && !isConnected && failureMessage != nil
    }

    // Display target & v0.6 capability gating
    public var supportsDisplayTargetAndPause: Bool
    public var displays: [VelaHostDisplayInfo]
    public var activeDisplayId: String
    public var virtualSupported: Bool
    public var didApplyInitialDisplayTarget: Bool

    // Media & control preferences / telemetry
    public var hostAudioSupported: Bool
    public var audioEnabled: Bool
    public var displayMode: VelaViewerDisplayMode
    public var preferredRefreshHz: UInt16
    public var remoteResolutionText: String
    public var remoteVideoSize: CGSize
    public var liveFps: Int
    public var liveRttMs: Int?
    public var remoteBitrateKbps: UInt32
    public var remoteResolvedScale: UInt8
    public var didAutoCorrectDpiForSession: Bool
    public var isLikelyWanRoute: Bool
    public var wanRouteCandidate: Bool?
    public var wanRouteCandidateStreak: Int
    public var lastAppliedRefreshHz: UInt16
    public var autoRefreshCandidateHz: UInt16
    public var autoRefreshCandidateStreak: Int
    public var lastAutoRefreshSwitchAt: TimeInterval
    public var lastRequestedTarget: VelaViewerDisplayTarget?
    public var focusNoticeText: String?
    public var pendingFocusNoticePoint: VelaNormalizedPoint
    public var remoteScreenLocked: Bool
    public var remoteDesktopState: VelaDesktopStateKind
    public var remoteCanCaptureSecureDesktop: Bool
    public var remoteCanSendSas: Bool
    public var remoteInputFrozen: Bool
    public var remoteDesktopName: String
    public var remoteSuggestedUsername: String

    /// Scope the fallback to this slot and connection. Neither the secret nor a replayable
    /// command is retained. Only connection setup, never unlock, is retried.
    private struct PendingUnlock: Sendable, Equatable {
        let requestId: UInt32
        let epoch: UInt64
        let submittedAt: TimeInterval
    }
    private var pendingUnlock: PendingUnlock?

    public mutating func recordUnlockSubmission(
        requestId: UInt32, now: TimeInterval = ProcessInfo.processInfo.systemUptime
    ) {
        guard isConnected, hostOs.lowercased() == "windows",
              remoteDesktopState == .locked || remoteDesktopState == .preLogon else {
            pendingUnlock = nil
            return
        }
        pendingUnlock = PendingUnlock(requestId: requestId, epoch: connectionEpoch, submittedAt: now)
    }

    public mutating func rejectUnlock(requestId: UInt32) {
        if pendingUnlock?.requestId == requestId { pendingUnlock = nil }
    }

    public func shouldReconnectAfterDisconnect(
        _ reason: String, now: TimeInterval = ProcessInfo.processInfo.systemUptime
    ) -> Bool {
        reconnectFirstDelay(afterDisconnect: reason, now: now) != nil
    }

    /// The first dial delay, or nil when this disconnect must end the session.
    public func reconnectFirstDelay(
        afterDisconnect reason: String, now: TimeInterval = ProcessInfo.processInfo.systemUptime
    ) -> TimeInterval? {
        if VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: reason, wasConnected: isConnected) {
            return VelaViewerSessionPool.autoReconnectDelaysSec.first
        }
        guard isConnected, let pendingUnlock, pendingUnlock.epoch == connectionEpoch,
              (0...30).contains(now - pendingUnlock.submittedAt),
              !VelaViewerSessionPool.isTerminalDisconnect(reason) else { return nil }
        let lower = reason.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "control closed: unlock probe timeout" { return 0 }
        guard ["timed out", "timeout", "connection lost", "connection reset", "unexpected eof",
               "closed by peer", "connection aborted", "control closed"].contains(where: lower.contains)
        else { return nil }
        return VelaViewerSessionPool.autoReconnectDelaysSec.first
    }

    public init(savedHost: VelaSavedHost, connectionEpoch: UInt64 = 0) {
        self.id = savedHost.id
        self.connectionEpoch = connectionEpoch
        self.savedHost = savedHost
        self.hostName = savedHost.name
        self.hostOs = savedHost.hostOs
        self.isConnecting = true
        self.isTransportConnected = false
        self.isConnected = false
        self.isStandby = false
        self.failureMessage = nil
        self.statusText = "正在建立 mTLS 1.3 QUIC 连接…"
        self.remoteAddress = ""
        self.verifiedFingerprint = ""
        self.supportsDisplayTargetAndPause = false
        self.displays = []
        self.activeDisplayId = savedHost.resolvedDisplayTarget
        self.virtualSupported = false
        self.didApplyInitialDisplayTarget = false
        self.hostAudioSupported = false
        self.audioEnabled = savedHost.audioEnabled
        self.displayMode = savedHost.displayMode
        self.preferredRefreshHz = savedHost.preferredRefreshHz
        self.remoteResolutionText = ""
        self.remoteVideoSize = .zero
        self.liveFps = 0
        self.liveRttMs = nil
        self.remoteBitrateKbps = 0
        self.remoteResolvedScale = 1
        self.didAutoCorrectDpiForSession = false
        self.isLikelyWanRoute = false
        self.wanRouteCandidate = nil
        self.wanRouteCandidateStreak = 0
        self.lastAppliedRefreshHz = 0
        self.autoRefreshCandidateHz = 0
        self.autoRefreshCandidateStreak = 0
        self.lastAutoRefreshSwitchAt = 0
        self.lastRequestedTarget = nil
        self.focusNoticeText = nil
        self.pendingFocusNoticePoint = VelaNormalizedPoint()
        self.remoteScreenLocked = false
        self.remoteDesktopState = .interactive
        self.remoteCanCaptureSecureDesktop = false
        self.remoteCanSendSas = false
        self.remoteInputFrozen = false
        self.remoteDesktopName = ""
        self.remoteSuggestedUsername = ""
    }
}

/// Unlock form for the active, connected Viewer slot.
public struct VelaViewerUnlockFormState: Equatable, Sendable {
    private struct Connection: Equatable, Sendable {
        let slotId: String
        let epoch: UInt64
    }

    private var connection: Connection?
    private var pendingRequestId: UInt32?
    public var username = ""
    public var password = ""
    public private(set) var statusMessage: String?
    public private(set) var statusIsError = false
    public var isSubmitting: Bool { pendingRequestId != nil }

    public init() {}

    public mutating func synchronize(activeSlot: VelaViewerHostSlotState?, suggestedUsername: String = "") {
        guard let slot = activeSlot, slot.isConnected, slot.connectionEpoch != 0 else {
            self = Self()
            return
        }
        let current = Connection(slotId: slot.id, epoch: slot.connectionEpoch)
        if connection != current {
            self = Self()
            connection = current
        }
        if username.isEmpty { username = suggestedUsername }
        if slot.remoteDesktopState == .interactive && !slot.remoteScreenLocked {
            password = ""
            pendingRequestId = nil
            statusMessage = nil
            statusIsError = false
        }
    }

    public func canSubmit(to slot: VelaViewerHostSlotState) -> Bool {
        slot.isConnected && !isSubmitting && connection == Connection(slotId: slot.id, epoch: slot.connectionEpoch)
    }

    public mutating func setStatus(_ message: String, isError: Bool = false) {
        statusMessage = message
        statusIsError = isError
    }

    public mutating func recordQueuedSubmission(_ requestId: UInt32) {
        pendingRequestId = requestId
        password = ""
        setStatus(VelaCoreL10n.string("viewer.unlock.sending"))
    }

    public mutating func receiveResponse(
        slotId: String,
        epoch: UInt64,
        requestId: UInt32,
        accepted: Bool,
        errorCode: String?,
        message: String
    ) {
        guard connection == Connection(slotId: slotId, epoch: epoch),
              pendingRequestId == requestId else { return }
        pendingRequestId = nil
        if accepted {
            setStatus(message.isEmpty ? VelaCoreL10n.string("viewer.unlock.submitted") : message)
        } else if errorCode == "SCREEN_SHARING_DISABLED" {
            setStatus(message.isEmpty ? VelaCoreL10n.string("viewer.unlock.enable_screen_sharing_mac") : message, isError: true)
        } else if errorCode == "AUTH_FAILED" {
            setStatus(VelaCoreL10n.string("viewer.unlock.bad_credentials"), isError: true)
        } else {
            setStatus(message.isEmpty ? VelaCoreL10n.format("viewer.unlock.failed_format", errorCode ?? "UNKNOWN") : message, isError: true)
        }
    }
}

/// Pure, unit-testable presentation state for the unified Windows + macOS Desktop Viewer lock/unlock bar.
public struct VelaViewerUnlockBarState: Sendable, Equatable {
    public enum Mode: Sendable, Equatable {
        case hidden
        case unlockForm
        case accessDeniedHint
        case transitioningBanner
        case securePromptBadge
    }

    public let mode: Mode
    public let titleText: String
    public let actionHintText: String?
    public let showUsernameField: Bool
    public let showCtrlAltDelButton: Bool
    public let suggestedUsername: String

    public init(
        mode: Mode,
        titleText: String,
        actionHintText: String? = nil,
        showUsernameField: Bool = false,
        showCtrlAltDelButton: Bool = false,
        suggestedUsername: String = ""
    ) {
        self.mode = mode
        self.titleText = titleText
        self.actionHintText = actionHintText
        self.showUsernameField = showUsernameField
        self.showCtrlAltDelButton = showCtrlAltDelButton
        self.suggestedUsername = suggestedUsername
    }

    public static func resolve(
        hostOs: String,
        desktopState: VelaDesktopStateKind,
        legacyScreenLocked: Bool,
        screenSharingAvailable: Bool,
        canCaptureSecureDesktop: Bool,
        canSendSas: Bool,
        suggestedUsername: String,
        desktopName: String = ""
    ) -> VelaViewerUnlockBarState {
        let lowerOs = hostOs.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let isWindows = (lowerOs == "windows")
        let isMacOS = (lowerOs == "macos")

        // Normalize legacy v1 ScreenLockState hosts that never emitted DesktopStateV2.
        let effectiveState: VelaDesktopStateKind
        if desktopState == .interactive && legacyScreenLocked {
            if isMacOS && !screenSharingAvailable {
                effectiveState = .accessDenied
            } else {
                effectiveState = .locked
            }
        } else {
            effectiveState = desktopState
        }

        switch effectiveState {
        case .interactive:
            return VelaViewerUnlockBarState(mode: .hidden, titleText: "")

        case .securePrompt:
            let onPrimaryHint = desktopName.contains("Primary")
                ? "安全输入 / 授权弹窗（位于 Mac 主屏）"
                : "安全输入 / 授权弹窗"
            return VelaViewerUnlockBarState(
                mode: .securePromptBadge,
                titleText: onPrimaryHint,
                showCtrlAltDelButton: false,
                suggestedUsername: suggestedUsername
            )

        case .transitioning:
            return VelaViewerUnlockBarState(
                mode: .transitioningBanner,
                titleText: "正在恢复远程桌面会话…",
                suggestedUsername: suggestedUsername
            )

        case .accessDenied:
            let hint: String
            if isMacOS {
                hint = "请先在 Mac 系统设置 → 通用 → 共享中开启「屏幕共享」后即可远程解锁"
            } else if isWindows {
                hint = "远程 Windows 当前无法捕获锁屏桌面，请确认 VelaHostService 服务运行正常"
            } else {
                hint = "远程主机当前拒绝访问锁屏界面，请在本机解锁"
            }
            return VelaViewerUnlockBarState(
                mode: .accessDeniedHint,
                titleText: isMacOS ? "远程 Mac 已锁屏 · 屏幕共享未开启" : "远程电脑已锁屏 · 无法远程解锁",
                actionHintText: hint,
                showCtrlAltDelButton: isWindows || canSendSas,
                suggestedUsername: suggestedUsername
            )

        case .preLogon, .locked:
            let canRemoteUnlock: Bool
            if isMacOS {
                canRemoteUnlock = screenSharingAvailable || canCaptureSecureDesktop
            } else if isWindows {
                canRemoteUnlock = true
            } else {
                canRemoteUnlock = screenSharingAvailable || canCaptureSecureDesktop
            }
            if !canRemoteUnlock {
                return VelaViewerUnlockBarState(
                    mode: .accessDeniedHint,
                    titleText: isMacOS ? "远程 Mac 已锁屏 · 屏幕共享未开启" : "远程电脑已锁屏 · 当前无法远程解锁",
                    actionHintText: isMacOS
                        ? "请先在 Mac 系统设置 → 通用 → 共享中开启「屏幕共享」"
                        : "请先在远程主机本机解锁",
                    showCtrlAltDelButton: isWindows || canSendSas,
                    suggestedUsername: suggestedUsername
                )
            }
            let title: String
            if effectiveState == .preLogon {
                title = isMacOS ? "远程 Mac 处于登录界面" : "远程电脑处于登录前界面"
            } else if isWindows {
                title = "远程 Windows 已锁屏"
            } else if isMacOS {
                title = "远程 Mac 已锁屏"
            } else {
                title = "远程电脑已锁屏"
            }
            return VelaViewerUnlockBarState(
                mode: .unlockForm,
                titleText: title,
                showUsernameField: isMacOS || effectiveState == .preLogon,
                showCtrlAltDelButton: isWindows || canSendSas,
                suggestedUsername: suggestedUsername
            )
        }
    }
}

/// Control command emitted by `VelaViewerSessionPool` transitions so the caller forwards
/// exact wire messages over each slot's `VelaClientBridge`.
public struct VelaViewerSlotCommand: Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case videoStreamPaused(Bool)
        case audioEnabled(Bool)
        case requestKeyframe
        case displayTarget(String)
    }

    public let slotId: String
    public let kind: Kind

    public init(slotId: String, kind: Kind) {
        self.slotId = slotId
        self.kind = kind
    }
}

/// Result of opening or focusing a host slot in `VelaViewerSessionPool`.
public struct VelaViewerOpenSlotResult: Sendable, Equatable {
    public let slotId: String
    public let connectionEpoch: UInt64
    public let didSwitchExisting: Bool
    public let atCapacity: Bool
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        connectionEpoch: UInt64 = 0,
        didSwitchExisting: Bool,
        atCapacity: Bool,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.connectionEpoch = connectionEpoch
        self.didSwitchExisting = didSwitchExisting
        self.atCapacity = atCapacity
        self.commands = commands
    }
}

/// Atomic outcome of recording QUIC+mTLS transport connect (before `HelloAck`).
public struct VelaViewerTransportConnectedOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let fingerprint: String
    public let isLikelyWanRoute: Bool

    public init(slotId: String, isActive: Bool, fingerprint: String, isLikelyWanRoute: Bool) {
        self.slotId = slotId
        self.isActive = isActive
        self.fingerprint = fingerprint
        self.isLikelyWanRoute = isLikelyWanRoute
    }
}

/// Atomic outcome of host `HelloAck` confirmation (gates `isConnected = true`).
public struct VelaViewerHelloAckOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let slot: VelaViewerHostSlotState
    public let targetRefreshHz: UInt16
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        isActive: Bool,
        slot: VelaViewerHostSlotState,
        targetRefreshHz: UInt16,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.isActive = isActive
        self.slot = slot
        self.targetRefreshHz = targetRefreshHz
        self.commands = commands
    }
}

/// Atomic outcome of marking a connected slot for bounded silent auto-reconnect
/// (e.g., Windows WTS session handoff `session 2 -> session 1` closing cleanly with code 0).
public struct VelaViewerAutoReconnectOutcome: Sendable, Equatable {
    public let slotId: String
    public let hostName: String
    public let wasActive: Bool
    public let bumpedEpoch: UInt64
    public let slot: VelaViewerHostSlotState

    public init(
        slotId: String,
        hostName: String,
        wasActive: Bool,
        bumpedEpoch: UInt64,
        slot: VelaViewerHostSlotState
    ) {
        self.slotId = slotId
        self.hostName = hostName
        self.wasActive = wasActive
        self.bumpedEpoch = bumpedEpoch
        self.slot = slot
    }
}

/// Atomic outcome of handling a `Pong` heartbeat without re-entering the pool lock.
public struct VelaViewerPongOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let measuredRttMs: Int?
    public let bitrateKbps: UInt32
    public let desiredRefreshHzUpdate: UInt16?
    public let isLikelyWanRoute: Bool
    public let didChangeWanRoute: Bool

    public init(
        slotId: String,
        isActive: Bool,
        measuredRttMs: Int?,
        bitrateKbps: UInt32,
        desiredRefreshHzUpdate: UInt16?,
        isLikelyWanRoute: Bool = false,
        didChangeWanRoute: Bool = false
    ) {
        self.slotId = slotId
        self.isActive = isActive
        self.measuredRttMs = measuredRttMs
        self.bitrateKbps = bitrateKbps
        self.desiredRefreshHzUpdate = desiredRefreshHzUpdate
        self.isLikelyWanRoute = isLikelyWanRoute
        self.didChangeWanRoute = didChangeWanRoute
    }
}

/// Result of switching active tab between connected host slots.
public struct VelaViewerSwitchResult: Sendable, Equatable {
    public let switched: Bool
    public let commands: [VelaViewerSlotCommand]

    public init(switched: Bool, commands: [VelaViewerSlotCommand]) {
        self.switched = switched
        self.commands = commands
    }
}

/// Outcome of transitioning a failed connection slot into in-place retryable state.
public struct VelaViewerSlotFailureOutcome: Sendable, Equatable {
    public let slotId: String
    public let hostName: String
    public let wasActive: Bool
    public let wasConnected: Bool
    public let bumpedEpoch: UInt64
    public let slot: VelaViewerHostSlotState

    public init(
        slotId: String,
        hostName: String,
        wasActive: Bool,
        wasConnected: Bool,
        bumpedEpoch: UInt64,
        slot: VelaViewerHostSlotState
    ) {
        self.slotId = slotId
        self.hostName = hostName
        self.wasActive = wasActive
        self.wasConnected = wasConnected
        self.bumpedEpoch = bumpedEpoch
        self.slot = slot
    }
}

/// Outcome of retrying a failed slot in place with a freshly bumped connection epoch.
public struct VelaViewerRetrySlotResult: Sendable, Equatable {
    public let slotId: String
    public let connectionEpoch: UInt64
    public let slot: VelaViewerHostSlotState
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        connectionEpoch: UInt64,
        slot: VelaViewerHostSlotState,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.connectionEpoch = connectionEpoch
        self.slot = slot
        self.commands = commands
    }
}

/// Result of removing/disconnecting a host slot.
public struct VelaViewerRemoveSlotResult: Sendable, Equatable {
    public let removedSlotId: String
    public let hostName: String
    public let wasActive: Bool
    public let wasConnected: Bool
    public let nextActiveSlotId: String?
    public let commands: [VelaViewerSlotCommand]

    public init(
        removedSlotId: String = "",
        hostName: String = "",
        wasActive: Bool = false,
        wasConnected: Bool = false,
        nextActiveSlotId: String?,
        commands: [VelaViewerSlotCommand]
    ) {
        self.removedSlotId = removedSlotId
        self.hostName = hostName
        self.wasActive = wasActive
        self.wasConnected = wasConnected
        self.nextActiveSlotId = nextActiveSlotId
        self.commands = commands
    }
}

/// Thread-safe, pure-state multi-host session pool (up to 4 concurrent connected hosts) enforcing:
/// 1. Strict single active slot callback isolation (`isEpochActive(_:)` safe on background threads).
/// 2. Capability-gated warm standby (`VideoStreamControl` is sent ONLY if host advertised `HostDisplaysUpdate`).
/// 3. First-connect `"primary"` default + per-host `preferredDisplayTarget` preservation.
/// 4. Atomic single-lock transitions (`markSlotTransportConnected`, `markSlotHelloAcked`, `recordPong`)
///    to guarantee non-reentrant `NSLock` safety and `HelloAck`-gated connected state.
public final class VelaViewerSessionPool: @unchecked Sendable {
    public static let maxConcurrentHosts: Int = 4

    private let lock = NSLock()
    private var slotsStorage: [String: VelaViewerHostSlotState] = [:]
    private var slotOrderStorage: [String] = []
    private var activeSlotIdStorage: String?
    private var activeHistoryStorage: [String] = []
    private var nextEpochStorage: UInt64 = 0
    private var epochToSlotIdStorage: [UInt64: String] = [:]

    public init() {}

    /// Current monotonically increasing epoch watermark (useful for verifying epoch bumps on cancel/retry).
    public var currentEpochCounter: UInt64 {
        lock.withLock { nextEpochStorage }
    }

    /// Pure, lock-free refresh-rate calculation safe to invoke from both inside and outside the pool lock.
    public static func computeTargetRefreshHz(
        preferredHz: UInt16,
        screenMaxHz: UInt16,
        rttMs: Int?,
        isLikelyWanRoute: Bool
    ) -> UInt16 {
        if preferredHz >= 30 {
            return min(120, preferredHz)
        }
        return VelaViewerDisplayPlanner.recommendedAutoRefreshHz(
            screenMaxHz: screenMaxHz,
            rttMs: rttMs,
            isLikelyWanRoute: isLikelyWanRoute
        )
    }

    private static func isAuthRejection(_ lower: String) -> Bool {
        lower.range(of: #"(?:^|[\s(])401(?:$|[\s),:;])"#, options: .regularExpression) != nil ||
            ["unauthorized", "rejected", "pairing", "auth_"].contains(where: lower.contains)
    }

    /// Formats a clear user-facing disconnect or pre-HelloAck rejection message.
    public static func formatDisconnectMessage(
        reason: String,
        wasConnected: Bool,
        hostName: String = "",
        hasRemainingSlot: Bool = false
    ) -> String {
        let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = trimmed.lowercased()
        let hostPrefix = hostName.isEmpty ? "" : "「\(hostName)」"

        if !wasConnected {
            if lower.contains("client_upgrade_required") {
                return "连接\(hostPrefix)被拒绝：主机要求升级 Vela 客户端版本"
            }
            if lower.contains("fingerprint mismatch") {
                return "连接\(hostPrefix)被拒绝：主机指纹与已保存的记录不符，请核对主机身份"
            }
            if isAuthRejection(lower) {
                return "连接\(hostPrefix)被主机拒绝：配对码无效、已过期或尚未授权，请重新复制最新配对码"
            }
            if trimmed.isEmpty {
                return "连接\(hostPrefix)失败：主机未完成握手，请确认网络可达与最新配对码"
            }
            return "连接\(hostPrefix)失败 · \(trimmed)"
        }

        if hasRemainingSlot {
            return trimmed.isEmpty ? "当前主机已断开" : "当前主机已断开 · \(trimmed)"
        }
        return trimmed.isEmpty ? "已断开连接" : "已断开 · \(trimmed)"
    }

    /// Expanded bounded silent auto-reconnect schedule (`9.4s` total budget, `200ms` initial retry)
    /// for seamless Windows Winlogon <-> User session handoff and in-place host restarts.
    public static let autoReconnectDelaysSec: [Double] = [0.20, 0.40, 0.80, 1.50, 2.50, 4.00]

    private static let handoffMessages = ["session handoff", "session handoff to winlogon", "session_handoff", "server shutdown"]

    private static func isCleanHandoff(_ lower: String) -> Bool {
        // Match the full peer reason after removing known FFI and QUIC wrappers.
        var detail = lower[...]
        let control = "control closed: "
        let readError = "quic read error: connection lost ("
        let peer = "closed by peer: "
        let success = " (code 0)"
        if detail.hasPrefix(control) { detail.removeFirst(control.count) }
        if detail.hasPrefix(readError), detail.hasSuffix(")") {
            detail.removeFirst(readError.count)
            detail.removeLast()
        }
        if detail.hasPrefix(peer) { detail.removeFirst(peer.count) }
        if detail.hasSuffix(success) { detail.removeLast(success.count) }
        return handoffMessages.contains(String(detail))
    }

    public static func isTerminalDisconnect(_ reason: String) -> Bool {
        let lower = reason.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if isCleanHandoff(lower) { return false }
        return isAuthRejection(lower) ||
            (lower.contains("(code ") && !lower.contains("(code 0)")) ||
            ["fingerprint", "certificate", "cancel", "locally closed", "closed locally", "client shutdown",
             "upgrade_required", "peer disconnected", "peer closed connection ("].contains(where: lower.contains) ||
            handoffMessages.contains(where: lower.contains)
    }

    /// Only a connected slot and an explicit clean handoff qualify for a fast reconnect.
    public static func shouldAutoReconnectOnDisconnect(reason: String, wasConnected: Bool) -> Bool {
        wasConnected && isCleanHandoff(reason.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }

    /// Bounded retry delays (seconds, ~55s total) for silently re-announcing attached gamepads
    /// after Windows reports ViGEmBus unavailable, allowing seamless recovery right after the user
    /// finishes installing or enabling ViGEmBus without reconnecting the Viewer.
    public static let gamepadDriverRetryDelaysSec: [Double] = [4.0, 6.0, 8.0, 10.0, 12.0, 15.0]

    /// Pure policy deciding whether to schedule another background `GamepadConnect` retry when a
    /// remote Windows host reports `driver_ready == false`.
    public static func shouldScheduleGamepadDriverRetry(
        driverReady: Bool,
        hasLocalGamepads: Bool,
        currentAttempt: Int
    ) -> Bool {
        guard !driverReady else { return false }
        guard hasLocalGamepads else { return false }
        return currentAttempt >= 0 && currentAttempt < gamepadDriverRetryDelaysSec.count
    }

    public var activeSlotId: String? {
        lock.withLock { activeSlotIdStorage }
    }

    public var slotOrder: [String] {
        lock.withLock { slotOrderStorage }
    }

    public var orderedSlots: [VelaViewerHostSlotState] {
        lock.withLock {
            slotOrderStorage.compactMap { slotsStorage[$0] }
        }
    }

    public var activeSlot: VelaViewerHostSlotState? {
        lock.withLock {
            guard let id = activeSlotIdStorage else { return nil }
            return slotsStorage[id]
        }
    }

    /// Authoritative single-source-of-truth check for whether any slot is currently `isConnected`.
    public var hasAnyConnectedSlot: Bool {
        lock.withLock {
            slotsStorage.values.contains { $0.isConnected }
        }
    }

    /// Computes measured viewer RTT (ms) from a `Pong(tsUs, rttUs)` reply.
    /// Prefers client wall-clock `(nowUs - tsUs) / 1_000` whenever `tsUs > 0 && nowUs >= tsUs && (nowUs - tsUs) < 10_000_000`
    /// (matching Android and immune to legacy hosts echoing `procUs` or hardcoded `1` in `rtt_us`),
    /// falling back to `rttUs` only when `tsUs == 0`.
    public static func computeMeasuredPongRttMs(
        tsUs: UInt64,
        rttUs: UInt32,
        nowUs: UInt64
    ) -> Int? {
        if tsUs > 0 && nowUs >= tsUs && (nowUs - tsUs) < 10_000_000 {
            return max(1, Int((nowUs - tsUs) / 1_000))
        }
        if tsUs == 0 && rttUs > 0 {
            return max(1, Int(rttUs / 1_000))
        }
        return nil
    }

    public func slot(for id: String) -> VelaViewerHostSlotState? {
        lock.withLock { slotsStorage[id] }
    }

    /// Resolves the live slot ID for `epoch` (survives `reconcilePersistedHost` rekeying) or `nil`
    /// if the epoch is stale / already disconnected.
    public func slotId(forEpoch epoch: UInt64) -> String? {
        lock.withLock {
            resolveSlotIdLocked(forEpoch: epoch)
        }
    }

    /// Lock-protected hot-path gate called directly from `VelaClientBridge` background callbacks.
    /// Ensures background standby slots NEVER feed frames/audio/cursor into the single decoder/canvas.
    public func isSlotActive(_ slotId: String) -> Bool {
        lock.withLock { activeSlotIdStorage == slotId }
    }

    /// Epoch-safe hot-path gate for video/still pre-decoding (allows active connecting slot to decode
    /// the initial IDR arriving right alongside `HelloAck` without dropping it).
    public func isEpochActive(_ epoch: UInt64) -> Bool {
        lock.withLock {
            guard let id = resolveSlotIdLocked(forEpoch: epoch) else { return false }
            return activeSlotIdStorage == id
        }
    }

    /// Epoch-safe hot-path gate for audio and cursor updates (requires active slot + `HelloAck`).
    public func isEpochActiveAndConnected(_ epoch: UInt64) -> Bool {
        lock.withLock {
            guard let id = resolveSlotIdLocked(forEpoch: epoch),
                  activeSlotIdStorage == id,
                  let entry = slotsStorage[id] else {
                return false
            }
            return entry.isConnected
        }
    }

    /// Mutates a slot cleanly in place. Callers MUST NOT call other `VelaViewerSessionPool` methods
    /// inside `transform`; use dedicated atomic methods (`markSlotTransportConnected`,
    /// `markSlotHelloAcked`, `recordPong`) for cross-field / active-state transitions.
    public func updateSlot(_ slotId: String, _ transform: (inout VelaViewerHostSlotState) -> Void) {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else { return }
            transform(&entry)
            slotsStorage[slotId] = entry
        }
    }

    /// Atomically records transport-level QUIC+mTLS connect (WITHOUT setting `isConnected = true`,
    /// which remains gated on `HelloAck`). Never re-enters `lock`.
    public func markSlotTransportConnected(
        epoch: UInt64,
        remote: String,
        fingerprint: String,
        isLikelyWanRoute: Bool
    ) -> VelaViewerTransportConnectedOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            entry.isTransportConnected = true
            entry.remoteAddress = remote
            if VelaSavedHost.isValidTlsFingerprintHex(fingerprint) {
                entry.verifiedFingerprint = fingerprint
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                    .lowercased()
                    .filter { !$0.isWhitespace && $0 != ":" }
            } else if let recoveredP2p = VelaSavedHost.extractP2pEndpointId(fromPeerId: fingerprint),
                      entry.savedHost.p2pEndpointId.isEmpty {
                entry.savedHost.p2pEndpointId = recoveredP2p
            }
            entry.isLikelyWanRoute = isLikelyWanRoute
            entry.wanRouteCandidate = nil
            entry.wanRouteCandidateStreak = 0
            entry.isStandby = !isActive
            if !entry.isConnected {
                entry.isConnecting = true
                entry.statusText = "正在验证主机授权…"
            }
            slotsStorage[slotId] = entry
            return VelaViewerTransportConnectedOutcome(
                slotId: slotId,
                isActive: isActive,
                fingerprint: entry.verifiedFingerprint,
                isLikelyWanRoute: isLikelyWanRoute
            )
        }
    }

    /// Atomically transitions a slot to `isConnected = true` upon host `HelloAck`, computing standby
    /// status, target refresh rate, and background pause/mute commands under a single lock acquisition.
    public func markSlotHelloAcked(
        epoch: UInt64,
        hostName: String,
        displayWidth: UInt16,
        displayHeight: UInt16,
        scale: UInt8,
        codecLabel: String,
        screenMaxHz: UInt16
    ) -> VelaViewerHelloAckOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            entry.isConnecting = false
            entry.isTransportConnected = true
            entry.isConnected = true
            entry.isStandby = !isActive
            entry.failureMessage = nil
            if !hostName.isEmpty {
                entry.hostName = hostName
                entry.savedHost.name = hostName
            }
            entry.remoteResolvedScale = scale
            if displayWidth > 0 && displayHeight > 0 {
                entry.remoteVideoSize = CGSize(width: Int(displayWidth), height: Int(displayHeight))
                entry.remoteResolutionText = "\(displayWidth)×\(displayHeight) · \(codecLabel)"
            }
            entry.statusText = entry.remoteAddress.isEmpty
                ? "已连接"
                : "已连接 · \(entry.remoteAddress)"

            let targetHz = Self.computeTargetRefreshHz(
                preferredHz: entry.preferredRefreshHz,
                screenMaxHz: screenMaxHz,
                rttMs: entry.liveRttMs,
                isLikelyWanRoute: entry.isLikelyWanRoute
            )
            entry.lastAppliedRefreshHz = targetHz

            var cmds: [VelaViewerSlotCommand] = []
            if !isActive {
                if entry.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .videoStreamPaused(true)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .audioEnabled(false)))
            }

            slotsStorage[slotId] = entry
            return VelaViewerHelloAckOutcome(
                slotId: slotId,
                isActive: isActive,
                slot: entry,
                targetRefreshHz: targetHz,
                commands: cmds
            )
        }
    }

    /// Hysteresis thresholds for auto refresh-rate adaptation (`preferredRefreshHz == 0`):
    /// prevents transient LAN Wi-Fi / 4K game RTT blips (e.g. 16ms) from oscillating `120 <-> 60Hz`
    /// every 2s and forcing remote display mode changes or encoder restarts.
    public static let autoRefreshDowngradeRttMs: Int = 35
    public static let autoRefreshUpgradeRttMs: Int = 15
    public static let autoRefreshRequiredConsecutivePongs: Int = 5
    public static let autoRefreshSwitchCooldownSec: TimeInterval = 30.0

    /// Schmitt-trigger RTT thresholds for classifying `isLikelyWanRoute` from live measured `Pong`
    /// RTT instead of static IP prefix alone (`< 10ms` sustained -> LAN, `>= 15ms` sustained -> WAN,
    /// `10..<15ms` deadband preserves current classification). For verified private RFC 1918 / ULA
    /// LAN sockets, require stronger sustained high-RTT (`>= 30ms` for 6 consecutive pongs) before
    /// demoting to WAN so home Wi-Fi 15–28ms jitter never triggers windowed resolution resets.
    public static let wanRouteLanRttThresholdMs: Int = 10
    public static let wanRouteWanRttThresholdMs: Int = 15
    public static let wanRouteRequiredConsecutivePongs: Int = 3
    public static let privateLanWanDemoteRttThresholdMs: Int = 30
    public static let privateLanWanDemoteConsecutivePongs: Int = 6

    /// Atomically records heartbeat `Pong` telemetry and computes any auto refresh-rate adjustment
    /// under a single lock acquisition (eliminating `updateSlot` -> `activeSlot` lock re-entrancy),
    /// applying Schmitt-trigger RTT hysteresis, consecutive-Pong debouncing, and a cooldown window.
    public func recordPong(
        epoch: UInt64,
        measuredRttMs: Int?,
        bitrateKbps: UInt32,
        screenMaxHz: UInt16,
        now: TimeInterval = CFAbsoluteTimeGetCurrent()
    ) -> VelaViewerPongOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            var didChangeWanRoute = false
            if let measuredRttMs {
                entry.liveRttMs = measuredRttMs
                let isPrivateLanSocket = !entry.remoteAddress.isEmpty
                    && !VelaSavedHost.isWanRemoteAddress(entry.remoteAddress)
                let wanThresholdMs = isPrivateLanSocket
                    ? Self.privateLanWanDemoteRttThresholdMs
                    : Self.wanRouteWanRttThresholdMs
                let candidateIsWan: Bool?
                if measuredRttMs < Self.wanRouteLanRttThresholdMs {
                    candidateIsWan = false
                } else if measuredRttMs >= wanThresholdMs {
                    candidateIsWan = true
                } else {
                    candidateIsWan = nil
                }

                if let candidateIsWan, candidateIsWan != entry.isLikelyWanRoute {
                    let requiredStreak = (candidateIsWan && isPrivateLanSocket)
                        ? Self.privateLanWanDemoteConsecutivePongs
                        : Self.wanRouteRequiredConsecutivePongs
                    if entry.wanRouteCandidate == candidateIsWan {
                        entry.wanRouteCandidateStreak += 1
                    } else {
                        entry.wanRouteCandidate = candidateIsWan
                        entry.wanRouteCandidateStreak = 1
                    }
                    if entry.wanRouteCandidateStreak >= requiredStreak {
                        entry.isLikelyWanRoute = candidateIsWan
                        entry.wanRouteCandidate = nil
                        entry.wanRouteCandidateStreak = 0
                        didChangeWanRoute = true
                    }
                } else {
                    entry.wanRouteCandidate = nil
                    entry.wanRouteCandidateStreak = 0
                }
            }
            entry.remoteBitrateKbps = bitrateKbps
            var desiredHzUpdate: UInt16?
            if entry.preferredRefreshHz == 0, let rtt = entry.liveRttMs {
                let highHz = min(120, max(60, screenMaxHz))
                let currentHz = entry.lastAppliedRefreshHz > 0 ? entry.lastAppliedRefreshHz : highHz
                let candidateHz: UInt16?
                if currentHz > 60 && rtt > Self.autoRefreshDowngradeRttMs {
                    candidateHz = 60
                } else if currentHz < highHz && rtt <= Self.autoRefreshUpgradeRttMs {
                    candidateHz = highHz
                } else {
                    candidateHz = nil
                }

                if let targetHz = candidateHz, targetHz != currentHz {
                    if entry.autoRefreshCandidateHz == targetHz {
                        entry.autoRefreshCandidateStreak += 1
                    } else {
                        entry.autoRefreshCandidateHz = targetHz
                        entry.autoRefreshCandidateStreak = 1
                    }
                    let cooldownElapsed = entry.lastAutoRefreshSwitchAt <= 0
                        || (now - entry.lastAutoRefreshSwitchAt) >= Self.autoRefreshSwitchCooldownSec
                    if entry.autoRefreshCandidateStreak >= Self.autoRefreshRequiredConsecutivePongs
                        && cooldownElapsed {
                        entry.lastAppliedRefreshHz = targetHz
                        entry.autoRefreshCandidateHz = 0
                        entry.autoRefreshCandidateStreak = 0
                        entry.lastAutoRefreshSwitchAt = now
                        desiredHzUpdate = targetHz
                    }
                } else {
                    entry.autoRefreshCandidateHz = 0
                    entry.autoRefreshCandidateStreak = 0
                }
            } else {
                entry.autoRefreshCandidateHz = 0
                entry.autoRefreshCandidateStreak = 0
            }
            slotsStorage[slotId] = entry
            return VelaViewerPongOutcome(
                slotId: slotId,
                isActive: isActive,
                measuredRttMs: measuredRttMs,
                bitrateKbps: bitrateKbps,
                desiredRefreshHzUpdate: desiredHzUpdate,
                isLikelyWanRoute: entry.isLikelyWanRoute,
                didChangeWanRoute: didChangeWanRoute
            )
        }
    }

    /// Opens a new slot (or activates an existing matching slot) while placing any previously active
    /// connected host into warm standby. If a matching slot is currently in failed state, restarts it
    /// in place with a freshly bumped epoch (`didSwitchExisting == false`).
    public func openSlot(for host: VelaSavedHost) -> VelaViewerOpenSlotResult {
        lock.withLock {
            if let existingId = findExistingSlotIdLocked(for: host),
               let existing = slotsStorage[existingId] {
                if existing.isFailed {
                    if let retryRes = retrySlotLocked(existingId, updatedHost: host) {
                        return VelaViewerOpenSlotResult(
                            slotId: retryRes.slotId,
                            connectionEpoch: retryRes.connectionEpoch,
                            didSwitchExisting: false,
                            atCapacity: false,
                            commands: retryRes.commands
                        )
                    }
                }
                let switchRes = switchToSlotLocked(existingId)
                let existingEpoch = slotsStorage[existingId]?.connectionEpoch ?? 0
                return VelaViewerOpenSlotResult(
                    slotId: existingId,
                    connectionEpoch: existingEpoch,
                    didSwitchExisting: true,
                    atCapacity: false,
                    commands: switchRes.commands
                )
            }

            guard slotOrderStorage.count < Self.maxConcurrentHosts else {
                let activeId = activeSlotIdStorage ?? ""
                let activeEpoch = slotsStorage[activeId]?.connectionEpoch ?? 0
                return VelaViewerOpenSlotResult(
                    slotId: activeId,
                    connectionEpoch: activeEpoch,
                    didSwitchExisting: false,
                    atCapacity: true,
                    commands: []
                )
            }

            var cmds: [VelaViewerSlotCommand] = []
            if let prevId = activeSlotIdStorage, var prev = slotsStorage[prevId] {
                recordActiveHistoryLocked(prevId)
                prev.isStandby = true
                slotsStorage[prevId] = prev
                if prev.isConnected {
                    if prev.supportsDisplayTargetAndPause {
                        cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .videoStreamPaused(true)))
                    }
                    cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .audioEnabled(false)))
                }
            }

            nextEpochStorage &+= 1
            let epoch = nextEpochStorage
            let created = VelaViewerHostSlotState(savedHost: host, connectionEpoch: epoch)
            slotsStorage[created.id] = created
            epochToSlotIdStorage[epoch] = created.id
            slotOrderStorage.append(created.id)
            activeSlotIdStorage = created.id

            return VelaViewerOpenSlotResult(
                slotId: created.id,
                connectionEpoch: epoch,
                didSwitchExisting: false,
                atCapacity: false,
                commands: cmds
            )
        }
    }

    /// Immediately cancels an in-flight connecting tab: invalidates its epoch, bumps the epoch counter,
    /// removes the tab, and restores the previously active tab (emitting resume + keyframe commands).
    public func cancelConnectingSlot(_ slotId: String) -> VelaViewerRemoveSlotResult? {
        lock.withLock {
            guard let entry = slotsStorage[slotId],
                  entry.isConnecting && !entry.isConnected else {
                return nil
            }
            return removeSlotLocked(slotId, preferPreviousActive: true)
        }
    }

    /// Marks an active or background connecting attempt as failed IN PLACE (preserving its tab position
    /// and host settings for one-click retry) while invalidating and bumping the connection epoch so
    /// late callbacks from the failed transport are strictly ignored.
    public func markSlotFailed(forEpoch epoch: UInt64, message: String) -> VelaViewerSlotFailureOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            if epochToSlotIdStorage[epoch] == slotId {
                epochToSlotIdStorage.removeValue(forKey: epoch)
            }
            nextEpochStorage &+= 1
            let bumped = nextEpochStorage

            let wasActive = (activeSlotIdStorage == slotId)
            let wasConnected = entry.isConnected
            entry.connectionEpoch = 0
            entry.isConnecting = false
            entry.isTransportConnected = false
            entry.isConnected = false
            entry.isStandby = !wasActive
            entry.failureMessage = message
            entry.statusText = message
            entry.liveFps = 0
            entry.liveRttMs = nil
            slotsStorage[slotId] = entry

            return VelaViewerSlotFailureOutcome(
                slotId: slotId,
                hostName: entry.hostName,
                wasActive: wasActive,
                wasConnected: wasConnected,
                bumpedEpoch: bumped,
                slot: entry
            )
        }
    }

    /// Transitions an already-connected slot into a clean, non-error reconnecting state
    /// while invalidating the closed epoch so late transport events are ignored.
    public func beginAutoReconnect(
        forEpoch epoch: UInt64,
        statusMessage: String = "正在切换远程桌面会话…"
    ) -> VelaViewerAutoReconnectOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            if epochToSlotIdStorage[epoch] == slotId {
                epochToSlotIdStorage.removeValue(forKey: epoch)
            }
            nextEpochStorage &+= 1
            let bumped = nextEpochStorage

            let wasActive = (activeSlotIdStorage == slotId)
            entry.connectionEpoch = 0
            entry.isConnecting = true
            entry.isTransportConnected = false
            entry.isConnected = false
            entry.isStandby = !wasActive
            entry.failureMessage = nil
            entry.statusText = statusMessage
            entry.didApplyInitialDisplayTarget = false
            entry.didAutoCorrectDpiForSession = false
            entry.liveFps = 0
            entry.liveRttMs = nil
            slotsStorage[slotId] = entry

            return VelaViewerAutoReconnectOutcome(
                slotId: slotId,
                hostName: entry.hostName,
                wasActive: wasActive,
                bumpedEpoch: bumped,
                slot: entry
            )
        }
    }

    /// Allocates a fresh connection epoch for a slot already in pending auto-reconnect state
    /// (`isConnecting == true && !isConnected`) without changing tab focus unless already active.
    public func beginScheduledReconnectDial(
        _ slotId: String,
        statusMessage: String
    ) -> VelaViewerRetrySlotResult? {
        lock.withLock {
            guard var entry = slotsStorage[slotId],
                  entry.isConnecting && !entry.isConnected else {
                return nil
            }
            if entry.connectionEpoch != 0, epochToSlotIdStorage[entry.connectionEpoch] == slotId {
                epochToSlotIdStorage.removeValue(forKey: entry.connectionEpoch)
            }
            nextEpochStorage &+= 1
            let newEpoch = nextEpochStorage
            entry.connectionEpoch = newEpoch
            entry.isConnecting = true
            entry.isTransportConnected = false
            entry.isConnected = false
            entry.failureMessage = nil
            entry.statusText = statusMessage
            entry.didApplyInitialDisplayTarget = false
            entry.didAutoCorrectDpiForSession = false
            entry.liveFps = 0
            entry.liveRttMs = nil
            slotsStorage[slotId] = entry
            epochToSlotIdStorage[newEpoch] = slotId

            return VelaViewerRetrySlotResult(
                slotId: slotId,
                connectionEpoch: newEpoch,
                slot: entry,
                commands: []
            )
        }
    }

    /// Retries a failed slot IN PLACE at its original tab index, allocating a freshly bumped connection
    /// epoch and focusing the tab while placing any previously active connected tab into warm standby.
    public func retrySlot(_ slotId: String) -> VelaViewerRetrySlotResult? {
        lock.withLock {
            retrySlotLocked(slotId, updatedHost: nil)
        }
    }

    /// Switches the active foreground slot, pausing the outgoing v0.6 host and resuming + requesting
    /// an IDR keyframe from the incoming host.
    public func switchToSlot(_ targetSlotId: String) -> VelaViewerSwitchResult {
        lock.withLock {
            switchToSlotLocked(targetSlotId)
        }
    }

    /// Cycles forward/backward across currently open slots (`⌃Tab` / `⌃⇧Tab`).
    public func cycleSlot(forward: Bool) -> VelaViewerSwitchResult {
        lock.withLock {
            guard slotOrderStorage.count > 1,
                  let currentId = activeSlotIdStorage,
                  let idx = slotOrderStorage.firstIndex(of: currentId) else {
                return VelaViewerSwitchResult(switched: false, commands: [])
            }
            let count = slotOrderStorage.count
            let nextIdx = forward ? (idx + 1) % count : (idx - 1 + count) % count
            return switchToSlotLocked(slotOrderStorage[nextIdx])
        }
    }

    /// Resolves a 1-based tab shortcut (`⌘1`..`⌘4`) to its slot ID.
    public func slotId(atShortcutNumber number: Int) -> String? {
        lock.withLock {
            let idx = number - 1
            guard idx >= 0, idx < slotOrderStorage.count else { return nil }
            return slotOrderStorage[idx]
        }
    }

    /// Records `HostDisplaysUpdate` on `slotId` and returns any immediate follow-up wire commands:
    /// - If `slotId` is in standby: enforces `VideoStreamControl(paused: true)`.
    /// - If `slotId` is active and hasn't applied initial target yet: switches to `savedHost.resolvedDisplayTarget`
    ///   (`"primary"` by default on Mac/PC, or remembered target) when available and different from `activeDisplayId`.
    public func handleHostDisplaysUpdate(
        slotId: String,
        displays: [VelaHostDisplayInfo],
        activeDisplayId: String,
        virtualSupported: Bool
    ) -> [VelaViewerSlotCommand] {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else { return [] }
            entry.supportsDisplayTargetAndPause = true
            entry.displays = displays
            entry.activeDisplayId = activeDisplayId
            entry.virtualSupported = virtualSupported

            var cmds: [VelaViewerSlotCommand] = []
            if activeSlotIdStorage != slotId {
                entry.isStandby = true
                if entry.isConnected {
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .videoStreamPaused(true)))
                }
            } else if !entry.didApplyInitialDisplayTarget {
                entry.didApplyInitialDisplayTarget = true
                // Only override the Host's active display when the user explicitly saved a display
                // preference (`"primary"`, `"virtual"`, or `"physical:<id>"`). When `preferredDisplayTarget`
                // is `nil`, honor the Host's `activeDisplayId` (e.g. `"virtual"` on Windows VDD).
                if let desiredTarget = entry.savedHost.explicitDisplayTarget {
                    let targetAvailable = displays.contains { $0.id == desiredTarget }
                    if desiredTarget != activeDisplayId && targetAvailable {
                        entry.activeDisplayId = desiredTarget
                        cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .displayTarget(desiredTarget)))
                    }
                }
            }

            slotsStorage[slotId] = entry
            return cmds
        }
    }

    /// Builds an ephemeral dial copy of an existing saved host using unauthenticated Bonjour/mDNS
    /// candidate hints WITHOUT mutating persisted `VelaSavedHostsStore` entries prior to mTLS verification.
    public static func ephemeralDialHost(
        from existing: VelaSavedHost,
        discovered: VelaDiscoveredHost
    ) -> VelaSavedHost {
        var dial = existing
        if !discovered.lanIp.isEmpty {
            dial.lanIp = discovered.lanIp
        }
        if !discovered.tailscaleIp.isEmpty {
            dial.tailscaleIp = discovered.tailscaleIp
        }
        if discovered.port > 0 {
            dial.port = discovered.port
        }
        return dial
    }

    /// Matches a saved host against live Bonjour-discovered LAN hosts and ephemerally merges the
    /// live LAN `ip:port` candidate first while preserving saved Tailscale / P2P fallbacks.
    ///
    /// Security: when `saved.fingerprint` is pinned, ONLY an exact canonical 64-hex TLS fingerprint
    /// match is accepted (never name-only matching, preventing unauthenticated mDNS hijacking).
    /// Persisted `VelaSavedHostsStore` entries are never mutated.
    public static func ephemeralDialHost(
        for saved: VelaSavedHost,
        mergingDiscovered discoveredHosts: [VelaDiscoveredHost]
    ) -> VelaSavedHost {
        guard !discoveredHosts.isEmpty else { return saved }
        let savedFp = saved.fingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let match: VelaDiscoveredHost?
        if !savedFp.isEmpty {
            match = discoveredHosts.first { disc in
                !disc.fingerprint.isEmpty && disc.fingerprint.lowercased() == savedFp
            }
        } else {
            let savedName = saved.name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let savedOs = saved.hostOs.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard !savedName.isEmpty else { return saved }
            let nameMatches = discoveredHosts.filter { disc in
                let discName = disc.name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                guard discName == savedName else { return false }
                if savedOs != "unknown" && !savedOs.isEmpty && disc.hostOs != "unknown" && !disc.hostOs.isEmpty {
                    return disc.hostOs == savedOs
                }
                return true
            }
            match = nameMatches.count == 1 ? nameMatches.first : nil
        }
        guard let match else { return saved }
        return ephemeralDialHost(from: saved, discovered: match)
    }

    /// Rekeys a temporary slot ID when `VelaSavedHostsStore.upsert` resolves an existing persisted host ID.
    /// Returns `duplicateSlotIdToClose` if that persisted host ID was already open in another tab.
    public func reconcilePersistedHost(slotId: String, savedHost: VelaSavedHost) -> (finalSlotId: String, duplicateSlotIdToClose: String?) {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else {
                return (slotId, nil)
            }
            entry.savedHost = savedHost
            if entry.hostName.isEmpty {
                entry.hostName = savedHost.name
            }
            if savedHost.id == slotId {
                slotsStorage[slotId] = entry
                return (slotId, nil)
            }
            if slotsStorage[savedHost.id] != nil {
                slotsStorage[slotId] = entry
                return (slotId, savedHost.id)
            }

            slotsStorage.removeValue(forKey: slotId)
            let rekeyed = VelaViewerHostSlotState(copying: entry, newId: savedHost.id)
            slotsStorage[savedHost.id] = rekeyed
            epochToSlotIdStorage[rekeyed.connectionEpoch] = savedHost.id
            if let idx = slotOrderStorage.firstIndex(of: slotId) {
                slotOrderStorage[idx] = savedHost.id
            }
            activeHistoryStorage = activeHistoryStorage.map { $0 == slotId ? savedHost.id : $0 }
            if activeSlotIdStorage == slotId {
                activeSlotIdStorage = savedHost.id
            }
            return (savedHost.id, nil)
        }
    }

    /// Removes a slot by its connection epoch, ignoring stale callbacks from superseded connections.
    public func removeSlot(forEpoch epoch: UInt64) -> VelaViewerRemoveSlotResult? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch) else {
                return nil
            }
            return removeSlotLocked(slotId)
        }
    }

    /// Removes a slot and activates the next available slot if the removed slot was active.
    public func removeSlot(_ slotId: String) -> VelaViewerRemoveSlotResult {
        lock.withLock {
            removeSlotLocked(slotId)
        }
    }

    /// Clears all slots on shutdown.
    public func clearAll() -> [String] {
        lock.withLock {
            let ids = slotOrderStorage
            if !ids.isEmpty {
                nextEpochStorage &+= 1
            }
            slotsStorage.removeAll()
            slotOrderStorage.removeAll()
            activeHistoryStorage.removeAll()
            epochToSlotIdStorage.removeAll()
            activeSlotIdStorage = nil
            return ids
        }
    }

    /// Returns the currently active slot ID that will become outgoing if `openSlot(for: host)`
    /// switches away from it (or `nil` when opening the already-active slot or when at capacity).
    public func outgoingSlotIdForOpen(for host: VelaSavedHost) -> String? {
        lock.withLock {
            if let existingId = findExistingSlotIdLocked(for: host) {
                return (activeSlotIdStorage != existingId) ? activeSlotIdStorage : nil
            }
            guard slotOrderStorage.count < Self.maxConcurrentHosts else { return nil }
            return activeSlotIdStorage
        }
    }

    /// Returns the currently active slot ID that will become outgoing on `switchToSlot(targetSlotId)`.
    public func outgoingSlotIdForSwitch(to targetSlotId: String) -> String? {
        lock.withLock {
            guard slotsStorage[targetSlotId] != nil,
                  let currentId = activeSlotIdStorage,
                  currentId != targetSlotId else { return nil }
            return currentId
        }
    }

    /// Returns the currently active slot ID that will become outgoing on `cycleSlot(forward:)`.
    public func outgoingSlotIdForCycle() -> String? {
        lock.withLock {
            guard slotOrderStorage.count > 1 else { return nil }
            return activeSlotIdStorage
        }
    }

    /// Returns true when activating `slotId` should trigger an adaptive virtual-display resize sync.
    public func shouldApplyAdaptiveResize(for slotId: String) -> Bool {
        lock.withLock {
            guard let slot = slotsStorage[slotId],
                  slot.isConnected,
                  slot.displayMode.adaptsToWindowResize else { return false }
            if slot.supportsDisplayTargetAndPause && slot.activeDisplayId != "virtual" {
                return false
            }
            return true
        }
    }

    // MARK: - Private Locked Helpers

    private func recordActiveHistoryLocked(_ slotId: String) {
        activeHistoryStorage.removeAll { $0 == slotId }
        activeHistoryStorage.append(slotId)
    }

    private func retrySlotLocked(_ slotId: String, updatedHost: VelaSavedHost?) -> VelaViewerRetrySlotResult? {
        guard var entry = slotsStorage[slotId],
              !entry.isConnected && !entry.isConnecting else {
            return nil
        }

        var cmds: [VelaViewerSlotCommand] = []
        if let prevId = activeSlotIdStorage, prevId != slotId, var prev = slotsStorage[prevId] {
            recordActiveHistoryLocked(prevId)
            prev.isStandby = true
            slotsStorage[prevId] = prev
            if prev.isConnected {
                if prev.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .videoStreamPaused(true)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .audioEnabled(false)))
            }
        }

        if entry.connectionEpoch != 0, epochToSlotIdStorage[entry.connectionEpoch] == slotId {
            epochToSlotIdStorage.removeValue(forKey: entry.connectionEpoch)
        }

        nextEpochStorage &+= 1
        let newEpoch = nextEpochStorage
        if let updatedHost {
            entry.savedHost = updatedHost
            if !updatedHost.name.isEmpty {
                entry.hostName = updatedHost.name
            }
            entry.displayMode = updatedHost.displayMode
            entry.preferredRefreshHz = updatedHost.preferredRefreshHz
            entry.audioEnabled = updatedHost.audioEnabled
        }
        entry.connectionEpoch = newEpoch
        entry.isConnecting = true
        entry.isTransportConnected = false
        entry.isConnected = false
        entry.isStandby = false
        entry.failureMessage = nil
        entry.statusText = "正在重新建立 mTLS 1.3 QUIC 连接…"
        entry.didApplyInitialDisplayTarget = false
        entry.didAutoCorrectDpiForSession = false
        entry.liveFps = 0
        entry.liveRttMs = nil

        slotsStorage[slotId] = entry
        epochToSlotIdStorage[newEpoch] = slotId
        activeSlotIdStorage = slotId

        return VelaViewerRetrySlotResult(
            slotId: slotId,
            connectionEpoch: newEpoch,
            slot: entry,
            commands: cmds
        )
    }

    private func resolveSlotIdLocked(forEpoch epoch: UInt64) -> String? {
        guard epoch != 0,
              let slotId = epochToSlotIdStorage[epoch],
              let entry = slotsStorage[slotId],
              entry.connectionEpoch == epoch else {
            return nil
        }
        return slotId
    }

    private func removeSlotLocked(_ slotId: String, preferPreviousActive: Bool = false) -> VelaViewerRemoveSlotResult {
        let removed = slotsStorage.removeValue(forKey: slotId)
        if let removed {
            if removed.connectionEpoch != 0, epochToSlotIdStorage[removed.connectionEpoch] == slotId {
                epochToSlotIdStorage.removeValue(forKey: removed.connectionEpoch)
            }
            nextEpochStorage &+= 1
        }
        slotOrderStorage.removeAll { $0 == slotId }
        activeHistoryStorage.removeAll { $0 == slotId }

        let wasActive = (activeSlotIdStorage == slotId)
        let wasConnected = removed?.isConnected ?? false
        let hostName = removed?.hostName ?? ""

        guard wasActive else {
            return VelaViewerRemoveSlotResult(
                removedSlotId: slotId,
                hostName: hostName,
                wasActive: false,
                wasConnected: wasConnected,
                nextActiveSlotId: activeSlotIdStorage,
                commands: []
            )
        }

        let fallbackNextId: String? = preferPreviousActive
            ? (activeHistoryStorage.last(where: { slotsStorage[$0] != nil }) ?? slotOrderStorage.first)
            : slotOrderStorage.first
        guard let nextId = fallbackNextId, var next = slotsStorage[nextId] else {
            activeSlotIdStorage = nil
            return VelaViewerRemoveSlotResult(
                removedSlotId: slotId,
                hostName: hostName,
                wasActive: true,
                wasConnected: wasConnected,
                nextActiveSlotId: nil,
                commands: []
            )
        }

        activeHistoryStorage.removeAll { $0 == nextId }
        activeSlotIdStorage = nextId
        next.isStandby = false
        slotsStorage[nextId] = next

        var cmds: [VelaViewerSlotCommand] = []
        if next.isConnected {
            if next.supportsDisplayTargetAndPause {
                cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .videoStreamPaused(false)))
            }
            cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .requestKeyframe))
            cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .audioEnabled(next.audioEnabled)))
        }
        return VelaViewerRemoveSlotResult(
            removedSlotId: slotId,
            hostName: hostName,
            wasActive: true,
            wasConnected: wasConnected,
            nextActiveSlotId: nextId,
            commands: cmds
        )
    }

    private func findExistingSlotIdLocked(for host: VelaSavedHost) -> String? {
        if slotsStorage[host.id] != nil {
            return host.id
        }
        let fp = host.fingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let p2p = host.p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        for id in slotOrderStorage {
            guard let existing = slotsStorage[id] else { continue }
            if !fp.isEmpty && existing.savedHost.fingerprint == fp {
                return id
            }
            if !p2p.isEmpty && existing.savedHost.p2pEndpointId == p2p {
                return id
            }
        }
        return nil
    }

    private func switchToSlotLocked(_ targetSlotId: String) -> VelaViewerSwitchResult {
        guard let incomingInitial = slotsStorage[targetSlotId] else {
            return VelaViewerSwitchResult(switched: false, commands: [])
        }
        if activeSlotIdStorage == targetSlotId {
            return VelaViewerSwitchResult(switched: false, commands: [])
        }

        var cmds: [VelaViewerSlotCommand] = []
        if let prevId = activeSlotIdStorage, var prev = slotsStorage[prevId] {
            recordActiveHistoryLocked(prevId)
            prev.isStandby = true
            slotsStorage[prevId] = prev
            if prev.isConnected {
                if prev.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .videoStreamPaused(true)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .audioEnabled(false)))
            }
        }

        var incoming = incomingInitial
        incoming.isStandby = false
        slotsStorage[targetSlotId] = incoming
        activeSlotIdStorage = targetSlotId

        if incoming.isConnected {
            if incoming.supportsDisplayTargetAndPause {
                cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .videoStreamPaused(false)))
            }
            cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .requestKeyframe))
            cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .audioEnabled(incoming.audioEnabled)))
        }

        return VelaViewerSwitchResult(switched: true, commands: cmds)
    }
}

private extension VelaViewerHostSlotState {
    init(copying source: VelaViewerHostSlotState, newId: String) {
        self.id = newId
        self.connectionEpoch = source.connectionEpoch
        self.savedHost = source.savedHost
        self.hostName = source.hostName
        self.hostOs = source.hostOs
        self.isConnecting = source.isConnecting
        self.isTransportConnected = source.isTransportConnected
        self.isConnected = source.isConnected
        self.isStandby = source.isStandby
        self.failureMessage = source.failureMessage
        self.statusText = source.statusText
        self.remoteAddress = source.remoteAddress
        self.verifiedFingerprint = source.verifiedFingerprint
        self.supportsDisplayTargetAndPause = source.supportsDisplayTargetAndPause
        self.displays = source.displays
        self.activeDisplayId = source.activeDisplayId
        self.virtualSupported = source.virtualSupported
        self.didApplyInitialDisplayTarget = source.didApplyInitialDisplayTarget
        self.hostAudioSupported = source.hostAudioSupported
        self.audioEnabled = source.audioEnabled
        self.displayMode = source.displayMode
        self.preferredRefreshHz = source.preferredRefreshHz
        self.remoteResolutionText = source.remoteResolutionText
        self.remoteVideoSize = source.remoteVideoSize
        self.liveFps = source.liveFps
        self.liveRttMs = source.liveRttMs
        self.remoteBitrateKbps = source.remoteBitrateKbps
        self.remoteResolvedScale = source.remoteResolvedScale
        self.didAutoCorrectDpiForSession = source.didAutoCorrectDpiForSession
        self.isLikelyWanRoute = source.isLikelyWanRoute
        self.wanRouteCandidate = source.wanRouteCandidate
        self.wanRouteCandidateStreak = source.wanRouteCandidateStreak
        self.lastAppliedRefreshHz = source.lastAppliedRefreshHz
        self.autoRefreshCandidateHz = source.autoRefreshCandidateHz
        self.autoRefreshCandidateStreak = source.autoRefreshCandidateStreak
        self.lastAutoRefreshSwitchAt = source.lastAutoRefreshSwitchAt
        self.lastRequestedTarget = source.lastRequestedTarget
        self.focusNoticeText = source.focusNoticeText
        self.pendingFocusNoticePoint = source.pendingFocusNoticePoint
        self.remoteScreenLocked = source.remoteScreenLocked
        self.remoteDesktopState = source.remoteDesktopState
        self.remoteCanCaptureSecureDesktop = source.remoteCanCaptureSecureDesktop
        self.remoteCanSendSas = source.remoteCanSendSas
        self.remoteInputFrozen = source.remoteInputFrozen
        self.remoteDesktopName = source.remoteDesktopName
        self.remoteSuggestedUsername = source.remoteSuggestedUsername
    }
}

// MARK: - Outgoing-Slot Held Input Tracker & Lifecycle Coordinator (Shared by VelaHostApp & VelaHostCoreTests)

/// Synthetic release event flushed to an outgoing remote host before switching slots, disconnecting,
/// or losing local window/app focus.
public struct VelaViewerReleasedInput: Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case mouseUp(xNorm: Double, yNorm: Double, button: VelaMouseButton)
        case keyUp(keycode: UInt16, modifiers: UInt32)
    }

    public let kind: Kind

    public init(_ kind: Kind) {
        self.kind = kind
    }
}

/// Tracks locally held regular keys, modifier keys, Command-chord keys, and mouse buttons for the
/// currently active remote desktop slot so host switches, disconnects, and focus loss always flush
/// releases exclusively to the outgoing host and suppress orphan key-ups/mouse-ups on the incoming host.
public final class VelaViewerHeldInputTracker: @unchecked Sendable {
    private let lock = NSLock()
    private var heldRegularKeyCodes: Set<UInt16> = []
    private var commandHeldKeyCodes: Set<UInt16> = []
    private var heldModifierKeyCodes: Set<UInt16> = []
    private var heldMouseButtons: Set<VelaMouseButton> = []
    private var lastPointerNorm: (x: Double, y: Double) = (0.5, 0.5)

    public init() {}

    public var hasHeldInputs: Bool {
        lock.withLock {
            !heldMouseButtons.isEmpty || !heldRegularKeyCodes.isEmpty || !heldModifierKeyCodes.isEmpty
        }
    }

    public func updatePointerNorm(x: Double, y: Double) {
        lock.withLock {
            lastPointerNorm = (x, y)
        }
    }

    public func recordMouseDown(button: VelaMouseButton, xNorm: Double, yNorm: Double) {
        lock.withLock {
            lastPointerNorm = (xNorm, yNorm)
            heldMouseButtons.insert(button)
        }
    }

    /// Removes `button` from the held set and returns `true` only if that button was pressed
    /// on the current active slot (preventing orphan mouse-ups from leaking after a slot switch).
    public func recordMouseUp(button: VelaMouseButton, xNorm: Double, yNorm: Double) -> Bool {
        lock.withLock {
            lastPointerNorm = (xNorm, yNorm)
            return heldMouseButtons.remove(button) != nil
        }
    }

    public func recordKeyDown(keycode: UInt16, commandHeld: Bool) {
        lock.withLock {
            heldRegularKeyCodes.insert(keycode)
            if commandHeld {
                commandHeldKeyCodes.insert(keycode)
            }
        }
    }

    /// Removes `keycode` from the held set and returns `true` only if that key was pressed
    /// on the current active slot (preventing orphan key-ups from leaking after a slot switch).
    public func recordKeyUp(keycode: UInt16) -> Bool {
        lock.withLock {
            commandHeldKeyCodes.remove(keycode)
            return heldRegularKeyCodes.remove(keycode) != nil
        }
    }

    /// Records a modifier `flagsChanged` edge. When releasing Command (54/55), also returns any
    /// AppKit-suppressed Command-chord keycodes that must be released before the Command key-up.
    /// Returns `shouldEmitModifier == false` for orphan modifier-ups already flushed on slot switch.
    public func recordModifierChanged(
        keycode: UInt16,
        isDown: Bool
    ) -> (shouldEmitModifier: Bool, flushedCommandKeys: [UInt16]) {
        lock.withLock {
            if isDown {
                heldModifierKeyCodes.insert(keycode)
                return (true, [])
            }
            var flushed: [UInt16] = []
            if (keycode == 55 || keycode == 54) && !commandHeldKeyCodes.isEmpty {
                flushed = commandHeldKeyCodes.sorted()
                for code in flushed {
                    heldRegularKeyCodes.remove(code)
                }
                commandHeldKeyCodes.removeAll()
            }
            let wasHeld = heldModifierKeyCodes.remove(keycode) != nil
            return (wasHeld, flushed)
        }
    }

    /// Snapshots and clears all currently held mouse buttons, regular keys, and modifier keys
    /// in safe release order: mouse buttons -> regular keys -> modifier keys.
    public func releaseAll() -> [VelaViewerReleasedInput] {
        lock.withLock {
            var releases: [VelaViewerReleasedInput] = []
            releases.reserveCapacity(heldMouseButtons.count + heldRegularKeyCodes.count + heldModifierKeyCodes.count)

            let pt = lastPointerNorm
            for btn in [VelaMouseButton.left, .right, .middle] where heldMouseButtons.contains(btn) {
                releases.append(VelaViewerReleasedInput(.mouseUp(xNorm: pt.x, yNorm: pt.y, button: btn)))
            }
            for code in heldRegularKeyCodes.sorted() {
                releases.append(VelaViewerReleasedInput(.keyUp(keycode: code, modifiers: 0)))
            }
            for code in heldModifierKeyCodes.sorted() {
                releases.append(VelaViewerReleasedInput(.keyUp(keycode: code, modifiers: 0)))
            }

            heldMouseButtons.removeAll()
            heldRegularKeyCodes.removeAll()
            commandHeldKeyCodes.removeAll()
            heldModifierKeyCodes.removeAll()
            return releases
        }
    }

    public func clearWithoutEmitting() {
        lock.withLock {
            heldMouseButtons.removeAll()
            heldRegularKeyCodes.removeAll()
            commandHeldKeyCodes.removeAll()
            heldModifierKeyCodes.removeAll()
        }
    }
}

/// Wire payload emitted by `VelaViewerScrollNormalizer` for `FastInputOp.scroll`.
public struct VelaViewerScrollPacket: Equatable, Sendable {
    public let xNorm: Float
    public let yNorm: Float
    public let dx: Float
    public let dy: Float
    /// FastInput scroll phase flag (`0=Changed`, `1=Momentum`, `2=Ended`, `3=Began`).
    public let phaseFlag: UInt8

    public init(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phaseFlag: UInt8) {
        self.xNorm = xNorm
        self.yNorm = yNorm
        self.dx = dx
        self.dy = dy
        self.phaseFlag = phaseFlag
    }
}

/// Normalized viewer-side scroll event outcome.
public struct VelaViewerScrollNormalizationResult: Equatable, Sendable {
    public let packets: [VelaViewerScrollPacket]
    /// When `true`, caller should (re)arm a short idle timer to close the synthetic continuous
    /// scroll gesture emitted for phaseless high-precision mice / smooth-scroll utilities.
    public let shouldScheduleSyntheticEndTimer: Bool
    /// When `true`, caller should cancel any pending synthetic idle-end timer.
    public let shouldCancelSyntheticEndTimer: Bool

    public init(
        packets: [VelaViewerScrollPacket],
        shouldScheduleSyntheticEndTimer: Bool,
        shouldCancelSyntheticEndTimer: Bool
    ) {
        self.packets = packets
        self.shouldScheduleSyntheticEndTimer = shouldScheduleSyntheticEndTimer
        self.shouldCancelSyntheticEndTimer = shouldCancelSyntheticEndTimer
    }
}

/// Normalizes macOS AppKit `NSEvent.scrollWheel` inputs into `FastInputOp.scroll` packets while
/// distinguishing three real device classes without any protocol change:
/// 1. Phased trackpad / Magic Mouse gestures (`phase != []` or `momentumPhase != []`): forwarded
///    verbatim with native `.began -> .changed -> .ended -> .momentum -> .ended` lifecycle.
/// 2. Phaseless precise/smooth-scroll streams (`hasPreciseScrollingDeltas == true`, `phase == []`,
///    `momentumPhase == []`, e.g. Mos / LinearMouse / Mac Mouse Fix / high-resolution wheels):
///    wrapped in a synthetic `.began` + idle `.ended` continuous gesture so the host preserves 1:1
///    pixel deltas instead of misclassifying each 60-120Hz micro-step as a discrete line notch.
/// 3. Discrete mechanical mouse wheels (`hasPreciseScrollingDeltas == false`, `phase == []`,
///    `momentumPhase == []`): closes any active synthetic continuous session first, then forwards
///    isolated `.changed` packets scaled by `10.0` (where `10.0` wire units = `1.0` macOS line).
public final class VelaViewerScrollNormalizer: @unchecked Sendable {
    public enum PhaseKind: Equatable, Sendable {
        case none
        case began
        case changed
        case ended
    }

    public static let syntheticIdleEndDelaySec: TimeInterval = 0.12

    private let lock = NSLock()
    private var syntheticPreciseActive: Bool = false
    private var lastScrollNorm: (x: Float, y: Float) = (0.5, 0.5)

    public init() {}

    public var isSyntheticPreciseGestureActive: Bool {
        lock.withLock { syntheticPreciseActive }
    }

    public func normalize(
        xNorm: Float,
        yNorm: Float,
        scrollingDeltaX: Double,
        scrollingDeltaY: Double,
        hasPreciseScrollingDeltas: Bool,
        phase: PhaseKind,
        momentumPhase: PhaseKind
    ) -> VelaViewerScrollNormalizationResult {
        lock.withLock {
            let scale = hasPreciseScrollingDeltas ? 1.0 : 10.0
            let dx = Float(scrollingDeltaX * scale)
            let dy = Float(scrollingDeltaY * scale)
            lastScrollNorm = (xNorm, yNorm)

            // 1. Explicit momentum phase (trackpad / Magic Mouse inertia).
            if momentumPhase != .none {
                let wasSynthetic = syntheticPreciseActive
                syntheticPreciseActive = false
                let flag: UInt8 = (momentumPhase == .ended) ? 2 : 1
                return VelaViewerScrollNormalizationResult(
                    packets: [VelaViewerScrollPacket(xNorm: xNorm, yNorm: yNorm, dx: dx, dy: dy, phaseFlag: flag)],
                    shouldScheduleSyntheticEndTimer: false,
                    shouldCancelSyntheticEndTimer: wasSynthetic
                )
            }

            // 2. Explicit touch/trackpad gesture phase.
            if phase != .none {
                let wasSynthetic = syntheticPreciseActive
                syntheticPreciseActive = false
                let flag: UInt8
                switch phase {
                case .began: flag = 3
                case .ended: flag = 2
                case .changed, .none: flag = 0
                }
                return VelaViewerScrollNormalizationResult(
                    packets: [VelaViewerScrollPacket(xNorm: xNorm, yNorm: yNorm, dx: dx, dy: dy, phaseFlag: flag)],
                    shouldScheduleSyntheticEndTimer: false,
                    shouldCancelSyntheticEndTimer: wasSynthetic
                )
            }

            // 3. Phaseless precise/smooth-scroll stream (Mos / LinearMouse / Mac Mouse Fix / high-res mouse).
            if hasPreciseScrollingDeltas {
                guard abs(scrollingDeltaX) > 1e-6 || abs(scrollingDeltaY) > 1e-6 else {
                    return VelaViewerScrollNormalizationResult(
                        packets: [],
                        shouldScheduleSyntheticEndTimer: false,
                        shouldCancelSyntheticEndTimer: false
                    )
                }
                let flag: UInt8 = syntheticPreciseActive ? 0 : 3
                syntheticPreciseActive = true
                return VelaViewerScrollNormalizationResult(
                    packets: [VelaViewerScrollPacket(xNorm: xNorm, yNorm: yNorm, dx: dx, dy: dy, phaseFlag: flag)],
                    shouldScheduleSyntheticEndTimer: true,
                    shouldCancelSyntheticEndTimer: false
                )
            }

            // 4. Phaseless discrete physical mouse wheel: close any lingering synthetic continuous
            //    session first so the host treats this packet strictly as discrete (`isContinuous = 0`).
            var out: [VelaViewerScrollPacket] = []
            let wasSynthetic = syntheticPreciseActive
            if syntheticPreciseActive {
                syntheticPreciseActive = false
                out.append(VelaViewerScrollPacket(xNorm: xNorm, yNorm: yNorm, dx: 0, dy: 0, phaseFlag: 2))
            }
            if abs(scrollingDeltaX) > 1e-6 || abs(scrollingDeltaY) > 1e-6 {
                out.append(VelaViewerScrollPacket(xNorm: xNorm, yNorm: yNorm, dx: dx, dy: dy, phaseFlag: 0))
            }
            return VelaViewerScrollNormalizationResult(
                packets: out,
                shouldScheduleSyntheticEndTimer: false,
                shouldCancelSyntheticEndTimer: wasSynthetic
            )
        }
    }

    /// Closes an active synthetic phaseless-precise gesture (on idle timeout or focus loss) and
    /// returns the `.ended` packet to emit while still connected.
    public func finishSyntheticGestureIfActive() -> VelaViewerScrollPacket? {
        lock.withLock {
            guard syntheticPreciseActive else { return nil }
            syntheticPreciseActive = false
            return VelaViewerScrollPacket(
                xNorm: lastScrollNorm.x,
                yNorm: lastScrollNorm.y,
                dx: 0,
                dy: 0,
                phaseFlag: 2
            )
        }
    }

    /// Resets state without emitting (used on disconnect / slot teardown).
    public func resetWithoutEmitting() {
        lock.withLock {
            syntheticPreciseActive = false
        }
    }
}

/// Coordinates held-input release strictly BEFORE `VelaViewerSessionPool` active-slot mutations,
/// disconnects, and focus loss, and computes whether an incoming switched slot needs adaptive resize.
public final class VelaViewerInputLifecycleCoordinator: @unchecked Sendable {
    public let pool: VelaViewerSessionPool
    public let heldInputs: VelaViewerHeldInputTracker

    public init(pool: VelaViewerSessionPool, heldInputs: VelaViewerHeldInputTracker) {
        self.pool = pool
        self.heldInputs = heldInputs
    }

    public func flushHeldInputs(
        forSlotId slotId: String?,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        guard let slotId,
              let slot = pool.slot(for: slotId),
              slot.isConnected else {
            heldInputs.clearWithoutEmitting()
            return
        }
        let releases = heldInputs.releaseAll()
        for release in releases {
            emitRelease(slotId, release)
        }
    }

    public func flushActiveSlotForFocusLoss(
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        flushHeldInputs(forSlotId: pool.activeSlotId, emitRelease: emitRelease)
    }

    public func openSlot(
        for host: VelaSavedHost,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> VelaViewerOpenSlotResult {
        if let outgoingId = pool.outgoingSlotIdForOpen(for: host) {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        return pool.openSlot(for: host)
    }

    public func switchToSlot(
        _ targetSlotId: String,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> (result: VelaViewerSwitchResult, shouldAdaptiveResize: Bool) {
        if let outgoingId = pool.outgoingSlotIdForSwitch(to: targetSlotId) {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        let res = pool.switchToSlot(targetSlotId)
        let shouldResize = res.switched && pool.shouldApplyAdaptiveResize(for: targetSlotId)
        return (res, shouldResize)
    }

    public func cycleSlot(
        forward: Bool,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> (result: VelaViewerSwitchResult, incomingSlotId: String?, shouldAdaptiveResize: Bool) {
        if let outgoingId = pool.outgoingSlotIdForCycle() {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        let res = pool.cycleSlot(forward: forward)
        let incomingId = res.switched ? pool.activeSlotId : nil
        let shouldResize = incomingId.map { pool.shouldApplyAdaptiveResize(for: $0) } ?? false
        return (res, incomingId, shouldResize)
    }

    public func prepareDisconnectSlot(
        _ slotId: String,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        if pool.isSlotActive(slotId) {
            flushHeldInputs(forSlotId: slotId, emitRelease: emitRelease)
        }
    }

    public func prepareDisconnectAll(
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        flushHeldInputs(forSlotId: pool.activeSlotId, emitRelease: emitRelease)
    }
}

// MARK: - Generation-Fenced Hardware Video Pipeline (Shared by VelaHostApp & VelaHostCoreTests)

public struct VelaViewerVideoStats: Sendable, Equatable {
    public let width: UInt16
    public let height: UInt16
    public let codec: VelaVideoCodec
    public let fps: Int
    public let isTenBit: Bool
    public let isChroma444: Bool

    public init(
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        fps: Int,
        isTenBit: Bool,
        isChroma444: Bool
    ) {
        self.width = width
        self.height = height
        self.codec = codec
        self.fps = fps
        self.isTenBit = isTenBit
        self.isChroma444 = isChroma444
    }
}

/// Single-source-of-truth adaptive playout jitter pacer for macOS Viewer, delegating directly
/// via zero-allocation POD C-ABI (`vela_playout_pacer_*`) to `vela_transport::playout_pacer::AdaptivePlayoutPacer`.
///
/// Zero duplicated state-machine math in Swift — guaranteed 1:1 parity with Rust and Android NDK:
/// - Zero-tax LAN/USB (`peakJitter < 4ms` -> `nil`, immediate 0.0ms present).
/// - Active interactive low-jitter bypass (`peakJitter < 20ms` within `5s` of user input -> `nil`).
/// - True min-transit anchor pull-down + bounded `<= 1.5ms` late-frame anchor nudge (no ratchet peg).
/// - Wall-clock 250ms exponential half-life decay (FPS-independent across 30/60/120fps).
/// - 5-sample median + EWMA dynamic `delta_pts` stream cadence estimation (`[15, 120]` fps).
public struct VelaAdaptivePlayoutPacer: @unchecked Sendable {
    public static let jitterActivationNs: Int64 = 4_000_000
    public static let maxPlayoutDelayNs: Int64 = 65_000_000
    public static let maxScheduleAheadNs: Int64 = 80_000_000
    public static let ullMaxPlayoutDelayNs: Int64 = 20_000_000
    public static let ullMaxScheduleAheadNs: Int64 = 24_000_000
    public static let idleResetGapNs: Int64 = 250_000_000
    public static let interactiveInputWindowNs: Int64 = 5_000_000_000
    public static let interactiveMaxJitterNs: Double = 20_000_000.0
    public static let maxLateAnchorNudgeNs: Int64 = 1_500_000
    public static let halfLifeNs: Double = 250_000_000.0

    private var state = VelaPlayoutPacerState()

    public init(initialFps: Int = 60) {
        let clamped = UInt32(max(0, initialFps))
        vela_playout_pacer_init(&state, clamped)
    }

    public mutating func reset() {
        vela_playout_pacer_reset(&state)
    }

    public var peakJitterMs: Double {
        withUnsafePointer(to: state) { vela_playout_pacer_peak_jitter_ms($0) }
    }

    internal var debugAnchorArrivalNsForTesting: Int64 {
        state.anchor_arrival_ns
    }

    public var estimatedCadenceFps: Int {
        Int(withUnsafePointer(to: state) { vela_playout_pacer_estimated_fps($0) })
    }

    public func shouldDropStaleDecodedFrame(backlogFrames: Int, frameAgeMs: Int) -> Bool {
        guard backlogFrames >= 0, frameAgeMs >= 0 else { return false }
        return withUnsafePointer(to: state) {
            vela_playout_pacer_should_drop_stale($0, backlogFrames, UInt32(frameAgeMs))
        }
    }

    public mutating func computeRenderTimestampNs(
        nowNs: Int64,
        framePtsUs: UInt64,
        fallbackFps: Int = 60,
        ultraLowLatency: Bool = false,
        lastUserInputNs: Int64 = 0
    ) -> Int64? {
        var outTs: Int64 = 0
        let paced = vela_playout_pacer_compute_render_ts(
            &state,
            nowNs,
            framePtsUs,
            UInt32(max(0, fallbackFps)),
            ultraLowLatency,
            lastUserInputNs,
            &outTs
        )
        return paced ? outTs : nil
    }
}

/// Pure, unit-testable safety controller for opt-in macOS Raw FPS Mouse Mode
/// (`CGAssociateMouseAndMouseCursorPosition(false)`). Guarantees cursor dissociation is ALWAYS
/// released on `resignFirstResponder`, window resign key, fullscreen exit, disconnect, toggle off,
/// or `deinit`.
public final class VelaRawMouseCaptureController: @unchecked Sendable {
    public private(set) var isOptInEnabled: Bool = false
    public private(set) var isCaptured: Bool = false

    private var isConnected: Bool = false
    private var isFirstResponder: Bool = false
    private var isWindowKey: Bool = false
    private var isFullScreen: Bool = false
    private let setMouseAssociated: (Bool) -> Void
    private let setCursorHidden: (Bool) -> Void

    public init(
        setMouseAssociated: @escaping (Bool) -> Void,
        setCursorHidden: @escaping (Bool) -> Void
    ) {
        self.setMouseAssociated = setMouseAssociated
        self.setCursorHidden = setCursorHidden
    }

    deinit {
        releaseIfCaptured()
    }

    public func setOptInEnabled(_ enabled: Bool) {
        isOptInEnabled = enabled
        reconcile()
    }

    public func setConnected(_ connected: Bool) {
        isConnected = connected
        if !connected {
            releaseIfCaptured()
        } else {
            reconcile()
        }
    }

    public func setFirstResponder(_ firstResponder: Bool) {
        isFirstResponder = firstResponder
        if !firstResponder {
            releaseIfCaptured()
        } else {
            reconcile()
        }
    }

    public func setWindowKey(_ key: Bool) {
        isWindowKey = key
        if !key {
            releaseIfCaptured()
        } else {
            reconcile()
        }
    }

    public func setFullScreen(_ fullScreen: Bool) {
        let exited = isFullScreen && !fullScreen
        isFullScreen = fullScreen
        if exited {
            // Strictly release raw mouse capture whenever exiting fullscreen so the user never gets trapped.
            isOptInEnabled = false
            releaseIfCaptured()
        } else {
            reconcile()
        }
    }

    public func forceRelease() {
        isOptInEnabled = false
        releaseIfCaptured()
    }

    private func reconcile() {
        let shouldCapture = isOptInEnabled && isConnected && isFirstResponder && isWindowKey
        if shouldCapture && !isCaptured {
            isCaptured = true
            setMouseAssociated(false)
            setCursorHidden(true)
        } else if !shouldCapture && isCaptured {
            releaseIfCaptured()
        }
    }

    private func releaseIfCaptured() {
        guard isCaptured else { return }
        isCaptured = false
        setMouseAssociated(true)
        setCursorHidden(false)
    }
}

/// Schedule decision emitted by `PacedDecodedFrameQueue` whenever a new or superseded
/// MainActor drain timer must be armed (cancelling any stale later-deadline timer when
/// `cancelPrevious == true`).
internal struct PacedDrainSchedule: Equatable, Sendable {
    let delayNs: Int64
    let token: UInt64
    let cancelPrevious: Bool
}

/// Bounded 3-slot display-paced decoded SDR frame queue replacing destructive 1-slot overwrite:
/// - Clean LAN/USB (`renderTargetNs == nil`): presents immediately with 0.0ms added latency,
///   actively cancelling any stale delayed `asyncAfter` timer left over from a prior paced burst.
/// - Jittery 5G bursts (`renderTargetNs != nil`): buffers up to 3 decoded `CVPixelBuffer`s and
///   paces them smoothly across display refresh deadlines instead of overwriting 3/4 burst frames.
/// - Tracks `clearStill` per entry (preserving it across evictions) so live SDR presentation and
///   idle still-overlay dismissal commit atomically inside ONE MainActor `CATransaction`.
internal final class PacedDecodedFrameQueue: @unchecked Sendable {
    static let maxCapacity: Int = 3

    struct Entry {
        let buffer: CVPixelBuffer
        let renderTargetNs: Int64?
        let enqueuedAtNs: Int64
        let generation: UInt64
        var clearStill: Bool
    }

    private let lock = NSLock()
    private var entries: [Entry] = []
    private var drainScheduled: Bool = false
    /// `nil` while `drainScheduled == true` means an immediate (`0ms`) drain is already armed;
    /// non-nil holds the scheduled future uptime deadline (ns).
    private var scheduledDeadlineNs: Int64? = nil
    private var scheduleToken: UInt64 = 0

    init() {
        entries.reserveCapacity(Self.maxCapacity + 1)
    }

    /// Enqueues a decoded frame and returns a `PacedDrainSchedule` whenever a new MainActor wakeup
    /// must be scheduled (including when an immediate or strictly earlier-deadline frame must
    /// cancel and supersede a stale delayed `asyncAfter` timer).
    func enqueue(
        _ buffer: CVPixelBuffer,
        renderTargetNs: Int64?,
        nowNs: Int64,
        generation: UInt64,
        clearStill: Bool,
        pacer: VelaAdaptivePlayoutPacer
    ) -> PacedDrainSchedule? {
        lock.withLock {
            // Drop any stale pre-generation frames immediately.
            entries.removeAll { $0.generation != generation }

            if renderTargetNs == nil {
                // Clean LAN zero-tax path: keep newest immediate frame and present with 0ms delay,
                // carrying forward any pending `clearStill` flag so the still overlay never sticks.
                let effectiveClearStill = clearStill || entries.contains(where: { $0.clearStill })
                entries.removeAll(keepingCapacity: true)
                entries.append(Entry(
                    buffer: buffer,
                    renderTargetNs: nil,
                    enqueuedAtNs: nowNs,
                    generation: generation,
                    clearStill: effectiveClearStill
                ))
            } else {
                // Paced 5G burst path: preserve up to 3 decoded frames, evicting oldest only when full
                // or when `shouldDropStaleDecodedFrame` confirms backlog catch-up is required.
                var carriedClearStill = false
                while entries.count >= Self.maxCapacity {
                    if entries.removeFirst().clearStill {
                        carriedClearStill = true
                    }
                }
                entries.append(Entry(
                    buffer: buffer,
                    renderTargetNs: renderTargetNs,
                    enqueuedAtNs: nowNs,
                    generation: generation,
                    clearStill: clearStill
                ))
                while entries.count > 2, let oldest = entries.first {
                    let ageMs = Int(max(0, nowNs &- oldest.enqueuedAtNs) / 1_000_000)
                    if pacer.shouldDropStaleDecodedFrame(backlogFrames: entries.count, frameAgeMs: ageMs) {
                        if entries.removeFirst().clearStill {
                            carriedClearStill = true
                        }
                    } else {
                        break
                    }
                }
                if carriedClearStill, !entries.isEmpty {
                    entries[0].clearStill = true
                }
            }

            guard let head = entries.first else {
                drainScheduled = false
                scheduledDeadlineNs = nil
                return nil
            }
            let desiredDeadlineNs: Int64? = if let targetNs = head.renderTargetNs, targetNs > nowNs {
                targetNs
            } else {
                nil
            }
            let desiredDelayNs: Int64 = desiredDeadlineNs.map { $0 &- nowNs } ?? 0

            if !drainScheduled {
                drainScheduled = true
                scheduledDeadlineNs = desiredDeadlineNs
                scheduleToken &+= 1
                return PacedDrainSchedule(
                    delayNs: desiredDelayNs,
                    token: scheduleToken,
                    cancelPrevious: false
                )
            }

            // If a delayed timer is currently pending and the new head frame is immediate (`nil`)
            // or has a strictly earlier deadline, cancel the stale timer and reschedule now!
            if let currentDeadline = scheduledDeadlineNs,
               (desiredDeadlineNs == nil || desiredDeadlineNs! < currentDeadline) {
                scheduledDeadlineNs = desiredDeadlineNs
                scheduleToken &+= 1
                return PacedDrainSchedule(
                    delayNs: desiredDelayNs,
                    token: scheduleToken,
                    cancelPrevious: true
                )
            }

            return nil
        }
    }

    /// Pops the next due frame for presentation if `token` matches the active schedule token,
    /// returning the subsequent `PacedDrainSchedule` if more paced frames remain queued.
    func popDueAndNextDelay(
        expectedGeneration: UInt64,
        nowNs: Int64,
        token: UInt64
    ) -> (buffer: CVPixelBuffer?, clearStill: Bool, nextSchedule: PacedDrainSchedule?) {
        lock.withLock {
            guard token == scheduleToken else {
                return (nil, false, nil)
            }
            entries.removeAll { $0.generation != expectedGeneration }
            guard !entries.isEmpty else {
                drainScheduled = false
                scheduledDeadlineNs = nil
                return (nil, false, nil)
            }
            let first = entries.first!
            if let targetNs = first.renderTargetNs, targetNs > nowNs + 1_000_000 {
                // Reschedule for exact target deadline if woken early.
                scheduledDeadlineNs = targetNs
                scheduleToken &+= 1
                return (
                    nil,
                    false,
                    PacedDrainSchedule(
                        delayNs: targetNs &- nowNs,
                        token: scheduleToken,
                        cancelPrevious: false
                    )
                )
            }
            let popped = entries.removeFirst()
            if let next = entries.first {
                let nextDeadline: Int64? = if let nextTarget = next.renderTargetNs, nextTarget > nowNs {
                    nextTarget
                } else {
                    nil
                }
                let nextDelay: Int64 = nextDeadline.map { $0 &- nowNs } ?? 0
                scheduledDeadlineNs = nextDeadline
                scheduleToken &+= 1
                return (
                    popped.buffer,
                    popped.clearStill,
                    PacedDrainSchedule(
                        delayNs: nextDelay,
                        token: scheduleToken,
                        cancelPrevious: false
                    )
                )
            } else {
                drainScheduled = false
                scheduledDeadlineNs = nil
                return (popped.buffer, popped.clearStill, nil)
            }
        }
    }

    @discardableResult
    func clear() -> UInt64 {
        lock.withLock {
            entries.removeAll(keepingCapacity: true)
            drainScheduled = false
            scheduledDeadlineNs = nil
            scheduleToken &+= 1
            return scheduleToken
        }
    }
}

/// Bounded reusable scratch buffer pool for zero-churn async handoff of borrowed Annex-B slices
/// from the Rust `media_handle` Tokio task onto `VelaViewerVideoPipeline.videoQueue`.
private final class ReusableAnnexBBuffer: @unchecked Sendable {
    var storage: [UInt8] = []
    var validCount: Int = 0

    func copyFrom(_ source: UnsafeBufferPointer<UInt8>) {
        let count = source.count
        validCount = count
        guard count > 0, let srcBase = source.baseAddress else { return }
        if storage.count < count {
            storage = [UInt8](repeating: 0, count: max(count, 64 * 1024))
        }
        storage.withUnsafeMutableBytes { dst in
            guard let dstBase = dst.baseAddress else { return }
            memcpy(dstBase, srcBase, count)
        }
    }

    func withValidSlice<R>(_ body: (UnsafeBufferPointer<UInt8>) -> R) -> R {
        guard validCount > 0 else {
            return body(UnsafeBufferPointer<UInt8>(start: nil, count: 0))
        }
        return storage.withUnsafeBufferPointer { full in
            body(UnsafeBufferPointer(start: full.baseAddress, count: validCount))
        }
    }
}

private final class ReusableAnnexBBufferPool: @unchecked Sendable {
    private static let maxPooledBuffers: Int = 8
    private static let maxRetainedBytes: Int = 4 * 1024 * 1024

    private let lock = OSAllocatedUnfairLock<[ReusableAnnexBBuffer]>(initialState: [])

    func acquireAndCopy(_ source: UnsafeBufferPointer<UInt8>) -> ReusableAnnexBBuffer {
        let buffer = lock.withLock { pool in
            pool.popLast() ?? ReusableAnnexBBuffer()
        }
        buffer.copyFrom(source)
        return buffer
    }

    func recycle(_ buffer: ReusableAnnexBBuffer) {
        buffer.validCount = 0
        guard buffer.storage.count <= Self.maxRetainedBytes else { return }
        lock.withLock { pool in
            guard pool.count < Self.maxPooledBuffers else { return }
            pool.append(buffer)
        }
    }
}

/// Anti-strobe stability gate for idle `StillFrame` overlays inside `VelaViewerVideoPipeline`.
///
/// Protects macOS viewers immediately (including against already-deployed `v0.8.7` Windows hosts)
/// when blinking carets or 1–3 Hz UI animations repeatedly interrupt idle stills: once `>= 2`
/// idle stills are dismissed by live motion within `< 1.0s`, suppresses further idle stills for a
/// rolling `3.0s` cooldown refreshed by incoming motion frames while NEVER gating lock-screen /
/// Winlogon / RFB preview stills (`gopId == 0` or `lockScreenStillGopId`).
internal struct StillOverlayStabilityGate: Sendable {
    static let rapidDismissWindowSec: CFAbsoluteTime = 1.0
    static let survivalResetWindowSec: CFAbsoluteTime = 2.0
    static let suppressionCooldownSec: CFAbsoluteTime = 3.0
    static let rapidDismissTriggerCount: Int = 2

    private(set) var lastIdleStillPresentedAt: CFAbsoluteTime?
    private(set) var rapidDismissCount: Int = 0
    private(set) var suppressIdleStillsUntil: CFAbsoluteTime = 0

    static func isLockScreenOrPreviewStill(gopId: UInt32) -> Bool {
        gopId == 0 || gopId == HostSessionController.lockScreenStillGopId
    }

    func shouldAllowStill(gopId: UInt32, now: CFAbsoluteTime) -> Bool {
        if Self.isLockScreenOrPreviewStill(gopId: gopId) {
            return true
        }
        return now >= suppressIdleStillsUntil
    }

    mutating func recordStillPresented(gopId: UInt32, now: CFAbsoluteTime) {
        guard !Self.isLockScreenOrPreviewStill(gopId: gopId) else {
            lastIdleStillPresentedAt = nil
            return
        }
        if suppressIdleStillsUntil > 0 && now >= suppressIdleStillsUntil {
            suppressIdleStillsUntil = 0
            rapidDismissCount = 0
        }
        lastIdleStillPresentedAt = now
    }

    mutating func recordLiveVideoFrame(dismissedActiveIdleStill: Bool, now: CFAbsoluteTime) {
        if dismissedActiveIdleStill, let presentedAt = lastIdleStillPresentedAt {
            lastIdleStillPresentedAt = nil
            let lifetime = now - presentedAt
            if lifetime < Self.rapidDismissWindowSec {
                rapidDismissCount += 1
                if rapidDismissCount >= Self.rapidDismissTriggerCount {
                    suppressIdleStillsUntil = max(
                        suppressIdleStillsUntil,
                        now + Self.suppressionCooldownSec
                    )
                }
            } else if lifetime >= Self.survivalResetWindowSec {
                rapidDismissCount = 0
            }
        } else if now < suppressIdleStillsUntil {
            suppressIdleStillsUntil = now + Self.suppressionCooldownSec
        }
    }

    mutating func reset() {
        lastIdleStillPresentedAt = nil
        rapidDismissCount = 0
        suppressIdleStillsUntil = 0
    }
}

/// Negotiated stream color metadata received from remote `DisplayChanged` control messages.
public struct VelaViewerColorMetadata: Sendable, Equatable, Hashable {
    public let primaries: String?
    public let transfer: String?

    public init(primaries: String?, transfer: String?) {
        let trimmedPrimaries = primaries?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let trimmedTransfer = transfer?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        self.primaries = (trimmedPrimaries?.isEmpty == false) ? trimmedPrimaries : nil
        self.transfer = (trimmedTransfer?.isEmpty == false) ? trimmedTransfer : nil
    }

    /// Strictly `true` ONLY when the negotiated transfer function is SMPTE ST 2084 PQ HDR10.
    /// SDR 8-bit (`bt709`/`sdr`/`srgb`/`nil`) and SDR 10-bit (`display_p3`/`srgb`) ALWAYS return `false`.
    public var isHdrPq: Bool {
        guard let t = transfer else { return false }
        return t == "pq" || t == "st2084" || t == "smpte2084" || t == "smpte_st_2084_pq"
    }
}

/// Pure, deterministic state machine governing macOS Desktop Viewer EDR capability detection,
/// `ClientCapabilities` / `VideoQualityControl` screen-change re-advertisement, `HDR10` HUD badge
/// visibility, and `AVSampleBufferDisplayLayer.wantsExtendedDynamicRangeContent` activation.
public struct VelaViewerEdrState: Equatable, Sendable {
    public struct ScreenChangeDecision: Equatable, Sendable {
        public let edrCapabilityChanged: Bool
        public let shouldReadvertiseCapabilities: Bool
        public let recommendedVideoQualityColorMode: String?
        public let advertisedColorPrimaries: String
        public let advertisedColorTransfer: String
        public let shouldEnableLayerEdr: Bool

        public init(
            edrCapabilityChanged: Bool,
            shouldReadvertiseCapabilities: Bool,
            recommendedVideoQualityColorMode: String?,
            advertisedColorPrimaries: String,
            advertisedColorTransfer: String,
            shouldEnableLayerEdr: Bool
        ) {
            self.edrCapabilityChanged = edrCapabilityChanged
            self.shouldReadvertiseCapabilities = shouldReadvertiseCapabilities
            self.recommendedVideoQualityColorMode = recommendedVideoQualityColorMode
            self.advertisedColorPrimaries = advertisedColorPrimaries
            self.advertisedColorTransfer = advertisedColorTransfer
            self.shouldEnableLayerEdr = shouldEnableLayerEdr
        }
    }

    public private(set) var screenSupportsEdr: Bool
    public private(set) var colorMetadata: VelaViewerColorMetadata
    public private(set) var isConnected: Bool
    public private(set) var isTenBitStreamActive: Bool

    public init(
        screenSupportsEdr: Bool = false,
        colorMetadata: VelaViewerColorMetadata = VelaViewerColorMetadata(primaries: nil, transfer: nil),
        isConnected: Bool = false,
        isTenBitStreamActive: Bool = false
    ) {
        self.screenSupportsEdr = screenSupportsEdr
        self.colorMetadata = colorMetadata
        self.isConnected = isConnected
        self.isTenBitStreamActive = isTenBitStreamActive
    }

    /// Evaluates whether an Apple `NSScreen` exposes EDR headroom (`> 1.0`).
    public static func supportsEdr(maxPotentialEdrComponentValue: CGFloat) -> Bool {
        maxPotentialEdrComponentValue.isFinite && maxPotentialEdrComponentValue > 1.0
    }

    /// Color primaries advertised in `ClientCapabilities` (`"bt2020"` on EDR monitors, `"display_p3"` on SDR).
    public var advertisedColorPrimaries: String {
        screenSupportsEdr ? "bt2020" : "display_p3"
    }

    /// Color transfer advertised in `ClientCapabilities` (`"pq"` strictly when the monitor supports EDR).
    public var advertisedColorTransfer: String {
        screenSupportsEdr ? "pq" : "srgb"
    }

    /// Drives the subtle `HDR10` toolbar / fullscreen HUD badge strictly when connected & negotiated PQ HDR10.
    public var isHdrPqActive: Bool {
        isConnected && colorMetadata.isHdrPq
    }

    /// Whether `AVSampleBufferDisplayLayer.wantsExtendedDynamicRangeContent` should be enabled.
    /// Engaged for EDR screens receiving PQ HDR10 (or awaiting negotiation), and disabled cleanly
    /// on SDR external monitors or connected 10-bit SDR streams.
    public var shouldEnableLayerEdr: Bool {
        guard screenSupportsEdr else { return false }
        if !isConnected { return true }
        return colorMetadata.isHdrPq || !isTenBitStreamActive
    }

    public mutating func updateScreenEdr(maxPotentialEdrComponentValue: CGFloat) -> ScreenChangeDecision {
        let nextEdr = Self.supportsEdr(maxPotentialEdrComponentValue: maxPotentialEdrComponentValue)
        let changed = nextEdr != screenSupportsEdr
        screenSupportsEdr = nextEdr
        let shouldNotifyRemote = changed && isConnected
        let qualityMode: String? = shouldNotifyRemote ? (nextEdr ? "auto" : "8bit_420") : nil
        return ScreenChangeDecision(
            edrCapabilityChanged: changed,
            shouldReadvertiseCapabilities: shouldNotifyRemote,
            recommendedVideoQualityColorMode: qualityMode,
            advertisedColorPrimaries: advertisedColorPrimaries,
            advertisedColorTransfer: advertisedColorTransfer,
            shouldEnableLayerEdr: shouldEnableLayerEdr
        )
    }

    public mutating func updateConnection(isConnected: Bool) {
        self.isConnected = isConnected
        if !isConnected {
            isTenBitStreamActive = false
        }
    }

    public mutating func updateColorMetadata(primaries: String?, transfer: String?) {
        colorMetadata = VelaViewerColorMetadata(primaries: primaries, transfer: transfer)
    }

    public mutating func updateTenBitStreamActive(_ active: Bool) {
        isTenBitStreamActive = active
    }
}

/// Zero-copy, strict-FIFO off-MainActor hardware video pipeline powered directly by
/// `VelaHardwareVideoDecoder` (`VTDecompressionSession`) with monotonic `pipelineGeneration`
/// fencing across `videoQueue`, `stillQueue`, and MainActor presentation/stats callbacks.
public final class VelaViewerVideoPipeline: @unchecked Sendable {
    private static let maxInFlightBeforeDisposableDrop: Int = 4
    private static let keyframeRequestCooldownSec: CFAbsoluteTime = 0.28
    private static let statsEmitIntervalSec: CFAbsoluteTime = 0.50
    private static let srgbColorSpace: CGColorSpace? = CGColorSpace(name: CGColorSpace.sRGB)

    private let videoQueue = DispatchQueue(label: "app.vela.viewer.video", qos: .userInteractive)
    private let stillQueue = DispatchQueue(label: "app.vela.viewer.still", qos: .utility)

    private struct StillSyncState {
        var latestGopId: UInt32 = 0
        var latestFrameId: UInt32 = 0
        var stillOverlayActive: Bool = false
        var activeStillIsLockOrPreview: Bool = false
        var stabilityGate = StillOverlayStabilityGate()
    }

    private struct SendableWorkItemBox: @unchecked Sendable {
        let item: DispatchWorkItem
    }

    private struct PacedDrainTimerState: Sendable {
        var latestToken: UInt64 = 0
        var workItem: SendableWorkItemBox? = nil
    }

    private struct HdrFormatCacheKey: Equatable {
        let width: Int
        let height: Int
        let pixelFormat: OSType
        let isHdrPq: Bool
        let colorPrimaries: String?
        let colorTransfer: String?
        let masteringMetadata: VelaHdr10StaticMetadata?
    }

    private let decoder = VelaHardwareVideoDecoder()
    private let hdrRenderer: AVSampleBufferVideoRenderer
    private let pacedSdrFrames = PacedDecodedFrameQueue()
    private let pacedDrainTimerLock = OSAllocatedUnfairLock(initialState: PacedDrainTimerState())
    private let annexBBufferPool = ReusableAnnexBBufferPool()
    private let lastUserInputNsAtomic = Atomic<Int64>(0)
    private let droppedDisposableCountAtomic = Atomic<UInt64>(0)
    private var playoutPacer = VelaAdaptivePlayoutPacer(initialFps: 60)
    private var cachedHdrFormatDescription: CMVideoFormatDescription?
    private var cachedHdrFormatKey: HdrFormatCacheKey?
    private var hdrFormatCreationCountForTesting: Int = 0
    private let colorMetadataLock = OSAllocatedUnfairLock(
        initialState: VelaViewerColorMetadata(primaries: nil, transfer: nil)
    )
    private let inFlightCount = OSAllocatedUnfairLock(initialState: 0)
    private let stillSyncLock = OSAllocatedUnfairLock(initialState: StillSyncState())
    private let pipelineGenerationLock = OSAllocatedUnfairLock(initialState: UInt64(0))
    private let testHookLock = OSAllocatedUnfairLock<(@Sendable () -> Void)?>(initialState: nil)

    // Video-queue-owned mutable state (strictly serialized on `videoQueue`).
    private var lastKeyframeRequestTime: CFAbsoluteTime = 0
    private var windowFrameCount: Int = 0
    private var lastStatsTime: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()
    private var lastEmittedWidth: UInt16 = 0
    private var lastEmittedHeight: UInt16 = 0
    private var lastEmittedCodec: VelaVideoCodec?
    private var lastEmittedTenBit: Bool = false

    public var onStats: (@MainActor @Sendable (VelaViewerVideoStats) -> Void)?
    public var onRequestKeyframe: (@MainActor @Sendable () -> Void)?
    public var onPresentSdrPixelBuffer: (@MainActor @Sendable (CVPixelBuffer?) -> Void)?
    /// Atomic combined callback invoked when a live SDR frame supersedes an active still overlay
    /// (or on full clear) so both layers commit inside one MainActor `CATransaction` with zero flash.
    public var onPresentSdrPixelBufferAndClearStill: (@MainActor @Sendable (CVPixelBuffer?) -> Void)?
    public var onHdrModeChanged: (@MainActor @Sendable (Bool) -> Void)?
    public var onStillImageReady: (@MainActor @Sendable (CGImage?) -> Void)?

    public var currentPipelineGeneration: UInt64 {
        pipelineGenerationLock.withLock { $0 }
    }

    private func isGenerationCurrent(_ expected: UInt64) -> Bool {
        pipelineGenerationLock.withLock { $0 == expected }
    }

    @MainActor
    public init(hdrDisplayLayer: AVSampleBufferDisplayLayer) {
        self.hdrRenderer = hdrDisplayLayer.sampleBufferRenderer
    }

    /// Lock-free timestamp update invoked on local mouse/keyboard/scroll/gamepad input so brief
    /// LAN jitter (`< 20ms`) during interactive control never leaves 0ms direct presentation.
    public func recordUserInput(nowNs: Int64 = Int64(DispatchTime.now().uptimeNanoseconds)) {
        lastUserInputNsAtomic.store(nowNs, ordering: .relaxed)
    }

    /// Records confirmed skipped disposable (non-reference) frame IDs strictly in FIFO order on
    /// `videoQueue` ahead of subsequent encoded frames so `VelaHardwareVideoDecoder` does not
    /// misclassify confirmed disposable skips as reference-frame continuity gaps.
    public func recordSkippedDisposableFrames(_ skipped: [VelaSkippedDisposableFrame]) {
        guard !skipped.isEmpty else { return }
        pipelineGenerationLock.withLock { gen in
            let capturedGen = gen
            videoQueue.async { [weak self] in
                guard let self, self.isGenerationCurrent(capturedGen) else { return }
                for item in skipped {
                    self.decoder.recordSkippedDisposable(gopId: item.gopId, frameId: item.frameId)
                }
            }
        }
    }

    /// Updates the negotiated stream color metadata received from `DisplayChanged` so
    /// `presentUncompressedHdrLocked` attaches BT.2020 PQ + HDR10 mastering metadata strictly for
    /// PQ HDR10 streams and invalidates `cachedHdrFormatKey` immediately on SDR <-> HDR10 switches.
    public func updateColorMetadata(primaries: String?, transfer: String?) {
        let next = VelaViewerColorMetadata(primaries: primaries, transfer: transfer)
        colorMetadataLock.withLock { $0 = next }
    }

    public var currentColorMetadata: VelaViewerColorMetadata {
        colorMetadataLock.withLock { $0 }
    }

    /// Resets decoder state & clears rendered frame cleanly (called on disconnect / slot switch).
    /// Synchronously increments `pipelineGeneration` while enqueuing `decoder.reset()` so all
    /// pre-reset frames, stills, HDR toggles, and stats callbacks are deterministically dropped.
    public func reset(removingDisplayedImage: Bool = true) {
        colorMetadataLock.withLock { $0 = VelaViewerColorMetadata(primaries: nil, transfer: nil) }
        let resetGen: UInt64 = pipelineGenerationLock.withLock { gen in
            gen &+= 1
            let nextGen = gen
            videoQueue.async { [weak self] in
                guard let self else { return }
                self.decoder.reset()
                self.playoutPacer.reset()
                self.cachedHdrFormatDescription = nil
                self.cachedHdrFormatKey = nil
                self.lastKeyframeRequestTime = 0
                self.windowFrameCount = 0
                self.lastStatsTime = CFAbsoluteTimeGetCurrent()
                self.lastEmittedWidth = 0
                self.lastEmittedHeight = 0
                self.lastEmittedCodec = nil
                self.lastEmittedTenBit = false
                self.hdrRenderer.flush(
                    removingDisplayedImage: removingDisplayedImage,
                    completionHandler: nil
                )
            }
            return nextGen
        }
        stillSyncLock.withLock { state in
            if removingDisplayedImage {
                state = StillSyncState()
            } else {
                // Preserve last rendered frame (including lock-screen still overlay) across
                // session-handoff / server-shutdown reconnects while resetting GOP anchor so the
                // incoming session's stills & keyframes paint cleanly.
                state.latestGopId = 0
                state.latestFrameId = 0
                state.stabilityGate.reset()
            }
        }
        let clearToken = pacedSdrFrames.clear()
        cancelPendingPacedDrain(upToToken: clearToken)
        if removingDisplayedImage {
            lastUserInputNsAtomic.store(0, ordering: .relaxed)
        }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isGenerationCurrent(resetGen) else { return }
            MainActor.assumeIsolated {
                if removingDisplayedImage {
                    CATransaction.begin()
                    CATransaction.setDisableActions(true)
                    if let combined = self.onPresentSdrPixelBufferAndClearStill {
                        combined(nil)
                    } else {
                        self.onPresentSdrPixelBuffer?(nil)
                        self.onStillImageReady?(nil)
                    }
                    self.onHdrModeChanged?(false)
                    CATransaction.commit()
                }
            }
        }
    }

    /// Non-blocking borrowed video frame entry point wired to `vela_client_set_video_split_callback`.
    /// Copies the borrowed Annex-B slice into a bounded reusable scratch buffer (`O(1)` steady-state
    /// reuse, zero per-frame heap churn) and dispatches hardware decode asynchronously on `videoQueue`,
    /// keeping the Rust `media_handle` Tokio task unblocked for audio/control/disconnect teardown
    /// while preserving strict FIFO order, generation fencing, and disposable backpressure.
    public func enqueueBorrowedVideoFrame(
        header: VelaBorrowedVideoFrameHeader,
        annexB: UnsafeBufferPointer<UInt8>
    ) {
        let queued = inFlightCount.withLock { count -> Int in
            count += 1
            return count
        }

        if queued > Self.maxInFlightBeforeDisposableDrop && header.isDisposable && !header.isKeyframe {
            inFlightCount.withLock { $0 = max(0, $0 - 1) }
            droppedDisposableCountAtomic.add(1, ordering: .relaxed)
            recordSkippedDisposableFrames([
                VelaSkippedDisposableFrame(gopId: header.gopId, frameId: header.frameId)
            ])
            return
        }

        let scratch = annexBBufferPool.acquireAndCopy(annexB)
        pipelineGenerationLock.withLock { gen in
            let capturedGen = gen
            videoQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.annexBBufferPool.recycle(scratch)
                    self.inFlightCount.withLock { $0 = max(0, $0 - 1) }
                }
                guard self.isGenerationCurrent(capturedGen) else { return }
                let outcome: VelaVideoDecodeOutcome = scratch.withValidSlice { slice in
                    self.decoder.decode(header: header, annexB: slice)
                }
                self.processDecodedOutcomeLocked(
                    header: header,
                    outcome: outcome,
                    generation: capturedGen
                )
            }
        }
    }

    /// Called synchronously on `VelaClientBridge`'s Rust callback thread — preserves strict FIFO order.
    public func enqueueVideoFrame(_ frame: VelaDecodedVideoFrame) {
        let queued = inFlightCount.withLock { count -> Int in
            count += 1
            return count
        }

        // Obey Vela's GOP red line: NEVER silently drop an ordinary reference P-frame.
        if queued > Self.maxInFlightBeforeDisposableDrop && frame.isDisposable && !frame.isKeyframe {
            inFlightCount.withLock { $0 = max(0, $0 - 1) }
            droppedDisposableCountAtomic.add(1, ordering: .relaxed)
            recordSkippedDisposableFrames([
                VelaSkippedDisposableFrame(gopId: frame.gopId, frameId: frame.frameId)
            ])
            return
        }

        pipelineGenerationLock.withLock { gen in
            let capturedGen = gen
            videoQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.inFlightCount.withLock { $0 = max(0, $0 - 1) }
                }
                guard self.isGenerationCurrent(capturedGen) else { return }
                self.processVideoFrameLocked(frame, generation: capturedGen)
            }
        }
    }

    private static func isWideOrHdrColorSpace(_ colorSpace: CGColorSpace) -> Bool {
        if CGColorSpaceUsesITUR_2100TF(colorSpace) || colorSpace.isWideGamutRGB {
            return true
        }
        guard let name = colorSpace.name else { return false }
        return name == CGColorSpace.displayP3
            || name == CGColorSpace.extendedSRGB
            || name == CGColorSpace.extendedLinearSRGB
            || name == CGColorSpace.extendedDisplayP3
            || name == CGColorSpace.displayP3_PQ
            || name == CGColorSpace.displayP3_HLG
            || name == CGColorSpace.itur_2100_PQ
            || name == CGColorSpace.itur_2100_HLG
            || name == CGColorSpace.itur_2020
    }

    /// Normalizes untagged / `DeviceRGB` / non-sRGB SDR still images (including PNGs from
    /// pre-sRGB `v0.8.7` Windows hosts) onto explicit `CGColorSpace.sRGB` while preserving
    /// wide-gamut (`Display P3`) and HDR (`PQ`/`HLG`/`Rec.2020`) stills untouched.
    internal static func normalizeSdrStillImageColorSpace(_ image: CGImage) -> CGImage {
        guard let srgb = srgbColorSpace else { return image }
        guard let cs = image.colorSpace else {
            return image.copy(colorSpace: srgb) ?? image
        }
        guard cs.model == .rgb else {
            return image
        }
        if cs.name == CGColorSpace.sRGB || isWideOrHdrColorSpace(cs) {
            return image
        }
        return image.copy(colorSpace: srgb) ?? image
    }

    private static func isStillSuperseded(gopId: UInt32, frameId: UInt32, by state: StillSyncState) -> Bool {
        // Lock-screen / pre-logon RFB & Winlogon preview stills (`gopId == 0` or `lockScreenStillGopId`)
        // are emitted while live video is stopped and must NEVER be suppressed by a prior video GOP.
        if StillOverlayStabilityGate.isLockScreenOrPreviewStill(gopId: gopId) {
            return false
        }
        return state.latestGopId > gopId || (state.latestGopId == gopId && state.latestFrameId > frameId)
    }

    /// Decodes a crisp 4:4:4 idle `StillFrame` off-MainActor and delivers it only if the
    /// `pipelineGeneration` is still current, no newer live motion frame superseded `(gopId, frameId)`,
    /// and the anti-strobe `StillOverlayStabilityGate` allows idle presentation
    /// (re-verified atomically inside MainActor so `stillQueue` vs `videoQueue` can never race).
    public func enqueueStillFrame(_ still: VelaDecodedStillFrame) {
        guard !still.payload.isEmpty else { return }
        let capturedGen = currentPipelineGeneration
        stillQueue.async { [weak self] in
            guard let self, self.isGenerationCurrent(capturedGen) else { return }
            let preNow = CFAbsoluteTimeGetCurrent()
            let preAllowed = self.stillSyncLock.withLock { state -> Bool in
                !Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: state)
                    && state.stabilityGate.shouldAllowStill(gopId: still.gopId, now: preNow)
            }
            guard preAllowed else { return }
            guard let source = CGImageSourceCreateWithData(still.payload as CFData, nil),
                  let rawImage = CGImageSourceCreateImageAtIndex(source, 0, nil)
            else { return }
            let image = Self.normalizeSdrStillImageColorSpace(rawImage)
            guard self.isGenerationCurrent(capturedGen) else { return }
            let postNow = CFAbsoluteTimeGetCurrent()
            let postAllowed = self.stillSyncLock.withLock { state -> Bool in
                !Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: state)
                    && state.stabilityGate.shouldAllowStill(gopId: still.gopId, now: postNow)
            }
            guard postAllowed else { return }
            if let hook = self.testHookLock.withLock({ $0 }) {
                hook()
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isGenerationCurrent(capturedGen) else { return }
                let presentNow = CFAbsoluteTimeGetCurrent()
                let shouldPresent: Bool = self.stillSyncLock.withLock { state in
                    guard !Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: state),
                          state.stabilityGate.shouldAllowStill(gopId: still.gopId, now: presentNow) else {
                        return false
                    }
                    state.stillOverlayActive = true
                    state.activeStillIsLockOrPreview =
                        StillOverlayStabilityGate.isLockScreenOrPreviewStill(gopId: still.gopId)
                    state.stabilityGate.recordStillPresented(gopId: still.gopId, now: presentNow)
                    return true
                }
                guard shouldPresent else { return }
                MainActor.assumeIsolated {
                    self.onStillImageReady?(image)
                }
            }
        }
    }

    internal func drainBackgroundQueuesForTesting() {
        videoQueue.sync {}
        stillQueue.sync {}
    }

    internal func enqueueVideoQueueBlockForTesting(_ block: @escaping @Sendable () -> Void) {
        videoQueue.async(execute: block)
    }

    internal var debugDroppedDisposableCountForTesting: UInt64 {
        droppedDisposableCountAtomic.load(ordering: .relaxed)
    }

    internal var debugDecoderContinuityGapCountForTesting: UInt64 {
        videoQueue.sync { decoder.continuityGapCount }
    }

    internal var debugDecoderDecodedFrameCountForTesting: UInt64 {
        videoQueue.sync { decoder.decodedFrameCount }
    }

    internal func setStillPreMainDispatchHookForTesting(_ hook: (@Sendable () -> Void)?) {
        testHookLock.withLock { $0 = hook }
    }

    internal func advanceVideoAnchorForTesting(gopId: UInt32, frameId: UInt32) {
        stillSyncLock.withLock { state in
            state.latestGopId = gopId
            state.latestFrameId = frameId
        }
    }

    internal func presentUncompressedHdrForTesting(
        _ pixelBuffer: CVPixelBuffer,
        parsedSei: VelaParsedHevcHdrSei? = nil
    ) -> CMVideoFormatDescription? {
        let gen = currentPipelineGeneration
        return videoQueue.sync {
            presentUncompressedHdrLocked(
                pixelBuffer,
                generation: gen,
                parsedSeiOverride: parsedSei
            )
            return cachedHdrFormatDescription
        }
    }

    internal var debugCachedHdrFormatCreationCountForTesting: Int {
        videoQueue.sync { hdrFormatCreationCountForTesting }
    }

    internal var debugCachedHdrFormatDescriptionForTesting: CMVideoFormatDescription? {
        videoQueue.sync { cachedHdrFormatDescription }
    }

    internal var debugDecoderLatestParsedHdrSeiForTesting: VelaParsedHevcHdrSei? {
        videoQueue.sync { decoder.latestParsedHdrSei }
    }

    // MARK: - Private Serialized Hardware Decode & Zero-Copy Present

    private func cancelPendingPacedDrain(upToToken token: UInt64) {
        let itemToCancel: SendableWorkItemBox? = pacedDrainTimerLock.withLock { state in
            guard token >= state.latestToken else { return nil }
            state.latestToken = token
            let prev = state.workItem
            state.workItem = nil
            return prev
        }
        itemToCancel?.item.cancel()
    }

    private func schedulePacedSdrDrain(_ schedule: PacedDrainSchedule, generation: UInt64) {
        let workItemBox = SendableWorkItemBox(item: DispatchWorkItem { [weak self] in
            guard let self, self.isGenerationCurrent(generation) else { return }
            let nowNs = Int64(DispatchTime.now().uptimeNanoseconds)
            let (buffer, clearStillFlag, nextSchedule) = self.pacedSdrFrames.popDueAndNextDelay(
                expectedGeneration: generation,
                nowNs: nowNs,
                token: schedule.token
            )
            if let buffer {
                MainActor.assumeIsolated {
                    let clearStill = clearStillFlag
                        && self.stillSyncLock.withLock { !$0.stillOverlayActive }
                    if clearStill, let combined = self.onPresentSdrPixelBufferAndClearStill {
                        combined(buffer)
                    } else if clearStill {
                        // Commit SDR buffer presentation and still-overlay dismissal inside
                        // ONE MainActor CATransaction (zero 1-frame stale flash).
                        CATransaction.begin()
                        CATransaction.setDisableActions(true)
                        self.onPresentSdrPixelBuffer?(buffer)
                        self.onStillImageReady?(nil)
                        CATransaction.commit()
                    } else {
                        self.onPresentSdrPixelBuffer?(buffer)
                    }
                }
            }
            if let nextSchedule, self.isGenerationCurrent(generation) {
                self.schedulePacedSdrDrain(nextSchedule, generation: generation)
            }
        })

        let (shouldDispatch, previousToCancel): (Bool, SendableWorkItemBox?) = pacedDrainTimerLock.withLock { state in
            guard schedule.token > state.latestToken else {
                return (false, nil)
            }
            let prev = schedule.cancelPrevious ? state.workItem : nil
            state.latestToken = schedule.token
            state.workItem = workItemBox
            return (true, prev)
        }
        previousToCancel?.item.cancel()
        guard shouldDispatch else { return }

        if schedule.delayNs <= 0 {
            DispatchQueue.main.async(execute: workItemBox.item)
        } else {
            DispatchQueue.main.asyncAfter(
                deadline: .now() + .nanoseconds(Int(min(Int64(Int.max), schedule.delayNs))),
                execute: workItemBox.item
            )
        }
    }

    private func processVideoFrameLocked(_ frame: VelaDecodedVideoFrame, generation: UInt64) {
        guard isGenerationCurrent(generation) else { return }
        let header = VelaBorrowedVideoFrameHeader(
            gopId: frame.gopId,
            frameId: frame.frameId,
            ptsUs: frame.ptsUs,
            width: frame.width,
            height: frame.height,
            codec: frame.codec,
            flags: frame.flags
        )
        let outcome = decoder.decode(frame)
        processDecodedOutcomeLocked(header: header, outcome: outcome, generation: generation)
    }

    private func processDecodedOutcomeLocked(
        header: VelaBorrowedVideoFrameHeader,
        outcome: VelaVideoDecodeOutcome,
        generation: UInt64
    ) {
        guard isGenerationCurrent(generation) else { return }

        switch outcome {
        case .ignored:
            return

        case .needsKeyframe, .decodeError:
            requestKeyframeIfAllowedLocked(generation: generation)
            return

        case let .decoded(pixelBuffer, isTenBit):
            // Update GOP/frame anchor and determine whether an active still overlay must be
            // cleared atomically with this live frame (zero 120Hz churn when no still is active).
            guard isGenerationCurrent(generation) else { return }
            let dismissNow = CFAbsoluteTimeGetCurrent()
            let shouldClearStill: Bool = stillSyncLock.withLock { state in
                state.latestGopId = header.gopId
                state.latestFrameId = header.frameId
                let wasActive = state.stillOverlayActive
                let dismissedIdleStill = wasActive && !state.activeStillIsLockOrPreview
                if wasActive {
                    state.stillOverlayActive = false
                    state.activeStillIsLockOrPreview = false
                }
                state.stabilityGate.recordLiveVideoFrame(
                    dismissedActiveIdleStill: dismissedIdleStill,
                    now: dismissNow
                )
                return wasActive
            }

            if isTenBit {
                presentUncompressedHdrLocked(pixelBuffer, generation: generation)
                if shouldClearStill {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.isGenerationCurrent(generation) else { return }
                        guard self.stillSyncLock.withLock({ !$0.stillOverlayActive }) else { return }
                        MainActor.assumeIsolated {
                            self.onStillImageReady?(nil)
                        }
                    }
                }
            } else {
                if lastEmittedTenBit {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.isGenerationCurrent(generation) else { return }
                        MainActor.assumeIsolated {
                            self.onHdrModeChanged?(false)
                        }
                    }
                }
                let nowNs = Int64(DispatchTime.now().uptimeNanoseconds)
                let renderTargetNs = playoutPacer.computeRenderTimestampNs(
                    nowNs: nowNs,
                    framePtsUs: header.ptsUs,
                    fallbackFps: playoutPacer.estimatedCadenceFps,
                    lastUserInputNs: lastUserInputNsAtomic.load(ordering: .relaxed)
                )
                if let schedule = pacedSdrFrames.enqueue(
                    pixelBuffer,
                    renderTargetNs: renderTargetNs,
                    nowNs: nowNs,
                    generation: generation,
                    clearStill: shouldClearStill,
                    pacer: playoutPacer
                ) {
                    schedulePacedSdrDrain(schedule, generation: generation)
                }
            }
            // Publish real decoded FPS + geometry at <= 2 Hz.
            windowFrameCount += 1
            let now = CFAbsoluteTimeGetCurrent()
            let elapsed = now - lastStatsTime
            let w = UInt16(min(Int(UInt16.max), CVPixelBufferGetWidth(pixelBuffer)))
            let h = UInt16(min(Int(UInt16.max), CVPixelBufferGetHeight(pixelBuffer)))
            let effW = w > 0 ? w : header.width
            let effH = h > 0 ? h : header.height
            let geometryChanged = (effW != lastEmittedWidth)
                || (effH != lastEmittedHeight)
                || (header.codec != lastEmittedCodec)
                || (isTenBit != lastEmittedTenBit)

            if geometryChanged || elapsed >= Self.statsEmitIntervalSec {
                let fps = elapsed > 0.05 ? Int((Double(windowFrameCount) / elapsed).rounded()) : 0
                windowFrameCount = 0
                lastStatsTime = now
                lastEmittedWidth = effW
                lastEmittedHeight = effH
                lastEmittedCodec = header.codec
                lastEmittedTenBit = isTenBit
                let stats = VelaViewerVideoStats(
                    width: effW,
                    height: effH,
                    codec: header.codec,
                    fps: fps,
                    isTenBit: isTenBit,
                    isChroma444: header.isChroma444
                )
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.isGenerationCurrent(generation) else { return }
                    MainActor.assumeIsolated {
                        self.onStats?(stats)
                    }
                }
            }
        }
    }

    /// Applies BT.2020 PQ + SMPTE ST 2086 / CTA-861.3 attachments onto `pixelBuffer` strictly when
    /// `colorMetadata.isHdrPq` is true. For SDR 10-bit (e.g. macOS Display P3 sRGB) or untagged
    /// streams, strips any stale HDR10 mastering/PQ tags so SDR NEVER gets falsely tagged as PQ BT.2020.
    internal static func applyPresentationColorAttachments(
        to pixelBuffer: CVPixelBuffer,
        colorMetadata: VelaViewerColorMetadata,
        resolvedMastering: VelaHdr10StaticMetadata?
    ) {
        if colorMetadata.isHdrPq, let mastering = resolvedMastering {
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferColorPrimaries_ITU_R_2020,
                .shouldPropagate
            )
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ,
                .shouldPropagate
            )
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferYCbCrMatrixKey,
                kCVImageBufferYCbCrMatrix_ITU_R_2020,
                .shouldPropagate
            )
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferMasteringDisplayColorVolumeKey,
                mastering.masteringDisplayColorVolume as CFData,
                .shouldPropagate
            )
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferContentLightLevelInfoKey,
                mastering.contentLightLevelInfo as CFData,
                .shouldPropagate
            )
        } else {
            CVBufferRemoveAttachment(pixelBuffer, kCVImageBufferMasteringDisplayColorVolumeKey)
            CVBufferRemoveAttachment(pixelBuffer, kCVImageBufferContentLightLevelInfoKey)
            let currentTransfer = CVBufferCopyAttachment(
                pixelBuffer,
                kCVImageBufferTransferFunctionKey,
                nil
            ) as? String
            if currentTransfer == (kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String) {
                CVBufferRemoveAttachment(pixelBuffer, kCVImageBufferTransferFunctionKey)
            }
            let currentPrimaries = CVBufferCopyAttachment(
                pixelBuffer,
                kCVImageBufferColorPrimariesKey,
                nil
            ) as? String
            if currentPrimaries == (kCVImageBufferColorPrimaries_ITU_R_2020 as String) {
                CVBufferRemoveAttachment(pixelBuffer, kCVImageBufferColorPrimariesKey)
            }
            let currentMatrix = CVBufferCopyAttachment(
                pixelBuffer,
                kCVImageBufferYCbCrMatrixKey,
                nil
            ) as? String
            if currentMatrix == (kCVImageBufferYCbCrMatrix_ITU_R_2020 as String) {
                CVBufferRemoveAttachment(pixelBuffer, kCVImageBufferYCbCrMatrixKey)
            }
        }
    }

    /// Creates an uncompressed `CMVideoFormatDescription` carrying explicit BT.2020 + SMPTE ST 2084
    /// PQ + `MasteringDisplayColorVolume` (24B) + `ContentLightLevelInfo` (4B) extensions strictly
    /// when `colorMetadata.isHdrPq == true`, and explicitly omitting them for SDR.
    internal static func makePresentationFormatDescription(
        for pixelBuffer: CVPixelBuffer,
        colorMetadata: VelaViewerColorMetadata,
        resolvedMastering: VelaHdr10StaticMetadata?
    ) -> CMVideoFormatDescription? {
        applyPresentationColorAttachments(
            to: pixelBuffer,
            colorMetadata: colorMetadata,
            resolvedMastering: resolvedMastering
        )

        var baseDesc: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescriptionOut: &baseDesc
        ) == noErr, let baseDesc else {
            return nil
        }

        let pbWidth = Int32(CVPixelBufferGetWidth(pixelBuffer))
        let pbHeight = Int32(CVPixelBufferGetHeight(pixelBuffer))
        let pbFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)

        var merged: [CFString: Any] = [:]
        if let rawExtensions = CMFormatDescriptionGetExtensions(baseDesc) as? [CFString: Any] {
            merged = rawExtensions
        }

        if colorMetadata.isHdrPq, let mastering = resolvedMastering {
            merged[kCVImageBufferColorPrimariesKey] = kCVImageBufferColorPrimaries_ITU_R_2020
            merged[kCVImageBufferTransferFunctionKey] = kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ
            merged[kCVImageBufferYCbCrMatrixKey] = kCVImageBufferYCbCrMatrix_ITU_R_2020
            merged[kCMFormatDescriptionExtension_MasteringDisplayColorVolume] =
                mastering.masteringDisplayColorVolume as CFData
            merged[kCMFormatDescriptionExtension_ContentLightLevelInfo] =
                mastering.contentLightLevelInfo as CFData
        } else {
            merged.removeValue(forKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume)
            merged.removeValue(forKey: kCMFormatDescriptionExtension_ContentLightLevelInfo)
            merged.removeValue(forKey: kCVImageBufferMasteringDisplayColorVolumeKey)
            merged.removeValue(forKey: kCVImageBufferContentLightLevelInfoKey)
            if (merged[kCVImageBufferTransferFunctionKey] as? String)
                == (kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String) {
                merged.removeValue(forKey: kCVImageBufferTransferFunctionKey)
            }
            if (merged[kCVImageBufferColorPrimariesKey] as? String)
                == (kCVImageBufferColorPrimaries_ITU_R_2020 as String) {
                merged.removeValue(forKey: kCVImageBufferColorPrimariesKey)
            }
            if (merged[kCVImageBufferYCbCrMatrixKey] as? String)
                == (kCVImageBufferYCbCrMatrix_ITU_R_2020 as String) {
                merged.removeValue(forKey: kCVImageBufferYCbCrMatrixKey)
            }
        }

        var enrichedDesc: CMVideoFormatDescription?
        let status = CMVideoFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            codecType: pbFormat,
            width: pbWidth,
            height: pbHeight,
            extensions: merged as CFDictionary,
            formatDescriptionOut: &enrichedDesc
        )
        if status == noErr, let enrichedDesc {
            return enrichedDesc
        }
        return baseDesc
    }

    private func presentUncompressedHdrLocked(
        _ pixelBuffer: CVPixelBuffer,
        generation: UInt64,
        parsedSeiOverride: VelaParsedHevcHdrSei? = nil
    ) {
        guard isGenerationCurrent(generation) else { return }
        if !lastEmittedTenBit {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isGenerationCurrent(generation) else { return }
                MainActor.assumeIsolated {
                    self.onHdrModeChanged?(true)
                }
            }
        }
        let pbWidth = CVPixelBufferGetWidth(pixelBuffer)
        let pbHeight = CVPixelBufferGetHeight(pixelBuffer)
        let pbFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)
        let colorMetadata = colorMetadataLock.withLock { $0 }
        let isHdrPq = colorMetadata.isHdrPq
        let effectiveSei = parsedSeiOverride ?? decoder.latestParsedHdrSei
        let resolvedMastering: VelaHdr10StaticMetadata? = isHdrPq
            ? (effectiveSei?.resolvedWithFallback() ?? .defaultDisplayP3_1000Nits)
            : nil
        let cacheKey = HdrFormatCacheKey(
            width: pbWidth,
            height: pbHeight,
            pixelFormat: pbFormat,
            isHdrPq: isHdrPq,
            colorPrimaries: colorMetadata.primaries,
            colorTransfer: colorMetadata.transfer,
            masteringMetadata: resolvedMastering
        )

        let formatDesc: CMVideoFormatDescription
        if let cached = cachedHdrFormatDescription, cachedHdrFormatKey == cacheKey {
            Self.applyPresentationColorAttachments(
                to: pixelBuffer,
                colorMetadata: colorMetadata,
                resolvedMastering: resolvedMastering
            )
            formatDesc = cached
        } else {
            guard let created = Self.makePresentationFormatDescription(
                for: pixelBuffer,
                colorMetadata: colorMetadata,
                resolvedMastering: resolvedMastering
            ) else {
                return
            }
            cachedHdrFormatDescription = created
            cachedHdrFormatKey = cacheKey
            hdrFormatCreationCountForTesting += 1
            formatDesc = created
        }
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescription: formatDesc,
            sampleTiming: &timing,
            sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else {
            return
        }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }
        guard isGenerationCurrent(generation) else { return }
        if hdrRenderer.status == .failed || hdrRenderer.requiresFlushToResumeDecoding {
            hdrRenderer.flush()
        }
        hdrRenderer.enqueue(sampleBuffer)
    }

    private func requestKeyframeIfAllowedLocked(generation: UInt64) {
        guard isGenerationCurrent(generation) else { return }
        let now = CFAbsoluteTimeGetCurrent()
        guard now - lastKeyframeRequestTime >= Self.keyframeRequestCooldownSec else { return }
        lastKeyframeRequestTime = now
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isGenerationCurrent(generation) else { return }
            MainActor.assumeIsolated {
                self.onRequestKeyframe?()
            }
        }
    }
}

/// Pure, deterministic state machine governing the macOS Full-Screen floating HUD visibility and
/// non-starving auto-hide timer lifecycle.
///
/// Decouples the two independent hover sources (`isTopEdgeHovered` from `NSView` top-edge pointer
/// hit-testing vs `isHudHovered` from the SwiftUI floating capsule) so repeated `mouseMoved` events
/// outside the top edge NEVER cancel or starve an already-armed auto-hide timer.
public struct VelaFullScreenHudStateMachine: Equatable, Sendable {
    public enum TimerAction: Equatable, Sendable {
        case none
        case cancel
        case schedule(delay: TimeInterval)
    }

    public struct Transition: Equatable, Sendable {
        public let isHudVisible: Bool
        public let timerAction: TimerAction

        public init(isHudVisible: Bool, timerAction: TimerAction) {
            self.isHudVisible = isHudVisible
            self.timerAction = timerAction
        }
    }

    public static let topEdgeTriggerDistancePt: CGFloat = 8
    public static let topEdgeReleaseDistancePt: CGFloat = 64
    public static let initialRevealDelaySec: TimeInterval = 2.4
    public static let leaveAutoHideDelaySec: TimeInterval = 0.9

    public private(set) var isFullScreen: Bool = false
    public private(set) var isHudVisible: Bool = false
    public private(set) var isTopEdgeHovered: Bool = false
    public private(set) var isHudHovered: Bool = false
    public private(set) var isHideTimerArmed: Bool = false

    public init() {}

    public var isPinnedByHover: Bool {
        isTopEdgeHovered || isHudHovered
    }

    /// Evaluates whether a top-edge pointer distance crosses the enter/release hysteresis thresholds.
    /// Returns `nil` inside the hysteresis deadband (`8pt < dist <= 64pt`) so the previous edge state holds.
    public static func evaluateTopEdgeHover(
        distanceFromTopPt: CGFloat,
        currentlyHovered: Bool,
        pointerCaptured: Bool
    ) -> Bool {
        if pointerCaptured { return false }
        if distanceFromTopPt <= topEdgeTriggerDistancePt { return true }
        if distanceFromTopPt > topEdgeReleaseDistancePt { return false }
        return currentlyHovered
    }

    public mutating func setFullScreen(_ fullScreen: Bool) -> Transition {
        isFullScreen = fullScreen
        isTopEdgeHovered = false
        isHudHovered = false
        if !fullScreen {
            isHudVisible = false
            isHideTimerArmed = false
            return Transition(isHudVisible: false, timerAction: .cancel)
        }
        isHudVisible = true
        isHideTimerArmed = true
        return Transition(isHudVisible: true, timerAction: .schedule(delay: Self.initialRevealDelaySec))
    }

    public mutating func setTopEdgeHovered(_ hovered: Bool, pointerCaptured: Bool = false) -> Transition {
        guard isFullScreen else {
            return Transition(isHudVisible: false, timerAction: .none)
        }
        let effectiveHovered = pointerCaptured ? false : hovered
        if effectiveHovered == isTopEdgeHovered {
            // Idempotent: never re-arm or starve an already pending auto-hide timer on repeated
            // `mouseMoved` events outside the top edge.
            return Transition(isHudVisible: isHudVisible, timerAction: .none)
        }
        isTopEdgeHovered = effectiveHovered
        return reconcileAfterHoverChange()
    }

    public mutating func setHudHovered(_ hovered: Bool) -> Transition {
        guard isFullScreen else {
            return Transition(isHudVisible: false, timerAction: .none)
        }
        if hovered == isHudHovered {
            return Transition(isHudVisible: isHudVisible, timerAction: .none)
        }
        isHudHovered = hovered
        return reconcileAfterHoverChange()
    }

    public mutating func revealTemporarily() -> Transition {
        guard isFullScreen else {
            return Transition(isHudVisible: false, timerAction: .none)
        }
        isHudVisible = true
        if isPinnedByHover {
            isHideTimerArmed = false
            return Transition(isHudVisible: true, timerAction: .cancel)
        }
        isHideTimerArmed = true
        return Transition(isHudVisible: true, timerAction: .schedule(delay: Self.initialRevealDelaySec))
    }

    public mutating func hideTimerFired() -> Transition {
        isHideTimerArmed = false
        guard isFullScreen else {
            isHudVisible = false
            return Transition(isHudVisible: false, timerAction: .none)
        }
        if isPinnedByHover {
            return Transition(isHudVisible: isHudVisible, timerAction: .none)
        }
        isHudVisible = false
        isHudHovered = false
        return Transition(isHudVisible: false, timerAction: .none)
    }

    public mutating func clearHoverAndTimer() {
        isTopEdgeHovered = false
        isHudHovered = false
        isHideTimerArmed = false
        if !isFullScreen {
            isHudVisible = false
        }
    }

    private mutating func reconcileAfterHoverChange() -> Transition {
        if isPinnedByHover {
            isHudVisible = true
            let action: TimerAction = isHideTimerArmed ? .cancel : .none
            isHideTimerArmed = false
            return Transition(isHudVisible: true, timerAction: action)
        }
        guard isHudVisible else {
            isHideTimerArmed = false
            return Transition(isHudVisible: false, timerAction: .none)
        }
        // Only arm the hide timer if one is NOT already pending (zero timer starvation).
        if isHideTimerArmed {
            return Transition(isHudVisible: true, timerAction: .none)
        }
        isHideTimerArmed = true
        return Transition(isHudVisible: true, timerAction: .schedule(delay: Self.leaveAutoHideDelaySec))
    }
}
