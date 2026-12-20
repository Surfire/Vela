import CVelaCore
import Foundation
import XCTest
@testable import VelaHostCore

final class MacGamepadTests: XCTestCase {
    // MARK: - Canonical Wire Model & Trigger Packing

    func testSnapshotTriggerPackingAndSanitizationMatchRustWireContract() {
        let sample = VelaGamepadSnapshot(
            slot: 2,
            buttons: VelaGamepadButtons.south | VelaGamepadButtons.rightShoulder | VelaGamepadButtons.guide,
            lx: -0.75,
            ly: 1.0,
            rx: 0.5,
            ry: -1.0,
            lt: 200,
            rt: 95
        )
        XCTAssertFalse(sample.isNeutral)
        XCTAssertEqual(sample.fastInputFlags(reliableEdge: false), 0x02)
        XCTAssertEqual(sample.fastInputFlags(reliableEdge: true), 0x12)

        let packed = sample.packTriggers()
        XCTAssertEqual(packed, Float((200 << 8) | 95))
        let unpacked = VelaGamepadSnapshot.unpackTriggers(packed)
        XCTAssertEqual(unpacked.lt, 200)
        XCTAssertEqual(unpacked.rt, 95)

        // Edge bounds & NaN/Inf sanitization
        XCTAssertEqual(VelaGamepadSnapshot.unpackTriggers(Float.nan).lt, 0)
        XCTAssertEqual(VelaGamepadSnapshot.unpackTriggers(-5).rt, 0)
        let full = VelaGamepadSnapshot.unpackTriggers(999_999)
        XCTAssertEqual(full.lt, 255)
        XCTAssertEqual(full.rt, 255)

        let dirty = VelaGamepadSnapshot(
            slot: 7,
            buttons: 0xFFFF,
            lx: Float.nan,
            ly: 2.5,
            rx: -3.2,
            ry: Float.infinity,
            lt: 255,
            rt: 1
        ).sanitized()
        XCTAssertEqual(dirty.slot, 3)
        XCTAssertEqual(dirty.lx, 0)
        XCTAssertEqual(dirty.ly, 1.0)
        XCTAssertEqual(dirty.rx, -1.0)
        XCTAssertEqual(dirty.ry, 0)
    }

    func testHardwareProfileDetectionSelectsExpectedVirtualTarget() {
        XCTAssertEqual(
            VelaGamepadHardwareProfile.detect(vendorId: 0x045E, productId: 0x02D1, name: "Controller"),
            .xbox
        )
        XCTAssertEqual(
            VelaGamepadHardwareProfile.detect(vendorId: 0x045E, productId: 0x02D1, name: "Controller").defaultTargetKind,
            .xbox360
        )

        let dualSense = VelaGamepadHardwareProfile.detect(vendorId: 0x054C, productId: 0x0CE6, name: "DualSense Wireless Controller")
        XCTAssertEqual(dualSense, .playStationDualSense)
        XCTAssertEqual(dualSense.defaultTargetKind, .dualShock4)

        let ds4ByName = VelaGamepadHardwareProfile.detect(vendorId: 0, productId: 0, name: "Wireless Controller")
        XCTAssertEqual(ds4ByName, .playStationDualShock)
        XCTAssertEqual(ds4ByName.defaultTargetKind, .dualShock4)

        let xboxByName = VelaGamepadHardwareProfile.detect(vendorId: 0, productId: 0, name: "Xbox Wireless Controller")
        XCTAssertEqual(xboxByName, .xbox)
        XCTAssertEqual(xboxByName.defaultTargetKind, .xbox360)

        let switchPro = VelaGamepadHardwareProfile.detect(vendorId: 0x057E, productId: 0x2009, name: "Pro Controller")
        XCTAssertEqual(switchPro, .nintendoSwitch)
        XCTAssertEqual(switchPro.defaultTargetKind, .xbox360)
    }

    func testAccessConflictParsesExclusiveOwnerAndFiltersSystemHidDriver() {
        let edgeConflict = VelaGamepadAccessConflict(
            id: "usb-gip:045e:02d1:22300000",
            name: "Xbox One 手柄 (USB)",
            vendorId: 0x045E,
            productId: 0x02D1,
            rawOwner: "pid 52477, Microsoft Edge"
        )
        XCTAssertEqual(edgeConflict.ownerAppName, "Microsoft Edge")
        XCTAssertFalse(edgeConflict.isSystemHidDriver)
        XCTAssertTrue(edgeConflict.userMessage.contains("Microsoft Edge"))
        XCTAssertTrue(edgeConflict.userMessage.contains("Xbox One 手柄 (USB)"))

        let appleHid = VelaGamepadAccessConflict(
            id: "usb-gip:045e:0b12:14100000",
            name: "Xbox Series 手柄 (USB)",
            vendorId: 0x045E,
            productId: 0x0B12,
            rawOwner: "AppleUserHIDDevice"
        )
        XCTAssertTrue(appleHid.isSystemHidDriver)
    }

    // MARK: - Radial Deadzone & Trigger Rescaling

    func testRadialDeadzoneClampsUnitCircleAndRescalesSmoothly() {
        let inside = MacGamepadDeadzone.applyRadialStick(rawX: 0.05, rawY: -0.05, deadzone: 0.08)
        XCTAssertEqual(inside.x, 0)
        XCTAssertEqual(inside.y, 0)

        let fullRight = MacGamepadDeadzone.applyRadialStick(rawX: 1.0, rawY: 0.0, deadzone: 0.08)
        XCTAssertEqual(fullRight.x, 1.0, accuracy: 0.0001)
        XCTAssertEqual(fullRight.y, 0.0, accuracy: 0.0001)

        // Diagonal (1, 1) must clamp onto unit circle without magnitude > 1.0.
        let diag = MacGamepadDeadzone.applyRadialStick(rawX: 1.0, rawY: 1.0, deadzone: 0.08)
        let mag = hypot(diag.x, diag.y)
        XCTAssertLessThanOrEqual(mag, 1.0001)
        XCTAssertEqual(diag.x, diag.y, accuracy: 0.0001)

        XCTAssertEqual(MacGamepadDeadzone.applyTrigger(rawTrigger: 0.02, deadzone: 0.03), 0)
        XCTAssertEqual(MacGamepadDeadzone.applyTrigger(rawTrigger: 1.0, deadzone: 0.03), 255)
    }

    // MARK: - Xbox One USB GIP Wire Codec

    func testXboxGipInterfaceMatchingAndInitPackets() {
        XCTAssertTrue(MacXboxGipCodec.isSupportedGipInterface(
            vendorId: 0x045E,
            productId: 0x02D1,
            interfaceClass: 0xFF,
            interfaceSubClass: 0x47,
            interfaceProtocol: 0xD0
        ))
        XCTAssertFalse(MacXboxGipCodec.isSupportedGipInterface(
            vendorId: 0x045E,
            productId: 0x02D1,
            interfaceClass: 0x03, // HID, not vendor GIP
            interfaceSubClass: 0x47,
            interfaceProtocol: 0xD0
        ))
        XCTAssertFalse(MacXboxGipCodec.isSupportedGipInterface(
            vendorId: 0x1234,
            productId: 0x5678,
            interfaceClass: 0xFF,
            interfaceSubClass: 0x47,
            interfaceProtocol: 0xD0
        ))

        // Original Xbox One (045e:02d1) sends single standard GIP power-on packet.
        let init02d1 = MacXboxGipCodec.initPackets(vendorId: 0x045E, productId: 0x02D1, startingSequence: 3)
        XCTAssertEqual(init02d1, [[0x05, 0x20, 0x03, 0x01, 0x00]])

        // Xbox Series X|S (045e:0b12) sends power-on + secondary 0x0F 0x06 init packet.
        let initSeries = MacXboxGipCodec.initPackets(vendorId: 0x045E, productId: 0x0B12, startingSequence: 0)
        XCTAssertEqual(initSeries, [
            [0x05, 0x20, 0x00, 0x01, 0x00],
            [0x05, 0x20, 0x01, 0x0F, 0x06],
        ])
    }

    func testXboxGipDeviceMatchingAndUnconfiguredDetection() {
        // Original Xbox One (045e:02d1) exposes vendor-specific FF/47/D0 at the device descriptor level.
        XCTAssertTrue(MacXboxGipCodec.isSupportedGipDevice(
            vendorId: 0x045E,
            productId: 0x02D1,
            deviceClass: 0xFF,
            deviceSubClass: 0x47,
            deviceProtocol: 0xD0
        ))
        // Licensed third-party GIP controller declaring FF/47/D0 at device level.
        XCTAssertTrue(MacXboxGipCodec.isSupportedGipDevice(
            vendorId: 0x2DC8, // 8BitDo
            productId: 0x2000,
            deviceClass: 0xFF,
            deviceSubClass: 0x47,
            deviceProtocol: 0xD0
        ))
        // Non-GIP composite device (bDeviceClass = 0x00) is auto-configured by macOS and must not be reconfigured.
        XCTAssertFalse(MacXboxGipCodec.isSupportedGipDevice(
            vendorId: 0x045E,
            productId: 0x02D1,
            deviceClass: 0x00,
            deviceSubClass: 0x00,
            deviceProtocol: 0x00
        ))
        // Unrelated Microsoft vendor-specific USB device (e.g., dongle/camera) must never be touched.
        XCTAssertFalse(MacXboxGipCodec.isSupportedGipDevice(
            vendorId: 0x045E,
            productId: 0x9999,
            deviceClass: 0xFF,
            deviceSubClass: 0x00,
            deviceProtocol: 0x00
        ))
        // Unknown vendor must never be touched.
        XCTAssertFalse(MacXboxGipCodec.isSupportedGipDevice(
            vendorId: 0x1234,
            productId: 0x02D1,
            deviceClass: 0xFF,
            deviceSubClass: 0x47,
            deviceProtocol: 0xD0
        ))

        // Configuration state check: missing or 0 requires SET_CONFIGURATION; non-zero must be left alone.
        XCTAssertTrue(MacXboxGipCodec.needsUsbConfiguration(currentConfiguration: nil))
        XCTAssertTrue(MacXboxGipCodec.needsUsbConfiguration(currentConfiguration: 0))
        XCTAssertFalse(MacXboxGipCodec.needsUsbConfiguration(currentConfiguration: 1))
    }

    func testXboxGipInputPacketParsingCoversAllButtonsTriggersAndAxes() {
        // Construct a full 18-byte GIP 0x20 input report:
        // byte 4: Start(0x04) | Back(0x08) | A(0x10) | B(0x20) | X(0x40) | Y(0x80) = 0xFC
        // byte 5: Up(0x01) | Left(0x04) | LB(0x10) | RB(0x20) | LS(0x40) | RS(0x80) = 0xF5
        // LT = 1023 (0x03FF), RT = 512 (0x0200)
        // LX = -32768 (0x8000), LY = +32767 (0x7FFF -> UP), RX = +16384 (0x4000), RY = -16384 (0xC000 -> DOWN)
        let packet: [UInt8] = [
            0x20, 0x00, 0x07, 0x0E,
            0xFC, 0xF5,
            0xFF, 0x03, // LT = 1023
            0x00, 0x02, // RT = 512
            0x00, 0x80, // LX = -32768
            0xFF, 0x7F, // LY = +32767 (+Y = UP)
            0x00, 0x40, // RX = +16384
            0x00, 0xC0, // RY = -16384 (-Y = DOWN)
        ]

        guard case let .input(raw) = MacXboxGipCodec.parseIncomingPacket(packet) else {
            XCTFail("Expected .input event from 18-byte GIP 0x20 report")
            return
        }

        let expectedButtons: UInt16 =
            VelaGamepadButtons.start
            | VelaGamepadButtons.back
            | VelaGamepadButtons.south
            | VelaGamepadButtons.east
            | VelaGamepadButtons.west
            | VelaGamepadButtons.north
            | VelaGamepadButtons.dpadUp
            | VelaGamepadButtons.dpadLeft
            | VelaGamepadButtons.leftShoulder
            | VelaGamepadButtons.rightShoulder
            | VelaGamepadButtons.leftThumb
            | VelaGamepadButtons.rightThumb
        XCTAssertEqual(raw.buttons, expectedButtons)
        XCTAssertEqual(raw.leftTrigger, 1.0, accuracy: 0.001)
        XCTAssertEqual(raw.rightTrigger, 512.0 / 1023.0, accuracy: 0.001)
        XCTAssertEqual(raw.lx, -1.0, accuracy: 0.001)
        XCTAssertEqual(raw.ly, 1.0, accuracy: 0.001)
        XCTAssertEqual(raw.rx, 16384.0 / 32767.0, accuracy: 0.001)
        XCTAssertEqual(raw.ry, -0.5, accuracy: 0.001)
    }

    func testXboxGipGuideButtonAckAndRumbleEncoding() {
        // Guide button press with needs-ACK flag (0x30 = 0x20 | 0x10).
        let guidePress: [UInt8] = [0x07, 0x30, 0x2A, 0x02, 0x01, 0x5B]
        guard case let .guideButton(pressed, needsAck, seq, payloadLen) = MacXboxGipCodec.parseIncomingPacket(guidePress) else {
            XCTFail("Expected .guideButton event")
            return
        }
        XCTAssertTrue(pressed)
        XCTAssertTrue(needsAck)
        XCTAssertEqual(seq, 0x2A)
        XCTAssertEqual(payloadLen, 0x02)

        let ack = MacXboxGipCodec.ackPacket(command: 0x07, sequence: seq, payloadLength: payloadLen)
        XCTAssertEqual(ack, [
            0x01, 0x20, 0x2A, 0x09,
            0x00, 0x07, 0x20, 0x02,
            0x00, 0x00, 0x00, 0x00, 0x00
        ])

        // Dual-motor rumble (large=255 -> 100, small=128 -> 50, duration=300ms -> 350ms = 35 ticks).
        let rumble = MacXboxGipCodec.encodeRumblePacket(sequence: 9, largeMotor: 255, smallMotor: 128, durationMs: 300)
        XCTAssertEqual(rumble, [
            0x09, 0x00, 0x09, 0x09,
            0x00, 0x0F, 0x00, 0x00,
            100, 50, 35, 0x00, 0x00
        ])

        // Tiny non-zero rumble must not round down to 0.
        let subtle = MacXboxGipCodec.encodeRumblePacket(sequence: 10, largeMotor: 1, smallMotor: 0, durationMs: 0)
        XCTAssertEqual(subtle[8], 1)
        XCTAssertEqual(subtle[9], 0)
        XCTAssertEqual(subtle[10], 0xFF)

        // Immediate stop clears motors and duration to 0.
        let stop = MacXboxGipCodec.encodeRumblePacket(sequence: 11, largeMotor: 0, smallMotor: 0, durationMs: 300)
        XCTAssertEqual(stop[8], 0)
        XCTAssertEqual(stop[9], 0)
        XCTAssertEqual(stop[10], 0)
    }

    // MARK: - 4-Slot Router, Guide Merging, Throttling & Focus Loss

    func testSlotRouterAllocates4SlotsMergesGuideAndEnforcesReliableEdges() {
        var fakeNowNs: UInt64 = 1_000_000_000
        let router = MacGamepadSlotRouter()

        let d0 = VelaGamepadDeviceInfo(
            id: "usb-gip:045e:02d1:1",
            transport: .usbGip,
            name: "Xbox One 手柄 (USB)",
            vendorId: 0x045E,
            productId: 0x02D1,
            supportsRumble: true
        )
        XCTAssertEqual(router.registerDevice(d0)?.slot, 0)

        // Press A on 0x20 report -> reliable edge = true immediately.
        let pressA = router.updateGipInput(
            deviceId: d0.id,
            raw: MacXboxGipRawInput(buttons: VelaGamepadButtons.south, leftTrigger: 0, rightTrigger: 0, lx: 0, ly: 0, rx: 0, ry: 0),
            nowNs: fakeNowNs
        )
        XCTAssertEqual(pressA?.reliableEdge, true)
        XCTAssertEqual(pressA?.snapshot.buttons, VelaGamepadButtons.south)

        // Separate 0x07 Guide press merges with A without clearing A.
        fakeNowNs += 1_000_000
        let pressGuide = router.updateGuideButton(deviceId: d0.id, pressed: true, nowNs: fakeNowNs)
        XCTAssertEqual(pressGuide?.reliableEdge, true)
        XCTAssertEqual(pressGuide?.snapshot.buttons, VelaGamepadButtons.south | VelaGamepadButtons.guide)

        // Subsequent 0x20 report with analog stick motion preserves Guide bit!
        // Within 4ms throttle -> suppressed until 4ms elapses.
        fakeNowNs += 1_000_000
        XCTAssertNil(router.updateGipInput(
            deviceId: d0.id,
            raw: MacXboxGipRawInput(buttons: VelaGamepadButtons.south, leftTrigger: 0, rightTrigger: 0.5, lx: 0.6, ly: 0, rx: 0, ry: 0),
            nowNs: fakeNowNs
        ))

        fakeNowNs += 4_000_000
        let analogMove = router.updateGipInput(
            deviceId: d0.id,
            raw: MacXboxGipRawInput(buttons: VelaGamepadButtons.south, leftTrigger: 0, rightTrigger: 0.5, lx: 0.6, ly: 0, rx: 0, ry: 0),
            nowNs: fakeNowNs
        )
        XCTAssertEqual(analogMove?.reliableEdge, false)
        XCTAssertEqual(analogMove?.snapshot.buttons, VelaGamepadButtons.south | VelaGamepadButtons.guide)
        XCTAssertGreaterThan(analogMove?.snapshot.lx ?? 0, 0.5)
        XCTAssertGreaterThan(analogMove?.snapshot.rt ?? 0, 100)

        // Focus loss neutralizes held buttons/axes reliably without unregistering slot.
        let neutrals = router.resetAllToNeutral(nowNs: fakeNowNs + 1_000_000)
        XCTAssertEqual(neutrals.count, 1)
        XCTAssertEqual(neutrals[0].reliableEdge, true)
        XCTAssertTrue(neutrals[0].snapshot.isNeutral)
        XCTAssertEqual(router.connectedDevices().count, 1)

        // Second focus loss while already neutral emits nothing.
        XCTAssertTrue(router.resetAllToNeutral(nowNs: fakeNowNs + 2_000_000).isEmpty)

        // Fill remaining 3 slots and confirm 5th is rejected; unregistering frees slot 1.
        for i in 1...3 {
            let dev = VelaGamepadDeviceInfo(
                id: "gc:\(i)",
                transport: .gameController,
                name: "Pad \(i)",
                vendorId: 0,
                productId: 0,
                supportsRumble: true
            )
            XCTAssertEqual(router.registerDevice(dev)?.slot, UInt8(i))
        }
        let fifth = VelaGamepadDeviceInfo(id: "gc:5", transport: .gameController, name: "Pad 5", vendorId: 0, productId: 0, supportsRumble: false)
        XCTAssertNil(router.registerDevice(fifth))

        let removed = router.unregisterDevice(id: "gc:1")
        XCTAssertEqual(removed?.slot, 1)
        XCTAssertEqual(removed?.neutral.reliableEdge, true)
        XCTAssertTrue(removed?.neutral.snapshot.isNeutral ?? false)
        XCTAssertEqual(router.registerDevice(fifth)?.slot, 1)
    }

    func testSlotRouterSingleStickOrTriggerReleaseWhileOtherInputHeldBypassesThrottleAsReliableEdge() {
        let router = MacGamepadSlotRouter()
        let dev = VelaGamepadDeviceInfo(
            id: "gc:release-test",
            transport: .gameController,
            name: "Xbox Controller",
            vendorId: 0x045E,
            productId: 0x0B12,
            supportsRumble: true
        )
        XCTAssertEqual(router.registerDevice(dev)?.slot, 0)

        let t0: UInt64 = 100_000_000
        // Hold RT=1.0 and deflect right stick full right
        let drag = router.updateFullInput(
            deviceId: dev.id,
            buttons: 0,
            rawLx: 0,
            rawLy: 0,
            rawRx: 1.0,
            rawRy: 0,
            rawLt: 0,
            rawRt: 1.0,
            nowNs: t0
        )
        XCTAssertNotNil(drag)
        XCTAssertEqual(drag?.snapshot.rx ?? 0, 1.0, accuracy: 0.001)
        XCTAssertEqual(drag?.snapshot.rt, 255)

        // Release right stick to (0, 0) just 2ms later (< 8ms analog throttle) while RT remains held:
        // MUST bypass analog throttle and emit immediately with reliableEdge == true.
        let releaseRight = router.updateFullInput(
            deviceId: dev.id,
            buttons: 0,
            rawLx: 0,
            rawLy: 0,
            rawRx: 0,
            rawRy: 0,
            rawLt: 0,
            rawRt: 1.0,
            nowNs: t0 + 2_000_000
        )
        XCTAssertNotNil(releaseRight)
        XCTAssertEqual(releaseRight?.snapshot.rx ?? 1, 0, accuracy: 0.0001)
        XCTAssertEqual(releaseRight?.snapshot.ry ?? 1, 0, accuracy: 0.0001)
        XCTAssertEqual(releaseRight?.snapshot.rt, 255)
        XCTAssertEqual(releaseRight?.reliableEdge, true)

        // Deflect left stick at +20ms, then release RT 2ms later while left stick remains held:
        let leftDrag = router.updateFullInput(
            deviceId: dev.id,
            buttons: 0,
            rawLx: 1.0,
            rawLy: 0,
            rawRx: 0,
            rawRy: 0,
            rawLt: 0,
            rawRt: 1.0,
            nowNs: t0 + 20_000_000
        )
        XCTAssertNotNil(leftDrag)
        let releaseTrigger = router.updateFullInput(
            deviceId: dev.id,
            buttons: 0,
            rawLx: 1.0,
            rawLy: 0,
            rawRx: 0,
            rawRy: 0,
            rawLt: 0,
            rawRt: 0,
            nowNs: t0 + 22_000_000
        )
        XCTAssertNotNil(releaseTrigger)
        XCTAssertEqual(releaseTrigger?.snapshot.lx ?? 0, 1.0, accuracy: 0.001)
        XCTAssertEqual(releaseTrigger?.snapshot.rt, 0)
        XCTAssertEqual(releaseTrigger?.reliableEdge, true)
    }

    // MARK: - Live mTLS QUIC Loopback End-to-End Gamepad Wire Verification

    func testClientBridgeGamepadStateAndRumbleRoundTripOverRealQuicLoopback() throws {
        final class ServerCollector: @unchecked Sendable {
            var handle: OpaquePointer?
            let lock = NSLock()
            var receivedConnect: (slot: UInt8, kind: VelaGamepadKind, name: String)?
            var receivedDisconnectSlot: UInt8?
            var receivedFastPackets: [FastInputPacket] = []
        }

        final class ClientCollector: @unchecked Sendable {
            let lock = NSLock()
            var sawHelloAck = false
            var receivedRumble: (slot: UInt8, large: UInt8, small: UInt8, durationMs: UInt16)?
            var receivedStatusReady = false
        }

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-mac-gamepad-quic-\(UUID().uuidString)", isDirectory: true)
        let serverDir = tmpRoot.appendingPathComponent("server", isDirectory: true)
        let clientDir = tmpRoot.appendingPathComponent("client", isDirectory: true)
        try FileManager.default.createDirectory(at: serverDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: clientDir, withIntermediateDirectories: true)
        defer {
            _ = VelaClientBridge.setIdentityDirectory(nil)
            try? FileManager.default.removeItem(at: tmpRoot)
        }
        XCTAssertTrue(VelaClientBridge.setIdentityDirectory(clientDir.path))

        let serverBox = ServerCollector()
        let boxPtr = Unmanaged.passRetained(serverBox).toOpaque()

        let serverCallback: VelaHostEventCallback = { userdata, kind, data, len in
            guard let userdata, let data, len > 0 else { return }
            let box = Unmanaged<ServerCollector>.fromOpaque(userdata).takeUnretainedValue()
            let payload = Data(bytes: data, count: len)

            if kind == UInt32(VELA_EVENT_FAST_INPUT) {
                if let pkt = FastInputPacket.decode(payload) {
                    box.lock.withLock { box.receivedFastPackets.append(pkt) }
                }
                return
            }

            guard kind == UInt32(VELA_EVENT_CONTROL_JSON),
                  let msg = ProtocolCodec.decodeControl(payload),
                  let h = box.handle else { return }

            switch msg {
            case .hello:
                if let ack = ProtocolCodec.helloAck(
                    hostName: "Loopback Win",
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: .landscape,
                    codec: .hevc
                ) {
                    ack.withUnsafeBytes { raw in
                        if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                            _ = vela_server_send_control_json(h, base, raw.count)
                        }
                    }
                }
            case let .gamepadConnect(slot, kind, name):
                box.lock.withLock { box.receivedConnect = (slot, kind, name) }
                if let status = ProtocolCodec.gamepadStatusJSON(
                    slot: slot,
                    connected: true,
                    driverReady: true,
                    kind: kind,
                    message: "ready"
                ) {
                    status.withUnsafeBytes { raw in
                        if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                            _ = vela_server_send_control_json(h, base, raw.count)
                        }
                    }
                }
                if let rumble = ProtocolCodec.gamepadRumbleJSON(
                    slot: slot,
                    largeMotor: 220,
                    smallMotor: 110,
                    durationMs: 300
                ) {
                    rumble.withUnsafeBytes { raw in
                        if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                            _ = vela_server_send_control_json(h, base, raw.count)
                        }
                    }
                }
            case let .gamepadDisconnect(slot):
                box.lock.withLock { box.receivedDisconnectSlot = slot }
            default:
                break
            }
        }

        let serverHandle: OpaquePointer? = "127.0.0.1:0".withCString { bindPtr in
            serverDir.path.withCString { dirPtr in
                vela_server_start(bindPtr, dirPtr, serverCallback, boxPtr)
            }
        }
        guard let serverHandle else {
            Unmanaged<ServerCollector>.fromOpaque(boxPtr).release()
            XCTFail("Failed to start real loopback server")
            return
        }
        serverBox.handle = serverHandle
        defer {
            vela_server_stop(serverHandle)
            Unmanaged<ServerCollector>.fromOpaque(boxPtr).release()
        }

        let port = vela_server_port(serverHandle)
        var fpBuf = [CChar](repeating: 0, count: 128)
        let fpLen = vela_server_fingerprint(serverHandle, &fpBuf, fpBuf.count)
        let serverFp = String(decoding: fpBuf.prefix(fpLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        var tokBuf = [CChar](repeating: 0, count: 128)
        let tokLen = vela_server_pairing_token(serverHandle, &tokBuf, tokBuf.count)
        let token = String(decoding: tokBuf.prefix(tokLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)

        let clientBox = ClientCollector()
        let bridge = VelaClientBridge { event in
            guard case let .controlJSON(data) = event,
                  let msg = ProtocolCodec.decodeHostControl(data) else { return }
            switch msg {
            case .helloAck:
                clientBox.lock.withLock { clientBox.sawHelloAck = true }
            case let .gamepadStatus(_, connected, driverReady, _, _):
                clientBox.lock.withLock { clientBox.receivedStatusReady = connected && driverReady }
            case let .gamepadRumble(slot, large, small, durationMs):
                clientBox.lock.withLock { clientBox.receivedRumble = (slot, large, small, durationMs) }
            default:
                break
            }
        }
        defer { bridge.cancel() }

        XCTAssertTrue(bridge.connect(candidatesCSV: "127.0.0.1:\(port)", pinnedFingerprintHex: serverFp))
        guard let hello = ProtocolCodec.hello(
            clientName: "Mac Gamepad Test",
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: token
        ) else {
            XCTFail("Failed to build Hello")
            return
        }
        XCTAssertTrue(bridge.sendControlJSON(hello))

        let waitUntil = { (predicate: () -> Bool) -> Bool in
            let deadline = Date().addingTimeInterval(3.0)
            while Date() < deadline {
                if predicate() { return true }
                Thread.sleep(forTimeInterval: 0.01)
            }
            return predicate()
        }

        XCTAssertTrue(waitUntil { clientBox.lock.withLock { clientBox.sawHelloAck } })

        // 1. Send GamepadConnect
        let connectJSON = try XCTUnwrap(ProtocolCodec.gamepadConnectJSON(
            slot: 1,
            kind: .xbox360,
            name: "Xbox One 手柄 (USB)"
        ))
        XCTAssertTrue(bridge.sendControlJSON(connectJSON))

        // 2. Send full 24-byte GamepadState via `vela_client_send_fast_input_ex`
        let snap = VelaGamepadSnapshot(
            slot: 1,
            buttons: VelaGamepadButtons.south | VelaGamepadButtons.rightShoulder | VelaGamepadButtons.dpadUp,
            lx: -0.5,
            ly: 0.75,
            rx: 0.25,
            ry: -1.0,
            lt: 255,
            rt: 128
        )
        XCTAssertTrue(bridge.sendGamepadState(snap, reliableEdge: true))

        XCTAssertTrue(waitUntil {
            serverBox.lock.withLock {
                serverBox.receivedConnect != nil && !serverBox.receivedFastPackets.isEmpty
            } && clientBox.lock.withLock {
                clientBox.receivedStatusReady && clientBox.receivedRumble != nil
            }
        })

        let gotConnect = serverBox.lock.withLock { serverBox.receivedConnect }
        XCTAssertEqual(gotConnect?.slot, 1)
        XCTAssertEqual(gotConnect?.kind, .xbox360)
        XCTAssertEqual(gotConnect?.name, "Xbox One 手柄 (USB)")

        let gotPkt = try XCTUnwrap(serverBox.lock.withLock { serverBox.receivedFastPackets.first })
        XCTAssertEqual(gotPkt.op, .gamepadState)
        XCTAssertEqual(gotPkt.flags, 0x11) // slot 1 | reliableEdge (0x10)
        XCTAssertEqual(gotPkt.aux, snap.buttons)
        XCTAssertEqual(gotPkt.f0, -0.5, accuracy: 0.0001)
        XCTAssertEqual(gotPkt.f1, 0.75, accuracy: 0.0001)
        XCTAssertEqual(gotPkt.f2, 0.25, accuracy: 0.0001)
        XCTAssertEqual(gotPkt.f3, -1.0, accuracy: 0.0001)
        let gotTriggers = VelaGamepadSnapshot.unpackTriggers(gotPkt.f4)
        XCTAssertEqual(gotTriggers.lt, 255)
        XCTAssertEqual(gotTriggers.rt, 128)

        let gotRumble = clientBox.lock.withLock { clientBox.receivedRumble }
        XCTAssertEqual(gotRumble?.slot, 1)
        XCTAssertEqual(gotRumble?.large, 220)
        XCTAssertEqual(gotRumble?.small, 110)
        XCTAssertEqual(gotRumble?.durationMs, 300)

        // 3. Send GamepadDisconnect
        let disconnectJSON = try XCTUnwrap(ProtocolCodec.gamepadDisconnectJSON(slot: 1))
        XCTAssertTrue(bridge.sendControlJSON(disconnectJSON))
        XCTAssertTrue(waitUntil { serverBox.lock.withLock { serverBox.receivedDisconnectSlot == 1 } })
    }
}
