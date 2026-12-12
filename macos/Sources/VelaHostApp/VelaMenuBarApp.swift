import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import ServiceManagement
import SwiftUI
import VelaHostCore

// MARK: - Shared View Model

@MainActor
final class VelaMenuBarViewModel: ObservableObject {
    private static let hasEverPairedKey = "vela.hasEverPaired.v1"
    private static let autoReturnKey = "vela.autoReturnPulledWindows.v1"
    private static let clipboardSyncKey = "vela.clipboardSyncEnabled.v1"
    private static let p2pEnabledKey = "vela.p2pEnabled.v1"
    private static let customRelayURLKey = "vela.customRelayURL.v1"

    @Published var connectedClient: String?
    @Published var lanIp: String = ""
    @Published var tailscaleIp: String = ""
    @Published var p2pEndpointId: String = ""
    @Published var pairingToken: String = ""
    @Published var authorizedPeerCount: Int = 0
    @Published var isSettingsQRRevealed: Bool = false
    @Published var magicDNSSuffix: String?
    @Published var isBonjourPublished: Bool = false
    @Published var bonjourServiceName: String?
    @Published var hasScreenRecording: Bool = false
    @Published var hasAccessibility: Bool = false
    @Published var hasScreenSharing: Bool = false
    @Published var needsScreenRecordingRelaunch: Bool = false
    @Published var qrImage: NSImage?
    @Published var feedbackText: String?
    @Published var isQRExpanded: Bool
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
    let isRunningFromAppBundle: Bool
    let updateStore: VelaUpdateStore

    private let controller: HostSessionController?
    private let bonjour: VelaBonjourAdvertiser?
    private let defaults: UserDefaults
    private var lastQRPayload: String = ""
    private var feedbackTask: Task<Void, Never>?
    private var permissionPollTask: Task<Void, Never>?
    private var initialScreenRecordingGranted: Bool = false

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
        self.updateStore = updateStore
        self.hostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        self.port = port
        self.fingerprint = fingerprint
        self.appVersion = VelaUpdater.currentAppVersion()
        self.isRunningFromAppBundle = Bundle.main.bundlePath.hasSuffix(".app")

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
        self.pairingToken = controller.pairingToken

        if self.isRunningFromAppBundle {
            self.launchAtLogin = SMAppService.mainApp.status == .enabled
        }

        bonjour.onPublishStateChange = { [weak self] published in
            Task { @MainActor [weak self] in
                self?.isBonjourPublished = published
                self?.bonjourServiceName = bonjour.publishedServiceName
            }
        }

        controller.onStatusChange = { [weak self] client in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.connectedClient = client
                if let client, !client.isEmpty {
                    self.defaults.set(true, forKey: Self.hasEverPairedKey)
                }
            }
        }

        controller.onFileTransferNotice = { [weak self] notice in
            Task { @MainActor [weak self] in
                self?.showFeedback(notice)
            }
        }

        refreshStatus()
        initialScreenRecordingGranted = hasScreenRecording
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
        lanIp: String,
        tailscaleIp: String,
        magicDNSSuffix: String?,
        connectedClient: String?,
        isBonjourPublished: Bool,
        hasScreenRecording: Bool,
        hasAccessibility: Bool,
        hasScreenSharing: Bool,
        isQRExpanded: Bool,
        isRunningFromAppBundle: Bool,
        launchAtLogin: Bool,
        autoReturnPulledWindows: Bool,
        updateStore: VelaUpdateStore
    ) {
        self.controller = nil
        self.bonjour = nil
        self.defaults = UserDefaults(suiteName: "app.vela.preview.\(UUID().uuidString)") ?? .standard
        self.updateStore = updateStore
        self.hostName = previewHostName
        self.port = port
        self.fingerprint = fingerprint
        self.appVersion = appVersion
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.magicDNSSuffix = magicDNSSuffix
        self.connectedClient = connectedClient
        self.isBonjourPublished = isBonjourPublished
        self.bonjourServiceName = isBonjourPublished ? previewHostName : nil
        self.hasScreenRecording = hasScreenRecording
        self.hasAccessibility = hasAccessibility
        self.hasScreenSharing = hasScreenSharing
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
        isQRExpanded: Bool = true,
        availableRelease: VelaReleaseManifest? = nil,
        statusMessage: String? = "已是最新版本 v\(VelaUpdater.defaultVersion)"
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

    var allPermissionsGranted: Bool {
        hasScreenRecording && hasAccessibility && hasScreenSharing
    }

    var missingPermissionCount: Int {
        (hasScreenRecording ? 0 : 1) + (hasAccessibility ? 0 : 1) + (hasScreenSharing ? 0 : 1)
    }

    var shortFingerprint: String {
        let fp = fingerprint.lowercased()
        guard fp.count >= 16 else { return fp }
        return "\(fp.prefix(8))…\(fp.suffix(8))"
    }

    var statusSummary: String {
        if let client = connectedClient, !client.isEmpty {
            return "已连接 · \(client)"
        }
        return "监听 UDP :\(port)"
    }

    func refreshStatus() {
        let network = VelaNetworkSummary.detect()
        lanIp = network.lanIp
        tailscaleIp = network.tailscaleIp
        magicDNSSuffix = network.magicDNSSuffix
        if let controller {
            p2pEndpointId = controller.p2pEndpointId
            let liveToken = controller.pairingToken
            if !liveToken.isEmpty {
                pairingToken = liveToken
            }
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
        if isRunningFromAppBundle {
            launchAtLogin = SMAppService.mainApp.status == .enabled
        }

        let payload = pairingInfo.toQRJSONString()
        if payload != lastQRPayload || qrImage == nil {
            lastQRPayload = payload
            qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        }
    }

    func pollPermissionsOnce() {
        let prevScreenRec = hasScreenRecording
        let nowScreenRec = CGPreflightScreenCaptureAccess()
        let nowAccessibility = AXIsProcessTrusted()
        withAnimation(VelaTheme.springSmooth) {
            hasScreenRecording = nowScreenRec
            hasAccessibility = nowAccessibility
            if !prevScreenRec && nowScreenRec && !initialScreenRecordingGranted {
                needsScreenRecordingRelaunch = true
            }
        }

        Task.detached(priority: .utility) { [weak self] in
            let available = HostSessionController.isScreenSharingAvailable()
            await MainActor.run { [weak self] in
                guard let self else { return }
                withAnimation(VelaTheme.springSmooth) {
                    self.hasScreenSharing = available
                }
            }
        }
    }

    /// Starts 1s live TCC permission polling while the menu bar popover is visible and missing permissions > 0.
    func startPermissionPolling() {
        guard controller != nil else { return }
        stopPermissionPolling()
        guard missingPermissionCount > 0 else { return }
        permissionPollTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled, let self else { return }
                self.pollPermissionsOnce()
                if self.missingPermissionCount == 0 {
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
        stopPermissionPolling()
        bonjour?.stop()
        controller?.stop()
        if isRunningFromAppBundle {
            VelaUpdater.relaunchBundle(at: Bundle.main.bundleURL)
        } else {
            showFeedback("请在终端重新启动 vela-host 以使屏幕录制权限生效")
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
            showFeedback("开机自启状态更新失败")
        }
    }

    func copyPairingJSON() {
        copyToPasteboard(pairingInfo.toQRJSONString(), feedback: "已复制配对码")
    }

    func copyFingerprint() {
        copyToPasteboard(fingerprint, feedback: "已复制证书指纹")
    }

    func rotatePairingToken() {
        guard let newToken = controller?.rotatePairingToken(), !newToken.isEmpty else {
            showFeedback("刷新配对码失败")
            return
        }
        pairingToken = newToken
        let payload = pairingInfo.toQRJSONString()
        lastQRPayload = payload
        qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        showFeedback("配对码已刷新，旧二维码立即失效（已配对设备不受影响）")
    }

    func revokeAllAuthorizedPeers() {
        guard let newToken = controller?.revokeAllAuthorizedPeers(), !newToken.isEmpty else {
            showFeedback("撤销全部授权失败")
            return
        }
        pairingToken = newToken
        authorizedPeerCount = controller?.authorizedPeerCount ?? 0
        isSettingsQRRevealed = false
        let payload = pairingInfo.toQRJSONString()
        lastQRPayload = payload
        qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        showFeedback("已撤销所有授权设备、断开当前连接并刷新配对码")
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
        if !hasScreenRecording {
            withAnimation(VelaTheme.springSmooth) {
                needsScreenRecordingRelaunch = true
            }
        }
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
            NSWorkspace.shared.open(url)
        }
    }

    func openAccessibilitySettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
    }

    func openScreenSharingSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Sharing-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    func returnAllWindows() {
        controller?.inputEngine.returnAllPulledWindows()
        showFeedback("已归位所有拉入窗口")
    }

    func teardownVirtualDisplay() {
        controller?.teardownVirtualDisplayNow()
        showFeedback("已回收虚拟副屏")
    }

    func sendFileToPhone() {
        guard connectedClient != nil, let controller else {
            showFeedback("请先连接手机客户端")
            return
        }
        let panel = NSOpenPanel()
        panel.title = "选择要发送到手机的文件"
        panel.prompt = "发送"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false

        NSApplication.shared.activate()
        guard panel.runModal() == .OK, let url = panel.url else { return }

        let filename = ProtocolCodec.sanitizeFilename(url.lastPathComponent)
        isSendingFile = true
        showFeedback("正在准备发送：\(filename)…")
        controller.sendFileToClient(url: url) { [weak self] result in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.isSendingFile = false
                switch result {
                case .success:
                    self.showFeedback("已发起发送：\(filename)")
                case let .failure(err):
                    self.showFeedback("发送失败：\(err.localizedDescription)")
                }
            }
        }
    }

    func openSettings(tab: VelaSettingsTab) {
        VelaSettingsWindowController.shared.show(tab: tab, model: self)
    }

    func quitApp() {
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

// MARK: - Editorial Menu Bar Popover (340pt wide)

struct VelaMenuBarPopoverView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @ObservedObject var updateStore: VelaUpdateStore
    var onSizeChange: ((CGFloat) -> Void)? = nil

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    init(
        model: VelaMenuBarViewModel,
        onSizeChange: ((CGFloat) -> Void)? = nil
    ) {
        self.model = model
        self.updateStore = model.updateStore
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

                pairingCard

                systemReadinessCard

                quickControlsRow
            }
            .padding(12)
            .background(palette.canvasBg)

            VelaHairline()

            footerSection
        }
        .frame(width: 340)
        .fixedSize(horizontal: false, vertical: true)
        .background(palette.sidebarBg)
        .animation(VelaTheme.springSmooth, value: model.connectedClient)
        .animation(VelaTheme.springSmooth, value: model.feedbackText)
        .animation(VelaTheme.springSmooth, value: model.missingPermissionCount)
        .animation(VelaTheme.springSmooth, value: model.needsScreenRecordingRelaunch)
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
                        .padding(.horizontal, 5.5)
                        .padding(.vertical, 1.5)
                        .background(palette.wellBg, in: Capsule(style: .continuous))
                }

                HStack(spacing: 5) {
                    Circle()
                        .fill(model.connectedClient != nil ? palette.green : palette.accent)
                        .frame(width: 6, height: 6)

                    Text(model.statusSummary)
                        .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(model.connectedClient != nil ? palette.green : palette.inkSecondary)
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
            .help("刷新网络与权限状态")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(palette.sidebarBg)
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

    // MARK: - Pairing Card

    private var pairingCard: some View {
        VelaEditorialCard(
            title: "连接与配对",
            icon: "qrcode",
            padding: 12,
            trailing: {
                HStack(spacing: 5) {
                    if !model.lanIp.isEmpty {
                        VelaStatusPill(text: "局域网", tone: .green, showDot: true)
                    }
                    if !model.tailscaleIp.isEmpty {
                        VelaStatusPill(text: "Tailscale 异地就绪", tone: .accent, icon: "globe")
                    } else {
                        VelaStatusPill(text: "仅限局域网", tone: .neutral)
                    }
                }
            }
        ) {
            VStack(alignment: .leading, spacing: 9) {
                // Compact live address strip
                VStack(spacing: 4) {
                    addressLine(label: "LAN", value: model.lanIp.isEmpty ? "未检测到" : model.lanIp)
                    if !model.tailscaleIp.isEmpty {
                        addressLine(label: "TS", value: model.tailscaleIp)
                    }
                }
                .padding(.horizontal, 9)
                .padding(.vertical, 6.5)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))

                // Collapsible QR drawer
                if model.isQRExpanded {
                    VStack(spacing: 7) {
                        if let qr = model.qrImage {
                            Image(nsImage: qr)
                                .interpolation(.none)
                                .resizable()
                                .scaledToFit()
                                .frame(width: 128, height: 128)
                                .padding(7)
                                .background(Color.white, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                                        .strokeBorder(palette.wellBorder, lineWidth: 1)
                                )
                        } else {
                            RoundedRectangle(cornerRadius: 9, style: .continuous)
                                .fill(palette.wellBg)
                                .frame(width: 142, height: 142)
                                .overlay(
                                    Text("二维码不可用")
                                        .font(.system(size: 11))
                                        .foregroundStyle(palette.inkTertiary)
                                )
                        }

                        HStack(spacing: 5) {
                            Text("指纹")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                            Text(model.shortFingerprint)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(palette.inkSecondary)
                            if model.isBonjourPublished {
                                Text("· mDNS")
                                    .font(.system(size: 10, weight: .medium))
                                    .foregroundStyle(palette.accent)
                            }
                        }

                        Text("一次性配对凭证，配对后自动刷新；请勿截屏分享")
                            .font(.system(size: 9.5, weight: .medium))
                            .foregroundStyle(palette.amber)

                        Button {
                            model.rotatePairingToken()
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "arrow.triangle.2.circlepath")
                                    .font(.system(size: 9.5, weight: .semibold))
                                Text("刷新配对码（旧码立即失效）")
                                    .font(.system(size: 10.5, weight: .semibold))
                            }
                            .foregroundStyle(palette.accent)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4.5)
                            .background(palette.accentSoft, in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 2)
                }

                // Action buttons: toggle QR + copy pairing code
                HStack(spacing: 7) {
                    Button {
                        withAnimation(VelaTheme.springSmooth) {
                            model.isQRExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: 4.5) {
                            Image(systemName: model.isQRExpanded ? "chevron.up" : "qrcode")
                                .font(.system(size: 10.5, weight: .semibold))
                            Text(model.isQRExpanded ? "收起二维码" : "配对二维码")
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
                            Text("复制配对码")
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .foregroundStyle(palette.primaryCtaInk)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                        .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func addressLine(label: String, value: String) -> some View {
        HStack(spacing: 6) {
            Text(label)
                .font(.system(size: 10, weight: .semibold, design: .monospaced))
                .foregroundStyle(palette.inkTertiary)
                .frame(width: 26, alignment: .leading)
            Text(value)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .lineLimit(1)
            Spacer(minLength: 0)
        }
    }

    // MARK: - System Readiness Card

    private var systemReadinessCard: some View {
        VelaEditorialCard(padding: 12) {
            if model.allPermissionsGranted {
                VStack(alignment: .leading, spacing: 8) {
                    Button {
                        withAnimation(VelaTheme.springSmooth) {
                            model.isPermissionsExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "checkmark.shield.fill")
                                .font(.system(size: 13))
                                .foregroundStyle(palette.green)
                            Text("系统权限全部就绪")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            Text("3/3")
                                .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                                .foregroundStyle(palette.green)
                                .padding(.horizontal, 6.5)
                                .padding(.vertical, 2)
                                .background(palette.greenSoft, in: Capsule(style: .continuous))
                            Image(systemName: model.isPermissionsExpanded ? "chevron.up" : "chevron.down")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if model.isPermissionsExpanded {
                        VelaHairline()
                        permissionRow(title: "屏幕录制", granted: true, action: model.openScreenRecordingSettings)
                        permissionRow(title: "辅助功能", granted: true, action: model.openAccessibilitySettings)
                        permissionRow(title: "屏幕共享（远程解锁）", granted: true, action: model.openScreenSharingSettings)
                    }
                    if model.needsScreenRecordingRelaunch {
                        VelaHairline()
                        screenRecordingRelaunchBanner
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 6) {
                        Image(systemName: "exclamationmark.shield.fill")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.amber)
                        Text("系统权限待开启")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Spacer(minLength: 4)
                        VelaStatusPill(
                            text: "缺 \(model.missingPermissionCount) 项",
                            tone: .amber
                        )
                    }

                    VelaHairline()

                    if !model.hasScreenRecording {
                        permissionRow(title: "屏幕录制", granted: false, action: model.openScreenRecordingSettings)
                    }
                    if !model.hasAccessibility {
                        permissionRow(title: "辅助功能", granted: false, action: model.openAccessibilitySettings)
                    }
                    if !model.hasScreenSharing {
                        permissionRow(title: "屏幕共享（远程解锁）", granted: false, action: model.openScreenSharingSettings)
                    }
                    if model.needsScreenRecordingRelaunch {
                        VelaHairline()
                        screenRecordingRelaunchBanner
                    }
                }
            }
        }
    }

    private var screenRecordingRelaunchBanner: some View {
        HStack(spacing: 8) {
            Image(systemName: "arrow.clockwise.circle.fill")
                .font(.system(size: 12))
                .foregroundStyle(palette.accent)
            Text("开启屏幕录制后需重启生效")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(palette.inkSecondary)
                .lineLimit(1)
            Spacer(minLength: 4)
            Button {
                model.relaunchForPermissions()
            } label: {
                Text("立即重启")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(palette.primaryCtaInk)
                    .padding(.horizontal, 8.5)
                    .padding(.vertical, 3.5)
                    .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            }
            .buttonStyle(.plain)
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
                Text("已就绪")
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(palette.green)
            } else {
                Button {
                    action()
                } label: {
                    Text("前往开启")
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

    // MARK: - Quick Controls

    private var quickControlsRow: some View {
        VStack(spacing: 8) {
            if model.connectedClient != nil {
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
                        Text(model.isSendingFile ? "正在计算校验并发送…" : "发送文件到手机…")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(palette.inkTertiary)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7.5)
                    .padding(.horizontal, 10)
                    .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                            .strokeBorder(palette.cardBorder, lineWidth: 1)
                    )
                }
                .buttonStyle(.plain)
                .disabled(model.isSendingFile)
            }

            HStack(spacing: 8) {
                quickActionButton(title: "归位已拉入窗口", icon: "macwindow.on.rectangle") {
                    model.returnAllWindows()
                }
                quickActionButton(title: "回收虚拟副屏", icon: "display.trianglebadge.exclamationmark") {
                    model.teardownVirtualDisplay()
                }
            }

            Button {
                model.openDesktopViewer()
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "display.2")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(palette.accent)
                    Text("连接其他电脑…")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(palette.inkPrimary)
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.inkTertiary)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 7)
                .padding(.horizontal, 10)
                .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(palette.cardBorder, lineWidth: 1)
                )
            }
            .buttonStyle(.plain)
        }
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

    // MARK: - Footer

    private var footerSection: some View {
        HStack(spacing: 4) {
            footerButton(title: "设置…", icon: "gearshape") {
                model.openSettings(tab: .general)
            }

            footerButton(
                title: "关于",
                icon: "info.circle",
                showBadgeDot: updateStore.hasAvailableUpdate
            ) {
                model.openSettings(tab: .about)
            }

            Spacer(minLength: 4)

            Button {
                model.quitApp()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "power")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text("退出")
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

    func applicationWillTerminate(_ notification: Notification) {
        model.stopPermissionPolling()
        bonjour.stop()
        controller.stop()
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

        // 1. Popover Light (QR expanded, LAN + Tailscale ready, all 3 permissions ready)
        let popoverLightModel = VelaMenuBarViewModel.makePreview(
            connectedClient: nil,
            hasScreenRecording: true,
            hasAccessibility: true,
            hasScreenSharing: true,
            isQRExpanded: true
        )
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: popoverLightModel)
                .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("popover_light.png")
        )

        // 2. Popover Dark (Connected client, QR collapsed, 1 missing permission with warm amber CTA)
        let sampleUpdate = VelaReleaseManifest(
            version: "0.6.2",
            build: "12",
            url: URL(string: "https://github.com/Surfire/Vela/releases/download/v0.6.2/Vela-0.6.2.zip")!,
            sha256: String(repeating: "0", count: 64),
            notes: "Stable release"
        )
        let popoverDarkModel = VelaMenuBarViewModel.makePreview(
            connectedClient: "Android-Client",
            hasScreenRecording: true,
            hasAccessibility: false,
            hasScreenSharing: true,
            isQRExpanded: false,
            availableRelease: sampleUpdate,
            statusMessage: "发现新版本 v0.6.2"
        )
        try renderSnapshot(
            view: VelaMenuBarPopoverView(model: popoverDarkModel)
                .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("popover_dark.png")
        )

        // 3. About Light (640x480 Settings window on "关于 Vela" tab with 72pt emblem + colophon)
        let aboutNav = VelaSettingsNavigationState(selectedTab: .about)
        try renderSnapshot(
            view: VelaSettingsRootView(model: popoverLightModel, navigation: aboutNav, embedInScrollView: false)
                .environment(\.colorScheme, .light),
            outputURL: outputDir.appendingPathComponent("about_light.png")
        )

        // 4. Settings Dark (640x480 Settings window on "通用" tab with dark sidebar + cards)
        let settingsNav = VelaSettingsNavigationState(selectedTab: .general)
        try renderSnapshot(
            view: VelaSettingsRootView(model: popoverDarkModel, navigation: settingsNav, embedInScrollView: false)
                .environment(\.colorScheme, .dark),
            outputURL: outputDir.appendingPathComponent("settings_dark.png")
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
