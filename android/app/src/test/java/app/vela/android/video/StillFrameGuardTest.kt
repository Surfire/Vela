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
}
