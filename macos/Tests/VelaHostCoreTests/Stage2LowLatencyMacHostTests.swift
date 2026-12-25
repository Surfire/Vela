import CVelaCore
import Foundation
import XCTest
@testable import VelaHostCore

final class Stage2LowLatencyMacHostTests: XCTestCase {
    // MARK: - ProtocolExtensionCapabilities v3

    func testProtocolExtensionCapabilitiesDefaultAndHostAckAdvertiseVersion3() throws {
        let defaultCaps = try XCTUnwrap(ProtocolCodec.protocolExtensionCapabilitiesJSON())
        guard case let .protocolExtensionCapabilities(ver, desktopV2, geomV2) = ProtocolCodec.decodeControl(defaultCaps) else {
            return XCTFail("Expected .protocolExtensionCapabilities")
        }
        XCTAssertEqual(ver, 3)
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
            version: 3,
            supportsDesktopStateV2: true,
            supportsDisplayGeometryV2: true
        ))

        let acks = sink.all.compactMap { ProtocolCodec.decodeHostControl($0) }
        XCTAssertTrue(
            acks.contains(.protocolExtensionCapabilities(version: 3, supportsDesktopStateV2: true, supportsDisplayGeometryV2: true)),
            "macOS host must advertise ProtocolExtensionCapabilities v3 with desktopV2=true and displayGeomV2=true; got \(acks)"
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

    // MARK: - .key and .textCommit Fast-Queue Routing (Non-Blocking Behind workQueue)

    func testKeyAndTextCommitRouteToInputFastQueueWithoutBlockingOnWorkQueue() throws {
        final class FastRecorder: @unchecked Sendable {
            private let lock = NSLock()
            private var events: [String] = []
            func record(_ kind: String) { lock.withLock { events.append(kind) } }
            var all: [String] { lock.withLock { events } }
        }

        let ctrl = HostSessionController()
        let recorder = FastRecorder()
        let bothHandled = expectation(description: "Both .key and .textCommit complete on inputFastQueue while workQueue is blocked")
        bothHandled.expectedFulfillmentCount = 2

        ctrl.onNormalUserInputInvokedForTest = { kind in
            recorder.record(kind)
            if kind == "fast_control" {
                bothHandled.fulfill()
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

        wait(for: [bothHandled], timeout: 0.5)
        let elapsedMs = Double(DispatchTime.now().uptimeNanoseconds - startNs) / 1_000_000.0
        releaseWorkQueue.signal()
        ctrl.testWaitForWorkQueueSync()

        XCTAssertLessThan(elapsedMs, 100.0, ".key and .textCommit must not block behind stalled workQueue (took \(elapsedMs)ms)")
        XCTAssertEqual(recorder.all.filter { $0 == "fast_control" }.count, 2)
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
