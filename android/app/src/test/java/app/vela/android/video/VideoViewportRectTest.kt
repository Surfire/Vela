package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VideoViewportRectTest {

    @Test
    fun exactAspectMatchFillsContainerWithoutOffsets() {
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1080,
            containerH = 2400,
            remoteW = 1080,
            remoteH = 2400
        )
        assertEquals(VideoViewportRect(left = 0, top = 0, width = 1080, height = 2400), rect)
        assertTrue(rect.isValid)

        val (nx, ny) = rect.mapTouchToNormalized(540f, 1200f)
        assertEquals(0.5f, nx, 1e-4f)
        assertEquals(0.5f, ny, 1e-4f)
    }

    @Test
    fun portraitRemoteInWiderContainerProducesCenteredPillarbox() {
        // Remote aspect = 1260 / 2800 = 0.45; container = 1440 x 2400 (aspect 0.6)
        // Expected fitH = 2400, fitW = 2400 * 0.45 = 1080, left = (1440 - 1080) / 2 = 180
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1440,
            containerH = 2400,
            remoteW = 1260,
            remoteH = 2800
        )
        assertEquals(VideoViewportRect(left = 180, top = 0, width = 1080, height = 2400), rect)

        // Edges of active video map to 0.0 and 1.0
        val (leftNx, topNy) = rect.mapTouchToNormalized(180f, 0f)
        assertEquals(0f, leftNx, 1e-5f)
        assertEquals(0f, topNy, 1e-5f)

        val (rightNx, bottomNy) = rect.mapTouchToNormalized(1260f, 2400f)
        assertEquals(1f, rightNx, 1e-5f)
        assertEquals(1f, bottomNy, 1e-5f)

        // Touches in pillarbox black bars clamp cleanly and are outside contains()
        assertFalse(rect.contains(50f, 1200f))
        assertFalse(rect.contains(1350f, 1200f))
        assertTrue(rect.contains(180f, 0f))
        assertTrue(rect.contains(1260f, 2400f))

        val (clampedLeft, midY) = rect.mapTouchToNormalized(50f, 1200f)
        assertEquals(0f, clampedLeft, 1e-5f)
        assertEquals(0.5f, midY, 1e-5f)

        val (clampedRight, _) = rect.mapTouchToNormalized(1400f, 1200f)
        assertEquals(1f, clampedRight, 1e-5f)
    }

    @Test
    fun landscapeRemoteInPortraitContainerProducesCenteredLetterbox() {
        // Remote 1920 x 1080 (16:9) inside 1080 x 2400 portrait container
        // fitW = 1080, fitH = round(1080 * 1080 / 1920) = 608, top = (2400 - 608) / 2 = 896
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1080,
            containerH = 2400,
            remoteW = 1920,
            remoteH = 1080
        )
        assertEquals(VideoViewportRect(left = 0, top = 896, width = 1080, height = 608), rect)

        // Center of container maps to exact center (0.5, 0.5) of remote display
        val (cx, cy) = rect.mapTouchToNormalized(540f, 1200f)
        assertEquals(0.5f, cx, 1e-4f)
        assertEquals(0.5f, cy, 1e-4f)

        // Quarter point inside video viewport
        val (qx, qy) = rect.mapTouchToNormalized(270f, 896f + 152f)
        assertEquals(0.25f, qx, 1e-4f)
        assertEquals(0.25f, qy, 1e-4f)

        // Top/bottom letterbox bars clamp to 0.0 / 1.0
        assertFalse(rect.contains(540f, 400f))
        assertFalse(rect.contains(540f, 2000f))
        assertEquals(0f, rect.mapTouchToNormalized(540f, 400f).second, 1e-5f)
        assertEquals(1f, rect.mapTouchToNormalized(540f, 2000f).second, 1e-5f)
    }

    @Test
    fun landscapeRemoteInLandscapeContainerFitsAccurately() {
        // Remote 2560 x 1600 (16:10) inside 2400 x 1080 (20:9) container
        // Container is wider than remote -> pillarbox: fitH = 1080, fitW = round(1080 * 1.6) = 1728, left = 336
        val rect = VideoViewportRect.computeFitRect(
            containerW = 2400,
            containerH = 1080,
            remoteW = 2560,
            remoteH = 1600
        )
        assertEquals(VideoViewportRect(left = 336, top = 0, width = 1728, height = 1080), rect)
        assertTrue(rect.contains(1200f, 540f))
        val (nx, ny) = rect.mapTouchToNormalized(336f + 864f, 540f)
        assertEquals(0.5f, nx, 1e-4f)
        assertEquals(0.5f, ny, 1e-4f)
    }

    @Test
    fun zeroOrNegativeRemoteDimensionsFallbackToFullContainer() {
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, 0, 0)
        )
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, -100, 1920)
        )
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, 1080, 0)
        )
    }

    @Test
    fun zeroContainerDimensionsReturnInvalidRectSafely() {
        val rect = VideoViewportRect.computeFitRect(0, 0, 1260, 2800)
        assertFalse(rect.isValid)
        assertFalse(rect.contains(0f, 0f))
        assertEquals(0f to 0f, rect.mapTouchToNormalized(100f, 100f))
    }

    @Test
    fun imeShiftReturnsZeroWhenKeyboardHiddenOrInputAboveKeyboard() {
        val viewport = VideoViewportRect(left = 3, top = 0, width = 1254, height = 2666)
        assertEquals(0f, VideoViewportRect.computeImeShiftYPx(viewport, 2666, 0, 0.90f, 200), 1e-3f)
        // Top browser URL bar (yNorm=0.08) stays completely steady when keyboard opens
        assertEquals(0f, VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 0.08f, 200), 1e-3f)
    }

    @Test
    fun imeShiftPansViewportUpwardWhenBottomInputCoveredByKeyboard() {
        val viewport = VideoViewportRect(left = 3, top = 0, width = 1254, height = 2666)
        // visibleBottom = 2666 - 920 - 200 = 1546; focusY = 0.85 * 2666 = 2266.1 -> shift = 720.1
        val shift = VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 0.85f, 200)
        assertEquals(720.1f, shift, 0.2f)
        // Extreme bottom (yNorm=1.0) clamps smoothly at imeBottomInsetPx (920)
        val clamped = VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 1.0f, 200)
        assertEquals(920f, clamped, 1e-3f)
    }
}
