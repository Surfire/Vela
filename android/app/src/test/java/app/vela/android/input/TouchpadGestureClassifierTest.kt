package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TouchpadGestureClassifierTest {

    @Test
    fun threeFingerHorizontalSwipeLeftTriggersNextSpaceOnce() {
        val density = 3f // 56dp = 168px
        val tracker = ThreeFingerSpaceSwipeClassifier(density)
        tracker.start(500f, 800f)

        // Below threshold (120px < 168px)
        assertNull(tracker.onMove(380f, 810f))
        assertFalse(tracker.isRejected)
        assertFalse(tracker.isTriggered)

        // Strictly horizontal left (dx = -180px, dy = +20px; 180 > 1.8 * 20 = 36)
        assertEquals(+1, tracker.onMove(320f, 820f))
        assertTrue(tracker.isTriggered)

        // Must only fire once per gesture
        assertNull(tracker.onMove(200f, 820f))
    }

    @Test
    fun threeFingerHorizontalSwipeRightTriggersPrevSpaceOnce() {
        val density = 2f // 56dp = 112px
        val tracker = ThreeFingerSpaceSwipeClassifier(density)
        tracker.start(300f, 600f)

        // Strictly horizontal right (dx = +120px, dy = -15px; 120 > 1.8 * 15 = 27)
        assertEquals(-1, tracker.onMove(420f, 585f))
        assertTrue(tracker.isTriggered)
        assertNull(tracker.onMove(520f, 585f))
    }

    @Test
    fun threeFingerVerticalAndDiagonalGesturesAreRejected() {
        val density = 3f
        // Vertical 3-finger screenshot gesture (swipe down)
        val vertical = ThreeFingerSpaceSwipeClassifier(density)
        vertical.start(500f, 400f)
        assertNull(vertical.onMove(515f, 490f)) // dy = 90px >= 60px, |dx| <= 1.8 * |dy|
        assertTrue(vertical.isRejected)
        // Even if user later drifts horizontally, rejected gesture must never trigger
        assertNull(vertical.onMove(100f, 490f))

        // Diagonal 3-finger gesture (dx = 180px, dy = 120px -> 180 <= 1.8 * 120 = 216)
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

        // Parallel downward drag by 40px (20dp), span unchanged
        val r1 = classifier.onMove(x0 = 200f, y0 = 440f, x1 = 320f, y1 = 440f)
        assertEquals(TwoFingerGestureMode.SCROLL, r1.mode)
        assertTrue(r1.pinchSteps.isEmpty())

        // Parallel horizontal drag with slight unintentional finger drift stays SCROLL
        val r2 = classifier.onMove(x0 = 260f, y0 = 440f, x1 = 395f, y1 = 440f)
        assertEquals(TwoFingerGestureMode.SCROLL, r2.mode)
        assertTrue(r2.pinchSteps.isEmpty())
    }

    @Test
    fun twoFingerDivergentAndConvergentSpreadClassifiesAsPinchWithQuantizedSteps() {
        val density = 2f // trigger = 56px, step = 68px
        val zoomIn = TwoFingerPinchOrScrollClassifier(density)
        // Initial span = 100px, centroid = (500, 500)
        zoomIn.start(x0 = 450f, y0 = 500f, x1 = 550f, y1 = 500f)

        // Small spread (spanDelta = 30px < 56px) stays UNDECIDED
        val small = zoomIn.onMove(x0 = 435f, y0 = 500f, x1 = 565f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.UNDECIDED, small.mode)
        assertTrue(small.pinchSteps.isEmpty())

        // Spread by +70px (> 56px trigger and >= 68px step), centroidDist = 0
        val step1 = zoomIn.onMove(x0 = 415f, y0 = 500f, x1 = 585f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.PINCH, step1.mode)
        assertEquals(listOf(+0.15f), step1.pinchSteps)

        // Spread another +70px (total +140px >= 2 * 68px = 136px)
        val step2 = zoomIn.onMove(x0 = 380f, y0 = 500f, x1 = 620f, y1 = 500f)
        assertEquals(TwoFingerGestureMode.PINCH, step2.mode)
        assertEquals(listOf(+0.15f), step2.pinchSteps)

        // Once latched as PINCH, parallel shift must remain PINCH (never revert to SCROLL)
        val shifted = zoomIn.onMove(x0 = 480f, y0 = 600f, x1 = 720f, y1 = 600f)
        assertEquals(TwoFingerGestureMode.PINCH, shifted.mode)
        assertTrue(shifted.pinchSteps.isEmpty())

        // Convergent pinch (zoom out)
        val zoomOut = TwoFingerPinchOrScrollClassifier(density)
        zoomOut.start(x0 = 300f, y0 = 500f, x1 = 600f, y1 = 500f) // span = 300px
        // Shrink by -140px -> 2 quantized -0.15f steps
        val shrink = zoomOut.onMove(x0 = 370f, y0 = 500f, x1 = 530f, y1 = 500f) // span = 160px
        assertEquals(TwoFingerGestureMode.PINCH, shrink.mode)
        assertEquals(listOf(-0.15f, -0.15f), shrink.pinchSteps)
    }

    @Test
    fun oneFingerAnchoredSpreadLatchesPinch() {
        val density = 1f // trigger = 28px, step = 34px
        val classifier = TwoFingerPinchOrScrollClassifier(density)
        classifier.start(x0 = 100f, y0 = 100f, x1 = 140f, y1 = 100f) // span = 40, cx = 120

        // Finger 0 stays anchored, finger 1 moves +36px -> spanDelta = 36, centroidDist = 18 (ratio 2.0 > 1.35)
        val res = classifier.onMove(x0 = 100f, y0 = 100f, x1 = 176f, y1 = 100f)
        assertEquals(TwoFingerGestureMode.PINCH, res.mode)
        assertEquals(listOf(+0.15f), res.pinchSteps)
    }
}
