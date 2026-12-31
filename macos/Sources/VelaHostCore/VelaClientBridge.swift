import CVelaCore
import Foundation

/// Value-type header for zero-copy borrowed video frames delivered via
/// `vela_client_set_video_split_callback` (1-copy direct into `CMBlockBuffer`).
public struct VelaBorrowedVideoFrameHeader: Sendable, Equatable {
    public let gopId: UInt32
    public let frameId: UInt32
    public let ptsUs: UInt64
    public let width: UInt16
    public let height: UInt16
    public let codec: VelaVideoCodec
    public let flags: UInt8

    public var isKeyframe: Bool { (flags & 0x01) != 0 }
    public var isDisposable: Bool { (flags & 0x02) != 0 }
    public var isTenBit: Bool { (flags & 0x04) != 0 }
    public var isChroma444: Bool { (flags & 0x08) != 0 }

    public init(
        gopId: UInt32,
        frameId: UInt32,
        ptsUs: UInt64,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        flags: UInt8
    ) {
        self.gopId = gopId
        self.frameId = frameId
        self.ptsUs = ptsUs
        self.width = width
        self.height = height
        self.codec = codec
        self.flags = flags
    }
}

/// Decoded binary video frame from `VELA_CLIENT_EVENT_VIDEO_FRAME`
/// (`22-byte big-endian VideoFrameHeader + Annex-B H.264/HEVC bitstream`).
public struct VelaDecodedVideoFrame: Sendable, Equatable {
    public static let headerLength: Int = 22

    public let gopId: UInt32
    public let frameId: UInt32
    public let ptsUs: UInt64
    public let width: UInt16
    public let height: UInt16
    public let codec: VelaVideoCodec
    public let flags: UInt8
    public let annexB: Data

    public var isKeyframe: Bool { (flags & 0x01) != 0 }
    public var isDisposable: Bool { (flags & 0x02) != 0 }
    public var isTenBit: Bool { (flags & 0x04) != 0 }
    public var isChroma444: Bool { (flags & 0x08) != 0 }

    public static func decode(_ data: Data) -> VelaDecodedVideoFrame? {
        guard data.count >= headerLength else { return nil }
        return data.withUnsafeBytes { raw -> VelaDecodedVideoFrame? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            let gopId = (UInt32(base[0]) << 24) | (UInt32(base[1]) << 16) | (UInt32(base[2]) << 8) | UInt32(base[3])
            let frameId = (UInt32(base[4]) << 24) | (UInt32(base[5]) << 16) | (UInt32(base[6]) << 8) | UInt32(base[7])
            var ptsUs: UInt64 = 0
            for i in 8..<16 {
                ptsUs = (ptsUs << 8) | UInt64(base[i])
            }
            let width = (UInt16(base[16]) << 8) | UInt16(base[17])
            let height = (UInt16(base[18]) << 8) | UInt16(base[19])
            let codecRaw = base[20]
            let codec: VelaVideoCodec
            switch codecRaw {
            case 1: codec = .h264
            case 2: codec = .hevc
            default: return nil
            }
            let flags = base[21]
            let annexB = data.count > headerLength
                ? Data(bytes: base.advanced(by: headerLength), count: data.count - headerLength)
                : Data()
            return VelaDecodedVideoFrame(
                gopId: gopId,
                frameId: frameId,
                ptsUs: ptsUs,
                width: width,
                height: height,
                codec: codec,
                flags: flags,
                annexB: annexB
            )
        }
    }
}

/// Decoded crisp still overlay frame from `VELA_CLIENT_EVENT_STILL_FRAME`
/// (`13-byte big-endian StillFrameHeader + WebP/PNG/JPEG bytes`).
public struct VelaDecodedStillFrame: Sendable, Equatable {
    public static let headerLength: Int = 13

    public let gopId: UInt32
    public let frameId: UInt32
    public let width: UInt16
    public let height: UInt16
    public let format: UInt8
    public let payload: Data

    public static func decode(_ data: Data) -> VelaDecodedStillFrame? {
        guard data.count >= headerLength else { return nil }
        return data.withUnsafeBytes { raw -> VelaDecodedStillFrame? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            let gopId = (UInt32(base[0]) << 24) | (UInt32(base[1]) << 16) | (UInt32(base[2]) << 8) | UInt32(base[3])
            let frameId = (UInt32(base[4]) << 24) | (UInt32(base[5]) << 16) | (UInt32(base[6]) << 8) | UInt32(base[7])
            let width = (UInt16(base[8]) << 8) | UInt16(base[9])
            let height = (UInt16(base[10]) << 8) | UInt16(base[11])
            let format = base[12]
            let payload = data.count > headerLength
                ? Data(bytes: base.advanced(by: headerLength), count: data.count - headerLength)
                : Data()
            return VelaDecodedStillFrame(
                gopId: gopId,
                frameId: frameId,
                width: width,
                height: height,
                format: format,
                payload: payload
            )
        }
    }
}

/// Decoded remote cursor update from `VELA_CLIENT_EVENT_CURSOR_UPDATE`
/// (`30-byte big-endian CursorUpdateHeader + optional PNG bytes`).
public struct VelaDecodedCursorUpdate: Sendable, Equatable {
    public static let headerLength: Int = 30
    public static let metaMagicMask: UInt32 = 0xFF00_0000
    public static let metaMagicValue: UInt32 = 0xAC00_0000
    public static let metaFlagHasInputEcho: UInt8 = 0x01
    public static let metaFlagInBounds: UInt8 = 0x02

    public let visible: Bool
    public let inBounds: Bool
    public let hasImage: Bool
    public let hotX: UInt16
    public let hotY: UInt16
    public let width: UInt16
    public let height: UInt16
    public let xNorm: Float
    public let yNorm: Float
    public let shapeHash: UInt64
    public let inputEchoSeq: UInt16
    public let pngData: Data

    public static func decode(_ data: Data) -> VelaDecodedCursorUpdate? {
        guard data.count >= headerLength else { return nil }
        return data.withUnsafeBytes { raw -> VelaDecodedCursorUpdate? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            let visible = base[0] != 0
            let hasImage = base[1] != 0
            let hotX = (UInt16(base[2]) << 8) | UInt16(base[3])
            let hotY = (UInt16(base[4]) << 8) | UInt16(base[5])
            let width = (UInt16(base[6]) << 8) | UInt16(base[7])
            let height = (UInt16(base[8]) << 8) | UInt16(base[9])
            let xBits = (UInt32(base[10]) << 24) | (UInt32(base[11]) << 16) | (UInt32(base[12]) << 8) | UInt32(base[13])
            let yBits = (UInt32(base[14]) << 24) | (UInt32(base[15]) << 16) | (UInt32(base[16]) << 8) | UInt32(base[17])
            var shapeHash: UInt64 = 0
            for i in 18..<26 {
                shapeHash = (shapeHash << 8) | UInt64(base[i])
            }
            let rawWord = (UInt32(base[26]) << 24) | (UInt32(base[27]) << 16) | (UInt32(base[28]) << 8) | UInt32(base[29])
            let available = data.count - headerLength
            let pngBytes: Data
            let inBounds: Bool
            let inputEchoSeq: UInt16
            if hasImage {
                if rawWord > 0 && Int(rawWord) <= available {
                    pngBytes = Data(bytes: base.advanced(by: headerLength), count: Int(rawWord))
                } else {
                    pngBytes = Data()
                }
                inBounds = visible
                inputEchoSeq = 0
            } else {
                pngBytes = Data()
                if (rawWord & metaMagicMask) == metaMagicValue {
                    let flags = UInt8((rawWord >> 16) & 0xFF)
                    inBounds = visible || (flags & metaFlagInBounds) != 0
                    inputEchoSeq = (flags & metaFlagHasInputEcho) != 0 ? UInt16(rawWord & 0xFFFF) : 0
                } else {
                    inBounds = visible
                    inputEchoSeq = 0
                }
            }
            return VelaDecodedCursorUpdate(
                visible: visible,
                inBounds: inBounds,
                hasImage: hasImage && !pngBytes.isEmpty,
                hotX: hotX,
                hotY: hotY,
                width: width,
                height: height,
                xNorm: Float(bitPattern: xBits),
                yNorm: Float(bitPattern: yBits),
                shapeHash: shapeHash,
                inputEchoSeq: inputEchoSeq,
                pngData: pngBytes
            )
        }
    }
}

/// Confirmed skipped disposable (non-reference) frame ID pair delivered via
/// `VELA_CLIENT_EVENT_DISPOSABLE_SKIPPED` (packed big-endian `(gop_id: UInt32 BE, frame_id: UInt32 BE)`).
public struct VelaSkippedDisposableFrame: Sendable, Equatable {
    public let gopId: UInt32
    public let frameId: UInt32

    public init(gopId: UInt32, frameId: UInt32) {
        self.gopId = gopId
        self.frameId = frameId
    }

    public static func decodePacked(_ data: Data) -> [VelaSkippedDisposableFrame] {
        let pairCount = data.count / 8
        guard pairCount > 0 else { return [] }
        var result: [VelaSkippedDisposableFrame] = []
        result.reserveCapacity(pairCount)
        data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            for idx in 0..<pairCount {
                let off = idx * 8
                let gopId = (UInt32(base[off]) << 24)
                    | (UInt32(base[off + 1]) << 16)
                    | (UInt32(base[off + 2]) << 8)
                    | UInt32(base[off + 3])
                let frameId = (UInt32(base[off + 4]) << 24)
                    | (UInt32(base[off + 5]) << 16)
                    | (UInt32(base[off + 6]) << 8)
                    | UInt32(base[off + 7])
                result.append(VelaSkippedDisposableFrame(gopId: gopId, frameId: frameId))
            }
        }
        return result
    }
}

/// High-level typed events emitted by `VelaClientBridge`.
public enum VelaClientEvent: Sendable {
    case connected(remote: String, fingerprint: String)
    case disconnected(reason: String)
    case controlJSON(Data)
    case videoFrame(VelaDecodedVideoFrame)
    case stillFrame(VelaDecodedStillFrame)
    case audioFrame(VelaDecodedAudioFrame)
    case cursorUpdate(Data)
    case binaryAsset(Data)
    case fileReceived(transferId: UInt64, path: String, sizeBytes: UInt64, sha256Hex: String)
    case disposableFramesSkipped([VelaSkippedDisposableFrame])
}

/// Clean, zero-AppKit Swift 6 client wrapper over `core/vela-ffi`'s HandleTable-backed Desktop/iPadOS
/// Client Mode C-ABI (`vela_client_connect` / `vela_client_disconnect` / `vela_client_send_*`).
/// Safe across concurrent calls and `deinit`, and directly reusable on macOS, iPadOS, and iOS.
public final class VelaClientBridge: @unchecked Sendable {
    fileprivate final class CallbackBox: @unchecked Sendable {
        weak var owner: VelaClientBridge?
        init(_ owner: VelaClientBridge) { self.owner = owner }
    }

    private let handleLock = NSLock()
    private var handle: OpaquePointer?
    private var callbackBoxPtr: UnsafeMutableRawPointer?
    private var closed: Bool = false
    private var isDialing: Bool = false
    private var pendingPreCommitEvents: [VelaClientEvent] = []
    private var permanentlyCancelled: Bool = false
    private let onEvent: @Sendable (VelaClientEvent) -> Void
    private let onBorrowedVideoFrame: (@Sendable (VelaBorrowedVideoFrameHeader, UnsafeBufferPointer<UInt8>) -> Void)?

    public init(
        onEvent: @escaping @Sendable (VelaClientEvent) -> Void,
        onBorrowedVideoFrame: (@Sendable (VelaBorrowedVideoFrameHeader, UnsafeBufferPointer<UInt8>) -> Void)? = nil
    ) {
        self.onEvent = onEvent
        self.onBorrowedVideoFrame = onBorrowedVideoFrame
    }

    deinit {
        disconnect()
    }

    public var isConnected: Bool {
        handleLock.withLock { handle != nil }
    }

    /// Configures the persistent directory for client Ed25519 mTLS & P2P identities.
    /// Passing `nil` or empty string switches to an ephemeral identity.
    @discardableResult
    public static func setIdentityDirectory(_ directoryPath: String?) -> Bool {
        guard let dir = directoryPath, !dir.isEmpty else {
            return vela_client_set_identity_dir(nil)
        }
        return dir.withCString { vela_client_set_identity_dir($0) }
    }

    /// Returns the active client Ed25519 TLS certificate SHA-256 hex fingerprint (64 hex chars).
    public static func clientFingerprint() -> String {
        var buf = [CChar](repeating: 0, count: 128)
        let n = vela_client_fingerprint(&buf, buf.count)
        guard n > 0 else { return "" }
        return String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }

    public var isCancelled: Bool {
        handleLock.withLock { permanentlyCancelled }
    }

    /// Permanently cancels this bridge instance so any not-yet-started or in-flight `connect()`
    /// immediately aborts without dialing or holding open sockets.
    public func cancel() {
        handleLock.withLock {
            permanentlyCancelled = true
        }
        disconnect()
    }

    /// Connects to a Vela Host via candidate `"ip:port"` list and/or `iroh` P2P EndpointId.
    /// Returns `true` when the QUIC connection + TLS handshake succeeded and callbacks are armed.
    @discardableResult
    public func connect(
        candidatesCSV: String?,
        pinnedFingerprintHex: String? = nil,
        p2pEndpointId: String? = nil
    ) -> Bool {
        if handleLock.withLock({ permanentlyCancelled }) {
            return false
        }
        disconnect()
        let abortedBeforeDial: Bool = handleLock.withLock {
            if permanentlyCancelled {
                return true
            }
            closed = false
            isDialing = true
            pendingPreCommitEvents.removeAll()
            return false
        }
        if abortedBeforeDial {
            return false
        }

        let box = CallbackBox(self)
        let boxPtr = Unmanaged.passRetained(box).toOpaque()
        let rawHandle: OpaquePointer? = withOptionalCString(candidatesCSV) { candPtr in
            withOptionalCString(pinnedFingerprintHex) { fpPtr in
                withOptionalCString(p2pEndpointId) { p2pPtr in
                    vela_client_connect(candPtr, fpPtr, p2pPtr, velaClientEventTrampoline, boxPtr)
                }
            }
        }
        guard let rawHandle else {
            let failure: VelaClientEvent? = handleLock.withLock {
                defer {
                    closed = true
                    isDialing = false
                    pendingPreCommitEvents.removeAll()
                }
                guard !closed, !permanentlyCancelled else { return nil }
                // Rust can report a dial failure synchronously before returning a nil handle.
                for case let .disconnected(reason) in pendingPreCommitEvents {
                    return .disconnected(reason: reason)
                }
                return .disconnected(reason: "")
            }
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            if let failure { onEvent(failure) }
            return false
        }
        let cancelledDuringDial: Bool = handleLock.withLock {
            if closed || permanentlyCancelled {
                isDialing = false
                pendingPreCommitEvents.removeAll()
                return true
            }
            handle = rawHandle
            callbackBoxPtr = boxPtr
            return false
        }
        if cancelledDuringDial {
            vela_client_disconnect(rawHandle)
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            return false
        }
        if onBorrowedVideoFrame != nil {
            _ = vela_client_set_video_split_callback(rawHandle, velaClientVideoSplitTrampoline, boxPtr)
        }
        flushPreCommitEvents(expectedHandle: rawHandle)
        return true
    }

    /// Disconnects and drains all in-flight C callbacks cleanly; safe to call multiple times.
    public func disconnect() {
        let (toClose, toRelease): (OpaquePointer?, UnsafeMutableRawPointer?) = handleLock.withLock {
            closed = true
            isDialing = false
            pendingPreCommitEvents.removeAll()
            let h = handle
            let p = callbackBoxPtr
            handle = nil
            callbackBoxPtr = nil
            return (h, p)
        }
        if let toClose {
            vela_client_disconnect(toClose)
        }
        if let toRelease {
            Unmanaged<CallbackBox>.fromOpaque(toRelease).release()
        }
    }

    /// Enqueues a JSON-encoded `ControlMessage` onto the client's ordered FIFO control pump.
    @discardableResult
    public func sendControlJSON(_ jsonData: Data) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return jsonData.withUnsafeBytes { raw in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return false }
            return vela_client_send_control_json(h, base, raw.count)
        }
    }

    /// Enqueues a high-rate binary `FastInputPacket` (`PointerMove`, `PointerDelta`, `Scroll`, `Stylus`).
    @discardableResult
    public func sendFastInput(
        op: VelaFastInputOp,
        flags: UInt8 = 0,
        a: Float = 0,
        b: Float = 0,
        c: Float = 0,
        d: Float = 0
    ) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return vela_client_send_fast_input(h, op.rawValue, flags, a, b, c, d)
    }

    /// Enqueues a full 24-byte binary `FastInputPacket` preserving `aux` and `f4`
    /// (required for `GamepadState` button bitmasks and packed dual analog triggers).
    @discardableResult
    public func sendFastInputEx(
        op: VelaFastInputOp,
        flags: UInt8 = 0,
        aux: UInt16 = 0,
        f0: Float = 0,
        f1: Float = 0,
        f2: Float = 0,
        f3: Float = 0,
        f4: Float = 0
    ) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return vela_client_send_fast_input_ex(h, op.rawValue, flags, aux, f0, f1, f2, f3, f4)
    }

    /// Enqueues a canonical `GamepadState` binary `FastInputPacket` (`op = 5`).
    @discardableResult
    public func sendGamepadState(_ snapshot: VelaGamepadSnapshot, reliableEdge: Bool) -> Bool {
        let clean = snapshot.sanitized()
        return sendFastInputEx(
            op: .gamepadState,
            flags: clean.fastInputFlags(reliableEdge: reliableEdge),
            aux: clean.buttons,
            f0: clean.lx,
            f1: clean.ly,
            f2: clean.rx,
            f3: clean.ry,
            f4: clean.packTriggers()
        )
    }

    /// Enqueues a Client -> Host virtual-microphone Opus audio frame (`0x08`).
    @discardableResult
    public func sendClientAudio(
        seq: UInt32,
        ptsUs: UInt64,
        sampleRate: UInt32 = 48_000,
        channels: UInt8 = 1,
        payload: Data
    ) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return payload.withUnsafeBytes { raw in
            let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self)
            return vela_client_send_client_audio(h, seq, ptsUs, sampleRate, channels, base, raw.count)
        }
    }

    /// Enqueues a Client -> Host low-priority binary asset (`0x07`).
    @discardableResult
    public func sendBinaryAsset(
        assetKind: UInt8,
        assetId: UInt64,
        flags: UInt16 = 0,
        payload: Data
    ) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return payload.withUnsafeBytes { raw in
            let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self)
            return vela_client_send_binary_asset(h, assetKind, assetId, flags, base, raw.count)
        }
    }

    /// Configures the local staging directory where incoming client-mode file streams are written.
    @discardableResult
    public func setFileDownloadDir(_ directoryPath: String) -> Bool {
        guard !directoryPath.isEmpty, let h = handleLock.withLock({ handle }) else { return false }
        return directoryPath.withCString { vela_client_set_file_download_dir(h, $0) }
    }

    /// Explicitly authorizes an incoming `FileOffer` transfer ID and maximum byte limit
    /// before the remote peer opens its QUIC `BIDI_STREAM_FILE_TRANSFER` stream.
    @discardableResult
    public func authorizeFileTransfer(transferId: UInt64, maxSizeBytes: UInt64) -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return vela_client_authorize_file_transfer(h, transferId, maxSizeBytes)
    }

    /// Streams a local file to the connected remote Host over QUIC `BIDI_STREAM_FILE_TRANSFER` (`0x04`).
    @discardableResult
    public func sendFile(transferId: UInt64, filePath: String) -> Bool {
        guard !filePath.isEmpty, let h = handleLock.withLock({ handle }) else { return false }
        return filePath.withCString { vela_client_send_file(h, transferId, $0) }
    }

    /// Rebinds the underlying UDP socket / notifies `iroh` on Wi-Fi <-> Ethernet / 5G roaming.
    @discardableResult
    public func rebindNetwork() -> Bool {
        guard let h = handleLock.withLock({ handle }) else { return false }
        return vela_client_rebind_network(h)
    }

    private static func decodeEvent(kind: UInt32, data: Data) -> VelaClientEvent? {
        switch kind {
        case UInt32(VELA_CLIENT_EVENT_CONNECTED):
            var remote = ""
            var fp = ""
            if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                remote = (obj["remote"] as? String) ?? ""
                fp = (obj["fingerprint"] as? String) ?? ""
            }
            return .connected(remote: remote, fingerprint: fp)

        case UInt32(VELA_CLIENT_EVENT_DISCONNECTED):
            let reason = String(data: data, encoding: .utf8) ?? ""
            return .disconnected(reason: reason)

        case UInt32(VELA_CLIENT_EVENT_CONTROL_JSON):
            return .controlJSON(data)

        case UInt32(VELA_CLIENT_EVENT_VIDEO_FRAME):
            return VelaDecodedVideoFrame.decode(data).map { .videoFrame($0) }

        case UInt32(VELA_CLIENT_EVENT_STILL_FRAME):
            return VelaDecodedStillFrame.decode(data).map { .stillFrame($0) }

        case UInt32(VELA_CLIENT_EVENT_AUDIO_FRAME):
            return VelaDecodedAudioFrame.decode(data).map { .audioFrame($0) }

        case UInt32(VELA_CLIENT_EVENT_CURSOR_UPDATE):
            return .cursorUpdate(data)

        case UInt32(VELA_CLIENT_EVENT_BINARY_ASSET):
            return .binaryAsset(data)

        case UInt32(VELA_CLIENT_EVENT_FILE_RECEIVED):
            guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let transferId = (obj["transfer_id"] as? NSNumber)?.uint64Value,
                  let path = obj["path"] as? String,
                  !path.isEmpty
            else { return nil }
            let sizeBytes = (obj["size_bytes"] as? NSNumber)?.uint64Value ?? 0
            let sha256Hex = (obj["sha256_hex"] as? String) ?? ""
            return .fileReceived(
                transferId: transferId,
                path: path,
                sizeBytes: sizeBytes,
                sha256Hex: sha256Hex
            )

        case UInt32(VELA_CLIENT_EVENT_DISPOSABLE_SKIPPED):
            let skipped = VelaSkippedDisposableFrame.decodePacked(data)
            guard !skipped.isEmpty else { return nil }
            return .disposableFramesSkipped(skipped)

        default:
            return nil
        }
    }

    /// Drains all events buffered while `isDialing == true` strictly in order (`.connected` first),
    /// keeping `isDialing = true` until `pendingPreCommitEvents` is atomically empty under `handleLock`
    /// so concurrent Tokio callbacks can never overtake `.connected` or be dropped mid-drain.
    private func flushPreCommitEvents(expectedHandle: OpaquePointer?) {
        while true {
            let nextEvent: VelaClientEvent? = handleLock.withLock {
                if closed || permanentlyCancelled || (expectedHandle != nil && handle != expectedHandle) {
                    isDialing = false
                    pendingPreCommitEvents.removeAll()
                    return nil
                }
                if let connectedIdx = pendingPreCommitEvents.firstIndex(where: {
                    if case .connected = $0 { return true }
                    return false
                }) {
                    return pendingPreCommitEvents.remove(at: connectedIdx)
                }
                if !pendingPreCommitEvents.isEmpty {
                    return pendingPreCommitEvents.removeFirst()
                }
                isDialing = false
                return nil
            }
            guard let ev = nextEvent else { break }
            if case let .videoFrame(frame) = ev, let borrowedHandler = onBorrowedVideoFrame {
                let hdr = VelaBorrowedVideoFrameHeader(
                    gopId: frame.gopId,
                    frameId: frame.frameId,
                    ptsUs: frame.ptsUs,
                    width: frame.width,
                    height: frame.height,
                    codec: frame.codec,
                    flags: frame.flags
                )
                frame.annexB.withUnsafeBytes { raw in
                    let buf = raw.bindMemory(to: UInt8.self)
                    borrowedHandler(hdr, buf)
                }
            } else {
                onEvent(ev)
            }
        }
    }

    fileprivate func dispatchBorrowedVideoFrame(
        header: VelaBorrowedVideoFrameHeader,
        payload: UnsafeBufferPointer<UInt8>
    ) {
        guard let borrowedHandler = onBorrowedVideoFrame else { return }
        let shouldEmitNow: Bool = handleLock.withLock {
            if closed || permanentlyCancelled {
                return false
            }
            if isDialing {
                let copy = payload.baseAddress != nil && !payload.isEmpty
                    ? Data(bytes: payload.baseAddress!, count: payload.count)
                    : Data()
                let frame = VelaDecodedVideoFrame(
                    gopId: header.gopId,
                    frameId: header.frameId,
                    ptsUs: header.ptsUs,
                    width: header.width,
                    height: header.height,
                    codec: header.codec,
                    flags: header.flags,
                    annexB: copy
                )
                pendingPreCommitEvents.append(.videoFrame(frame))
                return false
            }
            return true
        }
        guard shouldEmitNow else { return }
        borrowedHandler(header, payload)
    }

    fileprivate func dispatchEvent(kind: UInt32, data: Data) {
        guard let event = Self.decodeEvent(kind: kind, data: data) else { return }
        let shouldEmitNow: Bool = handleLock.withLock {
            if closed || permanentlyCancelled {
                return false
            }
            if isDialing {
                pendingPreCommitEvents.append(event)
                return false
            }
            return true
        }
        guard shouldEmitNow else { return }
        onEvent(event)
    }

    // MARK: - Internal Test Hooks

    internal func testBeginDialing() {
        handleLock.withLock {
            closed = false
            isDialing = true
            pendingPreCommitEvents.removeAll()
        }
    }

    internal func testDispatchRawEvent(kind: UInt32, data: Data) {
        dispatchEvent(kind: kind, data: data)
    }

    internal func testCompleteDialingCommit() -> Bool {
        let cancelled: Bool = handleLock.withLock {
            if closed || permanentlyCancelled {
                isDialing = false
                pendingPreCommitEvents.removeAll()
                return true
            }
            return false
        }
        guard !cancelled else { return false }
        flushPreCommitEvents(expectedHandle: nil)
        return true
    }
}

private func withOptionalCString<R>(_ value: String?, _ body: (UnsafePointer<CChar>?) -> R) -> R {
    guard let value, !value.isEmpty else {
        return body(nil)
    }
    return value.withCString { body($0) }
}

private func velaClientEventTrampoline(
    userdata: UnsafeMutableRawPointer?,
    eventKind: UInt32,
    data: UnsafePointer<UInt8>?,
    len: Int
) {
    guard let userdata else { return }
    let box = Unmanaged<VelaClientBridge.CallbackBox>.fromOpaque(userdata).takeUnretainedValue()
    guard let client = box.owner else { return }
    if eventKind == UInt32(VELA_CLIENT_EVENT_VIDEO_FRAME),
       let base = data,
       len >= VelaDecodedVideoFrame.headerLength,
       client.hasBorrowedVideoHandler {
        let gopId = (UInt32(base[0]) << 24) | (UInt32(base[1]) << 16) | (UInt32(base[2]) << 8) | UInt32(base[3])
        let frameId = (UInt32(base[4]) << 24) | (UInt32(base[5]) << 16) | (UInt32(base[6]) << 8) | UInt32(base[7])
        var ptsUs: UInt64 = 0
        for i in 8..<16 {
            ptsUs = (ptsUs << 8) | UInt64(base[i])
        }
        let width = (UInt16(base[16]) << 8) | UInt16(base[17])
        let height = (UInt16(base[18]) << 8) | UInt16(base[19])
        let codec: VelaVideoCodec
        switch base[20] {
        case 1: codec = .h264
        case 2: codec = .hevc
        default: return
        }
        let flags = base[21]
        let hdr = VelaBorrowedVideoFrameHeader(
            gopId: gopId,
            frameId: frameId,
            ptsUs: ptsUs,
            width: width,
            height: height,
            codec: codec,
            flags: flags
        )
        let payloadCount = len - VelaDecodedVideoFrame.headerLength
        let slice = payloadCount > 0
            ? UnsafeBufferPointer(start: base.advanced(by: VelaDecodedVideoFrame.headerLength), count: payloadCount)
            : UnsafeBufferPointer<UInt8>(start: nil, count: 0)
        client.dispatchBorrowedVideoFrame(header: hdr, payload: slice)
        return
    }
    let payload = (data != nil && len > 0) ? Data(bytes: data!, count: len) : Data()
    client.dispatchEvent(kind: eventKind, data: payload)
}

private func velaClientVideoSplitTrampoline(
    userdata: UnsafeMutableRawPointer?,
    gopId: UInt32,
    frameId: UInt32,
    ptsUs: UInt64,
    width: UInt16,
    height: UInt16,
    codecRaw: UInt8,
    flags: UInt8,
    payload: UnsafePointer<UInt8>?,
    payloadLen: Int
) {
    guard let userdata else { return }
    let box = Unmanaged<VelaClientBridge.CallbackBox>.fromOpaque(userdata).takeUnretainedValue()
    guard let client = box.owner else { return }
    let codec: VelaVideoCodec
    switch codecRaw {
    case 1: codec = .h264
    case 2: codec = .hevc
    default: return
    }
    let hdr = VelaBorrowedVideoFrameHeader(
        gopId: gopId,
        frameId: frameId,
        ptsUs: ptsUs,
        width: width,
        height: height,
        codec: codec,
        flags: flags
    )
    let slice = (payload != nil && payloadLen > 0)
        ? UnsafeBufferPointer(start: payload, count: payloadLen)
        : UnsafeBufferPointer<UInt8>(start: nil, count: 0)
    client.dispatchBorrowedVideoFrame(header: hdr, payload: slice)
}

private extension VelaClientBridge {
    var hasBorrowedVideoHandler: Bool {
        onBorrowedVideoFrame != nil
    }
}
