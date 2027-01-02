package app.vela.android.ui

import app.vela.android.R
import androidx.compose.ui.res.stringResource
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.session.WindowsLockUnlockPolicy
import app.vela.android.video.VideoViewportRect

/**
 * Pure JVM-testable OS-generalized copy for [VelaLockUnlockOverlay] so Windows and generic hosts
 * never display hardcoded `"Mac"` labels, hints, or buttons.
 */
data class LockUnlockOverlayCopy(
    val osDisplayLabel: String,
    val liveImageDescription: String,
    val loadingLiveHint: String,
    val liveStatusLocked: String,
    val liveStatusUnlocked: String,
    val cardTitle: String,
    val cardSubtitle: String,
    val usernameLabel: String,
    val passwordLabel: String,
    val primaryUnlockButtonLabel: String
)

fun resolveLockUnlockOverlayCopy(
    hostOs: String,
    hostName: String,
    isLocked: Boolean,
    isPreLogon: Boolean,
    screenSharingAvailable: Boolean,
    isQuicMode: Boolean
): LockUnlockOverlayCopy {
    val normalized = hostOs.trim().lowercase()
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(normalized)
    val isMac = normalized == "macos" || normalized == "mac"
    val osLabel = when {
        isWindows -> "Windows"
        isMac -> "Mac"
        else -> "电脑"
    }
    val safeName = hostName.trim().ifEmpty { osLabel }
    val title = when {
        isPreLogon -> "$safeName 登录界面"
        isLocked -> "$safeName 已锁屏"
        else -> "远程解锁 $safeName"
    }
    val subtitle = when {
        !screenSharingAvailable && isMac ->
            "请先在 Mac「系统设置 → 通用 → 共享」中开启「屏幕共享」"
        !screenSharingAvailable && isWindows ->
            "请确认 Windows 端 Vela 系统服务已运行，以便通过安全通道远程解锁"
        !screenSharingAvailable ->
            "请确认电脑端已启用远程解锁能力后重试"
        isQuicMode ->
            "输入 $osLabel 登录凭据，通过加密 QUIC 隧道远程解锁后自动恢复工作画面"
        else ->
            "输入 $osLabel 登录凭据，通过远程解锁通道一键解锁后自动恢复工作画面"
    }
    return LockUnlockOverlayCopy(
        osDisplayLabel = osLabel,
        liveImageDescription = "$osLabel 锁屏实时画面",
        loadingLiveHint = "正在获取 $osLabel 锁屏画面…",
        liveStatusLocked = "正在远程解锁 · 解锁后自动切回工作画面",
        liveStatusUnlocked = "$osLabel 远程屏幕共享模式",
        cardTitle = title,
        cardSubtitle = subtitle,
        usernameLabel = if (isWindows) "Windows 用户名" else if (isMac) "Mac 用户名" else "系统用户名",
        passwordLabel = if (isWindows) "Windows 密码 / PIN" else if (isMac) "Mac 登录密码" else "登录密码",
        primaryUnlockButtonLabel = "解锁 $osLabel"
    )
}

fun resolveLockUnlockOverlayCopy(
    context: android.content.Context,
    hostOs: String,
    hostName: String,
    isLocked: Boolean,
    isPreLogon: Boolean,
    screenSharingAvailable: Boolean,
    isQuicMode: Boolean
): LockUnlockOverlayCopy {
    val normalized = hostOs.trim().lowercase()
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(normalized)
    val isMac = normalized == "macos" || normalized == "mac"
    val osLabel = when {
        isWindows -> "Windows"
        isMac -> "Mac"
        else -> context.getString(R.string.lock_os_computer)
    }
    val safeName = hostName.trim().ifEmpty { osLabel }
    val title = when {
        isPreLogon -> context.getString(R.string.lock_title_prelogon_format, safeName)
        isLocked -> context.getString(R.string.lock_title_locked_format, safeName)
        else -> context.getString(R.string.lock_title_remote_unlock_format, safeName)
    }
    val subtitle = when {
        !screenSharingAvailable && isMac ->
            context.getString(R.string.lock_hint_enable_mac_sharing)
        !screenSharingAvailable && isWindows ->
            context.getString(R.string.lock_hint_windows_service)
        !screenSharingAvailable ->
            context.getString(R.string.lock_hint_generic_unlock)
        isQuicMode ->
            context.getString(R.string.lock_hint_quic_os_format, osLabel)
        else ->
            context.getString(R.string.lock_hint_sharing_os_format, osLabel)
    }
    return LockUnlockOverlayCopy(
        osDisplayLabel = osLabel,
        liveImageDescription = context.getString(R.string.lock_cd_live_frame_os_format, osLabel),
        loadingLiveHint = context.getString(R.string.lock_loading_frame_os_format, osLabel),
        liveStatusLocked = context.getString(R.string.lock_banner_mac_unlocking),
        liveStatusUnlocked = context.getString(R.string.lock_banner_sharing_os_format, osLabel),
        cardTitle = title,
        cardSubtitle = subtitle,
        usernameLabel = when {
            isWindows -> context.getString(R.string.lock_windows_username_label)
            isMac -> context.getString(R.string.lock_mac_username_label)
            else -> context.getString(R.string.lock_generic_username_label)
        },
        passwordLabel = when {
            isWindows -> context.getString(R.string.lock_windows_password_label)
            isMac -> context.getString(R.string.lock_mac_password_label)
            else -> context.getString(R.string.lock_generic_password_label)
        },
        primaryUnlockButtonLabel = context.getString(R.string.lock_unlock_os_btn_format, osLabel)
    )
}

/**
 * Pure-OLED Remote Lock-Screen Unlock & Live Screen Sharing overlay adapted by [hostOs].
 */
@Composable
fun VelaLockUnlockOverlay(
    hostName: String,
    isMacLocked: Boolean,
    screenSharingAvailable: Boolean,
    initialUsername: String,
    isConnecting: Boolean,
    isRfbConnected: Boolean,
    rfbError: String,
    rfbFrame: ImageBitmap?,
    biometricAvailable: Boolean = false,
    hasSavedBiometricCredential: Boolean = false,
    isQuicMode: Boolean = false,
    isPreLogon: Boolean = false,
    hostOs: String = "macos",
    onStartUnlock: (username: String, password: String, autoType: Boolean, rememberBiometric: Boolean) -> Unit,
    onBiometricUnlockClick: () -> Unit = {},
    onClearSavedCredential: () -> Unit = {},
    onRetryTypePassword: (password: String) -> Unit,
    onTapLiveScreen: (xNorm: Float, yNorm: Float) -> Unit,
    onOpenKeyboard: () -> Unit,
    onSendEnter: () -> Unit,
    onDisconnectRfb: () -> Unit,
    onCloseSession: () -> Unit
) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val copy = remember(context, hostOs, hostName, isMacLocked, isPreLogon, screenSharingAvailable, isQuicMode) {
        resolveLockUnlockOverlayCopy(
            context = context,
            hostOs = hostOs,
            hostName = hostName,
            isLocked = isMacLocked,
            isPreLogon = isPreLogon,
            screenSharingAvailable = screenSharingAvailable,
            isQuicMode = isQuicMode
        )
    }
    var username by remember(initialUsername) { mutableStateOf(initialUsername) }
    var password by remember { mutableStateOf("") }
    var rememberBiometric by remember(hasSavedBiometricCredential) { mutableStateOf(false) }

    // Clear in-memory password automatically if overlay leaves composition
    DisposableEffect(Unit) {
        onDispose { password = "" }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(VelaColors.OledBlack)
            .imePadding()
    ) {
        if (isRfbConnected) {
            // Live RFB Lock-Screen Canvas (supports direct tapping on macOS user avatars / password box)
            var boxSize by remember { mutableStateOf(IntSize.Zero) }
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .onSizeChanged { boxSize = it }
                    .pointerInput(rfbFrame, boxSize) {
                        detectTapGestures { offset ->
                            val bmp = rfbFrame ?: return@detectTapGestures
                            val rect = VideoViewportRect.computeFitRect(
                                containerW = boxSize.width,
                                containerH = boxSize.height,
                                remoteW = bmp.width,
                                remoteH = bmp.height
                            )
                            if (rect.isValid) {
                                val (nx, ny) = rect.mapTouchToNormalized(offset.x, offset.y)
                                onTapLiveScreen(nx, ny)
                            }
                        }
                    },
                contentAlignment = Alignment.Center
            ) {
                if (rfbFrame != null) {
                    Image(
                        bitmap = rfbFrame,
                        contentDescription = copy.liveImageDescription,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier
                            .fillMaxSize()
                            .clip(RoundedCornerShape(14.dp))
                    )
                } else {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        CircularProgressIndicator(
                            color = VelaColors.AccentBlue,
                            strokeWidth = 2.5.dp,
                            modifier = Modifier.size(28.dp)
                        )
                        Text(
                            text = copy.loadingLiveHint,
                            fontSize = 14.sp,
                            color = VelaColors.TextSecondary
                        )
                    }
                }
            }

            // Compact top status pill
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(20.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp)
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .background(VelaColors.ConnectedGreen, CircleShape)
                    )
                    Text(
                        text = if (isMacLocked) copy.liveStatusLocked else copy.liveStatusUnlocked,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                }
            }

            // Compact floating bottom controls for Lock-Screen interaction
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(26.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 16.dp, start = 14.dp, end = 14.dp)
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    if (password.isNotEmpty()) {
                        Surface(
                            color = VelaColors.AccentBlue,
                            shape = RoundedCornerShape(18.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(18.dp))
                                .clickable { onRetryTypePassword(password) }
                        ) {
                            Text(
                                text = stringResource(R.string.lock_enter_password_btn),
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                            )
                        }
                    } else if (biometricAvailable && hasSavedBiometricCredential) {
                        Surface(
                            color = VelaColors.AccentBlue,
                            shape = RoundedCornerShape(18.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(18.dp))
                                .clickable(onClick = onBiometricUnlockClick)
                        ) {
                            Text(
                                text = stringResource(R.string.lock_biometric_retry_btn),
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                            )
                        }
                    }
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(18.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .clip(RoundedCornerShape(18.dp))
                            .clickable(onClick = onOpenKeyboard)
                    ) {
                        Text(
                            text = stringResource(R.string.lock_keyboard_btn),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)
                        )
                    }
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(18.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .clip(RoundedCornerShape(18.dp))
                            .clickable(onClick = onSendEnter)
                    ) {
                        Text(
                            text = stringResource(R.string.lock_enter_key_btn),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)
                        )
                    }
                    Surface(
                        color = VelaColors.DestructiveRed.copy(alpha = 0.16f),
                        shape = RoundedCornerShape(18.dp),
                        border = BorderStroke(1.dp, VelaColors.DestructiveRed.copy(alpha = 0.4f)),
                        modifier = Modifier
                            .clip(RoundedCornerShape(18.dp))
                            .clickable(onClick = onDisconnectRfb)
                    ) {
                        Text(
                            text = stringResource(R.string.common_back),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.DestructiveRed,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)
                        )
                    }
                }
            }
        } else {
            // Centered OLED Remote Unlock Card (Phone / Foldable / Tablet adaptive)
            Surface(
                color = VelaColors.CardSurface,
                shape = RoundedCornerShape(26.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(horizontal = 20.dp, vertical = 16.dp)
                    .widthIn(max = 420.dp)
                    .fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier
                        .verticalScroll(rememberScrollState())
                        .padding(22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp)
                ) {
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = CircleShape,
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier.size(52.dp)
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(
                                imageVector = VelaIcons.Lock,
                                contentDescription = null,
                                tint = VelaColors.AccentBlue,
                                modifier = Modifier.size(24.dp)
                            )
                        }
                    }

                    Text(
                        text = copy.cardTitle,
                        fontSize = 20.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary,
                        textAlign = TextAlign.Center
                    )

                    Text(
                        text = copy.cardSubtitle,
                        fontSize = 13.sp,
                        lineHeight = 19.sp,
                        color = VelaColors.TextSecondary,
                        textAlign = TextAlign.Center
                    )

                    if (biometricAvailable && hasSavedBiometricCredential) {
                        Button(
                            onClick = onBiometricUnlockClick,
                            enabled = !isConnecting,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = VelaColors.AccentBlue,
                                disabledContainerColor = VelaColors.ElevatedSurface
                            ),
                            shape = RoundedCornerShape(24.dp),
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(50.dp)
                        ) {
                            if (isConnecting) {
                                CircularProgressIndicator(
                                    color = VelaColors.OnAccent,
                                    strokeWidth = 2.dp,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(10.dp))
                                Text(stringResource(R.string.lock_verifying), color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold)
                            } else {
                                Icon(
                                    imageVector = VelaIcons.Lock,
                                    contentDescription = null,
                                    tint = VelaColors.OnAccent,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(8.dp))
                                Text(
                                    text = stringResource(R.string.lock_biometric_one_tap),
                                    color = VelaColors.OnAccent,
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.SemiBold
                                )
                            }
                        }

                        TextButton(
                            onClick = onClearSavedCredential,
                            enabled = !isConnecting,
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp)
                        ) {
                            Text(
                                text = stringResource(R.string.lock_clear_saved_password),
                                color = VelaColors.TextSecondary,
                                fontSize = 12.sp
                            )
                        }
                    }

                    OutlinedTextField(
                        value = username,
                        onValueChange = { username = it },
                        label = { Text(copy.usernameLabel, fontSize = 13.sp) },
                        singleLine = true,
                        enabled = !isConnecting,
                        shape = RoundedCornerShape(14.dp),
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = VelaColors.AccentBlue,
                            unfocusedBorderColor = VelaColors.Hairline,
                            focusedContainerColor = VelaColors.ElevatedSurface,
                            unfocusedContainerColor = VelaColors.ElevatedSurface,
                            focusedTextColor = VelaColors.TextPrimary,
                            unfocusedTextColor = VelaColors.TextPrimary
                        ),
                        modifier = Modifier.fillMaxWidth()
                    )

                    OutlinedTextField(
                        value = password,
                        onValueChange = { password = it },
                        label = { Text(copy.passwordLabel, fontSize = 13.sp) },
                        singleLine = true,
                        enabled = !isConnecting,
                        visualTransformation = PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Password,
                            imeAction = ImeAction.Done
                        ),
                        keyboardActions = KeyboardActions(
                            onDone = {
                                if (username.isNotBlank() && password.isNotEmpty() && !isConnecting) {
                                    onStartUnlock(
                                        username.trim(),
                                        password,
                                        true,
                                        biometricAvailable && !hasSavedBiometricCredential && rememberBiometric
                                    )
                                }
                            }
                        ),
                        shape = RoundedCornerShape(14.dp),
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = VelaColors.AccentBlue,
                            unfocusedBorderColor = VelaColors.Hairline,
                            focusedContainerColor = VelaColors.ElevatedSurface,
                            unfocusedContainerColor = VelaColors.ElevatedSurface,
                            focusedTextColor = VelaColors.TextPrimary,
                            unfocusedTextColor = VelaColors.TextPrimary
                        ),
                        modifier = Modifier.fillMaxWidth()
                    )

                    if (biometricAvailable && !hasSavedBiometricCredential) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .clickable(enabled = !isConnecting) {
                                    rememberBiometric = !rememberBiometric
                                }
                                .padding(vertical = 2.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Checkbox(
                                checked = rememberBiometric,
                                onCheckedChange = { if (!isConnecting) rememberBiometric = it },
                                enabled = !isConnecting,
                                colors = CheckboxDefaults.colors(
                                    checkedColor = VelaColors.AccentCyan,
                                    uncheckedColor = VelaColors.HairlineStrong,
                                    checkmarkColor = VelaColors.OnAccent
                                )
                            )
                            Text(
                                text = stringResource(R.string.lock_remember_biometric),
                                fontSize = 13.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                    }

                    if (rfbError.isNotBlank()) {
                        Text(
                            text = rfbError,
                            fontSize = 12.sp,
                            lineHeight = 17.sp,
                            color = VelaColors.DestructiveRed,
                            textAlign = TextAlign.Center,
                            modifier = Modifier.fillMaxWidth()
                        )
                    }

                    val manualCtaPrimary = !(biometricAvailable && hasSavedBiometricCredential)
                    Button(
                        onClick = {
                            onStartUnlock(
                                username.trim(),
                                password,
                                true,
                                biometricAvailable && !hasSavedBiometricCredential && rememberBiometric
                            )
                        },
                        enabled = !isConnecting && username.isNotBlank() && password.isNotEmpty(),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = if (manualCtaPrimary) VelaColors.AccentBlue else VelaColors.PrimaryPillButton,
                            disabledContainerColor = VelaColors.ElevatedSurface
                        ),
                        shape = RoundedCornerShape(24.dp),
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(50.dp)
                    ) {
                        if (isConnecting && manualCtaPrimary) {
                            CircularProgressIndicator(
                                color = VelaColors.OnAccent,
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(18.dp)
                            )
                            Spacer(Modifier.width(10.dp))
                            Text(stringResource(R.string.lock_verifying), color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold)
                        } else {
                            Text(
                                text = if (manualCtaPrimary) copy.primaryUnlockButtonLabel else stringResource(R.string.lock_manual_password_btn),
                                color = if (manualCtaPrimary) VelaColors.OnAccent else VelaColors.TextPrimary,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        TextButton(
                            onClick = {
                                if (username.isNotBlank() && password.isNotEmpty()) {
                                    onStartUnlock(username.trim(), password, false, false)
                                }
                            },
                            enabled = !isConnecting && username.isNotBlank() && password.isNotEmpty()
                        ) {
                            Text(stringResource(R.string.lock_view_only_btn), color = VelaColors.TextSecondary, fontSize = 13.sp)
                        }

                        TextButton(onClick = onCloseSession) {
                            Text(
                                text = stringResource(if (isMacLocked) R.string.common_disconnect else R.string.common_cancel),
                                color = VelaColors.DestructiveRed,
                                fontSize = 13.sp
                            )
                        }
                    }
                }
            }
        }
    }
}
