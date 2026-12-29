package app.vela.android.input

import android.os.Handler
import android.os.Looper
import android.view.Choreographer
import android.view.MotionEvent
import app.vela.android.video.VideoViewportRect
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.hypot
import kotlin.math.pow

/**
 * Pure JVM-testable time-adaptive EMA velocity filter eliminating Android touch `dt` jitter
 * spikes (e.g. alternating 4ms/8ms/12ms samples) before mapping finger velocity onto the
 * nonlinear pointer acceleration S-curve.
 */
internal class TouchpadVelocityFilter(
    private val tauMs: Float = DEFAULT_TAU_MS,
    private val maxGapResetMs: Long = MAX_GAP_RESET_MS
) {
    private var initialized = false
    private var smoothedVelocityDpPerSec = 0f
    private var lastSampleTimeMs = Long.MIN_VALUE

    fun reset() {
        initialized = false
        smoothedVelocityDpPerSec = 0f
        lastSampleTimeMs = Long.MIN_VALUE
    }

    fun filter(distDp: Float, dtMs: Long, eventTimeMs: Long = Long.MIN_VALUE): Float {
        if (!distDp.isFinite() || distDp <= 0f) {
            return smoothedVelocityDpPerSec
        }
        val clampedDtMs = dtMs.coerceIn(TouchpadPhysics.MIN_DT_MS, TouchpadPhysics.MAX_DT_MS)
        val rawVel = distDp / (clampedDtMs / 1000f)
        val gapExpired = eventTimeMs != Long.MIN_VALUE &&
            lastSampleTimeMs != Long.MIN_VALUE &&
            (eventTimeMs - lastSampleTimeMs) > maxGapResetMs
        if (!initialized || gapExpired) {
            smoothedVelocityDpPerSec = rawVel
            initialized = true
        } else {
            val alpha = (1.0 - exp(-clampedDtMs.toDouble() / tauMs.toDouble())).toFloat()
                .coerceIn(0.05f, 1f)
            smoothedVelocityDpPerSec += (rawVel - smoothedVelocityDpPerSec) * alpha
        }
        if (eventTimeMs != Long.MIN_VALUE) {
            lastSampleTimeMs = eventTimeMs
        }
        return smoothedVelocityDpPerSec
    }

    companion object {
        const val DEFAULT_TAU_MS: Float = 22f
        const val MAX_GAP_RESET_MS: Long = 80L
    }
}

/**
 * Pure JVM-testable DPI & frame-time (`dt`) normalized trackpad physics.
 * Guarantees consistent pointer feel across 60Hz/90Hz/120Hz touch sampling and across
 * 1.5x tablets, 2.5x foldables, and 3.5x phones using a smooth cubic S-curve gain.
 */
internal object TouchpadPhysics {
    const val TOUCH_SLOP_DP = 6f
    const val POINTER_MOVE_SLOP_DP = 3.0f
    const val TAP_DRAG_SLOP_DP = 24f
    const val SCROLL_DEADZONE_DP = 1.5f
    const val SCROLL_BASE_SCALE = 1.4f
    const val REFERENCE_DENSITY = 2.625f
    const val MIN_GAIN = 0.72f
    const val MAX_GAIN = 2.35f
    const val SLOW_VELOCITY_DP_PER_SEC = 80f
    const val FAST_VELOCITY_DP_PER_SEC = 700f
    const val MIN_DT_MS = 4L
    const val MAX_DT_MS = 50L
    const val MOMENTUM_BASE_DECAY_PER_16MS = 0.90

    fun safeDensity(density: Float): Float =
        if (density.isFinite() && density > 0.25f) density else 1f

    fun touchSlopPx(density: Float): Float = TOUCH_SLOP_DP * safeDensity(density)

    fun pointerMoveSlopPx(density: Float): Float = POINTER_MOVE_SLOP_DP * safeDensity(density)

    fun tapDragSlopPx(density: Float): Float = TAP_DRAG_SLOP_DP * safeDensity(density)

    fun scrollDeadzonePx(density: Float): Float = SCROLL_DEADZONE_DP * safeDensity(density)

    /**
     * Smoothstep S-curve gain mapped from physical finger velocity (`dp/s`) to `[MIN_GAIN, MAX_GAIN]`.
     */
    fun computeGainForVelocity(velocityDpPerSec: Float): Float {
        if (!velocityDpPerSec.isFinite() || velocityDpPerSec <= SLOW_VELOCITY_DP_PER_SEC) {
            return MIN_GAIN
        }
        val t = ((velocityDpPerSec - SLOW_VELOCITY_DP_PER_SEC) /
            (FAST_VELOCITY_DP_PER_SEC - SLOW_VELOCITY_DP_PER_SEC)).coerceIn(0f, 1f)
        val smooth = t * t * (3f - 2f * t)
        return MIN_GAIN + (MAX_GAIN - MIN_GAIN) * smooth
    }

    /**
     * Allocation-free scale factor mapped from a pre-filtered physical velocity (`dp/s`).
     */
    fun computePointerScaleForVelocity(
        velocityDpPerSec: Float,
        density: Float,
        pointerSpeed: Float = TouchpadTuningConfig.DEFAULT_SPEED
    ): Float {
        val d = safeDensity(density)
        val gain = computeGainForVelocity(velocityDpPerSec)
        val speed = TouchpadTuningConfig.sanitizeSpeed(pointerSpeed)
        return (REFERENCE_DENSITY / d) * gain * speed
    }

    /**
     * Allocation-free DPI + `dt` + speed multiplier scale factor for relative pointer motion.
     * Returns `0f` when input motion is non-finite or zero.
     */
    fun computePointerScale(
        dxPx: Float,
        dyPx: Float,
        dtMs: Long,
        density: Float,
        pointerSpeed: Float = TouchpadTuningConfig.DEFAULT_SPEED
    ): Float {
        if (!dxPx.isFinite() || !dyPx.isFinite() || (dxPx == 0f && dyPx == 0f)) {
            return 0f
        }
        val d = safeDensity(density)
        val clampedDtMs = dtMs.coerceIn(MIN_DT_MS, MAX_DT_MS)
        val distDp = hypot(dxPx.toDouble(), dyPx.toDouble()).toFloat() / d
        val velocityDpPerSec = distDp / (clampedDtMs / 1000f)
        return computePointerScaleForVelocity(velocityDpPerSec, d, pointerSpeed)
    }

    /**
     * Normalizes raw pixel motion `(dxPx, dyPx)` over `dtMs` at `density` into smooth,
     * DPI- and refresh-rate-invariant relative pointer deltas.
     */
    fun computePointerDelta(
        dxPx: Float,
        dyPx: Float,
        dtMs: Long,
        density: Float,
        pointerSpeed: Float = TouchpadTuningConfig.DEFAULT_SPEED
    ): Pair<Float, Float> {
        val scale = computePointerScale(dxPx, dyPx, dtMs, density, pointerSpeed)
        if (scale == 0f) return 0f to 0f
        return (dxPx * scale) to (dyPx * scale)
    }

    /**
     * Allocation-free scroll scale factor applying density normalization, speed tuning, and
     * natural vs classic scroll direction sign.
     */
    fun computeScrollScale(
        density: Float,
        scrollSpeed: Float = TouchpadTuningConfig.DEFAULT_SPEED,
        naturalScroll: Boolean = true
    ): Float {
        val d = safeDensity(density)
        val speed = TouchpadTuningConfig.sanitizeSpeed(scrollSpeed)
        val sign = if (naturalScroll) 1f else -1f
        return SCROLL_BASE_SCALE * (REFERENCE_DENSITY / d) * speed * sign
    }

    /**
     * Frame-rate-independent momentum decay factor for a Choreographer frame delta `dtMs`.
     */
    fun computeMomentumDecay(dtMs: Float): Float {
        val clamped = dtMs.coerceIn(1f, 40f)
        return MOMENTUM_BASE_DECAY_PER_16MS.pow(clamped / 16.667).toFloat()
    }
}

/**
 * Pure JVM-testable palm-rejection guard suppressing incidental hand/palm finger touches
 * within [windowMs] (default 150ms) of active stylus hover or contact.
 */
internal class StylusPalmRejectionGuard(
    private val windowMs: Long = DEFAULT_WINDOW_MS
) {
    private var lastStylusTimeMs: Long = Long.MIN_VALUE
    private var stylusActive: Boolean = false

    fun recordStylusActivity(eventTimeMs: Long, inContactOrHover: Boolean) {
        lastStylusTimeMs = eventTimeMs
        stylusActive = inContactOrHover
    }

    fun shouldRejectFinger(eventTimeMs: Long): Boolean {
        if (stylusActive) return true
        val last = lastStylusTimeMs
        if (last == Long.MIN_VALUE) return false
        val elapsed = eventTimeMs - last
        return elapsed in 0L..windowMs
    }

    fun reset() {
        lastStylusTimeMs = Long.MIN_VALUE
        stylusActive = false
    }

    companion object {
        const val DEFAULT_WINDOW_MS: Long = 150L
    }
}

/**
 * Pure JVM-testable classifier for 3-finger horizontal macOS Space switching.
 * Strictly requires horizontal dominance (`|dx| > 1.8 * |dy|` and `|dx| >= thresholdPx`)
 * and latches vertical/diagonal rejection so Chinese ROM 3-finger screenshot / split-screen
 * gestures are never intercepted or misinterpreted.
 */
internal class ThreeFingerSpaceSwipeClassifier(private val density: Float = 1f) {
    private var active = false
    private var anchorX = 0f
    private var anchorY = 0f
    private var triggered = false
    private var rejected = false

    val isRejected: Boolean
        get() = rejected

    val isTriggered: Boolean
        get() = triggered

    private fun dpToPx(dp: Float): Float = dp * TouchpadPhysics.safeDensity(density)

    fun reset() {
        active = false
        anchorX = 0f
        anchorY = 0f
        triggered = false
        rejected = false
    }

    fun start(cx: Float, cy: Float) {
        active = true
        anchorX = cx
        anchorY = cy
        triggered = false
        rejected = false
    }

    fun onMove(cx: Float, cy: Float): Int? {
        if (!active || triggered || rejected) return null
        val dx = cx - anchorX
        val dy = cy - anchorY
        val absDx = abs(dx)
        val absDy = abs(dy)
        val triggerThresholdPx = dpToPx(SWIPE_THRESHOLD_DP)
        val verticalRejectPx = dpToPx(VERTICAL_REJECT_DP)

        if (absDy >= verticalRejectPx && absDx <= HORIZONTAL_DOMINANCE_RATIO * absDy) {
            rejected = true
            return null
        }

        val direction = classifyHorizontalSwipe(dx, dy, triggerThresholdPx)
        if (direction != null) {
            triggered = true
        }
        return direction
    }

    companion object {
        const val SWIPE_THRESHOLD_DP = 56f
        const val VERTICAL_REJECT_DP = 20f
        const val HORIZONTAL_DOMINANCE_RATIO = 1.8f

        fun classifyHorizontalSwipe(dx: Float, dy: Float, thresholdPx: Float): Int? {
            val absDx = abs(dx)
            val absDy = abs(dy)
            if (absDx < thresholdPx) return null
            if (absDx <= HORIZONTAL_DOMINANCE_RATIO * absDy) return null
            return if (dx < 0f) +1 else -1
        }
    }
}

/**
 * Pure JVM-testable 4-way directional workspace swipe + short-tap Middle Click classifier.
 * Shared by both [GesturePreset.MAC_NATIVE] 3-finger workspace gestures and
 * [GesturePreset.CHORDED_MODIFIER] 2nd-finger workspace gestures.
 */
internal class WorkspaceSwipeClassifier(
    private val density: Float = 1f,
    private val swipeThresholdDp: Float = DEFAULT_SWIPE_THRESHOLD_DP,
    private val tapSlopDp: Float = DEFAULT_TAP_SLOP_DP,
    private val dominanceRatio: Float = DEFAULT_DOMINANCE_RATIO,
    private val maxTapDurationMs: Long = MAX_TAP_DURATION_MS
) {
    private var active = false
    private var anchorX = 0f
    private var anchorY = 0f
    private var startTimeMs = 0L
    private var maxDistPx = 0f
    private var triggered = false

    val isActive: Boolean
        get() = active

    val isTriggered: Boolean
        get() = triggered

    val exceededTapSlop: Boolean
        get() = maxDistPx >= dpToPx(tapSlopDp)

    private fun dpToPx(dp: Float): Float = dp * TouchpadPhysics.safeDensity(density)

    fun reset() {
        active = false
        anchorX = 0f
        anchorY = 0f
        startTimeMs = 0L
        maxDistPx = 0f
        triggered = false
    }

    fun start(x: Float, y: Float, timeMs: Long) {
        active = true
        anchorX = x
        anchorY = y
        startTimeMs = timeMs
        maxDistPx = 0f
        triggered = false
    }

    fun onMove(x: Float, y: Float): RemoteDesktopGestureAction? {
        if (!active || triggered) return null
        val dx = x - anchorX
        val dy = y - anchorY
        val dist = hypot(dx.toDouble(), dy.toDouble()).toFloat()
        if (dist > maxDistPx) {
            maxDistPx = dist
        }
        val absDx = abs(dx)
        val absDy = abs(dy)
        val thresholdPx = dpToPx(swipeThresholdDp)

        val action = when {
            absDx >= thresholdPx && absDx > dominanceRatio * absDy -> {
                if (dx < 0f) {
                    RemoteDesktopGestureAction.SWITCH_SPACE_NEXT
                } else {
                    RemoteDesktopGestureAction.SWITCH_SPACE_PREV
                }
            }
            absDy >= thresholdPx && absDy > dominanceRatio * absDx -> {
                if (dy < 0f) {
                    RemoteDesktopGestureAction.MISSION_CONTROL
                } else {
                    RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE
                }
            }
            else -> null
        }

        if (action != null) {
            triggered = true
        }
        return action
    }

    fun onFinish(timeMs: Long): RemoteDesktopGestureAction? {
        if (!active || triggered) return null
        val elapsed = timeMs - startTimeMs
        if (elapsed in 0L until maxTapDurationMs && !exceededTapSlop) {
            triggered = true
            return RemoteDesktopGestureAction.MIDDLE_CLICK
        }
        return null
    }

    companion object {
        const val DEFAULT_SWIPE_THRESHOLD_DP = 56f
        const val CHORDED_SWIPE_THRESHOLD_DP = 48f
        const val DEFAULT_TAP_SLOP_DP = 12f
        const val CHORDED_TAP_SLOP_DP = 14f
        const val DEFAULT_DOMINANCE_RATIO = 1.6f
        const val MAX_TAP_DURATION_MS = 280L
    }
}

/**
 * Pure JVM-testable classifier distinguishing crisp 2-finger horizontal Back/Forward flicks
 * from normal vertical, diagonal, or slow horizontal scrolling in spreadsheets and timelines.
 */
internal class TwoFingerBackForwardClassifier(private val density: Float = 1f) {
    private var active = false
    private var anchorX = 0f
    private var anchorY = 0f
    private var startTimeMs = 0L
    private var maxAbsDy = 0f
    private var verticalLatched = false
    private var triggered = false

    val isTriggered: Boolean
        get() = triggered

    val isVerticalLatched: Boolean
        get() = verticalLatched

    private fun dpToPx(dp: Float): Float = dp * TouchpadPhysics.safeDensity(density)

    fun reset() {
        active = false
        anchorX = 0f
        anchorY = 0f
        startTimeMs = 0L
        maxAbsDy = 0f
        verticalLatched = false
        triggered = false
    }

    fun start(cx: Float, cy: Float, timeMs: Long) {
        active = true
        anchorX = cx
        anchorY = cy
        startTimeMs = timeMs
        maxAbsDy = 0f
        verticalLatched = false
        triggered = false
    }

    fun disqualify() {
        verticalLatched = true
    }

    fun onMove(cx: Float, cy: Float, timeMs: Long): RemoteDesktopGestureAction? {
        if (!active || triggered || verticalLatched) return null
        val dx = cx - anchorX
        val dy = cy - anchorY
        val absDx = abs(dx)
        val absDy = abs(dy)
        if (absDy > maxAbsDy) {
            maxAbsDy = absDy
        }

        val verticalLatchPx = dpToPx(VERTICAL_LATCH_DP)
        val verticalEarlyPx = dpToPx(VERTICAL_EARLY_CHECK_DP)
        if (absDy >= verticalLatchPx || (absDy >= verticalEarlyPx && absDy >= absDx)) {
            verticalLatched = true
            return null
        }

        val elapsedMs = timeMs - startTimeMs
        if (elapsedMs <= 0L || elapsedMs >= MAX_ELAPSED_MS) {
            return null
        }

        val thresholdPx = dpToPx(SWIPE_THRESHOLD_DP)
        if (absDx < thresholdPx) {
            return null
        }

        val effectiveDy = maxOf(absDy, maxAbsDy)
        if (absDx <= HORIZONTAL_DOMINANCE_RATIO * effectiveDy) {
            return null
        }

        val d = TouchpadPhysics.safeDensity(density)
        val absDxDp = absDx / d
        val velocityDpPerSec = absDxDp / (elapsedMs / 1000f)
        if (velocityDpPerSec < MIN_VELOCITY_DP_PER_SEC) {
            return null
        }

        triggered = true
        return if (dx > 0f) {
            RemoteDesktopGestureAction.NAVIGATE_BACK
        } else {
            RemoteDesktopGestureAction.NAVIGATE_FORWARD
        }
    }

    companion object {
        const val SWIPE_THRESHOLD_DP = 72f
        const val HORIZONTAL_DOMINANCE_RATIO = 2.4f
        const val MAX_ELAPSED_MS = 320L
        const val MIN_VELOCITY_DP_PER_SEC = 320f
        const val VERTICAL_LATCH_DP = 16f
        const val VERTICAL_EARLY_CHECK_DP = 10f
    }
}

/**
 * Pure JVM-testable detector for Chinese ROM 3-finger screenshot / split-screen interception.
 * Fires once per session/reset when [threshold] (default 2) consecutive 3-finger contacts end in
 * `ACTION_CANCEL` / `FLAG_CANCELED` without completing a 3-finger gesture.
 */
internal class ThreeFingerRomConflictDetector(
    private val threshold: Int = DEFAULT_CONSECUTIVE_CANCELS
) {
    private var consecutiveCancels: Int = 0
    private var notified: Boolean = false

    val cancelStreak: Int
        get() = consecutiveCancels

    val hasNotified: Boolean
        get() = notified

    fun recordThreeFingerCancel(): Boolean {
        consecutiveCancels += 1
        if (!notified && consecutiveCancels >= threshold) {
            notified = true
            return true
        }
        return false
    }

    fun recordThreeFingerSuccess() {
        consecutiveCancels = 0
    }

    fun reset() {
        consecutiveCancels = 0
        notified = false
    }

    companion object {
        const val DEFAULT_CONSECUTIVE_CANCELS = 2
    }
}

internal enum class TwoFingerGestureMode {
    UNDECIDED,
    SCROLL,
    PINCH
}

internal data class TwoFingerMoveResult(
    val mode: TwoFingerGestureMode,
    val pinchDelta: Float = 0f
)

/**
 * Pure JVM-testable classifier distinguishing 2-finger continuous pinch-to-zoom from 2-finger scroll.
 * - Pinch latches when `|spanDelta| > dpToPx(24f)` AND `|spanDelta| > 1.35 * centroidDist`.
 * - Once latched as PINCH, emits smooth continuous `pinchDelta` values proportional to span change
 *   (no jarring discrete quantization jumps) while suppressing 2-finger scroll.
 */
internal class TwoFingerPinchOrScrollClassifier(private val density: Float = 1f) {
    var mode: TwoFingerGestureMode = TwoFingerGestureMode.UNDECIDED
        private set

    private var active = false
    private var anchorX0 = 0f
    private var anchorY0 = 0f
    private var anchorX1 = 0f
    private var anchorY1 = 0f
    private var anchorCx = 0f
    private var anchorCy = 0f
    private var anchorSpan = 0f
    private var lastReportedSpan = 0f

    private fun dpToPx(dp: Float): Float = dp * TouchpadPhysics.safeDensity(density)

    fun reset() {
        active = false
        mode = TwoFingerGestureMode.UNDECIDED
        anchorX0 = 0f
        anchorY0 = 0f
        anchorX1 = 0f
        anchorY1 = 0f
        anchorCx = 0f
        anchorCy = 0f
        anchorSpan = 0f
        lastReportedSpan = 0f
    }

    fun start(x0: Float, y0: Float, x1: Float, y1: Float) {
        active = true
        mode = TwoFingerGestureMode.UNDECIDED
        anchorX0 = x0
        anchorY0 = y0
        anchorX1 = x1
        anchorY1 = y1
        anchorCx = (x0 + x1) * 0.5f
        anchorCy = (y0 + y1) * 0.5f
        anchorSpan = hypot((x1 - x0).toDouble(), (y1 - y0).toDouble()).toFloat()
        lastReportedSpan = anchorSpan
    }

    fun onMove(x0: Float, y0: Float, x1: Float, y1: Float): TwoFingerMoveResult {
        if (!active) return TwoFingerMoveResult(TwoFingerGestureMode.UNDECIDED)

        val cx = (x0 + x1) * 0.5f
        val cy = (y0 + y1) * 0.5f
        val currentSpan = hypot((x1 - x0).toDouble(), (y1 - y0).toDouble()).toFloat()
        val spanDeltaFromAnchor = currentSpan - anchorSpan
        val absSpanDelta = abs(spanDeltaFromAnchor)
        val centroidDist = hypot((cx - anchorCx).toDouble(), (cy - anchorCy).toDouble()).toFloat()

        val pinchTriggerPx = dpToPx(PINCH_TRIGGER_DP)
        val scrollTriggerPx = dpToPx(SCROLL_TRIGGER_DP)

        if (mode == TwoFingerGestureMode.UNDECIDED) {
            val dx0 = x0 - anchorX0
            val dy0 = y0 - anchorY0
            val dx1 = x1 - anchorX1
            val dy1 = y1 - anchorY1
            // Positive dot product means both fingers are moving in the same general direction
            // (unmistakably a 2-finger scroll even if one finger moves faster than the other).
            // Divergent/convergent pinch or 1-finger-anchored spread has dot <= 0.
            val fingerDot = dx0 * dx1 + dy0 * dy1

            if (absSpanDelta > pinchTriggerPx &&
                absSpanDelta > PINCH_SPAN_TO_CENTROID_RATIO * centroidDist &&
                fingerDot <= 0f
            ) {
                mode = TwoFingerGestureMode.PINCH
            } else if (
                (centroidDist >= scrollTriggerPx && (fingerDot > 0f || centroidDist >= absSpanDelta)) ||
                centroidDist >= pinchTriggerPx
            ) {
                // Zero dead-zone: same-direction motion, centroid-dominant motion, or >=24dp
                // centroid travel without pinching always latches SCROLL instead of stalling.
                mode = TwoFingerGestureMode.SCROLL
            }
        }

        if (mode == TwoFingerGestureMode.PINCH) {
            val incrementalPx = currentSpan - lastReportedSpan
            val denomPx = maxOf(dpToPx(PINCH_NORM_SPAN_DP), anchorSpan * 0.75f)
            val rawDelta = (incrementalPx / denomPx).coerceIn(-MAX_PINCH_DELTA_PER_EVENT, MAX_PINCH_DELTA_PER_EVENT)
            return if (abs(rawDelta) >= PINCH_MIN_DELTA) {
                lastReportedSpan = currentSpan
                TwoFingerMoveResult(TwoFingerGestureMode.PINCH, rawDelta)
            } else {
                TwoFingerMoveResult(TwoFingerGestureMode.PINCH, 0f)
            }
        }

        return TwoFingerMoveResult(mode, 0f)
    }

    companion object {
        const val PINCH_TRIGGER_DP = 24f
        const val PINCH_NORM_SPAN_DP = 180f
        const val SCROLL_TRIGGER_DP = 6f
        const val PINCH_SPAN_TO_CENTROID_RATIO = 1.35f
        const val PINCH_MIN_DELTA = 0.004f
        const val MAX_PINCH_DELTA_PER_EVENT = 0.5f
    }
}

/**
 * Internal scheduler abstraction decoupling `Handler` / `Choreographer` from pure JVM tests
 * of [TouchpadGestureEngine] momentum termination, Drag Lock, chorded modifier arming, and
 * active drag cancellation.
 */
internal interface TouchpadGestureScheduler {
    fun postDelayed(runnable: Runnable, delayMs: Long)
    fun removeCallbacks(runnable: Runnable)
    fun postMomentumFrame(callback: (frameTimeNanos: Long) -> Unit)
    fun removeMomentumFrame()
}

internal class AndroidTouchpadGestureScheduler : TouchpadGestureScheduler {
    private val handler by lazy { Handler(Looper.getMainLooper()) }
    private var activeFrameCallback: Choreographer.FrameCallback? = null

    override fun postDelayed(runnable: Runnable, delayMs: Long) {
        handler.postDelayed(runnable, delayMs)
    }

    override fun removeCallbacks(runnable: Runnable) {
        handler.removeCallbacks(runnable)
    }

    override fun postMomentumFrame(callback: (frameTimeNanos: Long) -> Unit) {
        val choreographer = Choreographer.getInstance()
        activeFrameCallback?.let { choreographer.removeFrameCallback(it) }
        val cb = Choreographer.FrameCallback { frameTimeNanos ->
            callback(frameTimeNanos)
        }
        activeFrameCallback = cb
        choreographer.postFrameCallback(cb)
    }

    override fun removeMomentumFrame() {
        val cb = activeFrameCallback ?: return
        activeFrameCallback = null
        Choreographer.getInstance().removeFrameCallback(cb)
    }
}

/**
 * Mac-grade mobile touchpad, stylus & direct-touch gesture engine (v0.7.0 Trackpad Engine 2.0):
 * - DPI + `dt` normalized smooth S-curve pointer acceleration & tunable pointer/scroll speeds.
 * - True 120Hz `Choreographer`-driven scroll momentum (frame-rate independent decay, toggleable).
 * - 250ms Drag Lock continuation window across Tap-to-Drag, Hold-Drag, 3-Finger Drag, and
 *   Chorded Precision Drag with strict zero-stuck-drag hygiene.
 * - 2-finger continuous pinch-to-zoom, natural/classic scroll, and crisp horizontal Back/Forward.
 * - Three hot-swappable presets: [GesturePreset.MAC_NATIVE] (3-finger workspace or 3-finger drag
 *   + ROM conflict detection), [GesturePreset.CHORDED_MODIFIER] (220ms anchor hold + 2nd-finger
 *   workspace gestures or occlusion-free precision drag, 100% immune to Chinese ROM 3-finger
 *   interception), and [GesturePreset.ONE_HANDED_CAPSULE].
 * - Full-pointer stylus/eraser scanning + 150ms palm-rejection window + `FLAG_CANCELED` hygiene.
 */
class TouchpadGestureEngine internal constructor(
    private val isDirectMode: () -> Boolean,
    private val getViewportRect: () -> VideoViewportRect,
    private val onMoveDelta: (dx: Float, dy: Float) -> Unit,
    private val onMoveAbsolute: (xNorm: Float, yNorm: Float) -> Unit,
    private val onButton: (xNorm: Float, yNorm: Float, button: String, down: Boolean, useCurrentPos: Boolean) -> Unit,
    private val onScroll: (xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) -> Unit,
    private val onHapticFeedback: () -> Unit = {},
    private val density: Float = 1f,
    private val onSwitchSpace: (direction: Int) -> Unit = {},
    private val onPinchZoom: (scaleDelta: Float, xNorm: Float, yNorm: Float) -> Unit = { _, _, _ -> },
    private val onStylus: ((
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int,
        immediate: Boolean
    ) -> Unit)? = null,
    private val onGestureAction: (RemoteDesktopGestureAction) -> Unit = { action ->
        when (action) {
            RemoteDesktopGestureAction.SWITCH_SPACE_PREV -> onSwitchSpace(-1)
            RemoteDesktopGestureAction.SWITCH_SPACE_NEXT -> onSwitchSpace(+1)
            else -> Unit
        }
    },
    private val onHapticEvent: (TouchpadHapticKind) -> Unit = { kind ->
        if (kind == TouchpadHapticKind.DRAG_LOCK_ENGAGE || kind == TouchpadHapticKind.MODIFIER_ARMED) {
            onHapticFeedback()
        }
    },
    private val onModifierAnchorChanged: (active: Boolean, xPx: Float, yPx: Float) -> Unit = { _, _, _ -> },
    private val onThreeFingerRomConflict: () -> Unit = {},
    config: TouchpadTuningConfig = TouchpadTuningConfig.DEFAULT,
    private val scheduler: TouchpadGestureScheduler
) {
    constructor(
        isDirectMode: () -> Boolean,
        getViewportRect: () -> VideoViewportRect,
        onMoveDelta: (dx: Float, dy: Float) -> Unit,
        onMoveAbsolute: (xNorm: Float, yNorm: Float) -> Unit,
        onButton: (xNorm: Float, yNorm: Float, button: String, down: Boolean, useCurrentPos: Boolean) -> Unit,
        onScroll: (xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) -> Unit,
        onHapticFeedback: () -> Unit = {},
        density: Float = 1f,
        onSwitchSpace: (direction: Int) -> Unit = {},
        onPinchZoom: (scaleDelta: Float, xNorm: Float, yNorm: Float) -> Unit = { _, _, _ -> },
        onStylus: ((
            xNorm: Float,
            yNorm: Float,
            pressure: Float,
            tiltX: Float,
            tiltY: Float,
            flags: Int,
            immediate: Boolean
        ) -> Unit)? = null,
        onGestureAction: (RemoteDesktopGestureAction) -> Unit = { action ->
            when (action) {
                RemoteDesktopGestureAction.SWITCH_SPACE_PREV -> onSwitchSpace(-1)
                RemoteDesktopGestureAction.SWITCH_SPACE_NEXT -> onSwitchSpace(+1)
                else -> Unit
            }
        },
        onHapticEvent: (TouchpadHapticKind) -> Unit = { kind ->
            if (kind == TouchpadHapticKind.DRAG_LOCK_ENGAGE || kind == TouchpadHapticKind.MODIFIER_ARMED) {
                onHapticFeedback()
            }
        },
        onModifierAnchorChanged: (active: Boolean, xPx: Float, yPx: Float) -> Unit = { _, _, _ -> },
        onThreeFingerRomConflict: () -> Unit = {},
        config: TouchpadTuningConfig = TouchpadTuningConfig.DEFAULT
    ) : this(
        isDirectMode = isDirectMode,
        getViewportRect = getViewportRect,
        onMoveDelta = onMoveDelta,
        onMoveAbsolute = onMoveAbsolute,
        onButton = onButton,
        onScroll = onScroll,
        onHapticFeedback = onHapticFeedback,
        density = density,
        onSwitchSpace = onSwitchSpace,
        onPinchZoom = onPinchZoom,
        onStylus = onStylus,
        onGestureAction = onGestureAction,
        onHapticEvent = onHapticEvent,
        onModifierAnchorChanged = onModifierAnchorChanged,
        onThreeFingerRomConflict = onThreeFingerRomConflict,
        config = config,
        scheduler = AndroidTouchpadGestureScheduler()
    )

    private enum class DragOrigin {
        NONE,
        SINGLE_FINGER,
        THREE_FINGER,
        CHORDED_PRECISION
    }

    private var tuningConfig: TouchpadTuningConfig = config.sanitized()
    val currentConfig: TouchpadTuningConfig
        get() = tuningConfig

    private val safeDensity = TouchpadPhysics.safeDensity(density)
    private val threeFingerWorkspace = WorkspaceSwipeClassifier(
        density = safeDensity,
        swipeThresholdDp = WorkspaceSwipeClassifier.DEFAULT_SWIPE_THRESHOLD_DP,
        tapSlopDp = WorkspaceSwipeClassifier.DEFAULT_TAP_SLOP_DP
    )
    private val chordedWorkspace = WorkspaceSwipeClassifier(
        density = safeDensity,
        swipeThresholdDp = WorkspaceSwipeClassifier.CHORDED_SWIPE_THRESHOLD_DP,
        tapSlopDp = WorkspaceSwipeClassifier.CHORDED_TAP_SLOP_DP
    )
    private val twoFingerClassifier = TwoFingerPinchOrScrollClassifier(safeDensity)
    private val twoFingerBackForward = TwoFingerBackForwardClassifier(safeDensity)
    private val romConflictDetector = ThreeFingerRomConflictDetector()
    private val palmGuard = StylusPalmRejectionGuard()
    private val pointerVelocityFilter = TouchpadVelocityFilter()
    private var pointerMoveActive = false

    // Pre-allocated scratch buffers for zero-allocation hot-path touch processing
    private val scratchX = FloatArray(MAX_TRACKED_POINTERS)
    private val scratchY = FloatArray(MAX_TRACKED_POINTERS)
    private val scratchIds = IntArray(MAX_TRACKED_POINTERS)

    // Zero-allocation batch accumulators for 240-360Hz MotionEvent historical move samples so
    // curved path velocity, slop, and sub-frame displacement are summed into ONE emission per frame.
    private var batchMoveActive = false
    private var batchRawDeltaActive = false
    private var batchRawDx = 0f
    private var batchRawDy = 0f
    private var batchRawArcDistPx = 0f
    private var batchRawStartTimeMs = Long.MIN_VALUE
    private var batchRawEndTimeMs = Long.MIN_VALUE
    private var batchScrollActive = false
    private var batchScrollNx = 0f
    private var batchScrollNy = 0f
    private var batchScrollDx = 0f
    private var batchScrollDy = 0f
    private var batchScrollPhase = "Changed"
    private var batchPinchActive = false
    private var batchPinchDelta = 0f
    private var batchPinchNx = 0f
    private var batchPinchNy = 0f
    private var batchAbsMoveActive = false
    private var batchAbsNx = 0f
    private var batchAbsNy = 0f

    private var downX = 0f
    private var downY = 0f
    private var downNx = 0f
    private var downNy = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var lastMoveTimeMs = 0L
    private var downTimeMs = 0L
    private var maxPointerCount = 0
    private var movedBeyondSlop = false
    private var longPressConsumed = false
    private var palmSuppressedGesture = false
    private var scrollGestureBegun = false

    // Single source of truth for remote Left button + 250ms Drag Lock state
    private var remoteLeftButtonDown = false
    private var isDragging = false
    private var dragUseCurrentPos = true
    private var dragLockPending = false
    private var dragLockOrigin = DragOrigin.NONE
    private var dragLockResumed = false
    private var dragLockLastNx = 0.5f
    private var dragLockLastNy = 0.5f
    private var dragLockRunnable: Runnable? = null

    // 3-finger workspace / 3-finger drag / ROM conflict state
    private var threeFingerTriggeredInGesture = false
    private var threeFingerTapCandidate = false
    private var threeFingerStartTimeMs = 0L
    private var threeFingerDragActive = false
    private var threeFingerDragLifting = false
    private var threeFingerLastX = 0f
    private var threeFingerLastY = 0f
    private var threeFingerLastTimeMs = 0L
    private var threeFingerContactInGesture = false
    private var threeFingerCancelRecordedInGesture = false

    // 2-finger Back/Forward state
    private var twoFingerBackForwardTriggered = false

    // Preset 2 (CHORDED_MODIFIER) state
    private var anchorPointerId = INVALID_POINTER_ID
    private var secondaryPointerId = INVALID_POINTER_ID
    private var modifierArmed = false
    private var modifierWasArmedInGesture = false
    private var modifierAnchorVisible = false
    private var modifierAnchorX = 0f
    private var modifierAnchorY = 0f
    private var chordedSecondaryActive = false
    private var chordedSecondaryUsed = false
    private var chordedGestureConsumed = false
    private var secDownX = 0f
    private var secDownY = 0f
    private var secLastX = 0f
    private var secLastY = 0f
    private var secLastTimeMs = 0L
    private var chordedPrecisionDragMoved = false
    private var chordedPrecisionDragResumed = false

    // Trackpad double-tap-and-hold drag ergonomics (MacBook tap-to-drag)
    private var lastTapUpTimeMs = 0L
    private var lastTapUpX = 0f
    private var lastTapUpY = 0f
    private var tapDragArmed = false

    // 120Hz Choreographer ballistic scroll momentum state
    private var scrollVelX = 0f
    private var scrollVelY = 0f
    private var momentumNx = 0.5f
    private var momentumNy = 0.5f
    private var lastScrollTimeMs = 0L
    private var momentumActive = false
    private var lastMomentumFrameNanos = 0L
    private var longPressRunnable: Runnable? = null

    /**
     * Hot-swaps trackpad tuning and gesture preset at runtime with zero SharedPreferences I/O.
     */
    fun updateConfig(config: TouchpadTuningConfig) {
        val sanitized = config.sanitized()
        val previous = tuningConfig
        tuningConfig = sanitized

        if (sanitized.preset != previous.preset) {
            romConflictDetector.reset()
            if (sanitized.preset != GesturePreset.CHORDED_MODIFIER && (modifierArmed || modifierAnchorVisible)) {
                clearModifierAnchor()
                chordedSecondaryActive = false
                secondaryPointerId = INVALID_POINTER_ID
                chordedWorkspace.reset()
                if (dragLockOrigin == DragOrigin.CHORDED_PRECISION && (isDragging || dragLockPending || remoteLeftButtonDown)) {
                    cancelDragLockAndRelease(dragLockLastNx, dragLockLastNy)
                }
            }
            if (sanitized.preset != GesturePreset.MAC_NATIVE &&
                (threeFingerDragActive || threeFingerDragLifting || dragLockOrigin == DragOrigin.THREE_FINGER)
            ) {
                threeFingerDragActive = false
                threeFingerDragLifting = false
                threeFingerWorkspace.reset()
                if (isDragging || dragLockPending || remoteLeftButtonDown) {
                    cancelDragLockAndRelease(dragLockLastNx, dragLockLastNy)
                }
            }
        }
        if (sanitized.threeFingerRole != previous.threeFingerRole &&
            (threeFingerDragActive || threeFingerDragLifting || dragLockOrigin == DragOrigin.THREE_FINGER)
        ) {
            threeFingerDragActive = false
            threeFingerDragLifting = false
            if (isDragging || dragLockPending || remoteLeftButtonDown) {
                cancelDragLockAndRelease(dragLockLastNx, dragLockLastNy)
            }
        }
        if (sanitized.chordedSecondaryRole != previous.chordedSecondaryRole &&
            dragLockOrigin == DragOrigin.CHORDED_PRECISION &&
            (isDragging || dragLockPending || remoteLeftButtonDown)
        ) {
            cancelDragLockAndRelease(dragLockLastNx, dragLockLastNy)
        }
        if (!sanitized.dragLockEnabled && dragLockPending) {
            cancelDragLockAndRelease(dragLockLastNx, dragLockLastNy)
        }
        if (!sanitized.scrollInertiaEnabled && momentumActive) {
            stopMomentum()
        }
    }

    private fun onMomentumFrame(frameTimeNanos: Long) {
        if (!momentumActive) return
        val dtMs = if (lastMomentumFrameNanos > 0L) {
            ((frameTimeNanos - lastMomentumFrameNanos) / 1_000_000f).coerceIn(1f, 40f)
        } else {
            8.333f
        }
        lastMomentumFrameNanos = frameTimeNanos

        val decay = TouchpadPhysics.computeMomentumDecay(dtMs)
        scrollVelX *= decay
        scrollVelY *= decay

        val stopThreshold = 0.45f * (safeDensity / TouchpadPhysics.REFERENCE_DENSITY)
        if (abs(scrollVelX) < stopThreshold && abs(scrollVelY) < stopThreshold) {
            momentumActive = false
            onScroll(momentumNx, momentumNy, 0f, 0f, "Ended")
            return
        }

        // Velocity is stored in px per 16.667ms reference tick; scale emitted step by frame dt.
        val frameScale = dtMs / 16.667f
        onScroll(momentumNx, momentumNy, scrollVelX * frameScale, scrollVelY * frameScale, "Momentum")
        try {
            scheduler.postMomentumFrame(::onMomentumFrame)
        } catch (_: Throwable) {
            momentumActive = false
            onScroll(momentumNx, momentumNy, 0f, 0f, "Ended")
        }
    }

    private fun findStylusPointerIndex(event: MotionEvent): Int {
        for (i in 0 until event.pointerCount) {
            if (StylusTiltConverter.isStylusToolType(event.getToolType(i))) {
                return i
            }
        }
        return -1
    }

    private fun isCanceledEvent(event: MotionEvent): Boolean =
        event.actionMasked == MotionEvent.ACTION_CANCEL ||
            (event.flags and MOTION_EVENT_FLAG_CANCELED) != 0

    private fun findPointerIndexById(pointerId: Int, count: Int): Int {
        if (pointerId == INVALID_POINTER_ID) return -1
        for (i in 0 until count) {
            if (scratchIds[i] == pointerId) return i
        }
        return -1
    }

    private fun sendRemoteLeftDown(nx: Float, ny: Float, useCurrentPos: Boolean) {
        if (!remoteLeftButtonDown) {
            remoteLeftButtonDown = true
            dragUseCurrentPos = useCurrentPos
            dragLockLastNx = nx
            dragLockLastNy = ny
            onButton(nx, ny, "Left", true, useCurrentPos)
        }
    }

    private fun sendRemoteLeftUp(nx: Float, ny: Float) {
        if (remoteLeftButtonDown) {
            remoteLeftButtonDown = false
            val useCur = dragUseCurrentPos
            onButton(nx, ny, "Left", false, useCur)
        }
    }

    private fun cancelDragLockTimer() {
        dragLockRunnable?.let { scheduler.removeCallbacks(it) }
        dragLockRunnable = null
        dragLockPending = false
    }

    private fun cancelDragLockAndRelease(nx: Float, ny: Float) {
        cancelDragLockTimer()
        isDragging = false
        dragLockOrigin = DragOrigin.NONE
        dragLockResumed = false
        sendRemoteLeftUp(nx, ny)
    }

    private fun startDragLock(nx: Float, ny: Float, origin: DragOrigin) {
        cancelDragLockTimer()
        isDragging = false
        dragLockResumed = false
        dragLockOrigin = origin
        dragLockLastNx = nx
        dragLockLastNy = ny
        dragLockPending = true
        val runnable = Runnable {
            if (dragLockPending) {
                dragLockPending = false
                dragLockRunnable = null
                dragLockOrigin = DragOrigin.NONE
                sendRemoteLeftUp(dragLockLastNx, dragLockLastNy)
            }
        }
        dragLockRunnable = runnable
        scheduler.postDelayed(runnable, DRAG_LOCK_TIMEOUT_MS)
    }

    private fun showModifierAnchor(x: Float, y: Float) {
        modifierAnchorX = x
        modifierAnchorY = y
        if (!modifierAnchorVisible) {
            modifierAnchorVisible = true
            onModifierAnchorChanged(true, x, y)
        }
    }

    private fun clearModifierAnchor() {
        modifierArmed = false
        if (modifierAnchorVisible) {
            modifierAnchorVisible = false
            onModifierAnchorChanged(false, modifierAnchorX, modifierAnchorY)
        }
    }

    private fun endActiveScrollIfNeeded(nx: Float, ny: Float) {
        if (scrollGestureBegun) {
            scrollGestureBegun = false
            scrollVelX = 0f
            scrollVelY = 0f
            onScroll(nx, ny, 0f, 0f, "Ended")
        }
    }

    private fun emitGestureAction(action: RemoteDesktopGestureAction, haptic: TouchpadHapticKind) {
        onHapticEvent(haptic)
        onGestureAction(action)
    }

    private fun recordThreeFingerCancelIfApplicable() {
        if (tuningConfig.preset == GesturePreset.MAC_NATIVE &&
            threeFingerContactInGesture &&
            !threeFingerTriggeredInGesture &&
            !threeFingerCancelRecordedInGesture
        ) {
            threeFingerCancelRecordedInGesture = true
            if (romConflictDetector.recordThreeFingerCancel()) {
                onThreeFingerRomConflict()
            }
        }
    }

    private fun reanchorTwoFingerOnRemaining(actionIndex: Int, count: Int, eventTimeMs: Long) {
        var idxA = -1
        var idxB = -1
        for (i in 0 until count) {
            if (i == actionIndex) continue
            if (idxA < 0) {
                idxA = i
            } else {
                idxB = i
                break
            }
        }
        if (idxA >= 0 && idxB >= 0) {
            val x0 = scratchX[idxA]
            val y0 = scratchY[idxA]
            val x1 = scratchX[idxB]
            val y1 = scratchY[idxB]
            val cx = (x0 + x1) * 0.5f
            val cy = (y0 + y1) * 0.5f
            lastX = cx
            lastY = cy
            lastScrollTimeMs = eventTimeMs
            scrollVelX = 0f
            scrollVelY = 0f
            scrollGestureBegun = false
            twoFingerBackForwardTriggered = false
            twoFingerClassifier.start(x0, y0, x1, y1)
            twoFingerBackForward.start(cx, cy, eventTimeMs)
        }
    }

    private fun emitOrBatchRawPointerDelta(dx: Float, dy: Float, prevTimeMs: Long, sampleTimeMs: Long) {
        if (dx == 0f && dy == 0f) return
        if (batchMoveActive) {
            if (!batchRawDeltaActive) {
                batchRawDeltaActive = true
                batchRawStartTimeMs = prevTimeMs
            }
            batchRawDx += dx
            batchRawDy += dy
            batchRawArcDistPx += hypot(dx.toDouble(), dy.toDouble()).toFloat()
            batchRawEndTimeMs = sampleTimeMs
            return
        }
        val dtMs = (sampleTimeMs - prevTimeMs).coerceAtLeast(1L)
        val distDp = hypot(dx.toDouble(), dy.toDouble()).toFloat() / safeDensity
        val smoothedVel = pointerVelocityFilter.filter(distDp, dtMs, sampleTimeMs)
        val scale = TouchpadPhysics.computePointerScaleForVelocity(
            velocityDpPerSec = smoothedVel,
            density = safeDensity,
            pointerSpeed = tuningConfig.pointerSpeed
        )
        if (scale != 0f) {
            onMoveDelta(dx * scale, dy * scale)
        }
    }

    private fun emitOrBatchScroll(nx: Float, ny: Float, dx: Float, dy: Float, phase: String) {
        if (batchMoveActive && phase != "Ended") {
            if (!batchScrollActive) {
                batchScrollActive = true
                batchScrollPhase = phase
                batchScrollDx = 0f
                batchScrollDy = 0f
            }
            batchScrollNx = nx
            batchScrollNy = ny
            batchScrollDx += dx
            batchScrollDy += dy
            return
        }
        if (batchScrollActive) {
            flushMoveBatch()
        }
        onScroll(nx, ny, dx, dy, phase)
    }

    private fun emitOrBatchPinch(pinchDelta: Float, nx: Float, ny: Float) {
        if (batchMoveActive) {
            batchPinchActive = true
            batchPinchDelta += pinchDelta
            batchPinchNx = nx
            batchPinchNy = ny
            return
        }
        onPinchZoom(pinchDelta, nx, ny)
    }

    private fun emitOrBatchAbsoluteMove(nx: Float, ny: Float) {
        if (batchMoveActive) {
            batchAbsMoveActive = true
            batchAbsNx = nx
            batchAbsNy = ny
            return
        }
        onMoveAbsolute(nx, ny)
    }

    private fun flushMoveBatch() {
        if (batchRawDeltaActive) {
            val rawDx = batchRawDx
            val rawDy = batchRawDy
            val arcDistPx = batchRawArcDistPx
            val dtMs = (batchRawEndTimeMs - batchRawStartTimeMs).coerceAtLeast(1L)
            val endTimeMs = batchRawEndTimeMs
            batchRawDeltaActive = false
            batchRawDx = 0f
            batchRawDy = 0f
            batchRawArcDistPx = 0f
            batchRawStartTimeMs = Long.MIN_VALUE
            batchRawEndTimeMs = Long.MIN_VALUE
            if (rawDx != 0f || rawDy != 0f) {
                val distDp = arcDistPx / safeDensity
                val smoothedVel = pointerVelocityFilter.filter(distDp, dtMs, endTimeMs)
                val scale = TouchpadPhysics.computePointerScaleForVelocity(
                    velocityDpPerSec = smoothedVel,
                    density = safeDensity,
                    pointerSpeed = tuningConfig.pointerSpeed
                )
                if (scale != 0f) {
                    onMoveDelta(rawDx * scale, rawDy * scale)
                }
            }
        }
        if (batchAbsMoveActive) {
            val nx = batchAbsNx
            val ny = batchAbsNy
            batchAbsMoveActive = false
            onMoveAbsolute(nx, ny)
        }
        if (batchScrollActive) {
            val nx = batchScrollNx
            val ny = batchScrollNy
            val dx = batchScrollDx
            val dy = batchScrollDy
            val phase = batchScrollPhase
            batchScrollActive = false
            batchScrollDx = 0f
            batchScrollDy = 0f
            batchScrollPhase = "Changed"
            onScroll(nx, ny, dx, dy, phase)
        }
        if (batchPinchActive) {
            val delta = batchPinchDelta
            val nx = batchPinchNx
            val ny = batchPinchNy
            batchPinchActive = false
            batchPinchDelta = 0f
            if (delta != 0f) {
                onPinchZoom(delta, nx, ny)
            }
        }
    }

    private fun clearMoveBatch() {
        batchRawDeltaActive = false
        batchRawDx = 0f
        batchRawDy = 0f
        batchRawArcDistPx = 0f
        batchRawStartTimeMs = Long.MIN_VALUE
        batchRawEndTimeMs = Long.MIN_VALUE
        batchScrollActive = false
        batchScrollDx = 0f
        batchScrollDy = 0f
        batchScrollPhase = "Changed"
        batchPinchActive = false
        batchPinchDelta = 0f
        batchAbsMoveActive = false
    }

    fun onTouchEvent(event: MotionEvent): Boolean {
        val viewport = getViewportRect()
        if (!viewport.isValid) return false

        // Scan ALL pointers for stylus/eraser so a resting palm at index 0 never blocks a stylus at index 1!
        val stylusIdx = findStylusPointerIndex(event)
        if (stylusIdx >= 0) {
            return handleStylusTouchEvent(event, stylusIdx, viewport)
        }

        val rawCount = event.pointerCount
        if (rawCount <= 0) return false
        val count = rawCount.coerceAtMost(MAX_TRACKED_POINTERS)
        val actionMasked = event.actionMasked
        val canceled = isCanceledEvent(event)

        // Consume batched 240-360Hz historical samples on ACTION_MOVE before the current sample
        // so high-rate touch velocity, curved paths, and sub-frame displacement aren't discarded.
        if (actionMasked == MotionEvent.ACTION_MOVE && !canceled && event.historySize > 0) {
            val historySize = event.historySize
            for (i in 0 until count) {
                scratchIds[i] = event.getPointerId(i)
            }
            batchMoveActive = true
            try {
                for (h in 0 until historySize) {
                    for (i in 0 until count) {
                        scratchX[i] = event.getHistoricalX(i, h)
                        scratchY[i] = event.getHistoricalY(i, h)
                    }
                    processFingerTouch(
                        actionMasked = MotionEvent.ACTION_MOVE,
                        actionIndex = event.actionIndex,
                        pointerCount = rawCount,
                        trackedCount = count,
                        eventTimeMs = event.getHistoricalEventTime(h),
                        canceled = false,
                        viewport = viewport
                    )
                }
                for (i in 0 until count) {
                    scratchX[i] = event.getX(i)
                    scratchY[i] = event.getY(i)
                }
                val handled = processFingerTouch(
                    actionMasked = MotionEvent.ACTION_MOVE,
                    actionIndex = event.actionIndex,
                    pointerCount = rawCount,
                    trackedCount = count,
                    eventTimeMs = event.eventTime,
                    canceled = false,
                    viewport = viewport
                )
                flushMoveBatch()
                return handled
            } finally {
                batchMoveActive = false
                clearMoveBatch()
            }
        }

        for (i in 0 until count) {
            scratchX[i] = event.getX(i)
            scratchY[i] = event.getY(i)
            scratchIds[i] = event.getPointerId(i)
        }
        return processFingerTouch(
            actionMasked = actionMasked,
            actionIndex = event.actionIndex,
            pointerCount = rawCount,
            trackedCount = count,
            eventTimeMs = event.eventTime,
            canceled = canceled,
            viewport = viewport
        )
    }

    internal fun processFingerMoveBatchForTest(
        xsBatch: Array<FloatArray>,
        ysBatch: Array<FloatArray>,
        ids: IntArray,
        eventTimesMs: LongArray
    ): Boolean {
        val viewport = getViewportRect()
        if (!viewport.isValid) return false
        if (xsBatch.isEmpty() || xsBatch.size != ysBatch.size || xsBatch.size != eventTimesMs.size) {
            return false
        }
        val rawCount = ids.size
        if (rawCount <= 0) return false
        val count = rawCount.coerceAtMost(MAX_TRACKED_POINTERS)
        for (i in 0 until count) {
            scratchIds[i] = ids[i]
        }
        batchMoveActive = xsBatch.size > 1
        try {
            var handled = false
            for (s in xsBatch.indices) {
                val xs = xsBatch[s]
                val ys = ysBatch[s]
                for (i in 0 until count) {
                    scratchX[i] = xs[i]
                    scratchY[i] = ys[i]
                }
                handled = processFingerTouch(
                    actionMasked = MotionEvent.ACTION_MOVE,
                    actionIndex = 0,
                    pointerCount = rawCount,
                    trackedCount = count,
                    eventTimeMs = eventTimesMs[s],
                    canceled = false,
                    viewport = viewport
                )
            }
            if (batchMoveActive) {
                flushMoveBatch()
            }
            return handled
        } finally {
            batchMoveActive = false
            clearMoveBatch()
        }
    }

    internal fun processStylusMoveBatchForTest(
        xs: FloatArray,
        ys: FloatArray,
        pressures: FloatArray,
        tilts: FloatArray,
        orientations: FloatArray,
        eventTimesMs: LongArray,
        isContact: Boolean = true,
        isBarrel: Boolean = false,
        isEraser: Boolean = false
    ): Boolean {
        val stylusHandler = onStylus ?: return false
        val viewport = getViewportRect()
        if (!viewport.isValid || xs.isEmpty()) return false
        val flags = StylusTiltConverter.buildFlags(
            isContact = isContact,
            isHover = false,
            isBarrelPressed = isBarrel,
            isEraser = isEraser
        )
        val hasHistory = xs.size > 1
        palmGuard.recordStylusActivity(eventTimesMs.last(), inContactOrHover = isContact)
        for (i in xs.indices) {
            val (nx, ny) = viewport.mapTouchToNormalized(xs[i], ys[i])
            val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
                tiltRad = tilts[i],
                orientationRad = orientations[i]
            )
            val pressure = StylusTiltConverter.normalizePressure(pressures[i], isContact)
            val immediate = isContact && hasHistory
            stylusHandler(nx, ny, pressure, tiltX, tiltY, flags, immediate)
        }
        return true
    }

    internal fun processFingerTouchForTest(
        actionMasked: Int,
        actionIndex: Int,
        xs: FloatArray,
        ys: FloatArray,
        ids: IntArray,
        eventTimeMs: Long,
        canceled: Boolean = actionMasked == MotionEvent.ACTION_CANCEL
    ): Boolean {
        val viewport = getViewportRect()
        if (!viewport.isValid) return false
        val rawCount = xs.size
        if (rawCount <= 0) return false
        val count = rawCount.coerceAtMost(MAX_TRACKED_POINTERS)
        for (i in 0 until count) {
            scratchX[i] = xs[i]
            scratchY[i] = ys[i]
            scratchIds[i] = ids[i]
        }
        return processFingerTouch(
            actionMasked = actionMasked,
            actionIndex = actionIndex,
            pointerCount = rawCount,
            trackedCount = count,
            eventTimeMs = eventTimeMs,
            canceled = canceled,
            viewport = viewport
        )
    }

    private fun processFingerTouch(
        actionMasked: Int,
        actionIndex: Int,
        pointerCount: Int,
        trackedCount: Int,
        eventTimeMs: Long,
        canceled: Boolean,
        viewport: VideoViewportRect
    ): Boolean {
        // Reject incidental palm/hand touches within 150ms of active stylus hover or contact.
        if (palmGuard.shouldRejectFinger(eventTimeMs)) {
            if (actionMasked == MotionEvent.ACTION_DOWN) {
                palmSuppressedGesture = true
            } else if (actionMasked == MotionEvent.ACTION_UP || actionMasked == MotionEvent.ACTION_CANCEL) {
                palmSuppressedGesture = false
            }
            cancelLongPress()
            return true
        }
        if (palmSuppressedGesture) {
            if (actionMasked == MotionEvent.ACTION_UP || actionMasked == MotionEvent.ACTION_CANCEL) {
                palmSuppressedGesture = false
            }
            return true
        }

        val touchSlopPx = TouchpadPhysics.touchSlopPx(safeDensity)
        val pointerMoveSlopPx = TouchpadPhysics.pointerMoveSlopPx(safeDensity)
        val tapDragSlopPx = TouchpadPhysics.tapDragSlopPx(safeDensity)
        val scrollDeadzonePx = TouchpadPhysics.scrollDeadzonePx(safeDensity)

        when (actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                stopMomentum()
                cancelLongPress()
                clearModifierAnchor()

                val x0 = scratchX[0]
                val y0 = scratchY[0]
                val id0 = scratchIds[0]
                val (nx, ny) = viewport.mapTouchToNormalized(x0, y0)
                val direct = isDirectMode()

                var resumedDragLock = false
                var resumedOrigin = DragOrigin.NONE
                if (dragLockPending) {
                    if (direct || !tuningConfig.dragLockEnabled || !remoteLeftButtonDown) {
                        cancelDragLockAndRelease(nx, ny)
                    } else {
                        resumedOrigin = dragLockOrigin
                        cancelDragLockTimer()
                        resumedDragLock = true
                    }
                } else if (remoteLeftButtonDown) {
                    cancelDragLockAndRelease(nx, ny)
                }

                downX = x0
                downY = y0
                lastX = x0
                lastY = y0
                downNx = nx
                downNy = ny
                downTimeMs = eventTimeMs
                lastMoveTimeMs = eventTimeMs
                maxPointerCount = 1
                movedBeyondSlop = false
                pointerMoveActive = false
                pointerVelocityFilter.reset()
                longPressConsumed = false
                scrollGestureBegun = false
                threeFingerTriggeredInGesture = false
                threeFingerTapCandidate = false
                threeFingerStartTimeMs = 0L
                threeFingerDragActive = false
                threeFingerDragLifting = false
                threeFingerContactInGesture = false
                threeFingerCancelRecordedInGesture = false
                twoFingerBackForwardTriggered = false
                anchorPointerId = id0
                secondaryPointerId = INVALID_POINTER_ID
                modifierWasArmedInGesture = false
                chordedSecondaryActive = false
                chordedSecondaryUsed = false
                chordedGestureConsumed = false
                chordedPrecisionDragMoved = false
                chordedPrecisionDragResumed = false
                threeFingerWorkspace.reset()
                chordedWorkspace.reset()
                twoFingerClassifier.reset()
                twoFingerBackForward.reset()

                if (resumedDragLock) {
                    isDragging = true
                    dragUseCurrentPos = true
                    dragLockOrigin = resumedOrigin
                    dragLockResumed = true
                    tapDragArmed = false
                    onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                    return true
                }

                isDragging = false
                dragLockOrigin = DragOrigin.NONE
                dragLockResumed = false
                tapDragArmed = !direct &&
                    (eventTimeMs - lastTapUpTimeMs) in 1L..280L &&
                    hypot((x0 - lastTapUpX).toDouble(), (y0 - lastTapUpY).toDouble()) < tapDragSlopPx

                val holdDelayMs = when {
                    direct -> DIRECT_LONG_PRESS_DELAY_MS
                    tuningConfig.preset == GesturePreset.CHORDED_MODIFIER -> MODIFIER_ARM_DELAY_MS
                    else -> TOUCHPAD_LONG_PRESS_DELAY_MS
                }
                val runnable = Runnable {
                    if (!movedBeyondSlop && maxPointerCount == 1 && !isDragging) {
                        if (isDirectMode()) {
                            longPressConsumed = true
                            onHapticEvent(TouchpadHapticKind.RIGHT_CLICK)
                            onButton(nx, ny, "Right", true, false)
                            onButton(nx, ny, "Right", false, false)
                        } else if (tuningConfig.preset == GesturePreset.CHORDED_MODIFIER) {
                            if (!modifierArmed) {
                                modifierArmed = true
                                modifierWasArmedInGesture = true
                                onHapticEvent(TouchpadHapticKind.MODIFIER_ARMED)
                                showModifierAnchor(downX, downY)
                            }
                        } else {
                            isDragging = true
                            dragLockOrigin = DragOrigin.SINGLE_FINGER
                            onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                            sendRemoteLeftDown(nx, ny, useCurrentPos = true)
                        }
                    }
                }
                longPressRunnable = runnable
                scheduler.postDelayed(runnable, holdDelayMs)
                return true
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                cancelLongPress()
                tapDragArmed = false
                pointerVelocityFilter.reset()
                pointerMoveActive = false

                // Preset 2 (CHORDED_MODIFIER): 2nd finger landing while Finger 1 is haptic-armed.
                if (tuningConfig.preset == GesturePreset.CHORDED_MODIFIER && modifierArmed) {
                    maxPointerCount = maxOf(maxPointerCount, pointerCount)
                    if (!chordedSecondaryActive && actionIndex in 0 until trackedCount) {
                        val secId = scratchIds[actionIndex]
                        if (secId != anchorPointerId) {
                            chordedSecondaryActive = true
                            chordedSecondaryUsed = true
                            secondaryPointerId = secId
                            val sx = scratchX[actionIndex]
                            val sy = scratchY[actionIndex]
                            secDownX = sx
                            secDownY = sy
                            secLastX = sx
                            secLastY = sy
                            secLastTimeMs = eventTimeMs
                            chordedPrecisionDragMoved = false
                            chordedPrecisionDragResumed = false
                            if (tuningConfig.chordedSecondaryRole == ChordedSecondaryRole.WORKSPACE_GESTURES) {
                                chordedWorkspace.start(sx, sy, eventTimeMs)
                            } else if (
                                dragLockPending &&
                                dragLockOrigin == DragOrigin.CHORDED_PRECISION &&
                                remoteLeftButtonDown
                            ) {
                                cancelDragLockTimer()
                                isDragging = true
                                chordedPrecisionDragResumed = true
                                onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                            }
                        }
                    }
                    return true
                }

                val resumingThreeFingerDrag = isDragging &&
                    dragLockResumed &&
                    dragLockOrigin == DragOrigin.THREE_FINGER &&
                    tuningConfig.preset == GesturePreset.MAC_NATIVE &&
                    tuningConfig.threeFingerRole == ThreeFingerRole.THREE_FINGER_DRAG &&
                    !movedBeyondSlop &&
                    (eventTimeMs - downTimeMs) <= THREE_FINGER_RELOCK_WINDOW_MS &&
                    pointerCount <= 3

                if (isDragging && !resumingThreeFingerDrag) {
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    cancelDragLockAndRelease(nx, ny)
                }

                maxPointerCount = maxOf(maxPointerCount, pointerCount)
                if (pointerCount == 2 && trackedCount >= 2 && !threeFingerTriggeredInGesture && !chordedGestureConsumed) {
                    val x0 = scratchX[0]
                    val y0 = scratchY[0]
                    val x1 = scratchX[1]
                    val y1 = scratchY[1]
                    val cx = (x0 + x1) * 0.5f
                    val cy = (y0 + y1) * 0.5f
                    lastX = cx
                    lastY = cy
                    lastScrollTimeMs = eventTimeMs
                    scrollVelX = 0f
                    scrollVelY = 0f
                    scrollGestureBegun = false
                    twoFingerBackForwardTriggered = false
                    twoFingerClassifier.start(x0, y0, x1, y1)
                    twoFingerBackForward.start(cx, cy, eventTimeMs)
                } else if (pointerCount == 3 && trackedCount >= 3) {
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    endActiveScrollIfNeeded(nx, ny)
                    twoFingerClassifier.reset()
                    twoFingerBackForward.reset()
                    if (tuningConfig.preset == GesturePreset.MAC_NATIVE) {
                        threeFingerContactInGesture = true
                        val cx = (scratchX[0] + scratchX[1] + scratchX[2]) / 3f
                        val cy = (scratchY[0] + scratchY[1] + scratchY[2]) / 3f
                        if (tuningConfig.threeFingerRole == ThreeFingerRole.THREE_FINGER_DRAG) {
                            threeFingerDragActive = true
                            threeFingerDragLifting = false
                            threeFingerTapCandidate = false
                            threeFingerLastX = cx
                            threeFingerLastY = cy
                            threeFingerLastTimeMs = eventTimeMs
                        } else {
                            threeFingerStartTimeMs = eventTimeMs
                            threeFingerTapCandidate = true
                            threeFingerWorkspace.start(cx, cy, eventTimeMs)
                        }
                    }
                }
                return true
            }

            MotionEvent.ACTION_POINTER_UP -> {
                if (canceled) {
                    cancelLongPress()
                    tapDragArmed = false
                    recordThreeFingerCancelIfApplicable()
                    clearModifierAnchor()
                    chordedSecondaryActive = false
                    secondaryPointerId = INVALID_POINTER_ID
                    chordedWorkspace.reset()
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    cancelDragLockAndRelease(nx, ny)
                    endActiveScrollIfNeeded(nx, ny)
                    twoFingerClassifier.reset()
                    twoFingerBackForward.reset()
                    threeFingerWorkspace.reset()
                    threeFingerTapCandidate = false
                    threeFingerDragActive = false
                    movedBeyondSlop = true
                    return true
                }

                // Preset 2 (CHORDED_MODIFIER): handle anchor vs secondary finger lift independently.
                if (tuningConfig.preset == GesturePreset.CHORDED_MODIFIER && (modifierArmed || chordedSecondaryActive)) {
                    val liftedId = if (actionIndex in 0 until trackedCount) scratchIds[actionIndex] else INVALID_POINTER_ID
                    if (liftedId == anchorPointerId) {
                        val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                        clearModifierAnchor()
                        cancelDragLockAndRelease(nx, ny)
                        chordedSecondaryActive = false
                        secondaryPointerId = INVALID_POINTER_ID
                        anchorPointerId = INVALID_POINTER_ID
                        chordedWorkspace.reset()
                        chordedGestureConsumed = true
                        return true
                    }
                    if (liftedId == secondaryPointerId) {
                        chordedSecondaryActive = false
                        secondaryPointerId = INVALID_POINTER_ID
                        if (tuningConfig.chordedSecondaryRole == ChordedSecondaryRole.WORKSPACE_GESTURES) {
                            val tapAction = chordedWorkspace.onFinish(eventTimeMs)
                            chordedWorkspace.reset()
                            if (tapAction != null) {
                                emitGestureAction(tapAction, TouchpadHapticKind.GESTURE_TRIGGER)
                            }
                        } else {
                            if (isDragging) {
                                val (nx, ny) = viewport.mapTouchToNormalized(secLastX, secLastY)
                                if (chordedPrecisionDragResumed && !chordedPrecisionDragMoved) {
                                    cancelDragLockAndRelease(nx, ny)
                                } else if (tuningConfig.dragLockEnabled && !isDirectMode()) {
                                    startDragLock(nx, ny, DragOrigin.CHORDED_PRECISION)
                                } else {
                                    cancelDragLockAndRelease(nx, ny)
                                }
                            }
                            chordedPrecisionDragMoved = false
                            chordedPrecisionDragResumed = false
                        }
                        val anchorIdx = findPointerIndexById(anchorPointerId, trackedCount)
                        if (anchorIdx >= 0 && anchorIdx != actionIndex) {
                            downX = scratchX[anchorIdx]
                            downY = scratchY[anchorIdx]
                            lastX = scratchX[anchorIdx]
                            lastY = scratchY[anchorIdx]
                        }
                        return true
                    }
                    return true
                }

                val remaining = pointerCount - 1
                if (remaining == 2 && threeFingerDragActive) {
                    threeFingerDragActive = false
                    threeFingerDragLifting = true
                    return true
                }
                if (remaining == 2 &&
                    tuningConfig.preset == GesturePreset.MAC_NATIVE &&
                    tuningConfig.threeFingerRole == ThreeFingerRole.WORKSPACE_GESTURES
                ) {
                    if (threeFingerTriggeredInGesture) {
                        threeFingerTapCandidate = false
                        threeFingerWorkspace.reset()
                        return true
                    }
                    threeFingerTapCandidate = threeFingerTapCandidate &&
                        !threeFingerWorkspace.exceededTapSlop &&
                        (eventTimeMs - threeFingerStartTimeMs) in 0L until WorkspaceSwipeClassifier.MAX_TAP_DURATION_MS
                    threeFingerWorkspace.reset()
                    reanchorTwoFingerOnRemaining(actionIndex, trackedCount, eventTimeMs)
                    return true
                }
                if (remaining == 1 &&
                    !twoFingerBackForwardTriggered &&
                    twoFingerClassifier.mode == TwoFingerGestureMode.SCROLL &&
                    scrollGestureBegun
                ) {
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    scrollGestureBegun = false
                    twoFingerClassifier.reset()
                    twoFingerBackForward.reset()
                    startScrollMomentum(nx, ny)
                } else if (remaining == 1 && twoFingerBackForwardTriggered) {
                    twoFingerClassifier.reset()
                    twoFingerBackForward.reset()
                } else if (remaining == 2 && !threeFingerTriggeredInGesture && !threeFingerDragLifting) {
                    // Brief accidental 3rd palm/edge touch lifted without triggering 3-finger gesture:
                    // seamlessly re-anchor 2-finger scroll on the two remaining fingers.
                    reanchorTwoFingerOnRemaining(actionIndex, trackedCount, eventTimeMs)
                }
                return true
            }

            MotionEvent.ACTION_MOVE -> {
                if (longPressConsumed || chordedGestureConsumed) return true

                // Preset 2 (CHORDED_MODIFIER): 2nd-finger active while Finger 1 stays anchored.
                if (tuningConfig.preset == GesturePreset.CHORDED_MODIFIER && chordedSecondaryActive) {
                    val secIdx = findPointerIndexById(secondaryPointerId, trackedCount)
                    if (secIdx >= 0) {
                        val sx = scratchX[secIdx]
                        val sy = scratchY[secIdx]
                        if (tuningConfig.chordedSecondaryRole == ChordedSecondaryRole.WORKSPACE_GESTURES) {
                            val action = chordedWorkspace.onMove(sx, sy)
                            if (action != null) {
                                emitGestureAction(action, TouchpadHapticKind.GESTURE_TRIGGER)
                            }
                        } else {
                            val dx = sx - secLastX
                            val dy = sy - secLastY
                            val totalDist = hypot((sx - secDownX).toDouble(), (sy - secDownY).toDouble())
                            if (chordedPrecisionDragMoved || totalDist > touchSlopPx * 0.5f) {
                                chordedPrecisionDragMoved = true
                                if (!remoteLeftButtonDown) {
                                    isDragging = true
                                    dragLockOrigin = DragOrigin.CHORDED_PRECISION
                                    onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                                    sendRemoteLeftDown(downNx, downNy, useCurrentPos = true)
                                }
                                if (dx != 0f || dy != 0f) {
                                    emitOrBatchRawPointerDelta(dx, dy, secLastTimeMs, eventTimeMs)
                                }
                            }
                            secLastX = sx
                            secLastY = sy
                            secLastTimeMs = eventTimeMs
                        }
                    }
                    return true
                }

                // 3-finger active (only enabled in MAC_NATIVE)
                if (pointerCount == 3 && trackedCount >= 3) {
                    if (tuningConfig.preset != GesturePreset.MAC_NATIVE) {
                        return true
                    }
                    val cx = (scratchX[0] + scratchX[1] + scratchX[2]) / 3f
                    val cy = (scratchY[0] + scratchY[1] + scratchY[2]) / 3f
                    if (tuningConfig.threeFingerRole == ThreeFingerRole.THREE_FINGER_DRAG) {
                        if (threeFingerDragActive) {
                            val dx = cx - threeFingerLastX
                            val dy = cy - threeFingerLastY
                            if (dx != 0f || dy != 0f) {
                                movedBeyondSlop = true
                                if (!remoteLeftButtonDown) {
                                    isDragging = true
                                    dragLockOrigin = DragOrigin.THREE_FINGER
                                    onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                                    sendRemoteLeftDown(downNx, downNy, useCurrentPos = true)
                                }
                                if (!threeFingerTriggeredInGesture) {
                                    threeFingerTriggeredInGesture = true
                                    romConflictDetector.recordThreeFingerSuccess()
                                }
                                emitOrBatchRawPointerDelta(dx, dy, threeFingerLastTimeMs, eventTimeMs)
                                threeFingerLastX = cx
                                threeFingerLastY = cy
                                threeFingerLastTimeMs = eventTimeMs
                            }
                        }
                        return true
                    }

                    val action = threeFingerWorkspace.onMove(cx, cy)
                    if (threeFingerWorkspace.exceededTapSlop) {
                        threeFingerTapCandidate = false
                    }
                    if (action != null) {
                        movedBeyondSlop = true
                        threeFingerTriggeredInGesture = true
                        threeFingerTapCandidate = false
                        romConflictDetector.recordThreeFingerSuccess()
                        emitGestureAction(action, TouchpadHapticKind.GESTURE_TRIGGER)
                    }
                    return true
                }

                // 2-finger active
                if (pointerCount == 2 && trackedCount >= 2 &&
                    !threeFingerTriggeredInGesture &&
                    !threeFingerDragLifting &&
                    !twoFingerBackForwardTriggered
                ) {
                    val x0 = scratchX[0]
                    val y0 = scratchY[0]
                    val x1 = scratchX[1]
                    val y1 = scratchY[1]
                    val cx = (x0 + x1) * 0.5f
                    val cy = (y0 + y1) * 0.5f

                    if (isDragging && dragLockResumed && dragLockOrigin == DragOrigin.THREE_FINGER) {
                        val twoFingerTravel = hypot((cx - lastX).toDouble(), (cy - lastY).toDouble())
                        if (twoFingerTravel > touchSlopPx) {
                            val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                            cancelDragLockAndRelease(nx, ny)
                        }
                    }

                    val result = twoFingerClassifier.onMove(x0, y0, x1, y1)
                    if (result.mode != TwoFingerGestureMode.UNDECIDED) {
                        threeFingerTapCandidate = false
                        if (isDragging && dragLockResumed && dragLockOrigin == DragOrigin.THREE_FINGER) {
                            val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                            cancelDragLockAndRelease(nx, ny)
                        }
                    }

                    if (tuningConfig.twoFingerBackForwardEnabled && result.mode != TwoFingerGestureMode.PINCH) {
                        val navAction = twoFingerBackForward.onMove(cx, cy, eventTimeMs)
                        if (navAction != null) {
                            movedBeyondSlop = true
                            twoFingerBackForwardTriggered = true
                            val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                            flushMoveBatch()
                            endActiveScrollIfNeeded(nx, ny)
                            twoFingerClassifier.reset()
                            emitGestureAction(navAction, TouchpadHapticKind.BACK_FORWARD_DETENT)
                            return true
                        }
                    }

                    when (result.mode) {
                        TwoFingerGestureMode.PINCH -> {
                            movedBeyondSlop = true
                            twoFingerBackForward.disqualify()
                            if (result.pinchDelta != 0f) {
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                emitOrBatchPinch(result.pinchDelta, nx, ny)
                            }
                            lastX = cx
                            lastY = cy
                            lastScrollTimeMs = eventTimeMs
                        }
                        TwoFingerGestureMode.SCROLL -> {
                            val dx = cx - lastX
                            val dy = cy - lastY
                            val dt = (eventTimeMs - lastScrollTimeMs).coerceIn(2L, 50L)
                            val dist = hypot(dx.toDouble(), dy.toDouble())
                            if (!scrollGestureBegun || dist > scrollDeadzonePx) {
                                movedBeyondSlop = true
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                val scrollScale = TouchpadPhysics.computeScrollScale(
                                    density = safeDensity,
                                    scrollSpeed = tuningConfig.scrollSpeed,
                                    naturalScroll = tuningConfig.naturalScroll
                                )
                                val phase = if (!scrollGestureBegun) {
                                    scrollGestureBegun = true
                                    "Began"
                                } else {
                                    "Changed"
                                }
                                val outDx = dx * scrollScale
                                val outDy = dy * scrollScale
                                emitOrBatchScroll(nx, ny, outDx, outDy, phase)
                                // Exponential velocity smoothing for silky Choreographer release
                                val instVx = (outDx * 16.667f) / dt
                                val instVy = (outDy * 16.667f) / dt
                                scrollVelX = scrollVelX * 0.35f + instVx * 0.65f
                                scrollVelY = scrollVelY * 0.35f + instVy * 0.65f
                                lastX = cx
                                lastY = cy
                                lastScrollTimeMs = eventTimeMs
                            }
                        }
                        TwoFingerGestureMode.UNDECIDED -> Unit
                    }
                    return true
                }

                // 1-finger active
                if (pointerCount == 1 && maxPointerCount == 1) {
                    val x0 = scratchX[0]
                    val y0 = scratchY[0]
                    val dx = x0 - lastX
                    val dy = y0 - lastY
                    val totalDist = hypot((x0 - downX).toDouble(), (y0 - downY).toDouble())
                    if (totalDist > touchSlopPx) {
                        movedBeyondSlop = true
                        cancelLongPress()
                    }
                    if (!isDirectMode() && totalDist > pointerMoveSlopPx) {
                        pointerMoveActive = true
                    }
                    if (movedBeyondSlop && isDirectMode()) {
                        if (!isDragging) {
                            isDragging = true
                            dragLockOrigin = DragOrigin.NONE
                            sendRemoteLeftDown(downNx, downNy, useCurrentPos = false)
                        }
                        val (nx, ny) = viewport.mapTouchToNormalized(x0, y0)
                        emitOrBatchAbsoluteMove(nx, ny)
                    } else if (!isDirectMode() && (movedBeyondSlop || pointerMoveActive)) {
                        if (movedBeyondSlop && tuningConfig.preset == GesturePreset.CHORDED_MODIFIER && modifierArmed) {
                            if (!chordedSecondaryUsed) {
                                clearModifierAnchor()
                                isDragging = true
                                dragLockOrigin = DragOrigin.SINGLE_FINGER
                                onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                                sendRemoteLeftDown(downNx, downNy, useCurrentPos = true)
                            } else {
                                lastX = x0
                                lastY = y0
                                lastMoveTimeMs = eventTimeMs
                                return true
                            }
                        }
                        if (movedBeyondSlop && tapDragArmed && !isDragging) {
                            tapDragArmed = false
                            isDragging = true
                            dragLockOrigin = DragOrigin.SINGLE_FINGER
                            onHapticEvent(TouchpadHapticKind.DRAG_LOCK_ENGAGE)
                            sendRemoteLeftDown(downNx, downNy, useCurrentPos = true)
                        }
                        if (dx != 0f || dy != 0f) {
                            emitOrBatchRawPointerDelta(dx, dy, lastMoveTimeMs, eventTimeMs)
                        }
                    }
                    lastX = x0
                    lastY = y0
                    lastMoveTimeMs = eventTimeMs
                }
                return true
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                cancelLongPress()
                tapDragArmed = false
                val x0 = scratchX[0]
                val y0 = scratchY[0]
                val (nx, ny) = viewport.mapTouchToNormalized(x0, y0)
                val elapsed = eventTimeMs - downTimeMs

                if (canceled) {
                    recordThreeFingerCancelIfApplicable()
                }

                val wasLongPressConsumed = longPressConsumed
                val wasChordedConsumed = chordedGestureConsumed
                val wasModifierArmedAtUp = modifierArmed
                val wasModifierArmedInGesture = modifierWasArmedInGesture
                val wasDragging = isDragging
                val wasDragLockResumed = dragLockResumed
                val currentDragOrigin = dragLockOrigin
                val wasScrolling = scrollGestureBegun
                val twoFingerModeAtUp = twoFingerClassifier.mode
                val wasTwoFingerBackForward = twoFingerBackForwardTriggered
                val wasThreeFingerTapCandidate = threeFingerTapCandidate &&
                    !threeFingerTriggeredInGesture &&
                    tuningConfig.preset == GesturePreset.MAC_NATIVE &&
                    tuningConfig.threeFingerRole == ThreeFingerRole.WORKSPACE_GESTURES
                val threeFingerElapsed = eventTimeMs - threeFingerStartTimeMs

                longPressConsumed = false
                chordedGestureConsumed = false
                chordedSecondaryActive = false
                chordedSecondaryUsed = false
                anchorPointerId = INVALID_POINTER_ID
                secondaryPointerId = INVALID_POINTER_ID
                modifierWasArmedInGesture = false
                scrollGestureBegun = false
                threeFingerTriggeredInGesture = false
                threeFingerTapCandidate = false
                threeFingerDragActive = false
                threeFingerDragLifting = false
                threeFingerContactInGesture = false
                threeFingerCancelRecordedInGesture = false
                twoFingerBackForwardTriggered = false
                threeFingerWorkspace.reset()
                chordedWorkspace.reset()
                twoFingerClassifier.reset()
                twoFingerBackForward.reset()
                clearModifierAnchor()

                if (canceled) {
                    cancelDragLockAndRelease(nx, ny)
                    if (wasScrolling) {
                        onScroll(nx, ny, 0f, 0f, "Ended")
                    }
                    return true
                }

                if (wasLongPressConsumed || wasChordedConsumed) {
                    cancelDragLockAndRelease(nx, ny)
                    return true
                }

                if (wasModifierArmedAtUp) {
                    cancelDragLockAndRelease(nx, ny)
                    return true
                }

                if (wasDragging) {
                    val isTapCancelOfResumedDragLock = wasDragLockResumed && !movedBeyondSlop
                    val eligibleForDragLock = tuningConfig.dragLockEnabled &&
                        !isDirectMode() &&
                        dragUseCurrentPos &&
                        !isTapCancelOfResumedDragLock &&
                        currentDragOrigin != DragOrigin.NONE
                    if (eligibleForDragLock) {
                        startDragLock(nx, ny, currentDragOrigin)
                    } else {
                        cancelDragLockAndRelease(nx, ny)
                    }
                    return true
                }

                if (wasTwoFingerBackForward) {
                    return true
                }

                if (wasScrolling) {
                    startScrollMomentum(nx, ny)
                    return true
                }

                if (maxPointerCount >= 3) {
                    if (wasThreeFingerTapCandidate &&
                        maxPointerCount == 3 &&
                        !movedBeyondSlop &&
                        threeFingerElapsed in 0L until WorkspaceSwipeClassifier.MAX_TAP_DURATION_MS
                    ) {
                        romConflictDetector.recordThreeFingerSuccess()
                        emitGestureAction(
                            RemoteDesktopGestureAction.MIDDLE_CLICK,
                            TouchpadHapticKind.GESTURE_TRIGGER
                        )
                    }
                    return true
                }

                if (maxPointerCount == 2 && twoFingerModeAtUp == TwoFingerGestureMode.SCROLL && movedBeyondSlop) {
                    startScrollMomentum(nx, ny)
                    return true
                }

                if (maxPointerCount == 2 && twoFingerModeAtUp == TwoFingerGestureMode.PINCH) {
                    return true
                }

                if (!movedBeyondSlop && elapsed < 320L && !wasModifierArmedInGesture) {
                    if (maxPointerCount == 2) {
                        val useCur = !isDirectMode()
                        onHapticEvent(TouchpadHapticKind.RIGHT_CLICK)
                        onButton(nx, ny, "Right", true, useCur)
                        onButton(nx, ny, "Right", false, useCur)
                    } else if (maxPointerCount == 1) {
                        val useCur = !isDirectMode()
                        onHapticEvent(TouchpadHapticKind.LIGHT_TAP)
                        onButton(nx, ny, "Left", true, useCur)
                        onButton(nx, ny, "Left", false, useCur)
                        if (useCur) {
                            lastTapUpTimeMs = eventTimeMs
                            lastTapUpX = x0
                            lastTapUpY = y0
                        }
                    }
                }
                return true
            }
        }
        return false
    }

    fun onHoverEvent(event: MotionEvent): Boolean {
        val stylusHandler = onStylus ?: return false
        val stylusIdx = findStylusPointerIndex(event)
        if (stylusIdx < 0) return false
        val viewport = getViewportRect()
        if (!viewport.isValid) return false
        val action = event.actionMasked
        if (action != MotionEvent.ACTION_HOVER_ENTER &&
            action != MotionEvent.ACTION_HOVER_MOVE &&
            action != MotionEvent.ACTION_HOVER_EXIT
        ) {
            return false
        }
        val isHover = action != MotionEvent.ACTION_HOVER_EXIT
        palmGuard.recordStylusActivity(event.eventTime, inContactOrHover = isHover)
        val (nx, ny) = viewport.mapTouchToNormalized(event.getX(stylusIdx), event.getY(stylusIdx))
        val isEraser = event.getToolType(stylusIdx) == MotionEvent.TOOL_TYPE_ERASER
        val isBarrel = isStylusBarrelPressed(event)
        val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
            tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT, stylusIdx),
            orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION, stylusIdx)
        )
        val flags = StylusTiltConverter.buildFlags(
            isContact = false,
            isHover = isHover,
            isBarrelPressed = isBarrel,
            isEraser = isEraser
        )
        val immediate = action == MotionEvent.ACTION_HOVER_ENTER || action == MotionEvent.ACTION_HOVER_EXIT
        stylusHandler(nx, ny, 0f, tiltX, tiltY, flags, immediate)
        return true
    }

    private fun handleStylusTouchEvent(
        event: MotionEvent,
        stylusIdx: Int,
        viewport: VideoViewportRect
    ): Boolean {
        val stylusHandler = onStylus ?: return false
        val action = event.actionMasked
        val actionIdx = event.actionIndex

        // If a non-stylus finger touched/lifted while stylus is active, keep stylus tracking smoothly.
        val isStylusUp = (action == MotionEvent.ACTION_UP) ||
            (action == MotionEvent.ACTION_CANCEL) ||
            (action == MotionEvent.ACTION_POINTER_UP && actionIdx == stylusIdx)
        val isStylusDown = (action == MotionEvent.ACTION_DOWN) ||
            (action == MotionEvent.ACTION_POINTER_DOWN && actionIdx == stylusIdx)
        val isContact = !isStylusUp && !isCanceledEvent(event)

        palmGuard.recordStylusActivity(event.eventTime, inContactOrHover = isContact)
        cancelLongPress()
        stopMomentum()
        clearModifierAnchor()

        val (nx, ny) = viewport.mapTouchToNormalized(event.getX(stylusIdx), event.getY(stylusIdx))
        if (remoteLeftButtonDown || dragLockPending) {
            cancelDragLockAndRelease(nx, ny)
        }
        val isEraser = event.getToolType(stylusIdx) == MotionEvent.TOOL_TYPE_ERASER
        val isBarrel = isStylusBarrelPressed(event)
        val flags = StylusTiltConverter.buildFlags(
            isContact = isContact,
            isHover = false,
            isBarrelPressed = isBarrel,
            isEraser = isEraser
        )

        // Consume batched 240-360Hz historical stylus samples on ACTION_MOVE so curved ink
        // strokes, pressure ramps, and tilt changes are never discarded between VSYNC frames.
        val historySize = if (action == MotionEvent.ACTION_MOVE && !isCanceledEvent(event)) {
            event.historySize
        } else {
            0
        }
        if (historySize > 0) {
            for (h in 0 until historySize) {
                val (hnx, hny) = viewport.mapTouchToNormalized(
                    event.getHistoricalX(stylusIdx, h),
                    event.getHistoricalY(stylusIdx, h)
                )
                val (hTiltX, hTiltY) = StylusTiltConverter.computeNormalizedTilt(
                    tiltRad = event.getHistoricalAxisValue(MotionEvent.AXIS_TILT, stylusIdx, h),
                    orientationRad = event.getHistoricalAxisValue(MotionEvent.AXIS_ORIENTATION, stylusIdx, h)
                )
                val hPressure = StylusTiltConverter.normalizePressure(
                    event.getHistoricalPressure(stylusIdx, h),
                    isContact
                )
                stylusHandler(hnx, hny, hPressure, hTiltX, hTiltY, flags, isContact)
            }
        }

        val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
            tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT, stylusIdx),
            orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION, stylusIdx)
        )
        val pressure = StylusTiltConverter.normalizePressure(event.getPressure(stylusIdx), isContact)
        val immediate = isStylusDown || isStylusUp || (isContact && historySize > 0)
        stylusHandler(nx, ny, pressure, tiltX, tiltY, flags, immediate)
        return true
    }

    private fun isStylusBarrelPressed(event: MotionEvent): Boolean {
        val mask = MotionEvent.BUTTON_STYLUS_PRIMARY or
            MotionEvent.BUTTON_STYLUS_SECONDARY or
            MotionEvent.BUTTON_SECONDARY
        return (event.buttonState and mask) != 0
    }

    private fun startScrollMomentum(nx: Float, ny: Float) {
        if (!tuningConfig.scrollInertiaEnabled || (abs(scrollVelX) < 1.5f && abs(scrollVelY) < 1.5f)) {
            scrollVelX = 0f
            scrollVelY = 0f
            // Always terminate a begun macOS/Windows scroll phase cleanly even when inertia is disabled.
            onScroll(nx, ny, 0f, 0f, "Ended")
            return
        }
        momentumNx = nx
        momentumNy = ny
        momentumActive = true
        lastMomentumFrameNanos = 0L
        try {
            scheduler.postMomentumFrame(::onMomentumFrame)
        } catch (_: Throwable) {
            momentumActive = false
            onScroll(nx, ny, 0f, 0f, "Ended")
        }
    }

    internal fun stopMomentum() {
        val wasActive = momentumActive
        if (wasActive) {
            momentumActive = false
            try {
                scheduler.removeMomentumFrame()
            } catch (_: Throwable) {
            }
            onScroll(momentumNx, momentumNy, 0f, 0f, "Ended")
        }
        scrollVelX = 0f
        scrollVelY = 0f
        lastMomentumFrameNanos = 0L
    }

    private fun cancelLongPress() {
        longPressRunnable?.let { scheduler.removeCallbacks(it) }
        longPressRunnable = null
    }

    /**
     * Cleanly terminates any in-progress momentum scroll, active 2-finger scroll phase, pending
     * Drag Lock, armed chorded modifier ring, or held touchpad/direct-touch Left-button drag so
     * switching hosts, losing window focus, or stopping the Activity never strands a stuck drag
     * or unended macOS momentum phase on the remote host.
     */
    fun cancelActiveGestures() {
        stopMomentum()
        cancelLongPress()
        clearModifierAnchor()
        tapDragArmed = false
        longPressConsumed = false
        palmSuppressedGesture = false
        pointerMoveActive = false
        pointerVelocityFilter.reset()
        threeFingerTriggeredInGesture = false
        threeFingerTapCandidate = false
        threeFingerDragActive = false
        threeFingerDragLifting = false
        threeFingerContactInGesture = false
        threeFingerCancelRecordedInGesture = false
        twoFingerBackForwardTriggered = false
        anchorPointerId = INVALID_POINTER_ID
        secondaryPointerId = INVALID_POINTER_ID
        modifierWasArmedInGesture = false
        chordedSecondaryActive = false
        chordedSecondaryUsed = false
        chordedGestureConsumed = false
        chordedPrecisionDragMoved = false
        chordedPrecisionDragResumed = false
        threeFingerWorkspace.reset()
        chordedWorkspace.reset()
        twoFingerClassifier.reset()
        twoFingerBackForward.reset()

        val viewport = getViewportRect()
        if (remoteLeftButtonDown || dragLockPending || isDragging) {
            val (nx, ny) = if (viewport.isValid) {
                viewport.mapTouchToNormalized(lastX, lastY)
            } else {
                dragLockLastNx to dragLockLastNy
            }
            cancelDragLockAndRelease(nx, ny)
        }
        if (scrollGestureBegun) {
            scrollGestureBegun = false
            val (nx, ny) = if (viewport.isValid) {
                viewport.mapTouchToNormalized(lastX, lastY)
            } else {
                momentumNx to momentumNy
            }
            onScroll(nx, ny, 0f, 0f, "Ended")
        }
    }

    fun release() {
        cancelActiveGestures()
        palmGuard.reset()
        romConflictDetector.reset()
    }

    internal fun armMomentumForTest(nx: Float, ny: Float, vx: Float, vy: Float) {
        scrollVelX = vx
        scrollVelY = vy
        startScrollMomentum(nx, ny)
    }

    internal fun armActiveDragForTest(nx: Float, ny: Float, useCurrentPos: Boolean = true) {
        downNx = nx
        downNy = ny
        isDragging = true
        dragLockOrigin = if (useCurrentPos) DragOrigin.SINGLE_FINGER else DragOrigin.NONE
        sendRemoteLeftDown(nx, ny, useCurrentPos)
    }

    internal fun armActiveScrollForTest(nx: Float, ny: Float) {
        momentumNx = nx
        momentumNy = ny
        scrollGestureBegun = true
        onScroll(nx, ny, 0f, 10f, "Began")
    }

    companion object {
        // MotionEvent.FLAG_CANCELED (0x20, API 33 constant safe to test on all API levels)
        private const val MOTION_EVENT_FLAG_CANCELED: Int = 0x20
        private const val MAX_TRACKED_POINTERS: Int = 10
        private const val INVALID_POINTER_ID: Int = -1

        internal const val MODIFIER_ARM_DELAY_MS: Long = 220L
        internal const val TOUCHPAD_LONG_PRESS_DELAY_MS: Long = 350L
        internal const val DIRECT_LONG_PRESS_DELAY_MS: Long = 420L
        internal const val DRAG_LOCK_TIMEOUT_MS: Long = 250L
        internal const val THREE_FINGER_RELOCK_WINDOW_MS: Long = 160L
    }
}
