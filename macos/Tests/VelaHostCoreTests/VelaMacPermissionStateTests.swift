import Foundation
import XCTest
@testable import VelaHostCore

final class VelaMacPermissionStateTests: XCTestCase {
    /// Regression test for Surfire/Vela#158:
    /// When Screen Recording is ALREADY granted at process launch, initial & repeated polls MUST
    /// NEVER flip `needsScreenRecordingRelaunch` to `true` or surface `.relaunchForScreenRecording`.
    func testAlreadyGrantedAtLaunchNeverTriggersFalseRelaunchLoop() {
        var state = VelaMacPermissionState(
            initialScreenRecordingGranted: true,
            initialAccessibilityGranted: true,
            initialScreenSharingGranted: true
        )
        XCTAssertTrue(state.hasScreenRecording)
        XCTAssertTrue(state.hasAccessibility)
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertNil(state.nextCriticalStep)
        XCTAssertFalse(state.shouldPollCorePermissions)

        // Simulate launch-time refreshStatus() -> pollPermissionsOnce() and subsequent polls.
        state.update(screenRecording: true, accessibility: true)
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertNil(state.nextCriticalStep)

        state.update(screenRecording: true, accessibility: false)
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertEqual(state.nextCriticalStep, .grantAccessibility)
        XCTAssertTrue(state.shouldPollCorePermissions)
    }

    /// Verifies honest mid-session Screen Recording grant lifecycle:
    /// - Launch without Screen Recording -> `.grantScreenRecording`
    /// - Opening System Settings does NOT falsely claim "已授权需重启"; instead enables honest
    ///   manual relaunch fallback while keeping primary CTA on `.grantScreenRecording`.
    /// - Once live preflight transitions to `true`, `.relaunchForScreenRecording` activates.
    /// - If revoked back to `false`, `.relaunchForScreenRecording` clears immediately.
    func testMidSessionScreenRecordingGrantAndRevocationLifecycle() {
        var state = VelaMacPermissionState(
            initialScreenRecordingGranted: false,
            initialAccessibilityGranted: true,
            initialScreenSharingGranted: false
        )
        XCTAssertEqual(state.nextCriticalStep, .grantScreenRecording)
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertFalse(state.shouldOfferManualRelaunchFallback)
        XCTAssertTrue(state.shouldPollCorePermissions)

        // User opens System Settings but hasn't toggled permission yet (or closed System Settings).
        state.markOpenedScreenRecordingSettings()
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertEqual(state.nextCriticalStep, .grantScreenRecording)
        XCTAssertTrue(state.shouldOfferManualRelaunchFallback)

        // User grants Screen Recording in System Settings -> live preflight turns true -> relaunch needed!
        state.update(screenRecording: true, accessibility: true)
        XCTAssertTrue(state.needsScreenRecordingRelaunch)
        XCTAssertEqual(state.nextCriticalStep, .relaunchForScreenRecording)
        XCTAssertFalse(state.shouldOfferManualRelaunchFallback)
        XCTAssertFalse(state.shouldPollCorePermissions)

        // If user revokes permission before restarting, never lie that Screen Recording is granted!
        state.update(screenRecording: false, accessibility: true)
        XCTAssertFalse(state.needsScreenRecordingRelaunch)
        XCTAssertEqual(state.nextCriticalStep, .grantScreenRecording)
        XCTAssertTrue(state.shouldOfferManualRelaunchFallback)
    }

    func testDiagnosticExportHeaderIncludesPermissionsLine() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-diag-perm-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let logger = VelaDiagnosticLog(logDirectory: dir)
        logger.log("permissions", "test entry")
        let exportedURL = try logger.exportDiagnostics(to: dir)
        let exported = try String(contentsOf: exportedURL, encoding: .utf8)
        XCTAssertTrue(exported.contains("Permissions: screenRecording="), exported)
        XCTAssertTrue(exported.contains("accessibility="), exported)
    }

    func testRelaunchHelperScriptUsesOpenNewInstanceAfterPidExit() {
        let script = VelaUpdater.relaunchHelperScript
        XCTAssertTrue(script.contains("kill -0 \"$1\""), script)
        XCTAssertTrue(script.contains("/bin/sleep 0.25"), script)
        XCTAssertTrue(script.contains("/usr/bin/open -n \"$2\""), script)
    }
}
