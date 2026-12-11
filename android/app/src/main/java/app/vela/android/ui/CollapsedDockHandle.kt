package app.vela.android.ui

import android.os.SystemClock
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.scale
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/**
 * Redesigned Collapsed Dock Handle implementing A2 choreography:
 * 1. Auto-Dim (Ghost Mode): dims to `0.26f` alpha & slim `3.dp` indicator after 3s untouched;
 *    any touch immediately wakes it to full opacity.
 * 2. Draggable Edge Snap: long-press (`450ms`, `<12dp`) enters reposition drag with haptic tick
 *    and snaps to nearest edge safe zone (`Bottom`/`Top` `0.15..0.85`, `Left`/`Right` `0.20..0.75`),
 *    persisted separately for Portrait & Landscape. Applies `systemGestureExclusion()` on side edges.
 * 3. Tap (`<12dp`, `<400ms`): expands the Liquid Glass bottom dock.
 * 4. Along-edge swipe (`>36dp`): switches desktop Space (`onSwitchSpace`).
 * 5. Inward swipe + scrub + release: reveals [QuickSwitcherOverlay] for instant host & display
 *    switching without lifting the finger; sliding back toward the edge cancels cleanly.
 */
@Composable
fun CollapsedDockHandleLayer(
    visible: Boolean,
    anchor: DockHandleAnchor,
    switcherItems: List<QuickSwitcherItem>,
    onAnchorCommitted: (DockHandleAnchor) -> Unit,
    onExpandDock: () -> Unit,
    onSwitchSpace: (direction: Int) -> Unit,
    onSelectSwitcherItem: (QuickSwitcherItem) -> Unit,
    modifier: Modifier = Modifier
) {
    if (!visible) return

    val density = LocalDensity.current
    val composeView = LocalView.current
    val scope = rememberCoroutineScope()

    val latestAnchor by rememberUpdatedState(anchor)
    val latestItems by rememberUpdatedState(switcherItems)
    val latestOnAnchorCommitted by rememberUpdatedState(onAnchorCommitted)
    val latestOnExpandDock by rememberUpdatedState(onExpandDock)
    val latestOnSwitchSpace by rememberUpdatedState(onSwitchSpace)
    val latestOnSelectSwitcherItem by rememberUpdatedState(onSelectSwitcherItem)

    var interactionToken by remember { mutableIntStateOf(0) }
    var isDimmed by remember { mutableStateOf(false) }
    var isInteracting by remember { mutableStateOf(false) }
    var isDraggingReposition by remember { mutableStateOf(false) }
    var dragCenterXPx by remember { mutableFloatStateOf(0f) }
    var dragCenterYPx by remember { mutableFloatStateOf(0f) }
    var showQuickSwitcher by remember { mutableStateOf(false) }
    var scrubSelectedIndex by remember { mutableStateOf<Int?>(null) }
    var scrubInCancelZone by remember { mutableStateOf(false) }

    // Auto-Dim timer (3s idle -> Ghost Mode)
    LaunchedEffect(interactionToken, visible, isInteracting) {
        if (!visible || isInteracting) {
            isDimmed = false
            return@LaunchedEffect
        }
        isDimmed = false
        delay(CollapsedHandleGestureThresholds.AUTO_DIM_DELAY_MS)
        if (!isInteracting) {
            isDimmed = true
        }
    }

    val handleAlpha by animateFloatAsState(
        targetValue = if (isDimmed && !isInteracting) {
            CollapsedHandleGestureThresholds.DIMMED_ALPHA
        } else {
            CollapsedHandleGestureThresholds.ACTIVE_ALPHA
        },
        animationSpec = tween(durationMillis = if (isDimmed) 420 else 120),
        label = "collapsedHandleAlpha"
    )
    val handleScale by animateFloatAsState(
        targetValue = if (isDraggingReposition) 1.14f else 1f,
        animationSpec = tween(durationMillis = 150),
        label = "collapsedHandleScale"
    )
    val barThickness by animateDpAsState(
        targetValue = if (isDimmed && !isInteracting) 3.dp else 4.dp,
        animationSpec = tween(durationMillis = 240),
        label = "collapsedBarThickness"
    )

    BoxWithConstraints(modifier = modifier.fillMaxSize()) {
        val containerW = with(density) { maxWidth.toPx() }
        val containerH = with(density) { maxHeight.toPx() }

        val isHorizontal = latestAnchor.edge.isHorizontalEdge
        val hitW = if (isHorizontal) 96.dp else 48.dp
        val hitH = if (isHorizontal) 48.dp else 96.dp
        val hitWPx = with(density) { hitW.toPx() }
        val hitHPx = with(density) { hitH.toPx() }
        val edgeInsetPx = with(density) { 4.dp.toPx() }

        val dockedCenterX = when (latestAnchor.edge) {
            DockHandleEdge.BOTTOM, DockHandleEdge.TOP ->
                (containerW * latestAnchor.ratio).coerceIn(hitWPx * 0.5f, (containerW - hitWPx * 0.5f).coerceAtLeast(hitWPx * 0.5f))
            DockHandleEdge.LEFT -> edgeInsetPx + hitWPx * 0.5f
            DockHandleEdge.RIGHT -> (containerW - edgeInsetPx - hitWPx * 0.5f).coerceAtLeast(hitWPx * 0.5f)
        }
        val dockedCenterY = when (latestAnchor.edge) {
            DockHandleEdge.BOTTOM -> (containerH - edgeInsetPx - hitHPx * 0.5f).coerceAtLeast(hitHPx * 0.5f)
            DockHandleEdge.TOP -> edgeInsetPx + hitHPx * 0.5f
            DockHandleEdge.LEFT, DockHandleEdge.RIGHT ->
                (containerH * latestAnchor.ratio).coerceIn(hitHPx * 0.5f, (containerH - hitHPx * 0.5f).coerceAtLeast(hitHPx * 0.5f))
        }

        val activeCenterX = if (isDraggingReposition) dragCenterXPx else dockedCenterX
        val activeCenterY = if (isDraggingReposition) dragCenterYPx else dockedCenterY

        val estimatedCardSpanPx = with(density) { (if (isHorizontal) 96.dp else 64.dp).toPx() }
        val overlayMarginPx = with(density) { 12.dp.toPx() }
        val maxOverlayHorizontalDp = (maxWidth - 24.dp).coerceAtLeast(180.dp)
        val estimatedOverlayAxisSpanPx = (latestItems.size.coerceAtLeast(1) * estimatedCardSpanPx)
            .coerceAtMost(
                if (isHorizontal) (containerW - overlayMarginPx * 2f).coerceAtLeast(estimatedCardSpanPx)
                else (containerH - overlayMarginPx * 2f).coerceAtLeast(estimatedCardSpanPx)
            )
        val estimatedOverlayAxisStartPx = if (isHorizontal) {
            (dockedCenterX - estimatedOverlayAxisSpanPx * 0.5f)
                .coerceIn(overlayMarginPx, (containerW - estimatedOverlayAxisSpanPx - overlayMarginPx).coerceAtLeast(overlayMarginPx))
        } else {
            (dockedCenterY - estimatedOverlayAxisSpanPx * 0.5f)
                .coerceIn(overlayMarginPx, (containerH - estimatedOverlayAxisSpanPx - overlayMarginPx).coerceAtLeast(overlayMarginPx))
        }

        var measuredOverlayStartPx by remember { mutableFloatStateOf(0f) }
        var measuredOverlaySpanPx by remember { mutableFloatStateOf(0f) }
        val effectiveOverlayStartPx = if (measuredOverlaySpanPx > 1f) measuredOverlayStartPx else estimatedOverlayAxisStartPx
        val effectiveOverlaySpanPx = if (measuredOverlaySpanPx > 1f) measuredOverlaySpanPx else estimatedOverlayAxisSpanPx

        // Quick Switcher Preview Bar positioned inward from the handle's docked edge
        AnimatedVisibility(
            visible = showQuickSwitcher && latestItems.isNotEmpty(),
            enter = fadeIn(tween(120)),
            exit = fadeOut(tween(140)),
            modifier = Modifier
                .offset {
                    val clearancePx = with(density) { 58.dp.toPx() }
                    when (latestAnchor.edge) {
                        DockHandleEdge.BOTTOM -> {
                            val x = estimatedOverlayAxisStartPx.roundToInt()
                            val y = (dockedCenterY - clearancePx - with(density) { 78.dp.toPx() })
                                .coerceAtLeast(overlayMarginPx)
                                .roundToInt()
                            IntOffset(x, y)
                        }
                        DockHandleEdge.TOP -> {
                            val x = estimatedOverlayAxisStartPx.roundToInt()
                            val y = (dockedCenterY + clearancePx)
                                .coerceAtMost((containerH - with(density) { 96.dp.toPx() }).coerceAtLeast(overlayMarginPx))
                                .roundToInt()
                            IntOffset(x, y)
                        }
                        DockHandleEdge.LEFT -> {
                            val x = (dockedCenterX + clearancePx).roundToInt()
                            val y = estimatedOverlayAxisStartPx.roundToInt()
                            IntOffset(x, y)
                        }
                        DockHandleEdge.RIGHT -> {
                            val x = (dockedCenterX - clearancePx - with(density) { 150.dp.toPx() })
                                .coerceAtLeast(overlayMarginPx)
                                .roundToInt()
                            val y = estimatedOverlayAxisStartPx.roundToInt()
                            IntOffset(x, y)
                        }
                    }
                }
                .onGloballyPositioned { coords ->
                    val pos = coords.positionInParent()
                    if (isHorizontal) {
                        measuredOverlayStartPx = pos.x
                        measuredOverlaySpanPx = coords.size.width.toFloat()
                    } else {
                        measuredOverlayStartPx = pos.y
                        measuredOverlaySpanPx = coords.size.height.toFloat()
                    }
                }
        ) {
            QuickSwitcherOverlay(
                items = latestItems,
                selectedIndex = scrubSelectedIndex,
                inCancelZone = scrubInCancelZone,
                verticalLayout = !isHorizontal,
                maxHorizontalWidth = maxOverlayHorizontalDp
            )
        }

        var laidOutOriginX by remember { mutableFloatStateOf(dockedCenterX - hitWPx * 0.5f) }
        var laidOutOriginY by remember { mutableFloatStateOf(dockedCenterY - hitHPx * 0.5f) }

        val thresholds = remember(density.density) {
            CollapsedHandleGestureThresholds.forDensity(density.density)
        }
        val gestureStateMachine = remember(thresholds) {
            CollapsedHandleGestureStateMachine(thresholds)
        }

        val sideExclusionModifier = if (latestAnchor.edge.isVerticalEdge) {
            Modifier.systemGestureExclusion()
        } else {
            Modifier
        }

        Box(
            modifier = Modifier
                .offset {
                    IntOffset(
                        x = (activeCenterX - hitWPx * 0.5f).roundToInt(),
                        y = (activeCenterY - hitHPx * 0.5f).roundToInt()
                    )
                }
                .onGloballyPositioned { coords ->
                    val pos = coords.positionInParent()
                    laidOutOriginX = pos.x
                    laidOutOriginY = pos.y
                }
                .size(width = hitW, height = hitH)
                .then(sideExclusionModifier)
                .alpha(handleAlpha)
                .scale(handleScale)
                .semantics { contentDescription = "展开工具栏或快速切换" }
                .pointerInput(containerW, containerH, thresholds) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        down.consume()

                        val edgeAtDown = latestAnchor.edge
                        val downContainerX = laidOutOriginX + down.position.x
                        val downContainerY = laidOutOriginY + down.position.y
                        val downTime = SystemClock.uptimeMillis()

                        isInteracting = true
                        isDimmed = false
                        interactionToken += 1
                        dragCenterXPx = dockedCenterX
                        dragCenterYPx = dockedCenterY
                        var lastScrubIdx: Int? = null

                        gestureStateMachine.onPointerDown(
                            x = downContainerX,
                            y = downContainerY,
                            timeMs = downTime,
                            edge = edgeAtDown
                        )

                        var longPressJob: Job? = scope.launch {
                            delay(thresholds.longPressDelayMs)
                            val ev = gestureStateMachine.onLongPressTimeout(SystemClock.uptimeMillis())
                            if (ev is CollapsedHandleGestureEvent.EnteredRepositionDrag) {
                                isDraggingReposition = true
                                VelaHaptics.longPress(composeView)
                            }
                        }

                        var pointerUpHandled = false
                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Main)
                            val change = event.changes.firstOrNull { it.id == down.id } ?: event.changes.firstOrNull()
                            if (change == null) break

                            // Convert local coordinates to stable parent-container coordinates via actual laid-out position.
                            val containerX = laidOutOriginX + change.position.x
                            val containerY = laidOutOriginY + change.position.y

                            if (!change.pressed) {
                                longPressJob?.cancel()
                                change.consume()
                                val upEvent = gestureStateMachine.onPointerUp(
                                    x = containerX,
                                    y = containerY,
                                    timeMs = SystemClock.uptimeMillis(),
                                    containerWidth = containerW,
                                    containerHeight = containerH
                                )
                                when (upEvent) {
                                    is CollapsedHandleGestureEvent.TapExpandDock -> {
                                        VelaHaptics.tick(composeView)
                                        latestOnExpandDock()
                                    }
                                    is CollapsedHandleGestureEvent.RepositionCommitted -> {
                                        VelaHaptics.gestureEnd(composeView)
                                        latestOnAnchorCommitted(upEvent.anchor)
                                    }
                                    is CollapsedHandleGestureEvent.SwitcherCommitted -> {
                                        val picked = latestItems.getOrNull(upEvent.selectedIndex)
                                        if (picked != null) {
                                            VelaHaptics.confirm(composeView)
                                            latestOnSelectSwitcherItem(picked)
                                        }
                                    }
                                    else -> Unit
                                }
                                pointerUpHandled = true
                                break
                            }

                            val moveEvent = gestureStateMachine.onPointerMove(
                                x = containerX,
                                y = containerY,
                                barStartPx = effectiveOverlayStartPx,
                                barSpanPx = effectiveOverlaySpanPx,
                                itemCount = latestItems.size
                            )
                            change.consume()

                            when (moveEvent) {
                                is CollapsedHandleGestureEvent.DragMoved -> {
                                    val clampedX = moveEvent.x.coerceIn(hitWPx * 0.5f, (containerW - hitWPx * 0.5f).coerceAtLeast(hitWPx * 0.5f))
                                    val clampedY = moveEvent.y.coerceIn(hitHPx * 0.5f, (containerH - hitHPx * 0.5f).coerceAtLeast(hitHPx * 0.5f))
                                    dragCenterXPx = clampedX
                                    dragCenterYPx = clampedY
                                }
                                is CollapsedHandleGestureEvent.SwitchSpace -> {
                                    longPressJob?.cancel()
                                    VelaHaptics.gestureEnd(composeView)
                                    latestOnSwitchSpace(moveEvent.direction)
                                }
                                is CollapsedHandleGestureEvent.SwitcherScrubUpdated -> {
                                    longPressJob?.cancel()
                                    showQuickSwitcher = true
                                    scrubSelectedIndex = moveEvent.selectedIndex
                                    scrubInCancelZone = moveEvent.inCancelZone
                                    if (moveEvent.selectedIndex != lastScrubIdx) {
                                        lastScrubIdx = moveEvent.selectedIndex
                                        if (moveEvent.selectedIndex != null) {
                                            VelaHaptics.tick(composeView)
                                        }
                                    }
                                }
                                else -> Unit
                            }
                        }

                        longPressJob?.cancel()
                        if (!pointerUpHandled) {
                            gestureStateMachine.onPointerCancel()
                        }
                        isDraggingReposition = false
                        showQuickSwitcher = false
                        scrubSelectedIndex = null
                        scrubInCancelZone = false
                        isInteracting = false
                        interactionToken += 1
                    }
                },
            contentAlignment = Alignment.Center
        ) {
            val pillBorderColor = when {
                isDraggingReposition -> VelaColors.AccentCyan
                showQuickSwitcher -> VelaColors.AccentCyan.copy(alpha = 0.85f)
                isDimmed && !isInteracting -> VelaColors.Hairline
                else -> VelaColors.HairlineStrong
            }
            val barColor = if (isDraggingReposition || showQuickSwitcher) {
                VelaColors.AccentCyan
            } else {
                VelaColors.AccentCyan.copy(alpha = 0.88f)
            }

            if (isHorizontal) {
                Surface(
                    color = VelaColors.GlassPill,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, pillBorderColor)
                ) {
                    Box(
                        modifier = Modifier
                            .width(56.dp)
                            .height(if (isDimmed && !isInteracting) 13.dp else 17.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .width(28.dp)
                                .height(barThickness)
                                .background(barColor, RoundedCornerShape(2.dp))
                        )
                    }
                }
            } else {
                Surface(
                    color = VelaColors.GlassPill,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, pillBorderColor)
                ) {
                    Box(
                        modifier = Modifier
                            .width(if (isDimmed && !isInteracting) 13.dp else 17.dp)
                            .height(56.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .width(barThickness)
                                .height(28.dp)
                                .background(barColor, RoundedCornerShape(2.dp))
                        )
                    }
                }
            }
        }
    }
}
