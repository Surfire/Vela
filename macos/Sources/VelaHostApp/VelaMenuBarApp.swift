import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import ServiceManagement
import SwiftUI
import VelaHostCore

// MARK: - Generic Popover Extension Hook (Zero Product-Tier Coupling)

/// Generic, zero-overhead MenuBar Popover extension slot allowing downstream distributions
/// to register an optional Layer-2 view without embedding product-tier flags in open-source `Vela`.
@MainActor
struct VelaMenuBarExtensionSlot: Identifiable {
    let id: String
    let makeView: () -> AnyView

    init(id: String, @ViewBuilder content: @escaping () -> some View) {
        self.id = id
        self.makeView = { AnyView(content()) }
    }
}

@MainActor
enum VelaMenuBarExtensionRegistry {
    private(set) static var slots: [VelaMenuBarExtensionSlot] = []

    static func register(_ slot: VelaMenuBarExtensionSlot) {
        slots.removeAll { $0.id == slot.id }
        slots.append(slot)
    }

    static func unregister(id: String) {
        slots.removeAll { $0.id == id }
    }

    static func removeAll() {
        slots.removeAll()
    }
}

typealias VelaMenuBarPermissionStep = VelaMacPermissionStep

extension VelaMacPermissionStep {
    var shortHeaderStatus: String {
        switch self {
        case .relaunchForScreenRecording: return VelaAppL10n.string("menubar.perms.step.relaunch.short")
        case .grantScreenRecording: return VelaAppL10n.string("menubar.perms.step.screen_recording.short")
        case .grantAccessibility: return VelaAppL10n.string("menubar.perms.step.accessibility.short")
        }
    }

    var title: String {
        switch self {
        case .relaunchForScreenRecording: return VelaAppL10n.string("menubar.perms.step.relaunch.title")
        case .grantScreenRecording: return VelaAppL10n.string("menubar.perms.step.screen_recording.title")
        case .grantAccessibility: return VelaAppL10n.string("menubar.perms.step.accessibility.title")
        }
    }

    var detail: String {
        switch self {
        case .relaunchForScreenRecording: return VelaAppL10n.string("menubar.perms.step.relaunch.detail")
        case .grantScreenRecording: return VelaAppL10n.string("menubar.perms.step.screen_recording.detail")
        case .grantAccessibility: return VelaAppL10n.string("menubar.perms.step.accessibility.detail")
        }
    }

    var ctaTitle: String {
        switch self {
        case .relaunchForScreenRecording: return VelaAppL10n.string("menubar.perms.relaunch_now")
        case .grantScreenRecording: return VelaAppL10n.string("menubar.perms.step.screen_recording.cta")
        case .grantAccessibility: return VelaAppL10n.string("menubar.perms.step.accessibility.cta")
        }
    }

    var icon: String {
        switch self {
        case .relaunchForScreenRecording: return "arrow.clockwise.circle.fill"
        case .grantScreenRecording: return "rectangle.dashed.badge.record"
        case .grantAccessibility: return "hand.raised.fill"
        }
    }
}

// MARK: - Shared View Model

@MainActor
final class VelaMenuBarViewModel: ObservableObject {
    private static let hasEverPairedKey = "vela.hasEverPaired.v1"
    private static let autoReturnKey = "vela.autoReturnPulledWindows.v1"
    private static let clipboardSyncKey = "vela.clipboardSyncEnabled.v1"
    private static let p2pEnabledKey = "vela.p2pEnabled.v1"
    private static let customRelayURLKey = "vela.customRelayURL.v1"

    @Published var connectedClient: String?
    @Published var isAgentConnected: Bool = false
    @Published var isLocalInteractiveSessionActive: Bool = false
    @Published var activePermissionTier: VelaClientPermissionTier = .fullControl
    @Published var activePeerId: String?
    @Published var lanIp: String = ""
    @Published var tailscaleIp: String = ""
    @Published var p2pEndpointId: String = ""
    @Published var pairingToken: String = ""
    @Published var authorizedPeerCount: Int = 0
    @Published var isSettingsQRRevealed: Bool = false
    @Published var isPairingTokenRevealed: Bool = false
    private var pairingTokenRevealGeneration: UInt64 = 0
    @Published var magicDNSSuffix: String?
    @Published var isBonjourPublished: Bool = false
    @Published var bonjourServiceName: String?
    @Published var hasScreenRecording: Bool = false
    @Published var hasAccessibility: Bool = false
    @Published var hasScreenSharing: Bool = false
    @Published var needsScreenRecordingRelaunch: Bool = false
    @Published var hasOpenedScreenRecordingSettings: Bool = false
    @Published var hasActiveVirtualDisplay: Bool = false
    @Published var pulledWindowCount: Int = 0
    @Published var qrImage: NSImage?
    @Published var feedbackText: String?
    @Published var isQRExpanded: Bool
    @Published var isConnectionDetailsExpanded: Bool = false
    @Published var isPermissionsExpanded: Bool = false
    @Published var launchAtLogin: Bool = false
    @Published var isSendingFile: Bool = false
    @Published var autoReturnPulledWindows: Bool {
        didSet {
            defaults.set(autoReturnPulledWindows, forKey: Self.autoReturnKey)
            controller?.autoReturnPulledWindows = autoReturnPulledWindows
        }
    }
    @Published var clipboardSyncEnabled: Bool {
        didSet {
            defaults.set(clipboardSyncEnabled, forKey: Self.clipboardSyncKey)
            controller?.clipboardSyncEnabled = clipboardSyncEnabled
        }
    }
    @Published var p2pEnabled: Bool {
        didSet {
            defaults.set(p2pEnabled, forKey: Self.p2pEnabledKey)
        }
    }
    @Published var customRelayURL: String {
        didSet {
            defaults.set(customRelayURL.trimmingCharacters(in: .whitespacesAndNewlines), forKey: Self.customRelayURLKey)
        }
    }

    let hostName: String
    let port: UInt16
    let fingerprint: String
    let appVersion: String
    let appBuild: String
    let isRunningFromAppBundle: Bool
    let updateStore: VelaUpdateStore

    private let controller: HostSessionController?
    private let bonjour: VelaBonjourAdvertiser?
    private let defaults: UserDefaults
    private let isPreviewInstance: Bool
    private let emergencyStopMonitor = AgentEmergencyStopMonitor()
    private var lastQRPayload: String = ""
    private var feedbackTask: Task<Void, Never>?
    private var permissionPollTask: Task<Void, Never>?
    private var permissionState: VelaMacPermissionState
    private var pollScreenSharingUntil: Date?

    init(
        controller: HostSessionController,
        bonjour: VelaBonjourAdvertiser,
        port: UInt16,
        fingerprint: String,
        updateStore: VelaUpdateStore = VelaUpdateStore(),
        defaults: UserDefaults = .standard
    ) {
        self.controller = controller
        self.bonjour = bonjour
        self.defaults = defaults
        self.isPreviewInstance = false
        self.updateStore = updateStore
        self.hostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        self.port = port
        self.fingerprint = fingerprint
        self.appVersion = VelaUpdater.currentAppVersion()
        self.appBuild = VelaUpdater.currentAppBuild()
        self.isRunningFromAppBundle = Bundle.main.bundlePath.hasSuffix(".app")

        // Capture TCC launch baseline BEFORE any refreshStatus()/pollPermissionsOnce() call so an
        // already-granted Screen Recording permission NEVER triggers a false relaunch loop (#158).
        let launchScreenRecording = CGPreflightScreenCaptureAccess()
        let launchAccessibility = AXIsProcessTrusted()
        self.permissionState = VelaMacPermissionState(
            initialScreenRecordingGranted: launchScreenRecording,
            initialAccessibilityGranted: launchAccessibility
        )
        self.hasScreenRecording = launchScreenRecording
        self.hasAccessibility = launchAccessibility
        self.needsScreenRecordingRelaunch = false
        self.hasOpenedScreenRecordingSettings = false
        VelaDiagnosticLog.log(
            "permissions",
            "Launch baseline screenRecording=\(launchScreenRecording) accessibility=\(launchAccessibility) isAppBundle=\(self.isRunningFromAppBundle)"
        )

        let hasPairedBefore = defaults.bool(forKey: Self.hasEverPairedKey)
        self.isQRExpanded = !hasPairedBefore

        let savedAutoReturn = defaults.object(forKey: Self.autoReturnKey) as? Bool ?? true
        self.autoReturnPulledWindows = savedAutoReturn
        controller.autoReturnPulledWindows = savedAutoReturn

        let savedClipboardSync = defaults.object(forKey: Self.clipboardSyncKey) as? Bool ?? true
        self.clipboardSyncEnabled = savedClipboardSync
        controller.clipboardSyncEnabled = savedClipboardSync

        self.p2pEnabled = defaults.object(forKey: Self.p2pEnabledKey) as? Bool ?? true
        self.customRelayURL = defaults.string(forKey: Self.customRelayURLKey) ?? ""
        self.p2pEndpointId = controller.p2pEndpointId
        let liveInitialToken = controller.pairingToken
        self.pairingToken = liveInitialToken
        self.isQRExpanded = !hasPairedBefore && !liveInitialToken.isEmpty

        if self.isRunningFromAppBundle {
            self.launchAtLogin = SMAppService.mainApp.status == .enabled
        }

        bonjour.onPublishStateChange = { [weak self] published in
            Task { @MainActor [weak self] in
                self?.isBonjourPublished = published
                self?.bonjourServiceName = bonjour.publishedServiceName
            }
        }

        updateStore.hasActiveSessionProvider = { [weak self] in
            (self?.isConnected ?? false)
                || (self?.isAgentConnected ?? false)
                || (self?.isLocalInteractiveSessionActive ?? false)
        }

        controller.onStatusChange = { [weak self] client in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.connectedClient = client
                self.syncContextualDisplayState()
                if let client, !client.isEmpty {
                    self.defaults.set(true, forKey: Self.hasEverPairedKey)
                    self.isQRExpanded = false
                    self.pollPermissionsOnce()
                    self.startPermissionPolling()
                } else {
                    self.updateStore.notifySessionEnded()
                }
            }
        }

        controller.onFileTransferNotice = { [weak self] notice in
            Task { @MainActor [weak self] in
                self?.showFeedback(notice)
            }
        }

        controller.onAgentSessionChanged = { [weak self] isAgent, tier, peerId in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.isAgentConnected = isAgent
                self.activePermissionTier = tier
                self.activePeerId = peerId
                self.syncEmergencyStopMonitor()
                if !isAgent {
                    self.updateStore.notifySessionEnded()
                }
            }
        }

        controller.onLocalInteractiveSessionChanged = { [weak self] active in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.isLocalInteractiveSessionActive = active
                self.syncEmergencyStopMonitor()
                if !active && !self.isConnected && !self.isAgentConnected {
                    self.updateStore.notifySessionEnded()
                }
            }
        }

        controller.onGuideOverlay = { annotations, clear, displayBoundsCG in
            Task { @MainActor in
                VelaGuideOverlayController.shared.apply(
                    annotations: annotations,
                    clear: clear,
                    displayBoundsCG: displayBoundsCG
                )
            }
        }

        refreshStatus()
        bonjour.start(
            hostName: hostName,
            port: port,
            fingerprint: fingerprint,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp
        )
        VelaUpdater.cleanupStaleBackups()
        updateStore.scheduleBackgroundCheck()
    }

    /// Side-effect-free initializer for deterministic offscreen UI previews.
    private init(
        previewHostName: String,
        port: UInt16,
        fingerprint: String,
        appVersion: String,
        appBuild: String = VelaUpdater.defaultBuild,
        lanIp: String,
        tailscaleIp: String,
        magicDNSSuffix: String?,
        connectedClient: String?,
        isBonjourPublished: Bool,
        hasScreenRecording: Bool,
        hasAccessibility: Bool,
        hasScreenSharing: Bool,
        hasActiveVirtualDisplay: Bool = false,
        pulledWindowCount: Int = 0,
        isQRExpanded: Bool,
        isRunningFromAppBundle: Bool,
        launchAtLogin: Bool,
        autoReturnPulledWindows: Bool,
        updateStore: VelaUpdateStore
    ) {
        self.controller = nil
        self.bonjour = nil
        self.defaults = UserDefaults(suiteName: "app.vela.preview.\(UUID().uuidString)") ?? .standard
        self.isPreviewInstance = true
        self.updateStore = updateStore
        self.hostName = previewHostName
        self.port = port
        self.fingerprint = fingerprint
        self.appVersion = appVersion
        self.appBuild = appBuild
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.magicDNSSuffix = magicDNSSuffix
        self.connectedClient = connectedClient
        self.isBonjourPublished = isBonjourPublished
        self.bonjourServiceName = isBonjourPublished ? previewHostName : nil
        self.permissionState = VelaMacPermissionState(
            initialScreenRecordingGranted: hasScreenRecording,
            initialAccessibilityGranted: hasAccessibility,
            initialScreenSharingGranted: hasScreenSharing
        )
        self.hasScreenRecording = hasScreenRecording
        self.hasAccessibility = hasAccessibility
        self.hasScreenSharing = hasScreenSharing
        self.needsScreenRecordingRelaunch = false
        self.hasOpenedScreenRecordingSettings = false
        self.hasActiveVirtualDisplay = hasActiveVirtualDisplay
        self.pulledWindowCount = pulledWindowCount
        self.isQRExpanded = isQRExpanded
        self.isRunningFromAppBundle = isRunningFromAppBundle
        self.launchAtLogin = launchAtLogin
        self.autoReturnPulledWindows = autoReturnPulledWindows
        self.clipboardSyncEnabled = true
        self.p2pEnabled = true
        self.customRelayURL = ""
        self.p2pEndpointId = ""
        self.pairingToken = "preview-token"

        let payload = pairingInfo.toQRJSONString()
        self.lastQRPayload = payload
        self.qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
    }

    static func makePreview(
        connectedClient: String? = nil,
        lanIp: String = "192.168.1.42",
        tailscaleIp: String = "100.64.0.12",
        magicDNSSuffix: String? = "tailnet-example.ts.net",
        hasScreenRecording: Bool = true,
        hasAccessibility: Bool = true,
        hasScreenSharing: Bool = true,
        hasActiveVirtualDisplay: Bool = false,
        pulledWindowCount: Int = 0,
        isQRExpanded: Bool = true,
        availableRelease: VelaReleaseManifest? = nil,
        statusMessage: String? = VelaAppL10n.format("menubar.status.up_to_date_short_format", VelaUpdater.defaultVersion)
    ) -> VelaMenuBarViewModel {
        let syntheticFp = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90"
        let store = VelaUpdateStore.previewInstance(
            version: VelaUpdater.defaultVersion,
            availableRelease: availableRelease,
            statusMessage: statusMessage
        )
        return VelaMenuBarViewModel(
            previewHostName: "MacBook-Pro",
            port: 47890,
            fingerprint: syntheticFp,
            appVersion: VelaUpdater.defaultVersion,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp,
            magicDNSSuffix: magicDNSSuffix,
            connectedClient: connectedClient,
            isBonjourPublished: true,
            hasScreenRecording: hasScreenRecording,
            hasAccessibility: hasAccessibility,
            hasScreenSharing: hasScreenSharing,
            hasActiveVirtualDisplay: hasActiveVirtualDisplay,
            pulledWindowCount: pulledWindowCount,
            isQRExpanded: isQRExpanded,
            isRunningFromAppBundle: true,
            launchAtLogin: true,
            autoReturnPulledWindows: true,
            updateStore: store
        )
    }

    var pairingInfo: VelaPairingInfo {
        VelaPairingInfo(
            hostName: hostName,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp,
            port: port,
            fingerprint: fingerprint,
            p2pEndpointId: p2pEndpointId.isEmpty ? nil : p2pEndpointId,
            pairingToken: pairingToken.isEmpty ? nil : pairingToken
        )
    }

    var isConnected: Bool {
        connectedClient.map { !$0.isEmpty } ?? false
    }

    var isConnectedMissingAccessibility: Bool {
        isConnected && !hasAccessibility
    }

    var corePermissionsGranted: Bool {
        hasScreenRecording && hasAccessibility
    }

    var missingCorePermissionCount: Int {
        (hasScreenRecording ? 0 : 1) + (hasAccessibility ? 0 : 1)
    }

    var allPermissionsGranted: Bool {
        hasScreenRecording && hasAccessibility && hasScreenSharing
    }

    var missingPermissionCount: Int {
        (hasScreenRecording ? 0 : 1) + (hasAccessibility ? 0 : 1) + (hasScreenSharing ? 0 : 1)
    }

    /// True ONLY when a virtual display is currently active or pulled windows exist and may be recovered.
    var hasContextualDisplayRecovery: Bool {
        hasActiveVirtualDisplay || pulledWindowCount > 0
    }

    /// Returns the single most critical next permission action to highlight in the popover.
    var nextCriticalPermissionStep: VelaMenuBarPermissionStep? {
        if hasScreenRecording && needsScreenRecordingRelaunch {
            return .relaunchForScreenRecording
        }
        if !hasScreenRecording {
            return .grantScreenRecording
        }
        if !hasAccessibility {
            return .grantAccessibility
        }
        return nil
    }

    var shouldOfferManualRelaunchFallback: Bool {
        !hasScreenRecording && hasOpenedScreenRecordingSettings
    }

    func performPermissionStep(_ step: VelaMenuBarPermissionStep) {
        switch step {
        case .relaunchForScreenRecording:
            relaunchForPermissions()
        case .grantScreenRecording:
            openScreenRecordingSettings()
        case .grantAccessibility:
            openAccessibilitySettings()
        }
    }

    func syncContextualDisplayState() {
        guard let controller else { return }
        let virtualActive = controller.displayManager.displayID != nil
        let pulledCount = controller.inputEngine.pulledWindowIds().count
        if hasActiveVirtualDisplay != virtualActive || pulledWindowCount != pulledCount {
            withAnimation(VelaTheme.springSmooth) {
                hasActiveVirtualDisplay = virtualActive
                pulledWindowCount = pulledCount
            }
        }
    }

    var shortFingerprint: String {
        let fp = fingerprint.lowercased()
        guard fp.count >= 16 else { return fp }
        return "\(fp.prefix(8))…\(fp.suffix(8))"
    }

    var statusSummary: String {
        if isConnectedMissingAccessibility {
            return VelaAppL10n.string("menubar.status.waiting_accessibility")
        }
        if let client = connectedClient, !client.isEmpty {
            return VelaAppL10n.format("menubar.status.connected_format", client)
        }
        return VelaAppL10n.string("menubar.status.waiting_scan")
    }

    func refreshStatus() {
        let network = VelaNetworkSummary.detect()
        lanIp = network.lanIp
        tailscaleIp = network.tailscaleIp
        magicDNSSuffix = network.magicDNSSuffix
        if let controller {
            p2pEndpointId = controller.p2pEndpointId
            let liveToken = controller.pairingToken
            pairingToken = liveToken
            let liveCount = controller.authorizedPeerCount
            if liveCount > authorizedPeerCount {
                // Auto-shield QR immediately once a new device finishes enrolling.
                isQRExpanded = false
                isSettingsQRRevealed = false
            }
            authorizedPeerCount = liveCount
        }

        bonjour?.updateTXT(
            fingerprint: fingerprint,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp
        )

        pollPermissionsOnce()
        syncContextualDisplayState()
        if isRunningFromAppBundle {
            launchAtLogin = SMAppService.mainApp.status == .enabled
        }

        if pairingToken.isEmpty {
            lastQRPayload = ""
            qrImage = nil
            isQRExpanded = false
            isSettingsQRRevealed = false
        } else {
            let payload = pairingInfo.toQRJSONString()
            if payload != lastQRPayload || qrImage == nil {
                lastQRPayload = payload
                qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
            }
        }
    }

    func pollPermissionsOnce() {
        syncContextualDisplayState()
        let prevState = permissionState
        let nowScreenRec = CGPreflightScreenCaptureAccess()
        let nowAccessibility = AXIsProcessTrusted()
        permissionState.update(screenRecording: nowScreenRec, accessibility: nowAccessibility)
        let nextState = permissionState
        if nextState.hasScreenRecording != prevState.hasScreenRecording
            || nextState.hasAccessibility != prevState.hasAccessibility
            || nextState.needsScreenRecordingRelaunch != prevState.needsScreenRecordingRelaunch
        {
            VelaDiagnosticLog.log(
                "permissions",
                "Updated screenRecording=\(nextState.hasScreenRecording) accessibility=\(nextState.hasAccessibility) needsRelaunch=\(nextState.needsScreenRecordingRelaunch) initialScreenRecording=\(nextState.initialScreenRecordingGranted)"
            )
        }
        withAnimation(VelaTheme.springSmooth) {
            hasScreenRecording = nextState.hasScreenRecording
            hasAccessibility = nextState.hasAccessibility
            needsScreenRecordingRelaunch = nextState.needsScreenRecordingRelaunch
            hasOpenedScreenRecordingSettings = nextState.hasOpenedScreenRecordingSettings
        }

        Task.detached(priority: .utility) { [weak self] in
            let available = HostSessionController.isScreenSharingAvailable()
            await MainActor.run { [weak self] in
                guard let self else { return }
                self.permissionState.updateScreenSharing(available)
                withAnimation(VelaTheme.springSmooth) {
                    self.hasScreenSharing = available
                }
            }
        }
    }

    private var shouldContinuePermissionPolling: Bool {
        if permissionState.shouldPollCorePermissions {
            return true
        }
        if let until = pollScreenSharingUntil, !hasScreenSharing, Date() < until {
            return true
        }
        return false
    }

    /// Starts 1s live TCC permission polling while the menu bar popover is visible and core
    /// permissions are missing (or briefly after the user opens Screen Sharing settings).
    func startPermissionPolling() {
        guard controller != nil else { return }
        stopPermissionPolling()
        guard shouldContinuePermissionPolling else { return }
        permissionPollTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled, let self else { return }
                self.pollPermissionsOnce()
                if !self.shouldContinuePermissionPolling {
                    self.permissionPollTask = nil
                    return
                }
            }
        }
    }

    func stopPermissionPolling() {
        permissionPollTask?.cancel()
        permissionPollTask = nil
    }

    func relaunchForPermissions() {
        guard isRunningFromAppBundle else {
            showFeedback(VelaAppL10n.string("menubar.feedback.relaunch_terminal_screen_recording"))
            return
        }
        VelaDiagnosticLog.log(
            "permissions",
            "User triggered relaunchForPermissions screenRecording=\(hasScreenRecording) accessibility=\(hasAccessibility) needsRelaunch=\(needsScreenRecordingRelaunch) bundle=\(Bundle.main.bundleURL.path)"
        )
        stopPermissionPolling()
        emergencyStopMonitor.stop()
        VelaGuideOverlayController.shared.teardown()
        bonjour?.stop()
        controller?.stop()
        if !VelaUpdater.relaunchBundle(at: Bundle.main.bundleURL) {
            showFeedback(VelaAppL10n.string("menubar.feedback.relaunch_failed"))
        }
    }

    func setLaunchAtLogin(_ enabled: Bool) {
        guard isRunningFromAppBundle else {
            launchAtLogin = false
            return
        }
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            launchAtLogin = SMAppService.mainApp.status == .enabled
        } catch {
            launchAtLogin = SMAppService.mainApp.status == .enabled
            showFeedback(VelaAppL10n.string("menubar.feedback.launch_at_login_failed"))
        }
    }

    static func formatGroupedPairingToken(_ raw: String) -> String {
        let cleaned = raw.filter { !$0.isWhitespace && $0 != "-" }
        guard !cleaned.isEmpty else { return "" }
        var groups: [String] = []
        var idx = cleaned.startIndex
        while idx < cleaned.endIndex {
            let next = cleaned.index(idx, offsetBy: 4, limitedBy: cleaned.endIndex) ?? cleaned.endIndex
            groups.append(String(cleaned[idx..<next]))
            idx = next
        }
        return groups.joined(separator: " ")
    }

    static func formatFingerprintTail8(_ raw: String) -> String? {
        let hexOnly = raw.filter(\.isHexDigit)
        guard hexOnly.count >= 8 else { return nil }
        let tail = String(hexOnly.suffix(8)).uppercased()
        let splitIdx = tail.index(tail.startIndex, offsetBy: 4)
        return "\(tail[..<splitIdx]) \(tail[splitIdx...])"
    }

    func copyPairingToken() {
        guard !pairingToken.isEmpty else {
            showFeedback(VelaAppL10n.string("menubar.feedback.pairing_code_expired"))
            return
        }
        copyToPasteboard(pairingToken, feedback: VelaAppL10n.string("menubar.feedback.pairing_token_copied"))
    }

    func revealPairingTokenTemporarily() {
        guard !pairingToken.isEmpty else {
            showFeedback(VelaAppL10n.string("menubar.feedback.pairing_code_expired"))
            return
        }
        pairingTokenRevealGeneration &+= 1
        let gen = pairingTokenRevealGeneration
        isPairingTokenRevealed = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 180) { [weak self] in
            guard let self, self.pairingTokenRevealGeneration == gen else { return }
            self.isPairingTokenRevealed = false
        }
    }

    func hidePairingToken() {
        pairingTokenRevealGeneration &+= 1
        isPairingTokenRevealed = false
    }

    func copyPairingJSON() {
        guard !pairingToken.isEmpty else {
            showFeedback(VelaAppL10n.string("menubar.feedback.pairing_code_expired"))
            return
        }
        copyToPasteboard(pairingInfo.toQRJSONString(), feedback: VelaAppL10n.string("menubar.feedback.pairing_code_copied"))
    }

    func copyFingerprint() {
        copyToPasteboard(fingerprint, feedback: VelaAppL10n.string("menubar.feedback.fingerprint_copied"))
    }

    func rotatePairingToken() {
        guard let newToken = controller?.rotatePairingToken(), !newToken.isEmpty else {
            pairingToken = ""
            lastQRPayload = ""
            qrImage = nil
            isQRExpanded = false
            isSettingsQRRevealed = false
            isPairingTokenRevealed = false
            showFeedback(VelaAppL10n.string("menubar.feedback.refresh_code_failed"))
            return
        }
        pairingToken = newToken
        let payload = pairingInfo.toQRJSONString()
        lastQRPayload = payload
        qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        showFeedback(VelaAppL10n.string("menubar.feedback.refresh_code_success"))
    }

    func revokeAllAuthorizedPeers() {
        guard let newToken = controller?.revokeAllAuthorizedPeers(), !newToken.isEmpty else {
            pairingToken = ""
            lastQRPayload = ""
            qrImage = nil
            isQRExpanded = false
            isSettingsQRRevealed = false
            isPairingTokenRevealed = false
            showFeedback(VelaAppL10n.string("menubar.feedback.revoke_all_failed"))
            return
        }
        pairingToken = newToken
        authorizedPeerCount = controller?.authorizedPeerCount ?? 0
        isSettingsQRRevealed = false
        isPairingTokenRevealed = false
        let payload = pairingInfo.toQRJSONString()
        lastQRPayload = payload
        qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        showFeedback(VelaAppL10n.string("menubar.feedback.revoke_all_success"))
    }

    func revealSettingsQRTemporarily() {
        isSettingsQRRevealed = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 180) { [weak self] in
            guard let self, self.authorizedPeerCount > 0 else { return }
            self.isSettingsQRRevealed = false
        }
    }

    func openDesktopViewer() {
        VelaDesktopViewerWindowController.shared.show(localHostFingerprint: fingerprint)
    }

    func openScreenRecordingSettings() {
        permissionState.markOpenedScreenRecordingSettings()
        withAnimation(VelaTheme.springSmooth) {
            hasOpenedScreenRecordingSettings = permissionState.hasOpenedScreenRecordingSettings
        }
        startPermissionPolling()
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
            NSWorkspace.shared.open(url)
        }
    }

    func openAccessibilitySettings() {
        startPermissionPolling()
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
    }

    func openScreenSharingSettings() {
        pollScreenSharingUntil = Date().addingTimeInterval(60)
        startPermissionPolling()
        if let url = URL(string: "x-apple.systempreferences:com.apple.Sharing-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    func setLocalInteractiveSessionActive(_ active: Bool, onEmergencyStop: (@Sendable () -> Void)? = nil) {
        isLocalInteractiveSessionActive = active
        if let onEmergencyStop {
            controller?.onLocalEmergencyStop = onEmergencyStop
        } else if !active {
            controller?.onLocalEmergencyStop = nil
        }
        controller?.setLocalInteractiveSessionActive(active)
        syncEmergencyStopMonitor()
    }

    private func syncEmergencyStopMonitor() {
        let onTrigger: (Set<EmergencyStopScope>) -> Void = { [weak self] scopes in
            self?.emergencyStopAgent(triggeredScopes: scopes)
        }
        emergencyStopMonitor.setScopeActive(.remoteAgent, active: isAgentConnected, onTrigger: onTrigger)
        emergencyStopMonitor.setScopeActive(.localInteractive, active: isLocalInteractiveSessionActive, onTrigger: onTrigger)
    }

    func stopControlling() {
        if isAgentConnected || isLocalInteractiveSessionActive {
            emergencyStopAgent()
            return
        }
        emergencyStopMonitor.stop()
        VelaGuideOverlayController.shared.teardown()
        controller?.disconnectActiveClient()
        connectedClient = nil
        isAgentConnected = false
        isLocalInteractiveSessionActive = false
        activePeerId = nil
        showFeedback(VelaAppL10n.string("menubar.feedback.remote_stopped"))
    }

    func emergencyStopAgent(triggeredScopes: Set<EmergencyStopScope> = [.remoteAgent, .localInteractive]) {
        // Step (a) <5ms: unmount Double-Esc hook & clear local HUD synchronously on MainActor
        emergencyStopMonitor.stop()
        VelaGuideOverlayController.shared.teardown()

        // Step (b) <50ms: cancel queued inputs, flush AgentError("EMERGENCY_STOP") on Stream 0, then close
        let outcome = controller?.emergencyStopSession()
        let stoppedRemote = triggeredScopes.contains(.remoteAgent) || (outcome?.hadRemoteSession ?? false) || isAgentConnected
        let stoppedLocal = triggeredScopes.contains(.localInteractive) || (outcome?.hadLocalInteractiveSession ?? false) || isLocalInteractiveSessionActive

        if stoppedRemote {
            connectedClient = nil
            isAgentConnected = false
            activePeerId = nil
        }
        isLocalInteractiveSessionActive = false

        if stoppedRemote && stoppedLocal {
            showFeedback(VelaAppL10n.string("menubar.feedback.esc_stopped_both"))
        } else if stoppedRemote {
            showFeedback(VelaAppL10n.string("menubar.feedback.esc_stopped_agent"))
        } else {
            showFeedback(VelaAppL10n.string("menubar.feedback.esc_stopped_local"))
        }
    }

    func setActivePermissionTier(_ tier: VelaClientPermissionTier) {
        if controller?.setActiveClientPermissionTier(tier) == true {
            activePermissionTier = tier
            showFeedback(VelaAppL10n.format("menubar.feedback.tier_switched_format", tier.displayTitle))
        } else {
            showFeedback(VelaAppL10n.string("menubar.feedback.tier_unsupported"))
        }
    }

    func returnAllWindows() {
        controller?.returnAllWindowsNow()
        showFeedback(VelaAppL10n.string("menubar.feedback.windows_restored"))
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(350))
            self?.syncContextualDisplayState()
        }
    }

    func teardownVirtualDisplay() {
        controller?.teardownVirtualDisplayNow()
        showFeedback(VelaAppL10n.string("menubar.feedback.virtual_display_reclaimed"))
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(350))
            self?.syncContextualDisplayState()
        }
    }

    func sendFileToPhone() {
        guard connectedClient != nil, let controller else {
            showFeedback(VelaAppL10n.string("menubar.feedback.connect_phone_first"))
            return
        }
        let panel = NSOpenPanel()
        panel.title = VelaAppL10n.string("menubar.file_panel.title")
        panel.prompt = VelaAppL10n.string("menubar.file_panel.prompt")
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false

        NSApplication.shared.activate()
        guard panel.runModal() == .OK, let url = panel.url else { return }

        let filename = ProtocolCodec.sanitizeFilename(url.lastPathComponent)
        isSendingFile = true
        showFeedback(VelaAppL10n.format("menubar.feedback.preparing_file_format", filename))
        controller.sendFileToClient(url: url) { [weak self] result in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.isSendingFile = false
                switch result {
                case .success:
                    self.showFeedback(VelaAppL10n.format("menubar.feedback.sending_file_format", filename))
                case let .failure(err):
                    self.showFeedback(VelaAppL10n.format("menubar.feedback.send_file_failed_format", err.localizedDescription))
                }
            }
        }
    }

    func openSettings(tab: VelaSettingsTab) {
        VelaSettingsWindowController.shared.show(tab: tab, model: self)
    }

    func quitApp() {
        emergencyStopMonitor.stop()
        VelaGuideOverlayController.shared.teardown()
        bonjour?.stop()
        controller?.stop()
        NSApplication.shared.terminate(nil)
    }

    private func copyToPasteboard(_ text: String, feedback: String) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        showFeedback(feedback)
    }

    private func showFeedback(_ message: String) {
        feedbackTask?.cancel()
        feedbackText = message
        feedbackTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(2))
            guard !Task.isCancelled else { return }
            self?.feedbackText = nil
        }
    }
}

// MARK: - Lean 3-Layer Editorial Menu Bar Popover (340pt wide)

struct VelaMenuBarPopoverView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @ObservedObject var updateStore: VelaUpdateStore
    var extensionSlots: [VelaMenuBarExtensionSlot] = VelaMenuBarExtensionRegistry.slots
    var onSizeChange: ((CGFloat) -> Void)? = nil

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    init(
        model: VelaMenuBarViewModel,
        extensionSlots: [VelaMenuBarExtensionSlot] = VelaMenuBarExtensionRegistry.slots,
        onSizeChange: ((CGFloat) -> Void)? = nil
    ) {
        self.model = model
        self.updateStore = model.updateStore
        self.extensionSlots = extensionSlots
        self.onSizeChange = onSizeChange
    }

    var body: some View {
        VStack(spacing: 0) {
            headerSection

            VelaHairline()

            VStack(spacing: 10) {
                if let feedback = model.feedbackText {
                    inlineFeedbackBanner(feedback)
                }

                // Layer 1: Status / Active Connection / Emergency Stop + Contextual Recovery & Single-Step Permission Fix
                if model.isConnected {
                    connectedSessionCard
                } else {
                    systemReadinessCard
                }

                if model.hasContextualDisplayRecovery {
                    contextualDisplayRecoveryRow
                }

                // Layer 2: This Computer Pairing + Other Computers + Clean Extension Hook
                if model.isConnected {
                    collapsedPairingWhileConnectedCard
                } else {
                    pairingCard
                }

                otherComputersRow

                ForEach(extensionSlots) { slot in
                    slot.makeView()
                }
            }
            .padding(12)
            .background(palette.canvasBg)

            VelaHairline()

            // Layer 3: Lean Footer ("设置…" / "退出")
            footerSection
        }
        .frame(width: 340)
        .fixedSize(horizontal: false, vertical: true)
        .background(palette.sidebarBg)
        .animation(VelaTheme.springSmooth, value: model.connectedClient)
        .animation(VelaTheme.springSmooth, value: model.feedbackText)
        .animation(VelaTheme.springSmooth, value: model.missingPermissionCount)
        .animation(VelaTheme.springSmooth, value: model.needsScreenRecordingRelaunch)
        .animation(VelaTheme.springSmooth, value: model.hasActiveVirtualDisplay)
        .animation(VelaTheme.springSmooth, value: model.pulledWindowCount)
        .animation(VelaTheme.springSmooth, value: model.isQRExpanded)
        .animation(VelaTheme.springSmooth, value: model.isConnectionDetailsExpanded)
        .background(
            GeometryReader { proxy in
                Color.clear
                    .onAppear { onSizeChange?(proxy.size.height) }
                    .onChange(of: proxy.size.height) { _, newHeight in
                        onSizeChange?(newHeight)
                    }
            }
        )
    }

    // MARK: - Header

    private var headerSection: some View {
        HStack(spacing: 9) {
            VelaEmblemView(size: 24)
                .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.30 : 0.10), radius: 3, y: 1)

            VStack(alignment: .leading, spacing: 1.5) {
                HStack(spacing: 6) {
                    Text("Vela")
                        .font(.system(size: 14, weight: .bold))
                        .foregroundStyle(palette.inkPrimary)

                    Text("v\(model.appVersion)")
                        .font(.system(size: 10, weight: .medium, design: .monospaced))
                        .foregroundStyle(palette.inkSecondary)
                        .lineLimit(1)
                        .fixedSize()
                        .padding(.horizontal, 5.5)
                        .padding(.vertical, 1.5)
                        .background(palette.wellBg, in: Capsule(style: .continuous))
                        .help("Vela v\(model.appVersion) (build \(model.appBuild))")
                }

                HStack(spacing: 5) {
                    Circle()
                        .fill(headerStatusDotColor)
                        .frame(width: 6, height: 6)

                    Text(headerStatusText)
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(headerStatusTextColor)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }

            Spacer(minLength: 4)

            Button {
                model.refreshStatus()
            } label: {
                Image(systemName: "arrow.clockwise")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(palette.inkSecondary)
                    .frame(width: 26, height: 26)
                    .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                            .strokeBorder(palette.wellBorder, lineWidth: 1)
                    )
            }
            .buttonStyle(.plain)
            .help(VelaAppL10n.string("menubar.help.refresh_status"))
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(palette.sidebarBg)
    }

    private var headerStatusDotColor: Color {
        if let step = model.nextCriticalPermissionStep {
            return step == .relaunchForScreenRecording ? palette.accent : palette.amber
        }
        if model.isConnected {
            return palette.green
        }
        return palette.accent
    }

    private var headerStatusTextColor: Color {
        if let step = model.nextCriticalPermissionStep {
            return step == .relaunchForScreenRecording ? palette.accent : palette.amber
        }
        if model.isConnected {
            return palette.green
        }
        return palette.inkSecondary
    }

    private var headerStatusText: String {
        if let step = model.nextCriticalPermissionStep {
            return step.shortHeaderStatus
        }
        if model.isConnected {
            return model.isAgentConnected
                ? VelaAppL10n.format("menubar.status.agent_connected_format", model.activePermissionTier.displayTitle)
                : VelaAppL10n.string("menubar.status.controlling")
        }
        return VelaAppL10n.string("menubar.status.waiting_scan")
    }

    private func inlineFeedbackBanner(_ text: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 11))
                .foregroundStyle(palette.green)
            Text(text)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(palette.inkPrimary)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(palette.greenSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    // MARK: - Connected Unified Status Card

    private var connectedSessionCard: some View {
        let clientName = model.connectedClient ?? VelaAppL10n.string("menubar.connected.default_device")
        return VelaEditorialCard(padding: 12) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: model.isAgentConnected ? "cpu" : "iphone.gen3")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(model.corePermissionsGranted ? (model.isAgentConnected ? palette.accent : palette.green) : palette.amber)
                        .frame(width: 26, height: 26)
                        .background(
                            model.corePermissionsGranted ? (model.isAgentConnected ? palette.accentSoft : palette.greenSoft) : palette.amberSoft,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                        )

                    VStack(alignment: .leading, spacing: 1.5) {
                        Text(model.isAgentConnected ? VelaAppL10n.format("menubar.connected.agent_prefix_format", clientName) : clientName)
                            .font(.system(size: 13, weight: .bold))
                            .foregroundStyle(palette.inkPrimary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Text(model.isAgentConnected
                             ? VelaAppL10n.string("menubar.connected.esc_hint")
                             : (model.corePermissionsGranted ? VelaAppL10n.string("menubar.connected.ready_hint") : VelaAppL10n.string("menubar.connected.current_device")))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(palette.inkSecondary)
                            .lineLimit(1)
                    }

                    Spacer(minLength: 4)

                    Button {
                        model.stopControlling()
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "stop.circle.fill")
                                .font(.system(size: 10.5, weight: .semibold))
                            Text(model.isAgentConnected ? VelaAppL10n.string("menubar.connected.emergency_disconnect") : VelaAppL10n.string("menubar.connected.stop_control"))
                                .font(.system(size: 11, weight: .semibold))
                        }
                        .foregroundStyle(colorScheme == .dark ? Color(hex: 0xFFA3A3) : palette.red)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(
                            colorScheme == .dark ? Color(hex: 0xFF7A7A, opacity: 0.16) : palette.redSoft,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 7, style: .continuous)
                                .strokeBorder(palette.red.opacity(colorScheme == .dark ? 0.36 : 0.22), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }

                if model.isAgentConnected {
                    VStack(alignment: .leading, spacing: 5) {
                        Text(VelaAppL10n.string("menubar.connected.ai_tier_title"))
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(palette.inkSecondary)

                        HStack(spacing: 5) {
                            ForEach(VelaClientPermissionTier.allCases, id: \.self) { tier in
                                let selected = model.activePermissionTier == tier
                                Button {
                                    model.setActivePermissionTier(tier)
                                } label: {
                                    Text(tier.displayTitle)
                                        .font(.system(size: 10.5, weight: selected ? .bold : .medium))
                                        .foregroundStyle(selected ? palette.primaryCtaInk : palette.inkPrimary)
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 5)
                                        .background(
                                            selected ? palette.primaryCtaFill : palette.wellBg,
                                            in: RoundedRectangle(cornerRadius: 6.5, style: .continuous)
                                        )
                                        .overlay(
                                            RoundedRectangle(cornerRadius: 6.5, style: .continuous)
                                                .strokeBorder(selected ? Color.clear : palette.wellBorder, lineWidth: 1)
                                        )
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }

                if let step = model.nextCriticalPermissionStep {
                    singleCriticalPermissionBanner(step: step)
                } else {
                    Button {
                        model.sendFileToPhone()
                    } label: {
                        HStack(spacing: 6) {
                            if model.isSendingFile {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "paperplane.fill")
                                    .font(.system(size: 10.5, weight: .semibold))
                                    .foregroundStyle(palette.accent)
                            }
                            Text(model.isSendingFile ? VelaAppL10n.string("menubar.file.sending") : VelaAppL10n.string("menubar.file.send_to_phone"))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            Image(systemName: "chevron.right")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 7)
                        .padding(.horizontal, 10)
                        .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(palette.wellBorder, lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isSendingFile)
                }
            }
        }
    }

    private var collapsedPairingWhileConnectedCard: some View {
        VelaEditorialCard(padding: 11) {
            VStack(alignment: .leading, spacing: 9) {
                Button {
                    withAnimation(VelaTheme.springSmooth) {
                        model.isQRExpanded.toggle()
                    }
                } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "qrcode")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.inkSecondary)
                        Text(VelaAppL10n.string("menubar.pairing.section_toggle"))
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Spacer(minLength: 4)
                        Image(systemName: model.isQRExpanded ? "chevron.up" : "chevron.down")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(palette.inkTertiary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if model.isQRExpanded {
                    VelaHairline()
                    qrScanRow
                    pairingSecondaryActionsRow
                    VelaHairline()
                    connectionDetailsDisclosure
                }
            }
        }
    }

    // MARK: - Pairing Card (This Computer)

    private var pairingCard: some View {
        VelaEditorialCard(
            title: VelaAppL10n.string("menubar.pairing.card_title"),
            icon: "qrcode",
            padding: 12,
            trailing: {
                if !model.tailscaleIp.isEmpty {
                    VelaStatusPill(text: VelaAppL10n.string("settings.network.badge.remote_ready"), tone: .accent, icon: "globe")
                } else if !model.lanIp.isEmpty {
                    VelaStatusPill(text: VelaAppL10n.string("menubar.pairing.lan_ready"), tone: .green, showDot: true)
                }
            }
        ) {
            VStack(alignment: .leading, spacing: 10) {
                if model.isQRExpanded {
                    qrScanRow
                }

                pairingSecondaryActionsRow

                VelaHairline()

                connectionDetailsDisclosure
            }
        }
    }

    private var qrScanRow: some View {
        HStack(alignment: .center, spacing: 12) {
            if let qr = model.qrImage {
                Image(nsImage: qr)
                    .interpolation(.none)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 112, height: 112)
                    .padding(6)
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                            .strokeBorder(palette.wellBorder, lineWidth: 1)
                    )
            } else {
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(palette.wellBg)
                    .frame(width: 124, height: 124)
                    .overlay(
                        Text(VelaAppL10n.string("menubar.pairing.qr_unavailable"))
                            .font(.system(size: 10.5))
                            .foregroundStyle(palette.inkTertiary)
                    )
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(VelaAppL10n.string("menubar.pairing.scan_prompt"))
                    .font(.system(size: 13, weight: .bold))
                    .foregroundStyle(palette.inkPrimary)
                    .fixedSize(horizontal: false, vertical: true)

                Text(VelaAppL10n.string("menubar.pairing.one_time_note"))
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(palette.amber)
                    .fixedSize(horizontal: false, vertical: true)

                Button {
                    model.rotatePairingToken()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "arrow.triangle.2.circlepath")
                            .font(.system(size: 9.5, weight: .semibold))
                        Text(VelaAppL10n.string("settings.pairing.refresh_code"))
                            .font(.system(size: 10.5, weight: .semibold))
                    }
                    .foregroundStyle(palette.accent)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4.5)
                    .background(palette.accentSoft, in: Capsule(style: .continuous))
                }
                .buttonStyle(.plain)
                .help(VelaAppL10n.string("menubar.pairing.refresh_help"))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var pairingSecondaryActionsRow: some View {
        HStack(spacing: 7) {
            Button {
                withAnimation(VelaTheme.springSmooth) {
                    model.isQRExpanded.toggle()
                }
            } label: {
                HStack(spacing: 4.5) {
                    Image(systemName: model.isQRExpanded ? "chevron.up" : "qrcode")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text(model.isQRExpanded ? VelaAppL10n.string("menubar.pairing.collapse_qr") : VelaAppL10n.string("menubar.pairing.expand_qr"))
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundStyle(palette.inkPrimary)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 6)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(palette.wellBorder, lineWidth: 1)
                )
            }
            .buttonStyle(.plain)

            Button {
                model.copyPairingJSON()
            } label: {
                HStack(spacing: 4.5) {
                    Image(systemName: "doc.on.doc")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text(VelaAppL10n.string("settings.pairing.copy_code"))
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundStyle(palette.inkPrimary)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 6)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(palette.wellBorder, lineWidth: 1)
                )
            }
            .buttonStyle(.plain)
        }
    }

    private var connectionDetailsDisclosure: some View {
        VStack(alignment: .leading, spacing: 7) {
            Button {
                withAnimation(VelaTheme.springSmooth) {
                    model.isConnectionDetailsExpanded.toggle()
                }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "network")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(palette.inkTertiary)
                    Text(VelaAppL10n.string("menubar.details.title"))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(palette.inkSecondary)
                    Spacer(minLength: 4)
                    Text(model.isConnectionDetailsExpanded ? VelaAppL10n.string("common.collapse") : VelaAppL10n.string("menubar.details.summary"))
                        .font(.system(size: 10))
                        .foregroundStyle(palette.inkTertiary)
                    Image(systemName: model.isConnectionDetailsExpanded ? "chevron.up" : "chevron.down")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.inkTertiary)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if model.isConnectionDetailsExpanded {
                VStack(spacing: 4.5) {
                    addressLine(label: "UDP", value: ":\(model.port)\(model.isBonjourPublished ? VelaAppL10n.string("menubar.details.mdns_suffix") : "")")
                    addressLine(label: "LAN", value: model.lanIp.isEmpty ? VelaAppL10n.string("common.not_detected") : model.lanIp)
                    if !model.tailscaleIp.isEmpty {
                        addressLine(label: "TS", value: model.tailscaleIp)
                    }
                    HStack(spacing: 6) {
                        Text(VelaAppL10n.string("menubar.details.fingerprint_label"))
                            .font(.system(size: 10, weight: .semibold, design: .monospaced))
                            .foregroundStyle(palette.inkTertiary)
                            .frame(width: 28, alignment: .leading)
                        Text(model.shortFingerprint)
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(palette.inkPrimary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        Button {
                            model.copyFingerprint()
                        } label: {
                            Image(systemName: "doc.on.doc")
                                .font(.system(size: 10))
                                .foregroundStyle(palette.accent)
                        }
                        .buttonStyle(.plain)
                        .help(VelaAppL10n.string("menubar.details.copy_fingerprint_help"))
                    }
                }
                .padding(.horizontal, 9)
                .padding(.vertical, 7)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
        }
    }

    private func addressLine(label: String, value: String) -> some View {
        HStack(spacing: 6) {
            Text(label)
                .font(.system(size: 10, weight: .semibold, design: .monospaced))
                .foregroundStyle(palette.inkTertiary)
                .frame(width: 28, alignment: .leading)
            Text(value)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 0)
        }
    }

    // MARK: - System Readiness Card (Collapsed When Granted; Single Critical Fix When Missing)

    private var systemReadinessCard: some View {
        VelaEditorialCard(padding: 11) {
            if let step = model.nextCriticalPermissionStep {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 6) {
                        Image(
                            systemName: step == .relaunchForScreenRecording
                                ? "arrow.clockwise.circle.fill"
                                : "exclamationmark.shield.fill"
                        )
                        .font(.system(size: 12))
                        .foregroundStyle(step == .relaunchForScreenRecording ? palette.accent : palette.amber)
                        Text(
                            step == .relaunchForScreenRecording
                                ? VelaAppL10n.string("menubar.perms.relaunch_ready_title")
                                : VelaAppL10n.string("menubar.perms.pending_title")
                        )
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Spacer(minLength: 4)
                        if model.missingCorePermissionCount > 0 {
                            VelaStatusPill(
                                text: VelaAppL10n.format("menubar.perms.missing_count_format", model.missingCorePermissionCount),
                                tone: .amber
                            )
                        }
                        Button {
                            withAnimation(VelaTheme.springSmooth) {
                                model.isPermissionsExpanded.toggle()
                            }
                        } label: {
                            Image(systemName: model.isPermissionsExpanded ? "chevron.up" : "chevron.down")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                                .frame(width: 20, height: 20)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help(VelaAppL10n.string("menubar.perms.view_all_help"))
                    }

                    singleCriticalPermissionBanner(step: step)

                    if model.isPermissionsExpanded {
                        VelaHairline()
                        permissionRow(title: VelaAppL10n.string("menubar.perms.screen_recording"), granted: model.hasScreenRecording, action: model.openScreenRecordingSettings)
                        permissionRow(title: VelaAppL10n.string("menubar.perms.accessibility"), granted: model.hasAccessibility, action: model.openAccessibilitySettings)
                        VelaHairline()
                        contextualScreenSharingRow
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    Button {
                        withAnimation(VelaTheme.springSmooth) {
                            model.isPermissionsExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "checkmark.shield.fill")
                                .font(.system(size: 12.5))
                                .foregroundStyle(palette.green)
                            Text(VelaAppL10n.string("menubar.perms.ready_title"))
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            Text(VelaAppL10n.string("menubar.perms.ready_count"))
                                .font(.system(size: 10, weight: .semibold, design: .monospaced))
                                .foregroundStyle(palette.green)
                                .padding(.horizontal, 6.5)
                                .padding(.vertical, 2)
                                .background(palette.greenSoft, in: Capsule(style: .continuous))
                            Image(systemName: model.isPermissionsExpanded ? "chevron.up" : "chevron.down")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if model.isPermissionsExpanded {
                        VelaHairline()
                        permissionRow(title: VelaAppL10n.string("menubar.perms.screen_recording"), granted: true, action: model.openScreenRecordingSettings)
                        permissionRow(title: VelaAppL10n.string("menubar.perms.accessibility"), granted: true, action: model.openAccessibilitySettings)
                        VelaHairline()
                        contextualScreenSharingRow
                    }
                }
            }
        }
    }

    private func singleCriticalPermissionBanner(step: VelaMenuBarPermissionStep) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 7) {
                Image(systemName: step.icon)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(step == .relaunchForScreenRecording ? palette.accent : palette.amber)
                    .padding(.top, 1)
                VStack(alignment: .leading, spacing: 2) {
                    Text(step.title)
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.inkPrimary)
                        .fixedSize(horizontal: false, vertical: true)
                    Text(step.detail)
                        .font(.system(size: 10.5))
                        .foregroundStyle(palette.inkSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(9)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                step == .relaunchForScreenRecording ? palette.accentSoft : palette.amberSoft,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )

            Button {
                model.performPermissionStep(step)
            } label: {
                Text(step.ctaTitle)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.primaryCtaInk)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7)
                    .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            .buttonStyle(.plain)

            if step == .grantScreenRecording && model.shouldOfferManualRelaunchFallback {
                Button {
                    model.relaunchForPermissions()
                } label: {
                    Text(VelaAppL10n.string("menubar.perms.manual_relaunch_fallback"))
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(palette.accent)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private var contextualScreenSharingRow: some View {
        HStack(spacing: 6) {
            Image(systemName: "lock.open.display")
                .font(.system(size: 10.5))
                .foregroundStyle(model.hasScreenSharing ? palette.green : palette.inkTertiary)
            VStack(alignment: .leading, spacing: 1) {
                Text(VelaAppL10n.string("menubar.perms.screen_sharing_optional"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(palette.inkPrimary)
                Text(VelaAppL10n.string("menubar.perms.screen_sharing_hint"))
                    .font(.system(size: 9.5))
                    .foregroundStyle(palette.inkTertiary)
            }
            Spacer(minLength: 4)
            if model.hasScreenSharing {
                Text(VelaAppL10n.string("common.enabled"))
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(palette.green)
            } else {
                Button(VelaAppL10n.string("common.settings")) {
                    model.openScreenSharingSettings()
                }
                .buttonStyle(.plain)
                .font(.system(size: 10.5, weight: .medium))
                .foregroundStyle(palette.inkSecondary)
                .padding(.horizontal, 7.5)
                .padding(.vertical, 3)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            }
        }
    }

    private func permissionRow(title: String, granted: Bool, action: @escaping () -> Void) -> some View {
        HStack(spacing: 6) {
            Circle()
                .fill(granted ? palette.green : palette.amber)
                .frame(width: 6, height: 6)
            Text(title)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(palette.inkPrimary)
            Spacer(minLength: 4)
            if granted {
                Text(VelaAppL10n.string("common.ready"))
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(palette.green)
            } else {
                Button {
                    action()
                } label: {
                    Text(VelaAppL10n.string("menubar.perms.go_enable"))
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(palette.amber)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3.5)
                        .background(palette.amberSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
            }
        }
    }

    // MARK: - Contextual Virtual Display / Pulled Windows Recovery (Hidden When Idle)

    private var contextualDisplayRecoveryRow: some View {
        HStack(spacing: 8) {
            if model.pulledWindowCount > 0 {
                quickActionButton(
                    title: VelaAppL10n.format("menubar.actions.restore_windows_count_format", model.pulledWindowCount),
                    icon: "macwindow.on.rectangle"
                ) {
                    model.returnAllWindows()
                }
            }
            if model.hasActiveVirtualDisplay {
                quickActionButton(
                    title: VelaAppL10n.string("menubar.actions.reclaim_virtual_display"),
                    icon: "rectangle.on.rectangle.slash"
                ) {
                    model.teardownVirtualDisplay()
                }
            }
        }
    }

    // MARK: - Layer 2: Other Computers Entry

    private var otherComputersRow: some View {
        Button {
            model.openDesktopViewer()
        } label: {
            HStack(spacing: 8) {
                Image(systemName: "display.2")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.accent)
                    .frame(width: 24, height: 24)
                    .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 6.5, style: .continuous))

                VStack(alignment: .leading, spacing: 1) {
                    Text(VelaAppL10n.string("menubar.actions.connect_other"))
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.inkPrimary)
                    Text(VelaAppL10n.string("menubar.actions.connect_other_sub"))
                        .font(.system(size: 10))
                        .foregroundStyle(palette.inkTertiary)
                }

                Spacer(minLength: 4)

                Image(systemName: "chevron.right")
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(palette.inkTertiary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .padding(.horizontal, 10)
            .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .strokeBorder(palette.cardBorder, lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
    }

    private func quickActionButton(title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(palette.accent)
                Text(title)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(palette.inkPrimary)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 7.5)
            .padding(.horizontal, 8)
            .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .strokeBorder(palette.cardBorder, lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
    }

    // MARK: - Layer 3: Lean Footer ("设置…" / "退出")

    private var footerSection: some View {
        HStack(spacing: 6) {
            footerButton(title: VelaAppL10n.string("menubar.footer.settings"), icon: "gearshape") {
                model.openSettings(tab: .general)
            }

            if updateStore.hasAvailableUpdate {
                Button {
                    model.openSettings(tab: .about)
                } label: {
                    VelaStatusPill(text: VelaAppL10n.string("menubar.footer.update_available"), tone: .amber, showDot: true)
                }
                .buttonStyle(.plain)
                .help(VelaAppL10n.string("menubar.footer.update_available_help"))
            }

            Spacer(minLength: 4)

            Button {
                model.quitApp()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "power")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text(VelaAppL10n.string("common.quit"))
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundStyle(palette.inkSecondary)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8.5)
        .background(palette.sidebarBg)
    }

    private func footerButton(
        title: String,
        icon: String,
        showBadgeDot: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 4.5) {
                Image(systemName: icon)
                    .font(.system(size: 11))
                    .foregroundStyle(palette.inkSecondary)
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(palette.inkPrimary)
                if showBadgeDot {
                    Circle()
                        .fill(palette.amber)
                        .frame(width: 6, height: 6)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}

// MARK: - Menu Bar App Delegate

@MainActor
final class VelaMenuBarAppDelegate: NSObject, NSApplicationDelegate, NSPopoverDelegate {
    private let controller: HostSessionController
    private let bonjour: VelaBonjourAdvertiser
    private let model: VelaMenuBarViewModel
    private var statusItem: NSStatusItem?
    private let popover = NSPopover()

    init(
        controller: HostSessionController,
        bonjour: VelaBonjourAdvertiser,
        port: UInt16,
        fingerprint: String
    ) {
        self.controller = controller
        self.bonjour = bonjour
        self.model = VelaMenuBarViewModel(
            controller: controller,
            bonjour: bonjour,
            port: port,
            fingerprint: fingerprint
        )
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = item.button {
            let icon = VelaMenuBarIcon.templateImage()
            button.image = icon
            button.imagePosition = .imageOnly
            button.toolTip = "Vela"
            button.target = self
            button.action = #selector(togglePopover(_:))
        }
        statusItem = item

        popover.behavior = .transient
        popover.animates = true
        popover.delegate = self
        let rootView = VelaMenuBarPopoverView(model: model) { [weak self] newHeight in
            guard let self, newHeight > 40 else { return }
            let target = NSSize(width: 340, height: ceil(newHeight))
            if abs(self.popover.contentSize.height - target.height) > 1 {
                self.popover.contentSize = target
            }
        }
        let hosting = NSHostingController(rootView: rootView)
        popover.contentViewController = hosting
        popover.contentSize = NSSize(width: 340, height: 470)
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        model.pollPermissionsOnce()
    }

    func applicationWillTerminate(_ notification: Notification) {
        model.stopPermissionPolling()
        bonjour.stop()
        controller.stop()
    }

    func popoverWillShow(_ notification: Notification) {
        model.pollPermissionsOnce()
        model.startPermissionPolling()
    }

    func popoverDidClose(_ notification: Notification) {
        model.stopPermissionPolling()
    }

    @objc private func togglePopover(_ sender: Any?) {
        guard let button = statusItem?.button else { return }
        if popover.isShown {
            popover.performClose(sender)
            model.stopPermissionPolling()
        } else {
            model.refreshStatus()
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
            model.startPermissionPolling()
            NSApplication.shared.activate()
        }
    }
}

// MARK: - Menu Bar Template Icon

@MainActor
enum VelaMenuBarIcon {
    /// Crisp 18pt macOS menu bar template icon matching `docs/brand/vela-menubar-template.svg`.
    static func templateImage() -> NSImage {
        let img = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
            NSColor.black.setFill()

            let sail = NSBezierPath()
            sail.move(to: NSPoint(x: 6.81, y: 1.30))
            sail.line(to: NSPoint(x: 11.56, y: 5.40))
            sail.line(to: NSPoint(x: 14.59, y: 9.64))
            sail.line(to: NSPoint(x: 12.17, y: 12.81))
            sail.line(to: NSPoint(x: 8.39, y: 11.97))
            sail.line(to: NSPoint(x: 4.81, y: 11.64))
            sail.line(to: NSPoint(x: 6.44, y: 5.91))
            sail.close()
            sail.fill()

            let hull = NSBezierPath()
            hull.move(to: NSPoint(x: 2.25, y: 13.88))
            hull.line(to: NSPoint(x: 9.47, y: 14.11))
            hull.line(to: NSPoint(x: 15.75, y: 13.13))
            hull.line(to: NSPoint(x: 13.47, y: 15.41))
            hull.line(to: NSPoint(x: 10.54, y: 16.11))
            hull.line(to: NSPoint(x: 5.13, y: 16.30))
            hull.close()
            hull.fill()

            return true
        }
        img.isTemplate = true
        img.accessibilityDescription = "Vela"
        return img
    }
}

// MARK: - Offscreen 2x PNG UI Preview Renderer (--render-ui-previews)

@MainActor
enum VelaUIPreviewRenderer {
    static func renderAll(to outputDir: URL) throws {
        // Initialize NSApplication in prohibited/accessory mode so AppKit fonts & symbols work headless
        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)

        try FileManager.default.createDirectory(at: outputDir, withIntermediateDirectories: true)

        // 1. Popover Light (Idle, QR expanded, all permissions ready, NO contextual virtual-display noise)
        let popoverLightModel = VelaMenuBarViewModel.makePreview(
            connectedClient: nil,
            hasScreenRecording: true,
            hasAccessibility: true,
            hasScreenSharing: true,
            hasActiveVirtualDisplay: false,
            pulledWindowCount: 0,
            isQRExpanded: true
        )
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: popoverLightModel)
                .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("popover_light.png")
        )

        // 2. Popover Dark (Connected client, missing Accessibility -> single critical CTA, active virtual display + pulled windows)
        let sampleUpdate = VelaReleaseManifest(
            version: "0.9.1",
            build: "69",
            url: URL(string: "https://github.com/Surfire/Vela/releases/download/v0.9.1/Vela-0.9.1.zip")!,
            sha256: String(repeating: "0", count: 64),
            notes: "Stable release"
        )
        let popoverDarkModel = VelaMenuBarViewModel.makePreview(
            connectedClient: "Android-Client",
            hasScreenRecording: true,
            hasAccessibility: false,
            hasScreenSharing: true,
            hasActiveVirtualDisplay: true,
            pulledWindowCount: 2,
            isQRExpanded: false,
            availableRelease: sampleUpdate,
            statusMessage: VelaAppL10n.string("menubar.preview.new_version_sample")
        )
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: popoverDarkModel)
                .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("popover_dark.png")
        )

        // 3. Popover Light Missing Permissions (Idle, highlights ONLY the single most critical next fix)
        let missingPermModel = VelaMenuBarViewModel.makePreview(
            connectedClient: nil,
            hasScreenRecording: false,
            hasAccessibility: false,
            hasScreenSharing: false,
            hasActiveVirtualDisplay: false,
            pulledWindowCount: 0,
            isQRExpanded: false
        )
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: missingPermModel)
                .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("popover_missing_perm_light.png")
        )

        // 4. Settings Light & Dark — General tab (660pt width, natural height >= 540pt so nothing is squashed)
        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverLightModel,
                navigation: VelaSettingsNavigationState(selectedTab: .general),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("settings_light.png")
        )

        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverDarkModel,
                navigation: VelaSettingsNavigationState(selectedTab: .general),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("settings_dark.png")
        )

        // 5. Settings Network & Pairing tab (Light & Dark, natural unclipped height matching ScrollView)
        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverLightModel,
                navigation: VelaSettingsNavigationState(selectedTab: .network),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("settings_network_light.png")
        )

        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverDarkModel,
                navigation: VelaSettingsNavigationState(selectedTab: .network),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("settings_network_dark.png")
        )

        // 5b. Settings Network & Pairing tab with 32-hex one-time code revealed (Light & Dark)
        let revealedNetworkModel = VelaMenuBarViewModel.makePreview(
            connectedClient: nil,
            hasScreenRecording: true,
            hasAccessibility: true,
            hasScreenSharing: true,
            hasActiveVirtualDisplay: false,
            pulledWindowCount: 0,
            isQRExpanded: true
        )
        revealedNetworkModel.pairingToken = "a1b2c3d4e5f60718293a4b5c6d7e8f90"
        revealedNetworkModel.isPairingTokenRevealed = true
        try renderSnapshot(
            view: VelaSettingsRootView(
                model: revealedNetworkModel,
                navigation: VelaSettingsNavigationState(selectedTab: .network),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("settings_network_revealed_light.png")
        )
        try renderSnapshot(
            view: VelaSettingsRootView(
                model: revealedNetworkModel,
                navigation: VelaSettingsNavigationState(selectedTab: .network),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("settings_network_revealed_dark.png")
        )

        // 6. Settings About & Updates tab (Light & Dark — Sole canonical Software Update owner)
        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverLightModel,
                navigation: VelaSettingsNavigationState(selectedTab: .about),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("settings_about_light.png")
        )

        try renderSnapshot(
            view: VelaSettingsRootView(
                model: popoverDarkModel,
                navigation: VelaSettingsNavigationState(selectedTab: .about),
                embedInScrollView: false,
                previewWidth: 660,
                previewMinHeight: 540
            )
            .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("settings_about_dark.png")
        )

        // 7. Agent Connected Popover (Dark) with live permission tier switcher
        let agentModel = VelaMenuBarViewModel.makePreview(
            connectedClient: "vela-cli",
            hasScreenRecording: true,
            hasAccessibility: true,
            hasScreenSharing: true,
            hasActiveVirtualDisplay: true,
            pulledWindowCount: 0,
            isQRExpanded: false
        )
        agentModel.isAgentConnected = true
        agentModel.activePermissionTier = .virtualOnly
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: agentModel)
                .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("popover_agent_dark.png")
        )

        // 8. Desktop Viewer Windowed Toolbar (Light & Dark — wide 1200pt + narrow 920pt 3-tab overflow)
        let viewerWide = VelaDesktopViewerViewModel.makePreview(
            hostNames: [("Studio-Win11", "windows")],
            isFullScreen: false,
            isRawMouseModeEnabled: true,
            clipboardSyncEnabled: true,
            audioEnabled: true
        )
        let viewerNarrow = VelaDesktopViewerViewModel.makePreview(
            hostNames: [("Studio-Win11", "windows"), ("Mac-Mini-M4", "macos"), ("Dev-Box", "windows")],
            isFullScreen: false,
            isRawMouseModeEnabled: false,
            clipboardSyncEnabled: true,
            audioEnabled: true
        )
        try renderSnapshot(
            view: VelaViewerToolbarPreviewCanvas(wideModel: viewerWide, narrowModel: viewerNarrow)
                .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("viewer_toolbar_light.png")
        )
        try renderSnapshot(
            view: VelaViewerToolbarPreviewCanvas(wideModel: viewerWide, narrowModel: viewerNarrow)
                .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("viewer_toolbar_dark.png")
        )

        // 9. Desktop Viewer Fullscreen Floating HUD (Dark & simulated macOS Light Mode outer env)
        let hudWide = VelaDesktopViewerViewModel.makePreview(
            hostNames: [("Studio-Win11", "windows")],
            isFullScreen: true,
            isRawMouseModeEnabled: true,
            clipboardSyncEnabled: true,
            audioEnabled: true
        )
        let hudNarrow = VelaDesktopViewerViewModel.makePreview(
            hostNames: [("Studio-Win11", "windows"), ("Mac-Mini-M4", "macos"), ("Dev-Box", "windows")],
            isFullScreen: true,
            isRawMouseModeEnabled: false,
            clipboardSyncEnabled: true,
            audioEnabled: true
        )
        try renderSnapshot(
            view: VelaViewerFullScreenHudPreviewCanvas(
                wideModel: hudWide,
                narrowModel: hudNarrow,
                simulatedHostScheme: .dark
            ),
            outputURL: outputDir.appendingPathComponent("viewer_hud_dark.png")
        )
        try renderSnapshot(
            view: VelaViewerFullScreenHudPreviewCanvas(
                wideModel: hudWide,
                narrowModel: hudNarrow,
                simulatedHostScheme: .light
            ),
            outputURL: outputDir.appendingPathComponent("viewer_hud_light_env.png")
        )

    }

    private static func renderSnapshot<V: View>(view: V, outputURL: URL) throws {
        let renderer = ImageRenderer(content: view)
        renderer.scale = 2.0
        guard let cgImage = renderer.cgImage else {
            throw NSError(
                domain: "VelaUIPreviewRenderer",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Failed to rasterize SwiftUI view for \(outputURL.lastPathComponent)"]
            )
        }
        let rep = NSBitmapImageRep(cgImage: cgImage)
        guard let pngData = rep.representation(using: .png, properties: [:]) else {
            throw NSError(
                domain: "VelaUIPreviewRenderer",
                code: 2,
                userInfo: [NSLocalizedDescriptionKey: "Failed to encode PNG for \(outputURL.lastPathComponent)"]
            )
        }
        try pngData.write(to: outputURL, options: .atomic)
    }
}

// MARK: - App Runner Entry Point

@MainActor
enum VelaMenuBarApp {
    static func run(
        controller: HostSessionController,
        bonjour: VelaBonjourAdvertiser,
        port: UInt16,
        fingerprint: String
    ) {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate = VelaMenuBarAppDelegate(
            controller: controller,
            bonjour: bonjour,
            port: port,
            fingerprint: fingerprint
        )
        app.delegate = delegate
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}
