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

/**
 * Pure JVM-testable lifecycle tracker for Android `WindowInsetsAnimationCompat` + `onApplyWindowInsets`.
 *
 * Solves three OEM ROM / Android 14–17 races that previously left `SurfaceView` or viewport touch
 * mapping shifted after closing the soft keyboard:
 * 1. Overlapping IME animations (`PHASE_CLIENT_ON_CONTROLS_CHANGED` cancellations) tracked by
 *    per-animation token identity instead of a single boolean.
 * 2. Dropped `onEnd` callbacks recovered deterministically after [ANIM_STALE_TIMEOUT_MS] both via
 *    a scheduled watchdog and via zero-cost touch-time self-healing.
 * 3. `onApplyWindowInsets(ime=0)` delivered between `onPrepare` and `onStart` followed by a stale
 *    `rootWindowInsets` read in `onEnd`, resolved by post-end settle checks.
 */
internal class ImeViewportSyncState {
    enum class ApplyDecision {
        APPLY_ANIMATE,
        APPLY_IMMEDIATE,
        DEFER_TO_ANIMATION
    }

    private val activeAnimTokens = LinkedHashSet<Int>()
    private var lastAnimEventMs: Long = Long.MIN_VALUE
    private var lastAnimEndMs: Long = Long.MIN_VALUE

    val isAnimationActive: Boolean
        get() = activeAnimTokens.isNotEmpty()

    fun isAnimationFresh(nowMs: Long): Boolean {
        if (activeAnimTokens.isEmpty()) return false
        val last = lastAnimEventMs
        if (last == Long.MIN_VALUE) return false
        return (nowMs - last) in 0L..ANIM_STALE_TIMEOUT_MS
    }

    fun onAnimationPrepare(token: Int, nowMs: Long) {
        activeAnimTokens.add(token)
        lastAnimEventMs = nowMs
    }

    fun onAnimationProgress(nowMs: Long) {
        if (activeAnimTokens.isNotEmpty()) {
            lastAnimEventMs = nowMs
        }
    }

    /**
     * Marks an IME animation finished. Returns `true` when all active IME animations have finished
     * and the caller should reconcile against authoritative `rootWindowInsets` + schedule settle.
     */
    fun onAnimationEnd(token: Int, nowMs: Long): Boolean {
        activeAnimTokens.remove(token)
        lastAnimEventMs = nowMs
        if (activeAnimTokens.isEmpty()) {
            lastAnimEndMs = nowMs
            return true
        }
        return false
    }

    /**
     * Clears any stale animation tokens whose `onEnd` was dropped by the OS/OEM IME controller.
     * Returns `true` if stale tokens were cleared.
     */
    fun expireStaleAnimations(nowMs: Long): Boolean {
        if (activeAnimTokens.isEmpty()) return false
        if (!isAnimationFresh(nowMs)) {
            activeAnimTokens.clear()
            return true
        }
        return false
    }

    fun onApplyWindowInsets(imeReportedVisible: Boolean, rawImeBottomPx: Int, nowMs: Long): ApplyDecision {
        expireStaleAnimations(nowMs)
        if (activeAnimTokens.isNotEmpty()) {
            return ApplyDecision.DEFER_TO_ANIMATION
        }
        val recentlyEnded = lastAnimEndMs != Long.MIN_VALUE && (nowMs - lastAnimEndMs) in 0L..POST_ANIM_SETTLE_MS
        return if ((!imeReportedVisible && rawImeBottomPx <= 0) || recentlyEnded) {
            ApplyDecision.APPLY_IMMEDIATE
        } else {
            ApplyDecision.APPLY_ANIMATE
        }
    }

    fun resolveRawImeBottomPx(
        apiAtLeastR: Boolean,
        imeReportedVisible: Boolean,
        rawInsetsBottomPx: Int,
        nowMs: Long
    ): Int {
        expireStaleAnimations(nowMs)
        return if (apiAtLeastR && activeAnimTokens.isEmpty() && !imeReportedVisible) {
            0
        } else {
            rawInsetsBottomPx.coerceAtLeast(0)
        }
    }

    /**
     * Touch-time self-healing predicate: when the OS reports the IME hidden (`!rootImeVisible`)
     * and no fresh IME animation is running, any non-zero shift or view `translationY` must be
     * snapped immediately back to `0f` so pointer coordinates can never stay permanently offset.
     */
    fun shouldSelfHealOnUserInput(
        apiAtLeastR: Boolean,
        rootImeVisible: Boolean,
        rootImeBottomPx: Int,
        currentShiftY: Float,
        surfaceTranslationY: Float,
        cursorTranslationY: Float,
        nowMs: Long
    ): Boolean {
        if (!apiAtLeastR) return false
        val hasResidualShift = currentShiftY != 0f || surfaceTranslationY != 0f || cursorTranslationY != 0f
        if (!hasResidualShift) return false
        expireStaleAnimations(nowMs)
        if (activeAnimTokens.isNotEmpty()) return false
        return !rootImeVisible && rootImeBottomPx <= 0
    }

    fun reset() {
        activeAnimTokens.clear()
        lastAnimEventMs = Long.MIN_VALUE
        lastAnimEndMs = Long.MIN_VALUE
    }

    companion object {
        const val ANIM_STALE_TIMEOUT_MS: Long = 450L
        const val POST_ANIM_SETTLE_MS: Long = 250L
    }
}

/**
 * Pure JVM-testable policy preventing host `TextInputFocus` probes and non-editable taps from
 * yanking the zoomed/panned viewport up and down while the soft keyboard is already open.
 */
internal object ImeViewportShiftPolicy {
    const val SHIFT_HYSTERESIS_DP = 16f

    fun shouldApplyTextFocusShift(
        imeVisible: Boolean,
        focusActive: Boolean,
        currentShiftPx: Float,
        targetShiftPx: Float,
        hysteresisPx: Float
    ): Boolean {
        if (!focusActive) return false
        if (!imeVisible) return true
        val safeHysteresis = if (hysteresisPx.isFinite() && hysteresisPx >= 0f) hysteresisPx else 0f
        return kotlin.math.abs(targetShiftPx - currentShiftPx) >= safeHysteresis
    }
}

/**
 * Pure JVM-testable converter mapping trackpad relative pointer deltas `(dx, dy)` into the
 * exact normalized `[0, 1]` screen fraction moved by the remote host, so local cursor prediction
 * matches the host 1:1 instead of drifting by `viewportPx / hostLogicalPt` (e.g. 2.38x on HiDPI Mac).
 *
 * - macOS hosts apply `(dx, dy)` in CoreGraphics logical points (`remoteWidth / remoteScale`).
 * - Windows hosts apply `(dx, dy)` in Win32 physical desktop pixels (`remoteWidth`, `remoteHeight`).
 */
internal object RemotePointerDeltaSpace {
    fun computeNormalizedDelta(
        dx: Float,
        dy: Float,
        hostOs: String,
        remoteWidth: Int,
        remoteHeight: Int,
        remoteScale: Int,
        viewportWidth: Int,
        viewportHeight: Int
    ): Pair<Float, Float> {
        if (!dx.isFinite() || !dy.isFinite()) return 0f to 0f
        val isMacOs = hostOs.trim().equals("macos", ignoreCase = true) ||
            hostOs.trim().equals("darwin", ignoreCase = true) ||
            hostOs.trim().isEmpty()
        val denomW: Float
        val denomH: Float
        if (remoteWidth > 0 && remoteHeight > 0) {
            if (isMacOs) {
                val safeScale = remoteScale.coerceIn(1, 4).toFloat()
                denomW = (remoteWidth.toFloat() / safeScale).coerceAtLeast(1f)
                denomH = (remoteHeight.toFloat() / safeScale).coerceAtLeast(1f)
            } else {
                denomW = remoteWidth.toFloat().coerceAtLeast(1f)
                denomH = remoteHeight.toFloat().coerceAtLeast(1f)
            }
        } else if (viewportWidth > 0 && viewportHeight > 0) {
            denomW = viewportWidth.toFloat()
            denomH = viewportHeight.toFloat()
        } else {
            return 0f to 0f
        }
        return (dx / denomW) to (dy / denomH)
    }
}
