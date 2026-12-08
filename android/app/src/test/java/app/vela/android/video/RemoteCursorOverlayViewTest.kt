package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteCursorOverlayViewTest {

    @Test
    fun tabletDensity2xNormalizesAllCursorSizesTo20dp() {
        val density = 2.0f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        assertEquals(1.25f, scale32, 1e-4f)
        assertEquals(40f, 32 * scale32, 1e-3f)

        assertEquals(40f / 48f, scale48, 1e-4f)
        assertEquals(40f, 48 * scale48, 1e-3f)

        assertEquals(0.625f, scale64, 1e-4f)
        assertEquals(40f, 64 * scale64, 1e-3f)
    }

    @Test
    fun phoneDensity3xPreventsOversizedCursorsAcross32_48_64PxBitmaps() {
        val density = 3.0f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        // 32px caps cleanly at 1.45x (~46.4px / 15.5dp) instead of giant 64px (2.0x)
        assertEquals(1.45f, scale32, 1e-4f)
        assertTrue(32 * scale32 <= 47f)

        // 48px and 64px HiDPI cursors normalize cleanly to 60px (20dp) instead of 72-96px
        assertEquals(1.25f, scale48, 1e-4f)
        assertEquals(60f, 48 * scale48, 1e-3f)

        assertEquals(0.9375f, scale64, 1e-4f)
        assertEquals(60f, 64 * scale64, 1e-3f)
    }

    @Test
    fun ultraHiDpiPhoneDensity3_5xKeepsCursorsBounded() {
        val density = 3.5f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        assertEquals(1.45f, scale32, 1e-4f)
        assertEquals(1.45f, scale48, 1e-4f)
        assertEquals(70f / 64f, scale64, 1e-4f)
        assertEquals(70f, 64 * scale64, 1e-3f)
    }

    @Test
    fun usesMaxDimensionForNonSquareCursors() {
        val density = 3.0f
        val scale = RemoteCursorOverlayView.computeCursorDrawScale(24, 64, density)
        assertEquals(60f / 64f, scale, 1e-4f)
    }

    @Test
    fun clampsExtremeDimensionsAndInvalidDensitiesSafely() {
        // Huge 128px bitmap on 2.0x tablet floors cleanly at 0.45x
        assertEquals(0.45f, RemoteCursorOverlayView.computeCursorDrawScale(128, 128, 2.0f), 1e-4f)

        // Zero or negative dimensions never divide by zero and cap at 1.45x
        assertEquals(1.45f, RemoteCursorOverlayView.computeCursorDrawScale(0, 0, 3.0f), 1e-4f)
        assertEquals(1.45f, RemoteCursorOverlayView.computeCursorDrawScale(-16, -16, 3.0f), 1e-4f)

        // Density clamps into [1f, 4f] and guards NaN/Infinity
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, 0.5f), 1e-4f)
        assertEquals(80f / 64f, RemoteCursorOverlayView.computeCursorDrawScale(64, 64, 6.0f), 1e-4f)
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, Float.NaN), 1e-4f)
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, Float.POSITIVE_INFINITY), 1e-4f)
    }
}
