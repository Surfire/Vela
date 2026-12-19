import Foundation
import XCTest
@testable import VelaHostCore

final class SessionResourceScopeTests: XCTestCase {

    private final class Recorder: @unchecked Sendable {
        private let lock = NSLock()
        private var _events: [String] = []
        private var _acquireCount = 0
        private var _releaseCount = 0
        private var _cursorSyncCount = 0
        private var _cursorStopCount = 0
        private var _clipboardStartCount = 0
        private var _clipboardStopCount = 0

        var events: [String] { lock.withLock { _events } }
        var acquireCount: Int { lock.withLock { _acquireCount } }
        var releaseCount: Int { lock.withLock { _releaseCount } }
        var cursorSyncCount: Int { lock.withLock { _cursorSyncCount } }
        var cursorStopCount: Int { lock.withLock { _cursorStopCount } }
        var clipboardStartCount: Int { lock.withLock { _clipboardStartCount } }
        var clipboardStopCount: Int { lock.withLock { _clipboardStopCount } }

        func makeScope() -> SessionResourceScope {
            SessionResourceScope(
                hooks: SessionResourceHooks(
                    acquireDisplayAssertion: { [self] in
                        self.lock.withLock {
                            self._acquireCount += 1
                            self._events.append("acquire_display")
                        }
                    },
                    releaseDisplayAssertion: { [self] in
                        self.lock.withLock {
                            self._releaseCount += 1
                            self._events.append("release_display")
                        }
                    },
                    syncCursorTracker: { [self] in
                        self.lock.withLock {
                            self._cursorSyncCount += 1
                            self._events.append("sync_cursor")
                        }
                    },
                    stopCursorTracker: { [self] in
                        self.lock.withLock {
                            self._cursorStopCount += 1
                            self._events.append("stop_cursor")
                        }
                    },
                    startClipboardSync: { [self] in
                        self.lock.withLock {
                            self._clipboardStartCount += 1
                            self._events.append("start_clipboard")
                        }
                    },
                    stopClipboardSync: { [self] in
                        self.lock.withLock {
                            self._clipboardStopCount += 1
                            self._events.append("stop_clipboard")
                        }
                    }
                )
            )
        }
    }

    func testFullLifecycleInactiveActiveWarmPausedActiveInactive() {
        let rec = Recorder()
        let scope = rec.makeScope()

        XCTAssertEqual(scope.state, .inactive)
        XCTAssertFalse(scope.isDisplayAssertionHeld)
        XCTAssertFalse(scope.isClipboardMonitoringActive)

        // 1. inactive -> active (client connects unlocked)
        let prev1 = scope.apply(.active, reason: "client_reconnected")
        XCTAssertEqual(prev1, .inactive)
        XCTAssertEqual(scope.state, .active)
        XCTAssertTrue(scope.isDisplayAssertionHeld)
        XCTAssertTrue(scope.isClipboardMonitoringActive)
        XCTAssertEqual(scope.lastTransitionReason, "client_reconnected")
        XCTAssertEqual(
            rec.events,
            ["acquire_display", "start_clipboard", "sync_cursor"]
        )

        // 2. active -> warmPaused (VideoStreamControl paused=true)
        let prev2 = scope.apply(.warmPaused, reason: "video_stream_paused")
        XCTAssertEqual(prev2, .active)
        XCTAssertEqual(scope.state, .warmPaused)
        XCTAssertFalse(scope.isDisplayAssertionHeld)
        XCTAssertFalse(scope.isClipboardMonitoringActive)
        XCTAssertEqual(rec.acquireCount, 1)
        XCTAssertEqual(rec.releaseCount, 1)
        XCTAssertEqual(rec.clipboardStartCount, 1)
        XCTAssertEqual(rec.clipboardStopCount, 1)
        XCTAssertEqual(rec.cursorStopCount, 1)

        // 3. warmPaused -> active (VideoStreamControl paused=false)
        let prev3 = scope.apply(.active, reason: "video_stream_resumed")
        XCTAssertEqual(prev3, .warmPaused)
        XCTAssertEqual(scope.state, .active)
        XCTAssertTrue(scope.isDisplayAssertionHeld)
        XCTAssertTrue(scope.isClipboardMonitoringActive)
        XCTAssertEqual(rec.acquireCount, 2)
        XCTAssertEqual(rec.clipboardStartCount, 2)
        XCTAssertEqual(rec.cursorSyncCount, 2)

        // 4. active -> inactive (client disconnects)
        let prev4 = scope.apply(.inactive, reason: "client_disconnected")
        XCTAssertEqual(prev4, .active)
        XCTAssertEqual(scope.state, .inactive)
        XCTAssertFalse(scope.isDisplayAssertionHeld)
        XCTAssertFalse(scope.isClipboardMonitoringActive)
        XCTAssertEqual(rec.releaseCount, 2)
        XCTAssertEqual(rec.clipboardStopCount, 2)
        XCTAssertEqual(rec.cursorStopCount, 2)
    }

    func testScreenLockUnlockAndConnectWhileLockedAvoidDoubleAcquireOrDoubleRelease() {
        let rec = Recorder()
        let scope = rec.makeScope()

        // Client connects while macOS screen is locked -> starts directly in warmPaused
        scope.apply(.warmPaused, reason: "client_reconnected")
        XCTAssertEqual(scope.state, .warmPaused)
        XCTAssertFalse(scope.isDisplayAssertionHeld)
        XCTAssertFalse(scope.isClipboardMonitoringActive)
        XCTAssertEqual(rec.acquireCount, 0)
        XCTAssertEqual(rec.releaseCount, 0)

        // Screen unlocks -> enters active cleanly
        scope.apply(.active, reason: "screen_unlocked")
        XCTAssertEqual(scope.state, .active)
        XCTAssertTrue(scope.isDisplayAssertionHeld)
        XCTAssertTrue(scope.isClipboardMonitoringActive)
        XCTAssertEqual(rec.acquireCount, 1)
        XCTAssertEqual(rec.clipboardStartCount, 1)

        // Repeated active (e.g. reconnect without disconnect) must NOT double-acquire display assertion
        scope.apply(.active, reason: "client_reconnected")
        XCTAssertEqual(rec.acquireCount, 1, "Display assertion must not be double-acquired while already held")
        XCTAssertEqual(rec.clipboardStartCount, 1, "Clipboard sync must not be double-started while active")

        // Screen locks -> warmPaused releases assertion & pauses clipboard/cursor
        scope.apply(.warmPaused, reason: "screen_locked")
        XCTAssertEqual(scope.state, .warmPaused)
        XCTAssertFalse(scope.isDisplayAssertionHeld)
        XCTAssertEqual(rec.releaseCount, 1)
        XCTAssertEqual(rec.clipboardStopCount, 1)

        // Video pause while already locked -> stays warmPaused without double-releasing
        scope.apply(.warmPaused, reason: "video_stream_paused")
        XCTAssertEqual(rec.releaseCount, 1, "Display assertion must not be double-released")
        XCTAssertEqual(rec.clipboardStopCount, 1, "Clipboard sync must not be double-stopped")

        // Screen unlocks -> active resumes
        scope.apply(.active, reason: "screen_unlocked")
        XCTAssertEqual(rec.acquireCount, 2)
        XCTAssertEqual(rec.clipboardStartCount, 2)
    }

    func testStopFromActiveWarmPausedAndRepeatedInactiveIsIdempotent() {
        let rec = Recorder()
        let scope = rec.makeScope()

        scope.apply(.active, reason: "client_reconnected")
        scope.apply(.warmPaused, reason: "video_stream_paused")
        XCTAssertEqual(rec.releaseCount, 1)
        XCTAssertEqual(rec.clipboardStopCount, 1)

        // Host stop from warmPaused must stay idempotent without double-releasing assertion/clipboard
        scope.apply(.inactive, reason: "host_stopped")
        XCTAssertEqual(scope.state, .inactive)
        XCTAssertEqual(rec.releaseCount, 1)
        XCTAssertEqual(rec.clipboardStopCount, 1)

        // Second stop() call stays idempotent with zero extra releases
        scope.apply(.inactive, reason: "host_stopped")
        XCTAssertEqual(scope.state, .inactive)
        XCTAssertEqual(rec.releaseCount, 1)
        XCTAssertEqual(rec.clipboardStopCount, 1)
    }

    func testHostSessionControllerResourceTransitionsBuildVersionAndDeinitSafety() {
        let versionSummary = HostSessionController.buildVersionSummary()
        XCTAssertFalse(versionSummary.isEmpty)
        XCTAssertTrue(versionSummary.contains("(") && versionSummary.contains(")"))

        weak var weakController: HostSessionController?
        autoreleasepool {
            let controller = HostSessionController(environment: [:])
            weakController = controller
            XCTAssertEqual(controller.sessionResourceState, .inactive)

            controller.testSeedRestoredSessionState(clientName: "UnitTest-Client")
            controller.testProcessControlSync(.videoStreamControl(paused: true))
            XCTAssertEqual(controller.sessionResourceState, .warmPaused)

            controller.testProcessControlSync(.disconnect)
            XCTAssertEqual(controller.sessionResourceState, .inactive)

            controller.stop()
            XCTAssertEqual(controller.sessionResourceState, .inactive)
            // Also verify deinit without calling stop() again does not trap or leak.
        }
        XCTAssertNil(weakController, "HostSessionController must deallocate cleanly after resource transitions")
    }
}
