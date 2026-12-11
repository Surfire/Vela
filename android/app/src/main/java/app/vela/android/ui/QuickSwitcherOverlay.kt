package app.vela.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import app.vela.android.session.HostSlotStatus
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Full-Screen Mission Control CoverFlow Preview Carousel rendered over the session while
 * scrubbing from the collapsed dock handle.
 *
 * - Adapts seamlessly to both Portrait and Landscape viewports.
 * - Positions every screen card continuously via `graphicsLayer` (`offsetX`, `scale`, `alpha`)
 *   at 60/120fps with zero layout thrashing, magnifying the centered card (`0.82x -> 1.12x`).
 * - Displays live screen preview thumbnails (`previewThumbnails[item.previewKey]`) with sleek
 *   rounded bezels, top-left glass status pills, centered caption, and page indicator dots.
 */
@Composable
fun QuickSwitcherOverlay(
    items: List<QuickSwitcherItem>,
    continuousIndex: Float,
    selectedIndex: Int?,
    inCancelZone: Boolean,
    previewThumbnails: Map<String, ImageBitmap> = emptyMap(),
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
            .background(Color.Black.copy(alpha = 0.72f))
    ) {
        val isLandscape = maxWidth > maxHeight

        // Adaptive card geometry:
        // - Portrait: ~68% width (up to 42% height, ~16:10 aspect) with neighbors peeking left & right
        // - Landscape: ~46% base width (~51.5% at 1.12x focus) & ~56% base height (~62.7% at 1.12x)
        //   with 2-3 neighbor cards gracefully visible side-by-side
        val cardWidth = if (isLandscape) {
            (maxWidth * 0.44f).coerceIn(210.dp, 420.dp)
        } else {
            (maxWidth * 0.66f).coerceIn(200.dp, 360.dp)
        }
        val cardHeight = if (isLandscape) {
            (cardWidth * 0.58f).coerceAtMost((maxHeight * 0.55f).coerceAtLeast(136.dp))
        } else {
            (cardWidth * 0.64f).coerceAtMost((maxHeight * 0.40f).coerceAtLeast(148.dp))
        }
        val cardStridePx = with(density) {
            (cardWidth * if (isLandscape) 0.90f else 0.92f).toPx()
        }

        Column(
            modifier = Modifier.fillMaxSize(),
            horizontalAlignment = Alignment.CenterHorizontally
        ) {
            Spacer(modifier = Modifier.height(if (isLandscape) 8.dp else 28.dp))

            // Full-bleed horizontal CoverFlow stage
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

                        QuickSwitcherPreviewCard(
                            item = item,
                            previewBitmap = previewThumbnails[item.previewKey],
                            isFocused = isFocused,
                            isLandscape = isLandscape,
                            modifier = Modifier
                                .size(width = cardWidth, height = cardHeight)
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
                        bottom = if (isLandscape) 42.dp else 56.dp
                    ),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(if (isLandscape) 5.dp else 8.dp)
            ) {
                Text(
                    text = focusedItem.title,
                    fontSize = if (isLandscape) 16.sp else 18.sp,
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
                        text = if (inCancelZone) "松手取消" else "左右滑动放大预览 · 松手切换",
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

@Composable
private fun QuickSwitcherPreviewCard(
    item: QuickSwitcherItem,
    previewBitmap: ImageBitmap?,
    isFocused: Boolean,
    isLandscape: Boolean,
    modifier: Modifier = Modifier
) {
    val cardShape = RoundedCornerShape(18.dp)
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
                    contentScale = ContentScale.Crop,
                    modifier = Modifier.fillMaxSize()
                )
                // Soft top/bottom vignette so glass pills remain legible on light desktops
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(
                            Brush.verticalGradient(
                                0.0f to Color.Black.copy(alpha = 0.44f),
                                0.30f to Color.Transparent,
                                0.72f to Color.Transparent,
                                1.0f to Color.Black.copy(alpha = 0.34f)
                            )
                        )
                )
            } else {
                ScreenPreviewPlaceholder(
                    item = item,
                    isFocused = isFocused,
                    isLandscape = isLandscape
                )
            }

            // Compact top-left glass header pill (status dot + OS / display kind tag)
            Surface(
                color = VelaColors.GlassPillHigh.copy(alpha = 0.86f),
                shape = CircleShape,
                border = BorderStroke(
                    width = 0.75.dp,
                    color = if (isFocused) VelaColors.AccentCyan.copy(alpha = 0.50f) else VelaColors.Hairline
                ),
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .padding(10.dp)
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.5.dp)
                            .clip(CircleShape)
                            .background(dotColor)
                    )
                    Text(
                        text = badgeTag,
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary
                    )
                }
            }

            // Subtle top-right active badge when card represents the current screen
            if (item.isActive) {
                Surface(
                    color = VelaColors.ConnectedGreen.copy(alpha = 0.22f),
                    shape = CircleShape,
                    border = BorderStroke(0.75.dp, VelaColors.ConnectedGreen.copy(alpha = 0.55f)),
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(10.dp)
                ) {
                    Text(
                        text = "当前",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.ConnectedGreen,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                    )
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
                        HostSlotStatus.SAVED -> "松手连接预览"
                        HostSlotStatus.DISCONNECTED -> "已断开"
                        else -> "正在加载屏幕预览…"
                    }
                    is QuickSwitcherItem.DisplayItem -> "正在加载屏幕预览…"
                },
                fontSize = 10.5.sp,
                color = VelaColors.TextTertiary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}
