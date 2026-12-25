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
