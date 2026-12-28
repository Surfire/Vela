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
 * Zero-allocation primitive input sink eliminating per-frame [CoalescedInputEvent] and
 * `ArrayList` heap boxing on the 120–360Hz pointer/scroll/stylus hot path.
 */
interface PrimitiveInputSink {
    fun onPointerMove(xNorm: Float, yNorm: Float, inputSeq: Int)
    fun onPointerDelta(dx: Float, dy: Float, inputSeq: Int, rawRelative: Boolean)
    fun onScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String)
    fun onStylus(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int,
        inputSeq: Int
    )
}

/**
 * Pure JVM-testable per-VSYNC input coalescer:
 * - Accumulates `PointerDelta(dx, dy)` sums within a frame.
 * - Replaces pending `PointerMove(x, y)` with the latest coordinate.
 * - Accumulates `Scroll(dx, dy)` sums while preserving latest `(xNorm, yNorm)` and `phase`.
 * - Coalesces continuous `Stylus` samples in primitive fields without allocating intermediate
 *   [CoalescedInputEvent.Stylus] wrappers; materializes pending state before flag transitions so
 *   pen-down/pen-up/barrel edges are never lost.
 * - Supports zero-boxing [flushPrimitive] and backwards-compatible [flush] / [drainPending].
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

    private var hasStylus = false
    private var stylusX = 0f
    private var stylusY = 0f
    private var stylusPressure = 0f
    private var stylusTiltX = 0f
    private var stylusTiltY = 0f
    private var stylusFlags = 0
    private var stylusSeq = 0

    private val orderedEvents = ArrayList<CoalescedInputEvent>(4)

    val hasPending: Boolean
        get() = orderedEvents.isNotEmpty() || hasMove || hasDelta || hasScroll || hasStylus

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
        if (hasStylus && stylusFlags != flags) {
            commitPendingStylus()
        }
        val effectiveSeq = if (inputSeq != 0) inputSeq else if (hasStylus) stylusSeq else 0
        hasStylus = true
        stylusX = xNorm
        stylusY = yNorm
        stylusPressure = pressure
        stylusTiltX = tiltX
        stylusTiltY = tiltY
        stylusFlags = flags
        stylusSeq = effectiveSeq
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
     * Immediately flushes all coalesced events to [sink] with ZERO `ArrayList` or
     * [CoalescedInputEvent] heap allocations on the common single-mode path.
     */
    fun flushPrimitive(sink: PrimitiveInputSink) {
        if (!hasPending) return
        if (orderedEvents.isNotEmpty()) {
            val count = orderedEvents.size
            for (i in 0 until count) {
                dispatchBoxedToPrimitive(orderedEvents[i], sink)
            }
            orderedEvents.clear()
        }
        if (hasMove) {
            val x = moveX
            val y = moveY
            val seq = if (moveSeq != 0) moveSeq else (seqProvider?.invoke() ?: 0)
            hasMove = false
            moveSeq = 0
            sink.onPointerMove(x, y, seq)
        }
        if (hasDelta) {
            val dx = deltaX
            val dy = deltaY
            val rawSeq = deltaSeq
            val rawRel = deltaRawRelative
            hasDelta = false
            deltaX = 0f
            deltaY = 0f
            deltaSeq = 0
            deltaRawRelative = false
            if (dx != 0f || dy != 0f) {
                val seq = if (rawSeq != 0) rawSeq else (seqProvider?.invoke() ?: 0)
                sink.onPointerDelta(dx, dy, seq, rawRel)
            }
        }
        if (hasScroll) {
            val x = scrollX
            val y = scrollY
            val dx = scrollDx
            val dy = scrollDy
            val phase = scrollPhase
            hasScroll = false
            scrollDx = 0f
            scrollDy = 0f
            sink.onScroll(x, y, dx, dy, phase)
        }
        if (hasStylus) {
            val x = stylusX
            val y = stylusY
            val pressure = stylusPressure
            val tx = stylusTiltX
            val ty = stylusTiltY
            val flags = stylusFlags
            val seq = if (stylusSeq != 0) stylusSeq else (seqProvider?.invoke() ?: 0)
            hasStylus = false
            stylusSeq = 0
            sink.onStylus(x, y, pressure, tx, ty, flags, seq)
        }
    }

    /**
     * Immediately flushes all coalesced events to [sink]. Must be called before dispatching
     * discrete button clicks or key presses so pointer arrival strictly precedes clicks.
     */
    fun flush(sink: (CoalescedInputEvent) -> Unit) {
        if (!hasPending) return
        if (orderedEvents.isEmpty()) {
            // Avoid intermediate ArrayList allocation on single-mode frames.
            if (hasMove) {
                val seq = if (moveSeq != 0) moveSeq else (seqProvider?.invoke() ?: 0)
                val ev = CoalescedInputEvent.PointerMove(moveX, moveY, seq)
                hasMove = false
                moveSeq = 0
                sink(ev)
            }
            if (hasDelta) {
                val dx = deltaX
                val dy = deltaY
                val rawSeq = deltaSeq
                val rawRel = deltaRawRelative
                hasDelta = false
                deltaX = 0f
                deltaY = 0f
                deltaSeq = 0
                deltaRawRelative = false
                if (dx != 0f || dy != 0f) {
                    val seq = if (rawSeq != 0) rawSeq else (seqProvider?.invoke() ?: 0)
                    sink(CoalescedInputEvent.PointerDelta(dx, dy, seq, rawRel))
                }
            }
            if (hasScroll) {
                val ev = CoalescedInputEvent.Scroll(scrollX, scrollY, scrollDx, scrollDy, scrollPhase)
                hasScroll = false
                scrollDx = 0f
                scrollDy = 0f
                sink(ev)
            }
            if (hasStylus) {
                val seq = if (stylusSeq != 0) stylusSeq else (seqProvider?.invoke() ?: 0)
                val ev = CoalescedInputEvent.Stylus(
                    xNorm = stylusX,
                    yNorm = stylusY,
                    pressure = stylusPressure,
                    tiltX = stylusTiltX,
                    tiltY = stylusTiltY,
                    flags = stylusFlags,
                    inputSeq = seq
                )
                hasStylus = false
                stylusSeq = 0
                sink(ev)
            }
            return
        }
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
        hasStylus = false
        stylusX = 0f
        stylusY = 0f
        stylusPressure = 0f
        stylusTiltX = 0f
        stylusTiltY = 0f
        stylusFlags = 0
        stylusSeq = 0
        orderedEvents.clear()
    }

    private fun dispatchBoxedToPrimitive(ev: CoalescedInputEvent, sink: PrimitiveInputSink) {
        when (ev) {
            is CoalescedInputEvent.PointerMove -> sink.onPointerMove(ev.xNorm, ev.yNorm, ev.inputSeq)
            is CoalescedInputEvent.PointerDelta -> sink.onPointerDelta(ev.dx, ev.dy, ev.inputSeq, ev.rawRelative)
            is CoalescedInputEvent.Scroll -> sink.onScroll(ev.xNorm, ev.yNorm, ev.dx, ev.dy, ev.phase)
            is CoalescedInputEvent.Stylus -> sink.onStylus(
                ev.xNorm,
                ev.yNorm,
                ev.pressure,
                ev.tiltX,
                ev.tiltY,
                ev.flags,
                ev.inputSeq
            )
        }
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
        if (!hasStylus) return
        val effectiveSeq = if (stylusSeq != 0) stylusSeq else (seqProvider?.invoke() ?: 0)
        orderedEvents.add(
            CoalescedInputEvent.Stylus(
                xNorm = stylusX,
                yNorm = stylusY,
                pressure = stylusPressure,
                tiltX = stylusTiltX,
                tiltY = stylusTiltY,
                flags = stylusFlags,
                inputSeq = effectiveSeq
            )
        )
        hasStylus = false
        stylusSeq = 0
    }
}

/**
 * Main-thread adaptive input scheduler binding [InputCoalescer] to Android [Choreographer].
 * - Touch pointer moves/deltas, two-finger scroll, AND stylus samples all flush immediately with
 *   **0ms extra Choreographer wait** whenever `nowMs - lastFlushMs >= immediateIntervalMs` (4ms),
 *   bypassing [CoalescedInputEvent] and `ArrayList` heap boxing completely on the immediate fast path.
 * - High-rate external mouse / gaming polling (`< 4ms` between events) coalesces cleanly onto the
 *   next Choreographer VSYNC frame so we never flood the wire.
 * - Guarantees immediate pre-click / pre-key flushing for discrete events.
 */
class VsyncInputDispatcher private constructor(
    private val boxedSink: ((CoalescedInputEvent) -> Unit)?,
    private val primitiveSink: PrimitiveInputSink?,
    private val immediateIntervalMs: Long,
    private val uptimeMsProvider: () -> Long,
    private val seqProvider: (() -> Int)?
) {
    constructor(
        sink: (CoalescedInputEvent) -> Unit,
        immediateIntervalMs: Long = DEFAULT_IMMEDIATE_INTERVAL_MS,
        uptimeMsProvider: () -> Long = { android.os.SystemClock.uptimeMillis() },
        seqProvider: (() -> Int)? = null
    ) : this(
        boxedSink = sink,
        primitiveSink = null,
        immediateIntervalMs = immediateIntervalMs,
        uptimeMsProvider = uptimeMsProvider,
        seqProvider = seqProvider
    )

    constructor(
        primitiveSink: PrimitiveInputSink,
        immediateIntervalMs: Long = DEFAULT_IMMEDIATE_INTERVAL_MS,
        uptimeMsProvider: () -> Long = { android.os.SystemClock.uptimeMillis() },
        seqProvider: (() -> Int)? = null
    ) : this(
        boxedSink = null,
        primitiveSink = primitiveSink,
        immediateIntervalMs = immediateIntervalMs,
        uptimeMsProvider = uptimeMsProvider,
        seqProvider = seqProvider
    )

    private val coalescer = InputCoalescer(seqProvider = seqProvider)
    private var frameScheduled = false
    private var released = false
    private var lastFlushMs = Long.MIN_VALUE

    private val frameCallback = Choreographer.FrameCallback {
        frameScheduled = false
        if (!released) {
            lastFlushMs = uptimeMsProvider()
            flushCoalescer()
        }
    }

    private fun canFlushImmediately(nowMs: Long): Boolean {
        if (frameScheduled || coalescer.hasPending) return false
        val prev = lastFlushMs
        return prev == Long.MIN_VALUE || (nowMs - prev) >= immediateIntervalMs
    }

    private fun flushCoalescer() {
        val prim = primitiveSink
        if (prim != null) {
            coalescer.flushPrimitive(prim)
        } else {
            boxedSink?.let { coalescer.flush(it) }
        }
    }

    private fun dispatchPointerMoveDirect(xNorm: Float, yNorm: Float, inputSeq: Int) {
        val effectiveSeq = if (inputSeq != 0) inputSeq else (seqProvider?.invoke() ?: 0)
        val prim = primitiveSink
        if (prim != null) {
            prim.onPointerMove(xNorm, yNorm, effectiveSeq)
        } else {
            boxedSink?.invoke(CoalescedInputEvent.PointerMove(xNorm, yNorm, effectiveSeq))
        }
    }

    private fun dispatchPointerDeltaDirect(dx: Float, dy: Float, inputSeq: Int, rawRelative: Boolean) {
        val effectiveSeq = if (inputSeq != 0) inputSeq else (seqProvider?.invoke() ?: 0)
        val prim = primitiveSink
        if (prim != null) {
            prim.onPointerDelta(dx, dy, effectiveSeq, rawRelative)
        } else {
            boxedSink?.invoke(CoalescedInputEvent.PointerDelta(dx, dy, effectiveSeq, rawRelative))
        }
    }

    private fun dispatchScrollDirect(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        val prim = primitiveSink
        if (prim != null) {
            prim.onScroll(xNorm, yNorm, dx, dy, phase)
        } else {
            boxedSink?.invoke(CoalescedInputEvent.Scroll(xNorm, yNorm, dx, dy, phase))
        }
    }

    private fun dispatchStylusDirect(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int,
        inputSeq: Int
    ) {
        val effectiveSeq = if (inputSeq != 0) inputSeq else (seqProvider?.invoke() ?: 0)
        val prim = primitiveSink
        if (prim != null) {
            prim.onStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, effectiveSeq)
        } else {
            boxedSink?.invoke(
                CoalescedInputEvent.Stylus(
                    xNorm = xNorm,
                    yNorm = yNorm,
                    pressure = pressure,
                    tiltX = tiltX,
                    tiltY = tiltY,
                    flags = flags,
                    inputSeq = effectiveSeq
                )
            )
        }
    }

    fun enqueuePointerMove(xNorm: Float, yNorm: Float, inputSeq: Int = 0) {
        if (released) return
        val nowMs = uptimeMsProvider()
        if (canFlushImmediately(nowMs)) {
            lastFlushMs = nowMs
            dispatchPointerMoveDirect(xNorm, yNorm, inputSeq)
        } else {
            coalescer.enqueuePointerMove(xNorm, yNorm, inputSeq)
            scheduleFrame()
        }
    }

    fun enqueuePointerDelta(
        dx: Float,
        dy: Float,
        inputSeq: Int = 0,
        rawRelative: Boolean = false
    ) {
        if (released || (dx == 0f && dy == 0f)) return
        val nowMs = uptimeMsProvider()
        if (canFlushImmediately(nowMs)) {
            lastFlushMs = nowMs
            dispatchPointerDeltaDirect(dx, dy, inputSeq, rawRelative)
        } else {
            coalescer.enqueuePointerDelta(dx, dy, inputSeq, rawRelative)
            scheduleFrame()
        }
    }

    fun enqueueScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        if (released) return
        val nowMs = uptimeMsProvider()
        if (phase == "Ended") {
            if (!frameScheduled && !coalescer.hasPending) {
                lastFlushMs = nowMs
                dispatchScrollDirect(xNorm, yNorm, dx, dy, phase)
            } else {
                coalescer.enqueueScroll(xNorm, yNorm, dx, dy, phase)
                flushNow()
            }
        } else if (canFlushImmediately(nowMs)) {
            lastFlushMs = nowMs
            dispatchScrollDirect(xNorm, yNorm, dx, dy, phase)
        } else {
            coalescer.enqueueScroll(xNorm, yNorm, dx, dy, phase)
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
        val nowMs = uptimeMsProvider()
        if (immediate) {
            if (!frameScheduled && !coalescer.hasPending) {
                lastFlushMs = nowMs
                dispatchStylusDirect(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
            } else {
                coalescer.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
                flushNow()
            }
        } else if (canFlushImmediately(nowMs)) {
            lastFlushMs = nowMs
            dispatchStylusDirect(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
        } else {
            coalescer.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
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
        flushCoalescer()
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
            flushCoalescer()
        }
    }

    companion object {
        const val DEFAULT_IMMEDIATE_INTERVAL_MS: Long = 4L
    }
}
