package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BoundedVideoFrameQueueTest {

    @Test
    fun fallbackDistinguishesLateOutgoingBuffersAndReusedTimestampsAfterSwitch() {
        val outputs = KotlinCodecOutputs()
        val a = PendingVideoFrame(7L, true, byteArrayOf(1), renderEpoch = 1L, keyframeReceivedNs = 50L)
        val aPts = outputs.register(a)
        val lateA = outputs.register(PendingVideoFrame(8L, false, byteArrayOf(2), renderEpoch = 2L))
        val bPts = outputs.register(a.copy(renderEpoch = 2L, keyframeReceivedNs = 150L))
        assertTrue(aPts != bPts)
        assertNull("Do not render delayed buffers submitted in the old epoch", outputs.takeForRendering(aPts, 2L))
        assertNull("Only a recorded input can yield a renderable output", outputs.takeForRendering(999L, 2L))
        assertEquals(50L, outputs.takeForRendering(lateA, 2L)!!.gopStartNs)
        assertNull(outputs.takeForRendering(aPts, 2L))
        assertEquals(150L, outputs.takeForRendering(bPts, 2L)!!.gopStartNs)
        outputs.register(a)
        outputs.clear()
        assertNull(outputs.takeForRendering(aPts, 1L))
    }


    @Test
    fun overflowSignalsKeyframeRequestInsteadOfBreakingIpppChain() {
        val queue = BoundedVideoFrameQueue(maxFrames = 4)
        for (i in 1..4) {
            assertEquals(
                EnqueueResult.ENQUEUED,
                queue.enqueue(PendingVideoFrame(ptsUs = i.toLong(), isKeyframe = i == 1, payload = byteArrayOf(i.toByte())))
            )
        }
        assertEquals(4, queue.size)

        // A 5th delta frame must NOT silently drop frame #2 from the middle of the IPPP chain;
        // it clears the stale delta backlog and signals caller to request a clean IDR.
        assertEquals(
            EnqueueResult.OVERFLOW_NEEDS_KEYFRAME,
            queue.enqueue(PendingVideoFrame(ptsUs = 5L, isKeyframe = false, payload = byteArrayOf(5)))
        )
        assertTrue(queue.isEmpty())
        assertNull(queue.pollFirst())
    }

    @Test
    fun incomingKeyframeSupersedesStaleBacklog() {
        val queue = BoundedVideoFrameQueue(maxFrames = 8)
        assertEquals(EnqueueResult.ENQUEUED, queue.enqueue(PendingVideoFrame(ptsUs = 1L, isKeyframe = false, payload = byteArrayOf(1))))
        assertEquals(EnqueueResult.ENQUEUED, queue.enqueue(PendingVideoFrame(ptsUs = 2L, isKeyframe = false, payload = byteArrayOf(2))))
        assertEquals(EnqueueResult.ENQUEUED, queue.enqueue(PendingVideoFrame(ptsUs = 3L, isKeyframe = true, payload = byteArrayOf(3))))

        assertEquals(1, queue.size)
        val head = queue.pollFirst()!!
        assertTrue(head.isKeyframe)
        assertEquals(3L, head.ptsUs)
        assertNull(queue.pollFirst())
    }

    @Test
    fun acceptsShortWifiBurstsUpToEightFramesWithoutDropping() {
        val queue = BoundedVideoFrameQueue(maxFrames = 8)
        for (i in 1..8) {
            assertEquals(
                EnqueueResult.ENQUEUED,
                queue.enqueue(PendingVideoFrame(ptsUs = i.toLong(), isKeyframe = i == 1, payload = byteArrayOf(i.toByte())))
            )
        }
        assertEquals(8, queue.size)
        val remainingPts = buildList {
            while (!queue.isEmpty()) {
                add(queue.pollFirst()!!.ptsUs)
            }
        }
        assertEquals((1L..8L).toList(), remainingPts)
    }

    @Test
    fun ultraLowLatencyModeEnforcesDepthTwoAndPreservesReferenceChainIntegrity() {
        val queue = BoundedVideoFrameQueue(maxFrames = 8)
        assertEquals(8, queue.effectiveMaxFrames)

        queue.ultraLowLatencyMode = true
        assertEquals(2, queue.effectiveMaxFrames)

        // 1. Enqueue [K1, D2(disposable)] -> incoming reference P3 evicts stale disposable D2 cleanly!
        assertEquals(
            EnqueueResult.ENQUEUED,
            queue.enqueue(PendingVideoFrame(ptsUs = 1L, isKeyframe = true, payload = byteArrayOf(1)))
        )
        assertEquals(
            EnqueueResult.ENQUEUED,
            queue.enqueue(PendingVideoFrame(ptsUs = 2L, isKeyframe = false, payload = byteArrayOf(2), isDisposable = true))
        )
        assertEquals(2, queue.size)

        assertEquals(
            EnqueueResult.ENQUEUED,
            queue.enqueue(PendingVideoFrame(ptsUs = 3L, isKeyframe = false, payload = byteArrayOf(3), isDisposable = false))
        )
        assertEquals(2, queue.size)

        // 2. Incoming disposable D4 when queue holds [K1, P3] (no disposables) is dropped without touching K1/P3!
        assertEquals(
            EnqueueResult.DROPPED_DISPOSABLE,
            queue.enqueue(PendingVideoFrame(ptsUs = 4L, isKeyframe = false, payload = byteArrayOf(4), isDisposable = true))
        )
        assertEquals(2, queue.size)

        // Verify [K1, P3] survived intact
        assertEquals(1L, queue.pollFirst()!!.ptsUs)
        assertEquals(3L, queue.pollFirst()!!.ptsUs)
        assertTrue(queue.isEmpty())

        // 3. Reference P-frame overflow at depth 2 MUST request keyframe (never silently drop reference P-frame!)
        assertEquals(
            EnqueueResult.ENQUEUED,
            queue.enqueue(PendingVideoFrame(ptsUs = 10L, isKeyframe = true, payload = byteArrayOf(10)))
        )
        assertEquals(
            EnqueueResult.ENQUEUED,
            queue.enqueue(PendingVideoFrame(ptsUs = 11L, isKeyframe = false, payload = byteArrayOf(11)))
        )
        assertEquals(
            EnqueueResult.OVERFLOW_NEEDS_KEYFRAME,
            queue.enqueue(PendingVideoFrame(ptsUs = 12L, isKeyframe = false, payload = byteArrayOf(12)))
        )
        assertTrue(queue.isEmpty())

        // 4. Disabling ultraLowLatencyMode restores full 8-frame burst capacity.
        queue.ultraLowLatencyMode = false
        assertEquals(8, queue.effectiveMaxFrames)
    }
}
