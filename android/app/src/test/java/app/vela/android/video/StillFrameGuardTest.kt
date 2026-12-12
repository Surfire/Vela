package app.vela.android.video

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StillFrameGuardTest {

    @Test
    fun acceptsMatchingStillFrameAfterVideoFrame() {
        val guard = StillFrameGuard()
        val gen = guard.onVideoFrame(gopId = 3, frameId = 42, width = 1260, height = 2800)

        assertTrue(
            guard.shouldAcceptStillFrame(
                gopId = 3,
                frameId = 42,
                width = 1260,
                height = 2800,
                expectedGeneration = gen
            )
        )
    }

    @Test
    fun rejectsStillFrameWithMismatchedDimensions() {
        val guard = StillFrameGuard()
        val gen = guard.onVideoFrame(gopId = 4, frameId = 1, width = 2800, height = 1260)

        // Stale portrait still frame arriving after landscape orientation switch
        assertFalse(
            guard.shouldAcceptStillFrame(
                gopId = 4,
                frameId = 1,
                width = 1260,
                height = 2800,
                expectedGeneration = gen
            )
        )
    }

    @Test
    fun rejectsStillFrameFromOlderGop() {
        val guard = StillFrameGuard()
        val gen = guard.onVideoFrame(gopId = 5, frameId = 1, width = 1260, height = 2800)

        assertFalse(
            guard.shouldAcceptStillFrame(
                gopId = 4,
                frameId = 99,
                width = 1260,
                height = 2800,
                expectedGeneration = gen
            )
        )
    }

    @Test
    fun rejectsStillFrameFromOlderFrameInSameGop() {
        val guard = StillFrameGuard()
        guard.onVideoFrame(gopId = 5, frameId = 10, width = 1260, height = 2800)
        val gen = guard.onVideoFrame(gopId = 5, frameId = 11, width = 1260, height = 2800)

        assertFalse(
            guard.shouldAcceptStillFrame(
                gopId = 5,
                frameId = 10,
                width = 1260,
                height = 2800,
                expectedGeneration = gen
            )
        )
    }

    @Test
    fun rejectsInFlightStillSupersededByNewerVideoGeneration() {
        val guard = StillFrameGuard()
        val genBeforeStill = guard.onVideoFrame(gopId = 5, frameId = 10, width = 1260, height = 2800)

        // Newer video frame arrives while still decode/post is in flight
        guard.onVideoFrame(gopId = 5, frameId = 11, width = 1260, height = 2800)

        assertFalse(
            guard.shouldAcceptStillFrame(
                gopId = 5,
                frameId = 11,
                width = 1260,
                height = 2800,
                expectedGeneration = genBeforeStill
            )
        )
    }

    @Test
    fun codecReleaseInvalidatesInFlightStills() {
        val guard = StillFrameGuard()
        val gen = guard.onVideoFrame(gopId = 2, frameId = 5, width = 1260, height = 2800)
        guard.onCodecReleased()

        assertFalse(
            guard.shouldAcceptStillFrame(
                gopId = 2,
                frameId = 5,
                width = 1260,
                height = 2800,
                expectedGeneration = gen
            )
        )
    }

    @Test
    fun rejectsInvalidZeroDimensions() {
        val guard = StillFrameGuard()
        assertFalse(guard.shouldAcceptStillFrame(gopId = 1, frameId = 1, width = 0, height = 100))
        assertFalse(guard.shouldAcceptStillFrame(gopId = 1, frameId = 1, width = 100, height = 0))
    }

    @Test
    fun previewSnapshotSizeCapsWidthAt480AndPreservesAspect() {
        val (w1, h1) = computePreviewSnapshotSize(1920, 1080)
        org.junit.Assert.assertEquals(480, w1)
        org.junit.Assert.assertEquals(270, h1)

        val (w2, h2) = computePreviewSnapshotSize(360, 720)
        org.junit.Assert.assertEquals(360, w2)
        org.junit.Assert.assertEquals(720, h2)

        val (w3, h3) = computePreviewSnapshotSize(0, 1080)
        org.junit.Assert.assertEquals(0, w3)
        org.junit.Assert.assertEquals(0, h3)
    }

    @Test
    fun videoCodecConfigKeyTracksTenBitAndChroma444Changes() {
        val base = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0x01)
        val tenBit = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0x01 or 0x04)
        val chroma444 = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0x01 or 0x08)

        assertFalse(base.isTenBit)
        assertFalse(base.isChroma444)
        assertTrue(tenBit.isTenBit)
        assertFalse(tenBit.isChroma444)
        assertTrue(chroma444.isChroma444)
        org.junit.Assert.assertNotEquals(base, tenBit)
        org.junit.Assert.assertNotEquals(base, chroma444)
        org.junit.Assert.assertNotEquals(tenBit, chroma444)
    }

    @Test
    fun stillBitmapPoolExcludesBothDisplayedAndInFlightPendingBitmapsFromReuse() {
        val pool = StillBitmapPoolTracker<String>(capacity = 3)

        // Decode frame #1 into slot 0 and mark it displayed
        val s1 = pool.selectSlotForDecode { true }
        org.junit.Assert.assertEquals(0, s1.slotIndex)
        org.junit.Assert.assertNull(s1.reusable)
        val seq1 = pool.commitDecodedPending(s1.slotIndex, "bmp1")
        org.junit.Assert.assertTrue(pool.tryMarkDisplayed(seq1, "bmp1"))

        // Decode frame #2 into slot 1; still pending (mainHandler.post hasn't run yet!)
        val s2 = pool.selectSlotForDecode { true }
        org.junit.Assert.assertEquals(1, s2.slotIndex)
        org.junit.Assert.assertNull(s2.reusable)
        val seq2 = pool.commitDecodedPending(s2.slotIndex, "bmp2")

        // Frame #3 arrives BEFORE mainHandler applies frame #2: MUST NOT overwrite bmp1 (displayed) OR bmp2 (pending)!
        val s3 = pool.selectSlotForDecode { true }
        org.junit.Assert.assertEquals(2, s3.slotIndex)
        org.junit.Assert.assertNull(s3.reusable)
        val seq3 = pool.commitDecodedPending(s3.slotIndex, "bmp3")

        // Stale frame #2's late mainHandler runnable MUST be rejected now that frame #3 superseded it!
        org.junit.Assert.assertFalse(pool.tryMarkDisplayed(seq2, "bmp2"))

        // Frame #3 promotes cleanly; subsequent decode rotates away from displayed "bmp3"
        org.junit.Assert.assertTrue(pool.tryMarkDisplayed(seq3, "bmp3"))
        val s4 = pool.selectSlotForDecode { true }
        org.junit.Assert.assertNotEquals("bmp3", s4.reusable)
        org.junit.Assert.assertTrue(s4.reusable == "bmp1" || s4.reusable == "bmp2")
    }

    @Test
    fun videoColorSpaceSpecMapsProtocolHdrAndP3AndTriggersCodecReconfigKeyChange() {
        val hdrPq = VideoColorSpaceSpec.fromProtocol("bt2020", "pq", "10bit_420")
        org.junit.Assert.assertTrue(hdrPq.isHdr)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_STANDARD_BT2020, hdrPq.colorStandard)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_TRANSFER_ST2084, hdrPq.colorTransfer)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_RANGE_LIMITED, hdrPq.colorRange)

        val hdrHlg = VideoColorSpaceSpec.fromProtocol("display_p3", "hlg", "auto")
        org.junit.Assert.assertTrue(hdrHlg.isHdr)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_STANDARD_BT2020, hdrHlg.colorStandard)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_TRANSFER_HLG, hdrHlg.colorTransfer)

        val sdr444 = VideoColorSpaceSpec.fromProtocol("display_p3", "bt709", "444")
        org.junit.Assert.assertFalse(sdr444.isHdr)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_STANDARD_BT709, sdr444.colorStandard)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_TRANSFER_SDR_VIDEO, sdr444.colorTransfer)
        org.junit.Assert.assertEquals(VideoColorSpaceSpec.COLOR_RANGE_FULL, sdr444.colorRange)

        val sdrKey = VideoCodecConfigKey.fromFrame(1920, 1080, 2, VideoCodecConfigKey.VIDEO_FLAG_TEN_BIT, sdr444)
        val hdrKey = VideoCodecConfigKey.fromFrame(1920, 1080, 2, VideoCodecConfigKey.VIDEO_FLAG_TEN_BIT, hdrPq)
        org.junit.Assert.assertNotEquals("SDR -> HDR10 transition must trigger codec reconfiguration", sdrKey, hdrKey)
    }

    @Test
    fun shouldAcceptStillOverlaySuppressesDesktopStillOverlayInNdkModeExceptWhenRemoteLocked() {
        // Unlocked NDK zero-GC stream MUST NOT overlay 250ms-polled PNG over live HWC SurfaceView
        org.junit.Assert.assertFalse(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = false))
        // Locked remote host (Windows Winlogon GDI fallback) MUST still render StillFrame in NDK mode
        org.junit.Assert.assertTrue(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = true))
        // Kotlin MediaCodec fallback updates StillFrameGuard synchronously per frame, so both are allowed
        org.junit.Assert.assertTrue(shouldAcceptStillOverlay(ndkActive = false, isRemoteLocked = false))
        org.junit.Assert.assertTrue(shouldAcceptStillOverlay(ndkActive = false, isRemoteLocked = true))
    }

    @Test
    fun clearStillOverlaySynchronouslyInvalidatesInFlightStillDecodes() {
        val guard = StillFrameGuard()
        val genBeforeClear = guard.onVideoFrame(gopId = 7, frameId = 15, width = 1920, height = 1080)

        // Simulate vela-still capturing genSnapshot before starting BitmapFactory.decodeByteArray
        val capturedGen = guard.snapshotIfAccepted(gopId = 7, frameId = 15, width = 1920, height = 1080)
        org.junit.Assert.assertEquals(genBeforeClear, capturedGen)

        // Main thread calls clearStillOverlay() while decode is in flight -> synchronously increments generation!
        val genAfterClear = guard.onStillCleared()
        org.junit.Assert.assertTrue(genAfterClear > genBeforeClear)
        assertFalse(guard.isGenerationCurrent(genBeforeClear))
        assertFalse(
            "In-flight still decode captured before clearStillOverlay() must never land after clearing",
            guard.shouldAcceptStillFrame(
                gopId = 7,
                frameId = 15,
                width = 1920,
                height = 1080,
                expectedGeneration = genBeforeClear
            )
        )

        // Active dimensions remain preserved so a brand-new post-clear still frame is accepted cleanly
        val postClearGen = guard.snapshotIfAccepted(gopId = 7, frameId = 15, width = 1920, height = 1080)
        org.junit.Assert.assertEquals(genAfterClear, postClearGen)
    }

    @Test
    fun kotlinFirstFrameTrackerGatesOnActualRenderedOutputAndEpochIsolation() {
        val tracker = KotlinFirstFrameTracker()
        val epoch0 = tracker.currentEpoch

        // Enqueueing / non-rendered codec config buffer must NEVER fire first-frame
        assertFalse(tracker.tryMarkRendered(epoch0, outputActuallyRendered = false))
        // Real releaseOutputBuffer(index, true) fires first-frame exactly once per epoch
        assertTrue(tracker.tryMarkRendered(epoch0, outputActuallyRendered = true))
        assertFalse(tracker.tryMarkRendered(epoch0, outputActuallyRendered = true))

        // Session/host/display switch resets epoch: late output from epoch0 MUST be rejected
        val epoch1 = tracker.resetForNewSession()
        org.junit.Assert.assertTrue(epoch1 > epoch0)
        assertFalse(tracker.isEpochCurrent(epoch0))
        assertFalse(tracker.tryMarkRendered(epoch0, outputActuallyRendered = true))

        // First real rendered output of epoch1 fires cleanly
        assertTrue(tracker.isEpochCurrent(epoch1))
        assertTrue(tracker.tryMarkRendered(epoch1, outputActuallyRendered = true))
    }
}
