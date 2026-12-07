package app.vela.android.input

import android.os.Handler
import android.os.Looper
import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Silky mobile touchpad & direct-touch gesture engine:
 * - Trackpad mode: 1-finger move, 1-finger tap left-click, 2-finger tap right-click,
 *   2-finger drag scroll with ballistic momentum decay (tap stops fling), hold-0.4s drag.
 * - Direct mode: tap-to-click at exact normalized coordinate, long-press to inspect AX / right-click.
 * - Zero conflict with Android 10+ edge back gestures or Chinese ROM 3-finger screenshot gestures.
 */
class TouchpadGestureEngine(
    private val isDirectMode: () -> Boolean,
    private val getViewSize: () -> Pair<Int, Int>,
    private val onMoveDelta: (dx: Float, dy: Float) -> Unit,
    private val onMoveAbsolute: (xNorm: Float, yNorm: Float) -> Unit,
    private val onButton: (xNorm: Float, yNorm: Float, button: String, down: Boolean, useCurrentPos: Boolean) -> Unit,
    private val onScroll: (xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) -> Unit,
    private val onLongPressInspect: (xNorm: Float, yNorm: Float) -> Unit
) {
    private val handler = Handler(Looper.getMainLooper())

    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var downTimeMs = 0L
    private var maxPointerCount = 0
    private var movedBeyondSlop = false
    private var isDragging = false

    // Ballistic scroll momentum state
    private var scrollVelX = 0f
    private var scrollVelY = 0f
    private var lastScrollTimeMs = 0L
    private var momentumRunnable: Runnable? = null
    private var longPressRunnable: Runnable? = null

    fun onTouchEvent(event: MotionEvent): Boolean {
        val (vw, vh) = getViewSize()
        if (vw <= 0 || vh <= 0) return false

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

                val nx = (event.x / vw).coerceIn(0f, 1f)
                val ny = (event.y / vh).coerceIn(0f, 1f)

                longPressRunnable = Runnable {
                    if (!movedBeyondSlop && maxPointerCount == 1) {
                        if (isDirectMode()) {
                            onLongPressInspect(nx, ny)
                        } else {
                            // Hold 0.4s in trackpad mode initiates smooth left-button drag
                            isDragging = true
                            onButton(nx, ny, "Left", true, true)
                        }
                    }
                }
                handler.postDelayed(longPressRunnable!!, 380L)
                return true
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                cancelLongPress()
                maxPointerCount = maxOf(maxPointerCount, event.pointerCount)
                if (event.pointerCount == 2) {
                    lastX = (event.getX(0) + event.getX(1)) * 0.5f
                    lastY = (event.getY(0) + event.getY(1)) * 0.5f
                    lastScrollTimeMs = event.eventTime
                }
                return true
            }

            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount == 2) {
                    val cx = (event.getX(0) + event.getX(1)) * 0.5f
                    val cy = (event.getY(0) + event.getY(1)) * 0.5f
                    val dx = cx - lastX
                    val dy = cy - lastY
                    val dt = (event.eventTime - lastScrollTimeMs).coerceAtLeast(1L)
                    if (hypot(dx.toDouble(), dy.toDouble()) > 3.0) {
                        movedBeyondSlop = true
                        val nx = (cx / vw).coerceIn(0f, 1f)
                        val ny = (cy / vh).coerceIn(0f, 1f)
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
                            onMoveAbsolute((event.x / vw).coerceIn(0f, 1f), (event.y / vh).coerceIn(0f, 1f))
                        } else {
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
                val nx = (event.x / vw).coerceIn(0f, 1f)
                val ny = (event.y / vh).coerceIn(0f, 1f)
                val elapsed = event.eventTime - downTimeMs

                if (isDragging) {
                    isDragging = false
                    onButton(nx, ny, "Left", false, true)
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
