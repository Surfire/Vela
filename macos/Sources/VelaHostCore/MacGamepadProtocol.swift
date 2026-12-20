import Foundation

/// Wire constants matching `core/vela-protocol/src/lib.rs` (`FastInputOp::GamepadState = 5`).
public enum VelaGamepadConstants {
    public static let maxSlots: Int = 4
    public static let flagSlotMask: UInt8 = 0x03
    public static let flagReliableEdge: UInt8 = 0x10
}

/// Canonical 16-bit gamepad button bitmask carried in `FastInputPacket.aux`.
public enum VelaGamepadButtons {
    public static let dpadUp: UInt16 = 0x0001
    public static let dpadDown: UInt16 = 0x0002
    public static let dpadLeft: UInt16 = 0x0004
    public static let dpadRight: UInt16 = 0x0008
    public static let start: UInt16 = 0x0010
    public static let back: UInt16 = 0x0020
    public static let leftThumb: UInt16 = 0x0040
    public static let rightThumb: UInt16 = 0x0080
    public static let leftShoulder: UInt16 = 0x0100
    public static let rightShoulder: UInt16 = 0x0200
    public static let guide: UInt16 = 0x0400
    public static let touchpad: UInt16 = 0x0800
    /// Bottom face button (Xbox A / PlayStation Cross).
    public static let south: UInt16 = 0x1000
    /// Right face button (Xbox B / PlayStation Circle).
    public static let east: UInt16 = 0x2000
    /// Left face button (Xbox X / PlayStation Square).
    public static let west: UInt16 = 0x4000
    /// Top face button (Xbox Y / PlayStation Triangle).
    public static let north: UInt16 = 0x8000
}

/// Physical controller transport backing a connected macOS gamepad.
public enum VelaGamepadTransportKind: String, Sendable, Equatable {
    case usbGip = "usb_gip"
    case gameController = "game_controller"
}

/// Detected controller family used to select the remote virtual controller target (`Xbox360` vs `DualShock4`).
public enum VelaGamepadHardwareProfile: String, Sendable, Equatable {
    case xbox
    case playStationDualSense
    case playStationDualShock
    case nintendoSwitch
    case generic

    public var isPlayStation: Bool {
        self == .playStationDualSense || self == .playStationDualShock
    }

    public var defaultTargetKind: VelaGamepadKind {
        isPlayStation ? .dualShock4 : .xbox360
    }

    public static func detect(vendorId: UInt16, productId: UInt16, name: String) -> VelaGamepadHardwareProfile {
        let lower = name.lowercased()
        if vendorId == 0x054C {
            switch productId {
            case 0x0CE6, 0x0DF2:
                return .playStationDualSense
            case 0x05C4, 0x09CC:
                return .playStationDualShock
            default:
                return lower.contains("dualsense") ? .playStationDualSense : .playStationDualShock
            }
        }
        if vendorId == 0x057E {
            return .nintendoSwitch
        }
        if vendorId == 0x045E {
            return .xbox
        }
        if lower.contains("dualsense") {
            return .playStationDualSense
        }
        if lower.contains("dualshock") {
            return .playStationDualShock
        }
        if lower.contains("xbox") {
            return .xbox
        }
        if lower.contains("pro controller") || lower.contains("nintendo") || lower.contains("joy-con") {
            return .nintendoSwitch
        }
        if lower.contains("wireless controller") {
            return .playStationDualShock
        }
        return .generic
    }
}

/// Metadata describing one physical gamepad discovered by macOS Desktop Client.
public struct VelaGamepadDeviceInfo: Sendable, Equatable, Identifiable {
    public let id: String
    public let transport: VelaGamepadTransportKind
    public let name: String
    public let vendorId: UInt16
    public let productId: UInt16
    public let profile: VelaGamepadHardwareProfile
    public let targetKind: VelaGamepadKind
    public let supportsRumble: Bool

    public init(
        id: String,
        transport: VelaGamepadTransportKind,
        name: String,
        vendorId: UInt16,
        productId: UInt16,
        profile: VelaGamepadHardwareProfile? = nil,
        targetKind: VelaGamepadKind? = nil,
        supportsRumble: Bool
    ) {
        let resolvedProfile = profile ?? VelaGamepadHardwareProfile.detect(
            vendorId: vendorId,
            productId: productId,
            name: name
        )
        self.id = id
        self.transport = transport
        self.name = name
        self.vendorId = vendorId
        self.productId = productId
        self.profile = resolvedProfile
        self.targetKind = targetKind ?? resolvedProfile.defaultTargetKind
        self.supportsRumble = supportsRumble
    }
}

/// Actionable diagnostic emitted when a USB GIP controller cannot be opened due to exclusive ownership
/// by another userspace process (e.g., `"pid 52477, Microsoft Edge"`).
public struct VelaGamepadAccessConflict: Sendable, Equatable, Identifiable {
    public let id: String
    public let name: String
    public let vendorId: UInt16
    public let productId: UInt16
    public let rawOwner: String
    public let ownerAppName: String
    public let isSystemHidDriver: Bool

    public init(
        id: String,
        name: String,
        vendorId: UInt16,
        productId: UInt16,
        rawOwner: String
    ) {
        self.id = id
        self.name = name
        self.vendorId = vendorId
        self.productId = productId
        self.rawOwner = rawOwner
        self.ownerAppName = Self.extractOwnerAppName(from: rawOwner)
        self.isSystemHidDriver = Self.detectSystemHidOwner(rawOwner)
    }

    public var userMessage: String {
        if !ownerAppName.isEmpty {
            return "检测到「\(name)」，但 USB 接口正被 \(ownerAppName) 占用；关闭占用页面或退出 \(ownerAppName) 后会自动接管"
        }
        return "检测到「\(name)」，但 USB 接口正被其他应用独占；关闭占用手柄的程序后会自动接管"
    }

    /// Parses macOS IORegistry `UsbExclusiveOwner` strings such as `"pid 52477, Microsoft Edge"`
    /// into a concise app name (`"Microsoft Edge"`).
    public static func extractOwnerAppName(from rawOwner: String) -> String {
        let trimmed = rawOwner.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        if let comma = trimmed.firstIndex(of: ",") {
            let after = trimmed[trimmed.index(after: comma)...].trimmingCharacters(in: .whitespacesAndNewlines)
            if !after.isEmpty {
                return after
            }
        }
        return trimmed
    }

    /// Returns `true` when the USB interface owner is macOS's own GameController/HID driver stack
    /// (in which case `GCController` handles the controller natively and no conflict should be shown).
    public static func detectSystemHidOwner(_ rawOwner: String) -> Bool {
        let lower = rawOwner.lowercased()
        if lower.isEmpty { return false }
        return lower.contains("appleuserhid")
            || lower.contains("iohid")
            || lower.contains("gamecontroller")
            || lower.contains("gcagent")
            || lower.contains("driverkit")
    }
}

/// Canonical cross-platform gamepad state matching `core/vela-protocol::GamepadState`.
///
/// Axis sign convention:
/// - `lx`, `rx` in `[-1.0, +1.0]`: `-1.0` = left, `+1.0` = right.
/// - `ly`, `ry` in `[-1.0, +1.0]`: `+1.0` = UP, `-1.0` = DOWN.
/// - `lt`, `rt` in `0...255`.
public struct VelaGamepadSnapshot: Sendable, Equatable {
    public let slot: UInt8
    public let buttons: UInt16
    public let lx: Float
    public let ly: Float
    public let rx: Float
    public let ry: Float
    public let lt: UInt8
    public let rt: UInt8

    public init(
        slot: UInt8 = 0,
        buttons: UInt16 = 0,
        lx: Float = 0,
        ly: Float = 0,
        rx: Float = 0,
        ry: Float = 0,
        lt: UInt8 = 0,
        rt: UInt8 = 0
    ) {
        self.slot = slot
        self.buttons = buttons
        self.lx = lx
        self.ly = ly
        self.rx = rx
        self.ry = ry
        self.lt = lt
        self.rt = rt
    }

    public static func neutral(slot: UInt8 = 0) -> VelaGamepadSnapshot {
        VelaGamepadSnapshot(slot: min(slot, UInt8(VelaGamepadConstants.maxSlots - 1)))
    }

    public var isNeutral: Bool {
        buttons == 0 && lx == 0 && ly == 0 && rx == 0 && ry == 0 && lt == 0 && rt == 0
    }

    public func sanitized() -> VelaGamepadSnapshot {
        VelaGamepadSnapshot(
            slot: slot & VelaGamepadConstants.flagSlotMask,
            buttons: buttons,
            lx: Self.sanitizeAxis(lx),
            ly: Self.sanitizeAxis(ly),
            rx: Self.sanitizeAxis(rx),
            ry: Self.sanitizeAxis(ry),
            lt: lt,
            rt: rt
        )
    }

    /// Losslessly packs dual 8-bit triggers `(lt, rt)` into `FastInputPacket.f4` (`0.0...65535.0`).
    public func packTriggers() -> Float {
        Float((UInt16(lt) << 8) | UInt16(rt))
    }

    public static func unpackTriggers(_ packed: Float) -> (lt: UInt8, rt: UInt8) {
        guard packed.isFinite, packed > 0 else { return (0, 0) }
        let clamped = min(max(packed, 0), 65_535).rounded()
        let raw = UInt16(clamped)
        return (UInt8((raw >> 8) & 0xFF), UInt8(raw & 0xFF))
    }

    public func fastInputFlags(reliableEdge: Bool) -> UInt8 {
        (slot & VelaGamepadConstants.flagSlotMask) | (reliableEdge ? VelaGamepadConstants.flagReliableEdge : 0)
    }

    private static func sanitizeAxis(_ value: Float) -> Float {
        guard value.isFinite else { return 0 }
        let clamped = min(max(value, -1), 1)
        return clamped == 0 ? 0 : clamped
    }
}

/// Snapshot emitted by `MacGamepadSlotRouter` paired with its transport reliability hint.
public struct VelaGamepadEmittedState: Sendable, Equatable {
    public let snapshot: VelaGamepadSnapshot
    public let reliableEdge: Bool

    public init(snapshot: VelaGamepadSnapshot, reliableEdge: Bool) {
        self.snapshot = snapshot
        self.reliableEdge = reliableEdge
    }
}

/// Deadzone and axis normalization helpers matching Android `HardwareGamepadBridge`.
public enum MacGamepadDeadzone {
    public static let defaultStickDeadzone: Float = 0.08
    public static let defaultTriggerDeadzone: Float = 0.03

    /// Applies circular radial deadzone with linear rescaling from `[deadzone, 1.0]` to `[0.0, 1.0]`
    /// and unit-circle clamping so diagonal deflection never exceeds magnitude `1.0`.
    public static func applyRadialStick(
        rawX: Float,
        rawY: Float,
        deadzone: Float = defaultStickDeadzone
    ) -> (x: Float, y: Float) {
        let dz = deadzone.isFinite ? min(max(deadzone, 0.05), 0.15) : defaultStickDeadzone
        let x = rawX.isFinite ? min(max(rawX, -1), 1) : 0
        let y = rawY.isFinite ? min(max(rawY, -1), 1) : 0
        let mag = hypot(x, y)
        guard mag.isFinite, mag > dz else { return (0, 0) }

        let clampedMag = min(mag, 1)
        let rescaled = min(max((clampedMag - dz) / (1 - dz), 0), 1)
        let scale = rescaled / mag
        let outX = min(max(x * scale, -1), 1)
        let outY = min(max(y * scale, -1), 1)
        return (outX == 0 ? 0 : outX, outY == 0 ? 0 : outY)
    }

    public static func applyTrigger(
        rawTrigger: Float,
        deadzone: Float = defaultTriggerDeadzone
    ) -> UInt8 {
        let dz = deadzone.isFinite ? min(max(deadzone, 0), 0.25) : defaultTriggerDeadzone
        let value = rawTrigger.isFinite ? min(max(rawTrigger, 0), 1) : 0
        guard value > dz else { return 0 }
        let rescaled = min(max((value - dz) / (1 - dz), 0), 1)
        return UInt8(min(max(Int((rescaled * 255).rounded()), 0), 255))
    }

    /// Converts signed 16-bit stick axis (`-32768...32767`) into normalized `[-1.0, +1.0]`.
    public static func signedInt16ToAxis(_ raw: Int16) -> Float {
        if raw >= 0 {
            return Float(raw) / 32_767.0
        }
        return Float(raw) / 32_768.0
    }
}

/// Raw parsed input frame from an Xbox One / Elite / Series USB GIP `0x20` packet.
public struct MacXboxGipRawInput: Sendable, Equatable {
    /// Canonical button mask excluding `guide` (which arrives separately in `0x07` packets).
    public let buttons: UInt16
    /// Normalized triggers (`0.0...1.0`, from 10-bit `0...1023`).
    public let leftTrigger: Float
    public let rightTrigger: Float
    /// Normalized sticks (`-1.0...+1.0`, `+Y` = UP).
    public let lx: Float
    public let ly: Float
    public let rx: Float
    public let ry: Float

    public init(
        buttons: UInt16,
        leftTrigger: Float,
        rightTrigger: Float,
        lx: Float,
        ly: Float,
        rx: Float,
        ry: Float
    ) {
        self.buttons = buttons
        self.leftTrigger = leftTrigger
        self.rightTrigger = rightTrigger
        self.lx = lx
        self.ly = ly
        self.rx = rx
        self.ry = ry
    }
}

/// Decoded Xbox One USB GIP incoming packet event.
public enum MacXboxGipEvent: Sendable, Equatable {
    case input(MacXboxGipRawInput)
    case guideButton(pressed: Bool, needsAck: Bool, sequence: UInt8, payloadLength: UInt8)
    case announce(sequence: UInt8, needsAck: Bool, payloadLength: UInt8)
    case other(command: UInt8, needsAck: Bool, sequence: UInt8, payloadLength: UInt8)
}

/// Pure, hardware-free Microsoft Xbox One / Elite / Series USB GIP wire codec.
///
/// Reference wire layout verified against Linux `drivers/input/joystick/xpad.c` & SDL3 `hidapi_xboxone.c`:
/// - Interface: `bInterfaceClass = 0xFF`, `bInterfaceSubClass = 0x47`, `bInterfaceProtocol = 0xD0`.
/// - Power-on: `[0x05, 0x20, seq, 0x01, 0x00]` (plus `[0x05, 0x20, seq, 0x0F, 0x06]` for One S/Series/Elite 2).
/// - Input `0x20` (18+ bytes): buttons in bytes 4..5, 10-bit LE triggers in bytes 6..9, LE `i16` sticks in bytes 10..17 (`+Y` = UP).
/// - Guide `0x07` (5+ bytes): `bytes[4] & 0x01`; must ACK when `flags & 0x10 != 0`.
/// - Rumble `0x09` (13 bytes): motor magnitudes `0...100`, duration in `10ms` units.
public enum MacXboxGipCodec {
    public static let gipInterfaceClass: UInt8 = 0xFF
    public static let gipInterfaceSubClass: UInt8 = 0x47
    public static let gipInterfaceProtocol: UInt8 = 0xD0

    public static let vendorMicrosoft: UInt16 = 0x045E

    /// Known Microsoft Xbox One / Elite / Series USB GIP product IDs.
    public static let knownMicrosoftGipProductIds: Set<UInt16> = [
        0x02D1, // Original Xbox One Controller (Model 1537)
        0x02DD, // Xbox One Controller (Model 1697, 3.5mm jack)
        0x02E3, // Xbox One Elite Wireless Controller (Series 1)
        0x02EA, // Xbox One S Controller (Model 1708, USB mode)
        0x0B00, // Xbox Elite Wireless Controller Series 2 (USB mode)
        0x0B12, // Xbox Series X|S Controller (Model 1914, USB mode)
    ]

    /// Known licensed Xbox One wired GIP vendors (Microsoft, PDP, PowerA, Razer, 8BitDo, Hori, Mad Catz).
    public static let knownGipVendorIds: Set<UInt16> = [
        0x045E, // Microsoft
        0x0E6F, // PDP
        0x24C6, // PowerA
        0x1532, // Razer
        0x2DC8, // 8BitDo
        0x0F0D, // Hori
        0x0738, // Mad Catz
    ]

    public static func isSupportedGipInterface(
        vendorId: UInt16,
        productId: UInt16,
        interfaceClass: UInt8,
        interfaceSubClass: UInt8,
        interfaceProtocol: UInt8
    ) -> Bool {
        guard interfaceClass == gipInterfaceClass,
              interfaceSubClass == gipInterfaceSubClass,
              interfaceProtocol == gipInterfaceProtocol else {
            return false
        }
        // Any Microsoft GIP interface (045E + FF/47/D0) or licensed GIP controller vendor is supported.
        _ = productId
        return knownGipVendorIds.contains(vendorId)
    }

    /// Returns `true` when an `IOUSBHostDevice` represents a vendor-specific Xbox GIP controller
    /// (such as original Xbox One `045e:02d1` declaring `bDeviceClass = 0xFF / 0x47 / 0xD0`).
    ///
    /// macOS does not attach `AppleUSBHostCompositeDevice` to vendor-specific (`0xFF`) devices
    /// without a kernel/DriverKit driver, leaving them unconfigured (`kUSBCurrentConfiguration`
    /// absent or `0`) with zero `IOUSBHostInterface` children until a userspace client sends
    /// USB `SET_CONFIGURATION(1)`.
    public static func isSupportedGipDevice(
        vendorId: UInt16,
        productId: UInt16,
        deviceClass: UInt8,
        deviceSubClass: UInt8,
        deviceProtocol: UInt8
    ) -> Bool {
        guard knownGipVendorIds.contains(vendorId) else { return false }
        if deviceClass == gipInterfaceClass
            && deviceSubClass == gipInterfaceSubClass
            && deviceProtocol == gipInterfaceProtocol {
            return true
        }
        return vendorId == vendorMicrosoft
            && deviceClass == gipInterfaceClass
            && knownMicrosoftGipProductIds.contains(productId)
    }

    /// Returns `true` when a USB device has no active configuration (`kUSBCurrentConfiguration`
    /// missing or `0`) and therefore needs `SET_CONFIGURATION` before its interfaces appear.
    public static func needsUsbConfiguration(currentConfiguration: UInt8?) -> Bool {
        (currentConfiguration ?? 0) == 0
    }

    public static func friendlyProductName(
        vendorId: UInt16,
        productId: UInt16,
        usbProductName: String?
    ) -> String {
        if vendorId == vendorMicrosoft {
            switch productId {
            case 0x02D1: return "Xbox One 手柄 (USB)"
            case 0x02DD: return "Xbox One 手柄 (USB)"
            case 0x02E3: return "Xbox Elite 手柄 (USB)"
            case 0x02EA: return "Xbox One S 手柄 (USB)"
            case 0x0B00: return "Xbox Elite 2 手柄 (USB)"
            case 0x0B12: return "Xbox Series 手柄 (USB)"
            default: break
            }
        }
        let trimmed = usbProductName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !trimmed.isEmpty && trimmed.lowercased() != "controller" {
            return "\(trimmed) (USB)"
        }
        return "Xbox USB 手柄"
    }

    /// Returns the ordered GIP initialization / power-on packets to write to Interrupt OUT.
    public static func initPackets(
        vendorId: UInt16,
        productId: UInt16,
        startingSequence: UInt8 = 0
    ) -> [[UInt8]] {
        var packets: [[UInt8]] = [
            // Standard Microsoft GIP Power-On (turns Guide LED solid & starts 0x20 input reports).
            [0x05, 0x20, startingSequence, 0x01, 0x00]
        ]
        // Xbox One S / Elite 2 / Series X|S newer firmwares accept the secondary 0x0F 0x06 init packet.
        if vendorId == vendorMicrosoft && (productId == 0x02EA || productId == 0x0B00 || productId == 0x0B12) {
            packets.append([0x05, 0x20, startingSequence &+ 1, 0x0F, 0x06])
        }
        return packets
    }

    /// Builds a 13-byte GIP ACK packet when an incoming command sets the needs-ACK flag (`0x10`).
    public static func ackPacket(
        command: UInt8,
        sequence: UInt8,
        payloadLength: UInt8
    ) -> [UInt8] {
        [
            0x01, 0x20, sequence, 0x09,
            0x00, command, 0x20, payloadLength,
            0x00, 0x00, 0x00, 0x00, 0x00
        ]
    }

    /// Parses one raw USB Interrupt IN packet from a GIP controller.
    public static func parseIncomingPacket(_ bytes: [UInt8]) -> MacXboxGipEvent? {
        guard bytes.count >= 4 else { return nil }
        let cmd = bytes[0]
        let flags = bytes[1]
        let seq = bytes[2]
        let payloadLen = bytes[3]
        let needsAck = (flags & 0x10) != 0

        switch cmd {
        case 0x20:
            guard bytes.count >= 18 else { return nil }
            let b0 = bytes[4]
            let b1 = bytes[5]
            var buttons: UInt16 = 0
            if (b0 & 0x04) != 0 { buttons |= VelaGamepadButtons.start }
            if (b0 & 0x08) != 0 { buttons |= VelaGamepadButtons.back }
            if (b0 & 0x10) != 0 { buttons |= VelaGamepadButtons.south }
            if (b0 & 0x20) != 0 { buttons |= VelaGamepadButtons.east }
            if (b0 & 0x40) != 0 { buttons |= VelaGamepadButtons.west }
            if (b0 & 0x80) != 0 { buttons |= VelaGamepadButtons.north }

            if (b1 & 0x01) != 0 { buttons |= VelaGamepadButtons.dpadUp }
            if (b1 & 0x02) != 0 { buttons |= VelaGamepadButtons.dpadDown }
            if (b1 & 0x04) != 0 { buttons |= VelaGamepadButtons.dpadLeft }
            if (b1 & 0x08) != 0 { buttons |= VelaGamepadButtons.dpadRight }
            if (b1 & 0x10) != 0 { buttons |= VelaGamepadButtons.leftShoulder }
            if (b1 & 0x20) != 0 { buttons |= VelaGamepadButtons.rightShoulder }
            if (b1 & 0x40) != 0 { buttons |= VelaGamepadButtons.leftThumb }
            if (b1 & 0x80) != 0 { buttons |= VelaGamepadButtons.rightThumb }

            let rawLt = min(readUInt16LE(bytes, offset: 6) & 0x03FF, 1023)
            let rawRt = min(readUInt16LE(bytes, offset: 8) & 0x03FF, 1023)
            let lx = MacGamepadDeadzone.signedInt16ToAxis(readInt16LE(bytes, offset: 10))
            let ly = MacGamepadDeadzone.signedInt16ToAxis(readInt16LE(bytes, offset: 12))
            let rx = MacGamepadDeadzone.signedInt16ToAxis(readInt16LE(bytes, offset: 14))
            let ry = MacGamepadDeadzone.signedInt16ToAxis(readInt16LE(bytes, offset: 16))

            return .input(MacXboxGipRawInput(
                buttons: buttons,
                leftTrigger: Float(rawLt) / 1023.0,
                rightTrigger: Float(rawRt) / 1023.0,
                lx: lx,
                ly: ly,
                rx: rx,
                ry: ry
            ))

        case 0x07:
            guard bytes.count >= 5 else { return nil }
            let pressed = (bytes[4] & 0x01) != 0
            return .guideButton(
                pressed: pressed,
                needsAck: needsAck,
                sequence: seq,
                payloadLength: payloadLen
            )

        case 0x02:
            return .announce(sequence: seq, needsAck: needsAck, payloadLength: payloadLen)

        default:
            return .other(command: cmd, needsAck: needsAck, sequence: seq, payloadLength: payloadLen)
        }
    }

    /// Encodes a canonical Vela `GamepadRumble` command into a 13-byte Xbox GIP `0x09` packet.
    ///
    /// GIP motor intensities use `0...100` percentage and duration is encoded in `10ms` ticks
    /// (`0` stops motors immediately; non-zero pulses get a 50ms overlap cushion so 200ms ViGEmBus
    /// sustained refreshes never stutter).
    public static func encodeRumblePacket(
        sequence: UInt8,
        largeMotor: UInt8,
        smallMotor: UInt8,
        durationMs: UInt16
    ) -> [UInt8] {
        let left = scaleMotorToGipPercent(largeMotor)
        let right = scaleMotorToGipPercent(smallMotor)
        let durationTicks: UInt8
        if left == 0 && right == 0 {
            durationTicks = 0
        } else if durationMs == 0 {
            durationTicks = 0xFF
        } else {
            let paddedMs = Int(durationMs) + 50
            let ticks = (paddedMs + 9) / 10
            durationTicks = UInt8(min(max(ticks, 5), 255))
        }
        return [
            0x09, 0x00, sequence, 0x09,
            0x00, 0x0F, 0x00, 0x00,
            left, right, durationTicks, 0x00, 0x00
        ]
    }

    private static func scaleMotorToGipPercent(_ motor: UInt8) -> UInt8 {
        guard motor > 0 else { return 0 }
        let scaled = (Int(motor) * 100 + 127) / 255
        return UInt8(min(max(scaled, 1), 100))
    }

    private static func readUInt16LE(_ bytes: [UInt8], offset: Int) -> UInt16 {
        UInt16(bytes[offset]) | (UInt16(bytes[offset + 1]) << 8)
    }

    private static func readInt16LE(_ bytes: [UInt8], offset: Int) -> Int16 {
        Int16(bitPattern: readUInt16LE(bytes, offset: offset))
    }
}

/// Pure, thread-safe 4-slot macOS gamepad state machine matching Android's emission guarantees:
/// - Deterministic lowest-free-slot allocation (`0...3`).
/// - Circular radial stick deadzone & trigger deadzone.
/// - Independent tracking of GIP Guide button (`0x07`) alongside standard input reports (`0x20`).
/// - Immediate `reliableEdge = true` emission on button edges, neutral transitions, focus-loss reset,
///   and hot-unplug disconnect; 250Hz (`4ms`) coalescing for continuous analog motion.
public final class MacGamepadSlotRouter: @unchecked Sendable {
    public struct Config: Sendable, Equatable {
        public let stickDeadzone: Float
        public let triggerDeadzone: Float
        public let minAnalogIntervalNs: UInt64
        public let analogAxisEpsilon: Float
        public let triggerDeltaThreshold: Int

        public init(
            stickDeadzone: Float = MacGamepadDeadzone.defaultStickDeadzone,
            triggerDeadzone: Float = MacGamepadDeadzone.defaultTriggerDeadzone,
            minAnalogIntervalNs: UInt64 = 4_000_000, // 250Hz
            analogAxisEpsilon: Float = 0.006,
            triggerDeltaThreshold: Int = 2
        ) {
            self.stickDeadzone = stickDeadzone
            self.triggerDeadzone = triggerDeadzone
            self.minAnalogIntervalNs = minAnalogIntervalNs
            self.analogAxisEpsilon = analogAxisEpsilon
            self.triggerDeltaThreshold = max(1, triggerDeltaThreshold)
        }

        public static let `default` = Config()
    }

    private struct SlotRecord {
        let slot: UInt8
        var device: VelaGamepadDeviceInfo
        var baseButtons: UInt16 = 0
        var guidePressed: Bool = false
        var lx: Float = 0
        var ly: Float = 0
        var rx: Float = 0
        var ry: Float = 0
        var lt: UInt8 = 0
        var rt: UInt8 = 0
        var lastEmitted: VelaGamepadSnapshot
        var lastEmitNs: UInt64 = 0
        var hasEmitted: Bool = false

        init(slot: UInt8, device: VelaGamepadDeviceInfo) {
            self.slot = slot
            self.device = device
            self.lastEmitted = VelaGamepadSnapshot.neutral(slot: slot)
        }

        func currentSnapshot() -> VelaGamepadSnapshot {
            let combinedButtons = baseButtons | (guidePressed ? VelaGamepadButtons.guide : 0)
            return VelaGamepadSnapshot(
                slot: slot,
                buttons: combinedButtons,
                lx: lx,
                ly: ly,
                rx: rx,
                ry: ry,
                lt: lt,
                rt: rt
            )
        }

        mutating func clearInputs() {
            baseButtons = 0
            guidePressed = false
            lx = 0
            ly = 0
            rx = 0
            ry = 0
            lt = 0
            rt = 0
        }
    }

    private let lock = NSLock()
    private let config: Config
    private let clockNs: @Sendable () -> UInt64
    private var slots: [SlotRecord?] = Array(repeating: nil, count: VelaGamepadConstants.maxSlots)
    private var deviceToSlot: [String: UInt8] = [:]

    public init(
        config: Config = .default,
        clockNs: @escaping @Sendable () -> UInt64 = { DispatchTime.now().uptimeNanoseconds }
    ) {
        self.config = config
        self.clockNs = clockNs
    }

    /// Registers a physical gamepad in the lowest free slot (`0...3`), or updates it if already present.
    public func registerDevice(_ device: VelaGamepadDeviceInfo) -> (slot: UInt8, isNew: Bool)? {
        lock.withLock {
            if let existing = deviceToSlot[device.id] {
                slots[Int(existing)]?.device = device
                return (existing, false)
            }
            guard let freeIdx = slots.firstIndex(where: { $0 == nil }) else {
                return nil
            }
            let slot = UInt8(freeIdx)
            slots[freeIdx] = SlotRecord(slot: slot, device: device)
            deviceToSlot[device.id] = slot
            return (slot, true)
        }
    }

    /// Removes a disconnected gamepad, returning its slot, device info, and a mandatory neutral
    /// `reliableEdge = true` snapshot so the remote host never retains stuck inputs.
    public func unregisterDevice(id: String) -> (slot: UInt8, device: VelaGamepadDeviceInfo, neutral: VelaGamepadEmittedState)? {
        lock.withLock {
            guard let slot = deviceToSlot.removeValue(forKey: id),
                  let record = slots[Int(slot)] else {
                return nil
            }
            slots[Int(slot)] = nil
            return (
                slot: slot,
                device: record.device,
                neutral: VelaGamepadEmittedState(
                    snapshot: VelaGamepadSnapshot.neutral(slot: slot),
                    reliableEdge: true
                )
            )
        }
    }

    public func device(forSlot slot: UInt8) -> VelaGamepadDeviceInfo? {
        lock.withLock {
            let idx = Int(slot)
            guard idx >= 0 && idx < slots.count else { return nil }
            return slots[idx]?.device
        }
    }

    public func slot(forDeviceId id: String) -> UInt8? {
        lock.withLock { deviceToSlot[id] }
    }

    public func connectedDevices() -> [(slot: UInt8, device: VelaGamepadDeviceInfo)] {
        lock.withLock {
            slots.compactMap { rec in
                guard let rec else { return nil }
                return (rec.slot, rec.device)
            }
        }
    }

    /// Updates an attached device from a full normalized input sample (e.g., `GCExtendedGamepad`).
    /// Includes `guide` directly in `buttons`.
    public func updateFullInput(
        deviceId: String,
        buttons: UInt16,
        rawLx: Float,
        rawLy: Float,
        rawRx: Float,
        rawRy: Float,
        rawLt: Float,
        rawRt: Float,
        nowNs: UInt64? = nil
    ) -> VelaGamepadEmittedState? {
        let ts = nowNs ?? clockNs()
        return lock.withLock {
            guard let slot = deviceToSlot[deviceId], var rec = slots[Int(slot)] else { return nil }
            let left = MacGamepadDeadzone.applyRadialStick(rawX: rawLx, rawY: rawLy, deadzone: config.stickDeadzone)
            let right = MacGamepadDeadzone.applyRadialStick(rawX: rawRx, rawY: rawRy, deadzone: config.stickDeadzone)
            rec.baseButtons = buttons & ~VelaGamepadButtons.guide
            rec.guidePressed = (buttons & VelaGamepadButtons.guide) != 0
            rec.lx = left.x
            rec.ly = left.y
            rec.rx = right.x
            rec.ry = right.y
            rec.lt = MacGamepadDeadzone.applyTrigger(rawTrigger: rawLt, deadzone: config.triggerDeadzone)
            rec.rt = MacGamepadDeadzone.applyTrigger(rawTrigger: rawRt, deadzone: config.triggerDeadzone)
            let emitted = evaluateEmission(&rec, nowNs: ts)
            slots[Int(slot)] = rec
            return emitted
        }
    }

    /// Updates an attached USB GIP controller from a parsed `0x20` report while preserving `guidePressed`.
    public func updateGipInput(
        deviceId: String,
        raw: MacXboxGipRawInput,
        nowNs: UInt64? = nil
    ) -> VelaGamepadEmittedState? {
        let ts = nowNs ?? clockNs()
        return lock.withLock {
            guard let slot = deviceToSlot[deviceId], var rec = slots[Int(slot)] else { return nil }
            let left = MacGamepadDeadzone.applyRadialStick(rawX: raw.lx, rawY: raw.ly, deadzone: config.stickDeadzone)
            let right = MacGamepadDeadzone.applyRadialStick(rawX: raw.rx, rawY: raw.ry, deadzone: config.stickDeadzone)
            rec.baseButtons = raw.buttons & ~VelaGamepadButtons.guide
            rec.lx = left.x
            rec.ly = left.y
            rec.rx = right.x
            rec.ry = right.y
            rec.lt = MacGamepadDeadzone.applyTrigger(rawTrigger: raw.leftTrigger, deadzone: config.triggerDeadzone)
            rec.rt = MacGamepadDeadzone.applyTrigger(rawTrigger: raw.rightTrigger, deadzone: config.triggerDeadzone)
            let emitted = evaluateEmission(&rec, nowNs: ts)
            slots[Int(slot)] = rec
            return emitted
        }
    }

    /// Updates an attached USB GIP controller's Guide button from a `0x07` report without clobbering
    /// face buttons, triggers, or stick positions.
    public func updateGuideButton(
        deviceId: String,
        pressed: Bool,
        nowNs: UInt64? = nil
    ) -> VelaGamepadEmittedState? {
        let ts = nowNs ?? clockNs()
        return lock.withLock {
            guard let slot = deviceToSlot[deviceId], var rec = slots[Int(slot)] else { return nil }
            rec.guidePressed = pressed
            let emitted = evaluateEmission(&rec, nowNs: ts)
            slots[Int(slot)] = rec
            return emitted
        }
    }

    /// Resets all active slots to neutral and returns `reliableEdge = true` zero snapshots for any
    /// slot whose last emitted state was non-neutral (used on window focus loss or host switch).
    public func resetAllToNeutral(nowNs: UInt64? = nil) -> [VelaGamepadEmittedState] {
        let ts = nowNs ?? clockNs()
        return lock.withLock {
            var out: [VelaGamepadEmittedState] = []
            for idx in 0..<slots.count {
                guard var rec = slots[idx] else { continue }
                rec.clearInputs()
                if !rec.lastEmitted.isNeutral {
                    let neutral = VelaGamepadSnapshot.neutral(slot: rec.slot)
                    rec.lastEmitted = neutral
                    rec.lastEmitNs = ts
                    rec.hasEmitted = true
                    out.append(VelaGamepadEmittedState(snapshot: neutral, reliableEdge: true))
                }
                slots[idx] = rec
            }
            return out
        }
    }

    private func evaluateEmission(_ rec: inout SlotRecord, nowNs: UInt64) -> VelaGamepadEmittedState? {
        let candidate = rec.currentSnapshot()
        let prev = rec.lastEmitted

        let buttonsChanged = candidate.buttons != prev.buttons
        let becameNeutral = candidate.isNeutral && !prev.isNeutral
        let leftStickReturnedToZero =
            (prev.lx != 0 || prev.ly != 0) && candidate.lx == 0 && candidate.ly == 0
        let rightStickReturnedToZero =
            (prev.rx != 0 || prev.ry != 0) && candidate.rx == 0 && candidate.ry == 0
        let leftTriggerReturnedToZero = prev.lt > 0 && candidate.lt == 0
        let rightTriggerReturnedToZero = prev.rt > 0 && candidate.rt == 0
        let analogReturnedToZero = leftStickReturnedToZero
            || rightStickReturnedToZero
            || leftTriggerReturnedToZero
            || rightTriggerReturnedToZero
        if buttonsChanged || becameNeutral || analogReturnedToZero {
            rec.lastEmitted = candidate
            rec.lastEmitNs = nowNs
            rec.hasEmitted = true
            return VelaGamepadEmittedState(snapshot: candidate, reliableEdge: true)
        }

        let analogChanged =
            abs(candidate.lx - prev.lx) >= config.analogAxisEpsilon
            || abs(candidate.ly - prev.ly) >= config.analogAxisEpsilon
            || abs(candidate.rx - prev.rx) >= config.analogAxisEpsilon
            || abs(candidate.ry - prev.ry) >= config.analogAxisEpsilon
            || abs(Int(candidate.lt) - Int(prev.lt)) >= config.triggerDeltaThreshold
            || abs(Int(candidate.rt) - Int(prev.rt)) >= config.triggerDeltaThreshold

        guard analogChanged else { return nil }
        if rec.hasEmitted && nowNs >= rec.lastEmitNs && (nowNs - rec.lastEmitNs) < config.minAnalogIntervalNs {
            return nil
        }

        rec.lastEmitted = candidate
        rec.lastEmitNs = nowNs
        rec.hasEmitted = true
        return VelaGamepadEmittedState(snapshot: candidate, reliableEdge: false)
    }
}
