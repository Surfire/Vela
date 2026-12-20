package app.vela.android.ui

import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.exp
import kotlin.math.hypot
import kotlin.math.pow

/**
 * Canonical gamepad button bitmask constants matching `core/vela-protocol` 1:1.
 */
object VirtualGamepadButtons {
    const val DPAD_UP = 0x0001
    const val DPAD_DOWN = 0x0002
    const val DPAD_LEFT = 0x0004
    const val DPAD_RIGHT = 0x0008
    const val START = 0x0010
    const val BACK = 0x0020
    const val LEFT_THUMB = 0x0040
    const val RIGHT_THUMB = 0x0080
    const val LEFT_SHOULDER = 0x0100
    const val RIGHT_SHOULDER = 0x0200
    const val GUIDE = 0x0400
    const val TOUCHPAD = 0x0800
    const val SOUTH = 0x1000
    const val EAST = 0x2000
    const val WEST = 0x4000
    const val NORTH = 0x8000

    const val DPAD_MASK = DPAD_UP or DPAD_DOWN or DPAD_LEFT or DPAD_RIGHT
}

/**
 * Canonical virtual gamepad state frame emitted by [VirtualGamepadStateEngine].
 *
 * Axis convention:
 * - [lx], [rx] in `[-1f, 1f]` (`+1f` = right, `-1f` = left)
 * - [ly], [ry] in `[-1f, 1f]` (`+1f` = UP, `-1f` = DOWN; screen Y-down is negated)
 * - [lt], [rt] in `0..255`
 * - [reliableEdge] is `true` for discrete button/trigger edges, throttle-lock toggles,
 *   neutral stick returns, and `resetAll()` so transport delivers state transitions reliably.
 */
data class VirtualGamepadFrame(
    val buttons: Int = 0,
    val lx: Float = 0f,
    val ly: Float = 0f,
    val rx: Float = 0f,
    val ry: Float = 0f,
    val lt: Int = 0,
    val rt: Int = 0,
    val reliableEdge: Boolean = false
) {
    fun isNeutral(): Boolean =
        buttons == 0 && lx == 0f && ly == 0f && rx == 0f && ry == 0f && lt == 0 && rt == 0

    companion object {
        val NEUTRAL = VirtualGamepadFrame()
        val NEUTRAL_RELIABLE = VirtualGamepadFrame(reliableEdge = true)
    }
}

/**
 * Lightweight immutable visual snapshot for Compose rendering of the overlay controls.
 */
data class VirtualGamepadVisualState(
    val pressedButtons: Int = 0,
    val lt: Int = 0,
    val rt: Int = 0,
    val throttleLocked: Boolean = false,
    val leftStickActive: Boolean = false,
    /** Normalized screen-space puck offset X (`+1f` = right). */
    val leftPuckX: Float = 0f,
    /** Normalized screen-space puck offset Y (`+1f` = down). */
    val leftPuckY: Float = 0f,
    /** Floating anchor offset from left stick zone center in pixels. */
    val leftAnchorShiftX: Float = 0f,
    val leftAnchorShiftY: Float = 0f,
    val rightStickActive: Boolean = false,
    val rightPuckX: Float = 0f,
    val rightPuckY: Float = 0f,
    val rightAnchorShiftX: Float = 0f,
    val rightAnchorShiftY: Float = 0f,
    val swipeLookActive: Boolean = false,
    val swipeLookX: Float = 0f,
    val swipeLookY: Float = 0f
)

/**
 * Pure 8-way D-pad direction classifier from local offset `(dx, dy)` in screen coordinates (`+Y` = down).
 */
fun computeDpadMask(dx: Float, dy: Float, deadzonePx: Float): Int {
    if (!dx.isFinite() || !dy.isFinite()) return 0
    val safeDeadzone = if (deadzonePx.isFinite() && deadzonePx >= 0f) deadzonePx else 0f
    val dist = hypot(dx, dy)
    if (dist < safeDeadzone || dist == 0f) return 0

    val angleDeg = atan2(dy.toDouble(), dx.toDouble()) * (180.0 / PI)
    return when {
        angleDeg >= -22.5 && angleDeg <= 22.5 -> VirtualGamepadButtons.DPAD_RIGHT
        angleDeg > 22.5 && angleDeg < 67.5 ->
            VirtualGamepadButtons.DPAD_DOWN or VirtualGamepadButtons.DPAD_RIGHT
        angleDeg >= 67.5 && angleDeg <= 112.5 -> VirtualGamepadButtons.DPAD_DOWN
        angleDeg > 112.5 && angleDeg < 157.5 ->
            VirtualGamepadButtons.DPAD_DOWN or VirtualGamepadButtons.DPAD_LEFT
        angleDeg >= 157.5 || angleDeg <= -157.5 -> VirtualGamepadButtons.DPAD_LEFT
        angleDeg > -157.5 && angleDeg < -112.5 ->
            VirtualGamepadButtons.DPAD_UP or VirtualGamepadButtons.DPAD_LEFT
        angleDeg >= -112.5 && angleDeg <= -67.5 -> VirtualGamepadButtons.DPAD_UP
        else -> VirtualGamepadButtons.DPAD_UP or VirtualGamepadButtons.DPAD_RIGHT
    }
}

/**
 * Computes the visual floating thumbstick center shifted 1:1 with the physics anchor offset
 * so the rendered ring and puck stay locked directly beneath the user's thumb.
 */
internal fun computeThumbstickVisualBaseCenter(
    centerX: Float,
    centerY: Float,
    isActive: Boolean,
    anchorShiftX: Float,
    anchorShiftY: Float
): Pair<Float, Float> = if (isActive) {
    (centerX + anchorShiftX) to (centerY + anchorShiftY)
} else {
    centerX to centerY
}

/**
 * Applies a subtle precision response curve and look-sensitivity multiplier to a
 * deadzone-rescaled right-stick magnitude in `[0f, 1f]`.
 */
internal fun applyRightStickCurve(
    rescaled: Float,
    sensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY,
    exponent: Float = VirtualGamepadStateEngine.DEFAULT_RIGHT_STICK_RESPONSE_EXPONENT
): Float {
    if (!rescaled.isFinite() || rescaled <= 0f) return 0f
    val clamped = rescaled.coerceIn(0f, 1f)
    val safeExp = if (exponent.isFinite()) {
        exponent.coerceIn(
            VirtualGamepadStateEngine.MIN_RIGHT_STICK_RESPONSE_EXPONENT,
            VirtualGamepadStateEngine.MAX_RIGHT_STICK_RESPONSE_EXPONENT
        )
    } else {
        1f
    }
    val safeSens = VirtualGamepadConfig.sanitizeLookSensitivity(sensitivity)
    return (clamped.toDouble().pow(safeExp.toDouble()).toFloat() * safeSens).coerceIn(0f, 1f)
}

/**
 * Platform-independent snapshot of one Compose `PointerInputChange` used by
 * [VirtualSinglePointerTracker] and [VirtualMultiPointerTracker] for deterministic testing of
 * pointer acquisition, multi-touch isolation, disappearing/cancelled pointers, and release cleanup.
 */
internal data class PointerSample(
    val id: Long,
    val x: Float,
    val y: Float,
    val pressed: Boolean,
    val consumed: Boolean = false
)

/**
 * Pure single-pointer tracker for floating thumbsticks and swipe-look zones.
 *
 * Guarantees:
 * - Never hijacks a pointer already consumed by another control or system gesture.
 * - Immediately releases [activePointerId] if the pointer lifts (`!pressed`), is consumed/stolen
 *   by a parent/system interceptor, disappears from `changes` (e.g. Android `ACTION_CANCEL` /
 *   multi-touch drop), or when [cancelActive] runs inside `pointerInput`'s `finally` block on
 *   coroutine cancellation / recomposition restart.
 * - Extra simultaneous fingers cannot steal or corrupt the active thumbstick pointer.
 */
internal class VirtualSinglePointerTracker {
    var activePointerId: Long? = null
        private set

    fun processChanges(
        changes: List<PointerSample>,
        onDown: (id: Long, x: Float, y: Float) -> Unit,
        onMove: (id: Long, x: Float, y: Float) -> Unit,
        onUp: (id: Long) -> Unit,
        onConsume: (id: Long) -> Unit = {}
    ) {
        val trackedId = activePointerId
        if (trackedId != null) {
            val active = changes.firstOrNull { it.id == trackedId }
            if (active == null || !active.pressed || active.consumed) {
                activePointerId = null
                onUp(trackedId)
                if (active != null && !active.consumed) {
                    onConsume(trackedId)
                }
            } else {
                onMove(trackedId, active.x, active.y)
                onConsume(trackedId)
            }
        }
        if (activePointerId == null) {
            val next = changes.firstOrNull { it.pressed && !it.consumed }
            if (next != null) {
                activePointerId = next.id
                onDown(next.id, next.x, next.y)
                onConsume(next.id)
            }
        }
    }

    fun cancelActive(onUp: (id: Long) -> Unit) {
        val trackedId = activePointerId ?: return
        activePointerId = null
        onUp(trackedId)
    }
}

/**
 * Pure multi-pointer tracker for D-pad, face button cluster, and shoulder/system pills.
 * Reconciles missing/lifted/consumed pointers on every event and releases every active pointer
 * when [cancelAll] runs on coroutine cancellation (`finally` block).
 */
internal class VirtualMultiPointerTracker {
    private val activeIds = LinkedHashSet<Long>()

    val activeCount: Int
        get() = activeIds.size

    fun processChanges(
        changes: List<PointerSample>,
        onDown: (id: Long, x: Float, y: Float) -> Boolean,
        onMove: (id: Long, x: Float, y: Float) -> Unit,
        onUp: (id: Long) -> Unit,
        onConsume: (id: Long) -> Unit = {}
    ) {
        val activePressed = HashSet<Long>(changes.size)
        for (sample in changes) {
            if (sample.pressed && !sample.consumed) {
                activePressed.add(sample.id)
            }
        }
        if (activeIds.isNotEmpty()) {
            val stale = ArrayList<Long>()
            for (id in activeIds) {
                if (id !in activePressed) {
                    stale.add(id)
                }
            }
            for (id in stale) {
                activeIds.remove(id)
                onUp(id)
                val matching = changes.firstOrNull { it.id == id }
                if (matching != null && !matching.consumed) {
                    onConsume(id)
                }
            }
        }
        for (sample in changes) {
            if (!sample.pressed || sample.consumed) continue
            if (sample.id in activeIds) {
                onMove(sample.id, sample.x, sample.y)
                onConsume(sample.id)
            } else if (onDown(sample.id, sample.x, sample.y)) {
                activeIds.add(sample.id)
                onConsume(sample.id)
            }
        }
    }

    fun cancelAll(onUp: (id: Long) -> Unit) {
        if (activeIds.isEmpty()) return
        val snapshot = activeIds.toList()
        activeIds.clear()
        for (id in snapshot) {
            onUp(id)
        }
    }
}

/**
 * Pure Kotlin, zero-Android-View multi-touch virtual gamepad state engine supporting 4+ concurrent pointers.
 *
 * Each pointer ID owns its control role independently (floating left stick, floating right stick,
 * swipe-look camera, multi-touch buttons / 8-way D-pad slide, or left/right triggers) so holding
 * `RT` + left stick + pressing `A` + swiping right camera simultaneously never cross-cancels.
 */
class VirtualGamepadStateEngine(
    deadzone: Float = DEFAULT_DEADZONE,
    swipeReferenceSpeedPxPerSec: Float = DEFAULT_SWIPE_REFERENCE_SPEED_PX_PER_SEC,
    private val doubleTapWindowMs: Long = DEFAULT_DOUBLE_TAP_WINDOW_MS,
    private val tapMaxDurationMs: Long = DEFAULT_TAP_MAX_DURATION_MS,
    private val swipeIdleDecayDelayMs: Long = DEFAULT_SWIPE_IDLE_DECAY_DELAY_MS,
    private val swipeDecayHalfLifeMs: Float = DEFAULT_SWIPE_DECAY_HALF_LIFE_MS,
    rightStickResponseExponent: Float = DEFAULT_RIGHT_STICK_RESPONSE_EXPONENT
) {
    private var stickDeadzone: Float = sanitizeDeadzone(deadzone)
    private var rightStickLookSensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY
    private var rightStickCurveExponent: Float = sanitizeCurveExponent(rightStickResponseExponent)
    private val swipeRefSpeed: Float =
        if (swipeReferenceSpeedPxPerSec.isFinite() && swipeReferenceSpeedPxPerSec > 1f) {
            swipeReferenceSpeedPxPerSec
        } else {
            DEFAULT_SWIPE_REFERENCE_SPEED_PX_PER_SEC
        }

    private data class FloatingStickTracker(
        var pointerId: Long? = null,
        var anchorX: Float = 0f,
        var anchorY: Float = 0f,
        var anchorShiftX: Float = 0f,
        var anchorShiftY: Float = 0f,
        var axisX: Float = 0f,
        var axisY: Float = 0f,
        var puckX: Float = 0f,
        var puckY: Float = 0f,
        var downTimeMs: Long = 0L,
        var movedBeyondTap: Boolean = false,
        var lastTapUpTimeMs: Long = 0L,
        var doubleTapThumbHeld: Boolean = false
    ) {
        fun hasActiveInput(): Boolean =
            pointerId != null || axisX != 0f || axisY != 0f || doubleTapThumbHeld
    }

    private val leftStick = FloatingStickTracker()
    private val rightStick = FloatingStickTracker()

    private var rightZoneMode: VirtualRightZoneMode = VirtualRightZoneMode.TWIN_STICK

    val currentStickDeadzone: Float
        get() = stickDeadzone

    val currentRightZoneMode: VirtualRightZoneMode
        get() = rightZoneMode

    val currentRightStickLookSensitivity: Float
        get() = rightStickLookSensitivity

    fun setStickDeadzone(deadzone: Float) {
        stickDeadzone = sanitizeDeadzone(deadzone)
    }

    fun setRightStickLookSensitivity(sensitivity: Float) {
        rightStickLookSensitivity = VirtualGamepadConfig.sanitizeLookSensitivity(sensitivity)
    }

    fun setRightStickResponseExponent(exponent: Float) {
        rightStickCurveExponent = sanitizeCurveExponent(exponent)
    }

    // Swipe-look camera state (used in SWIPE_LOOK mode)
    private var swipePointerId: Long? = null
    private var swipeLastX: Float = 0f
    private var swipeLastY: Float = 0f
    private var swipeLastMoveMs: Long = 0L
    private var swipeLastTickMs: Long = 0L
    private var swipeRx: Float = 0f
    private var swipeRy: Float = 0f

    // Independent per-pointer button & trigger tables
    private val pointerButtons = LinkedHashMap<Long, Int>()
    private val activeDpadPointers = HashSet<Long>()
    private val leftTriggerPointers = LinkedHashMap<Long, Int>()
    private val rightTriggerPointers = LinkedHashMap<Long, Int>()

    private var throttleLocked: Boolean = false
    private var lastFrame: VirtualGamepadFrame = VirtualGamepadFrame.NEUTRAL

    val isThrottleLocked: Boolean
        get() = throttleLocked

    val currentFrame: VirtualGamepadFrame
        get() = lastFrame

    val activePointerCount: Int
        get() {
            val ids = HashSet<Long>(8)
            leftStick.pointerId?.let { ids.add(it) }
            rightStick.pointerId?.let { ids.add(it) }
            swipePointerId?.let { ids.add(it) }
            ids.addAll(pointerButtons.keys)
            ids.addAll(activeDpadPointers)
            ids.addAll(leftTriggerPointers.keys)
            ids.addAll(rightTriggerPointers.keys)
            return ids.size
        }

    fun hasPendingSwipeDecay(): Boolean =
        rightZoneMode == VirtualRightZoneMode.SWIPE_LOOK &&
            (swipeRx != 0f || swipeRy != 0f)

    fun setRightZoneMode(mode: VirtualRightZoneMode): VirtualGamepadFrame? {
        if (rightZoneMode == mode) return null
        val hadRightActivity = rightStick.hasActiveInput() || swipePointerId != null || swipeRx != 0f || swipeRy != 0f
        rightZoneMode = mode
        clearStickTracker(rightStick, preserveTapHistory = false)
        clearSwipeState()
        return if (hadRightActivity) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    // -------------------------------------------------------------------------
    // Floating Left & Right Thumbsticks
    // -------------------------------------------------------------------------

    fun onLeftStickDown(
        pointerId: Long,
        x: Float,
        y: Float,
        zoneCenterX: Float,
        zoneCenterY: Float,
        travelRadiusPx: Float,
        nowMs: Long = 0L
    ): VirtualGamepadFrame? = onStickDown(
        tracker = leftStick,
        pointerId = pointerId,
        x = x,
        y = y,
        zoneCenterX = zoneCenterX,
        zoneCenterY = zoneCenterY,
        travelRadiusPx = travelRadiusPx,
        nowMs = nowMs
    )

    fun onLeftStickMove(
        pointerId: Long,
        x: Float,
        y: Float,
        travelRadiusPx: Float,
        nowMs: Long = 0L
    ): VirtualGamepadFrame? = onStickMove(
        tracker = leftStick,
        pointerId = pointerId,
        x = x,
        y = y,
        travelRadiusPx = travelRadiusPx,
        nowMs = nowMs
    )

    fun onLeftStickUp(pointerId: Long, nowMs: Long = 0L): VirtualGamepadFrame? =
        onStickUp(leftStick, pointerId, nowMs)

    fun onRightStickDown(
        pointerId: Long,
        x: Float,
        y: Float,
        zoneCenterX: Float,
        zoneCenterY: Float,
        travelRadiusPx: Float,
        nowMs: Long = 0L,
        lookSensitivity: Float = rightStickLookSensitivity
    ): VirtualGamepadFrame? {
        if (rightZoneMode != VirtualRightZoneMode.TWIN_STICK) return null
        return onStickDown(
            tracker = rightStick,
            pointerId = pointerId,
            x = x,
            y = y,
            zoneCenterX = zoneCenterX,
            zoneCenterY = zoneCenterY,
            travelRadiusPx = travelRadiusPx,
            nowMs = nowMs,
            isRightStick = true,
            lookSensitivity = lookSensitivity
        )
    }

    fun onRightStickMove(
        pointerId: Long,
        x: Float,
        y: Float,
        travelRadiusPx: Float,
        nowMs: Long = 0L,
        lookSensitivity: Float = rightStickLookSensitivity
    ): VirtualGamepadFrame? {
        if (rightZoneMode != VirtualRightZoneMode.TWIN_STICK) return null
        return onStickMove(
            tracker = rightStick,
            pointerId = pointerId,
            x = x,
            y = y,
            travelRadiusPx = travelRadiusPx,
            nowMs = nowMs,
            isRightStick = true,
            lookSensitivity = lookSensitivity
        )
    }

    fun onRightStickUp(pointerId: Long, nowMs: Long = 0L): VirtualGamepadFrame? =
        onStickUp(rightStick, pointerId, nowMs)

    private fun onStickDown(
        tracker: FloatingStickTracker,
        pointerId: Long,
        x: Float,
        y: Float,
        zoneCenterX: Float,
        zoneCenterY: Float,
        travelRadiusPx: Float,
        nowMs: Long,
        isRightStick: Boolean = false,
        lookSensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY
    ): VirtualGamepadFrame? {
        if (tracker.pointerId != null && tracker.pointerId != pointerId) return null
        val safeRadius = sanitizeRadius(travelRadiusPx)
        val rawShiftX = x - zoneCenterX
        val rawShiftY = y - zoneCenterY
        val shiftDist = hypot(rawShiftX, rawShiftY)
        val (clampedShiftX, clampedShiftY) = if (shiftDist > safeRadius && shiftDist > 0f) {
            val scale = safeRadius / shiftDist
            (rawShiftX * scale) to (rawShiftY * scale)
        } else {
            rawShiftX to rawShiftY
        }

        val isDoubleTap = nowMs > 0L &&
            tracker.lastTapUpTimeMs > 0L &&
            (nowMs - tracker.lastTapUpTimeMs) in 1L..doubleTapWindowMs

        tracker.pointerId = pointerId
        tracker.anchorX = zoneCenterX + clampedShiftX
        tracker.anchorY = zoneCenterY + clampedShiftY
        tracker.anchorShiftX = clampedShiftX
        tracker.anchorShiftY = clampedShiftY
        tracker.axisX = 0f
        tracker.axisY = 0f
        tracker.puckX = 0f
        tracker.puckY = 0f
        tracker.downTimeMs = nowMs
        tracker.movedBeyondTap = false
        if (isDoubleTap) {
            tracker.doubleTapThumbHeld = true
            tracker.lastTapUpTimeMs = 0L
        }

        // If touch down was outside the clamped floating center, evaluate initial displacement immediately.
        updateStickVector(
            tracker = tracker,
            x = x,
            y = y,
            safeRadius = safeRadius,
            isRightStick = isRightStick,
            lookSensitivity = lookSensitivity
        )

        return if (isDoubleTap || tracker.axisX != 0f || tracker.axisY != 0f) {
            emitFrame(forceReliableEdge = isDoubleTap)
        } else {
            null
        }
    }

    private fun onStickMove(
        tracker: FloatingStickTracker,
        pointerId: Long,
        x: Float,
        y: Float,
        travelRadiusPx: Float,
        nowMs: Long,
        isRightStick: Boolean = false,
        lookSensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY
    ): VirtualGamepadFrame? {
        if (tracker.pointerId != pointerId) return null
        val prevX = tracker.axisX
        val prevY = tracker.axisY
        val safeRadius = sanitizeRadius(travelRadiusPx)
        updateStickVector(
            tracker = tracker,
            x = x,
            y = y,
            safeRadius = safeRadius,
            isRightStick = isRightStick,
            lookSensitivity = lookSensitivity
        )
        if (nowMs > 0L && tracker.downTimeMs > 0L && (nowMs - tracker.downTimeMs) > tapMaxDurationMs) {
            tracker.movedBeyondTap = true
        }
        val returnedToNeutral = (prevX != 0f || prevY != 0f) && tracker.axisX == 0f && tracker.axisY == 0f
        return if (tracker.axisX != prevX || tracker.axisY != prevY) {
            emitFrame(forceReliableEdge = returnedToNeutral)
        } else {
            null
        }
    }

    private fun onStickUp(
        tracker: FloatingStickTracker,
        pointerId: Long,
        nowMs: Long
    ): VirtualGamepadFrame? {
        if (tracker.pointerId != pointerId) return null
        val frameStillNonZero = if (tracker === leftStick) {
            lastFrame.lx != 0f || lastFrame.ly != 0f
        } else {
            lastFrame.rx != 0f || lastFrame.ry != 0f
        }
        val wasNonNeutral = tracker.axisX != 0f ||
            tracker.axisY != 0f ||
            tracker.doubleTapThumbHeld ||
            frameStillNonZero
        val wasQuickTap = nowMs > 0L &&
            tracker.downTimeMs > 0L &&
            !tracker.movedBeyondTap &&
            !tracker.doubleTapThumbHeld &&
            (nowMs - tracker.downTimeMs) in 0L..tapMaxDurationMs

        clearStickTracker(tracker, preserveTapHistory = true)
        if (wasQuickTap) {
            tracker.lastTapUpTimeMs = nowMs
        } else {
            tracker.lastTapUpTimeMs = 0L
        }
        return if (wasNonNeutral) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    private fun updateStickVector(
        tracker: FloatingStickTracker,
        x: Float,
        y: Float,
        safeRadius: Float,
        isRightStick: Boolean = false,
        lookSensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY
    ) {
        val dx = x - tracker.anchorX
        val dy = y - tracker.anchorY
        val dist = hypot(dx, dy)
        if (!dist.isFinite() || dist <= 0f) {
            tracker.axisX = 0f
            tracker.axisY = 0f
            tracker.puckX = 0f
            tracker.puckY = 0f
            return
        }
        val normDist = (dist / safeRadius).coerceAtMost(1f)
        val unitX = dx / dist
        val unitY = dy / dist
        tracker.puckX = unitX * normDist
        tracker.puckY = unitY * normDist
        if (normDist > (stickDeadzone * 1.5f).coerceAtLeast(0.14f)) {
            tracker.movedBeyondTap = true
        }
        if (normDist <= stickDeadzone) {
            tracker.axisX = 0f
            tracker.axisY = 0f
        } else {
            val rescaled = ((normDist - stickDeadzone) / (1f - stickDeadzone)).coerceIn(0f, 1f)
            val shaped = if (isRightStick) {
                applyRightStickCurve(
                    rescaled = rescaled,
                    sensitivity = lookSensitivity,
                    exponent = rightStickCurveExponent
                )
            } else {
                rescaled
            }
            tracker.axisX = sanitizeUnitAxis(unitX * shaped)
            // Screen Y increases downward; gamepad Y increases UPWARD (+1f = UP, -1f = DOWN).
            tracker.axisY = sanitizeUnitAxis(-unitY * shaped)
        }
    }

    // -------------------------------------------------------------------------
    // Right Zone SWIPE_LOOK Camera Engine
    // -------------------------------------------------------------------------

    fun onSwipeLookDown(
        pointerId: Long,
        x: Float,
        y: Float,
        nowMs: Long
    ): VirtualGamepadFrame? {
        if (rightZoneMode != VirtualRightZoneMode.SWIPE_LOOK) return null
        if (swipePointerId != null && swipePointerId != pointerId) return null
        swipePointerId = pointerId
        swipeLastX = x
        swipeLastY = y
        swipeLastMoveMs = nowMs
        swipeLastTickMs = nowMs
        return null
    }

    fun onSwipeLookMove(
        pointerId: Long,
        x: Float,
        y: Float,
        nowMs: Long,
        lookSensitivity: Float = VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY
    ): VirtualGamepadFrame? {
        if (rightZoneMode != VirtualRightZoneMode.SWIPE_LOOK) return null
        if (swipePointerId != pointerId) return null

        val dx = x - swipeLastX
        val dy = y - swipeLastY
        val rawDt = nowMs - swipeLastMoveMs
        val dtMs = if (rawDt > 0L) rawDt.coerceIn(4L, 50L) else 16L

        swipeLastX = x
        swipeLastY = y
        swipeLastMoveMs = nowMs
        swipeLastTickMs = nowMs

        if (!dx.isFinite() || !dy.isFinite()) return null
        val sensitivity = VirtualGamepadConfig.sanitizeLookSensitivity(lookSensitivity)
        val dtSec = dtMs / 1000f
        val vx = dx / dtSec
        // Negate screen Y delta so dragging UP produces +ry (look up).
        val vy = -dy / dtSec

        val targetX = (vx / swipeRefSpeed) * sensitivity
        val targetY = (vy / swipeRefSpeed) * sensitivity

        val smoothAlpha = SWIPE_SMOOTHING_ALPHA
        var nextX = swipeRx * (1f - smoothAlpha) + targetX * smoothAlpha
        var nextY = swipeRy * (1f - smoothAlpha) + targetY * smoothAlpha

        // Circular clamp so diagonal camera pan never exceeds unit magnitude.
        val mag = hypot(nextX, nextY)
        if (mag > 1f) {
            nextX /= mag
            nextY /= mag
        }
        nextX = if (abs(nextX) < SWIPE_SNAP_EPSILON) 0f else sanitizeUnitAxis(nextX)
        nextY = if (abs(nextY) < SWIPE_SNAP_EPSILON) 0f else sanitizeUnitAxis(nextY)

        val prevX = swipeRx
        val prevY = swipeRy
        swipeRx = nextX
        swipeRy = nextY

        val returnedNeutral = (prevX != 0f || prevY != 0f) && nextX == 0f && nextY == 0f
        return if (nextX != prevX || nextY != prevY) {
            emitFrame(forceReliableEdge = returnedNeutral)
        } else {
            null
        }
    }

    fun onSwipeLookUp(pointerId: Long, nowMs: Long = 0L): VirtualGamepadFrame? {
        if (swipePointerId != pointerId) return null
        val wasActive = swipeRx != 0f || swipeRy != 0f
        swipePointerId = null
        swipeLastMoveMs = nowMs
        swipeLastTickMs = nowMs
        swipeRx = 0f
        swipeRy = 0f
        return if (wasActive) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    /**
     * Periodic tick (e.g. 60Hz while swipe-look is active) that cleanly decays `SWIPE_LOOK`
     * right-stick velocity back to `0f` when the user's thumb pauses on screen.
     */
    fun onTick(nowMs: Long): VirtualGamepadFrame? {
        if (rightZoneMode != VirtualRightZoneMode.SWIPE_LOOK) return null
        if (swipeRx == 0f && swipeRy == 0f) return null

        val idleMs = nowMs - swipeLastMoveMs
        if (swipePointerId != null && idleMs < swipeIdleDecayDelayMs) {
            swipeLastTickMs = nowMs
            return null
        }

        val dtMs = (nowMs - swipeLastTickMs).coerceAtLeast(1L).toFloat()
        swipeLastTickMs = nowMs

        val decayFactor = exp(-LN_2 * (dtMs / swipeDecayHalfLifeMs.coerceAtLeast(1f))).toFloat()
        val nextX = swipeRx * decayFactor
        val nextY = swipeRy * decayFactor
        val mag = hypot(nextX, nextY)

        return if (mag < SWIPE_ZERO_SNAP_THRESHOLD) {
            swipeRx = 0f
            swipeRy = 0f
            emitFrame(forceReliableEdge = true)
        } else {
            swipeRx = sanitizeUnitAxis(nextX)
            swipeRy = sanitizeUnitAxis(nextY)
            emitFrame(forceReliableEdge = false)
        }
    }

    // -------------------------------------------------------------------------
    // Multi-Touch Buttons, 8-Way D-Pad Slide, and Triggers
    // -------------------------------------------------------------------------

    fun onButtonDown(pointerId: Long, buttonMask: Int): VirtualGamepadFrame? =
        onButtonMaskUpdate(pointerId, buttonMask)

    fun onButtonMaskUpdate(pointerId: Long, buttonMask: Int): VirtualGamepadFrame? {
        val prevButtons = computeCombinedButtons()
        if (buttonMask == 0) {
            pointerButtons.remove(pointerId)
        } else {
            pointerButtons[pointerId] = buttonMask
        }
        val nextButtons = computeCombinedButtons()
        return if (nextButtons != prevButtons) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    fun onButtonUp(pointerId: Long): VirtualGamepadFrame? {
        val prevButtons = computeCombinedButtons()
        if (pointerButtons.remove(pointerId) == null) return null
        val nextButtons = computeCombinedButtons()
        return if (nextButtons != prevButtons) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    fun onDpadDown(
        pointerId: Long,
        dx: Float,
        dy: Float,
        deadzonePx: Float
    ): VirtualGamepadFrame? {
        activeDpadPointers.add(pointerId)
        return onButtonMaskUpdate(pointerId, computeDpadMask(dx, dy, deadzonePx))
    }

    fun onDpadMove(
        pointerId: Long,
        dx: Float,
        dy: Float,
        deadzonePx: Float
    ): VirtualGamepadFrame? {
        if (pointerId !in activeDpadPointers) return null
        return onButtonMaskUpdate(pointerId, computeDpadMask(dx, dy, deadzonePx))
    }

    fun onDpadUp(pointerId: Long): VirtualGamepadFrame? {
        activeDpadPointers.remove(pointerId)
        return onButtonUp(pointerId)
    }

    fun onTriggerDown(
        pointerId: Long,
        isRight: Boolean,
        value: Int = TRIGGER_MAX
    ): VirtualGamepadFrame? = onTriggerUpdate(pointerId, isRight, value)

    fun onTriggerMove(
        pointerId: Long,
        isRight: Boolean,
        value: Int
    ): VirtualGamepadFrame? = onTriggerUpdate(pointerId, isRight, value)

    fun onTriggerUp(pointerId: Long, isRight: Boolean): VirtualGamepadFrame? {
        val prevLt = computeLeftTrigger()
        val prevRt = computeRightTrigger()
        val removed = if (isRight) {
            rightTriggerPointers.remove(pointerId) != null
        } else {
            leftTriggerPointers.remove(pointerId) != null
        }
        if (!removed) return null
        val nextLt = computeLeftTrigger()
        val nextRt = computeRightTrigger()
        return if (nextLt != prevLt || nextRt != prevRt) {
            emitFrame(forceReliableEdge = true)
        } else {
            null
        }
    }

    private fun onTriggerUpdate(
        pointerId: Long,
        isRight: Boolean,
        value: Int
    ): VirtualGamepadFrame? {
        val clamped = value.coerceIn(0, TRIGGER_MAX)
        val prevLt = computeLeftTrigger()
        val prevRt = computeRightTrigger()
        val table = if (isRight) rightTriggerPointers else leftTriggerPointers
        if (clamped == 0) {
            table.remove(pointerId)
        } else {
            table[pointerId] = clamped
        }
        val nextLt = computeLeftTrigger()
        val nextRt = computeRightTrigger()
        if (nextLt == prevLt && nextRt == prevRt) return null
        val crossedBoundary = (prevLt == 0) != (nextLt == 0) ||
            (prevRt == 0) != (nextRt == 0) ||
            nextLt == TRIGGER_MAX ||
            nextRt == TRIGGER_MAX
        return emitFrame(forceReliableEdge = crossedBoundary)
    }

    /**
     * Releases whichever role(s) [pointerId] currently holds (stick, swipe-look, button, trigger).
     */
    fun onPointerCancelOrUp(pointerId: Long, nowMs: Long = 0L): VirtualGamepadFrame? {
        val prev = lastFrame
        var hadChange = false
        if (leftStick.pointerId == pointerId) {
            if (onLeftStickUp(pointerId, nowMs) != null) hadChange = true
        }
        if (rightStick.pointerId == pointerId) {
            if (onRightStickUp(pointerId, nowMs) != null) hadChange = true
        }
        if (swipePointerId == pointerId) {
            if (onSwipeLookUp(pointerId, nowMs) != null) hadChange = true
        }
        activeDpadPointers.remove(pointerId)
        if (pointerButtons.containsKey(pointerId)) {
            if (onButtonUp(pointerId) != null) hadChange = true
        }
        if (leftTriggerPointers.containsKey(pointerId)) {
            if (onTriggerUp(pointerId, isRight = false) != null) hadChange = true
        }
        if (rightTriggerPointers.containsKey(pointerId)) {
            if (onTriggerUp(pointerId, isRight = true) != null) hadChange = true
        }
        return if (hadChange || lastFrame != prev) lastFrame else null
    }

    // -------------------------------------------------------------------------
    // RT Throttle Lock & Reset
    // -------------------------------------------------------------------------

    fun toggleThrottleLock(): VirtualGamepadFrame {
        throttleLocked = !throttleLocked
        return emitFrame(forceReliableEdge = true)
    }

    fun setThrottleLocked(locked: Boolean): VirtualGamepadFrame? {
        if (throttleLocked == locked) return null
        throttleLocked = locked
        return emitFrame(forceReliableEdge = true)
    }

    /**
     * Clears all active pointers, sticks, triggers, and throttle lock.
     * Emits a zeroed neutral frame with `reliableEdge = true` if anything was active.
     */
    fun resetAll(): VirtualGamepadFrame? {
        val wasActive = !lastFrame.isNeutral() ||
            throttleLocked ||
            leftStick.hasActiveInput() ||
            rightStick.hasActiveInput() ||
            swipePointerId != null ||
            swipeRx != 0f ||
            swipeRy != 0f ||
            pointerButtons.isNotEmpty() ||
            leftTriggerPointers.isNotEmpty() ||
            rightTriggerPointers.isNotEmpty()

        clearStickTracker(leftStick, preserveTapHistory = false)
        clearStickTracker(rightStick, preserveTapHistory = false)
        clearSwipeState()
        pointerButtons.clear()
        activeDpadPointers.clear()
        leftTriggerPointers.clear()
        rightTriggerPointers.clear()
        throttleLocked = false

        return if (wasActive) {
            lastFrame = VirtualGamepadFrame.NEUTRAL_RELIABLE
            lastFrame
        } else {
            lastFrame = VirtualGamepadFrame.NEUTRAL
            null
        }
    }

    fun visualState(): VirtualGamepadVisualState = VirtualGamepadVisualState(
        pressedButtons = computeCombinedButtons(),
        lt = computeLeftTrigger(),
        rt = computeRightTrigger(),
        throttleLocked = throttleLocked,
        leftStickActive = leftStick.pointerId != null,
        leftPuckX = leftStick.puckX,
        leftPuckY = leftStick.puckY,
        leftAnchorShiftX = leftStick.anchorShiftX,
        leftAnchorShiftY = leftStick.anchorShiftY,
        rightStickActive = rightStick.pointerId != null,
        rightPuckX = rightStick.puckX,
        rightPuckY = rightStick.puckY,
        rightAnchorShiftX = rightStick.anchorShiftX,
        rightAnchorShiftY = rightStick.anchorShiftY,
        swipeLookActive = swipePointerId != null || swipeRx != 0f || swipeRy != 0f,
        swipeLookX = swipeRx,
        swipeLookY = swipeRy
    )

    // -------------------------------------------------------------------------
    // Internal Composition Helpers
    // -------------------------------------------------------------------------

    private fun computeCombinedButtons(): Int {
        var mask = 0
        for (bits in pointerButtons.values) {
            mask = mask or bits
        }
        if (leftStick.doubleTapThumbHeld) {
            mask = mask or VirtualGamepadButtons.LEFT_THUMB
        }
        if (rightStick.doubleTapThumbHeld) {
            mask = mask or VirtualGamepadButtons.RIGHT_THUMB
        }
        return mask
    }

    private fun computeLeftTrigger(): Int =
        leftTriggerPointers.values.maxOrNull()?.coerceIn(0, TRIGGER_MAX) ?: 0

    private fun computeRightTrigger(): Int =
        if (throttleLocked) {
            TRIGGER_MAX
        } else {
            rightTriggerPointers.values.maxOrNull()?.coerceIn(0, TRIGGER_MAX) ?: 0
        }

    private fun emitFrame(forceReliableEdge: Boolean): VirtualGamepadFrame {
        val rx = when (rightZoneMode) {
            VirtualRightZoneMode.SWIPE_LOOK -> swipeRx
            VirtualRightZoneMode.TWIN_STICK -> rightStick.axisX
        }
        val ry = when (rightZoneMode) {
            VirtualRightZoneMode.SWIPE_LOOK -> swipeRy
            VirtualRightZoneMode.TWIN_STICK -> rightStick.axisY
        }
        val frame = VirtualGamepadFrame(
            buttons = computeCombinedButtons(),
            lx = leftStick.axisX,
            ly = leftStick.axisY,
            rx = rx,
            ry = ry,
            lt = computeLeftTrigger(),
            rt = computeRightTrigger(),
            reliableEdge = forceReliableEdge
        )
        lastFrame = frame
        return frame
    }

    private fun clearStickTracker(tracker: FloatingStickTracker, preserveTapHistory: Boolean) {
        tracker.pointerId = null
        tracker.anchorX = 0f
        tracker.anchorY = 0f
        tracker.anchorShiftX = 0f
        tracker.anchorShiftY = 0f
        tracker.axisX = 0f
        tracker.axisY = 0f
        tracker.puckX = 0f
        tracker.puckY = 0f
        tracker.downTimeMs = 0L
        tracker.movedBeyondTap = false
        tracker.doubleTapThumbHeld = false
        if (!preserveTapHistory) {
            tracker.lastTapUpTimeMs = 0L
        }
    }

    private fun clearSwipeState() {
        swipePointerId = null
        swipeLastX = 0f
        swipeLastY = 0f
        swipeLastMoveMs = 0L
        swipeLastTickMs = 0L
        swipeRx = 0f
        swipeRy = 0f
    }

    private fun sanitizeDeadzone(deadzone: Float): Float =
        if (deadzone.isFinite()) deadzone.coerceIn(0f, MAX_DEADZONE) else DEFAULT_DEADZONE

    private fun sanitizeCurveExponent(exponent: Float): Float =
        if (exponent.isFinite()) {
            exponent.coerceIn(MIN_RIGHT_STICK_RESPONSE_EXPONENT, MAX_RIGHT_STICK_RESPONSE_EXPONENT)
        } else {
            DEFAULT_RIGHT_STICK_RESPONSE_EXPONENT
        }

    private fun sanitizeRadius(radiusPx: Float): Float =
        if (radiusPx.isFinite() && radiusPx > 1f) radiusPx else 1f

    private fun sanitizeUnitAxis(value: Float): Float =
        if (value.isFinite()) value.coerceIn(-1f, 1f) else 0f

    companion object {
        const val DEFAULT_DEADZONE = 0.08f
        const val MAX_DEADZONE = 0.45f
        const val MIN_RIGHT_STICK_RESPONSE_EXPONENT = 1.0f
        const val MAX_RIGHT_STICK_RESPONSE_EXPONENT = 2.5f
        const val DEFAULT_RIGHT_STICK_RESPONSE_EXPONENT = 1.35f
        const val DEFAULT_SWIPE_REFERENCE_SPEED_PX_PER_SEC = 900f
        const val DEFAULT_DOUBLE_TAP_WINDOW_MS = 280L
        const val DEFAULT_TAP_MAX_DURATION_MS = 220L
        const val DEFAULT_SWIPE_IDLE_DECAY_DELAY_MS = 32L
        const val DEFAULT_SWIPE_DECAY_HALF_LIFE_MS = 45f
        const val TRIGGER_MAX = 255

        private const val SWIPE_SMOOTHING_ALPHA = 0.58f
        private const val SWIPE_SNAP_EPSILON = 0.005f
        private const val SWIPE_ZERO_SNAP_THRESHOLD = 0.025f
        private const val LN_2 = 0.6931471805599453
    }
}
