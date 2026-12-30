package app.vela.android.video

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.os.SystemClock
import android.view.View
import kotlin.math.ceil
import kotlin.math.floor

/**
 * Lightweight 120Hz local hardware cursor overlay layered cleanly above SurfaceView.
 * - Zero touch interception (`isClickable = false`, `isFocusable = false`).
 * - 32-entry LRU cache of decoded host cursor Bitmaps keyed by `shapeHash`.
 * - Draws a crisp fallback macOS-style vector arrow before the first shape image arrives.
 * - Supports 0ms local cursor prediction during trackpad/mouse/stylus motion, with RTT-adaptive
 *   hold (`max(140ms, rttMs + 80ms)`) so delayed WAN/relay host echoes never pull the local
 *   cursor backward into sawtooth oscillation.
 */
class RemoteCursorOverlayView(context: Context) : View(context) {
    data class CursorReconcileState(
        val xNorm: Float,
        val yNorm: Float,
        val visible: Boolean
    )

    data class DeferredReconcileStep(
        val xNorm: Float,
        val yNorm: Float,
        val visible: Boolean,
        val nextDelayMs: Long
    )

    internal data class CursorBoundsPx(
        val left: Int,
        val top: Int,
        val right: Int,
        val bottom: Int
    ) {
        val isEmpty: Boolean
            get() = right <= left || bottom <= top
    }

    internal enum class DeferredTimerTransition {
        KEEP_EXISTING,
        ARM_NEW,
        RESCHEDULE_EARLIER,
        CANCEL
    }

    companion object {
        private const val MAX_CACHED_SHAPES = 32
        const val MIN_PREDICTION_HOLD_MS = 96L
        const val DEFAULT_UNKNOWN_RTT_HOLD_MS = 120L
        const val MAX_RTT_FOR_HOLD_MS = 1200L
        const val PREDICTION_HOLD_SAFETY_MARGIN_MS = 80L
        const val PRE_MOTION_STALE_HOST_GUARD_MS = 260L
        const val PRE_MOTION_STALE_HOST_EXTRA_MS = 120L
        const val CAUSAL_ECHO_FALLBACK_MIN_MS = 500L
        const val CAUSAL_ECHO_FALLBACK_MARGIN_MS = 180L
        const val CAUSAL_IN_FLIGHT_FALLBACK_MIN_MS = 2_500L
        const val CAUSAL_IN_FLIGHT_FALLBACK_MAX_MS = 5_000L
        const val CAUSAL_IN_FLIGHT_FALLBACK_MARGIN_MS = 500L
        const val RECONCILE_STATIC_DEADZONE_DP = 3f
        const val RECONCILE_STATIC_DEADZONE_NORM = 0.006f
        private const val TARGET_CURSOR_DP = 20f
        private const val MIN_CURSOR_SCALE = 0.45f
        private const val MAX_CURSOR_SCALE = 1.45f

        /**
         * Monotonic non-zero 16-bit sequence generator (`1..=65535`, skipping `0`) matching
         * `FastInputPacket.aux` and `CursorUpdateHeader.input_echo_seq`.
         */
        fun nextInputSeq(prev: Int): Int {
            val next = (prev + 1) and 0xFFFF
            return if (next == 0) 1 else next
        }

        /**
         * Returns `true` when 16-bit wrapping sequence `echoSeq` has causally reached or passed
         * `targetSeq` (both non-zero).
         */
        fun isSeqAtLeast(echoSeq: Int, targetSeq: Int): Boolean {
            if (echoSeq == 0 || targetSeq == 0) return false
            val diff = (echoSeq - targetSeq) and 0xFFFF
            return diff < 32_768
        }

        /**
         * RTT-proportional legacy prediction hold window covering `max(96ms, 2 * RTT + 80ms)`
         * (default `120ms` while RTT is unknown, up to `1400ms` on extreme relay). Covers the
         * host settle anchor plus local VSYNC/WindowServer commit time on 4ms LAN & 5G jitter.
         */
        fun computePredictionHoldMs(liveRttMs: Long): Long {
            if (liveRttMs <= 0L) return DEFAULT_UNKNOWN_RTT_HOLD_MS
            val clampedRtt = liveRttMs.coerceIn(1L, MAX_RTT_FOR_HOLD_MS)
            return (clampedRtt * 2L + PREDICTION_HOLD_SAFETY_MARGIN_MS)
                .coerceIn(MIN_PREDICTION_HOLD_MS, MAX_RTT_FOR_HOLD_MS + 200L)
        }

        /**
         * Emergency fallback timeout when exact causal `input_echo_seq` is active:
         * - When `hostMovedAfterPrediction == true` (physical host mouse moved independently after
         *   our swipe), keeps the responsive `max(500ms, 3 * RTT + 180ms)` reconcile window.
         * - When `hostMovedAfterPrediction == false` (no post-prediction physical host motion — the
         *   causal echo is merely in flight across a 5G/cellular RTT spike such as `31ms -> 958ms`),
         *   uses `max(2500ms, 4 * RTT + 500ms).coerceAtMost(5000ms)` so the cursor NEVER snaps
         *   backward to pre-swipe stale coordinates at `500ms`.
         */
        fun computeCausalFallbackHoldMs(
            liveRttMs: Long,
            hostMovedAfterPrediction: Boolean = true
        ): Long {
            val clampedRtt = liveRttMs.coerceIn(0L, MAX_RTT_FOR_HOLD_MS)
            if (hostMovedAfterPrediction) {
                return maxOf(CAUSAL_ECHO_FALLBACK_MIN_MS, clampedRtt * 3L + CAUSAL_ECHO_FALLBACK_MARGIN_MS)
            }
            return maxOf(
                CAUSAL_IN_FLIGHT_FALLBACK_MIN_MS,
                clampedRtt * 4L + CAUSAL_IN_FLIGHT_FALLBACK_MARGIN_MS
            ).coerceAtMost(CAUSAL_IN_FLIGHT_FALLBACK_MAX_MS)
        }

        /**
         * Returns `true` only when a `DisplayChanged` event represents a coordinate-space
         * discontinuity (display switch or portrait <-> landscape orientation change) where local
         * cursor prediction must be reset. Same-monitor, same-orientation DRS scaling (e.g.
         * `2600x1200 -> 1920x886 -> 1280x590`) keeps normalized `[0, 1]` coordinates invariant and
         * MUST preserve the active cursor prediction hold.
         */
        fun shouldResetPredictionOnDisplayChanged(
            prevWidth: Int,
            prevHeight: Int,
            incomingWidth: Int,
            incomingHeight: Int,
            isDisplaySwitchTransition: Boolean,
            isRotationTransition: Boolean
        ): Boolean {
            if (isDisplaySwitchTransition || isRotationTransition) return true
            if (prevWidth <= 0 || prevHeight <= 0 || incomingWidth <= 0 || incomingHeight <= 0) {
                return false
            }
            val prevPortrait = prevHeight > prevWidth
            val nextPortrait = incomingHeight > incomingWidth
            return prevPortrait != nextPortrait
        }

        /**
         * Returns the effective hold window accounting for causal freshness of the cached host
         * coordinate: in legacy mode (no `input_echo_seq`), any host update that arrived less than
         * `max(16ms, liveRttMs)` after `lastLocalPredictionMs` cannot physically reflect our last
         * local input, so extend the hold to at least `max(holdMs + 120ms, 260ms)`.
         */
        fun computeEffectiveHoldMs(
            liveRttMs: Long,
            lastLocalPredictionMs: Long,
            hostUpdateAtMs: Long,
            localInputSeq: Int = 0,
            hostEchoSeq: Int = 0,
            hostMovedAfterPrediction: Boolean = false
        ): Long {
            if (localInputSeq != 0 && hostEchoSeq != 0) {
                return if (isSeqAtLeast(hostEchoSeq, localInputSeq)) {
                    0L
                } else {
                    computeCausalFallbackHoldMs(liveRttMs, hostMovedAfterPrediction)
                }
            }
            val baseHoldMs = computePredictionHoldMs(liveRttMs)
            val minPhysicalRttMs = maxOf(16L, liveRttMs.coerceIn(0L, MAX_RTT_FOR_HOLD_MS))
            if (lastLocalPredictionMs > 0L && hostUpdateAtMs < lastLocalPredictionMs + minPhysicalRttMs) {
                return maxOf(
                    baseHoldMs + PRE_MOTION_STALE_HOST_EXTRA_MS,
                    PRE_MOTION_STALE_HOST_GUARD_MS
                )
            }
            return baseHoldMs
        }

        /**
         * Pure JVM-testable cursor position reconciler:
         * - While `elapsedLocalMs < effectiveHoldMs`: never pulls or snaps `(xNorm, yNorm)` backward
         *   (caller still updates cursor shape bitmap & visibility immediately).
         * - Once settled (`elapsedLocalMs >= effectiveHoldMs`):
         *   - Tiny sub-3dp rounding/quantization residuals (`<= deadzone`) stay locked in place
         *     with ZERO post-stop visual sliding ("乱飘").
         *   - Genuine offsets (`> deadzone`, e.g., screen-edge clamp, physical Mac mouse motion, or
         *     HID-blocked delta) snap cleanly in a single frame instead of slowly floating for 120ms.
         */
        fun reconcileHostUpdate(
            currentXNorm: Float,
            currentYNorm: Float,
            currentVisible: Boolean,
            hostVisible: Boolean,
            hostXNorm: Float,
            hostYNorm: Float,
            lastLocalPredictionMs: Long,
            nowMs: Long,
            liveRttMs: Long,
            deadzoneXNorm: Float = RECONCILE_STATIC_DEADZONE_NORM,
            deadzoneYNorm: Float = RECONCILE_STATIC_DEADZONE_NORM,
            hostUpdateAtMs: Long = nowMs,
            localInputSeq: Int = 0,
            hostEchoSeq: Int = 0,
            hostMovedAfterPrediction: Boolean = false
        ): CursorReconcileState {
            val clampedX = if (hostXNorm.isFinite()) hostXNorm.coerceIn(0f, 1f) else currentXNorm
            val clampedY = if (hostYNorm.isFinite()) hostYNorm.coerceIn(0f, 1f) else currentYNorm
            val holdMs = computeEffectiveHoldMs(
                liveRttMs = liveRttMs,
                lastLocalPredictionMs = lastLocalPredictionMs,
                hostUpdateAtMs = hostUpdateAtMs,
                localInputSeq = localInputSeq,
                hostEchoSeq = hostEchoSeq,
                hostMovedAfterPrediction = hostMovedAfterPrediction
            )
            val hasLocalPrediction = lastLocalPredictionMs > 0L
            val elapsedLocalMs = if (hasLocalPrediction) {
                (nowMs - lastLocalPredictionMs).coerceAtLeast(0L)
            } else {
                Long.MAX_VALUE
            }

            if (!hostVisible) {
                val nextVisible = if (!hasLocalPrediction || elapsedLocalMs >= holdMs) false else currentVisible
                return CursorReconcileState(currentXNorm, currentYNorm, nextVisible)
            }

            if (hasLocalPrediction && elapsedLocalMs < holdMs) {
                return CursorReconcileState(currentXNorm, currentYNorm, true)
            }

            if (!hasLocalPrediction) {
                return CursorReconcileState(clampedX, clampedY, true)
            }

            val safeDeadzoneX = if (deadzoneXNorm.isFinite() && deadzoneXNorm >= 0f) deadzoneXNorm else 0f
            val safeDeadzoneY = if (deadzoneYNorm.isFinite() && deadzoneYNorm >= 0f) deadzoneYNorm else 0f
            if (kotlin.math.abs(currentXNorm - clampedX) <= safeDeadzoneX &&
                kotlin.math.abs(currentYNorm - clampedY) <= safeDeadzoneY
            ) {
                return CursorReconcileState(currentXNorm, currentYNorm, true)
            }

            return CursorReconcileState(clampedX, clampedY, true)
        }

        /**
         * Pure JVM-testable deferred reconciliation scheduler:
         * - In exact causal mode (`localInputSeq != 0 && hostEchoSeq != 0`): reconciles with zero
         *   wait as soon as `hostEchoSeq >= localInputSeq`, and holds steady while causally older.
         * - In legacy mode: schedules a single post-hold wake-up then locks inside the 3dp deadzone.
         */
        fun stepDeferredReconcile(
            currentXNorm: Float,
            currentYNorm: Float,
            currentVisible: Boolean,
            hostVisible: Boolean,
            hostXNorm: Float,
            hostYNorm: Float,
            lastLocalPredictionMs: Long,
            nowMs: Long,
            liveRttMs: Long,
            deadzoneXNorm: Float = RECONCILE_STATIC_DEADZONE_NORM,
            deadzoneYNorm: Float = RECONCILE_STATIC_DEADZONE_NORM,
            hostUpdateAtMs: Long = nowMs,
            localInputSeq: Int = 0,
            hostEchoSeq: Int = 0,
            hostMovedAfterPrediction: Boolean = false
        ): DeferredReconcileStep {
            val state = reconcileHostUpdate(
                currentXNorm = currentXNorm,
                currentYNorm = currentYNorm,
                currentVisible = currentVisible,
                hostVisible = hostVisible,
                hostXNorm = hostXNorm,
                hostYNorm = hostYNorm,
                lastLocalPredictionMs = lastLocalPredictionMs,
                nowMs = nowMs,
                liveRttMs = liveRttMs,
                deadzoneXNorm = deadzoneXNorm,
                deadzoneYNorm = deadzoneYNorm,
                hostUpdateAtMs = hostUpdateAtMs,
                localInputSeq = localInputSeq,
                hostEchoSeq = hostEchoSeq,
                hostMovedAfterPrediction = hostMovedAfterPrediction
            )
            val hasLocalPrediction = lastLocalPredictionMs > 0L
            if (!hasLocalPrediction) {
                return DeferredReconcileStep(state.xNorm, state.yNorm, state.visible, 0L)
            }
            val holdMs = computeEffectiveHoldMs(
                liveRttMs = liveRttMs,
                lastLocalPredictionMs = lastLocalPredictionMs,
                hostUpdateAtMs = hostUpdateAtMs,
                localInputSeq = localInputSeq,
                hostEchoSeq = hostEchoSeq,
                hostMovedAfterPrediction = hostMovedAfterPrediction
            )
            val elapsedLocalMs = (nowMs - lastLocalPredictionMs).coerceAtLeast(0L)
            val remainingToHold = holdMs - elapsedLocalMs
            val nextDelay = if (remainingToHold > 0L) remainingToHold else 0L
            return DeferredReconcileStep(state.xNorm, state.yNorm, state.visible, nextDelay)
        }

        /**
         * Compute a density-normalized scale so 32px, 48px, and 64px HiDPI host cursor bitmaps
         * render at a clean ~20dp physical pointer size across phones (3x-3.5x) and tablets (2x).
         */
        fun computeCursorDrawScale(bitmapWidth: Int, bitmapHeight: Int, density: Float): Float {
            val maxDim = maxOf(bitmapWidth, bitmapHeight).coerceAtLeast(1).toFloat()
            val safeDensity = if (density.isFinite()) density.coerceIn(1f, 4f) else 1f
            val targetPx = TARGET_CURSOR_DP * safeDensity
            return (targetPx / maxDim).coerceIn(MIN_CURSOR_SCALE, MAX_CURSOR_SCALE)
        }

        /**
         * Returns `true` when a local relative pointer delta should keep or make the client cursor
         * overlay visible. Suppresses ghost-cursor flashing whenever the host has explicitly hidden
         * the OS cursor (`hasAuthoritativeHostState && !latestHostVisible`, e.g. 3D games / GTA) OR
         * when manual `Relative Mouse (FPS)` override (`relativeMouseForced`) is active.
         */
        fun shouldShowCursorOnLocalDelta(
            hasAuthoritativeHostState: Boolean,
            latestHostVisible: Boolean,
            relativeMouseForced: Boolean
        ): Boolean {
            if (relativeMouseForced) return false
            if (hasAuthoritativeHostState && !latestHostVisible) return false
            return true
        }

        /**
         * Computes the conservative dirty-rect pixel bounds of the active cursor shape (bitmap or
         * fallback vector arrow) including anti-aliasing & stroke padding so partial `invalidate`
         * never leaves ghost trails.
         */
        internal fun computeCursorBoundsPx(
            visible: Boolean,
            xNorm: Float,
            yNorm: Float,
            viewWidth: Int,
            viewHeight: Int,
            density: Float,
            bitmapWidth: Int = 0,
            bitmapHeight: Int = 0,
            hotX: Int = 0,
            hotY: Int = 0
        ): CursorBoundsPx? {
            if (!visible || viewWidth <= 0 || viewHeight <= 0 || !xNorm.isFinite() || !yNorm.isFinite()) {
                return null
            }
            val safeDensity = if (density.isFinite()) density.coerceIn(1f, 4f) else 1f
            val px = xNorm.coerceIn(0f, 1f) * viewWidth.toFloat()
            val py = yNorm.coerceIn(0f, 1f) * viewHeight.toFloat()
            val pad = ceil(2f * safeDensity).toInt().coerceAtLeast(2)

            val rawLeft: Float
            val rawTop: Float
            val rawRight: Float
            val rawBottom: Float
            if (bitmapWidth > 0 && bitmapHeight > 0) {
                val scale = computeCursorDrawScale(bitmapWidth, bitmapHeight, safeDensity)
                rawLeft = px - hotX.coerceAtLeast(0) * scale
                rawTop = py - hotY.coerceAtLeast(0) * scale
                rawRight = rawLeft + bitmapWidth * scale
                rawBottom = rawTop + bitmapHeight * scale
            } else {
                rawLeft = px
                rawTop = py
                rawRight = px + 10.3f * safeDensity
                rawBottom = py + 16.0f * safeDensity
            }

            val l = (floor(rawLeft).toInt() - pad).coerceIn(0, viewWidth)
            val t = (floor(rawTop).toInt() - pad).coerceIn(0, viewHeight)
            val r = (ceil(rawRight).toInt() + pad).coerceIn(0, viewWidth)
            val b = (ceil(rawBottom).toInt() + pad).coerceIn(0, viewHeight)
            if (r <= l || b <= t) return null
            return CursorBoundsPx(l, t, r, b)
        }

        /**
         * Returns the union of previous and current cursor dirty rects (`null` if neither exists).
         */
        internal fun computeDirtyUnionPx(prev: CursorBoundsPx?, curr: CursorBoundsPx?): CursorBoundsPx? {
            if (prev == null) return curr
            if (curr == null) return prev
            return CursorBoundsPx(
                left = minOf(prev.left, curr.left),
                top = minOf(prev.top, curr.top),
                right = maxOf(prev.right, curr.right),
                bottom = maxOf(prev.bottom, curr.bottom)
            )
        }

        /**
         * Transition-only deferred reconcile timer policy:
         * - Avoids canceling & reposting a Handler `Message` on every 120Hz `applyLocalDelta` when
         *   a timer is already armed to fire at or before `nowMs + desiredDelayMs`.
         * - Only arms on `unscheduled -> scheduled`, reschedules when a materially earlier wakeup
         *   (`> 8ms` sooner) is needed, or cancels when `desiredDelayMs <= 0L`.
         */
        internal fun decideDeferredTimerTransition(
            currentlyScheduled: Boolean,
            currentDueAtMs: Long,
            nowMs: Long,
            desiredDelayMs: Long
        ): DeferredTimerTransition {
            if (desiredDelayMs <= 0L) {
                return if (currentlyScheduled) {
                    DeferredTimerTransition.CANCEL
                } else {
                    DeferredTimerTransition.KEEP_EXISTING
                }
            }
            if (!currentlyScheduled) {
                return DeferredTimerTransition.ARM_NEW
            }
            val targetDueAtMs = nowMs + desiredDelayMs.coerceAtLeast(1L)
            return if (targetDueAtMs + 8L < currentDueAtMs) {
                DeferredTimerTransition.RESCHEDULE_EARLIER
            } else {
                DeferredTimerTransition.KEEP_EXISTING
            }
        }
    }

    private data class CachedCursorShape(
        val bitmap: Bitmap,
        val hotX: Int,
        val hotY: Int,
        val width: Int,
        val height: Int
    )

    private val shapeCache = object : LinkedHashMap<Long, CachedCursorShape>(
        MAX_CACHED_SHAPES + 2,
        0.75f,
        true
    ) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Long, CachedCursorShape>?): Boolean {
            return size > MAX_CACHED_SHAPES
        }
    }

    private val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val arrowFillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.BLACK
        style = Paint.Style.FILL
    }
    private val arrowStrokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        style = Paint.Style.STROKE
        strokeWidth = 1.25f * context.resources.displayMetrics.density
        strokeJoin = Paint.Join.ROUND
        strokeCap = Paint.Cap.ROUND
    }
    private val arrowPath = Path()
    private val dstRect = RectF()
    private val prevCursorRect = Rect()
    private val currCursorRect = Rect()
    private val dirtyRect = Rect()
    private val density = context.resources.displayMetrics.density

    private var overlayEnabled = true
    private var relativeMouseForced = false
    private var cursorVisible = false
    private var cursorXNorm = 0.5f
    private var cursorYNorm = 0.5f
    private var activeShapeHash = 0L
    private var hasPrevCursorRect = false
    private var lastInvalidatedVisible = false
    private var lastInvalidatedXNorm = Float.NaN
    private var lastInvalidatedYNorm = Float.NaN
    private var lastInvalidatedShapeHash = 0L
    private var lastInvalidatedWidth = 0
    private var lastInvalidatedHeight = 0
    private var lastLocalPredictionMs = 0L
    private var liveTransportRttMs = 0L
    private var hasAuthoritativeHostState = false
    private var latestHostVisible = false
    private var latestHostXNorm = 0.5f
    private var latestHostYNorm = 0.5f
    private var latestHostUpdateAtMs = Long.MIN_VALUE
    private var hasKnownInBoundsPosition = false
    private var hasEverHadInBoundsPosition = false
    private var hasUnflushedLocalInput = false
    private var hostMovedAfterPrediction = false
    private var lastLocalInputSeq = 0
    private var lastEchoedInputSeq = 0
    private var deferredReconcileScheduled = false
    private var deferredReconcileDueAtMs = 0L
    private val deferredReconcileRunnable = Runnable { runDeferredReconcileTick() }

    /**
     * Notified whenever the visible cursor coordinate updates (including deferred post-hold
     * convergence ticks) so callers keep tracked scroll/IME focus coordinates aligned with the
     * rendered pointer.
     */
    var onCursorPositionChanged: ((Float, Float) -> Unit)? = null

    val currentXNorm: Float
        get() = cursorXNorm

    val currentYNorm: Float
        get() = cursorYNorm

    val isCursorVisible: Boolean
        get() = overlayEnabled && cursorVisible

    val isRelativeMouseForced: Boolean
        get() = relativeMouseForced

    internal val currentActiveShapeHash: Long
        get() = activeShapeHash

    internal val currentLastEchoedInputSeq: Int
        get() = lastEchoedInputSeq

    internal val currentLastLocalInputSeq: Int
        get() = lastLocalInputSeq

    internal fun hasCachedShape(shapeHash: Long): Boolean = shapeCache.containsKey(shapeHash)

    /**
     * Updates the live measured transport RTT (milliseconds) so cursor reconciliation adapts its
     * prediction hold window cleanly across 2ms USB/LAN, 25ms 5G IPv6, and 325ms relay links.
     */
    fun updateTransportRttMs(rttMs: Long) {
        liveTransportRttMs = rttMs.coerceIn(0L, MAX_RTT_FOR_HOLD_MS)
    }

    init {
        isClickable = false
        isFocusable = false
        isFocusableInTouchMode = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        setWillNotDraw(false)
        rebuildArrowPath()
    }

    fun setCursorEnabled(enabled: Boolean) {
        if (overlayEnabled == enabled) return
        overlayEnabled = enabled
        visibility = if (enabled) VISIBLE else GONE
        if (enabled) {
            hasPrevCursorRect = false
            lastInvalidatedVisible = false
            invalidateCursorDirty(forceShapeDirty = true)
        } else {
            hasPrevCursorRect = false
            lastInvalidatedVisible = false
        }
    }

    /**
     * Toggles manual Relative Mouse (FPS) override: hides the local cursor overlay immediately when
     * enabled so 3D camera panning never flashes a ghost desktop pointer, and restores the latest
     * authoritative host visibility when disabled.
     */
    fun setRelativeMouseForced(forced: Boolean) {
        if (relativeMouseForced == forced) return
        relativeMouseForced = forced
        if (forced) {
            cursorVisible = false
            cancelDeferredReconcile()
        } else if (hasAuthoritativeHostState) {
            cursorVisible = latestHostVisible
        }
        if (overlayEnabled) {
            invalidateCursorDirty()
        }
    }

    /**
     * Immediate zero-latency local prediction for trackpad relative deltas (normalized space).
     * Never warps to `(0.5, 0.5)` when the cursor was merely hidden by macOS typing while staying
     * inside the display bounds (`hasKnownInBoundsPosition == true`), and never un-hides the
     * cursor when the host explicitly hid it (`!latestHostVisible`) or `relativeMouseForced` is on.
     */
    fun applyLocalDelta(dxNorm: Float, dyNorm: Float, inputSeq: Int = 0) {
        if (!overlayEnabled) return
        if (!dxNorm.isFinite() || !dyNorm.isFinite()) return
        val showCursor = shouldShowCursorOnLocalDelta(
            hasAuthoritativeHostState = hasAuthoritativeHostState,
            latestHostVisible = latestHostVisible,
            relativeMouseForced = relativeMouseForced
        )
        if (!cursorVisible && !hasKnownInBoundsPosition && !hasEverHadInBoundsPosition) {
            // Only default to display center on a brand-new session/display before ANY in-bounds
            // coordinate has ever been seen; otherwise resume from last known in-bounds position
            // to match Windows `VirtualCursorState::resolve_effective_point` 1:1.
            cursorXNorm = 0.5f
            cursorYNorm = 0.5f
        }
        cursorXNorm = (cursorXNorm + dxNorm).coerceIn(0f, 1f)
        cursorYNorm = (cursorYNorm + dyNorm).coerceIn(0f, 1f)
        cursorVisible = showCursor
        hasKnownInBoundsPosition = true
        hasEverHadInBoundsPosition = true
        val maskedSeq = inputSeq and 0xFFFF
        if (maskedSeq != 0) {
            lastLocalInputSeq = maskedSeq
            hasUnflushedLocalInput = false
        } else {
            // Delta is queued in InputCoalescer awaiting flush-time monotonic seq assignment:
            // never wipe `lastLocalInputSeq` and hold off zero-wait causal snap until flushed.
            hasUnflushedLocalInput = true
        }
        val nowMs = SystemClock.uptimeMillis()
        lastLocalPredictionMs = nowMs
        hostMovedAfterPrediction = false
        if (cursorVisible) {
            onCursorPositionChanged?.invoke(cursorXNorm, cursorYNorm)
        }
        if (hasAuthoritativeHostState && !relativeMouseForced) {
            val effectiveEchoSeq = if (hasUnflushedLocalInput) 0 else lastEchoedInputSeq
            scheduleDeferredReconcile(
                delayMs = computeEffectiveHoldMs(
                    liveRttMs = liveTransportRttMs,
                    lastLocalPredictionMs = lastLocalPredictionMs,
                    hostUpdateAtMs = latestHostUpdateAtMs,
                    localInputSeq = lastLocalInputSeq,
                    hostEchoSeq = effectiveEchoSeq,
                    hostMovedAfterPrediction = hostMovedAfterPrediction
                ),
                nowMs = nowMs
            )
        } else {
            cancelDeferredReconcile()
        }
        invalidateCursorDirty()
    }

    /**
     * Immediate zero-latency local prediction for absolute pointer / mouse / stylus position.
     * Pass `expectCausalSeq = false` when the outgoing wire packet does NOT carry an `input_seq`
     * (e.g. `PointerButton` clicks) so `lastLocalInputSeq` is never poisoned with a phantom seq
     * that the host cannot echo.
     */
    fun applyLocalPosition(
        xNorm: Float,
        yNorm: Float,
        inputSeq: Int = 0,
        expectCausalSeq: Boolean = true
    ) {
        if (!overlayEnabled) return
        if (!xNorm.isFinite() || !yNorm.isFinite()) return
        cursorXNorm = xNorm.coerceIn(0f, 1f)
        cursorYNorm = yNorm.coerceIn(0f, 1f)
        cursorVisible = !relativeMouseForced
        hasKnownInBoundsPosition = true
        hasEverHadInBoundsPosition = true
        if (!expectCausalSeq) {
            lastLocalInputSeq = 0
            hasUnflushedLocalInput = false
        } else {
            val maskedSeq = inputSeq and 0xFFFF
            if (maskedSeq != 0) {
                lastLocalInputSeq = maskedSeq
                hasUnflushedLocalInput = false
            } else {
                hasUnflushedLocalInput = true
            }
        }
        val nowMs = SystemClock.uptimeMillis()
        lastLocalPredictionMs = nowMs
        hostMovedAfterPrediction = false
        if (cursorVisible) {
            onCursorPositionChanged?.invoke(cursorXNorm, cursorYNorm)
        }
        if (hasAuthoritativeHostState && !relativeMouseForced) {
            val effectiveEchoSeq = if (hasUnflushedLocalInput) 0 else lastEchoedInputSeq
            scheduleDeferredReconcile(
                delayMs = computeEffectiveHoldMs(
                    liveRttMs = liveTransportRttMs,
                    lastLocalPredictionMs = lastLocalPredictionMs,
                    hostUpdateAtMs = latestHostUpdateAtMs,
                    localInputSeq = lastLocalInputSeq,
                    hostEchoSeq = effectiveEchoSeq,
                    hostMovedAfterPrediction = hostMovedAfterPrediction
                ),
                nowMs = nowMs
            )
        } else {
            cancelDeferredReconcile()
        }
        invalidateCursorDirty()
    }

    /**
     * Stamps the flush-time monotonic sequence number emitted on the wire by `InputCoalescer`
     * so causal reconciliation matches the exact emitted packet without creating artificial seq gaps.
     */
    fun updateLastLocalInputSeq(inputSeq: Int) {
        val masked = inputSeq and 0xFFFF
        if (masked == 0) return
        lastLocalInputSeq = masked
        hasUnflushedLocalInput = false
        if (hasAuthoritativeHostState && !relativeMouseForced && lastLocalPredictionMs > 0L) {
            val nowMs = SystemClock.uptimeMillis()
            scheduleDeferredReconcile(
                delayMs = computeEffectiveHoldMs(
                    liveRttMs = liveTransportRttMs,
                    lastLocalPredictionMs = lastLocalPredictionMs,
                    hostUpdateAtMs = latestHostUpdateAtMs,
                    localInputSeq = lastLocalInputSeq,
                    hostEchoSeq = lastEchoedInputSeq,
                    hostMovedAfterPrediction = hostMovedAfterPrediction
                ),
                nowMs = nowMs
            )
        }
    }

    /**
     * Immediately releases any in-flight local prediction hold and snaps to the authoritative host
     * cursor when the host explicitly reports `FocusRequiredNotice` (physical host mouse/keyboard
     * genuinely active), eliminating blind waiting on host-suppressed input.
     */
    fun onFocusRequiredNotice() {
        lastLocalPredictionMs = 0L
        lastLocalInputSeq = 0
        hasUnflushedLocalInput = false
        hostMovedAfterPrediction = false
        cancelDeferredReconcile()
        if (hasAuthoritativeHostState && !relativeMouseForced) {
            cursorXNorm = latestHostXNorm
            cursorYNorm = latestHostYNorm
            cursorVisible = latestHostVisible
            if (cursorVisible || hasKnownInBoundsPosition) {
                onCursorPositionChanged?.invoke(cursorXNorm, cursorYNorm)
            }
            if (overlayEnabled) {
                invalidateCursorDirty()
            }
        }
    }

    /**
     * Clears any in-flight local prediction hold and cached host coordinate across display or host
     * switches so the incoming display's authoritative cursor update snaps immediately.
     */
    fun resetLocalPredictionHold() {
        lastLocalPredictionMs = 0L
        hasAuthoritativeHostState = false
        latestHostVisible = false
        latestHostUpdateAtMs = Long.MIN_VALUE
        hasKnownInBoundsPosition = false
        hasEverHadInBoundsPosition = false
        hasUnflushedLocalInput = false
        hostMovedAfterPrediction = false
        lastLocalInputSeq = 0
        lastEchoedInputSeq = 0
        cancelDeferredReconcile()
    }

    /**
     * Authoritative host cursor state update (called on Main thread after background PNG decode).
     */
    fun updateFromHost(
        visible: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        decodedBitmap: Bitmap?,
        inBounds: Boolean = visible,
        inputEchoSeq: Int = 0
    ) {
        if (decodedBitmap != null && shapeHash != 0L) {
            shapeCache[shapeHash] = CachedCursorShape(
                bitmap = decodedBitmap,
                hotX = hotX.coerceAtLeast(0),
                hotY = hotY.coerceAtLeast(0),
                width = width.coerceAtLeast(1),
                height = height.coerceAtLeast(1)
            )
        }
        if (shapeHash != 0L) {
            activeShapeHash = shapeHash
        }

        val maskedEchoSeq = inputEchoSeq and 0xFFFF
        val isStaleEcho = maskedEchoSeq != 0 &&
            lastEchoedInputSeq != 0 &&
            !isSeqAtLeast(maskedEchoSeq, lastEchoedInputSeq)
        if (isStaleEcho) {
            // Delayed out-of-order host cursor packet: keep updated shape bitmap & hash,
            // NEVER overwrite latest host coordinates or snap cursor position backward!
            if (overlayEnabled) {
                invalidateCursorDirty(forceShapeDirty = decodedBitmap != null)
            }
            return
        }

        // Mid-swipe PNG shape packet with `inputEchoSeq == 0` while causal local motion is still
        // in flight: apply the cursor shape immediately without overwriting position!
        val hasInFlightCausalMotion = hasUnflushedLocalInput || (
            lastLocalInputSeq != 0 &&
                lastEchoedInputSeq != 0 &&
                !isSeqAtLeast(lastEchoedInputSeq, lastLocalInputSeq)
            )
        if (maskedEchoSeq == 0 && decodedBitmap != null && hasInFlightCausalMotion) {
            if (overlayEnabled) {
                invalidateCursorDirty(forceShapeDirty = true)
            }
            return
        }

        val nowMs = SystemClock.uptimeMillis()
        val prevHadHost = hasAuthoritativeHostState
        val prevHostX = latestHostXNorm
        val prevHostY = latestHostYNorm
        val prevEchoSeq = lastEchoedInputSeq
        val effectiveInBounds = visible || inBounds
        hasAuthoritativeHostState = true
        latestHostVisible = visible
        hasKnownInBoundsPosition = effectiveInBounds
        latestHostUpdateAtMs = nowMs
        if (maskedEchoSeq != 0) {
            lastEchoedInputSeq = maskedEchoSeq
        }
        val effectiveHostEchoSeq = if (maskedEchoSeq != 0 && !hasUnflushedLocalInput) {
            lastEchoedInputSeq
        } else {
            0
        }
        val deadzoneX = currentDeadzoneXNorm()
        val deadzoneY = currentDeadzoneYNorm()
        val hasValidCoords = effectiveInBounds && xNorm.isFinite() && yNorm.isFinite()
        if (hasValidCoords) {
            val clampedHostX = xNorm.coerceIn(0f, 1f)
            val clampedHostY = yNorm.coerceIn(0f, 1f)
            if (lastLocalPredictionMs > 0L && nowMs > lastLocalPredictionMs) {
                val isAdvancingCausalEcho = maskedEchoSeq != 0 && maskedEchoSeq != prevEchoSeq
                val coordsMoved = !prevHadHost ||
                    kotlin.math.abs(clampedHostX - prevHostX) > deadzoneX ||
                    kotlin.math.abs(clampedHostY - prevHostY) > deadzoneY
                if (!isAdvancingCausalEcho && coordsMoved) {
                    hostMovedAfterPrediction = true
                }
            }
            hasEverHadInBoundsPosition = true
            latestHostXNorm = clampedHostX
            latestHostYNorm = clampedHostY
            // Keep internal coordinate anchored while hidden-in-bounds (e.g. macOS typing auto-hide)
            // so the next trackpad swipe resumes seamlessly without warping to screen center.
            if (!visible && (lastLocalPredictionMs == 0L || (lastLocalInputSeq != 0 && effectiveHostEchoSeq != 0 && isSeqAtLeast(effectiveHostEchoSeq, lastLocalInputSeq)))) {
                cursorXNorm = latestHostXNorm
                cursorYNorm = latestHostYNorm
            }
        }
        if (lastLocalInputSeq != 0 && effectiveHostEchoSeq != 0 && isSeqAtLeast(effectiveHostEchoSeq, lastLocalInputSeq)) {
            hostMovedAfterPrediction = false
        }

        val step = stepDeferredReconcile(
            currentXNorm = cursorXNorm,
            currentYNorm = cursorYNorm,
            currentVisible = cursorVisible,
            hostVisible = visible,
            hostXNorm = if (hasValidCoords) latestHostXNorm else cursorXNorm,
            hostYNorm = if (hasValidCoords) latestHostYNorm else cursorYNorm,
            lastLocalPredictionMs = lastLocalPredictionMs,
            nowMs = nowMs,
            liveRttMs = liveTransportRttMs,
            deadzoneXNorm = deadzoneX,
            deadzoneYNorm = deadzoneY,
            hostUpdateAtMs = latestHostUpdateAtMs,
            localInputSeq = lastLocalInputSeq,
            hostEchoSeq = effectiveHostEchoSeq,
            hostMovedAfterPrediction = hostMovedAfterPrediction
        )
        cursorXNorm = step.xNorm
        cursorYNorm = step.yNorm
        cursorVisible = if (relativeMouseForced) false else step.visible
        if (cursorVisible || effectiveInBounds) {
            onCursorPositionChanged?.invoke(cursorXNorm, cursorYNorm)
        }
        if (!relativeMouseForced && step.nextDelayMs > 0L) {
            scheduleDeferredReconcile(step.nextDelayMs, nowMs)
        } else {
            cancelDeferredReconcile()
        }

        if (overlayEnabled) {
            invalidateCursorDirty(forceShapeDirty = decodedBitmap != null)
        }
    }

    fun clearShapes() {
        cancelDeferredReconcile()
        shapeCache.clear()
        activeShapeHash = 0L
        cursorVisible = false
        lastLocalPredictionMs = 0L
        liveTransportRttMs = 0L
        hasAuthoritativeHostState = false
        latestHostVisible = false
        latestHostUpdateAtMs = Long.MIN_VALUE
        hasKnownInBoundsPosition = false
        hasEverHadInBoundsPosition = false
        hasUnflushedLocalInput = false
        hostMovedAfterPrediction = false
        lastLocalInputSeq = 0
        lastEchoedInputSeq = 0
        invalidateCursorDirty(forceShapeDirty = true)
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        hasPrevCursorRect = false
        lastInvalidatedWidth = 0
        lastInvalidatedHeight = 0
    }

    override fun onDetachedFromWindow() {
        cancelDeferredReconcile()
        super.onDetachedFromWindow()
    }

    private fun cancelDeferredReconcile() {
        if (deferredReconcileScheduled) {
            removeCallbacks(deferredReconcileRunnable)
            deferredReconcileScheduled = false
            deferredReconcileDueAtMs = 0L
        }
    }

    private fun scheduleDeferredReconcile(delayMs: Long, nowMs: Long = SystemClock.uptimeMillis()) {
        val safeDelay = delayMs.coerceAtLeast(1L)
        when (decideDeferredTimerTransition(deferredReconcileScheduled, deferredReconcileDueAtMs, nowMs, delayMs)) {
            DeferredTimerTransition.KEEP_EXISTING -> Unit
            DeferredTimerTransition.CANCEL -> cancelDeferredReconcile()
            DeferredTimerTransition.ARM_NEW -> {
                deferredReconcileScheduled = true
                deferredReconcileDueAtMs = nowMs + safeDelay
                postDelayed(deferredReconcileRunnable, safeDelay)
            }
            DeferredTimerTransition.RESCHEDULE_EARLIER -> {
                removeCallbacks(deferredReconcileRunnable)
                deferredReconcileScheduled = true
                deferredReconcileDueAtMs = nowMs + safeDelay
                postDelayed(deferredReconcileRunnable, safeDelay)
            }
        }
    }

    private fun computeCurrentCursorRectInto(out: Rect, w: Int, h: Int): Boolean {
        if (!overlayEnabled || !cursorVisible || w <= 0 || h <= 0) return false
        val cached = if (activeShapeHash != 0L) shapeCache[activeShapeHash] else null
        val usableShape = cached?.takeUnless { it.bitmap.isRecycled }
        val safeDensity = if (density.isFinite()) density.coerceIn(1f, 4f) else 1f
        val px = cursorXNorm.coerceIn(0f, 1f) * w.toFloat()
        val py = cursorYNorm.coerceIn(0f, 1f) * h.toFloat()
        val pad = ceil(2f * safeDensity).toInt().coerceAtLeast(2)

        val rawLeft: Float
        val rawTop: Float
        val rawRight: Float
        val rawBottom: Float
        if (usableShape != null) {
            val scale = computeCursorDrawScale(usableShape.width, usableShape.height, safeDensity)
            rawLeft = px - usableShape.hotX * scale
            rawTop = py - usableShape.hotY * scale
            rawRight = rawLeft + usableShape.width * scale
            rawBottom = rawTop + usableShape.height * scale
        } else {
            rawLeft = px
            rawTop = py
            rawRight = px + 10.3f * safeDensity
            rawBottom = py + 16.0f * safeDensity
        }

        val l = (floor(rawLeft).toInt() - pad).coerceIn(0, w)
        val t = (floor(rawTop).toInt() - pad).coerceIn(0, h)
        val r = (ceil(rawRight).toInt() + pad).coerceIn(0, w)
        val b = (ceil(rawBottom).toInt() + pad).coerceIn(0, h)
        if (r <= l || b <= t) return false
        out.set(l, t, r, b)
        return true
    }

    /**
     * Dirty-rect invalidation replacing full-screen 5MP `postInvalidateOnAnimation()`:
     * - Skips invalidation completely when visibility, pose, shape, and dimensions are unchanged.
     * - Computes `prevCursorRect U currCursorRect` in reusable `Rect` fields (zero heap allocs)
     *   and invalidates strictly that compact union rect.
     */
    private fun invalidateCursorDirty(forceShapeDirty: Boolean = false) {
        if (!overlayEnabled) return
        val effectiveVisible = cursorVisible
        val w = width
        val h = height
        if (!forceShapeDirty &&
            effectiveVisible == lastInvalidatedVisible &&
            (!effectiveVisible ||
                (cursorXNorm == lastInvalidatedXNorm &&
                    cursorYNorm == lastInvalidatedYNorm &&
                    activeShapeHash == lastInvalidatedShapeHash &&
                    w == lastInvalidatedWidth &&
                    h == lastInvalidatedHeight))
        ) {
            return
        }

        lastInvalidatedVisible = effectiveVisible
        lastInvalidatedXNorm = cursorXNorm
        lastInvalidatedYNorm = cursorYNorm
        lastInvalidatedShapeHash = activeShapeHash
        lastInvalidatedWidth = w
        lastInvalidatedHeight = h

        if (w <= 0 || h <= 0) {
            hasPrevCursorRect = false
            postInvalidateOnAnimation()
            return
        }

        val hasCurr = computeCurrentCursorRectInto(currCursorRect, w, h)
        val hasUnion = when {
            hasPrevCursorRect && hasCurr -> {
                dirtyRect.set(
                    minOf(prevCursorRect.left, currCursorRect.left),
                    minOf(prevCursorRect.top, currCursorRect.top),
                    maxOf(prevCursorRect.right, currCursorRect.right),
                    maxOf(prevCursorRect.bottom, currCursorRect.bottom)
                )
                true
            }
            hasCurr -> {
                dirtyRect.set(currCursorRect)
                true
            }
            hasPrevCursorRect -> {
                dirtyRect.set(prevCursorRect)
                true
            }
            else -> false
        }

        if (hasCurr) {
            prevCursorRect.set(currCursorRect)
            hasPrevCursorRect = true
        } else {
            hasPrevCursorRect = false
        }

        if (hasUnion) {
            @Suppress("DEPRECATION")
            invalidate(dirtyRect)
        }
    }

    private fun currentDeadzoneXNorm(): Float {
        val w = width
        if (w <= 0) return RECONCILE_STATIC_DEADZONE_NORM
        return (RECONCILE_STATIC_DEADZONE_DP * density / w.toFloat()).coerceIn(0.001f, 0.03f)
    }

    private fun currentDeadzoneYNorm(): Float {
        val h = height
        if (h <= 0) return RECONCILE_STATIC_DEADZONE_NORM
        return (RECONCILE_STATIC_DEADZONE_DP * density / h.toFloat()).coerceIn(0.001f, 0.03f)
    }

    private fun runDeferredReconcileTick() {
        deferredReconcileScheduled = false
        deferredReconcileDueAtMs = 0L
        if (!hasAuthoritativeHostState) return
        val nowMs = SystemClock.uptimeMillis()
        val step = stepDeferredReconcile(
            currentXNorm = cursorXNorm,
            currentYNorm = cursorYNorm,
            currentVisible = cursorVisible,
            hostVisible = latestHostVisible,
            hostXNorm = latestHostXNorm,
            hostYNorm = latestHostYNorm,
            lastLocalPredictionMs = lastLocalPredictionMs,
            nowMs = nowMs,
            liveRttMs = liveTransportRttMs,
            deadzoneXNorm = currentDeadzoneXNorm(),
            deadzoneYNorm = currentDeadzoneYNorm(),
            hostUpdateAtMs = latestHostUpdateAtMs,
            localInputSeq = lastLocalInputSeq,
            hostEchoSeq = if (hasUnflushedLocalInput) 0 else lastEchoedInputSeq,
            hostMovedAfterPrediction = hostMovedAfterPrediction
        )
        cursorXNorm = step.xNorm
        cursorYNorm = step.yNorm
        cursorVisible = if (relativeMouseForced) false else step.visible
        if (cursorVisible) {
            onCursorPositionChanged?.invoke(cursorXNorm, cursorYNorm)
        }
        if (!relativeMouseForced && step.nextDelayMs > 0L) {
            scheduleDeferredReconcile(step.nextDelayMs, nowMs)
        }
        if (overlayEnabled) {
            invalidateCursorDirty()
        }
    }

    override fun onDraw(canvas: Canvas) {
        if (!overlayEnabled || !cursorVisible) return
        val w = width
        val h = height
        if (w <= 0 || h <= 0) return

        val px = cursorXNorm * w.toFloat()
        val py = cursorYNorm * h.toFloat()

        val cached = if (activeShapeHash != 0L) shapeCache[activeShapeHash] else null
        if (cached != null && !cached.bitmap.isRecycled) {
            val scale = computeCursorDrawScale(cached.width, cached.height, density)
            val drawW = cached.width * scale
            val drawH = cached.height * scale
            val left = px - cached.hotX * scale
            val top = py - cached.hotY * scale
            dstRect.set(left, top, left + drawW, top + drawH)
            canvas.drawBitmap(cached.bitmap, null, dstRect, bitmapPaint)
        } else {
            canvas.save()
            canvas.translate(px, py)
            canvas.drawPath(arrowPath, arrowFillPaint)
            canvas.drawPath(arrowPath, arrowStrokePaint)
            canvas.restore()
        }
    }

    private fun rebuildArrowPath() {
        val s = density
        arrowPath.reset()
        arrowPath.moveTo(0f, 0f)
        arrowPath.lineTo(0f, 13.5f * s)
        arrowPath.lineTo(3.6f * s, 10.6f * s)
        arrowPath.lineTo(6.1f * s, 16.0f * s)
        arrowPath.lineTo(8.3f * s, 15.0f * s)
        arrowPath.lineTo(5.8f * s, 9.7f * s)
        arrowPath.lineTo(10.3f * s, 9.7f * s)
        arrowPath.close()
    }
}
