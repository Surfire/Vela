import AppKit
import CoreGraphics
import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Abstracted pasteboard boundary so unit tests verify polling, loop prevention, and
/// `org.nspasteboard.TransientType` tagging without mutating the developer's system clipboard.
public protocol VelaPasteboardControlling: AnyObject, Sendable {
    var changeCount: Int { get }
    func presentTypes() -> Set<NSPasteboard.PasteboardType>
    func readString() -> String?
    func readImageData() -> (mime: String, data: Data)?
    func writeTransientString(_ text: String, markerTypes: [NSPasteboard.PasteboardType])
    func writeTransientImage(_ data: Data, mime: String, markerTypes: [NSPasteboard.PasteboardType])
}

/// Live `NSPasteboard.general` implementation used in production.
public final class SystemVelaPasteboard: VelaPasteboardControlling, @unchecked Sendable {
    public static let jpegType = NSPasteboard.PasteboardType("public.jpeg")

    internal typealias PngDerivativeEncoder = @Sendable (Data) -> Data?
    internal typealias ImagePasteboardWriter = @Sendable (
        _ primaryType: NSPasteboard.PasteboardType,
        _ primaryData: Data,
        _ pngDerivative: Data?,
        _ markerTypes: [NSPasteboard.PasteboardType]
    ) -> Void

    private let pngDerivativeEncoder: PngDerivativeEncoder
    private let imagePasteboardWriter: ImagePasteboardWriter?

    public init() {
        self.pngDerivativeEncoder = Self.defaultTranscodeToPNGDerivative
        self.imagePasteboardWriter = nil
    }

    internal init(
        pngDerivativeEncoder: @escaping PngDerivativeEncoder = SystemVelaPasteboard.defaultTranscodeToPNGDerivative,
        imagePasteboardWriter: ImagePasteboardWriter? = nil
    ) {
        self.pngDerivativeEncoder = pngDerivativeEncoder
        self.imagePasteboardWriter = imagePasteboardWriter
    }

    public static func defaultTranscodeToPNGDerivative(_ data: Data) -> Data? {
        guard let src = CGImageSourceCreateWithData(data as CFData, nil),
              let cgImg = CGImageSourceCreateImageAtIndex(src, 0, nil)
        else { return nil }
        return ClipboardSyncManager.encodePNG(cgImg)
    }

    public var changeCount: Int {
        onMainSync { NSPasteboard.general.changeCount }
    }

    public func presentTypes() -> Set<NSPasteboard.PasteboardType> {
        onMainSync {
            let pb = NSPasteboard.general
            var set = Set(pb.types ?? [])
            for item in pb.pasteboardItems ?? [] {
                set.formUnion(item.types)
            }
            return set
        }
    }

    public func readString() -> String? {
        onMainSync { NSPasteboard.general.string(forType: .string) }
    }

    public func readImageData() -> (mime: String, data: Data)? {
        onMainSync {
            let pb = NSPasteboard.general
            if let png = pb.data(forType: .png), !png.isEmpty {
                return ("image/png", png)
            }
            if let jpg = pb.data(forType: Self.jpegType), !jpg.isEmpty {
                return ("image/jpeg", jpg)
            }
            if let tiff = pb.data(forType: .tiff), !tiff.isEmpty {
                return ("image/tiff", tiff)
            }
            return nil
        }
    }

    public func writeTransientString(_ text: String, markerTypes: [NSPasteboard.PasteboardType]) {
        onMainSync {
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(text, forType: .string)
            for marker in markerTypes {
                pb.setData(Data(), forType: marker)
            }
        }
    }

    public func writeTransientImage(_ data: Data, mime: String, markerTypes: [NSPasteboard.PasteboardType]) {
        let lowerMime = mime.lowercased()
        let isJpeg = lowerMime.contains("jpeg") || lowerMime.contains("jpg")
        // Pre-encode PNG derivative off MainActor BEFORE entering `onMainSync`
        // so large JPEG->PNG transcodes never block the macOS UI thread.
        let pngDerivative: Data? = isJpeg ? pngDerivativeEncoder(data) : nil
        let primaryType: NSPasteboard.PasteboardType = isJpeg ? Self.jpegType : .png
        let customWriter = imagePasteboardWriter

        onMainSync {
            if let customWriter {
                customWriter(primaryType, data, pngDerivative, markerTypes)
                return
            }
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setData(data, forType: primaryType)
            if isJpeg, let pngDerivative {
                pb.setData(pngDerivative, forType: .png)
            }
            for marker in markerTypes {
                pb.setData(Data(), forType: marker)
            }
        }
    }

    private func onMainSync<T: Sendable>(_ work: @Sendable () -> T) -> T {
        if Thread.isMainThread {
            return work()
        }
        return DispatchQueue.main.sync(execute: work)
    }
}

/// Outbound clipboard updates emitted from macOS to the connected client.
public enum OutgoingClipboardPayload: Sendable, Equatable {
    case text(String, contentHash: String)
    case image(mime: String, dataBase64: String, contentHash: String)
}

/// Cohesive bi-directional clipboard sync manager.
/// - Active ONLY while a client is connected (zero idle timer/CPU cost when disconnected).
/// - Ignores `org.nspasteboard.TransientType`, `org.nspasteboard.ConcealedType`, and `com.vela.internal`
///   to avoid loop-back and respect password managers (1Password, Keychain, etc.).
/// - Tags every incoming clipboard write with `org.nspasteboard.TransientType` so Vela NEVER
///   pollutes Lumen/Paste clipboard history.
public final class ClipboardSyncManager: @unchecked Sendable {
    public static let transientPasteboardType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")
    public static let concealedPasteboardType = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")
    public static let autoGeneratedPasteboardType = NSPasteboard.PasteboardType("org.nspasteboard.AutoGeneratedType")
    public static let internalPasteboardType = NSPasteboard.PasteboardType("com.vela.internal")

    public static let ignoredSourceTypes: Set<NSPasteboard.PasteboardType> = [
        transientPasteboardType,
        concealedPasteboardType,
        autoGeneratedPasteboardType,
        internalPasteboardType,
    ]

    public static let writeMarkerTypes: [NSPasteboard.PasteboardType] = [
        transientPasteboardType,
        internalPasteboardType,
    ]

    /// 1.2 MiB cap for outgoing clipboard images so base64 (~1.6 MiB) stays well under the 2 MiB control stream limit.
    public static let maxImageBytes: Int = 1_258_291
    /// 512 KiB cap for outgoing clipboard plain text.
    public static let maxTextBytes: Int = 512 * 1024
    /// Default lightweight polling cadence while connected.
    public static let pollIntervalMs: Int = 500
    private static let maxRecentHashes: Int = 32

    private let pasteboard: any VelaPasteboardControlling
    private let onOutgoing: @Sendable (OutgoingClipboardPayload) -> Void
    private let pollQueue = DispatchQueue(label: "app.vela.clipboard.sync", qos: .utility)
    private let lock = NSLock()

    private var timer: DispatchSourceTimer?
    private var _isEnabled: Bool
    private var isMonitoring: Bool = false
    private var lastObservedChangeCount: Int = -1
    private var lastPushedHash: String?
    private var recentReceivedOrder: [String] = []
    private var recentReceivedSet: Set<String> = []

    /// User preference toggling bi-directional clipboard sync (defaults to `true`).
    public var isEnabled: Bool {
        get { lock.withLock { _isEnabled } }
        set {
            let shouldRefreshCount: Bool = lock.withLock {
                let changed = (_isEnabled != newValue)
                _isEnabled = newValue
                return changed && newValue && isMonitoring
            }
            if shouldRefreshCount {
                let currentCount = pasteboard.changeCount
                lock.withLock {
                    lastObservedChangeCount = currentCount
                }
            }
        }
    }

    public init(
        pasteboard: any VelaPasteboardControlling = SystemVelaPasteboard(),
        enabled: Bool = true,
        onOutgoing: @escaping @Sendable (OutgoingClipboardPayload) -> Void
    ) {
        self.pasteboard = pasteboard
        self._isEnabled = enabled
        self.onOutgoing = onOutgoing
    }

    deinit {
        stopMonitoring()
    }

    /// Starts the 500ms utility polling timer when a client connects.
    public func startMonitoring() {
        let initialCount = pasteboard.changeCount
        lock.withLock {
            lastObservedChangeCount = initialCount
            if isMonitoring { return }
            isMonitoring = true

            let src = DispatchSource.makeTimerSource(queue: pollQueue)
            src.schedule(
                deadline: .now() + .milliseconds(Self.pollIntervalMs),
                repeating: .milliseconds(Self.pollIntervalMs),
                leeway: .milliseconds(50)
            )
            src.setEventHandler { [weak self] in
                self?.pollOnce()
            }
            timer = src
            src.resume()
        }
    }

    /// Stops polling immediately when the client disconnects (zero idle background polling).
    public func stopMonitoring() {
        lock.withLock {
            isMonitoring = false
            timer?.setEventHandler {}
            timer?.cancel()
            timer = nil
            lastPushedHash = nil
            recentReceivedOrder.removeAll(keepingCapacity: true)
            recentReceivedSet.removeAll(keepingCapacity: true)
        }
    }

    /// Inspects the pasteboard once and emits an outgoing text or image update if changed,
    /// non-transient, and not recently received from the remote peer.
    @discardableResult
    public func pollOnce() -> OutgoingClipboardPayload? {
        guard isEnabled else { return nil }

        let currentCount = pasteboard.changeCount
        let changed: Bool = lock.withLock {
            guard currentCount != lastObservedChangeCount else { return false }
            lastObservedChangeCount = currentCount
            return true
        }
        guard changed else { return nil }

        let types = pasteboard.presentTypes()
        if !types.isDisjoint(with: Self.ignoredSourceTypes) {
            return nil
        }

        // 1. Plain text (when present and non-empty)
        if let text = pasteboard.readString(), !text.isEmpty {
            let utf8 = Data(text.utf8)
            guard utf8.count <= Self.maxTextBytes else { return nil }
            let hash = Self.sha256Hex(of: utf8)
            let shouldEmit: Bool = lock.withLock {
                if recentReceivedSet.contains(hash) || lastPushedHash == hash {
                    return false
                }
                lastPushedHash = hash
                return true
            }
            guard shouldEmit else { return nil }
            let payload = OutgoingClipboardPayload.text(text, contentHash: hash)
            onOutgoing(payload)
            return payload
        }

        // 2. Image payload (compressed <= 1.2 MiB)
        if let rawImage = pasteboard.readImageData(),
           let prepared = Self.prepareImageForSync(rawImage.data, sourceMime: rawImage.mime, maxBytes: Self.maxImageBytes) {
            let hash = Self.sha256Hex(of: prepared.data)
            let rawHash = Self.sha256Hex(of: rawImage.data)
            let shouldEmit: Bool = lock.withLock {
                if recentReceivedSet.contains(hash) || recentReceivedSet.contains(rawHash) || lastPushedHash == hash {
                    return false
                }
                lastPushedHash = hash
                return true
            }
            guard shouldEmit else { return nil }
            let payload = OutgoingClipboardPayload.image(
                mime: prepared.mime,
                dataBase64: prepared.data.base64EncodedString(),
                contentHash: hash
            )
            onOutgoing(payload)
            return payload
        }

        return nil
    }

    /// Applies incoming text from Android to macOS clipboard with `org.nspasteboard.TransientType`.
    public func handleIncomingText(_ text: String) {
        guard isEnabled, !text.isEmpty else { return }
        let hash = Self.sha256Hex(of: Data(text.utf8))
        lock.withLock {
            recordReceivedHashLocked(hash)
            lastPushedHash = hash
        }
        pasteboard.writeTransientString(text, markerTypes: Self.writeMarkerTypes)
        let newCount = pasteboard.changeCount
        lock.withLock {
            lastObservedChangeCount = newCount
        }
    }

    /// Applies an incoming image from Android to macOS clipboard with `org.nspasteboard.TransientType`.
    public func handleIncomingImage(mime: String, dataBase64: String, contentHash: String) {
        guard isEnabled, !dataBase64.isEmpty else { return }
        guard let decoded = Data(base64Encoded: dataBase64), !decoded.isEmpty else { return }
        // Guard against oversized payloads on the control channel.
        guard decoded.count <= 2 * 1024 * 1024 else { return }

        let computedHash = Self.sha256Hex(of: decoded)
        let normalizedRemoteHash = contentHash.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        lock.withLock {
            recordReceivedHashLocked(computedHash)
            if !normalizedRemoteHash.isEmpty {
                recordReceivedHashLocked(normalizedRemoteHash)
            }
            lastPushedHash = computedHash
        }
        pasteboard.writeTransientImage(decoded, mime: mime, markerTypes: Self.writeMarkerTypes)
        let newCount = pasteboard.changeCount
        lock.withLock {
            lastObservedChangeCount = newCount
        }
    }

    // MARK: - Helpers

    private func recordReceivedHashLocked(_ hash: String) {
        if recentReceivedSet.contains(hash) { return }
        recentReceivedSet.insert(hash)
        recentReceivedOrder.append(hash)
        while recentReceivedOrder.count > Self.maxRecentHashes {
            let oldest = recentReceivedOrder.removeFirst()
            recentReceivedSet.remove(oldest)
        }
    }

    /// Computes lowercase 64-char SHA-256 hex digest using CryptoKit.
    public static func sha256Hex(of data: Data) -> String {
        let digest = SHA256.hash(data: data)
        return digest.map { String(format: "%02x", $0) }.joined()
    }

    /// Compresses/normalizes raw pasteboard image data (PNG/JPEG/TIFF) into PNG or JPEG `<= maxBytes`.
    public static func prepareImageForSync(
        _ rawData: Data,
        sourceMime: String = "image/png",
        maxBytes: Int = maxImageBytes
    ) -> (mime: String, data: Data)? {
        guard !rawData.isEmpty, maxBytes > 0 else { return nil }

        // Fast path: already compact PNG or JPEG within budget.
        let lowerMime = sourceMime.lowercased()
        if isPNGHeader(rawData) && rawData.count <= maxBytes {
            return ("image/png", rawData)
        }
        if isJPEGHeader(rawData) && rawData.count <= maxBytes {
            return ("image/jpeg", rawData)
        }
        if lowerMime == "image/png" && isPNGHeader(rawData) && rawData.count <= maxBytes {
            return ("image/png", rawData)
        }

        guard let src = CGImageSourceCreateWithData(rawData as CFData, nil),
              let originalCG = CGImageSourceCreateImageAtIndex(src, 0, nil)
        else { return nil }

        // Try crisp PNG first if source wasn't JPEG (e.g. macOS TIFF screenshot).
        if !lowerMime.contains("jpeg"), let png = encodePNG(originalCG), png.count <= maxBytes {
            return ("image/png", png)
        }

        // Fall back to progressively compressed JPEG (and downscale if needed for massive 5K screenshots).
        var currentImage = originalCG
        for attempt in 0..<5 {
            for quality: CGFloat in [0.85, 0.72, 0.56, 0.40] {
                if let jpg = encodeJPEG(currentImage, quality: quality), jpg.count <= maxBytes {
                    return ("image/jpeg", jpg)
                }
            }
            if attempt < 4 {
                let nextW = max(128, Int(Double(currentImage.width) * 0.70))
                let nextH = max(128, Int(Double(currentImage.height) * 0.70))
                guard let scaled = resizeCGImage(currentImage, width: nextW, height: nextH) else { break }
                currentImage = scaled
            }
        }
        return nil
    }

    static func encodePNG(_ cgImage: CGImage) -> Data? {
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, cgImage, nil)
        guard CGImageDestinationFinalize(dest), out.length > 0 else { return nil }
        return out as Data
    }

    static func encodeJPEG(_ cgImage: CGImage, quality: CGFloat) -> Data? {
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, cgImage, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        guard CGImageDestinationFinalize(dest), out.length > 0 else { return nil }
        return out as Data
    }

    private static func resizeCGImage(_ cgImage: CGImage, width: Int, height: Int) -> CGImage? {
        guard width > 0, height > 0,
              let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(
                data: nil,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              )
        else { return nil }
        ctx.interpolationQuality = .high
        ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        return ctx.makeImage()
    }

    private static func isPNGHeader(_ data: Data) -> Bool {
        data.count >= 8 &&
            data[0] == 0x89 && data[1] == 0x50 && data[2] == 0x4E && data[3] == 0x47
    }

    private static func isJPEGHeader(_ data: Data) -> Bool {
        data.count >= 3 &&
            data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF
    }
}
