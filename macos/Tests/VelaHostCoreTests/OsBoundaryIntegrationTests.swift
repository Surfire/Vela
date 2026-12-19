import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import XCTest
@testable import VelaHostCore

/// Real macOS OS-boundary integration tests exercising CoreGraphics `CGEvent` field readback,
/// `.privateState` modifier-leak prevention, background serial-queue self-PID AX crash guards,
/// and virtual-display pull/return idempotency without ever posting synthetic events to the live desktop.
final class OsBoundaryIntegrationTests: XCTestCase {

    // MARK: - Safe Real-CGEvent Collector (Zero Desktop Posting)

    private final class RealCGEventCollector: @unchecked Sendable {
        private let lock = NSLock()
        private var captured: [InputAndAXEngine.CapturedCGEvent] = []

        func append(_ item: InputAndAXEngine.CapturedCGEvent) {
            lock.withLock { captured.append(item) }
        }

        func clear() {
            lock.withLock { captured.removeAll() }
        }

        func snapshot() -> [CGEvent] {
            lock.withLock { captured.map(\.event) }
        }

        func events(ofType type: CGEventType) -> [CGEvent] {
            snapshot().filter { $0.type == type }
        }
    }

    private func makeTestEngine(collector: RealCGEventCollector) -> InputAndAXEngine {
        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        engine.syntheticCGEventInterceptorForTest = { collector.append($0) }
        return engine
    }

    // MARK: - 1. Discrete Mouse Wheel Real CGEvent Contract (Issues #8 / #10 / #23)

    func testDiscreteMouseWheelRealCGEventVerticalHorizontalAndModifiers() throws {
        let collector = RealCGEventCollector()
        let engine = makeTestEngine(collector: collector)
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        // 1a. Direct builder contract for vertical down (-30px -> -3 lines), up (+10px -> +1 line),
        //     and sub-line macOS wheel ticks (-1px -> -0.1 lines, -3px -> -0.3 lines, -4px -> -0.4 lines,
        //     +4px -> +0.4 lines, -15px -> -1.5 lines) verifying BOTH Chrome non-zero `DeltaAxis1`
        //     (Issue #23) AND exact unamplified `PointDeltaAxis1` / `FixedPtDeltaAxis1` / `NSEvent.scrollingDeltaY`
        //     (Issue #37 — no 3.3x-10x boost on sub-line macOS physical mice).
        let verticalCases: [(dy: Double, expectedLines: Int64, expectedPointDelta: Int64, expectedFixedPt: Double)] = [
            (-30.0, -3, -30, -3.0),
            (-15.0, -1, -15, -1.5),
            (10.0, 1, 10, 1.0),
            (-4.0, -1, -4, -0.4),
            (4.0, 1, 4, 0.4),
            (-3.0, -1, -3, -0.3),
            (-1.0, -1, -1, -0.1),
        ]
        for tc in verticalCases {
            let spec = InputAndAXEngine.scrollEventSpec(
                for: .changed,
                dx: 0,
                dy: tc.dy,
                wasGestureActive: false,
                wasMomentum: false
            )
            XCTAssertFalse(spec.isContinuous)
            XCTAssertEqual(spec.scrollPhase, 0)
            XCTAssertEqual(spec.momentumPhase, 0)

            let ev = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
                source: CGEventSource(stateID: .privateState),
                spec: spec,
                activeFlags: []
            ))
            XCTAssertEqual(ev.type, .scrollWheel)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventMomentumPhase), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis1), tc.expectedLines)
            XCTAssertNotEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis1), 0)
            XCTAssertEqual(
                ev.getIntegerValueField(.scrollWheelEventPointDeltaAxis1),
                tc.expectedPointDelta,
                "PointDeltaAxis1 must match unamplified dy=\(tc.dy)"
            )
            XCTAssertEqual(
                ev.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1),
                tc.expectedFixedPt,
                accuracy: 0.002,
                "FixedPtDeltaAxis1 must preserve exact sub-line magnitude for dy=\(tc.dy)"
            )
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis2), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventScrollCount), 0)
            XCTAssertEqual(ev.flags, [])

            let ns = try XCTUnwrap(NSEvent(cgEvent: ev))
            XCTAssertFalse(ns.hasPreciseScrollingDeltas)
            XCTAssertEqual(Double(ns.scrollingDeltaY), tc.expectedFixedPt, accuracy: 0.002)
            XCTAssertEqual(Double(ns.deltaY), tc.expectedFixedPt, accuracy: 0.002)
        }

        // 1b. Horizontal discrete wheel (-20px -> -2 lines, +30px -> +3 lines, +2px -> +0.2 sub-line on axis 2).
        let horizontalCases: [(dx: Double, expectedLines: Int64, expectedPointDelta: Int64, expectedFixedPt: Double)] = [
            (-20.0, -2, -20, -2.0),
            (30.0, 3, 30, 3.0),
            (2.0, 1, 2, 0.2),
        ]
        for tc in horizontalCases {
            let spec = InputAndAXEngine.scrollEventSpec(
                for: .changed,
                dx: tc.dx,
                dy: 0,
                wasGestureActive: false,
                wasMomentum: false
            )
            let ev = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
                source: CGEventSource(stateID: .privateState),
                spec: spec,
                activeFlags: []
            ))
            XCTAssertEqual(ev.type, .scrollWheel)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventMomentumPhase), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis1), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis2), tc.expectedLines)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventPointDeltaAxis2), tc.expectedPointDelta)
            XCTAssertEqual(ev.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2), tc.expectedFixedPt, accuracy: 0.002)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventScrollCount), 0)
            XCTAssertEqual(ev.flags, [])
            let ns = try XCTUnwrap(NSEvent(cgEvent: ev))
            XCTAssertFalse(ns.hasPreciseScrollingDeltas)
            XCTAssertEqual(Double(ns.scrollingDeltaX), tc.expectedFixedPt, accuracy: 0.002)
        }

        // 1c. Simultaneous vertical + horizontal discrete wheel populates BOTH axes without amplification.
        let diagSpec = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 2,
            dy: -3,
            wasGestureActive: false,
            wasMomentum: false
        )
        let diagEv = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
            source: CGEventSource(stateID: .privateState),
            spec: diagSpec,
            activeFlags: []
        ))
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventDeltaAxis1), -1)
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -3)
        XCTAssertEqual(diagEv.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1), -0.3, accuracy: 0.002)
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventDeltaAxis2), 1)
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventPointDeltaAxis2), 2)
        XCTAssertEqual(diagEv.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2), 0.2, accuracy: 0.002)
        XCTAssertEqual(diagEv.getIntegerValueField(.scrollWheelEventScrollCount), 0)

        // 1d. Zero-delta orphan discrete scroll emits no CGEvent.
        let zeroSpec = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0,
            dy: 0,
            wasGestureActive: false,
            wasMomentum: false
        )
        XCTAssertNil(InputAndAXEngine.buildScrollCGEvent(source: nil, spec: zeroSpec, activeFlags: []))

        // 1e. End-to-end `handleScroll` discrete wheel path with and without explicit remote modifiers.
        collector.clear()
        engine.handleScroll(xNorm: 0.5, yNorm: 0.5, dx: 0, dy: 0, phase: .changed, displayBounds: bounds)
        XCTAssertTrue(collector.events(ofType: .scrollWheel).isEmpty)

        collector.clear()
        engine.handleScroll(xNorm: 0.5, yNorm: 0.5, dx: 0, dy: -30, phase: .changed, displayBounds: bounds)
        let plainScrolls = collector.events(ofType: .scrollWheel)
        XCTAssertEqual(plainScrolls.count, 1)
        let plainEv = try XCTUnwrap(plainScrolls.first)
        XCTAssertEqual(plainEv.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(plainEv.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(plainEv.getIntegerValueField(.scrollWheelEventMomentumPhase), 0)
        XCTAssertEqual(plainEv.getIntegerValueField(.scrollWheelEventDeltaAxis1), -3)
        XCTAssertLessThan(plainEv.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), 0)
        XCTAssertEqual(plainEv.flags, [])
        XCTAssertTrue(collector.snapshot().allSatisfy { $0.flags == [] })

        // Hold remote Command (55) -> discrete scroll carries ONLY `.maskCommand`.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 55, modifiers: 0x08, down: true))
        engine.handleScroll(xNorm: 0.5, yNorm: 0.5, dx: -20, dy: 20, phase: .changed, displayBounds: bounds)
        let cmdScroll = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
        XCTAssertEqual(cmdScroll.flags, [.maskCommand])
        XCTAssertEqual(cmdScroll.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(cmdScroll.getIntegerValueField(.scrollWheelEventDeltaAxis1), 2)
        XCTAssertEqual(cmdScroll.getIntegerValueField(.scrollWheelEventDeltaAxis2), -2)
        XCTAssertGreaterThan(cmdScroll.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), 0)
        XCTAssertLessThan(cmdScroll.getIntegerValueField(.scrollWheelEventPointDeltaAxis2), 0)

        // Release remote Command -> next discrete scroll returns to `flags == []`.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 55, modifiers: 0x00, down: false))
        engine.handleScroll(xNorm: 0.5, yNorm: 0.5, dx: 0, dy: -10, phase: .changed, displayBounds: bounds)
        let afterReleaseScroll = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
        XCTAssertEqual(afterReleaseScroll.flags, [])
        XCTAssertEqual(afterReleaseScroll.getIntegerValueField(.scrollWheelEventDeltaAxis1), -1)
    }

    func testViewerToHostScrollRoundTripPreserves1To1SensitivityAcrossMouseAndSmoothScroll() throws {
        // Issue #37 end-to-end macOS Viewer -> macOS Host regression test:
        // Verifies that (A) standard macOS physical mice emitting sub-line ticks (`-0.1`, `-0.3`)
        // round-trip 1:1 without 3.3x-10x amplification while still keeping non-zero `DeltaAxis1`
        // for Chrome/Electron, AND (B) phaseless high-precision smooth-scroll mice/utilities
        // (`hasPreciseScrollingDeltas == true, phase == []`, e.g. Mos / LinearMouse / Mac Mouse Fix)
        // stay on the continuous `.pixel` channel and cleanly close when switching back to discrete.
        let collector = RealCGEventCollector()
        let engine = makeTestEngine(collector: collector)
        let normalizer = VelaViewerScrollNormalizer()
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        func replay(_ packets: [VelaViewerScrollPacket]) {
            for pkt in packets {
                let phase = VelaScrollPhase.fromFastInputFlag(pkt.phaseFlag)
                engine.handleScroll(
                    xNorm: Double(pkt.xNorm),
                    yNorm: Double(pkt.yNorm),
                    dx: Double(pkt.dx),
                    dy: Double(pkt.dy),
                    phase: phase,
                    displayBounds: bounds
                )
            }
        }

        // (A) Physical discrete mouse wheel (`hasPreciseScrollingDeltas == false`): slow & medium ticks.
        let discreteInputLines: [Double] = [-0.1, -0.3, -1.0, -1.5]
        for localLineDelta in discreteInputLines {
            collector.clear()
            let norm = normalizer.normalize(
                xNorm: 0.5,
                yNorm: 0.5,
                scrollingDeltaX: 0,
                scrollingDeltaY: localLineDelta,
                hasPreciseScrollingDeltas: false,
                phase: .none,
                momentumPhase: .none
            )
            XCTAssertEqual(norm.packets.count, 1)
            XCTAssertFalse(norm.shouldScheduleSyntheticEndTimer)
            replay(norm.packets)

            let ev = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
            XCTAssertNotEqual(ev.getIntegerValueField(.scrollWheelEventDeltaAxis1), 0)
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventScrollCount), 0)
            let ns = try XCTUnwrap(NSEvent(cgEvent: ev))
            XCTAssertFalse(ns.hasPreciseScrollingDeltas)
            XCTAssertEqual(Double(ns.scrollingDeltaY), localLineDelta, accuracy: 0.002)
            XCTAssertEqual(Double(ns.deltaY), localLineDelta, accuracy: 0.002)
        }

        // (B) Phaseless precise smooth-scroll stream (`hasPreciseScrollingDeltas == true, phase == []`):
        //     5 micro-steps (`-1, -2, -3, -2, -1` px) must stay continuous `.pixel` (`isContinuous == 1`),
        //     summing to `-9` px instead of exploding into `-5` full lines (`-50` px / `-200` px Chrome).
        collector.clear()
        let smoothPixels: [Double] = [-1, -2, -3, -2, -1]
        for px in smoothPixels {
            let norm = normalizer.normalize(
                xNorm: 0.5,
                yNorm: 0.5,
                scrollingDeltaX: 0,
                scrollingDeltaY: px,
                hasPreciseScrollingDeltas: true,
                phase: .none,
                momentumPhase: .none
            )
            XCTAssertEqual(norm.packets.count, 1)
            XCTAssertTrue(norm.shouldScheduleSyntheticEndTimer)
            replay(norm.packets)
        }
        XCTAssertTrue(normalizer.isSyntheticPreciseGestureActive)
        let smoothEvents = collector.events(ofType: .scrollWheel)
        XCTAssertEqual(smoothEvents.count, 5)
        XCTAssertEqual(smoothEvents[0].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.began.rawValue))
        for (idx, ev) in smoothEvents.enumerated() {
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventIsContinuous), 1, "index \(idx)")
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), Int64(smoothPixels[idx]), "index \(idx)")
            let ns = try XCTUnwrap(NSEvent(cgEvent: ev))
            XCTAssertTrue(ns.hasPreciseScrollingDeltas, "index \(idx)")
            XCTAssertEqual(Double(ns.scrollingDeltaY), smoothPixels[idx], accuracy: 0.001, "index \(idx)")
        }

        // (C) Immediate discrete mouse wheel before the 120ms idle timer expires MUST first emit a
        //     closing `.ended` packet so the host resets `isScrollGestureActive` before processing discrete.
        collector.clear()
        let switchToDiscrete = normalizer.normalize(
            xNorm: 0.5,
            yNorm: 0.5,
            scrollingDeltaX: 0,
            scrollingDeltaY: -0.2,
            hasPreciseScrollingDeltas: false,
            phase: .none,
            momentumPhase: .none
        )
        XCTAssertFalse(normalizer.isSyntheticPreciseGestureActive)
        XCTAssertTrue(switchToDiscrete.shouldCancelSyntheticEndTimer)
        XCTAssertEqual(switchToDiscrete.packets.count, 2)
        XCTAssertEqual(switchToDiscrete.packets[0].phaseFlag, 2) // synthetic .ended
        XCTAssertEqual(switchToDiscrete.packets[1].phaseFlag, 0) // discrete .changed
        replay(switchToDiscrete.packets)

        let postSwitch = collector.events(ofType: .scrollWheel)
        XCTAssertEqual(postSwitch.count, 2)
        XCTAssertEqual(postSwitch[0].getIntegerValueField(.scrollWheelEventIsContinuous), 1)
        XCTAssertEqual(postSwitch[0].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.ended.rawValue))
        XCTAssertEqual(postSwitch[1].getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(postSwitch[1].getIntegerValueField(.scrollWheelEventDeltaAxis1), -1)
        XCTAssertEqual(postSwitch[1].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -2)
        XCTAssertEqual(postSwitch[1].getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1), -0.2, accuracy: 0.002)

        // (D) Idle timer closure cleanly emits `.ended` and clears state; subsequent calls return nil.
        let reopen = normalizer.normalize(
            xNorm: 0.4,
            yNorm: 0.6,
            scrollingDeltaX: 0,
            scrollingDeltaY: -2,
            hasPreciseScrollingDeltas: true,
            phase: .none,
            momentumPhase: .none
        )
        replay(reopen.packets)
        let closing = try XCTUnwrap(normalizer.finishSyntheticGestureIfActive())
        XCTAssertEqual(closing.phaseFlag, 2)
        XCTAssertEqual(closing.xNorm, 0.4, accuracy: 0.001)
        XCTAssertEqual(closing.yNorm, 0.6, accuracy: 0.001)
        XCTAssertNil(normalizer.finishSyntheticGestureIfActive())
        collector.clear()
        replay([closing])
        let endEv = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
        XCTAssertEqual(endEv.getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.ended.rawValue))
    }

    // MARK: - 2. Continuous Trackpad Scroll Real CGEvent Contract

    func testContinuousTrackpadScrollRealCGEventPhaseLifecycleAndReset() throws {
        let collector = RealCGEventCollector()
        let engine = makeTestEngine(collector: collector)
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        // Full continuous gesture sequence: began -> changed (2D) -> ended -> momentum(begin) -> momentum(continuous) -> ended(momentumEnd)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -6, phase: .began, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 8, dy: -14, phase: .changed, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: -5, dy: 9, phase: .changed, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: 0, phase: .ended, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -12, phase: .momentum, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -6, phase: .momentum, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: 0, phase: .ended, displayBounds: bounds)

        let scrolls = collector.events(ofType: .scrollWheel)
        XCTAssertEqual(scrolls.count, 7)

        // All 7 trackpad lifecycle events must be continuous (`isContinuous == 1`) with clean flags.
        for (idx, ev) in scrolls.enumerated() {
            XCTAssertEqual(ev.type, .scrollWheel, "index \(idx)")
            XCTAssertEqual(ev.getIntegerValueField(.scrollWheelEventIsContinuous), 1, "index \(idx)")
            XCTAssertEqual(ev.flags, [], "index \(idx)")
        }

        // 0: began
        XCTAssertEqual(scrolls[0].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.began.rawValue))
        XCTAssertEqual(scrolls[0].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.none.rawValue))
        XCTAssertEqual(scrolls[0].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -6)

        // 1: changed (vertical + horizontal pixel deltas preserved)
        XCTAssertEqual(scrolls[1].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.changed.rawValue))
        XCTAssertEqual(scrolls[1].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.none.rawValue))
        XCTAssertEqual(scrolls[1].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -14)
        XCTAssertEqual(scrolls[1].getIntegerValueField(.scrollWheelEventPointDeltaAxis2), 8)

        // 2: changed (opposite direction pixel deltas preserved)
        XCTAssertEqual(scrolls[2].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.changed.rawValue))
        XCTAssertEqual(scrolls[2].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.none.rawValue))
        XCTAssertEqual(scrolls[2].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), 9)
        XCTAssertEqual(scrolls[2].getIntegerValueField(.scrollWheelEventPointDeltaAxis2), -5)

        // 3: finger lift ended
        XCTAssertEqual(scrolls[3].getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.ended.rawValue))
        XCTAssertEqual(scrolls[3].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.none.rawValue))

        // 4: momentum begin
        XCTAssertEqual(scrolls[4].getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(scrolls[4].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.begin.rawValue))
        XCTAssertEqual(scrolls[4].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -12)

        // 5: momentum continuous
        XCTAssertEqual(scrolls[5].getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(scrolls[5].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.continuous.rawValue))
        XCTAssertEqual(scrolls[5].getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -6)

        // 6: momentum end
        XCTAssertEqual(scrolls[6].getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(scrolls[6].getIntegerValueField(.scrollWheelEventMomentumPhase), Int64(CGMomentumScrollPhase.end.rawValue))

        // After momentum ends, a subsequent orphan `.changed` must drop back to discrete `.line` wheel.
        collector.clear()
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -20, phase: .changed, displayBounds: bounds)
        let postGesture = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
        XCTAssertEqual(postGesture.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(postGesture.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(postGesture.getIntegerValueField(.scrollWheelEventMomentumPhase), 0)
        XCTAssertEqual(postGesture.getIntegerValueField(.scrollWheelEventDeltaAxis1), -2)
        XCTAssertNotEqual(postGesture.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), 0)

        // Mid-gesture disconnect (`resetPressedButtons()`) clears gesture state cleanly so the next
        // orphan `.changed` is discrete rather than stuck in `.changed` trackpad phase.
        collector.clear()
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -4, phase: .began, displayBounds: bounds)
        engine.resetPressedButtons()
        collector.clear()
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -10, phase: .changed, displayBounds: bounds)
        let afterReset = try XCTUnwrap(collector.events(ofType: .scrollWheel).first)
        XCTAssertEqual(afterReset.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(afterReset.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(afterReset.getIntegerValueField(.scrollWheelEventDeltaAxis1), -1)
    }

    // MARK: - 3. Zero Stuck Modifier Leakage on Mouse/Scroll/Drag CGEvents (Issue #18)

    func testZeroStuckModifierLeakageOnMouseScrollAndDragCGEvents() throws {
        let collector = RealCGEventCollector()
        let engine = makeTestEngine(collector: collector)
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        // Phase A: Execute one-shot Control & Command shortcuts plus pinchZoom on the engine's
        // `.privateState` CGEventSource; confirm each flushes an empty `.flagsChanged` CGEvent.
        XCTAssertTrue(engine.handleKey(macKeycode: 8, modifiers: 0x02, down: true))  // Ctrl+C down
        XCTAssertTrue(engine.handleKey(macKeycode: 8, modifiers: 0x02, down: false)) // Ctrl+C up
        XCTAssertTrue(engine.handleKey(macKeycode: 9, modifiers: 0x08, down: true))  // Cmd+V down
        XCTAssertTrue(engine.handleKey(macKeycode: 9, modifiers: 0x08, down: false)) // Cmd+V up
        engine.pinchZoom(scaleDelta: 0.25, xNorm: 0.5, yNorm: 0.5, displayBounds: bounds)

        let shortcutFlagsChanges = collector.events(ofType: .flagsChanged)
        XCTAssertEqual(shortcutFlagsChanges.count, 3)
        XCTAssertTrue(shortcutFlagsChanges.allSatisfy { $0.flags == [] })

        // Phase B: With zero remote modifiers held, verify mouse move, left/right click,
        // left/right drag, and discrete/continuous scroll ALL explicitly stamp `flags == []`.
        collector.clear()
        engine.movePointerAbsolute(xNorm: 0.25, yNorm: 0.30, displayBounds: bounds)
        engine.movePointerDelta(dx: 14, dy: -9, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.30, yNorm: 0.35, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        engine.movePointerAbsolute(xNorm: 0.45, yNorm: 0.45, displayBounds: bounds)
        engine.movePointerDelta(dx: 12, dy: 6, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.45, yNorm: 0.45, button: .left, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.55, yNorm: 0.55, button: .right, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        engine.movePointerDelta(dx: -8, dy: 5, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.55, yNorm: 0.55, button: .right, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        engine.handleScroll(xNorm: 0.55, yNorm: 0.55, dx: 0, dy: -20, phase: .changed, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.55, yNorm: 0.55, dx: 0, dy: -8, phase: .began, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.55, yNorm: 0.55, dx: 0, dy: 0, phase: .ended, displayBounds: bounds)

        let baselineEvents = collector.snapshot()
        let baselineTypes = Set(baselineEvents.map(\.type))
        XCTAssertTrue(baselineTypes.contains(.mouseMoved))
        XCTAssertTrue(baselineTypes.contains(.leftMouseDown))
        XCTAssertTrue(baselineTypes.contains(.leftMouseDragged))
        XCTAssertTrue(baselineTypes.contains(.leftMouseUp))
        XCTAssertTrue(baselineTypes.contains(.rightMouseDown))
        XCTAssertTrue(baselineTypes.contains(.rightMouseDragged))
        XCTAssertTrue(baselineTypes.contains(.rightMouseUp))
        XCTAssertTrue(baselineTypes.contains(.scrollWheel))
        XCTAssertTrue(
            baselineEvents.allSatisfy { $0.flags == [] && $0.flags.rawValue == 0 },
            "No baseline mouse/drag/scroll CGEvent may inherit stale modifiers; got \(baselineEvents.map { ($0.type.rawValue, $0.flags.rawValue) })"
        )

        // Phase C: Explicitly hold remote Control (59) -> ONLY `.maskControl` appears on move/click/drag/scroll.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 59, modifiers: 0x02, down: true))
        engine.movePointerAbsolute(xNorm: 0.2, yNorm: 0.2, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.2, yNorm: 0.2, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        engine.movePointerDelta(dx: 10, dy: 10, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.2, yNorm: 0.2, button: .left, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.3, yNorm: 0.3, button: .right, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.3, yNorm: 0.3, button: .right, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        engine.handleScroll(xNorm: 0.3, yNorm: 0.3, dx: 0, dy: -10, phase: .changed, displayBounds: bounds)

        let ctrlEvents = collector.snapshot()
        XCTAssertTrue(ctrlEvents.contains { $0.type == .flagsChanged && $0.flags == [.maskControl] })
        XCTAssertTrue(ctrlEvents.contains { $0.type == .mouseMoved })
        XCTAssertTrue(ctrlEvents.contains { $0.type == .leftMouseDown })
        XCTAssertTrue(ctrlEvents.contains { $0.type == .leftMouseDragged })
        XCTAssertTrue(ctrlEvents.contains { $0.type == .rightMouseDown })
        XCTAssertTrue(ctrlEvents.contains { $0.type == .scrollWheel })
        XCTAssertTrue(
            ctrlEvents.allSatisfy { $0.flags == [.maskControl] },
            "All events while Control is held must carry exclusively .maskControl"
        )

        // Add remote Command (55) while Control is still held -> `[.maskControl, .maskCommand]`.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 55, modifiers: 0x0A, down: true))
        engine.movePointerDelta(dx: 5, dy: 5, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.3, yNorm: 0.3, dx: 0, dy: -10, phase: .changed, displayBounds: bounds)
        let chordEvents = collector.snapshot()
        XCTAssertTrue(chordEvents.contains { $0.type == .scrollWheel })
        XCTAssertTrue(chordEvents.allSatisfy { $0.flags == [.maskControl, .maskCommand] })

        // Release Control (59) while keeping Command (55) held -> ONLY `.maskCommand`.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 59, modifiers: 0x08, down: false))
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.4, yNorm: 0.4, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        engine.movePointerDelta(dx: 12, dy: 4, displayBounds: bounds)
        engine.handleScroll(xNorm: 0.4, yNorm: 0.4, dx: 0, dy: -10, phase: .changed, displayBounds: bounds)
        let cmdOnlyEvents = collector.snapshot()
        XCTAssertTrue(cmdOnlyEvents.contains { $0.type == .leftMouseDown })
        XCTAssertTrue(cmdOnlyEvents.contains { $0.type == .leftMouseDragged })
        XCTAssertTrue(cmdOnlyEvents.contains { $0.type == .scrollWheel })
        XCTAssertTrue(cmdOnlyEvents.allSatisfy { $0.flags == [.maskCommand] })

        // Phase D: Simulate disconnect mid-Cmd+A+LeftDrag via `resetPressedButtons()`:
        // Must recreate the `.privateState` CGEventSource, release non-modifier key before modifier
        // key with empty flags, flush `.flagsChanged(0, [])`, release `.leftMouseUp`, and leave all
        // subsequent mouse/drag/scroll CGEvents with `flags == []`.
        XCTAssertTrue(engine.handleKey(macKeycode: 0, modifiers: 0x08, down: true))
        collector.clear()
        let genBefore = engine.syntheticEventSourceGenerationForTest
        engine.resetPressedButtons()
        XCTAssertEqual(engine.syntheticEventSourceGenerationForTest, genBefore + 1)

        let resetEvents = collector.snapshot()
        let keyUpAIndex = resetEvents.firstIndex {
            $0.type == .keyUp && $0.getIntegerValueField(.keyboardEventKeycode) == 0 && $0.flags == []
        }
        let modCmdReleaseIndex = resetEvents.firstIndex {
            ($0.type == .flagsChanged || $0.type == .keyUp)
                && $0.getIntegerValueField(.keyboardEventKeycode) == 55
                && $0.flags == []
        }
        let flushFlagsIndex = resetEvents.firstIndex {
            $0.type == .flagsChanged && $0.getIntegerValueField(.keyboardEventKeycode) == 0 && $0.flags == []
        }
        let leftUpIndex = resetEvents.firstIndex {
            $0.type == .leftMouseUp && $0.flags == []
        }
        XCTAssertNotNil(keyUpAIndex, "Expected clean keyUp for held non-modifier keycode 0")
        XCTAssertNotNil(modCmdReleaseIndex, "Expected clean modifier release for held Command keycode 55")
        XCTAssertNotNil(flushFlagsIndex, "Expected unconditional empty .flagsChanged flush")
        XCTAssertNotNil(leftUpIndex, "Expected clean .leftMouseUp release")
        if let aIdx = keyUpAIndex, let cmdIdx = modCmdReleaseIndex {
            XCTAssertLessThan(aIdx, cmdIdx, "Non-modifier keys must be released before modifier keys")
        }
        XCTAssertTrue(
            resetEvents.allSatisfy { $0.flags == [] && $0.flags.rawValue == 0 },
            "Every reset CGEvent must carry empty flags; got \(resetEvents.map { ($0.type.rawValue, $0.flags.rawValue) })"
        )

        collector.clear()
        engine.movePointerAbsolute(xNorm: 0.6, yNorm: 0.6, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.6, yNorm: 0.6, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        engine.movePointerDelta(dx: 6, dy: 6, displayBounds: bounds)
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.6, yNorm: 0.6, button: .left, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.6, yNorm: 0.6, button: .right, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.6, yNorm: 0.6, button: .right, down: false, useCurrentPos: true, displayBounds: bounds),
            .handled
        )
        engine.handleScroll(xNorm: 0.6, yNorm: 0.6, dx: 0, dy: -20, phase: .changed, displayBounds: bounds)

        let postResetEvents = collector.snapshot()
        XCTAssertTrue(postResetEvents.contains { $0.type == .mouseMoved })
        XCTAssertTrue(postResetEvents.contains { $0.type == .leftMouseDown })
        XCTAssertTrue(postResetEvents.contains { $0.type == .leftMouseDragged })
        XCTAssertTrue(postResetEvents.contains { $0.type == .rightMouseDown })
        XCTAssertTrue(postResetEvents.contains { $0.type == .scrollWheel })
        XCTAssertTrue(
            postResetEvents.allSatisfy { $0.flags == [] && $0.flags.rawValue == 0 },
            "Post-reset mouse/drag/scroll CGEvents leaked stale modifiers: \(postResetEvents.map { ($0.type.rawValue, $0.flags.rawValue) })"
        )

        // Phase E: Direct `.privateState` CGEventSource verification that explicit `activeFlags: []`
        // prevents modifier bleed even immediately after a modified event constructed from the same source.
        let sharedPrivateSource = CGEventSource(stateID: .privateState)
        let modifiedKey = try XCTUnwrap(CGEvent(keyboardEventSource: sharedPrivateSource, virtualKey: 59, keyDown: true))
        modifiedKey.flags = [.maskControl, .maskCommand]
        let cleanScroll = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
            source: sharedPrivateSource,
            spec: InputAndAXEngine.scrollEventSpec(for: .changed, dx: 0, dy: -10, wasGestureActive: false, wasMomentum: false),
            activeFlags: []
        ))
        XCTAssertEqual(cleanScroll.flags, [])
    }

    // MARK: - 4. Background Queue Self-PID AX Crash Guard (Issue #31 / macOS 27)

    func testBackgroundQueueSelfPidAXCrashGuardAndWindowShortCircuit() {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let otherPid = selfPid + 211
        let selfWid: UInt32 = 880_001
        let otherWid: UInt32 = 880_002
        let selfFrame = CGRect(x: 120, y: 120, width: 1000, height: 700)
        let otherFrame = CGRect(x: 200, y: 200, width: 900, height: 640)
        let virtualBounds = CGRect(x: 42_000, y: 42_000, width: 528, height: 1120)

        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        engine.windowInfoSnapshotProviderForTest = { wid in
            if wid == selfWid {
                return (pid: selfPid, frame: selfFrame)
            }
            return nil
        }

        let bgAxQueue = DispatchQueue(label: "test.vela.ax.serial")
        let bgDone = expectation(description: "Self-PID AX guards and window paths short-circuit on test.vela.ax.serial")

        bgAxQueue.async {
            // Explicitly prove we are running off the main thread (macOS 27 HIServices crash boundary).
            XCTAssertFalse(Thread.isMainThread)

            // 1. Static PID, system-wide AX, and managed-window predicates strictly exclude selfPid.
            XCTAssertTrue(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: selfPid))
            XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: otherPid))
            XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: 0))
            XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: -1))
            XCTAssertFalse(InputAndAXEngine.shouldQuerySystemWideAX(frontmostPid: selfPid))
            XCTAssertTrue(InputAndAXEngine.shouldQuerySystemWideAX(frontmostPid: otherPid))

            XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: selfPid, bundleId: "app.vela.host"))
            XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: selfPid, bundleId: ""))
            XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: selfPid, bundleId: "com.apple.Safari"))
            XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.WindowManager"))
            XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.dock"))
            XCTAssertFalse(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.Safari"))

            let mixedWindows = [
                VelaWindowInfo(windowId: selfWid, pid: selfPid, appName: "VelaHost", bundleId: "app.vela.host", title: "Vela", displayIndex: 1, isOnVirtualDisplay: false),
                VelaWindowInfo(windowId: selfWid + 10, pid: selfPid, appName: "UnbundledSelf", bundleId: "com.apple.Safari", title: "Viewer", displayIndex: 1, isOnVirtualDisplay: false),
                VelaWindowInfo(windowId: otherWid, pid: otherPid, appName: "Safari", bundleId: "com.apple.Safari", title: "Docs", displayIndex: 1, isOnVirtualDisplay: false),
                VelaWindowInfo(windowId: otherWid + 1, pid: otherPid + 1, appName: "Dock", bundleId: "com.apple.dock", title: "Dock", displayIndex: 1, isOnVirtualDisplay: false),
            ]
            XCTAssertEqual(InputAndAXEngine.filterManagedWindows(mixedWindows).map(\.windowId), [otherWid])

            // 2. Real CoreFoundation/AXUIElement PID inspection on background queue (zero AppKit dispatch).
            let selfAxApp = AXUIElementCreateApplication(selfPid)
            let otherAxApp = AXUIElementCreateApplication(otherPid)
            XCTAssertTrue(InputAndAXEngine.isSelfProcessAXElement(selfAxApp))
            XCTAssertFalse(InputAndAXEngine.isSelfProcessAXElement(otherAxApp))

            // 3. Window pull / refit / return / restore / raise / AX-setter paths all short-circuit cleanly
            //    for a self-PID window entry without touching AppKit or recording ledger state.
            engine.recordPreConnectPhysicalFrames([
                selfWid: (pid: selfPid, frame: selfFrame),
                otherWid: (pid: otherPid, frame: otherFrame),
            ])
            engine.mergeSessionPhysicalAnchors([
                selfWid: (pid: selfPid, frame: selfFrame),
            ])
            XCTAssertNil(engine.sessionPhysicalAnchorForTest(windowId: selfWid))
            XCTAssertEqual(engine.sessionPhysicalAnchorForTest(windowId: otherWid)?.frame, otherFrame)

            // Pull path (forceRefit == false) and Refit path (forceRefit == true)
            engine.pullWindowOnAxQueue(windowId: selfWid, virtualBounds: virtualBounds, forceRefit: false)
            engine.pullWindowOnAxQueue(windowId: selfWid, virtualBounds: virtualBounds, forceRefit: true)
            XCTAssertTrue(engine.pulledWindowIds().isEmpty)

            // Return & restore paths (both direct selfPid and mismatched pid when liveSnapshot is selfPid)
            engine.returnWindowOnAxQueue(selfWid, virtualBounds: virtualBounds)
            engine.restoreWindowToFrameOnAxQueue(windowId: selfWid, pid: selfPid, targetFrame: selfFrame, virtualBounds: virtualBounds)
            engine.restoreWindowToFrameOnAxQueue(windowId: selfWid, pid: otherPid, targetFrame: selfFrame, virtualBounds: virtualBounds)
            engine.restoreWindowOnAxQueue(windowId: selfWid, pid: selfPid, originalFrame: selfFrame, virtualBounds: virtualBounds)

            // Placement step, Z-order raise, window lookup, and AX position/size setters
            let gen = engine.windowGenerations.nextGeneration(for: selfWid)
            engine.executePullPlacementSteps(windowId: selfWid, pid: selfPid, axWin: selfAxApp, virtualBounds: virtualBounds, generation: gen)
            engine.executePullPlacementSteps(windowId: selfWid, pid: otherPid, axWin: selfAxApp, virtualBounds: virtualBounds, generation: gen)
            engine.bringWindowToFront(pid: selfPid, axWin: selfAxApp)
            engine.bringWindowToFront(pid: otherPid, axWin: selfAxApp)
            XCTAssertNil(engine.findAXWindow(pid: selfPid, windowId: selfWid, nearFrame: selfFrame))
            XCTAssertEqual(engine.setAXPosition(selfAxApp, CGPoint(x: 40, y: 60)), .cannotComplete)
            XCTAssertEqual(engine.setAXSize(selfAxApp, CGSize(width: 800, height: 600)), .cannotComplete)

            // Refit and synchronous returnAll complete safely with zero self-PID AX IPC.
            engine.refitPulledWindows(to: virtualBounds)
            engine.returnAllPulledWindows(virtualBounds: nil, synchronous: true)
            XCTAssertTrue(engine.pulledWindowIds().isEmpty)

            // Even if a self-PID entry were pre-populated into WindowPlacementLedger, refit and
            // returnAll planning strictly exclude selfPid while retaining external windows.
            var ledger = WindowPlacementLedger()
            let primary = CGRect(x: 0, y: 0, width: 1920, height: 1080)
            _ = ledger.beginPull(
                windowId: selfWid,
                pid: selfPid,
                currentFrame: selfFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: [primary],
                primaryDisplayBounds: primary
            )
            _ = ledger.beginPull(
                windowId: otherWid,
                pid: otherPid,
                currentFrame: otherFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: [primary],
                primaryDisplayBounds: primary
            )
            XCTAssertEqual(ledger.pulledWindowIds(excludingPid: selfPid), [otherWid])
            let plannedReturn = ledger.beginReturnAll(
                virtualBounds: virtualBounds,
                physicalDisplayBounds: [primary],
                primaryDisplayBounds: primary,
                onVirtualCandidates: [
                    AutoFollowWindowCandidate(
                        windowId: selfWid,
                        pid: selfPid,
                        appName: "VelaHost",
                        bundleId: "app.vela.host",
                        bounds: CGRect(x: virtualBounds.minX, y: virtualBounds.minY + 34, width: 528, height: 1084),
                        isOnVirtualDisplay: true
                    ),
                ],
                liveSnapshotProvider: { wid in
                    let vFrame = CGRect(x: virtualBounds.minX, y: virtualBounds.minY + 34, width: 528, height: 1084)
                    return wid == selfWid ? (selfPid, vFrame) : (otherPid, vFrame)
                },
                hostPid: selfPid,
                includeInFlightReturns: true
            )
            XCTAssertEqual(plannedReturn.map(\.windowId), [otherWid])

            bgDone.fulfill()
        }

        // Also confirm engine's own internal `app.vela.ax.serial` queue executes off the main thread
        // and short-circuits self-PID window calls cleanly.
        let engineQueueDone = expectation(description: "Engine app.vela.ax.serial short-circuits self-PID safely")
        engine.testEnqueueOnAxQueue {
            XCTAssertFalse(Thread.isMainThread)
            let selfAxApp = AXUIElementCreateApplication(selfPid)
            XCTAssertTrue(InputAndAXEngine.isSelfProcessAXElement(selfAxApp))
            engine.pullWindowOnAxQueue(windowId: selfWid, virtualBounds: virtualBounds, forceRefit: false)
            engine.pullWindowOnAxQueue(windowId: selfWid, virtualBounds: virtualBounds, forceRefit: true)
            engine.returnWindowOnAxQueue(selfWid, virtualBounds: virtualBounds)
            engineQueueDone.fulfill()
        }

        wait(for: [bgDone, engineQueueDone], timeout: 5.0)
    }

    // MARK: - 5. Virtual Display Pull/Return Idempotency & Off-Screen Recovery (Issues #20 / #25)

    func testVirtualDisplayPullReturnIdempotencyAndOffScreenRecovery() {
        let primary = CGRect(x: 0, y: 0, width: 1800, height: 1169)
        let leftNegative = CGRect(x: -1440, y: -240, width: 1440, height: 900)
        let topNegative4K = CGRect(x: -200, y: -1692, width: 3008, height: 1692)
        let virtualBounds = CGRect(x: 1800, y: 1169, width: 528, height: 1120)
        let allPhysicals = [primary, leftNegative, topNegative4K]

        let onVirtualFrame = CGRect(x: 1800, y: 1203, width: 528, height: 1084)
        let wideMinWidthOnVirtual = CGRect(x: 1800, y: 1203, width: 920, height: 1084)
        let leftOrigFrame = CGRect(x: -1360, y: -180, width: 1200, height: 760)
        let topOrigFrame = CGRect(x: 120, y: -1520, width: 1920, height: 1240)

        var ledger = WindowPlacementLedger()
        let genTracker = WindowOperationGenerationTracker()

        // 1. Repeated pull + return cycles (5x) converge idempotently with zero coordinate drift
        //    on both negative-X/Y and negative-Y external monitors.
        let testWindows: [(wid: UInt32, pid: pid_t, origFrame: CGRect, virtFrame: CGRect)] = [
            (50_001, 4100, leftOrigFrame, onVirtualFrame),
            (50_002, 4200, topOrigFrame, wideMinWidthOnVirtual),
        ]

        for cycle in 0..<5 {
            for win in testWindows {
                let gPull = genTracker.nextGeneration(for: win.wid)
                XCTAssertTrue(genTracker.isCurrent(gPull, for: win.wid))

                let firstPull = ledger.beginPull(
                    windowId: win.wid,
                    pid: win.pid,
                    currentFrame: win.origFrame,
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: allPhysicals,
                    primaryDisplayBounds: primary
                )
                XCTAssertEqual(
                    firstPull,
                    .proceed(savedOriginalFrame: win.origFrame, alreadyPulled: false),
                    "Cycle \(cycle) wid=\(win.wid) must record exact physical frame"
                )

                // P(P(W)) == P(W): repeated pull while already on virtual display never overwrites saved anchor.
                let dupPull = ledger.beginPull(
                    windowId: win.wid,
                    pid: win.pid,
                    currentFrame: win.virtFrame,
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: allPhysicals,
                    primaryDisplayBounds: primary
                )
                XCTAssertEqual(
                    dupPull,
                    .proceed(savedOriginalFrame: win.origFrame, alreadyPulled: true),
                    "Cycle \(cycle) wid=\(win.wid) duplicate pull must preserve original physical anchor"
                )

                // Return restores exact original negative-coordinate frame.
                let gReturn = genTracker.nextGeneration(for: win.wid)
                XCTAssertFalse(genTracker.isCurrent(gPull, for: win.wid))
                XCTAssertTrue(genTracker.isCurrent(gReturn, for: win.wid))

                let firstReturn = ledger.beginReturn(
                    windowId: win.wid,
                    liveSnapshot: (win.pid, win.virtFrame),
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: allPhysicals,
                    primaryDisplayBounds: primary
                )
                XCTAssertEqual(
                    firstReturn,
                    .restore(pid: win.pid, targetFrame: win.origFrame, tracked: true),
                    "Cycle \(cycle) wid=\(win.wid) return must target exact original frame"
                )

                // R(R(W)) == R(W): duplicate return while in-flight is a strict no-op.
                let dupReturn = ledger.beginReturn(
                    windowId: win.wid,
                    liveSnapshot: (win.pid, win.virtFrame),
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: allPhysicals,
                    primaryDisplayBounds: primary
                )
                XCTAssertEqual(dupReturn, .noOpAlreadyReturning)

                // Converged return settles idempotently; another return is a no-op.
                ledger.finishReturn(
                    windowId: win.wid,
                    converged: true,
                    observedFrame: win.origFrame,
                    virtualBounds: virtualBounds
                )
                let postConvergedReturn = ledger.beginReturn(
                    windowId: win.wid,
                    liveSnapshot: (win.pid, win.origFrame),
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: allPhysicals,
                    primaryDisplayBounds: primary
                )
                XCTAssertEqual(postConvergedReturn, .noOpAlreadyOnPhysical)
            }
        }

        // 1b. Pull interrupting an in-flight or unconverged return preserves the original physical
        //     anchor verbatim (never capturing intermediate straddle/drift frames).
        let midReturnWid: UInt32 = 50_006
        let straddleDriftFrame = CGRect(x: 420, y: -760, width: 2400, height: 1500)
        _ = ledger.beginPull(
            windowId: midReturnWid,
            pid: 4600,
            currentFrame: topOrigFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(
            ledger.beginReturn(
                windowId: midReturnWid,
                liveSnapshot: (4600, wideMinWidthOnVirtual),
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            .restore(pid: 4600, targetFrame: topOrigFrame, tracked: true)
        )
        // Re-pull while return is still in-flight must reclaim exact `topOrigFrame`.
        XCTAssertEqual(
            ledger.beginPull(
                windowId: midReturnWid,
                pid: 4600,
                currentFrame: straddleDriftFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            .proceed(savedOriginalFrame: topOrigFrame, alreadyPulled: false)
        )
        // Unconverged return followed by pull also preserves `topOrigFrame`.
        _ = ledger.beginReturn(
            windowId: midReturnWid,
            liveSnapshot: (4600, wideMinWidthOnVirtual),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        ledger.finishReturn(
            windowId: midReturnWid,
            converged: false,
            observedFrame: straddleDriftFrame,
            virtualBounds: virtualBounds
        )
        XCTAssertEqual(
            ledger.beginPull(
                windowId: midReturnWid,
                pid: 4600,
                currentFrame: straddleDriftFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            .proceed(savedOriginalFrame: topOrigFrame, alreadyPulled: false)
        )

        // 2. Never records virtual-display bounds as the original frame across every edge case:
        //    (a) Untracked window already sitting on virtualBounds falls back to primary physical display.
        let untrackedWid: UInt32 = 50_003
        let untrackedPull = ledger.beginPull(
            windowId: untrackedWid,
            pid: 4300,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        if case let .proceed(savedFrame, alreadyPulled) = untrackedPull {
            XCTAssertFalse(alreadyPulled)
            XCTAssertFalse(
                InputAndAXEngine.isWindowFrameOnDisplay(savedFrame, displayBounds: virtualBounds),
                "Untracked window on virtual display must NEVER record virtual bounds as original frame"
            )
            XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(savedFrame, displayBounds: primary))
            XCTAssertGreaterThanOrEqual(savedFrame.minY, 38)
        } else {
            XCTFail("Expected .proceed for untracked pull")
        }

        //    (b) Window already sitting on virtualBounds WITH a valid pre-connect physical anchor
        //        recovers that physical anchor rather than recording virtualBounds.
        let anchoredWid: UInt32 = 50_004
        ledger.recordSessionPhysicalAnchors([anchoredWid: (pid: 4400, frame: leftOrigFrame)], overwriteExisting: false)
        let anchoredPull = ledger.beginPull(
            windowId: anchoredWid,
            pid: 4400,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(anchoredPull, .proceed(savedOriginalFrame: leftOrigFrame, alreadyPulled: false))

        //    (c) finishReturn(converged: true) receiving a virtual-display observedFrame refuses to
        //        overwrite the saved physical anchor with virtual bounds.
        _ = ledger.beginReturn(
            windowId: anchoredWid,
            liveSnapshot: (4400, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        ledger.finishReturn(
            windowId: anchoredWid,
            converged: true,
            observedFrame: onVirtualFrame,
            virtualBounds: virtualBounds
        )
        XCTAssertEqual(ledger.sessionPhysicalAnchor(for: anchoredWid)?.frame, leftOrigFrame)

        //    (d) Corrupted savedFrame inside virtualBounds is rejected by resolveReturnFrame,
        //        and even if primaryDisplayBounds mistakenly equals virtualBounds it still avoids virtualBounds.
        let resolvedFromCorrupted = InputAndAXEngine.resolveReturnFrame(
            savedFrame: onVirtualFrame,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(resolvedFromCorrupted, displayBounds: virtualBounds))
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(resolvedFromCorrupted, displayBounds: primary))

        let resolvedPrimaryWasVirtual = InputAndAXEngine.resolveReturnFrame(
            savedFrame: onVirtualFrame,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [leftNegative],
            primaryDisplayBounds: virtualBounds
        )
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(resolvedPrimaryWasVirtual, displayBounds: virtualBounds))
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(resolvedPrimaryWasVirtual, displayBounds: leftNegative))

        // 3. Negative multi-monitor coordinate preservation vs disconnected-monitor off-screen recovery:
        XCTAssertEqual(
            InputAndAXEngine.resolveReturnFrame(
                savedFrame: leftOrigFrame,
                currentFrame: onVirtualFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            leftOrigFrame
        )
        XCTAssertEqual(
            InputAndAXEngine.resolveReturnFrame(
                savedFrame: topOrigFrame,
                currentFrame: onVirtualFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            topOrigFrame
        )

        // Unplug both external negative-coordinate monitors -> only `primary` remains connected.
        // Returning the previously saved negative-X/Y and oversized 4K frames must recover cleanly
        // onto `primary` within usable bounds (no off-screen stranded window).
        let recoveredLeft = InputAndAXEngine.resolveReturnFrame(
            savedFrame: leftOrigFrame,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(recoveredLeft, displayBounds: primary))
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(recoveredLeft, displayBounds: virtualBounds))
        XCTAssertGreaterThanOrEqual(recoveredLeft.minX, primary.minX)
        XCTAssertGreaterThanOrEqual(recoveredLeft.minY, primary.minY + 38)
        XCTAssertLessThanOrEqual(recoveredLeft.maxX, primary.maxX)
        XCTAssertLessThanOrEqual(recoveredLeft.maxY, primary.maxY)
        XCTAssertEqual(recoveredLeft.size, leftOrigFrame.size)

        let recoveredOversized4K = InputAndAXEngine.resolveReturnFrame(
            savedFrame: CGRect(x: -100, y: -1660, width: 2800, height: 1500),
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(recoveredOversized4K, displayBounds: primary))
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(recoveredOversized4K, displayBounds: virtualBounds))
        XCTAssertGreaterThanOrEqual(recoveredOversized4K.minX, primary.minX)
        XCTAssertGreaterThanOrEqual(recoveredOversized4K.minY, primary.minY + 38)
        XCTAssertLessThanOrEqual(recoveredOversized4K.maxX, primary.maxX)
        XCTAssertLessThanOrEqual(recoveredOversized4K.maxY, primary.maxY)
        XCTAssertLessThanOrEqual(recoveredOversized4K.width, primary.width - 48)
        XCTAssertLessThanOrEqual(recoveredOversized4K.height, primary.height - 62)

        // End-to-end ledger return after original monitor is unplugged recovers onto primary physical display.
        let unpluggedWid: UInt32 = 50_005
        _ = ledger.beginPull(
            windowId: unpluggedWid,
            pid: 4500,
            currentFrame: topOrigFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        let unpluggedReturn = ledger.beginReturn(
            windowId: unpluggedWid,
            liveSnapshot: (4500, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        if case let .restore(pid, targetFrame, tracked) = unpluggedReturn {
            XCTAssertEqual(pid, 4500)
            XCTAssertTrue(tracked)
            XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(targetFrame, displayBounds: primary))
            XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(targetFrame, displayBounds: virtualBounds))
            XCTAssertGreaterThanOrEqual(targetFrame.minY, primary.minY + 38)
            XCTAssertLessThanOrEqual(targetFrame.maxX, primary.maxX)
            XCTAssertLessThanOrEqual(targetFrame.maxY, primary.maxY)
        } else {
            XCTFail("Expected .restore fallback onto primary display, got \(unpluggedReturn)")
        }
    }

    // MARK: - 6. Regression: `returnAllPulledWindows` Must Never Self-Deadlock on `stateLock`

    func testReturnAllPulledWindowsDoesNotDeadlockWithSnapshotProvider() {
        // Reproduces the v0.7.4-rc.2/rc.3 P0 deadlock where `returnAllPulledWindowsOnAxQueue` held
        // non-reentrant `stateLock` while invoking `windowInfoSnapshot` (which itself acquires
        // `stateLock` and performs CoreGraphics IPC), freezing `axQueue` and `workQueue` forever on
        // client disconnect whenever any pulled/in-flight window was tracked.
        let primary = CGRect(x: 0, y: 0, width: 1800, height: 1169)
        let topMonitor = CGRect(x: 0, y: -1692, width: 3008, height: 1692)
        let virtualBounds = CGRect(x: 42_000, y: 42_000, width: 528, height: 1120)
        let pulledWid: UInt32 = 910_001
        let returningWid: UInt32 = 910_002
        let externalPid: pid_t = ProcessInfo.processInfo.processIdentifier + 909
        let origFrameA = CGRect(x: 1504, y: -1662, width: 1504, height: 1600)
        let origFrameB = CGRect(x: 0, y: -1662, width: 1504, height: 1600)
        let onVirtFrame = CGRect(x: 42_000, y: 42_034, width: 528, height: 1084)

        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        final class ProbedIdsBox: @unchecked Sendable {
            private let lock = NSLock()
            private var ids: [UInt32] = []
            func append(_ id: UInt32) { lock.withLock { ids.append(id) } }
            func clear() { lock.withLock { ids.removeAll() } }
            func snapshot() -> Set<UInt32> { lock.withLock { Set(ids) } }
        }
        let probed = ProbedIdsBox()

        engine.windowInfoSnapshotProviderForTest = { [weak engine] wid in
            // Re-acquiring `stateLock` via `pulledWindowIds()` inside the snapshot provider proves
            // deterministically that `stateLock` is NEVER held across `windowInfoSnapshot` / CG IPC.
            _ = engine?.pulledWindowIds()
            probed.append(wid)
            if wid == pulledWid {
                return (pid: externalPid, frame: onVirtFrame)
            }
            if wid == returningWid {
                return (pid: externalPid, frame: onVirtFrame)
            }
            return nil
        }

        // 1. Synchronous returnAll (exact disconnect path: `workQueue -> axQueue.sync`)
        engine.seedPulledWindowForTest(
            windowId: pulledWid,
            pid: externalPid,
            originalFrame: origFrameA,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary, topMonitor],
            primaryDisplayBounds: primary
        )
        engine.seedInFlightReturnForTest(windowId: returningWid, pid: externalPid, targetFrame: origFrameB)

        let syncDone = expectation(description: "returnAllPulledWindows(synchronous: true) completes without stateLock deadlock")
        DispatchQueue.global(qos: .userInitiated).async {
            engine.returnAllPulledWindows(virtualBounds: virtualBounds, synchronous: true)
            syncDone.fulfill()
        }
        wait(for: [syncDone], timeout: 5.0)

        XCTAssertTrue(engine.pulledWindowIds().isEmpty)
        let seenSync = probed.snapshot()
        XCTAssertTrue(seenSync.contains(pulledWid), "Sync returnAll must probe live snapshot of tracked pulled window outside stateLock")
        XCTAssertTrue(seenSync.contains(returningWid), "Sync returnAll must probe live snapshot of in-flight returning window outside stateLock")

        // 2. Async returnAll + direct restoreWindowOnAxQueue must also never re-enter `stateLock`.
        probed.clear()
        engine.seedPulledWindowForTest(
            windowId: pulledWid,
            pid: externalPid,
            originalFrame: origFrameA,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary, topMonitor],
            primaryDisplayBounds: primary
        )

        let asyncDone = expectation(description: "returnAllPulledWindows(synchronous: false) and restoreWindowOnAxQueue complete without stateLock deadlock")
        engine.returnAllPulledWindows(virtualBounds: virtualBounds, synchronous: false)
        engine.testEnqueueOnAxQueue {
            engine.restoreWindowOnAxQueue(
                windowId: returningWid,
                pid: externalPid,
                originalFrame: origFrameB,
                virtualBounds: virtualBounds
            )
            asyncDone.fulfill()
        }
        wait(for: [asyncDone], timeout: 5.0)

        XCTAssertTrue(engine.pulledWindowIds().isEmpty)
        let seenAsync = probed.snapshot()
        XCTAssertTrue(seenAsync.contains(pulledWid))
    }

    // MARK: - 7. Regression: Reclaim Cursor Off Vanishing Virtual Display (Avoid Hot Corner / Mission Control)

    func testReclaimCursorLandingPointAvoidsHotCornersOnVirtualDisplayTeardown() {
        let primary = CGRect(x: 0, y: 0, width: 1800, height: 1169)
        let topMonitor = CGRect(x: 0, y: -1692, width: 3008, height: 1692)
        let virtualBounds = CGRect(x: 1800, y: 1169, width: 528, height: 1120)
        let allPhysicals = [primary, topMonitor]

        // 1. Cursor already on a physical display -> strict no-op (nil).
        XCTAssertNil(
            InputAndAXEngine.resolveSafeCursorLandingPoint(
                currentCursor: CGPoint(x: 755, y: -916),
                preVirtualCursor: CGPoint(x: 500, y: 500),
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            )
        )

        // 2. Cursor stranded on corner-placed virtual display with safe pre-virtual cursor on top monitor -> restores it.
        let cursorOnVirtual = CGPoint(x: 2050, y: 1700)
        let savedSafe = CGPoint(x: 755, y: -916)
        XCTAssertEqual(
            InputAndAXEngine.resolveSafeCursorLandingPoint(
                currentCursor: cursorOnVirtual,
                preVirtualCursor: savedSafe,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: allPhysicals,
                primaryDisplayBounds: primary
            ),
            savedSafe
        )

        // 3. Pre-virtual cursor inside bottom-right Hot Corner (1799, 1168) -> rejected, falls back to primary center.
        let hotCornerLanding = InputAndAXEngine.resolveSafeCursorLandingPoint(
            currentCursor: cursorOnVirtual,
            preVirtualCursor: CGPoint(x: 1799, y: 1168),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(hotCornerLanding, CGPoint(x: 900, y: 584))

        // 4. Pre-virtual cursor on an unplugged monitor or nil -> falls back cleanly to primary center.
        let unpluggedLanding = InputAndAXEngine.resolveSafeCursorLandingPoint(
            currentCursor: cursorOnVirtual,
            preVirtualCursor: savedSafe,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(unpluggedLanding, CGPoint(x: 900, y: 584))

        let nilPreLanding = InputAndAXEngine.resolveSafeCursorLandingPoint(
            currentCursor: cursorOnVirtual,
            preVirtualCursor: nil,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: allPhysicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(nilPreLanding, CGPoint(x: 900, y: 584))
    }

    func testTouchpadCursorReconcilesWithLiveOSCursorAndDoesNotDriftDuringActiveHid() throws {
        final class CursorTestState: @unchecked Sendable {
            var hidIdleSec: TimeInterval = 5.0
            var nowSec: TimeInterval = 100.0
            var liveCursor: CGPoint? = CGPoint(x: 1900, y: 1400)
        }

        let physicalBounds = CGRect(x: -1080, y: -1920, width: 1080, height: 1920)
        let virtualBounds = CGRect(x: 1800, y: 1169, width: 528, height: 1120)

        let state = CursorTestState()
        let collector = RealCGEventCollector()

        let engine = InputAndAXEngine(hidIdleProvider: { state.hidIdleSec })
        engine.uptimeProviderForTest = { state.nowSec }
        engine.liveCursorLocationProviderForTest = { state.liveCursor }
        engine.syntheticCGEventInterceptorForTest = { collector.append($0) }

        // 1. Touchpad delta starts from the live OS cursor shown by CursorOverlayTracker (not display center).
        engine.movePointerDelta(dx: 20, dy: -10, displayBounds: virtualBounds)
        let firstMove = try XCTUnwrap(collector.snapshot().last)
        XCTAssertEqual(firstMove.type, .mouseMoved)
        XCTAssertEqual(firstMove.location.x, 1920, accuracy: 0.5)
        XCTAssertEqual(firstMove.location.y, 1390, accuracy: 0.5)

        // 2. Rapid 120Hz burst (<60ms) must accumulate smoothly without being pulled back by lagging WindowServer IPC.
        state.nowSec += 0.008 // liveCursor still lags at (1900, 1400)
        engine.movePointerDelta(dx: 15, dy: 5, displayBounds: virtualBounds)
        let secondMove = try XCTUnwrap(collector.snapshot().last)
        XCTAssertEqual(secondMove.location.x, 1935, accuracy: 0.5)
        XCTAssertEqual(secondMove.location.y, 1395, accuracy: 0.5)

        // 3. While Mac physical HID is active (<1.5s), movePointerDelta & movePointerAbsolute must NOT drift virtualCursorPos.
        collector.clear()
        state.hidIdleSec = 0.2
        state.nowSec += 0.010
        engine.movePointerDelta(dx: 100, dy: 100, displayBounds: virtualBounds)
        engine.movePointerAbsolute(xNorm: 0.9, yNorm: 0.9, displayBounds: virtualBounds)
        XCTAssertTrue(collector.snapshot().isEmpty, "Active Mac HID must suppress synthetic pointer events")
        XCTAssertEqual(engine.currentVirtualCursorPoint(in: virtualBounds).x, 1935, accuracy: 0.5)
        XCTAssertEqual(engine.currentVirtualCursorPoint(in: virtualBounds).y, 1395, accuracy: 0.5)

        // 4. Once settled (>=60ms) and physical mouse moved elsewhere on physical display, touchpad tap
        //    (useCurrentPos: true) MUST click at the live OS cursor shown to the user — never stale virtualCursorPos.
        state.hidIdleSec = 5.0
        state.nowSec += 0.250
        state.liveCursor = CGPoint(x: -500, y: -900)
        collector.clear()
        XCTAssertEqual(
            engine.dispatchPointerButton(
                xNorm: 0.1,
                yNorm: 0.1,
                button: .left,
                down: true,
                useCurrentPos: true,
                displayBounds: physicalBounds
            ),
            .handled
        )
        let downEv = try XCTUnwrap(collector.events(ofType: .leftMouseDown).first)
        XCTAssertEqual(downEv.location.x, -500, accuracy: 0.5)
        XCTAssertEqual(downEv.location.y, -900, accuracy: 0.5)
    }
}
