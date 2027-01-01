package app.vela.android.ui

import android.content.Context
import android.os.Build
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import app.vela.android.R
import android.os.SystemClock
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import app.vela.android.input.GesturePreset
import app.vela.android.prefs.CustomVirtualDisplayResolution
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VirtualDisplayResolutionMode
import app.vela.android.session.AxInspectSnapshot
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.LockScreenDecision
import app.vela.android.session.LockScreenMode
import app.vela.android.session.PendingIncomingFileOffer
import app.vela.android.session.SessionHostSummary
import app.vela.android.session.SessionOrientationMode
import app.vela.android.session.SessionStreamHealthClassifier
import app.vela.android.session.SessionUiState
import app.vela.android.session.StreamHealthKind
import app.vela.android.session.WindowsLockUnlockPolicy
import app.vela.android.transport.ConnectionPathClassifier
import app.vela.android.transport.UsbTransportMode
import app.vela.android.transport.VelaFileTransferUtils
import kotlinx.coroutines.delay
import java.util.Locale

/**
 * Pure JVM-testable visibility gate ensuring opaque lock overlays never occlude offline, 401,
 * or reconnect-exhausted recovery controls (`重新连接` / `返回扫码`).
 */
internal fun shouldDisplayConnectedLockOverlay(
    isConnected: Boolean,
    authRejected: Boolean,
    reconnectExhausted: Boolean
): Boolean = isConnected && !authRejected && !reconnectExhausted

/**
 * Computes top padding (dp) for the ambient/transient status pill so it never collides
 * with the Windows unlock bar or the top-center virtual gamepad handle.
 */
internal fun resolveSessionTopStatusInsetDp(
    showWindowsUnlockBar: Boolean,
    virtualGamepadVisible: Boolean
): Int = when {
    showWindowsUnlockBar -> 64
    virtualGamepadVisible -> 44
    else -> 10
}

/**
 * Spatial continuity launch overlay: cross-fades blurred cached `last_preview.jpg` into the live
 * `SurfaceView` on session startup so there is never a jarring cold black spinner.
 */
@Composable
fun BoxScope.SessionLaunchContinuityOverlay(
    uiState: SessionUiState,
    launchPreviewBitmap: ImageBitmap?,
    isMacLocked: Boolean,
    macScreenSharingAvailable: Boolean,
    showRfbUnlockUi: Boolean,
    lockDecisionOverride: LockScreenDecision? = null
) {
    val allowLockOverlay = shouldDisplayConnectedLockOverlay(
        isConnected = uiState.isConnected,
        authRejected = uiState.authRejected,
        reconnectExhausted = uiState.reconnectExhausted
    )
    val lockDecision = lockDecisionOverride ?: WindowsLockUnlockPolicy.resolve(
        hostOs = uiState.hostOs,
        locked = isMacLocked && allowLockOverlay,
        screenSharingAvailable = macScreenSharingAvailable
    )
    val effectiveRfbUnlockUi = showRfbUnlockUi && allowLockOverlay
    val hideForUnifiedLock = allowLockOverlay && (
        lockDecision.showAccessDeniedCard ||
            lockDecision.mode == LockScreenMode.MAC_QUIC_UNLOCK ||
            lockDecision.showTransitioningPill
        )
    val visible = !uiState.hasFirstFrame &&
        !uiState.isSessionHandoffReconnecting &&
        !effectiveRfbUnlockUi &&
        !lockDecision.showWindowsUserModeCard &&
        !hideForUnifiedLock &&
        !uiState.reconnectExhausted

    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(180)),
        exit = fadeOut(tween(260)),
        modifier = Modifier.fillMaxSize()
    ) {
        Box(
            modifier = Modifier.fillMaxSize(),
            contentAlignment = Alignment.Center
        ) {
            if (launchPreviewBitmap != null) {
                val blurModifier = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    Modifier.blur(18.dp)
                } else {
                    Modifier
                }
                Image(
                    bitmap = launchPreviewBitmap,
                    contentDescription = null,
                    contentScale = ContentScale.Fit,
                    alpha = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) 0.42f else 0.24f,
                    modifier = Modifier
                        .fillMaxSize()
                        .then(blurModifier)
                )
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(Color(0x88000000))
                )
            }

            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(14.dp),
                modifier = Modifier.padding(horizontal = 32.dp)
            ) {
                VelaBrandMark(size = 48.dp)
                CircularProgressIndicator(
                    color = VelaColors.AccentCyan,
                    strokeWidth = 2.5.dp,
                    modifier = Modifier.size(22.dp)
                )
                Text(
                    text = if (!uiState.isConnected) stringResource(R.string.overlay_connecting_format, uiState.hostName) else stringResource(R.string.overlay_preparing_virtual),
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary
                )
            }
        }
    }
}

/**
 * Top status overlays: ambient link/sharpness badge, transient status/toast/reconnect pill,
 * Focus-Borrow notice, opt-in Glass-to-Glass Telemetry HUD, and AX Semantic Inspect card.
 */
@Composable
fun BoxScope.SessionStatusAndNoticesOverlay(
    uiState: SessionUiState,
    targetRefreshHz: Int = 60,
    isMacLocked: Boolean,
    macScreenSharingAvailable: Boolean,
    showRfbUnlockUi: Boolean,
    hasRfbCandidates: Boolean,
    lockDecisionOverride: LockScreenDecision? = null,
    hostSupportsDesktopStateV2: Boolean = false,
    onRetryManualReconnect: () -> Unit,
    onRequestKeyframe: () -> Unit = {},
    onReturnToHome: () -> Unit = {},
    onOpenManualRfbUnlock: () -> Unit,
    onConfirmFocusBorrow: (xNorm: Float, yNorm: Float) -> Unit,
    onDismissFocusBorrow: () -> Unit,
    onCopyAxText: (String) -> Unit,
    onDismissAxInspect: () -> Unit,
    onStopClientMic: () -> Unit = {}
) {
    val allowLockOverlay = shouldDisplayConnectedLockOverlay(
        isConnected = uiState.isConnected,
        authRejected = uiState.authRejected,
        reconnectExhausted = uiState.reconnectExhausted
    )
    val lockDecision = lockDecisionOverride ?: WindowsLockUnlockPolicy.resolve(
        hostOs = uiState.hostOs,
        locked = isMacLocked && allowLockOverlay,
        screenSharingAvailable = macScreenSharingAvailable
    )
    val effectiveRfbUnlockUi = showRfbUnlockUi && allowLockOverlay
    val topInset = resolveSessionTopStatusInsetDp(
        showWindowsUnlockBar = allowLockOverlay && (
            lockDecision.showUnlockBar ||
                lockDecision.showSecurePromptPill ||
                lockDecision.showTransitioningPill
            ),
        virtualGamepadVisible = uiState.virtualGamepadVisible
    ).dp
    val bannerText = when {
        !uiState.isConnected -> uiState.statusText
        uiState.transientToast != null -> uiState.transientToast
        uiState.fileTransferBanner != null -> uiState.fileTransferBanner
        else -> null
    }

    SessionAmbientBadgePill(
        visible = bannerText == null && uiState.isConnected && uiState.ambientBadgeText != null && !effectiveRfbUnlockUi,
        text = uiState.ambientBadgeText.orEmpty(),
        topPadding = topInset
    )

    // Transient Status Pill: ONLY shown while connecting, on error, or briefly on mode/orientation switches.
    AnimatedVisibility(
        visible = bannerText != null,
        enter = fadeIn(),
        exit = fadeOut(),
        modifier = Modifier
            .align(Alignment.TopCenter)
            .padding(top = topInset, start = 12.dp, end = 12.dp)
    ) {
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(20.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(
                            if (uiState.isConnected) VelaColors.ConnectedGreen
                            else if (uiState.reconnectExhausted || uiState.lastError.isNotEmpty()) VelaColors.DestructiveRed
                            else VelaColors.AccentCyan,
                            CircleShape
                        )
                )
                Text(
                    text = bannerText.orEmpty(),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary,
                    maxLines = 2,
                    modifier = Modifier.weight(1f, fill = false)
                )
                if (!uiState.isConnected && uiState.reconnectExhausted) {
                    if (uiState.authRejected) {
                        Surface(
                            color = VelaColors.AccentCyan,
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(12.dp))
                                .clickable(onClick = onReturnToHome)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_back_to_scan),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                            )
                        }
                    } else {
                        Surface(
                            color = VelaColors.AccentCyan,
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(12.dp))
                                .clickable(onClick = onRetryManualReconnect)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_reconnect),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                            )
                        }
                    }
                    if (WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock(
                            hostOs = uiState.hostOs,
                            hasRfbCandidates = hasRfbCandidates,
                            hostSupportsDesktopStateV2 = hostSupportsDesktopStateV2
                        )
                    ) {
                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(12.dp),
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                            modifier = Modifier
                                .clip(RoundedCornerShape(12.dp))
                                .clickable(onClick = onOpenManualRfbUnlock)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_screen_sharing_unlock),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                            )
                        }
                    }
                }
            }
        }
    }

    // Subtle live ambient virtual-mic indicator (only visible when opt-in 0x08 mic streaming is active outside Mobile Live)
    AnimatedVisibility(
        visible = uiState.micStreamingEnabled && uiState.isConnected && !effectiveRfbUnlockUi,
        enter = fadeIn(tween(180)),
        exit = fadeOut(tween(220)),
        modifier = Modifier
            .align(Alignment.TopStart)
            .padding(top = topInset, start = 12.dp)
    ) {
        Surface(
            color = VelaColors.GlassPill,
            shape = RoundedCornerShape(14.dp),
            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
            modifier = Modifier
                .clip(RoundedCornerShape(14.dp))
                .clickable(onClick = onStopClientMic)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .background(VelaColors.DestructiveRed, CircleShape)
                )
                Icon(
                    imageVector = VelaIcons.Waveform,
                    contentDescription = stringResource(R.string.overlay_cd_mic_active),
                    tint = VelaColors.AccentCyan,
                    modifier = Modifier.size(13.dp)
                )
                Text(
                    text = stringResource(R.string.overlay_mic_badge),
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary
                )
            }
        }
    }

    // Opt-in Glass-to-Glass Telemetry HUD (hidden with zero 1Hz HUD recomposition when off)
    SessionTelemetryHudOverlay(
        visible = uiState.telemetryHudEnabled && uiState.isConnected && !effectiveRfbUnlockUi,
        uiState = uiState,
        targetRefreshHz = targetRefreshHz,
        topPadding = topInset,
        onRequestKeyframe = onRequestKeyframe,
        onRetryReconnect = onRetryManualReconnect
    )

    // Focus-Borrow Notice (when Mac physical HID is active <1.5s)
    uiState.focusNotice?.let { notice ->
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(18.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
            modifier = Modifier
                .align(Alignment.TopCenter)
                .padding(top = 48.dp, start = 16.dp, end = 16.dp)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Text(notice.reason, fontSize = 13.sp, color = VelaColors.TextPrimary, modifier = Modifier.weight(1f))
                if (notice.xNorm >= 0f && notice.yNorm >= 0f) {
                    TextButton(onClick = { onConfirmFocusBorrow(notice.xNorm, notice.yNorm) }) {
                        Text(stringResource(R.string.overlay_borrow_focus), color = VelaColors.AccentCyan)
                    }
                }
                TextButton(onClick = onDismissFocusBorrow) {
                    Text(if (notice.xNorm >= 0f) stringResource(R.string.common_cancel) else stringResource(R.string.overlay_got_it), color = VelaColors.TextSecondary)
                }
            }
        }
    }

    // AX Semantic Inspect floating card (closes AxInspectResponse protocol loop)
    uiState.axInspectSnapshot?.let { snapshot ->
        SessionAxInspectCard(
            snapshot = snapshot,
            onCopyText = onCopyAxText,
            onDismiss = onDismissAxInspect
        )
    }
}

/**
 * Opt-in Glass-to-Glass Telemetry HUD displaying live RTT / p95 / FPS / bitrate / transport path.
 */
@Composable
fun BoxScope.SessionTelemetryHudOverlay(
    visible: Boolean,
    uiState: SessionUiState,
    targetRefreshHz: Int = 60,
    topPadding: Dp,
    onRequestKeyframe: () -> Unit = {},
    onRetryReconnect: () -> Unit = {}
) {
    val pathKind = remember(uiState.connectedAddr) {
        ConnectionPathClassifier.classify(uiState.connectedAddr)
    }
    var healthNowMs by remember { mutableLongStateOf(SystemClock.uptimeMillis()) }
    LaunchedEffect(visible) {
        while (visible) {
            healthNowMs = SystemClock.uptimeMillis()
            delay(1_000L)
        }
    }
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(180)),
        exit = fadeOut(tween(220)),
        modifier = Modifier
            .align(Alignment.TopEnd)
            .padding(top = topPadding, end = 12.dp)
    ) {
        val t = uiState.telemetry
        val rttLabel = if (t.sampleCount > 0 && t.rttMs > 0f) {
            String.format(Locale.US, "%.1fms", t.rttMs)
        } else {
            "--ms"
        }
        val p95Label = if (t.sampleCount > 0 && t.p95RttMs > 0f) {
            String.format(Locale.US, "p95 %.1f", t.p95RttMs)
        } else {
            null
        }
        val actualFps = if (uiState.hasReceivedFpsSample) uiState.liveFps else t.effectiveFps
        val evalNowMs = maxOf(healthNowMs, uiState.lastPongAtMs, uiState.lastRemoteInputAtMs)
        val staticIdle = SessionStreamHealthClassifier.computeStaticIdleSignal(
            isConnected = uiState.isConnected,
            hasFirstFrame = uiState.hasFirstFrame,
            waitingForFrameRecovery = uiState.waitingForFrameRecovery,
            thermalThrottled = t.thermalThrottled || uiState.thermalThrottled,
            actualFps = actualFps,
            rttMs = t.rttMs,
            lastPongAtMs = uiState.lastPongAtMs,
            lastRemoteInputAtMs = uiState.lastRemoteInputAtMs,
            nowMs = evalNowMs
        )
        val health = SessionStreamHealthClassifier.classify(
            isConnected = uiState.isConnected,
            hasFirstFrame = uiState.hasFirstFrame,
            waitingForFrameRecovery = uiState.waitingForFrameRecovery,
            actualFps = actualFps,
            targetRefreshHz = targetRefreshHz,
            stillActive = t.stillActive || uiState.liveStillActive,
            staticIdleSignal = staticIdle,
            thermalThrottled = t.thermalThrottled || uiState.thermalThrottled,
            hasReceivedFpsSample = uiState.hasReceivedFpsSample,
            disconnectedStatusText = uiState.statusText
        )
        val pathDotColor = when {
            health.kind == StreamHealthKind.STALLED -> VelaColors.DestructiveRed
            health.kind == StreamHealthKind.LOW_FPS -> VelaColors.WarningAmber
            pathKind.isDirect -> VelaColors.ConnectedGreen
            else -> VelaColors.WarningAmber
        }

        Column(
            horizontalAlignment = Alignment.End,
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Surface(
                color = VelaColors.GlassPill,
                shape = RoundedCornerShape(14.dp),
                border = BorderStroke(
                    0.75.dp,
                    if (health.needsRecoveryAction) VelaColors.WarningAmber.copy(alpha = 0.55f) else VelaColors.HairlineStrong
                )
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .background(pathDotColor, CircleShape)
                    )
                    val thermalSuffix = stringResource(R.string.overlay_thermal_suffix)
                    Text(
                        text = buildString {
                            append(pathKind.label)
                            append(" · ")
                            append(rttLabel)
                            if (p95Label != null) {
                                append(" (")
                                append(p95Label)
                                append(")")
                            }
                            append(" · ")
                            append(health.hudFpsLabel)
                            if (t.bitrateKbps > 0) {
                                append(" · ")
                                append(t.formattedBitrate)
                            }
                            if (t.thermalThrottled && health.kind != StreamHealthKind.LOW_FPS) {
                                append(thermalSuffix)
                            }
                        },
                        fontSize = 10.5.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }

            if (health.needsRecoveryAction) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Box(
                        modifier = Modifier
                            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                            .clickable(onClick = onRequestKeyframe),
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            color = VelaColors.GlassPillHigh,
                            shape = RoundedCornerShape(12.dp),
                            border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.50f))
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_refresh_frame),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.AccentCyan,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                            )
                        }
                    }
                    Box(
                        modifier = Modifier
                            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                            .clickable(onClick = onRetryReconnect),
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            color = VelaColors.GlassPillHigh,
                            shape = RoundedCornerShape(12.dp),
                            border = BorderStroke(0.75.dp, VelaColors.HairlineStrong)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_reconnect_short),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun BoxScope.SessionAxInspectCard(
    snapshot: AxInspectSnapshot,
    onCopyText: (String) -> Unit,
    onDismiss: () -> Unit
) {
    val copyableText = remember(snapshot) {
        snapshot.text.ifBlank { snapshot.title }
    }
    Surface(
        color = VelaColors.GlassPillHigh,
        shape = RoundedCornerShape(18.dp),
        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.4f)),
        modifier = Modifier
            .align(Alignment.TopCenter)
            .padding(top = 56.dp, start = 16.dp, end = 16.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                if (snapshot.role.isNotBlank()) {
                    Surface(
                        color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                    ) {
                        Text(
                            text = snapshot.role,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.AccentCyan,
                            modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.dp)
                        )
                    }
                }
                Text(
                    text = snapshot.title.ifBlank { stringResource(R.string.overlay_ax_default_title) },
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f)
                )
                TextButton(
                    onClick = onDismiss,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp)
                ) {
                    Text(stringResource(R.string.common_close), fontSize = 12.sp, color = VelaColors.TextSecondary)
                }
            }
            if (snapshot.text.isNotBlank()) {
                Text(
                    text = snapshot.text,
                    fontSize = 12.5.sp,
                    color = VelaColors.TextSecondary,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 120.dp)
                        .verticalScroll(rememberScrollState())
                )
            }
            if (snapshot.actions.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    snapshot.actions.forEach { action ->
                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(0.75.dp, VelaColors.Hairline)
                        ) {
                            Text(
                                text = action,
                                fontSize = 11.sp,
                                color = VelaColors.TextSecondary,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                            )
                        }
                    }
                }
            }
            if (copyableText.isNotBlank()) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End
                ) {
                    Button(
                        onClick = { onCopyText(copyableText) },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                        shape = RoundedCornerShape(12.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
                        modifier = Modifier.height(32.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.overlay_ax_copy),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.OnAccent
                        )
                    }
                }
            }
        }
    }
}

/**
 * Incoming FileOffer confirmation bar enforcing user consent and 512 MiB quota.
 */
@Composable
fun BoxScope.SessionIncomingFileOfferOverlay(
    hostName: String,
    offer: PendingIncomingFileOffer?,
    onReject: (PendingIncomingFileOffer) -> Unit,
    onAcceptAndAutoAcceptSession: (PendingIncomingFileOffer) -> Unit,
    onAccept: (PendingIncomingFileOffer) -> Unit
) {
    if (offer == null) return
    val sizeLabel = if (offer.sizeBytes > 0L) {
        VelaFileTransferUtils.formatByteSize(offer.sizeBytes)
    } else {
        stringResource(R.string.overlay_file_unknown_size)
    }
    Surface(
        color = VelaColors.GlassPillHigh,
        shape = RoundedCornerShape(20.dp),
        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
        modifier = Modifier
            .align(Alignment.TopCenter)
            .padding(top = 52.dp, start = 16.dp, end = 16.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Icon(
                    imageVector = VelaIcons.UploadFile,
                    contentDescription = null,
                    tint = VelaColors.AccentCyan,
                    modifier = Modifier.size(18.dp)
                )
                Column(Modifier.weight(1f)) {
                    Text(
                        text = stringResource(R.string.overlay_file_incoming_format, hostName),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.TextPrimary
                    )
                    Text(
                        text = "${offer.filename} · $sizeLabel",
                        fontSize = 12.sp,
                        color = VelaColors.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                OutlinedButton(
                    onClick = { onReject(offer) },
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    shape = RoundedCornerShape(14.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                    modifier = Modifier.height(34.dp)
                ) {
                    Text(stringResource(R.string.overlay_file_reject), fontSize = 12.sp, color = VelaColors.TextSecondary)
                }
                TextButton(
                    onClick = { onAcceptAndAutoAcceptSession(offer) },
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp)
                ) {
                    Text(stringResource(R.string.overlay_file_auto_accept), fontSize = 12.sp, color = VelaColors.TextSecondary)
                }
                Spacer(Modifier.weight(1f))
                Button(
                    onClick = { onAccept(offer) },
                    colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                    shape = RoundedCornerShape(14.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                    modifier = Modifier.height(34.dp)
                ) {
                    Text(stringResource(R.string.overlay_file_accept), fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.OnAccent)
                }
            }
        }
    }
}

/**
 * Isolated IME composing preview pill & terminal-safe Voice Preview Capsule (never auto-Enter).
 */
@Composable
fun BoxScope.SessionImeAndVoiceOverlay(
    composingPreview: String,
    voiceCapsuleText: String?,
    imeVisible: Boolean,
    onVoiceTextChange: (String) -> Unit,
    onCommitVoiceOnly: (String) -> Unit,
    onCommitVoiceAndEnter: (String) -> Unit,
    onCancelVoice: () -> Unit
) {
    // 120Hz Local IME Composing Preview Pill (isolated from VideoSurfaceSlot!)
    if (composingPreview.isNotEmpty()) {
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(14.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .imePadding()
                .padding(bottom = 10.dp)
        ) {
            Text(
                text = composingPreview,
                color = VelaColors.ComposingAccent,
                fontSize = 15.sp,
                fontWeight = FontWeight.Medium,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 7.dp)
            )
        }
    }

    // Voice Preview Capsule (terminal-safe: explicit [仅填入] vs [填入并回车 ↵])
    voiceCapsuleText?.let { vText ->
        Surface(
            color = VelaColors.GlassPillHigh,
            shape = RoundedCornerShape(22.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .imePadding()
                .padding(bottom = if (imeVisible) 12.dp else 80.dp, start = 14.dp, end = 14.dp)
                .fillMaxWidth()
        ) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = vText,
                    onValueChange = onVoiceTextChange,
                    label = { Text(stringResource(R.string.overlay_voice_preview_label), fontSize = 12.sp) },
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = VelaColors.AccentCyan,
                        unfocusedBorderColor = VelaColors.Hairline,
                        focusedContainerColor = VelaColors.CardSurface,
                        unfocusedContainerColor = VelaColors.CardSurface
                    ),
                    modifier = Modifier.fillMaxWidth()
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = { onCommitVoiceOnly(vText) },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                        shape = RoundedCornerShape(18.dp)
                    ) { Text(stringResource(R.string.overlay_voice_insert_only), color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold) }
                    OutlinedButton(
                        onClick = { onCommitVoiceAndEnter(vText) },
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        shape = RoundedCornerShape(18.dp)
                    ) { Text(stringResource(R.string.overlay_voice_insert_enter), color = VelaColors.TextPrimary) }
                    Spacer(Modifier.weight(1f))
                    TextButton(onClick = onCancelVoice) {
                        Text(stringResource(R.string.common_cancel), color = VelaColors.TextSecondary)
                    }
                }
            }
        }
    }
}

/**
 * Pure progressive-disclosure helpers for [SessionMoreSheetContent].
 */
internal fun shouldShowMultiHostSwitcherCard(hosts: List<SessionHostSummary>): Boolean =
    hosts.size > 1

internal fun shouldShowDisplayPlacementInMoreSheet(uiState: SessionUiState): Boolean =
    !uiState.hostSupportsDisplaySwitch || uiState.activeDisplayId.isBlank() || uiState.activeDisplayId == "virtual"

internal fun formatMoreSheetAdvancedSummary(
    uiState: SessionUiState,
    maxPanelRefreshHz: Int
): String {
    val hzLabel = if (uiState.preferredRefreshHz == 60) "60Hz" else "自动 ${maxPanelRefreshHz}Hz"
    val colorLabel = when (uiState.videoColorMode) {
        "10bit_420" -> "10-bit"
        "444" -> "4:4:4"
        "8bit_420" -> "8-bit"
        else -> "自动画质"
    }
    val resolutionBadge = when (uiState.virtualDisplayResolutionMode) {
        VirtualDisplayResolutionMode.AUTO -> null
        VirtualDisplayResolutionMode.CUSTOM -> {
            val norm = uiState.customVirtualDisplayResolution.normalized()
            "${norm.width}×${norm.height}"
        }
        else -> uiState.virtualDisplayResolutionMode.shortBadge
    }
    return buildList {
        add(hzLabel)
        add(colorLabel)
        if (resolutionBadge != null) add(resolutionBadge)
        if (uiState.relativeMouseForced) add("相对鼠标 (FPS)")
        if (uiState.telemetryHudEnabled) add("遥测开")
        if (!uiState.clientCursorEnabled) add("主机光标")
    }.joinToString(" · ")
}

internal fun formatMoreSheetAdvancedSummary(
    context: Context,
    uiState: SessionUiState,
    maxPanelRefreshHz: Int
): String {
    val hzLabel = if (uiState.preferredRefreshHz == 60) "60Hz" else context.getString(R.string.overlay_adv_auto_hz_format, maxPanelRefreshHz)
    val colorLabel = when (uiState.videoColorMode) {
        "10bit_420" -> "10-bit"
        "444" -> "4:4:4"
        "8bit_420" -> "8-bit"
        else -> context.getString(R.string.overlay_adv_auto_quality)
    }
    return buildList {
        add(hzLabel)
        add(colorLabel)
        if (uiState.relativeMouseForced) add(context.getString(R.string.overlay_adv_relative_mouse))
        if (uiState.telemetryHudEnabled) add(context.getString(R.string.overlay_adv_telemetry_on))
        if (!uiState.clientCursorEnabled) add(context.getString(R.string.overlay_adv_host_cursor))
    }.joinToString(" · ")
}

/**
 * Clean, zero-scroll-by-default More Sheet with progressive disclosure:
 * - Primary layer: compact connection status header, multi-host switcher (when >1 host),
 *   display target pills, 1-row Control Center quick-action tiles, and disconnect action.
 * - Collapsible "高级设置" accordion (collapsed by default with live summary): refresh rate,
 *   video color mode, virtual display placement (only in virtual mode), client cursor,
 *   Ctrl↔⌘ swap, telemetry HUD, and macOS AX focus inspector.
 */
@Composable
fun SessionMoreSheetContent(
    uiState: SessionUiState,
    windowsList: List<MacWindowItem>,
    maxPanelRefreshHz: Int,
    onRequestKeyframe: () -> Unit = {},
    onRetryReconnect: () -> Unit = {},
    onSelectUsbTransportMode: (UsbTransportMode) -> Unit = {},
    onOpenQuickSwitcher: () -> Unit = {},
    onToggleVoice: () -> Unit = {},
    onOpenWindowsOverview: () -> Unit = {},
    onToggleShortcutStrip: () -> Unit = {},
    onSwitchHost: (hostId: String) -> Unit = {},
    onSelectHostDisplay: (hostId: String, displayId: String) -> Unit = { _, _ -> },
    onDisconnectHost: (hostId: String) -> Unit = {},
    onConnectOtherHost: () -> Unit = {},
    onSelectDisplayTarget: (targetId: String) -> Unit = {},
    onToggleRemoteAudio: () -> Unit,
    onToggleClientMic: (Boolean) -> Unit = {},
    onSelectRefreshHz: (Int) -> Unit,
    onSelectDisplayPlacement: (String) -> Unit,
    onSelectVideoColorMode: (String) -> Unit,
    onSelectVirtualDisplayResolutionMode: (VirtualDisplayResolutionMode) -> Unit = {},
    onApplyCustomVirtualDisplayResolution: (CustomVirtualDisplayResolution) -> Unit = {},
    onToggleClientCursor: (Boolean) -> Unit,
    onToggleRelativeMouseForced: (Boolean) -> Unit = {},
    onToggleSwapCtrlCmd: (Boolean) -> Unit,
    onToggleTelemetryHud: (Boolean) -> Unit,
    onInspectAxCenter: () -> Unit,
    onSendFileToHost: () -> Unit,
    onRotateOrientation: () -> Unit = {},
    onToggleOrientationLock: () -> Unit,
    onReturnAllWindows: () -> Unit,
    onOpenGestureSettings: () -> Unit = {},
    onOpenGamepadSettings: () -> Unit = {},
    onToggleVirtualGamepad: (Boolean) -> Unit = {},
    onFixKeepaliveHealth: () -> Unit = {},
    onDisconnect: () -> Unit
) {
    val hasPulledWindows = windowsList.any { it.onVirtual }
    val showMultiHostCard = shouldShowMultiHostSwitcherCard(uiState.connectedHosts)
    val showDisplayPlacement = shouldShowDisplayPlacementInMoreSheet(uiState)
    val hasSwitcherTargets = buildQuickSwitcherItems(uiState).size > 1
    val isNarrowScreen = LocalConfiguration.current.screenWidthDp < 380
    val resolvedTargetHz = VelaAppPrefs.resolveTargetRefreshHz(uiState.preferredRefreshHz, maxPanelRefreshHz).let {
        if (uiState.thermalThrottled) minOf(it, 60) else it
    }
    val pathKind = remember(uiState.connectedAddr) { ConnectionPathClassifier.classify(uiState.connectedAddr) }
    var healthNowMs by remember { mutableLongStateOf(SystemClock.uptimeMillis()) }
    LaunchedEffect(Unit) {
        while (true) {
            healthNowMs = SystemClock.uptimeMillis()
            delay(1_000L)
        }
    }
    val evalNowMs = maxOf(healthNowMs, uiState.lastPongAtMs, uiState.lastRemoteInputAtMs)
    val staticIdle = SessionStreamHealthClassifier.computeStaticIdleSignal(
        isConnected = uiState.isConnected,
        hasFirstFrame = uiState.hasFirstFrame,
        waitingForFrameRecovery = uiState.waitingForFrameRecovery,
        thermalThrottled = uiState.thermalThrottled,
        actualFps = uiState.liveFps,
        rttMs = uiState.telemetry.rttMs,
        lastPongAtMs = uiState.lastPongAtMs,
        lastRemoteInputAtMs = uiState.lastRemoteInputAtMs,
        nowMs = evalNowMs
    )
    val streamHealth = SessionStreamHealthClassifier.classify(
        isConnected = uiState.isConnected,
        hasFirstFrame = uiState.hasFirstFrame,
        waitingForFrameRecovery = uiState.waitingForFrameRecovery,
        actualFps = uiState.liveFps,
        targetRefreshHz = resolvedTargetHz,
        stillActive = uiState.liveStillActive,
        staticIdleSignal = staticIdle,
        thermalThrottled = uiState.thermalThrottled,
        hasReceivedFpsSample = uiState.hasReceivedFpsSample,
        disconnectedStatusText = uiState.statusText
    )
    val primaryStatusLine = streamHealth.moreStatusLine
    val statusDotColor = when {
        !uiState.isConnected -> VelaColors.DestructiveRed
        streamHealth.kind == StreamHealthKind.STALLED -> VelaColors.DestructiveRed
        streamHealth.kind == StreamHealthKind.LOW_FPS -> VelaColors.WarningAmber
        else -> VelaColors.ConnectedGreen
    }
    var advancedExpanded by remember { mutableStateOf(false) }
    val chevronRotation by animateFloatAsState(
        targetValue = if (advancedExpanded) 180f else 0f,
        animationSpec = tween(durationMillis = 180),
        label = "moreAdvancedChevron"
    )
    val context = LocalContext.current
    val advancedSummary = remember(
        context,
        uiState.preferredRefreshHz,
        uiState.videoColorMode,
        uiState.virtualDisplayResolutionMode,
        uiState.customVirtualDisplayResolution,
        uiState.relativeMouseForced,
        uiState.telemetryHudEnabled,
        uiState.clientCursorEnabled,
        maxPanelRefreshHz
    ) {
        formatMoreSheetAdvancedSummary(context, uiState, maxPanelRefreshHz)
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 22.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        // 1. Compact connection status card (+ honest low-FPS recovery actions & 1-tap switcher trigger)
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                1.dp,
                if (streamHealth.needsRecoveryAction) VelaColors.WarningAmber.copy(alpha = 0.45f) else VelaColors.Hairline
            ),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 11.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(8.5.dp)
                            .background(statusDotColor, CircleShape)
                    )
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Text(
                                text = primaryStatusLine,
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false)
                            )
                            if (uiState.isConnected) {
                                val badgeColor = if (pathKind.isDirect) VelaColors.ConnectedGreen else VelaColors.WarningAmber
                                Surface(
                                    color = badgeColor.copy(alpha = 0.14f),
                                    shape = RoundedCornerShape(8.dp),
                                    border = BorderStroke(0.75.dp, badgeColor.copy(alpha = 0.36f))
                                ) {
                                    Text(
                                        text = pathKind.label,
                                        fontSize = 10.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = badgeColor,
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                    )
                                }
                            }
                        }
                        Text(
                            text = "${uiState.hostName} · ${if (uiState.isPortrait) stringResource(R.string.quick_switcher_portrait) else stringResource(R.string.quick_switcher_landscape)}",
                            fontSize = 12.sp,
                            color = VelaColors.TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                    if (hasSwitcherTargets) {
                        Surface(
                            color = VelaColors.AccentCyan.copy(alpha = 0.15f),
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.42f)),
                            modifier = Modifier
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(onClick = onOpenQuickSwitcher)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_more_switch_display),
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.AccentCyan,
                                modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp)
                            )
                        }
                    } else if (!showMultiHostCard) {
                        Surface(
                            color = VelaColors.AccentCyan.copy(alpha = 0.15f),
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.42f)),
                            modifier = Modifier
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(onClick = onConnectOtherHost)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_more_multi_host),
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.AccentCyan,
                                modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp)
                            )
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    UsbTransportMode.entries.forEach { mode ->
                        val selected = uiState.usbTransportMode == mode
                        Surface(
                            color = if (selected) {
                                VelaColors.AccentCyan.copy(alpha = 0.22f)
                            } else {
                                VelaColors.OledBlack.copy(alpha = 0.45f)
                            },
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(
                                1.dp,
                                if (selected) VelaColors.AccentCyan.copy(alpha = 0.65f) else VelaColors.Hairline
                            ),
                            modifier = Modifier
                                .weight(1f)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable { onSelectUsbTransportMode(mode) }
                        ) {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 6.dp, vertical = 7.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = mode.shortLabel,
                                    fontSize = 11.5.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    color = if (selected) VelaColors.TextPrimary else VelaColors.TextSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }
                    }
                }

                if (streamHealth.needsRecoveryAction) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text(
                            text = streamHealth.recoveryHint ?: stringResource(R.string.overlay_more_fps_abnormal),
                            fontSize = 11.5.sp,
                            color = VelaColors.WarningAmber,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f)
                        )
                        Box(
                            modifier = Modifier
                                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                                .clickable(onClick = onRequestKeyframe),
                            contentAlignment = Alignment.Center
                        ) {
                            Surface(
                                color = VelaColors.AccentCyan.copy(alpha = 0.18f),
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_refresh_frame),
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.AccentCyan,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                        }
                        Box(
                            modifier = Modifier
                                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                                .clickable(onClick = onRetryReconnect),
                            contentAlignment = Alignment.Center
                        ) {
                            Surface(
                                color = VelaColors.ElevatedSurface,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong)
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_reconnect_short),
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                        }
                    }
                }
            }
        }

        // 2. Multi-host switcher (shown only when >1 saved/connected hosts exist)
        if (showMultiHostCard) {
            SessionMultiHostSwitcherCard(
                hosts = uiState.connectedHosts,
                onSelectHost = onSwitchHost,
                onSelectHostDisplay = onSelectHostDisplay,
                onDisconnectHost = onDisconnectHost,
                onConnectOtherHost = onConnectOtherHost
            )
        }

        // 3. Display target switcher (Virtual / Physical Primary / Secondary)
        if (uiState.hostSupportsDisplaySwitch && uiState.hostDisplays.isNotEmpty()) {
            Surface(
                color = VelaColors.CardSurface,
                shape = RoundedCornerShape(16.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 11.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    SessionMoreOptionPillRow(
                        label = stringResource(R.string.overlay_more_display_target),
                        options = uiState.hostDisplays.map { it.id to it.displayLabel },
                        selectedKey = uiState.activeDisplayId,
                        onSelect = onSelectDisplayTarget
                    )
                    if (!uiState.hostVirtualDisplaySupported && uiState.hostDisplays.none { it.isVirtual }) {
                        Text(
                            text = stringResource(R.string.overlay_more_virtual_unavailable),
                            color = VelaColors.TextTertiary,
                            fontSize = 11.sp
                        )
                    }
                }
            }
        }

        // 4. Control-Center Quick Action Tiles (high-frequency daily controls in 1 crisp 4-tile row)
        val isManualRotation = uiState.orientationMode == SessionOrientationMode.FORCE_PORTRAIT ||
            uiState.orientationMode == SessionOrientationMode.FORCE_LANDSCAPE
        val orientationLockLabel = when (uiState.orientationMode) {
            SessionOrientationMode.AUTO -> stringResource(R.string.overlay_more_lock_orientation)
            SessionOrientationMode.LOCKED -> stringResource(R.string.overlay_more_orientation_locked)
            SessionOrientationMode.FORCE_PORTRAIT,
            SessionOrientationMode.FORCE_LANDSCAPE -> stringResource(R.string.overlay_more_follow_system)
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            SessionQuickActionTile(
                icon = if (uiState.remoteAudioEnabled) VelaIcons.VolumeOn else VelaIcons.VolumeOff,
                label = if (uiState.remoteAudioEnabled) stringResource(R.string.overlay_more_sound_on) else stringResource(R.string.overlay_more_muted),
                active = uiState.remoteAudioEnabled,
                onClick = onToggleRemoteAudio,
                modifier = Modifier.weight(1f)
            )
            SessionQuickActionTile(
                icon = VelaIcons.RotateScreen,
                label = if (uiState.isPortrait) stringResource(R.string.overlay_more_to_landscape) else stringResource(R.string.overlay_more_to_portrait),
                active = isManualRotation,
                onClick = onRotateOrientation,
                modifier = Modifier.weight(1f)
            )
            SessionQuickActionTile(
                icon = VelaIcons.Lock,
                label = orientationLockLabel,
                active = uiState.orientationMode != SessionOrientationMode.AUTO,
                onClick = onToggleOrientationLock,
                modifier = Modifier.weight(1f)
            )
            SessionQuickActionTile(
                icon = VelaIcons.UploadFile,
                label = stringResource(R.string.overlay_more_send_file),
                active = false,
                enabled = uiState.isConnected,
                onClick = onSendFileToHost,
                modifier = Modifier.weight(1f)
            )
        }

        // Narrow-screen / compact-dock / pulled-windows overflow row
        if (isNarrowScreen || hasSwitcherTargets || hasPulledWindows) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                if (isNarrowScreen) {
                    SessionQuickActionTile(
                        icon = VelaIcons.Waveform,
                        label = if (uiState.isListeningVoice) stringResource(R.string.overlay_more_stop_voice) else stringResource(R.string.overlay_more_voice_input),
                        active = uiState.isListeningVoice,
                        onClick = onToggleVoice,
                        modifier = Modifier.weight(1f)
                    )
                    if (hasSwitcherTargets) {
                        SessionQuickActionTile(
                            icon = VelaIcons.MacMonitor,
                            label = stringResource(R.string.overlay_more_switch_display),
                            active = false,
                            onClick = onOpenQuickSwitcher,
                            modifier = Modifier.weight(1f)
                        )
                    } else {
                        SessionQuickActionTile(
                            icon = VelaIcons.WindowStack,
                            label = stringResource(R.string.overlay_more_window_overview),
                            active = false,
                            onClick = onOpenWindowsOverview,
                            modifier = Modifier.weight(1f)
                        )
                    }
                }
                if (hasPulledWindows) {
                    SessionQuickActionTile(
                        icon = VelaIcons.ReturnWindows,
                        label = stringResource(R.string.overlay_more_return_windows),
                        active = false,
                        onClick = onReturnAllWindows,
                        modifier = Modifier.weight(1f)
                    )
                }
                if (isNarrowScreen || hasSwitcherTargets) {
                    SessionQuickActionTile(
                        icon = VelaIcons.CommandKey,
                        label = if (uiState.showShortcutStrip) stringResource(R.string.overlay_more_hide_shortcuts) else stringResource(R.string.overlay_more_show_shortcuts),
                        active = uiState.showShortcutStrip,
                        onClick = onToggleShortcutStrip,
                        modifier = Modifier.weight(1f)
                    )
                }
            }
        }

        // 4b. Trackpad & Gestures 2.0 entry card
        val showRomConflictPill = uiState.threeFingerRomConflictDetected &&
            uiState.touchpadConfig.preset == GesturePreset.MAC_NATIVE
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                1.dp,
                if (showRomConflictPill) VelaColors.WarningAmber.copy(alpha = 0.45f) else VelaColors.Hairline
            ),
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .clickable(onClick = onOpenGestureSettings)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Icon(
                    imageVector = VelaIcons.PointerArrow,
                    contentDescription = null,
                    tint = VelaColors.AccentCyan,
                    modifier = Modifier.size(18.dp)
                )
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.overlay_more_touchpad_gestures),
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
                        if (showRomConflictPill) {
                            Surface(
                                color = VelaColors.WarningAmber.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(8.dp),
                                border = BorderStroke(0.75.dp, VelaColors.WarningAmber.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_more_three_finger_conflict),
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.WarningAmber,
                                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                )
                            }
                        }
                    }
                    Text(
                        text = gesturePresetTitle(context, uiState.touchpadConfig.preset),
                        fontSize = 11.5.sp,
                        color = VelaColors.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Icon(
                    imageVector = VelaIcons.ChevronRight,
                    contentDescription = stringResource(R.string.overlay_cd_open_gestures),
                    tint = VelaColors.TextSecondary,
                    modifier = Modifier.size(18.dp)
                )
            }
        }

        // 4c. Gamepad & Virtual Controller entry card + 1-tap virtual pad toggle
        val gamepadSummary = remember(
            uiState.connectedHardwareGamepads,
            uiState.virtualGamepadVisible,
            uiState.gamepadEmulationMode
        ) {
            formatGamepadMoreSheetSummary(
                context = context,
                connectedDevices = uiState.connectedHardwareGamepads,
                virtualGamepadVisible = uiState.virtualGamepadVisible,
                emulationMode = uiState.gamepadEmulationMode
            )
        }
        val gamepadActive = uiState.virtualGamepadVisible || uiState.connectedHardwareGamepads.isNotEmpty()
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                1.dp,
                if (gamepadActive) VelaColors.AccentCyan.copy(alpha = 0.45f) else VelaColors.Hairline
            ),
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .clickable(onClick = onOpenGamepadSettings)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 11.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Icon(
                    imageVector = GamepadVectorIcon,
                    contentDescription = null,
                    tint = if (gamepadActive) VelaColors.AccentCyan else VelaColors.TextPrimary,
                    modifier = Modifier.size(18.dp)
                )
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.overlay_more_gamepad),
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
                        if (uiState.connectedHardwareGamepads.isNotEmpty()) {
                            Surface(
                                color = VelaColors.ConnectedGreen.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(8.dp),
                                border = BorderStroke(0.75.dp, VelaColors.ConnectedGreen.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_more_hardware_count_format, uiState.connectedHardwareGamepads.size),
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.ConnectedGreen,
                                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                )
                            }
                        } else if (uiState.gamepadDriverReady == false &&
                            WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)
                        ) {
                            Surface(
                                color = VelaColors.WarningAmber.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(8.dp),
                                border = BorderStroke(0.75.dp, VelaColors.WarningAmber.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_more_no_driver),
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.WarningAmber,
                                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                                )
                            }
                        }
                    }
                    Text(
                        text = gamepadSummary,
                        fontSize = 11.5.sp,
                        color = VelaColors.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Surface(
                    color = if (uiState.virtualGamepadVisible) {
                        VelaColors.AccentCyan
                    } else {
                        VelaColors.ElevatedSurface
                    },
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(
                        width = 0.75.dp,
                        color = if (uiState.virtualGamepadVisible) {
                            VelaColors.AccentCyan
                        } else {
                            VelaColors.HairlineStrong
                        }
                    ),
                    modifier = Modifier
                        .clip(RoundedCornerShape(10.dp))
                        .clickable { onToggleVirtualGamepad(!uiState.virtualGamepadVisible) }
                ) {
                    Text(
                        text = if (uiState.virtualGamepadVisible) stringResource(R.string.overlay_more_close_virtual) else stringResource(R.string.overlay_more_virtual_gamepad),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (uiState.virtualGamepadVisible) VelaColors.OnAccent else VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp)
                    )
                }
                Icon(
                    imageVector = VelaIcons.ChevronRight,
                    contentDescription = stringResource(R.string.overlay_cd_open_gamepad),
                    tint = VelaColors.TextSecondary,
                    modifier = Modifier.size(18.dp)
                )
            }
        }

        // 4d. Background Keepalive Health status row
        val keepalive = uiState.keepaliveHealth
        val keepaliveDotColor = if (keepalive.isOptimal) VelaColors.ConnectedGreen else VelaColors.WarningAmber
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(
                1.dp,
                if (keepalive.isOptimal) VelaColors.Hairline else VelaColors.WarningAmber.copy(alpha = 0.42f)
            ),
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .clickable(onClick = onFixKeepaliveHealth)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(8.5.dp)
                        .background(keepaliveDotColor, CircleShape)
                )
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        text = stringResource(R.string.overlay_more_keepalive_status),
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                    Text(
                        text = stringResource(keepalive.summaryLabelRes),
                        fontSize = 11.5.sp,
                        color = if (keepalive.isOptimal) VelaColors.TextSecondary else VelaColors.WarningAmber,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                if (!keepalive.isOptimal) {
                    Surface(
                        color = VelaColors.AccentSoft,
                        shape = RoundedCornerShape(10.dp),
                        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                    ) {
                        Text(
                            text = if (!keepalive.notificationsGranted) stringResource(R.string.overlay_more_enable_notifications) else stringResource(R.string.overlay_more_optimize),
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.AccentCyan,
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp)
                        )
                    }
                } else {
                    Icon(
                        imageVector = VelaIcons.ChevronRight,
                        contentDescription = stringResource(R.string.overlay_cd_view_keepalive),
                        tint = VelaColors.TextSecondary,
                        modifier = Modifier.size(18.dp)
                    )
                }
            }
        }

        // 5. Collapsible Advanced Settings (collapsed by default with live 1-line summary)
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
                        .clickable { advancedExpanded = !advancedExpanded }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = stringResource(R.string.overlay_more_advanced_settings),
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
                        Text(
                            text = advancedSummary,
                            fontSize = 11.5.sp,
                            color = VelaColors.TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                    Icon(
                        imageVector = VelaIcons.ChevronDown,
                        contentDescription = if (advancedExpanded) stringResource(R.string.overlay_cd_collapse_advanced) else stringResource(R.string.overlay_cd_expand_advanced),
                        tint = VelaColors.TextSecondary,
                        modifier = Modifier
                            .size(18.dp)
                            .rotate(chevronRotation)
                    )
                }

                AnimatedVisibility(
                    visible = advancedExpanded,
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

                        SessionMoreOptionPillRow(
                            label = stringResource(R.string.overlay_adv_refresh_rate),
                            options = listOf(
                                0 to stringResource(R.string.overlay_adv_auto_hz_paren_format, maxPanelRefreshHz),
                                60 to "60Hz"
                            ),
                            selectedKey = if (uiState.preferredRefreshHz == 60) 60 else 0,
                            onSelect = onSelectRefreshHz
                        )

                        SessionMoreOptionPillRow(
                            label = stringResource(R.string.overlay_adv_color_quality),
                            options = listOf(
                                "auto" to stringResource(R.string.overlay_adv_auto),
                                "10bit_420" to "10-bit",
                                "444" to "4:4:4",
                                "8bit_420" to "8-bit"
                            ),
                            selectedKey = uiState.videoColorMode,
                            onSelect = onSelectVideoColorMode
                        )

                        SessionMoreOptionPillRow(
                            label = stringResource(R.string.overlay_adv_virtual_resolution),
                            options = listOf(
                                VirtualDisplayResolutionMode.AUTO to stringResource(R.string.overlay_adv_auto),
                                VirtualDisplayResolutionMode.HD_1080P to "1080p",
                                VirtualDisplayResolutionMode.WUXGA_1200P to "1200p",
                                VirtualDisplayResolutionMode.QHD_1440P to "2K",
                                VirtualDisplayResolutionMode.WQXGA_1600P to "2.5K",
                                VirtualDisplayResolutionMode.CUSTOM to stringResource(R.string.overlay_adv_custom)
                            ),
                            selectedKey = uiState.virtualDisplayResolutionMode,
                            onSelect = onSelectVirtualDisplayResolutionMode
                        )

                        if (uiState.virtualDisplayResolutionMode == VirtualDisplayResolutionMode.CUSTOM) {
                            val savedCustom = uiState.customVirtualDisplayResolution.normalized()
                            var customWidthText by remember(savedCustom) { mutableStateOf(savedCustom.width.toString()) }
                            var customHeightText by remember(savedCustom) { mutableStateOf(savedCustom.height.toString()) }
                            var customScale by remember(savedCustom) { mutableIntStateOf(savedCustom.scale) }
                            Column(
                                modifier = Modifier.fillMaxWidth(),
                                verticalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                                ) {
                                    OutlinedTextField(
                                        value = customWidthText,
                                        onValueChange = { raw ->
                                            customWidthText = raw.filter { it.isDigit() }.take(4)
                                        },
                                        singleLine = true,
                                        placeholder = { Text(stringResource(R.string.overlay_adv_width_short), fontSize = 11.5.sp, color = VelaColors.TextTertiary) },
                                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                        shape = RoundedCornerShape(10.dp),
                                        colors = OutlinedTextFieldDefaults.colors(
                                            focusedBorderColor = VelaColors.AccentCyan,
                                            unfocusedBorderColor = VelaColors.Hairline,
                                            focusedContainerColor = VelaColors.OledBlack.copy(alpha = 0.45f),
                                            unfocusedContainerColor = VelaColors.OledBlack.copy(alpha = 0.45f),
                                            focusedTextColor = VelaColors.TextPrimary,
                                            unfocusedTextColor = VelaColors.TextPrimary
                                        ),
                                        modifier = Modifier.weight(1f)
                                    )
                                    Text(
                                        text = "×",
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.TextSecondary
                                    )
                                    OutlinedTextField(
                                        value = customHeightText,
                                        onValueChange = { raw ->
                                            customHeightText = raw.filter { it.isDigit() }.take(4)
                                        },
                                        singleLine = true,
                                        placeholder = { Text(stringResource(R.string.overlay_adv_height_short), fontSize = 11.5.sp, color = VelaColors.TextTertiary) },
                                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                        shape = RoundedCornerShape(10.dp),
                                        colors = OutlinedTextFieldDefaults.colors(
                                            focusedBorderColor = VelaColors.AccentCyan,
                                            unfocusedBorderColor = VelaColors.Hairline,
                                            focusedContainerColor = VelaColors.OledBlack.copy(alpha = 0.45f),
                                            unfocusedContainerColor = VelaColors.OledBlack.copy(alpha = 0.45f),
                                            focusedTextColor = VelaColors.TextPrimary,
                                            unfocusedTextColor = VelaColors.TextPrimary
                                        ),
                                        modifier = Modifier.weight(1f)
                                    )
                                }
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    listOf(1 to "100%", 2 to "200%").forEach { (scaleVal, scaleLabel) ->
                                        val selected = customScale == scaleVal
                                        Surface(
                                            color = if (selected) {
                                                VelaColors.AccentCyan.copy(alpha = 0.22f)
                                            } else {
                                                VelaColors.OledBlack.copy(alpha = 0.45f)
                                            },
                                            shape = RoundedCornerShape(10.dp),
                                            border = BorderStroke(
                                                1.dp,
                                                if (selected) VelaColors.AccentCyan.copy(alpha = 0.65f) else VelaColors.Hairline
                                            ),
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(10.dp))
                                                .clickable { customScale = scaleVal }
                                        ) {
                                            Text(
                                                text = scaleLabel,
                                                fontSize = 12.sp,
                                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                                color = if (selected) VelaColors.TextPrimary else VelaColors.TextSecondary,
                                                modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp)
                                            )
                                        }
                                    }
                                    Spacer(Modifier.weight(1f))
                                    Surface(
                                        color = VelaColors.AccentCyan,
                                        shape = RoundedCornerShape(10.dp),
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(10.dp))
                                            .clickable {
                                                val parsedW = customWidthText.toIntOrNull() ?: savedCustom.width
                                                val parsedH = customHeightText.toIntOrNull() ?: savedCustom.height
                                                val normalized = CustomVirtualDisplayResolution(
                                                    width = parsedW,
                                                    height = parsedH,
                                                    scale = customScale
                                                ).normalized()
                                                customWidthText = normalized.width.toString()
                                                customHeightText = normalized.height.toString()
                                                customScale = normalized.scale
                                                onApplyCustomVirtualDisplayResolution(normalized)
                                            }
                                    ) {
                                        Text(
                                            text = stringResource(R.string.overlay_adv_apply),
                                            fontSize = 12.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            color = VelaColors.OnAccent,
                                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp)
                                        )
                                    }
                                }
                            }
                        }

                        if (showDisplayPlacement) {
                            SessionMoreOptionPillRow(
                                label = stringResource(R.string.overlay_adv_display_placement),
                                options = listOf(
                                    "right" to stringResource(R.string.overlay_adv_placement_right),
                                    "left" to stringResource(R.string.overlay_adv_placement_left),
                                    "corner" to stringResource(R.string.overlay_adv_placement_corner)
                                ),
                                selectedKey = uiState.displayPlacement,
                                onSelect = onSelectDisplayPlacement
                            )
                        }

                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_client_cursor),
                            checked = uiState.clientCursorEnabled,
                            onCheckedChange = onToggleClientCursor
                        )

                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_relative_mouse_label),
                            checked = uiState.relativeMouseForced,
                            onCheckedChange = onToggleRelativeMouseForced
                        )

                        if (!WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)) {
                            SessionSwitchRow(
                                label = stringResource(R.string.overlay_adv_swap_ctrl_cmd),
                                checked = uiState.swapCtrlAndCmd,
                                onCheckedChange = onToggleSwapCtrlCmd
                            )
                        }

                        // Client virtual microphone uplink stays hidden until host virtual-mic drivers are available.
                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_telemetry_hud),
                            checked = uiState.telemetryHudEnabled,
                            onCheckedChange = onToggleTelemetryHud
                        )

                        if (!WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs) && uiState.isConnected) {
                            Surface(
                                color = VelaColors.OledBlack.copy(alpha = 0.35f),
                                shape = RoundedCornerShape(12.dp),
                                border = BorderStroke(1.dp, VelaColors.Hairline),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .clickable(onClick = onInspectAxCenter)
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                                ) {
                                    Icon(
                                        imageVector = VelaIcons.PointerArrow,
                                        contentDescription = null,
                                        tint = VelaColors.TextSecondary,
                                        modifier = Modifier.size(16.dp)
                                    )
                                    Column(Modifier.weight(1f)) {
                                        Text(
                                            text = stringResource(R.string.overlay_adv_ax_inspect),
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Medium,
                                            color = VelaColors.TextPrimary
                                        )
                                        Text(
                                            text = stringResource(R.string.overlay_adv_ax_inspect_sub),
                                            fontSize = 11.sp,
                                            color = VelaColors.TextSecondary
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 6. Clean disconnect row
        SessionSheetActionRow(
            icon = VelaIcons.CloseX,
            title = if (uiState.standbyHostCount > 0) stringResource(R.string.overlay_more_disconnect_current) else stringResource(R.string.overlay_more_disconnect),
            subtitle = if (uiState.standbyHostCount > 0) stringResource(R.string.overlay_more_standby_kept_format, uiState.standbyHostCount) else null,
            tint = VelaColors.DestructiveRed,
            onClick = onDisconnect
        )
    }
}

@Composable
private fun SessionQuickActionTile(
    icon: ImageVector,
    label: String,
    active: Boolean,
    enabled: Boolean = true,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val bgColor = when {
        active -> VelaColors.AccentCyan.copy(alpha = 0.16f)
        else -> VelaColors.CardSurface
    }
    val borderColor = when {
        active -> VelaColors.AccentCyan.copy(alpha = 0.45f)
        else -> VelaColors.Hairline
    }
    val iconTint = when {
        !enabled -> VelaColors.TextTertiary
        active -> VelaColors.AccentCyan
        else -> VelaColors.TextPrimary
    }
    val textTint = when {
        !enabled -> VelaColors.TextTertiary
        active -> VelaColors.TextPrimary
        else -> VelaColors.TextSecondary
    }
    Surface(
        color = bgColor,
        shape = RoundedCornerShape(14.dp),
        border = BorderStroke(1.dp, borderColor),
        modifier = modifier
            .height(64.dp)
            .clip(RoundedCornerShape(14.dp))
            .clickable(onClick = onClick)
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 6.dp, vertical = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterVertically)
        ) {
            Icon(
                imageVector = icon,
                contentDescription = label,
                tint = iconTint,
                modifier = Modifier.size(19.dp)
            )
            Text(
                text = label,
                fontSize = 11.5.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                color = textTint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun SessionMultiHostSwitcherCard(
    hosts: List<SessionHostSummary>,
    onSelectHost: (String) -> Unit,
    onSelectHostDisplay: (hostId: String, displayId: String) -> Unit = { _, _ -> },
    onDisconnectHost: (String) -> Unit,
    onConnectOtherHost: () -> Unit
) {
    val openCount = hosts.count { it.status != HostSlotStatus.SAVED }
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
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween
            ) {
                Text(
                    text = if (openCount > 1) stringResource(R.string.overlay_multihost_title_count_format, openCount) else stringResource(R.string.overlay_multihost_title),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextSecondary
                )
                Surface(
                    color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                    modifier = Modifier
                        .clip(RoundedCornerShape(10.dp))
                        .clickable(onClick = onConnectOtherHost)
                ) {
                    Text(
                        text = stringResource(R.string.overlay_multihost_connect_other),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.AccentCyan,
                        modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp)
                    )
                }
            }

            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                hosts.forEach { host ->
                    val dotColor = when {
                        host.isActive -> VelaColors.ConnectedGreen
                        host.status == HostSlotStatus.WARM_STANDBY -> VelaColors.AccentCyan
                        host.status == HostSlotStatus.CONNECTING || host.status == HostSlotStatus.RECONNECTING ->
                            VelaColors.WarningAmber
                        else -> VelaColors.TextTertiary
                    }
                    val standbyDisplays = if (!host.isActive &&
                        host.status == HostSlotStatus.WARM_STANDBY &&
                        host.supportsV06Controls &&
                        host.displays.size > 1
                    ) {
                        host.displays
                    } else {
                        emptyList()
                    }
                    val statusLabel = when {
                        host.isActive -> stringResource(R.string.quick_switcher_status_current)
                        host.status == HostSlotStatus.WARM_STANDBY && standbyDisplays.isNotEmpty() ->
                            stringResource(R.string.overlay_multihost_standby_screens_format, standbyDisplays.size)
                        host.status == HostSlotStatus.WARM_STANDBY -> stringResource(R.string.quick_switcher_status_standby_instant)
                        host.status == HostSlotStatus.CONNECTING -> stringResource(R.string.overlay_multihost_connecting)
                        host.status == HostSlotStatus.RECONNECTING -> stringResource(R.string.overlay_multihost_reconnecting)
                        host.status == HostSlotStatus.DISCONNECTED -> stringResource(R.string.quick_switcher_status_disconnected)
                        else -> stringResource(R.string.overlay_multihost_tap_parallel)
                    }
                    val osTag = when {
                        host.hostOs.equals("windows", ignoreCase = true) -> "Win"
                        host.hostOs.equals("macos", ignoreCase = true) || host.hostOs.equals("mac", ignoreCase = true) -> "Mac"
                        else -> "PC"
                    }
                    Surface(
                        color = if (host.isActive) {
                            VelaColors.AccentCyan.copy(alpha = 0.14f)
                        } else {
                            VelaColors.OledBlack.copy(alpha = 0.35f)
                        },
                        shape = RoundedCornerShape(12.dp),
                        border = BorderStroke(
                            1.dp,
                            if (host.isActive) VelaColors.AccentCyan.copy(alpha = 0.55f) else VelaColors.Hairline
                        ),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .clickable { onSelectHost(host.hostId) }
                    ) {
                        Column {
                            Row(
                                modifier = Modifier.padding(horizontal = 11.dp, vertical = 9.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(9.dp)
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(7.5.dp)
                                        .background(dotColor, CircleShape)
                                )
                                Surface(
                                    color = VelaColors.ElevatedSurface,
                                    shape = RoundedCornerShape(6.dp),
                                    border = BorderStroke(0.75.dp, VelaColors.Hairline)
                                ) {
                                    Text(
                                        text = osTag,
                                        fontSize = 10.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.TextSecondary,
                                        modifier = Modifier.padding(horizontal = 5.dp, vertical = 2.dp)
                                    )
                                }
                                Column(Modifier.weight(1f)) {
                                    Text(
                                        text = host.hostName,
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = VelaColors.TextPrimary,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                    Text(
                                        text = statusLabel,
                                        fontSize = 11.sp,
                                        color = if (host.isActive || host.status == HostSlotStatus.WARM_STANDBY) {
                                            VelaColors.AccentCyan
                                        } else {
                                            VelaColors.TextSecondary
                                        },
                                        maxLines = 1
                                    )
                                }
                                if (host.status != HostSlotStatus.SAVED) {
                                    Box(
                                        modifier = Modifier
                                            .size(48.dp)
                                            .clickable { onDisconnectHost(host.hostId) },
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Box(
                                            modifier = Modifier
                                                .size(28.dp)
                                                .clip(CircleShape)
                                                .background(VelaColors.ElevatedSurface),
                                            contentAlignment = Alignment.Center
                                        ) {
                                            Icon(
                                                imageVector = VelaIcons.CloseX,
                                                contentDescription = stringResource(R.string.overlay_cd_disconnect_host_format, host.hostName),
                                                tint = VelaColors.TextSecondary,
                                                modifier = Modifier.size(13.dp)
                                            )
                                        }
                                    }
                                }
                            }
                            if (standbyDisplays.isNotEmpty()) {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .horizontalScroll(rememberScrollState())
                                        .padding(start = 11.dp, end = 11.dp, bottom = 9.dp),
                                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                                ) {
                                    standbyDisplays.forEach { display ->
                                        val isLastActiveOnHost = display.id == host.activeDisplayId
                                        Surface(
                                            color = if (isLastActiveOnHost) {
                                                VelaColors.AccentCyan.copy(alpha = 0.16f)
                                            } else {
                                                VelaColors.ElevatedSurface.copy(alpha = 0.85f)
                                            },
                                            shape = RoundedCornerShape(9.dp),
                                            border = BorderStroke(
                                                width = 0.75.dp,
                                                color = if (isLastActiveOnHost) {
                                                    VelaColors.AccentCyan.copy(alpha = 0.45f)
                                                } else {
                                                    VelaColors.Hairline
                                                }
                                            ),
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(9.dp))
                                                .clickable { onSelectHostDisplay(host.hostId, display.id) }
                                        ) {
                                            Text(
                                                text = display.displayLabel,
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = if (isLastActiveOnHost) VelaColors.AccentCyan else VelaColors.TextPrimary,
                                                maxLines = 1,
                                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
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
    }
}

/**
 * In-window Immersive OLED Bottom Sheet (never opens a separate Dialog window so Android
 * system status/navigation bars remain 100% hidden).
 */
@Composable
fun BoxScope.ImmersiveOledSheet(
    visible: Boolean,
    maxWidth: Dp = 520.dp,
    onDismiss: () -> Unit,
    content: @Composable () -> Unit
) {
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(),
        exit = fadeOut(),
        modifier = Modifier.fillMaxSize()
    ) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(Color(0x88000000))
                .clickable(onClick = onDismiss)
        )
    }
    AnimatedVisibility(
        visible = visible,
        enter = slideInVertically { it } + fadeIn(),
        exit = slideOutVertically { it } + fadeOut(),
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .fillMaxWidth()
            .wrapContentWidth(Alignment.CenterHorizontally)
            .widthIn(max = maxWidth)
    ) {
        Surface(
            color = VelaColors.SheetSurface,
            shape = RoundedCornerShape(topStart = 26.dp, topEnd = 26.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier
                .fillMaxWidth()
                .clickable(enabled = false) {}
        ) {
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                Box(
                    modifier = Modifier
                        .padding(top = 10.dp, bottom = 14.dp)
                        .width(38.dp)
                        .height(4.dp)
                        .background(VelaColors.HairlineStrong, RoundedCornerShape(2.dp))
                )
                content()
            }
        }
    }
}

@Composable
private fun SessionSwitchRow(
    label: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween
    ) {
        Text(
            text = label,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
            color = VelaColors.TextPrimary
        )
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

@Composable
internal fun SessionSheetActionRow(
    icon: ImageVector,
    title: String,
    subtitle: String? = null,
    tint: Color = VelaColors.TextPrimary,
    onClick: () -> Unit
) {
    Surface(
        color = VelaColors.CardSurface,
        shape = RoundedCornerShape(14.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(20.dp)
            )
            Column(Modifier.weight(1f)) {
                Text(title, fontSize = 15.sp, fontWeight = FontWeight.Medium, color = tint)
                if (!subtitle.isNullOrBlank()) {
                    Text(subtitle, fontSize = 12.sp, color = VelaColors.TextSecondary)
                }
            }
        }
    }
}

@Composable
internal fun <T> SessionMoreOptionPillRow(
    label: String,
    options: List<Pair<T, String>>,
    selectedKey: T,
    onSelect: (T) -> Unit
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            text = label,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = VelaColors.TextSecondary
        )
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            options.forEach { (key, title) ->
                val selected = key == selectedKey
                Surface(
                    color = if (selected) VelaColors.AccentCyan.copy(alpha = 0.22f) else VelaColors.OledBlack.copy(alpha = 0.45f),
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(
                        1.dp,
                        if (selected) VelaColors.AccentCyan.copy(alpha = 0.65f) else VelaColors.Hairline
                    ),
                    modifier = Modifier
                        .clip(RoundedCornerShape(10.dp))
                        .clickable { onSelect(key) }
                ) {
                    Text(
                        text = title,
                        fontSize = 12.sp,
                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                        color = if (selected) VelaColors.TextPrimary else VelaColors.TextSecondary,
                        modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp)
                    )
                }
            }
        }
    }
}
