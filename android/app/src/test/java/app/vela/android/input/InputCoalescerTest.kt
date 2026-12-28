package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InputCoalescerTest {

    @Test
    fun pointerDeltasAreSummedWithinSingleFrame() {
        val coalescer = InputCoalescer()
        coalescer.enqueuePointerDelta(4.5f, -2.0f)
        coalescer.enqueuePointerDelta(3.5f, 5.0f)
        coalescer.enqueuePointerDelta(-1.0f, 0.5f)
        assertTrue(coalescer.hasPending)

        val drained = coalescer.drainPending()
        assertEquals(1, drained.size)
        val delta = drained[0] as CoalescedInputEvent.PointerDelta
        assertEquals(7.0f, delta.dx, 0.0001f)
        assertEquals(3.5f, delta.dy, 0.0001f)
        assertFalse(coalescer.hasPending)
    }

    @Test
    fun pointerMovesKeepOnlyLatestCoordinate() {
        val coalescer = InputCoalescer()
        coalescer.enqueuePointerMove(0.10f, 0.20f)
        coalescer.enqueuePointerMove(0.35f, 0.45f)
        coalescer.enqueuePointerMove(0.80f, 0.90f)

        val drained = coalescer.drainPending()
        assertEquals(1, drained.size)
        assertEquals(CoalescedInputEvent.PointerMove(0.80f, 0.90f), drained[0])
    }

    @Test
    fun scrollDeltasAccumulateAndPreservePhaseBoundary() {
        val coalescer = InputCoalescer()
        coalescer.enqueueScroll(0.5f, 0.5f, 2f, -10f, "Changed")
        coalescer.enqueueScroll(0.52f, 0.55f, 3f, -15f, "Changed")
        coalescer.enqueueScroll(0.52f, 0.55f, 0f, 0f, "Ended")

        val drained = coalescer.drainPending()
        assertEquals(2, drained.size)
        assertEquals(CoalescedInputEvent.Scroll(0.52f, 0.55f, 5f, -25f, "Changed"), drained[0])
        assertEquals(CoalescedInputEvent.Scroll(0.52f, 0.55f, 0f, 0f, "Ended"), drained[1])
    }

    @Test
    fun immediatePreClickFlushPreservesPointerBeforeClickOrdering() {
        val coalescer = InputCoalescer()
        val dispatched = mutableListOf<String>()

        coalescer.enqueuePointerDelta(10f, -4f)
        coalescer.enqueuePointerDelta(6f, 2f)

        // Discrete click must flush pending pointer delta immediately before emitting button down/up.
        coalescer.flush { ev ->
            when (ev) {
                is CoalescedInputEvent.PointerDelta -> dispatched.add("delta:${ev.dx},${ev.dy}")
                is CoalescedInputEvent.PointerMove -> dispatched.add("move:${ev.xNorm},${ev.yNorm}")
                is CoalescedInputEvent.Scroll -> dispatched.add("scroll:${ev.dx},${ev.dy}")
                is CoalescedInputEvent.Stylus -> dispatched.add("stylus:${ev.flags}")
            }
        }
        dispatched.add("button:Left:down")
        dispatched.add("button:Left:up")

        assertEquals(
            listOf("delta:16.0,-2.0", "button:Left:down", "button:Left:up"),
            dispatched
        )
        assertFalse(coalescer.hasPending)
    }

    @Test
    fun stylusCoalescesContinuousMovesWhilePreservingFlagTransitions() {
        val coalescer = InputCoalescer()
        val hoverFlags = StylusTiltConverter.FLAG_HOVER
        val contactFlags = StylusTiltConverter.FLAG_CONTACT

        coalescer.enqueueStylus(0.1f, 0.1f, 0f, 0.1f, 0.2f, hoverFlags)
        coalescer.enqueueStylus(0.2f, 0.2f, 0f, 0.15f, 0.25f, hoverFlags)
        coalescer.enqueueStylus(0.2f, 0.2f, 0.4f, 0.15f, 0.25f, contactFlags)
        coalescer.enqueueStylus(0.3f, 0.3f, 0.8f, 0.2f, 0.3f, contactFlags)
        coalescer.enqueueStylus(0.3f, 0.3f, 0f, 0.2f, 0.3f, 0)

        val drained = coalescer.drainPending()
        assertEquals(3, drained.size)
        assertEquals(CoalescedInputEvent.Stylus(0.2f, 0.2f, 0f, 0.15f, 0.25f, hoverFlags), drained[0])
        assertEquals(CoalescedInputEvent.Stylus(0.3f, 0.3f, 0.8f, 0.2f, 0.3f, contactFlags), drained[1])
        assertEquals(CoalescedInputEvent.Stylus(0.3f, 0.3f, 0f, 0.2f, 0.3f, 0), drained[2])
    }

    @Test
    fun dispatcherFlushesImmediatelyWithZeroExtraVsyncWaitAndPreservesLatestSeq() {
        var nowMs = 100L
        val received = mutableListOf<CoalescedInputEvent>()
        val dispatcher = VsyncInputDispatcher(
            sink = { received.add(it) },
            immediateIntervalMs = 4L,
            uptimeMsProvider = { nowMs }
        )
        dispatcher.enqueuePointerDelta(5f, 2f, inputSeq = 11)
        assertEquals(1, received.size)
        assertEquals(CoalescedInputEvent.PointerDelta(5f, 2f, 11), received[0])

        nowMs += 8L
        dispatcher.enqueuePointerMove(0.4f, 0.6f, inputSeq = 12)
        assertEquals(2, received.size)
        assertEquals(CoalescedInputEvent.PointerMove(0.4f, 0.6f, 12), received[1])

        // Coalescer preserves latest non-zero seq across merged deltas
        val coalescer = InputCoalescer()
        coalescer.enqueuePointerDelta(2f, 1f, inputSeq = 20)
        coalescer.enqueuePointerDelta(3f, 4f, inputSeq = 21)
        assertEquals(listOf(CoalescedInputEvent.PointerDelta(5f, 5f, 21)), coalescer.drainPending())
    }

    @Test
    fun pointerDeltaCoalescerPreservesRawRelativeFlagAndSplitsAcrossModeTransitions() {
        val coalescer = InputCoalescer()
        coalescer.enqueuePointerDelta(4f, -2f, inputSeq = 1, rawRelative = false)
        coalescer.enqueuePointerDelta(6f, -3f, inputSeq = 2, rawRelative = false)
        coalescer.enqueuePointerDelta(12f, 8f, inputSeq = 3, rawRelative = true)
        coalescer.enqueuePointerDelta(3f, -1f, inputSeq = 4, rawRelative = true)

        assertEquals(
            listOf(
                CoalescedInputEvent.PointerDelta(dx = 10f, dy = -5f, inputSeq = 2, rawRelative = false),
                CoalescedInputEvent.PointerDelta(dx = 15f, dy = 7f, inputSeq = 4, rawRelative = true)
            ),
            coalescer.drainPending()
        )
    }

    @Test
    fun primitiveSinkImmediateFastPathFlushesScrollAndStylusWithZeroChoreographerWait() {
        var nowMs = 1_000L
        val log = mutableListOf<String>()
        val primSink = object : PrimitiveInputSink {
            override fun onPointerMove(xNorm: Float, yNorm: Float, inputSeq: Int) {
                log.add("move:$xNorm,$yNorm,$inputSeq")
            }

            override fun onPointerDelta(dx: Float, dy: Float, inputSeq: Int, rawRelative: Boolean) {
                log.add("delta:$dx,$dy,$inputSeq,$rawRelative")
            }

            override fun onScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
                log.add("scroll:$dx,$dy,$phase")
            }

            override fun onStylus(
                xNorm: Float,
                yNorm: Float,
                pressure: Float,
                tiltX: Float,
                tiltY: Float,
                flags: Int,
                inputSeq: Int
            ) {
                log.add("stylus:$xNorm,$yNorm,$pressure,$flags,$inputSeq")
            }
        }

        val dispatcher = VsyncInputDispatcher(
            primitiveSink = primSink,
            immediateIntervalMs = 4L,
            uptimeMsProvider = { nowMs }
        )

        // Zero delta must be ignored cleanly without touching sink or lastFlushMs
        dispatcher.enqueuePointerDelta(0f, 0f, inputSeq = 1)
        assertTrue(log.isEmpty())

        // Scroll "Changed" flushes immediately with 0ms Choreographer wait when interval elapsed
        dispatcher.enqueueScroll(0.5f, 0.5f, 3f, -12f, "Changed")
        assertEquals(listOf("scroll:3.0,-12.0,Changed"), log)

        // Stylus continuous move (immediate = false) also flushes immediately once >= 4ms elapsed!
        nowMs += 4L
        dispatcher.enqueueStylus(
            xNorm = 0.25f,
            yNorm = 0.75f,
            pressure = 0.6f,
            tiltX = 0.1f,
            tiltY = -0.2f,
            flags = StylusTiltConverter.FLAG_CONTACT,
            immediate = false,
            inputSeq = 7
        )
        assertEquals(2, log.size)
        assertEquals("stylus:0.25,0.75,0.6,${StylusTiltConverter.FLAG_CONTACT},7", log[1])

        // PointerMove & PointerDelta immediate fast path invoke primitive sink directly
        nowMs += 8L
        dispatcher.enqueuePointerMove(0.8f, 0.2f, inputSeq = 8)
        nowMs += 8L
        dispatcher.enqueuePointerDelta(4f, -2f, inputSeq = 9, rawRelative = true)
        assertEquals("move:0.8,0.2,8", log[2])
        assertEquals("delta:4.0,-2.0,9,true", log[3])

        // InputCoalescer.flushPrimitive preserves flag transitions and resets accumulators
        val coalescer = InputCoalescer()
        log.clear()
        coalescer.enqueueStylus(0.1f, 0.1f, 0.2f, 0f, 0f, StylusTiltConverter.FLAG_CONTACT, inputSeq = 10)
        coalescer.enqueueStylus(0.2f, 0.2f, 0.5f, 0f, 0f, StylusTiltConverter.FLAG_CONTACT, inputSeq = 11)
        coalescer.enqueueStylus(0.2f, 0.2f, 0f, 0f, 0f, 0, inputSeq = 12)
        coalescer.flushPrimitive(primSink)
        assertEquals(
            listOf(
                "stylus:0.2,0.2,0.5,${StylusTiltConverter.FLAG_CONTACT},11",
                "stylus:0.2,0.2,0.0,0,12"
            ),
            log
        )
        assertFalse(coalescer.hasPending)
    }

    @Test
    fun flushTimeSeqProviderAllocatesContiguousMonotonicSeqsWithZeroGapsAcrossCoalescedDeltas() {
        var nextSeq = 0
        val seqProvider = {
            nextSeq += 1
            nextSeq
        }
        val coalescer = InputCoalescer(seqProvider = seqProvider)

        // Burst 1: 3 coalesced deltas -> MUST consume exactly 1 wire seq (1), zero gaps!
        coalescer.enqueuePointerDelta(2f, 1f)
        coalescer.enqueuePointerDelta(3f, -1f)
        coalescer.enqueuePointerDelta(5f, 4f)
        val batch1 = coalescer.drainPending()
        assertEquals(listOf(CoalescedInputEvent.PointerDelta(10f, 4f, inputSeq = 1)), batch1)

        // Burst 2: 2 coalesced moves -> MUST consume exact next seq (2)
        coalescer.enqueuePointerMove(0.2f, 0.3f)
        coalescer.enqueuePointerMove(0.6f, 0.7f)
        val batch2 = coalescer.drainPending()
        assertEquals(listOf(CoalescedInputEvent.PointerMove(0.6f, 0.7f, inputSeq = 2)), batch2)

        // Burst 3: stylus hover -> contact transition -> contiguous seqs (3, 4)
        coalescer.enqueueStylus(0.1f, 0.1f, 0f, 0f, 0f, StylusTiltConverter.FLAG_HOVER)
        coalescer.enqueueStylus(0.2f, 0.2f, 0.5f, 0f, 0f, StylusTiltConverter.FLAG_CONTACT)
        val batch3 = coalescer.drainPending()
        assertEquals(2, batch3.size)
        assertEquals(3, (batch3[0] as CoalescedInputEvent.Stylus).inputSeq)
        assertEquals(4, (batch3[1] as CoalescedInputEvent.Stylus).inputSeq)
        assertEquals(4, nextSeq)
    }
}
