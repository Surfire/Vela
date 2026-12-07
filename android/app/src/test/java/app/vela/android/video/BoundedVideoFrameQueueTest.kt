package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BoundedVideoFrameQueueTest {

    @Test
    fun dropsStaleNonKeyframesWhenBacklogExceedsFour() {
        val queue = BoundedVideoFrameQueue(maxFrames = 4)
        for (i in 1..6) {
            queue.enqueue(PendingVideoFrame(ptsUs = i.toLong(), isKeyframe = false, payload = byteArrayOf(i.toByte())))
        }
        assertEquals(4, queue.size)
        val remainingPts = buildList {
            while (!queue.isEmpty()) {
                add(queue.pollFirst()!!.ptsUs)
            }
        }
        assertEquals(listOf(3L, 4L, 5L, 6L), remainingPts)
    }

    @Test
    fun incomingKeyframeSupersedesStaleBacklog() {
        val queue = BoundedVideoFrameQueue(maxFrames = 4)
        queue.enqueue(PendingVideoFrame(ptsUs = 1L, isKeyframe = false, payload = byteArrayOf(1)))
        queue.enqueue(PendingVideoFrame(ptsUs = 2L, isKeyframe = false, payload = byteArrayOf(2)))
        queue.enqueue(PendingVideoFrame(ptsUs = 3L, isKeyframe = true, payload = byteArrayOf(3)))

        assertEquals(1, queue.size)
        val head = queue.pollFirst()!!
        assertTrue(head.isKeyframe)
        assertEquals(3L, head.ptsUs)
        assertNull(queue.pollFirst())
    }

    @Test
    fun preservesQueuedKeyframeWhenDroppingNonKeyframes() {
        val queue = BoundedVideoFrameQueue(maxFrames = 4)
        queue.enqueue(PendingVideoFrame(ptsUs = 10L, isKeyframe = true, payload = byteArrayOf(10)))
        queue.enqueue(PendingVideoFrame(ptsUs = 11L, isKeyframe = false, payload = byteArrayOf(11)))
        queue.enqueue(PendingVideoFrame(ptsUs = 12L, isKeyframe = false, payload = byteArrayOf(12)))
        queue.enqueue(PendingVideoFrame(ptsUs = 13L, isKeyframe = false, payload = byteArrayOf(13)))
        queue.enqueue(PendingVideoFrame(ptsUs = 14L, isKeyframe = false, payload = byteArrayOf(14)))

        assertEquals(4, queue.size)
        val remainingPts = buildList {
            while (!queue.isEmpty()) {
                add(queue.pollFirst()!!.ptsUs)
            }
        }
        assertEquals(listOf(10L, 12L, 13L, 14L), remainingPts)
    }
}
