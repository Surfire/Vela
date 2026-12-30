import AppKit
import CVelaCore
import CoreGraphics
import Darwin
import Foundation
import IOKit.pwr_mgt
import Network
import os
import UserNotifications

/// Cohesive lifecycle state for active-session host sidecar resources (`sessionDisplayAssertionID`,
/// `cursorTracker`, and `clipboardSync`).
public enum SessionResourceState: String, Sendable, Equatable {
    case inactive
    case active
    case warmPaused
}

/// Dependency-injected lifecycle hooks owned by `SessionResourceScope` so transitions can be
/// unit-tested deterministically without touching WindowServer, IOKit, or CGVirtualDisplay.
public struct SessionResourceHooks: Sendable {
    public let acquireDisplayAssertion: @Sendable () -> Void
    public let releaseDisplayAssertion: @Sendable () -> Void
    public let syncCursorTracker: @Sendable () -> Void
    public let stopCursorTracker: @Sendable () -> Void
    public let startClipboardSync: @Sendable () -> Void
    public let stopClipboardSync: @Sendable () -> Void

    public init(
        acquireDisplayAssertion: @escaping @Sendable () -> Void,
        releaseDisplayAssertion: @escaping @Sendable () -> Void,
        syncCursorTracker: @escaping @Sendable () -> Void,
        stopCursorTracker: @escaping @Sendable () -> Void,
        startClipboardSync: @escaping @Sendable () -> Void,
        stopClipboardSync: @escaping @Sendable () -> Void
    ) {
        self.acquireDisplayAssertion = acquireDisplayAssertion
        self.releaseDisplayAssertion = releaseDisplayAssertion
        self.syncCursorTracker = syncCursorTracker
        self.stopCursorTracker = stopCursorTracker
        self.startClipboardSync = startClipboardSync
        self.stopClipboardSync = stopClipboardSync
    }
}

/// Thread-safe, single-owner state machine transitioning `sessionDisplayAssertionID`,
/// `cursorTracker`, and `clipboardSync` deterministically across
/// connect, disconnect, screen lock/unlock, `VideoStreamControl(paused:)`, and host `stop()`.
public final class SessionResourceScope: @unchecked Sendable {
    private let lock = NSLock()
    private var _state: SessionResourceState = .inactive
    private var _displayAssertionHeld: Bool = false
    private var _clipboardMonitoringActive: Bool = false
    private var _lastTransitionReason: String = "init"
    private let hooks: SessionResourceHooks

    public init(hooks: SessionResourceHooks) {
        self.hooks = hooks
    }

    public var state: SessionResourceState {
        lock.withLock { _state }
    }

    public var isDisplayAssertionHeld: Bool {
        lock.withLock { _displayAssertionHeld }
    }

    public var isClipboardMonitoringActive: Bool {
        lock.withLock { _clipboardMonitoringActive }
    }

    public var lastTransitionReason: String {
        lock.withLock { _lastTransitionReason }
    }

    /// Transitions session resources deterministically to `next` and returns the prior state.
    @discardableResult
    public func apply(
        _ next: SessionResourceState,
        reason: String
    ) -> SessionResourceState {
        let previous: SessionResourceState = lock.withLock {
            let prev = _state
            _state = next
            _lastTransitionReason = reason

            switch next {
            case .active:
                if !_displayAssertionHeld {
                    hooks.acquireDisplayAssertion()
                    _displayAssertionHeld = true
                }
                if !_clipboardMonitoringActive {
                    hooks.startClipboardSync()
                    _clipboardMonitoringActive = true
                }
                hooks.syncCursorTracker()

            case .warmPaused, .inactive:
                if _displayAssertionHeld {
                    hooks.releaseDisplayAssertion()
                    _displayAssertionHeld = false
                }
                hooks.stopCursorTracker()
                if _clipboardMonitoringActive {
                    hooks.stopClipboardSync()
                    _clipboardMonitoringActive = false
                }
            }
            return prev
        }

        return previous
    }
}

/// Lightweight snapshot of a layer-0 on-screen macOS window used by pure auto-follow filtering.
public struct AutoFollowWindowCandidate: Sendable, Equatable {
    public let windowId: UInt32
    public let pid: pid_t
    public let appName: String
    public let bundleId: String
    public let bounds: CGRect
    public let isOnVirtualDisplay: Bool

    public init(
        windowId: UInt32,
        pid: pid_t,
        appName: String,
        bundleId: String,
        bounds: CGRect,
        isOnVirtualDisplay: Bool
    ) {
        self.windowId = windowId
        self.pid = pid
        self.appName = appName
        self.bundleId = bundleId
        self.bounds = bounds
        self.isOnVirtualDisplay = isOnVirtualDisplay
    }
}

/// Top-level macOS Host coordinator wiring Rust QUIC server (`libvela_ffi.a`)
/// to VirtualDisplayManager, CapturePipeline, and InputAndAXEngine.
public final class HostSessionController: @unchecked Sendable {
    public static let autoFollowRemoteInputWindowSec: TimeInterval = WindowOrchestrator.autoFollowRemoteInputWindowSec
    public static let autoFollowMinHidIdleSec: TimeInterval = WindowOrchestrator.autoFollowMinHidIdleSec
    public static let autoFollowMinWindowWidth: CGFloat = WindowOrchestrator.autoFollowMinWindowWidth
    public static let autoFollowMinWindowHeight: CGFloat = WindowOrchestrator.autoFollowMinWindowHeight
    public static let unlockDisplayAwakeDurationSec: TimeInterval = 30.0
    public static let maxFileTransferBytes: UInt64 = 512 * 1024 * 1024 // 512 MiB hard ceiling
    public static let droppedVideoKeyframeCooldownSec: TimeInterval = 0.25
    /// Reserved `StillFrame (0x02)` `gop_id` for host-side loopback RFB lock-screen previews
    /// (distinct from `SNAPSHOT_GOP_ID = UInt32.max` and normal live video GOPs).
    public static let lockScreenStillGopId: UInt32 = UInt32.max - 1
    /// Bounded `SCStream` self-heal backoff delays after `startCapture()` failure or unexpected
    /// `stream(_:didStopWithError:)`. Attempts 1+2 (`0.25s + 0.50s = 0.75s`) fit inside the `1.5s`
    /// post-unlock transition watchdog so sleeping/proxy displays fall back to `CGVirtualDisplay`
    /// before the client sees a dead screen.
    public static let scStreamSelfHealDelaysSec: [TimeInterval] = [0.25, 0.50, 1.50]
    /// Active-session desktop/SecurePrompt/console polling cadence (zero idle timer when disconnected).
    public static let desktopStatePollIntervalMs: Int = 350

    private struct EffectiveCaptureStreamConfig: Equatable {
        let displayID: CGDirectDisplayID
        let width: UInt16
        let height: UInt16
        let codec: VelaVideoCodec
        let fps: Int
        let colorMode: VelaVideoColorMode
        let hideCursor: Bool
    }

    fileprivate final class CallbackBox: @unchecked Sendable {
        weak var owner: HostSessionController?
        init(_ owner: HostSessionController) { self.owner = owner }
    }

    private let serverHandleLock = NSLock()
    private var serverHandle: OpaquePointer?
    private var callbackBoxPtr: UnsafeMutableRawPointer?
    public let displayManager = VirtualDisplayManager()
    public let inputEngine: InputAndAXEngine
    public let p2pBridge = VelaP2PBridge()
    public let workspaceProfileStore: WorkspaceProfileStore
    public let windowOrchestrator = WindowOrchestrator()
    public let telemetry: SessionTelemetry
    public let clientMicReceiver = ClientMicReceiver()
    private let cursorTracker = CursorOverlayTracker()
    private let usbAdbWatcher = UsbAdbBridgeWatcher()
    private let networkMonitorLock = NSLock()
    private let networkMonitorQueue = DispatchQueue(label: "app.vela.host.netmonitor", qos: .utility)
    private var networkPathMonitor: NWPathMonitor?
    private var boundServerPort: UInt16 = 0
    private var lastPublishedDirectEndpointsJSON: String = ""
    private var capturePipeline: CapturePipeline?
    private var clipboardSync: ClipboardSyncManager?
    private var currentClientDeviceKey: String?
    private var restoredSavedWorkspaceProfile: Bool = false
    private var currentCodec: VelaVideoCodec = .hevc
    private var targetRefreshHz: UInt16 = 60
    private var displayPlacement: VelaDisplayPlacement = .corner
    private var requestedColorMode: VelaVideoColorMode = .auto
    private var clientSupportsHevc10Bit: Bool = false
    private var clientSupportsHevc444: Bool = false
    private var clientSupportsCursor: Bool = false
    private var sentProtocolExtCapsAck: Bool = false
    private var sentMediaCapsV2: Bool = false
    private var peerMediaFlags: UInt32 = 0
    private let workQueue = DispatchQueue(label: "app.vela.host.ctrl", qos: .userInitiated)
    private let inputFastQueue = DispatchQueue(label: "app.vela.host.input.fast", qos: .userInteractive)
    private let textInjectQueue = DispatchQueue(label: "app.vela.host.text.inject", qos: .userInteractive)
    private let fastControlQueue = DispatchQueue(label: "app.vela.host.ctrl.fast", qos: .userInteractive)
    private static let workQueueKey = DispatchSpecificKey<UInt8>()
    private static let fastControlQueueKey = DispatchSpecificKey<UInt8>()
    private static let inputFastQueueKey = DispatchSpecificKey<UInt8>()
    private static let textInjectQueueKey = DispatchSpecificKey<UInt8>()
    /// Serializes causal FIFO handoff when `.key` (e.g. Return/Enter) immediately follows an
    /// in-flight `.textCommit` on `textInjectQueue` without ever blocking `.key` behind `workQueue`.
    private let textOrderLock = NSLock()
    private var pendingTextChainCount: Int = 0
    private let audioSendLock = NSLock()
    private var outboundAudioSeq: UInt32 = 0
    private var droppedOutboundAudioFrames: UInt64 = 0
    private var lastAudioDropWarnUptime: TimeInterval = 0
    private var lastLoggedAbrMode: String = ""
    private var lastLoggedAbrPath: String = ""
    private var lastLoggedAbrKbps: UInt32 = 0
    private var lastLoggedAbrFps: UInt8 = 0
    private let lastTransportRttUsLock = OSAllocatedUnfairLock(initialState: UInt32(0))
    private var lastVideoSendErrWarnUptime: TimeInterval = 0
    private let audioRoutingLock = NSLock()
    private var desktopAudioRequestedByClient: Bool = true
    private var standaloneMicEnabled: Bool = false
    private let iconQueue = DispatchQueue(label: "app.vela.host.icons", qos: .utility)
    private let fileQueue = DispatchQueue(label: "app.vela.host.files", qos: .utility)
    private let displayBoundsLock = NSLock()
    private var cachedDisplayBounds: CGRect = .zero
    private var cachedDisplayID: CGDirectDisplayID = CGMainDisplayID()
    private var appActivationObserver: NSObjectProtocol?
    private var appLaunchObserver: NSObjectProtocol?
    private var screenLockedObserver: NSObjectProtocol?
    private var screenUnlockedObserver: NSObjectProtocol?
    private var screensDidSleepObserver: NSObjectProtocol?
    private var screensDidWakeObserver: NSObjectProtocol?
    private var systemDidWakeObserver: NSObjectProtocol?
    private var sessionDidResignActiveObserver: NSObjectProtocol?
    private var sessionDidBecomeActiveObserver: NSObjectProtocol?
    private var sessionGeneration: UInt64 = 0
    private var explicitDisconnectReceived = false
    private var lastAccessibilityWarnUptime: TimeInterval = 0
    private var isClientConnected = false
    private let screenNamesLock = NSLock()
    private var cachedScreenNames: [CGDirectDisplayID: String] = [:]
    private var cachedScreenVisibleQuartz: [CGDirectDisplayID: CGRect] = [:]
    private var screenParamsObserver: NSObjectProtocol?
    private struct EmergencyStopRuntimeState: Sendable {
        var inputBlocked: Bool = false
        var remoteSessionActive: Bool = false
        var isAgentSessionActive: Bool = false
        var isLocalInteractiveSessionActive: Bool = false
    }

    private let emergencyStopStateLock = OSAllocatedUnfairLock<EmergencyStopRuntimeState>(
        initialState: EmergencyStopRuntimeState()
    )
    private var lastObservedDisplayId: String?
    private var _activeDisplayTargetId: String = "virtual"
    private var activeDisplayTargetId: String {
        get { displayBoundsLock.withLock { _activeDisplayTargetId } }
        set { displayBoundsLock.withLock { _activeDisplayTargetId = newValue } }
    }
    private var desiredDisplayTarget: String = "virtual"
    private var activeDisplayID: CGDirectDisplayID = CGMainDisplayID()
    private var isVideoStreamPaused: Bool = false
    private var isCaptureWarmPaused: Bool = false
    private var warmPauseTeardownItem: DispatchWorkItem?
    private var clientFormFactor: String = ""
    private let axTreeEngine = AxTreeSnapshotEngine()
    private var requestedVirtualSpec: (width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation) = (1920, 1080, 2, .landscape)
    private var activeStreamTarget: (displayID: CGDirectDisplayID, width: UInt16, height: UInt16, codec: VelaVideoCodec)?
    private var activeDisplayScale: UInt8 = 2
    private var activeDisplayOrientation: VelaOrientation = .landscape
    private var lastStartedCaptureConfig: EffectiveCaptureStreamConfig?
    private var pendingLockedDisplaySpec: (width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation, codec: VelaVideoCodec)?
    private let desktopStateMachine = MacDesktopStateMachine()
    private let fastDesktopStateLock = OSAllocatedUnfairLock<VelaDesktopStateKind>(initialState: .interactive)
    private var peerExtensionVersion: UInt16 = 0
    private var peerSupportsDesktopStateV2: Bool = false
    private var peerSupportsDisplayGeometryV2: Bool = false
    private var transitioningWatchdogItem: DispatchWorkItem?
    private var desktopStatePollTimer: DispatchSourceTimer?
    private let desktopStatePollQueue = DispatchQueue(label: "app.vela.host.desktopstate.poll", qos: .utility)
    private let rfbBridgeLock = NSLock()
    private var rfbBridgeStorage: (any MacLoopbackRfbTransporting)?
    private let rfbButtonMaskLock = OSAllocatedUnfairLock<UInt8>(initialState: 0)
    private var rfbStillFrameSeq: UInt32 = 0
    private var rfbLazyDisconnectItem: DispatchWorkItem?
    private var scStreamSelfHealAttempt: Int = 0
    private var scStreamSelfHealWorkItem: DispatchWorkItem?
    private let sendVideoDropKeyframeLock = OSAllocatedUnfairLock<UInt64>(initialState: 0)
    internal var fileSha256ProviderForTest: (@Sendable (URL) throws -> String)?
    internal var onCaptureStartInvokedForTest: (@Sendable (Int) -> Void)?
    internal var onControlSentForTest: (@Sendable (Data) -> Void)?
    internal var onBinaryAssetSentForTest: (@Sendable (_ assetKind: UInt8, _ assetId: UInt64, _ flags: UInt16, _ payload: Data) -> Void)?
    internal var onStillSentForTest: (@Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ data: Data) -> Void)?
    internal var onAudioPcmSubmittedForTest: (@Sendable (_ ptsUs: UInt64, _ sampleRate: UInt32, _ channels: UInt8, _ samples: [Float], _ numFrames: Int) -> Void)?
    internal var onClientMediaTelemetryForTest: (@Sendable (_ telemetry: VelaClientMediaTelemetry, _ formattedLog: String) -> Void)?
    internal var systemSnapshotProviderForTest: (@Sendable (_ screenSharingAvailable: Bool, _ activeDisplayTargetId: String) -> MacDesktopSystemSnapshot)?
    internal var localHidIdleProviderForTest: (@Sendable () -> TimeInterval)?
    internal var screenSharingProbeForTest: (@Sendable () -> Bool)?
    internal var rfbBridgeFactoryForTest: (@Sendable () -> any MacLoopbackRfbTransporting)?
    internal var onVirtualDisplayTeardownForTest: (@Sendable () -> Void)?
    internal var onNormalUserInputInvokedForTest: (@Sendable (_ kind: String) -> Void)?
    internal var snapshotDisplayTargetResolverForTest: (@Sendable (_ displayId: String?) -> (displayID: CGDirectDisplayID, bounds: CGRect)?)?
    internal var onControlStreamFlushForTest: (@Sendable () -> Void)?
    internal var onTransportCloseForTest: (@Sendable () -> Void)?
    internal var permissionTierOverrideForTest: (@Sendable () -> VelaClientPermissionTier)?
    private var captureStartInvocationCount: Int = 0
    private var cachedScreenSharingAvailable: Bool = true
    private var lastLeftDownPoint: CGPoint?
    private var pendingWindowReturnItem: DispatchWorkItem?
    private var autoFollowWorkItem: DispatchWorkItem?
    private var antiSnatchWorkItems: [DispatchWorkItem] = []
    private let unlockAssertionLock = NSLock()
    private var unlockDisplayAssertionID: IOPMAssertionID = 0
    private var sessionDisplayAssertionID: IOPMAssertionID = 0
    private var sessionSystemAssertionID: IOPMAssertionID = 0
    private var unlockDisplayAssertionTimer: DispatchWorkItem?
    private var unlockAssertionGeneration: UInt64 = 0
    private var sessionResourceScope: SessionResourceScope?
    private var nextFileTransferId: UInt64 = 1 << 48 // Distinct from viewer and legacy IDs.
    private var incomingFiles: [UInt64: (filename: String, sizeBytes: UInt64, sha256Hex: String)] = [:]
    private var outgoingFiles: [UInt64: (url: URL, size: UInt64)] = [:]
    private var deliveries = FileDeliveryTracker()
    private let statusLock = NSLock()
    private let videoBackpressureLock = NSLock()
    private var lastVideoBackpressureIdrUptime: TimeInterval = 0
    private var videoBackpressureDroppedRefFrames: UInt64 = 0
    private var videoBackpressureDroppedDisposableFrames: UInt64 = 0
    private var _onStatusChange: (@Sendable (_ connectedClient: String?) -> Void)?
    private var _onFileTransferNotice: (@Sendable (_ message: String) -> Void)?
    private var _onAgentSessionChanged: (@Sendable (_ isAgent: Bool, _ tier: VelaClientPermissionTier, _ peerId: String?) -> Void)?
    private var _onLocalInteractiveSessionChanged: (@Sendable (_ active: Bool) -> Void)?
    private var _onLocalEmergencyStop: (@Sendable () -> Void)?
    private var _onGuideOverlay: (@Sendable (_ annotations: [VelaGuideAnnotation], _ clear: Bool, _ displayBoundsCG: CGRect) -> Void)?
    private var _protectedScreenRectsProvider: (@Sendable () -> [CGRect])?
    private var _autoReturnPulledWindows: Bool = true
    private var _clipboardSyncEnabled: Bool = true
    private var _pairingToken: String = ""

    /// Active single-use pairing token required for first-time mutual Ed25519 peer enrollment.
    /// Reads live from `vela-transport` with zero stale-cache fallback so expired or disabled
    /// tokens immediately clear displayed QR codes across macOS UI surfaces.
    public var pairingToken: String {
        guard let handle = currentServerHandle() else {
            statusLock.withLock { _pairingToken = "" }
            return ""
        }
        let live = Self.readPairingToken(handle: handle)
        statusLock.withLock { _pairingToken = live }
        return live
    }

    /// Number of persistently enrolled client certificates in `authorized_clients.json`.
    public var authorizedPeerCount: Int {
        guard let handle = currentServerHandle() else { return 0 }
        return Int(vela_server_authorized_peer_count(handle))
    }

    /// Live P2P endpoint ID advertised via `VelaP2PBridge` (empty when unavailable/disabled).
    public var p2pEndpointId: String {
        p2pBridge.currentEndpointId
    }

    /// Whether bi-directional clipboard sync is enabled while a client is connected (default `true`).
    public var clipboardSyncEnabled: Bool {
        get {
            statusLock.withLock { _clipboardSyncEnabled }
        }
        set {
            statusLock.withLock { _clipboardSyncEnabled = newValue }
            clipboardSync?.isEnabled = newValue
        }
    }

    /// Optional notice callback invoked on incoming/outgoing file transfer milestones.
    public var onFileTransferNotice: (@Sendable (_ message: String) -> Void)? {
        get { statusLock.withLock { _onFileTransferNotice } }
        set { statusLock.withLock { _onFileTransferNotice = newValue } }
    }

    /// Optional callback invoked when an AI agent session connects, changes tier, or disconnects.
    public var onAgentSessionChanged: (@Sendable (_ isAgent: Bool, _ tier: VelaClientPermissionTier, _ peerId: String?) -> Void)? {
        get { statusLock.withLock { _onAgentSessionChanged } }
        set { statusLock.withLock { _onAgentSessionChanged = newValue } }
    }

    /// Optional callback invoked when a local interactive/live host session starts or stops.
    public var onLocalInteractiveSessionChanged: (@Sendable (_ active: Bool) -> Void)? {
        get { statusLock.withLock { _onLocalInteractiveSessionChanged } }
        set { statusLock.withLock { _onLocalInteractiveSessionChanged = newValue } }
    }

    /// Optional synchronous callback invoked in `<5ms` during emergency stop to halt local
    /// interactive/live host actions or audio playback immediately.
    public var onLocalEmergencyStop: (@Sendable () -> Void)? {
        get { statusLock.withLock { _onLocalEmergencyStop } }
        set { statusLock.withLock { _onLocalEmergencyStop = newValue } }
    }

    /// Whether a remote AI agent session (`form_factor == "agent"`) is currently active.
    public var isAgentSessionActive: Bool {
        emergencyStopStateLock.withLock { $0.isAgentSessionActive }
    }

    /// Whether a local interactive/live host session is currently active.
    public var isLocalInteractiveSessionActive: Bool {
        emergencyStopStateLock.withLock { $0.isLocalInteractiveSessionActive }
    }

    /// True whenever Double-`Esc` emergency-stop monitoring should be mounted (either remote Agent
    /// OR local interactive/live host session is active; `false` when idle).
    public var shouldMonitorEmergencyStop: Bool {
        emergencyStopStateLock.withLock { $0.isAgentSessionActive || $0.isLocalInteractiveSessionActive }
    }

    /// Marks a local interactive/live host session active or inactive, updating emergency-stop
    /// monitoring scope without installing idle hooks when inactive.
    public func setLocalInteractiveSessionActive(_ active: Bool) {
        let changed: Bool = emergencyStopStateLock.withLock { state in
            let prev = state.isLocalInteractiveSessionActive
            state.isLocalInteractiveSessionActive = active
            if active {
                state.inputBlocked = false
            }
            return prev != active
        }
        if changed {
            onLocalInteractiveSessionChanged?(active)
        }
    }

    private func isEmergencyStopInputBlocked() -> Bool {
        emergencyStopStateLock.withLock { $0.inputBlocked }
    }

    private static func shouldDropControlDuringEmergencyStop(_ msg: IncomingControl) -> Bool {
        switch msg {
        case .hello, .disconnect:
            return false
        default:
            return true
        }
    }

    /// Optional callback invoked when a client sends read-only Guide overlay annotations (`GuideOverlay`).
    public var onGuideOverlay: (@Sendable (_ annotations: [VelaGuideAnnotation], _ clear: Bool, _ displayBoundsCG: CGRect) -> Void)? {
        get { statusLock.withLock { _onGuideOverlay } }
        set { statusLock.withLock { _onGuideOverlay = newValue } }
    }

    /// Helper encoding and sending `LiveSessionEvent (55)` to the connected QUIC client.
    public func sendLiveSessionEvent(eventJSON: String) {
        guard let payload = ProtocolCodec.liveSessionEventJSON(eventJSON: eventJSON) else { return }
        sendControl(payload)
    }

    public var currentActiveDisplayTargetId: String { activeDisplayTargetId }

    /// Switches the connected remote client display target (emitting `DisplayChanged` + `HostDisplaysUpdate`
    /// and hot-switching `CapturePipeline` when active).
    public func switchRemoteDisplayTarget(_ target: String) {
        if DispatchQueue.getSpecific(key: Self.workQueueKey) != nil {
            handleDisplayTargetControl(target)
        } else {
            workQueue.async { [weak self] in
                self?.handleDisplayTargetControl(target)
            }
        }
    }

    /// Thread-safe provider returning protected Vela HUD rectangles in Quartz global coordinates
    /// (origin top-left of main display). Pointer clicks landing inside any protected rect are blocked cleanly.
    public var protectedScreenRectsProvider: (@Sendable () -> [CGRect])? {
        get { statusLock.withLock { _protectedScreenRectsProvider } }
        set { statusLock.withLock { _protectedScreenRectsProvider = newValue } }
    }

    /// Pure testable check returning `true` when `point` (Quartz global points) lands inside any
    /// non-empty protected Vela HUD rectangle.
    public static func isPointProtected(_ point: CGPoint, protectedRects: [CGRect]) -> Bool {
        for rect in protectedRects where !rect.isNull && !rect.isEmpty && rect.width > 0 && rect.height > 0 {
            if rect.contains(point) {
                return true
            }
        }
        return false
    }

    /// Resolves Quartz global bounds for `"primary"`, `"physical:<id>"`, or `"virtual"` (falling back to active bounds).
    public func displayBoundsCG(for targetId: String?) -> CGRect {
        resolveSnapshotDisplayTarget(targetId)?.bounds ?? snapshotDisplayBounds()
    }

    /// Single host-level pointer button injection entry point enforcing Vela HUD self-click immunity
    /// before delegating to `inputEngine.dispatchPointerButton`.
    @discardableResult
    public func handlePointerButton(
        xNorm: Double,
        yNorm: Double,
        button: VelaMouseButton,
        down: Bool,
        useCurrentPos: Bool,
        displayBounds: CGRect,
        forceBorrow: Bool = false,
        onAsyncSemanticResult: (@Sendable (_ succeeded: Bool) -> Void)? = nil
    ) -> InputAndAXEngine.PointerButtonDispatchResult {
        let pt = useCurrentPos
            ? inputEngine.currentVirtualCursorPoint(in: displayBounds)
            : inputEngine.mapNormalized(xNorm, yNorm, in: displayBounds)
        if let rects = protectedScreenRectsProvider?(), Self.isPointProtected(pt, protectedRects: rects) {
            print("[safety] Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
            VelaDiagnosticLog.log("safety", level: "WARN", "Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
            return .blockedByProtectedHud
        }
        return inputEngine.dispatchPointerButton(
            xNorm: xNorm,
            yNorm: yNorm,
            button: button,
            down: down,
            useCurrentPos: useCurrentPos,
            displayBounds: displayBounds,
            forceBorrow: forceBorrow,
            onAsyncSemanticResult: onAsyncSemanticResult
        )
    }

    /// Checks whether a normalized coordinate lands inside a protected Vela HUD rect without posting input.
    public func isNormalizedPointProtected(xNorm: Double, yNorm: Double, displayBounds: CGRect) -> Bool {
        let pt = inputEngine.mapNormalized(xNorm, yNorm, in: displayBounds)
        guard let rects = protectedScreenRectsProvider?() else { return false }
        return Self.isPointProtected(pt, protectedRects: rects)
    }

    /// Host-level semantic tap enforcing Vela HUD self-click immunity before dispatching `AXPress`.
    @discardableResult
    public func handleSemanticTap(
        xNorm: Double,
        yNorm: Double,
        displayBounds: CGRect,
        onResult: (@Sendable (_ succeeded: Bool) -> Void)? = nil
    ) -> InputAndAXEngine.PointerButtonDispatchResult {
        let pt = inputEngine.mapNormalized(xNorm, yNorm, in: displayBounds)
        if let rects = protectedScreenRectsProvider?(), Self.isPointProtected(pt, protectedRects: rects) {
            print("[safety] Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
            VelaDiagnosticLog.log("safety", level: "WARN", "Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
            return .blockedByProtectedHud
        }
        inputEngine.trySemanticPressAsync(at: pt) { succeeded in
            onResult?(succeeded)
        }
        return .deferredSemanticPress
    }

    private func processPointerButtonControl(
        x: Double,
        y: Double,
        button btn: VelaMouseButton,
        down: Bool,
        useCurrentPos useCur: Bool,
        bounds: CGRect,
        dispatchWorkToWorkQueue: Bool
    ) {
        if down && !inputEngine.isAccessibilityTrusted() {
            let now = ProcessInfo.processInfo.systemUptime
            if now - lastAccessibilityWarnUptime >= 3.0 {
                lastAccessibilityWarnUptime = now
                print("[vela-host] Warning: Accessibility permission not granted; CGEvent clicks will be dropped by macOS")
                if let notice = ProtocolCodec.focusRequiredNotice(
                    reason: "Mac 缺少辅助功能权限：请在系统设置 → 隐私与安全性 → 辅助功能 中重新勾选 Vela Host",
                    xNorm: -1.0,
                    yNorm: -1.0
                ) {
                    sendControl(notice)
                }
            }
            return
        }
        if down {
            if dispatchWorkToWorkQueue {
                workQueue.async { [weak self] in
                    self?.baselineKnownWindowsIfRemoteWasIdle()
                }
            } else {
                baselineKnownWindowsIfRemoteWasIdle()
            }
        }
        let targetNorm = useCur ? inputEngine.currentVirtualCursorNormalized(in: bounds) : (xNorm: x, yNorm: y)
        let dispatchOutcome = handlePointerButton(
            xNorm: x,
            yNorm: y,
            button: btn,
            down: down,
            useCurrentPos: useCur,
            displayBounds: bounds,
            forceBorrow: false,
            onAsyncSemanticResult: { [weak self] succeeded in
                guard let self else { return }
                if succeeded {
                    self.workQueue.async { [weak self] in
                        self?.recordRemoteInput(scheduleAutoFollow: true)
                    }
                } else if let notice = ProtocolCodec.focusRequiredNotice(
                    reason: "Mac 物理键鼠活跃中，点此临时借用焦点",
                    xNorm: targetNorm.xNorm,
                    yNorm: targetNorm.yNorm
                ) {
                    self.sendControl(notice)
                }
            }
        )
        switch dispatchOutcome {
        case .blockedByProtectedHud:
            if btn == .left {
                lastLeftDownPoint = nil
            }
        case .deferredSemanticPress:
            lastLeftDownPoint = nil
        case .rejectedByActiveHid:
            if down {
                if let notice = ProtocolCodec.focusRequiredNotice(
                    reason: "Mac 物理键鼠活跃中，点此临时借用焦点",
                    xNorm: targetNorm.xNorm,
                    yNorm: targetNorm.yNorm
                ) {
                    sendControl(notice)
                }
            } else if !down && btn == .left {
                lastLeftDownPoint = nil
            }
        case .handled:
            cursorTracker.notifyPointerMoved()
            let pt = useCur
                ? inputEngine.currentVirtualCursorPoint(in: bounds)
                : inputEngine.mapNormalized(x, y, in: bounds)
            var probeAfterRelease: (pt: CGPoint, fallbackY: Double)? = nil
            if btn == .left {
                if down {
                    lastLeftDownPoint = pt
                } else {
                    let draggedDistance: CGFloat
                    if let downPt = lastLeftDownPoint {
                        draggedDistance = hypot(pt.x - downPt.x, pt.y - downPt.y)
                    } else {
                        draggedDistance = 0
                    }
                    lastLeftDownPoint = nil
                    if draggedDistance <= 8.0 {
                        let fallbackY = useCur ? inputEngine.currentCursorYNorm(in: bounds) : y
                        probeAfterRelease = (pt, fallbackY)
                    }
                }
            }
            if dispatchWorkToWorkQueue {
                let probeSnapshot = probeAfterRelease
                workQueue.async { [weak self] in
                    guard let self else { return }
                    self.recordRemoteInput(scheduleAutoFollow: !down)
                    if let probe = probeSnapshot {
                        self.scheduleEditableFocusProbe(clickPoint: probe.pt, fallbackYNorm: probe.fallbackY, displayBounds: bounds)
                    }
                }
            } else {
                recordRemoteInput(scheduleAutoFollow: !down)
                if let probe = probeAfterRelease {
                    scheduleEditableFocusProbe(clickPoint: probe.pt, fallbackYNorm: probe.fallbackY, displayBounds: bounds)
                }
            }
        }
    }

    private func processConfirmFocusBorrowControl(
        x: Double,
        y: Double,
        button btn: VelaMouseButton,
        bounds: CGRect,
        dispatchWorkToWorkQueue: Bool
    ) {
        if dispatchWorkToWorkQueue {
            workQueue.async { [weak self] in
                self?.baselineKnownWindowsIfRemoteWasIdle()
            }
        } else {
            baselineKnownWindowsIfRemoteWasIdle()
        }
        let downOutcome = handlePointerButton(
            xNorm: x, yNorm: y, button: btn, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: true
        )
        guard downOutcome != .blockedByProtectedHud else { return }
        _ = handlePointerButton(
            xNorm: x, yNorm: y, button: btn, down: false, useCurrentPos: false, displayBounds: bounds, forceBorrow: true
        )
        let clickPt = (btn == .left) ? inputEngine.mapNormalized(x, y, in: bounds) : nil
        if dispatchWorkToWorkQueue {
            workQueue.async { [weak self] in
                guard let self else { return }
                self.recordRemoteInput(scheduleAutoFollow: true)
                if let clickPt {
                    self.scheduleEditableFocusProbe(clickPoint: clickPt, fallbackYNorm: y, displayBounds: bounds)
                }
            }
        } else {
            recordRemoteInput(scheduleAutoFollow: true)
            if let clickPt {
                scheduleEditableFocusProbe(clickPoint: clickPt, fallbackYNorm: y, displayBounds: bounds)
            }
        }
    }

    /// Returns the verified `peer_id` of the currently active session, if enrolled.
    public func activeClientPeerId() -> String? {
        guard let handle = currentServerHandle() else { return nil }
        var buf = [CChar](repeating: 0, count: 160)
        let n = vela_server_active_client_peer_id(handle, &buf, buf.count)
        guard n > 0 else { return nil }
        let len = min(n, buf.count - 1)
        let bytes = buf.prefix(len).map { UInt8(bitPattern: $0) }
        let s = String(decoding: bytes, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return s.isEmpty ? nil : s
    }

    /// Live host-enforced permission tier for the currently connected client.
    public func currentActiveClientPermissionTier() -> VelaClientPermissionTier {
        activeClientPermissionTier()
    }

    /// Live-updates the persisted permission tier for the currently connected peer without reconnecting.
    @discardableResult
    public func setActiveClientPermissionTier(_ tier: VelaClientPermissionTier) -> Bool {
        guard let handle = currentServerHandle(), let peerId = activeClientPeerId() else {
            return false
        }
        // Serialize a live downgrade with final file commits on this same queue.
        return workQueue.sync {
            guard peerId == activeClientPeerId(),
                  peerId.withCString({ vela_server_set_peer_permission_tier(handle, $0, tier.rawValue) })
            else { return false }
            if tier == .observeOnly {
                for (id, file) in incomingFiles {
                    if let denied = ProtocolCodec.fileProgress(
                        transferId: id, bytesDone: 0, totalBytes: file.sizeBytes, done: true, error: "TIER_DENIED"
                    ) {
                        sendControl(denied)
                    }
                }
                incomingFiles.removeAll()
            }
            onAgentSessionChanged?(clientFormFactor == "agent", tier, peerId)
            return true
        }
    }

    /// Whether pulled windows automatically return to physical displays when the Android client disconnects.
    public var autoReturnPulledWindows: Bool {
        get {
            statusLock.lock()
            defer { statusLock.unlock() }
            return _autoReturnPulledWindows
        }
        set {
            statusLock.lock()
            _autoReturnPulledWindows = newValue
            statusLock.unlock()
        }
    }

    /// Optional status callback invoked immediately on client connect (`remote`) and disconnect (`nil`).
    public var onStatusChange: (@Sendable (_ connectedClient: String?) -> Void)? {
        get {
            statusLock.lock()
            defer { statusLock.unlock() }
            return _onStatusChange
        }
        set {
            statusLock.lock()
            _onStatusChange = newValue
            statusLock.unlock()
        }
    }

    public init(
        workspaceProfileStore: WorkspaceProfileStore = WorkspaceProfileStore(),
        telemetry: SessionTelemetry? = nil,
        environment: [String: String] = ProcessInfo.processInfo.environment,
        inputEngine: InputAndAXEngine = InputAndAXEngine()
    ) {
        let resolvedTelemetry = telemetry ?? SessionTelemetry(
            enabled: SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: environment)
        )
        resolvedTelemetry.setTargetRefreshHz(60)
        self.workspaceProfileStore = workspaceProfileStore
        self.inputEngine = inputEngine
        self.telemetry = resolvedTelemetry
        self.workQueue.setSpecific(key: Self.workQueueKey, value: 1)
        self.fastControlQueue.setSpecific(key: Self.fastControlQueueKey, value: 1)
        self.inputFastQueue.setSpecific(key: Self.inputFastQueueKey, value: 1)
        self.textInjectQueue.setSpecific(key: Self.textInjectQueueKey, value: 1)
        self.capturePipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideoBuffer: { [weak self] gopId, frameId, ptsUs, w, h, codec, flags, annexB in
                self?.sendVideoBuffer(gopId: gopId, frameId: frameId, ptsUs: ptsUs, width: w, height: h, codec: codec, flags: flags, annexB: annexB)
            },
            onStill: { [weak self] gopId, frameId, w, h, fmt, payload in
                self?.sendStill(gopId: gopId, frameId: frameId, width: w, height: h, format: fmt, data: payload)
            },
            onAudioPcm: { [weak self] ptsUs, sampleRate, channels, pcmF32, numFrames in
                self?.submitAudioPcmF32(ptsUs: ptsUs, sampleRate: sampleRate, channels: channels, pcmF32: pcmF32, numFrames: numFrames)
            }
        ), telemetry: resolvedTelemetry)
        self.capturePipeline?.onObservedDimensionMismatch = { [weak self] displayID, observedWidth, observedHeight in
            self?.workQueue.async { [weak self] in
                self?.handleObservedCaptureDimensionMismatch(
                    displayID: displayID,
                    observedWidth: observedWidth,
                    observedHeight: observedHeight
                )
            }
        }
        self.capturePipeline?.onStreamStoppedWithError = { [weak self] displayID, nsError in
            self?.workQueue.async { [weak self] in
                self?.handleCaptureStreamStoppedWithError(displayID: displayID, error: nsError)
            }
        }
        self.capturePipeline?.pacerQueueDelayMsProvider = { [weak self] in
            guard let h = self?.currentServerHandle() else { return 0 }
            return vela_server_video_queue_delay_ms(h)
        }
        self.clipboardSync = ClipboardSyncManager(enabled: true) { [weak self] payload in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                guard let self,
                      self.isClientConnected,
                      MacDesktopStateMachine.allowsPasteboardAccess(self.currentDesktopState) else { return }
                switch payload {
                case let .text(text, _):
                    if let data = ProtocolCodec.clipboardPush(text: text) {
                        self.sendControl(data)
                    }
                case let .image(mime, dataBase64, contentHash):
                    self.sendOutboundClipboardImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash)
                }
            }
        }
        self.sessionResourceScope = SessionResourceScope(
            hooks: SessionResourceHooks(
                acquireDisplayAssertion: { [weak self] in
                    self?.holdSessionDisplayAwakeAssertion()
                },
                releaseDisplayAssertion: { [weak self] in
                    self?.releaseSessionDisplayAwakeAssertion()
                },
                syncCursorTracker: { [weak self] in
                    self?.syncCursorTrackerState()
                },
                stopCursorTracker: { [weak self] in
                    self?.cursorTracker.stop()
                },
                startClipboardSync: { [weak self] in
                    self?.clipboardSync?.startMonitoring()
                },
                stopClipboardSync: { [weak self] in
                    self?.clipboardSync?.stopMonitoring()
                }
            )
        )
    }

    deinit {
        // NEVER call `stop()` or form `[weak self]` inside `deinit` (forming a weak reference
        // during deallocation triggers a fatal Swift runtime trap). Tear down owned handles,
        // timers, observers, capture, display, and CallbackBox directly using owned values.
        let (unlockIdToRelease, sessionIdToRelease, systemIdToRelease): (IOPMAssertionID, IOPMAssertionID, IOPMAssertionID) = unlockAssertionLock.withLock {
            unlockDisplayAssertionTimer?.cancel()
            unlockDisplayAssertionTimer = nil
            let uid = unlockDisplayAssertionID
            let sid = sessionDisplayAssertionID
            let sysId = sessionSystemAssertionID
            unlockDisplayAssertionID = 0
            sessionDisplayAssertionID = 0
            sessionSystemAssertionID = 0
            return (uid, sid, sysId)
        }
        if unlockIdToRelease != 0 {
            IOPMAssertionRelease(unlockIdToRelease)
        }
        if sessionIdToRelease != 0 {
            IOPMAssertionRelease(sessionIdToRelease)
        }
        if systemIdToRelease != 0 {
            IOPMAssertionRelease(systemIdToRelease)
        }
        transitioningWatchdogItem?.cancel()
        scStreamSelfHealWorkItem?.cancel()
        rfbLazyDisconnectItem?.cancel()
        desktopStatePollTimer?.setEventHandler {}
        desktopStatePollTimer?.cancel()
        desktopStatePollTimer = nil
        let rfbToClose: (any MacLoopbackRfbTransporting)? = rfbBridgeLock.withLock {
            let b = rfbBridgeStorage
            rfbBridgeStorage = nil
            return b
        }
        rfbToClose?.disconnect()
        autoFollowWorkItem?.cancel()
        pendingWindowReturnItem?.cancel()
        warmPauseTeardownItem?.cancel()
        for item in antiSnatchWorkItems { item.cancel() }
        antiSnatchWorkItems.removeAll()
        usbAdbWatcher.stop()
        let monitorToCancel: NWPathMonitor? = networkMonitorLock.withLock {
            let m = networkPathMonitor
            networkPathMonitor = nil
            boundServerPort = 0
            lastPublishedDirectEndpointsJSON = ""
            return m
        }
        monitorToCancel?.cancel()
        cursorTracker.stop()
        clipboardSync?.stopMonitoring()

        let wsCenter = NSWorkspace.shared.notificationCenter
        if let obs = appActivationObserver { wsCenter.removeObserver(obs) }
        if let obs = appLaunchObserver { wsCenter.removeObserver(obs) }
        if let obs = screensDidSleepObserver { wsCenter.removeObserver(obs) }
        if let obs = screensDidWakeObserver { wsCenter.removeObserver(obs) }
        if let obs = systemDidWakeObserver { wsCenter.removeObserver(obs) }
        if let obs = sessionDidResignActiveObserver { wsCenter.removeObserver(obs) }
        if let obs = sessionDidBecomeActiveObserver { wsCenter.removeObserver(obs) }
        let dnc = DistributedNotificationCenter.default()
        if let obs = screenLockedObserver { dnc.removeObserver(obs) }
        if let obs = screenUnlockedObserver { dnc.removeObserver(obs) }
        if let obs = screenParamsObserver { NotificationCenter.default.removeObserver(obs) }

        if let pipe = capturePipeline {
            let stopTask = pipe.enqueueStop()
            let sem = DispatchSemaphore(value: 0)
            Task {
                await stopTask.value
                sem.signal()
            }
            _ = sem.wait(timeout: .now() + 2.0)
        }
        let virtualBoundsForDeinit = displayManager.displayID.map { CGDisplayBounds($0) }
        inputEngine.returnAllPulledWindows(virtualBounds: virtualBoundsForDeinit, synchronous: true)
        inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsForDeinit)
        displayManager.teardownNow()
        workspaceProfileStore.flush()

        let (handleToStop, boxPtrToRelease): (OpaquePointer?, UnsafeMutableRawPointer?) = serverHandleLock.withLock {
            let h = serverHandle
            let p = callbackBoxPtr
            serverHandle = nil
            callbackBoxPtr = nil
            return (h, p)
        }
        if DispatchQueue.getSpecific(key: Self.fastControlQueueKey) == nil {
            fastControlQueue.sync {}
        }
        if DispatchQueue.getSpecific(key: Self.textInjectQueueKey) == nil {
            textInjectQueue.sync {}
        }
        if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) == nil {
            inputFastQueue.sync {}
        }
        if let h = handleToStop {
            vela_server_stop(h)
        }
        if let ptr = boxPtrToRelease {
            Unmanaged<CallbackBox>.fromOpaque(ptr).release()
        }
    }

    internal func currentServerHandle() -> OpaquePointer? {
        serverHandleLock.withLock { serverHandle }
    }

    private func currentActiveDisplayBounds() -> CGRect {
        if activeDisplayTargetId == "virtual", let vd = displayManager.displayID {
            let b = CGDisplayBounds(vd)
            if b.width > 1 && b.height > 1 { return b }
        }
        let b = CGDisplayBounds(activeDisplayID)
        if b.width > 1 && b.height > 1 { return b }
        return CGDisplayBounds(CGMainDisplayID())
    }

    private func currentActiveDisplayID() -> CGDirectDisplayID {
        if activeDisplayTargetId == "virtual", let vd = displayManager.displayID {
            return vd
        }
        if activeDisplayID != kCGNullDirectDisplay {
            return activeDisplayID
        }
        return CGMainDisplayID()
    }

    private func updateCachedDisplayBounds(_ bounds: CGRect? = nil, displayID: CGDirectDisplayID? = nil) {
        let resolvedBounds = bounds ?? currentActiveDisplayBounds()
        let resolvedDisplayID = displayID ?? currentActiveDisplayID()
        displayBoundsLock.withLock {
            cachedDisplayBounds = resolvedBounds
            cachedDisplayID = resolvedDisplayID
        }
    }

    private func snapshotDisplayTarget() -> (displayID: CGDirectDisplayID, bounds: CGRect) {
        let snap: (CGDirectDisplayID, CGRect) = displayBoundsLock.withLock { (cachedDisplayID, cachedDisplayBounds) }
        if snap.1.width > 1 && snap.1.height > 1 {
            return snap
        }
        let freshBounds = currentActiveDisplayBounds()
        let freshID = currentActiveDisplayID()
        displayBoundsLock.withLock {
            cachedDisplayBounds = freshBounds
            cachedDisplayID = freshID
        }
        return (freshID, freshBounds)
    }

    private func snapshotDisplayBounds() -> CGRect {
        snapshotDisplayTarget().bounds
    }

    /// Returns a lightweight, zero-shell build identity string (`<version> (<build>)`) read from
    /// `Info.plist` (`CFBundleShortVersionString` / `CFBundleVersion`, plus optional commit key)
    /// for startup self-verification logging without spawning any subprocesses.
    public static func buildVersionSummary(bundle: Bundle = .main) -> String {
        let info = bundle.infoDictionary
        let rawVersion = (info?["CFBundleShortVersionString"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let version = (rawVersion?.isEmpty == false)
            ? rawVersion!
            : VelaUpdater.currentAppVersion(bundle: bundle)
        let rawBuild = (info?["CFBundleVersion"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let build = (rawBuild?.isEmpty == false)
            ? rawBuild!
            : VelaUpdater.currentAppBuild(bundle: bundle)
        let rawCommit = (info?["VelaGitCommit"] as? String ?? info?["GitCommit"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if let commit = rawCommit, !commit.isEmpty {
            return "\(version) (\(build), \(commit.prefix(12)))"
        }
        return "\(version) (\(build))"
    }

    @discardableResult
    internal func applySessionResourceState(
        _ next: SessionResourceState,
        reason: String
    ) -> SessionResourceState {
        if next == .inactive {
            inputEngine.releaseSessionManualAccessibility()
        }
        return sessionResourceScope?.apply(next, reason: reason) ?? .inactive
    }

    internal var sessionResourceState: SessionResourceState {
        sessionResourceScope?.state ?? .inactive
    }

    /// Computes host Ping->Pong processing latency in microseconds from monotonic uptime timestamps.
    public static func computePingProcessingUs(arrivedNs: UInt64, respondedNs: UInt64) -> UInt32 {
        guard respondedNs >= arrivedNs else { return 1 }
        let elapsedUs = (respondedNs - arrivedNs) / 1_000
        return UInt32(min(UInt64(UInt32.max), max(1, elapsedUs)))
    }

    public func start(
        bindAddr: String = "0.0.0.0:47890",
        certDir: String,
        enableP2P: Bool = true,
        customRelayURL: String = ""
    ) -> (port: UInt16, fingerprint: String)? {
        // Always stop any existing server handle before starting a replacement so prior handles
        // and callback boxes can never leak.
        if serverHandleLock.withLock({ serverHandle != nil }) {
            stop()
        }
        let box = CallbackBox(self)
        let boxPtr = Unmanaged.passRetained(box).toOpaque()
        let config = VelaServerStartConfig(
            bindAddr: bindAddr,
            certDir: certDir,
            enableP2P: enableP2P,
            customRelayURL: customRelayURL
        )
        guard let handle = p2pBridge.startServerEx(
            config: config,
            callback: hostEventTrampoline,
            userdata: boxPtr
        ) else {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            VelaDiagnosticLog.log("host", level: "ERROR", "Host server failed to start (bindAddr=\(bindAddr), enableP2P=\(enableP2P))")
            return nil
        }
        let displaced: (OpaquePointer?, UnsafeMutableRawPointer?) = serverHandleLock.withLock {
            let old = (self.serverHandle, self.callbackBoxPtr)
            self.serverHandle = handle
            self.callbackBoxPtr = boxPtr
            return old
        }
        if let oldHandle = displaced.0 {
            vela_server_stop(oldHandle)
        }
        if let oldBoxPtr = displaced.1 {
            Unmanaged<CallbackBox>.fromOpaque(oldBoxPtr).release()
        }
        let initialToken = Self.readPairingToken(handle: handle)
        statusLock.withLock { _pairingToken = initialToken }
        updateCachedDisplayBounds()
        _ = p2pBridge.setFileDownloadDir(handle: handle, directory: VelaP2PBridge.defaultDownloadDirectoryURL.path)
        _ = p2pBridge.p2pEndpointId(handle: handle)
        installAppActivationObserver()
        installScreenLockObservers()
        installScreenParamsObserver()
        refreshScreenNamesCacheAsync()
        usbAdbWatcher.start()
        refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration: nil, locked: false)

        var fpBuf = [CChar](repeating: 0, count: 128)
        let fpLen = vela_server_fingerprint(handle, &fpBuf, fpBuf.count)
        let fp = String(decoding: fpBuf.prefix(fpLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        let port = vela_server_port(handle)
        networkMonitorLock.withLock {
            self.boundServerPort = port
            self.lastPublishedDirectEndpointsJSON = ""
        }
        publishCurrentDirectEndpoints(force: true)
        installNetworkPathMonitor()
        let buildInfo = Self.buildVersionSummary()
        VelaDiagnosticLog.log("host", "Host started on port=\(port) enableP2P=\(enableP2P) build=\(buildInfo)")
        return (port, fp)
    }

    private func installNetworkPathMonitor() {
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] _ in
            self?.publishCurrentDirectEndpoints(force: false)
        }
        let prior: NWPathMonitor? = networkMonitorLock.withLock {
            let old = networkPathMonitor
            networkPathMonitor = monitor
            return old
        }
        prior?.cancel()
        monitor.start(queue: networkMonitorQueue)
    }

    private func removeNetworkPathMonitor() {
        let prior: NWPathMonitor? = networkMonitorLock.withLock {
            let old = networkPathMonitor
            networkPathMonitor = nil
            boundServerPort = 0
            lastPublishedDirectEndpointsJSON = ""
            return old
        }
        prior?.cancel()
    }

    /// Refreshes and publishes live host LAN IPv4, Tailscale IP, and global IPv6 endpoints
    /// to Rust `vela_server_set_direct_endpoints` on server start and whenever `NWPathMonitor` fires.
    @discardableResult
    internal func publishCurrentDirectEndpoints(
        force: Bool = false,
        detectedIPv4s: (lan: String, tailscale: String)? = nil,
        detectedGlobalIPv6s: [String]? = nil,
        overridePort: UInt16? = nil
    ) -> Bool {
        let handle = currentServerHandle()
        let port: UInt16 = overridePort ?? networkMonitorLock.withLock { boundServerPort }
        guard port > 0 else { return false }
        let hasOverride = p2pBridge.setDirectEndpointsOverrideForTest != nil
        guard handle != nil || hasOverride else { return false }

        let ipv4s = detectedIPv4s ?? VelaPairingInfo.detectLocalIPv4s()
        let ipv6s = detectedGlobalIPv6s ?? VelaPairingInfo.detectLocalGlobalIPv6s()
        let json = VelaP2PBridge.encodeDirectEndpointsJSON(
            lanIpv4: ipv4s.lan,
            tailscaleIp: ipv4s.tailscale,
            globalIpv6s: ipv6s,
            port: port
        )

        let shouldPublish: Bool = networkMonitorLock.withLock {
            if !force && json == lastPublishedDirectEndpointsJSON {
                return false
            }
            lastPublishedDirectEndpointsJSON = json
            return true
        }
        guard shouldPublish else { return false }

        let ok = p2pBridge.setDirectEndpoints(handle: handle, json: json)
        VelaDiagnosticLog.log(
            "host",
            "Published direct endpoints lan=\(ipv4s.lan) ts=\(ipv4s.tailscale) ipv6=\(ipv6s.joined(separator: ",")) port=\(port) ok=\(ok)"
        )
        return ok
    }

    private static func readPairingToken(handle: OpaquePointer) -> String {
        var buf = [CChar](repeating: 0, count: 128)
        let n = vela_server_pairing_token(handle, &buf, buf.count)
        guard n > 0 else { return "" }
        return String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }

    /// Rotates the server's active pairing token to a fresh CSPRNG secret without revoking
    /// already-enrolled peers in `authorized_clients.json`.
    @discardableResult
    public func rotatePairingToken() -> String? {
        guard let handle = currentServerHandle() else {
            statusLock.withLock { _pairingToken = "" }
            return nil
        }
        var buf = [CChar](repeating: 0, count: 128)
        let n = vela_server_rotate_pairing_token(handle, &buf, buf.count)
        guard n > 0 else {
            statusLock.withLock { _pairingToken = "" }
            return nil
        }
        let rotated = String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        statusLock.withLock { _pairingToken = rotated }
        return rotated
    }

    /// Emergency credential reset: revokes ALL persistently enrolled peers in `authorized_clients.json`,
    /// disconnects any active session immediately, and rotates the host pairing token.
    @discardableResult
    public func revokeAllAuthorizedPeers() -> String? {
        guard let handle = currentServerHandle() else {
            statusLock.withLock { _pairingToken = "" }
            return nil
        }
        var buf = [CChar](repeating: 0, count: 128)
        let n = vela_server_revoke_all_peers(handle, &buf, buf.count)
        guard n > 0 else {
            statusLock.withLock { _pairingToken = "" }
            return nil
        }
        let rotated = String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        statusLock.withLock { _pairingToken = rotated }
        return rotated
    }

    /// Computes SHA-256 on a background queue, emits `FileOffer`, and invokes `VelaP2PBridge.sendFile`.
    public func sendFileToClient(
        url: URL,
        completion: @escaping @Sendable (Result<UInt64, Error>) -> Void
    ) {
        let generation = DispatchQueue.getSpecific(key: Self.workQueueKey) != nil
            ? sessionGeneration : workQueue.sync { sessionGeneration }
        fileQueue.async { [weak self] in
            guard let self else { return }
            do {
                let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
                let sizeBytes = (attrs[.size] as? NSNumber)?.uint64Value ?? 0
                guard sizeBytes > 0 else {
                    throw NSError(
                        domain: "VelaFileTransfer",
                        code: 1,
                        userInfo: [NSLocalizedDescriptionKey: "无法发送空文件"]
                    )
                }
                guard sizeBytes <= Self.maxFileTransferBytes else {
                    throw NSError(
                        domain: "VelaFileTransfer",
                        code: 4,
                        userInfo: [NSLocalizedDescriptionKey: "文件超过 512 MiB 传输上限"]
                    )
                }
                let sha256Provider = self.fileSha256ProviderForTest ?? VelaUpdater.sha256Hex(of:)
                let sha256Hex = try sha256Provider(url)
                let safeFilename = ProtocolCodec.sanitizeFilename(url.lastPathComponent)

                self.workQueue.async { [weak self] in
                    guard let self else { return }
                    guard self.sessionGeneration == generation, self.isClientConnected, self.currentServerHandle() != nil else {
                        completion(.failure(NSError(
                            domain: "VelaFileTransfer",
                            code: 2,
                            userInfo: [NSLocalizedDescriptionKey: "当前未连接客户端"]
                        )))
                        return
                    }
                    let transferId = self.nextFileTransferId
                    self.nextFileTransferId &+= 1
                    self.outgoingFiles[transferId] = (url, sizeBytes)

                    if let offer = ProtocolCodec.fileOffer(
                        transferId: transferId,
                        filename: safeFilename,
                        sizeBytes: sizeBytes,
                        sha256Hex: sha256Hex
                    ), self.sendControl(offer) {
                        print("[vela-file] Sent FileOffer #\(transferId): \(safeFilename) (\(sizeBytes) bytes, sha256=\(sha256Hex.prefix(12))); awaiting peer acceptance")
                        completion(.success(transferId))
                    } else {
                        self.outgoingFiles.removeValue(forKey: transferId)
                        completion(.failure(NSError(
                            domain: "VelaFileTransfer",
                            code: 3,
                            userInfo: [NSLocalizedDescriptionKey: "无法发送文件请求"]
                        )))
                    }
                }
            } catch {
                completion(.failure(error))
            }
        }
    }

    /// Programmatically enables or disables opt-in host diagnostic telemetry (zero overhead when disabled).
    public func setDiagnosticsEnabled(_ enabled: Bool) {
        telemetry.isEnabled = enabled
        if enabled {
            workQueue.async { [weak self] in
                guard let self else { return }
                self.telemetry.setTargetRefreshHz(self.targetRefreshHz)
            }
        }
    }

    /// Exports a redacted, zero-PII JSON snapshot of opt-in diagnostic telemetry.
    public func exportDiagnosticJSON(prettyPrinted: Bool = true) throws -> Data {
        try telemetry.exportDiagnosticJSON(prettyPrinted: prettyPrinted)
    }

    /// Executes the bounded (`<50ms`) Double-`Esc` emergency stop sequence across both remote Agent
    /// and local interactive/live host sessions:
    /// (a) `<5ms` synchronously latches the input-drop fence, clears local guide/HUD overlay, halts
    ///     local interactive actions, releases held keys/buttons, and resets cached AX tokens;
    /// (b) if a remote session is active, enqueues `ControlMessage::AgentError(code="EMERGENCY_STOP")`
    ///     onto Stream 0 FIRST, flushes the Stream 0 control buffer, and then sends `Disconnect` to
    ///     close the QUIC connection cleanly while heavy session cleanup runs off-path.
    @discardableResult
    public func emergencyStopSession(
        reason: String = EmergencyStopProtocol.defaultMessage
    ) -> EmergencyStopOutcome {
        let startNs = DispatchTime.now().uptimeNanoseconds
        VelaDiagnosticLog.log("host", level: "WARN", "Emergency stop triggered: \(reason)")

        let snapshot: (hadRemote: Bool, hadAgent: Bool, hadLocal: Bool) = emergencyStopStateLock.withLock { state in
            let hadRemote = state.remoteSessionActive
            let hadAgent = state.isAgentSessionActive
            let hadLocal = state.isLocalInteractiveSessionActive
            if hadRemote {
                state.inputBlocked = true
            }
            state.remoteSessionActive = false
            state.isAgentSessionActive = false
            state.isLocalInteractiveSessionActive = false
            return (hadRemote, hadAgent, hadLocal)
        }

        // (a) <5ms immediate local clear — never waits behind `workQueue` AX/window IPC.
        onGuideOverlay?([], true, .zero)
        onLocalEmergencyStop?()
        if snapshot.hadLocal {
            onLocalInteractiveSessionChanged?(false)
        }
        inputEngine.resetPressedButtons()
        axTreeEngine.resetSession()
        let localClearElapsedMs = Double(DispatchTime.now().uptimeNanoseconds - startNs) / 1_000_000.0

        // (b) Flush Stream 0 `AgentError(code="EMERGENCY_STOP")` strictly BEFORE closing QUIC session.
        var sentAgentError = false
        var sentDisconnect = false
        if snapshot.hadRemote {
            if let errPayload = ProtocolCodec.agentErrorJSON(
                requestId: EmergencyStopProtocol.requestId,
                code: EmergencyStopProtocol.errorCode,
                message: reason,
                retryable: EmergencyStopProtocol.retryable
            ) {
                sendControl(errPayload)
                sentAgentError = true
            }

            // Flush barrier: Rust `vela-ffi` `control_tx` is a single-consumer strictly FIFO channel
            // feeding QUIC Stream 0 (`send_control(&AgentError).await` completes writing all bytes
            // onto Stream 0 strictly before any subsequent `Disconnect` is dequeued and sent).
            onControlStreamFlushForTest?()

            if let byePayload = ProtocolCodec.disconnectJSON() {
                sendControl(byePayload)
                sentDisconnect = true
            }
            onTransportCloseForTest?()

            workQueue.async { [weak self] in
                self?.teardownActiveSessionOnWorkQueue(
                    sendDisconnectControl: false,
                    reason: "emergency_stop"
                )
            }
        }

        let totalElapsedMs = Double(DispatchTime.now().uptimeNanoseconds - startNs) / 1_000_000.0
        return EmergencyStopOutcome(
            hadRemoteSession: snapshot.hadRemote,
            hadAgentSession: snapshot.hadAgent,
            hadLocalInteractiveSession: snapshot.hadLocal,
            sentAgentError: sentAgentError,
            sentDisconnect: sentDisconnect,
            localClearElapsedMs: localClearElapsedMs,
            totalElapsedMs: totalElapsedMs
        )
    }

    /// Stops active remote control cleanly without revoking the peer's saved pairing authorization:
    /// sends `Disconnect` to the client, stops capture/sidecars, returns pulled windows if configured,
    /// and tears down the virtual display immediately.
    public func disconnectActiveClient() {
        VelaDiagnosticLog.log("host", "Disconnect requested for active client")
        emergencyStopStateLock.withLock { state in
            state.remoteSessionActive = false
            state.isAgentSessionActive = false
            state.inputBlocked = false
        }
        workQueue.async { [weak self] in
            self?.teardownActiveSessionOnWorkQueue(
                sendDisconnectControl: true,
                reason: "host_disconnected"
            )
        }
    }

    private func teardownActiveSessionOnWorkQueue(sendDisconnectControl: Bool, reason: String) {
        if sendDisconnectControl, let bye = ProtocolCodec.disconnectJSON() {
            self.sendControl(bye)
        }
        self.explicitDisconnectReceived = true
        self.isClientConnected = false
        self.clientFormFactor = ""
        self.lastObservedDisplayId = nil
        self.emergencyStopStateLock.withLock { state in
            state.remoteSessionActive = false
            state.isAgentSessionActive = false
        }
        self.axTreeEngine.resetSession()
        self.onGuideOverlay?([], true, .zero)
        self.onAgentSessionChanged?(false, .fullControl, nil)
        self.activeStreamTarget = nil
        self.activeDisplayTargetId = "virtual"
        self.activeDisplayID = CGMainDisplayID()
        self.isVideoStreamPaused = false
        self.cancelWarmPauseTeardown()
        self.autoFollowWorkItem?.cancel()
        self.autoFollowWorkItem = nil
        self.cancelAntiSnatchChecks()
        self.pendingWindowReturnItem?.cancel()
        self.pendingWindowReturnItem = nil
        self.currentClientDeviceKey = nil
        self.restoredSavedWorkspaceProfile = false
        self.audioRoutingLock.withLock {
            self.desktopAudioRequestedByClient = true
            self.standaloneMicEnabled = false
        }
        self.windowOrchestrator.resetSessionState(clearIconCache: false)
        self.clientMicReceiver.setFrameHandler(nil)
        self.clientMicReceiver.reset()
        self.capturePipeline?.setAudioEnabled(true)
        self.releaseUnlockDisplayAwakeAssertion()
        self.releaseSessionSystemAwakeAssertion()
        self.stopDesktopStatePollTimer()
        self.cancelTransitioningWatchdog()
        self.cancelScStreamSelfHeal()
        self.teardownRfbBridgeNow()
        self.applySessionResourceState(.inactive, reason: reason)
        self.clearFileTransfers()
        self.inputEngine.resetPressedButtons()
        _ = self.capturePipeline?.enqueueStop()
        let virtualBoundsBeforeTeardown = self.activeVirtualDisplayBounds()
        let windowTargetBoundsBeforeTeardown = self.activeWindowTargetBoundsAndId()?.bounds ?? virtualBoundsBeforeTeardown
        if self.autoReturnPulledWindows {
            self.inputEngine.returnAllPulledWindows(
                virtualBounds: windowTargetBoundsBeforeTeardown,
                synchronous: true
            )
        }
        self.inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
        self.displayManager.teardownNow()
        self.inputEngine.clearPreConnectPhysicalFrames()
        self.updateCachedDisplayBounds()
        self.onStatusChange?(nil)
    }

    public func returnAllWindowsNow() {
        workQueue.async { [weak self] in
            guard let self else { return }
            self.inputEngine.returnAllPulledWindows(
                virtualBounds: self.activeWindowTargetBoundsAndId()?.bounds ?? self.activeVirtualDisplayBounds(),
                synchronous: false
            )
            self.scheduleWindowListRefresh()
            self.workQueue.asyncAfter(deadline: .now() + 0.45) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }
        }
    }

    public func teardownVirtualDisplayNow() {
        VelaDiagnosticLog.log("display", "Tearing down virtual display immediately")
        cursorTracker.stop()
        cancelWarmPauseTeardown()
        _ = capturePipeline?.enqueueStop()
        let virtualBoundsBeforeTeardown = activeVirtualDisplayBounds()
        inputEngine.returnAllPulledWindows(virtualBounds: virtualBoundsBeforeTeardown, synchronous: true)
        inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
        displayManager.teardownNow()
        inputEngine.clearPreConnectPhysicalFrames()
        updateCachedDisplayBounds()
    }

    public func stop() {
        VelaDiagnosticLog.log("host", "Host stopping")
        statusLock.withLock { _pairingToken = "" }
        releaseUnlockDisplayAwakeAssertion()
        releaseSessionSystemAwakeAssertion()
        stopDesktopStatePollTimer()
        teardownRfbBridgeNow()
        applySessionResourceState(.inactive, reason: "host_stopped")
        autoFollowWorkItem?.cancel()
        autoFollowWorkItem = nil
        workQueue.async { [weak self] in
            self?.lastObservedDisplayId = nil
            self?.cancelWarmPauseTeardown()
            self?.cancelAntiSnatchChecks()
            self?.cancelTransitioningWatchdog()
            self?.cancelScStreamSelfHeal()
        }
        emergencyStopStateLock.withLock { state in
            state.inputBlocked = false
            state.remoteSessionActive = false
            state.isAgentSessionActive = false
            state.isLocalInteractiveSessionActive = false
        }
        usbAdbWatcher.stop()
        removeNetworkPathMonitor()
        removeAppActivationObserver()
        removeScreenLockObservers()
        removeScreenParamsObserver()
        if let pipe = capturePipeline {
            let stopTask = pipe.enqueueStop()
            let sem = DispatchSemaphore(value: 0)
            Task {
                await stopTask.value
                sem.signal()
            }
            _ = sem.wait(timeout: .now() + 2.0)
        }
        // Synchronously restore pulled windows on axQueue BEFORE tearing down CGVirtualDisplay
        // so CLI Ctrl+C / app exit never strands windows on a vanishing display.
        let virtualBoundsBeforeTeardown = activeVirtualDisplayBounds()
        inputEngine.returnAllPulledWindows(virtualBounds: virtualBoundsBeforeTeardown, synchronous: true)
        inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
        displayManager.teardownNow()
        inputEngine.clearPreConnectPhysicalFrames()
        updateCachedDisplayBounds()
        workspaceProfileStore.flush()
        let (handleToStop, boxPtrToRelease): (OpaquePointer?, UnsafeMutableRawPointer?) = serverHandleLock.withLock {
            let h = serverHandle
            let p = callbackBoxPtr
            serverHandle = nil
            callbackBoxPtr = nil
            return (h, p)
        }
        // Drain in-flight hot-path Ping/ABR/FastInput closures AFTER clearing `serverHandle = nil`
        // so no concurrent FFI send can race `vela_server_stop(h)`.
        if DispatchQueue.getSpecific(key: Self.fastControlQueueKey) == nil {
            fastControlQueue.sync {}
        }
        if DispatchQueue.getSpecific(key: Self.textInjectQueueKey) == nil {
            textInjectQueue.sync {}
        }
        if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) == nil {
            inputFastQueue.sync {}
        }
        if let h = handleToStop {
            vela_server_stop(h)
        }
        if let ptr = boxPtrToRelease {
            Unmanaged<CallbackBox>.fromOpaque(ptr).release()
        }
    }

    fileprivate func handleFfiEvent(kind: UInt32, data: Data) {
        let arrivedNs = DispatchTime.now().uptimeNanoseconds

        // Hot-path isolation: decouple high-rate FastInput, IDR requests, ABR updates, and Ping
        // completely from `workQueue` (which runs 80-240ms synchronous AX IPC and display setup).
        switch kind {
        case VelaV03FFILoader.eventFastInput:
            inputFastQueue.async { [weak self] in
                self?.handleFastInputEvent(data)
            }
            return

        case UInt32(VELA_EVENT_REQUEST_KEYFRAME):
            capturePipeline?.requestKeyframe()
            return

        case UInt32(VELA_EVENT_CLIENT_AUDIO):
            _ = clientMicReceiver.ingestPacketData(data)
            return

        case UInt32(VELA_EVENT_BINARY_ASSET):
            workQueue.async { [weak self] in
                self?.handleIncomingBinaryAsset(data)
            }
            return

        case UInt32(VELA_EVENT_ABR_UPDATE):
            fastControlQueue.async { [weak self] in
                guard let self else { return }
                if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                    if let rttMs = (obj["rtt_ms"] as? NSNumber)?.doubleValue, rttMs.isFinite, rttMs > 0 {
                        let rttUs = UInt32(clamping: Int64((rttMs * 1_000.0).rounded()))
                        self.lastTransportRttUsLock.withLock { $0 = rttUs }
                    }
                    if let kbps = (obj["target_bitrate_kbps"] as? NSNumber)?.uint32Value,
                       let fps = (obj["target_fps"] as? NSNumber)?.uint8Value {
                        let wireBudgetKbps = (obj["wire_budget_kbps"] as? NSNumber)?.uint32Value
                        let audioBitrateKbps = (obj["audio_bitrate_kbps"] as? NSNumber)?.uint32Value ?? 0
                        let changed = self.capturePipeline?.updateBitrate(
                            kbps: kbps,
                            fps: fps,
                            wireBudgetKbps: wireBudgetKbps,
                            audioBitrateKbps: audioBitrateKbps
                        ) ?? false
                        let mode = (obj["mode"] as? String) ?? "stream"
                        let path = (obj["path"] as? String) ?? ""
                        let rttMs = (obj["rtt_ms"] as? NSNumber)?.doubleValue ?? 0.0
                        let modeChanged = (mode != self.lastLoggedAbrMode)
                        let pathChanged = (!path.isEmpty && path != self.lastLoggedAbrPath)
                        if modeChanged || pathChanged || (changed && (abs(Int(kbps) - Int(self.lastLoggedAbrKbps)) >= 2_000 || fps != self.lastLoggedAbrFps)) {
                            self.lastLoggedAbrMode = mode
                            if !path.isEmpty {
                                self.lastLoggedAbrPath = path
                            }
                            self.lastLoggedAbrKbps = kbps
                            self.lastLoggedAbrFps = fps
                            let cwndKib = ((obj["cwnd_bytes"] as? NSNumber)?.uint64Value ?? 0) / 1024
                            let sendKbps = (obj["actual_send_kbps"] as? NSNumber)?.uint32Value ?? 0
                            let lostDelta = (obj["lost_delta"] as? NSNumber)?.uint64Value ?? 0
                            let sentDelta = (obj["sent_delta"] as? NSNumber)?.uint64Value ?? 0
                            let congDelta = (obj["cong_delta"] as? NSNumber)?.uint64Value ?? 0
                            let encActualKbps = self.capturePipeline?.currentActualEncodedBitrateKbps ?? 0
                            let encEffKbps = self.capturePipeline?.currentEffectiveBitrateKbps ?? kbps
                            var extras: [String] = []
                            if !path.isEmpty {
                                extras.append("path=\(path)")
                            }
                            if let reason = obj["reason"] as? String, !reason.isEmpty {
                                extras.append("reason=\(reason)")
                            }
                            if let rtcLossPct = (obj["rtc_loss_pct"] as? NSNumber)?.doubleValue {
                                let rtcAcked = (obj["rtc_acked_kbps"] as? NSNumber)?.uint32Value ?? 0
                                let rtcFec = (obj["rtc_fec_pct"] as? NSNumber)?.uint32Value ?? 0
                                let rtcRtx = (obj["rtc_rtx"] as? NSNumber)?.uint64Value ?? 0
                                let rtcPli = (obj["rtc_pli"] as? NSNumber)?.uint64Value ?? 0
                                let rtcLocked = (obj["rtc_locked"] as? NSNumber)?.boolValue ?? false
                                let wireStr = wireBudgetKbps.map { " wire=\($0)k" } ?? ""
                                let gainStr = (obj["enc_gain_ewma"] as? NSNumber).map { String(format: " gain=%.2fx", $0.doubleValue) } ?? ""
                                extras.append(
                                    "rtc(loss=\(String(format: "%.2f", rtcLossPct))% acked=\(rtcAcked)k fec=\(rtcFec)% rtx=\(rtcRtx) pli=\(rtcPli) locked=\(rtcLocked)\(wireStr)\(gainStr))"
                                )
                            }
                            let extraSuffix = extras.isEmpty ? "" : " " + extras.joined(separator: " ")
                            VelaDiagnosticLog.log(
                                "abr",
                                "mode=\(mode) target=\(kbps)kbps eff=\(encEffKbps)k encActualKbps=\(encActualKbps)k \(fps)fps rtt=\(String(format: "%.1f", rttMs))ms send=\(sendKbps)k cwnd=\(cwndKib)K loss=\(lostDelta)/\(sentDelta) cong=\(congDelta)\(extraSuffix)"
                            )
                        }
                    }
                }
            }
            return

        case UInt32(VELA_EVENT_CONTROL_JSON):
            guard let msg = ProtocolCodec.decodeControl(data) else { return }
            if case let .ping(tsUs) = msg {
                fastControlQueue.async { [weak self] in
                    guard let self else { return }
                    let currentKbps = self.capturePipeline?.currentBitrateKbps ?? CapturePipeline.initialBitrateKbps
                    let currentFps = UInt8(clamping: self.capturePipeline?.currentTargetFps ?? Int(self.displayManager.refreshHz))
                    let procUs = Self.computePingProcessingUs(
                        arrivedNs: arrivedNs,
                        respondedNs: DispatchTime.now().uptimeNanoseconds
                    )
                    self.telemetry.recordPingProcessing(durationUs: procUs)
                    let transportRttUs = self.lastTransportRttUsLock.withLock { $0 }
                    if let pong = ProtocolCodec.pong(tsUs: tsUs, rttUs: transportRttUs, fps: currentFps, bitrateKbps: currentKbps) {
                        self.sendControl(pong)
                    }
                }
                return
            }
            switch msg {
            case .pointerMove, .pointerDelta, .pointerButton, .confirmFocusBorrow, .scroll, .pinchZoom, .switchSpace:
                // Keep pointer and gesture mutations strictly FIFO with binary `FastInput`
                // on `inputFastQueue` so clicks and drags are never blocked by 80-240ms synchronous
                // AX/window IPC on `workQueue`.
                inputFastQueue.async { [weak self] in
                    self?.handleFastPointerControl(msg)
                }
            case let .key(code, mods, down):
                // Route keystrokes onto `.userInteractive` `inputFastQueue` so typing never stalls
                // 80-240ms behind `workQueue` AX/display/window ops, while preserving strict causal
                // FIFO ordering after any in-flight `.textCommit` on `textInjectQueue` AND enforcing
                // full emergency-stop / permission-tier (`AgentError(TIER_DENIED)`) / RFB checks.
                enqueueFastKeyControl(code: code, mods: mods, down: down)
            case let .textCommit(text, bracketed):
                // Route `.textCommit` onto dedicated serial `.userInteractive` `textInjectQueue`
                // (never on `inputFastQueue` and never stalled behind `workQueue` AX/display jobs),
                // fencing preceding `inputFastQueue` events and enforcing permission-tier + secure-input guards.
                enqueueTextCommitControl(text: text, bracketed: bracketed)
            default:
                workQueue.async { [weak self] in
                    self?.handleControl(msg)
                }
            }
            return

        default:
            break
        }

        if kind == UInt32(VELA_EVENT_CLIENT_CONNECTED) {
            lastTransportRttUsLock.withLock { $0 = 0 }
            emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = true
                state.inputBlocked = false
                state.isAgentSessionActive = false
            }
        } else if kind == UInt32(VELA_EVENT_CLIENT_DISCONNECTED) {
            lastTransportRttUsLock.withLock { $0 = 0 }
            emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = false
                state.isAgentSessionActive = false
                state.inputBlocked = false
            }
        }

        workQueue.async { [weak self] in
            guard let self else { return }
            switch kind {
            case UInt32(VELA_EVENT_CLIENT_CONNECTED):
                let remote = String(data: data, encoding: .utf8) ?? "?"
                print("[vela-host] Client connected: \(remote)")
                VelaDiagnosticLog.log("session", "Client connected: \(remote)")
                self.isClientConnected = true
                self.lastObservedDisplayId = nil
                self.pendingWindowReturnItem?.cancel()
                self.pendingWindowReturnItem = nil
                self.rfbLazyDisconnectItem?.cancel()
                self.rfbLazyDisconnectItem = nil
                self.cancelTransitioningWatchdog()
                self.cancelScStreamSelfHeal()
                self.scStreamSelfHealAttempt = 0
                self.peerExtensionVersion = 0
                self.peerSupportsDesktopStateV2 = false
                self.peerSupportsDisplayGeometryV2 = false
                self.explicitDisconnectReceived = false
                self.targetRefreshHz = 60
                self.telemetry.setTargetRefreshHz(60)
                self.displayPlacement = .corner
                self.requestedColorMode = .auto
                self.clientSupportsHevc10Bit = false
                self.clientSupportsHevc444 = false
                self.clientSupportsCursor = false
                self.sentProtocolExtCapsAck = false
                self.sentMediaCapsV2 = false
                self.peerMediaFlags = 0
                self.currentClientDeviceKey = nil
                self.restoredSavedWorkspaceProfile = false
                self.activeDisplayTargetId = "virtual"
                self.desiredDisplayTarget = "virtual"
                self.activeDisplayID = CGMainDisplayID()
                self.activeStreamTarget = nil
                self.lastStartedCaptureConfig = nil
                self.isVideoStreamPaused = false
                self.cancelWarmPauseTeardown()
                self.sendVideoDropKeyframeLock.withLock { $0 = 0 }
                self.audioRoutingLock.withLock {
                    self.desktopAudioRequestedByClient = true
                    self.standaloneMicEnabled = false
                }
                self.audioSendLock.withLock {
                    self.outboundAudioSeq = 0
                    self.droppedOutboundAudioFrames = 0
                    self.lastAudioDropWarnUptime = 0
                }
                self.windowOrchestrator.resetSessionState(clearIconCache: true)
                self.clientMicReceiver.setFrameHandler(nil)
                self.clientMicReceiver.reset()
                self.capturePipeline?.resetAbrTarget()
                self.capturePipeline?.setWarmPaused(false)
                self.capturePipeline?.dynamicMaxBitrateKbps = CapturePipeline.maxBitrateKbps
                self.capturePipeline?.setAudioEnabled(true)
                self.holdSessionSystemAwakeAssertion()
                let connectOutcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: false)
                let initialResourceState: SessionResourceState = MacDesktopStateMachine.allowsPasteboardAccess(connectOutcome.state) ? .active : .warmPaused
                self.applySessionResourceState(
                    initialResourceState,
                    reason: "client_reconnected"
                )
                self.startDesktopStatePollTimer()
                self.onStatusChange?(remote)

            case UInt32(VELA_EVENT_CLIENT_DISCONNECTED):
                let remote = String(data: data, encoding: .utf8) ?? "?"
                let wasExplicit = self.explicitDisconnectReceived
                self.explicitDisconnectReceived = false
                self.isClientConnected = false
                self.clientFormFactor = ""
                self.lastObservedDisplayId = nil
                self.emergencyStopStateLock.withLock { state in
                    state.remoteSessionActive = false
                    state.isAgentSessionActive = false
                    state.inputBlocked = false
                }
                self.axTreeEngine.resetSession()
                self.onGuideOverlay?([], true, .zero)
                self.onAgentSessionChanged?(false, .fullControl, nil)
                self.activeStreamTarget = nil
                self.lastStartedCaptureConfig = nil
                self.activeDisplayTargetId = "virtual"
                self.activeDisplayID = CGMainDisplayID()
                self.isVideoStreamPaused = false
                self.cancelWarmPauseTeardown()
                self.sendVideoDropKeyframeLock.withLock { $0 = 0 }
                self.autoFollowWorkItem?.cancel()
                self.autoFollowWorkItem = nil
                self.cancelAntiSnatchChecks()
                self.currentClientDeviceKey = nil
                self.restoredSavedWorkspaceProfile = false
                self.audioRoutingLock.withLock {
                    self.desktopAudioRequestedByClient = true
                    self.standaloneMicEnabled = false
                }
                self.windowOrchestrator.resetSessionState(clearIconCache: false)
                self.clientMicReceiver.setFrameHandler(nil)
                self.clientMicReceiver.reset()
                self.capturePipeline?.setAudioEnabled(true)
                self.releaseUnlockDisplayAwakeAssertion()
                self.releaseSessionSystemAwakeAssertion()
                self.stopDesktopStatePollTimer()
                self.cancelTransitioningWatchdog()
                self.cancelScStreamSelfHeal()
                self.scStreamSelfHealAttempt = 0
                self.applySessionResourceState(.inactive, reason: "client_disconnected")
                self.clearFileTransfers()
                self.inputEngine.resetPressedButtons()
                self.onStatusChange?(nil)
                self.capturePipeline?.resetAbrTarget()
                _ = self.capturePipeline?.enqueueStop()
                let shouldAutoReturn = self.autoReturnPulledWindows
                if wasExplicit {
                    self.teardownRfbBridgeNow()
                    VelaDiagnosticLog.log("session", "Client cleanly disconnected: \(remote); tearing down virtual display")
                    let virtualBoundsBeforeTeardown = self.activeVirtualDisplayBounds()
                    let windowTargetBoundsBeforeTeardown = self.activeWindowTargetBoundsAndId()?.bounds ?? virtualBoundsBeforeTeardown
                    if shouldAutoReturn {
                        print("[vela-host] Client cleanly disconnected: \(remote) (returning pulled windows & tearing down virtual display immediately)")
                        self.inputEngine.returnAllPulledWindows(
                            virtualBounds: windowTargetBoundsBeforeTeardown,
                            synchronous: true
                        )
                    } else {
                        print("[vela-host] Client cleanly disconnected: \(remote) (tearing down virtual display immediately)")
                    }
                    self.inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
                    self.displayManager.teardownNow()
                    self.inputEngine.clearPreConnectPhysicalFrames()
                    self.updateCachedDisplayBounds()
                } else {
                    VelaDiagnosticLog.log("session", level: "WARN", "Client disconnected unexpectedly: \(remote); scheduling lazy virtual display teardown (20s)")
                    if shouldAutoReturn {
                        print("[vela-host] Client disconnected unexpectedly: \(remote) (auto-return windows in 15s & teardown display in 20s unless reconnected)")
                        self.pendingWindowReturnItem?.cancel()
                        let returnItem = DispatchWorkItem { [weak self] in
                            print("[vela-host] Reconnect grace elapsed; returning pulled windows to physical displays")
                            self?.inputEngine.returnAllPulledWindows(
                                virtualBounds: self?.activeWindowTargetBoundsAndId()?.bounds ?? self?.activeVirtualDisplayBounds(),
                                synchronous: false
                            )
                        }
                        self.pendingWindowReturnItem = returnItem
                        self.workQueue.asyncAfter(deadline: .now() + 15.0, execute: returnItem)
                    } else {
                        print("[vela-host] Client disconnected unexpectedly: \(remote) (tearing down virtual display in 20s unless reconnected)")
                    }
                    self.scheduleLazyRfbDisconnect(afterSeconds: 20)
                    self.displayManager.scheduleLazyTeardown(
                        afterSeconds: 20,
                        beforeTeardown: { [weak self] in
                            guard let self else { return }
                            let virtualBoundsBeforeTeardown = self.activeVirtualDisplayBounds()
                            if self.autoReturnPulledWindows {
                                self.inputEngine.returnAllPulledWindows(
                                    virtualBounds: virtualBoundsBeforeTeardown,
                                    synchronous: true
                                )
                            }
                            self.inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
                        },
                        afterTeardown: { [weak self] in
                            self?.inputEngine.clearPreConnectPhysicalFrames()
                            self?.updateCachedDisplayBounds()
                        }
                    )
                }

            case UInt32(VELA_EVENT_FILE_RECEIVED):
                self.handleFileReceivedEvent(data)

            default:
                break
            }
        }
    }

    private func handleFastInputEvent(_ data: Data) {
        guard !isEmergencyStopInputBlocked() else { return }
        guard let pkt = FastInputPacket.decode(data) else { return }
        switch activeClientPermissionTier() {
        case .fullControl:
            break
        case .observeOnly:
            return
        case .virtualOnly:
            guard activeDisplayTargetId == "virtual" else { return }
        }
        let desktopState = fastDesktopStateLock.withLock { $0 }
        if !MacDesktopStateMachine.allowsNormalUserSessionInput(desktopState) {
            if (desktopState == .locked || desktopState == .preLogon),
               let rfb = activeUnpausedRfbBridge() {
                switch pkt.op {
                case .pointerMove:
                    let mask = rfbButtonMaskLock.withLock { $0 }
                    _ = rfb.sendPointer(xNorm: pkt.f0, yNorm: pkt.f1, buttonMask: mask)
                case .pointerButton:
                    if let decoded = pkt.decodePointerButton() {
                        let bit = Self.rfbButtonMaskBit(for: decoded.button)
                        let mask: UInt8 = rfbButtonMaskLock.withLock { current in
                            if decoded.down { current |= bit } else { current &= ~bit }
                            return current
                        }
                        _ = rfb.sendPointer(xNorm: Float(decoded.xNorm), yNorm: Float(decoded.yNorm), buttonMask: mask)
                    }
                case .key:
                    if let decoded = pkt.decodeKey(),
                       let keysym = MacLoopbackRfbBridge.x11Keysym(forMacKeycode: decoded.macKeycode, modifiers: decoded.modifiers) {
                        _ = rfb.sendKey(keysym: keysym, down: decoded.down)
                    }
                default:
                    break
                }
            }
            return
        }
        onNormalUserInputInvokedForTest?("fast_\(pkt.op.rawValue)")
        let bounds = snapshotDisplayBounds()
        switch pkt.op {
        case .pointerMove:
            let pt = inputEngine.movePointerAbsolute(xNorm: Double(pkt.f0), yNorm: Double(pkt.f1), displayBounds: bounds)
            cursorTracker.notifyPointerMoved(targetPoint: pt, inputSeq: pkt.aux)
        case .pointerDelta:
            let pt = inputEngine.movePointerDelta(dx: Double(pkt.f0), dy: Double(pkt.f1), displayBounds: bounds)
            cursorTracker.notifyPointerMoved(targetPoint: pt, inputSeq: pkt.aux)
        case .scroll:
            let phase = VelaScrollPhase.fromFastInputFlag(pkt.flags)
            inputEngine.handleScroll(
                xNorm: Double(pkt.f0),
                yNorm: Double(pkt.f1),
                dx: Double(pkt.f2),
                dy: Double(pkt.f3),
                phase: phase,
                displayBounds: bounds
            )
        case .stylus:
            let isContact = (pkt.flags & VelaStylusFlags.down) != 0
            let handled = inputEngine.handleStylus(
                xNorm: Double(pkt.f0),
                yNorm: Double(pkt.f1),
                pressure: pkt.f2,
                tiltX: pkt.f3,
                tiltY: pkt.f4,
                flags: pkt.flags,
                displayBounds: bounds
            )
            let pt = handled ? inputEngine.mapNormalized(Double(pkt.f0), Double(pkt.f1), in: bounds) : nil
            cursorTracker.notifyPointerMoved(targetPoint: pt, inputSeq: pkt.aux)
            if isContact {
                workQueue.async { [weak self] in
                    guard let self else { return }
                    self.baselineKnownWindowsIfRemoteWasIdle()
                    self.windowOrchestrator.recordRemoteInput()
                }
            }
        case .gamepadState:
            // macOS does not support virtual gamepad injection without kernel/DriverKit extensions;
            // silently drop high-rate gamepad state packets without error.
            break
        case .pointerButton:
            guard let decoded = pkt.decodePointerButton() else { return }
            processPointerButtonControl(
                x: decoded.xNorm,
                y: decoded.yNorm,
                button: decoded.button,
                down: decoded.down,
                useCurrentPos: decoded.useCurrentPos,
                bounds: bounds,
                dispatchWorkToWorkQueue: true
            )
        case .key:
            guard let decoded = pkt.decodeKey() else { return }
            processKeyControl(
                macKeycode: decoded.macKeycode,
                modifiers: decoded.modifiers,
                down: decoded.down,
                dispatchWorkToWorkQueue: true
            )
        }
    }

    /// Handles pointer/gesture/keyboard `ControlMessage` events serially on `inputFastQueue` in strict FIFO
    /// order with binary `FastInputPacket` events, hopping asynchronously to `workQueue` only for heavy
    /// window-baseline / auto-follow / AX editable-focus probes.
    private func handleFastPointerControl(_ msg: IncomingControl) {
        guard !isEmergencyStopInputBlocked() else { return }
        let liveTier = activeClientPermissionTier()
        if let denial = Self.checkPermissionTier(liveTier, for: msg, activeDisplayTargetId: activeDisplayTargetId) {
            print("[vela-host] Permission tier \(liveTier.wireName) blocked fast control message: \(denial)")
            if let err = ProtocolCodec.agentErrorJSON(
                requestId: Self.requestId(for: msg),
                code: "TIER_DENIED",
                message: denial,
                retryable: false
            ) {
                sendControl(err)
            }
            return
        }
        let desktopState = fastDesktopStateLock.withLock { $0 }
        if !MacDesktopStateMachine.allowsNormalUserSessionInput(desktopState) {
            if (desktopState == .locked || desktopState == .preLogon),
               let rfb = activeUnpausedRfbBridge() {
                switch msg {
                case let .pointerMove(x, y):
                    let mask = rfbButtonMaskLock.withLock { $0 }
                    _ = rfb.sendPointer(xNorm: Float(x), yNorm: Float(y), buttonMask: mask)
                case let .pointerButton(x, y, btn, down, _):
                    let bit = Self.rfbButtonMaskBit(for: btn)
                    let mask: UInt8 = rfbButtonMaskLock.withLock { current in
                        if down { current |= bit } else { current &= ~bit }
                        return current
                    }
                    _ = rfb.sendPointer(xNorm: Float(x), yNorm: Float(y), buttonMask: mask)
                case let .key(code, mods, down):
                    if let keysym = MacLoopbackRfbBridge.x11Keysym(forMacKeycode: code, modifiers: mods) {
                        _ = rfb.sendKey(keysym: keysym, down: down)
                    }
                default:
                    break
                }
            }
            return
        }
        onNormalUserInputInvokedForTest?("fast_control")
        let bounds = snapshotDisplayBounds()
        switch msg {
        case let .pointerMove(x, y):
            let pt = inputEngine.movePointerAbsolute(xNorm: x, yNorm: y, displayBounds: bounds)
            cursorTracker.notifyPointerMoved(targetPoint: pt)

        case let .pointerDelta(dx, dy):
            let pt = inputEngine.movePointerDelta(dx: dx, dy: dy, displayBounds: bounds)
            cursorTracker.notifyPointerMoved(targetPoint: pt)

        case let .pointerButton(x, y, btn, down, useCur):
            processPointerButtonControl(
                x: x, y: y, button: btn, down: down, useCurrentPos: useCur, bounds: bounds, dispatchWorkToWorkQueue: true
            )

        case let .confirmFocusBorrow(x, y, btn):
            processConfirmFocusBorrowControl(
                x: x, y: y, button: btn, bounds: bounds, dispatchWorkToWorkQueue: true
            )

        case let .scroll(x, y, dx, dy, phase):
            inputEngine.handleScroll(xNorm: x, yNorm: y, dx: dx, dy: dy, phase: phase, displayBounds: bounds)

        case let .switchSpace(dir):
            let target = snapshotDisplayTarget()
            inputEngine.switchSpace(direction: dir, displayBounds: target.bounds, displayID: target.displayID)

        case let .pinchZoom(delta, x, y):
            inputEngine.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y, displayBounds: bounds)

        case let .key(code, mods, down):
            processKeyControl(
                macKeycode: code,
                modifiers: mods,
                down: down,
                dispatchWorkToWorkQueue: true
            )

        default:
            break
        }
    }

    /// Dispatches `.key` directly onto `.userInteractive` `inputFastQueue` (zero `workQueue` blocking)
    /// unless a preceding `.textCommit` is currently in flight on `textInjectQueue`, in which case
    /// the key waits strictly behind that `.textCommit` in causal FIFO order before executing on `inputFastQueue`.
    /// Always routes through `handleFastPointerControl(.key(...))` so emergency-stop, permission-tier
    /// (`AgentError(TIER_DENIED)`), and locked/preLogon RFB forwarding remain 100% enforced.
    internal func enqueueFastKeyControl(code: UInt16, mods: UInt32, down: Bool) {
        let msg = IncomingControl.key(macKeycode: code, modifiers: mods, down: down)
        let shouldChainBehindText: Bool = textOrderLock.withLock {
            if pendingTextChainCount > 0 {
                pendingTextChainCount += 1
                return true
            }
            return false
        }
        if shouldChainBehindText {
            textInjectQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.textOrderLock.withLock {
                        self.pendingTextChainCount = max(0, self.pendingTextChainCount - 1)
                    }
                }
                if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) != nil {
                    self.handleFastPointerControl(msg)
                } else {
                    self.inputFastQueue.sync {
                        self.handleFastPointerControl(msg)
                    }
                }
            }
        } else {
            inputFastQueue.async { [weak self] in
                self?.handleFastPointerControl(msg)
            }
        }
    }

    /// Dispatches `.textCommit` onto dedicated serial `.userInteractive` `textInjectQueue`, keeping
    /// slow `workQueue` jobs decoupled and `inputFastQueue` unblocked while maintaining strict causal
    /// FIFO ordering with both preceding and immediately following keys.
    internal func enqueueTextCommitControl(text: String, bracketed: Bool) {
        guard !text.isEmpty else { return }
        textOrderLock.withLock {
            pendingTextChainCount += 1
        }
        textInjectQueue.async { [weak self] in
            guard let self else { return }
            defer {
                self.textOrderLock.withLock {
                    self.pendingTextChainCount = max(0, self.pendingTextChainCount - 1)
                }
            }
            self.handleTextCommitControl(text: text, bracketed: bracketed)
        }
    }

    private func processKeyControl(
        macKeycode code: UInt16,
        modifiers mods: UInt32,
        down: Bool,
        dispatchWorkToWorkQueue: Bool
    ) {
        if down {
            if dispatchWorkToWorkQueue {
                workQueue.async { [weak self] in
                    self?.baselineKnownWindowsIfRemoteWasIdle()
                }
            } else {
                baselineKnownWindowsIfRemoteWasIdle()
            }
        }
        if inputEngine.handleKey(macKeycode: code, modifiers: mods, down: down) {
            if dispatchWorkToWorkQueue {
                workQueue.async { [weak self] in
                    self?.recordRemoteInput(scheduleAutoFollow: true)
                }
            } else {
                recordRemoteInput(scheduleAutoFollow: true)
            }
        }
    }

    private func handleTextCommitControl(text: String, bracketed: Bool) {
        guard !text.isEmpty else { return }
        guard !isEmergencyStopInputBlocked() else { return }
        let msg = IncomingControl.textCommit(text: text, bracketedPasteIfMultiline: bracketed)
        let liveTier = activeClientPermissionTier()
        if let denial = Self.checkPermissionTier(liveTier, for: msg, activeDisplayTargetId: activeDisplayTargetId) {
            print("[vela-host] Permission tier \(liveTier.wireName) blocked textCommit control message: \(denial)")
            if let err = ProtocolCodec.agentErrorJSON(
                requestId: 0,
                code: "TIER_DENIED",
                message: denial,
                retryable: false
            ) {
                sendControl(err)
            }
            return
        }
        let desktopState = fastDesktopStateLock.withLock { $0 }
        guard MacDesktopStateMachine.allowsNormalUserSessionInput(desktopState) else { return }
        // Fence preceding pointer/key mutations on `inputFastQueue` in strict DAG order
        // (`textInjectQueue -> inputFastQueue`) so clicks/focus shifts land before text injection.
        if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) == nil {
            inputFastQueue.sync {}
        }
        onNormalUserInputInvokedForTest?("textCommit")
        processTextCommitControl(
            text: text,
            bracketed: bracketed,
            desktopState: desktopState,
            dispatchWorkToWorkQueue: true
        )
    }

    private func processTextCommitControl(
        text: String,
        bracketed: Bool,
        desktopState state: VelaDesktopStateKind,
        dispatchWorkToWorkQueue: Bool
    ) {
        guard !text.isEmpty else { return }
        if !inputEngine.isMacPhysicalHidActive() {
            if dispatchWorkToWorkQueue {
                workQueue.async { [weak self] in
                    self?.baselineKnownWindowsIfRemoteWasIdle()
                }
            } else {
                baselineKnownWindowsIfRemoteWasIdle()
            }
        }
        let injectionResult = inputEngine.injectUnicodeText(
            text,
            bracketedPasteIfMultiline: bracketed,
            secureInputActive: state == .securePrompt
        )
        if injectionResult.didInject {
            let hasNewline = text.unicodeScalars.contains { $0 == "\n" || $0 == "\r" }
            if dispatchWorkToWorkQueue {
                workQueue.async { [weak self] in
                    self?.recordRemoteInput(scheduleAutoFollow: hasNewline)
                }
            } else {
                recordRemoteInput(scheduleAutoFollow: hasNewline)
            }
        } else if injectionResult.shouldNotifyFocusRequired {
            if let notice = ProtocolCodec.focusRequiredNotice(
                reason: "Mac 物理键鼠活跃中，远端文字已保留在草稿，未写入本机窗口",
                xNorm: -1.0,
                yNorm: -1.0
            ) {
                sendControl(notice)
            }
        } else if case let .failed(reason) = injectionResult {
            VelaDiagnosticLog.log("input", level: "WARN", "TextCommit injection failed reason=\(reason) utf16=\(text.utf16.count)")
        }
    }

    /// Test helper: enqueues an arbitrary closure on `workQueue` to verify `.key`/`.textCommit`
    /// isolation from slow `workQueue` AX/display jobs.
    internal func testEnqueueOnWorkQueue(_ block: @escaping @Sendable () -> Void) {
        workQueue.async(execute: block)
    }

    /// Test helper: drains `textInjectQueue` and `inputFastQueue` deterministically.
    internal func testDrainFastInputAndTextQueues() {
        textInjectQueue.sync {}
        inputFastQueue.sync {}
    }
    private func resolvedVideoColorMode() -> VelaVideoColorMode {
        guard currentCodec == .hevc else { return .sdr8Bit420 }
        switch requestedColorMode {
        case .sdr8Bit420:
            return .sdr8Bit420
        case .hdr10Bit420:
            return .hdr10Bit420
        case .chroma444:
            return .chroma444
        case .auto:
            // At 120Hz, prefer 8-bit 4:2:0 by default so mobile hardware decoders (e.g. Snapdragon 865
            // OMX.qcom) stay comfortably under the 8.33ms frame budget (~28% less memory bandwidth than
            // 10-bit P010); explicit 10-bit / 4:4:4 selection in the More sheet is always honored.
            if targetRefreshHz > 60 { return .sdr8Bit420 }
            // At <=60Hz desktop streaming, prefer crisp chroma 4:4:4 over 10-bit 4:2:0 for sharp UI/code text.
            if clientSupportsHevc444 { return .chroma444 }
            if clientSupportsHevc10Bit { return .hdr10Bit420 }
            return .sdr8Bit420
        }
    }

    /// Returns the wire `color_primaries`, `color_transfer`, and `color_range` metadata matching
    /// `CapturePipeline`'s active ScreenCaptureKit & VideoToolbox color configuration
    /// (`display_p3`/`srgb` for HEVC wide-gamut 10-bit / 4:4:4 modes; `bt709`/`bt709` for SDR
    /// 8-bit 4:2:0 or H.264; always `"full"` range for macOS VideoToolbox full-range pixel formats).
    internal func resolvedColorSpaceMetadata(
        colorMode: VelaVideoColorMode? = nil,
        codec: VelaVideoCodec? = nil
    ) -> (primaries: String, transfer: String, range: String) {
        let mode = colorMode ?? resolvedVideoColorMode()
        let activeCodec = codec ?? currentCodec
        let isWideGamut = (activeCodec == .hevc) && (mode == .hdr10Bit420 || mode == .chroma444)
        if isWideGamut {
            return ("display_p3", "srgb", "full")
        }
        return ("bt709", "bt709", "full")
    }

    private func emitDisplayChanged(
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation
    ) {
        let color = resolvedColorSpaceMetadata()
        if let changed = ProtocolCodec.displayChanged(
            width: width,
            height: height,
            scale: scale,
            orientation: orientation,
            colorPrimaries: color.primaries,
            colorTransfer: color.transfer
        ) {
            sendControl(changed)
        }
    }

    private func syncCursorTrackerState() {
        let state = fastDesktopStateLock.withLock { $0 }
        if isClientConnected && clientSupportsCursor && !isVideoStreamPaused && MacDesktopStateMachine.allowsNormalUserSessionInput(state) {
            cursorTracker.start(
                displayBoundsProvider: { [weak self] in
                    self?.snapshotDisplayBounds() ?? CGDisplayBounds(CGMainDisplayID())
                },
                onUpdate: { [weak self] update in
                    guard let self else { return }
                    _ = VelaV03FFILoader.sendCursorUpdate(handle: self.currentServerHandle(), update: update)
                }
            )
        } else {
            cursorTracker.stop()
        }
    }

    /// Verifies that live display dimensions actually match the requested portrait/landscape orientation
    /// (rejecting stale landscape dimensions after a portrait switch request, and vice versa).
    public static func doesDisplaySizeMatchOrientation(
        width: UInt16,
        height: UInt16,
        orientation: VelaOrientation
    ) -> Bool {
        guard width > 0, height > 0 else { return false }
        switch orientation {
        case .portrait:
            return height >= width
        case .landscape:
            return width >= height
        }
    }

    private func applyVirtualOrientationChange(
        ori: VelaOrientation,
        width w: UInt16,
        height h: UInt16,
        scale: UInt8,
        retryRemaining: Int
    ) {
        guard isClientConnected, activeDisplayTargetId == "virtual" else { return }
        guard let vd = displayManager.ensureDisplay(
            physWidth: w,
            physHeight: h,
            scale: scale,
            orientation: ori,
            refreshHz: targetRefreshHz,
            placement: displayPlacement
        ) else {
            VelaDiagnosticLog.log("display", level: "WARN", "SetOrientation ensureDisplay failed for \(w)x\(h) @\(scale)x")
            return
        }
        if !Self.doesDisplaySizeMatchOrientation(width: vd.1, height: vd.2, orientation: ori),
           retryRemaining > 0
        {
            VelaDiagnosticLog.log(
                "display",
                level: "WARN",
                "SetOrientation live mode did not settle to \(ori.rawValue) (live=\(vd.1)x\(vd.2)); retrying (\(retryRemaining) left)"
            )
            workQueue.asyncAfter(deadline: .now() + .milliseconds(250)) { [weak self] in
                guard let self,
                      self.isClientConnected,
                      self.activeDisplayTargetId == "virtual",
                      self.requestedVirtualSpec.width == w,
                      self.requestedVirtualSpec.height == h,
                      self.requestedVirtualSpec.scale == scale,
                      self.requestedVirtualSpec.orientation == ori
                else { return }
                self.applyVirtualOrientationChange(
                    ori: ori,
                    width: w,
                    height: h,
                    scale: scale,
                    retryRemaining: retryRemaining - 1
                )
            }
            return
        }
        let resolvedOrientation: VelaOrientation = vd.2 >= vd.1 ? .portrait : .landscape
        self.activeDisplayID = vd.0
        let bounds = displayManager.currentBounds
        updateCachedDisplayBounds(bounds)
        inputEngine.refitPulledWindows(to: bounds)
        self.activeDisplayScale = vd.3
        self.activeDisplayOrientation = resolvedOrientation
        emitDisplayChanged(width: vd.1, height: vd.2, scale: vd.3, orientation: resolvedOrientation)
        VelaDiagnosticLog.log("display", "DisplayChanged displayID=\(vd.0) \(vd.1)x\(vd.2) @\(vd.3)x \(resolvedOrientation.rawValue)")
        let codec = self.currentCodec
        self.activeStreamTarget = (vd.0, vd.1, vd.2, codec)
        emitHostDisplaysUpdate()
        if isCaptureWarmPaused {
            cancelWarmPauseTeardown()
            lastStartedCaptureConfig = nil
            _ = capturePipeline?.enqueueStop()
        }
        startActiveCaptureStream()
    }

    private func handleObservedCaptureDimensionMismatch(
        displayID: CGDirectDisplayID,
        observedWidth: UInt16,
        observedHeight: UInt16
    ) {
        guard isClientConnected, !isVideoStreamPaused, activeDisplayID == displayID else { return }
        if activeDisplayTargetId == "virtual" {
            let spec = requestedVirtualSpec
            let targetW: UInt16
            let targetH: UInt16
            let targetScale: UInt8
            if let vd = displayManager.ensureDisplay(
                physWidth: spec.width,
                physHeight: spec.height,
                scale: spec.scale,
                orientation: spec.orientation,
                refreshHz: targetRefreshHz,
                placement: displayPlacement
            ), Self.doesDisplaySizeMatchOrientation(width: vd.1, height: vd.2, orientation: spec.orientation) {
                targetW = vd.1
                targetH = vd.2
                targetScale = vd.3
            } else {
                targetW = observedWidth
                targetH = observedHeight
                targetScale = activeDisplayScale
            }
            let resolvedOrientation: VelaOrientation = targetH >= targetW ? .portrait : .landscape
            let bounds = displayManager.currentBounds
            updateCachedDisplayBounds(bounds)
            inputEngine.refitPulledWindows(to: bounds)
            self.activeDisplayScale = targetScale
            self.activeDisplayOrientation = resolvedOrientation
            emitDisplayChanged(width: targetW, height: targetH, scale: targetScale, orientation: resolvedOrientation)
            VelaDiagnosticLog.log(
                "display",
                "Recovered capture dimension mismatch displayID=\(displayID) -> \(targetW)x\(targetH) @\(targetScale)x \(resolvedOrientation.rawValue)"
            )
            self.activeStreamTarget = (displayID, targetW, targetH, self.currentCodec)
            emitHostDisplaysUpdate()
            startActiveCaptureStream(forceRestart: true)
            return
        }

        let resolvedOrientation: VelaOrientation = observedHeight >= observedWidth ? .portrait : .landscape
        self.activeDisplayOrientation = resolvedOrientation
        emitDisplayChanged(width: observedWidth, height: observedHeight, scale: activeDisplayScale, orientation: resolvedOrientation)
        VelaDiagnosticLog.log(
            "display",
            "Recovered physical capture dimension mismatch displayID=\(displayID) -> \(observedWidth)x\(observedHeight) \(resolvedOrientation.rawValue)"
        )
        self.activeStreamTarget = (displayID, observedWidth, observedHeight, self.currentCodec)
        emitHostDisplaysUpdate()
        startActiveCaptureStream(forceRestart: true)
    }

    private func startActiveCaptureStream(forceRestart: Bool = false, preferHotSwitch: Bool = false) {
        guard !isVideoStreamPaused, let target = activeStreamTarget else { return }
        let fps = Int(targetRefreshHz)
        let colorMode = resolvedVideoColorMode()
        let hideCursor = clientSupportsCursor
        let maxKbps: UInt32 = (fps > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
        capturePipeline?.dynamicMaxBitrateKbps = maxKbps
        _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: fps), maxBitrateKbps: maxKbps)
        syncCursorTrackerState()
        let desiredConfig = EffectiveCaptureStreamConfig(
            displayID: target.displayID,
            width: target.width,
            height: target.height,
            codec: target.codec,
            fps: fps,
            colorMode: colorMode,
            hideCursor: hideCursor
        )
        if !forceRestart,
           !preferHotSwitch,
           !isCaptureWarmPaused,
           lastStartedCaptureConfig == desiredConfig,
           capturePipeline?.hasActiveOrPendingCapture(
               displayID: target.displayID,
               width: target.width,
               height: target.height,
               codec: target.codec,
               targetFps: fps,
               colorMode: colorMode,
               hideCursor: hideCursor
           ) == true
        {
            return
        }
        lastStartedCaptureConfig = desiredConfig
        captureStartInvocationCount += 1
        onCaptureStartInvokedForTest?(captureStartInvocationCount)

        let startTask: Task<Bool, Error>?
        if preferHotSwitch {
            startTask = capturePipeline?.enqueueSwitchDisplay(
                displayID: target.displayID,
                width: target.width,
                height: target.height,
                codec: target.codec,
                targetFps: fps,
                colorMode: colorMode,
                hideCursor: hideCursor
            )
        } else {
            startTask = capturePipeline?.enqueueStart(
                displayID: target.displayID,
                width: target.width,
                height: target.height,
                codec: target.codec,
                targetFps: fps,
                colorMode: colorMode,
                hideCursor: hideCursor
            )
        }
        guard let startTask else { return }
        let startedConfig = desiredConfig
        Task { [weak self] in
            do {
                let started = try await startTask.value
                if started {
                    self?.workQueue.async { [weak self] in
                        self?.scStreamSelfHealAttempt = 0
                    }
                    print("[vela-host] Streaming display \(target.displayID) at \(target.width)x\(target.height) \(fps)Hz (\(target.codec.rawValue), mode=\(colorMode.rawValue), hideCursor=\(hideCursor))")
                    VelaDiagnosticLog.log("capture", "Stream active displayID=\(target.displayID) \(target.width)x\(target.height) \(fps)Hz codec=\(target.codec.rawValue) mode=\(colorMode.rawValue) hotSwitch=\(preferHotSwitch)")
                } else {
                    self?.workQueue.async { [weak self] in
                        guard let self, self.lastStartedCaptureConfig == startedConfig else { return }
                        self.lastStartedCaptureConfig = nil
                    }
                }
            } catch {
                self?.workQueue.async { [weak self] in
                    guard let self, self.lastStartedCaptureConfig == startedConfig else { return }
                    self.lastStartedCaptureConfig = nil
                }
                print("[vela-host] Failed to start capture (grant Screen Recording permission): \(error)")
                let nsErr = error as NSError
                VelaDiagnosticLog.log("capture", level: "ERROR", "Failed to start capture displayID=\(target.displayID) domain=\(nsErr.domain) code=\(nsErr.code): \(nsErr.localizedDescription)")
                if Self.isTccCaptureError(nsErr) {
                    if let notice = ProtocolCodec.focusRequiredNotice(
                        reason: "Mac 缺少录屏权限：请在系统设置 → 隐私与安全性 → 录屏与系统录音 中重新勾选 Vela Host",
                        xNorm: -1.0,
                        yNorm: -1.0
                    ) {
                        self?.sendControl(notice)
                    }
                } else {
                    self?.workQueue.async { [weak self] in
                        self?.handleCaptureStreamFailedOnWorkQueue(
                            displayID: target.displayID,
                            error: nsErr,
                            source: "start_capture"
                        )
                    }
                }
            }
        }
    }

    /// Pure testable host-boundary permission tier gate enforcing `observe_only`, `virtual_only`,
    /// and `full_control` from `AuthorizedClientsStore`. Returns `nil` if allowed, else a denial reason.
    public static func checkPermissionTier(
        _ tier: VelaClientPermissionTier,
        for msg: IncomingControl,
        activeDisplayTargetId: String
    ) -> String? {
        switch tier {
        case .fullControl:
            return nil

        case .observeOnly:
            switch msg {
            case .hello, .windowListRequest, .windowThumbnailsRequest, .displayThumbnailsRequest,
                 .windowLocationsRequest,
                 .axInspectRequest, .snapshotRequest, .axTreeRequest, .guideOverlay,
                 .videoStreamControl, .clientCapabilities, .rtcMediaCapabilities,
                 .protocolExtensionCapabilities, .mediaCapabilitiesV2, .clientMediaTelemetry, .requestKeyframe, .ping, .disconnect,
                 .audioControl, .audioMicControl, .refreshRateControl, .videoQualityControl:
                return nil
            case let .liveSessionControl(ctrl):
                if let mode = ctrl.controlMode?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
                   mode == "live" || mode == "execute" || mode == "live_execute" {
                    return "client permission tier observe_only blocks live control mode"
                }
                return nil
            default:
                return "client permission tier observe_only blocks write/control operations"
            }

        case .virtualOnly:
            switch msg {
            case .confirmFocusBorrow:
                return "client permission tier virtual_only blocks ConfirmFocusBorrow"
            case let .displayTargetControl(rawTarget):
                let norm = Self.normalizeDisplayTarget(rawTarget)
                return norm == "virtual" ? nil : "client permission tier virtual_only restricts display target to virtual"
            case let .moveWindowToDisplay(_, _, targetDisplay, _):
                return Self.parseStrictDisplayTarget(targetDisplay) == "virtual"
                    ? nil
                    : "client permission tier virtual_only restricts MoveWindowToDisplay to virtual"
            case .pointerMove, .pointerDelta, .pointerButton, .scroll, .key, .textCommit,
                 .semanticTap, .axActionRequest, .switchSpace, .pinchZoom:
                return activeDisplayTargetId == "virtual"
                    ? nil
                    : "client permission tier virtual_only blocks input while active display is '\(activeDisplayTargetId)'"
            default:
                return nil
            }
        }
    }

    private static func requestId(for msg: IncomingControl) -> UInt32 {
        switch msg {
        case let .snapshotRequest(requestId, _, _, _, _): return requestId
        case let .axTreeRequest(requestId, _, _, _, _): return requestId
        case let .axActionRequest(requestId, _, _, _): return requestId
        case let .windowLocationsRequest(requestId, _): return requestId
        case let .moveWindowToDisplay(requestId, _, _, _): return requestId
        case let .unlockSessionRequest(requestId, _, _, _): return requestId
        default: return 0
        }
    }

    private func activeClientPermissionTier() -> VelaClientPermissionTier {
        if let override = permissionTierOverrideForTest {
            return override()
        }
        guard let handle = currentServerHandle() else { return .fullControl }
        return VelaClientPermissionTier.fromCode(vela_server_active_client_permission_tier(handle))
    }

    private func resolveSnapshotDisplayTarget(_ displayId: String?) -> (displayID: CGDirectDisplayID, bounds: CGRect)? {
        if let override = snapshotDisplayTargetResolverForTest {
            return override(displayId)
        }
        guard let raw = displayId?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
            return (activeDisplayID, snapshotDisplayBounds())
        }
        let norm = Self.normalizeDisplayTarget(raw)
        if norm == "virtual" {
            guard let vd = displayManager.displayID else { return nil }
            return (vd, CGDisplayBounds(vd))
        }
        guard let phys = resolvePhysicalDisplaySpec(for: norm) else { return nil }
        return (phys.displayID, phys.bounds)
    }

    private func handleControl(_ msg: IncomingControl) {
        if isEmergencyStopInputBlocked() && Self.shouldDropControlDuringEmergencyStop(msg) {
            return
        }
        let liveTier = activeClientPermissionTier()
        if let denial = Self.checkPermissionTier(liveTier, for: msg, activeDisplayTargetId: activeDisplayTargetId) {
            let reqId = Self.requestId(for: msg)
            print("[vela-host] Permission tier \(liveTier.wireName) blocked control message: \(denial)")
            if case let .fileOffer(id, _, _, _) = msg {
                if let refusal = ProtocolCodec.fileResponse(transferId: id, accepted: false, reason: denial) {
                    sendControl(refusal)
                }
            } else if case .moveWindowToDisplay = msg {
                if let err = ProtocolCodec.axActionResponseJSON(
                    requestId: reqId,
                    ok: false,
                    errorCode: "TIER_DENIED",
                    message: denial,
                    retryable: false
                ) {
                    sendControl(err)
                }
            } else if let err = ProtocolCodec.agentErrorJSON(
                requestId: reqId,
                code: "TIER_DENIED",
                message: denial,
                retryable: false
            ) {
                sendControl(err)
            }
            return
        }

        switch msg {
        case let .hello(clientName, w, h, scale, ori, preferCodec, _, clientId):
            print("[vela-host] Hello from \(clientName): \(w)x\(h) @\(scale)x \(ori.rawValue) codec=\(preferCodec.rawValue)")
            VelaDiagnosticLog.log("session", "Hello: \(w)x\(h) @\(scale)x \(ori.rawValue) codec=\(preferCodec.rawValue)")
            self.clientFormFactor = ""
            self.lastObservedDisplayId = nil
            self.emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = true
                state.inputBlocked = false
                state.isAgentSessionActive = false
            }
            self.axTreeEngine.resetSession()
            let trimmedClientName = clientName.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedClientName.isEmpty {
                self.onStatusChange?(trimmedClientName)
            }
            self.pendingWindowReturnItem?.cancel()
            self.pendingWindowReturnItem = nil
            self.explicitDisconnectReceived = false
            self.currentCodec = preferCodec
            self.sessionGeneration &+= 1
            self.autoFollowWorkItem?.cancel()
            self.autoFollowWorkItem = nil
            self.cancelAntiSnatchChecks()
            self.windowOrchestrator.resetSessionState(clearIconCache: true)

            // Restore per-device adaptive workspace profile keyed by stable `clientId` (falling back
            // cleanly to `clientName` when legacy clients omit `client_id`).
            let trimmedClientId = clientId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let rawDeviceIdentity = trimmedClientId.isEmpty ? clientName : trimmedClientId
            let deviceKey = WorkspaceProfileStore.normalizeDeviceKey(rawDeviceIdentity)
            self.currentClientDeviceKey = deviceKey
            let effectiveScale: UInt8
            let preferredTarget: String
            if let savedProfile = workspaceProfileStore.profile(forClient: deviceKey) {
                self.displayPlacement = savedProfile.resolvedPlacement
                self.targetRefreshHz = savedProfile.targetRefreshHz
                self.telemetry.setTargetRefreshHz(savedProfile.targetRefreshHz)
                self.requestedColorMode = savedProfile.resolvedColorMode
                self.restoredSavedWorkspaceProfile = true
                effectiveScale = savedProfile.preferredScale
                preferredTarget = savedProfile.preferredDisplayTarget ?? "virtual"
            } else {
                self.restoredSavedWorkspaceProfile = false
                effectiveScale = scale
                preferredTarget = "virtual"
                workspaceProfileStore.saveProfile(
                    forClient: deviceKey,
                    displayPlacement: displayPlacement,
                    targetRefreshHz: targetRefreshHz,
                    colorMode: requestedColorMode,
                    preferredScale: scale
                )
            }
            self.requestedVirtualSpec = (w, h, effectiveScale, ori)
            self.desiredDisplayTarget = Self.normalizeDisplayTarget(preferredTarget)
            self.isVideoStreamPaused = false
            self.capturePipeline?.setWarmPaused(false)
            self.cancelWarmPauseTeardown()
            self.cancelTransitioningWatchdog()
            self.cancelScStreamSelfHeal()
            self.scStreamSelfHealAttempt = 0
            self.holdSessionSystemAwakeAssertion()

            // Unconditionally wake sleeping macOS displays on Hello (even when unlocked with display asleep!).
            Self.wakeDisplayNatively()

            let helloDesktopOutcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: false)

            // FAST PATH: If Mac is currently locked / pre-logon / access-denied, enforce Primary-only
            // display invariant (tearing down any lingering CGVirtualDisplay so screensharingd :5900
            // exports ONLY the clean 1:1 Primary monitor) and notify peer immediately (<5ms).
            if !MacDesktopStateMachine.allowsNormalUserSessionInput(helloDesktopOutcome.state) {
                print("[vela-host] Mac screen is non-interactive (state=\(helloDesktopOutcome.state.rawValue)); enforcing Primary-only lock invariant & holding session-bound keep-awake assertion")
                self.holdLockScreenAwakeAssertion()
                self.pendingLockedDisplaySpec = (w, h, effectiveScale, ori, preferCodec)
                self.teardownVirtualDisplayForLockIfNeeded()
                let primarySpec = self.resolvePhysicalDisplaySpec(for: "primary")
                self.activeDisplayTargetId = "primary"
                self.activeDisplayID = primarySpec?.displayID ?? CGMainDisplayID()
                let existingBounds = primarySpec?.bounds ?? CGDisplayBounds(self.activeDisplayID)
                let ackW = primarySpec?.streamWidth ?? (existingBounds.width > 0 ? UInt16(existingBounds.width * CGFloat(effectiveScale)) : w)
                let ackH = primarySpec?.streamHeight ?? (existingBounds.height > 0 ? UInt16(existingBounds.height * CGFloat(effectiveScale)) : h)
                let ackScale = primarySpec?.scale ?? effectiveScale
                let ackOri = primarySpec?.orientation ?? ori
                updateCachedDisplayBounds(existingBounds, displayID: self.activeDisplayID)
                if let ack = ProtocolCodec.helloAck(
                    hostName: Host.current().localizedName ?? "Mac",
                    width: ackW,
                    height: ackH,
                    scale: ackScale,
                    orientation: ackOri,
                    codec: preferCodec
                ) {
                    sendControl(ack)
                }
                emitHostCapabilities()
                emitHostDisplaysUpdate()
                emitDesktopStateAndLegacyLock(refreshSharingIfLocked: true)
                return
            }

            self.releaseUnlockDisplayAwakeAssertion()
            self.pendingLockedDisplaySpec = nil
            let activated = activateDisplayTarget(
                self.desiredDisplayTarget,
                virtualSpec: (w, h, effectiveScale, ori),
                allowVirtualFallback: true
            )
            self.activeDisplayTargetId = activated.targetId
            self.activeDisplayID = activated.displayID
            updateCachedDisplayBounds(activated.bounds)

            if let ack = ProtocolCodec.helloAck(
                hostName: Host.current().localizedName ?? "Mac",
                width: activated.streamWidth,
                height: activated.streamHeight,
                scale: activated.scale,
                orientation: activated.orientation,
                codec: preferCodec
            ) {
                sendControl(ack)
            }
            emitHostCapabilities()
            emitHostDisplaysUpdate()
            emitDesktopStateAndLegacyLock(refreshSharingIfLocked: false)

            // Emit current frontmost app right after HelloAck
            if let front = NSWorkspace.shared.frontmostApplication {
                let bundleId = front.bundleIdentifier ?? ""
                let appName = front.localizedName ?? ""
                if !bundleId.isEmpty || !appName.isEmpty {
                    emitActiveAppChanged(bundleId: bundleId, appName: appName)
                }
            }

            self.activeStreamTarget = (activated.displayID, activated.streamWidth, activated.streamHeight, preferCodec)
            self.activeDisplayScale = activated.scale
            self.activeDisplayOrientation = activated.orientation
            emitDisplayChanged(
                width: activated.streamWidth,
                height: activated.streamHeight,
                scale: activated.scale,
                orientation: activated.orientation
            )

            // Start ScreenCaptureKit + VideoToolbox pipeline immediately before window icon extraction
            startActiveCaptureStream()

            // Seed known windows baseline right after virtual display creation so pre-existing
            // Mac windows are never mistaken for newly spawned windows during remote control.
            seedKnownWindowsSnapshot()

            // Send initial window list and lazily push unseen app icons
            sendWindowListAndMissingIcons()

        case let .setOrientation(ori, w, h, scale):
            self.requestedVirtualSpec = (w, h, scale, ori)
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, preferredScale: scale)
            }
            if !MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) || self.pendingLockedDisplaySpec != nil {
                let codec = self.pendingLockedDisplaySpec?.codec ?? self.currentCodec
                self.pendingLockedDisplaySpec = (w, h, scale, ori, codec)
                print("[vela-host] Updated pending locked display spec -> \(ori.rawValue) (\(w)x\(h) @\(scale)x)")
                return
            }
            guard activeDisplayTargetId == "virtual" else {
                // Never mutate physical monitor resolution/scale or spawn CGVirtualDisplay while
                // streaming a physical monitor.
                return
            }
            print("[vela-host] Orientation change -> \(ori.rawValue) (\(w)x\(h) @\(scale)x)")
            VelaDiagnosticLog.log("display", "SetOrientation -> \(ori.rawValue) \(w)x\(h) @\(scale)x")
            applyVirtualOrientationChange(ori: ori, width: w, height: h, scale: scale, retryRemaining: 2)

        case let .pointerMove(x, y):
            let state = currentDesktopState
            if !MacDesktopStateMachine.allowsNormalUserSessionInput(state) {
                if (state == .locked || state == .preLogon), let rfb = activeUnpausedRfbBridge() {
                    let mask = rfbButtonMaskLock.withLock { $0 }
                    _ = rfb.sendPointer(xNorm: Float(x), yNorm: Float(y), buttonMask: mask)
                }
                return
            }
            onNormalUserInputInvokedForTest?("pointerMove")
            let pt = inputEngine.movePointerAbsolute(xNorm: x, yNorm: y, displayBounds: snapshotDisplayBounds())
            cursorTracker.notifyPointerMoved(targetPoint: pt)

        case let .pointerDelta(dx, dy):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            onNormalUserInputInvokedForTest?("pointerDelta")
            let pt = inputEngine.movePointerDelta(dx: dx, dy: dy, displayBounds: snapshotDisplayBounds())
            cursorTracker.notifyPointerMoved(targetPoint: pt)

        case let .pointerButton(x, y, btn, down, useCur):
            let state = currentDesktopState
            if !MacDesktopStateMachine.allowsNormalUserSessionInput(state) {
                if (state == .locked || state == .preLogon), let rfb = activeUnpausedRfbBridge() {
                    let bit = Self.rfbButtonMaskBit(for: btn)
                    let mask: UInt8 = rfbButtonMaskLock.withLock { current in
                        if down { current |= bit } else { current &= ~bit }
                        return current
                    }
                    _ = rfb.sendPointer(xNorm: Float(x), yNorm: Float(y), buttonMask: mask)
                }
                return
            }
            onNormalUserInputInvokedForTest?("pointerButton")
            let bounds = snapshotDisplayBounds()
            processPointerButtonControl(
                x: x, y: y, button: btn, down: down, useCurrentPos: useCur, bounds: bounds, dispatchWorkToWorkQueue: false
            )

        case let .confirmFocusBorrow(x, y, btn):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            onNormalUserInputInvokedForTest?("confirmFocusBorrow")
            let bounds = snapshotDisplayBounds()
            processConfirmFocusBorrowControl(
                x: x, y: y, button: btn, bounds: bounds, dispatchWorkToWorkQueue: false
            )

        case let .scroll(x, y, dx, dy, phase):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            onNormalUserInputInvokedForTest?("scroll")
            inputEngine.handleScroll(xNorm: x, yNorm: y, dx: dx, dy: dy, phase: phase, displayBounds: snapshotDisplayBounds())

        case let .key(code, mods, down):
            let state = currentDesktopState
            if !MacDesktopStateMachine.allowsNormalUserSessionInput(state) {
                if (state == .locked || state == .preLogon),
                   let rfb = activeUnpausedRfbBridge(),
                   let keysym = MacLoopbackRfbBridge.x11Keysym(forMacKeycode: code, modifiers: mods) {
                    _ = rfb.sendKey(keysym: keysym, down: down)
                }
                return
            }
            onNormalUserInputInvokedForTest?("key")
            processKeyControl(
                macKeycode: code,
                modifiers: mods,
                down: down,
                dispatchWorkToWorkQueue: false
            )

        case let .textCommit(text, bracketed):
            guard !text.isEmpty else { return }
            let state = currentDesktopState
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(state) else { return }
            if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) == nil {
                inputFastQueue.sync {}
            }
            onNormalUserInputInvokedForTest?("textCommit")
            processTextCommitControl(
                text: text,
                bracketed: bracketed,
                desktopState: state,
                dispatchWorkToWorkQueue: false
            )

        case let .semanticTap(x, y):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            onNormalUserInputInvokedForTest?("semanticTap")
            let pt = inputEngine.mapNormalized(x, y, in: snapshotDisplayBounds())
            if let rects = protectedScreenRectsProvider?(), Self.isPointProtected(pt, protectedRects: rects) {
                print("[safety] Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
                VelaDiagnosticLog.log("safety", level: "WARN", "Blocked self-click on Vela Live HUD at (\(Int(pt.x)), \(Int(pt.y)))")
                return
            }
            baselineKnownWindowsIfRemoteWasIdle()
            inputEngine.trySemanticPressAsync(at: pt) { [weak self] succeeded in
                guard let self else { return }
                if succeeded {
                    self.workQueue.async { [weak self] in
                        self?.recordRemoteInput(scheduleAutoFollow: true)
                    }
                } else if let notice = ProtocolCodec.focusRequiredNotice(reason: "该控件不支持纯后台语义点击，可点击借用焦点", xNorm: x, yNorm: y) {
                    self.sendControl(notice)
                }
            }

        case .windowListRequest:
            if !Self.isScreenLocked() {
                sendWindowListAndMissingIcons()
            }

        case let .windowThumbnailsRequest(maxW, maxH):
            let gen = self.sessionGeneration
            Task.detached(priority: .utility) { [weak self] in
                let thumbs = await CapturePipeline.captureWindowThumbnails(maxWidth: maxW, maxHeight: maxH)
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen else { return }
                    self.sendWindowThumbnails(thumbs)
                }
            }

        case let .displayThumbnailsRequest(maxW, maxH):
            let gen = self.sessionGeneration
            let targets = self.displayThumbnailTargets()
            Task.detached(priority: .utility) { [weak self] in
                let thumbs = await CapturePipeline.captureDisplayThumbnails(
                    targets: targets,
                    maxWidth: maxW,
                    maxHeight: maxH
                )
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen, self.isClientConnected else { return }
                    self.sendDisplayThumbnails(thumbs)
                }
            }

        case let .pullWindow(wid):
            guard let target = activeWindowTargetBoundsAndId() else { return }
            inputEngine.pullWindowToVirtualDisplay(
                windowId: wid,
                virtualBounds: target.bounds,
                targetDisplayId: target.displayId
            )
            scheduleWindowListRefresh()
            // Follow-up refresh after split-screen/tiled window retry pass (140ms) completes.
            workQueue.asyncAfter(deadline: .now() + 0.42) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }

        case let .returnWindow(wid):
            inputEngine.returnWindow(wid, virtualBounds: activeWindowTargetBoundsAndId()?.bounds)
            scheduleWindowListRefresh()
            workQueue.asyncAfter(deadline: .now() + 0.45) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }
            workQueue.asyncAfter(deadline: .now() + 0.95) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }

        case .returnAllWindows:
            inputEngine.returnAllPulledWindows(
                virtualBounds: activeWindowTargetBoundsAndId()?.bounds,
                synchronous: false
            )
            scheduleWindowListRefresh()
            workQueue.asyncAfter(deadline: .now() + 0.45) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }
            workQueue.asyncAfter(deadline: .now() + 0.95) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }

        case let .focusWindow(wid):
            guard let target = activeWindowTargetBoundsAndId() else { return }
            inputEngine.focusWindow(
                windowId: wid,
                virtualBounds: target.bounds,
                targetDisplayId: target.displayId
            )
            scheduleWindowListRefresh()

        case let .axInspectRequest(x, y):
            inputEngine.inspectElement(xNorm: x, yNorm: y, displayBounds: snapshotDisplayBounds()) { [weak self] role, title, text, actions in
                if let resp = ProtocolCodec.axInspectResponse(role: role, title: title, text: text, actions: actions) {
                    self?.sendControl(resp)
                }
            }

        case let .clipboardPush(text):
            guard MacDesktopStateMachine.allowsPasteboardAccess(currentDesktopState) else { return }
            clipboardSync?.handleIncomingText(text)

        case let .switchSpace(dir):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            let target = snapshotDisplayTarget()
            inputEngine.switchSpace(direction: dir, displayBounds: target.bounds, displayID: target.displayID)

        case let .pinchZoom(delta, x, y):
            guard MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) else { return }
            inputEngine.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y, displayBounds: snapshotDisplayBounds())

        case let .audioControl(enabled):
            audioRoutingLock.withLock { desktopAudioRequestedByClient = enabled }
            capturePipeline?.setAudioEnabled(enabled)
            print("[vela-host] AudioControl updated (enabled=\(enabled))")

        case let .audioMicControl(micEnabled):
            audioRoutingLock.withLock { standaloneMicEnabled = micEnabled }
            clientMicReceiver.setMicEnabled(micEnabled)
            print("[vela-host] AudioMicControl updated (micEnabled=\(micEnabled))")

        case .requestKeyframe:
            capturePipeline?.requestKeyframe()

        case let .clipboardImage(mime, dataBase64, contentHash):
            guard MacDesktopStateMachine.allowsPasteboardAccess(currentDesktopState) else { return }
            clipboardSync?.handleIncomingImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash)

        case let .fileOffer(transferId, filename, sizeBytes, sha256Hex):
            let safeName = ProtocolCodec.sanitizeFilename(filename)
            let downloadDir = p2pBridge.downloadDirectory
            let handle = currentServerHandle()
            let dirReady = p2pBridge.setFileDownloadDir(handle: handle, directory: downloadDir)
            guard dirReady, sizeBytes > 0, let handle else {
                let reason = dirReady ? "empty_file" : "download_dir_unavailable"
                if let reject = ProtocolCodec.fileResponse(transferId: transferId, accepted: false, reason: reason) {
                    sendControl(reject)
                }
                return
            }
            guard incomingFiles[transferId] == nil, outgoingFiles[transferId] == nil,
                  !deliveries.contains(transferId),
                  vela_server_authorize_file_transfer(handle, transferId, sizeBytes) else {
                if let reject = ProtocolCodec.fileResponse(transferId: transferId, accepted: false, reason: "file_transfer_not_authorized") {
                    sendControl(reject)
                }
                return
            }
            incomingFiles[transferId] = (filename: safeName, sizeBytes: sizeBytes, sha256Hex: sha256Hex)
            if let accept = ProtocolCodec.fileResponse(transferId: transferId, accepted: true, reason: "") {
                sendControl(accept)
            }
            let dirName = URL(fileURLWithPath: downloadDir).lastPathComponent
            print("[vela-file] Accepted FileOffer #\(transferId): \(safeName) (\(sizeBytes) bytes) -> \(dirName)")

        case let .fileResponse(transferId, accepted, reason):
            guard let pending = outgoingFiles.removeValue(forKey: transferId) else { return }
            let name = pending.url.lastPathComponent
            if !accepted {
                onFileTransferNotice?("对方拒绝了「\(name)」\(reason.isEmpty ? "" : "：\(reason)")")
            } else if p2pBridge.sendFile(handle: currentServerHandle(), transferId: transferId, filePath: pending.url.path) {
                deliveries.start(transferId, filename: name, sizeBytes: pending.size)
            } else {
                if let failed = ProtocolCodec.fileProgress(
                    transferId: transferId, bytesDone: 0, totalBytes: pending.size, done: true, error: "source_unavailable"
                ) {
                    sendControl(failed)
                }
                onFileTransferNotice?("文件发送失败：无法读取「\(name)」")
            }

        case let .fileProgress(transferId, bytesDone, totalBytes, done, error):
            if let status = deliveries.progress(
                transferId, bytesDone: bytesDone, totalBytes: totalBytes, done: done, error: error
            ) {
                onFileTransferNotice?(status.message)
            } else if !error.isEmpty, let incoming = incomingFiles.removeValue(forKey: transferId) {
                onFileTransferNotice?("文件「\(incoming.filename)」传输失败：\(error)")
            }
            // Ignore legacy upload "done" until local verification and rename.

        case let .clientCapabilities(
            maxRefreshHz,
            formFactor,
            placementWire,
            supportsHevc10Bit,
            supportsHevc444,
            supportsClientCursor,
            supportsStylus,
            supportsClientMic,
            colorPrimaries,
            colorTransfer
        ):
            let prevHz = targetRefreshHz
            let prevColor = resolvedVideoColorMode()
            let prevCursor = clientSupportsCursor

            // Use saved WorkspaceProfile only as fallback when ClientCapabilities omits explicit choices;
            // explicit ClientCapabilities updates must never be trapped by `restoredSavedWorkspaceProfile`.
            let hasExplicitHz = maxRefreshHz > 0
            let trimmedPlacement = placementWire.trimmingCharacters(in: .whitespacesAndNewlines)
            let hasExplicitPlacement = !trimmedPlacement.isEmpty

            let newHz: UInt16 = hasExplicitHz
                ? VirtualDisplayManager.normalizeRefreshHz(maxRefreshHz)
                : targetRefreshHz
            let newPlacement: VelaDisplayPlacement = hasExplicitPlacement
                ? VelaDisplayPlacement(wireValue: trimmedPlacement)
                : displayPlacement

            targetRefreshHz = newHz
            telemetry.setTargetRefreshHz(newHz)
            displayPlacement = newPlacement
            clientFormFactor = formFactor.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            clientSupportsHevc10Bit = supportsHevc10Bit
            clientSupportsHevc444 = supportsHevc444
            clientSupportsCursor = supportsClientCursor

            let isAgent = (clientFormFactor == "agent")
            self.emergencyStopStateLock.withLock { state in
                state.isAgentSessionActive = isAgent
            }
            if isAgent && isVideoStreamPaused {
                cancelWarmPauseTeardown()
                lastStartedCaptureConfig = nil
                _ = capturePipeline?.enqueueStop()
            }
            self.onAgentSessionChanged?(
                isAgent,
                activeClientPermissionTier(),
                activeClientPeerId()
            )

            print("[vela-host] ClientCapabilities form=\(formFactor) hz=\(newHz) placement=\(newPlacement.wireValue) 10bit=\(supportsHevc10Bit) 444=\(supportsHevc444) cursor=\(supportsClientCursor) stylus=\(supportsStylus) mic=\(supportsClientMic) primaries=\(colorPrimaries ?? "none") transfer=\(colorTransfer ?? "none") restoredProfile=\(restoredSavedWorkspaceProfile)")

            _ = displayManager.setRefreshHz(newHz)
            _ = displayManager.setPlacement(newPlacement)
            updateCachedDisplayBounds()
            if let deviceKey = currentClientDeviceKey, (hasExplicitPlacement || hasExplicitHz) {
                workspaceProfileStore.saveProfile(
                    forClient: deviceKey,
                    displayPlacement: hasExplicitPlacement ? newPlacement : nil,
                    targetRefreshHz: hasExplicitHz ? newHz : nil
                )
            }
            let maxKbps: UInt32 = (newHz > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
            capturePipeline?.dynamicMaxBitrateKbps = maxKbps
            _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: newHz), maxBitrateKbps: maxKbps)
            syncCursorTrackerState()

            let newColor = resolvedVideoColorMode()
            if let target = activeStreamTarget {
                if newColor != prevColor {
                    emitDisplayChanged(
                        width: target.width,
                        height: target.height,
                        scale: activeDisplayScale,
                        orientation: activeDisplayOrientation
                    )
                }
                if newHz != prevHz || newColor != prevColor || clientSupportsCursor != prevCursor {
                    if isCaptureWarmPaused {
                        cancelWarmPauseTeardown()
                        lastStartedCaptureConfig = nil
                        _ = capturePipeline?.enqueueStop()
                    }
                    startActiveCaptureStream()
                }
            }

        case let .displayPlacementControl(placementWire):
            let newPlacement = VelaDisplayPlacement(wireValue: placementWire)
            displayPlacement = newPlacement
            _ = displayManager.setPlacement(newPlacement)
            updateCachedDisplayBounds()
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, displayPlacement: newPlacement)
            }
            print("[vela-host] DisplayPlacementControl updated -> \(newPlacement.wireValue)")

        case let .refreshRateControl(targetHz):
            let prevColor = resolvedVideoColorMode()
            let newHz = VirtualDisplayManager.normalizeRefreshHz(targetHz)
            let changed = (newHz != targetRefreshHz)
            targetRefreshHz = newHz
            telemetry.setTargetRefreshHz(newHz)
            _ = displayManager.setRefreshHz(newHz)
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, targetRefreshHz: newHz)
            }
            let maxKbps: UInt32 = (newHz > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
            capturePipeline?.dynamicMaxBitrateKbps = maxKbps
            _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: newHz), maxBitrateKbps: maxKbps)
            print("[vela-host] RefreshRateControl updated -> \(newHz)Hz")
            let newColor = resolvedVideoColorMode()
            if let target = activeStreamTarget {
                if newColor != prevColor {
                    emitDisplayChanged(
                        width: target.width,
                        height: target.height,
                        scale: activeDisplayScale,
                        orientation: activeDisplayOrientation
                    )
                }
                if changed || newColor != prevColor {
                    if isCaptureWarmPaused {
                        cancelWarmPauseTeardown()
                        lastStartedCaptureConfig = nil
                        _ = capturePipeline?.enqueueStop()
                    }
                    startActiveCaptureStream()
                }
            }

        case let .videoQualityControl(colorModeWire):
            let prevColor = resolvedVideoColorMode()
            requestedColorMode = VelaVideoColorMode(wireValue: colorModeWire)
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, colorMode: requestedColorMode)
            }
            let newColor = resolvedVideoColorMode()
            print("[vela-host] VideoQualityControl updated -> requested=\(requestedColorMode.rawValue) resolved=\(newColor.rawValue)")
            if newColor != prevColor, let target = activeStreamTarget {
                emitDisplayChanged(
                    width: target.width,
                    height: target.height,
                    scale: activeDisplayScale,
                    orientation: activeDisplayOrientation
                )
                if isCaptureWarmPaused {
                    cancelWarmPauseTeardown()
                    lastStartedCaptureConfig = nil
                    _ = capturePipeline?.enqueueStop()
                }
                startActiveCaptureStream()
            }

        case let .displayTargetControl(rawTarget):
            handleDisplayTargetControl(rawTarget)

        case let .videoStreamControl(paused):
            handleVideoStreamControl(paused: paused)

        case let .gamepadConnect(slot, kind, _):
            if let status = ProtocolCodec.gamepadStatusJSON(
                slot: slot,
                connected: false,
                driverReady: false,
                kind: kind,
                message: "macOS 系统限制暂不支持原生虚拟手柄，请连接 Windows 主机使用手柄串流"
            ) {
                sendControl(status)
            }

        case .gamepadDisconnect:
            break

        case let .snapshotRequest(reqId, displayId, windowId, maxWidth, format):
            let snapDesktopState = currentDesktopState
            if MacDesktopStateMachine.shouldRejectSnapshotAsLocked(snapDesktopState) {
                if let err = ProtocolCodec.agentErrorJSON(
                    requestId: reqId,
                    code: "HOST_LOCKED",
                    message: "macOS host screen is locked (state=\(snapDesktopState.rawValue)); unlock before capturing snapshots",
                    retryable: true
                ) {
                    sendControl(err)
                }
                return
            }
            let gen = self.sessionGeneration
            let explicitDisplayId = displayId?.trimmingCharacters(in: .whitespacesAndNewlines)
            let resolvedDisplay: CGDirectDisplayID?
            if windowId != nil {
                if let explicitDisplayId, !explicitDisplayId.isEmpty {
                    let normalized = Self.normalizeDisplayTarget(explicitDisplayId)
                    if self.resolveSnapshotDisplayTarget(normalized) != nil {
                        self.lastObservedDisplayId = normalized
                    }
                }
                resolvedDisplay = nil
            } else if let target = self.resolveSnapshotDisplayTarget(displayId) {
                if let explicitDisplayId, !explicitDisplayId.isEmpty {
                    self.lastObservedDisplayId = Self.normalizeDisplayTarget(explicitDisplayId)
                }
                resolvedDisplay = target.displayID
            } else {
                if let err = ProtocolCodec.agentErrorJSON(
                    requestId: reqId,
                    code: "TARGET_NOT_FOUND",
                    message: "Requested display target '\(displayId ?? "")' is not active",
                    retryable: true
                ) {
                    sendControl(err)
                }
                return
            }
            Task.detached(priority: .userInitiated) { [weak self] in
                let result = await CapturePipeline.captureOnDemandSnapshot(
                    displayID: resolvedDisplay,
                    windowId: windowId,
                    maxWidth: maxWidth,
                    format: format
                )
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen, self.isClientConnected else { return }
                    switch result {
                    case let .success(snap):
                        // Reserved `gop_id = UInt32.max` (`SNAPSHOT_GOP_ID`) + `frame_id = reqId`
                        // reuses `StillFrame (0x02)` raw binary streaming with zero base64 bloat.
                        self.sendStill(
                            gopId: UInt32.max,
                            frameId: reqId,
                            width: snap.width,
                            height: snap.height,
                            format: snap.formatWire,
                            data: snap.data
                        )
                    case let .failure(errPayload):
                        if let err = ProtocolCodec.agentErrorJSON(
                            requestId: reqId,
                            code: errPayload.code,
                            message: errPayload.message,
                            retryable: errPayload.retryable
                        ) {
                            self.sendControl(err)
                        }
                    }
                }
            }

        case let .axTreeRequest(reqId, displayId, windowId, maxDepth, maxNodes):
            let gen = self.sessionGeneration
            if let rawDisplayId = displayId?.trimmingCharacters(in: .whitespacesAndNewlines), !rawDisplayId.isEmpty {
                let normalized = Self.normalizeDisplayTarget(rawDisplayId)
                if self.resolveSnapshotDisplayTarget(normalized) != nil {
                    self.lastObservedDisplayId = normalized
                }
            }
            let bounds = self.resolveSnapshotDisplayTarget(displayId)?.bounds ?? self.snapshotDisplayBounds()
            self.axTreeEngine.captureTree(
                windowId: windowId,
                displayBounds: bounds,
                maxDepth: maxDepth,
                maxNodes: maxNodes
            ) { [weak self] result in
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen, self.isClientConnected else { return }
                    switch result {
                    case let .success(tree):
                        if let resp = ProtocolCodec.axTreeResponseJSON(
                            requestId: reqId,
                            generation: tree.generation,
                            windowId: tree.windowId,
                            truncated: tree.truncated,
                            elapsedMs: tree.elapsedMs,
                            elements: tree.elements
                        ) {
                            self.sendControl(resp)
                        }
                    case let .failure(errPayload):
                        if let err = ProtocolCodec.agentErrorJSON(
                            requestId: reqId,
                            code: errPayload.code,
                            message: errPayload.message,
                            retryable: errPayload.retryable
                        ) {
                            self.sendControl(err)
                        }
                    }
                }
            }

        case let .axActionRequest(reqId, token, action, text):
            let gen = self.sessionGeneration
            self.axTreeEngine.performAction(token: token, action: action, text: text) { [weak self] result in
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen, self.isClientConnected else { return }
                    if result.ok {
                        self.recordRemoteInput(scheduleAutoFollow: true)
                    }
                    if let resp = ProtocolCodec.axActionResponseJSON(
                        requestId: reqId,
                        ok: result.ok,
                        errorCode: result.errorCode,
                        message: result.message,
                        retryable: result.retryable
                    ) {
                        self.sendControl(resp)
                    }
                }
            }

        case let .guideOverlay(annotations, clear):
            let bounds = resolveSnapshotDisplayTarget(lastObservedDisplayId)?.bounds ?? snapshotDisplayBounds()
            self.onGuideOverlay?(annotations, clear, bounds)

        case let .liveSessionControl(control):
            if control.active {
                sendLiveSessionEvent(
                    eventJSON: #"{"type":"error","code":"FEATURE_UNAVAILABLE","message":"Vela Live requires Vela-Pro."}"#
                )
            }

        case let .windowLocationsRequest(reqId, appFilter):
            let names = screenNamesLock.withLock { cachedScreenNames }
            let windows = inputEngine.listWindowLocations(
                virtualDisplayID: displayManager.displayID,
                screenNames: names,
                appFilter: appFilter
            )
            if let resp = ProtocolCodec.windowLocationsResponseJSON(requestId: reqId, windows: windows) {
                sendControl(resp)
            }

        case let .moveWindowToDisplay(reqId, windowId, targetDisplay, fitToDisplay):
            handleMoveWindowToDisplay(
                requestId: reqId,
                windowId: windowId,
                targetDisplay: targetDisplay,
                fitToDisplay: fitToDisplay
            )

        case let .rtcMediaCapabilities(version, maxDatagramBytes, fecSchemes, adaptiveEnabled):
            // Transport-layer `vela-transport` handles RtcMediaCapabilities negotiation natively.
            print("[vela-host] Peer RtcMediaCapabilities v\(version) maxDatagram=\(maxDatagramBytes)B fec=0x\(String(fecSchemes, radix: 16)) adaptive=\(adaptiveEnabled)")

        case let .protocolExtensionCapabilities(version, supportsDesktopStateV2, supportsDisplayGeometryV2):
            self.peerExtensionVersion = version
            self.peerSupportsDesktopStateV2 = supportsDesktopStateV2
            self.peerSupportsDisplayGeometryV2 = supportsDisplayGeometryV2
            print("[vela-host] Negotiated ProtocolExtensionCapabilities v\(version) desktopV2=\(supportsDesktopStateV2) displayGeomV2=\(supportsDisplayGeometryV2)")
            if !sentProtocolExtCapsAck {
                if let ack = ProtocolCodec.protocolExtensionCapabilitiesJSON(
                    version: ProtocolCodec.protocolExtensionVersionV5,
                    supportsDesktopStateV2: true,
                    supportsDisplayGeometryV2: true
                ) {
                    sendControl(ack)
                }
                sentProtocolExtCapsAck = true
            }
            if version >= ProtocolCodec.protocolExtensionVersionV5 && !sentMediaCapsV2 {
                let color = resolvedColorSpaceMetadata()
                if let mediaCaps = ProtocolCodec.mediaCapabilitiesV2JSON(
                    supportsUnlockedStillOverlay: nil,
                    colorRange: color.range,
                    mediaFlags: ProtocolCodec.hostMediaCapabilitiesV2Flags
                ) {
                    sendControl(mediaCaps)
                }
                sentMediaCapsV2 = true
            }
            if supportsDesktopStateV2 {
                emitDesktopStateV2IfNegotiated()
            }

        case let .mediaCapabilitiesV2(supportsUnlockedStillOverlay, colorRange, mediaFlags):
            let negotiated = mediaFlags & ProtocolCodec.hostMediaCapabilitiesV2Flags
            self.peerMediaFlags = negotiated
            print("[vela-host] Peer MediaCapabilitiesV2 unlockedStill=\(String(describing: supportsUnlockedStillOverlay)) colorRange=\(colorRange ?? "none") mediaFlags=0x\(String(negotiated, radix: 16))")

        case let .unlockSessionRequest(requestId, username, secret, autoSubmit):
            handleUnlockSessionRequest(
                requestId: requestId,
                username: username,
                secret: secret,
                autoSubmit: autoSubmit
            )

        case let .clientMediaTelemetry(mediaTelemetry):
            handleClientMediaTelemetry(mediaTelemetry)

        case let .ping(tsUs):
            let currentKbps = capturePipeline?.currentBitrateKbps ?? CapturePipeline.initialBitrateKbps
            let currentFps = UInt8(clamping: capturePipeline?.currentTargetFps ?? Int(targetRefreshHz))
            let transportRttUs = lastTransportRttUsLock.withLock { $0 }
            if let pong = ProtocolCodec.pong(tsUs: tsUs, rttUs: transportRttUs, fps: currentFps, bitrateKbps: currentKbps) {
                sendControl(pong)
            }

        case .disconnect:
            self.lastTransportRttUsLock.withLock { $0 = 0 }
            self.explicitDisconnectReceived = true
            self.clientFormFactor = ""
            self.lastObservedDisplayId = nil
            self.emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = false
                state.isAgentSessionActive = false
                state.inputBlocked = false
            }
            self.audioRoutingLock.withLock {
                self.desktopAudioRequestedByClient = true
                self.standaloneMicEnabled = false
            }
            self.clientMicReceiver.setFrameHandler(nil)
            self.clientMicReceiver.reset()
            self.capturePipeline?.setAudioEnabled(true)
            self.axTreeEngine.resetSession()
            self.onGuideOverlay?([], true, .zero)
            self.onAgentSessionChanged?(false, .fullControl, nil)
            self.pendingWindowReturnItem?.cancel()
            self.pendingWindowReturnItem = nil
            self.autoFollowWorkItem?.cancel()
            self.autoFollowWorkItem = nil
            self.cancelAntiSnatchChecks()
            self.releaseUnlockDisplayAwakeAssertion()
            self.releaseSessionSystemAwakeAssertion()
            self.stopDesktopStatePollTimer()
            self.cancelTransitioningWatchdog()
            self.cancelScStreamSelfHeal()
            self.teardownRfbBridgeNow()
            self.applySessionResourceState(.inactive, reason: "client_disconnected")
            if self.autoReturnPulledWindows {
                self.inputEngine.returnAllPulledWindows(
                    virtualBounds: self.activeVirtualDisplayBounds(),
                    synchronous: true
                )
            }
        }
    }

    private func scheduleEditableFocusProbe(clickPoint: CGPoint, fallbackYNorm: Double, displayBounds: CGRect) {
        let gen = self.sessionGeneration
        workQueue.asyncAfter(deadline: .now() + 0.07) { [weak self] in
            guard let self, self.sessionGeneration == gen else { return }
            self.inputEngine.detectEditableFocusAfterClick(
                clickPoint: clickPoint,
                fallbackYNorm: fallbackYNorm,
                displayBounds: displayBounds
            ) { [weak self] editable, yNorm in
                guard let self else { return }
                // Always report resolved Y so Trackpad Mode stays synced for smart IME upward panning;
                // Android auto-summons the soft keyboard only when `active == true`.
                if let msg = ProtocolCodec.textInputFocus(active: editable, yNorm: yNorm) {
                    self.sendControl(msg)
                }
            }
        }
    }

    private func installAppActivationObserver() {
        removeAppActivationObserver()
        let wsCenter = NSWorkspace.shared.notificationCenter
        appActivationObserver = wsCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let self,
                  let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
            let bundleId = app.bundleIdentifier ?? ""
            let appName = app.localizedName ?? ""
            let activatedPid = app.processIdentifier
            self.workQueue.async {
                if activatedPid > 0 {
                    self.windowOrchestrator.recordActivatedOrLaunchedPid(activatedPid)
                }
                if !bundleId.isEmpty || !appName.isEmpty {
                    self.emitActiveAppChanged(bundleId: bundleId, appName: appName)
                }
                self.scheduleAutoFollowCheck(delay: 0.22)
            }
        }
        appLaunchObserver = wsCenter.addObserver(
            forName: NSWorkspace.didLaunchApplicationNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let self else { return }
            let launchedPid = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier ?? 0
            self.workQueue.async {
                if launchedPid > 0 {
                    self.windowOrchestrator.recordActivatedOrLaunchedPid(launchedPid)
                }
                self.scheduleAutoFollowCheck(delay: 0.32)
            }
        }
    }

    private func removeAppActivationObserver() {
        let wsCenter = NSWorkspace.shared.notificationCenter
        if let obs = appActivationObserver {
            wsCenter.removeObserver(obs)
            appActivationObserver = nil
        }
        if let obs = appLaunchObserver {
            wsCenter.removeObserver(obs)
            appLaunchObserver = nil
        }
    }

    // MARK: - Auto-Follow Newly Opened Windows (Delegated to WindowOrchestrator)

    /// Pure check verifying that Vela's dedicated virtual display is active (distinct from the
    /// primary Mac display and non-empty).
    public static func isVirtualDisplayActive(
        displayID: CGDirectDisplayID?,
        mainDisplayID: CGDirectDisplayID = CGMainDisplayID(),
        bounds: CGRect
    ) -> Bool {
        WindowOrchestrator.isVirtualDisplayActive(displayID: displayID, mainDisplayID: mainDisplayID, bounds: bounds)
    }

    /// Returns true if a window belongs to Vela Host itself or non-user macOS system chrome
    /// that must never be auto-pulled onto the virtual display.
    public static func isExcludedAutoFollowWindow(
        pid: pid_t,
        hostPid: pid_t,
        bundleId: String,
        appName: String
    ) -> Bool {
        WindowOrchestrator.isExcludedAutoFollowWindow(pid: pid, hostPid: hostPid, bundleId: bundleId, appName: appName)
    }

    /// Pure-Swift auto-follow filter obeying macOS single-seat HID safety.
    public static func selectAutoFollowWindowIds(
        candidates: [AutoFollowWindowCandidate],
        knownWindowIds: Set<UInt32>,
        isVirtualDisplayActive: Bool,
        remoteInputAgeSec: TimeInterval,
        localPhysicalHidIdleSec: TimeInterval,
        hostPid: pid_t = ProcessInfo.processInfo.processIdentifier,
        allowedPids: Set<pid_t>? = nil
    ) -> [UInt32] {
        WindowOrchestrator.selectAutoFollowWindowIds(
            candidates: candidates,
            knownWindowIds: knownWindowIds,
            isVirtualDisplayActive: isVirtualDisplayActive,
            remoteInputAgeSec: remoteInputAgeSec,
            localPhysicalHidIdleSec: localPhysicalHidIdleSec,
            hostPid: hostPid,
            allowedPids: allowedPids
        )
    }

    /// Kernel-anchored physical Mac HID idle duration in seconds (`.hidSystemState`).
    public static func localPhysicalHidIdleSeconds() -> TimeInterval {
        InputAndAXEngine.localPhysicalHidIdleSeconds()
    }

    private func seedKnownWindowsSnapshot() {
        let virtualBounds = displayManager.currentBounds
        let candidates = WindowOrchestrator.captureOnScreenWindowCandidates(virtualBounds: virtualBounds)
        windowOrchestrator.mergeKnownWindows(candidates.map(\.windowId))
        let hostPid = ProcessInfo.processInfo.processIdentifier
        var physicalAnchors: [UInt32: (pid: pid_t, frame: CGRect)] = [:]
        for candidate in candidates {
            guard candidate.windowId != 0,
                  !candidate.isOnVirtualDisplay,
                  candidate.bounds.width >= 120,
                  candidate.bounds.height >= 80,
                  !WindowOrchestrator.isExcludedAutoFollowWindow(
                      pid: candidate.pid,
                      hostPid: hostPid,
                      bundleId: candidate.bundleId,
                      appName: candidate.appName
                  ) else {
                continue
            }
            physicalAnchors[candidate.windowId] = (candidate.pid, candidate.bounds)
        }
        inputEngine.mergeSessionPhysicalAnchors(physicalAnchors)
    }

    internal func activeVirtualDisplayBounds() -> CGRect? {
        guard let vd = displayManager.displayID else { return nil }
        let b = CGDisplayBounds(vd)
        return (b.width > 1 && b.height > 1) ? b : nil
    }

    /// Resolves the active target display `(displayId, displayID, bounds)` for window pull/focus/
    /// return/list operations across BOTH virtual and physical displays.
    internal func activeWindowTargetBoundsAndId() -> (displayId: String, displayID: CGDirectDisplayID, bounds: CGRect)? {
        if activeDisplayTargetId == "virtual" {
            guard let vd = displayManager.displayID else { return nil }
            let bounds = displayManager.currentBounds
            guard bounds.width > 1 && bounds.height > 1 else { return nil }
            return ("virtual", vd, bounds)
        }
        let target = snapshotDisplayTarget()
        guard target.bounds.width > 1 && target.bounds.height > 1 else { return nil }
        return (activeDisplayTargetId, target.displayID, target.bounds)
    }

    internal func setActiveDisplayTargetForTest(
        _ displayId: String,
        bounds: CGRect,
        displayID: CGDirectDisplayID
    ) {
        activeDisplayTargetId = displayId
        updateCachedDisplayBounds(bounds, displayID: displayID)
    }

    private func cancelAntiSnatchChecks() {
        for item in antiSnatchWorkItems {
            item.cancel()
        }
        antiSnatchWorkItems.removeAll()
    }

    private func scheduleMacOSWindowSnatchGuard(
        preConnectFrames: [UInt32: (pid: pid_t, frame: CGRect)],
        generation: UInt64
    ) {
        cancelAntiSnatchChecks()
        guard !preConnectFrames.isEmpty else { return }
        let delays: [TimeInterval] = [0.25, 0.80]
        for delay in delays {
            let item = DispatchWorkItem { [weak self] in
                guard let self,
                      self.isClientConnected,
                      self.sessionGeneration == generation,
                      !Self.isScreenLocked(),
                      self.activeDisplayTargetId == "virtual",
                      let vBounds = self.activeVirtualDisplayBounds() else { return }
                // Never interfere if the local physical Mac user is currently dragging a window.
                if CGEventSource.buttonState(.hidSystemState, button: .left) {
                    return
                }
                let candidates = WindowOrchestrator.captureOnScreenWindowCandidates(virtualBounds: vBounds)
                let snatched = WindowOrchestrator.selectMacOSSnatchedWindowsToRestore(
                    preConnectPhysicalFrames: preConnectFrames,
                    currentCandidates: candidates,
                    explicitlyPulledWindowIds: self.inputEngine.pulledWindowIds()
                )
                guard !snatched.isEmpty else { return }
                for win in snatched {
                    print("[vela-host] Restoring macOS-migrated window #\(win.windowId) back to physical display")
                    self.inputEngine.restoreWindowToFrame(
                        windowId: win.windowId,
                        pid: win.pid,
                        targetFrame: win.originalFrame,
                        virtualBounds: vBounds
                    )
                }
                self.scheduleWindowListRefresh()
                self.workQueue.asyncAfter(deadline: .now() + 0.50) { [weak self] in
                    guard let self, self.isClientConnected, self.sessionGeneration == generation else { return }
                    self.sendWindowListAndMissingIcons()
                }
            }
            antiSnatchWorkItems.append(item)
            workQueue.asyncAfter(deadline: .now() + delay, execute: item)
        }
    }

    private func baselineKnownWindowsIfRemoteWasIdle() {
        guard activeDisplayTargetId == "virtual",
              windowOrchestrator.isRemoteInputIdle(),
              isClientConnected,
              !Self.isScreenLocked(),
              autoFollowWorkItem == nil else { return }
        let virtualBounds = displayManager.currentBounds
        guard Self.isVirtualDisplayActive(
            displayID: displayManager.displayID,
            mainDisplayID: CGMainDisplayID(),
            bounds: virtualBounds
        ) else { return }
        let existing = WindowOrchestrator.captureOnScreenWindowCandidates(virtualBounds: virtualBounds)
        windowOrchestrator.mergeKnownWindows(existing.map(\.windowId))
    }

    private func recordRemoteInput(scheduleAutoFollow: Bool, delay: TimeInterval = 0.28) {
        windowOrchestrator.recordRemoteInput()
        if scheduleAutoFollow {
            scheduleAutoFollowCheck(delay: delay)
        }
    }

    private func scheduleAutoFollowCheck(delay: TimeInterval = 0.28) {
        guard activeDisplayTargetId == "virtual", isClientConnected, !Self.isScreenLocked() else { return }
        autoFollowWorkItem?.cancel()
        let gen = self.sessionGeneration
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.sessionGeneration == gen else { return }
            self.autoFollowWorkItem = nil
            self.autoFollowNewlyOpenedWindowsIfNeeded()
        }
        autoFollowWorkItem = item
        workQueue.asyncAfter(deadline: .now() + delay, execute: item)
    }

    private func autoFollowNewlyOpenedWindowsIfNeeded() {
        guard activeDisplayTargetId == "virtual", isClientConnected, !Self.isScreenLocked() else { return }
        let virtualBounds = displayManager.currentBounds
        let virtualActive = Self.isVirtualDisplayActive(
            displayID: displayManager.displayID,
            mainDisplayID: CGMainDisplayID(),
            bounds: virtualBounds
        )
        guard virtualActive else { return }

        let candidates = WindowOrchestrator.captureOnScreenWindowCandidates(virtualBounds: virtualBounds)
        let toPull = windowOrchestrator.evaluateAutoFollow(
            candidates: candidates,
            isVirtualDisplayActive: virtualActive,
            localPhysicalHidIdleSec: Self.localPhysicalHidIdleSeconds(),
            frontmostPid: NSWorkspace.shared.frontmostApplication?.processIdentifier
        )

        guard !toPull.isEmpty else { return }
        for wid in toPull {
            print("[vela-host] Auto-following newly opened window #\(wid) onto virtual display")
            inputEngine.pullWindowToVirtualDisplay(windowId: wid, virtualBounds: virtualBounds)
        }
        scheduleWindowListRefresh()
        let gen = self.sessionGeneration
        workQueue.asyncAfter(deadline: .now() + 0.45) { [weak self] in
            guard let self, self.isClientConnected, self.sessionGeneration == gen else { return }
            self.sendWindowListAndMissingIcons()
        }
    }

    private static let nativeWakeAssertionState = OSAllocatedUnfairLock<(id: IOPMAssertionID, generation: UInt64)>(
        initialState: (0, 0)
    )

    /// Declares native local user activity via IOKit (`IOPMAssertionDeclareUserActivity`,
    /// equivalent to `caffeinate -u`) so a sleeping Mac display & screensaver wake immediately
    /// before RFB lock-screen unlock and post-unlock capture run.
    /// Holds the assertion briefly (`2.0s`) instead of releasing synchronously on the same microsecond
    /// so `powerd` / WindowServer reliably completes display wake.
    public static func wakeDisplayNatively() {
        var assertionID: IOPMAssertionID = 0
        let status = IOPMAssertionDeclareUserActivity(
            "Vela Remote Unlock Display Wake" as CFString,
            kIOPMUserActiveLocal,
            &assertionID
        )
        guard status == kIOReturnSuccess && assertionID != 0 else { return }
        let capturedAssertionID = assertionID
        let (previousID, gen) = nativeWakeAssertionState.withLock { state -> (IOPMAssertionID, UInt64) in
            let prev = state.id
            state.generation &+= 1
            state.id = capturedAssertionID
            return (prev, state.generation)
        }
        if previousID != 0 {
            IOPMAssertionRelease(previousID)
        }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 2.0) {
            let toRelease = nativeWakeAssertionState.withLock { state -> IOPMAssertionID in
                guard state.generation == gen else { return 0 }
                let id = state.id
                state.id = 0
                return id
            }
            if toRelease != 0 {
                IOPMAssertionRelease(toRelease)
            }
        }
    }

    /// Holds a **session-bound** IOKit `kIOPMAssertionTypePreventUserIdleDisplaySleep` assertion
    /// continuously while a remote client is connected to the Lock Screen (eliminating the legacy
    /// 30s expiring display-sleep cliff). Released deterministically on unlock promotion, client
    /// disconnect, or host stop.
    private func holdLockScreenAwakeAssertion() {
        holdSessionSystemAwakeAssertion()
        unlockAssertionLock.withLock {
            unlockDisplayAssertionTimer?.cancel()
            unlockDisplayAssertionTimer = nil
            unlockAssertionGeneration &+= 1
            if unlockDisplayAssertionID == 0 {
                var newID: IOPMAssertionID = 0
                let status = IOPMAssertionCreateWithName(
                    kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
                    IOPMAssertionLevel(kIOPMAssertionLevelOn),
                    "Vela Remote Lock Screen Display Keep-Awake" as CFString,
                    &newID
                )
                if status == kIOReturnSuccess && newID != 0 {
                    unlockDisplayAssertionID = newID
                }
            }
        }
    }

    /// Immediately releases any held lock-screen display keep-awake `IOPMAssertionID`.
    private func releaseUnlockDisplayAwakeAssertion(expectedGeneration: UInt64? = nil) {
        let idToRelease: IOPMAssertionID = unlockAssertionLock.withLock {
            if let expected = expectedGeneration, unlockAssertionGeneration != expected {
                return 0
            }
            unlockDisplayAssertionTimer?.cancel()
            unlockDisplayAssertionTimer = nil
            let id = unlockDisplayAssertionID
            unlockDisplayAssertionID = 0
            return id
        }
        if idToRelease != 0 {
            IOPMAssertionRelease(idToRelease)
        }
    }

    /// Holds an active IOKit `kIOPMAssertionTypePreventUserIdleSystemSleep` assertion while any
    /// remote client is connected (preventing closed-clamshell AC / DarkWake sleep drops) and
    /// releases it immediately when disconnected for zero idle battery tax.
    private func holdSessionSystemAwakeAssertion() {
        unlockAssertionLock.withLock {
            guard sessionSystemAssertionID == 0 else { return }
            var newID: IOPMAssertionID = 0
            let status = IOPMAssertionCreateWithName(
                kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
                IOPMAssertionLevel(kIOPMAssertionLevelOn),
                "Vela Active Remote Session System Keep-Awake" as CFString,
                &newID
            )
            if status == kIOReturnSuccess && newID != 0 {
                sessionSystemAssertionID = newID
            }
        }
    }

    /// Releases the connected-session system-sleep assertion immediately on disconnect or host stop.
    private func releaseSessionSystemAwakeAssertion() {
        let idToRelease: IOPMAssertionID = unlockAssertionLock.withLock {
            let id = sessionSystemAssertionID
            sessionSystemAssertionID = 0
            return id
        }
        if idToRelease != 0 {
            IOPMAssertionRelease(idToRelease)
        }
    }

    /// Holds active IOKit display & system sleep assertions while a remote client is actively
    /// connected and unlocked so macOS does not unexpectedly sleep/lock mid-session.
    private func holdSessionDisplayAwakeAssertion() {
        holdSessionSystemAwakeAssertion()
        unlockAssertionLock.withLock {
            guard sessionDisplayAssertionID == 0 else { return }
            var newID: IOPMAssertionID = 0
            let status = IOPMAssertionCreateWithName(
                kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
                IOPMAssertionLevel(kIOPMAssertionLevelOn),
                "Vela Active Remote Session Display Keep-Awake" as CFString,
                &newID
            )
            if status == kIOReturnSuccess && newID != 0 {
                sessionDisplayAssertionID = newID
            }
        }
    }

    /// Releases the active-session display keep-awake `IOPMAssertionID` (on disconnect, warm pause,
    /// screen lock, or host stop) so normal macOS display sleep resumes when no client is active.
    private func releaseSessionDisplayAwakeAssertion() {
        let idToRelease: IOPMAssertionID = unlockAssertionLock.withLock {
            let id = sessionDisplayAssertionID
            sessionDisplayAssertionID = 0
            return id
        }
        if idToRelease != 0 {
            IOPMAssertionRelease(idToRelease)
        }
    }

    /// Returns true if the current macOS GUI session is locked (`loginwindow` active).
    public static func isScreenLocked() -> Bool {
        MacDesktopSystemProbe.isScreenLocked()
    }

    private var currentDesktopState: VelaDesktopStateKind {
        desktopStateMachine.currentState
    }

    private func captureCurrentDesktopSnapshot(screenSharingAvailable: Bool? = nil) -> MacDesktopSystemSnapshot {
        let sharingOk = screenSharingAvailable ?? cachedScreenSharingAvailable
        if let provider = systemSnapshotProviderForTest {
            return provider(sharingOk, activeDisplayTargetId)
        }
        return MacDesktopSystemProbe.captureLiveSnapshot(
            screenSharingAvailable: sharingOk,
            activeDisplayTargetId: activeDisplayTargetId,
            suggestedUsername: NSUserName()
        )
    }

    @discardableResult
    private func refreshDesktopStateOnWorkQueue(
        snapshot overrideSnapshot: MacDesktopSystemSnapshot? = nil,
        emitIfChanged: Bool
    ) -> MacDesktopStateMachine.EvaluationOutcome {
        let snap = overrideSnapshot ?? captureCurrentDesktopSnapshot()
        let outcome = desktopStateMachine.evaluate(
            snapshot: snap,
            nowUptime: ProcessInfo.processInfo.systemUptime
        )
        fastDesktopStateLock.withLock { $0 = outcome.state }
        syncClipboardForDesktopState(outcome.state)
        if emitIfChanged && outcome.stateChanged && isClientConnected {
            emitDesktopStateAndLegacyLock(refreshSharingIfLocked: outcome.state == .locked || outcome.state == .accessDenied || outcome.state == .preLogon)
        }
        return outcome
    }

    private func syncClipboardForDesktopState(_ state: VelaDesktopStateKind) {
        if !MacDesktopStateMachine.allowsPasteboardAccess(state) {
            clipboardSync?.stopMonitoring()
        } else if isClientConnected && !isVideoStreamPaused && sessionResourceState == .active {
            clipboardSync?.startMonitoring()
        }
    }

    private func emitDesktopStateV2IfNegotiated() {
        guard peerSupportsDesktopStateV2 else { return }
        let wireState = desktopStateMachine.makeWireState(peerExtensionVersion: peerExtensionVersion)
        if let data = ProtocolCodec.desktopStateV2JSON(wireState) {
            sendControl(data)
        }
    }

    private func emitDesktopStateAndLegacyLock(refreshSharingIfLocked: Bool) {
        emitDesktopStateV2IfNegotiated()
        let legacy = desktopStateMachine.legacyScreenLockState()
        let gen = self.sessionGeneration
        if let payload = ProtocolCodec.screenLockState(
            locked: legacy.locked,
            screenSharingAvailable: legacy.screenSharingAvailable,
            suggestedUsername: legacy.suggestedUsername.isEmpty ? NSUserName() : legacy.suggestedUsername
        ) {
            self.sendControl(payload)
        }
        if refreshSharingIfLocked && legacy.locked {
            refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration: gen, locked: true)
        }
    }

    private func startDesktopStatePollTimer() {
        stopDesktopStatePollTimer()
        let src = DispatchSource.makeTimerSource(queue: desktopStatePollQueue)
        src.schedule(
            deadline: .now() + .milliseconds(Self.desktopStatePollIntervalMs),
            repeating: .milliseconds(Self.desktopStatePollIntervalMs),
            leeway: .milliseconds(50)
        )
        src.setEventHandler { [weak self] in
            guard let self else { return }
            let targetId = self.activeDisplayTargetId
            let sharingOk = self.workQueue.sync { self.cachedScreenSharingAvailable }
            let snap: MacDesktopSystemSnapshot
            if let provider = self.systemSnapshotProviderForTest {
                snap = provider(sharingOk, targetId)
            } else {
                snap = MacDesktopSystemProbe.captureLiveSnapshot(
                    screenSharingAvailable: sharingOk,
                    activeDisplayTargetId: targetId,
                    suggestedUsername: NSUserName()
                )
            }
            let isPausedRfb = self.rfbBridgeLock.withLock {
                guard let bridge = self.rfbBridgeStorage else { return false }
                return bridge.isConnected && bridge.isPaused
            }
            let localHidIdle: TimeInterval
            if isPausedRfb {
                if let testProvider = self.localHidIdleProviderForTest {
                    localHidIdle = testProvider()
                } else if self.systemSnapshotProviderForTest != nil {
                    localHidIdle = .greatestFiniteMagnitude
                } else {
                    localHidIdle = InputAndAXEngine.localPhysicalHidIdleSeconds()
                }
            } else {
                localHidIdle = .greatestFiniteMagnitude
            }
            self.workQueue.async { [weak self] in
                guard let self, self.isClientConnected else { return }
                let outcome = self.refreshDesktopStateOnWorkQueue(snapshot: snap, emitIfChanged: true)
                if outcome.stateChanged {
                    self.syncCursorTrackerState()
                    if outcome.previousState == .transitioning && MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state) {
                        self.finishPostUnlockPromotionEffects()
                    }
                }
                if Self.shouldReleasePausedRfbKeepAliveOnLocalHid(
                    isRfbConnectedAndPaused: isPausedRfb,
                    desktopState: outcome.state,
                    localPhysicalHidIdleSeconds: localHidIdle
                ) {
                    VelaDiagnosticLog.log(
                        "rfb",
                        "Local Mac HID detected (idle=\(String(format: "%.2f", localHidIdle))s); releasing paused loopback RFB to restore physical displays"
                    )
                    self.teardownRfbBridgeNow()
                    Self.wakeDisplayNatively()
                    let gen = self.sessionGeneration
                    self.workQueue.asyncAfter(deadline: .now() + 0.40) { [weak self] in
                        guard let self, self.isClientConnected, self.sessionGeneration == gen else { return }
                        DispatchQueue.main.async { [weak self] in
                            self?.refreshScreenNamesCacheOnMain()
                        }
                        self.emitHostDisplaysUpdate()
                    }
                }
            }
        }
        desktopStatePollTimer = src
        src.resume()
    }

    private func stopDesktopStatePollTimer() {
        desktopStatePollTimer?.setEventHandler {}
        desktopStatePollTimer?.cancel()
        desktopStatePollTimer = nil
    }

    private func cancelTransitioningWatchdog() {
        transitioningWatchdogItem?.cancel()
        transitioningWatchdogItem = nil
    }

    private func scheduleTransitioningWatchdog(generation: UInt64, desktopEpoch: UInt64) {
        cancelTransitioningWatchdog()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.transitioningWatchdogItem = nil
            guard self.isClientConnected,
                  self.sessionGeneration == generation,
                  self.desktopStateMachine.isTransitioning,
                  self.desktopStateMachine.desktopEpoch == desktopEpoch else { return }
            self.completePostUnlockTransitionIfNeeded(reason: "watchdog_1.5s")
        }
        transitioningWatchdogItem = item
        workQueue.asyncAfter(
            deadline: .now() + MacDesktopStateMachine.defaultTransitionWatchdogSec,
            execute: item
        )
    }

    private func completePostUnlockTransitionIfNeeded(reason: String) {
        guard desktopStateMachine.isTransitioning else { return }
        cancelTransitioningWatchdog()
        let snap = captureCurrentDesktopSnapshot()
        let outcome = desktopStateMachine.markPostUnlockKeyframeArrived(
            snapshot: snap,
            nowUptime: ProcessInfo.processInfo.systemUptime
        )
        fastDesktopStateLock.withLock { $0 = outcome.state }
        print("[vela-host] Post-unlock Transitioning promoted -> \(outcome.state.rawValue) (reason=\(reason))")
        VelaDiagnosticLog.log("session", "Post-unlock Transitioning promoted -> \(outcome.state.rawValue) reason=\(reason)")
        if MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state) {
            finishPostUnlockPromotionEffects()
        }
        if isClientConnected {
            emitDesktopStateAndLegacyLock(refreshSharingIfLocked: false)
        }
    }

    private func finishPostUnlockPromotionEffects() {
        releaseUnlockDisplayAwakeAssertion()
        if isClientConnected && !isVideoStreamPaused {
            applySessionResourceState(.active, reason: "post_unlock_promoted")
            syncClipboardForDesktopState(currentDesktopState)
        }
        syncCursorTrackerState()
    }

    private func teardownVirtualDisplayForLockIfNeeded() {
        guard displayManager.displayID != nil else { return }
        let virtualBoundsBeforeTeardown = activeVirtualDisplayBounds()
        if autoReturnPulledWindows {
            inputEngine.returnAllPulledWindows(
                virtualBounds: virtualBoundsBeforeTeardown,
                synchronous: true
            )
        }
        inputEngine.reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: virtualBoundsBeforeTeardown)
        displayManager.teardownNow()
        onVirtualDisplayTeardownForTest?()
    }

    // MARK: - Loopback RFB Unlock Bridge Helpers

    private static func rfbButtonMaskBit(for button: VelaMouseButton) -> UInt8 {
        switch button {
        case .left: return 0x01
        case .middle: return 0x02
        case .right: return 0x04
        }
    }

    private func activeUnpausedRfbBridge() -> (any MacLoopbackRfbTransporting)? {
        rfbBridgeLock.withLock {
            guard let bridge = rfbBridgeStorage, bridge.isConnected, !bridge.isPaused else { return nil }
            return bridge
        }
    }

    private func pauseRfbBridgeIfConnected() {
        let bridge = rfbBridgeLock.withLock { rfbBridgeStorage }
        if let bridge, bridge.isConnected {
            _ = bridge.setPaused(true)
            rfbButtonMaskLock.withLock { $0 = 0 }
        }
    }

    private func teardownRfbBridgeNow() {
        rfbLazyDisconnectItem?.cancel()
        rfbLazyDisconnectItem = nil
        rfbButtonMaskLock.withLock { $0 = 0 }
        let toClose: (any MacLoopbackRfbTransporting)? = rfbBridgeLock.withLock {
            let b = rfbBridgeStorage
            rfbBridgeStorage = nil
            return b
        }
        toClose?.disconnect()
    }

    private func scheduleLazyRfbDisconnect(afterSeconds: TimeInterval) {
        let hasRfb = rfbBridgeLock.withLock { rfbBridgeStorage != nil }
        guard hasRfb else { return }
        rfbLazyDisconnectItem?.cancel()
        let gen = sessionGeneration
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.rfbLazyDisconnectItem = nil
            guard !self.isClientConnected, self.sessionGeneration == gen else { return }
            print("[vela-host] Reconnect grace elapsed; disconnecting kept-alive loopback RFB session")
            self.teardownRfbBridgeNow()
        }
        rfbLazyDisconnectItem = item
        workQueue.asyncAfter(deadline: .now() + afterSeconds, execute: item)
    }

    private func sendUnlockResponse(requestId: UInt32, accepted: Bool, errorCode: String?, message: String) {
        if let payload = ProtocolCodec.unlockSessionResponseJSON(
            requestId: requestId,
            accepted: accepted,
            errorCode: errorCode,
            message: message
        ) {
            sendControl(payload)
        }
    }

    /// Handles `ControlMessage::UnlockSessionRequest (64)` via host-side loopback RFB (`127.0.0.1:5900`).
    /// NEVER logs `secret` under any code path.
    private func handleUnlockSessionRequest(
        requestId: UInt32,
        username: String,
        secret: String,
        autoSubmit: Bool
    ) {
        let state = currentDesktopState
        if MacDesktopStateMachine.allowsNormalUserSessionInput(state) {
            sendUnlockResponse(
                requestId: requestId,
                accepted: false,
                errorCode: "HOST_NOT_LOCKED",
                message: "远程 Mac 当前未处于锁屏状态"
            )
            return
        }

        let sharingOk = screenSharingProbeForTest?() ?? Self.isScreenSharingAvailable()
        cachedScreenSharingAvailable = sharingOk
        if !sharingOk {
            _ = refreshDesktopStateOnWorkQueue(emitIfChanged: true)
            sendUnlockResponse(
                requestId: requestId,
                accepted: false,
                errorCode: "SCREEN_SHARING_DISABLED",
                message: "请先在 Mac 系统设置 → 通用 → 共享中开启「屏幕共享」"
            )
            return
        }

        let trimmedUser = username.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedUsername = trimmedUser.isEmpty ? NSUserName() : trimmedUser
        Self.wakeDisplayNatively()
        holdLockScreenAwakeAssertion()

        if let existing = rfbBridgeLock.withLock({ rfbBridgeStorage }), existing.isConnected {
            _ = existing.setPaused(false)
            if autoSubmit && !secret.isEmpty {
                let typed = existing.typeUnlockPassword(secret)
                sendUnlockResponse(
                    requestId: requestId,
                    accepted: typed,
                    errorCode: typed ? nil : "UNLOCK_FAILED",
                    message: typed ? "已提交远程解锁密码" : "无法向锁屏会话提交密码"
                )
            } else {
                sendUnlockResponse(
                    requestId: requestId,
                    accepted: true,
                    errorCode: nil,
                    message: "屏幕共享锁屏预览已就绪"
                )
            }
            return
        }

        let bridge: any MacLoopbackRfbTransporting = rfbBridgeFactoryForTest?() ?? MacLoopbackRfbBridge()
        let prevBridge: (any MacLoopbackRfbTransporting)? = rfbBridgeLock.withLock {
            let old = rfbBridgeStorage
            rfbBridgeStorage = bridge
            return old
        }
        prevBridge?.disconnect()

        let gen = sessionGeneration
        bridge.connect(
            username: resolvedUsername,
            password: secret,
            onFrame: { [weak self] width, height, jpegData in
                guard let self else { return }
                let liveState = self.fastDesktopStateLock.withLock { $0 }
                guard !MacDesktopStateMachine.allowsNormalUserSessionInput(liveState) else { return }
                self.workQueue.async { [weak self] in
                    guard let self,
                          self.isClientConnected,
                          self.sessionGeneration == gen,
                          !MacDesktopStateMachine.allowsNormalUserSessionInput(self.currentDesktopState) else { return }
                    self.rfbStillFrameSeq &+= 1
                    let frameId = max(1, self.rfbStillFrameSeq)
                    self.sendStill(
                        gopId: Self.lockScreenStillGopId,
                        frameId: frameId,
                        width: width,
                        height: height,
                        format: VelaStillFormat.jpeg.wireId,
                        data: jpegData
                    )
                }
            },
            onDisconnected: { [weak self] _ in
                self?.workQueue.async { [weak self] in
                    guard let self else { return }
                    self.rfbBridgeLock.withLock {
                        if self.rfbBridgeStorage === bridge {
                            self.rfbBridgeStorage = nil
                        }
                    }
                    self.rfbButtonMaskLock.withLock { $0 = 0 }
                }
            },
            completion: { [weak self] result in
                guard let self else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.isClientConnected, self.sessionGeneration == gen else { return }
                    switch result {
                    case .success:
                        if autoSubmit && !secret.isEmpty {
                            let typed = bridge.typeUnlockPassword(secret)
                            self.sendUnlockResponse(
                                requestId: requestId,
                                accepted: typed,
                                errorCode: typed ? nil : "UNLOCK_FAILED",
                                message: typed ? "已通过本机屏幕共享提交解锁" : "已连接屏幕共享，但密码输入失败"
                            )
                        } else {
                            self.sendUnlockResponse(
                                requestId: requestId,
                                accepted: true,
                                errorCode: nil,
                                message: "已连接本机屏幕共享锁屏预览"
                            )
                        }
                    case let .failure(err):
                        self.rfbBridgeLock.withLock {
                            if self.rfbBridgeStorage === bridge {
                                self.rfbBridgeStorage = nil
                            }
                        }
                        self.sendUnlockResponse(
                            requestId: requestId,
                            accepted: false,
                            errorCode: err.errorCode,
                            message: err.userMessage
                        )
                    }
                }
            }
        )
    }

    // MARK: - Bounded SCStream Self-Heal

    private func cancelScStreamSelfHeal() {
        scStreamSelfHealWorkItem?.cancel()
        scStreamSelfHealWorkItem = nil
    }

    /// Returns `true` when a post-unlock paused Loopback RFB (`screensharingd`) keep-alive
    /// should be released because the user physically walked up to the Mac and pressed local
    /// hardware keyboard/mouse/trackpad input. Releasing `screensharingd` drops macOS's
    /// remote-unlock display curtain so the physical Built-in/HDMI monitors light up immediately.
    public static func shouldReleasePausedRfbKeepAliveOnLocalHid(
        isRfbConnectedAndPaused: Bool,
        desktopState: VelaDesktopStateKind,
        localPhysicalHidIdleSeconds: TimeInterval,
        thresholdSec: TimeInterval = 1.0
    ) -> Bool {
        isRfbConnectedAndPaused
            && MacDesktopStateMachine.allowsNormalUserSessionInput(desktopState)
            && localPhysicalHidIdleSeconds >= 0
            && localPhysicalHidIdleSeconds < thresholdSec
    }

    /// Classifies ScreenCaptureKit TCC permission denial errors that require user action
    /// rather than automatic retry or virtual-display fallback.
    public static func isTccCaptureError(_ error: NSError) -> Bool {
        let desc = error.localizedDescription.lowercased()
        return error.code == -3801
            || desc.contains("declined")
            || desc.contains("permission")
            || desc.contains("tcc")
    }

    /// Classifies `SCStreamError.userStopped` (`-3817`), where the user explicitly stopped
    /// screen capture from macOS Control Center / menu bar and Vela must not fight them.
    public static func isUserStoppedCaptureError(_ error: NSError) -> Bool {
        let desc = error.localizedDescription.lowercased()
        return error.code == -3817
            || desc.contains("user stopped")
            || desc.contains("用户已停止")
    }

    /// Classifies transient or sleeping/proxy-display capture failures (for example macOS
    /// `CoreGraphicsErrorDomain code=1003` where WindowServer reports
    /// `WSDisplayStreamGetDisplay: display = NULL` on a sleeping or `screensharingd` proxy display,
    /// or `SCStreamErrorDomain code=-3815` when a display disappears).
    public static func isNonCapturableDisplayError(_ error: NSError) -> Bool {
        if isTccCaptureError(error) || isUserStoppedCaptureError(error) {
            return false
        }
        if error.domain == "CoreGraphicsErrorDomain" && error.code == 1003 {
            return true
        }
        if error.code == -3815 {
            return true
        }
        let desc = error.localizedDescription.lowercased()
        let reason = (error.userInfo[NSLocalizedFailureReasonErrorKey] as? String)?.lowercased() ?? ""
        return desc.contains("start stream failed")
            || reason.contains("stream is nil")
            || desc.contains("找不到任何要捕捉的显示器")
    }

    public static func shouldSelfHealCaptureError(_ error: NSError) -> Bool {
        !isTccCaptureError(error) && !isUserStoppedCaptureError(error)
    }

    public static func shouldFallbackToVirtualOnCaptureFailure(
        error: NSError,
        attemptNumber: Int,
        activeDisplayTargetId: String,
        virtualSupported: Bool
    ) -> Bool {
        attemptNumber >= 2
            && isNonCapturableDisplayError(error)
            && activeDisplayTargetId != "virtual"
            && virtualSupported
    }

    private func handleCaptureStreamStoppedWithError(displayID: CGDirectDisplayID, error: NSError) {
        handleCaptureStreamFailedOnWorkQueue(displayID: displayID, error: error, source: "stream_stopped")
    }

    private func handleCaptureStreamFailedOnWorkQueue(
        displayID: CGDirectDisplayID,
        error: NSError,
        source: String
    ) {
        lastStartedCaptureConfig = nil
        guard Self.shouldSelfHealCaptureError(error),
              isClientConnected,
              !isVideoStreamPaused,
              MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState)
                || currentDesktopState == .transitioning else {
            return
        }
        guard scStreamSelfHealAttempt < Self.scStreamSelfHealDelaysSec.count else {
            VelaDiagnosticLog.log(
                "capture",
                level: "ERROR",
                "SCStream self-heal exhausted (\(Self.scStreamSelfHealDelaysSec.count) retries) source=\(source) displayID=\(displayID) domain=\(error.domain) code=\(error.code)"
            )
            return
        }
        let delay = Self.scStreamSelfHealDelaysSec[scStreamSelfHealAttempt]
        scStreamSelfHealAttempt += 1
        let attemptNum = scStreamSelfHealAttempt
        let gen = sessionGeneration
        VelaDiagnosticLog.log(
            "capture",
            level: "WARN",
            "Scheduling SCStream self-heal attempt \(attemptNum)/\(Self.scStreamSelfHealDelaysSec.count) in \(delay)s source=\(source) displayID=\(displayID) domain=\(error.domain) code=\(error.code)"
        )
        cancelScStreamSelfHeal()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.scStreamSelfHealWorkItem = nil
            guard self.isClientConnected,
                  self.sessionGeneration == gen,
                  !self.isVideoStreamPaused,
                  MacDesktopStateMachine.allowsNormalUserSessionInput(self.currentDesktopState)
                    || self.currentDesktopState == .transitioning,
                  self.activeStreamTarget != nil else { return }

            Self.wakeDisplayNatively()

            if Self.shouldFallbackToVirtualOnCaptureFailure(
                error: error,
                attemptNumber: attemptNum,
                activeDisplayTargetId: self.activeDisplayTargetId,
                virtualSupported: Self.isVirtualDisplaySupported()
            ) {
                VelaDiagnosticLog.log(
                    "capture",
                    level: "WARN",
                    "Display \(displayID) remained uncapturable (domain=\(error.domain) code=\(error.code)); falling back to CGVirtualDisplay"
                )
                let activated = self.activateDisplayTarget(
                    "virtual",
                    virtualSpec: self.requestedVirtualSpec,
                    allowVirtualFallback: true
                )
                self.activeDisplayTargetId = activated.targetId
                self.activeDisplayID = activated.displayID
                self.updateCachedDisplayBounds(activated.bounds, displayID: activated.displayID)
                self.activeStreamTarget = (activated.displayID, activated.streamWidth, activated.streamHeight, self.currentCodec)
                self.activeDisplayScale = activated.scale
                self.activeDisplayOrientation = activated.orientation
                self.emitDisplayChanged(
                    width: activated.streamWidth,
                    height: activated.streamHeight,
                    scale: activated.scale,
                    orientation: activated.orientation
                )
                self.emitHostDisplaysUpdate()
            } else if self.activeDisplayTargetId != "virtual" {
                // Re-resolve active physical target in case waking replaced a sleep-proxy displayID.
                let refreshed = self.activateDisplayTarget(
                    self.activeDisplayTargetId,
                    virtualSpec: self.requestedVirtualSpec,
                    allowVirtualFallback: true
                )
                if refreshed.displayID != self.activeDisplayID || refreshed.targetId != self.activeDisplayTargetId {
                    self.activeDisplayTargetId = refreshed.targetId
                    self.activeDisplayID = refreshed.displayID
                    self.updateCachedDisplayBounds(refreshed.bounds, displayID: refreshed.displayID)
                    self.activeStreamTarget = (refreshed.displayID, refreshed.streamWidth, refreshed.streamHeight, self.currentCodec)
                    self.activeDisplayScale = refreshed.scale
                    self.activeDisplayOrientation = refreshed.orientation
                    self.emitDisplayChanged(
                        width: refreshed.streamWidth,
                        height: refreshed.streamHeight,
                        scale: refreshed.scale,
                        orientation: refreshed.orientation
                    )
                    self.emitHostDisplaysUpdate()
                }
            }
            self.startActiveCaptureStream(forceRestart: true)
        }
        scStreamSelfHealWorkItem = item
        workQueue.asyncAfter(deadline: .now() + delay, execute: item)
    }

    /// Fast non-blocking loopback probe (<100ms) checking whether macOS Screen Sharing (RFB :5900)
    /// is enabled via launchd socket activation or an active `screensharingd` listener.
    public static func isScreenSharingAvailable(timeoutMs: Int32 = 120) -> Bool {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { close(fd) }

        let flags = fcntl(fd, F_GETFL, 0)
        _ = fcntl(fd, F_SETFL, flags | O_NONBLOCK)

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = UInt16(5900).bigEndian
        addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))

        let connRes = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        if connRes != 0 && errno != EINPROGRESS {
            return false
        }

        var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
        guard poll(&pfd, 1, timeoutMs) > 0, (pfd.revents & Int16(POLLOUT)) != 0 else {
            return false
        }
        var soErr: Int32 = 0
        var soLen = socklen_t(MemoryLayout<Int32>.size)
        guard getsockopt(fd, SOL_SOCKET, SO_ERROR, &soErr, &soLen) == 0, soErr == 0 else {
            return false
        }

        // Wait briefly for the full 12-byte "RFB xxx.yyy\n" banner so launchd really hands off
        // to screensharingd and closing the probe socket sends a clean FIN instead of TCP RST.
        var rfd = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
        guard poll(&rfd, 1, max(timeoutMs, 250)) > 0 else { return true }
        var buf = [UInt8](repeating: 0, count: 12)
        let n = recv(fd, &buf, buf.count, 0)
        if n >= 4 {
            return buf[0] == 0x52 && buf[1] == 0x46 && buf[2] == 0x42 && buf[3] == 0x20 // "RFB "
        }
        return false
    }

    private func handleScreenLockedOnWorkQueue(overrideSnapshot: MacDesktopSystemSnapshot? = nil) {
        print("[vela-host] Screen locked; stopping capture, enforcing Primary-only display invariant & notifying connected client")
        VelaDiagnosticLog.log("session", "Screen locked; enforcing Primary-only display invariant")
        self.autoFollowWorkItem?.cancel()
        self.autoFollowWorkItem = nil
        self.cancelWarmPauseTeardown()
        self.cancelTransitioningWatchdog()
        self.cancelScStreamSelfHeal()
        self.scStreamSelfHealAttempt = 0
        self.lastStartedCaptureConfig = nil
        self.inputEngine.resetPressedButtons()
        _ = self.capturePipeline?.enqueueStop()

        // Drop any stale paused Loopback RFB keep-alive from a previous unlock when the screen
        // locks again (e.g. lid close or local lock), so `screensharingd` does not trap physical
        // displays in a black-screen curtain across subsequent local unlocks.
        let hasPausedRfb = self.rfbBridgeLock.withLock {
            guard let bridge = self.rfbBridgeStorage else { return false }
            return bridge.isConnected && bridge.isPaused
        }
        if hasPausedRfb {
            VelaDiagnosticLog.log("rfb", "Releasing stale paused loopback RFB on screen lock")
            self.teardownRfbBridgeNow()
        }

        // Preserve desired display target & virtual spec for automatic post-unlock restore.
        if MacDesktopStateMachine.allowsNormalUserSessionInput(self.currentDesktopState) {
            self.desiredDisplayTarget = self.activeDisplayTargetId
        }
        if self.pendingLockedDisplaySpec == nil {
            self.pendingLockedDisplaySpec = (
                self.requestedVirtualSpec.width,
                self.requestedVirtualSpec.height,
                self.requestedVirtualSpec.scale,
                self.requestedVirtualSpec.orientation,
                self.currentCodec
            )
        }

        // Hard Primary-only display invariant on lock: tear down CGVirtualDisplay so
        // `screensharingd (:5900)` exports ONLY the clean 1:1 Primary monitor (no L-shaped black void).
        self.teardownVirtualDisplayForLockIfNeeded()
        self.activeDisplayTargetId = "primary"
        self.activeDisplayID = CGMainDisplayID()
        self.updateCachedDisplayBounds(CGDisplayBounds(self.activeDisplayID), displayID: self.activeDisplayID)

        let snap = overrideSnapshot ?? MacDesktopSystemSnapshot(
            screenIsLocked: true,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: self.cachedScreenSharingAvailable,
            suggestedUsername: NSUserName()
        )
        let outcome = self.desktopStateMachine.markScreenLocked(
            snapshot: snap,
            nowUptime: ProcessInfo.processInfo.systemUptime
        )
        self.fastDesktopStateLock.withLock { $0 = outcome.state }
        self.applySessionResourceState(
            self.isClientConnected ? .warmPaused : .inactive,
            reason: "screen_locked"
        )
        if self.isClientConnected {
            self.holdLockScreenAwakeAssertion()
            Self.wakeDisplayNatively()
            self.emitHostDisplaysUpdate()
            self.emitDesktopStateAndLegacyLock(refreshSharingIfLocked: true)
        }
    }

    private func handleScreenUnlockedOnWorkQueue(overrideSnapshot: MacDesktopSystemSnapshot? = nil) {
        print("[vela-host] Screen unlocked; entering Transitioning state, pausing loopback RFB keepalive & restoring desired display target")
        VelaDiagnosticLog.log("session", "Screen unlocked; entering Transitioning state (desiredTarget=\(self.desiredDisplayTarget))")
        // Pause loopback RFB without disconnecting so screensharingd does not auto-relock across roaming.
        self.pauseRfbBridgeIfConnected()
        // Wake sleeping displays before restoring display target and starting SCStream so
        // WindowServer exits sleep-proxy displays (CoreGraphicsErrorDomain code=1003).
        Self.wakeDisplayNatively()
        guard self.isClientConnected else {
            self.releaseUnlockDisplayAwakeAssertion()
            let unlockedSnap = overrideSnapshot ?? MacDesktopSystemSnapshot(
                screenIsLocked: false,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: self.cachedScreenSharingAvailable,
                suggestedUsername: NSUserName()
            )
            let outcome = self.desktopStateMachine.evaluate(
                snapshot: unlockedSnap,
                nowUptime: ProcessInfo.processInfo.systemUptime
            )
            self.fastDesktopStateLock.withLock { $0 = outcome.state }
            return
        }

        let unlockedSnap = overrideSnapshot ?? MacDesktopSystemSnapshot(
            screenIsLocked: false,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: self.cachedScreenSharingAvailable,
            suggestedUsername: NSUserName()
        )
        let transOutcome = self.desktopStateMachine.beginPostUnlockTransition(
            snapshot: unlockedSnap,
            nowUptime: ProcessInfo.processInfo.systemUptime
        )
        self.fastDesktopStateLock.withLock { $0 = transOutcome.state }
        // Emit DesktopStateV2(.transitioning) only — do NOT emit `locked: false` prematurely!
        self.emitDesktopStateV2IfNegotiated()
        self.emitHostCapabilities()

        let gen = self.sessionGeneration
        self.scheduleTransitioningWatchdog(generation: gen, desktopEpoch: transOutcome.desktopEpoch)

        let spec = self.pendingLockedDisplaySpec ?? (
            self.requestedVirtualSpec.width,
            self.requestedVirtualSpec.height,
            self.requestedVirtualSpec.scale,
            self.requestedVirtualSpec.orientation,
            self.currentCodec
        )
        self.pendingLockedDisplaySpec = nil
        let targetToRestore = self.desiredDisplayTarget
        let activated = self.activateDisplayTarget(
            targetToRestore,
            virtualSpec: (spec.width, spec.height, spec.scale, spec.orientation),
            allowVirtualFallback: true
        )
        self.activeDisplayTargetId = activated.targetId
        self.activeDisplayID = activated.displayID
        self.updateCachedDisplayBounds(activated.bounds, displayID: activated.displayID)
        self.activeStreamTarget = (activated.displayID, activated.streamWidth, activated.streamHeight, spec.codec)
        self.activeDisplayScale = activated.scale
        self.activeDisplayOrientation = activated.orientation
        self.emitDisplayChanged(
            width: activated.streamWidth,
            height: activated.streamHeight,
            scale: activated.scale,
            orientation: activated.orientation
        )
        self.emitHostDisplaysUpdate()

        if self.activeDisplayTargetId == "virtual",
           let check = self.displayManager.verifyAndRepairHiDPI(), check.repaired {
            self.activeStreamTarget = (check.displayID, check.pixelWidth, check.pixelHeight, spec.codec)
            self.updateCachedDisplayBounds()
        }

        self.startActiveCaptureStream(forceRestart: true)
        self.seedKnownWindowsSnapshot()
        self.sendWindowListAndMissingIcons()

        // Secondary HiDPI guard at +0.90s: WindowServer + screensharingd can finish restoring
        // display configuration slightly after screenIsUnlocked and silently revert a virtual
        // display from 2x HiDPI down to 1x. Repair immediately if drifted.
        self.workQueue.asyncAfter(deadline: .now() + 0.90) { [weak self] in
            guard let self, self.isClientConnected, self.sessionGeneration == gen, self.activeDisplayTargetId == "virtual" else { return }
            if let check = self.displayManager.verifyAndRepairHiDPI(), check.repaired {
                let repairedBounds = self.displayManager.currentBounds
                self.updateCachedDisplayBounds(repairedBounds)
                print("[vela-host] Post-unlock HiDPI guard repaired display \(check.displayID) to logical=\(Int(repairedBounds.width))x\(Int(repairedBounds.height)) pix=\(check.pixelWidth)x\(check.pixelHeight) @\(check.scale)x")
                self.inputEngine.refitPulledWindows(to: repairedBounds)
                if let t = self.activeStreamTarget {
                    self.activeStreamTarget = (check.displayID, check.pixelWidth, check.pixelHeight, t.codec)
                    self.startActiveCaptureStream()
                }
            }
        }
    }

    private func installScreenLockObservers() {
        removeScreenLockObservers()
        let dnc = DistributedNotificationCenter.default()
        screenLockedObserver = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsLocked"),
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                self?.handleScreenLockedOnWorkQueue()
            }
        }
        screenUnlockedObserver = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                self?.handleScreenUnlockedOnWorkQueue()
            }
        }

        let wsCenter = NSWorkspace.shared.notificationCenter
        screensDidSleepObserver = wsCenter.addObserver(
            forName: NSWorkspace.screensDidSleepNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                VelaDiagnosticLog.log("power", "NSWorkspace.screensDidSleepNotification clientConnected=\(self.isClientConnected)")
                if self.isClientConnected {
                    let outcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: true)
                    if MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state) {
                        Self.wakeDisplayNatively()
                    }
                }
            }
        }
        screensDidWakeObserver = wsCenter.addObserver(
            forName: NSWorkspace.screensDidWakeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            DispatchQueue.main.async { [weak self] in
                self?.refreshScreenNamesCacheOnMain()
            }
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                VelaDiagnosticLog.log("power", "NSWorkspace.screensDidWakeNotification clientConnected=\(self.isClientConnected)")
                guard self.isClientConnected else { return }
                let outcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: true)
                self.emitHostDisplaysUpdate()
                if MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state),
                   !self.isVideoStreamPaused,
                   self.activeStreamTarget != nil {
                    self.startActiveCaptureStream(forceRestart: true)
                }
            }
        }
        systemDidWakeObserver = wsCenter.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            DispatchQueue.main.async { [weak self] in
                self?.refreshScreenNamesCacheOnMain()
            }
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                VelaDiagnosticLog.log("power", "NSWorkspace.didWakeNotification clientConnected=\(self.isClientConnected)")
                self.publishCurrentDirectEndpoints(force: false)
                guard self.isClientConnected else { return }
                let outcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: true)
                self.emitHostDisplaysUpdate()
                if MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state),
                   !self.isVideoStreamPaused {
                    if self.activeDisplayTargetId == "virtual",
                       let check = self.displayManager.verifyAndRepairHiDPI(), check.repaired,
                       let t = self.activeStreamTarget {
                        self.activeStreamTarget = (check.displayID, check.pixelWidth, check.pixelHeight, t.codec)
                        self.updateCachedDisplayBounds()
                    }
                    if self.activeStreamTarget != nil {
                        self.startActiveCaptureStream(forceRestart: true)
                    }
                }
            }
        }
        sessionDidResignActiveObserver = wsCenter.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                VelaDiagnosticLog.log("session", "NSWorkspace.sessionDidResignActiveNotification (Fast User Switch / console resigned)")
                _ = self.capturePipeline?.enqueueStop()
                self.lastStartedCaptureConfig = nil
                self.inputEngine.resetPressedButtons()
                let snap = MacDesktopSystemSnapshot(
                    screenIsLocked: true,
                    onConsole: false,
                    loginDone: false,
                    screenSharingAvailable: self.cachedScreenSharingAvailable,
                    suggestedUsername: NSUserName()
                )
                _ = self.refreshDesktopStateOnWorkQueue(snapshot: snap, emitIfChanged: true)
                self.applySessionResourceState(self.isClientConnected ? .warmPaused : .inactive, reason: "session_resigned")
            }
        }
        sessionDidBecomeActiveObserver = wsCenter.addObserver(
            forName: NSWorkspace.sessionDidBecomeActiveNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                VelaDiagnosticLog.log("session", "NSWorkspace.sessionDidBecomeActiveNotification (console active)")
                guard self.isClientConnected else { return }
                let outcome = self.refreshDesktopStateOnWorkQueue(emitIfChanged: true)
                if MacDesktopStateMachine.allowsNormalUserSessionInput(outcome.state),
                   !self.isVideoStreamPaused {
                    self.applySessionResourceState(.active, reason: "session_became_active")
                    if self.activeStreamTarget != nil {
                        self.startActiveCaptureStream(forceRestart: true)
                    }
                }
            }
        }
    }

    private func removeScreenLockObservers() {
        let dnc = DistributedNotificationCenter.default()
        if let obs = screenLockedObserver {
            dnc.removeObserver(obs)
            screenLockedObserver = nil
        }
        if let obs = screenUnlockedObserver {
            dnc.removeObserver(obs)
            screenUnlockedObserver = nil
        }
        let wsCenter = NSWorkspace.shared.notificationCenter
        if let obs = screensDidSleepObserver {
            wsCenter.removeObserver(obs)
            screensDidSleepObserver = nil
        }
        if let obs = screensDidWakeObserver {
            wsCenter.removeObserver(obs)
            screensDidWakeObserver = nil
        }
        if let obs = systemDidWakeObserver {
            wsCenter.removeObserver(obs)
            systemDidWakeObserver = nil
        }
        if let obs = sessionDidResignActiveObserver {
            wsCenter.removeObserver(obs)
            sessionDidResignActiveObserver = nil
        }
        if let obs = sessionDidBecomeActiveObserver {
            wsCenter.removeObserver(obs)
            sessionDidBecomeActiveObserver = nil
        }
    }

    private func clearFileTransfers() {
        if deliveries.count > 0 || !outgoingFiles.isEmpty || !incomingFiles.isEmpty {
            onFileTransferNotice?("连接中断，文件保存未确认")
        }
        incomingFiles.removeAll()
        outgoingFiles.removeAll()
        deliveries = FileDeliveryTracker()
    }

    private func handleFileReceivedEvent(_ data: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let transferId = (obj["transfer_id"] as? NSNumber)?.uint64Value,
              let rawPath = obj["path"] as? String,
              !rawPath.isEmpty
        else { return }

        let sizeBytes = (obj["size_bytes"] as? NSNumber)?.uint64Value ?? 0
        let actualSha = (obj["sha256_hex"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let sourceURL = URL(fileURLWithPath: rawPath)
        guard let offered = incomingFiles.removeValue(forKey: transferId) else {
            try? FileManager.default.removeItem(at: sourceURL)
            print("[vela-file] Discarded unexpected incoming file #\(transferId) without matching accepted FileOffer")
            if let errMsg = ProtocolCodec.fileProgress(
                transferId: transferId,
                bytesDone: sizeBytes,
                totalBytes: sizeBytes,
                done: true,
                error: "unexpected_file_transfer"
            ) {
                sendControl(errMsg)
            }
            return
        }

        let expectedSha = offered.sha256Hex.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if !expectedSha.isEmpty && (actualSha.isEmpty || expectedSha != actualSha) {
            try? FileManager.default.removeItem(at: sourceURL)
            print("[vela-file] SHA-256 mismatch on incoming transfer #\(transferId); discarded file")
            if let errMsg = ProtocolCodec.fileProgress(
                transferId: transferId,
                bytesDone: sizeBytes,
                totalBytes: offered.sizeBytes,
                done: true,
                error: "SHA-256 mismatch"
            ) {
                sendControl(errMsg)
            }
            onFileTransferNotice?("接收文件校验失败，已自动丢弃")
            return
        }

        guard activeClientPermissionTier() != .observeOnly else {
            try? FileManager.default.removeItem(at: sourceURL)
            if let denied = ProtocolCodec.fileProgress(
                transferId: transferId, bytesDone: 0, totalBytes: offered.sizeBytes, done: true, error: "TIER_DENIED"
            ) {
                sendControl(denied)
            }
            onFileTransferNotice?("文件接收权限已撤销")
            return
        }
        let directory = URL(fileURLWithPath: p2pBridge.downloadDirectory, isDirectory: true)
        let finalURL: URL?
        do {
            guard offered.sizeBytes == sizeBytes else { throw CocoaError(.fileReadCorruptFile) }
            finalURL = try VelaP2PBridge.commitReceivedFile(
                sourceURL, filename: offered.filename, in: directory, sizeBytes: sizeBytes
            )
        } catch {
            try? FileManager.default.removeItem(at: sourceURL)
            finalURL = nil
            onFileTransferNotice?("保存「\(offered.filename)」失败：\(error.localizedDescription)")
        }
        if let receipt = ProtocolCodec.fileProgress(
            transferId: transferId, bytesDone: sizeBytes, totalBytes: offered.sizeBytes,
            done: true, error: finalURL == nil ? "commit_failed" : ""
        ) {
            sendControl(receipt)
        }
        guard let finalURL else { return }
        Self.postGentleFileReceivedNotification(filename: finalURL.lastPathComponent, directoryPath: directory.path)
        onFileTransferNotice?("已收到文件：\(finalURL.lastPathComponent)")
    }

    private func emitHostCapabilities() {
        let endpointId = p2pBridge.p2pEndpointId(handle: currentServerHandle())
        if let caps = ProtocolCodec.hostCapabilities(
            hostOs: "macos",
            audioSupported: true,
            p2pEndpointId: endpointId,
            fileTransferSupported: true
        ) {
            sendControl(caps)
        }
    }

    // MARK: - Display Target Enumeration, Live Switching & Warm Standby

    public static func isVirtualDisplaySupported() -> Bool {
        NSClassFromString("CGVirtualDisplay") != nil
    }

    public static func normalizeDisplayTarget(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed == "primary" || trimmed == "virtual" {
            return trimmed
        }
        if let id = parsePhysicalDisplayID(from: trimmed) {
            return "physical:\(id)"
        }
        return "virtual"
    }

    /// Strict parser that returns `"virtual"`, `"primary"`, or `"physical:<id>"`, or `nil` for unknown strings.
    public static func parseStrictDisplayTarget(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed == "virtual" || trimmed == "primary" {
            return trimmed
        }
        if let id = parsePhysicalDisplayID(from: trimmed) {
            return "physical:\(id)"
        }
        return nil
    }

    public static func parsePhysicalDisplayID(from target: String) -> CGDirectDisplayID? {
        let trimmed = target.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("physical:") else { return nil }
        let suffix = trimmed.dropFirst("physical:".count)
        guard let rawId = UInt32(suffix), rawId != kCGNullDirectDisplay else { return nil }
        return CGDirectDisplayID(rawId)
    }

    public static func clampedStreamDimensions(pixelWidth: Int, pixelHeight: Int) -> (width: UInt16, height: UInt16) {
        let rawW = max(2, pixelWidth)
        let rawH = max(2, pixelHeight)
        if rawW <= Int(VelaViewerDisplayPlanner.maxWidth) && rawH <= Int(VelaViewerDisplayPlanner.maxHeight) {
            let evenW = UInt16(max(2, rawW) & ~1)
            let evenH = UInt16(max(2, rawH) & ~1)
            return (evenW, evenH)
        }
        return VelaViewerDisplayPlanner.clampEvenDimensions(width: CGFloat(rawW), height: CGFloat(rawH))
    }

    private func installScreenParamsObserver() {
        removeScreenParamsObserver()
        screenParamsObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            MainActor.assumeIsolated {
                self.refreshScreenNamesCacheOnMain()
            }
            self.workQueue.async { [weak self] in
                guard let self, self.isClientConnected else { return }
                self.emitHostDisplaysUpdate()
            }
        }
    }

    private func removeScreenParamsObserver() {
        if let obs = screenParamsObserver {
            NotificationCenter.default.removeObserver(obs)
            screenParamsObserver = nil
        }
    }

    private func refreshScreenNamesCacheAsync() {
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                refreshScreenNamesCacheOnMain()
            }
        } else {
            Task { @MainActor [weak self] in
                self?.refreshScreenNamesCacheOnMain()
            }
        }
    }

    @MainActor
    private func refreshScreenNamesCacheOnMain() {
        var names: [CGDirectDisplayID: String] = [:]
        var visibleQuartz: [CGDirectDisplayID: CGRect] = [:]
        let mainHeight = CGDisplayBounds(CGMainDisplayID()).height
        for screen in NSScreen.screens {
            if let num = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
                let did = CGDirectDisplayID(num.uint32Value)
                let localized = screen.localizedName.trimmingCharacters(in: .whitespacesAndNewlines)
                if !localized.isEmpty {
                    names[did] = localized
                }
                let vf = screen.visibleFrame
                visibleQuartz[did] = CGRect(x: vf.origin.x, y: mainHeight - vf.maxY, width: vf.width, height: vf.height)
            }
        }
        screenNamesLock.withLock {
            cachedScreenNames = names
            cachedScreenVisibleQuartz = visibleQuartz
        }
    }

    // MARK: - Spatial Window Orchestration & Local Live Executor Helpers

    public func currentScreenNames() -> [CGDirectDisplayID: String] {
        screenNamesLock.withLock { cachedScreenNames }
    }

    public func currentScreenVisibleBounds() -> [CGDirectDisplayID: CGRect] {
        screenNamesLock.withLock { cachedScreenVisibleQuartz }
    }

    public func ensureVirtualDisplayReady() -> (displayID: CGDirectDisplayID, bounds: CGRect)? {
        if let existingID = displayManager.displayID {
            return (existingID, displayManager.currentBounds)
        }
        let spec = workQueue.sync { self.requestedVirtualSpec }
        guard let vd = displayManager.ensureDisplay(
            physWidth: spec.width,
            physHeight: spec.height,
            scale: spec.scale,
            orientation: spec.orientation,
            refreshHz: targetRefreshHz,
            placement: displayPlacement
        ) else {
            return nil
        }
        return (vd.0, displayManager.currentBounds)
    }

    public func resolveDisplayTargetDetails(
        _ rawTarget: String,
        createVirtualIfNeeded: Bool
    ) -> (targetId: String, displayID: CGDirectDisplayID, label: String, bounds: CGRect, visibleBounds: CGRect?)? {
        guard let parsed = Self.parseStrictDisplayTarget(rawTarget) else {
            return nil
        }
        if parsed == "virtual" {
            let virtualInfo: (displayID: CGDirectDisplayID, bounds: CGRect)?
            if createVirtualIfNeeded {
                virtualInfo = ensureVirtualDisplayReady()
            } else if let vd = displayManager.displayID {
                virtualInfo = (vd, displayManager.currentBounds)
            } else {
                virtualInfo = nil
            }
            guard let virtualInfo else { return nil }
            return ("virtual", virtualInfo.displayID, "虚拟副屏", virtualInfo.bounds, nil)
        }
        guard let phys = resolvePhysicalDisplaySpec(for: parsed) else {
            return nil
        }
        // `resolvePhysicalDisplaySpec` falls back to `primary` for legacy callers; strict display
        // targeting (e.g. MoveWindowToDisplay / switch_display) must reject missing physical IDs.
        if let requestedID = Self.parsePhysicalDisplayID(from: parsed), phys.displayID != requestedID {
            return nil
        }
        let names = currentScreenNames()
        let vis = currentScreenVisibleBounds()[phys.displayID]
        let label = names[phys.displayID].flatMap { $0.isEmpty ? nil : $0 }
            ?? (phys.targetId == "primary" ? "Built-in Display" : "External Display")
        return (phys.targetId, phys.displayID, label, phys.bounds, vis)
    }

    public func liveSelectableDisplays() -> (displays: [VelaHostDisplayInfo], virtualSupported: Bool) {
        workQueue.sync {
            enumerateSelectableDisplays()
        }
    }

    public func liveListWindowLocations(appFilter: String? = nil) -> [VelaWindowLocation] {
        inputEngine.listWindowLocations(
            virtualDisplayID: displayManager.displayID,
            screenNames: currentScreenNames(),
            appFilter: appFilter
        )
    }

    public func triggerGuideOverlay(annotations: [VelaGuideAnnotation], clear: Bool, displayBoundsCG: CGRect) {
        onGuideOverlay?(annotations, clear, displayBoundsCG)
    }

    public func captureAxTreeForLocalExecutor(
        displayBounds: CGRect,
        windowId: UInt32?,
        maxDepth: UInt8,
        maxNodes: UInt16,
        completion: @escaping @Sendable (Result<VelaAxTreeResult, VelaAgentErrorPayload>) -> Void
    ) {
        axTreeEngine.captureTree(
            windowId: windowId,
            displayBounds: displayBounds,
            maxDepth: maxDepth,
            maxNodes: maxNodes,
            completion: completion
        )
    }

    public func performAxActionForLocalExecutor(
        token: String,
        action: String,
        text: String?,
        completion: @escaping @Sendable (VelaAxActionResult) -> Void
    ) {
        axTreeEngine.performAction(token: token, action: action, text: text, completion: completion)
    }

    private func handleMoveWindowToDisplay(
        requestId: UInt32,
        windowId: UInt32,
        targetDisplay: String,
        fitToDisplay: Bool
    ) {
        guard let resolved = resolveDisplayTargetDetails(targetDisplay, createVirtualIfNeeded: true) else {
            if let err = ProtocolCodec.axActionResponseJSON(
                requestId: requestId,
                ok: false,
                errorCode: "TARGET_NOT_FOUND",
                message: "Target display '\(targetDisplay)' is unavailable",
                retryable: true
            ) {
                sendControl(err)
            }
            return
        }

        let names = currentScreenNames()
        let vBounds = displayManager.displayID.map { CGDisplayBounds($0) }
        let descriptors = InputAndAXEngine.enumerateDisplayDescriptors(
            virtualDisplayID: displayManager.displayID,
            screenNames: names
        )
        let preLocations = inputEngine.listWindowLocations(
            virtualDisplayID: displayManager.displayID,
            screenNames: names,
            appFilter: nil
        )
        let preMatch = preLocations.first(where: { $0.windowId == windowId })
        let appName = preMatch?.appName ?? ""
        let preOriginId = preMatch?.originalDisplayId ?? preMatch?.displayId ?? "primary"
        let gen = self.sessionGeneration

        inputEngine.moveWindow(
            windowId: windowId,
            toTargetBounds: resolved.bounds,
            targetDisplayId: resolved.targetId,
            fitToDisplay: fitToDisplay,
            targetVisibleBounds: resolved.visibleBounds,
            virtualBounds: vBounds,
            displayDescriptors: descriptors
        ) { [weak self] result in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                guard let self,
                      self.sessionGeneration == gen,
                      self.isClientConnected || self.onControlSentForTest != nil else { return }
                if result.ok {
                    let trackedOrigin = self.inputEngine.trackedWindowOrigin(windowId: windowId)?.originalDisplayId ?? preOriginId
                    let msgDict: [String: Any] = [
                        "window_id": windowId,
                        "app_name": appName,
                        "display_id": resolved.targetId,
                        "original_display_id": trackedOrigin,
                        "moved_by_vela": true,
                    ]
                    let msgJSON: String
                    if let d = try? JSONSerialization.data(withJSONObject: msgDict, options: []),
                       let s = String(data: d, encoding: .utf8) {
                        msgJSON = s
                    } else {
                        msgJSON = "{\"window_id\":\(windowId),\"display_id\":\"\(resolved.targetId)\",\"moved_by_vela\":true}"
                    }
                    if let resp = ProtocolCodec.axActionResponseJSON(
                        requestId: requestId,
                        ok: true,
                        errorCode: nil,
                        message: msgJSON,
                        retryable: false
                    ) {
                        self.sendControl(resp)
                    }
                    self.scheduleWindowListRefresh()
                } else if let resp = ProtocolCodec.axActionResponseJSON(
                    requestId: requestId,
                    ok: false,
                    errorCode: result.errorCode ?? "AX_ACTION_FAILED",
                    message: result.message,
                    retryable: result.retryable
                ) {
                    self.sendControl(resp)
                }
            }
        }
    }

    private func resolvePhysicalDisplaySpec(for targetId: String) -> (
        targetId: String,
        displayID: CGDirectDisplayID,
        bounds: CGRect,
        streamWidth: UInt16,
        streamHeight: UInt16,
        scale: UInt8,
        orientation: VelaOrientation
    )? {
        let virtualID = displayManager.displayID
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        guard count > 0 else { return nil }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        let activePhysical = ids.prefix(Int(count)).filter { $0 != kCGNullDirectDisplay && $0 != virtualID }
        guard !activePhysical.isEmpty else { return nil }

        let mainID = CGMainDisplayID()
        let chosenID: CGDirectDisplayID
        let resolvedTargetId: String
        if targetId == "primary" {
            chosenID = activePhysical.contains(mainID) ? mainID : activePhysical[0]
            resolvedTargetId = "primary"
        } else if let requestedID = Self.parsePhysicalDisplayID(from: targetId), activePhysical.contains(requestedID) {
            chosenID = requestedID
            resolvedTargetId = (requestedID == mainID) ? "primary" : "physical:\(requestedID)"
        } else {
            chosenID = activePhysical.contains(mainID) ? mainID : activePhysical[0]
            resolvedTargetId = "primary"
        }

        let mode = CGDisplayCopyDisplayMode(chosenID)
        let bounds = CGDisplayBounds(chosenID)
        let pixW = mode?.pixelWidth ?? Int(CGDisplayPixelsWide(chosenID))
        let pixH = mode?.pixelHeight ?? Int(CGDisplayPixelsHigh(chosenID))
        let logW = mode?.width ?? Int(bounds.width)
        let scale: UInt8 = (logW > 0 && pixW >= logW * 2) ? 2 : 1
        let streamDims = Self.clampedStreamDimensions(pixelWidth: pixW, pixelHeight: pixH)
        let orientation: VelaOrientation = streamDims.height > streamDims.width ? .portrait : .landscape
        return (
            targetId: resolvedTargetId,
            displayID: chosenID,
            bounds: bounds,
            streamWidth: streamDims.width,
            streamHeight: streamDims.height,
            scale: scale,
            orientation: orientation
        )
    }

    private func activateDisplayTarget(
        _ rawTarget: String,
        virtualSpec: (width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation),
        allowVirtualFallback: Bool
    ) -> (
        targetId: String,
        displayID: CGDirectDisplayID,
        bounds: CGRect,
        streamWidth: UInt16,
        streamHeight: UInt16,
        scale: UInt8,
        orientation: VelaOrientation
    ) {
        let normalized = Self.normalizeDisplayTarget(rawTarget)
        if normalized != "virtual", let phys = resolvePhysicalDisplaySpec(for: normalized) {
            return phys
        }
        if normalized == "virtual" || allowVirtualFallback {
            let virtualWasOffline = (displayManager.displayID == nil)
            let preConnectFrames: [UInt32: (pid: pid_t, frame: CGRect)]
            if virtualWasOffline && !Self.isScreenLocked() {
                if let preCursor = CGEvent(source: nil)?.location {
                    inputEngine.recordPreVirtualCursorPositionIfPhysical(preCursor)
                }
                preConnectFrames = WindowOrchestrator.capturePhysicalWindowFrames()
                if !preConnectFrames.isEmpty {
                    inputEngine.recordPreConnectPhysicalFrames(preConnectFrames)
                    windowOrchestrator.mergeKnownWindows(Array(preConnectFrames.keys))
                }
            } else {
                preConnectFrames = [:]
            }
            if let vd = displayManager.ensureDisplay(
                physWidth: virtualSpec.width,
                physHeight: virtualSpec.height,
                scale: virtualSpec.scale,
                orientation: virtualSpec.orientation,
                refreshHz: targetRefreshHz,
                placement: displayPlacement
            ) {
                VelaDiagnosticLog.log("display", "Virtual display ready displayID=\(vd.0) \(vd.1)x\(vd.2) @\(vd.3)x \(virtualSpec.orientation.rawValue)")
                if virtualWasOffline && !preConnectFrames.isEmpty {
                    scheduleMacOSWindowSnatchGuard(
                        preConnectFrames: preConnectFrames,
                        generation: self.sessionGeneration
                    )
                }
                return (
                    targetId: "virtual",
                    displayID: vd.0,
                    bounds: displayManager.currentBounds,
                    streamWidth: vd.1,
                    streamHeight: vd.2,
                    scale: vd.3,
                    orientation: virtualSpec.orientation
                )
            }
            print("[vela-host] Warning: CGVirtualDisplay unavailable; falling back to primary physical display")
            VelaDiagnosticLog.log("display", level: "WARN", "CGVirtualDisplay unavailable; falling back to primary physical display")
        }
        if let phys = resolvePhysicalDisplaySpec(for: "primary") {
            return phys
        }
        let mainID = CGMainDisplayID()
        let b = CGDisplayBounds(mainID)
        let dims = Self.clampedStreamDimensions(pixelWidth: Int(b.width), pixelHeight: Int(b.height))
        return (
            targetId: "primary",
            displayID: mainID,
            bounds: b,
            streamWidth: dims.width,
            streamHeight: dims.height,
            scale: 1,
            orientation: dims.height > dims.width ? .portrait : .landscape
        )
    }

    private func enumerateSelectableDisplays() -> (displays: [VelaHostDisplayInfo], virtualSupported: Bool) {
        let virtualSupported = Self.isVirtualDisplaySupported()
        let activeVirtualID = displayManager.displayID

        var result: [VelaHostDisplayInfo] = []
        if virtualSupported {
            let vDims: (w: UInt16, h: UInt16, s: UInt8)
            if activeDisplayTargetId == "virtual",
               let active = activeStreamTarget,
               activeVirtualID != nil {
                vDims = (active.width, active.height, requestedVirtualSpec.scale)
            } else {
                let logical = VirtualDisplayManager.computeLogicalDims(
                    physWidth: requestedVirtualSpec.width,
                    physHeight: requestedVirtualSpec.height,
                    scale: requestedVirtualSpec.scale
                )
                let lw = (requestedVirtualSpec.orientation == .portrait) ? logical.short : logical.long
                let lh = (requestedVirtualSpec.orientation == .portrait) ? logical.long : logical.short
                let pw = UInt16(min(UInt32(UInt16.max), lw * UInt32(logical.scale)))
                let ph = UInt16(min(UInt32(UInt16.max), lh * UInt32(logical.scale)))
                vDims = (pw, ph, logical.scale)
            }
            result.append(VelaHostDisplayInfo(
                id: "virtual",
                name: "虚拟副屏",
                width: vDims.w,
                height: vDims.h,
                scale: vDims.s,
                isPrimary: false,
                isVirtual: true
            ))
        }

        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        if count > 0 {
            var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
            CGGetActiveDisplayList(count, &ids, &count)
            let mainID = CGMainDisplayID()
            let physicalIDs = ids.prefix(Int(count)).filter { $0 != kCGNullDirectDisplay && $0 != activeVirtualID }
            let orderedPhysical = physicalIDs.sorted { lhs, rhs in
                if lhs == mainID { return true }
                if rhs == mainID { return false }
                return lhs < rhs
            }
            let cachedNames = screenNamesLock.withLock { cachedScreenNames }
            var extraIdx = 1
            for did in orderedPhysical {
                let isPrimary = (did == mainID)
                let mode = CGDisplayCopyDisplayMode(did)
                let bounds = CGDisplayBounds(did)
                let pixW = mode?.pixelWidth ?? Int(CGDisplayPixelsWide(did))
                let pixH = mode?.pixelHeight ?? Int(CGDisplayPixelsHigh(did))
                let logW = mode?.width ?? Int(bounds.width)
                let scale: UInt8 = (logW > 0 && pixW >= logW * 2) ? 2 : 1
                let safeW = UInt16(max(1, min(Int(UInt16.max), pixW)))
                let safeH = UInt16(max(1, min(Int(UInt16.max), pixH)))
                let targetId = isPrimary ? "primary" : "physical:\(did)"
                let name: String
                if let cached = cachedNames[did], !cached.isEmpty {
                    name = cached
                } else if isPrimary {
                    name = CGDisplayIsBuiltin(did) != 0 ? "Built-in Display" : "实体主屏"
                } else {
                    name = "副屏 \(extraIdx)"
                    extraIdx += 1
                }
                result.append(VelaHostDisplayInfo(
                    id: targetId,
                    name: name,
                    width: safeW,
                    height: safeH,
                    scale: scale,
                    isPrimary: isPrimary,
                    isVirtual: false
                ))
            }
        }
        return (result, virtualSupported)
    }

    private func emitHostDisplaysUpdate() {
        let info = enumerateSelectableDisplays()
        if let payload = ProtocolCodec.hostDisplaysUpdateJSON(
            displays: info.displays,
            activeDisplayId: activeDisplayTargetId,
            virtualSupported: info.virtualSupported
        ) {
            sendControl(payload)
        }
    }

    private func handleDisplayTargetControl(_ rawTarget: String) {
        let requested = Self.normalizeDisplayTarget(rawTarget)
        print("[vela-host] DisplayTargetControl requested=\(requested) current=\(activeDisplayTargetId)")
        VelaDiagnosticLog.log("display", "DisplayTargetControl requested=\(requested) current=\(activeDisplayTargetId)")
        desiredDisplayTarget = requested

        // Hard Primary-only display invariant while locked / pre-logon / transitioning:
        // store desired target for post-unlock auto-restore, refuse CGVirtualDisplay creation.
        if !MacDesktopStateMachine.allowsNormalUserSessionInput(currentDesktopState) {
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, preferredDisplayTarget: requested)
            }
            activeDisplayTargetId = "primary"
            lastObservedDisplayId = "primary"
            emitHostDisplaysUpdate()
            return
        }

        if requested == activeDisplayTargetId && activeStreamTarget != nil {
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, preferredDisplayTarget: activeDisplayTargetId)
            }
            lastObservedDisplayId = activeDisplayTargetId
            emitHostDisplaysUpdate()
            return
        }

        // 1. Cancel standby teardown / auto-follow and release held buttons without tearing down SCStream
        //    so `enqueueSwitchDisplay` can hot-switch displays in-place (~40–100ms, zero audio hiccup).
        cursorTracker.stop()
        cancelWarmPauseTeardown()
        lastStartedCaptureConfig = nil
        autoFollowWorkItem?.cancel()
        autoFollowWorkItem = nil
        inputEngine.resetPressedButtons()

        // 2. Keep CGVirtualDisplay warm during the active session when switching `virtual -> physical`:
        //    avoids synchronous AX window-return stalls, WindowServer plug/unplug flash, and cold SCDisplay
        //    registration retries on switch-back. Disconnect & manual teardown still return/destroy cleanly.

        // 3. Bind to target display (never mutating any physical monitor resolution/scale).
        let activated = activateDisplayTarget(
            requested,
            virtualSpec: requestedVirtualSpec,
            allowVirtualFallback: false
        )
        activeDisplayTargetId = activated.targetId
        lastObservedDisplayId = activated.targetId
        activeDisplayID = activated.displayID
        updateCachedDisplayBounds(activated.bounds)
        activeStreamTarget = (activated.displayID, activated.streamWidth, activated.streamHeight, currentCodec)

        if activeDisplayTargetId == "virtual" {
            seedKnownWindowsSnapshot()
        }

        if let deviceKey = currentClientDeviceKey {
            workspaceProfileStore.saveProfile(forClient: deviceKey, preferredDisplayTarget: activeDisplayTargetId)
        }

        // 4. Emit DisplayChanged + HostDisplaysUpdate.
        activeDisplayScale = activated.scale
        activeDisplayOrientation = activated.orientation
        emitDisplayChanged(
            width: activated.streamWidth,
            height: activated.streamHeight,
            scale: activated.scale,
            orientation: activated.orientation
        )
        VelaDiagnosticLog.log("display", "DisplayChanged target=\(activated.targetId) displayID=\(activated.displayID) \(activated.streamWidth)x\(activated.streamHeight) @\(activated.scale)x \(activated.orientation.rawValue)")
        emitHostDisplaysUpdate()

        // 5. Hot-switch capture in-place unless stream is paused for warm standby.
        if !isVideoStreamPaused {
            startActiveCaptureStream(preferHotSwitch: true)
        } else {
            _ = capturePipeline?.enqueueStop()
        }
    }

    private func cancelWarmPauseTeardown(resetFlag: Bool = true) {
        warmPauseTeardownItem?.cancel()
        warmPauseTeardownItem = nil
        if resetFlag {
            isCaptureWarmPaused = false
        }
    }

    private func displayThumbnailTargets() -> [(displayId: String, cgDisplayID: CGDirectDisplayID)] {
        let selectable = enumerateSelectableDisplays()
        let virtualID = displayManager.displayID
        let mainID = CGMainDisplayID()
        var targets: [(displayId: String, cgDisplayID: CGDirectDisplayID)] = []
        targets.reserveCapacity(selectable.displays.count)
        for d in selectable.displays {
            if d.id == "virtual" {
                if let virtualID, virtualID != kCGNullDirectDisplay {
                    targets.append((displayId: "virtual", cgDisplayID: virtualID))
                }
            } else if d.id == "primary" {
                targets.append((displayId: "primary", cgDisplayID: mainID))
            } else if let physID = Self.parsePhysicalDisplayID(from: d.id) {
                targets.append((displayId: d.id, cgDisplayID: physID))
            }
        }
        return targets
    }

    private func handleVideoStreamControl(paused: Bool) {
        let wasPaused = isVideoStreamPaused
        isVideoStreamPaused = paused
        if paused {
            applySessionResourceState(.warmPaused, reason: "video_stream_paused")
            if clientFormFactor == "agent" {
                print("[vela-host] VideoStreamControl paused=true for agent client (immediate 0-footprint capture stop)")
                cancelWarmPauseTeardown()
                isCaptureWarmPaused = false
                lastStartedCaptureConfig = nil
                _ = capturePipeline?.enqueueStop()
                return
            }
            print("[vela-host] VideoStreamControl paused=true (entering 30s warm standby)")
            capturePipeline?.setWarmPaused(true)
            isCaptureWarmPaused = true
            cancelWarmPauseTeardown(resetFlag: false)
            let gen = sessionGeneration
            let item = DispatchWorkItem { [weak self] in
                guard let self else { return }
                self.warmPauseTeardownItem = nil
                guard self.sessionGeneration == gen, self.isVideoStreamPaused else { return }
                print("[vela-host] Warm-standby 30s grace expired; tearing down capture pipeline")
                self.isCaptureWarmPaused = false
                self.lastStartedCaptureConfig = nil
                _ = self.capturePipeline?.enqueueStop()
            }
            warmPauseTeardownItem = item
            workQueue.asyncAfter(deadline: .now() + 30.0, execute: item)
        } else {
            if isClientConnected && !Self.isScreenLocked() {
                applySessionResourceState(.active, reason: "video_stream_resumed")
            }
            cancelWarmPauseTeardown(resetFlag: false)
            if isCaptureWarmPaused,
               let target = activeStreamTarget,
               let pipe = capturePipeline,
               pipe.isActivelyCapturing(
                   displayID: target.displayID,
                   width: target.width,
                   height: target.height,
                   codec: target.codec
               )
            {
                isCaptureWarmPaused = false
                pipe.setWarmPaused(false)
                pipe.requestKeyframe()
                syncCursorTrackerState()
                print("[vela-host] VideoStreamControl paused=false (warm-resume IDR, wasPaused=\(wasPaused))")
            } else {
                isCaptureWarmPaused = false
                lastStartedCaptureConfig = nil
                capturePipeline?.setWarmPaused(false)
                print("[vela-host] VideoStreamControl paused=false (cold-start capture, wasPaused=\(wasPaused))")
                startActiveCaptureStream(forceRestart: true)
            }
        }
    }

    private static func postGentleFileReceivedNotification(filename: String, directoryPath: String) {
        // UNUserNotificationCenter throws an uncatchable NSException when invoked outside a .app bundle (e.g. CLI/tests).
        guard Bundle.main.bundlePath.hasSuffix(".app"), Bundle.main.bundleIdentifier != nil else { return }
        let dirName = URL(fileURLWithPath: directoryPath).lastPathComponent
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert]) { granted, _ in
            guard granted else { return }
            let content = UNMutableNotificationContent()
            content.title = "Vela 已接收文件"
            content.body = "\(filename) 已保存至 \(dirName)"
            let request = UNNotificationRequest(
                identifier: "vela.file.\(UUID().uuidString)",
                content: content,
                trigger: nil
            )
            UNUserNotificationCenter.current().add(request, withCompletionHandler: nil)
        }
    }

    private func refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration gen: UInt64?, locked: Bool) {
        let probe = self.screenSharingProbeForTest
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let sharingOk = probe?() ?? Self.isScreenSharingAvailable()
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                let changed = (sharingOk != self.cachedScreenSharingAvailable)
                self.cachedScreenSharingAvailable = sharingOk
                if changed, let gen, self.isClientConnected, self.sessionGeneration == gen, locked {
                    _ = self.refreshDesktopStateOnWorkQueue(emitIfChanged: false)
                    self.emitDesktopStateAndLegacyLock(refreshSharingIfLocked: false)
                }
            }
        }
    }

    private func emitActiveAppChanged(bundleId: String, appName: String) {
        let isTerminal = InputAndAXEngine.isTerminalBundleId(bundleId)
        if let data = ProtocolCodec.activeAppChanged(bundleId: bundleId, appName: appName, isTerminal: isTerminal) {
            sendControl(data)
        }
    }

    private func scheduleWindowListRefresh() {
        workQueue.asyncAfter(deadline: .now() + 0.2) { [weak self] in
            self?.sendWindowListAndMissingIcons()
        }
    }

    private func sendWindowListAndMissingIcons() {
        let targetDisplayID = activeWindowTargetBoundsAndId()?.displayID ?? displayManager.displayID
        let wins = inputEngine.listWindows(virtualDisplayID: targetDisplayID)
        let (missingBundleIds, pidMap) = windowOrchestrator.reconcileWindowList(
            wins,
            autoFollowPending: autoFollowWorkItem != nil
        )
        if let data = ProtocolCodec.windowList(wins) {
            sendControl(data)
        }

        guard !missingBundleIds.isEmpty else { return }
        let batchBundleIds = missingBundleIds
        let batchPidMap = pidMap
        let generation = self.sessionGeneration
        iconQueue.async { [weak self] in
            guard let self else { return }
            let icons = self.inputEngine.extractAppIconsBase64(for: batchBundleIds, pidMap: batchPidMap)
            guard !icons.isEmpty else { return }
            self.workQueue.async { [weak self] in
                guard let self, self.sessionGeneration == generation else { return }
                self.sendAppIcons(icons)
            }
        }
    }

    private var peerSupportsBinaryAssetOffload: Bool {
        (peerMediaFlags & ProtocolCodec.mediaCapBinaryAssetOffloadV1) != 0
    }

    private func sendBinaryAsset(kind: UInt8, assetId: UInt64, flags: UInt16, payload: Data) {
        onBinaryAssetSentForTest?(kind, assetId, flags, payload)
        guard let h = currentServerHandle() else { return }
        payload.withUnsafeBytes { buf in
            let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self)
            _ = vela_server_send_binary_asset(h, kind, assetId, flags, base, payload.count)
        }
    }

    private func sendAppIcons(_ icons: [(bundleId: String, pngBase64: String)]) {
        guard !icons.isEmpty else { return }
        if peerSupportsBinaryAssetOffload {
            for icon in icons {
                guard let rawPng = Data(base64Encoded: icon.pngBase64),
                      let encoded = ProtocolCodec.encodeAppIconBinaryAsset(bundleId: icon.bundleId, rawPng: rawPng)
                else { continue }
                sendBinaryAsset(
                    kind: ProtocolCodec.binaryAssetKindAppIcon,
                    assetId: encoded.assetId,
                    flags: 0,
                    payload: encoded.payload
                )
            }
            return
        }
        if let payload = ProtocolCodec.appIconsResponse(icons) {
            sendControl(payload)
        }
    }

    private func sendWindowThumbnails(_ thumbs: [VelaWindowThumbnail]) {
        if peerSupportsBinaryAssetOffload && !thumbs.isEmpty {
            for thumb in thumbs {
                guard let rawImg = Data(base64Encoded: thumb.jpegBase64),
                      let payload = ProtocolCodec.encodeWindowThumbnailBinaryAsset(
                        width: thumb.width,
                        height: thumb.height,
                        rawImage: rawImg
                      )
                else { continue }
                sendBinaryAsset(
                    kind: ProtocolCodec.binaryAssetKindWindowThumbnail,
                    assetId: UInt64(thumb.windowId),
                    flags: 0,
                    payload: payload
                )
            }
            return
        }
        if let payload = ProtocolCodec.windowThumbnailsResponse(thumbs) {
            sendControl(payload)
        }
    }

    private func sendDisplayThumbnails(_ thumbs: [VelaDisplayThumbnailEntry]) {
        if peerSupportsBinaryAssetOffload && !thumbs.isEmpty {
            for thumb in thumbs {
                guard let rawImg = Data(base64Encoded: thumb.jpegBase64),
                      let encoded = ProtocolCodec.encodeDisplayThumbnailBinaryAsset(
                        displayId: thumb.displayId,
                        width: thumb.width,
                        height: thumb.height,
                        rawImage: rawImg
                      )
                else { continue }
                sendBinaryAsset(
                    kind: ProtocolCodec.binaryAssetKindWindowThumbnail,
                    assetId: encoded.assetId,
                    flags: ProtocolCodec.binaryAssetFlagDisplayThumbnail,
                    payload: encoded.payload
                )
            }
            return
        }
        if let payload = ProtocolCodec.displayThumbnailsResponseJSON(thumbs) {
            sendControl(payload)
        }
    }

    private func sendOutboundClipboardImage(mime: String, dataBase64: String, contentHash: String) {
        if peerSupportsBinaryAssetOffload,
           let rawImg = Data(base64Encoded: dataBase64),
           let encoded = ProtocolCodec.encodeClipboardImageBinaryAsset(
            mime: mime,
            contentHash: contentHash,
            rawImage: rawImg
           ) {
            sendBinaryAsset(
                kind: ProtocolCodec.binaryAssetKindClipboardImage,
                assetId: encoded.assetId,
                flags: 0,
                payload: encoded.payload
            )
            return
        }
        if let data = ProtocolCodec.clipboardImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash) {
            sendControl(data)
        }
    }

    private func handleIncomingBinaryAsset(_ framed: Data) {
        // Wire format from `vela-ffi`: 15-byte `AssetFrameHeader` body + payload bytes.
        guard framed.count > 15 else { return }
        let kind = framed[0]
        guard kind == ProtocolCodec.binaryAssetKindClipboardImage else { return }
        let payload = framed.subdata(in: 15..<framed.count)
        guard let decoded = ProtocolCodec.decodeClipboardImageBinaryAsset(payload) else { return }
        clipboardSync?.handleIncomingImage(
            mime: decoded.mime,
            dataBase64: decoded.rawImage.base64EncodedString(),
            contentHash: decoded.contentHash
        )
    }

    internal func testDispatchBulkAssetsSync(
        icons: [(bundleId: String, pngBase64: String)],
        windowThumbnails: [VelaWindowThumbnail],
        displayThumbnails: [VelaDisplayThumbnailEntry],
        clipboardImage: (mime: String, dataBase64: String, contentHash: String)?
    ) {
        workQueue.sync {
            if !icons.isEmpty {
                self.sendAppIcons(icons)
            }
            if !windowThumbnails.isEmpty {
                self.sendWindowThumbnails(windowThumbnails)
            }
            if !displayThumbnails.isEmpty {
                self.sendDisplayThumbnails(displayThumbnails)
            }
            if let clip = clipboardImage {
                self.sendOutboundClipboardImage(
                    mime: clip.mime,
                    dataBase64: clip.dataBase64,
                    contentHash: clip.contentHash
                )
            }
        }
    }

    @discardableResult
    private func sendControl(_ data: Data) -> Bool {
        onControlSentForTest?(data)
        guard let h = currentServerHandle() else { return false }
        return data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return false }
            return vela_server_send_control_json(h, base, data.count)
        }
    }

    @discardableResult
    internal func handleSendVideoOutcome(
        sent: Bool,
        flags: UInt8,
        nowNs: UInt64 = DispatchTime.now().uptimeNanoseconds
    ) -> Bool {
        guard !sent else { return false }
        // Disposable non-reference frames may be dropped without breaking the GOP chain.
        guard (flags & CapturePipeline.videoFlagDisposable) == 0 else { return false }
        let cooldownNs = UInt64(Self.droppedVideoKeyframeCooldownSec * 1_000_000_000.0)
        let shouldRequest: Bool = sendVideoDropKeyframeLock.withLock { lastNs in
            if lastNs > 0 && nowNs >= lastNs && (nowNs - lastNs) < cooldownNs {
                return false
            }
            lastNs = nowNs
            return true
        }
        if shouldRequest {
            capturePipeline?.requestKeyframe()
            return true
        }
        return false
    }

    /// Pure decision helper determining whether a video send backpressure status requires
    /// requesting a fresh IDR keyframe (debounced to prevent IDR storms under sustained congestion).
    internal static func shouldRequestKeyframeForVideoSend(
        status: Int32,
        flags: UInt8,
        nowUptime: TimeInterval,
        lastIdrRequestUptime: TimeInterval,
        minIntervalSec: TimeInterval = 0.25
    ) -> Bool {
        guard status == VELA_SEND_QUEUE_FULL else { return false }
        let isDisposable = (flags & 0x02) != 0
        guard !isDisposable else { return false }
        return (nowUptime - lastIdrRequestUptime) >= minIntervalSec
    }

    private func sendVideoBuffer(
        gopId: UInt32,
        frameId: UInt32,
        ptsUs: UInt64,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        flags: UInt8,
        annexB: UnsafeBufferPointer<UInt8>
    ) {
        let isKeyframe = (flags & 0x01) != 0
        if isKeyframe && fastDesktopStateLock.withLock({ $0 == .transitioning }) {
            workQueue.async { [weak self] in
                self?.completePostUnlockTransitionIfNeeded(reason: "first_post_unlock_keyframe")
            }
        }
        guard let h = currentServerHandle(),
              let base = annexB.baseAddress,
              annexB.count > 0 else { return }
        let status = vela_server_send_video_ex(h, gopId, frameId, ptsUs, width, height, codec.wireId, flags, base, annexB.count)
        if status != VELA_SEND_OK && status != VELA_SEND_QUEUE_FULL {
            let now = ProcessInfo.processInfo.systemUptime
            let shouldLog: Bool = videoBackpressureLock.withLock {
                if now - lastVideoSendErrWarnUptime >= 5.0 {
                    lastVideoSendErrWarnUptime = now
                    return true
                }
                return false
            }
            if shouldLog {
                VelaDiagnosticLog.log("capture", level: "WARN", "vela_server_send_video_ex returned status=\(status) gop=\(gopId) frame=\(frameId) bytes=\(annexB.count)")
            }
            return
        }
        guard status == VELA_SEND_QUEUE_FULL else { return }

        let isDisposable = (flags & 0x02) != 0
        telemetry.recordQueueFull(isDisposable: isDisposable)

        let now = ProcessInfo.processInfo.systemUptime
        let shouldRequestIdr: Bool = videoBackpressureLock.withLock {
            if isDisposable {
                videoBackpressureDroppedDisposableFrames &+= 1
                return false
            }
            videoBackpressureDroppedRefFrames &+= 1
            if Self.shouldRequestKeyframeForVideoSend(
                status: status,
                flags: flags,
                nowUptime: now,
                lastIdrRequestUptime: lastVideoBackpressureIdrUptime
            ) {
                lastVideoBackpressureIdrUptime = now
                return true
            }
            return false
        }
        if shouldRequestIdr {
            workQueue.async { [weak self] in
                self?.capturePipeline?.requestKeyframe()
            }
        }
    }

    // MARK: - Testing Helpers

    internal var testCapturePipeline: CapturePipeline? {
        capturePipeline
    }

    internal func testSeedLockedSessionState(
        clientName: String,
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        codec: VelaVideoCodec = .hevc,
        screenSharingAvailable: Bool = true
    ) {
        workQueue.sync {
            let deviceKey = WorkspaceProfileStore.normalizeDeviceKey(clientName)
            self.currentClientDeviceKey = deviceKey
            self.isClientConnected = true
            self.lastObservedDisplayId = nil
            self.emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = true
                state.inputBlocked = false
                state.isAgentSessionActive = false
            }
            self.currentCodec = codec
            self.desiredDisplayTarget = "virtual"
            self.activeDisplayTargetId = "primary"
            self.requestedVirtualSpec = (width, height, scale, orientation)
            self.pendingLockedDisplaySpec = (width, height, scale, orientation, codec)
            self.cachedScreenSharingAvailable = screenSharingAvailable
            let snap = MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: screenSharingAvailable,
                suggestedUsername: NSUserName()
            )
            let outcome = self.desktopStateMachine.markScreenLocked(
                snapshot: snap,
                nowUptime: ProcessInfo.processInfo.systemUptime
            )
            self.fastDesktopStateLock.withLock { $0 = outcome.state }
        }
    }

    internal func testTriggerScreenLockedSync(snapshot: MacDesktopSystemSnapshot? = nil) {
        workQueue.sync {
            self.handleScreenLockedOnWorkQueue(overrideSnapshot: snapshot)
        }
    }

    internal func testTriggerScreenUnlockedSync(snapshot: MacDesktopSystemSnapshot? = nil) {
        workQueue.sync {
            self.handleScreenUnlockedOnWorkQueue(overrideSnapshot: snapshot)
        }
    }

    internal func testSimulatePostUnlockKeyframeSync() {
        workQueue.sync {
            self.completePostUnlockTransitionIfNeeded(reason: "test_keyframe")
        }
    }

    internal func testSetDesktopStateSync(snapshot: MacDesktopSystemSnapshot) {
        workQueue.sync {
            _ = self.refreshDesktopStateOnWorkQueue(snapshot: snapshot, emitIfChanged: false)
        }
    }

    internal var testCurrentDesktopState: VelaDesktopStateKind {
        workQueue.sync { self.currentDesktopState }
    }

    internal var testDesiredDisplayTarget: String {
        workQueue.sync { self.desiredDisplayTarget }
    }

    internal var testHasActiveRfbBridge: Bool {
        rfbBridgeLock.withLock { rfbBridgeStorage?.isConnected ?? false }
    }

    internal var testIsRfbBridgePaused: Bool {
        rfbBridgeLock.withLock { rfbBridgeStorage?.isPaused ?? false }
    }

    internal func testSetClipboardSync(_ sync: ClipboardSyncManager?) {
        workQueue.sync {
            self.clipboardSync?.stopMonitoring()
            self.clipboardSync = sync
        }
    }

    internal func testSeedRestoredSessionState(
        clientName: String,
        clientId: String? = nil,
        displayID: CGDirectDisplayID = CGMainDisplayID(),
        width: UInt16 = 1920,
        height: UInt16 = 1080,
        scale: UInt8 = 2,
        orientation: VelaOrientation = .landscape,
        codec: VelaVideoCodec = .hevc
    ) {
        workQueue.sync {
            let trimmedId = clientId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let deviceKey = WorkspaceProfileStore.normalizeDeviceKey(trimmedId.isEmpty ? clientName : trimmedId)
            self.currentClientDeviceKey = deviceKey
            self.isClientConnected = true
            self.lastObservedDisplayId = nil
            self.emergencyStopStateLock.withLock { state in
                state.remoteSessionActive = true
                state.inputBlocked = false
                state.isAgentSessionActive = false
            }
            self.currentCodec = codec
            self.desiredDisplayTarget = "virtual"
            self.activeDisplayTargetId = "virtual"
            self.pendingLockedDisplaySpec = nil
            self.activeDisplayID = displayID
            self.activeDisplayScale = scale
            self.activeDisplayOrientation = orientation
            let interactiveOutcome = self.desktopStateMachine.evaluate(
                snapshot: MacDesktopSystemSnapshot(screenIsLocked: false),
                nowUptime: ProcessInfo.processInfo.systemUptime
            )
            self.fastDesktopStateLock.withLock { $0 = interactiveOutcome.state }
            if let saved = workspaceProfileStore.profile(forClient: deviceKey) {
                self.displayPlacement = saved.resolvedPlacement
                self.targetRefreshHz = saved.targetRefreshHz
                self.requestedColorMode = saved.resolvedColorMode
                self.restoredSavedWorkspaceProfile = true
            } else {
                self.restoredSavedWorkspaceProfile = false
            }
            self.activeStreamTarget = (displayID, width, height, codec)
            self.lastStartedCaptureConfig = EffectiveCaptureStreamConfig(
                displayID: displayID,
                width: width,
                height: height,
                codec: codec,
                fps: Int(self.targetRefreshHz),
                colorMode: self.resolvedVideoColorMode(),
                hideCursor: self.clientSupportsCursor
            )
            self.captureStartInvocationCount = 0
        }
    }

    internal func testSeedOutgoingFile(transferId: UInt64, url: URL, accepted: Bool = true) {
        workQueue.sync {
            let attrs = try? FileManager.default.attributesOfItem(atPath: url.path)
            let size = (attrs?[.size] as? NSNumber)?.uint64Value ?? 0
            if accepted {
                self.deliveries.start(transferId, filename: url.lastPathComponent, sizeBytes: size)
            } else {
                self.outgoingFiles[transferId] = (url, size)
            }
        }
    }

    internal var testOutgoingFileCount: Int {
        workQueue.sync { self.outgoingFiles.count + self.deliveries.count }
    }

    internal func testSeedIncomingFile(transferId: UInt64, filename: String, sizeBytes: UInt64, sha256Hex: String) {
        workQueue.sync {
            self.incomingFiles[transferId] = (filename: filename, sizeBytes: sizeBytes, sha256Hex: sha256Hex)
        }
    }

    internal var testIncomingFileCount: Int {
        workQueue.sync { self.incomingFiles.count }
    }

    internal func testHandleFileReceivedSync(_ data: Data) {
        workQueue.sync {
            self.handleFileReceivedEvent(data)
        }
    }

    internal func testProcessControlSync(_ msg: IncomingControl) {
        workQueue.sync {
            self.handleControl(msg)
        }
    }

    internal func testHandleFastInputSync(_ data: Data) {
        inputFastQueue.sync {
            self.handleFastInputEvent(data)
        }
    }

    internal func testHandleFfiEventSync(kind: UInt32, data: Data = Data()) {
        handleFfiEvent(kind: kind, data: data)
        fastControlQueue.sync {}
        textInjectQueue.sync {}
        inputFastQueue.sync {}
        workQueue.sync {}
    }

    internal func testDispatchFfiEventAsync(kind: UInt32, data: Data = Data()) {
        handleFfiEvent(kind: kind, data: data)
    }

    internal func testWaitForInputFastQueueSync() {
        inputFastQueue.sync {}
    }

    internal func testEnqueueWorkQueueBlock(_ block: @escaping @Sendable () -> Void) {
        workQueue.async(execute: block)
    }

    internal func testWaitForWorkQueueSync() {
        workQueue.sync {}
    }

    internal var testLastObservedDisplayId: String? {
        workQueue.sync { self.lastObservedDisplayId }
    }

    internal var testIsEmergencyStopInputBlocked: Bool {
        isEmergencyStopInputBlocked()
    }

    internal struct TestSessionSnapshot: Sendable {
        let currentClientDeviceKey: String?
        let targetRefreshHz: UInt16
        let displayPlacement: VelaDisplayPlacement
        let requestedColorMode: VelaVideoColorMode
        let resolvedColorMode: VelaVideoColorMode
        let captureStartCount: Int
        let pendingLockedWidth: UInt16?
        let pendingLockedHeight: UInt16?
        let pendingLockedScale: UInt8?
        let pendingLockedOrientation: VelaOrientation?
        let pendingLockedCodec: VelaVideoCodec?
    }

    internal var testSessionSnapshot: TestSessionSnapshot {
        workQueue.sync {
            TestSessionSnapshot(
                currentClientDeviceKey: self.currentClientDeviceKey,
                targetRefreshHz: self.targetRefreshHz,
                displayPlacement: self.displayPlacement,
                requestedColorMode: self.requestedColorMode,
                resolvedColorMode: self.resolvedVideoColorMode(),
                captureStartCount: self.captureStartInvocationCount,
                pendingLockedWidth: self.pendingLockedDisplaySpec?.width,
                pendingLockedHeight: self.pendingLockedDisplaySpec?.height,
                pendingLockedScale: self.pendingLockedDisplaySpec?.scale,
                pendingLockedOrientation: self.pendingLockedDisplaySpec?.orientation,
                pendingLockedCodec: self.pendingLockedDisplaySpec?.codec
            )
        }
    }

    private func sendStill(gopId: UInt32, frameId: UInt32, width: UInt16, height: UInt16, format: UInt8, data: Data) {
        onStillSentForTest?(gopId, frameId, width, height, format, data)
        guard let h = currentServerHandle() else { return }
        data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            _ = vela_server_send_still(h, gopId, frameId, width, height, format, base, data.count)
        }
    }

    private func handleClientMediaTelemetry(_ t: VelaClientMediaTelemetry) {
        let playoutMs = String(format: "%.1f", Double(t.playoutDelayMsX10) / 10.0)
        let ringMs = String(format: "%.1f", Double(t.aaudioRingMsX10) / 10.0)
        let summary = "ndk_active=\(t.ndkDecoderActive) ull=\(t.ultraLowLatencyActive) feeder_q=\(t.feederQueueDepth) playout_ms=\(playoutMs) decode_p95_us=\(t.decodeTimeUsP95) fps=\(t.renderedFps) aaudio_bound=\(t.aaudioDirectBound) aaudio_excl=\(t.aaudioExclusive) aaudio_ring_ms=\(ringMs) aaudio_underruns=\(t.aaudioUnderruns) ptr_dgram=\(t.pointerDeltaDgramSent) ptr_stream=\(t.pointerDeltaStreamSent)"
        VelaDiagnosticLog.log("client-media", summary)
        onClientMediaTelemetryForTest?(t, summary)
    }

    private func submitAudioPcmF32(
        ptsUs: UInt64,
        sampleRate: UInt32,
        channels: UInt8,
        pcmF32: UnsafeBufferPointer<Float>,
        numFrames: Int
    ) {
        guard numFrames > 0, let base = pcmF32.baseAddress else { return }
        if let hook = onAudioPcmSubmittedForTest {
            hook(ptsUs, sampleRate, channels, Array(pcmF32), numFrames)
        }
        guard let h = currentServerHandle() else { return }
        let accepted = vela_server_submit_audio_pcm_f32(h, ptsUs, sampleRate, channels, base, numFrames)
        if !accepted {
            let now = ProcessInfo.processInfo.systemUptime
            let warnCount: UInt64? = audioSendLock.withLock {
                droppedOutboundAudioFrames &+= 1
                let count = droppedOutboundAudioFrames
                if count == 1 || count % 25 == 0 || (now - lastAudioDropWarnUptime) >= 1.0 {
                    lastAudioDropWarnUptime = now
                    return count
                }
                return nil
            }
            if let count = warnCount {
                VelaDiagnosticLog.log(
                    "audio",
                    level: "WARN",
                    "Dropped outbound PCM audio chunk (rusty-opus / queue full or disconnected) ptsUs=\(ptsUs) sr=\(sampleRate) ch=\(channels) frames=\(numFrames) totalDrops=\(count)"
                )
            }
        }
    }
}

private func hostEventTrampoline(
    userdata: UnsafeMutableRawPointer?,
    eventKind: UInt32,
    data: UnsafePointer<UInt8>?,
    len: Int
) {
    guard let userdata else { return }
    let box = Unmanaged<HostSessionController.CallbackBox>.fromOpaque(userdata).takeUnretainedValue()
    guard let ctrl = box.owner else { return }
    let bytes = (data != nil && len > 0) ? Data(bytes: data!, count: len) : Data()
    ctrl.handleFfiEvent(kind: eventKind, data: bytes)
}
