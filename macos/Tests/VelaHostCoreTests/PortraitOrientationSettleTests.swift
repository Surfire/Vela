import Foundation
import XCTest
@testable import VelaHostCore

final class PortraitOrientationSettleTests: XCTestCase {
    func testOrientationSettleVerificationMatchesRequestedOrientation() {
        // Portrait requires height >= width (e.g. rotated tablet 1856x2960).
        XCTAssertTrue(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 1856,
                height: 2960,
                orientation: .portrait
            )
        )
        // Stale landscape dimensions after a portrait request MUST be rejected.
        XCTAssertFalse(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 2960,
                height: 1856,
                orientation: .portrait
            )
        )

        // Landscape requires width >= height.
        XCTAssertTrue(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 2960,
                height: 1856,
                orientation: .landscape
            )
        )
        // Stale portrait dimensions after a landscape request MUST be rejected.
        XCTAssertFalse(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 1856,
                height: 2960,
                orientation: .landscape
            )
        )

        // Square dimensions satisfy both orientations; zero dimensions satisfy neither.
        XCTAssertTrue(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 1920,
                height: 1920,
                orientation: .portrait
            )
        )
        XCTAssertTrue(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 1920,
                height: 1920,
                orientation: .landscape
            )
        )
        XCTAssertFalse(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 0,
                height: 2960,
                orientation: .portrait
            )
        )
        XCTAssertFalse(
            HostSessionController.doesDisplaySizeMatchOrientation(
                width: 2960,
                height: 0,
                orientation: .landscape
            )
        )
    }

    func testDimensionMismatchTrackerDetectsSustainedTransposedPortraitFrames() {
        var tracker = CapturePipeline.DimensionMismatchTracker()
        XCTAssertEqual(CapturePipeline.sustainedDimensionMismatchThreshold, 3)

        // First two mismatched portrait frames (while encoder expects 2960x1856) are absorbed
        // as potential transient pre-switch residuals.
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        XCTAssertEqual(tracker.consecutiveCount, 1)
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        XCTAssertEqual(tracker.consecutiveCount, 2)

        // Third consecutive transposed frame confirms WindowServer settled to portrait -> reconfigure!
        let triggered = tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960)
        XCTAssertEqual(triggered?.width, 1856)
        XCTAssertEqual(triggered?.height, 2960)

        // Counter resets after firing so recovery triggers once per sustained burst.
        XCTAssertEqual(tracker.consecutiveCount, 0)
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        XCTAssertEqual(tracker.consecutiveCount, 1)
    }

    func testDimensionMismatchTrackerResetsOnSizeChangeOrInvalidDimensions() {
        var tracker = CapturePipeline.DimensionMismatchTracker()

        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        XCTAssertEqual(tracker.consecutiveCount, 2)

        // Different mismatched size resets streak to 1 instead of firing prematurely.
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1200, bufferHeight: 1920))
        XCTAssertEqual(tracker.consecutiveCount, 1)
        XCTAssertEqual(tracker.lastMismatchedWidth, 1200)
        XCTAssertEqual(tracker.lastMismatchedHeight, 1920)

        // Invalid dimensions reset tracker cleanly.
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 0, bufferHeight: 1920))
        XCTAssertEqual(tracker.consecutiveCount, 0)
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 70000, bufferHeight: 1920))
        XCTAssertEqual(tracker.consecutiveCount, 0)

        // Explicit reset (as called on matching frames) clears state.
        XCTAssertNil(tracker.recordMismatch(bufferWidth: 1856, bufferHeight: 2960))
        tracker.reset()
        XCTAssertEqual(tracker.consecutiveCount, 0)
    }
}
