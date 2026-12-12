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
}
