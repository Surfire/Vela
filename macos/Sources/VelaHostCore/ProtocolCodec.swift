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
}

public struct VelaWindowInfo: Sendable {
    public let windowId: UInt32
    public let pid: Int32
    public let appName: String
    public let bundleId: String
    public let title: String
    public let displayIndex: UInt8
    public let isOnVirtualDisplay: Bool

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

public struct VelaWindowThumbnail: Sendable {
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

public enum IncomingControl: Sendable {
    case hello(clientName: String, width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation, preferCodec: VelaVideoCodec)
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
    case clipboardImage(mime: String, dataBase64: String, contentHash: String)
    case ping(tsUs: UInt64)
    case disconnect
}

public enum ProtocolCodec {
    public static func decodeControl(_ data: Data) -> IncomingControl? {
        guard let raw = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) else { return nil }
        if let str = raw as? String {
            switch str {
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
            return .hello(clientName: name, width: w, height: h, scale: s, orientation: ori, preferCodec: codec)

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

        case "ClipboardImage":
            guard let o = val as? [String: Any] else { return nil }
            return .clipboardImage(
                mime: o["mime"] as? String ?? "image/png",
                dataBase64: o["data_base64"] as? String ?? "",
                contentHash: o["content_hash"] as? String ?? ""
            )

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
        orientation: VelaOrientation
    ) -> Data? {
        encodeJSON([
            "DisplayChanged": [
                "width": width,
                "height": height,
                "scale": scale,
                "orientation": orientation.rawValue,
            ]
        ])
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
}
