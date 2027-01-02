package app.vela.android.ui

import android.content.Context
import app.vela.android.R
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.platform.LocalContext
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import kotlin.math.abs

private val MonogramPalette = listOf(
    Color(0xFF2AD1E3) to Color(0xFF0E7C91),
    Color(0xFF149EB8) to Color(0xFF085970),
    Color(0xFF30D158) to Color(0xFF1A8E38),
    Color(0xFFFF9F0A) to Color(0xFFC86F00),
    Color(0xFFFF375F) to Color(0xFFC1193F),
    Color(0xFF64D2FF) to Color(0xFF1D88B8),
    Color(0xFFBF5AF2) to Color(0xFF812DB3),
    Color(0xFF32D74B) to Color(0xFF1B8830)
)

@Composable
fun MacAppIconBadge(
    bundleId: String,
    appName: String,
    icon: ImageBitmap?,
    size: Dp,
    modifier: Modifier = Modifier,
    cornerRadius: Dp = size * 0.24f
) {
    val shape = RoundedCornerShape(cornerRadius)
    if (icon != null) {
        Image(
            bitmap = icon,
            contentDescription = appName.ifBlank { bundleId },
            contentScale = ContentScale.Crop,
            modifier = modifier
                .size(size)
                .clip(shape)
        )
    } else {
        val key = bundleId.ifBlank { appName }
        val (topColor, bottomColor) = MonogramPalette[abs(key.hashCode()) % MonogramPalette.size]
        val initial = appName.trim().firstOrNull()?.uppercaseChar()?.toString() ?: "?"
        Box(
            modifier = modifier
                .size(size)
                .clip(shape)
                .background(Brush.verticalGradient(listOf(topColor, bottomColor)))
                .border(0.5.dp, VelaColors.Hairline, shape),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = initial,
                color = Color.White,
                fontSize = (size.value * 0.44f).sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1
            )
        }
    }
}

/**
 * Bottom Liquid Glass capsule Window Switcher slot:
 * Displays actual crisp 24dp rounded Mac App Icon + subtle count/active indicator when there are
 * pulled windows or an active app with cached icon, falling back to `VelaIcons.WindowStack`.
 */
internal data class WindowSwitcherDisplayCopy(
    val activeScreenFilterLabel: String,
    val activeScreenBadgeLabel: String,
    val pullActionDescription: String,
    val focusActionDescription: String,
    val otherScreenFocusDescription: String,
    val pullButtonLabel: String,
    val returnTargetLabel: String,
    val returnAllInProgressToast: String,
    val returnAllToast: String,
    val capsuleCountLocationLabel: String
)

internal enum class WindowCardTapBehavior {
    FOCUS_WINDOW
}

internal object WindowSwitcherDisplayPolicy {
    /**
     * Clicking a window card ALWAYS focuses that window without mutating its display assignment;
     * moving a window across screens requires explicitly tapping the "移到此屏" action pill.
     */
    fun cardTapBehavior(@Suppress("UNUSED_PARAMETER") windowOnCurrentDisplay: Boolean): WindowCardTapBehavior =
        WindowCardTapBehavior.FOCUS_WINDOW

    fun shouldShowPullToCurrentScreenPill(windowOnCurrentDisplay: Boolean): Boolean =
        !windowOnCurrentDisplay

    fun isVirtualDisplayActive(activeDisplayId: String, hostSupportsDisplaySwitch: Boolean): Boolean {
        if (!hostSupportsDisplaySwitch) return true
        return activeDisplayId.isBlank() || activeDisplayId.equals("virtual", ignoreCase = true)
    }

    fun shouldShowEmptyVirtualDesktopPrompt(
        isVirtualDisplay: Boolean,
        isConnected: Boolean,
        windowsList: List<MacWindowItem>,
        dockExpanded: Boolean,
        showShortcutStrip: Boolean,
        imeVisible: Boolean,
        virtualGamepadVisible: Boolean
    ): Boolean =
        isVirtualDisplay &&
            isConnected &&
            windowsList.isNotEmpty() &&
            windowsList.none { it.onVirtual } &&
            dockExpanded &&
            !showShortcutStrip &&
            !imeVisible &&
            !virtualGamepadVisible

    fun copyForDisplay(isVirtualDisplay: Boolean): WindowSwitcherDisplayCopy =
        if (isVirtualDisplay) {
            WindowSwitcherDisplayCopy(
                activeScreenFilterLabel = "手机副屏",
                activeScreenBadgeLabel = "副屏",
                pullActionDescription = "点击拉入副屏",
                focusActionDescription = "当前在副屏，点击聚焦",
                otherScreenFocusDescription = "点击聚焦，点「移到此屏」拉入副屏",
                pullButtonLabel = "移到此屏",
                returnTargetLabel = "主屏",
                returnAllInProgressToast = "正在归位窗口…",
                returnAllToast = "已将副屏窗口全部归位",
                capsuleCountLocationLabel = "副屏"
            )
        } else {
            WindowSwitcherDisplayCopy(
                activeScreenFilterLabel = "当前屏幕",
                activeScreenBadgeLabel = "当前屏",
                pullActionDescription = "点击拉入当前屏",
                focusActionDescription = "当前在当前屏，点击聚焦",
                otherScreenFocusDescription = "点击聚焦，点「移到此屏」拉入当前屏",
                pullButtonLabel = "移到此屏",
                returnTargetLabel = "原屏",
                returnAllInProgressToast = "正在归位窗口…",
                returnAllToast = "已将拉取窗口全部归位",
                capsuleCountLocationLabel = "当前屏幕"
            )
        }

    fun copyForDisplay(context: Context, isVirtualDisplay: Boolean): WindowSwitcherDisplayCopy =
        if (isVirtualDisplay) {
            WindowSwitcherDisplayCopy(
                activeScreenFilterLabel = context.getString(R.string.switcher_filter_virtual),
                activeScreenBadgeLabel = context.getString(R.string.switcher_badge_virtual),
                pullActionDescription = context.getString(R.string.switcher_action_pull_virtual),
                focusActionDescription = context.getString(R.string.switcher_action_focus_virtual),
                otherScreenFocusDescription = context.getString(R.string.switcher_action_other_screen_focus_virtual),
                pullButtonLabel = context.getString(R.string.switcher_pull_button_label),
                returnTargetLabel = context.getString(R.string.switcher_return_target_primary),
                returnAllInProgressToast = context.getString(R.string.switcher_return_all_in_progress_toast),
                returnAllToast = context.getString(R.string.session_windows_returned_toast),
                capsuleCountLocationLabel = context.getString(R.string.switcher_location_virtual)
            )
        } else {
            WindowSwitcherDisplayCopy(
                activeScreenFilterLabel = context.getString(R.string.switcher_filter_current),
                activeScreenBadgeLabel = context.getString(R.string.switcher_badge_current),
                pullActionDescription = context.getString(R.string.switcher_action_pull_current),
                focusActionDescription = context.getString(R.string.switcher_action_focus_current),
                otherScreenFocusDescription = context.getString(R.string.switcher_action_other_screen_focus_current),
                pullButtonLabel = context.getString(R.string.switcher_pull_button_label),
                returnTargetLabel = context.getString(R.string.switcher_return_target_original),
                returnAllInProgressToast = context.getString(R.string.switcher_return_all_in_progress_toast),
                returnAllToast = context.getString(R.string.session_pulled_windows_returned_toast),
                capsuleCountLocationLabel = context.getString(R.string.switcher_location_current)
            )
        }
}

@Composable
fun CapsuleAppSwitcherButton(
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    activeAppBundleId: String,
    activeAppName: String,
    isVirtualDisplay: Boolean = true,
    visualSize: Dp = 40.dp,
    onClick: () -> Unit
) {
    val pulledWindows = windowsList.filter { it.onVirtual }
    val activeIcon = activeAppBundleId.takeIf { it.isNotBlank() }?.let { appIcons[it] }
    val featuredPulled = pulledWindows.firstOrNull {
        activeAppBundleId.isNotBlank() && it.bundleId == activeAppBundleId
    } ?: pulledWindows.firstOrNull()
    val displayIcon = activeIcon ?: featuredPulled?.let { appIcons[it.bundleId] }
    val showAppBadge = pulledWindows.isNotEmpty() || displayIcon != null
    val accessibilityLabel = if (pulledWindows.isNotEmpty()) {
        stringResource(
            if (isVirtualDisplay) R.string.switcher_cd_with_count_format
            else R.string.switcher_cd_with_count_current_format,
            pulledWindows.size
        )
    } else {
        stringResource(R.string.switcher_cd_open)
    }

    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                contentDescription = accessibilityLabel
                role = Role.Button
            }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Box(
            modifier = Modifier
                .size(visualSize)
                .clip(CircleShape),
            contentAlignment = Alignment.Center
        ) {
            if (showAppBadge) {
                Box(modifier = Modifier.size(28.dp), contentAlignment = Alignment.Center) {
                    MacAppIconBadge(
                        bundleId = activeAppBundleId.ifBlank { featuredPulled?.bundleId.orEmpty() },
                        appName = activeAppName.ifBlank { featuredPulled?.appName.orEmpty() },
                        icon = displayIcon,
                        size = 24.dp,
                        cornerRadius = 6.dp,
                        modifier = Modifier.border(0.75.dp, VelaColors.HairlineStrong, RoundedCornerShape(6.dp))
                    )
                    if (pulledWindows.size > 1) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomEnd)
                                .size(14.dp)
                                .clip(CircleShape)
                                .background(VelaColors.AccentBlue)
                                .border(1.2.dp, VelaColors.GlassPill, CircleShape),
                            contentAlignment = Alignment.Center
                        ) {
                            Text(
                                text = pulledWindows.size.coerceAtMost(9).toString(),
                                color = VelaColors.OnAccent,
                                fontSize = 8.sp,
                                fontWeight = FontWeight.Bold,
                                lineHeight = 8.sp
                            )
                        }
                    } else {
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomEnd)
                                .size(8.dp)
                                .clip(CircleShape)
                                .background(
                                    if (pulledWindows.isNotEmpty()) VelaColors.ConnectedGreen
                                    else VelaColors.AccentBlue
                                )
                                .border(1.2.dp, VelaColors.GlassPill, CircleShape)
                        )
                    }
                }
            } else {
                Icon(
                    imageVector = VelaIcons.WindowStack,
                    contentDescription = null,
                    tint = VelaColors.TextPrimary,
                    modifier = Modifier.size(20.dp)
                )
            }
        }
    }
}

/**
 * Sleek floating prompt shown above the bottom capsule when the virtual display has no windows yet.
 */
@Composable
fun EmptyVirtualDesktopPrompt(
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    onClick: () -> Unit
) {
    val previewApps = windowsList
        .distinctBy { it.bundleId.ifBlank { it.appName } }
        .take(3)
    val emptyOpenCd = stringResource(R.string.switcher_cd_empty_open)

    Box(
        modifier = Modifier
            .heightIn(min = 48.dp)
            .semantics {
                contentDescription = emptyOpenCd
                role = Role.Button
            }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(20.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                if (previewApps.isNotEmpty()) {
                    val iconSize = 20.dp
                    val step = 12.dp
                    val totalWidth = iconSize + step * (previewApps.size - 1)
                    Box(
                        modifier = Modifier
                            .width(totalWidth)
                            .height(iconSize)
                    ) {
                        previewApps.forEachIndexed { idx, app ->
                            Box(
                                modifier = Modifier
                                    .padding(start = step * idx)
                                    .size(iconSize)
                                    .clip(RoundedCornerShape(6.dp))
                                    .border(1.5.dp, VelaColors.GlassPillHigh, RoundedCornerShape(6.dp))
                            ) {
                                MacAppIconBadge(
                                    bundleId = app.bundleId,
                                    appName = app.appName,
                                    icon = appIcons[app.bundleId],
                                    size = iconSize,
                                    cornerRadius = 6.dp
                                )
                            }
                        }
                    }
                }
                Text(
                    text = stringResource(R.string.switcher_empty_cta),
                    color = VelaColors.TextPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Icon(
                    imageVector = VelaIcons.ChevronRight,
                    contentDescription = null,
                    tint = VelaColors.TextSecondary,
                    modifier = Modifier.size(14.dp)
                )
            }
        }
    }
}

private sealed interface ScreenFilter {
    data object All : ScreenFilter
    data object Virtual : ScreenFilter
    data class Physical(val displayIndex: Int) : ScreenFilter
}

/**
 * Mac Mission Control / 全览 visual card grid sheet body (rendered inside `ImmersiveOledSheet`).
 */
@Composable
fun VelaAppSwitcherSheetContent(
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    windowThumbnails: Map<Int, ImageBitmap>,
    activeAppBundleId: String,
    isVirtualDisplay: Boolean = true,
    onRefresh: () -> Unit,
    onReturnAll: () -> Unit,
    onFocusWindow: (Int) -> Unit,
    onReturnWindow: (Int) -> Unit,
    onPullWindow: (Int) -> Unit
) {
    val context = LocalContext.current
    val displayCopy = WindowSwitcherDisplayPolicy.copyForDisplay(context, isVirtualDisplay)
    val pulledCount = windowsList.count { it.onVirtual }
    val physicalDisplayIndices = remember(windowsList) {
        windowsList.filterNot { it.onVirtual }
            .map { it.displayIndex }
            .distinct()
            .sorted()
    }
    var selectedFilter by remember { mutableStateOf<ScreenFilter>(ScreenFilter.All) }

    // Reset filter cleanly if the selected bucket disappears (e.g. last virtual window returned).
    LaunchedEffect(pulledCount, physicalDisplayIndices) {
        when (val f = selectedFilter) {
            is ScreenFilter.Virtual -> if (pulledCount == 0) selectedFilter = ScreenFilter.All
            is ScreenFilter.Physical -> if (f.displayIndex !in physicalDisplayIndices) selectedFilter = ScreenFilter.All
            ScreenFilter.All -> Unit
        }
    }

    val filteredWindows = remember(windowsList, selectedFilter) {
        val base = when (val f = selectedFilter) {
            ScreenFilter.All -> windowsList
            ScreenFilter.Virtual -> windowsList.filter { it.onVirtual }
            is ScreenFilter.Physical -> windowsList.filter { !it.onVirtual && it.displayIndex == f.displayIndex }
        }
        // Keep virtual-display windows first when viewing "全部" so active work is always at hand.
        base.sortedWith(compareByDescending<MacWindowItem> { it.onVirtual }.thenBy { it.displayIndex })
    }

    val needsShimmer = remember(filteredWindows, windowThumbnails) {
        filteredWindows.any { windowThumbnails[it.windowId] == null }
    }
    val shimmerAlpha = if (needsShimmer) {
        val shimmerTransition = rememberInfiniteTransition(label = "thumbShimmer")
        val animated by shimmerTransition.animateFloat(
            initialValue = 0.06f,
            targetValue = 0.16f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 900, easing = LinearEasing),
                repeatMode = RepeatMode.Reverse
            ),
            label = "thumbShimmerAlpha"
        )
        animated
    } else {
        0.08f
    }

    val config = LocalConfiguration.current
    val isNarrowScreen = config.screenWidthDp < 380

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = if (isNarrowScreen) 14.dp else 18.dp)
            .padding(bottom = 22.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        // Header: "窗口全览" + "全部归位" (when pulled > 0) + "刷新" (all >= 48dp hit targets)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = stringResource(R.string.switcher_title),
                fontSize = if (isNarrowScreen) 17.sp else 19.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.TextPrimary
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp)
            ) {
                if (pulledCount > 0) {
                    TextButton(
                        onClick = onReturnAll,
                        modifier = Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                    ) {
                        Text(stringResource(R.string.switcher_restore_all), color = VelaColors.DestructiveRed, fontSize = 13.sp)
                    }
                }
                TextButton(
                    onClick = onRefresh,
                    modifier = Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                ) {
                    Text(stringResource(R.string.common_refresh), color = VelaColors.AccentBlue, fontSize = 13.sp)
                }
            }
        }

        if (windowsList.isEmpty()) {
            Text(
                text = stringResource(R.string.switcher_loading),
                fontSize = 14.sp,
                color = VelaColors.TextSecondary,
                modifier = Modifier.padding(vertical = 24.dp)
            )
            return
        }

        // Top horizontal Screen Filter Pills
        val filters = buildList {
            add(ScreenFilter.All to context.getString(R.string.common_all))
            if (pulledCount > 0) {
                add(ScreenFilter.Virtual to displayCopy.activeScreenFilterLabel)
            }
            physicalDisplayIndices.forEach { idx ->
                add(ScreenFilter.Physical(idx) to context.getString(R.string.switcher_filter_screen_format, idx))
            }
        }
        LazyRow(
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            modifier = Modifier.fillMaxWidth()
        ) {
            items(filters, key = { it.second }) { (filter, label) ->
                val isSelected = selectedFilter == filter
                Box(
                    modifier = Modifier
                        .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                        .semantics {
                            contentDescription = context.getString(R.string.switcher_cd_filter_format, label)
                            role = Role.Tab
                            selected = isSelected
                        }
                        .clickable { selectedFilter = filter },
                    contentAlignment = Alignment.Center
                ) {
                    Surface(
                        color = if (isSelected) VelaColors.AccentBlue.copy(alpha = 0.24f) else VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(
                            width = 1.dp,
                            color = if (isSelected) VelaColors.AccentBlue.copy(alpha = 0.7f) else VelaColors.Hairline
                        )
                    ) {
                        Text(
                            text = label,
                            fontSize = 12.sp,
                            fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Medium,
                            color = if (isSelected) VelaColors.TextPrimary else VelaColors.TextSecondary,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                        )
                    }
                }
            }
        }

        // Responsive Visual Card Grid (2 cols Phone Portrait / 3 cols Landscape & Foldable / 4 cols Tablet)
        val screenWidthDp = config.screenWidthDp.dp
        val dynamicGridMaxHeight = (config.screenHeightDp * 0.68f).dp.coerceIn(220.dp, 640.dp)
        BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
            val layoutWidth = maxOf(maxWidth, screenWidthDp)
            val columns = when {
                layoutWidth >= 840.dp && maxWidth >= 600.dp -> 4
                layoutWidth >= 560.dp && maxWidth >= 420.dp -> 3
                else -> 2
            }

            if (filteredWindows.isEmpty()) {
                Text(
                    text = stringResource(R.string.switcher_empty_screen),
                    fontSize = 13.sp,
                    color = VelaColors.TextTertiary,
                    modifier = Modifier.padding(vertical = 20.dp)
                )
            } else {
                LazyVerticalGrid(
                    columns = GridCells.Fixed(columns),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = dynamicGridMaxHeight)
                ) {
                    items(filteredWindows, key = { it.windowId }) { w ->
                        MissionControlWindowCard(
                            window = w,
                            appIcon = appIcons[w.bundleId],
                            thumbnail = windowThumbnails[w.windowId],
                            isActive = w.onVirtual && activeAppBundleId.isNotBlank() && w.bundleId == activeAppBundleId,
                            shimmerAlpha = shimmerAlpha,
                            isVirtualDisplay = isVirtualDisplay,
                            displayCopy = displayCopy,
                            onFocusClick = { onFocusWindow(w.windowId) },
                            onPullClick = { onPullWindow(w.windowId) },
                            onReturnClick = { onReturnWindow(w.windowId) }
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun MissionControlWindowCard(
    window: MacWindowItem,
    appIcon: ImageBitmap?,
    thumbnail: ImageBitmap?,
    isActive: Boolean,
    shimmerAlpha: Float,
    isVirtualDisplay: Boolean,
    displayCopy: WindowSwitcherDisplayCopy,
    onFocusClick: () -> Unit,
    onPullClick: () -> Unit,
    onReturnClick: () -> Unit
) {
    val context = LocalContext.current
    val cardShape = RoundedCornerShape(14.dp)
    val borderColor = when {
        isActive -> VelaColors.AccentBlue
        window.onVirtual -> VelaColors.ConnectedGreen.copy(alpha = 0.55f)
        else -> VelaColors.Hairline
    }

    val cardDescription = buildString {
        append(window.appName.ifBlank { context.getString(R.string.switcher_default_window) })
        if (window.title.isNotBlank() && window.title != window.appName) {
            append("，")
            append(window.title)
        }
        append(
            if (window.onVirtual) {
                context.getString(R.string.switcher_cd_on_virtual_with_desc_format, displayCopy.focusActionDescription)
            } else {
                context.getString(
                    R.string.switcher_cd_on_screen_with_desc_format,
                    window.displayIndex,
                    displayCopy.otherScreenFocusDescription
                )
            }
        )
    }

    Surface(
        color = VelaColors.CardSurface,
        shape = cardShape,
        border = BorderStroke(if (isActive) 1.5.dp else 1.dp, borderColor),
        modifier = Modifier
            .fillMaxWidth()
            .clip(cardShape)
            .semantics {
                contentDescription = cardDescription
                role = Role.Button
            }
            .clickable(onClick = onFocusClick)
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // 16:10 live window preview with subtle shimmer/icon fallback
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(16f / 10f)
                    .background(Color(0xFF0B0C0F))
            ) {
                if (thumbnail != null) {
                    Image(
                        bitmap = thumbnail,
                        contentDescription = window.title.ifBlank { window.appName },
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize()
                    )
                } else {
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .background(Color.White.copy(alpha = shimmerAlpha)),
                        contentAlignment = Alignment.Center
                    ) {
                        MacAppIconBadge(
                            bundleId = window.bundleId,
                            appName = window.appName,
                            icon = appIcon,
                            size = 34.dp,
                            cornerRadius = 9.dp
                        )
                    }
                }

                // Top-left status/display badge
                Surface(
                    color = if (window.onVirtual) {
                        VelaColors.ConnectedGreen.copy(alpha = 0.88f)
                    } else {
                        Color(0xB8111216)
                    },
                    shape = RoundedCornerShape(8.dp),
                    border = if (window.onVirtual) null else BorderStroke(0.5.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .align(Alignment.TopStart)
                        .padding(6.dp)
                ) {
                    Text(
                        text = if (window.onVirtual) displayCopy.activeScreenBadgeLabel else stringResource(R.string.switcher_filter_screen_format, window.displayIndex),
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (window.onVirtual) Color(0xFF04140A) else VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                    )
                }

                // Top-right explicit display-transfer action:
                // - On current screen: circular "↩" return button (48dp hit target)
                // - On another screen: explicit "移到此屏" pill (48dp hit target) so tapping the card
                //   focuses without accidentally pulling windows away from the host's workspace.
                if (window.onVirtual) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .size(48.dp)
                            .semantics {
                                contentDescription = context.getString(
                                    if (isVirtualDisplay) R.string.switcher_cd_restore_window_format
                                    else R.string.switcher_cd_restore_window_original_format,
                                    window.title.ifBlank { window.appName }
                                )
                                role = Role.Button
                            }
                            .clickable(onClick = onReturnClick)
                            .padding(6.dp),
                        contentAlignment = Alignment.TopEnd
                    ) {
                        Surface(
                            color = Color(0xCC16171C),
                            shape = CircleShape,
                            border = BorderStroke(0.75.dp, VelaColors.HairlineStrong),
                            modifier = Modifier.size(28.dp)
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(
                                    text = "↩",
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.TextPrimary,
                                    lineHeight = 12.sp
                                )
                            }
                        }
                    }
                } else {
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                            .semantics {
                                contentDescription = "将 ${window.title.ifBlank { window.appName }} ${displayCopy.pullButtonLabel}"
                                role = Role.Button
                            }
                            .clickable(onClick = onPullClick)
                            .padding(6.dp),
                        contentAlignment = Alignment.TopEnd
                    ) {
                        Surface(
                            color = Color(0xD910161C),
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.6f))
                        ) {
                            Text(
                                text = displayCopy.pullButtonLabel,
                                fontSize = 10.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.AccentCyan,
                                maxLines = 1,
                                modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.5.dp)
                            )
                        }
                    }
                }
            }

            // Compact bottom strip: 18dp app icon + 1-line title
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                MacAppIconBadge(
                    bundleId = window.bundleId,
                    appName = window.appName,
                    icon = appIcon,
                    size = 18.dp,
                    cornerRadius = 5.dp
                )
                Text(
                    text = window.title.ifBlank { window.appName },
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f)
                )
            }
        }
    }
}
