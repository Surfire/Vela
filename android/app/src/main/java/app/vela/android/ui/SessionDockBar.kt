package app.vela.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import app.vela.android.input.AppAwareShortcutPresets
import app.vela.android.input.VelaShortcut
import app.vela.android.session.SessionUiState

/**
 * Whisper-quiet auto-fading ambient link/sharpness pill (e.g. `120Hz · 直连` / `4:4:4 锐化`).
 */
@Composable
fun BoxScope.SessionAmbientBadgePill(
    visible: Boolean,
    text: String,
    topPadding: Dp
) {
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(220)),
        exit = fadeOut(tween(340)),
        modifier = Modifier
            .align(Alignment.TopCenter)
            .padding(top = topPadding)
    ) {
        Surface(
            color = VelaColors.GlassPill,
            shape = RoundedCornerShape(18.dp),
            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.28f))
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .background(VelaColors.AccentCyan, CircleShape)
                )
                Text(
                    text = text,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary
                )
            }
        }
    }
}

/**
 * Responsive Floating Liquid Glass Bottom Dock + Expandable ⌘ Shortcut Strip +
 * Edge-Back-Safe Bottom-Center Collapsed Grabber (`>=48dp` touch target).
 *
 * Strictly isolated from `VelaVideoSurfaceSlot`: reads only dock-relevant slices of [uiState].
 */
@Composable
fun BoxScope.SessionBottomDockBar(
    uiState: SessionUiState,
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    customShortcuts: List<VelaShortcut>,
    collapsedHandleAnchor: DockHandleAnchor = DockHandleAnchor(),
    previewThumbnails: Map<String, ImageBitmap> = emptyMap(),
    showTapSwitcher: Boolean = false,
    onOpenTapSwitcher: () -> Unit = {},
    onDismissTapSwitcher: () -> Unit = {},
    onQuickSwitcherOpened: () -> Unit = {},
    onCollapsedHandleAnchorCommitted: (DockHandleAnchor) -> Unit = {},
    onQuickSwitchHost: (hostId: String) -> Unit = {},
    onQuickSwitchDisplay: (hostId: String, displayId: String) -> Unit = { _, _ -> },
    onToggleDirectTouch: () -> Unit,
    onShowKeyboard: () -> Unit,
    onToggleVoice: () -> Unit,
    onOpenWindowsOverview: () -> Unit,
    onToggleShortcutStrip: () -> Unit,
    onOpenShortcutEditor: () -> Unit,
    onOpenMoreSheet: () -> Unit,
    onCollapseDock: () -> Unit,
    onExpandDock: () -> Unit,
    onSendKeyTap: (macKeycode: Int, modifiers: Int) -> Unit,
    onSwitchSpace: (direction: Int) -> Unit
) {
    val composeView = LocalView.current
    val density = LocalDensity.current
    val imeVisible = uiState.imeVisible
    val quickSwitcherItems = remember(
        uiState.activeHostId,
        uiState.hostName,
        uiState.hostOs,
        uiState.isConnected,
        uiState.connectedHosts,
        uiState.hostSupportsDisplaySwitch,
        uiState.hostDisplays,
        uiState.activeDisplayId
    ) {
        buildQuickSwitcherItems(uiState)
    }

    val latestItems by rememberUpdatedState(quickSwitcherItems)
    val latestOnQuickSwitcherOpened by rememberUpdatedState(onQuickSwitcherOpened)
    val latestOnSwitchSpace by rememberUpdatedState(onSwitchSpace)
    val latestOnSelectSwitcherItem by rememberUpdatedState<(QuickSwitcherItem) -> Unit> { picked ->
        when (picked) {
            is QuickSwitcherItem.HostItem -> onQuickSwitchHost(picked.hostId)
            is QuickSwitcherItem.DisplayItem -> onQuickSwitchDisplay(picked.hostId, picked.displayId)
        }
    }

    var showExpandedSwitcher by remember { mutableStateOf(false) }
    var expandedScrubState by remember { mutableStateOf(QuickSwitcherScrubUiState(0f, null, false)) }
    var rootOriginX by remember { mutableFloatStateOf(0f) }
    var rootOriginY by remember { mutableFloatStateOf(0f) }
    var expandedRowOriginX by remember { mutableFloatStateOf(0f) }
    var expandedRowOriginY by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(uiState.dockExpanded, imeVisible) {
        if (!uiState.dockExpanded || imeVisible) {
            showExpandedSwitcher = false
        }
    }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .onGloballyPositioned { coords ->
                val pos = coords.positionInRoot()
                rootOriginX = pos.x
                rootOriginY = pos.y
            }
    ) {
        val containerW = with(density) { maxWidth.toPx() }
        val isLandscape = maxWidth > maxHeight
        val layoutSpec = remember(maxWidth, quickSwitcherItems.size) {
            DockBarLayoutPolicy.resolve(
                availableWidthDp = maxWidth.value,
                hasMultipleSwitcherTargets = quickSwitcherItems.size > 1
            )
        }
        val expandedThresholds = remember(density.density) {
            CollapsedHandleGestureThresholds.forDensity(density.density)
        }
        val expandedGestureSm = remember(expandedThresholds) {
            ExpandedDockGestureStateMachine(expandedThresholds)
        }
        val expandedScrubStepPx = expandedThresholds.scrubStepPx(isLandscape)
        val dockButtonSize = layoutSpec.visualButtonSizeDp.dp
        val dockIconSize = layoutSpec.iconSizeDp.dp
        val dockSpacing = layoutSpec.itemSpacingDp.dp
        val collapseVisualSize = layoutSpec.collapseVisualSizeDp.dp
        val minTouchSize = layoutSpec.minTouchTargetDp.dp

        Column(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(
                    bottom = 12.dp,
                    start = layoutSpec.horizontalEdgeMarginDp.dp,
                    end = layoutSpec.horizontalEdgeMarginDp.dp
                ),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            // Empty Virtual Desktop Smart Prompt (auto-hides once any window is pulled or IME is open)
            AnimatedVisibility(
                visible = uiState.isConnected &&
                    windowsList.isNotEmpty() &&
                    windowsList.none { it.onVirtual } &&
                    uiState.dockExpanded &&
                    !uiState.showShortcutStrip &&
                    !imeVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 }
            ) {
                EmptyVirtualDesktopPrompt(
                    windowsList = windowsList,
                    appIcons = appIcons,
                    onClick = {
                        VelaHaptics.tick(composeView)
                        onOpenWindowsOverview()
                    }
                )
            }

            // Expandable ⌘ Shortcut Strip
            val smartShortcuts = remember(uiState.activeAppBundleId, uiState.activeAppIsTerminal, customShortcuts) {
                AppAwareShortcutPresets.forApp(
                    bundleId = uiState.activeAppBundleId,
                    isTerminal = uiState.activeAppIsTerminal,
                    existing = customShortcuts
                )
            }
            AnimatedVisibility(
                visible = uiState.dockExpanded && uiState.showShortcutStrip && !imeVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 }
            ) {
                Surface(
                    color = VelaColors.GlassPillHigh,
                    shape = RoundedCornerShape(22.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Row(
                            modifier = Modifier
                                .weight(1f, fill = false)
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            customShortcuts.forEach { s ->
                                SessionKeycapChip(label = s.label) {
                                    VelaHaptics.tick(composeView)
                                    onSendKeyTap(s.macKeycode, s.modifiers)
                                }
                            }
                            if (customShortcuts.isNotEmpty() && smartShortcuts.isNotEmpty()) {
                                Box(
                                    modifier = Modifier
                                        .padding(horizontal = 2.dp)
                                        .width(1.dp)
                                        .height(18.dp)
                                        .background(VelaColors.Divider)
                                )
                            }
                            smartShortcuts.forEach { s ->
                                SessionKeycapChip(label = s.label, smartIndicator = true) {
                                    VelaHaptics.tick(composeView)
                                    onSendKeyTap(s.macKeycode, s.modifiers)
                                }
                            }
                        }
                        Box(
                            modifier = Modifier
                                .width(1.dp)
                                .height(18.dp)
                                .background(VelaColors.Divider)
                        )
                        Box(
                            modifier = Modifier
                                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                                .semantics {
                                    contentDescription = "编辑自定义快捷键"
                                    role = Role.Button
                                }
                                .clickable { onOpenShortcutEditor() },
                            contentAlignment = Alignment.Center
                        ) {
                            Surface(
                                color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = "+ 自定义",
                                    color = VelaColors.AccentCyan,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 7.dp)
                                )
                            }
                        }
                    }
                }
            }

            // Main Liquid Glass Pill + Detached Collapse Circle
            // Supports tap (buttons), horizontal swipe (Spaces), AND upward swipe (Mission Control CoverFlow Switcher)
            AnimatedVisibility(
                visible = uiState.dockExpanded && !imeVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 }
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(if (layoutSpec.isNarrow) 4.dp else 8.dp),
                    modifier = Modifier
                        .onGloballyPositioned { coords ->
                            val pos = coords.positionInRoot()
                            expandedRowOriginX = pos.x - rootOriginX
                            expandedRowOriginY = pos.y - rootOriginY
                        }
                        .pointerInput(containerW, expandedThresholds, expandedScrubStepPx) {
                            awaitEachGesture {
                                // Observe in Initial pass WITHOUT consuming DOWN/small moves so child
                                // clickable buttons still get instant native taps & ripples.
                                val down = awaitFirstDown(
                                    requireUnconsumed = false,
                                    pass = PointerEventPass.Initial
                                )
                                val downContainerX = expandedRowOriginX + down.position.x
                                val downContainerY = expandedRowOriginY + down.position.y
                                expandedGestureSm.onPointerDown(downContainerX, downContainerY)

                                var switcherOpened = false
                                var lastScrubIdx: Int? = null
                                var pointerUpHandled = false

                                while (true) {
                                    val event = awaitPointerEvent(PointerEventPass.Initial)
                                    val change = event.changes.firstOrNull { it.id == down.id }
                                        ?: event.changes.firstOrNull()
                                    if (change == null) break

                                    val containerX = expandedRowOriginX + change.position.x
                                    val containerY = expandedRowOriginY + change.position.y

                                    if (!change.pressed) {
                                        val wasLatched = expandedGestureSm.isGestureLatched
                                        if (wasLatched) {
                                            change.consume()
                                        }
                                        val upEvent = expandedGestureSm.onPointerUp()
                                        if (upEvent is CollapsedHandleGestureEvent.SwitcherCommitted) {
                                            val picked = latestItems.getOrNull(upEvent.selectedIndex)
                                            if (picked != null) {
                                                VelaHaptics.confirm(composeView)
                                                latestOnSelectSwitcherItem(picked)
                                            }
                                        }
                                        pointerUpHandled = true
                                        break
                                    }

                                    val currentItems = latestItems
                                    val moveEvent = expandedGestureSm.onPointerMove(
                                        x = containerX,
                                        y = containerY,
                                        initialIndex = activeQuickSwitcherIndex(currentItems),
                                        stepPx = expandedScrubStepPx,
                                        itemCount = currentItems.size,
                                        containerWidth = containerW
                                    )
                                    if (expandedGestureSm.isGestureLatched) {
                                        change.consume()
                                    }

                                    when (moveEvent) {
                                        is CollapsedHandleGestureEvent.SwitchSpace -> {
                                            VelaHaptics.gestureEnd(composeView)
                                            latestOnSwitchSpace(moveEvent.direction)
                                        }
                                        is CollapsedHandleGestureEvent.SwitcherScrubUpdated -> {
                                            if (!switcherOpened) {
                                                switcherOpened = true
                                                latestOnQuickSwitcherOpened()
                                            }
                                            showExpandedSwitcher = true
                                            expandedScrubState = QuickSwitcherScrubUiState(
                                                continuousIndex = moveEvent.continuousIndex,
                                                selectedIndex = moveEvent.selectedIndex,
                                                inCancelZone = moveEvent.inCancelZone
                                            )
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

                                if (!pointerUpHandled) {
                                    expandedGestureSm.onPointerCancel()
                                }
                                showExpandedSwitcher = false
                            }
                        }
                ) {
                    Surface(
                        color = VelaColors.GlassPill,
                        shape = RoundedCornerShape(26.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline)
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            modifier = Modifier.padding(
                                horizontal = if (layoutSpec.isNarrow) 2.dp else 4.dp,
                                vertical = 2.dp
                            )
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(dockSpacing)
                            ) {
                                layoutSpec.primarySlots.forEach { slot ->
                                    if (slot == DockActionSlot.MORE) {
                                        Box(
                                            modifier = Modifier
                                                .padding(horizontal = if (layoutSpec.isNarrow) 1.dp else 2.dp)
                                                .width(1.dp)
                                                .height(20.dp)
                                                .background(VelaColors.Divider)
                                        )
                                    }
                                    when (slot) {
                                        DockActionSlot.DIRECT_TOUCH -> SessionCapsuleIconButton(
                                            icon = if (uiState.directTouchMode) VelaIcons.DirectTouch else VelaIcons.PointerArrow,
                                            contentDescription = if (uiState.directTouchMode) {
                                                "当前直触模式，点击切换为触控板"
                                            } else {
                                                "当前触控板模式，点击切换为直触"
                                            },
                                            active = uiState.directTouchMode,
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onToggleDirectTouch()
                                            }
                                        )
                                        DockActionSlot.KEYBOARD -> SessionCapsuleIconButton(
                                            icon = VelaIcons.Keyboard,
                                            contentDescription = "打开输入法键盘",
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onShowKeyboard()
                                            }
                                        )
                                        DockActionSlot.VOICE -> SessionCapsuleIconButton(
                                            icon = VelaIcons.Waveform,
                                            contentDescription = if (uiState.isListeningVoice) "停止语音输入" else "开启语音输入",
                                            active = uiState.isListeningVoice,
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onToggleVoice()
                                            }
                                        )
                                        DockActionSlot.WINDOWS_OVERVIEW -> CapsuleAppSwitcherButton(
                                            windowsList = windowsList,
                                            appIcons = appIcons,
                                            activeAppBundleId = uiState.activeAppBundleId,
                                            activeAppName = uiState.activeAppName,
                                            visualSize = dockButtonSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onOpenWindowsOverview()
                                            }
                                        )
                                        DockActionSlot.SCREEN_SWITCHER -> SessionCapsuleIconButton(
                                            icon = VelaIcons.MacMonitor,
                                            contentDescription = "切换主机与屏幕",
                                            active = showTapSwitcher,
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onOpenTapSwitcher()
                                            }
                                        )
                                        DockActionSlot.SHORTCUT_STRIP -> SessionCapsuleIconButton(
                                            icon = VelaIcons.CommandKey,
                                            contentDescription = if (uiState.showShortcutStrip) "收起快捷键栏" else "展开快捷键栏",
                                            active = uiState.showShortcutStrip,
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onToggleShortcutStrip()
                                            }
                                        )
                                        DockActionSlot.MORE -> SessionCapsuleIconButton(
                                            icon = VelaIcons.MoreHorizontal,
                                            contentDescription = "更多设置与连接状态",
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onOpenMoreSheet()
                                            }
                                        )
                                    }
                                }
                            }

                            // Subtle Space-swipe discovery micro-cue (horizontal drag switches desktop Spaces)
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = Modifier.padding(top = 1.dp, bottom = 1.dp)
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(3.dp)
                                        .background(VelaColors.TextTertiary.copy(alpha = 0.55f), CircleShape)
                                )
                                Box(
                                    modifier = Modifier
                                        .width(18.dp)
                                        .height(2.5.dp)
                                        .background(VelaColors.TextTertiary.copy(alpha = 0.65f), RoundedCornerShape(2.dp))
                                )
                                Box(
                                    modifier = Modifier
                                        .size(3.dp)
                                        .background(VelaColors.TextTertiary.copy(alpha = 0.55f), CircleShape)
                                )
                            }
                        }
                    }

                    // Detached circular collapse handle: >= 48dp hit target with compact visual chrome
                    Box(
                        modifier = Modifier
                            .sizeIn(minWidth = minTouchSize, minHeight = minTouchSize)
                            .semantics {
                                contentDescription = "收起底部工具栏"
                                role = Role.Button
                            }
                            .clickable {
                                VelaHaptics.tick(composeView)
                                onCollapseDock()
                            },
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            color = VelaColors.GlassPill,
                            shape = CircleShape,
                            border = BorderStroke(1.dp, VelaColors.Hairline),
                            modifier = Modifier.size(collapseVisualSize)
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = VelaIcons.ChevronDown,
                                    contentDescription = null,
                                    tint = VelaColors.TextPrimary,
                                    modifier = Modifier.size(20.dp)
                                )
                            }
                        }
                    }
                }
            }
        }
        // Full-Screen Mission Control CoverFlow Preview Carousel triggered via swipe-up gesture
        // OR 1-tap Screen/Host Switcher button.
        val activeTapMode = showTapSwitcher && !showExpandedSwitcher
        AnimatedVisibility(
            visible = (showExpandedSwitcher || showTapSwitcher) && quickSwitcherItems.isNotEmpty(),
            enter = fadeIn(tween(130)),
            exit = fadeOut(tween(150)),
            modifier = Modifier.fillMaxSize()
        ) {
            val tapInitialIdx = activeQuickSwitcherIndex(quickSwitcherItems)
            QuickSwitcherOverlay(
                items = quickSwitcherItems,
                continuousIndex = if (activeTapMode) tapInitialIdx.toFloat() else expandedScrubState.continuousIndex,
                selectedIndex = if (activeTapMode) tapInitialIdx else expandedScrubState.selectedIndex,
                inCancelZone = if (activeTapMode) false else expandedScrubState.inCancelZone,
                previewThumbnails = previewThumbnails,
                interactiveTapMode = activeTapMode,
                onTapSelectItem = { picked ->
                    VelaHaptics.confirm(composeView)
                    latestOnSelectSwitcherItem(picked)
                    onDismissTapSwitcher()
                },
                onDismissTapMode = onDismissTapSwitcher,
                modifier = Modifier.fillMaxSize()
            )
        }
    }

    // Redesigned Collapsed Handle: Auto-Dim + Draggable Edge Snap + Swipe-Space + Mission Control CoverFlow Switcher
    CollapsedDockHandleLayer(
        visible = !uiState.dockExpanded && !imeVisible,
        anchor = collapsedHandleAnchor,
        switcherItems = quickSwitcherItems,
        previewThumbnails = previewThumbnails,
        onQuickSwitcherOpened = onQuickSwitcherOpened,
        onAnchorCommitted = onCollapsedHandleAnchorCommitted,
        onExpandDock = onExpandDock,
        onSwitchSpace = onSwitchSpace,
        onSelectSwitcherItem = { picked ->
            when (picked) {
                is QuickSwitcherItem.HostItem -> onQuickSwitchHost(picked.hostId)
                is QuickSwitcherItem.DisplayItem -> onQuickSwitchDisplay(picked.hostId, picked.displayId)
            }
        },
        modifier = Modifier.fillMaxSize()
    )
}

@Composable
internal fun SessionCapsuleIconButton(
    icon: ImageVector,
    contentDescription: String,
    active: Boolean = false,
    buttonSize: Dp = 40.dp,
    iconSize: Dp = 20.dp,
    onClick: () -> Unit
) {
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Box(
            modifier = Modifier
                .size(buttonSize)
                .clip(CircleShape)
                .background(if (active) VelaColors.AccentCyan.copy(alpha = 0.24f) else Color.Transparent),
            contentAlignment = Alignment.Center
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (active) VelaColors.AccentCyan else VelaColors.TextPrimary,
                modifier = Modifier.size(iconSize)
            )
        }
    }
}

@Composable
internal fun SessionKeycapChip(
    label: String,
    smartIndicator: Boolean = false,
    onClick: () -> Unit
) {
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                contentDescription = "发送快捷键 $label"
                role = Role.Button
            }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Surface(
            color = VelaColors.ElevatedSurface,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(
                1.dp,
                if (smartIndicator) VelaColors.AccentCyan.copy(alpha = 0.45f) else VelaColors.Hairline
            )
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                if (smartIndicator) {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .clip(CircleShape)
                            .background(VelaColors.AccentCyan)
                    )
                }
                Text(
                    text = label,
                    color = VelaColors.TextPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium
                )
            }
        }
    }
}
