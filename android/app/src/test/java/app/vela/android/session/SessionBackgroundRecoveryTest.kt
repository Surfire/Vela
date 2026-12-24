package app.vela.android.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionBackgroundRecoveryTest {

    // -------------------------------------------------------------------------
    // BackgroundResumeProbeTracker
    // -------------------------------------------------------------------------

    @Test
    fun resumeProbeReturnsNotConnectedWhenDisconnectedAndClearsState() {
        val tracker = BackgroundResumeProbeTracker()
        tracker.onEnterBackground(nowMs = 10_000L)
        assertEquals(10_000L, tracker.backgroundedAtMs)

        val decision = tracker.onResume(
            nowMs = 20_000L,
            isConnected = false,
            lastPongAtMs = 9_000L,
            slotGeneration = 1L,
            probePingTimestampUs = 20_000_000L
        )
        assertEquals(ResumeProbeDecision.NotConnected, decision)
        assertNull(tracker.backgroundedAtMs)
        assertFalse(tracker.probeInFlight)
    }

    @Test
    fun resumeProbeRespectsExact1sBackgroundAnd4sStalePongBoundaries() {
        val tracker = BackgroundResumeProbeTracker()

        // 999ms in background + fresh pong (500ms ago) -> HealthyNoProbe
        tracker.onEnterBackground(nowMs = 10_000L)
        assertEquals(
            ResumeProbeDecision.HealthyNoProbe,
            tracker.onResume(
                nowMs = 10_999L,
                isConnected = true,
                lastPongAtMs = 10_499L,
                slotGeneration = 2L,
                probePingTimestampUs = 10_999_000L
            )
        )
        assertFalse(tracker.probeInFlight)

        // Exact 1,000ms in background (even with fresh pong) -> ProbeNow
        tracker.onEnterBackground(nowMs = 20_000L)
        val bgDecision = tracker.onResume(
            nowMs = 21_000L,
            isConnected = true,
            lastPongAtMs = 20_500L,
            slotGeneration = 2L,
            probePingTimestampUs = 21_000_000L
        )
        assertTrue(bgDecision is ResumeProbeDecision.ProbeNow)
        val probe = bgDecision as ResumeProbeDecision.ProbeNow
        assertEquals(1_200L, probe.timeoutMs)
        assertTrue(tracker.probeInFlight)
        assertEquals(21_000L, tracker.probeSentAtMs)
        assertEquals(2L, tracker.probeGeneration)

        // Pong arrives and clears in-flight state
        assertTrue(tracker.onPongReceived(echoedPingTimestampUs = 21_000_000L))
        assertFalse(tracker.probeInFlight)

        // No background, 3,999ms pong age -> HealthyNoProbe
        assertEquals(
            ResumeProbeDecision.HealthyNoProbe,
            tracker.onResume(
                nowMs = 30_000L,
                isConnected = true,
                lastPongAtMs = 26_001L,
                slotGeneration = 2L,
                probePingTimestampUs = 30_000_000L
            )
        )

        // No background, exact 4,000ms pong age -> ProbeNow
        val stalePongDecision = tracker.onResume(
            nowMs = 30_000L,
            isConnected = true,
            lastPongAtMs = 26_000L,
            slotGeneration = 2L,
            probePingTimestampUs = 30_000_000L
        )
        assertTrue(stalePongDecision is ResumeProbeDecision.ProbeNow)
        assertTrue((stalePongDecision as ResumeProbeDecision.ProbeNow).probeId > probe.probeId)

        // No background, missing pong (lastPongAtMs <= 0) -> ProbeNow
        tracker.reset()
        val missingPongDecision = tracker.onResume(
            nowMs = 40_000L,
            isConnected = true,
            lastPongAtMs = 0L,
            slotGeneration = 3L,
            probePingTimestampUs = 40_000_000L
        )
        assertTrue(missingPongDecision is ResumeProbeDecision.ProbeNow)
    }

    @Test
    fun resumeProbeTimeoutFencesProbeIdSlotGenerationPongAndReset() {
        val tracker = BackgroundResumeProbeTracker()
        tracker.onEnterBackground(nowMs = 1_000L)
        val p1 = tracker.onResume(
            nowMs = 6_000L,
            isConnected = true,
            lastPongAtMs = 1_000L,
            slotGeneration = 4L,
            probePingTimestampUs = 6_000_000L
        ) as ResumeProbeDecision.ProbeNow

        // Wrong probeId must NOT trigger reconnect and must keep active probe in flight
        assertFalse(tracker.onProbeTimeout(probeId = p1.probeId + 1L, currentSlotGeneration = 4L))
        assertTrue(tracker.probeInFlight)

        // Exact match triggers reconnect once and clears probeInFlight
        assertTrue(tracker.onProbeTimeout(probeId = p1.probeId, currentSlotGeneration = 4L))
        assertFalse(tracker.probeInFlight)
        assertFalse(
            "Duplicate timeout callback for the same probeId must be ignored",
            tracker.onProbeTimeout(probeId = p1.probeId, currentSlotGeneration = 4L)
        )

        // Pong arriving before timeout cancels reconnect
        tracker.onEnterBackground(nowMs = 10_000L)
        val p2 = tracker.onResume(
            nowMs = 15_000L,
            isConnected = true,
            lastPongAtMs = 10_000L,
            slotGeneration = 5L,
            probePingTimestampUs = 15_000_000L
        ) as ResumeProbeDecision.ProbeNow
        // An old heartbeat can arrive after the new foreground probe was armed.
        assertFalse(tracker.onPongReceived(echoedPingTimestampUs = 9_000_000L))
        assertFalse(tracker.onPongReceived(echoedPingTimestampUs = 0L))
        assertTrue("An old heartbeat must not clear the foreground probe", tracker.probeInFlight)
        assertTrue(tracker.onPongReceived(echoedPingTimestampUs = 15_000_000L))
        assertFalse(tracker.onProbeTimeout(probeId = p2.probeId, currentSlotGeneration = 5L))

        // Re-entering background cancels in-flight probe so delayed timer cannot fire in background
        tracker.onEnterBackground(nowMs = 20_000L)
        val p3 = tracker.onResume(
            nowMs = 25_000L,
            isConnected = true,
            lastPongAtMs = 20_000L,
            slotGeneration = 6L,
            probePingTimestampUs = 25_000_000L
        ) as ResumeProbeDecision.ProbeNow
        tracker.onEnterBackground(nowMs = 25_200L)
        assertFalse(tracker.probeInFlight)
        assertFalse(tracker.onProbeTimeout(probeId = p3.probeId, currentSlotGeneration = 6L))

        // Reset keeps probeId monotonic so pre-reset delayed runnables can never collide
        tracker.reset()
        val p4 = tracker.onResume(
            nowMs = 30_000L,
            isConnected = true,
            lastPongAtMs = 0L,
            slotGeneration = 6L,
            probePingTimestampUs = 30_000_000L
        ) as ResumeProbeDecision.ProbeNow
        assertTrue(p4.probeId > p3.probeId)
        assertFalse(tracker.onProbeTimeout(probeId = p3.probeId, currentSlotGeneration = 6L))
    }

    @Test
    fun resumeProbeTimeoutClearsStuckProbeInFlightWhenSlotGenerationSuperseded() {
        val tracker = BackgroundResumeProbeTracker()
        val biometric = BiometricAutoUnlockCoordinator()
        val hostKey = "ab".repeat(32)
        biometric.onLockEntered(hostKey)
        biometric.onVaultStateLoaded(hostKey)

        tracker.onEnterBackground(nowMs = 1_000L)
        val probe = tracker.onResume(
            nowMs = 6_000L,
            isConnected = true,
            lastPongAtMs = 1_000L,
            slotGeneration = 4L,
            probePingTimestampUs = 6_000_000L
        ) as ResumeProbeDecision.ProbeNow
        assertTrue(tracker.probeInFlight)

        // A wrong probeId with a newer generation must NOT disturb the active probe.
        assertFalse(tracker.onProbeTimeout(probeId = probe.probeId + 1L, currentSlotGeneration = 5L))
        assertTrue(tracker.probeInFlight)

        // Defense-in-depth: if the slot already moved to generation 5 (manual/roaming reconnect),
        // the superseded probe timeout must return false AND clear probeInFlight so auto-unlock
        // is never stalled waiting for a pong on the old generation.
        assertFalse(tracker.onProbeTimeout(probeId = probe.probeId, currentSlotGeneration = 5L))
        assertFalse(tracker.probeInFlight)
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            biometric.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = true,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = !tracker.probeInFlight,
                connectingOrInFlight = false
            )
        )
    }

    // -------------------------------------------------------------------------
    // RfbSocketLivenessTracker
    // -------------------------------------------------------------------------

    @Test
    fun rfbLivenessForcesFreshReconnectWhenBackgroundedWhilePausedEvenUnder15s() {
        val tracker = RfbSocketLivenessTracker()

        // 1. Fresh RFB socket connected and then paused after first unlock
        tracker.onRfbConnectedFresh()
        assertNull(tracker.rfbPausedAtMs)
        assertFalse(tracker.backgroundedWhilePaused)
        assertFalse(tracker.suspectStale)
        assertEquals(
            RfbUnlockStrategy.REUSE_EXISTING,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 10_000L)
        )

        tracker.onRfbPaused(nowMs = 10_000L)
        assertEquals(10_000L, tracker.rfbPausedAtMs)

        // Still fresh while in foreground under 15s
        assertEquals(
            RfbUnlockStrategy.REUSE_EXISTING,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 24_999L)
        )

        // 2. App enters background while RFB is paused -> silent TCP kill risk!
        tracker.onActivityStoppedWhileRfbOpen(rfbConnected = true, rfbPaused = true)
        assertTrue(tracker.backgroundedWhilePaused)
        assertTrue(tracker.suspectStale)
        assertEquals(1, tracker.lastBackgroundCount)

        // 3. Returning even 1 second later MUST force RECONNECT_FRESH instead of writing to dead socket
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 11_000L)
        )

        // 4. Fresh reconnect clears staleness cleanly
        tracker.onRfbConnectedFresh()
        assertNull(tracker.rfbPausedAtMs)
        assertFalse(tracker.backgroundedWhilePaused)
        assertFalse(tracker.suspectStale)
        assertEquals(
            RfbUnlockStrategy.REUSE_EXISTING,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 12_000L)
        )
    }

    @Test
    fun rfbLivenessEnforcesPausedAgeBoundaryDisconnectedGuardsAndReset() {
        val tracker = RfbSocketLivenessTracker()
        tracker.onRfbConnectedFresh()
        tracker.onRfbPaused(nowMs = 50_000L)

        // Exact 15,000ms paused age forces fresh reconnect even without backgrounding
        assertEquals(
            RfbUnlockStrategy.REUSE_EXISTING,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 64_999L)
        )
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 65_000L)
        )

        // Disconnected or hidden unlock UI always forces fresh reconnect
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = false, showRfbUnlockUi = true, nowMs = 51_000L)
        )
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = false, nowMs = 51_000L)
        )

        // Stopping when RFB is disconnected must NOT trip staleness or backgroundedWhilePaused
        tracker.onRfbConnectedFresh()
        tracker.onActivityStoppedWhileRfbOpen(rfbConnected = false, rfbPaused = true)
        tracker.onActivityStoppedWhileRfbOpen(rfbConnected = false, rfbPaused = false)
        assertFalse(tracker.backgroundedWhilePaused)
        assertFalse(tracker.suspectStale)
        assertEquals(0, tracker.lastBackgroundCount)

        // Stopping while live RFB lock screen is open (rfbConnected=true, rfbPaused=false) MUST mark
        // suspectStale -> RECONNECT_FRESH without flipping backgroundedWhilePaused
        tracker.onActivityStoppedWhileRfbOpen(rfbConnected = true, rfbPaused = false)
        assertFalse(tracker.backgroundedWhilePaused)
        assertTrue(tracker.suspectStale)
        assertEquals(1, tracker.lastBackgroundCount)
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 52_000L)
        )

        // Stopping while paused RFB is open sets BOTH backgroundedWhilePaused and suspectStale;
        // onRfbDisconnected resets all fields
        tracker.onRfbConnectedFresh()
        tracker.onActivityStoppedWhileRfbOpen(rfbConnected = true, rfbPaused = true)
        assertTrue(tracker.backgroundedWhilePaused)
        assertTrue(tracker.suspectStale)
        assertEquals(2, tracker.lastBackgroundCount)
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 53_000L)
        )
        tracker.onRfbDisconnected()
        assertNull(tracker.rfbPausedAtMs)
        assertFalse(tracker.backgroundedWhilePaused)
        assertFalse(tracker.suspectStale)
        assertEquals(0, tracker.lastBackgroundCount)

        tracker.onRfbConnectedFresh()
        tracker.markSuspectStale()
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            tracker.decideUnlockStrategy(rfbConnected = true, showRfbUnlockUi = true, nowMs = 70_000L)
        )
    }

    @Test
    fun rfbReuseTransparentFallbackTriggersWithinWindowAndConsumesOnce() {
        val tracker = RfbSocketLivenessTracker()

        // No active reuse attempt -> never fallback
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 1L, nowMs = 1_000L))
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 0L, nowMs = 0L))

        // Start reuse attempt on gen 7 at t=50_000ms
        tracker.onReuseUnlockStarted(gen = 7L, nowMs = 50_000L)

        // Wrong generation never triggers fallback
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 6L, nowMs = 50_500L))
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 8L, nowMs = 50_500L))

        // Within 5_000ms window (inclusive boundary) -> true
        assertTrue(tracker.shouldFallbackToFreshReconnect(gen = 7L, nowMs = 50_000L))
        assertTrue(tracker.shouldFallbackToFreshReconnect(gen = 7L, nowMs = 52_000L))
        assertTrue(tracker.shouldFallbackToFreshReconnect(gen = 7L, nowMs = 55_000L))

        // Past 5_000ms window -> false
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 7L, nowMs = 55_001L))

        // consumeFallbackToFreshReconnect fires once so onRfbError + onRfbDisconnected cannot double-retry
        assertTrue(tracker.consumeFallbackToFreshReconnect(gen = 7L, nowMs = 51_200L))
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 7L, nowMs = 51_250L))
        assertFalse(tracker.consumeFallbackToFreshReconnect(gen = 7L, nowMs = 51_250L))

        // Subsequent disconnect or fresh connect clears pending reuse attempt
        tracker.onReuseUnlockStarted(gen = 8L, nowMs = 60_000L)
        assertTrue(tracker.shouldFallbackToFreshReconnect(gen = 8L, nowMs = 60_500L))
        tracker.onRfbDisconnected()
        assertFalse(tracker.shouldFallbackToFreshReconnect(gen = 8L, nowMs = 60_600L))
    }

    // -------------------------------------------------------------------------
    // BiometricAutoUnlockCoordinator
    // -------------------------------------------------------------------------

    @Test
    fun biometricCoordinatorWaitsForVaultLoadBeforeDeclaringNoCredential() {
        val coordinator = BiometricAutoUnlockCoordinator()
        val hostKey = "ab".repeat(32)

        coordinator.onLockEntered(hostKey)
        assertTrue(coordinator.pendingAutoUnlockForLockEpoch)
        assertFalse(coordinator.attemptedInCurrentLockEpoch)
        assertNull(coordinator.vaultLoadedHostKey)

        // Async vault IO hasn't finished yet, so hasSavedCredential is still false -> MUST WAIT, not SKIP_NO_CREDENTIAL!
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = false,
                biometricAvailable = false,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )

        // Vault loaded for a DIFFERENT host must still WAIT_PRECONDITIONS
        coordinator.onVaultStateLoaded("cd".repeat(32))
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = false,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )

        // Once vault finishes loading for THIS hostKey:
        coordinator.onVaultStateLoaded(hostKey)
        assertEquals(hostKey, coordinator.vaultLoadedHostKey)

        // Without saved credential -> SKIP_NO_CREDENTIAL
        assertEquals(
            BiometricTriggerDecision.SKIP_NO_CREDENTIAL,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = false,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )

        // Without biometric capability -> SKIP_NO_CREDENTIAL
        assertEquals(
            BiometricTriggerDecision.SKIP_NO_CREDENTIAL,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = true,
                biometricAvailable = false,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )

        // With saved credential + biometric available -> TRIGGER_NOW
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = true,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )
    }

    @Test
    fun biometricCoordinatorWaitsForFocusResumeTransportAndIdleThenFiresExactlyOncePerEpoch() {
        val coordinator = BiometricAutoUnlockCoordinator()
        val hostKey = "lan:192.168.1.50"

        // Not locked -> SKIP_NOT_LOCKED
        assertEquals(
            BiometricTriggerDecision.SKIP_NOT_LOCKED,
            coordinator.evaluate(
                hostKey = hostKey,
                isLocked = false,
                hasSavedCredential = true,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )

        coordinator.onLockEntered(hostKey)
        coordinator.onVaultStateLoaded(hostKey)

        // Missing any single runtime precondition -> WAIT_PRECONDITIONS
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(hostKey, true, true, true, isResumed = false, hasWindowFocus = true, transportReady = true, connectingOrInFlight = false)
        )
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(hostKey, true, true, true, isResumed = true, hasWindowFocus = false, transportReady = true, connectingOrInFlight = false)
        )
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(hostKey, true, true, true, isResumed = true, hasWindowFocus = true, transportReady = false, connectingOrInFlight = false)
        )
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(hostKey, true, true, true, isResumed = true, hasWindowFocus = true, transportReady = true, connectingOrInFlight = true)
        )

        // All preconditions satisfied -> TRIGGER_NOW (pure until markTriggered)
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            coordinator.evaluate(hostKey, true, true, true, isResumed = true, hasWindowFocus = true, transportReady = true, connectingOrInFlight = false)
        )
        assertFalse(coordinator.attemptedInCurrentLockEpoch)

        // Caller commits trigger -> flips attemptedInCurrentLockEpoch = true
        coordinator.markTriggered()
        assertTrue(coordinator.attemptedInCurrentLockEpoch)
        assertFalse(coordinator.pendingAutoUnlockForLockEpoch)

        // Duplicate ScreenLockState(locked=true) via ensureLockEpoch must NOT re-arm same epoch
        coordinator.ensureLockEpoch(hostKey)
        assertEquals(
            BiometricTriggerDecision.SKIP_ALREADY_ATTEMPTED,
            coordinator.evaluate(hostKey, true, true, true, isResumed = true, hasWindowFocus = true, transportReady = true, connectingOrInFlight = false)
        )

        // Unlock clears epoch cleanly; subsequent lock starts a fresh epoch
        coordinator.onLockExited()
        assertFalse(coordinator.pendingAutoUnlockForLockEpoch)
        assertFalse(coordinator.attemptedInCurrentLockEpoch)
        assertEquals(
            BiometricTriggerDecision.SKIP_NOT_LOCKED,
            coordinator.evaluate(hostKey, isLocked = false, true, true, true, true, true, false)
        )

        coordinator.onLockEntered(hostKey)
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            coordinator.evaluate(hostKey, isLocked = true, true, true, true, true, true, false)
        )
    }

    @Test
    fun biometricCoordinatorSupportsTofuHostKeyMigrationAndInvalidateReset() {
        val coordinator = BiometricAutoUnlockCoordinator()
        val oldKey = "lan:192.168.1.50"
        val migratedFpKey = "ef".repeat(32)

        coordinator.onLockEntered(oldKey)
        coordinator.onVaultStateLoaded(oldKey)

        // TOFU upgrades hostKey to pinned fingerprint while still locked -> waits until new key loads
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(migratedFpKey, true, true, true, true, true, true, false)
        )
        coordinator.onVaultStateLoaded(migratedFpKey)
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            coordinator.evaluate(migratedFpKey, true, true, true, true, true, true, false)
        )

        coordinator.invalidateVaultState()
        assertNull(coordinator.vaultLoadedHostKey)
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            coordinator.evaluate(migratedFpKey, true, true, true, true, true, true, false)
        )

        coordinator.reset()
        assertNull(coordinator.vaultLoadedHostKey)
        assertFalse(coordinator.pendingAutoUnlockForLockEpoch)
        assertFalse(coordinator.attemptedInCurrentLockEpoch)
    }

    // -------------------------------------------------------------------------
    // End-to-End Post-Background Locked First-Unlock Recovery Sequence
    // -------------------------------------------------------------------------

    @Test
    fun postBackgroundLockedReturnRecoversHalfDeadQuicStaleRfbAndAsyncVaultCleanly() {
        val resumeProbe = BackgroundResumeProbeTracker()
        val rfbLiveness = RfbSocketLivenessTracker()
        val biometric = BiometricAutoUnlockCoordinator()
        val hostKey = "12".repeat(32)

        // 1. User previously unlocked Mac; RFB TCP :5900 entered paused hold at t=10s
        rfbLiveness.onRfbConnectedFresh()
        rfbLiveness.onRfbPaused(nowMs = 10_000L)

        // 2. User backgrounds Vela at t=20s (Android/ROM silently kills idle TCP :5900 + freezes QUIC)
        resumeProbe.onEnterBackground(nowMs = 20_000L)
        rfbLiveness.onActivityStoppedWhileRfbOpen(rfbConnected = true, rfbPaused = true)

        // 3. Mac locks while Vela is backgrounded; user returns at t=35s (bg=15s)
        val probeDecision = resumeProbe.onResume(
            nowMs = 35_000L,
            isConnected = true,
            lastPongAtMs = 19_000L,
            slotGeneration = 1L,
            probePingTimestampUs = 35_000_000L
        )
        assertTrue(probeDecision is ResumeProbeDecision.ProbeNow)
        val probe = probeDecision as ResumeProbeDecision.ProbeNow
        assertTrue(resumeProbe.probeInFlight)

        // ScreenLockState arrives before vault IO finishes and before window focus settles
        biometric.onLockEntered(hostKey)
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            biometric.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = false,
                biometricAvailable = false,
                isResumed = true,
                hasWindowFocus = false,
                transportReady = !resumeProbe.probeInFlight,
                connectingOrInFlight = false
            )
        )

        // Vault IO completes + window gains focus, but QUIC probe is still in flight -> still WAIT!
        biometric.onVaultStateLoaded(hostKey)
        assertEquals(
            BiometricTriggerDecision.WAIT_PRECONDITIONS,
            biometric.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = true,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = !resumeProbe.probeInFlight,
                connectingOrInFlight = false
            )
        )

        // 4. Half-dead QUIC probe times out after 1.8s -> immediate reconnect instead of 20s stall
        assertTrue(resumeProbe.onProbeTimeout(probeId = probe.probeId, currentSlotGeneration = 1L))
        assertFalse(resumeProbe.probeInFlight)

        // 5. Fresh QUIC gen=2 reconnects and becomes ready -> biometric auto-unlock fires ONCE cleanly!
        assertEquals(
            BiometricTriggerDecision.TRIGGER_NOW,
            biometric.evaluate(
                hostKey = hostKey,
                isLocked = true,
                hasSavedCredential = true,
                biometricAvailable = true,
                isResumed = true,
                hasWindowFocus = true,
                transportReady = true,
                connectingOrInFlight = false
            )
        )
        biometric.markTriggered()

        // 6. Fingerprint succeeds: stale paused RFB socket is rejected -> fresh RFB reconnect succeeds on 1st try!
        assertEquals(
            RfbUnlockStrategy.RECONNECT_FRESH,
            rfbLiveness.decideUnlockStrategy(
                rfbConnected = true,
                showRfbUnlockUi = true,
                nowMs = 37_500L
            )
        )
        rfbLiveness.onRfbConnectedFresh()
        biometric.onLockExited()
        assertFalse(rfbLiveness.suspectStale)
        assertFalse(biometric.pendingAutoUnlockForLockEpoch)
    }
}
