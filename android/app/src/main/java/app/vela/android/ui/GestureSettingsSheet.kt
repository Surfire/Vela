package app.vela.android.ui

import android.content.Context
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import app.vela.android.R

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
import androidx.compose.ui.platform.LocalConfiguration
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
 * Pure presentation helpers for Trackpad Engine 2.0 preset labels and edge-accurate dynamic cheat sheet.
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
    GesturePreset.ONE_HANDED_CAPSULE -> "手机默认 · 无三指冲突（1/2 指触控 + 胶囊切屏）"
    GesturePreset.CHORDED_MODIFIER -> "平板默认 · 零三指冲突（按住轻震 + 第二指操作）"
    GesturePreset.MAC_NATIVE -> "进阶选项 · 需先在系统设置关闭三指截屏与三指分屏"
}

data class GestureCheatSheetItem(
    val gesture: String,
    val action: String
)

fun buildGestureCheatSheetItems(
    config: TouchpadTuningConfig,
    hostOs: String = "macos",
    collapsedHandleEdge: DockHandleEdge = DockHandleEdge.BOTTOM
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
                if (collapsedHandleEdge.isHorizontalEdge) {
                    val edgeName = if (collapsedHandleEdge == DockHandleEdge.TOP) "顶部" else "底部"
                    add(
                        GestureCheatSheetItem(
                            gesture = "底栏 / ${edgeName}悬浮胶囊左右扫",
                            action = "切换桌面空间 (Space)"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "底栏 / ${edgeName}悬浮胶囊向内滑",
                            action = "快速切换电脑与屏幕"
                        )
                    )
                } else {
                    val sideName = if (collapsedHandleEdge == DockHandleEdge.LEFT) "左侧" else "右侧"
                    add(
                        GestureCheatSheetItem(
                            gesture = "${sideName}把手上下扫 / 展开底栏左右扫",
                            action = "切换桌面空间 (Space)"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = "展开底栏上滑（${sideName}把手已避让系统返回）",
                            action = "快速切换电脑与屏幕"
                        )
                    )
                }
                add(
                    GestureCheatSheetItem(
                        gesture = "长按底栏键盘图标",
                        action = "本次会话暂停 / 恢复自动弹键盘"
                    )
                )
            }
        }
    }
}

internal fun formatGestureTuningSummary(
    config: TouchpadTuningConfig,
    @Suppress("UNUSED_PARAMETER")
    relativeMouseForced: Boolean = false
): String {
    val clean = config.sanitized()
    val parts = buildList {
        add("指针 ${formatSpeedMultiplier(clean.pointerSpeed)}")
        add("滚轮 ${formatSpeedMultiplier(clean.scrollSpeed)}")
        add(if (clean.naturalScroll) "自然滚动" else "传统滚动")
        if (clean.dragLockEnabled) add("抬手续拖")
        if (clean.twoFingerBackForwardEnabled) add("双指前进后退")
    }
    return parts.joinToString(" · ")
}

internal fun gesturePresetTitle(context: Context, preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> context.getString(R.string.gesture_preset_mac_title)
    GesturePreset.CHORDED_MODIFIER -> context.getString(R.string.gesture_preset_chorded_title)
    GesturePreset.ONE_HANDED_CAPSULE -> context.getString(R.string.gesture_preset_onehanded_title)
}

internal fun gesturePresetShortLabel(context: Context, preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> context.getString(R.string.gesture_preset_mac_short)
    GesturePreset.CHORDED_MODIFIER -> context.getString(R.string.gesture_preset_chorded_short)
    GesturePreset.ONE_HANDED_CAPSULE -> context.getString(R.string.gesture_preset_onehanded_short)
}

internal fun gesturePresetSubtitle(context: Context, preset: GesturePreset): String = when (preset) {
    GesturePreset.MAC_NATIVE -> context.getString(R.string.gesture_preset_mac_tagline)
    GesturePreset.CHORDED_MODIFIER -> context.getString(R.string.gesture_preset_chorded_tagline)
    GesturePreset.ONE_HANDED_CAPSULE -> context.getString(R.string.gesture_preset_onehanded_tagline)
}

internal fun buildGestureCheatSheetItems(
    context: Context,
    config: TouchpadTuningConfig,
    hostOs: String,
    collapsedHandleEdge: DockHandleEdge = DockHandleEdge.BOTTOM
): List<GestureCheatSheetItem> {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    val missionLabel = if (isWindows) context.getString(R.string.gesture_cheat_mission_win) else context.getString(R.string.gesture_cheat_mission_mac)
    val exposeLabel = if (isWindows) context.getString(R.string.gesture_cheat_expose_win) else context.getString(R.string.gesture_cheat_expose_mac)
    val backForwardLabel = if (isWindows) context.getString(R.string.gesture_cheat_back_fwd_win) else context.getString(R.string.gesture_cheat_back_fwd_mac)
    return buildList {
        add(
            GestureCheatSheetItem(
                gesture = context.getString(R.string.gesture_cheat_tap_g),
                action = context.getString(R.string.gesture_cheat_tap_a)
            )
        )
        add(
            GestureCheatSheetItem(
                gesture = if (config.dragLockEnabled) context.getString(R.string.gesture_cheat_drag_lock_g) else context.getString(R.string.gesture_cheat_drag_g),
                action = if (config.dragLockEnabled) context.getString(R.string.gesture_cheat_drag_lock_a) else context.getString(R.string.gesture_cheat_drag_a)
            )
        )
        add(
            GestureCheatSheetItem(
                gesture = context.getString(R.string.gesture_cheat_scroll_g),
                action = if (config.naturalScroll) context.getString(R.string.gesture_cheat_scroll_nat_a) else context.getString(R.string.gesture_cheat_scroll_trad_a)
            )
        )
        if (config.twoFingerBackForwardEnabled) {
            add(
                GestureCheatSheetItem(
                    gesture = context.getString(R.string.gesture_cheat_2f_swipe_g),
                    action = backForwardLabel
                )
            )
        }
        when (config.preset) {
            GesturePreset.MAC_NATIVE -> {
                if (config.threeFingerRole == ThreeFingerRole.THREE_FINGER_DRAG) {
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_3f_drag_g),
                            action = if (config.dragLockEnabled) context.getString(R.string.gesture_cheat_3f_drag_lock_a) else context.getString(R.string.gesture_cheat_3f_drag_a)
                        )
                    )
                } else {
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_3f_lr_g),
                            action = context.getString(R.string.gesture_cheat_spaces_a)
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_3f_ud_g),
                            action = "$missionLabel / $exposeLabel"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_3f_tap_g),
                            action = context.getString(R.string.gesture_cheat_middle_click_a)
                        )
                    )
                }
            }
            GesturePreset.CHORDED_MODIFIER -> {
                add(
                    GestureCheatSheetItem(
                        gesture = context.getString(R.string.gesture_cheat_anchor_drag_g),
                        action = context.getString(R.string.gesture_cheat_anchor_drag_a)
                    )
                )
                if (config.chordedSecondaryRole == ChordedSecondaryRole.PRECISION_DRAG) {
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_chorded_move_g),
                            action = context.getString(R.string.gesture_cheat_chorded_move_a)
                        )
                    )
                } else {
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_chorded_lr_g),
                            action = context.getString(R.string.gesture_cheat_chorded_lr_a)
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_chorded_ud_g),
                            action = "$missionLabel / $exposeLabel"
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_chorded_tap_g),
                            action = context.getString(R.string.gesture_cheat_middle_click_a)
                        )
                    )
                }
            }
            GesturePreset.ONE_HANDED_CAPSULE -> {
                if (collapsedHandleEdge.isHorizontalEdge) {
                    val edgeName = context.getString(
                        if (collapsedHandleEdge == DockHandleEdge.TOP) R.string.gesture_edge_top
                        else R.string.gesture_edge_bottom
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_capsule_h_lr_g_format, edgeName),
                            action = context.getString(R.string.gesture_cheat_spaces_a)
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_capsule_h_in_g_format, edgeName),
                            action = context.getString(R.string.gesture_cheat_capsule_quick_switch_a)
                        )
                    )
                } else {
                    val sideName = context.getString(
                        if (collapsedHandleEdge == DockHandleEdge.LEFT) R.string.gesture_edge_left
                        else R.string.gesture_edge_right
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_capsule_v_ud_g_format, sideName),
                            action = context.getString(R.string.gesture_cheat_spaces_a)
                        )
                    )
                    add(
                        GestureCheatSheetItem(
                            gesture = context.getString(R.string.gesture_cheat_capsule_v_up_g_format, sideName),
                            action = context.getString(R.string.gesture_cheat_capsule_quick_switch_a)
                        )
                    )
                }
                add(
                    GestureCheatSheetItem(
                        gesture = context.getString(R.string.gesture_cheat_kb_longpress_g),
                        action = context.getString(R.string.gesture_cheat_kb_longpress_a)
                    )
                )
            }
        }
    }
}

internal fun formatGestureTuningSummary(
    context: Context,
    config: TouchpadTuningConfig,
    relativeMouseForced: Boolean = false
): String {
    val clean = config.sanitized()
    return buildList {
        if (relativeMouseForced) add(context.getString(R.string.overlay_adv_relative_mouse))
        add(context.getString(R.string.gesture_summary_pointer_format, formatSpeedMultiplier(clean.pointerSpeed)))
        add(context.getString(R.string.gesture_summary_scroll_format, formatSpeedMultiplier(clean.scrollSpeed)))
        add(if (clean.naturalScroll) context.getString(R.string.gesture_summary_natural_scroll) else context.getString(R.string.gesture_summary_classic_scroll))
        if (clean.dragLockEnabled) add(context.getString(R.string.gesture_summary_drag_lock))
        if (clean.twoFingerBackForwardEnabled) add(context.getString(R.string.gesture_summary_2f_back_fwd))
    }.joinToString(" · ")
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
 *
 * Note: [relativeMouseForced] and [onToggleRelativeMouseForced] are retained solely for source
 * compatibility with older call sites; Relative Mouse (FPS) lives exclusively in unified Input
 * settings so it is never duplicated here.
 */
@Composable
fun GestureSettingsSheetContent(
    config: TouchpadTuningConfig,
    hostOs: String,
    threeFingerRomConflictDetected: Boolean,
    onConfigChange: (TouchpadTuningConfig) -> Unit,
    onSwitchToChordedPreset: () -> Unit,
    onResetDefaults: () -> Unit = { onConfigChange(TouchpadTuningConfig.DEFAULT) },
    @Suppress("UNUSED_PARAMETER")
    relativeMouseForced: Boolean = false,
    @Suppress("UNUSED_PARAMETER")
    onToggleRelativeMouseForced: (Boolean) -> Unit = {},
    directTouchMode: Boolean = false,
    onSwitchToTrackpadMode: () -> Unit = {},
    collapsedHandleEdge: DockHandleEdge = DockHandleEdge.BOTTOM
) {
    val composeView = LocalView.current
    val context = LocalContext.current
    val smallestWidthDp = LocalConfiguration.current.smallestScreenWidthDp
    val recommendedPreset = remember(smallestWidthDp) {
        GesturePreset.defaultForSmallestWidthDp(smallestWidthDp)
    }
    val recommendedDefaultConfig = remember(smallestWidthDp) {
        TouchpadTuningConfig.defaultForSmallestWidthDp(smallestWidthDp)
    }
    val cleanConfig = remember(config) { config.sanitized() }
    val isWindows = remember(hostOs) { WindowsLockUnlockPolicy.isWindowsHost(hostOs) }
    val cheatSheetItems = remember(context, cleanConfig, hostOs, collapsedHandleEdge) {
        buildGestureCheatSheetItems(context, cleanConfig, hostOs, collapsedHandleEdge)
    }
    var pendingMacNativeOptIn by remember { mutableStateOf(false) }
    var tuningExpanded by remember { mutableStateOf(false) }
    val chevronRotation by animateFloatAsState(
        targetValue = if (tuningExpanded) 180f else 0f,
        animationSpec = tween(durationMillis = 180),
        label = "gestureTuningChevron"
    )
    val tuningSummary = remember(context, cleanConfig) {
        formatGestureTuningSummary(context, cleanConfig)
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
                    text = stringResource(R.string.overlay_more_touchpad_gestures),
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = stringResource(R.string.gesture_sheet_subtitle),
                    fontSize = 12.sp,
                    color = VelaColors.TextSecondary
                )
            }
            if (cleanConfig != recommendedDefaultConfig) {
                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    modifier = Modifier
                        .clip(RoundedCornerShape(10.dp))
                        .clickable {
                            VelaHaptics.tick(composeView)
                            pendingMacNativeOptIn = false
                            onResetDefaults()
                        }
                ) {
                    Text(
                        text = stringResource(R.string.gamepad_reset_defaults),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                    )
                }
            }
        }

        // Direct-touch mode notice banner with 1-tap switch back to Trackpad
        AnimatedVisibility(
            visible = directTouchMode,
            enter = expandVertically(tween(180)) + fadeIn(tween(160)),
            exit = shrinkVertically(tween(160)) + fadeOut(tween(120))
        ) {
            Surface(
                color = VelaColors.AccentSoft,
                shape = RoundedCornerShape(14.dp),
                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "当前为直触模式，切回触控板后手势生效",
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.weight(1f)
                    )
                    Surface(
                        color = VelaColors.AccentCyan,
                        shape = RoundedCornerShape(10.dp),
                        modifier = Modifier
                            .clip(RoundedCornerShape(10.dp))
                            .clickable {
                                VelaHaptics.confirm(composeView)
                                onSwitchToTrackpadMode()
                            }
                    ) {
                        Text(
                            text = "切回触控板",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.OnAccent,
                            modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp)
                        )
                    }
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
                        text = stringResource(R.string.gesture_conflict_title),
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.WarningAmber
                    )
                    Text(
                        text = stringResource(R.string.gesture_conflict_body),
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
                            text = stringResource(R.string.gesture_conflict_switch_btn),
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.OnAccent,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                        )
                    }
                }
            }
        }

        // 1. 3 Selectable Preset Cards (safe defaults first; MAC_NATIVE requires explicit opt-in)
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            GesturePreset.entries.forEach { preset ->
                val selected = cleanConfig.preset == preset
                val isRecommended = preset == recommendedPreset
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
                                if (preset == GesturePreset.MAC_NATIVE) {
                                    pendingMacNativeOptIn = true
                                } else {
                                    pendingMacNativeOptIn = false
                                    onConfigChange(cleanConfig.copy(preset = preset))
                                }
                            }
                        }
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Row(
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
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                                ) {
                                    Text(
                                        text = gesturePresetTitle(context, preset),
                                        fontSize = 14.sp,
                                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                        color = VelaColors.TextPrimary
                                    )
                                    if (isRecommended) {
                                        Surface(
                                            color = VelaColors.AccentSoft,
                                            shape = RoundedCornerShape(6.dp),
                                            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.42f))
                                        ) {
                                            Text(
                                                text = stringResource(R.string.gesture_preset_recommended),
                                                fontSize = 10.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = VelaColors.AccentCyan,
                                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 1.dp)
                                            )
                                        }
                                    }
                                }
                                Text(
                                    text = gesturePresetSubtitle(context, preset),
                                    fontSize = 11.5.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                        }

                        // Inline opt-in confirmation when enabling MAC_NATIVE 3-finger gestures
                        if (preset == GesturePreset.MAC_NATIVE && pendingMacNativeOptIn && !selected) {
                            Surface(
                                color = VelaColors.WarningAmber.copy(alpha = 0.12f),
                                shape = RoundedCornerShape(12.dp),
                                border = BorderStroke(0.75.dp, VelaColors.WarningAmber.copy(alpha = 0.42f)),
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Column(
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Text(
                                        text = stringResource(R.string.gesture_mac_native_opt_in_notice),
                                        fontSize = 11.5.sp,
                                        color = VelaColors.TextSecondary
                                    )
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Surface(
                                            color = VelaColors.ElevatedSurface,
                                            shape = RoundedCornerShape(9.dp),
                                            border = BorderStroke(0.75.dp, VelaColors.Hairline),
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(9.dp))
                                                .clickable {
                                                    VelaHaptics.tick(composeView)
                                                    pendingMacNativeOptIn = false
                                                }
                                        ) {
                                            Text(
                                                text = stringResource(R.string.gesture_mac_native_opt_in_cancel),
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = VelaColors.TextSecondary,
                                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                            )
                                        }
                                        Surface(
                                            color = VelaColors.AccentCyan,
                                            shape = RoundedCornerShape(9.dp),
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(9.dp))
                                                .clickable {
                                                    VelaHaptics.confirm(composeView)
                                                    pendingMacNativeOptIn = false
                                                    onConfigChange(cleanConfig.copy(preset = GesturePreset.MAC_NATIVE))
                                                }
                                        ) {
                                            Text(
                                                text = stringResource(R.string.gesture_mac_native_opt_in_confirm),
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                color = VelaColors.OnAccent,
                                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                                            )
                                        }
                                    }
                                }
                            }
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
                            label = stringResource(R.string.gesture_role_3f_label),
                            options = listOf(
                                ThreeFingerRole.WORKSPACE_GESTURES to stringResource(R.string.gesture_role_workspace),
                                ThreeFingerRole.THREE_FINGER_DRAG to stringResource(R.string.gesture_role_3f_drag)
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
                            label = stringResource(R.string.gesture_role_2nd_label),
                            options = listOf(
                                ChordedSecondaryRole.WORKSPACE_GESTURES to stringResource(R.string.gesture_role_workspace),
                                ChordedSecondaryRole.PRECISION_DRAG to stringResource(R.string.gesture_role_precision_drag)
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

        // 3. Dynamic Interactive Gesture Cheat-Sheet Card (synced with collapsedHandleEdge)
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
                        text = stringResource(R.string.gesture_cheatsheet_title),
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
                            text = gesturePresetShortLabel(context, cleanConfig.preset),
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

        // 4. Collapsible Ergonomics & Tuning Controls (duplicate Relative Mouse FPS toggle removed)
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
                            text = stringResource(R.string.gesture_tuning_title),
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
                        contentDescription = if (tuningExpanded) stringResource(R.string.gesture_cd_collapse_tuning) else stringResource(R.string.gesture_cd_expand_tuning),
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
                            label = stringResource(R.string.gesture_tuning_pointer),
                            value = cleanConfig.pointerSpeed,
                            onValueChange = { next ->
                                onConfigChange(cleanConfig.copy(pointerSpeed = snapSpeedStep(next)))
                            }
                        )

                        GestureSpeedSliderRow(
                            label = stringResource(R.string.gesture_tuning_scroll),
                            value = cleanConfig.scrollSpeed,
                            onValueChange = { next ->
                                onConfigChange(cleanConfig.copy(scrollSpeed = snapSpeedStep(next)))
                            }
                        )

                        GestureSwitchRow(
                            label = stringResource(R.string.gesture_summary_natural_scroll),
                            subtitle = stringResource(R.string.gesture_tuning_natural_sub),
                            checked = cleanConfig.naturalScroll,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(naturalScroll = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = stringResource(R.string.gesture_tuning_inertia),
                            subtitle = stringResource(R.string.gesture_tuning_inertia_sub),
                            checked = cleanConfig.scrollInertiaEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(scrollInertiaEnabled = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = stringResource(R.string.gesture_tuning_drag_lock),
                            subtitle = stringResource(R.string.gesture_tuning_drag_lock_sub),
                            checked = cleanConfig.dragLockEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(dragLockEnabled = enabled))
                            }
                        )

                        GestureSwitchRow(
                            label = stringResource(R.string.gesture_tuning_2f_bf),
                            subtitle = if (isWindows) stringResource(R.string.gesture_tuning_2f_bf_win) else stringResource(R.string.gesture_tuning_2f_bf_mac),
                            checked = cleanConfig.twoFingerBackForwardEnabled,
                            onCheckedChange = { enabled ->
                                onConfigChange(cleanConfig.copy(twoFingerBackForwardEnabled = enabled))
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
