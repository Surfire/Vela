import AppKit
import CVelaCore
import CoreGraphics
import Darwin
import Foundation
import IOKit.pwr_mgt
import UserNotifications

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

    private let serverHandleLock = NSLock()
    private var serverHandle: OpaquePointer?
    public let displayManager = VirtualDisplayManager()
    public let inputEngine = InputAndAXEngine()
    public let p2pBridge = VelaP2PBridge()
    public let workspaceProfileStore: WorkspaceProfileStore
    public let windowOrchestrator = WindowOrchestrator()
    public let telemetry: SessionTelemetry
    public let clientMicReceiver = ClientMicReceiver()
    private let cursorTracker = CursorOverlayTracker()
    private let usbAdbWatcher = UsbAdbBridgeWatcher()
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
    private let workQueue = DispatchQueue(label: "app.vela.host.ctrl", qos: .userInitiated)
    private let inputFastQueue = DispatchQueue(label: "app.vela.host.input.fast", qos: .userInteractive)
    private let fastControlQueue = DispatchQueue(label: "app.vela.host.ctrl.fast", qos: .userInteractive)
    private static let fastControlQueueKey = DispatchSpecificKey<UInt8>()
    private static let inputFastQueueKey = DispatchSpecificKey<UInt8>()
    private let iconQueue = DispatchQueue(label: "app.vela.host.icons", qos: .utility)
    private let fileQueue = DispatchQueue(label: "app.vela.host.files", qos: .utility)
    private let displayBoundsLock = NSLock()
    private var cachedDisplayBounds: CGRect = .zero
    private var appActivationObserver: NSObjectProtocol?
    private var appLaunchObserver: NSObjectProtocol?
    private var screenLockedObserver: NSObjectProtocol?
    private var screenUnlockedObserver: NSObjectProtocol?
    private var sessionGeneration: UInt64 = 0
    private var explicitDisconnectReceived = false
    private var lastAccessibilityWarnUptime: TimeInterval = 0
    private var isClientConnected = false
    private var activeStreamTarget: (displayID: CGDirectDisplayID, width: UInt16, height: UInt16, codec: VelaVideoCodec)?
    private var pendingLockedDisplaySpec: (width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation, codec: VelaVideoCodec)?
    private var cachedScreenSharingAvailable: Bool = true
    private var lastLeftDownPoint: CGPoint?
    private var pendingWindowReturnItem: DispatchWorkItem?
    private var autoFollowWorkItem: DispatchWorkItem?
    private let unlockAssertionLock = NSLock()
    private var unlockDisplayAssertionID: IOPMAssertionID = 0
    private var unlockDisplayAssertionTimer: DispatchWorkItem?
    private var unlockAssertionGeneration: UInt64 = 0
    private var nextFileTransferId: UInt64 = 1
    private var incomingFiles: [UInt64: (filename: String, sizeBytes: UInt64, sha256Hex: String)] = [:]
    private var outgoingFiles: [UInt64: URL] = [:]
    private let statusLock = NSLock()
    private var _onStatusChange: (@Sendable (_ connectedClient: String?) -> Void)?
    private var _onFileTransferNotice: (@Sendable (_ message: String) -> Void)?
    private var _autoReturnPulledWindows: Bool = true
    private var _clipboardSyncEnabled: Bool = true
    private var _pairingToken: String = ""

    /// Active pairing token required for first-time mutual Ed25519 peer enrollment.
    public var pairingToken: String {
        statusLock.withLock { _pairingToken }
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
        telemetry: SessionTelemetry = SessionTelemetry()
    ) {
        self.workspaceProfileStore = workspaceProfileStore
        self.telemetry = telemetry
        self.fastControlQueue.setSpecific(key: Self.fastControlQueueKey, value: 1)
        self.inputFastQueue.setSpecific(key: Self.inputFastQueueKey, value: 1)
        self.capturePipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { [weak self] gopId, frameId, ptsUs, w, h, codec, flags, annexB in
                self?.sendVideo(gopId: gopId, frameId: frameId, ptsUs: ptsUs, width: w, height: h, codec: codec, flags: flags, data: annexB)
            },
            onStill: { [weak self] gopId, frameId, w, h, fmt, payload in
                self?.sendStill(gopId: gopId, frameId: frameId, width: w, height: h, format: fmt, data: payload)
            },
            onAudio: { [weak self] seq, ptsUs, sampleRate, channels, codec, data in
                self?.sendAudioFrame(seq: seq, ptsUs: ptsUs, sampleRate: sampleRate, channels: channels, codec: codec, data: data)
            }
        ), telemetry: telemetry)
        self.clipboardSync = ClipboardSyncManager(enabled: true) { [weak self] payload in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                guard let self, self.isClientConnected else { return }
                switch payload {
                case let .text(text, _):
                    if let data = ProtocolCodec.clipboardPush(text: text) {
                        self.sendControl(data)
                    }
                case let .image(mime, dataBase64, contentHash):
                    if let data = ProtocolCodec.clipboardImage(mime: mime, dataBase64: dataBase64, contentHash: contentHash) {
                        self.sendControl(data)
                    }
                }
            }
        }
    }

    deinit {
        if serverHandleLock.withLock({ serverHandle != nil }) {
            stop()
        } else {
            releaseUnlockDisplayAwakeAssertion()
            autoFollowWorkItem?.cancel()
            removeAppActivationObserver()
            removeScreenLockObservers()
        }
    }

    private func currentServerHandle() -> OpaquePointer? {
        serverHandleLock.withLock { serverHandle }
    }

    private func updateCachedDisplayBounds(_ bounds: CGRect? = nil) {
        let resolved = bounds ?? displayManager.currentBounds
        displayBoundsLock.withLock {
            cachedDisplayBounds = resolved
        }
    }

    private func snapshotDisplayBounds() -> CGRect {
        let snap = displayBoundsLock.withLock { cachedDisplayBounds }
        if snap.width > 1 && snap.height > 1 {
            return snap
        }
        let fresh = displayManager.currentBounds
        displayBoundsLock.withLock {
            cachedDisplayBounds = fresh
        }
        return fresh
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
        let selfPtr = Unmanaged.passUnretained(self).toOpaque()
        let config = VelaServerStartConfig(
            bindAddr: bindAddr,
            certDir: certDir,
            enableP2P: enableP2P,
            customRelayURL: customRelayURL
        )
        guard let handle = p2pBridge.startServerEx(
            config: config,
            callback: hostEventTrampoline,
            userdata: selfPtr
        ) else { return nil }
        serverHandleLock.withLock {
            self.serverHandle = handle
        }
        let initialToken = Self.readPairingToken(handle: handle)
        statusLock.withLock { _pairingToken = initialToken }
        updateCachedDisplayBounds()
        _ = p2pBridge.setFileDownloadDir(handle: handle, directory: VelaP2PBridge.defaultDownloadDirectoryURL.path)
        _ = p2pBridge.p2pEndpointId(handle: handle)
        installAppActivationObserver()
        installScreenLockObservers()
        usbAdbWatcher.start()
        refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration: nil, locked: false)

        var fpBuf = [CChar](repeating: 0, count: 128)
        let fpLen = vela_server_fingerprint(handle, &fpBuf, fpBuf.count)
        let fp = String(decoding: fpBuf.prefix(fpLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        let port = vela_server_port(handle)
        return (port, fp)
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
        guard let handle = currentServerHandle() else { return nil }
        var buf = [CChar](repeating: 0, count: 128)
        let n = vela_server_rotate_pairing_token(handle, &buf, buf.count)
        guard n > 0 else { return nil }
        let rotated = String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        statusLock.withLock { _pairingToken = rotated }
        return rotated
    }

    /// Computes SHA-256 on a background queue, emits `FileOffer`, and invokes `VelaP2PBridge.sendFile`.
    public func sendFileToClient(
        url: URL,
        completion: @escaping @Sendable (Result<UInt64, Error>) -> Void
    ) {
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
                let sha256Hex = try VelaUpdater.sha256Hex(of: url)
                let safeFilename = ProtocolCodec.sanitizeFilename(url.lastPathComponent)

                self.workQueue.async { [weak self] in
                    guard let self else { return }
                    guard self.isClientConnected, self.currentServerHandle() != nil else {
                        completion(.failure(NSError(
                            domain: "VelaFileTransfer",
                            code: 2,
                            userInfo: [NSLocalizedDescriptionKey: "当前未连接客户端"]
                        )))
                        return
                    }
                    let transferId = self.nextFileTransferId
                    self.nextFileTransferId &+= 1
                    self.outgoingFiles[transferId] = url

                    if let offer = ProtocolCodec.fileOffer(
                        transferId: transferId,
                        filename: safeFilename,
                        sizeBytes: sizeBytes,
                        sha256Hex: sha256Hex
                    ) {
                        self.sendControl(offer)
                        print("[vela-file] Sent FileOffer #\(transferId): \(safeFilename) (\(sizeBytes) bytes, sha256=\(sha256Hex.prefix(12))); awaiting peer acceptance")
                        completion(.success(transferId))
                    } else {
                        self.outgoingFiles.removeValue(forKey: transferId)
                        completion(.failure(NSError(
                            domain: "VelaFileTransfer",
                            code: 3,
                            userInfo: [NSLocalizedDescriptionKey: "无法编码文件发送请求"]
                        )))
                    }
                }
            } catch {
                completion(.failure(error))
            }
        }
    }

    public func teardownVirtualDisplayNow() {
        cursorTracker.stop()
        _ = capturePipeline?.enqueueStop()
        inputEngine.returnAllPulledWindows(synchronous: true)
        displayManager.teardownNow()
        updateCachedDisplayBounds()
    }

    public func stop() {
        releaseUnlockDisplayAwakeAssertion()
        autoFollowWorkItem?.cancel()
        autoFollowWorkItem = nil
        usbAdbWatcher.stop()
        cursorTracker.stop()
        clipboardSync?.stopMonitoring()
        removeAppActivationObserver()
        removeScreenLockObservers()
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
        inputEngine.returnAllPulledWindows(synchronous: true)
        displayManager.teardownNow()
        updateCachedDisplayBounds()
        workspaceProfileStore.flush()
        let handleToStop: OpaquePointer? = serverHandleLock.withLock {
            let h = serverHandle
            serverHandle = nil
            return h
        }
        // Drain in-flight hot-path Ping/ABR/FastInput closures AFTER clearing `serverHandle = nil`
        // so no concurrent FFI send can race `vela_server_stop(h)`.
        if DispatchQueue.getSpecific(key: Self.fastControlQueueKey) == nil {
            fastControlQueue.sync {}
        }
        if DispatchQueue.getSpecific(key: Self.inputFastQueueKey) == nil {
            inputFastQueue.sync {}
        }
        if let h = handleToStop {
            vela_server_stop(h)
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
            // Reserved for offloaded peer binary assets (0x07); handled off the control hot path.
            return

        case UInt32(VELA_EVENT_ABR_UPDATE):
            fastControlQueue.async { [weak self] in
                guard let self else { return }
                if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                   let kbps = (obj["target_bitrate_kbps"] as? NSNumber)?.uint32Value,
                   let fps = (obj["target_fps"] as? NSNumber)?.uint8Value {
                    self.capturePipeline?.updateBitrate(kbps: kbps, fps: fps)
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
                    if let pong = ProtocolCodec.pong(tsUs: tsUs, rttUs: procUs, fps: currentFps, bitrateKbps: currentKbps) {
                        self.sendControl(pong)
                    }
                }
                return
            }
            switch msg {
            case .pointerMove, .pointerDelta, .pointerButton, .confirmFocusBorrow, .scroll, .pinchZoom, .switchSpace:
                // Keep ALL pointer/gesture mutations strictly FIFO with binary `FastInput` on `inputFastQueue`
                // so clicks/drags are never overtaken by subsequent pointer deltas while `workQueue` runs AX/window IPC.
                inputFastQueue.async { [weak self] in
                    self?.handleFastPointerControl(msg)
                }
            default:
                workQueue.async { [weak self] in
                    self?.handleControl(msg)
                }
            }
            return

        default:
            break
        }

        workQueue.async { [weak self] in
            guard let self else { return }
            switch kind {
            case UInt32(VELA_EVENT_CLIENT_CONNECTED):
                let remote = String(data: data, encoding: .utf8) ?? "?"
                print("[vela-host] Client connected: \(remote)")
                self.isClientConnected = true
                self.pendingWindowReturnItem?.cancel()
                self.pendingWindowReturnItem = nil
                self.explicitDisconnectReceived = false
                self.targetRefreshHz = 60
                self.displayPlacement = .corner
                self.requestedColorMode = .auto
                self.clientSupportsHevc10Bit = false
                self.clientSupportsHevc444 = false
                self.clientSupportsCursor = false
                self.currentClientDeviceKey = nil
                self.restoredSavedWorkspaceProfile = false
                self.windowOrchestrator.resetSessionState(clearIconCache: true)
                self.clientMicReceiver.reset()
                self.cursorTracker.stop()
                self.capturePipeline?.dynamicMaxBitrateKbps = CapturePipeline.maxBitrateKbps
                self.capturePipeline?.setAudioEnabled(true)
                self.clipboardSync?.startMonitoring()
                self.onStatusChange?(remote)

            case UInt32(VELA_EVENT_CLIENT_DISCONNECTED):
                let remote = String(data: data, encoding: .utf8) ?? "?"
                let wasExplicit = self.explicitDisconnectReceived
                self.explicitDisconnectReceived = false
                self.isClientConnected = false
                self.activeStreamTarget = nil
                self.autoFollowWorkItem?.cancel()
                self.autoFollowWorkItem = nil
                self.currentClientDeviceKey = nil
                self.restoredSavedWorkspaceProfile = false
                self.windowOrchestrator.resetSessionState(clearIconCache: false)
                self.clientMicReceiver.reset()
                self.releaseUnlockDisplayAwakeAssertion()
                self.incomingFiles.removeAll()
                self.outgoingFiles.removeAll()
                self.cursorTracker.stop()
                self.clipboardSync?.stopMonitoring()
                self.inputEngine.resetPressedButtons()
                self.onStatusChange?(nil)
                _ = self.capturePipeline?.enqueueStop()
                let shouldAutoReturn = self.autoReturnPulledWindows
                if wasExplicit {
                    if shouldAutoReturn {
                        print("[vela-host] Client cleanly disconnected: \(remote) (returning pulled windows & tearing down virtual display immediately)")
                        self.inputEngine.returnAllPulledWindows()
                    } else {
                        print("[vela-host] Client cleanly disconnected: \(remote) (tearing down virtual display immediately)")
                    }
                    self.displayManager.teardownNow()
                    self.updateCachedDisplayBounds()
                } else {
                    if shouldAutoReturn {
                        print("[vela-host] Client disconnected unexpectedly: \(remote) (auto-return windows in 15s & teardown display in 20s unless reconnected)")
                        self.pendingWindowReturnItem?.cancel()
                        let returnItem = DispatchWorkItem { [weak self] in
                            print("[vela-host] Reconnect grace elapsed; returning pulled windows to physical displays")
                            self?.inputEngine.returnAllPulledWindows()
                        }
                        self.pendingWindowReturnItem = returnItem
                        self.workQueue.asyncAfter(deadline: .now() + 15.0, execute: returnItem)
                    } else {
                        print("[vela-host] Client disconnected unexpectedly: \(remote) (tearing down virtual display in 20s unless reconnected)")
                    }
                    self.displayManager.scheduleLazyTeardown(afterSeconds: 20) { [weak self] in
                        self?.inputEngine.returnAllPulledWindows()
                        self?.updateCachedDisplayBounds()
                    }
                }

            case UInt32(VELA_EVENT_FILE_RECEIVED):
                self.handleFileReceivedEvent(data)

            default:
                break
            }
        }
    }

    private func handleFastInputEvent(_ data: Data) {
        guard let pkt = FastInputPacket.decode(data) else { return }
        let bounds = snapshotDisplayBounds()
        switch pkt.op {
        case .pointerMove:
            inputEngine.movePointerAbsolute(xNorm: Double(pkt.f0), yNorm: Double(pkt.f1), displayBounds: bounds)
            cursorTracker.notifyPointerMoved()
        case .pointerDelta:
            inputEngine.movePointerDelta(dx: Double(pkt.f0), dy: Double(pkt.f1), displayBounds: bounds)
            cursorTracker.notifyPointerMoved()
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
            inputEngine.handleStylus(
                xNorm: Double(pkt.f0),
                yNorm: Double(pkt.f1),
                pressure: pkt.f2,
                tiltX: pkt.f3,
                tiltY: pkt.f4,
                flags: pkt.flags,
                displayBounds: bounds
            )
            cursorTracker.notifyPointerMoved()
            if isContact {
                workQueue.async { [weak self] in
                    guard let self else { return }
                    self.baselineKnownWindowsIfRemoteWasIdle()
                    self.windowOrchestrator.recordRemoteInput()
                }
            }
        }
    }

    /// Handles pointer/gesture `ControlMessage` events serially on `inputFastQueue` in strict FIFO
    /// order with binary `FastInputPacket` moves/deltas/scrolls, hopping asynchronously to `workQueue`
    /// only for heavy window-baseline / AX editable-focus probes.
    private func handleFastPointerControl(_ msg: IncomingControl) {
        let bounds = snapshotDisplayBounds()
        switch msg {
        case let .pointerMove(x, y):
            inputEngine.movePointerAbsolute(xNorm: x, yNorm: y, displayBounds: bounds)
            cursorTracker.notifyPointerMoved()

        case let .pointerDelta(dx, dy):
            inputEngine.movePointerDelta(dx: dx, dy: dy, displayBounds: bounds)
            cursorTracker.notifyPointerMoved()

        case let .pointerButton(x, y, btn, down, useCur):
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
                workQueue.async { [weak self] in
                    self?.baselineKnownWindowsIfRemoteWasIdle()
                }
            }
            let ok = inputEngine.handlePointerButton(
                xNorm: x, yNorm: y, button: btn, down: down, useCurrentPos: useCur,
                displayBounds: bounds, forceBorrow: false
            )
            if !ok {
                if down {
                    let targetNorm = useCur ? inputEngine.currentVirtualCursorNormalized(in: bounds) : (xNorm: x, yNorm: y)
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
            } else {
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
                let probeSnapshot = probeAfterRelease
                workQueue.async { [weak self] in
                    guard let self else { return }
                    self.recordRemoteInput(scheduleAutoFollow: !down)
                    if let probe = probeSnapshot {
                        self.scheduleEditableFocusProbe(clickPoint: probe.pt, fallbackYNorm: probe.fallbackY, displayBounds: bounds)
                    }
                }
            }

        case let .confirmFocusBorrow(x, y, btn):
            workQueue.async { [weak self] in
                self?.baselineKnownWindowsIfRemoteWasIdle()
            }
            _ = inputEngine.handlePointerButton(xNorm: x, yNorm: y, button: btn, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: true)
            _ = inputEngine.handlePointerButton(xNorm: x, yNorm: y, button: btn, down: false, useCurrentPos: false, displayBounds: bounds, forceBorrow: true)
            let clickPt = (btn == .left) ? inputEngine.mapNormalized(x, y, in: bounds) : nil
            workQueue.async { [weak self] in
                guard let self else { return }
                self.recordRemoteInput(scheduleAutoFollow: true)
                if let clickPt {
                    self.scheduleEditableFocusProbe(clickPoint: clickPt, fallbackYNorm: y, displayBounds: bounds)
                }
            }

        case let .scroll(x, y, dx, dy, phase):
            inputEngine.handleScroll(xNorm: x, yNorm: y, dx: dx, dy: dy, phase: phase, displayBounds: bounds)

        case let .switchSpace(dir):
            inputEngine.switchSpace(direction: dir, displayBounds: bounds)

        case let .pinchZoom(delta, x, y):
            inputEngine.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y, displayBounds: bounds)

        default:
            break
        }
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
            if clientSupportsHevc10Bit { return .hdr10Bit420 }
            if clientSupportsHevc444 { return .chroma444 }
            return .sdr8Bit420
        }
    }

    private func syncCursorTrackerState() {
        if isClientConnected && clientSupportsCursor && !Self.isScreenLocked() {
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

    private func startActiveCaptureStream() {
        guard let target = activeStreamTarget else { return }
        let fps = Int(targetRefreshHz)
        let colorMode = resolvedVideoColorMode()
        let hideCursor = clientSupportsCursor
        let maxKbps: UInt32 = (fps > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
        capturePipeline?.dynamicMaxBitrateKbps = maxKbps
        _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: fps), maxBitrateKbps: maxKbps)
        syncCursorTrackerState()
        guard let startTask = capturePipeline?.enqueueStart(
            displayID: target.displayID,
            width: target.width,
            height: target.height,
            codec: target.codec,
            targetFps: fps,
            colorMode: colorMode,
            hideCursor: hideCursor
        ) else { return }
        Task {
            do {
                let started = try await startTask.value
                if started {
                    print("[vela-host] Streaming display \(target.displayID) at \(target.width)x\(target.height) \(fps)Hz (\(target.codec.rawValue), mode=\(colorMode.rawValue), hideCursor=\(hideCursor))")
                }
            } catch {
                print("[vela-host] Failed to start capture (grant Screen Recording permission): \(error)")
                let nsErr = error as NSError
                let desc = nsErr.localizedDescription.lowercased()
                if nsErr.code == -3801 || desc.contains("declined") || desc.contains("permission") || desc.contains("tcc") {
                    if let notice = ProtocolCodec.focusRequiredNotice(
                        reason: "Mac 缺少录屏权限：请在系统设置 → 隐私与安全性 → 录屏与系统录音 中重新勾选 Vela Host",
                        xNorm: -1.0,
                        yNorm: -1.0
                    ) {
                        self.sendControl(notice)
                    }
                }
            }
        }
    }

    private func handleControl(_ msg: IncomingControl) {
        switch msg {
        case let .hello(clientName, w, h, scale, ori, preferCodec):
            print("[vela-host] Hello from \(clientName): \(w)x\(h) @\(scale)x \(ori.rawValue) codec=\(preferCodec.rawValue)")
            self.pendingWindowReturnItem?.cancel()
            self.pendingWindowReturnItem = nil
            self.explicitDisconnectReceived = false
            self.currentCodec = preferCodec
            self.sessionGeneration &+= 1
            self.autoFollowWorkItem?.cancel()
            self.autoFollowWorkItem = nil
            self.windowOrchestrator.resetSessionState(clearIconCache: true)

            // Restore per-device adaptive workspace profile if previously saved for this client.
            let deviceKey = WorkspaceProfileStore.normalizeDeviceKey(clientName)
            self.currentClientDeviceKey = deviceKey
            let effectiveScale: UInt8
            if let savedProfile = workspaceProfileStore.profile(forClient: deviceKey) {
                self.displayPlacement = savedProfile.resolvedPlacement
                self.targetRefreshHz = savedProfile.targetRefreshHz
                self.requestedColorMode = savedProfile.resolvedColorMode
                self.restoredSavedWorkspaceProfile = true
                effectiveScale = savedProfile.preferredScale
            } else {
                self.restoredSavedWorkspaceProfile = false
                effectiveScale = scale
                workspaceProfileStore.saveProfile(
                    forClient: deviceKey,
                    displayPlacement: displayPlacement,
                    targetRefreshHz: targetRefreshHz,
                    colorMode: requestedColorMode,
                    preferredScale: scale
                )
            }

            // FAST PATH: If Mac is currently locked, notify Android IMMEDIATELY (<5ms) BEFORE
            // touching CGVirtualDisplay or extracting 30 app icons on serial iconQueue!
            // Virtual display creation & window list sync run cleanly right after unlock.
            if Self.isScreenLocked() {
                print("[vela-host] Mac screen is currently locked; waking display natively via IOKit & holding keep-awake assertion for RFB remote unlock")
                self.holdDisplayAwakeForUnlock()
                self.pendingLockedDisplaySpec = (w, h, effectiveScale, ori, preferCodec)
                let existingBounds = displayManager.currentBounds
                let ackW = existingBounds.width > 0 ? UInt16(existingBounds.width * CGFloat(effectiveScale)) : w
                let ackH = existingBounds.height > 0 ? UInt16(existingBounds.height * CGFloat(effectiveScale)) : h
                if let ack = ProtocolCodec.helloAck(
                    hostName: Host.current().localizedName ?? "Mac",
                    width: ackW,
                    height: ackH,
                    scale: effectiveScale,
                    orientation: ori,
                    codec: preferCodec
                ) {
                    sendControl(ack)
                }
                emitHostCapabilities()
                Self.wakeDisplayNatively()
                emitCurrentScreenLockStateImmediate(locked: true)
                return
            }

            self.releaseUnlockDisplayAwakeAssertion()
            self.pendingLockedDisplaySpec = nil
            let target: (CGDirectDisplayID, UInt16, UInt16, UInt8)
            if let vd = displayManager.ensureDisplay(
                physWidth: w,
                physHeight: h,
                scale: effectiveScale,
                orientation: ori,
                refreshHz: targetRefreshHz,
                placement: displayPlacement
            ) {
                target = vd
            } else {
                let mainID = CGMainDisplayID()
                let b = CGDisplayBounds(mainID)
                target = (mainID, UInt16(b.width), UInt16(b.height), 1)
                print("[vela-host] Warning: CGVirtualDisplay unavailable; falling back to main display \(mainID)")
            }
            updateCachedDisplayBounds()

            if let ack = ProtocolCodec.helloAck(
                hostName: Host.current().localizedName ?? "Mac",
                width: target.1,
                height: target.2,
                scale: target.3,
                orientation: ori,
                codec: preferCodec
            ) {
                sendControl(ack)
            }
            emitHostCapabilities()
            emitCurrentScreenLockStateImmediate(locked: false)

            // Emit current frontmost app right after HelloAck
            if let front = NSWorkspace.shared.frontmostApplication {
                let bundleId = front.bundleIdentifier ?? ""
                let appName = front.localizedName ?? ""
                if !bundleId.isEmpty || !appName.isEmpty {
                    emitActiveAppChanged(bundleId: bundleId, appName: appName)
                }
            }

            self.activeStreamTarget = (target.0, target.1, target.2, preferCodec)

            // Start ScreenCaptureKit + VideoToolbox pipeline immediately before window icon extraction
            startActiveCaptureStream()

            // Seed known windows baseline right after virtual display creation so pre-existing
            // Mac windows are never mistaken for newly spawned windows during remote control.
            seedKnownWindowsSnapshot()

            // Send initial window list and lazily push unseen app icons
            sendWindowListAndMissingIcons()

        case let .setOrientation(ori, w, h, scale):
            print("[vela-host] Orientation change -> \(ori.rawValue) (\(w)x\(h) @\(scale)x)")
            guard let vd = displayManager.ensureDisplay(
                physWidth: w,
                physHeight: h,
                scale: scale,
                orientation: ori,
                refreshHz: targetRefreshHz,
                placement: displayPlacement
            ) else { return }
            let bounds = displayManager.currentBounds
            updateCachedDisplayBounds(bounds)
            inputEngine.refitPulledWindows(to: bounds)
            if let changed = ProtocolCodec.displayChanged(width: vd.1, height: vd.2, scale: vd.3, orientation: ori) {
                sendControl(changed)
            }
            let codec = self.currentCodec
            self.activeStreamTarget = (vd.0, vd.1, vd.2, codec)
            startActiveCaptureStream()

        case let .pointerMove(x, y):
            inputEngine.movePointerAbsolute(xNorm: x, yNorm: y, displayBounds: snapshotDisplayBounds())
            cursorTracker.notifyPointerMoved()

        case let .pointerDelta(dx, dy):
            inputEngine.movePointerDelta(dx: dx, dy: dy, displayBounds: snapshotDisplayBounds())
            cursorTracker.notifyPointerMoved()

        case let .pointerButton(x, y, btn, down, useCur):
            let bounds = snapshotDisplayBounds()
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
                baselineKnownWindowsIfRemoteWasIdle()
            }
            let ok = inputEngine.handlePointerButton(
                xNorm: x, yNorm: y, button: btn, down: down, useCurrentPos: useCur,
                displayBounds: bounds, forceBorrow: false
            )
            if !ok {
                if down {
                    let targetNorm = useCur ? inputEngine.currentVirtualCursorNormalized(in: bounds) : (xNorm: x, yNorm: y)
                    if let notice = ProtocolCodec.focusRequiredNotice(
                        reason: "Mac 物理键鼠活跃中，点此临时借用焦点",
                        xNorm: targetNorm.xNorm,
                        yNorm: targetNorm.yNorm
                    ) {
                        sendControl(notice)
                    }
                } else if !down && btn == .left {
                    // Suppress recordRemoteInput & scheduleEditableFocusProbe on mouse-up when mouse-down was rejected.
                    lastLeftDownPoint = nil
                }
            } else {
                recordRemoteInput(scheduleAutoFollow: !down)
                if btn == .left {
                    let pt = useCur
                        ? inputEngine.currentVirtualCursorPoint(in: bounds)
                        : inputEngine.mapNormalized(x, y, in: bounds)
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
                        // Never summon the Android keyboard after dragging a window or selecting text (>8pt).
                        if draggedDistance <= 8.0 {
                            let fallbackY = useCur ? inputEngine.currentCursorYNorm(in: bounds) : y
                            scheduleEditableFocusProbe(clickPoint: pt, fallbackYNorm: fallbackY, displayBounds: bounds)
                        }
                    }
                }
            }

        case let .confirmFocusBorrow(x, y, btn):
            let bounds = snapshotDisplayBounds()
            baselineKnownWindowsIfRemoteWasIdle()
            _ = inputEngine.handlePointerButton(xNorm: x, yNorm: y, button: btn, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: true)
            _ = inputEngine.handlePointerButton(xNorm: x, yNorm: y, button: btn, down: false, useCurrentPos: false, displayBounds: bounds, forceBorrow: true)
            recordRemoteInput(scheduleAutoFollow: true)
            if btn == .left {
                let clickPt = inputEngine.mapNormalized(x, y, in: bounds)
                scheduleEditableFocusProbe(clickPoint: clickPt, fallbackYNorm: y, displayBounds: bounds)
            }

        case let .scroll(x, y, dx, dy, phase):
            inputEngine.handleScroll(xNorm: x, yNorm: y, dx: dx, dy: dy, phase: phase, displayBounds: snapshotDisplayBounds())

        case let .key(code, mods, down):
            if down {
                baselineKnownWindowsIfRemoteWasIdle()
            }
            if inputEngine.handleKey(macKeycode: code, modifiers: mods, down: down) {
                recordRemoteInput(scheduleAutoFollow: true)
            }

        case let .textCommit(text, bracketed):
            baselineKnownWindowsIfRemoteWasIdle()
            inputEngine.injectUnicodeText(text, bracketedPasteIfMultiline: bracketed)
            recordRemoteInput(scheduleAutoFollow: text.contains("\n") || text.contains("\r"))

        case let .semanticTap(x, y):
            baselineKnownWindowsIfRemoteWasIdle()
            let pt = inputEngine.mapNormalized(x, y, in: displayManager.currentBounds)
            if !inputEngine.trySemanticPressSync(at: pt) {
                if let notice = ProtocolCodec.focusRequiredNotice(reason: "该控件不支持纯后台语义点击，可点击借用焦点", xNorm: x, yNorm: y) {
                    sendControl(notice)
                }
            } else {
                recordRemoteInput(scheduleAutoFollow: true)
            }

        case .windowListRequest:
            if !Self.isScreenLocked() {
                sendWindowListAndMissingIcons()
            }

        case let .windowThumbnailsRequest(maxW, maxH):
            let gen = self.sessionGeneration
            Task.detached(priority: .utility) { [weak self] in
                let thumbs = await CapturePipeline.captureWindowThumbnails(maxWidth: maxW, maxHeight: maxH)
                guard let self, let payload = ProtocolCodec.windowThumbnailsResponse(thumbs) else { return }
                self.workQueue.async { [weak self] in
                    guard let self, self.sessionGeneration == gen else { return }
                    self.sendControl(payload)
                }
            }

        case let .pullWindow(wid):
            inputEngine.pullWindowToVirtualDisplay(windowId: wid, virtualBounds: displayManager.currentBounds)
            scheduleWindowListRefresh()
            // Follow-up refresh after split-screen/tiled window retry pass (140ms) completes.
            workQueue.asyncAfter(deadline: .now() + 0.42) { [weak self] in
                self?.sendWindowListAndMissingIcons()
            }

        case let .returnWindow(wid):
            inputEngine.returnWindow(wid)
            scheduleWindowListRefresh()

        case .returnAllWindows:
            inputEngine.returnAllPulledWindows()
            scheduleWindowListRefresh()

        case let .focusWindow(wid):
            inputEngine.focusWindow(windowId: wid, virtualBounds: displayManager.currentBounds)
            scheduleWindowListRefresh()

        case let .axInspectRequest(x, y):
            inputEngine.inspectElement(xNorm: x, yNorm: y, displayBounds: displayManager.currentBounds) { [weak self] role, title, text, actions in
                if let resp = ProtocolCodec.axInspectResponse(role: role, title: title, text: text, actions: actions) {
                    self?.sendControl(resp)
                }
            }

        case let .clipboardPush(text):
            clipboardSync?.handleIncomingText(text)

        case let .switchSpace(dir):
            inputEngine.switchSpace(direction: dir, displayBounds: displayManager.currentBounds)

        case let .pinchZoom(delta, x, y):
            inputEngine.pinchZoom(scaleDelta: delta, xNorm: x, yNorm: y, displayBounds: displayManager.currentBounds)

        case let .audioControl(enabled):
            capturePipeline?.setAudioEnabled(enabled)
            print("[vela-host] AudioControl updated (enabled=\(enabled))")

        case let .audioMicControl(micEnabled):
            clientMicReceiver.setMicEnabled(micEnabled)
            print("[vela-host] AudioMicControl updated (micEnabled=\(micEnabled))")

        case .requestKeyframe:
            capturePipeline?.requestKeyframe()

        case let .clipboardImage(mime, dataBase64, contentHash):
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
            guard vela_server_authorize_file_transfer(handle, transferId, sizeBytes) else {
                if let reject = ProtocolCodec.fileResponse(transferId: transferId, accepted: false, reason: "file_transfer_not_authorized") {
                    sendControl(reject)
                }
                return
            }
            incomingFiles[transferId] = (filename: safeName, sizeBytes: sizeBytes, sha256Hex: sha256Hex)
            if let accept = ProtocolCodec.fileResponse(transferId: transferId, accepted: true, reason: "") {
                sendControl(accept)
            }
            print("[vela-file] Accepted FileOffer #\(transferId): \(safeName) (\(sizeBytes) bytes) -> \(downloadDir)")

        case let .fileResponse(transferId, accepted, reason):
            if accepted {
                if let url = outgoingFiles[transferId], let handle = currentServerHandle() {
                    let started = p2pBridge.sendFile(handle: handle, transferId: transferId, filePath: url.path)
                    if started {
                        print("[vela-file] Peer accepted FileOffer #\(transferId); streaming \(url.lastPathComponent)")
                    } else {
                        outgoingFiles.removeValue(forKey: transferId)
                        print("[vela-file] Failed to start file stream #\(transferId)")
                        onFileTransferNotice?("文件发送失败：无法读取文件")
                    }
                } else {
                    print("[vela-file] Peer accepted unknown/expired FileOffer #\(transferId)")
                }
            } else {
                outgoingFiles.removeValue(forKey: transferId)
                print("[vela-file] Peer rejected FileOffer #\(transferId): \(reason)")
                onFileTransferNotice?("对方已拒绝接收文件")
            }

        case let .fileProgress(transferId, bytesDone, totalBytes, done, error):
            if done {
                if !error.isEmpty {
                    let incoming = incomingFiles.removeValue(forKey: transferId)
                    let outgoing = outgoingFiles.removeValue(forKey: transferId)
                    let displayName = incoming?.filename ?? outgoing?.lastPathComponent ?? "文件 #\(transferId)"
                    print("[vela-file] File transfer #\(transferId) failed: \(displayName) error=\(error)")
                    onFileTransferNotice?("文件传输失败：\(error)")
                } else if let outgoing = outgoingFiles.removeValue(forKey: transferId) {
                    let displayName = outgoing.lastPathComponent
                    print("[vela-file] Outgoing file transfer #\(transferId) completed: \(displayName) (\(bytesDone)/\(totalBytes) bytes)")
                    onFileTransferNotice?("文件已发送：\(displayName)")
                } else if let incoming = incomingFiles[transferId] {
                    // Do NOT remove `incomingFiles[transferId]` or notify here: wait for the local
                    // `VELA_EVENT_FILE_RECEIVED` event to verify SHA-256 and atomically rename the `.part` file.
                    print("[vela-file] Peer reported upload complete for #\(transferId) (\(incoming.filename), \(bytesDone)/\(totalBytes) bytes); awaiting local hash verification")
                }
            }

        case let .clientCapabilities(
            maxRefreshHz,
            formFactor,
            placementWire,
            supportsHevc10Bit,
            supportsHevc444,
            supportsClientCursor,
            supportsStylus
        ):
            let prevHz = targetRefreshHz
            let prevColor = resolvedVideoColorMode()
            let prevCursor = clientSupportsCursor

            let capHz = VirtualDisplayManager.normalizeRefreshHz(maxRefreshHz)
            let capPlacement = VelaDisplayPlacement(wireValue: placementWire)
            let newHz: UInt16
            let newPlacement: VelaDisplayPlacement
            if restoredSavedWorkspaceProfile {
                // Preserve user's persisted per-device placement & refresh rate while respecting device ceiling.
                newHz = min(targetRefreshHz, capHz)
                newPlacement = displayPlacement
            } else {
                newHz = capHz
                newPlacement = capPlacement
            }
            targetRefreshHz = newHz
            displayPlacement = newPlacement
            clientSupportsHevc10Bit = supportsHevc10Bit
            clientSupportsHevc444 = supportsHevc444
            clientSupportsCursor = supportsClientCursor

            print("[vela-host] ClientCapabilities form=\(formFactor) hz=\(newHz) placement=\(newPlacement.wireValue) 10bit=\(supportsHevc10Bit) 444=\(supportsHevc444) cursor=\(supportsClientCursor) stylus=\(supportsStylus) restoredProfile=\(restoredSavedWorkspaceProfile)")

            _ = displayManager.setRefreshHz(newHz)
            _ = displayManager.setPlacement(newPlacement)
            updateCachedDisplayBounds()
            if !restoredSavedWorkspaceProfile, let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(
                    forClient: deviceKey,
                    displayPlacement: newPlacement,
                    targetRefreshHz: newHz
                )
            }
            let maxKbps: UInt32 = (newHz > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
            capturePipeline?.dynamicMaxBitrateKbps = maxKbps
            _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: newHz), maxBitrateKbps: maxKbps)
            syncCursorTrackerState()

            let newColor = resolvedVideoColorMode()
            if activeStreamTarget != nil && (newHz != prevHz || newColor != prevColor || clientSupportsCursor != prevCursor) {
                startActiveCaptureStream()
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
            let newHz = VirtualDisplayManager.normalizeRefreshHz(targetHz)
            let changed = (newHz != targetRefreshHz)
            targetRefreshHz = newHz
            _ = displayManager.setRefreshHz(newHz)
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, targetRefreshHz: newHz)
            }
            let maxKbps: UInt32 = (newHz > 60) ? CapturePipeline.maxHighRefreshBitrateKbps : CapturePipeline.maxBitrateKbps
            capturePipeline?.dynamicMaxBitrateKbps = maxKbps
            _ = VelaV03FFILoader.setTargetFpsCap(handle: currentServerHandle(), maxFps: UInt8(clamping: newHz), maxBitrateKbps: maxKbps)
            print("[vela-host] RefreshRateControl updated -> \(newHz)Hz")
            if changed && activeStreamTarget != nil {
                startActiveCaptureStream()
            }

        case let .videoQualityControl(colorModeWire):
            let prevColor = resolvedVideoColorMode()
            requestedColorMode = VelaVideoColorMode(wireValue: colorModeWire)
            if let deviceKey = currentClientDeviceKey {
                workspaceProfileStore.saveProfile(forClient: deviceKey, colorMode: requestedColorMode)
            }
            let newColor = resolvedVideoColorMode()
            print("[vela-host] VideoQualityControl updated -> requested=\(requestedColorMode.rawValue) resolved=\(newColor.rawValue)")
            if newColor != prevColor && activeStreamTarget != nil {
                startActiveCaptureStream()
            }

        case let .ping(tsUs):
            let currentKbps = capturePipeline?.currentBitrateKbps ?? CapturePipeline.initialBitrateKbps
            let currentFps = UInt8(clamping: capturePipeline?.currentTargetFps ?? Int(targetRefreshHz))
            if let pong = ProtocolCodec.pong(tsUs: tsUs, rttUs: 1, fps: currentFps, bitrateKbps: currentKbps) {
                sendControl(pong)
            }

        case .disconnect:
            self.explicitDisconnectReceived = true
            self.pendingWindowReturnItem?.cancel()
            self.pendingWindowReturnItem = nil
            self.autoFollowWorkItem?.cancel()
            self.autoFollowWorkItem = nil
            self.releaseUnlockDisplayAwakeAssertion()
            self.inputEngine.returnAllPulledWindows()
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
        windowOrchestrator.seedKnownWindows(candidates.map(\.windowId))
    }

    private func baselineKnownWindowsIfRemoteWasIdle() {
        guard windowOrchestrator.isRemoteInputIdle(),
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
        guard isClientConnected, !Self.isScreenLocked() else { return }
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
        guard isClientConnected, !Self.isScreenLocked() else { return }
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

    /// Declares native local user activity via IOKit (`IOPMAssertionDeclareUserActivity`,
    /// equivalent to `caffeinate -u`) so a sleeping Mac display & screensaver wake immediately
    /// before RFB lock-screen unlock runs.
    public static func wakeDisplayNatively() {
        var assertionID: IOPMAssertionID = 0
        let status = IOPMAssertionDeclareUserActivity(
            "Vela Remote Unlock Display Wake" as CFString,
            kIOPMUserActiveLocal,
            &assertionID
        )
        if status == kIOReturnSuccess && assertionID != 0 {
            IOPMAssertionRelease(assertionID)
        }
    }

    /// Holds an active IOKit `kIOPMAssertionTypePreventUserIdleDisplaySleep` assertion for up to
    /// `durationSeconds` (default 30s) so macOS does not re-sleep the display while the user
    /// authenticates biometrics on Android and establishes the RFB lock-screen unlock session.
    private func holdDisplayAwakeForUnlock(durationSeconds: TimeInterval = HostSessionController.unlockDisplayAwakeDurationSec) {
        let gen: UInt64 = unlockAssertionLock.withLock {
            unlockDisplayAssertionTimer?.cancel()
            unlockDisplayAssertionTimer = nil
            unlockAssertionGeneration &+= 1
            if unlockDisplayAssertionID == 0 {
                var newID: IOPMAssertionID = 0
                let status = IOPMAssertionCreateWithName(
                    kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
                    IOPMAssertionLevel(kIOPMAssertionLevelOn),
                    "Vela Remote Unlock Display Keep-Awake" as CFString,
                    &newID
                )
                if status == kIOReturnSuccess && newID != 0 {
                    unlockDisplayAssertionID = newID
                }
            }
            return unlockAssertionGeneration
        }
        let item = DispatchWorkItem { [weak self] in
            self?.releaseUnlockDisplayAwakeAssertion(expectedGeneration: gen)
        }
        unlockAssertionLock.withLock {
            if unlockAssertionGeneration == gen {
                unlockDisplayAssertionTimer = item
            }
        }
        workQueue.asyncAfter(deadline: .now() + durationSeconds, execute: item)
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

    /// Returns true if the current macOS GUI session is locked (`loginwindow` active).
    public static func isScreenLocked() -> Bool {
        guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        if let locked = dict["CGSSessionScreenIsLocked"] as? Bool {
            return locked
        }
        if let num = dict["CGSSessionScreenIsLocked"] as? NSNumber {
            return num.boolValue
        }
        return false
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

        // Wait briefly for "RFB " banner to verify launchd really hands off to screensharingd
        var rfd = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
        guard poll(&rfd, 1, max(timeoutMs, 250)) > 0 else { return true }
        var buf = [UInt8](repeating: 0, count: 4)
        let n = recv(fd, &buf, 4, 0)
        if n >= 4 {
            return buf[0] == 0x52 && buf[1] == 0x46 && buf[2] == 0x42 && buf[3] == 0x20 // "RFB "
        }
        return false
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
            self.workQueue.async {
                print("[vela-host] Screen locked; pausing capture & notifying connected client")
                self.autoFollowWorkItem?.cancel()
                self.autoFollowWorkItem = nil
                self.cursorTracker.stop()
                _ = self.capturePipeline?.enqueueStop()
                if self.isClientConnected {
                    self.holdDisplayAwakeForUnlock()
                    Self.wakeDisplayNatively()
                    self.emitCurrentScreenLockStateImmediate(locked: true)
                }
            }
        }
        screenUnlockedObserver = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            self.workQueue.async { [weak self] in
                guard let self else { return }
                print("[vela-host] Screen unlocked; releasing keep-awake assertion & resuming virtual display capture")
                self.releaseUnlockDisplayAwakeAssertion()
                guard self.isClientConnected else { return }
                self.emitHostCapabilities()
                self.emitCurrentScreenLockStateImmediate(locked: false)
                let gen = self.sessionGeneration
                self.workQueue.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                    guard let self, self.isClientConnected, self.sessionGeneration == gen else { return }
                    if let spec = self.pendingLockedDisplaySpec {
                        self.pendingLockedDisplaySpec = nil
                        if let vd = self.displayManager.ensureDisplay(
                            physWidth: spec.width,
                            physHeight: spec.height,
                            scale: spec.scale,
                            orientation: spec.orientation,
                            refreshHz: self.targetRefreshHz,
                            placement: self.displayPlacement
                        ) {
                            self.activeStreamTarget = (vd.0, vd.1, vd.2, spec.codec)
                            if let changed = ProtocolCodec.displayChanged(
                                width: vd.1,
                                height: vd.2,
                                scale: vd.3,
                                orientation: spec.orientation
                            ) {
                                self.sendControl(changed)
                            }
                        } else {
                            let mainID = CGMainDisplayID()
                            let b = CGDisplayBounds(mainID)
                            self.activeStreamTarget = (mainID, UInt16(b.width), UInt16(b.height), spec.codec)
                        }
                    } else if let check = self.displayManager.verifyAndRepairHiDPI(), check.repaired {
                        print("[vela-host] Repaired post-unlock virtual display \(check.displayID) back to \(check.pixelWidth)x\(check.pixelHeight) @\(check.scale)x")
                        if let existing = self.activeStreamTarget {
                            self.activeStreamTarget = (check.displayID, check.pixelWidth, check.pixelHeight, existing.codec)
                        }
                    }
                    self.updateCachedDisplayBounds()
                    guard self.activeStreamTarget != nil else { return }
                    self.startActiveCaptureStream()
                    self.seedKnownWindowsSnapshot()
                    self.sendWindowListAndMissingIcons()

                    // Secondary guard at +1.25s: macOS WindowServer + screensharingd can finish
                    // restoring display configuration slightly after screenIsUnlocked and silently
                    // revert a virtual display from 2x HiDPI down to 1x. Repair immediately if drifted.
                    self.workQueue.asyncAfter(deadline: .now() + 0.90) { [weak self] in
                        guard let self, self.isClientConnected, self.sessionGeneration == gen else { return }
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
            return
        }

        let expectedSha = offered.sha256Hex.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if !expectedSha.isEmpty && (actualSha.isEmpty || expectedSha != actualSha) {
            try? FileManager.default.removeItem(at: sourceURL)
            print("[vela-file] SHA-256 mismatch on incoming transfer #\(transferId); discarded file")
            onFileTransferNotice?("接收文件校验失败，已自动丢弃")
            return
        }

        let downloadDirURL = URL(fileURLWithPath: p2pBridge.downloadDirectory, isDirectory: true)
        let finalName = offered.filename
        var finalURL = sourceURL
        let dest = VelaP2PBridge.destinationURL(forIncomingFilename: offered.filename, in: downloadDirURL)
        if dest.path != sourceURL.path {
            do {
                try FileManager.default.moveItem(at: sourceURL, to: dest)
                finalURL = dest
            } catch {
                print("[vela-file] Kept received file at \(sourceURL.path) (rename failed: \(error))")
            }
        }
        print("[vela-file] Received file #\(transferId): \(finalURL.lastPathComponent) (\(sizeBytes) bytes) -> \(finalURL.path)")
        Self.postGentleFileReceivedNotification(filename: finalURL.lastPathComponent, directoryPath: downloadDirURL.path)
        onFileTransferNotice?("已收到文件：\(finalName)")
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

    /// Immediately sends `ScreenLockState` on `workQueue` (<1ms) using the warmed Screen Sharing cache
    /// instead of queueing behind serial `iconQueue` or blocking on a loopback TCP :5900 probe.
    private func emitCurrentScreenLockStateImmediate(locked: Bool) {
        let user = NSUserName()
        let gen = self.sessionGeneration
        if let payload = ProtocolCodec.screenLockState(
            locked: locked,
            screenSharingAvailable: self.cachedScreenSharingAvailable,
            suggestedUsername: user
        ) {
            self.sendControl(payload)
        }
        if locked {
            refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration: gen, locked: true)
        }
    }

    private func refreshScreenSharingAvailabilityAsync(reemitIfChangedForGeneration gen: UInt64?, locked: Bool) {
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let sharingOk = Self.isScreenSharingAvailable()
            self?.workQueue.async { [weak self] in
                guard let self else { return }
                let changed = (sharingOk != self.cachedScreenSharingAvailable)
                self.cachedScreenSharingAvailable = sharingOk
                if changed, let gen, self.isClientConnected, self.sessionGeneration == gen, locked {
                    if let payload = ProtocolCodec.screenLockState(
                        locked: true,
                        screenSharingAvailable: sharingOk,
                        suggestedUsername: NSUserName()
                    ) {
                        self.sendControl(payload)
                    }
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
        let wins = inputEngine.listWindows(virtualDisplayID: displayManager.displayID)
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
            guard !icons.isEmpty, let payload = ProtocolCodec.appIconsResponse(icons) else { return }
            self.workQueue.async { [weak self] in
                guard let self, self.sessionGeneration == generation else { return }
                self.sendControl(payload)
            }
        }
    }

    private func sendControl(_ data: Data) {
        guard let h = currentServerHandle() else { return }
        data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            _ = vela_server_send_control_json(h, base, data.count)
        }
    }

    private func sendVideo(gopId: UInt32, frameId: UInt32, ptsUs: UInt64, width: UInt16, height: UInt16, codec: VelaVideoCodec, flags: UInt8, data: Data) {
        guard let h = currentServerHandle() else { return }
        data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            _ = vela_server_send_video(h, gopId, frameId, ptsUs, width, height, codec.wireId, flags, base, data.count)
        }
    }

    private func sendStill(gopId: UInt32, frameId: UInt32, width: UInt16, height: UInt16, format: UInt8, data: Data) {
        guard let h = currentServerHandle() else { return }
        data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            _ = vela_server_send_still(h, gopId, frameId, width, height, format, base, data.count)
        }
    }

    private func sendAudioFrame(seq: UInt32, ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, codec: UInt8, data: Data) {
        guard let h = currentServerHandle() else { return }
        data.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            _ = vela_server_send_audio_frame(h, seq, ptsUs, sampleRate, channels, codec, base, data.count)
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
    let ctrl = Unmanaged<HostSessionController>.fromOpaque(userdata).takeUnretainedValue()
    let bytes = (data != nil && len > 0) ? Data(bytes: data!, count: len) : Data()
    ctrl.handleFfiEvent(kind: eventKind, data: bytes)
}
