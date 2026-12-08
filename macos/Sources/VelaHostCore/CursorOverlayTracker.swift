import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Snapshot of the macOS system cursor ready for binary `CursorUpdate` emission.
public struct VelaCursorUpdate: Sendable, Equatable {
    public let visible: Bool
    public let hotX: UInt16
    public let hotY: UInt16
    public let width: UInt16
    public let height: UInt16
    public let xNorm: Float
    public let yNorm: Float
    public let shapeHash: UInt64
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
        pngBytes: Data
    ) {
        self.visible = visible
        self.hotX = hotX
        self.hotY = hotY
        self.width = width
        self.height = height
        self.xNorm = xNorm
        self.yNorm = yNorm
        self.shapeHash = shapeHash
        self.pngBytes = pngBytes
    }
}

/// Lightweight 120Hz cursor position & shape separation tracker.
/// Runs ONLY while explicitly started for clients that advertise `supports_client_cursor == true`.
/// Produces 0% idle network traffic when neither cursor position nor shape has changed.
public final class CursorOverlayTracker: @unchecked Sendable {
    public static let maxCursorDimension: Int = 64
    private static let pollIntervalNs: UInt64 = 8_333_333 // ~120Hz (8.33ms)

    private struct CachedShape: Sendable {
        let shapeHash: UInt64
        let width: UInt16
        let height: UInt16
        let hotX: UInt16
        let hotY: UInt16
        let pngBytes: Data
    }

    private let pollQueue = DispatchQueue(label: "app.vela.cursor.tracker", qos: .userInteractive)
    private let lock = NSLock()
    private var timer: DispatchSourceTimer?
    private var isRunning = false
    private var displayBoundsProvider: (@Sendable () -> CGRect)?
    private var onUpdate: (@Sendable (VelaCursorUpdate) -> Void)?

    // Accessed exclusively on `pollQueue`
    private var lastVisible: Bool?
    private var lastXNorm: Float = -1
    private var lastYNorm: Float = -1
    private var lastSentShapeHash: UInt64 = 0
    private var tickCount: UInt64 = 0

    // Latest shape snapshot sampled safely on MainActor
    private var latestShape: CachedShape?
    private var shapeRefreshInFlight = false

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
            self.lastXNorm = -1
            self.lastYNorm = -1
            self.lastSentShapeHash = 0
            self.tickCount = 0
            self.requestShapeRefreshIfNeeded()

            let t = DispatchSource.makeTimerSource(flags: [.strict], queue: self.pollQueue)
            t.schedule(
                deadline: .now(),
                repeating: .nanoseconds(Int(Self.pollIntervalNs)),
                leeway: .microseconds(500)
            )
            t.setEventHandler { [weak self] in
                self?.pollTick()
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

    private func requestShapeRefreshIfNeeded() {
        let shouldDispatch: Bool = lock.withLock {
            guard isRunning, !shapeRefreshInFlight else { return false }
            shapeRefreshInFlight = true
            return true
        }
        guard shouldDispatch else { return }

        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            var rendered: CachedShape?
            if let cursor = NSCursor.currentSystem {
                if let snap = Self.rasterizeCursorImage(cursor.image, hotSpot: cursor.hotSpot) {
                    rendered = CachedShape(
                        shapeHash: snap.shapeHash,
                        width: snap.width,
                        height: snap.height,
                        hotX: snap.hotX,
                        hotY: snap.hotY,
                        pngBytes: snap.pngBytes
                    )
                }
            }
            self.lock.withLock {
                if let rendered {
                    self.latestShape = rendered
                }
                self.shapeRefreshInFlight = false
            }
        }
    }

    private func pollTick() {
        let (running, boundsProvider, callback, shape) = lock.withLock {
            (isRunning, displayBoundsProvider, onUpdate, latestShape)
        }
        guard running, let boundsProvider, let callback else { return }
        guard let loc = CGEvent(source: nil)?.location else { return }

        let bounds = boundsProvider()
        let visible = bounds.width > 0 && bounds.height > 0 && bounds.contains(loc)
        let xNorm: Float
        let yNorm: Float
        if visible {
            xNorm = Float(max(0.0, min(1.0, (loc.x - bounds.minX) / bounds.width)))
            yNorm = Float(max(0.0, min(1.0, (loc.y - bounds.minY) / bounds.height)))
        } else {
            xNorm = 0
            yNorm = 0
        }

        tickCount &+= 1
        // Refresh cursor sprite at ~30Hz while visible (or immediately on first entry) without blocking 120Hz position loop.
        if visible && (tickCount % 4 == 0 || shape == nil) {
            requestShapeRefreshIfNeeded()
        }

        let shapeHash = shape?.shapeHash ?? 0
        let posChanged = abs(xNorm - lastXNorm) > 1e-4 || abs(yNorm - lastYNorm) > 1e-4
        let visChanged = (lastVisible != visible)
        let shapeChanged = visible && shapeHash != 0 && shapeHash != lastSentShapeHash

        guard visChanged || (visible && posChanged) || shapeChanged else {
            return
        }

        lastVisible = visible
        lastXNorm = xNorm
        lastYNorm = yNorm

        let includePng = visible && shapeHash != 0 && shapeHash != lastSentShapeHash
        if includePng {
            lastSentShapeHash = shapeHash
        }

        let update = VelaCursorUpdate(
            visible: visible,
            hotX: shape?.hotX ?? 0,
            hotY: shape?.hotY ?? 0,
            width: shape?.width ?? 0,
            height: shape?.height ?? 0,
            xNorm: xNorm,
            yNorm: yNorm,
            shapeHash: shapeHash,
            pngBytes: includePng ? (shape?.pngBytes ?? Data()) : Data()
        )
        callback(update)
    }
}
