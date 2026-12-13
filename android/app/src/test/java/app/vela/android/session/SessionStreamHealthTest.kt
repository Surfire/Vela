package app.vela.android.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionStreamHealthTest {

    @Test
    fun neverMislabeledLowFpsStreamAsStaticIdleWithoutExplicitStaticSignal() {
        for (lowFps in 1..9) {
            val status = SessionStreamHealthClassifier.classify(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                actualFps = lowFps,
                targetRefreshHz = 120,
                stillActive = false,
                staticIdleSignal = false,
                thermalThrottled = false,
                hasReceivedFpsSample = true
            )
            assertEquals(StreamHealthKind.LOW_FPS, status.kind)
            assertTrue("Low FPS ($lowFps) without static signal must request recovery", status.needsRecoveryAction)
            assertFalse("HUD must NOT lie '静止' at ${lowFps}fps", status.hudFpsLabel.contains("静止"))
            assertFalse("More sheet must NOT lie '静止省电' at ${lowFps}fps", status.moreStatusLine.contains("静止"))
            assertTrue("HUD must distinguish actual FPS vs target Hz", status.hudFpsLabel.contains("$lowFps/120Hz"))
            assertTrue("More sheet must distinguish actual FPS vs target Hz", status.moreStatusLine.contains("${lowFps}fps") && status.moreStatusLine.contains("120Hz"))
        }
    }

    @Test
    fun zeroFpsAfterSamplingWithoutStaticSignalIsStalledWithRecoveryNotStaticIdle() {
        val stalled = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 0,
            targetRefreshHz = 60,
            stillActive = false,
            staticIdleSignal = false,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.STALLED, stalled.kind)
        assertTrue(stalled.needsRecoveryAction)
        assertFalse(stalled.hudFpsLabel.contains("静止"))
        assertFalse(stalled.moreStatusLine.contains("静止"))

        // Before first FPS measurement window completes, 0fps should show measuring (no false alarm)
        val measuring = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 0,
            targetRefreshHz = 120,
            stillActive = false,
            staticIdleSignal = false,
            hasReceivedFpsSample = false
        )
        assertEquals(StreamHealthKind.MEASURING, measuring.kind)
        assertFalse(measuring.needsRecoveryAction)
        assertFalse(measuring.hudFpsLabel.contains("静止"))
    }

    @Test
    fun staticIdleLabelRequiresExplicitStillOrStaticIdleSignalAndKeepsTargetHzDistinct() {
        val losslessStill = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 0,
            targetRefreshHz = 120,
            stillActive = true,
            staticIdleSignal = false,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.STATIC_IDLE, losslessStill.kind)
        assertFalse(losslessStill.needsRecoveryAction)
        assertTrue(losslessStill.hudFpsLabel.contains("静止省电"))
        assertTrue(losslessStill.hudFpsLabel.contains("4:4:4"))
        assertTrue(losslessStill.hudFpsLabel.contains("120Hz"))
        assertTrue(losslessStill.moreStatusLine.contains("静止省电"))

        val explicitIdle = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 2,
            targetRefreshHz = 60,
            stillActive = false,
            staticIdleSignal = true,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.STATIC_IDLE, explicitIdle.kind)
        assertFalse(explicitIdle.needsRecoveryAction)
        assertTrue(explicitIdle.hudFpsLabel.contains("静止省电"))
    }

    @Test
    fun distinguishesThermalLowFpsAndHealthyHighRefreshStreams() {
        val thermalLow = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 6,
            targetRefreshHz = 60,
            stillActive = false,
            thermalThrottled = true,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.LOW_FPS, thermalLow.kind)
        assertTrue(thermalLow.needsRecoveryAction)
        assertTrue(thermalLow.hudFpsLabel.contains("温控"))
        assertTrue(thermalLow.moreStatusLine.contains("温控"))

        val healthy = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 118,
            targetRefreshHz = 120,
            stillActive = false,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.HEALTHY, healthy.kind)
        assertFalse(healthy.needsRecoveryAction)
        assertEquals("118/120Hz", healthy.hudFpsLabel)
        assertTrue(healthy.moreStatusLine.contains("118fps"))
        assertTrue(healthy.moreStatusLine.contains("120Hz"))
    }

    @Test
    fun computeStaticIdleSignalRequiresHealthyRecentHeartbeatAndInputQuiescence() {
        val nowMs = 100_000L

        // Static event-driven desktop (0fps or 1..9fps taskbar clock ticks) with fresh Pong & no recent input -> TRUE
        for (fps in 0 until SessionStreamHealthClassifier.LOW_FPS_THRESHOLD) {
            assertTrue(
                "Static desktop at ${fps}fps with fresh Pong and quiet input must be STATIC_IDLE",
                SessionStreamHealthClassifier.computeStaticIdleSignal(
                    isConnected = true,
                    hasFirstFrame = true,
                    waitingForFrameRecovery = false,
                    thermalThrottled = false,
                    actualFps = fps,
                    rttMs = 4.2f,
                    lastPongAtMs = nowMs - 2_000L,
                    lastRemoteInputAtMs = nowMs - 1_500L,
                    nowMs = nowMs
                )
            )
        }

        // Freshly connected static desktop with zero remote input yet (lastRemoteInputAtMs == 0) -> TRUE
        assertTrue(
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = false,
                actualFps = 0,
                rttMs = 3.1f,
                lastPongAtMs = nowMs - 8_000L, // exact 8s freshness boundary
                lastRemoteInputAtMs = 0L,
                nowMs = nowMs
            )
        )

        // Active user input (< 1500ms ago) MUST NOT suppress stall/low-fps alarms -> FALSE
        for (idleMs in listOf(0L, 400L, 1_499L)) {
            assertFalse(
                "Active remote input (${idleMs}ms ago) at 0fps must remain STALLED, not static idle",
                SessionStreamHealthClassifier.computeStaticIdleSignal(
                    isConnected = true,
                    hasFirstFrame = true,
                    waitingForFrameRecovery = false,
                    thermalThrottled = false,
                    actualFps = 0,
                    rttMs = 4.2f,
                    lastPongAtMs = nowMs - 1_000L,
                    lastRemoteInputAtMs = nowMs - idleMs,
                    nowMs = nowMs
                )
            )
        }

        // Stale or missing Pong heartbeat MUST NOT claim static idle -> FALSE
        assertFalse(
            "Stale Pong (>8s) must NOT classify as static idle",
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = false,
                actualFps = 0,
                rttMs = 4.2f,
                lastPongAtMs = nowMs - 8_001L,
                lastRemoteInputAtMs = nowMs - 5_000L,
                nowMs = nowMs
            )
        )
        assertFalse(
            "Missing Pong (lastPongAtMs=0) must NOT classify as static idle",
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = false,
                actualFps = 0,
                rttMs = 4.2f,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L,
                nowMs = nowMs
            )
        )
        assertFalse(
            "Invalid zero RTT must NOT classify as static idle",
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = false,
                actualFps = 0,
                rttMs = 0f,
                lastPongAtMs = nowMs - 1_000L,
                lastRemoteInputAtMs = 0L,
                nowMs = nowMs
            )
        )

        // Thermal throttling, frame recovery, disconnected, missing first frame, or active >=10fps -> FALSE
        assertFalse(
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = true,
                actualFps = 4,
                rttMs = 4.2f,
                lastPongAtMs = nowMs - 1_000L,
                lastRemoteInputAtMs = nowMs - 5_000L,
                nowMs = nowMs
            )
        )
        assertFalse(
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = true,
                thermalThrottled = false,
                actualFps = 0,
                rttMs = 4.2f,
                lastPongAtMs = nowMs - 1_000L,
                lastRemoteInputAtMs = nowMs - 5_000L,
                nowMs = nowMs
            )
        )
        assertFalse(
            SessionStreamHealthClassifier.computeStaticIdleSignal(
                isConnected = true,
                hasFirstFrame = true,
                waitingForFrameRecovery = false,
                thermalThrottled = false,
                actualFps = 10,
                rttMs = 4.2f,
                lastPongAtMs = nowMs - 1_000L,
                lastRemoteInputAtMs = nowMs - 5_000L,
                nowMs = nowMs
            )
        )
    }

    @Test
    fun endToEndStaticIdleSignalPreventsFalseStallAlarmOnStaticDesktopAndKeepsRealStallAlarm() {
        val nowMs = 200_000L

        val staticSignal = SessionStreamHealthClassifier.computeStaticIdleSignal(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            thermalThrottled = false,
            actualFps = 0,
            rttMs = 3.8f,
            lastPongAtMs = nowMs - 1_500L,
            lastRemoteInputAtMs = nowMs - 4_000L,
            nowMs = nowMs
        )
        val staticHealth = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 0,
            targetRefreshHz = 120,
            stillActive = false,
            staticIdleSignal = staticSignal,
            thermalThrottled = false,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.STATIC_IDLE, staticHealth.kind)
        assertFalse(staticHealth.needsRecoveryAction)

        // User drags/types on frozen screen -> staticIdleSignal flips false -> real STALLED alarm fires!
        val activeInputSignal = SessionStreamHealthClassifier.computeStaticIdleSignal(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            thermalThrottled = false,
            actualFps = 0,
            rttMs = 3.8f,
            lastPongAtMs = nowMs - 1_500L,
            lastRemoteInputAtMs = nowMs - 300L,
            nowMs = nowMs
        )
        val stalledHealth = SessionStreamHealthClassifier.classify(
            isConnected = true,
            hasFirstFrame = true,
            waitingForFrameRecovery = false,
            actualFps = 0,
            targetRefreshHz = 120,
            stillActive = false,
            staticIdleSignal = activeInputSignal,
            thermalThrottled = false,
            hasReceivedFpsSample = true
        )
        assertEquals(StreamHealthKind.STALLED, stalledHealth.kind)
        assertTrue(stalledHealth.needsRecoveryAction)
    }
}
