package app.vela.android.input

import android.view.Choreographer

sealed class CoalescedInputEvent {
    data class PointerMove(val xNorm: Float, val yNorm: Float) : CoalescedInputEvent()
    data class PointerDelta(val dx: Float, val dy: Float) : CoalescedInputEvent()
    data class Scroll(
        val xNorm: Float,
        val yNorm: Float,
        val dx: Float,
        val dy: Float,
        val phase: String
    ) : CoalescedInputEvent()
    data class Stylus(
        val xNorm: Float,
        val yNorm: Float,
        val pressure: Float,
        val tiltX: Float,
        val tiltY: Float,
        val flags: Int
    ) : CoalescedInputEvent()
}

/**
 * Pure JVM-testable per-VSYNC input coalescer:
 * - Accumulates `PointerDelta(dx, dy)` sums within a frame.
 * - Replaces pending `PointerMove(x, y)` with the latest coordinate.
 * - Accumulates `Scroll(dx, dy)` sums while preserving latest `(xNorm, yNorm)` and `phase`.
 * - Coalesces continuous `Stylus` samples that share the same `flags` bitmask; flushes
 *   pending state before flag transitions so pen-down/pen-up/barrel edges are never lost.
 * - Supports immediate pre-click / pre-key flush so discrete event ordering is 100% preserved.
 */
class InputCoalescer {
    private var hasMove = false
    private var moveX = 0f
    private var moveY = 0f

    private var hasDelta = false
    private var deltaX = 0f
    private var deltaY = 0f

    private var hasScroll = false
    private var scrollX = 0f
    private var scrollY = 0f
    private var scrollDx = 0f
    private var scrollDy = 0f
    private var scrollPhase = "Changed"

    private var pendingStylus: CoalescedInputEvent.Stylus? = null

    private val orderedEvents = ArrayList<CoalescedInputEvent>(4)

    val hasPending: Boolean
        get() = orderedEvents.isNotEmpty() || hasMove || hasDelta || hasScroll || pendingStylus != null

    fun enqueuePointerMove(xNorm: Float, yNorm: Float) {
        // If we had an accumulated relative delta before an absolute move, materialize it first.
        if (hasDelta) {
            commitPendingDelta()
        }
        hasMove = true
        moveX = xNorm
        moveY = yNorm
    }

    fun enqueuePointerDelta(dx: Float, dy: Float) {
        if (dx == 0f && dy == 0f) return
        if (hasMove) {
            commitPendingMove()
        }
        hasDelta = true
        deltaX += dx
        deltaY += dy
    }

    fun enqueueScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        if (hasScroll && scrollPhase != phase) {
            commitPendingScroll()
        }
        hasScroll = true
        scrollX = xNorm
        scrollY = yNorm
        scrollDx += dx
        scrollDy += dy
        scrollPhase = phase
    }

    fun enqueueStylus(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int
    ) {
        val prev = pendingStylus
        if (prev != null && prev.flags != flags) {
            orderedEvents.add(prev)
        }
        pendingStylus = CoalescedInputEvent.Stylus(
            xNorm = xNorm,
            yNorm = yNorm,
            pressure = pressure,
            tiltX = tiltX,
            tiltY = tiltY,
            flags = flags
        )
    }

    /**
     * Drains all coalesced events in deterministic order and resets internal accumulators.
     */
    fun drainPending(): List<CoalescedInputEvent> {
        commitPendingMove()
        commitPendingDelta()
        commitPendingScroll()
        commitPendingStylus()
        if (orderedEvents.isEmpty()) return emptyList()
        val out = ArrayList<CoalescedInputEvent>(orderedEvents.size)
        out.addAll(orderedEvents)
        orderedEvents.clear()
        return out
    }

    /**
     * Immediately flushes all coalesced events to [sink]. Must be called before dispatching
     * discrete button clicks or key presses so pointer arrival strictly precedes clicks.
     */
    fun flush(sink: (CoalescedInputEvent) -> Unit) {
        if (!hasPending) return
        val events = drainPending()
        for (ev in events) {
            sink(ev)
        }
    }

    fun clear() {
        hasMove = false
        moveX = 0f
        moveY = 0f
        hasDelta = false
        deltaX = 0f
        deltaY = 0f
        hasScroll = false
        scrollX = 0f
        scrollY = 0f
        scrollDx = 0f
        scrollDy = 0f
        scrollPhase = "Changed"
        pendingStylus = null
        orderedEvents.clear()
    }

    private fun commitPendingMove() {
        if (!hasMove) return
        orderedEvents.add(CoalescedInputEvent.PointerMove(moveX, moveY))
        hasMove = false
    }

    private fun commitPendingDelta() {
        if (!hasDelta) return
        if (deltaX != 0f || deltaY != 0f) {
            orderedEvents.add(CoalescedInputEvent.PointerDelta(deltaX, deltaY))
        }
        hasDelta = false
        deltaX = 0f
        deltaY = 0f
    }

    private fun commitPendingScroll() {
        if (!hasScroll) return
        orderedEvents.add(
            CoalescedInputEvent.Scroll(
                xNorm = scrollX,
                yNorm = scrollY,
                dx = scrollDx,
                dy = scrollDy,
                phase = scrollPhase
            )
        )
        hasScroll = false
        scrollDx = 0f
        scrollDy = 0f
    }

    private fun commitPendingStylus() {
        val st = pendingStylus ?: return
        orderedEvents.add(st)
        pendingStylus = null
    }
}

/**
 * Main-thread VSYNC scheduler binding [InputCoalescer] to Android [Choreographer].
 * Batches high-rate touch/mouse/stylus motion onto 1 packet per VSYNC frame while
 * guaranteeing immediate pre-click / pre-key flushing for discrete events.
 */
class VsyncInputDispatcher(
    private val sink: (CoalescedInputEvent) -> Unit
) {
    private val coalescer = InputCoalescer()
    private var frameScheduled = false
    private var released = false

    private val frameCallback = Choreographer.FrameCallback {
        frameScheduled = false
        if (!released) {
            coalescer.flush(sink)
        }
    }

    fun enqueuePointerMove(xNorm: Float, yNorm: Float) {
        if (released) return
        coalescer.enqueuePointerMove(xNorm, yNorm)
        scheduleFrame()
    }

    fun enqueuePointerDelta(dx: Float, dy: Float) {
        if (released) return
        coalescer.enqueuePointerDelta(dx, dy)
        scheduleFrame()
    }

    fun enqueueScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        if (released) return
        coalescer.enqueueScroll(xNorm, yNorm, dx, dy, phase)
        if (phase == "Ended") {
            flushNow()
        } else {
            scheduleFrame()
        }
    }

    fun enqueueStylus(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int,
        immediate: Boolean = false
    ) {
        if (released) return
        coalescer.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags)
        if (immediate) {
            flushNow()
        } else {
            scheduleFrame()
        }
    }

    fun flushNow() {
        if (released) return
        if (frameScheduled) {
            frameScheduled = false
            try {
                Choreographer.getInstance().removeFrameCallback(frameCallback)
            } catch (_: Throwable) {
            }
        }
        coalescer.flush(sink)
    }

    fun release() {
        released = true
        if (frameScheduled) {
            frameScheduled = false
            try {
                Choreographer.getInstance().removeFrameCallback(frameCallback)
            } catch (_: Throwable) {
            }
        }
        coalescer.clear()
    }

    private fun scheduleFrame() {
        if (frameScheduled || released) return
        frameScheduled = true
        try {
            Choreographer.getInstance().postFrameCallback(frameCallback)
        } catch (_: Throwable) {
            frameScheduled = false
            coalescer.flush(sink)
        }
    }
}
