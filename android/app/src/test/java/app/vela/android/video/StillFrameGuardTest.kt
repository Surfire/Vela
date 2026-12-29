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
        // A delayed hide posted for frame #1 must leave the new lock overlay visible.
        assertFalse(pool.tryHide(seq1))
        assertTrue(pool.tryHide(seq3))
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
    fun clearStillOverlayAdvancesGenerationAndRejectsRacingSubmitStillFrame() {
        val guard = StillFrameGuard()
        val pool = StillBitmapPoolTracker<String>(capacity = 3)
        guard.onVideoFrame(gopId = 3, frameId = 10, width = 1920, height = 1080)

        // Still task passes snapshotIfAccepted BEFORE unlock calls clearStillOverlay()
        val genSnapshot = guard.snapshotIfAccepted(gopId = 3, frameId = 10, width = 1920, height = 1080)
        org.junit.Assert.assertNotNull(genSnapshot)

        // Unlock calls clearStillOverlay() -> advances guard generation + clears pool
        val genAfterClear = guard.onOverlayCleared()
        pool.clearAll()
        org.junit.Assert.assertNotEquals(genSnapshot, genAfterClear)

        // Racing still finishes decoding and commits a fresh pendingSeq post-clearAll,
        // but generation check MUST reject it so stale lock still never displays over live desktop!
        val slot = pool.selectSlotForDecode { true }
        val pendingSeq = pool.commitDecodedPending(slot.slotIndex, "stale_lock_bitmap")
        assertFalse(
            "In-flight still snapshot must be rejected after clearStillOverlay()",
            guard.shouldAcceptStillFrame(
                gopId = 3,
                frameId = 10,
                width = 1920,
                height = 1080,
                expectedGeneration = genSnapshot!!
            )
        )
        pool.clearPendingIf(pendingSeq, "stale_lock_bitmap")
        assertFalse("Cleared pending still must not promote to displayed", pool.tryMarkDisplayed(pendingSeq, "stale_lock_bitmap"))
    }

    @Test
    fun kotlinContinuityGateRejectsUnconfirmedFrameGaps2To4AndAcceptsConfirmedDisposables() {
        val gate = KotlinVideoContinuityGate()
        val flagKeyframe = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME

        // Non-keyframe before first IDR is dropped
        org.junit.Assert.assertEquals(VideoContinuityDecision.DROP_WAIT_KEYFRAME, gate.evaluate(gopId = 1, frameId = 1, flags = 0))

        // Keyframe establishes GOP 1, frame 1
        org.junit.Assert.assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 1, frameId = 1, flags = flagKeyframe))
        // Contiguous frameGap == 1u accepted
        org.junit.Assert.assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 1, frameId = 2, flags = 0))

        // Unconfirmed frameGap == 2u (frame 3 missing without recorded disposable drop) MUST request IDR!
        org.junit.Assert.assertEquals(VideoContinuityDecision.REQUEST_KEYFRAME, gate.evaluate(gopId = 1, frameId = 4, flags = 0))
        assertTrue(gate.isWaitingForKeyframe)
        // Subsequent P-frame while awaiting IDR is dropped
        org.junit.Assert.assertEquals(VideoContinuityDecision.DROP_WAIT_KEYFRAME, gate.evaluate(gopId = 1, frameId = 5, flags = 0))

        // Fresh IDR on GOP 2 recovers cleanly
        org.junit.Assert.assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 2, frameId = 10, flags = flagKeyframe))
        // Unconfirmed frameGap == 3u and 4u also reject and request IDR
        org.junit.Assert.assertEquals(VideoContinuityDecision.REQUEST_KEYFRAME, gate.evaluate(gopId = 2, frameId = 13, flags = 0))

        // Fresh IDR on GOP 3; locally skipped disposable frames 21 & 22 are confirmed -> frame 23 accepted!
        org.junit.Assert.assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 3, frameId = 20, flags = flagKeyframe))
        gate.recordSkippedDisposable(gopId = 3, frameId = 21)
        gate.recordSkippedDisposable(gopId = 3, frameId = 22)
        org.junit.Assert.assertEquals(VideoContinuityDecision.ACCEPT, gate.evaluate(gopId = 3, frameId = 23, flags = 0))
    }

    @Test
    fun previewSnapshotScopeGuardRejectsCompletionAfterHostOrDisplaySwitch() {
        val origin = PreviewSnapshotTarget(hostId = "host-a", displayId = "virtual")
        assertTrue(PreviewSnapshotScopeGuard.matches(origin, PreviewSnapshotTarget("host-a", "virtual")))
        assertFalse(
            "Host switch mid-PixelCopy must reject saving snapshot into incoming host preview",
            PreviewSnapshotScopeGuard.matches(origin, PreviewSnapshotTarget("host-b", "virtual"))
        )
        assertFalse(
            "Display switch mid-PixelCopy must reject saving snapshot into new display preview",
            PreviewSnapshotScopeGuard.matches(origin, PreviewSnapshotTarget("host-a", "primary"))
        )
        assertFalse(PreviewSnapshotScopeGuard.matches(origin, null))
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

    @Test
    fun stillBitmapPoolEvictUnusedAndEvictAllIfNotDisplayedPreserveActiveBitmaps() {
        val pool = StillBitmapPoolTracker<String>(capacity = 3)

        val s1 = pool.selectSlotForDecode { true }
        val seq1 = pool.commitDecodedPending(s1.slotIndex, "bmp1")
        assertTrue(pool.tryMarkDisplayed(seq1, "bmp1"))

        // Decode bmp2 as pending without marking it displayed yet, then supersede it with bmp3
        // while bmp1 is still displayed so all 3 triple-buffer slots are genuinely occupied.
        val s2 = pool.selectSlotForDecode { true }
        pool.commitDecodedPending(s2.slotIndex, "bmp2")

        val s3 = pool.selectSlotForDecode { true }
        val seq3 = pool.commitDecodedPending(s3.slotIndex, "bmp3")
        // Now: bmp1 = displayed, bmp3 = pending, bmp2 = superseded/unused
        org.junit.Assert.assertEquals(3, pool.pooledCount())

        // evictUnused() drops ONLY idle bmp2, keeping displayed bmp1 and pending bmp3 intact.
        org.junit.Assert.assertEquals(1, pool.evictUnused())
        org.junit.Assert.assertEquals(2, pool.pooledCount())

        // When still overlay is hidden (stillVisible = false), evictAllIfNotDisplayed drops old
        // displayed bmp1 too while still preserving in-flight pending bmp3.
        org.junit.Assert.assertEquals(1, pool.evictAllIfNotDisplayed(stillVisible = false))
        org.junit.Assert.assertEquals(1, pool.pooledCount())

        // Once pending completes and overlay stays hidden, evictAllIfNotDisplayed reclaims all slots.
        pool.clearPendingIf(seq3, "bmp3")
        org.junit.Assert.assertEquals(1, pool.evictAllIfNotDisplayed(stillVisible = false))
        org.junit.Assert.assertEquals(0, pool.pooledCount())
    }

    @Test
    fun shouldPostKotlinFrameRenderedToMainGatesSteadyMotionWakeups() {
        assertFalse(
            "Steady motion without size change or transition must NOT wake Main thread at 120Hz",
            shouldPostKotlinFrameRenderedToMain(
                isFirstFrame = false,
                sizeChanged = false,
                transitionActive = false
            )
        )
        assertTrue(
            shouldPostKotlinFrameRenderedToMain(
                isFirstFrame = true,
                sizeChanged = false,
                transitionActive = false
            )
        )
        assertTrue(
            shouldPostKotlinFrameRenderedToMain(
                isFirstFrame = false,
                sizeChanged = true,
                transitionActive = false
            )
        )
        assertTrue(
            shouldPostKotlinFrameRenderedToMain(
                isFirstFrame = false,
                sizeChanged = false,
                transitionActive = true
            )
        )
    }

    @Test
    fun lockScreenStillFrameSurvivesReconnectAndResistsOldConnectionOverlayHide() {
        // Connection 1 renders high GOP/frame desktop video before disconnect.
        val conn1Guard = StillFrameGuard()
        conn1Guard.onVideoFrame(gopId = 5, frameId = 42, width = 1920, height = 1080)

        // Reconnect creates a brand-new per-connection guard (PR #111).
        val conn2Guard = StillFrameGuard()
        val activeGuard = conn2Guard

        // Locked Windows host in NDK mode must accept gopId=1, frameId=1 login still on conn2.
        assertTrue(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = true))
        val genSnapshot = conn2Guard.snapshotIfAccepted(gopId = 1, frameId = 1, width = 1920, height = 1080)
        assertTrue("Fresh reconnect guard must accept gopId=1 login still", genSnapshot != null)
        assertTrue(conn2Guard.isGenerationCurrent(genSnapshot!!, activeGuard))

        // Display decoded login still on the overlay pool.
        val pool = StillBitmapPoolTracker<String>(capacity = 3)
        val slot = pool.selectSlotForDecode { true }
        val seq = pool.commitDecodedPending(slot.slotIndex, "winlogon_still_1")
        assertTrue(pool.tryMarkDisplayed(seq, "winlogon_still_1"))
        org.junit.Assert.assertEquals(seq, pool.visibleSeq)

        // Late video callback on old conn1Guard must not invalidate conn2Guard or hide conn2's overlay.
        val oldGen = conn1Guard.onVideoFrame(gopId = 6, frameId = 1, width = 1920, height = 1080)
        assertFalse(conn1Guard.isGenerationCurrent(oldGen, activeGuard))
        assertTrue(conn2Guard.isGenerationCurrent(genSnapshot, activeGuard))
        assertFalse(pool.tryHide(0L))
        org.junit.Assert.assertEquals(seq, pool.visibleSeq)

        // Once unlocked and conn2 renders real video, hiding the displayed seq succeeds cleanly.
        assertTrue(pool.tryHide(seq))
        org.junit.Assert.assertEquals(0L, pool.visibleSeq)
    }

    @Test
    fun pendingLockedStillBufferPreservesPreLockStillInNdkModeAndDropsOnVideoOrReconnect() {
        val buffer = PendingLockedStillBuffer()
        val conn1Guard = StillFrameGuard()
        val payload1 = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x01)
        val payload2 = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x02)

        // 1. In NDK mode before DesktopStateV2(Locked) drains on Main, shouldAcceptStillOverlay is false;
        //    onSlotStillFrame stashes the frame (replacing any older stashed frame) until lock state arrives.
        assertFalse(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = false))
        buffer.stash(conn1Guard, gopId = 1, frameId = 1, width = 1920, height = 1080, payload = payload1)
        buffer.stash(conn1Guard, gopId = 1, frameId = 2, width = 1920, height = 1080, payload = payload2)

        // 2. DesktopStateV2(Locked) flips remoteLockedFlag=true on Main -> flushes latest stashed frame once.
        assertTrue(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = true))
        val flushed = buffer.takeForGuard(conn1Guard)
        assertTrue(flushed != null)
        org.junit.Assert.assertEquals(1, flushed!!.gopId)
        org.junit.Assert.assertEquals(2, flushed.frameId)
        org.junit.Assert.assertSame(payload2, flushed.payload)
        assertTrue(conn1Guard.snapshotIfAccepted(flushed.gopId, flushed.frameId, flushed.width, flushed.height) != null)
        // Consumed once: second take returns null.
        org.junit.Assert.assertNull(buffer.takeForGuard(conn1Guard))

        // 3. Stashed still from conn1 must NEVER flush onto a reconnected conn2Guard.
        buffer.stash(conn1Guard, gopId = 1, frameId = 3, width = 1920, height = 1080, payload = payload1)
        val conn2Guard = StillFrameGuard()
        org.junit.Assert.assertNull(buffer.takeForGuard(conn2Guard))

        // 4. Clearing on real video frame / Interactive transition discards any stashed still.
        buffer.stash(conn2Guard, gopId = 1, frameId = 1, width = 1920, height = 1080, payload = payload1)
        buffer.clear()
        org.junit.Assert.assertNull(buffer.takeForGuard(conn2Guard))
    }

    @Test
    fun uacSecurePromptAcceptsCappedStillInNdkModeAndClearsOnInteractiveVideoResume() {
        val guard = StillFrameGuard()
        val buffer = PendingLockedStillBuffer()
        val pool = StillBitmapPoolTracker<String>(capacity = 3)
        val uacJpeg = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x42)

        // 1. Live unlocked 4K desktop video is running in NDK mode.
        guard.onVideoFrame(gopId = 12, frameId = 450, width = 3840, height = 2160)
        assertFalse(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = false, isSecurePromptCaptureActive = false))

        // 2. UAC opens on Windows; 1080p-capped StillFrame arrives before DesktopStateV2(SECURE_PROMPT) drains on Main.
        buffer.stash(guard, gopId = 1, frameId = 1, width = 1920, height = 1080, payload = uacJpeg)

        // 3. DesktopStateV2(SECURE_PROMPT, canCaptureSecureDesktop=true) arrives on Main:
        //    NDK still overlay is now allowed, guard resets 4K/GOP baseline, and stashed UAC still flushes!
        assertTrue(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = false, isSecurePromptCaptureActive = true))
        guard.onSecureDesktopStillModeEntered()
        val flushed = buffer.takeForGuard(guard)
        assertTrue("Stashed UAC still must flush when SECURE_PROMPT activates", flushed != null)
        val genSnapshot = guard.snapshotIfAccepted(flushed!!.gopId, flushed.frameId, flushed.width, flushed.height)
        assertTrue("1080p-capped UAC still must be accepted after 4K desktop video", genSnapshot != null)
        val slot = pool.selectSlotForDecode { true }
        val seq = pool.commitDecodedPending(slot.slotIndex, "uac_still_1")
        assertTrue(pool.tryMarkDisplayed(seq, "uac_still_1"))
        org.junit.Assert.assertEquals(seq, pool.visibleSeq)

        // 4. UAC closes -> DesktopStateV2(INTERACTIVE) disables NDK still overlay; first 4K HEVC frame hides overlay cleanly.
        assertFalse(shouldAcceptStillOverlay(ndkActive = true, isRemoteLocked = false, isSecurePromptCaptureActive = false))
        val resumedGen = guard.onVideoFrame(gopId = 13, frameId = 1, width = 3840, height = 2160)
        assertFalse(guard.isGenerationCurrent(genSnapshot!!))
        assertTrue(guard.isGenerationCurrent(resumedGen))
        assertTrue(pool.tryHide(seq))
        org.junit.Assert.assertEquals(0L, pool.visibleSeq)
    }
}
