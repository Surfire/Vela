package app.vela.android.ui

import android.content.Context
import android.content.SharedPreferences
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.SessionUiState
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Edge to which the collapsed dock handle can snap.
 */
enum class DockHandleEdge(val prefKey: String) {
    BOTTOM("bottom"),
    TOP("top"),
    LEFT("left"),
    RIGHT("right");

    val isHorizontalEdge: Boolean
        get() = this == BOTTOM || this == TOP

    val isVerticalEdge: Boolean
        get() = this == LEFT || this == RIGHT

    companion object {
        fun fromPrefKey(raw: String?): DockHandleEdge =
            entries.firstOrNull { it.prefKey.equals(raw?.trim(), ignoreCase = true) } ?: BOTTOM
    }
}

/**
 * Edge + normalized position ratio along that edge, clamped to OS-safe zones.
 *
 * - Top/Bottom edges: free X ratio `0.15..0.85`
 * - Left/Right edges: free Y ratio `0.20..0.75`
 */
data class DockHandleAnchor(
    val edge: DockHandleEdge = DockHandleEdge.BOTTOM,
    val ratio: Float = 0.5f
) {
    fun clamped(): DockHandleAnchor = copy(ratio = clampRatioForEdge(edge, ratio))

    companion object {
        const val HORIZONTAL_MIN_RATIO = 0.15f
        const val HORIZONTAL_MAX_RATIO = 0.85f
        const val VERTICAL_MIN_RATIO = 0.20f
        const val VERTICAL_MAX_RATIO = 0.75f

        fun clampRatioForEdge(edge: DockHandleEdge, ratio: Float): Float {
            val safe = if (ratio.isFinite()) ratio else 0.5f
            return if (edge.isHorizontalEdge) {
                safe.coerceIn(HORIZONTAL_MIN_RATIO, HORIZONTAL_MAX_RATIO)
            } else {
                safe.coerceIn(VERTICAL_MIN_RATIO, VERTICAL_MAX_RATIO)
            }
        }

        fun load(context: Context, isPortrait: Boolean): DockHandleAnchor {
            val (edgeKey, ratio) = VelaAppPrefs.getDockHandleAnchorRaw(context, isPortrait)
            return DockHandleAnchor(DockHandleEdge.fromPrefKey(edgeKey), ratio).clamped()
        }

        internal fun load(prefs: SharedPreferences, isPortrait: Boolean): DockHandleAnchor {
            val (edgeKey, ratio) = VelaAppPrefs.getDockHandleAnchorRaw(prefs, isPortrait)
            return DockHandleAnchor(DockHandleEdge.fromPrefKey(edgeKey), ratio).clamped()
        }

        fun save(context: Context, isPortrait: Boolean, anchor: DockHandleAnchor) {
            val clamped = anchor.clamped()
            VelaAppPrefs.setDockHandleAnchorRaw(context, isPortrait, clamped.edge.prefKey, clamped.ratio)
        }

        internal fun save(prefs: SharedPreferences, isPortrait: Boolean, anchor: DockHandleAnchor) {
            val clamped = anchor.clamped()
            VelaAppPrefs.setDockHandleAnchorRaw(prefs, isPortrait, clamped.edge.prefKey, clamped.ratio)
        }
    }
}

/**
 * Snaps an arbitrary drag release point `(centerX, centerY)` inside a container of size
 * `(containerWidth, containerHeight)` to the nearest edge safe zone.
 */
fun snapAnchorToEdge(
    centerX: Float,
    centerY: Float,
    containerWidth: Float,
    containerHeight: Float
): DockHandleAnchor {
    if (!containerWidth.isFinite() || !containerHeight.isFinite() || containerWidth <= 0f || containerHeight <= 0f) {
        return DockHandleAnchor()
    }
    val x = centerX.coerceIn(0f, containerWidth)
    val y = centerY.coerceIn(0f, containerHeight)
    val distBottom = containerHeight - y
    val distTop = y
    val distLeft = x
    val distRight = containerWidth - x

    var bestEdge = DockHandleEdge.BOTTOM
    var bestDist = distBottom
    if (distTop < bestDist) {
        bestDist = distTop
        bestEdge = DockHandleEdge.TOP
    }
    if (distLeft < bestDist) {
        bestDist = distLeft
        bestEdge = DockHandleEdge.LEFT
    }
    if (distRight < bestDist) {
        bestEdge = DockHandleEdge.RIGHT
    }

    val rawRatio = if (bestEdge.isHorizontalEdge) {
        x / containerWidth
    } else {
        y / containerHeight
    }
    return DockHandleAnchor(edge = bestEdge, ratio = rawRatio).clamped()
}

/**
 * Selectable target inside the Quick Switcher scrub overlay (grouped into Hosts and Displays).
 */
sealed class QuickSwitcherItem {
    abstract val id: String
    abstract val title: String
    abstract val subtitle: String
    abstract val isActive: Boolean

    data class HostItem(
        val hostId: String,
        val hostName: String,
        val hostOs: String,
        val status: HostSlotStatus,
        override val isActive: Boolean
    ) : QuickSwitcherItem() {
        override val id: String = "host:$hostId"
        override val title: String = hostName
        override val subtitle: String = when {
            isActive -> "当前"
            status == HostSlotStatus.WARM_STANDBY -> "待机"
            status == HostSlotStatus.CONNECTING || status == HostSlotStatus.RECONNECTING -> "连接中"
            status == HostSlotStatus.DISCONNECTED -> "已断开"
            else -> "点击连接"
        }

        val osShortTag: String
            get() = when {
                hostOs.equals("windows", ignoreCase = true) -> "Win"
                hostOs.equals("macos", ignoreCase = true) || hostOs.equals("mac", ignoreCase = true) -> "Mac"
                else -> "PC"
            }
    }

    data class DisplayItem(
        val displayId: String,
        val displayName: String,
        override val isActive: Boolean,
        val isVirtual: Boolean
    ) : QuickSwitcherItem() {
        override val id: String = "display:$displayId"
        override val title: String = displayName
        override val subtitle: String = when {
            isActive -> "当前"
            isVirtual -> "自适应"
            else -> "物理屏"
        }
    }
}

/**
 * Builds the ordered list of Quick Switcher scrub items:
 * 1. Connected / warm-standby / saved hosts
 * 2. Active host displays (only when host advertised v0.6 `HostDisplaysUpdate`)
 */
fun buildQuickSwitcherItems(uiState: SessionUiState): List<QuickSwitcherItem> = buildList {
    if (uiState.connectedHosts.isNotEmpty()) {
        for (host in uiState.connectedHosts) {
            add(
                QuickSwitcherItem.HostItem(
                    hostId = host.hostId,
                    hostName = host.hostName,
                    hostOs = host.hostOs,
                    status = host.status,
                    isActive = host.isActive
                )
            )
        }
    } else if (uiState.activeHostId.isNotBlank() || uiState.hostName.isNotBlank()) {
        add(
            QuickSwitcherItem.HostItem(
                hostId = uiState.activeHostId.ifBlank { "active" },
                hostName = uiState.hostName,
                hostOs = uiState.hostOs,
                status = if (uiState.isConnected) HostSlotStatus.ACTIVE else HostSlotStatus.CONNECTING,
                isActive = true
            )
        )
    }

    if (uiState.hostSupportsDisplaySwitch && uiState.hostDisplays.isNotEmpty()) {
        for (display in uiState.hostDisplays) {
            add(
                QuickSwitcherItem.DisplayItem(
                    displayId = display.id,
                    displayName = display.displayLabel,
                    isActive = display.id == uiState.activeDisplayId,
                    isVirtual = display.isVirtual
                )
            )
        }
    }
}

/**
 * Pure scrub hit-index mapper for the Quick Switcher bar.
 *
 * Returns `null` when the finger has returned to the edge cancel zone (`inwardDepthPx < cancelThresholdPx`)
 * or when [itemCount] <= 0. Otherwise maps [pointerAxisPx] across `[barStartPx, barStartPx + barSpanPx]`
 * to `[0, itemCount - 1]`.
 */
fun resolveScrubIndex(
    pointerAxisPx: Float,
    barStartPx: Float,
    barSpanPx: Float,
    inwardDepthPx: Float,
    cancelThresholdPx: Float,
    itemCount: Int
): Int? {
    if (itemCount <= 0 || barSpanPx <= 0f || !pointerAxisPx.isFinite() || !inwardDepthPx.isFinite()) {
        return null
    }
    if (inwardDepthPx < cancelThresholdPx) {
        return null
    }
    val fraction = ((pointerAxisPx - barStartPx) / barSpanPx).coerceIn(0f, 0.9999f)
    return (fraction * itemCount).toInt().coerceIn(0, itemCount - 1)
}

/**
 * Interaction mode of the redesigned collapsed dock handle.
 */
enum class CollapsedHandleGestureMode {
    IDLE,
    PRESSING,
    DRAGGING_REPOSITION,
    SPACE_SWIPED,
    SCRUBBING_SWITCHER
}

/**
 * Density-scaled gesture thresholds (defaults match A2 spec at density = 1f).
 */
data class CollapsedHandleGestureThresholds(
    val tapSlopPx: Float,
    val tapMaxDurationMs: Long = TAP_MAX_DURATION_MS,
    val longPressDelayMs: Long = LONG_PRESS_DELAY_MS,
    val alongEdgeSwipePx: Float,
    val inwardOpenPx: Float,
    val inwardCancelPx: Float
) {
    companion object {
        const val TAP_SLOP_DP = 12f
        const val TAP_MAX_DURATION_MS = 400L
        const val LONG_PRESS_DELAY_MS = 450L
        const val ALONG_EDGE_SWIPE_DP = 36f
        const val INWARD_OPEN_DP = 28f
        const val INWARD_CANCEL_DP = 16f
        const val AUTO_DIM_DELAY_MS = 3_000L
        const val DIMMED_ALPHA = 0.26f
        const val ACTIVE_ALPHA = 1.0f

        fun forDensity(density: Float): CollapsedHandleGestureThresholds {
            val d = density.coerceAtLeast(0.5f)
            return CollapsedHandleGestureThresholds(
                tapSlopPx = TAP_SLOP_DP * d,
                tapMaxDurationMs = TAP_MAX_DURATION_MS,
                longPressDelayMs = LONG_PRESS_DELAY_MS,
                alongEdgeSwipePx = ALONG_EDGE_SWIPE_DP * d,
                inwardOpenPx = INWARD_OPEN_DP * d,
                inwardCancelPx = INWARD_CANCEL_DP * d
            )
        }
    }
}

sealed class CollapsedHandleGestureEvent {
    data object None : CollapsedHandleGestureEvent()
    data object EnteredRepositionDrag : CollapsedHandleGestureEvent()
    data class DragMoved(val x: Float, val y: Float) : CollapsedHandleGestureEvent()
    data class RepositionCommitted(val anchor: DockHandleAnchor) : CollapsedHandleGestureEvent()
    data object TapExpandDock : CollapsedHandleGestureEvent()
    data class SwitchSpace(val direction: Int) : CollapsedHandleGestureEvent()
    data class SwitcherScrubUpdated(
        val selectedIndex: Int?,
        val inCancelZone: Boolean
    ) : CollapsedHandleGestureEvent()
    data class SwitcherCommitted(val selectedIndex: Int) : CollapsedHandleGestureEvent()
    data object SwitcherCancelled : CollapsedHandleGestureEvent()
    data object Cancelled : CollapsedHandleGestureEvent()
}

/**
 * Pure JVM-testable gesture state machine for the collapsed dock handle covering:
 * 1. Tap (`< 12dp`, `< 400ms`) -> expand dock
 * 2. Long-press (`450ms`, `< 12dp`) -> drag reposition & nearest edge snap
 * 3. Along-edge swipe (`> 36dp` & dominant axis) -> switch macOS/Windows Space
 * 4. Inward swipe (`> 28dp` & dominant inward axis) -> scrub Quick Switcher & release to switch
 *    (or drag back to edge cancel zone `< 16dp` to cancel cleanly)
 */
class CollapsedHandleGestureStateMachine(
    private val thresholds: CollapsedHandleGestureThresholds
) {
    var mode: CollapsedHandleGestureMode = CollapsedHandleGestureMode.IDLE
        private set

    var selectedScrubIndex: Int? = null
        private set

    private var activeEdge: DockHandleEdge = DockHandleEdge.BOTTOM
    private var downX: Float = 0f
    private var downY: Float = 0f
    private var lastX: Float = 0f
    private var lastY: Float = 0f
    private var downTimeMs: Long = 0L

    fun onPointerDown(x: Float, y: Float, timeMs: Long, edge: DockHandleEdge) {
        mode = CollapsedHandleGestureMode.PRESSING
        activeEdge = edge
        downX = x
        downY = y
        lastX = x
        lastY = y
        downTimeMs = timeMs
        selectedScrubIndex = null
    }

    fun onLongPressTimeout(timeMs: Long): CollapsedHandleGestureEvent {
        if (mode != CollapsedHandleGestureMode.PRESSING) return CollapsedHandleGestureEvent.None
        if (timeMs - downTimeMs < thresholds.longPressDelayMs) return CollapsedHandleGestureEvent.None
        val dist = hypot(lastX - downX, lastY - downY)
        if (dist >= thresholds.tapSlopPx) return CollapsedHandleGestureEvent.None
        mode = CollapsedHandleGestureMode.DRAGGING_REPOSITION
        return CollapsedHandleGestureEvent.EnteredRepositionDrag
    }

    fun onPointerMove(
        x: Float,
        y: Float,
        barStartPx: Float,
        barSpanPx: Float,
        itemCount: Int
    ): CollapsedHandleGestureEvent {
        lastX = x
        lastY = y
        val dx = x - downX
        val dy = y - downY
        val (inwardPx, alongPx) = decomposeAxisDeltas(activeEdge, dx, dy)
        val pointerAxisPx = if (activeEdge.isHorizontalEdge) x else y

        return when (mode) {
            CollapsedHandleGestureMode.IDLE,
            CollapsedHandleGestureMode.SPACE_SWIPED -> CollapsedHandleGestureEvent.None

            CollapsedHandleGestureMode.DRAGGING_REPOSITION -> {
                CollapsedHandleGestureEvent.DragMoved(x, y)
            }

            CollapsedHandleGestureMode.PRESSING -> {
                if (itemCount > 0 && inwardPx >= thresholds.inwardOpenPx && inwardPx > abs(alongPx)) {
                    mode = CollapsedHandleGestureMode.SCRUBBING_SWITCHER
                    val idx = resolveScrubIndex(
                        pointerAxisPx = pointerAxisPx,
                        barStartPx = barStartPx,
                        barSpanPx = barSpanPx,
                        inwardDepthPx = inwardPx,
                        cancelThresholdPx = thresholds.inwardCancelPx,
                        itemCount = itemCount
                    )
                    selectedScrubIndex = idx
                    CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                        selectedIndex = idx,
                        inCancelZone = idx == null
                    )
                } else if (abs(alongPx) >= thresholds.alongEdgeSwipePx && abs(alongPx) > abs(inwardPx)) {
                    mode = CollapsedHandleGestureMode.SPACE_SWIPED
                    val direction = if (alongPx < 0f) +1 else -1
                    CollapsedHandleGestureEvent.SwitchSpace(direction)
                } else {
                    CollapsedHandleGestureEvent.None
                }
            }

            CollapsedHandleGestureMode.SCRUBBING_SWITCHER -> {
                val idx = resolveScrubIndex(
                    pointerAxisPx = pointerAxisPx,
                    barStartPx = barStartPx,
                    barSpanPx = barSpanPx,
                    inwardDepthPx = inwardPx,
                    cancelThresholdPx = thresholds.inwardCancelPx,
                    itemCount = itemCount
                )
                selectedScrubIndex = idx
                CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                    selectedIndex = idx,
                    inCancelZone = idx == null
                )
            }
        }
    }

    fun onPointerUp(
        x: Float,
        y: Float,
        timeMs: Long,
        containerWidth: Float,
        containerHeight: Float
    ): CollapsedHandleGestureEvent {
        lastX = x
        lastY = y
        val event = when (mode) {
            CollapsedHandleGestureMode.PRESSING -> {
                val dist = hypot(x - downX, y - downY)
                val duration = timeMs - downTimeMs
                if (dist < thresholds.tapSlopPx && duration in 0L until thresholds.tapMaxDurationMs) {
                    CollapsedHandleGestureEvent.TapExpandDock
                } else {
                    CollapsedHandleGestureEvent.Cancelled
                }
            }

            CollapsedHandleGestureMode.DRAGGING_REPOSITION -> {
                val snapped = snapAnchorToEdge(
                    centerX = x,
                    centerY = y,
                    containerWidth = containerWidth,
                    containerHeight = containerHeight
                )
                CollapsedHandleGestureEvent.RepositionCommitted(snapped)
            }

            CollapsedHandleGestureMode.SCRUBBING_SWITCHER -> {
                val idx = selectedScrubIndex
                if (idx != null) {
                    CollapsedHandleGestureEvent.SwitcherCommitted(idx)
                } else {
                    CollapsedHandleGestureEvent.SwitcherCancelled
                }
            }

            CollapsedHandleGestureMode.SPACE_SWIPED,
            CollapsedHandleGestureMode.IDLE -> CollapsedHandleGestureEvent.None
        }
        reset()
        return event
    }

    fun onPointerCancel(): CollapsedHandleGestureEvent {
        val wasScrubbing = mode == CollapsedHandleGestureMode.SCRUBBING_SWITCHER
        reset()
        return if (wasScrubbing) {
            CollapsedHandleGestureEvent.SwitcherCancelled
        } else {
            CollapsedHandleGestureEvent.Cancelled
        }
    }

    private fun reset() {
        mode = CollapsedHandleGestureMode.IDLE
        selectedScrubIndex = null
    }

    companion object {
        internal fun decomposeAxisDeltas(edge: DockHandleEdge, dx: Float, dy: Float): Pair<Float, Float> =
            when (edge) {
                DockHandleEdge.BOTTOM -> (-dy) to dx
                DockHandleEdge.TOP -> dy to dx
                DockHandleEdge.LEFT -> dx to dy
                DockHandleEdge.RIGHT -> (-dx) to dy
            }
    }
}
