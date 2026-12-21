package app.vela.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GesturePreset
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.session.WindowsLockUnlockPolicy
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Pure presentation helpers for v0.7.0 Trackpad Engine 2.0 preset labels and dynamic cheat sheet.
 */
fun gesturePresetTitle(preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> "Mac 原生多指"
    GesturePreset.CHORDED_MODIFIER -> "双手修饰锚点"
    GesturePreset.ONE_HANDED_CAPSULE -> "单手胶囊快扫"
}

fun gesturePresetShortLabel(preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> "Mac 原生"
    GesturePreset.CHORDED_MODIFIER -> "修饰锚点"
    GesturePreset.ONE_HANDED_CAPSULE -> "单手胶囊"
}

fun gesturePresetSubtitle(preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> "三星平板 / 原生安卓 / 已关三指截屏推荐"
    GesturePreset.CHORDED_MODIFIER -> "国产 ROM 零冲突（任意位置按住轻震 + 另一指操作）"
    GesturePreset.ONE_HANDED_CAPSULE -> "单手握持（1/2 指 + 悬浮胶囊快扫）"
}

data class GestureCheatSheetItem(
    val gesture: String,
    val action: String
)

fun buildGestureCheatSheetItems(
    config: TouchpadTuningConfig,
    hostOs: String = "macos"
): List<GestureCheatSheetItem> {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    val missionLabel = if (isWindows) "任务视图 (Win+Tab)" else "调度中心 (Mission Control)"
    val exposeLabel = if (isWindows) "显示桌面 (Win+D)" else "应用 Exposé"
    val backForwardLabel = if (isWindows) "后退 / 前进 (Alt+←/→)" else "后退 / 前进 (⌘[ / ⌘])"

    return buildList {
        add(
            GestureCheatSheetItem(
                gesture = "单指点按 / 双指轻点",
                action = "左键单击 / 右键菜单"
            )
        )
        add(
            GestureCheatSheetItem(
                gesture = if (config.dragLockEnabled) "双击按住 / 长按拖拽" else "双击按住拖拽",
                action = if (config.dragLockEnabled) "左键拖拽（支持 250ms 抬手续拖）" else "左键拖拽"
            )
        )
        add(
            GestureCheatSheetItem(
                gesture = "双指滑动 / 双指捏合",
                action = if (config.naturalScroll) "自然滚动 / 缩放" else "传统方向滚动 / 缩放"
            )
        )
        if (config.twoFingerBackForwardEnabled) {
            add(
                GestureCheatSheetItem(
                    gesture = "双指横向快扫",
                    action = backForwardLabel
                )
            )
        }
        when (config.preset) {
            GesturePreset.MAC_NATIVE -> {
                if (config.threeFingerRole == ThreeFingerRole.THREE_FINGER_DRAG) {
                    add(
                        GestureCheatSheetItem(
                            gesture = "三指滑动",
                            action = if (config.dragLockEnabled) "三指拖移（支持抬手续拖）" else "三指拖移"
                        )
                    )
                } else {
                    add(
                        GestureCheatSheetItem(
                            gesture = "三指左右滑",
                            action = "切换桌面空间 (Space)"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "三指上滑 / 下滑",
                            action = "$missionLabel / $exposeLabel"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "三指轻点",
                            action = "鼠标中键点击"
                        )
                    )
                }
            }
            GesturePreset.CHORDED_MODIFIER -> {
                add(
                    GestureCheatSheetItem(
                        gesture = "单指按住轻震 + 原指拖动",
                        action = "左键拖拽（可接续抬手续拖）"
                    )
                )
                if (config.chordedSecondaryRole == ChordedSecondaryRole.PRECISION_DRAG) {
                    add(
                        GestureCheatSheetItem(
                            gesture = "按住锚点 + 第二指移动",
                            action = "无遮挡精准拖移"
                        )
                    )
                } else {
                    add(
                        GestureCheatSheetItem(
                            gesture = "按住锚点 + 第二指左右滑",
                            action = "连续切换桌面空间 (Space)"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "按住锚点 + 第二指上/下滑",
                            action = "$missionLabel / $exposeLabel"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "按住锚点 + 第二指轻点",
                            action = "鼠标中键点击"
                        )
                    )
                }
            }
            GesturePreset.ONE_HANDED_CAPSULE -> {
                add(
                    GestureCheatSheetItem(
                        gesture = "底栏 / 悬浮胶囊左右扫",
                        action = "切换桌面空间 (Space)"
                    )
                )
                add(
                    GestureCheatSheetItem(
                        gesture = "底栏 / 悬浮胶囊向内快扫",
                        action = "$missionLabel / 快速切屏"
                    )
                )
                add(
                    GestureCheatSheetItem(
                        gesture = "长按底栏键盘图标",
                        action = "锁定 / 解锁自动弹出键盘"
                    )
                )
            }
        }
    }
}

internal fun formatGestureTuningSummary(
    config: TouchpadTuningConfig,
    relativeMouseForced: Boolean = false
): String {
    val clean = config.sanitized()
    val parts = buildList {
        if (relativeMouseForced) add("相对鼠标 (FPS)")
        add("指针 ${formatSpeedMultiplier(clean.pointerSpeed)}")
        add("滚轮 ${formatSpeedMultiplier(clean.scrollSpeed)}")
        add(if (clean.naturalScroll) "自然滚动" else "传统滚动")
        if (clean.dragLockEnabled) add("抬手续拖")
        if (clean.twoFingerBackForwardEnabled) add("双指前进后退")
    }
    return parts.joinToString(" · ")
}

private fun formatSpeedMultiplier(speed: Float): String =
    String.format(Locale.US, "%.1fx", speed)

private fun snapSpeedStep(raw: Float): Float {
    val snapped = (raw * 10f).roundToInt() / 10f
    return TouchpadTuningConfig.sanitizeSpeed(snapped)
}

/**
 * In-session Liquid Glass Trackpad & Gesture Settings sheet (hosted inside [ImmersiveOledSheet]).
 * Strictly uses [VelaColors] tokens with zero raw hex values so `check-design-tokens.py` stays green.
 */
@Composable
fun GestureSettingsSheetContent(
    config: TouchpadTuningConfig,
    hostOs: String,
    threeFingerRomConflictDetected: Boolean,
    onConfigChange: (TouchpadTuningConfig) -> Unit,
    onSwitchToChordedPreset: () -> Unit,
    onResetDefaults: () -> Unit = { onConfigChange(TouchpadTuningConfig.DEFAULT) },
    relativeMouseForced: Boolean = false,
    onToggleRelativeMouseForced: (Boolean) -> Unit = {}
) {
    val composeView = LocalView.current
    val cleanConfig = remember(config) { config.sanitized() }
    val isWindows = remember(hostOs) { WindowsLockUnlockPolicy.isWindowsHost(hostOs) }
    val cheatSheetItems = remember(cleanConfig, hostOs) {
        buildGestureCheatSheetItems(cleanConfig, hostOs)
    }
    var tuningExpanded by remember { mutableStateOf(false) }
    val chevronRotation by animateFloatAsState(
        targetValue = if (tuningExpanded) 180f else 0f,
        animationSpec = tween(durationMillis = 180),
        label = "gestureTuningChevron"
    )
    val tuningSummary = remember(cleanConfig, relativeMouseForced) {
        formatGestureTuningSummary(cleanConfig, relativeMouseForced)
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        // Header
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = "触控板与手势",
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = "所有调校即时生效，无需断开重连",
                    fontSize = 12.sp,
                    color = VelaColors.TextSecondary
                )
            }
            if (cleanConfig != TouchpadTuningConfig.DEFAULT || relativeMouseForced) {
                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    modifier = Modifier
                        .clip(RoundedCornerShape(10.dp))
                        .clickable {
                            VelaHaptics.tick(composeView)
                            onResetDefaults()
                        }
                ) {
                    Text(
                        text = "恢复默认",
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                    )
                }
            }
        }

        // ROM 3-finger conflict banner (shown only when conflict detected while using MAC_NATIVE)
        AnimatedVisibility(
            visible = threeFingerRomConflictDetected && cleanConfig.preset == GesturePreset.MAC_NATIVE,
            enter = expandVertically(tween(180)) + fadeIn(tween(160)),
            exit = shrinkVertically(tween(160)) + fadeOut(tween(120))
        ) {
            Surface(
                color = VelaColors.WarningAmber.copy(alpha = 0.14f),
                shape = RoundedCornerShape(16.dp),
                border = BorderStroke(1.dp, VelaColors.WarningAmber.copy(alpha = 0.45f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "检测到系统拦截了三指手势",
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.WarningAmber
                    )
                    Text(
                        text = "当前系统可能启用了三指截屏或三指分屏。可切换为最多仅需 2 指的「双手修饰锚点」模式以彻底规避冲突。",
                        fontSize = 12.sp,
                        color = VelaColors.TextSecondary
                    )
                    Surface(
                        color = VelaColors.AccentCyan,
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier
                            .clip(RoundedCornerShape(12.dp))
                            .clickable {
                                VelaHaptics.confirm(composeView)
                                onSwitchToChordedPreset()
                            }
                    ) {
                        Text(
                            text = "切换到双手修饰锚点模式",
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.OnAccent,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                        )
                    }
                }
            }
        }

        // 1. 3 Selectable Preset Cards
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            GesturePreset.entries.forEach { preset ->
                val selected = cleanConfig.preset == preset
                Surface(
                    color = if (selected) VelaColors.AccentSoft else VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        width = if (selected) 1.25.dp else 1.dp,
                        color = if (selected) VelaColors.AccentCyan.copy(alpha = 0.72f) else VelaColors.Hairline
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .clickable {
                            if (!selected) {
                                VelaHaptics.tick(composeView)
                                onConfigChange(cleanConfig.copy(preset = preset))
                            }
                        }
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .size(18.dp)
                                .clip(CircleShape)
                                .background(
                                    if (selected) VelaColors.AccentCyan else VelaColors.ElevatedSurface
                                ),
                            contentAlignment = Alignment.Center
                        ) {
                            if (selected) {
                                Box(
                                    modifier = Modifier
                                        .size(7.dp)
                                        .clip(CircleShape)
                                        .background(VelaColors.OnAccent)
                                )
                            }
                        }
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = gesturePresetTitle(preset),
                                fontSize = 14.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = gesturePresetSubtitle(preset),
                                fontSize = 11.5.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                    }
                }
            }
        }

        // 2. Preset-specific role selector
        when (cleanConfig.preset) {
            GesturePreset.MAC_NATIVE -> {
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Box(modifier = Modifier.padding(horizontal = 14.dp, vertical = 11.dp)) {
                        SessionMoreOptionPillRow(
                            label = "三指归属",
                            options = listOf(
                                ThreeFingerRole.WORKSPACE_GESTURES to "桌面手势",
                                ThreeFingerRole.THREE_FINGER_DRAG to "三指拖移"
                            ),
                            selectedKey = cleanConfig.threeFingerRole,
                            onSelect = { role ->
                                VelaHaptics.tick(composeView)
                                onConfigChange(cleanConfig.copy(threeFingerRole = role))
                            }
                        )
                    }
                }
            }
            GesturePreset.CHORDED_MODIFIER -> {
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Box(modifier = Modifier.padding(horizontal = 14.dp, vertical = 11.dp)) {
                        SessionMoreOptionPillRow(
                            label = "第二指归属",
                            options = listOf(
                                ChordedSecondaryRole.WORKSPACE_GESTURES to "桌面手势",
                                ChordedSecondaryRole.PRECISION_DRAG to "精准拖移"
                            ),
                            selectedKey = cleanConfig.chordedSecondaryRole,
                            onSelect = { role ->
                                VelaHaptics.tick(composeView)
                                onConfigChange(cleanConfig.copy(chordedSecondaryRole = role))
                            }
                        )
                    }
                }
            }
            GesturePreset.ONE_HANDED_CAPSULE -> Unit
        }

        // 3. Dynamic Interactive Gesture Cheat-Sheet Card
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "交互式手势速查卡",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary
                    )
                    Surface(
                        color = VelaColors.AccentSoft,
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.42f))
                    ) {
                        Text(
                            text = gesturePresetShortLabel(cleanConfig.preset),
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.AccentCyan,
                            modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.dp)
                        )
                    }
                }
                cheatSheetItems.forEach { item ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(0.75.dp, VelaColors.Hairline)
                        ) {
                            Text(
                                text = item.gesture,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                            )
                        }
                        Text(
                            text = item.action,
                            fontSize = 11.5.sp,
                            color = VelaColors.TextSecondary,
                            modifier = Modifier.weight(1f),
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }

        // 4. Collapsible Ergonomics & Tuning Controls
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { tuningExpanded = !tuningExpanded }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = "手感与速度微调",
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
                        Text(
                            text = tuningSummary,
                            fontSize = 11.5.sp,
                            color = VelaColors.TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                    Icon(
                        imageVector = VelaIcons.ChevronDown,
                        contentDescription = if (tuningExpanded) "收起微调选项" else "展开微调选项",
                        tint = VelaColors.TextSecondary,
                        modifier = Modifier
                            .size(18.dp)
                            .rotate(chevronRotation)
                    )
                }

                AnimatedVisibility(
                    visible = tuningExpanded,
                    enter = expandVertically(tween(200)) + fadeIn(tween(180)),
                    exit = shrinkVertically(tween(180)) + fadeOut(tween(140))
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 14.dp, end = 14.dp, bottom = 14.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(0.75.dp)
                                .background(VelaColors.Divider)
                        )

                        GestureSpeedSliderRow(
                            label = "指针灵敏度",
                            value = cleanConfig.pointerSpeed,
                            onValueChange = { next ->
                                onConfigChange(cleanConfig.copy(pointerSpeed = snapSpeedStep(next)))
                            }
                        )

                        GestureSpeedSliderRow(
                            label = "滚轮速度",
                            value = cleanConfig.scrollSpeed,
                            onValueChange = { next ->
                                onConfigChange(cleanConfig.copy(scrollSpeed = snapSpeedStep(next)))
                            }
                        )

                        GestureSwitchRow(
                            label = "自然滚动",
                            subtitle = "内容跟随手指方向滚动（与 macOS 一致）",
                            checked = cleanConfig.naturalScroll,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(naturalScroll = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = "滚动惯性",
                            subtitle = "抬手后按 120Hz 平滑减速滑行",
                            checked = cleanConfig.scrollInertiaEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(scrollInertiaEnabled = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = "抬手续拖 (Drag Lock)",
                            subtitle = "拖拽抬手后 250ms 内落指可无缝接续拖拽",
                            checked = cleanConfig.dragLockEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(dragLockEnabled = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = "双指快扫前进/后退",
                            subtitle = if (isWindows) "映射 Alt+← / Alt+→" else "映射 ⌘[ / ⌘]",
                            checked = cleanConfig.twoFingerBackForwardEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(twoFingerBackForwardEnabled = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = "相对鼠标 (FPS) / Relative Mouse",
                            subtitle = "强制 3D 游戏原生相对位移并隐藏浮层光标（默认关闭自动识别）",
                            checked = relativeMouseForced,
                            onCheckedChange = { enabled ->
                                VelaHaptics.tick(composeView)
                                onToggleRelativeMouseForced(enabled)
                            }
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun GestureSpeedSliderRow(
    label: String,
    value: Float,
    onValueChange: (Float) -> Unit
) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = label,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextPrimary
            )
            Text(
                text = formatSpeedMultiplier(value),
                fontSize = 12.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.AccentCyan
            )
        }
        Slider(
            value = value.coerceIn(TouchpadTuningConfig.MIN_SPEED, TouchpadTuningConfig.MAX_SPEED),
            onValueChange = onValueChange,
            valueRange = TouchpadTuningConfig.MIN_SPEED..TouchpadTuningConfig.MAX_SPEED,
            steps = 14,
            colors = SliderDefaults.colors(
                thumbColor = VelaColors.AccentCyan,
                activeTrackColor = VelaColors.AccentCyan,
                inactiveTrackColor = VelaColors.ElevatedSurface,
                activeTickColor = VelaColors.OnAccent.copy(alpha = 0.45f),
                inactiveTickColor = VelaColors.HairlineStrong
            )
        )
    }
}

@Composable
private fun GestureSwitchRow(
    label: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp)
        ) {
            Text(
                text = label,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextPrimary
            )
            Text(
                text = subtitle,
                fontSize = 11.sp,
                color = VelaColors.TextSecondary
            )
        }
        Switch(
            checked = checked,
            onCheckedChange = onCheckedChange,
            colors = SwitchDefaults.colors(
                checkedThumbColor = VelaColors.OnAccent,
                checkedTrackColor = VelaColors.AccentCyan,
                uncheckedThumbColor = VelaColors.TextSecondary,
                uncheckedTrackColor = VelaColors.ElevatedSurface,
                uncheckedBorderColor = VelaColors.HairlineStrong
            )
        )
    }
}
