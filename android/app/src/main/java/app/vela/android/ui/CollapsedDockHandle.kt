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
import androidx.compose.ui.graphics.ImageBitmap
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
 * Redesigned Collapsed Dock Handle implementing A2 choreography + Mission Control CoverFlow:
 * 1. Auto-Dim (Ghost Mode): dims to `0.26f` alpha & slim `3.dp` indicator after 3s untouched;
 *    any touch immediately wakes it to full opacity.
 * 2. Draggable Edge Snap: long-press (`450ms`, `<12dp`) enters reposition drag with haptic tick
 *    and snaps to nearest edge safe zone (`Bottom`/`Top` `0.15..0.85`, `Left`/`Right` `0.20..0.75`),
 *    persisted separately for Portrait & Landscape. Applies `systemGestureExclusion()` on side edges.
 * 3. Tap (`<12dp`, `<400ms`): expands the Liquid Glass bottom dock.
 * 4. Along-edge swipe (`>36dp`): switches desktop Space (`onSwitchSpace`).
 * 5. Inward swipe + 1:1 relative horizontal thumb scrub + release: reveals the full-screen
 *    [QuickSwitcherOverlay] anchored at the active screen, gliding 1:1 with finger displacement
 *    in both Portrait and Landscape; sliding back toward the edge cancels cleanly.
 */
@Composable
fun CollapsedDockHandleLayer(
    visible: Boolean,
    anchor: DockHandleAnchor,
    switcherItems: List<QuickSwitcherItem>,
    previewThumbnails: Map<String, ImageBitmap> = emptyMap(),
    onQuickSwitcherOpened: () -> Unit = {},
    onAnchorCommitted: (DockHandleAnchor) -> Unit,
    onExpandDock: () -> Unit,
    onSwitchSpace: (direction: Int) -> Unit,
    onSelectSwitcherItem: (QuickSwitcherItem) -> Unit,
    oneHandedCapsulePreset: Boolean = false,
    onMissionControlTrigger: () -> Unit = {},
    modifier: Modifier = Modifier
) {
    if (!visible) return

    val density = LocalDensity.current
    val composeView = LocalView.current
    val scope = rememberCoroutineScope()

    val latestAnchor by rememberUpdatedState(anchor)
    val latestItems by rememberUpdatedState(switcherItems)
    val latestOnQuickSwitcherOpened by rememberUpdatedState(onQuickSwitcherOpened)
    val latestOnAnchorCommitted by rememberUpdatedState(onAnchorCommitted)
    val latestOnExpandDock by rememberUpdatedState(onExpandDock)
    val latestOnSwitchSpace by rememberUpdatedState(onSwitchSpace)
    val latestOnSelectSwitcherItem by rememberUpdatedState(onSelectSwitcherItem)
    val latestOnMissionControlTrigger by rememberUpdatedState(onMissionControlTrigger)

    var interactionToken by remember { mutableIntStateOf(0) }
    var isDimmed by remember { mutableStateOf(false) }
    var isInteracting by remember { mutableStateOf(false) }
    var isDraggingReposition by remember { mutableStateOf(false) }
    var dragCenterXPx by remember { mutableFloatStateOf(0f) }
    var dragCenterYPx by remember { mutableFloatStateOf(0f) }
    var showQuickSwitcher by remember { mutableStateOf(false) }
    var scrubContinuousIndex by remember { mutableFloatStateOf(0f) }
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
        val isLandscape = maxWidth > maxHeight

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

        // Full-Screen Mission Control CoverFlow Preview Carousel
        AnimatedVisibility(
            visible = showQuickSwitcher && latestItems.isNotEmpty(),
            enter = fadeIn(tween(130)),
            exit = fadeOut(tween(150)),
            modifier = Modifier.fillMaxSize()
        ) {
            QuickSwitcherOverlay(
                items = latestItems,
                continuousIndex = scrubContinuousIndex,
                selectedIndex = scrubSelectedIndex,
                inCancelZone = scrubInCancelZone,
                previewThumbnails = previewThumbnails,
                modifier = Modifier.fillMaxSize()
            )
        }

        var laidOutOriginX by remember { mutableFloatStateOf(dockedCenterX - hitWPx * 0.5f) }
        var laidOutOriginY by remember { mutableFloatStateOf(dockedCenterY - hitHPx * 0.5f) }

        val thresholds = remember(density.density) {
            CollapsedHandleGestureThresholds.forDensity(density.density)
        }
        val gestureStateMachine = remember(thresholds, oneHandedCapsulePreset) {
            CollapsedHandleGestureStateMachine(
                thresholds = thresholds,
                allowMissionControlFallback = oneHandedCapsulePreset,
                quickFlickMissionControlEnabled = oneHandedCapsulePreset
            )
        }
        val scrubStepPx = thresholds.scrubStepPx(isLandscape)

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
                .pointerInput(containerW, containerH, thresholds, scrubStepPx, gestureStateMachine) {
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
                        var switcherOpenedThisGesture = false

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
                                    is CollapsedHandleGestureEvent.TriggerMissionControl -> {
                                        VelaHaptics.gestureTrigger(composeView)
                                        latestOnMissionControlTrigger()
                                    }
                                    else -> Unit
                                }
                                pointerUpHandled = true
                                break
                            }

                            val currentItems = latestItems
                            val moveEvent = gestureStateMachine.onPointerMove(
                                x = containerX,
                                y = containerY,
                                initialIndex = activeQuickSwitcherIndex(currentItems),
                                stepPx = scrubStepPx,
                                itemCount = currentItems.size,
                                containerWidth = containerW,
                                containerHeight = containerH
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
                                is CollapsedHandleGestureEvent.TriggerMissionControl -> {
                                    longPressJob?.cancel()
                                    VelaHaptics.gestureTrigger(composeView)
                                    latestOnMissionControlTrigger()
                                }
                                is CollapsedHandleGestureEvent.SwitcherScrubUpdated -> {
                                    longPressJob?.cancel()
                                    if (!switcherOpenedThisGesture) {
                                        switcherOpenedThisGesture = true
                                        latestOnQuickSwitcherOpened()
                                    }
                                    showQuickSwitcher = true
                                    scrubContinuousIndex = moveEvent.continuousIndex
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
