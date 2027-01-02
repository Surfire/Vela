package app.vela.android

import android.Manifest
import androidx.compose.ui.res.stringResource
import app.vela.android.diagnostics.VelaDiagnosticLog
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Outline
import android.hardware.input.InputManager
import android.media.AudioManager
import android.media.MediaFormat
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.util.Base64
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewOutlineProvider
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import androidx.activity.OnBackPressedCallback
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import app.vela.android.audio.VelaAudioPlayer
import app.vela.android.audio.VelaMicCapture
import app.vela.android.clipboard.VelaClipboardBridge
import app.vela.android.input.PrimitiveInputSink
import app.vela.android.input.GAMEPAD_MAX_SLOTS
import app.vela.android.input.GamepadDeviceDescriptor
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadRumbleCommand
import app.vela.android.input.GamepadRumbleConfig
import app.vela.android.input.GamepadRumbleEngine
import app.vela.android.input.GamepadSnapshot
import app.vela.android.input.GamepadTargetKind
import app.vela.android.input.GesturePreset
import app.vela.android.input.HardwareGamepadBridge
import app.vela.android.input.HardwareGamepadConfig
import app.vela.android.input.HardwareInputMapper
import app.vela.android.input.MappedRemoteAction
import app.vela.android.input.RemoteDesktopGestureAction
import app.vela.android.input.RemoteGestureActionMapper
import app.vela.android.input.StylusTiltConverter
import app.vela.android.input.TouchpadGestureEngine
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.input.VelaImeProxyView
import app.vela.android.input.VoiceCapsuleCommitAction
import app.vela.android.input.decideVoiceCapsuleCommit
import app.vela.android.input.VelaShortcut
import app.vela.android.input.VelaShortcutCodec
import app.vela.android.input.VelaShortcutPrefs
import app.vela.android.input.VsyncInputDispatcher
import app.vela.android.prefs.CustomVirtualDisplayResolution
import app.vela.android.prefs.DeviceFormFactor
import app.vela.android.prefs.HomeHostHierarchy
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.prefs.TargetDisplaySpec
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VelaDisplayProfile
import app.vela.android.prefs.VelaHardwareCapabilities
import app.vela.android.prefs.VelaHostStore
import app.vela.android.prefs.VirtualDisplayResolutionMode
import app.vela.android.security.VelaCredentialVault
import app.vela.android.service.VelaSessionService
import app.vela.android.session.BackgroundResumeProbeTracker
import app.vela.android.session.BiometricAutoUnlockCoordinator
import app.vela.android.session.BiometricTriggerDecision
import app.vela.android.session.BoundedThumbnailCache
import app.vela.android.session.ConnectedGamepadUiItem
import app.vela.android.session.ControlMessageRouter
import app.vela.android.session.DisplaySwitchConfirmation
import app.vela.android.session.FocusBorrowNotice
import app.vela.android.session.HeavyControlMessageKind
import app.vela.android.session.HeavyControlPayloadParser
import app.vela.android.session.ContainerLayoutDisposition
import app.vela.android.session.GeometrySyncTrigger
import app.vela.android.session.HardwareVideoSizeLimits
import app.vela.android.session.HostDirectEndpointsPayload
import app.vela.android.session.HostSessionSlot
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.HostSessionTransport
import app.vela.android.session.ActiveSessionOwnership
import app.vela.android.session.ConnectionLivenessWatchdog
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.ImeStickyModifierChordResolver
import app.vela.android.session.LivenessCheckResult
import app.vela.android.session.LockScreenDecision
import app.vela.android.session.MultiHostSessionHub
import app.vela.android.session.NdkSurfaceFallbackGuard
import app.vela.android.session.ndkRenderedGopStartNs
import app.vela.android.session.NetworkLostAction
import app.vela.android.session.NetworkRoamingAction
import app.vela.android.session.ControlCenterSubPage
import app.vela.android.session.DesktopStateKind
import app.vela.android.session.DesktopStateV2Payload
import app.vela.android.session.LockScreenMode
import app.vela.android.session.NetworkRoamingPolicy
import app.vela.android.session.OrientationChangeVerifier
import app.vela.android.session.RefreshRateConfirmationTracker
import app.vela.android.session.ReturnAllWindowsConfirmationTracker
import app.vela.android.session.RotationCommitResult
import app.vela.android.session.RotationTransitionCoordinator
import app.vela.android.session.OrientationLayoutReconciler
import app.vela.android.session.OrientationVerifyOutcomeKind
import app.vela.android.session.PendingDisplaySwitchTracker
import app.vela.android.session.PendingIncomingFileOffer
import app.vela.android.session.RelayDirectUpgradePolicy
import app.vela.android.session.ResumeProbeDecision
import app.vela.android.session.RfbSocketLivenessTracker
import app.vela.android.session.RfbUnlockStrategy
import app.vela.android.session.SessionBackGuard
import app.vela.android.session.SessionControlParser
import app.vela.android.session.SessionDisconnectClassifier
import app.vela.android.session.SessionInputOwner
import app.vela.android.session.SessionInputOwnerInputs
import app.vela.android.session.SessionInputOwnerTracker
import app.vela.android.session.SessionNewIntentAction
import app.vela.android.session.SessionOrientationGeometry
import app.vela.android.session.SessionOrientationMode
import app.vela.android.session.SessionOverlayStack
import app.vela.android.session.SessionStateStore
import app.vela.android.session.SessionUiState
import app.vela.android.session.SwitchTransitionCoordinator
import app.vela.android.session.SwitchTransitionKind
import app.vela.android.session.SwitchTransitionSnapshot
import app.vela.android.session.ThumbnailKind
import app.vela.android.session.ThumbnailRequestBudget
import app.vela.android.session.ThumbnailRequestBudgeter
import app.vela.android.session.UnlockSessionResponsePayload
import app.vela.android.session.VirtualDisplayOrientationSpec
import app.vela.android.session.VoiceDraftGuard
import app.vela.android.session.WindowsLockUnlockPolicy
import app.vela.android.session.decideSessionNewIntentAction
import app.vela.android.transport.ConnectionPathClassifier
import app.vela.android.transport.ConnectionPathKind
import app.vela.android.transport.ReconnectBackoff
import app.vela.android.transport.UsbAutoSwitchPolicy
import app.vela.android.transport.UsbTransportMode
import app.vela.android.transport.VelaFileTransferUtils
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import app.vela.android.transport.VelaRfbCallback
import app.vela.android.transport.VelaRfbClient
import app.vela.android.ui.DockActionSlot
import app.vela.android.ui.DockHandleAnchor
import app.vela.android.ui.GamepadSettingsSheetContent
import app.vela.android.ui.GestureSettingsSheetContent
import app.vela.android.ui.ImmersiveOledSheet
import app.vela.android.ui.SessionBottomDockBar
import app.vela.android.ui.SessionImeAndVoiceOverlay
import app.vela.android.ui.SessionIncomingFileOfferOverlay
import app.vela.android.ui.SessionLaunchContinuityOverlay
import app.vela.android.ui.SessionMoreSheetContent
import app.vela.android.ui.SessionStatusAndNoticesOverlay
import app.vela.android.ui.SessionTelemetryHudOverlay
import app.vela.android.ui.TvGamepadChordDetector
import app.vela.android.ui.VelaAppSwitcherSheetContent
import app.vela.android.ui.VelaDeviceFormFactor
import app.vela.android.ui.VelaTvFirstConnectHintPill
import app.vela.android.ui.VelaTvMetrics
import app.vela.android.ui.VelaTvSessionControlOverlay
import app.vela.android.ui.WindowSwitcherDisplayPolicy
import app.vela.android.ui.buildQuickSwitcherItems
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaHaptics
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaLockUnlockOverlay
import app.vela.android.ui.VelaShortcutEditorSheetContent
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.VirtualGamepadConfig
import app.vela.android.ui.VirtualGamepadFrame
import app.vela.android.ui.VirtualGamepadOverlay
import app.vela.android.ui.applyVelaImmersiveFullscreen
import app.vela.android.ui.resolveSessionTopStatusInsetDp
import app.vela.android.ui.shouldDisplayConnectedLockOverlay
import app.vela.android.video.FrameSurfacePresenter
import app.vela.android.video.ImeViewportShiftPolicy
import app.vela.android.video.ImeViewportSyncState
import app.vela.android.video.PendingLockedStillBuffer
import app.vela.android.video.PreviewSnapshotTarget
import app.vela.android.video.RemoteCursorOverlayView
import app.vela.android.video.RemotePointerDeltaSpace
import app.vela.android.video.StillFrameGuard
import app.vela.android.video.VideoColorSpaceSpec
import app.vela.android.video.VideoDecodeRouteState
import app.vela.android.video.VideoViewportRect
import app.vela.android.video.applySurfaceFrameRate
import app.vela.android.video.shouldAcceptStillOverlay
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlin.math.roundToInt
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

data class MacWindowItem(
    val windowId: Int,
    val appName: String,
    val bundleId: String,
    val title: String,
    val displayIndex: Int,
    val onVirtual: Boolean
)

/**
 * Computes the Android 10+ (API 29+) `View.systemGestureExclusionRects` list for `SessionActivity`'s
 * video canvas root container.
 *
 * Always returns `emptyList()` across all [GesturePreset] modes so Android 10+ & Chinese ROM
 * horizontal edge-Back gestures are never hijacked on the canvas; localized side-edge exclusion
 * is owned solely by `VirtualGamepadOverlay` on its own Compose controls when explicitly enabled.
 */
internal fun shouldRequestUnbufferedTouchDispatch(
    actionMasked: Int,
    virtualGamepadVisible: Boolean,
    virtualGamepadEditMode: Boolean
): Boolean = actionMasked == MotionEvent.ACTION_DOWN && virtualGamepadVisible && !virtualGamepadEditMode

internal fun computeCanvasSystemGestureExclusionRects(
    preset: GesturePreset,
    virtualGamepadVisible: Boolean
): List<android.graphics.Rect> = when (preset) {
    GesturePreset.MAC_NATIVE,
    GesturePreset.CHORDED_MODIFIER,
    GesturePreset.ONE_HANDED_CAPSULE -> {
        if (!virtualGamepadVisible) emptyList() else emptyList()
    }
}

/**
 * Applies [computeCanvasSystemGestureExclusionRects] to a real Android [View] on API 29+.
 */
internal fun applyCanvasSystemGestureExclusion(
    canvasRoot: View,
    preset: GesturePreset,
    virtualGamepadVisible: Boolean,
    sdkInt: Int = Build.VERSION.SDK_INT
) {
    if (sdkInt < Build.VERSION_CODES.Q || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
    canvasRoot.systemGestureExclusionRects = computeCanvasSystemGestureExclusionRects(
        preset = preset,
        virtualGamepadVisible = virtualGamepadVisible
    )
}

/**
 * Pure JVM-testable pre-dial lifecycle gate ensuring `initiateConnectForSlot` NEVER calls
 * `nativeClient.connectEx` if the Activity or slot was torn down while awaiting serial teardown.
 */
internal object SessionConnectGate {
    fun awaitTeardownAndShouldDial(
        teardownExecutor: ExecutorService,
        timeoutMs: Long = 1500L,
        shouldContinue: () -> Boolean
    ): Boolean {
        if (!shouldContinue()) return false
        try {
            teardownExecutor.submit {}.get(timeoutMs, TimeUnit.MILLISECONDS)
        } catch (_: Throwable) {
        }
        return shouldContinue()
    }
}

/**
 * Pure JVM-testable generation fence preventing stale-generation callbacks from mutating a newer
 * connection attempt on the same host slot.
 */
internal object SlotGenerationGate {
    fun isCurrent(slot: HostSessionSlot<*>?, expectedGeneration: Int): Boolean =
        slot != null && !slot.intentionalDisconnect && slot.connectGeneration == expectedGeneration
}

/**
 * Pure JVM-testable security gate preventing BiometricPrompt callbacks from replaying decrypted
 * passwords after remote unlock, host switch, or Activity teardown, while unconditionally wiping
 * the password `CharArray` whenever delivery is rejected.
 */
internal object BiometricUnlockGate {
    class PromptTarget(private val slot: HostSessionSlot<*>) {
        private val generation = slot.connectGeneration
        private val desktop = slot.desktopStateV2

        fun isCurrent(active: HostSessionSlot<*>?): Boolean {
            if (active !== slot || !SlotGenerationGate.isCurrent(slot, generation)) return false
            if (!WindowsLockUnlockPolicy.isWindowsHost(slot.spec.hostOs)) return true
            val current = slot.desktopStateV2
            return desktop?.sessionId == current?.sessionId && desktop?.desktopEpoch == current?.desktopEpoch
        }
    }

    fun canDeliverUnlockedCredential(
        targetHostId: String,
        targetSlot: HostSessionSlot<*>?,
        activeHostId: String?,
        currentSlotForTarget: HostSessionSlot<*>?,
        isRemoteLockedUi: Boolean,
        intentionalDisconnect: Boolean,
        isFinishing: Boolean,
        isDestroyed: Boolean
    ): Boolean {
        if (intentionalDisconnect || isFinishing || isDestroyed) return false
        if (!isRemoteLockedUi) return false
        if (targetSlot == null || currentSlotForTarget !== targetSlot) return false
        if (!targetSlot.remoteLocked) return false
        if (targetSlot.supportsDesktopStateV2 && targetSlot.protocolExtensionVersion >= 2 &&
            WindowsLockUnlockPolicy.isWindowsHost(targetSlot.spec.hostOs) &&
            !WindowsLockUnlockPolicy.isWinlogonReady(targetSlot.desktopStateV2)
        ) return false
        return activeHostId == targetHostId
    }

    inline fun deliverOrWipe(
        passwordChars: CharArray,
        canDeliver: Boolean,
        onDeliver: (CharArray) -> Unit
    ): Boolean {
        if (!canDeliver) {
            VelaCredentialVault.wipeChars(passwordChars)
            return false
        }
        onDeliver(passwordChars)
        return true
    }
}

/**
 * Pure JVM-testable post-mTLS LAN IP extractor: returns a verified direct LAN IP to persist in
 * `VelaHostStore` ONLY when QUIC mTLS succeeded over a `LAN_DIRECT` endpoint different from
 * [currentLanIp] (never persists P2P, relay, Tailscale, USB loopback, or unauthenticated mDNS).
 */
internal fun extractVerifiedLanIpForPersistence(remoteAddr: String, currentLanIp: String): String? {
    if (ConnectionPathClassifier.classify(remoteAddr) != ConnectionPathKind.LAN_DIRECT) return null
    val verifiedIp = VelaRfbClient.extractVerifiedDirectIp(remoteAddr) ?: return null
    if (verifiedIp == currentLanIp.trim()) return null
    return verifiedIp
}

/**
 * Pure JVM-testable helper computing the pre-TOFU vault key migration pair `(oldKey, newKey)`
 * from the slot's *pre-mutation* LAN IP so post-mTLS LAN IP updates never clobber migrating an
 * existing `lan:<oldIp>` credential to the newly pinned 64-hex TLS fingerprint.
 */
internal fun resolveTofuVaultMigrationKeys(
    previousFingerprint: String,
    previousLanIp: String,
    remoteIp: String,
    hostName: String,
    newFingerprintHex: String,
    updatedLanIp: String
): Pair<String, String>? {
    if (previousFingerprint.isNotBlank() || newFingerprintHex.length != 64) return null
    val previousKey = VelaCredentialVault.resolveHostKey(
        fingerprint = previousFingerprint,
        lanIp = previousLanIp,
        remoteIp = remoteIp,
        hostName = hostName
    )
    val newKey = VelaCredentialVault.resolveHostKey(
        fingerprint = newFingerprintHex,
        lanIp = updatedLanIp,
        remoteIp = remoteIp,
        hostName = hostName
    )
    return previousKey to newKey
}

/**
 * Pure JVM-testable lock-screen UI reconciler when switching to an existing warm-standby host.
 */
internal fun shouldShowRfbUnlockUiForSlot(
    hostOs: String,
    remoteLocked: Boolean,
    screenSharingAvailable: Boolean,
    desktopStateV2: DesktopStateV2Payload? = null,
    hostProtocolExtVersion: Int = 0,
    hostSupportsDesktopStateV2: Boolean = false
): Boolean {
    if (!remoteLocked && desktopStateV2 == null) return false
    return WindowsLockUnlockPolicy.resolveDesktopState(
        hostOs = hostOs,
        desktopState = desktopStateV2,
        legacyLocked = remoteLocked,
        screenSharingAvailable = screenSharingAvailable,
        hostProtocolExtVersion = hostProtocolExtVersion,
        hostSupportsDesktopStateV2 = hostSupportsDesktopStateV2
    ).useMacRfb
}

/**
 * Pure JVM-testable generation-fenced transition preview tracker ensuring switch transition
 * previews dismiss strictly on a real decoded frame from the incoming `(hostId, connectGeneration)`
 * (never comparing against stale outgoing host GOP/frame snapshots).
 */
internal class SwitchTransitionTracker {
    @Volatile
    var isActive: Boolean = false
        private set
    @Volatile
    private var isHostSwitch: Boolean = false
    @Volatile
    private var targetHostId: String = ""
    @Volatile
    private var targetGeneration: Int = 0
    @Volatile
    private var armedAtMs: Long = 0L
    @Volatile
    private var startGopId: Int = -1
    @Volatile
    private var startFrameId: Int = -1
    @Volatile
    private var startW: Int = 0
    @Volatile
    private var startH: Int = 0

    @Synchronized
    fun armHostSwitch(targetHostId: String, targetGeneration: Int, armedAtMs: Long) {
        this.isActive = true
        this.isHostSwitch = true
        this.targetHostId = targetHostId
        this.targetGeneration = targetGeneration
        this.armedAtMs = armedAtMs
        this.startGopId = -1
        this.startFrameId = -1
        this.startW = 0
        this.startH = 0
    }

    @Synchronized
    fun armDisplaySwitch(
        hostId: String,
        generation: Int,
        startGopId: Int,
        startFrameId: Int,
        startW: Int,
        startH: Int,
        armedAtMs: Long
    ) {
        this.isActive = true
        this.isHostSwitch = false
        this.targetHostId = hostId
        this.targetGeneration = generation
        this.armedAtMs = armedAtMs
        this.startGopId = startGopId
        this.startFrameId = startFrameId
        this.startW = startW
        this.startH = startH
    }

    @Synchronized
    fun updateTargetGeneration(hostId: String, generation: Int) {
        if (isActive && targetHostId == hostId) {
            targetGeneration = generation
        }
    }

    @Synchronized
    fun clear() {
        isActive = false
        targetHostId = ""
        targetGeneration = 0
    }

    @Synchronized
    fun onDecodedFrame(
        hostId: String,
        generation: Int,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        isKeyframe: Boolean,
        isFirstFrame: Boolean,
        nowMs: Long
    ): Boolean {
        if (!isActive) return false
        if (hostId != targetHostId || generation != targetGeneration) return false
        val shouldClear = if (isHostSwitch) {
            true
        } else {
            val elapsedMs = (nowMs - armedAtMs).coerceAtLeast(0L)
            val gopOrSizeChanged = (gopId != startGopId && gopId > 0) ||
                (width > 0 && height > 0 && (width != startW || height != startH))
            val progressedFrame = frameId != startFrameId && elapsedMs >= 80L
            isFirstFrame || isKeyframe || gopOrSizeChanged || progressedFrame
        }
        if (shouldClear) {
            clear()
        }
        return shouldClear
    }
}

/**
 * Pure JVM-testable gate restricting automatic `HostDisplaysUpdate` thumbnail warmups to active
 * connected v0.6 slots that lack cached previews, preventing standby / `SetOrientation` bursts.
 */
internal fun shouldAutoWarmupDisplayThumbnails(
    isActiveSlot: Boolean,
    isConnected: Boolean,
    supportsV06: Boolean,
    hostId: String,
    displayIds: List<String>,
    existingPreviewKeys: Set<String>
): Boolean {
    if (!isActiveSlot || !isConnected || !supportsV06 || hostId.isBlank() || displayIds.isEmpty()) {
        return false
    }
    if ("host:$hostId" !in existingPreviewKeys) return true
    return displayIds.any { id -> id.isNotBlank() && "display:$hostId:$id" !in existingPreviewKeys }
}

/**
 * Pure JVM-testable policy gating `SwitchTransitionCoordinator` arming for host-pushed display
 * switches (`HostDisplaysUpdate` / `DisplayChanged` during multi-display auto-follow) so the
 * `SurfaceView` never bounces through stale outgoing aspect ratios (`709x1260 -> 2240x1260 -> 709x1260`),
 * while leaving single-display resize/rotation paths completely untouched.
 */
internal object HostDisplaySwitchTransitionPolicy {
    const val STALE_OUTGOING_FRAME_GUARD_MS: Long = 1_000L

    fun shouldArmForHostDisplaysUpdate(
        isActiveSlot: Boolean,
        isConnected: Boolean,
        hasFirstFrame: Boolean,
        previousActiveDisplayId: String,
        incomingActiveDisplayId: String,
        hasPendingUserSwitch: Boolean,
        transitionAlreadyActive: Boolean
    ): Boolean {
        if (!isActiveSlot || !isConnected || !hasFirstFrame) return false
        if (hasPendingUserSwitch || transitionAlreadyActive) return false
        val prev = previousActiveDisplayId.trim()
        val next = incomingActiveDisplayId.trim()
        return prev.isNotEmpty() && next.isNotEmpty() && prev != next
    }

    fun shouldArmForHostDisplayChanged(
        isActiveSlot: Boolean,
        isConnected: Boolean,
        hasFirstFrame: Boolean,
        displayCount: Int,
        activeDisplayId: String,
        currentWidth: Int,
        currentHeight: Int,
        incomingWidth: Int,
        incomingHeight: Int,
        isLiveAutoFollowing: Boolean,
        transitionAlreadyActive: Boolean,
        activeDisplayIsVirtual: Boolean = false
    ): Boolean {
        if (!isActiveSlot || !isConnected || !hasFirstFrame || transitionAlreadyActive) return false
        val cleanActiveId = activeDisplayId.trim()
        // Single-display hosts, virtual displays, and unresolved display IDs handle dynamic
        // resize/rotation directly without blocking input or holding a display-switch overlay.
        if (displayCount <= 1 ||
            cleanActiveId.isEmpty() ||
            cleanActiveId.equals("virtual", ignoreCase = true) ||
            activeDisplayIsVirtual
        ) {
            return false
        }
        if (currentWidth <= 0 || currentHeight <= 0 || incomingWidth <= 0 || incomingHeight <= 0) return false
        if (currentWidth == incomingWidth && currentHeight == incomingHeight) return false

        // Exact 90-degree orientation transpose (W x H -> H x W) outside Live auto-follow is a
        // same-display rotation, never a multi-display monitor switch — avoid freezing input.
        val isExactTransposeRotation = incomingWidth == currentHeight && incomingHeight == currentWidth
        if (isExactTransposeRotation && !isLiveAutoFollowing) return false

        val orientationFlipped = (incomingWidth >= incomingHeight) != (currentWidth >= currentHeight)
        val prevAspect = currentWidth.toFloat() / currentHeight.toFloat()
        val nextAspect = incomingWidth.toFloat() / incomingHeight.toFloat()
        val aspectDelta = kotlin.math.abs(nextAspect - prevAspect) / prevAspect.coerceAtLeast(0.01f)
        return orientationFlipped || aspectDelta >= 0.12f || isLiveAutoFollowing
    }

    fun isStaleOutgoingFrameDuringDisplaySwitch(
        switchSnap: SwitchTransitionSnapshot?,
        pendingTargetSize: Pair<Int, Int>?,
        frameWidth: Int,
        frameHeight: Int,
        nowMs: Long
    ): Boolean {
        if (switchSnap == null || !switchSnap.active || switchSnap.kind != SwitchTransitionKind.DISPLAY_SWITCH) {
            return false
        }
        val (targetW, targetH) = pendingTargetSize ?: return false
        if (frameWidth <= 0 || frameHeight <= 0 || targetW <= 0 || targetH <= 0) return false
        if (switchSnap.baselineWidth <= 0 || switchSnap.baselineHeight <= 0) return false
        if (targetW == switchSnap.baselineWidth && targetH == switchSnap.baselineHeight) return false
        val elapsedMs = (nowMs - switchSnap.armedAtMs).coerceAtLeast(0L)
        if (elapsedMs >= STALE_OUTGOING_FRAME_GUARD_MS) return false
        return frameWidth == switchSnap.baselineWidth && frameHeight == switchSnap.baselineHeight
    }
}

/**
 * Pure JVM-testable held hardware keyboard & mouse button tracker guaranteeing synthetic key-up
 * and button-up events are flushed strictly to the outgoing host BEFORE slot switches, focus loss,
 * or Activity stop.
 */
internal class HeldHardwareInputTracker {
    private val heldKeys = LinkedHashSet<Int>()
    private val heldMouseButtons = LinkedHashMap<String, Boolean>()

    @Synchronized
    fun onKeyEvent(macKeycode: Int, down: Boolean) {
        if (down) {
            heldKeys.add(macKeycode)
        } else {
            heldKeys.remove(macKeycode)
        }
    }

    @Synchronized
    fun onMouseButtonEvent(button: String, down: Boolean, useCurrentPos: Boolean) {
        if (button.isBlank()) return
        if (down) {
            heldMouseButtons[button] = useCurrentPos
        } else {
            heldMouseButtons.remove(button)
        }
    }

    @Synchronized
    fun flushAll(
        cursorXNorm: Float,
        cursorYNorm: Float,
        sendKeyUp: (macKeycode: Int) -> Unit,
        sendMouseUp: (xNorm: Float, yNorm: Float, button: String, useCurrentPos: Boolean) -> Unit
    ) {
        if (heldKeys.isEmpty() && heldMouseButtons.isEmpty()) return
        val nonModifiers = ArrayList<Int>(heldKeys.size)
        val modifiers = ArrayList<Int>(4)
        for (code in heldKeys) {
            if (code in MODIFIER_MAC_KEYCODES) modifiers.add(code) else nonModifiers.add(code)
        }
        val buttons = ArrayList<Pair<String, Boolean>>(heldMouseButtons.size)
        for ((btn, useCur) in heldMouseButtons) {
            buttons.add(btn to useCur)
        }
        heldKeys.clear()
        heldMouseButtons.clear()

        for (code in nonModifiers) {
            sendKeyUp(code)
        }
        for (code in modifiers) {
            sendKeyUp(code)
        }
        for ((btn, useCur) in buttons) {
            sendMouseUp(cursorXNorm, cursorYNorm, btn, useCur)
        }
    }

    @Synchronized
    fun clear() {
        heldKeys.clear()
        heldMouseButtons.clear()
    }

    @Synchronized
    fun hasHeldInputs(): Boolean = heldKeys.isNotEmpty() || heldMouseButtons.isNotEmpty()

    companion object {
        private val MODIFIER_MAC_KEYCODES = setOf(54, 55, 56, 57, 58, 59, 60, 61, 62, 63)
    }
}

/**
 * Pure JVM-testable generation fence binding each `VelaMicCapture` instance to its originating
 * `(hostId, client)` so delayed `onStateChanged(true)` callbacks after stop/host switch can NEVER
 * flip UI state or emit `AudioMicControl(true)` to a newly switched host, while `read < 0` errors
 * still reliably emit `AudioMicControl(false)` to the originating client.
 */
internal class MicSessionCallbackFence<C> {
    data class BoundToken<C>(
        val generation: Long,
        val hostId: String,
        val client: C
    )

    private val generationCounter = AtomicLong(0L)
    @Volatile
    private var activeToken: BoundToken<C>? = null

    @Synchronized
    fun begin(hostId: String, client: C): BoundToken<C> {
        val token = BoundToken(
            generation = generationCounter.incrementAndGet(),
            hostId = hostId,
            client = client
        )
        activeToken = token
        return token
    }

    @Synchronized
    fun invalidate(): BoundToken<C>? {
        generationCounter.incrementAndGet()
        val prev = activeToken
        activeToken = null
        return prev
    }

    fun isCurrent(token: BoundToken<C>): Boolean =
        generationCounter.get() == token.generation && activeToken === token

    fun handleStateChanged(
        token: BoundToken<C>,
        active: Boolean,
        errorMessage: String?,
        isHostActive: (String) -> Boolean,
        isHostConnected: (String) -> Boolean,
        onUpdateUiMicEnabled: (Boolean) -> Unit,
        onSendMicControl: (C, Boolean) -> Unit,
        onShowActiveBadge: () -> Unit,
        onShowErrorToast: (String) -> Unit
    ) {
        val current = isCurrent(token)
        if (active) {
            if (!current || !isHostActive(token.hostId) || !isHostConnected(token.hostId)) {
                return
            }
            onUpdateUiMicEnabled(true)
            onSendMicControl(token.client, true)
            onShowActiveBadge()
            return
        }
        if (current) {
            onUpdateUiMicEnabled(false)
        }
        if (!errorMessage.isNullOrBlank()) {
            if (isHostConnected(token.hostId)) {
                onSendMicControl(token.client, false)
            }
            if (isHostActive(token.hostId)) {
                onShowErrorToast(errorMessage)
            }
        }
    }
}

internal data class HostTransferKey(
    val hostId: String,
    val transferId: Long
)

internal data class PendingOutgoingFile(
    val hostId: String,
    val transferId: Long,
    val filename: String,
    val tempFile: File,
    val sizeBytes: Long,
    var accepted: Boolean = false
)

internal class FileSizeLimitExceededException(val maxBytes: Long) :
    IllegalStateException("文件超过 ${maxBytes / (1024L * 1024L)} MB 限制")

/**
 * Streams bytes from [input] into [output] while computing SHA-256 and strictly aborting if the
 * stream exceeds [maxBytes] (default 512 MiB) BEFORE writing excess bytes to flash storage.
 */
internal fun copyAndHashWithCap(
    input: InputStream,
    output: OutputStream,
    maxBytes: Long = SessionActivity.MAX_INCOMING_FILE_BYTES
): Pair<Long, String> {
    val digest = MessageDigest.getInstance("SHA-256")
    val buffer = ByteArray(64 * 1024)
    var total = 0L
    while (true) {
        val n = input.read(buffer)
        if (n <= 0) break
        if (total + n > maxBytes) {
            throw FileSizeLimitExceededException(maxBytes)
        }
        digest.update(buffer, 0, n)
        output.write(buffer, 0, n)
        total += n
    }
    output.flush()
    val hashBytes = digest.digest()
    val hexChars = "0123456789abcdef"
    val hex = StringBuilder(hashBytes.size * 2)
    for (b in hashBytes) {
        val v = b.toInt() and 0xFF
        hex.append(hexChars[v ushr 4])
        hex.append(hexChars[v and 0x0F])
    }
    return total to hex.toString()
}

internal fun formatReceivedFileToast(
    displayName: String,
    sizeBytes: Long,
    exportedToPublicDownloads: Boolean,
    fallbackPath: String
): String {
    val sizeLabel = if (sizeBytes > 0L) {
        " (${VelaFileTransferUtils.formatByteSize(sizeBytes)})"
    } else {
        ""
    }
    return if (exportedToPublicDownloads) {
        "已接收：$displayName$sizeLabel · Downloads/Vela"
    } else {
        "保存到下载目录失败：$displayName$sizeLabel · 暂存于 $fallbackPath"
    }
}

internal fun formatReceivedFileToast(
    context: Context,
    displayName: String,
    sizeBytes: Long,
    exportedToPublicDownloads: Boolean,
    fallbackPath: String
): String {
    val sizeLabel = if (sizeBytes > 0L) {
        " (${VelaFileTransferUtils.formatByteSize(sizeBytes)})"
    } else {
        ""
    }
    return if (exportedToPublicDownloads) {
        context.getString(R.string.session_file_received_downloads_format, displayName, sizeLabel)
    } else {
        context.getString(R.string.session_file_received_saved_format, displayName, sizeLabel, fallbackPath)
    }
}

internal sealed class FileProgressOutcome {
    data class Failed(val error: String) : FileProgressOutcome()
    data class Completed(val outgoing: PendingOutgoingFile?) : FileProgressOutcome()
    data class InProgress(val banner: String) : FileProgressOutcome()
    data object NoOp : FileProgressOutcome()
}

/**
 * Pure JVM-testable multi-host file transfer state registry keyed strictly by `(hostId, transferId)`.
 * Ensures standby-host `FileOffer`/`FileResponse`/`FileProgress` and disconnects never leak
 * cacheDir temp files or misattribute banners/offers across hosts, and treats intermediate
 * `FileProgress(done = false)` strictly as banner progress updates.
 */
internal class MultiHostFileTransferRegistry {
    private val pendingOutgoing = ConcurrentHashMap<HostTransferKey, PendingOutgoingFile>()
    private val acceptedIncoming = ConcurrentHashMap<HostTransferKey, PendingIncomingFileOffer>()
    private val pendingIncomingOfferByHost = ConcurrentHashMap<String, PendingIncomingFileOffer>()
    private val bannerByHost = ConcurrentHashMap<String, String>()
    private val autoAcceptGenerationByHost = ConcurrentHashMap<String, Int>()

    fun allowSessionAutoAccept(hostId: String, generation: Int) {
        autoAcceptGenerationByHost[hostId] = generation
    }

    fun shouldAutoAccept(hostId: String, generation: Int, globallyEnabled: Boolean): Boolean =
        globallyEnabled || autoAcceptGenerationByHost[hostId] == generation

    fun registerOutgoing(entry: PendingOutgoingFile) {
        pendingOutgoing[HostTransferKey(entry.hostId, entry.transferId)] = entry
    }

    fun getOutgoing(hostId: String, transferId: Long): PendingOutgoingFile? =
        pendingOutgoing[HostTransferKey(hostId, transferId)]

    fun removeOutgoingAndDeleteTemp(hostId: String, transferId: Long): PendingOutgoingFile? {
        val removed = pendingOutgoing.remove(HostTransferKey(hostId, transferId))
        removed?.tempFile?.delete()
        return removed
    }

    fun hasTransfer(hostId: String, transferId: Long): Boolean {
        val key = HostTransferKey(hostId, transferId)
        return pendingOutgoing.containsKey(key) || acceptedIncoming.containsKey(key) ||
            pendingIncomingOfferByHost[hostId]?.transferId == transferId
    }

    fun putAcceptedIncoming(hostId: String, offer: PendingIncomingFileOffer) {
        acceptedIncoming[HostTransferKey(hostId, offer.transferId)] = offer
    }

    fun removeAcceptedIncoming(hostId: String, transferId: Long): PendingIncomingFileOffer? =
        acceptedIncoming.remove(HostTransferKey(hostId, transferId))

    fun setPendingIncomingOffer(hostId: String, offer: PendingIncomingFileOffer?): PendingIncomingFileOffer? {
        return if (offer == null) {
            pendingIncomingOfferByHost.remove(hostId)
        } else {
            pendingIncomingOfferByHost.put(hostId, offer)
        }
    }

    fun getPendingIncomingOffer(hostId: String): PendingIncomingFileOffer? =
        pendingIncomingOfferByHost[hostId]

    fun claimPendingIncomingOffer(hostId: String, offer: PendingIncomingFileOffer): Boolean {
        val pending = pendingIncomingOfferByHost[hostId]
        return pending === offer && pendingIncomingOfferByHost.remove(hostId, offer)
    }

    fun setBanner(hostId: String, banner: String?) {
        if (banner == null) {
            bannerByHost.remove(hostId)
        } else {
            bannerByHost[hostId] = banner
        }
    }

    fun getBanner(hostId: String): String? = bannerByHost[hostId]

    fun onFileResponseRejected(hostId: String, transferId: Long): PendingOutgoingFile? {
        val removed = removeOutgoingAndDeleteTemp(hostId, transferId)
        if (removed != null) {
            bannerByHost.remove(hostId)
        }
        return removed
    }

    fun onFileProgress(
        hostId: String,
        transferId: Long,
        bytesDone: Long,
        totalBytes: Long,
        done: Boolean,
        error: String,
        defaultFileLabel: String = "文件",
        formatProgressBanner: (String, Long) -> String = { label, pct -> "传输中 $label · $pct%" },
        formatUnconfirmedBanner: (String) -> String = { filename -> "对方保存未确认：$filename" },
        sizeMismatchError: String = "回执大小不符"
    ): FileProgressOutcome {
        val key = HostTransferKey(hostId, transferId)
        val outgoing = pendingOutgoing[key]?.takeIf { it.accepted }
        val incoming = acceptedIncoming[key]
        if (outgoing == null && incoming == null) return FileProgressOutcome.NoOp
        if (error.isNotEmpty()) {
            pendingOutgoing.remove(key)?.tempFile?.delete()
            acceptedIncoming.remove(key)
            bannerByHost.remove(hostId)
            return FileProgressOutcome.Failed(error)
        }
        // Legacy senders report done before the receiver commits the file.
        if (done && outgoing == null) return FileProgressOutcome.NoOp
        if (outgoing != null && (done || bytesDone == totalBytes)) {
            outgoing.tempFile.delete()
            if (bytesDone != outgoing.sizeBytes || totalBytes != outgoing.sizeBytes) {
                pendingOutgoing.remove(key)
                bannerByHost.remove(hostId)
                return FileProgressOutcome.Failed(sizeMismatchError)
            }
            if (done) {
                pendingOutgoing.remove(key)
                bannerByHost.remove(hostId)
                return FileProgressOutcome.Completed(outgoing)
            }
            val banner = formatUnconfirmedBanner(outgoing.filename)
            bannerByHost[hostId] = banner
            return FileProgressOutcome.InProgress(banner)
        }
        if (totalBytes > 0L) {
            val pct = ((bytesDone * 100L) / totalBytes).coerceIn(0L, 100L)
            val label = outgoing?.filename
                ?: incoming?.filename
                ?: defaultFileLabel
            val banner = formatProgressBanner(label, pct)
            bannerByHost[hostId] = banner
            return FileProgressOutcome.InProgress(banner)
        }
        return FileProgressOutcome.NoOp
    }

    fun cleanupHost(hostId: String): Boolean {
        var interrupted = false
        val outIter = pendingOutgoing.entries.iterator()
        while (outIter.hasNext()) {
            val entry = outIter.next()
            if (entry.key.hostId == hostId) {
                interrupted = true
                entry.value.tempFile.delete()
                outIter.remove()
            }
        }
        val inIter = acceptedIncoming.entries.iterator()
        while (inIter.hasNext()) {
            val entry = inIter.next()
            if (entry.key.hostId == hostId) {
                interrupted = true
                inIter.remove()
            }
        }
        pendingIncomingOfferByHost.remove(hostId)
        bannerByHost.remove(hostId)
        autoAcceptGenerationByHost.remove(hostId)
        return interrupted
    }

    fun cleanupAll() {
        for (pending in pendingOutgoing.values) {
            pending.tempFile.delete()
        }
        pendingOutgoing.clear()
        acceptedIncoming.clear()
        pendingIncomingOfferByHost.clear()
        bannerByHost.clear()
        autoAcceptGenerationByHost.clear()
    }
}

/**
 * Pure JVM-testable helper preserving `orientationLocked` across auto-reconnects / `Hello`.
 */
internal fun resolveConnectDisplaySpec(
    deviceSpec: TargetDisplaySpec,
    orientationLocked: Boolean,
    lockedIsPortrait: Boolean,
    lastSyncedVirtualSpec: VirtualDisplayOrientationSpec?
): TargetDisplaySpec {
    if (!orientationLocked) return deviceSpec
    if (lastSyncedVirtualSpec != null &&
        lastSyncedVirtualSpec.isPortrait == lockedIsPortrait &&
        lastSyncedVirtualSpec.pixelWidth > 0 &&
        lastSyncedVirtualSpec.pixelHeight > 0
    ) {
        return deviceSpec.copy(
            pixelWidth = lastSyncedVirtualSpec.pixelWidth,
            pixelHeight = lastSyncedVirtualSpec.pixelHeight,
            scale = lastSyncedVirtualSpec.scale,
            isPortrait = lockedIsPortrait
        )
    }
    if (deviceSpec.isPortrait != lockedIsPortrait) {
        return deviceSpec.copy(
            pixelWidth = deviceSpec.pixelHeight,
            pixelHeight = deviceSpec.pixelWidth,
            isPortrait = lockedIsPortrait
        )
    }
    return deviceSpec
}

/**
 * Pure JVM-testable post-`HelloAck` preference synchronizer explicitly sending `colorMode`
 * (including `"auto"`), `targetRefreshHz`, and `displayPlacement` so offline preference changes
 * always take effect over any host-saved `WorkspaceProfile`.
 */
internal fun syncPreferencesAfterHelloAck(
    colorMode: String,
    targetRefreshHz: Int,
    displayPlacement: String,
    sendVideoQuality: (String) -> Boolean,
    sendRefreshRate: (Int) -> Boolean,
    sendDisplayPlacement: (String) -> Boolean
) {
    sendVideoQuality(colorMode)
    sendRefreshRate(targetRefreshHz)
    sendDisplayPlacement(displayPlacement)
}

internal const val VIRTUAL_GAMEPAD_WIRE_NAME: String = "Vela Virtual Gamepad"

/**
 * Pure JVM-testable foreground boundary for host gamepad attachment (`syncAllActiveGamepadsToHost`):
 * background/screen-off reconnects must NEVER attach a ViGEmBus Xbox360 gamepad on the host.
 */
internal fun shouldSyncGamepadsToHost(isForeground: Boolean): Boolean = isForeground

/**
 * Pure JVM-testable foreground boundary for ultra-low-latency video playout mode (`ull=true`):
 * background/screen-off sessions must NEVER leave `ull=true` armed.
 */
internal fun shouldEnableVideoUltraLowLatency(
    isForeground: Boolean,
    gamepadActive: Boolean,
    relativeMouseForced: Boolean
): Boolean = isForeground && (gamepadActive || relativeMouseForced)

/**
 * Pure JVM-testable local audio player mute boundary:
 * - While Activity is stopped in background / screen-off (`isActivityInBackground == true`),
 *   local audio playback is strictly muted even if `slotAudioEnabled == true`.
 * - Split-screen / PiP only fires `onPause()` (never `onStop()`), keeping `isActivityInBackground`
 *   `false` so audio continues seamlessly via `VelaAudioPlayer`.
 */
internal fun shouldMuteLocalAudioPlayer(
    isActivityInBackground: Boolean,
    slotAudioEnabled: Boolean
): Boolean = isActivityInBackground || !slotAudioEnabled

/**
 * Pure JVM-testable wake-recovery boundary for `onStart()` returning from background/screen-off:
 * When the `Surface` remained valid across screen-off (`surfaceDestroyed()` never ran), Windows
 * may have torn down capture after its 30s warm-pause grace. Arming `awaitingSurfaceResumeFrame`
 * + resume retries + first-frame watchdog ensures an early/dropped `RequestKeyframe` (or failed
 * unpause control packet) recovers cleanly instead of stalling on a stale frame.
 */
internal fun shouldArmBackgroundResumeFrameRecovery(
    resumedVideoFromBackground: Boolean,
    stillPausedByBackground: Boolean,
    isConnected: Boolean,
    helloAcked: Boolean,
    keepLiveStream: Boolean,
    isMacLocked: Boolean
): Boolean =
    (resumedVideoFromBackground || stillPausedByBackground) &&
        isConnected &&
        helloAcked &&
        keepLiveStream &&
        !isMacLocked

/**
 * Pure JVM-testable baseline decoded frame counter seed for `startNdkTelemetryPolling(...)` when
 * waking on a preserved `Surface` (`armResumeRecovery == true`): seeding `lastDecoded` from the
 * pre-resume `stats[0]` snapshot prevents the very first poll from mistaking a stale pre-background
 * decoded frame count for a fresh post-resume IDR and prematurely disarming wake recovery.
 */
internal fun resolveNdkTelemetryInitialDecodedCount(
    armResumeRecovery: Boolean,
    preResumeDecodedCount: Long
): Long = if (armResumeRecovery) preResumeDecodedCount.coerceAtLeast(0L) else 0L

/**
 * Pure JVM-testable deterministic virtual gamepad slot allocator: picks the lowest free slot
 * in `0..3` not currently occupied by any connected physical hardware gamepad.
 */
internal fun resolveVirtualGamepadSlot(occupiedHardwareSlots: Set<Int>): Int? =
    (0 until GAMEPAD_MAX_SLOTS).firstOrNull { it !in occupiedHardwareSlots }

/**
 * Pure JVM-testable host target resolver for the on-screen virtual gamepad:
 * `AUTO` picks `Xbox360` while explicit `XBOX_360` / `DUALSHOCK_4` overrides apply live.
 */
internal fun resolveVirtualGamepadTargetKind(mode: GamepadEmulationMode): GamepadTargetKind =
    when (mode) {
        GamepadEmulationMode.DUALSHOCK_4 -> GamepadTargetKind.DUALSHOCK_4
        GamepadEmulationMode.AUTO,
        GamepadEmulationMode.XBOX_360 -> GamepadTargetKind.XBOX_360
    }

internal data class HardwareSlotAnnouncementResult(
    val collidedWithVirtual: Boolean,
    val nextVirtualGamepadSlot: Int?,
    val virtualGamepadPausedFull: Boolean,
    val resetVirtualGamepad: Boolean
)

/**
 * Pure JVM-testable coordinator for announcing a newly added/discovered hardware gamepad on
 * [hardwareSlot]. If [activeVirtualGamepadSlot] occupied [hardwareSlot], stops rumble, sends a
 * reliable neutral frame on [hardwareSlot], requests a virtual-pad UI/engine reset, migrates the
 * virtual pad to the next free slot, and unconditionally announces the hardware `GamepadConnect`
 * on the reclaimed [hardwareSlot] (even though that slot was previously in [announcedHostGamepadSlots]).
 */
internal fun announceHardwareGamepadSlotWithVirtualMigration(
    hardwareSlot: Int,
    hardwareDescriptor: GamepadDeviceDescriptor,
    occupiedHardwareSlots: Set<Int>,
    virtualGamepadVisible: Boolean,
    activeVirtualGamepadSlot: Int?,
    emulationMode: GamepadEmulationMode,
    isConnected: Boolean,
    announcedHostGamepadSlots: MutableSet<Int>,
    stopSlotRumble: (Int) -> Unit,
    sendNeutralState: (GamepadSnapshot) -> Unit,
    sendGamepadConnect: (slot: Int, kind: GamepadTargetKind, name: String) -> Unit,
    forceAnnounceHardware: Boolean = false
): HardwareSlotAnnouncementResult {
    val collidedWithVirtual = activeVirtualGamepadSlot == hardwareSlot
    var nextVirtualSlot = activeVirtualGamepadSlot
    var virtualPausedFull = false
    var shouldResetVirtual = false

    if (collidedWithVirtual) {
        stopSlotRumble(hardwareSlot)
        if (isConnected) {
            sendNeutralState(GamepadSnapshot.neutral(hardwareSlot))
        }
        shouldResetVirtual = true
        if (virtualGamepadVisible) {
            val migratedSlot = resolveVirtualGamepadSlot(occupiedHardwareSlots)
            nextVirtualSlot = migratedSlot
            if (migratedSlot != null) {
                if (isConnected) {
                    sendGamepadConnect(
                        migratedSlot,
                        resolveVirtualGamepadTargetKind(emulationMode),
                        VIRTUAL_GAMEPAD_WIRE_NAME
                    )
                    announcedHostGamepadSlots.add(migratedSlot)
                }
            } else {
                virtualPausedFull = true
            }
        } else {
            nextVirtualSlot = null
        }
    }

    if (isConnected && (forceAnnounceHardware || collidedWithVirtual || hardwareSlot !in announcedHostGamepadSlots)) {
        sendGamepadConnect(
            hardwareSlot,
            hardwareDescriptor.defaultTargetKind(emulationMode),
            hardwareDescriptor.name
        )
        announcedHostGamepadSlots.add(hardwareSlot)
    }

    return HardwareSlotAnnouncementResult(
        collidedWithVirtual = collidedWithVirtual,
        nextVirtualGamepadSlot = nextVirtualSlot,
        virtualGamepadPausedFull = virtualPausedFull,
        resetVirtualGamepad = shouldResetVirtual
    )
}

/**
 * Pure JVM-testable helper for disconnecting all announced host gamepads (e.g. host switch,
 * pause/stop, or disconnect). Resets [hardwareGamepadBridge] without going through gated UI
 * snapshot callbacks and ALWAYS sends a reliable neutral snapshot directly via [sendNeutralState]
 * for every slot in [announcedHostGamepadSlots] BEFORE [sendGamepadDisconnect].
 */
internal fun disconnectAnnouncedGamepadsDirect(
    hardwareGamepadBridge: HardwareGamepadBridge?,
    announcedHostGamepadSlots: MutableSet<Int>,
    sendDisconnectControl: Boolean,
    sendNeutralState: (GamepadSnapshot) -> Unit,
    sendGamepadDisconnect: (Int) -> Unit
) {
    hardwareGamepadBridge?.resetAllSlots(notifyCallback = false)
    val slotsToDisconnect = announcedHostGamepadSlots.toList()
    announcedHostGamepadSlots.clear()
    if (!sendDisconnectControl) return
    for (slot in slotsToDisconnect) {
        sendNeutralState(GamepadSnapshot.neutral(slot))
        sendGamepadDisconnect(slot)
    }
}

/**
 * Pure JVM-testable helper for flushing active hardware and virtual gamepads to neutral before
 * lifecycle, focus-loss, or host-switch transitions, deliberately bypassing any
 * `isSwitchTransitionBlockingInput()` input gate.
 */
internal fun flushActiveGamepadsToNeutralDirect(
    hardwareGamepadBridge: HardwareGamepadBridge?,
    isConnected: Boolean,
    activeVirtualGamepadSlot: Int?,
    announcedHostGamepadSlots: Set<Int>,
    sendNeutralState: (GamepadSnapshot) -> Unit
): List<Int> {
    val resetHardwareSnapshots = hardwareGamepadBridge?.resetAllSlots(notifyCallback = false).orEmpty()
    if (!isConnected) return emptyList()
    val neutralSlots = LinkedHashSet<Int>(resetHardwareSnapshots.size + 1)
    for (emitted in resetHardwareSnapshots) {
        neutralSlots.add(emitted.snapshot.slot)
    }
    if (activeVirtualGamepadSlot != null && activeVirtualGamepadSlot in announcedHostGamepadSlots) {
        neutralSlots.add(activeVirtualGamepadSlot)
    }
    for (slot in neutralSlots) {
        sendNeutralState(GamepadSnapshot.neutral(slot))
    }
    return neutralSlots.toList()
}

class SessionActivity : FragmentActivity() {
    companion object {
        const val EXTRA_EPHEMERAL_LAN_HINTS = "ephemeral_lan_hints"
        const val EXTRA_GLOBAL_IPV6S = "global_ipv6s"
        internal const val ACTION_USB_STATE = "android.hardware.usb.action.USB_STATE"
        internal const val EXTRA_USB_CONNECTED = "connected"
        internal const val ORIENTATION_SYNC_DEBOUNCE_MS = 30L
        internal const val GEOMETRY_RESIZE_DEBOUNCE_MS = 250L
        internal const val UNLOCK_RETRY_WATCHDOG_MS = 5500L
        internal const val MAC_AUTO_BIOMETRIC_DELAY_MS = 180L
        internal const val WINDOWS_AUTO_BIOMETRIC_DELAY_MS = 220L
        internal const val WINDOWS_UNLOCK_FALLBACK_RETURN_DELAY_MS = 180L
        internal const val MAX_INCOMING_FILE_BYTES: Long = 512L * 1024L * 1024L
        internal const val STANDBY_KEEPALIVE_INTERVAL_MS = 15_000L
        internal const val SWITCH_TRANSITION_TIMEOUT_MS = 3_000L
        internal const val SWITCH_SPINNER_DELAY_MS = 280L
        internal const val FIRST_FRAME_WATCHDOG_TIMEOUT_MS = 4_500L
        internal const val DISPLAY_THUMBNAIL_WARMUP_DELAY_MS = 1_200L
        internal const val ORIENTATION_ESCALATE_DELAY_MS = 450L
        internal const val ORIENTATION_VERIFY_DELAY_MS = 1_200L
        internal const val ACTIVE_HEARTBEAT_PING_INTERVAL_MS = ConnectionLivenessWatchdog.HEARTBEAT_INTERVAL_MS
        internal const val CLIENT_MEDIA_TELEMETRY_INTERVAL_MS = 5_000L
        internal const val REMOTE_INPUT_UI_SYNC_MIN_INTERVAL_MS = 250L

        /**
         * Serial teardown coordinator preventing unawaited `onDestroy()` socket/handle teardown
         * from racing with a subsequent `SessionActivity` connection on rapid exit + relaunch.
         */
        private val sessionTeardownExecutor = Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "vela-session-teardown").apply { isDaemon = true }
        }

        /**
         * Dedicated daemon executor for non-blocking preview JPEG persistence, strictly isolated
         * from [sessionTeardownExecutor] so exit teardown never blocks on disk or JPEG encoding.
         */
        private val previewPersistExecutor = Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "vela-preview-persist").apply { isDaemon = true }
        }
    }

    /**
     * Thread-safe swappable [HostSessionTransport] enabling atomic Make-Before-Break standby
     * roaming cutovers: the live session keeps owning `SurfaceView` and audio while a standby
     * [VelaNativeClient] dials, handshakes (`HelloAck`), and receives its first keyframe.
     */
    private class SwappableVelaNativeTransport(
        initialClient: VelaNativeClient
    ) : HostSessionTransport<Surface> {
        @Volatile
        var activeClient: VelaNativeClient = initialClient
            private set

        fun swapClient(nextClient: VelaNativeClient): VelaNativeClient {
            val prev = activeClient
            activeClient = nextClient
            return prev
        }

        override fun attachVideoSurface(surface: Surface): Boolean = activeClient.attachVideoSurface(surface)
        override fun detachVideoSurface() = activeClient.detachVideoSurface()
        override fun sendVideoStreamControl(paused: Boolean): Boolean = activeClient.sendVideoStreamControl(paused)
        override fun sendDisplayTarget(target: String): Boolean = activeClient.sendDisplayTarget(target)
        override fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean =
            activeClient.sendOrientation(portrait, width, height, scale)
        override fun requestDisplayThumbnails(maxWidth: Int, maxHeight: Int): Boolean =
            activeClient.requestDisplayThumbnails(maxWidth, maxHeight)
        override fun sendAudioControl(enabled: Boolean): Boolean = activeClient.sendAudioControl(enabled)
        override fun sendAudioMicControl(micEnabled: Boolean): Boolean = activeClient.sendAudioMicControl(micEnabled)
        override fun requestKeyframe(): Boolean = activeClient.requestKeyframe()
        override fun sendPing(tsUs: Long): Boolean = activeClient.sendPing(tsUs)
        override fun sendDisconnect(): Boolean = activeClient.sendDisconnect()
        override fun disconnect() = activeClient.disconnect()
        override fun closePermanently() = activeClient.closePermanently()
    }

    private fun HostSessionSlot<Surface>.effectiveNativeClient(): VelaNativeClient? =
        (transport as? SwappableVelaNativeTransport)?.activeClient ?: nativeClient

    private data class StandbyRoamKeyframe(
        val gopId: Int,
        val frameId: Int,
        val ptsUs: Long,
        val width: Int,
        val height: Int,
        val codec: Int,
        val flags: Int,
        val payload: ByteArray
    )

    private class ActiveStandbyRoam(
        val attemptId: Long,
        val hostId: String,
        val baseGeneration: Int,
        val label: String,
        val fallbackToStandardOnFailure: Boolean,
        val standbyClient: VelaNativeClient
    ) {
        @Volatile var remoteAddr: String = ""
        @Volatile var fingerprintHex: String = ""
        @Volatile var helloAcked: Boolean = false
        @Volatile var oldSessionClosedDuringDial: Boolean = false
        val promoted = AtomicBoolean(false)
        val cancelled = AtomicBoolean(false)
        val controlLock = Any()
        val bufferedControlJsons = ArrayList<String>(4)
        var timeoutRunnable: Runnable? = null
    }

    private var makeBeforeBreakAttemptSeq: Long = 0L
    @Volatile
    private var activeStandbyRoam: ActiveStandbyRoam? = null

    private val mainHandler = Handler(Looper.getMainLooper())
    private val sessionHub = MultiHostSessionHub<Surface>(
        isSurfaceValid = { it.isValid },
        transportFactory = {
            val native = VelaNativeClient()
            SwappableVelaNativeTransport(native) to native
        }
    )
    private val detachedNoopClient = VelaNativeClient()
    private val client: VelaNativeClient
        get() = sessionHub.activeSlot?.effectiveNativeClient() ?: detachedNoopClient
    private val rfbClient = VelaRfbClient()
    private val slotReconnectRunnables = HashMap<String, Runnable>()
    private val displayThumbnailWarmupRunnables = HashMap<String, Runnable>()
    private var standbyKeepaliveJob: Job? = null
    private var collapsedHandlePortraitAnchor by mutableStateOf(DockHandleAnchor())
    private var collapsedHandleLandscapeAnchor by mutableStateOf(DockHandleAnchor())

    private inner class StandbyRoamCallback(
        private val standby: ActiveStandbyRoam
    ) : VelaNativeCallback {
        @Volatile
        var promotedCallback: SlotNativeCallback? = null

        override fun onConnected(remoteAddr: String, fingerprintHex: String) {
            promotedCallback?.let { it.onConnected(remoteAddr, fingerprintHex); return }
            if (standby.cancelled.get()) return
            standby.remoteAddr = remoteAddr
            standby.fingerprintHex = fingerprintHex
            VelaDiagnosticLog.i(
                "Session",
                "Make-Before-Break standby connected attempt=${standby.attemptId} host=${standby.hostId} remote=$remoteAddr"
            )
            mainHandler.post {
                if (standby.cancelled.get() || activeStandbyRoam !== standby ||
                    intentionalDisconnect || isDestroyed || isFinishing
                ) {
                    return@post
                }
                val slot = sessionHub.getSlot(standby.hostId) ?: return@post
                if (!isActiveSlotGeneration(standby.hostId, standby.baseGeneration)) {
                    cancelActiveStandbyRoam("generation-changed-on-connect")
                    return@post
                }
                val snap = sessionStore.current
                val spec = resolveConnectDisplaySpec(
                    deviceSpec = currentTargetDisplaySpec(),
                    orientationLocked = snap.orientationLocked && !snap.virtualDisplayResolutionMode.isFixedOrCustom,
                    lockedIsPortrait = snap.isPortrait,
                    lastSyncedVirtualSpec = slot.lastSyncedVirtualSpec
                )
                val clientId = VelaNativeClient.getClientFingerprint()
                standby.standbyClient.sendHello(
                    clientName = "${Build.MANUFACTURER} ${Build.MODEL}",
                    width = spec.pixelWidth,
                    height = spec.pixelHeight,
                    scale = spec.scale,
                    portrait = spec.isPortrait,
                    hevc = true,
                    pairingToken = slot.spec.pairingToken.ifBlank { null },
                    clientId = clientId
                )
                lifecycleScope.launch(Dispatchers.IO) {
                    standby.standbyClient.setDownloadDir(resolveDownloadDir().absolutePath)
                }
            }
        }

        override fun onDisconnected(reason: String) {
            promotedCallback?.let { it.onDisconnected(reason); return }
            if (standby.cancelled.get()) return
            mainHandler.post {
                // Re-check promotedCallback on Main: if commitMakeBeforeBreakCutover ran ahead of
                // this posted runnable, forward the disconnect to the newly active SlotNativeCallback
                // instead of dropping it inside failActiveStandbyRoam.
                promotedCallback?.let { it.onDisconnected(reason); return@post }
                failActiveStandbyRoam(standby, "standby-disconnected: $reason")
            }
        }

        override fun onError(error: String) {
            promotedCallback?.let { it.onError(error); return }
            if (standby.cancelled.get()) return
            VelaDiagnosticLog.w("Session", "Make-Before-Break standby error attempt=${standby.attemptId}: $error")
        }

        override fun onControlJson(json: String) {
            promotedCallback?.let { it.onControlJson(json); return }
            if (standby.cancelled.get()) return
            var isHelloAck = false
            try {
                val root = JSONObject(json)
                isHelloAck = root.has("HelloAck")
            } catch (_: Throwable) {
            }
            synchronized(standby.controlLock) {
                if (standby.bufferedControlJsons.size < 32) {
                    standby.bufferedControlJsons.add(json)
                }
            }
            if (isHelloAck && !standby.helloAcked) {
                standby.helloAcked = true
                VelaDiagnosticLog.i(
                    "Session",
                    "Make-Before-Break standby HelloAck attempt=${standby.attemptId} host=${standby.hostId}; awaiting first keyframe"
                )
                mainHandler.post {
                    if (standby.cancelled.get() || activeStandbyRoam !== standby ||
                        intentionalDisconnect || isDestroyed || isFinishing
                    ) {
                        return@post
                    }
                    val snap = sessionStore.current
                    sendCurrentClientCapabilities(standby.standbyClient)
                    standby.standbyClient.sendProtocolExtensionCapabilities(
                        version = VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5,
                        supportsDesktopStateV2 = true,
                        supportsDisplayGeometryV2 = true
                    )
                    syncPreferencesAfterHelloAck(
                        colorMode = snap.videoColorMode,
                        targetRefreshHz = effectiveTargetRefreshHz(),
                        displayPlacement = snap.displayPlacement,
                        sendVideoQuality = { mode -> standby.standbyClient.sendVideoQuality(mode) },
                        sendRefreshRate = { hz -> standby.standbyClient.sendRefreshRate(hz) },
                        sendDisplayPlacement = { placement -> standby.standbyClient.sendDisplayPlacement(placement) }
                    )
                    standby.standbyClient.requestKeyframe()
                }
            }
        }

        override fun onVideoFrame(
            gopId: Int,
            frameId: Int,
            ptsUs: Long,
            width: Int,
            height: Int,
            codec: Int,
            flags: Int,
            payload: ByteArray
        ) {
            promotedCallback?.let {
                it.onVideoFrame(gopId, frameId, ptsUs, width, height, codec, flags, payload)
                return
            }
            if (standby.cancelled.get() || !standby.helloAcked) return
            val isKeyframe = (flags and 0x01) != 0
            if (!isKeyframe) return
            if (!standby.promoted.compareAndSet(false, true)) return
            val keyframe = StandbyRoamKeyframe(
                gopId = gopId,
                frameId = frameId,
                ptsUs = ptsUs,
                width = width,
                height = height,
                codec = codec,
                flags = flags,
                payload = payload
            )
            mainHandler.post {
                commitMakeBeforeBreakCutover(standby, keyframe, this)
            }
        }

        override fun onStillFrame(
            gopId: Int,
            frameId: Int,
            width: Int,
            height: Int,
            format: Int,
            payload: ByteArray
        ) {
            promotedCallback?.onStillFrame(gopId, frameId, width, height, format, payload)
        }

        override fun onAudioFrame(
            seq: Int,
            ptsUs: Long,
            sampleRate: Int,
            channels: Int,
            codec: Int,
            payload: ByteArray
        ) {
            promotedCallback?.onAudioFrame(seq, ptsUs, sampleRate, channels, codec, payload)
        }

        override fun onFileReceived(transferId: Long, path: String, sizeBytes: Long, sha256Hex: String) {
            promotedCallback?.onFileReceived(transferId, path, sizeBytes, sha256Hex)
        }

        override fun onCursorUpdate(
            visible: Boolean,
            inBounds: Boolean,
            hotX: Int,
            hotY: Int,
            width: Int,
            height: Int,
            xNorm: Float,
            yNorm: Float,
            shapeHash: Long,
            inputEchoSeq: Int,
            pngBytes: ByteArray?
        ) {
            promotedCallback?.onCursorUpdate(
                visible, inBounds, hotX, hotY, width, height, xNorm, yNorm, shapeHash, inputEchoSeq, pngBytes
            )
        }

        override fun onNdkFirstFrame(width: Int, height: Int) {
            promotedCallback?.onNdkFirstFrame(width, height)
        }

        override fun onNdkVideoStats(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) {
            promotedCallback?.onNdkVideoStats(fps, gopId, frameId, width, height)
        }

        override fun onNdkVideoFrameMeta(gopId: Int, frameId: Int, width: Int, height: Int) {
            promotedCallback?.onNdkVideoFrameMeta(gopId, frameId, width, height)
        }

        override fun onBinaryAsset(assetKind: Int, assetId: Long, flags: Int, payload: ByteArray) {
            promotedCallback?.onBinaryAsset(assetKind, assetId, flags, payload)
        }
    }

    private fun closeNativeClientAsync(clientToClose: VelaNativeClient) {
        clientToClose.markPermanentlyClosed()
        sessionTeardownExecutor.execute {
            clientToClose.closePermanently()
        }
    }

    private fun cancelActiveStandbyRoam(reason: String) {
        val current = activeStandbyRoam ?: return
        activeStandbyRoam = null
        current.cancelled.set(true)
        current.timeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        current.timeoutRunnable = null
        VelaDiagnosticLog.i("Session", "Cancelling Make-Before-Break standby attempt=${current.attemptId} reason=$reason")
        closeNativeClientAsync(current.standbyClient)
    }

    private fun failActiveStandbyRoam(standby: ActiveStandbyRoam, reason: String) {
        if (activeStandbyRoam !== standby) {
            if (!standby.promoted.get() && !standby.cancelled.getAndSet(true)) {
                closeNativeClientAsync(standby.standbyClient)
            }
            return
        }
        activeStandbyRoam = null
        standby.cancelled.set(true)
        standby.timeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        standby.timeoutRunnable = null
        closeNativeClientAsync(standby.standbyClient)

        VelaDiagnosticLog.w(
            "Session",
            "Make-Before-Break standby failed attempt=${standby.attemptId} host=${standby.hostId} reason=$reason oldClosed=${standby.oldSessionClosedDuringDial}"
        )
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val slot = sessionHub.getSlot(standby.hostId) ?: return
        val oldSessionDead = standby.oldSessionClosedDuringDial || !slot.isConnected
        if ((standby.fallbackToStandardOnFailure || oldSessionDead) &&
            isActiveSlotGeneration(standby.hostId, standby.baseGeneration)
        ) {
            slot.reconnectBackoff.onNetworkAvailable()
            slotReconnectRunnables.remove(standby.hostId)?.let { mainHandler.removeCallbacks(it) }
            sessionStore.onNetworkRoamingReconnect(standby.label, clearError = false)
            initiateConnectForSlot(standby.hostId, isAutoReconnect = true)
        }
    }

    /**
     * Make-Before-Break standby roaming: keeps the live `VelaSession`, `SurfaceView`, and audio
     * running uninterrupted while dialing a fresh standby `VelaNativeClient`. Atomically swaps
     * ONLY after `HelloAck` + the first keyframe arrive on standby (closing the loser immediately),
     * leaving USB wired paths untouched and falling back cleanly to standard reconnect if the old
     * session is already dead.
     */
    private fun initiateMakeBeforeBreakRoamingForSlot(
        hostId: String,
        label: String,
        fallbackToStandardOnFailure: Boolean
    ) {
        if (intentionalDisconnect || isDestroyed || isFinishing ||
            !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
        ) {
            return
        }
        val slot = sessionHub.getSlot(hostId) ?: return
        if (slot.intentionalDisconnect) return
        if (ConnectionPathClassifier.classify(slot.connectedAddr) == ConnectionPathKind.USB_WIRED) {
            return
        }
        val canMakeBeforeBreak = slot.isConnected &&
            sessionHub.isActive(hostId) &&
            slot.transport is SwappableVelaNativeTransport
        if (!canMakeBeforeBreak) {
            slot.reconnectBackoff.onNetworkAvailable()
            slotReconnectRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
            sessionStore.onNetworkRoamingReconnect(label, clearError = !fallbackToStandardOnFailure)
            initiateConnectForSlot(hostId, isAutoReconnect = true)
            return
        }

        cancelActiveStandbyRoam("superseded-by-$label")
        val baseGeneration = slot.connectGeneration
        val standbyClient = VelaNativeClient()
        val standby = ActiveStandbyRoam(
            attemptId = ++makeBeforeBreakAttemptSeq,
            hostId = hostId,
            baseGeneration = baseGeneration,
            label = label,
            fallbackToStandardOnFailure = fallbackToStandardOnFailure,
            standbyClient = standbyClient
        )
        val callback = StandbyRoamCallback(standby)
        val timeoutTask = Runnable {
            failActiveStandbyRoam(standby, "timeout-10s")
        }
        standby.timeoutRunnable = timeoutTask
        activeStandbyRoam = standby
        mainHandler.postDelayed(timeoutTask, 10_000L)

        val savedForSession = VelaHostStore.load(this).hosts.firstOrNull { it.id == hostId }
        val effectiveFp = slot.spec.fingerprint.ifBlank { savedForSession?.fingerprint.orEmpty() }
        val effectiveP2pId = slot.spec.p2pEndpointId.ifBlank { savedForSession?.p2pEndpointId.orEmpty().trim() }
        val p2pEnabled = VelaAppPrefs.isP2pEnabled(this@SessionActivity)
        val customRelayUrl = VelaAppPrefs.getCustomRelayUrl(this@SessionActivity)
        val usbMode = VelaAppPrefs.getUsbTransportMode(this@SessionActivity)
        val (effectiveEndpoints, effectiveP2pEnabled) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = usbMode,
            endpoints = slot.spec.connectEndpoints,
            p2pEnabled = p2pEnabled
        )

        VelaDiagnosticLog.i(
            "Session",
            "Starting Make-Before-Break standby dial attempt=${standby.attemptId} host=$hostId gen=$baseGeneration label=$label"
        )
        lifecycleScope.launch(Dispatchers.IO) {
            if (!coroutineContext.isActive || standby.cancelled.get() || activeStandbyRoam !== standby ||
                intentionalDisconnect || isDestroyed || isFinishing ||
                !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
            ) {
                closeNativeClientAsync(standbyClient)
                return@launch
            }
            val ok = standbyClient.connectEx(
                endpoints = effectiveEndpoints,
                pinnedFingerprint = effectiveFp,
                p2pEndpointId = effectiveP2pId,
                p2pEnabled = effectiveP2pEnabled,
                customRelayUrl = customRelayUrl,
                callback = callback,
                usbTransportMode = usbMode
            )
            if (!ok) {
                mainHandler.post {
                    failActiveStandbyRoam(standby, "connectEx-returned-false")
                }
            }
        }
    }

    private fun commitMakeBeforeBreakCutover(
        standby: ActiveStandbyRoam,
        firstKeyframe: StandbyRoamKeyframe,
        callback: StandbyRoamCallback
    ) {
        if (activeStandbyRoam !== standby || standby.cancelled.get() ||
            intentionalDisconnect || isDestroyed || isFinishing
        ) {
            closeNativeClientAsync(standby.standbyClient)
            return
        }
        val slot = sessionHub.getSlot(standby.hostId)
        val swappable = slot?.transport as? SwappableVelaNativeTransport
        if (slot == null || swappable == null || !isActiveSlotGeneration(standby.hostId, standby.baseGeneration)) {
            cancelActiveStandbyRoam("slot-invalid-at-cutover")
            return
        }

        activeStandbyRoam = null
        standby.timeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        standby.timeoutRunnable = null

        val hostId = standby.hostId
        val newGeneration = ++slot.connectGeneration
        connectGeneration = newGeneration
        presenter?.activeStillGuard = slot.connection.stillFrameGuard
        val oldClient = swappable.swapClient(standby.standbyClient)
        callback.promotedCallback = SlotNativeCallback(slot, newGeneration)

        // Detach old client's surface & audio cleanly without clearing SurfaceView's last frame.
        stopNdkTelemetryPolling()
        oldClient.detachVideoSurface()
        videoDecodeRoute.onDisconnected()
        presenter?.detachSurface()
        unbindDirectAaudioSink()

        val pathKind = ConnectionPathClassifier.classify(standby.remoteAddr)
        val connectedLabel = getString(R.string.session_net_seamless_switched_format, pathKind.label)
        sessionHub.onSlotConnected(
            hostId = hostId,
            remoteAddr = standby.remoteAddr,
            connectedLabel = connectedLabel,
            currentSurface = null,
            attachSurfaceIfActive = false,
            connectGeneration = newGeneration
        )
        slot.rttMs = 0f
        ndkFallbackLatchedForConnection = false
        helloAckedForCurrentConn = false
        videoCursorOverlay?.resetLocalPredictionHold()
        videoCursorOverlay?.updateTransportRttMs(
            when (pathKind) {
                ConnectionPathKind.P2P_RELAY -> 250L
                ConnectionPathKind.TAILSCALE_DIRECT,
                ConnectionPathKind.P2P_DIRECT,
                ConnectionPathKind.REMOTE_DIRECT -> 60L
                ConnectionPathKind.USB_WIRED,
                ConnectionPathKind.LAN_DIRECT -> 0L
            }
        )

        if (!sessionHub.isActivityInBackground) {
            val liveSurface = videoDecodeRoute.activeSurface?.takeIf { it.isValid }
            if (liveSurface != null) {
                attachActiveVideoSurface(liveSurface, allowKeyframeRequest = false)
            }
        }

        val replayedControls = synchronized(standby.controlLock) {
            standby.bufferedControlJsons.toList().also { standby.bufferedControlJsons.clear() }
        }
        for (msg in replayedControls) {
            onSlotControlJson(hostId, newGeneration, msg)
        }

        if (!sessionHub.isActivityInBackground) {
            if (videoDecodeRoute.ndkActive) {
                standby.standbyClient.requestKeyframe()
            } else {
                presenter?.submitVideoFrame(
                    guard = slot.connection.stillFrameGuard,
                    gopId = firstKeyframe.gopId,
                    frameId = firstKeyframe.frameId,
                    ptsUs = firstKeyframe.ptsUs,
                    width = firstKeyframe.width,
                    height = firstKeyframe.height,
                    codecId = firstKeyframe.codec,
                    flags = firstKeyframe.flags,
                    payload = firstKeyframe.payload,
                    keyframeReceivedNs = System.nanoTime()
                )
            }
        }

        val previousLanIp = slot.spec.lanIp
        val verifiedLanIp = extractVerifiedLanIpForPersistence(standby.remoteAddr, previousLanIp)
        if (verifiedLanIp != null) {
            slot.spec = slot.spec.copy(lanIp = verifiedLanIp, ephemeralLanHints = emptyList())
            connectLanIp = verifiedLanIp
            connectCandidates = slot.spec.connectEndpoints
            lifecycleScope.launch(Dispatchers.IO) {
                VelaHostStore.updateHostMetadata(
                    context = this@SessionActivity,
                    hostId = hostId.ifBlank { null },
                    lanIp = verifiedLanIp
                )
            }
        }
        rfbCandidates = VelaRfbClient.buildRfbEndpoints(
            lanIp = slot.spec.lanIp,
            remoteIp = slot.spec.remoteIp,
            verifiedConnectedAddr = slot.connectedAddr
        )

        VelaDiagnosticLog.i(
            "Session",
            "Make-Before-Break cutover committed attempt=${standby.attemptId} host=$hostId oldGen=${standby.baseGeneration} newGen=$newGeneration remote=${standby.remoteAddr}; closing old client"
        )
        closeNativeClientAsync(oldClient)
        refreshHostSummaries()
        updateForegroundServiceNotification(fallbackAddr = standby.remoteAddr)
    }

    private inner class SlotNativeCallback(
        private val slot: HostSessionSlot<Surface>,
        private val generation: Int
    ) : VelaNativeCallback {
        private val hostId = slot.hostId

        override fun onConnected(remoteAddr: String, fingerprintHex: String) =
            onSlotConnected(hostId, generation, remoteAddr, fingerprintHex)

        override fun onDisconnected(reason: String) =
            onSlotDisconnected(slot, generation, reason)

        override fun onError(error: String) =
            onSlotError(hostId, generation, error)

        override fun onControlJson(json: String) =
            onSlotControlJson(hostId, generation, json)

        override fun onVideoFrame(
            gopId: Int,
            frameId: Int,
            ptsUs: Long,
            width: Int,
            height: Int,
            codec: Int,
            flags: Int,
            payload: ByteArray
        ) = onSlotVideoFrame(slot, generation, gopId, frameId, ptsUs, width, height, codec, flags, payload)

        override fun onStillFrame(
            gopId: Int,
            frameId: Int,
            width: Int,
            height: Int,
            format: Int,
            payload: ByteArray
        ) = onSlotStillFrame(slot, generation, gopId, frameId, width, height, format, payload)

        override fun onAudioFrame(
            seq: Int,
            ptsUs: Long,
            sampleRate: Int,
            channels: Int,
            codec: Int,
            payload: ByteArray
        ) = onSlotAudioFrame(hostId, generation, seq, ptsUs, sampleRate, channels, codec, payload)

        override fun onFileReceived(
            transferId: Long,
            path: String,
            sizeBytes: Long,
            sha256Hex: String
        ) = onSlotFileReceived(hostId, generation, transferId, path, sizeBytes, sha256Hex)

        override fun onCursorUpdate(
            visible: Boolean,
            inBounds: Boolean,
            hotX: Int,
            hotY: Int,
            width: Int,
            height: Int,
            xNorm: Float,
            yNorm: Float,
            shapeHash: Long,
            inputEchoSeq: Int,
            pngBytes: ByteArray?
        ) = onSlotCursorUpdate(
            hostId, generation, visible, inBounds, hotX, hotY, width, height, xNorm, yNorm, shapeHash, inputEchoSeq, pngBytes
        )

        override fun onNdkFirstFrame(width: Int, height: Int) =
            onSlotNdkFirstFrame(hostId, generation, width, height)

        override fun onNdkVideoStats(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) =
            onSlotNdkVideoStats(slot, generation, fps, gopId, frameId, width, height)

        override fun onNdkVideoFrameMeta(gopId: Int, frameId: Int, width: Int, height: Int) =
            onSlotNdkVideoFrameMeta(slot, generation, gopId, frameId, width, height)

        override fun onBinaryAsset(assetKind: Int, assetId: Long, flags: Int, payload: ByteArray) =
            onSlotBinaryAsset(hostId, generation, assetKind, assetId, flags, payload)
    }
    private var presenter: FrameSurfacePresenter? = null
    private var audioPlayer: VelaAudioPlayer? = null
    private val directAaudioBindLock = Any()
    private var boundDirectAaudioClient: VelaNativeClient? = null
    private var boundDirectAaudioHandle: Long = 0L
    @Volatile
    private var activityForegroundForDirectAudio: Boolean = false
    private var micCapture: VelaMicCapture? = null
    private val micCallbackFence = MicSessionCallbackFence<VelaNativeClient>()
    private val heldHardwareInput = HeldHardwareInputTracker()
    private var pendingMicPermissionStart: Boolean = false
    private var clipboardBridge: VelaClipboardBridge? = null
    private var gestureEngine: TouchpadGestureEngine? = null
    private var inputManager: InputManager? = null
    private var inputDeviceListenerRegistered = false
    private var hardwareGamepadBridge: HardwareGamepadBridge? = null
    private var gamepadRumbleEngine: GamepadRumbleEngine? = null
    @Volatile
    private var activeVirtualGamepadSlot: Int? = null
    private var virtualGamepadResetToken by mutableIntStateOf(0)
    private val announcedHostGamepadSlots = LinkedHashSet<Int>()
    private val gamepadInputDeviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {
            handleHardwareGamepadAdded(deviceId)
        }

        override fun onInputDeviceRemoved(deviceId: Int) {
            handleHardwareGamepadRemoved(deviceId)
        }

        override fun onInputDeviceChanged(deviceId: Int) {
            syncHardwareGamepads(
                sendProtocolUpdates = sessionStore.current.isConnected &&
                    shouldSyncGamepadsToHost(activityForegroundForDirectAudio)
            )
        }
    }
    private var imeProxyView: VelaImeProxyView? = null
    private var speechRecognizer: SpeechRecognizer? = null

    private var videoRootContainer: FrameLayout? = null
    private var videoSurfaceView: SurfaceView? = null
    private var videoStillOverlay: ImageView? = null
    private var videoCursorOverlay: RemoteCursorOverlayView? = null
    private var inputDispatcher: VsyncInputDispatcher? = null
    private var hardwareCapabilities: VelaHardwareCapabilities = VelaHardwareCapabilities(
        maxRefreshHz = 60,
        supportsHevc10Bit = false,
        supportsHevc444 = false,
        supportsStylus = true
    )
    private var hardwareHevcDecoderLimits: HardwareVideoSizeLimits = HardwareVideoSizeLimits()
    private val videoDecodeRoute = VideoDecodeRouteState<Surface>()
    @Volatile
    private var ndkFallbackLatchedForConnection: Boolean = false
    private val hostSupportsMediaCapsV2 = ConcurrentHashMap<String, Boolean>()
    private val hostNegotiatedColorRange = ConcurrentHashMap<String, String>()
    private var remoteVideoWidth: Int = 0
    private var remoteVideoHeight: Int = 0
    @Volatile
    private var remoteVideoScale: Int = 1
    @Volatile
    private var remotePhysicalWidth: Int = 0
    @Volatile
    private var remotePhysicalHeight: Int = 0
    @Volatile
    private var remoteDpiPercent: Int = 100
    @Volatile
    private var remoteLogicalWidth: Float = 0f
    @Volatile
    private var remoteLogicalHeight: Float = 0f
    private var pendingSwitchVideoSize: Pair<Int, Int>? = null
    private var pendingSwitchVideoScale: Int? = null
    @Volatile
    private var currentViewportRect: VideoViewportRect = VideoViewportRect(0, 0, 0, 0)
    @Volatile
    private var trackedCursorXNorm: Float = 0.5f
    @Volatile
    private var trackedCursorYNorm: Float = 0.5f
    @Volatile
    private var lastFocusYNorm: Float = 0.5f
    @Volatile
    private var lastHostTextFocusMs: Long = 0L
    private var localPointerInputSeq: Int = 0
    private fun nextPointerInputSeq(): Int {
        val next = RemoteCursorOverlayView.nextInputSeq(localPointerInputSeq)
        localPointerInputSeq = next
        return next
    }
    @Volatile
    private var currentImeBottomPx: Int = 0
    @Volatile
    private var lastRawImeBottomPx: Int = 0
    @Volatile
    private var currentViewportShiftY: Float = 0f
    private var imeGlobalLayoutListener: android.view.ViewTreeObserver.OnGlobalLayoutListener? = null
    private var imeShiftAnimator: android.animation.ValueAnimator? = null
    private val imeSyncState = ImeViewportSyncState()
    private var imeSettleRunnable: Runnable? = null
    private var imeAnimWatchdogRunnable: Runnable? = null
    private var pendingViewportRelayout: Boolean = false
    private val imeVisibleFrameRect = android.graphics.Rect()
    private val imeRootLoc = IntArray(2)

    // Single source of truth for session UDF UI state (JVM-testable, strictly isolated from VelaVideoSurfaceSlot)
    private val sessionStore = SessionStateStore()

    private var toastHideRunnable: Runnable? = null
    private var ambientBadgeHideRunnable: Runnable? = null
    private var launchPreviewBitmap by mutableStateOf<ImageBitmap?>(null)
    private val thumbnailBudgeter = ThumbnailRequestBudgeter()
    private val displayPreviewCache = BoundedThumbnailCache<String, ImageBitmap>(
        maxEntries = 16,
        maxBytes = 16L * 1024L * 1024L
    )
    private val windowThumbnailCache = BoundedThumbnailCache<Int, ImageBitmap>(
        maxEntries = 24,
        maxBytes = 12L * 1024L * 1024L
    )
    private val appIconCache = BoundedThumbnailCache<String, ImageBitmap>(
        maxEntries = 64,
        maxBytes = 4L * 1024L * 1024L
    )
    private val activeDisplayThumbnailBudgets = ConcurrentHashMap<String, ThumbnailRequestBudget>()
    @Volatile
    private var activeWindowThumbnailBudget: ThumbnailRequestBudget? = null
    private var previewThumbnails by mutableStateOf<Map<String, ImageBitmap>>(emptyMap())
    private val switchTransitionCoordinator = SwitchTransitionCoordinator()
    private val pendingDisplaySwitchTracker = PendingDisplaySwitchTracker()
    private var pendingDisplaySwitchTimeoutRunnable: Runnable? = null
    private val orientationChangeVerifier = OrientationChangeVerifier()
    private val orientationLayoutReconciler = OrientationLayoutReconciler()
    private val rotationTransitionCoordinator = RotationTransitionCoordinator()
    private var orientationEscalateRunnable: Runnable? = null
    private var orientationVerifyRunnable: Runnable? = null
    private var rotationHintRunnable: Runnable? = null
    private var rotationTimeoutRunnable: Runnable? = null
    private var rotationImmediateRevealRunnable: Runnable? = null
    private var rotationTransitionActive by mutableStateOf(false)
    private var rotationTransitionPreview by mutableStateOf<ImageBitmap?>(null)
    private var rotationTransitionLabel by mutableStateOf("")
    private var rotationTransitionShowHint by mutableStateOf(false)
    private var surfaceResumeCoverBitmap by mutableStateOf<ImageBitmap?>(null)
    private var awaitingSurfaceResumeFrame: Boolean = false
    private val surfaceResumeRetryRunnables = mutableListOf<Runnable>()
    private var surfaceResumeProbeTimeoutRunnable: Runnable? = null
    @Volatile
    private var lastRemoteInputAtMs: Long = 0L
    @Volatile
    private var lastPublishedRemoteInputAtMs: Long = 0L
    private var switchTransitionPreview by mutableStateOf<ImageBitmap?>(null)
    private var switchTransitionLabel by mutableStateOf("")
    private var switchTransitionBlockingInput by mutableStateOf(false)
    private var switchOverlayShowSpinner by mutableStateOf(false)
    private var showTapQuickSwitcher by mutableStateOf(false)
    private var isTvMode by mutableStateOf(false)
    private var tvSessionControlVisible by mutableStateOf(false)
    private var showTvFirstConnectHint by mutableStateOf(false)
    private var hasShownTvFirstConnectHint: Boolean = false
    private val tvGamepadChordDetector = TvGamepadChordDetector()
    private var tvGamepadChordRunnable: Runnable? = null
    private var imeStickyModifiers by mutableIntStateOf(0)
    private val inputOwnerTracker = SessionInputOwnerTracker()
    private val voiceDraftGuard = VoiceDraftGuard()
    private val returnAllWindowsTracker = ReturnAllWindowsConfirmationTracker()
    private var returnAllWindowsTimeoutRunnable: Runnable? = null
    private val refreshRateConfirmTracker = RefreshRateConfirmationTracker()
    private var refreshRateTimeoutRunnable: Runnable? = null
    protected var externalExpandedOverlayActive by mutableStateOf(false)
    protected var externalOverlayCapturesInput by mutableStateOf(false)
    protected var onDismissExternalExpandedOverlay: (() -> Unit)? = null
    private var switchTransitionTimeoutRunnable: Runnable? = null
    private var switchSpinnerDelayRunnable: Runnable? = null
    private var firstFrameWatchdogRunnable: Runnable? = null
    private var quickPreviewCopyThread: HandlerThread? = null
    private var quickPreviewCopyHandler: Handler? = null
    private val quickPreviewCopyInFlight = AtomicBoolean(false)

    private val reconnectBackoff = ReconnectBackoff(
        jitterFraction = ReconnectBackoff.DEFAULT_JITTER_FRACTION
    )
    private var ndkTelemetryPollJob: Job? = null
    private var telemetryPingJob: Job? = null
    private val ndkTelemetryActive = AtomicBoolean(false)
    private var capturedPointerUnbufferedArmed: Boolean = false

    // Background cursor PNG decode + latest-cursor coalescing slot (keeps BitmapFactory off the
    // 2-worker Tokio QUIC runtime while strictly preserving shapeHash and pose freshness).
    private data class PendingCursorUpdate(
        val hostId: String,
        val generation: Int,
        val updateOrder: Long,
        val visible: Boolean,
        val inBounds: Boolean,
        val hotX: Int,
        val hotY: Int,
        val width: Int,
        val height: Int,
        val xNorm: Float,
        val yNorm: Float,
        val shapeHash: Long,
        val inputEchoSeq: Int,
        val pngBytes: ByteArray
    )
    private val cursorDecodeExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "vela-cursor-decode").apply {
            priority = Thread.MIN_PRIORITY
            isDaemon = true
        }
    }
    private val pendingCursorDecode = AtomicReference<PendingCursorUpdate?>(null)
    private val cursorDecodeScheduled = AtomicBoolean(false)
    private val cursorUpdateOrderSeq = AtomicLong(0L)
    private val latestCursorShapeHash = AtomicLong(0L)
    private var lastAppliedCursorOrder: Long = 0L
    private var lastAppliedCursorXNorm: Float = 0.5f
    private var lastAppliedCursorYNorm: Float = 0.5f
    private var lastAppliedCursorEchoSeq: Int = 0
    private var lastAppliedCursorVisible: Boolean = false
    private var lastAppliedCursorInBounds: Boolean = false

    private fun clearPendingCursorDecodes() {
        pendingCursorDecode.set(null)
        latestCursorShapeHash.set(0L)
        cursorUpdateOrderSeq.incrementAndGet()
        if (Looper.myLooper() == Looper.getMainLooper()) {
            lastAppliedCursorOrder = 0L
        } else {
            mainHandler.post { lastAppliedCursorOrder = 0L }
        }
    }

    private fun drainPendingCursorDecodes() {
        try {
            while (true) {
                val item = pendingCursorDecode.getAndSet(null) ?: break
                if (intentionalDisconnect || isDestroyed || isFinishing) continue
                if (!isActiveSlotGeneration(item.hostId, item.generation)) continue
                // Skip superseded sprite decode when a newer cursor shape already arrived.
                if (latestCursorShapeHash.get() != item.shapeHash && pendingCursorDecode.get() != null) {
                    continue
                }
                val decoded: Bitmap? = try {
                    BitmapFactory.decodeByteArray(item.pngBytes, 0, item.pngBytes.size)
                } catch (_: Throwable) {
                    null
                }
                if (intentionalDisconnect || isDestroyed || isFinishing) continue
                if (!isActiveSlotGeneration(item.hostId, item.generation)) continue
                if (latestCursorShapeHash.get() != item.shapeHash) continue
                mainHandler.post {
                    if (intentionalDisconnect || isDestroyed || isFinishing) return@post
                    if (!isActiveSlotGeneration(item.hostId, item.generation)) return@post
                    // Never allow a slow PNG decode for an older cursor shape to overwrite the active shape.
                    if (latestCursorShapeHash.get() != item.shapeHash) return@post
                    val useNewerPose = item.updateOrder < lastAppliedCursorOrder
                    val applyX = if (useNewerPose) lastAppliedCursorXNorm else item.xNorm
                    val applyY = if (useNewerPose) lastAppliedCursorYNorm else item.yNorm
                    val applyEcho = if (useNewerPose) lastAppliedCursorEchoSeq else item.inputEchoSeq
                    val applyVisible = if (useNewerPose) lastAppliedCursorVisible else item.visible
                    val applyInBounds = if (useNewerPose) lastAppliedCursorInBounds else item.inBounds
                    if (!useNewerPose) {
                        lastAppliedCursorOrder = item.updateOrder
                        lastAppliedCursorXNorm = applyX
                        lastAppliedCursorYNorm = applyY
                        lastAppliedCursorEchoSeq = applyEcho
                        lastAppliedCursorVisible = applyVisible
                        lastAppliedCursorInBounds = applyInBounds
                    }
                    videoCursorOverlay?.updateFromHost(
                        visible = applyVisible,
                        hotX = item.hotX,
                        hotY = item.hotY,
                        width = item.width,
                        height = item.height,
                        xNorm = applyX,
                        yNorm = applyY,
                        shapeHash = item.shapeHash,
                        decodedBitmap = decoded,
                        inBounds = applyInBounds,
                        inputEchoSeq = applyEcho
                    )
                    if ((applyVisible || applyInBounds) && applyX.isFinite() && applyY.isFinite()) {
                        trackedCursorXNorm = videoCursorOverlay?.currentXNorm ?: applyX.coerceIn(0f, 1f)
                        trackedCursorYNorm = videoCursorOverlay?.currentYNorm ?: applyY.coerceIn(0f, 1f)
                    }
                }
            }
        } finally {
            cursorDecodeScheduled.set(false)
            if (pendingCursorDecode.get() != null &&
                !intentionalDisconnect &&
                !isDestroyed &&
                !isFinishing &&
                cursorDecodeScheduled.compareAndSet(false, true)
            ) {
                try {
                    cursorDecodeExecutor.execute { drainPendingCursorDecodes() }
                } catch (_: Throwable) {
                    cursorDecodeScheduled.set(false)
                }
            }
        }
    }

    private fun syncPresenterTransitionActive() {
        val snap = sessionStore.current
        val active = !snap.hasFirstFrame ||
            snap.waitingForFrameRecovery ||
            awaitingSurfaceResumeFrame ||
            switchTransitionCoordinator.isBlockingInput ||
            rotationTransitionActive
        presenter?.setTransitionActive(active)
    }

    private fun maybeRequestUnbufferedDispatch(
        root: View,
        ev: MotionEvent,
        isCapturedPointer: Boolean = false
    ) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.LOLLIPOP) return
        val shouldRequest = when {
            isCapturedPointer -> {
                if (!capturedPointerUnbufferedArmed) {
                    capturedPointerUnbufferedArmed = true
                    true
                } else {
                    false
                }
            }
            ev.actionMasked == MotionEvent.ACTION_DOWN ||
                ev.actionMasked == MotionEvent.ACTION_HOVER_ENTER -> true
            else -> false
        }
        if (shouldRequest) {
            try {
                root.requestUnbufferedDispatch(ev)
            } catch (_: Throwable) {
            }
        }
    }

    // Low-latency Wi-Fi lock, ConnectivityManager roaming callback & thermal throttling
    private var wifiLowLatencyLock: WifiManager.WifiLock? = null
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallbackRegistered = false
    @Volatile
    private var activeNetworkHandle: Long = -1L
    @Volatile
    private var activeTransportIsWifi: Boolean? = null
    @Volatile
    private var activeTransportIsCell: Boolean? = null
    @Volatile
    private var activeTransportHasVpn: Boolean? = null
    @Volatile
    private var networkEpoch: Long = 0L
    private var roamingProbeRunnable: Runnable? = null
    private var roamingProbeActive: Boolean = false
    private var roamingProbeLabel: String = ""
    private var roamingProbeHostId: String = ""
    private var roamingProbeGeneration: Int = 0
    private var networkOfflineGraceRunnable: Runnable? = null
    private var lanUpgradeDebounceRunnable: Runnable? = null
    private var directUpgradeDebounceRunnable: Runnable? = null
    @Volatile
    private var livenessWarnShown: Boolean = false
    private var powerManager: PowerManager? = null
    private var thermalListenerRegistered = false

    // Reusable triple-buffered RFB bitmap pool (eliminates per-frame GC allocations while keeping
    // both the RenderThread-displayed frame and any in-flight mainHandler.post frame immutable)
    private data class CopiedRfbFrame(
        val seq: Long,
        val bitmap: Bitmap,
        val imageBitmap: ImageBitmap
    )
    private val rfbBitmapLock = Any()
    private val rfbBitmapPool = arrayOfNulls<Bitmap>(3)
    private var displayedRfbBitmap: Bitmap? = null
    private var pendingRfbBitmap: Bitmap? = null
    private var rfbFrameSeq: Long = 0L
    private var rfbNextSlot: Int = 0
    @Volatile
    private var intentionalDisconnect = false
    @Volatile
    private var sessionOwnershipToken: Long = 0L
    @Volatile
    private var helloAckedForCurrentConn = false
    private var hasConnectedOnce = false
    private var reconnectRunnable: Runnable? = null
    private var focusNoticeDismissRunnable: Runnable? = null
    private var connectGeneration = 0
    private var connectCandidates: List<String> = emptyList()
    private var rfbCandidates: List<String> = emptyList()
    private var connectPinnedFp: String = ""
    private var connectP2pEndpointId: String = ""
    private var connectPairingToken: String = ""
    private var connectLanIp: String = ""
    private var connectRemoteIp: String = ""
    private var connectPort: Int = 47890
    private var connectHostId: String = ""
    private var connectHostName: String = "My Computer"
    private var disconnectReceiverRegistered = false
    private var usbStateReceiverRegistered = false
    private var lastUsbConnected = false
    private var usbAttachEpoch = 0L
    private var lastAutoSwitchedUsbEpoch = 0L
    private var usbAutoSwitchJob: Job? = null
    private var lastManualRetryElapsedMs = 0L

    private val disconnectReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                VelaSessionService.ACTION_DISCONNECT_REQUEST -> {
                    markIntentionalDisconnect()
                    finish()
                }
                VelaSessionService.ACTION_SERVICE_TIMEOUT -> {
                    VelaSessionService.isRunning = false
                    if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                        lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
                    ) {
                        showToast(getString(R.string.session_keepalive_quota_expired), 2600L)
                    }
                }
            }
        }
    }

    private val usbStateReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action != ACTION_USB_STATE) return
            val connected = intent.getBooleanExtra(EXTRA_USB_CONNECTED, false)
            if (isInitialStickyBroadcast) {
                lastUsbConnected = connected
                return
            }
            val wasConnected = lastUsbConnected
            lastUsbConnected = connected
            if (!connected) {
                usbAutoSwitchJob?.cancel()
                usbAutoSwitchJob = null
                return
            }
            if (!wasConnected) {
                val epoch = ++usbAttachEpoch
                maybeScheduleUsbAutoSwitchProbe(epoch)
            }
        }
    }

    // Isolated 120Hz IME composing preview (read ONLY by SessionImeOverlaySlot)
    private var composingPreview by mutableStateOf("")

    // Heavy bitmap/list collections for Window Overview & Custom Shortcuts
    private var windowsList by mutableStateOf<List<MacWindowItem>>(emptyList())
    private var appIcons by mutableStateOf<Map<String, ImageBitmap>>(emptyMap())
    private var windowThumbnails by mutableStateOf<Map<Int, ImageBitmap>>(emptyMap())
    private val videoRootLocation = IntArray(2)
    private var customShortcuts by mutableStateOf<List<VelaShortcut>>(VelaShortcutCodec.defaultShortcuts())

    private val fileTransferRegistry = MultiHostFileTransferRegistry()
    private val nextTransferId = AtomicLong((System.currentTimeMillis() and 0x7FFF_FFFFL).coerceAtLeast(1L))

    // Cross-OS Lock-Screen remote unlock state (macOS QUIC/RFB + Windows live Winlogon SAS/QUIC/Biometric)
    private var isMacLocked by mutableStateOf(false)
    private val remoteLockedFlag = AtomicBoolean(false)
    private val remoteSecurePromptStillFlag = AtomicBoolean(false)
    private val pendingLockedStillBuffer = PendingLockedStillBuffer()
    private var macScreenSharingAvailable by mutableStateOf(true)
    private var activeDesktopStateV2 by mutableStateOf<DesktopStateV2Payload?>(null)
    private var activeHostProtocolExtVersion by mutableIntStateOf(0)
    private var activeHostSupportsDesktopStateV2 by mutableStateOf(false)
    private var quicUnlockSubmitting by mutableStateOf(false)
    private var quicUnlockError by mutableStateOf("")
    private val nextUnlockRequestId = java.util.concurrent.atomic.AtomicInteger(1)
    private var activeUnlockRequestId: Int = 0
    private var activeUnlockRequestHostId: String = ""
    private var quicUnlockTimeoutRunnable: Runnable? = null
    private var rfbSuggestedUsername by mutableStateOf("")
    private var showRfbUnlockUi by mutableStateOf(false)
    private var manualRfbUnlockRequested by mutableStateOf(false)
    private var showWindowsPasswordDialog by mutableStateOf(false)
    private var windowsUnlockError by mutableStateOf("")
    private var rfbConnecting by mutableStateOf(false)
    private var rfbConnected by mutableStateOf(false)
    private var rfbPaused: Boolean = false
    private var rfbError by mutableStateOf("")
    private var rfbFrameBitmap by mutableStateOf<ImageBitmap?>(null)
    private var biometricAvailable by mutableStateOf(false)
    private var hasSavedBiometricCredential by mutableStateOf(false)
    private var biometricPromptInFlight = false
    private var activeBiometricPrompt: BiometricPrompt? = null
    private var rfbSessionGeneration: Long = 0L
    private var pendingUnlockRetryChars: CharArray? = null
    private var unlockRetryRunnable: Runnable? = null
    private var autoBiometricRunnable: Runnable? = null

    // v0.7.0 Background keepalive probe, RFB socket liveness, biometric unlock coordinator & chorded anchor UI
    private val backgroundResumeProbe = BackgroundResumeProbeTracker()
    private var resumeProbeTimeoutRunnable: Runnable? = null
    private val rfbSocketLiveness = RfbSocketLivenessTracker()
    private val rfbOpMutex = Mutex()
    private val biometricAutoUnlock = BiometricAutoUnlockCoordinator()
    private var modifierAnchorActive by mutableStateOf(false)
    private var modifierAnchorXPx by mutableFloatStateOf(0f)
    private var modifierAnchorYPx by mutableFloatStateOf(0f)

    private var lastSentContainerW: Int = 0
    private var lastSentContainerH: Int = 0
    private var lastSentDisplayW: Int = 0
    private var lastSentDisplayH: Int = 0
    private var lastSentPortrait: Boolean = true
    private var geometryResizeDebounce: Runnable? = null
    private var pendingResumeGeometrySettle: Boolean = false
    private var lastBackPressMs: Long = 0L

    private val recordAudioPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        val forMicStream = pendingMicPermissionStart
        pendingMicPermissionStart = false
        if (forMicStream) {
            if (granted) {
                startClientMicCaptureInternal()
            } else {
                sessionStore.setMicStreamingEnabled(false)
                showToast(getString(R.string.session_mic_perm_denied), 2200L)
            }
            return@registerForActivityResult
        }
        if (granted) {
            startVoiceRecognitionInternal()
        } else {
            sessionStore.setVoiceCapsuleText("")
            showToast(getString(R.string.session_mic_perm_denied_voice))
        }
    }

    private val postNotificationsPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ ->
        refreshKeepaliveHealth()
        updateForegroundServiceNotification()
    }

    private val openDocumentLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocument()
    ) { uri ->
        if (uri != null) {
            handlePickedOutgoingFile(uri)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        sessionOwnershipToken = ActiveSessionOwnership.default.claim {
            supersedeByNewerSessionInstance()
        }
        VelaNativeClient.initAndroidContext(applicationContext)
        volumeControlStream = AudioManager.STREAM_MUSIC
        applyVelaImmersiveFullscreen()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        customShortcuts = VelaShortcutPrefs.load(this)
        collapsedHandlePortraitAnchor = DockHandleAnchor.load(this, isPortrait = true)
        collapsedHandleLandscapeAnchor = DockHandleAnchor.load(this, isPortrait = false)
        val initialDirectTouch = VelaAppPrefs.loadDefaultDirectTouch(this)
        val initialRemoteAudio = VelaAppPrefs.isRemoteAudioEnabled(this)
        hardwareCapabilities = VelaHardwareCapabilities.probe(this)
        applyWindowColorMode(VideoColorSpaceSpec(), colorPrimaries = null)
        hardwareHevcDecoderLimits = SessionOrientationGeometry.probeHardwareHevcDecoderLimits()
        val initialFormFactor = currentTargetDisplaySpec().formFactor
        val initialRefreshHz = VelaAppPrefs.getPreferredRefreshHz(this)
        val initialPlacement = VelaAppPrefs.getDisplayPlacement(this, initialFormFactor)
        val initialVirtualDisplayResolutionMode = VelaAppPrefs.getVirtualDisplayResolutionMode(this)
        val initialCustomVirtualDisplayResolution = VelaAppPrefs.getCustomVirtualDisplayResolution(this)
        val initialClientCursor = VelaAppPrefs.isClientCursorEnabled(this)
        val initialColorMode = VelaAppPrefs.getVideoColorMode(this)
        val initialSwapCtrlCmd = VelaAppPrefs.isSwapCtrlCmdEnabled(this)
        val initialTelemetryHud = VelaAppPrefs.isTelemetryHudEnabled(this)
        val initialTouchpadConfig = VelaAppPrefs.loadTouchpadTuningConfig(this)
        val initialAutoImeLocked = !VelaAppPrefs.loadAutoShowKeyboard(this)
        val initialKeepaliveHealth = VelaSessionService.inspectKeepaliveHealth(this)
        val initialGamepadEmulationMode = VelaAppPrefs.getGamepadEmulationMode(this)
        val initialGamepadDeadzone = VelaAppPrefs.getGamepadStickDeadzone(this)
        val initialGamepadSwapNintendo = VelaAppPrefs.isGamepadSwapNintendoButtonsEnabled(this)
        val initialGamepadRumbleEnabled = VelaAppPrefs.isGamepadRumbleEnabled(this)
        val initialGamepadRumbleIntensity = VelaAppPrefs.getGamepadRumbleIntensity(this)
        val initialGamepadPhoneRumbleFallback = VelaAppPrefs.isGamepadPhoneRumbleFallbackEnabled(this)
        val initialVirtualGamepadConfig = VelaAppPrefs.loadVirtualGamepadConfig(this)
        val initialUsbTransportMode = VelaAppPrefs.getUsbTransportMode(this)
        val initialPortrait = SessionOrientationGeometry.resolveConfigPortrait(
            screenWidthDp = resources.configuration.screenWidthDp,
            screenHeightDp = resources.configuration.screenHeightDp,
            configOrientation = resources.configuration.orientation,
            fallbackWidthPx = resources.displayMetrics.widthPixels,
            fallbackHeightPx = resources.displayMetrics.heightPixels
        )

        val initialSpec = buildHostSpecFromIntent(intent)
        connectHostId = initialSpec.hostId
        connectHostName = initialSpec.hostName
        connectLanIp = initialSpec.lanIp
        connectRemoteIp = initialSpec.remoteIp
        connectPort = initialSpec.port
        connectPinnedFp = initialSpec.fingerprint
        connectP2pEndpointId = initialSpec.p2pEndpointId
        connectPairingToken = initialSpec.pairingToken
        val effectiveInitialHostId = initialSpec.hostId
        val initialOs = initialSpec.hostOs
        val lanIp = initialSpec.lanIp
        val remoteIp = initialSpec.remoteIp
        val savedHostEntry = VelaHostStore.load(this).hosts.firstOrNull {
            effectiveInitialHostId.isNotBlank() && it.id == effectiveInitialHostId
        }
        sessionHub.openOrGetSlot(
            spec = initialSpec,
            initialAudioEnabled = initialRemoteAudio,
            makeActive = true
        )

        isTvMode = VelaDeviceFormFactor.isTelevision(this)
        sessionStore.initialize(
            hostId = effectiveInitialHostId,
            hostName = connectHostName,
            hostOs = initialOs,
            directTouchMode = initialDirectTouch,
            remoteAudioEnabled = initialRemoteAudio,
            preferredRefreshHz = initialRefreshHz,
            displayPlacement = initialPlacement,
            clientCursorEnabled = initialClientCursor,
            videoColorMode = initialColorMode,
            swapCtrlAndCmd = initialSwapCtrlCmd,
            telemetryHudEnabled = initialTelemetryHud,
            isPortrait = initialPortrait,
            touchpadConfig = initialTouchpadConfig,
            autoImeLocked = initialAutoImeLocked,
            keepaliveHealth = initialKeepaliveHealth,
            virtualGamepadConfig = initialVirtualGamepadConfig,
            gamepadEmulationMode = initialGamepadEmulationMode,
            gamepadStickDeadzone = initialGamepadDeadzone,
            gamepadSwapNintendoButtons = initialGamepadSwapNintendo,
            gamepadRumbleEnabled = initialGamepadRumbleEnabled,
            gamepadRumbleIntensity = initialGamepadRumbleIntensity,
            gamepadPhoneRumbleFallback = initialGamepadPhoneRumbleFallback,
            usbTransportMode = initialUsbTransportMode,
            virtualDisplayResolutionMode = initialVirtualDisplayResolutionMode,
            customVirtualDisplayResolution = initialCustomVirtualDisplayResolution,
            dockExpanded = !isTvMode
        )
        refreshHostSummaries()

        hardwareGamepadBridge = HardwareGamepadBridge(
            initialConfig = HardwareGamepadConfig(
                stickDeadzone = initialGamepadDeadzone,
                swapNintendoFaceButtons = initialGamepadSwapNintendo
            ),
            onSnapshot = { emitted ->
                dispatchGamepadSnapshot(emitted.snapshot, emitted.reliableEdge)
            }
        )
        gamepadRumbleEngine = GamepadRumbleEngine(
            context = this,
            deviceIdProvider = { slot -> hardwareGamepadBridge?.deviceIdForSlot(slot) },
            initialConfig = GamepadRumbleConfig(
                enabled = initialGamepadRumbleEnabled,
                intensity = initialGamepadRumbleIntensity,
                phoneFallbackEnabled = initialGamepadPhoneRumbleFallback,
                virtualGamepadUsePhoneRumble = initialGamepadPhoneRumbleFallback
            )
        )
        inputManager = getSystemService(Context.INPUT_SERVICE) as? InputManager

        applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
        inputDispatcher = VsyncInputDispatcher(
            primitiveSink = object : PrimitiveInputSink {
                override fun onPointerMove(xNorm: Float, yNorm: Float, inputSeq: Int) {
                    markRemoteInputActivity()
                    if (inputSeq != 0) {
                        videoCursorOverlay?.updateLastLocalInputSeq(inputSeq)
                    }
                    client.sendFastPointerMove(xNorm, yNorm, inputSeq)
                }

                override fun onPointerDelta(dx: Float, dy: Float, inputSeq: Int, rawRelative: Boolean) {
                    markRemoteInputActivity()
                    if (inputSeq != 0) {
                        videoCursorOverlay?.updateLastLocalInputSeq(inputSeq)
                    }
                    client.sendFastPointerDelta(dx, dy, inputSeq, rawRelative)
                }

                override fun onScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
                    markRemoteInputActivity()
                    client.sendFastScroll(xNorm, yNorm, dx, dy, phase)
                }

                override fun onStylus(
                    xNorm: Float,
                    yNorm: Float,
                    pressure: Float,
                    tiltX: Float,
                    tiltY: Float,
                    flags: Int,
                    inputSeq: Int
                ) {
                    markRemoteInputActivity()
                    if (inputSeq != 0) {
                        videoCursorOverlay?.updateLastLocalInputSeq(inputSeq)
                    }
                    client.sendFastStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, inputSeq)
                }
            },
            seqProvider = { nextPointerInputSeq() }
        )
        audioPlayer = VelaAudioPlayer(initialMuted = !initialRemoteAudio).apply {
            setDirectAaudioHandleListener { syncDirectAaudioSinkBinding() }
        }
        clipboardBridge = VelaClipboardBridge(
            context = this,
            isEnabled = { sessionStore.current.isConnected && VelaAppPrefs.isClipboardSyncEnabled(this@SessionActivity) },
            onPushText = { text -> client.sendClipboardPush(text) },
            onPushImage = { mime, b64, hash -> client.sendClipboardImage(mime, b64, hash) }
        )

        loadLaunchPreviewSnapshotAsync(connectHostId)
        preloadSavedHostPreviewsAsync()
        refreshBiometricVaultState()
        registerNetworkRoamingCallback()
        registerThermalStatusListener()

        connectCandidates = initialSpec.connectEndpoints
        rfbCandidates = VelaRfbClient.buildRfbEndpoints(lanIp, remoteIp)
        rfbSuggestedUsername = savedHostEntry?.rfbUsername
            ?.takeIf { it.isNotBlank() }
            ?: getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
                .getString("rfb_username", "")
                .orEmpty()

        ContextCompat.registerReceiver(
            this,
            disconnectReceiver,
            IntentFilter().apply {
                addAction(VelaSessionService.ACTION_DISCONNECT_REQUEST)
                addAction(VelaSessionService.ACTION_SERVICE_TIMEOUT)
            },
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        disconnectReceiverRegistered = true

        val initialUsbState = ContextCompat.registerReceiver(
            this,
            usbStateReceiver,
            IntentFilter(ACTION_USB_STATE),
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        lastUsbConnected = initialUsbState?.getBooleanExtra(EXTRA_USB_CONNECTED, false) ?: false
        usbStateReceiverRegistered = true

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    handleSessionBackPressed()
                }
            }
        )

        setContent {
            LaunchedEffect(Unit) {
                initiateConnectForSlot(connectHostId, isAutoReconnect = false)
            }

            VelaTheme {
                SessionRootUi()
            }
        }
        installWindowImeObserver()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intentionalDisconnect || isDestroyed || isFinishing ||
            !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
        ) {
            return
        }
        val hasExplicitTarget = !intent.getStringExtra("host_id").isNullOrBlank() ||
            !intent.getStringExtra("lan_ip").isNullOrBlank() ||
            !intent.getStringExtra("remote_ip").isNullOrBlank() ||
            !intent.getStringExtra("p2p_endpoint_id").isNullOrBlank()
        if (!hasExplicitTarget) {
            return
        }
        val incomingSpec = buildHostSpecFromIntent(intent)
        val activeSlot = sessionHub.activeSlot
        val activeLiveOrConnecting = activeSlot != null && (
            activeSlot.isConnected ||
                activeSlot.status == HostSlotStatus.CONNECTING ||
                activeSlot.status == HostSlotStatus.RECONNECTING
            )
        when (
            decideSessionNewIntentAction(
                hasExplicitTarget = true,
                targetHostId = incomingSpec.hostId,
                activeHostId = sessionHub.activeHostId,
                activeIsLiveOrConnecting = activeLiveOrConnecting,
                hasExistingSlot = sessionHub.getSlot(incomingSpec.hostId) != null
            )
        ) {
            SessionNewIntentAction.IGNORE_RESUME_ONLY,
            SessionNewIntentAction.KEEP_ACTIVE_HOST -> return
            SessionNewIntentAction.RECONNECT_ACTIVE_HOST -> {
                initiateConnectForSlot(incomingSpec.hostId, isAutoReconnect = false)
            }
            SessionNewIntentAction.SWITCH_EXISTING_SLOT -> {
                switchToExistingHost(incomingSpec.hostId)
            }
            SessionNewIntentAction.OPEN_ADDITIONAL_SLOT -> {
                val saved = VelaHostStore.load(this).hosts.firstOrNull { it.id == incomingSpec.hostId }
                    ?: SavedVelaHost(
                        id = incomingSpec.hostId,
                        name = incomingSpec.hostName,
                        lanIp = incomingSpec.lanIp,
                        remoteIp = incomingSpec.remoteIp,
                        port = incomingSpec.port,
                        fingerprint = incomingSpec.fingerprint,
                        p2pEndpointId = incomingSpec.p2pEndpointId,
                        hostOs = incomingSpec.hostOs,
                        pairingToken = incomingSpec.pairingToken,
                        rfbUsername = incomingSpec.rfbUsername,
                        preferredDisplayTarget = incomingSpec.preferredDisplayTarget,
                        globalIpv6s = incomingSpec.globalIpv6s
                    )
                connectAdditionalHost(saved)
            }
        }
    }

    private fun buildHostSpecFromIntent(sourceIntent: Intent): HostSessionSpec {
        val rawHostId = sourceIntent.getStringExtra("host_id").orEmpty().trim()
        val hostName = sourceIntent.getStringExtra("name").orEmpty().ifBlank { "My Computer" }
        val lanIp = sourceIntent.getStringExtra("lan_ip").orEmpty().trim()
        val remoteIp = sourceIntent.getStringExtra("remote_ip").orEmpty().trim()
        val port = sourceIntent.getIntExtra("port", 47890)
        val pinnedFp = sourceIntent.getStringExtra("fingerprint").orEmpty().trim()
        val p2pEndpointId = sourceIntent.getStringExtra("p2p_endpoint_id").orEmpty().trim()
        val savedHostEntry = VelaHostStore.load(this).hosts.firstOrNull {
            rawHostId.isNotBlank() && it.id == rawHostId
        }
        val pairingToken = sourceIntent.getStringExtra("pairing_token").orEmpty().trim()
            .ifBlank { savedHostEntry?.pairingToken.orEmpty().trim() }
        val intentOs = sourceIntent.getStringExtra("host_os").orEmpty().trim()
        val hostOs = savedHostEntry?.normalizedOs?.takeIf { it.isNotBlank() }
            ?: intentOs.takeIf { it.isNotBlank() }
            ?: "macos"
        val effectiveHostId = rawHostId.ifBlank {
            savedHostEntry?.id
                ?: "session-${lanIp.ifBlank { remoteIp.ifBlank { hostName } }}-$port"
        }
        val rfbUser = savedHostEntry?.rfbUsername
            ?.takeIf { it.isNotBlank() }
            ?: getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
                .getString("rfb_username", "")
                .orEmpty()
        val ephemeralLanHints = sourceIntent.getStringArrayListExtra(EXTRA_EPHEMERAL_LAN_HINTS)
            ?.map { it.trim() }
            ?.filter { it.isNotEmpty() }
            ?: emptyList()
        val intentGlobalIpv6s = SavedVelaHost.sanitizeGlobalIpv6s(
            rawList = sourceIntent.getStringArrayListExtra(EXTRA_GLOBAL_IPV6S).orEmpty(),
            singleIpv6 = sourceIntent.getStringExtra("ipv6_ip")
        )
        val resolvedGlobalIpv6s = intentGlobalIpv6s.ifEmpty {
            savedHostEntry?.globalIpv6s.orEmpty()
        }
        return HostSessionSpec(
            hostId = effectiveHostId,
            hostName = hostName,
            hostOs = hostOs,
            lanIp = lanIp,
            remoteIp = remoteIp,
            port = port,
            fingerprint = pinnedFp.ifBlank { savedHostEntry?.fingerprint.orEmpty() },
            p2pEndpointId = p2pEndpointId.ifBlank { savedHostEntry?.p2pEndpointId.orEmpty() },
            pairingToken = pairingToken,
            rfbUsername = rfbUser,
            preferredDisplayTarget = savedHostEntry?.preferredDisplayTarget,
            ephemeralLanHints = ephemeralLanHints,
            globalIpv6s = resolvedGlobalIpv6s
        )
    }

    private fun supersedeByNewerSessionInstance() {
        android.util.Log.w("Vela", "SessionActivity superseded by newer instance; tearing down immediately")
        VelaDiagnosticLog.w("Session", "SessionActivity superseded by newer instance; tearing down immediately")
        markIntentionalDisconnect()
        cancelActiveStandbyRoam("superseded-instance")
        val closedSlots = sessionHub.closeAll(disconnectTransportsImmediately = false)
        for (slot in closedSlots) {
            slot.effectiveNativeClient()?.markPermanentlyClosed()
        }
        val nativeRfb = rfbClient
        sessionTeardownExecutor.execute {
            nativeRfb.disconnect()
            for (slot in closedSlots) {
                slot.transport.closePermanently()
            }
        }
        if (!isFinishing && !isDestroyed) {
            finish()
        }
    }

    override fun onStart() {
        super.onStart()
        val preResumeDecodedCount = pollCurrentNdkDecodedCount()
        var attachedBeforeResume = false
        val resumedFromBg = sessionHub.setActivityInBackground(false) {
            val active = sessionHub.activeSlot
            val surf = videoDecodeRoute.activeSurface?.takeIf { it.isValid }
            if (active != null && surf != null &&
                (!active.surfaceAttached || !videoDecodeRoute.isBoundTo(surf, active.hostId, active.connectGeneration))
            ) {
                attachActiveVideoSurface(surf, allowKeyframeRequest = false)
                attachedBeforeResume = true
            }
        }
        val activeAfterForeground = sessionHub.activeSlot
        val effectiveAudioEnabled = activeAfterForeground?.audioEnabled ?: sessionStore.current.remoteAudioEnabled
        audioPlayer?.setMuted(
            shouldMuteLocalAudioPlayer(
                isActivityInBackground = sessionHub.isActivityInBackground,
                slotAudioEnabled = effectiveAudioEnabled
            )
        )
        if (!resumedFromBg && !attachedBeforeResume) {
            val surf = videoDecodeRoute.activeSurface?.takeIf { it.isValid }
            if (activeAfterForeground != null && surf != null &&
                (!activeAfterForeground.surfaceAttached ||
                    !videoDecodeRoute.isBoundTo(surf, activeAfterForeground.hostId, activeAfterForeground.connectGeneration))
            ) {
                attachActiveVideoSurface(surf, allowKeyframeRequest = activeAfterForeground.helloAcked)
            }
        }
        if (activeAfterForeground != null) {
            val keepLive = currentLockDecision().keepLiveStream
            val armResumeRecovery = shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = resumedFromBg,
                stillPausedByBackground = activeAfterForeground.videoPausedByBackground,
                isConnected = activeAfterForeground.isConnected,
                helloAcked = activeAfterForeground.helloAcked,
                keepLiveStream = keepLive,
                isMacLocked = isMacLocked
            )
            if (armResumeRecovery) {
                awaitingSurfaceResumeFrame = true
                if (surfaceResumeCoverBitmap == null) {
                    surfaceResumeCoverBitmap = resolveCachedActivePreview()
                }
                syncPresenterTransitionActive()
                if (videoDecodeRoute.ndkActive) {
                    startNdkTelemetryPolling(
                        initialLastDecoded = resolveNdkTelemetryInitialDecodedCount(
                            armResumeRecovery = true,
                            preResumeDecodedCount = preResumeDecodedCount
                        )
                    )
                }
                scheduleSurfaceResumeRetries(activeAfterForeground.hostId, activeAfterForeground.connectGeneration)
                scheduleFirstFrameWatchdog(activeAfterForeground.hostId, activeAfterForeground.connectGeneration)
            } else {
                if (videoDecodeRoute.ndkActive && ndkTelemetryPollJob?.isActive != true) {
                    startNdkTelemetryPolling()
                }
                if (activeAfterForeground.isConnected &&
                    activeAfterForeground.helloAcked &&
                    !sessionStore.current.hasFirstFrame &&
                    keepLive &&
                    !isMacLocked
                ) {
                    scheduleFirstFrameWatchdog(activeAfterForeground.hostId, activeAfterForeground.connectGeneration)
                }
            }
        }
        acquireLowLatencyWifiLock()
        registerGamepadInputDeviceListener()
        syncHardwareGamepads(
            sendProtocolUpdates = sessionStore.current.isConnected &&
                shouldSyncGamepadsToHost(activityForegroundForDirectAudio)
        )
    }

    override fun onResume() {
        super.onResume()
        activityForegroundForDirectAudio = true
        sessionHub.retryActiveForegroundMediaResume()
        syncDirectAaudioSinkBinding()
        syncVideoUltraLowLatencyMode()
        applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
        updateForegroundServiceNotification()
        refreshKeepaliveHealth()
        if (sessionStore.current.isConnected) {
            syncAllActiveGamepadsToHost(client)
        }

        val activeSlot = sessionHub.activeSlot
        val nowMs = SystemClock.uptimeMillis()
        val activeConnected = activeSlot?.isConnected == true && activeSlot.helloAcked
        val lastPongMs = activeSlot?.lastPongAtMs ?: sessionStore.current.lastPongAtMs
        val slotGen = activeSlot?.connectGeneration?.toLong() ?: connectGeneration.toLong()
        val probeTimestampUs = SystemClock.elapsedRealtimeNanos() / 1000L
        when (val probe = backgroundResumeProbe.onResume(nowMs, activeConnected, lastPongMs, slotGen, probeTimestampUs)) {
            is ResumeProbeDecision.ProbeNow -> {
                cancelResumeProbeTimeout()
                val probeId = probe.probeId
                val targetClient = activeSlot?.effectiveNativeClient() ?: client
                lifecycleScope.launch(Dispatchers.IO) {
                    targetClient.sendPing(probeTimestampUs)
                }
                val timeoutTask = Runnable {
                    resumeProbeTimeoutRunnable = null
                    if (intentionalDisconnect || isDestroyed || isFinishing) return@Runnable
                    val currentSlot = sessionHub.activeSlot ?: return@Runnable
                    val currentGen = currentSlot.connectGeneration.toLong()
                    if (backgroundResumeProbe.onProbeTimeout(probeId, currentGen)) {
                        VelaDiagnosticLog.w(
                            "Session",
                            "Resume QUIC probe #$probeId timed out; reconnecting active host ${currentSlot.hostId}"
                        )
                        rfbSocketLiveness.markSuspectStale()
                        sessionStore.onNetworkRoamingReconnect(getString(R.string.session_network_foreground_return), clearError = true)
                        initiateConnectForSlot(currentSlot.hostId, isAutoReconnect = true)
                    }
                }
                resumeProbeTimeoutRunnable = timeoutTask
                mainHandler.postDelayed(timeoutTask, probe.timeoutMs)
            }
            ResumeProbeDecision.NotConnected,
            ResumeProbeDecision.HealthyNoProbe -> {
                cancelResumeProbeTimeout()
            }
        }
        maybeTriggerAutoBiometricUnlock()
        if (hasWindowFocus()) {
            val (cw, ch) = currentContainerSize()
            scheduleGeometryResizeCheck(cw, ch)
        }
    }

    override fun onPause() {
        activityForegroundForDirectAudio = false
        syncVideoUltraLowLatencyMode()
        pendingResumeGeometrySettle = true
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        geometryResizeDebounce = null
        unbindDirectAaudioSink()
        val activeSlot = sessionHub.activeSlot
        if (sessionStore.current.isConnected && sessionStore.current.hasFirstFrame && !isMacLocked) {
            captureActiveSurfacePreviewAsync(activeSlot?.hostId, activeSlot?.activeDisplayId.orEmpty())
        }
        gamepadRumbleEngine?.stopAll()
        disconnectAllActiveGamepads(sendDisconnectControl = sessionStore.current.isConnected)
        cancelTvGamepadChordTimer()
        tvGamepadChordDetector.reset()
        super.onPause()
    }

    override fun onStop() {
        activityForegroundForDirectAudio = false
        syncVideoUltraLowLatencyMode()
        cancelSurfaceResumeRetries()
        cancelFirstFrameWatchdog()
        sessionHub.setActivityInBackground(true)
        stopNdkTelemetryPolling()
        pendingResumeGeometrySettle = true
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        geometryResizeDebounce = null
        unbindDirectAaudioSink()
        audioPlayer?.setMuted(true)
        audioPlayer?.resetStream()
        val nowMs = SystemClock.uptimeMillis()
        cancelResumeProbeTimeout()
        backgroundResumeProbe.onEnterBackground(nowMs)
        rfbSocketLiveness.onActivityStoppedWhileRfbOpen(rfbConnected, rfbPaused)
        gamepadRumbleEngine?.stopAll()
        disconnectAllActiveGamepads(sendDisconnectControl = sessionStore.current.isConnected)
        unregisterGamepadInputDeviceListener()
        flushActiveHostInputBeforeTransition()
        stopClientMicCapture(notifyHost = sessionStore.current.isConnected)
        releaseMousePointerCapture()
        releaseLowLatencyWifiLock()
        super.onStop()
    }

    override fun finish() {
        markIntentionalDisconnect()
        super.finish()
    }

    private fun handleSessionBackPressed() {
        val snap = sessionStore.current
        val allowLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = snap.isConnected,
            authRejected = snap.authRejected,
            reconnectExhausted = snap.reconnectExhausted
        )
        val effectiveRfbUnlockOpen = showRfbUnlockUi && (allowLockOverlay || manualRfbUnlockRequested)
        val nowMs = SystemClock.uptimeMillis()
        val action = SessionBackGuard.decide(
            state = SessionBackGuard.State(
                showRfbUnlockUi = effectiveRfbUnlockOpen,
                showWindowsPasswordDialog = showWindowsPasswordDialog,
                hasExternalExpandedOverlay = externalExpandedOverlayActive,
                showTapQuickSwitcher = showTapQuickSwitcher,
                showShortcutEditorSheet = snap.showShortcutEditorSheet,
                showGestureSettingsSheet = snap.showGestureSettingsSheet,
                showGamepadSettingsSheet = snap.showGamepadSettingsSheet,
                showMoreSheet = snap.showMoreSheet,
                hasControlCenterSubPage = snap.controlCenterSubPage != ControlCenterSubPage.ROOT,
                showTvSessionControl = tvSessionControlVisible,
                showWindowsSheet = snap.showWindowsSheet,
                hasVoiceCapsule = snap.voiceCapsuleText != null,
                hasPendingIncomingFileOffer = snap.pendingIncomingFileOffer != null,
                hasAxInspectSnapshot = snap.axInspectSnapshot != null,
                hasFocusNotice = snap.focusNotice != null,
                virtualGamepadEditMode = snap.virtualGamepadEditMode,
                isTvMode = isTvMode,
                isConnected = snap.isConnected,
                isReconnecting = snap.isReconnecting
            ),
            nowMs = nowMs,
            lastBackPressMs = lastBackPressMs
        )
        when (action) {
            SessionBackGuard.Action.DISMISS_RFB_UNLOCK_UI -> {
                if (rfbConnected) {
                    stopRfbUnlock(hideUi = !isMacLocked)
                    lastBackPressMs = 0L
                } else if (!isMacLocked) {
                    stopRfbUnlock(hideUi = true)
                    manualRfbUnlockRequested = false
                    lastBackPressMs = 0L
                } else {
                    val delta = nowMs - lastBackPressMs
                    if (lastBackPressMs > 0L && delta in 0L..SessionBackGuard.DOUBLE_BACK_WINDOW_MS) {
                        lastBackPressMs = 0L
                        stopRfbUnlock(hideUi = true)
                        finish()
                    } else {
                        lastBackPressMs = nowMs
                        showToast("电脑已锁屏，再按一次返回将断开连接", SessionBackGuard.DOUBLE_BACK_WINDOW_MS)
                    }
                }
            }
            SessionBackGuard.Action.DISMISS_WINDOWS_PASSWORD_DIALOG -> {
                showWindowsPasswordDialog = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_EXTERNAL_OVERLAY -> {
                onDismissExternalExpandedOverlay?.invoke()
                externalExpandedOverlayActive = false
                externalOverlayCapturesInput = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_TAP_QUICK_SWITCHER -> {
                showTapQuickSwitcher = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_SHORTCUT_EDITOR -> {
                sessionStore.dismissSubSheetWithControlCenterReturn(dismissShortcutEditor = true)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_GESTURE_SETTINGS_SHEET -> {
                sessionStore.dismissSubSheetWithControlCenterReturn(dismissGesture = true)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_GAMEPAD_SETTINGS_SHEET -> {
                sessionStore.dismissSubSheetWithControlCenterReturn(dismissGamepad = true)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.POP_CONTROL_CENTER_SUB_PAGE -> {
                sessionStore.popControlCenterSubPage()
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_MORE_DRAWER -> {
                sessionStore.setShowMoreSheet(false)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_TV_SESSION_CONTROL -> {
                tvSessionControlVisible = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_WINDOWS_DRAWER -> {
                sessionStore.setShowWindowsSheet(false)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_VOICE_CAPSULE -> {
                cancelVoiceDraftSession()
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_INCOMING_FILE_OFFER -> {
                snap.pendingIncomingFileOffer?.let { offer ->
                    respondToDisplayedFileOffer(snap.activeHostId, offer, accept = false)
                }
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_AX_INSPECT -> {
                sessionStore.dismissAxInspect()
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_FOCUS_NOTICE -> {
                sessionStore.setFocusNotice(null)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.EXIT_VIRTUAL_GAMEPAD_EDIT_MODE -> {
                sessionStore.setVirtualGamepadEditMode(false)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.OPEN_TV_SESSION_CONTROL -> {
                updateTvSessionControlVisible(true)
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.WARN_PRESS_BACK_AGAIN -> {
                lastBackPressMs = nowMs
                showToast(getString(R.string.session_double_back_disconnect), SessionBackGuard.DOUBLE_BACK_WINDOW_MS)
            }
            SessionBackGuard.Action.DISCONNECT_AND_EXIT -> {
                lastBackPressMs = 0L
                finish()
            }
        }
        syncSessionInputOwner()
    }

    private fun markIntentionalDisconnect() {
        val alreadyMarked = intentionalDisconnect
        intentionalDisconnect = true
        gamepadRumbleEngine?.stopAll()
        disconnectAllActiveGamepads(sendDisconnectControl = !alreadyMarked && sessionStore.current.isConnected)
        stopClientMicCapture(notifyHost = !alreadyMarked && sessionStore.current.isConnected)
        stopTelemetryPingLoop()
        stopStandbyKeepaliveLoop()
        clearPendingUnlockRetry()
        reconnectBackoff.cancel()
        reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
        reconnectRunnable = null
        for (runnable in slotReconnectRunnables.values) {
            mainHandler.removeCallbacks(runnable)
        }
        slotReconnectRunnables.clear()
        cancelRoamingAndOfflineTimers()
        for (runnable in displayThumbnailWarmupRunnables.values) {
            mainHandler.removeCallbacks(runnable)
        }
        displayThumbnailWarmupRunnables.clear()
        for (slot in sessionHub.allSlots()) {
            slot.intentionalDisconnect = true
            slot.reconnectBackoff.cancel()
            if (!alreadyMarked && slot.isConnected) {
                slot.transport.sendDisconnect()
            }
            slot.effectiveNativeClient()?.markPermanentlyClosed()
        }
        cancelActiveStandbyRoam("intentional-disconnect")
    }

    private fun initiateConnect(isAutoReconnect: Boolean) {
        val activeId = sessionHub.activeHostId ?: connectHostId
        if (activeId.isNotBlank()) {
            initiateConnectForSlot(activeId, isAutoReconnect)
        }
    }

    private fun initiateConnectForSlot(
        hostId: String,
        isAutoReconnect: Boolean,
        handoffAddr: String? = null
    ) {
        if (intentionalDisconnect || isDestroyed || isFinishing ||
            !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
        ) return
        val slot = sessionHub.getSlot(hostId) ?: return
        if (slot.intentionalDisconnect) return
        if (activeStandbyRoam?.hostId == hostId) {
            cancelActiveStandbyRoam("standard-connect")
        }
        val nativeClient = slot.effectiveNativeClient() ?: return
        val generation = ++slot.connectGeneration
        clearInterruptedFileTransfers(hostId)
        thumbnailBudgeter.invalidateHost(hostId)
        slot.isTransportConnected = false
        slot.helloAcked = false
        if (!isAutoReconnect) {
            slot.lastError = ""
        }
        if (sessionHub.isActive(hostId)) {
            connectGeneration = generation
            presenter?.activeStillGuard = slot.connection.stillFrameGuard
            helloAckedForCurrentConn = false
            cancelResumeProbeTimeout()
            backgroundResumeProbe.reset()
            clearSurfaceResumeCover()
            clearRotationTransition()
            cancelFirstFrameWatchdog()
            // Direct roaming/liveness reconnects bump `connectGeneration` before the old
            // transport's `onDisconnected` callback arrives. Always reset the decode route and
            // detach the prior surface holder now so the brand-new native handle is guaranteed
            // to call `attachVideoSurface` on `onSlotConnected` instead of hitting a stale
            // `ndkActive == true` / `surfaceAttached == true` short-circuit.
            stopNdkTelemetryPolling()
            if (videoDecodeRoute.onDisconnected()) {
                sessionHub.detachAllSurfaces()
            }
            presenter?.detachSurface()
            unbindDirectAaudioSink()
            audioPlayer?.resetStream()
            switchTransitionCoordinator.bindTargetGeneration(
                token = switchTransitionCoordinator.currentToken,
                targetHostId = hostId,
                newGeneration = generation
            )
            presenter?.resetFirstFrameNotification()
            syncPresenterTransitionActive()
        }
        slot.status = if (isAutoReconnect) HostSlotStatus.RECONNECTING else HostSlotStatus.CONNECTING
        val savedForSession = VelaHostStore.load(this).hosts.firstOrNull { it.id == hostId }
        val effectiveFp = slot.spec.fingerprint.ifBlank {
            savedForSession?.fingerprint.orEmpty()
        }
        val effectiveP2pId = slot.spec.p2pEndpointId.ifBlank {
            savedForSession?.p2pEndpointId.orEmpty().trim()
        }
        val p2pEnabled = VelaAppPrefs.isP2pEnabled(this@SessionActivity)
        val customRelayUrl = VelaAppPrefs.getCustomRelayUrl(this@SessionActivity)
        val usbMode = VelaAppPrefs.getUsbTransportMode(this@SessionActivity)
        val endpoints = slot.spec.connectEndpoints
        val (effectiveEndpoints, effectiveP2pEnabled) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = usbMode,
            endpoints = endpoints,
            p2pEnabled = p2pEnabled
        )
        val port = slot.spec.port
        refreshHostSummaries()

        lifecycleScope.launch(Dispatchers.IO) {
            // Wait for any previous session's serial teardown to finish cleanly before dialing,
            // then re-verify cancellation/destruction/generation before opening any native handle.
            val canDial = SessionConnectGate.awaitTeardownAndShouldDial(
                teardownExecutor = sessionTeardownExecutor,
                timeoutMs = 1500L
            ) {
                coroutineContext.isActive &&
                    generation == slot.connectGeneration &&
                    !slot.intentionalDisconnect &&
                    !intentionalDisconnect &&
                    !isDestroyed &&
                    !isFinishing &&
                    ActiveSessionOwnership.default.isOwner(sessionOwnershipToken) &&
                    sessionHub.getSlot(hostId) === slot &&
                    !nativeClient.isPermanentlyClosed
            }
            if (!canDial) return@launch

            if (!isAutoReconnect && sessionHub.isActive(hostId)) {
                withContext(Dispatchers.Main) {
                    if (isActiveSlotGeneration(hostId, generation) &&
                        !intentionalDisconnect && !isDestroyed && !isFinishing &&
                        ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
                    ) {
                        sessionStore.onInitialConnectAttempt()
                    }
                }
            }
            if (!coroutineContext.isActive ||
                !SlotGenerationGate.isCurrent(slot, generation) ||
                intentionalDisconnect ||
                isDestroyed ||
                isFinishing ||
                !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken) ||
                sessionHub.getSlot(hostId) !== slot ||
                nativeClient.isPermanentlyClosed
            ) {
                return@launch
            }
            val ok = nativeClient.connectEx(
                endpoints = effectiveEndpoints,
                pinnedFingerprint = effectiveFp,
                p2pEndpointId = effectiveP2pId,
                p2pEnabled = effectiveP2pEnabled,
                customRelayUrl = customRelayUrl,
                callback = SlotNativeCallback(slot, generation),
                usbTransportMode = usbMode,
                handoffAddr = handoffAddr
            )
            if (!ok) {
                mainHandler.post {
                    if (!SlotGenerationGate.isCurrent(slot, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                        return@post
                    }
                    if (isAutoReconnect) {
                        scheduleAutoReconnectForSlot(hostId)
                    } else {
                        val usbOnlyFailure = usbMode == UsbTransportMode.USB_ONLY
                        val failureText = if (usbOnlyFailure) {
                            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage(slot.lastError)
                        } else {
                            getString(R.string.session_connect_failed_udp_format, port)
                        }
                        slot.status = HostSlotStatus.DISCONNECTED
                        slot.reconnectExhausted = true
                        slot.statusText = failureText
                        persistHostMetadataAsync(
                            hostId = hostId,
                            lastSessionOutcome = HomeHostHierarchy.OUTCOME_OFFLINE
                        )
                        if (sessionHub.isActive(hostId)) {
                            sessionStore.onInitialConnectFailed(
                                port = port,
                                overrideStatusText = if (usbOnlyFailure) failureText else null
                            )
                        }
                        refreshHostSummaries()
                        updateForegroundServiceNotification()
                    }
                }
            }
        }
    }

    private fun scheduleAutoReconnect() {
        val activeId = sessionHub.activeHostId ?: connectHostId
        if (activeId.isNotBlank()) {
            scheduleAutoReconnectForSlot(activeId)
        }
    }

    private fun scheduleAutoReconnectForSlot(
        hostId: String,
        immediateFirstAttempt: Boolean = false,
        handoffAddr: String? = null
    ) {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val slot = sessionHub.getSlot(hostId) ?: return
        if (slot.intentionalDisconnect) return
        slotReconnectRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
        val handoffMode = slot.reconnectBackoff.mode == ReconnectBackoff.ReconnectMode.SESSION_HANDOFF
        val delayMs = slot.reconnectBackoff.nextDelayMs()
        if (delayMs == null) {
            slot.lastDisconnectWasSessionHandoff = false
            slot.status = HostSlotStatus.DISCONNECTED
            slot.reconnectExhausted = true
            slot.statusText = getString(R.string.session_reconnect_failed)
            persistHostMetadataAsync(
                hostId = hostId,
                lastSessionOutcome = HomeHostHierarchy.OUTCOME_OFFLINE
            )
            if (sessionHub.isActive(hostId)) {
                sessionStore.onAutoReconnectExhausted()
            }
            refreshHostSummaries()
            updateForegroundServiceNotification()
            return
        }
        slot.status = HostSlotStatus.RECONNECTING
        slot.reconnectExhausted = false
        slot.statusText = if (handoffMode) {
            if (WindowsLockUnlockPolicy.isWindowsHost(slot.spec.hostOs)) {
                getString(R.string.session_switching_win_desktop)
            } else {
                getString(R.string.session_switching_desktop)
            }
        } else {
            getString(R.string.session_reconnecting_attempt_format, slot.reconnectBackoff.attemptCount, slot.reconnectBackoff.maxAttempts)
        }
        if (sessionHub.isActive(hostId)) {
            sessionStore.onAutoReconnectScheduled(
                attempt = slot.reconnectBackoff.attemptCount,
                maxAttempts = slot.reconnectBackoff.maxAttempts,
                isSessionHandoff = handoffMode
            )
        }
        refreshHostSummaries()
        val scheduledGeneration = slot.connectGeneration
        val task = Runnable {
            slotReconnectRunnables.remove(hostId)
            val latestSlot = sessionHub.getSlot(hostId) ?: return@Runnable
            if (latestSlot !== slot || latestSlot.connectGeneration != scheduledGeneration ||
                (handoffMode && !sessionHub.isActive(hostId))
            ) return@Runnable
            if (latestSlot.intentionalDisconnect || intentionalDisconnect || isDestroyed || isFinishing || latestSlot.reconnectBackoff.isCancelled) {
                return@Runnable
            }
            initiateConnectForSlot(hostId, isAutoReconnect = true, handoffAddr = handoffAddr)
        }
        slotReconnectRunnables[hostId] = task
        // Consume the normal attempt budget even when the probe already waited for a reply.
        val immediate = immediateFirstAttempt && slot.reconnectBackoff.attemptCount == 1
        mainHandler.postDelayed(task, if (immediate) 0L else delayMs)
    }

    private fun retryManualReconnect(bypassDebounce: Boolean = false) {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val activeSlot = sessionHub.activeSlot ?: return
        val nowMs = SystemClock.elapsedRealtime()
        if (!bypassDebounce &&
            UsbAutoSwitchPolicy.shouldThrottleManualRetry(
                nowMs = nowMs,
                lastManualRetryMs = lastManualRetryElapsedMs
            )
        ) {
            VelaDiagnosticLog.i("Session", "retryManualReconnect throttled (debounce)")
            return
        }
        if (!bypassDebounce) {
            lastManualRetryElapsedMs = nowMs
        }
        cancelResumeProbeTimeout()
        backgroundResumeProbe.reset()
        slotReconnectRunnables.remove(activeSlot.hostId)?.let { mainHandler.removeCallbacks(it) }
        activeSlot.reconnectBackoff.reset()
        activeSlot.reconnectExhausted = false
        activeSlot.authRejected = false
        activeSlot.lastError = ""
        activeSlot.status = HostSlotStatus.RECONNECTING
        activeSlot.statusText = getString(R.string.session_reconnecting_now)
        sessionStore.onManualReconnectStarted()
        initiateConnectForSlot(activeSlot.hostId, isAutoReconnect = false)
    }

    private fun maybeScheduleUsbAutoSwitchProbe(epoch: Long) {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val state = sessionStore.current
        val currentPath = ConnectionPathClassifier.classify(state.connectedAddr)
        if (!UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = state.usbTransportMode,
                isConnected = state.isConnected,
                currentPathKind = currentPath,
                remoteScreenLocked = isMacLocked,
                attachEpoch = epoch,
                lastAutoSwitchedEpoch = lastAutoSwitchedUsbEpoch
            )
        ) {
            return
        }
        usbAutoSwitchJob?.cancel()
        usbAutoSwitchJob = lifecycleScope.launch(Dispatchers.IO) {
            var elapsedMs = 0L
            for (targetDelayMs in UsbAutoSwitchPolicy.USB_PROBE_DELAYS_MS) {
                val waitMs = (targetDelayMs - elapsedMs).coerceAtLeast(0L)
                if (waitMs > 0L) {
                    delay(waitMs)
                }
                elapsedMs = targetDelayMs
                if (!isActive || intentionalDisconnect || isDestroyed || isFinishing) return@launch
                if (probeUsbAdbBridgePort()) {
                    withContext(Dispatchers.Main) {
                        if (intentionalDisconnect || isDestroyed || isFinishing) return@withContext
                        val latest = sessionStore.current
                        val latestPath = ConnectionPathClassifier.classify(latest.connectedAddr)
                        if (UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                                mode = latest.usbTransportMode,
                                isConnected = latest.isConnected,
                                currentPathKind = latestPath,
                                remoteScreenLocked = isMacLocked,
                                attachEpoch = epoch,
                                lastAutoSwitchedEpoch = lastAutoSwitchedUsbEpoch
                            )
                        ) {
                            lastAutoSwitchedUsbEpoch = epoch
                            showToast(getString(R.string.session_usb_adb_detected), 2400L)
                            retryManualReconnect(bypassDebounce = true)
                        }
                    }
                    return@launch
                }
            }
        }
    }

    private fun probeUsbAdbBridgePort(
        port: Int = UsbAutoSwitchPolicy.USB_ADB_BRIDGE_PORT,
        timeoutMs: Int = 150
    ): Boolean = UsbAutoSwitchPolicy.probeBridgeSocketAlive(
        port = port,
        connectTimeoutMs = timeoutMs
    )

    private fun startSessionForegroundService(remoteAddr: String) {
        updateForegroundServiceNotification(fallbackAddr = remoteAddr)
    }

    private fun updateForegroundServiceNotification(fallbackAddr: String = "") {
        if (!ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)) {
            return
        }
        val hasLiveOrReconnecting = sessionHub.hasAnyConnectedOrReconnectingSlot()
        val isForegroundEligible = lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        when (
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hasLiveOrReconnecting,
                intentionalDisconnect = intentionalDisconnect,
                activityDestroyedOrFinishing = isDestroyed || isFinishing,
                isForegroundEligible = isForegroundEligible
            )
        ) {
            VelaSessionService.ForegroundServiceAction.STOP -> {
                VelaSessionService.stop(this)
            }
            VelaSessionService.ForegroundServiceAction.SKIP_BACKGROUND -> {
                // Defer `startForegroundService` until `onResume()` to honor Android 12-16 FGS rules.
            }
            VelaSessionService.ForegroundServiceAction.START_OR_UPDATE -> {
                val active = sessionHub.activeSlot
                val connectedSlot = active?.takeIf { it.isConnected }
                    ?: sessionHub.allSlots().firstOrNull { it.isConnected }
                val addr = connectedSlot?.connectedAddr?.ifBlank { fallbackAddr }
                    ?: active?.connectedAddr?.ifBlank { fallbackAddr }
                    ?: fallbackAddr
                val name = connectedSlot?.spec?.hostName
                    ?: active?.spec?.hostName
                    ?: connectHostName
                VelaSessionService.start(
                    context = this,
                    remoteAddr = addr,
                    hostName = name,
                    standbyCount = sessionHub.standbyCount
                )
            }
        }
        refreshKeepaliveHealth()
    }

    private fun refreshKeepaliveHealth() {
        sessionStore.setKeepaliveHealth(VelaSessionService.inspectKeepaliveHealth(this))
    }

    private fun maybeRequestNotificationPermissionOnce() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val granted = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.POST_NOTIFICATIONS
        ) == PackageManager.PERMISSION_GRANTED
        if (VelaSessionService.needsRuntimeNotificationPermission(Build.VERSION.SDK_INT, granted) &&
            !VelaAppPrefs.hasPromptedNotifications(this)
        ) {
            VelaAppPrefs.setHasPromptedNotifications(this, true)
            runCatching {
                postNotificationsPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    private fun handleFixKeepaliveHealthAction() {
        val health = VelaSessionService.inspectKeepaliveHealth(this)
        sessionStore.setKeepaliveHealth(health)
        if (!health.notificationsGranted) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                val runtimeGranted = ContextCompat.checkSelfPermission(
                    this,
                    Manifest.permission.POST_NOTIFICATIONS
                ) == PackageManager.PERMISSION_GRANTED
                if (VelaSessionService.needsRuntimeNotificationPermission(Build.VERSION.SDK_INT, runtimeGranted) &&
                    !VelaAppPrefs.hasPromptedNotifications(this)
                ) {
                    VelaAppPrefs.setHasPromptedNotifications(this, true)
                    runCatching {
                        postNotificationsPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
                    }
                    return
                }
            }
            runCatching {
                startActivity(VelaSessionService.buildNotificationSettingsIntent(this))
            }
            return
        }
        runCatching {
            startActivity(VelaSessionService.buildBatteryOptimizationIntent(this))
        }
    }

    private fun cancelResumeProbeTimeout() {
        resumeProbeTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        resumeProbeTimeoutRunnable = null
    }

    private fun toggleAutoImeLock() {
        val newLocked = !sessionStore.current.autoImeLocked
        // Session-scoped auto-IME pause: never silently overwrite the user's global
        // `autoShowKeyboard` preference from the in-session dock long-press.
        sessionStore.setAutoImeLocked(newLocked)
        showToast(
            if (newLocked) {
                getString(R.string.dock_toast_auto_ime_paused)
            } else {
                getString(R.string.dock_toast_auto_ime_resumed)
            },
            2000L
        )
    }

    private fun cancelVoiceDraftSession() {
        voiceDraftGuard.onCancelledOrCommitted()
        runCatching { speechRecognizer?.cancel() }
        sessionStore.setListeningVoice(false)
        sessionStore.setVoiceCapsuleText(null)
    }

    private fun clearReturnAllWindowsConfirmation() {
        returnAllWindowsTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        returnAllWindowsTimeoutRunnable = null
        returnAllWindowsTracker.reset()
    }

    private fun requestReturnAllWindowsWithConfirmation(isVirtualDisplay: Boolean) {
        if (!sessionStore.current.isConnected) {
            showToast("当前未连接，无法归位窗口", 1600L)
            return
        }
        returnAllWindowsTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        val gen = returnAllWindowsTracker.beginRequest(isVirtualDisplay)
        client.returnAllWindows()
        showToast(WindowSwitcherDisplayPolicy.copyForDisplay(isVirtualDisplay).returnAllInProgressToast, 1800L)
        mainHandler.postDelayed({
            if (returnAllWindowsTracker.isPending && returnAllWindowsTracker.pendingGeneration == gen && sessionStore.current.isConnected) {
                client.requestWindows()
            }
        }, 350L)
        mainHandler.postDelayed({
            if (returnAllWindowsTracker.isPending && returnAllWindowsTracker.pendingGeneration == gen && sessionStore.current.isConnected) {
                client.requestWindows()
            }
        }, 1200L)
        val timeoutTask = Runnable {
            returnAllWindowsTimeoutRunnable = null
            if (returnAllWindowsTracker.onTimeout(gen) == ReturnAllWindowsConfirmationTracker.Outcome.TIMED_OUT_PARTIAL) {
                showToast("部分窗口尚未确认归位，请稍后刷新查看", 2200L)
            }
        }
        returnAllWindowsTimeoutRunnable = timeoutTask
        mainHandler.postDelayed(timeoutTask, 4_000L)
    }

    private fun clearRefreshRateConfirmation() {
        refreshRateTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        refreshRateTimeoutRunnable = null
        refreshRateConfirmTracker.reset()
    }

    private fun requestRefreshRateChangeWithConfirmation(selectedHz: Int) {
        sessionStore.setPreferredRefreshHz(selectedHz)
        VelaAppPrefs.setPreferredRefreshHz(this@SessionActivity, selectedHz)
        val resolvedHz = effectiveTargetRefreshHz()
        applyPreferredWindowRefreshRate(resolvedHz)
        clearRefreshRateConfirmation()
        if (!sessionStore.current.isConnected) {
            showToast("刷新率偏好已设为 ${resolvedHz}Hz（重连后生效）", 1800L)
            return
        }
        val sent = client.sendRefreshRate(resolvedHz)
        if (!sent) {
            showToast("刷新率请求发送失败，请检查连接", 1800L)
            return
        }
        val fenceTsUs = SystemClock.elapsedRealtimeNanos() / 1000L
        val gen = refreshRateConfirmTracker.beginRequest(resolvedHz, fenceTsUs)
        showToast("已请求切换刷新率至 ${resolvedHz}Hz…", 1800L)
        lifecycleScope.launch(Dispatchers.IO) {
            client.sendPing(fenceTsUs)
        }
        val timeoutTask = Runnable {
            refreshRateTimeoutRunnable = null
            if (refreshRateConfirmTracker.onTimeout(gen)) {
                showToast("主机未响应刷新率请求，仍保持当前刷新率", 2200L)
            }
        }
        refreshRateTimeoutRunnable = timeoutTask
        mainHandler.postDelayed(timeoutTask, 4_000L)
    }

    private fun updateTouchpadConfig(newConfig: TouchpadTuningConfig) {
        val clean = newConfig.sanitized()
        sessionStore.setTouchpadConfig(clean)
        gestureEngine?.updateConfig(clean)
        VelaAppPrefs.saveTouchpadTuningConfig(this, clean)
    }

    // ── Gamepad Hardware, Virtual Overlay & Rumble Lifecycle ──────────────────────────────────

    private fun registerGamepadInputDeviceListener() {
        if (inputDeviceListenerRegistered) return
        val im = inputManager ?: return
        runCatching {
            im.registerInputDeviceListener(gamepadInputDeviceListener, mainHandler)
            inputDeviceListenerRegistered = true
        }
    }

    private fun unregisterGamepadInputDeviceListener() {
        if (!inputDeviceListenerRegistered) return
        inputDeviceListenerRegistered = false
        runCatching {
            inputManager?.unregisterInputDeviceListener(gamepadInputDeviceListener)
        }
    }

    private fun currentHardwareSlotMap(): LinkedHashMap<Int, GamepadDeviceDescriptor> {
        val bridge = hardwareGamepadBridge ?: return LinkedHashMap()
        val out = LinkedHashMap<Int, GamepadDeviceDescriptor>(GAMEPAD_MAX_SLOTS)
        for (slot in 0 until GAMEPAD_MAX_SLOTS) {
            bridge.descriptorForSlot(slot)?.let { out[slot] = it }
        }
        return out
    }

    private fun dispatchGamepadSnapshot(snapshot: GamepadSnapshot, reliableEdge: Boolean) {
        if (!sessionStore.current.isConnected || isSwitchTransitionBlockingInput()) return
        markRemoteInputActivity()
        client.sendFastGamepadState(snapshot, reliableEdge)
    }

    private fun handleVirtualGamepadFrame(frame: VirtualGamepadFrame) {
        val slot = activeVirtualGamepadSlot ?: return
        val snapshot = GamepadSnapshot(
            slot = slot,
            buttons = frame.buttons,
            lx = frame.lx,
            ly = frame.ly,
            rx = frame.rx,
            ry = frame.ry,
            lt = frame.lt,
            rt = frame.rt
        )
        dispatchGamepadSnapshot(snapshot, frame.reliableEdge)
    }

    private fun requestVirtualGamepadReset() {
        if (sessionStore.current.virtualGamepadVisible || activeVirtualGamepadSlot != null) {
            virtualGamepadResetToken += 1
        }
    }

    private fun applyHardwareAnnouncementResult(result: HardwareSlotAnnouncementResult) {
        if (result.resetVirtualGamepad) {
            requestVirtualGamepadReset()
        }
        if (result.collidedWithVirtual) {
            activeVirtualGamepadSlot = result.nextVirtualGamepadSlot
            sessionStore.setVirtualGamepadSlot(result.nextVirtualGamepadSlot)
        }
        if (result.virtualGamepadPausedFull) {
            showToast(getString(R.string.session_gamepad_slots_full_paused), 2000L)
        }
    }

    private fun ensureHardwareGamepadPreRegistered(deviceId: Int, device: InputDevice?): Int? {
        val bridge = hardwareGamepadBridge ?: return null
        val knownSlot = bridge.activeSlotForDevice(deviceId)
        if (knownSlot != null) return knownSlot
        if (HardwareGamepadBridge.isGamepadDevice(device)) {
            handleHardwareGamepadAdded(deviceId, device)
            return bridge.activeSlotForDevice(deviceId)
        }
        return null
    }

    private fun unbindDirectAaudioSink() {
        val prevClient = synchronized(directAaudioBindLock) {
            val c = boundDirectAaudioClient
            boundDirectAaudioClient = null
            boundDirectAaudioHandle = 0L
            c
        }
        prevClient?.bindDirectAaudioSink(0L)
    }

    private fun syncDirectAaudioSinkBinding() {
        val player = audioPlayer
        val activeSlot = sessionHub.activeSlot
        val activeClient = activeSlot?.effectiveNativeClient()
        val eligible = !intentionalDisconnect &&
            !isDestroyed &&
            !isFinishing &&
            !sessionHub.isActivityInBackground &&
            activityForegroundForDirectAudio &&
            activeSlot != null &&
            activeSlot.isConnected &&
            activeSlot.audioEnabled &&
            activeClient != null &&
            player != null &&
            !player.isMuted() &&
            kotlin.math.abs(player.getPlaybackSpeed() - VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED) <= 0.01f &&
            !player.isLiveSpeechActive()
        val targetHandle = if (eligible) player.prepareDirectAaudioHandle() else 0L
        if (!eligible || targetHandle <= 0L) {
            unbindDirectAaudioSink()
            return
        }
        val prevToUnbind: VelaNativeClient?
        synchronized(directAaudioBindLock) {
            if (boundDirectAaudioClient === activeClient && boundDirectAaudioHandle == targetHandle) {
                return
            }
            prevToUnbind = if (boundDirectAaudioClient !== activeClient) boundDirectAaudioClient else null
            boundDirectAaudioClient = activeClient
            boundDirectAaudioHandle = targetHandle
        }
        prevToUnbind?.bindDirectAaudioSink(0L)
        if (!activeClient.bindDirectAaudioSink(targetHandle)) {
            synchronized(directAaudioBindLock) {
                if (boundDirectAaudioClient === activeClient && boundDirectAaudioHandle == targetHandle) {
                    boundDirectAaudioClient = null
                    boundDirectAaudioHandle = 0L
                }
            }
        }
    }

    private fun syncVideoUltraLowLatencyMode() {
        val snap = sessionStore.current
        val gamepadActive = snap.virtualGamepadVisible || snap.connectedHardwareGamepads.isNotEmpty()
        val ultraLowLatency = shouldEnableVideoUltraLowLatency(
            isForeground = activityForegroundForDirectAudio,
            gamepadActive = gamepadActive,
            relativeMouseForced = snap.relativeMouseForced
        )
        presenter?.setUltraLowLatencyMode(ultraLowLatency)
        sessionHub.activeSlot?.effectiveNativeClient()?.setVideoUltraLowLatency(ultraLowLatency)
    }

    private fun syncHardwareGamepads(sendProtocolUpdates: Boolean) {
        val bridge = hardwareGamepadBridge ?: return
        val previousSlots = currentHardwareSlotMap()
        bridge.syncConnectedDevices()
        val currentSlots = currentHardwareSlotMap()
        sessionStore.setConnectedHardwareGamepads(
            currentSlots.entries.map { (slot, desc) -> ConnectedGamepadUiItem(slot, desc) }
        )

        for (removedSlot in previousSlots.keys) {
            if (removedSlot !in currentSlots) {
                gamepadRumbleEngine?.apply(GamepadRumbleCommand(removedSlot, 0, 0, 0))
                if (sendProtocolUpdates && announcedHostGamepadSlots.remove(removedSlot)) {
                    client.sendGamepadDisconnect(removedSlot)
                }
            }
        }

        val collidedVpadSlot = activeVirtualGamepadSlot?.takeIf { it in currentSlots }
        if (collidedVpadSlot != null) {
            gamepadRumbleEngine?.apply(GamepadRumbleCommand(collidedVpadSlot, 0, 0, 0))
            if (sendProtocolUpdates && collidedVpadSlot in announcedHostGamepadSlots) {
                client.sendFastGamepadState(GamepadSnapshot.neutral(collidedVpadSlot), reliableEdge = true)
            }
            requestVirtualGamepadReset()
        }

        reconcileVirtualGamepadSlotLocked(
            occupiedHardwareSlots = currentSlots.keys,
            sendProtocolUpdates = sendProtocolUpdates
        )

        if (sendProtocolUpdates) {
            val mode = sessionStore.current.gamepadEmulationMode
            for ((slot, desc) in currentSlots) {
                if (slot !in announcedHostGamepadSlots ||
                    previousSlots[slot] != desc ||
                    slot == collidedVpadSlot
                ) {
                    client.sendGamepadConnect(slot, desc.defaultTargetKind(mode), desc.name)
                    announcedHostGamepadSlots.add(slot)
                }
            }
        }
        syncVideoUltraLowLatencyMode()
    }

    private fun handleHardwareGamepadAdded(deviceId: Int, device: InputDevice? = null) {
        val bridge = hardwareGamepadBridge ?: return
        val previousSlots = currentHardwareSlotMap()
        val previouslyKnownSlot = bridge.activeSlotForDevice(deviceId)
        val previousDescriptor = previouslyKnownSlot?.let { bridge.descriptorForSlot(it) }
        val slot = bridge.onInputDeviceAdded(
            deviceId = deviceId,
            deviceLookup = { id -> device ?: InputDevice.getDevice(id) }
        ) ?: return
        val desc = bridge.descriptorForSlot(slot) ?: return
        val connectedAndForeground = sessionStore.current.isConnected &&
            shouldSyncGamepadsToHost(activityForegroundForDirectAudio)
        if (previouslyKnownSlot == slot && previousDescriptor == desc) {
            if (connectedAndForeground && slot !in announcedHostGamepadSlots) {
                val mode = sessionStore.current.gamepadEmulationMode
                client.sendGamepadConnect(slot, desc.defaultTargetKind(mode), desc.name)
                announcedHostGamepadSlots.add(slot)
            }
            return
        }
        val occupied = currentHardwareSlotMap()
        sessionStore.setConnectedHardwareGamepads(
            occupied.entries.map { (s, d) -> ConnectedGamepadUiItem(s, d) }
        )
        val result = announceHardwareGamepadSlotWithVirtualMigration(
            hardwareSlot = slot,
            hardwareDescriptor = desc,
            occupiedHardwareSlots = occupied.keys,
            virtualGamepadVisible = sessionStore.current.virtualGamepadVisible,
            activeVirtualGamepadSlot = activeVirtualGamepadSlot,
            emulationMode = sessionStore.current.gamepadEmulationMode,
            isConnected = connectedAndForeground,
            announcedHostGamepadSlots = announcedHostGamepadSlots,
            stopSlotRumble = { targetSlot ->
                gamepadRumbleEngine?.apply(GamepadRumbleCommand(targetSlot, 0, 0, 0))
            },
            sendNeutralState = { neutral ->
                client.sendFastGamepadState(neutral, reliableEdge = true)
            },
            sendGamepadConnect = { targetSlot, kind, name ->
                client.sendGamepadConnect(targetSlot, kind, name)
            },
            forceAnnounceHardware = true
        )
        applyHardwareAnnouncementResult(result)
        // If priority preemption shifted an existing lower-priority device to another slot, announce
        // its new slot on the host cleanly as well.
        if (connectedAndForeground) {
            val mode = sessionStore.current.gamepadEmulationMode
            for ((otherSlot, otherDesc) in occupied) {
                if (otherSlot != slot && previousSlots[otherSlot] != otherDesc) {
                    client.sendGamepadConnect(otherSlot, otherDesc.defaultTargetKind(mode), otherDesc.name)
                    announcedHostGamepadSlots.add(otherSlot)
                }
            }
        }
        syncVideoUltraLowLatencyMode()
        showToast(getString(R.string.session_gamepad_connected_format, desc.name), 1800L)
    }

    private fun handleHardwareGamepadRemoved(deviceId: Int) {
        val bridge = hardwareGamepadBridge ?: return
        val removedSlot = bridge.activeSlotForDevice(deviceId)
        val removedName = bridge.descriptorForDevice(deviceId)?.name
        // Bridge automatically invokes `onSnapshot(neutral, reliableEdge = true)` on removal.
        bridge.onInputDeviceRemoved(deviceId)
        val occupied = currentHardwareSlotMap()
        sessionStore.setConnectedHardwareGamepads(
            occupied.entries.map { (s, d) -> ConnectedGamepadUiItem(s, d) }
        )
        val connected = sessionStore.current.isConnected
        if (removedSlot != null) {
            gamepadRumbleEngine?.apply(GamepadRumbleCommand(removedSlot, 0, 0, 0))
            if (connected && announcedHostGamepadSlots.remove(removedSlot)) {
                client.sendGamepadDisconnect(removedSlot)
            }
            if (!removedName.isNullOrBlank()) {
                showToast(getString(R.string.session_gamepad_disconnected_format, removedName), 1600L)
            }
        }
        if (sessionStore.current.virtualGamepadVisible && activeVirtualGamepadSlot == null) {
            reconcileVirtualGamepadSlotLocked(
                occupiedHardwareSlots = occupied.keys,
                sendProtocolUpdates = connected && shouldSyncGamepadsToHost(activityForegroundForDirectAudio)
            )
        }
        syncVideoUltraLowLatencyMode()
    }

    private fun ensureDiscoveredHardwareGamepadAnnounced(deviceId: Int, previousKnownSlot: Int?) {
        if (previousKnownSlot != null) return
        val bridge = hardwareGamepadBridge ?: return
        val newSlot = bridge.activeSlotForDevice(deviceId) ?: return
        val desc = bridge.descriptorForSlot(newSlot) ?: return
        val occupied = currentHardwareSlotMap()
        sessionStore.setConnectedHardwareGamepads(
            occupied.entries.map { (s, d) -> ConnectedGamepadUiItem(s, d) }
        )
        val connected = sessionStore.current.isConnected
        val result = announceHardwareGamepadSlotWithVirtualMigration(
            hardwareSlot = newSlot,
            hardwareDescriptor = desc,
            occupiedHardwareSlots = occupied.keys,
            virtualGamepadVisible = sessionStore.current.virtualGamepadVisible,
            activeVirtualGamepadSlot = activeVirtualGamepadSlot,
            emulationMode = sessionStore.current.gamepadEmulationMode,
            isConnected = connected,
            announcedHostGamepadSlots = announcedHostGamepadSlots,
            stopSlotRumble = { targetSlot ->
                gamepadRumbleEngine?.apply(GamepadRumbleCommand(targetSlot, 0, 0, 0))
            },
            sendNeutralState = { neutral ->
                client.sendFastGamepadState(neutral, reliableEdge = true)
            },
            sendGamepadConnect = { targetSlot, kind, name ->
                client.sendGamepadConnect(targetSlot, kind, name)
            }
        )
        applyHardwareAnnouncementResult(result)
        syncVideoUltraLowLatencyMode()
    }

    private fun reconcileVirtualGamepadSlotLocked(
        occupiedHardwareSlots: Set<Int>,
        sendProtocolUpdates: Boolean,
        targetClient: VelaNativeClient = client
    ) {
        if (!sessionStore.current.virtualGamepadVisible) {
            activeVirtualGamepadSlot = null
            sessionStore.setVirtualGamepadSlot(null)
            return
        }
        val currentVpadSlot = activeVirtualGamepadSlot
        if (currentVpadSlot != null && currentVpadSlot !in occupiedHardwareSlots) {
            sessionStore.setVirtualGamepadSlot(currentVpadSlot)
            return
        }
        val nextSlot = resolveVirtualGamepadSlot(occupiedHardwareSlots)
        activeVirtualGamepadSlot = nextSlot
        sessionStore.setVirtualGamepadSlot(nextSlot)
        if (nextSlot != null) {
            if (sendProtocolUpdates) {
                val kind = resolveVirtualGamepadTargetKind(sessionStore.current.gamepadEmulationMode)
                targetClient.sendGamepadConnect(nextSlot, kind, VIRTUAL_GAMEPAD_WIRE_NAME)
                announcedHostGamepadSlots.add(nextSlot)
            }
        } else {
            showToast(getString(R.string.session_gamepad_slots_full_paused), 2000L)
        }
    }

    private fun syncAllActiveGamepadsToHost(targetClient: VelaNativeClient = client) {
        if (!shouldSyncGamepadsToHost(activityForegroundForDirectAudio)) {
            syncVideoUltraLowLatencyMode()
            return
        }
        val bridge = hardwareGamepadBridge ?: return
        bridge.syncConnectedDevices()
        val currentSlots = currentHardwareSlotMap()
        sessionStore.setConnectedHardwareGamepads(
            currentSlots.entries.map { (slot, desc) -> ConnectedGamepadUiItem(slot, desc) }
        )
        announcedHostGamepadSlots.clear()
        val mode = sessionStore.current.gamepadEmulationMode
        for ((slot, desc) in currentSlots) {
            targetClient.sendGamepadConnect(slot, desc.defaultTargetKind(mode), desc.name)
            announcedHostGamepadSlots.add(slot)
        }
        if (sessionStore.current.virtualGamepadVisible) {
            val previousVpadSlot = activeVirtualGamepadSlot
            val vpadSlot = resolveVirtualGamepadSlot(currentSlots.keys)
            if (previousVpadSlot != null && previousVpadSlot != vpadSlot) {
                requestVirtualGamepadReset()
            }
            activeVirtualGamepadSlot = vpadSlot
            sessionStore.setVirtualGamepadSlot(vpadSlot)
            if (vpadSlot != null) {
                targetClient.sendGamepadConnect(
                    vpadSlot,
                    resolveVirtualGamepadTargetKind(mode),
                    VIRTUAL_GAMEPAD_WIRE_NAME
                )
                announcedHostGamepadSlots.add(vpadSlot)
            }
        }
        syncVideoUltraLowLatencyMode()
    }

    private fun disconnectAllActiveGamepads(
        targetClient: VelaNativeClient = client,
        sendDisconnectControl: Boolean = true
    ) {
        gamepadRumbleEngine?.stopAll()
        requestVirtualGamepadReset()
        disconnectAnnouncedGamepadsDirect(
            hardwareGamepadBridge = hardwareGamepadBridge,
            announcedHostGamepadSlots = announcedHostGamepadSlots,
            sendDisconnectControl = sendDisconnectControl,
            sendNeutralState = { neutral ->
                targetClient.sendFastGamepadState(neutral, reliableEdge = true)
            },
            sendGamepadDisconnect = { slot ->
                targetClient.sendGamepadDisconnect(slot)
            }
        )
        presenter?.setUltraLowLatencyMode(false)
        targetClient.setVideoUltraLowLatency(false)
    }

    private fun setVirtualGamepadVisible(enabled: Boolean) {
        if (enabled) {
            val occupied = currentHardwareSlotMap().keys
            val slot = resolveVirtualGamepadSlot(occupied)
            if (slot == null) {
                showToast(getString(R.string.session_gamepad_slots_full_occupied), 2000L)
                sessionStore.setVirtualGamepadVisible(false, assignedSlot = null)
                activeVirtualGamepadSlot = null
                return
            }
            activeVirtualGamepadSlot = slot
            gestureEngine?.cancelActiveGestures()
            modifierAnchorActive = false
            releaseMousePointerCapture()
            sessionStore.setVirtualGamepadVisible(true, assignedSlot = slot)
            if (sessionStore.current.isConnected) {
                val kind = resolveVirtualGamepadTargetKind(sessionStore.current.gamepadEmulationMode)
                client.sendGamepadConnect(slot, kind, VIRTUAL_GAMEPAD_WIRE_NAME)
                announcedHostGamepadSlots.add(slot)
            }
        } else {
            val oldSlot = activeVirtualGamepadSlot
            activeVirtualGamepadSlot = null
            sessionStore.setVirtualGamepadVisible(false, assignedSlot = null)
            if (oldSlot != null) {
                gamepadRumbleEngine?.apply(GamepadRumbleCommand(oldSlot, 0, 0, 0))
                if (sessionStore.current.isConnected) {
                    client.sendFastGamepadState(GamepadSnapshot.neutral(oldSlot), reliableEdge = true)
                    if (announcedHostGamepadSlots.remove(oldSlot)) {
                        client.sendGamepadDisconnect(oldSlot)
                    }
                }
            }
        }
        syncVideoUltraLowLatencyMode()
    }

    private fun updateVirtualGamepadConfig(newConfig: VirtualGamepadConfig) {
        val clean = newConfig.sanitized()
        sessionStore.setVirtualGamepadConfig(clean)
        VelaAppPrefs.saveVirtualGamepadConfig(this, clean)
    }

    private fun updateGamepadEmulationMode(newMode: GamepadEmulationMode) {
        sessionStore.setGamepadEmulationMode(newMode)
        VelaAppPrefs.setGamepadEmulationMode(this, newMode)
        if (!sessionStore.current.isConnected) return
        val currentSlots = currentHardwareSlotMap()
        for ((slot, desc) in currentSlots) {
            client.sendGamepadConnect(slot, desc.defaultTargetKind(newMode), desc.name)
            announcedHostGamepadSlots.add(slot)
        }
        val vpadSlot = activeVirtualGamepadSlot
        if (sessionStore.current.virtualGamepadVisible && vpadSlot != null) {
            client.sendGamepadConnect(
                vpadSlot,
                resolveVirtualGamepadTargetKind(newMode),
                VIRTUAL_GAMEPAD_WIRE_NAME
            )
            announcedHostGamepadSlots.add(vpadSlot)
        }
    }

    private fun updateGamepadStickDeadzone(deadzone: Float) {
        val clean = VelaAppPrefs.sanitizeGamepadStickDeadzone(deadzone)
        sessionStore.setGamepadStickDeadzone(clean)
        VelaAppPrefs.setGamepadStickDeadzone(this, clean)
        hardwareGamepadBridge?.setStickDeadzone(clean)
    }

    private fun updateGamepadSwapNintendoButtons(enabled: Boolean) {
        sessionStore.setGamepadSwapNintendoButtons(enabled)
        VelaAppPrefs.setGamepadSwapNintendoButtonsEnabled(this, enabled)
        hardwareGamepadBridge?.setSwapNintendoFaceButtons(enabled)
    }

    private fun applyRumbleConfigFromStore() {
        val snap = sessionStore.current
        gamepadRumbleEngine?.updateConfig(
            GamepadRumbleConfig(
                enabled = snap.gamepadRumbleEnabled,
                intensity = snap.gamepadRumbleIntensity,
                phoneFallbackEnabled = snap.gamepadPhoneRumbleFallback,
                virtualGamepadUsePhoneRumble = snap.gamepadPhoneRumbleFallback
            )
        )
    }

    private fun updateGamepadRumbleEnabled(enabled: Boolean) {
        sessionStore.setGamepadRumbleEnabled(enabled)
        VelaAppPrefs.setGamepadRumbleEnabled(this, enabled)
        applyRumbleConfigFromStore()
    }

    private fun updateGamepadRumbleIntensity(intensity: Float) {
        val clean = VelaAppPrefs.sanitizeGamepadRumbleIntensity(intensity)
        sessionStore.setGamepadRumbleIntensity(clean)
        VelaAppPrefs.setGamepadRumbleIntensity(this, clean)
        applyRumbleConfigFromStore()
    }

    private fun updateGamepadPhoneRumbleFallback(enabled: Boolean) {
        sessionStore.setGamepadPhoneRumbleFallback(enabled)
        VelaAppPrefs.setGamepadPhoneRumbleFallbackEnabled(this, enabled)
        applyRumbleConfigFromStore()
    }

    private fun resetGamepadSettingsToDefaults() {
        updateGamepadEmulationMode(VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE)
        updateGamepadStickDeadzone(VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE)
        updateGamepadSwapNintendoButtons(VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS)
        updateGamepadRumbleEnabled(VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED)
        updateGamepadRumbleIntensity(VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY)
        updateGamepadPhoneRumbleFallback(VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK)
        val currentVpad = sessionStore.current.virtualGamepadConfig.sanitized()
        updateVirtualGamepadConfig(
            currentVpad.copy(
                rightZoneMode = VirtualGamepadConfig.DEFAULT.rightZoneMode,
                opacity = VirtualGamepadConfig.DEFAULT.opacity,
                scale = VirtualGamepadConfig.DEFAULT.scale,
                lookSensitivity = VirtualGamepadConfig.DEFAULT.lookSensitivity,
                showDpad = VirtualGamepadConfig.DEFAULT.showDpad
            )
        )
        showToast(getString(R.string.session_gamepad_defaults_restored), 1600L)
    }

    private fun dispatchRemoteGestureAction(action: RemoteDesktopGestureAction) {
        if (!sessionStore.current.isConnected || isSwitchTransitionBlockingInput()) return
        inputDispatcher?.flushNow()
        markRemoteInputActivity()
        when (val mapped = RemoteGestureActionMapper.map(action, sessionStore.current.hostOs)) {
            is MappedRemoteAction.SwitchSpace -> {
                client.sendSwitchSpace(mapped.direction)
            }
            MappedRemoteAction.MiddleClick -> {
                val direct = sessionStore.current.directTouchMode
                client.sendPointerButton(trackedCursorXNorm, trackedCursorYNorm, "Middle", true, !direct)
                client.sendPointerButton(trackedCursorXNorm, trackedCursorYNorm, "Middle", false, !direct)
            }
            is MappedRemoteAction.KeySequence -> {
                mapped.steps.forEach { step ->
                    client.sendKey(step.macKeycode, step.modifiers, step.down)
                }
            }
        }
    }

    private fun updateCanvasSystemGestureExclusion() {
        val root = videoRootContainer ?: return
        val state = sessionStore.current
        applyCanvasSystemGestureExclusion(
            canvasRoot = root,
            preset = state.touchpadConfig.preset,
            virtualGamepadVisible = state.virtualGamepadVisible
        )
    }

    private fun refreshHostSummaries() {
        val savedHosts = try {
            VelaHostStore.load(this).hosts
        } catch (_: Throwable) {
            emptyList()
        }
        sessionStore.updateHostSummaries(sessionHub.buildHostSummaries(savedHosts))
    }

    private fun ensureStandbyKeepaliveLoop() {
        if (sessionHub.standbyCount <= 0 || intentionalDisconnect || isDestroyed || isFinishing) {
            stopStandbyKeepaliveLoop()
            return
        }
        if (standbyKeepaliveJob?.isActive == true) return
        standbyKeepaliveJob = lifecycleScope.launch(Dispatchers.IO) {
            while (isActive && sessionHub.standbyCount > 0 && !intentionalDisconnect && !isDestroyed && !isFinishing) {
                delay(STANDBY_KEEPALIVE_INTERVAL_MS)
                if (intentionalDisconnect || isDestroyed || isFinishing) break
                val nowUs = SystemClock.elapsedRealtimeNanos() / 1000L
                sessionHub.sendStandbyKeepalivePings(nowUs)
            }
        }
    }

    private fun stopStandbyKeepaliveLoop() {
        standbyKeepaliveJob?.cancel()
        standbyKeepaliveJob = null
    }

    private fun syncActiveHostFieldsFromSlot(slot: HostSessionSlot<Surface>) {
        connectHostId = slot.hostId
        connectGeneration = slot.connectGeneration
        presenter?.activeStillGuard = slot.connection.stillFrameGuard
        connectHostName = slot.spec.hostName
        connectLanIp = slot.spec.lanIp
        connectRemoteIp = slot.spec.remoteIp
        connectPort = slot.spec.port
        connectPinnedFp = slot.spec.fingerprint
        connectP2pEndpointId = slot.spec.p2pEndpointId
        connectPairingToken = slot.spec.pairingToken
        connectCandidates = slot.spec.connectEndpoints
        rfbCandidates = VelaRfbClient.buildRfbEndpoints(
            lanIp = slot.spec.lanIp,
            remoteIp = slot.spec.remoteIp,
            verifiedConnectedAddr = slot.connectedAddr
        )
        rfbSuggestedUsername = slot.rfbSuggestedUsername
        hasConnectedOnce = slot.hasConnectedOnce
        helloAckedForCurrentConn = slot.helloAcked
        isMacLocked = slot.remoteLocked
        remoteLockedFlag.set(slot.remoteLocked)
        remoteSecurePromptStillFlag.set(
            slot.desktopStateV2?.let {
                it.state == DesktopStateKind.SECURE_PROMPT && it.canCaptureSecureDesktop
            } == true
        )
        pendingLockedStillBuffer.clear()
        macScreenSharingAvailable = slot.screenSharingAvailable
        activeDesktopStateV2 = slot.desktopStateV2
        activeHostProtocolExtVersion = slot.protocolExtensionVersion
        activeHostSupportsDesktopStateV2 = slot.supportsDesktopStateV2
        quicUnlockSubmitting = false
        quicUnlockError = ""
        windowsList = slot.windowsList
        thumbnailBudgeter.invalidateKind(ThumbnailKind.WINDOW_THUMBNAIL)
        windowThumbnailCache.clear()
        windowThumbnails = emptyMap()
        remoteVideoWidth = slot.remoteVideoWidth
        remoteVideoHeight = slot.remoteVideoHeight
        remoteVideoScale = slot.remoteScale.coerceIn(1, 4)
        syncActiveRemoteDisplayGeometry(slot)
        pendingSwitchVideoSize = null
        pendingSwitchVideoScale = null
        localPointerInputSeq = 0
        videoCursorOverlay?.resetLocalPredictionHold()
        if (remoteVideoWidth > 0 && remoteVideoHeight > 0) {
            relayoutVideoViews()
        }
        refreshBiometricVaultState()
    }

    private fun projectSlotToSessionStore(slot: HostSessionSlot<Surface>) {
        sessionStore.projectActiveHostSnapshot(
            hostId = slot.hostId,
            hostName = slot.spec.hostName,
            hostOs = slot.spec.hostOs,
            statusText = slot.statusText,
            lastError = slot.lastError,
            connectedAddr = slot.connectedAddr,
            isConnected = slot.isConnected,
            isHandshaking = slot.status == HostSlotStatus.HANDSHAKING,
            hasFirstFrame = slot.hasFirstFrame,
            waitingForFrameRecovery = switchTransitionCoordinator.isTimedOut,
            isReconnecting = slot.status == HostSlotStatus.RECONNECTING,
            reconnectExhausted = slot.reconnectExhausted,
            authRejected = slot.authRejected,
            hostAudioSupported = slot.hostAudioSupported,
            hostP2pEndpointId = slot.hostP2pEndpointId,
            hostFileTransferSupported = slot.hostFileTransferSupported,
            hostDisplays = slot.displays,
            activeDisplayId = slot.activeDisplayId,
            hostSupportsDisplaySwitch = slot.supportsV06Controls,
            hostVirtualDisplaySupported = slot.virtualDisplaySupported,
            activeAppBundleId = slot.activeAppBundleId,
            activeAppName = slot.activeAppName,
            activeAppIsTerminal = slot.activeAppIsTerminal,
            negotiatedColorPrimaries = slot.negotiatedColorPrimaries,
            negotiatedColorTransfer = slot.negotiatedColorTransfer,
            remoteAudioEnabled = slot.audioEnabled,
            rttMs = slot.rttMs,
            lastPongAtMs = slot.lastPongAtMs,
            pendingIncomingFileOffer = fileTransferRegistry.getPendingIncomingOffer(slot.hostId),
            fileTransferBanner = fileTransferRegistry.getBanner(slot.hostId)
        )
        videoCursorOverlay?.updateTransportRttMs(slot.rttMs.toLong().coerceAtLeast(0L))
    }

    private fun clearLockStateForActiveHost() {
        isMacLocked = false
        remoteLockedFlag.set(false)
        remoteSecurePromptStillFlag.set(false)
        pendingLockedStillBuffer.clear()
        activeDesktopStateV2 = null
        quicUnlockSubmitting = false
        quicUnlockError = ""
        activeUnlockRequestId = 0
        activeUnlockRequestHostId = ""
        quicUnlockTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        quicUnlockTimeoutRunnable = null
        showRfbUnlockUi = false
        manualRfbUnlockRequested = false
        showWindowsPasswordDialog = false
        windowsUnlockError = ""
        biometricAutoUnlock.onLockExited()
        cancelActiveBiometricPrompt()
        clearPendingUnlockRetry()
        if (rfbConnected || rfbConnecting) {
            stopRfbUnlock(hideUi = true)
        }
    }

    private fun reconcileLockScreenUiForSlot(slot: HostSessionSlot<Surface>) {
        val allowLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = slot.isConnected,
            authRejected = slot.authRejected,
            reconnectExhausted = slot.reconnectExhausted
        )
        if (!allowLockOverlay) {
            slot.remoteLocked = false
            slot.desktopStateV2 = null
            clearLockStateForActiveHost()
            return
        }
        isMacLocked = slot.remoteLocked
        remoteLockedFlag.set(slot.remoteLocked)
        remoteSecurePromptStillFlag.set(
            slot.desktopStateV2?.let {
                it.state == DesktopStateKind.SECURE_PROMPT && it.canCaptureSecureDesktop
            } == true
        )
        pendingLockedStillBuffer.clear()
        macScreenSharingAvailable = slot.screenSharingAvailable
        activeDesktopStateV2 = slot.desktopStateV2
        activeHostProtocolExtVersion = slot.protocolExtensionVersion
        activeHostSupportsDesktopStateV2 = slot.supportsDesktopStateV2
        if (shouldShowRfbUnlockUiForSlot(
                hostOs = slot.spec.hostOs,
                remoteLocked = slot.remoteLocked,
                screenSharingAvailable = slot.screenSharingAvailable,
                desktopStateV2 = slot.desktopStateV2,
                hostProtocolExtVersion = slot.protocolExtensionVersion,
                hostSupportsDesktopStateV2 = slot.supportsDesktopStateV2
            )
        ) {
            showRfbUnlockUi = true
            sessionStore.resetFirstFrame()
        } else {
            showRfbUnlockUi = false
            manualRfbUnlockRequested = false
        }
        val decision = currentLockDecision()
        if (decision.isLocked) {
            biometricAutoUnlock.ensureLockEpoch(currentVaultHostKey())
            maybeTriggerAutoBiometricUnlock()
        } else {
            biometricAutoUnlock.onLockExited()
        }
    }

    private fun flushActiveHostInputBeforeTransition(targetClient: VelaNativeClient = client) {
        gestureEngine?.cancelActiveGestures()
        modifierAnchorActive = false
        imeStickyModifiers = 0
        requestVirtualGamepadReset()
        flushActiveGamepadsToNeutralDirect(
            hardwareGamepadBridge = hardwareGamepadBridge,
            isConnected = sessionStore.current.isConnected,
            activeVirtualGamepadSlot = activeVirtualGamepadSlot,
            announcedHostGamepadSlots = announcedHostGamepadSlots,
            sendNeutralState = { neutral ->
                targetClient.sendFastGamepadState(neutral, reliableEdge = true)
            }
        )
        heldHardwareInput.flushAll(
            cursorXNorm = trackedCursorXNorm,
            cursorYNorm = trackedCursorYNorm,
            sendKeyUp = { code -> targetClient.sendKey(code, 0, false) },
            sendMouseUp = { x, y, btn, useCur -> targetClient.sendPointerButton(x, y, btn, false, useCur) }
        )
        lastUncapturedMouseButtons = 0
        inputDispatcher?.flushNow()
    }

    private fun prepareOutgoingActiveHostForSwitch() {
        gamepadRumbleEngine?.stopAll()
        disconnectAllActiveGamepads(targetClient = client, sendDisconnectControl = sessionStore.current.isConnected)
        flushActiveHostInputBeforeTransition()
        releaseMousePointerCapture()
        cancelFirstFrameWatchdog()
        unbindDirectAaudioSink()
        audioPlayer?.resetStream()
        focusNoticeDismissRunnable?.let { mainHandler.removeCallbacks(it) }
        focusNoticeDismissRunnable = null
        cancelVoiceDraftSession()
        clearReturnAllWindowsConfirmation()
        clearRefreshRateConfirmation()
        sessionStore.setFocusNotice(null)
        stopClientMicCapture(notifyHost = sessionStore.current.isConnected)
        stopTelemetryPingLoop()
        stopNdkTelemetryPolling()
        resetRemoteInputActivity()
        cancelResumeProbeTimeout()
        backgroundResumeProbe.reset()
        biometricAutoUnlock.reset()
        cancelActiveBiometricPrompt()
        if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
            stopRfbUnlock(hideUi = true)
        }
        manualRfbUnlockRequested = false
        showWindowsPasswordDialog = false
        windowsUnlockError = ""
        clearPendingUnlockRetry()
        clearPendingCursorDecodes()
        videoCursorOverlay?.clearShapes()
        presenter?.resetFirstFrameNotification()
        presenter?.clearStillOverlay()
        presenter?.detachSurface()
        videoDecodeRoute.onDisconnected()
        syncPresenterTransitionActive()
    }

    private fun switchOrConnectHost(targetHostId: String) {
        if (targetHostId.isBlank() || intentionalDisconnect || isDestroyed || isFinishing) return
        if (sessionHub.isActive(targetHostId)) return
        val existingSlot = sessionHub.getSlot(targetHostId)
        if (existingSlot != null) {
            switchToExistingHost(targetHostId)
            return
        }
        val savedHost = VelaHostStore.load(this).hosts.firstOrNull { it.id == targetHostId }
        if (savedHost == null) {
            showToast(getString(R.string.session_host_config_not_found), 1600L)
            return
        }
        connectAdditionalHost(savedHost)
    }

    private fun switchToExistingHost(targetHostId: String, targetDisplayId: String? = null) {
        val requestedDisplayId = targetDisplayId?.trim()?.takeIf { it.isNotEmpty() }
        if (sessionHub.isActive(targetHostId)) {
            if (requestedDisplayId != null) {
                selectDisplayTarget(requestedDisplayId)
            }
            return
        }
        val outgoingHostId = sessionHub.activeHostId
        cancelActiveStandbyRoam("host-switch")
        val outgoingDisplayId = sessionHub.activeSlot?.activeDisplayId.orEmpty()
        captureActiveSurfacePreviewAsync(outgoingHostId, outgoingDisplayId)

        val targetSlot = sessionHub.getSlot(targetHostId) ?: return
        val effectiveTargetDisplayId = requestedDisplayId ?: targetSlot.activeDisplayId
        val targetDisplayKey = effectiveTargetDisplayId.takeIf { it.isNotBlank() }?.let {
            "display:$targetHostId:$it"
        }
        val targetDisplayLabel = effectiveTargetDisplayId.takeIf { it.isNotBlank() }?.let { dispId ->
            targetSlot.displays.firstOrNull { it.id == dispId }?.displayLabel
        }
        val outgoingFallbackKey = outgoingHostId?.takeIf { it.isNotBlank() }?.let { outId ->
            outgoingDisplayId.takeIf { it.isNotBlank() }?.let { "display:$outId:$it" } ?: "host:$outId"
        }
        val transitionLabel = if (requestedDisplayId != null && !targetDisplayLabel.isNullOrBlank()) {
            getString(R.string.session_switching_to_host_display_format, targetSlot.spec.hostName, targetDisplayLabel)
        } else {
            getString(R.string.session_switching_to_format, targetSlot.spec.hostName)
        }
        val switchToken = armSwitchTransitionPreview(
            targetHostId = targetHostId,
            targetGeneration = targetSlot.connectGeneration,
            kind = SwitchTransitionKind.HOST_SWITCH,
            primaryKey = targetDisplayKey ?: "host:$targetHostId",
            fallbackKey = "host:$targetHostId",
            outgoingFallbackKey = outgoingFallbackKey,
            transitionLabel = transitionLabel
        )

        val liveSurface = videoDecodeRoute.activeSurface?.takeIf { it.isValid }
        val desiredVirtual = currentVirtualOrientationSpec()
        val locked = sessionStore.current.orientationLocked
        prepareOutgoingActiveHostForSwitch()
        val result = videoDecodeRoute.withHostSwitchTransition(
            surface = liveSurface,
            isSurfaceValid = { it.isValid },
            resolveBinding = { switched ->
                switched?.activeSlot?.let { it.hostId to it.connectGeneration } ?: (null to null)
            }
        ) {
            val switched = sessionHub.switchToHost(
                targetHostId = targetHostId,
                currentSurface = liveSurface,
                targetDisplayId = requestedDisplayId,
                desiredVirtualSpec = desiredVirtual,
                orientationLocked = locked
            )
            switched to (switched?.attachedNdkSurface == true)
        } ?: run {
            clearSwitchTransitionPreview(expectedToken = switchToken)
            return
        }
        val incoming = result.activeSlot
        ndkFallbackLatchedForConnection = false
        clearPendingDisplaySwitch()
        syncActiveHostFieldsFromSlot(incoming)
        projectSlotToSessionStore(incoming)
        reconcileLockScreenUiForSlot(incoming)
        if (result.switchedDisplayTarget != null) {
            armPendingDisplaySwitch(
                hostId = incoming.hostId,
                targetId = result.switchedDisplayTarget,
                label = targetDisplayLabel ?: result.switchedDisplayTarget,
                switchToken = switchToken
            )
            VelaDiagnosticLog.i(
                "Display",
                "DisplayTargetControl host=${incoming.hostId} target=${result.switchedDisplayTarget} locked=$locked virtualSpec=${desiredVirtual.pixelWidth}x${desiredVirtual.pixelHeight}@${desiredVirtual.scale}x portrait=${desiredVirtual.isPortrait}"
            )
            if (result.switchedDisplayTarget == "virtual" && !locked) {
                lastSentDisplayW = desiredVirtual.pixelWidth
                lastSentDisplayH = desiredVirtual.pixelHeight
                lastSentPortrait = desiredVirtual.isPortrait
                sessionStore.setPortrait(desiredVirtual.isPortrait)
            }
            persistHostMetadataAsync(
                hostId = incoming.hostId,
                preferredDisplayTarget = result.switchedDisplayTarget,
                lastDisplayName = targetDisplayLabel ?: result.switchedDisplayTarget
            )
        }
        audioPlayer?.setMuted(
            shouldMuteLocalAudioPlayer(
                isActivityInBackground = sessionHub.isActivityInBackground,
                slotAudioEnabled = incoming.audioEnabled
            )
        )
        syncDirectAaudioSinkBinding()
        if (!incoming.hasFirstFrame) {
            val cachedPreview = targetDisplayKey?.let { previewThumbnails[it] }
                ?: previewThumbnails["host:${incoming.hostId}"]
            launchPreviewBitmap = cachedPreview
            if (cachedPreview == null) {
                loadLaunchPreviewSnapshotAsync(incoming.hostId)
            }
        }
        if (incoming.isConnected) {
            if (VelaAppPrefs.isClipboardSyncEnabled(this)) {
                clipboardBridge?.start()
            }
            if (liveSurface != null) {
                finalizeSwitchedActiveVideoSurface(
                    surface = liveSurface,
                    alreadyAttachedNdk = result.attachedNdkSurface,
                    allowKotlinKeyframeRequest = !incoming.supportsV06Controls
                )
            }
            syncNdkVideoConfig(
                colorPrimaries = incoming.negotiatedColorPrimaries,
                colorTransfer = incoming.negotiatedColorTransfer
            )
            startTelemetryPingLoopIfNeeded()
            syncVirtualOrientationForSlotIfNeeded(incoming.hostId)
            incoming.effectiveNativeClient()?.let { syncAllActiveGamepadsToHost(it) }
            incoming.effectiveNativeClient()?.requestWindows()
        } else {
            clipboardBridge?.stop()
            if (incoming.canAttachSurface && liveSurface != null) {
                finalizeSwitchedActiveVideoSurface(
                    surface = liveSurface,
                    alreadyAttachedNdk = result.attachedNdkSurface,
                    allowKotlinKeyframeRequest = false
                )
            }
            applyWindowColorMode(
                colorSpec = VideoColorSpaceSpec.fromProtocol(
                    colorPrimaries = incoming.negotiatedColorPrimaries,
                    colorTransfer = incoming.negotiatedColorTransfer,
                    colorMode = sessionStore.current.videoColorMode
                ),
                colorPrimaries = incoming.negotiatedColorPrimaries
            )
            launchPreviewBitmap = null
            loadLaunchPreviewSnapshotAsync(incoming.hostId)
        }
        refreshHostSummaries()
        updateForegroundServiceNotification()
        ensureStandbyKeepaliveLoop()
        val ambientLabel = if (result.switchedDisplayTarget != null && !targetDisplayLabel.isNullOrBlank()) {
            getString(R.string.session_switching_badge_host_display_format, incoming.spec.hostName, targetDisplayLabel)
        } else {
            getString(R.string.session_switched_badge_format, incoming.spec.hostName)
        }
        showAmbientBadge(ambientLabel, if (result.switchedDisplayTarget != null) 1800L else 1200L)
    }

    private fun connectAdditionalHost(savedHost: SavedVelaHost) {
        if (sessionHub.getSlot(savedHost.id) != null) {
            switchToExistingHost(savedHost.id)
            return
        }
        if (sessionHub.slotCount >= MultiHostSessionHub.MAX_CONCURRENT_HOSTS) {
            showToast(getString(R.string.session_max_hosts_format, MultiHostSessionHub.MAX_CONCURRENT_HOSTS), 2000L)
            return
        }
        val outgoingId = sessionHub.activeHostId
        val outgoingDisplay = sessionHub.activeSlot?.activeDisplayId.orEmpty()
        val outgoingFallbackKey = outgoingId?.takeIf { it.isNotBlank() }?.let { outId ->
            outgoingDisplay.takeIf { it.isNotBlank() }?.let { "display:$outId:$it" } ?: "host:$outId"
        }
        captureActiveSurfacePreviewAsync(outgoingId, outgoingDisplay)
        prepareOutgoingActiveHostForSwitch()
        clearPendingDisplaySwitch()
        clipboardBridge?.stop()
        val newSlot = sessionHub.openOrGetSlot(
            spec = HostSessionSpec.fromSavedHost(savedHost),
            initialAudioEnabled = sessionStore.current.remoteAudioEnabled,
            makeActive = true
        ) ?: run {
            showToast(getString(R.string.session_max_hosts_format, MultiHostSessionHub.MAX_CONCURRENT_HOSTS), 2000L)
            return
        }
        armSwitchTransitionPreview(
            targetHostId = newSlot.hostId,
            targetGeneration = newSlot.connectGeneration,
            kind = SwitchTransitionKind.HOST_SWITCH,
            primaryKey = "host:${savedHost.id}",
            outgoingFallbackKey = outgoingFallbackKey,
            transitionLabel = getString(R.string.session_switching_to_format, savedHost.name)
        )
        syncActiveHostFieldsFromSlot(newSlot)
        projectSlotToSessionStore(newSlot)
        launchPreviewBitmap = null
        loadLaunchPreviewSnapshotAsync(newSlot.hostId)
        refreshHostSummaries()
        updateForegroundServiceNotification()
        ensureStandbyKeepaliveLoop()
        initiateConnectForSlot(newSlot.hostId, isAutoReconnect = false)
        showToast(getString(R.string.session_connecting_host_standby_format, savedHost.name), 1800L)
    }

    private fun handleConnectOtherHostAction() {
        val openIds = sessionHub.allSlots().mapTo(HashSet()) { it.hostId }
        val candidates = VelaHostStore.load(this).hosts.filter { it.id !in openIds && it.hasAnyEndpoint }
        when {
            candidates.isEmpty() -> {
                showToast(getString(R.string.session_no_other_hosts), 2200L)
            }
            candidates.size == 1 -> {
                sessionStore.setShowMoreSheet(false)
                connectAdditionalHost(candidates.first())
            }
            else -> {
                showToast(getString(R.string.session_tap_other_host_hint), 2000L)
            }
        }
    }

    private fun disconnectSingleHost(hostId: String) {
        val closingSlot = sessionHub.getSlot(hostId) ?: return
        clearPendingDisplaySwitch(hostId)
        thumbnailBudgeter.invalidateHost(hostId)
        activeDisplayThumbnailBudgets.remove(hostId)
        slotReconnectRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
        displayThumbnailWarmupRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
        fileTransferRegistry.cleanupHost(hostId)
        closingSlot.reconnectBackoff.cancel()
        val wasActive = sessionHub.isActive(hostId)
        val liveSurface = if (wasActive) videoDecodeRoute.activeSurface?.takeIf { it.isValid } else null
        if (wasActive) {
            clearSwitchTransitionPreview()
            prepareOutgoingActiveHostForSwitch()
        }
        if (activeStandbyRoam?.hostId == hostId) {
            cancelActiveStandbyRoam("disconnect-single-host")
        }
        val transportToClose = closingSlot.transport
        closingSlot.effectiveNativeClient()?.markPermanentlyClosed()
        val result = if (wasActive) {
            videoDecodeRoute.withHostSwitchTransition(
                surface = liveSurface,
                isSurfaceValid = { it.isValid },
                resolveBinding = { closed ->
                    closed?.newActiveSlot?.let { it.hostId to it.connectGeneration } ?: (null to null)
                }
            ) {
                val closed = sessionHub.closeSlot(
                    hostId = hostId,
                    currentSurface = liveSurface,
                    disconnectTransport = false
                )
                closed to (closed?.newActiveSlot?.surfaceAttached == true)
            }
        } else {
            sessionHub.closeSlot(
                hostId = hostId,
                currentSurface = null,
                disconnectTransport = false
            )
        } ?: return
        sessionTeardownExecutor.execute {
            transportToClose.closePermanently()
        }
        if (result.shouldFinishSession) {
            finish()
            return
        }
        val nextActive = result.newActiveSlot
        if (wasActive && nextActive != null) {
            if (nextActive.isConnected) {
                val targetDisplayKey = nextActive.activeDisplayId.takeIf { it.isNotBlank() }?.let {
                    "display:${nextActive.hostId}:$it"
                }
                armSwitchTransitionPreview(
                    targetHostId = nextActive.hostId,
                    targetGeneration = nextActive.connectGeneration,
                    kind = SwitchTransitionKind.HOST_SWITCH,
                    primaryKey = targetDisplayKey ?: "host:${nextActive.hostId}",
                    fallbackKey = "host:${nextActive.hostId}",
                    transitionLabel = getString(R.string.session_switching_to_format, nextActive.spec.hostName)
                )
            }
            syncActiveHostFieldsFromSlot(nextActive)
            projectSlotToSessionStore(nextActive)
            reconcileLockScreenUiForSlot(nextActive)
            audioPlayer?.setMuted(
                shouldMuteLocalAudioPlayer(
                    isActivityInBackground = sessionHub.isActivityInBackground,
                    slotAudioEnabled = nextActive.audioEnabled
                )
            )
            syncDirectAaudioSinkBinding()
            if (nextActive.isConnected) {
                if (VelaAppPrefs.isClipboardSyncEnabled(this)) {
                    clipboardBridge?.start()
                }
                if (liveSurface != null) {
                    finalizeSwitchedActiveVideoSurface(
                        surface = liveSurface,
                        alreadyAttachedNdk = nextActive.surfaceAttached,
                        allowKotlinKeyframeRequest = !nextActive.supportsV06Controls
                    )
                }
                syncNdkVideoConfig(
                    colorPrimaries = nextActive.negotiatedColorPrimaries,
                    colorTransfer = nextActive.negotiatedColorTransfer
                )
                startTelemetryPingLoopIfNeeded()
                syncVirtualOrientationForSlotIfNeeded(nextActive.hostId)
                nextActive.effectiveNativeClient()?.let { syncAllActiveGamepadsToHost(it) }
                nextActive.effectiveNativeClient()?.requestWindows()
            } else {
                if (nextActive.canAttachSurface && liveSurface != null) {
                    finalizeSwitchedActiveVideoSurface(
                        surface = liveSurface,
                        alreadyAttachedNdk = nextActive.surfaceAttached,
                        allowKotlinKeyframeRequest = false
                    )
                }
                applyWindowColorMode(
                    colorSpec = VideoColorSpaceSpec.fromProtocol(
                        colorPrimaries = nextActive.negotiatedColorPrimaries,
                        colorTransfer = nextActive.negotiatedColorTransfer,
                        colorMode = sessionStore.current.videoColorMode
                    ),
                    colorPrimaries = nextActive.negotiatedColorPrimaries
                )
            }
            showAmbientBadge(getString(R.string.session_switched_badge_format, nextActive.spec.hostName), 1200L)
        } else {
            showToast(getString(R.string.session_disconnected_host_format, result.closedHostName), 1500L)
        }
        refreshHostSummaries()
        updateForegroundServiceNotification()
        ensureStandbyKeepaliveLoop()
    }

    private fun currentVirtualOrientationSpec(): VirtualDisplayOrientationSpec {
        val spec = currentTargetDisplaySpec()
        return VirtualDisplayOrientationSpec(
            isPortrait = spec.isPortrait,
            pixelWidth = spec.pixelWidth,
            pixelHeight = spec.pixelHeight,
            scale = spec.scale
        )
    }

    private fun syncVirtualOrientationForSlotIfNeeded(hostId: String, targetDisplayId: String? = null): Boolean {
        val (cw, ch) = currentContainerSize()
        val desired = currentVirtualOrientationSpec()
        val synced = sessionHub.syncVirtualOrientationIfNeeded(
            hostId = hostId,
            desiredSpec = desired,
            targetDisplayId = targetDisplayId,
            orientationLocked = sessionStore.current.orientationLocked
        )
        if (synced && sessionHub.isActive(hostId)) {
            if (cw > 0 && ch > 0) {
                lastSentContainerW = cw
                lastSentContainerH = ch
            }
            lastSentDisplayW = desired.pixelWidth
            lastSentDisplayH = desired.pixelHeight
            lastSentPortrait = desired.isPortrait
            if (!sessionStore.current.virtualDisplayResolutionMode.isFixedOrCustom) {
                sessionStore.setPortrait(desired.isPortrait)
            }
        }
        if (synced) {
            VelaDiagnosticLog.i(
                "Orientation",
                "SetOrientation sent host=$hostId targetDisplay=${targetDisplayId ?: "active"} ${desired.pixelWidth}x${desired.pixelHeight}@${desired.scale}x portrait=${desired.isPortrait}"
            )
        }
        return synced
    }

    private fun selectDisplayTarget(targetId: String, isUserInitiated: Boolean = true) {
        val active = sessionHub.activeSlot ?: return
        if (!active.supportsV06Controls || !active.isConnected) return
        if (targetId == active.activeDisplayId) return
        val outgoingDisplayKey = active.activeDisplayId.takeIf { it.isNotBlank() }?.let {
            "display:${active.hostId}:$it"
        } ?: "host:${active.hostId}"
        val targetDisplayLabel = active.displays.firstOrNull { it.id == targetId }?.displayLabel ?: targetId
        captureActiveSurfacePreviewAsync(active.hostId, active.activeDisplayId)
        presenter?.resetFirstFrameNotification()
        val switchToken = armSwitchTransitionPreview(
            targetHostId = active.hostId,
            targetGeneration = active.connectGeneration,
            kind = SwitchTransitionKind.DISPLAY_SWITCH,
            awaitingDisplayId = targetId.trim(),
            primaryKey = "display:${active.hostId}:$targetId",
            outgoingFallbackKey = outgoingDisplayKey,
            transitionLabel = getString(R.string.session_switching_to_format, targetDisplayLabel)
        )
        val desiredVirtual = currentVirtualOrientationSpec()
        val locked = sessionStore.current.orientationLocked
        if (sessionHub.requestDisplayTarget(
                hostId = active.hostId,
                targetId = targetId,
                desiredVirtualSpec = desiredVirtual,
                orientationLocked = locked
            )
        ) {
            VelaDiagnosticLog.i(
                "Display",
                "DisplayTargetControl sent host=${active.hostId} target=$targetId locked=$locked virtualSpec=${desiredVirtual.pixelWidth}x${desiredVirtual.pixelHeight}@${desiredVirtual.scale}x portrait=${desiredVirtual.isPortrait}"
            )
            if (targetId == "virtual" && !locked) {
                lastSentDisplayW = desiredVirtual.pixelWidth
                lastSentDisplayH = desiredVirtual.pixelHeight
                lastSentPortrait = desiredVirtual.isPortrait
                sessionStore.setPortrait(desiredVirtual.isPortrait)
            }
            persistHostMetadataAsync(
                hostId = active.hostId,
                preferredDisplayTarget = targetId,
                lastDisplayName = targetDisplayLabel
            )
            sessionStore.onHostDisplaysUpdate(
                displays = active.displays,
                activeDisplayId = active.activeDisplayId,
                virtualSupported = active.virtualDisplaySupported
            )
            refreshHostSummaries()
            val label = active.displays.firstOrNull { it.id == targetId }?.displayLabel ?: targetId
            armPendingDisplaySwitch(
                hostId = active.hostId,
                targetId = targetId,
                label = label,
                switchToken = switchToken
            )
            showAmbientBadge(getString(R.string.session_switching_badge_label_format, label), 1800L)
        } else {
            VelaDiagnosticLog.w("Display", "DisplayTargetControl rejected host=${active.hostId} target=$targetId")
            clearSwitchTransitionPreview(expectedToken = switchToken)
        }
    }

    private fun armPendingDisplaySwitch(
        hostId: String,
        targetId: String,
        label: String,
        switchToken: Long?
    ) {
        pendingDisplaySwitchTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        pendingDisplaySwitchTracker.arm(
            hostId = hostId,
            targetId = targetId,
            requestedLabel = label,
            nowMs = SystemClock.uptimeMillis(),
            switchToken = switchToken
        )
        val timeoutTask = Runnable {
            pendingDisplaySwitchTimeoutRunnable = null
            pendingDisplaySwitchTracker.clear(hostId)
        }
        pendingDisplaySwitchTimeoutRunnable = timeoutTask
        mainHandler.postDelayed(timeoutTask, PendingDisplaySwitchTracker.DEFAULT_TIMEOUT_MS)
    }

    private fun clearPendingDisplaySwitch(hostId: String? = null) {
        val current = pendingDisplaySwitchTracker.current
        if (hostId == null || current?.hostId == hostId) {
            pendingDisplaySwitchTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
            pendingDisplaySwitchTimeoutRunnable = null
        }
        pendingDisplaySwitchTracker.clear(hostId)
    }

    private fun cancelPendingOrientationVerification() {
        orientationEscalateRunnable?.let { mainHandler.removeCallbacks(it) }
        orientationEscalateRunnable = null
        orientationVerifyRunnable?.let { mainHandler.removeCallbacks(it) }
        orientationVerifyRunnable = null
        orientationChangeVerifier.cancel()
    }

    private fun clearOrientationVerifyTimers() {
        orientationEscalateRunnable?.let { mainHandler.removeCallbacks(it) }
        orientationEscalateRunnable = null
        orientationVerifyRunnable?.let { mainHandler.removeCallbacks(it) }
        orientationVerifyRunnable = null
    }

    private fun showConfirmedOrientationToast(isPortrait: Boolean) {
        orientationLayoutReconciler.recordConfirmedOrientationToast(isPortrait, SystemClock.uptimeMillis())
        val targetLabel = if (isPortrait) getString(R.string.quick_switcher_portrait) else getString(R.string.quick_switcher_landscape)
        val cur = sessionStore.current
        if (cur.hostSupportsDisplaySwitch && cur.activeDisplayId != "virtual") {
            showToast(getString(R.string.session_switched_orient_physical_format, targetLabel), 2200L)
        } else {
            showToast(getString(R.string.session_switched_orient_format, targetLabel), 1500L)
        }
    }

    private fun handleOrientationVerifyRollback(actualPortrait: Boolean) {
        clearOrientationVerifyTimers()
        orientationLayoutReconciler.clearPending()
        sessionStore.rollbackBlockedOrientation(actualPortrait)
        applySessionOrientationMode(SessionOrientationMode.AUTO)
        VelaDiagnosticLog.w(
            "Orientation",
            "Orientation change blocked by OS/split-screen/keyboard; rolled back to AUTO actualPortrait=$actualPortrait"
        )
        showToast(getString(R.string.session_orientation_locked_by_system), 2600L)
    }

    private fun markRemoteInputActivity() {
        val nowMs = SystemClock.uptimeMillis()
        lastRemoteInputAtMs = nowMs
        if (nowMs - lastPublishedRemoteInputAtMs >= REMOTE_INPUT_UI_SYNC_MIN_INTERVAL_MS) {
            lastPublishedRemoteInputAtMs = nowMs
            sessionStore.onRemoteInputSent(nowMs)
        }
    }

    private fun resetRemoteInputActivity() {
        lastRemoteInputAtMs = 0L
        lastPublishedRemoteInputAtMs = 0L
    }

    override fun dispatchTouchEvent(ev: MotionEvent?): Boolean {
        if (ev != null) {
            val snap = sessionStore.current
            if (shouldRequestUnbufferedTouchDispatch(
                    actionMasked = ev.actionMasked,
                    virtualGamepadVisible = snap.virtualGamepadVisible,
                    virtualGamepadEditMode = snap.virtualGamepadEditMode
                )
            ) {
                window?.decorView?.requestUnbufferedDispatch(ev)
            }
        }
        return super.dispatchTouchEvent(ev)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyVelaImmersiveFullscreen()
            maybeTriggerAutoBiometricUnlock()
            if (activityForegroundForDirectAudio) {
                val (cw, ch) = currentContainerSize()
                scheduleGeometryResizeCheck(cw, ch)
            }
        } else {
            pendingResumeGeometrySettle = true
            geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
            geometryResizeDebounce = null
            gamepadRumbleEngine?.stopAll()
            flushActiveHostInputBeforeTransition()
            releaseMousePointerCapture()
        }
    }

    private fun showAmbientBadge(message: String, durationMs: Long = 2200L) {
        ambientBadgeHideRunnable?.let { mainHandler.removeCallbacks(it) }
        sessionStore.setAmbientBadge(message)
        val hide = Runnable { sessionStore.setAmbientBadge(null) }
        ambientBadgeHideRunnable = hide
        mainHandler.postDelayed(hide, durationMs)
    }

    private fun loadLaunchPreviewSnapshotAsync(hostId: String) {
        lifecycleScope.launch(Dispatchers.IO) {
            val bmp = try {
                val perHost = VelaHostStore.previewFileForHost(filesDir, hostId)
                val file = when {
                    perHost.exists() && perHost.length() > 0L -> perHost
                    else -> {
                        val legacy = File(filesDir, MainActivity.PREVIEW_SNAPSHOT_FILENAME)
                        if (legacy.exists() && legacy.length() > 0L) legacy else null
                    }
                }
                file?.let { BitmapFactory.decodeFile(it.absolutePath)?.asImageBitmap() }
            } catch (_: Throwable) {
                null
            }
            if (bmp != null && !sessionStore.current.hasFirstFrame && !isDestroyed && !isFinishing) {
                withContext(Dispatchers.Main) {
                    if (!sessionStore.current.hasFirstFrame) {
                        launchPreviewBitmap = bmp
                    }
                }
            }
        }
    }

    private fun preloadSavedHostPreviewsAsync() {
        lifecycleScope.launch(Dispatchers.IO) {
            val loaded = LinkedHashMap<String, Pair<ImageBitmap, Long>>()
            val hosts = try {
                VelaHostStore.load(this@SessionActivity).hosts
            } catch (_: Throwable) {
                emptyList()
            }
            for (host in hosts) {
                try {
                    val file = VelaHostStore.previewFileForHost(filesDir, host.id)
                    if (file.exists() && file.length() > 0L) {
                        val decoded = decodeSampledBitmapFile(
                            path = file.absolutePath,
                            maxWidth = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX,
                            maxHeight = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX
                        )
                        if (decoded != null) {
                            loaded["host:${host.id}"] = decoded
                        }
                    }
                } catch (_: Throwable) {
                }
            }
            if (loaded.isNotEmpty() && !isDestroyed && !isFinishing) {
                withContext(Dispatchers.Main) {
                    if (!isDestroyed && !isFinishing) {
                        // Never overwrite newer live previews already captured in memory
                        var changed = false
                        for ((k, pair) in loaded) {
                            if (displayPreviewCache.putIfAbsent(k, pair.first, pair.second)) {
                                changed = true
                            }
                        }
                        if (changed) {
                            previewThumbnails = displayPreviewCache.snapshot()
                        }
                    }
                }
            }
        }
    }

    private fun ensureQuickPreviewCopyHandler(): Handler {
        val existing = quickPreviewCopyHandler
        if (existing != null) return existing
        val thread = HandlerThread("vela-quick-preview-copy", android.os.Process.THREAD_PRIORITY_BACKGROUND).apply {
            start()
        }
        val handler = Handler(thread.looper)
        quickPreviewCopyThread = thread
        quickPreviewCopyHandler = handler
        return handler
    }

    /**
     * 0ms-perceived-latency async PixelCopy capture of the live active `SurfaceView` into
     * `previewThumbnails` for both `"host:<hostId>"` and `"display:<hostId>:<displayId>"`.
     */
    private fun captureActiveSurfacePreviewAsync(
        targetHostId: String? = sessionHub.activeHostId,
        targetDisplayId: String = sessionHub.activeSlot?.activeDisplayId.orEmpty()
    ) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        if (isDestroyed || isFinishing || intentionalDisconnect) return
        val hostId = targetHostId?.trim().orEmpty()
        if (hostId.isEmpty()) return
        val sv = videoSurfaceView ?: return
        val surface = sv.holder?.surface ?: return
        if (!surface.isValid || sv.width <= 0 || sv.height <= 0) return
        if (!quickPreviewCopyInFlight.compareAndSet(false, true)) return

        val srcW = sv.width.coerceAtLeast(1)
        val srcH = sv.height.coerceAtLeast(1)
        val maxEdge = 960f
        val scale = minOf(maxEdge / maxOf(srcW, srcH), 1f)
        val outW = (srcW * scale).toInt().coerceAtLeast(64)
        val outH = (srcH * scale).toInt().coerceAtLeast(64)

        var bitmap: Bitmap? = null
        try {
            bitmap = Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888)
            val targetBitmap = bitmap
            PixelCopy.request(
                sv,
                targetBitmap,
                { copyResult ->
                    quickPreviewCopyInFlight.set(false)
                    if (copyResult == PixelCopy.SUCCESS && !isDestroyed && !isFinishing) {
                        val sizeBytes = targetBitmap.allocationByteCount.toLong().coerceAtLeast(1L)
                        val img = targetBitmap.asImageBitmap()
                        mainHandler.post {
                            if (!isDestroyed && !isFinishing) {
                                displayPreviewCache.put("host:$hostId", img, sizeBytes)
                                if (targetDisplayId.isNotBlank()) {
                                    displayPreviewCache.put("display:$hostId:$targetDisplayId", img, sizeBytes)
                                }
                                previewThumbnails = displayPreviewCache.snapshot()
                                if (rotationTransitionActive && hostId == sessionHub.activeHostId) {
                                    rotationTransitionPreview = img
                                }
                                if (awaitingSurfaceResumeFrame && surfaceResumeCoverBitmap == null && hostId == sessionHub.activeHostId) {
                                    surfaceResumeCoverBitmap = img
                                }
                            }
                        }
                    } else {
                        try {
                            if (!targetBitmap.isRecycled) targetBitmap.recycle()
                        } catch (_: Throwable) {
                        }
                    }
                },
                ensureQuickPreviewCopyHandler()
            )
        } catch (_: Throwable) {
            quickPreviewCopyInFlight.set(false)
            try {
                if (bitmap != null && !bitmap.isRecycled) bitmap.recycle()
            } catch (_: Throwable) {
            }
        }
    }

    private fun isCurrentSlotGeneration(hostId: String, generation: Int): Boolean =
        SlotGenerationGate.isCurrent(sessionHub.getSlot(hostId), generation)

    private fun isActiveSlotGeneration(hostId: String, generation: Int): Boolean =
        sessionHub.isActive(hostId) && isCurrentSlotGeneration(hostId, generation)

    private fun isSwitchTransitionBlockingInput(): Boolean =
        switchTransitionBlockingInput ||
            switchTransitionCoordinator.isBlockingInput ||
            sessionStore.current.waitingForFrameRecovery

    private fun isRemoteCanvasInputAllowed(): Boolean {
        val snap = sessionStore.current
        return snap.isConnected &&
            snap.hasFirstFrame &&
            !isSwitchTransitionBlockingInput()
    }

    private fun cancelFirstFrameWatchdog() {
        firstFrameWatchdogRunnable?.let { mainHandler.removeCallbacks(it) }
        firstFrameWatchdogRunnable = null
    }

    private fun scheduleFirstFrameWatchdog(hostId: String, generation: Int) {
        cancelFirstFrameWatchdog()
        if (sessionHub.isActivityInBackground || intentionalDisconnect || isDestroyed || isFinishing) return
        if ((sessionStore.current.hasFirstFrame && !awaitingSurfaceResumeFrame) || !currentLockDecision().keepLiveStream) return
        val expectedToken = switchTransitionCoordinator.currentToken
        val watchdog = Runnable {
            firstFrameWatchdogRunnable = null
            if (sessionHub.isActivityInBackground || intentionalDisconnect || isDestroyed || isFinishing) return@Runnable
            if (!isActiveSlotGeneration(hostId, generation)) return@Runnable
            if (switchTransitionCoordinator.currentToken != expectedToken) return@Runnable
            val slot = sessionHub.getSlot(hostId) ?: return@Runnable
            if (!slot.helloAcked ||
                !sessionStore.current.isConnected ||
                (sessionStore.current.hasFirstFrame && !awaitingSurfaceResumeFrame)
            ) {
                return@Runnable
            }
            if (!currentLockDecision().keepLiveStream) return@Runnable
            // Never falsely declare hasFirstFrame = true; surface explicit recovery UI instead.
            sessionStore.onFrameWaitTimedOut()
        }
        firstFrameWatchdogRunnable = watchdog
        mainHandler.postDelayed(watchdog, FIRST_FRAME_WATCHDOG_TIMEOUT_MS)
    }

    private fun scheduleSwitchTransitionTimeout(hostId: String, generation: Int, token: Long) {
        switchTransitionTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        val timeout = Runnable {
            switchTransitionTimeoutRunnable = null
            if (intentionalDisconnect || isDestroyed || isFinishing) return@Runnable
            if (!isActiveSlotGeneration(hostId, generation)) return@Runnable
            if (switchTransitionCoordinator.onTimeout(hostId, generation, token)) {
                // Keep remote input frozen and surface explicit "正在等待画面 / 重试 / 返回" recovery UI.
                switchTransitionBlockingInput = true
                sessionStore.onFrameWaitTimedOut()
            }
        }
        switchTransitionTimeoutRunnable = timeout
        mainHandler.postDelayed(timeout, SWITCH_TRANSITION_TIMEOUT_MS)
    }

    private fun armSwitchTransitionPreview(
        targetHostId: String,
        targetGeneration: Int,
        kind: SwitchTransitionKind,
        primaryKey: String,
        awaitingDisplayId: String? = null,
        fallbackKey: String? = null,
        outgoingFallbackKey: String? = null,
        transitionLabel: String = ""
    ): Long {
        cancelFirstFrameWatchdog()
        clearRotationTransition()
        clearSurfaceResumeCover()
        switchTransitionTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        switchTransitionTimeoutRunnable = null
        switchSpinnerDelayRunnable?.let { mainHandler.removeCallbacks(it) }
        switchSpinnerDelayRunnable = null
        pendingSwitchVideoSize = null
        pendingSwitchVideoScale = null
        sessionStore.clearFrameWaitRecovery()

        val snap = switchTransitionCoordinator.arm(
            targetHostId = targetHostId,
            targetConnectGeneration = targetGeneration,
            kind = kind,
            nowMs = SystemClock.uptimeMillis(),
            awaitingDisplayId = awaitingDisplayId,
            baselineWidth = remoteVideoWidth,
            baselineHeight = remoteVideoHeight
        )
        val preview = previewThumbnails[primaryKey]
            ?: fallbackKey?.let { previewThumbnails[it] }
            ?: outgoingFallbackKey?.let { previewThumbnails[it] }
        switchTransitionPreview = preview
        switchTransitionLabel = transitionLabel.ifBlank { getString(R.string.session_switching_ellipsis) }
        switchTransitionBlockingInput = true
        // Fast hot-switches (~80–200ms) resolve silently without flashing a dark scrim or spinner;
        // reveal the progress card only if the switch takes longer than SWITCH_SPINNER_DELAY_MS.
        switchOverlayShowSpinner = false
        val spinnerTask = Runnable {
            switchSpinnerDelayRunnable = null
            if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                switchTransitionCoordinator.isActive &&
                switchTransitionCoordinator.currentToken == snap.token
            ) {
                switchOverlayShowSpinner = true
            }
        }
        switchSpinnerDelayRunnable = spinnerTask
        mainHandler.postDelayed(spinnerTask, SWITCH_SPINNER_DELAY_MS)
        scheduleSwitchTransitionTimeout(targetHostId, targetGeneration, snap.token)
        syncPresenterTransitionActive()
        if (kind == SwitchTransitionKind.DISPLAY_SWITCH && awaitingDisplayId == null) {
            // On host-initiated switches a static screen's only IDR can precede the control update.
            requestDisplaySwitchOutput()
        }
        return snap.token
    }

    private fun requestDisplaySwitchOutput() {
        val snap = switchTransitionCoordinator.activeSnapshot ?: return
        val slot = sessionHub.getSlot(snap.targetHostId) ?: return
        slot.transport.requestKeyframe()
        // macOS skips static-screen IDRs during SCStream handover. Windows deduplicates requests
        // for max(400ms, 2 RTT). Allow one telemetry poll after that before a single recovery request.
        val delayMs = maxOf(400L, (slot.rttMs * 2).toLong()) + 250L
        if (SystemClock.uptimeMillis() - snap.armedAtMs + delayMs >= SWITCH_TRANSITION_TIMEOUT_MS) return
        mainHandler.postDelayed({
            if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                switchTransitionCoordinator.isWaitingForDisplayOutput(snap.token) &&
                isActiveSlotGeneration(snap.targetHostId, snap.targetConnectGeneration)
            ) {
                slot.transport.requestKeyframe()
            }
        }, delayMs)
    }

    private fun clearSwitchTransitionPreview(expectedToken: Long? = null) {
        val cleared = switchTransitionCoordinator.clear(expectedToken)
        if (!cleared && expectedToken != null) {
            return
        }
        dismissSwitchPreview()
    }

    private fun dismissSwitchPreview() {
        switchTransitionTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        switchTransitionTimeoutRunnable = null
        switchSpinnerDelayRunnable?.let { mainHandler.removeCallbacks(it) }
        switchSpinnerDelayRunnable = null
        switchTransitionBlockingInput = false
        switchOverlayShowSpinner = false
        if (switchTransitionPreview != null) {
            switchTransitionPreview = null
        }
        pendingSwitchVideoScale?.let { pendingScale ->
            pendingSwitchVideoScale = null
            remoteVideoScale = pendingScale
        }
        pendingSwitchVideoSize?.let { (pw, ph) ->
            pendingSwitchVideoSize = null
            updateRemoteVideoSize(pw, ph)
        }
        sessionStore.clearFrameWaitRecovery()
        syncPresenterTransitionActive()
    }

    private fun retryWaitingForFrame() {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val active = sessionHub.activeSlot ?: return
        sessionStore.clearFrameWaitRecovery()
        if (!active.isConnected) {
            clearSwitchTransitionPreview()
            retryManualReconnect()
            return
        }
        val retriedSwitch = switchTransitionCoordinator.onRetry(SystemClock.uptimeMillis())
        if (retriedSwitch != null) {
            switchTransitionBlockingInput = true
            scheduleSwitchTransitionTimeout(
                hostId = retriedSwitch.targetHostId,
                generation = retriedSwitch.targetConnectGeneration,
                token = retriedSwitch.token
            )
        } else {
            scheduleFirstFrameWatchdog(active.hostId, active.connectGeneration)
        }
        presenter?.resetFirstFrameNotification()
        videoDecodeRoute.activeSurface?.takeIf { it.isValid }?.let { surf ->
            attachActiveVideoSurface(surf, allowKeyframeRequest = false)
        }
        sessionHub.retryActiveForegroundMediaResume(active.hostId, active.connectGeneration)
        val pendingTarget = retriedSwitch?.awaitingDisplayId
        if (pendingTarget == null) {
            if (retriedSwitch?.kind == SwitchTransitionKind.DISPLAY_SWITCH) {
                requestDisplaySwitchOutput()
            } else {
                active.transport.requestKeyframe()
            }
        } else if (sessionHub.requestDisplayTarget(
                active.hostId, pendingTarget, currentVirtualOrientationSpec(), sessionStore.current.orientationLocked
            )
        ) {
            val label = active.displays.firstOrNull { it.id == pendingTarget }?.displayLabel ?: pendingTarget
            armPendingDisplaySwitch(active.hostId, pendingTarget, label, retriedSwitch.token)
        }
        showToast(getString(R.string.session_requesting_frame), 1400L)
    }

    private fun resolveCachedActivePreview(): ImageBitmap? {
        val activeSlot = sessionHub.activeSlot ?: return null
        val hostId = activeSlot.hostId.trim()
        if (hostId.isEmpty()) return null
        val displayId = activeSlot.activeDisplayId.trim()
        if (displayId.isNotEmpty()) {
            previewThumbnails["display:$hostId:$displayId"]?.let { return it }
        }
        return previewThumbnails["host:$hostId"]
    }

    private fun cancelSurfaceResumeRetries() {
        for (r in surfaceResumeRetryRunnables) {
            mainHandler.removeCallbacks(r)
        }
        surfaceResumeRetryRunnables.clear()
        surfaceResumeProbeTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        surfaceResumeProbeTimeoutRunnable = null
    }

    private fun clearSurfaceResumeCover() {
        awaitingSurfaceResumeFrame = false
        cancelSurfaceResumeRetries()
        if (surfaceResumeCoverBitmap != null) {
            surfaceResumeCoverBitmap = null
        }
        syncPresenterTransitionActive()
    }

    private fun scheduleSurfaceResumeRetries(hostId: String, generation: Int) {
        cancelSurfaceResumeRetries()
        val retryDelays = listOf(350L, 900L)
        for (delayMs in retryDelays) {
            val retry = Runnable {
                if (!awaitingSurfaceResumeFrame ||
                    sessionHub.isActivityInBackground ||
                    intentionalDisconnect ||
                    isDestroyed ||
                    isFinishing
                ) return@Runnable
                if (!isActiveSlotGeneration(hostId, generation) || !sessionStore.current.isConnected) return@Runnable
                val slot = sessionHub.getSlot(hostId) ?: return@Runnable
                if (slot.helloAcked) {
                    sessionHub.retryActiveForegroundMediaResume(hostId, generation)
                    slot.transport.requestKeyframe()
                }
            }
            surfaceResumeRetryRunnables.add(retry)
            mainHandler.postDelayed(retry, delayMs)
        }
        val probeTask = Runnable {
            if (!awaitingSurfaceResumeFrame ||
                sessionHub.isActivityInBackground ||
                intentionalDisconnect ||
                isDestroyed ||
                isFinishing
            ) return@Runnable
            if (!isActiveSlotGeneration(hostId, generation) || !sessionStore.current.isConnected) return@Runnable
            if (backgroundResumeProbe.probeInFlight) return@Runnable
            val slot = sessionHub.getSlot(hostId) ?: return@Runnable
            val targetClient = slot.effectiveNativeClient() ?: return@Runnable
            val sentPingAtMs = SystemClock.uptimeMillis()
            lifecycleScope.launch(Dispatchers.IO) {
                targetClient.sendPing(SystemClock.elapsedRealtimeNanos() / 1000L)
            }
            val fallbackTimeout = Runnable {
                surfaceResumeProbeTimeoutRunnable = null
                if (!awaitingSurfaceResumeFrame ||
                    sessionHub.isActivityInBackground ||
                    intentionalDisconnect ||
                    isDestroyed ||
                    isFinishing
                ) return@Runnable
                if (!isActiveSlotGeneration(hostId, generation)) return@Runnable
                val currentSlot = sessionHub.getSlot(hostId) ?: return@Runnable
                if (currentSlot.lastPongAtMs < sentPingAtMs) {
                    VelaDiagnosticLog.w("Session", "Surface resume frame stalled without pong; reconnecting host $hostId")
                    clearSurfaceResumeCover()
                    sessionStore.onNetworkRoamingReconnect(getString(R.string.session_network_foreground_return), clearError = true)
                    initiateConnectForSlot(hostId, isAutoReconnect = true)
                } else {
                    sessionHub.retryActiveForegroundMediaResume(hostId, generation)
                    currentSlot.transport.requestKeyframe()
                }
            }
            surfaceResumeProbeTimeoutRunnable = fallbackTimeout
            mainHandler.postDelayed(fallbackTimeout, 1_000L)
        }
        surfaceResumeRetryRunnables.add(probeTask)
        mainHandler.postDelayed(probeTask, 2_200L)
    }

    private fun clearRotationTransition() {
        rotationHintRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationHintRunnable = null
        rotationTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationTimeoutRunnable = null
        rotationImmediateRevealRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationImmediateRevealRunnable = null
        rotationTransitionCoordinator.clear()
        if (rotationTransitionActive) rotationTransitionActive = false
        if (rotationTransitionShowHint) rotationTransitionShowHint = false
        syncPresenterTransitionActive()
    }

    private fun completeRotationTransition(commit: RotationCommitResult) {
        rotationHintRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationHintRunnable = null
        rotationTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationTimeoutRunnable = null
        rotationImmediateRevealRunnable?.let { mainHandler.removeCallbacks(it) }
        rotationImmediateRevealRunnable = null
        commit.scale?.let { remoteVideoScale = it.coerceIn(1, 4) }
        val sizeChanged = commit.width > 0 && commit.height > 0 &&
            (commit.width != remoteVideoWidth || commit.height != remoteVideoHeight)
        if (sizeChanged) {
            sessionHub.activeSlot?.let {
                it.remoteVideoWidth = commit.width
                it.remoteVideoHeight = commit.height
            }
            updateRemoteVideoSize(commit.width, commit.height)
        } else {
            relayoutVideoViews()
        }
        updateImeViewportShift(animate = false)
        // Subtle 180ms scale settle synced with Compose overlay fade-out for a crisp one-shot reveal.
        listOfNotNull(videoSurfaceView, videoCursorOverlay).forEach { v ->
            v.animate().cancel()
            v.scaleX = 0.985f
            v.scaleY = 0.985f
            v.animate()
                .scaleX(1f)
                .scaleY(1f)
                .setDuration(180L)
                .setInterpolator(android.view.animation.DecelerateInterpolator())
                .start()
        }
        rotationTransitionShowHint = false
        rotationTransitionActive = false
        syncPresenterTransitionActive()
    }

    private fun armRotationTransition(
        targetPortrait: Boolean,
        awaitingLayout: Boolean
    ) {
        clearRotationTransition()
        val snap = sessionStore.current
        val isPhysicalDisplay = snap.hostSupportsDisplaySwitch && snap.activeDisplayId != "virtual"
        val expectHostChange = !isPhysicalDisplay && !snap.orientationLocked
        val token = rotationTransitionCoordinator.arm(
            targetPortrait = targetPortrait,
            expectHostOrientationChange = expectHostChange,
            layoutAlreadySettled = !awaitingLayout,
            nowMs = SystemClock.uptimeMillis()
        )
        rotationTransitionPreview = resolveCachedActivePreview()
        rotationTransitionLabel = if (targetPortrait) getString(R.string.session_adapting_portrait) else getString(R.string.session_adapting_landscape)
        rotationTransitionShowHint = false
        rotationTransitionActive = true
        syncPresenterTransitionActive()

        val activeSlot = sessionHub.activeSlot
        captureActiveSurfacePreviewAsync(activeSlot?.hostId, activeSlot?.activeDisplayId.orEmpty())

        val hintTask = Runnable {
            rotationHintRunnable = null
            if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                rotationTransitionCoordinator.active &&
                rotationTransitionCoordinator.token == token
            ) {
                rotationTransitionShowHint = true
            }
        }
        rotationHintRunnable = hintTask
        mainHandler.postDelayed(hintTask, RotationTransitionCoordinator.HINT_PILL_DELAY_MS)

        val timeoutTask = Runnable {
            rotationTimeoutRunnable = null
            if (intentionalDisconnect || isDestroyed || isFinishing) return@Runnable
            val commit = rotationTransitionCoordinator.onTimeout(token) ?: return@Runnable
            completeRotationTransition(commit)
        }
        rotationTimeoutRunnable = timeoutTask
        mainHandler.postDelayed(timeoutTask, RotationTransitionCoordinator.DEFAULT_TIMEOUT_MS)

        if (!expectHostChange && !awaitingLayout) {
            val revealTask = Runnable {
                rotationImmediateRevealRunnable = null
                if (intentionalDisconnect || isDestroyed || isFinishing) return@Runnable
                val commit = rotationTransitionCoordinator.consumeIfReady() ?: return@Runnable
                completeRotationTransition(commit)
            }
            rotationImmediateRevealRunnable = revealTask
            mainHandler.postDelayed(revealTask, 60L)
        }
    }

    private fun onActiveHostFrameRendered(
        hostId: String,
        generation: Int,
        width: Int,
        height: Int,
        gopStartNs: Long,
        capturedToken: Long
    ) {
        if (capturedToken != switchTransitionCoordinator.currentToken) return
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        if (!isActiveSlotGeneration(hostId, generation)) return
        val slot = sessionHub.getSlot(hostId) ?: return
        if (!slot.helloAcked || !sessionStore.current.isConnected) return

        val nowMs = SystemClock.uptimeMillis()
        if (HostDisplaySwitchTransitionPolicy.isStaleOutgoingFrameDuringDisplaySwitch(
                switchSnap = switchTransitionCoordinator.activeSnapshot,
                pendingTargetSize = pendingSwitchVideoSize,
                frameWidth = width,
                frameHeight = height,
                nowMs = nowMs
            )
        ) {
            return
        }
        // Reject stale output before it can dismiss recovery UI, resize the Surface or
        // satisfy a first-frame watchdog. The switch cover also protects input while timed out.
        val clearedSwitch = switchTransitionCoordinator.isBlockingInput
        if (clearedSwitch && !switchTransitionCoordinator.onRenderedFrame(
                hostId, generation, slot.helloAcked, gopStartNs, capturedToken
            )
        ) return

        cancelFirstFrameWatchdog()
        if (awaitingSurfaceResumeFrame) clearSurfaceResumeCover()
        if (!slot.hasFirstFrame || !sessionStore.current.hasFirstFrame || sessionStore.current.waitingForFrameRecovery) {
            slot.hasFirstFrame = true
            sessionStore.onFirstFrameRendered()
            syncPresenterTransitionActive()
        }
        if (rotationTransitionCoordinator.active && !clearedSwitch) {
            rotationTransitionCoordinator.onRenderedFrame(width, height)?.let { completeRotationTransition(it) }
            return
        }
        if (width > 0 && height > 0 && (width != remoteVideoWidth || height != remoteVideoHeight)) {
            slot.remoteVideoWidth = width
            slot.remoteVideoHeight = height
            pendingSwitchVideoScale?.let { pendingScale ->
                pendingSwitchVideoScale = null
                remoteVideoScale = pendingScale
            }
            updateRemoteVideoSize(width, height)
        }
        if (clearedSwitch) {
            if (width > 0 && height > 0) pendingSwitchVideoSize = null
            dismissSwitchPreview()
        }
    }

    private fun onKotlinPresenterFrameRendered(width: Int, height: Int, gopStartNs: Long) {
        val active = sessionHub.activeSlot ?: return
        onActiveHostFrameRendered(
            hostId = active.hostId,
            generation = active.connectGeneration,
            width = width,
            height = height,
            gopStartNs = gopStartNs,
            capturedToken = switchTransitionCoordinator.currentToken
        )
    }

    private fun handleQuickSwitcherOpened() {
        val activeSlot = sessionHub.activeSlot
        captureActiveSurfacePreviewAsync(activeSlot?.hostId, activeSlot?.activeDisplayId.orEmpty())
        val slotsSnapshot = sessionHub.allSlots().map { slot ->
            Triple(slot.hostId, slot.connectGeneration, slot.displays.size.coerceAtLeast(1))
        }
        val viewportEdge = maxOf(
            resources.displayMetrics.widthPixels,
            resources.displayMetrics.heightPixels
        ).coerceIn(360, ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX)
        lifecycleScope.launch(Dispatchers.IO) {
            for ((slotHostId, slotGen, displayCount) in slotsSnapshot) {
                val planned = thumbnailBudgeter.planDisplayThumbnailRequest(
                    hostId = slotHostId,
                    connectGeneration = slotGen,
                    isVisible = true,
                    visibleCount = displayCount,
                    viewportMaxEdgePx = viewportEdge
                )
                activeDisplayThumbnailBudgets[slotHostId] = planned.budget
                sessionHub.requestDisplayThumbnailsForSlot(
                    hostId = slotHostId,
                    maxWidth = planned.budget.maxWidth,
                    maxHeight = planned.budget.maxHeight
                )
            }
        }
    }

    private fun requestBudgetedWindowThumbnails() {
        val activeSlot = sessionHub.activeSlot ?: return
        val planned = thumbnailBudgeter.planWindowThumbnailRequest(
            hostId = activeSlot.hostId,
            connectGeneration = activeSlot.connectGeneration,
            isVisible = true,
            visibleWindowCount = windowsList.size.coerceAtLeast(6)
        )
        activeWindowThumbnailBudget = planned.budget
        client.requestWindowThumbnails(
            maxWidth = planned.budget.maxWidth,
            maxHeight = planned.budget.maxHeight
        )
    }

    private fun persistHostMetadataAsync(
        hostId: String?,
        fingerprint: String? = null,
        p2pEndpointId: String? = null,
        hostOs: String? = null,
        lanIp: String? = null,
        remoteIp: String? = null,
        globalIpv6s: List<String>? = null,
        port: Int? = null,
        rfbUsername: String? = null,
        preferredDisplayTarget: String? = null,
        lastDisplayName: String? = null,
        lastSessionOutcome: String? = null,
        markConnectedNow: Boolean = false
    ) {
        val appCtx = applicationContext
        lifecycleScope.launch(Dispatchers.IO) {
            try {
                VelaHostStore.updateHostMetadata(
                    context = appCtx,
                    hostId = hostId?.ifBlank { null },
                    fingerprint = fingerprint,
                    p2pEndpointId = p2pEndpointId,
                    hostOs = hostOs,
                    lanIp = lanIp,
                    remoteIp = remoteIp,
                    globalIpv6s = globalIpv6s,
                    port = port,
                    rfbUsername = rfbUsername,
                    preferredDisplayTarget = preferredDisplayTarget,
                    lastDisplayName = lastDisplayName,
                    lastSessionOutcome = lastSessionOutcome,
                    markConnectedNow = markConnectedNow
                )
            } catch (_: Throwable) {
            }
        }
    }

    private fun decodeSampledBitmapBytes(
        bytes: ByteArray,
        maxWidth: Int,
        maxHeight: Int
    ): Pair<ImageBitmap, Long>? {
        if (bytes.isEmpty()) return null
        return try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            val sampleSize = ThumbnailRequestBudgeter.computeInSampleSize(
                srcWidth = bounds.outWidth,
                srcHeight = bounds.outHeight,
                maxWidth = maxWidth,
                maxHeight = maxHeight
            )
            val opts = BitmapFactory.Options().apply { inSampleSize = sampleSize }
            val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts) ?: return null
            val byteSize = bmp.allocationByteCount.toLong().coerceAtLeast(1L)
            bmp.asImageBitmap() to byteSize
        } catch (_: Throwable) {
            null
        }
    }

    private fun decodeSampledBitmapFile(
        path: String,
        maxWidth: Int,
        maxHeight: Int
    ): Pair<ImageBitmap, Long>? {
        return try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeFile(path, bounds)
            val sampleSize = ThumbnailRequestBudgeter.computeInSampleSize(
                srcWidth = bounds.outWidth,
                srcHeight = bounds.outHeight,
                maxWidth = maxWidth,
                maxHeight = maxHeight
            )
            val opts = BitmapFactory.Options().apply { inSampleSize = sampleSize }
            val bmp = BitmapFactory.decodeFile(path, opts) ?: return null
            val byteSize = bmp.allocationByteCount.toLong().coerceAtLeast(1L)
            bmp.asImageBitmap() to byteSize
        } catch (_: Throwable) {
            null
        }
    }

    private fun acquireLowLatencyWifiLock() {
        try {
            val lock = wifiLowLatencyLock ?: run {
                val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                } else {
                    @Suppress("DEPRECATION")
                    WifiManager.WIFI_MODE_FULL_HIGH_PERF
                }
                wm?.createWifiLock(mode, "Vela:LowLatencySession")?.apply {
                    setReferenceCounted(false)
                }.also { wifiLowLatencyLock = it }
            }
            if (lock != null && !lock.isHeld) {
                lock.acquire()
            }
        } catch (_: Throwable) {
        }
    }

    private fun releaseLowLatencyWifiLock() {
        try {
            wifiLowLatencyLock?.let { lock ->
                if (lock.isHeld) {
                    lock.release()
                }
            }
        } catch (_: Throwable) {
        }
    }

    private fun cancelRoamingAndOfflineTimers() {
        roamingProbeRunnable?.let { mainHandler.removeCallbacks(it) }
        roamingProbeRunnable = null
        roamingProbeActive = false
        roamingProbeLabel = ""
        roamingProbeHostId = ""
        roamingProbeGeneration = 0
        networkOfflineGraceRunnable?.let { mainHandler.removeCallbacks(it) }
        networkOfflineGraceRunnable = null
        lanUpgradeDebounceRunnable?.let { mainHandler.removeCallbacks(it) }
        lanUpgradeDebounceRunnable = null
        directUpgradeDebounceRunnable?.let { mainHandler.removeCallbacks(it) }
        directUpgradeDebounceRunnable = null
        livenessWarnShown = false
    }

    private fun cancelRoamingProbe() {
        roamingProbeRunnable?.let { mainHandler.removeCallbacks(it) }
        roamingProbeRunnable = null
        roamingProbeActive = false
        roamingProbeLabel = ""
        roamingProbeHostId = ""
        roamingProbeGeneration = 0
    }

    private val networkRoamingCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            val newHandle = network.networkHandle
            val prevHandle = activeNetworkHandle
            activeNetworkHandle = newHandle
            val caps = try {
                connectivityManager?.getNetworkCapabilities(network)
            } catch (_: Throwable) {
                null
            }
            val isWifi = caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
            val isCell = caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true
            val hasVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
            val prevWifi = activeTransportIsWifi
            val prevCell = activeTransportIsCell
            val prevVpn = activeTransportHasVpn
            if (isWifi || isCell) {
                activeTransportIsWifi = isWifi
                activeTransportIsCell = isCell
            }
            if (caps != null) {
                activeTransportHasVpn = hasVpn
            }
            if (prevHandle == -1L) return
            val vpnToggled = prevVpn != null && caps != null && prevVpn != hasVpn
            val transportChanged = (isWifi || isCell) && (prevWifi != isWifi || prevCell != isCell)
            if (prevHandle != newHandle || transportChanged || vpnToggled) {
                val sameInterface = NetworkRoamingPolicy.isSameInterfaceRebind(
                    previousNetworkHandle = prevHandle,
                    newNetworkHandle = newHandle,
                    transportChanged = transportChanged,
                    vpnToggled = vpnToggled
                )
                networkEpoch += 1L
                val label = when {
                    vpnToggled && !transportChanged -> if (hasVpn) getString(R.string.session_net_vpn_on) else getString(R.string.session_net_vpn_off)
                    isWifi -> getString(R.string.session_net_wifi)
                    isCell -> getString(R.string.session_net_cellular)
                    else -> getString(R.string.session_net_changed)
                }
                handleNetworkRoamingEvent(
                    label = label,
                    isNewWifi = isWifi,
                    isNewCell = isCell,
                    vpnToggled = vpnToggled,
                    sameInterface = sameInterface
                )
            }
        }

        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            val isWifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
            val isCell = caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
            val hasVpn = caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
            val hasInternet = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            if (!isWifi && !isCell) {
                // Under Android VPNs (e.g. FlClash/Tailscale TUN), losing both Wi-Fi and Cellular
                // may keep the VPN Network handle alive while dropping all underlying transports.
                if (hasVpn && (!hasInternet || activeTransportIsWifi != null || activeTransportIsCell != null)) {
                    activeTransportIsWifi = null
                    activeTransportIsCell = null
                    activeTransportHasVpn = true
                    networkEpoch += 1L
                    handleDefaultNetworkLost(network.networkHandle, hasRemainingDefault = false)
                }
                return
            }
            val prevHandle = activeNetworkHandle
            val prevWifi = activeTransportIsWifi
            val prevCell = activeTransportIsCell
            val prevVpn = activeTransportHasVpn
            activeNetworkHandle = network.networkHandle
            activeTransportIsWifi = isWifi
            activeTransportIsCell = isCell
            activeTransportHasVpn = hasVpn
            val transportChanged = (prevWifi != null && prevWifi != isWifi) ||
                (prevCell != null && prevCell != isCell) ||
                (prevWifi == null && prevCell == null)
            val vpnToggled = prevVpn != null && prevVpn != hasVpn
            if (transportChanged || vpnToggled) {
                val sameInterface = NetworkRoamingPolicy.isSameInterfaceRebind(
                    previousNetworkHandle = prevHandle,
                    newNetworkHandle = network.networkHandle,
                    transportChanged = transportChanged,
                    vpnToggled = vpnToggled
                )
                networkEpoch += 1L
                val label = when {
                    vpnToggled && !transportChanged -> if (hasVpn) getString(R.string.session_net_vpn_on) else getString(R.string.session_net_vpn_off)
                    isWifi -> getString(R.string.session_net_wifi)
                    else -> getString(R.string.session_net_cellular)
                }
                handleNetworkRoamingEvent(
                    label = label,
                    isNewWifi = isWifi,
                    isNewCell = isCell,
                    vpnToggled = vpnToggled,
                    sameInterface = sameInterface
                )
            }
        }

        override fun onLost(network: Network) {
            val lostHandle = network.networkHandle
            if (activeNetworkHandle == lostHandle || activeNetworkHandle == -1L) {
                activeNetworkHandle = -2L
                activeTransportIsWifi = null
                activeTransportIsCell = null
                activeTransportHasVpn = null
            }
            networkEpoch += 1L
            val remaining = try {
                connectivityManager?.activeNetwork
            } catch (_: Throwable) {
                null
            }
            handleDefaultNetworkLost(lostHandle, hasRemainingDefault = remaining != null)
        }
    }

    private fun registerNetworkRoamingCallback() {
        if (networkCallbackRegistered) return
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
            connectivityManager = cm
            val current = cm.activeNetwork
            if (current != null) {
                activeNetworkHandle = current.networkHandle
                val caps = cm.getNetworkCapabilities(current)
                activeTransportIsWifi = caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                activeTransportIsCell = caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
                activeTransportHasVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
            }
            // Track ONLY the system active default network (`minSdk = 29`) so background standby
            // networks never clobber transport state and Wi-Fi <-> Cellular / VPN switches fire cleanly.
            cm.registerDefaultNetworkCallback(networkRoamingCallback)
            networkCallbackRegistered = true
        } catch (_: Throwable) {
        }
    }

    private fun unregisterNetworkRoamingCallback() {
        if (!networkCallbackRegistered) return
        networkCallbackRegistered = false
        try {
            connectivityManager?.unregisterNetworkCallback(networkRoamingCallback)
        } catch (_: Throwable) {
        }
    }

    private fun handleDefaultNetworkLost(
        @Suppress("UNUSED_PARAMETER") lostHandle: Long,
        hasRemainingDefault: Boolean
    ) {
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing ||
                !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
            ) {
                return@post
            }
            val activeSlot = sessionHub.activeSlot ?: return@post
            val snap = sessionStore.current
            if (!snap.isConnected && !snap.isHandshaking) return@post
            val pathKind = ConnectionPathClassifier.classify(activeSlot.connectedAddr)
            when (
                NetworkRoamingPolicy.decideNetworkLostAction(
                    currentPathKind = pathKind,
                    hasRemainingDefaultNetwork = hasRemainingDefault
                )
            ) {
                NetworkLostAction.KEEP_USB_NO_OP -> return@post
                NetworkLostAction.LAN_WIFI_LOST_IMMEDIATE_NOTICE -> {
                    cancelRoamingProbe()
                    lanUpgradeDebounceRunnable?.let { mainHandler.removeCallbacks(it) }
                    lanUpgradeDebounceRunnable = null
                    networkOfflineGraceRunnable?.let { mainHandler.removeCallbacks(it) }
                    val activeId = activeSlot.hostId
                    val genAtLoss = activeSlot.connectGeneration
                    // Private LAN socket is immediately dead when Wi-Fi drops; surface honest
                    // feedback at once instead of waiting for QUIC's 20s idle timeout.
                    if (hasRemainingDefault) {
                        sessionStore.onNetworkRoamingReconnect(getString(R.string.session_net_wifi_lost_label), clearError = false)
                        showToast(getString(R.string.session_net_wifi_lost_toast), 2000L)
                        val task = Runnable {
                            networkOfflineGraceRunnable = null
                            if (intentionalDisconnect || isDestroyed || isFinishing ||
                                !isActiveSlotGeneration(activeId, genAtLoss)
                            ) {
                                return@Runnable
                            }
                            activeSlot.reconnectBackoff.onNetworkAvailable()
                            slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                            initiateConnectForSlot(activeId, isAutoReconnect = true)
                        }
                        networkOfflineGraceRunnable = task
                        mainHandler.postDelayed(task, NetworkRoamingPolicy.OFFLINE_GRACE_MS)
                    } else {
                        sessionStore.onNetworkOffline(getString(R.string.session_net_offline))
                        showToast(getString(R.string.session_net_offline), 2400L)
                    }
                }
                NetworkLostAction.OFFLINE_AFTER_GRACE -> {
                    networkOfflineGraceRunnable?.let { mainHandler.removeCallbacks(it) }
                    val activeId = activeSlot.hostId
                    val genAtLoss = activeSlot.connectGeneration
                    val task = Runnable {
                        networkOfflineGraceRunnable = null
                        if (intentionalDisconnect || isDestroyed || isFinishing ||
                            !isActiveSlotGeneration(activeId, genAtLoss)
                        ) {
                            return@Runnable
                        }
                        val liveDefault = try {
                            connectivityManager?.activeNetwork
                        } catch (_: Throwable) {
                            null
                        }
                        if (liveDefault == null) {
                            cancelRoamingProbe()
                            sessionStore.onNetworkOffline(getString(R.string.session_net_offline))
                            showToast(getString(R.string.session_net_offline), 2400L)
                        } else if (liveDefault.networkHandle != activeNetworkHandle) {
                            val liveCaps = try {
                                connectivityManager?.getNetworkCapabilities(liveDefault)
                            } catch (_: Throwable) {
                                null
                            }
                            val liveWifi = liveCaps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
                            val liveCell = liveCaps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true
                            val liveVpn = liveCaps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
                            activeNetworkHandle = liveDefault.networkHandle
                            activeTransportIsWifi = liveWifi
                            activeTransportIsCell = liveCell
                            activeTransportHasVpn = liveVpn
                            val fallbackLabel = when {
                                liveWifi -> getString(R.string.session_net_wifi)
                                liveCell -> getString(R.string.session_net_cellular)
                                else -> getString(R.string.session_net_changed)
                            }
                            handleNetworkRoamingEvent(
                                label = fallbackLabel,
                                isNewWifi = liveWifi,
                                isNewCell = liveCell,
                                vpnToggled = true
                            )
                        }
                    }
                    networkOfflineGraceRunnable = task
                    mainHandler.postDelayed(task, NetworkRoamingPolicy.OFFLINE_GRACE_MS)
                }
            }
        }
    }

    /**
     * Non-disruptive OS routing & local interface reachability pre-check (0 packets transmitted;
     * executes strictly on `Dispatchers.IO`) so Relay -> Direct promotion only triggers when a
     * direct IPv6 / Tailscale / LAN candidate is genuinely routable on the current network.
     */
    private fun probeLocalDirectCandidateReachable(spec: HostSessionSpec, isWifi: Boolean): Boolean {
        if (isWifi && (spec.lanIp.isNotBlank() || spec.ephemeralLanHints.isNotEmpty())) {
            return true
        }
        val localGlobalIpv6Present: Boolean
        val localTailscaleIpv4Present: Boolean
        var foundGlobalV6 = false
        var foundTsV4 = false
        try {
            val ifaces = java.net.NetworkInterface.getNetworkInterfaces()
            while (ifaces != null && ifaces.hasMoreElements()) {
                val nif = ifaces.nextElement()
                if (!nif.isUp || nif.isLoopback) continue
                val addrs = nif.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (addr is java.net.Inet6Address && !addr.isLoopbackAddress && !addr.isLinkLocalAddress) {
                        val hostAddr = addr.hostAddress?.substringBefore('%').orEmpty()
                        if (ConnectionPathClassifier.isGlobalUnicastIpv6(hostAddr)) {
                            foundGlobalV6 = true
                        }
                    } else if (addr is java.net.Inet4Address && !addr.isLoopbackAddress) {
                        val b = addr.address
                        val a = b[0].toInt() and 0xFF
                        val c = b[1].toInt() and 0xFF
                        if (a == 100 && c in 64..127) {
                            foundTsV4 = true
                        }
                    }
                }
            }
        } catch (_: Throwable) {
        }
        localGlobalIpv6Present = foundGlobalV6
        localTailscaleIpv4Present = foundTsV4

        if (localGlobalIpv6Present && spec.globalIpv6s.isNotEmpty()) {
            for (v6 in spec.globalIpv6s) {
                val routable = try {
                    java.net.DatagramSocket().use { sock ->
                        sock.connect(java.net.InetAddress.getByName(v6), spec.port)
                    }
                    true
                } catch (_: Throwable) {
                    false
                }
                if (routable) return true
            }
        }

        if (spec.remoteIp.isNotBlank()) {
            val kind = ConnectionPathClassifier.classify(spec.remoteIp)
            if (kind == ConnectionPathKind.TAILSCALE_DIRECT) {
                val activeVpnPresent = try {
                    val cm = connectivityManager
                    val net = cm?.activeNetwork
                    cm?.getNetworkCapabilities(net)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
                } catch (_: Throwable) {
                    false
                }
                val socketRoutableOverVpn = if (!localTailscaleIpv4Present && activeVpnPresent) {
                    try {
                        java.net.DatagramSocket().use { sock ->
                            sock.connect(java.net.InetAddress.getByName(spec.remoteIp), spec.port)
                        }
                        true
                    } catch (_: Throwable) {
                        false
                    }
                } else {
                    false
                }
                if (RelayDirectUpgradePolicy.isTailscaleCandidateLocallyReachable(
                        localTailscaleIpv4Present = localTailscaleIpv4Present,
                        activeVpnPresent = activeVpnPresent,
                        socketRoutableOverVpn = socketRoutableOverVpn
                    )
                ) {
                    return true
                }
            } else if (kind == ConnectionPathKind.REMOTE_DIRECT) {
                val routable = try {
                    java.net.DatagramSocket().use { sock ->
                        sock.connect(java.net.InetAddress.getByName(spec.remoteIp), spec.port)
                    }
                    true
                } catch (_: Throwable) {
                    false
                }
                if (routable) return true
            }
        }
        return false
    }

    private fun handleNetworkRoamingEvent(
        label: String,
        isNewWifi: Boolean,
        isNewCell: Boolean,
        vpnToggled: Boolean = false,
        sameInterface: Boolean = false
    ) {
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing ||
                !ActiveSessionOwnership.default.isOwner(sessionOwnershipToken)
            ) {
                return@post
            }
            networkOfflineGraceRunnable?.let { mainHandler.removeCallbacks(it) }
            networkOfflineGraceRunnable = null
            lanUpgradeDebounceRunnable?.let { mainHandler.removeCallbacks(it) }
            lanUpgradeDebounceRunnable = null
            directUpgradeDebounceRunnable?.let { mainHandler.removeCallbacks(it) }
            directUpgradeDebounceRunnable = null

            val activeSlot = sessionHub.activeSlot
            val snap = sessionStore.current
            val backgroundSlots = sessionHub.allSlots().filter { it.hostId != activeSlot?.hostId && it.isConnected }
            if (backgroundSlots.isNotEmpty()) {
                lifecycleScope.launch(Dispatchers.IO) {
                    for (bg in backgroundSlots) {
                        val bgPath = ConnectionPathClassifier.classify(bg.connectedAddr)
                        if (bgPath != ConnectionPathKind.USB_WIRED) {
                            bg.effectiveNativeClient()?.rebindNetwork(sameInterface = sameInterface)
                        }
                    }
                }
            }
            if (snap.isConnected && activeSlot != null) {
                val activeId = activeSlot.hostId
                val generation = activeSlot.connectGeneration
                val currentPathKind = ConnectionPathClassifier.classify(activeSlot.connectedAddr)
                val hasLanIpCandidate = activeSlot.spec.lanIp.isNotBlank() ||
                    activeSlot.spec.ephemeralLanHints.isNotEmpty()
                val hasDirectWanCandidate = activeSlot.spec.hasDirectWanCandidate
                when (
                    NetworkRoamingPolicy.decideRoamingAction(
                        currentPathKind = currentPathKind,
                        isNewWifi = isNewWifi,
                        isNewCellular = isNewCell,
                        hasLanIpCandidate = hasLanIpCandidate,
                        hasDirectWanCandidate = hasDirectWanCandidate,
                        vpnToggled = vpnToggled
                    )
                ) {
                    NetworkRoamingAction.KEEP_USB_NO_OP -> return@post
                    NetworkRoamingAction.RECONNECT_IMMEDIATELY -> {
                        cancelRoamingProbe()
                        VelaDiagnosticLog.i("Session", "Roaming $label from $currentPathKind; triggering immediate candidate race")
                        activeSlot.reconnectBackoff.onNetworkAvailable()
                        slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                        sessionStore.onNetworkRoamingReconnect(label, clearError = true)
                        showToast(getString(R.string.session_net_reprobe_format, label), 2000L)
                        initiateConnectForSlot(activeId, isAutoReconnect = true)
                    }
                    NetworkRoamingAction.UPGRADE_TO_LAN_RECONNECT -> {
                        cancelRoamingProbe()
                        VelaDiagnosticLog.i("Session", "Roaming $label from $currentPathKind; scheduling Make-Before-Break LAN direct upgrade")
                        showAmbientBadge(getString(R.string.session_net_lan_return_badge_format, label), 1800L)
                        val upgradeTask = Runnable {
                            lanUpgradeDebounceRunnable = null
                            if (intentionalDisconnect || isDestroyed || isFinishing ||
                                !isActiveSlotGeneration(activeId, generation) ||
                                activeTransportIsWifi != true
                            ) {
                                return@Runnable
                            }
                            activeSlot.reconnectBackoff.onNetworkAvailable()
                            slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                            initiateMakeBeforeBreakRoamingForSlot(
                                hostId = activeId,
                                label = label,
                                fallbackToStandardOnFailure = false
                            )
                        }
                        lanUpgradeDebounceRunnable = upgradeTask
                        mainHandler.postDelayed(upgradeTask, NetworkRoamingPolicy.LAN_UPGRADE_SETTLE_MS)
                    }
                    NetworkRoamingAction.UPGRADE_TO_DIRECT_RECONNECT -> {
                        cancelRoamingProbe()
                        val epochAtEvent = networkEpoch
                        VelaDiagnosticLog.i("Session", "Roaming $label from P2P_RELAY; scheduling direct IPv6/Tailscale route check (epoch=$epochAtEvent)")
                        showAmbientBadge(getString(R.string.session_net_low_latency_check_format, label), 1800L)
                        val directTask = Runnable {
                            directUpgradeDebounceRunnable = null
                            if (intentionalDisconnect || isDestroyed || isFinishing ||
                                !isActiveSlotGeneration(activeId, generation)
                            ) {
                                return@Runnable
                            }
                            val specSnapshot = activeSlot.spec
                            val wifiNow = activeTransportIsWifi == true
                            lifecycleScope.launch(Dispatchers.IO) {
                                val reachable = probeLocalDirectCandidateReachable(specSnapshot, isWifi = wifiNow)
                                withContext(Dispatchers.Main) {
                                    if (intentionalDisconnect || isDestroyed || isFinishing ||
                                        !isActiveSlotGeneration(activeId, generation)
                                    ) {
                                        return@withContext
                                    }
                                    if (reachable) {
                                        activeSlot.lastRelayUpgradeNetworkEpoch = epochAtEvent
                                        activeSlot.lastRelayUpgradeAttemptAtMs = SystemClock.uptimeMillis()
                                        activeSlot.reconnectBackoff.onNetworkAvailable()
                                        slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                                        initiateMakeBeforeBreakRoamingForSlot(
                                            hostId = activeId,
                                            label = label,
                                            fallbackToStandardOnFailure = false
                                        )
                                    } else {
                                        VelaDiagnosticLog.i("Session", "Direct IPv6/Tailscale route unavailable after $label; keeping active relay uninterrupted")
                                    }
                                }
                            }
                        }
                        directUpgradeDebounceRunnable = directTask
                        mainHandler.postDelayed(directTask, NetworkRoamingPolicy.DIRECT_UPGRADE_SETTLE_MS)
                    }
                    NetworkRoamingAction.REBIND_AND_VERIFY_PONG -> {
                        cancelRoamingProbe()
                        showAmbientBadge(getString(R.string.session_net_verify_format, label), 2200L)
                        lifecycleScope.launch(Dispatchers.IO) {
                            val activeClient = activeSlot.effectiveNativeClient()
                            val rebound = activeClient?.rebindNetwork(sameInterface = sameInterface) == true
                            if (rebound) {
                                activeClient?.sendPing(SystemClock.elapsedRealtimeNanos() / 1000L)
                            }
                            val refreshedPath = activeClient?.getCurrentPathLabel()
                            withContext(Dispatchers.Main) {
                                if (intentionalDisconnect || isDestroyed || isFinishing ||
                                    !isActiveSlotGeneration(activeId, generation)
                                ) {
                                    return@withContext
                                }
                                if (!refreshedPath.isNullOrBlank()) {
                                    activeSlot.connectedAddr = refreshedPath
                                    sessionStore.onPathLabelRefreshed(refreshedPath)
                                }
                                if (rebound) {
                                    roamingProbeActive = true
                                    roamingProbeLabel = label
                                    roamingProbeHostId = activeId
                                    roamingProbeGeneration = generation
                                    val probeTask = Runnable {
                                        roamingProbeRunnable = null
                                        if (!roamingProbeActive ||
                                            roamingProbeHostId != activeId ||
                                            roamingProbeGeneration != generation
                                        ) {
                                            return@Runnable
                                        }
                                        roamingProbeActive = false
                                        if (intentionalDisconnect || isDestroyed || isFinishing ||
                                            !isActiveSlotGeneration(activeId, generation)
                                        ) {
                                            return@Runnable
                                        }
                                        VelaDiagnosticLog.w("Session", "Post-roam probe timed out after $label; Make-Before-Break standby dialing $activeId")
                                        activeSlot.reconnectBackoff.onNetworkAvailable()
                                        slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                                        initiateMakeBeforeBreakRoamingForSlot(
                                            hostId = activeId,
                                            label = label,
                                            fallbackToStandardOnFailure = true
                                        )
                                    }
                                    roamingProbeRunnable = probeTask
                                    mainHandler.postDelayed(probeTask, NetworkRoamingPolicy.ROAM_PROBE_TIMEOUT_MS)
                                } else if (activeSlot.hasConnectedOnce) {
                                    activeSlot.reconnectBackoff.onNetworkAvailable()
                                    slotReconnectRunnables.remove(activeId)?.let { mainHandler.removeCallbacks(it) }
                                    initiateMakeBeforeBreakRoamingForSlot(
                                        hostId = activeId,
                                        label = label,
                                        fallbackToStandardOnFailure = true
                                    )
                                }
                            }
                        }
                    }
                }
            } else if (activeSlot != null && (
                activeSlot.hasConnectedOnce ||
                    snap.isHandshaking ||
                    activeSlot.status == HostSlotStatus.CONNECTING ||
                    snap.reconnectExhausted ||
                    snap.isReconnecting ||
                    snap.lastError.isNotEmpty()
                )
            ) {
                activeSlot.reconnectBackoff.onNetworkAvailable()
                slotReconnectRunnables.remove(activeSlot.hostId)?.let { mainHandler.removeCallbacks(it) }
                sessionStore.onNetworkRoamingReconnect(label, clearError = true)
                showToast(getString(R.string.session_net_reprobe_candidates_format, label), 1800L)
                initiateConnectForSlot(activeSlot.hostId, isAutoReconnect = activeSlot.hasConnectedOnce)
            }
        }
    }

    private var thermalStatusListener: Any? = null

    private fun handleThermalStatusChanged(status: Int) {
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return@post
            val snap = sessionStore.current
            if (status >= PowerManager.THERMAL_STATUS_SEVERE) {
                if (!snap.thermalThrottled) {
                    sessionStore.onThermalThrottleChanged(true)
                    applyPreferredWindowRefreshRate(60)
                    if (snap.isConnected) {
                        client.sendRefreshRate(60)
                        client.sendVideoQuality("8bit_420")
                        syncNdkVideoConfig(targetHz = 60, colorMode = "8bit_420")
                    }
                    showToast(getString(R.string.session_thermal_throttle_toast), 2600L)
                }
            } else if (status <= PowerManager.THERMAL_STATUS_LIGHT && snap.thermalThrottled) {
                sessionStore.onThermalThrottleChanged(false)
                val targetHz = effectiveTargetRefreshHz()
                applyPreferredWindowRefreshRate(targetHz)
                if (snap.isConnected) {
                    client.sendRefreshRate(targetHz)
                    client.sendVideoQuality(snap.videoColorMode)
                    syncNdkVideoConfig(targetHz = targetHz, colorMode = snap.videoColorMode)
                }
                showAmbientBadge(getString(R.string.session_thermal_recovered_badge_format, targetHz), 2000L)
            }
        }
    }

    private fun registerThermalStatusListener() {
        if (thermalListenerRegistered || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            powerManager = pm
            thermalStatusListener = ThermalStatusApi29.register(pm, ::handleThermalStatusChanged)
            thermalListenerRegistered = true
        } catch (_: Throwable) {
        }
    }

    private fun unregisterThermalStatusListener() {
        if (!thermalListenerRegistered || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        thermalListenerRegistered = false
        val listener = thermalStatusListener
        thermalStatusListener = null
        try {
            val pm = powerManager
            if (pm != null && listener != null) {
                ThermalStatusApi29.unregister(pm, listener)
            }
        } catch (_: Throwable) {
        }
    }

    @androidx.annotation.RequiresApi(Build.VERSION_CODES.Q)
    private object ThermalStatusApi29 {
        fun register(
            powerManager: PowerManager,
            onStatusChanged: (Int) -> Unit
        ): Any {
            val listener = PowerManager.OnThermalStatusChangedListener { status ->
                onStatusChanged(status)
            }
            powerManager.addThermalStatusListener(listener)
            return listener
        }

        fun unregister(powerManager: PowerManager, listener: Any) {
            (listener as? PowerManager.OnThermalStatusChangedListener)?.let {
                powerManager.removeThermalStatusListener(it)
            }
        }
    }

    private fun releaseMousePointerCapture() {
        capturedPointerUnbufferedArmed = false
        try {
            val root = videoRootContainer ?: return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && root.hasPointerCapture()) {
                root.releasePointerCapture()
            }
        } catch (_: Throwable) {
        }
    }

    private fun applySessionOrientationMode(mode: SessionOrientationMode) {
        val next = when (mode) {
            SessionOrientationMode.AUTO -> ActivityInfo.SCREEN_ORIENTATION_FULL_USER
            SessionOrientationMode.LOCKED -> ActivityInfo.SCREEN_ORIENTATION_LOCKED
            SessionOrientationMode.FORCE_PORTRAIT -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            SessionOrientationMode.FORCE_LANDSCAPE -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        }
        VelaDiagnosticLog.i(
            "Orientation",
            "applySessionOrientationMode mode=$mode requestedOrientation=$next"
        )
        requestedOrientation = next
    }

    private fun applyFixedOrientationEscalation(expectPortrait: Boolean) {
        val next = if (expectPortrait) {
            ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        } else {
            ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
        }
        VelaDiagnosticLog.i(
            "Orientation",
            "Escalating forced orientation expectPortrait=$expectPortrait requestedOrientation=$next"
        )
        requestedOrientation = next
    }

    private fun currentAuthoritativePortrait(): Boolean {
        val cfg = resources.configuration
        val root = videoRootContainer
        return SessionOrientationGeometry.resolveAuthoritativePortrait(
            configWidthDp = cfg.screenWidthDp,
            configHeightDp = cfg.screenHeightDp,
            configOrientation = cfg.orientation,
            rootWidthPx = root?.width ?: 0,
            rootHeightPx = root?.height ?: 0,
            pendingConfigPortrait = orientationLayoutReconciler.pendingConfigPortrait
        )
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyVelaImmersiveFullscreen()
        val root = videoRootContainer
        val rawRootW = root?.width ?: 0
        val rawRootH = root?.height ?: 0
        val dm = resources.displayMetrics
        val portraitNow = SessionOrientationGeometry.resolveConfigPortrait(
            screenWidthDp = newConfig.screenWidthDp,
            screenHeightDp = newConfig.screenHeightDp,
            configOrientation = newConfig.orientation,
            fallbackWidthPx = if (rawRootW > 0 && rawRootH > 0) rawRootW else dm.widthPixels,
            fallbackHeightPx = if (rawRootW > 0 && rawRootH > 0) rawRootH else dm.heightPixels
        )
        val awaitingLayout = orientationLayoutReconciler.onConfigurationChanged(
            portraitNow = portraitNow,
            configWidthDp = newConfig.screenWidthDp,
            configHeightDp = newConfig.screenHeightDp,
            density = dm.density,
            currentRootWidthPx = rawRootW,
            currentRootHeightPx = rawRootH
        )
        val (effectiveW, effectiveH) = currentContainerSize()
        VelaDiagnosticLog.i(
            "Orientation",
            "onConfigurationChanged cfgOrientation=${newConfig.orientation} cfgDp=${newConfig.screenWidthDp}x${newConfig.screenHeightDp} rawRoot=${rawRootW}x${rawRootH} effective=${effectiveW}x${effectiveH} awaitingLayout=$awaitingLayout portrait=$portraitNow"
        )
        val wasPortrait = sessionStore.current.isPortrait
        sessionStore.setPortrait(portraitNow)
        if (portraitNow != wasPortrait &&
            !sessionStore.current.virtualDisplayResolutionMode.isFixedOrCustom &&
            OrientationLayoutReconciler.canSyncHostGeometry(
                isForeground = activityForegroundForDirectAudio,
                hasWindowFocus = hasWindowFocus()
            ) &&
            sessionStore.current.isConnected &&
            sessionStore.current.hasFirstFrame &&
            !isMacLocked &&
            !showRfbUnlockUi &&
            !switchTransitionCoordinator.isActive
        ) {
            armRotationTransition(targetPortrait = portraitNow, awaitingLayout = awaitingLayout)
        }
        val verifyOutcome = orientationChangeVerifier.onConfigurationChanged(portraitNow)
        if (verifyOutcome.kind == OrientationVerifyOutcomeKind.CONFIRMED) {
            clearOrientationVerifyTimers()
            showConfirmedOrientationToast(verifyOutcome.expectedPortrait)
        }
        if (awaitingLayout) {
            root?.requestLayout()
        }
        scheduleGeometryResizeCheck(effectiveW, effectiveH)
    }

    private fun showToast(message: String, durationMs: Long = 2200L) {
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        sessionStore.setToast(message)
        val hide = Runnable { sessionStore.setToast(null) }
        toastHideRunnable = hide
        mainHandler.postDelayed(hide, durationMs)
    }

    private fun currentContainerSize(): Pair<Int, Int> {
        val root = videoRootContainer
        val dm = resources.displayMetrics
        return orientationLayoutReconciler.resolveTargetContainerSize(
            rootWidthPx = root?.width ?: 0,
            rootHeightPx = root?.height ?: 0,
            displayMetricsWidthPx = dm.widthPixels,
            displayMetricsHeightPx = dm.heightPixels,
            density = dm.density
        )
    }

    private fun currentTargetDisplaySpec(): TargetDisplaySpec {
        val (cw, ch) = currentContainerSize()
        val density = resources.displayMetrics.density
        val preset = VelaAppPrefs.loadDisplayZoomPreset(this)
        val snap = sessionStore.current
        val gamepadActive = snap.virtualGamepadVisible || snap.connectedHardwareGamepads.isNotEmpty()
        val effectivePreset = VelaDisplayProfile.resolveEffectivePreset(
            preset = preset,
            containerW = cw,
            containerH = ch,
            density = density,
            gameModeActive = gamepadActive
        )
        val baseSpec = VelaDisplayProfile.computeTargetVirtualDisplayWithOverride(
            containerW = cw,
            containerH = ch,
            density = density,
            preset = effectivePreset,
            resolutionMode = snap.virtualDisplayResolutionMode,
            customResolution = snap.customVirtualDisplayResolution
        )
        return SessionOrientationGeometry.constrainVirtualDisplayForHardwareDecoder(
            spec = baseSpec,
            limits = hardwareHevcDecoderLimits
        )
    }

    private fun applyVirtualDisplayResolutionSelection(
        mode: VirtualDisplayResolutionMode,
        customResolution: CustomVirtualDisplayResolution? = null
    ) {
        if (customResolution != null) {
            val normalized = customResolution.normalized()
            VelaAppPrefs.setCustomVirtualDisplayResolution(this, normalized)
            sessionStore.setCustomVirtualDisplayResolution(normalized)
        }
        VelaAppPrefs.setVirtualDisplayResolutionMode(this, mode)
        sessionStore.setVirtualDisplayResolutionMode(mode)

        val latest = sessionStore.current
        val spec = currentTargetDisplaySpec()
        if (!latest.isConnected) {
            showToast(getString(R.string.toast_virtual_resolution_saved_on_connect), 1600L)
            return
        }
        val isPhysicalDisplay = latest.hostSupportsDisplaySwitch &&
            latest.activeDisplayId.isNotBlank() &&
            latest.activeDisplayId != "virtual"
        if (isPhysicalDisplay) {
            showToast(getString(R.string.toast_virtual_resolution_saved_on_virtual), 1800L)
            return
        }
        val virtSpec = VirtualDisplayOrientationSpec(
            isPortrait = spec.isPortrait,
            pixelWidth = spec.pixelWidth,
            pixelHeight = spec.pixelHeight,
            scale = spec.scale
        )
        val activeId = sessionHub.activeHostId
        val sent = if (activeId != null) {
            sessionHub.syncVirtualOrientationIfNeeded(
                hostId = activeId,
                desiredSpec = virtSpec,
                orientationLocked = false
            )
        } else {
            client.sendOrientation(spec.isPortrait, spec.pixelWidth, spec.pixelHeight, spec.scale)
        }
        val (cw, ch) = currentContainerSize()
        if (cw > 0 && ch > 0) {
            lastSentContainerW = cw
            lastSentContainerH = ch
        }
        if (sent) {
            lastSentDisplayW = spec.pixelWidth
            lastSentDisplayH = spec.pixelHeight
            lastSentPortrait = spec.isPortrait
            VelaDiagnosticLog.i(
                "Orientation",
                "VirtualDisplayResolution SetOrientation mode=${mode.key} ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait}"
            )
        }
        val toastText = if (mode == VirtualDisplayResolutionMode.AUTO) {
            getString(R.string.toast_virtual_resolution_auto, spec.pixelWidth, spec.pixelHeight)
        } else {
            getString(R.string.toast_virtual_resolution_fixed, spec.pixelWidth, spec.pixelHeight, spec.scale * 100)
        }
        showToast(toastText, 1600L)
    }

    private fun isLikelyImeOnlyHeightChange(newW: Int, newH: Int): Boolean {
        val imeActive = sessionStore.current.imeVisible ||
            currentImeBottomPx > 0 ||
            lastRawImeBottomPx > 0 ||
            imeSyncState.isAnimationActive
        return SessionOrientationGeometry.isLikelyImeOnlyHeightChange(
            imeActive = imeActive,
            lastSentContainerW = lastSentContainerW,
            lastSentContainerH = lastSentContainerH,
            newW = newW,
            newH = newH
        )
    }

    private fun scheduleGeometryResizeCheck(newW: Int, newH: Int) {
        val snap = sessionStore.current
        if (!snap.isConnected ||
            snap.orientationLocked ||
            snap.virtualDisplayResolutionMode.isFixedOrCustom ||
            intentionalDisconnect ||
            isDestroyed ||
            isFinishing
        ) {
            return
        }
        if (!OrientationLayoutReconciler.canSyncHostGeometry(
                isForeground = activityForegroundForDirectAudio,
                hasWindowFocus = hasWindowFocus()
            )
        ) {
            return
        }
        if (newW <= 0 || newH <= 0) return
        if (isLikelyImeOnlyHeightChange(newW, newH)) return
        val trigger = orientationLayoutReconciler.shouldTriggerGeometrySync(
            lastSentContainerW = lastSentContainerW,
            lastSentContainerH = lastSentContainerH,
            lastSentPortrait = lastSentPortrait,
            candidateW = newW,
            candidateH = newH
        )
        if (trigger == GeometrySyncTrigger.NONE) {
            pendingResumeGeometrySettle = false
            return
        }

        val initialConnectSettling = OrientationLayoutReconciler.isInitialConnectSettling(
            connectedAtMs = sessionHub.activeSlot?.connectedAtMs ?: 0L,
            nowMs = SystemClock.uptimeMillis()
        )
        val delayMs = OrientationLayoutReconciler.resolveGeometrySyncDebounceMs(
            trigger = trigger,
            orientationDebounceMs = ORIENTATION_SYNC_DEBOUNCE_MS,
            resizeDebounceMs = GEOMETRY_RESIZE_DEBOUNCE_MS,
            resumeSettleActive = pendingResumeGeometrySettle,
            initialConnectSettling = initialConnectSettling
        )
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        val task = Runnable {
            val latest = sessionStore.current
            if (!latest.isConnected || latest.orientationLocked || intentionalDisconnect || isDestroyed || isFinishing) {
                return@Runnable
            }
            if (!OrientationLayoutReconciler.canSyncHostGeometry(
                    isForeground = activityForegroundForDirectAudio,
                    hasWindowFocus = hasWindowFocus()
                )
            ) {
                return@Runnable
            }
            pendingResumeGeometrySettle = false
            val (cw, ch) = currentContainerSize()
            if (cw <= 0 || ch <= 0 || isLikelyImeOnlyHeightChange(cw, ch)) return@Runnable
            val spec = currentTargetDisplaySpec()
            val orientationChanged = spec.isPortrait != lastSentPortrait
            val sizeChanged = spec.pixelWidth != lastSentDisplayW || spec.pixelHeight != lastSentDisplayH
            val activeSlot = sessionHub.activeSlot
            val virtSpec = VirtualDisplayOrientationSpec(
                isPortrait = spec.isPortrait,
                pixelWidth = spec.pixelWidth,
                pixelHeight = spec.pixelHeight,
                scale = spec.scale
            )
            val isPhysicalDisplay = latest.hostSupportsDisplaySwitch && latest.activeDisplayId != "virtual"
            val hostNeedsVirtualSync = !isPhysicalDisplay && activeSlot?.lastSyncedVirtualSpec != virtSpec
            if (!orientationChanged && !sizeChanged && !hostNeedsVirtualSync) {
                lastSentContainerW = cw
                lastSentContainerH = ch
                return@Runnable
            }

            sessionStore.setPortrait(spec.isPortrait)
            // When streaming a physical monitor, never request host display rotation/resize or
            // show a misleading host-orientation toast; Android's viewport scales cleanly instead.
            // Crucially, do NOT update `slot.lastSyncedVirtualSpec` so switching back to `"virtual"`
            // immediately sends the new orientation before creating the virtual display.
            if (isPhysicalDisplay) {
                lastSentContainerW = cw
                lastSentContainerH = ch
                lastSentDisplayW = spec.pixelWidth
                lastSentDisplayH = spec.pixelHeight
                lastSentPortrait = spec.isPortrait
                return@Runnable
            }
            val activeId = sessionHub.activeHostId
            val sent = if (activeId != null) {
                val synced = sessionHub.syncVirtualOrientationIfNeeded(
                    hostId = activeId,
                    desiredSpec = virtSpec,
                    orientationLocked = false
                )
                if (synced) {
                    VelaDiagnosticLog.i(
                        "Orientation",
                        "SetOrientation sent host=$activeId container=${cw}x${ch} ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait}"
                    )
                }
                synced
            } else {
                val ok = client.sendOrientation(spec.isPortrait, spec.pixelWidth, spec.pixelHeight, spec.scale)
                if (ok) {
                    VelaDiagnosticLog.i(
                        "Orientation",
                        "SetOrientation sent fallback container=${cw}x${ch} ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait}"
                    )
                }
                ok
            }
            if (!sent) {
                return@Runnable
            }
            lastSentContainerW = cw
            lastSentContainerH = ch
            lastSentDisplayW = spec.pixelWidth
            lastSentDisplayH = spec.pixelHeight
            lastSentPortrait = spec.isPortrait
            if (orientationChanged) {
                if (!orientationLayoutReconciler.shouldSuppressDuplicateOrientationToast(
                        isPortrait = spec.isPortrait,
                        nowMs = SystemClock.uptimeMillis()
                    )
                ) {
                    showToast(if (spec.isPortrait) getString(R.string.session_switched_portrait) else getString(R.string.session_switched_landscape))
                }
            } else {
                showToast(getString(R.string.session_adapted_new_size))
            }
        }
        geometryResizeDebounce = task
        mainHandler.postDelayed(task, delayMs)
    }

    private fun openWindowsOverview() {
        client.requestWindows()
        requestBudgetedWindowThumbnails()
        sessionStore.setShowWindowsSheet(true)
    }

    private fun updateRemoteVideoSize(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        if (width == remoteVideoWidth && height == remoteVideoHeight) return
        remoteVideoWidth = width
        remoteVideoHeight = height
        relayoutVideoViews()
    }

    private fun relayoutVideoViews() {
        val root = videoRootContainer ?: return
        val cw = root.width
        val ch = root.height
        if (cw <= 0 || ch <= 0) return
        val rect = VideoViewportRect.computeFitRect(cw, ch, remoteVideoWidth, remoteVideoHeight)
        currentViewportRect = rect
        if (root.isInLayout) {
            if (!pendingViewportRelayout) {
                pendingViewportRelayout = true
                root.post {
                    pendingViewportRelayout = false
                    if (!isDestroyed && !isFinishing) {
                        val latest = currentViewportRect
                        if (latest.isValid) {
                            applyViewportLayout(videoSurfaceView, latest)
                            applyViewportLayout(videoStillOverlay, latest)
                            applyViewportLayout(videoCursorOverlay, latest)
                        }
                        updateImeViewportShift(animate = false)
                    }
                }
            }
            return
        }
        applyViewportLayout(videoSurfaceView, rect)
        applyViewportLayout(videoStillOverlay, rect)
        applyViewportLayout(videoCursorOverlay, rect)
    }

    private fun effectiveTargetRefreshHz(): Int {
        val snap = sessionStore.current
        val base = VelaAppPrefs.resolveTargetRefreshHz(snap.preferredRefreshHz, hardwareCapabilities.maxRefreshHz)
        return if (snap.thermalThrottled) minOf(base, 60) else base
    }

    private fun syncUnlockedStillOverlayCapability(hostId: String, targetClient: VelaNativeClient) {
        if (hostSupportsMediaCapsV2[hostId] != true) return
        val allowUnlockedStill = !videoDecodeRoute.ndkActive
        targetClient.sendMediaCapabilitiesV2(
            supportsUnlockedStillOverlay = allowUnlockedStill,
            mediaFlags = VelaNativeClient.DEFAULT_MEDIA_FLAGS
        )
    }

    private fun applyWindowColorMode(colorSpec: VideoColorSpaceSpec, colorPrimaries: String?) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val supportsHdr = hardwareCapabilities.supportsHdr10 || hardwareCapabilities.supportsHlg
        val desired = VideoColorSpaceSpec.resolveDesiredWindowColorMode(
            colorSpec = colorSpec,
            colorPrimaries = colorPrimaries,
            supportsWideColorGamut = hardwareCapabilities.supportsWideColorGamut,
            supportsHdr = supportsHdr
        )
        try {
            if (window.colorMode != desired) {
                window.colorMode = desired
                VelaDiagnosticLog.i(
                    "Display",
                    "window.colorMode=$desired hdr=${colorSpec.isHdr} primaries=${colorPrimaries ?: "default"}"
                )
            }
        } catch (_: Throwable) {
        }
    }

    private fun syncNdkVideoConfig(
        targetHz: Int = effectiveTargetRefreshHz(),
        colorMode: String = sessionStore.current.videoColorMode,
        colorPrimaries: String? = sessionStore.current.negotiatedColorPrimaries,
        colorTransfer: String? = sessionStore.current.negotiatedColorTransfer
    ) {
        val baseSpec = VideoColorSpaceSpec.fromProtocol(
            colorPrimaries = colorPrimaries,
            colorTransfer = colorTransfer,
            colorMode = colorMode
        )
        val activeRangeOverride = sessionHub.activeSlot?.hostId?.let { hostNegotiatedColorRange[it] }
        val colorSpec = if (!baseSpec.isHdr && activeRangeOverride != null) {
            when (activeRangeOverride) {
                "full" -> baseSpec.copy(colorRange = VideoColorSpaceSpec.COLOR_RANGE_FULL)
                "limited" -> baseSpec.copy(colorRange = VideoColorSpaceSpec.COLOR_RANGE_LIMITED)
                else -> baseSpec
            }
        } else {
            baseSpec
        }
        applyWindowColorMode(colorSpec, colorPrimaries)
        presenter?.setNegotiatedColorSpace(colorSpec)
        client.setNdkVideoConfig(
            targetFps = targetHz.coerceIn(30, 120),
            colorRange = colorSpec.colorRange,
            colorStandard = colorSpec.colorStandard,
            colorTransfer = colorSpec.colorTransfer
        )
    }

    private fun applyPreferredWindowRefreshRate(targetHz: Int) {
        val clampedHz = targetHz.coerceIn(60, 120)
        try {
            val display = VelaHardwareCapabilities.resolveDisplay(this)
            val modeId = VelaHardwareCapabilities.findPreferredDisplayModeId(display, clampedHz)
            val lp = window.attributes
            var changed = false
            if (modeId != 0 && lp.preferredDisplayModeId != modeId) {
                lp.preferredDisplayModeId = modeId
                changed = true
            }
            if (lp.preferredRefreshRate != clampedHz.toFloat()) {
                lp.preferredRefreshRate = clampedHz.toFloat()
                changed = true
            }
            if (changed) {
                window.attributes = lp
            }
        } catch (_: Throwable) {
        }
        presenter?.setTargetRefreshHz(clampedHz.toFloat())
        applySurfaceFrameRate(videoDecodeRoute.activeSurface, clampedHz.toFloat())
        syncNdkVideoConfig(targetHz = clampedHz)
    }

    private fun attachActiveVideoSurface(
        surface: Surface,
        allowKeyframeRequest: Boolean = helloAckedForCurrentConn,
        fromSurfaceChanged: Boolean = false
    ) {
        if (!surface.isValid) return
        val targetHz = effectiveTargetRefreshHz().toFloat()
        applySurfaceFrameRate(surface, targetHz)
        val activeSlot = sessionHub.activeSlot
        val activeHostId = activeSlot?.hostId
        val activeGeneration = activeSlot?.connectGeneration
        val sameSurface = videoDecodeRoute.activeSurface === surface
        val alreadyAttachedNdk = videoDecodeRoute.isBoundTo(surface, activeHostId, activeGeneration)
        if (fromSurfaceChanged && !NdkSurfaceFallbackGuard.shouldAttemptNdkAttachOnSurfaceChanged(
                ndkActive = alreadyAttachedNdk,
                sameSurface = sameSurface,
                ndkFallbackLatchedForConnection = ndkFallbackLatchedForConnection
            )
        ) {
            if (alreadyAttachedNdk && ndkTelemetryPollJob == null) {
                startNdkTelemetryPolling()
            }
            return
        }
        val canAttachNdk = activeSlot?.canAttachSurface == true && !ndkFallbackLatchedForConnection
        if (awaitingSurfaceResumeFrame &&
            sessionStore.current.isConnected &&
            sessionStore.current.hasFirstFrame &&
            !isMacLocked
        ) {
            if (surfaceResumeCoverBitmap == null) {
                surfaceResumeCoverBitmap = resolveCachedActivePreview()
            }
            if (activeHostId != null && activeGeneration != null && surfaceResumeRetryRunnables.isEmpty()) {
                scheduleSurfaceResumeRetries(activeHostId, activeGeneration)
            }
        }
        if (!alreadyAttachedNdk && canAttachNdk) {
            // Synchronously release any active Kotlin MediaCodec before NDK AMediaCodec claims the Surface.
            presenter?.detachSurface()
        }
        val attachedNdk = videoDecodeRoute.onSurfaceAvailable(
            surface = surface,
            tryAttachNdk = canAttachNdk,
            hostId = activeHostId,
            generation = activeGeneration,
            attachNdk = { sessionHub.attachSurfaceToActive(it) }
        )
        if (attachedNdk) {
            syncNdkVideoConfig()
            syncVideoUltraLowLatencyMode()
            if (activeHostId != null) {
                activeSlot?.effectiveNativeClient()?.let { syncUnlockedStillOverlayCapability(activeHostId, it) }
            }
            if (!alreadyAttachedNdk) {
                presenter?.bindExternalSurfaceForTelemetry(surface)
                startNdkTelemetryPolling()
                mainHandler.post {
                    videoStillOverlay?.visibility = View.GONE
                }
                if (allowKeyframeRequest && helloAckedForCurrentConn) {
                    client.requestKeyframe()
                }
            } else if (ndkTelemetryPollJob == null) {
                startNdkTelemetryPolling()
            }
            return
        }
        stopNdkTelemetryPolling()
        presenter?.attachSurface(surface, requestKeyframe = allowKeyframeRequest && helloAckedForCurrentConn)
    }

    /**
     * Completes surface-route synchronization after `sessionHub.switchToHost` / `closeSlot`
     * ALREADY attached `surface` to the incoming NDK slot BEFORE sending `VideoStreamControl(false)`.
     * Never re-attaches NDK or sends duplicate `RequestKeyframe` bursts for v0.6 hosts.
     */
    private fun finalizeSwitchedActiveVideoSurface(
        surface: Surface,
        alreadyAttachedNdk: Boolean,
        allowKotlinKeyframeRequest: Boolean
    ) {
        if (!surface.isValid) return
        applySurfaceFrameRate(surface, effectiveTargetRefreshHz().toFloat())
        val activeSlot = sessionHub.activeSlot
        val canAttachNdk = activeSlot?.canAttachSurface == true
        val attachedNdk = videoDecodeRoute.onSurfaceAvailable(
            surface = surface,
            tryAttachNdk = canAttachNdk,
            hostId = activeSlot?.hostId,
            generation = activeSlot?.connectGeneration,
            attachNdk = { alreadyAttachedNdk }
        )
        if (attachedNdk) {
            syncNdkVideoConfig()
            syncVideoUltraLowLatencyMode()
            presenter?.bindExternalSurfaceForTelemetry(surface)
            startNdkTelemetryPolling()
            mainHandler.post {
                videoStillOverlay?.visibility = View.GONE
            }
            return
        }
        stopNdkTelemetryPolling()
        presenter?.attachSurface(surface, requestKeyframe = allowKotlinKeyframeRequest && helloAckedForCurrentConn)
    }

    private fun detachActiveVideoSurface() {
        if (sessionStore.current.isConnected && sessionStore.current.hasFirstFrame && !intentionalDisconnect) {
            awaitingSurfaceResumeFrame = true
        }
        syncPresenterTransitionActive()
        cancelSurfaceResumeRetries()
        stopNdkTelemetryPolling()
        if (videoDecodeRoute.onSurfaceDestroyed()) {
            sessionHub.detachAllSurfaces()
        }
        presenter?.detachSurface()
    }

    private fun pollCurrentNdkDecodedCount(): Long {
        if (!videoDecodeRoute.ndkActive) return 0L
        val pollClient = sessionHub.activeSlot?.effectiveNativeClient() ?: return 0L
        val stats = LongArray(8)
        return if (pollClient.pollNdkTelemetryInto(stats)) stats[0].coerceAtLeast(0L) else 0L
    }

    private fun startNdkTelemetryPolling(initialLastDecoded: Long = 0L) {
        ndkTelemetryPollJob?.cancel()
        val pollSlot = sessionHub.activeSlot ?: return
        val pollHostId = pollSlot.hostId
        val connection = pollSlot.connection
        val pollGeneration = connection.generation
        val pollClient = pollSlot.effectiveNativeClient() ?: return
        ndkTelemetryPollJob = lifecycleScope.launch(Dispatchers.Default) {
            // Single reused 8-element scratch array: ZERO per-tick JNI LongArray heap allocations
            // while preserving index [7] = gopStartNs for exact switch-transition verification.
            val stats = LongArray(8)
            var lastDecoded = initialLastDecoded.coerceAtLeast(0L)
            var pathRefreshTick = 0
            var lastPublishedCursorRttMs = -1
            while (
                isActive &&
                videoDecodeRoute.ndkActive &&
                isActiveSlotGeneration(pollHostId, pollGeneration) &&
                (sessionStore.current.isConnected || sessionStore.current.isHandshaking) &&
                !intentionalDisconnect
            ) {
                val tokenSnapshot = switchTransitionCoordinator.currentToken
                val polled = pollClient.pollNdkTelemetryInto(stats)
                if (polled) {
                    ndkTelemetryActive.set(true)
                    val snap = sessionStore.current
                    if (snap.isConnected) {
                        val liveRttMs = pollClient.getTransportRttMs()
                        if (liveRttMs > 0) {
                            pollSlot.rttMs = liveRttMs.toFloat()
                            sessionStore.onTransportRttSample(liveRttMs.toFloat(), SystemClock.uptimeMillis())
                            if (liveRttMs != lastPublishedCursorRttMs) {
                                lastPublishedCursorRttMs = liveRttMs
                                val rttLong = liveRttMs.toLong()
                                mainHandler.post {
                                    if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                                        isActiveSlotGeneration(pollHostId, pollGeneration)
                                    ) {
                                        videoCursorOverlay?.updateTransportRttMs(rttLong)
                                    }
                                }
                            }
                        }
                    }
                    val totalDecoded = stats[0]
                    val gopStartNs = ndkRenderedGopStartNs(stats, lastDecoded)
                    if (gopStartNs != null && snap.isConnected) {
                        val w = if (stats[4] > 0L) stats[4].toInt() else remoteVideoWidth
                        val h = if (stats[5] > 0L) stats[5].toInt() else remoteVideoHeight
                        val sizeChanged = w > 0 && h > 0 && (w != remoteVideoWidth || h != remoteVideoHeight)
                        val needsMainFrameSync =
                            !snap.hasFirstFrame ||
                                snap.waitingForFrameRecovery ||
                                awaitingSurfaceResumeFrame ||
                                switchTransitionCoordinator.isBlockingInput ||
                                rotationTransitionActive ||
                                sizeChanged
                        if (needsMainFrameSync) {
                            val stillCurrent = withContext(Dispatchers.Main) {
                                onActiveHostFrameRendered(pollHostId, pollGeneration, w, h, gopStartNs, tokenSnapshot)
                                tokenSnapshot == switchTransitionCoordinator.currentToken
                            }
                            // A poll racing an arm/retry must not consume the new token's only IDR.
                            if (!stillCurrent) continue
                        }
                        presenter?.onExternalVideoFrameMeta(
                            guard = connection.stillFrameGuard,
                            gopId = stats[1].toInt(),
                            frameId = stats[2].toInt(),
                            width = w,
                            height = h,
                            renderedFramesDelta = (totalDecoded - lastDecoded).coerceAtLeast(0L).toInt()
                        )
                        lastDecoded = totalDecoded
                    }
                    pathRefreshTick += 1
                    if (pathRefreshTick % 8 == 0 && sessionStore.current.isConnected) {
                        val livePath = pollClient.getCurrentPathLabel()
                        if (!livePath.isNullOrBlank() && isActiveSlotGeneration(pollHostId, pollGeneration)) {
                            sessionStore.onPathLabelRefreshed(livePath)
                        }
                    }
                    delay(250L)
                } else {
                    // Older libvela_ffi without nativeGetNdkTelemetry: exit poll loop (callbacks still work if present).
                    break
                }
            }
        }
    }

    private fun stopNdkTelemetryPolling() {
        ndkTelemetryActive.set(false)
        ndkTelemetryPollJob?.cancel()
        ndkTelemetryPollJob = null
    }

    private fun startTelemetryPingLoopIfNeeded() {
        stopTelemetryPingLoop()
        if (!sessionStore.current.isConnected || intentionalDisconnect) {
            return
        }
        val startedAtMs = SystemClock.uptimeMillis()
        livenessWarnShown = false
        telemetryPingJob = lifecycleScope.launch(Dispatchers.IO) {
            var lastMediaTelemetrySentAtMs = 0L
            while (isActive && sessionStore.current.isConnected && !intentionalDisconnect) {
                val nowUs = SystemClock.elapsedRealtimeNanos() / 1000L
                val nowMs = SystemClock.uptimeMillis()
                client.sendPing(nowUs)
                val activeSlot = sessionHub.activeSlot
                val activeClient = activeSlot?.effectiveNativeClient()
                val directAudioBytes = activeClient?.takeInboundAudioBytes() ?: 0L
                if (directAudioBytes > 0L && activeSlot != null) {
                    activeSlot.recordInboundTraffic(activeSlot.connectGeneration, nowMs)
                }
                if (activeSlot != null &&
                    activeSlot.protocolExtensionVersion >= VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V3 &&
                    nowMs - lastMediaTelemetrySentAtMs >= CLIENT_MEDIA_TELEMETRY_INTERVAL_MS
                ) {
                    val mediaSnap = activeClient?.getMediaTelemetrySnapshot()
                    if (mediaSnap != null && mediaSnap.size >= VelaNativeClient.MEDIA_TELEMETRY_SNAPSHOT_LEN) {
                        activeClient.sendClientMediaTelemetry(mediaSnap)
                        lastMediaTelemetrySentAtMs = nowMs
                    }
                }
                val isForeground = lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
                val lastAliveMs = maxOf(
                    activeSlot?.lastPongAtMs ?: 0L,
                    activeSlot?.lastInboundTrafficAtMs ?: 0L,
                    startedAtMs
                )
                when (
                    ConnectionLivenessWatchdog.evaluate(
                        nowMs = nowMs,
                        lastAliveAtMs = lastAliveMs,
                        isConnected = sessionStore.current.isConnected,
                        isForeground = isForeground,
                        rttMs = activeSlot?.rttMs ?: 0f
                    )
                ) {
                    LivenessCheckResult.HEALTHY -> {
                        livenessWarnShown = false
                    }
                    LivenessCheckResult.WARN_PROBING -> {
                        if (!livenessWarnShown) {
                            livenessWarnShown = true
                            withContext(Dispatchers.Main) {
                                if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                                    sessionStore.current.isConnected
                                ) {
                                    showToast(getString(R.string.session_net_jitter_check), 2600L)
                                }
                            }
                        }
                    }
                    LivenessCheckResult.DEAD_RECONNECT -> {
                        val deadHostId = activeSlot?.hostId
                        val deadGen = activeSlot?.connectGeneration ?: 0
                        if (deadHostId != null) {
                            withContext(Dispatchers.Main) {
                                if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                                    isActiveSlotGeneration(deadHostId, deadGen) &&
                                    sessionStore.current.isConnected
                                ) {
                                    VelaDiagnosticLog.w("Session", "Heartbeat Pong timed out (${nowMs - lastAliveMs}ms); auto-reconnecting $deadHostId")
                                    livenessWarnShown = false
                                    cancelRoamingProbe()
                                    activeSlot.reconnectBackoff.onNetworkAvailable()
                                    slotReconnectRunnables.remove(deadHostId)?.let { mainHandler.removeCallbacks(it) }
                                    sessionStore.onNetworkRoamingReconnect(getString(R.string.session_net_lost_label), clearError = false)
                                    showToast(getString(R.string.session_net_lost_reconnecting), 2200L)
                                    initiateConnectForSlot(deadHostId, isAutoReconnect = true)
                                }
                            }
                            break
                        }
                    }
                }
                val hudEnabled = sessionStore.current.telemetryHudEnabled
                val liveTransportRttMs = client.getTransportRttMs()
                if (liveTransportRttMs > 0 && activeSlot != null) {
                    activeSlot.rttMs = liveTransportRttMs.toFloat()
                    sessionStore.onTransportRttSample(liveTransportRttMs.toFloat(), nowMs)
                    if (!ndkTelemetryActive.get()) {
                        val rttLong = liveTransportRttMs.toLong()
                        val slotHostId = activeSlot.hostId
                        val slotGen = activeSlot.connectGeneration
                        mainHandler.post {
                            if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                                isActiveSlotGeneration(slotHostId, slotGen)
                            ) {
                                videoCursorOverlay?.updateTransportRttMs(rttLong)
                            }
                        }
                    }
                }
                if (hudEnabled) {
                    val livePath = client.getCurrentPathLabel()
                    if (!livePath.isNullOrBlank()) {
                        sessionStore.onPathLabelRefreshed(livePath)
                    }
                }
                // Bounded steady-state P2P_RELAY >= 150ms -> direct IPv6/Tailscale upgrade guarded
                // by RelayDirectUpgradePolicy (strictly <=1 promotion per networkEpoch, >=10s cooldown,
                // >=1.5s user idle, foreground, unlocked, and locally routable direct candidate verified).
                if (activeSlot != null) {
                    val currentPathKind = ConnectionPathClassifier.classify(activeSlot.connectedAddr)
                    val measuredRttMs = maxOf(activeSlot.rttMs, liveTransportRttMs.toFloat())
                    val epochNow = networkEpoch
                    val lastInputMs = lastRemoteInputAtMs
                    val sinceLastInputMs = if (lastInputMs > 0L) (nowMs - lastInputMs).coerceAtLeast(0L) else Long.MAX_VALUE
                    val preEligible = activeSlot.spec.hasDirectWanCandidate &&
                        RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                            currentPathKind = currentPathKind,
                            measuredRttMs = measuredRttMs,
                            hasLocallyReachableDirectCandidate = true,
                            isConnected = sessionStore.current.isConnected,
                            isForeground = isForeground,
                            isRemoteLocked = isMacLocked,
                            nowMs = nowMs,
                            connectedAtMs = activeSlot.connectedAtMs,
                            lastUpgradeAttemptAtMs = activeSlot.lastRelayUpgradeAttemptAtMs,
                            currentNetworkEpoch = epochNow,
                            lastAttemptedNetworkEpoch = activeSlot.lastRelayUpgradeNetworkEpoch,
                            sinceLastLocalInputMs = sinceLastInputMs
                        )
                    if (preEligible) {
                        val reachable = probeLocalDirectCandidateReachable(
                            spec = activeSlot.spec,
                            isWifi = activeTransportIsWifi == true
                        )
                        val shouldPromote = RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                            currentPathKind = currentPathKind,
                            measuredRttMs = measuredRttMs,
                            hasLocallyReachableDirectCandidate = reachable,
                            isConnected = sessionStore.current.isConnected,
                            isForeground = isForeground,
                            isRemoteLocked = isMacLocked,
                            nowMs = nowMs,
                            connectedAtMs = activeSlot.connectedAtMs,
                            lastUpgradeAttemptAtMs = activeSlot.lastRelayUpgradeAttemptAtMs,
                            currentNetworkEpoch = epochNow,
                            lastAttemptedNetworkEpoch = activeSlot.lastRelayUpgradeNetworkEpoch,
                            sinceLastLocalInputMs = sinceLastInputMs
                        )
                        if (shouldPromote) {
                            val upgradeHostId = activeSlot.hostId
                            val upgradeGen = activeSlot.connectGeneration
                            activeSlot.lastRelayUpgradeNetworkEpoch = epochNow
                            activeSlot.lastRelayUpgradeAttemptAtMs = nowMs
                            withContext(Dispatchers.Main) {
                                if (!intentionalDisconnect && !isDestroyed && !isFinishing &&
                                    isActiveSlotGeneration(upgradeHostId, upgradeGen) &&
                                    sessionStore.current.isConnected
                                ) {
                                    VelaDiagnosticLog.i(
                                        "Session",
                                        "Steady-state P2P_RELAY promotion rtt=${measuredRttMs.toInt()}ms epoch=$epochNow host=$upgradeHostId"
                                    )
                                    cancelRoamingProbe()
                                    activeSlot.reconnectBackoff.onNetworkAvailable()
                                    slotReconnectRunnables.remove(upgradeHostId)?.let { mainHandler.removeCallbacks(it) }
                                    sessionStore.onNetworkRoamingReconnect(getString(R.string.session_net_low_latency_found_label), clearError = true)
                                    showToast(getString(R.string.session_net_low_latency_smooth_switch), 2000L)
                                    initiateConnectForSlot(upgradeHostId, isAutoReconnect = true)
                                }
                            }
                            break
                        } else {
                            // Rate-limit failed local routing probes to UPGRADE_COOLDOWN_MS without
                            // burning the epoch token in case an IPv6 RA / Tailscale route arrives later.
                            activeSlot.lastRelayUpgradeAttemptAtMs = nowMs
                        }
                    }
                }
                delay(if (hudEnabled) 1_000L else ACTIVE_HEARTBEAT_PING_INTERVAL_MS)
            }
        }
    }

    private fun stopTelemetryPingLoop() {
        telemetryPingJob?.cancel()
        telemetryPingJob = null
    }

    private fun sendCurrentClientCapabilities(targetClient: VelaNativeClient = client) {
        val snap = sessionStore.current
        val spec = currentTargetDisplaySpec()
        val formFactorStr = when (spec.formFactor) {
            DeviceFormFactor.TABLET -> "tablet"
            DeviceFormFactor.FOLDABLE -> "foldable"
            DeviceFormFactor.PHONE -> "phone"
        }
        targetClient.sendClientCapabilities(
            maxRefreshHz = effectiveTargetRefreshHz(),
            formFactor = formFactorStr,
            displayPlacement = snap.displayPlacement,
            supportsHevc10Bit = hardwareCapabilities.supportsHevc10Bit,
            supportsHevc444 = hardwareCapabilities.supportsHevc444,
            supportsClientCursor = snap.clientCursorEnabled,
            supportsStylus = hardwareCapabilities.supportsStylus,
            supportsClientMic = true,
            colorPrimaries = hardwareCapabilities.preferredColorPrimaries,
            colorTransfer = hardwareCapabilities.preferredColorTransfer
        )
    }

    private fun toggleClientMic(enabled: Boolean) {
        if (!enabled) {
            stopClientMicCapture(notifyHost = sessionStore.current.isConnected)
            showToast(getString(R.string.session_mic_stopped_toast), 1500L)
            return
        }
        if (!sessionStore.current.isConnected) {
            sessionStore.setMicStreamingEnabled(false)
            showToast(getString(R.string.session_not_connected_toast), 1600L)
            return
        }
        val hasAudioPermission = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (!hasAudioPermission) {
            pendingMicPermissionStart = true
            recordAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        startClientMicCaptureInternal()
    }

    private fun startClientMicCaptureInternal(showStandaloneBadge: Boolean = true) {
        val activeSlot = sessionHub.activeSlot
        val boundClient = activeSlot?.effectiveNativeClient()
        if (activeSlot == null ||
            boundClient == null ||
            !activeSlot.isConnected ||
            !sessionStore.current.isConnected ||
            intentionalDisconnect ||
            isDestroyed ||
            isFinishing
        ) {
            sessionStore.setMicStreamingEnabled(false)
            return
        }
        stopClientMicCapture(notifyHost = false)
        val boundHostId = activeSlot.hostId
        val token = micCallbackFence.begin(boundHostId, boundClient)
        val capture = VelaMicCapture(
            onEncodedPacket = { seq, ptsUs, sampleRate, channels, opusPayload ->
                if (!micCallbackFence.isCurrent(token) ||
                    intentionalDisconnect ||
                    !sessionHub.isActive(boundHostId) ||
                    sessionHub.getSlot(boundHostId)?.isConnected != true
                ) {
                    false
                } else {
                    boundClient.sendClientAudio(seq, ptsUs, sampleRate, channels, opusPayload)
                }
            },
            onStateChanged = { active, errorMessage ->
                mainHandler.post {
                    if (isDestroyed || isFinishing) return@post
                    micCallbackFence.handleStateChanged(
                        token = token,
                        active = active,
                        errorMessage = errorMessage,
                        isHostActive = { hostId -> sessionHub.isActive(hostId) },
                        isHostConnected = { hostId -> sessionHub.getSlot(hostId)?.isConnected == true },
                        onUpdateUiMicEnabled = { enabled -> sessionStore.setMicStreamingEnabled(enabled) },
                        onSendMicControl = { targetClient, enabled -> targetClient.sendAudioMicControl(enabled) },
                        onShowActiveBadge = {
                            if (showStandaloneBadge) {
                                showAmbientBadge(getString(R.string.overlay_cd_mic_active), 2000L)
                            }
                        },
                        onShowErrorToast = { msg -> showToast(msg, 2400L) }
                    )
                }
            }
        )
        micCapture = capture
        capture.start()
    }

    private fun stopClientMicCapture(notifyHost: Boolean) {
        val previousToken = micCallbackFence.invalidate()
        val hadMic = previousToken != null || micCapture != null || sessionStore.current.micStreamingEnabled
        val captureToStop = micCapture
        micCapture = null
        sessionStore.setMicStreamingEnabled(false)
        captureToStop?.stop()
        if (notifyHost && hadMic) {
            val targetClient = previousToken?.client ?: client
            targetClient.sendAudioMicControl(false)
        }
    }

    private fun syncActiveRemoteDisplayGeometry(slot: HostSessionSlot<Surface>?) {
        val geom = slot?.remoteDisplayGeometry
        if (geom != null && geom.hasGeometry) {
            remotePhysicalWidth = geom.physicalWidth
            remotePhysicalHeight = geom.physicalHeight
            remoteDpiPercent = geom.dpiPercent
            remoteLogicalWidth = geom.logicalWidth
            remoteLogicalHeight = geom.logicalHeight
        } else {
            remotePhysicalWidth = 0
            remotePhysicalHeight = 0
            remoteDpiPercent = 100
            remoteLogicalWidth = 0f
            remoteLogicalHeight = 0f
        }
    }

    private fun applyRelativeMouseForced(enabled: Boolean, showFeedback: Boolean = true) {
        if (enabled && sessionStore.current.directTouchMode) {
            sessionStore.toggleDirectTouchMode()
        }
        sessionStore.setRelativeMouseForced(enabled)
        videoCursorOverlay?.setRelativeMouseForced(enabled)
        if (showFeedback) {
            showToast(
                if (enabled) getString(R.string.session_relative_mouse_on_toast) else getString(R.string.session_relative_mouse_off_toast),
                1500L
            )
        }
    }

    private fun applyViewportLayout(view: View?, rect: VideoViewportRect) {
        val v = view ?: return
        val lp = v.layoutParams as? FrameLayout.LayoutParams
        if (lp == null || lp.width != rect.width || lp.height != rect.height || lp.gravity != Gravity.CENTER) {
            v.layoutParams = FrameLayout.LayoutParams(rect.width, rect.height, Gravity.CENTER)
            v.invalidateOutline()
        }
    }

    private fun installWindowImeObserver() {
        val contentView = findViewById<View>(android.R.id.content) ?: return
        val decorView = window.decorView

        // Attach strictly at `android.R.id.content` (ABOVE ComposeView) and `decorView` so
        // `displayCutoutPadding()` never swallows `WindowInsets.Type.ime()` and we never have
        // duplicate competing listeners fighting over `translationY`.
        ViewCompat.setOnApplyWindowInsetsListener(contentView) { v, insets ->
            val nowMs = SystemClock.uptimeMillis()
            val imeVisible = insets.isVisible(WindowInsetsCompat.Type.ime())
            val rawBottom = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            when (imeSyncState.onApplyWindowInsets(imeVisible, rawBottom, nowMs)) {
                ImeViewportSyncState.ApplyDecision.APPLY_ANIMATE -> {
                    cancelImeAnimWatchdog()
                    applyWindowImeInsets(insets, animate = true)
                }
                ImeViewportSyncState.ApplyDecision.APPLY_IMMEDIATE -> {
                    cancelImeAnimWatchdog()
                    applyWindowImeInsets(insets, animate = false)
                }
                ImeViewportSyncState.ApplyDecision.DEFER_TO_ANIMATION -> {
                    // Guard against OEM IME cancellations (`PHASE_CLIENT_ON_CONTROLS_CHANGED`)
                    // that drop `onEnd`: reconcile against authoritative root insets after timeout.
                    scheduleImeAnimWatchdog()
                }
            }
            ViewCompat.onApplyWindowInsets(v, insets)
        }
        ViewCompat.setWindowInsetsAnimationCallback(
            decorView,
            object : WindowInsetsAnimationCompat.Callback(DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                override fun onPrepare(animation: WindowInsetsAnimationCompat) {
                    if ((animation.typeMask and WindowInsetsCompat.Type.ime()) != 0) {
                        imeSyncState.onAnimationPrepare(
                            token = System.identityHashCode(animation),
                            nowMs = SystemClock.uptimeMillis()
                        )
                        scheduleImeAnimWatchdog()
                    }
                }

                override fun onProgress(
                    insets: WindowInsetsCompat,
                    runningAnimations: MutableList<WindowInsetsAnimationCompat>
                ): WindowInsetsCompat {
                    if (runningAnimations.any { (it.typeMask and WindowInsetsCompat.Type.ime()) != 0 }) {
                        imeSyncState.onAnimationProgress(SystemClock.uptimeMillis())
                        applyWindowImeInsets(insets, animate = false)
                    }
                    return insets
                }

                override fun onEnd(animation: WindowInsetsAnimationCompat) {
                    if ((animation.typeMask and WindowInsetsCompat.Type.ime()) != 0) {
                        val allFinished = imeSyncState.onAnimationEnd(
                            token = System.identityHashCode(animation),
                            nowMs = SystemClock.uptimeMillis()
                        )
                        if (allFinished) {
                            cancelImeAnimWatchdog()
                            applyWindowImeInsets(ViewCompat.getRootWindowInsets(decorView), animate = false)
                            schedulePostImeSettleCheck()
                        }
                    }
                }
            }
        )
        // Visible-frame GlobalLayout fallback is ONLY needed on Android 10 (API 29) where native
        // `WindowInsets.Type.ime()` did not exist. On API 30+, `WindowInsetsCompat.Type.ime()` is
        // authoritative and stale `visibleFrame` must never override a closed IME!
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            val layoutListener = android.view.ViewTreeObserver.OnGlobalLayoutListener {
                applyWindowImeInsets(ViewCompat.getRootWindowInsets(decorView), animate = true)
            }
            imeGlobalLayoutListener = layoutListener
            contentView.viewTreeObserver.addOnGlobalLayoutListener(layoutListener)
        }
    }

    private fun cancelImeAnimWatchdog() {
        imeAnimWatchdogRunnable?.let { mainHandler.removeCallbacks(it) }
        imeAnimWatchdogRunnable = null
    }

    private fun scheduleImeAnimWatchdog() {
        cancelImeAnimWatchdog()
        val task = Runnable {
            imeAnimWatchdogRunnable = null
            if (isDestroyed || isFinishing) return@Runnable
            if (imeSyncState.expireStaleAnimations(SystemClock.uptimeMillis())) {
                android.util.Log.w("VelaIme", "IME animation watchdog expired stale token; reconciling root insets")
                applyWindowImeInsets(ViewCompat.getRootWindowInsets(window.decorView), animate = false)
                schedulePostImeSettleCheck()
            }
        }
        imeAnimWatchdogRunnable = task
        mainHandler.postDelayed(task, ImeViewportSyncState.ANIM_STALE_TIMEOUT_MS + 40L)
    }

    private fun schedulePostImeSettleCheck() {
        imeSettleRunnable?.let { mainHandler.removeCallbacks(it) }
        val decorView = window.decorView
        val task = Runnable {
            imeSettleRunnable = null
            if (isDestroyed || isFinishing) return@Runnable
            val latestInsets = ViewCompat.getRootWindowInsets(decorView)
            applyWindowImeInsets(latestInsets, animate = false)
            if (currentImeBottomPx == 0 && currentViewportShiftY == 0f) {
                syncSurfaceViewGeometryAfterImeReset()
            }
        }
        imeSettleRunnable = task
        // Run both on next frame and after 120ms so late rootWindowInsets updates (e.g. OEM IME
        // hide settling 2–80ms after onEnd) and SurfaceControl position commits converge cleanly.
        decorView.post {
            if (!isDestroyed && !isFinishing) {
                applyWindowImeInsets(ViewCompat.getRootWindowInsets(decorView), animate = false)
            }
        }
        mainHandler.postDelayed(task, 120L)
    }

    /**
     * Forces Android 14–17 `SurfaceView` BLAST `SurfaceControl` and `RemoteCursorOverlayView` to
     * commit a fresh unshifted `(left, top)` geometry transaction after an IME pan returns to `0f`.
     * Calling `requestLayout()` without changing width/height never recreates the `Surface` or
     * resets `MediaCodec`; it only invokes `SurfaceView.updateSurface()` to lock `mScreenRect`.
     */
    private fun syncSurfaceViewGeometryAfterImeReset() {
        val root = videoRootContainer ?: return
        val targets = listOfNotNull(videoSurfaceView, videoStillOverlay, videoCursorOverlay)
        targets.forEach { v ->
            v.animate().cancel()
            if (v.translationY != 0f) {
                v.translationY = 0f
            }
            v.invalidateOutline()
            v.invalidate()
        }
        val flushLayout = Runnable {
            if (isDestroyed || isFinishing) return@Runnable
            videoSurfaceView?.requestLayout()
            videoCursorOverlay?.invalidate()
            videoRootContainer?.requestLayout()
        }
        if (root.isInLayout) {
            root.post(flushLayout)
        } else {
            flushLayout.run()
        }
    }

    /**
     * Zero-hot-path-tax touch-time self-healing guard: when `currentViewportShiftY == 0f` and
     * view translations are already `0f` (the normal steady state), returns in 3 float checks.
     * If any shift lingers after the OS reports IME hidden, snaps immediately back to `0f`.
     */
    private fun selfHealStaleImeShiftIfNeeded() {
        val surfaceTy = videoSurfaceView?.translationY ?: 0f
        val cursorTy = videoCursorOverlay?.translationY ?: 0f
        if (currentViewportShiftY == 0f && surfaceTy == 0f && cursorTy == 0f) return
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val rootInsets = ViewCompat.getRootWindowInsets(window.decorView) ?: return
        val rootImeVisible = rootInsets.isVisible(WindowInsetsCompat.Type.ime())
        val rootImeBottom = rootInsets.getInsets(WindowInsetsCompat.Type.ime()).bottom
        if (
            imeSyncState.shouldSelfHealOnUserInput(
                apiAtLeastR = true,
                rootImeVisible = rootImeVisible,
                rootImeBottomPx = rootImeBottom,
                currentShiftY = currentViewportShiftY,
                surfaceTranslationY = surfaceTy,
                cursorTranslationY = cursorTy,
                nowMs = SystemClock.uptimeMillis()
            )
        ) {
            android.util.Log.w(
                "VelaIme",
                "selfHeal stale shiftY=$currentViewportShiftY surfaceTy=$surfaceTy cursorTy=$cursorTy"
            )
            currentImeBottomPx = 0
            lastRawImeBottomPx = 0
            sessionStore.setImeVisible(false)
            updateImeViewportShift(animate = false)
            syncSurfaceViewGeometryAfterImeReset()
        }
    }

    private fun applyWindowImeInsets(insets: WindowInsetsCompat?, animate: Boolean) {
        val decorView = window.decorView
        val decorH = decorView.height
        val imeReportedVisible = insets?.isVisible(WindowInsetsCompat.Type.ime()) ?: false
        val rawInsetsBottom = insets?.getInsets(WindowInsetsCompat.Type.ime())?.bottom ?: 0
        val rawImeBottom = imeSyncState.resolveRawImeBottomPx(
            apiAtLeastR = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && insets != null,
            imeReportedVisible = imeReportedVisible,
            rawInsetsBottomPx = rawInsetsBottom,
            nowMs = SystemClock.uptimeMillis()
        )
        lastRawImeBottomPx = rawImeBottom
        val navBottom = insets?.getInsetsIgnoringVisibility(WindowInsetsCompat.Type.navigationBars())?.bottom ?: 0
        val allowVisibleFrameFallback = Build.VERSION.SDK_INT < Build.VERSION_CODES.R
        if (allowVisibleFrameFallback) {
            decorView.getWindowVisibleDisplayFrame(imeVisibleFrameRect)
        }

        val root = videoRootContainer
        val rootTop: Int
        val rootH: Int
        if (root != null && root.height > 0) {
            root.getLocationInWindow(imeRootLoc)
            rootTop = imeRootLoc[1]
            rootH = root.height
        } else {
            rootTop = 0
            rootH = decorH
        }

        val overlapPx = VideoViewportRect.computeEffectiveImeOverlapPx(
            decorHeight = decorH,
            rootTopInWindow = rootTop,
            rootHeight = rootH,
            rawImeBottomPx = rawImeBottom,
            visibleFrameBottomPx = if (allowVisibleFrameFallback) imeVisibleFrameRect.bottom else decorH,
            navBarBottomPx = navBottom,
            allowVisibleFrameFallback = allowVisibleFrameFallback
        )
        val rawVisible = rawImeBottom > 0 || overlapPx > 0
        val wasVisible = sessionStore.current.imeVisible
        if (wasVisible != rawVisible) {
            sessionStore.setImeVisible(rawVisible)
            android.util.Log.w(
                "VelaIme",
                "imeVisible=$rawVisible rawIme=$rawImeBottom overlap=$overlapPx focusY=${"%.3f".format(lastFocusYNorm)} cursorY=${"%.3f".format(trackedCursorYNorm)}"
            )
            if (rawVisible) {
                releaseMousePointerCapture()
                if (SystemClock.uptimeMillis() - lastHostTextFocusMs > 2500L) {
                    lastFocusYNorm = trackedCursorYNorm
                }
            } else {
                // Release hidden text-editor focus immediately when keyboard dismisses so
                // system IME state never lingers and touch coordinates reset cleanly.
                imeProxyView?.discardUncommittedComposing()
                imeProxyView?.clearFocus()
                videoRootContainer?.requestFocus()
                applyVelaImmersiveFullscreen()
            }
        }
        val needsResetToZero = overlapPx == 0 && (
            currentViewportShiftY != 0f ||
                (videoSurfaceView?.translationY ?: 0f) != 0f ||
                (videoStillOverlay?.translationY ?: 0f) != 0f ||
                (videoCursorOverlay?.translationY ?: 0f) != 0f
            )
        if (overlapPx != currentImeBottomPx || needsResetToZero) {
            currentImeBottomPx = overlapPx
            updateImeViewportShift(animate = animate && !needsResetToZero)
        }
    }

    private fun updateImeViewportShift(animate: Boolean) {
        val root = videoRootContainer ?: return
        val clearancePx = (72f * resources.displayMetrics.density).toInt()
        val targetShift = VideoViewportRect.computeImeShiftYPx(
            viewport = currentViewportRect,
            containerHeight = root.height,
            imeBottomInsetPx = currentImeBottomPx,
            focusYNorm = lastFocusYNorm,
            clearancePx = clearancePx
        )
        val prevShift = currentViewportShiftY
        if (targetShift != prevShift) {
            android.util.Log.w(
                "VelaIme",
                "imeShift imeBottom=$currentImeBottomPx focusY=${"%.3f".format(lastFocusYNorm)} shiftY=${targetShift.toInt()} containerH=${root.height} animate=$animate"
            )
        }
        currentViewportShiftY = targetShift
        val targetTy = -targetShift
        val targets = listOfNotNull(videoSurfaceView, videoStillOverlay, videoCursorOverlay)
        val hadNonZeroTy = prevShift != 0f || targets.any { it.translationY != 0f }
        imeShiftAnimator?.cancel()
        imeShiftAnimator = null
        if (!animate || targets.isEmpty()) {
            targets.forEach { v ->
                v.animate().cancel()
                v.translationY = targetTy
                v.invalidate()
            }
            root.invalidate()
            if (targetTy == 0f && hadNonZeroTy) {
                syncSurfaceViewGeometryAfterImeReset()
            }
            return
        }
        val startTy = targets.first().translationY
        if (kotlin.math.abs(startTy - targetTy) < 0.5f) {
            targets.forEach { v ->
                v.translationY = targetTy
                v.invalidate()
            }
            root.invalidate()
            if (targetTy == 0f && hadNonZeroTy) {
                syncSurfaceViewGeometryAfterImeReset()
            }
            return
        }
        // Drive translationY on the UI thread via ValueAnimator (not RenderThread ViewPropertyAnimator)
        // so SurfaceView's HWC SurfaceControl and hole-punch stay 100% synchronized across OEM ROMs.
        imeShiftAnimator = android.animation.ValueAnimator.ofFloat(startTy, targetTy).apply {
            duration = 180L
            interpolator = android.view.animation.DecelerateInterpolator()
            addUpdateListener { anim ->
                val y = anim.animatedValue as Float
                targets.forEach { v ->
                    v.translationY = y
                    v.invalidate()
                }
                root.invalidate()
            }
            addListener(object : android.animation.AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: android.animation.Animator) {
                    if (currentViewportShiftY == 0f) {
                        syncSurfaceViewGeometryAfterImeReset()
                    }
                }
            })
            start()
        }
    }

    private fun savePreviewThumbnailAsync(
        src: Bitmap,
        expectedHostId: String,
        expectedDisplayId: String
    ) {
        try {
            val hostId = expectedHostId.trim()
            if (hostId.isEmpty()) return
            val currentActive = sessionHub.activeSlot
            if (currentActive == null ||
                currentActive.hostId != hostId ||
                currentActive.activeDisplayId != expectedDisplayId
            ) {
                return
            }
            val displayId = expectedDisplayId
            val maxSide = 540
            val scale = minOf(1f, maxSide.toFloat() / maxOf(src.width, src.height).coerceAtLeast(1))
            val outW = (src.width * scale).toInt().coerceAtLeast(1)
            val outH = (src.height * scale).toInt().coerceAtLeast(1)
            // Always copy/scale into an owned bitmap before async persistence so caller can
            // recycle [src] immediately without racing or blocking exit teardown.
            val owned = if (scale < 0.99f) {
                Bitmap.createScaledBitmap(src, outW, outH, true)
            } else {
                src.copy(Bitmap.Config.ARGB_8888, false)
            } ?: return
            val inMemCopy = try {
                if (!isDestroyed && !isFinishing) owned.copy(Bitmap.Config.ARGB_8888, false) else null
            } catch (_: Throwable) {
                null
            }
            val appFilesDir = applicationContext.filesDir
            previewPersistExecutor.execute {
                try {
                    val dst = VelaHostStore.previewFileForHost(appFilesDir, hostId)
                    val tmp = File(appFilesDir, "${dst.name}.tmp")
                    FileOutputStream(tmp).use { fos ->
                        owned.compress(Bitmap.CompressFormat.JPEG, 82, fos)
                    }
                    tmp.renameTo(dst)
                } catch (_: Throwable) {
                } finally {
                    try {
                        if (!owned.isRecycled) owned.recycle()
                    } catch (_: Throwable) {
                    }
                }
            }
            if (inMemCopy != null && hostId.isNotBlank() && !isDestroyed && !isFinishing) {
                val byteSize = inMemCopy.allocationByteCount.toLong().coerceAtLeast(1L)
                val img = inMemCopy.asImageBitmap()
                mainHandler.post {
                    val activeNow = sessionHub.activeSlot
                    if (!isDestroyed && !isFinishing &&
                        activeNow != null &&
                        activeNow.hostId == hostId &&
                        activeNow.activeDisplayId == displayId
                    ) {
                        displayPreviewCache.put("host:$hostId", img, byteSize)
                        if (displayId.isNotBlank()) {
                            displayPreviewCache.put("display:$hostId:$displayId", img, byteSize)
                        }
                        previewThumbnails = displayPreviewCache.snapshot()
                    }
                }
            }
        } catch (_: Throwable) {
        }
    }

    /**
     * Pure immutable video leaf composable: NEVER reads `WindowInsets.ime`, `composingPreview`,
     * `liveFps`, `transientToast`, or any overlay state so 120Hz HUD/IME updates cause ZERO
     * recomposition of the native `SurfaceView` container.
     */
    @Composable
    private fun VelaVideoSurfaceSlot(
        factory: (Context) -> FrameLayout,
        modifier: Modifier = Modifier
    ) {
        AndroidView(
            modifier = modifier,
            factory = factory
        )
    }

    @Composable
    private fun SessionRootUi() {
        val videoContainerFactory = remember { { ctx: Context -> buildVideoAndInputContainer(ctx) } }

        // Pure OLED black canvas; displayCutoutPadding protects host menu/top bar from punch-holes
        // while keeping Android system status bar and navigation bar completely hidden.
        // Isolation invariant: SessionRootUi NEVER collects sessionStore.state or reads composingPreview,
        // so VelaVideoSurfaceSlot undergoes ZERO recomposition at 120Hz HUD/telemetry/IME ticks!
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(VelaColors.OledBlack)
                .displayCutoutPadding()
        ) {
            VelaVideoSurfaceSlot(
                factory = videoContainerFactory,
                modifier = Modifier.fillMaxSize()
            )
            SessionOverlayLayer()
            SessionImeOverlaySlot()
        }
    }

    @Composable
    private fun BoxScope.SessionImeOverlaySlot() {
        val uiState by sessionStore.state.collectAsState()
        SessionImeAndVoiceOverlay(
            composingPreview = composingPreview,
            voiceCapsuleText = uiState.voiceCapsuleText,
            imeVisible = uiState.imeVisible,
            onVoiceTextChange = {
                voiceDraftGuard.onUserEditedDraft()
                sessionStore.setVoiceCapsuleText(it)
            },
            onCommitVoiceOnly = { text ->
                when (decideVoiceCapsuleCommit(text, isRemoteCanvasInputAllowed(), withEnter = false)) {
                    VoiceCapsuleCommitAction.NO_OP_EMPTY -> {
                        cancelVoiceDraftSession()
                    }
                    VoiceCapsuleCommitAction.BLOCKED_DISCONNECTED -> {
                        showToast(getString(R.string.session_voice_not_connected), 1600L)
                    }
                    VoiceCapsuleCommitAction.SEND_TEXT,
                    VoiceCapsuleCommitAction.SEND_TEXT_AND_ENTER -> {
                        markRemoteInputActivity()
                        client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                        cancelVoiceDraftSession()
                    }
                }
            },
            onCommitVoiceAndEnter = { text ->
                when (decideVoiceCapsuleCommit(text, isRemoteCanvasInputAllowed(), withEnter = true)) {
                    VoiceCapsuleCommitAction.NO_OP_EMPTY -> {
                        cancelVoiceDraftSession()
                    }
                    VoiceCapsuleCommitAction.BLOCKED_DISCONNECTED -> {
                        showToast(getString(R.string.session_voice_not_connected), 1600L)
                    }
                    VoiceCapsuleCommitAction.SEND_TEXT -> {
                        markRemoteInputActivity()
                        client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                        cancelVoiceDraftSession()
                    }
                    VoiceCapsuleCommitAction.SEND_TEXT_AND_ENTER -> {
                        markRemoteInputActivity()
                        client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                        client.sendKeyTap(36 /* Return */)
                        cancelVoiceDraftSession()
                    }
                }
            },
            onCancelVoice = { cancelVoiceDraftSession() }
        )
    }

    /**
     * Isolated Compose leaf for the opt-in Glass-to-Glass Telemetry HUD:
     * returns BEFORE subscribing to `sessionStore.telemetryState` when hidden so 4-6Hz FPS/RTT
     * updates trigger ZERO recomposition of `SessionOverlayLayer` or any other overlay composable.
     */
    @Composable
    private fun BoxScope.SessionTelemetryHudLeaf(
        visible: Boolean,
        baseUiState: SessionUiState,
        targetRefreshHz: Int,
        topPadding: Dp,
        onRequestKeyframe: () -> Unit,
        onRetryReconnect: () -> Unit
    ) {
        if (!visible) return
        val telemetry by sessionStore.telemetryState.collectAsState()
        SessionTelemetryHudOverlay(
            visible = true,
            uiState = baseUiState.withTelemetry(telemetry),
            targetRefreshHz = targetRefreshHz,
            topPadding = topPadding,
            onRequestKeyframe = onRequestKeyframe,
            onRetryReconnect = onRetryReconnect
        )
    }

    @Composable
    private fun BoxScope.SessionOverlayLayer() {
        val uiState by sessionStore.state.collectAsState()
        val composeView = LocalView.current

        // Zero-black-flash instant switch transition preview over SurfaceView:
        // Keeps the old/target preview visibly marked "正在切换" while strictly blocking remote
        // pointer/click input until a real post-switch decoded frame renders.
        var lastRenderedTransitionPreview by remember { mutableStateOf<ImageBitmap?>(null) }
        if (switchTransitionPreview != null) {
            lastRenderedTransitionPreview = switchTransitionPreview
        }
        val showSwitchOverlay = (switchTransitionBlockingInput || switchTransitionPreview != null) &&
            !uiState.waitingForFrameRecovery &&
            !showRfbUnlockUi
        AnimatedVisibility(
            visible = showSwitchOverlay,
            enter = fadeIn(tween(durationMillis = 0)),
            exit = fadeOut(tween(durationMillis = 90)),
            modifier = Modifier.fillMaxSize()
        ) {
            val previewBmp = lastRenderedTransitionPreview?.takeIf { switchTransitionPreview != null }
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(
                        if (previewBmp != null || switchOverlayShowSpinner) VelaColors.OledBlack else Color.Transparent
                    )
                    .pointerInput(Unit) {
                        // Consume all pointer input while switch transition is active so zero
                        // stray clicks or drags can leak to the outgoing/incoming remote canvas.
                        awaitPointerEventScope {
                            while (true) {
                                val ev = awaitPointerEvent()
                                ev.changes.forEach { it.consume() }
                            }
                        }
                    },
                contentAlignment = Alignment.Center
            ) {
                previewBmp?.let { bmp ->
                    Image(
                        bitmap = bmp,
                        contentDescription = stringResource(R.string.session_cd_switching_preview),
                        contentScale = ContentScale.Fit,
                        alpha = if (switchOverlayShowSpinner) 0.58f else 0.96f,
                        modifier = Modifier.fillMaxSize()
                    )
                    if (switchOverlayShowSpinner) {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .background(Color(0x66000000))
                        )
                    }
                }
                AnimatedVisibility(
                    visible = switchOverlayShowSpinner,
                    enter = fadeIn(tween(durationMillis = 120)),
                    exit = fadeOut(tween(durationMillis = 70))
                ) {
                    Surface(
                        color = VelaColors.GlassPillHigh,
                        shape = RoundedCornerShape(20.dp),
                        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                    ) {
                        Column(
                            modifier = Modifier.padding(horizontal = 20.dp, vertical = 14.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                CircularProgressIndicator(
                                    color = VelaColors.AccentCyan,
                                    strokeWidth = 2.2.dp,
                                    modifier = Modifier.size(16.dp)
                                )
                                Text(
                                    text = stringResource(R.string.session_switching),
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.TextPrimary
                                )
                            }
                            val switchingBase = stringResource(R.string.session_switching)
                            val switchingEllipsis = stringResource(R.string.session_switching_ellipsis)
                            if (switchTransitionLabel.isNotBlank() && switchTransitionLabel != switchingBase && switchTransitionLabel != switchingEllipsis) {
                                Text(
                                    text = switchTransitionLabel,
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Text(
                                text = stringResource(R.string.session_switch_touch_paused),
                                fontSize = 11.sp,
                                color = VelaColors.TextTertiary
                            )
                        }
                    }
                }
            }
        }

        // Non-blocking background-to-foreground continuity cover: hides the newly created black
        // SurfaceView until the first resumed frame renders (input remains immediately responsive).
        var lastResumeCoverPreview by remember { mutableStateOf<ImageBitmap?>(null) }
        if (surfaceResumeCoverBitmap != null) {
            lastResumeCoverPreview = surfaceResumeCoverBitmap
        }
        val showResumeCover = surfaceResumeCoverBitmap != null &&
            !showSwitchOverlay &&
            !rotationTransitionActive &&
            !uiState.waitingForFrameRecovery &&
            !showRfbUnlockUi
        AnimatedVisibility(
            visible = showResumeCover,
            enter = fadeIn(tween(durationMillis = 0)),
            exit = fadeOut(tween(durationMillis = 90)),
            modifier = Modifier.fillMaxSize()
        ) {
            val coverBmp = lastResumeCoverPreview
            if (coverBmp != null) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(VelaColors.OledBlack),
                    contentAlignment = Alignment.Center
                ) {
                    Image(
                        bitmap = coverBmp,
                        contentDescription = null,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier.fillMaxSize()
                    )
                }
            }
        }

        // One-shot smooth screen rotation transition cover: holds the pre-rotation frame until
        // container layout AND (for virtual displays) the first matching-orientation frame render,
        // then reveals cleanly with a 180ms FastOutSlowIn cross-fade + subtle scale-out.
        var lastRotationPreview by remember { mutableStateOf<ImageBitmap?>(null) }
        if (rotationTransitionPreview != null) {
            lastRotationPreview = rotationTransitionPreview
        }
        val showRotationOverlay = rotationTransitionActive &&
            !showSwitchOverlay &&
            !uiState.waitingForFrameRecovery &&
            !showRfbUnlockUi
        AnimatedVisibility(
            visible = showRotationOverlay,
            enter = fadeIn(tween(durationMillis = 0)),
            exit = fadeOut(tween(durationMillis = 180, easing = FastOutSlowInEasing)) +
                scaleOut(
                    targetScale = 1.03f,
                    animationSpec = tween(durationMillis = 180, easing = FastOutSlowInEasing)
                ),
            modifier = Modifier.fillMaxSize()
        ) {
            val rotBmp = lastRotationPreview
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(VelaColors.OledBlack),
                contentAlignment = Alignment.Center
            ) {
                rotBmp?.let { bmp ->
                    Image(
                        bitmap = bmp,
                        contentDescription = null,
                        contentScale = ContentScale.Fit,
                        alpha = if (rotationTransitionShowHint) 0.72f else 0.92f,
                        modifier = Modifier.fillMaxSize()
                    )
                }
                AnimatedVisibility(
                    visible = rotationTransitionShowHint,
                    enter = fadeIn(tween(durationMillis = 120)),
                    exit = fadeOut(tween(durationMillis = 90)),
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(bottom = 84.dp)
                ) {
                    Surface(
                        color = VelaColors.GlassPillHigh,
                        shape = RoundedCornerShape(18.dp),
                        border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.35f))
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            CircularProgressIndicator(
                                color = VelaColors.AccentCyan,
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(14.dp)
                            )
                            Text(
                                text = rotationTransitionLabel.ifBlank { stringResource(R.string.session_adapting_screen) },
                                fontSize = 12.sp,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }
                }
            }
        }

        val activeOverlayLockDecision = resolveActiveOverlayLockDecision(uiState)
        SessionLaunchContinuityOverlay(
            uiState = uiState,
            launchPreviewBitmap = launchPreviewBitmap,
            isMacLocked = isMacLocked,
            macScreenSharingAvailable = macScreenSharingAvailable,
            showRfbUnlockUi = showRfbUnlockUi,
            lockDecisionOverride = activeOverlayLockDecision
        )

        val recoveryLockDecision = activeOverlayLockDecision
        AnimatedVisibility(
            visible = uiState.waitingForFrameRecovery &&
                !showRfbUnlockUi &&
                !recoveryLockDecision.showAccessDeniedCard &&
                recoveryLockDecision.mode != LockScreenMode.MAC_QUIC_UNLOCK &&
                !recoveryLockDecision.showTransitioningPill &&
                !uiState.isSessionHandoffReconnecting &&
                !uiState.reconnectExhausted,
            enter = fadeIn(tween(160)),
            exit = fadeOut(tween(160)),
            modifier = Modifier.fillMaxSize()
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color(0xA6000000)),
                contentAlignment = Alignment.Center
            ) {
                Surface(
                    color = VelaColors.GlassPillHigh,
                    shape = RoundedCornerShape(20.dp),
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    modifier = Modifier
                        .padding(horizontal = 24.dp)
                        .widthIn(max = 360.dp)
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                        modifier = Modifier.padding(horizontal = 22.dp, vertical = 20.dp)
                    ) {
                        CircularProgressIndicator(
                            color = VelaColors.AccentCyan,
                            strokeWidth = 2.5.dp,
                            modifier = Modifier.size(22.dp)
                        )
                        Text(
                            text = stringResource(R.string.session_waiting_frame_title),
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.TextPrimary
                        )
                        Text(
                            text = stringResource(R.string.session_waiting_frame_body_format, uiState.hostName),
                            fontSize = 12.sp,
                            color = VelaColors.TextSecondary,
                            textAlign = TextAlign.Center
                        )
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Surface(
                                color = VelaColors.AccentCyan,
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(14.dp))
                                    .clickable(onClick = { retryWaitingForFrame() })
                            ) {
                                Text(
                                    text = stringResource(R.string.session_retry),
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.OnAccent,
                                    modifier = Modifier.padding(horizontal = 18.dp, vertical = 8.dp)
                                )
                            }
                            Surface(
                                color = VelaColors.OledBlack.copy(alpha = 0.55f),
                                shape = RoundedCornerShape(14.dp),
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(14.dp))
                                    .clickable(onClick = {
                                        markIntentionalDisconnect()
                                        finish()
                                    })
                            ) {
                                Text(
                                    text = stringResource(R.string.session_back),
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    modifier = Modifier.padding(horizontal = 18.dp, vertical = 8.dp)
                                )
                            }
                        }
                    }
                }
            }
        }

        // Atomically synchronize unified SessionInputOwner on any overlay/lock transition so held
        // hardware modifiers, mouse buttons, and pointer capture are released the instant focus leaves canvas.
        LaunchedEffect(
            uiState.isConnected,
            uiState.hasFirstFrame,
            uiState.waitingForFrameRecovery,
            uiState.showMoreSheet,
            uiState.showWindowsSheet,
            uiState.showShortcutEditorSheet,
            uiState.showGestureSettingsSheet,
            uiState.showGamepadSettingsSheet,
            uiState.voiceCapsuleText != null,
            uiState.pendingIncomingFileOffer != null,
            uiState.axInspectSnapshot != null,
            uiState.virtualGamepadVisible,
            uiState.virtualGamepadEditMode,
            showTapQuickSwitcher,
            tvSessionControlVisible,
            showRfbUnlockUi,
            showWindowsPasswordDialog,
            externalOverlayCapturesInput,
            isMacLocked
        ) {
            syncSessionInputOwner()
        }

        LaunchedEffect(isTvMode, uiState.isConnected) {
            if (isTvMode && uiState.isConnected && !hasShownTvFirstConnectHint) {
                hasShownTvFirstConnectHint = true
                showTvFirstConnectHint = true
                kotlinx.coroutines.delay(VelaTvMetrics.FIRST_CONNECT_HINT_DURATION_MS)
                showTvFirstConnectHint = false
            }
        }

        LaunchedEffect(uiState.imeVisible) {
            if (!uiState.imeVisible && imeStickyModifiers != 0) {
                imeStickyModifiers = 0
            }
        }

        // On-screen OLED Liquid Glass Virtual Gamepad Overlay (above video/touchpad, below modal sheets)
        if (uiState.virtualGamepadVisible &&
            !showRfbUnlockUi &&
            !recoveryLockDecision.showWindowsUserModeCard
        ) {
            VirtualGamepadOverlay(
                config = uiState.virtualGamepadConfig,
                isLandscape = !uiState.isPortrait,
                editMode = uiState.virtualGamepadEditMode,
                stickDeadzone = uiState.gamepadStickDeadzone,
                onFrame = { frame -> handleVirtualGamepadFrame(frame) },
                onConfigChange = { updated -> updateVirtualGamepadConfig(updated) },
                onToggleEditMode = { edit -> sessionStore.setVirtualGamepadEditMode(edit) },
                onOpenSettings = {
                    sessionStore.setVirtualGamepadEditMode(false)
                    hardwareGamepadBridge?.resetAllSlots()
                    requestVirtualGamepadReset()
                    sessionStore.clearControlCenterReturnPage()
                    sessionStore.setShowGamepadSettingsSheet(true)
                },
                onCloseOverlay = { setVirtualGamepadVisible(false) },
                modifier = Modifier.fillMaxSize(),
                resetToken = virtualGamepadResetToken,
                slotIndex = uiState.virtualGamepadSlot
            )
        }

        SessionStatusAndNoticesOverlay(
            // Telemetry HUD is rendered by the isolated SessionTelemetryHudLeaf below so high-freq
            // telemetryState emissions never recompose SessionOverlayLayer when the HUD is hidden.
            uiState = uiState.copy(telemetryHudEnabled = false),
            targetRefreshHz = effectiveTargetRefreshHz(),
            isMacLocked = isMacLocked,
            macScreenSharingAvailable = macScreenSharingAvailable,
            showRfbUnlockUi = showRfbUnlockUi,
            hasRfbCandidates = rfbCandidates.isNotEmpty(),
            lockDecisionOverride = activeOverlayLockDecision,
            hostSupportsDesktopStateV2 = activeHostSupportsDesktopStateV2,
            onRetryManualReconnect = { retryManualReconnect() },
            onRequestKeyframe = {
                if (sessionStore.current.isConnected) {
                    client.requestKeyframe()
                    showToast(getString(R.string.session_keyframe_requested), 1400L)
                }
            },
            onReturnToHome = {
                markIntentionalDisconnect()
                val homeIntent = Intent(this@SessionActivity, MainActivity::class.java).apply {
                    addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                    putExtra(MainActivity.EXTRA_OPEN_QR_SCANNER, true)
                }
                startActivity(homeIntent)
                finish()
            },
            onOpenManualRfbUnlock = {
                rfbError = ""
                manualRfbUnlockRequested = true
                showRfbUnlockUi = true
            },
            onConfirmFocusBorrow = { nx, ny ->
                markRemoteInputActivity()
                client.sendConfirmFocusBorrow(nx, ny, "Left")
                sessionStore.setFocusNotice(null)
            },
            onDismissFocusBorrow = { sessionStore.setFocusNotice(null) },
            onCopyAxText = { text ->
                try {
                    val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText("Vela AX", text))
                    showToast(getString(R.string.session_ax_copied), 1400L)
                } catch (_: Throwable) {
                }
            },
            onDismissAxInspect = { sessionStore.dismissAxInspect() },
            onStopClientMic = { toggleClientMic(false) }
        )

        val allowHudLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = uiState.isConnected,
            authRejected = uiState.authRejected,
            reconnectExhausted = uiState.reconnectExhausted
        )
        val hudLockDecision = WindowsLockUnlockPolicy.resolve(
            hostOs = uiState.hostOs,
            locked = isMacLocked && allowHudLockOverlay,
            screenSharingAvailable = macScreenSharingAvailable
        )
        val hudTopInset = resolveSessionTopStatusInsetDp(
            showWindowsUnlockBar = hudLockDecision.showWindowsUnlockBar,
            virtualGamepadVisible = uiState.virtualGamepadVisible
        ).dp
        SessionTelemetryHudLeaf(
            visible = uiState.telemetryHudEnabled && uiState.isConnected && !(showRfbUnlockUi && allowHudLockOverlay),
            baseUiState = uiState,
            targetRefreshHz = effectiveTargetRefreshHz(),
            topPadding = hudTopInset,
            onRequestKeyframe = {
                if (sessionStore.current.isConnected) {
                    client.requestKeyframe()
                    showToast(getString(R.string.session_keyframe_requested), 1400L)
                }
            },
            onRetryReconnect = { retryManualReconnect() }
        )

        SessionOverlayLayerModifierAnchor()

        val incomingFileHostId = uiState.activeHostId
        val fileOfferTopInsetInt = resolveSessionTopStatusInsetDp(
            showWindowsUnlockBar = allowHudLockOverlay && (
                activeOverlayLockDecision.showUnlockBar ||
                    activeOverlayLockDecision.showSecurePromptPill ||
                    activeOverlayLockDecision.showTransitioningPill
                ),
            virtualGamepadVisible = uiState.virtualGamepadVisible
        )
        val hasTopBannerVisible = !uiState.isConnected ||
            uiState.transientToast != null ||
            uiState.fileTransferBanner != null ||
            (uiState.isConnected && uiState.ambientBadgeText != null && !(showRfbUnlockUi && allowHudLockOverlay))
        val fileOfferTopPadding = SessionOverlayStack.resolveTopTransientCardOffsetDp(
            topStatusInsetDp = fileOfferTopInsetInt,
            hasTopBannerVisible = hasTopBannerVisible
        ).dp
        SessionIncomingFileOfferOverlay(
            hostName = uiState.hostName,
            offer = uiState.pendingIncomingFileOffer,
            onReject = { offer -> respondToDisplayedFileOffer(incomingFileHostId, offer, accept = false) },
            onAcceptAndAutoAcceptSession = { offer ->
                respondToDisplayedFileOffer(incomingFileHostId, offer, accept = true, autoAcceptSession = true)
            },
            onAccept = { offer -> respondToDisplayedFileOffer(incomingFileHostId, offer, accept = true) },
            topPadding = fileOfferTopPadding
        )

        val activeHandleAnchor = if (uiState.isPortrait) {
            collapsedHandlePortraitAnchor
        } else {
            collapsedHandleLandscapeAnchor
        }
        var resolvedDockOverflowSlots by remember { mutableStateOf<List<DockActionSlot>?>(null) }
        SessionBottomDockBar(
            uiState = uiState,
            windowsList = windowsList,
            appIcons = appIcons,
            customShortcuts = customShortcuts,
            collapsedHandleAnchor = activeHandleAnchor,
            previewThumbnails = previewThumbnails,
            showTapSwitcher = showTapQuickSwitcher,
            onOpenTapSwitcher = {
                releaseMousePointerCapture()
                handleQuickSwitcherOpened()
                showTapQuickSwitcher = true
            },
            onDismissTapSwitcher = { showTapQuickSwitcher = false },
            onQuickSwitcherOpened = { handleQuickSwitcherOpened() },
            onCollapsedHandleAnchorCommitted = { snapped ->
                val clamped = snapped.clamped()
                if (uiState.isPortrait) {
                    collapsedHandlePortraitAnchor = clamped
                } else {
                    collapsedHandleLandscapeAnchor = clamped
                }
                DockHandleAnchor.save(this@SessionActivity, uiState.isPortrait, clamped)
            },
            onQuickSwitchHost = { targetHostId ->
                showTapQuickSwitcher = false
                switchOrConnectHost(targetHostId)
            },
            onQuickSwitchDisplay = { targetHostId, targetDisplayId ->
                showTapQuickSwitcher = false
                if (targetHostId.isBlank() || sessionHub.isActive(targetHostId)) {
                    selectDisplayTarget(targetDisplayId)
                } else {
                    switchToExistingHost(targetHostId, targetDisplayId = targetDisplayId)
                }
            },
            onToggleDirectTouch = {
                val next = sessionStore.toggleDirectTouchMode()
                if (next && sessionStore.current.relativeMouseForced) {
                    applyRelativeMouseForced(false, showFeedback = false)
                }
                showToast(if (next) getString(R.string.session_mode_direct_toast) else getString(R.string.session_mode_trackpad_toast), 1400L)
            },
            onShowKeyboard = {
                releaseMousePointerCapture()
                // Anchor smart IME pan to the live tracked cursor when the user manually opens
                // the keyboard (unless the host just reported an explicit AX TextInputFocus).
                if (SystemClock.uptimeMillis() - lastHostTextFocusMs > 2500L) {
                    lastFocusYNorm = trackedCursorYNorm
                }
                imeProxyView?.showKeyboard()
                if (currentImeBottomPx > 0) {
                    updateImeViewportShift(animate = true)
                }
            },
            onToggleVoice = {
                releaseMousePointerCapture()
                toggleVoiceInput()
            },
            onOpenWindowsOverview = {
                releaseMousePointerCapture()
                openWindowsOverview()
            },
            onToggleShortcutStrip = { sessionStore.toggleShortcutStrip() },
            onOpenShortcutEditor = {
                releaseMousePointerCapture()
                sessionStore.clearControlCenterReturnPage()
                sessionStore.setShowShortcutEditorSheet(true)
            },
            onOpenMoreSheet = {
                releaseMousePointerCapture()
                hardwareGamepadBridge?.resetAllSlots()
                refreshKeepaliveHealth()
                val cur = sessionStore.current
                if (cur.isConnected && (cur.lastPongAtMs <= 0L || SystemClock.uptimeMillis() - cur.lastPongAtMs > 2_000L)) {
                    lifecycleScope.launch(Dispatchers.IO) {
                        client.sendPing(SystemClock.elapsedRealtimeNanos() / 1000L)
                    }
                }
                sessionStore.setShowMoreSheet(true)
            },
            onCollapseDock = { sessionStore.setDockExpanded(false) },
            onExpandDock = { sessionStore.setDockExpanded(true) },
            onSendKeyTap = { keycode, modifiers ->
                if (!isSwitchTransitionBlockingInput()) {
                    markRemoteInputActivity()
                    client.sendKeyTap(keycode, modifiers)
                }
            },
            onSwitchSpace = { direction ->
                if (!isSwitchTransitionBlockingInput()) {
                    markRemoteInputActivity()
                    inputDispatcher?.flushNow()
                    client.sendSwitchSpace(direction)
                }
            },
            autoImeLocked = uiState.autoImeLocked,
            onToggleAutoImeLock = { toggleAutoImeLock() },
            oneHandedCapsulePreset = uiState.touchpadConfig.preset == GesturePreset.ONE_HANDED_CAPSULE,
            onMissionControlTrigger = {
                dispatchRemoteGestureAction(RemoteDesktopGestureAction.MISSION_CONTROL)
            },
            sessionAutoImePaused = uiState.autoImeLocked,
            onToggleSessionAutoImePaused = { toggleAutoImeLock() },
            onLayoutSpecResolved = { resolvedDockOverflowSlots = it.overflowSlots },
            imeStickyModifiers = imeStickyModifiers,
            onImeStickyModifiersChanged = { imeStickyModifiers = it },
            hideCollapsedHandle = isTvMode
        )

        VelaTvFirstConnectHintPill(
            visible = showTvFirstConnectHint && !tvSessionControlVisible && !uiState.showMoreSheet
        )

        val tvQuickSwitcherCount = remember(
            uiState.activeHostId,
            uiState.hostName,
            uiState.hostOs,
            uiState.isConnected,
            uiState.connectedHosts,
            uiState.hostSupportsDisplaySwitch,
            uiState.hostDisplays,
            uiState.activeDisplayId
        ) {
            buildQuickSwitcherItems(uiState).size
        }
        VelaTvSessionControlOverlay(
            visible = tvSessionControlVisible && !uiState.showMoreSheet && !showTapQuickSwitcher,
            hostName = uiState.hostName,
            canSwitchDisplay = tvQuickSwitcherCount > 1,
            remoteAudioEnabled = uiState.remoteAudioEnabled,
            telemetryHudEnabled = uiState.telemetryHudEnabled,
            onResume = { updateTvSessionControlVisible(false) },
            onOpenDisplaySwitcher = {
                updateTvSessionControlVisible(false)
                releaseMousePointerCapture()
                handleQuickSwitcherOpened()
                showTapQuickSwitcher = true
            },
            onToggleAudio = { toggleRemoteAudioMute() },
            onToggleTelemetryHud = {
                val next = !sessionStore.current.telemetryHudEnabled
                sessionStore.setTelemetryHudEnabled(next)
                VelaAppPrefs.setTelemetryHudEnabled(this@SessionActivity, next)
                startTelemetryPingLoopIfNeeded()
                showToast(if (next) "已开启性能遥测浮层" else "已关闭性能遥测浮层", 1400L)
            },
            onOpenMoreSettings = {
                updateTvSessionControlVisible(false)
                releaseMousePointerCapture()
                hardwareGamepadBridge?.resetAllSlots()
                refreshKeepaliveHealth()
                sessionStore.setShowMoreSheet(true)
            },
            onDisconnect = {
                updateTvSessionControlVisible(false)
                markIntentionalDisconnect()
                finish()
            }
        )

        // In-window Immersive OLED Bottom Sheets (never opens a separate Dialog window,
        // so Android system status bar and navigation bar stay 100% hidden!).
        ImmersiveOledSheet(
            visible = uiState.showMoreSheet,
            maxWidth = 520.dp,
            onDismiss = { sessionStore.setShowMoreSheet(false) }
        ) {
            val moreTelemetry by sessionStore.telemetryState.collectAsState()
            SessionMoreSheetContent(
                uiState = uiState.withTelemetry(moreTelemetry),
                windowsList = windowsList,
                maxPanelRefreshHz = hardwareCapabilities.maxRefreshHz,
                activeSubPage = uiState.controlCenterSubPage,
                onNavigateSubPage = { subPage -> sessionStore.setControlCenterSubPage(subPage) },
                dockOverflowSlots = resolvedDockOverflowSlots,
                onToggleDirectTouch = {
                    val next = sessionStore.toggleDirectTouchMode()
                    if (next && sessionStore.current.relativeMouseForced) {
                        applyRelativeMouseForced(false, showFeedback = false)
                    }
                    showToast(if (next) "直触模式" else "触控板模式", 1400L)
                },
                onOpenShortcutEditor = {
                    releaseMousePointerCapture()
                    sessionStore.openSubSheetFromControlCenter(openShortcutEditor = true)
                },
                onRequestKeyframe = {
                    if (sessionStore.current.isConnected) {
                        client.requestKeyframe()
                        showToast(getString(R.string.session_keyframe_requested), 1400L)
                    }
                },
                onRetryReconnect = {
                    sessionStore.setShowMoreSheet(false)
                    retryManualReconnect()
                },
                onSelectUsbTransportMode = { mode ->
                    VelaAppPrefs.setUsbTransportMode(this@SessionActivity, mode)
                    sessionStore.setUsbTransportMode(mode)
                    val state = sessionStore.current
                    val currentPathKind = ConnectionPathClassifier.classify(state.connectedAddr)
                    if (UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                            newMode = mode,
                            isConnected = state.isConnected,
                            currentPathKind = currentPathKind
                        )
                    ) {
                        sessionStore.setShowMoreSheet(false)
                        showToast(getString(R.string.session_transport_switched_reconnecting_format, mode.shortLabel), 2000L)
                        retryManualReconnect(bypassDebounce = true)
                    } else {
                        showToast(getString(R.string.session_transport_mode_format, mode.shortLabel), 1600L)
                    }
                },
                onOpenQuickSwitcher = {
                    sessionStore.setShowMoreSheet(false)
                    handleQuickSwitcherOpened()
                    showTapQuickSwitcher = true
                },
                onToggleVoice = {
                    sessionStore.setShowMoreSheet(false)
                    releaseMousePointerCapture()
                    toggleVoiceInput()
                },
                onOpenWindowsOverview = {
                    sessionStore.setShowMoreSheet(false)
                    releaseMousePointerCapture()
                    openWindowsOverview()
                },
                onToggleShortcutStrip = {
                    sessionStore.setShowMoreSheet(false)
                    sessionStore.setDockExpanded(true)
                    sessionStore.toggleShortcutStrip()
                },
                onSwitchHost = { targetHostId ->
                    sessionStore.setShowMoreSheet(false)
                    switchOrConnectHost(targetHostId)
                },
                onSelectHostDisplay = { targetHostId, targetDisplayId ->
                    sessionStore.setShowMoreSheet(false)
                    if (sessionHub.isActive(targetHostId)) {
                        selectDisplayTarget(targetDisplayId)
                    } else {
                        switchToExistingHost(targetHostId, targetDisplayId = targetDisplayId)
                    }
                },
                onDisconnectHost = { targetHostId ->
                    disconnectSingleHost(targetHostId)
                },
                onConnectOtherHost = { handleConnectOtherHostAction() },
                onSelectDisplayTarget = { targetId -> selectDisplayTarget(targetId) },
                onToggleRemoteAudio = { toggleRemoteAudioMute() },
                onToggleClientMic = { enabled -> toggleClientMic(enabled) },
                onSelectRefreshHz = { selectedHz ->
                    requestRefreshRateChangeWithConfirmation(selectedHz)
                },
                onSelectDisplayPlacement = { placement ->
                    sessionStore.setDisplayPlacement(placement)
                    VelaAppPrefs.setTabletDisplayPlacement(this@SessionActivity, placement)
                    if (sessionStore.current.isConnected) {
                        client.sendDisplayPlacement(placement)
                    }
                    val label = when (placement) {
                        "right" -> getString(R.string.overlay_adv_placement_right)
                        "left" -> getString(R.string.overlay_adv_placement_left)
                        else -> getString(R.string.overlay_adv_placement_corner)
                    }
                    showToast(getString(R.string.session_placement_toast_format, label), 1400L)
                },
                onSelectVideoColorMode = { mode ->
                    sessionStore.setVideoColorMode(mode)
                    VelaAppPrefs.setVideoColorMode(this@SessionActivity, mode)
                    syncNdkVideoConfig(colorMode = mode)
                    if (sessionStore.current.isConnected) {
                        client.sendVideoQuality(mode)
                    }
                    val label = when (mode) {
                        "10bit_420" -> "10-bit"
                        "444" -> "4:4:4"
                        "8bit_420" -> "8-bit"
                        else -> getString(R.string.overlay_adv_auto)
                    }
                    showToast(getString(R.string.session_color_toast_format, label), 1400L)
                },
                onSelectVirtualDisplayResolutionMode = { mode ->
                    applyVirtualDisplayResolutionSelection(mode)
                },
                onApplyCustomVirtualDisplayResolution = { customRes ->
                    applyVirtualDisplayResolutionSelection(
                        mode = VirtualDisplayResolutionMode.CUSTOM,
                        customResolution = customRes
                    )
                },
                onToggleClientCursor = { enabled ->
                    sessionStore.setClientCursorEnabled(enabled)
                    VelaAppPrefs.setClientCursorEnabled(this@SessionActivity, enabled)
                    videoCursorOverlay?.setCursorEnabled(enabled)
                    if (sessionStore.current.isConnected) {
                        sendCurrentClientCapabilities()
                    }
                    showToast(if (enabled) getString(R.string.session_client_cursor_on) else getString(R.string.session_client_cursor_off), 1400L)
                },
                onToggleRelativeMouseForced = { enabled ->
                    applyRelativeMouseForced(enabled)
                },
                onToggleSwapCtrlCmd = { enabled ->
                    sessionStore.setSwapCtrlAndCmd(enabled)
                    VelaAppPrefs.setSwapCtrlCmdEnabled(this@SessionActivity, enabled)
                    showToast(
                        if (enabled) getString(R.string.session_ctrl_cmd_swap_on) else getString(R.string.session_ctrl_cmd_swap_off),
                        1400L
                    )
                },
                onToggleTelemetryHud = { enabled ->
                    sessionStore.setTelemetryHudEnabled(enabled)
                    VelaAppPrefs.setTelemetryHudEnabled(this@SessionActivity, enabled)
                    startTelemetryPingLoopIfNeeded()
                    if (enabled) {
                        showToast(getString(R.string.session_telemetry_on_toast), 1400L)
                    } else {
                        showToast(getString(R.string.session_telemetry_off_toast), 1400L)
                    }
                },
                onInspectAxCenter = {
                    sessionStore.setShowMoreSheet(false)
                    client.inspectAx(0.5f, lastFocusYNorm.coerceIn(0f, 1f))
                },
                onSendFileToHost = {
                    if (!sessionStore.current.isConnected) {
                        showToast(getString(R.string.session_not_connected_toast), 1500L)
                        return@SessionMoreSheetContent
                    }
                    sessionStore.setShowMoreSheet(false)
                    try {
                        openDocumentLauncher.launch(arrayOf("*/*"))
                    } catch (_: Throwable) {
                        showToast(getString(R.string.session_file_picker_failed), 1800L)
                    }
                },
                onRotateOrientation = {
                    val beforePortrait = currentAuthoritativePortrait()
                    sessionStore.setPortrait(beforePortrait)
                    val nextMode = sessionStore.rotateToOppositeOrientation()
                    val expectPortrait = nextMode == SessionOrientationMode.FORCE_PORTRAIT
                    sessionStore.setShowMoreSheet(false)
                    clearOrientationVerifyTimers()
                    val verifyToken = orientationChangeVerifier.begin(expectPortrait)
                    applySessionOrientationMode(nextMode)
                    val escalateTask = Runnable {
                        orientationEscalateRunnable = null
                        if (isDestroyed || isFinishing) return@Runnable
                        val actualPortrait = currentAuthoritativePortrait()
                        val outcome = orientationChangeVerifier.onEscalationCheck(verifyToken, actualPortrait)
                        when (outcome.kind) {
                            OrientationVerifyOutcomeKind.CONFIRMED -> {
                                clearOrientationVerifyTimers()
                                sessionStore.setPortrait(actualPortrait)
                                showConfirmedOrientationToast(outcome.expectedPortrait)
                                val (cw, ch) = currentContainerSize()
                                scheduleGeometryResizeCheck(cw, ch)
                            }
                            OrientationVerifyOutcomeKind.ESCALATE_FIXED_ORIENTATION -> {
                                applyFixedOrientationEscalation(outcome.expectedPortrait)
                            }
                            OrientationVerifyOutcomeKind.BLOCKED_ROLLBACK,
                            OrientationVerifyOutcomeKind.NONE -> Unit
                        }
                    }
                    orientationEscalateRunnable = escalateTask
                    mainHandler.postDelayed(escalateTask, ORIENTATION_ESCALATE_DELAY_MS)
                    val verifyTask = Runnable {
                        orientationVerifyRunnable = null
                        orientationEscalateRunnable?.let { mainHandler.removeCallbacks(it) }
                        orientationEscalateRunnable = null
                        if (isDestroyed || isFinishing) return@Runnable
                        val actualPortrait = currentAuthoritativePortrait()
                        val outcome = orientationChangeVerifier.onVerifyTimeout(verifyToken, actualPortrait)
                        when (outcome.kind) {
                            OrientationVerifyOutcomeKind.CONFIRMED -> {
                                sessionStore.setPortrait(actualPortrait)
                                showConfirmedOrientationToast(outcome.expectedPortrait)
                                val (cw, ch) = currentContainerSize()
                                scheduleGeometryResizeCheck(cw, ch)
                            }
                            OrientationVerifyOutcomeKind.BLOCKED_ROLLBACK -> {
                                handleOrientationVerifyRollback(outcome.actualPortrait)
                            }
                            OrientationVerifyOutcomeKind.ESCALATE_FIXED_ORIENTATION,
                            OrientationVerifyOutcomeKind.NONE -> Unit
                        }
                    }
                    orientationVerifyRunnable = verifyTask
                    mainHandler.postDelayed(verifyTask, ORIENTATION_VERIFY_DELAY_MS)
                },
                onToggleOrientationLock = {
                    cancelPendingOrientationVerification()
                    val wasManual = sessionStore.current.orientationMode == SessionOrientationMode.FORCE_PORTRAIT ||
                        sessionStore.current.orientationMode == SessionOrientationMode.FORCE_LANDSCAPE
                    val locked = sessionStore.toggleOrientationLocked()
                    sessionStore.setShowMoreSheet(false)
                    applySessionOrientationMode(sessionStore.current.orientationMode)
                    if (!locked) {
                        sessionHub.activeHostId?.let { activeId ->
                            syncVirtualOrientationForSlotIfNeeded(activeId)
                        }
                    }
                    val msg = when {
                        locked -> getString(R.string.session_orient_locked_toast)
                        wasManual -> getString(R.string.session_orient_auto_toast)
                        else -> getString(R.string.session_orient_unlocked_toast)
                    }
                    showToast(msg, 1500L)
                },
                onReturnAllWindows = {
                    val isVirtual = WindowSwitcherDisplayPolicy.isVirtualDisplayActive(
                        activeDisplayId = uiState.activeDisplayId,
                        hostSupportsDisplaySwitch = uiState.hostSupportsDisplaySwitch
                    )
                    sessionStore.setShowMoreSheet(false)
                    requestReturnAllWindowsWithConfirmation(isVirtual)
                },
                onOpenGestureSettings = {
                    hardwareGamepadBridge?.resetAllSlots()
                    sessionStore.openSubSheetFromControlCenter(openGesture = true)
                },
                onOpenGamepadSettings = {
                    hardwareGamepadBridge?.resetAllSlots()
                    sessionStore.openSubSheetFromControlCenter(openGamepad = true)
                },
                onToggleVirtualGamepad = { enabled ->
                    sessionStore.setShowMoreSheet(false)
                    setVirtualGamepadVisible(enabled)
                },
                onFixKeepaliveHealth = {
                    handleFixKeepaliveHealthAction()
                },
                onDisconnect = {
                    sessionStore.setShowMoreSheet(false)
                    val activeId = sessionHub.activeHostId
                    if (activeId != null && sessionHub.slotCount > 1) {
                        disconnectSingleHost(activeId)
                    } else {
                        markIntentionalDisconnect()
                        finish()
                    }
                }
            )
        }

        // Mission Control Visual Window Overview In-Window OLED Sheet
        ImmersiveOledSheet(
            visible = uiState.showWindowsSheet,
            maxWidth = 780.dp,
            onDismiss = { sessionStore.setShowWindowsSheet(false) }
        ) {
            val isVirtualDisplay = WindowSwitcherDisplayPolicy.isVirtualDisplayActive(
                activeDisplayId = uiState.activeDisplayId,
                hostSupportsDisplaySwitch = uiState.hostSupportsDisplaySwitch
            )
            VelaAppSwitcherSheetContent(
                windowsList = windowsList,
                appIcons = appIcons,
                windowThumbnails = windowThumbnails,
                activeAppBundleId = uiState.activeAppBundleId,
                isVirtualDisplay = isVirtualDisplay,
                onRefresh = {
                    client.requestWindows()
                    requestBudgetedWindowThumbnails()
                },
                onReturnAll = {
                    VelaHaptics.gestureEnd(composeView)
                    sessionStore.setShowWindowsSheet(false)
                    requestReturnAllWindowsWithConfirmation(isVirtualDisplay)
                },
                onFocusWindow = { windowId ->
                    VelaHaptics.tick(composeView)
                    client.focusWindow(windowId)
                    sessionStore.setShowWindowsSheet(false)
                },
                onReturnWindow = { windowId ->
                    VelaHaptics.gestureEnd(composeView)
                    client.returnWindow(windowId)
                    mainHandler.postDelayed({ client.requestWindows() }, 350L)
                },
                onPullWindow = { windowId ->
                    VelaHaptics.gestureEnd(composeView)
                    client.pullWindow(windowId)
                    sessionStore.setShowWindowsSheet(false)
                    mainHandler.postDelayed({ client.requestWindows() }, 350L)
                }
            )
        }

        // Custom Shortcut Editor In-Window OLED Sheet (zero system bar flash)
        ImmersiveOledSheet(
            visible = uiState.showShortcutEditorSheet,
            maxWidth = 520.dp,
            onDismiss = { sessionStore.dismissSubSheetWithControlCenterReturn(dismissShortcutEditor = true) }
        ) {
            VelaShortcutEditorSheetContent(
                shortcuts = customShortcuts,
                onAddShortcut = { added ->
                    val updated = customShortcuts + added
                    customShortcuts = updated
                    VelaShortcutPrefs.save(this@SessionActivity, updated)
                    showToast(getString(R.string.session_shortcut_added_format, added.label), 1400L)
                },
                onMoveUp = { idx ->
                    if (idx in 1 until customShortcuts.size) {
                        val updated = customShortcuts.toMutableList().apply {
                            val item = removeAt(idx)
                            add(idx - 1, item)
                        }
                        customShortcuts = updated
                        VelaShortcutPrefs.save(this@SessionActivity, updated)
                    }
                },
                onMoveDown = { idx ->
                    if (idx in 0 until customShortcuts.lastIndex) {
                        val updated = customShortcuts.toMutableList().apply {
                            val item = removeAt(idx)
                            add(idx + 1, item)
                        }
                        customShortcuts = updated
                        VelaShortcutPrefs.save(this@SessionActivity, updated)
                    }
                },
                onDelete = { idx ->
                    if (idx in customShortcuts.indices) {
                        val updated = customShortcuts.toMutableList().apply { removeAt(idx) }
                        customShortcuts = updated
                        VelaShortcutPrefs.save(this@SessionActivity, updated)
                    }
                },
                onResetDefaults = {
                    customShortcuts = VelaShortcutPrefs.reset(this@SessionActivity)
                    showToast(getString(R.string.session_shortcuts_reset_toast), 1400L)
                },
                hostOs = uiState.hostOs
            )
        }

        // Trackpad & Gestures 2.0 Settings In-Window OLED Sheet (zero system bar flash)
        ImmersiveOledSheet(
            visible = uiState.showGestureSettingsSheet,
            maxWidth = 540.dp,
            onDismiss = { sessionStore.dismissSubSheetWithControlCenterReturn(dismissGesture = true) }
        ) {
            GestureSettingsSheetContent(
                config = uiState.touchpadConfig,
                hostOs = uiState.hostOs,
                threeFingerRomConflictDetected = uiState.threeFingerRomConflictDetected,
                onConfigChange = { updated -> updateTouchpadConfig(updated) },
                onSwitchToChordedPreset = {
                    updateTouchpadConfig(uiState.touchpadConfig.copy(preset = GesturePreset.CHORDED_MODIFIER))
                    sessionStore.setThreeFingerRomConflictDetected(false)
                    showToast(getString(R.string.session_chorded_mode_toast), 1800L)
                },
                onResetDefaults = {
                    updateTouchpadConfig(TouchpadTuningConfig.DEFAULT)
                    applyRelativeMouseForced(false, showFeedback = false)
                    showToast(getString(R.string.session_gestures_reset_toast), 1600L)
                },
                relativeMouseForced = uiState.relativeMouseForced,
                onToggleRelativeMouseForced = { enabled ->
                    applyRelativeMouseForced(enabled)
                },
                directTouchMode = uiState.directTouchMode,
                onSwitchToTrackpadMode = {
                    if (sessionStore.current.directTouchMode) {
                        sessionStore.toggleDirectTouchMode()
                        showToast("已切回触控板模式", 1400L)
                    }
                },
                collapsedHandleEdge = activeHandleAnchor.edge
            )
        }

        // Gamepad & Rumble Settings In-Window OLED Sheet (zero system bar flash)
        ImmersiveOledSheet(
            visible = uiState.showGamepadSettingsSheet,
            maxWidth = 540.dp,
            onDismiss = { sessionStore.dismissSubSheetWithControlCenterReturn(dismissGamepad = true) }
        ) {
            GamepadSettingsSheetContent(
                hostOs = uiState.hostOs,
                connectedDevices = uiState.connectedHardwareGamepads,
                driverReady = uiState.gamepadDriverReady,
                statusMessage = uiState.gamepadStatusMessage,
                virtualGamepadVisible = uiState.virtualGamepadVisible,
                virtualGamepadSlot = uiState.virtualGamepadSlot,
                virtualGamepadConfig = uiState.virtualGamepadConfig,
                emulationMode = uiState.gamepadEmulationMode,
                stickDeadzone = uiState.gamepadStickDeadzone,
                swapNintendoButtons = uiState.gamepadSwapNintendoButtons,
                rumbleEnabled = uiState.gamepadRumbleEnabled,
                rumbleIntensity = uiState.gamepadRumbleIntensity,
                phoneRumbleFallback = uiState.gamepadPhoneRumbleFallback,
                onToggleVirtualGamepad = { enabled -> setVirtualGamepadVisible(enabled) },
                onVirtualGamepadConfigChange = { updated -> updateVirtualGamepadConfig(updated) },
                onCustomizeVirtualLayout = {
                    setVirtualGamepadVisible(true)
                    if (sessionStore.current.virtualGamepadVisible) {
                        sessionStore.setVirtualGamepadEditMode(true)
                        sessionStore.clearControlCenterReturnPage()
                        sessionStore.setShowGamepadSettingsSheet(false)
                    }
                },
                onSelectEmulationMode = { mode -> updateGamepadEmulationMode(mode) },
                onSwapNintendoButtonsChange = { enabled -> updateGamepadSwapNintendoButtons(enabled) },
                onStickDeadzoneChange = { dz -> updateGamepadStickDeadzone(dz) },
                onRumbleEnabledChange = { enabled -> updateGamepadRumbleEnabled(enabled) },
                onRumbleIntensityChange = { intensity -> updateGamepadRumbleIntensity(intensity) },
                onPhoneRumbleFallbackChange = { enabled -> updateGamepadPhoneRumbleFallback(enabled) },
                onResetDefaults = { resetGamepadSettingsToDefaults() }
            )
        }

        SessionLockAndUnlockOverlay(uiState = uiState)
    }

    @Composable
    private fun SessionOverlayLayerModifierAnchor() {
        if (!modifierAnchorActive) return
        val ringRadiusPx = with(LocalDensity.current) { 26.dp.toPx() }
        Box(
            modifier = Modifier
                .offset {
                    IntOffset(
                        x = (modifierAnchorXPx - ringRadiusPx).roundToInt(),
                        y = (modifierAnchorYPx - ringRadiusPx).roundToInt()
                    )
                }
                .size(52.dp)
                .background(VelaColors.AccentSoft, CircleShape)
                .border(1.5.dp, VelaColors.AccentCyan.copy(alpha = 0.72f), CircleShape)
        )
    }

    private fun resolveActiveOverlayLockDecision(uiState: SessionUiState): LockScreenDecision {
        val allowConnectedLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = uiState.isConnected,
            authRejected = uiState.authRejected,
            reconnectExhausted = uiState.reconnectExhausted
        )
        if (!allowConnectedLockOverlay) {
            return WindowsLockUnlockPolicy.resolve(
                hostOs = uiState.hostOs,
                locked = false,
                screenSharingAvailable = macScreenSharingAvailable
            )
        }
        return WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = uiState.hostOs,
            desktopState = activeDesktopStateV2,
            legacyLocked = isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable,
            hostProtocolExtVersion = activeHostProtocolExtVersion,
            hostSupportsDesktopStateV2 = activeHostSupportsDesktopStateV2
        )
    }

    @Composable
    private fun BoxScope.SessionLockAndUnlockOverlay(uiState: SessionUiState) {
        val allowConnectedLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = uiState.isConnected,
            authRejected = uiState.authRejected,
            reconnectExhausted = uiState.reconnectExhausted
        )
        val lockDecision = resolveActiveOverlayLockDecision(uiState)
        val showMacQuicUnlockCard = allowConnectedLockOverlay &&
            lockDecision.mode == LockScreenMode.MAC_QUIC_UNLOCK &&
            !uiState.hasFirstFrame

        // 1. Modern macOS QUIC Unlock Card (before loopback RFB StillFrame renders):
        //    submits encrypted UnlockSessionRequest over mTLS 1.3 QUIC (works over 5G P2P, USB, IPv6, LAN).
        if (showMacQuicUnlockCard) {
            VelaLockUnlockOverlay(
                hostName = connectHostName,
                isMacLocked = true,
                screenSharingAvailable = macScreenSharingAvailable,
                initialUsername = rfbSuggestedUsername,
                isConnecting = quicUnlockSubmitting,
                isRfbConnected = false,
                rfbError = quicUnlockError,
                rfbFrame = null,
                biometricAvailable = biometricAvailable,
                hasSavedBiometricCredential = hasSavedBiometricCredential,
                isQuicMode = true,
                isPreLogon = lockDecision.isPreLogon,
                hostOs = uiState.hostOs,
                onStartUnlock = { user, pass, autoType, rememberBiometric ->
                    if (rememberBiometric && biometricAvailable) {
                        triggerQuicBiometricEncryptAndUnlock(user, pass, autoType)
                    } else {
                        submitQuicUnlockRequest(user, pass, autoSubmit = autoType)
                    }
                },
                onBiometricUnlockClick = {
                    triggerQuicBiometricDecryptUnlock()
                },
                onClearSavedCredential = {
                    VelaCredentialVault.clearCredential(this@SessionActivity, currentVaultHostKey())
                    hasSavedBiometricCredential = false
                    showToast(getString(R.string.session_saved_password_cleared), 1600L)
                },
                onRetryTypePassword = { pass ->
                    submitQuicUnlockRequest(rfbSuggestedUsername, pass, autoSubmit = true)
                },
                onTapLiveScreen = { _, _ -> },
                onOpenKeyboard = { imeProxyView?.showKeyboard() },
                onSendEnter = { client.sendKeyTap(WindowsLockUnlockPolicy.RETURN_MAC_KEYCODE) },
                onDisconnectRfb = {},
                onCloseSession = {
                    markIntentionalDisconnect()
                    finish()
                }
            )
        } else if (showRfbUnlockUi && !lockDecision.useQuicUnlockSession && (allowConnectedLockOverlay || manualRfbUnlockRequested)) {
            // 2. Legacy macOS Lock-Screen Remote Unlock Overlay (direct Apple RFB :5900 fallback)
            VelaLockUnlockOverlay(
                hostName = connectHostName,
                isMacLocked = isMacLocked,
                screenSharingAvailable = macScreenSharingAvailable,
                initialUsername = rfbSuggestedUsername,
                isConnecting = rfbConnecting,
                isRfbConnected = rfbConnected,
                rfbError = rfbError,
                rfbFrame = rfbFrameBitmap,
                biometricAvailable = biometricAvailable,
                hasSavedBiometricCredential = hasSavedBiometricCredential,
                hostOs = uiState.hostOs,
                onStartUnlock = { user, pass, autoType, rememberBiometric ->
                    if (rememberBiometric && biometricAvailable) {
                        triggerBiometricEncryptAndUnlock(user, pass, autoType)
                    } else {
                        startRfbUnlock(user, pass, autoType)
                    }
                },
                onBiometricUnlockClick = {
                    triggerBiometricDecryptUnlock()
                },
                onClearSavedCredential = {
                    VelaCredentialVault.clearCredential(this@SessionActivity, currentVaultHostKey())
                    hasSavedBiometricCredential = false
                    showToast(getString(R.string.session_saved_password_cleared), 1600L)
                },
                onRetryTypePassword = { pass ->
                    val nowMs = SystemClock.uptimeMillis()
                    val strategy = rfbSocketLiveness.decideUnlockStrategy(
                        rfbConnected = rfbConnected,
                        showRfbUnlockUi = showRfbUnlockUi,
                        nowMs = nowMs
                    )
                    if (strategy == RfbUnlockStrategy.RECONNECT_FRESH && rfbSuggestedUsername.isNotBlank()) {
                        rfbConnected = false
                        rfbPaused = false
                        clearPooledRfbBitmaps()
                        rfbSocketLiveness.onRfbDisconnected()
                        startRfbUnlock(rfbSuggestedUsername, pass, autoType = true)
                    } else {
                        val gen = rfbSessionGeneration
                        val passChars = pass.toCharArray()
                        val retryCopy = passChars.copyOf()
                        rfbPaused = false
                        rfbSocketLiveness.onReuseUnlockStarted(gen, nowMs)
                        scheduleUnlockRetryWatchdog(gen, retryCopy)
                        lifecycleScope.launch(Dispatchers.IO) {
                            try {
                                rfbClient.setPaused(false)
                                rfbClient.typePasswordUnlock(String(passChars))
                            } finally {
                                VelaCredentialVault.wipeChars(passChars)
                            }
                        }
                    }
                },
                onTapLiveScreen = { nx, ny ->
                    rfbClient.sendClick(nx, ny)
                },
                onOpenKeyboard = {
                    imeProxyView?.showKeyboard()
                },
                onSendEnter = {
                    rfbClient.sendKeyTap(VelaRfbClient.KEYSYM_RETURN)
                },
                onDisconnectRfb = {
                    stopRfbUnlock(hideUi = !isMacLocked)
                },
                onCloseSession = {
                    stopRfbUnlock(hideUi = true)
                    if (isMacLocked) {
                        markIntentionalDisconnect()
                        finish()
                    }
                }
            )
        }

        // 3. Non-blocking Secure Prompt Pill (Windows UAC / macOS SecurityAgent): NO password bar!
        if (allowConnectedLockOverlay && lockDecision.showSecurePromptPill) {
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(20.dp),
                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp, start = 14.dp, end = 14.dp)
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .background(VelaColors.AccentCyan, CircleShape)
                    )
                    Text(
                        text = lockDecision.statusBannerText.ifBlank {
                            WindowsLockUnlockPolicy.SECURE_PROMPT_PILL_TEXT
                        },
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                }
            }
        }

        // 4. Frame-Preserving Desktop Transitioning Pill (zero black flash!)
        if (allowConnectedLockOverlay && lockDecision.showTransitioningPill) {
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(20.dp),
                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp, start = 14.dp, end = 14.dp)
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    CircularProgressIndicator(
                        color = VelaColors.AccentCyan,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(13.dp)
                    )
                    Text(
                        text = lockDecision.statusBannerText.ifBlank {
                            WindowsLockUnlockPolicy.TRANSITIONING_PILL_TEXT
                        },
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                }
            }
        }

        // 5. Unified Floating Lock/PreLogon Unlock Bar (Windows live Winlogon OR macOS QUIC live StillFrame)
        val showFloatingUnlockBar = allowConnectedLockOverlay &&
            (lockDecision.showUnlockBar || lockDecision.mode == LockScreenMode.WINDOWS_LIVE_SERVICE) &&
            !showMacQuicUnlockCard
        if (showFloatingUnlockBar) {
            val isWindows = WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(24.dp),
                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp, start = 14.dp, end = 14.dp)
            ) {
                Row(
                    modifier = Modifier
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 10.dp, vertical = 7.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .background(VelaColors.AccentBlue, CircleShape)
                    )
                    Text(
                        text = if (lockDecision.showUnlockBar) {
                            WindowsLockUnlockPolicy.unlockBarLabel(uiState.hostOs, lockDecision.isPreLogon)
                        } else stringResource(R.string.session_unlock_waiting_windows_logon),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary
                    )
                    if (lockDecision.canSendSas) {
                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(16.dp),
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                            modifier = Modifier
                                .clip(RoundedCornerShape(16.dp))
                                .clickable { sendWindowsSas() }
                        ) {
                            Text(
                                text = if (lockDecision.showUnlockBar) "Ctrl+Alt+Del" else stringResource(R.string.session_unlock_wake_logon_cad),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp)
                            )
                        }
                    }
                    if (!lockDecision.showUnlockBar) return@Row
                    if (biometricAvailable && hasSavedBiometricCredential) {
                        Surface(
                            color = VelaColors.AccentCyan,
                            shape = RoundedCornerShape(16.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(16.dp))
                                .clickable {
                                    if (lockDecision.useQuicUnlockSession) {
                                        triggerQuicBiometricDecryptUnlock()
                                    } else {
                                        triggerWindowsBiometricDecryptUnlock()
                                    }
                                }
                        ) {
                            Text(
                                text = if (quicUnlockSubmitting) stringResource(R.string.session_unlocking_ellipsis) else stringResource(R.string.session_biometric_unlock_btn),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                            )
                        }
                    }
                    Surface(
                        color = if (biometricAvailable && hasSavedBiometricCredential) {
                            VelaColors.ElevatedSurface
                        } else {
                            VelaColors.AccentCyan
                        },
                        shape = RoundedCornerShape(16.dp),
                        border = if (biometricAvailable && hasSavedBiometricCredential) {
                            BorderStroke(1.dp, VelaColors.HairlineStrong)
                        } else {
                            null
                        },
                        modifier = Modifier
                            .clip(RoundedCornerShape(16.dp))
                            .clickable {
                                windowsUnlockError = ""
                                quicUnlockError = ""
                                showWindowsPasswordDialog = true
                            }
                    ) {
                        Text(
                            text = if (isWindows) stringResource(R.string.session_enter_password_pin) else stringResource(R.string.session_enter_password),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (biometricAvailable && hasSavedBiometricCredential) {
                                VelaColors.TextPrimary
                            } else {
                                VelaColors.OnAccent
                            },
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                        )
                    }
                }
            }
        }

        // 6. Compact In-Window Password / PIN & Biometric Vault Modal (Windows & macOS QUIC Unlock)
        if (showFloatingUnlockBar && lockDecision.showUnlockBar && showWindowsPasswordDialog) {
            val isWindows = WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)
            val showUsernameField = !isWindows || lockDecision.isPreLogon || rfbSuggestedUsername.isNotBlank()
            var unlockUsername by remember(rfbSuggestedUsername) { mutableStateOf(rfbSuggestedUsername) }
            var winPassword by remember(activeDesktopStateV2?.sessionId, activeDesktopStateV2?.desktopEpoch) { mutableStateOf("") }
            var rememberBiometric by remember(hasSavedBiometricCredential) { mutableStateOf(false) }
            val activeModalError = quicUnlockError.ifBlank { windowsUnlockError }
            DisposableEffect(Unit) {
                onDispose { winPassword = "" }
            }
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color(0x99000000))
                    .imePadding()
                    .clickable {
                        showWindowsPasswordDialog = false
                        windowsUnlockError = ""
                        quicUnlockError = ""
                    },
                contentAlignment = Alignment.Center
            ) {
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(24.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .padding(horizontal = 20.dp)
                        .widthIn(max = 400.dp)
                        .fillMaxWidth()
                        .clickable(enabled = false) {}
                ) {
                    Column(
                        modifier = Modifier
                            .verticalScroll(rememberScrollState())
                            .padding(20.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        Text(
                            text = if (isWindows) {
                                if (lockDecision.isPreLogon) stringResource(R.string.session_win_remote_login) else stringResource(R.string.session_win_unlock_title)
                            } else {
                                if (lockDecision.isPreLogon) stringResource(R.string.session_mac_remote_login) else stringResource(R.string.session_mac_unlock_title)
                            },
                            fontSize = 18.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.TextPrimary
                        )
                        Text(
                            text = if (lockDecision.useQuicUnlockSession) {
                                stringResource(R.string.session_quic_prelogon_sub_format, connectHostName)
                            } else {
                                stringResource(R.string.session_quic_lock_sub_format, connectHostName)
                            },
                            fontSize = 13.sp,
                            lineHeight = 18.sp,
                            color = VelaColors.TextSecondary
                        )
                        if (showUsernameField) {
                            OutlinedTextField(
                                value = unlockUsername,
                                onValueChange = { unlockUsername = it },
                                label = { Text(if (isWindows) stringResource(R.string.session_username_label) else stringResource(R.string.session_mac_username_label), fontSize = 13.sp) },
                                singleLine = true,
                                enabled = !quicUnlockSubmitting,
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
                        }
                        OutlinedTextField(
                            value = winPassword,
                            onValueChange = { winPassword = it },
                            label = { Text(if (isWindows) stringResource(R.string.session_win_password_pin_label) else stringResource(R.string.session_mac_password_label), fontSize = 13.sp) },
                            singleLine = true,
                            enabled = !quicUnlockSubmitting,
                            visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(
                                keyboardType = KeyboardType.Password,
                                imeAction = ImeAction.Done
                            ),
                            keyboardActions = KeyboardActions(
                                onDone = {
                                    if (winPassword.isNotEmpty() && !biometricPromptInFlight && !quicUnlockSubmitting) {
                                        if (lockDecision.useQuicUnlockSession) {
                                            if (rememberBiometric && biometricAvailable) {
                                                triggerQuicBiometricEncryptAndUnlock(unlockUsername.trim(), winPassword, autoSubmit = true)
                                            } else {
                                                submitQuicUnlockRequest(unlockUsername.trim(), winPassword, autoSubmit = true)
                                                showWindowsPasswordDialog = false
                                            }
                                        } else if (rememberBiometric && biometricAvailable) {
                                            triggerWindowsBiometricEncryptAndUnlock(winPassword)
                                        } else {
                                            submitWindowsUnlockPassword(winPassword)
                                            showWindowsPasswordDialog = false
                                        }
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
                        if (biometricAvailable) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .clickable(enabled = !quicUnlockSubmitting) { rememberBiometric = !rememberBiometric }
                                    .padding(vertical = 2.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp)
                            ) {
                                Checkbox(
                                    checked = rememberBiometric,
                                    onCheckedChange = { if (!quicUnlockSubmitting) rememberBiometric = it },
                                    colors = CheckboxDefaults.colors(
                                        checkedColor = VelaColors.AccentCyan,
                                        uncheckedColor = VelaColors.HairlineStrong,
                                        checkmarkColor = VelaColors.OnAccent
                                    )
                                )
                                Text(
                                    text = if (hasSavedBiometricCredential) {
                                        stringResource(R.string.session_update_saved_pin)
                                    } else {
                                        stringResource(R.string.session_remember_pin)
                                    },
                                    fontSize = 13.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                        }
                        if (activeModalError.isNotBlank()) {
                            Text(
                                text = activeModalError,
                                fontSize = 12.sp,
                                lineHeight = 17.sp,
                                color = VelaColors.DestructiveRed
                            )
                        }
                        Button(
                            onClick = {
                                if (lockDecision.useQuicUnlockSession) {
                                    if (rememberBiometric && biometricAvailable) {
                                        triggerQuicBiometricEncryptAndUnlock(unlockUsername.trim(), winPassword, autoSubmit = true)
                                    } else {
                                        submitQuicUnlockRequest(unlockUsername.trim(), winPassword, autoSubmit = true)
                                        showWindowsPasswordDialog = false
                                    }
                                } else if (rememberBiometric && biometricAvailable) {
                                    triggerWindowsBiometricEncryptAndUnlock(winPassword)
                                } else {
                                    submitWindowsUnlockPassword(winPassword)
                                    showWindowsPasswordDialog = false
                                }
                            },
                            enabled = winPassword.isNotEmpty() && !biometricPromptInFlight && !quicUnlockSubmitting,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = VelaColors.AccentCyan,
                                disabledContainerColor = VelaColors.ElevatedSurface
                            ),
                            shape = RoundedCornerShape(22.dp),
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(48.dp)
                        ) {
                            Text(
                                text = if (quicUnlockSubmitting) stringResource(R.string.session_verifying_unlock) else stringResource(R.string.session_submit_unlock),
                                color = VelaColors.OnAccent,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            if (hasSavedBiometricCredential) {
                                TextButton(
                                    onClick = {
                                        VelaCredentialVault.clearCredential(
                                            this@SessionActivity,
                                            currentVaultHostKey()
                                        )
                                        hasSavedBiometricCredential = false
                                        showToast(getString(R.string.session_saved_credentials_cleared), 1600L)
                                    }
                                ) {
                                    Text(
                                        text = stringResource(R.string.session_clear_saved_credentials),
                                        color = VelaColors.TextSecondary,
                                        fontSize = 12.sp
                                    )
                                }
                            } else {
                                Spacer(Modifier.width(1.dp))
                            }
                            TextButton(
                                onClick = {
                                    showWindowsPasswordDialog = false
                                    windowsUnlockError = ""
                                    quicUnlockError = ""
                                }
                            ) {
                                Text(stringResource(R.string.common_cancel), color = VelaColors.TextSecondary, fontSize = 13.sp)
                            }
                        }
                    }
                }
            }
        }

        // 7. Actionable Access-Denied Card (macOS Screen Sharing disabled OR Windows without SYSTEM service)
        if (allowConnectedLockOverlay && lockDecision.showAccessDeniedCard) {
            val isWindows = WindowsLockUnlockPolicy.isWindowsHost(uiState.hostOs)
            val cardMessage = lockDecision.accessDeniedMessage.ifBlank {
                if (isWindows) {
                    WindowsLockUnlockPolicy.WINDOWS_ACCESS_DENIED_MESSAGE
                } else {
                    WindowsLockUnlockPolicy.MAC_ACCESS_DENIED_MESSAGE
                }
            }
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(VelaColors.OledBlack),
                contentAlignment = Alignment.Center
            ) {
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(26.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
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
                            text = stringResource(R.string.session_host_locked_format, WindowsLockUnlockPolicy.hostDisplayLabel(uiState.hostOs)),
                            fontSize = 20.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.TextPrimary,
                            textAlign = TextAlign.Center
                        )
                        Text(
                            text = cardMessage,
                            fontSize = 13.sp,
                            lineHeight = 19.sp,
                            color = VelaColors.TextSecondary,
                            textAlign = TextAlign.Center
                        )
                        Button(
                            onClick = {
                                client.requestKeyframe()
                                showToast(getString(R.string.session_refresh_requested), 1400L)
                            },
                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                            shape = RoundedCornerShape(24.dp),
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(48.dp)
                        ) {
                            Text(
                                text = stringResource(R.string.overlay_refresh_frame),
                                color = VelaColors.OnAccent,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                        }
                        TextButton(
                            onClick = {
                                markIntentionalDisconnect()
                                finish()
                            }
                        ) {
                            Text(stringResource(R.string.overlay_more_disconnect), color = VelaColors.DestructiveRed, fontSize = 13.sp)
                        }
                    }
                }
            }
        }
    }

    private fun applyRoundedCorners(view: View, radiusPx: Float) {
        view.outlineProvider = object : ViewOutlineProvider() {
            override fun getOutline(v: View, outline: Outline) {
                outline.setRoundRect(0, 0, v.width, v.height, radiusPx)
            }
        }
        view.clipToOutline = true
    }

    private fun buildVideoAndInputContainer(ctx: Context): FrameLayout {
        val root = FrameLayout(ctx).apply {
            isFocusable = true
            isFocusableInTouchMode = true
            clipChildren = false
            clipToPadding = false
        }
        this.videoRootContainer = root
        val cornerPx = 14f * ctx.resources.displayMetrics.density

        val surfaceView = SurfaceView(ctx).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
            applyRoundedCorners(this, cornerPx)
        }
        val stillOverlay = ImageView(ctx).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
            scaleType = ImageView.ScaleType.FIT_CENTER
            visibility = View.GONE
            applyRoundedCorners(this, cornerPx)
        }
        val cursorOverlay = RemoteCursorOverlayView(ctx).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
            applyRoundedCorners(this, cornerPx)
            setCursorEnabled(sessionStore.current.clientCursorEnabled)
            setRelativeMouseForced(sessionStore.current.relativeMouseForced)
            onCursorPositionChanged = { x, y ->
                trackedCursorXNorm = x
                trackedCursorYNorm = y
            }
        }
        this.videoSurfaceView = surfaceView
        this.videoStillOverlay = stillOverlay
        this.videoCursorOverlay = cursorOverlay

        root.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            val newW = right - left
            val newH = bottom - top
            val oldW = oldRight - oldLeft
            val oldH = oldBottom - oldTop
            if (newW > 0 && newH > 0 && (newW != oldW || newH != oldH || currentViewportRect.width <= 0)) {
                val disposition = orientationLayoutReconciler.onContainerLayout(newW, newH)
                if (disposition == ContainerLayoutDisposition.SETTLED) {
                    val layoutPortrait = newH >= newW
                    sessionStore.setPortrait(layoutPortrait)
                    val verifyOutcome = orientationChangeVerifier.onConfigurationChanged(layoutPortrait)
                    if (verifyOutcome.kind == OrientationVerifyOutcomeKind.CONFIRMED) {
                        clearOrientationVerifyTimers()
                        showConfirmedOrientationToast(verifyOutcome.expectedPortrait)
                    }
                    if (rotationTransitionCoordinator.active) {
                        val ready = rotationTransitionCoordinator.onContainerLayoutSettled(newW, newH)
                        if (ready) {
                            rotationTransitionCoordinator.consumeIfReady()?.let { completeRotationTransition(it) }
                        }
                    } else {
                        relayoutVideoViews()
                        updateImeViewportShift(animate = false)
                    }
                    scheduleGeometryResizeCheck(newW, newH)
                    updateCanvasSystemGestureExclusion()
                } else {
                    // Skip stale pre-layout SurfaceView resizes so orientation flips never bounce
                    // through an intermediate wrong-aspect frame.
                    val (syncW, syncH) = currentContainerSize()
                    scheduleGeometryResizeCheck(syncW, syncH)
                }
            }
        }

        val imeProxy = VelaImeProxyView(
            context = ctx,
            onComposingChanged = { c -> mainHandler.post { composingPreview = c } },
            onCommitText = { text ->
                if (rfbConnected && showRfbUnlockUi) {
                    imeStickyModifiers = 0
                    rfbClient.sendText(text)
                } else if (isRemoteCanvasInputAllowed()) {
                    markRemoteInputActivity()
                    val stickyMods = imeStickyModifiers
                    if (stickyMods != 0) {
                        imeStickyModifiers = 0
                        val chord = ImeStickyModifierChordResolver.resolveTextCommit(text, stickyMods)
                        if (chord != null) {
                            client.sendKeyTap(chord.macKeycode, chord.modifiers)
                        } else {
                            client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                        }
                    } else {
                        client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                    }
                } else {
                    imeStickyModifiers = 0
                }
            },
            onBackspace = { count ->
                if (rfbConnected && showRfbUnlockUi) {
                    imeStickyModifiers = 0
                    repeat(count) { rfbClient.sendKeyTap(VelaRfbClient.KEYSYM_BACKSPACE) }
                } else if (isRemoteCanvasInputAllowed()) {
                    markRemoteInputActivity()
                    val stickyMods = imeStickyModifiers
                    if (stickyMods != 0) {
                        imeStickyModifiers = 0
                        client.sendKeyTap(51 /* Mac Delete/Backspace */, stickyMods)
                        if (count > 1) {
                            repeat(count - 1) { client.sendKeyTap(51) }
                        }
                    } else {
                        repeat(count) { client.sendKeyTap(51 /* Mac Delete/Backspace */) }
                    }
                } else {
                    imeStickyModifiers = 0
                }
            },
            onEnter = {
                if (rfbConnected && showRfbUnlockUi) {
                    imeStickyModifiers = 0
                    rfbClient.sendKeyTap(VelaRfbClient.KEYSYM_RETURN)
                } else if (isRemoteCanvasInputAllowed()) {
                    markRemoteInputActivity()
                    val stickyMods = imeStickyModifiers
                    imeStickyModifiers = 0
                    client.sendKeyTap(36 /* Mac Return */, stickyMods)
                } else {
                    imeStickyModifiers = 0
                }
            }
        ).apply {
            layoutParams = FrameLayout.LayoutParams(1, 1)
        }
        this.imeProxyView = imeProxy

        val p = FrameSurfacePresenter(
            stillOverlayView = stillOverlay,
            onStatsUpdate = { fps, _, _, still ->
                val prev = sessionStore.current
                val wasStill = prev.liveStillActive
                val latestInputAtMs = lastRemoteInputAtMs
                if (latestInputAtMs > lastPublishedRemoteInputAtMs) {
                    lastPublishedRemoteInputAtMs = latestInputAtMs
                    sessionStore.onRemoteInputSent(latestInputAtMs)
                }
                sessionStore.onVideoStatsUpdated(fps = fps, stillActive = still)
                if (still && !wasStill && prev.isConnected && prev.hasFirstFrame) {
                    showAmbientBadge(getString(R.string.session_sharpen_444_badge), 1800L)
                }
            },
            onRequestKeyframe = {
                if (helloAckedForCurrentConn && sessionStore.current.isConnected) {
                    client.requestKeyframe()
                }
            },
            onVideoSizeChanged = { w, h ->
                if (!switchTransitionCoordinator.isBlockingInput) updateRemoteVideoSize(w, h)
            },
            surfaceView = surfaceView,
            initialTargetRefreshHz = effectiveTargetRefreshHz().toFloat(),
            previewTargetProvider = {
                sessionHub.activeSlot?.let { PreviewSnapshotTarget(it.hostId, it.activeDisplayId) }
            },
            onScopedPreviewSnapshot = { hostId, displayId, bmp ->
                savePreviewThumbnailAsync(bmp, hostId, displayId)
            },
            onVideoFrameRendered = ::onKotlinPresenterFrameRendered
        )
        p.activeStillGuard = sessionHub.activeSlot?.connection?.stillFrameGuard
        this.presenter = p
        syncVideoUltraLowLatencyMode()

        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = attachActiveVideoSurface(holder.surface)
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
                attachActiveVideoSurface(holder.surface, fromSurfaceChanged = true)
            override fun surfaceDestroyed(holder: SurfaceHolder) = detachActiveVideoSurface()
        })

        val engine = TouchpadGestureEngine(
            isDirectMode = { sessionStore.current.directTouchMode && !sessionStore.current.relativeMouseForced },
            getViewportRect = { activeVideoViewport(root) },
            onMoveDelta = { dx, dy ->
                val snap = sessionStore.current
                val rawRelative = snap.relativeMouseForced
                val supportsV2 = sessionHub.activeSlot?.supportsDisplayGeometryV2 == true
                val dispatcher = inputDispatcher
                val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                val vp = activeVideoViewport(root)
                if (vp.isValid) {
                    val (dnx, dny) = RemotePointerDeltaSpace.computeNormalizedDelta(
                        dx = dx,
                        dy = dy,
                        hostOs = snap.hostOs,
                        remoteWidth = remoteVideoWidth,
                        remoteHeight = remoteVideoHeight,
                        remoteScale = remoteVideoScale,
                        viewportWidth = vp.width,
                        viewportHeight = vp.height,
                        remoteLogicalWidth = remoteLogicalWidth,
                        remoteLogicalHeight = remoteLogicalHeight,
                        supportsDisplayGeometryV2 = supportsV2
                    )
                    trackedCursorXNorm = (trackedCursorXNorm + dnx).coerceIn(0f, 1f)
                    trackedCursorYNorm = (trackedCursorYNorm + dny).coerceIn(0f, 1f)
                    videoCursorOverlay?.applyLocalDelta(dnx, dny, directSeq)
                }
                if (dispatcher != null) {
                    dispatcher.enqueuePointerDelta(dx, dy, 0, rawRelative)
                } else {
                    markRemoteInputActivity()
                    client.sendFastPointerDelta(dx, dy, directSeq, rawRelative)
                }
            },
            onMoveAbsolute = { x, y ->
                val dispatcher = inputDispatcher
                val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                trackedCursorXNorm = x.coerceIn(0f, 1f)
                trackedCursorYNorm = y.coerceIn(0f, 1f)
                lastFocusYNorm = trackedCursorYNorm
                videoCursorOverlay?.applyLocalPosition(x, y, directSeq)
                if (dispatcher != null) {
                    dispatcher.enqueuePointerMove(x, y, 0)
                } else {
                    markRemoteInputActivity()
                    client.sendFastPointerMove(x, y, directSeq)
                }
            },
            onButton = { x, y, btn, down, cur ->
                inputDispatcher?.flushNow()
                markRemoteInputActivity()
                if (down) {
                    if (!cur) {
                        trackedCursorXNorm = x.coerceIn(0f, 1f)
                        trackedCursorYNorm = y.coerceIn(0f, 1f)
                        lastFocusYNorm = trackedCursorYNorm
                        videoCursorOverlay?.applyLocalPosition(
                            x,
                            y,
                            inputSeq = 0,
                            expectCausalSeq = false
                        )
                    } else {
                        // Touchpad Mode click: anchor smart IME pan to the live cursor Y!
                        lastFocusYNorm = trackedCursorYNorm
                    }
                }
                client.sendPointerButton(x, y, btn, down, cur)
            },
            onScroll = { x, y, dx, dy, ph ->
                // In Touchpad Mode, scroll at the current tracked cursor position instead of
                // teleporting macOS's cursor away from the scrollable pane to the finger centroid.
                val scrollX = if (sessionStore.current.directTouchMode) x else trackedCursorXNorm
                val scrollY = if (sessionStore.current.directTouchMode) y else trackedCursorYNorm
                inputDispatcher?.enqueueScroll(scrollX, scrollY, dx, dy, ph)
                    ?: run {
                        markRemoteInputActivity()
                        client.sendFastScroll(scrollX, scrollY, dx, dy, ph)
                    }
            },
            onHapticFeedback = { VelaHaptics.longPress(root) },
            density = ctx.resources.displayMetrics.density,
            onSwitchSpace = { direction ->
                inputDispatcher?.flushNow()
                markRemoteInputActivity()
                client.sendSwitchSpace(direction)
                VelaHaptics.gestureEnd(root)
            },
            onPinchZoom = { scaleDelta, xNorm, yNorm ->
                inputDispatcher?.flushNow()
                markRemoteInputActivity()
                client.sendPinchZoom(scaleDelta, xNorm, yNorm)
            },
            onStylus = { xNorm, yNorm, pressure, tiltX, tiltY, flags, immediate ->
                val dispatcher = inputDispatcher
                val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                lastFocusYNorm = yNorm
                videoCursorOverlay?.applyLocalPosition(xNorm, yNorm, directSeq)
                if (dispatcher != null) {
                    dispatcher.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, immediate, 0)
                } else {
                    markRemoteInputActivity()
                    client.sendFastStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, directSeq)
                }
            },
            onGestureAction = { action ->
                dispatchRemoteGestureAction(action)
            },
            onHapticEvent = { kind ->
                VelaHaptics.touchpad(root, kind)
            },
            onModifierAnchorChanged = { active, xPx, yPx ->
                val applyAnchor = {
                    modifierAnchorActive = active
                    if (active) {
                        modifierAnchorXPx = xPx
                        modifierAnchorYPx = yPx
                    }
                }
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    applyAnchor()
                } else {
                    mainHandler.post(applyAnchor)
                }
            },
            onThreeFingerRomConflict = {
                val applyConflict = {
                    val alreadyDetected = sessionStore.current.threeFingerRomConflictDetected
                    sessionStore.setThreeFingerRomConflictDetected(true)
                    if (!alreadyDetected) {
                        showToast(
                            getString(R.string.session_three_finger_conflict_toast),
                            3200L
                        )
                    }
                }
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    applyConflict()
                } else {
                    mainHandler.post(applyConflict)
                }
            },
            config = sessionStore.current.touchpadConfig
        )
        this.gestureEngine = engine

        // True relative external mouse support via Android Pointer Capture (no edge clamping!)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            root.setOnCapturedPointerListener { _, ev ->
                maybeRequestUnbufferedDispatch(root, ev, isCapturedPointer = true)
                handleCapturedPointerEvent(root, ev)
            }
        }

        root.setOnTouchListener { _, ev ->
            if (!isRemoteCanvasInputAllowed()) {
                if (ev.actionMasked == MotionEvent.ACTION_DOWN) {
                    inputDispatcher?.flushNow()
                }
                return@setOnTouchListener true
            }
            maybeRequestUnbufferedDispatch(root, ev)
            if (ev.isFromSource(InputDevice.SOURCE_MOUSE)) {
                handleUncapturedMouseTouch(root, ev)
            } else if (sessionStore.current.virtualGamepadVisible && !sessionStore.current.showGamepadSettingsSheet) {
                // Game-mode Anti-Misclick: pause desktop TouchpadGestureEngine while the virtual
                // gamepad overlay is active so multi-finger gameplay never fires desktop clicks,
                // 2-finger scroll, or Mission Control.
                engine.cancelActiveGestures()
                modifierAnchorActive = false
                true
            } else {
                engine.onTouchEvent(ev)
            }
        }
        root.setOnHoverListener { _, ev ->
            if (isRemoteHardwareInputActive()) {
                maybeRequestUnbufferedDispatch(root, ev)
                engine.onHoverEvent(ev)
            } else {
                false
            }
        }

        root.addView(surfaceView)
        root.addView(stillOverlay)
        root.addView(cursorOverlay)
        root.addView(imeProxy)
        return root
    }

    private fun activeVideoViewport(root: FrameLayout): VideoViewportRect {
        selfHealStaleImeShiftIfNeeded()
        val base = currentViewportRect.let {
            if (it.width > 0 && it.height > 0) it else VideoViewportRect(0, 0, root.width, root.height)
        }
        // Always anchor touch mapping to the actual rendered `videoSurfaceView.translationY`
        // so click coordinates and visual video pixels can never diverge by even 1px.
        val actualShift = (-(videoSurfaceView?.translationY ?: -currentViewportShiftY))
            .let { if (it.isFinite()) kotlin.math.round(it).toInt() else 0 }
            .coerceAtLeast(0)
        return if (actualShift > 0) base.copy(top = base.top - actualShift) else base
    }

    private fun buildSessionInputOwnerInputs(): SessionInputOwnerInputs {
        val snap = sessionStore.current
        val decision = currentLockDecision()
        val allowLockOverlay = shouldDisplayConnectedLockOverlay(
            isConnected = snap.isConnected,
            authRejected = snap.authRejected,
            reconnectExhausted = snap.reconnectExhausted
        )
        return SessionInputOwnerInputs(
            isRemoteCanvasAllowed = isRemoteCanvasInputAllowed(),
            showRfbUnlockUi = showRfbUnlockUi && (allowLockOverlay || manualRfbUnlockRequested),
            showWindowsPasswordDialog = showWindowsPasswordDialog,
            showAccessDeniedCard = allowLockOverlay && decision.showAccessDeniedCard,
            showMacQuicUnlockCard = allowLockOverlay &&
                decision.mode == LockScreenMode.MAC_QUIC_UNLOCK &&
                !snap.hasFirstFrame,
            externalOverlayCapturesInput = externalOverlayCapturesInput,
            hasVoiceCapsule = snap.voiceCapsuleText != null,
            showTapQuickSwitcher = showTapQuickSwitcher,
            showTvSessionControl = tvSessionControlVisible,
            showWindowsSheet = snap.showWindowsSheet,
            showMoreSheet = snap.showMoreSheet,
            showShortcutEditorSheet = snap.showShortcutEditorSheet,
            showGestureSettingsSheet = snap.showGestureSettingsSheet,
            showGamepadSettingsSheet = snap.showGamepadSettingsSheet,
            hasPendingIncomingFileOffer = snap.pendingIncomingFileOffer != null,
            hasAxInspectSnapshot = snap.axInspectSnapshot != null,
            virtualGamepadVisible = snap.virtualGamepadVisible,
            virtualGamepadEditMode = snap.virtualGamepadEditMode
        )
    }

    private fun syncSessionInputOwner(): SessionInputOwner {
        val owner = inputOwnerTracker.update(buildSessionInputOwnerInputs()) { _, _ ->
            flushActiveHostInputBeforeTransition()
            releaseMousePointerCapture()
        }
        if (owner != SessionInputOwner.REMOTE_CANVAS && imeStickyModifiers != 0) {
            imeStickyModifiers = 0
        }
        return owner
    }

    private fun isRemoteHardwareInputActive(): Boolean =
        syncSessionInputOwner().allowsRemoteHardwareKeyboard

    private fun isHardwareKeyboardEvent(event: KeyEvent): Boolean {
        if (event.deviceId == KeyCharacterMap.VIRTUAL_KEYBOARD || event.deviceId <= 0) return false
        val device = event.device ?: return false
        if (device.isVirtual) return false
        return (device.sources and InputDevice.SOURCE_KEYBOARD) == InputDevice.SOURCE_KEYBOARD &&
            device.keyboardType != InputDevice.KEYBOARD_TYPE_NONE
    }

    private var lastUncapturedMouseButtons = 0

    private fun handleUncapturedMouseTouch(root: FrameLayout, ev: MotionEvent): Boolean {
        val viewport = activeVideoViewport(root)
        if (!viewport.isValid) return false
        val (nx, ny) = viewport.mapTouchToNormalized(ev.x, ev.y)
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    isRemoteHardwareInputActive() &&
                    !root.hasPointerCapture()
                ) {
                    root.requestFocus()
                    root.requestPointerCapture()
                }
                trackedCursorXNorm = nx.coerceIn(0f, 1f)
                trackedCursorYNorm = ny.coerceIn(0f, 1f)
                lastFocusYNorm = trackedCursorYNorm
                videoCursorOverlay?.applyLocalPosition(
                    nx,
                    ny,
                    inputSeq = 0,
                    expectCausalSeq = false
                )
                inputDispatcher?.flushNow()
                val btnState = ev.buttonState
                val btn = when {
                    (btnState and MotionEvent.BUTTON_SECONDARY) != 0 -> "Right"
                    (btnState and MotionEvent.BUTTON_TERTIARY) != 0 -> "Middle"
                    else -> "Left"
                }
                lastUncapturedMouseButtons = btnState
                heldHardwareInput.onMouseButtonEvent(btn, down = true, useCurrentPos = false)
                markRemoteInputActivity()
                client.sendPointerButton(nx, ny, btn, true, false)
            }
            MotionEvent.ACTION_MOVE -> {
                val dispatcher = inputDispatcher
                val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                trackedCursorXNorm = nx.coerceIn(0f, 1f)
                trackedCursorYNorm = ny.coerceIn(0f, 1f)
                lastFocusYNorm = trackedCursorYNorm
                videoCursorOverlay?.applyLocalPosition(nx, ny, directSeq)
                if (dispatcher != null) {
                    dispatcher.enqueuePointerMove(nx, ny, 0)
                } else {
                    markRemoteInputActivity()
                    client.sendFastPointerMove(nx, ny, directSeq)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                inputDispatcher?.flushNow()
                val btn = when {
                    (lastUncapturedMouseButtons and MotionEvent.BUTTON_SECONDARY) != 0 -> "Right"
                    (lastUncapturedMouseButtons and MotionEvent.BUTTON_TERTIARY) != 0 -> "Middle"
                    else -> "Left"
                }
                lastUncapturedMouseButtons = 0
                heldHardwareInput.onMouseButtonEvent(btn, down = false, useCurrentPos = false)
                markRemoteInputActivity()
                client.sendPointerButton(nx, ny, btn, false, false)
            }
        }
        return true
    }

    private fun handleCapturedPointerEvent(root: FrameLayout, ev: MotionEvent): Boolean {
        if (!syncSessionInputOwner().allowsRemoteHardwareMouse) {
            releaseMousePointerCapture()
            return false
        }
        val viewport = activeVideoViewport(root)
        when (ev.actionMasked) {
            MotionEvent.ACTION_MOVE, MotionEvent.ACTION_HOVER_MOVE -> {
                val (dx, dy) = HardwareInputMapper.sumCapturedPointerRelativeDelta(ev)
                if (dx != 0f || dy != 0f) {
                    val snap = sessionStore.current
                    val rawRelative = snap.relativeMouseForced
                    val supportsV2 = sessionHub.activeSlot?.supportsDisplayGeometryV2 == true
                    val dispatcher = inputDispatcher
                    val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                    if (viewport.isValid) {
                        val (dnx, dny) = RemotePointerDeltaSpace.computeNormalizedDelta(
                            dx = dx,
                            dy = dy,
                            hostOs = snap.hostOs,
                            remoteWidth = remoteVideoWidth,
                            remoteHeight = remoteVideoHeight,
                            remoteScale = remoteVideoScale,
                            viewportWidth = viewport.width,
                            viewportHeight = viewport.height,
                            remoteLogicalWidth = remoteLogicalWidth,
                            remoteLogicalHeight = remoteLogicalHeight,
                            supportsDisplayGeometryV2 = supportsV2
                        )
                        trackedCursorXNorm = (trackedCursorXNorm + dnx).coerceIn(0f, 1f)
                        trackedCursorYNorm = (trackedCursorYNorm + dny).coerceIn(0f, 1f)
                        lastFocusYNorm = trackedCursorYNorm
                        videoCursorOverlay?.applyLocalDelta(dnx, dny, directSeq)
                    }
                    if (dispatcher != null) {
                        dispatcher.enqueuePointerDelta(dx, dy, 0, rawRelative)
                    } else {
                        markRemoteInputActivity()
                        client.sendFastPointerDelta(dx, dy, directSeq, rawRelative)
                    }
                }
                return true
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                val action = HardwareInputMapper.resolveCapturedPointerButtonAction(
                    actionMasked = ev.actionMasked,
                    actionButton = ev.actionButton
                ) ?: return true
                inputDispatcher?.flushNow()
                heldHardwareInput.onMouseButtonEvent(action.button, down = action.down, useCurrentPos = true)
                markRemoteInputActivity()
                client.sendPointerButton(0.5f, 0.5f, action.button, action.down, true)
                return true
            }
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP -> {
                // Captured pointer mouse clicks also deliver ACTION_BUTTON_PRESS / ACTION_BUTTON_RELEASE;
                // ignore ACTION_DOWN / ACTION_UP here to prevent double-clicks and bogus Left-up events.
                return true
            }
            MotionEvent.ACTION_SCROLL -> {
                val vScroll = ev.getAxisValue(MotionEvent.AXIS_VSCROLL)
                val hScroll = ev.getAxisValue(MotionEvent.AXIS_HSCROLL)
                if (vScroll != 0f || hScroll != 0f) {
                    val sx = trackedCursorXNorm
                    val sy = trackedCursorYNorm
                    inputDispatcher?.enqueueScroll(sx, sy, -hScroll * 48f, vScroll * 48f, "Changed")
                        ?: run {
                            markRemoteInputActivity()
                            client.sendFastScroll(sx, sy, -hScroll * 48f, vScroll * 48f, "Changed")
                        }
                }
                return true
            }
        }
        return true
    }

    private fun cancelTvGamepadChordTimer() {
        tvGamepadChordRunnable?.let { mainHandler.removeCallbacks(it) }
        tvGamepadChordRunnable = null
    }

    private fun updateTvSessionControlVisible(visible: Boolean) {
        if (tvSessionControlVisible == visible) return
        tvSessionControlVisible = visible
        if (visible) {
            showTvFirstConnectHint = false
            releaseMousePointerCapture()
            hardwareGamepadBridge?.resetAllSlots()
        }
        syncSessionInputOwner()
    }

    private fun handleTvGamepadChordEvent(event: KeyEvent) {
        if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP) return
        val chordKey = TvGamepadChordDetector.classifyKeyCode(event.keyCode)
        if (chordKey == TvGamepadChordDetector.ChordKey.OTHER) return
        val nowMs = SystemClock.uptimeMillis()
        when (tvGamepadChordDetector.onKeyEvent(chordKey, event.action == KeyEvent.ACTION_DOWN, nowMs)) {
            TvGamepadChordDetector.ChordResult.ARMED -> {
                cancelTvGamepadChordTimer()
                val runnable = Runnable {
                    tvGamepadChordRunnable = null
                    if (tvGamepadChordDetector.pollHold(SystemClock.uptimeMillis()) == TvGamepadChordDetector.ChordResult.TRIGGERED) {
                        updateTvSessionControlVisible(!tvSessionControlVisible)
                    }
                }
                tvGamepadChordRunnable = runnable
                mainHandler.postDelayed(runnable, tvGamepadChordDetector.holdThresholdMs)
            }
            TvGamepadChordDetector.ChordResult.TRIGGERED -> {
                cancelTvGamepadChordTimer()
                updateTvSessionControlVisible(!tvSessionControlVisible)
            }
            TvGamepadChordDetector.ChordResult.CANCELLED -> {
                cancelTvGamepadChordTimer()
            }
            TvGamepadChordDetector.ChordResult.IDLE -> Unit
        }
    }

    @android.annotation.SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val inputOwner = syncSessionInputOwner()
        val eventSources = event.source or (event.device?.sources ?: 0)
        val isFromGamepad = HardwareGamepadBridge.isGamepadSource(eventSources)
        val keyboardType = event.device?.keyboardType ?: KeyCharacterMap.NUMERIC

        // TV remote menu/settings/guide/info keys toggle the 10-foot TV Session Control Overlay in
        // TV mode (including 2.4G USB air-mouse remotes that report KeyCharacterMap.ALPHA).
        if (TvGamepadChordDetector.shouldHandleTvMenuTrigger(
                isTvMode = isTvMode,
                isFromGamepad = isFromGamepad,
                keyCode = event.keyCode,
                keyboardType = keyboardType
            )
        ) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                updateTvSessionControlVisible(!tvSessionControlVisible)
            }
            return true
        }

        // On Android TV, handle non-gamepad remote Back directly (even while mouse pointer capture
        // is armed by a 2.4G air-mouse), and allow holding Esc (~4 repeats) as a fallback for 2.4G
        // air-mouse remotes whose Back key emits KEYCODE_ESCAPE instead of KEYCODE_BACK.
        if (isTvMode && !isFromGamepad) {
            if (event.keyCode == KeyEvent.KEYCODE_BACK) {
                if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                    releaseMousePointerCapture()
                    handleSessionBackPressed()
                }
                return true
            }
            if (event.keyCode == KeyEvent.KEYCODE_ESCAPE &&
                event.action == KeyEvent.ACTION_DOWN &&
                event.repeatCount == 4
            ) {
                updateTvSessionControlVisible(!tvSessionControlVisible)
                return true
            }
        }

        if (isFromGamepad && !HardwareGamepadBridge.isIgnoredSystemKey(event.keyCode)) {
            if (TvGamepadChordDetector.shouldProcessTvGamepadChord(isTvMode, isFromGamepad)) {
                handleTvGamepadChordEvent(event)
            }
            if (inputOwner.allowsRemoteHardwareGamepad) {
                val bridge = hardwareGamepadBridge
                if (bridge != null) {
                    val knownSlot = ensureHardwareGamepadPreRegistered(event.deviceId, event.device)
                    if (bridge.onKeyEvent(event)) {
                        ensureDiscoveredHardwareGamepadAnnounced(event.deviceId, knownSlot)
                        return true
                    }
                }
            } else if (event.keyCode == KeyEvent.KEYCODE_BUTTON_B) {
                if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                    handleSessionBackPressed()
                }
                return true
            }
        }
        if (isHardwareKeyboardEvent(event)) {
            // Allow hardware keyboard typing directly on the live RFB Lock-Screen overlay.
            if (inputOwner.allowsRfbLiveHardwareKeyboard(rfbConnected)) {
                if (event.action == KeyEvent.ACTION_DOWN) {
                    val keysym = HardwareInputMapper.mapHardwareKeyToRfbKeysym(
                        keyCode = event.keyCode,
                        unicodeChar = event.unicodeChar
                    )
                    if (keysym != null) {
                        rfbClient.sendKeyTap(keysym)
                        return true
                    }
                } else if (event.action == KeyEvent.ACTION_UP) {
                    val keysym = HardwareInputMapper.mapHardwareKeyToRfbKeysym(
                        keyCode = event.keyCode,
                        unicodeChar = event.unicodeChar
                    )
                    if (keysym != null) return true
                }
            }

            if (inputOwner.allowsRemoteHardwareKeyboard) {
                // Allow Ctrl+Alt+G to release captured mouse pointer back to Android.
                if (event.action == KeyEvent.ACTION_DOWN &&
                    event.keyCode == KeyEvent.KEYCODE_G &&
                    (event.metaState and KeyEvent.META_CTRL_ON) != 0 &&
                    (event.metaState and KeyEvent.META_ALT_ON) != 0
                ) {
                    releaseMousePointerCapture()
                    showToast(getString(R.string.session_mouse_lock_released), 1400L)
                    return true
                }

                // Allow hardware keyboards to compose CJK through Android IME when composing or IME-focused.
                val snap = sessionStore.current
                val delegateToIme = HardwareInputMapper.shouldDelegateToImeForCjk(
                    keyCode = event.keyCode,
                    metaState = event.metaState,
                    imeComposingActive = composingPreview.isNotEmpty() || imeProxyView?.isComposing() == true,
                    imeFocusActive = snap.imeVisible && imeProxyView?.hasFocus() == true
                )
                if (delegateToIme) {
                    return super.dispatchKeyEvent(event)
                }

                val action = event.action
                if (action == KeyEvent.ACTION_DOWN || action == KeyEvent.ACTION_UP) {
                    val mapped = HardwareInputMapper.mapHardwareKey(
                        keyCode = event.keyCode,
                        metaState = event.metaState,
                        hostOs = snap.hostOs,
                        swapCtrlAndCmd = snap.swapCtrlAndCmd
                    )
                    if (mapped != null) {
                        if (mapped.isModifierOnly && action == KeyEvent.ACTION_DOWN && event.repeatCount > 0) {
                            return true
                        }
                        inputDispatcher?.flushNow()
                        val isDown = action == KeyEvent.ACTION_DOWN
                        heldHardwareInput.onKeyEvent(mapped.macKeycode, down = isDown)
                        markRemoteInputActivity()
                        client.sendKey(mapped.macKeycode, mapped.modifiers, isDown)
                        return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        val inputOwner = syncSessionInputOwner()
        val eventSources = event.source or (event.device?.sources ?: 0)
        if (HardwareGamepadBridge.isGamepadSource(eventSources) && inputOwner.allowsRemoteHardwareGamepad) {
            val bridge = hardwareGamepadBridge
            if (bridge != null) {
                val knownSlot = ensureHardwareGamepadPreRegistered(event.deviceId, event.device)
                if (bridge.onGenericMotionEvent(event)) {
                    ensureDiscoveredHardwareGamepadAnnounced(event.deviceId, knownSlot)
                    return true
                }
            }
        }
        val root = videoRootContainer
        if (inputOwner.allowsRemoteHardwareMouse && root != null) {
            val viewport = activeVideoViewport(root)
            if (viewport.isValid) {
                root.getLocationInWindow(videoRootLocation)
                val localX = event.x - videoRootLocation[0]
                val localY = event.y - videoRootLocation[1]
                val (nx, ny) = viewport.mapTouchToNormalized(localX, localY)

                val isStylus = event.pointerCount > 0 &&
                    StylusTiltConverter.isStylusToolType(event.getToolType(0))
                if (isStylus) {
                    maybeRequestUnbufferedDispatch(root, event)
                    when (event.actionMasked) {
                        MotionEvent.ACTION_HOVER_ENTER,
                        MotionEvent.ACTION_HOVER_MOVE,
                        MotionEvent.ACTION_HOVER_EXIT -> {
                            val isHover = event.actionMasked != MotionEvent.ACTION_HOVER_EXIT
                            val isEraser = event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER
                            val barrelMask = MotionEvent.BUTTON_STYLUS_PRIMARY or
                                MotionEvent.BUTTON_STYLUS_SECONDARY or
                                MotionEvent.BUTTON_SECONDARY
                            val isBarrel = (event.buttonState and barrelMask) != 0
                            val (tiltX, tiltY) = StylusTiltConverter.computeNormalizedTilt(
                                tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT),
                                orientationRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
                            )
                            val flags = StylusTiltConverter.buildFlags(
                                isContact = false,
                                isHover = isHover,
                                isBarrelPressed = isBarrel,
                                isEraser = isEraser
                            )
                            val dispatcher = inputDispatcher
                            val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                            val immediate = event.actionMasked != MotionEvent.ACTION_HOVER_MOVE
                            trackedCursorXNorm = nx.coerceIn(0f, 1f)
                            trackedCursorYNorm = ny.coerceIn(0f, 1f)
                            lastFocusYNorm = trackedCursorYNorm
                            videoCursorOverlay?.applyLocalPosition(nx, ny, directSeq)
                            if (dispatcher != null) {
                                dispatcher.enqueueStylus(nx, ny, 0f, tiltX, tiltY, flags, immediate, 0)
                            } else {
                                markRemoteInputActivity()
                                client.sendFastStylus(nx, ny, 0f, tiltX, tiltY, flags, directSeq)
                            }
                            return true
                        }
                    }
                }

                val isPointer = event.isFromSource(InputDevice.SOURCE_MOUSE) ||
                    (event.source and InputDevice.SOURCE_CLASS_POINTER) == InputDevice.SOURCE_CLASS_POINTER
                if (isPointer) {
                    when (event.actionMasked) {
                        MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_HOVER_ENTER -> {
                            val dispatcher = inputDispatcher
                            val directSeq = if (dispatcher == null) nextPointerInputSeq() else 0
                            trackedCursorXNorm = nx.coerceIn(0f, 1f)
                            trackedCursorYNorm = ny.coerceIn(0f, 1f)
                            lastFocusYNorm = trackedCursorYNorm
                            videoCursorOverlay?.applyLocalPosition(nx, ny, directSeq)
                            if (dispatcher != null) {
                                dispatcher.enqueuePointerMove(nx, ny, 0)
                            } else {
                                markRemoteInputActivity()
                                client.sendFastPointerMove(nx, ny, directSeq)
                            }
                            return true
                        }
                        MotionEvent.ACTION_SCROLL -> {
                            val vScroll = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                            val hScroll = event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                            if (vScroll != 0f || hScroll != 0f) {
                                inputDispatcher?.enqueueScroll(nx, ny, -hScroll * 48f, vScroll * 48f, "Changed")
                                    ?: run {
                                        markRemoteInputActivity()
                                        client.sendFastScroll(nx, ny, -hScroll * 48f, vScroll * 48f, "Changed")
                                    }
                            }
                            return true
                        }
                        MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                            val button = HardwareInputMapper.mapMouseActionButton(event.actionButton)
                            if (button != null) {
                                inputDispatcher?.flushNow()
                                val down = event.actionMasked == MotionEvent.ACTION_BUTTON_PRESS
                                if (down) {
                                    trackedCursorXNorm = nx.coerceIn(0f, 1f)
                                    trackedCursorYNorm = ny.coerceIn(0f, 1f)
                                    lastFocusYNorm = trackedCursorYNorm
                                    videoCursorOverlay?.applyLocalPosition(
                                        nx,
                                        ny,
                                        inputSeq = 0,
                                        expectCausalSeq = false
                                    )
                                }
                                heldHardwareInput.onMouseButtonEvent(button, down = down, useCurrentPos = false)
                                markRemoteInputActivity()
                                client.sendPointerButton(nx, ny, button, down, false)
                                return true
                            }
                        }
                    }
                }
            }
        }
        return super.onGenericMotionEvent(event)
    }

    private fun toggleVoiceInput() {
        if (sessionStore.current.isListeningVoice) {
            speechRecognizer?.stopListening()
            sessionStore.setListeningVoice(false)
            return
        }
        if (!SpeechRecognizer.isRecognitionAvailable(this)) {
            voiceDraftGuard.openManualDraft()
            sessionStore.setVoiceCapsuleText("")
            showToast(getString(R.string.session_no_speech_service), 2200L)
            return
        }
        val hasAudioPermission = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (!hasAudioPermission) {
            pendingMicPermissionStart = false
            recordAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        startVoiceRecognitionInternal()
    }

    private fun startVoiceRecognitionInternal() {
        val sr = speechRecognizer ?: SpeechRecognizer.createSpeechRecognizer(this).also {
            speechRecognizer = it
        }
        val draftGeneration = voiceDraftGuard.beginListeningSession()
        sr.setRecognitionListener(object : RecognitionListener {
            override fun onReadyForSpeech(params: Bundle?) {
                if (voiceDraftGuard.isSessionActive && voiceDraftGuard.generation == draftGeneration) {
                    sessionStore.setListeningVoice(true)
                }
            }
            override fun onBeginningOfSpeech() {}
            override fun onRmsChanged(rmsdB: Float) {}
            override fun onBufferReceived(buffer: ByteArray?) {}
            override fun onEndOfSpeech() { sessionStore.setListeningVoice(false) }
            override fun onError(error: Int) { sessionStore.setListeningVoice(false) }
            override fun onResults(results: Bundle?) {
                sessionStore.setListeningVoice(false)
                val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                if (!text.isNullOrBlank() && voiceDraftGuard.shouldAcceptAsrCallback(draftGeneration)) {
                    sessionStore.setVoiceCapsuleText(text)
                }
            }
            override fun onPartialResults(partialResults: Bundle?) {
                val text = partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                if (!text.isNullOrBlank() && voiceDraftGuard.shouldAcceptAsrCallback(draftGeneration)) {
                    sessionStore.setVoiceCapsuleText(text)
                }
            }
            override fun onEvent(eventType: Int, params: Bundle?) {}
        })
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
        }
        sr.startListening(intent)
    }

    // MARK: - Per-slot VelaNativeCallback handlers (called from Rust QUIC tokio threads)

    private fun onSlotConnected(hostId: String, generation: Int, remoteAddr: String, fingerprintHex: String) {
        if (!isCurrentSlotGeneration(hostId, generation)) return
        android.util.Log.i("Vela", "onConnected host=$hostId gen=$generation remote=$remoteAddr")
        VelaDiagnosticLog.i("Session", "onConnected host=$hostId gen=$generation remote=$remoteAddr")
        mainHandler.post {
            val slot = sessionHub.getSlot(hostId) ?: return@post
            if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                return@post
            }
            val slotClient = slot.effectiveNativeClient() ?: return@post
            val isActive = sessionHub.isActive(hostId)
            slotReconnectRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }

            val (cw, ch) = currentContainerSize()
            val snap = sessionStore.current
            val spec = resolveConnectDisplaySpec(
                deviceSpec = currentTargetDisplaySpec(),
                orientationLocked = snap.orientationLocked && !snap.virtualDisplayResolutionMode.isFixedOrCustom,
                lockedIsPortrait = snap.isPortrait,
                lastSyncedVirtualSpec = slot.lastSyncedVirtualSpec
            )
            val preserveHandoffFrame = slot.lastDisconnectWasSessionHandoff
            if (isActive) {
                ndkFallbackLatchedForConnection = false
                helloAckedForCurrentConn = false
                cancelFirstFrameWatchdog()
                if (!preserveHandoffFrame) {
                    presenter?.resetFirstFrameNotification()
                }
                lastSentContainerW = cw
                lastSentContainerH = ch
                lastSentDisplayW = spec.pixelWidth
                lastSentDisplayH = spec.pixelHeight
                lastSentPortrait = spec.isPortrait
            }

            // Transition slot into HANDSHAKING (`isConnected == false`) and pre-attach the active
            // `SurfaceView` BEFORE sending `Hello` so Frame #0 IDR cannot race ahead of surface attach
            // on fast LAN/USB links. Zero control packets (no VideoStreamControl / RequestKeyframe /
            // AudioControl) are emitted before `HelloAck`, guaranteeing `Hello` is strictly message #1.
            val wasReconnect = slot.hasConnectedOnce || slot.status == HostSlotStatus.RECONNECTING
            val pathKind = ConnectionPathClassifier.classify(remoteAddr)
            val connectedLabel = if (wasReconnect) {
                getString(R.string.session_auto_reconnected_format, pathKind.label)
            } else {
                getString(R.string.session_connected_path_format, pathKind.label)
            }
            sessionHub.onSlotConnected(
                hostId = hostId,
                remoteAddr = remoteAddr,
                connectedLabel = connectedLabel,
                currentSurface = null,
                attachSurfaceIfActive = false,
                connectGeneration = generation
            )
            // Seamless transport roaming (e.g. 5G -> Wi-Fi) supersedes the old generation without
            // running onSlotDisconnected; wipe stale RTT and cursor prediction hold immediately so
            // the new path never inherits 5G's long cursor hold window.
            slot.rttMs = 0f
            if (isActive) {
                videoCursorOverlay?.resetLocalPredictionHold()
                videoCursorOverlay?.updateTransportRttMs(
                    when (pathKind) {
                        ConnectionPathKind.P2P_RELAY -> 250L
                        ConnectionPathKind.TAILSCALE_DIRECT,
                        ConnectionPathKind.P2P_DIRECT,
                        ConnectionPathKind.REMOTE_DIRECT -> 60L
                        ConnectionPathKind.USB_WIRED,
                        ConnectionPathKind.LAN_DIRECT -> 0L
                    }
                )
                sessionStore.onTransportConnected(
                    remoteAddr = remoteAddr,
                    statusText = getString(R.string.session_handshaking),
                    preserveFrameForHandoff = preserveHandoffFrame
                )
                sessionStore.setPortrait(spec.isPortrait)
                if (!sessionHub.isActivityInBackground) {
                    videoDecodeRoute.activeSurface?.takeIf { it.isValid }?.let { surface ->
                        attachActiveVideoSurface(surface, allowKeyframeRequest = false)
                    }
                }
            }

            val clientId = VelaNativeClient.getClientFingerprint()
            val sent = slotClient.sendHello(
                clientName = "${Build.MANUFACTURER} ${Build.MODEL}",
                width = spec.pixelWidth,
                height = spec.pixelHeight,
                scale = spec.scale,
                portrait = spec.isPortrait,
                hevc = true,
                pairingToken = slot.spec.pairingToken.ifBlank { null },
                clientId = clientId
            )
            if (sent) {
                sessionHub.recordSyncedVirtualSpec(
                    hostId = hostId,
                    spec = VirtualDisplayOrientationSpec(
                        isPortrait = spec.isPortrait,
                        pixelWidth = spec.pixelWidth,
                        pixelHeight = spec.pixelHeight,
                        scale = spec.scale
                    )
                )
            }
            android.util.Log.i(
                "Vela",
                "sendHello host=$hostId gen=$generation ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait} form=${spec.formFactor} token=${slot.spec.pairingToken.isNotBlank()} ok=$sent"
            )
            VelaDiagnosticLog.i(
                "Session",
                "Hello sent host=$hostId gen=$generation ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait} form=${spec.formFactor} hasToken=${slot.spec.pairingToken.isNotBlank()} ok=$sent"
            )

            if (!sessionHub.isActivityInBackground) {
                acquireLowLatencyWifiLock()
            }

            lifecycleScope.launch(Dispatchers.IO) {
                slotClient.setDownloadDir(resolveDownloadDir().absolutePath)
            }

            // Snapshot pre-update LAN IP & fingerprint BEFORE mutating `slot.spec` so TOFU vault
            // migration migrates the original `lan:<oldIp>` key even when an ephemeral mDNS hint
            // resolves to a new LAN IP on first connect.
            val previousLanIp = slot.spec.lanIp
            val previousFingerprint = slot.spec.fingerprint

            // Persist mTLS-verified direct LAN IP ONLY after QUIC certificate pinning succeeded
            // (never from unauthenticated mDNS) and refresh RFB candidates prioritizing verified IP.
            val verifiedLanIp = extractVerifiedLanIpForPersistence(remoteAddr, previousLanIp)
            if (verifiedLanIp != null) {
                slot.spec = slot.spec.copy(lanIp = verifiedLanIp, ephemeralLanHints = emptyList())
                if (isActive) {
                    connectLanIp = verifiedLanIp
                    connectCandidates = slot.spec.connectEndpoints
                }
                lifecycleScope.launch(Dispatchers.IO) {
                    VelaHostStore.updateHostMetadata(
                        context = this@SessionActivity,
                        hostId = hostId.ifBlank { null },
                        lanIp = verifiedLanIp
                    )
                }
            }
            if (isActive) {
                rfbCandidates = VelaRfbClient.buildRfbEndpoints(
                    lanIp = slot.spec.lanIp,
                    remoteIp = slot.spec.remoteIp,
                    verifiedConnectedAddr = slot.connectedAddr
                )
            }

            // Persist TOFU fingerprint & migrate any pre-TOFU `lan:<oldIp>` biometric vault entry cleanly
            val migrationKeys = resolveTofuVaultMigrationKeys(
                previousFingerprint = previousFingerprint,
                previousLanIp = previousLanIp,
                remoteIp = slot.spec.remoteIp,
                hostName = slot.spec.hostName,
                newFingerprintHex = fingerprintHex,
                updatedLanIp = slot.spec.lanIp
            )
            if (migrationKeys != null) {
                val (previousVaultKey, newVaultKey) = migrationKeys
                slot.spec = slot.spec.copy(fingerprint = fingerprintHex)
                if (isActive) {
                    connectPinnedFp = fingerprintHex
                }
                lifecycleScope.launch(Dispatchers.IO) {
                    VelaHostStore.updateHostMetadata(
                        context = this@SessionActivity,
                        hostId = hostId.ifBlank { null },
                        fingerprint = fingerprintHex
                    )
                    VelaCredentialVault.migrateHostKey(
                        context = this@SessionActivity,
                        oldHostKey = previousVaultKey,
                        newHostKey = newVaultKey
                    )
                    if (isActiveSlotGeneration(hostId, generation)) {
                        refreshBiometricVaultState()
                    }
                }
            } else if (isActive) {
                refreshBiometricVaultState()
            }

            refreshHostSummaries()
        }
    }

    private fun onSlotDisconnected(slot: HostSessionSlot<Surface>, generation: Int, reason: String) {
        if (!SlotGenerationGate.isCurrent(slot, generation)) return
        val hostId = slot.hostId
        android.util.Log.w("Vela", "onDisconnected host=$hostId gen=$generation reason=$reason")
        VelaDiagnosticLog.w("Session", "onDisconnected host=$hostId gen=$generation reason=$reason")
        mainHandler.post {
            // Reopening the same host creates a fresh slot whose generation can start at 1 again.
            if (sessionHub.getSlot(hostId) !== slot || !SlotGenerationGate.isCurrent(slot, generation) ||
                intentionalDisconnect || isDestroyed || isFinishing
            ) return@post
            val standby = activeStandbyRoam
            if (standby != null &&
                standby.hostId == hostId &&
                standby.baseGeneration == generation &&
                !standby.cancelled.get()
            ) {
                // The host closed the previous session because our Make-Before-Break standby
                // connection was accepted; hold UI & SurfaceView steady until standby finishes
                // HelloAck + first keyframe cutover (or fails over cleanly on timeout/error).
                standby.oldSessionClosedDuringDial = true
                VelaDiagnosticLog.i(
                    "Session",
                    "Old session closed during Make-Before-Break standby dial attempt=${standby.attemptId} host=$hostId; holding for cutover"
                )
                return@post
            }
            val isActive = sessionHub.isActive(hostId)
            val disconnectKind = slot.consumeDisconnectKind(reason, SystemClock.elapsedRealtime())
            val isAuthRejected = disconnectKind == SessionDisconnectClassifier.DisconnectReasonKind.AUTH_REJECTED
            val canRetry = !slot.reconnectBackoff.isCancelled
            val isSessionHandoff = canRetry &&
                disconnectKind == SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF
            val authMsg = when {
                isAuthRejected -> SessionDisconnectClassifier.formatAuthRejectedMessage(
                    reason = reason,
                    hadPairingToken = slot.spec.pairingToken.isNotBlank()
                )
                isSessionHandoff -> if (WindowsLockUnlockPolicy.isWindowsHost(slot.spec.hostOs)) {
                    getString(R.string.session_switching_win_desktop)
                } else {
                    getString(R.string.session_switching_desktop)
                }
                else -> getString(R.string.session_disconnected)
            }
            // Snapshot before onSlotDisconnected clears the address. Only this generation's
            // scheduled redial inherits it, never a manual retry or a network change.
            val handoffAddr = slot.connectedAddr.takeIf {
                isSessionHandoff && WindowsLockUnlockPolicy.isWindowsHost(slot.spec.hostOs) &&
                    SessionDisconnectClassifier.isSessionHandoff(reason)
            }
            slot.lastDisconnectWasSessionHandoff = isSessionHandoff
            if (isSessionHandoff && slot.reconnectBackoff.mode != ReconnectBackoff.ReconnectMode.SESSION_HANDOFF) {
                slot.reconnectBackoff.resetForMode(ReconnectBackoff.ReconnectMode.SESSION_HANDOFF)
            }
            sessionHub.onSlotDisconnected(
                hostId = hostId,
                authRejected = isAuthRejected,
                statusText = authMsg,
                connectGeneration = generation
            )
            thumbnailBudgeter.invalidateHost(hostId)
            clearPendingDisplaySwitch(hostId)
            displayThumbnailWarmupRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
            clearInterruptedFileTransfers(hostId)

            if (isActive) {
                ndkFallbackLatchedForConnection = false
                helloAckedForCurrentConn = false
                syncActiveRemoteDisplayGeometry(null)
                resetRemoteInputActivity()
                cancelFirstFrameWatchdog()
                clearSwitchTransitionPreview()
                clearRotationTransition()
                clearSurfaceResumeCover()
                clearLockStateForActiveHost()
                heldHardwareInput.clear()
                gestureEngine?.cancelActiveGestures()
                modifierAnchorActive = false
                gamepadRumbleEngine?.stopAll()
                disconnectAllActiveGamepads(sendDisconnectControl = false)
                cancelResumeProbeTimeout()
                backgroundResumeProbe.reset()
                unbindDirectAaudioSink()
                audioPlayer?.resetStream()
                focusNoticeDismissRunnable?.let { mainHandler.removeCallbacks(it) }
                focusNoticeDismissRunnable = null
                runCatching { speechRecognizer?.cancel() }
                stopClientMicCapture(notifyHost = false)
                stopTelemetryPingLoop()
                stopNdkTelemetryPolling()
                clearPendingCursorDecodes()
                if (!isSessionHandoff) {
                    presenter?.resetFirstFrameNotification()
                    presenter?.clearStillOverlay()
                }
                if (videoDecodeRoute.onDisconnected()) {
                    slot.transport.detachVideoSurface()
                }
                videoCursorOverlay?.clearShapes()
                clipboardBridge?.stop()
                syncPresenterTransitionActive()
            }

            if (isAuthRejected) {
                thumbnailBudgeter.invalidateHost(hostId)
                persistHostMetadataAsync(
                    hostId = hostId,
                    lastSessionOutcome = HomeHostHierarchy.OUTCOME_AUTH_REJECTED
                )
                slotReconnectRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
                slot.reconnectBackoff.cancel()
                if (isActive) {
                    sessionStore.onAuthRejected(authMsg)
                }
                refreshHostSummaries()
                updateForegroundServiceNotification()
                ensureStandbyKeepaliveLoop()
                return@post
            }

            if (isActive) {
                sessionStore.onDisconnected(preserveFrameForHandoff = isSessionHandoff)
                updateCanvasSystemGestureExclusion()
            }
            if (canRetry && slot.status != HostSlotStatus.RECONNECTING) {
                scheduleAutoReconnectForSlot(
                    hostId,
                    immediateFirstAttempt = isSessionHandoff && reason == "unlock probe timeout",
                    handoffAddr = handoffAddr
                )
            }
            refreshHostSummaries()
            updateForegroundServiceNotification()
            ensureStandbyKeepaliveLoop()
        }
    }

    private fun onSlotError(hostId: String, generation: Int, error: String) {
        if (!isCurrentSlotGeneration(hostId, generation)) return
        android.util.Log.e("Vela", "onError host=$hostId gen=$generation error=$error")
        VelaDiagnosticLog.w("Session", "onError host=$hostId gen=$generation error=$error")
        mainHandler.post {
            val slot = sessionHub.getSlot(hostId) ?: return@post
            if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                return@post
            }
            val isActive = sessionHub.isActive(hostId)
            thumbnailBudgeter.invalidateHost(hostId)
            clearPendingDisplaySwitch(hostId)
            slot.isTransportConnected = false
            slot.helloAcked = false
            slot.lastError = error
            slot.hasFirstFrame = false
            slot.remoteLocked = false
            displayThumbnailWarmupRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
            clearInterruptedFileTransfers(hostId)
            val usbOnlyMode = VelaAppPrefs.getUsbTransportMode(this@SessionActivity) == UsbTransportMode.USB_ONLY
            val displayError = if (usbOnlyMode) {
                UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage(error)
            } else {
                error
            }
            if (slot.status != HostSlotStatus.RECONNECTING) {
                slot.status = HostSlotStatus.DISCONNECTED
                slot.statusText = if (usbOnlyMode) displayError else getString(R.string.session_connect_error_format, error)
            }
            sessionHub.detachSurfaceForSlot(hostId)
            if (isActive) {
                ndkFallbackLatchedForConnection = false
                helloAckedForCurrentConn = false
                syncActiveRemoteDisplayGeometry(null)
                resetRemoteInputActivity()
                cancelFirstFrameWatchdog()
                clearSwitchTransitionPreview()
                clearRotationTransition()
                clearSurfaceResumeCover()
                clearLockStateForActiveHost()
                heldHardwareInput.clear()
                gestureEngine?.cancelActiveGestures()
                modifierAnchorActive = false
                gamepadRumbleEngine?.stopAll()
                disconnectAllActiveGamepads(sendDisconnectControl = false)
                cancelResumeProbeTimeout()
                backgroundResumeProbe.reset()
                unbindDirectAaudioSink()
                audioPlayer?.resetStream()
                focusNoticeDismissRunnable?.let { mainHandler.removeCallbacks(it) }
                focusNoticeDismissRunnable = null
                runCatching { speechRecognizer?.cancel() }
                stopClientMicCapture(notifyHost = false)
                stopTelemetryPingLoop()
                stopNdkTelemetryPolling()
                clearPendingCursorDecodes()
                val preserveHandoff = slot.lastDisconnectWasSessionHandoff &&
                    (slot.status == HostSlotStatus.RECONNECTING || sessionStore.current.isSessionHandoffReconnecting)
                if (!preserveHandoff) {
                    presenter?.resetFirstFrameNotification()
                    presenter?.clearStillOverlay()
                }
                sessionStore.onConnectionError(displayError)
                syncPresenterTransitionActive()
                updateCanvasSystemGestureExclusion()
                if (launchPreviewBitmap == null) {
                    launchPreviewBitmap = previewThumbnails["host:$hostId"]
                    if (launchPreviewBitmap == null) {
                        loadLaunchPreviewSnapshotAsync(hostId)
                    }
                }
                videoDecodeRoute.onDisconnected()
                videoCursorOverlay?.clearShapes()
                clipboardBridge?.stop()
            }
            refreshHostSummaries()
            updateForegroundServiceNotification()
        }
    }

    private fun onSlotControlJson(hostId: String, generation: Int, json: String) {
        if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) return
        sessionHub.getSlot(hostId)?.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        // Detect heavy Base64-bearing messages in O(1) on the background tokio callback thread
        // BEFORE constructing JSONObject(json) so multi-hundred-KB payloads never touch Main.
        ControlMessageRouter.route(
            json = json,
            onHeavyOffMain = { kind, rawJson ->
                handleHeavySlotControlJsonOffMain(hostId, generation, kind, rawJson)
            },
            onLightMain = { rawJson ->
                mainHandler.post {
                    handleLightSlotControlJsonOnMain(hostId, generation, rawJson)
                }
            }
        )
    }

    private fun handleHeavySlotControlJsonOffMain(
        hostId: String,
        generation: Int,
        kind: HeavyControlMessageKind,
        json: String
    ) {
        if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
            return
        }
        lifecycleScope.launch(Dispatchers.Default) {
            if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                return@launch
            }
            try {
                when (kind) {
                    HeavyControlMessageKind.DISPLAY_THUMBNAILS -> {
                        val tag = thumbnailBudgeter.resolveIncomingTag(
                            hostId = hostId,
                            connectGeneration = generation,
                            kind = ThumbnailKind.DISPLAY_PREVIEW,
                            allowUnsolicited = true
                        ) ?: return@launch
                        val budget = activeDisplayThumbnailBudgets[hostId]
                            ?: ThumbnailRequestBudget(
                                maxItems = ThumbnailRequestBudgeter.MAX_DISPLAY_ITEMS,
                                maxWidth = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX,
                                maxHeight = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX,
                                maxTotalEncodedBytes = ThumbnailRequestBudgeter.MAX_DISPLAY_RESPONSE_ENCODED_BYTES,
                                maxSingleEntryEncodedBytes = ThumbnailRequestBudgeter.MAX_SINGLE_DISPLAY_ENCODED_BYTES
                            )
                        val entries = HeavyControlPayloadParser.parseDisplayThumbnails(json, budget)
                        if (entries.isEmpty()) return@launch
                        val activeDisplayForSlot = sessionHub.getSlot(hostId)?.activeDisplayId.orEmpty()
                        val decoded = LinkedHashMap<String, Pair<ImageBitmap, Long>>(entries.size + 1)
                        var hostFallback: Pair<ImageBitmap, Long>? = null
                        for (entry in entries) {
                            if (!isCurrentSlotGeneration(hostId, generation) || isDestroyed || isFinishing) {
                                return@launch
                            }
                            try {
                                val bytes = Base64.decode(entry.jpegBase64, Base64.DEFAULT)
                                val sampled = decodeSampledBitmapBytes(bytes, budget.maxWidth, budget.maxHeight)
                                if (sampled != null) {
                                    decoded["display:$hostId:${entry.displayId}"] = sampled
                                    if (hostFallback == null) {
                                        hostFallback = sampled
                                    }
                                    if (entry.displayId == activeDisplayForSlot) {
                                        decoded["host:$hostId"] = sampled
                                    }
                                }
                            } catch (_: Throwable) {
                            }
                        }
                        if (!decoded.containsKey("host:$hostId") && hostFallback != null) {
                            decoded["host:$hostId"] = hostFallback
                        }
                        if (decoded.isEmpty() || isDestroyed || isFinishing) return@launch
                        withContext(Dispatchers.Main) {
                            if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                            val inserted = displayPreviewCache.putAllIfValid(decoded) {
                                val liveSlot = sessionHub.getSlot(hostId)
                                liveSlot != null &&
                                    !liveSlot.intentionalDisconnect &&
                                    thumbnailBudgeter.isResponseValid(
                                        tag = tag,
                                        activeHostId = sessionHub.activeHostId,
                                        currentSlotGeneration = liveSlot.connectGeneration,
                                        requireActiveHost = false
                                    )
                            }
                            if (inserted > 0) {
                                previewThumbnails = displayPreviewCache.snapshot()
                            }
                        }
                    }

                    HeavyControlMessageKind.WINDOW_THUMBNAILS -> {
                        if (!isActiveSlotGeneration(hostId, generation)) return@launch
                        val tag = thumbnailBudgeter.resolveIncomingTag(
                            hostId = hostId,
                            connectGeneration = generation,
                            kind = ThumbnailKind.WINDOW_THUMBNAIL,
                            allowUnsolicited = true
                        ) ?: return@launch
                        val budget = activeWindowThumbnailBudget
                            ?: ThumbnailRequestBudget(
                                maxItems = ThumbnailRequestBudgeter.MAX_WINDOW_ITEMS,
                                maxWidth = ThumbnailRequestBudgeter.DEFAULT_WINDOW_THUMB_WIDTH_PX,
                                maxHeight = ThumbnailRequestBudgeter.DEFAULT_WINDOW_THUMB_HEIGHT_PX,
                                maxTotalEncodedBytes = ThumbnailRequestBudgeter.MAX_WINDOW_RESPONSE_ENCODED_BYTES,
                                maxSingleEntryEncodedBytes = ThumbnailRequestBudgeter.MAX_SINGLE_WINDOW_ENCODED_BYTES
                            )
                        val entries = HeavyControlPayloadParser.parseWindowThumbnails(json, budget)
                        if (entries.isEmpty()) return@launch
                        val decoded = LinkedHashMap<Int, Pair<ImageBitmap, Long>>(entries.size)
                        for (entry in entries) {
                            if (!isActiveSlotGeneration(hostId, generation) || isDestroyed || isFinishing) {
                                return@launch
                            }
                            try {
                                val bytes = Base64.decode(entry.jpegBase64, Base64.DEFAULT)
                                val sampled = decodeSampledBitmapBytes(bytes, budget.maxWidth, budget.maxHeight)
                                if (sampled != null) {
                                    decoded[entry.windowId] = sampled
                                }
                            } catch (_: Throwable) {
                            }
                        }
                        if (decoded.isEmpty() || isDestroyed || isFinishing) return@launch
                        withContext(Dispatchers.Main) {
                            if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                            val inserted = windowThumbnailCache.putAllIfValid(decoded) {
                                val liveSlot = sessionHub.getSlot(hostId)
                                liveSlot != null &&
                                    !liveSlot.intentionalDisconnect &&
                                    thumbnailBudgeter.isResponseValid(
                                        tag = tag,
                                        activeHostId = sessionHub.activeHostId,
                                        currentSlotGeneration = liveSlot.connectGeneration,
                                        requireActiveHost = true
                                    )
                            }
                            if (inserted > 0) {
                                windowThumbnails = windowThumbnailCache.snapshot()
                            }
                        }
                    }

                    HeavyControlMessageKind.APP_ICONS -> {
                        if (!isActiveSlotGeneration(hostId, generation)) return@launch
                        val planned = thumbnailBudgeter.bindAppIconResponseTag(hostId, generation)
                        val entries = HeavyControlPayloadParser.parseAppIcons(json, planned.budget)
                        if (entries.isEmpty()) return@launch
                        val decoded = LinkedHashMap<String, Pair<ImageBitmap, Long>>(entries.size)
                        for (entry in entries) {
                            if (!isActiveSlotGeneration(hostId, generation) || isDestroyed || isFinishing) {
                                return@launch
                            }
                            try {
                                val bytes = Base64.decode(entry.pngBase64, Base64.DEFAULT)
                                val sampled = decodeSampledBitmapBytes(
                                    bytes = bytes,
                                    maxWidth = planned.budget.maxWidth,
                                    maxHeight = planned.budget.maxHeight
                                )
                                if (sampled != null) {
                                    decoded[entry.bundleId] = sampled
                                }
                            } catch (_: Throwable) {
                            }
                        }
                        if (decoded.isEmpty() || isDestroyed || isFinishing) return@launch
                        withContext(Dispatchers.Main) {
                            if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                            val inserted = appIconCache.putAllIfValid(decoded) {
                                val liveSlot = sessionHub.getSlot(hostId)
                                liveSlot != null &&
                                    !liveSlot.intentionalDisconnect &&
                                    thumbnailBudgeter.isResponseValid(
                                        tag = planned.tag,
                                        activeHostId = sessionHub.activeHostId,
                                        currentSlotGeneration = liveSlot.connectGeneration,
                                        requireActiveHost = true
                                    )
                            }
                            if (inserted > 0) {
                                appIcons = appIconCache.snapshot()
                            }
                        }
                    }

                    HeavyControlMessageKind.CLIPBOARD_IMAGE -> {
                        if (!isActiveSlotGeneration(hostId, generation)) return@launch
                        val payload = HeavyControlPayloadParser.parseClipboardImage(json) ?: return@launch
                        if (!isActiveSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                            return@launch
                        }
                        clipboardBridge?.applyRemoteImage(
                            mime = payload.mime,
                            dataBase64 = payload.dataBase64,
                            contentHash = payload.contentHash
                        )
                    }
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun handleLightSlotControlJsonOnMain(hostId: String, generation: Int, json: String) {
            try {
                val slot = sessionHub.getSlot(hostId) ?: return
                if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                    return
                }
                val slotClient = slot.effectiveNativeClient() ?: return
                val isActive = sessionHub.isActive(hostId)
                val root = JSONObject(json)
                when {
                    root.has("HelloAck") -> {
                        val ackResult = sessionHub.onSlotHelloAcked(
                            hostId = hostId,
                            connectGeneration = generation
                        ) ?: return
                        slot.connectedAtMs = SystemClock.uptimeMillis()
                        slot.lastDisconnectWasSessionHandoff = false
                        slot.reconnectBackoff.reset()
                        persistHostMetadataAsync(
                            hostId = hostId,
                            lastSessionOutcome = HomeHostHierarchy.OUTCOME_OK,
                            markConnectedNow = true
                        )
                        val o = root.getJSONObject("HelloAck")
                        val w = o.optInt("display_width", 0)
                        val h = o.optInt("display_height", 0)
                        val ackScale = o.optInt("scale", 1).coerceIn(1, 4)
                        VelaDiagnosticLog.i(
                            "Session",
                            "HelloAck host=$hostId gen=$generation display=${w}x${h}@${ackScale}x active=${ackResult.isActiveSlot}"
                        )
                        if (w > 0 && h > 0) {
                            slot.remoteVideoWidth = w
                            slot.remoteVideoHeight = h
                        }
                        slot.remoteScale = ackScale
                        hostSupportsMediaCapsV2.remove(hostId)
                        hostNegotiatedColorRange.remove(hostId)
                        sendCurrentClientCapabilities(slotClient)
                        slotClient.sendProtocolExtensionCapabilities(
                            version = VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5,
                            supportsDesktopStateV2 = true,
                            supportsDisplayGeometryV2 = true
                        )
                        val snap = sessionStore.current
                        val colorMode = snap.videoColorMode
                        val targetRefreshHz = effectiveTargetRefreshHz()
                        syncPreferencesAfterHelloAck(
                            colorMode = colorMode,
                            targetRefreshHz = targetRefreshHz,
                            displayPlacement = snap.displayPlacement,
                            sendVideoQuality = { mode -> slotClient.sendVideoQuality(mode) },
                            sendRefreshRate = { hz -> slotClient.sendRefreshRate(hz) },
                            sendDisplayPlacement = { placement -> slotClient.sendDisplayPlacement(placement) }
                        )
                        if (ackResult.isActiveSlot) {
                            helloAckedForCurrentConn = true
                            hasConnectedOnce = true
                            resetRemoteInputActivity()
                            sessionStore.onConnected(
                                remoteAddr = slot.connectedAddr,
                                connectedLabel = ackResult.connectedLabel
                            )
                            audioPlayer?.setMuted(
                                shouldMuteLocalAudioPlayer(
                                    isActivityInBackground = sessionHub.isActivityInBackground,
                                    slotAudioEnabled = slot.audioEnabled
                                )
                            )
                            syncDirectAaudioSinkBinding()
                            syncPresenterTransitionActive()
                            if (VelaAppPrefs.isClipboardSyncEnabled(this@SessionActivity)) {
                                clipboardBridge?.start()
                            }
                            remoteVideoScale = ackScale
                            updateRemoteVideoSize(w, h)
                            val (liveW, liveH) = currentContainerSize()
                            if (liveW > 0 && liveH > 0) {
                                lastSentContainerW = liveW
                                lastSentContainerH = liveH
                                sessionStore.setPortrait(liveH >= liveW)
                            }
                            syncVirtualOrientationForSlotIfNeeded(hostId)
                            applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
                            syncNdkVideoConfig(colorMode = colorMode)
                            syncVideoUltraLowLatencyMode()
                            if (!sessionHub.isActivityInBackground) {
                                videoDecodeRoute.activeSurface?.takeIf { it.isValid }?.let { surface ->
                                    if (!slot.surfaceAttached || !videoDecodeRoute.isBoundTo(surface, hostId, generation)) {
                                        attachActiveVideoSurface(surface, allowKeyframeRequest = true)
                                    } else if (videoDecodeRoute.ndkActive && ndkTelemetryPollJob?.isActive != true) {
                                        startNdkTelemetryPolling()
                                    }
                                }
                            }
                            startTelemetryPingLoopIfNeeded()
                            if (shouldSyncGamepadsToHost(activityForegroundForDirectAudio)) {
                                syncAllActiveGamepadsToHost(slotClient)
                            }
                            showToast(ackResult.connectedLabel, 1800L)
                            val pathKind = ConnectionPathClassifier.classify(slot.connectedAddr)
                            val initialRttHintMs = if (slot.rttMs > 0f) {
                                slot.rttMs.toLong().coerceAtLeast(0L)
                            } else {
                                when (pathKind) {
                                    ConnectionPathKind.P2P_RELAY -> 250L
                                    ConnectionPathKind.TAILSCALE_DIRECT,
                                    ConnectionPathKind.P2P_DIRECT,
                                    ConnectionPathKind.REMOTE_DIRECT -> 60L
                                    ConnectionPathKind.USB_WIRED,
                                    ConnectionPathKind.LAN_DIRECT -> 0L
                                }
                            }
                            videoCursorOverlay?.updateTransportRttMs(initialRttHintMs)
                            mainHandler.postDelayed({
                                if (isActiveSlotGeneration(hostId, generation) &&
                                    sessionStore.current.isConnected &&
                                    !intentionalDisconnect &&
                                    !isDestroyed &&
                                    !isFinishing
                                ) {
                                    showAmbientBadge("${effectiveTargetRefreshHz()}Hz · ${pathKind.label}", 2400L)
                                }
                            }, 2000L)
                            if (!slot.hasFirstFrame && !sessionHub.isActivityInBackground) {
                                scheduleFirstFrameWatchdog(hostId, generation)
                            }
                            updateCanvasSystemGestureExclusion()
                            maybeRequestNotificationPermissionOnce()
                            maybeTriggerAutoBiometricUnlock()
                        }
                        refreshHostSummaries()
                        updateForegroundServiceNotification(fallbackAddr = slot.connectedAddr)
                        ensureStandbyKeepaliveLoop()
                    }
                    root.has("HostCapabilities") -> {
                        val o = root.getJSONObject("HostCapabilities")
                        val resolvedOs = o.optString("host_os").ifBlank { "macos" }
                        val audioSupported = o.optBoolean("audio_supported", false)
                        val p2pEndpointId = o.optString("p2p_endpoint_id", "").trim()
                        val fileTransferSupported = o.optBoolean("file_transfer_supported", false)
                        val previousOs = slot.spec.hostOs.trim().lowercase()
                        val normalizedOs = resolvedOs.trim().lowercase()
                        val previousP2p = slot.spec.p2pEndpointId
                        sessionHub.onHostCapabilities(
                            hostId = hostId,
                            hostOs = resolvedOs,
                            audioSupported = audioSupported,
                            p2pEndpointId = p2pEndpointId,
                            fileTransferSupported = fileTransferSupported
                        )
                        val osChanged = normalizedOs.isNotEmpty() && normalizedOs != previousOs
                        val p2pChanged = p2pEndpointId.isNotEmpty() && p2pEndpointId != previousP2p
                        if (isActive) {
                            syncActiveRemoteDisplayGeometry(slot)
                            sessionStore.onHostCapabilities(
                                hostOs = resolvedOs,
                                audioSupported = audioSupported,
                                p2pEndpointId = p2pEndpointId,
                                fileTransferSupported = fileTransferSupported
                            )
                            if (WindowsLockUnlockPolicy.isWindowsHost(resolvedOs) && showRfbUnlockUi) {
                                stopRfbUnlock(hideUi = true)
                            }
                            if (p2pChanged) {
                                connectP2pEndpointId = p2pEndpointId
                            }
                            if (audioSupported) {
                                audioPlayer?.setMuted(
                                    shouldMuteLocalAudioPlayer(
                                        isActivityInBackground = sessionHub.isActivityInBackground,
                                        slotAudioEnabled = slot.audioEnabled
                                    )
                                )
                                syncDirectAaudioSinkBinding()
                            }
                        }
                        if (osChanged || p2pChanged) {
                            persistHostMetadataAsync(
                                hostId = hostId,
                                p2pEndpointId = if (p2pChanged) p2pEndpointId else null,
                                hostOs = if (osChanged) normalizedOs else null
                            )
                        }
                        refreshHostSummaries()
                    }
                    root.has("HostDirectEndpoints") ||
                        root.optString("type").equals("host_direct_endpoints", ignoreCase = true) -> {
                        val endpointsPayload = HostDirectEndpointsPayload.parse(root)
                        if (endpointsPayload != null) {
                            val nextLan = endpointsPayload.lanIpv4.ifBlank { slot.spec.lanIp }
                            val nextRemote = endpointsPayload.tailscaleIp.ifBlank { slot.spec.remoteIp }
                            val nextIpv6s = endpointsPayload.globalIpv6s
                            val nextPort = if (endpointsPayload.port in 1..65535) endpointsPayload.port else slot.spec.port
                            val changed = nextLan != slot.spec.lanIp ||
                                nextRemote != slot.spec.remoteIp ||
                                nextIpv6s != slot.spec.globalIpv6s ||
                                nextPort != slot.spec.port
                            if (changed) {
                                slot.spec = slot.spec.copy(
                                    lanIp = nextLan,
                                    remoteIp = nextRemote,
                                    globalIpv6s = nextIpv6s,
                                    port = nextPort
                                )
                                if (isActive) {
                                    connectLanIp = nextLan
                                    connectRemoteIp = nextRemote
                                    connectPort = nextPort
                                    connectCandidates = slot.spec.connectEndpoints
                                }
                                persistHostMetadataAsync(
                                    hostId = hostId,
                                    lanIp = endpointsPayload.lanIpv4.takeIf { it.isNotBlank() },
                                    remoteIp = endpointsPayload.tailscaleIp.takeIf { it.isNotBlank() },
                                    globalIpv6s = nextIpv6s,
                                    port = endpointsPayload.port.takeIf { it in 1..65535 }
                                )
                                VelaDiagnosticLog.i(
                                    "Session",
                                    "HostDirectEndpoints host=$hostId lan=$nextLan ts=$nextRemote ipv6s=$nextIpv6s port=$nextPort"
                                )
                            }
                        }
                    }
                    root.has("ProtocolExtensionCapabilities") -> {
                        val o = root.getJSONObject("ProtocolExtensionCapabilities")
                        val caps = SessionControlParser.parseProtocolExtensionCapabilities(o)
                        slot.protocolExtensionVersion = caps.version
                        slot.supportsDesktopStateV2 = caps.supportsDesktopStateV2
                        slot.supportsDisplayGeometryV2 = caps.supportsDisplayGeometryV2
                        slotClient.peerExtVersion = caps.version
                        if (isActive) {
                            activeHostProtocolExtVersion = caps.version
                            activeHostSupportsDesktopStateV2 = caps.supportsDesktopStateV2
                        }
                        val supportsMediaV2 = caps.version >= VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5
                        hostSupportsMediaCapsV2[hostId] = supportsMediaV2
                        if (supportsMediaV2) {
                            syncUnlockedStillOverlayCapability(hostId, slotClient)
                        }
                        VelaDiagnosticLog.i(
                            "Display",
                            "ProtocolExtensionCapabilities host=$hostId v=${caps.version} desktopV2=${caps.supportsDesktopStateV2} geometryV2=${caps.supportsDisplayGeometryV2} mediaV2=$supportsMediaV2"
                        )
                    }
                    root.has("MediaCapabilitiesV2") -> {
                        val o = root.getJSONObject("MediaCapabilitiesV2")
                        val rawRange = if (o.has("color_range") && !o.isNull("color_range")) {
                            o.optString("color_range", "").trim().lowercase()
                        } else {
                            ""
                        }
                        val normalizedRange = when (rawRange) {
                            "full", "pc", "jpeg" -> "full"
                            "limited", "studio", "tv", "mpeg" -> "limited"
                            else -> null
                        }
                        if (normalizedRange != null) {
                            hostNegotiatedColorRange[hostId] = normalizedRange
                            if (isActive) {
                                syncNdkVideoConfig()
                            }
                        }
                        val negotiatedMediaFlags = if (o.has("media_flags") && !o.isNull("media_flags")) {
                            val peerFlags = o.optInt("media_flags", 0)
                            val effective = peerFlags and VelaNativeClient.DEFAULT_MEDIA_FLAGS
                            slotClient.setPeerMediaFlags(effective)
                            effective
                        } else {
                            null
                        }
                        VelaDiagnosticLog.i(
                            "Display",
                            "MediaCapabilitiesV2 host=$hostId colorRange=${normalizedRange ?: "unspecified"} mediaFlags=${negotiatedMediaFlags ?: "legacy"}"
                        )
                    }
                    root.has("DisplayGeometryV2") -> {
                        val o = root.getJSONObject("DisplayGeometryV2")
                        val payload = SessionControlParser.parseDisplayGeometryV2(o)
                        val updated = sessionHub.onDisplayGeometryV2(hostId, payload)
                        if (isActive) {
                            syncActiveRemoteDisplayGeometry(slot)
                        }
                        if (updated) {
                            val g = slot.remoteDisplayGeometry
                            VelaDiagnosticLog.i(
                                "Display",
                                "DisplayGeometryV2 host=$hostId active=${g.activeDisplayId} phys=${g.physicalWidth}x${g.physicalHeight}@${g.dpiPercent}% logical=${g.logicalWidth}x${g.logicalHeight}"
                            )
                        }
                    }
                    root.has("HostDisplaysUpdate") -> {
                        val o = root.getJSONObject("HostDisplaysUpdate")
                        val payload = SessionControlParser.parseHostDisplaysUpdate(o)
                        val prevActiveDisplayId = slot.activeDisplayId
                        val prevPhysW = slot.remoteDisplayGeometry.physicalWidth
                        val prevPhysH = slot.remoteDisplayGeometry.physicalHeight
                        val updateRes = sessionHub.onHostDisplaysUpdate(hostId, payload)
                        if (isActive) {
                            syncActiveRemoteDisplayGeometry(slot)
                        }
                        if (slot.supportsDisplayGeometryV2 &&
                            (slot.activeDisplayId != prevActiveDisplayId ||
                                slot.remoteDisplayGeometry.physicalWidth != prevPhysW ||
                                slot.remoteDisplayGeometry.physicalHeight != prevPhysH)
                        ) {
                            // Request a fresh DisplayGeometryV2 snapshot whenever active display or
                            // virtual display orientation changes so fractional DPI stays authoritative.
                            slotClient.sendProtocolExtensionCapabilities(
                                version = VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5,
                                supportsDesktopStateV2 = true,
                                supportsDisplayGeometryV2 = true
                            )
                        }
                        if (updateRes?.autoSwitchedTarget != null) {
                            android.util.Log.i(
                                "Vela",
                                "Auto-applied saved display target host=$hostId target=${updateRes.autoSwitchedTarget}"
                            )
                        }
                        val resolvedDisplayLabel = slot.displays
                            .firstOrNull { it.id == slot.activeDisplayId }
                            ?.displayLabel
                        if (!resolvedDisplayLabel.isNullOrBlank()) {
                            persistHostMetadataAsync(
                                hostId = hostId,
                                lastDisplayName = resolvedDisplayLabel
                            )
                        }
                        if (isActive) {
                            sessionStore.onHostDisplaysUpdate(
                                displays = slot.displays,
                                activeDisplayId = slot.activeDisplayId,
                                virtualSupported = slot.virtualDisplaySupported
                            )
                            if (HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplaysUpdate(
                                    isActiveSlot = true,
                                    isConnected = slot.isConnected,
                                    hasFirstFrame = slot.hasFirstFrame,
                                    previousActiveDisplayId = prevActiveDisplayId,
                                    incomingActiveDisplayId = payload.activeDisplayId,
                                    hasPendingUserSwitch = pendingDisplaySwitchTracker.current != null,
                                    transitionAlreadyActive = switchTransitionCoordinator.isActive
                                )
                            ) {
                                captureActiveSurfacePreviewAsync(hostId, prevActiveDisplayId)
                                presenter?.resetFirstFrameNotification()
                                armSwitchTransitionPreview(
                                    targetHostId = hostId,
                                    targetGeneration = generation,
                                    kind = SwitchTransitionKind.DISPLAY_SWITCH,
                                    primaryKey = "display:$hostId:${payload.activeDisplayId}",
                                    outgoingFallbackKey = "display:$hostId:$prevActiveDisplayId",
                                    transitionLabel = getString(R.string.session_switching_to_format, resolvedDisplayLabel ?: payload.activeDisplayId)
                                )
                            }
                        }
                        if (isActive && switchTransitionCoordinator.confirmDisplay(
                                hostId, generation, payload.activeDisplayId
                            )
                        ) {
                            // The new screen may already be idle, with its IDR sent before the control update.
                            requestDisplaySwitchOutput()
                        }
                        val switchConfirmation = pendingDisplaySwitchTracker.onHostDisplaysUpdate(
                            hostId = hostId,
                            activeDisplayId = payload.activeDisplayId,
                            displays = payload.displays,
                            nowMs = SystemClock.uptimeMillis()
                        )
                        if (switchConfirmation != null) {
                            pendingDisplaySwitchTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                            pendingDisplaySwitchTimeoutRunnable = null
                            if (isActive) {
                                when (switchConfirmation) {
                                    is DisplaySwitchConfirmation.Confirmed -> {
                                        showAmbientBadge(getString(R.string.session_switched_badge_format, switchConfirmation.resolvedLabel), 1400L)
                                    }
                                    is DisplaySwitchConfirmation.Fallback -> {
                                        ambientBadgeHideRunnable?.let { mainHandler.removeCallbacks(it) }
                                        ambientBadgeHideRunnable = null
                                        sessionStore.setAmbientBadge(null)
                                        clearSwitchTransitionPreview(expectedToken = switchConfirmation.switchToken)
                                        VelaDiagnosticLog.w(
                                            "Display",
                                            "DisplayTargetControl fallback host=$hostId requested=${switchConfirmation.requestedTargetId} active=${switchConfirmation.activeDisplayId} label=${switchConfirmation.resolvedLabel}"
                                        )
                                        if (switchConfirmation.isVirtualDisplayFailure) {
                                            showToast(
                                                getString(R.string.session_virtual_unavailable_kept_format, switchConfirmation.resolvedLabel),
                                                3200L
                                            )
                                        } else {
                                            showToast(
                                                getString(R.string.session_display_unavailable_kept_format, switchConfirmation.resolvedLabel),
                                                2600L
                                            )
                                        }
                                    }
                                }
                            }
                        }
                        refreshHostSummaries()
                        // Restrict automatic HostDisplaysUpdate thumbnail warmup strictly to active
                        // connected slots lacking fresh previews (coalesced per host) with conservative budget.
                        val displayIds = slot.displays.map { it.id }
                        if (shouldAutoWarmupDisplayThumbnails(
                                isActiveSlot = isActive,
                                isConnected = slot.isConnected,
                                supportsV06 = slot.supportsV06Controls,
                                hostId = hostId,
                                displayIds = displayIds,
                                existingPreviewKeys = previewThumbnails.keys
                            )
                        ) {
                            displayThumbnailWarmupRunnables.remove(hostId)?.let { mainHandler.removeCallbacks(it) }
                            val warmup = Runnable {
                                displayThumbnailWarmupRunnables.remove(hostId)
                                val latestSlot = sessionHub.getSlot(hostId) ?: return@Runnable
                                if (!intentionalDisconnect &&
                                    !isDestroyed &&
                                    !isFinishing &&
                                    isCurrentSlotGeneration(hostId, generation) &&
                                    shouldAutoWarmupDisplayThumbnails(
                                        isActiveSlot = sessionHub.isActive(hostId),
                                        isConnected = latestSlot.isConnected,
                                        supportsV06 = latestSlot.supportsV06Controls,
                                        hostId = hostId,
                                        displayIds = latestSlot.displays.map { it.id },
                                        existingPreviewKeys = previewThumbnails.keys
                                    )
                                ) {
                                    val planned = thumbnailBudgeter.planDisplayThumbnailRequest(
                                        hostId = hostId,
                                        connectGeneration = generation,
                                        isVisible = false,
                                        visibleCount = latestSlot.displays.size.coerceAtLeast(1)
                                    )
                                    activeDisplayThumbnailBudgets[hostId] = planned.budget
                                    lifecycleScope.launch(Dispatchers.IO) {
                                        sessionHub.requestDisplayThumbnailsForSlot(
                                            hostId = hostId,
                                            maxWidth = planned.budget.maxWidth,
                                            maxHeight = planned.budget.maxHeight
                                        )
                                    }
                                }
                            }
                            displayThumbnailWarmupRunnables[hostId] = warmup
                            mainHandler.postDelayed(warmup, DISPLAY_THUMBNAIL_WARMUP_DELAY_MS)
                        }
                    }
                    root.has("Pong") -> {
                        val o = root.getJSONObject("Pong")
                        val sample = SessionControlParser.parsePong(o)
                        val nowUs = SystemClock.elapsedRealtimeNanos() / 1000L
                        val nowMs = SystemClock.uptimeMillis()
                        val measuredUs = when {
                            sample.tsUs > 0L && nowUs >= sample.tsUs && (nowUs - sample.tsUs) <= 60_000_000L ->
                                nowUs - sample.tsUs
                            sample.hostRttUs > 0L -> sample.hostRttUs
                            else -> 0L
                        }
                        if (measuredUs > 0L) {
                            slot.rttMs = measuredUs / 1000f
                            slot.lastPongAtMs = nowMs
                        }
                        if (isActive) {
                            if (measuredUs > 0L) {
                                videoCursorOverlay?.updateTransportRttMs((measuredUs / 1000L).coerceAtLeast(0L))
                            }
                            sessionStore.onPongReceived(
                                sample = sample,
                                nowUs = nowUs,
                                receivedAtMs = nowMs
                            )
                            if (backgroundResumeProbe.onPongReceived(sample.tsUs)) {
                                cancelResumeProbeTimeout()
                            }
                            refreshRateConfirmTracker.onPongReceived(sample.tsUs)?.let { confirmed ->
                                refreshRateTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                                refreshRateTimeoutRunnable = null
                                showToast("主机已收到 ${confirmed.targetHz}Hz 请求", 1600L)
                            }
                            if (awaitingSurfaceResumeFrame && slot.helloAcked) {
                                slot.transport.requestKeyframe()
                            }
                            livenessWarnShown = false
                            if (roamingProbeActive &&
                                roamingProbeHostId == hostId &&
                                roamingProbeGeneration == generation
                            ) {
                                val confirmedLabel = roamingProbeLabel
                                cancelRoamingProbe()
                                showAmbientBadge(getString(R.string.session_migrated_badge_format, confirmedLabel), 2000L)
                            }
                            maybeTriggerAutoBiometricUnlock()
                        }
                    }
                    root.has("AxInspectResponse") -> {
                        if (!isActive) return
                        val o = root.getJSONObject("AxInspectResponse")
                        val snapshot = SessionControlParser.parseAxInspectResponse(o)
                        if (snapshot.hasContent) {
                            sessionStore.onAxInspectReceived(snapshot)
                        } else {
                            showToast(getString(R.string.session_ax_none_detected), 1600L)
                        }
                    }
                    root.has("GamepadStatus") -> {
                        if (!isActive) return
                        val payload = SessionControlParser.parseGamepadStatus(root.getJSONObject("GamepadStatus"))
                        sessionStore.onGamepadStatusReceived(payload)
                        VelaDiagnosticLog.i(
                            "Gamepad",
                            "GamepadStatus host=$hostId slot=${payload.slot} connected=${payload.connected} driverReady=${payload.driverReady} kind=${payload.kind.wireValue} msg=${payload.message}"
                        )
                    }
                    root.has("GamepadRumble") -> {
                        if (!isActive) return
                        val payload = SessionControlParser.parseGamepadRumble(root.getJSONObject("GamepadRumble"))
                        gamepadRumbleEngine?.apply(payload.toCommand())
                    }
                    root.has("ClipboardPush") -> {
                        if (!isActive) return
                        val o = root.getJSONObject("ClipboardPush")
                        clipboardBridge?.applyRemoteText(o.optString("text"))
                    }
                    root.has("FileOffer") -> {
                        val o = root.getJSONObject("FileOffer")
                        val transferId = o.optLong("transfer_id", 0L)
                        val safeName = VelaFileTransferUtils.sanitizeFilename(o.optString("filename"))
                        val sizeBytes = o.optLong("size_bytes", 0L)
                        val sha256Hex = o.optString("sha256_hex", "").trim().lowercase()
                        if (transferId > 0L) {
                            val offer = PendingIncomingFileOffer(transferId, safeName, sizeBytes, sha256Hex)
                            if (fileTransferRegistry.hasTransfer(hostId, transferId)) {
                                lifecycleScope.launch(Dispatchers.IO) {
                                    slotClient.sendFileResponse(transferId, accepted = false, reason = "duplicate transfer ID")
                                }
                            } else if (sizeBytes < 0L || sizeBytes > MAX_INCOMING_FILE_BYTES) {
                                lifecycleScope.launch(Dispatchers.IO) {
                                    slotClient.sendFileResponse(
                                        transferId = transferId,
                                        accepted = false,
                                        reason = getString(R.string.session_file_limit_512mb)
                                    )
                                }
                                if (isActive) {
                                    showToast(getString(R.string.session_file_rejected_oversize_format, safeName), 2600L)
                                }
                            } else if (fileTransferRegistry.shouldAutoAccept(
                                    hostId, generation, VelaAppPrefs.isAutoAcceptFilesEnabled(this@SessionActivity)
                                )
                            ) {
                                acceptIncomingFileOffer(offer, hostId, generation, slotClient)
                            } else {
                                val replaced = fileTransferRegistry.setPendingIncomingOffer(hostId, offer)
                                if (replaced != null && replaced.transferId != transferId) {
                                    lifecycleScope.launch(Dispatchers.IO) {
                                        slotClient.sendFileResponse(replaced.transferId, accepted = false, reason = getString(R.string.session_file_replaced_reason))
                                    }
                                }
                                if (isActive) {
                                    sessionStore.onIncomingFileOffer(offer)
                                } else {
                                    showToast(getString(R.string.session_file_offer_toast_format, slot.spec.hostName, safeName), 2400L)
                                }
                            }
                        }
                    }
                    root.has("FileResponse") -> {
                        val o = root.getJSONObject("FileResponse")
                        val transferId = o.optLong("transfer_id", 0L)
                        val accepted = o.optBoolean("accepted", false)
                        val reason = o.optString("reason")
                        val pending = fileTransferRegistry.getOutgoing(hostId, transferId)
                        if (pending != null && !pending.accepted) {
                            if (accepted) {
                                pending.accepted = true
                                val banner = getString(R.string.session_file_sending_format, pending.filename)
                                fileTransferRegistry.setBanner(hostId, banner)
                                if (isActive) {
                                    sessionStore.setFileTransferBanner(banner)
                                }
                                lifecycleScope.launch(Dispatchers.IO) {
                                    val started = slotClient.sendFile(transferId, pending.tempFile.absolutePath)
                                    if (!started) {
                                        fileTransferRegistry.removeOutgoingAndDeleteTemp(hostId, transferId)
                                        fileTransferRegistry.setBanner(hostId, null)
                                        withContext(Dispatchers.Main) {
                                            if (sessionHub.isActive(hostId)) {
                                                sessionStore.setFileTransferBanner(null)
                                            }
                                            showToast(getString(R.string.session_file_send_core_not_ready), 2400L)
                                        }
                                    }
                                }
                            } else {
                                fileTransferRegistry.onFileResponseRejected(hostId, transferId)
                                if (isActive) {
                                    sessionStore.setFileTransferBanner(null)
                                }
                                showToast(
                                    if (reason.isNotBlank()) getString(R.string.session_file_host_rejected_reason_format, reason) else getString(R.string.session_file_host_rejected_format, pending.filename),
                                    2400L
                                )
                            }
                        }
                    }
                    root.has("FileProgress") -> {
                        val o = root.getJSONObject("FileProgress")
                        val transferId = o.optLong("transfer_id", 0L)
                        val bytesDone = o.optLong("bytes_done", 0L)
                        val totalBytes = o.optLong("total_bytes", 0L)
                        val done = o.optBoolean("done", false)
                        val error = o.optString("error")
                        when (val outcome = fileTransferRegistry.onFileProgress(
                            hostId = hostId,
                            transferId = transferId,
                            bytesDone = bytesDone,
                            totalBytes = totalBytes,
                            done = done,
                            error = error,
                            defaultFileLabel = getString(R.string.session_file_default_label),
                            formatProgressBanner = { label, pct ->
                                getString(R.string.session_file_transferring_format, label, pct)
                            },
                            formatUnconfirmedBanner = { filename ->
                                getString(R.string.session_file_save_unconfirmed_format, filename)
                            },
                            sizeMismatchError = getString(R.string.session_file_receipt_size_mismatch)
                        )) {
                            is FileProgressOutcome.Failed -> {
                                if (isActive) {
                                    sessionStore.setFileTransferBanner(null)
                                }
                                showToast(getString(R.string.session_file_transfer_failed_format, outcome.error), 2800L)
                            }
                            is FileProgressOutcome.Completed -> {
                                if (isActive) {
                                    sessionStore.setFileTransferBanner(null)
                                }
                                if (outcome.outgoing != null) {
                                    showToast(getString(R.string.session_file_peer_saved_format, outcome.outgoing.filename), 2200L)
                                }
                            }
                            is FileProgressOutcome.InProgress -> {
                                // Cross-cutting WS1 contract: intermediate done=false updates are strictly
                                // banner progress updates (never remove pendingOutgoing or toast completion).
                                if (isActive) {
                                    sessionStore.setFileTransferBanner(outcome.banner)
                                }
                            }
                            FileProgressOutcome.NoOp -> Unit
                        }
                    }
                    root.has("DisplayChanged") -> {
                        val o = root.getJSONObject("DisplayChanged")
                        val dc = SessionControlParser.parseDisplayChanged(o)
                        VelaDiagnosticLog.i(
                            "Display",
                            "DisplayChanged host=$hostId ${dc.width}x${dc.height}@${dc.scale}x portrait=${dc.height >= dc.width} primaries=${dc.colorPrimaries ?: "default"} transfer=${dc.colorTransfer ?: "default"} active=$isActive"
                        )
                        if (dc.width > 0 && dc.height > 0) {
                            slot.remoteVideoWidth = dc.width
                            slot.remoteVideoHeight = dc.height
                        }
                        slot.remoteScale = dc.scale.coerceIn(1, 4)
                        slot.negotiatedColorPrimaries = dc.colorPrimaries
                        slot.negotiatedColorTransfer = dc.colorTransfer
                        val geometryInvalidated = dc.width > 0 && dc.height > 0 &&
                            slot.remoteDisplayGeometry.onDisplayChanged(dc.width, dc.height)
                        if (geometryInvalidated) {
                            if (isActive) {
                                syncActiveRemoteDisplayGeometry(slot)
                            }
                            if (slot.supportsDisplayGeometryV2) {
                                slotClient.sendProtocolExtensionCapabilities(
                                    version = VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5,
                                    supportsDesktopStateV2 = true,
                                    supportsDisplayGeometryV2 = true
                                )
                            }
                        }
                        if (isActive) {
                            refreshRateConfirmTracker.onDisplayChanged()?.let { confirmed ->
                                refreshRateTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                                refreshRateTimeoutRunnable = null
                                showToast("主机已收到 ${confirmed.targetHz}Hz 请求", 1600L)
                            }
                            val nextScale = dc.scale.coerceIn(1, 4)
                            val prevVideoWidth = remoteVideoWidth
                            val prevVideoHeight = remoteVideoHeight
                            val switchSnap = switchTransitionCoordinator.activeSnapshot
                            val isLiveAutoFollowing = false
                            val isExistingDisplaySwitch = switchSnap != null && switchSnap.active &&
                                switchSnap.kind == SwitchTransitionKind.DISPLAY_SWITCH &&
                                dc.width > 0 && dc.height > 0
                            val shouldArmDisplaySwitch = !isExistingDisplaySwitch &&
                                HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                                    isActiveSlot = true,
                                    isConnected = slot.isConnected,
                                    hasFirstFrame = slot.hasFirstFrame,
                                    displayCount = slot.displays.size,
                                    activeDisplayId = slot.activeDisplayId,
                                    currentWidth = remoteVideoWidth,
                                    currentHeight = remoteVideoHeight,
                                    incomingWidth = dc.width,
                                    incomingHeight = dc.height,
                                    isLiveAutoFollowing = isLiveAutoFollowing,
                                    transitionAlreadyActive = switchTransitionCoordinator.isActive,
                                    activeDisplayIsVirtual = slot.displays.firstOrNull { it.id == slot.activeDisplayId }?.isVirtual == true
                                )
                            val isRotationTransition = !isExistingDisplaySwitch && !shouldArmDisplaySwitch &&
                                dc.width > 0 && dc.height > 0 &&
                                rotationTransitionCoordinator.onDisplayChanged(dc.width, dc.height, nextScale)
                            if (RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                                    prevWidth = prevVideoWidth,
                                    prevHeight = prevVideoHeight,
                                    incomingWidth = dc.width,
                                    incomingHeight = dc.height,
                                    isDisplaySwitchTransition = isExistingDisplaySwitch || shouldArmDisplaySwitch,
                                    isRotationTransition = isRotationTransition
                                )
                            ) {
                                videoCursorOverlay?.resetLocalPredictionHold()
                            }
                            if (isExistingDisplaySwitch) {
                                // Defer SurfaceView resize and Retina scale commit until the first
                                // post-switch decoded frame lands so the outgoing screen never
                                // stretches or mismatches cursor scale prematurely.
                                pendingSwitchVideoSize = dc.width to dc.height
                                pendingSwitchVideoScale = nextScale
                            } else if (shouldArmDisplaySwitch) {
                                val currentDisplayKey = slot.activeDisplayId.takeIf { it.isNotBlank() }?.let {
                                    "display:$hostId:$it"
                                } ?: "host:$hostId"
                                captureActiveSurfacePreviewAsync(hostId, slot.activeDisplayId)
                                presenter?.resetFirstFrameNotification()
                                armSwitchTransitionPreview(
                                    targetHostId = hostId,
                                    targetGeneration = generation,
                                    kind = SwitchTransitionKind.DISPLAY_SWITCH,
                                    primaryKey = currentDisplayKey,
                                    outgoingFallbackKey = "host:$hostId",
                                    transitionLabel = getString(R.string.session_switching_display)
                                )
                                pendingSwitchVideoSize = dc.width to dc.height
                                pendingSwitchVideoScale = nextScale
                            } else if (isRotationTransition) {
                                // Defer SurfaceView resize and scale commit until the matching-orientation frame renders.
                            } else {
                                pendingSwitchVideoSize = null
                                pendingSwitchVideoScale = null
                                remoteVideoScale = nextScale
                                updateRemoteVideoSize(dc.width, dc.height)
                            }
                            // Always apply color primaries/transfer (including null -> SDR reset) so switching
                            // from an HDR monitor to an SDR/legacy display never leaves MediaCodec stuck in PQ/HLG.
                            sessionStore.onDisplayColorSpaceChanged(dc.colorPrimaries, dc.colorTransfer)
                            syncNdkVideoConfig(
                                colorPrimaries = dc.colorPrimaries,
                                colorTransfer = dc.colorTransfer
                            )
                        }
                    }
                    root.has("FocusRequiredNotice") -> {
                        if (!isActive) return
                        videoCursorOverlay?.onFocusRequiredNotice()
                        val o = root.getJSONObject("FocusRequiredNotice")
                        val notice = FocusBorrowNotice(
                            reason = o.optString("reason"),
                            xNorm = o.optDouble("x_norm", 0.5).toFloat(),
                            yNorm = o.optDouble("y_norm", 0.5).toFloat()
                        )
                        sessionStore.setFocusNotice(notice)
                        focusNoticeDismissRunnable?.let { mainHandler.removeCallbacks(it) }
                        if (notice.xNorm >= 0f && notice.yNorm >= 0f) {
                            val dismiss = Runnable { sessionStore.setFocusNotice(null) }
                            focusNoticeDismissRunnable = dismiss
                            mainHandler.postDelayed(dismiss, 4500L)
                        }
                    }
                    root.has("WindowListResponse") -> {
                        val arr = root.getJSONObject("WindowListResponse").getJSONArray("windows")
                        val items = mutableListOf<MacWindowItem>()
                        for (i in 0 until arr.length()) {
                            val w = arr.getJSONObject(i)
                            items.add(
                                MacWindowItem(
                                    windowId = w.getInt("window_id"),
                                    appName = w.optString("app_name"),
                                    bundleId = w.optString("bundle_id"),
                                    title = w.optString("title"),
                                    displayIndex = w.optInt("display_index", 1),
                                    onVirtual = w.optBoolean("is_on_virtual_display", false)
                                )
                            )
                        }
                        slot.windowsList = items
                        if (isActive) {
                            windowsList = items
                            val activeIds = items.mapTo(HashSet(items.size)) { it.windowId }
                            if (windowThumbnailCache.retainKeys(activeIds)) {
                                windowThumbnails = windowThumbnailCache.snapshot()
                            }
                            if (returnAllWindowsTracker.onWindowListReceived(
                                    hasAnyPulledWindows = items.any { it.onVirtual }
                                ) == ReturnAllWindowsConfirmationTracker.Outcome.CONFIRMED_ALL_RETURNED
                            ) {
                                returnAllWindowsTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                                returnAllWindowsTimeoutRunnable = null
                                val confirmedToast = WindowSwitcherDisplayPolicy.copyForDisplay(
                                    returnAllWindowsTracker.isVirtualDisplayContext
                                ).returnAllToast
                                showToast(confirmedToast, 1800L)
                            }
                        }
                    }
                    root.has("ActiveAppChanged") -> {
                        val o = root.getJSONObject("ActiveAppChanged")
                        val bundleId = o.optString("bundle_id")
                        val appName = o.optString("app_name")
                        val isTerminal = o.optBoolean("is_terminal", false)
                        slot.activeAppBundleId = bundleId
                        slot.activeAppName = appName
                        slot.activeAppIsTerminal = isTerminal
                        if (isActive) {
                            sessionStore.onActiveAppChanged(
                                bundleId = bundleId,
                                appName = appName,
                                isTerminal = isTerminal
                            )
                        }
                    }
                    root.has("TextInputFocus") -> {
                        if (!isActive) return
                        val o = root.getJSONObject("TextInputFocus")
                        val active = o.optBoolean("active", false)
                        lastHostTextFocusMs = SystemClock.uptimeMillis()
                        if (active) {
                            val nextFocusY = o.optDouble("y_norm", lastFocusYNorm.toDouble()).toFloat().coerceIn(0f, 1f)
                            lastFocusYNorm = nextFocusY
                            val rootH = videoRootContainer?.height ?: 0
                            val clearancePx = (72f * resources.displayMetrics.density).toInt()
                            val targetShift = VideoViewportRect.computeImeShiftYPx(
                                viewport = currentViewportRect,
                                containerHeight = rootH,
                                imeBottomInsetPx = currentImeBottomPx,
                                focusYNorm = nextFocusY,
                                clearancePx = clearancePx
                            )
                            val hysteresisPx = ImeViewportShiftPolicy.SHIFT_HYSTERESIS_DP * resources.displayMetrics.density
                            val imeCurrentlyVisible = sessionStore.current.imeVisible
                            if (ImeViewportShiftPolicy.shouldApplyTextFocusShift(
                                    imeVisible = imeCurrentlyVisible,
                                    focusActive = true,
                                    currentShiftPx = currentViewportShiftY,
                                    targetShiftPx = targetShift,
                                    hysteresisPx = hysteresisPx
                                )
                            ) {
                                updateImeViewportShift(animate = true)
                            }
                            if (!sessionStore.current.autoImeLocked && !imeCurrentlyVisible) {
                                imeProxyView?.showKeyboard()
                            }
                        }
                    }
                    root.has("LiveSessionEvent") -> {
                        // Vela Live is a Vela-Pro capability; ignore gracefully in open-source builds.
                    }
                    root.has("DesktopStateV2") -> {
                        val o = root.getJSONObject("DesktopStateV2")
                        val payload = SessionControlParser.parseDesktopStateV2(o)
                        val isLockedState = payload.state == DesktopStateKind.LOCKED ||
                            payload.state == DesktopStateKind.PRE_LOGON ||
                            payload.state == DesktopStateKind.ACCESS_DENIED
                        slot.desktopStateV2 = payload
                        slot.remoteLocked = isLockedState
                        if (payload.suggestedUsername.isNotBlank()) {
                            slot.rfbSuggestedUsername = payload.suggestedUsername
                        }
                        persistHostMetadataAsync(
                            hostId = hostId,
                            lastSessionOutcome = if (isLockedState) HomeHostHierarchy.OUTCOME_LOCKED else HomeHostHierarchy.OUTCOME_OK
                        )
                        VelaDiagnosticLog.i(
                            "Lock",
                            "DesktopStateV2 host=$hostId state=${payload.state.wireValue} session=${payload.sessionId} epoch=${payload.desktopEpoch} cap=${payload.canCaptureSecureDesktop} sas=${payload.canSendSas}"
                        )
                        if (!isActive) return
                        val prevLocked = isMacLocked || showRfbUnlockUi || activeDesktopStateV2?.let {
                            it.state == DesktopStateKind.LOCKED ||
                                it.state == DesktopStateKind.PRE_LOGON ||
                                it.state == DesktopStateKind.ACCESS_DENIED
                        } == true
                        val previousDesktop = activeDesktopStateV2
                        activeDesktopStateV2 = payload
                        if (payload.suggestedUsername.isNotBlank()) {
                            rfbSuggestedUsername = payload.suggestedUsername
                        }
                        val activeHostOs = sessionStore.current.hostOs
                        val decision = currentLockDecision()
                        when (payload.state) {
                            DesktopStateKind.LOCKED,
                            DesktopStateKind.PRE_LOGON -> {
                                if (WindowsLockUnlockPolicy.isWindowsHost(activeHostOs) &&
                                    (!decision.showUnlockBar || previousDesktop?.sessionId != payload.sessionId ||
                                        previousDesktop.desktopEpoch != payload.desktopEpoch)
                                ) {
                                    showWindowsPasswordDialog = false
                                    cancelActiveBiometricPrompt()
                                    clearPendingUnlockRetry()
                                }
                                isMacLocked = true
                                remoteLockedFlag.set(true)
                                remoteSecurePromptStillFlag.set(false)
                                windowsUnlockError = ""
                                quicUnlockError = ""
                                biometricAutoUnlock.ensureLockEpoch(currentVaultHostKey())
                                refreshBiometricVaultState()
                                if (decision.useMacRfb) {
                                    sessionStore.resetFirstFrame()
                                    showRfbUnlockUi = true
                                    maybeTriggerAutoBiometricUnlock()
                                } else {
                                    if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
                                        stopRfbUnlock(hideUi = true)
                                    }
                                    if (decision.keepLiveStream) {
                                        if (previousDesktop?.state != payload.state) {
                                            slot.connection.stillFrameGuard.onSecureDesktopStillModeEntered()
                                        }
                                        flushPendingLockedStillIfReady(slot)
                                        if (slot.helloAcked) {
                                            slotClient.requestKeyframe()
                                        }
                                        maybeTriggerAutoBiometricUnlock()
                                    } else {
                                        pendingLockedStillBuffer.clear()
                                        sessionStore.resetFirstFrame()
                                        showWindowsPasswordDialog = false
                                        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
                                        autoBiometricRunnable = null
                                        clearPendingUnlockRetry()
                                    }
                                }
                            }
                            DesktopStateKind.ACCESS_DENIED -> {
                                isMacLocked = true
                                remoteLockedFlag.set(true)
                                remoteSecurePromptStillFlag.set(false)
                                pendingLockedStillBuffer.clear()
                                quicUnlockSubmitting = false
                                showWindowsPasswordDialog = false
                                if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
                                    stopRfbUnlock(hideUi = true)
                                }
                                sessionStore.resetFirstFrame()
                                autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
                                autoBiometricRunnable = null
                                clearPendingUnlockRetry()
                            }
                            DesktopStateKind.SECURE_PROMPT -> {
                                isMacLocked = false
                                remoteLockedFlag.set(false)
                                val captureSecure = payload.canCaptureSecureDesktop
                                remoteSecurePromptStillFlag.set(captureSecure)
                                quicUnlockSubmitting = false
                                showWindowsPasswordDialog = false
                                cancelActiveBiometricPrompt()
                                clearPendingUnlockRetry()
                                if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
                                    stopRfbUnlock(hideUi = true)
                                }
                                if (captureSecure) {
                                    if (previousDesktop?.state != DesktopStateKind.SECURE_PROMPT) {
                                        slot.connection.stillFrameGuard.onSecureDesktopStillModeEntered()
                                    }
                                    flushPendingLockedStillIfReady(slot)
                                    if (slot.helloAcked) {
                                        slotClient.requestKeyframe()
                                    }
                                } else {
                                    pendingLockedStillBuffer.clear()
                                }
                            }
                            DesktopStateKind.TRANSITIONING -> {
                                // Retain last rendered still/video frame (zero black flash!)
                                isMacLocked = false
                                remoteLockedFlag.set(true)
                                remoteSecurePromptStillFlag.set(false)
                                flushPendingLockedStillIfReady(slot)
                                showWindowsPasswordDialog = false
                                cancelActiveBiometricPrompt()
                                clearPendingUnlockRetry()
                            }
                            DesktopStateKind.INTERACTIVE -> {
                                val prevSecurePrompt = previousDesktop?.state == DesktopStateKind.SECURE_PROMPT
                                isMacLocked = false
                                remoteLockedFlag.set(false)
                                remoteSecurePromptStillFlag.set(false)
                                pendingLockedStillBuffer.clear()
                                quicUnlockSubmitting = false
                                quicUnlockError = ""
                                activeUnlockRequestId = 0
                                quicUnlockTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                                quicUnlockTimeoutRunnable = null
                                showWindowsPasswordDialog = false
                                windowsUnlockError = ""
                                biometricAutoUnlock.onLockExited()
                                cancelActiveBiometricPrompt()
                                clearPendingUnlockRetry()
                                if (prevLocked) {
                                    presenter?.clearStillOverlay()
                                    if (rfbConnected) {
                                        rfbClient.setPaused(true)
                                        rfbPaused = true
                                        rfbSocketLiveness.onRfbPaused(SystemClock.uptimeMillis())
                                    }
                                    rfbFrameBitmap = null
                                    rfbError = ""
                                    showRfbUnlockUi = false
                                    if (videoDecodeRoute.ndkActive && slot.helloAcked) {
                                        slotClient.requestKeyframe()
                                        if (!slot.hasFirstFrame) {
                                            scheduleFirstFrameWatchdog(hostId, generation)
                                        }
                                    }
                                    showToast(WindowsLockUnlockPolicy.unlockedToastText(activeHostOs), 1800L)
                                } else if (prevSecurePrompt) {
                                    // Keep last UAC still visible until the first live HEVC frame renders
                                    // (FrameSurfacePresenter hides stillOverlayView on first video frame).
                                    if (videoDecodeRoute.ndkActive && slot.helloAcked) {
                                        slotClient.requestKeyframe()
                                    }
                                }
                            }
                        }
                    }
                    root.has("UnlockSessionResponse") -> {
                        val o = root.getJSONObject("UnlockSessionResponse")
                        val resp = SessionControlParser.parseUnlockSessionResponse(o)
                        VelaDiagnosticLog.i(
                            "Lock",
                            "UnlockSessionResponse host=$hostId req=${resp.requestId} accepted=${resp.accepted} code=${resp.errorCode.orEmpty()}"
                        )
                        if (!isActive) return
                        if (activeUnlockRequestId != 0 && resp.requestId != 0 && resp.requestId != activeUnlockRequestId) {
                            return
                        }
                        quicUnlockTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
                        quicUnlockTimeoutRunnable = null
                        quicUnlockSubmitting = false
                        if (resp.accepted) {
                            quicUnlockError = ""
                            windowsUnlockError = ""
                            showWindowsPasswordDialog = false
                            showToast(resp.message.ifBlank { getString(R.string.session_unlock_submitted_entering) }, 1800L)
                        } else {
                            slot.clearUnlockHandoff()
                            val err = WindowsLockUnlockPolicy.formatUnlockErrorMessage(resp.errorCode, resp.message)
                            quicUnlockError = err
                            windowsUnlockError = err
                            if (WindowsLockUnlockPolicy.isWindowsHost(sessionStore.current.hostOs) && currentLockDecision().showUnlockBar) {
                                showWindowsPasswordDialog = true
                            }
                            showToast(err, 2600L)
                        }
                    }
                    root.has("ScreenLockState") -> {
                        val o = root.getJSONObject("ScreenLockState")
                        val locked = o.optBoolean("locked", false)
                        val sharingAvail = o.optBoolean("screen_sharing_available", true)
                        val suggestedUser = o.optString("suggested_username").orEmpty()
                        slot.screenSharingAvailable = sharingAvail
                        if (suggestedUser.isNotBlank() && slot.rfbSuggestedUsername.isBlank()) {
                            slot.rfbSuggestedUsername = suggestedUser
                        }
                        // If a v2 host already provided authoritative DesktopStateV2, do not let a
                        // trailing legacy ScreenLockState (including locked=false alongside SECURE_PROMPT)
                        // downgrade PRE_LOGON/SECURE_PROMPT/ACCESS_DENIED/TRANSITIONING.
                        if (WindowsLockUnlockPolicy.shouldIgnoreLegacyScreenLockState(
                                supportsDesktopStateV2 = slot.supportsDesktopStateV2,
                                desktopStateV2 = slot.desktopStateV2
                            )
                        ) {
                            if (isActive) {
                                macScreenSharingAvailable = sharingAvail
                                if (suggestedUser.isNotBlank() && rfbSuggestedUsername.isBlank()) {
                                    rfbSuggestedUsername = suggestedUser
                                }
                            }
                            return
                        }
                        slot.remoteLocked = locked
                        if (!locked) {
                            slot.desktopStateV2 = null
                        }
                        persistHostMetadataAsync(
                            hostId = hostId,
                            lastSessionOutcome = if (locked) HomeHostHierarchy.OUTCOME_LOCKED else HomeHostHierarchy.OUTCOME_OK
                        )
                        if (!isActive) return
                        macScreenSharingAvailable = sharingAvail
                        if (suggestedUser.isNotBlank() && rfbSuggestedUsername.isBlank()) {
                            rfbSuggestedUsername = suggestedUser
                        }
                        if (!locked) {
                            activeDesktopStateV2 = null
                        }
                        val activeHostOs = sessionStore.current.hostOs
                        val decision = currentLockDecision(lockedOverride = locked)
                        if (locked) {
                            isMacLocked = true
                            remoteLockedFlag.set(true)
                            windowsUnlockError = ""
                            biometricAutoUnlock.ensureLockEpoch(currentVaultHostKey())
                            refreshBiometricVaultState()
                            if (decision.useMacRfb) {
                                sessionStore.resetFirstFrame()
                                showRfbUnlockUi = true
                                if (rfbConnected) {
                                    val strategy = rfbSocketLiveness.decideUnlockStrategy(
                                        rfbConnected = true,
                                        showRfbUnlockUi = true,
                                        nowMs = SystemClock.uptimeMillis()
                                    )
                                    if (strategy == RfbUnlockStrategy.REUSE_EXISTING) {
                                        // Resume RFB live lock-screen view if the idle keepalive socket is healthy
                                        rfbPaused = false
                                        rfbClient.setPaused(false)
                                    } else {
                                        // Stale paused socket after backgrounding: drop cleanly before biometric/manual unlock
                                        rfbSessionGeneration++
                                        rfbConnected = false
                                        rfbPaused = false
                                        clearPooledRfbBitmaps()
                                        rfbSocketLiveness.onRfbDisconnected()
                                        lifecycleScope.launch(Dispatchers.IO) {
                                            rfbOpMutex.withLock { rfbClient.disconnect() }
                                        }
                                    }
                                }
                                maybeTriggerAutoBiometricUnlock()
                            } else {
                                // Windows host: NEVER start Apple RFB :5900!
                                if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
                                    stopRfbUnlock(hideUi = true)
                                }
                                if (decision.keepLiveStream) {
                                    // Case A: Windows SYSTEM service active — keep live Winlogon stream visible.
                                    // Never falsely declare hasFirstFrame = true here; wait for a real decoded
                                    // video output frame or rendered Winlogon GDI still bitmap.
                                    flushPendingLockedStillIfReady(slot)
                                    if (slot.helloAcked) {
                                        slotClient.requestKeyframe()
                                    }
                                    maybeTriggerAutoBiometricUnlock()
                                } else {
                                    // Case B: Windows user/portable mode — show clean non-RFB informational card.
                                    pendingLockedStillBuffer.clear()
                                    sessionStore.resetFirstFrame()
                                    showWindowsPasswordDialog = false
                                    autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
                                    autoBiometricRunnable = null
                                    clearPendingUnlockRetry()
                                }
                            }
                        } else {
                            val wasLocked = isMacLocked || showRfbUnlockUi
                            isMacLocked = false
                            remoteLockedFlag.set(false)
                            pendingLockedStillBuffer.clear()
                            showWindowsPasswordDialog = false
                            windowsUnlockError = ""
                            biometricAutoUnlock.onLockExited()
                            cancelActiveBiometricPrompt()
                            clearPendingUnlockRetry()
                            if (wasLocked) {
                                // Clear any Winlogon GDI StillFrame PNG immediately on unlock.
                                presenter?.clearStillOverlay()
                                // CRITICAL: Keep the RFB TCP :5900 session silently alive in 0-CPU paused hold!
                                // Closing screensharingd immediately after unlocking a locked Mac causes macOS
                                // screensharingd to auto-relock the screen on disconnect. Closing happens cleanly
                                // when the user disconnects Vela (re-locking the unattended Mac safely).
                                if (rfbConnected) {
                                    rfbClient.setPaused(true)
                                    rfbPaused = true
                                    rfbSocketLiveness.onRfbPaused(SystemClock.uptimeMillis())
                                }
                                rfbFrameBitmap = null
                                rfbError = ""
                                showRfbUnlockUi = false
                                if (videoDecodeRoute.ndkActive && slot.helloAcked) {
                                    slotClient.requestKeyframe()
                                    if (!slot.hasFirstFrame) {
                                        scheduleFirstFrameWatchdog(hostId, generation)
                                    }
                                }
                                showToast(WindowsLockUnlockPolicy.unlockedToastText(activeHostOs), 1800L)
                            }
                        }
                    }
                }
            } catch (_: Throwable) {
            }
    }

    private fun currentVaultHostKey(): String = VelaCredentialVault.resolveHostKey(
        fingerprint = connectPinnedFp,
        lanIp = connectLanIp,
        remoteIp = connectRemoteIp,
        hostName = connectHostName
    )

    private fun refreshBiometricVaultState() {
        val hostKey = currentVaultHostKey()
        lifecycleScope.launch(Dispatchers.IO) {
            val strongAvail = VelaCredentialVault.canUseStrongBiometric(this@SessionActivity)
            val hasCred = VelaCredentialVault.hasSavedCredential(this@SessionActivity, hostKey)
            val savedUser = if (rfbSuggestedUsername.isBlank()) {
                VelaCredentialVault.getSavedUsername(this@SessionActivity, hostKey)
            } else {
                null
            }
            withContext(Dispatchers.Main) {
                if (isDestroyed || isFinishing) return@withContext
                if (hostKey != currentVaultHostKey()) return@withContext
                biometricAvailable = strongAvail
                hasSavedBiometricCredential = hasCred
                if (!savedUser.isNullOrBlank() && rfbSuggestedUsername.isBlank()) {
                    rfbSuggestedUsername = savedUser
                }
                biometricAutoUnlock.onVaultStateLoaded(hostKey)
                if (isMacLocked) {
                    biometricAutoUnlock.ensureLockEpoch(hostKey)
                }
                maybeTriggerAutoBiometricUnlock()
            }
        }
    }

    private fun maybeTriggerAutoBiometricUnlock() {
        if (isFinishing || isDestroyed || intentionalDisconnect) return
        val decision = currentLockDecision()
        if (!decision.useMacRfb && !decision.showUnlockBar) return
        val hostKey = currentVaultHostKey()
        val slot = sessionHub.activeSlot
        val isResumed = lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
        val hasFocus = hasWindowFocus()
        val transportReady = !backgroundResumeProbe.probeInFlight &&
            (decision.useMacRfb || (slot?.isConnected == true && slot.helloAcked))
        val connectingOrInFlight = rfbConnecting || quicUnlockSubmitting || biometricPromptInFlight || autoBiometricRunnable != null
        val trigger = biometricAutoUnlock.evaluate(
            hostKey = hostKey,
            isLocked = decision.isLocked,
            hasSavedCredential = hasSavedBiometricCredential,
            biometricAvailable = biometricAvailable,
            isResumed = isResumed,
            hasWindowFocus = hasFocus,
            transportReady = transportReady,
            connectingOrInFlight = connectingOrInFlight
        )
        if (trigger == BiometricTriggerDecision.TRIGGER_NOW) {
            biometricAutoUnlock.markTriggered()
            when {
                decision.useQuicUnlockSession -> scheduleAutoQuicBiometricUnlock()
                decision.useMacRfb -> scheduleAutoBiometricUnlock()
                decision.canSendSas -> scheduleAutoWindowsBiometricUnlock()
            }
        }
    }

    private fun cancelActiveBiometricPrompt() {
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        autoBiometricRunnable = null
        val prompt = activeBiometricPrompt
        activeBiometricPrompt = null
        biometricPromptInFlight = false
        if (prompt != null) {
            runCatching { prompt.cancelAuthentication() }
        }
    }

    // Cancellation is asynchronous. A late result must not finish a newer prompt or cross a reconnect.
    private fun finishUnlockPrompt(prompt: BiometricPrompt, target: BiometricUnlockGate.PromptTarget): Boolean {
        if (activeBiometricPrompt !== prompt) return false
        activeBiometricPrompt = null
        biometricPromptInFlight = false
        return target.isCurrent(sessionHub.activeSlot)
    }

    private fun clearPendingUnlockRetry() {
        unlockRetryRunnable?.let { mainHandler.removeCallbacks(it) }
        unlockRetryRunnable = null
        VelaCredentialVault.wipeChars(pendingUnlockRetryChars)
        pendingUnlockRetryChars = null
    }

    private fun scheduleUnlockRetryWatchdog(gen: Long, passwordCopy: CharArray) {
        clearPendingUnlockRetry()
        pendingUnlockRetryChars = passwordCopy
        val r = Runnable {
            unlockRetryRunnable = null
            val retryChars = pendingUnlockRetryChars
            pendingUnlockRetryChars = null
            if (retryChars == null) return@Runnable
            if (gen == rfbSessionGeneration && isMacLocked && rfbConnected && showRfbUnlockUi && !isFinishing && !isDestroyed) {
                showToast(getString(R.string.session_unlock_retrying_password), 1800L)
                lifecycleScope.launch(Dispatchers.IO) {
                    try {
                        rfbPaused = false
                        rfbClient.setPaused(false)
                        rfbClient.typePasswordUnlock(String(retryChars))
                    } finally {
                        VelaCredentialVault.wipeChars(retryChars)
                    }
                }
            } else {
                VelaCredentialVault.wipeChars(retryChars)
            }
        }
        unlockRetryRunnable = r
        mainHandler.postDelayed(r, UNLOCK_RETRY_WATCHDOG_MS)
    }

    private fun scheduleAutoBiometricUnlock() {
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            autoBiometricRunnable = null
            if (
                isMacLocked &&
                showRfbUnlockUi &&
                hasSavedBiometricCredential &&
                biometricAvailable &&
                !rfbConnecting &&
                !biometricPromptInFlight &&
                !isFinishing &&
                !isDestroyed
            ) {
                if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) || !hasWindowFocus()) {
                    biometricAutoUnlock.onLockEntered(currentVaultHostKey())
                    return@Runnable
                }
                triggerBiometricDecryptUnlock()
            }
        }
        autoBiometricRunnable = r
        // Give the Activity window 180ms to complete launch/focus transition on Chinese ROMs
        // so BiometricPrompt never auto-cancels before window focus settles.
        mainHandler.postDelayed(r, MAC_AUTO_BIOMETRIC_DELAY_MS)
    }

    private fun scheduleAutoQuicBiometricUnlock() {
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            autoBiometricRunnable = null
            val decision = currentLockDecision()
            if (
                decision.isLocked &&
                decision.useQuicUnlockSession &&
                hasSavedBiometricCredential &&
                biometricAvailable &&
                !quicUnlockSubmitting &&
                !biometricPromptInFlight &&
                !isFinishing &&
                !isDestroyed
            ) {
                if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) || !hasWindowFocus()) {
                    biometricAutoUnlock.onLockEntered(currentVaultHostKey())
                    return@Runnable
                }
                triggerQuicBiometricDecryptUnlock()
            }
        }
        autoBiometricRunnable = r
        mainHandler.postDelayed(r, MAC_AUTO_BIOMETRIC_DELAY_MS)
    }

    private fun scheduleAutoWindowsBiometricUnlock() {
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            autoBiometricRunnable = null
            val decision = currentLockDecision()
            if (
                isMacLocked &&
                decision.showWindowsUnlockBar && !decision.useQuicUnlockSession &&
                hasSavedBiometricCredential &&
                biometricAvailable &&
                !biometricPromptInFlight &&
                !isFinishing &&
                !isDestroyed
            ) {
                if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) || !hasWindowFocus()) {
                    biometricAutoUnlock.onLockEntered(currentVaultHostKey())
                    return@Runnable
                }
                triggerWindowsBiometricDecryptUnlock()
            }
        }
        autoBiometricRunnable = r
        mainHandler.postDelayed(r, WINDOWS_AUTO_BIOMETRIC_DELAY_MS)
    }

    private fun triggerBiometricDecryptUnlock() {
        if (biometricPromptInFlight || rfbConnecting || isFinishing || isDestroyed || !isMacLocked) return
        val targetSlot = sessionHub.activeSlot ?: return
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val cipher = VelaCredentialVault.createDecryptCipher(this, hostKey)
        if (cipher == null) {
            hasSavedBiometricCredential = false
            rfbError = getString(R.string.session_bio_key_invalidated)
            return
        }

        biometricPromptInFlight = true
        rfbError = ""
        val executor = ContextCompat.getMainExecutor(this)
        val prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    activeBiometricPrompt = null
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        rfbError = getString(R.string.session_bio_verify_failed)
                        return
                    }
                    val decryptedChars = VelaCredentialVault.decryptPassword(
                        this@SessionActivity,
                        hostKey,
                        authedCipher
                    )
                    if (decryptedChars == null || decryptedChars.isEmpty()) {
                        VelaCredentialVault.wipeChars(decryptedChars)
                        hasSavedBiometricCredential = false
                        rfbError = getString(R.string.session_bio_decrypt_password_failed)
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = isMacLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    BiometricUnlockGate.deliverOrWipe(decryptedChars, canDeliver) { chars ->
                        val user = VelaCredentialVault.getSavedUsername(this@SessionActivity, hostKey)
                            ?: rfbSuggestedUsername.ifBlank {
                                getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
                                    .getString("rfb_username", "")
                                    .orEmpty()
                            }
                        if (user.isBlank()) {
                            VelaCredentialVault.wipeChars(chars)
                            rfbError = getString(R.string.session_mac_username_required)
                            return@deliverOrWipe
                        }
                        val nowMs = SystemClock.uptimeMillis()
                        val unlockStrategy = rfbSocketLiveness.decideUnlockStrategy(
                            rfbConnected = rfbConnected,
                            showRfbUnlockUi = showRfbUnlockUi,
                            nowMs = nowMs
                        )
                        if (unlockStrategy == RfbUnlockStrategy.REUSE_EXISTING) {
                            // Reuse the verified healthy RFB socket immediately; keep password in CharArray until JNI call.
                            val gen = rfbSessionGeneration
                            val retryCopy = chars.copyOf()
                            rfbPaused = false
                            rfbSocketLiveness.onReuseUnlockStarted(gen, nowMs)
                            showToast(getString(R.string.session_filling_password_unlock), 1600L)
                            lifecycleScope.launch(Dispatchers.IO) {
                                try {
                                    rfbClient.setPaused(false)
                                    rfbClient.typePasswordUnlock(String(chars))
                                } finally {
                                    VelaCredentialVault.wipeChars(chars)
                                }
                            }
                            scheduleUnlockRetryWatchdog(gen, retryCopy)
                        } else {
                            // Reconnect fresh (:5900) so the first fingerprint unlock after backgrounding succeeds reliably.
                            if (rfbConnected) {
                                rfbConnected = false
                                rfbPaused = false
                                clearPooledRfbBitmaps()
                                rfbSocketLiveness.onRfbDisconnected()
                            }
                            startRfbUnlockWithChars(user, chars, autoType = true)
                        }
                    }
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    activeBiometricPrompt = null
                    biometricPromptInFlight = false
                    if (errorCode != BiometricPrompt.ERROR_USER_CANCELED &&
                        errorCode != BiometricPrompt.ERROR_NEGATIVE_BUTTON &&
                        errorCode != BiometricPrompt.ERROR_CANCELED
                    ) {
                        rfbError = getString(R.string.session_bio_failed_format, errString)
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_prompt_unlock_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_prompt_mac_sub))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.session_bio_negative_manual_password))
            .build()

        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            rfbError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
        }
    }

    private fun triggerBiometricEncryptAndUnlock(
        username: String,
        password: String,
        autoType: Boolean
    ) {
        if (biometricPromptInFlight || rfbConnecting || isFinishing || isDestroyed || !isMacLocked) return
        val targetSlot = sessionHub.activeSlot ?: return
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val passChars = password.toCharArray()
        val cipher = try {
            VelaCredentialVault.createEncryptCipher(hostKey)
        } catch (t: Throwable) {
            VelaCredentialVault.wipeChars(passChars)
            rfbError = getString(R.string.session_bio_init_key_failed_format, t.message.orEmpty())
            return
        }

        biometricPromptInFlight = true
        rfbError = ""
        val executor = ContextCompat.getMainExecutor(this)
        val prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    activeBiometricPrompt = null
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        VelaCredentialVault.wipeChars(passChars)
                        rfbError = getString(R.string.session_bio_encrypt_failed)
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = isMacLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    if (!canDeliver) {
                        VelaCredentialVault.wipeChars(passChars)
                        return
                    }
                    try {
                        VelaCredentialVault.persistEncryptedCredential(
                            context = this@SessionActivity,
                            hostKey = hostKey,
                            username = username,
                            passwordChars = passChars,
                            authenticatedCipher = authedCipher
                        )
                        hasSavedBiometricCredential = true
                    } catch (t: Throwable) {
                        VelaCredentialVault.wipeChars(passChars)
                        rfbError = getString(R.string.session_bio_save_failed_format, t.message.orEmpty())
                        return
                    }
                    startRfbUnlockWithChars(username, passChars, autoType)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    activeBiometricPrompt = null
                    biometricPromptInFlight = false
                    VelaCredentialVault.wipeChars(passChars)
                    if (errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
                        errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
                        errorCode == BiometricPrompt.ERROR_CANCELED
                    ) {
                        showToast(getString(R.string.session_bio_save_cancelled_unlock), 2000L)
                    } else {
                        rfbError = getString(R.string.session_bio_auth_failed_format, errString)
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_remember_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_remember_password_sub))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.common_cancel))
            .build()

        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            VelaCredentialVault.wipeChars(passChars)
            rfbError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
        }
    }

    private fun startRfbUnlock(username: String, password: String, autoType: Boolean) {
        startRfbUnlockWithChars(username, password.toCharArray(), autoType)
    }

    private fun startRfbUnlockWithChars(username: String, passwordChars: CharArray, autoType: Boolean) {
        if (rfbConnecting || !isMacLocked || isFinishing || isDestroyed) {
            VelaCredentialVault.wipeChars(passwordChars)
            return
        }
        sessionHub.activeSlot?.let { active ->
            rfbCandidates = VelaRfbClient.buildRfbEndpoints(
                lanIp = active.spec.lanIp,
                remoteIp = active.spec.remoteIp,
                verifiedConnectedAddr = active.connectedAddr
            )
        }
        if (rfbCandidates.isEmpty()) {
            VelaCredentialVault.wipeChars(passwordChars)
            rfbError = getString(R.string.session_host_addr_not_configured)
            return
        }
        // Persist username only for this host (NEVER persist plaintext password!)
        val cleanUsername = username.trim()
        val activeSlot = sessionHub.activeSlot
        val previousSavedUsername = activeSlot?.spec?.rfbUsername?.trim().orEmpty()
        rfbSuggestedUsername = cleanUsername
        activeSlot?.rfbSuggestedUsername = cleanUsername
        if (cleanUsername.isNotEmpty() && cleanUsername != previousSavedUsername) {
            if (activeSlot != null) {
                activeSlot.spec = activeSlot.spec.copy(rfbUsername = cleanUsername)
            }
            val persistHostId = (activeSlot?.hostId ?: connectHostId).ifBlank { null }
            lifecycleScope.launch(Dispatchers.IO) {
                VelaHostStore.updateHostMetadata(
                    context = this@SessionActivity,
                    hostId = persistHostId,
                    rfbUsername = cleanUsername
                )
            }
        }

        rfbConnecting = true
        rfbConnected = false
        rfbPaused = false
        rfbError = ""
        rfbFrameBitmap = null
        clearPendingUnlockRetry()
        val gen = ++rfbSessionGeneration
        val retryCopy = if (autoType) passwordChars.copyOf() else null
        lifecycleScope.launch(Dispatchers.IO) {
            val cb = object : VelaRfbCallback {
                override fun onRfbConnected(width: Int, height: Int, serverName: String) {
                    android.util.Log.w("VelaRfb", "connected ${width}x${height} autoType=$autoType")
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        rfbConnecting = false
                        rfbConnected = true
                        rfbPaused = false
                        rfbSocketLiveness.onRfbConnectedFresh()
                        rfbError = ""
                        if (retryCopy != null && isMacLocked && showRfbUnlockUi) {
                            scheduleUnlockRetryWatchdog(gen, retryCopy)
                        } else {
                            VelaCredentialVault.wipeChars(retryCopy)
                        }
                    }
                }

                override fun onRfbFrame(width: Int, height: Int, rgba: ByteArray) {
                    if (gen != rfbSessionGeneration || !showRfbUnlockUi || width <= 0 || height <= 0 || rgba.size < width * height * 4) return
                    try {
                        val copied = copyRfbFrameIntoPooledBitmap(gen, width, height, rgba) ?: return
                        mainHandler.post {
                            val shouldApply = synchronized(rfbBitmapLock) {
                                if (gen == rfbSessionGeneration &&
                                    rfbConnected &&
                                    showRfbUnlockUi &&
                                    copied.seq == rfbFrameSeq &&
                                    pendingRfbBitmap === copied.bitmap
                                ) {
                                    displayedRfbBitmap = copied.bitmap
                                    pendingRfbBitmap = null
                                    true
                                } else {
                                    if (copied.seq == rfbFrameSeq && pendingRfbBitmap === copied.bitmap) {
                                        pendingRfbBitmap = null
                                    }
                                    false
                                }
                            }
                            if (shouldApply) {
                                rfbFrameBitmap = copied.imageBitmap
                            }
                        }
                    } catch (_: Throwable) {
                    }
                }

                override fun onRfbError(message: String) {
                    android.util.Log.w("VelaRfb", "error: $message")
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        val nowMs = SystemClock.uptimeMillis()
                        val shouldFallback = rfbSocketLiveness.consumeFallbackToFreshReconnect(gen, nowMs)
                        val fallbackChars = if (shouldFallback) pendingUnlockRetryChars?.copyOf() else null
                        clearPendingUnlockRetry()
                        VelaCredentialVault.wipeChars(retryCopy)
                        rfbConnecting = false
                        rfbConnected = false
                        rfbPaused = false
                        rfbFrameBitmap = null
                        rfbSocketLiveness.onRfbDisconnected()
                        if (shouldFallback && isMacLocked && showRfbUnlockUi && !isFinishing && !isDestroyed) {
                            if (fallbackChars != null && fallbackChars.isNotEmpty() && rfbSuggestedUsername.isNotBlank()) {
                                rfbError = ""
                                showToast(getString(R.string.session_rfb_rebuilding), 1800L)
                                startRfbUnlockWithChars(rfbSuggestedUsername, fallbackChars, autoType = true)
                            } else {
                                VelaCredentialVault.wipeChars(fallbackChars)
                                rfbError = getString(R.string.session_rfb_disconnected)
                                biometricAutoUnlock.onLockEntered(currentVaultHostKey())
                                maybeTriggerAutoBiometricUnlock()
                            }
                        } else {
                            VelaCredentialVault.wipeChars(fallbackChars)
                            rfbError = message
                        }
                    }
                }

                override fun onRfbDisconnected(reason: String) {
                    android.util.Log.w("VelaRfb", "disconnected: $reason")
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        val nowMs = SystemClock.uptimeMillis()
                        val shouldFallback = rfbSocketLiveness.consumeFallbackToFreshReconnect(gen, nowMs)
                        val fallbackChars = if (shouldFallback) pendingUnlockRetryChars?.copyOf() else null
                        clearPendingUnlockRetry()
                        VelaCredentialVault.wipeChars(retryCopy)
                        rfbConnecting = false
                        rfbConnected = false
                        rfbPaused = false
                        rfbFrameBitmap = null
                        rfbSocketLiveness.onRfbDisconnected()
                        if (shouldFallback && isMacLocked && showRfbUnlockUi && !isFinishing && !isDestroyed) {
                            if (fallbackChars != null && fallbackChars.isNotEmpty() && rfbSuggestedUsername.isNotBlank()) {
                                rfbError = ""
                                showToast(getString(R.string.session_rfb_rebuilding), 1800L)
                                startRfbUnlockWithChars(rfbSuggestedUsername, fallbackChars, autoType = true)
                            } else {
                                VelaCredentialVault.wipeChars(fallbackChars)
                                rfbError = getString(R.string.session_rfb_disconnected)
                                biometricAutoUnlock.onLockEntered(currentVaultHostKey())
                                maybeTriggerAutoBiometricUnlock()
                            }
                        } else {
                            VelaCredentialVault.wipeChars(fallbackChars)
                        }
                    }
                }
            }
            val ok = try {
                rfbOpMutex.withLock {
                    val ephemeralPass = String(passwordChars)
                    rfbClient.connect(rfbCandidates, username, ephemeralPass, autoType, cb)
                }
            } finally {
                VelaCredentialVault.wipeChars(passwordChars)
            }
            if (!ok) {
                mainHandler.post {
                    if (gen != rfbSessionGeneration) return@post
                    clearPendingUnlockRetry()
                    VelaCredentialVault.wipeChars(retryCopy)
                    rfbConnecting = false
                    rfbConnected = false
                    rfbPaused = false
                    rfbSocketLiveness.onRfbDisconnected()
                    if (rfbError.isBlank()) {
                        rfbError = getString(R.string.session_rfb_connect_failed)
                    }
                }
            }
        }
    }

    private fun currentLockDecision(lockedOverride: Boolean? = null): LockScreenDecision =
        WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = sessionStore.current.hostOs,
            desktopState = activeDesktopStateV2,
            legacyLocked = lockedOverride ?: isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable,
            hostProtocolExtVersion = activeHostProtocolExtVersion,
            hostSupportsDesktopStateV2 = activeHostSupportsDesktopStateV2
        )

    private fun submitQuicUnlockRequest(username: String, secret: String, autoSubmit: Boolean = true) {
        if (secret.isEmpty()) return
        val activeSlot = sessionHub.activeSlot ?: return
        submitQuicUnlockRequestChars(
            username = username,
            secretChars = secret.toCharArray(),
            autoSubmit = autoSubmit,
            targetHostId = activeSlot.hostId,
            targetSlot = activeSlot
        )
    }

    private fun submitQuicUnlockRequestChars(
        username: String,
        secretChars: CharArray,
        autoSubmit: Boolean,
        targetHostId: String,
        targetSlot: HostSessionSlot<Surface>
    ) {
        if (secretChars.isEmpty()) {
            VelaCredentialVault.wipeChars(secretChars)
            return
        }
        val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
            targetHostId = targetHostId,
            targetSlot = targetSlot,
            activeHostId = sessionHub.activeHostId,
            currentSlotForTarget = sessionHub.getSlot(targetHostId),
            isRemoteLockedUi = currentLockDecision().isLocked,
            intentionalDisconnect = intentionalDisconnect,
            isFinishing = isFinishing,
            isDestroyed = isDestroyed
        )
        if (!canDeliver) {
            VelaCredentialVault.wipeChars(secretChars)
            return
        }
        val cleanUser = username.trim().ifBlank { rfbSuggestedUsername.trim() }
        if (cleanUser.isNotEmpty()) {
            rfbSuggestedUsername = cleanUser
            targetSlot.rfbSuggestedUsername = cleanUser
            if (cleanUser != targetSlot.spec.rfbUsername.trim()) {
                targetSlot.spec = targetSlot.spec.copy(rfbUsername = cleanUser)
                lifecycleScope.launch(Dispatchers.IO) {
                    VelaHostStore.updateHostMetadata(
                        context = this@SessionActivity,
                        hostId = targetSlot.hostId.ifBlank { null },
                        rfbUsername = cleanUser
                    )
                }
            }
        }
        val reqId = nextUnlockRequestId.getAndIncrement().coerceAtLeast(1)
        activeUnlockRequestId = reqId
        activeUnlockRequestHostId = targetHostId
        quicUnlockSubmitting = true
        quicUnlockError = ""
        windowsUnlockError = ""
        val sent = try {
            // NEVER log secretChars!
            targetSlot.effectiveNativeClient()?.sendUnlockSessionRequest(
                requestId = reqId,
                username = cleanUser,
                secret = String(secretChars),
                autoSubmit = autoSubmit
            ) == true
        } finally {
            VelaCredentialVault.wipeChars(secretChars)
        }
        targetSlot.onUnlockSubmission(sent, SystemClock.elapsedRealtime())
        if (!sent) {
            quicUnlockSubmitting = false
            val err = getString(R.string.session_quic_unlock_send_failed)
            quicUnlockError = err
            windowsUnlockError = err
            showToast(err, 2200L)
            return
        }
        quicUnlockTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        val timeoutTask = Runnable {
            if (activeUnlockRequestId == reqId && quicUnlockSubmitting) {
                quicUnlockSubmitting = false
                val err = getString(R.string.session_quic_unlock_timeout)
                quicUnlockError = err
                windowsUnlockError = err
                showToast(err, 2200L)
            }
        }
        quicUnlockTimeoutRunnable = timeoutTask
        mainHandler.postDelayed(timeoutTask, 12_000L)
        showToast(getString(R.string.session_quic_unlocking_host_format, WindowsLockUnlockPolicy.hostDisplayLabel(sessionStore.current.hostOs)), 1800L)
    }

    private fun triggerQuicBiometricDecryptUnlock() {
        if (biometricPromptInFlight || quicUnlockSubmitting || isFinishing || isDestroyed || !currentLockDecision().useQuicUnlockSession) return
        val targetSlot = sessionHub.activeSlot ?: return
        val target = BiometricUnlockGate.PromptTarget(targetSlot)
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val cipher = VelaCredentialVault.createDecryptCipher(this, hostKey)
        if (cipher == null) {
            hasSavedBiometricCredential = false
            val err = getString(R.string.session_bio_key_invalidated)
            quicUnlockError = err
            windowsUnlockError = err
            return
        }
        biometricPromptInFlight = true
        quicUnlockError = ""
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        lateinit var prompt: BiometricPrompt
        prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (!finishUnlockPrompt(prompt, target)) return
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        quicUnlockError = getString(R.string.session_bio_verify_failed)
                        windowsUnlockError = quicUnlockError
                        return
                    }
                    val decryptedChars = VelaCredentialVault.decryptPassword(
                        this@SessionActivity,
                        hostKey,
                        authedCipher
                    )
                    if (decryptedChars == null || decryptedChars.isEmpty()) {
                        VelaCredentialVault.wipeChars(decryptedChars)
                        hasSavedBiometricCredential = false
                        quicUnlockError = getString(R.string.session_bio_decrypt_cred_failed)
                        windowsUnlockError = quicUnlockError
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = currentLockDecision().isLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    BiometricUnlockGate.deliverOrWipe(decryptedChars, canDeliver) { chars ->
                        val user = VelaCredentialVault.getSavedUsername(this@SessionActivity, hostKey)
                            ?.takeIf { it.isNotBlank() }
                            ?: rfbSuggestedUsername.trim()
                        submitQuicUnlockRequestChars(
                            username = user,
                            secretChars = chars,
                            autoSubmit = true,
                            targetHostId = targetHostId,
                            targetSlot = targetSlot
                        )
                    }
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    if (!finishUnlockPrompt(prompt, target)) return
                    if (errorCode != BiometricPrompt.ERROR_USER_CANCELED &&
                        errorCode != BiometricPrompt.ERROR_NEGATIVE_BUTTON &&
                        errorCode != BiometricPrompt.ERROR_CANCELED
                    ) {
                        quicUnlockError = getString(R.string.session_bio_failed_format, errString)
                        windowsUnlockError = quicUnlockError
                        showToast(quicUnlockError, 2000L)
                    }
                }
            }
        )
        val hostLabel = WindowsLockUnlockPolicy.hostDisplayLabel(sessionStore.current.hostOs)
        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_prompt_unlock_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_prompt_quic_sub_format, hostLabel))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.session_bio_negative_manual))
            .build()
        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            quicUnlockError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
            windowsUnlockError = quicUnlockError
        }
    }

    private fun triggerQuicBiometricEncryptAndUnlock(
        username: String,
        secret: String,
        autoSubmit: Boolean
    ) {
        if (biometricPromptInFlight || quicUnlockSubmitting || isFinishing || isDestroyed || !currentLockDecision().useQuicUnlockSession) return
        val targetSlot = sessionHub.activeSlot ?: return
        val target = BiometricUnlockGate.PromptTarget(targetSlot)
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val passChars = secret.toCharArray()
        val cipher = try {
            VelaCredentialVault.createEncryptCipher(hostKey)
        } catch (t: Throwable) {
            VelaCredentialVault.wipeChars(passChars)
            quicUnlockError = getString(R.string.session_bio_init_key_failed_format, t.message.orEmpty())
            windowsUnlockError = quicUnlockError
            return
        }
        biometricPromptInFlight = true
        quicUnlockError = ""
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        lateinit var prompt: BiometricPrompt
        prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (!finishUnlockPrompt(prompt, target)) {
                        VelaCredentialVault.wipeChars(passChars)
                        return
                    }
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        VelaCredentialVault.wipeChars(passChars)
                        quicUnlockError = getString(R.string.session_bio_encrypt_failed)
                        windowsUnlockError = quicUnlockError
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = currentLockDecision().isLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    if (!canDeliver) {
                        VelaCredentialVault.wipeChars(passChars)
                        return
                    }
                    try {
                        VelaCredentialVault.persistEncryptedCredential(
                            context = this@SessionActivity,
                            hostKey = hostKey,
                            username = username.ifBlank { rfbSuggestedUsername.ifBlank { "user" } },
                            passwordChars = passChars,
                            authenticatedCipher = authedCipher
                        )
                        hasSavedBiometricCredential = true
                    } catch (t: Throwable) {
                        VelaCredentialVault.wipeChars(passChars)
                        quicUnlockError = getString(R.string.session_bio_save_failed_format, t.message.orEmpty())
                        windowsUnlockError = quicUnlockError
                        return
                    }
                    showWindowsPasswordDialog = false
                    submitQuicUnlockRequestChars(
                        username = username,
                        secretChars = passChars,
                        autoSubmit = autoSubmit,
                        targetHostId = targetHostId,
                        targetSlot = targetSlot
                    )
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    VelaCredentialVault.wipeChars(passChars)
                    if (!finishUnlockPrompt(prompt, target)) return
                    if (errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
                        errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
                        errorCode == BiometricPrompt.ERROR_CANCELED
                    ) {
                        showToast(getString(R.string.session_bio_save_cancelled_submit), 2000L)
                    } else {
                        quicUnlockError = getString(R.string.session_bio_auth_failed_format, errString)
                        windowsUnlockError = quicUnlockError
                    }
                }
            }
        )
        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_remember_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_remember_cred_sub))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.common_cancel))
            .build()
        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            VelaCredentialVault.wipeChars(passChars)
            quicUnlockError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
            windowsUnlockError = quicUnlockError
        }
    }

    private fun sendWindowsSas() {
        if (!currentLockDecision().canSendSas) return
        client.sendKeyTap(
            macKeycode = WindowsLockUnlockPolicy.SAS_MAC_KEYCODE,
            modifiers = WindowsLockUnlockPolicy.SAS_MODIFIERS
        )
        showToast(getString(R.string.session_sent_ctrl_alt_del), 1500L)
    }

    private fun copyRfbFrameIntoPooledBitmap(
        gen: Long,
        width: Int,
        height: Int,
        rgba: ByteArray
    ): CopiedRfbFrame? {
        synchronized(rfbBitmapLock) {
            if (gen != rfbSessionGeneration || !showRfbUnlockUi) return null
            val poolCount = rfbBitmapPool.size
            var target: Bitmap? = null
            var targetSlot = -1
            for (offset in 0 until poolCount) {
                val i = (rfbNextSlot + offset) % poolCount
                val candidate = rfbBitmapPool[i]
                if (candidate != null &&
                    candidate !== displayedRfbBitmap &&
                    candidate !== pendingRfbBitmap &&
                    !candidate.isRecycled &&
                    candidate.width == width &&
                    candidate.height == height
                ) {
                    target = candidate
                    targetSlot = i
                    break
                }
            }
            if (target == null) {
                for (offset in 0 until poolCount) {
                    val i = (rfbNextSlot + offset) % poolCount
                    val slot = rfbBitmapPool[i]
                    if (slot == null || (slot !== displayedRfbBitmap && slot !== pendingRfbBitmap)) {
                        targetSlot = i
                        break
                    }
                }
                target = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                if (targetSlot >= 0) {
                    // Never synchronously recycle old bitmaps; NativeAllocationRegistry reclaims safely after RenderThread finishes.
                    rfbBitmapPool[targetSlot] = target
                }
            }
            if (targetSlot >= 0) {
                rfbNextSlot = (targetSlot + 1) % poolCount
            }
            target.copyPixelsFromBuffer(ByteBuffer.wrap(rgba))
            rfbFrameSeq += 1L
            pendingRfbBitmap = target
            return CopiedRfbFrame(seq = rfbFrameSeq, bitmap = target, imageBitmap = target.asImageBitmap())
        }
    }

    private fun clearPooledRfbBitmaps() {
        rfbFrameBitmap = null
        synchronized(rfbBitmapLock) {
            rfbFrameSeq += 1L
            displayedRfbBitmap = null
            pendingRfbBitmap = null
            rfbNextSlot = 0
            for (i in rfbBitmapPool.indices) {
                // Drop pool references without synchronous recycle() so Compose RenderThread never hits a recycled bitmap.
                rfbBitmapPool[i] = null
            }
        }
    }

    private fun submitWindowsUnlockPassword(password: String) {
        if (password.isEmpty()) return
        val activeSlot = sessionHub.activeSlot ?: return
        submitWindowsUnlockPasswordChars(password.toCharArray(), activeSlot.hostId, activeSlot)
    }

    private fun submitWindowsUnlockPasswordChars(
        passwordChars: CharArray,
        targetHostId: String,
        targetSlot: HostSessionSlot<Surface>
    ) {
        if (passwordChars.isEmpty()) {
            VelaCredentialVault.wipeChars(passwordChars)
            return
        }
        val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
            targetHostId = targetHostId,
            targetSlot = targetSlot,
            activeHostId = sessionHub.activeHostId,
            currentSlotForTarget = sessionHub.getSlot(targetHostId),
            isRemoteLockedUi = isMacLocked,
            intentionalDisconnect = intentionalDisconnect,
            isFinishing = isFinishing,
            isDestroyed = isDestroyed
        )
        if (!canDeliver) {
            VelaCredentialVault.wipeChars(passwordChars)
            return
        }
        clearPendingUnlockRetry()
        val retryCopy = if (isMacLocked && currentLockDecision().canSendSas) {
            passwordChars.copyOf()
        } else {
            null
        }
        sendWindowsUnlockPasswordCharsNow(passwordChars, targetHostId, targetSlot)
        showToast(getString(R.string.session_waking_unlocking_win), 1800L)
        if (retryCopy != null) {
            scheduleWindowsUnlockRetryWatchdog(retryCopy, targetHostId, targetSlot)
        }
    }

    private fun sendWindowsUnlockPasswordCharsNow(
        passwordChars: CharArray,
        targetHostId: String,
        targetSlot: HostSessionSlot<Surface>
    ) {
        try {
            val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                targetHostId = targetHostId,
                targetSlot = targetSlot,
                activeHostId = sessionHub.activeHostId,
                currentSlotForTarget = sessionHub.getSlot(targetHostId),
                isRemoteLockedUi = isMacLocked,
                intentionalDisconnect = intentionalDisconnect,
                isFinishing = isFinishing,
                isDestroyed = isDestroyed
            )
            if (canDeliver) {
                targetSlot.effectiveNativeClient()?.sendTextCommit(String(passwordChars), bracketedPasteIfMultiline = false)
            }
        } finally {
            VelaCredentialVault.wipeChars(passwordChars)
        }
        val returnDelayMs = maxOf(
            WindowsLockUnlockPolicy.PASSWORD_ENTER_DELAY_MS,
            WINDOWS_UNLOCK_FALLBACK_RETURN_DELAY_MS
        )
        mainHandler.postDelayed({
            if (
                BiometricUnlockGate.canDeliverUnlockedCredential(
                    targetHostId = targetHostId,
                    targetSlot = targetSlot,
                    activeHostId = sessionHub.activeHostId,
                    currentSlotForTarget = sessionHub.getSlot(targetHostId),
                    isRemoteLockedUi = isMacLocked,
                    intentionalDisconnect = intentionalDisconnect,
                    isFinishing = isFinishing,
                    isDestroyed = isDestroyed
                ) &&
                sessionStore.current.isConnected &&
                currentLockDecision().canSendSas
            ) {
                targetSlot.effectiveNativeClient()?.sendKeyTap(WindowsLockUnlockPolicy.RETURN_MAC_KEYCODE)
            }
        }, returnDelayMs)
    }

    private fun scheduleWindowsUnlockRetryWatchdog(
        passwordCopy: CharArray,
        targetHostId: String,
        targetSlot: HostSessionSlot<Surface>
    ) {
        clearPendingUnlockRetry()
        pendingUnlockRetryChars = passwordCopy
        val r = Runnable {
            unlockRetryRunnable = null
            val retryChars = pendingUnlockRetryChars
            pendingUnlockRetryChars = null
            if (retryChars == null) return@Runnable
            val decision = currentLockDecision()
            if (
                sessionStore.current.isConnected &&
                BiometricUnlockGate.canDeliverUnlockedCredential(
                    targetHostId = targetHostId,
                    targetSlot = targetSlot,
                    activeHostId = sessionHub.activeHostId,
                    currentSlotForTarget = sessionHub.getSlot(targetHostId),
                    isRemoteLockedUi = isMacLocked,
                    intentionalDisconnect = intentionalDisconnect,
                    isFinishing = isFinishing,
                    isDestroyed = isDestroyed
                ) &&
                !decision.useMacRfb &&
                decision.canSendSas
            ) {
                sendWindowsUnlockPasswordCharsNow(retryChars, targetHostId, targetSlot)
                showToast(getString(R.string.session_retrying_unlock_win), 1800L)
            } else {
                VelaCredentialVault.wipeChars(retryChars)
            }
        }
        unlockRetryRunnable = r
        mainHandler.postDelayed(r, UNLOCK_RETRY_WATCHDOG_MS)
    }

    private fun triggerWindowsBiometricDecryptUnlock() {
        if (biometricPromptInFlight || isFinishing || isDestroyed || !currentLockDecision().showWindowsUnlockBar) return
        val targetSlot = sessionHub.activeSlot ?: return
        val target = BiometricUnlockGate.PromptTarget(targetSlot)
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val cipher = VelaCredentialVault.createDecryptCipher(this, hostKey)
        if (cipher == null) {
            hasSavedBiometricCredential = false
            windowsUnlockError = getString(R.string.session_bio_key_invalidated_pin)
            showWindowsPasswordDialog = true
            return
        }

        biometricPromptInFlight = true
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        lateinit var prompt: BiometricPrompt
        prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (!finishUnlockPrompt(prompt, target)) return
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        windowsUnlockError = getString(R.string.session_bio_verify_failed_pin)
                        showWindowsPasswordDialog = true
                        return
                    }
                    val decryptedChars = VelaCredentialVault.decryptPassword(
                        this@SessionActivity,
                        hostKey,
                        authedCipher
                    )
                    if (decryptedChars == null || decryptedChars.isEmpty()) {
                        VelaCredentialVault.wipeChars(decryptedChars)
                        hasSavedBiometricCredential = false
                        windowsUnlockError = getString(R.string.session_bio_decrypt_cred_failed)
                        showWindowsPasswordDialog = true
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = isMacLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    BiometricUnlockGate.deliverOrWipe(decryptedChars, canDeliver) { chars ->
                        submitWindowsUnlockPasswordChars(chars, targetHostId, targetSlot)
                    }
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    if (!finishUnlockPrompt(prompt, target)) return
                    if (errorCode != BiometricPrompt.ERROR_USER_CANCELED &&
                        errorCode != BiometricPrompt.ERROR_NEGATIVE_BUTTON &&
                        errorCode != BiometricPrompt.ERROR_CANCELED
                    ) {
                        windowsUnlockError = getString(R.string.session_bio_failed_format, errString)
                        showToast(getString(R.string.session_bio_failed_format, errString), 2000L)
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_prompt_unlock_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_prompt_win_sub))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.session_bio_negative_manual))
            .build()

        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            windowsUnlockError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
            showWindowsPasswordDialog = true
        }
    }

    private fun triggerWindowsBiometricEncryptAndUnlock(password: String) {
        if (biometricPromptInFlight || isFinishing || isDestroyed || !currentLockDecision().showWindowsUnlockBar) return
        val targetSlot = sessionHub.activeSlot ?: return
        val target = BiometricUnlockGate.PromptTarget(targetSlot)
        val targetHostId = targetSlot.hostId
        val hostKey = currentVaultHostKey()
        val passChars = password.toCharArray()
        val cipher = try {
            VelaCredentialVault.createEncryptCipher(hostKey)
        } catch (t: Throwable) {
            VelaCredentialVault.wipeChars(passChars)
            windowsUnlockError = getString(R.string.session_bio_init_key_failed_format, t.message.orEmpty())
            return
        }

        biometricPromptInFlight = true
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        lateinit var prompt: BiometricPrompt
        prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (!finishUnlockPrompt(prompt, target)) {
                        VelaCredentialVault.wipeChars(passChars)
                        return
                    }
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        VelaCredentialVault.wipeChars(passChars)
                        windowsUnlockError = getString(R.string.session_bio_encrypt_failed)
                        return
                    }
                    val canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                        targetHostId = targetHostId,
                        targetSlot = targetSlot,
                        activeHostId = sessionHub.activeHostId,
                        currentSlotForTarget = sessionHub.getSlot(targetHostId),
                        isRemoteLockedUi = isMacLocked,
                        intentionalDisconnect = intentionalDisconnect,
                        isFinishing = isFinishing,
                        isDestroyed = isDestroyed
                    )
                    if (!canDeliver) {
                        VelaCredentialVault.wipeChars(passChars)
                        return
                    }
                    try {
                        VelaCredentialVault.persistEncryptedCredential(
                            context = this@SessionActivity,
                            hostKey = hostKey,
                            username = rfbSuggestedUsername.ifBlank { "windows" },
                            passwordChars = passChars,
                            authenticatedCipher = authedCipher
                        )
                        hasSavedBiometricCredential = true
                    } catch (t: Throwable) {
                        VelaCredentialVault.wipeChars(passChars)
                        windowsUnlockError = getString(R.string.session_bio_save_failed_format, t.message.orEmpty())
                        return
                    }
                    showWindowsPasswordDialog = false
                    submitWindowsUnlockPasswordChars(passChars, targetHostId, targetSlot)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    VelaCredentialVault.wipeChars(passChars)
                    if (!finishUnlockPrompt(prompt, target)) return
                    if (errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
                        errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
                        errorCode == BiometricPrompt.ERROR_CANCELED
                    ) {
                        showToast(getString(R.string.session_bio_save_cancelled_submit), 2000L)
                    } else {
                        windowsUnlockError = getString(R.string.session_bio_auth_failed_format, errString)
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(getString(R.string.session_bio_remember_pin_title_format, connectHostName))
            .setSubtitle(getString(R.string.session_bio_remember_cred_sub))
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText(getString(R.string.common_cancel))
            .build()

        activeBiometricPrompt = prompt
        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            activeBiometricPrompt = null
            biometricPromptInFlight = false
            VelaCredentialVault.wipeChars(passChars)
            windowsUnlockError = getString(R.string.session_bio_start_failed_format, t.message.orEmpty())
        }
    }

    private fun stopRfbUnlock(hideUi: Boolean) {
        rfbSessionGeneration++
        clearPendingUnlockRetry()
        if (hideUi) {
            cancelActiveBiometricPrompt()
        } else {
            autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
            autoBiometricRunnable = null
        }
        rfbConnecting = false
        rfbConnected = false
        rfbPaused = false
        rfbSocketLiveness.onRfbDisconnected()
        clearPooledRfbBitmaps()
        rfbError = ""
        if (hideUi) {
            showRfbUnlockUi = false
            manualRfbUnlockRequested = false
        }
        val rfb = rfbClient
        sessionTeardownExecutor.execute {
            rfb.disconnect()
        }
    }

    private fun onSlotNdkFirstFrame(hostId: String, generation: Int, width: Int, height: Int) {
        if (intentionalDisconnect || !isActiveSlotGeneration(hostId, generation)) return
        sessionHub.getSlot(hostId)?.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        pendingLockedStillBuffer.clear()
        val tokenSnapshot = switchTransitionCoordinator.currentToken
        mainHandler.post {
            onActiveHostFrameRendered(
                hostId = hostId,
                generation = generation,
                width = width,
                height = height,
                gopStartNs = 0L, // Cold start only. Polling supplies the exact output for switches.
                capturedToken = tokenSnapshot
            )
        }
    }

    private fun activeVideoGuard(slot: HostSessionSlot<Surface>, generation: Int): StillFrameGuard? {
        if (intentionalDisconnect || sessionHub.activeSlot !== slot || slot.intentionalDisconnect) return null
        val connection = slot.connection
        return connection.stillFrameGuard.takeIf { connection.generation == generation }
    }

    private fun onSlotNdkVideoStats(
        slot: HostSessionSlot<Surface>,
        generation: Int,
        fps: Int,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int
    ) {
        val guard = activeVideoGuard(slot, generation) ?: return
        presenter?.onExternalFpsReport(guard, fps, gopId, frameId, width, height)
    }

    private fun onSlotNdkVideoFrameMeta(
        slot: HostSessionSlot<Surface>,
        generation: Int,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int
    ) {
        val guard = activeVideoGuard(slot, generation) ?: return
        slot.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        pendingLockedStillBuffer.clear()
        presenter?.onExternalVideoFrameMeta(guard, gopId, frameId, width, height, renderedFramesDelta = 1)
    }

    private fun onSlotVideoFrame(
        slot: HostSessionSlot<Surface>,
        generation: Int,
        gopId: Int,
        frameId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
        codec: Int,
        flags: Int,
        payload: ByteArray
    ) {
        val guard = activeVideoGuard(slot, generation) ?: return
        slot.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        pendingLockedStillBuffer.clear()
        val hostId = slot.hostId
        val keyframeReceivedNs = if (flags and 0x01 != 0) System.nanoTime() else 0L
        if (videoDecodeRoute.ndkActive) {
            val activeTelemetry = slot.effectiveNativeClient()?.pollNdkTelemetry()
            if (!NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(
                    ndkActive = true,
                    ndkTelemetry = activeTelemetry
                )
            ) {
                VelaDiagnosticLog.i(
                    "Video",
                    "Ignoring stale surface-transition fallback frame while NDK decoder is healthy host=$hostId ${width}x${height}"
                )
                return
            }
        }
        val fallback = videoDecodeRoute.onKotlinVideoFrame { it.isValid }
        if (fallback.shouldDetachNdk) {
            ndkFallbackLatchedForConnection = true
            sessionHub.getSlot(hostId)?.effectiveNativeClient()?.let {
                syncUnlockedStillOverlayCapability(hostId, it)
            }
            android.util.Log.w("Vela", "NDK video decoder fell back to Kotlin MediaCodec; re-attaching surface")
            VelaDiagnosticLog.w(
                "Video",
                "NDK video decoder fell back to Kotlin MediaCodec host=$hostId gen=$generation ${width}x${height} codec=$codec"
            )
            stopNdkTelemetryPolling()
            sessionHub.detachAllSurfaces()
            presenter?.setTargetRefreshHz(effectiveTargetRefreshHz().toFloat())
            fallback.surfaceToReattachToKotlin?.let { surf ->
                val isKeyframe = (flags and 0x01) != 0
                presenter?.attachSurface(surf, requestKeyframe = !isKeyframe && helloAckedForCurrentConn)
            }
            if (width > 0 && height > 0) {
                mainHandler.post {
                    if (isActiveSlotGeneration(hostId, generation) && !switchTransitionCoordinator.isBlockingInput) {
                        updateRemoteVideoSize(width, height)
                    }
                }
            }
        }
        // Do NOT mark hasFirstFrame or clear switch transition on packet arrival / enqueue:
        // FrameSurfacePresenter invokes onVideoFrameRendered strictly
        // AFTER MediaCodec.releaseOutputBuffer(index, true) renders a real decoded frame.
        presenter?.submitVideoFrame(guard, gopId, frameId, ptsUs, width, height, codec, flags, payload, keyframeReceivedNs)
    }

    private fun flushPendingLockedStillIfReady(slot: HostSessionSlot<Surface>) {
        val pending = pendingLockedStillBuffer.takeForGuard(slot.connection.stillFrameGuard) ?: return
        if (shouldAcceptStillOverlay(
                ndkActive = videoDecodeRoute.ndkActive,
                isRemoteLocked = remoteLockedFlag.get(),
                isSecurePromptCaptureActive = remoteSecurePromptStillFlag.get()
            )
        ) {
            presenter?.submitStillFrame(
                pending.guard, pending.gopId, pending.frameId, pending.width, pending.height, pending.payload
            )
        }
    }

    private fun onSlotStillFrame(
        slot: HostSessionSlot<Surface>,
        generation: Int,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        format: Int,
        payload: ByteArray
    ) {
        val guard = activeVideoGuard(slot, generation) ?: return
        slot.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        // In NDK zero-GC mode, never cover the live HWC SurfaceView with 250ms-polled desktop
        // StillFrame PNGs (which caused stale-frame-over-motion and layer-composition flicker);
        // only render StillFrame in NDK mode while the remote host is locked (Winlogon GDI preview)
        // or actively streaming a Windows UAC SecurePrompt (canCaptureSecureDesktop=true).
        // First-frame notification fires inside FrameSurfacePresenter ONLY when accepted, decoded,
        // and bound visible onto stillOverlayView.
        if (shouldAcceptStillOverlay(
                ndkActive = videoDecodeRoute.ndkActive,
                isRemoteLocked = remoteLockedFlag.get(),
                isSecurePromptCaptureActive = remoteSecurePromptStillFlag.get()
            )
        ) {
            pendingLockedStillBuffer.clear()
            presenter?.submitStillFrame(guard, gopId, frameId, width, height, payload)
        } else if (videoDecodeRoute.ndkActive) {
            // UniStream StillFrame can arrive before DesktopStateV2(Locked|PreLogon|SecurePrompt) drains on Main.
            // Stash at most 1 connection-scoped frame so a deduplicated static login/UAC still is never lost.
            pendingLockedStillBuffer.stash(guard, gopId, frameId, width, height, payload)
        }
    }

    private fun onSlotCursorUpdate(
        hostId: String,
        generation: Int,
        visible: Boolean,
        inBounds: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        inputEchoSeq: Int,
        pngBytes: ByteArray?
    ) {
        if (intentionalDisconnect || !isActiveSlotGeneration(hostId, generation)) return
        sessionHub.getSlot(hostId)?.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        val updateOrder = cursorUpdateOrderSeq.incrementAndGet()
        if (visible || shapeHash != 0L) {
            latestCursorShapeHash.set(shapeHash)
        }
        if (pngBytes == null || pngBytes.isEmpty()) {
            // Fast path: pose-only / cached-shape update bypasses background PNG executor completely.
            mainHandler.post {
                if (intentionalDisconnect || isDestroyed || isFinishing) return@post
                if (!isActiveSlotGeneration(hostId, generation)) return@post
                if (updateOrder < lastAppliedCursorOrder) return@post
                lastAppliedCursorOrder = updateOrder
                lastAppliedCursorXNorm = xNorm
                lastAppliedCursorYNorm = yNorm
                lastAppliedCursorEchoSeq = inputEchoSeq
                lastAppliedCursorVisible = visible
                lastAppliedCursorInBounds = inBounds
                videoCursorOverlay?.updateFromHost(
                    visible = visible,
                    hotX = hotX,
                    hotY = hotY,
                    width = width,
                    height = height,
                    xNorm = xNorm,
                    yNorm = yNorm,
                    shapeHash = shapeHash,
                    decodedBitmap = null,
                    inBounds = inBounds,
                    inputEchoSeq = inputEchoSeq
                )
                if ((visible || inBounds) && xNorm.isFinite() && yNorm.isFinite()) {
                    trackedCursorXNorm = videoCursorOverlay?.currentXNorm ?: xNorm.coerceIn(0f, 1f)
                    trackedCursorYNorm = videoCursorOverlay?.currentYNorm ?: yNorm.coerceIn(0f, 1f)
                }
            }
            return
        }
        // Offload PNG decode off the 2-worker Tokio QUIC runtime onto dedicated low-priority
        // single-thread executor with latest-cursor coalescing.
        pendingCursorDecode.set(
            PendingCursorUpdate(
                hostId = hostId,
                generation = generation,
                updateOrder = updateOrder,
                visible = visible,
                inBounds = inBounds,
                hotX = hotX,
                hotY = hotY,
                width = width,
                height = height,
                xNorm = xNorm,
                yNorm = yNorm,
                shapeHash = shapeHash,
                inputEchoSeq = inputEchoSeq,
                pngBytes = pngBytes
            )
        )
        if (cursorDecodeScheduled.compareAndSet(false, true)) {
            try {
                cursorDecodeExecutor.execute { drainPendingCursorDecodes() }
            } catch (_: Throwable) {
                cursorDecodeScheduled.set(false)
            }
        }
    }

    private fun toggleRemoteAudioMute() {
        val nextEnabled = !sessionStore.current.remoteAudioEnabled
        sessionStore.setRemoteAudioEnabled(nextEnabled)
        val muted = shouldMuteLocalAudioPlayer(
            isActivityInBackground = sessionHub.isActivityInBackground,
            slotAudioEnabled = nextEnabled
        )
        audioPlayer?.setMuted(muted)
        syncDirectAaudioSinkBinding()
        if (sessionHub.activeSlot != null) {
            sessionHub.setActiveAudioEnabled(nextEnabled)
        } else {
            client.sendAudioControl(nextEnabled && !sessionHub.isActivityInBackground)
        }
        showToast(if (nextEnabled) getString(R.string.session_sound_enabled_toast) else getString(R.string.overlay_more_muted), 1400L)
    }

    private fun clearInterruptedFileTransfers(hostId: String) {
        if (fileTransferRegistry.cleanupHost(hostId)) {
            if (sessionHub.isActive(hostId)) sessionStore.setFileTransferBanner(null)
            showToast(getString(R.string.session_file_disconnected_unconfirmed), 2800L)
        }
    }

    private fun resolveDownloadDir(): File {
        val base = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: filesDir
        return File(base, "Vela").apply { mkdirs() }
    }

    private fun resolvePickedFileMeta(uri: Uri): Pair<String, Long> {
        var displayName: String? = null
        var reportedSize = -1L
        try {
            contentResolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                null,
                null,
                null
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0) {
                        val raw = cursor.getString(nameIdx)
                        if (!raw.isNullOrBlank()) {
                            displayName = VelaFileTransferUtils.sanitizeFilename(raw)
                        }
                    }
                    val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                        reportedSize = cursor.getLong(sizeIdx)
                    }
                }
            }
        } catch (_: Throwable) {
        }
        val safeName = displayName ?: VelaFileTransferUtils.sanitizeFilename(uri.lastPathSegment.orEmpty())
        return safeName to reportedSize
    }

    private fun handlePickedOutgoingFile(uri: Uri) {
        val activeSlot = sessionHub.activeSlot
        val targetClient = activeSlot?.effectiveNativeClient()
        if (activeSlot == null || targetClient == null || !activeSlot.isConnected || !sessionStore.current.isConnected) {
            showToast(getString(R.string.session_not_connected_toast), 1600L)
            return
        }
        val targetHostId = activeSlot.hostId
        val targetGeneration = activeSlot.connectGeneration
        val (filename, reportedSize) = resolvePickedFileMeta(uri)
        if (reportedSize > MAX_INCOMING_FILE_BYTES) {
            showToast(getString(R.string.session_file_limit_cannot_send), 2600L)
            return
        }
        val transferId = nextTransferId.incrementAndGet()
        val preparingBanner = getString(R.string.session_file_preparing_format, filename)
        fileTransferRegistry.setBanner(targetHostId, preparingBanner)
        sessionStore.setFileTransferBanner(preparingBanner)
        lifecycleScope.launch(Dispatchers.IO) {
            val outDir = File(cacheDir, "outgoing").apply { mkdirs() }
            val tempFile = File(outDir, "${targetHostId}_${transferId}_$filename")
            try {
                val (sizeBytes, sha256Hex) = contentResolver.openInputStream(uri)?.use { input ->
                    FileOutputStream(tempFile).use { output ->
                        copyAndHashWithCap(input, output, MAX_INCOMING_FILE_BYTES)
                    }
                } ?: throw IllegalStateException(getString(R.string.session_file_unreadable))

                if (sizeBytes <= 0L) {
                    tempFile.delete()
                    fileTransferRegistry.setBanner(targetHostId, null)
                    withContext(Dispatchers.Main) {
                        if (sessionHub.isActive(targetHostId)) {
                            sessionStore.setFileTransferBanner(null)
                        }
                        showToast(getString(R.string.session_file_empty_not_sent), 2000L)
                    }
                    return@launch
                }

                if (!SlotGenerationGate.isCurrent(sessionHub.getSlot(targetHostId), targetGeneration) ||
                    activeSlot.effectiveNativeClient() !== targetClient || !activeSlot.isConnected) {
                    tempFile.delete()
                    fileTransferRegistry.setBanner(targetHostId, null)
                    withContext(Dispatchers.Main) {
                        if (sessionHub.isActive(targetHostId)) {
                            sessionStore.setFileTransferBanner(null)
                        }
                        showToast(getString(R.string.session_file_disconnected_not_sent), 2000L)
                    }
                    return@launch
                }

                fileTransferRegistry.registerOutgoing(
                    PendingOutgoingFile(
                        hostId = targetHostId,
                        transferId = transferId,
                        filename = filename,
                        tempFile = tempFile,
                        sizeBytes = sizeBytes
                    )
                )
                val offered = targetClient.sendFileOffer(transferId, filename, sizeBytes, sha256Hex)
                withContext(Dispatchers.Main) {
                    if (offered) {
                        if (fileTransferRegistry.getOutgoing(targetHostId, transferId)?.accepted != false) return@withContext
                        val waitingBanner = getString(R.string.session_file_waiting_host_format, filename, VelaFileTransferUtils.formatByteSize(sizeBytes))
                        fileTransferRegistry.setBanner(targetHostId, waitingBanner)
                        if (sessionHub.isActive(targetHostId)) {
                            sessionStore.setFileTransferBanner(waitingBanner)
                        }
                    } else {
                        fileTransferRegistry.removeOutgoingAndDeleteTemp(targetHostId, transferId)
                        fileTransferRegistry.setBanner(targetHostId, null)
                        if (sessionHub.isActive(targetHostId)) {
                            sessionStore.setFileTransferBanner(null)
                        }
                        showToast(getString(R.string.session_file_offer_send_failed), 2000L)
                    }
                }
            } catch (limitErr: FileSizeLimitExceededException) {
                tempFile.delete()
                fileTransferRegistry.setBanner(targetHostId, null)
                withContext(Dispatchers.Main) {
                    if (sessionHub.isActive(targetHostId)) {
                        sessionStore.setFileTransferBanner(null)
                    }
                    showToast(limitErr.message ?: getString(R.string.session_file_limit_cannot_send), 2600L)
                }
            } catch (t: Throwable) {
                tempFile.delete()
                fileTransferRegistry.setBanner(targetHostId, null)
                withContext(Dispatchers.Main) {
                    if (sessionHub.isActive(targetHostId)) {
                        sessionStore.setFileTransferBanner(null)
                    }
                    showToast(getString(R.string.session_file_read_failed_format, t.message.orEmpty()), 2400L)
                }
            }
        }
    }

    private fun respondToDisplayedFileOffer(
        hostId: String,
        offer: PendingIncomingFileOffer,
        accept: Boolean,
        autoAcceptSession: Boolean = false
    ) {
        val slot = sessionHub.activeSlot ?: return
        val targetClient = slot.effectiveNativeClient() ?: return
        if (slot.hostId != hostId || !slot.isConnected ||
            !fileTransferRegistry.claimPendingIncomingOffer(hostId, offer)
        ) return

        val generation = slot.connectGeneration
        if (accept) {
            if (autoAcceptSession) fileTransferRegistry.allowSessionAutoAccept(hostId, generation)
            acceptIncomingFileOffer(offer, hostId, generation, targetClient)
        } else {
            sessionStore.clearIncomingFileOffer(offer.transferId)
            lifecycleScope.launch(Dispatchers.IO) {
                if (isCurrentSlotGeneration(hostId, generation)) {
                    targetClient.sendFileResponse(
                        offer.transferId,
                        accepted = false,
                        reason = getString(R.string.session_file_rejected_by_user)
                    )
                }
            }
            showToast(getString(R.string.session_file_declined_toast_format, offer.filename), 1600L)
        }
    }

    private fun acceptIncomingFileOffer(
        offer: PendingIncomingFileOffer,
        hostId: String,
        generation: Int,
        targetClient: VelaNativeClient
    ) {
        if (sessionHub.isActive(hostId)) {
            sessionStore.clearIncomingFileOffer(offer.transferId)
        }
        fileTransferRegistry.putAcceptedIncoming(hostId, offer)
        lifecycleScope.launch(Dispatchers.IO) {
            val destination = resolveDownloadDir()
            if (!isCurrentSlotGeneration(hostId, generation)) return@launch
            val ready = destination.isDirectory && targetClient.setDownloadDir(destination.absolutePath) &&
                targetClient.authorizeFileTransfer(offer.transferId, offer.sizeBytes)
            val sent = targetClient.sendFileResponse(
                offer.transferId, accepted = ready, reason = if (ready) "" else "download_dir_unavailable"
            )
            if (!ready || !sent) {
                withContext(Dispatchers.Main) {
                    if (!isCurrentSlotGeneration(hostId, generation) ||
                        fileTransferRegistry.removeAcceptedIncoming(hostId, offer.transferId) == null
                    ) return@withContext
                    fileTransferRegistry.setBanner(hostId, null)
                    if (sessionHub.isActive(hostId)) sessionStore.setFileTransferBanner(null)
                    showToast(getString(R.string.session_file_receive_unavailable), 2400L)
                }
            }
        }
        val sizeLabel = if (offer.sizeBytes > 0L) {
            " (${VelaFileTransferUtils.formatByteSize(offer.sizeBytes)})"
        } else {
            ""
        }
        val banner = getString(R.string.session_file_receiving_format, offer.filename, sizeLabel)
        fileTransferRegistry.setBanner(hostId, banner)
        if (sessionHub.isActive(hostId)) {
            sessionStore.setFileTransferBanner(banner)
            showToast(getString(R.string.session_file_receiving_toast_format, offer.filename), 1800L)
        }
    }

    private fun exportToPublicDownloads(sourceFile: File, displayName: String, sizeBytes: Long): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q || !sourceFile.isFile) return false
        return try {
            val safeName = VelaFileTransferUtils.sanitizeFilename(displayName)
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, safeName)
                put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Vela")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val resolver = contentResolver
            val itemUri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return false
            try {
                val copied = checkNotNull(resolver.openOutputStream(itemUri)).use { out ->
                    sourceFile.inputStream().use { input -> input.copyTo(out) }
                }
                check(copied == sizeBytes)
                values.clear()
                values.put(MediaStore.Downloads.IS_PENDING, 0)
                check(resolver.update(itemUri, values, null, null) == 1)
            } catch (e: Exception) {
                runCatching { resolver.delete(itemUri, null, null) }
                return false
            }
            // Delete internal staging file immediately after verified MediaStore export (prevents 2x disk bloat).
            runCatching { sourceFile.delete() }
            true
        } catch (_: Throwable) {
            false
        }
    }

    private fun readUint16BE(data: ByteArray, offset: Int): Int {
        if (offset < 0 || offset + 2 > data.size) return -1
        return ((data[offset].toInt() and 0xFF) shl 8) or (data[offset + 1].toInt() and 0xFF)
    }

    /**
     * Handles Wave 1B offloaded `BinaryAsset (0x07)` frames (`AppIcon`, `WindowThumbnail`,
     * `DisplayThumbnail`, `ClipboardImage`) using the exact cross-platform big-endian framing
     * shared with macOS and Windows hosts — zero Base64 +33% bloat and zero Stream 0 HoL blocking.
     */
    private fun onSlotBinaryAsset(
        hostId: String,
        generation: Int,
        assetKind: Int,
        assetId: Long,
        flags: Int,
        payload: ByteArray
    ) {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        if (!isCurrentSlotGeneration(hostId, generation) || payload.isEmpty()) return
        sessionHub.getSlot(hostId)?.lastInboundTrafficAtMs = SystemClock.uptimeMillis()

        lifecycleScope.launch(Dispatchers.Default) {
            if (!isCurrentSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                return@launch
            }
            try {
                when (assetKind) {
                    VelaNativeClient.ASSET_KIND_APP_ICON -> {
                        if (!isActiveSlotGeneration(hostId, generation)) return@launch
                        val bundleLen = readUint16BE(payload, 0)
                        if (bundleLen <= 0 || 2 + bundleLen >= payload.size) return@launch
                        val bundleId = String(payload, 2, bundleLen, Charsets.UTF_8).trim()
                        if (bundleId.isEmpty()) return@launch
                        val rawPng = payload.copyOfRange(2 + bundleLen, payload.size)
                        val planned = thumbnailBudgeter.bindAppIconResponseTag(hostId, generation)
                        val sampled = decodeSampledBitmapBytes(
                            bytes = rawPng,
                            maxWidth = planned.budget.maxWidth,
                            maxHeight = planned.budget.maxHeight
                        ) ?: return@launch
                        withContext(Dispatchers.Main) {
                            if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                            val inserted = appIconCache.putAllIfValid(mapOf(bundleId to sampled)) {
                                val liveSlot = sessionHub.getSlot(hostId)
                                liveSlot != null &&
                                    !liveSlot.intentionalDisconnect &&
                                    thumbnailBudgeter.isResponseValid(
                                        tag = planned.tag,
                                        activeHostId = sessionHub.activeHostId,
                                        currentSlotGeneration = liveSlot.connectGeneration,
                                        requireActiveHost = true
                                    )
                            }
                            if (inserted > 0) {
                                appIcons = appIconCache.snapshot()
                            }
                        }
                    }

                    VelaNativeClient.ASSET_KIND_WINDOW_THUMBNAIL -> {
                        val isDisplayThumb = (flags and VelaNativeClient.BINARY_ASSET_FLAG_DISPLAY_THUMBNAIL) != 0
                        if (isDisplayThumb) {
                            val displayIdLen = readUint16BE(payload, 0)
                            val metaEnd = 2 + displayIdLen + 4
                            if (displayIdLen <= 0 || metaEnd >= payload.size) return@launch
                            val displayId = String(payload, 2, displayIdLen, Charsets.UTF_8).trim()
                            if (displayId.isEmpty()) return@launch
                            val rawBytes = payload.copyOfRange(metaEnd, payload.size)
                            val tag = thumbnailBudgeter.resolveIncomingTag(
                                hostId = hostId,
                                connectGeneration = generation,
                                kind = ThumbnailKind.DISPLAY_PREVIEW,
                                allowUnsolicited = true
                            ) ?: return@launch
                            val budget = activeDisplayThumbnailBudgets[hostId]
                                ?: ThumbnailRequestBudget(
                                    maxItems = ThumbnailRequestBudgeter.MAX_DISPLAY_ITEMS,
                                    maxWidth = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX,
                                    maxHeight = ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX,
                                    maxTotalEncodedBytes = ThumbnailRequestBudgeter.MAX_DISPLAY_RESPONSE_ENCODED_BYTES,
                                    maxSingleEntryEncodedBytes = ThumbnailRequestBudgeter.MAX_SINGLE_DISPLAY_ENCODED_BYTES
                                )
                            val sampled = decodeSampledBitmapBytes(rawBytes, budget.maxWidth, budget.maxHeight)
                                ?: return@launch
                            val activeDisplayForSlot = sessionHub.getSlot(hostId)?.activeDisplayId.orEmpty()
                            val updates = LinkedHashMap<String, Pair<ImageBitmap, Long>>(2)
                            updates["display:$hostId:$displayId"] = sampled
                            if (displayId == activeDisplayForSlot || activeDisplayForSlot.isBlank()) {
                                updates["host:$hostId"] = sampled
                            }
                            withContext(Dispatchers.Main) {
                                if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                                val inserted = displayPreviewCache.putAllIfValid(updates) {
                                    val liveSlot = sessionHub.getSlot(hostId)
                                    liveSlot != null &&
                                        !liveSlot.intentionalDisconnect &&
                                        thumbnailBudgeter.isResponseValid(
                                            tag = tag,
                                            activeHostId = sessionHub.activeHostId,
                                            currentSlotGeneration = liveSlot.connectGeneration,
                                            requireActiveHost = false
                                        )
                                }
                                if (inserted > 0) {
                                    previewThumbnails = displayPreviewCache.snapshot()
                                }
                            }
                        } else {
                            if (!isActiveSlotGeneration(hostId, generation)) return@launch
                            if (payload.size <= 4) return@launch
                            val windowId = assetId.toInt()
                            val rawBytes = payload.copyOfRange(4, payload.size)
                            val tag = thumbnailBudgeter.resolveIncomingTag(
                                hostId = hostId,
                                connectGeneration = generation,
                                kind = ThumbnailKind.WINDOW_THUMBNAIL,
                                allowUnsolicited = true
                            ) ?: return@launch
                            val budget = activeWindowThumbnailBudget
                                ?: ThumbnailRequestBudget(
                                    maxItems = ThumbnailRequestBudgeter.MAX_WINDOW_ITEMS,
                                    maxWidth = ThumbnailRequestBudgeter.DEFAULT_WINDOW_THUMB_WIDTH_PX,
                                    maxHeight = ThumbnailRequestBudgeter.DEFAULT_WINDOW_THUMB_HEIGHT_PX,
                                    maxTotalEncodedBytes = ThumbnailRequestBudgeter.MAX_WINDOW_RESPONSE_ENCODED_BYTES,
                                    maxSingleEntryEncodedBytes = ThumbnailRequestBudgeter.MAX_SINGLE_WINDOW_ENCODED_BYTES
                                )
                            val sampled = decodeSampledBitmapBytes(rawBytes, budget.maxWidth, budget.maxHeight)
                                ?: return@launch
                            withContext(Dispatchers.Main) {
                                if (isDestroyed || isFinishing || intentionalDisconnect) return@withContext
                                val inserted = windowThumbnailCache.putAllIfValid(mapOf(windowId to sampled)) {
                                    val liveSlot = sessionHub.getSlot(hostId)
                                    liveSlot != null &&
                                        !liveSlot.intentionalDisconnect &&
                                        thumbnailBudgeter.isResponseValid(
                                            tag = tag,
                                            activeHostId = sessionHub.activeHostId,
                                            currentSlotGeneration = liveSlot.connectGeneration,
                                            requireActiveHost = true
                                        )
                                }
                                if (inserted > 0) {
                                    windowThumbnails = windowThumbnailCache.snapshot()
                                }
                            }
                        }
                    }

                    VelaNativeClient.ASSET_KIND_CLIPBOARD_IMAGE -> {
                        if (!isActiveSlotGeneration(hostId, generation)) return@launch
                        val mimeLen = readUint16BE(payload, 0)
                        val mimeEnd = 2 + mimeLen
                        if (mimeLen <= 0 || mimeEnd + 2 > payload.size) return@launch
                        val hashLen = readUint16BE(payload, mimeEnd)
                        val hashStart = mimeEnd + 2
                        val hashEnd = hashStart + hashLen
                        if (hashLen < 0 || hashEnd >= payload.size) return@launch
                        val mime = String(payload, 2, mimeLen, Charsets.UTF_8).trim()
                        val contentHash = String(payload, hashStart, hashLen, Charsets.UTF_8).trim()
                        val rawBytes = payload.copyOfRange(hashEnd, payload.size)
                        if (mime.isEmpty() || rawBytes.isEmpty()) return@launch
                        val dataBase64 = Base64.encodeToString(rawBytes, Base64.NO_WRAP)
                        if (!isActiveSlotGeneration(hostId, generation) || intentionalDisconnect || isDestroyed || isFinishing) {
                            return@launch
                        }
                        clipboardBridge?.applyRemoteImage(
                            mime = mime,
                            dataBase64 = dataBase64,
                            contentHash = contentHash
                        )
                    }
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun onSlotAudioFrame(
        hostId: String,
        generation: Int,
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        codec: Int,
        payload: ByteArray
    ) {
        if (intentionalDisconnect || sessionHub.isActivityInBackground || !isActiveSlotGeneration(hostId, generation)) {
            return
        }
        sessionHub.getSlot(hostId)?.recordInboundTraffic(generation, SystemClock.uptimeMillis())
        audioPlayer?.enqueueFrame(seq, ptsUs, sampleRate, channels, codec, payload)
    }

    private fun onSlotFileReceived(
        hostId: String,
        generation: Int,
        transferId: Long,
        path: String,
        sizeBytes: Long,
        sha256Hex: String
    ) {
        val slot = sessionHub.getSlot(hostId)
        if (!SlotGenerationGate.isCurrent(slot, generation)) {
            runCatching { File(path).delete() }
            return
        }
        val slotClient = slot?.effectiveNativeClient()
        val file = File(path)
        val offer = fileTransferRegistry.removeAcceptedIncoming(hostId, transferId)
        if (offer == null) {
            runCatching { file.delete() }
            fileTransferRegistry.setBanner(hostId, null)
            if (slotClient != null) {
                lifecycleScope.launch(Dispatchers.IO) {
                    slotClient.sendFileProgress(
                        transferId = transferId,
                        bytesDone = 0L,
                        totalBytes = sizeBytes.coerceAtLeast(0L),
                        done = true,
                        error = "unexpected file transfer (no accepted FileOffer)"
                    )
                }
            }
            if (sessionHub.isActive(hostId)) {
                mainHandler.post { sessionStore.setFileTransferBanner(null) }
            }
            android.util.Log.w("Vela", "Discarded unexpected incoming file #$transferId from $hostId without accepted FileOffer")
            return
        }
        if (sizeBytes != offer.sizeBytes || !VelaFileTransferUtils.verifyIncomingFileSha256(offer.sha256Hex, sha256Hex)) {
            runCatching { file.delete() }
            fileTransferRegistry.setBanner(hostId, null)
            if (slotClient != null) {
                lifecycleScope.launch(Dispatchers.IO) {
                    slotClient.sendFileProgress(
                        transferId = transferId,
                        bytesDone = sizeBytes.coerceAtLeast(0L),
                        totalBytes = offer.sizeBytes.coerceAtLeast(sizeBytes).coerceAtLeast(0L),
                        done = true,
                        error = "size or SHA-256 verification failed"
                    )
                }
            }
            mainHandler.post {
                if (sessionHub.isActive(hostId)) {
                    sessionStore.setFileTransferBanner(null)
                }
                showToast(getString(R.string.session_file_checksum_failed), 3000L)
            }
            android.util.Log.w("Vela", "SHA-256 mismatch on incoming file #$transferId; discarded")
            return
        }
        val displayName = VelaFileTransferUtils.sanitizeFilename(offer.filename)
        lifecycleScope.launch(Dispatchers.IO) {
            val exported = exportToPublicDownloads(file, displayName, sizeBytes)
            val current = SlotGenerationGate.isCurrent(sessionHub.getSlot(hostId), generation)
            if (current) {
                slotClient?.sendFileProgress(
                    transferId = transferId, bytesDone = sizeBytes, totalBytes = offer.sizeBytes,
                    done = true, error = if (exported) "" else "commit_failed"
                )
                fileTransferRegistry.setBanner(hostId, null)
            }
            withContext(Dispatchers.Main) {
                if (current && sessionHub.isActive(hostId)) {
                    sessionStore.setFileTransferBanner(null)
                }
                showToast(
                    formatReceivedFileToast(
                        context = this@SessionActivity,
                        displayName = displayName,
                        sizeBytes = sizeBytes,
                        exportedToPublicDownloads = exported,
                        fallbackPath = file.absolutePath
                    ),
                    3200L
                )
            }
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        presenter?.onTrimMemory(level)
    }

    override fun onDestroy() {
        markIntentionalDisconnect()
        clearPendingCursorDecodes()
        cursorDecodeExecutor.shutdownNow()
        audioPlayer?.detachDirectNativeClient()
        imeShiftAnimator?.cancel()
        imeShiftAnimator = null
        cancelImeAnimWatchdog()
        imeSettleRunnable?.let { mainHandler.removeCallbacks(it) }
        imeSettleRunnable = null
        imeSyncState.reset()
        imeGlobalLayoutListener?.let { listener ->
            findViewById<View>(android.R.id.content)?.viewTreeObserver?.let { vto ->
                if (vto.isAlive) vto.removeOnGlobalLayoutListener(listener)
            }
        }
        imeGlobalLayoutListener = null
        stopClientMicCapture(notifyHost = false)
        gamepadRumbleEngine?.stopAll()
        disconnectAllActiveGamepads(sendDisconnectControl = false)
        cancelTvGamepadChordTimer()
        tvGamepadChordDetector.reset()
        unregisterGamepadInputDeviceListener()
        stopTelemetryPingLoop()
        stopStandbyKeepaliveLoop()
        stopNdkTelemetryPolling()
        releaseMousePointerCapture()
        unregisterNetworkRoamingCallback()
        cancelRoamingAndOfflineTimers()
        unregisterThermalStatusListener()
        releaseLowLatencyWifiLock()
        clearPendingUnlockRetry()
        cancelActiveBiometricPrompt()
        cancelResumeProbeTimeout()
        backgroundResumeProbe.reset()
        rfbSocketLiveness.onRfbDisconnected()
        biometricAutoUnlock.reset()
        ambientBadgeHideRunnable?.let { mainHandler.removeCallbacks(it) }
        ambientBadgeHideRunnable = null
        clearPendingDisplaySwitch()
        cancelPendingOrientationVerification()
        cancelFirstFrameWatchdog()
        clearSwitchTransitionPreview()
        clearRotationTransition()
        clearSurfaceResumeCover()
        thumbnailBudgeter.clear()
        displayPreviewCache.clear()
        windowThumbnailCache.clear()
        appIconCache.clear()
        activeDisplayThumbnailBudgets.clear()
        quickPreviewCopyThread?.quitSafely()
        quickPreviewCopyThread = null
        quickPreviewCopyHandler = null
        clearPooledRfbBitmaps()
        clipboardBridge?.release()
        clipboardBridge = null
        activityForegroundForDirectAudio = false
        unbindDirectAaudioSink()
        audioPlayer?.setDirectAaudioHandleListener(null)
        audioPlayer?.release()
        audioPlayer = null
        fileTransferRegistry.cleanupAll()
        heldHardwareInput.clear()
        usbAutoSwitchJob?.cancel()
        usbAutoSwitchJob = null
        if (usbStateReceiverRegistered) {
            usbStateReceiverRegistered = false
            try {
                unregisterReceiver(usbStateReceiver)
            } catch (_: Throwable) {
            }
        }
        if (disconnectReceiverRegistered) {
            disconnectReceiverRegistered = false
            try {
                unregisterReceiver(disconnectReceiver)
            } catch (_: Throwable) {
            }
        }
        val releasedActiveOwnership = ActiveSessionOwnership.default.releaseIfOwner(sessionOwnershipToken)
        if (releasedActiveOwnership) {
            VelaSessionService.stop(this)
        }
        super.onDestroy()
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        inputDispatcher?.release()
        inputDispatcher = null
        if (videoDecodeRoute.onSurfaceDestroyed()) {
            sessionHub.detachAllSurfaces()
        }
        videoCursorOverlay?.clearShapes()
        speechRecognizer?.destroy()
        gestureEngine?.release()
        presenter?.release()
        cancelActiveStandbyRoam("activity-destroy")
        val closedSlots = sessionHub.closeAll(disconnectTransportsImmediately = false)
        for (slot in closedSlots) {
            slot.effectiveNativeClient()?.markPermanentlyClosed()
        }
        val nativeRfb = rfbClient
        sessionTeardownExecutor.execute {
            nativeRfb.disconnect()
            for (slot in closedSlots) {
                slot.transport.closePermanently()
            }
        }
    }
}
