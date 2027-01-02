import AppKit
import AVFoundation
import CoreMedia
import Foundation
import os
import SwiftUI
import VelaHostCore

// MARK: - SwiftUI Representable Bridge

private struct VelaViewerCanvasRepresentable: NSViewRepresentable {
    let canvasView: VelaViewerCanvasNSView

    func makeNSView(context: Context) -> VelaViewerCanvasNSView {
        canvasView
    }

    func updateNSView(_ nsView: VelaViewerCanvasNSView, context: Context) {}
}

// MARK: - Viewer File Transfer Models

struct ViewerIncomingFileOffer: Identifiable, Equatable, Sendable {
    let id: UInt64
    let filename: String
    let sizeBytes: UInt64
    let sha256Hex: String
}

enum ViewerFileTransferDirection: Equatable, Sendable {
    case sending
    case receiving
}

struct ViewerActiveFileTransfer: Equatable, Sendable {
    let transferId: UInt64
    let direction: ViewerFileTransferDirection
    let filename: String
    var bytesDone: UInt64
    var totalBytes: UInt64
}

struct ViewerFileTransferBanner: Equatable, Sendable {
    let message: String
    let isError: Bool
    let savedURL: URL?
    var awaitingReceipt = false
}

private struct SlotFileTransferState {
    var deliveries = FileDeliveryTracker()
    var pendingIncoming: [ViewerIncomingFileOffer] = []
    var acceptedIncoming: [UInt64: ViewerIncomingFileOffer] = [:]
    var pendingOutgoing: [UInt64: (url: URL, filename: String, sizeBytes: UInt64)] = [:]
    var activeTransfer: ViewerActiveFileTransfer?
    var banner: ViewerFileTransferBanner?
}

// MARK: - Viewer View Model

// MARK: - Unified Viewer Action Registry & Responsive Layout Policy

/// Secondary viewer toolbar actions shared by both windowed `connectedToolbar` and `fullScreenFloatingHud`.
/// Rendered inline when available width permits, and moved cleanly (without duplication) into the shared
/// `More` menu when width tightens or multiple host tabs are open.
enum VelaViewerSecondaryAction: String, CaseIterable, Identifiable, Equatable {
    case clipboard
    case rawMouse
    case sendFile
    case displayMode
    case refreshRate

    var id: String { rawValue }
}

struct VelaViewerToolbarLayoutPlan: Equatable {
    let inlineSecondary: [VelaViewerSecondaryAction]
    let overflowSecondary: [VelaViewerSecondaryAction]
    let showInlineTelemetry: Bool

    func isInline(_ action: VelaViewerSecondaryAction) -> Bool {
        inlineSecondary.contains(action)
    }
}

enum VelaViewerToolbarLayoutPolicy {
    /// Computes deterministic inline vs overflow placement shared by windowed `connectedToolbar`
    /// and `fullScreenFloatingHud`.
    /// Primary (always inline): Host tabs | Display target | Audio | Fullscreen | More | Disconnect.
    /// Secondary priority: Clipboard -> FPS Relative Mouse -> Send File -> Display Mode -> Refresh Rate.
    /// Tertiary: Telemetry pill (inline only when breathing room remains; otherwise surfaced inside More).
    static func plan(
        availableWidth: CGFloat,
        compact: Bool,
        hostTabCount: Int,
        hasDisplayTarget: Bool,
        supportsDisplayMode: Bool,
        hasTelemetry: Bool,
        hasGamepadPill: Bool,
        hasHdrBadge: Bool = false
    ) -> VelaViewerToolbarLayoutPlan {
        let baseChrome: CGFloat = compact ? 148 : 156
        let perTabWidth: CGFloat = compact ? 116 : 128
        let addTabWidth: CGFloat = hostTabCount < VelaViewerSessionPool.maxConcurrentHosts ? 30 : 0
        let tabsWidth = CGFloat(max(1, hostTabCount)) * perTabWidth + addTabWidth
        let displayTargetWidth: CGFloat = hasDisplayTarget ? (compact ? 88 : 104) : 0
        let primaryActionsWidth: CGFloat = compact ? 234 : 182 // Audio + Fullscreen + More + Disconnect
        let gamepadWidth: CGFloat = hasGamepadPill ? 104 : 0
        let hdrBadgeWidth: CGFloat = hasHdrBadge ? (compact ? 54 : 60) : 0

        var remaining = availableWidth - (baseChrome + tabsWidth + displayTargetWidth + primaryActionsWidth + gamepadWidth + hdrBadgeWidth)

        let candidates: [(action: VelaViewerSecondaryAction, cost: CGFloat)] = [
            (.clipboard, compact ? 34 : 36),
            (.rawMouse, compact ? 34 : 36),
            (.sendFile, compact ? 34 : 36),
            (.displayMode, compact ? 88 : 96),
            (.refreshRate, compact ? 74 : 84),
        ].filter { entry in
            entry.action != .displayMode || supportsDisplayMode
        }

        var inlineSecondary: [VelaViewerSecondaryAction] = []
        var overflowSecondary: [VelaViewerSecondaryAction] = []

        for candidate in candidates {
            if remaining >= candidate.cost {
                inlineSecondary.append(candidate.action)
                remaining -= candidate.cost
            } else {
                overflowSecondary.append(candidate.action)
            }
        }

        let telemetryCost: CGFloat = compact ? 144 : 162
        let showInlineTelemetry = hasTelemetry && remaining >= telemetryCost

        return VelaViewerToolbarLayoutPlan(
            inlineSecondary: inlineSecondary,
            overflowSecondary: overflowSecondary,
            showInlineTelemetry: showInlineTelemetry
        )
    }
}

/// Locally intercepted shortcuts that users can explicitly forward to the active remote computer
/// via the Viewer's "发送到远程" submenu while preserving bare `Esc` direct hardware passthrough.
/// Labels adapt to the active remote OS (`MacAdaptive` on Windows translates Command -> Ctrl).
struct VelaRemoteShortcutPreset: Identifiable, Equatable {
    let id: String
    let title: String
    let shortcutBadge: String
    let keyCode: UInt16
    let modifiers: UInt32

    static let macOSInterceptedLocalShortcuts: [VelaRemoteShortcutPreset] = [
        VelaRemoteShortcutPreset(id: "cmd_1", title: "发送 ⌘1", shortcutBadge: "⌘1", keyCode: 18, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "cmd_2", title: "发送 ⌘2", shortcutBadge: "⌘2", keyCode: 19, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "cmd_3", title: "发送 ⌘3", shortcutBadge: "⌘3", keyCode: 20, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "cmd_4", title: "发送 ⌘4", shortcutBadge: "⌘4", keyCode: 21, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "ctrl_tab", title: "发送 ⌃Tab", shortcutBadge: "⌃Tab", keyCode: 48, modifiers: 0x02),
        VelaRemoteShortcutPreset(id: "ctrl_shift_tab", title: "发送 ⌃⇧Tab", shortcutBadge: "⌃⇧Tab", keyCode: 48, modifiers: 0x02 | 0x01),
        VelaRemoteShortcutPreset(id: "ctrl_cmd_f", title: "发送 ⌃⌘F（远程全屏）", shortcutBadge: "⌃⌘F", keyCode: 3, modifiers: 0x02 | 0x08),
    ]

    /// On Windows remotes (`KeyTranslationMode::MacAdaptive`), `0x08` (Command) translates to `Ctrl`,
    /// while `Ctrl+Command+F` would become `Ctrl+Win+F` instead of fullscreen, so `⌃⌘F` is omitted.
    static let windowsInterceptedLocalShortcuts: [VelaRemoteShortcutPreset] = [
        VelaRemoteShortcutPreset(id: "win_ctrl_1", title: "发送 Ctrl+1", shortcutBadge: "Ctrl+1", keyCode: 18, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "win_ctrl_2", title: "发送 Ctrl+2", shortcutBadge: "Ctrl+2", keyCode: 19, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "win_ctrl_3", title: "发送 Ctrl+3", shortcutBadge: "Ctrl+3", keyCode: 20, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "win_ctrl_4", title: "发送 Ctrl+4", shortcutBadge: "Ctrl+4", keyCode: 21, modifiers: 0x08),
        VelaRemoteShortcutPreset(id: "win_ctrl_tab", title: "发送 Ctrl+Tab", shortcutBadge: "Ctrl+Tab", keyCode: 48, modifiers: 0x02),
        VelaRemoteShortcutPreset(id: "win_ctrl_shift_tab", title: "发送 Ctrl+Shift+Tab", shortcutBadge: "Ctrl+Shift+Tab", keyCode: 48, modifiers: 0x02 | 0x01),
    ]

    static func presets(forHostOs hostOs: String) -> [VelaRemoteShortcutPreset] {
        hostOs.lowercased() == "windows" ? windowsInterceptedLocalShortcuts : macOSInterceptedLocalShortcuts
    }
}

@MainActor
final class VelaDesktopViewerViewModel: ObservableObject {
    // Quick-connect / editing fields
    @Published var hostNameInput: String = ""
    @Published var hostAddress: String = ""
    @Published var pairingToken: String = ""
    @Published var pinnedFingerprint: String = ""
    @Published var p2pEndpointId: String = ""

    // Saved hosts, LAN discovery & multi-host pool
    @Published var savedHosts: [VelaSavedHost] = []
    @Published var discoveredHosts: [VelaDiscoveredHost] = []
    @Published var connectedSlots: [VelaViewerHostSlotState] = []
    @Published var activeHostId: String?
    @Published var editingHostId: String?
    @Published var renameTargetHost: VelaSavedHost?
    @Published var renameDraft: String = ""
    @Published var showManualForm: Bool = false
    @Published var showAddHostSheet: Bool = false

    // Active slot session state & live telemetry
    @Published var isConnecting: Bool = false
    @Published var isConnected: Bool = false
    @Published var activeFailureMessage: String?
    @Published var activeHostName: String = ""
    @Published var activeHostOs: String = "unknown"
    @Published var statusText: String = VelaAppL10n.string("viewer.status.onboarding")
    @Published var remoteResolutionText: String = ""
    @Published var liveFps: Int = 0
    @Published var liveRttMs: Int?
    @Published var remoteBitrateKbps: UInt32 = 0
    @Published var focusNoticeText: String?
    @Published var remoteScreenLocked: Bool = false
    @Published var remoteScreenSharingAvailable: Bool = false
    @Published var remoteLockSuggestedUsername: String = ""
    @Published var remoteDesktopState: VelaDesktopStateKind = .interactive
    @Published var remoteCanCaptureSecureDesktop: Bool = false
    @Published var remoteCanSendSas: Bool = false
    @Published var remoteDesktopName: String = ""
    @Published var unlockForm = VelaViewerUnlockFormState()
    @Published var activeColorPrimaries: String?
    @Published var activeColorTransfer: String?
    @Published var isHdrPqActive: Bool = false
    @Published var screenSupportsEdr: Bool = false

    // Display target, display mode, audio & clipboard controls
    @Published var activeHostDisplays: [VelaHostDisplayInfo] = []
    @Published var activeDisplayTargetId: String = "primary"
    @Published var activeHostVirtualSupported: Bool = false
    @Published var activeSlotSupportsDisplayTarget: Bool = false
    @Published var displayMode: VelaViewerDisplayMode = .auto
    @Published var customDisplayResolution: VelaCustomDisplayResolution = .defaultValue
    @Published var showCustomResolutionSheet: Bool = false
    @Published var customWidthDraft: String = "2560"
    @Published var customHeightDraft: String = "1440"
    @Published var customScaleDraft: UInt8 = 1
    @Published var customResolutionError: String?
    @Published var preferredRefreshHz: UInt16 = 0 // 0 = auto (matches Mac display)
    @Published var audioEnabled: Bool = true
    @Published var hostAudioSupported: Bool = false
    @Published var clipboardSyncEnabled: Bool = true

    // Full-screen HUD state
    @Published var isFullScreen: Bool = false
    @Published var isRawMouseModeEnabled: Bool = false
    @Published var showFullScreenHud: Bool = false

    // Gamepad passthrough & USB GIP conflict state
    @Published var gamepadSummary = MacGamepadSummaryState()
    @Published var activeGamepadDriverReady: Bool = true
    @Published var activeGamepadWarningMessage: String?

    // Bidirectional file transfer state (active slot projection)
    @Published var pendingIncomingFileOffer: ViewerIncomingFileOffer?
    @Published var activeFileTransfer: ViewerActiveFileTransfer?
    @Published var fileTransferBanner: ViewerFileTransferBanner?
    @Published var isDragHoveringFiles: Bool = false

    let canvasView = VelaViewerCanvasNSView(frame: NSRect(x: 0, y: 0, width: 1200, height: 760))
    let hostsStore: VelaSavedHostsStore
    let bonjourBrowser = VelaBonjourBrowser()

    private let sessionPool = VelaViewerSessionPool()
    private let inputLifecycleCoordinator: VelaViewerInputLifecycleCoordinator
    private let videoPipeline: VelaViewerVideoPipeline
    private let audioPlayer = VelaViewerAudioPlayer()
    private let displaySleepAssertion = VelaViewerDisplaySleepAssertion()
    private let cursorCache = VelaRemoteCursorCache()
    private let lastCursorShapeLock = OSAllocatedUnfairLock(initialState: (hash: UInt64(0), visible: true))
    private let activeGamepadBridgeBox = WeakBridgeBox()

    private final class WeakBridgeBox: @unchecked Sendable {
        private let lock = NSLock()
        private weak var _bridge: VelaClientBridge?

        var bridge: VelaClientBridge? {
            get { lock.withLock { _bridge } }
            set { lock.withLock { _bridge = newValue } }
        }
    }

    private var bridges: [String: VelaClientBridge] = [:]
    private var slotRoutes: [String: SlotRouteHandle] = [:]
    private var slotScreenLockInfo: [String: (locked: Bool, screenSharingAvailable: Bool, suggestedUsername: String)] = [:]
    private var slotColorMetadata: [String: (primaries: String?, transfer: String?)] = [:]
    private var slotLastAdvertisedEdr: [String: Bool] = [:]
    private var edrState = VelaViewerEdrState()
    private var slotGamepadStatus: [String: (driverReady: Bool, warningMessage: String?)] = [:]
    private var slotFileTransfers: [String: SlotFileTransferState] = [:]
    private var nextFileTransferId: UInt64 = 1 << 40
    private static let maxFileTransferBytes: UInt64 = 512 * 1024 * 1024
    private static let maxPendingFileOffers: Int = 16
    private let fileTransferQueue = DispatchQueue(label: "com.vela.viewer.filetransfer", qos: .utility)
    private lazy var downloadsDirectoryURL: URL = {
        let dir = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Downloads", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }()
    private var announcedGamepadSlotsByHost: [String: Set<UInt8>] = [:]
    private var lastLoggedViewerVideoKeyBySlot: [String: String] = [:]
    private var lastLoggedViewerStatsAtBySlot: [String: TimeInterval] = [:]
    private var autoReconnectAttemptBySlot: [String: Int] = [:]
    private var autoReconnectTasksBySlot: [String: DispatchWorkItem] = [:]
    private static let autoReconnectDelaysSec: [Double] = VelaViewerSessionPool.autoReconnectDelaysSec
    private var nextUnlockRequestId: UInt32 = 1
    private var gamepadRetryAttemptBySlot: [String: Int] = [:]
    private var gamepadRetryTasksBySlot: [String: DispatchWorkItem] = [:]
    private var gamepadBridge: MacGamepadSessionBridge?
    private var clipboardSync: ClipboardSyncManager?
    private var pingTimer: Timer?
    private var resizeDebounceWorkItem: DispatchWorkItem?
    private var focusNoticeWorkItem: DispatchWorkItem?
    private var hudStateMachine = VelaFullScreenHudStateMachine()
    private var hudHideWorkItem: DispatchWorkItem?
    private var bonjourCancellable: AnyObject?
    private var isViewerWindowVisible: Bool = false

    var onRequestToggleFullScreen: (() -> Void)?

    var hasAnyConnectedSlot: Bool {
        sessionPool.hasAnyConnectedSlot
    }

    var hasAnyOpenSlot: Bool {
        !connectedSlots.isEmpty
    }

    var isActiveSlotFailed: Bool {
        !isConnecting && !isConnected && activeFailureMessage != nil
    }

    var canAddMoreHosts: Bool {
        connectedSlots.count < VelaViewerSessionPool.maxConcurrentHosts
    }

    var unlockBarState: VelaViewerUnlockBarState {
        VelaViewerUnlockBarState.resolve(
            hostOs: activeHostOs,
            desktopState: remoteDesktopState,
            legacyScreenLocked: remoteScreenLocked,
            screenSharingAvailable: remoteScreenSharingAvailable,
            canCaptureSecureDesktop: remoteCanCaptureSecureDesktop,
            canSendSas: remoteCanSendSas,
            suggestedUsername: remoteLockSuggestedUsername,
            desktopName: remoteDesktopName
        )
    }

    /// True ONLY when connected to a locked Windows Host whose Winlogon LockGdiPump/unlock path
    /// is available; kept for compatibility alongside `unlockBarState`.
    var canTypePasswordToUnlockRemote: Bool {
        unlockBarState.mode == .unlockForm
    }

    var remoteScreenLockBannerText: String {
        if let hint = unlockBarState.actionHintText, !hint.isEmpty {
            return "\(unlockBarState.titleText) · \(hint)"
        }
        return unlockBarState.titleText
    }

    private var activeBridge: VelaClientBridge? {
        guard let id = activeHostId else { return nil }
        return bridges[id]
    }

    init(
        hostsStore: VelaSavedHostsStore = VelaSavedHostsStore(),
        localHostFingerprint: String = ""
    ) {
        self.hostsStore = hostsStore
        self.inputLifecycleCoordinator = VelaViewerInputLifecycleCoordinator(
            pool: sessionPool,
            heldInputs: canvasView.heldInputs
        )
        self.videoPipeline = VelaViewerVideoPipeline(hdrDisplayLayer: canvasView.hdrDisplayLayer)

        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Library/Application Support", isDirectory: true)
        let identityDir = appSupport.appendingPathComponent("VelaHost/client-identity", isDirectory: true)
        try? FileManager.default.createDirectory(at: identityDir, withIntermediateDirectories: true)
        _ = VelaClientBridge.setIdentityDirectory(identityDir.path)

        savedHosts = hostsStore.list()

        bonjourCancellable = bonjourBrowser.$discoveredHosts
            .receive(on: RunLoop.main)
            .sink { [weak self] hosts in
                self?.discoveredHosts = hosts
            }
        bonjourBrowser.start(excludingLocalFingerprint: localHostFingerprint)

        wireVideoPipeline()
        wireCanvasInputs()
    }

    /// Side-effect-free preview initializer for deterministic offscreen toolbar & fullscreen HUD snapshots.
    private init(previewHostsStore: VelaSavedHostsStore) {
        self.hostsStore = previewHostsStore
        self.inputLifecycleCoordinator = VelaViewerInputLifecycleCoordinator(
            pool: sessionPool,
            heldInputs: canvasView.heldInputs
        )
        self.videoPipeline = VelaViewerVideoPipeline(hdrDisplayLayer: canvasView.hdrDisplayLayer)
    }

    static func makePreview(
        hostNames: [(name: String, os: String)] = [("Studio-Win11", "windows")],
        isFullScreen: Bool = false,
        isRawMouseModeEnabled: Bool = false,
        clipboardSyncEnabled: Bool = true,
        audioEnabled: Bool = true
    ) -> VelaDesktopViewerViewModel {
        let previewURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-viewer-preview-\(UUID().uuidString).json")
        let vm = VelaDesktopViewerViewModel(previewHostsStore: VelaSavedHostsStore(fileURL: previewURL))
        let syntheticFp = String(repeating: "ab", count: 32)
        var slots: [VelaViewerHostSlotState] = []
        for (idx, item) in hostNames.enumerated() {
            let saved = VelaSavedHost(
                id: "preview-slot-\(idx)",
                name: item.name,
                hostOs: item.os,
                lanIp: "192.168.1.\(60 + idx)",
                port: 47890,
                fingerprint: syntheticFp,
                displayMode: .qhd1440p,
                preferredRefreshHz: 120,
                audioEnabled: audioEnabled
            )
            var slot = VelaViewerHostSlotState(savedHost: saved, connectionEpoch: UInt64(idx + 1))
            slot.isConnecting = false
            slot.isTransportConnected = true
            slot.isConnected = true
            slot.isStandby = idx > 0
            slot.supportsDisplayTargetAndPause = true
            slot.virtualSupported = true
            slot.activeDisplayId = "virtual"
            slot.displays = [
                VelaHostDisplayInfo(id: "virtual", name: "虚拟副屏", width: 2560, height: 1440, scale: 1, isPrimary: false, isVirtual: true),
                VelaHostDisplayInfo(id: "primary", name: "主显示器", width: 3840, height: 2160, scale: 2, isPrimary: true, isVirtual: false),
            ]
            slot.liveFps = 120
            slot.liveRttMs = 4
            slot.remoteResolutionText = "2560×1440 · HEVC"
            slots.append(slot)
        }
        vm.connectedSlots = slots
        vm.activeHostId = slots.first?.id
        vm.activeHostName = slots.first?.hostName ?? ""
        vm.activeHostOs = slots.first?.hostOs ?? "windows"
        vm.isConnected = true
        vm.isConnecting = false
        vm.activeHostDisplays = slots.first?.displays ?? []
        vm.activeDisplayTargetId = "virtual"
        vm.activeHostVirtualSupported = true
        vm.activeSlotSupportsDisplayTarget = true
        vm.displayMode = .qhd1440p
        vm.preferredRefreshHz = 120
        vm.audioEnabled = audioEnabled
        vm.clipboardSyncEnabled = clipboardSyncEnabled
        vm.isRawMouseModeEnabled = isRawMouseModeEnabled
        vm.liveFps = 120
        vm.liveRttMs = 4
        vm.remoteResolutionText = "2560×1440 · HEVC"
        vm.isFullScreen = isFullScreen
        vm.showFullScreenHud = isFullScreen
        return vm
    }

    deinit {
        displaySleepAssertion.release(resetVisibility: true)
    }

    func setViewerWindowVisible(_ visible: Bool) {
        isViewerWindowVisible = visible
        syncDisplaySleepAssertion()
    }

    private func syncDisplaySleepAssertion() {
        displaySleepAssertion.sync(
            hasConnectedSession: sessionPool.hasAnyConnectedSlot,
            isWindowVisible: isViewerWindowVisible
        )
    }

    func shutdown() {
        isViewerWindowVisible = false
        displaySleepAssertion.release(resetVisibility: true)
        bonjourBrowser.stop()
        disconnect()
    }

    // MARK: - Wiring

    private func wireVideoPipeline() {
        videoPipeline.onStats = { [weak self] stats in
            guard let self, let slotId = self.activeHostId, self.isConnected else { return }
            let bitSuffix = stats.isTenBit ? " 10-bit" : ""
            let res = "\(stats.width)×\(stats.height) · \(stats.codec.rawValue)\(bitSuffix)"
            self.sessionPool.updateSlot(slotId) { slot in
                if stats.width > 0 && stats.height > 0 {
                    slot.remoteVideoSize = CGSize(width: Int(stats.width), height: Int(stats.height))
                    slot.remoteResolutionText = res
                }
                slot.liveFps = stats.fps
            }
            if stats.width > 0 && stats.height > 0 {
                let videoKey = "\(stats.width)x\(stats.height)|\(stats.codec.rawValue)|\(stats.isTenBit)"
                if self.lastLoggedViewerVideoKeyBySlot[slotId] != videoKey {
                    self.lastLoggedViewerVideoKeyBySlot[slotId] = videoKey
                    let hostName = self.sessionPool.slot(for: slotId)?.hostName ?? slotId
                    VelaDiagnosticLog.log(
                        "viewer",
                        "Video stream active host=\(hostName) res=\(stats.width)x\(stats.height) codec=\(stats.codec.rawValue) tenBit=\(stats.isTenBit) fps=\(stats.fps)"
                    )
                }
                let sz = CGSize(width: Int(stats.width), height: Int(stats.height))
                if self.canvasView.remoteVideoSize != sz {
                    self.canvasView.remoteVideoSize = sz
                }
                if self.remoteResolutionText != res {
                    self.remoteResolutionText = res
                }
            }
            if self.liveFps != stats.fps {
                self.liveFps = stats.fps
            }
            let updatedSlots = self.sessionPool.orderedSlots
            if self.connectedSlots != updatedSlots {
                self.connectedSlots = updatedSlots
            }
        }
        videoPipeline.onRequestKeyframe = { [weak self] in
            guard let req = ProtocolCodec.requestKeyframeJSON() else { return }
            _ = self?.activeBridge?.sendControlJSON(req)
        }
        videoPipeline.onPresentSdrPixelBuffer = { [weak self] pixelBuffer in
            self?.canvasView.presentSdrPixelBuffer(pixelBuffer)
        }
        videoPipeline.onPresentSdrPixelBufferAndClearStill = { [weak self] pixelBuffer in
            self?.canvasView.presentSdrPixelBuffer(pixelBuffer, clearingStillOverlay: true)
        }
        videoPipeline.onHdrModeChanged = { [weak self] enabled in
            guard let self else { return }
            self.canvasView.setHdrMode(enabled)
            self.edrState.updateTenBitStreamActive(enabled)
            self.canvasView.setExtendedDynamicRangeEnabled(self.edrState.shouldEnableLayerEdr)
        }
        videoPipeline.onStillImageReady = { [weak self] cgImage in
            guard let self else { return }
            if let cgImage,
               cgImage.width > 0,
               cgImage.height > 0,
               (self.canvasView.remoteVideoSize == .zero || self.remoteScreenLocked) {
                self.canvasView.remoteVideoSize = CGSize(width: cgImage.width, height: cgImage.height)
            }
            self.canvasView.setStillOverlayImage(cgImage)
        }
    }

    private func wireCanvasInputs() {
        canvasView.onPointerMove = { [weak self] x, y, seq in
            self?.videoPipeline.recordUserInput()
            _ = self?.activeBridge?.sendFastInputEx(op: .pointerMove, flags: 0, aux: seq, f0: x, f1: y)
        }
        canvasView.onPointerDelta = { [weak self] dx, dy, seq in
            self?.videoPipeline.recordUserInput()
            _ = self?.activeBridge?.sendFastInputEx(op: .pointerDelta, flags: 0, aux: seq, f0: dx, f1: dy)
        }
        canvasView.onRawMouseStateChanged = { [weak self] enabled in
            self?.isRawMouseModeEnabled = enabled
        }
        canvasView.onMouseButton = { [weak self] x, y, btn, down in
            self?.videoPipeline.recordUserInput()
            guard let data = ProtocolCodec.pointerButton(xNorm: x, yNorm: y, button: btn, down: down) else { return }
            _ = self?.activeBridge?.sendControlJSON(data)
        }
        canvasView.onScroll = { [weak self] x, y, dx, dy, phaseFlag in
            self?.videoPipeline.recordUserInput()
            _ = self?.activeBridge?.sendFastInput(op: .scroll, flags: phaseFlag, a: x, b: y, c: dx, d: dy)
        }
        canvasView.onPinchZoom = { [weak self] delta, x, y in
            self?.videoPipeline.recordUserInput()
            guard let data = ProtocolCodec.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y) else { return }
            _ = self?.activeBridge?.sendControlJSON(data)
        }
        canvasView.onKeyEvent = { [weak self] keycode, mods, down in
            self?.videoPipeline.recordUserInput()
            guard let data = ProtocolCodec.keyInput(macKeycode: keycode, modifiers: mods, down: down) else { return }
            _ = self?.activeBridge?.sendControlJSON(data)
        }
        canvasView.onResignFirstResponderFlush = { [weak self] in
            self?.flushHeldInputsForFocusLoss()
        }
        canvasView.onTopEdgeHoverChanged = { [weak self] hovered in
            self?.handleFullScreenEdgeHover(hovered)
        }
        canvasView.onToggleFullScreenRequested = { [weak self] in
            self?.onRequestToggleFullScreen?()
        }
        canvasView.onSwitchHostTabShortcut = { [weak self] number in
            self?.switchToShortcutTab(number) ?? false
        }
        canvasView.onCycleHostTabShortcut = { [weak self] forward in
            self?.cycleSlot(forward: forward) ?? false
        }
        canvasView.onFileUrlsDropped = { [weak self] urls in
            self?.sendLocalFiles(urls)
        }
        canvasView.onDragHoverChanged = { [weak self] hovering in
            self?.isDragHoveringFiles = hovering
        }
    }

    // MARK: - Saved & Discovered Host Actions

    func reloadSavedHosts() {
        savedHosts = hostsStore.list()
    }

    func connectToSavedHost(_ host: VelaSavedHost) {
        let dialHost = VelaViewerSessionPool.ephemeralDialHost(
            for: host,
            mergingDiscovered: discoveredHosts
        )
        hostNameInput = dialHost.name
        hostAddress = dialHost.candidatesCSV ?? ""
        pinnedFingerprint = dialHost.fingerprint
        p2pEndpointId = dialHost.p2pEndpointId
        pairingToken = dialHost.pairingToken
        displayMode = dialHost.displayMode
        customDisplayResolution = dialHost.customDisplayResolution ?? .defaultValue
        preferredRefreshHz = dialHost.preferredRefreshHz
        audioEnabled = dialHost.audioEnabled
        startSlotConnection(for: dialHost)
    }

    func connectToDiscoveredHost(_ host: VelaDiscoveredHost) {
        if let existing = hostsStore.find(fingerprint: host.fingerprint) {
            // Do NOT overwrite persisted `VelaSavedHost.lanIp`/`hostOs` from unauthenticated Bonjour mDNS;
            // pass mDNS candidate IPs ephemerally and persist only after mTLS certificate pinning succeeds.
            let ephemeralDialHost = VelaViewerSessionPool.ephemeralDialHost(from: existing, discovered: host)
            connectToSavedHost(ephemeralDialHost)
            return
        }

        let draft = VelaSavedHost(
            name: host.name,
            hostOs: host.hostOs,
            lanIp: host.lanIp,
            tailscaleIp: host.tailscaleIp,
            port: host.port,
            fingerprint: host.fingerprint
        )
        hostNameInput = draft.name
        hostAddress = draft.candidatesCSV ?? ""
        pinnedFingerprint = draft.fingerprint
        p2pEndpointId = ""
        pairingToken = ""
        startSlotConnection(for: draft)
    }

    func loadHostForEditing(_ host: VelaSavedHost) {
        editingHostId = host.id
        hostNameInput = host.name
        hostAddress = host.candidatesCSV ?? ""
        pinnedFingerprint = host.fingerprint
        p2pEndpointId = host.p2pEndpointId
        pairingToken = host.pairingToken
        displayMode = host.displayMode
        customDisplayResolution = host.customDisplayResolution ?? .defaultValue
        preferredRefreshHz = host.preferredRefreshHz
        audioEnabled = host.audioEnabled
        showManualForm = true
    }

    func saveCurrentFormWithoutConnecting() {
        let draft = buildDraftHostFromForm()
        guard draft.candidatesCSV != nil || !draft.p2pEndpointId.isEmpty else {
            statusText = VelaAppL10n.string("viewer.status.enter_address_or_code")
            return
        }
        let saved = hostsStore.upsert(draft)
        editingHostId = nil
        reloadSavedHosts()
        statusText = VelaAppL10n.format("viewer.status.saved_host_format", saved.name)
    }

    func beginRename(_ host: VelaSavedHost) {
        renameTargetHost = host
        renameDraft = host.name
    }

    func commitRename() {
        guard let target = renameTargetHost else { return }
        let trimmed = renameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        if hostsStore.rename(id: target.id, newName: renameDraft) {
            sessionPool.updateSlot(target.id) { slot in
                slot.hostName = trimmed
                slot.savedHost.name = trimmed
            }
            if activeHostId == target.id {
                activeHostName = trimmed
            }
            connectedSlots = sessionPool.orderedSlots
            reloadSavedHosts()
        }
        renameTargetHost = nil
        renameDraft = ""
    }

    func deleteSavedHost(_ host: VelaSavedHost) {
        if sessionPool.slot(for: host.id) != nil {
            disconnectSlot(host.id)
        }
        if hostsStore.delete(id: host.id) {
            if editingHostId == host.id {
                editingHostId = nil
            }
            reloadSavedHosts()
        }
    }

    func pastePairingFromClipboard() {
        guard let raw = NSPasteboard.general.string(forType: .string),
              let info = VelaPairingInfo.parseQRJSON(raw) else {
            statusText = VelaAppL10n.string("viewer.status.invalid_clipboard_json")
            return
        }

        let existing = hostsStore.find(fingerprint: info.fingerprint, p2pEndpointId: info.p2pEndpointId ?? "")
        let displayName = !info.hostName.isEmpty ? info.hostName : (existing?.name ?? info.lanIp)
        let draft = VelaSavedHost(
            id: existing?.id ?? UUID().uuidString,
            name: displayName.isEmpty ? VelaAppL10n.string("common.remote_computer") : displayName,
            hostOs: existing?.hostOs ?? "unknown",
            lanIp: info.lanIp,
            tailscaleIp: info.tailscaleIp,
            globalIpv6s: info.ipv6.map { [$0] } ?? (existing?.globalIpv6s ?? []),
            port: info.port,
            fingerprint: info.fingerprint,
            p2pEndpointId: info.p2pEndpointId ?? "",
            pairingToken: info.pairingToken ?? "",
            displayMode: existing?.displayMode ?? displayMode,
            customDisplayResolution: existing?.customDisplayResolution,
            preferredRefreshHz: existing?.preferredRefreshHz ?? preferredRefreshHz,
            audioEnabled: existing?.audioEnabled ?? audioEnabled,
            preferredDisplayTarget: existing?.preferredDisplayTarget
        )

        hostNameInput = draft.name
        hostAddress = draft.candidatesCSV ?? ""
        pinnedFingerprint = draft.fingerprint
        p2pEndpointId = draft.p2pEndpointId
        pairingToken = draft.pairingToken
        displayMode = draft.displayMode
        customDisplayResolution = draft.customDisplayResolution ?? .defaultValue
        preferredRefreshHz = draft.preferredRefreshHz
        audioEnabled = draft.audioEnabled
        statusText = VelaAppL10n.format("viewer.status.imported_verifying_format", draft.name)
        startSlotConnection(for: draft)
    }

    // MARK: - Connection Lifecycle & Multi-Host Pool

    func connect() {
        let trimmedAddr = hostAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedP2P = p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedAddr.isEmpty || !trimmedP2P.isEmpty else {
            statusText = VelaAppL10n.string("viewer.status.enter_address_or_code")
            return
        }
        let draft = buildDraftHostFromForm()
        editingHostId = nil
        startSlotConnection(for: draft)
    }

    private func startSlotConnection(for host: VelaSavedHost) {
        let dialHost = VelaViewerSessionPool.ephemeralDialHost(
            for: host,
            mergingDiscovered: discoveredHosts
        )
        let candidatesCSV = dialHost.candidatesCSV
        let trimmedP2P = dialHost.p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard candidatesCSV != nil || !trimmedP2P.isEmpty else {
            statusText = VelaAppL10n.string("viewer.status.enter_address_or_code")
            return
        }

        let openRes = inputLifecycleCoordinator.openSlot(for: dialHost) { [weak self] outgoingId, release in
            self?.sendReleasedInput(release, toSlotId: outgoingId)
        }
        if openRes.atCapacity {
            statusText = VelaAppL10n.format("viewer.status.max_hosts_format", VelaViewerSessionPool.maxConcurrentHosts)
            return
        }
        showAddHostSheet = false

        if openRes.didSwitchExisting {
            activateSwitchedSlot(incomingId: openRes.slotId, commands: openRes.commands)
            return
        }

        // Pause outgoing slot cleanly before resetting shared decoder/canvas/audio for incoming slot.
        executeSlotCommands(openRes.commands)
        resetSharedDecoderAndCanvas(removingDisplayedImage: true)

        launchBridgeDial(slotId: openRes.slotId, epoch: openRes.connectionEpoch, host: dialHost)
    }

    /// Immediately cancels an in-flight connecting tab: cancels the underlying bridge, bumps the
    /// session epoch, and restores focus cleanly to the original remaining tab (or Computers Hub).
    func cancelConnectingSlot(_ slotId: String) {
        slotRoutes.removeValue(forKey: slotId)?.invalidate()
        slotScreenLockInfo.removeValue(forKey: slotId)
        slotColorMetadata.removeValue(forKey: slotId)
        slotLastAdvertisedEdr.removeValue(forKey: slotId)
        slotFileTransfers.removeValue(forKey: slotId)
        lastLoggedViewerVideoKeyBySlot.removeValue(forKey: slotId)
        if let bridge = bridges.removeValue(forKey: slotId) {
            bridge.cancel()
        }
        guard let rem = sessionPool.cancelConnectingSlot(slotId) else {
            disconnectSlot(slotId)
            return
        }
        if sessionPool.slotOrder.isEmpty {
            stopSessionSidecars()
            resetSharedDecoderAndCanvas(removingDisplayedImage: true)
            syncPublishedFromPool()
            statusText = VelaAppL10n.string("viewer.status.cancelled")
        } else if rem.wasActive {
            handlePostSlotRemoval(rem, failureBanner: nil)
        } else {
            syncPublishedFromPool()
            restoreCanvasFocusIfNeeded()
        }
    }

    private func cancelAutoReconnect(forSlotId slotId: String) {
        autoReconnectTasksBySlot.removeValue(forKey: slotId)?.cancel()
        autoReconnectAttemptBySlot.removeValue(forKey: slotId)
    }

    private func cancelAllAutoReconnects() {
        for (_, work) in autoReconnectTasksBySlot {
            work.cancel()
        }
        autoReconnectTasksBySlot.removeAll()
        autoReconnectAttemptBySlot.removeAll()
    }

    private func scheduleAutoReconnectAttempt(slotId: String, attempt: Int, firstDelay: TimeInterval? = nil) {
        guard attempt >= 1, attempt <= Self.autoReconnectDelaysSec.count else { return }
        autoReconnectTasksBySlot.removeValue(forKey: slotId)?.cancel()
        autoReconnectAttemptBySlot[slotId] = attempt
        let delay = firstDelay ?? Self.autoReconnectDelaysSec[attempt - 1]
        let total = Self.autoReconnectDelaysSec.count
        let status = attempt == 1
            ? VelaAppL10n.string("viewer.status.switching_session")
            : VelaAppL10n.format("viewer.status.reconnecting_format", attempt, total)
        sessionPool.updateSlot(slotId) { slot in
            if slot.isConnecting && !slot.isConnected {
                slot.statusText = status
                slot.failureMessage = nil
            }
        }
        syncPublishedFromPool()

        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.autoReconnectTasksBySlot.removeValue(forKey: slotId)
            guard self.autoReconnectAttemptBySlot[slotId] == attempt else { return }
            guard let dialRes = self.sessionPool.beginScheduledReconnectDial(slotId, statusMessage: status) else {
                self.autoReconnectAttemptBySlot.removeValue(forKey: slotId)
                return
            }
            VelaDiagnosticLog.log(
                "viewer",
                "Auto-reconnect dial host=\(dialRes.slot.hostName) attempt=\(attempt)/\(total) epoch=\(dialRes.connectionEpoch)"
            )
            let dialHost = VelaViewerSessionPool.ephemeralDialHost(
                for: dialRes.slot.savedHost,
                mergingDiscovered: self.discoveredHosts
            )
            self.launchBridgeDial(slotId: dialRes.slotId, epoch: dialRes.connectionEpoch, host: dialHost)
        }
        autoReconnectTasksBySlot[slotId] = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    /// Retries a failed connection tab in place at its original tab index with a freshly bumped epoch
    /// and restores window/keyboard focus back to that tab.
    func retrySlot(_ slotId: String) {
        cancelAutoReconnect(forSlotId: slotId)
        slotRoutes.removeValue(forKey: slotId)?.invalidate()
        bridges.removeValue(forKey: slotId)?.cancel()
        guard let retryRes = sessionPool.retrySlot(slotId) else { return }
        executeSlotCommands(retryRes.commands)
        resetSharedDecoderAndCanvas(removingDisplayedImage: true)
        let dialHost = VelaViewerSessionPool.ephemeralDialHost(
            for: retryRes.slot.savedHost,
            mergingDiscovered: discoveredHosts
        )
        launchBridgeDial(slotId: retryRes.slotId, epoch: retryRes.connectionEpoch, host: dialHost)
        restoreCanvasFocusIfNeeded()
    }

    private func launchBridgeDial(slotId: String, epoch: UInt64, host: VelaSavedHost) {
        let route = SlotRouteHandle(slotId: slotId)
        let bridgeBox = WeakBridgeBox()
        let candidatesCSV = host.candidatesCSV
        let trimmedP2P = host.p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        let token = host.pairingToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let fp = host.fingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        let initialTarget = plannedDisplayTarget(for: host)
        let targetHz = effectiveTargetRefreshHz(for: host)

        sessionPool.updateSlot(slotId) { slot in
            slot.lastRequestedTarget = initialTarget
            slot.lastAppliedRefreshHz = targetHz
            slot.didAutoCorrectDpiForSession = false
            slot.remoteSuggestedUsername = ""
        }

        // Route hot-path media frames strictly through both connection epoch and mutable `SlotRouteHandle`
        // so rekeyed slots keep receiving frames while stale / cancelled / standby / unauthenticated
        // connections stay completely isolated.
        let bridge = VelaClientBridge(
            onEvent: { [weak self] event in
                guard let self, route.isValid else { return }
                switch event {
                case let .videoFrame(frame):
                    guard self.sessionPool.isEpochActive(epoch) else { return }
                    self.videoPipeline.enqueueVideoFrame(frame)
                case let .disposableFramesSkipped(skipped):
                    guard self.sessionPool.isEpochActive(epoch) else { return }
                    self.videoPipeline.recordSkippedDisposableFrames(skipped)
                case let .stillFrame(still):
                    guard self.sessionPool.isEpochActive(epoch) else { return }
                    self.videoPipeline.enqueueStillFrame(still)
                case let .audioFrame(audio):
                    guard self.sessionPool.isEpochActiveAndConnected(epoch) else { return }
                    self.audioPlayer.enqueue(audio)
                case let .cursorUpdate(data):
                    guard self.sessionPool.isEpochActiveAndConnected(epoch) else { return }
                    self.handleCursorUpdateBackground(data, route: route, epoch: epoch)
                case .connected, .disconnected, .controlJSON, .binaryAsset, .fileReceived:
                    let senderBridge = bridgeBox.bridge
                    DispatchQueue.main.async { [weak self] in
                        guard let self, let senderBridge else { return }
                        self.handleMainActorClientEvent(event, route: route, epoch: epoch, from: senderBridge)
                    }
                }
            },
            onBorrowedVideoFrame: { [weak self] header, annexB in
                guard let self, route.isValid, self.sessionPool.isEpochActive(epoch) else { return }
                self.videoPipeline.enqueueBorrowedVideoFrame(header: header, annexB: annexB)
            }
        )
        bridgeBox.bridge = bridge
        slotRoutes[slotId]?.invalidate()
        slotRoutes[slotId] = route
        bridges[slotId]?.cancel()
        bridges[slotId] = bridge
        syncPublishedFromPool()
        applyLocalAudioPlayerState()

        let localHostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        let clientId = "macos-\(localHostName)"
        let maxEdr = activeScreen()?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1.0
        _ = edrState.updateScreenEdr(maxPotentialEdrComponentValue: maxEdr)
        screenSupportsEdr = edrState.screenSupportsEdr
        canvasView.setExtendedDynamicRangeEnabled(edrState.shouldEnableLayerEdr)
        let advertisedColorPrimaries = edrState.advertisedColorPrimaries
        let advertisedColorTransfer = edrState.advertisedColorTransfer
        slotLastAdvertisedEdr[slotId] = edrState.screenSupportsEdr
        lastLoggedViewerVideoKeyBySlot.removeValue(forKey: slotId)
        lastLoggedViewerStatsAtBySlot.removeValue(forKey: slotId)
        VelaDiagnosticLog.log(
            "viewer",
            "Dial start host=\(host.name) epoch=\(epoch) target=\(initialTarget.width)x\(initialTarget.height)@\(targetHz)Hz hasDirect=\(candidatesCSV != nil) hasP2P=\(!trimmedP2P.isEmpty)"
        )

        let downloadDirPath = downloadsDirectoryURL.path
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else { return }
            guard route.isValid, !bridge.isCancelled, self.sessionPool.slotId(forEpoch: epoch) != nil else {
                bridge.cancel()
                return
            }
            let ok = bridge.connect(
                candidatesCSV: candidatesCSV,
                pinnedFingerprintHex: fp.isEmpty ? nil : fp,
                p2pEndpointId: trimmedP2P.isEmpty ? nil : trimmedP2P
            )
            if ok {
                guard route.isValid, !bridge.isCancelled, bridge.isConnected, self.sessionPool.slotId(forEpoch: epoch) != nil else {
                    bridge.cancel()
                    return
                }
                _ = bridge.setFileDownloadDir(downloadDirPath)
                if let hello = ProtocolCodec.hello(
                    clientName: localHostName,
                    width: initialTarget.width,
                    height: initialTarget.height,
                    scale: initialTarget.scale,
                    orientation: initialTarget.orientation,
                    preferCodec: .hevc,
                    pairingToken: token.isEmpty ? nil : token,
                    clientId: clientId
                ) {
                    _ = bridge.sendControlJSON(hello)
                }
                if let caps = ProtocolCodec.clientCapabilities(
                    maxRefreshHz: targetHz,
                    formFactor: "desktop",
                    displayPlacement: "right",
                    supportsHevc10Bit: true,
                    supportsHevc444: false,
                    supportsClientCursor: true,
                    supportsStylus: false,
                    supportsClientMic: false,
                    colorPrimaries: advertisedColorPrimaries,
                    colorTransfer: advertisedColorTransfer
                ) {
                    _ = bridge.sendControlJSON(caps)
                }
            }
        }
    }

    func toggleRawMouseMode() {
        let next = !isRawMouseModeEnabled
        isRawMouseModeEnabled = next
        canvasView.isRawMouseModeEnabled = next
        if next {
            canvasView.window?.makeFirstResponder(canvasView)
            canvasView.setWindowKeyState(canvasView.window?.isKeyWindow ?? false)
        }
    }

    func flushHeldInputsForFocusLoss() {
        canvasView.setWindowKeyState(false)
        canvasView.releaseRawMouseModeIfActive()
        canvasView.flushSyntheticScrollGestureIfActive()
        inputLifecycleCoordinator.flushActiveSlotForFocusLoss { [weak self] slotId, release in
            self?.sendReleasedInput(release, toSlotId: slotId)
        }
        gamepadBridge?.setInputPaused(true)
    }

    func handleViewerFocusRegained() {
        canvasView.setWindowKeyState(true)
        gamepadBridge?.setInputPaused(false)
    }

    private func cancelGamepadDriverRetry(forSlotId slotId: String) {
        gamepadRetryTasksBySlot.removeValue(forKey: slotId)?.cancel()
        gamepadRetryAttemptBySlot.removeValue(forKey: slotId)
    }

    private func cancelAllGamepadDriverRetries() {
        for (_, work) in gamepadRetryTasksBySlot {
            work.cancel()
        }
        gamepadRetryTasksBySlot.removeAll()
        gamepadRetryAttemptBySlot.removeAll()
    }

    private func scheduleGamepadDriverRetryIfNeeded(forSlotId slotId: String) {
        guard gamepadRetryTasksBySlot[slotId] == nil else { return }
        let currentAttempt = gamepadRetryAttemptBySlot[slotId] ?? 0
        let hasLocalGamepads = !(gamepadBridge?.connectedSlotsSnapshot().isEmpty ?? true)
        guard VelaViewerSessionPool.shouldScheduleGamepadDriverRetry(
            driverReady: false,
            hasLocalGamepads: hasLocalGamepads,
            currentAttempt: currentAttempt
        ) else {
            return
        }
        let nextAttempt = currentAttempt + 1
        let delay = VelaViewerSessionPool.gamepadDriverRetryDelaysSec[currentAttempt]
        gamepadRetryAttemptBySlot[slotId] = nextAttempt
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.gamepadRetryTasksBySlot.removeValue(forKey: slotId)
            guard self.gamepadRetryAttemptBySlot[slotId] == nextAttempt else { return }
            self.reannounceConnectedGamepads(toSlotId: slotId)
        }
        gamepadRetryTasksBySlot[slotId] = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    func retryConflictedGamepads() {
        gamepadBridge?.retryConflictedUsbDevices()
    }

    /// Manually retries both local USB exclusive-access conflicts and remote ViGEmBus attachment
    /// (re-sending `GamepadConnect` to the active Windows host without requiring a full reconnect).
    func retryRemoteGamepadAttach() {
        gamepadBridge?.retryConflictedUsbDevices()
        guard let slotId = activeHostId else { return }
        cancelGamepadDriverRetry(forSlotId: slotId)
        reannounceConnectedGamepads(toSlotId: slotId)
    }

    func dismissGamepadWarning() {
        if let slotId = activeHostId {
            let ready = slotGamepadStatus[slotId]?.driverReady ?? true
            slotGamepadStatus[slotId] = (driverReady: ready, warningMessage: nil)
        }
        activeGamepadWarningMessage = nil
    }

    /// Submits `UnlockSessionRequest (64)` over mTLS 1.3 QUIC Stream 0 for both Windows and macOS hosts.
    /// Never logs the form password.
    func submitRemoteUnlock() {
        guard let slot = sessionPool.activeSlot, unlockForm.canSubmit(to: slot),
              let bridge = bridges[slot.id] else { return }
        let password = unlockForm.password
        guard !password.isEmpty else {
            unlockForm.setStatus(VelaAppL10n.string("viewer.unlock.enter_password"), isError: true)
            return
        }
        let username = unlockForm.username.trimmingCharacters(in: .whitespacesAndNewlines)
        let reqId = nextUnlockRequestId
        nextUnlockRequestId &+= 1
        guard let payload = ProtocolCodec.unlockSessionRequestJSON(
            requestId: reqId,
            username: username.isEmpty ? remoteLockSuggestedUsername : username,
            secret: password,
            autoSubmit: true
        ) else { return }
        guard bridge.sendControlJSON(payload) else {
            unlockForm.setStatus(VelaAppL10n.string("viewer.unlock.disconnected_not_sent"), isError: true)
            return
        }
        sessionPool.updateSlot(slot.id) { $0.recordUnlockSubmission(requestId: reqId) }
        unlockForm.recordQueuedSubmission(reqId)
    }

    /// Sends Windows Secure Attention Sequence (`Ctrl + Alt + ForwardDelete (117)`) to trigger `SendSAS`.
    func sendRemoteCtrlAltDel() {
        guard let bridge = activeBridge else { return }
        let mods: UInt32 = 0x02 | 0x04 // CONTROL | OPTION
        if let down = ProtocolCodec.keyInput(macKeycode: 117, modifiers: mods, down: true) {
            _ = bridge.sendControlJSON(down)
        }
        if let up = ProtocolCodec.keyInput(macKeycode: 117, modifiers: mods, down: false) {
            _ = bridge.sendControlJSON(up)
        }
        unlockForm.setStatus(VelaAppL10n.string("viewer.unlock.sent_cad"))
    }

    /// Synthesizes a key-down + key-up chord directly to the active remote computer for shortcuts
    /// locally intercepted by the macOS Viewer (`⌘1..4`, `⌃Tab`, `⌃⌘F`) while preserving bare `Esc` passthrough.
    func sendRemoteShortcut(_ preset: VelaRemoteShortcutPreset) {
        guard let bridge = activeBridge, isConnected else { return }
        videoPipeline.recordUserInput()
        if let down = ProtocolCodec.keyInput(macKeycode: preset.keyCode, modifiers: preset.modifiers, down: true) {
            _ = bridge.sendControlJSON(down)
        }
        if let up = ProtocolCodec.keyInput(macKeycode: preset.keyCode, modifiers: preset.modifiers, down: false) {
            _ = bridge.sendControlJSON(up)
        }
        restoreCanvasFocusIfNeeded()
    }

    private func sendReleasedInput(_ release: VelaViewerReleasedInput, toSlotId slotId: String) {
        guard let bridge = bridges[slotId] else { return }
        switch release.kind {
        case let .mouseUp(xNorm, yNorm, button):
            if let data = ProtocolCodec.pointerButton(xNorm: xNorm, yNorm: yNorm, button: button, down: false) {
                _ = bridge.sendControlJSON(data)
            }
        case let .keyUp(keycode, modifiers):
            if let data = ProtocolCodec.keyInput(macKeycode: keycode, modifiers: modifiers, down: false) {
                _ = bridge.sendControlJSON(data)
            }
        }
    }

    func switchToSlot(_ targetSlotId: String) {
        let outcome = inputLifecycleCoordinator.switchToSlot(targetSlotId) { [weak self] outgoingId, release in
            self?.sendReleasedInput(release, toSlotId: outgoingId)
        }
        guard outcome.result.switched else { return }
        activateSwitchedSlot(incomingId: targetSlotId, commands: outcome.result.commands)
    }

    @discardableResult
    func switchToShortcutTab(_ number: Int) -> Bool {
        guard connectedSlots.count > 1, let targetId = sessionPool.slotId(atShortcutNumber: number) else {
            return false
        }
        switchToSlot(targetId)
        return true
    }

    @discardableResult
    func cycleSlot(forward: Bool) -> Bool {
        guard connectedSlots.count > 1 else { return false }
        let outcome = inputLifecycleCoordinator.cycleSlot(forward: forward) { [weak self] outgoingId, release in
            self?.sendReleasedInput(release, toSlotId: outgoingId)
        }
        guard outcome.result.switched, let nextId = outcome.incomingSlotId else { return false }
        activateSwitchedSlot(incomingId: nextId, commands: outcome.result.commands)
        return true
    }

    func disconnectSlot(_ slotId: String) {
        cancelAutoReconnect(forSlotId: slotId)
        cancelGamepadDriverRetry(forSlotId: slotId)
        inputLifecycleCoordinator.prepareDisconnectSlot(slotId) { [weak self] outgoingId, release in
            self?.sendReleasedInput(release, toSlotId: outgoingId)
        }
        slotRoutes.removeValue(forKey: slotId)?.invalidate()
        slotScreenLockInfo.removeValue(forKey: slotId)
        slotColorMetadata.removeValue(forKey: slotId)
        slotLastAdvertisedEdr.removeValue(forKey: slotId)
        slotFileTransfers.removeValue(forKey: slotId)
        lastLoggedViewerVideoKeyBySlot.removeValue(forKey: slotId)
        slotGamepadStatus.removeValue(forKey: slotId)
        if let bridge = bridges.removeValue(forKey: slotId) {
            detachAnnouncedGamepads(fromSlotId: slotId, using: bridge)
            if let bye = ProtocolCodec.disconnectJSON() {
                _ = bridge.sendControlJSON(bye)
            }
            bridge.cancel()
        } else {
            announcedGamepadSlotsByHost.removeValue(forKey: slotId)
        }
        let rem = sessionPool.removeSlot(slotId)
        if !sessionPool.hasAnyConnectedSlot {
            stopSessionSidecars()
        }
        if sessionPool.slotOrder.isEmpty {
            resetSharedDecoderAndCanvas(removingDisplayedImage: true)
            syncPublishedFromPool()
            statusText = VelaAppL10n.string("viewer.status.disconnected")
        } else if rem.wasActive {
            handlePostSlotRemoval(rem, failureBanner: nil)
        } else {
            syncPublishedFromPool()
            restoreCanvasFocusIfNeeded()
        }
    }

    func disconnect() {
        cancelAllAutoReconnects()
        cancelAllGamepadDriverRetries()
        inputLifecycleCoordinator.prepareDisconnectAll { [weak self] outgoingId, release in
            self?.sendReleasedInput(release, toSlotId: outgoingId)
        }
        stopSessionSidecars()
        for (_, route) in slotRoutes {
            route.invalidate()
        }
        slotRoutes.removeAll()
        slotScreenLockInfo.removeAll()
        slotColorMetadata.removeAll()
        slotLastAdvertisedEdr.removeAll()
        slotGamepadStatus.removeAll()
        slotFileTransfers.removeAll()
        isDragHoveringFiles = false
        lastLoggedViewerVideoKeyBySlot.removeAll()
        let allIds = sessionPool.clearAll()
        for id in allIds {
            if let bridge = bridges.removeValue(forKey: id) {
                detachAnnouncedGamepads(fromSlotId: id, using: bridge)
                if let bye = ProtocolCodec.disconnectJSON() {
                    _ = bridge.sendControlJSON(bye)
                }
                bridge.cancel()
            }
        }
        announcedGamepadSlotsByHost.removeAll()
        for (_, bridge) in bridges {
            bridge.cancel()
        }
        bridges.removeAll()
        resetSharedDecoderAndCanvas(removingDisplayedImage: true)
        syncPublishedFromPool()
        statusText = VelaAppL10n.string("viewer.status.onboarding")
    }

    func restoreCanvasFocusIfNeeded() {
        guard hasAnyOpenSlot, !showAddHostSheet, renameTargetHost == nil else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.hasAnyOpenSlot, !self.showAddHostSheet, self.renameTargetHost == nil else { return }
            guard let win = self.canvasView.window else { return }
            win.makeKeyAndOrderFront(nil)
            win.makeFirstResponder(self.canvasView)
        }
    }

    private func activateSwitchedSlot(incomingId: String, commands: [VelaViewerSlotCommand]) {
        resetSharedDecoderAndCanvas(removingDisplayedImage: true)
        let incoming = sessionPool.slot(for: incomingId)
        canvasView.remoteVideoSize = incoming?.remoteVideoSize ?? .zero
        canvasView.isRemoteConnected = incoming?.isConnected ?? false
        executeSlotCommands(commands)
        syncPublishedFromPool()
        applyDisplayColorMetadata(
            primaries: slotColorMetadata[incomingId]?.primaries,
            transfer: slotColorMetadata[incomingId]?.transfer
        )
        reconcileActiveSlotScreenEdrIfNeeded()
        applyLocalAudioPlayerState()
        syncGamepadsToActiveHost()
        if sessionPool.shouldApplyAdaptiveResize(for: incomingId) {
            applyCurrentDisplayTargetToRemote(force: false)
        }
        restoreCanvasFocusIfNeeded()
    }

    private func handlePostSlotRemoval(_ rem: VelaViewerRemoveSlotResult, failureBanner: String?) {
        resetSharedDecoderAndCanvas(removingDisplayedImage: true)
        if let nextId = rem.nextActiveSlotId {
            let incoming = sessionPool.slot(for: nextId)
            canvasView.remoteVideoSize = incoming?.remoteVideoSize ?? .zero
            canvasView.isRemoteConnected = incoming?.isConnected ?? false
        }
        executeSlotCommands(rem.commands)
        syncPublishedFromPool()
        if let nextId = rem.nextActiveSlotId {
            applyDisplayColorMetadata(
                primaries: slotColorMetadata[nextId]?.primaries,
                transfer: slotColorMetadata[nextId]?.transfer
            )
            reconcileActiveSlotScreenEdrIfNeeded()
        } else {
            applyDisplayColorMetadata(primaries: nil, transfer: nil)
        }
        applyLocalAudioPlayerState()
        syncGamepadsToActiveHost()
        if let nextId = rem.nextActiveSlotId, sessionPool.shouldApplyAdaptiveResize(for: nextId) {
            applyCurrentDisplayTargetToRemote(force: false)
        }
        if let failureBanner {
            statusText = failureBanner
        }
        restoreCanvasFocusIfNeeded()
    }

    private func resetSharedDecoderAndCanvas(removingDisplayedImage: Bool) {
        videoPipeline.reset(removingDisplayedImage: removingDisplayedImage)
        audioPlayer.resetStream()
        cursorCache.reset()
        lastCursorShapeLock.withLock { $0 = (0, true) }
        canvasView.isRemoteConnected = false
        if removingDisplayedImage {
            canvasView.remoteVideoSize = .zero
            canvasView.setStillOverlayImage(nil)
        }
    }

    private func executeSlotCommands(_ commands: [VelaViewerSlotCommand]) {
        for cmd in commands {
            guard let bridge = bridges[cmd.slotId] else { continue }
            switch cmd.kind {
            case let .videoStreamPaused(paused):
                if let msg = ProtocolCodec.videoStreamControlJSON(paused: paused) {
                    _ = bridge.sendControlJSON(msg)
                }
            case let .audioEnabled(enabled):
                if let msg = ProtocolCodec.audioControl(enabled: enabled) {
                    _ = bridge.sendControlJSON(msg)
                }
            case .requestKeyframe:
                if let msg = ProtocolCodec.requestKeyframeJSON() {
                    _ = bridge.sendControlJSON(msg)
                }
            case let .displayTarget(target):
                if let msg = ProtocolCodec.displayTargetControlJSON(target: target) {
                    _ = bridge.sendControlJSON(msg)
                }
            }
        }
    }

    private func applyDisplayColorMetadata(primaries: String?, transfer: String?) {
        // Keep `canvasView.setHdrMode(...)` strictly owned by `videoPipeline.onHdrModeChanged`
        // (decoded 10-bit vs 8-bit pixel format) so `DisplayChanged(display_p3, srgb)` during a
        // 10-bit wide-gamut stream or slot switch never hides `hdrDisplayLayer` and black-screens.
        activeColorPrimaries = primaries
        activeColorTransfer = transfer
        videoPipeline.updateColorMetadata(primaries: primaries, transfer: transfer)
        edrState.updateColorMetadata(primaries: primaries, transfer: transfer)
        let nextHdrPq = edrState.isHdrPqActive
        if isHdrPqActive != nextHdrPq {
            isHdrPqActive = nextHdrPq
        }
        canvasView.setExtendedDynamicRangeEnabled(edrState.shouldEnableLayerEdr)
    }

    /// Re-evaluates the current `NSScreen`'s Apple EDR capability (`maximumPotentialExtendedDynamicRangeColorComponentValue > 1.0`)
    /// when the viewer window is dragged between an EDR MacBook Pro display and an SDR external monitor
    /// (or when Reference Mode / display parameters change), updating `hdrDisplayLayer` EDR mode and
    /// re-advertising `ClientCapabilities` + `VideoQualityControl` to the active connected host cleanly.
    func handleWindowScreenDidChange() {
        let maxEdr = activeScreen()?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1.0
        let decision = edrState.updateScreenEdr(maxPotentialEdrComponentValue: maxEdr)
        if screenSupportsEdr != edrState.screenSupportsEdr {
            screenSupportsEdr = edrState.screenSupportsEdr
        }
        if isHdrPqActive != edrState.isHdrPqActive {
            isHdrPqActive = edrState.isHdrPqActive
        }
        canvasView.setExtendedDynamicRangeEnabled(decision.shouldEnableLayerEdr)
        if decision.shouldReadvertiseCapabilities {
            sendUpdatedScreenEdrCapabilitiesToActiveSlot(
                colorPrimaries: decision.advertisedColorPrimaries,
                colorTransfer: decision.advertisedColorTransfer,
                recommendedColorMode: decision.recommendedVideoQualityColorMode
            )
        } else {
            reconcileActiveSlotScreenEdrIfNeeded()
        }
    }

    private func reconcileActiveSlotScreenEdrIfNeeded() {
        guard let slotId = activeHostId,
              isConnected,
              let lastAdvertised = slotLastAdvertisedEdr[slotId],
              lastAdvertised != edrState.screenSupportsEdr else {
            return
        }
        let colorMode = edrState.screenSupportsEdr ? "auto" : "8bit_420"
        sendUpdatedScreenEdrCapabilitiesToActiveSlot(
            colorPrimaries: edrState.advertisedColorPrimaries,
            colorTransfer: edrState.advertisedColorTransfer,
            recommendedColorMode: colorMode
        )
    }

    private func sendUpdatedScreenEdrCapabilitiesToActiveSlot(
        colorPrimaries: String,
        colorTransfer: String,
        recommendedColorMode: String?
    ) {
        guard let slotId = activeHostId,
              isConnected,
              let bridge = bridges[slotId],
              bridge.isConnected else {
            return
        }
        let targetHz = effectiveTargetRefreshHz()
        if let caps = ProtocolCodec.clientCapabilities(
            maxRefreshHz: targetHz,
            formFactor: "desktop",
            displayPlacement: "right",
            supportsHevc10Bit: true,
            supportsHevc444: false,
            supportsClientCursor: true,
            supportsStylus: false,
            supportsClientMic: false,
            colorPrimaries: colorPrimaries,
            colorTransfer: colorTransfer
        ) {
            _ = bridge.sendControlJSON(caps)
        }
        if let colorMode = recommendedColorMode,
           let qualityMsg = ProtocolCodec.videoQualityControl(colorMode: colorMode) {
            _ = bridge.sendControlJSON(qualityMsg)
        }
        slotLastAdvertisedEdr[slotId] = edrState.screenSupportsEdr
        let hostName = sessionPool.slot(for: slotId)?.hostName ?? slotId
        VelaDiagnosticLog.log(
            "viewer",
            "Screen EDR updated host=\(hostName) supportsEdr=\(edrState.screenSupportsEdr) primaries=\(colorPrimaries) transfer=\(colorTransfer) colorMode=\(recommendedColorMode ?? "unchanged")"
        )
    }

    private func syncPublishedFromPool() {
        connectedSlots = sessionPool.orderedSlots
        if let active = sessionPool.activeSlot {
            activeHostId = active.id
            activeHostName = active.hostName
            activeHostOs = active.hostOs
            isConnecting = active.isConnecting
            isConnected = active.isConnected
            activeFailureMessage = active.failureMessage
            statusText = active.statusText
            displayMode = active.displayMode
            customDisplayResolution = active.savedHost.customDisplayResolution ?? .defaultValue
            preferredRefreshHz = active.preferredRefreshHz
            audioEnabled = active.audioEnabled
            hostAudioSupported = active.hostAudioSupported
            remoteResolutionText = active.remoteResolutionText
            liveFps = active.liveFps
            liveRttMs = active.liveRttMs
            remoteBitrateKbps = active.remoteBitrateKbps
            focusNoticeText = active.focusNoticeText
            remoteScreenLocked = active.remoteScreenLocked
            remoteDesktopState = active.remoteDesktopState
            remoteCanCaptureSecureDesktop = active.remoteCanCaptureSecureDesktop
            remoteCanSendSas = active.remoteCanSendSas
            remoteDesktopName = active.remoteDesktopName
            let lockInfo = slotScreenLockInfo[active.id]
            remoteScreenSharingAvailable = lockInfo?.screenSharingAvailable ?? active.remoteCanCaptureSecureDesktop
            let connectionHint = lockInfo?.suggestedUsername ?? ""
            let lastSuggestedUser = active.remoteSuggestedUsername.isEmpty ? connectionHint : active.remoteSuggestedUsername
            let suggestedUser = active.isConnected ? lastSuggestedUser : ""
            remoteLockSuggestedUsername = suggestedUser
            var scopedForm = unlockForm
            scopedForm.synchronize(activeSlot: active, suggestedUsername: suggestedUser)
            if scopedForm != unlockForm { unlockForm = scopedForm }
            let colorInfo = slotColorMetadata[active.id]
            activeColorPrimaries = colorInfo?.primaries
            activeColorTransfer = colorInfo?.transfer
            edrState.updateConnection(isConnected: active.isConnected)
            edrState.updateColorMetadata(primaries: colorInfo?.primaries, transfer: colorInfo?.transfer)
            if isHdrPqActive != edrState.isHdrPqActive {
                isHdrPqActive = edrState.isHdrPqActive
            }
            canvasView.setExtendedDynamicRangeEnabled(edrState.shouldEnableLayerEdr)
            activeHostDisplays = active.displays
            activeDisplayTargetId = active.activeDisplayId
            activeHostVirtualSupported = active.virtualSupported
            activeSlotSupportsDisplayTarget = active.supportsDisplayTargetAndPause
            let gpStatus = slotGamepadStatus[active.id]
            activeGamepadDriverReady = gpStatus?.driverReady ?? true
            activeGamepadWarningMessage = gpStatus?.warningMessage
            let fileState = slotFileTransfers[active.id]
            pendingIncomingFileOffer = fileState?.pendingIncoming.first
            activeFileTransfer = fileState?.activeTransfer
            fileTransferBanner = fileState?.banner
            if !active.isConnected {
                isDragHoveringFiles = false
            }
        } else {
            activeHostId = nil
            activeHostName = ""
            activeHostOs = "unknown"
            isConnecting = false
            isConnected = false
            activeFailureMessage = nil
            remoteResolutionText = ""
            liveFps = 0
            liveRttMs = nil
            remoteBitrateKbps = 0
            focusNoticeText = nil
            remoteScreenLocked = false
            remoteScreenSharingAvailable = false
            remoteLockSuggestedUsername = ""
            remoteDesktopState = .interactive
            remoteCanCaptureSecureDesktop = false
            remoteCanSendSas = false
            remoteDesktopName = ""
            unlockForm = VelaViewerUnlockFormState()
            activeColorPrimaries = nil
            activeColorTransfer = nil
            edrState.updateConnection(isConnected: false)
            edrState.updateColorMetadata(primaries: nil, transfer: nil)
            if isHdrPqActive {
                isHdrPqActive = false
            }
            canvasView.setExtendedDynamicRangeEnabled(edrState.shouldEnableLayerEdr)
            activeHostDisplays = []
            activeDisplayTargetId = "primary"
            activeHostVirtualSupported = false
            activeSlotSupportsDisplayTarget = false
            activeGamepadDriverReady = true
            activeGamepadWarningMessage = nil
            pendingIncomingFileOffer = nil
            activeFileTransfer = nil
            fileTransferBanner = nil
            isDragHoveringFiles = false
        }
        syncActiveGamepadBridgeTarget()
        syncDisplaySleepAssertion()
    }

    // MARK: - Live Controls (Display Target, Display Mode, Refresh Rate, Audio, Clipboard, Focus Borrow)

    func selectDisplayTarget(_ targetId: String) {
        guard let slotId = activeHostId, let bridge = bridges[slotId] else { return }
        if let msg = ProtocolCodec.displayTargetControlJSON(target: targetId) {
            _ = bridge.sendControlJSON(msg)
        }
        sessionPool.updateSlot(slotId) { slot in
            slot.activeDisplayId = targetId
            slot.savedHost.preferredDisplayTarget = targetId
            slot.didApplyInitialDisplayTarget = true
        }
        _ = hostsStore.updatePreferences(id: slotId, preferredDisplayTarget: targetId)
        reloadSavedHosts()
        syncPublishedFromPool()
    }

    func setDisplayMode(_ mode: VelaViewerDisplayMode) {
        displayMode = mode
        if let id = activeHostId {
            sessionPool.updateSlot(id) { slot in
                slot.displayMode = mode
                slot.savedHost.displayMode = mode
                slot.didAutoCorrectDpiForSession = false
            }
            _ = hostsStore.updatePreferences(id: id, displayMode: mode)
            reloadSavedHosts()
        }
        applyCurrentDisplayTargetToRemote(force: true)
    }

    func presentCustomResolutionEditor() {
        let current = customDisplayResolution.normalized()
        customWidthDraft = "\(current.width)"
        customHeightDraft = "\(current.height)"
        customScaleDraft = current.scale
        customResolutionError = nil
        showCustomResolutionSheet = true
    }

    func applyCustomResolutionDraft() {
        let trimmedW = customWidthDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedH = customHeightDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsedW = Int(trimmedW),
              let parsedH = Int(trimmedH),
              parsedW >= Int(VelaViewerDisplayPlanner.minWidth),
              parsedW <= Int(VelaViewerDisplayPlanner.maxWidth),
              parsedH >= Int(VelaViewerDisplayPlanner.minHeight),
              parsedH <= Int(VelaViewerDisplayPlanner.maxHeight) else {
            customResolutionError = VelaAppL10n.format(
                "viewer.display.custom_resolution_error_format",
                Int(VelaViewerDisplayPlanner.minWidth),
                Int(VelaViewerDisplayPlanner.maxWidth),
                Int(VelaViewerDisplayPlanner.minHeight),
                Int(VelaViewerDisplayPlanner.maxHeight)
            )
            return
        }
        customResolutionError = nil
        let resolved = VelaCustomDisplayResolution(
            width: UInt16(parsedW),
            height: UInt16(parsedH),
            scale: customScaleDraft
        ).normalized()
        setCustomDisplayResolution(resolved)
        showCustomResolutionSheet = false
    }

    func setCustomDisplayResolution(_ resolution: VelaCustomDisplayResolution) {
        let normalized = resolution.normalized()
        customDisplayResolution = normalized
        displayMode = .custom
        if let id = activeHostId {
            sessionPool.updateSlot(id) { slot in
                slot.displayMode = .custom
                slot.savedHost.displayMode = .custom
                slot.savedHost.customDisplayResolution = normalized
                slot.didAutoCorrectDpiForSession = false
            }
            _ = hostsStore.updatePreferences(
                id: id,
                displayMode: .custom,
                customDisplayResolution: normalized
            )
            reloadSavedHosts()
        }
        applyCurrentDisplayTargetToRemote(force: true)
    }

    func setPreferredRefreshHz(_ hz: UInt16) {
        preferredRefreshHz = hz
        if let id = activeHostId {
            sessionPool.updateSlot(id) { slot in
                slot.preferredRefreshHz = hz
                slot.savedHost.preferredRefreshHz = hz
            }
            _ = hostsStore.updatePreferences(id: id, preferredRefreshHz: hz)
            reloadSavedHosts()
        }
        guard isConnected, let id = activeHostId, let slot = sessionPool.slot(for: id) else { return }
        let targetHz = effectiveTargetRefreshHz(for: slot.savedHost, rttMs: slot.liveRttMs, isWan: slot.isLikelyWanRoute)
        sessionPool.updateSlot(id) { $0.lastAppliedRefreshHz = targetHz }
        if let msg = ProtocolCodec.refreshRateControl(targetHz: targetHz) {
            _ = bridges[id]?.sendControlJSON(msg)
        }
    }

    func toggleAudio() {
        audioEnabled.toggle()
        if let id = activeHostId {
            sessionPool.updateSlot(id) { slot in
                slot.audioEnabled = audioEnabled
                slot.savedHost.audioEnabled = audioEnabled
            }
            _ = hostsStore.updatePreferences(id: id, audioEnabled: audioEnabled)
            reloadSavedHosts()
        }
        applyAudioStateToActiveSlot()
    }

    func toggleClipboardSync() {
        clipboardSyncEnabled.toggle()
        clipboardSync?.isEnabled = clipboardSyncEnabled
    }

    func confirmFocusBorrow() {
        guard let id = activeHostId, let slot = sessionPool.slot(for: id) else { return }
        let pt = slot.pendingFocusNoticePoint
        if let msg = ProtocolCodec.confirmFocusBorrow(xNorm: pt.xNorm, yNorm: pt.yNorm, button: .left) {
            _ = bridges[id]?.sendControlJSON(msg)
        }
        sessionPool.updateSlot(id) { $0.focusNoticeText = nil }
        focusNoticeText = nil
        focusNoticeWorkItem?.cancel()
    }

    func requestAdaptiveResizeDebounced() {
        guard isConnected, displayMode.adaptsToWindowResize else { return }
        if activeSlotSupportsDisplayTarget && activeDisplayTargetId != "virtual" {
            return
        }
        resizeDebounceWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            self?.applyCurrentDisplayTargetToRemote(force: false)
        }
        resizeDebounceWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: item)
    }

    func applyCurrentDisplayTargetToRemote(force: Bool) {
        guard isConnected, let id = activeHostId, let slot = sessionPool.slot(for: id), let bridge = bridges[id] else { return }
        if slot.supportsDisplayTargetAndPause && slot.activeDisplayId != "virtual" {
            return
        }
        let target = plannedDisplayTarget(for: slot.savedHost, modeOverride: slot.displayMode, hostOsOverride: slot.hostOs)
        if !force, let last = slot.lastRequestedTarget, last == target {
            return
        }
        sessionPool.updateSlot(id) { s in
            s.lastRequestedTarget = target
            s.didAutoCorrectDpiForSession = false
        }
        if let msg = ProtocolCodec.setOrientation(
            orientation: target.orientation,
            width: target.width,
            height: target.height,
            scale: target.scale
        ) {
            _ = bridge.sendControlJSON(msg)
        }
    }

    private func applyHudTransition(_ transition: VelaFullScreenHudStateMachine.Transition) {
        if showFullScreenHud != transition.isHudVisible {
            let anim = transition.isHudVisible ? VelaTheme.springSnappy : VelaTheme.springSmooth
            withAnimation(anim) {
                showFullScreenHud = transition.isHudVisible
            }
        }
        switch transition.timerAction {
        case .none:
            break
        case .cancel:
            hudHideWorkItem?.cancel()
            hudHideWorkItem = nil
        case let .schedule(delay):
            scheduleFullScreenHudAutoHide(delay: delay)
        }
    }

    func updateFullScreenState(_ fullScreen: Bool) {
        isFullScreen = fullScreen
        canvasView.isFullScreenMode = fullScreen
        if !fullScreen {
            canvasView.releaseRawMouseModeIfActive()
        }
        applyHudTransition(hudStateMachine.setFullScreen(fullScreen))
        requestAdaptiveResizeDebounced()
    }

    func handleFullScreenEdgeHover(_ hovered: Bool) {
        applyHudTransition(
            hudStateMachine.setTopEdgeHovered(
                hovered,
                pointerCaptured: canvasView.isRawMouseCaptured
            )
        )
    }

    func handleFullScreenHudHover(_ hovered: Bool) {
        applyHudTransition(hudStateMachine.setHudHovered(hovered))
    }

    func revealFullScreenHudTemporarily() {
        applyHudTransition(hudStateMachine.revealTemporarily())
    }

    private func scheduleFullScreenHudAutoHide(delay: TimeInterval) {
        hudHideWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.hudHideWorkItem = nil
            self.applyHudTransition(self.hudStateMachine.hideTimerFired())
        }
        hudHideWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
    }

    // MARK: - Display & Refresh Computation

    private func activeScreen() -> NSScreen? {
        canvasView.window?.screen ?? NSApplication.shared.keyWindow?.screen ?? NSScreen.main
    }

    func currentMacScreenMaxHz() -> UInt16 {
        let maxFps = activeScreen()?.maximumFramesPerSecond ?? 60
        if maxFps >= 110 { return 120 }
        if maxFps >= 85 { return 90 }
        return 60
    }

    func effectiveTargetRefreshHz(
        for host: VelaSavedHost? = nil,
        rttMs: Int? = nil,
        isWan: Bool? = nil
    ) -> UInt16 {
        let prefHz = host?.preferredRefreshHz ?? preferredRefreshHz
        if prefHz >= 30 {
            return min(120, prefHz)
        }
        let resolvedRtt: Int?
        let resolvedIsWan: Bool
        if let isWan {
            resolvedRtt = rttMs ?? liveRttMs
            resolvedIsWan = isWan
        } else {
            let activeSlot = sessionPool.activeSlot
            resolvedRtt = rttMs ?? activeSlot?.liveRttMs ?? liveRttMs
            resolvedIsWan = activeSlot?.isLikelyWanRoute ?? false
        }
        return VelaViewerSessionPool.computeTargetRefreshHz(
            preferredHz: prefHz,
            screenMaxHz: currentMacScreenMaxHz(),
            rttMs: resolvedRtt,
            isLikelyWanRoute: resolvedIsWan
        )
    }

    private func plannedDisplayTarget(
        for host: VelaSavedHost? = nil,
        modeOverride: VelaViewerDisplayMode? = nil,
        hostOsOverride: String? = nil
    ) -> VelaViewerDisplayTarget {
        let screen = activeScreen()
        let backing = screen?.backingScaleFactor ?? 2.0
        let logicalSize: CGSize
        if isFullScreen, let screen {
            logicalSize = screen.frame.size
        } else if canvasView.window != nil && canvasView.bounds.width >= 320 && canvasView.bounds.height >= 240 {
            logicalSize = canvasView.bounds.size
        } else if let winSize = NSApplication.shared.keyWindow?.contentLayoutRect.size,
                  winSize.width >= 320, winSize.height >= 280 {
            logicalSize = CGSize(width: winSize.width, height: max(240, winSize.height - 42))
        } else {
            logicalSize = CGSize(width: 1200, height: 720)
        }
        let resolvedOs = hostOsOverride ?? host?.hostOs ?? activeHostOs
        let resolvedMode = modeOverride ?? host?.displayMode ?? displayMode
        let resolvedCustom = host?.customDisplayResolution
            ?? (activeHostId.flatMap { sessionPool.slot(for: $0)?.savedHost.customDisplayResolution })
            ?? customDisplayResolution
        let preferLowBandwidth: Bool = {
            if let slotId = host?.id ?? activeHostId, let slot = sessionPool.slot(for: slotId) {
                return slot.isLikelyWanRoute
            }
            if let host {
                let addr = !host.lanIp.isEmpty
                    ? host.lanIp
                    : (host.globalIpv6s.first ?? host.tailscaleIp)
                if !addr.isEmpty {
                    return Self.isWanRemoteAddress(addr)
                }
                return !host.p2pEndpointId.isEmpty
            }
            return false
        }()
        return VelaViewerDisplayPlanner.plan(
            mode: resolvedMode,
            logicalSize: logicalSize,
            backingScale: backing,
            isFullScreen: isFullScreen,
            hostOs: resolvedOs,
            screenLogicalSize: screen?.frame.size,
            preferLowBandwidth: preferLowBandwidth,
            customResolution: resolvedCustom
        )
    }

    private static func isWanRemoteAddress(_ remote: String) -> Bool {
        VelaSavedHost.isWanRemoteAddress(remote)
    }

    // MARK: - Event Handling

    nonisolated private func handleCursorUpdateBackground(_ data: Data, route: SlotRouteHandle, epoch: UInt64) {
        guard route.isValid, let update = VelaDecodedCursorUpdate.decode(data) else { return }
        let shouldHopMain: Bool = lastCursorShapeLock.withLock { state in
            let changed = update.hasImage || state.hash != update.shapeHash || state.visible != update.visible
            if changed {
                state = (update.shapeHash, update.visible)
            }
            return changed
        }
        guard shouldHopMain else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self,
                  route.isValid,
                  self.sessionPool.isEpochActiveAndConnected(epoch),
                  let slotId = self.sessionPool.slotId(forEpoch: epoch),
                  let slot = self.sessionPool.slot(for: slotId),
                  slot.isConnected else { return }
            let cursor = self.cursorCache.apply(update, remoteScale: slot.remoteResolvedScale)
            self.canvasView.setRemoteCursor(cursor, visible: update.visible)
        }
    }

    private func handleMainActorClientEvent(
        _ event: VelaClientEvent,
        route: SlotRouteHandle,
        epoch: UInt64,
        from bridge: VelaClientBridge
    ) {
        guard route.isValid,
              let rawSlotId = sessionPool.slotId(forEpoch: epoch),
              bridges[rawSlotId] === bridge else { return }
        switch event {
        case let .connected(remote, fingerprint):
            // Transport connected (QUIC + mTLS). Keep `isConnected = false` until host confirms via `HelloAck`.
            let isWan = Self.isWanRemoteAddress(remote)
            guard let outcome = sessionPool.markSlotTransportConnected(
                epoch: epoch,
                remote: remote,
                fingerprint: fingerprint,
                isLikelyWanRoute: isWan
            ) else { return }
            if !outcome.fingerprint.isEmpty && outcome.isActive && pinnedFingerprint.isEmpty {
                pinnedFingerprint = outcome.fingerprint
            }
            let connectedHostName = sessionPool.slot(for: rawSlotId)?.hostName ?? rawSlotId
            VelaDiagnosticLog.log(
                "viewer",
                "Transport connected host=\(connectedHostName) epoch=\(epoch) remote=\(remote) wan=\(isWan)"
            )
            syncPublishedFromPool()

        case let .disconnected(reason):
            guard let liveSlot = sessionPool.slot(for: rawSlotId) else { return }
            VelaDiagnosticLog.log(
                "viewer",
                level: liveSlot.isConnected ? "WARN" : "INFO",
                "Disconnected host=\(liveSlot.hostName) epoch=\(epoch) wasConnected=\(liveSlot.isConnected) reason=\(reason)"
            )
            route.invalidate()
            slotRoutes.removeValue(forKey: rawSlotId)
            slotScreenLockInfo.removeValue(forKey: rawSlotId)
            slotColorMetadata.removeValue(forKey: rawSlotId)
            slotGamepadStatus.removeValue(forKey: rawSlotId)
            if let files = slotFileTransfers.removeValue(forKey: rawSlotId) {
                if files.banner?.isError == true {
                    slotFileTransfers[rawSlotId] = SlotFileTransferState(banner: files.banner)
                } else if files.deliveries.count > 0 || !files.pendingOutgoing.isEmpty || !files.acceptedIncoming.isEmpty {
                    slotFileTransfers[rawSlotId] = SlotFileTransferState(banner: ViewerFileTransferBanner(
                        message: VelaAppL10n.string("viewer.file.disconnected_unconfirmed"), isError: true, savedURL: nil
                    ))
                }
                syncFileTransferPublishedIfActive(slotId: rawSlotId)
            }
            announcedGamepadSlotsByHost.removeValue(forKey: rawSlotId)
            cancelGamepadDriverRetry(forSlotId: rawSlotId)
            lastLoggedViewerVideoKeyBySlot.removeValue(forKey: rawSlotId)
            lastLoggedViewerStatsAtBySlot.removeValue(forKey: rawSlotId)
            if let firstDelay = liveSlot.reconnectFirstDelay(afterDisconnect: reason),
               let reconnect = sessionPool.beginAutoReconnect(
                forEpoch: epoch,
                statusMessage: VelaAppL10n.string("viewer.status.switching_session")
            ) {
                bridges.removeValue(forKey: reconnect.slotId)?.cancel()
                if reconnect.wasActive {
                    // Flush HEVC decoder cleanly for the incoming session's IDR while keeping the
                    // last frame visible underneath the brief session-handoff status.
                    resetSharedDecoderAndCanvas(removingDisplayedImage: false)
                }
                if !sessionPool.hasAnyConnectedSlot {
                    stopSessionSidecars()
                }
                VelaDiagnosticLog.log(
                    "viewer",
                    "Starting silent auto-reconnect host=\(reconnect.hostName) epoch=\(epoch) firstDelayMs=\(Int(firstDelay * 1_000))"
                )
                scheduleAutoReconnectAttempt(slotId: reconnect.slotId, attempt: 1, firstDelay: firstDelay)
                return
            }
            if let attempt = autoReconnectAttemptBySlot[rawSlotId],
               !VelaViewerSessionPool.isTerminalDisconnect(reason),
               attempt < Self.autoReconnectDelaysSec.count
            {
                bridges.removeValue(forKey: rawSlotId)?.cancel()
                VelaDiagnosticLog.log(
                    "viewer",
                    "Auto-reconnect attempt \(attempt)/\(Self.autoReconnectDelaysSec.count) dropped before HelloAck host=\(liveSlot.hostName) epoch=\(epoch); retrying"
                )
                scheduleAutoReconnectAttempt(slotId: rawSlotId, attempt: attempt + 1)
                return
            }
            cancelAutoReconnect(forSlotId: rawSlotId)
            let msg = VelaViewerSessionPool.formatDisconnectMessage(
                reason: reason,
                wasConnected: liveSlot.isConnected,
                hostName: liveSlot.hostName,
                hasRemainingSlot: sessionPool.slotOrder.count > 1
            )
            // Keep failed/unexpectedly dropped connections IN PLACE so the user can retry without losing
            // their tab position, then restore keyboard/window focus seamlessly.
            guard let failed = sessionPool.markSlotFailed(forEpoch: epoch, message: msg) else { return }
            bridges.removeValue(forKey: failed.slotId)?.cancel()
            if failed.wasActive {
                resetSharedDecoderAndCanvas(removingDisplayedImage: true)
                syncPublishedFromPool()
                restoreCanvasFocusIfNeeded()
            } else {
                connectedSlots = sessionPool.orderedSlots
            }
            if !sessionPool.hasAnyConnectedSlot {
                stopSessionSidecars()
            }

        case let .controlJSON(data):
            guard let msg = ProtocolCodec.decodeHostControl(data) else { return }
            handleHostControlMessage(msg, epoch: epoch)

        case let .fileReceived(transferId, path, sizeBytes, sha256Hex):
            handleFileReceivedEvent(
                slotId: rawSlotId,
                transferId: transferId,
                rawPath: path,
                sizeBytes: sizeBytes,
                actualSha256: sha256Hex
            )

        case .videoFrame, .stillFrame, .audioFrame, .cursorUpdate, .binaryAsset, .disposableFramesSkipped:
            break
        }
    }

    private func handleHostControlMessage(_ msg: VelaHostControlMessage, epoch: UInt64) {
        guard let initialSlotId = sessionPool.slotId(forEpoch: epoch) else { return }
        let isActive = sessionPool.isSlotActive(initialSlotId)
        switch msg {
        case let .helloAck(hostName, displayWidth, displayHeight, scale, _, activeCodec):
            let screenMaxHz = currentMacScreenMaxHz()
            guard let outcome = sessionPool.markSlotHelloAcked(
                epoch: epoch,
                hostName: hostName,
                displayWidth: displayWidth,
                displayHeight: displayHeight,
                scale: scale,
                codecLabel: activeCodec.rawValue,
                screenMaxHz: screenMaxHz
            ) else { return }

            let finalSlotId = persistConnectedHost(
                slotId: outcome.slotId,
                remoteAddr: outcome.slot.remoteAddress,
                fingerprint: outcome.slot.verifiedFingerprint
            )
            cancelAutoReconnect(forSlotId: initialSlotId)
            cancelAutoReconnect(forSlotId: outcome.slotId)
            cancelAutoReconnect(forSlotId: finalSlotId)
            VelaDiagnosticLog.log(
                "viewer",
                "HelloAck host=\(hostName) epoch=\(epoch) res=\(displayWidth)x\(displayHeight) scale=\(scale) codec=\(activeCodec.rawValue) targetHz=\(outcome.targetRefreshHz)"
            )
            let stillActive = sessionPool.isSlotActive(finalSlotId)
            ensureSessionSidecarsRunning()

            // Negotiate v0.9+ ext_v5 capabilities (DesktopStateV2 / DisplayGeometryV2 / 10ms audio
            // datagram / binary input / dual-path gamepad / MediaCapabilitiesV2) BEFORE sending
            // AudioControl so the host starts directly in 10ms audio mode without a redundant restart.
            if let extCaps = ProtocolCodec.protocolExtensionCapabilitiesJSON(
                version: ProtocolCodec.protocolExtensionVersionV5,
                supportsDesktopStateV2: true,
                supportsDisplayGeometryV2: true
            ) {
                _ = bridges[finalSlotId]?.sendControlJSON(extCaps)
            }
            if let hzMsg = ProtocolCodec.refreshRateControl(targetHz: outcome.targetRefreshHz) {
                _ = bridges[finalSlotId]?.sendControlJSON(hzMsg)
            }

            if stillActive {
                if displayWidth > 0 && displayHeight > 0 {
                    canvasView.remoteVideoSize = CGSize(width: Int(displayWidth), height: Int(displayHeight))
                }
                canvasView.isRemoteConnected = true
                applyAudioStateToActiveSlot()
                syncGamepadsToActiveHost()
                restoreCanvasFocusIfNeeded()
            } else {
                let rekeyedCmds = outcome.commands.map { cmd in
                    VelaViewerSlotCommand(
                        slotId: cmd.slotId == outcome.slotId ? finalSlotId : cmd.slotId,
                        kind: cmd.kind
                    )
                }
                executeSlotCommands(rekeyedCmds)
            }

            maybeAutoCorrectOversizedDpi(slotId: finalSlotId, width: displayWidth, height: displayHeight, scale: scale)
            if stillActive {
                syncPublishedFromPool()
            } else {
                connectedSlots = sessionPool.orderedSlots
            }

        case let .hostCapabilities(hostOs, audioSupported, p2pId, _):
            let slotId = initialSlotId
            var prevOs = "unknown"
            var savedUpdate: VelaSavedHost?
            var shouldReplanAuto = false
            sessionPool.updateSlot(slotId) { slot in
                prevOs = slot.hostOs
                slot.hostOs = hostOs
                slot.hostAudioSupported = audioSupported
                slot.savedHost.hostOs = hostOs
                if !p2pId.isEmpty {
                    slot.savedHost.p2pEndpointId = p2pId
                }
                if slot.isConnected {
                    savedUpdate = slot.savedHost
                }
                shouldReplanAuto = (prevOs == "unknown" && hostOs != "unknown" && slot.displayMode == .auto)
            }
            if let savedUpdate {
                _ = hostsStore.upsert(savedUpdate)
                reloadSavedHosts()
            }
            if isActive {
                applyAudioStateToActiveSlot()
                syncPublishedFromPool()
                syncGamepadsToActiveHost()
                if shouldReplanAuto {
                    applyCurrentDisplayTargetToRemote(force: false)
                }
            } else {
                if let muteMsg = ProtocolCodec.audioControl(enabled: false) {
                    _ = bridges[slotId]?.sendControlJSON(muteMsg)
                }
                connectedSlots = sessionPool.orderedSlots
            }

        case let .hostDirectEndpoints(lanIpv4, tailscaleIp, globalIpv6s, port):
            let slotId = initialSlotId
            var savedUpdate: VelaSavedHost?
            sessionPool.updateSlot(slotId) { slot in
                if slot.savedHost.applyDirectEndpoints(
                    lanIpv4: lanIpv4,
                    tailscaleIp: tailscaleIp,
                    globalIpv6s: globalIpv6s,
                    port: port
                ), slot.isConnected {
                    savedUpdate = slot.savedHost
                }
            }
            if let savedUpdate {
                _ = hostsStore.upsert(savedUpdate)
                reloadSavedHosts()
                VelaDiagnosticLog.log(
                    "viewer",
                    "Persisted HostDirectEndpoints host=\(savedUpdate.name) lan=\(savedUpdate.lanIp) ts=\(savedUpdate.tailscaleIp) ipv6=\(savedUpdate.globalIpv6s.joined(separator: ",")) port=\(savedUpdate.port)"
                )
            }

        case let .hostDisplaysUpdate(displays, activeDisplayId, virtualSupported):
            let slotId = initialSlotId
            let cmds = sessionPool.handleHostDisplaysUpdate(
                slotId: slotId,
                displays: displays,
                activeDisplayId: activeDisplayId,
                virtualSupported: virtualSupported
            )
            executeSlotCommands(cmds)
            if isActive {
                syncPublishedFromPool()
            } else {
                connectedSlots = sessionPool.orderedSlots
            }

        case let .displayChanged(width, height, scale, _, colorPrimaries, colorTransfer):
            let slotId = initialSlotId
            let hostName = sessionPool.slot(for: slotId)?.hostName ?? slotId
            VelaDiagnosticLog.log(
                "viewer",
                "DisplayChanged host=\(hostName) res=\(width)x\(height) scale=\(scale) primaries=\(colorPrimaries ?? "default") transfer=\(colorTransfer ?? "default")"
            )
            slotColorMetadata[slotId] = (primaries: colorPrimaries, transfer: colorTransfer)
            sessionPool.updateSlot(slotId) { slot in
                slot.remoteResolvedScale = scale
                if width > 0 && height > 0 {
                    slot.remoteVideoSize = CGSize(width: Int(width), height: Int(height))
                    slot.remoteResolutionText = "\(width)×\(height)"
                }
            }
            if isActive {
                if width > 0 && height > 0 {
                    canvasView.remoteVideoSize = CGSize(width: Int(width), height: Int(height))
                }
                applyDisplayColorMetadata(primaries: colorPrimaries, transfer: colorTransfer)
                syncPublishedFromPool()
            }
            maybeAutoCorrectOversizedDpi(slotId: slotId, width: width, height: height, scale: scale)

        case let .pong(tsUs, rttUs, _, bitrateKbps):
            // Prefer client wall-clock `(nowUs - tsUs) / 1_000` whenever `tsUs` is valid (< 10s),
            // matching Android and staying immune to legacy hosts that reported `procUs` or `1`
            // in `Pong.rtt_us`; fall back to `rttUs` only when `tsUs == 0`.
            let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000)
            let measuredRtt = VelaViewerSessionPool.computeMeasuredPongRttMs(
                tsUs: tsUs,
                rttUs: rttUs,
                nowUs: nowUs
            )
            let screenMaxHz = currentMacScreenMaxHz()
            guard let outcome = sessionPool.recordPong(
                epoch: epoch,
                measuredRttMs: measuredRtt,
                bitrateKbps: bitrateKbps,
                screenMaxHz: screenMaxHz
            ) else { return }
            if let desiredHzUpdate = outcome.desiredRefreshHzUpdate,
               let hzMsg = ProtocolCodec.refreshRateControl(targetHz: desiredHzUpdate) {
                let hostName = sessionPool.slot(for: outcome.slotId)?.hostName ?? outcome.slotId
                VelaDiagnosticLog.log(
                    "viewer",
                    "Auto refresh-rate switch host=\(hostName) targetHz=\(desiredHzUpdate) rtt=\(measuredRtt ?? 0)ms"
                )
                _ = bridges[outcome.slotId]?.sendControlJSON(hzMsg)
            }
            if outcome.didChangeWanRoute {
                let hostName = sessionPool.slot(for: outcome.slotId)?.hostName ?? outcome.slotId
                VelaDiagnosticLog.log(
                    "viewer",
                    "Route class updated host=\(hostName) wan=\(outcome.isLikelyWanRoute) rtt=\(measuredRtt ?? 0)ms"
                )
                if outcome.isActive && displayMode.adaptsToWindowResize {
                    applyCurrentDisplayTargetToRemote(force: false)
                }
            }
            if outcome.isActive {
                if let measuredRtt { liveRttMs = measuredRtt }
                remoteBitrateKbps = bitrateKbps
                let nowSec = CFAbsoluteTimeGetCurrent()
                let lastLogged = lastLoggedViewerStatsAtBySlot[outcome.slotId] ?? 0
                if nowSec - lastLogged >= 10.0 {
                    lastLoggedViewerStatsAtBySlot[outcome.slotId] = nowSec
                    let slot = sessionPool.slot(for: outcome.slotId)
                    let hostName = slot?.hostName ?? outcome.slotId
                    let targetHz = slot?.lastAppliedRefreshHz ?? 0
                    VelaDiagnosticLog.log(
                        "viewer",
                        "Stats host=\(hostName) rtt=\(measuredRtt ?? 0)ms fps=\(liveFps) bitrate=\(bitrateKbps)kbps targetHz=\(targetHz)"
                    )
                }
            }

        case let .clipboardPush(text):
            if isActive && clipboardSyncEnabled {
                clipboardSync?.handleIncomingText(text)
            }

        case let .clipboardImage(mime, dataBase64, contentHash):
            if isActive && clipboardSyncEnabled, let sync = clipboardSync {
                DispatchQueue.global(qos: .utility).async {
                    sync.handleIncomingImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash)
                }
            }

        case let .focusRequiredNotice(reason, xNorm, yNorm):
            let slotId = initialSlotId
            sessionPool.updateSlot(slotId) { slot in
                slot.pendingFocusNoticePoint = VelaNormalizedPoint(xNorm: xNorm, yNorm: yNorm)
                slot.focusNoticeText = reason
            }
            if isActive {
                focusNoticeText = reason
                focusNoticeWorkItem?.cancel()
                let item = DispatchWorkItem { [weak self] in
                    guard let self, let liveId = self.sessionPool.slotId(forEpoch: epoch) else { return }
                    self.sessionPool.updateSlot(liveId) { $0.focusNoticeText = nil }
                    if self.activeHostId == liveId {
                        self.focusNoticeText = nil
                    }
                }
                focusNoticeWorkItem = item
                DispatchQueue.main.asyncAfter(deadline: .now() + 4.0, execute: item)
            }

        case let .screenLockState(locked, screenSharingAvailable, suggestedUsername):
            let slotId = initialSlotId
            let hostName = sessionPool.slot(for: slotId)?.hostName ?? slotId
            VelaDiagnosticLog.log(
                "viewer",
                "ScreenLockState host=\(hostName) locked=\(locked) screenSharing=\(screenSharingAvailable)"
            )
            slotScreenLockInfo[slotId] = (
                locked: locked,
                screenSharingAvailable: screenSharingAvailable,
                suggestedUsername: suggestedUsername
            )
            sessionPool.updateSlot(slotId) { slot in
                slot.remoteScreenLocked = locked
                if !suggestedUsername.isEmpty {
                    slot.remoteSuggestedUsername = suggestedUsername
                }
                if !locked {
                    if slot.remoteDesktopState == .locked || slot.remoteDesktopState == .preLogon || slot.remoteDesktopState == .accessDenied || slot.remoteDesktopState == .transitioning {
                        slot.remoteDesktopState = .interactive
                    }
                    slot.remoteInputFrozen = false
                } else if slot.remoteDesktopState == .interactive {
                    slot.remoteDesktopState = (slot.hostOs.lowercased() == "macos" && !screenSharingAvailable)
                        ? .accessDenied
                        : .locked
                }
            }
            if isActive {
                syncPublishedFromPool()
            }

        case let .desktopStateV2(v2):
            let slotId = initialSlotId
            let hostName = sessionPool.slot(for: slotId)?.hostName ?? slotId
            let isLockedState = (v2.state == .locked || v2.state == .preLogon || v2.state == .accessDenied || v2.state == .transitioning)
            VelaDiagnosticLog.log(
                "viewer",
                "DesktopStateV2 host=\(hostName) state=\(v2.state.rawValue) epoch=\(v2.desktopEpoch) captureSecure=\(v2.canCaptureSecureDesktop) sas=\(v2.canSendSas) frozen=\(v2.inputFrozen)"
            )
            slotScreenLockInfo[slotId] = (
                locked: isLockedState,
                screenSharingAvailable: v2.canCaptureSecureDesktop,
                suggestedUsername: v2.suggestedUsername
            )
            sessionPool.updateSlot(slotId) { slot in
                slot.remoteScreenLocked = isLockedState
                slot.remoteDesktopState = v2.state
                slot.remoteCanCaptureSecureDesktop = v2.canCaptureSecureDesktop
                slot.remoteCanSendSas = v2.canSendSas
                slot.remoteInputFrozen = v2.inputFrozen
                slot.remoteDesktopName = v2.desktopName
                if !v2.suggestedUsername.isEmpty {
                    slot.remoteSuggestedUsername = v2.suggestedUsername
                }
            }
            if isActive {
                syncPublishedFromPool()
                if v2.state == .interactive {
                    restoreCanvasFocusIfNeeded()
                }
            }

        case let .unlockSessionResponse(requestId, accepted, errorCode, message):
            if !accepted {
                sessionPool.updateSlot(initialSlotId) { $0.rejectUnlock(requestId: requestId) }
            }
            if isActive {
                unlockForm.receiveResponse(
                    slotId: initialSlotId, epoch: epoch, requestId: requestId,
                    accepted: accepted, errorCode: errorCode, message: message
                )
            }

        case .displayGeometryV2, .protocolExtensionCapabilities, .mediaCapabilitiesV2:
            break

        case let .fileOffer(transferId, filename, sizeBytes, sha256Hex):
            handleIncomingFileOffer(
                slotId: initialSlotId,
                transferId: transferId,
                rawFilename: filename,
                sizeBytes: sizeBytes,
                sha256Hex: sha256Hex
            )

        case let .fileResponse(transferId, accepted, reason):
            handleFileResponseControl(
                slotId: initialSlotId,
                transferId: transferId,
                accepted: accepted,
                reason: reason
            )

        case let .fileProgress(transferId, bytesDone, totalBytes, done, error):
            handleFileProgressControl(
                slotId: initialSlotId,
                transferId: transferId,
                bytesDone: bytesDone,
                totalBytes: totalBytes,
                done: done,
                error: error
            )

        case let .gamepadStatus(gpSlot, _, driverReady, _, message):
            let slotId = initialSlotId
            let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
            let warning: String? = (!driverReady && !trimmed.isEmpty) ? trimmed : nil
            slotGamepadStatus[slotId] = (driverReady: driverReady, warningMessage: warning)
            if driverReady {
                cancelGamepadDriverRetry(forSlotId: slotId)
            } else {
                // Allow subsequent manual/auto retries to re-send `GamepadConnect` for this slot
                // once the user finishes installing or enabling ViGEmBus on Windows.
                if var announced = announcedGamepadSlotsByHost[slotId] {
                    announced.remove(gpSlot)
                    announcedGamepadSlotsByHost[slotId] = announced
                }
                scheduleGamepadDriverRetryIfNeeded(forSlotId: slotId)
            }
            if isActive {
                activeGamepadDriverReady = driverReady
                activeGamepadWarningMessage = warning
            }

        case let .gamepadRumble(slot, largeMotor, smallMotor, durationMs):
            if isActive {
                gamepadBridge?.handleRumble(
                    slot: slot,
                    largeMotor: largeMotor,
                    smallMotor: smallMotor,
                    durationMs: durationMs
                )
            }

        case .activeAppChanged, .windowListResponse, .axInspectResponse,
             .appIconsResponse, .textInputFocus, .windowThumbnailsResponse,
             .displayThumbnailsResponse, .axTreeResponse, .axActionResponse,
             .agentError, .liveSessionEvent, .windowLocationsResponse,
             .rtcMediaCapabilities:
            break

        case .disconnect:
            disconnectSlot(initialSlotId)
        }
    }

    private func maybeAutoCorrectOversizedDpi(slotId: String, width: UInt16, height: UInt16, scale: UInt8) {
        guard let slot = sessionPool.slot(for: slotId) else { return }
        if slot.supportsDisplayTargetAndPause && slot.activeDisplayId != "virtual" {
            return
        }
        guard !slot.didAutoCorrectDpiForSession else { return }
        guard let corrective = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: slot.displayMode,
            requestedTarget: slot.lastRequestedTarget,
            resolvedWidth: width,
            resolvedHeight: height,
            resolvedScale: scale
        ) else {
            return
        }
        sessionPool.updateSlot(slotId) { s in
            s.didAutoCorrectDpiForSession = true
            s.lastRequestedTarget = corrective
        }
        if let msg = ProtocolCodec.setOrientation(
            orientation: corrective.orientation,
            width: corrective.width,
            height: corrective.height,
            scale: corrective.scale
        ) {
            _ = bridges[slotId]?.sendControlJSON(msg)
        }
    }

    // MARK: - Sidecars (Audio, Clipboard, Telemetry Ping)

    private func ensureSessionSidecarsRunning() {
        if clipboardSync == nil {
            let sync = ClipboardSyncManager(enabled: clipboardSyncEnabled) { [weak self] payload in
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.isConnected, let bridge = self.activeBridge else { return }
                    switch payload {
                    case let .text(text, _):
                        if let msg = ProtocolCodec.clipboardPush(text: text) {
                            _ = bridge.sendControlJSON(msg)
                        }
                    case let .image(mime, dataBase64, contentHash):
                        if let msg = ProtocolCodec.clipboardImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash) {
                            _ = bridge.sendControlJSON(msg)
                        }
                    }
                }
            }
            sync.startMonitoring()
            clipboardSync = sync
        }

        if pingTimer == nil {
            sendPingOnce()
            pingTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.sendPingOnce()
                }
            }
        }

        if gamepadBridge == nil {
            let bridgeBox = activeGamepadBridgeBox
            let pipeline = videoPipeline
            let gp = MacGamepadSessionBridge(callbacks: .init(
                onDeviceConnected: { [weak self] slot, device in
                    Task { @MainActor [weak self] in
                        self?.handleLocalGamepadConnected(slot: slot, device: device)
                    }
                },
                onDeviceDisconnected: { [weak self] slot, _, neutral in
                    // Immediately dispatch zeroed neutral frame on hot-unplug before async MainActor disconnect.
                    _ = bridgeBox.bridge?.sendGamepadState(neutral.snapshot, reliableEdge: neutral.reliableEdge)
                    Task { @MainActor [weak self] in
                        self?.handleLocalGamepadDisconnected(slot: slot)
                    }
                },
                onSnapshot: { emitted in
                    // Sub-millisecond direct fast-path dispatch off MainActor.
                    pipeline.recordUserInput()
                    _ = bridgeBox.bridge?.sendGamepadState(emitted.snapshot, reliableEdge: emitted.reliableEdge)
                },
                onSummaryChanged: { [weak self] summary in
                    Task { @MainActor [weak self] in
                        self?.gamepadSummary = summary
                    }
                }
            ))
            gamepadBridge = gp
            gp.start()
            syncActiveGamepadBridgeTarget()
            syncGamepadsToActiveHost()
        }

        syncDisplaySleepAssertion()
    }

    private func stopSessionSidecars() {
        displaySleepAssertion.release(resetVisibility: false)
        pingTimer?.invalidate()
        pingTimer = nil
        resizeDebounceWorkItem?.cancel()
        resizeDebounceWorkItem = nil
        focusNoticeWorkItem?.cancel()
        focusNoticeWorkItem = nil
        hudHideWorkItem?.cancel()
        hudHideWorkItem = nil
        hudStateMachine.clearHoverAndTimer()
        clipboardSync?.stopMonitoring()
        clipboardSync = nil
        activeGamepadBridgeBox.bridge = nil
        gamepadBridge?.stop()
        gamepadBridge = nil
        announcedGamepadSlotsByHost.removeAll()
        cancelAllGamepadDriverRetries()
        gamepadSummary = MacGamepadSummaryState()
        activeGamepadDriverReady = true
        activeGamepadWarningMessage = nil
        audioPlayer.stop()
    }

    // MARK: - Gamepad Passthrough Routing

    private func activeHostSupportsGamepadPassthrough(_ slot: VelaViewerHostSlotState) -> Bool {
        slot.isConnected && slot.hostOs.lowercased() != "macos"
    }

    private func syncActiveGamepadBridgeTarget() {
        guard let active = sessionPool.activeSlot,
              activeHostSupportsGamepadPassthrough(active),
              !active.remoteScreenLocked else {
            activeGamepadBridgeBox.bridge = nil
            return
        }
        activeGamepadBridgeBox.bridge = bridges[active.id]
    }

    private func detachAnnouncedGamepads(fromSlotId slotId: String, using bridge: VelaClientBridge) {
        guard let slots = announcedGamepadSlotsByHost.removeValue(forKey: slotId), !slots.isEmpty else {
            return
        }
        for gpSlot in slots.sorted() {
            _ = bridge.sendGamepadState(VelaGamepadSnapshot.neutral(slot: gpSlot), reliableEdge: true)
            if let msg = ProtocolCodec.gamepadDisconnectJSON(slot: gpSlot) {
                _ = bridge.sendControlJSON(msg)
            }
        }
    }

    private func syncGamepadsToActiveHost() {
        syncActiveGamepadBridgeTarget()
        let activeId = sessionPool.activeSlot?.id

        // Cleanly detach any virtual gamepads from non-active host tabs (or a tab now known to be macOS).
        for (hostId, announced) in announcedGamepadSlotsByHost where !announced.isEmpty {
            let keepOnHost: Bool
            if hostId == activeId, let slot = sessionPool.slot(for: hostId) {
                keepOnHost = activeHostSupportsGamepadPassthrough(slot)
            } else {
                keepOnHost = false
            }
            if !keepOnHost {
                if let bridge = bridges[hostId] {
                    detachAnnouncedGamepads(fromSlotId: hostId, using: bridge)
                } else {
                    announcedGamepadSlotsByHost.removeValue(forKey: hostId)
                }
            }
        }

        if let neutrals = gamepadBridge?.resetAllSlotsToNeutral(), !neutrals.isEmpty,
           let bridge = activeGamepadBridgeBox.bridge {
            for item in neutrals {
                _ = bridge.sendGamepadState(item.snapshot, reliableEdge: item.reliableEdge)
            }
        }

        guard let activeSlot = sessionPool.activeSlot,
              activeHostSupportsGamepadPassthrough(activeSlot),
              let bridge = bridges[activeSlot.id],
              let connected = gamepadBridge?.connectedSlotsSnapshot() else {
            return
        }

        var announced = announcedGamepadSlotsByHost[activeSlot.id] ?? []
        for (gpSlot, device) in connected where !announced.contains(gpSlot) {
            if let msg = ProtocolCodec.gamepadConnectJSON(
                slot: gpSlot,
                kind: device.targetKind,
                name: device.name
            ) {
                _ = bridge.sendControlJSON(msg)
                announced.insert(gpSlot)
            }
        }
        announcedGamepadSlotsByHost[activeSlot.id] = announced
    }

    private func reannounceConnectedGamepads(toSlotId slotId: String) {
        guard let slot = sessionPool.slot(for: slotId),
              activeHostSupportsGamepadPassthrough(slot),
              let bridge = bridges[slotId],
              let connected = gamepadBridge?.connectedSlotsSnapshot(),
              !connected.isEmpty else {
            return
        }
        announcedGamepadSlotsByHost.removeValue(forKey: slotId)
        var announced: Set<UInt8> = []
        for (gpSlot, device) in connected {
            if let msg = ProtocolCodec.gamepadConnectJSON(
                slot: gpSlot,
                kind: device.targetKind,
                name: device.name
            ) {
                _ = bridge.sendControlJSON(msg)
                announced.insert(gpSlot)
            }
        }
        announcedGamepadSlotsByHost[slotId] = announced
        VelaDiagnosticLog.log(
            "viewer",
            "Re-announced \(announced.count) gamepad slot(s) to host=\(slot.hostName)"
        )
    }

    private func handleLocalGamepadConnected(slot: UInt8, device: VelaGamepadDeviceInfo) {
        syncActiveGamepadBridgeTarget()
        guard let activeSlot = sessionPool.activeSlot,
              activeHostSupportsGamepadPassthrough(activeSlot),
              let bridge = bridges[activeSlot.id] else {
            return
        }
        var announced = announcedGamepadSlotsByHost[activeSlot.id] ?? []
        guard !announced.contains(slot) else { return }
        if let msg = ProtocolCodec.gamepadConnectJSON(
            slot: slot,
            kind: device.targetKind,
            name: device.name
        ) {
            _ = bridge.sendControlJSON(msg)
            announced.insert(slot)
            announcedGamepadSlotsByHost[activeSlot.id] = announced
        }
    }

    private func handleLocalGamepadDisconnected(slot: UInt8) {
        for (hostId, var announced) in announcedGamepadSlotsByHost where announced.contains(slot) {
            announced.remove(slot)
            announcedGamepadSlotsByHost[hostId] = announced
            if let bridge = bridges[hostId] {
                _ = bridge.sendGamepadState(VelaGamepadSnapshot.neutral(slot: slot), reliableEdge: true)
                if let msg = ProtocolCodec.gamepadDisconnectJSON(slot: slot) {
                    _ = bridge.sendControlJSON(msg)
                }
            }
        }
    }

    private func applyLocalAudioPlayerState() {
        guard let active = sessionPool.activeSlot else {
            audioPlayer.stop()
            return
        }
        audioPlayer.isMuted = !active.audioEnabled
        if active.isConnected && active.audioEnabled {
            audioPlayer.start()
        } else {
            audioPlayer.stop()
        }
    }

    private func applyAudioStateToActiveSlot() {
        applyLocalAudioPlayerState()
        guard let active = sessionPool.activeSlot, active.isConnected, let bridge = bridges[active.id] else { return }
        if let msg = ProtocolCodec.audioControl(enabled: active.audioEnabled) {
            _ = bridge.sendControlJSON(msg)
        }
    }

    private func sendPingOnce() {
        let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000)
        guard let msg = ProtocolCodec.ping(tsUs: nowUs) else { return }
        for slot in sessionPool.orderedSlots where slot.isConnected {
            _ = bridges[slot.id]?.sendControlJSON(msg)
        }
    }

    // MARK: - Persistence Helpers

    private func buildDraftHostFromForm() -> VelaSavedHost {
        let trimmedAddr = hostAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let rawParts = trimmedAddr
            .split(separator: ",")
            .map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }

        var lanIp = ""
        var tsIp = ""
        var globalIpv6s: [String] = []
        var chosenPort: UInt16 = 47890
        var sawExplicitPort = false

        for part in rawParts {
            let parsed = VelaSavedHost.splitHostPort(part, defaultPort: chosenPort)
            if !sawExplicitPort && parsed.hasExplicitPort {
                chosenPort = parsed.port
                sawExplicitPort = true
            }
            let ip = parsed.host
            guard !ip.isEmpty else { continue }
            if VelaPairingInfo.isGlobalUnicastIPv6(ip) {
                let lowered = ip.lowercased()
                if !globalIpv6s.contains(lowered) && globalIpv6s.count < 8 {
                    globalIpv6s.append(lowered)
                }
            } else if (ip.hasPrefix("100.") || ip.lowercased().hasPrefix("fd7a:115c:a1e0:")) && tsIp.isEmpty {
                tsIp = ip
            } else if lanIp.isEmpty {
                lanIp = ip
            } else if tsIp.isEmpty {
                tsIp = ip
            }
        }

        let chosenName: String = {
            let explicit = hostNameInput.trimmingCharacters(in: .whitespacesAndNewlines)
            if !explicit.isEmpty { return explicit }
            if !lanIp.isEmpty { return lanIp }
            if let firstV6 = globalIpv6s.first { return firstV6 }
            if !tsIp.isEmpty { return tsIp }
            return VelaAppL10n.string("common.remote_computer")
        }()

        let existing = editingHostId.flatMap { id in savedHosts.first(where: { $0.id == id }) }
        return VelaSavedHost(
            id: editingHostId ?? UUID().uuidString,
            name: chosenName,
            hostOs: existing?.hostOs ?? "unknown",
            lanIp: lanIp,
            tailscaleIp: tsIp,
            globalIpv6s: globalIpv6s.isEmpty ? (existing?.globalIpv6s ?? []) : globalIpv6s,
            port: chosenPort,
            fingerprint: pinnedFingerprint,
            p2pEndpointId: p2pEndpointId,
            pairingToken: pairingToken,
            displayMode: displayMode,
            customDisplayResolution: displayMode == .custom
                ? customDisplayResolution.normalized()
                : existing?.customDisplayResolution,
            preferredRefreshHz: preferredRefreshHz,
            audioEnabled: audioEnabled,
            preferredDisplayTarget: existing?.preferredDisplayTarget,
            lastConnectedAt: Date().timeIntervalSince1970
        )
    }

    private func persistConnectedHost(slotId: String, remoteAddr: String, fingerprint: String) -> String {
        guard var draft = sessionPool.slot(for: slotId)?.savedHost else { return slotId }
        if VelaSavedHost.isValidTlsFingerprintHex(fingerprint) {
            draft.fingerprint = String(
                fingerprint
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                    .lowercased()
                    .filter { !$0.isWhitespace && $0 != ":" }
            )
        } else if let recoveredP2p = VelaSavedHost.extractP2pEndpointId(fromPeerId: fingerprint),
                  draft.p2pEndpointId.isEmpty {
            draft.p2pEndpointId = recoveredP2p
        }
        // Persist verified remote IP:port ONLY after mTLS handshake has succeeded.
        if !remoteAddr.isEmpty && !remoteAddr.contains("p2p") {
            let parsed = VelaSavedHost.splitHostPort(remoteAddr, defaultPort: draft.port)
            if !parsed.host.isEmpty {
                if VelaPairingInfo.isGlobalUnicastIPv6(parsed.host) {
                    let lowered = parsed.host.lowercased()
                    if !draft.globalIpv6s.contains(lowered) {
                        draft.globalIpv6s.insert(lowered, at: 0)
                        if draft.globalIpv6s.count > 8 {
                            draft.globalIpv6s = Array(draft.globalIpv6s.prefix(8))
                        }
                    }
                } else if parsed.host.hasPrefix("100.") || parsed.host.lowercased().hasPrefix("fd7a:115c:a1e0:") {
                    draft.tailscaleIp = parsed.host
                } else {
                    draft.lanIp = parsed.host
                }
            }
            if parsed.hasExplicitPort {
                draft.port = parsed.port
            }
        }
        draft.lastConnectedAt = Date().timeIntervalSince1970

        let saved = hostsStore.upsert(draft)
        let recon = sessionPool.reconcilePersistedHost(slotId: slotId, savedHost: saved)
        if recon.finalSlotId != slotId {
            if let movedBridge = bridges.removeValue(forKey: slotId) {
                bridges[recon.finalSlotId] = movedBridge
            }
            if let movedRoute = slotRoutes.removeValue(forKey: slotId) {
                movedRoute.updateSlotId(recon.finalSlotId)
                slotRoutes[recon.finalSlotId] = movedRoute
            }
            if let movedLock = slotScreenLockInfo.removeValue(forKey: slotId) {
                slotScreenLockInfo[recon.finalSlotId] = movedLock
            }
            if let movedColor = slotColorMetadata.removeValue(forKey: slotId) {
                slotColorMetadata[recon.finalSlotId] = movedColor
            }
            if let movedFile = slotFileTransfers.removeValue(forKey: slotId) {
                slotFileTransfers[recon.finalSlotId] = movedFile
            }
            if let movedAttempt = autoReconnectAttemptBySlot.removeValue(forKey: slotId) {
                autoReconnectAttemptBySlot[recon.finalSlotId] = movedAttempt
            }
            if let movedTask = autoReconnectTasksBySlot.removeValue(forKey: slotId) {
                autoReconnectTasksBySlot[recon.finalSlotId] = movedTask
            }
            if let movedGpAttempt = gamepadRetryAttemptBySlot.removeValue(forKey: slotId) {
                gamepadRetryAttemptBySlot[recon.finalSlotId] = movedGpAttempt
            }
            if let movedGpTask = gamepadRetryTasksBySlot.removeValue(forKey: slotId) {
                gamepadRetryTasksBySlot[recon.finalSlotId] = movedGpTask
            }
        }
        if let dupId = recon.duplicateSlotIdToClose, dupId != recon.finalSlotId {
            cancelAutoReconnect(forSlotId: dupId)
            cancelGamepadDriverRetry(forSlotId: dupId)
            slotRoutes.removeValue(forKey: dupId)?.invalidate()
            slotScreenLockInfo.removeValue(forKey: dupId)
            slotColorMetadata.removeValue(forKey: dupId)
            slotFileTransfers.removeValue(forKey: dupId)
            bridges.removeValue(forKey: dupId)?.cancel()
            _ = sessionPool.removeSlot(dupId)
        }
        reloadSavedHosts()
        return recon.finalSlotId
    }

    // MARK: - Bidirectional File Transfer

    static func formatFileSize(_ bytes: UInt64) -> String {
        if bytes < 1024 {
            return "\(bytes) B"
        } else if bytes < 1024 * 1024 {
            return String(format: "%.1f KB", Double(bytes) / 1024.0)
        } else if bytes < 1024 * 1024 * 1024 {
            return String(format: "%.1f MB", Double(bytes) / (1024.0 * 1024.0))
        } else {
            return String(format: "%.2f GB", Double(bytes) / (1024.0 * 1024.0 * 1024.0))
        }
    }

    private func syncFileTransferPublishedIfActive(slotId: String) {
        guard sessionPool.isSlotActive(slotId) else { return }
        let fileState = slotFileTransfers[slotId]
        pendingIncomingFileOffer = fileState?.pendingIncoming.first
        activeFileTransfer = fileState?.activeTransfer
        fileTransferBanner = fileState?.banner
    }

    private func handleIncomingFileOffer(
        slotId: String,
        transferId: UInt64,
        rawFilename: String,
        sizeBytes: UInt64,
        sha256Hex: String
    ) {
        let safeName = ProtocolCodec.sanitizeFilename(rawFilename)
        guard !safeName.isEmpty, safeName != ".", safeName != ".." else {
            if let reject = ProtocolCodec.fileResponse(transferId: transferId, accepted: false, reason: "invalid filename") {
                _ = bridges[slotId]?.sendControlJSON(reject)
            }
            return
        }
        guard sizeBytes > 0 else {
            if let reject = ProtocolCodec.fileResponse(transferId: transferId, accepted: false, reason: "empty file") {
                _ = bridges[slotId]?.sendControlJSON(reject)
            }
            return
        }
        guard sizeBytes <= Self.maxFileTransferBytes else {
            if let reject = ProtocolCodec.fileResponse(
                transferId: transferId,
                accepted: false,
                reason: "file exceeds 512 MiB limit"
            ) {
                _ = bridges[slotId]?.sendControlJSON(reject)
            }
            var state = slotFileTransfers[slotId] ?? SlotFileTransferState()
            state.banner = ViewerFileTransferBanner(
                message: VelaAppL10n.format("viewer.file.rejected_oversize_format", safeName),
                isError: true,
                savedURL: nil
            )
            slotFileTransfers[slotId] = state
            syncFileTransferPublishedIfActive(slotId: slotId)
            return
        }

        var state = slotFileTransfers[slotId] ?? SlotFileTransferState()
        guard state.pendingIncoming.count < Self.maxPendingFileOffers,
              !state.pendingIncoming.contains(where: { $0.id == transferId }),
              state.acceptedIncoming[transferId] == nil, state.pendingOutgoing[transferId] == nil,
              !state.deliveries.contains(transferId) else {
            if let reject = ProtocolCodec.fileResponse(
                transferId: transferId,
                accepted: false,
                reason: "duplicate or too many pending file offers"
            ) {
                _ = bridges[slotId]?.sendControlJSON(reject)
            }
            return
        }

        let offer = ViewerIncomingFileOffer(
            id: transferId,
            filename: safeName,
            sizeBytes: sizeBytes,
            sha256Hex: sha256Hex.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        )
        state.pendingIncoming.append(offer)
        slotFileTransfers[slotId] = state
        syncFileTransferPublishedIfActive(slotId: slotId)
    }

    func acceptIncomingFileOffer(_ transferId: UInt64) {
        guard let slotId = activeHostId,
              let bridge = bridges[slotId],
              var state = slotFileTransfers[slotId],
              let idx = state.pendingIncoming.firstIndex(where: { $0.id == transferId })
        else { return }

        let offer = state.pendingIncoming.remove(at: idx)
        guard bridge.authorizeFileTransfer(transferId: offer.id, maxSizeBytes: offer.sizeBytes),
              let accept = ProtocolCodec.fileResponse(transferId: offer.id, accepted: true, reason: ""),
              bridge.sendControlJSON(accept) else {
            if let reject = ProtocolCodec.fileResponse(transferId: offer.id, accepted: false, reason: "could not authorize transfer") {
                bridge.sendControlJSON(reject)
            }
            state.banner = ViewerFileTransferBanner(
                message: VelaAppL10n.format("viewer.file.authorize_failed_format", offer.filename),
                isError: true,
                savedURL: nil
            )
            slotFileTransfers[slotId] = state
            syncFileTransferPublishedIfActive(slotId: slotId)
            return
        }

        state.acceptedIncoming[offer.id] = offer
        state.activeTransfer = ViewerActiveFileTransfer(
            transferId: offer.id,
            direction: .receiving,
            filename: offer.filename,
            bytesDone: 0,
            totalBytes: offer.sizeBytes
        )
        state.banner = nil
        slotFileTransfers[slotId] = state
        syncFileTransferPublishedIfActive(slotId: slotId)
    }

    func declineIncomingFileOffer(_ transferId: UInt64) {
        guard let slotId = activeHostId,
              var state = slotFileTransfers[slotId],
              let idx = state.pendingIncoming.firstIndex(where: { $0.id == transferId })
        else { return }

        let offer = state.pendingIncoming.remove(at: idx)
        slotFileTransfers[slotId] = state
        syncFileTransferPublishedIfActive(slotId: slotId)

        if let rejectMsg = ProtocolCodec.fileResponse(
            transferId: offer.id,
            accepted: false,
            reason: "user_declined"
        ) {
            _ = bridges[slotId]?.sendControlJSON(rejectMsg)
        }
    }

    private func handleFileReceivedEvent(
        slotId: String,
        transferId: UInt64,
        rawPath: String,
        sizeBytes: UInt64,
        actualSha256: String
    ) {
        let sourceURL = URL(fileURLWithPath: rawPath)
        var state = slotFileTransfers[slotId] ?? SlotFileTransferState()
        guard let offered = state.acceptedIncoming.removeValue(forKey: transferId) else {
            try? FileManager.default.removeItem(at: sourceURL)
            if let errMsg = ProtocolCodec.fileProgress(
                transferId: transferId,
                bytesDone: sizeBytes,
                totalBytes: sizeBytes,
                done: true,
                error: "unexpected_file_transfer"
            ) {
                _ = bridges[slotId]?.sendControlJSON(errMsg)
            }
            return
        }

        if state.activeTransfer?.transferId == transferId {
            state.activeTransfer = nil
        }

        let normalizedActual = actualSha256.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        func failTransfer(_ wireError: String, _ uiMessage: String) {
            try? FileManager.default.removeItem(at: sourceURL)
            if let errMsg = ProtocolCodec.fileProgress(
                transferId: transferId,
                bytesDone: sizeBytes,
                totalBytes: offered.sizeBytes,
                done: true,
                error: wireError
            ) {
                _ = bridges[slotId]?.sendControlJSON(errMsg)
            }
            state.banner = ViewerFileTransferBanner(message: uiMessage, isError: true, savedURL: nil)
            slotFileTransfers[slotId] = state
            syncFileTransferPublishedIfActive(slotId: slotId)
        }

        if sizeBytes > Self.maxFileTransferBytes || (offered.sizeBytes > 0 && sizeBytes != offered.sizeBytes) {
            failTransfer("file size mismatch", VelaAppL10n.format("viewer.file.receive_size_mismatch_format", offered.filename))
            return
        }

        if !offered.sha256Hex.isEmpty && (normalizedActual.isEmpty || offered.sha256Hex != normalizedActual) {
            failTransfer("SHA-256 mismatch", VelaAppL10n.format("viewer.file.receive_sha256_mismatch_format", offered.filename))
            return
        }

        let finalURL: URL
        do {
            finalURL = try VelaP2PBridge.commitReceivedFile(
                sourceURL, filename: offered.filename, in: downloadsDirectoryURL, sizeBytes: sizeBytes
            )
        } catch {
            failTransfer("commit_failed", VelaAppL10n.format("viewer.file.save_failed_format", offered.filename, error.localizedDescription))
            return
        }

        if let doneMsg = ProtocolCodec.fileProgress(
            transferId: transferId,
            bytesDone: sizeBytes,
            totalBytes: offered.sizeBytes,
            done: true,
            error: ""
        ) {
            _ = bridges[slotId]?.sendControlJSON(doneMsg)
        }

        let sizeLabel = Self.formatFileSize(sizeBytes)
        state.banner = ViewerFileTransferBanner(
            message: VelaAppL10n.format("viewer.file.saved_downloads_format", finalURL.lastPathComponent, sizeLabel),
            isError: false,
            savedURL: finalURL
        )
        slotFileTransfers[slotId] = state
        syncFileTransferPublishedIfActive(slotId: slotId)
    }

    private func handleFileResponseControl(
        slotId: String,
        transferId: UInt64,
        accepted: Bool,
        reason: String
    ) {
        guard var state = slotFileTransfers[slotId],
              let pending = state.pendingOutgoing.removeValue(forKey: transferId)
        else { return }

        if accepted {
            if bridges[slotId]?.sendFile(transferId: transferId, filePath: pending.url.path) == true {
                state.deliveries.start(transferId, filename: pending.filename, sizeBytes: pending.sizeBytes)
                state.activeTransfer = ViewerActiveFileTransfer(
                    transferId: transferId, direction: .sending, filename: pending.filename,
                    bytesDone: 0, totalBytes: pending.sizeBytes
                )
                state.banner = nil
            } else {
                if state.activeTransfer?.transferId == transferId { state.activeTransfer = nil }
                if let failed = ProtocolCodec.fileProgress(
                    transferId: transferId, bytesDone: 0, totalBytes: pending.sizeBytes, done: true, error: "source_unavailable"
                ) {
                    bridges[slotId]?.sendControlJSON(failed)
                }
                state.banner = ViewerFileTransferBanner(
                    message: VelaAppL10n.format("viewer.file.send_open_stream_failed_format", pending.filename), isError: true, savedURL: nil
                )
            }
            slotFileTransfers[slotId] = state
            syncFileTransferPublishedIfActive(slotId: slotId)
        } else {
            if state.activeTransfer?.transferId == transferId {
                state.activeTransfer = nil
            }
            let detail = reason.trimmingCharacters(in: .whitespacesAndNewlines)
            let msg = detail.isEmpty
                ? VelaAppL10n.format("viewer.file.peer_declined_format", pending.filename)
                : VelaAppL10n.format("viewer.file.peer_declined_reason_format", pending.filename, detail)
            state.banner = ViewerFileTransferBanner(message: msg, isError: true, savedURL: nil)
            slotFileTransfers[slotId] = state
            syncFileTransferPublishedIfActive(slotId: slotId)
        }
    }

    private func handleFileProgressControl(
        slotId: String,
        transferId: UInt64,
        bytesDone: UInt64,
        totalBytes: UInt64,
        done: Bool,
        error: String
    ) {
        guard var state = slotFileTransfers[slotId] else { return }
        if let status = state.deliveries.progress(
            transferId, bytesDone: bytesDone, totalBytes: totalBytes, done: done, error: error
        ) {
            state.banner = ViewerFileTransferBanner(
                message: status.message, isError: status.isError, savedURL: nil,
                awaitingReceipt: state.deliveries.contains(transferId)
            )
            if state.activeTransfer?.transferId == transferId { state.activeTransfer = nil }
        } else if !error.isEmpty, let incoming = state.acceptedIncoming.removeValue(forKey: transferId) {
            state.banner = ViewerFileTransferBanner(
                message: VelaAppL10n.format("viewer.file.transfer_failed_format", incoming.filename, error), isError: true, savedURL: nil
            )
            if state.activeTransfer?.transferId == transferId { state.activeTransfer = nil }
        } else if !done, state.activeTransfer?.transferId == transferId,
                  state.deliveries.contains(transferId) || state.acceptedIncoming[transferId] != nil {
            state.activeTransfer?.bytesDone = bytesDone
        } else { return }
        slotFileTransfers[slotId] = state
        syncFileTransferPublishedIfActive(slotId: slotId)
    }

    func presentSendFilePanel() {
        guard isConnected, activeHostId != nil else { return }
        canvasView.releaseHeldRemoteModifiers()
        let panel = NSOpenPanel()
        panel.title = VelaAppL10n.string("viewer.file.panel_title")
        panel.prompt = VelaAppL10n.string("viewer.file.panel_prompt")
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = true
        if panel.runModal() == .OK, !panel.urls.isEmpty {
            sendLocalFiles(panel.urls)
        }
        restoreCanvasFocusIfNeeded()
    }

    func sendLocalFiles(_ urls: [URL]) {
        guard let slotId = activeHostId,
              isConnected,
              let bridge = bridges[slotId]
        else { return }

        let maxBytes = Self.maxFileTransferBytes
        for url in urls {
            let fileURL = url.standardizedFileURL
            fileTransferQueue.async { [weak self] in
                guard let self else { return }
                do {
                    let values = try fileURL.resourceValues(forKeys: [.isRegularFileKey, .isDirectoryKey, .fileSizeKey])
                    if values.isDirectory == true || values.isRegularFile == false {
                        throw NSError(
                            domain: "VelaViewerFileTransfer",
                            code: 1,
                            userInfo: [NSLocalizedDescriptionKey: VelaAppL10n.string("viewer.file.error_folders_unsupported")]
                        )
                    }
                    let attrs = try FileManager.default.attributesOfItem(atPath: fileURL.path)
                    let sizeBytes = (attrs[.size] as? NSNumber)?.uint64Value ?? 0
                    guard sizeBytes > 0 else {
                        throw NSError(
                            domain: "VelaViewerFileTransfer",
                            code: 2,
                            userInfo: [NSLocalizedDescriptionKey: VelaAppL10n.string("viewer.file.error_empty")]
                        )
                    }
                    guard sizeBytes <= maxBytes else {
                        throw NSError(
                            domain: "VelaViewerFileTransfer",
                            code: 3,
                            userInfo: [NSLocalizedDescriptionKey: VelaAppL10n.string("viewer.file.error_oversize")]
                        )
                    }
                    let sha256Hex = try VelaUpdater.sha256Hex(of: fileURL)
                    let safeName = ProtocolCodec.sanitizeFilename(fileURL.lastPathComponent)

                    DispatchQueue.main.async { [weak self] in
                        guard let self,
                              bridge === self.bridges[slotId],
                              self.sessionPool.slot(for: slotId)?.isConnected == true
                        else { return }
                        let transferId = self.nextFileTransferId
                        self.nextFileTransferId &+= 1
                        if self.nextFileTransferId == 0 {
                            self.nextFileTransferId = 1
                        }
                        var state = self.slotFileTransfers[slotId] ?? SlotFileTransferState()
                        state.pendingOutgoing[transferId] = (url: fileURL, filename: safeName, sizeBytes: sizeBytes)
                        state.activeTransfer = ViewerActiveFileTransfer(
                            transferId: transferId,
                            direction: .sending,
                            filename: safeName,
                            bytesDone: 0,
                            totalBytes: sizeBytes
                        )
                        state.banner = nil
                        self.slotFileTransfers[slotId] = state
                        self.syncFileTransferPublishedIfActive(slotId: slotId)

                        guard let offerMsg = ProtocolCodec.fileOffer(
                            transferId: transferId,
                            filename: safeName,
                            sizeBytes: sizeBytes,
                            sha256Hex: sha256Hex
                        ), bridge.sendControlJSON(offerMsg) else {
                            state.pendingOutgoing.removeValue(forKey: transferId)
                            state.activeTransfer = nil
                            state.banner = ViewerFileTransferBanner(message: VelaAppL10n.string("viewer.file.offer_send_failed"), isError: true, savedURL: nil)
                            self.slotFileTransfers[slotId] = state
                            self.syncFileTransferPublishedIfActive(slotId: slotId)
                            return
                        }
                    }
                } catch {
                    let message = error.localizedDescription
                    DispatchQueue.main.async { [weak self] in
                        guard let self, bridge === self.bridges[slotId] else { return }
                        var state = self.slotFileTransfers[slotId] ?? SlotFileTransferState()
                        state.banner = ViewerFileTransferBanner(message: message, isError: true, savedURL: nil)
                        self.slotFileTransfers[slotId] = state
                        self.syncFileTransferPublishedIfActive(slotId: slotId)
                    }
                }
            }
        }
    }

    func revealReceivedFile(_ url: URL) {
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    func dismissFileTransferBanner() {
        guard let slotId = activeHostId else { return }
        slotFileTransfers[slotId]?.banner = nil
        syncFileTransferPublishedIfActive(slotId: slotId)
    }
}

// MARK: - SwiftUI Desktop Viewer Root View

enum VelaDesktopViewerPreviewMode {
    case fullWorkspace
    case connectedToolbarOnly
    case fullScreenHudOnly
}

struct VelaDesktopViewerView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaDesktopViewerViewModel
    var previewWidthOverride: CGFloat? = nil
    var previewRenderMode: VelaDesktopViewerPreviewMode = .fullWorkspace
    @State private var measuredWorkspaceWidth: CGFloat = 1200

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    private var effectiveToolbarWidth: CGFloat {
        previewWidthOverride ?? max(640, measuredWorkspaceWidth)
    }

    private var effectiveHudWidth: CGFloat {
        if let previewWidthOverride {
            return max(640, previewWidthOverride)
        }
        return max(640, min(measuredWorkspaceWidth - 48, 1280))
    }

    private func toolbarLayoutPlan(compact: Bool) -> VelaViewerToolbarLayoutPlan {
        VelaViewerToolbarLayoutPolicy.plan(
            availableWidth: compact ? effectiveHudWidth : effectiveToolbarWidth,
            compact: compact,
            hostTabCount: max(1, model.connectedSlots.count),
            hasDisplayTarget: model.activeSlotSupportsDisplayTarget && !model.activeHostDisplays.isEmpty,
            supportsDisplayMode: !model.activeSlotSupportsDisplayTarget || model.activeDisplayTargetId == "virtual",
            hasTelemetry: !telemetrySummaryText.isEmpty,
            hasGamepadPill: model.gamepadSummary.hasAnyActivity,
            hasHdrBadge: model.isHdrPqActive
        )
    }

    var body: some View {
        switch previewRenderMode {
        case .connectedToolbarOnly:
            connectedToolbar
        case .fullScreenHudOnly:
            fullScreenFloatingHud
        case .fullWorkspace:
            ZStack(alignment: .top) {
                if model.hasAnyOpenSlot {
                    connectedWorkspace
                } else {
                    computersHubView
                }
            }
            .frame(minWidth: 920, minHeight: 600)
            .background(model.hasAnyOpenSlot ? Color.black : palette.canvasBg)
            .sheet(item: $model.renameTargetHost) { target in
                renameHostSheet(target: target)
            }
            .sheet(isPresented: $model.showAddHostSheet) {
                addHostSheet
            }
            .sheet(isPresented: $model.showCustomResolutionSheet, onDismiss: {
                model.restoreCanvasFocusIfNeeded()
            }) {
                customResolutionSheet
            }
        }
    }

    // MARK: - Connected Remote Workspace

    private var connectedWorkspace: some View {
        VStack(spacing: 0) {
            if !model.isFullScreen {
                connectedToolbar
                VelaHairline()
            }

            ZStack {
                Color.black
                VelaViewerCanvasRepresentable(canvasView: model.canvasView)

                if model.isConnecting && !model.isConnected {
                    VStack(spacing: 12) {
                        ProgressView()
                            .controlSize(.regular)
                        Text(VelaAppL10n.format("viewer.overlay.connecting_format", model.activeHostName.isEmpty ? VelaAppL10n.string("common.remote_computer") : model.activeHostName))
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                        Text(model.statusText)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.white.opacity(0.75))
                        if let activeId = model.activeHostId {
                            Button(VelaAppL10n.string("viewer.overlay.cancel_connect")) {
                                model.cancelConnectingSlot(activeId)
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(Color(hex: 0xFF8A80))
                            .padding(.horizontal, 12)
                            .padding(.vertical, 5)
                            .background(Color(hex: 0xEA6A60, opacity: 0.22), in: Capsule())
                        }
                    }
                    .padding(20)
                    .background(Color(hex: 0x161618, opacity: 0.88), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.14), lineWidth: 1)
                    )
                } else if model.isActiveSlotFailed, let failureMsg = model.activeFailureMessage, let activeId = model.activeHostId {
                    VStack(spacing: 12) {
                        Image(systemName: "wifi.exclamationmark")
                            .font(.system(size: 22, weight: .semibold))
                            .foregroundStyle(palette.amber)
                        Text(VelaAppL10n.format("viewer.overlay.failed_format", model.activeHostName.isEmpty ? VelaAppL10n.string("common.remote_computer") : model.activeHostName))
                            .font(.system(size: 13.5, weight: .bold))
                            .foregroundStyle(.white)
                        Text(failureMsg)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.white.opacity(0.78))
                            .multilineTextAlignment(.center)
                            .frame(maxWidth: 360)
                        HStack(spacing: 10) {
                            Button {
                                model.retrySlot(activeId)
                            } label: {
                                HStack(spacing: 5) {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11, weight: .semibold))
                                    Text(VelaAppL10n.string("viewer.overlay.retry_connect"))
                                        .font(.system(size: 12, weight: .semibold))
                                }
                                .foregroundStyle(palette.primaryCtaInk)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 6)
                                .background(palette.primaryCtaFill, in: Capsule())
                            }
                            .buttonStyle(.plain)

                            Button {
                                model.disconnectSlot(activeId)
                            } label: {
                                Text(model.connectedSlots.count > 1 ? VelaAppL10n.string("viewer.overlay.close_tab") : VelaAppL10n.string("viewer.overlay.back_to_hosts"))
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.88))
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 6)
                                    .background(Color.white.opacity(0.14), in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                        .padding(.top, 2)
                    }
                    .padding(22)
                    .background(Color(hex: 0x161618, opacity: 0.90), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.16), lineWidth: 1)
                    )
                }

                if model.isDragHoveringFiles && model.isConnected {
                    ZStack {
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(
                                palette.accent,
                                style: StrokeStyle(lineWidth: 2.5, dash: [8, 6])
                            )
                            .background(
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .fill(palette.accent.opacity(0.12))
                            )
                            .padding(14)

                        HStack(spacing: 10) {
                            Image(systemName: "arrow.up.doc.fill")
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(palette.accent)
                            Text(VelaAppL10n.format("viewer.file.drop_hint_format", model.activeHostName.isEmpty ? VelaAppL10n.string("viewer.file.remote_computer_fallback") : model.activeHostName))
                                .font(.system(size: 13.5, weight: .semibold))
                                .foregroundStyle(.white)
                        }
                        .padding(.horizontal, 18)
                        .padding(.vertical, 10)
                        .background(Color(hex: 0x161618, opacity: 0.90), in: Capsule())
                        .overlay(Capsule().strokeBorder(palette.accent.opacity(0.6), lineWidth: 1))
                    }
                    .allowsHitTesting(false)
                }

                VStack(spacing: 8) {
                    Spacer()
                    if let offer = model.pendingIncomingFileOffer {
                        incomingFileOfferOverlay(offer)
                    } else if let activeXfer = model.activeFileTransfer {
                        activeFileTransferOverlay(activeXfer)
                    } else if let banner = model.fileTransferBanner {
                        fileTransferBannerOverlay(banner)
                    }
                    if let notice = model.focusNoticeText {
                        HStack(spacing: 10) {
                            Image(systemName: "hand.raised.fill")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.amber)
                            Text(notice)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.white)
                            Button(VelaAppL10n.string("viewer.overlay.borrow_focus")) {
                                model.confirmFocusBorrow()
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.primaryCtaInk)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(palette.primaryCtaFill, in: Capsule())
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(.ultraThinMaterial, in: Capsule())
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
                        .padding(.bottom, 18)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                    } else if let conflict = model.gamepadSummary.conflicts.first {
                        HStack(spacing: 10) {
                            Image(systemName: "gamecontroller.fill")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.amber)
                            Text(conflict.userMessage)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.white)
                                .lineLimit(2)
                            Button(VelaAppL10n.string("viewer.overlay.retry_claim")) {
                                model.retryConflictedGamepads()
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.primaryCtaInk)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(palette.primaryCtaFill, in: Capsule())
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(.ultraThinMaterial, in: Capsule())
                        .overlay(Capsule().strokeBorder(palette.amber.opacity(0.45), lineWidth: 1))
                        .padding(.bottom, 16)
                    } else if let gpWarn = model.activeGamepadWarningMessage {
                        HStack(spacing: 9) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.amber)
                            Text(gpWarn)
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(.white.opacity(0.95))
                                .lineLimit(2)
                            Button(VelaAppL10n.string("viewer.overlay.redetect")) {
                                model.retryRemoteGamepadAttach()
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.primaryCtaInk)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3.5)
                            .background(palette.primaryCtaFill, in: Capsule())
                            Button {
                                model.dismissGamepadWarning()
                            } label: {
                                Image(systemName: "xmark")
                                    .font(.system(size: 10, weight: .bold))
                                    .foregroundStyle(.white.opacity(0.75))
                                    .padding(4)
                            }
                            .buttonStyle(.plain)
                        }
                        .padding(.horizontal, 13)
                        .padding(.vertical, 7)
                        .background(.ultraThinMaterial, in: Capsule())
                        .overlay(Capsule().strokeBorder(palette.amber.opacity(0.4), lineWidth: 1))
                        .padding(.bottom, 16)
                    } else {
                        let unlockState = model.unlockBarState
                        switch unlockState.mode {
                        case .hidden:
                            EmptyView()

                        case .securePromptBadge:
                            HStack(spacing: 6) {
                                Image(systemName: "lock.shield.fill")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(palette.accent)
                                Text(unlockState.titleText)
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.92))
                            }
                            .padding(.horizontal, 11)
                            .padding(.vertical, 5)
                            .background(.ultraThinMaterial, in: Capsule())
                            .overlay(Capsule().strokeBorder(palette.accent.opacity(0.35), lineWidth: 1))
                            .padding(.bottom, 14)

                        case .transitioningBanner:
                            HStack(spacing: 7) {
                                ProgressView()
                                    .controlSize(.small)
                                Text(unlockState.titleText)
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.92))
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(.ultraThinMaterial, in: Capsule())
                            .padding(.bottom, 14)

                        case .accessDeniedHint:
                            VStack(spacing: 5) {
                                HStack(spacing: 7) {
                                    Image(systemName: "lock.trianglebadge.exclamationmark.fill")
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .foregroundStyle(palette.amber)
                                    Text(unlockState.titleText)
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .foregroundStyle(.white.opacity(0.95))
                                    if unlockState.showCtrlAltDelButton {
                                        Button("Ctrl+Alt+Del") {
                                            model.sendRemoteCtrlAltDel()
                                        }
                                        .buttonStyle(.plain)
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(palette.primaryCtaInk)
                                        .padding(.horizontal, 9)
                                        .padding(.vertical, 3.5)
                                        .background(palette.primaryCtaFill, in: Capsule())
                                    }
                                }
                                if let hint = unlockState.actionHintText {
                                    Text(hint)
                                        .font(.system(size: 11, weight: .regular))
                                        .foregroundStyle(.white.opacity(0.80))
                                }
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(palette.amber.opacity(0.4), lineWidth: 1))
                            .padding(.bottom, 14)

                        case .unlockForm:
                            VStack(spacing: 6) {
                                HStack(spacing: 8) {
                                    Image(systemName: "lock.fill")
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .foregroundStyle(palette.accent)
                                    Text(unlockState.titleText)
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .foregroundStyle(.white.opacity(0.95))
                                    if unlockState.showUsernameField {
                                        TextField(VelaAppL10n.string("viewer.unlock.username_placeholder"), text: $model.unlockForm.username)
                                            .textFieldStyle(.plain)
                                            .font(.system(size: 11.5))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 8)
                                            .padding(.vertical, 4)
                                            .frame(width: 110)
                                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    }
                                    SecureField(VelaAppL10n.string("viewer.unlock.password_placeholder"), text: $model.unlockForm.password)
                                        .textFieldStyle(.plain)
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 4)
                                        .frame(width: 165)
                                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                        .onSubmit {
                                            model.submitRemoteUnlock()
                                        }
                                    Button {
                                        model.submitRemoteUnlock()
                                    } label: {
                                        if model.unlockForm.isSubmitting {
                                            ProgressView()
                                                .controlSize(.small)
                                                .frame(width: 36, height: 16)
                                        } else {
                                            Text(VelaAppL10n.string("viewer.unlock.button"))
                                                .font(.system(size: 11.5, weight: .semibold))
                                                .foregroundStyle(palette.primaryCtaInk)
                                                .padding(.horizontal, 10)
                                                .padding(.vertical, 4)
                                                .background(palette.primaryCtaFill, in: Capsule())
                                        }
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(model.unlockForm.isSubmitting)
                                    if unlockState.showCtrlAltDelButton {
                                        Button("Ctrl+Alt+Del") {
                                            model.sendRemoteCtrlAltDel()
                                        }
                                        .buttonStyle(.plain)
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(.white.opacity(0.92))
                                        .padding(.horizontal, 9)
                                        .padding(.vertical, 4)
                                        .background(Color.white.opacity(0.14), in: Capsule())
                                    }
                                }
                                if let status = model.unlockForm.statusMessage, !status.isEmpty {
                                    Text(status)
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(model.unlockForm.statusIsError ? palette.amber : .white.opacity(0.82))
                                }
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
                            .padding(.bottom, 14)
                        }
                    }
                }
            }
            .overlay(alignment: .top) {
                if model.isFullScreen && model.showFullScreenHud {
                    fullScreenFloatingHud
                        .padding(.top, 12)
                        .onHover { hovering in
                            model.handleFullScreenHudHover(hovering)
                        }
                        .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(
            GeometryReader { proxy in
                Color.clear
                    .onAppear {
                        if proxy.size.width > 0 {
                            measuredWorkspaceWidth = proxy.size.width
                        }
                    }
                    .onChange(of: proxy.size.width) { _, newWidth in
                        if newWidth > 0 {
                            measuredWorkspaceWidth = newWidth
                        }
                    }
            }
        )
    }

    fileprivate var connectedToolbar: some View {
        let plan = toolbarLayoutPlan(compact: false)
        return HStack(spacing: 8) {
            VelaEmblemView(size: 20)

            connectedHostTabStrip(compact: false)

            if plan.showInlineTelemetry {
                VelaStatusPill(text: telemetrySummaryText, tone: .accent)
            }

            if model.isHdrPqActive {
                hdrBadgePill(compact: false)
            }

            if model.gamepadSummary.hasAnyActivity {
                gamepadToolbarPill(compact: false)
            }

            Spacer(minLength: 8)

            if model.activeSlotSupportsDisplayTarget && !model.activeHostDisplays.isEmpty {
                displayTargetMenu(compact: false)
            }
            if plan.isInline(.displayMode) {
                displayModeMenu(compact: false)
            }
            if plan.isInline(.refreshRate) {
                refreshRateMenu(compact: false)
            }

            toolbarIconButton(
                icon: model.audioEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                active: model.audioEnabled,
                help: model.audioEnabled ? VelaAppL10n.string("viewer.toolbar.mute_audio") : VelaAppL10n.string("viewer.toolbar.unmute_audio")
            ) {
                model.toggleAudio()
            }

            if plan.isInline(.clipboard) {
                toolbarIconButton(
                    icon: "doc.on.clipboard",
                    active: model.clipboardSyncEnabled,
                    help: model.clipboardSyncEnabled ? VelaAppL10n.string("viewer.toolbar.clipboard_on") : VelaAppL10n.string("viewer.toolbar.clipboard_off")
                ) {
                    model.toggleClipboardSync()
                }
            }

            if plan.isInline(.rawMouse) {
                toolbarIconButton(
                    icon: "scope",
                    active: model.isRawMouseModeEnabled,
                    help: model.isRawMouseModeEnabled ? VelaAppL10n.string("viewer.toolbar.raw_mouse_off") : VelaAppL10n.string("viewer.toolbar.raw_mouse_on")
                ) {
                    model.toggleRawMouseMode()
                }
            }

            if plan.isInline(.sendFile) {
                toolbarIconButton(
                    icon: "arrow.up.doc",
                    active: model.activeFileTransfer != nil || model.pendingIncomingFileOffer != nil,
                    help: VelaAppL10n.string("viewer.file.toolbar_send_help")
                ) {
                    model.presentSendFilePanel()
                }
            }

            toolbarIconButton(
                icon: "arrow.up.left.and.arrow.down.right",
                active: false,
                help: VelaAppL10n.string("viewer.toolbar.enter_fullscreen")
            ) {
                model.onRequestToggleFullScreen?()
            }

            viewerMoreMenu(compact: false, plan: plan)

            Button {
                if let activeId = model.activeHostId {
                    if model.isConnecting && !model.isConnected {
                        model.cancelConnectingSlot(activeId)
                    } else {
                        model.disconnectSlot(activeId)
                    }
                } else {
                    model.disconnect()
                }
            } label: {
                Text(model.isConnecting && !model.isConnected ? VelaAppL10n.string("common.cancel") : (model.isActiveSlotFailed ? VelaAppL10n.string("common.close") : VelaAppL10n.string("common.disconnect")))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.red)
                    .padding(.horizontal, 11)
                    .padding(.vertical, 5)
                    .background(palette.redSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(palette.sidebarBg)
    }

    @ViewBuilder
    private func incomingFileOfferOverlay(_ offer: ViewerIncomingFileOffer) -> some View {
        HStack(spacing: 12) {
            Image(systemName: "arrow.down.doc.fill")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(palette.accent)
            VStack(alignment: .leading, spacing: 2) {
                Text(VelaAppL10n.string("viewer.file.incoming_offer_title"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.white.opacity(0.75))
                Text("\(offer.filename) · \(VelaDesktopViewerViewModel.formatFileSize(offer.sizeBytes))")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
            }
            Button(VelaAppL10n.string("viewer.file.decline")) {
                model.declineIncomingFileOffer(offer.id)
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .semibold))
            .foregroundStyle(.white.opacity(0.88))
            .padding(.horizontal, 11)
            .padding(.vertical, 5)
            .background(Color.white.opacity(0.14), in: Capsule())

            Button(VelaAppL10n.string("viewer.file.accept")) {
                model.acceptIncomingFileOffer(offer.id)
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .semibold))
            .foregroundStyle(palette.primaryCtaInk)
            .padding(.horizontal, 12)
            .padding(.vertical, 5)
            .background(palette.primaryCtaFill, in: Capsule())
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color(hex: 0x161618, opacity: 0.92), in: Capsule())
        .overlay(Capsule().strokeBorder(palette.accent.opacity(0.45), lineWidth: 1))
        .shadow(color: .black.opacity(0.45), radius: 12, y: 4)
        .padding(.bottom, 16)
        .transition(.move(edge: .bottom).combined(with: .opacity))
    }

    @ViewBuilder
    private func activeFileTransferOverlay(_ active: ViewerActiveFileTransfer) -> some View {
        let fraction = active.totalBytes > 0
            ? min(1.0, Double(active.bytesDone) / Double(active.totalBytes))
            : 0.0
        let pct = Int((fraction * 100.0).rounded())
        let verb = active.direction == .sending ? VelaAppL10n.string("viewer.file.sending_verb") : VelaAppL10n.string("viewer.file.receiving_verb")
        HStack(spacing: 12) {
            Image(systemName: active.direction == .sending ? "arrow.up.circle.fill" : "arrow.down.circle.fill")
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(palette.accent)
            VStack(alignment: .leading, spacing: 4) {
                Text(VelaAppL10n.format(
                    "viewer.file.active_progress_format",
                    verb,
                    active.filename,
                    pct,
                    VelaDesktopViewerViewModel.formatFileSize(active.bytesDone),
                    VelaDesktopViewerViewModel.formatFileSize(active.totalBytes)
                ))
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                ProgressView(value: fraction, total: 1.0)
                    .progressViewStyle(.linear)
                    .tint(palette.accent)
                    .frame(width: 220)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 9)
        .background(Color(hex: 0x161618, opacity: 0.90), in: Capsule())
        .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
        .shadow(color: .black.opacity(0.4), radius: 10, y: 4)
        .padding(.bottom, 16)
    }

    @ViewBuilder
    private func fileTransferBannerOverlay(_ banner: ViewerFileTransferBanner) -> some View {
        let tint = banner.isError ? palette.red : (banner.awaitingReceipt ? palette.amber : Color(hex: 0x5CE6A0))
        let icon = banner.isError ? "exclamationmark.triangle.fill" : (banner.awaitingReceipt ? "clock" : "checkmark.circle.fill")
        HStack(spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 12.5, weight: .semibold))
                .foregroundStyle(tint)
            Text(banner.message)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.white)
                .lineLimit(2)
            if let savedURL = banner.savedURL {
                Button(VelaAppL10n.string("viewer.file.reveal_in_finder")) {
                    model.revealReceivedFile(savedURL)
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(palette.primaryCtaInk)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(palette.primaryCtaFill, in: Capsule())
            }
            Button {
                model.dismissFileTransferBanner()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white.opacity(0.7))
                    .frame(width: 20, height: 20)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Color(hex: 0x161618, opacity: 0.90), in: Capsule())
        .overlay(
            Capsule().strokeBorder(
                tint.opacity(0.45),
                lineWidth: 1
            )
        )
        .shadow(color: .black.opacity(0.4), radius: 10, y: 4)
        .padding(.bottom, 16)
    }

    private var fullScreenFloatingHud: some View {
        let plan = toolbarLayoutPlan(compact: true)
        return HStack(spacing: 8) {
            VelaEmblemView(size: 18)

            connectedHostTabStrip(compact: true)

            if plan.showInlineTelemetry {
                Text(telemetrySummaryText)
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(Color(hex: 0x7AF0FA))
            }

            if model.isHdrPqActive {
                hdrBadgePill(compact: true)
            }

            if model.gamepadSummary.hasAnyActivity {
                gamepadToolbarPill(compact: true)
            }

            Divider()
                .frame(height: 14)
                .overlay(Color.white.opacity(0.2))

            if model.activeSlotSupportsDisplayTarget && !model.activeHostDisplays.isEmpty {
                displayTargetMenu(compact: true)
            }
            if plan.isInline(.displayMode) {
                displayModeMenu(compact: true)
            }
            if plan.isInline(.refreshRate) {
                refreshRateMenu(compact: true)
            }

            compactHudIconButton(
                icon: model.audioEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                active: model.audioEnabled,
                help: model.audioEnabled ? VelaAppL10n.string("viewer.toolbar.mute_audio") : VelaAppL10n.string("viewer.toolbar.unmute_audio")
            ) {
                model.toggleAudio()
            }

            if plan.isInline(.clipboard) {
                compactHudIconButton(
                    icon: "doc.on.clipboard",
                    active: model.clipboardSyncEnabled,
                    help: model.clipboardSyncEnabled ? VelaAppL10n.string("viewer.toolbar.clipboard_on") : VelaAppL10n.string("viewer.toolbar.clipboard_off")
                ) {
                    model.toggleClipboardSync()
                }
            }

            if plan.isInline(.rawMouse) {
                compactHudIconButton(
                    icon: "scope",
                    active: model.isRawMouseModeEnabled,
                    help: model.isRawMouseModeEnabled ? VelaAppL10n.string("viewer.toolbar.raw_mouse_off") : VelaAppL10n.string("viewer.toolbar.raw_mouse_on")
                ) {
                    model.toggleRawMouseMode()
                }
            }

            if plan.isInline(.sendFile) {
                compactHudIconButton(
                    icon: "arrow.up.doc",
                    active: model.activeFileTransfer != nil || model.pendingIncomingFileOffer != nil,
                    help: VelaAppL10n.string("viewer.file.toolbar_send_short_help")
                ) {
                    model.presentSendFilePanel()
                }
            }

            Button {
                model.canvasView.releaseHeldRemoteModifiers()
                model.onRequestToggleFullScreen?()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.down.right.and.arrow.up.left")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text(VelaAppL10n.string("viewer.toolbar.exit_fullscreen"))
                        .font(.system(size: 11, weight: .semibold))
                }
                .foregroundStyle(.white)
                .padding(.horizontal, 9)
                .padding(.vertical, 4)
                .background(Color.white.opacity(0.14), in: Capsule())
            }
            .buttonStyle(.plain)
            .help(VelaAppL10n.string("viewer.toolbar.exit_fullscreen_help"))

            viewerMoreMenu(compact: true, plan: plan)

            Button {
                if let activeId = model.activeHostId {
                    if model.isConnecting && !model.isConnected {
                        model.cancelConnectingSlot(activeId)
                    } else {
                        model.disconnectSlot(activeId)
                    }
                } else {
                    model.disconnect()
                }
            } label: {
                Text(model.isConnecting && !model.isConnected ? VelaAppL10n.string("common.cancel") : (model.isActiveSlotFailed ? VelaAppL10n.string("common.close") : VelaAppL10n.string("common.disconnect")))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Color(hex: 0xFF8A80))
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4)
                    .background(Color(hex: 0xEA6A60, opacity: 0.22), in: Capsule())
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 7)
        .background(Color(hex: 0x161618, opacity: 0.88), in: Capsule(style: .continuous))
        .overlay(Capsule(style: .continuous).strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
        .shadow(color: .black.opacity(0.45), radius: 14, y: 6)
        .environment(\.colorScheme, .dark)
    }

    private func gamepadToolbarPill(compact: Bool) -> some View {
        let attached = model.gamepadSummary.attachedSlots
        let conflicts = model.gamepadSummary.conflicts
        let hasWarning = !conflicts.isEmpty || !model.activeGamepadDriverReady || model.activeGamepadWarningMessage != nil
        let isMacTarget = model.activeHostOs.lowercased() == "macos"

        let labelText: String
        if let first = attached.first {
            labelText = attached.count > 1 ? VelaAppL10n.format("viewer.gamepad.count_format", attached.count) : first.device.name
        } else if let conflict = conflicts.first {
            labelText = conflict.ownerAppName.isEmpty ? VelaAppL10n.string("viewer.gamepad.occupied") : VelaAppL10n.format("viewer.gamepad.occupied_by_format", conflict.ownerAppName)
        } else {
            labelText = VelaAppL10n.string("viewer.gamepad.label")
        }

        let helpText: String = {
            if let conflict = conflicts.first {
                return VelaAppL10n.format("viewer.gamepad.conflict_retry_format", conflict.userMessage)
            }
            if isMacTarget {
                return VelaAppL10n.string("viewer.gamepad.windows_only_hint")
            }
            let lines = attached.map { item -> String in
                let via = item.device.transport == .usbGip ? VelaAppL10n.string("viewer.gamepad.transport_usb") : VelaAppL10n.string("viewer.gamepad.transport_system")
                let target = item.device.targetKind == .dualShock4 ? "DualShock 4" : "Xbox 360"
                let rumble = item.device.supportsRumble ? VelaAppL10n.string("viewer.gamepad.rumble_supported") : VelaAppL10n.string("viewer.gamepad.rumble_none")
                return "P\(item.slot + 1): \(item.device.name) · \(via) → \(target) (\(rumble))"
            }
            return lines.joined(separator: "\n")
        }()

        let tint: Color = hasWarning ? palette.amber : (isMacTarget ? (compact ? Color.white.opacity(0.82) : palette.inkSecondary) : palette.green)
        let bg: Color = hasWarning ? palette.amberSoft : (isMacTarget ? Color.white.opacity(0.10) : palette.greenSoft)

        return Button {
            if !conflicts.isEmpty || !model.activeGamepadDriverReady || model.activeGamepadWarningMessage != nil {
                model.retryRemoteGamepadAttach()
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "gamecontroller.fill")
                    .font(.system(size: compact ? 10 : 10.5, weight: .semibold))
                Text(labelText)
                    .font(.system(size: compact ? 10.5 : 11, weight: .semibold))
                    .lineLimit(1)
            }
            .foregroundStyle(tint)
            .padding(.horizontal, compact ? 7 : 8)
            .padding(.vertical, compact ? 3 : 4)
            .background(bg, in: Capsule())
        }
        .buttonStyle(.plain)
        .help(helpText)
    }

    private func hdrBadgePill(compact: Bool) -> some View {
        HStack(spacing: 3.5) {
            Image(systemName: "sun.max.fill")
                .font(.system(size: compact ? 8.5 : 9, weight: .semibold))
            Text("HDR10")
                .font(.system(size: compact ? 9.5 : 10, weight: .bold, design: .monospaced))
                .tracking(0.4)
        }
        .foregroundStyle(palette.amber)
        .padding(.horizontal, compact ? 6.5 : 7.5)
        .padding(.vertical, compact ? 2.5 : 3)
        .background(palette.amberSoft, in: Capsule(style: .continuous))
        .overlay(
            Capsule(style: .continuous)
                .strokeBorder(palette.amber.opacity(compact ? 0.34 : 0.28), lineWidth: 0.75)
        )
        .help(
            model.screenSupportsEdr
                ? VelaAppL10n.string("viewer.hdr.help_edr_enabled")
                : VelaAppL10n.string("viewer.hdr.help_sdr_tonemap")
        )
        .accessibilityLabel("HDR10")
        .accessibilityIdentifier("vela.viewer.hdr10Badge")
    }

    private func connectedHostTabStrip(compact: Bool) -> some View {
        let showShortcutBadge = model.connectedSlots.count > 1
        return HStack(spacing: 5) {
            ForEach(Array(model.connectedSlots.enumerated()), id: \.element.id) { index, slot in
                connectedHostTabPill(
                    slot: slot,
                    index: index,
                    showShortcutBadge: showShortcutBadge,
                    compact: compact
                )
            }
            if model.canAddMoreHosts {
                Button {
                    model.showAddHostSheet = true
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 10.5, weight: .bold))
                        .foregroundStyle(compact ? Color.white.opacity(0.85) : palette.inkSecondary)
                        .frame(width: 24, height: 24)
                        .background(
                            compact ? Color.white.opacity(0.12) : palette.wellBg,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                        )
                }
                .buttonStyle(.plain)
                .help(VelaAppL10n.format("viewer.tabs.add_host_help_format", VelaViewerSessionPool.maxConcurrentHosts))
            }
        }
    }

    private func connectedHostTabPill(
        slot: VelaViewerHostSlotState,
        index: Int,
        showShortcutBadge: Bool,
        compact: Bool
    ) -> some View {
        let isActive = (slot.id == model.activeHostId)
        let dotColor: Color = {
            if slot.isFailed { return compact ? Color(hex: 0xFF7A7A) : palette.red }
            if slot.isConnecting { return compact ? Color(hex: 0xF2B645) : palette.amber }
            if isActive { return compact ? Color(hex: 0x3FB950) : palette.green }
            return Color(hex: 0x3B82F6)
        }()
        let titleText = slot.hostName.isEmpty ? VelaAppL10n.string("common.remote_desktop") : slot.hostName
        let textColor: Color = {
            if compact { return isActive ? .white : Color.white.opacity(0.84) }
            return isActive ? palette.inkPrimary : palette.inkSecondary
        }()
        let shortcutHintColor: Color = {
            if compact { return isActive ? Color.white.opacity(0.92) : Color.white.opacity(0.82) }
            return palette.inkSecondary
        }()
        let fillColor: Color = {
            if compact {
                return isActive ? Color.white.opacity(0.20) : Color.white.opacity(0.08)
            }
            return isActive ? palette.cardBg : palette.wellBg
        }()
        let borderColor: Color = {
            if isActive {
                return compact ? Color.white.opacity(0.32) : palette.accent.opacity(0.55)
            }
            return compact ? Color.clear : palette.wellBorder
        }()

        return HStack(spacing: 5) {
            Button {
                model.switchToSlot(slot.id)
            } label: {
                HStack(spacing: 5) {
                    Circle()
                        .fill(dotColor)
                        .frame(width: 6.5, height: 6.5)
                    Image(systemName: hostOsIcon(slot.hostOs))
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(isActive ? (compact ? Color(hex: 0x7AF0FA) : palette.accent) : textColor)
                    Text(titleText)
                        .font(.system(size: 11.5, weight: isActive ? .semibold : .medium))
                        .foregroundStyle(textColor)
                        .lineLimit(1)
                    if showShortcutBadge && index < 4 {
                        Text("⌘\(index + 1)")
                            .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                            .foregroundStyle(shortcutHintColor)
                    }
                }
            }
            .buttonStyle(.plain)

            Button {
                if slot.isConnecting {
                    model.cancelConnectingSlot(slot.id)
                } else {
                    model.disconnectSlot(slot.id)
                }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 8.5, weight: .bold))
                    .foregroundStyle(textColor.opacity(0.7))
                    .frame(width: 15, height: 15)
            }
            .buttonStyle(.plain)
            .help(slot.isConnecting ? VelaAppL10n.format("viewer.tabs.cancel_host_format", titleText) : VelaAppL10n.format("viewer.tabs.disconnect_host_format", titleText))
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(fillColor, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .strokeBorder(borderColor, lineWidth: 1)
        )
    }

    private func displayTargetMenu(compact: Bool) -> some View {
        let activeDisplay = model.activeHostDisplays.first { $0.id == model.activeDisplayTargetId }
        let useShortLabel = compact && !toolbarLayoutPlan(compact: true).overflowSecondary.isEmpty
        let badgeText: String = {
            guard let activeDisplay else {
                if model.activeDisplayTargetId == "virtual" {
                    return useShortLabel
                        ? VelaAppL10n.string("common.virtual_display_short")
                        : VelaAppL10n.string("common.virtual_display")
                }
                return VelaAppL10n.string("common.physical_primary_display")
            }
            if activeDisplay.isVirtual {
                return useShortLabel
                    ? VelaAppL10n.string("common.virtual_display_short")
                    : VelaAppL10n.string("common.virtual_display")
            }
            if activeDisplay.isPrimary { return VelaAppL10n.string("common.physical_primary_display") }
            return activeDisplay.name
        }()

        return Menu {
            ForEach(model.activeHostDisplays) { display in
                let displayTitle = displayTargetMenuLabel(display)
                Button {
                    model.selectDisplayTarget(display.id)
                } label: {
                    if display.id == model.activeDisplayTargetId {
                        Label(displayTitle, systemImage: "checkmark")
                    } else {
                        Text(displayTitle)
                    }
                }
                .disabled(display.isVirtual && !model.activeHostVirtualSupported)
            }
            if !model.activeHostVirtualSupported && !model.activeHostDisplays.contains(where: \.isVirtual) {
                Divider()
                Text(VelaAppL10n.string("viewer.display.virtual_driver_needed"))
                    .foregroundStyle(.secondary)
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: model.activeDisplayTargetId == "virtual" ? "rectangle.badge.plus" : "macdisplay")
                    .font(.system(size: 10.5, weight: .semibold))
                Text(badgeText)
                    .font(.system(size: 11, weight: .semibold))
                    .lineLimit(1)
                Image(systemName: "chevron.down")
                    .font(.system(size: 8.5, weight: .bold))
                    .opacity(0.8)
            }
            .foregroundStyle(compact ? Color.white : palette.inkPrimary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(
                compact ? Color.white.opacity(0.18) : palette.accentSoft,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(
                        compact ? Color.white.opacity(0.24) : palette.accent.opacity(0.22),
                        lineWidth: 1
                    )
            )
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .help(VelaAppL10n.string("viewer.display.switch_help"))
    }

    private func displayTargetMenuLabel(_ display: VelaHostDisplayInfo) -> String {
        let baseName: String
        if display.isVirtual {
            baseName = VelaAppL10n.string("common.virtual_display")
        } else if display.isPrimary {
            baseName = VelaAppL10n.format("viewer.display.primary_named_format", display.name)
        } else {
            baseName = display.name
        }
        if display.width > 0 && display.height > 0 {
            return "\(baseName) (\(display.width)×\(display.height))"
        }
        return baseName
    }

    private var telemetrySummaryText: String {
        var parts: [String] = []
        if model.liveFps > 0 {
            parts.append("\(model.liveFps) FPS")
        }
        if let rtt = model.liveRttMs {
            parts.append("\(rtt) ms")
        }
        if !model.remoteResolutionText.isEmpty {
            parts.append(model.remoteResolutionText)
        }
        return parts.joined(separator: " · ")
    }

    private func displayModeMenu(compact: Bool) -> some View {
        let badge = model.displayMode.shortBadge(customResolution: model.customDisplayResolution)
        let customTitle = model.displayMode == .custom
            ? VelaAppL10n.format("viewer.display.custom_resolution_menu_selected_format", model.customDisplayResolution.badgeText)
            : VelaAppL10n.string("viewer.display.custom_resolution_menu")
        return Menu {
            Section(VelaAppL10n.string("viewer.display.section_adaptive")) {
                ForEach(VelaViewerDisplayMode.adaptiveModes, id: \.self) { mode in
                    Button {
                        model.setDisplayMode(mode)
                    } label: {
                        if mode == model.displayMode {
                            Label(mode.label, systemImage: "checkmark")
                        } else {
                            Text(mode.label)
                        }
                    }
                }
            }
            Section(VelaAppL10n.string("viewer.display.section_fixed_presets")) {
                ForEach(VelaViewerDisplayMode.fixedPresetModes, id: \.self) { mode in
                    Button {
                        model.setDisplayMode(mode)
                    } label: {
                        if mode == model.displayMode {
                            Label(mode.label, systemImage: "checkmark")
                        } else {
                            Text(mode.label)
                        }
                    }
                }
            }
            Divider()
            Button {
                model.presentCustomResolutionEditor()
            } label: {
                if model.displayMode == .custom {
                    Label(customTitle, systemImage: "checkmark")
                } else {
                    Text(customTitle)
                }
            }
            Divider()
            Button(VelaAppL10n.string("viewer.display.fit_window_now")) {
                model.applyCurrentDisplayTargetToRemote(force: true)
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "display")
                    .font(.system(size: 10.5, weight: .semibold))
                Text(badge)
                    .font(.system(size: 11, weight: .semibold))
                    .lineLimit(1)
                Image(systemName: "chevron.down")
                    .font(.system(size: 8.5, weight: .bold))
                    .opacity(0.8)
            }
            .foregroundStyle(compact ? Color.white : palette.inkSecondary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(
                compact ? Color.white.opacity(0.18) : palette.wellBg,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(
                        compact ? Color.white.opacity(0.24) : palette.wellBorder,
                        lineWidth: 1
                    )
            )
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .help(VelaAppL10n.string("viewer.display.resolution_help"))
    }

    private func refreshRateMenu(compact: Bool) -> some View {
        let autoHz = model.effectiveTargetRefreshHz()
        let label: String = {
            if model.preferredRefreshHz == 0 {
                return compact ? "\(autoHz)Hz" : VelaAppL10n.format("viewer.fps.auto_format", autoHz)
            }
            return "\(model.preferredRefreshHz)Hz"
        }()
        return Menu {
            Button {
                model.setPreferredRefreshHz(0)
            } label: {
                if model.preferredRefreshHz == 0 {
                    Label(VelaAppL10n.string("viewer.fps.auto_option"), systemImage: "checkmark")
                } else {
                    Text(VelaAppL10n.string("viewer.fps.auto_option"))
                }
            }
            Button {
                model.setPreferredRefreshHz(60)
            } label: {
                if model.preferredRefreshHz == 60 {
                    Label(VelaAppL10n.string("viewer.fps.60_option"), systemImage: "checkmark")
                } else {
                    Text(VelaAppL10n.string("viewer.fps.60_option"))
                }
            }
            Button {
                model.setPreferredRefreshHz(120)
            } label: {
                if model.preferredRefreshHz == 120 {
                    Label(VelaAppL10n.string("viewer.fps.120_option"), systemImage: "checkmark")
                } else {
                    Text(VelaAppL10n.string("viewer.fps.120_option"))
                }
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "bolt.fill")
                    .font(.system(size: 9.5, weight: .semibold))
                Text(label)
                    .font(.system(size: 11, weight: .semibold))
                    .lineLimit(1)
                Image(systemName: "chevron.down")
                    .font(.system(size: 8.5, weight: .bold))
                    .opacity(0.8)
            }
            .foregroundStyle(compact ? Color.white : palette.inkSecondary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(
                compact ? Color.white.opacity(0.18) : palette.wellBg,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(
                        compact ? Color.white.opacity(0.24) : palette.wellBorder,
                        lineWidth: 1
                    )
            )
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .help(VelaAppL10n.string("viewer.fps.help"))
    }

    private func toolbarIconButton(
        icon: String,
        active: Bool,
        help: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(active ? palette.accent : palette.inkSecondary)
                .frame(width: 26, height: 26)
                .background(
                    active ? palette.accentSoft : palette.wellBg,
                    in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                )
        }
        .buttonStyle(.plain)
        .help(help)
    }

    private func compactHudIconButton(
        icon: String,
        active: Bool,
        help: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(active ? Color(hex: 0x7AF0FA) : Color.white.opacity(0.76))
                .frame(width: 26, height: 24)
                .background(
                    active ? Color(hex: 0x2AD1E3, opacity: 0.20) : Color.white.opacity(0.08),
                    in: RoundedRectangle(cornerRadius: 6.5, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 6.5, style: .continuous)
                        .strokeBorder(active ? Color(hex: 0x7AF0FA, opacity: 0.35) : Color.clear, lineWidth: 1)
                )
        }
        .buttonStyle(.plain)
        .help(help)
    }

    private func viewerMoreMenu(compact: Bool, plan: VelaViewerToolbarLayoutPlan) -> some View {
        let hasOverflow = !plan.overflowSecondary.isEmpty
        return Menu {
            if !plan.showInlineTelemetry && !telemetrySummaryText.isEmpty {
                Section("连接遥测") {
                    Text(telemetrySummaryText)
                }
            }

            if hasOverflow {
                Section("更多控制") {
                    ForEach(plan.overflowSecondary) { action in
                        switch action {
                        case .clipboard:
                            Button {
                                model.toggleClipboardSync()
                            } label: {
                                if model.clipboardSyncEnabled {
                                    Label("双向剪贴板同步", systemImage: "checkmark")
                                } else {
                                    Text("双向剪贴板同步（已暂停）")
                                }
                            }
                        case .rawMouse:
                            Button {
                                model.toggleRawMouseMode()
                            } label: {
                                if model.isRawMouseModeEnabled {
                                    Label("FPS 相对鼠标锁定（⌃⌥G / ⌥Esc 释放）", systemImage: "checkmark")
                                } else {
                                    Text("FPS 相对鼠标锁定（⌃⌥G / ⌥Esc 释放）")
                                }
                            }
                        case .sendFile:
                            Button("发送文件到远程电脑…") {
                                model.presentSendFilePanel()
                            }
                        case .displayMode:
                            Menu("分辨率与缩放模式") {
                                Section("自适应") {
                                    ForEach(VelaViewerDisplayMode.adaptiveModes, id: \.self) { mode in
                                        Button {
                                            model.setDisplayMode(mode)
                                        } label: {
                                            if mode == model.displayMode {
                                                Label(mode.label, systemImage: "checkmark")
                                            } else {
                                                Text(mode.label)
                                            }
                                        }
                                    }
                                }
                                Section("固定分辨率预设") {
                                    ForEach(VelaViewerDisplayMode.fixedPresetModes, id: \.self) { mode in
                                        Button {
                                            model.setDisplayMode(mode)
                                        } label: {
                                            if mode == model.displayMode {
                                                Label(mode.label, systemImage: "checkmark")
                                            } else {
                                                Text(mode.label)
                                            }
                                        }
                                    }
                                }
                                Divider()
                                Button("自定义分辨率…") {
                                    model.presentCustomResolutionEditor()
                                }
                                Button("立即适配当前窗口尺寸") {
                                    model.applyCurrentDisplayTargetToRemote(force: true)
                                }
                            }
                        case .refreshRate:
                            Menu("目标刷新率") {
                                Button {
                                    model.setPreferredRefreshHz(0)
                                } label: {
                                    if model.preferredRefreshHz == 0 {
                                        Label("自动（局域网高刷 / 远程 60Hz）", systemImage: "checkmark")
                                    } else {
                                        Text("自动（局域网高刷 / 远程 60Hz）")
                                    }
                                }
                                Button {
                                    model.setPreferredRefreshHz(60)
                                } label: {
                                    if model.preferredRefreshHz == 60 {
                                        Label("60 Hz（省电稳定）", systemImage: "checkmark")
                                    } else {
                                        Text("60 Hz（省电稳定）")
                                    }
                                }
                                Button {
                                    model.setPreferredRefreshHz(120)
                                } label: {
                                    if model.preferredRefreshHz == 120 {
                                        Label("120 Hz（极速顺滑）", systemImage: "checkmark")
                                    } else {
                                        Text("120 Hz（极速顺滑）")
                                    }
                                }
                            }
                        }
                    }
                }
            }

            Menu("发送到远程") {
                let remotePresets = VelaRemoteShortcutPreset.presets(forHostOs: model.activeHostOs)
                ForEach(remotePresets.prefix(4)) { preset in
                    Button(preset.title) {
                        model.sendRemoteShortcut(preset)
                    }
                    .disabled(!model.isConnected)
                }
                Divider()
                ForEach(remotePresets.dropFirst(4)) { preset in
                    Button(preset.title) {
                        model.sendRemoteShortcut(preset)
                    }
                    .disabled(!model.isConnected)
                }
                if model.activeHostOs.lowercased() == "windows" {
                    Divider()
                    Button("发送 Ctrl+Alt+Del") {
                        model.sendRemoteCtrlAltDel()
                    }
                    .disabled(!model.isConnected)
                }
            }
        } label: {
            HStack(spacing: 3.5) {
                Image(systemName: "ellipsis")
                    .font(.system(size: 11.5, weight: .bold))
                if hasOverflow {
                    Circle()
                        .fill(compact ? Color(hex: 0x7AF0FA) : palette.accent)
                        .frame(width: 4.5, height: 4.5)
                }
            }
            .foregroundStyle(compact ? Color.white : palette.inkSecondary)
            .frame(width: hasOverflow ? 32 : 26, height: compact ? 24 : 26)
            .background(
                compact ? Color.white.opacity(0.16) : palette.wellBg,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(
                        compact ? Color.white.opacity(0.24) : palette.wellBorder,
                        lineWidth: 1
                    )
            )
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .help("更多控制与「发送到远程」快捷键（裸 Esc 始终直通远程）")
    }

    // MARK: - Disconnected Computers Hub

    private var computersHubView: some View {
        VStack(spacing: 0) {
            hubTopBar
            VelaHairline()

            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if model.isConnecting {
                        connectingBanner
                    } else if !model.statusText.isEmpty {
                        HStack(spacing: 8) {
                            Image(systemName: "info.circle")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.accent)
                            Text(model.statusText)
                                .font(.system(size: 12))
                                .foregroundStyle(palette.inkSecondary)
                            Spacer()
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }

                    savedHostsSection
                    discoveredHostsSection
                    if model.showManualForm || model.savedHosts.isEmpty {
                        manualConnectCard
                    }
                }
                .padding(22)
                .frame(maxWidth: 980, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
        .background(palette.canvasBg)
    }

    private var hubTopBar: some View {
        HStack(spacing: 10) {
            VelaEmblemView(size: 24)
            VStack(alignment: .leading, spacing: 1) {
                Text(VelaAppL10n.string("viewer.window.title"))
                    .font(.system(size: 13.5, weight: .bold))
                    .foregroundStyle(palette.inkPrimary)
                Text(VelaAppL10n.string("viewer.home.subtitle"))
                    .font(.system(size: 10.5))
                    .foregroundStyle(palette.inkTertiary)
            }

            Spacer()

            Button {
                model.pastePairingFromClipboard()
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "doc.on.clipboard")
                        .font(.system(size: 11.5, weight: .semibold))
                    Text(VelaAppL10n.string("viewer.home.paste_and_connect"))
                        .font(.system(size: 12, weight: .semibold))
                }
                .foregroundStyle(palette.primaryCtaInk)
                .padding(.horizontal, 13)
                .padding(.vertical, 6.5)
                .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            .buttonStyle(.plain)
            .disabled(model.isConnecting)

            Button {
                withAnimation(VelaTheme.springSnappy) {
                    model.showManualForm.toggle()
                    if !model.showManualForm {
                        model.editingHostId = nil
                    }
                }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: model.showManualForm ? "chevron.up" : "plus")
                        .font(.system(size: 11, weight: .semibold))
                    Text(model.showManualForm ? VelaAppL10n.string("viewer.home.hide_manual") : VelaAppL10n.string("viewer.home.add_manual"))
                        .font(.system(size: 11.5, weight: .semibold))
                }
                .foregroundStyle(palette.inkPrimary)
                .padding(.horizontal, 11)
                .padding(.vertical, 6.5)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 11)
        .background(palette.sidebarBg)
    }

    private var connectingBanner: some View {
        HStack(spacing: 10) {
            ProgressView()
                .controlSize(.small)
            Text(model.statusText)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(palette.inkPrimary)
            Spacer()
            Button(VelaAppL10n.string("common.cancel")) {
                model.disconnect()
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .semibold))
            .foregroundStyle(palette.red)
        }
        .padding(12)
        .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private var savedHostsSection: some View {
        VelaEditorialCard(
            title: VelaAppL10n.string("viewer.home.saved_hosts"),
            icon: "bookmark.fill",
            trailing: {
                if !model.savedHosts.isEmpty {
                    VelaStatusPill(text: VelaAppL10n.format("viewer.home.host_count_format", model.savedHosts.count), tone: .neutral)
                }
            }
        ) {
            if model.savedHosts.isEmpty {
                HStack(spacing: 12) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 22))
                        .foregroundStyle(palette.inkTertiary)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(VelaAppL10n.string("viewer.home.no_saved_hosts"))
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Text(VelaAppL10n.string("viewer.home.no_saved_hosts_hint"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(palette.inkSecondary)
                    }
                    Spacer()
                }
                .padding(.vertical, 6)
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 270, maximum: 440), spacing: 12)], spacing: 12) {
                    ForEach(model.savedHosts) { host in
                        savedHostCard(host)
                    }
                }
            }
        }
    }

    private func savedHostCard(_ host: VelaSavedHost) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .fill(palette.accentSoft)
                        .frame(width: 36, height: 36)
                    Image(systemName: hostOsIcon(host.hostOs))
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(palette.accent)
                }

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(host.name)
                            .font(.system(size: 13.5, weight: .bold))
                            .foregroundStyle(palette.inkPrimary)
                            .lineLimit(1)
                        if host.hostOs == "windows" || host.hostOs == "macos" {
                            VelaStatusPill(
                                text: host.hostOs == "windows" ? "Windows" : "macOS",
                                tone: .neutral
                            )
                        }
                    }
                    Text(host.subtitle)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(palette.inkSecondary)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                Menu {
                    Button(VelaAppL10n.string("viewer.home.edit_host")) { model.loadHostForEditing(host) }
                    Button(VelaAppL10n.string("viewer.home.rename")) { model.beginRename(host) }
                    Divider()
                    Button(VelaAppL10n.string("common.delete"), role: .destructive) { model.deleteSavedHost(host) }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.inkTertiary)
                        .frame(width: 26, height: 26)
                        .background(palette.wellBg, in: Circle())
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
            }

            HStack(spacing: 6) {
                VelaStatusPill(
                    text: host.displayMode.shortBadge(customResolution: host.customDisplayResolution),
                    tone: .neutral,
                    icon: "display"
                )
                VelaStatusPill(
                    text: host.audioEnabled ? VelaAppL10n.string("viewer.home.audio_on") : VelaAppL10n.string("viewer.home.audio_muted"),
                    tone: .neutral,
                    icon: host.audioEnabled ? "speaker.wave.2" : "speaker.slash"
                )
                Spacer()
                Button {
                    model.connectToSavedHost(host)
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "play.fill")
                            .font(.system(size: 9.5))
                        Text(VelaAppL10n.string("common.connect"))
                            .font(.system(size: 11.5, weight: .semibold))
                    }
                    .foregroundStyle(palette.primaryCtaInk)
                    .padding(.horizontal, 13)
                    .padding(.vertical, 6)
                    .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(model.isConnecting)
            }
        }
        .padding(13)
        .background(palette.wellBg.opacity(0.62), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder(palette.wellBorder, lineWidth: 1)
        )
    }

    private var discoveredHostsSection: some View {
        VelaEditorialCard(
            title: VelaAppL10n.string("viewer.home.lan_discovery"),
            icon: "dot.radiowaves.left.and.right",
            trailing: {
                VelaStatusPill(
                    text: model.discoveredHosts.isEmpty ? VelaAppL10n.string("viewer.home.scanning") : VelaAppL10n.format("viewer.home.online_count_format", model.discoveredHosts.count),
                    tone: model.discoveredHosts.isEmpty ? .neutral : .green,
                    showDot: !model.discoveredHosts.isEmpty
                )
            }
        ) {
            if model.discoveredHosts.isEmpty {
                Text(VelaAppL10n.string("viewer.home.listening_lan"))
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.inkTertiary)
            } else {
                VStack(spacing: 8) {
                    ForEach(model.discoveredHosts) { host in
                        HStack(spacing: 10) {
                            Image(systemName: hostOsIcon(host.hostOs))
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(palette.green)
                                .frame(width: 28, height: 28)
                                .background(palette.greenSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

                            VStack(alignment: .leading, spacing: 2) {
                                Text(host.name)
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .foregroundStyle(palette.inkPrimary)
                                Text(host.primaryAddress)
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(palette.inkSecondary)
                            }
                            Spacer()
                            Button {
                                model.connectToDiscoveredHost(host)
                            } label: {
                                Text(VelaAppL10n.string("common.connect"))
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .foregroundStyle(palette.accent)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 5)
                                    .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            }
                            .buttonStyle(.plain)
                            .disabled(model.isConnecting)
                        }
                        .padding(10)
                        .background(palette.wellBg.opacity(0.55), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    }
                }
            }
        }
    }

    private var manualConnectCard: some View {
        VelaEditorialCard(
            title: model.editingHostId == nil ? VelaAppL10n.string("viewer.form.title_new") : VelaAppL10n.string("viewer.form.title_edit"),
            icon: "network"
        ) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    labeledField(VelaAppL10n.string("viewer.form.name_label"), placeholder: VelaAppL10n.string("viewer.form.name_placeholder"), text: $model.hostNameInput)
                    labeledField(VelaAppL10n.string("viewer.form.address_label"), placeholder: "192.168.1.62:47890", text: $model.hostAddress, monospaced: true)
                }
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(VelaAppL10n.string("viewer.form.pairing_label"))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(palette.inkTertiary)
                        SecureField(VelaAppL10n.string("viewer.form.pairing_placeholder"), text: $model.pairingToken)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(palette.inkPrimary)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 7)
                            .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    labeledField(VelaAppL10n.string("viewer.form.p2p_label"), placeholder: VelaAppL10n.string("viewer.form.p2p_placeholder"), text: $model.p2pEndpointId, monospaced: true)
                }

                HStack(spacing: 10) {
                    Picker(VelaAppL10n.string("viewer.form.display_mode"), selection: $model.displayMode) {
                        ForEach(VelaViewerDisplayMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .frame(maxWidth: 250)

                    if model.displayMode == .custom {
                        Button(model.customDisplayResolution.badgeText) {
                            model.presentCustomResolutionEditor()
                        }
                        .buttonStyle(.plain)
                        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                        .foregroundStyle(palette.accent)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 6)
                        .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }

                    Spacer()

                    Button(VelaAppL10n.string("viewer.form.save_only")) {
                        model.saveCurrentFormWithoutConnecting()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                    .padding(.horizontal, 13)
                    .padding(.vertical, 7)
                    .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))

                    Button {
                        model.connect()
                    } label: {
                        Text(VelaAppL10n.string("viewer.form.save_and_connect"))
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(palette.primaryCtaInk)
                            .padding(.horizontal, 15)
                            .padding(.vertical, 7)
                            .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isConnecting)
                }
            }
        }
    }

    private func labeledField(
        _ title: String,
        placeholder: String,
        text: Binding<String>,
        monospaced: Bool = false
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.system(size: 10.5, weight: .medium))
                .foregroundStyle(palette.inkTertiary)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(monospaced ? .system(size: 12, design: .monospaced) : .system(size: 12))
                .foregroundStyle(palette.inkPrimary)
                .padding(.horizontal, 9)
                .padding(.vertical, 7)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
    }

    private var addHostSheet: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(VelaAppL10n.string("viewer.sheet.add_concurrent_title"))
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(palette.inkPrimary)
                    Text(VelaAppL10n.format("viewer.sheet.add_concurrent_subtitle_format", VelaViewerSessionPool.maxConcurrentHosts))
                        .font(.system(size: 11))
                        .foregroundStyle(palette.inkSecondary)
                }
                Spacer()
                Button(VelaAppL10n.string("viewer.sheet.paste_code")) {
                    model.pastePairingFromClipboard()
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(palette.primaryCtaInk)
                .padding(.horizontal, 11)
                .padding(.vertical, 5.5)
                .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

                Button(VelaAppL10n.string("common.close")) {
                    model.showAddHostSheet = false
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(palette.inkSecondary)
                .padding(.horizontal, 10)
                .padding(.vertical, 5.5)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if !model.savedHosts.isEmpty {
                        Text(VelaAppL10n.string("viewer.home.saved_hosts"))
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.inkTertiary)
                        ForEach(model.savedHosts) { host in
                            addHostSavedRow(host)
                        }
                    }

                    if !model.discoveredHosts.isEmpty {
                        Text(VelaAppL10n.string("viewer.sheet.lan_online"))
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.inkTertiary)
                            .padding(.top, 4)
                        ForEach(model.discoveredHosts) { host in
                            addHostDiscoveredRow(host)
                        }
                    }

                    manualConnectCard
                        .padding(.top, 4)
                }
            }
        }
        .padding(18)
        .frame(width: 580, height: 500)
        .background(palette.canvasBg)
    }

    private func addHostSavedRow(_ host: VelaSavedHost) -> some View {
        let openSlot = model.connectedSlots.first { $0.id == host.id }
        let isActive = (openSlot?.id == model.activeHostId)
        return HStack(spacing: 10) {
            Image(systemName: hostOsIcon(host.hostOs))
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(palette.accent)
                .frame(width: 28, height: 28)
                .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            VStack(alignment: .leading, spacing: 2) {
                Text(host.name)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                Text(host.subtitle)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(palette.inkSecondary)
            }
            Spacer()
            if let openSlot {
                Button(isActive ? VelaAppL10n.string("viewer.sheet.active_now") : VelaAppL10n.string("viewer.sheet.switch_to_host")) {
                    model.showAddHostSheet = false
                    model.switchToSlot(openSlot.id)
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(isActive ? palette.green : palette.accent)
                .padding(.horizontal, 11)
                .padding(.vertical, 5)
                .background(isActive ? palette.greenSoft : palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            } else {
                Button(VelaAppL10n.string("common.connect")) {
                    model.connectToSavedHost(host)
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(palette.primaryCtaInk)
                .padding(.horizontal, 12)
                .padding(.vertical, 5)
                .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .disabled(!model.canAddMoreHosts)
            }
        }
        .padding(10)
        .background(palette.wellBg.opacity(0.6), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
    }

    private func addHostDiscoveredRow(_ host: VelaDiscoveredHost) -> some View {
        HStack(spacing: 10) {
            Image(systemName: hostOsIcon(host.hostOs))
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(palette.green)
                .frame(width: 28, height: 28)
                .background(palette.greenSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            VStack(alignment: .leading, spacing: 2) {
                Text(host.name)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                Text(host.primaryAddress)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(palette.inkSecondary)
            }
            Spacer()
            Button(VelaAppL10n.string("common.connect")) {
                model.connectToDiscoveredHost(host)
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .semibold))
            .foregroundStyle(palette.accent)
            .padding(.horizontal, 12)
            .padding(.vertical, 5)
            .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .disabled(!model.canAddMoreHosts)
        }
        .padding(10)
        .background(palette.wellBg.opacity(0.6), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
    }

    private var customResolutionSheet: some View {
        let quickPresets: [(label: String, width: UInt16, height: UInt16)] = [
            ("1920×1080", 1920, 1080),
            ("2560×1440", 2560, 1440),
            ("2560×1600", 2560, 1600),
            ("3440×1440", 3440, 1440),
            ("3840×2160", 3840, 2160),
        ]
        let parsedWidth = Int(model.customWidthDraft.trimmingCharacters(in: .whitespacesAndNewlines))
        let parsedHeight = Int(model.customHeightDraft.trimmingCharacters(in: .whitespacesAndNewlines))
        let hasOddDimension = (parsedWidth.map { $0 % 2 != 0 } ?? false) || (parsedHeight.map { $0 % 2 != 0 } ?? false)

        return VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 3) {
                Text(VelaAppL10n.string("viewer.display.custom_sheet_title"))
                    .font(.system(size: 15, weight: .bold))
                    .foregroundStyle(palette.inkPrimary)
                Text(VelaAppL10n.string("viewer.display.custom_sheet_subtitle"))
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.inkSecondary)
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(VelaAppL10n.string("viewer.display.custom_sheet_quick_fill"))
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(palette.inkTertiary)
                HStack(spacing: 6) {
                    ForEach(quickPresets, id: \.label) { preset in
                        let isSelected = model.customWidthDraft == "\(preset.width)"
                            && model.customHeightDraft == "\(preset.height)"
                        Button {
                            model.customWidthDraft = "\(preset.width)"
                            model.customHeightDraft = "\(preset.height)"
                            model.customResolutionError = nil
                        } label: {
                            Text(preset.label)
                                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                .foregroundStyle(isSelected ? palette.primaryCtaInk : palette.inkPrimary)
                                .padding(.horizontal, 9)
                                .padding(.vertical, 5)
                                .background(
                                    isSelected ? palette.primaryCtaFill : palette.wellBg,
                                    in: Capsule()
                                )
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            HStack(alignment: .bottom, spacing: 10) {
                labeledField(VelaAppL10n.string("viewer.display.custom_sheet_width_label"), placeholder: "2560", text: $model.customWidthDraft, monospaced: true)
                    .onSubmit { model.applyCustomResolutionDraft() }
                Text("×")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(palette.inkTertiary)
                    .padding(.bottom, 7)
                labeledField(VelaAppL10n.string("viewer.display.custom_sheet_height_label"), placeholder: "1440", text: $model.customHeightDraft, monospaced: true)
                    .onSubmit { model.applyCustomResolutionDraft() }
            }

            VStack(alignment: .leading, spacing: 5) {
                Text(VelaAppL10n.string("viewer.display.custom_sheet_dpi_scale"))
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(palette.inkTertiary)
                Picker(VelaAppL10n.string("viewer.display.custom_sheet_dpi_scale"), selection: $model.customScaleDraft) {
                    Text(VelaAppL10n.string("viewer.display.custom_sheet_scale_1x")).tag(UInt8(1))
                    Text(VelaAppL10n.string("viewer.display.custom_sheet_scale_2x")).tag(UInt8(2))
                }
                .labelsHidden()
                .pickerStyle(.segmented)
            }

            if let errorMsg = model.customResolutionError {
                Text(errorMsg)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(palette.red)
            } else if hasOddDimension {
                Text(VelaAppL10n.string("viewer.display.custom_sheet_odd_hint"))
                    .font(.system(size: 11))
                    .foregroundStyle(palette.inkSecondary)
            } else {
                Text(VelaAppL10n.string("viewer.display.custom_sheet_range_hint"))
                    .font(.system(size: 11))
                    .foregroundStyle(palette.inkTertiary)
            }

            HStack {
                Spacer()
                Button(VelaAppL10n.string("common.cancel")) {
                    model.showCustomResolutionSheet = false
                }
                .buttonStyle(.plain)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(palette.inkSecondary)
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

                Button(VelaAppL10n.string("viewer.display.custom_sheet_apply")) {
                    model.applyCustomResolutionDraft()
                }
                .buttonStyle(.plain)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(palette.primaryCtaInk)
                .padding(.horizontal, 14)
                .padding(.vertical, 6)
                .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 480)
        .background(palette.canvasBg)
    }

    private func renameHostSheet(target: VelaSavedHost) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(VelaAppL10n.string("viewer.rename.title"))
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(palette.inkPrimary)
            TextField(VelaAppL10n.string("viewer.rename.placeholder"), text: $model.renameDraft)
                .textFieldStyle(.roundedBorder)
                .onSubmit { model.commitRename() }
            HStack {
                Spacer()
                Button(VelaAppL10n.string("common.cancel")) {
                    model.renameTargetHost = nil
                }
                Button(VelaAppL10n.string("common.save")) {
                    model.commitRename()
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 340)
    }

    private func hostOsIcon(_ os: String) -> String {
        switch os.lowercased() {
        case "windows": return "pc"
        case "macos": return "laptopcomputer"
        default: return "desktopcomputer"
        }
    }
}

// MARK: - Window Subclass for Reliable Keyboard-Only Fullscreen Exit (⌃⌘F)

@MainActor
private final class VelaDesktopViewerNSWindow: NSWindow {
    var onBeforeToggleFullScreen: (() -> Void)?

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.type == .keyDown {
            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let action = VelaViewerKeyboardShortcut.classify(
                keyCode: event.keyCode,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers,
                hasControl: mods.contains(.control),
                hasCommand: mods.contains(.command),
                hasOption: mods.contains(.option),
                hasShift: mods.contains(.shift)
            )
            if action == .toggleFullScreen {
                onBeforeToggleFullScreen?()
                toggleFullScreen(nil)
                return true
            }
        }
        return super.performKeyEquivalent(with: event)
    }
}

// MARK: - Window Controller with Native macOS Full Screen & Activation Policy Lifecycle

@MainActor
final class VelaDesktopViewerWindowController: NSObject, NSWindowDelegate, NSMenuItemValidation {
    static let shared = VelaDesktopViewerWindowController()

    private var window: VelaDesktopViewerNSWindow?
    private var viewModel: VelaDesktopViewerViewModel?
    private var didInstallMenuBar = false
    private var appResignActiveObserver: NSObjectProtocol?
    private var appBecomeActiveObserver: NSObjectProtocol?
    private var screenParamsObserver: NSObjectProtocol?

    private override init() {
        super.init()
    }

    func show(localHostFingerprint: String = "") {
        ensureViewerMenuBarInstalled()
        // Menu-bar accessory apps (`LSUIElement = true`) cannot enter native macOS Full Screen
        // Spaces until promoted to `.regular` activation policy while the viewer window is open.
        if NSApplication.shared.activationPolicy() != .regular {
            NSApplication.shared.setActivationPolicy(.regular)
        }

        if let window {
            if window.isMiniaturized {
                window.deminiaturize(nil)
            }
            window.makeKeyAndOrderFront(nil)
            NSApplication.shared.activate(ignoringOtherApps: true)
            viewModel?.setViewerWindowVisible(!window.isMiniaturized)
            return
        }

        let vm = VelaDesktopViewerViewModel(localHostFingerprint: localHostFingerprint)
        self.viewModel = vm

        let hosting = NSHostingController(rootView: VelaDesktopViewerView(model: vm))
        let win = VelaDesktopViewerNSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1200, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.onBeforeToggleFullScreen = { [weak vm] in
            vm?.canvasView.releaseHeldRemoteModifiers()
        }
        win.title = VelaAppL10n.string("viewer.window.title")
        win.backgroundColor = NSColor.black
        win.collectionBehavior = [.fullScreenPrimary, .managed]
        win.contentViewController = hosting
        win.minSize = NSSize(width: 920, height: 600)
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.setFrameAutosaveName("VelaDesktopViewerWindow")
        if !win.setFrameUsingName("VelaDesktopViewerWindow") {
            win.center()
        }

        vm.onRequestToggleFullScreen = { [weak win, weak vm] in
            vm?.canvasView.releaseHeldRemoteModifiers()
            win?.toggleFullScreen(nil)
        }

        win.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate(ignoringOtherApps: true)
        self.window = win
        vm.setViewerWindowVisible(true)
        vm.handleWindowScreenDidChange()
        installAppResignActiveObserver()
    }

    private func installAppResignActiveObserver() {
        removeAppResignActiveObserver()
        appResignActiveObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.viewModel?.flushHeldInputsForFocusLoss()
            }
        }
        appBecomeActiveObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                if self?.window?.isKeyWindow == true {
                    self?.viewModel?.handleViewerFocusRegained()
                }
            }
        }
        screenParamsObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.viewModel?.handleWindowScreenDidChange()
            }
        }
    }

    private func removeAppResignActiveObserver() {
        if let obs = appResignActiveObserver {
            NotificationCenter.default.removeObserver(obs)
            appResignActiveObserver = nil
        }
        if let obs = appBecomeActiveObserver {
            NotificationCenter.default.removeObserver(obs)
            appBecomeActiveObserver = nil
        }
        if let obs = screenParamsObserver {
            NotificationCenter.default.removeObserver(obs)
            screenParamsObserver = nil
        }
    }

    // MARK: - NSWindowDelegate

    func windowDidBecomeKey(_ notification: Notification) {
        viewModel?.handleViewerFocusRegained()
    }

    func windowDidResignKey(_ notification: Notification) {
        viewModel?.flushHeldInputsForFocusLoss()
    }

    func window(
        _ window: NSWindow,
        willUseFullScreenPresentationOptions proposedOptions: NSApplication.PresentationOptions
    ) -> NSApplication.PresentationOptions {
        [.fullScreen, .autoHideMenuBar, .autoHideDock]
    }

    func windowDidEnterFullScreen(_ notification: Notification) {
        viewModel?.updateFullScreenState(true)
        viewModel?.restoreCanvasFocusIfNeeded()
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        viewModel?.updateFullScreenState(false)
        viewModel?.restoreCanvasFocusIfNeeded()
    }

    func windowDidEndLiveResize(_ notification: Notification) {
        viewModel?.requestAdaptiveResizeDebounced()
    }

    func windowDidChangeScreen(_ notification: Notification) {
        viewModel?.handleWindowScreenDidChange()
    }

    func windowDidChangeScreenProfile(_ notification: Notification) {
        viewModel?.handleWindowScreenDidChange()
    }

    func windowDidMiniaturize(_ notification: Notification) {
        viewModel?.setViewerWindowVisible(false)
    }

    func windowDidDeminiaturize(_ notification: Notification) {
        viewModel?.setViewerWindowVisible(true)
    }

    func windowWillClose(_ notification: Notification) {
        removeAppResignActiveObserver()
        viewModel?.setViewerWindowVisible(false)
        viewModel?.shutdown()
        viewModel = nil
        window = nil
        // Restore menu-bar-only `.accessory` policy cleanly when the viewer closes.
        if NSApplication.shared.activationPolicy() == .regular {
            NSApplication.shared.setActivationPolicy(.accessory)
        }
    }

    // MARK: - Standard Viewer Menu Bar (Enables Native Edit Shortcuts & Ctrl+Cmd+F Full Screen)

    private func ensureViewerMenuBarInstalled() {
        guard !didInstallMenuBar else { return }
        didInstallMenuBar = true

        let mainMenu = NSMenu()

        // App menu
        let appItem = NSMenuItem()
        let appMenu = NSMenu(title: "Vela")
        appMenu.addItem(withTitle: VelaAppL10n.string("menu.app.hide"), action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: VelaAppL10n.string("menu.app.quit"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        mainMenu.addItem(appItem)

        // Edit menu (enables Cmd+C/V/X/A inside host address & pairing fields)
        let editItem = NSMenuItem()
        let editMenu = NSMenu(title: VelaAppL10n.string("menu.edit.title"))
        editMenu.addItem(withTitle: VelaAppL10n.string("menu.edit.cut"), action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: VelaAppL10n.string("menu.edit.copy"), action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: VelaAppL10n.string("menu.edit.paste"), action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: VelaAppL10n.string("menu.edit.select_all"), action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        mainMenu.addItem(editItem)

        // View menu (native Full Screen Ctrl+Cmd+F)
        let viewItem = NSMenuItem()
        let viewMenu = NSMenu(title: VelaAppL10n.string("menu.view.title"))
        let fsItem = NSMenuItem(
            title: VelaAppL10n.string("menu.view.toggle_fullscreen"),
            action: #selector(NSWindow.toggleFullScreen(_:)),
            keyEquivalent: "f"
        )
        fsItem.keyEquivalentModifierMask = [.control, .command]
        viewMenu.addItem(fsItem)
        viewItem.submenu = viewMenu
        mainMenu.addItem(viewItem)

        // Hosts switching menu (Cmd+1..Cmd+4 & Ctrl+Tab)
        let hostsItem = NSMenuItem()
        let hostsMenu = NSMenu(title: VelaAppL10n.string("menu.hosts.title"))
        for idx in 1...4 {
            let sel: Selector
            switch idx {
            case 1: sel = #selector(switchToHostTab1(_:))
            case 2: sel = #selector(switchToHostTab2(_:))
            case 3: sel = #selector(switchToHostTab3(_:))
            default: sel = #selector(switchToHostTab4(_:))
            }
            let item = NSMenuItem(title: VelaAppL10n.format("menu.hosts.switch_format", idx), action: sel, keyEquivalent: "\(idx)")
            item.keyEquivalentModifierMask = [.command]
            item.target = self
            hostsMenu.addItem(item)
        }
        hostsMenu.addItem(.separator())
        let nextItem = NSMenuItem(title: VelaAppL10n.string("menu.hosts.next"), action: #selector(cycleNextHostTab(_:)), keyEquivalent: "\t")
        nextItem.keyEquivalentModifierMask = [.control]
        nextItem.target = self
        hostsMenu.addItem(nextItem)
        let prevItem = NSMenuItem(title: VelaAppL10n.string("menu.hosts.previous"), action: #selector(cyclePrevHostTab(_:)), keyEquivalent: "\t")
        prevItem.keyEquivalentModifierMask = [.control, .shift]
        prevItem.target = self
        hostsMenu.addItem(prevItem)
        hostsItem.submenu = hostsMenu
        mainMenu.addItem(hostsItem)

        // Window menu
        let winItem = NSMenuItem()
        let winMenu = NSMenu(title: VelaAppL10n.string("menu.window.title"))
        winMenu.addItem(withTitle: VelaAppL10n.string("menu.window.close"), action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        winMenu.addItem(withTitle: VelaAppL10n.string("menu.window.minimize"), action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        winItem.submenu = winMenu
        mainMenu.addItem(winItem)

        NSApplication.shared.mainMenu = mainMenu
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        let count = viewModel?.connectedSlots.count ?? 0
        switch menuItem.action {
        case #selector(switchToHostTab1(_:)): return count > 1 && count >= 1
        case #selector(switchToHostTab2(_:)): return count > 1 && count >= 2
        case #selector(switchToHostTab3(_:)): return count > 1 && count >= 3
        case #selector(switchToHostTab4(_:)): return count > 1 && count >= 4
        case #selector(cycleNextHostTab(_:)), #selector(cyclePrevHostTab(_:)):
            return count > 1
        default:
            return true
        }
    }

    @objc private func switchToHostTab1(_ sender: Any?) { _ = viewModel?.switchToShortcutTab(1) }
    @objc private func switchToHostTab2(_ sender: Any?) { _ = viewModel?.switchToShortcutTab(2) }
    @objc private func switchToHostTab3(_ sender: Any?) { _ = viewModel?.switchToShortcutTab(3) }
    @objc private func switchToHostTab4(_ sender: Any?) { _ = viewModel?.switchToShortcutTab(4) }
    @objc private func cycleNextHostTab(_ sender: Any?) { _ = viewModel?.cycleSlot(forward: true) }
    @objc private func cyclePrevHostTab(_ sender: Any?) { _ = viewModel?.cycleSlot(forward: false) }
}

// MARK: - Offscreen Toolbar & Fullscreen HUD Preview Snapshots

struct VelaViewerToolbarPreviewCanvas: View {
    @Environment(\.colorScheme) private var colorScheme
    let wideModel: VelaDesktopViewerViewModel
    let narrowModel: VelaDesktopViewerViewModel

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 6) {
                Text("WINDOWED TOOLBAR · 1200PT (ALL INLINE + MORE MENU)")
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(palette.inkTertiary)
                VelaDesktopViewerView(
                    model: wideModel,
                    previewWidthOverride: 1200,
                    previewRenderMode: .connectedToolbarOnly
                )
                .frame(width: 1200)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(palette.cardBorder, lineWidth: 1)
                )
            }

            VStack(alignment: .leading, spacing: 6) {
                Text("WINDOWED TOOLBAR · 920PT WITH 3 TABS (RESPONSIVE OVERFLOW INTO MORE)")
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(palette.inkTertiary)
                VelaDesktopViewerView(
                    model: narrowModel,
                    previewWidthOverride: 920,
                    previewRenderMode: .connectedToolbarOnly
                )
                .frame(width: 920)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(palette.cardBorder, lineWidth: 1)
                )
            }
        }
        .padding(20)
        .frame(width: 1240, alignment: .leading)
        .background(palette.canvasBg)
    }
}

struct VelaViewerFullScreenHudPreviewCanvas: View {
    let wideModel: VelaDesktopViewerViewModel
    let narrowModel: VelaDesktopViewerViewModel
    let simulatedHostScheme: ColorScheme

    var body: some View {
        VStack(alignment: .center, spacing: 24) {
            VStack(spacing: 8) {
                Text("FULLSCREEN HUD · 1280PT (CLIPBOARD + FPS MOUSE + MORE PARITY)")
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Color.white.opacity(0.68))
                VelaDesktopViewerView(
                    model: wideModel,
                    previewWidthOverride: 1280,
                    previewRenderMode: .fullScreenHudOnly
                )
            }

            VStack(spacing: 8) {
                Text("FULLSCREEN HUD · 900PT 3 TABS (RESPONSIVE OVERFLOW + CONTRAST SAFE)")
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Color.white.opacity(0.68))
                VelaDesktopViewerView(
                    model: narrowModel,
                    previewWidthOverride: 900,
                    previewRenderMode: .fullScreenHudOnly
                )
            }
        }
        .padding(28)
        .frame(width: 1320)
        .background(
            LinearGradient(
                colors: [Color(hex: 0x0A1016), Color(hex: 0x16222E)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
        )
        .environment(\.colorScheme, simulatedHostScheme)
    }
}
