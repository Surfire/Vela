package app.vela.android.video

/**
 * Zero-allocation, zero-tax-on-LAN adaptive playout jitter smoother for `MediaCodec.releaseOutputBuffer(index, tsNs)`.
 *
 * - Clean LAN / USB (`peakJitter < 4ms`): returns `null` so frames render immediately with `0.0ms` added latency.
 * - Jittery 5G / cross-continental WAN (`peakJitter >= 4ms`): schedules bunched burst arrivals smoothly across
 *   VSync slots (`<= 65ms` target delay, `<= 80ms` schedule lookahead, `>= 0.85 * frameInterval` spacing) so
 *   4 frames arriving within `2ms` after a `50ms` radio stall do not collapse into 1 rendered frame.
 */
internal class AdaptivePlayoutPacer {
    companion object {
        const val JITTER_ACTIVATION_THRESHOLD_NS = 4_000_000L // 4ms
        const val MAX_PLAYOUT_DELAY_NS = 32_000_000L          // 32ms
        const val MAX_SCHEDULE_AHEAD_NS = 45_000_000L         // 45ms
        const val IDLE_RESET_GAP_NS = 250_000_000L            // 250ms
        const val JITTER_DECAY = 0.96
    }

    @Volatile
    var ultraLowLatencyMode: Boolean = false

    private var hasLast = false
    private var lastArrivalNs = 0L
    private var lastPtsUs = 0L
    private var peakJitterNs = 0.0
    private var anchorArrivalNs = 0L
    private var anchorPtsUs = 0L
    private var lastScheduledRenderNs = 0L

    fun reset() {
        hasLast = false
        lastArrivalNs = 0L
        lastPtsUs = 0L
        peakJitterNs = 0.0
        anchorArrivalNs = 0L
        anchorPtsUs = 0L
        lastScheduledRenderNs = 0L
    }

    fun computeRenderTimestampNs(nowNs: Long, ptsUs: Long, targetFrameIntervalNs: Long): Long? {
        if (ultraLowLatencyMode) {
            return null
        }
        val dtPtsNs = if (hasLast) (ptsUs - lastPtsUs) * 1_000L else 0L
        val dtArrivalNs = if (hasLast) nowNs - lastArrivalNs else 0L
        if (!hasLast || dtArrivalNs > IDLE_RESET_GAP_NS || dtPtsNs <= 0L || dtPtsNs > IDLE_RESET_GAP_NS) {
            hasLast = true
            anchorArrivalNs = nowNs
            anchorPtsUs = ptsUs
            lastScheduledRenderNs = 0L
            peakJitterNs *= 0.5
            lastArrivalNs = nowNs
            lastPtsUs = ptsUs
            return null
        }

        val excessNs = maxOf(0L, dtArrivalNs - dtPtsNs)
        peakJitterNs = maxOf(excessNs.toDouble(), peakJitterNs * JITTER_DECAY)
            .coerceAtMost(MAX_PLAYOUT_DELAY_NS.toDouble())
        lastArrivalNs = nowNs
        lastPtsUs = ptsUs

        // Zero-tax LAN invariant: clean low-jitter paths render immediately with 0ms added delay.
        if (peakJitterNs < JITTER_ACTIVATION_THRESHOLD_NS) {
            lastScheduledRenderNs = nowNs
            return null
        }

        val playoutDelayNs = (peakJitterNs * 1.15).toLong().coerceIn(0L, MAX_PLAYOUT_DELAY_NS)
        val ptsOffsetNs = (ptsUs - anchorPtsUs) * 1_000L
        var ptsTargetNs = anchorArrivalNs + ptsOffsetNs + playoutDelayNs
        if (ptsTargetNs < nowNs) {
            // Re-anchor cleanly when a late burst arrives past its prior target so drift never accumulates.
            anchorArrivalNs = nowNs - ptsOffsetNs - playoutDelayNs
            ptsTargetNs = nowNs
        }
        val minIntervalNs = (targetFrameIntervalNs * 85L) / 100L
        val minSpacedNs = if (lastScheduledRenderNs > 0L) lastScheduledRenderNs + minIntervalNs else nowNs
        val scheduledNs = maxOf(nowNs, maxOf(ptsTargetNs, minSpacedNs))
            .coerceAtMost(nowNs + MAX_SCHEDULE_AHEAD_NS)
        lastScheduledRenderNs = scheduledNs
        return scheduledNs
    }
}
