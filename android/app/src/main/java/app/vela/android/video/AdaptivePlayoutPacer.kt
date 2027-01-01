package app.vela.android.video

import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/**
 * Zero-allocation, zero-tax-on-LAN adaptive playout jitter smoother for `MediaCodec.releaseOutputBuffer(index, tsNs)`.
 *
 * Strictly aligned 1:1 with `core/vela-transport/src/playout_pacer.rs` (locked via shared
 * `core/vela-transport/tests/playout_pacer_contract_vectors.json` across Rust, Swift FFI, and Kotlin):
 * - Clean LAN / USB (`peakJitter < 4ms`): returns `null` so frames render immediately with `0.0ms` added latency.
 * - Jittery 5G / cross-continental WAN (`peakJitter >= 4ms`): uses wall-clock exponential half-life decay
 *   (250ms, FPS-independent), 5-sample median + EWMA dynamic `delta_pts` stream cadence (`[15, 120]` fps),
 *   true min-transit anchor pull-down, and bounded `<= 1.5ms` late-frame nudge.
 * - Gamepad `ultraLowLatencyMode`: `0.0ms` bypass on clean LAN/USB, tightly bounded `20ms` delay / `24ms`
 *   schedule-ahead cushion on genuinely jittery WAN/5G links.
 */
internal class AdaptivePlayoutPacer(initialFps: Int = 60) {
    companion object {
        const val JITTER_ACTIVATION_THRESHOLD_NS = 4_000_000L  // 4ms
        const val MAX_PLAYOUT_DELAY_NS = 65_000_000L           // 65ms
        const val MAX_SCHEDULE_AHEAD_NS = 80_000_000L          // 80ms
        const val ULL_MAX_PLAYOUT_DELAY_NS = 20_000_000L       // 20ms
        const val ULL_MAX_SCHEDULE_AHEAD_NS = 24_000_000L      // 24ms
        const val MAX_LATE_ANCHOR_NUDGE_NS = 1_500_000L        // 1.5ms max upward nudge per late frame
        const val IDLE_RESET_GAP_NS = 250_000_000L             // 250ms
        const val INTERACTIVE_INPUT_WINDOW_NS = 5_000_000_000L // 5s
        const val INTERACTIVE_MAX_JITTER_NS = 20_000_000.0     // 20ms
        const val JITTER_HALF_LIFE_NS = 250_000_000.0          // 250ms wall-clock half-life
        const val MIN_CADENCE_FPS = 15
        const val MAX_CADENCE_FPS = 120
        private const val CADENCE_MIN_SAMPLE_NS = 6_000_000L   // ~166fps upper sanity bound
        private const val CADENCE_MAX_SAMPLE_NS = 100_000_000L // ~10fps lower sanity bound
        private const val CADENCE_MIN_INTERVAL_NS = 1_000_000_000.0 / MAX_CADENCE_FPS
        private const val CADENCE_MAX_INTERVAL_NS = 1_000_000_000.0 / MIN_CADENCE_FPS
        private const val CADENCE_WINDOW_LEN = 5
        private const val STALE_BUDGET_MIN_MS = 40
        private const val STALE_BUDGET_MAX_MS = 140
        private val LN_2 = ln(2.0)
    }

    @Volatile
    var ultraLowLatencyMode: Boolean = false

    private val defaultFps: Int = normalizeFps(initialFps)
    private var hasLast = false
    private var lastArrivalNs = 0L
    private var lastPtsUs = 0L
    private var peakJitterNs = 0.0
    private var anchorArrivalNs = 0L
    private var anchorPtsUs = 0L
    private var lastScheduledRenderNs = 0L
    private val cadenceWindow = LongArray(CADENCE_WINDOW_LEN)
    private val cadenceScratch = LongArray(CADENCE_WINDOW_LEN)
    private var cadenceWindowLen = 0
    private var cadenceWindowCursor = 0
    private var cadenceSamples = 0L
    private var cadenceIntervalNs = 1_000_000_000.0 / defaultFps.toDouble()

    fun reset() {
        hasLast = false
        lastArrivalNs = 0L
        lastPtsUs = 0L
        peakJitterNs = 0.0
        anchorArrivalNs = 0L
        anchorPtsUs = 0L
        lastScheduledRenderNs = 0L
        cadenceWindow.fill(0L)
        cadenceWindowLen = 0
        cadenceWindowCursor = 0
        cadenceSamples = 0L
        cadenceIntervalNs = 1_000_000_000.0 / defaultFps.toDouble()
    }

    fun peakJitterMs(): Double = peakJitterNs / 1_000_000.0

    internal fun debugAnchorArrivalNsForTesting(): Long = anchorArrivalNs

    fun estimatedCadenceFps(): Int {
        val fps = (1_000_000_000.0 / maxOf(1.0, cadenceIntervalNs)).roundToInt()
        return fps.coerceIn(MIN_CADENCE_FPS, MAX_CADENCE_FPS)
    }

    fun targetPlayoutDelayMs(): Int {
        if (peakJitterNs < JITTER_ACTIVATION_THRESHOLD_NS.toDouble()) {
            return 0
        }
        val delayNs = (peakJitterNs * 1.15).toLong().coerceIn(0L, MAX_PLAYOUT_DELAY_NS)
        return (delayNs / 1_000_000L).toInt()
    }

    /**
     * Returns `true` when decoded output backlog exceeds 2 frames AND the oldest frame's age
     * exceeds the adaptive playout budget, allowing late display bursts to catch up cleanly
     * without ever dropping reference input frames.
     */
    fun shouldDropStaleDecodedFrame(backlogFrames: Int, frameAgeMs: Int): Boolean {
        if (backlogFrames <= 2) return false
        val playoutDelayMs = targetPlayoutDelayMs()
        val frameIntervalMs = (cadenceIntervalNs / 1_000_000.0).roundToInt()
        val targetBudgetMs = (playoutDelayMs + frameIntervalMs * 2)
            .coerceIn(STALE_BUDGET_MIN_MS, STALE_BUDGET_MAX_MS)
        return frameAgeMs > targetBudgetMs
    }

    fun computeRenderTimestampNs(
        nowNs: Long,
        ptsUs: Long,
        fallbackFps: Int,
        arrivalNs: Long = nowNs,
        lastUserInputNs: Long = 0L
    ): Long? {
        val clampedFallback = normalizeFps(fallbackFps)
        val fallbackIntervalNs = 1_000_000_000L / clampedFallback.toLong()
        return computeRenderTimestampNs(nowNs, ptsUs, fallbackIntervalNs, arrivalNs, lastUserInputNs)
    }

    fun computeRenderTimestampNs(
        nowNs: Long,
        ptsUs: Long,
        targetFrameIntervalNs: Long,
        arrivalNs: Long = nowNs,
        lastUserInputNs: Long = 0L
    ): Long? {
        val dtPtsNs = if (hasLast && ptsUs >= lastPtsUs) {
            val deltaUs = ptsUs - lastPtsUs
            if (deltaUs <= Long.MAX_VALUE / 1_000L) deltaUs * 1_000L else 0L
        } else {
            0L
        }
        val dtArrivalNs = if (hasLast) arrivalNs - lastArrivalNs else 0L
        if (!hasLast || dtArrivalNs < 0L || dtArrivalNs > IDLE_RESET_GAP_NS || dtPtsNs <= 0L || dtPtsNs > IDLE_RESET_GAP_NS) {
            if (hasLast) {
                decayPeakJitter(dtArrivalNs)
            }
            hasLast = true
            anchorArrivalNs = nowNs
            anchorPtsUs = ptsUs
            lastScheduledRenderNs = 0L
            lastArrivalNs = arrivalNs
            lastPtsUs = ptsUs
            return null
        }

        // Update real stream cadence from valid per-frame PTS deltas via 5-sample median + EWMA.
        observePtsInterval(dtPtsNs)

        // Apply wall-clock exponential half-life decay (~250ms) independent of 30/60/120fps.
        decayPeakJitter(dtArrivalNs)
        val excessNs = maxOf(0L, dtArrivalNs - dtPtsNs)
        peakJitterNs = maxOf(excessNs.toDouble(), peakJitterNs)
            .coerceAtMost(MAX_PLAYOUT_DELAY_NS.toDouble())
        lastArrivalNs = arrivalNs
        lastPtsUs = ptsUs

        // Zero-tax LAN/USB invariant: clean low-jitter paths ALWAYS present immediately with 0.0ms
        // delay (including gamepad `ultraLowLatencyMode`!).
        if (peakJitterNs < JITTER_ACTIVATION_THRESHOLD_NS.toDouble()) {
            lastScheduledRenderNs = nowNs
            return null
        }

        // Active desktop interactive input bypass: on moderate jitter (< 20ms) without gamepad
        // ULL smoothing needed, keep cursor dragging ultra-direct.
        val inputAgeNs = nowNs - lastUserInputNs
        val interactiveRecent = lastUserInputNs > 0L &&
            inputAgeNs >= -1_000_000_000L &&
            inputAgeNs < INTERACTIVE_INPUT_WINDOW_NS
        if (!ultraLowLatencyMode && interactiveRecent && peakJitterNs < INTERACTIVE_MAX_JITTER_NS) {
            lastScheduledRenderNs = nowNs
            return null
        }

        val playoutDelayNs = if (ultraLowLatencyMode) {
            peakJitterNs.toLong().coerceIn(0L, ULL_MAX_PLAYOUT_DELAY_NS)
        } else {
            (peakJitterNs * 1.15).toLong().coerceIn(0L, MAX_PLAYOUT_DELAY_NS)
        }
        val ptsOffsetNs = if (ptsUs >= anchorPtsUs) {
            val deltaUs = ptsUs - anchorPtsUs
            if (deltaUs <= Long.MAX_VALUE / 1_000L) deltaUs * 1_000L else 0L
        } else {
            0L
        }
        // True min-transit anchor tracking: pull `anchorArrivalNs` down immediately whenever an
        // on-time/early frame proves a lower transit baseline, preventing permanent ratchet lag.
        val minTransitAnchorNs = nowNs - ptsOffsetNs
        if (minTransitAnchorNs < anchorArrivalNs) {
            anchorArrivalNs = minTransitAnchorNs
        }
        var ptsTargetNs = anchorArrivalNs + ptsOffsetNs + playoutDelayNs
        if (ptsTargetNs < nowNs) {
            // Render late frame immediately while nudging `anchorArrivalNs` up by at most 1.5ms.
            val lateByNs = nowNs - ptsTargetNs
            anchorArrivalNs += minOf(lateByNs, MAX_LATE_ANCHOR_NUDGE_NS)
            ptsTargetNs = nowNs
        }
        val effectiveIntervalNs = if (cadenceSamples > 0L) {
            cadenceIntervalNs.roundToLong()
        } else {
            targetFrameIntervalNs.coerceIn(
                CADENCE_MIN_INTERVAL_NS.toLong(),
                CADENCE_MAX_INTERVAL_NS.toLong()
            )
        }
        val minIntervalNs = (maxOf(0L, effectiveIntervalNs) * 85L) / 100L
        val minSpacedNs = if (lastScheduledRenderNs > 0L) lastScheduledRenderNs + minIntervalNs else nowNs
        val maxAheadNs = if (ultraLowLatencyMode) ULL_MAX_SCHEDULE_AHEAD_NS else MAX_SCHEDULE_AHEAD_NS
        val scheduledNs = maxOf(nowNs, maxOf(ptsTargetNs, minSpacedNs))
            .coerceAtMost(nowNs + maxAheadNs)
        lastScheduledRenderNs = scheduledNs
        return scheduledNs
    }

    private fun decayPeakJitter(dtArrivalNs: Long) {
        if (peakJitterNs <= 0.0) {
            peakJitterNs = 0.0
            return
        }
        if (dtArrivalNs > 0L) {
            peakJitterNs *= exp(-LN_2 * (dtArrivalNs.toDouble() / JITTER_HALF_LIFE_NS))
            if (peakJitterNs < 1_000.0) {
                peakJitterNs = 0.0
            }
        } else if (dtArrivalNs < 0L) {
            peakJitterNs *= 0.5
        }
    }

    private fun observePtsInterval(dtPtsNs: Long) {
        if (dtPtsNs < CADENCE_MIN_SAMPLE_NS || dtPtsNs > CADENCE_MAX_SAMPLE_NS) {
            return
        }
        cadenceWindow[cadenceWindowCursor] = dtPtsNs
        cadenceWindowCursor = (cadenceWindowCursor + 1) % CADENCE_WINDOW_LEN
        if (cadenceWindowLen < CADENCE_WINDOW_LEN) {
            cadenceWindowLen += 1
        }
        cadenceSamples += 1L

        val len = cadenceWindowLen
        for (i in 0 until len) {
            cadenceScratch[i] = cadenceWindow[i]
        }
        // Insertion sort on <= 5 elements (zero allocations).
        for (i in 1 until len) {
            val key = cadenceScratch[i]
            var j = i - 1
            while (j >= 0 && cadenceScratch[j] > key) {
                cadenceScratch[j + 1] = cadenceScratch[j]
                j -= 1
            }
            cadenceScratch[j + 1] = key
        }
        val medianNs = cadenceScratch[len / 2]
            .toDouble()
            .coerceIn(CADENCE_MIN_INTERVAL_NS, CADENCE_MAX_INTERVAL_NS)

        cadenceIntervalNs = if (cadenceSamples <= 3L) {
            medianNs
        } else {
            (0.65 * cadenceIntervalNs + 0.35 * medianNs)
                .coerceIn(CADENCE_MIN_INTERVAL_NS, CADENCE_MAX_INTERVAL_NS)
        }
    }

    private fun normalizeFps(fps: Int): Int =
        if (fps <= 0) 60 else fps.coerceIn(MIN_CADENCE_FPS, MAX_CADENCE_FPS)
}
