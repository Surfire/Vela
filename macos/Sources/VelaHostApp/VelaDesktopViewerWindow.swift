import AppKit
import AVFoundation
import CoreMedia
import Foundation
import SwiftUI
import VelaHostCore

// MARK: - Zero-Copy Annex-B -> AVSampleBufferDisplayLayer Hardware Decoder

/// Parses Annex-B HEVC/H.264 bitstreams from `VelaClientBridge` and feeds zero-copy
/// `CMSampleBuffer`s directly into `AVSampleBufferDisplayLayer.sampleBufferRenderer`.
@MainActor
final class VelaAnnexBSampleBufferDecoder {
    private var formatDescription: CMVideoFormatDescription?
    private var activeCodec: VelaVideoCodec?
    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private var awaitingKeyframeAfterError: Bool = false

    func reset() {
        formatDescription = nil
        activeCodec = nil
        vps = nil
        sps = nil
        pps = nil
        awaitingKeyframeAfterError = false
    }

    func enqueue(_ frame: VelaDecodedVideoFrame, into displayLayer: AVSampleBufferDisplayLayer) -> Bool {
        if activeCodec != frame.codec {
            reset()
            activeCodec = frame.codec
        }

        let nalUnits = Self.splitAnnexBNALUnits(frame.annexB)
        guard !nalUnits.isEmpty else { return false }

        var vclUnits: [Data] = []
        vclUnits.reserveCapacity(nalUnits.count)
        var paramsUpdated = false

        for nalu in nalUnits where !nalu.isEmpty {
            if frame.codec == .hevc {
                let nalType = (nalu[0] >> 1) & 0x3F
                switch nalType {
                case 32: // VPS
                    if vps != nalu { vps = nalu; paramsUpdated = true }
                case 33: // SPS
                    if sps != nalu { sps = nalu; paramsUpdated = true }
                case 34: // PPS
                    if pps != nalu { pps = nalu; paramsUpdated = true }
                default:
                    vclUnits.append(nalu)
                }
            } else {
                let nalType = nalu[0] & 0x1F
                switch nalType {
                case 7: // SPS
                    if sps != nalu { sps = nalu; paramsUpdated = true }
                case 8: // PPS
                    if pps != nalu { pps = nalu; paramsUpdated = true }
                default:
                    vclUnits.append(nalu)
                }
            }
        }

        if paramsUpdated || formatDescription == nil {
            rebuildFormatDescription(for: frame.codec)
        }
        guard let fmt = formatDescription, !vclUnits.isEmpty else { return false }

        var totalBytes = 0
        for unit in vclUnits {
            totalBytes += 4 + unit.count
        }
        var avccData = Data(capacity: totalBytes)
        for unit in vclUnits {
            var bigLen = UInt32(unit.count).bigEndian
            withUnsafeBytes(of: &bigLen) { avccData.append(contentsOf: $0) }
            avccData.append(unit)
        }

        var blockBuffer: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avccData.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avccData.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        guard createStatus == kCMBlockBufferNoErr, let blockBuffer else { return false }

        let copyStatus = avccData.withUnsafeBytes { raw -> OSStatus in
            guard let base = raw.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: raw.count
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return false }

        var sampleSize = avccData.count
        let pts = CMTime(value: CMTimeValue(frame.ptsUs), timescale: 1_000_000)
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var sampleBuffer: CMSampleBuffer?
        let sampleStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: fmt,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sampleStatus == noErr, let sampleBuffer else { return false }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }

        let renderer = displayLayer.sampleBufferRenderer
        if renderer.status == .failed {
            renderer.flush()
            awaitingKeyframeAfterError = true
        }
        if awaitingKeyframeAfterError && !frame.isKeyframe {
            return false
        }
        renderer.enqueue(sampleBuffer)
        if frame.isKeyframe {
            awaitingKeyframeAfterError = false
        }
        return true
    }

    private func rebuildFormatDescription(for codec: VelaVideoCodec) {
        if codec == .hevc {
            guard let vps, let sps, let pps else { return }
            let paramSets = [vps, sps, pps]
            var fmtOut: CMFormatDescription?
            let status: OSStatus = paramSets[0].withUnsafeBytes { vBuf in
                paramSets[1].withUnsafeBytes { sBuf in
                    paramSets[2].withUnsafeBytes { pBuf in
                        guard let vPtr = vBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let sPtr = sBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let pPtr = pBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                        else { return -1 }
                        let pointers: [UnsafePointer<UInt8>] = [vPtr, sPtr, pPtr]
                        let sizes: [Int] = [vBuf.count, sBuf.count, pBuf.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: pointers,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &fmtOut
                        )
                    }
                }
            }
            if status == noErr {
                formatDescription = fmtOut
            }
        } else {
            guard let sps, let pps else { return }
            var fmtOut: CMFormatDescription?
            let status: OSStatus = sps.withUnsafeBytes { sBuf in
                pps.withUnsafeBytes { pBuf in
                    guard let sPtr = sBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                          let pPtr = pBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                    else { return -1 }
                    let pointers: [UnsafePointer<UInt8>] = [sPtr, pPtr]
                    let sizes: [Int] = [sBuf.count, pBuf.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: pointers,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &fmtOut
                    )
                }
            }
            if status == noErr {
                formatDescription = fmtOut
            }
        }
    }

    static func splitAnnexBNALUnits(_ data: Data) -> [Data] {
        let bytes = [UInt8](data)
        let n = bytes.count
        guard n >= 4 else { return [] }

        var units: [Data] = []
        var i = 0
        var nalStart = -1

        while i < n {
            let is4Byte = (i + 3 < n) && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1
            let is3Byte = !is4Byte && (i + 2 < n) && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1
            if is4Byte || is3Byte {
                if nalStart >= 0 && i > nalStart {
                    units.append(Data(bytes[nalStart..<i]))
                }
                i += is4Byte ? 4 : 3
                nalStart = i
            } else {
                i += 1
            }
        }
        if nalStart >= 0 && nalStart < n {
            units.append(Data(bytes[nalStart..<n]))
        }
        return units
    }
}

// MARK: - Interactive Zero-Copy Hardware Video Canvas

@MainActor
final class VelaViewerCanvasNSView: NSView {
    let displayLayer = AVSampleBufferDisplayLayer()
    var remoteVideoSize: CGSize = .zero
    private var trackingArea: NSTrackingArea?

    var onPointerMove: ((Float, Float) -> Void)?
    var onMouseButton: ((Double, Double, VelaMouseButton, Bool) -> Void)?
    var onScroll: ((Float, Float, Float, Float, UInt8) -> Void)?
    var onKeyEvent: ((UInt16, UInt32, Bool) -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer = CALayer()
        layer?.backgroundColor = NSColor.black.cgColor
        displayLayer.videoGravity = .resizeAspect
        displayLayer.backgroundColor = NSColor.black.cgColor
        layer?.addSublayer(displayLayer)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var acceptsFirstResponder: Bool { true }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = bounds
        CATransaction.commit()
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingArea {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.activeInKeyWindow, .mouseMoved, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingArea = area
    }

    private static func aspectFittedVideoRect(videoSize: CGSize, in bounds: CGRect) -> CGRect {
        guard bounds.width > 0, bounds.height > 0,
              videoSize.width > 0, videoSize.height > 0 else {
            return bounds
        }
        let scale = min(bounds.width / videoSize.width, bounds.height / videoSize.height)
        let fittedWidth = videoSize.width * scale
        let fittedHeight = videoSize.height * scale
        return CGRect(
            x: bounds.minX + (bounds.width - fittedWidth) * 0.5,
            y: bounds.minY + (bounds.height - fittedHeight) * 0.5,
            width: fittedWidth,
            height: fittedHeight
        )
    }

    private func normalizedPoint(for event: NSEvent) -> (Double, Double) {
        let loc = convert(event.locationInWindow, from: nil)
        let videoRect = Self.aspectFittedVideoRect(videoSize: remoteVideoSize, in: bounds)
        let w = max(1.0, Double(videoRect.width))
        let h = max(1.0, Double(videoRect.height))
        let xNorm = max(0.0, min(1.0, (Double(loc.x) - Double(videoRect.minX)) / w))
        let yNorm = max(0.0, min(1.0, 1.0 - ((Double(loc.y) - Double(videoRect.minY)) / h)))
        return (xNorm, yNorm)
    }

    private static func modifierMask(for flags: NSEvent.ModifierFlags) -> UInt32 {
        var mask: UInt32 = 0
        if flags.contains(.shift) { mask |= 0x01 }
        if flags.contains(.control) { mask |= 0x02 }
        if flags.contains(.option) { mask |= 0x04 }
        if flags.contains(.command) { mask |= 0x08 }
        return mask
    }

    override func mouseMoved(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onPointerMove?(Float(x), Float(y))
    }

    override func mouseDragged(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onPointerMove?(Float(x), Float(y))
    }

    override func rightMouseDragged(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onPointerMove?(Float(x), Float(y))
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .left, true)
    }

    override func mouseUp(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .left, false)
    }

    override func rightMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .right, true)
    }

    override func rightMouseUp(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .right, false)
    }

    override func otherMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .middle, true)
    }

    override func otherMouseUp(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .middle, false)
    }

    override func scrollWheel(with event: NSEvent) {
        let (x, y) = normalizedPoint(for: event)
        let phaseFlag: UInt8
        if event.momentumPhase != [] {
            phaseFlag = (event.momentumPhase == .ended || event.momentumPhase == .cancelled) ? 2 : 1
        } else if event.phase == .began {
            phaseFlag = 3
        } else if event.phase == .ended || event.phase == .cancelled {
            phaseFlag = 2
        } else {
            phaseFlag = 0
        }
        let wheelScale: CGFloat = event.hasPreciseScrollingDeltas ? 1.0 : 10.0
        onScroll?(Float(x), Float(y), Float(event.scrollingDeltaX * wheelScale), Float(event.scrollingDeltaY * wheelScale), phaseFlag)
    }

    override func keyDown(with event: NSEvent) {
        onKeyEvent?(event.keyCode, Self.modifierMask(for: event.modifierFlags), true)
    }

    override func keyUp(with event: NSEvent) {
        onKeyEvent?(event.keyCode, Self.modifierMask(for: event.modifierFlags), false)
    }

    override func flagsChanged(with event: NSEvent) {
        let mask = Self.modifierMask(for: event.modifierFlags)
        let isDown: Bool
        switch event.keyCode {
        case 56, 60: isDown = event.modifierFlags.contains(.shift)
        case 59, 62: isDown = event.modifierFlags.contains(.control)
        case 58, 61: isDown = event.modifierFlags.contains(.option)
        case 55, 54: isDown = event.modifierFlags.contains(.command)
        default: return
        }
        onKeyEvent?(event.keyCode, mask, isDown)
    }
}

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
    @Published var hostAddress: String = ""
    @Published var pairingToken: String = ""
    @Published var pinnedFingerprint: String = ""
    @Published var p2pEndpointId: String = ""
    @Published var isConnecting: Bool = false
    @Published var isConnected: Bool = false
    @Published var statusText: String = "粘贴配对码 JSON 或输入目标电脑 IP:端口"
    @Published var remoteResolutionText: String = ""

    let canvasView = VelaViewerCanvasNSView(frame: NSRect(x: 0, y: 0, width: 1120, height: 700))
    private let decoder = VelaAnnexBSampleBufferDecoder()
    private var client: VelaClientBridge?

    init() {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Library/Application Support", isDirectory: true)
        let identityDir = appSupport.appendingPathComponent("VelaHost/client-identity", isDirectory: true)
        try? FileManager.default.createDirectory(at: identityDir, withIntermediateDirectories: true)
        _ = VelaClientBridge.setIdentityDirectory(identityDir.path)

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
        canvasView.onKeyEvent = { [weak self] keycode, mods, down in
            guard let data = ProtocolCodec.keyInput(macKeycode: keycode, modifiers: mods, down: down) else { return }
            _ = self?.client?.sendControlJSON(data)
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
        hostAddress = candidates.joined(separator: ",")
        pinnedFingerprint = info.fingerprint
        p2pEndpointId = info.p2pEndpointId ?? ""
        pairingToken = info.pairingToken ?? ""
        statusText = "已导入 \(info.hostName.isEmpty ? "目标电脑" : info.hostName) 配对信息"
        connect()
    }

    func connect() {
        let trimmedAddr = hostAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedP2P = p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedAddr.isEmpty || !trimmedP2P.isEmpty else {
            statusText = "请输入目标电脑 IP:端口 或粘贴配对码"
            return
        }

        // Normalize bare IP into default UDP port 47890 if port omitted.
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

        disconnect()
        isConnecting = true
        statusText = "正在建立 mTLS 1.3 QUIC 连接…"

        let token = pairingToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let fp = pinnedFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        let bridge = VelaClientBridge { [weak self] event in
            Task { @MainActor [weak self] in
                self?.handleClientEvent(event)
            }
        }
        self.client = bridge

        let localHostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        let clientId = "macos-\(localHostName)"
        let scale = UInt8(max(1, min(2, Int((NSScreen.main?.backingScaleFactor ?? 2.0).rounded()))))

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let ok = bridge.connect(
                candidatesCSV: candidatesCSV,
                pinnedFingerprintHex: fp.isEmpty ? nil : fp,
                p2pEndpointId: trimmedP2P.isEmpty ? nil : trimmedP2P
            )
            if ok {
                if let hello = ProtocolCodec.hello(
                    clientName: localHostName,
                    width: 2560,
                    height: 1600,
                    scale: scale,
                    orientation: .landscape,
                    preferCodec: .hevc,
                    pairingToken: token.isEmpty ? nil : token,
                    clientId: clientId
                ) {
                    _ = bridge.sendControlJSON(hello)
                }
                if let caps = ProtocolCodec.clientCapabilities(
                    maxRefreshHz: 120,
                    formFactor: "desktop",
                    displayPlacement: "right",
                    supportsHevc10Bit: true,
                    supportsHevc444: true,
                    supportsClientCursor: false,
                    supportsStylus: false
                ) {
                    _ = bridge.sendControlJSON(caps)
                }
            } else {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.isConnecting = false
                    self.isConnected = false
                    self.statusText = "连接失败：请确认地址、端口与配对码"
                }
            }
        }
    }

    func disconnect() {
        if let bridge = client {
            if let bye = ProtocolCodec.disconnectJSON() {
                _ = bridge.sendControlJSON(bye)
            }
            bridge.disconnect()
        }
        client = nil
        decoder.reset()
        canvasView.remoteVideoSize = .zero
        canvasView.displayLayer.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
        isConnecting = false
        isConnected = false
        remoteResolutionText = ""
    }

    private func handleClientEvent(_ event: VelaClientEvent) {
        switch event {
        case let .connected(remote, _):
            isConnecting = false
            isConnected = true
            statusText = "已连接 · \(remote)"

        case let .disconnected(reason):
            client?.disconnect()
            client = nil
            decoder.reset()
            canvasView.remoteVideoSize = .zero
            canvasView.displayLayer.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
            isConnecting = false
            isConnected = false
            remoteResolutionText = ""
            statusText = reason.isEmpty ? "已断开连接" : "已断开 · \(reason)"

        case let .videoFrame(frame):
            if frame.width > 0 && frame.height > 0 {
                let sz = CGSize(width: Int(frame.width), height: Int(frame.height))
                if canvasView.remoteVideoSize != sz {
                    canvasView.remoteVideoSize = sz
                }
            }
            let resText = "\(frame.width)×\(frame.height) · \(frame.codec.rawValue)"
            if remoteResolutionText != resText {
                remoteResolutionText = resText
            }
            if !decoder.enqueue(frame, into: canvasView.displayLayer), let req = ProtocolCodec.requestKeyframeJSON() {
                _ = client?.sendControlJSON(req)
            }

        case .controlJSON, .stillFrame, .audioFrame, .cursorUpdate, .binaryAsset:
            break
        }
    }
}

// MARK: - SwiftUI Desktop Viewer Root View & Window Controller

struct VelaDesktopViewerView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaDesktopViewerViewModel

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            VelaHairline()
            ZStack {
                Color.black
                VelaViewerCanvasRepresentable(canvasView: model.canvasView)
                if !model.isConnected {
                    VStack(spacing: 12) {
                        VelaEmblemView(size: 44)
                        Text("Vela 跨设备桌面控制")
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(Color.white)
                        Text(model.statusText)
                            .font(.system(size: 12))
                            .foregroundStyle(Color(hex: 0x92929E))
                        Button {
                            model.pastePairingFromClipboard()
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "doc.on.clipboard")
                                Text("从剪贴板粘贴配对码并连接")
                            }
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(24)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .frame(minWidth: 920, minHeight: 600)
        .background(palette.sidebarBg)
    }

    private var toolbar: some View {
        HStack(spacing: 8) {
            VelaEmblemView(size: 20)
            TextField("目标电脑 IP:47890", text: $model.hostAddress)
                .textFieldStyle(.plain)
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .frame(width: 210)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            SecureField("配对码 (首次配对)", text: $model.pairingToken)
                .textFieldStyle(.plain)
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .frame(width: 150)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            if model.isConnected {
                Button {
                    model.disconnect()
                } label: {
                    Text("断开")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(palette.red)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 5.5)
                        .background(palette.redSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.plain)
            } else {
                Button {
                    model.connect()
                } label: {
                    HStack(spacing: 5) {
                        if model.isConnecting {
                            ProgressView().controlSize(.mini)
                        }
                        Text(model.isConnecting ? "连接中…" : "连接")
                            .font(.system(size: 11.5, weight: .semibold))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5.5)
                    .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(model.isConnecting)
            }

            Button {
                model.pastePairingFromClipboard()
            } label: {
                Image(systemName: "doc.on.clipboard")
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.inkSecondary)
                    .frame(width: 26, height: 26)
                    .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
            .buttonStyle(.plain)
            .help("粘贴配对码 JSON")

            Spacer(minLength: 6)

            if !model.remoteResolutionText.isEmpty {
                VelaStatusPill(text: model.remoteResolutionText, tone: .accent)
            }
            VelaStatusPill(
                text: model.isConnected ? "已连接" : "未连接",
                tone: model.isConnected ? .green : .neutral,
                showDot: true
            )
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(palette.sidebarBg)
    }
}

@MainActor
final class VelaDesktopViewerWindowController: NSObject, NSWindowDelegate {
    static let shared = VelaDesktopViewerWindowController()

    private var window: NSWindow?
    private var viewModel: VelaDesktopViewerViewModel?

    private override init() {
        super.init()
    }

    func show() {
        if let window {
            window.makeKeyAndOrderFront(nil)
            NSApplication.shared.activate()
            return
        }

        let vm = VelaDesktopViewerViewModel()
        self.viewModel = vm
        let hosting = NSHostingController(rootView: VelaDesktopViewerView(model: vm))

        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1120, height: 700),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "Vela 桌面控制"
        win.backgroundColor = NSColor.black
        win.contentViewController = hosting
        win.minSize = NSSize(width: 920, height: 600)
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.center()
        win.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate()
        self.window = win
    }

    func windowWillClose(_ notification: Notification) {
        viewModel?.disconnect()
        viewModel = nil
        window = nil
    }
}
