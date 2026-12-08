package app.vela.android.input

import android.view.MotionEvent
import kotlin.math.cos
import kotlin.math.sin

/**
 * Pure JVM-testable converter for Android Stylus / Eraser events into the frozen
 * Vela v0.3 binary FastInput Stylus format (`op = 4`).
 */
object StylusTiltConverter {
    const val FLAG_CONTACT: Int = 0x01
    const val FLAG_HOVER: Int = 0x02
    const val FLAG_BARREL: Int = 0x04
    const val FLAG_ERASER: Int = 0x08

    fun isStylusToolType(toolType: Int): Boolean =
        toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER

    /**
     * Converts Android `AXIS_TILT` (radians from vertical, `[0, pi/2]`) and
     * `AXIS_ORIENTATION` (radians clockwise from -Y/up, `[-pi, pi]`) into normalized
     * `(tiltX, tiltY)` in `[-1.0, 1.0]`:
     *   `tiltX = sin(tilt) * sin(orientation)`
     *   `tiltY = sin(tilt) * cos(orientation)`
     */
    fun computeNormalizedTilt(tiltRad: Float, orientationRad: Float): Pair<Float, Float> {
        if (!tiltRad.isFinite() || !orientationRad.isFinite()) return 0f to 0f
        val sinTilt = sin(tiltRad.toDouble())
        val rawX = (sinTilt * sin(orientationRad.toDouble())).toFloat().coerceIn(-1f, 1f)
        val rawY = (sinTilt * cos(orientationRad.toDouble())).toFloat().coerceIn(-1f, 1f)
        val cleanX = if (rawX == 0f) 0f else rawX
        val cleanY = if (rawY == 0f) 0f else rawY
        return cleanX to cleanY
    }

    fun normalizePressure(rawPressure: Float, isContact: Boolean): Float {
        if (!isContact || !rawPressure.isFinite()) return 0f
        return rawPressure.coerceIn(0f, 1f)
    }

    fun buildFlags(
        isContact: Boolean,
        isHover: Boolean,
        isBarrelPressed: Boolean,
        isEraser: Boolean
    ): Int {
        var flags = 0
        if (isContact) flags = flags or FLAG_CONTACT
        if (isHover) flags = flags or FLAG_HOVER
        if (isBarrelPressed) flags = flags or FLAG_BARREL
        if (isEraser) flags = flags or FLAG_ERASER
        return flags
    }
}
