package app.vela.android.video

import kotlin.math.roundToInt

/**
 * Single source of truth for centered aspect-ratio FIT video viewport geometry.
 * Pure Kotlin (zero Android framework dependencies) so layout, still-frame alignment,
 * touch coordinate inverse mapping, and JVM unit tests share identical math.
 */
data class VideoViewportRect(
    val left: Int,
    val top: Int,
    val width: Int,
    val height: Int
) {
    val right: Int get() = left + width
    val bottom: Int get() = top + height
    val isValid: Boolean get() = width > 0 && height > 0

    /**
     * Maps container-space pixel coordinates (x, y) into clamped normalized [0, 1]
     * remote display coordinates.
     */
    fun mapTouchToNormalized(x: Float, y: Float): Pair<Float, Float> {
        if (!isValid) return 0f to 0f
        val nx = ((x - left.toFloat()) / width.toFloat()).coerceIn(0f, 1f)
        val ny = ((y - top.toFloat()) / height.toFloat()).coerceIn(0f, 1f)
        return nx to ny
    }

    fun contains(x: Float, y: Float): Boolean {
        if (!isValid) return false
        return x >= left.toFloat() &&
            x <= right.toFloat() &&
            y >= top.toFloat() &&
            y <= bottom.toFloat()
    }

    companion object {
        /**
         * Computes the centered aspect-ratio FIT rectangle for a remote frame of
         * (remoteW x remoteH) inside a container of (containerW x containerH).
         * Falls back gracefully to (0, 0, containerW, containerH) when remote dimensions <= 0.
         */
        fun computeFitRect(
            containerW: Int,
            containerH: Int,
            remoteW: Int,
            remoteH: Int
        ): VideoViewportRect {
            if (containerW <= 0 || containerH <= 0) {
                return VideoViewportRect(0, 0, maxOf(0, containerW), maxOf(0, containerH))
            }
            if (remoteW <= 0 || remoteH <= 0) {
                return VideoViewportRect(0, 0, containerW, containerH)
            }

            val containerCross = containerW.toLong() * remoteH.toLong()
            val remoteCross = containerH.toLong() * remoteW.toLong()

            val fitW: Int
            val fitH: Int
            if (containerCross > remoteCross) {
                // Container is wider than remote aspect -> pillarbox (left/right bars)
                fitH = containerH
                fitW = (containerH.toDouble() * remoteW.toDouble() / remoteH.toDouble())
                    .roundToInt()
                    .coerceIn(1, containerW)
            } else if (containerCross < remoteCross) {
                // Container is taller than remote aspect -> letterbox (top/bottom bars)
                fitW = containerW
                fitH = (containerW.toDouble() * remoteH.toDouble() / remoteW.toDouble())
                    .roundToInt()
                    .coerceIn(1, containerH)
            } else {
                fitW = containerW
                fitH = containerH
            }

            val left = (containerW - fitW) / 2
            val top = (containerH - fitH) / 2
            return VideoViewportRect(left = left, top = top, width = fitW, height = fitH)
        }

        /**
         * Computes the upward pixel translation (`>= 0f`) needed so a text input located at
         * normalized vertical position `focusYNorm` inside `viewport` remains clearly visible
         * above the soft keyboard (`imeBottomInsetPx`) with `clearancePx` breathing room.
         * Allows letterboxed viewports (`viewport.top > 0`) to glide upward into top letterbox
         * space so bottom inputs remain unobstructed.
         * Returns `0f` when the keyboard is closed or the input is already above the keyboard.
         */
        fun computeImeShiftYPx(
            viewport: VideoViewportRect,
            containerHeight: Int,
            imeBottomInsetPx: Int,
            focusYNorm: Float,
            clearancePx: Int
        ): Float {
            if (imeBottomInsetPx <= 0 || !viewport.isValid || containerHeight <= 0) return 0f
            val clampedY = focusYNorm.coerceIn(0f, 1f)
            val focusYPx = viewport.top.toFloat() + clampedY * viewport.height.toFloat()
            val safeClearance = clearancePx.coerceAtLeast(0)
            val visibleBottom = (containerHeight - imeBottomInsetPx - safeClearance)
                .coerceAtLeast(0)
                .toFloat()
            if (focusYPx <= visibleBottom) return 0f
            return (focusYPx - visibleBottom).coerceIn(0f, imeBottomInsetPx.toFloat())
        }

        /**
         * Computes the effective soft-keyboard overlap in pixels on the video root container,
         * unifying Android 11+ `WindowInsets.Type.ime()`, Android 10 (`allowVisibleFrameFallback = true`)
         * visible-frame fallback, display-cutout top offsets, and `adjustResize` (preventing
         * double-shifting when the OS already shrank the container above the keyboard).
         *
         * IMPORTANT: On Android 11+ (API 30+), `allowVisibleFrameFallback` MUST be `false` when
         * `WindowInsetsCompat` is available — OEM ROMs (e.g. vivo OriginOS) can leave `visibleFrame`
         * stale after `HIDE_SOFT_INPUT_FROM_IME`, which would otherwise re-lock viewport shift non-zero!
         */
        fun computeEffectiveImeOverlapPx(
            decorHeight: Int,
            rootTopInWindow: Int,
            rootHeight: Int,
            rawImeBottomPx: Int,
            visibleFrameBottomPx: Int,
            navBarBottomPx: Int,
            allowVisibleFrameFallback: Boolean = false
        ): Int {
            if (decorHeight <= 0 || rootHeight <= 0) return 0
            val effectiveWindowImeBottom = if (rawImeBottomPx > 0) {
                rawImeBottomPx
            } else if (allowVisibleFrameFallback) {
                val frameHeightDiff = (decorHeight - visibleFrameBottomPx - navBarBottomPx.coerceAtLeast(0))
                    .coerceAtLeast(0)
                if (visibleFrameBottomPx in 1 until decorHeight &&
                    frameHeightDiff > (decorHeight * 0.15f).toInt()
                ) {
                    frameHeightDiff
                } else {
                    0
                }
            } else {
                0
            }
            if (effectiveWindowImeBottom <= 0) return 0

            val keyboardTopInWindow = (decorHeight - effectiveWindowImeBottom).coerceAtLeast(0)
            val rootBottomInWindow = rootTopInWindow + rootHeight
            return (rootBottomInWindow - keyboardTopInWindow).coerceIn(0, effectiveWindowImeBottom)
        }
    }
}
