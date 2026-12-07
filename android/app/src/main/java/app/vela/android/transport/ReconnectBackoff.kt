package app.vela.android.transport

/**
 * Pure Kotlin bounded exponential-backoff state machine for QUIC session auto-reconnect.
 */
class ReconnectBackoff(
    private val delaysMs: List<Long> = DEFAULT_DELAYS_MS
) {
    val maxAttempts: Int
        get() = delaysMs.size

    @Volatile
    var attemptCount: Int = 0
        private set

    @Volatile
    var isCancelled: Boolean = false
        private set

    @Synchronized
    fun nextDelayMs(): Long? {
        if (isCancelled) return null
        if (attemptCount >= delaysMs.size) return null
        val delay = delaysMs[attemptCount]
        attemptCount++
        return delay
    }

    @Synchronized
    fun reset() {
        attemptCount = 0
        isCancelled = false
    }

    @Synchronized
    fun cancel() {
        isCancelled = true
    }

    companion object {
        val DEFAULT_DELAYS_MS: List<Long> = listOf(1000L, 2000L, 4000L, 8000L, 12000L)
    }
}
