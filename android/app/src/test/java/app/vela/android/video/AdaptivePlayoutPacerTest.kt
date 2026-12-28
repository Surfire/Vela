package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AdaptivePlayoutPacerTest {

    @Test
    fun cleanLan60And120FpsReturnsNullForZeroLatencyTax() {
        assertEquals(32_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(45_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
        val pacer = AdaptivePlayoutPacer()
        val interval60Ns = 16_666_667L
        var nowNs = 1_000_000_000L
        var ptsUs = 0L
        for (i in 0 until 60) {
            val jitter = if (i % 2 == 0) 600_000L else -400_000L
            assertNull(
                "clean 60fps LAN frame $i must render immediately",
                pacer.computeRenderTimestampNs(nowNs + jitter, ptsUs, interval60Ns)
            )
            nowNs += interval60Ns
            ptsUs += 16_667L
        }

        pacer.reset()
        val interval120Ns = 8_333_333L
        nowNs = 2_000_000_000L
        ptsUs = 0L
        for (i in 0 until 60) {
            val jitter = if (i % 2 == 0) 400_000L else -300_000L
            assertNull(
                "clean 120fps LAN frame $i must render immediately",
                pacer.computeRenderTimestampNs(nowNs + jitter, ptsUs, interval120Ns)
            )
            nowNs += interval120Ns
            ptsUs += 8_333L
        }
    }

    @Test
    fun fiveG50msSpikeBunchedBurstSpacesFramesMonotonicallyWithinBounds() {
        assertEquals(32_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(45_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
        val pacer = AdaptivePlayoutPacer()
        val interval60Ns = 16_666_667L
        val baseNs = 1_000_000_000L
        // Prime steady baseline frame.
        assertNull(pacer.computeRenderTimestampNs(baseNs, 0L, interval60Ns))

        // 50ms 5G radio stall releases 4 frames bunched within 2ms.
        val scheduled = mutableListOf<Long>()
        val burstArrivals = listOf(66_667_000L, 67_200_000L, 67_800_000L, 68_400_000L)
        for ((idx, offNs) in burstArrivals.withIndex()) {
            val nowNs = baseNs + offNs
            val ptsUs = (idx + 1) * 16_667L
            val ts = pacer.computeRenderTimestampNs(nowNs, ptsUs, interval60Ns)
            assertNotNull("jitter burst frame $idx should be smoothed", ts)
            requireNotNull(ts)
            assertTrue("render ts must be causal (>= nowNs)", ts >= nowNs)
            assertTrue(
                "render ts must stay bounded <= nowNs + 45ms",
                ts <= nowNs + AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS
            )
            scheduled.add(ts)
        }
        for (i in 1 until scheduled.size) {
            val gapNs = scheduled[i] - scheduled[i - 1]
            assertTrue(
                "bunched frames must stay spaced >= 13ms (got ${gapNs / 1_000_000.0}ms)",
                gapNs >= 13_000_000L
            )
        }
    }

    @Test
    fun idlePauseAndPtsJumpReanchorCleanlyWithoutStalling() {
        assertEquals(32_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(45_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
        val pacer = AdaptivePlayoutPacer()
        val interval60Ns = 16_666_667L
        val baseNs = 1_000_000_000L
        assertNull(pacer.computeRenderTimestampNs(baseNs, 0L, interval60Ns))
        // Trigger jitter smoothing.
        assertNotNull(pacer.computeRenderTimestampNs(baseNs + 40_000_000L, 16_667L, interval60Ns))

        // Idle gap > 250ms cleanly re-anchors and returns null immediately.
        val afterIdleNs = baseNs + 400_000_000L
        assertNull(pacer.computeRenderTimestampNs(afterIdleNs, 33_334L, interval60Ns))

        // Non-monotonic PTS jump also resets cleanly and returns null.
        val afterJumpNs = afterIdleNs + interval60Ns
        assertNull(pacer.computeRenderTimestampNs(afterJumpNs, 100L, interval60Ns))
        // After a few clean frames, decayed jitter drops below 4ms and returns null (0ms LAN tax).
        var lastResult: Long? = null
        for (i in 1..20) {
            val nowNs = afterJumpNs + i * interval60Ns
            val ts = pacer.computeRenderTimestampNs(nowNs, 100L + i * 16_667L, interval60Ns)
            if (ts != null) {
                assertTrue("decayed jitter render ts must stay causal", ts >= nowNs)
                assertTrue(
                    "decayed jitter render ts must stay bounded",
                    ts <= nowNs + AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS
                )
            }
            lastResult = ts
        }
        assertEquals(null, lastResult)
    }

    @Test
    fun dynamicDeltaPtsCadenceFixes30FpsSpacingEvenOn120HzDisplayAndDecaysByWallClock() {
        val pacer = AdaptivePlayoutPacer(initialFps = 120)
        val display120IntervalNs = 8_333_333L
        var nowNs = 1_000_000_000L
        var ptsUs = 0L

        // Establish a steady 30fps stream (33.333ms PTS spacing) on a 120Hz display.
        for (i in 0 until 8) {
            assertNull(pacer.computeRenderTimestampNs(nowNs, ptsUs, display120IntervalNs))
            nowNs += 33_333_000L
            ptsUs += 33_333L
        }
        assertTrue(
            "estimated cadence should converge near 30fps (got ${pacer.estimatedCadenceFps()})",
            pacer.estimatedCadenceFps() in 28..32
        )

        // 50ms 5G stall followed by 3 bunched 30fps frames arriving 0.5ms apart:
        // must space near 30fps (~28ms), NOT frozen 120Hz (7.08ms)!
        val stallBaseNs = nowNs + 50_000_000L
        val scheduled = mutableListOf<Long>()
        for (idx in 0 until 3) {
            val arrivalNs = stallBaseNs + idx * 500_000L
            val ts = pacer.computeRenderTimestampNs(arrivalNs, ptsUs + idx * 33_333L, display120IntervalNs)
            assertNotNull(ts)
            scheduled.add(ts!!)
        }
        val firstGapNs = scheduled[1] - scheduled[0]
        assertTrue(
            "30fps burst must space near 28ms instead of 120Hz 7ms (got ${firstGapNs / 1_000_000.0}ms)",
            firstGapNs >= 26_000_000L
        )

        // Wall-clock 250ms half-life decay: after ~1.1s of clean 30fps frames (~33 frames),
        // 50ms jitter must decay below 4ms and return null (old 0.96^n took >60 frames / >2s!).
        var cleanNowNs = stallBaseNs + 33_333_000L
        var cleanPtsUs = ptsUs + 3 * 33_333L
        var lastTs: Long? = null
        for (i in 0 until 34) {
            lastTs = pacer.computeRenderTimestampNs(cleanNowNs, cleanPtsUs, display120IntervalNs)
            cleanNowNs += 33_333_000L
            cleanPtsUs += 33_333L
        }
        assertNull("wall-clock 250ms half-life must decay 50ms jitter below 4ms within ~1.1s at 30fps", lastTs)
    }

    @Test
    fun shouldDropStaleDecodedFrameOnlyWhenBacklogExceedsTwoAndAgeExceedsBudget() {
        val pacer = AdaptivePlayoutPacer(initialFps = 60)
        assertTrue(!pacer.shouldDropStaleDecodedFrame(backlogFrames = 1, frameAgeMs = 120))
        assertTrue(!pacer.shouldDropStaleDecodedFrame(backlogFrames = 2, frameAgeMs = 120))
        assertTrue(!pacer.shouldDropStaleDecodedFrame(backlogFrames = 3, frameAgeMs = 15))
        assertTrue(pacer.shouldDropStaleDecodedFrame(backlogFrames = 3, frameAgeMs = 80))
    }

    @Test
    fun surfaceFrameRateQuantizesLtpoCadenceAndAdaptivePlaybackReusesCodec() {
        assertEquals(0f, quantizeSurfaceFrameRateHz(0f), 0.001f)
        assertEquals(30f, quantizeSurfaceFrameRateHz(30f), 0.001f)
        assertEquals(60f, quantizeSurfaceFrameRateHz(60f), 0.001f)
        assertEquals(90f, quantizeSurfaceFrameRateHz(90f), 0.001f)
        assertEquals(120f, quantizeSurfaceFrameRateHz(120f), 0.001f)

        val (maxW, maxH) = computeAdaptiveMaxDimensions(2560, 1600)
        assertEquals(2560, maxW)
        assertEquals(1600, maxH)
        val active = VideoCodecConfigKey.fromFrame(2560, 1600, codecId = 2, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        val drsDown = VideoCodecConfigKey.fromFrame(1600, 1000, codecId = 2, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        val drsTooBig = VideoCodecConfigKey.fromFrame(3840, 2160, codecId = 2, flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME)
        assertTrue(active.matchesActiveCodec(drsDown, maxW, maxH))
        assertTrue(!active.matchesActiveCodec(drsTooBig, maxW, maxH))
        // Without adaptive max dimensions (bare fallback), any resolution change forces reconfigure.
        assertTrue(!active.matchesActiveCodec(drsDown, 0, 0))
    }

    @Test
    fun ultraLowLatencyModeBypassesAllPlayoutDelayEvenUnderHeavyJitter() {
        val pacer = AdaptivePlayoutPacer()
        val interval60Ns = 16_666_667L
        val baseNs = 1_000_000_000L

        pacer.ultraLowLatencyMode = true
        assertNull(pacer.computeRenderTimestampNs(baseNs, 0L, interval60Ns))
        // Even a 50ms radio stall + 4-frame bunched burst must return null (0.0ms delay) in game mode!
        val burstArrivals = listOf(66_667_000L, 67_200_000L, 67_800_000L, 68_400_000L)
        for ((idx, offNs) in burstArrivals.withIndex()) {
            assertNull(
                "ultraLowLatencyMode must bypass playout pacer with 0.0ms delay (frame $idx)",
                pacer.computeRenderTimestampNs(baseNs + offNs, (idx + 1) * 16_667L, interval60Ns)
            )
        }

        // Turning ultraLowLatencyMode off resumes normal bounded smoothing (<= 32ms delay / <= 45ms lookahead).
        pacer.ultraLowLatencyMode = false
        val resumeBase = baseNs + 500_000_000L
        assertNull(pacer.computeRenderTimestampNs(resumeBase, 500_000L, interval60Ns))
        val smoothed = pacer.computeRenderTimestampNs(resumeBase + 40_000_000L, 516_667L, interval60Ns)
        assertNotNull("Normal mode must resume jitter smoothing after ultraLowLatencyMode=false", smoothed)
        assertTrue(smoothed!! <= resumeBase + 40_000_000L + AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
    }
}
