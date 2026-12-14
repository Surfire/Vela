package app.vela.android.ui

import android.content.Context
import android.content.SharedPreferences
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.SessionUiState
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt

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
 * Selectable target inside the full-screen Mission Control Quick Switcher carousel.
 *
 * Every card represents one distinct selectable screen (either one of the active host's displays
 * or another connected / warm-standby / saved host).
 */
sealed class QuickSwitcherItem {
    abstract val id: String
    abstract val previewKey: String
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
        override val previewKey: String = "host:$hostId"
        override val title: String = hostName
        override val subtitle: String = when {
            isActive -> "$osShortTag · 当前"
            status == HostSlotStatus.WARM_STANDBY -> "$osShortTag · 待机秒切"
            status == HostSlotStatus.CONNECTING || status == HostSlotStatus.RECONNECTING -> "$osShortTag · 连接中"
            status == HostSlotStatus.DISCONNECTED -> "$osShortTag · 已断开"
            else -> "$osShortTag · 松手连接"
        }

        val osShortTag: String
            get() = when {
                hostOs.equals("windows", ignoreCase = true) -> "Win"
                hostOs.equals("macos", ignoreCase = true) || hostOs.equals("mac", ignoreCase = true) -> "Mac"
                else -> "PC"
            }
    }

    data class DisplayItem(
        val hostId: String,
        val displayId: String,
        val displayName: String,
        override val isActive: Boolean,
        val isVirtual: Boolean,
        val isPrimary: Boolean = false,
        val width: Int = 0,
        val height: Int = 0,
        val hostName: String = "",
        val hostOs: String = "",
        val hostStatus: HostSlotStatus = HostSlotStatus.ACTIVE,
        val showHostPrefix: Boolean = false
    ) : QuickSwitcherItem() {
        override val id: String = "display:$hostId:$displayId"
        override val previewKey: String = "display:$hostId:$displayId"
        override val title: String
            get() = if (showHostPrefix && hostName.isNotBlank()) "$hostName · $displayName" else displayName

        val osShortTag: String
            get() = when {
                hostOs.equals("windows", ignoreCase = true) -> "Win"
                hostOs.equals("macos", ignoreCase = true) || hostOs.equals("mac", ignoreCase = true) -> "Mac"
                else -> "PC"
            }

        val displayKindTag: String
            get() = when {
                isVirtual || displayId == "virtual" -> "虚拟副屏"
                isPrimary || displayId == "primary" -> "实体主屏"
                else -> "副屏"
            }

        override val subtitle: String
            get() {
                val res = if (width > 0 && height > 0) "${width}×${height}" else ""
                return when {
                    isActive && res.isNotEmpty() -> "当前 · $res"
                    showHostPrefix && hostStatus == HostSlotStatus.WARM_STANDBY && res.isNotEmpty() -> "待机秒切 · $res"
                    showHostPrefix && hostStatus == HostSlotStatus.WARM_STANDBY -> "待机秒切 · $displayKindTag"
                    res.isNotEmpty() -> "$displayKindTag · $res"
                    isActive -> "当前 · $displayKindTag"
                    else -> displayKindTag
                }
            }
    }
}

/**
 * Builds the deduplicated list of Quick Switcher carousel cards:
 * - Expands EVERY connected (`ACTIVE` or `WARM_STANDBY`) v0.6 host into its individual display
 *   cards (`DisplayItem`) so switching to another host (including a legacy v0.5 host) NEVER hides
 *   a warm-standby host's virtual or physical screens behind an extra step.
 * - Eliminates duplicate "host + display" cards for expanded hosts, while tagging multi-host
 *   display cards with `showHostPrefix = true` so users distinguish Mac vs Windows screens at a glance.
 * - Legacy v0.5, connecting, reconnecting, disconnected, and saved hosts render as single `HostItem`s.
 */
fun buildQuickSwitcherItems(uiState: SessionUiState): List<QuickSwitcherItem> = buildList {
    val activeHostId = uiState.activeHostId.ifBlank {
        uiState.connectedHosts.firstOrNull { it.isActive }?.hostId ?: "active"
    }

    if (uiState.connectedHosts.isNotEmpty()) {
        val isMultiHost = uiState.connectedHosts.size > 1
        for (host in uiState.connectedHosts) {
            val isHostActive = host.isActive || (activeHostId.isNotBlank() && host.hostId == activeHostId)
            val expandableDisplays = if (isHostActive) {
                if (uiState.hostSupportsDisplaySwitch) {
                    uiState.hostDisplays.ifEmpty { host.displays }
                } else {
                    emptyList()
                }
            } else {
                if (host.supportsV06Controls && host.status == HostSlotStatus.WARM_STANDBY) {
                    host.displays
                } else {
                    emptyList()
                }
            }

            if (expandableDisplays.isNotEmpty()) {
                val resolvedActiveDisplayId = if (isHostActive) {
                    uiState.activeDisplayId.ifBlank { host.activeDisplayId }
                } else {
                    ""
                }
                val activeDisplayMatchesAny = isHostActive &&
                    expandableDisplays.any { it.id == resolvedActiveDisplayId }
                expandableDisplays.forEachIndexed { idx, display ->
                    val isCurrentDisplay = isHostActive && if (activeDisplayMatchesAny) {
                        display.id == resolvedActiveDisplayId
                    } else {
                        idx == 0
                    }
                    add(
                        QuickSwitcherItem.DisplayItem(
                            hostId = host.hostId,
                            displayId = display.id,
                            displayName = display.displayLabel,
                            isActive = isCurrentDisplay,
                            isVirtual = display.isVirtual,
                            isPrimary = display.isPrimary,
                            width = display.width,
                            height = display.height,
                            hostName = host.hostName,
                            hostOs = host.hostOs,
                            hostStatus = host.status,
                            showHostPrefix = isMultiHost
                        )
                    )
                }
            } else {
                add(
                    QuickSwitcherItem.HostItem(
                        hostId = host.hostId,
                        hostName = host.hostName,
                        hostOs = host.hostOs,
                        status = host.status,
                        isActive = isHostActive
                    )
                )
            }
        }
    } else if (uiState.hostSupportsDisplaySwitch && uiState.hostDisplays.isNotEmpty()) {
        val activeDisplayMatchesAny = uiState.hostDisplays.any { it.id == uiState.activeDisplayId }
        uiState.hostDisplays.forEachIndexed { idx, display ->
            val isCurrentDisplay = if (activeDisplayMatchesAny) {
                display.id == uiState.activeDisplayId
            } else {
                idx == 0
            }
            add(
                QuickSwitcherItem.DisplayItem(
                    hostId = activeHostId,
                    displayId = display.id,
                    displayName = display.displayLabel,
                    isActive = isCurrentDisplay,
                    isVirtual = display.isVirtual,
                    isPrimary = display.isPrimary,
                    width = display.width,
                    height = display.height,
                    hostName = uiState.hostName,
                    hostOs = uiState.hostOs,
                    hostStatus = if (uiState.isConnected) HostSlotStatus.ACTIVE else HostSlotStatus.CONNECTING,
                    showHostPrefix = false
                )
            )
        }
    } else if (uiState.activeHostId.isNotBlank() || uiState.hostName.isNotBlank()) {
        add(
            QuickSwitcherItem.HostItem(
                hostId = activeHostId,
                hostName = uiState.hostName,
                hostOs = uiState.hostOs,
                status = if (uiState.isConnected) HostSlotStatus.ACTIVE else HostSlotStatus.CONNECTING,
                isActive = true
            )
        )
    }
}

/**
 * Returns the carousel index of the currently active screen so relative scrubbing always anchors
 * at the active card (never snapping unexpectedly to index 0 or `lastIndex`).
 */
fun activeQuickSwitcherIndex(items: List<QuickSwitcherItem>): Int =
    items.indexOfFirst { it.isActive }.takeIf { it >= 0 } ?: 0

/**
 * Continuous 1:1 relative finger-tracked carousel scrub state.
 */
data class RelativeScrubState(
    val continuousIndex: Float,
    val selectedIndex: Int?,
    val inCancelZone: Boolean
)

/**
 * Pure 1:1 relative thumb-tracked carousel mapper anchored at [initialIndex] when scrubbing begins.
 *
 * Guarantees full reachability to both ends (`0` and `itemCount - 1`) before the thumb hits either
 * screen bezel by dynamically capping each side's step size to `availSide / stepsOnSide` whenever
 * [containerAxisSpanPx] > 0, while preserving a comfortable [stepPx] cap when plenty of room exists.
 */
fun computeRelativeScrubState(
    pointerAxisPx: Float,
    anchorAxisPx: Float,
    initialIndex: Int,
    stepPx: Float,
    inwardDepthPx: Float,
    cancelThresholdPx: Float,
    itemCount: Int,
    containerAxisSpanPx: Float = 0f,
    edgeMarginPx: Float = 0f,
    minStepPx: Float = 18f
): RelativeScrubState {
    if (
        itemCount <= 0 ||
        stepPx <= 0f ||
        !pointerAxisPx.isFinite() ||
        !anchorAxisPx.isFinite() ||
        !inwardDepthPx.isFinite() ||
        !stepPx.isFinite()
    ) {
        return RelativeScrubState(
            continuousIndex = 0f,
            selectedIndex = null,
            inCancelZone = true
        )
    }
    val maxIdx = itemCount - 1
    val clampedInitial = initialIndex.coerceIn(0, maxIdx)
    val delta = pointerAxisPx - anchorAxisPx
    val safeMinStep = minStepPx.coerceIn(1f, stepPx)
    val effectiveStep = if (containerAxisSpanPx.isFinite() && containerAxisSpanPx > 0f) {
        val margin = edgeMarginPx.coerceIn(0f, containerAxisSpanPx * 0.25f)
        if (delta >= 0f) {
            val stepsPos = maxIdx - clampedInitial
            if (stepsPos > 0) {
                val availPos = (containerAxisSpanPx - margin - anchorAxisPx).coerceAtLeast(safeMinStep)
                minOf(stepPx, availPos / stepsPos.toFloat()).coerceAtLeast(safeMinStep)
            } else {
                stepPx
            }
        } else {
            val stepsNeg = clampedInitial
            if (stepsNeg > 0) {
                val availNeg = (anchorAxisPx - margin).coerceAtLeast(safeMinStep)
                minOf(stepPx, availNeg / stepsNeg.toFloat()).coerceAtLeast(safeMinStep)
            } else {
                stepPx
            }
        }
    } else {
        stepPx
    }
    val continuous = (clampedInitial.toFloat() + delta / effectiveStep).coerceIn(0f, maxIdx.toFloat())
    val inCancelZone = inwardDepthPx < cancelThresholdPx
    val selected = if (inCancelZone) null else continuous.roundToInt().coerceIn(0, maxIdx)
    return RelativeScrubState(
        continuousIndex = continuous,
        selectedIndex = selected,
        inCancelZone = inCancelZone
    )
}

/**
 * Interaction mode of the redesigned collapsed dock handle.
 */
enum class CollapsedHandleGestureMode {
    IDLE,
    PRESSING,
    DRAGGING_REPOSITION,
    SPACE_SWIPED,
    SCRUBBING_SWITCHER,
    MISSION_CONTROL_TRIGGERED
}

/**
 * Inward swipe behavior for the collapsed handle and expanded dock bar:
 * - [QUICK_SWITCHER]: opens the 1:1 Mission Control CoverFlow Quick Switcher scrub (with optional
 *   single-target Mission Control fallback when `allowMissionControlFallback = true`).
 * - [MISSION_CONTROL_QUICK_SWIPE]: inward swipe immediately triggers Mission Control / Task View.
 */
enum class CollapsedHandleInwardActionMode {
    QUICK_SWITCHER,
    MISSION_CONTROL_QUICK_SWIPE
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
    val inwardCancelPx: Float,
    val scrubStepPortraitPx: Float = SCRUB_STEP_PORTRAIT_DP,
    val scrubStepLandscapePx: Float = SCRUB_STEP_LANDSCAPE_DP,
    val scrubEdgeMarginPx: Float = SCRUB_EDGE_MARGIN_DP,
    val scrubMinStepPx: Float = SCRUB_MIN_STEP_DP,
    val missionControlQuickFlickPx: Float = MISSION_CONTROL_QUICK_FLICK_DP,
    val quickFlickMaxDurationMs: Long = QUICK_FLICK_MAX_DURATION_MS
) {
    fun scrubStepPx(isLandscape: Boolean): Float =
        if (isLandscape) scrubStepLandscapePx else scrubStepPortraitPx

    companion object {
        const val TAP_SLOP_DP = 12f
        const val TAP_MAX_DURATION_MS = 400L
        const val LONG_PRESS_DELAY_MS = 450L
        const val ALONG_EDGE_SWIPE_DP = 36f
        const val INWARD_OPEN_DP = 28f
        const val INWARD_CANCEL_DP = 16f
        const val SCRUB_STEP_PORTRAIT_DP = 52f
        const val SCRUB_STEP_LANDSCAPE_DP = 68f
        const val SCRUB_EDGE_MARGIN_DP = 32f
        const val SCRUB_MIN_STEP_DP = 18f
        const val MISSION_CONTROL_QUICK_FLICK_DP = 72f
        const val QUICK_FLICK_MAX_DURATION_MS = 220L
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
                inwardCancelPx = INWARD_CANCEL_DP * d,
                scrubStepPortraitPx = SCRUB_STEP_PORTRAIT_DP * d,
                scrubStepLandscapePx = SCRUB_STEP_LANDSCAPE_DP * d,
                scrubEdgeMarginPx = SCRUB_EDGE_MARGIN_DP * d,
                scrubMinStepPx = SCRUB_MIN_STEP_DP * d,
                missionControlQuickFlickPx = MISSION_CONTROL_QUICK_FLICK_DP * d,
                quickFlickMaxDurationMs = QUICK_FLICK_MAX_DURATION_MS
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
    data object TriggerMissionControl : CollapsedHandleGestureEvent()
    data class SwitcherScrubUpdated(
        val continuousIndex: Float,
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
 * 4. Inward swipe (`> 28dp` & dominant inward axis) -> open full-screen Mission Control carousel
 *    anchored at `initialIndex` (active screen), scrub 1:1 horizontally with thumb delta, and
 *    release to switch (or drag back to edge cancel zone `< 16dp` to cancel cleanly).
 *    When [inwardActionMode] is [CollapsedHandleInwardActionMode.MISSION_CONTROL_QUICK_SWIPE],
 *    or when [allowMissionControlFallback] is enabled and `itemCount <= 1`, inward swipe emits
 *    [CollapsedHandleGestureEvent.TriggerMissionControl]. When [quickFlickMissionControlEnabled]
 *    is enabled with `itemCount > 1`, a fast straight deep inward flick without scrubbing to
 *    another card also emits [CollapsedHandleGestureEvent.TriggerMissionControl] on release.
 */
class CollapsedHandleGestureStateMachine(
    private val thresholds: CollapsedHandleGestureThresholds,
    private val inwardActionMode: CollapsedHandleInwardActionMode = CollapsedHandleInwardActionMode.QUICK_SWITCHER,
    private val allowMissionControlFallback: Boolean = false,
    private val quickFlickMissionControlEnabled: Boolean = false
) {
    var mode: CollapsedHandleGestureMode = CollapsedHandleGestureMode.IDLE
        private set

    var selectedScrubIndex: Int? = null
        private set

    var continuousScrubIndex: Float = 0f
        private set

    private var activeEdge: DockHandleEdge = DockHandleEdge.BOTTOM
    private var downX: Float = 0f
    private var downY: Float = 0f
    private var lastX: Float = 0f
    private var lastY: Float = 0f
    private var downTimeMs: Long = 0L
    private var scrubOriginAxis: Float = 0f
    private var scrubInitialIndex: Int = 0
    private var maxAlongFromScrubOriginPx: Float = 0f
    private var lastInwardPx: Float = 0f

    fun onPointerDown(x: Float, y: Float, timeMs: Long, edge: DockHandleEdge) {
        mode = CollapsedHandleGestureMode.PRESSING
        activeEdge = edge
        downX = x
        downY = y
        lastX = x
        lastY = y
        downTimeMs = timeMs
        scrubOriginAxis = if (edge.isHorizontalEdge) x else y
        scrubInitialIndex = 0
        maxAlongFromScrubOriginPx = 0f
        lastInwardPx = 0f
        continuousScrubIndex = 0f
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
        initialIndex: Int,
        stepPx: Float,
        itemCount: Int,
        containerWidth: Float = 0f,
        containerHeight: Float = 0f
    ): CollapsedHandleGestureEvent {
        lastX = x
        lastY = y
        val dx = x - downX
        val dy = y - downY
        val (inwardPx, alongPx) = decomposeAxisDeltas(activeEdge, dx, dy)
        // Scrub along the axis orthogonal to the docked edge's inward/cancel axis:
        // - Top/Bottom docked -> horizontal X (zero conflict with vertical cancel zone)
        // - Left/Right docked -> vertical Y (zero conflict with horizontal cancel zone)
        val scrubPointerAxis = if (activeEdge.isHorizontalEdge) x else y
        val containerAxisSpan = if (activeEdge.isHorizontalEdge) containerWidth else containerHeight

        return when (mode) {
            CollapsedHandleGestureMode.IDLE,
            CollapsedHandleGestureMode.SPACE_SWIPED,
            CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED -> CollapsedHandleGestureEvent.None

            CollapsedHandleGestureMode.DRAGGING_REPOSITION -> {
                CollapsedHandleGestureEvent.DragMoved(x, y)
            }

            CollapsedHandleGestureMode.PRESSING -> {
                // Only horizontal edges (BOTTOM / TOP) accept inward swipe (Quick Switcher / Mission Control).
                // Side edges (LEFT / RIGHT) never hijack Android 10+ horizontal edge-Back gestures;
                // they keep tap-to-expand, long-press reposition, and vertical along-edge Space switching.
                val isInwardSwipe = activeEdge.isHorizontalEdge &&
                    inwardPx >= thresholds.inwardOpenPx &&
                    inwardPx > abs(alongPx)
                val isAlongSwipe = abs(alongPx) >= thresholds.alongEdgeSwipePx && abs(alongPx) > abs(inwardPx)
                when {
                    isInwardSwipe && (
                        inwardActionMode == CollapsedHandleInwardActionMode.MISSION_CONTROL_QUICK_SWIPE ||
                            (allowMissionControlFallback && itemCount <= 1)
                        ) -> {
                        mode = CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED
                        CollapsedHandleGestureEvent.TriggerMissionControl
                    }
                    isInwardSwipe && itemCount > 0 -> {
                        mode = CollapsedHandleGestureMode.SCRUBBING_SWITCHER
                        scrubOriginAxis = scrubPointerAxis
                        scrubInitialIndex = initialIndex.coerceIn(0, itemCount - 1)
                        maxAlongFromScrubOriginPx = 0f
                        lastInwardPx = inwardPx
                        val state = computeRelativeScrubState(
                            pointerAxisPx = scrubPointerAxis,
                            anchorAxisPx = scrubOriginAxis,
                            initialIndex = scrubInitialIndex,
                            stepPx = stepPx,
                            inwardDepthPx = inwardPx,
                            cancelThresholdPx = thresholds.inwardCancelPx,
                            itemCount = itemCount,
                            containerAxisSpanPx = containerAxisSpan,
                            edgeMarginPx = thresholds.scrubEdgeMarginPx,
                            minStepPx = thresholds.scrubMinStepPx
                        )
                        continuousScrubIndex = state.continuousIndex
                        selectedScrubIndex = state.selectedIndex
                        CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                            continuousIndex = state.continuousIndex,
                            selectedIndex = state.selectedIndex,
                            inCancelZone = state.inCancelZone
                        )
                    }
                    isAlongSwipe -> {
                        mode = CollapsedHandleGestureMode.SPACE_SWIPED
                        val direction = if (alongPx < 0f) +1 else -1
                        CollapsedHandleGestureEvent.SwitchSpace(direction)
                    }
                    else -> CollapsedHandleGestureEvent.None
                }
            }

            CollapsedHandleGestureMode.SCRUBBING_SWITCHER -> {
                lastInwardPx = inwardPx
                val alongFromOrigin = abs(scrubPointerAxis - scrubOriginAxis)
                if (alongFromOrigin > maxAlongFromScrubOriginPx) {
                    maxAlongFromScrubOriginPx = alongFromOrigin
                }
                val state = computeRelativeScrubState(
                    pointerAxisPx = scrubPointerAxis,
                    anchorAxisPx = scrubOriginAxis,
                    initialIndex = scrubInitialIndex,
                    stepPx = stepPx,
                    inwardDepthPx = inwardPx,
                    cancelThresholdPx = thresholds.inwardCancelPx,
                    itemCount = itemCount,
                    containerAxisSpanPx = containerAxisSpan,
                    edgeMarginPx = thresholds.scrubEdgeMarginPx,
                    minStepPx = thresholds.scrubMinStepPx
                )
                continuousScrubIndex = state.continuousIndex
                selectedScrubIndex = state.selectedIndex
                CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                    continuousIndex = state.continuousIndex,
                    selectedIndex = state.selectedIndex,
                    inCancelZone = state.inCancelZone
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
                val (inwardUpPx, _) = decomposeAxisDeltas(activeEdge, x - downX, y - downY)
                val upAxis = if (activeEdge.isHorizontalEdge) x else y
                val peakAlong = maxOf(maxAlongFromScrubOriginPx, abs(upAxis - scrubOriginAxis))
                val peakInward = maxOf(lastInwardPx, inwardUpPx)
                val duration = timeMs - downTimeMs
                val idx = selectedScrubIndex
                val isQuickFlickMissionControl = quickFlickMissionControlEnabled &&
                    idx != null &&
                    idx == scrubInitialIndex &&
                    inwardUpPx >= thresholds.inwardCancelPx &&
                    peakInward >= thresholds.missionControlQuickFlickPx &&
                    peakAlong < thresholds.tapSlopPx * 2f &&
                    duration in 1L..thresholds.quickFlickMaxDurationMs
                when {
                    isQuickFlickMissionControl -> CollapsedHandleGestureEvent.TriggerMissionControl
                    idx != null -> CollapsedHandleGestureEvent.SwitcherCommitted(idx)
                    else -> CollapsedHandleGestureEvent.SwitcherCancelled
                }
            }

            CollapsedHandleGestureMode.SPACE_SWIPED,
            CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED,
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
        continuousScrubIndex = 0f
        maxAlongFromScrubOriginPx = 0f
        lastInwardPx = 0f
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

/**
 * Shared live scrub UI snapshot driving the full-screen [QuickSwitcherOverlay] from either
 * the collapsed dock handle or the expanded bottom dock bar.
 */
data class QuickSwitcherScrubUiState(
    val continuousIndex: Float,
    val selectedIndex: Int?,
    val inCancelZone: Boolean
)

/**
 * Pure JVM-testable gesture state machine for the **expanded** bottom dock bar:
 * - Taps (`< thresholds`) stay unlatched (`isGestureLatched == false`) so child icon buttons
 *   receive 100% native clicks with zero delay.
 * - Upward swipe (`-dy >= inwardOpenPx` & dominant vertical) latches `SCRUBBING_SWITCHER`,
 *   opening the full-screen Mission Control CoverFlow carousel anchored at the active screen
 *   with 1:1 horizontal thumb scrub and bottom cancel-zone abort (`-dy < inwardCancelPx`).
 * - Horizontal swipe (`|dx| >= expandedSpaceSwipePx` & dominant horizontal) latches
 *   `SPACE_SWIPED` and emits `SwitchSpace(+1 / -1)`.
 */
class ExpandedDockGestureStateMachine(
    private val thresholds: CollapsedHandleGestureThresholds,
    private val horizontalSpaceSwipePx: Float = thresholds.alongEdgeSwipePx * (48f / CollapsedHandleGestureThresholds.ALONG_EDGE_SWIPE_DP),
    private val inwardActionMode: CollapsedHandleInwardActionMode = CollapsedHandleInwardActionMode.QUICK_SWITCHER,
    private val allowMissionControlFallback: Boolean = false,
    private val quickFlickMissionControlEnabled: Boolean = false
) {
    var mode: CollapsedHandleGestureMode = CollapsedHandleGestureMode.IDLE
        private set

    var selectedScrubIndex: Int? = null
        private set

    var continuousScrubIndex: Float = 0f
        private set

    val isGestureLatched: Boolean
        get() = mode == CollapsedHandleGestureMode.SCRUBBING_SWITCHER ||
            mode == CollapsedHandleGestureMode.SPACE_SWIPED ||
            mode == CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED

    private var downX: Float = 0f
    private var downY: Float = 0f
    private var downTimeMs: Long = 0L
    private var scrubOriginX: Float = 0f
    private var scrubInitialIndex: Int = 0
    private var maxAlongFromScrubOriginPx: Float = 0f
    private var lastInwardUpPx: Float = 0f

    fun onPointerDown(x: Float, y: Float, timeMs: Long = 0L) {
        mode = CollapsedHandleGestureMode.PRESSING
        downX = x
        downY = y
        downTimeMs = timeMs
        scrubOriginX = x
        scrubInitialIndex = 0
        maxAlongFromScrubOriginPx = 0f
        lastInwardUpPx = 0f
        continuousScrubIndex = 0f
        selectedScrubIndex = null
    }

    fun onPointerMove(
        x: Float,
        y: Float,
        initialIndex: Int,
        stepPx: Float,
        itemCount: Int,
        containerWidth: Float = 0f
    ): CollapsedHandleGestureEvent {
        val dx = x - downX
        val dy = y - downY
        val inwardUpPx = -dy

        return when (mode) {
            CollapsedHandleGestureMode.IDLE,
            CollapsedHandleGestureMode.DRAGGING_REPOSITION,
            CollapsedHandleGestureMode.SPACE_SWIPED,
            CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED -> CollapsedHandleGestureEvent.None

            CollapsedHandleGestureMode.PRESSING -> {
                val isInwardSwipe = inwardUpPx >= thresholds.inwardOpenPx && inwardUpPx > abs(dx)
                val isAlongSwipe = abs(dx) >= horizontalSpaceSwipePx && abs(dx) > abs(dy)
                when {
                    isInwardSwipe && (
                        inwardActionMode == CollapsedHandleInwardActionMode.MISSION_CONTROL_QUICK_SWIPE ||
                            (allowMissionControlFallback && itemCount <= 1)
                        ) -> {
                        mode = CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED
                        CollapsedHandleGestureEvent.TriggerMissionControl
                    }
                    isInwardSwipe && itemCount > 0 -> {
                        mode = CollapsedHandleGestureMode.SCRUBBING_SWITCHER
                        scrubOriginX = x
                        scrubInitialIndex = initialIndex.coerceIn(0, itemCount - 1)
                        maxAlongFromScrubOriginPx = 0f
                        lastInwardUpPx = inwardUpPx
                        val state = computeRelativeScrubState(
                            pointerAxisPx = x,
                            anchorAxisPx = scrubOriginX,
                            initialIndex = scrubInitialIndex,
                            stepPx = stepPx,
                            inwardDepthPx = inwardUpPx,
                            cancelThresholdPx = thresholds.inwardCancelPx,
                            itemCount = itemCount,
                            containerAxisSpanPx = containerWidth,
                            edgeMarginPx = thresholds.scrubEdgeMarginPx,
                            minStepPx = thresholds.scrubMinStepPx
                        )
                        continuousScrubIndex = state.continuousIndex
                        selectedScrubIndex = state.selectedIndex
                        CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                            continuousIndex = state.continuousIndex,
                            selectedIndex = state.selectedIndex,
                            inCancelZone = state.inCancelZone
                        )
                    }
                    isAlongSwipe -> {
                        mode = CollapsedHandleGestureMode.SPACE_SWIPED
                        val direction = if (dx < 0f) +1 else -1
                        CollapsedHandleGestureEvent.SwitchSpace(direction)
                    }
                    else -> CollapsedHandleGestureEvent.None
                }
            }

            CollapsedHandleGestureMode.SCRUBBING_SWITCHER -> {
                lastInwardUpPx = inwardUpPx
                val alongFromOrigin = abs(x - scrubOriginX)
                if (alongFromOrigin > maxAlongFromScrubOriginPx) {
                    maxAlongFromScrubOriginPx = alongFromOrigin
                }
                val state = computeRelativeScrubState(
                    pointerAxisPx = x,
                    anchorAxisPx = scrubOriginX,
                    initialIndex = scrubInitialIndex,
                    stepPx = stepPx,
                    inwardDepthPx = inwardUpPx,
                    cancelThresholdPx = thresholds.inwardCancelPx,
                    itemCount = itemCount,
                    containerAxisSpanPx = containerWidth,
                    edgeMarginPx = thresholds.scrubEdgeMarginPx,
                    minStepPx = thresholds.scrubMinStepPx
                )
                continuousScrubIndex = state.continuousIndex
                selectedScrubIndex = state.selectedIndex
                CollapsedHandleGestureEvent.SwitcherScrubUpdated(
                    continuousIndex = state.continuousIndex,
                    selectedIndex = state.selectedIndex,
                    inCancelZone = state.inCancelZone
                )
            }
        }
    }

    fun onPointerUp(timeMs: Long = 0L): CollapsedHandleGestureEvent {
        val event = when (mode) {
            CollapsedHandleGestureMode.SCRUBBING_SWITCHER -> {
                val idx = selectedScrubIndex
                val duration = timeMs - downTimeMs
                val isQuickFlickMissionControl = quickFlickMissionControlEnabled &&
                    idx != null &&
                    idx == scrubInitialIndex &&
                    lastInwardUpPx >= thresholds.missionControlQuickFlickPx &&
                    maxAlongFromScrubOriginPx < thresholds.tapSlopPx * 2f &&
                    duration in 1L..thresholds.quickFlickMaxDurationMs
                when {
                    isQuickFlickMissionControl -> CollapsedHandleGestureEvent.TriggerMissionControl
                    idx != null -> CollapsedHandleGestureEvent.SwitcherCommitted(idx)
                    else -> CollapsedHandleGestureEvent.SwitcherCancelled
                }
            }
            else -> CollapsedHandleGestureEvent.None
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
        continuousScrubIndex = 0f
        maxAlongFromScrubOriginPx = 0f
        lastInwardUpPx = 0f
    }
}
