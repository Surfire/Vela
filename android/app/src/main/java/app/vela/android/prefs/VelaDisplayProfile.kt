package app.vela.android.prefs

import kotlin.math.abs
import kotlin.math.roundToInt

enum class DisplayZoomPreset(val key: String, val label: String) {
    COMFORT("comfort", "舒适大字"),
    STANDARD("standard", "标准"),
    COMPACT("compact", "精细");

    companion object {
        fun fromKey(key: String?): DisplayZoomPreset =
            entries.firstOrNull { it.key == key } ?: STANDARD
    }
}

enum class DeviceFormFactor {
    PHONE,
    FOLDABLE,
    TABLET
}

data class TargetDisplaySpec(
    val pixelWidth: Int,
    val pixelHeight: Int,
    val scale: Int = 2,
    val isPortrait: Boolean,
    val formFactor: DeviceFormFactor
)

/**
 * Pure-Kotlin adaptive virtual display calculator for Phone, Foldable, and Tablet devices.
 * Always targets @2x HiDPI with 16px-aligned dimensions, aspect-matched to the live container
 * and clamped within [720x1280 .. 2400x3840] (or transposed for landscape).
 */
object VelaDisplayProfile {
    const val MIN_SHORT_PX = 720
    const val MIN_LONG_PX = 1280
    const val MAX_SHORT_PX = 2400
    const val MAX_LONG_PX = 3840
    const val DEFAULT_SCALE = 2
    const val GEOMETRY_CHANGE_THRESHOLD = 0.10f

    fun classifyFormFactor(widthPx: Int, heightPx: Int, density: Float): DeviceFormFactor {
        val safeW = widthPx.coerceAtLeast(1)
        val safeH = heightPx.coerceAtLeast(1)
        val safeDensity = if (density.isFinite() && density > 0f) density else 1f
        val shortestPx = minOf(safeW, safeH)
        val longestPx = maxOf(safeW, safeH)
        val shortestDp = shortestPx / safeDensity
        val aspectRatio = longestPx.toFloat() / shortestPx.toFloat()
        return when {
            shortestDp < 600f -> DeviceFormFactor.PHONE
            aspectRatio <= 1.35f -> DeviceFormFactor.FOLDABLE
            else -> DeviceFormFactor.TABLET
        }
    }

    fun targetShortLogicalPt(formFactor: DeviceFormFactor, preset: DisplayZoomPreset): Int =
        when (formFactor) {
            DeviceFormFactor.PHONE -> when (preset) {
                DisplayZoomPreset.COMFORT -> 448
                DisplayZoomPreset.STANDARD -> 528
                DisplayZoomPreset.COMPACT -> 624
            }
            DeviceFormFactor.FOLDABLE -> when (preset) {
                DisplayZoomPreset.COMFORT -> 720
                DisplayZoomPreset.STANDARD -> 840
                DisplayZoomPreset.COMPACT -> 960
            }
            DeviceFormFactor.TABLET -> when (preset) {
                DisplayZoomPreset.COMFORT -> 820
                DisplayZoomPreset.STANDARD -> 960
                DisplayZoomPreset.COMPACT -> 1120
            }
        }

    fun computeTargetVirtualDisplay(
        containerW: Int,
        containerH: Int,
        density: Float,
        preset: DisplayZoomPreset
    ): TargetDisplaySpec {
        val safeW = if (containerW > 0) containerW else 1080
        val safeH = if (containerH > 0) containerH else 2400
        val isPortrait = safeH >= safeW
        val formFactor = classifyFormFactor(safeW, safeH, density)

        val shortContainer = minOf(safeW, safeH).toDouble()
        val longContainer = maxOf(safeW, safeH).toDouble()
        val aspectRatio = longContainer / shortContainer

        val baseShortPx = targetShortLogicalPt(formFactor, preset) * DEFAULT_SCALE.toDouble()
        var shortPx = baseShortPx
        var longPx = baseShortPx * aspectRatio

        // Enforce minimum dimensions proportionally first so aspect ratio stays intact.
        val upScale = maxOf(1.0, MIN_SHORT_PX / shortPx, MIN_LONG_PX / longPx)
        if (upScale > 1.0) {
            shortPx *= upScale
            longPx *= upScale
        }

        // Enforce maximum dimensions proportionally so we never exceed 3840x2400.
        val downScale = minOf(1.0, MAX_SHORT_PX / shortPx, MAX_LONG_PX / longPx)
        if (downScale < 1.0) {
            shortPx *= downScale
            longPx *= downScale
        }

        val alignedShort = align16(shortPx, MIN_SHORT_PX, MAX_SHORT_PX)
        val alignedLong = align16(longPx, MIN_LONG_PX, MAX_LONG_PX)

        val pixelWidth = if (isPortrait) alignedShort else alignedLong
        val pixelHeight = if (isPortrait) alignedLong else alignedShort

        return TargetDisplaySpec(
            pixelWidth = pixelWidth,
            pixelHeight = pixelHeight,
            scale = DEFAULT_SCALE,
            isPortrait = isPortrait,
            formFactor = formFactor
        )
    }

    /**
     * Returns true when container geometry has changed meaningfully (>10% in width, height,
     * or aspect ratio, or crossed portrait/landscape boundary) — covering Foldable fold/unfold
     * and Tablet split-screen resizes without reacting to tiny system inset jitter.
     */
    fun hasMeaningfulGeometryChange(
        prevW: Int,
        prevH: Int,
        newW: Int,
        newH: Int,
        threshold: Float = GEOMETRY_CHANGE_THRESHOLD
    ): Boolean {
        if (prevW <= 0 || prevH <= 0 || newW <= 0 || newH <= 0) return false
        val prevPortrait = prevH >= prevW
        val newPortrait = newH >= newW
        if (prevPortrait != newPortrait) return true

        val widthDelta = abs(newW - prevW).toFloat() / prevW.toFloat()
        val heightDelta = abs(newH - prevH).toFloat() / prevH.toFloat()
        val prevAspect = prevW.toFloat() / prevH.toFloat()
        val newAspect = newW.toFloat() / newH.toFloat()
        val aspectDelta = abs(newAspect - prevAspect) / prevAspect

        return widthDelta > threshold || heightDelta > threshold || aspectDelta > threshold
    }

    private fun align16(value: Double, min: Int, max: Int): Int {
        val rounded = (value / 16.0).roundToInt() * 16
        return rounded.coerceIn(min, max)
    }
}
