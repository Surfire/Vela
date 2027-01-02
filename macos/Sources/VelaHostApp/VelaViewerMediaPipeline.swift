import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import VelaHostCore

// Note: `VelaViewerVideoStats` and `VelaViewerVideoPipeline` (with monotonic `pipelineGeneration`
// fencing across `videoQueue`, `stillQueue`, and MainActor presentation/stats callbacks) are
// defined publicly in `VelaHostCore/VelaViewerSessionPool.swift` so both `VelaHostApp` and
// `VelaHostCoreTests` exercise the exact same production pipeline implementation.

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
            rawMouseController.setConnected(isRemoteConnected)
            if !isRemoteConnected {
                clearPendingPointerMove()
                cancelSyntheticScrollIdleEnd(resetNormalizer: true)
                heldInputs.clearWithoutEmitting()
                remoteCursor = nil
                remoteCursorVisible = true
                isPointerInside = false
                restoreSystemCursorVisibility()
                NSCursor.arrow.set()
                onDragHoverChanged?(false)
            } else if let win = window {
                let loc = convert(win.mouseLocationOutsideOfEventStream, from: nil)
                isPointerInside = bounds.contains(loc)
                applyActiveCursorIfInside()
            }
        }
    }
    var isFullScreenMode: Bool = false {
        didSet {
            if !isFullScreenMode {
                lastTopEdgeHovered = false
            }
            rawMouseController.setFullScreen(isFullScreenMode)
        }
    }

    var isRawMouseCaptured: Bool {
        rawMouseController.isCaptured
    }

    /// Opt-in Raw FPS mouse mode (`CGAssociateMouseAndMouseCursorPosition(false)`).
    /// Strictly releases automatically on `resignFirstResponder`, window resign key, fullscreen exit,
    /// disconnect, or `deinit`.
    var isRawMouseModeEnabled: Bool {
        get { rawMouseController.isOptInEnabled }
        set {
            rawMouseController.setOptInEnabled(newValue)
            onRawMouseStateChanged?(rawMouseController.isOptInEnabled)
        }
    }

    private lazy var rawMouseController = VelaRawMouseCaptureController(
        setMouseAssociated: { associated in
            CGAssociateMouseAndMouseCursorPosition(boolean_t(associated ? 1 : 0))
        },
        setCursorHidden: { [weak self] hidden in
            guard let self else { return }
            if hidden {
                if !self.isCursorHiddenByRawMouse {
                    NSCursor.hide()
                    self.isCursorHiddenByRawMouse = true
                }
            } else if self.isCursorHiddenByRawMouse {
                NSCursor.unhide()
                self.isCursorHiddenByRawMouse = false
            }
        }
    )

    private var remoteCursor: NSCursor?
    private var remoteCursorVisible: Bool = true
    private var isPointerInside: Bool = false
    private var lastTopEdgeHovered: Bool = false
    private var isCursorHiddenByRemote: Bool = false
    private var isCursorHiddenByRawMouse: Bool = false
    private var pointerInputSeq: UInt16 = 0

    // 0ms leading-edge pointer flush + 8ms (~125Hz) trailing coalescing with monotonic `inputSeq` in `aux`
    // so the very first motion event has 0ms latency while sustained high-rate mice match ProMotion cleanly.
    private static let pointerCoalesceIntervalSec: TimeInterval = 0.008
    private var lastPointerSendTime: CFAbsoluteTime = 0
    private var pendingPointerNorm: (Float, Float)?
    private var pointerFlushWorkItem: DispatchWorkItem?
    /// Normalizes phased trackpad, phaseless smooth-scroll, and discrete physical mouse wheels.
    private let scrollNormalizer = VelaViewerScrollNormalizer()
    private var syntheticScrollIdleWorkItem: DispatchWorkItem?
    /// Tracks held regular keys, modifier keys, Command-chord keys, and mouse buttons for the active slot.
    let heldInputs = VelaViewerHeldInputTracker()

    var onPointerMove: ((Float, Float, UInt16) -> Void)?
    var onPointerDelta: ((Float, Float, UInt16) -> Void)?
    var onRawMouseStateChanged: ((Bool) -> Void)?
    var onMouseButton: ((Double, Double, VelaMouseButton, Bool) -> Void)?
    var onScroll: ((Float, Float, Float, Float, UInt8) -> Void)?
    var onPinchZoom: ((Double, Double, Double) -> Void)?
    var onKeyEvent: ((UInt16, UInt32, Bool) -> Void)?
    var onResignFirstResponderFlush: (() -> Void)?
    var onTopEdgeHoverChanged: ((Bool) -> Void)?
    var onToggleFullScreenRequested: (() -> Void)?
    var onSwitchHostTabShortcut: ((Int) -> Bool)?
    var onCycleHostTabShortcut: ((Bool) -> Bool)?
    var onFileUrlsDropped: (([URL]) -> Void)?
    var onDragHoverChanged: ((Bool) -> Void)?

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
        hdrDisplayLayer.wantsExtendedDynamicRangeContent = true
        hdrDisplayLayer.isHidden = true
        layer?.addSublayer(hdrDisplayLayer)

        stillOverlayLayer.contentsGravity = .resize
        stillOverlayLayer.minificationFilter = .trilinear
        stillOverlayLayer.magnificationFilter = .linear
        stillOverlayLayer.backgroundColor = NSColor.clear.cgColor
        stillOverlayLayer.isOpaque = false
        layer?.addSublayer(stillOverlayLayer)

        registerForDraggedTypes([.fileURL])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var acceptsFirstResponder: Bool { true }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted {
            rawMouseController.setFirstResponder(true)
            rawMouseController.setWindowKey(window?.isKeyWindow ?? false)
        }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        rawMouseController.setFirstResponder(false)
        flushSyntheticScrollGestureIfActive()
        if let onResignFirstResponderFlush {
            onResignFirstResponderFlush()
        } else {
            flushHeldInputsToActiveCallbacks()
        }
        return super.resignFirstResponder()
    }

    func setWindowKeyState(_ isKey: Bool) {
        rawMouseController.setWindowKey(isKey)
    }

    func releaseRawMouseModeIfActive() {
        let wasEnabled = rawMouseController.isOptInEnabled
        rawMouseController.forceRelease()
        if wasEnabled {
            onRawMouseStateChanged?(false)
        }
    }

    private func nextPointerInputSeq() -> UInt16 {
        pointerInputSeq &+= 1
        if pointerInputSeq == 0 {
            pointerInputSeq = 1
        }
        return pointerInputSeq
    }

    func flushSyntheticScrollGestureIfActive() {
        cancelSyntheticScrollIdleEnd(resetNormalizer: false)
        guard isRemoteConnected else {
            scrollNormalizer.resetWithoutEmitting()
            return
        }
        if let closing = scrollNormalizer.finishSyntheticGestureIfActive() {
            onScroll?(closing.xNorm, closing.yNorm, closing.dx, closing.dy, closing.phaseFlag)
        }
    }

    private func cancelSyntheticScrollIdleEnd(resetNormalizer: Bool) {
        syntheticScrollIdleWorkItem?.cancel()
        syntheticScrollIdleWorkItem = nil
        if resetNormalizer {
            scrollNormalizer.resetWithoutEmitting()
        }
    }

    private func scheduleSyntheticScrollIdleEnd() {
        syntheticScrollIdleWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.syntheticScrollIdleWorkItem = nil
            guard self.isRemoteConnected else {
                self.scrollNormalizer.resetWithoutEmitting()
                return
            }
            if let closing = self.scrollNormalizer.finishSyntheticGestureIfActive() {
                self.onScroll?(closing.xNorm, closing.yNorm, closing.dx, closing.dy, closing.phaseFlag)
            }
        }
        syntheticScrollIdleWorkItem = item
        DispatchQueue.main.asyncAfter(
            deadline: .now() + VelaViewerScrollNormalizer.syntheticIdleEndDelaySec,
            execute: item
        )
    }

    func flushHeldInputsToActiveCallbacks() {
        flushSyntheticScrollGestureIfActive()
        guard isRemoteConnected else {
            heldInputs.clearWithoutEmitting()
            return
        }
        for release in heldInputs.releaseAll() {
            switch release.kind {
            case let .mouseUp(xNorm, yNorm, button):
                onMouseButton?(xNorm, yNorm, button, false)
            case let .keyUp(keycode, modifiers):
                onKeyEvent?(keycode, modifiers, false)
            }
        }
    }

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
        presentSdrPixelBuffer(pixelBuffer, clearingStillOverlay: false)
    }

    /// Atomically presents a hardware-decoded `IOSurface`-backed `CVPixelBuffer` and optionally
    /// clears the idle still overlay inside ONE `CATransaction` (zero 1-frame stale flash).
    func presentSdrPixelBuffer(_ pixelBuffer: CVPixelBuffer?, clearingStillOverlay: Bool) {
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
        if clearingStillOverlay && stillOverlayLayer.contents != nil {
            stillOverlayLayer.contents = nil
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

    func setExtendedDynamicRangeEnabled(_ enabled: Bool) {
        guard hdrDisplayLayer.wantsExtendedDynamicRangeContent != enabled else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        hdrDisplayLayer.wantsExtendedDynamicRangeContent = enabled
        CATransaction.commit()
    }

    func setStillOverlayImage(_ image: CGImage?) {
        if image == nil && stillOverlayLayer.contents == nil {
            return
        }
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
            setTopEdgeHovered(false)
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
        // 0ms leading-edge flush whenever idle >= pointerCoalesceIntervalSec (or first move).
        if lastPointerSendTime == 0 || (now - lastPointerSendTime) >= Self.pointerCoalesceIntervalSec {
            pointerFlushWorkItem?.cancel()
            pointerFlushWorkItem = nil
            pendingPointerNorm = nil
            lastPointerSendTime = now
            onPointerMove?(x, y, nextPointerInputSeq())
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
                    self.onPointerMove?(pt.0, pt.1, self.nextPointerInputSeq())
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
            onPointerMove?(pt.0, pt.1, nextPointerInputSeq())
        }
    }

    private func clearPendingPointerMove() {
        pointerFlushWorkItem?.cancel()
        pointerFlushWorkItem = nil
        pendingPointerNorm = nil
        lastPointerSendTime = 0
    }

    private func setTopEdgeHovered(_ hovered: Bool) {
        guard hovered != lastTopEdgeHovered else { return }
        lastTopEdgeHovered = hovered
        onTopEdgeHoverChanged?(hovered)
    }

    private func updateFullScreenTopEdgeHover(for event: NSEvent) {
        guard isFullScreenMode else {
            lastTopEdgeHovered = false
            return
        }
        let loc = convert(event.locationInWindow, from: nil)
        let distFromTop = bounds.maxY - loc.y
        let next = VelaFullScreenHudStateMachine.evaluateTopEdgeHover(
            distanceFromTopPt: distFromTop,
            currentlyHovered: lastTopEdgeHovered,
            pointerCaptured: rawMouseController.isCaptured
        )
        setTopEdgeHovered(next)
    }

    private func emitRawDeltaIfCaptured(for event: NSEvent) -> Bool {
        guard rawMouseController.isCaptured else { return false }
        let dx = Float(event.deltaX)
        let dy = Float(event.deltaY)
        if dx != 0 || dy != 0 {
            onPointerDelta?(dx, dy, nextPointerInputSeq())
        }
        return true
    }

    override func mouseMoved(with event: NSEvent) {
        updateFullScreenTopEdgeHover(for: event)
        guard isRemoteConnected else { return }
        if emitRawDeltaIfCaptured(for: event) { return }
        let (x, y) = normalizedPoint(for: event)
        heldInputs.updatePointerNorm(x: x, y: y)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func mouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        if emitRawDeltaIfCaptured(for: event) { return }
        let (x, y) = normalizedPoint(for: event)
        heldInputs.updatePointerNorm(x: x, y: y)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func rightMouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        if emitRawDeltaIfCaptured(for: event) { return }
        let (x, y) = normalizedPoint(for: event)
        heldInputs.updatePointerNorm(x: x, y: y)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func otherMouseDragged(with event: NSEvent) {
        guard isRemoteConnected else { return }
        if emitRawDeltaIfCaptured(for: event) { return }
        let (x, y) = normalizedPoint(for: event)
        heldInputs.updatePointerNorm(x: x, y: y)
        enqueueCoalescedPointerMove(x: Float(x), y: Float(y))
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        heldInputs.recordMouseDown(button: .left, xNorm: x, yNorm: y)
        onMouseButton?(x, y, .left, true)
    }

    override func mouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        guard heldInputs.recordMouseUp(button: .left, xNorm: x, yNorm: y) else { return }
        onMouseButton?(x, y, .left, false)
    }

    override func rightMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        heldInputs.recordMouseDown(button: .right, xNorm: x, yNorm: y)
        onMouseButton?(x, y, .right, true)
    }

    override func rightMouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        guard heldInputs.recordMouseUp(button: .right, xNorm: x, yNorm: y) else { return }
        onMouseButton?(x, y, .right, false)
    }

    override func otherMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        heldInputs.recordMouseDown(button: .middle, xNorm: x, yNorm: y)
        onMouseButton?(x, y, .middle, true)
    }

    override func otherMouseUp(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        guard heldInputs.recordMouseUp(button: .middle, xNorm: x, yNorm: y) else { return }
        onMouseButton?(x, y, .middle, false)
    }

    private static func scrollPhaseKind(for phase: NSEvent.Phase) -> VelaViewerScrollNormalizer.PhaseKind {
        if phase == [] { return .none }
        if phase == .began { return .began }
        if phase == .ended || phase == .cancelled { return .ended }
        return .changed
    }

    override func scrollWheel(with event: NSEvent) {
        guard isRemoteConnected else { return }
        flushPendingPointerMove()
        let (x, y) = normalizedPoint(for: event)
        let result = scrollNormalizer.normalize(
            xNorm: Float(x),
            yNorm: Float(y),
            scrollingDeltaX: Double(event.scrollingDeltaX),
            scrollingDeltaY: Double(event.scrollingDeltaY),
            hasPreciseScrollingDeltas: event.hasPreciseScrollingDeltas,
            phase: Self.scrollPhaseKind(for: event.phase),
            momentumPhase: Self.scrollPhaseKind(for: event.momentumPhase)
        )
        if result.shouldCancelSyntheticEndTimer {
            cancelSyntheticScrollIdleEnd(resetNormalizer: false)
        }
        for pkt in result.packets {
            onScroll?(pkt.xNorm, pkt.yNorm, pkt.dx, pkt.dy, pkt.phaseFlag)
        }
        if result.shouldScheduleSyntheticEndTimer {
            scheduleSyntheticScrollIdleEnd()
        }
    }

    override func magnify(with event: NSEvent) {
        guard isRemoteConnected else { return }
        let (x, y) = normalizedPoint(for: event)
        onPinchZoom?(Double(event.magnification), x, y)
    }

    /// Releases any held remote keys, modifiers, and mouse buttons before executing a local viewer
    /// shortcut (such as toggling native fullscreen or switching host tabs).
    func releaseHeldRemoteModifiers() {
        if let onResignFirstResponderFlush {
            onResignFirstResponderFlush()
        } else {
            flushHeldInputsToActiveCallbacks()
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

    private static func isOptionEscapeReleaseChord(_ event: NSEvent, mods: NSEvent.ModifierFlags) -> Bool {
        mods.contains(.option) && !mods.contains(.control) && !mods.contains(.command) && event.keyCode == 53
    }

    private static func isRawMouseToggleChord(_ event: NSEvent, mods: NSEvent.ModifierFlags) -> Bool {
        mods.contains(.control) && mods.contains(.option) && !mods.contains(.command) && !mods.contains(.shift) && event.keyCode == 5
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard event.type == .keyDown else {
            return super.performKeyEquivalent(with: event)
        }
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        // Safety escape & toggle chords for Raw FPS mouse capture:
        // - Option+Escape always releases active Raw FPS mouse capture (bare Esc still passes straight to remote).
        // - Control+Option+G toggles Raw FPS mouse capture when connected (or releases immediately when captured).
        if rawMouseController.isCaptured &&
            (Self.isOptionEscapeReleaseChord(event, mods: mods) || Self.isRawMouseToggleChord(event, mods: mods)) {
            releaseRawMouseModeIfActive()
            return true
        }
        if isRemoteConnected && window?.firstResponder === self && Self.isRawMouseToggleChord(event, mods: mods) {
            isRawMouseModeEnabled = !isRawMouseModeEnabled
            return true
        }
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
        heldInputs.recordKeyDown(keycode: event.keyCode, commandHeld: mods.contains(.command))
        onKeyEvent?(event.keyCode, mask, true)
        return true
    }

    override func keyDown(with event: NSEvent) {
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        // Safety escape / toggle chords: Option+Escape or Control+Option+G always releases Raw FPS mouse capture immediately;
        // bare Esc (keyCode 53 without Option) is NEVER swallowed and forwards directly to the remote host.
        if rawMouseController.isCaptured &&
            (Self.isOptionEscapeReleaseChord(event, mods: mods) || Self.isRawMouseToggleChord(event, mods: mods)) {
            releaseRawMouseModeIfActive()
            return
        }
        if isRemoteConnected && Self.isRawMouseToggleChord(event, mods: mods) {
            isRawMouseModeEnabled = !isRawMouseModeEnabled
            return
        }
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
        heldInputs.recordKeyDown(keycode: event.keyCode, commandHeld: mods.contains(.command))
        onKeyEvent?(event.keyCode, mask, true)
    }

    override func keyUp(with event: NSEvent) {
        if Self.classifyShortcut(for: event) == .toggleFullScreen {
            return
        }
        guard isRemoteConnected else {
            super.keyUp(with: event)
            return
        }
        guard heldInputs.recordKeyUp(keycode: event.keyCode) else { return }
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
        let decision = heldInputs.recordModifierChanged(keycode: event.keyCode, isDown: isDown)
        for code in decision.flushedCommandKeys {
            onKeyEvent?(code, mask, false)
        }
        if decision.shouldEmitModifier {
            onKeyEvent?(event.keyCode, mask, isDown)
        }
    }

    // MARK: - NSDraggingDestination (Drag-and-Drop File Transfer)

    private func extractDroppedFileURLs(from sender: NSDraggingInfo) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        guard let objects = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: options) else {
            return []
        }
        return objects.compactMap { $0 as? URL }.filter(\.isFileURL)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard isRemoteConnected, !extractDroppedFileURLs(from: sender).isEmpty else {
            return []
        }
        onDragHoverChanged?(true)
        return .copy
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard isRemoteConnected, !extractDroppedFileURLs(from: sender).isEmpty else {
            onDragHoverChanged?(false)
            return []
        }
        return .copy
    }

    override func draggingExited(_ sender: NSDraggingInfo?) {
        onDragHoverChanged?(false)
    }

    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool {
        isRemoteConnected && !extractDroppedFileURLs(from: sender).isEmpty
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        onDragHoverChanged?(false)
        guard isRemoteConnected else { return false }
        let urls = extractDroppedFileURLs(from: sender)
        guard !urls.isEmpty else { return false }
        onFileUrlsDropped?(urls)
        return true
    }

    override func concludeDragOperation(_ sender: NSDraggingInfo?) {
        onDragHoverChanged?(false)
    }
}
