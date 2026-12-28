import CoreGraphics
import Foundation
import XCTest
@testable import VelaHostCore

final class Stage1PrecisionAndEmergencyStopTests: XCTestCase {

    // MARK: - W1.1: AxTreeSnapshotEngine Display-Relative Normalization, Culling & Dual-Endpoint Quantization

    func testAxTreeNormalizationAlwaysDisplayRelativeAcrossMultiDisplayAndNonFullscreenWindows() {
        let primaryDisplay = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        let leftNegativeDisplay = CGRect(x: -1920, y: 0, width: 1920, height: 1080)
        let rightVirtualDisplay = CGRect(x: 1728, y: 0, width: 2560, height: 1440)

        // Non-fullscreen window on negative-origin secondary monitor (explicit windowId != nil).
        let secondaryWin = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 42,
            pid: 9001,
            layer: 0,
            bounds: CGRect(x: -1520, y: 180, width: 960, height: 640)
        )
        let primaryWin = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 10,
            pid: 9002,
            layer: 0,
            bounds: CGRect(x: 120, y: 80, width: 900, height: 700)
        )
        let virtualWin = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 77,
            pid: 9003,
            layer: 0,
            bounds: CGRect(x: 2028, y: 140, width: 1200, height: 800)
        )

        let selected = AxTreeSnapshotEngine.selectTargetWindow(
            from: [primaryWin, secondaryWin, virtualWin],
            windowId: 42,
            displayBounds: leftNegativeDisplay,
            skipPid: { _ in false }
        )
        XCTAssertEqual(selected, secondaryWin)

        // Button inside non-fullscreen window #42 MUST be normalized relative to `leftNegativeDisplay`
        // (NOT relative to `secondaryWin.bounds`).
        let buttonFrame = CGRect(x: -1400, y: 260, width: 180, height: 44)
        let displayNorm = AxTreeSnapshotEngine.normalizeRect(buttonFrame, in: leftNegativeDisplay)
        let wrongWindowNorm = AxTreeSnapshotEngine.normalizeRect(buttonFrame, in: secondaryWin.bounds)

        XCTAssertEqual(displayNorm[0], 520.0 / 1920.0, accuracy: 1e-6)
        XCTAssertEqual(displayNorm[1], 260.0 / 1080.0, accuracy: 1e-6)
        XCTAssertEqual(displayNorm[2], 180.0 / 1920.0, accuracy: 1e-6)
        XCTAssertEqual(displayNorm[3], 44.0 / 1080.0, accuracy: 1e-6)
        XCTAssertNotEqual(displayNorm[0], wrongWindowNorm[0], "Display-relative X must differ from window-relative X")

        // Non-fullscreen window on positive-offset right virtual display
        let virtualButton = CGRect(x: 2368, y: 360, width: 256, height: 72)
        let virtualNorm = AxTreeSnapshotEngine.normalizeRect(virtualButton, in: rightVirtualDisplay)
        XCTAssertEqual(virtualNorm[0], (2368.0 - 1728.0) / 2560.0, accuracy: 1e-6) // 0.25
        XCTAssertEqual(virtualNorm[1], 360.0 / 1440.0, accuracy: 1e-6)            // 0.25
        XCTAssertEqual(virtualNorm[2], 256.0 / 2560.0, accuracy: 1e-6)            // 0.10
        XCTAssertEqual(virtualNorm[3], 72.0 / 1440.0, accuracy: 1e-6)             // 0.05

        // Verify primary display non-fullscreen window too
        let primaryBtn = CGRect(x: 432, y: 279.25, width: 172.8, height: 111.7)
        let primaryNorm = AxTreeSnapshotEngine.normalizeRect(primaryBtn, in: primaryDisplay)
        XCTAssertEqual(primaryNorm[0], 0.25, accuracy: 1e-6)
        XCTAssertEqual(primaryNorm[1], 0.25, accuracy: 1e-6)
        XCTAssertEqual(primaryNorm[2], 0.10, accuracy: 1e-6)
        XCTAssertEqual(primaryNorm[3], 0.10, accuracy: 1e-6)
    }

    func testAxTreeCrossDisplayWindowCullingBeforeTraversal() {
        let primaryDisplay = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        let secondaryDisplay = CGRect(x: -1920, y: 0, width: 1920, height: 1080)

        let primaryOnly = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 10, pid: 1001, layer: 0, bounds: CGRect(x: 100, y: 100, width: 800, height: 600)
        )
        let secondaryOnly = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 20, pid: 1002, layer: 0, bounds: CGRect(x: -1800, y: 120, width: 1200, height: 800)
        )
        // Touches display edge at x=0 with zero interior overlap with secondaryDisplay [-1920, 0)
        let edgeTouchingPrimary = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 30, pid: 1003, layer: 0, bounds: CGRect(x: 0, y: 50, width: 500, height: 400)
        )
        // Spans across both displays (-400 .. +400)
        let spanning = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 40, pid: 1004, layer: 0, bounds: CGRect(x: -400, y: 200, width: 800, height: 500)
        )
        let selfPidOnSecondary = AxTreeSnapshotEngine.WindowCandidate(
            windowId: 50, pid: 9999, layer: 0, bounds: CGRect(x: -1700, y: 100, width: 900, height: 700)
        )

        let all = [primaryOnly, edgeTouchingPrimary, selfPidOnSecondary, secondaryOnly, spanning]

        // 1. Cross-display culling excludes primaryOnly and edgeTouchingPrimary from secondaryDisplay
        let filteredSecondary = AxTreeSnapshotEngine.filterWindowsOnDisplay(all, displayBounds: secondaryDisplay)
        XCTAssertEqual(filteredSecondary.map(\.windowId), [50, 20, 40])

        let filteredPrimary = AxTreeSnapshotEngine.filterWindowsOnDisplay(all, displayBounds: primaryDisplay)
        XCTAssertEqual(filteredPrimary.map(\.windowId), [10, 30, 40])

        // 2. Explicit windowId located on ANOTHER display MUST be culled (returns nil)
        XCTAssertNil(
            AxTreeSnapshotEngine.selectTargetWindow(
                from: all,
                windowId: 10,
                displayBounds: secondaryDisplay,
                skipPid: { $0 == 9999 }
            )
        )
        XCTAssertNil(
            AxTreeSnapshotEngine.selectTargetWindow(
                from: all,
                windowId: 30,
                displayBounds: secondaryDisplay,
                skipPid: { $0 == 9999 }
            )
        )

        // 3. Auto selection (windowId == nil) skips off-display windows AND self-PID window
        let autoSecondary = AxTreeSnapshotEngine.selectTargetWindow(
            from: all,
            windowId: nil,
            displayBounds: secondaryDisplay,
            skipPid: { $0 == 9999 }
        )
        XCTAssertEqual(autoSecondary?.windowId, 20)
    }

    func testDualEndpointNorm1000QuantizationEliminatesRightBottomEdgeDriftWithin2Pt() {
        // Adversarial case: x0 = 0.2504 (250.4), w = 0.1004 (100.4) -> true x1 = 0.3508 (350.8).
        // Naive quantization: x0 = 250, w = 100 -> x0 + w = 350 (0.8 norm1000 error = 2.05pt on 2560pt, 3.07pt on 3840pt).
        // Dual-endpoint quantization: x0 = 250, x1 = 351 -> w = 101 (0.2 norm1000 error = 0.51pt on 2560pt).
        let q = AxTreeSnapshotEngine.quantizeRectNormToNorm1000([0.2504, 0.4004, 0.1004, 0.2004])
        XCTAssertEqual(q.x, 250)
        XCTAssertEqual(q.y, 400)
        XCTAssertEqual(q.x + q.w, 351)
        XCTAssertEqual(q.y + q.h, 601)
        XCTAssertEqual(q.w, 101)
        XCTAssertEqual(q.h, 201)

        // Sweep across realistic desktop display geometries (including negative-origin & 4K logical widths)
        let displays: [CGRect] = [
            CGRect(x: 0, y: 0, width: 1728, height: 1117),
            CGRect(x: -1920, y: 0, width: 1920, height: 1080),
            CGRect(x: 1728, y: 0, width: 2560, height: 1440),
            CGRect(x: 0, y: 0, width: 3840, height: 2160),
        ]

        var maxEdgeErrorPt: CGFloat = 0
        for display in displays {
            for step in 0..<40 {
                let f = CGFloat(step)
                let rx = display.minX + f * 37.3 + 0.4
                let ry = display.minY + f * 21.7 + 0.4
                let rw: CGFloat = 113.6 + f * 4.3
                let rh: CGFloat = 33.4 + f * 2.9
                let rect = CGRect(x: rx, y: ry, width: rw, height: rh)
                let clipped = rect.intersection(display)
                guard !clipped.isNull, !clipped.isEmpty else { continue }

                let norm1000 = AxTreeSnapshotEngine.normalizeRectToNorm1000(rect, in: display)
                XCTAssertLessThanOrEqual(norm1000.x + norm1000.w, 1000)
                XCTAssertLessThanOrEqual(norm1000.y + norm1000.h, 1000)

                let reconX0 = display.minX + (CGFloat(norm1000.x) / 1000.0) * display.width
                let reconY0 = display.minY + (CGFloat(norm1000.y) / 1000.0) * display.height
                let reconX1 = display.minX + (CGFloat(norm1000.x + norm1000.w) / 1000.0) * display.width
                let reconY1 = display.minY + (CGFloat(norm1000.y + norm1000.h) / 1000.0) * display.height

                let errs = [
                    abs(reconX0 - clipped.minX),
                    abs(reconY0 - clipped.minY),
                    abs(reconX1 - clipped.maxX),
                    abs(reconY1 - clipped.maxY),
                ]
                for err in errs {
                    maxEdgeErrorPt = max(maxEdgeErrorPt, err)
                    XCTAssertLessThanOrEqual(
                        err,
                        2.0,
                        "Edge deviation \(err)pt exceeded 2.0pt on display \(display) for rect \(rect)"
                    )
                }
            }
        }
        XCTAssertLessThanOrEqual(maxEdgeErrorPt, 2.0)

        // Malformed / non-finite / out-of-range safety
        let empty = AxTreeSnapshotEngine.quantizeRectNormToNorm1000([0.1, 0.2])
        XCTAssertEqual(empty.x, 0)
        XCTAssertEqual(empty.w, 0)
        let clamped = AxTreeSnapshotEngine.quantizeRectNormToNorm1000([-0.2, .nan, 1.5, 2.0])
        XCTAssertEqual(clamped.x, 0)
        XCTAssertEqual(clamped.w, 1000)
        XCTAssertEqual(clamped.y, 0)
        XCTAssertEqual(clamped.h, 1000)
    }

    // MARK: - W1.1: HostSessionController lastObservedDisplayId Routing for GuideOverlay

    func testHostSessionControllerGuideOverlayRoutesToLastObservedDisplayAcrossObserveOnlyAndDisplaySwitch() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-guide-routing-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let virtualBounds = CGRect(x: 1728, y: 0, width: 1920, height: 1080)
        let primaryBounds = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        let secondaryBounds = CGRect(x: -1920, y: 0, width: 1920, height: 1080)

        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: tmpDir.appendingPathComponent("profiles.json"))
        )
        ctrl.testSeedRestoredSessionState(clientName: "Agent-ObserveOnly", displayID: 101)
        ctrl.snapshotDisplayTargetResolverForTest = { displayId in
            guard let raw = displayId?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
                return (101, virtualBounds)
            }
            switch raw.lowercased() {
            case "virtual":
                return (101, virtualBounds)
            case "primary":
                return (1, primaryBounds)
            case "physical:2":
                return (2, secondaryBounds)
            default:
                return nil
            }
        }

        final class CaptureState: @unchecked Sendable {
            private let lock = NSLock()
            var tier: VelaClientPermissionTier = .observeOnly
            var guideBounds: [CGRect] = []
            var sentControls: [Data] = []

            func getTier() -> VelaClientPermissionTier { lock.withLock { tier } }
            func setTier(_ next: VelaClientPermissionTier) { lock.withLock { tier = next } }
            func recordGuide(_ bounds: CGRect) { lock.withLock { guideBounds.append(bounds) } }
            func recordControl(_ data: Data) { lock.withLock { sentControls.append(data) } }
            func lastGuide() -> CGRect? { lock.withLock { guideBounds.last } }
            func controls() -> [Data] { lock.withLock { sentControls } }
        }

        let state = CaptureState()
        ctrl.permissionTierOverrideForTest = { state.getTier() }
        ctrl.onGuideOverlay = { _, clear, bounds in
            if !clear {
                state.recordGuide(bounds)
            }
        }
        ctrl.onControlSentForTest = { data in
            state.recordControl(data)
        }

        let sampleAnn = VelaGuideAnnotation(
            kind: .highlight, x1000: 120, y1000: 240, w1000: 200, h1000: 60, label: "Save", ttlMs: 3000
        )

        // 1. Before any explicit display observation, GuideOverlay uses active display ("virtual")
        XCTAssertNil(ctrl.testLastObservedDisplayId)
        ctrl.testProcessControlSync(.guideOverlay(annotations: [sampleAnn], clear: false))
        XCTAssertEqual(state.lastGuide(), virtualBounds)

        // 2. In ObserveOnly, DisplayTargetControl is denied with TIER_DENIED and must NOT mutate lastObservedDisplayId
        ctrl.testProcessControlSync(.displayTargetControl(target: "primary"))
        XCTAssertNil(ctrl.testLastObservedDisplayId)
        let sawTierDenied = state.controls().contains { data in
            if case let .agentError(_, code, _, _) = ProtocolCodec.decodeHostControl(data) {
                return code == "TIER_DENIED"
            }
            return false
        }
        XCTAssertTrue(sawTierDenied, "ObserveOnly must deny DisplayTargetControl with TIER_DENIED")

        // 3. SnapshotRequest with explicit displayId="primary" (allowed in ObserveOnly) routes subsequent GuideOverlay to primary
        ctrl.testProcessControlSync(
            .snapshotRequest(requestId: 10, displayId: "primary", windowId: nil, maxWidth: 1280, format: .jpeg)
        )
        XCTAssertEqual(ctrl.testLastObservedDisplayId, "primary")
        ctrl.testProcessControlSync(.guideOverlay(annotations: [sampleAnn], clear: false))
        XCTAssertEqual(state.lastGuide(), primaryBounds)

        // 4. AxTreeRequest with explicit displayId="physical:2" updates lastObservedDisplayId and routes GuideOverlay to negative-origin secondary
        ctrl.testProcessControlSync(
            .axTreeRequest(requestId: 11, displayId: "physical:2", windowId: nil, maxDepth: 4, maxNodes: 50)
        )
        XCTAssertEqual(ctrl.testLastObservedDisplayId, "physical:2")
        ctrl.testProcessControlSync(.guideOverlay(annotations: [sampleAnn], clear: false))
        XCTAssertEqual(state.lastGuide(), secondaryBounds)

        // 5. Invalid displayId must NOT overwrite valid lastObservedDisplayId
        ctrl.testProcessControlSync(
            .snapshotRequest(requestId: 12, displayId: "physical:999", windowId: nil, maxWidth: 1280, format: .jpeg)
        )
        XCTAssertEqual(ctrl.testLastObservedDisplayId, "physical:2")
        ctrl.testProcessControlSync(.guideOverlay(annotations: [sampleAnn], clear: false))
        XCTAssertEqual(state.lastGuide(), secondaryBounds)

        // 6. FullControl DisplayTargetControl confirms/switches active display ("virtual") and updates lastObservedDisplayId
        state.setTier(.fullControl)
        ctrl.testProcessControlSync(.displayTargetControl(target: "virtual"))
        XCTAssertEqual(ctrl.testLastObservedDisplayId, "virtual")
        ctrl.testProcessControlSync(.guideOverlay(annotations: [sampleAnn], clear: false))
        XCTAssertEqual(state.lastGuide(), virtualBounds)

        // 7. Disconnect resets lastObservedDisplayId cleanly
        ctrl.testProcessControlSync(.disconnect)
        XCTAssertNil(ctrl.testLastObservedDisplayId)
    }

    // MARK: - W1.2: Double-Esc Emergency Stop Coordinator & Strict <50ms Flush-Before-Close

    func testEmergencyStopCoordinatorMountsForRemoteAndLocalAndZeroWhenIdle() {
        final class Counter: @unchecked Sendable {
            private let lock = NSLock()
            var mounts = 0
            var unmounts = 0
            var triggers: [Set<EmergencyStopScope>] = []
            func onMount() { lock.withLock { mounts += 1 } }
            func onUnmount() { lock.withLock { unmounts += 1 } }
            func onTrigger(_ scopes: Set<EmergencyStopScope>) { lock.withLock { triggers.append(scopes) } }
            func snapshot() -> (Int, Int, [Set<EmergencyStopScope>]) { lock.withLock { (mounts, unmounts, triggers) } }
        }

        let counter = Counter()
        let coord = EmergencyStopSessionCoordinator(
            windowSeconds: 0.45,
            onMountMonitor: { counter.onMount() },
            onUnmountMonitor: { counter.onUnmount() },
            onTrigger: { counter.onTrigger($0) }
        )

        // Idle: zero monitors mounted, Double-Esc does nothing
        XCTAssertFalse(coord.isMonitorMounted)
        XCTAssertFalse(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 1.0))
        XCTAssertFalse(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 1.2))
        XCTAssertEqual(counter.snapshot().0, 0)
        XCTAssertEqual(counter.snapshot().2.count, 0)

        // Remote agent only -> mounts once -> Double-Esc triggers and unmounts
        coord.setScope(.remoteAgent, active: true)
        XCTAssertTrue(coord.isMonitorMounted)
        XCTAssertEqual(counter.snapshot().0, 1)
        XCTAssertFalse(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 2.0))
        XCTAssertTrue(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 2.25))
        XCTAssertFalse(coord.isMonitorMounted)
        XCTAssertEqual(counter.snapshot().1, 1)
        XCTAssertEqual(counter.snapshot().2, [[.remoteAgent]])

        // Local interactive only -> mounts once -> Double-Esc triggers and unmounts
        coord.setScope(.localInteractive, active: true)
        XCTAssertTrue(coord.isMonitorMounted)
        XCTAssertEqual(counter.snapshot().0, 2)
        XCTAssertFalse(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 3.0))
        XCTAssertTrue(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 3.3))
        XCTAssertFalse(coord.isMonitorMounted)
        XCTAssertEqual(counter.snapshot().1, 2)
        XCTAssertEqual(counter.snapshot().2.last, [.localInteractive])

        // Both active simultaneously -> mounts ONCE; ending one keeps monitor active until both end
        coord.setScope(.remoteAgent, active: true)
        coord.setScope(.localInteractive, active: true)
        XCTAssertEqual(counter.snapshot().0, 3)
        coord.setScope(.remoteAgent, active: false)
        XCTAssertTrue(coord.isMonitorMounted, "Monitor must remain mounted while localInteractive is still active")
        XCTAssertEqual(counter.snapshot().1, 2)
        coord.setScope(.localInteractive, active: false)
        XCTAssertFalse(coord.isMonitorMounted, "Monitor must unmount when all scopes become idle")
        XCTAssertEqual(counter.snapshot().1, 3)
    }

    func testEmergencyStopStrictOrderingHudInputsFlushAgentErrorBeforeCloseAndLocalMode() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-estop-order-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: tmpDir.appendingPathComponent("profiles.json"))
        )

        final class Trace: @unchecked Sendable {
            private let lock = NSLock()
            var events: [String] = []
            var normalInputCount = 0
            func append(_ event: String) { lock.withLock { events.append(event) } }
            func incInput() { lock.withLock { normalInputCount += 1 } }
            func snapshot() -> ([String], Int) { lock.withLock { (events, normalInputCount) } }
            func reset() { lock.withLock { events.removeAll(); normalInputCount = 0 } }
        }

        let trace = Trace()
        ctrl.onGuideOverlay = { annotations, clear, _ in
            if clear && annotations.isEmpty {
                trace.append("hud_clear")
            }
        }
        ctrl.onLocalEmergencyStop = {
            trace.append("local_stop")
        }
        ctrl.onControlSentForTest = { data in
            switch ProtocolCodec.decodeHostControl(data) {
            case let .agentError(reqId, code, message, retryable):
                trace.append("control:AgentError(\(reqId),\(code),\(message),\(retryable))")
            case .disconnect:
                trace.append("control:Disconnect")
            default:
                break
            }
        }
        ctrl.onControlStreamFlushForTest = {
            trace.append("stream0_flush")
        }
        ctrl.onTransportCloseForTest = {
            trace.append("transport_close")
        }
        ctrl.onNormalUserInputInvokedForTest = { _ in
            trace.incInput()
        }

        // Part A: Active remote Agent + local interactive session
        ctrl.testSeedRestoredSessionState(clientName: "Agent-CLI")
        ctrl.testProcessControlSync(
            .clientCapabilities(
                maxRefreshHz: 60,
                formFactor: "agent",
                displayPlacement: "corner",
                supportsHevc10Bit: false,
                supportsHevc444: false,
                supportsClientCursor: false,
                supportsStylus: false,
                supportsClientMic: false,
                colorPrimaries: nil,
                colorTransfer: nil
            )
        )
        ctrl.setLocalInteractiveSessionActive(true)
        XCTAssertTrue(ctrl.isAgentSessionActive)
        XCTAssertTrue(ctrl.isLocalInteractiveSessionActive)
        XCTAssertTrue(ctrl.shouldMonitorEmergencyStop)

        let outcome = ctrl.emergencyStopSession()
        XCTAssertTrue(outcome.hadRemoteSession)
        XCTAssertTrue(outcome.hadAgentSession)
        XCTAssertTrue(outcome.hadLocalInteractiveSession)
        XCTAssertTrue(outcome.sentAgentError)
        XCTAssertTrue(outcome.sentDisconnect)
        XCTAssertLessThan(outcome.localClearElapsedMs, 5.0, "Local HUD/input clear must complete in <5ms")
        XCTAssertLessThan(outcome.totalElapsedMs, 50.0, "Emergency stop trigger path must complete in <50ms")
        XCTAssertFalse(ctrl.shouldMonitorEmergencyStop)
        XCTAssertTrue(ctrl.testIsEmergencyStopInputBlocked)

        // Verify strict ordering: hud_clear -> local_stop -> AgentError(EMERGENCY_STOP) -> stream0_flush -> Disconnect -> transport_close
        let (events, _) = trace.snapshot()
        let idxHud = try XCTUnwrap(events.firstIndex(of: "hud_clear"))
        let idxLocal = try XCTUnwrap(events.firstIndex(of: "local_stop"))
        let idxErr = try XCTUnwrap(
            events.firstIndex(of: "control:AgentError(0,EMERGENCY_STOP,Double-Esc emergency stop,false)")
        )
        let idxFlush = try XCTUnwrap(events.firstIndex(of: "stream0_flush"))
        let idxDisc = try XCTUnwrap(events.firstIndex(of: "control:Disconnect"))
        let idxClose = try XCTUnwrap(events.firstIndex(of: "transport_close"))

        XCTAssertLessThan(idxHud, idxErr, "HUD must clear before sending AgentError")
        XCTAssertLessThan(idxLocal, idxErr, "Local interactive stop must run before sending AgentError")
        XCTAssertLessThan(idxErr, idxFlush, "AgentError must be sent BEFORE Stream 0 flush")
        XCTAssertLessThan(idxFlush, idxDisc, "Stream 0 flush must complete BEFORE Disconnect")
        XCTAssertLessThan(idxDisc, idxClose, "Disconnect must precede transport close")

        // Queued / arriving remote inputs MUST be dropped while emergency-stop fence is active
        ctrl.testProcessControlSync(
            .pointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: true, useCurrentPos: false)
        )
        ctrl.testProcessControlSync(.key(macKeycode: 36, modifiers: 0, down: true))
        ctrl.testHandleFastInputSync(
            FastInputPacket(op: .pointerMove, flags: 0, aux: 1, f0: 0.5, f1: 0.5).encode()
        )
        XCTAssertEqual(trace.snapshot().1, 0, "All queued/late remote inputs must be dropped after emergency stop")

        ctrl.testWaitForWorkQueueSync()

        // Part B: Pure local interactive/live host mode (no remote client connected)
        trace.reset()
        ctrl.setLocalInteractiveSessionActive(true)
        XCTAssertTrue(ctrl.isLocalInteractiveSessionActive)
        XCTAssertFalse(ctrl.isAgentSessionActive)
        XCTAssertTrue(ctrl.shouldMonitorEmergencyStop)

        let localOutcome = ctrl.emergencyStopSession()
        XCTAssertFalse(localOutcome.hadRemoteSession)
        XCTAssertFalse(localOutcome.hadAgentSession)
        XCTAssertTrue(localOutcome.hadLocalInteractiveSession)
        XCTAssertFalse(localOutcome.sentAgentError, "Local-only emergency stop must not emit spurious remote AgentError")
        XCTAssertFalse(localOutcome.sentDisconnect)
        XCTAssertLessThan(localOutcome.localClearElapsedMs, 5.0)
        XCTAssertLessThan(localOutcome.totalElapsedMs, 50.0)
        XCTAssertFalse(ctrl.shouldMonitorEmergencyStop)

        let (localEvents, _) = trace.snapshot()
        XCTAssertEqual(localEvents, ["hud_clear", "local_stop"])
    }

    func testEmergencyStopRealQuicLoopbackDeliversAgentErrorBeforeDisconnect() throws {
        let tempRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-estop-loopback-\(UUID().uuidString)", isDirectory: true)
        let serverCertDir = tempRoot.appendingPathComponent("server-certs", isDirectory: true)
        let clientIdDir = tempRoot.appendingPathComponent("client-id", isDirectory: true)
        try FileManager.default.createDirectory(at: serverCertDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: clientIdDir, withIntermediateDirectories: true)
        defer {
            _ = VelaClientBridge.setIdentityDirectory(nil)
            try? FileManager.default.removeItem(at: tempRoot)
        }

        XCTAssertTrue(VelaClientBridge.setIdentityDirectory(clientIdDir.path))

        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: tempRoot.appendingPathComponent("profiles.json"))
        )
        // Simulate locked desktop so headless CI never touches CGVirtualDisplay / ScreenCaptureKit
        // while still exercising the full real QUIC + mTLS 1.3 + Stream 0 control transport.
        ctrl.systemSnapshotProviderForTest = { _, _ in
            MacDesktopSystemSnapshot(
                screenIsLocked: true,
                onConsole: true,
                loginDone: true,
                screenSharingAvailable: false,
                suggestedUsername: NSUserName()
            )
        }
        ctrl.screenSharingProbeForTest = { false }

        let serverInfo = try XCTUnwrap(
            ctrl.start(bindAddr: "127.0.0.1:0", certDir: serverCertDir.path, enableP2P: false)
        )
        defer { ctrl.stop() }
        let pairingToken = ctrl.pairingToken
        XCTAssertFalse(pairingToken.isEmpty)

        final class LoopbackProbe: @unchecked Sendable {
            private let lock = NSLock()
            let clientConnectedExp = XCTestExpectation(description: "client connected")
            let agentSessionActiveExp = XCTestExpectation(description: "host detected agent session")
            let guideShownExp = XCTestExpectation(description: "host received guide overlay")
            let hudClearedExp = XCTestExpectation(description: "host cleared HUD on emergency stop")
            let peerGotEmergencyStopExp = XCTestExpectation(description: "peer received EMERGENCY_STOP")
            let peerDisconnectedExp = XCTestExpectation(description: "peer observed QUIC disconnect")

            var firedConnect = false
            var firedAgentActive = false
            var firedGuideShown = false
            var firedHudClear = false
            var firedEmergencyStop = false
            var firedDisconnect = false
            var clientTimeline: [String] = []
            var triggerNs: UInt64 = 0
            var receivedEmergencyStopNs: UInt64 = 0

            func markTriggerNow() {
                lock.withLock { triggerNs = DispatchTime.now().uptimeNanoseconds }
            }

            func recordClientConnected() {
                let fulfill = lock.withLock { () -> Bool in
                    guard !firedConnect else { return false }
                    firedConnect = true
                    return true
                }
                if fulfill { clientConnectedExp.fulfill() }
            }

            func recordAgentActive() {
                let fulfill = lock.withLock { () -> Bool in
                    guard !firedAgentActive else { return false }
                    firedAgentActive = true
                    return true
                }
                if fulfill { agentSessionActiveExp.fulfill() }
            }

            func recordGuide(annotations: [VelaGuideAnnotation], clear: Bool) {
                if !clear && !annotations.isEmpty {
                    let fulfill = lock.withLock { () -> Bool in
                        guard !firedGuideShown else { return false }
                        firedGuideShown = true
                        return true
                    }
                    if fulfill { guideShownExp.fulfill() }
                } else if clear && annotations.isEmpty {
                    let fulfill = lock.withLock { () -> Bool in
                        guard firedGuideShown, !firedHudClear else { return false }
                        firedHudClear = true
                        return true
                    }
                    if fulfill { hudClearedExp.fulfill() }
                }
            }

            func recordClientControl(_ data: Data) {
                guard let decoded = ProtocolCodec.decodeHostControl(data) else { return }
                switch decoded {
                case let .agentError(reqId, code, message, retryable):
                    let nowNs = DispatchTime.now().uptimeNanoseconds
                    let fulfill = lock.withLock { () -> Bool in
                        clientTimeline.append("agentError:\(reqId):\(code):\(message):\(retryable)")
                        if code == EmergencyStopProtocol.errorCode, !firedEmergencyStop {
                            firedEmergencyStop = true
                            receivedEmergencyStopNs = nowNs
                            return true
                        }
                        return false
                    }
                    if fulfill { peerGotEmergencyStopExp.fulfill() }

                case .disconnect:
                    lock.withLock {
                        clientTimeline.append("disconnect")
                    }

                default:
                    break
                }
            }

            func recordClientDisconnected() {
                let fulfill = lock.withLock { () -> Bool in
                    clientTimeline.append("transport_eof")
                    guard !firedDisconnect else { return false }
                    firedDisconnect = true
                    return true
                }
                if fulfill { peerDisconnectedExp.fulfill() }
            }

            func snapshot() -> (timeline: [String], deliveryMs: Double) {
                lock.withLock {
                    let ms = (receivedEmergencyStopNs >= triggerNs && triggerNs > 0)
                        ? Double(receivedEmergencyStopNs - triggerNs) / 1_000_000.0
                        : -1.0
                    return (clientTimeline, ms)
                }
            }
        }

        let probe = LoopbackProbe()
        let coord = EmergencyStopSessionCoordinator(
            onMountMonitor: {},
            onUnmountMonitor: {},
            onTrigger: { _ in
                probe.markTriggerNow()
                _ = ctrl.emergencyStopSession()
            }
        )

        ctrl.onAgentSessionChanged = { isAgent, _, _ in
            coord.setScope(.remoteAgent, active: isAgent)
            if isAgent {
                probe.recordAgentActive()
            }
        }
        ctrl.onGuideOverlay = { annotations, clear, _ in
            probe.recordGuide(annotations: annotations, clear: clear)
        }

        let client = VelaClientBridge { event in
            switch event {
            case .connected:
                probe.recordClientConnected()
            case let .controlJSON(jsonData):
                probe.recordClientControl(jsonData)
            case .disconnected:
                probe.recordClientDisconnected()
            default:
                break
            }
        }
        defer { client.disconnect() }

        XCTAssertTrue(
            client.connect(
                candidatesCSV: "127.0.0.1:\(serverInfo.port)",
                pinnedFingerprintHex: serverInfo.fingerprint
            )
        )
        wait(for: [probe.clientConnectedExp], timeout: 5.0)

        let hello = try XCTUnwrap(ProtocolCodec.hello(
            clientName: "Agent-Loopback",
            width: 1280,
            height: 720,
            scale: 2,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: pairingToken,
            clientId: "agent-loopback-estop"
        ))
        XCTAssertTrue(client.sendControlJSON(hello))

        let agentCaps = try XCTUnwrap(ProtocolCodec.clientCapabilities(
            maxRefreshHz: 60,
            formFactor: "agent",
            displayPlacement: "corner",
            supportsHevc10Bit: false,
            supportsHevc444: false,
            supportsClientCursor: false,
            supportsStylus: false
        ))
        XCTAssertTrue(client.sendControlJSON(agentCaps))
        wait(for: [probe.agentSessionActiveExp], timeout: 5.0)
        XCTAssertTrue(coord.isMonitorMounted, "Double-Esc monitor must be mounted during active remote Agent session")

        let guideAnn = VelaGuideAnnotation(
            kind: .highlight, x1000: 100, y1000: 200, w1000: 300, h1000: 80, label: "Target", ttlMs: 5000
        )
        let guideJSON = try XCTUnwrap(ProtocolCodec.guideOverlayJSON([guideAnn], clear: false))
        XCTAssertTrue(client.sendControlJSON(guideJSON))
        wait(for: [probe.guideShownExp], timeout: 5.0)

        // Fire Double-Esc through the coordinator!
        XCTAssertFalse(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 100.0))
        XCTAssertTrue(coord.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 100.18))

        wait(
            for: [probe.hudClearedExp, probe.peerGotEmergencyStopExp, probe.peerDisconnectedExp],
            timeout: 5.0
        )

        let (timeline, deliveryMs) = probe.snapshot()
        let errEntry = "agentError:0:EMERGENCY_STOP:Double-Esc emergency stop:false"
        let errIdx = try XCTUnwrap(
            timeline.firstIndex(of: errEntry),
            "Peer must receive AgentError(EMERGENCY_STOP); got timeline=\(timeline)"
        )
        let discIdx = try XCTUnwrap(
            timeline.firstIndex(of: "disconnect"),
            "Peer must receive Disconnect after AgentError; got timeline=\(timeline)"
        )
        let eofIdx = try XCTUnwrap(
            timeline.firstIndex(of: "transport_eof"),
            "Peer must observe QUIC transport disconnect; got timeline=\(timeline)"
        )

        XCTAssertLessThan(errIdx, discIdx, "AgentError(EMERGENCY_STOP) MUST arrive strictly before Disconnect")
        XCTAssertLessThan(discIdx, eofIdx, "Disconnect MUST arrive strictly before transport EOF")
        XCTAssertGreaterThanOrEqual(deliveryMs, 0.0)
        XCTAssertLessThan(
            deliveryMs,
            50.0,
            "Loopback QUIC peer must receive AgentError(EMERGENCY_STOP) within <50ms (actual=\(deliveryMs)ms)"
        )
        XCTAssertFalse(coord.isMonitorMounted, "Double-Esc monitor must unmount after emergency stop")
    }

    func testAxTreeResetSessionSynchronouslyCancelsQueuedPerformAction() {
        let engine = AxTreeSnapshotEngine()
        let exp = XCTestExpectation(description: "queued AX action returns cancellation failure")
        final class ResultBox: @unchecked Sendable {
            private let lock = NSLock()
            var result: VelaAxActionResult?
            func set(_ r: VelaAxActionResult) { lock.withLock { result = r } }
            func get() -> VelaAxActionResult? { lock.withLock { result } }
        }
        let box = ResultBox()

        // Enqueue action and immediately invoke resetSession() (as emergencyStopSession does)
        engine.performAction(token: "s00000001:0", action: "press", text: nil) { result in
            box.set(result)
            exp.fulfill()
        }
        engine.resetSession()

        wait(for: [exp], timeout: 2.0)
        let res = box.get()
        XCTAssertEqual(res?.ok, false)
        // Whether canceled before or after trust check, it must never succeed and must fail cleanly.
        XCTAssertTrue(res?.errorCode == "STALE_ELEMENT" || res?.errorCode == "PERMISSION_DENIED")
    }

    func testActiveWindowTargetResolvesPhysicalDisplayWithoutVirtualDisplay() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-phys-pull-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: tmpDir.appendingPathComponent("profiles.json"))
        )
        ctrl.setActiveDisplayTargetForTest("primary", bounds: CGRect(x: 0, y: 0, width: 1728, height: 1117), displayID: 101)

        let target = ctrl.activeWindowTargetBoundsAndId()
        XCTAssertNotNil(target, "Physical display must resolve a valid window pull/focus/return target")
        XCTAssertEqual(target?.displayId, "primary")
        XCTAssertEqual(target?.displayID, 101)
        XCTAssertEqual(target?.bounds, CGRect(x: 0, y: 0, width: 1728, height: 1117))
    }
}
