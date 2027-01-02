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
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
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
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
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
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.MacWindowItem
import app.vela.android.input.GesturePreset
import app.vela.android.prefs.CustomVirtualDisplayResolution
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VirtualDisplayResolutionMode
import app.vela.android.session.AxInspectSnapshot
import app.vela.android.session.ControlCenterSubPage
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.LockScreenDecision
import app.vela.android.session.LockScreenMode
import app.vela.android.session.PendingIncomingFileOffer
import app.vela.android.session.SessionHostSummary
import app.vela.android.session.SessionOrientationMode
import app.vela.android.session.SessionOverlayStack
import app.vela.android.session.SessionStreamHealthClassifier
import app.vela.android.session.SessionUiState
import app.vela.android.session.StreamHealthKind
import app.vela.android.session.TopOverlaySlotKind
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

    // Unified L3/Top Transient Card Slot (mutually exclusive priority: File Offer > Focus Borrow > AX Card)
    val topStatusInsetInt = resolveSessionTopStatusInsetDp(
        showWindowsUnlockBar = allowLockOverlay && (
            lockDecision.showUnlockBar ||
                lockDecision.showSecurePromptPill ||
                lockDecision.showTransitioningPill
            ),
        virtualGamepadVisible = uiState.virtualGamepadVisible
    )
    val hasTopBannerVisible = bannerText != null ||
        (uiState.isConnected && uiState.ambientBadgeText != null && !effectiveRfbUnlockUi)
    val topTransientCardPadding = SessionOverlayStack.resolveTopTransientCardOffsetDp(
        topStatusInsetDp = topStatusInsetInt,
        hasTopBannerVisible = hasTopBannerVisible
    ).dp
    val activeTopSlot = SessionOverlayStack.resolveActiveTopOverlaySlot(
        hasIncomingFileOffer = uiState.pendingIncomingFileOffer != null,
        hasFocusNotice = uiState.focusNotice != null,
        hasAxInspect = uiState.axInspectSnapshot != null
    )

    // Focus-Borrow Notice (when Mac physical HID is active <1.5s)
    if (activeTopSlot == TopOverlaySlotKind.FOCUS_BORROW_NOTICE) {
        uiState.focusNotice?.let { notice ->
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(18.dp),
                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = topTransientCardPadding, start = 16.dp, end = 16.dp)
                    .widthIn(max = 460.dp)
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
    }

    // AX Semantic Inspect floating card (closes AxInspectResponse protocol loop)
    if (activeTopSlot == TopOverlaySlotKind.AX_INSPECT_CARD) {
        uiState.axInspectSnapshot?.let { snapshot ->
            SessionAxInspectCard(
                snapshot = snapshot,
                topPadding = topTransientCardPadding,
                onCopyText = onCopyAxText,
                onDismiss = onDismissAxInspect
            )
        }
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
        val hdrBadge = resolveHdr10StatusBadge(uiState.negotiatedColorTransfer)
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
                        text = formatTelemetryHudReadout(
                            pathLabel = pathKind.label,
                            rttLabel = rttLabel,
                            p95Label = p95Label,
                            hudFpsLabel = health.hudFpsLabel,
                            formattedBitrate = if (t.bitrateKbps > 0) t.formattedBitrate else null,
                            showThermalTag = t.thermalThrottled && health.kind != StreamHealthKind.LOW_FPS,
                            thermalSuffix = thermalSuffix
                        ),
                        fontSize = 10.5.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false)
                    )
                    if (hdrBadge != null) {
                        SessionHdr10BadgePill(label = hdrBadge, compact = true)
                    }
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
    topPadding: Dp = 56.dp,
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
            .padding(top = topPadding, start = 16.dp, end = 16.dp)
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
 * Incoming FileOffer confirmation bar enforcing user consent and 512 MiB quota:
 * clean 2-button `[拒绝]` / `[接收]` layout + explicit session-scoped auto-accept checkbox.
 */
@Composable
fun BoxScope.SessionIncomingFileOfferOverlay(
    hostName: String,
    offer: PendingIncomingFileOffer?,
    onReject: (PendingIncomingFileOffer) -> Unit,
    onAcceptAndAutoAcceptSession: (PendingIncomingFileOffer) -> Unit,
    onAccept: (PendingIncomingFileOffer) -> Unit,
    topPadding: Dp = 54.dp
) {
    if (offer == null) return
    var autoAcceptThisConnection by remember(offer.transferId) { mutableStateOf(false) }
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
            .padding(top = topPadding, start = 16.dp, end = 16.dp)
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
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .clickable { autoAcceptThisConnection = !autoAcceptThisConnection }
                    .padding(vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Checkbox(
                    checked = autoAcceptThisConnection,
                    onCheckedChange = { autoAcceptThisConnection = it },
                    colors = CheckboxDefaults.colors(
                        checkedColor = VelaColors.AccentCyan,
                        uncheckedColor = VelaColors.HairlineStrong,
                        checkmarkColor = VelaColors.OnAccent
                    )
                )
                Text(
                    text = "本次与这台电脑连接期间自动接收",
                    fontSize = 12.sp,
                    color = VelaColors.TextSecondary
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                OutlinedButton(
                    onClick = { onReject(offer) },
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    shape = RoundedCornerShape(14.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                ) {
                    Text(stringResource(R.string.overlay_file_reject), fontSize = 13.sp, fontWeight = FontWeight.Medium, color = VelaColors.TextPrimary)
                }
                Button(
                    onClick = {
                        if (autoAcceptThisConnection) {
                            onAcceptAndAutoAcceptSession(offer)
                        } else {
                            onAccept(offer)
                        }
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                    shape = RoundedCornerShape(14.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                ) {
                    Text(stringResource(R.string.overlay_file_accept), fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.OnAccent)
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

internal fun isHdr10Negotiated(colorTransfer: String?): Boolean =
    when (colorTransfer?.trim()?.lowercase()) {
        "pq", "st2084", "smpte2084" -> true
        else -> false
    }

internal fun resolveHdr10StatusBadge(colorTransfer: String?): String? =
    if (isHdr10Negotiated(colorTransfer)) "HDR10" else null

internal fun formatActiveColorQualityLabel(
    videoColorMode: String,
    negotiatedColorTransfer: String? = null
): String {
    val isHdr10 = isHdr10Negotiated(negotiatedColorTransfer)
    return when (videoColorMode) {
        "10bit_420" -> if (isHdr10) "10-bit HDR10" else "10-bit"
        "444" -> if (isHdr10) "4:4:4 HDR10" else "4:4:4"
        "8bit_420" -> "8-bit"
        else -> if (isHdr10) "HDR10" else "自动画质"
    }
}

internal fun formatTelemetryHudReadout(
    pathLabel: String,
    rttLabel: String,
    p95Label: String?,
    hudFpsLabel: String,
    formattedBitrate: String?,
    showThermalTag: Boolean,
    thermalSuffix: String = " · 温控"
): String = buildString {
    append(pathLabel)
    append(" · ")
    append(rttLabel)
    if (p95Label != null) {
        append(" (")
        append(p95Label)
        append(")")
    }
    append(" · ")
    append(hudFpsLabel)
    if (!formattedBitrate.isNullOrBlank()) {
        append(" · ")
        append(formattedBitrate)
    }
    if (showThermalTag) {
        append(thermalSuffix)
    }
}

@Composable
private fun SessionHdr10BadgePill(
    label: String = "HDR10",
    compact: Boolean = false
) {
    Surface(
        color = VelaColors.AccentCyan.copy(alpha = 0.16f),
        shape = RoundedCornerShape(if (compact) 7.dp else 8.dp),
        border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
    ) {
        Text(
            text = label,
            fontSize = if (compact) 9.5.sp else 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = VelaColors.AccentCyan,
            maxLines = 1,
            modifier = Modifier.padding(
                horizontal = if (compact) 5.5.dp else 6.dp,
                vertical = if (compact) 1.5.dp else 2.dp
            )
        )
    }
}

internal fun formatMoreSheetAdvancedSummary(
    uiState: SessionUiState,
    maxPanelRefreshHz: Int
): String {
    val hzLabel = if (uiState.preferredRefreshHz == 60) "60Hz" else "自动 ${maxPanelRefreshHz}Hz"
    val colorLabel = formatActiveColorQualityLabel(
        videoColorMode = uiState.videoColorMode,
        negotiatedColorTransfer = uiState.negotiatedColorTransfer
    )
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

internal fun shouldShowGamepadQuickTile(hostOs: String): Boolean =
    WindowsLockUnlockPolicy.isWindowsHost(hostOs)

internal fun isRelativeMouseControlEnabled(directTouchMode: Boolean): Boolean =
    !directTouchMode

internal fun resolveControlCenterOverflowSlots(
    explicitOverflowSlots: List<DockActionSlot>?,
    availableWidthDp: Float,
    hasMultipleSwitcherTargets: Boolean
): List<DockActionSlot> = explicitOverflowSlots
    ?: DockBarLayoutPolicy.resolve(
        availableWidthDp = availableWidthDp,
        hasMultipleSwitcherTargets = hasMultipleSwitcherTargets
    ).overflowSlots

internal fun formatActiveDisplaySummaryLabel(uiState: SessionUiState): String {
    val activeOpt = uiState.hostDisplays.firstOrNull { it.id == uiState.activeDisplayId }
    if (activeOpt != null) return activeOpt.displayLabel
    return when {
        uiState.activeDisplayId.equals("primary", ignoreCase = true) -> "主屏"
        uiState.activeDisplayId.equals("virtual", ignoreCase = true) || uiState.activeDisplayId.isBlank() -> "虚拟副屏"
        else -> uiState.activeDisplayId
    }
}

internal fun formatComputersAndDisplaysSummary(uiState: SessionUiState): String {
    val activeDisplay = formatActiveDisplaySummaryLabel(uiState)
    val openCount = uiState.connectedHosts.count { it.status != HostSlotStatus.SAVED }
    return buildList {
        add(uiState.hostName.ifBlank { "我的电脑" })
        add(activeDisplay)
        if (openCount > 1) add("$openCount 台在线")
    }.joinToString(" · ")
}

internal fun formatDisplayAndAudioSummary(
    uiState: SessionUiState,
    maxPanelRefreshHz: Int
): String {
    val hzLabel = if (uiState.preferredRefreshHz == 60) "60Hz" else "自动 ${maxPanelRefreshHz}Hz"
    val colorLabel = formatActiveColorQualityLabel(
        videoColorMode = uiState.videoColorMode,
        negotiatedColorTransfer = uiState.negotiatedColorTransfer
    )
    val audioLabel = if (uiState.remoteAudioEnabled) "声音开" else "已静音"
    return "$hzLabel · $colorLabel · $audioLabel"
}

internal fun formatInputAndGesturesSummary(uiState: SessionUiState): String {
    val pointerLabel = if (uiState.directTouchMode) "直触" else "触控板"
    val gestureLabel = gesturePresetTitle(uiState.touchpadConfig.preset)
    return buildList {
        add(pointerLabel)
        if (!uiState.directTouchMode) add(gestureLabel)
        if (uiState.relativeMouseForced && !uiState.directTouchMode) add("相对鼠标")
        if (uiState.virtualGamepadVisible) add("虚拟手柄开")
    }.joinToString(" · ")
}

internal fun formatConnectionAndDiagnosticsSummary(uiState: SessionUiState): String {
    val keepaliveLabel = if (uiState.keepaliveHealth.isOptimal) "保活正常" else "保活待优化"
    return buildList {
        add(uiState.usbTransportMode.shortLabel)
        add(keepaliveLabel)
        if (uiState.telemetryHudEnabled) add("遥测开")
    }.joinToString(" · ")
}

/**
 * Pure JVM-testable swipe-down dismiss threshold for [ImmersiveOledSheet].
 */
internal fun shouldDismissSheetOnDragEnd(
    dragOffsetPx: Float,
    velocityPxPerSec: Float,
    dismissDistancePx: Float,
    dismissVelocityPxPerSec: Float
): Boolean = dragOffsetPx >= dismissDistancePx || velocityPxPerSec >= dismissVelocityPxPerSec

/**
 * 2-Level Task-Oriented Session Control Center (replaces the 10-section monolithic More Sheet):
 * - Level 1 ([ControlCenterSubPage.ROOT]): compact connection status header (inline recovery ONLY
 *   when unhealthy), 1 crisp 4-tile Quick Action row, dynamic Dock-overflow row (zero duplication),
 *   4 clean navigation rows (`电脑与屏幕`, `显示与声音`, `输入与手势`, `连接与诊断`), and Disconnect.
 * - Level 2: dedicated in-sheet task sub-pages with back header and BackGuard stack support.
 */
@Composable
fun SessionMoreSheetContent(
    uiState: SessionUiState,
    windowsList: List<MacWindowItem>,
    maxPanelRefreshHz: Int,
    activeSubPage: ControlCenterSubPage = uiState.controlCenterSubPage,
    onNavigateSubPage: (ControlCenterSubPage) -> Unit = {},
    dockOverflowSlots: List<DockActionSlot>? = null,
    onToggleDirectTouch: () -> Unit = {},
    onOpenShortcutEditor: () -> Unit = {},
    extraOverflowActionSlot: (@Composable RowScope.() -> Unit)? = null,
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
    val screenWidthDp = LocalConfiguration.current.screenWidthDp.toFloat()
    val effectiveOverflowSlots = remember(dockOverflowSlots, screenWidthDp, hasSwitcherTargets) {
        resolveControlCenterOverflowSlots(
            explicitOverflowSlots = dockOverflowSlots,
            availableWidthDp = screenWidthDp,
            hasMultipleSwitcherTargets = hasSwitcherTargets
        )
    }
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
    val statusDotColor = when {
        !uiState.isConnected -> VelaColors.DestructiveRed
        streamHealth.kind == StreamHealthKind.STALLED -> VelaColors.DestructiveRed
        streamHealth.kind == StreamHealthKind.LOW_FPS -> VelaColors.WarningAmber
        else -> VelaColors.ConnectedGreen
    }
    val isUnhealthy = !uiState.isConnected || streamHealth.needsRecoveryAction
    val isWindowsHost = WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)
    val hdrBadge = resolveHdr10StatusBadge(uiState.negotiatedColorTransfer)
    val showGamepadTile = shouldShowGamepadQuickTile(uiState.hostOs)
    val isManualRotation = uiState.orientationMode == SessionOrientationMode.FORCE_PORTRAIT ||
        uiState.orientationMode == SessionOrientationMode.FORCE_LANDSCAPE
    val orientationLockLabel = when (uiState.orientationMode) {
        SessionOrientationMode.AUTO -> stringResource(R.string.overlay_more_lock_orientation)
        SessionOrientationMode.LOCKED -> stringResource(R.string.overlay_more_orientation_locked)
        SessionOrientationMode.FORCE_PORTRAIT,
        SessionOrientationMode.FORCE_LANDSCAPE -> stringResource(R.string.overlay_more_follow_system)
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 22.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        if (activeSubPage != ControlCenterSubPage.ROOT) {
            ControlCenterSubPageHeader(
                title = activeSubPage.title,
                onBack = { onNavigateSubPage(ControlCenterSubPage.ROOT) }
            )
        }

        when (activeSubPage) {
            ControlCenterSubPage.ROOT -> {
                // 1. Compact Connection Status Header (inline recovery actions ONLY when unhealthy)
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        1.dp,
                        if (isUnhealthy) VelaColors.WarningAmber.copy(alpha = 0.45f) else VelaColors.Hairline
                    ),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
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
                                        text = uiState.hostName.ifBlank { "我的电脑" },
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.SemiBold,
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
                                        if (hdrBadge != null) {
                                            SessionHdr10BadgePill(label = hdrBadge)
                                        }
                                    }
                                }
                                Text(
                                    text = "${formatActiveDisplaySummaryLabel(uiState)} · ${streamHealth.moreStatusLine}",
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }

                        if (isUnhealthy) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                Text(
                                    text = streamHealth.recoveryHint ?: if (!uiState.isConnected) "连接已中断" else "当前画面帧率异常",
                                    fontSize = 11.5.sp,
                                    color = VelaColors.WarningAmber,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f)
                                )
                                if (uiState.isConnected) {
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
                                                text = "刷新画面",
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                color = VelaColors.AccentCyan,
                                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                            )
                                        }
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
                                            text = "重连",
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

                // 2. Crisp 4-Tile Quick Action Row (`声音` / `转屏` / `发文件` / `手柄`[Windows] or `锁方向`[macOS])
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
                        icon = VelaIcons.UploadFile,
                        label = stringResource(R.string.overlay_more_send_file),
                        active = false,
                        enabled = uiState.isConnected,
                        onClick = onSendFileToHost,
                        modifier = Modifier.weight(1f)
                    )
                    if (showGamepadTile) {
                        SessionQuickActionTile(
                            icon = GamepadVectorIcon,
                            label = if (uiState.virtualGamepadVisible) stringResource(R.string.overlay_more_close_gamepad) else stringResource(R.string.overlay_more_gamepad_short),
                            active = uiState.virtualGamepadVisible,
                            onClick = { onToggleVirtualGamepad(!uiState.virtualGamepadVisible) },
                            modifier = Modifier.weight(1f)
                        )
                    } else {
                        SessionQuickActionTile(
                            icon = VelaIcons.Lock,
                            label = orientationLockLabel,
                            active = uiState.orientationMode != SessionOrientationMode.AUTO,
                            onClick = onToggleOrientationLock,
                            modifier = Modifier.weight(1f)
                        )
                    }
                }

                // 3. Dynamic Overflow Row driven strictly by Dock overflowSlots (+ pulled-window return)
                val renderedOverflowSlots = effectiveOverflowSlots.filter { slot ->
                    slot == DockActionSlot.VOICE ||
                        slot == DockActionSlot.SCREEN_SWITCHER ||
                        slot == DockActionSlot.WINDOWS_OVERVIEW ||
                        slot == DockActionSlot.SHORTCUT_STRIP ||
                        slot.name == "EXTRA_PRIMARY"
                }
                val hasExtraOverflow = renderedOverflowSlots.any { it.name == "EXTRA_PRIMARY" } && extraOverflowActionSlot != null
                val regularOverflow = renderedOverflowSlots.filter { it.name != "EXTRA_PRIMARY" }
                if (regularOverflow.isNotEmpty() || hasExtraOverflow || hasPulledWindows) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        regularOverflow.forEach { slot ->
                            when (slot) {
                                DockActionSlot.VOICE -> SessionQuickActionTile(
                                    icon = VelaIcons.Waveform,
                                    label = if (uiState.isListeningVoice) "停止听写" else "语音听写",
                                    active = uiState.isListeningVoice,
                                    onClick = onToggleVoice,
                                    modifier = Modifier.weight(1f)
                                )
                                DockActionSlot.SCREEN_SWITCHER -> SessionQuickActionTile(
                                    icon = VelaIcons.MacMonitor,
                                    label = "切换屏幕",
                                    active = false,
                                    onClick = onOpenQuickSwitcher,
                                    modifier = Modifier.weight(1f)
                                )
                                DockActionSlot.WINDOWS_OVERVIEW -> SessionQuickActionTile(
                                    icon = VelaIcons.WindowStack,
                                    label = "窗口全览",
                                    active = false,
                                    onClick = onOpenWindowsOverview,
                                    modifier = Modifier.weight(1f)
                                )
                                DockActionSlot.SHORTCUT_STRIP -> SessionQuickActionTile(
                                    icon = VelaIcons.CommandKey,
                                    label = if (uiState.showShortcutStrip) "收起快捷键" else "快捷键栏",
                                    active = uiState.showShortcutStrip,
                                    onClick = onToggleShortcutStrip,
                                    modifier = Modifier.weight(1f)
                                )
                                else -> Unit
                            }
                        }
                        if (hasExtraOverflow) {
                            extraOverflowActionSlot?.invoke(this)
                        }
                        if (hasPulledWindows) {
                            SessionQuickActionTile(
                                icon = VelaIcons.ReturnWindows,
                                label = "窗口归位",
                                active = false,
                                onClick = onReturnAllWindows,
                                modifier = Modifier.weight(1f)
                            )
                        }
                    }
                }

                // 4. Four Clean Task-Oriented Navigation Rows
                val showRomConflictPill = uiState.threeFingerRomConflictDetected &&
                    uiState.touchpadConfig.preset == GesturePreset.MAC_NATIVE
                val keepaliveNeedsAttention = !uiState.keepaliveHealth.isOptimal

                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(modifier = Modifier.fillMaxWidth()) {
                        ControlCenterNavRow(
                            icon = VelaIcons.MacMonitor,
                            title = ControlCenterSubPage.COMPUTERS_AND_DISPLAYS.title,
                            summary = formatComputersAndDisplaysSummary(uiState),
                            onClick = { onNavigateSubPage(ControlCenterSubPage.COMPUTERS_AND_DISPLAYS) }
                        )
                        ControlCenterDivider()
                        ControlCenterNavRow(
                            icon = VelaIcons.VolumeOn,
                            title = ControlCenterSubPage.DISPLAY_AND_AUDIO.title,
                            summary = formatDisplayAndAudioSummary(uiState, maxPanelRefreshHz),
                            onClick = { onNavigateSubPage(ControlCenterSubPage.DISPLAY_AND_AUDIO) }
                        )
                        ControlCenterDivider()
                        ControlCenterNavRow(
                            icon = VelaIcons.PointerArrow,
                            title = ControlCenterSubPage.INPUT_AND_GESTURES.title,
                            summary = formatInputAndGesturesSummary(uiState),
                            warningBadge = if (showRomConflictPill) "三指冲突" else null,
                            onClick = { onNavigateSubPage(ControlCenterSubPage.INPUT_AND_GESTURES) }
                        )
                        ControlCenterDivider()
                        ControlCenterNavRow(
                            icon = VelaIcons.WifiSignal,
                            title = ControlCenterSubPage.CONNECTION_AND_DIAGNOSTICS.title,
                            summary = formatConnectionAndDiagnosticsSummary(uiState),
                            warningBadge = if (keepaliveNeedsAttention) "保活待修" else null,
                            onClick = { onNavigateSubPage(ControlCenterSubPage.CONNECTION_AND_DIAGNOSTICS) }
                        )
                    }
                }

                // 5. Clean Disconnect Row
                SessionSheetActionRow(
                    icon = VelaIcons.CloseX,
                    title = if (uiState.standbyHostCount > 0) "断开当前电脑" else "断开连接",
                    subtitle = if (uiState.standbyHostCount > 0) "其余 ${uiState.standbyHostCount} 台待机电脑保持连接" else null,
                    tint = VelaColors.DestructiveRed,
                    onClick = onDisconnect
                )
            }

            ControlCenterSubPage.COMPUTERS_AND_DISPLAYS -> {
                if (showMultiHostCard) {
                    SessionMultiHostSwitcherCard(
                        hosts = uiState.connectedHosts,
                        onSelectHost = onSwitchHost,
                        onSelectHostDisplay = onSelectHostDisplay,
                        onDisconnectHost = onDisconnectHost,
                        onConnectOtherHost = onConnectOtherHost
                    )
                } else {
                    Surface(
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = uiState.hostName.ifBlank { "当前电脑" },
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = "已连接 · 可并行添加其他电脑秒切",
                                    fontSize = 11.5.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Surface(
                                color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(10.dp))
                                    .clickable(onClick = onConnectOtherHost)
                            ) {
                                Text(
                                    text = stringResource(R.string.overlay_more_add_other_computer),
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.AccentCyan,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp)
                                )
                            }
                        }
                    }
                }

                if (uiState.hostSupportsDisplaySwitch && uiState.hostDisplays.isNotEmpty()) {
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

                if (hasSwitcherTargets) {
                    SessionSheetActionRow(
                        icon = VelaIcons.MacMonitor,
                        title = stringResource(R.string.overlay_more_open_quick_switcher),
                        subtitle = stringResource(R.string.overlay_more_open_quick_switcher_sub),
                        tint = VelaColors.AccentCyan,
                        onClick = onOpenQuickSwitcher
                    )
                }
            }

            ControlCenterSubPage.DISPLAY_AND_AUDIO -> {
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        // Orientation controls
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            SessionQuickActionTile(
                                icon = VelaIcons.RotateScreen,
                                label = if (uiState.isPortrait) "转横屏" else "转竖屏",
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
                        }

                        if (showDisplayPlacement) {
                            ControlCenterDivider()
                            SessionMoreOptionPillRow(
                                label = "副屏拼接位置",
                                options = listOf(
                                    "right" to "右侧拼接",
                                    "left" to "左侧拼接",
                                    "corner" to "独立防误入"
                                ),
                                selectedKey = uiState.displayPlacement,
                                onSelect = onSelectDisplayPlacement
                            )
                        }

                        ControlCenterDivider()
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
                            onSelect = onSelectVideoColorMode,
                            statusBadge = if (uiState.isConnected) hdrBadge else null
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

                        ControlCenterDivider()
                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_remote_audio),
                            subtitle = stringResource(R.string.overlay_adv_remote_audio_sub),
                            checked = uiState.remoteAudioEnabled,
                            onCheckedChange = { onToggleRemoteAudio() }
                        )
                    }
                }
            }

            ControlCenterSubPage.INPUT_AND_GESTURES -> {
                val relativeMouseEnabled = isRelativeMouseControlEnabled(uiState.directTouchMode)
                val showRomConflictPill = uiState.threeFingerRomConflictDetected &&
                    uiState.touchpadConfig.preset == GesturePreset.MAC_NATIVE
                val gamepadSummary = remember(
                    uiState.hostOs,
                    uiState.connectedHardwareGamepads,
                    uiState.virtualGamepadVisible,
                    uiState.gamepadEmulationMode
                ) {
                    if (!WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)) {
                        "macOS 暂不支持虚拟手柄模拟"
                    } else {
                        formatGamepadMoreSheetSummary(
                            connectedDevices = uiState.connectedHardwareGamepads,
                            virtualGamepadVisible = uiState.virtualGamepadVisible,
                            emulationMode = uiState.gamepadEmulationMode
                        )
                    }
                }

                // 1. Pointer Mode + Single Relative Mouse (FPS) + Local Cursor + Ctrl<->Cmd
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        SessionMoreOptionPillRow(
                            label = "指针方式",
                            options = listOf(false to "触控板", true to "直触"),
                            selectedKey = uiState.directTouchMode,
                            onSelect = { direct ->
                                if (direct != uiState.directTouchMode) {
                                    onToggleDirectTouch()
                                }
                            }
                        )
                        ControlCenterDivider()
                        SessionSwitchRow(
                            label = "相对鼠标 (FPS)",
                            subtitle = if (relativeMouseEnabled) {
                                "锁定相对位移输入，适合 3D 视角与 FPS 游戏"
                            } else {
                                "直触模式下不可用，切换为触控板后可开启"
                            },
                            checked = relativeMouseEnabled && uiState.relativeMouseForced,
                            enabled = relativeMouseEnabled,
                            onCheckedChange = onToggleRelativeMouseForced
                        )
                        ControlCenterDivider()
                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_client_cursor),
                            subtitle = stringResource(R.string.overlay_adv_client_cursor_sub),
                            checked = uiState.clientCursorEnabled,
                            onCheckedChange = onToggleClientCursor
                        )
                        if (!isWindowsHost) {
                            ControlCenterDivider()
                            SessionSwitchRow(
                                label = stringResource(R.string.overlay_adv_swap_ctrl_cmd),
                                subtitle = stringResource(R.string.overlay_adv_swap_ctrl_cmd_sub),
                                checked = uiState.swapCtrlAndCmd,
                                onCheckedChange = onToggleSwapCtrlCmd
                            )
                        }
                    }
                }

                // 2. Sub-Sheet Navigation: Gestures, Shortcut Strip / Editor, Gamepad
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(modifier = Modifier.fillMaxWidth()) {
                        ControlCenterNavRow(
                            icon = VelaIcons.PointerArrow,
                            title = "触控板与手势",
                            summary = gesturePresetTitle(uiState.touchpadConfig.preset),
                            warningBadge = if (showRomConflictPill) "三指冲突" else null,
                            onClick = onOpenGestureSettings
                        )
                        ControlCenterDivider()
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 14.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            Icon(
                                imageVector = VelaIcons.CommandKey,
                                contentDescription = null,
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(18.dp)
                            )
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = "快捷组合键栏",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = if (uiState.showShortcutStrip) "已在 Dock 上方展开" else "在 Dock 上方展开常用组合键",
                                    fontSize = 11.5.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Surface(
                                color = VelaColors.ElevatedSurface,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(0.75.dp, VelaColors.HairlineStrong),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(10.dp))
                                    .clickable(onClick = onOpenShortcutEditor)
                            ) {
                                Text(
                                    text = "编辑",
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                            Switch(
                                checked = uiState.showShortcutStrip,
                                onCheckedChange = { onToggleShortcutStrip() },
                                colors = SwitchDefaults.colors(
                                    checkedThumbColor = VelaColors.OnAccent,
                                    checkedTrackColor = VelaColors.AccentCyan,
                                    uncheckedThumbColor = VelaColors.TextSecondary,
                                    uncheckedTrackColor = VelaColors.ElevatedSurface,
                                    uncheckedBorderColor = VelaColors.HairlineStrong
                                )
                            )
                        }
                        ControlCenterDivider()
                        ControlCenterNavRow(
                            icon = GamepadVectorIcon,
                            title = "游戏手柄",
                            summary = gamepadSummary,
                            warningBadge = if (uiState.gamepadDriverReady == false && isWindowsHost) "未装驱动" else null,
                            onClick = onOpenGamepadSettings
                        )
                    }
                }
            }

            ControlCenterSubPage.CONNECTION_AND_DIAGNOSTICS -> {
                val keepalive = uiState.keepaliveHealth
                var devDiagnosticsExpanded by remember { mutableStateOf(false) }
                val devChevronRotation by animateFloatAsState(
                    targetValue = if (devDiagnosticsExpanded) 180f else 0f,
                    animationSpec = tween(durationMillis = 180),
                    label = "devDiagnosticsChevron"
                )

                // 1. USB / Transport Preference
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
                        Text(
                            text = "传输链路偏好",
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.TextPrimary
                        )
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
                                            .padding(horizontal = 6.dp, vertical = 8.dp),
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
                        Text(
                            text = uiState.usbTransportMode.subtitle,
                            fontSize = 11.5.sp,
                            color = VelaColors.TextSecondary
                        )
                    }
                }

                // 2. Keepalive Status (compact when optimal; prominent fix action only when degraded)
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        1.dp,
                        if (keepalive.isOptimal) VelaColors.Hairline else VelaColors.WarningAmber.copy(alpha = 0.45f)
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .clickable(onClick = onFixKeepaliveHealth)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = if (keepalive.isOptimal) 10.dp else 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .size(8.dp)
                                .background(
                                    if (keepalive.isOptimal) VelaColors.ConnectedGreen else VelaColors.WarningAmber,
                                    CircleShape
                                )
                        )
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Text(
                                text = if (keepalive.isOptimal) "后台保活正常" else "后台保活未就绪",
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            if (!keepalive.isOptimal) {
                                Text(
                                    text = keepalive.summaryLabel,
                                    fontSize = 11.5.sp,
                                    color = VelaColors.WarningAmber,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }
                        if (!keepalive.isOptimal) {
                            Surface(
                                color = VelaColors.AccentSoft,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = if (!keepalive.notificationsGranted) "开启通知" else "去优化",
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.AccentCyan,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                        } else {
                            Text(
                                text = "已优化",
                                fontSize = 11.5.sp,
                                color = VelaColors.ConnectedGreen,
                                fontWeight = FontWeight.Medium
                            )
                        }
                    }
                }

                // 3. Telemetry HUD & Quick Recovery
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
                        SessionSwitchRow(
                            label = stringResource(R.string.overlay_adv_telemetry_hud),
                            subtitle = stringResource(R.string.overlay_adv_telemetry_hud_sub),
                            checked = uiState.telemetryHudEnabled,
                            onCheckedChange = onToggleTelemetryHud
                        )
                        ControlCenterDivider()
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            OutlinedButton(
                                onClick = onRequestKeyframe,
                                enabled = uiState.isConnected,
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                shape = RoundedCornerShape(12.dp),
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 48.dp)
                            ) {
                                Text("刷新关键帧", fontSize = 12.5.sp, color = VelaColors.TextPrimary)
                            }
                            OutlinedButton(
                                onClick = onRetryReconnect,
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                shape = RoundedCornerShape(12.dp),
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 48.dp)
                            ) {
                                Text("重新连接", fontSize = 12.5.sp, color = VelaColors.TextPrimary)
                            }
                        }
                    }
                }

                // 4. Collapsible Developer Diagnostics Submenu (contains AX semantic inspect)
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
                                .clickable { devDiagnosticsExpanded = !devDiagnosticsExpanded }
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = "开发者诊断",
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = "链路详情、色彩空间协商与无障碍检查",
                                    fontSize = 11.5.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Icon(
                                imageVector = VelaIcons.ChevronDown,
                                contentDescription = if (devDiagnosticsExpanded) "收起开发者诊断" else "展开开发者诊断",
                                tint = VelaColors.TextSecondary,
                                modifier = Modifier
                                    .size(18.dp)
                                    .rotate(devChevronRotation)
                            )
                        }

                        AnimatedVisibility(
                            visible = devDiagnosticsExpanded,
                            enter = expandVertically(tween(180)) + fadeIn(tween(160)),
                            exit = shrinkVertically(tween(160)) + fadeOut(tween(120))
                        ) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(start = 14.dp, end = 14.dp, bottom = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                ControlCenterDivider()
                                val diagPathPrefix = stringResource(R.string.overlay_diag_path_prefix)
                                val diagColorPrefix = stringResource(R.string.overlay_diag_color_prefix)
                                Text(
                                    text = buildString {
                                        append(diagPathPrefix)
                                        append(pathKind.label)
                                        if (uiState.negotiatedColorPrimaries != null || uiState.negotiatedColorTransfer != null) {
                                            append(diagColorPrefix)
                                            append(uiState.negotiatedColorPrimaries ?: "default")
                                            append("/")
                                            append(uiState.negotiatedColorTransfer ?: "default")
                                            if (hdrBadge != null) {
                                                append(" (")
                                                append(hdrBadge)
                                                append(")")
                                            }
                                        }
                                    },
                                    fontSize = 11.5.sp,
                                    fontFamily = FontFamily.Monospace,
                                    color = VelaColors.TextSecondary
                                )
                                if (!isWindowsHost && uiState.isConnected) {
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
            }
        }
    }
}

@Composable
private fun ControlCenterSubPageHeader(
    title: String,
    onBack: () -> Unit
) {
    val backCd = stringResource(R.string.overlay_cd_back_control_center)
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Box(
            modifier = Modifier
                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                .semantics {
                    contentDescription = backCd
                    role = Role.Button
                }
                .clickable(onClick = onBack),
            contentAlignment = Alignment.Center
        ) {
            Surface(
                color = VelaColors.ElevatedSurface,
                shape = CircleShape,
                border = BorderStroke(0.75.dp, VelaColors.HairlineStrong),
                modifier = Modifier.size(34.dp)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = VelaIcons.ChevronLeft,
                        contentDescription = null,
                        tint = VelaColors.TextPrimary,
                        modifier = Modifier.size(18.dp)
                    )
                }
            }
        }
        Text(
            text = title,
            fontSize = 17.sp,
            fontWeight = FontWeight.SemiBold,
            color = VelaColors.TextPrimary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f)
        )
    }
}

@Composable
private fun ControlCenterNavRow(
    icon: ImageVector,
    title: String,
    summary: String,
    warningBadge: String? = null,
    onClick: () -> Unit
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .velaTvFocusable(shape = RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Icon(
            imageVector = icon,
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
                    text = title,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = VelaColors.TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                if (!warningBadge.isNullOrBlank()) {
                    Surface(
                        color = VelaColors.WarningAmber.copy(alpha = 0.16f),
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(0.75.dp, VelaColors.WarningAmber.copy(alpha = 0.45f))
                    ) {
                        Text(
                            text = warningBadge,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.WarningAmber,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                        )
                    }
                }
            }
            Text(
                text = summary,
                fontSize = 11.5.sp,
                color = VelaColors.TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
        Icon(
            imageVector = VelaIcons.ChevronRight,
            contentDescription = "进入$title",
            tint = VelaColors.TextSecondary,
            modifier = Modifier.size(18.dp)
        )
    }
}

@Composable
private fun ControlCenterDivider() {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(0.75.dp)
            .background(VelaColors.Divider)
    )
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
            .velaTvFocusable(shape = RoundedCornerShape(14.dp))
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
 * system status/navigation bars remain 100% hidden) with real swipe-down-to-dismiss gesture on
 * the top drag handle.
 */
@Composable
fun BoxScope.ImmersiveOledSheet(
    visible: Boolean,
    maxWidth: Dp = 520.dp,
    onDismiss: () -> Unit,
    content: @Composable () -> Unit
) {
    val density = LocalDensity.current
    val dismissDistancePx = with(density) { 88.dp.toPx() }
    val dismissVelocityPx = with(density) { 900.dp.toPx() }
    val currentOnDismiss by rememberUpdatedState(onDismiss)
    var dragOffsetPx by remember { mutableFloatStateOf(0f) }
    var isDragging by remember { mutableStateOf(false) }

    // Only reset drag offset when opening fresh; preserve offset during exit animation so the
    // sheet slides seamlessly off-screen instead of snapping back up first.
    LaunchedEffect(visible) {
        if (visible) {
            dragOffsetPx = 0f
            isDragging = false
        }
    }

    val sheetNestedScroll = remember(dismissDistancePx, dismissVelocityPx) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                val dy = available.y
                if (dy < 0f && dragOffsetPx > 0f && source == NestedScrollSource.UserInput) {
                    isDragging = true
                    val consumedY = dy.coerceAtLeast(-dragOffsetPx)
                    dragOffsetPx = (dragOffsetPx + consumedY).coerceAtLeast(0f)
                    return Offset(0f, consumedY)
                }
                return Offset.Zero
            }

            override fun onPostScroll(
                consumed: Offset,
                available: Offset,
                source: NestedScrollSource
            ): Offset {
                val dy = available.y
                if (dy > 0f && source == NestedScrollSource.UserInput) {
                    isDragging = true
                    dragOffsetPx = (dragOffsetPx + dy).coerceAtLeast(0f)
                    return Offset(0f, dy)
                }
                return Offset.Zero
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                if (dragOffsetPx > 0f) {
                    isDragging = false
                    if (shouldDismissSheetOnDragEnd(
                            dragOffsetPx = dragOffsetPx,
                            velocityPxPerSec = available.y,
                            dismissDistancePx = dismissDistancePx,
                            dismissVelocityPxPerSec = dismissVelocityPx
                        )
                    ) {
                        currentOnDismiss()
                    } else {
                        dragOffsetPx = 0f
                    }
                    return available
                }
                return Velocity.Zero
            }

            override suspend fun onPostFling(consumed: Velocity, available: Velocity): Velocity {
                if (dragOffsetPx > 0f) {
                    isDragging = false
                    if (shouldDismissSheetOnDragEnd(
                            dragOffsetPx = dragOffsetPx,
                            velocityPxPerSec = available.y,
                            dismissDistancePx = dismissDistancePx,
                            dismissVelocityPxPerSec = dismissVelocityPx
                        )
                    ) {
                        currentOnDismiss()
                    } else {
                        dragOffsetPx = 0f
                    }
                    return available
                }
                return Velocity.Zero
            }
        }
    }

    val animatedOffsetPx by animateFloatAsState(
        targetValue = dragOffsetPx,
        animationSpec = tween(durationMillis = if (isDragging) 0 else 180),
        label = "immersiveSheetDragOffset"
    )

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
                .nestedScroll(sheetNestedScroll)
                .graphicsLayer {
                    translationY = animatedOffsetPx.coerceAtLeast(0f)
                }
                .clickable(enabled = false) {}
        ) {
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                // Real swipe-down-to-dismiss drag handle zone (>=48dp touch target + nested scroll)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp)
                        .semantics { contentDescription = "向下滑动关闭面板" }
                        .draggable(
                            orientation = Orientation.Vertical,
                            state = rememberDraggableState { delta ->
                                dragOffsetPx = (dragOffsetPx + delta).coerceAtLeast(0f)
                            },
                            onDragStarted = { isDragging = true },
                            onDragStopped = { velocity ->
                                isDragging = false
                                if (shouldDismissSheetOnDragEnd(
                                        dragOffsetPx = dragOffsetPx,
                                        velocityPxPerSec = velocity,
                                        dismissDistancePx = dismissDistancePx,
                                        dismissVelocityPxPerSec = dismissVelocityPx
                                    )
                                ) {
                                    // Preserve dragOffsetPx through exit animation (reset on next open)
                                    currentOnDismiss()
                                } else {
                                    dragOffsetPx = 0f
                                }
                            }
                        ),
                    contentAlignment = Alignment.Center
                ) {
                    Box(
                        modifier = Modifier
                            .width(40.dp)
                            .height(4.dp)
                            .background(VelaColors.HairlineStrong, RoundedCornerShape(2.dp))
                    )
                }
                content()
            }
        }
    }
}

@Composable
private fun SessionSwitchRow(
    label: String,
    subtitle: String? = null,
    checked: Boolean,
    enabled: Boolean = true,
    onCheckedChange: (Boolean) -> Unit
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (enabled) 1f else 0.52f),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp)
        ) {
            Text(
                text = label,
                fontSize = 13.5.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextPrimary
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    fontSize = 11.5.sp,
                    color = VelaColors.TextSecondary
                )
            }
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
    onSelect: (T) -> Unit,
    statusBadge: String? = null
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Text(
                text = label,
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextSecondary
            )
            if (!statusBadge.isNullOrBlank()) {
                SessionHdr10BadgePill(label = statusBadge)
            }
        }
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
