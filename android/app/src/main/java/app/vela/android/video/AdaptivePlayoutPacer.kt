package app.vela.android.video

import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.roundToInt

/**
 * Zero-allocation, zero-tax-on-LAN adaptive playout jitter smoother for `MediaCodec.releaseOutputBuffer(index, tsNs)`.
 *
 * - Clean LAN / USB (`peakJitter < 4ms`): returns `null` so frames render immediately with `0.0ms` added latency.
 * - Jittery 5G / cross-continental WAN (`peakJitter >= 4ms`): uses wall-clock exponential half-life decay
 *   (~250ms, FPS-independent) and dynamic `delta_pts` stream cadence estimation (`[15, 120]` fps) so 30fps
 *   streams never use frozen 120Hz spacing and jitter decays cleanly in ~150-300ms instead of sticking.
 */
internal class AdaptivePlayoutPacer(initialFps: Int = 60) {
    companion object {
        const val JITTER_ACTIVATION_THRESHOLD_NS = 4_000_000L // 4ms
        const val MAX_PLAYOUT_DELAY_NS = 32_000_000L          // 32ms
        const val MAX_SCHEDULE_AHEAD_NS = 45_000_000L         // 45ms
        const val MAX_LATE_ANCHOR_NUDGE_NS = 1_500_000L       // 1.5ms max upward nudge per late frame
        const val IDLE_RESET_GAP_NS = 250_000_000L            // 250ms
        const val JITTER_HALF_LIFE_NS = 250_000_000.0         // 250ms wall-clock half-life
        const val MIN_CADENCE_FPS = 15
        const val MAX_CADENCE_FPS = 120
        private const val MIN_CADENCE_INTERVAL_NS = 1_000_000_000.0 / MAX_CADENCE_FPS
        private const val MAX_CADENCE_INTERVAL_NS = 1_000_000_000.0 / MIN_CADENCE_FPS
        private const val MIN_VALID_PTS_DELTA_NS = 4_000_000L // 4ms (~250fps upper sanity bound)
        private val LN_2 = ln(2.0)
    }

    @Volatile
    var ultraLowLatencyMode: Boolean = false

    private val defaultFps: Int = initialFps.coerceIn(MIN_CADENCE_FPS, MAX_CADENCE_FPS)
    private var hasLast = false
    private var lastArrivalNs = 0L
    private var lastPtsUs = 0L
    private var peakJitterNs = 0.0
    private var anchorArrivalNs = 0L
    private var anchorPtsUs = 0L
    private var lastScheduledRenderNs = 0L
    private var hasEstimatedCadence = false
    private var estimatedFrameIntervalNs = 1_000_000_000.0 / defaultFps.toDouble()

    fun reset() {
        hasLast = false
        lastArrivalNs = 0L
        lastPtsUs = 0L
        peakJitterNs = 0.0
        anchorArrivalNs = 0L
        anchorPtsUs = 0L
        lastScheduledRenderNs = 0L
        hasEstimatedCadence = false
        estimatedFrameIntervalNs = 1_000_000_000.0 / defaultFps.toDouble()
    }

    fun peakJitterMs(): Double = peakJitterNs / 1_000_000.0

    fun estimatedCadenceFps(): Int {
        if (estimatedFrameIntervalNs <= 0.0) return defaultFps
        return (1_000_000_000.0 / estimatedFrameIntervalNs)
            .roundToInt()
            .coerceIn(MIN_CADENCE_FPS, MAX_CADENCE_FPS)
    }

    /**
     * Returns `true` when decoded output backlog exceeds 2 frames AND the oldest frame's age
     * exceeds the adaptive playout budget, allowing late display bursts to catch up cleanly
     * without ever dropping reference input frames.
     */
    fun shouldDropStaleDecodedFrame(backlogFrames: Int, frameAgeMs: Int): Boolean {
        if (backlogFrames <= 2) return false
        val playoutDelayMs = ((peakJitterNs * 1.15) / 1_000_000.0).toInt().coerceIn(0, 65)
        val frameIntervalMs = (estimatedFrameIntervalNs / 1_000_000.0).roundToInt().coerceIn(8, 67)
        val targetBudgetMs = maxOf(25, minOf(95, playoutDelayMs + frameIntervalMs))
        return frameAgeMs > targetBudgetMs
    }

    fun computeRenderTimestampNs(
        nowNs: Long,
        ptsUs: Long,
        fallbackFps: Int,
        arrivalNs: Long = nowNs
    ): Long? {
        val clampedFallback = fallbackFps.coerceIn(MIN_CADENCE_FPS, MAX_CADENCE_FPS)
        val fallbackIntervalNs = 1_000_000_000L / clampedFallback.toLong()
        return computeRenderTimestampNs(nowNs, ptsUs, fallbackIntervalNs, arrivalNs)
    }

    fun computeRenderTimestampNs(
        nowNs: Long,
        ptsUs: Long,
        targetFrameIntervalNs: Long,
        arrivalNs: Long = nowNs
    ): Long? {
        if (ultraLowLatencyMode) {
            return null
        }
        val dtPtsNs = if (hasLast) (ptsUs - lastPtsUs) * 1_000L else 0L
        val dtArrivalNs = if (hasLast) arrivalNs - lastArrivalNs else 0L
        if (!hasLast || dtArrivalNs < 0L || dtArrivalNs > IDLE_RESET_GAP_NS || dtPtsNs <= 0L || dtPtsNs > IDLE_RESET_GAP_NS) {
            if (hasLast && dtArrivalNs > 0L) {
                val idleDecay = exp(-LN_2 * (dtArrivalNs.toDouble() / JITTER_HALF_LIFE_NS))
                peakJitterNs *= idleDecay
            } else if (!hasLast) {
                peakJitterNs = 0.0
            } else {
                peakJitterNs *= 0.5
            }
            hasLast = true
            anchorArrivalNs = nowNs
            anchorPtsUs = ptsUs
            lastScheduledRenderNs = 0L
            lastArrivalNs = arrivalNs
            lastPtsUs = ptsUs
            return null
        }

        // Track actual stream cadence dynamically from `delta_pts` so 30fps streams do not inherit
        // frozen 120Hz spacing during 5G bursts.
        if (dtPtsNs >= MIN_VALID_PTS_DELTA_NS) {
            val clampedPtsInterval = dtPtsNs.toDouble().coerceIn(MIN_CADENCE_INTERVAL_NS, MAX_CADENCE_INTERVAL_NS)
            estimatedFrameIntervalNs = if (!hasEstimatedCadence) {
                hasEstimatedCadence = true
                clampedPtsInterval
            } else {
                estimatedFrameIntervalNs * 0.75 + clampedPtsInterval * 0.25
            }
        }

        // Wall-clock exponential decay (~250ms half-life) independent of 30/60/120fps frame rate.
        val decay = exp(-LN_2 * (dtArrivalNs.toDouble() / JITTER_HALF_LIFE_NS))
        val excessNs = maxOf(0L, dtArrivalNs - dtPtsNs)
        peakJitterNs = maxOf(excessNs.toDouble(), peakJitterNs * decay)
            .coerceAtMost(MAX_PLAYOUT_DELAY_NS.toDouble())
        lastArrivalNs = arrivalNs
        lastPtsUs = ptsUs

        // Zero-tax LAN invariant: clean low-jitter paths render immediately with 0ms added delay.
        if (peakJitterNs < JITTER_ACTIVATION_THRESHOLD_NS) {
            lastScheduledRenderNs = nowNs
            return null
        }

        val playoutDelayNs = (peakJitterNs * 1.15).toLong().coerceIn(0L, MAX_PLAYOUT_DELAY_NS)
        val ptsOffsetNs = (ptsUs - anchorPtsUs) * 1_000L
        // True min-transit anchor tracking (1:1 parity with core/vela-transport/src/playout_pacer.rs):
        // pull `anchorArrivalNs` down immediately whenever an on-time/early frame proves a lower
        // transit baseline, preventing a single late spike from permanently ratcheting playout delay.
        val minTransitAnchorNs = nowNs - ptsOffsetNs
        if (minTransitAnchorNs < anchorArrivalNs) {
            anchorArrivalNs = minTransitAnchorNs
        }
        var ptsTargetNs = anchorArrivalNs + ptsOffsetNs + playoutDelayNs
        if (ptsTargetNs < nowNs) {
            // Render late frame immediately while nudging `anchorArrivalNs` up by at most 1.5ms
            // (absorbing gradual clock skew without snapping the baseline up by +32..45ms on one stall).
            val lateByNs = nowNs - ptsTargetNs
            anchorArrivalNs += minOf(lateByNs, MAX_LATE_ANCHOR_NUDGE_NS)
            ptsTargetNs = nowNs
        }
        val effectiveIntervalNs = if (hasEstimatedCadence) {
            estimatedFrameIntervalNs.toLong()
        } else {
            targetFrameIntervalNs.coerceIn(MIN_CADENCE_INTERVAL_NS.toLong(), MAX_CADENCE_INTERVAL_NS.toLong())
        }
        val minIntervalNs = (effectiveIntervalNs * 85L) / 100L
        val minSpacedNs = if (lastScheduledRenderNs > 0L) lastScheduledRenderNs + minIntervalNs else nowNs
        val scheduledNs = maxOf(nowNs, maxOf(ptsTargetNs, minSpacedNs))
            .coerceAtMost(nowNs + MAX_SCHEDULE_AHEAD_NS)
        lastScheduledRenderNs = scheduledNs
        return scheduledNs
    }
}
