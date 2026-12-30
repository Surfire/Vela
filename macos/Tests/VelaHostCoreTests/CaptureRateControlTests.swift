import Foundation
import XCTest
@testable import VelaHostCore

final class CaptureRateControlTests: XCTestCase {

    func testLanAtOrAbove25MbpsRemainsZeroTaxTransparentDuringBursts() {
        var governor = AdaptiveEncoderRateGovernor()
        var nowNs: UInt64 = 1_000_000_000

        // Simulate a 65 Mbps burst (30 frames * ~135 KB in 500ms) while ABR targets 25 Mbps LAN.
        for _ in 0..<30 {
            let d = governor.recordEncodedFrame(
                byteCount: 135_000,
                nowNs: nowNs,
                targetBitrateKbps: 25_000,
                targetFps: 60
            )
            XCTAssertEqual(d.effectiveBitrateKbps, 25_000)
            XCTAssertEqual(d.effectiveFps, 60)
            XCTAssertEqual(d.scaleFactor, 1.0, accuracy: 1e-6)
            XCTAssertFalse(d.isGoverning)
            XCTAssertFalse(d.shouldApplyEncoderRate)
            nowNs += 16_666_667
        }
        XCTAssertGreaterThan(governor.actualEncodedKbps(atNowNs: nowNs), 55_000)

        // Same for 45 Mbps / 120fps USB-C high-refresh target.
        let usbDecision = governor.recordEncodedFrame(
            byteCount: 180_000,
            nowNs: nowNs,
            targetBitrateKbps: 45_000,
            targetFps: 120
        )
        XCTAssertEqual(usbDecision.effectiveBitrateKbps, 45_000)
        XCTAssertEqual(usbDecision.effectiveFps, 120)
        XCTAssertEqual(usbDecision.scaleFactor, 1.0, accuracy: 1e-6)
        XCTAssertFalse(usbDecision.isGoverning)
    }

    func testFiveTimesOvershootOn5GIsDampedWithin500msWithoutOscillationOrFreeze() {
        var governor = AdaptiveEncoderRateGovernor()
        let startNs: UInt64 = 10_000_000_000
        var nowNs = startNs
        let targetKbps: UInt32 = 4_000
        let targetFps = 60

        // 22,000 kbps at 60fps = 45,833 bytes/frame -> 1,375,000 bytes over 500ms.
        var lastDecision = governor.onTargetChanged(
            targetBitrateKbps: targetKbps,
            targetFps: targetFps,
            nowNs: nowNs
        )
        var minScaleWithin500ms = 1.0
        var prevScale = 1.0

        for _ in 0..<30 {
            lastDecision = governor.recordEncodedFrame(
                byteCount: 45_833,
                nowNs: nowNs,
                targetBitrateKbps: targetKbps,
                targetFps: targetFps
            )
            // Monotonic damping during continuous overshoot (never oscillates upward while overshooting).
            XCTAssertLessThanOrEqual(lastDecision.scaleFactor, prevScale + 1e-9)
            XCTAssertGreaterThanOrEqual(lastDecision.effectiveFps, AdaptiveEncoderRateGovernor.minGovernedFps)
            prevScale = lastDecision.scaleFactor
            minScaleWithin500ms = min(minScaleWithin500ms, lastDecision.scaleFactor)
            nowNs += 16_666_667
        }

        XCTAssertTrue(lastDecision.isGoverning)
        XCTAssertGreaterThan(lastDecision.actualEncodedKbps, 20_000)
        XCTAssertEqual(minScaleWithin500ms, AdaptiveEncoderRateGovernor.minScaleFactor, accuracy: 0.01)
        XCTAssertEqual(lastDecision.effectiveBitrateKbps, 3_000)
        XCTAssertEqual(lastDecision.effectiveFps, targetFps, "Thin VBV clamp must never secretly slash ABR target FPS")

        // Continuous transition (no artificial idle gap): VT obeys and outputs ~4,000 kbps
        // (16,667 bytes/frame at 30fps). After 500ms the burst frames roll out of the window
        // and actual rate settles right at ~4,000 kbps (ratio = 1.0, inside the 0.95..1.45 deadband).
        for _ in 0..<18 {
            lastDecision = governor.recordEncodedFrame(
                byteCount: 16_667,
                nowNs: nowNs,
                targetBitrateKbps: targetKbps,
                targetFps: targetFps
            )
            nowNs += 33_333_333
        }
        let steadyScale = lastDecision.scaleFactor
        XCTAssertEqual(steadyScale, AdaptiveEncoderRateGovernor.minScaleFactor, accuracy: 0.01, "Governor should hold steady at 0.75x while actual output is inside deadband")
        for _ in 0..<10 {
            let d = governor.recordEncodedFrame(
                byteCount: 16_667,
                nowNs: nowNs,
                targetBitrateKbps: targetKbps,
                targetFps: targetFps
            )
            XCTAssertEqual(d.scaleFactor, steadyScale, accuracy: 1e-6, "Deadband must prevent oscillation")
            nowNs += 33_333_333
        }

        // Once VT output drops below 0.95x target (e.g. 2,800 kbps -> 11,667 B at 30fps),
        // governor must smoothly relax back to 1.0x target without jumping in a single step.
        var sawIntermediateScale = false
        for _ in 0..<50 {
            lastDecision = governor.recordEncodedFrame(
                byteCount: 11_667,
                nowNs: nowNs,
                targetBitrateKbps: targetKbps,
                targetFps: targetFps
            )
            if lastDecision.scaleFactor > steadyScale + 0.01 && lastDecision.scaleFactor < 0.99 {
                sawIntermediateScale = true
            }
            nowNs += 33_333_333
        }
        XCTAssertTrue(sawIntermediateScale, "Relaxation back to 1.0x should be smooth, not a cliff jump")
        XCTAssertEqual(lastDecision.scaleFactor, 1.0, accuracy: 1e-6)
        XCTAssertEqual(lastDecision.effectiveBitrateKbps, targetKbps)
        XCTAssertEqual(lastDecision.effectiveFps, targetFps)
        XCTAssertFalse(lastDecision.isGoverning)
    }

    func testLowTargetBitrateAndFpsFloorAndImmediateLanRelease() {
        var governor = AdaptiveEncoderRateGovernor()
        var nowNs: UInt64 = 5_000_000_000

        // Target 2,000 kbps @ 20fps while VT blasts 20,000 kbps.
        var lastDecision = governor.onTargetChanged(targetBitrateKbps: 2_000, targetFps: 20, nowNs: nowNs)
        for _ in 0..<20 {
            lastDecision = governor.recordEncodedFrame(
                byteCount: 125_000,
                nowNs: nowNs,
                targetBitrateKbps: 2_000,
                targetFps: 20
            )
            XCTAssertGreaterThanOrEqual(lastDecision.effectiveFps, 15, "Must never starve below 15fps")
            nowNs += 33_333_333
        }

        // Floor is 0.75 * 2000 = 1500 kbps (preserving target FPS = 20 without slashing to 15),
        // and DataRateLimits honors sub-2Mbps effective bitrate.
        XCTAssertEqual(lastDecision.effectiveBitrateKbps, 1_500)
        XCTAssertEqual(lastDecision.effectiveFps, 20)
        let sub2MLimits = CapturePipeline.dataRateLimits(forEffectiveBitrateKbps: lastDecision.effectiveBitrateKbps)
        let standard2MLimits = CapturePipeline.dataRateLimits(forBitrateKbps: 2_000)
        XCTAssertLessThan(sub2MLimits[0].intValue, standard2MLimits[0].intValue)

        // Switching back to >=25 Mbps LAN immediately releases governor back to 1.0x transparent.
        let lanRelease = governor.recordEncodedFrame(
            byteCount: 100_000,
            nowNs: nowNs,
            targetBitrateKbps: 30_000,
            targetFps: 60
        )
        XCTAssertEqual(lanRelease.scaleFactor, 1.0, accuracy: 1e-6)
        XCTAssertEqual(lanRelease.effectiveBitrateKbps, 30_000)
        XCTAssertEqual(lanRelease.effectiveFps, 60)
        XCTAssertFalse(lanRelease.isGoverning)
        XCTAssertTrue(lanRelease.shouldApplyEncoderRate)
    }

    func testSingleNormalKeyframeDoesNotTriggerFalseThrottling() {
        var governor = AdaptiveEncoderRateGovernor()
        let nowNs: UInt64 = 2_000_000_000

        // Single 150 KB IDR at 4,000 kbps target -> 150 KB / 0.5s = 2,400 kbps < 4,000 kbps.
        let d = governor.recordEncodedFrame(
            byteCount: 150_000,
            nowNs: nowNs,
            targetBitrateKbps: 4_000,
            targetFps: 60
        )
        XCTAssertEqual(d.scaleFactor, 1.0, accuracy: 1e-6)
        XCTAssertFalse(d.isGoverning)
        XCTAssertEqual(d.effectiveBitrateKbps, 4_000)
        XCTAssertEqual(d.effectiveFps, 60)
    }

    func testAbrDownwardStepResetsStaleWindowAndAvoidsDoublePenalization() {
        var governor = AdaptiveEncoderRateGovernor()
        var nowNs: UInt64 = 10_000_000_000

        // Reproduce live 05:16:43Z sequence:
        // 1) Stream runs cleanly at 9,098 kbps target with ~6,600 kbps encoded over 500ms.
        _ = governor.onTargetChanged(targetBitrateKbps: 9_098, targetFps: 60, nowNs: nowNs)
        for _ in 0..<30 {
            _ = governor.recordEncodedFrame(
                byteCount: 13_750, // ~6,600 kbps @ 60fps
                nowNs: nowNs,
                targetBitrateKbps: 9_098,
                targetFps: 60
            )
            nowNs += 16_666_667
        }
        XCTAssertEqual(governor.scaleFactor, 1.0, accuracy: 1e-6)

        // 2) ABR steps target sharply down 9,098 -> 2,829 kbps: stale 6,600 kbps frames from the
        //    9 Mbps window MUST be flushed and MUST NOT immediately double-penalize to 0.70x/0.45x!
        let step1 = governor.onTargetChanged(targetBitrateKbps: 2_829, targetFps: 60, nowNs: nowNs)
        XCTAssertEqual(step1.scaleFactor, 1.0, accuracy: 1e-6)
        XCTAssertEqual(step1.effectiveBitrateKbps, 2_829)

        // During the 250ms grace window, 3 in-flight VideoToolbox frames draining at the old rate
        // must not immediately crush `eff` before the new VT bitrate takes effect.
        for _ in 0..<3 {
            nowNs += 16_666_667
            let d = governor.recordEncodedFrame(
                byteCount: 18_000,
                nowNs: nowNs,
                targetBitrateKbps: 2_829,
                targetFps: 60
            )
            XCTAssertEqual(d.scaleFactor, 1.0, accuracy: 1e-6)
            XCTAssertEqual(d.effectiveBitrateKbps, 2_829)
        }

        // 3) ABR steps down again 2,829 -> 2,044 kbps (30fps), and VT obeys at ~2,000 kbps:
        //    effective bitrate MUST hold at 2,044 kbps (never crushed to 920 kbps!).
        nowNs += 150_000_000
        let step2 = governor.onTargetChanged(targetBitrateKbps: 2_044, targetFps: 30, nowNs: nowNs)
        XCTAssertEqual(step2.effectiveBitrateKbps, 2_044)
        for _ in 0..<15 {
            nowNs += 33_333_333
            let d = governor.recordEncodedFrame(
                byteCount: 8_300, // ~2,000 kbps @ 30fps
                nowNs: nowNs,
                targetBitrateKbps: 2_044,
                targetFps: 30
            )
            XCTAssertEqual(d.scaleFactor, 1.0, accuracy: 1e-6)
            XCTAssertEqual(d.effectiveBitrateKbps, 2_044)
            XCTAssertEqual(d.effectiveFps, 30)
        }

        // 4) If VT genuinely ignores the 2,044 kbps target AFTER the grace window (blasting 12 Mbps),
        //    the governor still engages and damps cleanly!
        var overshootDecision = step2
        for _ in 0..<15 {
            nowNs += 33_333_333
            overshootDecision = governor.recordEncodedFrame(
                byteCount: 50_000, // ~12,000 kbps @ 30fps
                nowNs: nowNs,
                targetBitrateKbps: 2_044,
                targetFps: 30
            )
        }
        XCTAssertTrue(overshootDecision.isGoverning)
        XCTAssertLessThan(overshootDecision.effectiveBitrateKbps, 2_044)
    }

    func testStaticIdlePauseDoesNotDisarmGovernorAndIngressBackpressureSkipsNonKeyframes() {
        var governor = AdaptiveEncoderRateGovernor()
        var nowNs: UInt64 = 20_000_000_000
        _ = governor.onTargetChanged(targetBitrateKbps: 2_000, targetFps: 30, nowNs: nowNs)
        // Drive overshoot (3,873 kbps at 2,000 kbps target) so governor engages down to 0.75.
        var last = governor.recordEncodedFrame(byteCount: 242_000, nowNs: nowNs, targetBitrateKbps: 2_000, targetFps: 30)
        for _ in 0..<10 {
            nowNs += 100_000_000
            last = governor.recordEncodedFrame(byteCount: 48_000, nowNs: nowNs, targetBitrateKbps: 2_000, targetFps: 30)
        }
        let engagedScale = last.scaleFactor
        XCTAssertEqual(engagedScale, AdaptiveEncoderRateGovernor.minScaleFactor, accuracy: 0.01)
        XCTAssertEqual(last.effectiveFps, 30, "Thin VBV clamp must preserve ABR 30fps without dropping to 24fps")

        // Ordinary ~1.30x HEVC variance (2,600 kbps on a 2,000 kbps target) must NOT engage
        // a fresh governor (threshold widened to 1.45x to stop 24/30fps engage-release oscillation).
        var steadyGov = AdaptiveEncoderRateGovernor()
        var steadyNow: UInt64 = 30_000_000_000
        _ = steadyGov.onTargetChanged(targetBitrateKbps: 2_000, targetFps: 30, nowNs: steadyNow)
        for _ in 0..<15 {
            steadyNow += 33_333_333
            let d = steadyGov.recordEncodedFrame(byteCount: 10_800, nowNs: steadyNow, targetBitrateKbps: 2_000, targetFps: 30)
            XCTAssertFalse(d.isGoverning, "1.30x HEVC variance must stay inside VBV deadband")
            XCTAssertEqual(d.effectiveFps, 30)
        }

        // Static desktop pause (~200 kbps < 0.35 * eff) must NOT disarm scaleFactor back to 1.0!
        nowNs += 600_000_000
        for _ in 0..<10 {
            nowNs += 150_000_000
            last = governor.recordEncodedFrame(byteCount: 2_500, nowNs: nowNs, targetBitrateKbps: 2_000, targetFps: 30)
        }
        XCTAssertEqual(last.scaleFactor, engagedScale, accuracy: 1e-6, "Static desktop silence must not release rate governor")

        // ABR step-down from 3,556k -> 2,000k while already governing must retain <= 0.85 pre-damping.
        _ = governor.onTargetChanged(targetBitrateKbps: 3_556, targetFps: 60, nowNs: nowNs)
        nowNs += 100_000_000
        let stepDown = governor.onTargetChanged(targetBitrateKbps: 2_000, targetFps: 30, nowNs: nowNs)
        XCTAssertLessThanOrEqual(stepDown.scaleFactor, 0.85 + 1e-6)

        // Pure ingress pacer-backpressure gate: zero tax on LAN (0ms), skips normal frames > 38ms,
        // never skips forced keyframes, and honors 120ms heartbeat ceiling.
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 0, forceKey: false, sinceLastEncodedNs: 16_000_000))
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 38, forceKey: false, sinceLastEncodedNs: 16_000_000))
        XCTAssertTrue(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 45, forceKey: false, sinceLastEncodedNs: 33_000_000))
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 120, forceKey: true, sinceLastEncodedNs: 16_000_000))
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 80, forceKey: false, sinceLastEncodedNs: 120_000_000))

        // FPS-adaptive overload: 30fps tolerates a 60ms single-frame drain at 2 Mbps (threshold=75ms)
        // and enforces a 67ms (>= 15 fps) max skip floor instead of collapsing to 8.3 fps.
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 60, forceKey: false, sinceLastEncodedNs: 33_000_000, targetFps: 30))
        XCTAssertTrue(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 80, forceKey: false, sinceLastEncodedNs: 33_000_000, targetFps: 30))
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 80, forceKey: false, sinceLastEncodedNs: 67_000_000, targetFps: 30))
        XCTAssertTrue(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 45, forceKey: false, sinceLastEncodedNs: 16_000_000, targetFps: 60))
        XCTAssertFalse(CapturePipeline.shouldSkipIngressForPacerBackpressure(queueDelayMs: 45, forceKey: false, sinceLastEncodedNs: 67_000_000, targetFps: 60))
    }
}
