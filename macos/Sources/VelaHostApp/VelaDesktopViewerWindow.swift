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

// MARK: - Viewer View Model

@MainActor
final class VelaDesktopViewerViewModel: ObservableObject {
    // Quick-connect / editing fields
    @Published var hostNameInput: String = ""
    @Published var hostAddress: String = ""
    @Published var pairingToken: String = ""
    @Published var pinnedFingerprint: String = ""
    @Published var p2pEndpointId: String = ""

    // Saved hosts & LAN discovery
    @Published var savedHosts: [VelaSavedHost] = []
    @Published var discoveredHosts: [VelaDiscoveredHost] = []
    @Published var activeHostId: String?
    @Published var editingHostId: String?
    @Published var renameTargetHost: VelaSavedHost?
    @Published var renameDraft: String = ""
    @Published var showManualForm: Bool = false

    // Session state & live telemetry
    @Published var isConnecting: Bool = false
    @Published var isConnected: Bool = false
    @Published var activeHostName: String = ""
    @Published var activeHostOs: String = "unknown"
    @Published var statusText: String = "选择已保存电脑、局域网设备，或粘贴配对码一键连接"
    @Published var remoteResolutionText: String = ""
    @Published var liveFps: Int = 0
    @Published var liveRttMs: Int?
    @Published var remoteBitrateKbps: UInt32 = 0
    @Published var focusNoticeText: String?
    @Published var remoteScreenLocked: Bool = false

    // Display, audio & clipboard controls
    @Published var displayMode: VelaViewerDisplayMode = .auto
    @Published var preferredRefreshHz: UInt16 = 0 // 0 = auto (matches Mac display)
    @Published var audioEnabled: Bool = true
    @Published var hostAudioSupported: Bool = false
    @Published var clipboardSyncEnabled: Bool = true

    // Full-screen HUD state
    @Published var isFullScreen: Bool = false
    @Published var showFullScreenHud: Bool = false

    let canvasView = VelaViewerCanvasNSView(frame: NSRect(x: 0, y: 0, width: 1200, height: 760))
    let hostsStore: VelaSavedHostsStore
    let bonjourBrowser = VelaBonjourBrowser()

    private let videoPipeline: VelaViewerVideoPipeline
    private let audioPlayer = VelaViewerAudioPlayer()
    private let cursorCache = VelaRemoteCursorCache()
    private let lastCursorShapeLock = OSAllocatedUnfairLock(initialState: (hash: UInt64(0), visible: true))

    private var client: VelaClientBridge?
    private var clipboardSync: ClipboardSyncManager?
    private var pingTimer: Timer?
    private var resizeDebounceWorkItem: DispatchWorkItem?
    private var focusNoticeWorkItem: DispatchWorkItem?
    private var hudHideWorkItem: DispatchWorkItem?
    private var pendingFocusNoticePoint: (Double, Double) = (0.5, 0.5)
    private var remoteResolvedScale: UInt8 = 1
    private var didAutoCorrectDpiForSession: Bool = false
    private var isLikelyWanRoute: Bool = false
    private var lastAppliedRefreshHz: UInt16 = 0
    private var lastRequestedTarget: VelaViewerDisplayTarget?
    private var bonjourCancellable: AnyObject?
    private var pendingConnectHost: VelaSavedHost?

    var onRequestToggleFullScreen: (() -> Void)?

    init(
        hostsStore: VelaSavedHostsStore = VelaSavedHostsStore(),
        localHostFingerprint: String = ""
    ) {
        self.hostsStore = hostsStore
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

    func shutdown() {
        bonjourBrowser.stop()
        disconnect()
    }

    // MARK: - Wiring

    private func wireVideoPipeline() {
        videoPipeline.onStats = { [weak self] stats in
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isConnected else { return }
                if stats.width > 0 && stats.height > 0 {
                    let sz = CGSize(width: Int(stats.width), height: Int(stats.height))
                    if self.canvasView.remoteVideoSize != sz {
                        self.canvasView.remoteVideoSize = sz
                    }
                    let bitSuffix = stats.isTenBit ? " 10-bit" : ""
                    let res = "\(stats.width)×\(stats.height) · \(stats.codec.rawValue)\(bitSuffix)"
                    if self.remoteResolutionText != res {
                        self.remoteResolutionText = res
                    }
                }
                self.liveFps = stats.fps
            }
        }
        videoPipeline.onRequestKeyframe = { [weak self] in
            guard let req = ProtocolCodec.requestKeyframeJSON() else { return }
            DispatchQueue.main.async { [weak self] in
                _ = self?.client?.sendControlJSON(req)
            }
        }
        videoPipeline.onPresentSdrPixelBuffer = { [weak self] pixelBuffer in
            self?.canvasView.presentSdrPixelBuffer(pixelBuffer)
        }
        videoPipeline.onHdrModeChanged = { [weak self] enabled in
            DispatchQueue.main.async { [weak self] in
                self?.canvasView.setHdrMode(enabled)
            }
        }
        videoPipeline.onStillImageReady = { [weak self] cgImage in
            DispatchQueue.main.async { [weak self] in
                self?.canvasView.setStillOverlayImage(cgImage)
            }
        }
    }

    private func wireCanvasInputs() {
        canvasView.onPointerMove = { [weak self] x, y in
            _ = self?.client?.sendFastInput(op: .pointerMove, flags: 0, a: x, b: y)
        }
        canvasView.onMouseButton = { [weak self] x, y, btn, down in
            guard let data = ProtocolCodec.pointerButton(xNorm: x, yNorm: y, button: btn, down: down) else { return }
            _ = self?.client?.sendControlJSON(data)
        }
        canvasView.onScroll = { [weak self] x, y, dx, dy, phaseFlag in
            _ = self?.client?.sendFastInput(op: .scroll, flags: phaseFlag, a: x, b: y, c: dx, d: dy)
        }
        canvasView.onPinchZoom = { [weak self] delta, x, y in
            guard let data = ProtocolCodec.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y) else { return }
            _ = self?.client?.sendControlJSON(data)
        }
        canvasView.onKeyEvent = { [weak self] keycode, mods, down in
            guard let data = ProtocolCodec.keyInput(macKeycode: keycode, modifiers: mods, down: down) else { return }
            _ = self?.client?.sendControlJSON(data)
        }
        canvasView.onTopEdgeHoverChanged = { [weak self] hovered in
            self?.handleFullScreenEdgeHover(hovered)
        }
        canvasView.onToggleFullScreenRequested = { [weak self] in
            self?.onRequestToggleFullScreen?()
        }
    }

    // MARK: - Saved & Discovered Host Actions

    func reloadSavedHosts() {
        savedHosts = hostsStore.list()
    }

    func connectToSavedHost(_ host: VelaSavedHost) {
        activeHostId = host.id
        activeHostOs = host.hostOs
        hostNameInput = host.name
        hostAddress = host.candidatesCSV ?? ""
        pinnedFingerprint = host.fingerprint
        p2pEndpointId = host.p2pEndpointId
        pairingToken = host.pairingToken
        displayMode = host.displayMode
        preferredRefreshHz = host.preferredRefreshHz
        audioEnabled = host.audioEnabled
        pendingConnectHost = host
        connect()
    }

    func connectToDiscoveredHost(_ host: VelaDiscoveredHost) {
        if let existing = hostsStore.find(fingerprint: host.fingerprint) {
            var updated = existing
            if !host.lanIp.isEmpty { updated.lanIp = host.lanIp }
            if !host.tailscaleIp.isEmpty { updated.tailscaleIp = host.tailscaleIp }
            updated.port = host.port
            if !host.hostOs.isEmpty && host.hostOs != "unknown" {
                updated.hostOs = host.hostOs
            }
            let saved = hostsStore.upsert(updated)
            reloadSavedHosts()
            connectToSavedHost(saved)
            return
        }

        activeHostId = nil
        activeHostOs = host.hostOs
        hostNameInput = host.name
        var addrs: [String] = []
        if !host.lanIp.isEmpty { addrs.append("\(host.lanIp):\(host.port)") }
        if !host.tailscaleIp.isEmpty { addrs.append("\(host.tailscaleIp):\(host.port)") }
        hostAddress = addrs.joined(separator: ",")
        pinnedFingerprint = host.fingerprint
        p2pEndpointId = ""
        pairingToken = ""
        pendingConnectHost = VelaSavedHost(
            name: host.name,
            hostOs: host.hostOs,
            lanIp: host.lanIp,
            tailscaleIp: host.tailscaleIp,
            port: host.port,
            fingerprint: host.fingerprint
        )
        connect()
    }

    func loadHostForEditing(_ host: VelaSavedHost) {
        editingHostId = host.id
        hostNameInput = host.name
        hostAddress = host.candidatesCSV ?? ""
        pinnedFingerprint = host.fingerprint
        p2pEndpointId = host.p2pEndpointId
        pairingToken = host.pairingToken
        displayMode = host.displayMode
        preferredRefreshHz = host.preferredRefreshHz
        audioEnabled = host.audioEnabled
        showManualForm = true
    }

    func saveCurrentFormWithoutConnecting() {
        let draft = buildDraftHostFromForm()
        guard draft.candidatesCSV != nil || !draft.p2pEndpointId.isEmpty else {
            statusText = "请先填写目标电脑 IP:端口 或粘贴配对码"
            return
        }
        let saved = hostsStore.upsert(draft)
        editingHostId = nil
        activeHostId = saved.id
        reloadSavedHosts()
        statusText = "已保存「\(saved.name)」"
    }

    func beginRename(_ host: VelaSavedHost) {
        renameTargetHost = host
        renameDraft = host.name
    }

    func commitRename() {
        guard let target = renameTargetHost else { return }
        if hostsStore.rename(id: target.id, newName: renameDraft) {
            if activeHostId == target.id {
                activeHostName = renameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
            }
            reloadSavedHosts()
        }
        renameTargetHost = nil
        renameDraft = ""
    }

    func deleteSavedHost(_ host: VelaSavedHost) {
        if hostsStore.delete(id: host.id) {
            if activeHostId == host.id {
                activeHostId = nil
            }
            if editingHostId == host.id {
                editingHostId = nil
            }
            reloadSavedHosts()
        }
    }

    func pastePairingFromClipboard() {
        guard let raw = NSPasteboard.general.string(forType: .string),
              let info = VelaPairingInfo.parseQRJSON(raw) else {
            statusText = "剪贴板中未检测到有效的 Vela 配对码 JSON"
            return
        }
        var candidates: [String] = []
        if !info.lanIp.isEmpty { candidates.append("\(info.lanIp):\(info.port)") }
        if !info.tailscaleIp.isEmpty { candidates.append("\(info.tailscaleIp):\(info.port)") }

        let existing = hostsStore.find(fingerprint: info.fingerprint, p2pEndpointId: info.p2pEndpointId ?? "")
        let displayName = !info.hostName.isEmpty ? info.hostName : (existing?.name ?? info.lanIp)
        let saved = hostsStore.upsert(
            VelaSavedHost(
                id: existing?.id ?? UUID().uuidString,
                name: displayName.isEmpty ? "远程电脑" : displayName,
                hostOs: existing?.hostOs ?? "unknown",
                lanIp: info.lanIp,
                tailscaleIp: info.tailscaleIp,
                port: info.port,
                fingerprint: info.fingerprint,
                p2pEndpointId: info.p2pEndpointId ?? "",
                pairingToken: info.pairingToken ?? "",
                displayMode: existing?.displayMode ?? displayMode,
                preferredRefreshHz: existing?.preferredRefreshHz ?? preferredRefreshHz,
                audioEnabled: existing?.audioEnabled ?? audioEnabled
            )
        )
        reloadSavedHosts()

        activeHostId = saved.id
        hostNameInput = saved.name
        hostAddress = candidates.joined(separator: ",")
        pinnedFingerprint = saved.fingerprint
        p2pEndpointId = saved.p2pEndpointId
        pairingToken = saved.pairingToken
        displayMode = saved.displayMode
        preferredRefreshHz = saved.preferredRefreshHz
        audioEnabled = saved.audioEnabled
        pendingConnectHost = saved
        statusText = "已导入并保存「\(saved.name)」，正在连接…"
        connect()
    }

    // MARK: - Connection Lifecycle

    func connect() {
        let trimmedAddr = hostAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedP2P = p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedAddr.isEmpty || !trimmedP2P.isEmpty else {
            statusText = "请输入目标电脑 IP:端口 或粘贴配对码"
            return
        }

        let candidatesCSV: String?
        if trimmedAddr.isEmpty {
            candidatesCSV = nil
        } else {
            candidatesCSV = trimmedAddr
                .split(separator: ",")
                .map { item -> String in
                    let s = item.trimmingCharacters(in: .whitespacesAndNewlines)
                    return s.contains(":") ? s : "\(s):47890"
                }
                .joined(separator: ",")
        }

        let draftToPersist = pendingConnectHost ?? buildDraftHostFromForm()
        pendingConnectHost = draftToPersist

        disconnect(preserveDraft: true)
        isConnecting = true
        didAutoCorrectDpiForSession = false
        isLikelyWanRoute = false
        lastAppliedRefreshHz = 0
        if activeHostOs == "unknown", let draftOs = draftToPersist.hostOs.isEmpty ? nil : draftToPersist.hostOs {
            activeHostOs = draftOs
        }
        statusText = "正在建立 mTLS 1.3 QUIC 连接…"

        let token = pairingToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let fp = pinnedFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        let initialTarget = currentPlannedDisplayTarget()
        lastRequestedTarget = initialTarget
        let targetRefreshHz = effectiveTargetRefreshHz()
        lastAppliedRefreshHz = targetRefreshHz

        // Route hot-path media frames directly onto dedicated serial off-MainActor queues!
        let bridge = VelaClientBridge { [weak self] event in
            guard let self else { return }
            switch event {
            case let .videoFrame(frame):
                self.videoPipeline.enqueueVideoFrame(frame)
            case let .stillFrame(still):
                self.videoPipeline.enqueueStillFrame(still)
            case let .audioFrame(audio):
                self.audioPlayer.enqueue(audio)
            case let .cursorUpdate(data):
                self.handleCursorUpdateBackground(data)
            case .connected, .disconnected, .controlJSON, .binaryAsset:
                DispatchQueue.main.async { [weak self] in
                    self?.handleMainActorClientEvent(event)
                }
            }
        }
        self.client = bridge

        let localHostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        let clientId = "macos-\(localHostName)"

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let ok = bridge.connect(
                candidatesCSV: candidatesCSV,
                pinnedFingerprintHex: fp.isEmpty ? nil : fp,
                p2pEndpointId: trimmedP2P.isEmpty ? nil : trimmedP2P
            )
            if ok {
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
                    maxRefreshHz: targetRefreshHz,
                    formFactor: "desktop",
                    displayPlacement: "right",
                    supportsHevc10Bit: true,
                    supportsHevc444: false,
                    supportsClientCursor: true,
                    supportsStylus: false
                ) {
                    _ = bridge.sendControlJSON(caps)
                }
            } else {
                DispatchQueue.main.async { [weak self] in
                    guard let self else { return }
                    self.isConnecting = false
                    self.isConnected = false
                    self.statusText = "连接失败：请确认网络可达、端口放行及首次配对码"
                }
            }
        }
    }

    func disconnect(preserveDraft: Bool = false) {
        stopSessionSidecars()
        if let bridge = client {
            if let bye = ProtocolCodec.disconnectJSON() {
                _ = bridge.sendControlJSON(bye)
            }
            bridge.disconnect()
        }
        client = nil
        videoPipeline.reset(removingDisplayedImage: true)
        cursorCache.reset()
        lastCursorShapeLock.withLock { $0 = (0, true) }
        canvasView.isRemoteConnected = false
        canvasView.remoteVideoSize = .zero
        canvasView.setStillOverlayImage(nil)

        isConnecting = false
        isConnected = false
        remoteResolutionText = ""
        liveFps = 0
        liveRttMs = nil
        remoteBitrateKbps = 0
        focusNoticeText = nil
        remoteScreenLocked = false
        hostAudioSupported = false
        didAutoCorrectDpiForSession = false
        isLikelyWanRoute = false
        lastAppliedRefreshHz = 0
        lastRequestedTarget = nil
        if !preserveDraft {
            pendingConnectHost = nil
        }
    }

    // MARK: - Live Controls (Display, Refresh Rate, Audio, Clipboard, Focus Borrow)

    func setDisplayMode(_ mode: VelaViewerDisplayMode) {
        displayMode = mode
        didAutoCorrectDpiForSession = false
        if let id = activeHostId {
            hostsStore.updatePreferences(id: id, displayMode: mode)
            reloadSavedHosts()
        }
        applyCurrentDisplayTargetToRemote(force: true)
    }

    func setPreferredRefreshHz(_ hz: UInt16) {
        preferredRefreshHz = hz
        if let id = activeHostId {
            hostsStore.updatePreferences(id: id, preferredRefreshHz: hz)
            reloadSavedHosts()
        }
        guard isConnected else { return }
        let targetHz = effectiveTargetRefreshHz()
        if let msg = ProtocolCodec.refreshRateControl(targetHz: targetHz) {
            _ = client?.sendControlJSON(msg)
        }
    }

    func toggleAudio() {
        audioEnabled.toggle()
        if let id = activeHostId {
            hostsStore.updatePreferences(id: id, audioEnabled: audioEnabled)
            reloadSavedHosts()
        }
        applyAudioStateToRemote()
    }

    func toggleClipboardSync() {
        clipboardSyncEnabled.toggle()
        clipboardSync?.isEnabled = clipboardSyncEnabled
    }

    func confirmFocusBorrow() {
        let (x, y) = pendingFocusNoticePoint
        if let msg = ProtocolCodec.confirmFocusBorrow(xNorm: x, yNorm: y, button: .left) {
            _ = client?.sendControlJSON(msg)
        }
        focusNoticeText = nil
        focusNoticeWorkItem?.cancel()
    }

    func requestAdaptiveResizeDebounced() {
        guard isConnected, displayMode.adaptsToWindowResize else { return }
        resizeDebounceWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            self?.applyCurrentDisplayTargetToRemote(force: false)
        }
        resizeDebounceWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: item)
    }

    func applyCurrentDisplayTargetToRemote(force: Bool) {
        guard isConnected, let bridge = client else { return }
        let target = currentPlannedDisplayTarget()
        if !force, let last = lastRequestedTarget, last == target {
            return
        }
        lastRequestedTarget = target
        didAutoCorrectDpiForSession = false
        if let msg = ProtocolCodec.setOrientation(
            orientation: target.orientation,
            width: target.width,
            height: target.height,
            scale: target.scale
        ) {
            _ = bridge.sendControlJSON(msg)
        }
    }

    func updateFullScreenState(_ fullScreen: Bool) {
        isFullScreen = fullScreen
        canvasView.isFullScreenMode = fullScreen
        if !fullScreen {
            hudHideWorkItem?.cancel()
            showFullScreenHud = false
        } else {
            revealFullScreenHudTemporarily()
        }
        requestAdaptiveResizeDebounced()
    }

    func handleFullScreenEdgeHover(_ hovered: Bool) {
        guard isFullScreen else { return }
        if hovered {
            hudHideWorkItem?.cancel()
            if !showFullScreenHud {
                withAnimation(VelaTheme.springSnappy) {
                    showFullScreenHud = true
                }
            }
        } else {
            scheduleFullScreenHudAutoHide(delay: 0.9)
        }
    }

    func revealFullScreenHudTemporarily() {
        guard isFullScreen else { return }
        hudHideWorkItem?.cancel()
        withAnimation(VelaTheme.springSnappy) {
            showFullScreenHud = true
        }
        scheduleFullScreenHudAutoHide(delay: 2.4)
    }

    private func scheduleFullScreenHudAutoHide(delay: TimeInterval) {
        hudHideWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.isFullScreen else { return }
            withAnimation(VelaTheme.springSmooth) {
                self.showFullScreenHud = false
            }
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

    func effectiveTargetRefreshHz() -> UInt16 {
        if preferredRefreshHz >= 30 {
            return min(120, preferredRefreshHz)
        }
        return VelaViewerDisplayPlanner.recommendedAutoRefreshHz(
            screenMaxHz: currentMacScreenMaxHz(),
            rttMs: liveRttMs,
            isLikelyWanRoute: isLikelyWanRoute
        )
    }

    private func currentPlannedDisplayTarget() -> VelaViewerDisplayTarget {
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
        let hostOs = activeHostOs != "unknown" ? activeHostOs : (pendingConnectHost?.hostOs ?? "unknown")
        return VelaViewerDisplayPlanner.plan(
            mode: displayMode,
            logicalSize: logicalSize,
            backingScale: backing,
            isFullScreen: isFullScreen,
            hostOs: hostOs,
            screenLogicalSize: screen?.frame.size,
            preferLowBandwidth: false
        )
    }

    private static func isWanRemoteAddress(_ remote: String) -> Bool {
        let trimmed = remote.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if trimmed.isEmpty { return false }
        if trimmed.contains("p2p") { return true }
        let ip = trimmed.split(separator: ":", maxSplits: 1).first.map(String.init) ?? trimmed
        if ip.hasPrefix("127.") || ip.hasPrefix("192.168.") || ip.hasPrefix("10.") {
            return false
        }
        if ip.hasPrefix("172.") {
            let parts = ip.split(separator: ".")
            if parts.count >= 2, let second = Int(parts[1]), (16...31).contains(second) {
                return false
            }
        }
        // Tailscale CGNAT (100.64.0.0/10) or public WAN IP -> treat as WAN route.
        return true
    }

    // MARK: - Event Handling

    nonisolated private func handleCursorUpdateBackground(_ data: Data) {
        guard let update = VelaDecodedCursorUpdate.decode(data) else { return }
        let shouldHopMain: Bool = lastCursorShapeLock.withLock { state in
            let changed = update.hasImage || state.hash != update.shapeHash || state.visible != update.visible
            if changed {
                state = (update.shapeHash, update.visible)
            }
            return changed
        }
        guard shouldHopMain else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isConnected else { return }
            let cursor = self.cursorCache.apply(update, remoteScale: self.remoteResolvedScale)
            self.canvasView.setRemoteCursor(cursor, visible: update.visible)
        }
    }

    private func handleMainActorClientEvent(_ event: VelaClientEvent) {
        switch event {
        case let .connected(remote, fingerprint):
            isConnecting = false
            isConnected = true
            isLikelyWanRoute = Self.isWanRemoteAddress(remote)
            canvasView.isRemoteConnected = true
            statusText = "已连接 · \(remote)"
            if !fingerprint.isEmpty && pinnedFingerprint.isEmpty {
                pinnedFingerprint = fingerprint
            }
            persistConnectedHost(remoteAddr: remote, fingerprint: fingerprint)
            startSessionSidecars()
            canvasView.window?.makeFirstResponder(canvasView)

        case let .disconnected(reason):
            stopSessionSidecars()
            client?.disconnect()
            client = nil
            videoPipeline.reset(removingDisplayedImage: true)
            cursorCache.reset()
            lastCursorShapeLock.withLock { $0 = (0, true) }
            canvasView.isRemoteConnected = false
            canvasView.remoteVideoSize = .zero
            canvasView.setStillOverlayImage(nil)
            isConnecting = false
            isConnected = false
            remoteResolutionText = ""
            liveFps = 0
            liveRttMs = nil
            remoteBitrateKbps = 0
            focusNoticeText = nil
            remoteScreenLocked = false
            statusText = reason.isEmpty ? "已断开连接" : "已断开 · \(reason)"

        case let .controlJSON(data):
            guard let msg = ProtocolCodec.decodeHostControl(data) else { return }
            handleHostControlMessage(msg)

        case .videoFrame, .stillFrame, .audioFrame, .cursorUpdate, .binaryAsset:
            break
        }
    }

    private func handleHostControlMessage(_ msg: VelaHostControlMessage) {
        switch msg {
        case let .helloAck(hostName, displayWidth, displayHeight, scale, _, activeCodec):
            if !hostName.isEmpty {
                activeHostName = hostName
                if var draft = pendingConnectHost {
                    draft.name = hostName
                    let saved = hostsStore.upsert(draft)
                    activeHostId = saved.id
                    pendingConnectHost = saved
                    reloadSavedHosts()
                }
            }
            remoteResolvedScale = scale
            if displayWidth > 0 && displayHeight > 0 {
                canvasView.remoteVideoSize = CGSize(width: Int(displayWidth), height: Int(displayHeight))
                remoteResolutionText = "\(displayWidth)×\(displayHeight) · \(activeCodec.rawValue)"
            }
            // Sync refresh rate explicitly so Windows overrides any stale workspace-profile cap
            // (e.g. drops cleanly to smooth 60Hz on WAN/Tailscale or enables 120Hz on LAN).
            let targetHz = effectiveTargetRefreshHz()
            lastAppliedRefreshHz = targetHz
            if let hzMsg = ProtocolCodec.refreshRateControl(targetHz: targetHz) {
                _ = client?.sendControlJSON(hzMsg)
            }
            maybeAutoCorrectOversizedDpi(width: displayWidth, height: displayHeight, scale: scale)

        case let .hostCapabilities(hostOs, audioSupported, p2pId, _):
            let prevOs = activeHostOs
            activeHostOs = hostOs
            hostAudioSupported = audioSupported
            if var draft = pendingConnectHost {
                draft.hostOs = hostOs
                if !p2pId.isEmpty { draft.p2pEndpointId = p2pId }
                let saved = hostsStore.upsert(draft)
                activeHostId = saved.id
                pendingConnectHost = saved
                reloadSavedHosts()
            }
            applyAudioStateToRemote()
            if prevOs == "unknown" && hostOs != "unknown" && displayMode == .auto {
                applyCurrentDisplayTargetToRemote(force: false)
            }

        case let .displayChanged(width, height, scale, _, _, _):
            remoteResolvedScale = scale
            if width > 0 && height > 0 {
                canvasView.remoteVideoSize = CGSize(width: Int(width), height: Int(height))
            }
            maybeAutoCorrectOversizedDpi(width: width, height: height, scale: scale)

        case let .pong(tsUs, rttUs, _, bitrateKbps):
            let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000)
            if tsUs > 0 && nowUs >= tsUs && (nowUs - tsUs) < 10_000_000 {
                liveRttMs = max(1, Int((nowUs - tsUs) / 1_000))
            } else if rttUs > 0 {
                liveRttMs = max(1, Int(rttUs / 1_000))
            }
            remoteBitrateKbps = bitrateKbps
            // In Auto refresh mode, adapt cleanly if measured RTT reveals WAN vs LAN.
            if preferredRefreshHz == 0 {
                let desiredHz = effectiveTargetRefreshHz()
                if desiredHz != lastAppliedRefreshHz, let hzMsg = ProtocolCodec.refreshRateControl(targetHz: desiredHz) {
                    lastAppliedRefreshHz = desiredHz
                    _ = client?.sendControlJSON(hzMsg)
                }
            }

        case let .clipboardPush(text):
            if clipboardSyncEnabled {
                clipboardSync?.handleIncomingText(text)
            }

        case let .clipboardImage(mime, dataBase64, contentHash):
            if clipboardSyncEnabled {
                clipboardSync?.handleIncomingImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash)
            }

        case let .focusRequiredNotice(reason, xNorm, yNorm):
            pendingFocusNoticePoint = (xNorm, yNorm)
            focusNoticeText = reason
            focusNoticeWorkItem?.cancel()
            let item = DispatchWorkItem { [weak self] in
                self?.focusNoticeText = nil
            }
            focusNoticeWorkItem = item
            DispatchQueue.main.asyncAfter(deadline: .now() + 4.0, execute: item)

        case let .screenLockState(locked, _, _):
            remoteScreenLocked = locked

        case .disconnect:
            disconnect()
        }
    }

    private func maybeAutoCorrectOversizedDpi(width: UInt16, height: UInt16, scale: UInt8) {
        guard !didAutoCorrectDpiForSession else { return }
        guard let corrective = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: displayMode,
            requestedTarget: lastRequestedTarget,
            resolvedWidth: width,
            resolvedHeight: height,
            resolvedScale: scale
        ) else {
            return
        }
        didAutoCorrectDpiForSession = true
        lastRequestedTarget = corrective
        if let msg = ProtocolCodec.setOrientation(
            orientation: corrective.orientation,
            width: corrective.width,
            height: corrective.height,
            scale: corrective.scale
        ) {
            _ = client?.sendControlJSON(msg)
        }
    }

    // MARK: - Sidecars (Audio, Clipboard, Telemetry Ping)

    private func startSessionSidecars() {
        stopSessionSidecars()
        applyAudioStateToRemote()

        let sync = ClipboardSyncManager(enabled: clipboardSyncEnabled) { [weak self] payload in
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isConnected, let bridge = self.client else { return }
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

        sendPingOnce()
        pingTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.sendPingOnce()
            }
        }
    }

    private func stopSessionSidecars() {
        pingTimer?.invalidate()
        pingTimer = nil
        resizeDebounceWorkItem?.cancel()
        resizeDebounceWorkItem = nil
        focusNoticeWorkItem?.cancel()
        focusNoticeWorkItem = nil
        hudHideWorkItem?.cancel()
        hudHideWorkItem = nil
        clipboardSync?.stopMonitoring()
        clipboardSync = nil
        audioPlayer.stop()
    }

    private func applyAudioStateToRemote() {
        audioPlayer.isMuted = !audioEnabled
        if isConnected && audioEnabled {
            audioPlayer.start()
        } else if !audioEnabled {
            audioPlayer.stop()
        }
        guard isConnected, let bridge = client else { return }
        if let msg = ProtocolCodec.audioControl(enabled: audioEnabled) {
            _ = bridge.sendControlJSON(msg)
        }
    }

    private func sendPingOnce() {
        guard isConnected, let bridge = client else { return }
        let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000)
        if let msg = ProtocolCodec.ping(tsUs: nowUs) {
            _ = bridge.sendControlJSON(msg)
        }
    }

    // MARK: - Persistence Helpers

    private func buildDraftHostFromForm() -> VelaSavedHost {
        let trimmedAddr = hostAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let firstPart = trimmedAddr.split(separator: ",").first.map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) } ?? ""
        let secondPart = trimmedAddr.split(separator: ",").dropFirst().first.map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) } ?? ""

        func splitHostPort(_ raw: String) -> (ip: String, port: UInt16) {
            guard !raw.isEmpty else { return ("", 47890) }
            let parts = raw.split(separator: ":", maxSplits: 1)
            let ip = String(parts[0]).trimmingCharacters(in: .whitespacesAndNewlines)
            let port = parts.count > 1 ? (UInt16(parts[1]) ?? 47890) : 47890
            return (ip, port)
        }

        let primary = splitHostPort(firstPart)
        let secondary = splitHostPort(secondPart)

        var lanIp = ""
        var tsIp = ""
        for ip in [primary.ip, secondary.ip] where !ip.isEmpty {
            if ip.hasPrefix("100.") && tsIp.isEmpty {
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
            if !tsIp.isEmpty { return tsIp }
            return "远程电脑"
        }()

        return VelaSavedHost(
            id: editingHostId ?? activeHostId ?? UUID().uuidString,
            name: chosenName,
            hostOs: activeHostOs,
            lanIp: lanIp,
            tailscaleIp: tsIp,
            port: primary.port,
            fingerprint: pinnedFingerprint,
            p2pEndpointId: p2pEndpointId,
            pairingToken: pairingToken,
            displayMode: displayMode,
            preferredRefreshHz: preferredRefreshHz,
            audioEnabled: audioEnabled,
            lastConnectedAt: Date().timeIntervalSince1970
        )
    }

    private func persistConnectedHost(remoteAddr: String, fingerprint: String) {
        var draft = pendingConnectHost ?? buildDraftHostFromForm()
        if !fingerprint.isEmpty {
            draft.fingerprint = fingerprint.lowercased()
        }
        if draft.lanIp.isEmpty && !remoteAddr.isEmpty && !remoteAddr.contains("p2p") {
            let parts = remoteAddr.split(separator: ":", maxSplits: 1)
            let ip = String(parts[0])
            if ip.hasPrefix("100.") {
                draft.tailscaleIp = ip
            } else {
                draft.lanIp = ip
            }
            if parts.count > 1, let p = UInt16(parts[1]) {
                draft.port = p
            }
        }
        draft.displayMode = displayMode
        draft.preferredRefreshHz = preferredRefreshHz
        draft.audioEnabled = audioEnabled
        draft.lastConnectedAt = Date().timeIntervalSince1970

        let saved = hostsStore.upsert(draft)
        activeHostId = saved.id
        activeHostName = saved.name
        pendingConnectHost = saved
        reloadSavedHosts()
    }
}

// MARK: - SwiftUI Desktop Viewer Root View

struct VelaDesktopViewerView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaDesktopViewerViewModel

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        ZStack(alignment: .top) {
            if model.isConnected {
                connectedWorkspace
            } else {
                computersHubView
            }
        }
        .frame(minWidth: 920, minHeight: 600)
        .background(model.isConnected ? Color.black : palette.canvasBg)
        .sheet(item: $model.renameTargetHost) { target in
            renameHostSheet(target: target)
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

                if model.isFullScreen && model.showFullScreenHud {
                    VStack {
                        fullScreenFloatingHud
                            .padding(.top, 12)
                        Spacer()
                    }
                    .transition(.move(edge: .top).combined(with: .opacity))
                    .onHover { hovering in
                        model.handleFullScreenEdgeHover(hovering)
                    }
                }

                VStack {
                    Spacer()
                    if let notice = model.focusNoticeText {
                        HStack(spacing: 10) {
                            Image(systemName: "hand.raised.fill")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.amber)
                            Text(notice)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.white)
                            Button("临时接管") {
                                model.confirmFocusBorrow()
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(.white)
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
                    } else if model.remoteScreenLocked {
                        HStack(spacing: 7) {
                            Image(systemName: "lock.fill")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(palette.accent)
                            Text("远程电脑已锁屏 · 可直接键入密码解锁")
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(.white.opacity(0.92))
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(.ultraThinMaterial, in: Capsule())
                        .padding(.bottom, 14)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var connectedToolbar: some View {
        HStack(spacing: 8) {
            VelaEmblemView(size: 20)

            HStack(spacing: 6) {
                Image(systemName: hostOsIcon(model.activeHostOs))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.accent)
                Text(model.activeHostName.isEmpty ? "远程桌面" : model.activeHostName)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                    .lineLimit(1)
            }

            if !telemetrySummaryText.isEmpty {
                VelaStatusPill(text: telemetrySummaryText, tone: .accent)
            }

            Spacer(minLength: 8)

            displayModeMenu(compact: false)
            refreshRateMenu(compact: false)

            toolbarIconButton(
                icon: model.audioEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                active: model.audioEnabled,
                help: model.audioEnabled ? "静音远程声音" : "开启远程声音"
            ) {
                model.toggleAudio()
            }

            toolbarIconButton(
                icon: "doc.on.clipboard",
                active: model.clipboardSyncEnabled,
                help: model.clipboardSyncEnabled ? "双向剪贴板已开启" : "双向剪贴板已暂停"
            ) {
                model.toggleClipboardSync()
            }

            toolbarIconButton(
                icon: "arrow.up.left.and.arrow.down.right",
                active: false,
                help: "进入全屏 (⌃⌘F)"
            ) {
                model.onRequestToggleFullScreen?()
            }

            Button {
                model.disconnect()
            } label: {
                Text("断开")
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

    private var fullScreenFloatingHud: some View {
        HStack(spacing: 10) {
            VelaEmblemView(size: 18)
            Text(model.activeHostName.isEmpty ? "远程桌面" : model.activeHostName)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
                .lineLimit(1)

            if !telemetrySummaryText.isEmpty {
                Text(telemetrySummaryText)
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(Color(hex: 0x7AF0FA))
            }

            Divider()
                .frame(height: 14)
                .overlay(Color.white.opacity(0.2))

            displayModeMenu(compact: true)
            refreshRateMenu(compact: true)

            Button {
                model.toggleAudio()
            } label: {
                Image(systemName: model.audioEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(model.audioEnabled ? Color(hex: 0x7AF0FA) : .white.opacity(0.55))
                    .frame(width: 24, height: 24)
            }
            .buttonStyle(.plain)
            .help(model.audioEnabled ? "静音远程声音" : "开启远程声音")

            Button {
                model.onRequestToggleFullScreen?()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.down.right.and.arrow.up.left")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text("退出全屏")
                        .font(.system(size: 11, weight: .semibold))
                }
                .foregroundStyle(.white)
                .padding(.horizontal, 9)
                .padding(.vertical, 4)
                .background(Color.white.opacity(0.14), in: Capsule())
            }
            .buttonStyle(.plain)

            Button {
                model.disconnect()
            } label: {
                Text("断开")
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
        Menu {
            ForEach(VelaViewerDisplayMode.allCases, id: \.self) { mode in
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
            Divider()
            Button("立即适配当前窗口尺寸") {
                model.applyCurrentDisplayTargetToRemote(force: true)
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "display")
                    .font(.system(size: 10.5, weight: .semibold))
                Text(model.displayMode.shortBadge)
                    .font(.system(size: 11, weight: .semibold))
            }
            .foregroundStyle(compact ? .white : palette.inkSecondary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(
                compact ? Color.white.opacity(0.12) : palette.wellBg,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .help("分辨率与缩放模式")
    }

    private func refreshRateMenu(compact: Bool) -> some View {
        let autoHz = model.effectiveTargetRefreshHz()
        let label = model.preferredRefreshHz == 0
            ? "自动 \(autoHz)Hz"
            : "\(model.preferredRefreshHz)Hz"
        return Menu {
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
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "bolt.fill")
                    .font(.system(size: 9.5, weight: .semibold))
                Text(label)
                    .font(.system(size: 11, weight: .semibold))
            }
            .foregroundStyle(compact ? .white : palette.inkSecondary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(
                compact ? Color.white.opacity(0.12) : palette.wellBg,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .help("目标帧率上限")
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
                Text("Vela 桌面控制")
                    .font(.system(size: 13.5, weight: .bold))
                    .foregroundStyle(palette.inkPrimary)
                Text("支持原生全屏 (⌃⌘F) · 硬件低延迟解码 · 自动保存主机")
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
                    Text("粘贴配对码并连接")
                        .font(.system(size: 12, weight: .semibold))
                }
                .foregroundStyle(.white)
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
                    Text(model.showManualForm ? "收起手动连接" : "手动添加")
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
            Button("取消") {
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
            title: "已保存的电脑",
            icon: "bookmark.fill",
            trailing: {
                if !model.savedHosts.isEmpty {
                    VelaStatusPill(text: "\(model.savedHosts.count) 台", tone: .neutral)
                }
            }
        ) {
            if model.savedHosts.isEmpty {
                HStack(spacing: 12) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 22))
                        .foregroundStyle(palette.inkTertiary)
                    VStack(alignment: .leading, spacing: 3) {
                        Text("还没有已保存的远程电脑")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(palette.inkPrimary)
                        Text("在 Windows 或另一台 Mac 的 Vela 中点击「复制配对码」，再点右上角「粘贴配对码并连接」，连接后会自动保存。")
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
                    Button("编辑连接信息") { model.loadHostForEditing(host) }
                    Button("重命名") { model.beginRename(host) }
                    Divider()
                    Button("删除", role: .destructive) { model.deleteSavedHost(host) }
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
                VelaStatusPill(text: host.displayMode.shortBadge, tone: .neutral, icon: "display")
                VelaStatusPill(
                    text: host.audioEnabled ? "声音开" : "静音",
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
                        Text("连接")
                            .font(.system(size: 11.5, weight: .semibold))
                    }
                    .foregroundStyle(.white)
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
            title: "局域网发现 (Bonjour)",
            icon: "dot.radiowaves.left.and.right",
            trailing: {
                VelaStatusPill(
                    text: model.discoveredHosts.isEmpty ? "扫描中" : "\(model.discoveredHosts.count) 台在线",
                    tone: model.discoveredHosts.isEmpty ? .neutral : .green,
                    showDot: !model.discoveredHosts.isEmpty
                )
            }
        ) {
            if model.discoveredHosts.isEmpty {
                Text("正在监听同一局域网内运行的 Vela Windows / macOS 主机…")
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
                                Text("连接")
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
            title: model.editingHostId == nil ? "手动连接与保存" : "编辑已保存主机",
            icon: "network"
        ) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    labeledField("备注名称", placeholder: "例如：书房 Windows 台式机", text: $model.hostNameInput)
                    labeledField("地址 (IP:端口)", placeholder: "192.168.1.62:47890", text: $model.hostAddress, monospaced: true)
                }
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("配对码（首次配对必填，已配对可留空）")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(palette.inkTertiary)
                        SecureField("输入目标电脑显示的配对码", text: $model.pairingToken)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(palette.inkPrimary)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 7)
                            .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    labeledField("P2P Endpoint ID（可选）", placeholder: "跨网直连 ID", text: $model.p2pEndpointId, monospaced: true)
                }

                HStack(spacing: 10) {
                    Picker("分辨率模式", selection: $model.displayMode) {
                        ForEach(VelaViewerDisplayMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .frame(maxWidth: 250)

                    Spacer()

                    Button("仅保存") {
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
                        Text("保存并连接")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(.white)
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

    private func renameHostSheet(target: VelaSavedHost) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("重命名电脑")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(palette.inkPrimary)
            TextField("输入新名称", text: $model.renameDraft)
                .textFieldStyle(.roundedBorder)
                .onSubmit { model.commitRename() }
            HStack {
                Spacer()
                Button("取消") {
                    model.renameTargetHost = nil
                }
                Button("保存") {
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

// MARK: - Window Controller with Native macOS Full Screen & Activation Policy Lifecycle

@MainActor
final class VelaDesktopViewerWindowController: NSObject, NSWindowDelegate {
    static let shared = VelaDesktopViewerWindowController()

    private var window: NSWindow?
    private var viewModel: VelaDesktopViewerViewModel?
    private var didInstallMenuBar = false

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
            window.makeKeyAndOrderFront(nil)
            NSApplication.shared.activate(ignoringOtherApps: true)
            return
        }

        let vm = VelaDesktopViewerViewModel(localHostFingerprint: localHostFingerprint)
        self.viewModel = vm

        let hosting = NSHostingController(rootView: VelaDesktopViewerView(model: vm))
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1200, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "Vela 桌面控制"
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

        vm.onRequestToggleFullScreen = { [weak win] in
            win?.toggleFullScreen(nil)
        }

        win.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate(ignoringOtherApps: true)
        self.window = win
    }

    // MARK: - NSWindowDelegate

    func windowDidEnterFullScreen(_ notification: Notification) {
        viewModel?.updateFullScreenState(true)
        if let canvas = viewModel?.canvasView {
            window?.makeFirstResponder(canvas)
        }
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        viewModel?.updateFullScreenState(false)
    }

    func windowDidEndLiveResize(_ notification: Notification) {
        viewModel?.requestAdaptiveResizeDebounced()
    }

    func windowWillClose(_ notification: Notification) {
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
        appMenu.addItem(withTitle: "隐藏 Vela", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "退出 Vela", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        mainMenu.addItem(appItem)

        // Edit menu (enables Cmd+C/V/X/A inside host address & pairing fields)
        let editItem = NSMenuItem()
        let editMenu = NSMenu(title: "编辑")
        editMenu.addItem(withTitle: "剪切", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "拷贝", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "粘贴", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "全选", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        mainMenu.addItem(editItem)

        // View menu (native Full Screen Ctrl+Cmd+F)
        let viewItem = NSMenuItem()
        let viewMenu = NSMenu(title: "显示")
        let fsItem = NSMenuItem(
            title: "进入/退出全屏",
            action: #selector(NSWindow.toggleFullScreen(_:)),
            keyEquivalent: "f"
        )
        fsItem.keyEquivalentModifierMask = [.control, .command]
        viewMenu.addItem(fsItem)
        viewItem.submenu = viewMenu
        mainMenu.addItem(viewItem)

        // Window menu
        let winItem = NSMenuItem()
        let winMenu = NSMenu(title: "窗口")
        winMenu.addItem(withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        winMenu.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        winItem.submenu = winMenu
        mainMenu.addItem(winItem)

        NSApplication.shared.mainMenu = mainMenu
    }
}
