package app.vela.android.input

import android.os.Handler
import android.os.Looper
import android.view.Choreographer
import android.view.MotionEvent
import app.vela.android.video.VideoViewportRect
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.pow

/**
 * Pure JVM-testable DPI & frame-time (`dt`) normalized trackpad physics.
 * Guarantees consistent pointer feel across 60Hz/90Hz/120Hz touch sampling and across
 * 1.5x tablets, 2.5x foldables, and 3.5x phones using a smooth cubic S-curve gain.
 */
internal object TouchpadPhysics {
    const val TOUCH_SLOP_DP = 6f
    const val TAP_DRAG_SLOP_DP = 24f
    const val SCROLL_DEADZONE_DP = 1.5f
    const val REFERENCE_DENSITY = 2.625f
    const val MIN_GAIN = 0.72f
    const val MAX_GAIN = 2.35f
    const val SLOW_VELOCITY_DP_PER_SEC = 80f
    const val FAST_VELOCITY_DP_PER_SEC = 700f
    const val MIN_DT_MS = 2L
    const val MAX_DT_MS = 50L
    const val MOMENTUM_BASE_DECAY_PER_16MS = 0.90

    fun safeDensity(density: Float): Float =
        if (density.isFinite() && density > 0.25f) density else 1f

    fun touchSlopPx(density: Float): Float = TOUCH_SLOP_DP * safeDensity(density)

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
     * Normalizes raw pixel motion `(dxPx, dyPx)` over `dtMs` at `density` into smooth,
     * DPI- and refresh-rate-invariant relative pointer deltas.
     */
    fun computePointerDelta(
        dxPx: Float,
        dyPx: Float,
        dtMs: Long,
        density: Float
    ): Pair<Float, Float> {
        if (!dxPx.isFinite() || !dyPx.isFinite() || (dxPx == 0f && dyPx == 0f)) {
            return 0f to 0f
        }
        val d = safeDensity(density)
        val clampedDtMs = dtMs.coerceIn(MIN_DT_MS, MAX_DT_MS)
        val distDp = hypot(dxPx.toDouble(), dyPx.toDouble()).toFloat() / d
        val velocityDpPerSec = distDp / (clampedDtMs / 1000f)
        val gain = computeGainForVelocity(velocityDpPerSec)
        val densityNormScale = (REFERENCE_DENSITY / d) * gain
        return (dxPx * densityNormScale) to (dyPx * densityNormScale)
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
 * of [TouchpadGestureEngine] momentum termination and active drag cancellation.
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
 * Silky mobile touchpad, stylus & direct-touch gesture engine:
 * - DPI + `dt` normalized smooth S-curve pointer acceleration & slop thresholds.
 * - True 120Hz `Choreographer`-driven scroll momentum (frame-rate independent decay).
 * - Continuous 2-finger pinch-to-zoom deltas.
 * - Full-pointer stylus/eraser scanning + 150ms palm-rejection window + `FLAG_CANCELED` hygiene.
 * - Zero conflict with Android 10+ edge back gestures or Chinese ROM 3-finger screenshot gestures.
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
    private val scheduler: TouchpadGestureScheduler = AndroidTouchpadGestureScheduler()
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
        ) -> Unit)? = null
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
        scheduler = AndroidTouchpadGestureScheduler()
    )

    private val safeDensity = TouchpadPhysics.safeDensity(density)
    private val threeFingerSwipe = ThreeFingerSpaceSwipeClassifier(safeDensity)
    private val twoFingerClassifier = TwoFingerPinchOrScrollClassifier(safeDensity)
    private val palmGuard = StylusPalmRejectionGuard()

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
    private var isDragging = false
    private var dragUseCurrentPos = true
    private var longPressConsumed = false
    private var palmSuppressedGesture = false
    private var scrollGestureBegun = false
    private var threeFingerTriggeredInGesture = false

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

    fun onTouchEvent(event: MotionEvent): Boolean {
        val viewport = getViewportRect()
        if (!viewport.isValid) return false

        // Scan ALL pointers for stylus/eraser so a resting palm at index 0 never blocks a stylus at index 1!
        val stylusIdx = findStylusPointerIndex(event)
        if (stylusIdx >= 0) {
            return handleStylusTouchEvent(event, stylusIdx, viewport)
        }

        // Reject incidental palm/hand touches within 150ms of active stylus hover or contact.
        if (palmGuard.shouldRejectFinger(event.eventTime)) {
            if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                palmSuppressedGesture = true
            } else if (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL) {
                palmSuppressedGesture = false
            }
            cancelLongPress()
            return true
        }
        if (palmSuppressedGesture) {
            if (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL) {
                palmSuppressedGesture = false
            }
            return true
        }

        val touchSlopPx = TouchpadPhysics.touchSlopPx(safeDensity)
        val tapDragSlopPx = TouchpadPhysics.tapDragSlopPx(safeDensity)
        val scrollDeadzonePx = TouchpadPhysics.scrollDeadzonePx(safeDensity)

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                stopMomentum()
                downX = event.x
                downY = event.y
                lastX = event.x
                lastY = event.y
                downTimeMs = event.eventTime
                lastMoveTimeMs = event.eventTime
                maxPointerCount = 1
                movedBeyondSlop = false
                isDragging = false
                longPressConsumed = false
                scrollGestureBegun = false
                threeFingerTriggeredInGesture = false
                threeFingerSwipe.reset()
                twoFingerClassifier.reset()

                val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
                downNx = nx
                downNy = ny

                val direct = isDirectMode()
                tapDragArmed = !direct &&
                    (event.eventTime - lastTapUpTimeMs) in 1L..280L &&
                    hypot((event.x - lastTapUpX).toDouble(), (event.y - lastTapUpY).toDouble()) < tapDragSlopPx

                val holdDelayMs = if (direct) 420L else 350L
                longPressRunnable = Runnable {
                    if (!movedBeyondSlop && maxPointerCount == 1) {
                        if (isDirectMode()) {
                            longPressConsumed = true
                            onHapticFeedback()
                            onButton(nx, ny, "Right", true, false)
                            onButton(nx, ny, "Right", false, false)
                        } else {
                            isDragging = true
                            dragUseCurrentPos = true
                            onHapticFeedback()
                            onButton(nx, ny, "Left", true, true)
                        }
                    }
                }
                scheduler.postDelayed(longPressRunnable!!, holdDelayMs)
                return true
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                cancelLongPress()
                tapDragArmed = false
                if (isDragging) {
                    isDragging = false
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    onButton(nx, ny, "Left", false, dragUseCurrentPos)
                }
                maxPointerCount = maxOf(maxPointerCount, event.pointerCount)
                if (event.pointerCount == 2 && !threeFingerTriggeredInGesture) {
                    val x0 = event.getX(0)
                    val y0 = event.getY(0)
                    val x1 = event.getX(1)
                    val y1 = event.getY(1)
                    lastX = (x0 + x1) * 0.5f
                    lastY = (y0 + y1) * 0.5f
                    lastScrollTimeMs = event.eventTime
                    scrollVelX = 0f
                    scrollVelY = 0f
                    scrollGestureBegun = false
                    twoFingerClassifier.start(x0, y0, x1, y1)
                } else if (event.pointerCount == 3) {
                    if (scrollGestureBegun) {
                        val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                        onScroll(nx, ny, 0f, 0f, "Ended")
                        scrollGestureBegun = false
                    }
                    twoFingerClassifier.reset()
                    val cx = (event.getX(0) + event.getX(1) + event.getX(2)) / 3f
                    val cy = (event.getY(0) + event.getY(1) + event.getY(2)) / 3f
                    threeFingerSwipe.start(cx, cy)
                }
                return true
            }

            MotionEvent.ACTION_POINTER_UP -> {
                if (isCanceledEvent(event)) {
                    cancelLongPress()
                    tapDragArmed = false
                    if (isDragging) {
                        isDragging = false
                        val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                        onButton(nx, ny, "Left", false, dragUseCurrentPos)
                    }
                    if (scrollGestureBegun) {
                        val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                        onScroll(nx, ny, 0f, 0f, "Ended")
                        scrollGestureBegun = false
                    }
                    twoFingerClassifier.reset()
                    movedBeyondSlop = true
                    return true
                }
                val remaining = event.pointerCount - 1
                if (remaining == 1 && twoFingerClassifier.mode == TwoFingerGestureMode.SCROLL && scrollGestureBegun) {
                    val (nx, ny) = viewport.mapTouchToNormalized(lastX, lastY)
                    scrollGestureBegun = false
                    twoFingerClassifier.reset()
                    startScrollMomentum(nx, ny)
                } else if (remaining == 2 && !threeFingerTriggeredInGesture) {
                    // Brief accidental 3rd palm/edge touch lifted without triggering Space swipe:
                    // seamlessly re-anchor 2-finger scroll on the two remaining fingers.
                    val upIdx = event.actionIndex
                    var idxA = -1
                    var idxB = -1
                    for (i in 0 until event.pointerCount) {
                        if (i == upIdx) continue
                        if (idxA < 0) idxA = i else { idxB = i; break }
                    }
                    if (idxA >= 0 && idxB >= 0) {
                        val x0 = event.getX(idxA)
                        val y0 = event.getY(idxA)
                        val x1 = event.getX(idxB)
                        val y1 = event.getY(idxB)
                        lastX = (x0 + x1) * 0.5f
                        lastY = (y0 + y1) * 0.5f
                        lastScrollTimeMs = event.eventTime
                        scrollVelX = 0f
                        scrollVelY = 0f
                        scrollGestureBegun = false
                        twoFingerClassifier.start(x0, y0, x1, y1)
                    }
                }
                return true
            }

            MotionEvent.ACTION_MOVE -> {
                if (longPressConsumed) return true

                if (event.pointerCount == 3) {
                    val cx = (event.getX(0) + event.getX(1) + event.getX(2)) / 3f
                    val cy = (event.getY(0) + event.getY(1) + event.getY(2)) / 3f
                    val dir = threeFingerSwipe.onMove(cx, cy)
                    if (dir != null) {
                        movedBeyondSlop = true
                        threeFingerTriggeredInGesture = true
                        onSwitchSpace(dir)
                        return true
                    }
                    return !threeFingerSwipe.isRejected
                }

                if (event.pointerCount == 2 && !threeFingerTriggeredInGesture) {
                    val x0 = event.getX(0)
                    val y0 = event.getY(0)
                    val x1 = event.getX(1)
                    val y1 = event.getY(1)
                    val cx = (x0 + x1) * 0.5f
                    val cy = (y0 + y1) * 0.5f
                    val result = twoFingerClassifier.onMove(x0, y0, x1, y1)

                    when (result.mode) {
                        TwoFingerGestureMode.PINCH -> {
                            movedBeyondSlop = true
                            if (result.pinchDelta != 0f) {
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                onPinchZoom(result.pinchDelta, nx, ny)
                            }
                            lastX = cx
                            lastY = cy
                            lastScrollTimeMs = event.eventTime
                        }
                        TwoFingerGestureMode.SCROLL -> {
                            val dx = cx - lastX
                            val dy = cy - lastY
                            val dt = (event.eventTime - lastScrollTimeMs).coerceIn(2L, 50L)
                            val dist = hypot(dx.toDouble(), dy.toDouble())
                            if (!scrollGestureBegun || dist > scrollDeadzonePx) {
                                movedBeyondSlop = true
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                val scrollScale = 1.4f * (TouchpadPhysics.REFERENCE_DENSITY / safeDensity)
                                val phase = if (!scrollGestureBegun) {
                                    scrollGestureBegun = true
                                    "Began"
                                } else {
                                    "Changed"
                                }
                                onScroll(nx, ny, dx * scrollScale, dy * scrollScale, phase)
                                // Exponential velocity smoothing for silky Choreographer release
                                val instVx = (dx * scrollScale * 16.667f) / dt
                                val instVy = (dy * scrollScale * 16.667f) / dt
                                scrollVelX = scrollVelX * 0.35f + instVx * 0.65f
                                scrollVelY = scrollVelY * 0.35f + instVy * 0.65f
                                lastX = cx
                                lastY = cy
                                lastScrollTimeMs = event.eventTime
                            }
                        }
                        TwoFingerGestureMode.UNDECIDED -> Unit
                    }
                    return true
                }

                if (event.pointerCount == 1 && maxPointerCount == 1) {
                    val dx = event.x - lastX
                    val dy = event.y - lastY
                    val dtMs = (event.eventTime - lastMoveTimeMs).coerceAtLeast(1L)
                    val totalDist = hypot((event.x - downX).toDouble(), (event.y - downY).toDouble())
                    if (totalDist > touchSlopPx) {
                        movedBeyondSlop = true
                        cancelLongPress()
                    }
                    if (movedBeyondSlop) {
                        if (isDirectMode()) {
                            if (!isDragging) {
                                isDragging = true
                                dragUseCurrentPos = false
                                onButton(downNx, downNy, "Left", true, false)
                            }
                            val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
                            onMoveAbsolute(nx, ny)
                        } else {
                            if (tapDragArmed && !isDragging) {
                                tapDragArmed = false
                                isDragging = true
                                dragUseCurrentPos = true
                                onHapticFeedback()
                                onButton(downNx, downNy, "Left", true, true)
                            }
                            val (outDx, outDy) = TouchpadPhysics.computePointerDelta(
                                dxPx = dx,
                                dyPx = dy,
                                dtMs = dtMs,
                                density = safeDensity
                            )
                            if (outDx != 0f || outDy != 0f) {
                                onMoveDelta(outDx, outDy)
                            }
                        }
                    }
                    lastX = event.x
                    lastY = event.y
                    lastMoveTimeMs = event.eventTime
                }
                return true
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                val canceled = isCanceledEvent(event)
                cancelLongPress()
                tapDragArmed = false
                val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
                val elapsed = event.eventTime - downTimeMs

                if (longPressConsumed) {
                    longPressConsumed = false
                    return true
                }

                if (isDragging) {
                    isDragging = false
                    onButton(nx, ny, "Left", false, dragUseCurrentPos)
                    return true
                }

                val twoFingerModeAtUp = twoFingerClassifier.mode
                val wasScrolling = scrollGestureBegun
                scrollGestureBegun = false
                threeFingerTriggeredInGesture = false
                threeFingerSwipe.reset()
                twoFingerClassifier.reset()

                if (canceled) {
                    if (wasScrolling) {
                        onScroll(nx, ny, 0f, 0f, "Ended")
                    }
                    return true
                }
                if (wasScrolling) {
                    startScrollMomentum(nx, ny)
                    return true
                }
                if (maxPointerCount >= 3) {
                    return true
                }

                if (maxPointerCount == 2 && twoFingerModeAtUp == TwoFingerGestureMode.SCROLL && movedBeyondSlop) {
                    startScrollMomentum(nx, ny)
                    return true
                }

                if (maxPointerCount == 2 && twoFingerModeAtUp == TwoFingerGestureMode.PINCH) {
                    return true
                }

                if (!movedBeyondSlop && elapsed < 320L) {
                    if (maxPointerCount == 2) {
                        val useCur = !isDirectMode()
                        onButton(nx, ny, "Right", true, useCur)
                        onButton(nx, ny, "Right", false, useCur)
                    } else if (maxPointerCount == 1) {
                        val useCur = !isDirectMode()
                        onButton(nx, ny, "Left", true, useCur)
                        onButton(nx, ny, "Left", false, useCur)
                        if (useCur) {
                            lastTapUpTimeMs = event.eventTime
                            lastTapUpX = event.x
                            lastTapUpY = event.y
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

        val (nx, ny) = viewport.mapTouchToNormalized(event.getX(stylusIdx), event.getY(stylusIdx))
        val isEraser = event.getToolType(stylusIdx) == MotionEvent.TOOL_TYPE_ERASER
        val isBarrel = isStylusBarrelPressed(event)
        val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
            tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT, stylusIdx),
            orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION, stylusIdx)
        )
        val pressure = StylusTiltConverter.normalizePressure(event.getPressure(stylusIdx), isContact)
        val flags = StylusTiltConverter.buildFlags(
            isContact = isContact,
            isHover = false,
            isBarrelPressed = isBarrel,
            isEraser = isEraser
        )
        val immediate = isStylusDown || isStylusUp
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
        if (abs(scrollVelX) < 1.5f && abs(scrollVelY) < 1.5f) {
            // Always terminate a begun macOS/Windows scroll phase cleanly even on slow lift.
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
     * Cleanly terminates any in-progress momentum scroll, active 2-finger scroll phase, or held
     * touchpad/direct-touch Left-button drag so switching hosts, losing window focus, or stopping
     * the Activity never strands a stuck drag or unended macOS momentum phase on the remote host.
     */
    fun cancelActiveGestures() {
        stopMomentum()
        cancelLongPress()
        tapDragArmed = false
        longPressConsumed = false
        palmSuppressedGesture = false
        threeFingerTriggeredInGesture = false
        threeFingerSwipe.reset()
        twoFingerClassifier.reset()
        val viewport = getViewportRect()
        if (isDragging) {
            isDragging = false
            val (nx, ny) = if (viewport.isValid) {
                viewport.mapTouchToNormalized(lastX, lastY)
            } else {
                downNx to downNy
            }
            onButton(nx, ny, "Left", false, dragUseCurrentPos)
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
        dragUseCurrentPos = useCurrentPos
        onButton(nx, ny, "Left", true, useCurrentPos)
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
    }
}
