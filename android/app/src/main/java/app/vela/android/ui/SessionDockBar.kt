package app.vela.android.ui

import app.vela.android.R
import androidx.compose.ui.res.stringResource
import android.os.SystemClock
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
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
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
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
import androidx.compose.ui.platform.LocalLayoutDirection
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
import app.vela.android.input.MacModifiers
import app.vela.android.input.VelaShortcut
import app.vela.android.session.SessionUiState
import app.vela.android.session.WindowsLockUnlockPolicy
import kotlinx.coroutines.delay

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
 * Domain-neutral configuration for an optional extension button mounted in
 * [DockActionSlot.EXTRA_PRIMARY] (leaving base [DockActionSlot.VOICE] strictly dedicated to
 * local voice dictation across all editions).
 */
data class DockExtraActionConfig(
    val id: String,
    val icon: ImageVector,
    val label: String,
    val contentDescription: String,
    val active: Boolean = false,
    val accentColor: Color? = null,
    val badgeIcon: ImageVector? = null,
    val badgeColor: Color = VelaColors.WarningAmber,
    val onLongClickLabel: String? = null,
    val onLongClick: (() -> Unit)? = null,
    val onClick: () -> Unit
)

/**
 * Pure JVM-testable descriptor for a key in [SessionImeShortcutAccessoryBar].
 */
sealed class ImeAccessoryKey {
    abstract val id: String
    abstract val label: String
    abstract val contentDescription: String

    data class KeyTap(
        override val id: String,
        override val label: String,
        override val contentDescription: String,
        val macKeycode: Int
    ) : ImeAccessoryKey()

    data class ModifierToggle(
        override val id: String,
        override val label: String,
        override val contentDescription: String,
        val modifierBit: Int
    ) : ImeAccessoryKey()

    data object ExpandMore : ImeAccessoryKey() {
        override val id: String = "expand_more"
        override val label: String = "⋯"
        override val contentDescription: String = "展开更多快捷键"
    }
}

/**
 * Builds the canonical single-row IME shortcut accessory keys adapted to [hostOs]:
 * - macOS: `Esc`, `Tab`, `Ctrl`, `⌘`, `←`, `↑`, `↓`, `→`, and `⋯`
 * - Windows (`MacAdaptive` translation): `Esc`, `Tab`, `Ctrl`, `Alt` (`OPTION` bit, never a
 *   duplicate `Ctrl` disguised as `Win`), `←`, `↑`, `↓`, `→`, and `⋯`
 */
fun buildImeAccessoryKeys(hostOs: String = "macos"): List<ImeAccessoryKey> {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    return listOf(
        ImeAccessoryKey.KeyTap("esc", "Esc", "发送 Esc", macKeycode = 53),
        ImeAccessoryKey.KeyTap("tab", "Tab", "发送 Tab", macKeycode = 48),
        ImeAccessoryKey.ModifierToggle("ctrl", "Ctrl", "切换 Ctrl 修饰键", modifierBit = MacModifiers.CONTROL),
        if (isWindows) {
            ImeAccessoryKey.ModifierToggle(
                id = "alt",
                label = "Alt",
                contentDescription = "切换 Alt 修饰键",
                modifierBit = MacModifiers.OPTION
            )
        } else {
            ImeAccessoryKey.ModifierToggle(
                id = "meta",
                label = "⌘",
                contentDescription = "切换 Command 修饰键",
                modifierBit = MacModifiers.COMMAND
            )
        },
        ImeAccessoryKey.KeyTap("left", "←", "发送左方向键", macKeycode = 123),
        ImeAccessoryKey.KeyTap("up", "↑", "发送上方向键", macKeycode = 126),
        ImeAccessoryKey.KeyTap("down", "↓", "发送下方向键", macKeycode = 125),
        ImeAccessoryKey.KeyTap("right", "→", "发送右方向键", macKeycode = 124),
        ImeAccessoryKey.ExpandMore
    )
}

/**
 * Pure JVM-testable responsive width layout spec for [SessionImeShortcutAccessoryBar].
 *
 * Guarantees:
 * - `⋯` expand button is ALWAYS pinned outside the base-key strip (never scrolls off-screen)
 * - Every key cell fills the full 40dp bar height with zero dead inter-cell gaps
 * - All 8 base keys (`Esc`, `Tab`, `Ctrl`, `⌘`/`Alt`, `←`, `↑`, `↓`, `→`) fit without scrolling
 *   at `>= 320dp` (and comfortably at `>= 360dp`)
 */
data class ImeAccessoryBarLayoutSpec(
    val barHeightDp: Float,
    val pinnedExpandWidthDp: Float,
    val dividerWidthDp: Float,
    val requiresHorizontalScroll: Boolean,
    val textKeyWidthDp: Float,
    val arrowKeyWidthDp: Float
)

object ImeAccessoryBarLayoutPolicy {
    const val BAR_HEIGHT_DP = 40f
    const val PINNED_EXPAND_WIDTH_DP = 44f
    const val DIVIDER_WIDTH_DP = 1f
    const val MIN_NO_SCROLL_WIDTH_DP = 320f
    const val SCROLL_FALLBACK_TEXT_KEY_WIDTH_DP = 40f
    const val SCROLL_FALLBACK_ARROW_KEY_WIDTH_DP = 34f
    const val TEXT_KEY_WEIGHT = 1.12f
    const val ARROW_KEY_WEIGHT = 0.88f

    fun resolve(availableWidthDp: Float): ImeAccessoryBarLayoutSpec {
        val safeWidth = if (availableWidthDp.isFinite()) availableWidthDp.coerceAtLeast(0f) else 0f
        val baseAreaDp = (safeWidth - PINNED_EXPAND_WIDTH_DP - DIVIDER_WIDTH_DP).coerceAtLeast(0f)
        val requiresScroll = safeWidth < MIN_NO_SCROLL_WIDTH_DP
        val totalWeight = 4f * TEXT_KEY_WEIGHT + 4f * ARROW_KEY_WEIGHT // 8.0f
        val textWidth = if (requiresScroll) {
            SCROLL_FALLBACK_TEXT_KEY_WIDTH_DP
        } else {
            baseAreaDp * (TEXT_KEY_WEIGHT / totalWeight)
        }
        val arrowWidth = if (requiresScroll) {
            SCROLL_FALLBACK_ARROW_KEY_WIDTH_DP
        } else {
            baseAreaDp * (ARROW_KEY_WEIGHT / totalWeight)
        }
        return ImeAccessoryBarLayoutSpec(
            barHeightDp = BAR_HEIGHT_DP,
            pinnedExpandWidthDp = PINNED_EXPAND_WIDTH_DP,
            dividerWidthDp = DIVIDER_WIDTH_DP,
            requiresHorizontalScroll = requiresScroll,
            textKeyWidthDp = textWidth,
            arrowKeyWidthDp = arrowWidth
        )
    }
}

/**
 * Compact 40dp single-row OLED shortcut accessory bar docked directly above the Android soft
 * keyboard when IME is open, giving instant 1-tap access to `Esc`, `Tab`, sticky `Ctrl` / `⌘`/`Alt`,
 * arrow keys (`← ↑ ↓ →`), and a permanently pinned `⋯` button to expand full custom + app-aware
 * shortcuts. Every key cell spans the full 40dp height edge-to-edge with zero dead tap gaps.
 */
@Composable
fun SessionImeShortcutAccessoryBar(
    hostOs: String = "macos",
    customShortcuts: List<VelaShortcut> = emptyList(),
    activeAppBundleId: String = "",
    activeAppIsTerminal: Boolean = false,
    stickyModifiers: Int = 0,
    onStickyModifiersChanged: (Int) -> Unit = {},
    onSendKeyTap: (macKeycode: Int, modifiers: Int) -> Unit,
    onOpenShortcutEditor: () -> Unit = {},
    modifier: Modifier = Modifier
) {
    val composeView = LocalView.current
    val keys = remember(hostOs) { buildImeAccessoryKeys(hostOs) }
    val baseKeys = remember(keys) { keys.filter { it !is ImeAccessoryKey.ExpandMore } }
    val smartShortcuts = remember(activeAppBundleId, activeAppIsTerminal, customShortcuts) {
        AppAwareShortcutPresets.forApp(
            bundleId = activeAppBundleId,
            isTerminal = activeAppIsTerminal,
            existing = customShortcuts
        )
    }
    var localStickyModifiers by remember { mutableIntStateOf(stickyModifiers) }
    val latestOnStickyModifiersChanged by rememberUpdatedState(onStickyModifiersChanged)
    LaunchedEffect(stickyModifiers) {
        localStickyModifiers = stickyModifiers
    }
    // Always clear sticky modifiers when the IME accessory bar hides/disposes so modifiers never stick
    DisposableEffect(Unit) {
        onDispose {
            if (localStickyModifiers != 0) {
                localStickyModifiers = 0
                latestOnStickyModifiersChanged(0)
            }
        }
    }
    var expandedDrawer by remember { mutableStateOf(false) }

    fun updateSticky(next: Int) {
        localStickyModifiers = next
        latestOnStickyModifiersChanged(next)
    }

    Column(
        modifier = modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        AnimatedVisibility(
            visible = expandedDrawer,
            enter = fadeIn(tween(140)) + slideInVertically { it / 2 },
            exit = fadeOut(tween(120)) + slideOutVertically { it / 2 }
        ) {
            Surface(
                color = VelaColors.GlassPillHigh,
                border = BorderStroke(0.75.dp, VelaColors.Hairline),
                modifier = Modifier.fillMaxWidth()
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(40.dp)
                        .padding(horizontal = 4.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .fillMaxHeight()
                            .horizontalScroll(rememberScrollState()),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        customShortcuts.forEach { shortcut ->
                            val chipLabel = formatShortcutDisplayLabel(shortcut, hostOs)
                            ImeAccessoryDrawerKeyCell(
                                label = chipLabel,
                                contentDescription = "发送快捷键 $chipLabel",
                                smartIndicator = false,
                                onClick = {
                                    VelaHaptics.tick(composeView)
                                    onSendKeyTap(shortcut.macKeycode, shortcut.modifiers or localStickyModifiers)
                                    if (localStickyModifiers != 0) updateSticky(0)
                                }
                            )
                        }
                        if (customShortcuts.isNotEmpty() && smartShortcuts.isNotEmpty()) {
                            Box(
                                modifier = Modifier
                                    .padding(horizontal = 2.dp)
                                    .width(1.dp)
                                    .height(16.dp)
                                    .background(VelaColors.Divider)
                            )
                        }
                        smartShortcuts.forEach { shortcut ->
                            val chipLabel = formatShortcutDisplayLabel(shortcut, hostOs)
                            ImeAccessoryDrawerKeyCell(
                                label = chipLabel,
                                contentDescription = "发送智能快捷键 $chipLabel",
                                smartIndicator = true,
                                onClick = {
                                    VelaHaptics.tick(composeView)
                                    onSendKeyTap(shortcut.macKeycode, shortcut.modifiers or localStickyModifiers)
                                    if (localStickyModifiers != 0) updateSticky(0)
                                }
                            )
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
                            .fillMaxHeight()
                            .semantics {
                                contentDescription = "编辑自定义快捷键"
                                role = Role.Button
                            }
                            .clickable {
                                VelaHaptics.tick(composeView)
                                expandedDrawer = false
                                onOpenShortcutEditor()
                            }
                            .padding(horizontal = 4.dp, vertical = 4.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                            modifier = Modifier.fillMaxHeight()
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 8.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = "+ 自定义",
                                    color = VelaColors.AccentCyan,
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.Medium
                                )
                            }
                        }
                    }
                }
            }
        }

        Surface(
            color = VelaColors.GlassPillHigh,
            border = BorderStroke(0.75.dp, VelaColors.Hairline),
            modifier = Modifier
                .fillMaxWidth()
                .height(ImeAccessoryBarLayoutPolicy.BAR_HEIGHT_DP.dp)
        ) {
            BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
                val barSpec = remember(maxWidth) {
                    ImeAccessoryBarLayoutPolicy.resolve(maxWidth.value)
                }
                Row(
                    modifier = Modifier.fillMaxSize(),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    // Base 8 keys: full-height edge-to-edge touch cells (zero dead gaps);
                    // all 8 fit cleanly without scrolling at >= 320dp (including 360/390/412dp).
                    val baseRowModifier = if (barSpec.requiresHorizontalScroll) {
                        Modifier
                            .weight(1f)
                            .fillMaxHeight()
                            .horizontalScroll(rememberScrollState())
                    } else {
                        Modifier
                            .weight(1f)
                            .fillMaxHeight()
                    }
                    Row(
                        modifier = baseRowModifier,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        baseKeys.forEach { key ->
                            val isArrow = key.id == "left" || key.id == "up" || key.id == "down" || key.id == "right"
                            val cellModifier = if (barSpec.requiresHorizontalScroll) {
                                Modifier
                                    .width(
                                        if (isArrow) barSpec.arrowKeyWidthDp.dp else barSpec.textKeyWidthDp.dp
                                    )
                                    .fillMaxHeight()
                            } else {
                                Modifier
                                    .weight(
                                        if (isArrow) ImeAccessoryBarLayoutPolicy.ARROW_KEY_WEIGHT
                                        else ImeAccessoryBarLayoutPolicy.TEXT_KEY_WEIGHT
                                    )
                                    .fillMaxHeight()
                            }
                            when (key) {
                                is ImeAccessoryKey.KeyTap -> ImeAccessoryFullHeightKeyCell(
                                    label = key.label,
                                    contentDescription = key.contentDescription,
                                    active = false,
                                    smartIndicator = false,
                                    modifier = cellModifier,
                                    onClick = {
                                        VelaHaptics.tick(composeView)
                                        onSendKeyTap(key.macKeycode, localStickyModifiers)
                                        if (localStickyModifiers != 0) updateSticky(0)
                                    }
                                )
                                is ImeAccessoryKey.ModifierToggle -> {
                                    val isActive = (localStickyModifiers and key.modifierBit) != 0
                                    ImeAccessoryFullHeightKeyCell(
                                        label = key.label,
                                        contentDescription = key.contentDescription,
                                        active = isActive,
                                        smartIndicator = false,
                                        modifier = cellModifier,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            updateSticky(localStickyModifiers xor key.modifierBit)
                                        }
                                    )
                                }
                                ImeAccessoryKey.ExpandMore -> Unit
                            }
                        }
                    }

                    // Hairline divider separating pinned `⋯` from base keys
                    Box(
                        modifier = Modifier
                            .width(barSpec.dividerWidthDp.dp)
                            .height(20.dp)
                            .background(VelaColors.Divider)
                    )

                    // Permanently pinned `⋯` button (never scrolls off-screen)
                    ImeAccessoryFullHeightKeyCell(
                        label = ImeAccessoryKey.ExpandMore.label,
                        contentDescription = if (expandedDrawer) "收起更多快捷键" else ImeAccessoryKey.ExpandMore.contentDescription,
                        active = expandedDrawer,
                        smartIndicator = smartShortcuts.isNotEmpty() && !expandedDrawer,
                        modifier = Modifier
                            .width(barSpec.pinnedExpandWidthDp.dp)
                            .fillMaxHeight(),
                        onClick = {
                            VelaHaptics.tick(composeView)
                            expandedDrawer = !expandedDrawer
                        }
                    )
                }
            }
        }
    }
}

/**
 * Full-height (`40dp`) edge-to-edge touch cell with zero dead inter-cell gap; visual keycap is inset
 * inside the clickable bounds so every pixel along the bar responds reliably.
 */
@Composable
private fun ImeAccessoryFullHeightKeyCell(
    label: String,
    contentDescription: String,
    active: Boolean,
    smartIndicator: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit
) {
    Box(
        modifier = modifier
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .clickable(onClick = onClick)
            .padding(horizontal = 2.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center
    ) {
        Surface(
            color = if (active) VelaColors.AccentCyan.copy(alpha = 0.24f) else VelaColors.ElevatedSurface,
            shape = RoundedCornerShape(8.dp),
            border = BorderStroke(
                width = 0.75.dp,
                color = when {
                    active -> VelaColors.AccentCyan
                    smartIndicator -> VelaColors.AccentCyan.copy(alpha = 0.45f)
                    else -> VelaColors.Hairline
                }
            ),
            modifier = Modifier.fillMaxSize()
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterHorizontally),
                modifier = Modifier.fillMaxSize()
            ) {
                if (smartIndicator) {
                    Box(
                        modifier = Modifier
                            .size(4.dp)
                            .clip(CircleShape)
                            .background(VelaColors.AccentCyan)
                    )
                }
                Text(
                    text = label,
                    color = if (active) VelaColors.AccentCyan else VelaColors.TextPrimary,
                    fontSize = 11.5.sp,
                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1
                )
            }
        }
    }
}

/**
 * Full-height (`40dp`) variable-width key cell for the horizontally scrollable custom/smart drawer.
 */
@Composable
private fun ImeAccessoryDrawerKeyCell(
    label: String,
    contentDescription: String,
    smartIndicator: Boolean,
    onClick: () -> Unit
) {
    Box(
        modifier = Modifier
            .fillMaxHeight()
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .clickable(onClick = onClick)
            .padding(horizontal = 3.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center
    ) {
        Surface(
            color = VelaColors.ElevatedSurface,
            shape = RoundedCornerShape(8.dp),
            border = BorderStroke(
                width = 0.75.dp,
                color = if (smartIndicator) VelaColors.AccentCyan.copy(alpha = 0.45f) else VelaColors.Hairline
            ),
            modifier = Modifier.fillMaxHeight()
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                if (smartIndicator) {
                    Box(
                        modifier = Modifier
                            .size(4.dp)
                            .clip(CircleShape)
                            .background(VelaColors.AccentCyan)
                    )
                }
                Text(
                    text = label,
                    color = VelaColors.TextPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1
                )
            }
        }
    }
}

/**
 * Responsive Floating Liquid Glass Bottom Dock + Expandable Shortcut Strip +
 * IME Shortcut Accessory Bar + Edge-Back-Safe Collapsed Grabber (`>=48dp` touch target).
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
    onSwitchSpace: (direction: Int) -> Unit,
    autoImeLocked: Boolean = false,
    onToggleAutoImeLock: () -> Unit = {},
    oneHandedCapsulePreset: Boolean = false,
    onMissionControlTrigger: () -> Unit = {},
    extraPrimaryAction: DockExtraActionConfig? = null,
    sessionAutoImePaused: Boolean = autoImeLocked,
    onToggleSessionAutoImePaused: () -> Unit = onToggleAutoImeLock,
    onLayoutSpecResolved: (DockBarLayoutSpec) -> Unit = {},
    showImeAccessoryBar: Boolean = true,
    imeStickyModifiers: Int = 0,
    onImeStickyModifiersChanged: (Int) -> Unit = {},
    hideCollapsedHandle: Boolean = false
) {
    val composeView = LocalView.current
    val density = LocalDensity.current
    val layoutDirection = LocalLayoutDirection.current
    val imeVisible = uiState.imeVisible
    val autoImePaused = sessionAutoImePaused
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
    val latestOnMissionControlTrigger by rememberUpdatedState(onMissionControlTrigger)
    val latestOnSelectSwitcherItem by rememberUpdatedState<(QuickSwitcherItem) -> Unit> { picked ->
        when (picked) {
            is QuickSwitcherItem.HostItem -> onQuickSwitchHost(picked.hostId)
            is QuickSwitcherItem.DisplayItem -> onQuickSwitchDisplay(picked.hostId, picked.displayId)
        }
    }

    var showExpandedSwitcher by remember { mutableStateOf(false) }
    var expandedSwitcherSnapshot by remember { mutableStateOf(QuickSwitcherGestureSnapshot.EMPTY) }
    var expandedSwitcherGeneration by remember { mutableLongStateOf(0L) }
    var expandedScrubState by remember { mutableStateOf(QuickSwitcherScrubUiState(0f, null, false)) }
    var autoImeTooltipText by remember { mutableStateOf<String?>(null) }
    var autoImeTooltipToken by remember { mutableIntStateOf(0) }
    var rootOriginX by remember { mutableFloatStateOf(0f) }
    var rootOriginY by remember { mutableFloatStateOf(0f) }
    var expandedRowOriginX by remember { mutableFloatStateOf(0f) }
    var expandedRowOriginY by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(uiState.dockExpanded, imeVisible) {
        if (!uiState.dockExpanded || imeVisible) {
            showExpandedSwitcher = false
            expandedSwitcherSnapshot = QuickSwitcherGestureSnapshot.EMPTY
        }
    }

    LaunchedEffect(autoImeTooltipToken) {
        if (autoImeTooltipText != null) {
            delay(2_200L)
            autoImeTooltipText = null
        }
    }

    val safeDrawingInsets = WindowInsets.safeDrawing
    val safeHorizontalInsetDp = with(density) {
        maxOf(
            safeDrawingInsets.getLeft(density, layoutDirection),
            safeDrawingInsets.getRight(density, layoutDirection)
        ).toDp().value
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
        val hasExtraPrimary = extraPrimaryAction != null
        val layoutSpec = remember(maxWidth, quickSwitcherItems.size, hasExtraPrimary, safeHorizontalInsetDp) {
            DockBarLayoutPolicy.resolve(
                availableWidthDp = maxWidth.value,
                hasMultipleSwitcherTargets = quickSwitcherItems.size > 1,
                hasExtraPrimaryAction = hasExtraPrimary,
                safeHorizontalInsetDp = safeHorizontalInsetDp
            )
        }
        LaunchedEffect(layoutSpec) {
            onLayoutSpecResolved(layoutSpec)
        }
        val expandedThresholds = remember(density.density) {
            CollapsedHandleGestureThresholds.forDensity(density.density)
        }
        val expandedGestureSm = remember(expandedThresholds) {
            // Upward swipe on expanded dock uniquely opens Quick Switcher (no <220ms speed fork).
            ExpandedDockGestureStateMachine(
                thresholds = expandedThresholds,
                inwardActionMode = CollapsedHandleInwardActionMode.QUICK_SWITCHER,
                allowMissionControlFallback = false,
                quickFlickMissionControlEnabled = false
            )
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
            // Transient session-scoped auto-IME pause tooltip pill
            AnimatedVisibility(
                visible = autoImeTooltipText != null && uiState.dockExpanded && !imeVisible && !uiState.virtualGamepadVisible,
                enter = fadeIn(tween(150)) + slideInVertically { it / 2 },
                exit = fadeOut(tween(180)) + slideOutVertically { it / 2 }
            ) {
                Surface(
                    color = VelaColors.GlassPillHigh,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        0.75.dp,
                        if (autoImePaused) VelaColors.WarningAmber.copy(alpha = 0.55f) else VelaColors.AccentCyan.copy(alpha = 0.45f)
                    )
                ) {
                    Text(
                        text = autoImeTooltipText.orEmpty(),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                    )
                }
            }

            // Empty Virtual Desktop Smart Prompt (only on virtual display; auto-hides once any window is pulled or IME/virtual pad is open)
            val isVirtualDisplay = WindowSwitcherDisplayPolicy.isVirtualDisplayActive(
                activeDisplayId = uiState.activeDisplayId,
                hostSupportsDisplaySwitch = uiState.hostSupportsDisplaySwitch
            )
            AnimatedVisibility(
                visible = WindowSwitcherDisplayPolicy.shouldShowEmptyVirtualDesktopPrompt(
                    isVirtualDisplay = isVirtualDisplay,
                    isConnected = uiState.isConnected,
                    windowsList = windowsList,
                    dockExpanded = uiState.dockExpanded,
                    showShortcutStrip = uiState.showShortcutStrip,
                    imeVisible = imeVisible,
                    virtualGamepadVisible = uiState.virtualGamepadVisible
                ),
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

            // Expandable Shortcut Strip (host-OS-aware keycaps)
            val smartShortcuts = remember(uiState.activeAppBundleId, uiState.activeAppIsTerminal, customShortcuts) {
                AppAwareShortcutPresets.forApp(
                    bundleId = uiState.activeAppBundleId,
                    isTerminal = uiState.activeAppIsTerminal,
                    existing = customShortcuts
                )
            }
            AnimatedVisibility(
                visible = uiState.dockExpanded && uiState.showShortcutStrip && !imeVisible && !uiState.virtualGamepadVisible,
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
                                SessionKeycapChip(label = formatShortcutDisplayLabel(s, uiState.hostOs)) {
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
                                SessionKeycapChip(
                                    label = formatShortcutDisplayLabel(s, uiState.hostOs),
                                    smartIndicator = true
                                ) {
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
                        val editShortcutsCd = stringResource(R.string.dock_cd_edit_shortcuts)
                        Box(
                            modifier = Modifier
                                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                                .semantics {
                                    contentDescription = editShortcutsCd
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
                                    text = stringResource(R.string.dock_custom_shortcut_btn),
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
            // Supports tap (buttons), horizontal swipe (Spaces), AND upward swipe (Quick Switcher)
            AnimatedVisibility(
                visible = uiState.dockExpanded && !imeVisible && !uiState.virtualGamepadVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 }
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(layoutSpec.pillToCollapseGapDp.dp),
                    modifier = Modifier
                        .onGloballyPositioned { coords ->
                            val pos = coords.positionInRoot()
                            expandedRowOriginX = pos.x - rootOriginX
                            expandedRowOriginY = pos.y - rootOriginY
                        }
                        .pointerInput(containerW, expandedThresholds, expandedScrubStepPx, expandedGestureSm) {
                            awaitEachGesture {
                                // Observe in Initial pass WITHOUT consuming DOWN/small moves so child
                                // clickable / combinedClickable buttons still get instant native taps,
                                // long-presses & ripples.
                                val down = awaitFirstDown(
                                    requireUnconsumed = false,
                                    pass = PointerEventPass.Initial
                                )
                                val downContainerX = expandedRowOriginX + down.position.x
                                val downContainerY = expandedRowOriginY + down.position.y

                                // Freeze Quick Switcher target snapshot at gesture start (TOCTOU safe)
                                expandedSwitcherGeneration += 1L
                                val frozenSnapshot = QuickSwitcherGestureSnapshot(
                                    generation = expandedSwitcherGeneration,
                                    items = latestItems.toList()
                                )
                                expandedSwitcherSnapshot = frozenSnapshot

                                expandedGestureSm.onPointerDown(
                                    x = downContainerX,
                                    y = downContainerY,
                                    timeMs = SystemClock.uptimeMillis()
                                )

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
                                        val upEvent = expandedGestureSm.onPointerUp(
                                            timeMs = SystemClock.uptimeMillis()
                                        )
                                        when (upEvent) {
                                            is CollapsedHandleGestureEvent.SwitcherCommitted -> {
                                                val picked = frozenSnapshot.resolveCommittedTarget(
                                                    selectedIndex = upEvent.selectedIndex,
                                                    liveItems = latestItems
                                                )
                                                if (picked != null) {
                                                    VelaHaptics.confirm(composeView)
                                                    latestOnSelectSwitcherItem(picked)
                                                }
                                            }
                                            CollapsedHandleGestureEvent.TriggerMissionControl -> {
                                                VelaHaptics.gestureEnd(composeView)
                                                latestOnMissionControlTrigger()
                                            }
                                            else -> Unit
                                        }
                                        pointerUpHandled = true
                                        break
                                    }

                                    val moveEvent = expandedGestureSm.onPointerMove(
                                        x = containerX,
                                        y = containerY,
                                        initialIndex = frozenSnapshot.initialActiveIndex,
                                        stepPx = expandedScrubStepPx,
                                        itemCount = frozenSnapshot.items.size,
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
                                        CollapsedHandleGestureEvent.TriggerMissionControl -> {
                                            VelaHaptics.gestureEnd(composeView)
                                            latestOnMissionControlTrigger()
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
                                expandedSwitcherSnapshot = QuickSwitcherGestureSnapshot.EMPTY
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
                                horizontal = layoutSpec.pillHorizontalPaddingDp.dp,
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
                                                stringResource(R.string.dock_cd_mode_direct)
                                            } else {
                                                stringResource(R.string.dock_cd_mode_trackpad)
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
                                            contentDescription = if (autoImePaused) {
                                                stringResource(R.string.dock_cd_keyboard_paused)
                                            } else {
                                                stringResource(R.string.dock_cd_keyboard_unpaused)
                                            },
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            accentRingColor = if (autoImePaused) VelaColors.WarningAmber else null,
                                            badgeIcon = if (autoImePaused) VelaIcons.Lock else null,
                                            badgeColor = VelaColors.WarningAmber,
                                            onLongClickLabel = if (autoImePaused) {
                                                stringResource(R.string.dock_cd_keyboard_resume_action)
                                            } else {
                                                stringResource(R.string.dock_cd_keyboard_pause_action)
                                            },
                                            onLongClick = {
                                                VelaHaptics.longPress(composeView)
                                                val willPause = !autoImePaused
                                                autoImeTooltipText = if (willPause) {
                                                    composeView.context.getString(R.string.dock_toast_auto_ime_paused)
                                                } else {
                                                    composeView.context.getString(R.string.dock_toast_auto_ime_resumed)
                                                }
                                                autoImeTooltipToken += 1
                                                onToggleSessionAutoImePaused()
                                            },
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onShowKeyboard()
                                            }
                                        )
                                        DockActionSlot.VOICE -> SessionCapsuleIconButton(
                                            icon = VelaIcons.Waveform,
                                            contentDescription = if (uiState.isListeningVoice) {
                                                stringResource(R.string.dock_cd_voice_stop)
                                            } else {
                                                stringResource(R.string.dock_cd_voice_start)
                                            },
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
                                            isVirtualDisplay = isVirtualDisplay,
                                            visualSize = dockButtonSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onOpenWindowsOverview()
                                            }
                                        )
                                        DockActionSlot.SCREEN_SWITCHER -> SessionCapsuleIconButton(
                                            icon = VelaIcons.MacMonitor,
                                            contentDescription = stringResource(R.string.dock_cd_switch_host_display),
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
                                            contentDescription = stringResource(if (uiState.showShortcutStrip) R.string.dock_cd_collapse_shortcuts else R.string.dock_cd_expand_shortcuts),
                                            active = uiState.showShortcutStrip,
                                            buttonSize = dockButtonSize,
                                            iconSize = dockIconSize,
                                            onClick = {
                                                VelaHaptics.tick(composeView)
                                                onToggleShortcutStrip()
                                            }
                                        )
                                        DockActionSlot.EXTRA_PRIMARY -> {
                                            val extra = extraPrimaryAction
                                            if (extra != null) {
                                                SessionCapsuleIconButton(
                                                    icon = extra.icon,
                                                    contentDescription = extra.contentDescription,
                                                    active = extra.active,
                                                    buttonSize = dockButtonSize,
                                                    iconSize = dockIconSize,
                                                    accentRingColor = extra.accentColor,
                                                    badgeIcon = extra.badgeIcon,
                                                    badgeColor = extra.badgeColor,
                                                    onLongClickLabel = extra.onLongClickLabel,
                                                    onLongClick = extra.onLongClick?.let { longClick ->
                                                        {
                                                            VelaHaptics.longPress(composeView)
                                                            longClick()
                                                        }
                                                    },
                                                    onClick = {
                                                        VelaHaptics.tick(composeView)
                                                        extra.onClick()
                                                    }
                                                )
                                            }
                                        }
                                        DockActionSlot.MORE -> SessionCapsuleIconButton(
                                            icon = VelaIcons.MoreHorizontal,
                                            contentDescription = stringResource(R.string.dock_cd_more_settings),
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

                            // Subtle Space-swipe / One-Handed Capsule discovery micro-cue
                            val cueDotColor = if (oneHandedCapsulePreset) {
                                VelaColors.AccentCyan.copy(alpha = 0.48f)
                            } else {
                                VelaColors.TextTertiary.copy(alpha = 0.55f)
                            }
                            val cueBarColor = if (oneHandedCapsulePreset) {
                                VelaColors.AccentCyan.copy(alpha = 0.78f)
                            } else {
                                VelaColors.TextTertiary.copy(alpha = 0.65f)
                            }
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = Modifier.padding(top = 1.dp, bottom = 1.dp)
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(3.dp)
                                        .background(cueDotColor, CircleShape)
                                )
                                Box(
                                    modifier = Modifier
                                        .width(18.dp)
                                        .height(2.5.dp)
                                        .background(cueBarColor, RoundedCornerShape(2.dp))
                                )
                                Box(
                                    modifier = Modifier
                                        .size(3.dp)
                                        .background(cueDotColor, CircleShape)
                                )
                            }
                        }
                    }

                    // Detached circular collapse handle: >= 48dp hit target with compact visual chrome
                    val collapseBarCd = stringResource(R.string.dock_cd_collapse_bar)
                    Box(
                        modifier = Modifier
                            .sizeIn(minWidth = minTouchSize, minHeight = minTouchSize)
                            .semantics {
                                contentDescription = collapseBarCd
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

        // Single-row IME Shortcut Accessory Bar directly above Android soft keyboard
        AnimatedVisibility(
            visible = showImeAccessoryBar && imeVisible && !uiState.virtualGamepadVisible,
            enter = fadeIn(tween(140)) + slideInVertically { it / 2 },
            exit = fadeOut(tween(120)) + slideOutVertically { it / 2 },
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .imePadding()
        ) {
            SessionImeShortcutAccessoryBar(
                hostOs = uiState.hostOs,
                customShortcuts = customShortcuts,
                activeAppBundleId = uiState.activeAppBundleId,
                activeAppIsTerminal = uiState.activeAppIsTerminal,
                stickyModifiers = imeStickyModifiers,
                onStickyModifiersChanged = onImeStickyModifiersChanged,
                onSendKeyTap = onSendKeyTap,
                onOpenShortcutEditor = onOpenShortcutEditor
            )
        }

        // Full-Screen Quick Switcher CoverFlow Preview Carousel triggered via swipe-up gesture
        // (rendered from frozen snapshot) OR 1-tap Screen/Host Switcher button (live items).
        val activeTapMode = showTapSwitcher && !showExpandedSwitcher
        val displayedSwitcherItems = if (activeTapMode) quickSwitcherItems else expandedSwitcherSnapshot.items
        AnimatedVisibility(
            visible = (showExpandedSwitcher || showTapSwitcher) && displayedSwitcherItems.isNotEmpty(),
            enter = fadeIn(tween(130)),
            exit = fadeOut(tween(150)),
            modifier = Modifier.fillMaxSize()
        ) {
            val tapInitialIdx = activeQuickSwitcherIndex(displayedSwitcherItems)
            QuickSwitcherOverlay(
                items = displayedSwitcherItems,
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
        visible = !hideCollapsedHandle && !uiState.dockExpanded && !imeVisible && !uiState.virtualGamepadVisible,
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
        oneHandedCapsulePreset = oneHandedCapsulePreset,
        onMissionControlTrigger = onMissionControlTrigger,
        modifier = Modifier.fillMaxSize()
    )
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun SessionCapsuleIconButton(
    icon: ImageVector,
    contentDescription: String,
    active: Boolean = false,
    buttonSize: Dp = 40.dp,
    iconSize: Dp = 20.dp,
    accentRingColor: Color? = null,
    badgeIcon: ImageVector? = null,
    badgeColor: Color = VelaColors.WarningAmber,
    onLongClickLabel: String? = null,
    onLongClick: (() -> Unit)? = null,
    onClick: () -> Unit
) {
    val interactionModifier = if (onLongClick != null) {
        Modifier.combinedClickable(
            onClick = onClick,
            onLongClick = onLongClick,
            onLongClickLabel = onLongClickLabel
        )
    } else {
        Modifier.clickable(onClick = onClick)
    }
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .then(interactionModifier),
        contentAlignment = Alignment.Center
    ) {
        Box(
            modifier = Modifier.size(buttonSize),
            contentAlignment = Alignment.Center
        ) {
            val circleBackground = when {
                active -> VelaColors.AccentCyan.copy(alpha = 0.24f)
                accentRingColor != null -> accentRingColor.copy(alpha = 0.14f)
                else -> Color.Transparent
            }
            val circleBorder = if (!active && accentRingColor != null) {
                Modifier.border(0.9.dp, accentRingColor.copy(alpha = 0.48f), CircleShape)
            } else {
                Modifier
            }
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .clip(CircleShape)
                    .background(circleBackground)
                    .then(circleBorder),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = icon,
                    contentDescription = null,
                    tint = when {
                        active -> VelaColors.AccentCyan
                        accentRingColor != null -> VelaColors.TextPrimary.copy(alpha = 0.82f)
                        else -> VelaColors.TextPrimary
                    },
                    modifier = Modifier.size(iconSize)
                )
            }
            if (badgeIcon != null) {
                Box(
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .offset(x = 1.dp, y = 1.dp)
                        .size(14.dp)
                        .clip(CircleShape)
                        .background(badgeColor)
                        .border(1.dp, VelaColors.CardSurface, CircleShape),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = badgeIcon,
                        contentDescription = null,
                        tint = VelaColors.OnAccent,
                        modifier = Modifier.size(8.5.dp)
                    )
                }
            }
        }
    }
}

@Composable
internal fun SessionKeycapChip(
    label: String,
    smartIndicator: Boolean = false,
    onClick: () -> Unit
) {
    val sendShortcutCd = stringResource(R.string.dock_cd_send_shortcut_format, label)
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                contentDescription = sendShortcutCd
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
