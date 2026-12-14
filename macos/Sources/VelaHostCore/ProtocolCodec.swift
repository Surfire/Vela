import CVelaCore
import Foundation

public enum VelaOrientation: String, Sendable {
    case portrait = "Portrait"
    case landscape = "Landscape"
}

public enum VelaVideoCodec: String, Sendable {
    case h264 = "H264"
    case hevc = "Hevc"

    public var wireId: UInt8 {
        switch self {
        case .h264: return 1
        case .hevc: return 2
        }
    }
}

public enum VelaMouseButton: String, Sendable {
    case left = "Left"
    case right = "Right"
    case middle = "Middle"
}

public enum VelaScrollPhase: String, Sendable {
    case began = "Began"
    case changed = "Changed"
    case ended = "Ended"
    case momentum = "Momentum"

    /// Decodes the binary `FastInputPacket` scroll `flags` byte matching Android `VelaNativeClient.sendFastScroll`.
    public static func fromFastInputFlag(_ flag: UInt8) -> VelaScrollPhase {
        switch flag {
        case 1: return .momentum
        case 2: return .ended
        case 3: return .began
        default: return .changed
        }
    }
}

/// Binary fast-input operation codes (`UniStreamKind::FastInput = 0x05`, `VELA_EVENT_FAST_INPUT = 7`).
public enum VelaFastInputOp: UInt8, Sendable, Equatable {
    case pointerMove = 1
    case pointerDelta = 2
    case scroll = 3
    case stylus = 4
    case gamepadState = 5
}

/// Virtual gamepad emulation profile matching Rust `vela_protocol::GamepadKind`
/// (`#[serde(rename_all = "snake_case")]`).
public enum VelaGamepadKind: String, Codable, Sendable, Equatable {
    case xbox360 = "xbox360"
    case dualShock4 = "dual_shock4"

    public static func fromWire(_ raw: String?) -> VelaGamepadKind {
        guard let raw else { return .xbox360 }
        switch raw.lowercased() {
        case "dual_shock4", "dualshock4", "ps4", "ps5":
            return .dualShock4
        default:
            return .xbox360
        }
    }
}

/// Bitfield flags for `FastInputPacket` when `op == .stylus`.
public enum VelaStylusFlags {
    public static let down: UInt8 = 0x01
    public static let hover: UInt8 = 0x02
    public static let barrel: UInt8 = 0x04
    public static let eraser: UInt8 = 0x08
}

/// Frozen 24-byte big-endian binary fast-input packet:
/// `[op:u8, flags:u8, aux:u16, f0:f32, f1:f32, f2:f32, f3:f32, f4:f32]`.
public struct FastInputPacket: Sendable, Equatable {
    public static let wireLength: Int = 24

    public let op: VelaFastInputOp
    public let flags: UInt8
    public let aux: UInt16
    public let f0: Float
    public let f1: Float
    public let f2: Float
    public let f3: Float
    public let f4: Float

    public init(
        op: VelaFastInputOp,
        flags: UInt8 = 0,
        aux: UInt16 = 0,
        f0: Float = 0,
        f1: Float = 0,
        f2: Float = 0,
        f3: Float = 0,
        f4: Float = 0
    ) {
        self.op = op
        self.flags = flags
        self.aux = aux
        self.f0 = f0
        self.f1 = f1
        self.f2 = f2
        self.f3 = f3
        self.f4 = f4
    }

    public static func decode(_ data: Data) -> FastInputPacket? {
        guard data.count >= wireLength else { return nil }
        return data.withUnsafeBytes { raw -> FastInputPacket? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            guard let op = VelaFastInputOp(rawValue: base[0]) else { return nil }
            let flags = base[1]
            let aux = (UInt16(base[2]) << 8) | UInt16(base[3])

            func readBEFloat(_ offset: Int) -> Float {
                let bits = (UInt32(base[offset]) << 24)
                    | (UInt32(base[offset + 1]) << 16)
                    | (UInt32(base[offset + 2]) << 8)
                    | UInt32(base[offset + 3])
                return Float(bitPattern: bits)
            }

            return FastInputPacket(
                op: op,
                flags: flags,
                aux: aux,
                f0: readBEFloat(4),
                f1: readBEFloat(8),
                f2: readBEFloat(12),
                f3: readBEFloat(16),
                f4: readBEFloat(20)
            )
        }
    }

    public func encode() -> Data {
        var bytes = [UInt8](repeating: 0, count: Self.wireLength)
        bytes[0] = op.rawValue
        bytes[1] = flags
        bytes[2] = UInt8((aux >> 8) & 0xFF)
        bytes[3] = UInt8(aux & 0xFF)

        func writeBEFloat(_ value: Float, at offset: Int) {
            let bits = value.bitPattern
            bytes[offset] = UInt8((bits >> 24) & 0xFF)
            bytes[offset + 1] = UInt8((bits >> 16) & 0xFF)
            bytes[offset + 2] = UInt8((bits >> 8) & 0xFF)
            bytes[offset + 3] = UInt8(bits & 0xFF)
        }

        writeBEFloat(f0, at: 4)
        writeBEFloat(f1, at: 8)
        writeBEFloat(f2, at: 12)
        writeBEFloat(f3, at: 16)
        writeBEFloat(f4, at: 20)
        return Data(bytes)
    }
}

public struct VelaWindowInfo: Sendable, Equatable {
    public let windowId: UInt32
    public let pid: Int32
    public let appName: String
    public let bundleId: String
    public let title: String
    public let displayIndex: UInt8
    public let isOnVirtualDisplay: Bool

    public init(
        windowId: UInt32,
        pid: Int32,
        appName: String,
        bundleId: String,
        title: String,
        displayIndex: UInt8,
        isOnVirtualDisplay: Bool
    ) {
        self.windowId = windowId
        self.pid = pid
        self.appName = appName
        self.bundleId = bundleId
        self.title = title
        self.displayIndex = displayIndex
        self.isOnVirtualDisplay = isOnVirtualDisplay
    }

    public func toDict() -> [String: Any] {
        [
            "window_id": windowId,
            "pid": pid,
            "app_name": appName,
            "bundle_id": bundleId,
            "title": title,
            "display_index": displayIndex,
            "is_on_virtual_display": isOnVirtualDisplay,
        ]
    }
}

public struct VelaWindowThumbnail: Sendable, Equatable {
    public let windowId: UInt32
    public let width: UInt16
    public let height: UInt16
    public let jpegBase64: String

    public init(windowId: UInt32, width: UInt16, height: UInt16, jpegBase64: String) {
        self.windowId = windowId
        self.width = width
        self.height = height
        self.jpegBase64 = jpegBase64
    }

    public func toDict() -> [String: Any] {
        [
            "window_id": windowId,
            "width": width,
            "height": height,
            "jpeg_base64": jpegBase64,
        ]
    }
}

public struct VelaDisplayThumbnailEntry: Codable, Sendable, Equatable {
    public let displayId: String
    public let width: UInt16
    public let height: UInt16
    public let jpegBase64: String

    enum CodingKeys: String, CodingKey {
        case displayId = "display_id"
        case width
        case height
        case jpegBase64 = "jpeg_base64"
    }

    public init(displayId: String, width: UInt16, height: UInt16, jpegBase64: String) {
        self.displayId = displayId
        self.width = width
        self.height = height
        self.jpegBase64 = jpegBase64
    }
}

public struct VelaHostDisplayInfo: Codable, Sendable, Equatable, Identifiable {
    public let id: String
    public let name: String
    public let width: UInt16
    public let height: UInt16
    public let scale: UInt8
    public let isPrimary: Bool
    public let isVirtual: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case width
        case height
        case scale
        case isPrimary = "is_primary"
        case isVirtual = "is_virtual"
    }

    public init(
        id: String,
        name: String,
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        isPrimary: Bool,
        isVirtual: Bool
    ) {
        self.id = id
        self.name = name
        self.width = width
        self.height = height
        self.scale = scale
        self.isPrimary = isPrimary
        self.isVirtual = isVirtual
    }
}

public struct VelaAppIconEntry: Codable, Sendable, Equatable {
    public let bundleId: String
    public let pngBase64: String

    enum CodingKeys: String, CodingKey {
        case bundleId = "bundle_id"
        case pngBase64 = "png_base64"
    }

    public init(bundleId: String, pngBase64: String) {
        self.bundleId = bundleId
        self.pngBase64 = pngBase64
    }
}

public enum IncomingControl: Sendable {
    case hello(
        clientName: String,
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        preferCodec: VelaVideoCodec,
        pairingToken: String?,
        clientId: String?
    )
    case setOrientation(orientation: VelaOrientation, width: UInt16, height: UInt16, scale: UInt8)
    case pointerMove(xNorm: Double, yNorm: Double)
    case pointerDelta(dx: Double, dy: Double)
    case pointerButton(xNorm: Double, yNorm: Double, button: VelaMouseButton, down: Bool, useCurrentPos: Bool)
    case scroll(xNorm: Double, yNorm: Double, dx: Double, dy: Double, phase: VelaScrollPhase)
    case key(macKeycode: UInt16, modifiers: UInt32, down: Bool)
    case textCommit(text: String, bracketedPasteIfMultiline: Bool)
    case semanticTap(xNorm: Double, yNorm: Double)
    case confirmFocusBorrow(xNorm: Double, yNorm: Double, button: VelaMouseButton)
    case windowListRequest
    case windowThumbnailsRequest(maxWidth: UInt16, maxHeight: UInt16)
    case pullWindow(windowId: UInt32)
    case returnWindow(windowId: UInt32)
    case returnAllWindows
    case focusWindow(windowId: UInt32)
    case axInspectRequest(xNorm: Double, yNorm: Double)
    case clipboardPush(text: String)
    case switchSpace(direction: Int8)
    case pinchZoom(scaleDelta: Double, xNorm: Double, yNorm: Double)
    case audioControl(enabled: Bool)
    case audioMicControl(micEnabled: Bool)
    case requestKeyframe
    case clipboardImage(mime: String, dataBase64: String, contentHash: String)
    case fileOffer(transferId: UInt64, filename: String, sizeBytes: UInt64, sha256Hex: String)
    case fileResponse(transferId: UInt64, accepted: Bool, reason: String)
    case fileProgress(transferId: UInt64, bytesDone: UInt64, totalBytes: UInt64, done: Bool, error: String)
    case clientCapabilities(
        maxRefreshHz: UInt16,
        formFactor: String,
        displayPlacement: String,
        supportsHevc10Bit: Bool,
        supportsHevc444: Bool,
        supportsClientCursor: Bool,
        supportsStylus: Bool,
        supportsClientMic: Bool,
        colorPrimaries: String?,
        colorTransfer: String?
    )
    case displayPlacementControl(placement: String)
    case refreshRateControl(targetHz: UInt16)
    case videoQualityControl(colorMode: String)
    case displayTargetControl(target: String)
    case videoStreamControl(paused: Bool)
    case displayThumbnailsRequest(maxWidth: UInt16, maxHeight: UInt16)
    case gamepadConnect(slot: UInt8, kind: VelaGamepadKind, name: String)
    case gamepadDisconnect(slot: UInt8)
    case ping(tsUs: UInt64)
    case disconnect
}

public enum ProtocolCodec {
    public static func decodeControl(_ data: Data) -> IncomingControl? {
        guard let raw = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) else { return nil }
        if let str = raw as? String {
            switch str {
            case "RequestKeyframe": return .requestKeyframe
            case "WindowListRequest": return .windowListRequest
            case "ReturnAllWindows": return .returnAllWindows
            case "Disconnect": return .disconnect
            default: return nil
            }
        }
        guard let dict = raw as? [String: Any], let (key, val) = dict.first else { return nil }
        switch key {
        case "Hello":
            guard let o = val as? [String: Any] else { return nil }
            let name = o["client_name"] as? String ?? "Android"
            let w = UInt16((o["width"] as? NSNumber)?.intValue ?? 1260)
            let h = UInt16((o["height"] as? NSNumber)?.intValue ?? 2800)
            let s = UInt8((o["scale"] as? NSNumber)?.intValue ?? 2)
            let ori = VelaOrientation(rawValue: o["orientation"] as? String ?? "Portrait") ?? .portrait
            let codec = VelaVideoCodec(rawValue: o["prefer_codec"] as? String ?? "Hevc") ?? .hevc
            let pairingToken = o["pairing_token"] as? String
            let clientId = o["client_id"] as? String
            return .hello(
                clientName: name,
                width: w,
                height: h,
                scale: s,
                orientation: ori,
                preferCodec: codec,
                pairingToken: pairingToken,
                clientId: clientId
            )

        case "SetOrientation":
            guard let o = val as? [String: Any] else { return nil }
            let ori = VelaOrientation(rawValue: o["orientation"] as? String ?? "Portrait") ?? .portrait
            let w = UInt16((o["width"] as? NSNumber)?.intValue ?? 1260)
            let h = UInt16((o["height"] as? NSNumber)?.intValue ?? 2800)
            let s = UInt8((o["scale"] as? NSNumber)?.intValue ?? 2)
            return .setOrientation(orientation: ori, width: w, height: h, scale: s)

        case "Input":
            guard let inp = val as? [String: Any], let (ik, iv) = inp.first, let o = iv as? [String: Any] else { return nil }
            switch ik {
            case "PointerMove":
                return .pointerMove(
                    xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0,
                    yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0
                )
            case "PointerDelta":
                return .pointerDelta(
                    dx: (o["dx"] as? NSNumber)?.doubleValue ?? 0,
                    dy: (o["dy"] as? NSNumber)?.doubleValue ?? 0
                )
            case "PointerButton":
                let btn = VelaMouseButton(rawValue: o["button"] as? String ?? "Left") ?? .left
                return .pointerButton(
                    xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0,
                    yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0,
                    button: btn,
                    down: (o["down"] as? Bool) ?? true,
                    useCurrentPos: (o["use_current_pos"] as? Bool) ?? false
                )
            case "Scroll":
                let ph = VelaScrollPhase(rawValue: o["phase"] as? String ?? "Changed") ?? .changed
                return .scroll(
                    xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                    yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                    dx: (o["dx"] as? NSNumber)?.doubleValue ?? 0,
                    dy: (o["dy"] as? NSNumber)?.doubleValue ?? 0,
                    phase: ph
                )
            case "Key":
                return .key(
                    macKeycode: UInt16((o["mac_keycode"] as? NSNumber)?.intValue ?? 0),
                    modifiers: UInt32((o["modifiers"] as? NSNumber)?.uint64Value ?? 0),
                    down: (o["down"] as? Bool) ?? true
                )
            case "TextCommit":
                return .textCommit(
                    text: o["text"] as? String ?? "",
                    bracketedPasteIfMultiline: (o["bracketed_paste_if_multiline"] as? Bool) ?? true
                )
            case "SemanticTap":
                return .semanticTap(
                    xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                    yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5
                )
            case "ConfirmFocusBorrow":
                let btn = VelaMouseButton(rawValue: o["button"] as? String ?? "Left") ?? .left
                return .confirmFocusBorrow(
                    xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                    yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                    button: btn
                )
            default:
                return nil
            }

        case "WindowThumbnailsRequest":
            guard let o = val as? [String: Any] else { return nil }
            let maxW = UInt16(max(1, min(Int(UInt16.max), (o["max_width"] as? NSNumber)?.intValue ?? 360)))
            let maxH = UInt16(max(1, min(Int(UInt16.max), (o["max_height"] as? NSNumber)?.intValue ?? 260)))
            return .windowThumbnailsRequest(maxWidth: maxW, maxHeight: maxH)

        case "PullWindow":
            guard let o = val as? [String: Any] else { return nil }
            return .pullWindow(windowId: UInt32((o["window_id"] as? NSNumber)?.uint64Value ?? 0))

        case "ReturnWindow":
            guard let o = val as? [String: Any] else { return nil }
            return .returnWindow(windowId: UInt32((o["window_id"] as? NSNumber)?.uint64Value ?? 0))

        case "FocusWindow":
            guard let o = val as? [String: Any] else { return nil }
            return .focusWindow(windowId: UInt32((o["window_id"] as? NSNumber)?.uint64Value ?? 0))

        case "AxInspectRequest":
            guard let o = val as? [String: Any] else { return nil }
            return .axInspectRequest(
                xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5
            )

        case "ClipboardPush":
            guard let o = val as? [String: Any] else { return nil }
            return .clipboardPush(text: o["text"] as? String ?? "")

        case "SwitchSpace":
            guard let o = val as? [String: Any] else { return nil }
            let rawDir = (o["direction"] as? NSNumber)?.intValue ?? 0
            let clampedDir = Int8(max(Int(Int8.min), min(Int(Int8.max), rawDir)))
            return .switchSpace(direction: clampedDir)

        case "PinchZoom":
            guard let o = val as? [String: Any] else { return nil }
            return .pinchZoom(
                scaleDelta: (o["scale_delta"] as? NSNumber)?.doubleValue ?? 0.0,
                xNorm: (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5,
                yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5
            )

        case "AudioControl":
            guard let o = val as? [String: Any] else { return nil }
            return .audioControl(enabled: (o["enabled"] as? Bool) ?? false)

        case "AudioMicControl":
            guard let o = val as? [String: Any] else { return nil }
            return .audioMicControl(micEnabled: (o["mic_enabled"] as? Bool) ?? false)

        case "ClipboardImage":
            guard let o = val as? [String: Any] else { return nil }
            return .clipboardImage(
                mime: o["mime"] as? String ?? "image/png",
                dataBase64: o["data_base64"] as? String ?? "",
                contentHash: o["content_hash"] as? String ?? ""
            )

        case "FileOffer":
            guard let o = val as? [String: Any] else { return nil }
            return .fileOffer(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                filename: o["filename"] as? String ?? "",
                sizeBytes: (o["size_bytes"] as? NSNumber)?.uint64Value ?? 0,
                sha256Hex: o["sha256_hex"] as? String ?? ""
            )

        case "FileResponse":
            guard let o = val as? [String: Any] else { return nil }
            return .fileResponse(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                accepted: (o["accepted"] as? Bool) ?? false,
                reason: o["reason"] as? String ?? ""
            )

        case "FileProgress":
            guard let o = val as? [String: Any] else { return nil }
            return .fileProgress(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                bytesDone: (o["bytes_done"] as? NSNumber)?.uint64Value ?? 0,
                totalBytes: (o["total_bytes"] as? NSNumber)?.uint64Value ?? 0,
                done: (o["done"] as? Bool) ?? false,
                error: o["error"] as? String ?? ""
            )

        case "ClientCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            let rawHz = (o["max_refresh_hz"] as? NSNumber)?.intValue ?? 60
            let clampedHz = UInt16(max(1, min(Int(UInt16.max), rawHz)))
            return .clientCapabilities(
                maxRefreshHz: clampedHz,
                formFactor: o["form_factor"] as? String ?? "phone",
                displayPlacement: o["display_placement"] as? String ?? "corner",
                supportsHevc10Bit: (o["supports_hevc_10bit"] as? Bool) ?? false,
                supportsHevc444: (o["supports_hevc_444"] as? Bool) ?? false,
                supportsClientCursor: (o["supports_client_cursor"] as? Bool) ?? false,
                supportsStylus: (o["supports_stylus"] as? Bool) ?? false,
                supportsClientMic: (o["supports_client_mic"] as? Bool) ?? false,
                colorPrimaries: o["color_primaries"] as? String,
                colorTransfer: o["color_transfer"] as? String
            )

        case "DisplayPlacementControl":
            guard let o = val as? [String: Any] else { return nil }
            return .displayPlacementControl(
                placement: o["placement"] as? String ?? "corner"
            )

        case "RefreshRateControl":
            guard let o = val as? [String: Any] else { return nil }
            let rawHz = (o["target_hz"] as? NSNumber)?.intValue ?? 60
            return .refreshRateControl(
                targetHz: UInt16(max(1, min(Int(UInt16.max), rawHz)))
            )

        case "VideoQualityControl":
            guard let o = val as? [String: Any] else { return nil }
            return .videoQualityControl(
                colorMode: o["color_mode"] as? String ?? "auto"
            )

        case "DisplayTargetControl":
            guard let o = val as? [String: Any] else { return nil }
            let target = o["target"] as? String ?? "virtual"
            return .displayTargetControl(target: target)

        case "VideoStreamControl":
            guard let o = val as? [String: Any] else { return nil }
            let paused = (o["paused"] as? Bool) ?? false
            return .videoStreamControl(paused: paused)

        case "DisplayThumbnailsRequest":
            guard let o = val as? [String: Any] else { return nil }
            let maxW: UInt16 = Swift.max(1, clampedUInt16(o["max_width"], default: 384))
            let maxH: UInt16 = Swift.max(1, clampedUInt16(o["max_height"], default: 240))
            return .displayThumbnailsRequest(maxWidth: maxW, maxHeight: maxH)

        case "GamepadConnect":
            guard let o = val as? [String: Any] else { return nil }
            let slot = clampedUInt8(o["slot"])
            let kind = VelaGamepadKind.fromWire(o["kind"] as? String)
            let name = o["name"] as? String ?? ""
            return .gamepadConnect(slot: slot, kind: kind, name: name)

        case "GamepadDisconnect":
            guard let o = val as? [String: Any] else { return nil }
            let slot = clampedUInt8(o["slot"])
            return .gamepadDisconnect(slot: slot)

        case "Ping":
            guard let o = val as? [String: Any] else { return nil }
            return .ping(tsUs: (o["ts_us"] as? NSNumber)?.uint64Value ?? 0)

        default:
            return nil
        }
    }

    public static func encodeJSON(_ obj: [String: Any]) -> Data? {
        try? JSONSerialization.data(withJSONObject: obj, options: [])
    }

    public static func hello(
        clientName: String,
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        preferCodec: VelaVideoCodec,
        pairingToken: String? = nil,
        clientId: String? = nil
    ) -> Data? {
        var body: [String: Any] = [
            "protocol_version": 1,
            "client_name": clientName,
            "width": width,
            "height": height,
            "scale": scale,
            "orientation": orientation.rawValue,
            "prefer_codec": preferCodec.rawValue,
        ]
        if let pairingToken, !pairingToken.isEmpty {
            body["pairing_token"] = pairingToken
        }
        if let clientId, !clientId.isEmpty {
            body["client_id"] = clientId
        }
        return encodeJSON(["Hello": body])
    }

    public static func pointerButton(
        xNorm: Double,
        yNorm: Double,
        button: VelaMouseButton,
        down: Bool,
        useCurrentPos: Bool = false
    ) -> Data? {
        encodeJSON([
            "Input": [
                "PointerButton": [
                    "x_norm": xNorm,
                    "y_norm": yNorm,
                    "button": button.rawValue,
                    "down": down,
                    "use_current_pos": useCurrentPos,
                ]
            ]
        ])
    }

    public static func keyInput(macKeycode: UInt16, modifiers: UInt32, down: Bool) -> Data? {
        encodeJSON([
            "Input": [
                "Key": [
                    "mac_keycode": macKeycode,
                    "modifiers": modifiers,
                    "down": down,
                ]
            ]
        ])
    }

    public static func textCommit(_ text: String, bracketedPasteIfMultiline: Bool = true) -> Data? {
        encodeJSON([
            "Input": [
                "TextCommit": [
                    "text": text,
                    "bracketed_paste_if_multiline": bracketedPasteIfMultiline,
                ]
            ]
        ])
    }

    public static func requestKeyframeJSON() -> Data? {
        Data("\"RequestKeyframe\"".utf8)
    }

    public static func disconnectJSON() -> Data? {
        Data("\"Disconnect\"".utf8)
    }

    public static func ping(tsUs: UInt64) -> Data? {
        encodeJSON(["Ping": ["ts_us": tsUs]])
    }

    public static func audioControl(enabled: Bool) -> Data? {
        encodeJSON(["AudioControl": ["enabled": enabled]])
    }

    public static func audioMicControl(micEnabled: Bool) -> Data? {
        encodeJSON(["AudioMicControl": ["mic_enabled": micEnabled]])
    }

    public static func setOrientation(
        orientation: VelaOrientation,
        width: UInt16,
        height: UInt16,
        scale: UInt8
    ) -> Data? {
        encodeJSON([
            "SetOrientation": [
                "orientation": orientation.rawValue,
                "width": width,
                "height": height,
                "scale": scale,
            ]
        ])
    }

    public static func confirmFocusBorrow(
        xNorm: Double,
        yNorm: Double,
        button: VelaMouseButton = .left
    ) -> Data? {
        encodeJSON([
            "Input": [
                "ConfirmFocusBorrow": [
                    "x_norm": xNorm,
                    "y_norm": yNorm,
                    "button": button.rawValue,
                ]
            ]
        ])
    }

    public static func switchSpace(direction: Int8) -> Data? {
        encodeJSON(["SwitchSpace": ["direction": direction]])
    }

    public static func pinchZoom(scaleDelta: Double, xNorm: Double, yNorm: Double) -> Data? {
        encodeJSON([
            "PinchZoom": [
                "scale_delta": scaleDelta,
                "x_norm": xNorm,
                "y_norm": yNorm,
            ]
        ])
    }

    public static func helloAck(
        hostName: String,
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        codec: VelaVideoCodec
    ) -> Data? {
        encodeJSON([
            "HelloAck": [
                "protocol_version": 1,
                "host_name": hostName,
                "display_width": width,
                "display_height": height,
                "scale": scale,
                "orientation": orientation.rawValue,
                "active_codec": codec.rawValue,
            ]
        ])
    }

    public static func displayChanged(
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        colorPrimaries: String? = nil,
        colorTransfer: String? = nil
    ) -> Data? {
        var body: [String: Any] = [
            "width": width,
            "height": height,
            "scale": scale,
            "orientation": orientation.rawValue,
        ]
        if let colorPrimaries, !colorPrimaries.isEmpty {
            body["color_primaries"] = colorPrimaries
        }
        if let colorTransfer, !colorTransfer.isEmpty {
            body["color_transfer"] = colorTransfer
        }
        return encodeJSON(["DisplayChanged": body])
    }

    public static func focusRequiredNotice(reason: String, xNorm: Double, yNorm: Double) -> Data? {
        encodeJSON([
            "FocusRequiredNotice": [
                "reason": reason,
                "x_norm": xNorm,
                "y_norm": yNorm,
            ]
        ])
    }

    public static func activeAppChanged(bundleId: String, appName: String, isTerminal: Bool) -> Data? {
        encodeJSON([
            "ActiveAppChanged": [
                "bundle_id": bundleId,
                "app_name": appName,
                "is_terminal": isTerminal,
            ]
        ])
    }

    public static func windowList(_ windows: [VelaWindowInfo]) -> Data? {
        encodeJSON([
            "WindowListResponse": [
                "windows": windows.map { $0.toDict() }
            ]
        ])
    }

    public static func windowThumbnailsResponse(_ thumbnails: [VelaWindowThumbnail]) -> Data? {
        encodeJSON([
            "WindowThumbnailsResponse": [
                "thumbnails": thumbnails.map { $0.toDict() }
            ]
        ])
    }

    public static func appIconsResponse(_ icons: [(bundleId: String, pngBase64: String)]) -> Data? {
        encodeJSON([
            "AppIconsResponse": [
                "icons": icons.map { [
                    "bundle_id": $0.bundleId,
                    "png_base64": $0.pngBase64,
                ] }
            ]
        ])
    }

    public static func textInputFocus(active: Bool, yNorm: Double) -> Data? {
        encodeJSON([
            "TextInputFocus": [
                "active": active,
                "y_norm": max(0.0, min(1.0, yNorm)),
            ]
        ])
    }

    public static func screenLockState(
        locked: Bool,
        screenSharingAvailable: Bool,
        suggestedUsername: String
    ) -> Data? {
        encodeJSON([
            "ScreenLockState": [
                "locked": locked,
                "screen_sharing_available": screenSharingAvailable,
                "suggested_username": suggestedUsername,
            ]
        ])
    }

    public static func axInspectResponse(role: String, title: String, text: String, actions: [String]) -> Data? {
        encodeJSON([
            "AxInspectResponse": [
                "role": role,
                "title": title,
                "text": text,
                "actions": actions,
            ]
        ])
    }

    public static func hostCapabilities(
        hostOs: String = "macos",
        audioSupported: Bool = false,
        p2pEndpointId: String = "",
        fileTransferSupported: Bool = false
    ) -> Data? {
        encodeJSON([
            "HostCapabilities": [
                "host_os": hostOs,
                "audio_supported": audioSupported,
                "p2p_endpoint_id": p2pEndpointId,
                "file_transfer_supported": fileTransferSupported,
            ]
        ])
    }

    public static func clipboardPush(text: String) -> Data? {
        encodeJSON([
            "ClipboardPush": [
                "text": text,
            ]
        ])
    }

    public static func clipboardImage(mime: String, dataBase64: String, contentHash: String) -> Data? {
        encodeJSON([
            "ClipboardImage": [
                "mime": mime,
                "data_base64": dataBase64,
                "content_hash": contentHash,
            ]
        ])
    }

    public static func fileOffer(
        transferId: UInt64,
        filename: String,
        sizeBytes: UInt64,
        sha256Hex: String
    ) -> Data? {
        encodeJSON([
            "FileOffer": [
                "transfer_id": transferId,
                "filename": filename,
                "size_bytes": sizeBytes,
                "sha256_hex": sha256Hex,
            ]
        ])
    }

    public static func fileResponse(
        transferId: UInt64,
        accepted: Bool,
        reason: String = ""
    ) -> Data? {
        encodeJSON([
            "FileResponse": [
                "transfer_id": transferId,
                "accepted": accepted,
                "reason": reason,
            ]
        ])
    }

    public static func fileProgress(
        transferId: UInt64,
        bytesDone: UInt64,
        totalBytes: UInt64,
        done: Bool,
        error: String = ""
    ) -> Data? {
        encodeJSON([
            "FileProgress": [
                "transfer_id": transferId,
                "bytes_done": bytesDone,
                "total_bytes": totalBytes,
                "done": done,
                "error": error,
            ]
        ])
    }

    /// Delegates untrusted peer filename sanitization directly to shared Rust `core/vela-domain`
    /// (`vela_domain_sanitize_filename`) so macOS, Windows, and Android enforce identical RTLO/bidi,
    /// Windows reserved stem, traversal, control-character, and <=200-byte UTF-8 boundary rules.
    public static func sanitizeFilename(_ raw: String) -> String {
        // C strings terminate at NUL; strip embedded NULs first so inputs like "evil\0name.txt"
        // preserve the trailing suffix identically to Rust `vela_domain::sanitize_filename`.
        let withoutNul = raw.replacingOccurrences(of: "\0", with: "")
        var buf = [CChar](repeating: 0, count: 512)
        let written = withoutNul.withCString { cStr in
            vela_domain_sanitize_filename(cStr, &buf, buf.count)
        }
        if written > 0 {
            return String(decoding: buf.prefix(written).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        }
        return "vela_file"
    }

    public static func clientCapabilities(
        maxRefreshHz: UInt16,
        formFactor: String,
        displayPlacement: String,
        supportsHevc10Bit: Bool,
        supportsHevc444: Bool,
        supportsClientCursor: Bool,
        supportsStylus: Bool,
        supportsClientMic: Bool = false,
        colorPrimaries: String? = nil,
        colorTransfer: String? = nil
    ) -> Data? {
        var body: [String: Any] = [
            "max_refresh_hz": maxRefreshHz,
            "form_factor": formFactor,
            "display_placement": displayPlacement,
            "supports_hevc_10bit": supportsHevc10Bit,
            "supports_hevc_444": supportsHevc444,
            "supports_client_cursor": supportsClientCursor,
            "supports_stylus": supportsStylus,
            "supports_client_mic": supportsClientMic,
        ]
        if let colorPrimaries, !colorPrimaries.isEmpty {
            body["color_primaries"] = colorPrimaries
        }
        if let colorTransfer, !colorTransfer.isEmpty {
            body["color_transfer"] = colorTransfer
        }
        return encodeJSON(["ClientCapabilities": body])
    }

    public static func displayPlacementControl(placement: String) -> Data? {
        encodeJSON([
            "DisplayPlacementControl": [
                "placement": placement,
            ]
        ])
    }

    public static func refreshRateControl(targetHz: UInt16) -> Data? {
        encodeJSON([
            "RefreshRateControl": [
                "target_hz": targetHz,
            ]
        ])
    }

    public static func videoQualityControl(colorMode: String) -> Data? {
        encodeJSON([
            "VideoQualityControl": [
                "color_mode": colorMode,
            ]
        ])
    }

    public static func hostDisplaysUpdateJSON(
        displays: [VelaHostDisplayInfo],
        activeDisplayId: String,
        virtualSupported: Bool
    ) -> Data? {
        var displayDicts: [[String: Any]] = []
        displayDicts.reserveCapacity(displays.count)
        for d in displays {
            let entry: [String: Any] = [
                "id": d.id,
                "name": d.name,
                "width": d.width,
                "height": d.height,
                "scale": d.scale,
                "is_primary": d.isPrimary,
                "is_virtual": d.isVirtual,
            ]
            displayDicts.append(entry)
        }
        let body: [String: Any] = [
            "displays": displayDicts,
            "active_display_id": activeDisplayId,
            "virtual_supported": virtualSupported,
        ]
        let root: [String: Any] = ["HostDisplaysUpdate": body]
        return encodeJSON(root)
    }

    public static func displayTargetControlJSON(target: String) -> Data? {
        let body: [String: Any] = ["target": target]
        let root: [String: Any] = ["DisplayTargetControl": body]
        return encodeJSON(root)
    }

    public static func videoStreamControlJSON(paused: Bool) -> Data? {
        let body: [String: Any] = ["paused": paused]
        let root: [String: Any] = ["VideoStreamControl": body]
        return encodeJSON(root)
    }

    public static func displayThumbnailsRequestJSON(maxWidth: UInt16, maxHeight: UInt16) -> Data? {
        let body: [String: Any] = [
            "max_width": maxWidth,
            "max_height": maxHeight,
        ]
        let root: [String: Any] = ["DisplayThumbnailsRequest": body]
        return encodeJSON(root)
    }

    public static func displayThumbnailsResponseJSON(_ thumbnails: [VelaDisplayThumbnailEntry]) -> Data? {
        var entries: [[String: Any]] = []
        entries.reserveCapacity(thumbnails.count)
        for t in thumbnails {
            let entry: [String: Any] = [
                "display_id": t.displayId,
                "width": t.width,
                "height": t.height,
                "jpeg_base64": t.jpegBase64,
            ]
            entries.append(entry)
        }
        let body: [String: Any] = ["thumbnails": entries]
        let root: [String: Any] = ["DisplayThumbnailsResponse": body]
        return encodeJSON(root)
    }

    public static func gamepadConnectJSON(
        slot: UInt8,
        kind: VelaGamepadKind = .xbox360,
        name: String = ""
    ) -> Data? {
        let body: [String: Any] = [
            "slot": slot,
            "kind": kind.rawValue,
            "name": name,
        ]
        let root: [String: Any] = ["GamepadConnect": body]
        return encodeJSON(root)
    }

    public static func gamepadDisconnectJSON(slot: UInt8) -> Data? {
        let body: [String: Any] = ["slot": slot]
        let root: [String: Any] = ["GamepadDisconnect": body]
        return encodeJSON(root)
    }

    public static func gamepadStatusJSON(
        slot: UInt8,
        connected: Bool,
        driverReady: Bool = false,
        kind: VelaGamepadKind = .xbox360,
        message: String = ""
    ) -> Data? {
        let body: [String: Any] = [
            "slot": slot,
            "connected": connected,
            "driver_ready": driverReady,
            "kind": kind.rawValue,
            "message": message,
        ]
        let root: [String: Any] = ["GamepadStatus": body]
        return encodeJSON(root)
    }

    public static func gamepadRumbleJSON(
        slot: UInt8,
        largeMotor: UInt8,
        smallMotor: UInt8,
        durationMs: UInt16 = 0
    ) -> Data? {
        let body: [String: Any] = [
            "slot": slot,
            "large_motor": largeMotor,
            "small_motor": smallMotor,
            "duration_ms": durationMs,
        ]
        let root: [String: Any] = ["GamepadRumble": body]
        return encodeJSON(root)
    }

    public static func pong(tsUs: UInt64, rttUs: UInt32, fps: UInt8, bitrateKbps: UInt32) -> Data? {
        encodeJSON([
            "Pong": [
                "ts_us": tsUs,
                "rtt_us": rttUs,
                "fps": fps,
                "bitrate_kbps": bitrateKbps,
            ]
        ])
    }

    private static func clampedUInt8(_ raw: Any?, min minValue: Int = 0, max maxValue: Int = Int(UInt8.max), default fallback: Int = 0) -> UInt8 {
        let value = (raw as? NSNumber)?.intValue ?? fallback
        return UInt8(Swift.max(minValue, Swift.min(maxValue, value)))
    }

    private static func clampedUInt16(_ raw: Any?, default fallback: Int = 0) -> UInt16 {
        let value = (raw as? NSNumber)?.intValue ?? fallback
        return UInt16(Swift.max(0, Swift.min(Int(UInt16.max), value)))
    }

    private static func clampedUInt32(_ raw: Any?, default fallback: Int64 = 0) -> UInt32 {
        let value = (raw as? NSNumber)?.int64Value ?? fallback
        return UInt32(Swift.max(0, Swift.min(Int64(UInt32.max), value)))
    }

    /// Decodes Host -> Client `ControlMessage` JSON frames for macOS Desktop Viewer.
    public static func decodeHostControl(_ data: Data) -> VelaHostControlMessage? {
        guard let raw = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) else {
            return nil
        }
        if let str = raw as? String {
            return str == "Disconnect" ? .disconnect : nil
        }
        guard let dict = raw as? [String: Any], let (key, val) = dict.first else {
            return nil
        }
        switch key {
        case "HelloAck":
            guard let o = val as? [String: Any] else { return nil }
            let hostName = o["host_name"] as? String ?? ""
            let displayWidth = clampedUInt16(o["display_width"])
            let displayHeight = clampedUInt16(o["display_height"])
            let scale = clampedUInt8(o["scale"], min: 1, max: 3, default: 1)
            let orientation = VelaOrientation(rawValue: o["orientation"] as? String ?? "Landscape") ?? .landscape
            let activeCodec = VelaVideoCodec(rawValue: o["active_codec"] as? String ?? "Hevc") ?? .hevc
            return .helloAck(
                hostName: hostName,
                displayWidth: displayWidth,
                displayHeight: displayHeight,
                scale: scale,
                orientation: orientation,
                activeCodec: activeCodec
            )

        case "HostCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            let hostOs = (o["host_os"] as? String ?? "unknown").lowercased()
            let audioSupported = (o["audio_supported"] as? Bool) ?? false
            let p2pEndpointId = o["p2p_endpoint_id"] as? String ?? ""
            let fileTransferSupported = (o["file_transfer_supported"] as? Bool) ?? false
            return .hostCapabilities(
                hostOs: hostOs,
                audioSupported: audioSupported,
                p2pEndpointId: p2pEndpointId,
                fileTransferSupported: fileTransferSupported
            )

        case "DisplayChanged":
            guard let o = val as? [String: Any] else { return nil }
            let width = clampedUInt16(o["width"])
            let height = clampedUInt16(o["height"])
            let scale = clampedUInt8(o["scale"], min: 1, max: 3, default: 1)
            let orientation = VelaOrientation(rawValue: o["orientation"] as? String ?? "Landscape") ?? .landscape
            let colorPrimaries = o["color_primaries"] as? String
            let colorTransfer = o["color_transfer"] as? String
            return .displayChanged(
                width: width,
                height: height,
                scale: scale,
                orientation: orientation,
                colorPrimaries: colorPrimaries,
                colorTransfer: colorTransfer
            )

        case "Pong":
            guard let o = val as? [String: Any] else { return nil }
            let tsUs = (o["ts_us"] as? NSNumber)?.uint64Value ?? 0
            let rttUs = clampedUInt32(o["rtt_us"])
            let fps = clampedUInt8(o["fps"])
            let bitrateKbps = clampedUInt32(o["bitrate_kbps"])
            return .pong(
                tsUs: tsUs,
                rttUs: rttUs,
                fps: fps,
                bitrateKbps: bitrateKbps
            )

        case "ClipboardPush":
            guard let o = val as? [String: Any] else { return nil }
            let text = o["text"] as? String ?? ""
            return .clipboardPush(text: text)

        case "ClipboardImage":
            guard let o = val as? [String: Any] else { return nil }
            let mime = o["mime"] as? String ?? "image/png"
            let dataBase64 = o["data_base64"] as? String ?? ""
            let contentHash = o["content_hash"] as? String ?? ""
            return .clipboardImage(
                mime: mime,
                dataBase64: dataBase64,
                contentHash: contentHash
            )

        case "FocusRequiredNotice":
            guard let o = val as? [String: Any] else { return nil }
            let reason = o["reason"] as? String ?? "目标电脑物理键鼠活跃中"
            let xNorm = (o["x_norm"] as? NSNumber)?.doubleValue ?? 0.5
            let yNorm = (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5
            return .focusRequiredNotice(
                reason: reason,
                xNorm: xNorm,
                yNorm: yNorm
            )

        case "ScreenLockState":
            guard let o = val as? [String: Any] else { return nil }
            let locked = (o["locked"] as? Bool) ?? false
            let screenSharingAvailable = (o["screen_sharing_available"] as? Bool) ?? false
            let suggestedUsername = o["suggested_username"] as? String ?? ""
            return .screenLockState(
                locked: locked,
                screenSharingAvailable: screenSharingAvailable,
                suggestedUsername: suggestedUsername
            )

        case "HostDisplaysUpdate":
            guard let o = val as? [String: Any] else { return nil }
            let rawDisplays = o["displays"] as? [[String: Any]] ?? []
            var parsedDisplays: [VelaHostDisplayInfo] = []
            parsedDisplays.reserveCapacity(rawDisplays.count)
            for item in rawDisplays {
                guard let id = item["id"] as? String, !id.isEmpty else { continue }
                let name = item["name"] as? String ?? id
                let width = clampedUInt16(item["width"])
                let height = clampedUInt16(item["height"])
                let scale = clampedUInt8(item["scale"], min: 1, max: 3, default: 1)
                let isPrimary = (item["is_primary"] as? Bool) ?? false
                let isVirtual = (item["is_virtual"] as? Bool) ?? false
                let info = VelaHostDisplayInfo(
                    id: id,
                    name: name,
                    width: width,
                    height: height,
                    scale: scale,
                    isPrimary: isPrimary,
                    isVirtual: isVirtual
                )
                parsedDisplays.append(info)
            }
            let activeDisplayId = o["active_display_id"] as? String ?? ""
            let virtualSupported = (o["virtual_supported"] as? Bool) ?? false
            return .hostDisplaysUpdate(
                displays: parsedDisplays,
                activeDisplayId: activeDisplayId,
                virtualSupported: virtualSupported
            )

        case "ActiveAppChanged":
            guard let o = val as? [String: Any] else { return nil }
            return .activeAppChanged(
                bundleId: o["bundle_id"] as? String ?? "",
                appName: o["app_name"] as? String ?? "",
                isTerminal: (o["is_terminal"] as? Bool) ?? false
            )

        case "WindowListResponse":
            guard let o = val as? [String: Any] else { return nil }
            let rawWindows = o["windows"] as? [[String: Any]] ?? []
            var parsed: [VelaWindowInfo] = []
            parsed.reserveCapacity(rawWindows.count)
            for item in rawWindows {
                let win = VelaWindowInfo(
                    windowId: clampedUInt32(item["window_id"]),
                    pid: Int32((item["pid"] as? NSNumber)?.intValue ?? 0),
                    appName: item["app_name"] as? String ?? "",
                    bundleId: item["bundle_id"] as? String ?? "",
                    title: item["title"] as? String ?? "",
                    displayIndex: clampedUInt8(item["display_index"]),
                    isOnVirtualDisplay: (item["is_on_virtual_display"] as? Bool) ?? false
                )
                parsed.append(win)
            }
            return .windowListResponse(windows: parsed)

        case "AxInspectResponse":
            guard let o = val as? [String: Any] else { return nil }
            let actions = o["actions"] as? [String] ?? []
            return .axInspectResponse(
                role: o["role"] as? String ?? "",
                title: o["title"] as? String ?? "",
                text: o["text"] as? String ?? "",
                actions: actions
            )

        case "AppIconsResponse":
            guard let o = val as? [String: Any] else { return nil }
            let rawIcons = o["icons"] as? [[String: Any]] ?? []
            var parsed: [VelaAppIconEntry] = []
            parsed.reserveCapacity(rawIcons.count)
            for item in rawIcons {
                let entry = VelaAppIconEntry(
                    bundleId: item["bundle_id"] as? String ?? "",
                    pngBase64: item["png_base64"] as? String ?? ""
                )
                parsed.append(entry)
            }
            return .appIconsResponse(icons: parsed)

        case "TextInputFocus":
            guard let o = val as? [String: Any] else { return nil }
            return .textInputFocus(
                active: (o["active"] as? Bool) ?? false,
                yNorm: (o["y_norm"] as? NSNumber)?.doubleValue ?? 0.5
            )

        case "WindowThumbnailsResponse":
            guard let o = val as? [String: Any] else { return nil }
            let rawThumbs = o["thumbnails"] as? [[String: Any]] ?? []
            var parsed: [VelaWindowThumbnail] = []
            parsed.reserveCapacity(rawThumbs.count)
            for item in rawThumbs {
                let thumb = VelaWindowThumbnail(
                    windowId: clampedUInt32(item["window_id"]),
                    width: clampedUInt16(item["width"]),
                    height: clampedUInt16(item["height"]),
                    jpegBase64: item["jpeg_base64"] as? String ?? ""
                )
                parsed.append(thumb)
            }
            return .windowThumbnailsResponse(thumbnails: parsed)

        case "FileOffer":
            guard let o = val as? [String: Any] else { return nil }
            return .fileOffer(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                filename: o["filename"] as? String ?? "",
                sizeBytes: (o["size_bytes"] as? NSNumber)?.uint64Value ?? 0,
                sha256Hex: o["sha256_hex"] as? String ?? ""
            )

        case "FileResponse":
            guard let o = val as? [String: Any] else { return nil }
            return .fileResponse(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                accepted: (o["accepted"] as? Bool) ?? false,
                reason: o["reason"] as? String ?? ""
            )

        case "FileProgress":
            guard let o = val as? [String: Any] else { return nil }
            return .fileProgress(
                transferId: (o["transfer_id"] as? NSNumber)?.uint64Value ?? 0,
                bytesDone: (o["bytes_done"] as? NSNumber)?.uint64Value ?? 0,
                totalBytes: (o["total_bytes"] as? NSNumber)?.uint64Value ?? 0,
                done: (o["done"] as? Bool) ?? false,
                error: o["error"] as? String ?? ""
            )

        case "DisplayThumbnailsResponse":
            guard let o = val as? [String: Any] else { return nil }
            let rawThumbs = o["thumbnails"] as? [[String: Any]] ?? []
            var parsed: [VelaDisplayThumbnailEntry] = []
            parsed.reserveCapacity(rawThumbs.count)
            for item in rawThumbs {
                guard let displayId: String = item["display_id"] as? String, !displayId.isEmpty else { continue }
                let width: UInt16 = clampedUInt16(item["width"])
                let height: UInt16 = clampedUInt16(item["height"])
                let jpegBase64: String = item["jpeg_base64"] as? String ?? ""
                let entry = VelaDisplayThumbnailEntry(
                    displayId: displayId,
                    width: width,
                    height: height,
                    jpegBase64: jpegBase64
                )
                parsed.append(entry)
            }
            return .displayThumbnailsResponse(thumbnails: parsed)

        case "GamepadStatus":
            guard let o = val as? [String: Any] else { return nil }
            return .gamepadStatus(
                slot: clampedUInt8(o["slot"]),
                connected: (o["connected"] as? Bool) ?? false,
                driverReady: (o["driver_ready"] as? Bool) ?? false,
                kind: VelaGamepadKind.fromWire(o["kind"] as? String),
                message: o["message"] as? String ?? ""
            )

        case "GamepadRumble":
            guard let o = val as? [String: Any] else { return nil }
            return .gamepadRumble(
                slot: clampedUInt8(o["slot"]),
                largeMotor: clampedUInt8(o["large_motor"]),
                smallMotor: clampedUInt8(o["small_motor"]),
                durationMs: clampedUInt16(o["duration_ms"])
            )

        default:
            return nil
        }
    }
}

/// Typed Host -> Client control messages consumed by macOS Desktop Viewer.
public enum VelaHostControlMessage: Sendable, Equatable {
    case helloAck(
        hostName: String,
        displayWidth: UInt16,
        displayHeight: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        activeCodec: VelaVideoCodec
    )
    case hostCapabilities(
        hostOs: String,
        audioSupported: Bool,
        p2pEndpointId: String,
        fileTransferSupported: Bool
    )
    case displayChanged(
        width: UInt16,
        height: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        colorPrimaries: String?,
        colorTransfer: String?
    )
    case pong(tsUs: UInt64, rttUs: UInt32, fps: UInt8, bitrateKbps: UInt32)
    case clipboardPush(text: String)
    case clipboardImage(mime: String, dataBase64: String, contentHash: String)
    case focusRequiredNotice(reason: String, xNorm: Double, yNorm: Double)
    case activeAppChanged(bundleId: String, appName: String, isTerminal: Bool)
    case windowListResponse(windows: [VelaWindowInfo])
    case axInspectResponse(role: String, title: String, text: String, actions: [String])
    case appIconsResponse(icons: [VelaAppIconEntry])
    case textInputFocus(active: Bool, yNorm: Double)
    case windowThumbnailsResponse(thumbnails: [VelaWindowThumbnail])
    case fileOffer(transferId: UInt64, filename: String, sizeBytes: UInt64, sha256Hex: String)
    case fileResponse(transferId: UInt64, accepted: Bool, reason: String)
    case fileProgress(transferId: UInt64, bytesDone: UInt64, totalBytes: UInt64, done: Bool, error: String)
    case screenLockState(locked: Bool, screenSharingAvailable: Bool, suggestedUsername: String)
    case hostDisplaysUpdate(displays: [VelaHostDisplayInfo], activeDisplayId: String, virtualSupported: Bool)
    case displayThumbnailsResponse(thumbnails: [VelaDisplayThumbnailEntry])
    case gamepadStatus(slot: UInt8, connected: Bool, driverReady: Bool, kind: VelaGamepadKind, message: String)
    case gamepadRumble(slot: UInt8, largeMotor: UInt8, smallMotor: UInt8, durationMs: UInt16)
    case disconnect
}
