package app.vela.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import kotlin.math.abs

private val MonogramPalette = listOf(
    Color(0xFF0A84FF) to Color(0xFF0056CC),
    Color(0xFF5E5CE6) to Color(0xFF3634A3),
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
@Composable
fun CapsuleAppSwitcherButton(
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    activeAppBundleId: String,
    activeAppName: String,
    onClick: () -> Unit
) {
    val pulledWindows = windowsList.filter { it.onVirtual }
    val activeIcon = activeAppBundleId.takeIf { it.isNotBlank() }?.let { appIcons[it] }
    val featuredPulled = pulledWindows.firstOrNull {
        activeAppBundleId.isNotBlank() && it.bundleId == activeAppBundleId
    } ?: pulledWindows.firstOrNull()
    val displayIcon = activeIcon ?: featuredPulled?.let { appIcons[it.bundleId] }
    val showAppBadge = pulledWindows.isNotEmpty() || displayIcon != null

    Box(
        modifier = Modifier
            .size(40.dp)
            .clip(CircleShape)
            .semantics { contentDescription = "窗口管理" }
            .clickable(onClick = onClick),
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
                            color = Color.White,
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
                contentDescription = "窗口管理",
                tint = VelaColors.TextPrimary,
                modifier = Modifier.size(20.dp)
            )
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

    Surface(
        color = VelaColors.GlassPillHigh,
        shape = RoundedCornerShape(20.dp),
        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
        modifier = Modifier
            .clip(RoundedCornerShape(20.dp))
            .clickable(onClick = onClick)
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
                text = "副屏为空 · 点此拉取 Mac 应用",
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

/**
 * In-window OLED App Switcher sheet body (rendered inside `ImmersiveOledSheet`).
 */
@Composable
fun VelaAppSwitcherSheetContent(
    windowsList: List<MacWindowItem>,
    appIcons: Map<String, ImageBitmap>,
    activeAppBundleId: String,
    onRefresh: () -> Unit,
    onReturnAll: () -> Unit,
    onFocusWindow: (Int) -> Unit,
    onReturnWindow: (Int) -> Unit,
    onPullWindow: (Int) -> Unit
) {
    val pulledWindows = windowsList.filter { it.onVirtual }
    val otherWindows = windowsList.filterNot { it.onVirtual }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp)
            .padding(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        // Header: "Mac 多屏应用" + "全部归位" (when any pulled) + "刷新"
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "Mac 多屏应用",
                fontSize = 19.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.TextPrimary
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                if (pulledWindows.isNotEmpty()) {
                    TextButton(onClick = onReturnAll) {
                        Text("全部归位", color = VelaColors.DestructiveRed, fontSize = 13.sp)
                    }
                }
                TextButton(onClick = onRefresh) {
                    Text("刷新", color = VelaColors.AccentBlue, fontSize = 13.sp)
                }
            }
        }

        if (windowsList.isEmpty()) {
            Text(
                text = "正在读取窗口列表…",
                fontSize = 14.sp,
                color = VelaColors.TextSecondary,
                modifier = Modifier.padding(vertical = 20.dp)
            )
            return
        }

        // Section 1: Pulled windows currently on the phone's virtual display
        if (pulledWindows.isNotEmpty()) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Text(
                    text = "已在手机副屏",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextSecondary
                )
                Surface(
                    color = VelaColors.ConnectedGreen.copy(alpha = 0.18f),
                    shape = RoundedCornerShape(8.dp)
                ) {
                    Text(
                        text = "${pulledWindows.size}",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.ConnectedGreen,
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 1.dp)
                    )
                }
            }

            LazyRow(
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                modifier = Modifier.fillMaxWidth()
            ) {
                items(pulledWindows, key = { "virtual_${it.windowId}" }) { w ->
                    val isActive = activeAppBundleId.isNotBlank() && w.bundleId == activeAppBundleId
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                        modifier = Modifier.width(74.dp)
                    ) {
                        Surface(
                            color = if (isActive) Color(0xFF13263E) else VelaColors.CardSurface,
                            shape = RoundedCornerShape(14.dp),
                            border = BorderStroke(
                                width = if (isActive) 1.5.dp else 1.dp,
                                color = if (isActive) VelaColors.AccentBlue else VelaColors.ConnectedGreen.copy(alpha = 0.45f)
                            ),
                            modifier = Modifier
                                .size(52.dp)
                                .clip(RoundedCornerShape(14.dp))
                                .clickable { onFocusWindow(w.windowId) }
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                MacAppIconBadge(
                                    bundleId = w.bundleId,
                                    appName = w.appName,
                                    icon = appIcons[w.bundleId],
                                    size = 38.dp,
                                    cornerRadius = 9.dp
                                )
                                if (isActive) {
                                    Box(
                                        modifier = Modifier
                                            .align(Alignment.TopEnd)
                                            .padding(4.dp)
                                            .size(6.dp)
                                            .clip(CircleShape)
                                            .background(VelaColors.ConnectedGreen)
                                    )
                                }
                            }
                        }

                        Text(
                            text = w.appName.ifBlank { w.title },
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (isActive) VelaColors.TextPrimary else VelaColors.TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            textAlign = TextAlign.Center,
                            modifier = Modifier.fillMaxWidth()
                        )
                        if (w.title.isNotBlank() && w.title != w.appName) {
                            Text(
                                text = w.title,
                                fontSize = 9.sp,
                                color = VelaColors.TextTertiary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                textAlign = TextAlign.Center,
                                modifier = Modifier.fillMaxWidth()
                            )
                        }

                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(1.dp, VelaColors.Hairline),
                            modifier = Modifier
                                .clip(RoundedCornerShape(8.dp))
                                .clickable { onReturnWindow(w.windowId) }
                        ) {
                            Text(
                                text = "归位",
                                fontSize = 10.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextSecondary,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 3.dp)
                            )
                        }
                    }
                }
            }
        }

        // Section 2: Running on other Mac displays -> tap to pull onto phone
        Text(
            text = "其他屏幕运行中 · 点击拉入手机",
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = VelaColors.TextSecondary
        )

        if (otherWindows.isEmpty()) {
            Text(
                text = "当前所有窗口均已在手机副屏",
                fontSize = 13.sp,
                color = VelaColors.TextTertiary,
                modifier = Modifier.padding(vertical = 8.dp)
            )
        } else {
            LazyColumn(
                modifier = Modifier.heightIn(max = 300.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                items(otherWindows, key = { "other_${it.windowId}" }) { w ->
                    Surface(
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(14.dp))
                            .clickable { onPullWindow(w.windowId) }
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp)
                        ) {
                            MacAppIconBadge(
                                bundleId = w.bundleId,
                                appName = w.appName,
                                icon = appIcons[w.bundleId],
                                size = 36.dp,
                                cornerRadius = 9.dp
                            )
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = w.title.ifBlank { w.appName },
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                                Text(
                                    text = "${w.appName} · 屏 ${w.displayIndex}",
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                            Surface(
                                color = VelaColors.AccentBlue.copy(alpha = 0.2f),
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentBlue.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = "拉入",
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.AccentBlue,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
