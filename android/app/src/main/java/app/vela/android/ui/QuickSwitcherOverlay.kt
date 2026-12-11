package app.vela.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.session.HostSlotStatus

/**
 * Floating Liquid Glass Quick Switcher preview bar revealed while swiping inward from the
 * collapsed handle and scrubbing before release.
 *
 * Groups connected/saved hosts and active host displays cleanly with tactile highlight feedback.
 */
@Composable
fun QuickSwitcherOverlay(
    items: List<QuickSwitcherItem>,
    selectedIndex: Int?,
    inCancelZone: Boolean,
    verticalLayout: Boolean,
    maxHorizontalWidth: Dp = 360.dp,
    modifier: Modifier = Modifier
) {
    if (items.isEmpty()) return

    val firstDisplayIdx = items.indexOfFirst { it is QuickSwitcherItem.DisplayItem }
    val hasHostsAndDisplays = firstDisplayIdx > 0

    Surface(
        color = VelaColors.GlassPillHigh,
        shape = RoundedCornerShape(20.dp),
        border = BorderStroke(
            width = 1.dp,
            color = if (inCancelZone) VelaColors.Hairline else VelaColors.AccentCyan.copy(alpha = 0.45f)
        ),
        modifier = if (verticalLayout) modifier else modifier.widthIn(max = maxHorizontalWidth)
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 9.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            if (verticalLayout) {
                Column(
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally
                ) {
                    items.forEachIndexed { index, item ->
                        if (hasHostsAndDisplays && index == firstDisplayIdx) {
                            Box(
                                modifier = Modifier
                                    .width(92.dp)
                                    .height(1.dp)
                                    .background(VelaColors.Divider)
                            )
                        }
                        QuickSwitcherCard(
                            item = item,
                            highlighted = index == selectedIndex,
                            compactVertical = true
                        )
                    }
                }
            } else {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    val cardWeightMod = if (items.size >= 4) Modifier.weight(1f, fill = false) else Modifier
                    items.forEachIndexed { index, item ->
                        if (hasHostsAndDisplays && index == firstDisplayIdx) {
                            Box(
                                modifier = Modifier
                                    .padding(horizontal = 2.dp)
                                    .width(1.dp)
                                    .height(34.dp)
                                    .background(VelaColors.Divider)
                            )
                        }
                        QuickSwitcherCard(
                            item = item,
                            highlighted = index == selectedIndex,
                            compactVertical = false,
                            modifier = cardWeightMod
                        )
                    }
                }
            }

            Text(
                text = if (inCancelZone) "松手取消" else "滑动选择 · 松手切换",
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Medium,
                color = if (inCancelZone) VelaColors.TextTertiary else VelaColors.AccentCyan.copy(alpha = 0.9f)
            )
        }
    }
}

@Composable
private fun QuickSwitcherCard(
    item: QuickSwitcherItem,
    highlighted: Boolean,
    compactVertical: Boolean,
    modifier: Modifier = Modifier
) {
    val bgColor = when {
        highlighted -> VelaColors.AccentCyan.copy(alpha = 0.24f)
        item.isActive -> VelaColors.ElevatedSurface
        else -> VelaColors.CardSurface.copy(alpha = 0.86f)
    }
    val borderColor = when {
        highlighted -> VelaColors.AccentCyan
        item.isActive -> VelaColors.HairlineStrong
        else -> VelaColors.Hairline
    }

    Surface(
        color = bgColor,
        shape = RoundedCornerShape(14.dp),
        border = BorderStroke(if (highlighted) 1.5.dp else 1.dp, borderColor),
        modifier = modifier.then(
            if (compactVertical) {
                Modifier.widthIn(min = 112.dp, max = 148.dp)
            } else {
                Modifier.widthIn(min = 64.dp, max = 118.dp)
            }
        )
    ) {
        when (item) {
            is QuickSwitcherItem.HostItem -> {
                val dotColor = when {
                    item.isActive -> VelaColors.ConnectedGreen
                    item.status == HostSlotStatus.WARM_STANDBY -> VelaColors.AccentCyan
                    item.status == HostSlotStatus.CONNECTING || item.status == HostSlotStatus.RECONNECTING ->
                        VelaColors.WarningAmber
                    else -> VelaColors.TextTertiary
                }
                Column(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp)
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .size(6.5.dp)
                                .background(dotColor, CircleShape)
                        )
                        Text(
                            text = item.osShortTag,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (highlighted) VelaColors.AccentCyan else VelaColors.TextSecondary
                        )
                    }
                    Text(
                        text = item.title,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = item.subtitle,
                        fontSize = 10.sp,
                        color = if (highlighted) VelaColors.AccentCyan else VelaColors.TextSecondary,
                        maxLines = 1
                    )
                }
            }

            is QuickSwitcherItem.DisplayItem -> {
                Column(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp)
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp)
                    ) {
                        Icon(
                            imageVector = VelaIcons.MacMonitor,
                            contentDescription = null,
                            tint = if (highlighted || item.isActive) VelaColors.AccentCyan else VelaColors.TextSecondary,
                            modifier = Modifier.size(12.dp)
                        )
                        Text(
                            text = if (item.isVirtual) "虚拟" else "物理",
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (highlighted || item.isActive) VelaColors.AccentCyan else VelaColors.TextSecondary
                        )
                    }
                    Text(
                        text = item.title,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = item.subtitle,
                        fontSize = 10.sp,
                        color = if (highlighted) VelaColors.AccentCyan else VelaColors.TextSecondary,
                        maxLines = 1
                    )
                }
            }
        }
    }
}
