package app.vela.android.ui

import android.content.Context
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import app.vela.android.R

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
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.input.GAMEPAD_MAX_SLOTS
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadHardwareProfile
import app.vela.android.input.HardwareGamepadConfig
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.session.ConnectedGamepadUiItem
import app.vela.android.session.WindowsLockUnlockPolicy
import java.util.Locale
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Monochrome SF-inspired vector icon for Gamepad entries (zero material-icons-extended APK bloat).
 */
internal val GamepadVectorIcon: ImageVector by lazy {
    val stroke = SolidColor(Color.White)
    ImageVector.Builder(
        name = "Gamepad",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f
    ).apply {
        // Controller outer silhouette
        path(
            stroke = stroke,
            strokeLineWidth = 1.75f,
            strokeLineCap = StrokeCap.Round,
            strokeLineJoin = StrokeJoin.Round
        ) {
            moveTo(6.8f, 6.5f)
            lineTo(17.2f, 6.5f)
            quadTo(20.6f, 6.5f, 21.3f, 10.6f)
            lineTo(21.8f, 15.1f)
            quadTo(22.1f, 18.2f, 19.6f, 18.5f)
            quadTo(17.7f, 18.7f, 16.5f, 16.8f)
            lineTo(15.4f, 15.2f)
            lineTo(8.6f, 15.2f)
            lineTo(7.5f, 16.8f)
            quadTo(6.3f, 18.7f, 4.4f, 18.5f)
            quadTo(1.9f, 18.2f, 2.2f, 15.1f)
            lineTo(2.7f, 10.6f)
            quadTo(3.4f, 6.5f, 6.8f, 6.5f)
            close()
            // Left D-pad cross
            moveTo(7.5f, 9.6f); lineTo(7.5f, 12.6f)
            moveTo(6.0f, 11.1f); lineTo(9.0f, 11.1f)
        }
        // Right face buttons (2 dots)
        path(fill = stroke) {
            moveTo(16.6f, 10.2f)
            arcTo(0.95f, 0.95f, 0f, true, true, 14.7f, 10.2f)
            arcTo(0.95f, 0.95f, 0f, true, true, 16.6f, 10.2f)
            close()
            moveTo(18.7f, 12.1f)
            arcTo(0.95f, 0.95f, 0f, true, true, 16.8f, 12.1f)
            arcTo(0.95f, 0.95f, 0f, true, true, 18.7f, 12.1f)
            close()
        }
    }.build()
}

enum class GamepadDriverBadgeTone {
    READY,
    WARNING,
    NEUTRAL
}

data class GamepadHostDriverStatusUi(
    val badgeText: String,
    val detailText: String?,
    val tone: GamepadDriverBadgeTone
)

/**
 * Pure JVM-testable progressive visibility policy for [GamepadSettingsSheetContent]:
 * - Unsupported hosts (macOS) collapse to a single concise info card with zero enabled controls.
 * - Active virtual / hardware subsections appear progressively only when relevant.
 */
data class GamepadSettingsVisibility(
    val hostSupportsGamepad: Boolean,
    val showVirtualTuning: Boolean,
    val showHardwareSwapOption: Boolean,
    val showStickDeadzone: Boolean,
    val showEmulationAndRumble: Boolean
)

fun resolveGamepadSettingsVisibility(
    hostOs: String,
    virtualGamepadVisible: Boolean,
    connectedHardwareCount: Int
): GamepadSettingsVisibility {
    val supported = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    if (!supported) {
        return GamepadSettingsVisibility(
            hostSupportsGamepad = false,
            showVirtualTuning = false,
            showHardwareSwapOption = false,
            showStickDeadzone = false,
            showEmulationAndRumble = false
        )
    }
    val hasHardware = connectedHardwareCount > 0
    val hasAnyController = virtualGamepadVisible || hasHardware
    return GamepadSettingsVisibility(
        hostSupportsGamepad = true,
        showVirtualTuning = virtualGamepadVisible,
        showHardwareSwapOption = hasHardware,
        showStickDeadzone = hasAnyController,
        showEmulationAndRumble = hasAnyController
    )
}

fun gamepadEmulationModeLabel(mode: GamepadEmulationMode): String = when (mode) {
    GamepadEmulationMode.AUTO -> "自动（推荐）"
    GamepadEmulationMode.XBOX_360 -> "Xbox 360"
    GamepadEmulationMode.DUALSHOCK_4 -> "PlayStation DS4"
}

fun gamepadEmulationModeShortLabel(mode: GamepadEmulationMode): String = when (mode) {
    GamepadEmulationMode.AUTO -> "自动"
    GamepadEmulationMode.XBOX_360 -> "Xbox 360"
    GamepadEmulationMode.DUALSHOCK_4 -> "DS4"
}

fun gamepadProfileBadgeLabel(profile: GamepadHardwareProfile): String = when (profile) {
    GamepadHardwareProfile.PLAYSTATION_DUALSENSE -> "PS5 DualSense"
    GamepadHardwareProfile.PLAYSTATION_DUALSHOCK -> "PS4 DualShock"
    GamepadHardwareProfile.XBOX -> "Xbox"
    GamepadHardwareProfile.NINTENDO_SWITCH -> "Switch"
    GamepadHardwareProfile.GENERIC -> "通用手柄"
}

fun gamepadEmulationModeCaption(): String =
    "PS5 DualSense 在自动模式下映射为原生 DS4，游戏显示 ×○□△ 并支持触控板点击；受主机端 ViGEm DS4 通知接口限制，DS4 模式暂不下发主机震动与自适应扳机阻尼，如需完整双马达震动（含 PS5 蓝牙马达）请切换为 Xbox 360 模式。"

fun gamepadSlotLabel(slot: Int): String =
    "P${slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1) + 1}"

fun resolveHostDriverStatusUi(
    hostOs: String,
    driverReady: Boolean?,
    statusMessage: String?
): GamepadHostDriverStatusUi {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    if (!isWindows) {
        return GamepadHostDriverStatusUi(
            badgeText = "macOS 暂不支持虚拟手柄",
            detailText = "macOS 系统暂未开放用户态虚拟手柄驱动，手柄模拟与震动反馈请连接 Windows 主机使用。",
            tone = GamepadDriverBadgeTone.NEUTRAL
        )
    }
    return when (driverReady) {
        true -> GamepadHostDriverStatusUi(
            badgeText = "ViGEmBus 就绪",
            detailText = null,
            tone = GamepadDriverBadgeTone.READY
        )
        false -> {
            val cleanMsg = statusMessage?.trim().orEmpty()
            val detail = if (cleanMsg.isNotEmpty()) {
                "$cleanMsg · 请在 Windows 电脑安装 ViGEmBus 虚拟手柄驱动后重新连接。"
            } else {
                "请在 Windows 电脑安装 ViGEmBus 虚拟手柄驱动后重新连接，即可支持 Xbox 360（含双马达震动）与 DualShock 4 模拟。"
            }
            GamepadHostDriverStatusUi(
                badgeText = "未安装 ViGEmBus",
                detailText = detail,
                tone = GamepadDriverBadgeTone.WARNING
            )
        }
        null -> GamepadHostDriverStatusUi(
            badgeText = "待检测驱动",
            detailText = "连接实体蓝牙/USB 手柄或开启屏幕虚拟手柄后，将自动检测 Windows ViGEmBus 驱动状态。",
            tone = GamepadDriverBadgeTone.NEUTRAL
        )
    }
}

fun formatGamepadMoreSheetSummary(
    connectedDevices: List<ConnectedGamepadUiItem>,
    virtualGamepadVisible: Boolean,
    emulationMode: GamepadEmulationMode
): String {
    val modeLabel = gamepadEmulationModeShortLabel(emulationMode)
    return when {
        connectedDevices.isNotEmpty() && virtualGamepadVisible ->
            "${connectedDevices.first().name} + 虚拟手柄 · $modeLabel"
        connectedDevices.size == 1 ->
            "${connectedDevices.first().name} (${gamepadSlotLabel(connectedDevices.first().slot)}) · $modeLabel"
        connectedDevices.size > 1 ->
            "已连接 ${connectedDevices.size} 个实体手柄 · $modeLabel"
        virtualGamepadVisible ->
            "屏幕虚拟手柄已开启 · $modeLabel"
        else ->
            "未连接实体手柄 · 支持蓝牙/USB 与虚拟手柄"
    }
}

internal fun snapDeadzoneStep(raw: Float): Float {
    val snapped = (raw * 100f).roundToInt() / 100f
    return VelaAppPrefs.sanitizeGamepadStickDeadzone(snapped)
}

internal fun snapRumbleIntensityStep(raw: Float): Float {
    val snapped = (raw * 20f).roundToInt() / 20f
    return VelaAppPrefs.sanitizeGamepadRumbleIntensity(snapped)
}

internal fun snapVirtualOpacityStep(raw: Float): Float {
    val snapped = (raw * 20f).roundToInt() / 20f
    return VirtualGamepadConfig.sanitizeOpacity(snapped)
}

internal fun snapVirtualScaleStep(raw: Float): Float {
    val snapped = (raw * 20f).roundToInt() / 20f
    return VirtualGamepadConfig.sanitizeScale(snapped)
}

internal fun snapLookSensitivityStep(raw: Float): Float {
    val snapped = (raw * 20f).roundToInt() / 20f
    return VirtualGamepadConfig.sanitizeLookSensitivity(snapped)
}

fun virtualRightZoneModeLabel(mode: VirtualRightZoneMode): String = when (mode) {
    VirtualRightZoneMode.TWIN_STICK -> "双摇杆 (Twin-Stick)"
    VirtualRightZoneMode.SWIPE_LOOK -> "滑屏视角 (Swipe Look)"
}

fun gamepadEmulationModeLabel(context: Context, mode: GamepadEmulationMode): String = when (mode) {
    GamepadEmulationMode.AUTO -> context.getString(R.string.gamepad_sheet_emulation_auto_rec)
    GamepadEmulationMode.XBOX_360 -> "Xbox 360"
    GamepadEmulationMode.DUALSHOCK_4 -> "PlayStation DS4"
}

fun gamepadEmulationModeShortLabel(context: Context, mode: GamepadEmulationMode): String = when (mode) {
    GamepadEmulationMode.AUTO -> context.getString(R.string.gamepad_sheet_emulation_auto)
    GamepadEmulationMode.XBOX_360 -> "Xbox 360"
    GamepadEmulationMode.DUALSHOCK_4 -> "DS4"
}

fun gamepadProfileBadgeLabel(context: Context, profile: GamepadHardwareProfile): String = when (profile) {
    GamepadHardwareProfile.PLAYSTATION_DUALSENSE -> "PS5 DualSense"
    GamepadHardwareProfile.PLAYSTATION_DUALSHOCK -> "PS4 DualShock"
    GamepadHardwareProfile.XBOX -> "Xbox"
    GamepadHardwareProfile.NINTENDO_SWITCH -> "Switch"
    GamepadHardwareProfile.GENERIC -> context.getString(R.string.gamepad_sheet_profile_generic)
}

fun resolveHostDriverStatusUi(
    context: Context,
    hostOs: String,
    driverReady: Boolean?,
    statusMessage: String?
): GamepadHostDriverStatusUi {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    if (!isWindows) {
        return GamepadHostDriverStatusUi(
            badgeText = context.getString(R.string.gamepad_sheet_driver_macos_badge),
            detailText = context.getString(R.string.gamepad_sheet_driver_macos_detail),
            tone = GamepadDriverBadgeTone.NEUTRAL
        )
    }
    return when (driverReady) {
        true -> GamepadHostDriverStatusUi(
            badgeText = context.getString(R.string.gamepad_sheet_driver_ready_badge),
            detailText = null,
            tone = GamepadDriverBadgeTone.READY
        )
        false -> {
            val cleanMsg = statusMessage?.trim().orEmpty()
            val detail = if (cleanMsg.isNotEmpty()) {
                context.getString(R.string.gamepad_sheet_driver_missing_detail_msg_format, cleanMsg)
            } else {
                context.getString(R.string.gamepad_sheet_driver_missing_detail)
            }
            GamepadHostDriverStatusUi(
                badgeText = context.getString(R.string.gamepad_sheet_driver_missing_badge),
                detailText = detail,
                tone = GamepadDriverBadgeTone.WARNING
            )
        }
        null -> GamepadHostDriverStatusUi(
            badgeText = context.getString(R.string.gamepad_sheet_driver_unknown_badge),
            detailText = context.getString(R.string.gamepad_sheet_driver_unknown_detail),
            tone = GamepadDriverBadgeTone.NEUTRAL
        )
    }
}

fun formatGamepadMoreSheetSummary(
    context: Context,
    connectedDevices: List<ConnectedGamepadUiItem>,
    virtualGamepadVisible: Boolean,
    emulationMode: GamepadEmulationMode
): String {
    val modeLabel = gamepadEmulationModeShortLabel(context, emulationMode)
    return when {
        connectedDevices.isNotEmpty() && virtualGamepadVisible ->
            context.getString(R.string.gamepad_sheet_summary_hw_and_virtual_format, connectedDevices.first().name, modeLabel)
        connectedDevices.size == 1 ->
            "${connectedDevices.first().name} (${gamepadSlotLabel(connectedDevices.first().slot)}) · $modeLabel"
        connectedDevices.size > 1 ->
            context.getString(R.string.gamepad_sheet_summary_multi_hw_format, connectedDevices.size, modeLabel)
        virtualGamepadVisible ->
            context.getString(R.string.gamepad_sheet_summary_virtual_only_format, modeLabel)
        else ->
            context.getString(R.string.gamepad_sheet_summary_none)
    }
}

fun virtualRightZoneModeLabel(context: Context, mode: VirtualRightZoneMode): String = when (mode) {
    VirtualRightZoneMode.TWIN_STICK -> context.getString(R.string.gamepad_sheet_right_twin_stick)
    VirtualRightZoneMode.SWIPE_LOOK -> context.getString(R.string.gamepad_sheet_right_swipe_look)
}

internal fun isDefaultGamepadSettings(
    emulationMode: GamepadEmulationMode,
    stickDeadzone: Float,
    swapNintendoButtons: Boolean,
    rumbleEnabled: Boolean,
    rumbleIntensity: Float,
    phoneRumbleFallback: Boolean,
    virtualGamepadConfig: VirtualGamepadConfig = VirtualGamepadConfig.DEFAULT
): Boolean {
    val cleanVpad = virtualGamepadConfig.sanitized()
    return emulationMode == VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE &&
        abs(stickDeadzone - VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE) < 0.001f &&
        swapNintendoButtons == VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS &&
        rumbleEnabled == VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED &&
        abs(rumbleIntensity - VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY) < 0.001f &&
        phoneRumbleFallback == VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK &&
        cleanVpad.rightZoneMode == VirtualGamepadConfig.DEFAULT.rightZoneMode &&
        abs(cleanVpad.opacity - VirtualGamepadConfig.DEFAULT_OPACITY) < 0.001f &&
        abs(cleanVpad.scale - VirtualGamepadConfig.DEFAULT_SCALE) < 0.001f &&
        abs(cleanVpad.lookSensitivity - VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY) < 0.001f &&
        cleanVpad.showDpad == VirtualGamepadConfig.DEFAULT.showDpad
}

/**
 * In-session OLED Liquid Glass Gamepad & Rumble Settings sheet (hosted inside [ImmersiveOledSheet]).
 * Strictly uses [VelaColors] tokens with zero raw hex values so `check-design-tokens.py` stays green.
 */
@Composable
fun GamepadSettingsSheetContent(
    hostOs: String,
    connectedDevices: List<ConnectedGamepadUiItem>,
    driverReady: Boolean?,
    statusMessage: String?,
    virtualGamepadVisible: Boolean,
    virtualGamepadSlot: Int?,
    emulationMode: GamepadEmulationMode,
    stickDeadzone: Float,
    swapNintendoButtons: Boolean,
    rumbleEnabled: Boolean,
    rumbleIntensity: Float,
    phoneRumbleFallback: Boolean,
    onToggleVirtualGamepad: (Boolean) -> Unit,
    onCustomizeVirtualLayout: () -> Unit,
    onSelectEmulationMode: (GamepadEmulationMode) -> Unit,
    onSwapNintendoButtonsChange: (Boolean) -> Unit,
    onStickDeadzoneChange: (Float) -> Unit,
    onRumbleEnabledChange: (Boolean) -> Unit,
    onRumbleIntensityChange: (Float) -> Unit,
    onPhoneRumbleFallbackChange: (Boolean) -> Unit,
    onResetDefaults: () -> Unit,
    virtualGamepadConfig: VirtualGamepadConfig = VirtualGamepadConfig.DEFAULT,
    onVirtualGamepadConfigChange: (VirtualGamepadConfig) -> Unit = {}
) {
    val composeView = LocalView.current
    val context = LocalContext.current
    val cleanVpadConfig = remember(virtualGamepadConfig) {
        virtualGamepadConfig.sanitized()
    }
    val cleanDeadzone = remember(stickDeadzone) {
        VelaAppPrefs.sanitizeGamepadStickDeadzone(stickDeadzone)
    }
    val cleanIntensity = remember(rumbleIntensity) {
        VelaAppPrefs.sanitizeGamepadRumbleIntensity(rumbleIntensity)
    }
    val visibility = remember(hostOs, virtualGamepadVisible, connectedDevices.size) {
        resolveGamepadSettingsVisibility(
            hostOs = hostOs,
            virtualGamepadVisible = virtualGamepadVisible,
            connectedHardwareCount = connectedDevices.size
        )
    }
    val driverStatusUi = remember(context, hostOs, driverReady, statusMessage) {
        resolveHostDriverStatusUi(
            context = context,
            hostOs = hostOs,
            driverReady = driverReady,
            statusMessage = statusMessage
        )
    }
    val isDefault = remember(
        emulationMode,
        cleanDeadzone,
        swapNintendoButtons,
        rumbleEnabled,
        cleanIntensity,
        phoneRumbleFallback,
        cleanVpadConfig
    ) {
        isDefaultGamepadSettings(
            emulationMode = emulationMode,
            stickDeadzone = cleanDeadzone,
            swapNintendoButtons = swapNintendoButtons,
            rumbleEnabled = rumbleEnabled,
            rumbleIntensity = cleanIntensity,
            phoneRumbleFallback = phoneRumbleFallback,
            virtualGamepadConfig = cleanVpadConfig
        )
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
                    text = stringResource(R.string.gamepad_sheet_title),
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = stringResource(
                        if (visibility.hostSupportsGamepad) R.string.gamepad_sheet_subtitle
                        else R.string.gamepad_sheet_subtitle_unsupported
                    ),
                    fontSize = 12.sp,
                    color = VelaColors.TextSecondary
                )
            }
            if (visibility.hostSupportsGamepad && !isDefault) {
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
                        text = stringResource(R.string.gamepad_reset_defaults),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                    )
                }
            }
        }

        // 1. Connection & Host Driver Status Card
        val driverBadgeColor = when (driverStatusUi.tone) {
            GamepadDriverBadgeTone.READY -> VelaColors.ConnectedGreen
            GamepadDriverBadgeTone.WARNING -> VelaColors.WarningAmber
            GamepadDriverBadgeTone.NEUTRAL -> VelaColors.TextSecondary
        }
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                width = 1.dp,
                color = if (driverStatusUi.tone == GamepadDriverBadgeTone.WARNING) {
                    VelaColors.WarningAmber.copy(alpha = 0.45f)
                } else {
                    VelaColors.Hairline
                }
            ),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = stringResource(R.string.gamepad_sheet_connection_status),
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary
                    )
                    Surface(
                        color = if (driverStatusUi.tone == GamepadDriverBadgeTone.NEUTRAL) {
                            VelaColors.ElevatedSurface
                        } else {
                            driverBadgeColor.copy(alpha = 0.16f)
                        },
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(
                            width = 0.75.dp,
                            color = if (driverStatusUi.tone == GamepadDriverBadgeTone.NEUTRAL) {
                                VelaColors.HairlineStrong
                            } else {
                                driverBadgeColor.copy(alpha = 0.45f)
                            }
                        )
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp)
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .background(driverBadgeColor, CircleShape)
                            )
                            Text(
                                text = driverStatusUi.badgeText,
                                fontSize = 10.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = driverBadgeColor
                            )
                        }
                    }
                }

                driverStatusUi.detailText?.let { detail ->
                    Text(
                        text = detail,
                        fontSize = 11.5.sp,
                        color = if (driverStatusUi.tone == GamepadDriverBadgeTone.WARNING) {
                            VelaColors.WarningAmber
                        } else {
                            VelaColors.TextSecondary
                        }
                    )
                }

                if (visibility.hostSupportsGamepad) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(0.75.dp)
                            .background(VelaColors.Divider)
                    )

                    if (connectedDevices.isEmpty()) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            Icon(
                                imageVector = GamepadVectorIcon,
                                contentDescription = null,
                                tint = VelaColors.TextTertiary,
                                modifier = Modifier.size(18.dp)
                            )
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = stringResource(R.string.gamepad_sheet_no_hw_detected),
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextSecondary
                                )
                                Text(
                                    text = stringResource(R.string.gamepad_sheet_hw_supported_list),
                                    fontSize = 11.sp,
                                    color = VelaColors.TextTertiary
                                )
                            }
                        }
                    } else {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            connectedDevices.forEach { item ->
                                val vibeLabel = when {
                                    item.hasVibrator -> stringResource(R.string.gamepad_sheet_rumble_dual)
                                    phoneRumbleFallback -> stringResource(R.string.gamepad_sheet_rumble_phone)
                                    else -> stringResource(R.string.gamepad_sheet_rumble_none)
                                }
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Surface(
                                        color = VelaColors.AccentSoft,
                                        shape = RoundedCornerShape(7.dp),
                                        border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.5f))
                                    ) {
                                        Text(
                                            text = gamepadSlotLabel(item.slot),
                                            fontSize = 10.5.sp,
                                            fontWeight = FontWeight.Bold,
                                            color = VelaColors.AccentCyan,
                                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                        )
                                    }
                                    Column(
                                        modifier = Modifier.weight(1f),
                                        verticalArrangement = Arrangement.spacedBy(1.dp)
                                    ) {
                                        Text(
                                            text = item.name,
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Medium,
                                            color = VelaColors.TextPrimary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                        Text(
                                            text = "${gamepadProfileBadgeLabel(context, item.profile)} · $vibeLabel",
                                            fontSize = 11.sp,
                                            color = VelaColors.TextSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Unsupported hosts (e.g. macOS) stop after the single concise info card above.
        if (!visibility.hostSupportsGamepad) {
            return@Column
        }

        // 2. Virtual On-Screen Gamepad Quick Toggle (& Layout Editor when enabled)
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                width = 1.dp,
                color = if (virtualGamepadVisible) {
                    VelaColors.AccentCyan.copy(alpha = 0.52f)
                } else {
                    VelaColors.Hairline
                }
            ),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                GamepadSwitchRow(
                    label = stringResource(R.string.gamepad_sheet_virtual_toggle),
                    subtitle = if (virtualGamepadVisible && virtualGamepadSlot != null) {
                        stringResource(R.string.gamepad_sheet_virtual_on_slot_format, gamepadSlotLabel(virtualGamepadSlot))
                    } else if (virtualGamepadVisible) {
                        stringResource(R.string.gamepad_sheet_virtual_on)
                    } else {
                        stringResource(R.string.gamepad_sheet_virtual_off)
                    },
                    checked = virtualGamepadVisible,
                    onCheckedChange = { enabled ->
                        VelaHaptics.tick(composeView)
                        onToggleVirtualGamepad(enabled)
                    }
                )
                if (visibility.showVirtualTuning) {
                    Surface(
                        color = VelaColors.AccentSoft,
                        shape = RoundedCornerShape(12.dp),
                        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .clickable {
                                VelaHaptics.confirm(composeView)
                                onCustomizeVirtualLayout()
                            }
                    ) {
                        Text(
                            text = stringResource(R.string.gamepad_sheet_customize_layout),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.AccentCyan,
                            textAlign = TextAlign.Center,
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 11.dp)
                        )
                    }
                }
            }
        }

        // 2b. Virtual Gamepad Appearance & Control Settings (shown only when virtual gamepad is active)
        if (visibility.showVirtualTuning) {
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = stringResource(R.string.gamepad_sheet_appearance_controls),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    listOf(
                        VirtualRightZoneMode.TWIN_STICK,
                        VirtualRightZoneMode.SWIPE_LOOK
                    ).forEach { mode ->
                        val selected = cleanVpadConfig.rightZoneMode == mode
                        Surface(
                            color = if (selected) VelaColors.AccentSoft else VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(11.dp),
                            border = BorderStroke(
                                width = if (selected) 1.25.dp else 1.dp,
                                color = if (selected) {
                                    VelaColors.AccentCyan.copy(alpha = 0.72f)
                                } else {
                                    VelaColors.Hairline
                                }
                            ),
                            modifier = Modifier
                                .weight(1f)
                                .clip(RoundedCornerShape(11.dp))
                                .clickable {
                                    if (!selected) {
                                        VelaHaptics.tick(composeView)
                                        onVirtualGamepadConfigChange(
                                            cleanVpadConfig.copy(rightZoneMode = mode).sanitized()
                                        )
                                    }
                                }
                        ) {
                            Text(
                                text = virtualRightZoneModeLabel(context, mode),
                                fontSize = 11.5.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = if (selected) VelaColors.AccentCyan else VelaColors.TextSecondary,
                                textAlign = TextAlign.Center,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 9.dp)
                            )
                        }
                    }
                }
                Text(
                    text = stringResource(R.string.gamepad_sheet_right_zone_help),
                    fontSize = 11.sp,
                    color = VelaColors.TextSecondary
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(0.75.dp)
                        .background(VelaColors.Divider)
                )
                GamepadSliderRow(
                    label = stringResource(R.string.gamepad_sheet_opacity),
                    valueText = "${(cleanVpadConfig.opacity * 100f).roundToInt()}%",
                    value = cleanVpadConfig.opacity,
                    valueRange = VirtualGamepadConfig.MIN_OPACITY..VirtualGamepadConfig.MAX_OPACITY,
                    steps = 17,
                    enabled = true,
                    onValueChange = { next ->
                        onVirtualGamepadConfigChange(
                            cleanVpadConfig.copy(opacity = snapVirtualOpacityStep(next)).sanitized()
                        )
                    }
                )
                GamepadSliderRow(
                    label = stringResource(R.string.gamepad_sheet_scale),
                    valueText = String.format(Locale.US, "%.2fx", cleanVpadConfig.scale),
                    value = cleanVpadConfig.scale,
                    valueRange = VirtualGamepadConfig.MIN_SCALE..VirtualGamepadConfig.MAX_SCALE,
                    steps = 11,
                    enabled = true,
                    onValueChange = { next ->
                        onVirtualGamepadConfigChange(
                            cleanVpadConfig.copy(scale = snapVirtualScaleStep(next)).sanitized()
                        )
                    }
                )
                GamepadSliderRow(
                    label = stringResource(R.string.gamepad_sheet_look_sensitivity),
                    valueText = String.format(Locale.US, "%.2fx", cleanVpadConfig.lookSensitivity),
                    value = cleanVpadConfig.lookSensitivity,
                    valueRange = VirtualGamepadConfig.MIN_LOOK_SENSITIVITY..VirtualGamepadConfig.MAX_LOOK_SENSITIVITY,
                    steps = 29,
                    enabled = true,
                    onValueChange = { next ->
                        onVirtualGamepadConfigChange(
                            cleanVpadConfig.copy(lookSensitivity = snapLookSensitivityStep(next)).sanitized()
                        )
                    }
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(0.75.dp)
                        .background(VelaColors.Divider)
                )
                GamepadSwitchRow(
                    label = stringResource(R.string.gamepad_sheet_show_dpad),
                    subtitle = stringResource(R.string.gamepad_sheet_show_dpad_sub),
                    checked = cleanVpadConfig.showDpad,
                    onCheckedChange = { enabled ->
                        VelaHaptics.tick(composeView)
                        onVirtualGamepadConfigChange(
                            cleanVpadConfig.copy(showDpad = enabled).sanitized()
                        )
                    }
                )
            }
        }
        }

        // 3. Host Emulation Mode Selector (shown when a virtual or hardware gamepad is active)
        if (visibility.showEmulationAndRumble) {
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = stringResource(R.string.gamepad_sheet_host_emulation),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    GamepadEmulationMode.entries.forEach { mode ->
                        val selected = emulationMode == mode
                        Surface(
                            color = if (selected) VelaColors.AccentSoft else VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(11.dp),
                            border = BorderStroke(
                                width = if (selected) 1.25.dp else 1.dp,
                                color = if (selected) {
                                    VelaColors.AccentCyan.copy(alpha = 0.72f)
                                } else {
                                    VelaColors.Hairline
                                }
                            ),
                            modifier = Modifier
                                .weight(1f)
                                .clip(RoundedCornerShape(11.dp))
                                .clickable {
                                    if (!selected) {
                                        VelaHaptics.tick(composeView)
                                        onSelectEmulationMode(mode)
                                    }
                                }
                        ) {
                            Text(
                                text = gamepadEmulationModeLabel(context, mode),
                                fontSize = 11.5.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = if (selected) VelaColors.AccentCyan else VelaColors.TextSecondary,
                                textAlign = TextAlign.Center,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 9.dp)
                            )
                        }
                    }
                }
                Text(
                    text = stringResource(R.string.gamepad_sheet_emulation_caption),
                    fontSize = 11.sp,
                    color = VelaColors.TextSecondary
                )
            }
        }
        }

        // 4. Buttons & Analog Sticks (progressively scoped to active hardware/virtual controllers)
        if (visibility.showHardwareSwapOption || visibility.showStickDeadzone) {
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = stringResource(R.string.gamepad_sheet_buttons_sticks),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                if (visibility.showHardwareSwapOption) {
                    GamepadSwitchRow(
                        label = stringResource(R.string.gamepad_sheet_swap_nintendo),
                        subtitle = stringResource(R.string.gamepad_sheet_swap_nintendo_sub),
                        checked = swapNintendoButtons,
                        onCheckedChange = { enabled ->
                            VelaHaptics.tick(composeView)
                            onSwapNintendoButtonsChange(enabled)
                        }
                    )
                    if (visibility.showStickDeadzone) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(0.75.dp)
                                .background(VelaColors.Divider)
                        )
                    }
                }
                if (visibility.showStickDeadzone) {
                    GamepadSliderRow(
                        label = stringResource(R.string.gamepad_sheet_deadzone),
                        valueText = "${(cleanDeadzone * 100f).roundToInt()}%",
                        value = cleanDeadzone,
                        valueRange = HardwareGamepadConfig.MIN_STICK_DEADZONE..HardwareGamepadConfig.MAX_STICK_DEADZONE,
                        steps = 9,
                        enabled = true,
                        onValueChange = { next -> onStickDeadzoneChange(snapDeadzoneStep(next)) }
                    )
                }
            }
        }
        }

        // 5. Rumble / Haptic Feedback (shown when a virtual or hardware gamepad is active)
        if (visibility.showEmulationAndRumble) {
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = stringResource(R.string.gamepad_sheet_rumble_section),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                GamepadSwitchRow(
                    label = stringResource(R.string.gamepad_sheet_rumble_enable),
                    subtitle = stringResource(R.string.gamepad_sheet_rumble_enable_sub),
                    checked = rumbleEnabled,
                    onCheckedChange = { enabled ->
                        VelaHaptics.tick(composeView)
                        onRumbleEnabledChange(enabled)
                    }
                )
                GamepadSliderRow(
                    label = stringResource(R.string.gamepad_sheet_rumble_intensity),
                    valueText = "${(cleanIntensity * 100f).roundToInt()}%",
                    value = cleanIntensity,
                    valueRange = 0f..1f,
                    steps = 19,
                    enabled = rumbleEnabled,
                    onValueChange = { next -> onRumbleIntensityChange(snapRumbleIntensityStep(next)) }
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(0.75.dp)
                        .background(VelaColors.Divider)
                )
                GamepadSwitchRow(
                    label = stringResource(R.string.gamepad_sheet_phone_fallback),
                    subtitle = stringResource(R.string.gamepad_sheet_phone_fallback_sub),
                    checked = phoneRumbleFallback,
                    enabled = rumbleEnabled,
                    onCheckedChange = { enabled ->
                        VelaHaptics.tick(composeView)
                        onPhoneRumbleFallbackChange(enabled)
                    }
                )
            }
        }
        }
    }
}

@Composable
private fun GamepadSliderRow(
    label: String,
    valueText: String,
    value: Float,
    valueRange: ClosedFloatingPointRange<Float>,
    steps: Int,
    enabled: Boolean,
    onValueChange: (Float) -> Unit
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (enabled) 1f else 0.45f),
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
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
                text = valueText,
                fontSize = 12.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.AccentCyan
            )
        }
        Slider(
            value = value.coerceIn(valueRange.start, valueRange.endInclusive),
            onValueChange = onValueChange,
            valueRange = valueRange,
            steps = steps,
            enabled = enabled,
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
private fun GamepadSwitchRow(
    label: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean = true,
    onCheckedChange: (Boolean) -> Unit
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (enabled) 1f else 0.45f),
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
            enabled = enabled,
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
