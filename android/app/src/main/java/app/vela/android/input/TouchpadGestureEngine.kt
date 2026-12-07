package app.vela.android.input

import android.os.Handler
import android.os.Looper
import android.view.MotionEvent
import app.vela.android.video.VideoViewportRect
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Silky mobile touchpad & direct-touch gesture engine:
 * - Trackpad mode: 1-finger move, 1-finger tap left-click, 2-finger tap right-click,
 *   2-finger drag scroll with ballistic momentum decay (tap stops fling),
 *   hold-0.35s OR double-tap-and-hold drag (for window dragging & text selection).
 * - Direct mode: tap-to-click at exact normalized coordinate, 1-finger drag for direct
 *   window dragging & text selection, stationary long-press (0.42s) for native right-click menu,
 *   2-finger drag scroll & 2-finger tap right-click.
 * - Zero conflict with Android 10+ edge back gestures or Chinese ROM 3-finger screenshot gestures.
 */
class TouchpadGestureEngine(
    private val isDirectMode: () -> Boolean,
    private val getViewportRect: () -> VideoViewportRect,
    private val onMoveDelta: (dx: Float, dy: Float) -> Unit,
    private val onMoveAbsolute: (xNorm: Float, yNorm: Float) -> Unit,
    private val onButton: (xNorm: Float, yNorm: Float, button: String, down: Boolean, useCurrentPos: Boolean) -> Unit,
    private val onScroll: (xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) -> Unit,
    private val onHapticFeedback: () -> Unit = {}
) {
    private val handler = Handler(Looper.getMainLooper())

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
                if (event.pointerCount == 2) {
                    lastX = (event.getX(0) + event.getX(1)) * 0.5f
                    lastY = (event.getY(0) + event.getY(1)) * 0.5f
                    lastScrollTimeMs = event.eventTime
                }
                return true
            }

            MotionEvent.ACTION_MOVE -> {
                if (longPressConsumed) return true

                if (event.pointerCount == 2) {
                    val cx = (event.getX(0) + event.getX(1)) * 0.5f
                    val cy = (event.getY(0) + event.getY(1)) * 0.5f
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

                if (maxPointerCount == 2 && movedBeyondSlop) {
                    startScrollMomentum(nx, ny)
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
