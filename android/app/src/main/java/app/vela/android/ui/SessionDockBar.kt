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
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import app.vela.android.input.AppAwareShortcutPresets
import app.vela.android.input.VelaShortcut
import app.vela.android.session.SessionUiState
import kotlin.math.abs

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
    val imeVisible = uiState.imeVisible

    BoxWithConstraints(
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .fillMaxWidth()
    ) {
        val isNarrowCover = maxWidth < 380.dp
        val isWideTablet = maxWidth >= 600.dp
        val dockButtonSize = when {
            isNarrowCover -> 36.dp
            isWideTablet -> 42.dp
            else -> 40.dp
        }
        val dockIconSize = if (isNarrowCover) 18.dp else 20.dp
        val dockSpacing = when {
            isNarrowCover -> 1.dp
            isWideTablet -> 6.dp
            else -> 2.dp
        }
        val collapseSize = if (isNarrowCover) 44.dp else 48.dp

        Column(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = 12.dp, start = 10.dp, end = 10.dp),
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
                        Surface(
                            color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                            modifier = Modifier
                                .clip(RoundedCornerShape(10.dp))
                                .clickable { onOpenShortcutEditor() }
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

            // Main Liquid Glass Pill + Detached Collapse Circle
            AnimatedVisibility(
                visible = uiState.dockExpanded && !imeVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 }
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(if (isNarrowCover) 6.dp else 10.dp)
                ) {
                    Surface(
                        color = VelaColors.GlassPill,
                        shape = RoundedCornerShape(26.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier.pointerInput(Unit) {
                            val thresholdPx = 56.dp.toPx()
                            var totalDragX = 0f
                            var triggered = false
                            detectHorizontalDragGestures(
                                onDragStart = {
                                    totalDragX = 0f
                                    triggered = false
                                },
                                onDragEnd = {
                                    totalDragX = 0f
                                    triggered = false
                                },
                                onDragCancel = {
                                    totalDragX = 0f
                                    triggered = false
                                },
                                onHorizontalDrag = { change, dragAmount ->
                                    totalDragX += dragAmount
                                    if (!triggered && abs(totalDragX) >= thresholdPx) {
                                        triggered = true
                                        change.consume()
                                        val direction = if (totalDragX < 0f) +1 else -1
                                        onSwitchSpace(direction)
                                        VelaHaptics.gestureEnd(composeView)
                                    }
                                }
                            )
                        }
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            modifier = Modifier.padding(
                                horizontal = if (isNarrowCover) 4.dp else 6.dp,
                                vertical = 4.dp
                            )
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(dockSpacing)
                            ) {
                                SessionCapsuleIconButton(
                                    icon = if (uiState.directTouchMode) VelaIcons.DirectTouch else VelaIcons.PointerArrow,
                                    contentDescription = if (uiState.directTouchMode) "直触模式" else "触控板模式",
                                    active = uiState.directTouchMode,
                                    buttonSize = dockButtonSize,
                                    iconSize = dockIconSize,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onToggleDirectTouch()
                                    }
                                )
                                SessionCapsuleIconButton(
                                    icon = VelaIcons.Keyboard,
                                    contentDescription = "输入法",
                                    buttonSize = dockButtonSize,
                                    iconSize = dockIconSize,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onShowKeyboard()
                                    }
                                )
                                SessionCapsuleIconButton(
                                    icon = VelaIcons.Waveform,
                                    contentDescription = "语音输入",
                                    active = uiState.isListeningVoice,
                                    buttonSize = dockButtonSize,
                                    iconSize = dockIconSize,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onToggleVoice()
                                    }
                                )
                                CapsuleAppSwitcherButton(
                                    windowsList = windowsList,
                                    appIcons = appIcons,
                                    activeAppBundleId = uiState.activeAppBundleId,
                                    activeAppName = uiState.activeAppName,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onOpenWindowsOverview()
                                    }
                                )
                                SessionCapsuleIconButton(
                                    icon = VelaIcons.CommandKey,
                                    contentDescription = "快捷键",
                                    active = uiState.showShortcutStrip,
                                    buttonSize = dockButtonSize,
                                    iconSize = dockIconSize,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onToggleShortcutStrip()
                                    }
                                )

                                Box(
                                    modifier = Modifier
                                        .padding(horizontal = if (isNarrowCover) 2.dp else 4.dp)
                                        .width(1.dp)
                                        .height(20.dp)
                                        .background(VelaColors.Divider)
                                )

                                SessionCapsuleIconButton(
                                    icon = VelaIcons.MoreHorizontal,
                                    contentDescription = "更多与连接状态",
                                    buttonSize = dockButtonSize,
                                    iconSize = dockIconSize,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onOpenMoreSheet()
                                    }
                                )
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

                    // Detached circular collapse handle
                    Surface(
                        color = VelaColors.GlassPill,
                        shape = CircleShape,
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier
                            .size(collapseSize)
                            .clip(CircleShape)
                            .semantics { contentDescription = "收起工具栏" }
                            .clickable {
                                VelaHaptics.tick(composeView)
                                onCollapseDock()
                            }
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(
                                imageVector = VelaIcons.ChevronDown,
                                contentDescription = "收起工具栏",
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(20.dp)
                            )
                        }
                    }
                }
            }
        }

        // Collapsed Expand Handle: Bottom-center >=48dp touch target — ZERO Android 10+ edge-back conflict!
        AnimatedVisibility(
            visible = !uiState.dockExpanded && !imeVisible,
            enter = fadeIn() + slideInVertically { it / 2 },
            exit = fadeOut() + slideOutVertically { it / 2 },
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = 6.dp)
        ) {
            Box(
                modifier = Modifier
                    .width(88.dp)
                    .height(48.dp)
                    .clip(RoundedCornerShape(24.dp))
                    .semantics { contentDescription = "展开工具栏" }
                    .clickable {
                        VelaHaptics.tick(composeView)
                        onExpandDock()
                    },
                contentAlignment = Alignment.Center
            ) {
                Surface(
                    color = VelaColors.GlassPill,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .width(26.dp)
                                .height(3.5.dp)
                                .background(VelaColors.AccentCyan.copy(alpha = 0.85f), RoundedCornerShape(2.dp))
                        )
                    }
                }
            }
        }
    }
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
            .size(buttonSize)
            .clip(CircleShape)
            .background(if (active) VelaColors.AccentCyan.copy(alpha = 0.24f) else Color.Transparent)
            .semantics { this.contentDescription = contentDescription }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = if (active) VelaColors.AccentCyan else VelaColors.TextPrimary,
            modifier = Modifier.size(iconSize)
        )
    }
}

@Composable
internal fun SessionKeycapChip(
    label: String,
    smartIndicator: Boolean = false,
    onClick: () -> Unit
) {
    Surface(
        color = VelaColors.ElevatedSurface,
        shape = RoundedCornerShape(10.dp),
        border = BorderStroke(
            1.dp,
            if (smartIndicator) VelaColors.AccentCyan.copy(alpha = 0.45f) else VelaColors.Hairline
        ),
        modifier = Modifier
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onClick)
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
