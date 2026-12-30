import AppKit
import AVFoundation
import CoreGraphics
import Foundation
import XCTest
@testable import VelaHostCore

private final class MockPasteboardForLockTest: VelaPasteboardControlling, @unchecked Sendable {
    private let lock = NSLock()
    private var _changeCount: Int = 1
    private var _writeCount: Int = 0
    private var _lastWrittenString: String?

    var changeCount: Int { lock.withLock { _changeCount } }
    var writeCount: Int { lock.withLock { _writeCount } }
    var lastWrittenString: String? { lock.withLock { _lastWrittenString } }

    func presentTypes() -> Set<NSPasteboard.PasteboardType> { [] }
    func readString() -> String? { nil }
    func readImageData() -> (mime: String, data: Data)? { nil }

    func writeTransientString(_ text: String, markerTypes _: [NSPasteboard.PasteboardType]) {
        lock.withLock {
            _writeCount += 1
            _changeCount += 1
            _lastWrittenString = text
        }
    }

    func writeTransientImage(_: Data, mime _: String, markerTypes _: [NSPasteboard.PasteboardType]) {
        lock.withLock {
            _writeCount += 1
            _changeCount += 1
        }
    }
}

private final class MockLoopbackRfbTransport: MacLoopbackRfbTransporting, @unchecked Sendable {
    private let lock = NSLock()
    private var _isConnected: Bool = false
    private var _isPaused: Bool = false

    var connectResult: Result<Void, MacLoopbackRfbError> = .success(())
    private(set) var connectedUsername: String?
    private(set) var connectedPassword: String?
    private(set) var typedPasswords: [String] = []
    private(set) var sentPointers: [(x: Float, y: Float, mask: UInt8)] = []
    private(set) var sentKeys: [(keysym: UInt32, down: Bool)] = []
    private(set) var pauseHistory: [Bool] = []
    private(set) var disconnectCount: Int = 0
    private var onFrameCallback: (@Sendable (UInt16, UInt16, Data) -> Void)?

    var isConnected: Bool { lock.withLock { _isConnected } }
    var isPaused: Bool { lock.withLock { _isPaused } }

    func connect(
        username: String,
        password: String,
        onFrame: @escaping @Sendable (UInt16, UInt16, Data) -> Void,
        onDisconnected _: @escaping @Sendable (String) -> Void,
        completion: @escaping @Sendable (Result<Void, MacLoopbackRfbError>) -> Void
    ) {
        let result: Result<Void, MacLoopbackRfbError> = lock.withLock {
            connectedUsername = username
            connectedPassword = password
            onFrameCallback = onFrame
            switch connectResult {
            case .success:
                _isConnected = true
                _isPaused = false
            case .failure:
                _isConnected = false
            }
            return connectResult
        }
        completion(result)
    }

    func emitFakeFrame(width: UInt16, height: UInt16, jpegData: Data) {
        let cb = lock.withLock { onFrameCallback }
        cb?(width, height, jpegData)
    }

    @discardableResult
    func typeUnlockPassword(_ password: String) -> Bool {
        lock.withLock {
            guard _isConnected else { return false }
            typedPasswords.append(password)
            return true
        }
    }

    @discardableResult
    func sendPointer(xNorm: Float, yNorm: Float, buttonMask: UInt8) -> Bool {
        lock.withLock {
            guard _isConnected && !_isPaused else { return false }
            sentPointers.append((xNorm, yNorm, buttonMask))
            return true
        }
    }

    @discardableResult
    func sendKey(keysym: UInt32, down: Bool) -> Bool {
        lock.withLock {
            guard _isConnected && !_isPaused else { return false }
            sentKeys.append((keysym, down))
            return true
        }
    }

    @discardableResult
    func setPaused(_ paused: Bool) -> Bool {
        lock.withLock {
            guard _isConnected else { return false }
            _isPaused = paused
            pauseHistory.append(paused)
            return true
        }
    }

    func disconnect() {
        lock.withLock {
            _isConnected = false
            _isPaused = false
            disconnectCount += 1
            onFrameCallback = nil
        }
    }
}

private final class LockedCollector<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: [T] = []

    func append(_ value: T) {
        lock.withLock { storage.append(value) }
    }

    func snapshot() -> [T] {
        lock.withLock { storage }
    }

    func clear() {
        lock.withLock { storage.removeAll() }
    }
}

final class MacLockAndUnlockOverhaulTests: XCTestCase {

    // MARK: - 1. ProtocolCodec v0.9 Extensions Roundtrip

    func testProtocolCodecDesktopStateV2AndPreLogonAndUnknownFallback() throws {
        // Every known DesktopStateKind roundtrips through DesktopStateV2 JSON matching Rust serde tags.
        let kinds: [(VelaDesktopStateKind, String)] = [
            (.interactive, "interactive"),
            (.locked, "locked"),
            (.securePrompt, "secure_prompt"),
            (.accessDenied, "access_denied"),
            (.transitioning, "transitioning"),
            (.preLogon, "pre_logon"),
        ]
        for (kind, wire) in kinds {
            let state = VelaDesktopStateV2(
                sessionId: 7,
                desktopEpoch: 42,
                state: kind,
                desktopName: "TestDesktop",
                canCaptureSecureDesktop: true,
                canSendSas: false,
                inputFrozen: kind != .interactive && kind != .securePrompt,
                suggestedUsername: "alice"
            )
            let data = try XCTUnwrap(ProtocolCodec.desktopStateV2JSON(state))
            let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            let body = try XCTUnwrap(obj["DesktopStateV2"] as? [String: Any])
            XCTAssertEqual(body["state"] as? String, wire)

            let decoded = ProtocolCodec.decodeHostControl(data)
            XCTAssertEqual(decoded, .desktopStateV2(state))
        }

        // Unknown future DesktopStateKind strings degrade gracefully to `.transitioning`.
        let unknownJson = #"{"DesktopStateV2":{"session_id":1,"desktop_epoch":9,"state":"future_quantum_lock","desktop_name":"X","can_capture_secure_desktop":false,"can_send_sas":false,"input_frozen":true,"suggested_username":""}}"#
        let decodedUnknown = ProtocolCodec.decodeHostControl(Data(unknownJson.utf8))
        guard case let .desktopStateV2(v2) = decodedUnknown else {
            return XCTFail("Expected .desktopStateV2, got \(String(describing: decodedUnknown))")
        }
        XCTAssertEqual(v2.state, .transitioning)
    }

    func testProtocolCodecExtensionsUnlockRequestResponseAndDisplayGeometryV2() throws {
        let capsData = try XCTUnwrap(ProtocolCodec.protocolExtensionCapabilitiesJSON(
            version: 2,
            supportsDesktopStateV2: true,
            supportsDisplayGeometryV2: true
        ))
        guard case let .protocolExtensionCapabilities(ver, dV2, gV2) = ProtocolCodec.decodeControl(capsData) else {
            return XCTFail("Expected IncomingControl.protocolExtensionCapabilities")
        }
        XCTAssertEqual(ver, 2)
        XCTAssertTrue(dV2)
        XCTAssertTrue(gV2)
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(capsData),
            .protocolExtensionCapabilities(version: 2, supportsDesktopStateV2: true, supportsDisplayGeometryV2: true)
        )

        let reqData = try XCTUnwrap(ProtocolCodec.unlockSessionRequestJSON(
            requestId: 99,
            username: "chenmin",
            secret: "top-secret-pw",
            autoSubmit: true
        ))
        guard case let .unlockSessionRequest(reqId, user, secret, autoSubmit) = ProtocolCodec.decodeControl(reqData) else {
            return XCTFail("Expected IncomingControl.unlockSessionRequest")
        }
        XCTAssertEqual(reqId, 99)
        XCTAssertEqual(user, "chenmin")
        XCTAssertEqual(secret, "top-secret-pw")
        XCTAssertTrue(autoSubmit)

        let respData = try XCTUnwrap(ProtocolCodec.unlockSessionResponseJSON(
            requestId: 99,
            accepted: false,
            errorCode: "SCREEN_SHARING_DISABLED",
            message: "Enable Screen Sharing"
        ))
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(respData),
            .unlockSessionResponse(
                requestId: 99,
                accepted: false,
                errorCode: "SCREEN_SHARING_DISABLED",
                message: "Enable Screen Sharing"
            )
        )

        let entry = VelaDisplayGeometryEntryV2(
            epoch: 3,
            stableDeviceId: "disp-main",
            displayId: "primary",
            desktopEpoch: 5,
            monitorRectPx: [0, 0, 3024, 1964],
            workAreaPx: [0, 74, 3024, 1890],
            virtualDesktopRectPx: [0, 0, 3024, 1964],
            dpiX: 192,
            dpiY: 192,
            dpiPercent: 200,
            rotation: 0,
            captureRectPx: [0, 0, 3024, 1964],
            encodedWidth: 3024,
            encodedHeight: 1964,
            contentViewportPx: [0, 0, 3024, 1964],
            isPrimary: true,
            isVirtual: false
        )
        let geomData = try XCTUnwrap(ProtocolCodec.displayGeometryV2JSON(
            displays: [entry],
            activeStableDeviceId: "disp-main",
            targetReselectRequired: false
        ))
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(geomData),
            .displayGeometryV2(displays: [entry], activeStableDeviceId: "disp-main", targetReselectRequired: false)
        )
    }

    // MARK: - 2. MacDesktopStateMachine (All 6 States & 1.5s Transitioning Watchdog)

    func testMacDesktopStateMachineAllSixStatesAndWatchdog() {
        let sm = MacDesktopStateMachine(sessionId: 1, transitionWatchdogSec: 1.5)

        // 1. PreLogon when onConsole == false or loginDone == false
        let preLogon = sm.evaluate(
            snapshot: MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: false,
                loginDone: true,
                screenSharingAvailable: true,
                suggestedUsername: "alice"
            ),
            nowUptime: 10.0
        )
        XCTAssertEqual(preLogon.state, .preLogon)
        XCTAssertTrue(preLogon.inputFrozen)
        // v2 wire emits PreLogon; v1 wire downgrades gracefully to Locked!
        XCTAssertEqual(sm.makeWireState(peerExtensionVersion: 2).state, .preLogon)
        XCTAssertEqual(sm.makeWireState(peerExtensionVersion: 1).state, .locked)
        XCTAssertTrue(sm.legacyScreenLockState().locked)

        // 2. AccessDenied when locked and Screen Sharing :5900 is OFF
        let accessDenied = sm.evaluate(
            snapshot: MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: false,
                suggestedUsername: "alice"
            ),
            nowUptime: 11.0
        )
        XCTAssertEqual(accessDenied.state, .accessDenied)
        XCTAssertFalse(accessDenied.canCaptureSecureDesktop)
        XCTAssertTrue(accessDenied.inputFrozen)
        XCTAssertTrue(sm.legacyScreenLockState().locked)
        XCTAssertFalse(sm.legacyScreenLockState().screenSharingAvailable)

        // 3. Locked when Screen Sharing :5900 is ON
        let locked = sm.evaluate(
            snapshot: MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: true,
                suggestedUsername: "alice"
            ),
            nowUptime: 12.0
        )
        XCTAssertEqual(locked.state, .locked)
        XCTAssertTrue(locked.canCaptureSecureDesktop)
        XCTAssertTrue(locked.inputFrozen)

        // 4. Transitioning after unlock — holds until first keyframe OR 1.5s watchdog
        let unlockedSnap = MacDesktopSystemSnapshot(
            screenIsLocked: false,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: true,
            suggestedUsername: "alice"
        )
        let trans = sm.beginPostUnlockTransition(snapshot: unlockedSnap, nowUptime: 20.0)
        XCTAssertEqual(trans.state, .transitioning)
        XCTAssertTrue(trans.inputFrozen)
        XCTAssertTrue(sm.legacyScreenLockState().locked, "Legacy ScreenLockState must NOT flip to unlocked prematurely during Transitioning")

        // At +1.4s (before 1.5s watchdog) still Transitioning
        let stillTrans = sm.checkTransitionWatchdog(nowUptime: 21.4)
        XCTAssertEqual(stillTrans.state, .transitioning)

        // At +1.5s hard watchdog expires -> promotes to Interactive!
        let promotedByWatchdog = sm.checkTransitionWatchdog(nowUptime: 21.5)
        XCTAssertEqual(promotedByWatchdog.state, .interactive)
        XCTAssertFalse(promotedByWatchdog.inputFrozen)
        XCTAssertFalse(sm.legacyScreenLockState().locked)

        // Verify early promotion on first real post-unlock keyframe (< 1.5s)
        _ = sm.markScreenLocked(snapshot: MacDesktopSystemSnapshot(screenIsLocked: true, screenSharingAvailable: true), nowUptime: 30.0)
        XCTAssertEqual(sm.beginPostUnlockTransition(snapshot: unlockedSnap, nowUptime: 31.0).state, .transitioning)
        let promotedByKeyframe = sm.markPostUnlockKeyframeArrived(snapshot: unlockedSnap, nowUptime: 31.15)
        XCTAssertEqual(promotedByKeyframe.state, .interactive)
        XCTAssertFalse(promotedByKeyframe.inputFrozen)

        // 5. SecurePrompt when IsSecureEventInputEnabled() or SecurityAgent on screen
        let securePrompt = sm.evaluate(
            snapshot: MacDesktopSystemSnapshot(
                screenIsLocked: false,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: true,
                secureEventInputEnabled: true,
                securityAgentOnScreen: true,
                securityAgentOnPrimaryWhileViewingVirtual: true,
                suggestedUsername: "alice"
            ),
            nowUptime: 32.0
        )
        XCTAssertEqual(securePrompt.state, .securePrompt)
        XCTAssertEqual(securePrompt.desktopName, "SecurityAgent:Primary")
        XCTAssertFalse(securePrompt.inputFrozen)
        XCTAssertTrue(MacDesktopStateMachine.allowsNormalUserSessionInput(.securePrompt))
        XCTAssertFalse(MacDesktopStateMachine.allowsPasteboardAccess(.securePrompt))

        // 6. Back to Interactive
        let interactive = sm.evaluate(snapshot: unlockedSnap, nowUptime: 33.0)
        XCTAssertEqual(interactive.state, .interactive)
        XCTAssertTrue(MacDesktopStateMachine.allowsPasteboardAccess(.interactive))
    }

    func testSessionDictionaryParsingHandlesConsoleAndLoginDoneKeys() {
        let preLogonDict: [String: Any] = [
            "CGSSessionScreenIsLocked": false,
            kCGSessionOnConsoleKey as String: false,
            kCGSessionLoginDoneKey as String: true,
        ]
        let parsed1 = MacDesktopSystemProbe.parseSessionDictionary(preLogonDict)
        XCTAssertFalse(parsed1.onConsole)
        XCTAssertTrue(parsed1.loginDone)

        let loginNotDoneDict: [String: Any] = [
            "CGSSessionScreenIsLocked": NSNumber(value: 0),
            "kCGSSessionOnConsoleKey": NSNumber(value: 1),
            "kCGSSessionLoginDoneKey": NSNumber(value: 0),
        ]
        let parsed2 = MacDesktopSystemProbe.parseSessionDictionary(loginNotDoneDict)
        XCTAssertTrue(parsed2.onConsole)
        XCTAssertFalse(parsed2.loginDone)
    }

    // MARK: - 3. Locked Input Freeze, Zero Pasteboard Leak & RFB Input Routing

    func testLockedSessionFreezesAllNormalInputAndNeverTouchesPasteboard() {
        let storeDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-lock-freeze-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: storeDir) }
        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: storeDir.appendingPathComponent("profiles.json"))
        )
        let mockPb = MockPasteboardForLockTest()
        let sync = ClipboardSyncManager(pasteboard: mockPb, enabled: true) { _ in }
        ctrl.testSetClipboardSync(sync)

        let normalInputs = LockedCollector<String>()
        ctrl.onNormalUserInputInvokedForTest = { kind in
            normalInputs.append(kind)
        }

        ctrl.testSeedLockedSessionState(
            clientName: "Pixel-9",
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: .portrait
        )

        // Fire binary FastInput + all JSON input & clipboard messages while locked
        let fastMove = FastInputPacket(op: .pointerMove, f0: 0.5, f1: 0.5).encode()
        let fastDelta = FastInputPacket(op: .pointerDelta, f0: 10, f1: -5).encode()
        let fastScroll = FastInputPacket(op: .scroll, f0: 0.5, f1: 0.5, f2: 0, f3: 10).encode()
        ctrl.testHandleFastInputSync(fastMove)
        ctrl.testHandleFastInputSync(fastDelta)
        ctrl.testHandleFastInputSync(fastScroll)

        ctrl.testProcessControlSync(.pointerMove(xNorm: 0.4, yNorm: 0.6))
        ctrl.testProcessControlSync(.pointerDelta(dx: 5, dy: 5))
        ctrl.testProcessControlSync(.pointerButton(xNorm: 0.4, yNorm: 0.6, button: .left, down: true, useCurrentPos: false))
        ctrl.testProcessControlSync(.confirmFocusBorrow(xNorm: 0.4, yNorm: 0.6, button: .left))
        ctrl.testProcessControlSync(.scroll(xNorm: 0.5, yNorm: 0.5, dx: 0, dy: 8, phase: .changed))
        ctrl.testProcessControlSync(.key(macKeycode: 36, modifiers: 0, down: true))
        ctrl.testProcessControlSync(.textCommit(text: "should-not-leak-to-locked-session", bracketedPasteIfMultiline: true))
        ctrl.testProcessControlSync(.semanticTap(xNorm: 0.5, yNorm: 0.5))
        ctrl.testProcessControlSync(.clipboardPush(text: "secret-clipboard-while-locked"))
        ctrl.testProcessControlSync(.clipboardImage(mime: "image/png", dataBase64: "iVBORw0KGgo=", contentHash: "abc"))

        XCTAssertTrue(normalInputs.snapshot().isEmpty, "ALL normal user-session input must be frozen while locked")
        XCTAssertEqual(mockPb.writeCount, 0, "NSPasteboard MUST NEVER be mutated while screen is locked")

        // Also verify clipboard writes remain strictly blocked during SecurePrompt!
        ctrl.testSetDesktopStateSync(snapshot: MacDesktopSystemSnapshot(
            screenIsLocked: false,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: true,
            secureEventInputEnabled: true
        ))
        XCTAssertEqual(ctrl.testCurrentDesktopState, .securePrompt)
        ctrl.testProcessControlSync(.clipboardPush(text: "blocked-during-secure-prompt"))
        XCTAssertEqual(mockPb.writeCount, 0, "NSPasteboard MUST NEVER be mutated during SecurePrompt")
    }

    // MARK: - 4. Mid-Session Lock Display Invariant, Post-Unlock Transitioning & Keyframe Promotion

    func testMidSessionLockEnforcesPrimaryOnlyAndPostUnlockTransitionHoldsUntilKeyframe() {
        let storeDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-midlock-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: storeDir) }
        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: storeDir.appendingPathComponent("profiles.json"))
        )
        let sentControls = LockedCollector<VelaHostControlMessage>()
        ctrl.onControlSentForTest = { data in
            if let decoded = ProtocolCodec.decodeHostControl(data) {
                sentControls.append(decoded)
            }
        }
        let mockRfb = MockLoopbackRfbTransport()
        ctrl.rfbBridgeFactoryForTest = { mockRfb }
        ctrl.screenSharingProbeForTest = { true }
        ctrl.systemSnapshotProviderForTest = { sharingOk, _ in
            MacDesktopSystemSnapshot(
                screenIsLocked: false,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: sharingOk,
                suggestedUsername: "alice"
            )
        }

        // Seed active unlocked session viewing `"virtual"` and negotiate v2 extensions
        ctrl.testSeedRestoredSessionState(clientName: "MacViewer", width: 1920, height: 1080, scale: 2, orientation: .landscape)
        ctrl.testProcessControlSync(.protocolExtensionCapabilities(version: 2, supportsDesktopStateV2: true, supportsDisplayGeometryV2: true))
        sentControls.clear()

        // Mid-session lock!
        ctrl.testTriggerScreenLockedSync(snapshot: MacDesktopSystemSnapshot(
            screenIsLocked: true,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: true,
            suggestedUsername: "alice"
        ))

        XCTAssertEqual(ctrl.testCurrentDesktopState, .locked)
        XCTAssertEqual(ctrl.currentActiveDisplayTargetId, "primary", "Mid-session lock must enforce Primary-only display invariant")
        XCTAssertEqual(ctrl.testDesiredDisplayTarget, "virtual", "Desired display target must be preserved for post-unlock restore")

        // Attempting DisplayTargetControl("virtual") while locked must be refused (stays "primary", remembers desired)
        ctrl.testProcessControlSync(.displayTargetControl(target: "virtual"))
        XCTAssertEqual(ctrl.currentActiveDisplayTargetId, "primary")
        XCTAssertEqual(ctrl.testDesiredDisplayTarget, "virtual")

        // Connect loopback RFB via UnlockSessionRequest while locked
        sentControls.clear()
        ctrl.testProcessControlSync(.unlockSessionRequest(requestId: 10, username: "alice", secret: "pw123", autoSubmit: true))
        ctrl.testWaitForWorkQueueSync()
        XCTAssertTrue(ctrl.testHasActiveRfbBridge)
        XCTAssertFalse(ctrl.testIsRfbBridgePaused)

        // Input while locked routes to RFB bridge instead of InputAndAXEngine
        ctrl.testProcessControlSync(.pointerMove(xNorm: 0.25, yNorm: 0.75))
        ctrl.testProcessControlSync(.pointerButton(xNorm: 0.25, yNorm: 0.75, button: .left, down: true, useCurrentPos: false))
        ctrl.testProcessControlSync(.key(macKeycode: 36, modifiers: 0, down: true))
        XCTAssertEqual(mockRfb.sentPointers.count, 2)
        XCTAssertEqual(mockRfb.sentPointers.last?.mask, 0x01)
        XCTAssertEqual(mockRfb.sentKeys.count, 1)
        XCTAssertEqual(mockRfb.sentKeys.first?.keysym, 0xFF0D)

        // Now unlock! Must enter `.transitioning` (NOT `.interactive`), pause RFB keepalive (NOT disconnect!),
        // and NOT emit `ScreenLockState(locked: false)` prematurely!
        sentControls.clear()
        ctrl.testTriggerScreenUnlockedSync(snapshot: MacDesktopSystemSnapshot(
            screenIsLocked: false,
            onConsole: true,
            loginDone: true,
            screenSharingAvailable: true,
            suggestedUsername: "alice"
        ))

        XCTAssertEqual(ctrl.testCurrentDesktopState, .transitioning)
        XCTAssertTrue(ctrl.testHasActiveRfbBridge, "Post-unlock must keep loopback RFB connected (paused) to prevent screensharingd roaming auto-relock")
        XCTAssertTrue(ctrl.testIsRfbBridgePaused, "Post-unlock must pause loopback RFB framebuffer updates")
        XCTAssertEqual(mockRfb.disconnectCount, 0)
        XCTAssertEqual(mockRfb.pauseHistory.last, true)

        let duringTransition = sentControls.snapshot()
        let sawTransitioningV2 = duringTransition.contains { msg in
            if case let .desktopStateV2(v2) = msg { return v2.state == .transitioning }
            return false
        }
        let sawPrematureUnlock = duringTransition.contains { msg in
            if case let .screenLockState(locked, _, _) = msg { return !locked }
            if case let .desktopStateV2(v2) = msg { return v2.state == .interactive }
            return false
        }
        XCTAssertTrue(sawTransitioningV2, "Unlock must emit DesktopStateV2(.transitioning) while capture starts")
        XCTAssertFalse(sawPrematureUnlock, "Unlock must NOT emit locked:false or .interactive before first keyframe / watchdog")

        // First real post-unlock keyframe arrives -> promotes immediately to `.interactive` + `locked: false`!
        sentControls.clear()
        ctrl.testSimulatePostUnlockKeyframeSync()

        XCTAssertEqual(ctrl.testCurrentDesktopState, .interactive)
        let afterKeyframe = sentControls.snapshot()
        XCTAssertTrue(afterKeyframe.contains { msg in
            if case let .desktopStateV2(v2) = msg { return v2.state == .interactive }
            return false
        })
        XCTAssertTrue(afterKeyframe.contains { msg in
            if case let .screenLockState(locked, _, _) = msg { return !locked }
            return false
        })
    }

    // MARK: - 5. UnlockSessionRequest Flow, StillFrame Streaming & SnapshotRequest HOST_LOCKED

    func testUnlockSessionRequestMockFlowAndSnapshotHostLockedError() throws {
        let storeDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-unlock-flow-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: storeDir) }
        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: storeDir.appendingPathComponent("profiles.json"))
        )

        let sentControls = LockedCollector<VelaHostControlMessage>()
        ctrl.onControlSentForTest = { data in
            if let decoded = ProtocolCodec.decodeHostControl(data) {
                sentControls.append(decoded)
            }
        }
        let sentStills = LockedCollector<(gopId: UInt32, frameId: UInt32, w: UInt16, h: UInt16, fmt: UInt8, bytes: Int)>()
        ctrl.onStillSentForTest = { gopId, frameId, w, h, fmt, data in
            sentStills.append((gopId, frameId, w, h, fmt, data.count))
        }

        // Case A: Host is unlocked -> HOST_NOT_LOCKED
        ctrl.testSeedRestoredSessionState(clientName: "ViewerA")
        ctrl.testProcessControlSync(.unlockSessionRequest(requestId: 1, username: "alice", secret: "pw", autoSubmit: true))
        XCTAssertTrue(sentControls.snapshot().contains { msg in
            if case let .unlockSessionResponse(reqId, accepted, code, _) = msg {
                return reqId == 1 && !accepted && code == "HOST_NOT_LOCKED"
            }
            return false
        })

        // Case B: Locked + SnapshotRequest MUST return structured HOST_LOCKED (never PERMISSION_DENIED)
        sentControls.clear()
        ctrl.systemSnapshotProviderForTest = { sharingOk, _ in
            MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: sharingOk,
                suggestedUsername: "alice"
            )
        }
        ctrl.testSeedLockedSessionState(
            clientName: "ViewerA",
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: .portrait,
            screenSharingAvailable: false
        )
        ctrl.testProcessControlSync(.snapshotRequest(requestId: 77, displayId: nil, windowId: nil, maxWidth: 1280, format: .jpeg))
        XCTAssertTrue(sentControls.snapshot().contains { msg in
            if case let .agentError(reqId, code, _, retryable) = msg {
                return reqId == 77 && code == "HOST_LOCKED" && retryable
            }
            return false
        }, "SnapshotRequest while locked must fail fast with HOST_LOCKED")

        // Case C: Locked + Screen Sharing OFF -> SCREEN_SHARING_DISABLED
        sentControls.clear()
        ctrl.screenSharingProbeForTest = { false }
        ctrl.testProcessControlSync(.unlockSessionRequest(requestId: 2, username: "alice", secret: "pw", autoSubmit: true))
        XCTAssertTrue(sentControls.snapshot().contains { msg in
            if case let .unlockSessionResponse(reqId, accepted, code, _) = msg {
                return reqId == 2 && !accepted && code == "SCREEN_SHARING_DISABLED"
            }
            return false
        })

        // Case D: Locked + Screen Sharing ON + RFB Auth Failure -> AUTH_FAILED
        sentControls.clear()
        ctrl.screenSharingProbeForTest = { true }
        let failingRfb = MockLoopbackRfbTransport()
        failingRfb.connectResult = .failure(.authFailed("bad password"))
        ctrl.rfbBridgeFactoryForTest = { failingRfb }
        ctrl.testProcessControlSync(.unlockSessionRequest(requestId: 3, username: "alice", secret: "wrong", autoSubmit: true))
        ctrl.testWaitForWorkQueueSync()
        XCTAssertTrue(sentControls.snapshot().contains { msg in
            if case let .unlockSessionResponse(reqId, accepted, code, _) = msg {
                return reqId == 3 && !accepted && code == "AUTH_FAILED"
            }
            return false
        })

        // Case E: Locked + Screen Sharing ON + RFB Success -> streams StillFrame & submits password
        sentControls.clear()
        let goodRfb = MockLoopbackRfbTransport()
        ctrl.rfbBridgeFactoryForTest = { goodRfb }
        ctrl.testProcessControlSync(.unlockSessionRequest(requestId: 4, username: "alice", secret: "correct-pw", autoSubmit: true))
        ctrl.testWaitForWorkQueueSync()
        XCTAssertEqual(goodRfb.connectedUsername, "alice")
        XCTAssertEqual(goodRfb.typedPasswords, ["correct-pw"])
        XCTAssertTrue(sentControls.snapshot().contains { msg in
            if case let .unlockSessionResponse(reqId, accepted, code, _) = msg {
                return reqId == 4 && accepted && code == nil
            }
            return false
        })

        // Emit RFB preview frame -> forwarded over StillFrame (0x02) with JPEG wireId=3
        goodRfb.emitFakeFrame(width: 1280, height: 800, jpegData: Data([0xFF, 0xD8, 0xFF, 0xE0]))
        ctrl.testWaitForWorkQueueSync()
        let still = try XCTUnwrap(sentStills.snapshot().first)
        XCTAssertEqual(still.gopId, HostSessionController.lockScreenStillGopId)
        XCTAssertEqual(still.w, 1280)
        XCTAssertEqual(still.h, 800)
        XCTAssertEqual(still.fmt, VelaStillFormat.jpeg.wireId)
        XCTAssertEqual(still.bytes, 4)

        // Verify RGBA -> JPEG encoder downscales >1280px cleanly
        let rawW = 1600
        let rawH = 1000
        let rgba = Data(repeating: 0x80, count: rawW * rawH * 4)
        let encoded = try XCTUnwrap(MacLoopbackRfbBridge.encodeRgbaToJpeg(rgba: rgba, width: rawW, height: rawH))
        XCTAssertLessThanOrEqual(Int(max(encoded.width, encoded.height)), 1280)
        XCTAssertEqual(encoded.data.prefix(3), Data([0xFF, 0xD8, 0xFF]))
        XCTAssertEqual(MacLoopbackRfbBridge.x11Keysym(forMacKeycode: 36, modifiers: 0), 0xFF0D)
        XCTAssertEqual(MacLoopbackRfbBridge.x11Keysym(forMacKeycode: 0, modifiers: 0x01), 0x0041) // 'A'
    }

    // MARK: - 6. SecurePrompt Bypasses TransientClipboard in InputAndAXEngine

    func testSecurePromptBypassesAXAndTransientClipboardInPlanAndInjection() {
        // 1. Multiline terminal text normally uses TransientClipboard; SecurePrompt MUST force CGEventUnicode!
        let terminalNormal = InputAndAXEngine.planTextInjection(
            text: "line1\nline2",
            bundleId: "com.apple.Terminal",
            bracketedPasteIfMultiline: true,
            canUseAX: false,
            isElectronApp: false,
            secureInputActive: false
        )
        XCTAssertEqual(terminalNormal, .transientClipboardPaste(text: "line1\nline2"))

        let terminalSecure = InputAndAXEngine.planTextInjection(
            text: "line1\nline2",
            bundleId: "com.apple.Terminal",
            bracketedPasteIfMultiline: true,
            canUseAX: false,
            isElectronApp: false,
            secureInputActive: true
        )
        XCTAssertEqual(terminalSecure, .cgEventUnicode(text: "line1\nline2"))

        // 2. Electron app + long text + AX-capable native app MUST ALL bypass AX & TransientClipboard under SecurePrompt!
        let longSecret = String(repeating: "s", count: 140)
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: longSecret,
                bundleId: "com.microsoft.VSCode",
                bracketedPasteIfMultiline: true,
                canUseAX: true,
                isElectronApp: true,
                secureInputActive: true
            ),
            .cgEventUnicode(text: longSecret)
        )

        // 3. Live injectUnicodeText(..., secureInputActive: true) must NEVER call AX or TransientClipboard
        //    and must pass targetPid == 0 (HID tap, never postToPid).
        let engine = InputAndAXEngine()
        let axCalled = LockedCollector<Bool>()
        let pasteCalled = LockedCollector<Bool>()
        let cgCalls = LockedCollector<(text: String, pid: pid_t)>()

        engine.textInjectionDepsOverrideForTest = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { (pid: 4242, bundleId: "com.microsoft.VSCode") },
            queryFocusedAX: {
                axCalled.append(true)
                return InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: 9999,
                    focusedBundleId: "com.apple.SecurityAgent",
                    canUseAX: true,
                    tryAXInsert: { _ in true }
                )
            },
            dispatchCGEventUnicode: { text, targetPid in
                cgCalls.append((text, targetPid))
                return true
            },
            dispatchTransientClipboardPaste: { _, _, _, _ in
                pasteCalled.append(true)
                return .injected(.transientClipboardPaste(text: ""))
            },
            isElectronBundle: { _, _ in true },
            diagnosticLogger: { _, _ in }
        )

        let res = engine.injectUnicodeText(
            "MySudoPassword!123",
            bracketedPasteIfMultiline: true,
            forceBorrow: true,
            secureInputActive: true
        )
        XCTAssertEqual(res, .injected(.cgEventUnicode(text: "MySudoPassword!123")))
        XCTAssertTrue(axCalled.snapshot().isEmpty, "SecurePrompt must bypass AX queries")
        XCTAssertTrue(pasteCalled.snapshot().isEmpty, "SecurePrompt must NEVER call TransientClipboard (Cmd+V)")
        XCTAssertEqual(cgCalls.snapshot().count, 1)
        XCTAssertEqual(cgCalls.snapshot().first?.pid, 0, "SecurePrompt CGEvent must target HID tap (pid 0), never postToPid")
    }

    // MARK: - 7. Track D: Viewer Reconnect Budget, Frame Preservation & Unified Unlock Bar State

    func testViewerReconnectDelaysBudgetAndHandoffTriggers() {
        XCTAssertEqual(VelaViewerSessionPool.autoReconnectDelaysSec, [0.20, 0.40, 0.80, 1.50, 2.50, 4.00])
        let totalBudget = VelaViewerSessionPool.autoReconnectDelaysSec.reduce(0, +)
        XCTAssertEqual(totalBudget, 9.40, accuracy: 0.001)
        XCTAssertEqual(VelaViewerSessionPool.autoReconnectDelaysSec.first, 0.20)

        XCTAssertTrue(VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: "server shutdown (code 0)", wasConnected: true))
        XCTAssertTrue(VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: "session handoff to Winlogon", wasConnected: true))
        XCTAssertFalse(VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: "session handoff", wasConnected: false))
        XCTAssertFalse(VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: "unauthorized", wasConnected: true))
    }

    func testViewerUnifiedUnlockBarStateForWindowsAndMacOS() {
        // Windows Locked -> Unlock Form + Ctrl+Alt+Del button
        let winLocked = VelaViewerUnlockBarState.resolve(
            hostOs: "windows",
            desktopState: .locked,
            legacyScreenLocked: true,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: true,
            canSendSas: true,
            suggestedUsername: "Administrator"
        )
        XCTAssertEqual(winLocked.mode, .unlockForm)
        XCTAssertTrue(winLocked.showCtrlAltDelButton)
        XCTAssertFalse(winLocked.showUsernameField)

        // macOS Locked with Screen Sharing ON -> Unlock Form + Username field, NO Ctrl+Alt+Del
        let macLocked = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .locked,
            legacyScreenLocked: true,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: true,
            canSendSas: false,
            suggestedUsername: "chenmin"
        )
        XCTAssertEqual(macLocked.mode, .unlockForm)
        XCTAssertTrue(macLocked.showUsernameField)
        XCTAssertFalse(macLocked.showCtrlAltDelButton)
        XCTAssertEqual(macLocked.suggestedUsername, "chenmin")

        // macOS PreLogon -> Unlock Form + Username field
        let macPreLogon = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .preLogon,
            legacyScreenLocked: true,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: true,
            canSendSas: false,
            suggestedUsername: "chenmin"
        )
        XCTAssertEqual(macPreLogon.mode, .unlockForm)
        XCTAssertTrue(macPreLogon.showUsernameField)

        // macOS AccessDenied (Screen Sharing OFF) -> Actionable System Settings hint
        let macDenied = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .accessDenied,
            legacyScreenLocked: true,
            screenSharingAvailable: false,
            canCaptureSecureDesktop: false,
            canSendSas: false,
            suggestedUsername: "chenmin"
        )
        XCTAssertEqual(macDenied.mode, .accessDeniedHint)
        XCTAssertTrue(macDenied.actionHintText?.contains("屏幕共享") == true)

        // SecurePrompt -> subtle badge (with Primary display hint when applicable)
        let securePrompt = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .securePrompt,
            legacyScreenLocked: false,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: true,
            canSendSas: false,
            suggestedUsername: "chenmin",
            desktopName: "SecurityAgent:Primary"
        )
        XCTAssertEqual(securePrompt.mode, .securePromptBadge)
        XCTAssertTrue(securePrompt.titleText.contains("安全输入"))
        XCTAssertTrue(securePrompt.titleText.contains("主屏"))

        // Transitioning -> transitioningBanner
        let transitioning = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .transitioning,
            legacyScreenLocked: true,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: false,
            canSendSas: false,
            suggestedUsername: "chenmin"
        )
        XCTAssertEqual(transitioning.mode, .transitioningBanner)

        // Interactive -> hidden
        let interactive = VelaViewerUnlockBarState.resolve(
            hostOs: "macos",
            desktopState: .interactive,
            legacyScreenLocked: false,
            screenSharingAvailable: true,
            canCaptureSecureDesktop: true,
            canSendSas: false,
            suggestedUsername: "chenmin"
        )
        XCTAssertEqual(interactive.mode, .hidden)
    }

    @MainActor
    func testViewerVideoPipelinePreservesFrameOnHandoffResetAndRendersLockStillAfterHighVideoGop() throws {
        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)

        var stillNilClears = 0
        var sdrNilClears = 0
        var renderedStills: [CGImage] = []
        pipeline.onStillImageReady = { img in
            if let img {
                renderedStills.append(img)
            } else {
                stillNilClears += 1
            }
        }
        pipeline.onPresentSdrPixelBuffer = { buf in
            if buf == nil {
                sdrNilClears += 1
            }
        }

        // Advance video GOP anchor to simulate prior live streaming
        pipeline.advanceVideoAnchorForTesting(gopId: 12, frameId: 500)

        // Create a valid 16x16 JPEG payload for a lock-screen StillFrame
        let rgba = Data(repeating: 0xAA, count: 16 * 16 * 4)
        let jpg = try XCTUnwrap(MacLoopbackRfbBridge.encodeRgbaToJpeg(rgba: rgba, width: 16, height: 16))
        let lockStill = VelaDecodedStillFrame(
            gopId: HostSessionController.lockScreenStillGopId,
            frameId: 1,
            width: jpg.width,
            height: jpg.height,
            format: VelaStillFormat.jpeg.wireId,
            payload: jpg.data
        )
        pipeline.enqueueStillFrame(lockStill)
        pipeline.drainBackgroundQueuesForTesting()
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(renderedStills.count, 1, "Lock-screen StillFrame must render even after higher prior video GOP")

        // Reset with removingDisplayedImage == false (session handoff reconnect) must preserve last rendered frame!
        pipeline.reset(removingDisplayedImage: false)
        pipeline.drainBackgroundQueuesForTesting()
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(stillNilClears, 0, "Session-handoff reset must preserve displayed still frame")
        XCTAssertEqual(sdrNilClears, 0, "Session-handoff reset must preserve displayed SDR frame")
    }

    func testSecurityPromptOwnerNamesExcludesUniversalAccessAuthWarn() {
        XCTAssertTrue(MacDesktopSystemProbe.securityPromptOwnerNames.contains("SecurityAgent"))
        XCTAssertTrue(MacDesktopSystemProbe.securityPromptOwnerNames.contains("CoreAuthUI"))
        XCTAssertFalse(
            MacDesktopSystemProbe.securityPromptOwnerNames.contains("universalAccessAuthWarn"),
            "Informational layer-0 TCC sheet universalAccessAuthWarn must not trap remote sessions in secure_prompt"
        )
    }

    func testCaptureErrorClassificationAndVirtualDisplayFallbackPolicy() {
        let cg1003 = NSError(
            domain: "CoreGraphicsErrorDomain",
            code: 1003,
            userInfo: [
                NSLocalizedDescriptionKey: "Start stream failed",
                NSLocalizedFailureReasonErrorKey: "The stream is nil.",
            ]
        )
        let sc3815 = NSError(
            domain: "com.apple.ScreenCaptureKit.SCStreamErrorDomain",
            code: -3815,
            userInfo: [NSLocalizedDescriptionKey: "Display vanished"]
        )
        let tcc3801 = NSError(
            domain: "com.apple.ScreenCaptureKit.SCStreamErrorDomain",
            code: -3801,
            userInfo: [NSLocalizedDescriptionKey: "The user declined TCCs for application"]
        )

        XCTAssertTrue(HostSessionController.isNonCapturableDisplayError(cg1003))
        XCTAssertTrue(HostSessionController.shouldSelfHealCaptureError(cg1003))
        XCTAssertTrue(HostSessionController.isNonCapturableDisplayError(sc3815))
        XCTAssertTrue(HostSessionController.shouldSelfHealCaptureError(sc3815))
        XCTAssertTrue(HostSessionController.isTccCaptureError(tcc3801))
        XCTAssertFalse(HostSessionController.isNonCapturableDisplayError(tcc3801))
        XCTAssertFalse(HostSessionController.shouldSelfHealCaptureError(tcc3801))

        // Attempt 1 wakes and retries the requested physical/primary display first.
        XCTAssertFalse(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: cg1003,
                attemptNumber: 1,
                activeDisplayTargetId: "physical:148",
                virtualSupported: true
            )
        )
        // Attempt 2 falls back to CGVirtualDisplay when physical/primary stays uncapturable.
        XCTAssertTrue(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: cg1003,
                attemptNumber: 2,
                activeDisplayTargetId: "physical:148",
                virtualSupported: true
            )
        )
        XCTAssertTrue(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: cg1003,
                attemptNumber: 2,
                activeDisplayTargetId: "primary",
                virtualSupported: true
            )
        )
        // Already on virtual or TCC denial must not trigger fallback.
        XCTAssertFalse(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: cg1003,
                attemptNumber: 2,
                activeDisplayTargetId: "virtual",
                virtualSupported: true
            )
        )
        XCTAssertFalse(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: tcc3801,
                attemptNumber: 2,
                activeDisplayTargetId: "primary",
                virtualSupported: true
            )
        )

        let userStopped3817 = NSError(
            domain: "com.apple.ScreenCaptureKit.SCStreamErrorDomain",
            code: -3817,
            userInfo: [NSLocalizedDescriptionKey: "用户已停止流播放"]
        )
        XCTAssertTrue(HostSessionController.isUserStoppedCaptureError(userStopped3817))
        XCTAssertFalse(HostSessionController.shouldSelfHealCaptureError(userStopped3817))
        XCTAssertFalse(
            HostSessionController.shouldFallbackToVirtualOnCaptureFailure(
                error: userStopped3817,
                attemptNumber: 2,
                activeDisplayTargetId: "primary",
                virtualSupported: true
            )
        )
    }

    func testPausedRfbKeepAliveReleasesOnLocalPhysicalHidActivityOnlyWhenUnlocked() {
        XCTAssertTrue(
            HostSessionController.shouldReleasePausedRfbKeepAliveOnLocalHid(
                isRfbConnectedAndPaused: true,
                desktopState: .interactive,
                localPhysicalHidIdleSeconds: 0.25
            ),
            "Walking up and typing/moving on the Mac must release paused screensharingd curtain"
        )
        XCTAssertFalse(
            HostSessionController.shouldReleasePausedRfbKeepAliveOnLocalHid(
                isRfbConnectedAndPaused: true,
                desktopState: .interactive,
                localPhysicalHidIdleSeconds: 2.5
            ),
            "Purely remote sessions with idle local Mac HID must preserve paused RFB keepalive"
        )
        XCTAssertFalse(
            HostSessionController.shouldReleasePausedRfbKeepAliveOnLocalHid(
                isRfbConnectedAndPaused: false,
                desktopState: .interactive,
                localPhysicalHidIdleSeconds: 0.1
            )
        )
        XCTAssertFalse(
            HostSessionController.shouldReleasePausedRfbKeepAliveOnLocalHid(
                isRfbConnectedAndPaused: true,
                desktopState: .locked,
                localPhysicalHidIdleSeconds: 0.1
            )
        )
    }

    func testExamRc6LocalPhysicalHidIdleExcludesAnyEventAndNullEventTypes() {
        // Reproduces live macOS rc.5 field bug (2026-12-30T10:54:54Z & 10:55:20Z):
        // After remote RFB unlock, moving the mouse from Android caused
        // `CGEventSource.secondsSinceLastEventType(.hidSystemState, kCGAnyInputEventType)`
        // to drop to 0.06s even while all 8 physical HID types were 2531s idle, falsely
        // releasing paused loopback RFB Curtain Mode and causing macOS to re-lock 0.36s later.
        let rawValues = Set(InputAndAXEngine.physicalHidEventTypes.map(\.rawValue))
        XCTAssertFalse(rawValues.isEmpty)
        XCTAssertFalse(
            rawValues.contains(UInt32.max),
            "physicalHidEventTypes must NEVER include kCGAnyInputEventType (UInt32.max)"
        )
        XCTAssertFalse(
            rawValues.contains(CGEventType.null.rawValue),
            "physicalHidEventTypes must NEVER include CGEventType.null (0)"
        )

        // Simulate real macOS WindowServer readings where kCGAnyInputEventType / .null report 0.06s
        // from synthetic remote input while all physical HID event types report 2531s idle:
        var sampledTypes: [UInt32] = []
        let idle = InputAndAXEngine.minimumPhysicalHidIdleSeconds { evType in
            sampledTypes.append(evType.rawValue)
            if evType.rawValue == UInt32.max || evType == .null {
                return 0.06
            }
            return 2531.0
        }
        XCTAssertEqual(idle, 2531.0, accuracy: 0.001)
        XCTAssertFalse(sampledTypes.contains(UInt32.max))
        XCTAssertFalse(sampledTypes.contains(CGEventType.null.rawValue))
        XCTAssertFalse(
            HostSessionController.shouldReleasePausedRfbKeepAliveOnLocalHid(
                isRfbConnectedAndPaused: true,
                desktopState: .interactive,
                localPhysicalHidIdleSeconds: idle
            ),
            "Synthetic remote input must NEVER trigger paused RFB teardown and macOS screen re-lock"
        )
    }
}
