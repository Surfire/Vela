package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AdaptivePlayoutPacerTest {

    @Test
    fun cleanLan60And120FpsReturnsNullForZeroLatencyTax() {
        assertEquals(65_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(80_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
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
        assertEquals(65_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(80_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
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
        assertEquals(65_000_000L, AdaptivePlayoutPacer.MAX_PLAYOUT_DELAY_NS)
        assertEquals(80_000_000L, AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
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
    fun ultraLowLatencyModeZeroTaxOnCleanLanAndTight20msCapOnJitteryWan() {
        val pacer = AdaptivePlayoutPacer()
        val interval60Ns = 16_666_667L
        val baseNs = 1_000_000_000L

        pacer.ultraLowLatencyMode = true
        // Clean LAN / USB: even in ULL mode, jitter < 4ms returns null (0.0ms added delay).
        for (i in 0 until 10) {
            assertNull(
                "ULL clean LAN frame $i must bypass with 0.0ms delay",
                pacer.computeRenderTimestampNs(baseNs + i * interval60Ns, i * 16_667L, interval60Ns)
            )
        }
        // Heavy 50ms WAN/5G radio stall in ULL mode: applies tightly bounded <= 20ms delay / <= 24ms lookahead
        // (1:1 parity with Rust `playout_pacer.rs` PLAYOUT_ULL_MAX_DELAY_NS / PLAYOUT_ULL_MAX_SCHEDULE_AHEAD_NS).
        val burstBaseNs = baseNs + 10 * interval60Ns + 50_000_000L
        for (idx in 0 until 4) {
            val nowNs = burstBaseNs + idx * 600_000L
            val ts = pacer.computeRenderTimestampNs(nowNs, (10 + idx) * 16_667L, interval60Ns)
            assertNotNull("ULL mode on jittery WAN must apply tight smoothing (frame $idx)", ts)
            requireNotNull(ts)
            assertTrue("ULL render ts must stay causal", ts >= nowNs)
            assertTrue(
                "ULL render ts must stay bounded <= nowNs + 24ms (got ${(ts - nowNs) / 1_000_000.0}ms)",
                ts <= nowNs + AdaptivePlayoutPacer.ULL_MAX_SCHEDULE_AHEAD_NS
            )
        }

        // Turning ultraLowLatencyMode off resumes normal bounded smoothing (<= 65ms delay / <= 80ms lookahead).
        pacer.ultraLowLatencyMode = false
        val resumeBase = burstBaseNs + 500_000_000L
        assertNull(pacer.computeRenderTimestampNs(resumeBase, 500_000L, interval60Ns))
        val smoothed = pacer.computeRenderTimestampNs(resumeBase + 40_000_000L, 516_667L, interval60Ns)
        assertNotNull("Normal mode must resume jitter smoothing after ultraLowLatencyMode=false", smoothed)
        assertTrue(smoothed!! <= resumeBase + 40_000_000L + AdaptivePlayoutPacer.MAX_SCHEDULE_AHEAD_NS)
    }

    @Test
    fun exam_rc7_single_late_stall_caps_anchor_nudge_at_1_5ms_and_on_time_frame_pulls_anchor_down() {
        assertEquals(1_500_000L, AdaptivePlayoutPacer.MAX_LATE_ANCHOR_NUDGE_NS)
        val pacer = AdaptivePlayoutPacer(initialFps = 60)
        val stepUs = 16_667L
        val stepNs = 16_667_000L
        val baseNs = 10_000_000_000L

        // Warm 10 clean 60fps frames establishing true transit baseline at baseNs.
        for (i in 0 until 10) {
            assertNull(pacer.computeRenderTimestampNs(baseNs + i * stepNs, i * stepUs, 60))
        }

        // Inject ONE severe +80ms late frame followed by monotonic burst catch-up, then on-time frames
        // with small +/-3.5ms jitter (keeping peakJitter >= 4ms so pacer remains active!).
        // Old code snapped anchorArrivalNs up by +48ms on the single stall, pegging subsequent on-time
        // frames near MAX_SCHEDULE_AHEAD_NS (45ms). New code caps upward nudge to <= 1.5ms and pulls
        // anchorArrivalNs straight back down on on-time frames!
        val spikeIdx = 10
        var lastNowNs = baseNs + 9 * stepNs
        val lateFrameNowNs = baseNs + spikeIdx * stepNs + 80_000_000L
        val lateScheduled = pacer.computeRenderTimestampNs(lateFrameNowNs, spikeIdx * stepUs, 60)
        assertNotNull(lateScheduled)
        assertEquals("Late frame must render immediately at nowNs", lateFrameNowNs, lateScheduled)
        lastNowNs = lateFrameNowNs

        var maxTailAddedDelayMs = 0.0
        for (k in 1..45) {
            val idx = spikeIdx + k
            val latenessNs = when (k) {
                1 -> 64_000_000L
                2 -> 48_000_000L
                3 -> 32_000_000L
                4 -> 16_000_000L
                else -> if (k % 2 == 0) 3_500_000L else -3_500_000L
            }
            val nowNs = maxOf(baseNs + idx * stepNs + latenessNs, lastNowNs + 1_000_000L)
            lastNowNs = nowNs
            val ts = pacer.computeRenderTimestampNs(nowNs, idx * stepUs, 60) ?: nowNs
            if (k >= 35) {
                val addedMs = (ts - nowNs).coerceAtLeast(0L) / 1_000_000.0
                if (addedMs > maxTailAddedDelayMs) {
                    maxTailAddedDelayMs = addedMs
                }
            }
        }
        assertTrue(
            "After single +80ms stall and on-time recovery, anchor must pull back down to baseline",
            pacer.debugAnchorArrivalNsForTesting() <= baseNs
        )
        assertTrue(
            "After single +80ms stall and on-time recovery, playout delay must pull down cleanly instead of ratcheting to 65-80ms (got ${maxTailAddedDelayMs}ms)",
            maxTailAddedDelayMs <= 22.0
        )

        // Direct 1.5ms late-nudge cap proof: after ONE +120ms late frame (which is ~55ms past the 65ms cap),
        // anchorArrivalNs may nudge up by AT MOST +1.5ms (not +55ms!). A subsequent frame arriving
        // +3ms late (so minTransitAnchorNs = base + 3ms > base + 1.5ms, no pull-down) must schedule
        // strictly below MAX_SCHEDULE_AHEAD_NS (80ms), NEVER ratcheted near 80ms!
        pacer.reset()
        val capBaseNs = 15_000_000_000L
        assertNull(pacer.computeRenderTimestampNs(capBaseNs, 0L, 60))
        // Frame 1 stalls +120ms: ptsOffset=16.667ms, now=base+136.667ms -> late past 65ms cap -> anchor nudges <= +1.5ms.
        val stalledTs = pacer.computeRenderTimestampNs(capBaseNs + 136_667_000L, 16_667L, 60)
        assertEquals(capBaseNs + 136_667_000L, stalledTs)
        assertTrue(
            "Single late stall must cap anchor nudge at <= 1.5ms",
            pacer.debugAnchorArrivalNsForTesting() - capBaseNs <= AdaptivePlayoutPacer.MAX_LATE_ANCHOR_NUDGE_NS
        )
        // Frame 12 arrives +3ms late relative to true schedule (now = base + 12*16.667ms + 3ms).
        val probeNowNs = capBaseNs + 12 * stepNs + 3_000_000L
        val probeTs = pacer.computeRenderTimestampNs(probeNowNs, 12 * stepUs, 60)
        assertNotNull(probeTs)
        val probeAddedMs = (probeTs!! - probeNowNs) / 1_000_000.0
        assertTrue(
            "Single late stall must keep subsequent +3ms frame well below 80ms ratchet (got ${probeAddedMs}ms)",
            probeAddedMs <= 64.0
        )

        // Arrival-jitter decoupling: steady network arrivalNs with noisy post-decode nowNs jitter
        // must keep peakJitterMs == 0.0 and return null (zero LAN tax).
        pacer.reset()
        var arrNs = 20_000_000_000L
        var ptsUs = 0L
        for (i in 0 until 20) {
            val decodeLatencyNs = if (i % 2 == 0) 4_000_000L else 14_000_000L
            assertNull(
                "Decode jitter alone must not activate playout delay when network arrivalNs is clean (frame $i)",
                pacer.computeRenderTimestampNs(
                    nowNs = arrNs + decodeLatencyNs,
                    ptsUs = ptsUs,
                    fallbackFps = 60,
                    arrivalNs = arrNs
                )
            )
            arrNs += stepNs
            ptsUs += stepUs
        }
        assertEquals(0.0, pacer.peakJitterMs(), 0.001)
    }
}
