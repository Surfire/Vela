package app.vela.android.session

/**
 * Pure Kotlin, zero-Android-dependency state machines for post-background session recovery
 * and first-attempt biometric lock-screen unlock reliability.
 *
 * Three orthogonal, single-responsibility trackers:
 * 1. [BackgroundResumeProbeTracker]: detects half-dead QUIC sockets immediately on `onResume()`
 *    via a short generation-fenced ping/pong probe instead of waiting for the 20s idle timeout.
 * 2. [RfbSocketLivenessTracker]: prevents writing biometric credentials into a stale paused
 *    Apple Screen Sharing RFB (`:5900`) TCP socket killed silently during Android backgrounding,
 *    and coordinates a transparent fast-failure fresh reconnect fallback.
 * 3. [BiometricAutoUnlockCoordinator]: eliminates async credential-vault IO, window-focus,
 *    and post-resume QUIC probe races so auto-unlock fires cleanly once the exact moment all
 *    preconditions become true.
 */

sealed interface ResumeProbeDecision {
    data object NotConnected : ResumeProbeDecision
    data object HealthyNoProbe : ResumeProbeDecision
    data class ProbeNow(
        val probeId: Long,
        val timeoutMs: Long = BackgroundResumeProbeTracker.DEFAULT_PROBE_TIMEOUT_MS
    ) : ResumeProbeDecision
}

class BackgroundResumeProbeTracker(
    private val minBackgroundDurationMs: Long = DEFAULT_MIN_BACKGROUND_DURATION_MS,
    private val stalePongAgeMs: Long = DEFAULT_STALE_PONG_AGE_MS,
    private val probeTimeoutMs: Long = DEFAULT_PROBE_TIMEOUT_MS
) {
    private var nextProbeId: Long = 0L
    private var expectedPongTimestampUs: Long = 0L

    var backgroundedAtMs: Long? = null
        private set

    var probeInFlight: Boolean = false
        private set

    var probeSentAtMs: Long = 0L
        private set

    var probeGeneration: Long = 0L
        private set

    var activeProbeId: Long = 0L
        private set

    @Synchronized
    fun onEnterBackground(nowMs: Long) {
        backgroundedAtMs = nowMs
        // Cancel any in-flight foreground probe so a delayed timeout cannot reconnect in background.
        probeInFlight = false
        probeSentAtMs = 0L
        probeGeneration = 0L
    }

    @Synchronized
    fun onResume(
        nowMs: Long,
        isConnected: Boolean,
        lastPongAtMs: Long,
        slotGeneration: Long,
        probePingTimestampUs: Long
    ): ResumeProbeDecision {
        val bgAt = backgroundedAtMs
        backgroundedAtMs = null

        if (!isConnected) {
            probeInFlight = false
            probeSentAtMs = 0L
            probeGeneration = 0L
            return ResumeProbeDecision.NotConnected
        }

        val backgroundDurationMs = if (bgAt != null) {
            (nowMs - bgAt).coerceAtLeast(0L)
        } else {
            0L
        }
        val pongMissingOrStale = lastPongAtMs <= 0L ||
            (nowMs - lastPongAtMs).coerceAtLeast(0L) >= stalePongAgeMs

        if (backgroundDurationMs >= minBackgroundDurationMs || pongMissingOrStale) {
            val probeId = ++nextProbeId
            activeProbeId = probeId
            probeInFlight = true
            probeSentAtMs = nowMs
            probeGeneration = slotGeneration
            expectedPongTimestampUs = probePingTimestampUs
            return ResumeProbeDecision.ProbeNow(
                probeId = probeId,
                timeoutMs = probeTimeoutMs
            )
        }

        probeInFlight = false
        probeSentAtMs = 0L
        probeGeneration = 0L
        return ResumeProbeDecision.HealthyNoProbe
    }

    @Synchronized
    fun onPongReceived(echoedPingTimestampUs: Long): Boolean {
        if (!probeInFlight || echoedPingTimestampUs <= 0L || echoedPingTimestampUs != expectedPongTimestampUs) {
            return false
        }
        probeInFlight = false
        return true
    }

    @Synchronized
    fun onProbeTimeout(probeId: Long, currentSlotGeneration: Long): Boolean {
        if (!probeInFlight || probeId <= 0L || probeId != activeProbeId) {
            return false
        }
        if (currentSlotGeneration != probeGeneration) {
            probeInFlight = false
            return false
        }
        probeInFlight = false
        return true
    }

    @Synchronized
    fun reset() {
        backgroundedAtMs = null
        probeInFlight = false
        probeSentAtMs = 0L
        probeGeneration = 0L
        // Keep nextProbeId monotonic across resets so stale delayed runnables can never collide.
        activeProbeId = 0L
    }

    companion object {
        const val DEFAULT_MIN_BACKGROUND_DURATION_MS: Long = 1_000L
        const val DEFAULT_STALE_PONG_AGE_MS: Long = 4_000L
        const val DEFAULT_PROBE_TIMEOUT_MS: Long = 1_200L
    }
}

enum class RfbUnlockStrategy {
    REUSE_EXISTING,
    RECONNECT_FRESH
}

class RfbSocketLivenessTracker {
    var rfbPausedAtMs: Long? = null
        private set

    var backgroundedWhilePaused: Boolean = false
        private set

    var suspectStale: Boolean = false
        private set

    var lastBackgroundCount: Int = 0
        private set

    private var hasActiveReuseAttempt: Boolean = false
    private var reuseUnlockGeneration: Long = 0L
    private var reuseUnlockStartedAtMs: Long = 0L

    @Synchronized
    fun onRfbConnectedFresh() {
        rfbPausedAtMs = null
        backgroundedWhilePaused = false
        suspectStale = false
        clearReuseUnlockAttemptLocked()
    }

    @Synchronized
    fun onRfbPaused(nowMs: Long) {
        rfbPausedAtMs = nowMs
        clearReuseUnlockAttemptLocked()
    }

    @Synchronized
    fun onActivityStoppedWhileRfbOpen(rfbConnected: Boolean, rfbPaused: Boolean) {
        if (!rfbConnected) return
        suspectStale = true
        lastBackgroundCount += 1
        if (rfbPaused) {
            backgroundedWhilePaused = true
        }
    }

    @Synchronized
    fun markSuspectStale() {
        suspectStale = true
    }

    @Synchronized
    fun onRfbDisconnected() {
        rfbPausedAtMs = null
        backgroundedWhilePaused = false
        suspectStale = false
        lastBackgroundCount = 0
        clearReuseUnlockAttemptLocked()
    }

    @Synchronized
    fun decideUnlockStrategy(
        rfbConnected: Boolean,
        showRfbUnlockUi: Boolean,
        nowMs: Long,
        maxSafePausedAgeMs: Long = DEFAULT_MAX_SAFE_PAUSED_AGE_MS
    ): RfbUnlockStrategy {
        if (!rfbConnected || !showRfbUnlockUi || suspectStale || backgroundedWhilePaused) {
            return RfbUnlockStrategy.RECONNECT_FRESH
        }
        val pausedAt = rfbPausedAtMs
        if (pausedAt != null) {
            val pausedAgeMs = (nowMs - pausedAt).coerceAtLeast(0L)
            if (pausedAgeMs >= maxSafePausedAgeMs) {
                return RfbUnlockStrategy.RECONNECT_FRESH
            }
        }
        return RfbUnlockStrategy.REUSE_EXISTING
    }

    @Synchronized
    fun onReuseUnlockStarted(gen: Long, nowMs: Long) {
        if (gen <= 0L) {
            clearReuseUnlockAttemptLocked()
            return
        }
        hasActiveReuseAttempt = true
        reuseUnlockGeneration = gen
        reuseUnlockStartedAtMs = nowMs
    }

    @Synchronized
    fun shouldFallbackToFreshReconnect(
        gen: Long,
        nowMs: Long,
        windowMs: Long = DEFAULT_REUSE_FALLBACK_WINDOW_MS
    ): Boolean {
        if (!hasActiveReuseAttempt || gen <= 0L || gen != reuseUnlockGeneration) {
            return false
        }
        val elapsedMs = nowMs - reuseUnlockStartedAtMs
        return elapsedMs in 0L..windowMs
    }

    /**
     * Atomically checks [shouldFallbackToFreshReconnect] and consumes the single-shot fallback
     * so back-to-back `onRfbError` + `onRfbDisconnected` callbacks for the same [gen] can never
     * spawn duplicate reconnect attempts.
     */
    @Synchronized
    fun consumeFallbackToFreshReconnect(
        gen: Long,
        nowMs: Long,
        windowMs: Long = DEFAULT_REUSE_FALLBACK_WINDOW_MS
    ): Boolean {
        if (!shouldFallbackToFreshReconnect(gen = gen, nowMs = nowMs, windowMs = windowMs)) {
            return false
        }
        clearReuseUnlockAttemptLocked()
        return true
    }

    @Synchronized
    fun clearReuseUnlockAttempt() {
        clearReuseUnlockAttemptLocked()
    }

    private fun clearReuseUnlockAttemptLocked() {
        hasActiveReuseAttempt = false
        reuseUnlockGeneration = 0L
        reuseUnlockStartedAtMs = 0L
    }

    companion object {
        const val DEFAULT_MAX_SAFE_PAUSED_AGE_MS: Long = 15_000L
        const val DEFAULT_REUSE_FALLBACK_WINDOW_MS: Long = 5_000L
    }
}

enum class BiometricTriggerDecision {
    SKIP_NOT_LOCKED,
    SKIP_ALREADY_ATTEMPTED,
    SKIP_NO_CREDENTIAL,
    WAIT_PRECONDITIONS,
    TRIGGER_NOW
}

class BiometricAutoUnlockCoordinator {
    var pendingAutoUnlockForLockEpoch: Boolean = false
        private set

    var attemptedInCurrentLockEpoch: Boolean = false
        private set

    var vaultLoadedHostKey: String? = null
        private set

    var activeLockHostKey: String? = null
        private set

    @Synchronized
    fun onLockEntered(hostKey: String) {
        activeLockHostKey = hostKey
        attemptedInCurrentLockEpoch = false
        pendingAutoUnlockForLockEpoch = true
    }

    /**
     * Idempotent helper for duplicate `ScreenLockState(locked=true)` packets: starts a fresh
     * lock epoch only when not already tracking an active lock epoch for [hostKey].
     */
    @Synchronized
    fun ensureLockEpoch(hostKey: String) {
        if (activeLockHostKey != hostKey || (!pendingAutoUnlockForLockEpoch && !attemptedInCurrentLockEpoch)) {
            onLockEntered(hostKey)
        }
    }

    @Synchronized
    fun onLockExited() {
        activeLockHostKey = null
        attemptedInCurrentLockEpoch = false
        pendingAutoUnlockForLockEpoch = false
    }

    @Synchronized
    fun onVaultStateLoaded(hostKey: String) {
        vaultLoadedHostKey = hostKey
    }

    @Synchronized
    fun invalidateVaultState() {
        vaultLoadedHostKey = null
    }

    @Synchronized
    fun evaluate(
        hostKey: String,
        isLocked: Boolean,
        hasSavedCredential: Boolean,
        biometricAvailable: Boolean,
        isResumed: Boolean,
        hasWindowFocus: Boolean,
        transportReady: Boolean,
        connectingOrInFlight: Boolean
    ): BiometricTriggerDecision {
        if (!isLocked) {
            return BiometricTriggerDecision.SKIP_NOT_LOCKED
        }
        if (attemptedInCurrentLockEpoch && (activeLockHostKey == null || activeLockHostKey == hostKey)) {
            return BiometricTriggerDecision.SKIP_ALREADY_ATTEMPTED
        }
        if (!pendingAutoUnlockForLockEpoch) {
            return BiometricTriggerDecision.SKIP_NOT_LOCKED
        }
        // Vault state MUST finish loading for this exact hostKey before we can ever conclude
        // SKIP_NO_CREDENTIAL or TRIGGER_NOW (eliminates ScreenLockState vs IO vault race).
        if (hostKey.isBlank() || vaultLoadedHostKey != hostKey) {
            return BiometricTriggerDecision.WAIT_PRECONDITIONS
        }
        if (!hasSavedCredential || !biometricAvailable) {
            return BiometricTriggerDecision.SKIP_NO_CREDENTIAL
        }
        if (!isResumed || !hasWindowFocus || !transportReady || connectingOrInFlight) {
            return BiometricTriggerDecision.WAIT_PRECONDITIONS
        }
        return BiometricTriggerDecision.TRIGGER_NOW
    }

    @Synchronized
    fun markTriggered() {
        attemptedInCurrentLockEpoch = true
        pendingAutoUnlockForLockEpoch = false
    }

    @Synchronized
    fun reset() {
        activeLockHostKey = null
        attemptedInCurrentLockEpoch = false
        pendingAutoUnlockForLockEpoch = false
        vaultLoadedHostKey = null
    }
}
