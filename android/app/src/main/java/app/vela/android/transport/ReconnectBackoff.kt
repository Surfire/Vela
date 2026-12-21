package app.vela.android.transport

import kotlin.math.roundToLong

/**
 * Pure Kotlin bounded exponential-backoff state machine for QUIC session auto-reconnect.
 * Supports optional bounded jitter (for anti-thundering-herd reconnection), fast session-handoff
 * schedules (e.g. Windows Winlogon <-> Interactive user session handoff), and network-triggered
 * roaming recovery via [onNetworkAvailable] even after prior retry exhaustion.
 */
class ReconnectBackoff(
    private val delaysMs: List<Long> = DEFAULT_DELAYS_MS,
    private val jitterFraction: Double = 0.0,
    private val randomUnit: () -> Double = { Math.random() }
) {
    enum class ReconnectMode {
        STANDARD,
        SESSION_HANDOFF
    }

    private var activeDelaysMs: List<Long> = delaysMs

    @Volatile
    var mode: ReconnectMode = ReconnectMode.STANDARD
        private set

    val maxAttempts: Int
        get() = activeDelaysMs.size

    @Volatile
    var attemptCount: Int = 0
        private set

    @Volatile
    var isCancelled: Boolean = false
        private set

    @Synchronized
    fun nextDelayMs(): Long? {
        if (isCancelled) return null
        if (attemptCount >= activeDelaysMs.size) return null
        val baseDelay = activeDelaysMs[attemptCount]
        attemptCount++
        val fraction = jitterFraction.coerceIn(0.0, 0.5)
        if (fraction <= 0.0) return baseDelay
        // Symmetric jitter in [1 - fraction, 1 + fraction], clamped >= 100ms
        val unit = randomUnit().coerceIn(0.0, 1.0)
        val factor = 1.0 + ((unit * 2.0) - 1.0) * fraction
        return (baseDelay * factor).roundToLong().coerceAtLeast(100L)
    }

    /**
     * Called when Android ConnectivityManager reports a fresh/recovered network interface
     * (e.g. Wi-Fi <-> 5G switch). Re-arms retries even if previous attempts were exhausted,
     * unless the user explicitly cancelled/disconnected.
     */
    @Synchronized
    fun onNetworkAvailable(): Boolean {
        if (isCancelled) return false
        attemptCount = 0
        return true
    }

    @Synchronized
    fun resetForMode(newMode: ReconnectMode) {
        mode = newMode
        activeDelaysMs = when (newMode) {
            ReconnectMode.SESSION_HANDOFF -> SESSION_HANDOFF_DELAYS_MS
            ReconnectMode.STANDARD -> delaysMs
        }
        attemptCount = 0
        isCancelled = false
    }

    @Synchronized
    fun reset() {
        mode = ReconnectMode.STANDARD
        activeDelaysMs = delaysMs
        attemptCount = 0
        isCancelled = false
    }

    @Synchronized
    fun cancel() {
        isCancelled = true
    }

    companion object {
        val DEFAULT_DELAYS_MS: List<Long> = listOf(1000L, 2000L, 4000L, 8000L, 12000L)
        val SESSION_HANDOFF_DELAYS_MS: List<Long> = listOf(200L, 450L, 900L, 1800L, 3500L, 6000L)
        const val DEFAULT_JITTER_FRACTION: Double = 0.2

        fun forSessionHandoff(
            jitterFraction: Double = 0.0,
            randomUnit: () -> Double = { Math.random() }
        ): ReconnectBackoff = ReconnectBackoff(
            delaysMs = SESSION_HANDOFF_DELAYS_MS,
            jitterFraction = jitterFraction,
            randomUnit = randomUnit
        ).apply {
            resetForMode(ReconnectMode.SESSION_HANDOFF)
        }
    }
}
