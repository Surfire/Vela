package app.vela.android.ui

import androidx.compose.ui.res.stringResource
import app.vela.android.R

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import app.vela.android.session.HostSlotStatus
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Pure JVM-testable computer-grouped model for the interactive tap-mode 2D screen picker.
 */
data class QuickSwitcherComputerGroup(
    val hostId: String,
    val hostName: String,
    val osShortTag: String,
    val statusLabel: String,
    val status: HostSlotStatus,
    val isActiveHost: Boolean,
    val items: List<QuickSwitcherItem>
)

internal fun groupQuickSwitcherItemsByComputer(
    items: List<QuickSwitcherItem>
): List<QuickSwitcherComputerGroup> {
    if (items.isEmpty()) return emptyList()
    val grouped = linkedMapOf<String, MutableList<QuickSwitcherItem>>()
    for (item in items) {
        val key = when (item) {
            is QuickSwitcherItem.HostItem -> item.hostId.ifBlank { item.id }
            is QuickSwitcherItem.DisplayItem -> item.hostId.ifBlank { "active" }
        }
        grouped.getOrPut(key) { mutableListOf() }.add(item)
    }
    return grouped.map { (hostId, groupItems) ->
        val first = groupItems.first()
        val isActiveHost = groupItems.any { it.isActive }
        val hostName = when (first) {
            is QuickSwitcherItem.HostItem -> first.hostName.ifBlank { "我的电脑" }
            is QuickSwitcherItem.DisplayItem -> first.hostName.ifBlank { "当前电脑" }
        }
        val osTag = when (first) {
            is QuickSwitcherItem.HostItem -> first.osShortTag
            is QuickSwitcherItem.DisplayItem -> first.osShortTag
        }
        val status = when (first) {
            is QuickSwitcherItem.HostItem -> first.status
            is QuickSwitcherItem.DisplayItem -> first.hostStatus
        }
        val statusLabel = when {
            isActiveHost -> "当前连接"
            status == HostSlotStatus.WARM_STANDBY -> "待机 · 秒切"
            status == HostSlotStatus.CONNECTING || status == HostSlotStatus.HANDSHAKING -> "连接中"
            status == HostSlotStatus.RECONNECTING -> "重连中"
            status == HostSlotStatus.DISCONNECTED -> "已断开"
            else -> "点击连接"
        }
        QuickSwitcherComputerGroup(
            hostId = hostId,
            hostName = hostName,
            osShortTag = osTag,
            statusLabel = statusLabel,
            status = status,
            isActiveHost = isActiveHost,
            items = groupItems
        )
    }
}

internal fun formatTapSwitcherCardCaption(item: QuickSwitcherItem): Pair<String, String?> =
    when (item) {
        is QuickSwitcherItem.DisplayItem -> {
            val res = if (item.width > 0 && item.height > 0) "${item.width}×${item.height}" else null
            item.displayName.ifBlank { item.displayKindTag } to res
        }
        is QuickSwitcherItem.HostItem -> {
            item.hostName.ifBlank { "我的电脑" } to null
        }
    }

/**
 * Full-Screen Mission Control CoverFlow Preview Carousel rendered over the session while
 * scrubbing from the collapsed dock handle, plus a Computer-grouped 2D screen picker in tap mode.
 */
@Composable
fun QuickSwitcherOverlay(
    items: List<QuickSwitcherItem>,
    continuousIndex: Float,
    selectedIndex: Int?,
    inCancelZone: Boolean,
    previewThumbnails: Map<String, ImageBitmap> = emptyMap(),
    interactiveTapMode: Boolean = false,
    onTapSelectItem: ((QuickSwitcherItem) -> Unit)? = null,
    onDismissTapMode: (() -> Unit)? = null,
    modifier: Modifier = Modifier
) {
    if (items.isEmpty()) return

    val density = LocalDensity.current
    val maxIdx = (items.size - 1).coerceAtLeast(0)
    val safeContinuous = if (continuousIndex.isFinite()) {
        continuousIndex.coerceIn(0f, maxIdx.toFloat())
    } else {
        0f
    }
    val focusedIndex = (selectedIndex ?: safeContinuous.roundToInt()).coerceIn(0, maxIdx)
    val focusedItem = items[focusedIndex]

    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = 0.76f))
            .then(
                if (interactiveTapMode && onDismissTapMode != null) {
                    Modifier.clickable(onClick = onDismissTapMode)
                } else {
                    Modifier
                }
            )
    ) {
        val stageWidth = maxWidth
        val stageHeight = maxHeight
        val isPhoneLandscape = stageWidth > stageHeight
        // Uniform carousel stride tuned cleanly per phone orientation so mixed portrait/landscape
        // cards glide smoothly without overlapping or collapsing.
        val cardStridePx = with(density) {
            val baseSlotW = if (isPhoneLandscape) {
                (stageWidth * 0.44f).coerceIn(220.dp, 400.dp)
            } else {
                (stageWidth * 0.72f).coerceIn(220.dp, 360.dp)
            }
            (baseSlotW * if (isPhoneLandscape) 0.90f else 0.92f).toPx()
        }

        Column(
            modifier = Modifier.fillMaxSize(),
            horizontalAlignment = Alignment.CenterHorizontally
        ) {
            Spacer(modifier = Modifier.height(if (isPhoneLandscape) 8.dp else 24.dp))

            if (interactiveTapMode) {
                // Computer-grouped 2D Screen Picker: clean hierarchy (Computer -> Screens) with
                // zero duplicate status badges or repeated computer prefixes.
                val groups = groupQuickSwitcherItemsByComputer(items)
                val closeSwitcherCd = stringResource(R.string.quick_switcher_cd_close)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .widthIn(max = 760.dp)
                        .padding(horizontal = 20.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = stringResource(R.string.quick_switcher_title),
                        fontSize = if (isPhoneLandscape) 16.sp else 18.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary
                    )
                    Box(
                        modifier = Modifier
                            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                            .semantics {
                                contentDescription = closeSwitcherCd
                                role = Role.Button
                            }
                            .velaTvFocusable(shape = CircleShape)
                            .clickable { onDismissTapMode?.invoke() },
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            color = VelaColors.GlassPillHigh,
                            shape = CircleShape,
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong)
                        ) {
                            Text(
                                text = stringResource(R.string.quick_switcher_close),
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp)
                            )
                        }
                    }
                }

                val activeScreenSuffix = stringResource(R.string.quick_switcher_cd_card_active_suffix)
                Column(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth()
                        .widthIn(max = 760.dp)
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 20.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(16.dp)
                ) {
                    val columns = if (isPhoneLandscape || stageWidth >= 600.dp) 3 else 2
                    groups.forEach { group ->
                        val groupDotColor = when {
                            group.isActiveHost -> VelaColors.ConnectedGreen
                            group.status == HostSlotStatus.WARM_STANDBY -> VelaColors.AccentCyan
                            group.status == HostSlotStatus.CONNECTING || group.status == HostSlotStatus.RECONNECTING ->
                                VelaColors.WarningAmber
                            else -> VelaColors.TextTertiary
                        }
                        Surface(
                            color = VelaColors.CardSurface.copy(alpha = 0.92f),
                            shape = RoundedCornerShape(20.dp),
                            border = BorderStroke(
                                1.dp,
                                if (group.isActiveHost) VelaColors.AccentCyan.copy(alpha = 0.35f) else VelaColors.Hairline
                            ),
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable(enabled = false) {}
                        ) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(14.dp),
                                verticalArrangement = Arrangement.spacedBy(12.dp)
                            ) {
                                // Computer Group Header (single authoritative status label per computer)
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Box(
                                        modifier = Modifier
                                            .size(8.dp)
                                            .clip(CircleShape)
                                            .background(groupDotColor)
                                    )
                                    Surface(
                                        color = VelaColors.ElevatedSurface,
                                        shape = RoundedCornerShape(6.dp),
                                        border = BorderStroke(0.75.dp, VelaColors.Hairline)
                                    ) {
                                        Text(
                                            text = group.osShortTag,
                                            fontSize = 10.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            color = VelaColors.TextSecondary,
                                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                        )
                                    }
                                    Text(
                                        text = group.hostName,
                                        fontSize = 15.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.TextPrimary,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f)
                                    )
                                    Text(
                                        text = group.statusLabel,
                                        fontSize = 11.5.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = groupDotColor
                                    )
                                }

                                // 2D grid rows of screens for this computer
                                group.items.chunked(columns).forEach { rowItems ->
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                                    ) {
                                        rowItems.forEach { item ->
                                            val preview = previewThumbnails[item.previewKey]
                                            val screenAspect = resolveScreenAspect(item, preview)
                                            val isCardPortrait = screenAspect < 0.92f
                                            val (cardTitle, cardResolution) = formatTapSwitcherCardCaption(item)
                                            Column(
                                                modifier = Modifier.weight(1f),
                                                horizontalAlignment = Alignment.CenterHorizontally,
                                                verticalArrangement = Arrangement.spacedBy(6.dp)
                                            ) {
                                                QuickSwitcherPreviewCard(
                                                    item = item,
                                                    previewBitmap = preview,
                                                    isFocused = item.isActive,
                                                    isPhoneLandscape = isPhoneLandscape,
                                                    isCardPortrait = isCardPortrait,
                                                    interactiveTapMode = true,
                                                    modifier = Modifier
                                                        .fillMaxWidth()
                                                        .height(if (isPhoneLandscape) 108.dp else 118.dp)
                                                        .semantics {
                                                            contentDescription = buildString {
                                                                append(group.hostName)
                                                                append("，")
                                                                append(cardTitle)
                                                                if (item.isActive) append(activeScreenSuffix)
                                                            }
                                                            role = Role.Button
                                                        }
                                                        .velaTvFocusable(shape = RoundedCornerShape(16.dp))
                                                        .clickable {
                                                            if (item.isActive) {
                                                                onDismissTapMode?.invoke()
                                                            } else {
                                                                onTapSelectItem?.invoke(item)
                                                            }
                                                        }
                                                )
                                                Text(
                                                    text = cardTitle,
                                                    fontSize = 13.sp,
                                                    fontWeight = if (item.isActive) FontWeight.SemiBold else FontWeight.Medium,
                                                    color = if (item.isActive) VelaColors.AccentCyan else VelaColors.TextPrimary,
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                    textAlign = TextAlign.Center
                                                )
                                                if (!cardResolution.isNullOrBlank()) {
                                                    Text(
                                                        text = cardResolution,
                                                        fontSize = 10.5.sp,
                                                        color = VelaColors.TextTertiary,
                                                        maxLines = 1,
                                                        textAlign = TextAlign.Center
                                                    )
                                                }
                                            }
                                        }
                                        repeat(columns - rowItems.size) {
                                            Spacer(modifier = Modifier.weight(1f))
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Spacer(modifier = Modifier.height(16.dp))
                }
            } else {
                // Full-bleed horizontal CoverFlow stage with true per-card Portrait vs Landscape bezels
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                    contentAlignment = Alignment.Center
                ) {
                    items.forEachIndexed { index, item ->
                        val distance = index.toFloat() - safeContinuous
                        if (abs(distance) <= 3.4f) {
                            val focus = 1f - abs(distance).coerceIn(0f, 1f)
                            val scale = 0.82f + 0.30f * focus
                            val cardAlpha = if (inCancelZone) {
                                0.36f + 0.24f * focus
                            } else {
                                0.58f + 0.42f * focus
                            }
                            val isFocused = !inCancelZone && focus > 0.55f
                            val preview = previewThumbnails[item.previewKey]
                            val screenAspect = resolveScreenAspect(item, preview)
                            val isCardPortrait = screenAspect < 0.92f
                            val (cardW, cardH) = computePreviewCardSize(
                                stageWidth = stageWidth,
                                stageHeight = stageHeight,
                                isPhoneLandscape = isPhoneLandscape,
                                screenAspect = screenAspect,
                                isCardPortrait = isCardPortrait
                            )

                            QuickSwitcherPreviewCard(
                                item = item,
                                previewBitmap = preview,
                                isFocused = isFocused,
                                isPhoneLandscape = isPhoneLandscape,
                                isCardPortrait = isCardPortrait,
                                interactiveTapMode = false,
                                modifier = Modifier
                                    .size(width = cardW, height = cardH)
                                    .zIndex(focus)
                                    .graphicsLayer {
                                        translationX = distance * cardStridePx
                                        scaleX = scale
                                        scaleY = scale
                                        alpha = cardAlpha
                                    }
                            )
                        }
                    }
                }

                // Bottom focused-card caption, page indicator dots & gesture hint
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(
                            start = 24.dp,
                            end = 24.dp,
                            bottom = if (isPhoneLandscape) 34.dp else 54.dp
                        ),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(if (isPhoneLandscape) 5.dp else 8.dp)
                ) {
                    Text(
                        text = focusedItem.title,
                        fontSize = if (isPhoneLandscape) 16.sp else 18.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (inCancelZone) VelaColors.TextSecondary else VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        textAlign = TextAlign.Center
                    )

                    Text(
                        text = focusedItem.subtitle,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (inCancelZone) VelaColors.TextTertiary else VelaColors.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        textAlign = TextAlign.Center
                    )

                    if (items.size > 1) {
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier.padding(top = 2.dp)
                        ) {
                            items.indices.forEach { dotIdx ->
                                val isCurrentDot = dotIdx == focusedIndex && !inCancelZone
                                Box(
                                    modifier = Modifier
                                        .width(if (isCurrentDot) 18.dp else 5.dp)
                                        .height(5.dp)
                                        .clip(CircleShape)
                                        .background(
                                            if (isCurrentDot) VelaColors.AccentCyan
                                            else Color.White.copy(alpha = 0.28f)
                                        )
                                )
                            }
                        }
                    }

                    Surface(
                        color = if (inCancelZone) {
                            VelaColors.CardSurface.copy(alpha = 0.85f)
                        } else {
                            VelaColors.GlassPill
                        },
                        shape = CircleShape,
                        border = BorderStroke(
                            width = 0.75.dp,
                            color = if (inCancelZone) VelaColors.Hairline else VelaColors.AccentCyan.copy(alpha = 0.35f)
                        )
                    ) {
                        Text(
                            text = if (inCancelZone) stringResource(R.string.quick_switcher_hint_cancel) else stringResource(R.string.quick_switcher_hint_swipe),
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (inCancelZone) VelaColors.TextTertiary else VelaColors.AccentCyan,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 4.dp)
                        )
                    }
                }
            }
        }
    }
}

private fun resolveScreenAspect(
    item: QuickSwitcherItem,
    previewBitmap: ImageBitmap?
): Float {
    if (previewBitmap != null && previewBitmap.width > 0 && previewBitmap.height > 0) {
        return (previewBitmap.width.toFloat() / previewBitmap.height.toFloat()).coerceIn(0.42f, 2.35f)
    }
    if (item is QuickSwitcherItem.DisplayItem && item.width > 0 && item.height > 0) {
        return (item.width.toFloat() / item.height.toFloat()).coerceIn(0.42f, 2.35f)
    }
    return 16f / 10f
}

private fun computePreviewCardSize(
    stageWidth: Dp,
    stageHeight: Dp,
    isPhoneLandscape: Boolean,
    screenAspect: Float,
    isCardPortrait: Boolean
): Pair<Dp, Dp> {
    // Fit exact screen aspect ratio inside distinct Portrait vs Landscape bounding boxes so
    // vertical virtual displays look unmistakably upright and desktop monitors look wide & crisp.
    val maxBoxW: Dp
    val maxBoxH: Dp
    if (isPhoneLandscape) {
        if (isCardPortrait) {
            maxBoxW = (stageWidth * 0.28f).coerceIn(120.dp, 220.dp)
            maxBoxH = (stageHeight * 0.62f).coerceIn(170.dp, 320.dp)
        } else {
            maxBoxW = (stageWidth * 0.49f).coerceIn(230.dp, 450.dp)
            maxBoxH = (stageHeight * 0.60f).coerceIn(150.dp, 300.dp)
        }
    } else {
        if (isCardPortrait) {
            maxBoxW = (stageWidth * 0.52f).coerceIn(150.dp, 230.dp)
            maxBoxH = (stageHeight * 0.44f).coerceIn(220.dp, 390.dp)
        } else {
            maxBoxW = (stageWidth * 0.76f).coerceIn(220.dp, 380.dp)
            maxBoxH = (stageHeight * 0.36f).coerceIn(145.dp, 265.dp)
        }
    }

    val boxAspect = maxBoxW.value / maxBoxH.value.coerceAtLeast(1f)
    return if (screenAspect >= boxAspect) {
        val w = maxBoxW
        val h = (w.value / screenAspect).dp.coerceAtLeast(108.dp)
        w to h
    } else {
        val h = maxBoxH
        val w = (h.value * screenAspect).dp.coerceAtLeast(108.dp)
        w to h
    }
}

@Composable
private fun QuickSwitcherPreviewCard(
    item: QuickSwitcherItem,
    previewBitmap: ImageBitmap?,
    isFocused: Boolean,
    isPhoneLandscape: Boolean,
    isCardPortrait: Boolean,
    interactiveTapMode: Boolean = false,
    modifier: Modifier = Modifier
) {
    val cardShape = RoundedCornerShape(if (isCardPortrait) 22.dp else 16.dp)
    val borderColor = when {
        isFocused -> VelaColors.AccentCyan
        item.isActive -> VelaColors.HairlineStrong
        else -> VelaColors.Hairline
    }
    val borderWidth = if (isFocused) 2.dp else 1.dp

    val dotColor = when (item) {
        is QuickSwitcherItem.HostItem -> when {
            item.isActive -> VelaColors.ConnectedGreen
            item.status == HostSlotStatus.WARM_STANDBY -> VelaColors.AccentCyan
            item.status == HostSlotStatus.CONNECTING || item.status == HostSlotStatus.RECONNECTING ->
                VelaColors.WarningAmber
            else -> VelaColors.TextTertiary
        }
        is QuickSwitcherItem.DisplayItem -> {
            if (item.isActive) VelaColors.ConnectedGreen else VelaColors.AccentCyan
        }
    }
    val badgeTag = when (item) {
        is QuickSwitcherItem.HostItem -> item.osShortTag
        is QuickSwitcherItem.DisplayItem -> item.displayKindTag
    }
    val orientationTag = if (isCardPortrait) stringResource(R.string.quick_switcher_portrait) else stringResource(R.string.quick_switcher_landscape)
    val topLeftPillText = when {
        interactiveTapMode && item is QuickSwitcherItem.DisplayItem ->
            "${item.displayKindTag} · $orientationTag"
        interactiveTapMode -> orientationTag
        item is QuickSwitcherItem.DisplayItem && item.showHostPrefix ->
            "${item.osShortTag} · ${item.displayKindTag}"
        else -> "$badgeTag · $orientationTag"
    }
    val (cardStatusLabel, cardStatusColor) = when {
        interactiveTapMode -> {
            // Tap mode already displays computer-level status in the group header; keep cards crisp
            // by showing only the active badge when this specific screen is currently displayed.
            if (item.isActive) stringResource(R.string.quick_switcher_status_current) to VelaColors.ConnectedGreen else "" to VelaColors.TextSecondary
        }
        item is QuickSwitcherItem.HostItem -> when {
            item.isActive -> stringResource(R.string.quick_switcher_status_current) to VelaColors.ConnectedGreen
            item.status == HostSlotStatus.WARM_STANDBY -> stringResource(R.string.quick_switcher_status_standby_instant) to VelaColors.AccentCyan
            item.status == HostSlotStatus.CONNECTING || item.status == HostSlotStatus.HANDSHAKING ->
                stringResource(R.string.quick_switcher_status_connecting) to VelaColors.WarningAmber
            item.status == HostSlotStatus.RECONNECTING -> stringResource(R.string.quick_switcher_status_reconnecting) to VelaColors.WarningAmber
            item.status == HostSlotStatus.DISCONNECTED -> stringResource(R.string.quick_switcher_status_disconnected) to VelaColors.DestructiveRed
            else -> stringResource(R.string.quick_switcher_status_release_connect) to VelaColors.TextSecondary
        }
        item is QuickSwitcherItem.DisplayItem -> when {
            item.isActive -> stringResource(R.string.quick_switcher_status_current) to VelaColors.ConnectedGreen
            item.hostStatus == HostSlotStatus.WARM_STANDBY -> stringResource(R.string.quick_switcher_status_standby_short) to VelaColors.AccentCyan
            else -> stringResource(R.string.quick_switcher_status_switchable) to VelaColors.AccentCyan
        }
        else -> "" to VelaColors.TextSecondary
    }

    Surface(
        color = Color(0xFF0A0F14),
        shape = cardShape,
        border = BorderStroke(borderWidth, borderColor),
        shadowElevation = if (isFocused) 20.dp else 6.dp,
        modifier = modifier
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            if (previewBitmap != null) {
                Image(
                    bitmap = previewBitmap,
                    contentDescription = item.title,
                    contentScale = ContentScale.Fit,
                    filterQuality = FilterQuality.High,
                    modifier = Modifier.fillMaxSize()
                )
                // Soft top/bottom vignette so glass pills remain legible on light desktops
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(
                            Brush.verticalGradient(
                                0.0f to Color.Black.copy(alpha = 0.36f),
                                0.24f to Color.Transparent,
                                0.78f to Color.Transparent,
                                1.0f to Color.Black.copy(alpha = 0.28f)
                            )
                        )
                )
            } else {
                ScreenPreviewPlaceholder(
                    item = item,
                    isFocused = isFocused,
                    isLandscape = isPhoneLandscape
                )
            }

            // Non-overlapping top glass header row (left: host/display badge, right: live status pill)
            Row(
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .fillMaxWidth()
                    .padding(8.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(
                    color = VelaColors.GlassPillHigh.copy(alpha = 0.86f),
                    shape = CircleShape,
                    border = BorderStroke(
                        width = 0.75.dp,
                        color = if (isFocused) VelaColors.AccentCyan.copy(alpha = 0.50f) else VelaColors.Hairline
                    ),
                    modifier = Modifier.weight(1f, fill = false)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .clip(CircleShape)
                                .background(dotColor)
                        )
                        Text(
                            text = topLeftPillText,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.TextPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
                if (cardStatusLabel.isNotEmpty()) {
                    Spacer(modifier = Modifier.width(6.dp))
                    Surface(
                        color = VelaColors.GlassPillHigh.copy(alpha = 0.88f),
                        shape = CircleShape,
                        border = BorderStroke(0.75.dp, cardStatusColor.copy(alpha = 0.55f))
                    ) {
                        Text(
                            text = cardStatusLabel,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = cardStatusColor,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ScreenPreviewPlaceholder(
    item: QuickSwitcherItem,
    isFocused: Boolean,
    isLandscape: Boolean
) {
    val bgBrush = Brush.linearGradient(
        colors = listOf(
            Color(0xFF0C1821),
            if (isFocused) Color(0xFF082732) else Color(0xFF101720),
            Color(0xFF090D12)
        )
    )
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(bgBrush),
        contentAlignment = Alignment.Center
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(if (isLandscape) 6.dp else 8.dp),
            modifier = Modifier.padding(horizontal = 18.dp)
        ) {
            Icon(
                imageVector = VelaIcons.MacMonitor,
                contentDescription = null,
                tint = if (isFocused) VelaColors.AccentCyan else VelaColors.TextSecondary.copy(alpha = 0.72f),
                modifier = Modifier.size(if (isLandscape) 30.dp else 36.dp)
            )
            Text(
                text = item.title,
                fontSize = if (isLandscape) 12.5.sp else 13.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.TextPrimary.copy(alpha = 0.92f),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                textAlign = TextAlign.Center
            )
            Text(
                text = when (item) {
                    is QuickSwitcherItem.HostItem -> when (item.status) {
                        HostSlotStatus.SAVED -> stringResource(R.string.quick_switcher_preview_release)
                        HostSlotStatus.DISCONNECTED -> stringResource(R.string.quick_switcher_status_disconnected)
                        else -> stringResource(R.string.quick_switcher_preview_loading)
                    }
                    is QuickSwitcherItem.DisplayItem -> stringResource(R.string.quick_switcher_preview_loading)
                },
                fontSize = 10.5.sp,
                color = VelaColors.TextTertiary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}
