import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import ImageIO
import os
import VelaHostCore

// MARK: - Throttled Video Telemetry Snapshot

struct VelaViewerVideoStats: Sendable, Equatable {
    let width: UInt16
    let height: UInt16
    let codec: VelaVideoCodec
    let fps: Int
    let isTenBit: Bool
    let isChroma444: Bool
}

// MARK: - Thread-Safe Latest-Frame IOSurface Latch

/// Holds the latest decoded zero-copy `CVPixelBuffer` (retained until presented on `MainActor`)
/// so micro-bursts on WAN links always display the freshest decoded frame with zero queue lag.
private final class LatestDecodedFrameSlot: @unchecked Sendable {
    private let lock = NSLock()
    private var pendingBuffer: CVPixelBuffer?
    private var scheduled = false

    func storeAndShouldSchedule(_ buffer: CVPixelBuffer) -> Bool {
        lock.withLock {
            pendingBuffer = buffer
            if scheduled {
                return false
            }
            scheduled = true
            return true
        }
    }

    func take() -> CVPixelBuffer? {
        lock.withLock {
            scheduled = false
            let buf = pendingBuffer
            pendingBuffer = nil
            return buf
        }
    }

    func clear() {
        lock.withLock {
            pendingBuffer = nil
            scheduled = false
        }
    }
}

// MARK: - Strict-FIFO Off-Main-Thread Hardware Video Pipeline

/// Zero-copy, strict-FIFO off-MainActor hardware video pipeline powered directly by
/// `VelaHardwareVideoDecoder` (`VTDecompressionSession`).
///
/// Why this replaces feeding compressed HEVC directly into `AVSampleBufferDisplayLayer`:
/// - `VelaHardwareVideoDecoder` enforces strict `(gopId, frameId)` IPPP continuity and checks
///   synchronous `OSStatus` on every frame (eliminating 150-frame `-12909` silent drop freezes).
/// - 8-bit SDR frames present their decoded `IOSurface` directly via `CALayer.contents`
///   (zero `FigVideoQueue` buffering, zero `IQ-CA` eviction, zero CPU pixel copy).
/// - 10-bit HDR frames wrap the already-decoded `CVPixelBuffer` cleanly into an uncompressed
///   `AVSampleBufferDisplayLayer` without ever exposing compressed bitstreams to `FigVideoQueue`.
final class VelaViewerVideoPipeline: @unchecked Sendable {
    private static let maxInFlightBeforeDisposableDrop: Int = 4
    private static let keyframeRequestCooldownSec: CFAbsoluteTime = 0.28
    private static let statsEmitIntervalSec: CFAbsoluteTime = 0.50

    private let videoQueue = DispatchQueue(label: "app.vela.viewer.video", qos: .userInteractive)
    private let stillQueue = DispatchQueue(label: "app.vela.viewer.still", qos: .utility)

    private let decoder = VelaHardwareVideoDecoder()
    private let hdrRenderer: AVSampleBufferVideoRenderer
    private let latestSdrFrame = LatestDecodedFrameSlot()
    private let inFlightCount = OSAllocatedUnfairLock(initialState: 0)
    private let latestVideoAnchor = OSAllocatedUnfairLock(initialState: (gopId: UInt32(0), frameId: UInt32(0)))

    // Video-queue-owned mutable state (strictly serialized on `videoQueue`).
    private var lastKeyframeRequestTime: CFAbsoluteTime = 0
    private var windowFrameCount: Int = 0
    private var lastStatsTime: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()
    private var lastEmittedWidth: UInt16 = 0
    private var lastEmittedHeight: UInt16 = 0
    private var lastEmittedCodec: VelaVideoCodec?
    private var lastEmittedTenBit: Bool = false

    var onStats: (@Sendable (VelaViewerVideoStats) -> Void)?
    var onRequestKeyframe: (@Sendable () -> Void)?
    var onPresentSdrPixelBuffer: (@MainActor @Sendable (CVPixelBuffer?) -> Void)?
    var onHdrModeChanged: (@Sendable (Bool) -> Void)?
    var onStillImageReady: (@Sendable (CGImage?) -> Void)?

    @MainActor
    init(hdrDisplayLayer: AVSampleBufferDisplayLayer) {
        self.hdrRenderer = hdrDisplayLayer.sampleBufferRenderer
    }

    /// Resets decoder state & clears rendered frame cleanly (called on disconnect / reconnect).
    func reset(removingDisplayedImage: Bool = true) {
        latestVideoAnchor.withLock { $0 = (0, 0) }
        latestSdrFrame.clear()
        if removingDisplayedImage {
            DispatchQueue.main.async { [weak self] in
                self?.onPresentSdrPixelBuffer?(nil)
            }
        }
        onStillImageReady?(nil)
        onHdrModeChanged?(false)
        videoQueue.async { [weak self] in
            guard let self else { return }
            self.decoder.reset()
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
    }

    /// Called synchronously on `VelaClientBridge`'s Rust callback thread — preserves strict FIFO order.
    func enqueueVideoFrame(_ frame: VelaDecodedVideoFrame) {
        let queued = inFlightCount.withLock { count -> Int in
            count += 1
            return count
        }

        // Obey Vela's GOP red line: NEVER silently drop an ordinary reference P-frame.
        if queued > Self.maxInFlightBeforeDisposableDrop && frame.isDisposable && !frame.isKeyframe {
            inFlightCount.withLock { $0 = max(0, $0 - 1) }
            return
        }

        videoQueue.async { [weak self] in
            guard let self else { return }
            defer {
                self.inFlightCount.withLock { $0 = max(0, $0 - 1) }
            }
            self.processVideoFrameLocked(frame)
        }
    }

    /// Decodes a crisp 4:4:4 idle `StillFrame` off-MainActor and delivers it only if no newer
    /// live motion frame has superseded `(gopId, frameId)`.
    func enqueueStillFrame(_ still: VelaDecodedStillFrame) {
        guard !still.payload.isEmpty else { return }
        stillQueue.async { [weak self] in
            guard let self else { return }
            let anchor = self.latestVideoAnchor.withLock { $0 }
            if anchor.gopId > still.gopId || (anchor.gopId == still.gopId && anchor.frameId > still.frameId) {
                return
            }
            guard let source = CGImageSourceCreateWithData(still.payload as CFData, nil),
                  let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
            else { return }
            let postAnchor = self.latestVideoAnchor.withLock { $0 }
            if postAnchor.gopId > still.gopId || (postAnchor.gopId == still.gopId && postAnchor.frameId > still.frameId) {
                return
            }
            self.onStillImageReady?(image)
        }
    }

    // MARK: - Private Serialized Hardware Decode & Zero-Copy Present

    private func processVideoFrameLocked(_ frame: VelaDecodedVideoFrame) {
        let outcome = decoder.decode(frame)
        switch outcome {
        case .ignored:
            return

        case .needsKeyframe, .decodeError:
            requestKeyframeIfAllowedLocked()
            return

        case let .decoded(pixelBuffer, isTenBit):
            if isTenBit {
                presentUncompressedHdrLocked(pixelBuffer)
            } else {
                if lastEmittedTenBit {
                    onHdrModeChanged?(false)
                }
                if latestSdrFrame.storeAndShouldSchedule(pixelBuffer) {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, let latest = self.latestSdrFrame.take() else { return }
                        self.onPresentSdrPixelBuffer?(latest)
                    }
                }
            }

            // Clear any idle lossless still overlay as soon as live motion resumes.
            latestVideoAnchor.withLock { $0 = (frame.gopId, frame.frameId) }
            onStillImageReady?(nil)

            // Publish real decoded FPS + geometry at <= 2 Hz.
            windowFrameCount += 1
            let now = CFAbsoluteTimeGetCurrent()
            let elapsed = now - lastStatsTime
            let w = UInt16(min(Int(UInt16.max), CVPixelBufferGetWidth(pixelBuffer)))
            let h = UInt16(min(Int(UInt16.max), CVPixelBufferGetHeight(pixelBuffer)))
            let effW = w > 0 ? w : frame.width
            let effH = h > 0 ? h : frame.height
            let geometryChanged = (effW != lastEmittedWidth)
                || (effH != lastEmittedHeight)
                || (frame.codec != lastEmittedCodec)
                || (isTenBit != lastEmittedTenBit)

            if geometryChanged || elapsed >= Self.statsEmitIntervalSec {
                let fps = elapsed > 0.05 ? Int((Double(windowFrameCount) / elapsed).rounded()) : 0
                windowFrameCount = 0
                lastStatsTime = now
                lastEmittedWidth = effW
                lastEmittedHeight = effH
                lastEmittedCodec = frame.codec
                lastEmittedTenBit = isTenBit
                onStats?(
                    VelaViewerVideoStats(
                        width: effW,
                        height: effH,
                        codec: frame.codec,
                        fps: fps,
                        isTenBit: isTenBit,
                        isChroma444: frame.isChroma444
                    )
                )
            }
        }
    }

    private func presentUncompressedHdrLocked(_ pixelBuffer: CVPixelBuffer) {
        if !lastEmittedTenBit {
            onHdrModeChanged?(true)
        }
        var formatDesc: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescriptionOut: &formatDesc
        ) == noErr, let formatDesc else {
            return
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
        if hdrRenderer.status == .failed || hdrRenderer.requiresFlushToResumeDecoding {
            hdrRenderer.flush()
        }
        hdrRenderer.enqueue(sampleBuffer)
    }

    private func requestKeyframeIfAllowedLocked() {
        let now = CFAbsoluteTimeGetCurrent()
        guard now - lastKeyframeRequestTime >= Self.keyframeRequestCooldownSec else { return }
        lastKeyframeRequestTime = now
        onRequestKeyframe?()
    }
}

// MARK: - Hardware-Plane Remote NSCursor Cache

@MainActor
final class VelaRemoteCursorCache {
    private static let maxEntries = 64

    private var cache: [UInt64: NSCursor] = [:]
    private var order: [UInt64] = []
    private var currentShapeHash: UInt64 = 0
    private(set) var currentCursor: NSCursor = .arrow
    private(set) var isVisible: Bool = true

    func reset() {
        cache.removeAll()
        order.removeAll()
        currentShapeHash = 0
        currentCursor = .arrow
        isVisible = true
    }

    func apply(_ update: VelaDecodedCursorUpdate, remoteScale: UInt8) -> NSCursor? {
        isVisible = update.visible
        guard update.visible else { return nil }

        if update.hasImage && !update.pngData.isEmpty {
            if let cursor = makeCursor(from: update, remoteScale: remoteScale) {
                store(cursor, for: update.shapeHash)
                currentShapeHash = update.shapeHash
                currentCursor = cursor
                return cursor
            }
        }

        if update.shapeHash != 0, let cached = cache[update.shapeHash] {
            currentShapeHash = update.shapeHash
            currentCursor = cached
            return cached
        }
        return currentCursor
    }

    private func store(_ cursor: NSCursor, for hash: UInt64) {
        guard hash != 0 else { return }
        if cache[hash] == nil {
            order.append(hash)
            if order.count > Self.maxEntries {
                let evicted = order.removeFirst()
                cache.removeValue(forKey: evicted)
            }
        }
        cache[hash] = cursor
    }

    private func makeCursor(from update: VelaDecodedCursorUpdate, remoteScale: UInt8) -> NSCursor? {
        guard let image = NSImage(data: update.pngData) else { return nil }
        let pxW = max(1.0, CGFloat(update.width))
        let pxH = max(1.0, CGFloat(update.height))
        let divisor: CGFloat = (remoteScale >= 2 || pxW >= 48 || pxH >= 48) ? 2.0 : 1.0
        let ptW = max(12.0, pxW / divisor)
        let ptH = max(12.0, pxH / divisor)
        image.size = NSSize(width: ptW, height: ptH)
        let hotX = max(0.0, min(ptW - 1.0, CGFloat(update.hotX) / divisor))
        let hotY = max(0.0, min(ptH - 1.0, CGFloat(update.hotY) / divisor))
        return NSCursor(image: image, hotSpot: NSPoint(x: hotX, y: hotY))
    }
}

// MARK: - Interactive Zero-Copy IOSurface Video Canvas

@MainActor
final class VelaViewerCanvasNSView: NSView {
    /// Zero-copy `IOSurface` presentation layer for 8-bit SDR frames (zero `FigVideoQueue` lag).
    private let sdrVideoLayer = CALayer()
    /// Uncompressed `CVPixelBuffer` display layer activated only for 10-bit HDR PQ streams.
    let hdrDisplayLayer = AVSampleBufferDisplayLayer()
    /// Crisp 4:4:4 idle lossless still overlay layer.
    private let stillOverlayLayer = CALayer()
    private var trackingArea: NSTrackingArea?
    /// Retains the active `CVPixelBuffer` backing `sdrVideoLayer.contents` cleanly until replaced.
    private var activePixelBuffer: CVPixelBuffer?

    var remoteVideoSize: CGSize = .zero {
        didSet {
            if remoteVideoSize != oldValue {
                layoutLayers()
            }
        }
    }
    var isRemoteConnected: Bool = false {
        didSet {
            if !isRemoteConnected {
                clearPendingPointerMove()
                commandHeldKeyCodes.removeAll()
                remoteCursor = nil
                remoteCursorVisible = true
                isPointerInside = false
                restoreSystemCursorVisibility()
                NSCursor.arrow.set()
            } else if let win = window {
                let loc = convert(win.mouseLocationOutsideOfEventStream, from: nil)
                isPointerInside = bounds.contains(loc)
                applyActiveCursorIfInside()
            }
        }
    }
    var isFullScreenMode: Bool = false

    private var remoteCursor: NSCursor?
    private var remoteCursorVisible: Bool = true
    private var isPointerInside: Bool = false
    private var isCursorHiddenByRemote: Bool = false

    // 8ms (~125Hz) pointer move coalescing so high-rate mice/trackpads match ProMotion cleanly
    // without saturating WAN/Tailscale UDP paths; flushed immediately before clicks & scroll.
    private static let pointerCoalesceIntervalSec: TimeInterval = 0.008
    private var lastPointerSendTime: CFAbsoluteTime = 0
    private var pendingPointerNorm: (Float, Float)?
    private var pointerFlushWorkItem: DispatchWorkItem?
    /// Tracks keycodes pressed while `Command` was held (AppKit suppresses `keyUp` for Cmd+Key chords).
    private var commandHeldKeyCodes: Set<UInt16> = []
    /// Tracks modifier keycodes currently pressed remotely so local viewer shortcuts (`⌃⌘F`, `⌘1..4`)
    /// never leave remote modifier keys stuck down when focus/Space changes.
    private var activeRemoteModifierKeyCodes: Set<UInt16> = []

    var onPointerMove: ((Float, Float) -> Void)?
    var onMouseButton: ((Double, Double, VelaMouseButton, Bool) -> Void)?
    var onScroll: ((Float, Float, Float, Float, UInt8) -> Void)?
    var onPinchZoom: ((Double, Double, Double) -> Void)?
    var onKeyEvent: ((UInt16, UInt32, Bool) -> Void)?
    var onTopEdgeHoverChanged: ((Bool) -> Void)?
    var onToggleFullScreenRequested: (() -> Void)?
    var onSwitchHostTabShortcut: ((Int) -> Bool)?
    var onCycleHostTabShortcut: ((Bool) -> Bool)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer = CALayer()
        layer?.backgroundColor = NSColor.black.cgColor

        sdrVideoLayer.contentsGravity = .resize
        sdrVideoLayer.backgroundColor = NSColor.black.cgColor
        sdrVideoLayer.minificationFilter = .trilinear
        sdrVideoLayer.magnificationFilter = .linear
        sdrVideoLayer.isOpaque = true
        layer?.addSublayer(sdrVideoLayer)

        hdrDisplayLayer.videoGravity = .resizeAspect
        hdrDisplayLayer.backgroundColor = NSColor.black.cgColor
        hdrDisplayLayer.isHidden = true
        layer?.addSublayer(hdrDisplayLayer)

        stillOverlayLayer.contentsGravity = .resize
        stillOverlayLayer.minificationFilter = .trilinear
        stillOverlayLayer.magnificationFilter = .linear
        stillOverlayLayer.backgroundColor = NSColor.clear.cgColor
        stillOverlayLayer.isOpaque = false
        layer?.addSublayer(stillOverlayLayer)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var acceptsFirstResponder: Bool { true }

    override func layout() {
        super.layout()
        layoutLayers()
    }

    private func layoutLayers() {
        let fitted = Self.aspectFittedVideoRect(videoSize: remoteVideoSize, in: bounds)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        sdrVideoLayer.frame = fitted
        hdrDisplayLayer.frame = bounds
        stillOverlayLayer.frame = fitted
        CATransaction.commit()
    }

    /// Presents a hardware-decoded `IOSurface`-backed `CVPixelBuffer` directly onto WindowServer.
    func presentSdrPixelBuffer(_ pixelBuffer: CVPixelBuffer?) {
        activePixelBuffer = pixelBuffer
        let fitted = Self.aspectFittedVideoRect(videoSize: remoteVideoSize, in: bounds)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        sdrVideoLayer.frame = fitted
        if let pixelBuffer, let ioSurface = CVPixelBufferGetIOSurface(pixelBuffer)?.takeUnretainedValue() {
            sdrVideoLayer.contents = ioSurface
        } else {
            sdrVideoLayer.contents = nil
        }
        CATransaction.commit()
    }

    func setHdrMode(_ enabled: Bool) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        hdrDisplayLayer.isHidden = !enabled
        sdrVideoLayer.isHidden = enabled
        CATransaction.commit()
    }

    func setStillOverlayImage(_ image: CGImage?) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        stillOverlayLayer.frame = Self.aspectFittedVideoRect(videoSize: remoteVideoSize, in: bounds)
        stillOverlayLayer.contents = image
        CATransaction.commit()
    }

    func setRemoteCursor(_ cursor: NSCursor?, visible: Bool) {
        remoteCursor = cursor
        remoteCursorVisible = visible
        applyActiveCursorIfInside()
    }

    private func applyActiveCursorIfInside() {
        guard isRemoteConnected && isPointerInside else {
            restoreSystemCursorVisibility()
            return
        }
        if !remoteCursorVisible {
            if !isCursorHiddenByRemote {
                NSCursor.hide()
                isCursorHiddenByRemote = true
            }
            return
        }
        restoreSystemCursorVisibility()
        (remoteCursor ?? .arrow).set()
    }

    private func restoreSystemCursorVisibility() {
        if isCursorHiddenByRemote {
            NSCursor.unhide()
            isCursorHiddenByRemote = false
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingArea {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.activeInKeyWindow, .mouseMoved, .mouseEnteredAndExited, .cursorUpdate, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingArea = area
    }

    override func mouseEntered(with event: NSEvent) {
        isPointerInside = true
        applyActiveCursorIfInside()
    }

    override func mouseExited(with event: NSEvent) {
        isPointerInside = false
        restoreSystemCursorVisibility()
        NSCursor.arrow.set()
        if isFullScreenMode {
            onTopEdgeHoverChanged?(false)
        }
    }

    override func cursorUpdate(with event: NSEvent) {
        if isRemoteConnected && isPointerInside {
            applyActiveCursorIfInside()
        } else {
            NSCursor.arrow.set()
        }
    }

    static func aspectFittedVideoRect(videoSize: CGSize, in bounds: CGRect) -> CGRect {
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

    private func enqueueCoalescedPointerMove(x: Float, y: Float) {
        let now = CFAbsoluteTimeGetCurrent()
        if now - lastPointerSendTime >= Self.pointerCoalesceIntervalSec {
            pointerFlushWorkItem?.cancel()
            pointerFlushWorkItem = nil
            pendingPointerNorm = nil
            lastPointerSendTime = now
            onPointerMove?(x, y)
            return
        }
        pendingPointerNorm = (x, y)
        if pointerFlushWorkItem == nil {
            let remaining = max(0.001, Self.pointerCoalesceIntervalSec - (now - lastPointerSendTime))
            let item = DispatchWorkItem { [weak self] in
                guard let self else { return }
                self.pointerFlushWorkItem = nil
                if let pt = self.pendingPointerNorm {
                    self.pendingPointerNorm = nil
                    self.lastPointerSendTime = CFAbsoluteTimeGetCurrent()
                    self.onPointerMove?(pt.0, pt.1)
                }
            }
            pointerFlushWorkItem = item
            DispatchQueue.main.asyncAfter(deadline: .now() + remaining, execute: item)
        }
    }

    private func flushPendingPointerMove() {
        pointerFlushWorkItem?.cancel()
        pointerFlushWorkItem = nil
        if let pt = pendingPointerNorm {
            pendingPointerNorm = nil
            lastPointerSendTime = CFAbsoluteTimeGetCurrent()
            onPointerMove?(pt.0, pt.1)
        }
    }

    private func clearPendingPointerMove() {
        pointerFlushWorkItem?.cancel()
        pointerFlushWorkItem = nil
        pendingPointerNorm = nil
    }

    private func updateFullScreenTopEdgeHover(for event: NSEvent) {
        guard isFullScreenMode else { return }
        let loc = convert(event.locationInWindow, from: nil)
        let distFromTop = bounds.maxY - loc.y
        if distFromTop <= 8 {
            onTopEdgeHoverChanged?(true)
        } else if distFromTop > 64 {
            onTopEdgeHoverChanged?(false)
        }
    }

    override func mouseMoved(with event: NSEvent) {
        updateFullScreenTopEdgeHover(for: event)
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func mouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func rightMouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func otherMouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .left, true)
    }

    override func mouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .left, false)
    }

    override func rightMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .right, true)
    }

    override func rightMouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .right, false)
    }

    override func otherMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .middle, true)
    }

    override func otherMouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        onMouseButton?(x, y, .middle, false)
    }

    override func scrollWheel(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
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
        onScroll?(
            Float(x),
            Float(y),
            Float(event.scrollingDeltaX * wheelScale),
            Float(event.scrollingDeltaY * wheelScale),
            phaseFlag
        )
    }

    override func magnify(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        onPinchZoom?(Double(event.magnification), x, y)
    }

    /// Releases any remote modifier / Cmd-held keys before executing a local viewer shortcut
    /// (such as toggling native fullscreen or switching host tabs).
    func releaseHeldRemoteModifiers() {
        guard isRemoteConnected else {
            commandHeldKeyCodes.removeAll()
            activeRemoteModifierKeyCodes.removeAll()
            return
        }
        if !commandHeldKeyCodes.isEmpty {
            let held = commandHeldKeyCodes
            commandHeldKeyCodes.removeAll()
            for code in held {
                onKeyEvent?(code, 0, false)
            }
        }
        if !activeRemoteModifierKeyCodes.isEmpty {
            let mods = activeRemoteModifierKeyCodes
            activeRemoteModifierKeyCodes.removeAll()
            for code in mods {
                onKeyEvent?(code, 0, false)
            }
        }
    }

    private static func classifyShortcut(for event: NSEvent) -> VelaViewerKeyboardShortcut {
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        return VelaViewerKeyboardShortcut.classify(
            keyCode: event.keyCode,
            charactersIgnoringModifiers: event.charactersIgnoringModifiers,
            hasControl: mods.contains(.control),
            hasCommand: mods.contains(.command),
            hasOption: mods.contains(.option),
            hasShift: mods.contains(.shift)
        )
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard event.type == .keyDown else {
            return super.performKeyEquivalent(with: event)
        }
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        switch Self.classifyShortcut(for: event) {
        case .toggleFullScreen:
            releaseHeldRemoteModifiers()
            onToggleFullScreenRequested?()
            return true
        case let .switchHostTab(tabNumber):
            // `switchToShortcutTab` releases held remote modifiers on the outgoing host BEFORE switching `activeHostId`.
            if onSwitchHostTabShortcut?(tabNumber) == true {
                return true
            }
        case let .cycleHostTab(forward):
            // `cycleSlot` releases held remote modifiers on the outgoing host BEFORE switching `activeHostId`.
            if onCycleHostTabShortcut?(forward) == true {
                return true
            }
        case .forwardToRemote:
            break
        }
        guard isRemoteConnected, window?.firstResponder === self else {
            return super.performKeyEquivalent(with: event)
        }
        if mods == .command && event.keyCode == 12 {
            return super.performKeyEquivalent(with: event)
        }
        let mask = Self.modifierMask(for: event.modifierFlags)
        onKeyEvent?(event.keyCode, mask, true)
        if mods.contains(.command) {
            commandHeldKeyCodes.insert(event.keyCode)
        }
        return true
    }

    override func keyDown(with event: NSEvent) {
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if Self.classifyShortcut(for: event) == .toggleFullScreen {
            releaseHeldRemoteModifiers()
            onToggleFullScreenRequested?()
            return
        }
        guard isRemoteConnected else {
            super.keyDown(with: event)
            return
        }
        let mask = Self.modifierMask(for: event.modifierFlags)
        onKeyEvent?(event.keyCode, mask, true)
        if mods.contains(.command) {
            commandHeldKeyCodes.insert(event.keyCode)
        }
    }

    override func keyUp(with event: NSEvent) {
        if Self.classifyShortcut(for: event) == .toggleFullScreen {
            return
        }
        guard isRemoteConnected else {
            super.keyUp(with: event)
            return
        }
        commandHeldKeyCodes.remove(event.keyCode)
        onKeyEvent?(event.keyCode, Self.modifierMask(for: event.modifierFlags), false)
    }

    override func flagsChanged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let mask = Self.modifierMask(for: event.modifierFlags)
        let isDown: Bool
        switch event.keyCode {
        case 56, 60: isDown = event.modifierFlags.contains(.shift)
        case 59, 62: isDown = event.modifierFlags.contains(.control)
        case 58, 61: isDown = event.modifierFlags.contains(.option)
        case 55, 54: isDown = event.modifierFlags.contains(.command)
        default: return
        }
        if isDown {
            activeRemoteModifierKeyCodes.insert(event.keyCode)
        } else {
            activeRemoteModifierKeyCodes.remove(event.keyCode)
        }
        if (event.keyCode == 55 || event.keyCode == 54) && !isDown && !commandHeldKeyCodes.isEmpty {
            let held = commandHeldKeyCodes
            commandHeldKeyCodes.removeAll()
            for code in held {
                onKeyEvent?(code, mask, false)
            }
        }
        onKeyEvent?(event.keyCode, mask, isDown)
    }
}
