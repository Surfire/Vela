import CVelaCore
import Foundation
import XCTest
@testable import VelaHostCore

final class Stage2LowLatencyMacHostTests: XCTestCase {
    // MARK: - ProtocolExtensionCapabilities v5 (backward-compatible with v4)

    func testProtocolExtensionCapabilitiesDefaultAndHostAckAdvertiseVersion4() throws {
        let defaultCaps = try XCTUnwrap(ProtocolCodec.protocolExtensionCapabilitiesJSON())
        guard case let .protocolExtensionCapabilities(ver, desktopV2, geomV2) = ProtocolCodec.decodeControl(defaultCaps) else {
            return XCTFail("Expected .protocolExtensionCapabilities")
        }
        XCTAssertEqual(ver, ProtocolCodec.protocolExtensionVersionV5)
        XCTAssertTrue(desktopV2)
        XCTAssertTrue(geomV2)

        final class ControlSink: @unchecked Sendable {
            private let lock = NSLock()
            private var items: [Data] = []
            func append(_ d: Data) { lock.withLock { items.append(d) } }
            var all: [Data] { lock.withLock { items } }
        }
        let sink = ControlSink()
        let ctrl = HostSessionController()
        ctrl.onControlSentForTest = { sink.append($0) }
        ctrl.testProcessControlSync(.protocolExtensionCapabilities(
            version: ProtocolCodec.protocolExtensionVersionV4,
            supportsDesktopStateV2: true,
            supportsDisplayGeometryV2: true
        ))

        let acks = sink.all.compactMap { ProtocolCodec.decodeHostControl($0) }
        XCTAssertTrue(
            acks.contains(.protocolExtensionCapabilities(
                version: ProtocolCodec.protocolExtensionVersionV5,
                supportsDesktopStateV2: true,
                supportsDisplayGeometryV2: true
            )),
            "macOS host must advertise ProtocolExtensionCapabilities v5 with desktopV2=true and displayGeomV2=true; got \(acks)"
        )
        XCTAssertFalse(
            acks.contains {
                if case .mediaCapabilitiesV2 = $0 { return true }
                return false
            },
            "macOS host MUST NOT send MediaCapabilitiesV2 (disc 67) to v4 (v0.8.7 GA) peers; got \(acks)"
        )
    }

    // MARK: - FastInputOp::PointerButton (6) & FastInputOp::Key (7)

    func testFastInputOpPointerButtonAndKeyBinaryRoundTripAndHostHandling() throws {
        // 1. Binary codec round-trip for PointerButton (6)
        let btnPkt = FastInputPacket.pointerButton(
            xNorm: 0.42,
            yNorm: 0.73,
            button: .right,
            down: true,
            useCurrentPos: true
        )
        XCTAssertEqual(btnPkt.op, .pointerButton)
        XCTAssertEqual(btnPkt.op.rawValue, 6)
        let btnWire = btnPkt.encode()
        XCTAssertEqual(btnWire.count, FastInputPacket.wireLength)
        let decodedBtnPkt = try XCTUnwrap(FastInputPacket.decode(btnWire))
        let decodedBtn = try XCTUnwrap(decodedBtnPkt.decodePointerButton())
        XCTAssertEqual(decodedBtn.xNorm, 0.42, accuracy: 0.0001)
        XCTAssertEqual(decodedBtn.yNorm, 0.73, accuracy: 0.0001)
        XCTAssertEqual(decodedBtn.button, .right)
        XCTAssertTrue(decodedBtn.down)
        XCTAssertTrue(decodedBtn.useCurrentPos)

        // 2. Binary codec round-trip for Key (7) including upper-16-bit modifier mask preservation
        let fullModifiers: UInt32 = 0x1234_0009
        let keyPkt = FastInputPacket.key(macKeycode: 36, modifiers: fullModifiers, down: true)
        XCTAssertEqual(keyPkt.op, .key)
        XCTAssertEqual(keyPkt.op.rawValue, 7)
        let keyWire = keyPkt.encode()
        XCTAssertEqual(keyWire.count, FastInputPacket.wireLength)
        let decodedKeyPkt = try XCTUnwrap(FastInputPacket.decode(keyWire))
        let decodedKey = try XCTUnwrap(decodedKeyPkt.decodeKey())
        XCTAssertEqual(decodedKey.macKeycode, 36)
        XCTAssertEqual(decodedKey.modifiers, fullModifiers)
        XCTAssertTrue(decodedKey.down)

        // 3. HostSessionController dispatches FastInput ops 6 & 7 on inputFastQueue 1:1 with ControlMessage::Input
        final class EventCollector: @unchecked Sendable {
            private let lock = NSLock()
            private var kinds: [String] = []
            func record(_ k: String) { lock.withLock { kinds.append(k) } }
            var all: [String] { lock.withLock { kinds } }
        }
        let collector = EventCollector()
        let ctrl = HostSessionController()
        ctrl.onNormalUserInputInvokedForTest = { collector.record($0) }

        ctrl.testHandleFastInputSync(btnWire)
        ctrl.testHandleFastInputSync(keyWire)
        ctrl.testWaitForWorkQueueSync()

        XCTAssertTrue(collector.all.contains("fast_6"), "Expected FastInputOp::PointerButton (6) dispatch; got \(collector.all)")
        XCTAssertTrue(collector.all.contains("fast_7"), "Expected FastInputOp::Key (7) dispatch; got \(collector.all)")
    }

    // MARK: - .key Fast-Queue Routing vs .textCommit WorkQueue (No ABBA Deadlock)

    func testKeyRoutesToInputFastQueueWhileTextCommitStaysOnWorkQueueWithFence() throws {
        final class FastRecorder: @unchecked Sendable {
            private let lock = NSLock()
            private var events: [String] = []
            func record(_ kind: String) { lock.withLock { events.append(kind) } }
            var all: [String] { lock.withLock { events } }
        }

        let ctrl = HostSessionController()
        // Stub text injection dependencies so `.textCommit` never touches live NSPasteboard
        // (`DispatchQueue.main.sync`), which would ABBA-deadlock against `testWaitForWorkQueueSync()`
        // on idle Macs or headless CI runners.
        ctrl.inputEngine.textInjectionDepsOverrideForTest = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { (pid: 4242, bundleId: "com.apple.TextEdit") },
            queryFocusedAX: {
                InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: 4242,
                    focusedBundleId: "com.apple.TextEdit",
                    canUseAX: true,
                    tryAXInsert: { _ in true }
                )
            },
            dispatchCGEventUnicode: { _, _ in true },
            dispatchTransientClipboardPaste: { _, _, _, _ in .injected(.transientClipboardPaste(text: "")) },
            isElectronBundle: { _, _ in false },
            diagnosticLogger: { _, _ in }
        )
        let recorder = FastRecorder()
        let keyHandled = expectation(description: ".key completes on inputFastQueue while workQueue is blocked")
        let textHandled = expectation(description: ".textCommit completes on workQueue after workQueue unblocks")

        ctrl.onNormalUserInputInvokedForTest = { kind in
            recorder.record(kind)
            if kind == "fast_control" {
                keyHandled.fulfill()
            } else if kind == "textCommit" {
                textHandled.fulfill()
            }
        }

        // Completely stall workQueue (simulating 80-240ms synchronous AX IPC)
        let workQueueStarted = DispatchSemaphore(value: 0)
        let releaseWorkQueue = DispatchSemaphore(value: 0)
        ctrl.testEnqueueWorkQueueBlock {
            workQueueStarted.signal()
            _ = releaseWorkQueue.wait(timeout: .now() + 2.0)
        }
        XCTAssertEqual(workQueueStarted.wait(timeout: .now() + 1.0), .success)

        let keyJSON = try XCTUnwrap(ProtocolCodec.encodeJSON([
            "Input": [
                "Key": [
                    "mac_keycode": 36,
                    "modifiers": 0,
                    "down": true,
                ]
            ]
        ]))
        let textJSON = try XCTUnwrap(ProtocolCodec.encodeJSON([
            "Input": [
                "TextCommit": [
                    "text": "hello",
                    "bracketed_paste_if_multiline": true,
                ]
            ]
        ]))

        let startNs = DispatchTime.now().uptimeNanoseconds
        ctrl.testDispatchFfiEventAsync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: keyJSON)
        ctrl.testDispatchFfiEventAsync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: textJSON)

        wait(for: [keyHandled, textHandled], timeout: 1.0)
        let elapsedMs = Double(DispatchTime.now().uptimeNanoseconds - startNs) / 1_000_000.0
        XCTAssertLessThan(elapsedMs, 1000.0, ".key and .textCommit must complete while workQueue is still blocked on 2s semaphore (took \(elapsedMs)ms)")

        releaseWorkQueue.signal()
        ctrl.testDrainFastInputAndTextQueues()
        ctrl.testWaitForWorkQueueSync()
        XCTAssertEqual(recorder.all, ["fast_control", "textCommit"])
    }

    // MARK: - Permission Tier Enforcement on FastInput, FastControl & ClientMediaTelemetry

    func testPermissionTierEnforcementOnFastInputFastControlAndClientMediaTelemetry() throws {
        final class TierBox: @unchecked Sendable {
            private let lock = NSLock()
            private var value: VelaClientPermissionTier = .observeOnly
            func set(_ t: VelaClientPermissionTier) { lock.withLock { value = t } }
            func get() -> VelaClientPermissionTier { lock.withLock { value } }
        }
        final class Recorder: @unchecked Sendable {
            private let lock = NSLock()
            private var inputs: [String] = []
            private var controls: [Data] = []
            private var telemetryCount = 0
            func recordInput(_ s: String) { lock.withLock { inputs.append(s) } }
            func recordControl(_ d: Data) { lock.withLock { controls.append(d) } }
            func recordTelemetry() { lock.withLock { telemetryCount += 1 } }
            func clear() { lock.withLock { inputs.removeAll(); controls.removeAll(); telemetryCount = 0 } }
            var snapshot: (inputs: [String], controls: [Data], telemetryCount: Int) {
                lock.withLock { (inputs, controls, telemetryCount) }
            }
        }

        let tierBox = TierBox()
        let rec = Recorder()
        let ctrl = HostSessionController()
        ctrl.permissionTierOverrideForTest = { tierBox.get() }
        ctrl.onNormalUserInputInvokedForTest = { rec.recordInput($0) }
        ctrl.onControlSentForTest = { rec.recordControl($0) }
        ctrl.onClientMediaTelemetryForTest = { _, _ in rec.recordTelemetry() }

        let keyFastWire = FastInputPacket.key(macKeycode: 36, modifiers: 0, down: true).encode()
        let btnFastWire = FastInputPacket.pointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: true, useCurrentPos: false).encode()
        let moveFastWire = FastInputPacket(op: .pointerMove, f0: 0.4, f1: 0.6).encode()
        let keyControlJSON = try XCTUnwrap(ProtocolCodec.encodeJSON([
            "Input": ["Key": ["mac_keycode": 36, "modifiers": 0, "down": true]]
        ]))
        let borrowControlJSON = try XCTUnwrap(ProtocolCodec.encodeJSON([
            "Input": ["ConfirmFocusBorrow": ["x_norm": 0.5, "y_norm": 0.5, "button": "Left"]]
        ]))
        XCTAssertNotNil(ProtocolCodec.decodeControl(borrowControlJSON))
        let telemetryJSON = try XCTUnwrap(ProtocolCodec.clientMediaTelemetryJSON(VelaClientMediaTelemetry(renderedFps: 120)))

        // 1. ObserveOnly blocks ALL FastInput (1, 6, 7) silently, blocks Stream-0 fast control (.key, .confirmFocusBorrow)
        //    with AgentError("TIER_DENIED"), and ALLOWS ClientMediaTelemetry without TIER_DENIED.
        tierBox.set(.observeOnly)
        ctrl.testHandleFastInputSync(moveFastWire)
        ctrl.testHandleFastInputSync(btnFastWire)
        ctrl.testHandleFastInputSync(keyFastWire)
        XCTAssertTrue(rec.snapshot.controls.isEmpty, "Binary FastInput denials must stay silent without AgentError spam")

        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: keyControlJSON)
        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: borrowControlJSON)
        let obsDeniedErrors = rec.snapshot.controls.compactMap { String(data: $0, encoding: .utf8) }
        XCTAssertEqual(obsDeniedErrors.count, 2, "Denied Stream-0 .key and .confirmFocusBorrow must emit AgentError(TIER_DENIED)")
        XCTAssertTrue(obsDeniedErrors.allSatisfy { $0.contains("\"AgentError\"") && $0.contains("\"TIER_DENIED\"") })

        rec.clear()
        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: telemetryJSON)
        let obsSnap = rec.snapshot
        XCTAssertTrue(obsSnap.inputs.isEmpty, "ObserveOnly must block all fast input & fast control; got \(obsSnap.inputs)")
        XCTAssertEqual(obsSnap.telemetryCount, 1, "ObserveOnly must whitelist ClientMediaTelemetry")
        XCTAssertTrue(obsSnap.controls.isEmpty, "ObserveOnly must not emit TIER_DENIED for ClientMediaTelemetry")
        XCTAssertNil(HostSessionController.checkPermissionTier(.observeOnly, for: .clientMediaTelemetry(VelaClientMediaTelemetry()), activeDisplayTargetId: "primary"))

        // 2. VirtualOnly allows FastInput 6/7 when activeDisplayTargetId == "virtual",
        //    blocks ConfirmFocusBorrow with TIER_DENIED even on "virtual", and blocks ALL FastInput + Stream-0 .key on "primary".
        rec.clear()
        tierBox.set(.virtualOnly)
        ctrl.testHandleFastInputSync(btnFastWire)
        ctrl.testHandleFastInputSync(keyFastWire)
        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: borrowControlJSON)
        let virtSnap = rec.snapshot
        XCTAssertEqual(virtSnap.inputs, ["fast_6", "fast_7"], "VirtualOnly on virtual display must allow FastInput 6/7 and block ConfirmFocusBorrow")
        let virtBorrowErrors = virtSnap.controls.compactMap { String(data: $0, encoding: .utf8) }
        XCTAssertEqual(virtBorrowErrors.count, 1)
        XCTAssertTrue(virtBorrowErrors[0].contains("\"AgentError\"") && virtBorrowErrors[0].contains("\"TIER_DENIED\""))

        // Switch to primary display (locked/primary state) -> VirtualOnly must block FastInput 6/7 silently and Stream-0 .key with TIER_DENIED
        rec.clear()
        ctrl.testTriggerScreenLockedSync(snapshot: MacDesktopSystemSnapshot(
            screenIsLocked: true,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: false,
            suggestedUsername: ""
        ))
        XCTAssertEqual(ctrl.currentActiveDisplayTargetId, "primary")
        rec.clear()
        ctrl.testHandleFastInputSync(btnFastWire)
        ctrl.testHandleFastInputSync(keyFastWire)
        XCTAssertTrue(rec.snapshot.controls.isEmpty)
        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: keyControlJSON)
        let primaryDenied = rec.snapshot
        XCTAssertTrue(primaryDenied.inputs.isEmpty, "VirtualOnly must block FastInput and fast control while active display is primary")
        let primaryKeyErrors = primaryDenied.controls.compactMap { String(data: $0, encoding: .utf8) }
        XCTAssertEqual(primaryKeyErrors.count, 1)
        XCTAssertTrue(primaryKeyErrors[0].contains("\"AgentError\"") && primaryKeyErrors[0].contains("\"TIER_DENIED\""))
    }

    // MARK: - VirtualDisplayManager Exact 1:1 Logical Alignment

    func testVirtualDisplayComputeLogicalDimsMatchesExact1260pAndTabletNative1To1() {
        let vivo = VirtualDisplayManager.computeLogicalDims(physWidth: 2800, physHeight: 1260, scale: 2)
        XCTAssertEqual(vivo.long, 1400)
        XCTAssertEqual(vivo.short, 630)
        XCTAssertEqual(vivo.scale, 2)

        let tablet = VirtualDisplayManager.computeLogicalDims(physWidth: 2960, physHeight: 1848, scale: 2)
        XCTAssertEqual(tablet.long, 1480)
        XCTAssertEqual(tablet.short, 924)
        XCTAssertEqual(tablet.scale, 2)
    }

    // MARK: - ClientMediaTelemetry Decode & Logging

    func testClientMediaTelemetryDecodeDefaultsAndHostLogging() throws {
        // 1. Full 12-field round-trip
        let expected = VelaClientMediaTelemetry(
            ndkDecoderActive: true,
            ultraLowLatencyActive: true,
            feederQueueDepth: 2,
            playoutDelayMsX10: 145,
            decodeTimeUsP95: 3820,
            renderedFps: 120,
            aaudioDirectBound: true,
            aaudioExclusive: true,
            aaudioRingMsX10: 125,
            aaudioUnderruns: 3,
            pointerDeltaDgramSent: 4200,
            pointerDeltaStreamSent: 15
        )
        let json = try XCTUnwrap(ProtocolCodec.clientMediaTelemetryJSON(expected))
        guard case let .clientMediaTelemetry(decoded) = ProtocolCodec.decodeControl(json) else {
            return XCTFail("Expected .clientMediaTelemetry")
        }
        XCTAssertEqual(decoded, expected)

        // 2. Empty object defaults cleanly (matches Rust #[serde(default)])
        let emptyJson = Data("{\"ClientMediaTelemetry\":{}}".utf8)
        guard case let .clientMediaTelemetry(defaulted) = ProtocolCodec.decodeControl(emptyJson) else {
            return XCTFail("Expected .clientMediaTelemetry for empty JSON object")
        }
        XCTAssertEqual(defaulted, VelaClientMediaTelemetry())

        // 3. HostSessionController decodes & logs all 12 fields cleanly
        final class TelemetryBox: @unchecked Sendable {
            private let lock = NSLock()
            private var captured: (VelaClientMediaTelemetry, String)?
            func set(_ t: VelaClientMediaTelemetry, _ s: String) { lock.withLock { captured = (t, s) } }
            var value: (VelaClientMediaTelemetry, String)? { lock.withLock { captured } }
        }
        let box = TelemetryBox()
        let ctrl = HostSessionController()
        ctrl.onClientMediaTelemetryForTest = { t, logLine in
            box.set(t, logLine)
        }
        ctrl.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: json)

        let captured = try XCTUnwrap(box.value)
        XCTAssertEqual(captured.0, expected)
        let line = captured.1
        XCTAssertTrue(line.contains("ndk_active=true"))
        XCTAssertTrue(line.contains("ull=true"))
        XCTAssertTrue(line.contains("feeder_q=2"))
        XCTAssertTrue(line.contains("playout_ms=14.5"))
        XCTAssertTrue(line.contains("decode_p95_us=3820"))
        XCTAssertTrue(line.contains("fps=120"))
        XCTAssertTrue(line.contains("aaudio_bound=true"))
        XCTAssertTrue(line.contains("aaudio_excl=true"))
        XCTAssertTrue(line.contains("aaudio_ring_ms=12.5"))
        XCTAssertTrue(line.contains("aaudio_underruns=3"))
        XCTAssertTrue(line.contains("ptr_dgram=4200"))
        XCTAssertTrue(line.contains("ptr_stream=15"))
    }

    // MARK: - Rust FFI PCM Submission Symbol Linkage

    func testVelaServerSubmitAudioPcmF32NullHandleReturnsFalseSafely() {
        let pcm: [Float] = [0.0, 0.0, 0.1, -0.1]
        let ok = pcm.withUnsafeBufferPointer { buf in
            vela_server_submit_audio_pcm_f32(nil, 10_000, 48_000, 2, buf.baseAddress, 2)
        }
        XCTAssertFalse(ok, "Null server handle must fail closed without crashing")
    }
}
