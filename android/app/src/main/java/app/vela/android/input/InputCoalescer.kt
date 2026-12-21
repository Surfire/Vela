package app.vela.android.input

import android.view.Choreographer

sealed class CoalescedInputEvent {
    data class PointerMove(val xNorm: Float, val yNorm: Float, val inputSeq: Int = 0) : CoalescedInputEvent()
    data class PointerDelta(
        val dx: Float,
        val dy: Float,
        val inputSeq: Int = 0,
        val rawRelative: Boolean = false
    ) : CoalescedInputEvent()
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
        val flags: Int,
        val inputSeq: Int = 0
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
class InputCoalescer(
    private val seqProvider: (() -> Int)? = null
) {
    private var hasMove = false
    private var moveX = 0f
    private var moveY = 0f
    private var moveSeq = 0

    private var hasDelta = false
    private var deltaX = 0f
    private var deltaY = 0f
    private var deltaSeq = 0
    private var deltaRawRelative = false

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

    fun enqueuePointerMove(xNorm: Float, yNorm: Float, inputSeq: Int = 0) {
        // If we had an accumulated relative delta before an absolute move, materialize it first.
        if (hasDelta) {
            commitPendingDelta()
        }
        hasMove = true
        moveX = xNorm
        moveY = yNorm
        if (inputSeq != 0) moveSeq = inputSeq
    }

    fun enqueuePointerDelta(
        dx: Float,
        dy: Float,
        inputSeq: Int = 0,
        rawRelative: Boolean = false
    ) {
        if (dx == 0f && dy == 0f) return
        if (hasMove) {
            commitPendingMove()
        }
        if (hasDelta && deltaRawRelative != rawRelative) {
            commitPendingDelta()
        }
        hasDelta = true
        deltaX += dx
        deltaY += dy
        deltaRawRelative = rawRelative
        if (inputSeq != 0) deltaSeq = inputSeq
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
        flags: Int,
        inputSeq: Int = 0
    ) {
        val prev = pendingStylus
        val mergedPrevSeq = if (prev != null && prev.flags != flags) {
            commitPendingStylus()
            0
        } else {
            prev?.inputSeq ?: 0
        }
        val effectiveSeq = if (inputSeq != 0) inputSeq else mergedPrevSeq
        pendingStylus = CoalescedInputEvent.Stylus(
            xNorm = xNorm,
            yNorm = yNorm,
            pressure = pressure,
            tiltX = tiltX,
            tiltY = tiltY,
            flags = flags,
            inputSeq = effectiveSeq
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
        moveSeq = 0
        hasDelta = false
        deltaX = 0f
        deltaY = 0f
        deltaSeq = 0
        deltaRawRelative = false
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
        val effectiveSeq = if (moveSeq != 0) moveSeq else (seqProvider?.invoke() ?: 0)
        orderedEvents.add(CoalescedInputEvent.PointerMove(moveX, moveY, effectiveSeq))
        hasMove = false
        moveSeq = 0
    }

    private fun commitPendingDelta() {
        if (!hasDelta) return
        if (deltaX != 0f || deltaY != 0f) {
            val effectiveSeq = if (deltaSeq != 0) deltaSeq else (seqProvider?.invoke() ?: 0)
            orderedEvents.add(
                CoalescedInputEvent.PointerDelta(
                    dx = deltaX,
                    dy = deltaY,
                    inputSeq = effectiveSeq,
                    rawRelative = deltaRawRelative
                )
            )
        }
        hasDelta = false
        deltaX = 0f
        deltaY = 0f
        deltaSeq = 0
        deltaRawRelative = false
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
        val effective = if (st.inputSeq == 0 && seqProvider != null) {
            st.copy(inputSeq = seqProvider.invoke())
        } else {
            st
        }
        orderedEvents.add(effective)
        pendingStylus = null
    }
}

/**
 * Main-thread adaptive input scheduler binding [InputCoalescer] to Android [Choreographer].
 * - Touch motion (already batched by Android per VSYNC) flushes immediately with **0ms extra wait**
 *   whenever `nowMs - lastFlushMs >= immediateIntervalMs` (4ms default).
 * - High-rate external mouse / gaming polling (`< 4ms` between events) coalesces cleanly onto the
 *   next Choreographer VSYNC frame so we never flood the wire.
 * - Guarantees immediate pre-click / pre-key flushing for discrete events.
 */
class VsyncInputDispatcher(
    private val sink: (CoalescedInputEvent) -> Unit,
    private val immediateIntervalMs: Long = DEFAULT_IMMEDIATE_INTERVAL_MS,
    private val uptimeMsProvider: () -> Long = { android.os.SystemClock.uptimeMillis() },
    seqProvider: (() -> Int)? = null
) {
    private val coalescer = InputCoalescer(seqProvider = seqProvider)
    private var frameScheduled = false
    private var released = false
    private var lastFlushMs = Long.MIN_VALUE

    private val frameCallback = Choreographer.FrameCallback {
        frameScheduled = false
        if (!released) {
            lastFlushMs = uptimeMsProvider()
            coalescer.flush(sink)
        }
    }

    private fun canFlushImmediately(nowMs: Long): Boolean {
        if (frameScheduled || coalescer.hasPending) return false
        val prev = lastFlushMs
        return prev == Long.MIN_VALUE || (nowMs - prev) >= immediateIntervalMs
    }

    fun enqueuePointerMove(xNorm: Float, yNorm: Float, inputSeq: Int = 0) {
        if (released) return
        val nowMs = uptimeMsProvider()
        val immediate = canFlushImmediately(nowMs)
        coalescer.enqueuePointerMove(xNorm, yNorm, inputSeq)
        if (immediate) {
            lastFlushMs = nowMs
            coalescer.flush(sink)
        } else {
            scheduleFrame()
        }
    }

    fun enqueuePointerDelta(
        dx: Float,
        dy: Float,
        inputSeq: Int = 0,
        rawRelative: Boolean = false
    ) {
        if (released) return
        val nowMs = uptimeMsProvider()
        val immediate = canFlushImmediately(nowMs)
        coalescer.enqueuePointerDelta(dx, dy, inputSeq, rawRelative)
        if (immediate) {
            lastFlushMs = nowMs
            coalescer.flush(sink)
        } else {
            scheduleFrame()
        }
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
        immediate: Boolean = false,
        inputSeq: Int = 0
    ) {
        if (released) return
        coalescer.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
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
        lastFlushMs = uptimeMsProvider()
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
            lastFlushMs = uptimeMsProvider()
            coalescer.flush(sink)
        }
    }

    companion object {
        const val DEFAULT_IMMEDIATE_INTERVAL_MS: Long = 4L
    }
}
