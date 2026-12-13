package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class TouchpadGestureClassifierTest {

    @Test
    fun threeFingerHorizontalSwipeLeftTriggersNextSpaceOnce() {
        val density = 3f // 56dp = 168px
        val tracker = ThreeFingerSpaceSwipeClassifier(density)
        tracker.start(500f, 800f)

        assertNull(tracker.onMove(380f, 810f))
        assertFalse(tracker.isRejected)
        assertFalse(tracker.isTriggered)

        assertEquals(+1, tracker.onMove(320f, 820f))
        assertTrue(tracker.isTriggered)

        assertNull(tracker.onMove(200f, 820f))
    }

    @Test
    fun threeFingerHorizontalSwipeRightTriggersPrevSpaceOnce() {
        val density = 2f // 56dp = 112px
        val tracker = ThreeFingerSpaceSwipeClassifier(density)
        tracker.start(300f, 600f)

        assertEquals(-1, tracker.onMove(420f, 585f))
        assertTrue(tracker.isTriggered)
        assertNull(tracker.onMove(520f, 585f))
    }

    @Test
    fun threeFingerVerticalAndDiagonalGesturesAreRejected() {
        val density = 3f
        val vertical = ThreeFingerSpaceSwipeClassifier(density)
        vertical.start(500f, 400f)
        assertNull(vertical.onMove(515f, 490f))
        assertTrue(vertical.isRejected)
        assertNull(vertical.onMove(100f, 490f))

        val diagonal = ThreeFingerSpaceSwipeClassifier(density)
        diagonal.start(300f, 300f)
        assertNull(diagonal.onMove(480f, 420f))
        assertTrue(diagonal.isRejected)
        assertFalse(diagonal.isTriggered)
    }

    @Test
    fun twoFingerParallelMoveClassifiesAsScrollNotPinch() {
        val density = 2f
        val classifier = TwoFingerPinchOrScrollClassifier(density)
        classifier.start(x0 = 200f, y0 = 400f, x1 = 320f, y1 = 400f)

        val r1 = classifier.onMove(x0 = 200f, y0 = 440f, x1 = 320f, y1 = 440f)
        assertEquals(TwoFingerGestureMode.SCROLL, r1.mode)
        assertEquals(0f, r1.pinchDelta, 0.0001f)

        val r2 = classifier.onMove(x0 = 260f, y0 = 440f, x1 = 395f, y1 = 440f)
        assertEquals(TwoFingerGestureMode.SCROLL, r2.mode)
        assertEquals(0f, r2.pinchDelta, 0.0001f)
    }

    @Test
    fun twoFingerUnevenSpeedSameDirectionMoveClassifiesAsScrollWithZeroDeadZone() {
        val density = 3f // phone 3x density: scroll trigger = 18px, pinch trigger = 72px
        val classifier = TwoFingerPinchOrScrollClassifier(density)
        // Two fingers 90px apart vertically scrolling downward at uneven speeds:
        // finger 0 moves +100px, finger 1 moves +220px -> centroid = +160px, spanDelta = +120px
        // Previously trapped forever in UNDECIDED because 160 < 1.35 * 120 (162) AND 120 < 1.35 * 160!
        classifier.start(x0 = 300f, y0 = 600f, x1 = 300f, y1 = 690f)
        val res = classifier.onMove(x0 = 300f, y0 = 700f, x1 = 300f, y1 = 910f)
        assertEquals(TwoFingerGestureMode.SCROLL, res.mode)
        assertEquals(0f, res.pinchDelta, 0.0001f)

        // Two fingers scrolling horizontally while slightly relaxing apart (same X direction, dot > 0)
        val horiz = TwoFingerPinchOrScrollClassifier(density)
        horiz.start(x0 = 400f, y0 = 500f, x1 = 400f, y1 = 580f)
        val hRes = horiz.onMove(x0 = 435f, y0 = 490f, x1 = 445f, y1 = 615f)
        assertEquals(TwoFingerGestureMode.SCROLL, hRes.mode)
    }

    @Test
    fun twoFingerDivergentAndConvergentSpreadEmitsContinuousPinchDeltas() {
        val density = 2f // trigger = 48px
        val zoomIn = TwoFingerPinchOrScrollClassifier(density)
        zoomIn.start(x0 = 450f, y0 = 500f, x1 = 550f, y1 = 500f) // span = 100px

        // Small spread (spanDelta = 30px < 48px) stays UNDECIDED
        val small = zoomIn.onMove(x0 = 435f, y0 = 500f, x1 = 565f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.UNDECIDED, small.mode)
        assertEquals(0f, small.pinchDelta, 0.0001f)

        // Spread by +70px (> 48px trigger) -> continuous positive delta
        val step1 = zoomIn.onMove(x0 = 415f, y0 = 500f, x1 = 585f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.PINCH, step1.mode)
        assertTrue("Expected smooth positive pinch delta, got ${step1.pinchDelta}", step1.pinchDelta > 0.05f)

        // Incremental further spread emits proportional positive delta
        val step2 = zoomIn.onMove(x0 = 395f, y0 = 500f, x1 = 605f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.PINCH, step2.mode)
        assertTrue("Expected positive incremental pinch delta, got ${step2.pinchDelta}", step2.pinchDelta > 0.02f)

        // Once latched as PINCH, parallel shift with constant span emits 0 delta and stays PINCH
        val shifted = zoomIn.onMove(x0 = 495f, y0 = 600f, x1 = 705f, y1 = 600f)
        assertEquals(TwoFingerGestureMode.PINCH, shifted.mode)
        assertEquals(0f, shifted.pinchDelta, 0.0001f)

        // Convergent pinch (zoom out) emits smooth negative delta
        val zoomOut = TwoFingerPinchOrScrollClassifier(density)
        zoomOut.start(x0 = 300f, y0 = 500f, x1 = 600f, y1 = 500f) // span = 300px
        val shrink = zoomOut.onMove(x0 = 370f, y0 = 500f, x1 = 530f, y1 = 500f) // span = 160px (-140px)
        assertEquals(TwoFingerGestureMode.PINCH, shrink.mode)
        assertTrue("Expected negative pinch delta, got ${shrink.pinchDelta}", shrink.pinchDelta < -0.1f)
    }

    @Test
    fun oneFingerAnchoredSpreadLatchesPinchContinuously() {
        val density = 1f // trigger = 24px
        val classifier = TwoFingerPinchOrScrollClassifier(density)
        classifier.start(x0 = 100f, y0 = 100f, x1 = 140f, y1 = 100f)

        // Finger 0 anchored, finger 1 moves +36px -> spanDelta = 36, centroidDist = 18 (ratio 2.0 > 1.35)
        val res = classifier.onMove(x0 = 100f, y0 = 100f, x1 = 176f, y1 = 100f)
        assertEquals(TwoFingerGestureMode.PINCH, res.mode)
        assertTrue(res.pinchDelta > 0.05f)
    }

    @Test
    fun touchpadPhysicsNormalizesPointerAccelerationAcrossDpiAndRefreshRate() {
        // Slop scales linearly with screen density
        assertEquals(12f, TouchpadPhysics.touchSlopPx(2f), 0.01f)
        assertEquals(21f, TouchpadPhysics.touchSlopPx(3.5f), 0.01f)
        assertEquals(48f, TouchpadPhysics.tapDragSlopPx(2f), 0.01f)

        // Same physical motion (10dp) in 16ms on 2x tablet vs 3.5x phone produces identical output delta
        val (tabletDx, _) = TouchpadPhysics.computePointerDelta(dxPx = 20f, dyPx = 0f, dtMs = 16L, density = 2.0f)
        val (phoneDx, _) = TouchpadPhysics.computePointerDelta(dxPx = 35f, dyPx = 0f, dtMs = 16L, density = 3.5f)
        assertEquals(tabletDx, phoneDx, 0.05f)

        // Same physical velocity (5dp in 8ms at 120Hz vs 10dp in 16ms at 60Hz) yields identical gain (half step per 120Hz tick)
        val (dx120, _) = TouchpadPhysics.computePointerDelta(dxPx = 15f, dyPx = 0f, dtMs = 8L, density = 3.0f)
        val (dx60, _) = TouchpadPhysics.computePointerDelta(dxPx = 30f, dyPx = 0f, dtMs = 16L, density = 3.0f)
        assertEquals(dx60, dx120 * 2f, 0.05f)

        // Smooth S-curve gain is strictly monotonic between slow and fast velocities
        val gSlow = TouchpadPhysics.computeGainForVelocity(50f)
        val gMid = TouchpadPhysics.computeGainForVelocity(350f)
        val gFast = TouchpadPhysics.computeGainForVelocity(900f)
        assertEquals(TouchpadPhysics.MIN_GAIN, gSlow, 0.001f)
        assertTrue(gMid > gSlow && gMid < gFast)
        assertEquals(TouchpadPhysics.MAX_GAIN, gFast, 0.001f)

        // Frame-rate-independent momentum decay: two 8.33ms frames equal one 16.67ms frame
        val decay60 = TouchpadPhysics.computeMomentumDecay(16.667f)
        val decay120 = TouchpadPhysics.computeMomentumDecay(8.3335f)
        assertEquals(decay60, decay120 * decay120, 0.002f)
    }

    @Test
    fun stylusPalmRejectionWindowSuppressesHandTouchesFor150ms() {
        val guard = StylusPalmRejectionGuard(windowMs = 150L)
        assertFalse(guard.shouldRejectFinger(1000L))

        // Active stylus hover or contact rejects finger immediately
        guard.recordStylusActivity(eventTimeMs = 1000L, inContactOrHover = true)
        assertTrue(guard.shouldRejectFinger(1010L))
        assertTrue(guard.shouldRejectFinger(1500L))

        // Stylus lifts at t=2000ms -> finger still rejected for 150ms palm window
        guard.recordStylusActivity(eventTimeMs = 2000L, inContactOrHover = false)
        assertTrue(guard.shouldRejectFinger(2000L))
        assertTrue(guard.shouldRejectFinger(2100L))
        assertTrue(guard.shouldRejectFinger(2150L))

        // After 150ms window expires, normal finger touch resumes cleanly
        assertFalse(guard.shouldRejectFinger(2151L))
        assertFalse(guard.shouldRejectFinger(2500L))

        // Guard reset clears suppression
        guard.recordStylusActivity(eventTimeMs = 3000L, inContactOrHover = true)
        guard.reset()
        assertFalse(guard.shouldRejectFinger(3010L))
    }

    @Test
    fun stopMomentumEmitsScrollEndedAndCancelActiveGesturesOrReleaseReleasesActiveDrag() {
        val scrollPhases = mutableListOf<String>()
        val buttonEvents = mutableListOf<Triple<String, Boolean, Boolean>>()
        var frameRemoved = false

        val fakeScheduler = object : TouchpadGestureScheduler {
            override fun postDelayed(runnable: Runnable, delayMs: Long) {}
            override fun removeCallbacks(runnable: Runnable) {}
            override fun postMomentumFrame(callback: (Long) -> Unit) {}
            override fun removeMomentumFrame() { frameRemoved = true }
        }

        val engine = TouchpadGestureEngine(
            isDirectMode = { false },
            getViewportRect = { app.vela.android.video.VideoViewportRect(0, 0, 1000, 1000) },
            onMoveDelta = { _, _ -> },
            onMoveAbsolute = { _, _ -> },
            onButton = { _, _, button, down, useCur -> buttonEvents.add(Triple(button, down, useCur)) },
            onScroll = { _, _, _, _, phase -> scrollPhases.add(phase) },
            scheduler = fakeScheduler
        )

        // 1. Interrupting active momentum via stopMomentum() MUST emit scroll "Ended"
        engine.armMomentumForTest(nx = 0.5f, ny = 0.5f, vx = 0f, vy = 25f)
        engine.stopMomentum()
        assertTrue("Momentum callback must be removed", frameRemoved)
        assertEquals(listOf("Ended"), scrollPhases)

        // Calling stopMomentum() again when inactive must NOT emit duplicate "Ended"
        engine.stopMomentum()
        assertEquals(listOf("Ended"), scrollPhases)

        // 2. cancelActiveGestures() during active drag + active scroll releases Left button and ends scroll
        scrollPhases.clear()
        buttonEvents.clear()
        engine.armActiveDragForTest(nx = 0.4f, ny = 0.4f, useCurrentPos = true)
        engine.armActiveScrollForTest(nx = 0.4f, ny = 0.4f)
        engine.cancelActiveGestures()
        assertEquals(
            listOf(Triple("Left", true, true), Triple("Left", false, true)),
            buttonEvents
        )
        assertEquals(listOf("Began", "Ended"), scrollPhases)

        // 3. release() also releases any active drag cleanly
        buttonEvents.clear()
        engine.armActiveDragForTest(nx = 0.2f, ny = 0.3f, useCurrentPos = false)
        engine.release()
        assertEquals(
            listOf(Triple("Left", true, false), Triple("Left", false, false)),
            buttonEvents
        )
    }
}
