package app.vela.android.ui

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
import app.vela.android.video.VideoViewportRect

/**
 * Pure-OLED Remote Lock-Screen Unlock & Live Apple RFB Screen Sharing overlay.
 * - Pre-auth: crisp centered card (adaptive width for Phone / Foldable / Tablet) with pre-filled
 *   Mac username, password field (never persisted to disk), and 1-tap Apple RFB unlock CTA.
 * - Live RFB view: renders live Lock Screen frames (`BitmapOverlay` parity) with direct tap
 *   forwarding, quick password submit, keyboard input toggle, and automatic dismissal the instant
 *   macOS unlocks and resumes the 60fps QUIC virtual display.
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
                        contentDescription = "Mac 锁屏实时画面",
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
                            text = "正在获取 Mac 锁屏画面…",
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
                        text = if (isMacLocked) "正在通过屏幕共享解锁 · 解锁后自动切回副屏" else "Mac 屏幕共享模式",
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
                                text = "填入密码解锁",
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
                                text = "指纹重试解锁",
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
                            text = "键盘",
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
                            text = "回车 ↵",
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
                            text = "返回",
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
                        text = when {
                            isPreLogon -> "$hostName 登录界面"
                            isMacLocked -> "$hostName 已锁屏"
                            else -> "远程解锁 $hostName"
                        },
                        fontSize = 20.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary,
                        textAlign = TextAlign.Center
                    )

                    Text(
                        text = when {
                            !screenSharingAvailable ->
                                "请先在 Mac「系统设置 → 通用 → 共享」中开启「屏幕共享」"
                            isQuicMode ->
                                "输入 Mac 登录密码，通过加密 QUIC 隧道远程解锁后自动切回副屏"
                            else ->
                                "输入 Mac 登录密码，通过系统屏幕共享一键解锁后自动切回副屏"
                        },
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
                                Text("正在验证并解锁…", color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold)
                            } else {
                                Icon(
                                    imageVector = VelaIcons.Lock,
                                    contentDescription = null,
                                    tint = VelaColors.OnAccent,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(8.dp))
                                Text(
                                    text = "指纹 / 面容一键解锁",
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
                                text = "清除已保存密码",
                                color = VelaColors.TextSecondary,
                                fontSize = 12.sp
                            )
                        }
                    }

                    OutlinedTextField(
                        value = username,
                        onValueChange = { username = it },
                        label = { Text("Mac 用户名", fontSize = 13.sp) },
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
                        label = { Text("Mac 登录密码", fontSize = 13.sp) },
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
                                text = "用指纹 / 面容记住解锁密码",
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
                            Text("正在验证并解锁…", color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold)
                        } else {
                            Text(
                                text = if (manualCtaPrimary) "解锁 Mac" else "使用手动密码解锁",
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
                            Text("仅查看锁屏画面", color = VelaColors.TextSecondary, fontSize = 13.sp)
                        }

                        TextButton(onClick = onCloseSession) {
                            Text(
                                text = if (isMacLocked) "断开连接" else "取消",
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
