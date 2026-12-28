import CoreGraphics
import CVelaCore
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Injectable loopback RFB transport boundary so `HostSessionController` can be unit-tested
/// deterministically without touching TCP `127.0.0.1:5900` or `screensharingd`.
public protocol MacLoopbackRfbTransporting: AnyObject, Sendable {
    var isConnected: Bool { get }
    var isPaused: Bool { get }

    func connect(
        username: String,
        password: String,
        onFrame: @escaping @Sendable (_ width: UInt16, _ height: UInt16, _ jpegData: Data) -> Void,
        onDisconnected: @escaping @Sendable (_ reason: String) -> Void,
        completion: @escaping @Sendable (_ result: Result<Void, MacLoopbackRfbError>) -> Void
    )

    @discardableResult
    func typeUnlockPassword(_ password: String) -> Bool

    @discardableResult
    func sendPointer(xNorm: Float, yNorm: Float, buttonMask: UInt8) -> Bool

    @discardableResult
    func sendKey(keysym: UInt32, down: Bool) -> Bool

    @discardableResult
    func setPaused(_ paused: Bool) -> Bool

    func disconnect()
}

/// Structured error returned by `MacLoopbackRfbBridge`. Never carries plaintext passwords.
public enum MacLoopbackRfbError: Error, Sendable, Equatable {
    case alreadyConnecting
    case cancelled
    case authFailed(String)
    case connectionFailed(String)

    public var errorCode: String {
        switch self {
        case .authFailed:
            return "AUTH_FAILED"
        case .alreadyConnecting:
            return "UNLOCK_IN_PROGRESS"
        case .cancelled:
            return "CANCELLED"
        case .connectionFailed:
            return "RFB_CONNECT_FAILED"
        }
    }

    public var userMessage: String {
        switch self {
        case let .authFailed(msg):
            return msg.isEmpty ? "Mac 用户名或密码认证失败" : msg
        case .alreadyConnecting:
            return "解锁连接正在进行中"
        case .cancelled:
            return "解锁连接已取消"
        case let .connectionFailed(msg):
            return msg.isEmpty ? "无法连接本机屏幕共享服务 (127.0.0.1:5900)" : msg
        }
    }
}

/// Thread-safe, zero-UAF Swift wrapper over `core/vela-ffi`'s `vela_rfb_*` Apple Screen Sharing
/// (RFB 3.8/3.889) C-ABI bound strictly to loopback `"127.0.0.1:5900"`.
///
/// - Encodes received RGBA8 frames off-callback on a serial utility queue into compact JPEG
///   (`quality ~0.78`, `maxSide <= 1280px`) throttled cleanly to `4-8 fps` max.
/// - Supports post-unlock paused keepalive (`setPaused(true)`) so `screensharingd` never auto-relocks
///   the Mac across transient client network roaming, disconnecting only when the Vela session ends
///   or the host stops.
/// - NEVER logs password/secret strings.
public final class MacLoopbackRfbBridge: MacLoopbackRfbTransporting, @unchecked Sendable {
    public static let loopbackEndpoint: String = "127.0.0.1:5900"
    public static let defaultMinFrameIntervalSec: TimeInterval = 0.15 // ~6.6 fps (within 4-8 fps budget)
    public static let defaultMaxImageDimension: Int = 1280
    public static let defaultJpegQuality: CGFloat = 0.78

    fileprivate final class CallbackBox: @unchecked Sendable {
        weak var owner: MacLoopbackRfbBridge?
        init(_ owner: MacLoopbackRfbBridge) { self.owner = owner }
    }

    private let lock = NSLock()
    private let dialQueue = DispatchQueue(label: "app.vela.host.rfb.dial", qos: .userInitiated)
    private let encodeQueue = DispatchQueue(label: "app.vela.host.rfb.encode", qos: .utility)

    private let minFrameIntervalSec: TimeInterval
    private let maxImageDimension: Int
    private let jpegQuality: CGFloat

    private var handle: UInt64 = 0
    private var callbackBoxPtr: UnsafeMutableRawPointer?
    private var isConnecting: Bool = false
    private var isCancelled: Bool = false
    private var pausedStorage: Bool = false
    private var encodingInFlight: Bool = false
    private var lastFrameEmitUptime: TimeInterval = 0
    private var lastErrorMessage: String = ""

    private var onFrameCallback: (@Sendable (_ width: UInt16, _ height: UInt16, _ jpegData: Data) -> Void)?
    private var onDisconnectedCallback: (@Sendable (_ reason: String) -> Void)?

    public init(
        minFrameIntervalSec: TimeInterval = MacLoopbackRfbBridge.defaultMinFrameIntervalSec,
        maxImageDimension: Int = MacLoopbackRfbBridge.defaultMaxImageDimension,
        jpegQuality: CGFloat = MacLoopbackRfbBridge.defaultJpegQuality
    ) {
        self.minFrameIntervalSec = max(0.125, min(0.25, minFrameIntervalSec)) // strictly 4-8 fps
        self.maxImageDimension = max(320, min(1280, maxImageDimension))
        self.jpegQuality = max(0.5, min(0.92, jpegQuality))
    }

    deinit {
        disconnect()
    }

    public var isConnected: Bool {
        lock.withLock { handle != 0 && !isCancelled }
    }

    public var isPaused: Bool {
        lock.withLock { pausedStorage }
    }

    public func connect(
        username: String,
        password: String,
        onFrame: @escaping @Sendable (_ width: UInt16, _ height: UInt16, _ jpegData: Data) -> Void,
        onDisconnected: @escaping @Sendable (_ reason: String) -> Void,
        completion: @escaping @Sendable (_ result: Result<Void, MacLoopbackRfbError>) -> Void
    ) {
        let alreadyDialing: Bool = lock.withLock {
            if isConnecting {
                return true
            }
            return false
        }
        if alreadyDialing {
            completion(.failure(.alreadyConnecting))
            return
        }

        // Disconnect any previous session cleanly before establishing a fresh loopback RFB link.
        disconnect()

        lock.withLock {
            isConnecting = true
            isCancelled = false
            pausedStorage = false
            encodingInFlight = false
            lastFrameEmitUptime = 0
            lastErrorMessage = ""
            onFrameCallback = onFrame
            onDisconnectedCallback = onDisconnected
        }

        let endpoint = Self.loopbackEndpoint
        dialQueue.async { [weak self] in
            guard let self else {
                completion(.failure(.cancelled))
                return
            }

            let cancelledBeforeDial: Bool = self.lock.withLock {
                if self.isCancelled {
                    self.isConnecting = false
                    self.onFrameCallback = nil
                    self.onDisconnectedCallback = nil
                    return true
                }
                return false
            }
            if cancelledBeforeDial {
                completion(.failure(.cancelled))
                return
            }

            let box = CallbackBox(self)
            let boxPtr = Unmanaged.passRetained(box).toOpaque()
            let rawHandle: UInt64 = endpoint.withCString { epPtr in
                username.withCString { userPtr in
                    password.withCString { passPtr in
                        vela_rfb_connect(epPtr, userPtr, passPtr, macLoopbackRfbEventTrampoline, boxPtr)
                    }
                }
            }

            guard rawHandle != 0 else {
                let errMsg: String = self.lock.withLock {
                    self.isConnecting = false
                    self.onFrameCallback = nil
                    self.onDisconnectedCallback = nil
                    return self.lastErrorMessage
                }
                Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
                let classified = Self.classifyConnectError(errMsg)
                completion(.failure(classified))
                return
            }

            let cancelledDuringDial: Bool = self.lock.withLock {
                self.isConnecting = false
                if self.isCancelled {
                    self.onFrameCallback = nil
                    self.onDisconnectedCallback = nil
                    return true
                }
                self.handle = rawHandle
                self.callbackBoxPtr = boxPtr
                return false
            }

            if cancelledDuringDial {
                vela_rfb_disconnect(rawHandle)
                Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
                completion(.failure(.cancelled))
                return
            }

            completion(.success(()))
        }
    }

    @discardableResult
    public func typeUnlockPassword(_ password: String) -> Bool {
        guard !password.isEmpty else { return false }
        let h = lock.withLock { handle }
        guard h != 0 else { return false }
        return password.withCString { passPtr in
            vela_rfb_type_unlock_password(h, passPtr)
        }
    }

    @discardableResult
    public func sendPointer(xNorm: Float, yNorm: Float, buttonMask: UInt8) -> Bool {
        guard xNorm.isFinite, yNorm.isFinite else { return false }
        let h = lock.withLock { handle }
        guard h != 0 else { return false }
        let cx = max(0.0, min(1.0, xNorm))
        let cy = max(0.0, min(1.0, yNorm))
        return vela_rfb_send_pointer(h, cx, cy, buttonMask)
    }

    @discardableResult
    public func sendKey(keysym: UInt32, down: Bool) -> Bool {
        let h = lock.withLock { handle }
        guard h != 0 else { return false }
        return vela_rfb_send_key(h, keysym, down)
    }

    @discardableResult
    public func setPaused(_ paused: Bool) -> Bool {
        let h: UInt64 = lock.withLock {
            pausedStorage = paused
            return handle
        }
        guard h != 0 else { return false }
        return vela_rfb_set_paused(h, paused)
    }

    public func disconnect() {
        let (toClose, boxPtr): (UInt64, UnsafeMutableRawPointer?) = lock.withLock {
            isCancelled = true
            pausedStorage = false
            let h = handle
            let p = callbackBoxPtr
            handle = 0
            callbackBoxPtr = nil
            onFrameCallback = nil
            onDisconnectedCallback = nil
            return (h, p)
        }
        if toClose != 0 {
            vela_rfb_disconnect(toClose)
        }
        if let boxPtr {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
        }
    }

    // MARK: - Frame Encoding & Key/Button Helpers

    /// Encodes a tightly packed RGBA8 framebuffer into a compact JPEG (`<= maxDimension` on longest
    /// edge, quality ~0.78) suitable for `UniStreamKind::StillFrame (0x02)`.
    public static func encodeRgbaToJpeg(
        rgba: Data,
        width: Int,
        height: Int,
        maxDimension: Int = defaultMaxImageDimension,
        quality: CGFloat = defaultJpegQuality
    ) -> (width: UInt16, height: UInt16, data: Data)? {
        guard width > 0, height > 0 else { return nil }
        let bytesPerRow = width * 4
        let expectedBytes = bytesPerRow * height
        guard rgba.count >= expectedBytes else { return nil }
        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let provider = CGDataProvider(data: rgba as CFData) else {
            return nil
        }
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        guard let sourceImage = CGImage(
            width: width,
            height: height,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: bytesPerRow,
            space: colorSpace,
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        ) else {
            return nil
        }

        let targetImage: CGImage
        let outW: Int
        let outH: Int
        let longest = max(width, height)
        if longest > maxDimension && maxDimension > 0 {
            let scale = Double(maxDimension) / Double(longest)
            let scaledW = max(2, Int((Double(width) * scale).rounded()) & ~1)
            let scaledH = max(2, Int((Double(height) * scale).rounded()) & ~1)
            guard let ctx = CGContext(
                data: nil,
                width: scaledW,
                height: scaledH,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            ) else {
                return nil
            }
            ctx.interpolationQuality = .medium
            ctx.draw(sourceImage, in: CGRect(x: 0, y: 0, width: scaledW, height: scaledH))
            guard let scaled = ctx.makeImage() else { return nil }
            targetImage = scaled
            outW = scaledW
            outH = scaledH
        } else {
            targetImage = sourceImage
            outW = width
            outH = height
        }

        let outData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(outData, UTType.jpeg.identifier as CFString, 1, nil) else {
            return nil
        }
        let opts: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: quality,
        ]
        CGImageDestinationAddImage(dest, targetImage, opts as CFDictionary)
        guard CGImageDestinationFinalize(dest), outData.length > 0 else { return nil }
        return (
            width: UInt16(min(Int(UInt16.max), outW)),
            height: UInt16(min(Int(UInt16.max), outH)),
            data: outData as Data
        )
    }

    /// Maps macOS ANSI virtual keycode + modifier bitmask (`Shift=0x01, Ctrl=0x02, Alt=0x04, Cmd=0x08`)
    /// to an X11 keysym for RFB lock-screen keyboard input.
    public static func x11Keysym(forMacKeycode macKeycode: UInt16, modifiers: UInt32) -> UInt32? {
        let shifted = (modifiers & 0x01) != 0
        switch macKeycode {
        // Special keys
        case 36, 76: return 0xFF0D // Return / KP_Enter
        case 48: return 0xFF09 // Tab
        case 49: return 0x0020 // Space
        case 51: return 0xFF08 // BackSpace
        case 53: return 0xFF1B // Escape
        case 117: return 0xFFFF // Delete
        case 123: return 0xFF51 // Left
        case 124: return 0xFF53 // Right
        case 125: return 0xFF54 // Down
        case 126: return 0xFF52 // Up
        case 56: return 0xFFE1 // Shift_L
        case 60: return 0xFFE2 // Shift_R
        case 59: return 0xFFE3 // Control_L
        case 62: return 0xFFE4 // Control_R
        case 58: return 0xFFE9 // Alt_L
        case 61: return 0xFFEA // Alt_R
        case 55: return 0xFFE7 // Meta_L / Command_L
        case 54: return 0xFFE8 // Meta_R / Command_R
        // Letters
        case 0: return shifted ? 0x0041 : 0x0061 // A
        case 11: return shifted ? 0x0042 : 0x0062 // B
        case 8: return shifted ? 0x0043 : 0x0063 // C
        case 2: return shifted ? 0x0044 : 0x0064 // D
        case 14: return shifted ? 0x0045 : 0x0065 // E
        case 3: return shifted ? 0x0046 : 0x0066 // F
        case 5: return shifted ? 0x0047 : 0x0067 // G
        case 4: return shifted ? 0x0048 : 0x0068 // H
        case 34: return shifted ? 0x0049 : 0x0069 // I
        case 38: return shifted ? 0x004A : 0x006A // J
        case 40: return shifted ? 0x004B : 0x006B // K
        case 37: return shifted ? 0x004C : 0x006C // L
        case 46: return shifted ? 0x004D : 0x006D // M
        case 45: return shifted ? 0x004E : 0x006E // N
        case 31: return shifted ? 0x004F : 0x006F // O
        case 35: return shifted ? 0x0050 : 0x0070 // P
        case 12: return shifted ? 0x0051 : 0x0071 // Q
        case 15: return shifted ? 0x0052 : 0x0072 // R
        case 1: return shifted ? 0x0053 : 0x0073 // S
        case 17: return shifted ? 0x0054 : 0x0074 // T
        case 32: return shifted ? 0x0055 : 0x0075 // U
        case 9: return shifted ? 0x0056 : 0x0076 // V
        case 13: return shifted ? 0x0057 : 0x0077 // W
        case 7: return shifted ? 0x0058 : 0x0078 // X
        case 16: return shifted ? 0x0059 : 0x0079 // Y
        case 6: return shifted ? 0x005A : 0x007A // Z
        // Digits + shifted US symbols
        case 29: return shifted ? 0x0029 : 0x0030 // 0 / )
        case 18: return shifted ? 0x0021 : 0x0031 // 1 / !
        case 19: return shifted ? 0x0040 : 0x0032 // 2 / @
        case 20: return shifted ? 0x0023 : 0x0033 // 3 / #
        case 21: return shifted ? 0x0024 : 0x0034 // 4 / $
        case 23: return shifted ? 0x0025 : 0x0035 // 5 / %
        case 22: return shifted ? 0x005E : 0x0036 // 6 / ^
        case 26: return shifted ? 0x0026 : 0x0037 // 7 / &
        case 28: return shifted ? 0x002A : 0x0038 // 8 / *
        case 25: return shifted ? 0x0028 : 0x0039 // 9 / (
        // Punctuation
        case 27: return shifted ? 0x005F : 0x002D // - / _
        case 24: return shifted ? 0x002B : 0x003D // = / +
        case 33: return shifted ? 0x007B : 0x005B // [ / {
        case 30: return shifted ? 0x007D : 0x005D // ] / }
        case 42: return shifted ? 0x007C : 0x005C // \ / |
        case 41: return shifted ? 0x003A : 0x003B // ; / :
        case 39: return shifted ? 0x0022 : 0x0027 // ' / "
        case 43: return shifted ? 0x003C : 0x002C // , / <
        case 47: return shifted ? 0x003E : 0x002E // . / >
        case 44: return shifted ? 0x003F : 0x002F // / / ?
        case 50: return shifted ? 0x007E : 0x0060 // ` / ~
        default:
            return nil
        }
    }

    internal static func classifyConnectError(_ rawMessage: String) -> MacLoopbackRfbError {
        let lower = rawMessage.lowercased()
        if lower.contains("auth") || lower.contains("password") || lower.contains("credential") || lower.contains("rejected") || lower.contains("denied") {
            return .authFailed(rawMessage)
        }
        return .connectionFailed(rawMessage)
    }

    fileprivate func handleRawRfbEvent(
        kind: UInt32,
        width: UInt16,
        height: UInt16,
        data: UnsafePointer<UInt8>?,
        len: Int
    ) {
        switch kind {
        case UInt32(VELA_RFB_EVENT_CONNECTED):
            VelaDiagnosticLog.log("rfb", "Loopback RFB connected framebuffer=\(width)x\(height)")

        case UInt32(VELA_RFB_EVENT_FRAME_RGBA):
            guard let data, len > 0, width > 0, height > 0 else { return }
            let now = ProcessInfo.processInfo.systemUptime
            let frameHandler: (@Sendable (UInt16, UInt16, Data) -> Void)? = lock.withLock {
                guard !isCancelled, !pausedStorage, !encodingInFlight else { return nil }
                if lastFrameEmitUptime > 0 && (now - lastFrameEmitUptime) < minFrameIntervalSec {
                    return nil
                }
                guard let cb = onFrameCallback else { return nil }
                encodingInFlight = true
                lastFrameEmitUptime = now
                return cb
            }
            guard let frameHandler else { return }
            let rgbaCopy = Data(bytes: data, count: len)
            let w = Int(width)
            let h = Int(height)
            let maxDim = self.maxImageDimension
            let quality = self.jpegQuality
            encodeQueue.async { [weak self] in
                defer {
                    self?.lock.withLock {
                        self?.encodingInFlight = false
                    }
                }
                guard let self, self.isConnected, !self.isPaused else { return }
                guard let encoded = Self.encodeRgbaToJpeg(
                    rgba: rgbaCopy,
                    width: w,
                    height: h,
                    maxDimension: maxDim,
                    quality: quality
                ) else { return }
                frameHandler(encoded.width, encoded.height, encoded.data)
            }

        case UInt32(VELA_RFB_EVENT_DISCONNECTED):
            let reason = (data != nil && len > 0)
                ? (String(bytes: UnsafeBufferPointer(start: data, count: len), encoding: .utf8) ?? "")
                : ""
            let cb: (@Sendable (String) -> Void)? = lock.withLock {
                let handler = onDisconnectedCallback
                return isCancelled ? nil : handler
            }
            VelaDiagnosticLog.log("rfb", "Loopback RFB disconnected reason=\(reason)")
            cb?(reason)

        case UInt32(VELA_RFB_EVENT_ERROR):
            let msg = (data != nil && len > 0)
                ? (String(bytes: UnsafeBufferPointer(start: data, count: len), encoding: .utf8) ?? "")
                : ""
            lock.withLock {
                lastErrorMessage = msg
            }
            VelaDiagnosticLog.log("rfb", level: "WARN", "Loopback RFB error: \(msg)")

        default:
            break
        }
    }
}

private func macLoopbackRfbEventTrampoline(
    userCtx: UnsafeMutableRawPointer?,
    eventKind: UInt32,
    width: UInt16,
    height: UInt16,
    data: UnsafePointer<UInt8>?,
    dataLen: Int
) {
    guard let userCtx else { return }
    let box = Unmanaged<MacLoopbackRfbBridge.CallbackBox>.fromOpaque(userCtx).takeUnretainedValue()
    guard let bridge = box.owner else { return }
    bridge.handleRawRfbEvent(kind: eventKind, width: width, height: height, data: data, len: dataLen)
}
