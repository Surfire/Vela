package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class QrPreviewTransformTest {

    @Test
    fun portraitPhoneWith90DegreeSensorSwapsBufferDimensionsAndPreservesAspect() {
        val params = QrPreviewTransformCalculator.compute(
            viewWidth = 1080,
            viewHeight = 2400,
            bufferWidth = 1920,
            bufferHeight = 1080,
            displayRotationDegrees = 0,
            sensorOrientationDegrees = 90
        )
        assertTrue(params.swapBufferDimensions)
        assertEquals(0f, params.rotationDegrees, 0.01f)
        // Effective upright buffer is 1080x1920; filling 1080x2400 scales width up to 1350 -> scaleX = 1.25, scaleY = 1.0
        assertEquals(1.25f, params.scaleX, 0.01f)
        assertEquals(1.0f, params.scaleY, 0.01f)
    }

    @Test
    fun landscapeTabletWith90DegreeSensorRotatesWithoutDistortion() {
        val params = QrPreviewTransformCalculator.compute(
            viewWidth = 2560,
            viewHeight = 1600,
            bufferWidth = 1920,
            bufferHeight = 1080,
            displayRotationDegrees = 90,
            sensorOrientationDegrees = 90
        )
        assertFalse(params.swapBufferDimensions)
        assertEquals(-90f, params.rotationDegrees, 0.01f)
        assertTrue(params.scaleX >= 1f && params.scaleY >= 1f)
    }

    @Test
    fun landscapeTabletWith0DegreeSensorRotatesInPortraitAndIsUprightInNaturalLandscape() {
        val naturalLandscape = QrPreviewTransformCalculator.compute(
            viewWidth = 2560,
            viewHeight = 1600,
            bufferWidth = 1920,
            bufferHeight = 1080,
            displayRotationDegrees = 0,
            sensorOrientationDegrees = 0
        )
        assertFalse(naturalLandscape.swapBufferDimensions)
        assertEquals(0f, naturalLandscape.rotationDegrees, 0.01f)

        val heldInPortrait = QrPreviewTransformCalculator.compute(
            viewWidth = 1600,
            viewHeight = 2560,
            bufferWidth = 1920,
            bufferHeight = 1080,
            displayRotationDegrees = 90,
            sensorOrientationDegrees = 0
        )
        assertTrue(heldInPortrait.swapBufferDimensions)
        assertEquals(-90f, heldInPortrait.rotationDegrees, 0.01f)
    }

    @Test
    fun viewfinderConstrainsSquareByMinOfWidthAndHeightForLandscapeTablets() {
        val landscapeSide = QrPreviewTransformCalculator.computeViewfinderSidePx(
            widthPx = 2000f,
            heightPx = 800f,
            maxSidePx = 780f
        )
        assertEquals(800f * 0.68f, landscapeSide, 0.01f)

        val portraitCapped = QrPreviewTransformCalculator.computeViewfinderSidePx(
            widthPx = 1200f,
            heightPx = 2600f,
            maxSidePx = 780f
        )
        assertEquals(780f, portraitCapped, 0.01f)
    }
}
