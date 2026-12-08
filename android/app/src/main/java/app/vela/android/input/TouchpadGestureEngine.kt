package app.vela.android.input

import android.os.Handler
import android.os.Looper
import android.view.MotionEvent
import app.vela.android.video.VideoViewportRect
import kotlin.math.abs
import kotlin.math.hypot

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

    private fun dpToPx(dp: Float): Float = dp * density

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

    /**
     * Evaluates a 3-finger centroid move.
     * Returns `+1` (next/right Space, swipe left: dx < 0), `-1` (prev/left Space, swipe right: dx > 0),
     * or `null` if threshold not reached, already triggered, or rejected as vertical/diagonal.
     */
    fun onMove(cx: Float, cy: Float): Int? {
        if (!active || triggered || rejected) return null
        val dx = cx - anchorX
        val dy = cy - anchorY
        val absDx = abs(dx)
        val absDy = abs(dy)
        val triggerThresholdPx = dpToPx(SWIPE_THRESHOLD_DP)
        val verticalRejectPx = dpToPx(VERTICAL_REJECT_DP)

        // Reject early when fingers clearly travel vertically or diagonally so ROM 3-finger gestures stay untouched.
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
    val pinchSteps: List<Float> = emptyList()
)

/**
 * Pure JVM-testable classifier distinguishing 2-finger pinch-to-zoom from 2-finger parallel scroll.
 * - Pinch latches when `|spanDelta| > dpToPx(28f)` AND `|spanDelta| > 1.35 * centroidDist`.
 * - Once latched as PINCH, 2-finger scroll is suppressed for the entire gesture and quantized
 *   `+0.15f` / `-0.15f` zoom steps are emitted every `dpToPx(34f)` span change.
 * - Parallel movement with small span delta latches SCROLL so scrolling remains immediate and crisp.
 */
internal class TwoFingerPinchOrScrollClassifier(private val density: Float = 1f) {
    var mode: TwoFingerGestureMode = TwoFingerGestureMode.UNDECIDED
        private set

    private var active = false
    private var anchorCx = 0f
    private var anchorCy = 0f
    private var anchorSpan = 0f
    private var lastPinchStepSpan = 0f

    private fun dpToPx(dp: Float): Float = dp * density

    fun reset() {
        active = false
        mode = TwoFingerGestureMode.UNDECIDED
        anchorCx = 0f
        anchorCy = 0f
        anchorSpan = 0f
        lastPinchStepSpan = 0f
    }

    fun start(x0: Float, y0: Float, x1: Float, y1: Float) {
        active = true
        mode = TwoFingerGestureMode.UNDECIDED
        anchorCx = (x0 + x1) * 0.5f
        anchorCy = (y0 + y1) * 0.5f
        anchorSpan = hypot((x1 - x0).toDouble(), (y1 - y0).toDouble()).toFloat()
        lastPinchStepSpan = anchorSpan
    }

    fun onMove(x0: Float, y0: Float, x1: Float, y1: Float): TwoFingerMoveResult {
        if (!active) return TwoFingerMoveResult(TwoFingerGestureMode.UNDECIDED)

        val cx = (x0 + x1) * 0.5f
        val cy = (y0 + y1) * 0.5f
        val currentSpan = hypot((x1 - x0).toDouble(), (y1 - y0).toDouble()).toFloat()
        val spanDelta = currentSpan - anchorSpan
        val absSpanDelta = abs(spanDelta)
        val centroidDist = hypot((cx - anchorCx).toDouble(), (cy - anchorCy).toDouble()).toFloat()

        val pinchTriggerPx = dpToPx(PINCH_TRIGGER_DP)
        val pinchStepPx = dpToPx(PINCH_STEP_DP)
        val scrollTriggerPx = dpToPx(SCROLL_TRIGGER_DP)

        if (mode == TwoFingerGestureMode.UNDECIDED) {
            if (absSpanDelta > pinchTriggerPx && absSpanDelta > PINCH_SPAN_TO_CENTROID_RATIO * centroidDist) {
                mode = TwoFingerGestureMode.PINCH
            } else if (centroidDist >= scrollTriggerPx && centroidDist > PINCH_SPAN_TO_CENTROID_RATIO * absSpanDelta) {
                mode = TwoFingerGestureMode.SCROLL
            }
        }

        if (mode == TwoFingerGestureMode.PINCH) {
            val steps = mutableListOf<Float>()
            while (abs(currentSpan - lastPinchStepSpan) >= pinchStepPx) {
                val delta = currentSpan - lastPinchStepSpan
                if (delta > 0f) {
                    steps.add(+PINCH_SCALE_STEP)
                    lastPinchStepSpan += pinchStepPx
                } else {
                    steps.add(-PINCH_SCALE_STEP)
                    lastPinchStepSpan -= pinchStepPx
                }
            }
            return TwoFingerMoveResult(TwoFingerGestureMode.PINCH, steps)
        }

        return TwoFingerMoveResult(mode)
    }

    companion object {
        const val PINCH_TRIGGER_DP = 28f
        const val PINCH_STEP_DP = 34f
        const val SCROLL_TRIGGER_DP = 10f
        const val PINCH_SPAN_TO_CENTROID_RATIO = 1.35f
        const val PINCH_SCALE_STEP = 0.15f
    }
}

/**
 * Silky mobile touchpad & direct-touch gesture engine:
 * - Trackpad mode: 1-finger move, 1-finger tap left-click, 2-finger tap right-click,
 *   2-finger drag scroll with ballistic momentum decay (tap stops fling),
 *   2-finger pinch-to-zoom (divergent/convergent spread),
 *   3-finger strictly-horizontal swipe to switch macOS Spaces (never intercepts 3-finger vertical!),
 *   hold-0.35s OR double-tap-and-hold drag (for window dragging & text selection).
 * - Direct mode: tap-to-click at exact normalized coordinate, 1-finger drag for direct
 *   window dragging & text selection, stationary long-press (0.42s) for native right-click menu,
 *   2-finger drag scroll, 2-finger pinch-to-zoom, 2-finger tap right-click, 3-finger horizontal Space swipe.
 * - Zero conflict with Android 10+ edge back gestures or Chinese ROM 3-finger screenshot gestures.
 */
class TouchpadGestureEngine(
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
    ) -> Unit)? = null
) {
    private val handler = Handler(Looper.getMainLooper())
    private val threeFingerSwipe = ThreeFingerSpaceSwipeClassifier(density)
    private val twoFingerClassifier = TwoFingerPinchOrScrollClassifier(density)

    private var downX = 0f
    private var downY = 0f
    private var downNx = 0f
    private var downNy = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var downTimeMs = 0L
    private var maxPointerCount = 0
    private var movedBeyondSlop = false
    private var isDragging = false
    private var dragUseCurrentPos = true
    private var longPressConsumed = false

    // Trackpad double-tap-and-hold drag ergonomics (MacBook tap-to-drag)
    private var lastTapUpTimeMs = 0L
    private var lastTapUpX = 0f
    private var lastTapUpY = 0f
    private var tapDragArmed = false

    // Ballistic scroll momentum state
    private var scrollVelX = 0f
    private var scrollVelY = 0f
    private var lastScrollTimeMs = 0L
    private var momentumRunnable: Runnable? = null
    private var longPressRunnable: Runnable? = null

    fun onTouchEvent(event: MotionEvent): Boolean {
        val viewport = getViewportRect()
        if (!viewport.isValid) return false

        if (event.pointerCount > 0 && StylusTiltConverter.isStylusToolType(event.getToolType(0))) {
            return handleStylusTouchEvent(event, viewport)
        }

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                stopMomentum()
                downX = event.x
                downY = event.y
                lastX = event.x
                lastY = event.y
                downTimeMs = event.eventTime
                maxPointerCount = 1
                movedBeyondSlop = false
                isDragging = false
                longPressConsumed = false
                threeFingerSwipe.reset()
                twoFingerClassifier.reset()

                val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
                downNx = nx
                downNy = ny

                val direct = isDirectMode()
                tapDragArmed = !direct &&
                    (event.eventTime - lastTapUpTimeMs) in 1L..280L &&
                    hypot((event.x - lastTapUpX).toDouble(), (event.y - lastTapUpY).toDouble()) < 54.0

                val holdDelayMs = if (direct) 420L else 350L
                longPressRunnable = Runnable {
                    if (!movedBeyondSlop && maxPointerCount == 1) {
                        if (isDirectMode()) {
                            // Direct mode stationary long-press -> native macOS Right-Click context menu
                            longPressConsumed = true
                            onHapticFeedback()
                            onButton(nx, ny, "Right", true, false)
                            onButton(nx, ny, "Right", false, false)
                        } else {
                            // Trackpad hold-0.35s -> smooth left-button drag (window drag / text select)
                            isDragging = true
                            dragUseCurrentPos = true
                            onHapticFeedback()
                            onButton(nx, ny, "Left", true, true)
                        }
                    }
                }
                handler.postDelayed(longPressRunnable!!, holdDelayMs)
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
                if (event.pointerCount == 2 && maxPointerCount == 2) {
                    val x0 = event.getX(0)
                    val y0 = event.getY(0)
                    val x1 = event.getX(1)
                    val y1 = event.getY(1)
                    lastX = (x0 + x1) * 0.5f
                    lastY = (y0 + y1) * 0.5f
                    lastScrollTimeMs = event.eventTime
                    twoFingerClassifier.start(x0, y0, x1, y1)
                } else if (event.pointerCount == 3) {
                    twoFingerClassifier.reset()
                    val cx = (event.getX(0) + event.getX(1) + event.getX(2)) / 3f
                    val cy = (event.getY(0) + event.getY(1) + event.getY(2)) / 3f
                    threeFingerSwipe.start(cx, cy)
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
                        onSwitchSpace(dir)
                        return true
                    }
                    // Never claim/consume vertical 3-finger gestures (preserves Chinese ROM screenshot/split-screen).
                    return !threeFingerSwipe.isRejected
                }

                if (event.pointerCount == 2 && maxPointerCount == 2) {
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
                            if (result.pinchSteps.isNotEmpty()) {
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                for (step in result.pinchSteps) {
                                    onPinchZoom(step, nx, ny)
                                }
                            }
                            lastX = cx
                            lastY = cy
                            lastScrollTimeMs = event.eventTime
                        }
                        TwoFingerGestureMode.SCROLL -> {
                            val dx = cx - lastX
                            val dy = cy - lastY
                            val dt = (event.eventTime - lastScrollTimeMs).coerceAtLeast(1L)
                            if (hypot(dx.toDouble(), dy.toDouble()) > 3.0) {
                                movedBeyondSlop = true
                                val (nx, ny) = viewport.mapTouchToNormalized(cx, cy)
                                onScroll(nx, ny, dx * 1.4f, dy * 1.4f, "Changed")
                                scrollVelX = (dx * 16f) / dt
                                scrollVelY = (dy * 16f) / dt
                                lastX = cx
                                lastY = cy
                                lastScrollTimeMs = event.eventTime
                            }
                        }
                        TwoFingerGestureMode.UNDECIDED -> {
                            // Keep lastX/lastY aligned until gesture latches as pinch or scroll.
                        }
                    }
                    return true
                }

                if (event.pointerCount == 1 && maxPointerCount == 1) {
                    val dx = event.x - lastX
                    val dy = event.y - lastY
                    val totalDist = hypot((event.x - downX).toDouble(), (event.y - downY).toDouble())
                    if (totalDist > 12.0) {
                        movedBeyondSlop = true
                        cancelLongPress()
                    }
                    if (movedBeyondSlop) {
                        if (isDirectMode()) {
                            // Direct Touch 1-finger slide -> native Left-Button Drag (window drag & text select!)
                            if (!isDragging) {
                                isDragging = true
                                dragUseCurrentPos = false
                                onButton(downNx, downNy, "Left", true, false)
                            }
                            val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
                            onMoveAbsolute(nx, ny)
                        } else {
                            // Trackpad double-tap-and-hold -> instant zero-wait Left-Button Drag
                            if (tapDragArmed && !isDragging) {
                                tapDragArmed = false
                                isDragging = true
                                dragUseCurrentPos = true
                                onHapticFeedback()
                                onButton(downNx, downNy, "Left", true, true)
                            }
                            // Subtle velocity acceleration curve for silky thumb trackpad feel
                            val speed = hypot(dx.toDouble(), dy.toDouble()).toFloat()
                            val gain = if (speed > 18f) 1.65f else if (speed > 6f) 1.15f else 0.85f
                            onMoveDelta(dx * gain, dy * gain)
                        }
                    }
                    lastX = event.x
                    lastY = event.y
                }
                return true
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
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
                threeFingerSwipe.reset()
                twoFingerClassifier.reset()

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
        if (event.pointerCount <= 0 || !StylusTiltConverter.isStylusToolType(event.getToolType(0))) {
            return false
        }
        val viewport = getViewportRect()
        if (!viewport.isValid) return false
        val action = event.actionMasked
        if (action != MotionEvent.ACTION_HOVER_ENTER &&
            action != MotionEvent.ACTION_HOVER_MOVE &&
            action != MotionEvent.ACTION_HOVER_EXIT
        ) {
            return false
        }
        val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
        val isHover = action != MotionEvent.ACTION_HOVER_EXIT
        val isEraser = event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER
        val isBarrel = isStylusBarrelPressed(event)
        val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
            tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT),
            orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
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

    private fun handleStylusTouchEvent(event: MotionEvent, viewport: VideoViewportRect): Boolean {
        val stylusHandler = onStylus ?: return false
        val action = event.actionMasked
        if (action != MotionEvent.ACTION_DOWN &&
            action != MotionEvent.ACTION_MOVE &&
            action != MotionEvent.ACTION_UP &&
            action != MotionEvent.ACTION_CANCEL
        ) {
            return true
        }
        cancelLongPress()
        stopMomentum()
        val (nx, ny) = viewport.mapTouchToNormalized(event.x, event.y)
        val isContact = action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_MOVE
        val isEraser = event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER
        val isBarrel = isStylusBarrelPressed(event)
        val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
            tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT),
            orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
        )
        val pressure = StylusTiltConverter.normalizePressure(event.pressure, isContact)
        val flags = StylusTiltConverter.buildFlags(
            isContact = isContact,
            isHover = false,
            isBarrelPressed = isBarrel,
            isEraser = isEraser
        )
        val immediate = action != MotionEvent.ACTION_MOVE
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
        if (abs(scrollVelX) < 1.5f && abs(scrollVelY) < 1.5f) return
        val r = object : Runnable {
            override fun run() {
                scrollVelX *= 0.90f
                scrollVelY *= 0.90f
                if (abs(scrollVelX) < 0.8f && abs(scrollVelY) < 0.8f) {
                    onScroll(nx, ny, 0f, 0f, "Ended")
                    momentumRunnable = null
                    return
                }
                onScroll(nx, ny, scrollVelX, scrollVelY, "Momentum")
                handler.postDelayed(this, 16L)
            }
        }
        momentumRunnable = r
        handler.postDelayed(r, 16L)
    }

    private fun stopMomentum() {
        momentumRunnable?.let { handler.removeCallbacks(it) }
        momentumRunnable = null
        scrollVelX = 0f
        scrollVelY = 0f
    }

    private fun cancelLongPress() {
        longPressRunnable?.let { handler.removeCallbacks(it) }
        longPressRunnable = null
    }

    fun release() {
        stopMomentum()
        cancelLongPress()
    }
}
