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
}
