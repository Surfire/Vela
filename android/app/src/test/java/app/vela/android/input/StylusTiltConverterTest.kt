package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Test
import kotlin.math.PI

class StylusTiltConverterTest {

    @Test
    fun convertsAxisTiltAndOrientationToNormalizedTiltXY() {
        // Upright pen (tilt = 0) -> (0, 0)
        val (upX, upY) = StylusTiltConverter.computeNormalizedTilt(0f, 0f)
        assertEquals(0f, upX, 0.0001f)
        assertEquals(0f, upY, 0.0001f)

        // Full tilt along +Y (orientation = 0) -> (0, +1)
        val (yX, yY) = StylusTiltConverter.computeNormalizedTilt((PI / 2.0).toFloat(), 0f)
        assertEquals(0f, yX, 0.0001f)
        assertEquals(1f, yY, 0.0001f)

        // Full tilt along +X (orientation = +pi/2) -> (+1, 0)
        val (posX, posY) = StylusTiltConverter.computeNormalizedTilt((PI / 2.0).toFloat(), (PI / 2.0).toFloat())
        assertEquals(1f, posX, 0.0001f)
        assertEquals(0f, posY, 0.0001f)

        // Full tilt along -X (orientation = -pi/2) -> (-1, 0)
        val (negX, negY) = StylusTiltConverter.computeNormalizedTilt((PI / 2.0).toFloat(), (-PI / 2.0).toFloat())
        assertEquals(-1f, negX, 0.0001f)
        assertEquals(0f, negY, 0.0001f)

        // 30-degree tilt (sin(pi/6) = 0.5) toward +X -> (0.5, 0)
        val (halfX, halfY) = StylusTiltConverter.computeNormalizedTilt((PI / 6.0).toFloat(), (PI / 2.0).toFloat())
        assertEquals(0.5f, halfX, 0.0001f)
        assertEquals(0f, halfY, 0.0001f)

        // Non-finite values clamp safely to (0, 0)
        val (nanX, nanY) = StylusTiltConverter.computeNormalizedTilt(Float.NaN, Float.POSITIVE_INFINITY)
        assertEquals(0f, nanX, 0.0001f)
        assertEquals(0f, nanY, 0.0001f)
    }

    @Test
    fun buildsFrozenStylusBitmaskFlagsAndNormalizesPressure() {
        assertEquals(
            0x01,
            StylusTiltConverter.buildFlags(isContact = true, isHover = false, isBarrelPressed = false, isEraser = false)
        )
        assertEquals(
            0x02,
            StylusTiltConverter.buildFlags(isContact = false, isHover = true, isBarrelPressed = false, isEraser = false)
        )
        assertEquals(
            0x01 or 0x04 or 0x08,
            StylusTiltConverter.buildFlags(isContact = true, isHover = false, isBarrelPressed = true, isEraser = true)
        )

        assertEquals(0.75f, StylusTiltConverter.normalizePressure(0.75f, isContact = true), 0.0001f)
        assertEquals(1.0f, StylusTiltConverter.normalizePressure(1.8f, isContact = true), 0.0001f)
        assertEquals(0.0f, StylusTiltConverter.normalizePressure(-0.2f, isContact = true), 0.0001f)
        assertEquals(0.0f, StylusTiltConverter.normalizePressure(0.9f, isContact = false), 0.0001f)
        assertEquals(0.0f, StylusTiltConverter.normalizePressure(Float.NaN, isContact = true), 0.0001f)
    }
}
