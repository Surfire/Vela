import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

@_silgen_name("CGCursorIsVisible")
private func _velaCGCursorIsVisible() -> Int32

@_silgen_name("CGSCurrentCursorSeed")
private func _velaCGSCurrentCursorSeed() -> Int32

/// Snapshot of the macOS system cursor ready for binary `CursorUpdate` emission.
public struct VelaCursorUpdate: Sendable, Equatable {
    public static let metaFlagHasInputEcho: UInt8 = 0x01
    public static let metaFlagInBounds: UInt8 = 0x02
    public static let metaFlagSettle: UInt8 = 0x04

    public let visible: Bool
    public let inBounds: Bool
    public let hotX: UInt16
    public let hotY: UInt16
    public let width: UInt16
    public let height: UInt16
    public let xNorm: Float
    public let yNorm: Float
    public let shapeHash: UInt64
    public let inputEchoSeq: UInt16
    /// True when this update is a post-motion reliable `0x06` settle anchor (`META_FLAG_SETTLE`).
    public let isSettle: Bool
    /// Populated ONLY when `shapeHash` changed since the last emission; empty otherwise (30-byte update).
    public let pngBytes: Data

    public init(
        visible: Bool,
        hotX: UInt16,
        hotY: UInt16,
        width: UInt16,
        height: UInt16,
        xNorm: Float,
        yNorm: Float,
        shapeHash: UInt64,
        pngBytes: Data,
        inBounds: Bool? = nil,
        inputEchoSeq: UInt16 = 0,
        isSettle: Bool = false
    ) {
        self.visible = visible
        self.inBounds = inBounds ?? visible
        self.hotX = hotX
        self.hotY = hotY
        self.width = width
        self.height = height
        self.xNorm = xNorm
        self.yNorm = yNorm
        self.shapeHash = shapeHash
        self.inputEchoSeq = inputEchoSeq
        self.isSettle = isSettle
        self.pngBytes = pngBytes
    }

    /// Computes the `CursorUpdateHeader` metadata flags byte (`[0xAC, flags, echo]` when `pngBytes.isEmpty`),
    /// setting `META_FLAG_SETTLE` (`0x04`) on post-motion reliable `0x06` settle anchors.
    public func wireMetaFlags() -> UInt8 {
        guard pngBytes.isEmpty else { return 0 }
        var flags: UInt8 = 0
        if inputEchoSeq != 0 {
            flags |= Self.metaFlagHasInputEcho
        }
        if inBounds || visible {
            flags |= Self.metaFlagInBounds
        }
        if isSettle {
            flags |= Self.metaFlagSettle
        }
        return flags
    }
}

/// Pixel-content memoization key for cursor sprites (never uses transient `ObjectIdentifier`
/// pointers because `NSCursor.currentSystem` returns a fresh autoreleased wrapper on every call).
public struct CursorContentMemoKey: Hashable, Sendable {
    public let pixelHash: UInt64
    public let hotXBits: UInt64
    public let hotYBits: UInt64
    public let widthBits: UInt64
    public let heightBits: UInt64

    public init(pixelHash: UInt64, hotSpot: NSPoint, imageSize: NSSize) {
        self.pixelHash = pixelHash
        self.hotXBits = Double(hotSpot.x).bitPattern
        self.hotYBits = Double(hotSpot.y).bitPattern
        self.widthBits = Double(imageSize.width).bitPattern
        self.heightBits = Double(imageSize.height).bitPattern
    }
}

/// Cached rasterized cursor shape snapshot.
public struct CachedCursorShape: Sendable, Equatable {
    public let shapeHash: UInt64
    public let width: UInt16
    public let height: UInt16
    public let hotX: UInt16
    public let hotY: UInt16
    public let pngBytes: Data

    public init(
        shapeHash: UInt64,
        width: UInt16,
        height: UInt16,
        hotX: UInt16,
        hotY: UInt16,
        pngBytes: Data
    ) {
        self.shapeHash = shapeHash
        self.width = width
        self.height = height
        self.hotX = hotX
        self.hotY = hotY
        self.pngBytes = pngBytes
    }
}

/// MainActor-isolated cursor shape memoizer gated by `CGSCurrentCursorSeed()` and deduplicated
/// by raw bitmap content hash (`CursorContentMemoKey`).
/// - When `seed` is unchanged: 0 `NSCursor.currentSystem` lookups and 0 PNG encodes.
/// - When `seed` changes back to a previously seen sprite (e.g. Arrow -> I-Beam -> Arrow):
///   matches by bitmap content hash with 0 PNG re-encodes and 0 stale-pointer collision risk.
@MainActor
public final class CursorShapeMemoizer {
    private var lastSeed: Int32?
    private var lastShape: CachedCursorShape?
    private var contentCache: [CursorContentMemoKey: CachedCursorShape] = [:]
    private let maxEntries: Int
    public private(set) var cursorFetchCount: Int = 0
    public private(set) var rasterizeCount: Int = 0

    public init(maxEntries: Int = 32) {
        self.maxEntries = max(1, maxEntries)
    }

    public func shape(forSeed seed: Int32, cursorProvider: () -> NSCursor?) -> CachedCursorShape? {
        if let lastSeed, lastSeed == seed, let lastShape {
            return lastShape
        }
        cursorFetchCount += 1
        guard let cursor = cursorProvider() else {
            return lastShape
        }
        let image = cursor.image
        let hotSpot = cursor.hotSpot

        if let pixelHash = Self.pixelContentHash(for: image) {
            let contentKey = CursorContentMemoKey(pixelHash: pixelHash, hotSpot: hotSpot, imageSize: image.size)
            if let hit = contentCache[contentKey] {
                lastSeed = seed
                lastShape = hit
                return hit
            }
            rasterizeCount += 1
            guard let snap = CursorOverlayTracker.rasterizeCursorImage(image, hotSpot: hotSpot) else {
                return nil
            }
            let entry = CachedCursorShape(
                shapeHash: snap.shapeHash,
                width: snap.width,
                height: snap.height,
                hotX: snap.hotX,
                hotY: snap.hotY,
                pngBytes: snap.pngBytes
            )
            if contentCache.count >= maxEntries, let firstKey = contentCache.keys.first {
                contentCache.removeValue(forKey: firstKey)
            }
            contentCache[contentKey] = entry
            lastSeed = seed
            lastShape = entry
            return entry
        }

        // Fallback if CGImage raw pixel bytes cannot be read directly: still rasterize safely.
        rasterizeCount += 1
        guard let snap = CursorOverlayTracker.rasterizeCursorImage(image, hotSpot: hotSpot) else {
            return nil
        }
        let entry = CachedCursorShape(
            shapeHash: snap.shapeHash,
            width: snap.width,
            height: snap.height,
            hotX: snap.hotX,
            hotY: snap.hotY,
            pngBytes: snap.pngBytes
        )
        lastSeed = seed
        lastShape = entry
        return entry
    }

    public func clear() {
        lastSeed = nil
        lastShape = nil
        contentCache.removeAll(keepingCapacity: true)
    }

    private static func pixelContentHash(for image: NSImage) -> UInt64? {
        var proposed = NSRect(origin: .zero, size: image.size)
        guard let cgImage = image.cgImage(forProposedRect: &proposed, context: nil, hints: nil),
              let provider = cgImage.dataProvider,
              let rawData = provider.data
        else { return nil }

        let length = CFDataGetLength(rawData)
        guard length > 0, let bytes = CFDataGetBytePtr(rawData) else { return nil }
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        let prime: UInt64 = 0x0000_0100_0000_01b3
        let dims: [UInt64] = [
            UInt64(cgImage.width),
            UInt64(cgImage.height),
            UInt64(cgImage.bytesPerRow),
            UInt64(cgImage.bitsPerPixel),
        ]
        for v in dims {
            hash ^= v
            hash &*= prime
        }
        for i in 0..<length {
            hash ^= UInt64(bytes[i])
            hash &*= prime
        }
        return hash
    }
}

/// Lightweight 120Hz cursor position & shape separation tracker with idle backoff and MainActor shape memoization.
/// Runs ONLY while explicitly started for clients that advertise `supports_client_cursor == true`.
/// Produces 0% idle network traffic when neither cursor position nor shape has changed.
public final class CursorOverlayTracker: @unchecked Sendable {
    public static let maxCursorDimension: Int = 64
    private static let activePollIntervalNs: UInt64 = 8_333_333 // ~120Hz (8.33ms)
    private static let idlePollIntervalNs: UInt64 = 100_000_000 // 10Hz idle backoff
    private static let reliableSettleIdleTicks: Int = 3 // ~25ms after motion settles -> 1 reliable 0x06 anchor
    private static let idleBackoffThresholdTicks: Int = 30 // ~250ms without motion
    private static let syntheticEchoGraceNs: UInt64 = 40_000_000 // 40ms grace while WindowServer commits CGEvent.post
    /// Keep publishing authoritative cursor coordinates for 2s after active remote pointer motion
    /// even if macOS temporarily keeps `CGCursorIsVisible() == 0` after keyboard input (`setHiddenUntilMouseMoves`).
    public static let remoteMotionVisibilityGraceNs: UInt64 = 2_000_000_000

    /// Wrapping 16-bit sequence check ignoring `0` (used for causal `FastInput.aux` echoes).
    public static func isNewerInputSeq(_ candidate: UInt16, than current: UInt16) -> Bool {
        guard candidate != 0 else { return false }
        guard current != 0 else { return true }
        let diff = candidate &- current
        return diff != 0 && diff < 32_768
    }

    /// Resolves effective cursor coordinates for polling: prefers an in-bounds `pendingSyntheticPoint`
    /// while WindowServer is still asynchronously committing `CGEvent.post`, and always computes
    /// real normalized coordinates whenever the point is inside `bounds` (even if `visible == false`).
    public static func resolvePolledCursorState(
        liveLocation: CGPoint,
        bounds: CGRect,
        pendingSyntheticPoint: CGPoint?,
        elapsedSinceSyntheticNs: UInt64?
    ) -> (inBounds: Bool, xNorm: Float, yNorm: Float, clearPending: Bool) {
        guard bounds.width > 0, bounds.height > 0 else {
            return (false, 0, 0, true)
        }
        let keepSynthetic: Bool
        if let pt = pendingSyntheticPoint,
           bounds.contains(pt),
           let elapsed = elapsedSinceSyntheticNs,
           elapsed < syntheticEchoGraceNs {
            keepSynthetic = true
        } else {
            keepSynthetic = false
        }
        let chosen = keepSynthetic ? pendingSyntheticPoint! : liveLocation
        let inBounds = bounds.contains(chosen)
        if inBounds {
            let xNorm = Float(max(0.0, min(1.0, (chosen.x - bounds.minX) / bounds.width)))
            let yNorm = Float(max(0.0, min(1.0, (chosen.y - bounds.minY) / bounds.height)))
            return (true, xNorm, yNorm, !keepSynthetic)
        }
        return (false, 0, 0, !keepSynthetic)
    }

    /// Pure visibility resolver preventing post-typing `CGCursorIsVisible() == 0` stalls from cutting off
    /// authoritative cursor coordinates while the remote user is actively moving the pointer.
    public static func resolveCursorVisibility(
        systemCursorVisible: Bool,
        cursorInBounds: Bool,
        elapsedSinceRemoteMotionNs: UInt64?
    ) -> Bool {
        guard cursorInBounds else { return false }
        if systemCursorVisible { return true }
        if let elapsed = elapsedSinceRemoteMotionNs, elapsed <= remoteMotionVisibilityGraceNs {
            return true
        }
        return false
    }

    private let pollQueue = DispatchQueue(label: "app.vela.cursor.tracker", qos: .userInteractive)
    private let lock = NSLock()
    private var timer: DispatchSourceTimer?
    private var isRunning = false
    private var displayBoundsProvider: (@Sendable () -> CGRect)?
    private var onUpdate: (@Sendable (VelaCursorUpdate) -> Void)?

    // Accessed exclusively on `pollQueue`
    private var lastVisible: Bool?
    private var lastInBounds: Bool?
    private var lastXNorm: Float = -1
    private var lastYNorm: Float = -1
    private var lastSentShapeHash: UInt64 = 0
    private var lastAppliedInputSeq: UInt16 = 0
    private var lastObservedCursorSeed: Int32?
    private var tickCount: UInt64 = 0
    private var consecutiveIdleTicks: Int = 0
    private var isBackedOff: Bool = false
    private var hasPendingReliableSettle: Bool = false
    private var lastRemotePointerMotionNs: UInt64 = 0
    private var pendingSyntheticPoint: CGPoint?
    private var pendingSyntheticPointNs: UInt64 = 0

    // Latest shape snapshot sampled safely on MainActor
    private var latestShape: CachedCursorShape?
    private var shapeRefreshInFlight = false
    @MainActor private var shapeMemoizer: CursorShapeMemoizer?

    public init() {}

    /// Fast deterministic FNV-1a 64-bit hash for cursor PNG shape deduplication.
    public static func fnv1a64(_ data: Data) -> UInt64 {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        let prime: UInt64 = 0x0000_0100_0000_01b3
        data.withUnsafeBytes { raw in
            for byte in raw {
                hash ^= UInt64(byte)
                hash &*= prime
            }
        }
        return hash
    }

    /// Rasterizes an `NSImage` cursor sprite to compact PNG bytes capped at `64x64`,
    /// scaling the hotspot proportionally when downscaled.
    public static func rasterizeCursorImage(
        _ image: NSImage,
        hotSpot: NSPoint
    ) -> (width: UInt16, height: UInt16, hotX: UInt16, hotY: UInt16, shapeHash: UInt64, pngBytes: Data)? {
        var proposed = NSRect(origin: .zero, size: image.size)
        guard let cgImage = image.cgImage(forProposedRect: &proposed, context: nil, hints: nil) else {
            return nil
        }

        let srcW = max(1, cgImage.width)
        let srcH = max(1, cgImage.height)
        let maxDim = max(srcW, srcH)
        let scaleFactor = maxDim > maxCursorDimension ? (Double(maxCursorDimension) / Double(maxDim)) : 1.0
        let outW = max(1, min(maxCursorDimension, Int((Double(srcW) * scaleFactor).rounded())))
        let outH = max(1, min(maxCursorDimension, Int((Double(srcH) * scaleFactor).rounded())))

        let logicalW = max(1.0, Double(image.size.width))
        let logicalH = max(1.0, Double(image.size.height))
        let clampedHotX = max(0, min(outW - 1, Int((Double(hotSpot.x) / logicalW * Double(outW)).rounded())))
        let clampedHotY = max(0, min(outH - 1, Int((Double(hotSpot.y) / logicalH * Double(outH)).rounded())))

        let finalCG: CGImage
        if outW == srcW && outH == srcH {
            finalCG = cgImage
        } else {
            guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
                  let ctx = CGContext(
                    data: nil,
                    width: outW,
                    height: outH,
                    bitsPerComponent: 8,
                    bytesPerRow: 0,
                    space: colorSpace,
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
                  )
            else { return nil }
            ctx.interpolationQuality = .high
            ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: outW, height: outH))
            guard let scaled = ctx.makeImage() else { return nil }
            finalCG = scaled
        }

        let pngData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(pngData, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, finalCG, nil)
        guard CGImageDestinationFinalize(dest), pngData.length > 0 else { return nil }

        let bytes = pngData as Data
        let hash = fnv1a64(bytes)
        return (
            width: UInt16(outW),
            height: UInt16(outH),
            hotX: UInt16(clampedHotX),
            hotY: UInt16(clampedHotY),
            shapeHash: hash,
            pngBytes: bytes
        )
    }

    public func start(
        displayBoundsProvider: @escaping @Sendable () -> CGRect,
        onUpdate: @escaping @Sendable (VelaCursorUpdate) -> Void
    ) {
        stop()

        lock.withLock {
            self.displayBoundsProvider = displayBoundsProvider
            self.onUpdate = onUpdate
            self.isRunning = true
            self.latestShape = nil
            self.shapeRefreshInFlight = false
        }

        pollQueue.async { [weak self] in
            guard let self else { return }
            self.lastVisible = nil
            self.lastInBounds = nil
            self.lastXNorm = -1
            self.lastYNorm = -1
            self.lastSentShapeHash = 0
            self.lastAppliedInputSeq = 0
            self.lastObservedCursorSeed = nil
            self.tickCount = 0
            self.consecutiveIdleTicks = 0
            self.isBackedOff = false
            self.hasPendingReliableSettle = false
            self.lastRemotePointerMotionNs = 0
            self.pendingSyntheticPoint = nil
            self.pendingSyntheticPointNs = 0
            let initialSeed = _velaCGSCurrentCursorSeed()
            self.lastObservedCursorSeed = initialSeed
            self.requestShapeRefreshIfNeeded(seed: initialSeed)

            let t = DispatchSource.makeTimerSource(flags: [.strict], queue: self.pollQueue)
            t.schedule(
                deadline: .now(),
                repeating: .nanoseconds(Int(Self.activePollIntervalNs)),
                leeway: .microseconds(500)
            )
            t.setEventHandler { [weak self] in
                self?.pollTick(forceActiveCadence: false)
            }
            self.lock.withLock {
                guard self.isRunning else {
                    t.cancel()
                    return
                }
                self.timer = t
            }
            t.resume()
        }
    }

    public func stop() {
        let oldTimer: DispatchSourceTimer? = lock.withLock {
            isRunning = false
            displayBoundsProvider = nil
            onUpdate = nil
            latestShape = nil
            shapeRefreshInFlight = false
            let t = timer
            timer = nil
            return t
        }
        oldTimer?.cancel()
    }

    /// Restores 120Hz active polling cadence out of idle backoff when FastInput moves the pointer.
    /// When `targetPoint` is supplied (already computed by `InputAndAXEngine`), immediately emits
    /// a causal echo containing `inputEchoSeq` without waiting for WindowServer IPC to commit
    /// `CGEvent.post` or the next 8.33ms polling tick.
    public func notifyPointerMoved(targetPoint: CGPoint? = nil, inputSeq: UInt16 = 0) {
        let running = lock.withLock { isRunning }
        guard running else { return }
        let motionNs = DispatchTime.now().uptimeNanoseconds
        pollQueue.async { [weak self] in
            guard let self else { return }
            self.lastRemotePointerMotionNs = motionNs
            self.consecutiveIdleTicks = 0
            self.hasPendingReliableSettle = true
            if Self.isNewerInputSeq(inputSeq, than: self.lastAppliedInputSeq) {
                self.lastAppliedInputSeq = inputSeq
            }
            self.rescheduleTimerOnPollQueue(backedOff: false)

            guard let pt = targetPoint else { return }
            let (isActive, boundsProvider, callback, shape) = self.lock.withLock {
                (self.isRunning, self.displayBoundsProvider, self.onUpdate, self.latestShape)
            }
            guard isActive, let boundsProvider, let callback else { return }
            let bounds = boundsProvider()
            guard bounds.width > 0, bounds.height > 0, bounds.contains(pt) else { return }

            self.pendingSyntheticPoint = pt
            self.pendingSyntheticPointNs = motionNs
            let xNorm = Float(max(0.0, min(1.0, (pt.x - bounds.minX) / bounds.width)))
            let yNorm = Float(max(0.0, min(1.0, (pt.y - bounds.minY) / bounds.height)))
            let shapeHash = shape?.shapeHash ?? 0
            let includePng = shapeHash != 0 && shapeHash != self.lastSentShapeHash
            if includePng {
                self.lastSentShapeHash = shapeHash
            }
            self.lastVisible = true
            self.lastInBounds = true
            self.lastXNorm = xNorm
            self.lastYNorm = yNorm
            let echo = VelaCursorUpdate(
                visible: true,
                hotX: shape?.hotX ?? 0,
                hotY: shape?.hotY ?? 0,
                width: shape?.width ?? 0,
                height: shape?.height ?? 0,
                xNorm: xNorm,
                yNorm: yNorm,
                shapeHash: shapeHash,
                pngBytes: includePng ? (shape?.pngBytes ?? Data()) : Data(),
                inBounds: true,
                inputEchoSeq: self.lastAppliedInputSeq
            )
            callback(echo)
        }
    }

    private func rescheduleTimerOnPollQueue(backedOff: Bool) {
        guard isBackedOff != backedOff else { return }
        let activeTimer = lock.withLock { timer }
        guard let activeTimer else { return }
        isBackedOff = backedOff
        if backedOff {
            activeTimer.schedule(
                deadline: .now() + .nanoseconds(Int(Self.idlePollIntervalNs)),
                repeating: .nanoseconds(Int(Self.idlePollIntervalNs)),
                leeway: .milliseconds(10)
            )
        } else {
            activeTimer.schedule(
                deadline: .now() + .nanoseconds(Int(Self.activePollIntervalNs)),
                repeating: .nanoseconds(Int(Self.activePollIntervalNs)),
                leeway: .microseconds(500)
            )
        }
    }

    private func requestShapeRefreshIfNeeded(seed: Int32) {
        let shouldDispatch: Bool = lock.withLock {
            guard isRunning, !shapeRefreshInFlight else { return false }
            shapeRefreshInFlight = true
            return true
        }
        guard shouldDispatch else { return }

        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let memoizer: CursorShapeMemoizer
            if let existing = self.shapeMemoizer {
                memoizer = existing
            } else {
                memoizer = CursorShapeMemoizer()
                self.shapeMemoizer = memoizer
            }
            let rendered = memoizer.shape(forSeed: seed) {
                NSCursor.currentSystem
            }
            self.lock.withLock {
                if let rendered {
                    self.latestShape = rendered
                }
                self.shapeRefreshInFlight = false
            }
        }
    }

    private func pollTick(forceActiveCadence: Bool) {
        let (running, boundsProvider, callback, shape) = lock.withLock {
            (isRunning, displayBoundsProvider, onUpdate, latestShape)
        }
        guard running, let boundsProvider, let callback else { return }
        guard let loc = CGEvent(source: nil)?.location else { return }

        let bounds = boundsProvider()
        let systemCursorVisible = _velaCGCursorIsVisible() != 0
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let elapsedSyntheticNs: UInt64? = (pendingSyntheticPoint != nil && nowNs >= pendingSyntheticPointNs)
            ? (nowNs - pendingSyntheticPointNs)
            : nil
        let resolved = Self.resolvePolledCursorState(
            liveLocation: loc,
            bounds: bounds,
            pendingSyntheticPoint: pendingSyntheticPoint,
            elapsedSinceSyntheticNs: elapsedSyntheticNs
        )
        if resolved.clearPending {
            pendingSyntheticPoint = nil
        }
        let inBounds = resolved.inBounds
        let xNorm = resolved.xNorm
        let yNorm = resolved.yNorm
        let elapsedRemoteNs: UInt64? = (lastRemotePointerMotionNs > 0 && nowNs >= lastRemotePointerMotionNs)
            ? (nowNs - lastRemotePointerMotionNs)
            : nil
        let visible = Self.resolveCursorVisibility(
            systemCursorVisible: systemCursorVisible,
            cursorInBounds: inBounds,
            elapsedSinceRemoteMotionNs: elapsedRemoteNs
        )

        tickCount &+= 1
        // Check CGSCurrentCursorSeed() on every visible poll tick (<1us shared-memory read);
        // MainActor NSCursor.currentSystem fetch and PNG rasterization remain strictly gated on
        // seed changes so idle CPU stays ~0% while cursor shape-change lag drops from 400ms to <33ms.
        if visible {
            let currentSeed = _velaCGSCurrentCursorSeed()
            if shape == nil || currentSeed != lastObservedCursorSeed {
                lastObservedCursorSeed = currentSeed
                requestShapeRefreshIfNeeded(seed: currentSeed)
            }
        }

        let shapeHash = shape?.shapeHash ?? 0
        let posChanged = abs(xNorm - lastXNorm) > 1e-4 || abs(yNorm - lastYNorm) > 1e-4
        let visChanged = (lastVisible != visible)
        let inBoundsChanged = (lastInBounds != inBounds)
        let shapeChanged = visible && shapeHash != 0 && shapeHash != lastSentShapeHash

        if visChanged || inBoundsChanged || (inBounds && posChanged) || shapeChanged || forceActiveCadence {
            consecutiveIdleTicks = 0
            rescheduleTimerOnPollQueue(backedOff: false)
        } else {
            consecutiveIdleTicks += 1
            if hasPendingReliableSettle,
               consecutiveIdleTicks == Self.reliableSettleIdleTicks,
               lastVisible == true,
               visible {
                // Emit ONE duplicate-coordinate settle anchor once cursor motion comes to rest
                // (~25ms idle); `VelaSession::send_cursor_update` routes identical coordinates
                // reliably over `0x06`, preventing a dropped final `0x16` datagram from leaving
                // the client cursor stranded behind the host OS cursor.
                hasPendingReliableSettle = false
                let settle = VelaCursorUpdate(
                    visible: true,
                    hotX: shape?.hotX ?? 0,
                    hotY: shape?.hotY ?? 0,
                    width: shape?.width ?? 0,
                    height: shape?.height ?? 0,
                    xNorm: xNorm,
                    yNorm: yNorm,
                    shapeHash: shapeHash,
                    pngBytes: Data(),
                    inBounds: inBounds,
                    inputEchoSeq: lastAppliedInputSeq,
                    isSettle: true
                )
                callback(settle)
            }
            if consecutiveIdleTicks >= Self.idleBackoffThresholdTicks {
                rescheduleTimerOnPollQueue(backedOff: true)
            }
            return
        }

        guard visChanged || inBoundsChanged || (inBounds && posChanged) || shapeChanged else {
            return
        }

        lastVisible = visible
        lastInBounds = inBounds
        lastXNorm = xNorm
        lastYNorm = yNorm

        let includePng = visible && shapeHash != 0 && shapeHash != lastSentShapeHash
        if includePng {
            lastSentShapeHash = shapeHash
        }
        hasPendingReliableSettle = visible && posChanged && !visChanged && !includePng

        let update = VelaCursorUpdate(
            visible: visible,
            hotX: shape?.hotX ?? 0,
            hotY: shape?.hotY ?? 0,
            width: shape?.width ?? 0,
            height: shape?.height ?? 0,
            xNorm: xNorm,
            yNorm: yNorm,
            shapeHash: shapeHash,
            pngBytes: includePng ? (shape?.pngBytes ?? Data()) : Data(),
            inBounds: inBounds,
            inputEchoSeq: lastAppliedInputSeq
        )
        callback(update)
    }
}
