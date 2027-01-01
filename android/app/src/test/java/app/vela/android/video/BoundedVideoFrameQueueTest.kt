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

    @Test
    fun exam_rc7_undersized_or_null_codec_input_buffer_resets_gop_on_ref_and_keyframe_but_preserves_disposable() {
        val gate = KotlinVideoContinuityGate()
        val queue = BoundedVideoFrameQueue(maxFrames = 8)

        // 1. Null input buffer on a keyframe must return empty buffer, clear queue, reset gate, and request IDR.
        assertEquals(
            VideoContinuityDecision.ACCEPT,
            gate.evaluate(gopId = 1, frameId = 1, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        )
        queue.enqueue(PendingVideoFrame(ptsUs = 16_667L, isKeyframe = false, payload = byteArrayOf(2, 3)))
        var emptyQueued = 0
        var keyframeRequests = 0
        val keyOutcome = feedCodecInputBuffer(
            frame = PendingVideoFrame(ptsUs = 0L, isKeyframe = true, payload = ByteArray(128) { 1 }),
            inputBuffer = null,
            pendingFrames = queue,
            continuityGate = gate,
            queuePayload = { _, _ -> error("must not queue payload when inputBuffer is null") },
            queueEmptyInput = { emptyQueued += 1 },
            onRequestKeyframe = { keyframeRequests += 1 }
        )
        assertEquals(InputBufferDrainOutcome.RESET_GOP_REQUEST_KEYFRAME, keyOutcome)
        assertEquals(1, emptyQueued)
        assertEquals(1, keyframeRequests)
        assertTrue("Pending GOP frames must be cleared on failed keyframe input", queue.isEmpty())
        assertTrue("Continuity gate must wait for keyframe after failed keyframe input", gate.isWaitingForKeyframe)

        // 2. Undersized input buffer on a reference P-frame must also reset GOP and request keyframe.
        assertEquals(
            VideoContinuityDecision.ACCEPT,
            gate.evaluate(gopId = 2, frameId = 1, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        )
        assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 2, frameId = 2, flags = 0))
        queue.enqueue(PendingVideoFrame(ptsUs = 50_000L, isKeyframe = false, payload = byteArrayOf(9, 9)))
        val tinyBuf = java.nio.ByteBuffer.allocate(16)
        val refOutcome = feedCodecInputBuffer(
            frame = PendingVideoFrame(ptsUs = 33_334L, isKeyframe = false, payload = ByteArray(64) { 2 }, isDisposable = false),
            inputBuffer = tinyBuf,
            pendingFrames = queue,
            continuityGate = gate,
            queuePayload = { _, _ -> error("must not queue payload into undersized inputBuffer") },
            queueEmptyInput = { emptyQueued += 1 },
            onRequestKeyframe = { keyframeRequests += 1 }
        )
        assertEquals(InputBufferDrainOutcome.RESET_GOP_REQUEST_KEYFRAME, refOutcome)
        assertEquals(2, emptyQueued)
        assertEquals(2, keyframeRequests)
        assertTrue("Remaining GOP frames must be cleared on failed reference P-frame input", queue.isEmpty())
        assertTrue("Continuity gate must reset on failed reference P-frame input", gate.isWaitingForKeyframe)

        // 3. Undersized or null input buffer on a disposable non-keyframe keeps GOP alive cleanly!
        assertEquals(
            VideoContinuityDecision.ACCEPT,
            gate.evaluate(gopId = 3, frameId = 1, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        )
        assertEquals(
            VideoContinuityDecision.ACCEPT,
            gate.evaluate(gopId = 3, frameId = 2, flags = VideoCodecConfigKey.VIDEO_FLAG_DISPOSABLE)
        )
        queue.enqueue(PendingVideoFrame(ptsUs = 66_668L, isKeyframe = false, payload = byteArrayOf(4, 5)))
        val dispOutcome = feedCodecInputBuffer(
            frame = PendingVideoFrame(ptsUs = 50_001L, isKeyframe = false, payload = ByteArray(64) { 3 }, isDisposable = true),
            inputBuffer = tinyBuf,
            pendingFrames = queue,
            continuityGate = gate,
            queuePayload = { _, _ -> error("must not queue payload into undersized inputBuffer") },
            queueEmptyInput = { emptyQueued += 1 },
            onRequestKeyframe = { keyframeRequests += 1 }
        )
        assertEquals(InputBufferDrainOutcome.SKIPPED_DISPOSABLE, dispOutcome)
        assertEquals(3, emptyQueued)
        assertEquals("Disposable skip must NOT trigger keyframe request", 2, keyframeRequests)
        assertEquals("Remaining queued frame must remain intact", 1, queue.size)
        assertTrue("Continuity gate must stay active after disposable skip", !gate.isWaitingForKeyframe)
        assertEquals(
            "Next reference P-frame in same GOP must still be accepted",
            VideoContinuityDecision.ACCEPT,
            gate.evaluate(gopId = 3, frameId = 3, flags = 0)
        )

        // 4. Adequate input buffer copies payload and queues normally.
        val goodBuf = java.nio.ByteBuffer.allocate(64)
        var queuedSize = -1
        val okOutcome = feedCodecInputBuffer(
            frame = PendingVideoFrame(ptsUs = 66_668L, isKeyframe = false, payload = byteArrayOf(10, 20, 30)),
            inputBuffer = goodBuf,
            pendingFrames = queue,
            continuityGate = gate,
            queuePayload = { size, _ -> queuedSize = size },
            queueEmptyInput = { error("must not queue empty buffer when capacity suffices") },
            onRequestKeyframe = { keyframeRequests += 1 }
        )
        assertEquals(InputBufferDrainOutcome.QUEUED, okOutcome)
        assertEquals(3, queuedSize)
        assertEquals(2, keyframeRequests)
    }

    @Test
    fun exam_rc7_stale_decoded_output_catchup_sheds_only_after_first_frame_and_backlog_over_two() {
        val pacer = AdaptivePlayoutPacer(initialFps = 60)
        val tracker = KotlinFirstFrameTracker()
        val epoch = tracker.resetForNewSession()

        // First frame of an epoch must NEVER be shed even if stale with high backlog.
        assertTrue(
            !shouldDropDecodedOutputForCatchup(
                pacer = pacer,
                firstFrameAlreadyRendered = tracker.hasRendered(epoch),
                backlogFrames = 5,
                frameAgeMs = 120
            )
        )

        assertTrue(tracker.tryMarkRendered(epoch, outputActuallyRendered = true))
        assertTrue(tracker.hasRendered(epoch))

        // Backlog <= 2 must never shed; backlog > 2 with age > budget sheds stale decoded display frame.
        assertTrue(!shouldDropDecodedOutputForCatchup(pacer, true, backlogFrames = 2, frameAgeMs = 120))
        assertTrue(!shouldDropDecodedOutputForCatchup(pacer, true, backlogFrames = 3, frameAgeMs = 15))
        assertTrue(shouldDropDecodedOutputForCatchup(pacer, true, backlogFrames = 3, frameAgeMs = 80))

        // Verify KotlinCodecOutputs preserves arrival receivedAtNs and tracks inFlightCount.
        val outputs = KotlinCodecOutputs()
        val pts1 = outputs.register(PendingVideoFrame(100L, true, byteArrayOf(1), renderEpoch = epoch, receivedAtNs = 1_000_000L))
        outputs.register(PendingVideoFrame(200L, false, byteArrayOf(2), renderEpoch = epoch, receivedAtNs = 2_000_000L))
        outputs.register(PendingVideoFrame(300L, false, byteArrayOf(3), renderEpoch = epoch, receivedAtNs = 3_000_000L))
        assertEquals(3, outputs.inFlightCount)
        val taken = outputs.takeForRendering(pts1, epoch)!!
        assertEquals(1_000_000L, taken.receivedAtNs)
        assertEquals(2, outputs.inFlightCount)
    }
}
