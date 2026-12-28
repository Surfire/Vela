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

/// Wire image format for `StillFrame (0x02)` and `SnapshotRequest`.
public enum VelaStillFormat: String, Sendable, Equatable {
    case webp = "WebP"
    case png = "Png"
    case jpeg = "Jpeg"

    public var wireId: UInt8 {
        switch self {
        case .webp: return 1
        case .png: return 2
        case .jpeg: return 3
        }
    }

    public static func fromWire(_ raw: String?) -> VelaStillFormat {
        switch raw?.trimmingCharacters(in: .whitespacesAndNewlines) {
        case "WebP", "webp": return .webp
        case "Jpeg", "jpeg", "jpg": return .jpeg
        default: return .png
        }
    }
}

/// Host-enforced client capability tier matching Rust `ClientPermissionTier` (`0 / 1 / 2`).
public enum VelaClientPermissionTier: UInt8, Sendable, Equatable, Hashable, CaseIterable {
    case observeOnly = 0
    case virtualOnly = 1
    case fullControl = 2

    public static func fromCode(_ code: UInt8) -> VelaClientPermissionTier {
        VelaClientPermissionTier(rawValue: code) ?? .fullControl
    }

    public var wireName: String {
        switch self {
        case .observeOnly: return "observe_only"
        case .virtualOnly: return "virtual_only"
        case .fullControl: return "full_control"
        }
    }

    public var displayTitle: String {
        switch self {
        case .observeOnly: return "只读观察"
        case .virtualOnly: return "仅虚拟副屏"
        case .fullControl: return "完全控制"
        }
    }
}

/// Visual teaching annotation primitive matching Rust `vela_protocol::GuideAnnotationKind`.
public enum VelaGuideAnnotationKind: String, Sendable, Equatable {
    case highlight = "highlight"
    case circle = "circle"
    case arrow = "arrow"
    case label = "label"

    public static func fromWire(_ raw: String?) -> VelaGuideAnnotationKind {
        switch raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "highlight": return .highlight
        case "arrow": return .arrow
        case "label": return .label
        default: return .circle
        }
    }
}

/// Read-only Guide overlay annotation in `norm1000` (`0..=1000`) matching Rust `GuideAnnotation`.
public struct VelaGuideAnnotation: Sendable, Equatable {
    public let kind: VelaGuideAnnotationKind
    public let x1000: UInt16
    public let y1000: UInt16
    public let w1000: UInt16
    public let h1000: UInt16
    public let label: String
    public let ttlMs: UInt32

    public init(
        kind: VelaGuideAnnotationKind,
        x1000: UInt16,
        y1000: UInt16,
        w1000: UInt16 = 0,
        h1000: UInt16 = 0,
        label: String = "",
        ttlMs: UInt32 = 4500
    ) {
        self.kind = kind
        self.x1000 = min(x1000, 1000)
        self.y1000 = min(y1000, 1000)
        self.w1000 = min(w1000, 1000)
        self.h1000 = min(h1000, 1000)
        self.label = label
        self.ttlMs = ttlMs
    }
}

/// Bounded accessibility element node matching Rust `vela_protocol::AxElementNode`.
public struct VelaAxElementNode: Sendable, Equatable {
    public let token: String
    public let role: String
    public let subrole: String
    public let name: String
    public let value: String
    public let rectNorm: [Double]
    public let actions: [String]
    public let enabled: Bool
    public let focused: Bool
    public let isSecure: Bool

    public init(
        token: String,
        role: String,
        subrole: String,
        name: String,
        value: String,
        rectNorm: [Double],
        actions: [String],
        enabled: Bool,
        focused: Bool,
        isSecure: Bool
    ) {
        self.token = token
        self.role = role
        self.subrole = subrole
        self.name = name
        self.value = value
        self.rectNorm = rectNorm
        self.actions = actions
        self.enabled = enabled
        self.focused = focused
        self.isSecure = isSecure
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
    case pointerButton = 6
    case key = 7
}

/// Bitfield flags for `FastInputPacket` when `op == .pointerButton` or `op == .key`.
public enum VelaFastInputFlags {
    public static let down: UInt8 = 0x01
    public static let useCurrentPos: UInt8 = 0x02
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

    /// Encodes a reliable binary `FastInputOp::PointerButton = 6` packet for persistent `0x05` delivery.
    public static func pointerButton(
        xNorm: Float,
        yNorm: Float,
        button: VelaMouseButton,
        down: Bool,
        useCurrentPos: Bool
    ) -> FastInputPacket {
        var flags: UInt8 = 0
        if down { flags |= VelaFastInputFlags.down }
        if useCurrentPos { flags |= VelaFastInputFlags.useCurrentPos }
        let aux: UInt16
        switch button {
        case .left: aux = 0
        case .right: aux = 1
        case .middle: aux = 2
        }
        return FastInputPacket(
            op: .pointerButton,
            flags: flags,
            aux: aux,
            f0: xNorm.isFinite ? xNorm : 0,
            f1: yNorm.isFinite ? yNorm : 0
        )
    }

    /// Decodes a `FastInputOp::PointerButton (6)` packet into its equivalent `InputEvent::PointerButton` fields.
    public func decodePointerButton() -> (xNorm: Double, yNorm: Double, button: VelaMouseButton, down: Bool, useCurrentPos: Bool)? {
        guard op == .pointerButton else { return nil }
        let button: VelaMouseButton
        switch aux {
        case 0: button = .left
        case 1: button = .right
        case 2: button = .middle
        default: return nil
        }
        return (
            xNorm: f0.isFinite ? Double(f0) : 0.0,
            yNorm: f1.isFinite ? Double(f1) : 0.0,
            button: button,
            down: (flags & VelaFastInputFlags.down) != 0,
            useCurrentPos: (flags & VelaFastInputFlags.useCurrentPos) != 0
        )
    }

    /// Encodes a reliable binary `FastInputOp::Key = 7` packet for persistent `0x05` delivery.
    /// Splits `modifiers: UInt32` into exact low/high `UInt16` integer floats in `(f0, f1)`.
    public static func key(macKeycode: UInt16, modifiers: UInt32, down: Bool) -> FastInputPacket {
        FastInputPacket(
            op: .key,
            flags: down ? VelaFastInputFlags.down : 0,
            aux: macKeycode,
            f0: Float(modifiers & 0xFFFF),
            f1: Float((modifiers >> 16) & 0xFFFF)
        )
    }

    /// Decodes a `FastInputOp::Key (7)` packet into its equivalent `InputEvent::Key` fields.
    public func decodeKey() -> (macKeycode: UInt16, modifiers: UInt32, down: Bool)? {
        guard op == .key else { return nil }
        let lo: UInt32 = (f0.isFinite && f0 >= 0) ? UInt32(min(max(f0, 0), 65535).rounded()) : 0
        let hi: UInt32 = (f1.isFinite && f1 >= 0) ? UInt32(min(max(f1, 0), 65535).rounded()) : 0
        return (
            macKeycode: aux,
            modifiers: lo | (hi << 16),
            down: (flags & VelaFastInputFlags.down) != 0
        )
    }
}

/// Compact client media pipeline telemetry (`ControlMessage::ClientMediaTelemetry`, discriminant 66).
public struct VelaClientMediaTelemetry: Sendable, Equatable {
    public let ndkDecoderActive: Bool
    public let ultraLowLatencyActive: Bool
    public let feederQueueDepth: UInt8
    public let playoutDelayMsX10: UInt16
    public let decodeTimeUsP95: UInt16
    public let renderedFps: UInt8
    public let aaudioDirectBound: Bool
    public let aaudioExclusive: Bool
    public let aaudioRingMsX10: UInt16
    public let aaudioUnderruns: UInt32
    public let pointerDeltaDgramSent: UInt32
    public let pointerDeltaStreamSent: UInt32

    public init(
        ndkDecoderActive: Bool = false,
        ultraLowLatencyActive: Bool = false,
        feederQueueDepth: UInt8 = 0,
        playoutDelayMsX10: UInt16 = 0,
        decodeTimeUsP95: UInt16 = 0,
        renderedFps: UInt8 = 0,
        aaudioDirectBound: Bool = false,
        aaudioExclusive: Bool = false,
        aaudioRingMsX10: UInt16 = 0,
        aaudioUnderruns: UInt32 = 0,
        pointerDeltaDgramSent: UInt32 = 0,
        pointerDeltaStreamSent: UInt32 = 0
    ) {
        self.ndkDecoderActive = ndkDecoderActive
        self.ultraLowLatencyActive = ultraLowLatencyActive
        self.feederQueueDepth = feederQueueDepth
        self.playoutDelayMsX10 = playoutDelayMsX10
        self.decodeTimeUsP95 = decodeTimeUsP95
        self.renderedFps = renderedFps
        self.aaudioDirectBound = aaudioDirectBound
        self.aaudioExclusive = aaudioExclusive
        self.aaudioRingMsX10 = aaudioRingMsX10
        self.aaudioUnderruns = aaudioUnderruns
        self.pointerDeltaDgramSent = pointerDeltaDgramSent
        self.pointerDeltaStreamSent = pointerDeltaStreamSent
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

public struct VelaWindowLocation: Codable, Sendable, Equatable, Identifiable {
    public let windowId: UInt32
    public let pid: UInt32
    public let appName: String
    public let bundleId: String
    public let title: String
    public let displayId: String
    public let displayName: String
    public let isOnVirtualDisplay: Bool
    public let movedByVela: Bool
    public let originalDisplayId: String?
    public let isFrontmost: Bool

    public var id: UInt32 { windowId }

    enum CodingKeys: String, CodingKey {
        case windowId = "window_id"
        case pid
        case appName = "app_name"
        case bundleId = "bundle_id"
        case title
        case displayId = "display_id"
        case displayName = "display_name"
        case isOnVirtualDisplay = "is_on_virtual_display"
        case movedByVela = "moved_by_vela"
        case originalDisplayId = "original_display_id"
        case isFrontmost = "is_frontmost"
    }

    public init(
        windowId: UInt32,
        pid: UInt32,
        appName: String,
        bundleId: String,
        title: String,
        displayId: String,
        displayName: String,
        isOnVirtualDisplay: Bool,
        movedByVela: Bool,
        originalDisplayId: String?,
        isFrontmost: Bool
    ) {
        self.windowId = windowId
        self.pid = pid
        self.appName = appName
        self.bundleId = bundleId
        self.title = title
        self.displayId = displayId
        self.displayName = displayName
        self.isOnVirtualDisplay = isOnVirtualDisplay
        self.movedByVela = movedByVela
        self.originalDisplayId = originalDisplayId
        self.isFrontmost = isFrontmost
    }

    public func toDict() -> [String: Any] {
        var dict: [String: Any] = [
            "window_id": windowId,
            "pid": pid,
            "app_name": appName,
            "bundle_id": bundleId,
            "title": title,
            "display_id": displayId,
            "display_name": displayName,
            "is_on_virtual_display": isOnVirtualDisplay,
            "moved_by_vela": movedByVela,
            "is_frontmost": isFrontmost,
        ]
        if let originalDisplayId {
            dict["original_display_id"] = originalDisplayId
        } else {
            dict["original_display_id"] = NSNull()
        }
        return dict
    }
}

public typealias WindowLocationEntry = VelaWindowLocation

public struct VelaLiveSessionControl: Codable, Sendable, Equatable {
    public let active: Bool
    public let provider: String?
    public let ttsModel: String?
    public let controlMode: String?
    public let textInput: String?
    public let bargeIn: Bool
    public let confirmToken: String?
    public let followAgentDisplay: Bool?

    enum CodingKeys: String, CodingKey {
        case active
        case provider
        case ttsModel = "tts_model"
        case controlMode = "control_mode"
        case textInput = "text_input"
        case bargeIn = "barge_in"
        case confirmToken = "confirm_token"
        case followAgentDisplay = "follow_agent_display"
    }

    public init(
        active: Bool,
        provider: String? = nil,
        ttsModel: String? = nil,
        controlMode: String? = nil,
        textInput: String? = nil,
        bargeIn: Bool = false,
        confirmToken: String? = nil,
        followAgentDisplay: Bool? = nil
    ) {
        self.active = active
        self.provider = provider
        self.ttsModel = ttsModel
        self.controlMode = controlMode
        self.textInput = textInput
        self.bargeIn = bargeIn
        self.confirmToken = confirmToken
        self.followAgentDisplay = followAgentDisplay
    }
}

/// Six-state desktop classification matching Rust `vela_protocol::DesktopStateKind`
/// (`#[serde(rename_all = "snake_case")]`). Unknown values parse gracefully as `.transitioning`.
public enum VelaDesktopStateKind: String, Codable, Sendable, Equatable {
    case interactive = "interactive"
    case locked = "locked"
    case securePrompt = "secure_prompt"
    case accessDenied = "access_denied"
    case transitioning = "transitioning"
    case preLogon = "pre_logon"

    public static func fromWire(_ raw: String?) -> VelaDesktopStateKind {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
              !trimmed.isEmpty else {
            return .transitioning
        }
        return VelaDesktopStateKind(rawValue: trimmed) ?? .transitioning
    }
}

/// Typed `ControlMessage::DesktopStateV2` (`61`) payload matching Rust `vela_protocol::ControlMessage::DesktopStateV2`.
public struct VelaDesktopStateV2: Sendable, Equatable {
    public let sessionId: UInt32
    public let desktopEpoch: UInt64
    public let state: VelaDesktopStateKind
    public let desktopName: String
    public let canCaptureSecureDesktop: Bool
    public let canSendSas: Bool
    public let inputFrozen: Bool
    public let suggestedUsername: String

    public init(
        sessionId: UInt32,
        desktopEpoch: UInt64,
        state: VelaDesktopStateKind,
        desktopName: String = "",
        canCaptureSecureDesktop: Bool = false,
        canSendSas: Bool = false,
        inputFrozen: Bool = false,
        suggestedUsername: String = ""
    ) {
        self.sessionId = sessionId
        self.desktopEpoch = desktopEpoch
        self.state = state
        self.desktopName = desktopName
        self.canCaptureSecureDesktop = canCaptureSecureDesktop
        self.canSendSas = canSendSas
        self.inputFrozen = inputFrozen
        self.suggestedUsername = suggestedUsername
    }
}

/// Mixed-DPI physical-pixel display geometry entry matching Rust `vela_protocol::DisplayGeometryEntryV2`.
public struct VelaDisplayGeometryEntryV2: Codable, Sendable, Equatable {
    public let epoch: UInt64
    public let stableDeviceId: String
    public let displayId: String
    public let desktopEpoch: UInt64
    public let monitorRectPx: [Int32]
    public let workAreaPx: [Int32]
    public let virtualDesktopRectPx: [Int32]
    public let dpiX: UInt32
    public let dpiY: UInt32
    public let dpiPercent: UInt32
    public let rotation: UInt16
    public let captureRectPx: [Int32]
    public let encodedWidth: UInt16
    public let encodedHeight: UInt16
    public let contentViewportPx: [Int32]
    public let isPrimary: Bool
    public let isVirtual: Bool

    enum CodingKeys: String, CodingKey {
        case epoch
        case stableDeviceId = "stable_device_id"
        case displayId = "display_id"
        case desktopEpoch = "desktop_epoch"
        case monitorRectPx = "monitor_rect_px"
        case workAreaPx = "work_area_px"
        case virtualDesktopRectPx = "virtual_desktop_rect_px"
        case dpiX = "dpi_x"
        case dpiY = "dpi_y"
        case dpiPercent = "dpi_percent"
        case rotation
        case captureRectPx = "capture_rect_px"
        case encodedWidth = "encoded_width"
        case encodedHeight = "encoded_height"
        case contentViewportPx = "content_viewport_px"
        case isPrimary = "is_primary"
        case isVirtual = "is_virtual"
    }

    public init(
        epoch: UInt64,
        stableDeviceId: String,
        displayId: String,
        desktopEpoch: UInt64,
        monitorRectPx: [Int32],
        workAreaPx: [Int32],
        virtualDesktopRectPx: [Int32],
        dpiX: UInt32,
        dpiY: UInt32,
        dpiPercent: UInt32,
        rotation: UInt16,
        captureRectPx: [Int32],
        encodedWidth: UInt16,
        encodedHeight: UInt16,
        contentViewportPx: [Int32],
        isPrimary: Bool,
        isVirtual: Bool
    ) {
        self.epoch = epoch
        self.stableDeviceId = stableDeviceId
        self.displayId = displayId
        self.desktopEpoch = desktopEpoch
        self.monitorRectPx = monitorRectPx.count == 4 ? monitorRectPx : [0, 0, 0, 0]
        self.workAreaPx = workAreaPx.count == 4 ? workAreaPx : [0, 0, 0, 0]
        self.virtualDesktopRectPx = virtualDesktopRectPx.count == 4 ? virtualDesktopRectPx : [0, 0, 0, 0]
        self.dpiX = dpiX
        self.dpiY = dpiY
        self.dpiPercent = dpiPercent
        self.rotation = rotation
        self.captureRectPx = captureRectPx.count == 4 ? captureRectPx : [0, 0, 0, 0]
        self.encodedWidth = encodedWidth
        self.encodedHeight = encodedHeight
        self.contentViewportPx = contentViewportPx.count == 4 ? contentViewportPx : [0, 0, 0, 0]
        self.isPrimary = isPrimary
        self.isVirtual = isVirtual
    }

    public func toDict() -> [String: Any] {
        [
            "epoch": epoch,
            "stable_device_id": stableDeviceId,
            "display_id": displayId,
            "desktop_epoch": desktopEpoch,
            "monitor_rect_px": monitorRectPx,
            "work_area_px": workAreaPx,
            "virtual_desktop_rect_px": virtualDesktopRectPx,
            "dpi_x": dpiX,
            "dpi_y": dpiY,
            "dpi_percent": dpiPercent,
            "rotation": rotation,
            "capture_rect_px": captureRectPx,
            "encoded_width": encodedWidth,
            "encoded_height": encodedHeight,
            "content_viewport_px": contentViewportPx,
            "is_primary": isPrimary,
            "is_virtual": isVirtual,
        ]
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
    case snapshotRequest(
        requestId: UInt32,
        displayId: String?,
        windowId: UInt32?,
        maxWidth: UInt16,
        format: VelaStillFormat
    )
    case axTreeRequest(
        requestId: UInt32,
        displayId: String?,
        windowId: UInt32?,
        maxDepth: UInt8,
        maxNodes: UInt16
    )
    case axActionRequest(
        requestId: UInt32,
        token: String,
        action: String,
        text: String?
    )
    case guideOverlay(
        annotations: [VelaGuideAnnotation],
        clear: Bool
    )
    case liveSessionControl(VelaLiveSessionControl)
    case windowLocationsRequest(requestId: UInt32, appFilter: String?)
    case moveWindowToDisplay(
        requestId: UInt32,
        windowId: UInt32,
        targetDisplay: String,
        fitToDisplay: Bool
    )
    case rtcMediaCapabilities(
        version: UInt16,
        maxDatagramBytes: UInt16,
        fecSchemes: UInt8,
        adaptiveEnabled: Bool
    )
    case protocolExtensionCapabilities(
        version: UInt16,
        supportsDesktopStateV2: Bool,
        supportsDisplayGeometryV2: Bool
    )
    case unlockSessionRequest(
        requestId: UInt32,
        username: String,
        secret: String,
        autoSubmit: Bool
    )
    case clientMediaTelemetry(VelaClientMediaTelemetry)
    case mediaCapabilitiesV2(
        supportsUnlockedStillOverlay: Bool?,
        colorRange: String?,
        mediaFlags: UInt32
    )
    case ping(tsUs: UInt64)
    case disconnect
}

public enum ProtocolCodec {
    public static let protocolExtensionVersionV2: UInt16 = 2
    public static let protocolExtensionVersionV3: UInt16 = 3
    public static let protocolExtensionVersionV4: UInt16 = 4
    public static let protocolExtensionVersionV5: UInt16 = 5
    public static let mediaCapAudioDatagramV1: UInt32 = 1 << 0
    public static let mediaCapInputBundleV1: UInt32 = 1 << 1
    public static let mediaCapBinaryAssetOffloadV1: UInt32 = 1 << 2
    public static let hostMediaCapabilitiesV2Flags: UInt32 =
        mediaCapAudioDatagramV1 | mediaCapInputBundleV1 | mediaCapBinaryAssetOffloadV1
    public static let binaryAssetKindAppIcon: UInt8 = 1
    public static let binaryAssetKindWindowThumbnail: UInt8 = 2
    public static let binaryAssetKindClipboardImage: UInt8 = 3
    public static let binaryAssetFlagDisplayThumbnail: UInt16 = 0x0001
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

        case "SnapshotRequest":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let displayId = (o["display_id"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            let windowId: UInt32? = (o["window_id"] as? NSNumber).map { UInt32(max(0, min(Int64(UInt32.max), $0.int64Value))) }
            let maxW = clampedUInt16(o["max_width"], default: 1280)
            let fmt = VelaStillFormat.fromWire(o["format"] as? String)
            return .snapshotRequest(
                requestId: reqId,
                displayId: displayId,
                windowId: windowId,
                maxWidth: maxW,
                format: fmt
            )

        case "AxTreeRequest":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let displayId = (o["display_id"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            let windowId: UInt32? = (o["window_id"] as? NSNumber).map { UInt32(max(0, min(Int64(UInt32.max), $0.int64Value))) }
            let maxDepth = clampedUInt8(o["max_depth"], default: 5)
            let maxNodes = clampedUInt16(o["max_nodes"], default: 120)
            return .axTreeRequest(
                requestId: reqId,
                displayId: displayId,
                windowId: windowId,
                maxDepth: maxDepth,
                maxNodes: maxNodes
            )

        case "AxActionRequest":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let token = o["token"] as? String ?? ""
            let action = o["action"] as? String ?? ""
            let text = o["text"] as? String
            return .axActionRequest(
                requestId: reqId,
                token: token,
                action: action,
                text: text
            )

        case "GuideOverlay":
            guard let o = val as? [String: Any] else { return nil }
            let clear = (o["clear"] as? Bool) ?? false
            let rawAnns = (o["annotations"] as? [[String: Any]]) ?? []
            let annotations: [VelaGuideAnnotation] = rawAnns.map { a in
                VelaGuideAnnotation(
                    kind: VelaGuideAnnotationKind.fromWire(a["kind"] as? String),
                    x1000: clampedUInt16(a["x_1000"]),
                    y1000: clampedUInt16(a["y_1000"]),
                    w1000: clampedUInt16(a["w_1000"]),
                    h1000: clampedUInt16(a["h_1000"]),
                    label: a["label"] as? String ?? "",
                    ttlMs: clampedUInt32(a["ttl_ms"])
                )
            }
            return .guideOverlay(annotations: annotations, clear: clear)

        case "LiveSessionControl":
            guard let o = val as? [String: Any] else { return nil }
            let control = VelaLiveSessionControl(
                active: (o["active"] as? Bool) ?? false,
                provider: o["provider"] as? String,
                ttsModel: o["tts_model"] as? String,
                controlMode: o["control_mode"] as? String,
                textInput: o["text_input"] as? String,
                bargeIn: (o["barge_in"] as? Bool) ?? false,
                confirmToken: o["confirm_token"] as? String,
                followAgentDisplay: o["follow_agent_display"] as? Bool
            )
            return .liveSessionControl(control)

        case "WindowLocationsRequest":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let appFilter = (o["app_filter"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            return .windowLocationsRequest(requestId: reqId, appFilter: appFilter)

        case "MoveWindowToDisplay":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let windowId = clampedUInt32(o["window_id"])
            let targetDisplay = o["target_display"] as? String ?? "virtual"
            let fitToDisplay = (o["fit_to_display"] as? Bool) ?? true
            return .moveWindowToDisplay(
                requestId: reqId,
                windowId: windowId,
                targetDisplay: targetDisplay,
                fitToDisplay: fitToDisplay
            )

        case "RtcMediaCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            let version = clampedUInt16(o["version"])
            let maxDatagramBytes = clampedUInt16(o["max_datagram_bytes"])
            let fecSchemes = clampedUInt8(o["fec_schemes"])
            let adaptiveEnabled = (o["adaptive_enabled"] as? Bool) ?? true
            return .rtcMediaCapabilities(
                version: version,
                maxDatagramBytes: maxDatagramBytes,
                fecSchemes: fecSchemes,
                adaptiveEnabled: adaptiveEnabled
            )

        case "ProtocolExtensionCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            let version = clampedUInt16(o["version"], default: 1)
            let supportsDesktopStateV2 = (o["supports_desktop_state_v2"] as? Bool) ?? false
            let supportsDisplayGeometryV2 = (o["supports_display_geometry_v2"] as? Bool) ?? false
            return .protocolExtensionCapabilities(
                version: version,
                supportsDesktopStateV2: supportsDesktopStateV2,
                supportsDisplayGeometryV2: supportsDisplayGeometryV2
            )

        case "UnlockSessionRequest":
            guard let o = val as? [String: Any] else { return nil }
            let requestId = clampedUInt32(o["request_id"])
            let username = o["username"] as? String ?? ""
            let secret = o["secret"] as? String ?? ""
            let autoSubmit = (o["auto_submit"] as? Bool) ?? false
            return .unlockSessionRequest(
                requestId: requestId,
                username: username,
                secret: secret,
                autoSubmit: autoSubmit
            )

        case "ClientMediaTelemetry":
            guard let o = val as? [String: Any] else { return nil }
            return .clientMediaTelemetry(VelaClientMediaTelemetry(
                ndkDecoderActive: (o["ndk_decoder_active"] as? Bool) ?? false,
                ultraLowLatencyActive: (o["ultra_low_latency_active"] as? Bool) ?? false,
                feederQueueDepth: clampedUInt8(o["feeder_queue_depth"]),
                playoutDelayMsX10: clampedUInt16(o["playout_delay_ms_x10"]),
                decodeTimeUsP95: clampedUInt16(o["decode_time_us_p95"]),
                renderedFps: clampedUInt8(o["rendered_fps"]),
                aaudioDirectBound: (o["aaudio_direct_bound"] as? Bool) ?? false,
                aaudioExclusive: (o["aaudio_exclusive"] as? Bool) ?? false,
                aaudioRingMsX10: clampedUInt16(o["aaudio_ring_ms_x10"]),
                aaudioUnderruns: clampedUInt32(o["aaudio_underruns"]),
                pointerDeltaDgramSent: clampedUInt32(o["pointer_delta_dgram_sent"]),
                pointerDeltaStreamSent: clampedUInt32(o["pointer_delta_stream_sent"])
            ))

        case "MediaCapabilitiesV2":
            guard let o = val as? [String: Any] else { return nil }
            return .mediaCapabilitiesV2(
                supportsUnlockedStillOverlay: o["supports_unlocked_still_overlay"] as? Bool,
                colorRange: o["color_range"] as? String,
                mediaFlags: clampedUInt32(o["media_flags"], default: 0)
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

    public static func axTreeResponseJSON(
        requestId: UInt32,
        generation: UInt32,
        windowId: UInt32?,
        truncated: Bool,
        elapsedMs: UInt16,
        elements: [VelaAxElementNode]
    ) -> Data? {
        let encodedNodes: [[String: Any]] = elements.map { node in
            [
                "token": node.token,
                "role": node.role,
                "subrole": node.subrole,
                "name": node.name,
                "value": node.isSecure ? "" : node.value,
                "rect_norm": node.rectNorm.count == 4 ? node.rectNorm : [0.0, 0.0, 0.0, 0.0],
                "actions": node.isSecure ? [] : node.actions,
                "enabled": node.enabled,
                "focused": node.focused,
                "is_secure": node.isSecure,
            ]
        }
        var body: [String: Any] = [
            "request_id": requestId,
            "generation": generation,
            "truncated": truncated,
            "elapsed_ms": elapsedMs,
            "elements": encodedNodes,
        ]
        if let wid = windowId {
            body["window_id"] = wid
        } else {
            body["window_id"] = NSNull()
        }
        return encodeJSON(["AxTreeResponse": body])
    }

    public static func axActionResponseJSON(
        requestId: UInt32,
        ok: Bool,
        errorCode: String?,
        message: String,
        retryable: Bool
    ) -> Data? {
        var body: [String: Any] = [
            "request_id": requestId,
            "ok": ok,
            "message": message,
            "retryable": retryable,
        ]
        if let code = errorCode {
            body["error_code"] = code
        } else {
            body["error_code"] = NSNull()
        }
        return encodeJSON(["AxActionResponse": body])
    }

    public static func agentErrorJSON(
        requestId: UInt32,
        code: String,
        message: String,
        retryable: Bool
    ) -> Data? {
        let body: [String: Any] = [
            "request_id": requestId,
            "code": code,
            "message": message,
            "retryable": retryable,
        ]
        return encodeJSON(["AgentError": body])
    }

    public static func guideOverlayJSON(_ annotations: [VelaGuideAnnotation], clear: Bool) -> Data? {
        let encodedAnns: [[String: Any]] = annotations.map { a in
            [
                "kind": a.kind.rawValue,
                "x_1000": a.x1000,
                "y_1000": a.y1000,
                "w_1000": a.w1000,
                "h_1000": a.h1000,
                "label": a.label,
                "ttl_ms": a.ttlMs,
            ]
        }
        return encodeJSON([
            "GuideOverlay": [
                "annotations": encodedAnns,
                "clear": clear,
            ]
        ])
    }

    public static func liveSessionControlJSON(_ control: VelaLiveSessionControl) -> Data? {
        var body: [String: Any] = [
            "active": control.active,
            "barge_in": control.bargeIn,
        ]
        body["provider"] = control.provider ?? NSNull()
        body["tts_model"] = control.ttsModel ?? NSNull()
        body["control_mode"] = control.controlMode ?? NSNull()
        body["text_input"] = control.textInput ?? NSNull()
        body["confirm_token"] = control.confirmToken ?? NSNull()
        body["follow_agent_display"] = control.followAgentDisplay ?? NSNull()
        return encodeJSON(["LiveSessionControl": body])
    }

    public static func liveSessionEventJSON(eventJSON: String) -> Data? {
        encodeJSON(["LiveSessionEvent": ["event_json": eventJSON]])
    }

    public static func windowLocationsRequestJSON(requestId: UInt32, appFilter: String? = nil) -> Data? {
        var body: [String: Any] = ["request_id": requestId]
        body["app_filter"] = appFilter ?? NSNull()
        return encodeJSON(["WindowLocationsRequest": body])
    }

    public static func windowLocationsResponseJSON(requestId: UInt32, windows: [VelaWindowLocation]) -> Data? {
        encodeJSON([
            "WindowLocationsResponse": [
                "request_id": requestId,
                "windows": windows.map { $0.toDict() },
            ]
        ])
    }

    public static func moveWindowToDisplayJSON(
        requestId: UInt32,
        windowId: UInt32,
        targetDisplay: String,
        fitToDisplay: Bool = true
    ) -> Data? {
        encodeJSON([
            "MoveWindowToDisplay": [
                "request_id": requestId,
                "window_id": windowId,
                "target_display": targetDisplay,
                "fit_to_display": fitToDisplay,
            ]
        ])
    }

    public static func rtcMediaCapabilitiesJSON(
        version: UInt16 = 1,
        maxDatagramBytes: UInt16 = 1080,
        fecSchemes: UInt8 = 3,
        adaptiveEnabled: Bool = true
    ) -> Data? {
        encodeJSON([
            "RtcMediaCapabilities": [
                "version": version,
                "max_datagram_bytes": maxDatagramBytes,
                "fec_schemes": fecSchemes,
                "adaptive_enabled": adaptiveEnabled,
            ]
        ])
    }

    public static func desktopStateV2JSON(_ state: VelaDesktopStateV2) -> Data? {
        encodeJSON([
            "DesktopStateV2": [
                "session_id": state.sessionId,
                "desktop_epoch": state.desktopEpoch,
                "state": state.state.rawValue,
                "desktop_name": state.desktopName,
                "can_capture_secure_desktop": state.canCaptureSecureDesktop,
                "can_send_sas": state.canSendSas,
                "input_frozen": state.inputFrozen,
                "suggested_username": state.suggestedUsername,
            ]
        ])
    }

    public static func displayGeometryV2JSON(
        displays: [VelaDisplayGeometryEntryV2],
        activeStableDeviceId: String? = nil,
        targetReselectRequired: Bool = false
    ) -> Data? {
        var body: [String: Any] = [
            "displays": displays.map { $0.toDict() },
            "target_reselect_required": targetReselectRequired,
        ]
        body["active_stable_device_id"] = activeStableDeviceId ?? NSNull()
        return encodeJSON(["DisplayGeometryV2": body])
    }

    public static func protocolExtensionCapabilitiesJSON(
        version: UInt16 = protocolExtensionVersionV5,
        supportsDesktopStateV2: Bool = true,
        supportsDisplayGeometryV2: Bool = true
    ) -> Data? {
        encodeJSON([
            "ProtocolExtensionCapabilities": [
                "version": version,
                "supports_desktop_state_v2": supportsDesktopStateV2,
                "supports_display_geometry_v2": supportsDisplayGeometryV2,
            ]
        ])
    }

    public static func clientMediaTelemetryJSON(_ telemetry: VelaClientMediaTelemetry) -> Data? {
        encodeJSON([
            "ClientMediaTelemetry": [
                "ndk_decoder_active": telemetry.ndkDecoderActive,
                "ultra_low_latency_active": telemetry.ultraLowLatencyActive,
                "feeder_queue_depth": telemetry.feederQueueDepth,
                "playout_delay_ms_x10": telemetry.playoutDelayMsX10,
                "decode_time_us_p95": telemetry.decodeTimeUsP95,
                "rendered_fps": telemetry.renderedFps,
                "aaudio_direct_bound": telemetry.aaudioDirectBound,
                "aaudio_exclusive": telemetry.aaudioExclusive,
                "aaudio_ring_ms_x10": telemetry.aaudioRingMsX10,
                "aaudio_underruns": telemetry.aaudioUnderruns,
                "pointer_delta_dgram_sent": telemetry.pointerDeltaDgramSent,
                "pointer_delta_stream_sent": telemetry.pointerDeltaStreamSent,
            ]
        ])
    }

    /// Encodes `UnlockSessionRequest (64)`. Callers MUST NEVER log `secret` or the returned JSON bytes.
    public static func unlockSessionRequestJSON(
        requestId: UInt32,
        username: String,
        secret: String,
        autoSubmit: Bool = true
    ) -> Data? {
        encodeJSON([
            "UnlockSessionRequest": [
                "request_id": requestId,
                "username": username,
                "secret": secret,
                "auto_submit": autoSubmit,
            ]
        ])
    }

    public static func unlockSessionResponseJSON(
        requestId: UInt32,
        accepted: Bool,
        errorCode: String? = nil,
        message: String = ""
    ) -> Data? {
        var body: [String: Any] = [
            "request_id": requestId,
            "accepted": accepted,
            "message": message,
        ]
        body["error_code"] = errorCode ?? NSNull()
        return encodeJSON(["UnlockSessionResponse": body])
    }

    public static func mediaCapabilitiesV2JSON(
        supportsUnlockedStillOverlay: Bool? = nil,
        colorRange: String? = nil,
        mediaFlags: UInt32 = 0
    ) -> Data? {
        var body: [String: Any] = [:]
        if let supportsUnlockedStillOverlay {
            body["supports_unlocked_still_overlay"] = supportsUnlockedStillOverlay
        }
        if let colorRange, !colorRange.isEmpty {
            body["color_range"] = colorRange
        }
        if mediaFlags != 0 {
            body["media_flags"] = mediaFlags
        }
        return encodeJSON(["MediaCapabilitiesV2": body])
    }

    public static func fnv1a64String(_ value: String) -> UInt64 {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        let prime: UInt64 = 0x0000_0100_0000_01b3
        for b in value.utf8 {
            hash ^= UInt64(b)
            hash &*= prime
        }
        return hash
    }

    private static func appendUInt16BE(_ value: UInt16, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func readUInt16BE(_ data: Data, at offset: Int) -> UInt16? {
        guard offset >= 0, offset + 2 <= data.count else { return nil }
        return (UInt16(data[offset]) << 8) | UInt16(data[offset + 1])
    }

    /// Encodes an offloaded `AssetKind::AppIcon` payload: `[bundle_len: u16 BE][bundle UTF-8][raw PNG]`.
    public static func encodeAppIconBinaryAsset(bundleId: String, rawPng: Data) -> (assetId: UInt64, payload: Data)? {
        let idBytes = Data(bundleId.utf8)
        guard idBytes.count <= Int(UInt16.max), !rawPng.isEmpty else { return nil }
        var out = Data(capacity: 2 + idBytes.count + rawPng.count)
        appendUInt16BE(UInt16(idBytes.count), to: &out)
        out.append(idBytes)
        out.append(rawPng)
        return (fnv1a64String(bundleId), out)
    }

    /// Encodes an offloaded `AssetKind::WindowThumbnail` payload: `[width: u16 BE][height: u16 BE][raw bytes]`.
    public static func encodeWindowThumbnailBinaryAsset(width: UInt16, height: UInt16, rawImage: Data) -> Data? {
        guard !rawImage.isEmpty else { return nil }
        var out = Data(capacity: 4 + rawImage.count)
        appendUInt16BE(width, to: &out)
        appendUInt16BE(height, to: &out)
        out.append(rawImage)
        return out
    }

    /// Encodes an offloaded display thumbnail (`AssetKind::WindowThumbnail`, `flags = 0x0001`):
    /// `[display_id_len: u16 BE][display_id UTF-8][width: u16 BE][height: u16 BE][raw bytes]`.
    public static func encodeDisplayThumbnailBinaryAsset(
        displayId: String,
        width: UInt16,
        height: UInt16,
        rawImage: Data
    ) -> (assetId: UInt64, payload: Data)? {
        let idBytes = Data(displayId.utf8)
        guard idBytes.count <= Int(UInt16.max), !rawImage.isEmpty else { return nil }
        var out = Data(capacity: 6 + idBytes.count + rawImage.count)
        appendUInt16BE(UInt16(idBytes.count), to: &out)
        out.append(idBytes)
        appendUInt16BE(width, to: &out)
        appendUInt16BE(height, to: &out)
        out.append(rawImage)
        return (fnv1a64String(displayId), out)
    }

    /// Encodes an offloaded `AssetKind::ClipboardImage` payload:
    /// `[mime_len: u16 BE][mime UTF-8][hash_len: u16 BE][content_hash UTF-8][raw bytes]`.
    public static func encodeClipboardImageBinaryAsset(
        mime: String,
        contentHash: String,
        rawImage: Data
    ) -> (assetId: UInt64, payload: Data)? {
        let mimeBytes = Data(mime.utf8)
        let hashBytes = Data(contentHash.utf8)
        guard mimeBytes.count <= Int(UInt16.max), hashBytes.count <= Int(UInt16.max), !rawImage.isEmpty else {
            return nil
        }
        var out = Data(capacity: 4 + mimeBytes.count + hashBytes.count + rawImage.count)
        appendUInt16BE(UInt16(mimeBytes.count), to: &out)
        out.append(mimeBytes)
        appendUInt16BE(UInt16(hashBytes.count), to: &out)
        out.append(hashBytes)
        out.append(rawImage)
        return (fnv1a64String(contentHash), out)
    }

    /// Decodes an offloaded `AssetKind::ClipboardImage` payload back into `(mime, contentHash, rawImage)`.
    public static func decodeClipboardImageBinaryAsset(_ payload: Data) -> (mime: String, contentHash: String, rawImage: Data)? {
        guard let mimeLen = readUInt16BE(payload, at: 0) else { return nil }
        let mimeEnd = 2 + Int(mimeLen)
        guard mimeEnd + 2 <= payload.count else { return nil }
        guard let mime = String(data: payload.subdata(in: 2..<mimeEnd), encoding: .utf8) else { return nil }
        guard let hashLen = readUInt16BE(payload, at: mimeEnd) else { return nil }
        let hashStart = mimeEnd + 2
        let hashEnd = hashStart + Int(hashLen)
        guard hashEnd < payload.count else { return nil }
        guard let contentHash = String(data: payload.subdata(in: hashStart..<hashEnd), encoding: .utf8) else {
            return nil
        }
        let rawImage = payload.subdata(in: hashEnd..<payload.count)
        guard !rawImage.isEmpty else { return nil }
        return (mime, contentHash, rawImage)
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

        case "AxTreeResponse":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let gen = clampedUInt32(o["generation"])
            let windowId: UInt32? = (o["window_id"] as? NSNumber).map { UInt32(max(0, min(Int64(UInt32.max), $0.int64Value))) }
            let truncated = (o["truncated"] as? Bool) ?? false
            let elapsedMs = clampedUInt16(o["elapsed_ms"])
            let rawElements = (o["elements"] as? [[String: Any]]) ?? []
            let elements: [VelaAxElementNode] = rawElements.map { e in
                let isSecure = (e["is_secure"] as? Bool) ?? false
                let rawRect = (e["rect_norm"] as? [NSNumber])?.map { $0.doubleValue } ?? [0.0, 0.0, 0.0, 0.0]
                let rect = rawRect.count == 4 ? rawRect : [0.0, 0.0, 0.0, 0.0]
                return VelaAxElementNode(
                    token: e["token"] as? String ?? "",
                    role: e["role"] as? String ?? "",
                    subrole: e["subrole"] as? String ?? "",
                    name: e["name"] as? String ?? "",
                    value: isSecure ? "" : (e["value"] as? String ?? ""),
                    rectNorm: rect,
                    actions: isSecure ? [] : ((e["actions"] as? [String]) ?? []),
                    enabled: (e["enabled"] as? Bool) ?? false,
                    focused: (e["focused"] as? Bool) ?? false,
                    isSecure: isSecure
                )
            }
            return .axTreeResponse(
                requestId: reqId,
                generation: gen,
                windowId: windowId,
                truncated: truncated,
                elapsedMs: elapsedMs,
                elements: elements
            )

        case "AxActionResponse":
            guard let o = val as? [String: Any] else { return nil }
            return .axActionResponse(
                requestId: clampedUInt32(o["request_id"]),
                ok: (o["ok"] as? Bool) ?? false,
                errorCode: o["error_code"] as? String,
                message: o["message"] as? String ?? "",
                retryable: (o["retryable"] as? Bool) ?? false
            )

        case "AgentError":
            guard let o = val as? [String: Any] else { return nil }
            return .agentError(
                requestId: clampedUInt32(o["request_id"]),
                code: o["code"] as? String ?? "",
                message: o["message"] as? String ?? "",
                retryable: (o["retryable"] as? Bool) ?? false
            )

        case "LiveSessionEvent":
            guard let o = val as? [String: Any] else { return nil }
            return .liveSessionEvent(eventJSON: o["event_json"] as? String ?? "")

        case "WindowLocationsResponse":
            guard let o = val as? [String: Any] else { return nil }
            let reqId = clampedUInt32(o["request_id"])
            let rawWindows = (o["windows"] as? [[String: Any]]) ?? []
            let windows: [VelaWindowLocation] = rawWindows.map { item in
                VelaWindowLocation(
                    windowId: clampedUInt32(item["window_id"]),
                    pid: clampedUInt32(item["pid"]),
                    appName: item["app_name"] as? String ?? "",
                    bundleId: item["bundle_id"] as? String ?? "",
                    title: item["title"] as? String ?? "",
                    displayId: item["display_id"] as? String ?? "primary",
                    displayName: item["display_name"] as? String ?? "",
                    isOnVirtualDisplay: (item["is_on_virtual_display"] as? Bool) ?? false,
                    movedByVela: (item["moved_by_vela"] as? Bool) ?? false,
                    originalDisplayId: (item["original_display_id"] as? String).flatMap { $0.isEmpty ? nil : $0 },
                    isFrontmost: (item["is_frontmost"] as? Bool) ?? false
                )
            }
            return .windowLocationsResponse(requestId: reqId, windows: windows)

        case "RtcMediaCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            let version = clampedUInt16(o["version"])
            let maxDatagramBytes = clampedUInt16(o["max_datagram_bytes"])
            let fecSchemes = clampedUInt8(o["fec_schemes"])
            let adaptiveEnabled = (o["adaptive_enabled"] as? Bool) ?? true
            return .rtcMediaCapabilities(
                version: version,
                maxDatagramBytes: maxDatagramBytes,
                fecSchemes: fecSchemes,
                adaptiveEnabled: adaptiveEnabled
            )

        case "HostDirectEndpoints":
            guard let o = val as? [String: Any] else { return nil }
            let lanIpv4 = (o["lan_ipv4"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let tailscaleIp = (o["tailscale_ip"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let rawIpv6s = (o["global_ipv6s"] as? [String]) ?? []
            var globalIpv6s: [String] = []
            for raw in rawIpv6s {
                let clean = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                if !clean.isEmpty && !globalIpv6s.contains(clean) {
                    globalIpv6s.append(clean)
                    if globalIpv6s.count >= 8 { break }
                }
            }
            let port = clampedUInt16(o["port"])
            return .hostDirectEndpoints(
                lanIpv4: lanIpv4,
                tailscaleIp: tailscaleIp,
                globalIpv6s: globalIpv6s,
                port: port
            )

        case "DesktopStateV2":
            guard let o = val as? [String: Any] else { return nil }
            let state = VelaDesktopStateV2(
                sessionId: clampedUInt32(o["session_id"]),
                desktopEpoch: (o["desktop_epoch"] as? NSNumber)?.uint64Value ?? 0,
                state: VelaDesktopStateKind.fromWire(o["state"] as? String),
                desktopName: o["desktop_name"] as? String ?? "",
                canCaptureSecureDesktop: (o["can_capture_secure_desktop"] as? Bool) ?? false,
                canSendSas: (o["can_send_sas"] as? Bool) ?? false,
                inputFrozen: (o["input_frozen"] as? Bool) ?? false,
                suggestedUsername: o["suggested_username"] as? String ?? ""
            )
            return .desktopStateV2(state)

        case "DisplayGeometryV2":
            guard let o = val as? [String: Any] else { return nil }
            let rawDisplays = (o["displays"] as? [[String: Any]]) ?? []
            func readRect4(_ raw: Any?) -> [Int32] {
                guard let arr = raw as? [NSNumber], arr.count == 4 else { return [0, 0, 0, 0] }
                return arr.map { $0.int32Value }
            }
            let displays: [VelaDisplayGeometryEntryV2] = rawDisplays.map { d in
                VelaDisplayGeometryEntryV2(
                    epoch: (d["epoch"] as? NSNumber)?.uint64Value ?? 0,
                    stableDeviceId: d["stable_device_id"] as? String ?? "",
                    displayId: d["display_id"] as? String ?? "",
                    desktopEpoch: (d["desktop_epoch"] as? NSNumber)?.uint64Value ?? 0,
                    monitorRectPx: readRect4(d["monitor_rect_px"]),
                    workAreaPx: readRect4(d["work_area_px"]),
                    virtualDesktopRectPx: readRect4(d["virtual_desktop_rect_px"]),
                    dpiX: clampedUInt32(d["dpi_x"]),
                    dpiY: clampedUInt32(d["dpi_y"]),
                    dpiPercent: clampedUInt32(d["dpi_percent"]),
                    rotation: clampedUInt16(d["rotation"]),
                    captureRectPx: readRect4(d["capture_rect_px"]),
                    encodedWidth: clampedUInt16(d["encoded_width"]),
                    encodedHeight: clampedUInt16(d["encoded_height"]),
                    contentViewportPx: readRect4(d["content_viewport_px"]),
                    isPrimary: (d["is_primary"] as? Bool) ?? false,
                    isVirtual: (d["is_virtual"] as? Bool) ?? false
                )
            }
            let activeStableDeviceId = (o["active_stable_device_id"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            let targetReselectRequired = (o["target_reselect_required"] as? Bool) ?? false
            return .displayGeometryV2(
                displays: displays,
                activeStableDeviceId: activeStableDeviceId,
                targetReselectRequired: targetReselectRequired
            )

        case "ProtocolExtensionCapabilities":
            guard let o = val as? [String: Any] else { return nil }
            return .protocolExtensionCapabilities(
                version: clampedUInt16(o["version"], default: 1),
                supportsDesktopStateV2: (o["supports_desktop_state_v2"] as? Bool) ?? false,
                supportsDisplayGeometryV2: (o["supports_display_geometry_v2"] as? Bool) ?? false
            )

        case "UnlockSessionResponse":
            guard let o = val as? [String: Any] else { return nil }
            let errorCode = (o["error_code"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            return .unlockSessionResponse(
                requestId: clampedUInt32(o["request_id"]),
                accepted: (o["accepted"] as? Bool) ?? false,
                errorCode: errorCode,
                message: o["message"] as? String ?? ""
            )

        case "MediaCapabilitiesV2":
            guard let o = val as? [String: Any] else { return nil }
            return .mediaCapabilitiesV2(
                supportsUnlockedStillOverlay: o["supports_unlocked_still_overlay"] as? Bool,
                colorRange: o["color_range"] as? String,
                mediaFlags: clampedUInt32(o["media_flags"], default: 0)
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
    case axTreeResponse(
        requestId: UInt32,
        generation: UInt32,
        windowId: UInt32?,
        truncated: Bool,
        elapsedMs: UInt16,
        elements: [VelaAxElementNode]
    )
    case axActionResponse(
        requestId: UInt32,
        ok: Bool,
        errorCode: String?,
        message: String,
        retryable: Bool
    )
    case agentError(
        requestId: UInt32,
        code: String,
        message: String,
        retryable: Bool
    )
    case liveSessionEvent(eventJSON: String)
    case windowLocationsResponse(requestId: UInt32, windows: [VelaWindowLocation])
    case rtcMediaCapabilities(
        version: UInt16,
        maxDatagramBytes: UInt16,
        fecSchemes: UInt8,
        adaptiveEnabled: Bool
    )
    case hostDirectEndpoints(
        lanIpv4: String,
        tailscaleIp: String,
        globalIpv6s: [String],
        port: UInt16
    )
    case desktopStateV2(VelaDesktopStateV2)
    case displayGeometryV2(
        displays: [VelaDisplayGeometryEntryV2],
        activeStableDeviceId: String?,
        targetReselectRequired: Bool
    )
    case protocolExtensionCapabilities(
        version: UInt16,
        supportsDesktopStateV2: Bool,
        supportsDisplayGeometryV2: Bool
    )
    case unlockSessionResponse(
        requestId: UInt32,
        accepted: Bool,
        errorCode: String?,
        message: String
    )
    case mediaCapabilitiesV2(
        supportsUnlockedStillOverlay: Bool?,
        colorRange: String?,
        mediaFlags: UInt32
    )
    case disconnect
}
