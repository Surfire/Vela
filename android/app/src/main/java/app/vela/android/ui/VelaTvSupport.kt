package app.vela.android.ui

import android.view.KeyEvent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import app.vela.android.transport.DiscoveredVelaHost
import app.vela.android.transport.VelaPairingPayload

/**
 * Overscan-safe TV padding margins following Android TV 10-foot design guidelines (~5% safe zone).
 */
object VelaTvMetrics {
    val OVERSCAN_HORIZONTAL = 48.dp
    val OVERSCAN_VERTICAL = 27.dp
    val FOCUS_RING_WIDTH = 2.5.dp
    const val FIRST_CONNECT_HINT_DURATION_MS = 3_000L
}

/**
 * Adds crisp 10-foot D-pad/keyboard focus visual feedback (`2.5dp` [accentColor] ring + subtle
 * scale lift) ONLY when the item holds focus in non-touch (`InputMode.Keyboard`) navigation.
 * Touch interactions on phones/tablets receive zero extra visual noise.
 */
@Composable
fun Modifier.velaTvFocusable(
    shape: Shape = RoundedCornerShape(14.dp),
    accentColor: Color = VelaColors.AccentCyan,
    scaleOnFocus: Float = 1.02f,
    enabled: Boolean = true,
    focusRequester: FocusRequester? = null,
    addFocusable: Boolean = false
): Modifier {
    val inputModeManager = LocalInputModeManager.current
    var isFocused by remember { mutableStateOf(false) }
    val showRing = enabled && isFocused && inputModeManager.inputMode == InputMode.Keyboard
    val scale by animateFloatAsState(
        targetValue = if (showRing) scaleOnFocus else 1f,
        animationSpec = tween(durationMillis = 120),
        label = "velaTvFocusScale"
    )
    var mod: Modifier = this
    if (focusRequester != null) {
        mod = mod.focusRequester(focusRequester)
    }
    mod = mod
        .graphicsLayer {
            scaleX = scale
            scaleY = scale
        }
        .onFocusChanged { isFocused = it.isFocused }
    if (showRing) {
        mod = mod.border(VelaTvMetrics.FOCUS_RING_WIDTH, accentColor, shape)
    }
    if (addFocusable) {
        mod = mod.focusable(enabled = enabled)
    }
    return mod
}

/**
 * Pure JVM-testable builder for camera-free mDNS pairing (Android TV / camera-less devices).
 *
 * Accepts either:
 * 1. A complete JSON [VelaPairingPayload] pasted by the user, OR
 * 2. A single-use pairing code (`一次性验证码`) combined with the pre-filled mDNS [DiscoveredVelaHost].
 */
object CameraFreePairingBuilder {
    fun buildPayload(
        host: DiscoveredVelaHost,
        rawInput: String
    ): VelaPairingPayload? {
        val trimmed = rawInput.trim()
        if (trimmed.isEmpty()) return null

        // If the user pasted a complete pairing JSON string, parse it directly.
        if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
            return VelaPairingPayload.parse(trimmed)
        }

        // Reject whitespace or control characters in one-time pairing codes.
        if (trimmed.any { it.isWhitespace() || it.code < 0x20 || it.code == 0x7F }) {
            return null
        }

        if (host.lanIp.isBlank() && host.tailscaleIp.isBlank()) {
            return null
        }

        return VelaPairingPayload(
            name = host.hostName.ifBlank { "My Computer" },
            lanIp = host.lanIp.trim(),
            tailscaleIp = host.tailscaleIp.trim(),
            port = host.port.takeIf { it in 1..65535 } ?: VelaPairingPayload.DEFAULT_PORT,
            fingerprint = host.fullFingerprint.trim(),
            p2pEndpointId = "",
            hostOs = host.hostOs.trim(),
            pairingToken = trimmed
        )
    }
}

/**
 * Pure JVM-testable state machine detecting a simultaneous `BACK/SELECT + START` hold for
 * [holdThresholdMs] (`600ms`) on a physical gamepad to toggle the TV Session Control Overlay.
 *
 * Design invariant: single-press `KEYCODE_BACK` / `KEYCODE_BUTTON_SELECT` is NEVER delayed or
 * swallowed by this detector, so Xbox View / Back buttons continue working at 0ms latency in games.
 */
class TvGamepadChordDetector(
    val holdThresholdMs: Long = DEFAULT_HOLD_THRESHOLD_MS
) {
    enum class ChordKey {
        BACK_OR_SELECT,
        START,
        OTHER
    }

    enum class ChordResult {
        IDLE,
        ARMED,
        TRIGGERED,
        CANCELLED
    }

    private var backPressed: Boolean = false
    private var startPressed: Boolean = false
    private var armedAtMs: Long = UNARMED
    private var triggeredForHold: Boolean = false

    val isArmed: Boolean
        get() = armedAtMs != UNARMED && !triggeredForHold

    fun onKeyEvent(key: ChordKey, isDown: Boolean, nowMs: Long): ChordResult {
        when (key) {
            ChordKey.BACK_OR_SELECT -> backPressed = isDown
            ChordKey.START -> startPressed = isDown
            ChordKey.OTHER -> return ChordResult.IDLE
        }

        if (backPressed && startPressed) {
            if (triggeredForHold) return ChordResult.IDLE
            if (armedAtMs == UNARMED) {
                armedAtMs = nowMs
                return ChordResult.ARMED
            }
            if (nowMs >= armedAtMs && (nowMs - armedAtMs) >= holdThresholdMs) {
                triggeredForHold = true
                armedAtMs = UNARMED
                return ChordResult.TRIGGERED
            }
            return ChordResult.IDLE
        }

        val wasArmed = armedAtMs != UNARMED && !triggeredForHold
        armedAtMs = UNARMED
        triggeredForHold = false
        return if (wasArmed) ChordResult.CANCELLED else ChordResult.IDLE
    }

    fun pollHold(nowMs: Long): ChordResult {
        if (!backPressed || !startPressed || triggeredForHold || armedAtMs == UNARMED) {
            return ChordResult.IDLE
        }
        if (nowMs >= armedAtMs && (nowMs - armedAtMs) >= holdThresholdMs) {
            triggeredForHold = true
            armedAtMs = UNARMED
            return ChordResult.TRIGGERED
        }
        return ChordResult.IDLE
    }

    fun reset() {
        backPressed = false
        startPressed = false
        armedAtMs = UNARMED
        triggeredForHold = false
    }

    companion object {
        const val DEFAULT_HOLD_THRESHOLD_MS: Long = 600L
        private const val UNARMED: Long = -1L

        fun classifyKeyCode(keyCode: Int): ChordKey = when (keyCode) {
            KeyEvent.KEYCODE_BUTTON_SELECT,
            KeyEvent.KEYCODE_BACK -> ChordKey.BACK_OR_SELECT
            KeyEvent.KEYCODE_BUTTON_START -> ChordKey.START
            else -> ChordKey.OTHER
        }

        fun isTvMenuTriggerKey(keyCode: Int): Boolean = when (keyCode) {
            KeyEvent.KEYCODE_MENU,
            KeyEvent.KEYCODE_SETTINGS,
            KeyEvent.KEYCODE_GUIDE -> true
            else -> false
        }
    }
}

/**
 * Whisper-quiet 3-second first-connect hint pill on Android TV explaining how to invoke
 * [VelaTvSessionControlOverlay] without touching the canvas.
 */
@Composable
fun BoxScope.VelaTvFirstConnectHintPill(
    visible: Boolean
) {
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(220)) + slideInVertically(tween(220)) { it / 2 },
        exit = fadeOut(tween(300)) + slideOutVertically(tween(260)) { it / 2 },
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .padding(bottom = 32.dp, start = 48.dp, end = 48.dp)
    ) {
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = CircleShape,
            border = BorderStroke(1.dp, VelaColors.HairlineStrong)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 18.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(VelaColors.AccentCyan, CircleShape)
                )
                Text(
                    text = "按菜单键或手柄 Select+Start 呼出控制栏",
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }
    }
}

/**
 * 10-foot OLED floating horizontal session control pill bar for Android TV / Gamepad users.
 *
 * Fully navigable with D-pad Left/Right + OK/A + Back/B. Auto-focuses `继续` whenever opened.
 */
@Composable
fun BoxScope.VelaTvSessionControlOverlay(
    visible: Boolean,
    hostName: String,
    canSwitchDisplay: Boolean,
    remoteAudioEnabled: Boolean,
    telemetryHudEnabled: Boolean,
    onResume: () -> Unit,
    onOpenDisplaySwitcher: () -> Unit,
    onToggleAudio: () -> Unit,
    onToggleTelemetryHud: () -> Unit,
    onOpenMoreSettings: () -> Unit,
    onDisconnect: () -> Unit
) {
    val resumeFocusRequester = remember { FocusRequester() }
    LaunchedEffect(visible) {
        if (visible) {
            runCatching { resumeFocusRequester.requestFocus() }
        }
    }

    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(150)) + slideInVertically(tween(180)) { it / 2 },
        exit = fadeOut(tween(130)) + slideOutVertically(tween(150)) { it / 2 },
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .padding(
                start = VelaTvMetrics.OVERSCAN_HORIZONTAL,
                end = VelaTvMetrics.OVERSCAN_HORIZONTAL,
                bottom = VelaTvMetrics.OVERSCAN_VERTICAL
            )
    ) {
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(24.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong)
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 18.dp, vertical = 14.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(8.dp)
                            .background(VelaColors.ConnectedGreen, CircleShape)
                    )
                    Text(
                        text = hostName.ifBlank { "远程电脑" },
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "· 方向键选择 · 确认键执行 · 返回键继续",
                        fontSize = 12.sp,
                        color = VelaColors.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }

                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    TvSessionControlPillButton(
                        icon = VelaIcons.PointerArrow,
                        label = "继续",
                        highlighted = true,
                        focusRequester = resumeFocusRequester,
                        onClick = onResume
                    )
                    if (canSwitchDisplay) {
                        TvSessionControlPillButton(
                            icon = VelaIcons.WindowStack,
                            label = "切换屏幕",
                            onClick = onOpenDisplaySwitcher
                        )
                    }
                    TvSessionControlPillButton(
                        icon = if (remoteAudioEnabled) VelaIcons.VolumeOn else VelaIcons.VolumeOff,
                        label = if (remoteAudioEnabled) "声音开" else "已静音",
                        active = remoteAudioEnabled,
                        onClick = onToggleAudio
                    )
                    TvSessionControlPillButton(
                        icon = VelaIcons.MacMonitor,
                        label = if (telemetryHudEnabled) "遥测开" else "性能遥测",
                        active = telemetryHudEnabled,
                        onClick = onToggleTelemetryHud
                    )
                    TvSessionControlPillButton(
                        icon = VelaIcons.Settings,
                        label = "更多设置",
                        onClick = onOpenMoreSettings
                    )
                    TvSessionControlPillButton(
                        icon = VelaIcons.CloseX,
                        label = "断开连接",
                        destructive = true,
                        onClick = onDisconnect
                    )
                }
            }
        }
    }
}

@Composable
private fun TvSessionControlPillButton(
    icon: ImageVector,
    label: String,
    highlighted: Boolean = false,
    active: Boolean = false,
    destructive: Boolean = false,
    focusRequester: FocusRequester? = null,
    onClick: () -> Unit
) {
    val shape = RoundedCornerShape(16.dp)
    val bgColor = when {
        destructive -> VelaColors.DestructiveRed.copy(alpha = 0.16f)
        highlighted -> VelaColors.AccentCyan
        active -> VelaColors.AccentSoft
        else -> VelaColors.ElevatedSurface
    }
    val borderColor = when {
        destructive -> VelaColors.DestructiveRed.copy(alpha = 0.50f)
        highlighted -> VelaColors.AccentCyan
        active -> VelaColors.AccentCyan.copy(alpha = 0.50f)
        else -> VelaColors.HairlineStrong
    }
    val contentTint = when {
        destructive -> VelaColors.DestructiveRed
        highlighted -> VelaColors.OnAccent
        active -> VelaColors.AccentCyan
        else -> VelaColors.TextPrimary
    }
    val focusRingColor = if (destructive) VelaColors.DestructiveRed else VelaColors.AccentCyan

    Surface(
        color = bgColor,
        shape = shape,
        border = BorderStroke(1.dp, borderColor),
        modifier = Modifier
            .heightIn(min = 52.dp)
            .clip(shape)
            .velaTvFocusable(
                shape = shape,
                accentColor = focusRingColor,
                focusRequester = focusRequester
            )
            .semantics {
                contentDescription = label
                role = Role.Button
            }
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = contentTint,
                modifier = Modifier.size(18.dp)
            )
            Text(
                text = label,
                fontSize = 14.sp,
                fontWeight = if (highlighted || active || destructive) FontWeight.SemiBold else FontWeight.Medium,
                color = contentTint,
                maxLines = 1
            )
        }
    }
}

/**
 * Camera-Free Pairing Dialog for Android TV and devices without cameras.
 * Pre-fills host identity & LAN address from mDNS and requires only the host's
 * one-time pairing code (`一次性验证码`) or pasted pairing info.
 */
@Composable
fun CameraFreePairingDialog(
    host: DiscoveredVelaHost,
    onDismiss: () -> Unit,
    onPasteFromClipboard: () -> String?,
    onPairAndConnect: (VelaPairingPayload) -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    var codeInput by remember(host) { mutableStateOf("") }
    var errorMessage by remember(host) { mutableStateOf<String?>(null) }
    val fieldFocusRequester = remember { FocusRequester() }

    LaunchedEffect(host) {
        runCatching { fieldFocusRequester.requestFocus() }
    }

    val osBadge = when (host.hostOs.trim().lowercase()) {
        "windows", "win" -> "Windows"
        "macos", "mac", "darwin" -> "macOS"
        else -> "电脑"
    }

    Dialog(onDismissRequest = onDismiss) {
        Surface(
            color = palette.card,
            shape = RoundedCornerShape(24.dp),
            border = BorderStroke(1.dp, palette.borderStrong),
            modifier = Modifier
                .fillMaxWidth()
                .widthIn(max = 520.dp)
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 24.dp, vertical = 22.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp)
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(
                        text = "配对 ${host.hostName.ifBlank { "局域网电脑" }}",
                        fontSize = 20.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = palette.inkPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "$osBadge · ${host.lanIp}:${host.port} · 已自动填入局域网地址与安全指纹",
                        fontSize = 12.5.sp,
                        color = palette.inkSecondary,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis
                    )
                }

                Text(
                    text = "请在电脑端 Vela 配对页查看「一次性验证码」并输入下方，或直接粘贴电脑端复制的配对信息。",
                    fontSize = 13.sp,
                    lineHeight = 19.sp,
                    color = palette.inkSecondary
                )

                OutlinedTextField(
                    value = codeInput,
                    onValueChange = {
                        codeInput = it
                        errorMessage = null
                    },
                    singleLine = true,
                    label = { Text("一次性验证码 / 配对信息") },
                    placeholder = { Text("输入电脑端显示的一次性验证码") },
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedTextColor = palette.inkPrimary,
                        unfocusedTextColor = palette.inkPrimary,
                        focusedBorderColor = palette.accentPrimary,
                        unfocusedBorderColor = palette.borderStrong,
                        focusedLabelColor = palette.accentPrimary,
                        unfocusedLabelColor = palette.inkSecondary
                    ),
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .focusRequester(fieldFocusRequester)
                )

                errorMessage?.let { msg ->
                    Text(
                        text = msg,
                        fontSize = 12.5.sp,
                        color = palette.danger
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    OutlinedButton(
                        onClick = {
                            val pasted = onPasteFromClipboard()?.trim().orEmpty()
                            if (pasted.isBlank()) {
                                errorMessage = "剪贴板为空，请手动输入一次性验证码"
                            } else {
                                codeInput = pasted
                                errorMessage = null
                                val parsed = CameraFreePairingBuilder.buildPayload(host, pasted)
                                if (parsed != null && pasted.startsWith("{")) {
                                    onPairAndConnect(parsed)
                                }
                            }
                        },
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, palette.borderStrong),
                        modifier = Modifier
                            .height(48.dp)
                            .velaTvFocusable(
                                shape = RoundedCornerShape(14.dp),
                                accentColor = palette.accentPrimary
                            )
                    ) {
                        Icon(
                            imageVector = VelaIcons.Clipboard,
                            contentDescription = null,
                            tint = palette.inkPrimary,
                            modifier = Modifier.size(16.dp)
                        )
                        Spacer(Modifier.width(6.dp))
                        Text("粘贴", color = palette.inkPrimary, fontSize = 13.5.sp)
                    }

                    OutlinedButton(
                        onClick = onDismiss,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, palette.borderStrong),
                        modifier = Modifier
                            .height(48.dp)
                            .velaTvFocusable(
                                shape = RoundedCornerShape(14.dp),
                                accentColor = palette.accentPrimary
                            )
                    ) {
                        Text("取消", color = palette.inkPrimary, fontSize = 13.5.sp)
                    }

                    Button(
                        onClick = {
                            val payload = CameraFreePairingBuilder.buildPayload(host, codeInput)
                            if (payload != null) {
                                onPairAndConnect(payload)
                            } else {
                                errorMessage = "请输入有效的一次性验证码（不含空格）或完整配对信息"
                            }
                        },
                        colors = ButtonDefaults.buttonColors(containerColor = palette.ctaBg),
                        shape = RoundedCornerShape(14.dp),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                            .velaTvFocusable(
                                shape = RoundedCornerShape(14.dp),
                                accentColor = VelaColors.AccentCyan
                            )
                    ) {
                        Text(
                            text = "配对并连接",
                            color = palette.ctaInk,
                            fontWeight = FontWeight.SemiBold,
                            fontSize = 14.sp
                        )
                    }
                }
            }
        }
    }
}
